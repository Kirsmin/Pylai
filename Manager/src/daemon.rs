// 常驻更新守护进程。对应 Python daemon.py。
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::core::*;
use crate::install::{UpdateArgs, UpdateService};
use crate::release::{ReleaseClient, version_gt};

const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;

static STOP_FLAG: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_sig: libc::c_int) {
    STOP_FLAG.store(true, Ordering::SeqCst);
}

pub fn pid_file() -> PathBuf {
    home().join("daemon.pid")
}
pub fn log_file() -> PathBuf {
    home().join("daemon.log")
}

fn read_pid() -> Option<i32> {
    fs::read_to_string(pid_file()).ok()?.trim().parse().ok()
}

fn pid_alive(pid: i32) -> bool {
    // 仅当 pid 属于本工具的 daemon run 进程时才视为存活（防 pid 复用误杀）
    let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let text = String::from_utf8_lossy(&cmdline).replace('\0', " ");
    text.contains("daemon") && text.contains("run")
}

pub fn is_running() -> bool {
    read_pid().map(pid_alive).unwrap_or(false)
}

fn log(message: &str) {
    out(format!("[{}] {message}", utc_now_iso()));
}

pub fn check_once(ctx: &AppContext) {
    // 每轮重读配置与状态：设置修改（间隔/开关/镜像源）无需重启常驻进程即生效
    let manager = ManagerConfig::new(Some(ctx.manager.path.clone()));
    let mut state = State::new();
    let client = ReleaseClient::new(&manager);

    let Some((version, _, _)) = client.check_latest(manager.include_prerelease()) else {
        log("检查失败：无法获取远端版本信息。");
        return;
    };

    if state.installed() {
        state.set("latest_version", json!(version));
        state.set("latest_check_at", json!(utc_now_iso()));
        if let Err(e) = state.save() {
            log(&format!("写入 state.json 失败: {e}"));
        }
    }

    let newer_manager = version_gt(&version, VERSION);
    let newer_app = state.installed() && version_gt(&version, &state.version());
    if !newer_manager && !newer_app {
        log(&format!("已是最新（远端 v{version}）。"));
        return;
    }

    let app_part = if state.installed() {
        format!("，Pylai v{}", state.version())
    } else {
        String::new()
    };
    log(&format!(
        "发现新版本 v{version}（当前管理工具 v{VERSION}{app_part}）。"
    ));

    if manager.skip_version().as_deref() == Some(version.as_str()) {
        log(&format!("版本 {version} 已标记跳过，不自动更新。"));
        return;
    }
    if !manager.auto_update() {
        log("自动更新未开启，仅提示。");
        return;
    }

    log("自动更新已开启，开始自动更新。");
    let mut fresh_ctx = AppContext::create(Some(ctx.manager.path.clone()));
    let update_args = UpdateArgs {
        check_only: false,
        from_remote: true,
        version: Some(version.clone()),
        yes: true,
        dry_run: false,
        verbose: false,
        force_pg_upgrade: false,
        force: false,
    };
    match UpdateService::update_cli(&mut fresh_ctx, &update_args) {
        Ok(()) => log("自动更新流程结束。"),
        Err(e) => log(&format!("自动更新失败: {e}")),
    }
}

pub fn run(ctx: &AppContext) {
    if let Some(pid) = read_pid()
        && pid != std::process::id() as i32
        && pid_alive(pid)
    {
        log(&format!("常驻进程已在运行（pid {pid}），本次启动退出。"));
        return;
    }

    unsafe {
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = handle_signal as *const () as usize;
        act.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGTERM, &act, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &act, std::ptr::null_mut());
    }

    STOP_FLAG.store(false, Ordering::SeqCst);
    let _ = fs::write(pid_file(), format!("{}\n", std::process::id()));
    ensure_home();

    let manager = ManagerConfig::new(Some(ctx.manager.path.clone()));
    log(&format!(
        "常驻进程启动：检查间隔 {} 分钟，自动更新{}。",
        manager.check_interval_minutes(),
        if manager.auto_update() {
            "已开启"
        } else {
            "未开启"
        }
    ));

    while !STOP_FLAG.load(Ordering::SeqCst) {
        check_once(ctx);
        let interval_mins =
            ManagerConfig::new(Some(ctx.manager.path.clone())).check_interval_minutes() as u64;
        let deadline = Instant::now() + Duration::from_secs(interval_mins * 60);
        while !STOP_FLAG.load(Ordering::SeqCst) && Instant::now() < deadline {
            let remain = deadline.saturating_duration_since(Instant::now());
            thread::sleep(remain.min(Duration::from_secs(5)));
        }
    }

    if read_pid() == Some(std::process::id() as i32) {
        let _ = fs::remove_file(pid_file());
    }
    log("常驻进程已退出。");
}

fn spawn_daemon(ctx: &AppContext) -> bool {
    ensure_home();
    let entry = match std::env::current_exe() {
        Ok(e) => e,
        Err(_) => return false,
    };
    let lf = log_file();
    if lf.is_file() && lf.metadata().map(|m| m.len()).unwrap_or(0) > LOG_MAX_BYTES {
        let _ = fs::write(&lf, "");
    }
    let log_fd = match fs::OpenOptions::new().create(true).append(true).open(&lf) {
        Ok(f) => f,
        Err(_) => return false,
    };
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&lf, fs::Permissions::from_mode(0o600));
    }
    let log_err = match log_fd.try_clone() {
        Ok(f) => f,
        Err(_) => return false,
    };

    let mut command = Command::new(entry);
    command
        .arg("--config")
        .arg(&ctx.manager.path)
        .arg("daemon")
        .arg("run")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_fd))
        .stderr(Stdio::from(log_err))
        .current_dir(home())
        .process_group(0);

    match command.spawn() {
        Ok(child) => child.id() > 0,
        Err(_) => false,
    }
}

pub fn ensure(ctx: &AppContext) {
    if ctx.manager.daemon_stopped() || is_running() {
        return;
    }
    let _ = spawn_daemon(ctx);
}

pub fn start(ctx: &AppContext) -> MResult<()> {
    let mut mgr = ManagerConfig::new(Some(ctx.manager.path.clone()));
    mgr.set_daemon_stopped(false)?;
    if is_running() {
        out("常驻进程已在运行。");
        return Ok(());
    }
    if spawn_daemon(ctx) {
        out(format!(
            "常驻进程已后台启动（日志: {}）。",
            log_file().display()
        ));
        Ok(())
    } else {
        Err(ManageError("无法启动常驻进程。".to_string()))
    }
}

pub fn stop(ctx: &AppContext) -> MResult<()> {
    let mut mgr = ManagerConfig::new(Some(ctx.manager.path.clone()));
    mgr.set_daemon_stopped(true)?;
    let Some(pid) = read_pid() else {
        out("常驻进程未在运行。");
        return Ok(());
    };
    if !pid_alive(pid) {
        // 清理残留 pid 文件
        let _ = fs::remove_file(pid_file());
        out("常驻进程未在运行。");
        return Ok(());
    }

    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && pid_alive(pid) {
        thread::sleep(Duration::from_millis(200));
    }
    if pid_alive(pid) {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    let _ = fs::remove_file(pid_file());
    out("常驻进程已停止；菜单启动不再自动拉起，可用 daemon start 恢复。");
    Ok(())
}

pub fn status(ctx: &AppContext) {
    let manager = &ctx.manager;
    let state = State::new();

    match read_pid().filter(|p| pid_alive(*p)) {
        Some(pid) => out(format!("常驻进程：运行中（pid {pid}）")),
        None => out("常驻进程：未运行"),
    }

    out(format!(
        "检查间隔：{} 分钟",
        manager.check_interval_minutes()
    ));
    out(format!(
        "自动更新：{}（开启后自动升级管理工具与 Pylai）",
        if manager.auto_update() {
            "已开启"
        } else {
            "未开启"
        }
    ));
    out(format!("菜单自动拉起：{}", (!manager.daemon_stopped())));

    let latest = state
        .get("latest_version")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let checked = state
        .get("latest_check_at")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !latest.is_empty() && !checked.is_empty() {
        out(format!("最近一次检查：{checked}，远端最新 v{latest}"));
    } else if !latest.is_empty() {
        out(format!("远端最新版本：v{latest}"));
    } else {
        out("尚无检查记录（常驻进程启动后立即检查第一轮）。");
    }

    out(format!("日志文件：{}", log_file().display()));
}
