// ManagePylai 安装、更新与安装向导。
// 对应 Python install.py。
use std::fs;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::json;

use crate::compose::ComposeConfig;
use crate::core::*;
use crate::editor::run_web_editor_blocking;
use crate::mpi::{MpiImporter, download_package};
use crate::release::*;
use crate::services::BackupService;

fn expand_path(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(h) = std::env::var("HOME")
    {
        return PathBuf::from(h).join(rest);
    }
    PathBuf::from(raw)
}

fn toml_text_of(v: Option<serde_json::Value>) -> String {
    v.and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

/// 顺序流水线步骤打印：`  i/n name ... 完成/失败`
fn run_step<F: FnOnce() -> MResult<()>>(name: &str, idx: usize, total: usize, f: F) -> MResult<()> {
    fmt_write(&format!("  {idx}/{total} {name} ... "));
    match f() {
        Ok(()) => {
            out("完成");
            Ok(())
        }
        Err(e) => {
            out("失败");
            out(format!("! {e}"));
            Err(e)
        }
    }
}

// ============================================================================
// 帮助系统
// ============================================================================
fn help_topics() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "public_url",
            "\n对外访问地址是用户浏览器访问 Pylai 的完整 URL。\n  • 内网部署: http://192.168.1.100:8080\n  • 公网部署: https://pylai.example.com\n  • 本地测试: http://localhost:8080\n\n注意：这会影响 OAuth 回调和邮件链接的正确性。\n",
        ),
        (
            "public_port",
            "\n容器 80 端口映射到主机的端口。\n用户将通过 http://<主机IP>:<此端口> 访问 Pylai。\n如果主机已有 Nginx 反代，建议避免使用 80/443。\n",
        ),
        (
            "api_port",
            "\n后端 API 服务映射到本机的端口（仅绑定 127.0.0.1）。\n外部无法直接访问，仅供内部健康检查和必要时的直接调用。\n",
        ),
        (
            "db_password",
            "\nPostgreSQL 数据库密码，将自动生成强密码。\n通常无需手动修改，除非有特定安全策略要求。\n",
        ),
        ("redis_password", "\nRedis 缓存密码，将自动生成强密码。\n"),
        (
            "trusted_proxies",
            "\n可信代理 IP 是反向代理服务器（如 Nginx）的地址。\nPylai 需要知道这些地址才能正确解析用户真实 IP。\n\n默认值 127.0.0.1,::1 适用于本机 Nginx 反代场景。\n",
        ),
        (
            "trusted_networks",
            "\n可信网络 CIDR，来自这些网段的请求会被视为内部请求。\n默认 172.16.0.0/12 覆盖 Docker 默认网桥范围。\n",
        ),
        (
            "smtp",
            "\nSMTP 配置用于发送邮件通知（密码重置、邀请等）。\n不配置则无法发送邮件，但系统仍可正常使用。\n",
        ),
        (
            "encryption_cert",
            "\nOpenIddict 加密证书用于保护令牌安全。\n生产环境必须配置持久化证书，否则容器重启后所有会话将失效。\n",
        ),
        (
            "mfa",
            "\nMFA（多因素认证）可保护高权限账户安全。\n• Admin 强制 MFA：登录时必须提供 TOTP 验证码\n• Max 强制 WebAuthn：需 HTTPS 环境，使用硬件密钥/指纹等\n",
        ),
    ]
}

pub struct HelpSystem;

impl HelpSystem {
    pub fn show(topic: &str) {
        if let Some((_, text)) = help_topics().into_iter().find(|(k, _)| *k == topic) {
            out(format!("\n帮助 · {topic}"));
            for line in text.trim().lines() {
                out(format!("  {line}"));
            }
            out("");
        } else {
            out(format!("! 暂无 {topic} 的帮助信息。"));
        }
    }

    pub fn print_hint(topic: &str) {
        if let Some((_, text)) = help_topics().into_iter().find(|(k, _)| *k == topic)
            && let Some(first) = text.trim().lines().next()
        {
            out(format!("  {}", first.trim()));
        }
    }
}

// ============================================================================
// 安装向导（7 阶段，? 帮助 / < 返回 / ! 跳过）
// ============================================================================
enum WizardSignal {
    Back,
    Skip,
}

struct WizardPhase {
    name: &'static str,
    fields: &'static [&'static str],
    required: bool,
    help_topic: &'static str,
}

const PHASES: &[WizardPhase] = &[
    WizardPhase {
        name: "安装方式",
        fields: &["install_mode"],
        required: true,
        help_topic: "",
    },
    WizardPhase {
        name: "基础配置",
        fields: &["public_url", "public_port", "api_port"],
        required: true,
        help_topic: "public_url",
    },
    WizardPhase {
        name: "数据库",
        fields: &["db_user", "db_name"],
        required: true,
        help_topic: "db_password",
    },
    WizardPhase {
        name: "初始账号",
        fields: &["max_account", "admin_account", "user_account"],
        required: true,
        help_topic: "",
    },
    WizardPhase {
        name: "邮件服务",
        fields: &["smtp"],
        required: false,
        help_topic: "smtp",
    },
    WizardPhase {
        name: "安全证书",
        fields: &["encryption_cert"],
        required: true,
        help_topic: "encryption_cert",
    },
    WizardPhase {
        name: "网络与安全",
        fields: &["trusted_proxies", "trusted_networks", "cors", "mfa"],
        required: true,
        help_topic: "trusted_proxies",
    },
];

pub struct InstallWizard {
    pub answers: InstallAnswers,
    history: Vec<usize>,
    phase_idx: usize,
}

fn read_prompt_raw(prompt: &str, secret: bool) -> String {
    fmt_write(prompt);
    if secret && unsafe { libc::isatty(libc::STDIN_FILENO) } == 1 {
        unsafe {
            let mut term: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut term) == 0 {
                let mut hidden = term;
                hidden.c_lflag &= !libc::ECHO;
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &hidden);
                let mut s = String::new();
                let n = std::io::stdin().read_line(&mut s).unwrap_or(0);
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &term);
                out("");
                if n == 0 {
                    out("\n已退出。");
                    std::process::exit(0);
                }
                return s;
            }
        }
    }
    let mut s = String::new();
    match std::io::stdin().read_line(&mut s) {
        Ok(0) | Err(_) => {
            out("\n已退出。");
            std::process::exit(0);
        }
        Ok(_) => s,
    }
}

impl InstallWizard {
    pub fn new() -> Self {
        InstallWizard {
            answers: InstallAnswers::default(),
            history: Vec::new(),
            phase_idx: 0,
        }
    }

    pub fn run(&mut self) -> InstallAnswers {
        out("\nPylai 安装");
        while self.phase_idx < PHASES.len() {
            if !self.answers.mpi_source.is_empty() {
                break;
            }
            let phase = &PHASES[self.phase_idx];
            if self.phase_idx == 0 {
                out("  输入 ? 查看当前阶段帮助，< 返回上一阶段，! 跳过当前阶段。");
            }
            if !phase.required {
                loop {
                    let raw = read_prompt_raw(
                        &format!(
                            "? {}/{} {}（可选），是否配置? (y/N) › ",
                            self.phase_idx + 1,
                            PHASES.len(),
                            phase.name
                        ),
                        false,
                    )
                    .trim()
                    .to_lowercase();
                    if matches!(raw.as_str(), "?" | "h" | "help") {
                        HelpSystem::show(if phase.help_topic.is_empty() {
                            phase.fields[0]
                        } else {
                            phase.help_topic
                        });
                        continue;
                    }
                    if raw != "y" && raw != "yes" {
                        self.phase_idx += 1;
                        break;
                    }
                    match self.collect_phase(phase) {
                        Ok(()) => {
                            self.history.push(self.phase_idx);
                            self.phase_idx += 1;
                        }
                        Err(WizardSignal::Back) => {
                            self.phase_idx = self.history.pop().unwrap_or(0);
                        }
                        Err(WizardSignal::Skip) => {
                            self.phase_idx += 1;
                        }
                    }
                    break;
                }
                continue;
            }

            match self.collect_phase(phase) {
                Ok(()) => {
                    self.history.push(self.phase_idx);
                    self.phase_idx += 1;
                }
                Err(WizardSignal::Back) => {
                    if let Some(prev) = self.history.pop() {
                        self.phase_idx = prev;
                    } else {
                        out("! 已经是第一阶段。");
                    }
                }
                Err(WizardSignal::Skip) => {
                    self.phase_idx += 1;
                }
            }
        }
        self.answers.clone()
    }

    fn collect_phase(&mut self, phase: &WizardPhase) -> Result<(), WizardSignal> {
        out(format!(
            "\n{}/{} {}",
            self.phase_idx + 1,
            PHASES.len(),
            phase.name
        ));
        if !phase.help_topic.is_empty() {
            HelpSystem::print_hint(phase.help_topic);
        }
        for field in phase.fields {
            self.collect_field(field)?;
        }
        Ok(())
    }

    fn collect_field(&mut self, field: &str) -> Result<(), WizardSignal> {
        match field {
            "install_mode" => self.collect_install_mode(),
            "public_url" => {
                let default = detect_public_url();
                self.answers.public_url =
                    self.w_ask("对外访问地址", Some(&default), false, false, "public_url")?;
                Ok(())
            }
            "public_port" => {
                self.answers.public_port = self.w_ask_int("公开端口", 8080, "public_port")?;
                Ok(())
            }
            "api_port" => {
                self.answers.api_port = self.w_ask_int("本机 API 端口", 5000, "api_port")?;
                Ok(())
            }
            "db_user" => {
                self.answers.db_user =
                    self.w_ask("PostgreSQL 用户名", Some("pylai"), false, false, "")?;
                Ok(())
            }
            "db_name" => {
                self.answers.db_name =
                    self.w_ask("PostgreSQL 数据库名", Some("pylai"), false, false, "")?;
                Ok(())
            }
            "max_account" => {
                out("  Max 账号（必须）");
                let email = self.w_ask(
                    "Max 账号邮箱/登录名",
                    Some("max@pylai.local"),
                    false,
                    false,
                    "",
                )?;
                let password =
                    self.w_ask("Max 账号密码（留空自动生成）", Some(""), true, true, "")?;
                self.answers.max_account = SeedAccount {
                    role: "max",
                    email,
                    password,
                    display_name: "Max User".into(),
                };
                Ok(())
            }
            "admin_account" => {
                if self.w_ask_bool("创建初始 Admin 账号？", true)? {
                    let email = self.w_ask(
                        "Admin 账号邮箱/登录名",
                        Some("admin@pylai.local"),
                        false,
                        false,
                        "",
                    )?;
                    let password =
                        self.w_ask("Admin 账号密码（留空自动生成）", Some(""), true, true, "")?;
                    self.answers.admin_account = Some(SeedAccount {
                        role: "admin",
                        email,
                        password,
                        display_name: "Administrator".into(),
                    });
                }
                Ok(())
            }
            "user_account" => {
                if self.w_ask_bool("创建初始 Normal 测试账号？", false)? {
                    let email = self.w_ask(
                        "Normal 账号邮箱/登录名",
                        Some("user@pylai.local"),
                        false,
                        false,
                        "",
                    )?;
                    let password =
                        self.w_ask("Normal 账号密码（留空自动生成）", Some(""), true, true, "")?;
                    self.answers.user_account = Some(SeedAccount {
                        role: "user",
                        email,
                        password,
                        display_name: "Test User".into(),
                    });
                }
                Ok(())
            }
            "smtp" => {
                if self.w_ask_bool("配置 SMTP 邮件发送？", false)?
                    && let Some(smtp) = configure_smtp_interactive()
                {
                    self.answers.smtp = smtp;
                }
                Ok(())
            }
            "encryption_cert" => {
                out("  加密证书");
                HelpSystem::print_hint("encryption_cert");
                if which("openssl").is_some() && self.w_ask_bool("自动生成加密证书？", true)?
                {
                    let (pfx, pw) = generate_encryption_pfx().map_err(|_| WizardSignal::Skip)?;
                    self.answers.encryption_pfx = pfx;
                    self.answers.encryption_pfx_password = pw;
                    out("  已生成加密证书");
                } else {
                    let path = self.w_ask(
                        "加密 PFX 文件路径（留空则跳过，但生产环境必需）",
                        Some(""),
                        false,
                        true,
                        "",
                    )?;
                    if !path.is_empty() {
                        let password =
                            self.w_ask("加密 PFX 密码（无密码可留空）", Some(""), true, true, "")?;
                        self.answers.encryption_pfx =
                            import_pfx(&expand_path(&path), "encryption.pfx")
                                .map_err(|_| WizardSignal::Skip)?;
                        self.answers.encryption_pfx_password = password;
                    }
                }
                Ok(())
            }
            "trusted_proxies" => {
                let v = self.w_ask(
                    "可信代理 IP（逗号分隔）",
                    Some("127.0.0.1,::1"),
                    false,
                    false,
                    "trusted_proxies",
                )?;
                self.answers.trusted_proxies = split_csv(&v);
                Ok(())
            }
            "trusted_networks" => {
                let v = self.w_ask(
                    "可信代理 CIDR（逗号分隔）",
                    Some("172.16.0.0/12"),
                    false,
                    false,
                    "trusted_networks",
                )?;
                self.answers.trusted_networks = split_csv(&v);
                Ok(())
            }
            "cors" => {
                let v = self.w_ask("额外 CORS Origin（逗号分隔）", Some(""), false, true, "")?;
                self.answers.extra_cors_origins = split_csv(&v);
                Ok(())
            }
            "mfa" => {
                out("  高权限账户 MFA");
                HelpSystem::print_hint("mfa");
                self.answers.mfa_for_admin =
                    self.w_ask_bool("Admin 及以上角色登录时强制要求 MFA？", false)?;
                if self.answers.mfa_for_admin {
                    self.answers.mfa_webauthn_for_max = self.w_ask_bool(
                        "Max 角色强制使用 WebAuthn（需 HTTPS 环境，HTTP 内网部署请勿开启）？",
                        false,
                    )?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn collect_install_mode(&mut self) -> Result<(), WizardSignal> {
        out("\n选择安装方式");
        out("  [1] 全新安装");
        out("  [2] 迁入安装（从 *.mpi.zip / URL 恢复）");
        loop {
            let choice = self.w_ask("请选择", Some("1"), false, false, "")?;
            if choice == "1" {
                return Ok(());
            }
            if choice == "2" {
                break;
            }
            out("! 选择无效。");
        }
        let source = self.w_ask(
            "迁移包来源（本地文件路径或 http(s) URL）",
            None,
            false,
            false,
            "",
        )?;
        self.answers.mpi_source = match normalize_mpi_source(&source) {
            Ok(s) => s,
            Err(e) => {
                out(format!("! {e}"));
                return Err(WizardSignal::Skip);
            }
        };
        out("  迁入安装：配置、账号与证书将从迁移包恢复，后续步骤不再询问。");
        Ok(())
    }

    fn w_ask(
        &self,
        prompt: &str,
        default: Option<&str>,
        secret: bool,
        allow_blank: bool,
        help_topic: &str,
    ) -> Result<String, WizardSignal> {
        let default_hint = match default {
            Some(d) if !d.is_empty() => format!(" ({d})"),
            _ => String::new(),
        };
        loop {
            let prompt_line = format!("? {prompt}{default_hint} › ");
            let raw = read_prompt_raw(&prompt_line, secret);
            let value = raw.trim();
            if value == "?" && !help_topic.is_empty() {
                HelpSystem::show(help_topic);
                continue;
            }
            if value == "<" {
                if !self.history.is_empty() {
                    return Err(WizardSignal::Back);
                }
                out("! 已经是第一阶段。");
                continue;
            }
            if value == "!" {
                return Err(WizardSignal::Skip);
            }
            if !value.is_empty() {
                return Ok(value.to_string());
            }
            if let Some(d) = default {
                return Ok(d.to_string());
            }
            if allow_blank {
                return Ok(String::new());
            }
            out("! 该项不能为空。");
        }
    }

    fn w_ask_int(&self, prompt: &str, default: i64, help_topic: &str) -> Result<i64, WizardSignal> {
        loop {
            let raw = self.w_ask(prompt, Some(&default.to_string()), false, false, help_topic)?;
            if let Ok(value) = raw.trim().parse::<i64>()
                && (1..=65535).contains(&value)
            {
                return Ok(value);
            }
            out("! 请输入 1-65535 之间的数字。");
        }
    }

    fn w_ask_bool(&self, prompt: &str, default: bool) -> Result<bool, WizardSignal> {
        let hint = if default { "Y/n" } else { "y/N" };
        loop {
            let value = self
                .w_ask(&format!("{prompt} ({hint})"), Some(""), false, true, "")?
                .trim()
                .to_lowercase();
            if value.is_empty() {
                return Ok(default);
            }
            match value.as_str() {
                "y" | "yes" | "1" => return Ok(true),
                "n" | "no" | "0" => return Ok(false),
                _ => out("! 请输入 y 或 n。"),
            }
        }
    }
}

fn detect_public_url() -> String {
    if let Ok(s) = UdpSocket::bind("0.0.0.0:0")
        && s.connect("8.8.8.8:80").is_ok()
        && let Ok(addr) = s.local_addr()
    {
        let ip = addr.ip().to_string();
        if ip != "127.0.0.1" {
            return format!("http://{ip}:8080");
        }
    }
    "http://localhost:8080".to_string()
}

pub fn normalize_mpi_source(raw: &str) -> MResult<String> {
    let value = raw.trim();
    if value.starts_with("http://") || value.starts_with("https://") {
        return Ok(value.to_string());
    }
    let path = expand_path(value);
    if !path.is_file() {
        return Err(ManageError(format!("迁移包不存在: {}", path.display())));
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.ends_with(".mpi.zip") {
        return Err(ManageError(format!("迁移包需以 .mpi.zip 结尾: {name}")));
    }
    Ok(path.to_string_lossy().into_owned())
}

pub fn print_swap_hint_if_low_memory() {
    let Ok(meminfo) = fs::read_to_string("/proc/meminfo") else {
        return;
    };
    static RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"(?m)^MemTotal:\s+(\d+)\s+kB").unwrap());
    if let Some(caps) = RE.captures(&meminfo) {
        let kb: f64 = caps
            .get(1)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0.0);
        let total_gib = kb / 1024.0 / 1024.0;
        if total_gib < 2.0 {
            out(format!(
                "提示：检测到主机内存约 {total_gib:.1} GiB（低于 2 GiB），建议先创建 Swap 交换空间，避免安装或构建时内存不足。"
            ));
            out(
                "      示例：fallocate -l 2G /swapfile && chmod 600 /swapfile && mkswap /swapfile && swapon /swapfile",
            );
        }
    }
}

// ============================================================================
// InstallService
// ============================================================================
pub struct InstallArgs {
    pub config_file: Option<String>, // --config-file（pylai.toml）
    pub env_file: Option<String>,
    pub compat: bool,
    pub from_remote: bool,
    pub version: Option<String>,
    pub force: bool,
    pub from_mpi: Option<String>,
    pub from_mpi_url: Option<String>,
    pub mpi_sha256: Option<String>,
    pub public_url: Option<String>,
    pub yes: bool,
    pub dry_run: bool,
}

pub struct InstallService;

impl InstallService {
    pub fn install_cli(ctx: &mut AppContext, args: &InstallArgs) -> MResult<()> {
        print_swap_hint_if_low_memory();
        let tar_path = Self::resolve_install_tar(ctx, args)?;
        let image = ctx.docker.load_image_tar(&tar_path)?;

        let mpi_source = args.from_mpi.as_deref().or(args.from_mpi_url.as_deref());
        if let Some(source) = mpi_source {
            Self::install_from_mpi(
                ctx,
                source,
                &tar_path,
                &image,
                args.yes,
                args.force,
                args.public_url.as_deref(),
                args.mpi_sha256.as_deref(),
            )?;
            return Ok(());
        }

        let from_existing = args.config_file.is_some();
        let use_env = args.env_file.is_some() || args.yes;
        let interactive = !(args.yes || from_existing || args.env_file.is_some());
        let allow_compat = args.compat;

        if args.dry_run {
            Self::dry_run(ctx, &image, args, allow_compat)?;
            return Ok(());
        }

        if from_existing {
            let answers = Self::answers_from_config(ctx, args)?;
            Self::run_install_pipeline(
                ctx, &tar_path, &image, answers, true, false, false, false, false,
            )?;
        } else if use_env {
            let answers = Self::answers_from_env(args)?;
            Self::run_install_pipeline(
                ctx,
                &tar_path,
                &image,
                answers,
                false,
                false,
                allow_compat,
                args.yes,
                false,
            )?;
        } else if interactive {
            Self::interactive_install(ctx, &tar_path, &image, allow_compat)?;
        }
        Ok(())
    }

    pub fn install_interactive(ctx: &mut AppContext, migrate: bool) -> MResult<()> {
        print_swap_hint_if_low_memory();
        let source = choose_install_source("请选择安装包的来源")?;
        let client = ReleaseClient::new(&ctx.manager);
        let tar_path = if source == "remote" {
            let version =
                resolve_remote_version(&client, &ctx.manager, None, false, "请选择要安装的版本")?;
            ensure_remote_tar(&client, &ctx.manager, &version, false)?
        } else {
            select_tar(false, "请选择安装包")?
        };
        let image = ctx.docker.load_image_tar(&tar_path)?;

        if migrate {
            let package = ask(
                "迁移包来源（本地文件路径或 http(s) URL）",
                None,
                false,
                false,
            );
            Self::install_from_mpi(
                ctx,
                &normalize_mpi_source(&package)?,
                &tar_path,
                &image,
                false,
                false,
                None,
                None,
            )?;
            return Ok(());
        }
        Self::interactive_install(ctx, &tar_path, &image, false)
    }

    fn interactive_install(
        ctx: &mut AppContext,
        tar_path: &Path,
        image: &str,
        allow_compat: bool,
    ) -> MResult<()> {
        let mut wizard = InstallWizard::new();
        let mut answers = wizard.run();
        if !answers.mpi_source.is_empty() {
            return Self::install_from_mpi(
                ctx,
                &answers.mpi_source,
                tar_path,
                image,
                false,
                false,
                None,
                None,
            );
        }
        if answers.db_password.is_empty() {
            answers.db_password = token_hex(16);
        }
        if answers.redis_password.is_empty() {
            answers.redis_password = token_hex(16);
        }
        if answers.invite_pepper.is_empty() {
            answers.invite_pepper = token_hex(32);
        }

        out("\n生成基础配置");
        validate_answers(&answers)?;
        PylaiConfig::generate_from_template(image, &answers, allow_compat)?;
        ctx.config.reload();
        Self::fix_container_hosts(ctx)?;
        ctx.config.validate()?;
        ComposeConfig::generate(&answers, Some(&ctx.manager), image)?;
        ctx.docker.validate_compose()?;
        ensure_signing_kek()?;
        Self::ensure_signing_certificate(&mut answers)?;
        Self::ensure_encryption_certificate(ctx, &mut answers, true)?;
        out("基础配置已生成");

        if ask_bool("打开网页配置编辑器调整高级配置？", true) {
            run_web_editor_blocking(&ctx.docker, "保存后回到终端按 Enter 继续。");
        }

        ctx.config.reload();
        out("\n确认配置");
        Self::preview_config(&answers);
        if !ask_bool("现在启动 Pylai？", true) {
            out("已保存配置，未启动服务。");
            return Ok(());
        }

        Self::run_install_pipeline(
            ctx,
            tar_path,
            image,
            answers,
            false,
            true,
            allow_compat,
            false,
            true,
        )
    }

    fn preview_config(answers: &InstallAnswers) {
        out(format!("  地址      {}", answers.public_url));
        out(format!("  公开端口  {}", answers.public_port));
        out(format!("  API 端口  {}", answers.api_port));
        out(format!(
            "  数据库    {}@{}",
            answers.db_user, answers.db_name
        ));
        out(format!("  Max 账号  {}", answers.max_account.email));
        if let Some(admin) = &answers.admin_account {
            out(format!("  Admin 账号 {}", admin.email));
        }
        if answers.smtp.enabled() {
            out(format!(
                "  SMTP      {}:{}",
                answers.smtp.host, answers.smtp.port
            ));
        }
        out(format!(
            "  加密证书  {}",
            if answers.encryption_pfx.is_empty() {
                "未配置"
            } else {
                "已配置"
            }
        ));
    }

    #[allow(clippy::too_many_arguments)]
    fn run_install_pipeline(
        ctx: &mut AppContext,
        tar_path: &Path,
        image: &str,
        mut answers: InstallAnswers,
        from_existing: bool,
        interactive: bool,
        allow_compat: bool,
        yes_mode: bool,
        skip_config: bool,
    ) -> MResult<()> {
        let total = if skip_config { 6 } else { 7 };
        let mut idx = 0usize;
        let mut next = |name: &str| {
            idx += 1;
            (name.to_string(), idx, total)
        };

        // 校验
        let (n, i, t) = next("校验输入与弱密码预检");
        run_step(&n, i, t, || validate_answers(&answers))?;

        if !skip_config {
            let (n, i, t) = next("生成配置");
            let image_owned = image.to_string();
            let a_ref = &answers;
            run_step(&n, i, t, || {
                if !from_existing {
                    PylaiConfig::generate_from_template(&image_owned, a_ref, allow_compat)?;
                }
                fix_container_hosts_static()?;
                PylaiConfig::new().validate()
            })?;
        }

        let (n, i, t) = next("生成 Compose");
        run_step(&n, i, t, || {
            ComposeConfig::generate(&answers, Some(&ctx.manager), image)?;
            ComposeConfig::validate_compose(None)
        })?;

        let (n, i, t) = next("创建数据卷");
        run_step(&n, i, t, ComposeConfig::ensure_volumes)?;

        let (n, i, t) = next("准备证书与 KEK");
        run_step(&n, i, t, || {
            ensure_signing_kek()?;
            Self::ensure_signing_certificate(&mut answers)?;
            Self::ensure_encryption_certificate(ctx, &mut answers, interactive)
        })?;

        let (n, i, t) = next("启动容器");
        run_step(&n, i, t, || {
            ctx.docker.ensure_docker()?;
            ctx.docker.start(image, &answers)
        })?;

        let (n, i, t) = next("健康检查");
        run_step(&n, i, t, || {
            let port = answers.api_port as u16;
            out(format!(
                "\n==> 等待健康检查 http://127.0.0.1:{port}/health/ready ..."
            ));
            let healthy = ctx.docker.wait_healthy(port, None, 300)?;
            if !healthy {
                ctx.docker.dump_diagnostics(200)?;
                if interactive && !yes_mode {
                    out("\n[提示] 安装失败，现场已保留以便排查。");
                    if ask_bool("是否清理本次创建的容器与数据卷？", false) {
                        let _ = ctx.docker.compose(&cmd(&["down", "-v"]), false, None, None);
                    }
                }
                return Err(ManageError(
                    "服务启动失败，请根据上方诊断信息排查。".to_string(),
                ));
            }
            if !ctx.docker.service_running("nginx") {
                ctx.docker.dump_diagnostics(200)?;
                return Err(ManageError(
                    "对外入口 Nginx 未运行：站点会返回 502，请根据上方诊断信息排查。".to_string(),
                ));
            }
            verify_public_entry(ctx, Some(answers.public_port))
        })?;

        ctx.config.reload();
        Self::save_state(ctx, tar_path, image, &answers)?;
        Self::print_summary(&answers, yes_mode)
    }

    fn resolve_install_tar(ctx: &AppContext, args: &InstallArgs) -> MResult<PathBuf> {
        if args.from_remote {
            let client = ReleaseClient::new(&ctx.manager);
            let version = resolve_remote_version(
                &client,
                &ctx.manager,
                args.version.as_deref(),
                args.yes,
                "请选择要安装的版本",
            )?;
            return ensure_remote_tar(&client, &ctx.manager, &version, args.force);
        }
        select_tar(args.yes, "请选择安装包")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn install_from_mpi(
        ctx: &mut AppContext,
        source: &str,
        tar_path: &Path,
        image: &str,
        yes: bool,
        force: bool,
        public_url: Option<&str>,
        sha256_expected: Option<&str>,
    ) -> MResult<()> {
        let version = parse_tar(tar_path)
            .map(|m| m.0)
            .unwrap_or_else(|| VERSION.to_string());
        let (package, downloaded) = fetch_mpi(source, sha256_expected)?;
        let result =
            MpiImporter::new(ctx).restore(&package, image, &version, yes, force, public_url);
        if downloaded && let Some(parent) = package.parent() {
            let _ = fs::remove_dir_all(parent);
        }
        result
    }

    fn answers_from_config(ctx: &mut AppContext, args: &InstallArgs) -> MResult<InstallAnswers> {
        let source = expand_path(args.config_file.as_deref().unwrap_or(""));
        ctx.config = PylaiConfig::from_existing(&source)?;
        let mut answers = ctx.config.extract_answers()?;
        if let Ok(v) = std::env::var("PYLAI_PUBLIC_PORT")
            && let Ok(p) = v.parse()
        {
            answers.public_port = p;
        }
        if let Ok(v) = std::env::var("PYLAI_API_PORT")
            && let Ok(p) = v.parse()
        {
            answers.api_port = p;
        }
        if answers.db_password.is_empty() || answers.redis_password.is_empty() {
            return Err(ManageError(
                "从现有配置无法提取数据库/Redis 密码，请检查 pylai.toml。".to_string(),
            ));
        }
        Ok(answers)
    }

    fn answers_from_env(args: &InstallArgs) -> MResult<InstallAnswers> {
        if let Some(env_file) = &args.env_file {
            return Ok(InstallAnswers::from_env(&parse_env_file(&expand_path(
                env_file,
            ))?));
        }
        let env: EnvMap = std::env::vars()
            .filter(|(k, _)| k.starts_with("PYLAI_"))
            .collect();
        Ok(InstallAnswers::from_env(&env))
    }

    fn dry_run(
        ctx: &AppContext,
        image: &str,
        args: &InstallArgs,
        allow_compat: bool,
    ) -> MResult<()> {
        out("[dry-run] 预览安装配置（不实际启动）：");
        let answers = if args.env_file.is_some() || args.yes {
            Self::answers_from_env(args)?
        } else {
            InstallAnswers::collect_interactive()?
        };
        validate_answers(&answers)?;
        out(format!("  public_url: {}", answers.public_url));
        out(format!(
            "  public_port: {}  api_port: {}",
            answers.public_port, answers.api_port
        ));
        out(format!(
            "  db: {}@{}  redis: ***",
            answers.db_user, answers.db_name
        ));
        out(format!("  image: {image}  compat: {allow_compat}"));
        match PylaiConfig::generate_from_template(image, &answers, allow_compat) {
            Ok(_) => out("  配置模板渲染通过"),
            Err(e) => out(format!("  配置生成失败: {e}")),
        }
        let _ = ctx;
        out("  Compose 预览: ~/.pylai/docker-compose.yml / ~/.pylai/.env");
        Ok(())
    }

    pub fn fix_container_hosts(ctx: &mut AppContext) -> MResult<()> {
        fix_container_hosts_static()?;
        ctx.config.reload();
        Ok(())
    }

    pub fn ensure_signing_certificate(answers: &mut InstallAnswers) -> MResult<()> {
        if !answers.signing_pfx.is_empty() && !answers.signing_pfx.starts_with(CONTAINER_CERT_DIR) {
            answers.signing_pfx = import_pfx(&expand_path(&answers.signing_pfx), "signing.pfx")?;
        }
        Ok(())
    }

    pub fn ensure_encryption_certificate(
        ctx: &mut AppContext,
        answers: &mut InstallAnswers,
        interactive: bool,
    ) -> MResult<()> {
        if !answers.encryption_pfx.is_empty()
            && !answers.encryption_pfx.starts_with(CONTAINER_CERT_DIR)
        {
            answers.encryption_pfx =
                import_pfx(&expand_path(&answers.encryption_pfx), "encryption.pfx")?;
        } else if answers.encryption_pfx.is_empty() {
            if which("openssl").is_some() {
                let (pfx, pw) = generate_encryption_pfx()?;
                answers.encryption_pfx = pfx;
                answers.encryption_pfx_password = pw;
            } else if interactive {
                return Err(ManageError(
                    "生产环境必须配置持久化 OpenIddict 加密证书。".to_string(),
                ));
            } else {
                out("警告：未找到 openssl，且未提供加密证书。");
                return Ok(());
            }
        }
        if !answers.encryption_pfx.is_empty() {
            ctx.config.reload();
            ctx.config.set_block_value(
                "[OpenIddict.Certificates.Encryption]",
                "Path",
                &toml_str(&answers.encryption_pfx),
            )?;
            ctx.config.set_block_value(
                "[OpenIddict.Certificates.Encryption]",
                "Password",
                &toml_str(&answers.encryption_pfx_password),
            )?;
        }
        Ok(())
    }

    pub fn save_state(
        ctx: &mut AppContext,
        tar_path: &Path,
        image: &str,
        answers: &InstallAnswers,
    ) -> MResult<()> {
        let (version, arch) = parse_tar(tar_path).unwrap_or_else(|| {
            (
                VERSION.to_string(),
                host_arch().unwrap_or("AMD64").to_string(),
            )
        });
        ctx.state.set("version", json!(version));
        ctx.state.set("architecture", json!(arch));
        ctx.state.set("image", json!(image));
        ctx.state.set("public_url", json!(answers.public_url));
        ctx.state.set("public_port", json!(answers.public_port));
        ctx.state.set("api_port", json!(answers.api_port));
        ctx.state.set("max_email", json!(answers.max_account.email));
        ctx.state.set(
            "admin_email",
            json!(
                answers
                    .admin_account
                    .as_ref()
                    .map(|a| a.email.clone())
                    .unwrap_or_default()
            ),
        );
        ctx.state.set("installed_at", json!(utc_now_iso()));
        ctx.state.set("mode", json!("compose"));
        ctx.state.save()
    }

    fn print_summary(answers: &InstallAnswers, yes_mode: bool) -> MResult<()> {
        out("\nPylai 安装完成");
        out(format!("  用户端    {}/", answers.public_url));
        out(format!("  管理台    {}/admin/", answers.public_url));
        out(format!(
            "  健康检查  http://127.0.0.1:{}/health/ready",
            answers.api_port
        ));

        reveal_credentials(&answers.credentials(), yes_mode)?;

        let auto = answers.auto_generated_accounts();
        if !auto.is_empty() {
            out(format!(
                "  {} 的密码由后端按策略生成，可在容器日志的 [DbSeeder] 记录中查看。",
                auto.join(", ")
            ));
        }
        out("  可用 config generate-nginx 生成主机 Nginx 模板。");
        Ok(())
    }
}

fn fix_container_hosts_static() -> MResult<()> {
    let mut config = PylaiConfig::new();
    let connection_string = toml_text_of(config.get_value("Database", "ConnectionString"));
    let mut updated = connection_string.clone();
    for old in ["Host=127.0.0.1", "Host=localhost"] {
        if updated.contains(old) {
            updated = updated.replace(old, "Host=postgres");
            config.set_block_value("[Database]", "ConnectionString", &toml_str(&updated))?;
            break;
        }
    }
    let redis_host = toml_text_of(config.get_value("Redis", "Host"));
    if redis_host == "127.0.0.1" || redis_host == "localhost" {
        config.set_block_value("[Redis]", "Host", &toml_str("redis"))?;
        config.set_block_value("[Redis]", "Port", "6379")?;
    }
    Ok(())
}

pub fn fetch_mpi(source: &str, sha256_expected: Option<&str>) -> MResult<(PathBuf, bool)> {
    if !source.starts_with("http://") && !source.starts_with("https://") {
        let path = expand_path(source);
        if !path.is_file() {
            return Err(ManageError(format!("迁移包不存在: {}", path.display())));
        }
        return Ok((path, false));
    }
    let mut sha = sha256_expected.map(String::from);
    let is_tty = unsafe { libc::isatty(libc::STDIN_FILENO) } == 1;
    if sha.is_none() && is_tty {
        let input = ask("迁移包 SHA-256（留空跳过核对）", Some(""), false, true);
        if !input.is_empty() {
            sha = Some(input);
        }
    }
    let folder = std::env::temp_dir().join(format!("pylai-mpi-dl-{}", token_hex(6)));
    fs::create_dir_all(&folder)?;
    let target = folder.join("download.mpi.zip");
    download_package(source, &target, sha.as_deref())?;
    Ok((target, true))
}

// ============================================================================
// UpdateService
// ============================================================================
#[derive(Default)]
pub struct UpdateArgs {
    pub check_only: bool,
    pub from_remote: bool,
    pub version: Option<String>,
    pub yes: bool,
    pub dry_run: bool,
    pub verbose: bool,
    pub force_pg_upgrade: bool,
    pub force: bool,
}

pub struct UpdateService;

impl UpdateService {
    fn remote_reexec_args(
        ctx: &AppContext,
        target_version: &str,
        args: &UpdateArgs,
    ) -> Vec<String> {
        let mut argv = vec![
            "--config".to_string(),
            ctx.manager.path.to_string_lossy().into_owned(),
        ];
        if args.yes {
            argv.push("--yes".to_string());
        }
        if args.dry_run {
            argv.push("--dry-run".to_string());
        }
        if args.verbose {
            argv.push("--verbose".to_string());
        }
        argv.extend([
            "update".to_string(),
            "--from-remote".to_string(),
            "--version".to_string(),
            target_version.to_string(),
        ]);
        if args.force_pg_upgrade {
            argv.push("--force-pg-upgrade".to_string());
        }
        if args.force {
            argv.push("--force".to_string());
        }
        argv
    }

    pub fn ensure_manager_for_remote_release(
        ctx: &AppContext,
        target_version: &str,
        reexec_args: &[String],
        dry_run: bool,
    ) -> MResult<()> {
        let target_version = normalize_release_version(target_version)?;
        if !version_gt(&target_version, VERSION) {
            return Ok(());
        }
        out(format!(
            "==> 云端更新前置：目标 Pylai v{target_version} 高于管理工具 v{VERSION}，先更新管理工具。"
        ));
        let client = ReleaseClient::new(&ctx.manager);
        let mut updater =
            SelfUpdater::new(&client, ManagerConfig::new(Some(ctx.manager.path.clone())));
        let updated = updater.update(false, dry_run, Some(&target_version), Some(reexec_args))?;
        if dry_run && updated {
            return Ok(());
        }
        // 正常成功路径会在 updater.update 内 exec 重放，不会走到这里
        Err(ManageError(
            "云端更新要求先更新管理工具；管理工具未能更新，后端保持不变。".to_string(),
        ))
    }

    pub fn update_cli(ctx: &mut AppContext, args: &UpdateArgs) -> MResult<()> {
        if args.check_only {
            Self::check_manager_update(ctx)?;
            Self::check_app_update(ctx);
            return Ok(());
        }

        if args.from_remote {
            let client = ReleaseClient::new(&ctx.manager);
            let target_version = resolve_remote_version(
                &client,
                &ctx.manager,
                args.version.as_deref(),
                args.yes,
                "请选择要更新到的版本",
            )?;
            let reexec_args = Self::remote_reexec_args(ctx, &target_version, args);
            Self::ensure_manager_for_remote_release(
                ctx,
                &target_version,
                &reexec_args,
                args.dry_run,
            )?;
            Self::update_app(
                ctx,
                args.yes,
                args.force_pg_upgrade,
                "remote",
                Some(&target_version),
                args.force,
            )?;
            return Ok(());
        }

        Self::ensure_manager_up_to_date(ctx, args.yes)?;
        Self::update_app(
            ctx,
            args.yes,
            args.force_pg_upgrade,
            "local",
            args.version.as_deref(),
            args.force,
        )
    }

    pub fn update_interactive(ctx: &mut AppContext) -> MResult<()> {
        let client = ReleaseClient::new(&ctx.manager);
        let mut releases = client.list_releases(ctx.manager.include_prerelease(), 12);
        if releases.is_empty() && !ctx.manager.include_prerelease() {
            releases = client.list_releases(true, 12);
        }

        if releases.is_empty() {
            let source = choose_install_source("请选择更新包的来源").unwrap_or("remote");
            if source == "local" {
                Self::ensure_manager_up_to_date(ctx, false)?;
                return Self::update_app(ctx, false, false, "local", None, false);
            }
            let target_version =
                resolve_remote_version(&client, &ctx.manager, None, false, "请选择要更新到的版本")?;
            let reexec_args =
                Self::remote_reexec_args(ctx, &target_version, &UpdateArgs::default());
            Self::ensure_manager_for_remote_release(ctx, &target_version, &reexec_args, false)?;
            return Self::update_app(ctx, false, false, "remote", Some(&target_version), false);
        }

        out("云端可用的版本：");
        for (index, release) in releases.iter().enumerate() {
            let label = if release
                .get("prerelease")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                "预发布"
            } else {
                "正式版"
            };
            out(format!(
                "  [{}] v{}（{label}）",
                index + 1,
                release
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ));
        }
        out("（输入 + 可从本地磁盘安装 Pylai-<version>-Linux-<arch>.tar）");

        let raw = ask("请选择要更新到的版本", Some("1"), false, false)
            .trim()
            .to_string();
        if raw == "+" {
            Self::ensure_manager_up_to_date(ctx, false)?;
            return Self::update_app(ctx, false, false, "local", None, false);
        }
        let chosen = raw
            .parse::<usize>()
            .ok()
            .filter(|i| *i >= 1 && *i <= releases.len())
            .and_then(|i| {
                releases[i - 1]
                    .get("version")
                    .and_then(|v| v.as_str())
                    .map(String::from)
            })
            .ok_or_else(|| ManageError("未选择版本。".to_string()))?;
        let chosen = normalize_release_version(&chosen)?;
        let reexec_args = Self::remote_reexec_args(ctx, &chosen, &UpdateArgs::default());
        Self::ensure_manager_for_remote_release(ctx, &chosen, &reexec_args, false)?;
        Self::update_app(ctx, false, false, "remote", Some(&chosen), false)
    }

    pub fn check_manager_update(ctx: &AppContext) -> MResult<()> {
        let client = ReleaseClient::new(&ctx.manager);
        let updater = SelfUpdater::new(&client, ManagerConfig::new(Some(ctx.manager.path.clone())));
        if let Some((version, info)) = updater.check() {
            out(format!("最新管理工具版本: {version}"));
            if let Some(schema) = info.get("dbSchemaVersion") {
                out(format!("  dbSchemaVersion: {schema}"));
            }
        } else {
            out("当前已是最新，或无法获取版本信息。");
        }
        Ok(())
    }

    pub fn check_app_update(ctx: &AppContext) {
        if !ctx.state.installed() {
            out("Pylai 未安装，无法比较版本。");
            return;
        }
        let client = ReleaseClient::new(&ctx.manager);
        let Some((version, _, info)) = client.check_latest() else {
            out("无法获取云端最新 Pylai 版本信息。");
            return;
        };
        if let Some(schema) = info.get("dbSchemaVersion").filter(|s| !s.is_null()) {
            out(format!(
                "最新 Pylai 版本: v{version}（dbSchemaVersion: {schema}）"
            ));
        } else {
            out(format!("最新 Pylai 版本: v{version}"));
        }
        let cur = ctx.state.version();
        if version_gt(&version, &cur) {
            out(format!(
                "> 当前已部署 v{cur}，可执行 `update --from-remote --yes` 升级。"
            ));
        } else if version == cur {
            out(format!("> 当前已是最新版本 v{cur}。"));
        } else {
            out(format!(
                "> 当前部署 v{cur} 高于云端最新 v{version}（已回滚/领先）。"
            ));
        }
    }

    pub fn ensure_manager_up_to_date(ctx: &AppContext, yes: bool) -> MResult<()> {
        let client = ReleaseClient::new(&ctx.manager);
        let mut updater =
            SelfUpdater::new(&client, ManagerConfig::new(Some(ctx.manager.path.clone())));
        updater.ensure_up_to_date(yes)
    }

    pub fn update_app(
        ctx: &mut AppContext,
        yes: bool,
        force_pg_upgrade: bool,
        source: &str,
        version: Option<&str>,
        force: bool,
    ) -> MResult<()> {
        ctx.require_installed()?;
        Self::check_pg_major_upgrade(ctx, force_pg_upgrade)?;

        let tar_path = if source == "remote" {
            let client = ReleaseClient::new(&ctx.manager);
            let target_version = resolve_remote_version(
                &client,
                &ctx.manager,
                version,
                yes,
                "请选择要更新到的版本",
            )?;
            if yes {
                out(format!("云端安装包版本: v{target_version}"));
            }
            if version_gt(&ctx.state.version(), &target_version) {
                if !yes
                    && !ask_bool(
                        &format!(
                            "目标版本 v{target_version} 低于当前部署 v{}（降级），仍要继续？",
                            ctx.state.version()
                        ),
                        false,
                    )
                {
                    out("已取消。");
                    return Ok(());
                }
                out("[警告] 正在执行版本回退（降级），请确认数据兼容性。");
            }
            Self::check_target_schema(ctx, &client, &target_version, force)?;
            ensure_remote_tar(&client, &ctx.manager, &target_version, force)?
        } else {
            select_tar(yes, "请选择新版本安装包")?
        };

        let (version, arch) =
            parse_tar(&tar_path).unwrap_or_else(|| (ctx.state.version(), ctx.state.architecture()));
        let image = ctx.docker.load_image_tar(&tar_path)?;

        if ctx.manager.auto_backup() {
            if ctx.docker.service_running("backend") {
                out("==> 自动备份数据库...");
                let mut backup_svc = BackupService::new(ctx);
                if let Err(exc) = backup_svc.export() {
                    out(format!(
                        "[警告] 自动备份失败，已跳过（{exc}）。建议更新完成后立即手动备份。"
                    ));
                }
            } else {
                out("[警告] 后端未在运行（可能处于重启循环或已退出），已跳过自动备份。");
            }
        }

        Self::preflight_config(&image)?;

        ComposeConfig::regenerate(&image, Some(&ctx.manager))?;
        ctx.docker
            .validate_compose()
            .map_err(|e| ManageError(format!("Compose 校验失败: {e}")))?;
        ctx.docker.compose(
            &cmd(&["up", "-d", "--remove-orphans"]),
            true,
            Some(300),
            None,
        )?;

        if !ctx
            .docker
            .wait_healthy(ctx.state.api_port() as u16, None, 300)?
        {
            ctx.docker.dump_diagnostics(200)?;
            return Err(ManageError(
                "更新后健康检查未通过，请查看上方诊断。".to_string(),
            ));
        }
        if !ctx.docker.service_running("nginx") {
            ctx.docker.dump_diagnostics(200)?;
            return Err(ManageError(
                "更新后对外入口 Nginx 未运行：站点会返回 502，请查看上方诊断。".to_string(),
            ));
        }
        verify_public_entry(ctx, None)?;

        ctx.state.set("version", json!(version));
        ctx.state.set("architecture", json!(arch));
        ctx.state.set("image", json!(image));
        ctx.state.save()?;
        out("更新完成。");
        Ok(())
    }

    pub fn check_pg_major_upgrade(ctx: &AppContext, force: bool) -> MResult<()> {
        let compose_file = ComposeConfig::compose_file();
        if !compose_file.is_file() {
            return Ok(());
        }
        let text = fs::read_to_string(&compose_file)?;
        static OLD_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
            Regex::new(r"(?m)^\s*image:\s*(postgres:[\w.-]+)\s*$").unwrap()
        });
        static MAJOR_RE: std::sync::LazyLock<Regex> =
            std::sync::LazyLock::new(|| Regex::new(r"postgres:(\d+)").unwrap());
        let Some(old_caps) = OLD_RE.captures(&text) else {
            return Ok(());
        };
        let old_image = old_caps.get(1).unwrap().as_str();
        let Some(old_major) = MAJOR_RE
            .captures(old_image)
            .and_then(|c| c.get(1))
            .and_then(|m| m.as_str().parse::<i64>().ok())
        else {
            return Ok(());
        };
        let new_image = ctx
            .manager
            .get(&["Compose", "Services", "PostgresImage"])
            .and_then(|v| v.as_str())
            .unwrap_or("postgres:18-alpine")
            .to_string();
        let Some(new_major) = MAJOR_RE
            .captures(&new_image)
            .and_then(|c| c.get(1))
            .and_then(|m| m.as_str().parse::<i64>().ok())
        else {
            return Ok(());
        };
        if old_major == new_major {
            return Ok(());
        }
        if force {
            out(format!(
                "[警告] 已确认 PostgreSQL 大版本升级（{old_image} → {new_image}）。请自行确保旧数据已备份或可丢弃。"
            ));
            return Ok(());
        }
        Err(ManageError(format!(
            "PostgreSQL 数据目录跨大版本不兼容（当前 {old_image}，目标 {new_image}），无法直接更新。\n\
             迁移步骤：\n  \
             1) 确保当前后端 pg_dump 与数据库同版本后执行 `ManagePylai backup create` 备份数据；\n  \
             2) `docker volume rm pylai_pgdata` 删除旧数据目录（数据已备份）；\n  \
             3) 重新执行 `ManagePylai update --force-pg-upgrade`（新库将全新初始化）；\n  \
             4) `ManagePylai backup restore <备份名>` 恢复数据。\n\
             数据可丢弃时，可直接执行 `ManagePylai update --force-pg-upgrade`。"
        )))
    }

    fn schema_ts(schema: &str) -> u64 {
        schema.split('_').next().unwrap_or("").parse().unwrap_or(0)
    }

    fn check_target_schema(
        ctx: &AppContext,
        client: &ReleaseClient,
        target_version: &str,
        force: bool,
    ) -> MResult<()> {
        let target = client.fetch_release_json(target_version);
        let current = client.fetch_release_json(&ctx.state.version());
        let (Some(target), Some(current)) = (target, current) else {
            out("[警告] 无法完整获取目标/当前版本的 release.json，已跳过数据库 schema 校验。");
            return Ok(());
        };
        let target_schema = target
            .get("dbSchemaVersion")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let current_schema = current
            .get("dbSchemaVersion")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if target_schema.is_empty() || current_schema.is_empty() || target_schema == current_schema
        {
            return Ok(());
        }
        if Self::schema_ts(target_schema) > Self::schema_ts(current_schema) {
            out(format!(
                "==> 目标版本包含数据库迁移: {current_schema} -> {target_schema}"
            ));
            out("    新容器首次启动时由 entrypoint 自动执行 db migrate，无需手动操作。");
            return Ok(());
        }
        if force {
            out(format!(
                "[警告] 已强制接受数据库 schema 降级（{current_schema} -> {target_schema}），需自行将数据库恢复到与目标匹配的 schema，否则后端拒绝启动。"
            ));
            return Ok(());
        }
        Err(ManageError(format!(
            "无法降级：目标 v{target_version} 的数据库 schema（{target_schema}）旧于当前数据库（{current_schema}）。\n\
             本地数据库已应用更新的迁移，直接降级将因 databaseAhead 拒绝启动。\n\
             请选择不低于当前 schema 的版本，或执行 `update --from-remote --force` 强制降级（需自行恢复匹配 schema 的数据库备份）。"
        )))
    }

    pub fn preflight_config(image: &str) -> MResult<()> {
        if !config_file().is_file() {
            return Err(ManageError(format!(
                "配置文件不存在: {}",
                config_file().display()
            )));
        }
        out("==> 校验现有配置与新版本兼容性...");
        let volume = format!("{}:/etc/pylai", config_dir().display());
        let result = run(
            &cmd(&[
                "docker",
                "run",
                "--rm",
                "--entrypoint",
                PYLAIOS_BIN,
                "-v",
                &volume,
                image,
                "config",
                "validate",
                "--config",
                PYLAI_CONFIG_ARG,
            ]),
            false,
            Some(120),
            None,
        )?;
        let output = format!("{}{}", result.stdout, result.stderr);
        let output = output.trim();
        if result.code == 0 {
            out("配置校验通过。");
            return Ok(());
        }
        if !output.is_empty() {
            out(output);
        }
        Err(ManageError(format!(
            "现有配置不兼容新版本（见上方诊断）。请先修正 ~/.pylai/config/pylai.toml 后重试：移除过时配置项（E002），补齐新版本必填项（E004），或调整越界值（E005）。也可对照镜像模板 `docker run --rm --entrypoint cat {image} /opt/pylai/pylai.example.toml` 逐项核对。"
        )))
    }
}
