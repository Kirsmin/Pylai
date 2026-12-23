// ManagePylai 命令行入口与交互菜单（手写参数解析，对应 Python cli.py）。
use std::io;
use std::path::PathBuf;

use regex::Regex;
use serde_json::json;

use crate::compose::ServiceAction;
use crate::core::*;
use crate::daemon;
use crate::install::{InstallArgs, InstallService, UpdateArgs, UpdateService};
use crate::mpi;
use crate::release::{ReleaseClient, SelfUpdater, version_gt};
use crate::services::*;

struct GlobalArgs {
    manager_config: PathBuf,
    yes: bool,
    dry_run: bool,
    verbose: bool,
}

fn usage_text() -> String {
    "用法: ManagePylai [--yes] [--dry-run] [-v|--verbose] [--config PATH] <命令> [参数]\n\
         \n\
         命令:\n  \
         install          安装 Pylai（--from-remote/--version/--from-mpi/--from-mpi-url/--config-file/--env-file/--compat/--force/--public-url/--memory-tier）\n  \
         update           更新 Pylai（--check-only/--from-remote/--version/--force/--force-pg-upgrade/--memory-tier）\n  \
         self-update      更新管理工具自身（--check-only/--force）\n  \
         daemon           常驻进程管理（run/start/stop/status）\n  \
         start|stop|restart|status  服务操作\n  \
         compose <args...> 直通 docker compose\n  \
         logs [services...] [-f] [--tail N] [--since T] [--until T] [--grep RE] [--export FILE]\n  \
         config           配置管理（view/edit/web-edit/validate/generate-nginx）\n  \
         backup           备份管理（create/list/restore [file]）\n  \
         migrate          迁移包（export/list/serve/stop/clean）\n  \
         uninstall [--purge]  卸载\n  \
         rotate-keys      轮换签名密钥\n  \
         user             用户管理（list/show/create/delete/hard-delete/set-group/set-status/revoke-sessions/reset-password/remove-totp）\n".to_string()
}

struct ParsedCli {
    global: GlobalArgs,
    command: Option<String>,
    rest: Vec<String>,
}

fn parse_cli(argv: &[String]) -> Result<ParsedCli, i32> {
    let default_cfg = home().join("ManagerConfig.toml");
    let mut global = GlobalArgs {
        manager_config: default_cfg,
        yes: false,
        dry_run: false,
        verbose: false,
    };
    let commands = [
        "install",
        "update",
        "self-update",
        "daemon",
        "start",
        "stop",
        "restart",
        "status",
        "compose",
        "logs",
        "config",
        "backup",
        "migrate",
        "uninstall",
        "rotate-keys",
        "user",
    ];

    let mut i = 0usize;
    let mut command: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();

    while i < argv.len() {
        let a = &argv[i];
        if command.is_none() && a == "--" {
            i += 1;
            continue;
        }
        match a.as_str() {
            "--version" => {
                out(format!("ManagePylai {VERSION}"));
                return Err(0);
            }
            "-h" | "--help" => {
                out(usage_text());
                return Err(0);
            }
            "--yes" => global.yes = true,
            "--dry-run" => global.dry_run = true,
            "-v" | "--verbose" => {
                global.verbose = true;
                rest.push(a.clone());
            }
            "--config" => {
                i += 1;
                let Some(val) = argv.get(i) else {
                    out("错误: --config 需要一个参数");
                    return Err(2);
                };
                global.manager_config = PathBuf::from(val);
            }
            s if s.starts_with("--config=") => {
                global.manager_config = PathBuf::from(s.trim_start_matches("--config="));
            }
            s if s.starts_with('-') && command.is_none() => {
                out(format!("错误: 无法识别的全局参数 {s}\n{}", usage_text()));
                return Err(2);
            }
            _ => {
                if command.is_none() {
                    if !commands.contains(&a.as_str()) {
                        out(format!("错误: 未知命令 '{a}'\n{}", usage_text()));
                        return Err(2);
                    }
                    command = Some(a.clone());
                } else {
                    rest.push(a.clone());
                }
            }
        }
        i += 1;
    }

    // 把子命令后的全局 --yes / --dry-run 也归并进来（宽容处理）
    if command.is_some() {
        rest.retain(|s| {
            if s == "--yes" {
                global.yes = true;
                false
            } else if s == "--dry-run" {
                global.dry_run = true;
                false
            } else {
                true
            }
        });
    }

    Ok(ParsedCli {
        global,
        command,
        rest,
    })
}

/// 子命令参数游标：支持位置参数、`--opt val`、`--opt=val`、布尔 flag。
struct SubArgs {
    args: Vec<String>,
    used: Vec<bool>,
}

impl SubArgs {
    fn new(args: Vec<String>) -> Self {
        let used = vec![false; args.len()];
        SubArgs { args, used }
    }

    fn flag(&mut self, name: &str) -> bool {
        for (i, a) in self.args.iter().enumerate() {
            if !self.used[i] && a == name {
                self.used[i] = true;
                return true;
            }
        }
        false
    }

    fn opt(&mut self, name: &str) -> Option<String> {
        for (i, a) in self.args.iter().enumerate() {
            if self.used[i] {
                continue;
            }
            if a == name {
                self.used[i] = true;
                if i + 1 < self.args.len() {
                    self.used[i + 1] = true;
                    return Some(self.args[i + 1].clone());
                }
                return Some(String::new());
            }
            let prefix = format!("{name}=");
            if let Some(val) = a.strip_prefix(&prefix) {
                self.used[i] = true;
                return Some(val.to_string());
            }
        }
        None
    }

    fn positionals(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        for (i, a) in self.args.iter().enumerate() {
            if !self.used[i] {
                self.used[i] = true;
                out.push(a.clone());
            }
        }
        out
    }

    fn check_no_unknown(&self) -> MResult<()> {
        for (i, a) in self.args.iter().enumerate() {
            if !self.used[i] {
                return Err(ManageError(format!("无法识别的参数: {a}")));
            }
        }
        Ok(())
    }
}

fn apply_memory_tier(ctx: &mut AppContext, tier: Option<&str>) -> MResult<()> {
    if let Some(t) = tier {
        ctx.manager.set_memory_tier(t)?;
        out(format!(
            "内存档位已设置为 {t}（写入 ManagerConfig.toml [Compose] MemoryTier）。"
        ));
    }
    Ok(())
}

pub fn run() -> i32 {
    setup_sigint();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match parse_cli(&argv) {
        Ok(p) => p,
        Err(code) => return code,
    };

    let cfg_path = if parsed.global.manager_config.as_os_str().is_empty() {
        None
    } else {
        Some(parsed.global.manager_config.clone())
    };
    let mut ctx = AppContext::create(cfg_path);

    let result: MResult<i32> = (|| {
        ctx.docker.ensure_docker()?;
        match parsed.command.as_deref() {
            None => {
                let mut menu = Menu::new(ctx);
                menu.run()?;
                Ok(0)
            }
            Some(cmd_name) => {
                let code = dispatch(&mut ctx, cmd_name, &parsed.global, &parsed.rest)?;
                Ok(code)
            }
        }
    })();

    match result {
        Ok(code) => code,
        Err(e) => {
            out(format!("错误: {e}"));
            1
        }
    }
}

fn dispatch(
    ctx: &mut AppContext,
    command: &str,
    global: &GlobalArgs,
    rest: &[String],
) -> MResult<i32> {
    match command {
        "install" => {
            let mut sa = SubArgs::new(rest.to_vec());
            let args = InstallArgs {
                config_file: sa.opt("--config-file"),
                env_file: sa.opt("--env-file"),
                compat: sa.flag("--compat"),
                from_remote: sa.flag("--from-remote"),
                version: sa.opt("--version"),
                force: sa.flag("--force"),
                from_mpi: sa.opt("--from-mpi"),
                from_mpi_url: sa.opt("--from-mpi-url"),
                mpi_sha256: sa.opt("--mpi-sha256"),
                public_url: sa.opt("--public-url"),
                yes: global.yes,
                dry_run: global.dry_run,
            };
            let tier = sa.opt("--memory-tier");
            sa.check_no_unknown()?;
            if ctx.state.installed() {
                let mpi_src = args.from_mpi.is_some() || args.from_mpi_url.is_some();
                if !(mpi_src && args.force) {
                    return Err(ManageError(
                        "检测到已有安装。如需重新安装，请先卸载。".to_string(),
                    ));
                }
            }
            apply_memory_tier(ctx, tier.as_deref())?;
            InstallService::install_cli(ctx, &args)?;
            Ok(0)
        }
        "update" => {
            let mut sa = SubArgs::new(rest.to_vec());
            let check_only = sa.flag("--check-only");
            let force_pg_upgrade = sa.flag("--force-pg-upgrade");
            let from_remote = sa.flag("--from-remote");
            let version = sa.opt("--version");
            let force = sa.flag("--force");
            let tier = sa.opt("--memory-tier");
            sa.check_no_unknown()?;
            if check_only && tier.is_some() {
                return Err(ManageError(
                    "--memory-tier 不能与 --check-only 同时使用。".to_string(),
                ));
            }
            apply_memory_tier(ctx, tier.as_deref())?;
            let args = UpdateArgs {
                check_only,
                from_remote,
                version,
                yes: global.yes,
                dry_run: global.dry_run,
                verbose: global.verbose,
                force_pg_upgrade,
                force,
            };
            UpdateService::update_cli(ctx, &args)?;
            Ok(0)
        }
        "self-update" => {
            let mut sa = SubArgs::new(rest.to_vec());
            let check_only = sa.flag("--check-only");
            let force = sa.flag("--force");
            sa.check_no_unknown()?;
            let client = ReleaseClient::new(&ctx.manager);
            let mut updater =
                SelfUpdater::new(&client, ManagerConfig::new(Some(ctx.manager.path.clone())));
            if check_only {
                if let Some((version, _)) = updater.check() {
                    out(format!("最新版本: {version}"));
                } else {
                    out("当前已是最新，或无法获取版本信息。");
                }
            } else {
                updater.update(force, global.dry_run, None, None)?;
            }
            Ok(0)
        }
        "daemon" => {
            let mut sa = SubArgs::new(rest.to_vec());
            let pos = sa.positionals();
            sa.check_no_unknown()?;
            match pos.first().map(String::as_str) {
                Some("run") => daemon::run(ctx),
                Some("start") => daemon::start(ctx)?,
                Some("stop") => daemon::stop(ctx)?,
                Some("status") => daemon::status(ctx),
                _ => {
                    return Err(ManageError(
                        "请指定 daemon 子命令: run / start / stop / status".to_string(),
                    ));
                }
            }
            Ok(0)
        }
        "start" => {
            service_action(ctx, ServiceAction::Start)?;
            Ok(0)
        }
        "stop" => {
            service_action(ctx, ServiceAction::Stop)?;
            Ok(0)
        }
        "restart" => {
            service_action(ctx, ServiceAction::Restart)?;
            Ok(0)
        }
        "status" => {
            service_action(ctx, ServiceAction::Status)?;
            Ok(0)
        }
        "compose" => {
            ctx.require_installed()?;
            let mut sa = SubArgs::new(rest.to_vec());
            let argv = sa.positionals();
            if argv.is_empty() {
                out("用法: ManagePylai compose <docker compose 参数...>");
                out(
                    "示例: compose up -d nginx | compose ps -a | compose logs -f nginx | compose restart nginx",
                );
                return Ok(2);
            }
            let code = ctx.docker.compose_passthrough(&argv)?;
            Ok(code)
        }
        "logs" => {
            ctx.require_installed()?;
            let mut sa = SubArgs::new(rest.to_vec());
            let follow = sa.flag("-f") || sa.flag("--follow");
            let tail = sa.opt("--tail").unwrap_or_else(|| "200".to_string());
            let since = sa.opt("--since");
            let until = sa.opt("--until");
            let grep = sa.opt("--grep");
            let export = sa.opt("--export");
            let mut services = sa.positionals();
            if services.is_empty() {
                services = vec!["all".to_string()];
            }
            for s in &services {
                if !matches!(
                    s.as_str(),
                    "backend" | "nginx" | "postgres" | "redis" | "all"
                ) {
                    return Err(ManageError(format!(
                        "非法的服务名: {s}（可选: backend, nginx, postgres, redis, all）"
                    )));
                }
            }
            sa.check_no_unknown()?;
            // "all" 视为全部服务（不将字面 all 传给 compose）
            let svc_args: Vec<String> = if services.iter().any(|s| s == "all") {
                Vec::new()
            } else {
                services.clone()
            };

            if let Some(dest) = export {
                ctx.docker
                    .export_logs(&PathBuf::from(dest), &svc_args, since.as_deref(), &tail)?;
                return Ok(0);
            }
            if follow {
                ctx.docker.view_logs(
                    &tail,
                    true,
                    &svc_args,
                    global.verbose,
                    since.as_deref(),
                    until.as_deref(),
                    grep.as_deref(),
                )?;
            } else {
                if let Some(text) = ctx.docker.logs_text(
                    &tail,
                    false,
                    &svc_args,
                    since.as_deref(),
                    until.as_deref(),
                    grep.as_deref(),
                )? {
                    let t = text.trim();
                    out(if t.is_empty() {
                        "（暂无日志输出）"
                    } else {
                        t
                    });
                }
            }
            Ok(0)
        }
        "config" => {
            let mut sa = SubArgs::new(rest.to_vec());
            let pos = sa.positionals();
            sa.check_no_unknown()?;
            let mut svc = ConfigService::new(ctx);
            match pos.first().map(String::as_str) {
                Some("view") => svc.view()?,
                Some("edit") => svc.edit()?,
                Some("web-edit") => svc.edit_in_web()?,
                Some("validate") => svc.validate()?,
                Some("generate-nginx") => svc.generate_nginx()?,
                _ => {
                    return Err(ManageError(
                        "请指定 config 子命令: view / edit / web-edit / validate / generate-nginx"
                            .to_string(),
                    ));
                }
            }
            Ok(0)
        }
        "backup" => {
            let mut sa = SubArgs::new(rest.to_vec());
            let pos = sa.positionals();
            sa.check_no_unknown()?;
            let mut service = BackupService::new(ctx);
            match pos.first().map(String::as_str) {
                Some("create") => service.export()?,
                Some("list") => service.list_backups()?,
                Some("restore") => {
                    let Some(file) = pos.get(1) else {
                        return Err(ManageError("请指定备份文件路径".to_string()));
                    };
                    let file_path = expand_user(file);
                    if !global.yes {
                        let name = file_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        if !confirm_danger(
                            &format!("将用 {name} 全量覆盖当前数据库，且不可撤销。"),
                            "DELETE",
                        ) {
                            out("已取消。");
                            return Ok(0);
                        }
                    }
                    service.restore_file(&file_path)?;
                }
                _ => {
                    return Err(ManageError(
                        "请指定 backup 子命令: create / list / restore <file>".to_string(),
                    ));
                }
            }
            Ok(0)
        }
        "migrate" => {
            let mut sa = SubArgs::new(rest.to_vec());
            // 先找子命令
            let sub_pos: Vec<usize> = (0..sa.args.len())
                .filter(|&i| !sa.args[i].starts_with('-'))
                .take(1)
                .collect();
            // 由于 --output/--id/--bind/--port/--minutes 等参数值也在 args 中，显式按首个非 flag 或紧跟选项值判断：
            // 更稳妥：先提取已知选项，再取位置参数。
            let mut _dummy = &mut sa;
            let output = _dummy.opt("--output");
            let full_logs = _dummy.flag("--full-logs");
            let no_logs = _dummy.flag("--no-logs");
            let serve_flag = _dummy.flag("--serve");
            let id_opt = _dummy.opt("--id");
            let bind = _dummy
                .opt("--bind")
                .unwrap_or_else(|| "127.0.0.1".to_string());
            let port: u16 = _dummy
                .opt("--port")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let minutes: i64 = _dummy
                .opt("--minutes")
                .and_then(|v| v.parse().ok())
                .unwrap_or(30);
            let pos = sa.positionals();
            sa.check_no_unknown()?;
            let sub = pos.first().map(String::as_str).unwrap_or("");
            let _ = sub_pos;
            match sub {
                "export" => {
                    let include_logs = !no_logs;
                    let out_path = output.map(|o| expand_user(&o));
                    let exporter = mpi::MpiExporter::new(ctx);
                    let target = exporter.export(
                        out_path.as_deref(),
                        include_logs,
                        full_logs && include_logs,
                        None,
                    )?;
                    if serve_flag {
                        mpi::serve(ctx, Some(target), &bind, port, minutes)?;
                    }
                }
                "list" => mpi::print_packages(),
                "serve" => {
                    let package = mpi::package_path_by_index(id_opt.and_then(|s| s.parse().ok()))?;
                    mpi::serve(ctx, package, &bind, port, minutes)?;
                }
                "stop" => mpi::stop_serving(),
                "clean" => mpi::clean_packages(),
                _ => {
                    return Err(ManageError(
                        "请指定 migrate 子命令: export / list / serve / stop / clean".to_string(),
                    ));
                }
            }
            Ok(0)
        }
        "uninstall" => {
            let mut sa = SubArgs::new(rest.to_vec());
            let purge = sa.flag("--purge");
            sa.check_no_unknown()?;
            uninstall(ctx, global.yes, purge)?;
            Ok(0)
        }
        "rotate-keys" => {
            SecurityService::new(ctx).key_rotate()?;
            Ok(0)
        }
        "user" => {
            ctx.require_running("backend")?;
            let mut sa = SubArgs::new(rest.to_vec());
            // 提取选项后再取位置参数（target 在部分子命令可选）
            // 注意位置参数顺序：[user_cmd, target, group/status]
            let email = sa.opt("--email");
            let name = sa.opt("--name");
            let group_opt = sa.opt("--group");
            let status_opt = sa.opt("--status");
            let password = sa.opt("--password");
            // 分离前两个位置参数与子命令选项顺序无关：
            let raw_pos = sa.positionals();
            sa.check_no_unknown()?;
            let Some(sub) = raw_pos.first().map(String::as_str) else {
                return Err(ManageError("请指定 user 子命令".to_string()));
            };
            let target = raw_pos.get(1).map(String::as_str);
            let svc = UserService::new(ctx);
            match sub {
                "list" => svc.list_users()?,
                "show" => svc.show_user(target)?,
                "create" => svc.create_user(
                    email,
                    name.unwrap_or_default(),
                    String::new(),
                    group_opt.unwrap_or_else(|| "normal".into()),
                    false,
                )?,
                "delete" => svc.delete_user(target, global.yes)?,
                "hard-delete" => svc.hard_delete_user(target, global.yes)?,
                "set-group" => svc.set_group(
                    target,
                    group_opt
                        .as_deref()
                        .or_else(|| raw_pos.get(2).map(String::as_str)),
                    false,
                )?,
                "set-status" => svc.set_status(
                    target,
                    status_opt
                        .as_deref()
                        .or_else(|| raw_pos.get(2).map(String::as_str)),
                    false,
                )?,
                "revoke-sessions" => svc.revoke_sessions(target)?,
                "reset-password" => svc.reset_password(target, password.as_deref(), false)?,
                "remove-totp" => svc.remove_totp(target)?,
                _ => return Err(ManageError("请指定 user 子命令".to_string())),
            }
            Ok(0)
        }
        _ => {
            out("未知命令。");
            Ok(1)
        }
    }
}

fn expand_user(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(h) = std::env::var("HOME")
    {
        return PathBuf::from(h).join(rest);
    }
    PathBuf::from(raw)
}

/// 简单 shell-like 分词（支持单/双引号）。
fn shlex_split(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut has_token = false;
    for ch in raw.chars() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                has_token = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
                has_token = true;
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if has_token {
                    out.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            _ => {
                cur.push(ch);
                has_token = true;
            }
        }
    }
    if has_token {
        out.push(cur);
    }
    out
}

// ============================================================================
// 交互菜单（6 项主菜单）
// ============================================================================
struct Menu {
    ctx: AppContext,
}

const LOG_SERVICES: [(&str, &str); 4] = [
    ("Pylai 后端", "backend"),
    ("Nginx", "nginx"),
    ("PostgreSQL", "postgres"),
    ("Redis", "redis"),
];

impl Menu {
    fn new(ctx: AppContext) -> Self {
        Menu { ctx }
    }

    fn print_header(&self) {
        let latest = self
            .ctx
            .state
            .get("latest_version")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut hint = String::new();
        if !latest.is_empty() && self.ctx.manager.skip_version().as_deref() != Some(latest) {
            let newer_mgr = version_gt(latest, VERSION);
            let newer_app =
                self.ctx.state.installed() && version_gt(latest, &self.ctx.state.version());
            if newer_mgr || newer_app {
                hint = format!(" · 有新版本 v{latest}");
            }
        }
        out(format!("\nPylai Manager {VERSION}{hint}"));
        if !self.ctx.state.installed() {
            out("  未安装");
            return;
        }
        let running = self.ctx.docker.service_running("backend");
        out(format!(
            "  Pylai v{} · {} · {}",
            self.ctx.state.version(),
            if running { "运行中" } else { "已停止" },
            self.ctx.state.public_url()
        ));
    }

    fn read_choice() -> String {
        fmt_write("› ");
        let mut buf = String::new();
        match io::stdin().read_line(&mut buf) {
            Ok(0) | Err(_) => {
                out("\n已退出。");
                std::process::exit(0);
            }
            Ok(_) => buf.trim().to_lowercase(),
        }
    }

    fn pause() {
        fmt_write("\n按 Enter 继续");
        let mut buf = String::new();
        if io::stdin().read_line(&mut buf).unwrap_or(0) == 0 {
            out("");
        }
    }

    /// 二级菜单骨架：返回用户选择的索引（0 起）；None 表示返回。
    fn submenu(&self, title: &str, labels: &[&str]) -> Option<usize> {
        loop {
            self.print_header();
            out(format!("\n? {title}"));
            for (idx, label) in labels.iter().enumerate() {
                out(format!("  {}. {label}", idx + 1));
            }
            out("  b. 返回");
            out("  q. 退出");

            let choice = Self::read_choice();
            match choice.as_str() {
                "b" | "back" => return None,
                "q" | "quit" | "exit" => std::process::exit(0),
                _ => {}
            }
            if let Ok(n) = choice.parse::<usize>()
                && (1..=labels.len()).contains(&n)
            {
                return Some(n - 1);
            }
            out("! 选择无效。");
        }
    }

    fn run_action<F: FnOnce(&mut Self) -> MResult<()>>(&mut self, f: F) {
        match f(self) {
            Ok(()) => Self::pause(),
            Err(e) => {
                out(format!("! {e}"));
                Self::pause();
            }
        }
    }

    fn run(&mut self) -> MResult<()> {
        daemon::ensure(&self.ctx);
        self.auto_check_notify();
        loop {
            self.print_header();
            out("\n? 选择操作");
            out("  1. 安装与更新");
            out("  2. 服务");
            out("  3. 配置");
            out("  4. 用户");
            out("  5. 数据与安全");
            out("  6. 工具与设置");
            out("  q. 退出");

            let choice = Self::read_choice();
            if matches!(choice.as_str(), "q" | "quit" | "exit" | "0") {
                return Ok(());
            }
            match choice.parse::<usize>() {
                Ok(1) => self.m_install_update(),
                Ok(2) => self.m_service(),
                Ok(3) => self.m_config(),
                Ok(4) => {
                    if let Err(e) = self.ctx.require_running("backend") {
                        out(format!("! {e}"));
                        Self::pause();
                    } else {
                        self.m_users();
                    }
                }
                Ok(5) => {
                    if let Err(e) = self.ctx.require_installed() {
                        out(format!("! {e}"));
                        Self::pause();
                    } else {
                        self.m_data_security();
                    }
                }
                Ok(6) => self.m_tools(),
                _ => out("! 选择无效。"),
            }
        }
    }

    fn auto_check_notify(&mut self) {
        if !self.ctx.manager.auto_check() {
            return;
        }
        let client = ReleaseClient::new(&self.ctx.manager);
        let Some((version, _, info)) = client.check_latest() else {
            return;
        };
        let mut notices: Vec<String> = Vec::new();
        if version_gt(&version, VERSION)
            && self.ctx.manager.skip_version().as_deref() != Some(version.as_str())
        {
            notices.push(format!("ManagePylai {version}"));
        }
        if self.ctx.state.installed() && version_gt(&version, &self.ctx.state.version()) {
            let mut app = format!("Pylai {version}");
            if let Some(schema) = info.get("dbSchemaVersion").filter(|s| s.is_string()) {
                app.push_str(&format!(" (schema {})", schema.as_str().unwrap_or("")));
            }
            notices.push(app);
        }
        if !notices.is_empty() {
            if self.ctx.state.installed() {
                self.ctx.state.set("latest_version", json!(version));
                self.ctx.state.set("latest_check_at", json!(utc_now_iso()));
                let _ = self.ctx.state.save();
            }
            out(format!("更新可用: {}", notices.join("；")));
        }
    }

    fn m_install_update(&mut self) {
        loop {
            let labels: Vec<&str> = if self.ctx.state.installed() {
                vec!["更新 Pylai", "检查更新", "卸载 Pylai"]
            } else {
                vec!["安装 Pylai", "迁入安装"]
            };
            let Some(choice) = self.submenu("安装与更新", &labels) else {
                break;
            };
            if self.ctx.state.installed() {
                match choice {
                    0 => self.run_action(|m| UpdateService::update_interactive(&mut m.ctx)),
                    1 => self.run_action(|m| {
                        UpdateService::check_manager_update(&m.ctx)?;
                        UpdateService::check_app_update(&m.ctx);
                        Ok(())
                    }),
                    _ => self.run_action(|m| uninstall(&m.ctx, false, false)),
                }
            } else {
                match choice {
                    0 => {
                        self.run_action(|m| InstallService::install_interactive(&mut m.ctx, false))
                    }
                    _ => self.run_action(|m| InstallService::install_interactive(&mut m.ctx, true)),
                }
            }
            // state 可能已变化，重读
            self.ctx.state = State::new();
        }
    }

    fn m_service(&mut self) {
        loop {
            let mut labels = vec!["查看状态"];
            if self.ctx.state.installed() {
                labels.extend([
                    "启动服务",
                    "停止",
                    "重启",
                    "手动拉起服务",
                    "直接操作容器",
                    "组件管理",
                    "日志",
                ]);
            }
            let Some(choice) = self.submenu("服务", &labels) else {
                break;
            };
            if choice == 0 {
                self.run_action(|m| service_action(&m.ctx, ServiceAction::Status));
            } else if !self.ctx.state.installed() {
                continue;
            } else {
                match choice {
                    1 => self.run_action(|m| service_action(&m.ctx, ServiceAction::Start)),
                    2 => self.run_action(|m| service_action(&m.ctx, ServiceAction::Stop)),
                    3 => self.run_action(|m| service_action(&m.ctx, ServiceAction::Restart)),
                    4 => self.run_action(|m| {
                        converge_stack(&m.ctx, 300)?;
                        Ok(())
                    }),
                    5 => self.run_action(|m| {
                        let raw = ask("docker compose 参数", Some("ps -a"), false, false);
                        let argv = shlex_split(&raw);
                        if argv.is_empty() {
                            out("已取消。");
                            return Ok(());
                        }
                        let code = m.ctx.docker.compose_passthrough(&argv)?;
                        if code != 0 {
                            out(format!("docker compose 退出码: {code}"));
                        }
                        Ok(())
                    }),
                    6 => self.run_action(|m| ComponentService::new(&mut m.ctx).manage()),
                    7 => self.m_logs_menu(),
                    _ => {}
                }
            }
            self.ctx.state = State::new();
        }
    }

    fn last_log_service(&self) -> String {
        let last = self
            .ctx
            .state
            .get("logs_last_service")
            .and_then(|v| v.as_str())
            .unwrap_or("backend");
        if LOG_SERVICES.iter().any(|(_, s)| *s == last) {
            last.to_string()
        } else {
            "backend".to_string()
        }
    }

    fn choose_log_service(&self, title: &str) -> Option<String> {
        let default = self.last_log_service();
        let mut options: Vec<(String, String)> = vec![("全部服务".to_string(), "all".to_string())];
        for (label, svc) in LOG_SERVICES {
            let status = self.ctx.docker.service_status(svc);
            let mark = if svc == default { "（默认）" } else { "" };
            options.push((format!("{label}（{status}）{mark}"), svc.to_string()));
        }
        self.print_header();
        out(format!("\n? {title}"));
        for (idx, (label, _)) in options.iter().enumerate() {
            out(format!("  {}. {label}", idx + 1));
        }
        out("  b. 返回");
        let choice = Self::read_choice();
        if matches!(choice.as_str(), "b" | "back") {
            return None;
        }
        if matches!(choice.as_str(), "q" | "quit" | "exit") {
            std::process::exit(0);
        }
        if choice.is_empty() {
            return Some(default);
        }
        if let Ok(n) = choice.parse::<usize>()
            && (1..=options.len()).contains(&n)
        {
            return Some(options[n - 1].1.clone());
        }
        out("! 选择无效。");
        None
    }

    fn m_logs_menu(&mut self) {
        while let Some(choice) = self.submenu("日志", &["实时跟踪", "最近日志", "诊断摘要"])
        {
            match choice {
                0 => {
                    while let Some(service) = self.choose_log_service("实时跟踪 · 选择服务")
                    {
                        if service != "all" {
                            self.ctx.state.set("logs_last_service", json!(service));
                            let _ = self.ctx.state.save();
                        }
                        let svcs = if service == "all" {
                            Vec::new()
                        } else {
                            vec![service.clone()]
                        };
                        if let Err(e) = self
                            .ctx
                            .docker
                            .view_logs("200", true, &svcs, false, None, None, None)
                        {
                            out(format!("! {e}"));
                        }
                    }
                }
                1 => {
                    while let Some(service) = self.choose_log_service("最近日志 · 选择服务")
                    {
                        if service != "all" {
                            self.ctx.state.set("logs_last_service", json!(service));
                            let _ = self.ctx.state.save();
                        }
                        let svcs = if service == "all" {
                            Vec::new()
                        } else {
                            vec![service.clone()]
                        };
                        if let Err(e) = self
                            .ctx
                            .docker
                            .view_logs("200", false, &svcs, false, None, None, None)
                        {
                            out(format!("! {e}"));
                        }
                        Self::pause();
                    }
                }
                _ => self.run_action(|m| {
                    m.logs_summary();
                    Ok(())
                }),
            }
        }
    }

    fn logs_summary(&self) {
        out("\n诊断摘要");
        let mut total = 0usize;
        static ERR_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
            Regex::new(r"(?i)error|exception|warning|fatal|failed|crit").unwrap()
        });
        for (label, svc) in LOG_SERVICES {
            let status = self.ctx.docker.service_status(svc);
            let warn = if status == "running" { "" } else { " ⚠" };
            out(format!("  {label}（{svc}）: {status}{warn}"));
            let text = self
                .ctx
                .docker
                .logs_text("100", false, &[svc.to_string()], None, None, None)
                .ok()
                .flatten()
                .unwrap_or_default();
            let hits: Vec<&str> = text.lines().filter(|l| ERR_RE.is_match(l)).collect();
            if !hits.is_empty() {
                total += hits.len();
                out(format!(
                    "    最近 error/warning {} 条，末尾 5 条：",
                    hits.len()
                ));
                for line in hits
                    .iter()
                    .rev()
                    .take(5)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                {
                    out(format!("      {}", redact_log_line(line)));
                }
            } else {
                out("    最近日志无 error/warning");
            }
        }
        if total > 0 {
            out(format!(
                "\n共 {total} 条 error/warning，可用「最近日志」查看完整上下文。"
            ));
        } else {
            out("\n未发现明显异常。");
        }
    }

    fn m_config(&mut self) {
        loop {
            let mut labels = vec!["查看配置（脱敏）", "校验配置"];
            if self.ctx.state.installed() {
                labels.extend([
                    "网页编辑",
                    "文本编辑",
                    "修改公开地址",
                    "修改端口",
                    "修改 SMTP",
                    "修改 MFA",
                    "生成主机 Nginx 配置",
                ]);
            }
            let Some(choice) = self.submenu("配置", &labels) else {
                break;
            };
            match choice {
                0 => self.run_action(|m| ConfigService::new(&mut m.ctx).view()),
                1 => self.run_action(|m| ConfigService::new(&mut m.ctx).validate()),
                _ if !self.ctx.state.installed() => {}
                2 => self.run_action(|m| ConfigService::new(&mut m.ctx).edit_in_web()),
                3 => self.run_action(|m| ConfigService::new(&mut m.ctx).edit()),
                4 => self.run_action(|m| ConfigService::new(&mut m.ctx).change_url()),
                5 => self.run_action(|m| ConfigService::new(&mut m.ctx).change_ports()),
                6 => self.run_action(|m| ConfigService::new(&mut m.ctx).change_smtp()),
                7 => self.run_action(|m| ConfigService::new(&mut m.ctx).change_mfa()),
                _ => self.run_action(|m| ConfigService::new(&mut m.ctx).generate_nginx()),
            }
            self.ctx.state = State::new();
        }
    }

    fn m_users(&mut self) {
        loop {
            let labels = [
                "用户列表",
                "查看用户详情",
                "创建用户",
                "软删除用户",
                "硬删除用户（不可恢复）",
                "修改用户密码",
                "移除 TOTP 认证器",
                "设置用户组",
                "设置用户状态",
                "吊销用户全部会话",
            ];
            let Some(choice) = self.submenu("用户", &labels) else {
                break;
            };
            self.run_action(|m| {
                let svc = UserService::new(&m.ctx);
                match choice {
                    0 => svc.list_users(),
                    1 => svc.show_user(None),
                    2 => svc.create_user(None, String::new(), String::new(), "normal".into(), true),
                    3 => svc.delete_user(None, false),
                    4 => svc.hard_delete_user(None, false),
                    5 => svc.reset_password(None, None, false),
                    6 => svc.remove_totp(None),
                    7 => svc.set_group(None, None, true),
                    8 => svc.set_status(None, None, true),
                    _ => svc.revoke_sessions(None),
                }
            });
        }
    }

    fn m_data_security(&mut self) {
        loop {
            let mut labels = vec![
                "创建数据库备份",
                "恢复数据库备份",
                "查看备份",
                "迁出完整数据",
                "迁移包管理",
            ];
            let backend_running = self.ctx.docker.service_running("backend");
            if backend_running {
                labels.extend([
                    "签名密钥状态",
                    "轮换签名密钥",
                    "数据库迁移状态",
                    "执行 db bootstrap",
                ]);
            }
            let Some(choice) = self.submenu("数据与安全", &labels) else {
                break;
            };
            match choice {
                0 => self.run_action(|m| BackupService::new(&mut m.ctx).export()),
                1 => self.run_action(|m| BackupService::new(&mut m.ctx).restore_interactive()),
                2 => self.run_action(|m| BackupService::new(&mut m.ctx).list_backups()),
                3 => self.run_action(|m| mpi::export_interactive(&m.ctx)),
                4 => self.m_migrate_packages(),
                5 if backend_running => {
                    self.run_action(|m| SecurityService::new(&m.ctx).key_status())
                }
                6 if backend_running => {
                    self.run_action(|m| SecurityService::new(&m.ctx).key_rotate())
                }
                7 if backend_running => {
                    self.run_action(|m| SecurityService::new(&m.ctx).db_status())
                }
                8 if backend_running => {
                    self.run_action(|m| SecurityService::new(&m.ctx).db_bootstrap())
                }
                _ => {}
            }
        }
    }

    fn m_migrate_packages(&mut self) {
        while let Some(choice) = self.submenu(
            "迁移包",
            &[
                "查看迁移包",
                "提供下载服务",
                "查看下载服务",
                "停止下载服务",
                "清理全部迁移包",
            ],
        ) {
            self.run_action(|m| match choice {
                0 => {
                    mpi::print_packages();
                    Ok(())
                }
                1 => mpi::serve(&m.ctx, None, "127.0.0.1", 0, 30),
                2 => {
                    mpi::serve_status();
                    Ok(())
                }
                3 => {
                    mpi::stop_serving();
                    Ok(())
                }
                _ => {
                    if !mpi::has_packages() {
                        out("没有可清理的迁移包。");
                        return Ok(());
                    }
                    if !confirm_danger("将删除 ~/.pylai/mpi 下的全部迁移包。", "DELETE")
                    {
                        out("已取消。");
                        return Ok(());
                    }
                    mpi::clean_packages();
                    Ok(())
                }
            });
        }
    }

    fn m_tools(&mut self) {
        loop {
            let labels = [
                "检查并更新管理工具",
                "查看管理工具设置",
                "修改镜像源",
                "自动检查更新",
                "自动更新",
                "检查间隔（分钟）",
                "包含预发布版本",
                "下载缓存目录",
                "更新前自动备份",
                "常驻进程状态",
                "启动常驻进程",
                "停止常驻进程",
            ];
            let Some(choice) = self.submenu("工具与设置", &labels) else {
                break;
            };
            self.run_action(|m| match choice {
                0 => {
                    let client = ReleaseClient::new(&m.ctx.manager);
                    let mut updater = SelfUpdater::new(
                        &client,
                        ManagerConfig::new(Some(m.ctx.manager.path.clone())),
                    );
                    if let Some((version, _)) = updater.check() {
                        out(format!("可更新到 ManagePylai {version}"));
                        if ask_bool("现在更新？", true) {
                            updater.update(false, false, None, None)?;
                        }
                    } else {
                        out("当前已是最新版本，或暂时无法获取版本信息。");
                    }
                    Ok(())
                }
                1 => SettingsService::new(&mut m.ctx).view(),
                2 => SettingsService::new(&mut m.ctx).change_mirror(),
                3 => SettingsService::new(&mut m.ctx).change_auto_check(),
                4 => SettingsService::new(&mut m.ctx).change_auto_update(),
                5 => SettingsService::new(&mut m.ctx).change_check_interval(),
                6 => SettingsService::new(&mut m.ctx).change_include_prerelease(),
                7 => SettingsService::new(&mut m.ctx).change_download_dir(),
                8 => SettingsService::new(&mut m.ctx).change_auto_backup(),
                9 => {
                    daemon::status(&m.ctx);
                    Ok(())
                }
                10 => daemon::start(&m.ctx),
                _ => daemon::stop(&m.ctx),
            });
        }
    }
}
