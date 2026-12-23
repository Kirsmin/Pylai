// 迁移包（*.mpi.zip）：整机迁出与迁入（FormatVersion=2，纯 Rust AES-256-GCM + PBKDF2-SHA256）。
// 对应 Python mpi.py。v1（openssl AES-256-CBC）包不再支持。
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use pbkdf2::pbkdf2_hmac;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::compose::{ComposeConfig, DockerCompose};
use crate::core::*;
use crate::release::sha256_file_of;

const MPI_SUFFIX: &str = ".mpi.zip";
const MPI_FORMAT: &str = "mpi";
const MPI_FORMAT_VERSION: i64 = 2;
const MPI_KDF_ITERATIONS: u32 = 310_000;
const MPI_CIPHER_LABEL: &str = "AES-256-GCM";
const MPI_CHECK_PLAINTEXT: &[u8] = b"PYLAI-MPI-CHECK-V2";

const MPI_MAX_FAILURES: i64 = 5;
const MPI_COOLDOWN_SECONDS: i64 = 300;
const MPI_LOG_TAIL: i64 = 5000;
const MPI_SERVE_RATE_LIMIT: usize = 30;

fn mpi_dir() -> PathBuf {
    home().join("mpi")
}
fn mpi_serve_state() -> PathBuf {
    mpi_dir().join("serve.json")
}
fn mpi_attempts_file() -> PathBuf {
    mpi_dir().join("attempts.json")
}

fn local_now_components() -> (i32, u32, u32, u32, u32, u32, i32) {
    unsafe {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        let offset = tm.tm_gmtoff as i32;
        (
            tm.tm_year + 1900,
            (tm.tm_mon + 1) as u32,
            tm.tm_mday as u32,
            tm.tm_hour as u32,
            tm.tm_min as u32,
            tm.tm_sec as u32,
            offset,
        )
    }
}

fn iso_now_local() -> String {
    let (y, m, d, hh, mm, ss, off) = local_now_components();
    let sign = if off < 0 { '-' } else { '+' };
    let abs_off = off.abs();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
        y,
        m,
        d,
        hh,
        mm,
        ss,
        sign,
        abs_off / 3600,
        (abs_off % 3600) / 60
    )
}

fn local_hms(epoch: i64) -> String {
    unsafe {
        let t = epoch as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

fn stamp() -> String {
    let (y, m, d, hh, mm, ss, _) = local_now_components();
    format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn human_size(size: u64) -> String {
    let mut value = size as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1024.0 || unit == "GB" {
            return if unit == "B" {
                format!("{value:.0} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} GB")
}

fn last_json(text: &str) -> Value {
    for line in text.trim().lines().rev() {
        let item = line.trim();
        if item.starts_with('{')
            && let Ok(v) = serde_json::from_str::<Value>(item)
            && v.is_object()
        {
            return v;
        }
    }
    json!({})
}

fn safe_relpath(name: &str) -> MResult<PathBuf> {
    let p = Path::new(name);
    if name.is_empty() || p.is_absolute() {
        return Err(ManageError(format!("迁移包条目路径非法: {name}")));
    }
    for comp in p.components() {
        if !matches!(comp, Component::Normal(_) | Component::CurDir) {
            return Err(ManageError(format!("迁移包条目路径非法: {name}")));
        }
    }
    Ok(p.to_path_buf())
}

fn project_volume(docker: &DockerCompose, logical: &str) -> String {
    if let Ok(result) = docker.compose(
        &cmd(&["config", "--format", "json"]),
        false,
        Some(120),
        None,
    ) && result.code == 0
        && !result.stdout.trim().is_empty()
        && let Ok(data) = serde_json::from_str::<Value>(&result.stdout)
        && let Some(name) =
            nested_get(&data, &format!("volumes.{logical}.name")).and_then(|v| v.as_str())
        && !name.trim().is_empty()
    {
        return name.to_string();
    }
    format!("{}_{}", docker.project, logical)
}

fn version_key(version: &str) -> Vec<i64> {
    version
        .split('.')
        .map(|piece| {
            let digits: String = piece.chars().filter(|c| c.is_ascii_digit()).collect();
            digits.parse().unwrap_or(0)
        })
        .collect()
}

fn postgres_major() -> i64 {
    let path = ComposeConfig::compose_file();
    let Ok(text) = fs::read_to_string(&path) else {
        return 0;
    };
    for line in text.lines() {
        let stripped = line.trim();
        if !stripped.starts_with("image:") {
            continue;
        }
        let tag = stripped
            .split_once(':')
            .map(|(_, r)| r)
            .unwrap_or("")
            .trim()
            .trim_matches('"');
        if let Some(rest) = tag.strip_prefix("postgres:") {
            let major = rest
                .split('.')
                .next()
                .unwrap_or("")
                .split('-')
                .next()
                .unwrap_or("");
            if let Ok(v) = major.parse() {
                return v;
            }
        }
    }
    0
}

fn load_optional_json(path: &Path) -> Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}))
}

fn is_secret_rel(rel: &Path) -> bool {
    let name = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let parts_certs = rel
        .components()
        .any(|c| c.as_os_str().to_string_lossy().to_lowercase() == "certs");
    parts_certs
        || name == "pylai.toml"
        || name == "signing-kek"
        || name.ends_with(".pfx")
        || name.ends_with(".pem")
        || name.ends_with(".key")
}

fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_symlink() {
                    continue;
                }
                if p.is_dir() {
                    walk(&p, out);
                } else if p.is_file() {
                    out.push(p);
                }
            }
        }
    }
    walk(root, &mut out);
    out.sort();
    out
}

fn url_host(url: &str) -> String {
    parse_url(url)
        .map(|u| u.host)
        .unwrap_or_else(|| "localhost".to_string())
}

// ============================================================================
// 密码策略与失败冷却
// ============================================================================
pub fn validate_mpi_password(password: &str, origin: &str) -> Vec<String> {
    let mut errors = Vec::new();
    if password.chars().count() < 12 {
        errors.push("长度至少 12 位".to_string());
    }
    let classes = [
        password.chars().any(|c| c.is_lowercase()),
        password.chars().any(|c| c.is_uppercase()),
        password.chars().any(|c| c.is_numeric()),
        password.chars().any(|c| !c.is_alphanumeric()),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    if classes < 3 {
        errors.push("至少覆盖小写字母、大写字母、数字、符号中的 3 类".to_string());
    }
    if is_weak_secret(password) {
        errors.push("不能包含常见弱口令片段".to_string());
    }
    if !origin.is_empty() && origin.to_lowercase().contains(&password.to_lowercase()) {
        errors.push("不能与站点地址相同".to_string());
    }
    errors
}

pub fn is_weak_secret(password: &str) -> bool {
    let lowered = password.trim().to_lowercase();
    if WEAK_SECRETS.contains(&lowered.as_str()) {
        return true;
    }
    let compact: String = lowered.chars().filter(|c| c.is_alphanumeric()).collect();
    WEAK_SECRETS
        .iter()
        .any(|w| w.len() >= 6 && compact.contains(w))
}

pub fn ask_mpi_password(confirm: bool, origin: &str) -> String {
    loop {
        let password = ask("迁移包密码（≥12 位，至少 3 类字符）", Some(""), true, false);
        let errors = validate_mpi_password(&password, origin);
        if !errors.is_empty() {
            out(format!("! 密码不符合要求：{}。", errors.join("；")));
            continue;
        }
        if !confirm {
            return password;
        }
        if ask("再次输入确认", Some(""), true, false) != password {
            out("! 两次输入不一致，请重新设置。");
            continue;
        }
        return password;
    }
}

fn attempts_data() -> Value {
    load_optional_json(&mpi_attempts_file())
}

pub fn cooldown_remaining() -> i64 {
    let until = attempts_data()
        .get("until")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as i64;
    (until - unix_now() as i64).max(0)
}

fn failure_count() -> i64 {
    attempts_data()
        .get("count")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
}

fn note_failure() {
    let count = failure_count() + 1;
    let payload = if count >= MPI_MAX_FAILURES {
        json!({"count": 0, "until": unix_now() + MPI_COOLDOWN_SECONDS as f64})
    } else {
        json!({"count": count})
    };
    ensure_home();
    let _ = fs::create_dir_all(mpi_dir());
    let path = mpi_attempts_file();
    if fs::write(&path, format!("{payload}\n")).is_ok() {
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
}

fn reset_failures() {
    let _ = fs::remove_file(mpi_attempts_file());
}

// ============================================================================
// 加解密（AES-256-GCM + PBKDF2-SHA256/310000）
// 二进制布局: salt(16B) || nonce(12B) || ciphertext+tag(16B)
// ============================================================================
fn derive_key(password: &str, salt: &[u8]) -> [u8; 32] {
    let mut key = [0u8; 32];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, MPI_KDF_ITERATIONS, &mut key);
    key
}

pub fn encrypt_bytes(data: &[u8], password: &str) -> MResult<Vec<u8>> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut salt);
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
    let key = derive_key(password, &salt);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| ManageError(e.to_string()))?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), data)
        .map_err(|_| ManageError("加密失败".to_string()))?;
    let mut out = Vec::with_capacity(28 + ciphertext.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

pub fn decrypt_bytes(blob: &[u8], password: &str) -> MResult<Vec<u8>> {
    if blob.len() < 28 + 16 {
        return Err(ManageError("密文长度不足".to_string()));
    }
    let salt = &blob[..16];
    let nonce = &blob[16..28];
    let ciphertext = &blob[28..];
    let key = derive_key(password, salt);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| ManageError(e.to_string()))?;
    cipher
        .decrypt(Nonce::from_slice(nonce), ciphertext)
        .map_err(|_| ManageError("解密失败（密码错误或数据损坏）".to_string()))
}

struct PackageWriter {
    root: PathBuf,
    password: String,
    hashes: BTreeMap<String, String>,
}

impl PackageWriter {
    fn add(&mut self, name: &str, data: &[u8], record: bool) -> MResult<()> {
        let rel = safe_relpath(name)?;
        let target = self.root.join(rel.to_string_lossy().to_string() + ".enc");
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let encrypted = encrypt_bytes(data, &self.password)?;
        fs::write(&target, encrypted)?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        if record {
            let mut h = Sha256::new();
            h.update(data);
            self.hashes
                .insert(name.to_string(), hex::encode(h.finalize()));
        }
        Ok(())
    }

    fn add_path(&mut self, name: &str, src: &Path, record: bool) -> MResult<()> {
        let data = fs::read(src)?;
        self.add(name, &data, record)
    }
}

fn base64_decode(input: &str) -> Result<Vec<u8>, ()> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b" \t\r\n".contains(b)).collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for b in clean {
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err(()),
        };
        acc = (acc << 6) | val as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

// ============================================================================
// 迁出
// ============================================================================
pub struct MpiExporter<'a> {
    pub ctx: &'a AppContext,
}

impl<'a> MpiExporter<'a> {
    pub fn new(ctx: &'a AppContext) -> Self {
        MpiExporter { ctx }
    }

    pub fn export(
        &self,
        output: Option<&Path>,
        include_logs: bool,
        full_logs: bool,
        password: Option<String>,
    ) -> MResult<PathBuf> {
        self.ctx.require_installed()?;
        if !self.ctx.docker.service_running("backend") {
            return Err(ManageError(
                "后端未运行：停机导出会得到不一致的数据库快照。请先执行 start 再迁出。".to_string(),
            ));
        }
        let password =
            password.unwrap_or_else(|| ask_mpi_password(true, &self.ctx.state.public_url()));

        let work = std::env::temp_dir().join(format!("pylai-mpi-{}", token_hex(6)));
        fs::create_dir_all(&work)?;
        let mut scope = crate::tui::start_task_scope("导出迁移包");
        let result = self.export_inner(&work, output, include_logs, full_logs, &password);
        if let Some(s) = &mut scope {
            s.close(result.is_ok());
        }
        let _ = fs::remove_dir_all(&work);
        result
    }

    fn step_prefix(index: usize, total: usize, label: &str) {
        step_line(index, total, label);
    }

    fn export_inner(
        &self,
        work: &Path,
        output: Option<&Path>,
        include_logs: bool,
        full_logs: bool,
        password: &str,
    ) -> MResult<PathBuf> {
        let plain = work.join("plain");
        fs::create_dir_all(&plain)?;
        let mut writer = PackageWriter {
            root: work.join("pkg"),
            password: password.to_string(),
            hashes: BTreeMap::new(),
        };

        out("\n迁出 Pylai");
        Self::step_prefix(1, 6, "创建数据库快照");
        self.dump_database(&plain)?;

        Self::step_prefix(2, 6, "收集配置与证书");
        let config_files = self.collect_config(&plain)?;

        Self::step_prefix(3, 6, "收集数据卷密钥");
        let data_keys = self.collect_data_keys(&plain)?;

        Self::step_prefix(4, 6, "收集运维状态");
        let state_files = self.collect_state(&plain)?;

        let logs = if include_logs {
            Self::step_prefix(5, 6, "收集日志");
            self.collect_logs(&plain, full_logs)?
        } else {
            step_line(5, 6, "跳过日志");
            Vec::new()
        };

        Self::step_prefix(6, 6, "计算校验并加密打包");
        let sealed = self.seal(
            &mut writer,
            &plain,
            &config_files,
            &data_keys,
            &state_files,
            &logs,
            full_logs,
        )?;
        self.place(&sealed, output)
    }

    fn dump_database(&self, plain: &Path) -> MResult<PathBuf> {
        let docker = &self.ctx.docker;
        let name = format!("mpi-{}", stamp());
        let result = docker.exec_pylaios(
            &cmd(&["backup", "create", &name, "--config", PYLAI_CONFIG_ARG]),
            true,
            Some(1800),
            None,
            "backend",
        )?;
        let payload = last_json(&result.stdout);
        let dump_name = payload
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(&format!("{name}.dump"))
            .to_string();

        let target = plain.join("Db/pylai.dump");
        fs::create_dir_all(target.parent().unwrap())?;
        docker.compose(
            &cmd(&[
                "cp",
                &format!("backend:/var/lib/pylai/backups/{dump_name}"),
                &target.to_string_lossy(),
            ]),
            true,
            Some(1800),
            None,
        )?;

        if !target.is_file() || target.metadata().map(|m| m.len()).unwrap_or(0) == 0 {
            return Err(ManageError(
                "数据库快照导出失败：容器内未生成 dump 文件。".to_string(),
            ));
        }
        let _ = docker.exec_pylaios(
            &cmd(&["backup", "delete", &dump_name, "--config", PYLAI_CONFIG_ARG]),
            false,
            Some(120),
            None,
            "backend",
        );
        out("完成");
        Ok(target)
    }

    fn collect_config(&self, plain: &Path) -> MResult<Vec<String>> {
        if !config_file().is_file() {
            return Err(ManageError(format!(
                "配置文件不存在: {}",
                config_file().display()
            )));
        }
        let root_cfg = config_dir();
        let dst_root = plain.join("Config");
        let mut names = Vec::new();
        for path in walk_files(&root_cfg) {
            let rel = path.strip_prefix(&root_cfg).unwrap().to_path_buf();
            let target = dst_root.join(&rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&path, &target)?;
            names.push(format!("Config/{}", rel.to_string_lossy()));
        }
        if names.is_empty() {
            return Err(ManageError("配置目录为空，无法迁出。".to_string()));
        }
        out(format!("完成（{} 个文件）", names.len()));
        Ok(names)
    }

    fn collect_data_keys(&self, plain: &Path) -> MResult<Vec<String>> {
        let docker = &self.ctx.docker;
        let volume = project_volume(docker, "pylai_data");
        let target = plain.join("DataKeys.tar.gz");
        let script =
            "cd /src && tar -czf /out/DataKeys.tar.gz --ignore-failed-read dataprotection secrets";
        let result = docker.docker(
            &cmd(&[
                "run",
                "--rm",
                "--network",
                "none",
                "-v",
                &format!("{volume}:/src:ro"),
                "-v",
                &format!("{}:/out", plain.display()),
                "--entrypoint",
                "sh",
                &self.ctx.state.image(),
                "-c",
                script,
            ]),
            false,
            Some(1800),
            None,
        )?;
        if result.code != 0 || !target.is_file() {
            let detail: String = format!("{}{}", result.stderr, result.stdout)
                .trim()
                .chars()
                .take(300)
                .collect();
            return Err(ManageError(format!(
                "收集数据卷密钥失败：{}",
                if detail.is_empty() {
                    "容器执行失败".into()
                } else {
                    detail
                }
            )));
        }
        if target.metadata().map(|m| m.len()).unwrap_or(0) < 1024 {
            out("完成（警告：数据卷内未发现 dataprotection/secrets，迁入后需重新登录）");
        } else {
            out("完成");
        }
        Ok(vec!["DataKeys.tar.gz".to_string()])
    }

    fn collect_state(&self, plain: &Path) -> MResult<Vec<String>> {
        let root = plain.join("State");
        fs::create_dir_all(&root)?;
        let mut names = Vec::new();
        let candidates = [
            (state_file(), "state.json"),
            (ComposeConfig::compose_file(), "docker-compose.yml"),
            (override_file(), "docker-compose.override.yml"),
            (self.ctx.manager.path.clone(), "ManagerConfig.toml"),
        ];
        for (src, fname) in candidates {
            if src.is_file() {
                fs::copy(&src, root.join(fname))?;
                names.push(format!("State/{fname}"));
            }
        }
        out("完成");
        Ok(names)
    }

    fn collect_logs(&self, plain: &Path, full: bool) -> MResult<Vec<String>> {
        let root = plain.join("Logs");
        fs::create_dir_all(&root)?;
        if full {
            out("[警告] 打包全部历史日志，体积可能显著增大。");
        }
        let mut names = Vec::new();
        for (service, filename) in [
            ("backend", "backend.log"),
            ("nginx", "nginx.log"),
            ("postgres", "postgres.log"),
            ("redis", "redis.log"),
        ] {
            let tail = if full {
                "all".to_string()
            } else {
                MPI_LOG_TAIL.to_string()
            };
            let result = self.ctx.docker.compose(
                &cmd(&["logs", "--timestamps", "--tail", &tail, service]),
                false,
                Some(600),
                None,
            )?;
            let text = format!("{}{}", result.stdout, result.stderr);
            fs::write(root.join(filename), text)?;
            names.push(format!("Logs/{filename}"));
        }
        out(format!(
            "完成（{}）",
            if full {
                "全部历史".to_string()
            } else {
                format!("各服务最近 {MPI_LOG_TAIL} 行")
            }
        ));
        Ok(names)
    }

    fn source_info(&self, full_logs: bool) -> Value {
        let mut schema = String::new();
        if let Ok(result) = self.ctx.docker.exec_pylaios(
            &cmd(&["db", "status", "--config", PYLAI_CONFIG_ARG]),
            false,
            Some(120),
            None,
            "backend",
        ) && let Some(arr) = last_json(&result.stdout)
            .get("applied")
            .and_then(|v| v.as_array())
            && let Some(last) = arr.last().and_then(|v| v.as_str())
        {
            schema = last.to_string();
        }
        json!({
            "Hostname": hostname_str(),
            "Mode": self.ctx.state.mode(),
            "PylaiVersion": self.ctx.state.version(),
            "ManagerVersion": VERSION,
            "DbSchema": schema,
            "PostgresMajor": postgres_major(),
            "Arch": host_arch().unwrap_or("AMD64"),
            "PublicUrl": self.ctx.state.public_url(),
            "FullLogs": full_logs,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn seal(
        &self,
        writer: &mut PackageWriter,
        plain: &Path,
        config: &[String],
        data_keys: &[String],
        state: &[String],
        logs: &[String],
        full_logs: bool,
    ) -> MResult<PathBuf> {
        let mut entries: Vec<String> = vec!["Db/pylai.dump".to_string()];
        entries.extend(config.iter().cloned());
        entries.extend(data_keys.iter().cloned());
        entries.extend(state.iter().cloned());
        entries.extend(logs.iter().cloned());

        for name in &entries {
            writer.add_path(name, &plain.join(name), true)?;
        }

        let created_at = iso_now_local();
        let info = json!({
            "FormatVersion": MPI_FORMAT_VERSION,
            "CreatedAt": created_at,
            "Source": self.source_info(full_logs),
            "Crypto": {
                "Cipher": MPI_CIPHER_LABEL,
                "Kdf": "PBKDF2-SHA256",
                "Iterations": MPI_KDF_ITERATIONS,
            },
            "Contents": {
                "Database": "Db/pylai.dump",
                "Config": "Config/",
                "DataKeys": "DataKeys.tar.gz",
                "State": "State/",
                "Logs": if logs.is_empty() { "" } else { "Logs/" },
            },
        });

        writer.add(
            "Info.json",
            format!("{}\n", serde_json::to_string_pretty(&info)?).as_bytes(),
            false,
        )?;
        let files_snapshot = serde_json::to_value(&writer.hashes)?;
        writer.add(
            "Hashes.json",
            format!(
                "{}\n",
                serde_json::to_string_pretty(
                    &json!({"Algorithm": "sha256", "Files": files_snapshot})
                )?
            )
            .as_bytes(),
            false,
        )?;
        writer.add("Verify.bin", MPI_CHECK_PLAINTEXT, false)?;

        let mut includes: Vec<&str> = vec!["Database", "Config", "DataKeys", "State"];
        if !logs.is_empty() {
            includes.push("Logs");
        }
        let manifest = json!({
            "Format": MPI_FORMAT,
            "FormatVersion": MPI_FORMAT_VERSION,
            "App": "Pylai",
            "Version": self.ctx.state.version(),
            "CreatedAt": created_at,
            "Arch": info["Source"]["Arch"],
            "Encrypted": true,
            "Includes": includes,
            "Entries": writer.hashes.len(),
        });
        fs::write(
            writer.root.join("Manifest.json"),
            format!("{}\n", serde_json::to_string_pretty(&manifest)?),
        )?;

        let package = writer
            .root
            .parent()
            .unwrap()
            .join(format!("{}{MPI_SUFFIX}", stamp()));
        let file = fs::File::create(&package)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .unix_permissions(0o600);
        zip.start_file("Manifest.json", options)
            .map_err(|e| ManageError(e.to_string()))?;
        zip.write_all(&fs::read(writer.root.join("Manifest.json"))?)?;

        let mut enc_files = walk_files(&writer.root);
        enc_files.retain(|p| p.extension().map(|e| e == "enc").unwrap_or(false));
        enc_files.sort();
        for path in enc_files {
            let rel = path
                .strip_prefix(&writer.root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            zip.start_file(&rel, options)
                .map_err(|e| ManageError(e.to_string()))?;
            zip.write_all(&fs::read(&path)?)?;
        }
        zip.finish().map_err(|e| ManageError(e.to_string()))?;
        fs::set_permissions(&package, fs::Permissions::from_mode(0o600))?;
        out("完成");
        Ok(package)
    }

    fn place(&self, package: &Path, output: Option<&Path>) -> MResult<PathBuf> {
        let target = match output {
            None => {
                let folder = mpi_dir().join(token_hex(4));
                fs::create_dir_all(&folder)?;
                let fname = package.file_name().unwrap().to_string_lossy().into_owned();
                let target = unique_path(&folder, &fname)?;
                fs::copy(package, &target)?;
                target
            }
            Some(out) => {
                let target = if out.starts_with("~") {
                    PathBuf::from(out.to_string_lossy().replacen(
                        "~/",
                        &format!("{}/", std::env::var("HOME").unwrap_or_default()),
                        1,
                    ))
                } else {
                    out.to_path_buf()
                };
                if target.exists() {
                    return Err(ManageError(format!("目标文件已存在: {}", target.display())));
                }
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(package, &target)?;
                target
            }
        };
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        let digest = sha256_file_of(&target)?;
        out("");
        out(format!(
            "已导出: {}（{}）",
            target.display(),
            human_size(target.metadata()?.len())
        ));
        out(format!("SHA-256: {digest}"));
        out("  请记录该指纹，迁入时可二次核对；包内含全部密钥与数据库，请妥善保管。");
        Ok(target)
    }
}

fn unique_path(folder: &Path, name: &str) -> MResult<PathBuf> {
    let target = folder.join(name);
    if !target.exists() {
        return Ok(target);
    }
    let stem = name.strip_suffix(MPI_SUFFIX).unwrap_or(name);
    for index in 2..100 {
        let candidate = folder.join(format!("{stem}-{index}{MPI_SUFFIX}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(ManageError(format!(
        "{} 内同名迁移包过多，请先执行 migrate clean。",
        folder.display()
    )))
}

fn hostname_str() -> String {
    unsafe {
        let mut buf = [0u8; 256];
        if libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) == 0 {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
    }
    "unknown".to_string()
}

// ============================================================================
// 下载迁移包
// ============================================================================
pub fn download_package(url: &str, dest: &Path, sha256_expected: Option<&str>) -> MResult<String> {
    out(format!("==> 下载迁移包 {url}"));
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let pull_result = (|| -> MResult<()> {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(300))
            .user_agent(&format!("ManagePylai/{VERSION}"))
            .build();
        let resp = agent
            .get(url)
            .call()
            .map_err(|e| ManageError(e.to_string()))?;
        let total = resp
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let mut bar = if total > 0 {
            Progress::new("下载迁移包", total)
        } else {
            Progress::new_indeterminate("下载迁移包")
        };
        let mut downloaded = 0u64;
        let mut file = fs::File::create(dest)?;
        let mut reader = resp.into_reader();
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            if SIGINT_FLAG.load(Ordering::SeqCst) {
                return Err(ManageError("下载已被 Ctrl+C 中断。".to_string()));
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            downloaded += n as u64;
            bar.set(downloaded);
        }
        bar.finish(&format!("迁移包下载完成（{}）。", human_bytes(downloaded)));
        Ok(())
    })();

    if let Err(first_err) = pull_result {
        if SIGINT_FLAG.swap(false, Ordering::SeqCst) {
            let _ = fs::remove_file(dest);
            return Err(ManageError("下载迁移包已被 Ctrl+C 中断。".to_string()));
        }
        // 自签 https 证书降级：尝试 curl -k
        if which("curl").is_some() && url.starts_with("https://") {
            out("[警告] 直连失败（自签证书或网络异常？），尝试 curl -k 不校验证书下载。");
            let status = run(
                &cmd(&[
                    "curl",
                    "-k",
                    "-fL",
                    "--max-time",
                    "300",
                    "-o",
                    &dest.to_string_lossy(),
                    url,
                ]),
                false,
                Some(320),
                None,
            )?;
            if status.code != 0 {
                let _ = fs::remove_file(dest);
                return Err(ManageError(format!("下载迁移包失败: {first_err}")));
            }
        } else {
            let _ = fs::remove_file(dest);
            return Err(ManageError(format!("下载迁移包失败: {first_err}")));
        }
    }

    fs::set_permissions(dest, fs::Permissions::from_mode(0o600))?;
    let digest = sha256_file_of(dest)?;
    if let Some(expected) = sha256_expected
        && !expected.trim().is_empty()
        && digest.to_lowercase() != expected.trim().to_lowercase()
    {
        let _ = fs::remove_file(dest);
        return Err(ManageError(format!(
            "迁移包 SHA-256 不匹配：期望 {expected}，实际 {digest}。"
        )));
    }
    out(format!(
        "  已下载 {}（SHA-256 {}…）",
        human_size(dest.metadata()?.len()),
        &digest[..16]
    ));
    Ok(digest)
}

// ============================================================================
// 迁入
// ============================================================================
pub struct SealedPackage {
    pub manifest: Value,
    pub info: Value,
    pub plain: PathBuf,
}

impl SealedPackage {
    pub fn file(&self, name: &str) -> PathBuf {
        self.plain.join(safe_relpath(name).unwrap())
    }

    pub fn source(&self) -> Value {
        self.info
            .get("Source")
            .cloned()
            .unwrap_or_else(|| json!({}))
    }
}

pub struct MpiImporter<'a> {
    pub ctx: &'a mut AppContext,
}

impl<'a> MpiImporter<'a> {
    pub fn new(ctx: &'a mut AppContext) -> Self {
        MpiImporter { ctx }
    }

    pub fn read_manifest(package: &Path) -> MResult<Value> {
        if !package.is_file() {
            return Err(ManageError(format!("迁移包不存在: {}", package.display())));
        }
        let file =
            fs::File::open(package).map_err(|e| ManageError(format!("无法打开迁移包: {e}")))?;
        let mut archive = zip::ZipArchive::new(file).map_err(|_| {
            ManageError(format!(
                "不是有效的迁移包（zip 结构损坏）: {}",
                package.display()
            ))
        })?;
        let mut entry = archive
            .by_name("Manifest.json")
            .map_err(|_| ManageError("迁移包缺少可识别的 Manifest.json，拒绝导入。".to_string()))?;
        let mut text = String::new();
        entry
            .read_to_string(&mut text)
            .map_err(|_| ManageError("迁移包缺少可识别的 Manifest.json，拒绝导入。".to_string()))?;
        let manifest: Value = serde_json::from_str(&text)
            .map_err(|_| ManageError("迁移包缺少可识别的 Manifest.json，拒绝导入。".to_string()))?;

        if manifest.get("Format").and_then(|v| v.as_str()) != Some(MPI_FORMAT) {
            return Err(ManageError(format!(
                "不是 Pylai 迁移包（Format={}）。",
                manifest.get("Format").unwrap_or(&Value::Null)
            )));
        }
        let fv = manifest
            .get("FormatVersion")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if fv != MPI_FORMAT_VERSION {
            if fv == 1 {
                return Err(ManageError(
                    "迁移包为旧版 Python 格式（FormatVersion=1），Rust 版不再支持：请先用旧版 ManagePylai.pyz 迁入后再迁出（生成 v2 包）。".to_string(),
                ));
            }
            return Err(ManageError(format!(
                "迁移包格式版本 {fv} 不受支持，请升级 ManagePylai。"
            )));
        }
        Ok(manifest)
    }

    fn open(&self, package: &Path, password: &str, workdir: &Path) -> MResult<SealedPackage> {
        if cooldown_remaining() > 0 {
            return Err(ManageError(format!(
                "迁移包密码错误次数过多，请 {} 秒后再试。",
                cooldown_remaining()
            )));
        }
        let manifest = Self::read_manifest(package)?;
        if !manifest
            .get("Encrypted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return Err(ManageError(
                "迁移包未加密（Encrypted=false），拒绝导入。".to_string(),
            ));
        }

        let enc_dir = workdir.join("enc");
        let plain = workdir.join("plain");
        fs::create_dir_all(&enc_dir)?;
        fs::create_dir_all(&plain)?;

        let file = fs::File::open(package)?;
        let mut archive =
            zip::ZipArchive::new(file).map_err(|e| ManageError(format!("zip 损坏: {e}")))?;
        let names: HashSet<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
            .collect();

        let verify = read_member_decrypt(&mut archive, "Verify.bin.enc", password).ok();
        match verify {
            Some(bytes) if bytes == MPI_CHECK_PLAINTEXT => {}
            _ => {
                note_failure();
                let left = (MPI_MAX_FAILURES - failure_count()).max(0);
                return Err(ManageError(format!(
                    "迁移包密码错误（还可尝试 {left} 次，超过将冷却 5 分钟）。"
                )));
            }
        }
        reset_failures();

        let info_bytes = read_member_decrypt(&mut archive, "Info.json.enc", password)?;
        let hashes_bytes = read_member_decrypt(&mut archive, "Hashes.json.enc", password)?;
        let info: Value = serde_json::from_slice(&info_bytes)?;
        let hashes: Value = serde_json::from_slice(&hashes_bytes)?;
        if !info.is_object() || !hashes.is_object() {
            return Err(ManageError("迁移包内 Info/Hashes 结构非法。".to_string()));
        }

        let files = hashes
            .get("Files")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        if files.is_empty() {
            return Err(ManageError(
                "Hashes.json 为空，拒绝导入（Fail Closed）。".to_string(),
            ));
        }

        let mut expected: HashSet<String> = [
            "Manifest.json".to_string(),
            "Verify.bin.enc".to_string(),
            "Info.json.enc".to_string(),
            "Hashes.json.enc".to_string(),
        ]
        .into_iter()
        .collect();
        for key in files.keys() {
            expected.insert(format!("{key}.enc"));
        }

        let unexpected: Vec<&String> = names.difference(&expected).collect();
        if !unexpected.is_empty() {
            return Err(ManageError(format!(
                "迁移包含未登记条目 {:?}，拒绝导入。",
                unexpected
            )));
        }
        let missing: Vec<&String> = expected.difference(&names).collect();
        if !missing.is_empty() {
            return Err(ManageError(format!(
                "迁移包缺少条目 {:?}，拒绝导入。",
                missing
            )));
        }

        for (name, digest_val) in &files {
            let rel = safe_relpath(name)?;
            let target = plain.join(&rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let result = (|| -> MResult<String> {
                let plain_bytes =
                    read_member_decrypt(&mut archive, &format!("{name}.enc"), password)?;
                let mut h = Sha256::new();
                h.update(&plain_bytes);
                let digest = hex::encode(h.finalize());
                fs::write(&target, &plain_bytes)?;
                fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
                Ok(digest)
            })();
            let actual = match result {
                Ok(d) => d,
                Err(e) => {
                    let _ = fs::remove_dir_all(&plain);
                    return Err(e);
                }
            };
            let expected_digest = digest_val.as_str().unwrap_or("").to_lowercase();
            if actual != expected_digest {
                let _ = fs::remove_dir_all(&plain);
                return Err(ManageError(format!(
                    "完整性校验失败（{name}）：期望 {digest_val}，实际 {actual}。迁移包可能已损坏或被篡改，拒绝导入（Fail Closed）。"
                )));
            }
        }
        out(format!(
            "校验 Hashes.json ... {}/{} 通过 ✓",
            files.len(),
            files.len()
        ));

        Ok(SealedPackage {
            manifest,
            info,
            plain,
        })
    }

    fn check_compatibility(&self, sealed: &SealedPackage, target_version: &str) -> MResult<()> {
        let source = sealed.source();
        let source_version = source
            .get("PylaiVersion")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| {
                sealed
                    .manifest
                    .get("Version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            });

        out(format!(
            "读取 Manifest: Pylai v{} / {} / {} 导出 ✓",
            if source_version.is_empty() {
                "?"
            } else {
                &source_version
            },
            sealed
                .manifest
                .get("Arch")
                .and_then(|v| v.as_str())
                .unwrap_or("?"),
            sealed
                .manifest
                .get("CreatedAt")
                .and_then(|v| v.as_str())
                .unwrap_or("?")
        ));

        if !source_version.is_empty() && !target_version.is_empty() {
            if version_key(target_version) < version_key(&source_version) {
                return Err(ManageError(format!(
                    "禁止降级迁移：目标版本 v{target_version} 低于迁移包来源 v{source_version}。请先安装不低于来源版本的目标实例。"
                )));
            }
            out(format!(
                "兼容性: 目标 v{target_version} ≥ 源 v{source_version} ✓"
            ));
        }

        let local_arch = host_arch()?;
        let pkg_arch = sealed
            .manifest
            .get("Arch")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_uppercase();
        if pkg_arch != local_arch {
            out(format!(
                "[警告] 迁移包架构 {} 与本机 {local_arch} 不一致，迁入后需重新拉取 {local_arch} 镜像。",
                sealed
                    .manifest
                    .get("Arch")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ));
        }

        let source_pg = source
            .get("PostgresMajor")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let target_pg = postgres_major();
        if source_pg != 0 && target_pg != 0 && source_pg != target_pg {
            out(format!(
                "[警告] 来源 PostgreSQL {source_pg} 与目标 {target_pg} 大版本不同：逻辑 dump 不受影响，迁入后请确认 db status 无 pending 迁移。"
            ));
        }
        Ok(())
    }

    pub fn restore(
        &mut self,
        package: &Path,
        image: &str,
        target_version: &str,
        yes: bool,
        force: bool,
        public_url: Option<&str>,
    ) -> MResult<()> {
        if self.ctx.state.installed() {
            if !force {
                return Err(ManageError(
                    "目标机器已安装 Pylai：迁入会全量覆盖现有数据。请先执行 uninstall，或加 --force 并在交互中确认。".to_string(),
                ));
            }
            if !yes && !confirm_danger("将以迁移包全量覆盖本机现有数据库与配置。", "DELETE")
            {
                out("已取消。");
                return Ok(());
            }
        }

        let work = std::env::temp_dir().join(format!("pylai-mpi-in-{}", token_hex(6)));
        fs::create_dir_all(&work)?;
        let result = (|| -> MResult<()> {
            let password = ask_mpi_password(false, "");
            let sealed = self.open(package, &password, &work)?;
            self.check_compatibility(&sealed, target_version)?;

            out("\nPylai 迁入安装");
            let (answers, target_url) = self.plan(&sealed, target_version, public_url, yes)?;
            if !yes && !ask_bool("确认以该迁移包全量覆盖安装？", true) {
                out("已取消。");
                return Ok(());
            }
            let source_url = sealed
                .source()
                .get("PublicUrl")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            self.apply(
                &sealed,
                image,
                target_version,
                &answers,
                &target_url,
                &source_url,
            )
        })();
        let _ = fs::remove_dir_all(&work);
        result
    }

    fn plan(
        &mut self,
        sealed: &SealedPackage,
        target_version: &str,
        public_url: Option<&str>,
        yes: bool,
    ) -> MResult<(InstallAnswers, String)> {
        let config_text = fs::read_to_string(sealed.file("Config/pylai.toml"))?;
        let parsed: toml::Value = config_text
            .parse()
            .map_err(|e| ManageError(format!("迁移包内的 pylai.toml 不是合法 TOML: {e}")))?;
        let source_url = parsed
            .get("Frontend")
            .and_then(|f| f.get("Url"))
            .and_then(|v| v.as_str())
            .unwrap_or("http://localhost:8080")
            .to_string();
        let source_state = load_optional_json(&sealed.file("State/state.json"));
        let public_port = as_int(source_state.get("public_port"), 8080);
        let api_port = as_int(source_state.get("api_port"), 5000);

        let chosen_url = if let Some(u) = public_url {
            u.to_string()
        } else if yes {
            source_url.clone()
        } else {
            ask(
                "新环境公网地址（默认沿用来源）",
                Some(&source_url),
                false,
                false,
            )
        };

        let source_val = sealed.source();
        let src_ver = source_val
            .get("PylaiVersion")
            .and_then(|v| v.as_str())
            .unwrap_or(target_version);
        out(format!("  来源版本    v{src_ver}"));
        out(format!("  目标版本    v{target_version}"));
        out(format!("  来源地址    {source_url}"));
        out(format!("  端口        公开 {public_port} / API {api_port}"));
        out(format!("  部署到      {chosen_url}"));

        let mut answers = PylaiConfig::from_text(&config_text)?.extract_answers()?;
        if answers.db_password.is_empty() || answers.redis_password.is_empty() {
            return Err(ManageError(
                "迁移包内的配置无法提取数据库/Redis 密码（ConnectionString 或 [Redis] 缺失）。"
                    .to_string(),
            ));
        }
        answers.public_url = chosen_url.clone();
        answers.public_port = public_port;
        answers.api_port = api_port;
        Ok((answers, chosen_url))
    }

    fn apply(
        &mut self,
        sealed: &SealedPackage,
        image: &str,
        target_version: &str,
        answers: &InstallAnswers,
        target_url: &str,
        source_url: &str,
    ) -> MResult<()> {
        let mut task = crate::tui::start_task_scope("迁入 Pylai");
        out("\n执行迁入");
        out("  1/8 解密并校验 Hashes.json ... 完成");
        out("  2/8 兼容性检查 ... 完成");

        fmt_write("  3/8 落盘配置与证书 ... ");
        install_config_files(sealed)?;
        out("完成");

        fmt_write("  4/8 预灌数据卷密钥 ... ");
        self.install_data_keys(sealed, image)?;
        out("完成");

        fmt_write("  5/8 生成配置并启动服务 ... ");
        apply_public_url(target_url)?;
        ComposeConfig::generate(answers, Some(&self.ctx.manager), image)?;
        self.ctx.docker.validate_compose()?;
        self.ctx.docker.compose(
            &cmd(&["up", "-d", "--remove-orphans"]),
            true,
            Some(600),
            None,
        )?;
        if !self
            .ctx
            .docker
            .wait_healthy(answers.api_port as u16, None, 300)?
        {
            self.ctx.docker.dump_diagnostics(200)?;
            return Err(ManageError(
                "迁入启动失败：backend 未就绪，请查看上方诊断。".to_string(),
            ));
        }
        out("完成");

        fmt_write("  6/8 恢复数据库 ... ");
        self.restore_database(sealed)?;
        out("完成");

        out("  7/8 核对公网地址");
        report_url_change(source_url, target_url);

        out("  8/8 健康检查 ... ");
        if !self
            .ctx
            .docker
            .wait_healthy(answers.api_port as u16, None, 300)?
        {
            self.ctx.docker.dump_diagnostics(200)?;
            return Err(ManageError(
                "迁入后健康检查未通过，请查看上方诊断信息。".to_string(),
            ));
        }
        if !self.ctx.docker.service_running("nginx") {
            self.ctx.docker.dump_diagnostics(200)?;
            return Err(ManageError(
                "迁入后对外入口 Nginx 未运行：站点会返回 502。".to_string(),
            ));
        }
        verify_public_entry(self.ctx, Some(answers.public_port))?;

        self.save_state(sealed, image, target_version, answers, target_url)?;
        if let Some(s) = &mut task {
            s.close(true);
        }
        out("\nPylai 迁入完成");
        out(format!("  用户端    {target_url}/"));
        out(format!("  管理台    {target_url}/admin/"));
        out(format!(
            "  健康检查  http://127.0.0.1:{}/health/ready",
            answers.api_port
        ));
        out("  账号与密码随数据库一并迁入，可直接使用原凭据登录。");
        Ok(())
    }

    fn install_data_keys(&self, sealed: &SealedPackage, image: &str) -> MResult<()> {
        let archive = sealed.file("DataKeys.tar.gz");
        if !archive.is_file() {
            return Err(ManageError("迁移包内缺少 DataKeys.tar.gz。".to_string()));
        }
        let volume = project_volume(&self.ctx.docker, "pylai_data");
        let script = "tar -xzf /mpi/DataKeys.tar.gz -C /dst && chown -R pylai:pylai /dst";
        let result = self.ctx.docker.docker(
            &cmd(&[
                "run",
                "--rm",
                "--network",
                "none",
                "-v",
                &format!("{volume}:/dst"),
                "-v",
                &format!("{}:/mpi:ro", archive.parent().unwrap().display()),
                "--entrypoint",
                "sh",
                image,
                "-c",
                script,
            ]),
            false,
            Some(600),
            None,
        )?;
        if result.code != 0 {
            let detail: String = format!("{}{}", result.stderr, result.stdout)
                .trim()
                .chars()
                .take(300)
                .collect();
            return Err(ManageError(format!(
                "写入数据卷密钥失败：{}",
                if detail.is_empty() {
                    "容器执行失败".into()
                } else {
                    detail
                }
            )));
        }
        Ok(())
    }

    fn restore_database(&self, sealed: &SealedPackage) -> MResult<()> {
        let docker = &self.ctx.docker;
        let dump = sealed.file("Db/pylai.dump");
        if !dump.is_file() {
            return Err(ManageError(
                "迁移包内缺少数据库快照 Db/pylai.dump。".to_string(),
            ));
        }
        let name = "mpi-restore.dump";
        docker.compose(
            &cmd(&[
                "cp",
                &dump.to_string_lossy(),
                &format!("backend:/var/lib/pylai/backups/{name}"),
            ]),
            true,
            Some(1800),
            None,
        )?;
        docker.exec_pylaios(
            &cmd(&["backup", "restore", name, "--config", PYLAI_CONFIG_ARG]),
            true,
            Some(1800),
            None,
            "backend",
        )?;
        docker.compose(
            &cmd(&["restart", "-t", "30", "backend"]),
            true,
            Some(300),
            None,
        )?;
        let _ = docker.exec_pylaios(
            &cmd(&["backup", "delete", name, "--config", PYLAI_CONFIG_ARG]),
            false,
            Some(120),
            None,
            "backend",
        );
        Ok(())
    }

    fn save_state(
        &mut self,
        sealed: &SealedPackage,
        image: &str,
        target_version: &str,
        answers: &InstallAnswers,
        target_url: &str,
    ) -> MResult<()> {
        let source_state = load_optional_json(&sealed.file("State/state.json"));
        for key in ["max_email", "admin_email"] {
            if let Some(v) = source_state.get(key).filter(|v| v.is_string()) {
                self.ctx.state.set(key, v.clone());
            }
        }
        self.ctx.state.set("version", json!(target_version));
        self.ctx
            .state
            .set("architecture", json!(host_arch().unwrap_or("AMD64")));
        self.ctx.state.set("image", json!(image));
        self.ctx.state.set("public_url", json!(target_url));
        self.ctx
            .state
            .set("public_port", json!(answers.public_port));
        self.ctx.state.set("api_port", json!(answers.api_port));
        self.ctx.state.set("installed_at", json!(utc_now_iso()));
        self.ctx.state.set("mode", json!("compose"));
        self.ctx.state.set(
            "migrated_from",
            json!(
                sealed
                    .source()
                    .get("Hostname")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            ),
        );
        self.ctx.state.set("migrated_at", json!(utc_now_iso()));
        self.ctx.state.save()
    }
}

fn read_member_decrypt(
    archive: &mut zip::ZipArchive<fs::File>,
    member: &str,
    password: &str,
) -> MResult<Vec<u8>> {
    let mut entry = archive
        .by_name(member)
        .map_err(|_| ManageError(format!("迁移包缺少条目 {member}")))?;
    let mut blob = Vec::new();
    entry.read_to_end(&mut blob)?;
    decrypt_bytes(&blob, password)
}

fn install_config_files(sealed: &SealedPackage) -> MResult<()> {
    ensure_home();
    let root = sealed.plain.join("Config");
    if !root.is_dir() {
        return Err(ManageError("迁移包内缺少 Config/ 目录。".to_string()));
    }
    for path in walk_files(&root) {
        let rel = path.strip_prefix(&root).unwrap().to_path_buf();
        let target = config_dir().join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&path, &target)?;
        let mode = if is_secret_rel(&rel) { 0o600 } else { 0o644 };
        fs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

fn apply_public_url(target_url: &str) -> MResult<()> {
    let text = fs::read_to_string(config_file())?;
    let origin = target_url.trim_end_matches('/').to_string();
    let host = url_host(target_url);
    let mut allowed_hosts = vec![host.clone()];
    if !matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
        allowed_hosts.push("localhost".to_string());
        allowed_hosts.push("127.0.0.1".to_string());
    }
    let mut t = TomlText::new(text);
    t.set("[Frontend]", "Url", &toml_str(target_url), false)?
        .set("[OpenIddict]", "Issuer", &toml_str(&origin), false)?
        .set(
            "[OpenIddict]",
            "RequireHttps",
            &origin.starts_with("https://").to_string(),
            false,
        )?
        .set(
            "[Server]",
            "AllowedHosts",
            &toml_list(&allowed_hosts),
            false,
        )?
        .set("[Mfa]", "RelyingPartyId", &toml_str(&host), false)?
        .set(
            "[Mfa]",
            "Origins",
            &toml_list(std::slice::from_ref(&origin)),
            false,
        )?
        .set(
            "[Cors]",
            "AllowedOrigins",
            &toml_list(std::slice::from_ref(&origin)),
            false,
        )?
        .set(
            "[Cookie]",
            "SecurePolicy",
            &toml_str(if origin.starts_with("https://") {
                "Always"
            } else {
                "SameAsRequest"
            }),
            false,
        )?;
    atomic_write(&config_file(), &t.text, 0o600)
}

fn report_url_change(source_url: &str, target_url: &str) {
    if source_url.trim_end_matches('/') == target_url.trim_end_matches('/') {
        out("      公网地址未变化，无需额外处理。");
        return;
    }
    out(format!("      公网地址已变更：{source_url} → {target_url}"));
    out("      pylai.toml 的 Issuer / CORS / MFA Origins 已同步更新。");
    out("      [注意] 数据库中已注册 client 的 redirect_uri 无法可靠自动改写，");
    out("             请在管理台逐项核对回调地址，否则第三方登录会失败。");
}

// ============================================================================
// 迁移包清单
// ============================================================================
struct PackageEntry {
    path: PathBuf,
    name: String,
    size: u64,
    created: String,
    version: String,
    arch: String,
}

fn list_packages() -> Vec<PackageEntry> {
    if !mpi_dir().is_dir() {
        return Vec::new();
    }
    let mut paths: Vec<PathBuf> = walk_files(&mpi_dir())
        .into_iter()
        .filter(|p| p.to_string_lossy().ends_with(MPI_SUFFIX))
        .collect();
    paths.sort_by_key(|p| std::cmp::Reverse(mtime_secs(p)));
    paths
        .into_iter()
        .map(|path| {
            let manifest = MpiImporter::read_manifest(&path).unwrap_or_else(|_| json!({}));
            let created = format_local_ymd_hms(mtime_secs(&path) as i64);
            PackageEntry {
                name: path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                size: path.metadata().map(|m| m.len()).unwrap_or(0),
                created,
                version: manifest
                    .get("Version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("-")
                    .to_string(),
                arch: manifest
                    .get("Arch")
                    .and_then(|v| v.as_str())
                    .unwrap_or("-")
                    .to_string(),
                path,
            }
        })
        .collect()
}

fn mtime_secs(p: &Path) -> u64 {
    p.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn format_local_ymd_hms(epoch: i64) -> String {
    unsafe {
        let t = epoch as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

pub fn print_packages() {
    let entries = list_packages();
    if entries.is_empty() {
        out(format!("迁移包目录为空：{}", mpi_dir().display()));
        return;
    }
    out(format!("迁移包（{}）：", mpi_dir().display()));
    for (index, item) in entries.iter().enumerate() {
        out(format!(
            "  [{}] {}  v{} / {}  {}  {}",
            index + 1,
            item.name,
            item.version,
            item.arch,
            human_size(item.size),
            item.created
        ));
    }
}

pub fn has_packages() -> bool {
    !list_packages().is_empty()
}

pub fn package_path_by_index(index: Option<i64>) -> MResult<Option<PathBuf>> {
    let Some(index) = index else {
        return Ok(None);
    };
    let entries = list_packages();
    if entries.is_empty() {
        return Err(ManageError(format!(
            "没有迁移包：{} 为空。",
            mpi_dir().display()
        )));
    }
    if index < 1 || index as usize > entries.len() {
        return Err(ManageError(format!(
            "--id 越界：当前共 {} 个迁移包。",
            entries.len()
        )));
    }
    Ok(Some(entries[(index - 1) as usize].path.clone()))
}

pub fn clean_packages() {
    let entries = list_packages();
    if entries.is_empty() {
        out("没有可清理的迁移包。");
        return;
    }
    let _ = fs::remove_dir_all(mpi_dir());
    out(format!(
        "已删除 {} 个迁移包（{}）。",
        entries.len(),
        mpi_dir().display()
    ));
}

// ============================================================================
// 临时 HTTP 下载服务
// ============================================================================
pub fn serve(
    ctx: &AppContext,
    package: Option<PathBuf>,
    bind: &str,
    port: u16,
    minutes: i64,
) -> MResult<()> {
    let entries = list_packages();
    let package = match package {
        None => {
            if entries.is_empty() {
                return Err(ManageError(format!(
                    "没有可提供的迁移包：{} 为空，请先执行 migrate export。",
                    mpi_dir().display()
                )));
            }
            if entries.len() == 1 {
                entries[0].path.clone()
            } else {
                let opts: Vec<(String, PathBuf)> = entries
                    .iter()
                    .map(|e| {
                        (
                            format!("{}（v{}，{}）", e.name, e.version, human_size(e.size)),
                            e.path.clone(),
                        )
                    })
                    .collect();
                choose(&opts, "请选择要提供的迁移包")
                    .ok_or_else(|| ManageError("未选择迁移包。".to_string()))?
            }
        }
        Some(p) => {
            if !p.is_file() {
                return Err(ManageError(format!("迁移包不存在: {}", p.display())));
            }
            p
        }
    };

    let route = format!(
        "/mpi/{}/{}",
        token_urlsafe(12),
        package.file_name().unwrap().to_string_lossy()
    );
    let user = format!("pylai-{}", token_hex(3));
    let password = token_urlsafe(12);
    let expires_at = unix_now() + minutes.max(1) as f64 * 60.0;

    let listener = TcpListener::bind((bind, port))
        .map_err(|e| ManageError(format!("无法绑定 {bind}:{port}：{e}")))?;
    listener.set_nonblocking(true)?;
    let actual_port = listener.local_addr()?.port();
    let _ = ctx;

    ensure_home();
    fs::create_dir_all(mpi_dir())?;
    let serve_state = json!({
        "pid": std::process::id(),
        "port": actual_port,
        "route": route,
        "package": package.to_string_lossy(),
        "expires_at": expires_at,
    });
    atomic_write(&mpi_serve_state(), &format!("{serve_state}\n"), 0o600)?;

    out("\n迁出服务已启动（仅本次有效）");
    if matches!(bind, "0.0.0.0" | "::") {
        out("[警告] 监听所有网卡：迁移包含全部密钥与数据库，请确保网络环境可信。");
        out(format!("  地址   http://<本机IP>:{actual_port}{route}"));
    } else {
        out(format!("  地址   http://127.0.0.1:{actual_port}{route}"));
        out("  提示   其他机器拉取需改用 --bind 0.0.0.0");
    }
    out(format!("  用户名 {user}"));
    out(format!("  密码   {password}"));
    out(format!(
        "  有效期 至 {}（{minutes} 分钟），Ctrl+C 或 migrate stop 停止",
        local_hms(expires_at as i64)
    ));
    out("  在目标机器执行：");
    out(format!(
        "    ManagePylai install --from-mpi-url http://<本机IP>:{actual_port}{route}"
    ));

    let hits: Arc<Mutex<HashMap<String, Vec<f64>>>> = Arc::new(Mutex::new(HashMap::new()));
    let sigint_before = SIGINT_FLAG.load(Ordering::SeqCst);
    while unix_now() < expires_at {
        if SIGINT_FLAG.load(Ordering::SeqCst) && !sigint_before {
            SIGINT_FLAG.store(false, Ordering::SeqCst);
            out("\n迁出服务已停止。");
            break;
        }
        match listener.accept() {
            Ok((stream, addr)) => {
                let route_c = route.clone();
                let pkg_c = package.clone();
                let user_c = user.clone();
                let pass_c = password.clone();
                let hits_c = Arc::clone(&hits);
                let client_ip = addr.ip().to_string();
                thread::spawn(move || {
                    let _ = handle_serve_conn(
                        stream, &route_c, &pkg_c, &user_c, &pass_c, expires_at, &client_ip, &hits_c,
                    );
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(200));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
    let _ = fs::remove_file(mpi_serve_state());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_serve_conn(
    mut stream: TcpStream,
    route: &str,
    package: &Path,
    user: &str,
    password: &str,
    expires_at: f64,
    client_ip: &str,
    hits: &Arc<Mutex<HashMap<String, Vec<f64>>>>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut auth_header = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("authorization")
        {
            auth_header = v.trim().to_string();
        }
    }

    if unix_now() >= expires_at {
        return send_text(&mut stream, 410, "迁出服务已过期。");
    }
    let path_only = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    if path_only != route {
        return send_text(&mut stream, 404, "Not Found");
    }

    {
        let mut map = hits.lock().unwrap();
        let now = unix_now();
        let list = map.entry(client_ip.to_string()).or_default();
        list.retain(|t| now - *t < 60.0);
        if list.len() >= MPI_SERVE_RATE_LIMIT {
            return send_text(&mut stream, 429, "请求过于频繁，请稍后再试。");
        }
        list.push(now);
    }

    let mut authorized = false;
    if let Some(b64) = auth_header.strip_prefix("Basic ")
        && let Ok(raw) = base64_decode(b64)
        && let Ok(text) = String::from_utf8(raw)
        && let Some((u, p)) = text.split_once(':')
    {
        authorized = constant_time_eq(u.as_bytes(), user.as_bytes())
            && constant_time_eq(p.as_bytes(), password.as_bytes());
    }
    if !authorized {
        let body = b"401 Unauthorized";
        write!(
            stream,
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"Pylai migrate\"\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        return stream.write_all(body);
    }

    let size = fs::metadata(package)?.len();
    let fname = package
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "package.zip".into());
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\nContent-Disposition: attachment; filename=\"{fname}\"\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
    )?;
    let mut f = fs::File::open(package)?;
    io::copy(&mut f, &mut stream)?;
    stream.flush()
}

fn send_text(stream: &mut TcpStream, code: u16, text: &str) -> io::Result<()> {
    let reason = match code {
        404 => "Not Found",
        410 => "Gone",
        429 => "Too Many Requests",
        _ => "OK",
    };
    let body = text.as_bytes();
    write!(
        stream,
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn stop_serving() {
    let Ok(text) = fs::read_to_string(mpi_serve_state()) else {
        out("迁出服务未在运行。");
        return;
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        out("迁出服务未在运行。");
        return;
    };
    let pid = data.get("pid").and_then(|v| v.as_i64()).unwrap_or(0);
    let mut alive = false;
    if pid > 0
        && let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline"))
    {
        let s = String::from_utf8_lossy(&cmdline);
        if s.contains("migrate") && s.contains("serve") {
            alive = true;
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
    }
    let _ = fs::remove_file(mpi_serve_state());
    out(if alive {
        "迁出服务已停止。"
    } else {
        "迁出服务记录已清理（进程已不存在）。"
    });
}

pub fn serve_status() {
    let Ok(text) = fs::read_to_string(mpi_serve_state()) else {
        out("迁出服务未在运行。");
        return;
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        out("迁出服务未在运行。");
        return;
    };
    let remaining = (data
        .get("expires_at")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as i64)
        - unix_now() as i64;
    if remaining <= 0 {
        out("迁出服务记录已过期（可用 migrate stop 清理）。");
        return;
    }
    out(format!(
        "迁出服务运行中：端口 {}，剩余 {} 分钟",
        data.get("port").unwrap_or(&json!(0)),
        (remaining.max(0)) / 60
    ));
    out(format!(
        "  路径 {}",
        data.get("route").and_then(|v| v.as_str()).unwrap_or("")
    ));
}

pub fn export_interactive(ctx: &AppContext) -> MResult<()> {
    ctx.require_installed()?;
    let password = ask_mpi_password(true, &ctx.state.public_url());
    let include_logs = ask_bool("包含各服务最近 5000 行日志？", true);
    let full_logs = include_logs && ask_bool("改为包含全部历史日志？体积可能显著增大", false);
    let exporter = MpiExporter::new(ctx);
    let target = exporter.export(None, include_logs, full_logs, Some(password))?;
    if ask_bool("现在临时开放下载，供其他机器拉取？", true) {
        serve(ctx, Some(target), "127.0.0.1", 0, 30)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_gcm_roundtrip() {
        let data = b"hello mpi v2";
        let enc = encrypt_bytes(data, "TestPassw0rd!x").unwrap();
        assert_ne!(&enc[28..], data.as_slice());
        let dec = decrypt_bytes(&enc, "TestPassw0rd!x").unwrap();
        assert_eq!(dec, data);
        assert!(decrypt_bytes(&enc, "WrongPassword1!").is_err());
    }

    #[test]
    fn password_policy() {
        assert!(validate_mpi_password("short", "").len() >= 2);
        assert!(
            validate_mpi_password("Pylai@123456789", "")
                .iter()
                .any(|e| e.contains("弱口令"))
        );
        assert!(validate_mpi_password("GoodPassw0rd!Extra", "").is_empty());
    }
}
