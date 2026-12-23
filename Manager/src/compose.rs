// Docker Compose 封装、四服务编排模板生成与 Nginx 配置生成。
// 对应 Python core.py 中 DockerCompose / ComposeConfig。
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;

use crate::core::*;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
    Status,
}

pub fn probe_http(url: &str, timeout_secs: u64) -> Option<u16> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(timeout_secs))
        .redirects(0)
        .build();
    match agent.get(url).call() {
        Ok(resp) => Some(resp.status()),
        Err(ureq::Error::Status(code, _)) => Some(code),
        Err(_) => None,
    }
}

fn probe_http_body(url: &str, timeout_secs: u64) -> (Option<u16>, String) {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(timeout_secs))
        .redirects(0)
        .build();
    match agent.get(url).call() {
        Ok(resp) => {
            let status = resp.status();
            let mut body = String::new();
            let _ = resp.into_reader().take(8192).read_to_string(&mut body);
            (Some(status), body.chars().take(500).collect())
        }
        Err(ureq::Error::Status(code, resp)) => {
            let mut body = String::new();
            let _ = resp.into_reader().take(8192).read_to_string(&mut body);
            (Some(code), body.chars().take(500).collect())
        }
        Err(e) => (None, e.to_string().chars().take(200).collect()),
    }
}

pub struct DockerCompose {
    pub project: String,
    pub compose_file: PathBuf,
    pub env_file: PathBuf,
    pub override_file: PathBuf,
}

impl DockerCompose {
    pub fn new(project: String) -> Self {
        DockerCompose {
            project,
            compose_file: home().join("docker-compose.yml"),
            env_file: home().join(".env"),
            override_file: override_file(),
        }
    }

    pub fn ensure_docker(&self) -> MResult<()> {
        if which("docker").is_none() {
            return Err(ManageError("未找到 docker，请先安装 Docker。".to_string()));
        }
        if run(&cmd(&["docker", "info"]), false, None, None)?.code != 0 {
            return Err(ManageError(
                "Docker daemon 不可用，请启动 Docker 服务。".to_string(),
            ));
        }
        if run(&cmd(&["docker", "compose", "version"]), false, None, None)?.code != 0 {
            return Err(ManageError(
                "未找到 docker compose 插件，请先安装：Arch: pacman -S docker-compose；Debian/Ubuntu: apt install docker-compose-plugin；RHEL/Fedora: dnf install docker-compose-plugin。"
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn compose_files(&self) -> Vec<String> {
        let mut files = vec![
            "-f".to_string(),
            self.compose_file.to_string_lossy().into_owned(),
        ];
        if self.override_file.is_file() {
            files.push("-f".to_string());
            files.push(self.override_file.to_string_lossy().into_owned());
        }
        files
    }

    pub fn base_cmd(&self) -> Vec<String> {
        let mut v = vec![
            "docker".to_string(),
            "compose".to_string(),
            "-p".to_string(),
            self.project.clone(),
            "--env-file".to_string(),
            self.env_file.to_string_lossy().into_owned(),
        ];
        v.extend(self.compose_files());
        v
    }

    pub fn compose(
        &self,
        args: &[String],
        check: bool,
        timeout: Option<u64>,
        stdin_data: Option<&str>,
    ) -> MResult<CmdResult> {
        let mut full = self.base_cmd();
        full.extend(args.iter().cloned());
        if matches!(
            args.first().map(String::as_str),
            Some("up" | "down" | "start" | "stop" | "restart" | "pull")
        ) {
            run_live(&full, check, timeout, stdin_data)
        } else {
            run(&full, check, timeout, stdin_data)
        }
    }

    pub fn docker(
        &self,
        args: &[String],
        check: bool,
        timeout: Option<u64>,
        stdin_data: Option<&str>,
    ) -> MResult<CmdResult> {
        let mut full = vec!["docker".to_string()];
        full.extend(args.iter().cloned());
        if matches!(args.first().map(String::as_str), Some("load" | "pull")) {
            run_live(&full, check, timeout, stdin_data)
        } else {
            run(&full, check, timeout, stdin_data)
        }
    }

    pub fn parse_ps_json(text: &str) -> Vec<Value> {
        // compose ps --format json：v2 为 JSONL，旧版为数组
        let mut entries = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Ok(item) = serde_json::from_str::<Value>(line) {
                match item {
                    Value::Array(arr) => entries.extend(arr),
                    other => entries.push(other),
                }
            }
        }
        if !entries.is_empty() {
            return entries;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Array(arr)) => arr,
            Ok(other) => vec![other],
            Err(_) => Vec::new(),
        }
    }

    pub fn service_status(&self, service: &str) -> &'static str {
        if let Ok(result) = self.compose(
            &cmd(&["ps", "--format", "json", service]),
            false,
            None,
            None,
        ) {
            for e in Self::parse_ps_json(&result.stdout) {
                if e.get("Service").and_then(|v| v.as_str()) == Some(service)
                    && e.get("State").and_then(|v| v.as_str()) == Some("running")
                {
                    return "running";
                }
            }
        }
        "exited"
    }

    pub fn service_running(&self, service: &str) -> bool {
        self.service_status(service) == "running"
    }

    pub fn write_env(&self, answers: &InstallAnswers) -> MResult<()> {
        atomic_write(
            &self.env_file,
            &(answers.env_lines().join("\n") + "\n"),
            0o600,
        )
    }

    pub fn set_backend_image(&self, image: &str) -> MResult<()> {
        if !self.compose_file.is_file() {
            return Err(ManageError(
                "docker-compose.yml 不存在，请先执行安装。".to_string(),
            ));
        }
        let text = fs::read_to_string(&self.compose_file)?;
        let replaced = BACKEND_IMAGE_RE
            .replace(&text, format!("${{1}}{image}").as_str())
            .into_owned();
        fs::write(&self.compose_file, replaced)?;
        Ok(())
    }

    pub fn start(&self, image: &str, answers: &InstallAnswers) -> MResult<()> {
        self.write_env(answers)?;
        self.set_backend_image(image)?;
        self.compose(
            &cmd(&["up", "-d", "--remove-orphans"]),
            true,
            Some(300),
            None,
        )?;
        Ok(())
    }

    pub fn stop(&self) -> MResult<()> {
        self.compose(&cmd(&["stop", "-t", "30"]), true, Some(120), None)?;
        Ok(())
    }

    pub fn restart(&self) -> MResult<()> {
        self.compose(&cmd(&["restart", "-t", "30"]), true, Some(120), None)?;
        Ok(())
    }

    pub fn compose_passthrough(&self, args: &[String]) -> MResult<i32> {
        if !self.compose_file.is_file() {
            return Err(ManageError(
                "docker-compose.yml 不存在，请先执行安装。".to_string(),
            ));
        }
        let mut full = self.base_cmd();
        full.extend(args.iter().cloned());
        out(format!("$ {}", full.join(" ")));
        let status = Command::new(&full[0])
            .args(&full[1..])
            .status()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    ManageError("未找到 docker，请先安装 Docker。".to_string())
                } else {
                    ManageError(e.to_string())
                }
            })?;
        Ok(status.code().unwrap_or(1))
    }

    pub fn file_hash_in(&self, path: &str, service: &str) -> Option<String> {
        let result = self
            .compose(
                &cmd(&["exec", "-T", service, "sha256sum", path]),
                false,
                Some(60),
                None,
            )
            .ok()?;
        if result.code != 0 {
            return None;
        }
        result.stdout.split_whitespace().next().map(String::from)
    }

    pub fn public_entry_ok(&self, public_port: u16, attempts: usize) -> bool {
        let url = format!("http://127.0.0.1:{public_port}/health/ready");
        for index in 0..attempts.max(1) {
            if index > 0 {
                thread::sleep(Duration::from_secs(2));
            }
            if probe_http(&url, 5) == Some(200) {
                return true;
            }
        }
        false
    }

    pub fn print_status(&self) -> MResult<()> {
        if !self.compose_file.is_file() {
            out("尚未安装（docker-compose.yml 不存在）。");
            return Ok(());
        }
        let result = self.compose(&cmd(&["ps", "-a", "--format", "json"]), false, None, None)?;
        let entries = Self::parse_ps_json(&result.stdout);
        if entries.is_empty() {
            out("未找到服务。");
            return Ok(());
        }
        let mut down = Vec::new();
        for entry in &entries {
            let name = entry
                .get("Name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    entry
                        .get("Service")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("unknown");
            let state = entry
                .get("State")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown");
            let status = entry.get("Status").and_then(|v| v.as_str()).unwrap_or("");
            let health = entry.get("Health").and_then(|v| v.as_str()).unwrap_or("");
            let suffix = if health.is_empty() {
                String::new()
            } else {
                format!(" [{health}]")
            };
            if state == "running" {
                out(format!("  {name}: {state} ({status}){suffix}"));
            } else {
                out(format!("⚠ {name}: {state} ({status}){suffix}"));
                down.push(name.to_string());
            }
        }
        if down.is_empty() {
            out("全部服务运行中。");
            return Ok(());
        }
        out(format!("⚠ 未运行的服务: {}", down.join(", ")));
        if down.iter().any(|n| n.contains("nginx")) {
            out("  对外入口 Nginx 未运行 → 站点会返回 502（后端健康≠站点可用）。");
        }
        out("  修复：ManagePylai start（收敛全部服务）；手动操作：ManagePylai compose up -d nginx");
        Ok(())
    }

    pub fn down(&self) -> MResult<()> {
        self.compose(&cmd(&["down", "-v"]), true, Some(120), None)?;
        Ok(())
    }

    pub fn validate_compose(&self) -> MResult<()> {
        let result = self.compose(&cmd(&["config", "--quiet"]), false, None, None)?;
        if result.code != 0 {
            let detail = if !result.stderr.trim().is_empty() {
                result.stderr.trim()
            } else {
                result.stdout.trim()
            };
            return Err(ManageError(format!(
                "docker-compose.yml 校验失败:\n{detail}"
            )));
        }
        Ok(())
    }

    fn check_log_time(value: Option<&str>, flag: &str) -> MResult<()> {
        static RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
            Regex::new(r"^\d+[smhdw]$|^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2})?(\.\d+)?(Z|[+-]\d{2}:?\d{2})?$").unwrap()
        });
        if let Some(v) = value
            && !v.is_empty()
            && !RE.is_match(v)
        {
            return Err(ManageError(format!(
                "{flag} 格式不正确: {v}（示例: 15m、1h、2026-10-31T10:00、2026-10-31T10:00:00+08:00）"
            )));
        }
        Ok(())
    }

    fn logs_args(
        &self,
        services: &[String],
        tail: &str,
        follow: bool,
        since: Option<&str>,
        until: Option<&str>,
    ) -> Vec<String> {
        let mut args = vec!["logs".to_string(), "--timestamps".to_string()];
        if let Some(s) = since
            && !s.is_empty()
        {
            args.push("--since".to_string());
            args.push(s.to_string());
        }
        if let Some(u) = until
            && !u.is_empty()
        {
            args.push("--until".to_string());
            args.push(u.to_string());
        }
        args.push("--tail".to_string());
        args.push(tail.to_string());
        if follow {
            args.push("-f".to_string());
        }
        for s in services {
            args.push(s.clone());
        }
        args
    }

    /// Popen + 逐行读取转发（流式，不整段捕获），Ctrl+C 后终止独立进程组。
    fn stream_lines(&self, log_args: &[String], predicate: &dyn Fn(&str) -> bool) -> MResult<()> {
        use std::os::unix::process::CommandExt;
        let full = self.base_cmd();
        let mut all = full;
        all.extend(log_args.iter().cloned());
        let mut command = Command::new(&all[0]);
        command.args(&all[1..]);
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::from(std::io::stdout()));
        command.process_group(0);
        let mut child = command.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ManageError("未找到 docker，请先安装 Docker。".to_string())
            } else {
                ManageError(e.to_string())
            }
        })?;
        if let Ok(pid) = child.id().try_into() {
            ACTIVE_PGID.store(pid, Ordering::SeqCst);
        }
        if let Some(stdout) = child.stdout.take() {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                if SIGINT_FLAG.load(Ordering::SeqCst) {
                    break;
                }
                match line {
                    Ok(l) => {
                        if predicate(&l) {
                            out(l);
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        if SIGINT_FLAG.load(Ordering::SeqCst) {
            SIGINT_FLAG.store(false, Ordering::SeqCst);
            out("\n[正在停止日志跟踪...]");
        }
        terminate_child_group(&mut child);
        ACTIVE_PGID.store(0, Ordering::SeqCst);
        Ok(())
    }

    pub fn logs_text(
        &self,
        tail: &str,
        follow: bool,
        services: &[String],
        since: Option<&str>,
        until: Option<&str>,
        grep: Option<&str>,
    ) -> MResult<Option<String>> {
        Self::check_log_time(since, "--since")?;
        Self::check_log_time(until, "--until")?;
        let pattern = match grep {
            Some(g) if !g.is_empty() => {
                out("[提示] --grep 仅为显示过滤，不改变后端日志级别。");
                Some(Regex::new(g).map_err(|e| ManageError(format!("--grep 正则无效: {e}")))?)
            }
            _ => None,
        };
        let tail_num: Option<i64> = if tail.chars().all(|c| c.is_ascii_digit()) && !tail.is_empty()
        {
            tail.parse().ok()
        } else {
            None
        };

        if follow || tail_num.is_none() || tail_num.unwrap() > LOG_CAPTURE_LIMIT {
            if !follow {
                out(
                    "[警告] 正在输出全部历史日志，大日志量时请优先使用 --tail/--since 或 --export。",
                );
            }
            let args = self.logs_args(services, tail, follow, since, until);
            self.stream_lines(&args, &|line| {
                pattern.as_ref().map(|p| p.is_match(line)).unwrap_or(true)
            })?;
            return Ok(None);
        }

        let args = self.logs_args(services, tail, false, since, until);
        let result = self.compose(&args, false, None, None)?;
        let text = format!("{}{}", result.stdout, result.stderr);
        if let Some(p) = pattern {
            let mut filtered = String::new();
            for line in text.split_inclusive('\n') {
                if p.is_match(line) {
                    filtered.push_str(line);
                }
            }
            Ok(Some(filtered))
        } else {
            Ok(Some(text))
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn view_logs(
        &self,
        tail: &str,
        follow: bool,
        services: &[String],
        verbose: bool,
        since: Option<&str>,
        until: Option<&str>,
        grep: Option<&str>,
    ) -> MResult<()> {
        if !self.compose_file.is_file() {
            out("尚未安装（docker-compose.yml 不存在）。");
            return Ok(());
        }
        let mut services = services.to_vec();
        if follow {
            let checks: Vec<String> = if services.is_empty() {
                vec!["backend".to_string()]
            } else {
                services.clone()
            };
            for svc in &checks {
                if !self.service_running(svc) {
                    out(format!("! 服务未运行，无法跟踪: {svc}"));
                    out("  提示：已退出的服务可改用「最近日志」查看历史输出。");
                    return Ok(());
                }
            }
        }

        let mut tail = tail.to_string();
        if verbose {
            out("verbose：全部服务、全部历史、仅用于诊断。");
            services = Vec::new();
            tail = "all".to_string();
            self.print_service_status_brief()?;
        }

        if is_stdout_tty() {
            return self.view_logs_tui(&tail, follow, &services, verbose, since, until, grep);
        }
        if follow {
            self.stream_logs(&tail, &services, verbose, since, until, grep)
        } else {
            if let Some(text) = self.logs_text(&tail, false, &services, since, until, grep)? {
                let trimmed = text.trim();
                out(if trimmed.is_empty() {
                    "（暂无日志输出）"
                } else {
                    trimmed
                });
            }
            Ok(())
        }
    }

    fn stream_logs(
        &self,
        tail: &str,
        services: &[String],
        verbose: bool,
        since: Option<&str>,
        until: Option<&str>,
        grep: Option<&str>,
    ) -> MResult<()> {
        let title = if services.is_empty() {
            "全部服务".to_string()
        } else {
            services.join(" + ")
        };
        out(format!("\n实时日志 · {title}（Ctrl+C 退出）"));
        let pattern = match grep {
            Some(g) if !g.is_empty() => {
                Some(Regex::new(g).map_err(|e| ManageError(format!("--grep 正则无效: {e}")))?)
            }
            _ => None,
        };
        let args = self.logs_args(services, tail, true, since, until);
        self.stream_lines(&args, &|line| {
            let base = pattern.as_ref().map(|p| p.is_match(line)).unwrap_or(true);
            (verbose || !is_nginx_noise(line)) && base
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn view_logs_tui(
        &self,
        tail: &str,
        follow: bool,
        services: &[String],
        show_noise: bool,
        since: Option<&str>,
        until: Option<&str>,
        grep: Option<&str>,
    ) -> MResult<()> {
        if let Some(g) = grep
            && !g.is_empty()
        {
            Regex::new(g).map_err(|e| ManageError(format!("--grep 正则无效: {e}")))?;
        }
        let title = if services.is_empty() {
            "全部服务".to_string()
        } else {
            services.join(" + ")
        };
        let title = format!("服务日志 · {title}");
        if follow {
            use std::os::unix::process::CommandExt;
            use std::sync::mpsc;
            let full = self.base_cmd();
            let args = self.logs_args(services, tail, true, since, until);
            let mut command = Command::new(&full[0]);
            command.args(full[1..].iter().chain(args.iter()));
            command
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0);
            let mut child = command.spawn()?;
            ACTIVE_PGID.store(child.id() as i32, Ordering::SeqCst);
            let (tx, rx) = mpsc::channel();
            for pipe in [
                child
                    .stdout
                    .take()
                    .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
                child
                    .stderr
                    .take()
                    .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
            ]
            .into_iter()
            .flatten()
            {
                let tx = tx.clone();
                thread::spawn(move || {
                    let mut reader = BufReader::new(pipe);
                    let mut buf = Vec::new();
                    loop {
                        buf.clear();
                        match std::io::BufRead::read_until(&mut reader, b'\n', &mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let line = String::from_utf8_lossy(&buf)
                                    .trim_end_matches(['\r', '\n'])
                                    .to_string();
                                if tx.send(line).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
            drop(tx);
            let res = crate::tui::run_log_viewer(crate::tui::LogViewerOptions {
                title,
                initial_lines: Vec::new(),
                receiver: Some(rx),
                initial_filter: grep.map(String::from),
                show_noise,
                follow_tail: true,
            });
            terminate_child_group(&mut child);
            ACTIVE_PGID.store(0, Ordering::SeqCst);
            SIGINT_FLAG.store(false, Ordering::SeqCst);
            return res;
        }

        use std::os::unix::process::CommandExt;
        let full = self.base_cmd();
        let args = self.logs_args(services, tail, false, since, until);
        let mut all = full;
        all.extend(args);
        let mut command = Command::new(&all[0]);
        command.args(&all[1..]);
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = command.spawn()?;
        ACTIVE_PGID.store(child.id() as i32, Ordering::SeqCst);
        let lines = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let mut threads = Vec::new();
        for pipe in [
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let lines = std::sync::Arc::clone(&lines);
            threads.push(thread::spawn(move || {
                let mut reader = BufReader::new(pipe);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    match std::io::BufRead::read_until(&mut reader, b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buf)
                                .trim_end_matches(['\r', '\n'])
                                .to_string();
                            if let Ok(mut q) = lines.lock() {
                                q.push_back(line);
                                while q.len() > 20_000 {
                                    q.pop_front();
                                }
                            }
                        }
                    }
                }
            }));
        }
        let status = child.wait()?;
        ACTIVE_PGID.store(0, Ordering::SeqCst);
        for handle in threads {
            let _ = handle.join();
        }
        if SIGINT_FLAG.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        if !status.success() {
            return Err(ManageError(format!(
                "读取日志失败（退出码 {:?}）",
                status.code()
            )));
        }
        let initial_lines = lines
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default();
        crate::tui::run_log_viewer(crate::tui::LogViewerOptions {
            title,
            initial_lines,
            receiver: None,
            initial_filter: grep.map(String::from),
            show_noise,
            follow_tail: false,
        })
    }

    pub fn export_logs(
        &self,
        dest: &Path,
        services: &[String],
        since: Option<&str>,
        tail: &str,
    ) -> MResult<()> {
        Self::check_log_time(since, "--since")?;
        let services: Vec<String> = if services.is_empty() {
            vec!["backend", "postgres", "redis", "nginx"]
                .into_iter()
                .map(String::from)
                .collect()
        } else {
            services.to_vec()
        };
        let dest = expand_tilde_path(&dest.to_string_lossy());
        let name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !(name.ends_with(".tar.gz") || name.ends_with(".tgz")) {
            return Err(ManageError(
                "导出文件需以 .tar.gz（或 .tgz）结尾。".to_string(),
            ));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        out(format!(
            "导出日志诊断包: {}（服务: {}）",
            dest.display(),
            services.join(", ")
        ));
        let tmpdir = std::env::temp_dir().join(format!("pylai-logs-{}", token_hex(4)));
        fs::create_dir_all(&tmpdir)?;

        let result = (|| -> MResult<()> {
            let file = fs::File::create(&dest)?;
            let gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(gz);
            for svc in &services {
                let member = format!("{svc}.log");
                let tmp = tmpdir.join(&member);
                self.write_logs_redacted(
                    &tmp,
                    &self.logs_args(std::slice::from_ref(svc), tail, false, since, None),
                )?;
                let mut header = tar::Header::new_gnu();
                header.set_size(fs::metadata(&tmp)?.len());
                header.set_mode(0o600);
                header.set_cksum();
                builder.append_data(&mut header, &member, fs::File::open(&tmp)?)?;
                out(format!("  ✓ {member}"));
            }
            let gz = builder
                .into_inner()
                .map_err(|e| ManageError(e.to_string()))?;
            gz.finish().map_err(|e| ManageError(e.to_string()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&dest, fs::Permissions::from_mode(0o600))?;
            }
            out(format!(
                "已导出（权限 600，内容已脱敏）: {}",
                dest.display()
            ));
            Ok(())
        })();
        let _ = fs::remove_dir_all(&tmpdir);
        if result.is_err() && SIGINT_FLAG.swap(false, Ordering::SeqCst) {
            let _ = fs::remove_file(&dest);
            return Err(ManageError("导出已取消，临时文件已清理。".to_string()));
        }
        result
    }

    fn write_logs_redacted(&self, path: &Path, log_args: &[String]) -> MResult<()> {
        use std::os::unix::process::CommandExt;
        let mut all = self.base_cmd();
        all.extend(log_args.iter().cloned());
        let mut command = Command::new(&all[0]);
        command.args(&all[1..]);
        command.stdout(Stdio::piped()).stderr(Stdio::null());
        command.process_group(0);
        let mut child = command.spawn()?;
        ACTIVE_PGID.store(child.id() as i32, Ordering::SeqCst);
        if let Some(stdout) = child.stdout.take() {
            let mut f = fs::File::create(path)?;
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                if SIGINT_FLAG.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(l) = line else { break };
                writeln!(f, "{}", redact_log_line(&l))?;
            }
        }
        let _ = child.wait();
        terminate_child_group(&mut child);
        ACTIVE_PGID.store(0, Ordering::SeqCst);
        Ok(())
    }

    fn print_service_status_brief(&self) -> MResult<()> {
        let result = self.compose(&cmd(&["ps", "-a", "--format", "json"]), false, None, None)?;
        if result.code != 0 || result.stdout.trim().is_empty() {
            return Ok(());
        }
        let entries = Self::parse_ps_json(&result.stdout);
        if entries.is_empty() {
            return Ok(());
        }
        out("  当前服务状态:");
        for e in &entries {
            let name = e
                .get("Name")
                .and_then(|v| v.as_str())
                .or_else(|| e.get("Service").and_then(|v| v.as_str()))
                .unwrap_or("unknown");
            let state = e.get("State").and_then(|v| v.as_str()).unwrap_or("unknown");
            let status = e
                .get("Status")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let health = e.get("Health").and_then(|v| v.as_str()).unwrap_or("");
            let health_str = if health.is_empty() {
                String::new()
            } else {
                format!(" [{health}]")
            };
            out(format!("    • {name}: {state} ({status}){health_str}"));
        }
        Ok(())
    }

    pub fn dump_diagnostics(&self, tail: i64) -> MResult<()> {
        out("\n--- 诊断信息 ---");
        let ps = self.compose(&cmd(&["ps", "-a"]), false, None, None)?;
        if !ps.stdout.trim().is_empty() || !ps.stderr.trim().is_empty() {
            let text = if !ps.stdout.trim().is_empty() {
                ps.stdout.trim()
            } else {
                ps.stderr.trim()
            };
            out(text);
        } else {
            out("compose ps 无输出");
        }

        let mut services: Vec<String> = ["backend", "postgres", "redis", "nginx"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let listed = self.compose(&cmd(&["config", "--services"]), false, None, None)?;
        if listed.code == 0 && !listed.stdout.trim().is_empty() {
            services = listed.stdout.split_whitespace().map(String::from).collect();
            services.sort();
        }
        for svc in &services {
            out(format!("\n--- {svc} 日志（最近 {tail} 行）---"));
            let txt = self.logs_text(
                &tail.to_string(),
                false,
                std::slice::from_ref(svc),
                None,
                None,
                None,
            )?;
            let trimmed = txt.unwrap_or_default().trim().to_string();
            out(if trimmed.is_empty() {
                format!("（{svc} 暂无日志）")
            } else {
                trimmed
            });
        }

        out("\n[提示] 可执行：");
        out(format!(
            "  docker compose -p {} -f {} logs --tail 500 backend",
            self.project,
            self.compose_file.display()
        ));
        out(format!("  cat {}", config_file().display()));
        out(format!(
            "  docker compose -p {} -f {} ps -a",
            self.project,
            self.compose_file.display()
        ));
        Ok(())
    }

    pub fn exec_pylaios(
        &self,
        args: &[String],
        check: bool,
        timeout: Option<u64>,
        stdin_data: Option<&str>,
        service: &str,
    ) -> MResult<CmdResult> {
        let mut full = cmd(&["exec", "-T", "-i", service, PYLAIOS_BIN]);
        full.extend(args.iter().cloned());
        self.compose(&full, check, timeout, stdin_data)
    }

    pub fn load_image_tar(&self, tar_path: &Path) -> MResult<String> {
        let mut scope = crate::tui::start_task_scope("载入 Docker 镜像");
        let result = self.load_image_tar_inner(tar_path);
        if let Some(s) = &mut scope {
            s.close(result.is_ok());
        }
        result
    }

    fn load_image_tar_inner(&self, tar_path: &Path) -> MResult<String> {
        let fname = tar_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        out(format!("==> 加载镜像 {fname} ..."));
        let meta = parse_tar(tar_path);
        if let Some((_, arch)) = &meta {
            let cur = host_arch()?;
            if arch != cur {
                out(format!(
                    "[警告] 镜像架构 {arch} 与本机 {cur} 不一致，可能无法运行。"
                ));
            }
        }
        let result = self.docker(
            &cmd(&["load", "-i", &tar_path.to_string_lossy()]),
            true,
            Some(1200),
            None,
        )?;

        let mut candidates: Vec<String> = Vec::new();
        for line in format!("{}{}", result.stdout, result.stderr).lines() {
            if line.contains("Loaded image")
                && line.contains(':')
                && let Some((_, after)) = line.split_once("Loaded image")
                && let Some((_, name)) = after.split_once(':')
            {
                let name = name
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .trim()
                    .to_string();
                if !name.is_empty()
                    && let Some(last) = name.split_whitespace().last()
                {
                    candidates.push(last.to_string());
                }
            }
        }

        if let Some(last) = candidates.last()
            && self
                .docker(&cmd(&["image", "inspect", last]), false, None, None)?
                .code
                == 0
        {
            out(format!("  已加载: {last}"));
            return Ok(last.clone());
        }

        let (version, arch) = meta.unwrap_or_else(|| {
            (
                VERSION.to_string(),
                host_arch().unwrap_or("AMD64").to_string(),
            )
        });
        let expected = format!("pylaios:{version}-{arch}");
        if self
            .docker(&cmd(&["image", "inspect", &expected]), false, None, None)?
            .code
            == 0
        {
            out(format!("  已加载（按命名推断）: {expected}"));
            return Ok(expected);
        }

        let img_list = self.docker(
            &cmd(&["images", "--format", "{{.Repository}}:{{.Tag}}"]),
            false,
            None,
            None,
        )?;
        if !img_list.stdout.trim().is_empty() {
            for line in img_list.stdout.lines().rev() {
                if line.contains("pylaios") {
                    let trimmed = line.trim();
                    if self
                        .docker(&cmd(&["image", "inspect", trimmed]), false, None, None)?
                        .code
                        == 0
                    {
                        out(format!("  已加载（按列表推断）: {trimmed}"));
                        return Ok(trimmed.to_string());
                    }
                }
            }
        }

        Err(ManageError(format!(
            "无法确定镜像名称，请手动确认:\n{}\n{}",
            result.stdout, result.stderr
        )))
    }

    pub fn read_env(&self) -> EnvMap {
        if self.env_file.is_file() {
            parse_env_file(&self.env_file).unwrap_or_default()
        } else {
            EnvMap::new()
        }
    }

    pub fn wait_healthy(
        &self,
        api_port: u16,
        timeout: Option<u64>,
        warn_after: u64,
    ) -> MResult<bool> {
        let url = format!("http://127.0.0.1:{api_port}/health/ready");
        let start = Instant::now();
        let deadline = timeout.map(|t| start + Duration::from_secs(t));
        let tui = crate::tui::is_active();
        let tty = is_stdout_tty() && !tui;
        let mut last_log = 0u64;

        loop {
            if SIGINT_FLAG.load(Ordering::SeqCst) {
                SIGINT_FLAG.store(false, Ordering::SeqCst);
                crate::tui::clear_status();
                return Err(ManageError("健康检查已被 Ctrl+C 中断。".to_string()));
            }
            let elapsed = start.elapsed().as_secs();
            let (status, body) = probe_http_body(&url, 3);
            let code = status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "无响应".into());
            if status == Some(200) {
                crate::tui::clear_status();
                if tty {
                    fmt_write("\r\x1b[K");
                }
                out(format!("后端已就绪（耗时 {elapsed}s）。"));
                return Ok(true);
            }
            if self.service_status("backend") != "running" {
                crate::tui::clear_status();
                if tty {
                    fmt_write("\r\x1b[K");
                }
                out(format!("后端容器已退出（等待 {elapsed}s）。"));
                if !body.is_empty() {
                    out(&body[..body.len().min(300)]);
                }
                return Ok(false);
            }
            if let Some(dl) = deadline
                && Instant::now() >= dl
            {
                crate::tui::clear_status();
                if tty {
                    fmt_write("\r\x1b[K");
                }
                out(format!(
                    "健康检查超时（{}s，最后状态 {code}）。",
                    timeout.unwrap_or(0)
                ));
                return Ok(false);
            }

            if tui {
                crate::tui::set_status(&format!("等待服务就绪… 已等待 {elapsed}s（HTTP {code}）"));
            } else if tty {
                fmt_write(&format!("\r\x1b[K等待服务就绪... {elapsed}s ({code})"));
            } else if (elapsed >= warn_after || elapsed - last_log >= 30) && elapsed != last_log {
                out(format!("等待服务就绪... {elapsed}s ({code})"));
                last_log = elapsed;
            }

            thread::sleep(Duration::from_secs(1));
        }
    }
}

fn terminate_child_group(child: &mut std::process::Child) {
    unsafe {
        libc::killpg(child.id() as i32, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(100)),
            _ => break,
        }
    }
    unsafe {
        libc::killpg(child.id() as i32, libc::SIGKILL);
    }
    let _ = child.wait();
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home_dir) = std::env::var("HOME")
    {
        return PathBuf::from(home_dir).join(rest);
    }
    PathBuf::from(raw)
}

// ============================================================================
// ComposeConfig
// ============================================================================
const COMPOSE_TEMPLATE: &str = r#"services:
  postgres:
    image: {postgres_image}
    restart: unless-stopped
    # tini 作为 PID 1 回收 healthcheck 超时遗留的孤儿进程，防僵尸累积
    init: true
    # 内存护栏（可被 docker-compose.override.yml 覆盖）
    mem_limit: {pg_mem}
    mem_reservation: {pg_mem_res}
    shm_size: 64m
    command: >
      postgres
      -c shared_buffers=64MB
      -c max_connections=40
      -c work_mem=1MB
      -c maintenance_work_mem=32MB
      -c temp_buffers=2MB
      -c effective_cache_size=128MB
    volumes:
      - pylai_pgdata:/var/lib/postgresql
    environment:
      POSTGRES_USER: ${PYLAI_DB_USER:?}
      POSTGRES_PASSWORD: ${PYLAI_DB_PASSWORD:?}
      POSTGRES_DB: ${PYLAI_DB_NAME:?}
    logging:
      driver: "json-file"
      options:
        max-size: "10m"
        max-file: "3"
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U ${PYLAI_DB_USER} -d ${PYLAI_DB_NAME}"]
      interval: 5s
      timeout: 3s
      retries: 5

  redis:
    image: {redis_image}
    restart: unless-stopped
    # tini 作为 PID 1 回收 healthcheck 超时遗留的孤儿进程，防僵尸累积
    init: true
    mem_limit: {rd_mem}
    mem_reservation: {rd_mem_res}
    volumes:
      - pylai_redisdata:/data
    command: >
      redis-server
      --requirepass ${PYLAI_REDIS_PASSWORD:?}
      --appendonly yes
      --save ""
      --maxmemory 48mb
      --maxmemory-policy noeviction
      --loglevel warning
    logging:
      driver: "json-file"
      options:
        max-size: "10m"
        max-file: "3"
    healthcheck:
      # ping 不写 keyspace（原 incr ping 会让 ping 键无限增长）；错密码输出 NOAUTH 不会假通过
      test: ["CMD-SHELL", "redis-cli --no-auth-warning -a $$REDIS_PASSWORD ping | grep -q '^PONG$'"]
      interval: 5s
      timeout: 3s
      retries: 5
    environment:
      REDIS_PASSWORD: ${PYLAI_REDIS_PASSWORD}

  backend:
    image: {backend_image}
    restart: unless-stopped
    mem_limit: {be_mem}
    mem_reservation: {be_mem_res}
    depends_on:
      postgres:
        condition: service_healthy
      redis:
        condition: service_healthy
    volumes:
      - {config_dir}:/etc/pylai:ro
      - pylai_data:/var/lib/pylai
      - pylai_www:/var/lib/pylai/www
    ports:
      - "127.0.0.1:${PYLAI_API_PORT:?}:5000"
    environment:
      PYLAI_ROLE: backend
      PYLAI_CONFIG: /etc/pylai/pylai.toml
      PYLAI_DB_USER: ${PYLAI_DB_USER:?}
      PYLAI_DB_PASSWORD: ${PYLAI_DB_PASSWORD:?}
      PYLAI_DB_NAME: ${PYLAI_DB_NAME:?}
      PYLAI_REDIS_PASSWORD: ${PYLAI_REDIS_PASSWORD:?}
      # GC 护栏：低内存主机防 backend 膨胀 OOM（只作用于 backend）
      DOTNET_gcServer: "0"
      DOTNET_GCHeapHardLimit: "0xA000000"
      DOTNET_GCConserveMemory: "3"
    cap_drop: [ALL]
    cap_add: [CHOWN, DAC_OVERRIDE, FOWNER, SETGID, SETUID]
    read_only: true
    tmpfs:
      - /tmp:rw,nosuid,size=64m
    logging:
      driver: "json-file"
      options:
        max-size: "50m"
        max-file: "5"
    # 镜像自带 HEALTHCHECK 探测容器内 nginx(:80)，拆分模式下后端只监听 :5000，需覆盖
    healthcheck:
      test: ["CMD", "python3", "-c", "import urllib.request,sys; sys.exit(0 if urllib.request.urlopen('http://127.0.0.1:5000/health/live', timeout=3).status == 200 else 1)"]
      interval: 15s
      timeout: 5s
      retries: 3
      start_period: 60s

  nginx:
    image: {nginx_image}
    restart: unless-stopped
    mem_limit: {nx_mem}
    mem_reservation: {nx_mem_res}
    depends_on:
      backend:
        condition: service_healthy
    ports:
      - "${PYLAI_PUBLIC_PORT:?}:80"
    volumes:
      - {config_dir}/nginx.d:/etc/nginx/conf.d:ro
      - {config_dir}/nginx.main.conf:/etc/nginx/nginx.conf:ro
      - pylai_www:/var/lib/pylai/www:ro
    logging:
      driver: "json-file"
      options:
        max-size: "10m"
        max-file: "3"

volumes:
  pylai_pgdata:
  pylai_redisdata:
  pylai_data:
  pylai_www:
"#;

const NGINX_MAIN_TEMPLATE: &str = r#"# 由 ManagePylai 生成（compose 挂载为容器 /etc/nginx/nginx.conf，请勿手改；
# 自定义请使用 ~/.pylai/docker-compose.override.yml 或修改 compose 模板）。
user nginx;
worker_processes 1;
pid /run/nginx.pid;
error_log /var/log/nginx/error.log notice;

events {
    worker_connections 1024;
}

http {
    include /etc/nginx/mime.types;
    default_type application/octet-stream;

    log_format main '$remote_addr - $remote_user [$time_local] "$request" '
                    '$status $body_bytes_sent "$http_referer" '
                    '"$http_user_agent" "$http_x_forwarded_for"';
    access_log /var/log/nginx/access.log main;

    sendfile on;
    keepalive_timeout 65;

    include /etc/nginx/conf.d/*.conf;
}
"#;

const NGINX_SITE_TEMPLATE: &str = r#"# 字体 MIME：默认 mime.types 缺少 ttf，浏览器会拒绝加载 @font-face 字体（http 级合并追加）
types {
    font/ttf ttf;
}
server_tokens off;

server {
    listen 80;
    server_name _;

    root /var/lib/pylai/www/ui;
    index index.html;
    client_max_body_size 2m;

    add_header X-Content-Type-Options "nosniff" always;
    add_header X-Frame-Options "DENY" always;
    add_header Referrer-Policy "strict-origin-when-cross-origin" always;
    add_header Content-Security-Policy "default-src 'self'; script-src 'self' blob:; worker-src 'self' blob:; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'; object-src 'none'" always;

@@ADMIN_BLOCK@@
    location /api/ {
        proxy_pass http://backend:5000;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-Host $http_host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $http_x_forwarded_proto;
        proxy_set_header CF-Connecting-IP $http_cf_connecting_ip;
        proxy_set_header X-Real-IP $remote_addr;
    }
    location /connect/ {
        proxy_pass http://backend:5000;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-Host $http_host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $http_x_forwarded_proto;
        proxy_set_header CF-Connecting-IP $http_cf_connecting_ip;
        proxy_set_header X-Real-IP $remote_addr;
    }
    location /health {
        proxy_pass http://backend:5000;
        proxy_set_header Host $http_host;
    }
    location /.well-known/ {
        proxy_pass http://backend:5000;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $http_x_forwarded_proto;
        proxy_set_header CF-Connecting-IP $http_cf_connecting_ip;
        proxy_set_header X-Real-IP $remote_addr;
    }
@@ROOT_BLOCK@@
}
"#;

pub struct ComposeConfig;

impl ComposeConfig {
    pub fn compose_file() -> PathBuf {
        home().join("docker-compose.yml")
    }

    pub fn env_file() -> PathBuf {
        home().join(".env")
    }

    pub fn render(image: &str, manager: Option<&ManagerConfig>) -> MResult<String> {
        let empty = ManagerConfig::new(Some(home().join(".nonexistent-manager-config")));
        let mgr = manager.unwrap_or(&empty);
        let tier_name = mgr.memory_tier();
        let tier =
            memory_tier_limits(&tier_name).unwrap_or_else(|| memory_tier_limits("safe").unwrap());
        let services = mgr.get(&["Compose", "Services"]);
        let pick = |key: &str, default: &str| -> String {
            services
                .and_then(|s| s.get(key))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(default)
                .to_string()
        };

        let mut text = COMPOSE_TEMPLATE.to_string();
        let replacements: Vec<(&str, String)> = vec![
            (
                "{postgres_image}",
                pick("PostgresImage", "postgres:18-alpine"),
            ),
            ("{redis_image}", pick("RedisImage", "redis:8-alpine")),
            ("{backend_image}", pick("BackendImage", image)),
            ("{nginx_image}", pick("NginxImage", "nginx:alpine")),
            ("{config_dir}", config_dir().to_string_lossy().into_owned()),
            ("{pg_mem}", tier["postgres"].0.to_string()),
            ("{pg_mem_res}", tier["postgres"].1.to_string()),
            ("{rd_mem}", tier["redis"].0.to_string()),
            ("{rd_mem_res}", tier["redis"].1.to_string()),
            ("{be_mem}", tier["backend"].0.to_string()),
            ("{be_mem_res}", tier["backend"].1.to_string()),
            ("{nx_mem}", tier["nginx"].0.to_string()),
            ("{nx_mem_res}", tier["nginx"].1.to_string()),
        ];
        // 注意 compose 模板内字面 ${VAR} 不能被替换逻辑碰到：只替换上面精确的占位符
        for (k, v) in replacements {
            text = text.replace(k, &v);
        }
        Ok(text)
    }

    pub fn generate(
        answers: &InstallAnswers,
        manager: Option<&ManagerConfig>,
        image: &str,
    ) -> MResult<()> {
        ensure_home();
        let compose_text = Self::render(image, manager)?;
        atomic_write(
            &Self::env_file(),
            &(answers.env_lines().join("\n") + "\n"),
            0o600,
        )?;
        atomic_write(&Self::compose_file(), &compose_text, 0o600)?;
        Self::write_nginx_conf(manager)
    }

    pub fn regenerate(image: &str, manager: Option<&ManagerConfig>) -> MResult<()> {
        ensure_home();
        let compose_text = Self::render(image, manager)?;
        atomic_write(&Self::compose_file(), &compose_text, 0o600)?;
        Self::write_nginx_conf(manager)
    }

    pub fn write_nginx_conf(manager: Option<&ManagerConfig>) -> MResult<()> {
        let local_mgr;
        let mgr = match manager {
            Some(m) => m,
            None => {
                local_mgr = ManagerConfig::new(None);
                &local_mgr
            }
        };
        let components = mgr.components();
        let admin_block = if *components.get("adminui").unwrap_or(&true) {
            "    location = /admin { return 301 /admin/; }\n    location /admin/ {\n        alias /var/lib/pylai/www/adminui/;\n        index index.html;\n        try_files $uri $uri/ /admin/index.html;\n    }"
        } else {
            "    # Admin UI 已关闭（ManagePylai 组件管理）\n    location /admin { return 404; }\n    location /admin/ { return 404; }"
        };
        let root_block = if *components.get("ui").unwrap_or(&true) {
            "    location / { try_files $uri $uri/ /index.html; }"
        } else {
            "    # Pylai UI 已关闭（ManagePylai 组件管理）\n    location / { return 404; }"
        };
        let template = NGINX_SITE_TEMPLATE
            .replace("@@ADMIN_BLOCK@@", admin_block)
            .replace("@@ROOT_BLOCK@@", root_block);
        fs::create_dir_all(nginx_conf_dir())?;
        atomic_write(&nginx_conf_file(), &template, 0o644)?;
        atomic_write(&nginx_main_file(), NGINX_MAIN_TEMPLATE, 0o644)?;
        Self::migrate_nginx_conf()
    }

    pub fn migrate_nginx_conf() -> MResult<()> {
        let legacy = legacy_nginx_conf_file();
        if !legacy.exists() {
            return Ok(());
        }
        let target = legacy.canonicalize()?;
        let expected_dir = config_dir().canonicalize()?;
        if target.parent() != Some(expected_dir.as_path())
            || target.file_name() != legacy.file_name()
        {
            return Err(ManageError(format!(
                "拒绝删除非预期路径: {}",
                target.display()
            )));
        }
        fs::remove_file(&target)?;
        out(format!(
            "已迁移旧版 Nginx 配置：{} → {}",
            legacy.display(),
            nginx_conf_file().display()
        ));
        Ok(())
    }

    pub fn ensure_volumes() -> MResult<()> {
        for vol in ["pylai_pgdata", "pylai_redisdata", "pylai_data", "pylai_www"] {
            run(
                &cmd(&["docker", "volume", "create", vol]),
                false,
                None,
                None,
            )?;
        }
        Ok(())
    }

    pub fn validate_compose(compose_file: Option<&Path>) -> MResult<()> {
        let target = compose_file
            .map(Path::to_path_buf)
            .unwrap_or_else(Self::compose_file);
        let mut args = vec![
            "compose".to_string(),
            "-f".to_string(),
            target.to_string_lossy().into_owned(),
        ];
        if override_file().is_file() {
            args.push("-f".to_string());
            args.push(override_file().to_string_lossy().into_owned());
        }
        args.push("config".to_string());
        args.push("--quiet".to_string());
        let result = run(&args, false, None, None)?;
        if result.code != 0 {
            let detail = if !result.stderr.trim().is_empty() {
                result.stderr.trim()
            } else {
                result.stdout.trim()
            };
            return Err(ManageError(format!(
                "docker-compose.yml 校验失败:\n{detail}"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_template_placeholders() {
        let text = ComposeConfig::render("pylaios:0.1.54-AMD64", None).unwrap();
        assert!(text.contains("image: pylaios:0.1.54-AMD64"));
        assert!(text.contains("POSTGRES_USER: ${PYLAI_DB_USER:?}"));
        assert!(text.contains("pg_isready -U ${PYLAI_DB_USER} -d ${PYLAI_DB_NAME}"));
        assert!(text.contains("\"127.0.0.1:${PYLAI_API_PORT:?}:5000\""));
        assert!(text.contains("${PYLAI_PUBLIC_PORT:?}:80"));
        assert!(!text.contains("${{"));
        assert!(!text.contains("}}"));
        assert!(!text.contains("{pg_mem}"));
    }
}
