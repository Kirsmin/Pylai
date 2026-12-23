// ManagePylai 业务服务：备份、用户、安全、配置与工具设置。
// 对应 Python services.py。
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Value, json};

use crate::core::*;
use crate::editor::run_web_editor_blocking;

pub struct BackupService<'a> {
    pub ctx: &'a mut AppContext,
}

fn local_stamp() -> String {
    unsafe {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

fn list_dumps() -> Vec<PathBuf> {
    let dir = backup_dir();
    let mut dumps: Vec<PathBuf> = match fs::read_dir(&dir) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x == "dump").unwrap_or(false))
            .collect(),
        Err(_) => Vec::new(),
    };
    dumps.sort();
    dumps
}

impl<'a> BackupService<'a> {
    pub fn new(ctx: &'a mut AppContext) -> Self {
        BackupService { ctx }
    }

    pub fn export(&mut self) -> MResult<()> {
        self.ctx.require_running("backend")?;
        ensure_home();
        let name = format!("manage-export-{}", local_stamp());
        self.ctx.docker.exec_pylaios(
            &cmd(&["backup", "create", &name, "--config", PYLAI_CONFIG_ARG]),
            true,
            Some(1200),
            None,
            "backend",
        )?;
        let src = format!("backend:/var/lib/pylai/backups/{name}.dump");
        let dst = backup_dir().join(format!("{name}.dump"));
        self.ctx.docker.compose(
            &cmd(&["cp", &src, &dst.to_string_lossy()]),
            true,
            Some(1200),
            None,
        )?;
        out(format!("已导出: {}", dst.display()));
        Ok(())
    }

    pub fn list_backups(&self) -> MResult<()> {
        let backups = list_dumps();
        if backups.is_empty() {
            out("备份目录为空。");
            return Ok(());
        }
        for path in backups {
            let size = path.metadata().map(|m| m.len()).unwrap_or(0);
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            out(format!("{name}  {size} bytes"));
        }
        Ok(())
    }

    pub fn restore_interactive(&mut self) -> MResult<()> {
        let mut backups = list_dumps();
        backups.sort_by_key(|p| {
            p.metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| std::cmp::Reverse(d.as_secs()))
                .unwrap_or(std::cmp::Reverse(0))
        });
        if backups.is_empty() {
            out("没有可用备份。请先执行导出，或将 .dump 放入备份目录。");
            return Ok(());
        }
        let options: Vec<(String, String)> = backups
            .iter()
            .map(|p| {
                let n = p.file_name().unwrap().to_string_lossy().into_owned();
                (n.clone(), n)
            })
            .collect();
        let Some(name) = choose(&options, "请选择要导入的备份") else {
            return Ok(());
        };
        if !confirm_danger(
            &format!("将用 {name} 全量覆盖当前数据库，且不可撤销。"),
            "DELETE",
        ) {
            out("已取消。");
            return Ok(());
        }
        self.restore_file(&backup_dir().join(name))
    }

    pub fn restore_file(&mut self, path: &Path) -> MResult<()> {
        self.ctx.require_installed()?;
        if !path.is_file() {
            return Err(ManageError(format!("备份文件不存在: {}", path.display())));
        }
        if !self.ctx.docker.service_running("backend") {
            self.ctx
                .docker
                .compose(&cmd(&["up", "-d"]), true, Some(120), None)?;
            self.ctx
                .docker
                .wait_healthy(self.ctx.state.api_port() as u16, Some(300), 300)?;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let dst = format!("backend:/var/lib/pylai/backups/{name}");
        self.ctx.docker.compose(
            &cmd(&["cp", &path.to_string_lossy(), &dst]),
            true,
            Some(1200),
            None,
        )?;
        self.ctx.docker.exec_pylaios(
            &cmd(&["backup", "restore", &name, "--config", PYLAI_CONFIG_ARG]),
            true,
            Some(1800),
            None,
            "backend",
        )?;
        if self
            .ctx
            .docker
            .wait_healthy(self.ctx.state.api_port() as u16, Some(300), 300)?
        {
            out("导入完成，服务已恢复。");
        } else {
            out("导入命令已完成，但健康检查未通过，请查看日志。");
        }
        Ok(())
    }
}

// ============================================================================
// UserService
// ============================================================================
pub struct UserService<'a> {
    pub ctx: &'a AppContext,
}

fn field_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

fn msg_of(data: &Value, default: &str) -> String {
    match data.get("message").and_then(|v| v.as_str()) {
        Some(m) => m.to_string(),
        None => default.to_string(),
    }
}

fn pad(s: &str, width: usize) -> String {
    let count = s.chars().count();
    if count >= width {
        s.to_string()
    } else {
        format!("{}{}", s, " ".repeat(width - count))
    }
}

impl<'a> UserService<'a> {
    pub fn new(ctx: &'a AppContext) -> Self {
        UserService { ctx }
    }

    pub fn execute(&self, args: &[String], input_text: Option<&str>) -> MResult<Value> {
        let mut full = vec!["user".to_string()];
        full.extend(args.iter().cloned());
        full.push("--config".to_string());
        full.push(PYLAI_CONFIG_ARG.to_string());
        let result =
            self.ctx
                .docker
                .exec_pylaios(&full, false, Some(120), input_text, "backend")?;
        let trimmed = result.stdout.trim();
        if let Ok(v) = serde_json::from_str::<Value>(trimmed)
            && v.is_object()
        {
            return Ok(v);
        }
        let fallback = if !result.stdout.trim().is_empty() {
            result.stdout.trim()
        } else {
            result.stderr.trim()
        };
        if !fallback.is_empty() {
            out(fallback);
        }
        Ok(json!({"success": false}))
    }

    pub fn list_users(&self) -> MResult<()> {
        let data = self.execute(&cmd(&["list"]), None)?;
        if !data
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            out("获取用户列表失败。");
            return Ok(());
        }
        let users = data
            .get("users")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let total = data
            .get("total")
            .and_then(|v| v.as_i64())
            .unwrap_or(users.len() as i64);
        out(format!("共 {total} 位用户："));
        out(format!(
            "{} {} {} {} {} {}",
            pad("UID", 36),
            pad("用户名", 20),
            pad("显示名", 20),
            pad("邮箱", 30),
            pad("组", 8),
            pad("状态", 8)
        ));
        out("-".repeat(120));
        for user in &users {
            let display = match field_str(user, "displayName") {
                "" => "-",
                s => s,
            };
            out(format!(
                "{} {} {} {} {} {}",
                pad(field_str(user, "uid"), 36),
                pad(field_str(user, "name"), 20),
                pad(display, 20),
                pad(field_str(user, "email"), 30),
                pad(field_str(user, "group"), 8),
                pad(field_str(user, "status"), 8)
            ));
        }
        Ok(())
    }

    pub fn show_user(&self, target: Option<&str>) -> MResult<()> {
        let target = match target {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => ask("用户标识（uid/用户名/邮箱）", None, false, false),
        };
        let data = self.execute(&cmd(&["show", &target]), None)?;
        if !data
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            out("用户不存在或查询失败。");
            return Ok(());
        }
        let user = data.get("user").cloned().unwrap_or(json!({}));
        out(format!(
            "UID:         {}",
            user.get("uid")
                .map(|v| v.to_string())
                .unwrap_or_default()
                .trim_matches('"')
        ));
        out(format!("用户名:      {}", field_str(&user, "name")));
        out(format!("显示名:      {}", field_str(&user, "displayName")));
        out(format!("邮箱:        {}", field_str(&user, "email")));
        out(format!("组:          {}", field_str(&user, "group")));
        out(format!("状态:        {}", field_str(&user, "status")));
        out(format!("注册时间:    {}", field_str(&user, "registerTime")));
        let last_login = user
            .get("lastLoginAt")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("从未登录");
        out(format!("最后登录:    {last_login}"));
        out(format!(
            "活跃会话数:  {}",
            user.get("activeSessions")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
        ));
        out(format!(
            "TOTP 认证器: {}",
            if user
                .get("totpEnabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                "已绑定"
            } else {
                "未绑定"
            }
        ));
        out(format!(
            "Passkey:     {} 个",
            user.get("webAuthnCount")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
        ));
        if let Some(logins) = user.get("externalLogins").and_then(|v| v.as_array())
            && !logins.is_empty()
        {
            out("外部登录绑定:");
            for login in logins {
                out(format!(
                    "  - {} ({})",
                    field_str(login, "provider"),
                    field_str(login, "boundAt")
                ));
            }
        }
        Ok(())
    }

    pub fn create_user(
        &self,
        email: Option<String>,
        mut name: String,
        mut display_name: String,
        mut group: String,
        interactive: bool,
    ) -> MResult<()> {
        let email = match email {
            Some(e) if !e.is_empty() => e,
            _ => ask("邮箱", None, false, false),
        };
        if interactive {
            name = ask("登录名（留空使用邮箱前缀）", Some(""), false, true);
            display_name = ask("显示名（留空使用登录名）", Some(""), false, true);
            let opts: Vec<(String, String)> = GROUP_OPTIONS
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
            group = choose(&opts, "请选择用户组").unwrap_or_else(|| "normal".to_string());
        }
        let base_args = vec![
            "create".to_string(),
            email,
            "--name".to_string(),
            name,
            "--display-name".to_string(),
            display_name,
            "--group".to_string(),
            group.clone(),
        ];
        let policy = read_password_policy();
        let privileged = group == "admin" || group == "max";
        let mut manual_password: Option<String> = None;

        if interactive && ask_bool("手动指定密码？（留空则自动生成）", false) {
            loop {
                let password = ask("密码", Some(""), true, true);
                let errors = validate_password_local(&password, &policy, privileged);
                if errors.is_empty() {
                    manual_password = Some(password);
                    break;
                }
                out(format!("密码不符合策略: {}", errors.join(", ")));
                if !ask_bool("重新输入？", true) {
                    return Ok(());
                }
            }
        }

        let data = if let Some(pw) = manual_password {
            let mut a = base_args;
            a.push("--password-stdin".to_string());
            self.execute(&a, Some(&(pw + "\n")))?
        } else {
            self.execute(&base_args, None)?
        };

        if data
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            out(format!("创建成功: {}", msg_of(&data, "")));
            if let Some(gen_pw) = data.get("generatedPassword").and_then(|v| v.as_str()) {
                out(format!("自动生成的密码: {gen_pw}"));
                out("请立即保存，该密码不会再次显示。");
            }
        } else {
            out(format!("创建失败: {}", msg_of(&data, "未知错误")));
        }
        Ok(())
    }

    pub fn delete_user(&self, target: Option<&str>, assume_yes: bool) -> MResult<()> {
        let target = match target {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => ask("要删除的用户标识（uid/用户名/邮箱）", None, false, false),
        };
        if !assume_yes
            && !confirm_danger(
                &format!("将软删除用户 {target}，其全部会话将被吊销，之后可重新启用。"),
                "DELETE",
            )
        {
            out("已取消。");
            return Ok(());
        }
        let data = self.execute(&cmd(&["delete", &target]), None)?;
        out(msg_of(&data, "未知错误"));
        Ok(())
    }

    pub fn hard_delete_user(&self, target: Option<&str>, assume_yes: bool) -> MResult<()> {
        let target = match target {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => ask("要硬删除的用户标识（uid/用户名/邮箱）", None, false, false),
        };
        if !assume_yes
            && !confirm_danger(
                &format!(
                    "将硬删除用户 {target}：物理删除全部数据且不可恢复，其用户名与邮箱将被释放，可被其他人注册。"
                ),
                "HARD DELETE",
            )
        {
            out("已取消。");
            return Ok(());
        }
        let data = self.execute(&cmd(&["hard-delete", &target]), None)?;
        out(msg_of(&data, "未知错误"));
        Ok(())
    }

    pub fn set_group(
        &self,
        target: Option<&str>,
        group: Option<&str>,
        interactive: bool,
    ) -> MResult<()> {
        let target = match target {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => ask("用户标识（uid/用户名/邮箱）", None, false, false),
        };
        let group = if interactive {
            let opts: Vec<(String, String)> = GROUP_OPTIONS
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
            choose(&opts, "请选择新用户组").unwrap_or_else(|| "normal".to_string())
        } else {
            match group {
                Some(g) if !g.is_empty() => g.to_string(),
                _ => ask("新用户组", None, false, false),
            }
        };
        let data = self.execute(&cmd(&["set-group", &target, &group]), None)?;
        out(msg_of(&data, "未知错误"));
        Ok(())
    }

    pub fn set_status(
        &self,
        target: Option<&str>,
        status: Option<&str>,
        interactive: bool,
    ) -> MResult<()> {
        let target = match target {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => ask("用户标识（uid/用户名/邮箱）", None, false, false),
        };
        let status = if interactive {
            let opts: Vec<(String, String)> = STATUS_OPTIONS
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
            choose(&opts, "请选择新状态").unwrap_or_else(|| "active".to_string())
        } else {
            match status {
                Some(s) if !s.is_empty() => s.to_string(),
                _ => ask("新状态", None, false, false),
            }
        };
        let data = self.execute(&cmd(&["set-status", &target, &status]), None)?;
        out(msg_of(&data, "未知错误"));
        Ok(())
    }

    pub fn revoke_sessions(&self, target: Option<&str>) -> MResult<()> {
        let target = match target {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => ask("用户标识（uid/用户名/邮箱）", None, false, false),
        };
        let data = self.execute(&cmd(&["revoke-sessions", &target]), None)?;
        out(msg_of(&data, "未知错误"));
        Ok(())
    }

    pub fn reset_password(
        &self,
        target: Option<&str>,
        password: Option<&str>,
        privileged: bool,
    ) -> MResult<()> {
        let target = match target {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => ask("用户标识（uid/用户名/邮箱）", None, false, false),
        };
        let policy = read_password_policy();
        let password = match password {
            Some(p) => {
                let errors = validate_password_local(p, &policy, privileged);
                if !errors.is_empty() {
                    return Err(ManageError(format!(
                        "密码不符合策略: {}",
                        errors.join(", ")
                    )));
                }
                p.to_string()
            }
            None => loop {
                let p = ask("新密码", Some(""), true, true);
                let errors = validate_password_local(&p, &policy, privileged);
                if errors.is_empty() {
                    break p;
                }
                out(format!("密码不符合策略: {}", errors.join(", ")));
                if !ask_bool("重新输入？", true) {
                    return Ok(());
                }
            },
        };
        let data = self.execute(
            &cmd(&["reset-password", &target, "--password-stdin"]),
            Some(&(password + "\n")),
        )?;
        if data
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            out(msg_of(&data, "密码已重置，该用户全部会话与 token 已吊销。"));
        } else {
            out("密码重置失败。");
        }
        Ok(())
    }

    pub fn remove_totp(&self, target: Option<&str>) -> MResult<()> {
        let target = match target {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => ask("用户标识（uid/用户名/邮箱）", None, false, false),
        };
        let data = self.execute(&cmd(&["show", &target]), None)?;
        if !data
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            out("用户不存在或查询失败。");
            return Ok(());
        }
        let user = data.get("user").cloned().unwrap_or(json!({}));
        if !user
            .get("totpEnabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let name = user.get("name").and_then(|v| v.as_str()).unwrap_or(&target);
            out(format!("用户 {name} 未绑定 TOTP 认证器，无需移除。"));
            return Ok(());
        }
        let passkeys = user
            .get("webAuthnCount")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let name = field_str(&user, "name");
        if !confirm_danger(
            &format!(
                "将移除用户 {name} 已绑定的 TOTP 认证器（Passkey 不受影响），并吊销其全部会话与 token；该账户当前 Passkey 数量为 {passkeys}。"
            ),
            "DELETE",
        ) {
            out("已取消。");
            return Ok(());
        }
        let data = self.execute(&cmd(&["remove-totp", &target]), None)?;
        out(msg_of(&data, "未知错误"));
        Ok(())
    }
}

// ============================================================================
// SecurityService
// ============================================================================
pub struct SecurityService<'a> {
    pub ctx: &'a AppContext,
}

impl<'a> SecurityService<'a> {
    pub fn new(ctx: &'a AppContext) -> Self {
        SecurityService { ctx }
    }

    fn run_pylaios(&self, sub: &[&str]) -> MResult<()> {
        let mut args: Vec<String> = sub.iter().map(|s| s.to_string()).collect();
        args.push("--config".to_string());
        args.push(PYLAI_CONFIG_ARG.to_string());
        let r = self
            .ctx
            .docker
            .exec_pylaios(&args, true, Some(120), None, "backend")?;
        if !r.stdout.trim().is_empty() {
            out(r.stdout.trim());
        }
        Ok(())
    }

    pub fn key_status(&self) -> MResult<()> {
        self.ctx.require_running("backend")?;
        self.run_pylaios(&["key", "status"])
    }

    pub fn key_rotate(&self) -> MResult<()> {
        self.ctx.require_running("backend")?;
        let default_email = self
            .ctx
            .state
            .get("max_email")
            .and_then(|v| v.as_str())
            .unwrap_or("max@pylai.local");
        let mfa_user = ask(
            "用于 MFA 验证的 Admin/Max 账户",
            Some(default_email),
            false,
            false,
        );
        let mfa_code = ask("该账户 TOTP 验证码", Some(""), true, true);
        if mfa_code.is_empty() {
            return Err(ManageError("签名密钥轮换需要 MFA 验证码。".to_string()));
        }
        self.run_pylaios(&[
            "key",
            "rotate",
            "--mfa-user",
            &mfa_user,
            "--mfa-code",
            &mfa_code,
        ])
    }

    pub fn db_status(&self) -> MResult<()> {
        self.ctx.require_running("backend")?;
        self.run_pylaios(&["db", "status"])
    }

    pub fn db_bootstrap(&self) -> MResult<()> {
        self.ctx.require_running("backend")?;
        self.run_pylaios(&["db", "bootstrap"])
    }
}

// ============================================================================
// ConfigService
// ============================================================================
pub struct ConfigService<'a> {
    pub ctx: &'a mut AppContext,
}

impl<'a> ConfigService<'a> {
    pub fn new(ctx: &'a mut AppContext) -> Self {
        ConfigService { ctx }
    }

    pub fn view(&mut self) -> MResult<()> {
        if !config_file().is_file() {
            out("配置文件不存在");
            return Ok(());
        }
        self.ctx.config.reload();
        out(self.ctx.config.mask());
        Ok(())
    }

    pub fn edit(&self) -> MResult<()> {
        let editor = std::env::var("EDITOR").unwrap_or_else(|_| "nano".to_string());
        Command::new(&editor).arg(config_file()).status()?;
        Ok(())
    }

    pub fn edit_in_web(&mut self) -> MResult<()> {
        if !config_file().is_file() {
            out("配置文件不存在");
            return Ok(());
        }
        run_web_editor_blocking(&self.ctx.docker, "（按回车键关闭编辑器并返回上级菜单）");
        Ok(())
    }

    pub fn validate(&self) -> MResult<()> {
        self.ctx.config.validate()?;
        out("配置校验通过。");
        Ok(())
    }

    pub fn generate_nginx(&self) -> MResult<()> {
        self.ctx.require_installed()?;
        let path = generate_host_nginx_template(&self.ctx.state)?;
        out(format!("模板已生成: {}", path.display()));
        out("请自行替换证书路径和 server_name，然后安装到 /etc/nginx/conf.d/ 并 reload。");
        Ok(())
    }

    pub fn change_url(&mut self) -> MResult<()> {
        self.ctx.require_installed()?;
        if !config_file().is_file() {
            return Err(ManageError("配置文件不存在".to_string()));
        }
        let new_url = ask(
            "新公开地址",
            Some(&self.ctx.state.public_url()),
            false,
            false,
        );
        let origin = new_url.trim_end_matches('/').to_string();
        let external_host = parse_url(&new_url)
            .map(|u| u.host)
            .unwrap_or_else(|| "localhost".to_string());
        let mut allowed_hosts = vec![external_host.clone()];
        if !matches!(external_host.as_str(), "localhost" | "127.0.0.1" | "::1") {
            allowed_hosts.push("localhost".to_string());
            allowed_hosts.push("127.0.0.1".to_string());
        }

        let text = fs::read_to_string(config_file())?;
        let mut t = TomlText::new(text);
        t.set("[Frontend]", "Url", &toml_str(&new_url), false)?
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
            .set("[Mfa]", "RelyingPartyId", &toml_str(&external_host), false)?
            .set(
                "[Mfa]",
                "Origins",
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

        atomic_write(&config_file(), &t.text, 0o600)?;
        self.ctx.config.reload();
        self.ctx.state.set("public_url", json!(new_url));
        self.ctx.state.save()?;
        out("配置已修改，注意：需要手动重启实例才能生效");
        Ok(())
    }

    pub fn change_ports(&mut self) -> MResult<()> {
        self.ctx.require_installed()?;
        let new_public = ask_int("新公开端口", self.ctx.state.public_port(), 1, 65535);
        let new_api = ask_int("新本机 API 端口", self.ctx.state.api_port(), 1, 65535);
        self.ctx.state.set("public_port", json!(new_public));
        self.ctx.state.set("api_port", json!(new_api));

        let env = self.ctx.docker.read_env();
        let db_password = env.get("PYLAI_DB_PASSWORD").cloned().unwrap_or_default();
        let redis_password = env.get("PYLAI_REDIS_PASSWORD").cloned().unwrap_or_default();
        if db_password.is_empty() || redis_password.is_empty() {
            self.ctx.state.save()?;
            out("无法读取现有环境变量，端口已记录，将在下次重建时生效。");
            return Ok(());
        }

        if ask_bool("端口映射需要重建服务才能生效，是否立即应用？", true) {
            let mut answers = InstallAnswers {
                public_url: self.ctx.state.public_url(),
                public_port: new_public,
                api_port: new_api,
                db_user: env
                    .get("PYLAI_DB_USER")
                    .cloned()
                    .unwrap_or_else(|| "pylai".into()),
                db_name: env
                    .get("PYLAI_DB_NAME")
                    .cloned()
                    .unwrap_or_else(|| "pylai".into()),
                db_password,
                redis_password,
                ..InstallAnswers::default()
            };
            answers.invite_pepper = String::new();
            self.ctx.docker.start(&self.ctx.state.image(), &answers)?;
            if !self
                .ctx
                .docker
                .wait_healthy(new_api as u16, Some(300), 300)?
            {
                self.ctx
                    .docker
                    .view_logs("60", false, &[], false, None, None, None)?;
                return Err(ManageError(
                    "重建后健康检查未通过，请根据上方日志排查。".to_string(),
                ));
            }
            out("端口已更新并重建服务。");
        } else {
            out("端口已记录，将在下次重建时生效。");
        }
        self.ctx.state.save()?;
        Ok(())
    }

    pub fn change_smtp(&self) -> MResult<()> {
        self.ctx.require_installed()?;
        if !config_file().is_file() {
            out("配置文件不存在");
            return Ok(());
        }
        let Some(smtp) = configure_smtp_interactive() else {
            out("已取消。");
            return Ok(());
        };
        let text = fs::read_to_string(config_file())?;
        let mut t = TomlText::new(text);
        t.set("[Email]", "FromAddress", &toml_str(&smtp.sender), false)?
            .set_many(
                "[Email.Smtp]",
                &[
                    ("Host".to_string(), toml_str(&smtp.host)),
                    ("Port".to_string(), smtp.port.to_string()),
                    ("Security".to_string(), toml_str(&smtp.security)),
                    ("Username".to_string(), toml_str(&smtp.user)),
                    ("Password".to_string(), toml_str(&smtp.password)),
                ],
            )?;
        static USE_SSL_RE: std::sync::LazyLock<Regex> =
            std::sync::LazyLock::new(|| Regex::new(r"(?m)^[ \t]*UseSsl[ \t]*=.*\n").unwrap());
        t.strip_line(&USE_SSL_RE);
        atomic_write(&config_file(), &t.text, 0o600)?;
        out(format!(
            "SMTP 配置已更新：{}:{} / {}",
            smtp.host, smtp.port, smtp.security
        ));
        out("注意：需要手动重启实例才能生效");
        Ok(())
    }

    pub fn change_mfa(&self) -> MResult<()> {
        self.ctx.require_installed()?;
        if !config_file().is_file() {
            out("配置文件不存在");
            return Ok(());
        }
        let text = fs::read_to_string(config_file())?;
        let parsed: toml::Value = match text.parse() {
            Ok(v) => v,
            Err(e) => {
                out(format!("配置解析失败: {e}"));
                return Ok(());
            }
        };
        let mfa = parsed.get("Mfa");
        let current_admin = mfa
            .and_then(|m| m.get("RequireForAdmin"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let current_max = mfa
            .and_then(|m| m.get("RequireWebAuthnForMax"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        out("当前 MFA 配置：");
        out(format!("  RequireForAdmin = {}", current_admin));
        out(format!("  RequireWebAuthnForMax = {}", current_max));

        let new_admin = ask_bool("Admin 及以上角色登录时强制要求 MFA？", current_admin);
        let new_max = if new_admin {
            ask_bool(
                "Max 角色强制使用 WebAuthn（需 HTTPS 环境，HTTP 内网部署请勿开启）？",
                current_max,
            )
        } else {
            false
        };
        let mut t = TomlText::new(text);
        t.set_many(
            "[Mfa]",
            &[
                ("RequireForAdmin".to_string(), new_admin.to_string()),
                ("RequireWebAuthnForMax".to_string(), new_max.to_string()),
            ],
        )?;
        atomic_write(&config_file(), &t.text, 0o600)?;
        out("MFA 配置已更新，注意：需要手动重启实例才能生效");
        Ok(())
    }
}

// ============================================================================
// SettingsService
// ============================================================================
const MIRROR_OPTIONS: [(&str, &str); 3] = [
    ("Github — GitHub 官方源", "Github"),
    ("ghproxy — GitHub 加速镜像", "ghproxy"),
    ("Custom — 自定义镜像源（需填 BaseUrl）", "Custom"),
];

fn on_off(flag: bool) -> &'static str {
    if flag { "开启" } else { "关闭" }
}

pub struct SettingsService<'a> {
    pub ctx: &'a mut AppContext,
}

impl<'a> SettingsService<'a> {
    pub fn new(ctx: &'a mut AppContext) -> Self {
        SettingsService { ctx }
    }

    pub fn view(&self) -> MResult<()> {
        let manager = &self.ctx.manager;
        out("管理工具设置（~/.pylai/ManagerConfig.toml，可手动编辑）：");
        out(format!("  镜像源        {}", manager.mirror()));
        if let Some(base) = manager.custom_mirror_base() {
            out(format!("  自定义地址    {base}"));
        }
        out(format!("  自动检查更新  {}", on_off(manager.auto_check())));
        out(format!("  自动更新      {}", on_off(manager.auto_update())));
        out(format!(
            "  检查间隔      {} 分钟",
            manager.check_interval_minutes()
        ));
        out(format!(
            "  预发布版本    {}",
            if manager.include_prerelease() {
                "包含"
            } else {
                "不包含"
            }
        ));
        out(format!("  下载缓存目录  {}", manager.download_dir()));
        out(format!("  更新前备份    {}", on_off(manager.auto_backup())));
        out(format!(
            "  日志级别      {}",
            manager
                .get(&["Logging", "Level"])
                .and_then(|v| v.as_str())
                .unwrap_or("info")
        ));
        Ok(())
    }

    pub fn change_mirror(&mut self) -> MResult<()> {
        let opts: Vec<(String, String)> = MIRROR_OPTIONS
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        let Some(chosen) = choose(&opts, "请选择更新/下载镜像源") else {
            return Ok(());
        };
        if chosen == "Custom" {
            let base = ask(
                "自定义镜像源 BaseUrl（如 https://mirror.example.com，须能提供 releases/v<ver>/ 下载）",
                self.ctx.manager.custom_mirror_base().as_deref(),
                false,
                false,
            )
            .trim()
            .trim_end_matches('/')
            .to_string();
            if base.is_empty() || !is_valid_url(&base) {
                out("BaseUrl 必须是以 http(s) 开头的合法地址，已取消。");
                return Ok(());
            }
            self.ctx.manager.set_custom_mirror_base(Some(&base))?;
        } else {
            self.ctx.manager.set_custom_mirror_base(None)?;
        }
        self.ctx.manager.set_mirror(&chosen)?;
        out(format!("镜像源已设为 {chosen}。"));
        Ok(())
    }

    pub fn change_auto_check(&mut self) -> MResult<()> {
        let enabled = ask_bool(
            "每次运行时自动检查更新并提示？",
            self.ctx.manager.auto_check(),
        );
        self.ctx.manager.set_auto_check(enabled)?;
        out(format!("自动检查更新已{}。", on_off(enabled)));
        Ok(())
    }

    pub fn change_auto_update(&mut self) -> MResult<()> {
        let enabled = ask_bool(
            "检测到新版本时自动更新（管理工具与 Pylai 一并升级，无需人工确认）？",
            self.ctx.manager.auto_update(),
        );
        self.ctx.manager.set_auto_update(enabled)?;
        out(format!("自动更新已{}。", on_off(enabled)));
        if enabled {
            out(format!(
                "常驻进程每 {} 分钟检查一次，可在「常驻进程状态」查看。",
                self.ctx.manager.check_interval_minutes()
            ));
        } else {
            out("检测到新版本时只提示，不自动升级。");
        }
        Ok(())
    }

    pub fn change_check_interval(&mut self) -> MResult<()> {
        let value = ask_int(
            "常驻进程检查间隔（分钟，5-1440）",
            self.ctx.manager.check_interval_minutes(),
            5,
            1440,
        );
        self.ctx.manager.set_check_interval(value)?;
        out(format!(
            "检查间隔已设为 {} 分钟（常驻进程下一轮生效）。",
            self.ctx.manager.check_interval_minutes()
        ));
        Ok(())
    }

    pub fn change_include_prerelease(&mut self) -> MResult<()> {
        let enabled = ask_bool(
            "版本列表是否包含预发布版本？",
            self.ctx.manager.include_prerelease(),
        );
        self.ctx.manager.set_include_prerelease(enabled)?;
        out(if enabled {
            "版本列表已包含预发布版本。"
        } else {
            "版本列表只显示正式版本。"
        });
        Ok(())
    }

    pub fn change_download_dir(&mut self) -> MResult<()> {
        let current = self.ctx.manager.download_dir();
        let default_dir = default_download_dir().to_string_lossy().into_owned();
        let path = ask(
            &format!("下载缓存目录（留空恢复默认 {default_dir}）"),
            Some(&current),
            false,
            true,
        );
        let path = path.trim();
        self.ctx
            .manager
            .set_download_dir(if path.is_empty() { &default_dir } else { path })?;
        out(format!(
            "下载缓存目录已设为 {}。",
            self.ctx.manager.download_dir()
        ));
        Ok(())
    }

    pub fn change_auto_backup(&mut self) -> MResult<()> {
        let enabled = ask_bool("更新前自动备份数据库？", self.ctx.manager.auto_backup());
        self.ctx.manager.set_auto_backup(enabled)?;
        out(format!("更新前自动备份已{}。", on_off(enabled)));
        Ok(())
    }
}

// ============================================================================
// ComponentService
// ============================================================================
const COMPONENT_ITEMS: [(&str, &str); 3] = [
    ("backend", "Pylai OS 后端"),
    ("ui", "Pylai UI 用户前端"),
    ("adminui", "Admin UI 管理面板"),
];

fn component_lines(states: &BTreeMap<String, bool>, index: usize) -> Vec<String> {
    COMPONENT_ITEMS
        .iter()
        .enumerate()
        .map(|(idx, (key, label))| {
            let cursor = if idx == index { ">" } else { " " };
            let box_ch = if states.get(*key).copied().unwrap_or(true) {
                "x"
            } else {
                " "
            };
            format!("  {cursor} [{box_ch}] {label}")
        })
        .collect()
}

fn read_one_byte(timeout_ms: Option<i32>) -> Option<u8> {
    if let Some(ms) = timeout_ms {
        let mut pfd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        let ret = unsafe { libc::poll(&mut pfd, 1, ms) };
        if ret <= 0 {
            return None;
        }
    }
    let mut byte = [0u8; 1];
    let n = unsafe {
        libc::read(
            libc::STDIN_FILENO,
            byte.as_mut_ptr() as *mut libc::c_void,
            1,
        )
    };
    if n == 1 { Some(byte[0]) } else { None }
}

fn read_component_key() -> &'static str {
    let Some(ch) = read_one_byte(None) else {
        return "other";
    };
    if ch == 0x1b {
        if read_one_byte(Some(50)) == Some(b'[') {
            return match read_one_byte(Some(50)) {
                Some(b'A') => "up",
                Some(b'B') => "down",
                _ => "other",
            };
        }
        return "cancel";
    }
    match ch {
        b'\r' | b'\n' => "enter",
        b' ' => "space",
        b'q' | b'Q' | 0x03 | 0x04 => "cancel",
        _ => "other",
    }
}

fn select_components_fallback(current: &BTreeMap<String, bool>) -> Option<BTreeMap<String, bool>> {
    out("当前终端不支持键盘选择，改为逐个确认（直接回车保持当前值）。");
    let mut result = BTreeMap::new();
    for (key, label) in COMPONENT_ITEMS {
        result.insert(
            key.to_string(),
            ask_bool(
                &format!("{label} 启用？"),
                current.get(key).copied().unwrap_or(true),
            ),
        );
    }
    Some(result)
}

fn select_components(current: &BTreeMap<String, bool>) -> Option<BTreeMap<String, bool>> {
    let mut states: BTreeMap<String, bool> = current.clone();
    let is_tty = unsafe { libc::isatty(libc::STDIN_FILENO) } == 1
        && unsafe { libc::isatty(libc::STDOUT_FILENO) } == 1;
    if !is_tty {
        return select_components_fallback(current);
    }
    unsafe {
        let mut saved: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut saved) != 0 {
            return select_components_fallback(current);
        }
        let mut raw = saved;
        libc::cfmakeraw(&mut raw);
        if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) != 0 {
            return select_components_fallback(&states);
        }
        // 确保返回时恢复 termios
        struct Guard(libc::termios);
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
                    libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &self.0);
                }
            }
        }
        let _guard = Guard(saved);

        let mut index = 0usize;
        let mut printed = 0usize;
        out("\n? 组件管理（↑↓ 选择 · Space 开关 · Enter 确认 · Esc 取消）");
        loop {
            let mut body = component_lines(&states, index);
            body.push(String::new());
            if printed > 0 {
                fmt_write(&format!("\x1b[{printed}A"));
            }
            for line in &body {
                fmt_write(&format!("\x1b[2K{line}\r\n"));
            }
            printed = body.len();

            match read_component_key() {
                "up" => index = (index + COMPONENT_ITEMS.len() - 1) % COMPONENT_ITEMS.len(),
                "down" => index = (index + 1) % COMPONENT_ITEMS.len(),
                "space" => {
                    let name = COMPONENT_ITEMS[index].0;
                    let cur = states.get(name).copied().unwrap_or(true);
                    states.insert(name.to_string(), !cur);
                }
                "enter" => return Some(states.clone()),
                "cancel" => return None,
                _ => {}
            }
        }
    }
}

pub struct ComponentService<'a> {
    pub ctx: &'a mut AppContext,
}

impl<'a> ComponentService<'a> {
    pub fn new(ctx: &'a mut AppContext) -> Self {
        ComponentService { ctx }
    }

    pub fn manage(&mut self) -> MResult<()> {
        self.ctx.require_installed()?;
        let current = self.ctx.manager.components();
        let Some(selected) = select_components(&current) else {
            out("已取消。");
            return Ok(());
        };
        let changed: HashMap<String, bool> = selected
            .iter()
            .filter(|(k, v)| current.get(*k).copied().unwrap_or(true) != **v)
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        if changed.is_empty() {
            out("组件状态未变化。");
            return Ok(());
        }

        let advanced: Vec<&str> = changed
            .keys()
            .filter(|k| ADVANCED_COMPONENTS.contains(&k.as_str()))
            .map(|s| s.as_str())
            .collect();
        if !advanced.is_empty() {
            let names: Vec<&str> = COMPONENT_ITEMS
                .iter()
                .filter(|(key, _)| advanced.contains(key))
                .map(|(_, label)| *label)
                .collect();
            out(format!(
                "注意：{} 的开关会影响整体可用性。",
                names.join("、")
            ));
            if !ask_bool("确认执行？", false) {
                out("已取消。");
                return Ok(());
            }
        }

        self.ctx.manager.set_components(&selected, false)?;
        self.ctx.manager.save()?;

        if changed.contains_key("ui") || changed.contains_key("adminui") {
            crate::compose::ComposeConfig::write_nginx_conf(Some(&self.ctx.manager))?;
            self.reload_nginx()?;
        }

        out("==> 收敛服务状态（compose up -d）...");
        converge_stack(self.ctx, 300)?;

        for (key, label) in COMPONENT_ITEMS {
            if changed.contains_key(key) {
                let state = if selected.get(key).copied().unwrap_or(true) {
                    "已启用"
                } else {
                    "已关闭"
                };
                out(format!("  {state} {label}"));
            }
        }
        Ok(())
    }

    fn reload_nginx(&self) -> MResult<()> {
        let docker = &self.ctx.docker;
        if !docker.service_running("nginx") {
            out("提示：Nginx 未运行，配置已写入，拉起服务后生效。");
            return Ok(());
        }
        if !self.conf_visible_in_container()? {
            out("检测到容器内 Nginx 配置未同步（旧版单文件挂载），重建 Nginx 容器...");
            docker.compose(
                &cmd(&["up", "-d", "--force-recreate", "nginx"]),
                true,
                Some(180),
                None,
            )?;
            if !self.conf_visible_in_container()? {
                return Err(ManageError(
                    "容器内 Nginx 配置与宿主不一致，组件开关无法即时生效；请执行 compose up -d --force-recreate nginx 或重新安装。"
                        .to_string(),
                ));
            }
        }

        let test = docker.compose(
            &cmd(&["exec", "-T", "nginx", "nginx", "-t"]),
            false,
            Some(60),
            None,
        )?;
        if test.code != 0 {
            let detail = if !test.stderr.trim().is_empty() {
                test.stderr.trim()
            } else {
                test.stdout.trim()
            };
            return Err(ManageError(format!(
                "Nginx 配置校验失败（配置已写入）: {detail}"
            )));
        }
        let result = docker.compose(
            &cmd(&["exec", "-T", "nginx", "nginx", "-s", "reload"]),
            false,
            Some(60),
            None,
        )?;
        if result.code != 0 {
            let detail = if !result.stderr.trim().is_empty() {
                result.stderr.trim()
            } else {
                result.stdout.trim()
            };
            return Err(ManageError(format!(
                "Nginx 重载失败（配置已写入，可手动重启服务生效）: {detail}"
            )));
        }
        out("Nginx 已重载，前端组件开关即时生效。");
        Ok(())
    }

    fn conf_visible_in_container(&self) -> MResult<bool> {
        use sha2::{Digest, Sha256};
        let bytes = fs::read(nginx_conf_file())?;
        let expected = hex::encode(Sha256::digest(bytes));
        Ok(
            docker_hash_in(&self.ctx.docker, "/etc/nginx/conf.d/default.conf").as_deref()
                == Some(expected.as_str()),
        )
    }
}

fn docker_hash_in(docker: &crate::compose::DockerCompose, path: &str) -> Option<String> {
    docker.file_hash_in(path, "nginx")
}
