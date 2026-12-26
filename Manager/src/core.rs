// ManagePylai 核心运行时（Rust 移植）。
// 包含共享类型、配置/状态、模板渲染、交互输入与通用工具。
// 该模块不负责交互菜单，也不直接启动程序。
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::io::{self, BufRead, Write};
use std::net::{IpAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::{Captures, Regex};
use serde_json::{Map, Value, json};

use crate::compose::{DockerCompose, ServiceAction};

// ============================================================================
// 错误类型
// ============================================================================
#[derive(Debug)]
pub struct ManageError(pub String);

impl fmt::Display for ManageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ManageError {}

impl From<io::Error> for ManageError {
    fn from(e: io::Error) -> Self {
        ManageError(e.to_string())
    }
}
impl From<serde_json::Error> for ManageError {
    fn from(e: serde_json::Error) -> Self {
        ManageError(e.to_string())
    }
}
impl From<toml::de::Error> for ManageError {
    fn from(e: toml::de::Error) -> Self {
        ManageError(e.to_string())
    }
}

pub type MResult<T> = Result<T, ManageError>;

// ============================================================================
// 常量
// ============================================================================
pub type EnvMap = HashMap<String, String>;

pub const PYLAIOS_BIN: &str = "/opt/pylai/Pylaios";
pub const PYLAI_CONFIG_ARG: &str = "/etc/pylai/pylai.toml";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub const DEFAULT_MEMORY_TIER: &str = "safe";
pub const LOG_CAPTURE_LIMIT: i64 = 10000;

// 与 deploy/entrypoint.py WEAK_SECRETS 保持一致，本地预检 Fail Closed
pub const WEAK_SECRETS: [&str; 6] = [
    "change-me",
    "changeme",
    "password",
    "secret",
    "123456",
    "pylai",
];

pub static TAR_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Pylai-(.+)-Linux-(AMD64|ARM64)\.tar$").unwrap());
pub static BACKEND_IMAGE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(  backend:[^\n]*\n(?:    .*\n)*?    image: ).*$").unwrap());
pub static SECRET_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(\s*[^=]*\b(?:Password|Secret|ConnectionString)\s*=\s*).*$").unwrap()
});

// ---- 日志显示过滤 / 导出脱敏 ----
static NGINX_LOG_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\w.-]*nginx[\w.-]*\s+\|").unwrap());
static NGINX_ACCESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""(?:GET|HEAD|OPTIONS)\s+(\S+)\s+HTTP/[\d.]+"\s+(\d{3})\b"#).unwrap()
});
static NGINX_ERROR_MARK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[(?:error|crit|alert|emerg)\]").unwrap());
static STATIC_EXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\.(?:css|js|mjs|map|png|jpe?g|gif|svg|webp|avif|ico|ttf|otf|woff2?|txt|xml|json|webmanifest)$")
        .unwrap()
});
const STATIC_PREFIXES: [&str; 2] = ["/assets/", "/fonts/"];

fn log_redactions() -> &'static [(Regex, &'static str)] {
    static REDACTIONS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
        vec![
            (
                Regex::new(r"(?i)\b(authorization\s*[:=]\s*(?:bearer\s+|basic\s+)?)([^\s,;]+)")
                    .unwrap(),
                "${1}***",
            ),
            (
                Regex::new(
                    r#"(?i)\b(password|passwd|pwd|token|secret|api[-_]?key|access[-_]?key|refresh[-_]?token|smtp[-_]?password|invite[-_]?code|invitation[-_]?code)(\s*[:=]\s*)("[^"\r\n]*"|'[^'\r\n]*'|[^\s,;]+)"#,
                )
                .unwrap(),
                "${1}${2}***",
            ),
            (
                Regex::new(r"(?i)\b(cookie\s*[:=]\s*)([^\s;,]+)").unwrap(),
                "${1}***",
            ),
            (Regex::new(r"(?i)\binvite-[A-Z0-9]{4,}\b").unwrap(), "***"),
            (
                Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b").unwrap(),
                "***",
            ),
            (
                Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b").unwrap(),
                "***@***.***",
            ),
        ]
    });
    &REDACTIONS
}

pub fn is_nginx_noise(line: &str) -> bool {
    if !NGINX_LOG_PREFIX.is_match(line) {
        return false;
    }
    if NGINX_ERROR_MARK.is_match(line) {
        return false;
    }
    let Some(caps) = NGINX_ACCESS.captures(line) else {
        return false;
    };
    let path = caps.get(1).unwrap().as_str();
    let status: u32 = caps.get(2).unwrap().as_str().parse().unwrap_or(0);
    if status >= 500 {
        return false;
    }
    if STATIC_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return true;
    }
    if status == 304 {
        return true;
    }
    status == 200 && STATIC_EXT.is_match(path)
}

pub fn redact_log_line(line: &str) -> String {
    let mut line = line.to_string();
    for (pattern, repl) in log_redactions() {
        line = pattern.replace_all(&line, *repl).into_owned();
    }
    line
}

pub fn supported_arch(machine: &str) -> Option<&'static str> {
    match machine.to_lowercase().as_str() {
        "x86_64" | "amd64" => Some("AMD64"),
        "aarch64" | "arm64" => Some("ARM64"),
        _ => None,
    }
}

pub const GROUP_OPTIONS: [(&str, &str); 3] = [
    ("normal — 普通用户", "normal"),
    ("admin — 管理员", "admin"),
    ("max — 超级管理员", "max"),
];
pub const STATUS_OPTIONS: [(&str, &str); 2] =
    [("active — 正常", "active"), ("banned — 封禁", "banned")];

// ---- 路径常量（HOME 可被 PYLAI_HOME 覆盖） ----
static HOME: OnceLock<PathBuf> = OnceLock::new();

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

pub fn home() -> &'static PathBuf {
    HOME.get_or_init(|| {
        let raw = std::env::var("PYLAI_HOME").unwrap_or_else(|_| "~/.pylai".to_string());
        expand_tilde(&raw)
    })
}

pub fn state_file() -> PathBuf {
    home().join("state.json")
}
pub fn config_dir() -> PathBuf {
    home().join("config")
}
pub fn config_file() -> PathBuf {
    config_dir().join("pylai.toml")
}
pub fn nginx_conf_dir() -> PathBuf {
    config_dir().join("nginx.d")
}
pub fn nginx_conf_file() -> PathBuf {
    nginx_conf_dir().join("default.conf")
}
pub fn nginx_main_file() -> PathBuf {
    config_dir().join("nginx.main.conf")
}
pub fn legacy_nginx_conf_file() -> PathBuf {
    config_dir().join("nginx.conf")
}
pub fn cert_dir() -> PathBuf {
    config_dir().join("certs")
}
pub const CONTAINER_CERT_DIR: &str = "/etc/pylai/certs";
pub fn data_dir() -> PathBuf {
    home().join("data")
}
pub fn backup_dir() -> PathBuf {
    home().join("backups")
}
pub fn host_nginx_file() -> PathBuf {
    home().join("host-nginx.conf")
}
pub fn default_download_dir() -> PathBuf {
    home().join("downloads")
}
pub fn override_file() -> PathBuf {
    home().join("docker-compose.override.yml")
}

// ============================================================================
// 通用工具
// ============================================================================
pub fn out(message: impl AsRef<str>) {
    if crate::tui::push_line(message.as_ref()) {
        return;
    }
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(message.as_ref().as_bytes());
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
}

pub fn fmt_write(s: &str) {
    if crate::tui::push_fragment(s) {
        return;
    }
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(s.as_bytes());
    let _ = stdout.flush();
}

pub fn is_stdout_tty() -> bool {
    unsafe { libc::isatty(libc::STDOUT_FILENO) == 1 }
}

pub fn is_stdin_tty() -> bool {
    unsafe { libc::isatty(libc::STDIN_FILENO) == 1 }
}

/// 菜单重绘前清空当前屏幕（保留终端滚动缓冲区之外的历史，避免菜单反复堆叠膨胀）。
pub fn clear_screen() {
    if crate::tui::push_line("") {
        return;
    }
    if is_stdout_tty() && is_stdin_tty() {
        fmt_write("\x1b[H\x1b[2J");
    }
}

pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    for u in UNITS {
        if v < 1024.0 || u == "GB" {
            return if u == "B" {
                format!("{n} B")
            } else {
                format!("{v:.1} {u}")
            };
        }
        v /= 1024.0;
    }
    format!("{n} B")
}

/// 字节进度：交互终端进入 Ratatui 面板原地重绘，非 TTY 每 20% 打一行；小于 512KB 不启用。
pub struct Progress {
    label: String,
    total: u64,
    scope: Option<crate::tui::TransferScope>,
    active: bool,
    milestone: u64,
}

impl Progress {
    pub fn new(label: &str, total: u64) -> Self {
        Self::with_active(label, total, total >= 512 * 1024)
    }

    pub fn new_indeterminate(label: &str) -> Self {
        Self::with_active(label, 0, true)
    }

    fn with_active(label: &str, total: u64, active: bool) -> Self {
        let scope = if active {
            let scope = crate::tui::start_transfer(label);
            if let Some(s) = &scope {
                s.set(0, total);
            }
            scope
        } else {
            None
        };
        Progress {
            label: label.to_string(),
            total,
            scope,
            active,
            milestone: 0,
        }
    }

    pub fn set(&mut self, done: u64) {
        self.draw(done, false);
    }

    fn draw(&mut self, done: u64, _force: bool) {
        if !self.active {
            return;
        }
        if let Some(scope) = &self.scope {
            scope.set(done, self.total);
            return;
        }
        if self.total == 0 {
            return;
        }
        if is_stdout_tty() {
            return;
        }
        let pct = (done as f64 * 100.0 / self.total as f64).min(100.0);
        let m = (pct as u64) / 20;
        if m > self.milestone || done >= self.total {
            self.milestone = m;
            out(format!("{} {}%", self.label, m.min(5) * 20));
        }
    }

    pub fn finish(mut self, msg: &str) {
        self.active = false;
        if let Some(scope) = self.scope.take() {
            scope.finish(msg);
        } else if !msg.is_empty() {
            out(msg);
        }
    }

    pub fn clear(mut self) {
        self.active = false;
        if let Some(scope) = self.scope.take() {
            scope.clear();
        }
    }
}

/// 统一步骤进度前缀：`[i/n] name`
pub fn step_line(idx: usize, total: usize, name: &str) {
    if crate::tui::set_step(idx, total, name) {
        return;
    }
    out(format!("[{idx}/{total}] {name}"));
}

/// 统一编号选择器：回车取 default（0 起），b 返回 None，q 按 allow_quit 退出进程或取消。
pub fn choose_index(
    title: &str,
    labels: &[String],
    default: usize,
    allow_quit: bool,
) -> Option<usize> {
    out(format!("\n{title}"));
    for (i, label) in labels.iter().enumerate() {
        out(format!("  {}. {label}", i + 1));
    }
    out(if allow_quit {
        "  b. 返回  q. 退出"
    } else {
        "  b. 取消"
    });
    loop {
        fmt_write("› ");
        let mut buf = String::new();
        match io::stdin().read_line(&mut buf) {
            Ok(0) => return None,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                SIGINT_FLAG.store(false, Ordering::SeqCst);
                continue;
            }
            Err(_) => return None,
            Ok(_) => {}
        }
        let raw = buf.trim().to_lowercase();
        match raw.as_str() {
            "b" | "back" => return None,
            "q" | "quit" | "exit" => {
                if allow_quit {
                    std::process::exit(0);
                }
                return None;
            }
            "" => {
                if default < labels.len() {
                    return Some(default);
                }
            }
            _ => {
                if let Ok(n) = raw.parse::<usize>()
                    && (1..=labels.len()).contains(&n)
                {
                    return Some(n - 1);
                }
            }
        }
        out("输入无效。");
    }
}

/// epoch 秒 → `%Y-%m-%dT%H:%M:%SZ`（UTC）
pub fn fmt_iso(epoch_secs: i64) -> String {
    let days = epoch_secs.div_euclid(86400);
    let secs = epoch_secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    // Howard Hinnant 的 days-from-civil 逆算法
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn utc_now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    fmt_iso(secs)
}

pub fn ensure_home() {
    for p in [
        config_dir(),
        nginx_conf_dir(),
        cert_dir(),
        data_dir(),
        backup_dir(),
    ] {
        let _ = fs::create_dir_all(&p);
    }
}

pub fn atomic_write(path: &Path, content: &str, mode: u32) -> MResult<()> {
    use std::os::unix::fs::PermissionsExt;
    ensure_home();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{}.tmp-{}", name, std::process::id()));
    let result = (|| -> MResult<()> {
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(content.as_bytes())?;
            f.flush()?;
            f.sync_all()?;
        }
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp, path)?;
        // 与 Python 一致：replace 后显式 chmod，保证最终权限符合预期
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Python json.dumps(value, ensure_ascii=False)：TOML 字符串字面量用。
pub fn toml_str(value: impl AsRef<str>) -> String {
    serde_json::to_string(value.as_ref()).unwrap_or_else(|_| "\"\"".to_string())
}

pub fn toml_list(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(toml_str).collect();
    format!("[{}]", items.join(", "))
}

pub fn mask_config_text(text: &str) -> String {
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| SECRET_LINE.replace(line, "${1}\"***\"").into_owned())
        .collect();
    let mut joined = lines.join("\n");
    if !text.ends_with('\n') {
        joined.pop();
    }
    joined
}

// ============================================================================
// 子进程
// ============================================================================
pub struct CmdResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Python subprocess.run 等价：捕获输出、可选超时、可选 stdin。
pub fn run(
    cmd: &[String],
    check: bool,
    timeout: Option<u64>,
    stdin_data: Option<&str>,
) -> MResult<CmdResult> {
    run_internal(cmd, check, timeout, stdin_data, false)
}

/// 与 run 相同，但在任务 TUI 活跃时将子进程 stdout/stderr 实时汇入日志面板。
pub fn run_live(
    cmd: &[String],
    check: bool,
    timeout: Option<u64>,
    stdin_data: Option<&str>,
) -> MResult<CmdResult> {
    run_internal(cmd, check, timeout, stdin_data, true)
}

fn read_child_output<R: io::Read>(pipe: Option<R>, tag: &str, live: bool) -> String {
    let mut buf = Vec::new();
    if let Some(p) = pipe {
        if live {
            let mut reader = io::BufReader::new(p);
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        buf.extend_from_slice(&line);
                        let text = String::from_utf8_lossy(&line);
                        for l in text.lines() {
                            crate::tui::push_line(&format!("{tag}{l}"));
                        }
                    }
                }
            }
        } else {
            let mut p = p;
            let _ = p.read_to_end(&mut buf);
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn run_internal(
    cmd: &[String],
    check: bool,
    timeout: Option<u64>,
    stdin_data: Option<&str>,
    live_logs: bool,
) -> MResult<CmdResult> {
    use std::os::unix::process::CommandExt;
    let live = live_logs && crate::tui::is_active();
    let mut command = Command::new(&cmd[0]);
    command.args(&cmd[1..]);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.process_group(0);
    if stdin_data.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(ManageError(format!("未找到命令: {}", cmd[0])));
        }
        Err(e) => return Err(e.into()),
    };
    let pid = child.id() as i32;
    ACTIVE_PGID.store(pid, Ordering::SeqCst);
    if let Some(data) = stdin_data
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(data.as_bytes());
    }
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let h_out = thread::spawn(move || read_child_output(stdout_pipe, "", live));
    let h_err = thread::spawn(move || read_child_output(stderr_pipe, "[stderr] ", live));

    let deadline = timeout.map(|t| Instant::now() + Duration::from_secs(t));
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(-1),
            Ok(None) => {
                if let Some(dl) = deadline
                    && Instant::now() >= dl
                {
                    unsafe {
                        libc::killpg(pid, libc::SIGKILL);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    ACTIVE_PGID.store(0, Ordering::SeqCst);
                    let _ = h_out.join();
                    let _ = h_err.join();
                    return Err(ManageError(format!("命令超时: {}", cmd.join(" "))));
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                ACTIVE_PGID.store(0, Ordering::SeqCst);
                return Err(e.into());
            }
        }
    };
    ACTIVE_PGID.store(0, Ordering::SeqCst);
    let interrupted = SIGINT_FLAG.swap(false, Ordering::SeqCst);
    let stdout = h_out.join().unwrap_or_default();
    let stderr = h_err.join().unwrap_or_default();

    if interrupted {
        return Err(ManageError("操作已被 Ctrl+C 中断。".to_string()));
    }
    if check && code != 0 {
        let raw_detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else if !stdout.trim().is_empty() {
            stdout.trim()
        } else {
            ""
        };
        let msg = if raw_detail.is_empty() {
            format!("命令失败: {}", cmd.join(" "))
        } else {
            let detail: String = {
                let rev: String = raw_detail.chars().rev().take(4000).collect();
                rev.chars().rev().collect()
            };
            format!("命令失败（退出码 {code}）:\n{detail}")
        };
        return Err(ManageError(msg));
    }
    Ok(CmdResult {
        code,
        stdout,
        stderr,
    })
}

pub fn cmd(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

pub fn which(binary: &str) -> Option<PathBuf> {
    let path_env = std::env::var("PATH").unwrap_or_default();
    for dir in path_env.split(':') {
        if dir.is_empty() {
            continue;
        }
        let candidate = Path::new(dir).join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn host_arch() -> MResult<&'static str> {
    let machine = std::env::consts::ARCH;
    supported_arch(machine).ok_or_else(|| {
        ManageError(format!(
            "不支持的主机架构: {}。支持的架构: AMD64, ARM64。",
            machine
        ))
    })
}

pub fn discover_tars() -> Vec<PathBuf> {
    let mut tars: Vec<PathBuf> = match std::env::current_dir() {
        Ok(cwd) => match fs::read_dir(&cwd) {
            Ok(entries) => entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .map(|n| {
                            n.to_string_lossy().starts_with("Pylai-")
                                && n.to_string_lossy().ends_with(".tar")
                        })
                        .unwrap_or(false)
                        && TAR_PATTERN.is_match(&p.file_name().unwrap().to_string_lossy())
                })
                .collect(),
            Err(_) => Vec::new(),
        },
        Err(_) => Vec::new(),
    };
    tars.sort();
    tars
}

pub type TarMeta = (String, String);

pub fn parse_tar(path: &Path) -> Option<TarMeta> {
    let name = path.file_name()?.to_string_lossy();
    let caps = TAR_PATTERN.captures(&name)?;
    Some((
        caps.get(1)?.as_str().to_string(),
        caps.get(2)?.as_str().to_string(),
    ))
}

pub fn parse_env_file(path: &Path) -> MResult<EnvMap> {
    if !path.is_file() {
        return Err(ManageError(format!(".env 文件不存在: {}", path.display())));
    }
    let text = fs::read_to_string(path)?;
    let mut env = EnvMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || !line.contains('=') {
            continue;
        }
        let (key, value) = line.split_once('=').unwrap();
        let value = value.trim().trim_matches('"').trim_matches('\'');
        env.insert(key.trim().to_string(), value.to_string());
    }
    Ok(env)
}

pub fn nested_get<'a>(data: &'a Value, key_path: &str) -> Option<&'a Value> {
    let mut current = data;
    for key in key_path.split('.') {
        {
            let v = current.get(key)?;
            current = v
        }
    }
    Some(current)
}

pub fn as_int(value: Option<&Value>, default: i64) -> i64 {
    match value {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(default),
        _ => default,
    }
}

pub fn env_bool(value: Option<&String>) -> bool {
    value
        .map(|v| matches!(v.to_lowercase().as_str(), "true" | "1" | "yes"))
        .unwrap_or(false)
}

pub fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

/// 轻量 URL 校验/解析（http/https + 主机名），等价 Python urlparse 语义子集。
pub struct UrlParts {
    pub host: String,
}

pub fn parse_url(value: &str) -> Option<UrlParts> {
    let (scheme, rest) = value.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let rest = rest.trim_start_matches('/');
    // host:port 截取（到 path/query/fragment 为止）
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..host_end];
    let host = if let Some(inner) = authority
        .strip_prefix('[')
        .and_then(|a| a.split(']').next())
    {
        inner.to_string()
    } else {
        authority.split(':').next().unwrap_or("").to_string()
    };
    if host.is_empty() {
        return None;
    }
    Some(UrlParts {
        host: host.to_lowercase(),
    })
}

pub fn is_valid_url(value: &str) -> bool {
    parse_url(value).is_some()
}

pub fn is_valid_ip(value: &str) -> bool {
    value.parse::<IpAddr>().is_ok()
}

pub fn is_valid_cidr(value: &str) -> bool {
    if !value.contains('/') {
        return false;
    }
    let (ip_part, prefix_part) = match value.split_once('/') {
        Some(v) => v,
        None => return false,
    };
    let ip: IpAddr = match ip_part.parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    let prefix: u32 = match prefix_part.parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    let max = match ip {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    };
    prefix <= max
}

pub fn port_in_use(port: u16) -> bool {
    // 与 Python 一致：优先 TCP 绑定测试，回退 UDP 探测
    if TcpListener::bind(("127.0.0.1", port)).is_ok() {
        return false;
    }
    UdpSocket::bind(("127.0.0.1", port)).is_err()
}

pub fn token_hex(nbytes: usize) -> String {
    let mut bytes = vec![0u8; nbytes];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut bytes);
    hex::encode(bytes)
}

pub fn token_urlsafe(nbytes: usize) -> String {
    let mut bytes = vec![0u8; nbytes];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut bytes);
    base64_url_nopad(&bytes)
}

fn base64_url_nopad(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((data.len() * 4).div_ceil(3));
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).map(|b| *b as u32).unwrap_or(0);
        let b2 = chunk.get(2).map(|b| *b as u32).unwrap_or(0);
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(n & 63) as usize] as char);
        }
    }
    out
}

pub fn check_weak_secrets(answers: &InstallAnswers) -> MResult<()> {
    for (label, secret) in [
        ("数据库密码", answers.db_password.as_str()),
        ("Redis 密码", answers.redis_password.as_str()),
    ] {
        if WEAK_SECRETS.contains(&secret.trim().to_lowercase().as_str()) {
            return Err(ManageError(format!(
                "{} 为已知弱值，拒绝启动。请使用随机生成的强密码",
                label
            )));
        }
    }
    Ok(())
}

pub fn validate_answers(answers: &InstallAnswers) -> MResult<()> {
    if !is_valid_url(&answers.public_url) {
        return Err(ManageError(format!(
            "对外访问地址不是合法 URL: {}",
            answers.public_url
        )));
    }
    if !(1..=65535).contains(&answers.public_port) || !(1..=65535).contains(&answers.api_port) {
        return Err(ManageError(format!(
            "端口越界: public={} api={}",
            answers.public_port, answers.api_port
        )));
    }
    if answers.public_port == answers.api_port {
        return Err(ManageError("对外端口与 API 端口不能相同".to_string()));
    }
    for ip in &answers.trusted_proxies {
        if !is_valid_ip(ip) {
            return Err(ManageError(format!("可信代理 IP 非法: {ip}")));
        }
    }
    for cidr in &answers.trusted_networks {
        if !is_valid_cidr(cidr) {
            return Err(ManageError(format!("可信代理 CIDR 非法: {cidr}")));
        }
    }
    for origin in answers.cors_origins() {
        if !is_valid_url(&origin) {
            return Err(ManageError(format!("CORS Origin 非法: {origin}")));
        }
    }
    // 端口占用预检（仅提示，不阻断，避免误判）
    for (label, port) in [
        ("对外端口", answers.public_port),
        ("API 端口", answers.api_port),
    ] {
        if port_in_use(port as u16) {
            out(format!(
                "[警告] {} {} 在本机已被占用，启动可能失败，请先释放或更换端口。",
                label, port
            ));
        }
    }
    check_weak_secrets(answers)
}

// ============================================================================
// TomlText 定点替换
// ============================================================================
pub(crate) fn toml_section_span(text: &str, marker: &str) -> Option<(usize, usize)> {
    let start = text.find(marker)?;
    let after = start + marker.len();
    let rest = &text[after..];
    static NEXT_SECTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*\[").unwrap());
    let end = after
        + NEXT_SECTION
            .find(rest)
            .map(|m| m.start())
            .unwrap_or(rest.len());
    Some((start, end))
}

pub fn replace_toml_block_value(
    text: &str,
    marker: &str,
    key: &str,
    value: &str,
) -> MResult<String> {
    let (start, end) = toml_section_span(text, marker)
        .ok_or_else(|| ManageError(format!("未找到 TOML 段落: {marker}")))?;
    let block = &text[start..end];
    let pattern = Regex::new(&format!(r"(?m)^(\s*{}\s*=\s*).*$", regex::escape(key)))
        .map_err(|e| ManageError(e.to_string()))?;

    let new_block = if pattern.is_match(block) {
        pattern
            .replace(block, |caps: &Captures| format!("{}{}", &caps[1], value))
            .into_owned()
    } else {
        format!("{}{} = {}\n", block.trim_end_matches('\n'), key, value)
    };
    Ok(format!("{}{}{}", &text[..start], new_block, &text[end..]))
}

pub struct TomlText {
    pub text: String,
}

impl TomlText {
    pub fn new(text: impl Into<String>) -> Self {
        TomlText { text: text.into() }
    }

    pub fn set(
        &mut self,
        marker: &str,
        key: &str,
        value: &str,
        required: bool,
    ) -> MResult<&mut Self> {
        if required || self.text.contains(marker) {
            self.text = replace_toml_block_value(&self.text, marker, key, value)?;
        }
        Ok(self)
    }

    pub fn set_many<K: AsRef<str>, V: AsRef<str>>(
        &mut self,
        marker: &str,
        values: &[(K, V)],
    ) -> MResult<&mut Self> {
        for (key, value) in values {
            self.set(marker, key.as_ref(), value.as_ref(), false)?;
        }
        Ok(self)
    }

    pub fn strip_line(&mut self, pattern: &Regex) -> &mut Self {
        self.text = pattern.replace_all(&self.text, "").into_owned();
        self.text = self.text.replace("\r\n", "\n");
        self
    }
}

/// 存量 pylai.toml 的 [OpenIddict.Scopes] 旧键名迁移为 scope 标准名（profileBasic→profile 等）。
/// 只改键名不动值，逐行定点替换以保留注释；无旧键时返回 None（零改动）。新键已存在时丢弃旧键行。
fn migrate_legacy_scope_keys(text: &str) -> Option<String> {
    const RENAMED: [(&str, &str); 3] = [
        ("profileBasic", "profile"),
        ("profileMail", "email"),
        ("profileRole", "roles"),
    ];

    fn key_of(line: &str) -> Option<&str> {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') || trimmed.starts_with('[') {
            return None;
        }
        let eq = trimmed.find('=')?;
        Some(trimmed[..eq].trim().trim_matches('"').trim_matches('\''))
    }

    let (start, end) = toml_section_span(text, "[OpenIddict.Scopes]")?;
    let block = &text[start..end];
    let keys: Vec<&str> = block.lines().filter_map(key_of).collect();
    if !keys.iter().any(|k| RENAMED.iter().any(|(old, _)| old == k)) {
        return None;
    }

    let mut migrated = String::with_capacity(block.len());
    for line in block.split_inclusive('\n') {
        match key_of(line).and_then(|k| RENAMED.iter().find(|(old, _)| *old == k)) {
            Some((_, new)) if keys.contains(new) => {}
            Some((_, new)) => {
                let trimmed = line.trim_start();
                let indent = &line[..line.len() - trimmed.len()];
                let eq = trimmed.find('=').unwrap_or(trimmed.len());
                let rest = &trimmed[trimmed[..eq].trim_end().len()..];
                migrated.push_str(indent);
                migrated.push_str(new);
                migrated.push_str(rest);
            }
            None => migrated.push_str(line),
        }
    }
    Some(format!("{}{}{}", &text[..start], migrated, &text[end..]))
}

/// 读取配置文件并顺带把旧 scope 键名迁移落盘（原子写 + 0600）；无旧键时不写文件。
pub(crate) fn read_migrated_text(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let migrated = migrate_legacy_scope_keys(&text);
    if let Some(migrated) = migrated.as_ref() {
        if let Err(e) = atomic_write(path, migrated, 0o600) {
            out(format!(
                "[警告] scope 标准名迁移写入 {} 失败：{e}",
                path.display()
            ));
        }
    }
    Some(migrated.unwrap_or(text))
}

// ============================================================================
// 交互输入
// ============================================================================
pub static SIGINT_FLAG: AtomicBool = AtomicBool::new(false);
pub static ACTIVE_PGID: AtomicI32 = AtomicI32::new(0);

extern "C" fn sigint_handler(_sig: libc::c_int) {
    SIGINT_FLAG.store(true, Ordering::SeqCst);
    let pgid = ACTIVE_PGID.load(Ordering::SeqCst);
    if pgid > 0 {
        unsafe {
            libc::killpg(pgid, libc::SIGTERM);
        }
    }
}

pub fn setup_sigint() {
    unsafe {
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = sigint_handler as *const () as usize;
        act.sa_flags = 0; // 不设置 SA_RESTART：慢速调用被 EINTR 打断
        libc::sigaction(libc::SIGINT, &act, std::ptr::null_mut());
    }
}

/// 读取一行；EOF/被信号打断时按 Python ask() 语义输出“已退出。”并以 0 退出。
fn read_line_or_exit() -> String {
    let mut buf = String::new();
    match io::stdin().read_line(&mut buf) {
        Ok(0) => {
            out("\n已退出。");
            std::process::exit(0);
        }
        Ok(_) => buf,
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {
            out("\n已退出。");
            std::process::exit(0);
        }
        Err(e) => {
            out(format!("输入错误: {e}"));
            std::process::exit(0);
        }
    }
}

fn read_line_secret(prompt: &str) -> String {
    fmt_write(prompt);
    let is_tty = unsafe { libc::isatty(libc::STDIN_FILENO) } == 1;
    if is_tty {
        unsafe {
            let mut term: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut term) == 0 {
                let mut hidden = term;
                hidden.c_lflag &= !libc::ECHO;
                if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &hidden) == 0 {
                    let line = read_line_or_exit();
                    libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &term);
                    out("");
                    return line;
                }
            }
        }
    }
    read_line_or_exit()
}

pub fn ask(prompt: &str, default: Option<&str>, secret: bool, allow_blank: bool) -> String {
    let default_hint = match default {
        Some(d) if !d.is_empty() => format!(" [{d}]"),
        _ => String::new(),
    };
    let prompt_line = format!("{prompt}{default_hint} › ");
    loop {
        let raw = if secret {
            read_line_secret(&prompt_line)
        } else {
            fmt_write(&prompt_line);
            read_line_or_exit()
        };
        let value = raw.trim().to_string();
        if !value.is_empty() {
            return value;
        }
        if let Some(d) = default {
            return d.to_string();
        }
        if allow_blank {
            return String::new();
        }
        out("不能为空。");
    }
}

pub fn ask_bool(prompt: &str, default: bool) -> bool {
    let hint = if default { "Y/n" } else { "y/N" };
    loop {
        fmt_write(&format!("{prompt} ({hint}) › "));
        let raw = read_line_or_exit().trim().to_lowercase();
        if raw.is_empty() {
            return default;
        }
        match raw.as_str() {
            "y" | "yes" | "1" | "true" => return true,
            "n" | "no" | "0" | "false" => return false,
            _ => out("请输入 y 或 n。"),
        }
    }
}

pub fn ask_int(prompt: &str, default: i64, minimum: i64, maximum: i64) -> i64 {
    loop {
        let raw = ask(prompt, Some(&default.to_string()), false, false);
        if let Ok(value) = raw.trim().parse::<i64>()
            && (minimum..=maximum).contains(&value)
        {
            return value;
        }
        out(format!("请输入 {minimum}-{maximum} 之间的数字。"));
    }
}

pub fn confirm_danger(text: &str, required_word: &str) -> bool {
    out(format!("危险操作：{text}"));
    ask(&format!("请输入 {required_word} 确认"), None, false, false) == required_word
}

pub fn reveal_credentials(credentials: &[(String, String)], yes_mode: bool) -> MResult<()> {
    if credentials.is_empty() {
        return Ok(());
    }
    let cred_file = home().join(".install-credentials");
    ensure_home();
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&cred_file)?;
        for (label, value) in credentials {
            writeln!(f, "{label}: {value}")?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cred_file, fs::Permissions::from_mode(0o600))?;
    }

    if yes_mode {
        return Ok(());
    }

    for (label, value) in credentials {
        out(format!("  {label}: {value}"));
    }
    out("  请妥善保存以上凭据；按 Enter 后将清除本次显示。");
    // 按 Enter 继续（EOF/中断则直接跳过清屏）
    let mut buf = String::new();
    if io::stdin().read_line(&mut buf).is_ok() {
        let lines = 2 + credentials.len();
        fmt_write(&format!("\x1b[{lines}F\x1b[J"));
        out("  [凭据已隐藏，如需查看请检查 ~/.pylai/.install-credentials]");
    }
    Ok(())
}

// ============================================================================
// 密码策略
// ============================================================================
#[derive(Clone, Debug)]
pub struct PasswordPolicy {
    pub required_length: i64,
    pub admin_required_length: i64,
    pub require_digit: bool,
    pub require_lowercase: bool,
    pub require_uppercase: bool,
    pub require_non_alphanumeric: bool,
    #[allow(dead_code)]
    pub check_breached_passwords: bool,
}

pub fn read_password_policy() -> PasswordPolicy {
    let mut policy = PasswordPolicy {
        required_length: 12,
        admin_required_length: 14,
        require_digit: true,
        require_lowercase: false,
        require_uppercase: false,
        require_non_alphanumeric: false,
        check_breached_passwords: true,
    };
    let path = config_file();
    if !path.is_file() {
        return policy;
    }
    let Ok(text) = fs::read_to_string(&path) else {
        return policy;
    };
    let Ok(data) = text.parse::<toml::Value>() else {
        return policy;
    };
    let data = ManagerConfig::json_of_toml(data);
    let Some(pwd) = nested_get(&data, "Identity.Password") else {
        return policy;
    };
    policy.required_length = as_int(nested_get(pwd, "RequiredLength"), policy.required_length);
    policy.admin_required_length = as_int(
        nested_get(pwd, "AdminRequiredLength"),
        policy.admin_required_length,
    );
    policy.require_digit = nested_get(pwd, "RequireDigit")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    policy.require_lowercase = nested_get(pwd, "RequireLowercase")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    policy.require_uppercase = nested_get(pwd, "RequireUppercase")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    policy.require_non_alphanumeric = nested_get(pwd, "RequireNonAlphanumeric")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    policy
}

pub fn validate_password_local(
    password: &str,
    policy: &PasswordPolicy,
    privileged: bool,
) -> Vec<String> {
    let mut errors = Vec::new();
    if password.is_empty() {
        errors.push("密码不能为空。".to_string());
        return errors;
    }
    let required = if privileged {
        policy.admin_required_length
    } else {
        policy.required_length
    };
    if (password.chars().count() as i64) < required {
        errors.push(format!("密码长度至少为 {required} 个字符。"));
    }
    if policy.require_digit && !password.chars().any(|c| c.is_numeric()) {
        errors.push("密码必须包含数字。".to_string());
    }
    if policy.require_lowercase && !password.chars().any(|c| c.is_lowercase()) {
        errors.push("密码必须包含小写字母。".to_string());
    }
    if policy.require_uppercase && !password.chars().any(|c| c.is_uppercase()) {
        errors.push("密码必须包含大写字母。".to_string());
    }
    if policy.require_non_alphanumeric && password.chars().all(|c| c.is_alphanumeric()) {
        errors.push("密码必须包含非字母数字字符。".to_string());
    }
    errors
}

// ============================================================================
// SMTP / 账号模型
// ============================================================================
#[derive(Clone, Debug)]
pub struct SmtpSettings {
    pub host: String,
    pub port: i64,
    pub security: String,
    pub user: String,
    pub password: String,
    pub sender: String,
}

impl Default for SmtpSettings {
    fn default() -> Self {
        SmtpSettings {
            host: String::new(),
            port: 587,
            security: "StartTls".to_string(),
            user: String::new(),
            password: String::new(),
            sender: String::new(),
        }
    }
}

impl SmtpSettings {
    pub fn enabled(&self) -> bool {
        !self.host.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct SeedAccount {
    pub role: &'static str,
    pub email: String,
    pub password: String,
    pub display_name: String,
}

pub const SMTP_SECURITY_DESCRIPTIONS: [(&str, &str); 3] = [
    (
        "SslOnConnect",
        "SMTPS / 隐式 TLS（服务端从连接开始即 TLS，常见端口 465）",
    ),
    ("StartTls", "STARTTLS（先明文连接再升级 TLS，常见端口 587）"),
    ("None", "无加密（仅限可信内网，不推荐）"),
];

pub fn ask_smtp_security(default: &str) -> String {
    let options: [(&str, &str); 3] = [
        (
            "SslOnConnect — 隐式 TLS，465 端口通常选这个",
            "SslOnConnect",
        ),
        (
            "StartTls — STARTTLS，587 端口通常选这个（推荐）",
            "StartTls",
        ),
        ("None — 不加密，仅限可信内网", "None"),
    ];
    loop {
        out("SMTP 加密方式：");
        let mut default_index = 1usize;
        for (index, (label, value)) in options.iter().enumerate() {
            let marker = if *value == default {
                default_index = index + 1;
                " <="
            } else {
                ""
            };
            out(format!("  [{}] {label}{marker}", index + 1));
        }
        let raw = ask("请选择", Some(&default_index.to_string()), false, false);
        if let Ok(index) = raw.trim().parse::<usize>()
            && (1..=options.len()).contains(&index)
        {
            return options[index - 1].1.to_string();
        }
        out("选择无效。\n");
    }
}

pub fn configure_smtp_interactive() -> Option<SmtpSettings> {
    if !ask_bool("配置 SMTP 邮件发送？", false) {
        return None;
    }
    let host = ask("SMTP 服务器", None, false, false);
    let (port, security) = loop {
        out("\nSMTP 端口（请按邮件服务商文档选择）：");
        out("  [1] 465 — SMTPS / 隐式 TLS（阿里云企业邮箱等）");
        out("  [2] 587 — STARTTLS（通用推荐）");
        out("  [3] 25  — 无加密（不推荐）");
        out("  [4] 自定义端口");
        let raw = ask("请选择", Some("2"), false, false);
        let (p, sec) = match raw.trim() {
            "1" => (465, "SslOnConnect".to_string()),
            "2" => (587, "StartTls".to_string()),
            "3" => (25, "None".to_string()),
            "4" => (
                ask_int("SMTP 端口", 587, 1, 65535),
                ask_smtp_security("StartTls"),
            ),
            _ => {
                out("选择无效。\n");
                continue;
            }
        };
        out(format!("\n已选择 SMTP：{host}:{p}"));
        let desc = SMTP_SECURITY_DESCRIPTIONS
            .iter()
            .find(|(k, _)| *k == sec)
            .map(|(_, v)| *v)
            .unwrap_or("");
        out(format!("加密方式：{sec} — {desc}"));
        if ask_bool("确认以上端口与加密方式？", true) {
            break (p, sec);
        }
        out("");
    };
    let user = ask("SMTP 用户名（无认证可留空）", Some(""), false, true);
    let password = ask("SMTP 密码（无认证可留空）", Some(""), true, true);
    let sender = ask("发件人邮箱", None, false, false);
    Some(SmtpSettings {
        host,
        port,
        security,
        user,
        password,
        sender,
    })
}

pub fn ensure_signing_kek() -> MResult<PathBuf> {
    let path = cert_dir().join("signing-kek");
    if !path.is_file() {
        ensure_home();
        fs::write(&path, token_hex(32))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(path)
}

pub fn import_pfx(src: &Path, dest_name: &str) -> MResult<String> {
    if !src.is_file() {
        return Err(ManageError(format!("PFX 文件不存在: {}", src.display())));
    }
    ensure_home();
    let dest = cert_dir().join(dest_name);
    fs::copy(src, &dest)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o600))?;
    }
    Ok(format!("{CONTAINER_CERT_DIR}/{dest_name}"))
}

pub fn generate_encryption_pfx() -> MResult<(String, String)> {
    ensure_home();
    let host_pfx = cert_dir().join("encryption.pfx");
    let key_file = cert_dir().join("encryption-key.pem");
    let cert_file = cert_dir().join("encryption-cert.pem");
    let password = token_urlsafe(12);

    run(
        &cmd(&[
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            &key_file.to_string_lossy(),
            "-out",
            &cert_file.to_string_lossy(),
            "-days",
            "3650",
            "-subj",
            "/CN=Pylai Encryption",
        ]),
        true,
        Some(300),
        None,
    )?;
    run(
        &cmd(&[
            "openssl",
            "pkcs12",
            "-export",
            "-out",
            &host_pfx.to_string_lossy(),
            "-inkey",
            &key_file.to_string_lossy(),
            "-in",
            &cert_file.to_string_lossy(),
            "-passout",
            &format!("pass:{password}"),
        ]),
        true,
        Some(300),
        None,
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&host_pfx, fs::Permissions::from_mode(0o600))?;
    }
    let _ = fs::remove_file(&key_file);
    let _ = fs::remove_file(&cert_file);
    Ok((format!("{CONTAINER_CERT_DIR}/encryption.pfx"), password))
}

// ============================================================================
// InstallAnswers
// ============================================================================
#[derive(Clone, Debug)]
pub struct InstallAnswers {
    pub public_url: String,
    pub public_port: i64,
    pub api_port: i64,
    pub db_user: String,
    pub db_name: String,
    pub db_password: String,
    pub redis_password: String,
    pub invite_pepper: String,
    pub max_account: SeedAccount,
    pub admin_account: Option<SeedAccount>,
    pub user_account: Option<SeedAccount>,
    pub smtp: SmtpSettings,
    pub signing_pfx: String,
    pub signing_pfx_password: String,
    pub encryption_pfx: String,
    pub encryption_pfx_password: String,
    pub trusted_proxies: Vec<String>,
    pub trusted_networks: Vec<String>,
    pub extra_cors_origins: Vec<String>,
    pub mfa_for_admin: bool,
    pub mfa_webauthn_for_max: bool,
    /// 迁入安装：迁移包来源（本地路径或 http(s) URL）
    pub mpi_source: String,
}

impl Default for InstallAnswers {
    fn default() -> Self {
        InstallAnswers {
            public_url: "http://localhost:8080".to_string(),
            public_port: 8080,
            api_port: 5000,
            db_user: "pylai".to_string(),
            db_name: "pylai".to_string(),
            db_password: token_hex(16),
            redis_password: token_hex(16),
            invite_pepper: token_hex(32),
            max_account: SeedAccount {
                role: "max",
                email: "max@pylai.local".to_string(),
                password: String::new(),
                display_name: "Max User".to_string(),
            },
            admin_account: None,
            user_account: None,
            smtp: SmtpSettings::default(),
            signing_pfx: String::new(),
            signing_pfx_password: String::new(),
            encryption_pfx: String::new(),
            encryption_pfx_password: String::new(),
            trusted_proxies: vec!["127.0.0.1".to_string(), "::1".to_string()],
            trusted_networks: vec!["172.16.0.0/12".to_string()],
            extra_cors_origins: Vec::new(),
            mfa_for_admin: false,
            mfa_webauthn_for_max: false,
            mpi_source: String::new(),
        }
    }
}

impl InstallAnswers {
    pub fn origin(&self) -> String {
        self.public_url.trim_end_matches('/').to_string()
    }

    pub fn hostname(&self) -> String {
        parse_url(&self.public_url)
            .map(|u| u.host)
            .unwrap_or_else(|| "localhost".to_string())
    }

    pub fn is_https(&self) -> bool {
        self.origin().starts_with("https://")
    }

    pub fn cors_origins(&self) -> Vec<String> {
        let mut origins = vec![self.origin()];
        origins.extend(self.extra_cors_origins.clone());
        origins
    }

    pub fn allowed_hosts(&self) -> Vec<String> {
        let host = self.hostname();
        let mut hosts = vec![host.clone()];
        if !matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
            hosts.push("localhost".to_string());
            hosts.push("127.0.0.1".to_string());
        }
        hosts
    }

    pub fn account(&self, role: &str) -> SeedAccount {
        match role {
            "max" => self.max_account.clone(),
            "admin" => self.admin_account.clone().unwrap_or(SeedAccount {
                role: "admin",
                email: String::new(),
                password: String::new(),
                display_name: "Administrator".to_string(),
            }),
            _ => self.user_account.clone().unwrap_or(SeedAccount {
                role: "user",
                email: String::new(),
                password: String::new(),
                display_name: "Test User".to_string(),
            }),
        }
    }

    pub fn env_lines(&self) -> Vec<String> {
        vec![
            format!("PYLAI_PUBLIC_PORT={}", self.public_port),
            format!("PYLAI_API_PORT={}", self.api_port),
            format!("PYLAI_DB_USER={}", self.db_user),
            format!("PYLAI_DB_PASSWORD={}", self.db_password),
            format!("PYLAI_DB_NAME={}", self.db_name),
            format!("PYLAI_REDIS_PASSWORD={}", self.redis_password),
        ]
    }

    pub fn to_template_context(&self) -> HashMap<String, String> {
        let db_connection_string = format!(
            "Host=postgres;Port=5432;Database={};Username={};Password={};Maximum Pool Size=20;Minimum Pool Size=0;Connection Idle Lifetime=60;Timeout=15;Command Timeout=30",
            self.db_name, self.db_user, self.db_password
        );
        let mut subs = HashMap::new();
        subs.insert("server_url".to_string(), "http://0.0.0.0:5000".to_string());
        subs.insert("frontend_url".to_string(), self.public_url.clone());
        subs.insert("db_connection_string".to_string(), db_connection_string);
        subs.insert("redis_password".to_string(), self.redis_password.clone());
        subs.insert("server_pepper".to_string(), self.invite_pepper.clone());
        subs.insert(
            "backup_dir".to_string(),
            "/var/lib/pylai/backups".to_string(),
        );
        subs.insert(
            "trusted_proxies".to_string(),
            toml_list(&self.trusted_proxies),
        );
        subs.insert(
            "trusted_networks".to_string(),
            toml_list(&self.trusted_networks),
        );
        subs.insert(
            "signing_key_file".to_string(),
            "/etc/pylai/certs/signing-kek".to_string(),
        );
        subs.insert(
            "allowed_origins".to_string(),
            toml_list(&self.cors_origins()),
        );
        subs.insert("issuer".to_string(), self.origin());
        subs.insert(
            "allowed_hosts".to_string(),
            toml_list(&self.allowed_hosts()),
        );
        subs.insert("relying_party_id".to_string(), self.hostname());
        subs.insert("mfa_origins".to_string(), toml_list(&self.cors_origins()));
        subs.insert("require_https".to_string(), self.is_https().to_string());
        subs.insert(
            "secure_policy".to_string(),
            if self.is_https() {
                "Always"
            } else {
                "SameAsRequest"
            }
            .to_string(),
        );
        subs.insert(
            "mfa_require_for_admin".to_string(),
            self.mfa_for_admin.to_string(),
        );
        subs.insert(
            "mfa_require_webauthn_for_max".to_string(),
            self.mfa_webauthn_for_max.to_string(),
        );

        for role in ["admin", "user", "max"] {
            let account = self.account(role);
            let prefix = format!("seed_{role}");
            subs.insert(format!("{prefix}_email"), account.email.clone());
            subs.insert(format!("{prefix}_password"), account.password.clone());
            subs.insert(
                format!("{prefix}_display_name"),
                if account.display_name.is_empty() {
                    title_case(role)
                } else {
                    account.display_name.clone()
                },
            );
        }

        let smtp_on = self.smtp.enabled();
        subs.insert(
            "smtp_from".to_string(),
            if smtp_on {
                self.smtp.sender.clone()
            } else {
                String::new()
            },
        );
        subs.insert(
            "smtp_host".to_string(),
            if smtp_on {
                self.smtp.host.clone()
            } else {
                String::new()
            },
        );
        subs.insert(
            "smtp_port".to_string(),
            if smtp_on {
                self.smtp.port.to_string()
            } else {
                "587".to_string()
            },
        );
        subs.insert(
            "smtp_security".to_string(),
            if smtp_on {
                self.smtp.security.clone()
            } else {
                "StartTls".to_string()
            },
        );
        subs.insert(
            "smtp_user".to_string(),
            if smtp_on {
                self.smtp.user.clone()
            } else {
                String::new()
            },
        );
        subs.insert(
            "smtp_password".to_string(),
            if smtp_on {
                self.smtp.password.clone()
            } else {
                String::new()
            },
        );
        subs.insert("signing_pfx_path".to_string(), self.signing_pfx.clone());
        subs.insert(
            "signing_pfx_password".to_string(),
            self.signing_pfx_password.clone(),
        );
        subs.insert(
            "encryption_pfx_path".to_string(),
            self.encryption_pfx.clone(),
        );
        subs.insert(
            "encryption_pfx_password".to_string(),
            self.encryption_pfx_password.clone(),
        );
        subs
    }

    pub fn credentials(&self) -> Vec<(String, String)> {
        let mut creds = vec![
            ("PostgreSQL 密码".to_string(), self.db_password.clone()),
            ("Redis 密码".to_string(), self.redis_password.clone()),
        ];
        for account in [
            &Some(self.max_account.clone()),
            &self.admin_account,
            &self.user_account,
        ]
        .into_iter()
        .flatten()
        {
            if !account.email.is_empty() && !account.password.is_empty() {
                creds.push((
                    format!("{} 账号 ({})", title_case(account.role), account.email),
                    account.password.clone(),
                ));
            }
        }
        if !self.encryption_pfx_password.is_empty() {
            creds.push((
                "加密证书密码".to_string(),
                self.encryption_pfx_password.clone(),
            ));
        }
        creds
    }

    pub fn auto_generated_accounts(&self) -> Vec<String> {
        [
            &Some(self.max_account.clone()),
            &self.admin_account,
            &self.user_account,
        ]
        .into_iter()
        .flatten()
        .filter(|a| !a.email.is_empty() && a.password.is_empty())
        .map(|a| title_case(a.role))
        .collect()
    }

    #[allow(clippy::field_reassign_with_default)]
    pub fn from_env(env: &EnvMap) -> Self {
        let mut answers = InstallAnswers::default();
        answers.public_url = env
            .get("PYLAI_PUBLIC_URL")
            .cloned()
            .unwrap_or_else(|| "http://localhost:8080".to_string());
        let origin = answers.origin();

        answers.max_account = SeedAccount {
            role: "max",
            email: env
                .get("PYLAI_MAX_EMAIL")
                .cloned()
                .unwrap_or_else(|| "max@pylai.local".into()),
            password: env.get("PYLAI_MAX_PASSWORD").cloned().unwrap_or_default(),
            display_name: "Max User".to_string(),
        };
        let admin_email = env.get("PYLAI_ADMIN_EMAIL").cloned().unwrap_or_default();
        answers.admin_account = if admin_email.is_empty() {
            None
        } else {
            Some(SeedAccount {
                role: "admin",
                email: admin_email,
                password: env.get("PYLAI_ADMIN_PASSWORD").cloned().unwrap_or_default(),
                display_name: "Administrator".to_string(),
            })
        };
        let user_email = env.get("PYLAI_USER_EMAIL").cloned().unwrap_or_default();
        answers.user_account = if user_email.is_empty() {
            None
        } else {
            Some(SeedAccount {
                role: "user",
                email: user_email,
                password: env.get("PYLAI_USER_PASSWORD").cloned().unwrap_or_default(),
                display_name: "Test User".to_string(),
            })
        };

        let smtp_host = env.get("PYLAI_SMTP_HOST").cloned().unwrap_or_default();
        answers.smtp = if smtp_host.is_empty() {
            SmtpSettings::default()
        } else {
            SmtpSettings {
                host: smtp_host,
                port: env
                    .get("PYLAI_SMTP_PORT")
                    .map(|v| v.parse().unwrap_or(587))
                    .unwrap_or(587),
                security: env
                    .get("PYLAI_SMTP_SECURITY")
                    .cloned()
                    .unwrap_or_else(|| "StartTls".into()),
                user: env.get("PYLAI_SMTP_USER").cloned().unwrap_or_default(),
                password: env.get("PYLAI_SMTP_PASSWORD").cloned().unwrap_or_default(),
                sender: env.get("PYLAI_SMTP_FROM").cloned().unwrap_or_default(),
            }
        };

        answers.public_port = env
            .get("PYLAI_PUBLIC_PORT")
            .and_then(|v| v.parse().ok())
            .unwrap_or(8080);
        answers.api_port = env
            .get("PYLAI_API_PORT")
            .and_then(|v| v.parse().ok())
            .unwrap_or(5000);
        answers.db_user = env
            .get("PYLAI_DB_USER")
            .cloned()
            .unwrap_or_else(|| "pylai".into());
        answers.db_name = env
            .get("PYLAI_DB_NAME")
            .cloned()
            .unwrap_or_else(|| "pylai".into());
        if let Some(v) = env.get("PYLAI_DB_PASSWORD") {
            answers.db_password = v.clone();
        }
        if let Some(v) = env.get("PYLAI_REDIS_PASSWORD") {
            answers.redis_password = v.clone();
        }
        answers.signing_pfx = env.get("PYLAI_SIGNING_PFX").cloned().unwrap_or_default();
        answers.signing_pfx_password = env
            .get("PYLAI_SIGNING_PFX_PASSWORD")
            .cloned()
            .unwrap_or_default();
        answers.encryption_pfx = env.get("PYLAI_ENCRYPTION_PFX").cloned().unwrap_or_default();
        answers.encryption_pfx_password = env
            .get("PYLAI_ENCRYPTION_PFX_PASSWORD")
            .cloned()
            .unwrap_or_default();
        answers.trusted_proxies = env
            .get("PYLAI_TRUSTED_PROXIES")
            .map(|v| split_csv(v))
            .unwrap_or_else(|| vec!["127.0.0.1".into(), "::1".into()]);
        answers.trusted_networks = env
            .get("PYLAI_TRUSTED_NETWORKS")
            .map(|v| split_csv(v))
            .unwrap_or_else(|| vec!["172.16.0.0/12".into()]);
        answers.extra_cors_origins = env
            .get("PYLAI_CORS_ORIGINS")
            .map(|v| split_csv(v))
            .unwrap_or_default()
            .into_iter()
            .filter(|x| x != &origin)
            .collect();
        answers.mfa_for_admin = env_bool(env.get("PYLAI_MFA_FOR_ADMIN"));
        answers.mfa_webauthn_for_max = env_bool(env.get("PYLAI_MFA_WEBAUTHN_FOR_MAX"));
        answers
    }

    #[allow(clippy::field_reassign_with_default)]
    pub fn from_mapping(data: &Value) -> Self {
        let mut answers = InstallAnswers::default();
        answers.public_url = data
            .get("public_url")
            .and_then(|v| v.as_str())
            .unwrap_or("http://localhost:8080")
            .to_string();
        let origin = answers.origin();

        answers.max_account = SeedAccount {
            role: "max",
            email: str_of(data, "max_email", "max@pylai.local"),
            password: str_of(data, "max_password", ""),
            display_name: "Max User".to_string(),
        };
        let admin_email = str_of(data, "admin_email", "");
        answers.admin_account = if admin_email.is_empty() {
            None
        } else {
            Some(SeedAccount {
                role: "admin",
                email: admin_email,
                password: str_of(data, "admin_password", ""),
                display_name: "Administrator".to_string(),
            })
        };
        let user_email = str_of(data, "user_email", "");
        answers.user_account = if user_email.is_empty() {
            None
        } else {
            Some(SeedAccount {
                role: "user",
                email: user_email,
                password: str_of(data, "user_password", ""),
                display_name: "Test User".to_string(),
            })
        };

        let smtp_enabled = data
            .get("smtp_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || data
                .get("smtp_host")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false);
        answers.smtp = if smtp_enabled {
            SmtpSettings {
                host: str_of(data, "smtp_host", ""),
                port: as_int(data.get("smtp_port"), 587),
                security: str_of(data, "smtp_security", "StartTls"),
                user: str_of(data, "smtp_user", ""),
                password: str_of(data, "smtp_password", ""),
                sender: str_of(data, "smtp_from", ""),
            }
        } else {
            SmtpSettings::default()
        };

        answers.public_port = as_int(data.get("public_port"), 8080);
        answers.api_port = as_int(data.get("api_port"), 5000);
        answers.db_user = str_of(data, "db_user", "pylai");
        answers.db_name = str_of(data, "db_name", "pylai");
        if let Some(v) = data.get("db_password").and_then(|v| v.as_str())
            && !v.is_empty()
        {
            answers.db_password = v.to_string();
        }
        if let Some(v) = data.get("redis_password").and_then(|v| v.as_str())
            && !v.is_empty()
        {
            answers.redis_password = v.to_string();
        }
        if let Some(v) = data.get("invite_pepper").and_then(|v| v.as_str())
            && !v.is_empty()
        {
            answers.invite_pepper = v.to_string();
        }
        answers.signing_pfx = str_of(data, "signing_pfx", "");
        answers.signing_pfx_password = str_of(data, "signing_pfx_password", "");
        answers.encryption_pfx = str_of(data, "encryption_pfx", "");
        answers.encryption_pfx_password = str_of(data, "encryption_pfx_password", "");
        answers.trusted_proxies = data
            .get("trusted_proxies")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        answers.trusted_networks = data
            .get("trusted_networks")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let cors_origins: Vec<String> = data
            .get("cors_origins")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        answers.extra_cors_origins = cors_origins.into_iter().filter(|x| x != &origin).collect();
        answers.mfa_for_admin = data
            .get("mfa_for_admin")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        answers.mfa_webauthn_for_max = data
            .get("mfa_webauthn_for_max")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        answers
    }

    pub fn collect_interactive() -> MResult<Self> {
        ensure_home();

        let public_url = ask(
            "对外访问地址（浏览器访问 Pylai 的 URL）",
            Some("http://localhost:8080"),
            false,
            false,
        );
        let public_port = ask_int("容器 80 映射到主机端口", 8080, 1, 65535);
        let api_port = ask_int(
            "后端 5000 映射到本机端口（仅绑定 127.0.0.1）",
            5000,
            1,
            65535,
        );

        out("\n-- 数据库 / Redis --");
        let db_user = ask("PostgreSQL 用户名", Some("pylai"), false, false);
        let db_name = ask("PostgreSQL 数据库名", Some("pylai"), false, false);
        let db_password = token_hex(16);
        let redis_password = token_hex(16);

        ensure_signing_kek()?;

        out("\n-- 初始账号 --");
        let max_email = ask("Max 账号邮箱/登录名", Some("max@pylai.local"), false, false);
        let max_password = ask("Max 账号密码（留空自动生成）", Some(""), true, true);
        let max_account = SeedAccount {
            role: "max",
            email: max_email,
            password: max_password,
            display_name: "Max User".to_string(),
        };

        let mut admin_account: Option<SeedAccount> = None;
        if ask_bool("创建初始 Admin 账号？", true) {
            let admin_email = ask(
                "Admin 账号邮箱/登录名",
                Some("admin@pylai.local"),
                false,
                false,
            );
            let admin_password = ask("Admin 账号密码（留空自动生成）", Some(""), true, true);
            admin_account = Some(SeedAccount {
                role: "admin",
                email: admin_email,
                password: admin_password,
                display_name: "Administrator".to_string(),
            });
        }

        let mut user_account: Option<SeedAccount> = None;
        if ask_bool("创建初始 Normal 测试账号？", false) {
            let user_email = ask(
                "Normal 账号邮箱/登录名",
                Some("user@pylai.local"),
                false,
                false,
            );
            let user_password = ask("Normal 账号密码（留空自动生成）", Some(""), true, true);
            user_account = Some(SeedAccount {
                role: "user",
                email: user_email,
                password: user_password,
                display_name: "Test User".to_string(),
            });
        }

        out("\n-- 邮件 --");
        let smtp = configure_smtp_interactive().unwrap_or_default();

        out("\n-- 安全 --");
        let mut signing_pfx = String::new();
        let mut signing_pfx_password = String::new();

        if !ask_bool("使用数据库托管签名密钥（推荐，后续用菜单手动轮换）？", true)
        {
            let path = ask(
                "签名 PFX 文件路径（留空则继续使用数据库托管）",
                Some(""),
                false,
                true,
            );
            let path = path.trim().to_string();
            if !path.is_empty() {
                signing_pfx_password = ask("签名 PFX 密码（无密码可留空）", Some(""), true, true);
                signing_pfx = import_pfx(&expand_tilde(&path), "signing.pfx")?;
            }
        }

        let (encryption_pfx, encryption_pfx_password) =
            if ask_bool("自动生成加密证书（推荐，生产环境必需）？", true)
                && which("openssl").is_some()
            {
                generate_encryption_pfx()?
            } else {
                if which("openssl").is_none() {
                    out("未找到 openssl，无法自动生成加密证书。");
                }
                let path = ask(
                    "请提供加密 PFX 文件路径（生产环境必需）",
                    Some(""),
                    false,
                    true,
                );
                let path = path.trim().to_string();
                let expanded = expand_tilde(&path);
                if path.is_empty() || !expanded.is_file() {
                    return Err(ManageError(
                        "生产环境必须配置持久化 OpenIddict 加密证书。".to_string(),
                    ));
                }
                let pw = ask("加密 PFX 密码（无密码可留空）", Some(""), true, true);
                (import_pfx(&expanded, "encryption.pfx")?, pw)
            };

        let trusted_proxies = ask(
            "可信代理 IP（逗号分隔，主机 Nginx 与本机）",
            Some("127.0.0.1,::1"),
            false,
            false,
        );
        let trusted_networks = ask(
            "可信代理 CIDR（逗号分隔）",
            Some("172.16.0.0/12"),
            false,
            false,
        );
        let extra_cors = ask(
            "额外 CORS Origin（逗号分隔，没有留空）",
            Some(""),
            false,
            true,
        );

        out("\n-- 高权限账户 MFA --");
        out(
            "MFA 可保护 Admin/Max 账户安全。HTTP/局域网部署时 WebAuthn 不可用，建议关闭或仅使用 TOTP。",
        );

        let mfa_for_admin = ask_bool("Admin 及以上角色登录时强制要求 MFA？", false);
        let mfa_webauthn_for_max = if mfa_for_admin {
            ask_bool(
                "Max 角色强制使用 WebAuthn（需 HTTPS 环境，HTTP 内网部署请勿开启）？",
                false,
            )
        } else {
            false
        };

        let answers = InstallAnswers {
            public_url,
            public_port,
            api_port,
            db_user,
            db_name,
            db_password,
            redis_password,
            max_account,
            admin_account,
            user_account,
            smtp,
            signing_pfx,
            signing_pfx_password,
            encryption_pfx,
            encryption_pfx_password,
            trusted_proxies: split_csv(&trusted_proxies),
            trusted_networks: split_csv(&trusted_networks),
            extra_cors_origins: split_csv(&extra_cors),
            mfa_for_admin,
            mfa_webauthn_for_max,
            ..InstallAnswers::default()
        };
        Ok(answers)
    }
}

fn title_case(role: &str) -> String {
    let mut chars = role.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn str_of(data: &Value, key: &str, default: &str) -> String {
    data.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or(default)
        .to_string()
}

// ============================================================================
// ManagerConfig / State
// ============================================================================
pub const COMPONENTS: [(&str, &str); 3] =
    [("backend", "Backend"), ("ui", "Ui"), ("adminui", "AdminUi")];
pub const ADVANCED_COMPONENTS: [&str; 2] = ["backend", "ui"];

pub struct ManagerConfig {
    pub path: PathBuf,
    data: Value,
}

impl ManagerConfig {
    pub fn new(path: Option<PathBuf>) -> Self {
        let path = path.unwrap_or_else(|| home().join("ManagerConfig.toml"));
        let mut cfg = ManagerConfig {
            path,
            data: json!({}),
        };
        if cfg.path.is_file()
            && let Ok(text) = fs::read_to_string(&cfg.path)
            && let Ok(data) = text.parse::<toml::Value>()
        {
            cfg.data = Self::json_of_toml(data);
        }
        cfg.migrate_keys();
        cfg
    }

    /// toml::Value → serde_json::Value（保留类型与结构）
    pub(crate) fn json_of_toml(v: toml::Value) -> Value {
        match v {
            toml::Value::String(s) => Value::String(s),
            toml::Value::Integer(i) => json!(i),
            toml::Value::Float(f) => json!(f),
            toml::Value::Boolean(b) => json!(b),
            toml::Value::Datetime(d) => Value::String(d.to_string()),
            toml::Value::Array(a) => Value::Array(a.into_iter().map(Self::json_of_toml).collect()),
            toml::Value::Table(t) => {
                let mut m = Map::new();
                for (k, v) in t {
                    m.insert(k, Self::json_of_toml(v));
                }
                Value::Object(m)
            }
        }
    }

    fn migrate_keys(&mut self) {
        // 旧版键名（mirror / base_url，小写下划线风格）迁移到统一大写风格
        let Some(mgr) = self.data.get_mut("Manager") else {
            return;
        };
        let mirror_val = mgr.get("mirror").cloned();
        let custom_base = mgr.get("Custom").and_then(|c| c.get("base_url")).cloned();
        if !mgr.get("Source").is_some() {
            mgr.as_object_mut()
                .unwrap()
                .insert("Source".to_string(), json!({}));
        }
        let source = mgr.get_mut("Source").unwrap();
        if let Some(source_obj) = source.as_object_mut() {
            if let Some(m) = mirror_val
                && !source_obj.contains_key("Mirror")
            {
                source_obj.insert("Mirror".to_string(), m);
            }
            if let Some(b) = custom_base
                && !source_obj.contains_key("BaseUrl")
            {
                source_obj.insert("BaseUrl".to_string(), b);
            }
        }
    }

    pub fn get(&self, keys: &[&str]) -> Option<&Value> {
        let mut current = &self.data;
        for key in keys {
            current = current.get(*key)?;
        }
        Some(current)
    }

    pub fn set(&mut self, keys: &[&str], value: Value) {
        let mut current = self.data.as_object_mut().unwrap();
        for key in &keys[..keys.len().saturating_sub(1)] {
            let entry = current
                .entry(key.to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if !entry.is_object() {
                *entry = Value::Object(Map::new());
            }
            current = entry.as_object_mut().unwrap();
        }
        if let Some(last) = keys.last() {
            current.insert(last.to_string(), value);
        }
    }

    pub fn save(&self) -> MResult<()> {
        ensure_home();
        let skip_version_line = match self.get(&["Manager", "State", "SkipVersion"]) {
            Some(Value::String(s)) if !s.is_empty() => format!("SkipVersion = {}\n", toml_str(s)),
            Some(v) if !v.is_null() => format!("SkipVersion = {}\n", v),
            _ => String::new(),
        };
        let daemon_stopped_line = format!("DaemonStopped = {}\n", self.daemon_stopped());

        let mut text = String::new();
        text.push_str("[Manager]\n");
        text.push_str(&format!(
            "Version = {}\n",
            toml_str(
                self.get(&["Manager", "Version"])
                    .and_then(|v| v.as_str())
                    .unwrap_or(VERSION)
            )
        ));
        text.push_str("\n[Manager.Source]\n");
        text.push_str(&format!("Mirror = {}\n", toml_str(self.mirror())));
        text.push_str(&format!(
            "BaseUrl = {}\n",
            toml_str(self.custom_mirror_base().unwrap_or_default())
        ));
        text.push_str("\n[Manager.State]\n");
        text.push_str(&format!(
            "LastCheck = {}\n",
            toml_str(
                self.get(&["Manager", "State", "LastCheck"])
                    .and_then(|v| v.as_str())
                    .unwrap_or(&utc_now_iso())
            )
        ));
        text.push_str(&skip_version_line);
        text.push_str(&daemon_stopped_line);
        text.push_str("\n\n[Compose]\n");
        text.push_str(&format!(
            "ProjectName = {}\n",
            toml_str(
                self.get(&["Compose", "ProjectName"])
                    .and_then(|v| v.as_str())
                    .unwrap_or("pylai")
            )
        ));
        text.push_str(&format!("MemoryTier = {}\n", toml_str(self.memory_tier())));
        text.push_str("\n[Security]\n");
        text.push_str(&format!(
            "AutoBackupBeforeUpdate = {}\n",
            self.auto_backup()
        ));
        text.push_str(&format!(
            "BackupRetentionDays = {}\n",
            as_int(self.get(&["Security", "BackupRetentionDays"]), 7)
        ));
        text.push_str("\n[Updates]\n");
        text.push_str(&format!("AutoCheck = {}\n", self.auto_check()));
        text.push_str(&format!("AutoUpdate = {}\n", self.auto_update()));
        text.push_str(&format!(
            "CheckIntervalMinutes = {}\n",
            self.check_interval_minutes()
        ));
        text.push_str(&format!(
            "IncludePrerelease = {}\n",
            self.include_prerelease()
        ));
        text.push_str(&format!(
            "DownloadDir = {}\n",
            toml_str(self.download_dir())
        ));
        text.push_str("\n[Logging]\n");
        text.push_str(&format!(
            "Level = {}\n",
            toml_str(
                self.get(&["Logging", "Level"])
                    .and_then(|v| v.as_str())
                    .unwrap_or("info")
            )
        ));

        if let Some(Value::Object(services)) = self.get(&["Compose", "Services"])
            && !services.is_empty()
        {
            text.push_str("\n[Compose.Services]\n");
            for (k, v) in services {
                text.push_str(&format!("{} = {}\n", k, toml_str(v.as_str().unwrap_or(""))));
            }
        }
        if let Some(Value::Object(components)) = self.get(&["Components"])
            && !components.is_empty()
        {
            text.push_str("\n# 组件开关（ManagePylai 组件管理维护，缺省视为启用）\n[Components]\n");
            for (k, v) in components {
                let b = v.as_bool().unwrap_or(false);
                text.push_str(&format!("{} = {}\n", k, b));
            }
        }

        atomic_write(&self.path, &text, 0o600)
    }

    pub fn mirror(&self) -> String {
        self.get(&["Manager", "Source", "Mirror"])
            .and_then(|v| v.as_str())
            .unwrap_or("Github")
            .to_string()
    }

    pub fn set_mirror(&mut self, mirror: &str) -> MResult<()> {
        self.set(&["Manager", "Source", "Mirror"], json!(mirror));
        self.save()
    }

    pub fn custom_mirror_base(&self) -> Option<String> {
        let value = self.get(&["Manager", "Source", "BaseUrl"])?.as_str()?;
        let base = value.trim().trim_end_matches('/');
        if base.is_empty() {
            None
        } else {
            Some(base.to_string())
        }
    }

    pub fn set_custom_mirror_base(&mut self, base_url: Option<&str>) -> MResult<()> {
        self.set(
            &["Manager", "Source", "BaseUrl"],
            json!(base_url.unwrap_or("")),
        );
        self.save()
    }

    pub fn project_name(&self) -> String {
        self.get(&["Compose", "ProjectName"])
            .and_then(|v| v.as_str())
            .unwrap_or("pylai")
            .to_string()
    }

    pub fn memory_tier(&self) -> String {
        let tier = self
            .get(&["Compose", "MemoryTier"])
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_MEMORY_TIER)
            .trim()
            .to_lowercase();
        if tier_allowed(&tier) {
            tier
        } else {
            DEFAULT_MEMORY_TIER.to_string()
        }
    }

    pub fn set_memory_tier(&mut self, tier: &str) -> MResult<()> {
        let tier = tier.trim().to_lowercase();
        if !tier_allowed(&tier) {
            return Err(ManageError(format!(
                "未知内存档位: {tier}（可选: safe, recommended, extreme）"
            )));
        }
        self.set(&["Compose", "MemoryTier"], json!(tier));
        self.save()
    }

    pub fn auto_backup(&self) -> bool {
        self.get(&["Security", "AutoBackupBeforeUpdate"])
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
    }

    pub fn set_auto_backup(&mut self, enabled: bool) -> MResult<()> {
        self.set(&["Security", "AutoBackupBeforeUpdate"], json!(enabled));
        self.save()
    }

    pub fn auto_check(&self) -> bool {
        self.get(&["Updates", "AutoCheck"])
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
    }

    pub fn set_auto_check(&mut self, enabled: bool) -> MResult<()> {
        self.set(&["Updates", "AutoCheck"], json!(enabled));
        self.save()
    }

    pub fn auto_update(&self) -> bool {
        self.get(&["Updates", "AutoUpdate"])
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    pub fn set_auto_update(&mut self, enabled: bool) -> MResult<()> {
        self.set(&["Updates", "AutoUpdate"], json!(enabled));
        self.save()
    }

    pub fn check_interval_minutes(&self) -> i64 {
        as_int(self.get(&["Updates", "CheckIntervalMinutes"]), 30).clamp(5, 1440)
    }

    pub fn set_check_interval(&mut self, minutes: i64) -> MResult<()> {
        self.set(
            &["Updates", "CheckIntervalMinutes"],
            json!(minutes.clamp(5, 1440)),
        );
        self.save()
    }

    pub fn daemon_stopped(&self) -> bool {
        self.get(&["Manager", "State", "DaemonStopped"])
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    pub fn set_daemon_stopped(&mut self, stopped: bool) -> MResult<()> {
        self.set(&["Manager", "State", "DaemonStopped"], json!(stopped));
        self.save()
    }

    pub fn include_prerelease(&self) -> bool {
        self.get(&["Updates", "IncludePrerelease"])
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    pub fn set_include_prerelease(&mut self, enabled: bool) -> MResult<()> {
        self.set(&["Updates", "IncludePrerelease"], json!(enabled));
        self.save()
    }

    pub fn download_dir(&self) -> String {
        match self
            .get(&["Updates", "DownloadDir"])
            .and_then(|v| v.as_str())
        {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => default_download_dir().to_string_lossy().into_owned(),
        }
    }

    pub fn set_download_dir(&mut self, path: &str) -> MResult<()> {
        let value = if path.trim().is_empty() { "" } else { path };
        self.set(&["Updates", "DownloadDir"], json!(value));
        self.save()
    }

    pub fn components(&self) -> BTreeMap<String, bool> {
        let mut map = BTreeMap::new();
        for (key, name) in COMPONENTS {
            let enabled = self
                .get(&["Components", name])
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            map.insert(key.to_string(), enabled);
        }
        map
    }

    pub fn component_enabled(&self, key: &str) -> bool {
        self.components().get(key).copied().unwrap_or(true)
    }

    pub fn set_components(
        &mut self,
        states: &std::collections::BTreeMap<String, bool>,
        save: bool,
    ) -> MResult<()> {
        for (key, enabled) in states {
            if let Some((_, name)) = COMPONENTS.iter().find(|(k, _)| k == key) {
                self.set(&["Components", name], json!(enabled));
            }
        }
        if save {
            self.save()?;
        }
        Ok(())
    }

    pub fn skip_version(&self) -> Option<String> {
        match self.get(&["Manager", "State", "SkipVersion"]) {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        }
    }

    pub fn set_skip_version(&mut self, version: Option<&str>) -> MResult<()> {
        match version {
            None => {
                if let Some(Value::Object(obj)) = self
                    .data
                    .get_mut("Manager")
                    .and_then(|m| m.get_mut("State"))
                {
                    obj.remove("SkipVersion");
                }
            }
            Some(v) => self.set(&["Manager", "State", "SkipVersion"], json!(v)),
        }
        self.save()
    }
}

pub fn tier_allowed(tier: &str) -> bool {
    matches!(tier, "safe" | "recommended" | "extreme")
}

/// 内存护栏档位：service → (mem_limit, mem_reservation)
#[allow(clippy::type_complexity)]
pub fn memory_tier_limits(
    tier: &str,
) -> Option<HashMap<&'static str, (&'static str, &'static str)>> {
    let table: &[(&str, &[(&str, (&str, &str))])] = &[
        (
            "safe",
            &[
                ("backend", ("320m", "160m")),
                ("postgres", ("192m", "96m")),
                ("redis", ("64m", "32m")),
                ("nginx", ("32m", "16m")),
            ],
        ),
        (
            "recommended",
            &[
                ("backend", ("256m", "128m")),
                ("postgres", ("128m", "64m")),
                ("redis", ("48m", "24m")),
                ("nginx", ("24m", "12m")),
            ],
        ),
        (
            "extreme",
            &[
                ("backend", ("192m", "96m")),
                ("postgres", ("96m", "48m")),
                ("redis", ("32m", "16m")),
                ("nginx", ("16m", "8m")),
            ],
        ),
    ];
    table
        .iter()
        .find(|(name, _)| *name == tier)
        .map(|(_, limits)| limits.iter().copied().collect())
}

pub struct State {
    pub path: PathBuf,
    data: Value,
}

impl State {
    pub fn new() -> Self {
        let path = state_file();
        let mut data = json!({});
        if path.is_file()
            && let Ok(text) = fs::read_to_string(&path)
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            data = v;
        }
        State { path, data }
    }

    pub fn save(&self) -> MResult<()> {
        ensure_home();
        let text = format!("{}\n", serde_json::to_string_pretty(&self.data)?);
        fs::write(&self.path, text)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.data.get(key)
    }

    pub fn set(&mut self, key: &str, value: Value) {
        self.data[key] = value;
    }

    pub fn clear(&mut self) {
        self.data = json!({});
    }

    pub fn installed(&self) -> bool {
        !self.data.as_object().map(|o| o.is_empty()).unwrap_or(true)
    }

    pub fn version(&self) -> String {
        self.get("version")
            .and_then(|v| v.as_str())
            .unwrap_or(VERSION)
            .to_string()
    }

    pub fn architecture(&self) -> String {
        self.get("architecture")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| host_arch().unwrap_or("AMD64").to_string())
    }

    pub fn image(&self) -> String {
        self.get("image")
            .and_then(|v| v.as_str())
            .unwrap_or("pylaios:unknown")
            .to_string()
    }

    pub fn public_url(&self) -> String {
        self.get("public_url")
            .and_then(|v| v.as_str())
            .unwrap_or("http://localhost")
            .to_string()
    }

    pub fn public_port(&self) -> i64 {
        as_int(self.get("public_port"), 8080)
    }

    pub fn api_port(&self) -> i64 {
        as_int(self.get("api_port"), 5000)
    }

    pub fn mode(&self) -> String {
        self.get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("compose")
            .to_string()
    }
}

// ============================================================================
// PylaiConfig
// ============================================================================
pub struct PylaiConfig {
    text: String,
    parsed: Option<Value>,
}

impl Default for PylaiConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl PylaiConfig {
    pub fn file() -> PathBuf {
        config_file()
    }

    pub fn new() -> Self {
        let mut cfg = PylaiConfig {
            text: String::new(),
            parsed: None,
        };
        if let Some(text) = read_migrated_text(&cfg.file_path()) {
            cfg.text = text;
            cfg.try_parse();
        }
        cfg
    }

    fn file_path(&self) -> PathBuf {
        Self::file()
    }

    pub fn from_text(text: &str) -> MResult<Self> {
        if let Err(e) = text.parse::<toml::Value>() {
            return Err(ManageError(format!("提供的配置不是合法 TOML: {e}")));
        }
        let mut cfg = PylaiConfig {
            text: text.to_string(),
            parsed: None,
        };
        cfg.try_parse();
        Ok(cfg)
    }

    fn try_parse(&mut self) {
        self.parsed = self
            .text
            .parse::<toml::Value>()
            .ok()
            .map(ManagerConfig::json_of_toml);
    }

    pub fn from_existing(source: &Path) -> MResult<Self> {
        if !source.is_file() {
            return Err(ManageError(format!("配置文件不存在: {}", source.display())));
        }
        let text = fs::read_to_string(source)?;
        let text = migrate_legacy_scope_keys(&text).unwrap_or(text);
        if let Err(e) = text.parse::<toml::Value>() {
            return Err(ManageError(format!("提供的配置不是合法 TOML: {e}")));
        }
        ensure_home();
        fs::write(Self::file(), &text)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(Self::file(), fs::Permissions::from_mode(0o600))?;
        }
        let mut instance = Self::new();
        instance.text = text;
        instance.try_parse();
        Ok(instance)
    }

    pub fn extract_answers(&self) -> MResult<InstallAnswers> {
        let data = match &self.parsed {
            Some(d) => d.clone(),
            None if !self.text.is_empty() => self
                .text
                .parse::<toml::Value>()
                .map(ManagerConfig::json_of_toml)
                .map_err(|e| ManageError(format!("配置解析失败: {e}")))?,
            _ => json!({}),
        };

        let frontend_url = nested_get(&data, "Frontend.Url")
            .and_then(|v| v.as_str())
            .unwrap_or("http://localhost:8080")
            .to_string();
        let connection_string = nested_get(&data, "Database.ConnectionString")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let mut params = Map::new();
        params.insert("public_url".to_string(), json!(frontend_url));

        static RE_USER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?:Username|User ID)=([^;]+)").unwrap());
        static RE_PASS: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"Password=([^;]+)").unwrap());
        static RE_DB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Database=([^;]+)").unwrap());
        if let Some(m) = RE_USER.captures(&connection_string) {
            params.insert("db_user".to_string(), json!(m.get(1).unwrap().as_str()));
        }
        if let Some(m) = RE_PASS.captures(&connection_string) {
            params.insert("db_password".to_string(), json!(m.get(1).unwrap().as_str()));
        }
        if let Some(m) = RE_DB.captures(&connection_string) {
            params.insert("db_name".to_string(), json!(m.get(1).unwrap().as_str()));
        }
        if !params.contains_key("db_user") {
            params.insert("db_user".to_string(), json!("pylai"));
        }
        if !params.contains_key("db_name") {
            params.insert("db_name".to_string(), json!("pylai"));
        }
        if !params.contains_key("db_password") {
            params.insert("db_password".to_string(), json!(""));
        }
        params.insert(
            "redis_password".to_string(),
            json!(
                nested_get(&data, "Redis.Password")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );
        params.insert("api_port".to_string(), json!(5000));
        params.insert("public_port".to_string(), json!(8080));
        params.insert(
            "invite_pepper".to_string(),
            json!(
                nested_get(&data, "Identity.ServerPepper")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&token_hex(32))
            ),
        );

        let str_list = |path: &str| -> Vec<String> {
            nested_get(&data, path)
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        params.insert(
            "trusted_proxies".to_string(),
            json!(str_list("Server.TrustedProxies")),
        );
        params.insert(
            "trusted_networks".to_string(),
            json!(str_list("Server.TrustedNetworks")),
        );
        let mut cors_origins = str_list("Cors.AllowedOrigins");
        if cors_origins.is_empty() {
            cors_origins = vec![frontend_url.clone()];
        }
        params.insert("cors_origins".to_string(), json!(cors_origins));

        params.insert(
            "max_email".to_string(),
            json!(
                nested_get(&data, "Seeds.DefaultMax.Email")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );
        params.insert(
            "max_password".to_string(),
            json!(
                nested_get(&data, "Seeds.DefaultMax.Password")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );
        params.insert(
            "admin_email".to_string(),
            json!(
                nested_get(&data, "Seeds.DefaultAdmin.Email")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );
        params.insert(
            "admin_password".to_string(),
            json!(
                nested_get(&data, "Seeds.DefaultAdmin.Password")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );
        params.insert(
            "user_email".to_string(),
            json!(
                nested_get(&data, "Seeds.DefaultUser.Email")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );
        params.insert(
            "user_password".to_string(),
            json!(
                nested_get(&data, "Seeds.DefaultUser.Password")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );

        params.insert(
            "mfa_for_admin".to_string(),
            json!(
                nested_get(&data, "Mfa.RequireForAdmin")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            ),
        );
        params.insert(
            "mfa_webauthn_for_max".to_string(),
            json!(
                nested_get(&data, "Mfa.RequireWebAuthnForMax")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            ),
        );

        let signing_path =
            nested_get(&data, "OpenIddict.Certificates.Signing.Path").and_then(|v| v.as_str());
        if let Some(path) = signing_path {
            params.insert("signing_pfx".to_string(), json!(path));
            params.insert(
                "signing_pfx_password".to_string(),
                json!(
                    nested_get(&data, "OpenIddict.Certificates.Signing.Password")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                ),
            );
        }
        let encryption_path =
            nested_get(&data, "OpenIddict.Certificates.Encryption.Path").and_then(|v| v.as_str());
        if let Some(path) = encryption_path {
            params.insert("encryption_pfx".to_string(), json!(path));
            params.insert(
                "encryption_pfx_password".to_string(),
                json!(
                    nested_get(&data, "OpenIddict.Certificates.Encryption.Password")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                ),
            );
        }

        let smtp_host = nested_get(&data, "Email.Smtp.Host")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let smtp_enabled = !nested_get(&data, "Email.FromAddress")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .is_empty()
            || !smtp_host.is_empty();
        params.insert("smtp_enabled".to_string(), json!(smtp_enabled));
        params.insert("smtp_host".to_string(), json!(smtp_host));
        params.insert(
            "smtp_port".to_string(),
            json!(as_int(nested_get(&data, "Email.Smtp.Port"), 587)),
        );
        params.insert(
            "smtp_security".to_string(),
            json!(
                nested_get(&data, "Email.Smtp.Security")
                    .and_then(|v| v.as_str())
                    .unwrap_or("StartTls")
            ),
        );
        params.insert(
            "smtp_user".to_string(),
            json!(
                nested_get(&data, "Email.Smtp.Username")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );
        params.insert(
            "smtp_password".to_string(),
            json!(
                nested_get(&data, "Email.Smtp.Password")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );
        params.insert(
            "smtp_from".to_string(),
            json!(
                nested_get(&data, "Email.FromAddress")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );

        Ok(InstallAnswers::from_mapping(&Value::Object(params)))
    }

    pub fn generate_from_template(
        image: &str,
        answers: &InstallAnswers,
        allow_compat: bool,
    ) -> MResult<Self> {
        if let Some(template_text) = Self::read_from_image(image, "pylai.template.toml")? {
            return Self::generate_via_template(template_text, answers);
        }
        if allow_compat {
            out("提示：镜像未提供 pylai.template.toml，使用兼容模式（--compat）生成配置。");
            let example_text =
                Self::read_from_image(image, "pylai.example.toml")?.ok_or_else(|| {
                    ManageError(
                        "无法从镜像读取配置模板（template 且 example 均不存在）".to_string(),
                    )
                })?;
            return Self::generate_via_replace(&example_text, answers);
        }
        Err(ManageError(format!(
            "镜像未提供 pylai.template.toml（新版镜像必需，Dockerfile 需包含 COPY OS/pylai.template.toml）。\n\
             原因：当前管理工具为新版（template 主路径），但加载的镜像为旧版构建（仅含 pylai.example.toml）。\n\
             解决：\n  \
             1) 推荐：重新构建/下载最新镜像（构建后 docker run --rm --entrypoint cat <image> /opt/pylai/pylai.template.toml 应存在），再执行安装；\n  \
             2) 临时兼容：ManagePylai install --compat  （或 --compat 与 --config-file/--env-file 组合）将回退到 example 渲染；\n  \
             当前镜像: {image}\n  \
             验证命令: docker run --rm --entrypoint ls <image> /opt/pylai/  应同时列出 pylai.template.toml 与 pylai.example.toml"
        )))
    }

    fn read_from_image(image: &str, filename: &str) -> MResult<Option<String>> {
        let result = run(
            &cmd(&[
                "docker",
                "run",
                "--rm",
                "--entrypoint",
                "cat",
                image,
                &format!("/opt/pylai/{filename}"),
            ]),
            false,
            Some(120),
            None,
        )?;
        if result.code != 0 {
            let err = if !result.stderr.trim().is_empty() {
                result.stderr.trim().to_string()
            } else {
                result.stdout.trim().to_string()
            };
            if err.contains("No such image") || err.to_lowercase().contains("not found") {
                return Err(ManageError(format!(
                    "无法读取镜像 {image} 内 {filename}: 镜像不存在或拉取失败 ({})",
                    &err[..err.len().min(200)]
                )));
            }
            return Ok(None);
        }
        if result.stdout.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(result.stdout))
    }

    fn generate_via_template(template_text: String, answers: &InstallAnswers) -> MResult<Self> {
        let text = template_safe_substitute(&template_text, &answers.to_template_context());

        // 仅扫描非注释行，避免模板头部说明文字（如 "${name}"）被误报为未替换变量
        static PLACEHOLDER_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\$\{?([A-Za-z_][A-Za-z0-9_]*)\}?").unwrap());
        let uncommented: Vec<&str> = text
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect();
        let joined = uncommented.join("\n");
        let placeholders: std::collections::BTreeSet<String> = PLACEHOLDER_RE
            .captures_iter(&joined)
            .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
            .filter(|v| {
                v.chars()
                    .next()
                    .map(|c| c.is_ascii_lowercase())
                    .unwrap_or(false)
            })
            .collect();
        if !placeholders.is_empty() {
            out(format!(
                "警告：模板中有未替换的变量: {{{}}}",
                placeholders.iter().cloned().collect::<Vec<_>>().join(", ")
            ));
        }

        if let Err(e) = text.parse::<toml::Value>() {
            return Err(ManageError(format!("生成的 pylai.toml 不是合法 TOML: {e}")));
        }

        let mut instance = Self::new();
        instance.text = text;
        instance.try_parse();
        instance.write()?;
        Ok(instance)
    }

    fn generate_via_replace(text: &str, answers: &InstallAnswers) -> MResult<Self> {
        let connection_string = format!(
            "Host=postgres;Port=5432;Database={};Username={};Password={};Maximum Pool Size=20;Minimum Pool Size=0;Connection Idle Lifetime=60;Timeout=15;Command Timeout=30",
            answers.db_name, answers.db_user, answers.db_password
        );

        let mut t = TomlText::new(text);
        t.set("[Server]", "Url", &toml_str("http://0.0.0.0:5000"), false)?
            .set("[Frontend]", "Url", &toml_str(&answers.public_url), false)?
            .set(
                "[Database]",
                "ConnectionString",
                &toml_str(&connection_string),
                false,
            )?
            .set_many(
                "[Redis]",
                &[
                    ("Host".to_string(), toml_str("redis")),
                    ("Port".to_string(), "6379".to_string()),
                    ("Password".to_string(), toml_str(&answers.redis_password)),
                ],
            )?
            .set(
                "[Identity]",
                "ServerPepper",
                &toml_str(&answers.invite_pepper),
                false,
            )?
            .set(
                "[Backup]",
                "Directory",
                &toml_str("/var/lib/pylai/backups"),
                false,
            )?
            .set(
                "[Server]",
                "TrustedProxies",
                &toml_list(&answers.trusted_proxies),
                false,
            )?
            .set(
                "[Server]",
                "TrustedNetworks",
                &toml_list(&answers.trusted_networks),
                false,
            )?
            .set("[OpenIddict]", "Issuer", &toml_str(answers.origin()), false)?
            .set(
                "[OpenIddict]",
                "RequireHttps",
                &answers.is_https().to_string(),
                false,
            )?
            .set(
                "[Server]",
                "AllowedHosts",
                &toml_list(&answers.allowed_hosts()),
                false,
            )?
            .set(
                "[Mfa]",
                "RelyingPartyId",
                &toml_str(answers.hostname()),
                false,
            )?
            .set(
                "[Mfa]",
                "Origins",
                &toml_list(&answers.cors_origins()),
                false,
            )?
            .set(
                "[Cors]",
                "AllowedOrigins",
                &toml_list(&answers.cors_origins()),
                false,
            )?
            .set(
                "[Cookie]",
                "SecurePolicy",
                &toml_str(if answers.is_https() {
                    "Always"
                } else {
                    "SameAsRequest"
                }),
                false,
            )?;

        if !answers.signing_pfx.is_empty() {
            t.set_many(
                "[OpenIddict.Certificates.Signing]",
                &[
                    ("Path".to_string(), toml_str(&answers.signing_pfx)),
                    (
                        "Password".to_string(),
                        toml_str(&answers.signing_pfx_password),
                    ),
                ],
            )?;
        }
        if !answers.encryption_pfx.is_empty() {
            t.set_many(
                "[OpenIddict.Certificates.Encryption]",
                &[
                    ("Path".to_string(), toml_str(&answers.encryption_pfx)),
                    (
                        "Password".to_string(),
                        toml_str(&answers.encryption_pfx_password),
                    ),
                ],
            )?;
        }

        for (section, role) in [
            ("Seeds.DefaultAdmin", "admin"),
            ("Seeds.DefaultUser", "user"),
            ("Seeds.DefaultMax", "max"),
        ] {
            let account = answers.account(role);
            let display_name = if account.display_name.is_empty() {
                title_case(role)
            } else {
                account.display_name.clone()
            };
            t.set_many(
                &format!("[{section}]"),
                &[
                    ("Email".to_string(), toml_str(&account.email)),
                    ("Password".to_string(), toml_str(&account.password)),
                    ("DisplayName".to_string(), toml_str(&display_name)),
                ],
            )?;
        }

        if answers.smtp.enabled() {
            t.set(
                "[Email]",
                "FromAddress",
                &toml_str(&answers.smtp.sender),
                false,
            )?
            .set_many(
                "[Email.Smtp]",
                &[
                    ("Host".to_string(), toml_str(&answers.smtp.host)),
                    ("Port".to_string(), answers.smtp.port.to_string()),
                    ("Security".to_string(), toml_str(&answers.smtp.security)),
                    ("Username".to_string(), toml_str(&answers.smtp.user)),
                    ("Password".to_string(), toml_str(&answers.smtp.password)),
                ],
            )?;
        }

        static USE_SSL_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?m)^[ \t]*UseSsl[ \t]*=.*\n").unwrap());
        t.strip_line(&USE_SSL_RE)
            .set(
                "[Mfa]",
                "RequireForAdmin",
                &answers.mfa_for_admin.to_string(),
                false,
            )?
            .set(
                "[Mfa]",
                "RequireWebAuthnForMax",
                &answers.mfa_webauthn_for_max.to_string(),
                false,
            )?;

        let text = t.text.clone();
        if let Err(e) = text.parse::<toml::Value>() {
            return Err(ManageError(format!("生成的 pylai.toml 不是合法 TOML: {e}")));
        }

        let mut instance = Self::new();
        instance.text = text;
        instance.try_parse();
        instance.write()?;
        Ok(instance)
    }

    fn write(&self) -> MResult<()> {
        atomic_write(&Self::file(), &self.text, 0o600)
    }

    pub fn reload(&mut self) {
        if let Some(text) = read_migrated_text(&self.file_path()) {
            self.text = text;
            self.try_parse();
        }
    }

    pub fn get_value(&self, section: &str, key: &str) -> Option<Value> {
        let data = match &self.parsed {
            Some(d) => Some(d.clone()),
            None if !self.text.is_empty() => self
                .text
                .parse::<toml::Value>()
                .ok()
                .map(ManagerConfig::json_of_toml),
            _ => None,
        }?;
        nested_get(&data, &format!("{section}.{key}")).cloned()
    }

    pub fn set_block_value(&mut self, marker: &str, key: &str, value: &str) -> MResult<()> {
        self.text = replace_toml_block_value(&self.text, marker, key, value)?;
        self.write()?;
        self.try_parse();
        Ok(())
    }

    pub fn mask(&self) -> String {
        mask_config_text(&self.text)
    }

    pub fn validate(&self) -> MResult<()> {
        self.text
            .parse::<toml::Value>()
            .map(|_| ())
            .map_err(|e| ManageError(format!("配置不是合法 TOML: {e}")))
    }
}

/// Python string.Template.safe_substitute 等价实现（标识符大小写不敏感）。
pub fn template_safe_substitute(text: &str, ctx: &HashMap<String, String>) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let lookup = |name: &str| -> Option<String> {
        // Python flags=re.IGNORECASE：键匹配大小写不敏感
        ctx.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    while i < chars.len() {
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if i + 1 < chars.len() && chars[i + 1] == '$' {
            out.push('$');
            i += 2;
            continue;
        }
        if i + 1 < chars.len() && chars[i + 1] == '{' {
            // 找闭合 }
            let mut j = i + 2;
            while j < chars.len() && chars[j] != '}' {
                j += 1;
            }
            if j < chars.len() {
                let name: String = chars[i + 2..j].iter().collect();
                if is_template_identifier(&name) {
                    match lookup(&name) {
                        Some(v) => out.push_str(&v),
                        None => out.push_str(&format!("${{{name}}}")),
                    }
                    i = j + 1;
                    continue;
                }
            }
            // invalid：仅输出字面 '$'，从下一字符继续
            out.push('$');
            i += 1;
            continue;
        }
        if i + 1 < chars.len() && (chars[i + 1].is_ascii_alphabetic() || chars[i + 1] == '_') {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let name: String = chars[i + 1..j].iter().collect();
            match lookup(&name) {
                Some(v) => out.push_str(&v),
                None => {
                    out.push('$');
                    out.push_str(&name);
                }
            }
            i = j;
            continue;
        }
        out.push('$');
        i += 1;
    }
    out
}

fn is_template_identifier(name: &str) -> bool {
    !name.is_empty()
        && (name.chars().next().unwrap().is_ascii_alphabetic() || name.starts_with('_'))
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

// ============================================================================
// AppContext
// ============================================================================
pub struct AppContext {
    pub manager: ManagerConfig,
    pub state: State,
    pub docker: DockerCompose,
    pub config: PylaiConfig,
}

impl AppContext {
    pub fn create(manager_config: Option<PathBuf>) -> Self {
        let manager = ManagerConfig::new(manager_config);
        let docker = DockerCompose::new(manager.project_name());
        AppContext {
            manager,
            state: State::new(),
            docker,
            config: PylaiConfig::new(),
        }
    }

    pub fn require_installed(&self) -> MResult<()> {
        if !self.state.installed() {
            return Err(ManageError("尚未安装，请先执行安装。".to_string()));
        }
        Ok(())
    }

    pub fn require_running(&self, service: &str) -> MResult<()> {
        if !self.docker.service_running(service) {
            return Err(ManageError("服务未运行。".to_string()));
        }
        Ok(())
    }
}

// ============================================================================
// tar 选择与主机 nginx 模板
// ============================================================================
fn version_key_of(path: &Path) -> Vec<i64> {
    match parse_tar(path) {
        Some((version, _)) => version
            .split('.')
            .map(|part| {
                part.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0)
            })
            .collect(),
        None => vec![0],
    }
}

pub fn select_tar(yes: bool, prompt: &str) -> MResult<PathBuf> {
    let tars = discover_tars();
    if tars.is_empty() {
        return Err(ManageError(
            "当前目录未找到 Pylai-<version>-Linux-<arch>.tar。".to_string(),
        ));
    }

    if yes {
        let cur = host_arch()?;
        let mut compatible: Vec<PathBuf> = tars
            .into_iter()
            .filter(|p| parse_tar(p).map(|m| m.1 == cur).unwrap_or(false))
            .collect();
        if compatible.is_empty() {
            return Err(ManageError(format!(
                "当前目录没有与主机架构 {cur} 匹配的安装包。"
            )));
        }
        compatible.sort_by_key(|p| version_key_of(p));
        return Ok(compatible.pop().unwrap());
    }

    let cur = host_arch()?;
    let options: Vec<(String, PathBuf)> = tars
        .into_iter()
        .map(|path| {
            let compatible = parse_tar(&path).map(|m| m.1 == cur).unwrap_or(false);
            let label = format!(
                "{}（{}）",
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                if compatible { "兼容" } else { "其他架构" }
            );
            (label, path)
        })
        .collect();

    choose_path(&options, prompt)
}

fn choose_path(options: &[(String, PathBuf)], prompt: &str) -> MResult<PathBuf> {
    match choose(options, prompt) {
        Some(p) => Ok(p),
        None => Err(ManageError("未选择安装包。".to_string())),
    }
}

pub fn choose<T: Clone>(options: &[(String, T)], prompt: &str) -> Option<T> {
    if options.is_empty() {
        out("没有可选项。");
        return None;
    }
    let labels: Vec<String> = options.iter().map(|(l, _)| l.clone()).collect();
    choose_index(prompt, &labels, 0, false).map(|i| options[i].1.clone())
}

pub fn generate_host_nginx_template(state: &State) -> MResult<PathBuf> {
    let host_part = state
        .public_url()
        .split_once("//")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(""))
        .unwrap_or("")
        .to_string();
    let port = state.public_port();

    let template = format!(
        r#"# Pylai 主机 Nginx 配置模板
# 安装前请替换证书路径和 server_name。
#
# Cloudflare 场景说明：
#   若前端有 Cloudflare CDN，建议：
#   1. 在 pylai.toml [IpResolution] 中填入 Cloudflare IP 范围到 TrustedNetworks
#   2. 在 TrustedHeaders 中加入 CF-Connecting-IP（优先）或保留 X-Forwarded-For
#   3. 如需 Nginx 层直接解析真实 IP，取消下方 real_ip 段注释并填入 Cloudflare CIDR

server {{
    listen 80;
    server_name {host_part};
    return 301 https://$host$request_uri;
}}

server {{
    listen 443 ssl http2;
    server_name {host_part};

    ssl_certificate     /etc/nginx/ssl/fullchain.pem;
    ssl_certificate_key /etc/nginx/ssl/privkey.pem;

    add_header Strict-Transport-Security "max-age=31536000; includeSubDomains" always;
    add_header X-Content-Type-Options "nosniff" always;
    add_header X-Frame-Options "SAMEORIGIN" always;
    add_header Referrer-Policy "strict-origin-when-cross-origin" always;
    add_header Content-Security-Policy "default-src 'self'; script-src 'self' blob:; worker-src 'self' blob:; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'self'; base-uri 'self'; form-action 'self'; object-src 'none'" always;

    client_max_body_size 2m;

    # ---- Cloudflare 真实 IP 解析（可选，需 ngx_http_realip_module）----
    # set_real_ip_from 173.245.48.0/20;
    # set_real_ip_from 103.21.244.0/22;
    # ... 更多 Cloudflare CIDR 见 https://www.cloudflare.com/ips/
    # real_ip_header CF-Connecting-IP;
    # real_ip_recursive on;

    location / {{
        proxy_pass http://127.0.0.1:{port};
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-Host $http_host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $http_x_forwarded_proto;
        proxy_set_header CF-Connecting-IP $http_cf_connecting_ip;
        proxy_set_header X-Real-IP $remote_addr;
    }}
}}
"#
    );

    atomic_write(&host_nginx_file(), &template, 0o600)?;
    Ok(host_nginx_file())
}

// ============================================================================
// 卸载 / 收敛 / 服务动作
// ============================================================================
pub fn uninstall(ctx: &AppContext, yes: bool, purge: bool) -> MResult<()> {
    ctx.require_installed()?;

    if !yes
        && !confirm_danger(
            "卸载会停止并删除 Compose 服务，可能删除全部数据。",
            "DELETE",
        )
    {
        out("已取消。");
        return Ok(());
    }

    ctx.docker.down()?;

    for vol in ["pylai_data", "pylai_pgdata", "pylai_redisdata"] {
        ctx.docker
            .docker(&cmd(&["volume", "rm", "-f", vol]), false, None, None)?;
    }

    let image = ctx.state.image();
    if !image.is_empty() {
        ctx.docker
            .docker(&cmd(&["rmi", &image]), false, None, None)?;
    }

    if purge
        || (!yes && confirm_danger("同时删除 ~/.pylai 全部数据目录（建议保留备份）？", "DELETE"))
    {
        let _ = fs::remove_dir_all(home());
        out("已删除全部数据目录。");
    }

    let _ = fs::remove_file(state_file());
    let mut state = State::new();
    state.clear();
    state.save()?;
    out("卸载完成。");
    Ok(())
}

pub fn verify_public_entry(ctx: &AppContext, port: Option<i64>) -> MResult<()> {
    let port = port.unwrap_or_else(|| ctx.state.public_port());
    if ctx.docker.public_entry_ok(port as u16, 3) {
        return Ok(());
    }

    out("对外入口探测失败，尝试重建 Nginx 容器（刷新 upstream 与配置）...");
    ctx.docker.compose(
        &cmd(&["up", "-d", "--force-recreate", "nginx"]),
        true,
        Some(180),
        None,
    )?;
    if ctx.docker.public_entry_ok(port as u16, 3) {
        out("已通过重建 Nginx 容器恢复对外入口。");
        return Ok(());
    }

    ctx.docker.dump_diagnostics(200)?;
    Err(ManageError(format!(
        "对外入口探测失败（http://127.0.0.1:{port}/health/ready）：Nginx 无法访问 backend，站点会返回 502，请查看上方诊断。"
    )))
}

pub fn converge_stack(ctx: &AppContext, timeout: u64) -> MResult<bool> {
    ctx.docker.compose(
        &cmd(&["up", "-d", "--remove-orphans"]),
        true,
        Some(timeout),
        None,
    )?;

    if !ctx.manager.component_enabled("backend") {
        // 后端组件被主动关闭 = 站点整体下线：连对外入口一起停，避免留下 502 的死入口
        for service in ["nginx", "backend"] {
            ctx.docker
                .compose(&cmd(&["stop", "-t", "30", service]), false, Some(120), None)?;
        }
        out("组件开关：Pylai OS 后端已关闭，站点已下线（属预期）。");
        return Ok(false);
    }

    if !ctx
        .docker
        .wait_healthy(ctx.state.api_port() as u16, None, 300)?
    {
        ctx.docker.dump_diagnostics(200)?;
        return Err(ManageError(
            "健康检查未通过：backend 未就绪，请查看上方诊断。".to_string(),
        ));
    }

    if !ctx.docker.service_running("nginx") {
        ctx.docker.dump_diagnostics(200)?;
        return Err(ManageError(
            "对外入口 Nginx 未运行：站点会返回 502（backend 健康不代表站点可用）。请查看上方 nginx 日志排查。"
                .to_string(),
        ));
    }

    verify_public_entry(ctx, None)?;
    out("启动完成：backend、nginx 与对外入口均已就绪。");
    Ok(true)
}

pub fn service_action(ctx: &AppContext, action: ServiceAction) -> MResult<()> {
    match action {
        ServiceAction::Status => {
            ctx.docker.print_status()?;
            if ctx.state.installed() && ctx.docker.service_running("nginx") {
                let port = ctx.state.public_port() as u16;
                match crate::compose::probe_http(
                    &format!("http://127.0.0.1:{port}/health/ready"),
                    5,
                ) {
                    Some(200) => out(format!(
                        "  对外入口探测: 200（http://127.0.0.1:{port}/health/ready）"
                    )),
                    code => out(format!(
                        "⚠ 对外入口探测失败（{}）：站点可能返回 502，执行 start 修复",
                        code.map(|c| c.to_string())
                            .unwrap_or_else(|| "不可达".to_string())
                    )),
                }
            }
            Ok(())
        }
        _ => {
            ctx.require_installed()?;
            match action {
                ServiceAction::Start => {
                    if let Err(e) = ctx.docker.validate_compose() {
                        out(format!("Compose 校验警告: {e}"));
                    }
                    converge_stack(ctx, 300)?;
                }
                ServiceAction::Stop => {
                    ctx.docker.stop()?;
                    out("已停止。");
                }
                ServiceAction::Restart => {
                    ctx.docker.restart()?;
                    converge_stack(ctx, 300)?;
                }
                ServiceAction::Status => unreachable!(),
            }
            Ok(())
        }
    }
}

// ============================================================================
// 测试
// ============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_substitute_basic() {
        let mut ctx = HashMap::new();
        ctx.insert("name".to_string(), "world".to_string());
        ctx.insert("Seed_X".to_string(), "y".to_string());
        assert_eq!(
            template_safe_substitute("Hello $name!", &ctx),
            "Hello world!"
        );
        assert_eq!(template_safe_substitute("a=${name}", &ctx), "a=world");
        assert_eq!(template_safe_substitute("$unknown", &ctx), "$unknown");
        assert_eq!(template_safe_substitute("${unknown}", &ctx), "${unknown}");
        assert_eq!(template_safe_substitute("$$name", &ctx), "$name");
        assert_eq!(template_safe_substitute("$5x", &ctx), "$5x");
        // 大小写不敏感（Python flags=IGNORECASE）
        assert_eq!(template_safe_substitute("$NAME", &ctx), "world");
    }

    #[test]
    fn toml_block_replace() {
        let text = "[Server]\nUrl = \"http://x\"\nPort = 5000\n\n[Other]\nA = 1\n";
        let out = replace_toml_block_value(text, "[Server]", "Url", "\"http://y\"").unwrap();
        assert!(out.contains("Url = \"http://y\""));
        assert!(out.contains("Port = 5000"));
        assert!(out.contains("[Other]"));
        // 追加新键
        let out2 = replace_toml_block_value(text, "[Server]", "New", "true").unwrap();
        assert!(out2.contains("New = true\n"));
    }

    #[test]
    fn scope_key_migration() {
        let text = "[OpenIddict.Scopes]\nopenId = true\n# 基础资料\nprofileBasic = false\nprofileMail = true\nofflineAccess = true\n\n[Server]\nPort = 5000\n";
        let out = migrate_legacy_scope_keys(text).unwrap();
        assert_eq!(
            out,
            "[OpenIddict.Scopes]\nopenId = true\n# 基础资料\nprofile = false\nemail = true\nofflineAccess = true\n\n[Server]\nPort = 5000\n"
        );
        // 幂等：无旧键时零改动
        assert!(migrate_legacy_scope_keys(&out).is_none());
        // 新键已存在时丢弃旧键行
        let dup = "[OpenIddict.Scopes]\nprofile = true\nprofileBasic = false\n";
        assert_eq!(
            migrate_legacy_scope_keys(dup).unwrap(),
            "[OpenIddict.Scopes]\nprofile = true\n"
        );
        // 无该段落时零改动
        assert!(migrate_legacy_scope_keys("[Server]\nPort = 5000\n").is_none());
    }

    #[test]
    fn mask_secrets() {
        let masked = mask_config_text("[X]\nPassword = \"secret\"\nName = \"ok\"\n");
        assert!(masked.contains("Password = \"***\""));
        assert!(masked.contains("Name = \"ok\""));
    }

    #[test]
    fn iso_format() {
        assert_eq!(fmt_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(fmt_iso(1766228158), "2025-12-20T10:55:58Z");
    }

    #[test]
    fn valid_cidrs() {
        assert!(is_valid_cidr("172.16.0.0/12"));
        assert!(is_valid_cidr("::1/128"));
        assert!(!is_valid_cidr("172.16.0.0"));
        assert!(!is_valid_cidr("1.2.3.4/33"));
    }
}
