// ReleaseClient（GitHub / ghproxy / Custom 镜像源）与 SelfUpdater。
// 对应 Python core.py 的 ReleaseClient / SelfUpdater / 云端分发函数。
use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::core::*;

const REPO: &str = "Kirsmin/Pylai";

pub struct ReleaseClient {
    pub mirror: String,
    pub custom_base: Option<String>,
    pub is_custom: bool,
}

impl ReleaseClient {
    pub fn new(manager: &ManagerConfig) -> Self {
        let mirror = manager.mirror();
        let custom_base = manager.custom_mirror_base();
        let is_custom = mirror == "Custom" && custom_base.is_some();
        ReleaseClient {
            mirror,
            custom_base,
            is_custom,
        }
    }

    fn user_agent() -> String {
        format!("ManagePylai/{VERSION}")
    }

    fn agent(timeout_secs: u64) -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(timeout_secs))
            .user_agent(&Self::user_agent())
            .build()
    }

    fn api_url(&self, path: &str) -> MResult<String> {
        if self.is_custom {
            return Err(ManageError(
                "自定义镜像源不支持 GitHub API 调用".to_string(),
            ));
        }
        let base = match self.mirror.as_str() {
            "ghproxy" => "https://ghproxy.com/https://api.github.com",
            _ => "https://api.github.com",
        };
        Ok(format!("{base}/repos/{REPO}/{path}"))
    }

    fn release_url(&self, version: &str, filename: &str) -> String {
        if self.is_custom {
            let base = self
                .custom_base
                .as_deref()
                .unwrap_or("")
                .trim_end_matches('/');
            return format!("{base}/releases/v{version}/{filename}");
        }
        let base = match self.mirror.as_str() {
            "ghproxy" => "https://ghproxy.com/https://github.com",
            _ => "https://github.com",
        };
        format!("{base}/{REPO}/releases/download/v{version}/{filename}")
    }

    fn latest_url(&self) -> MResult<String> {
        if self.is_custom {
            let base = self
                .custom_base
                .as_deref()
                .unwrap_or("")
                .trim_end_matches('/');
            return Ok(format!("{base}/releases/latest.json"));
        }
        self.api_url("releases/latest")
    }

    pub fn check_latest(&self, include_prerelease: bool) -> Option<(String, String, Value)> {
        if include_prerelease && !self.is_custom {
            let url = self.api_url("releases?per_page=1").ok()?;
            let resp = Self::agent(15)
                .get(&url)
                .set("Accept", "application/vnd.github+json")
                .set("X-GitHub-Api-Version", "2022-11-28")
                .call()
                .ok()?;
            let list: Vec<Value> = serde_json::from_reader(resp.into_reader()).ok()?;
            let data = list.into_iter().next()?;
            let tag = data.get("tag_name")?.as_str()?.to_string();
            let version = tag.strip_prefix('v').unwrap_or(&tag).to_string();
            return Some((version, tag, data));
        }
        let url = self.latest_url().ok()?;
        let mut req = Self::agent(15).get(&url);
        if !self.is_custom {
            req = req
                .set("Accept", "application/vnd.github+json")
                .set("X-GitHub-Api-Version", "2022-11-28");
        }
        let resp = req.call().ok()?;
        let data: Value = serde_json::from_reader(resp.into_reader()).ok()?;
        if self.is_custom {
            let version = data.get("version")?.as_str()?.to_string();
            return Some((version.clone(), format!("v{version}"), data));
        }
        let tag = data.get("tag_name")?.as_str()?.to_string();
        let version = tag.strip_prefix('v').unwrap_or(&tag).to_string();
        Some((version, tag, data))
    }

    pub fn fetch_release_json(&self, version: &str) -> Option<Value> {
        let url = if self.is_custom {
            let base = self
                .custom_base
                .as_deref()
                .unwrap_or("")
                .trim_end_matches('/');
            format!("{base}/releases/v{version}/release.json")
        } else {
            self.release_url(version, "release.json")
        };
        let resp = Self::agent(30).get(&url).call().ok()?;
        serde_json::from_reader(resp.into_reader()).ok()
    }

    pub fn fetch_asset_sha256(&self, version: &str, filename: &str) -> Option<String> {
        let url = self.release_url(version, &format!("{filename}.sha256"));
        let resp = Self::agent(30).get(&url).call().ok()?;
        let mut text = String::new();
        resp.into_reader().read_to_string(&mut text).ok()?;
        let first = text.split_whitespace().next()?;
        Some(first.to_lowercase())
    }

    pub fn download(
        &self,
        version: &str,
        filename: &str,
        dest: &Path,
        sha256_expected: Option<&str>,
    ) -> MResult<()> {
        let url = self.release_url(version, filename);
        let resp = Self::agent(300).get(&url).call().map_err(|e| {
            let _ = fs::remove_file(dest);
            ManageError(format!("下载失败: {e}"))
        })?;
        let total = resp
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let mut bar = if total > 0 {
            Progress::new(&format!("下载 {filename}"), total)
        } else {
            Progress::new_indeterminate(&format!("下载 {filename}"))
        };
        let mut downloaded = 0u64;
        let result = (|| -> MResult<String> {
            let mut file = fs::File::create(dest)?;
            let mut hasher = Sha256::new();
            let mut reader = resp.into_reader();
            let mut buf = vec![0u8; 1024 * 1024];
            loop {
                if SIGINT_FLAG.load(std::sync::atomic::Ordering::SeqCst) {
                    SIGINT_FLAG.store(false, std::sync::atomic::Ordering::SeqCst);
                    return Err(ManageError("下载已被 Ctrl+C 中断。".to_string()));
                }
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                file.write_all(&buf[..n])?;
                downloaded += n as u64;
                bar.set(downloaded);
            }
            Ok(hex::encode(hasher.finalize()))
        })();

        let actual = match result {
            Ok(h) => h,
            Err(e) => {
                bar.clear();
                let _ = fs::remove_file(dest);
                return Err(ManageError(format!("下载失败: {e}")));
            }
        };

        if let Some(expected) = sha256_expected
            && !expected.is_empty()
            && actual != expected.to_lowercase()
        {
            bar.clear();
            let _ = fs::remove_file(dest);
            return Err(ManageError(format!(
                "SHA256 校验失败: 期望 {expected}, 实际 {actual}"
            )));
        }
        bar.finish(&format!(
            "下载完成: {filename}（{}）",
            human_bytes(downloaded)
        ));
        Ok(())
    }
}

// ============================================================================
// SelfUpdater
// ============================================================================
pub fn version_key(version: &str) -> Vec<u64> {
    let mut parts: Vec<u64> = version
        .split('.')
        .map(|part| {
            part.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        })
        .collect();
    while parts.len() < 3 {
        parts.push(0);
    }
    parts
}

pub fn version_gt(a: &str, b: &str) -> bool {
    version_key(a) > version_key(b)
}

pub fn normalize_release_version(raw: &str) -> MResult<String> {
    static RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+([-.][0-9A-Za-z.-]+)?$").unwrap()
    });
    let mut version = raw.trim().to_string();
    if version.starts_with('v') || version.starts_with('V') {
        version = version[1..].to_string();
    }
    if !RE.is_match(&version) {
        return Err(ManageError(format!(
            "非法版本号: '{raw}'（格式应为 0.0.1，可选 -预发布后缀）"
        )));
    }
    Ok(version)
}

pub fn manager_entry_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok().or(Some(p)))
        .or_else(|| std::env::args_os().next().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("ManagePylai"))
}

/// Rust 发布物为原生二进制：产物文件名按目标架构命名，自更新时下载对应架构二进制。
pub fn self_asset_name() -> MResult<&'static str> {
    match host_arch()? {
        "AMD64" => Ok("ManagePylai-Linux-AMD64"),
        "ARM64" => Ok("ManagePylai-Linux-ARM64"),
        _ => Ok("ManagePylai"),
    }
}

pub struct SelfUpdater<'a> {
    pub client: &'a ReleaseClient,
    pub manager: ManagerConfig,
    pub script_path: PathBuf,
}

impl<'a> SelfUpdater<'a> {
    pub fn new(client: &'a ReleaseClient, manager: ManagerConfig) -> Self {
        SelfUpdater {
            client,
            manager,
            script_path: manager_entry_path(),
        }
    }

    pub fn check(&self) -> Option<(String, Value)> {
        let (version, _, info) = self.client.check_latest(false)?;
        if !version_gt(&version, VERSION) {
            return None;
        }
        if self.manager.skip_version().as_deref() == Some(version.as_str()) {
            out(format!("版本 {version} 已标记为跳过。"));
            return None;
        }
        Some((version, info))
    }

    pub fn update(
        &mut self,
        force: bool,
        dry_run: bool,
        target_version: Option<&str>,
        reexec_args: Option<&[String]>,
    ) -> MResult<bool> {
        let version = if let Some(tv) = target_version {
            normalize_release_version(tv)?
        } else {
            match self.client.check_latest(false) {
                Some((v, _, _)) => v,
                None => {
                    out("无法获取最新版本信息。");
                    return Ok(false);
                }
            }
        };

        if !force && !version_gt(&version, VERSION) {
            if target_version.is_some() {
                out(format!("管理工具 v{VERSION} 已满足目标版本 v{version}。"));
            } else {
                out(format!("当前已是最新版本 {VERSION}。"));
            }
            return Ok(false);
        }

        out(format!("==> 更新管理工具: {VERSION} -> {version}"));

        let asset_name = self_asset_name()?;
        let parent = self.script_path.parent().unwrap_or(Path::new("."));
        let name = self
            .script_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "ManagePylai".into());
        let new_script = parent.join(format!(".{name}.new"));
        let sha256_file = parent.join(format!(".{name}.sha256"));

        if let Err(exc) = self
            .client
            .download(&version, asset_name, &new_script, None)
        {
            out(format!("下载失败: {exc}"));
            let _ = fs::remove_file(&new_script);
            return Ok(false);
        }

        // Fail Closed：校验和文件缺失/不可读即终止更新
        let sha_expected = match self.client.download(
            &version,
            &format!("{asset_name}.sha256"),
            &sha256_file,
            None,
        ) {
            Ok(()) => fs::read_to_string(&sha256_file)
                .ok()
                .and_then(|s| s.split_whitespace().next().map(String::from))
                .unwrap_or_default(),
            Err(exc) => {
                let _ = fs::remove_file(&new_script);
                let _ = fs::remove_file(&sha256_file);
                return Err(ManageError(format!(
                    "无法下载或读取 SHA256 校验文件，拒绝更新（Fail Closed）: {exc}"
                )));
            }
        };
        if sha_expected.is_empty() {
            let _ = fs::remove_file(&new_script);
            let _ = fs::remove_file(&sha256_file);
            return Err(ManageError(
                "SHA256 校验文件内容为空，拒绝更新（Fail Closed）。".to_string(),
            ));
        }

        let actual = sha256_file_of(&new_script)?;
        if actual != sha_expected.to_lowercase() {
            let _ = fs::remove_file(&new_script);
            let _ = fs::remove_file(&sha256_file);
            return Err(ManageError(format!(
                "SHA256 校验失败，拒绝更新: 期望 {sha_expected}, 实际 {actual}"
            )));
        }
        out("SHA256 校验通过。");

        // 二进制发布物必须可执行且声明同一版本（Fail Closed）
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&new_script, fs::Permissions::from_mode(0o755));
        }
        let declared = Command::new(&new_script)
            .arg("--version")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        // 期望输出形如 "ManagePylai 0.1.55" 或裸版本号
        let declared_ver = declared
            .strip_prefix("ManagePylai")
            .unwrap_or(&declared)
            .trim()
            .to_string();
        let declared_norm = normalize_release_version(&declared_ver).unwrap_or_default();
        if declared_norm != version {
            let _ = fs::remove_file(&new_script);
            let _ = fs::remove_file(&sha256_file);
            return Err(ManageError(format!(
                "Release v{version} 的 {asset_name} 版本声明为 {}，版本不一致，拒绝更新。",
                if declared_ver.is_empty() {
                    "<missing>"
                } else {
                    &declared_ver
                }
            )));
        }

        if dry_run {
            out(format!(
                "[dry-run] 将替换 {} 为版本 {version}",
                self.script_path.display()
            ));
            if let Some(args) = reexec_args {
                out(format!(
                    "[dry-run] 随后将继续执行: {name} {}",
                    args.join(" ")
                ));
            }
            let _ = fs::remove_file(&new_script);
            let _ = fs::remove_file(&sha256_file);
            return Ok(true);
        }

        let backup = parent.join(format!("{name}.bak.{VERSION}"));
        if let Err(exc) = fs::copy(&self.script_path, &backup)
            .and_then(|_| fs::rename(&new_script, &self.script_path))
        {
            out(format!("替换或重新执行失败: {exc}"));
            let _ = fs::remove_file(&sha256_file);
            return Ok(false);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.script_path, fs::Permissions::from_mode(0o755));
        }
        let _ = self.manager.set_skip_version(None);

        if let Some(args) = reexec_args {
            out(format!(
                "{name} 已更新至 {version}，正在继续更新 Pylai 后端..."
            ));
            let err = Command::new(&self.script_path).args(args).exec();
            out(format!("exec 重放失败: {err}"));
        } else {
            out(format!("{name} 已更新至 {version}，请重新运行程序。"));
        }
        let _ = fs::remove_file(&sha256_file);
        Ok(true)
    }

    pub fn ensure_up_to_date(&mut self, yes: bool) -> MResult<()> {
        let Some((version, _)) = self.check() else {
            return Ok(());
        };
        let message = format!("管理工具有新版本 {version}，是否先更新？");
        if yes {
            out(format!("{message} [Y/n] Y (非交互模式)"));
            if self.update(false, false, None, None)? {
                out("管理工具已更新，请重新运行命令。");
                std::process::exit(0);
            }
            return Ok(());
        }

        if ask_bool(&message, true) {
            if self.update(false, false, None, None)? {
                out("管理工具已更新，请重新运行命令。");
                std::process::exit(0);
            }
        } else {
            if ask_bool(&format!("是否跳过版本 {version} 的后续提醒？"), false) {
                self.manager.set_skip_version(Some(&version))?;
                out(format!("已设置跳过版本 {version}。"));
            }
            out("警告：使用旧版本管理工具更新可能存在兼容性问题。");
        }
        Ok(())
    }
}

pub fn sha256_file_of(path: &Path) -> MResult<String> {
    let mut file = fs::File::open(path)?;
    let total = file.metadata().map(|m| m.len()).unwrap_or(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let hash_bar = total >= 32 * 1024 * 1024;
    let mut bar = Progress::new(
        &format!("校验文件 {name}"),
        if hash_bar { total } else { 0 },
    );
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut done = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        bar.set(done);
    }
    if hash_bar {
        bar.finish(&format!("校验完成: {name}（{}）", human_bytes(total)));
    }
    Ok(hex::encode(hasher.finalize()))
}

// ============================================================================
// 云端版本解析与 tar 下载
// ============================================================================
pub fn resolve_remote_version(
    client: &ReleaseClient,
    manager: &ManagerConfig,
    requested: Option<&str>,
    yes: bool,
    _prompt: &str,
) -> MResult<String> {
    if let Some(req) = requested {
        return normalize_release_version(req);
    }
    if let Some((version, _, _)) = client.check_latest(manager.include_prerelease()) {
        if yes {
            out(format!("目标版本: v{version}"));
            return Ok(version);
        }
        out(format!("云端最新版本: v{version}"));
        if ask_bool("使用最新版本？", true) {
            return Ok(version);
        }
        let custom = ask("输入指定版本号（留空取消）", None, false, true);
        if custom.trim().is_empty() {
            return Err(ManageError("已取消。".to_string()));
        }
        return normalize_release_version(custom.trim());
    }
    Err(ManageError(
        "无法获取云端版本，请检查网络与镜像源，或改用本地安装包。".to_string(),
    ))
}

pub fn ensure_remote_tar(
    client: &ReleaseClient,
    manager: &ManagerConfig,
    version: &str,
    force: bool,
) -> MResult<PathBuf> {
    let arch = host_arch()?;
    let filename = format!("Pylai-{version}-Linux-{arch}.tar");
    let dest_dir = PathBuf::from(manager.download_dir());
    fs::create_dir_all(&dest_dir)?;
    let dest = dest_dir.join(&filename);

    let remote_sha = client
        .fetch_asset_sha256(version, &filename)
        .ok_or_else(|| {
            ManageError(format!(
                "无法获取 {filename}.sha256（版本 v{version} 可能未发布对应架构产物或网络异常）。"
            ))
        })?;

    if dest.is_file() && !force {
        let actual = sha256_file_of(&dest)?;
        if actual == remote_sha {
            out("使用本地缓存的安装包。");
            return Ok(dest);
        }
        out("警告: 缓存安装包校验不匹配，重新下载。");
    }

    client.download(version, &filename, &dest, Some(&remote_sha))?;
    Ok(dest)
}

pub fn choose_install_source(prompt: &str) -> MResult<&'static str> {
    let options = vec![
        ("从云端下载最新版本".to_string(), "remote"),
        ("选择本地安装包 (.tar)".to_string(), "local"),
    ];
    match choose(&options, prompt) {
        Some(s) => Ok(s),
        None => Err(ManageError("已取消。".to_string())),
    }
}
