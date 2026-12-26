// 网页配置编辑器与配置规则（白名单 EDITOR_RULES）。
// 对应 Python editor.py。HTML 直接编译期嵌入 ConfigEditor/index.html。
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::compose::DockerCompose;
use crate::core::*;
use crate::mpi::constant_time_eq;

const CONFIG_EDITOR_HTML: &str = include_str!("../../ConfigEditor/index.html");

fn toml_to_json(v: toml::Value) -> Value {
    match v {
        toml::Value::String(s) => Value::String(s),
        toml::Value::Integer(i) => json!(i),
        toml::Value::Float(f) => json!(f),
        toml::Value::Boolean(b) => json!(b),
        toml::Value::Datetime(d) => Value::String(d.to_string()),
        toml::Value::Array(a) => Value::Array(a.into_iter().map(toml_to_json).collect()),
        toml::Value::Table(t) => {
            let mut m = Map::new();
            for (k, v) in t {
                m.insert(k, toml_to_json(v));
            }
            Value::Object(m)
        }
    }
}

pub fn generate_editor_password() -> String {
    let letters: String = (0..4)
        .map(|_| (b'A' + (rand::random::<u8>() % 26)) as char)
        .collect();
    let digits: String = (0..4)
        .map(|_| (b'0' + (rand::random::<u8>() % 10)) as char)
        .collect();
    format!("{letters}-{digits}")
}

fn editor_value_kind(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::Array(_) => "array",
        _ => "string",
    }
}

fn serialize_editor_value(change: &Value) -> MResult<String> {
    let kind = change.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let value = change.get("value").cloned().unwrap_or(Value::Null);
    match kind {
        "boolean" => Ok(if value.as_bool().unwrap_or(false) {
            "true"
        } else {
            "false"
        }
        .to_string()),
        "number" => match value {
            Value::Number(n) if n.as_f64().map(|f| f.is_finite()).unwrap_or(false) => {
                Ok(n.to_string())
            }
            _ => Err(ManageError(format!("数值类型非法: {value}"))),
        },
        "array" => {
            let items = value.as_array().cloned().unwrap_or_default();
            let parts: Vec<String> = items
                .iter()
                .map(|x| match x {
                    Value::Number(n) if n.as_f64().map(|f| f.is_finite()).unwrap_or(false) => {
                        n.to_string()
                    }
                    other => toml_str(value_to_py_str(other)),
                })
                .collect();
            Ok(format!("[{}]", parts.join(", ")))
        }
        _ => Ok(toml_str(value_to_py_str(&value))),
    }
}

fn value_to_py_str(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        other => other.to_string(),
    }
}

fn strip_multiline_value(text: &str, marker: &str, key: &str) -> String {
    let Some((start, end)) = toml_section_span(text, marker) else {
        return text.to_string();
    };
    let block = &text[start..end];
    let mut lines: Vec<&str> = block.split_inclusive('\n').collect();
    let key_re = Regex::new(&format!(r"^\s*{}\s*=\s*(.*)$", regex::escape(key))).unwrap();

    for (index, line) in lines.iter().enumerate() {
        let line_no_nl = line.trim_end_matches('\n').trim_end_matches('\r');
        let Some(caps) = key_re.captures(line_no_nl) else {
            continue;
        };
        let rhs = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let quote = if rhs.starts_with("'''") {
            "'''"
        } else if rhs.starts_with("\"\"\"") {
            "\"\"\""
        } else {
            return text.to_string();
        };
        if rhs[3..].contains(quote) {
            return text.to_string();
        }
        for tail in index + 1..lines.len() {
            if lines[tail].contains(quote) {
                lines.drain(index + 1..=tail);
                break;
            }
        }
        return format!("{}{}{}", &text[..start], lines.concat(), &text[end..]);
    }
    text.to_string()
}

// ============================================================================
// 校验规则
// ============================================================================
#[derive(Clone)]
struct Rule {
    kind: &'static str,
    desc: &'static str,
    min: Option<f64>,
    max: Option<f64>,
    enum_values: Vec<&'static str>,
    required: bool,
    no_path: bool,
    allow_neg_one: bool,
    array_kind: &'static str,
    array_min: Option<f64>,
    array_max: Option<f64>,
    require_placeholder: Option<&'static str>,
}

impl Rule {
    fn base(kind: &'static str, desc: &'static str) -> Self {
        Rule {
            kind,
            desc,
            min: None,
            max: None,
            enum_values: Vec::new(),
            required: false,
            no_path: false,
            allow_neg_one: false,
            array_kind: "string",
            array_min: None,
            array_max: None,
            require_placeholder: None,
        }
    }
    fn b(desc: &'static str) -> Self {
        Self::base("boolean", desc)
    }
    fn n(desc: &'static str, lo: f64, hi: f64) -> Self {
        let mut r = Self::base("number", desc);
        r.min = Some(lo);
        r.max = Some(hi);
        r
    }
    fn e(desc: &'static str, values: &[&'static str]) -> Self {
        let mut r = Self::base("enum", desc);
        r.enum_values = values.to_vec();
        r
    }
    fn u(desc: &'static str, no_path: bool) -> Self {
        let mut r = Self::base("url", desc);
        r.no_path = no_path;
        r
    }
    fn s(desc: &'static str, required: bool) -> Self {
        let mut r = Self::base("string", desc);
        r.required = required;
        r
    }
    fn ph(desc: &'static str, ph: &'static str) -> Self {
        let mut r = Self::s(desc, true);
        r.require_placeholder = Some(ph);
        r
    }
    fn arr(desc: &'static str, elem: &'static str) -> Self {
        let mut r = Self::base("array", desc);
        r.array_kind = elem;
        r
    }
    fn req(mut self) -> Self {
        self.required = true;
        self
    }
    fn no_path(mut self) -> Self {
        self.no_path = true;
        self
    }
}

fn editor_rules() -> &'static Vec<(&'static str, Rule)> {
    static RULES: OnceLock<Vec<(&'static str, Rule)>> = OnceLock::new();
    RULES.get_or_init(|| {
        let log_levels: &[&str] = &["Trace", "Debug", "Information", "Warning", "Error", "Critical", "None"];
        vec![
            ("Server.Url", Rule::u("后端监听地址，形如 http://0.0.0.0:5000，不带路径", true)),
            ("Server.AllowedHosts", Rule::arr("允许的请求 Host 白名单（生产禁止使用 *）", "string").req()),
            ("Server.MaxRequestBodyMB", Rule::n("单个请求体最大体积（MB），默认 2", 1.0, 1024.0)),
            ("Cors.Enabled", Rule::b("是否启用 CORS")),
            ("Cors.AllowedOrigins", Rule::arr("允许跨域的前端 Origin 列表", "url")),
            ("Cors.AllowedMethods", Rule::arr("允许的 HTTP 方法", "string")),
            ("Cors.AllowedHeaders", Rule::arr("允许的请求头", "string")),
            ("Cors.AllowCredentials", Rule::b("是否允许携带 Cookie 凭证（开启时禁止通配符 *）")),
            ("Frontend.Url", Rule::u("浏览器访问 Pylai 的公开地址", false)),
            ("IpResolution.TrustedProxies", Rule::arr("可信反向代理 IP 列表", "ip")),
            ("IpResolution.TrustedHeaders", Rule::arr("可信的转发请求头", "string")),
            ("IpResolution.IpWhitelist", Rule::arr("IP 白名单（空为不限制）", "ip")),
            ("IpResolution.ForwardedHeadersEnabled", Rule::b("是否启用转发请求头解析")),
            ("IpResolution.TrustedNetworks", Rule::arr("可信代理 CIDR 网段列表", "cidr")),
            ("Database.ConnectionString", Rule::s("PostgreSQL 连接串（含密码，保存后不可见）", true)),
            ("Redis.Host", Rule::s("Redis 主机地址", true)),
            ("Redis.Port", Rule::n("Redis 端口", 1.0, 65535.0)),
            ("Redis.Password", Rule::s("Redis 密码（不能为弱口令）", false)),
            ("Redis.Database", Rule::n("Redis 数据库编号（0-15）", 0.0, 15.0)),
            ("Redis.ConnectTimeoutMs", Rule::n("Redis 连接超时（毫秒）", 1.0, 600000.0)),
            ("Backup.Directory", Rule::s("备份文件保存目录", true)),
            ("Identity.EmailCodeExpireMinutes", Rule::n("邮箱验证码有效期（分钟）", 1.0, 60.0)),
            ("Identity.Password.RequiredLength", Rule::n("普通用户密码最短长度", 4.0, 128.0)),
            ("Identity.Password.AdminRequiredLength", Rule::n("Admin/Max 密码最短长度", 4.0, 128.0)),
            ("Identity.Password.CheckBreachedPasswords", Rule::b("是否校验密码已泄露（HIBP）")),
            ("Identity.Password.RequireDigit", Rule::b("密码是否必须包含数字")),
            ("Identity.Password.RequireLowercase", Rule::b("密码是否必须包含小写字母")),
            ("Identity.Password.RequireUppercase", Rule::b("密码是否必须包含大写字母")),
            ("Identity.Password.RequireNonAlphanumeric", Rule::b("密码是否必须包含特殊字符")),
            ("Identity.Lockout.DefaultTimeoutMinutes", Rule::n("登录失败锁定时长（分钟）", 1.0, 1440.0)),
            ("Identity.Lockout.MaxFailedAttempts", Rule::n("触发锁定前的连续失败次数", 1.0, 100.0)),
            ("Cookie.Name", Rule::s("身份认证 Cookie 名称", true)),
            ("Cookie.SessionName", Rule::s("会话 Cookie 名称", true)),
            ("Cookie.HttpOnly", Rule::b("Cookie 是否禁止 JS 读取")),
            ("Cookie.SameSite", Rule::e("SameSite 策略", &["Unspecified", "None", "Lax", "Strict"])),
            ("Cookie.SecurePolicy", Rule::e("Cookie 安全策略", &["None", "Always", "SameAsRequest"])),
            ("Cookie.ExpireDays", Rule::n("登录有效期（天）", 1.0, 365.0)),
            ("Cookie.SlidingExpiration", Rule::b("是否滑动续期")),
            ("DataProtection.KeyDirectory", Rule::s("DataProtection 密钥目录（生产必须持久化）", true)),
            ("Deployment.BundledNginx", Rule::b("是否由镜像内置 Nginx 反代")),
            ("OpenIddict.Issuer", Rule::u("OIDC 颁发者地址，不带路径", true)),
            ("OpenIddict.RequireHttps", Rule::b("是否强制 HTTPS（开启后 Issuer 必须为 https）")),
            ("OpenIddict.AccessToken.LifetimeHours", Rule::n("访问令牌有效期（小时）", 1.0, 720.0)),
            ("OpenIddict.AccessToken.DisableEncryption", Rule::b("是否禁用访问令牌加密")),
            ("OpenIddict.RefreshToken.LifetimeDays", Rule::n("刷新令牌有效期（天）", 1.0, 365.0)),
            ("OpenIddict.IdentityToken.LifetimeHours", Rule::n("身份令牌有效期（小时）", 1.0, 720.0)),
            ("OpenIddict.Endpoints.Authorize", Rule::s("授权端点路径", true)),
            ("OpenIddict.Endpoints.Token", Rule::s("令牌端点路径", true)),
            ("OpenIddict.Endpoints.UserInfo", Rule::s("UserInfo 端点路径", true)),
            ("OpenIddict.Endpoints.Introspect", Rule::s("内省端点路径", true)),
            ("OpenIddict.Endpoints.EndSession", Rule::s("登出端点路径", true)),
            ("OpenIddict.Grants.AuthorizationCode", Rule::b("启用授权码授权")),
            ("OpenIddict.Grants.RefreshToken", Rule::b("启用刷新令牌")),
            ("OpenIddict.Grants.ClientCredentials", Rule::b("启用客户端凭证")),
            ("OpenIddict.Scopes.openId", Rule::b("启用 openid scope")),
            ("OpenIddict.Scopes.profile", Rule::b("启用 profile scope")),
            ("OpenIddict.Scopes.email", Rule::b("启用 email scope")),
            ("OpenIddict.Scopes.roles", Rule::b("启用 roles scope")),
            ("OpenIddict.Scopes.offlineAccess", Rule::b("启用 offline_access scope")),
            ("OpenIddict.Certificates.Signing.Path", Rule::s("签名证书 PFX 路径（数据库托管签名时可为空）", false)),
            ("OpenIddict.Certificates.Signing.Password", Rule::s("签名证书 PFX 密码", false)),
            ("OpenIddict.Certificates.Encryption.Path", Rule::s("加密证书 PFX 路径（生产环境必需）", false)),
            ("OpenIddict.Certificates.Encryption.Password", Rule::s("加密证书 PFX 密码", false)),
            ("OpenIddict.SigningKeyEncryption.KeyFile", Rule::s("签名密钥加密 KEK 文件路径（数据库托管签名时必需）", false)),
            ("ExternalLogin.Facebook.AppId", Rule::s("Facebook AppId（留空关闭）", false)),
            ("ExternalLogin.Facebook.AppSecret", Rule::s("Facebook AppSecret", false)),
            ("ExternalLogin.Microsoft.ClientId", Rule::s("Microsoft ClientId（留空关闭）", false)),
            ("ExternalLogin.Microsoft.ClientSecret", Rule::s("Microsoft ClientSecret", false)),
            ("ExternalLogin.Github.ClientId", Rule::s("GitHub ClientId（留空关闭）", false)),
            ("ExternalLogin.Github.ClientSecret", Rule::s("GitHub ClientSecret", false)),
            ("Email.FromName", Rule::s("发件人显示名称", false)),
            ("Email.FromAddress", Rule::s("发件人邮箱（与 SMTP Host 同空或同配）", false)),
            ("Email.Smtp.Host", Rule::s("SMTP 服务器地址（与 FromAddress 同空或同配）", false)),
            ("Email.Smtp.Port", Rule::n("SMTP 端口（465 隐式 TLS / 587 STARTTLS / 25 明文）", 1.0, 65535.0)),
            ("Email.Smtp.Security", Rule::e("SMTP 加密方式", &["None", "StartTls", "SslOnConnect"])),
            ("Email.Smtp.Username", Rule::s("SMTP 用户名（无认证留空）", false)),
            ("Email.Smtp.Password", Rule::s("SMTP 密码（无认证留空）", false)),
            ("MailTheme.Register.Title", Rule::s("注册邮件标题", true)),
            ("MailTheme.Register.Context", Rule::ph("注册邮件正文（必须包含 %%CaptchaCode%%）", "%%CaptchaCode%%")),
            ("MailTheme.Bind.Title", Rule::s("绑定邮箱邮件标题", true)),
            ("MailTheme.Bind.Context", Rule::ph("绑定邮箱邮件正文（必须包含 %%CaptchaCode%%）", "%%CaptchaCode%%")),
            ("MailTheme.Change.Title", Rule::s("更换邮箱邮件标题", true)),
            ("MailTheme.Change.Context", Rule::ph("更换邮箱邮件正文（必须包含 %%CaptchaCode%%）", "%%CaptchaCode%%")),
            ("MailTheme.PasswordReset.Title", Rule::s("密码重置邮件标题", true)),
            ("MailTheme.PasswordReset.Context", Rule::ph("密码重置邮件正文（必须包含 %%CaptchaCode%%）", "%%CaptchaCode%%")),
            ("Logging.DefaultLevel", Rule::e("默认日志级别", log_levels)),
            ("Logging.MicrosoftAspNetCoreLevel", Rule::e("ASP.NET Core 框架日志级别", log_levels)),
            ("Logging.PylaiosLevel", Rule::e("Pylaios 日志级别", log_levels)),
            ("TokenCleanup.Enabled", Rule::b("是否定期清理过期 Token")),
            ("LoginRateLimit.MaxFailuresPerIp", Rule::n("单个 IP 触发封禁的失败次数", 1.0, 1000.0)),
            ("LoginRateLimit.BanDurationMinutes", {
                let mut r = Rule::arr("逐级封禁时长（分钟，-1 为永久）", "number");
                r.array_min = Some(1.0);
                r.allow_neg_one = true;
                r
            }),
            ("LoginRateLimit.CooldownDays", Rule::n("封禁冷却天数（0 为不冷却）", 0.0, 365.0)),
            ("AdminRateLimit.MaxFailuresFirstBan", Rule::n("管理 API 首次封禁失败次数", 1.0, 100.0)),
            ("AdminRateLimit.FirstBanDurationSeconds", Rule::n("管理 API 首次封禁时长（秒）", 1.0, 3600.0)),
            ("AdminRateLimit.MaxFailuresSecondBan", Rule::n("管理 API 二次封禁失败次数", 1.0, 1000.0)),
            ("AdminRateLimit.SecondBanDurationHours", Rule::n("管理 API 二次封禁时长（小时）", 1.0, 8760.0)),
            ("InviteCode.ServerPepper", Rule::s("邀请码 HMAC 密钥（生产必须配置）", true)),
            ("InviteCode.MaxFailuresPerIp", Rule::n("单 IP 邀请码失败次数上限", 1.0, 1000.0)),
            ("InviteCode.BanDurationHours", Rule::n("邀请码失败封禁时长（小时）", 1.0, 8760.0)),
            ("InviteCode.EmailCodeBanDurationHours", Rule::n("邮箱验证码失败封禁时长（小时）", 1.0, 8760.0)),
            ("InviteCode.UsernameCheckMaxPerHourPerIp", Rule::n("单 IP 每小时用户名检查次数上限", 1.0, 10000.0)),
            ("InviteCode.MaxRedemptions", Rule::n("单个邀请码最大核销次数", 1.0, 100000.0)),
            ("InviteCode.DefaultLifetimeHours", Rule::n("邀请码默认有效期（小时）", 1.0, 8760.0)),
            ("Seeds.DefaultAdmin.Email", Rule::s("初始 Admin 邮箱/登录名", false)),
            ("Seeds.DefaultAdmin.Password", Rule::s("初始 Admin 密码（留空由后端按策略生成）", false)),
            ("Seeds.DefaultAdmin.DisplayName", Rule::s("初始 Admin 显示名", false)),
            ("Seeds.DefaultUser.Email", Rule::s("初始 Normal 邮箱/登录名", false)),
            ("Seeds.DefaultUser.Password", Rule::s("初始 Normal 密码（留空由后端按策略生成）", false)),
            ("Seeds.DefaultUser.DisplayName", Rule::s("初始 Normal 显示名", false)),
            ("Seeds.DefaultMax.Email", Rule::s("初始 Max 邮箱/登录名", false)),
            ("Seeds.DefaultMax.Password", Rule::s("初始 Max 密码（留空由后端按策略生成）", false)),
            ("Seeds.DefaultMax.DisplayName", Rule::s("初始 Max 显示名", false)),
            ("UserToken.DefaultLifetimeDays", Rule::n("用户 Token 默认有效期（天，0 为永久，生产上限 90）", 0.0, 90.0)),
            ("ConfirmationRateLimit.MaxFailures", Rule::n("特殊功能二次验证失败次数上限", 1.0, 1000.0)),
            ("ConfirmationRateLimit.BanDurationHours", Rule::n("二次验证失败封禁时长（小时）", 1.0, 8760.0)),
            ("Mfa.RelyingPartyId", Rule::s("WebAuthn 依赖方 ID（通常为域名，必填）", true)),
            ("Mfa.RelyingPartyName", Rule::s("WebAuthn 依赖方显示名称", false)),
            ("Mfa.Origins", Rule::arr("WebAuthn 允许的 Origin 列表（必填，不带路径）", "url").req().no_path()),
            ("Mfa.ChallengeLifetimeMinutes", Rule::n("MFA 挑战有效期（分钟）", 1.0, 60.0)),
            ("Mfa.RequireForAdmin", Rule::b("Admin 及以上角色是否强制 MFA")),
            ("Mfa.RequireWebAuthnForMax", Rule::b("Max 角色是否强制使用 WebAuthn（需 HTTPS）")),
            ("Altcha.Enabled", Rule::b("是否启用 AltCHA 人机验证（PoW）")),
            ("Altcha.SecretKey", Rule::s("AltCHA HMAC 密钥（启用时必填，建议 32+ 字节随机串，可用环境变量 PYLAI_ALTCHA_SECRET 覆盖）", false)),
            ("Altcha.MaxNumber", Rule::n("AltCHA PoW 难度上限（越大计算越久，建议 50万~200万）", 1000.0, 10_000_000.0)),
            ("Altcha.ExpirySeconds", Rule::n("AltCHA Challenge 有效期（秒）", 30.0, 3600.0)),
        ]
    })
}

fn frontend_rule(rule: &Rule) -> Value {
    let mut m = Map::new();
    m.insert("kind".to_string(), json!(rule.kind));
    m.insert("desc".to_string(), json!(rule.desc));
    if !rule.enum_values.is_empty() {
        m.insert("enum".to_string(), json!(rule.enum_values));
    }
    if let Some(v) = rule.min {
        m.insert("min".to_string(), json!(v));
    }
    if let Some(v) = rule.max {
        m.insert("max".to_string(), json!(v));
    }
    if rule.required {
        m.insert("required".to_string(), json!(true));
    }
    if rule.no_path {
        m.insert("noPath".to_string(), json!(true));
    }
    if rule.allow_neg_one {
        m.insert("allowNegOne".to_string(), json!(true));
    }
    if rule.kind == "array" {
        m.insert("arrayKind".to_string(), json!(rule.array_kind));
    }
    if let Some(v) = rule.array_min {
        m.insert("arrayMin".to_string(), json!(v));
    }
    if let Some(v) = rule.array_max {
        m.insert("arrayMax".to_string(), json!(v));
    }
    if let Some(ph) = rule.require_placeholder {
        m.insert("requirePlaceholder".to_string(), json!(ph));
    }
    Value::Object(m)
}

fn url_no_path(value: &str) -> bool {
    let Some((_, rest)) = value.split_once("://") else {
        return false;
    };
    let path_part = rest.find('/').map(|idx| {
        let sub = &rest[idx..];
        sub.split('?')
            .next()
            .unwrap_or(sub)
            .split('#')
            .next()
            .unwrap_or(sub)
    });
    path_part.map(|p| p.is_empty() || p == "/").unwrap_or(true)
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        v.to_string()
    }
}

fn check_scalar(rule: &Rule, value: &Value) -> Vec<String> {
    match rule.kind {
        "boolean" => vec![],
        "number" => {
            let Some(v) = value.as_f64().filter(|f| f.is_finite()) else {
                return vec!["必须是有限数字（不能为 NaN / Infinity）".to_string()];
            };
            if rule.allow_neg_one && v == -1.0 {
                return vec![];
            }
            let mut errs = Vec::new();
            if let Some(lo) = rule.min
                && v < lo
            {
                errs.push(format!("不能小于 {}", fmt_num(lo)));
            }
            if let Some(hi) = rule.max
                && v > hi
            {
                errs.push(format!("不能大于 {}", fmt_num(hi)));
            }
            errs
        }
        "enum" => {
            let Some(s) = value.as_str() else {
                return vec![format!("必须是以下之一: {}", rule.enum_values.join(", "))];
            };
            if !rule.enum_values.contains(&s) {
                return vec![format!("必须是以下之一: {}", rule.enum_values.join(", "))];
            }
            vec![]
        }
        "url" | "ip" | "cidr" => {
            let Some(raw) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return vec![format!("{} 不能为空", rule.kind.to_uppercase())];
            };
            match rule.kind {
                "url" => {
                    if !is_valid_url(raw) {
                        vec!["不是合法 URL（应为 http(s)://host[:port]）".to_string()]
                    } else if rule.no_path && !url_no_path(raw) {
                        vec!["不允许包含路径（应为 http(s)://host[:port]）".to_string()]
                    } else {
                        vec![]
                    }
                }
                "ip" => {
                    if is_valid_ip(raw) {
                        vec![]
                    } else {
                        vec![format!("不是合法 IP: {raw}")]
                    }
                }
                _ => {
                    if is_valid_cidr(raw) {
                        vec![]
                    } else {
                        vec![format!("不是合法 CIDR: {raw}")]
                    }
                }
            }
        }
        "string" => {
            let Some(s) = value.as_str() else {
                return vec!["必须是字符串".to_string()];
            };
            if rule.required && s.trim().is_empty() {
                return vec!["不能为空".to_string()];
            }
            if let Some(ph) = rule.require_placeholder
                && !s.contains(ph)
            {
                return vec![format!("必须包含占位符 {ph}")];
            }
            vec![]
        }
        _ => vec![],
    }
}

fn check_array(rule: &Rule, value: &Value) -> Vec<String> {
    let Some(items) = value.as_array() else {
        return vec!["必须是列表".to_string()];
    };
    if rule.required && items.is_empty() {
        return vec!["不能为空".to_string()];
    }
    let mut errors = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let n = index + 1;
        match rule.array_kind {
            "url" => {
                if let Some(s) = item.as_str().filter(|s| is_valid_url(s)) {
                    if rule.no_path && !url_no_path(s) {
                        errors.push(format!("第 {n} 项不允许包含路径: {s}"));
                    }
                } else {
                    errors.push(format!("第 {n} 项不是合法 URL: {item}"));
                }
            }
            "ip" => {
                if !(item.as_str().map(is_valid_ip).unwrap_or(false)) {
                    errors.push(format!("第 {n} 项不是合法 IP: {item}"));
                }
            }
            "cidr" => {
                if !(item.as_str().map(is_valid_cidr).unwrap_or(false)) {
                    errors.push(format!("第 {n} 项不是合法 CIDR: {item}"));
                }
            }
            "number" => {
                let Some(v) = item.as_f64().filter(|f| f.is_finite()) else {
                    errors.push(format!("第 {n} 项不是有效数字: {item}"));
                    continue;
                };
                if rule.allow_neg_one && v == -1.0 {
                    continue;
                }
                if let Some(lo) = rule.array_min
                    && v < lo
                {
                    errors.push(format!("第 {n} 项不能小于 {}", fmt_num(lo)));
                }
                if let Some(hi) = rule.array_max
                    && v > hi
                {
                    errors.push(format!("第 {n} 项不能大于 {}", fmt_num(hi)));
                }
            }
            _ => {
                if !item.is_string() {
                    errors.push(format!("第 {n} 项必须是字符串"));
                }
            }
        }
    }
    errors
}

fn check_rule(rule: &Rule, value: &Value) -> Vec<String> {
    if rule.kind == "array" {
        check_array(rule, value)
    } else {
        check_scalar(rule, value)
    }
}

fn extract_conn_password(cs: &str) -> String {
    static RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"Password=([^;]+)").unwrap());
    RE.captures(cs)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .unwrap_or_default()
}

fn weak_secret_hit(value: &str) -> bool {
    WEAK_SECRETS.contains(&value.trim().to_lowercase().as_str())
}

pub fn validate_full_text(text: &str) -> Vec<(String, String, String)> {
    let parsed_toml: toml::Value = match text.parse() {
        Ok(v) => v,
        Err(e) => return vec![("".into(), "".into(), format!("配置不是合法 TOML: {e}"))],
    };
    let parsed = toml_to_json(parsed_toml);
    let rules = editor_rules();
    let find_rule =
        |path: &str| -> Option<&Rule> { rules.iter().find(|(k, _)| *k == path).map(|(_, r)| r) };

    let mut issues: Vec<(String, String, String)> = Vec::new();

    fn visit(
        path: &str,
        table: &Value,
        rules: &[(&'static str, Rule)],
        issues: &mut Vec<(String, String, String)>,
    ) {
        let Some(map) = table.as_object() else { return };
        for (key, value) in map {
            if value.is_object() {
                continue;
            }
            if let Some((_, rule)) = rules.iter().find(|(k, _)| *k == format!("{path}.{key}")) {
                for msg in check_rule(rule, value) {
                    issues.push((
                        path.to_string(),
                        key.clone(),
                        format!("[{path}].{key}：{msg}"),
                    ));
                }
            }
        }
        for (key, value) in map {
            if value.is_object() {
                let sub_path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                visit(&sub_path, value, rules, issues);
            }
        }
    }

    if let Some(root_map) = parsed.as_object() {
        for (key, value) in root_map {
            if value.is_object() {
                visit(key, value, rules, &mut issues);
            } else if let Some(rule) = find_rule(key) {
                for msg in check_rule(rule, value) {
                    issues.push((String::new(), key.clone(), format!("{key}：{msg}")));
                }
            }
        }
    }

    let g = |path: &str| -> Option<&Value> { nested_get(&parsed, path) };
    let str_g =
        |path: &str| -> String { g(path).and_then(|v| v.as_str()).unwrap_or("").to_string() };

    let smtp_host = str_g("Email.Smtp.Host");
    let from_address = str_g("Email.FromAddress");
    if smtp_host.trim().is_empty() != from_address.trim().is_empty() {
        issues.push(("Email".into(), "Email".into(), "[Email] 邮件服务未配置完整：Email.Smtp.Host 与 Email.FromAddress 必须同时配置或同时留空".into()));
    }

    let smtp_security = str_g("Email.Smtp.Security");
    let smtp_port = as_int(g("Email.Smtp.Port"), 587);
    if smtp_port == 465 && !smtp_security.eq_ignore_ascii_case("sslonconnect") {
        issues.push((
            "Email.Smtp".into(),
            "Security".into(),
            "[Email.Smtp].Security：端口 465 为隐式 TLS，必须使用 SslOnConnect".into(),
        ));
    }

    let allow_credentials = g("Cors.AllowCredentials")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let has_wildcard = match g("Cors.AllowedOrigins") {
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some("*")),
        Some(Value::String(s)) => s.contains('*'),
        _ => false,
    };
    if allow_credentials && has_wildcard {
        issues.push((
            "Cors".into(),
            "AllowedOrigins".into(),
            "[Cors].AllowedOrigins：AllowCredentials=true 时禁止使用通配符 *".into(),
        ));
    }

    let require_https = g("OpenIddict.RequireHttps")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let issuer = str_g("OpenIddict.Issuer");
    if require_https && !issuer.starts_with("https://") {
        issues.push((
            "OpenIddict".into(),
            "Issuer".into(),
            "[OpenIddict].Issuer：RequireHttps=true 时必须使用 https".into(),
        ));
    }

    for theme in ["Register", "Bind", "Change", "PasswordReset"] {
        match g(&format!("MailTheme.{theme}")) {
            Some(Value::Object(table)) => {
                if !table.contains_key("Context") {
                    issues.push((
                        format!("MailTheme.{theme}"),
                        "Context".to_string(),
                        format!("[MailTheme.{theme}].Context：不能为空（正文必须包含占位符 %%CaptchaCode%%）"),
                    ));
                }
            }
            _ => issues.push((
                "MailTheme".into(),
                theme.into(),
                format!("[MailTheme.{theme}] 段落缺失：必须配置邮件模板（正文须包含占位符 %%CaptchaCode%%）"),
            )),
        }
    }

    let db_connection = str_g("Database.ConnectionString");
    if weak_secret_hit(&extract_conn_password(&db_connection)) {
        issues.push((
            "Database".into(),
            "ConnectionString".into(),
            "[Database].ConnectionString：数据库密码为已知弱值，请使用随机强密码".into(),
        ));
    }
    let redis_password = str_g("Redis.Password");
    if !redis_password.is_empty() && weak_secret_hit(&redis_password) {
        issues.push((
            "Redis".into(),
            "Password".into(),
            "[Redis].Password：Redis 密码为已知弱值，请使用随机强密码".into(),
        ));
    }

    issues
}

// ============================================================================
// 业务逻辑（payload / 变更合成 / 保存）
// ============================================================================
fn config_payload() -> MResult<Value> {
    let path = config_file();
    if !path.is_file() {
        return Err(ManageError("配置文件不存在".to_string()));
    }
    let text = read_migrated_text(&path)
        .ok_or_else(|| ManageError(format!("配置文件读取失败: {}", path.display())))?;
    let parsed_toml: toml::Value = text
        .parse()
        .map_err(|e| ManageError(format!("配置解析失败: {e}")))?;
    let parsed = toml_to_json(parsed_toml);
    let rules = editor_rules();

    let mut sections: Vec<Value> = Vec::new();
    fn visit(path: &str, table: &Value, rules: &[(&'static str, Rule)], sections: &mut Vec<Value>) {
        let Some(map) = table.as_object() else { return };
        let mut entries = Vec::new();
        for (key, value) in map {
            if value.is_object() {
                continue;
            }
            let kind = editor_value_kind(value);
            let rule = rules
                .iter()
                .find(|(k, _)| *k == format!("{path}.{key}"))
                .map(|(_, r)| r);
            static SECRET_KEY_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
                Regex::new("(?i)Password|Secret|ConnectionString").unwrap()
            });
            let secret = SECRET_KEY_RE.is_match(key);
            entries.push(json!({
                "key": key,
                "type": kind,
                "value": value,
                "secret": secret,
                "desc": rule.map(|r| r.desc).unwrap_or(""),
                "rules": rule.map(frontend_rule).unwrap_or_else(|| json!({"kind": kind, "desc": ""})),
            }));
        }
        if !entries.is_empty() {
            sections.push(json!({"name": path, "entries": entries}));
        }
        for (key, value) in map {
            if value.is_object() {
                let sub = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                visit(&sub, value, rules, sections);
            }
        }
    }

    if let Some(root) = parsed.as_object() {
        for (key, value) in root {
            if value.is_object() {
                visit(key, value, rules, &mut sections);
            }
        }
    }

    Ok(json!({
        "path": path.to_string_lossy(),
        "sections": sections,
        "preview": mask_config_text(&text),
    }))
}

fn build_changes_text(changes: &Value) -> MResult<String> {
    let Some(arr) = changes.as_array() else {
        return Err(ManageError("没有需要提交的变更".to_string()));
    };
    if arr.is_empty() {
        return Err(ManageError("没有需要提交的变更".to_string()));
    }
    if arr.len() > 500 {
        return Err(ManageError("单次变更过多".to_string()));
    }

    let mut text = read_migrated_text(&config_file())
        .ok_or_else(|| ManageError("配置文件不存在".to_string()))?;
    static SEC_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_]+(\.[A-Za-z0-9_]+)*$").unwrap());
    static KEY_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_]+$").unwrap());

    for change in arr {
        if !change.is_object() {
            return Err(ManageError("变更格式非法".to_string()));
        }
        let section = change.get("section").and_then(|v| v.as_str()).unwrap_or("");
        let key = change.get("key").and_then(|v| v.as_str()).unwrap_or("");
        if !SEC_RE.is_match(section) {
            return Err(ManageError(format!("非法的配置段落: '{section}'")));
        }
        if !KEY_RE.is_match(key) {
            return Err(ManageError(format!("非法的配置键: '{key}'")));
        }
        let marker = format!("[{section}]");
        text = strip_multiline_value(&text, &marker, key);
        text = replace_toml_block_value(&text, &marker, key, &serialize_editor_value(change)?)?;
    }
    Ok(text)
}

fn authoritative_validate(project: &str) -> Vec<String> {
    let docker = DockerCompose::new(project.to_string());
    if !docker.service_running("backend") {
        return Vec::new();
    }
    match docker.exec_pylaios(
        &cmd(&["config", "validate", "--config", PYLAI_CONFIG_ARG]),
        false,
        Some(120),
        None,
        "backend",
    ) {
        Ok(r) if r.code == 0 => Vec::new(),
        Ok(r) => {
            let output = format!("{}{}", r.stdout, r.stderr);
            vec![if output.trim().is_empty() {
                "容器内 config validate 校验未通过".into()
            } else {
                output.trim().to_string()
            }]
        }
        Err(e) => vec![e.0],
    }
}

fn apply_changes(changes: &Value, project: &str) -> MResult<String> {
    if !config_file().is_file() {
        return Err(ManageError("配置文件不存在".to_string()));
    }
    let new_text = build_changes_text(changes)?;
    let issues = validate_full_text(&new_text);
    if !issues.is_empty() {
        let detail: Vec<&str> = issues.iter().take(10).map(|(_, _, m)| m.as_str()).collect();
        let more = if issues.len() > 10 {
            format!("（另有 {} 项）", issues.len() - 10)
        } else {
            String::new()
        };
        return Err(ManageError(format!(
            "配置校验未通过，已拒绝保存：\n{}{}",
            detail.join("\n"),
            more
        )));
    }

    let old_text = fs::read_to_string(config_file())?;
    atomic_write(&config_file(), &new_text, 0o600)?;
    let container_errors = authoritative_validate(project);
    if !container_errors.is_empty() {
        let _ = atomic_write(&config_file(), &old_text, 0o600);
        return Err(ManageError(format!(
            "容器内 config validate 校验未通过，已还原原配置：\n{}",
            container_errors.join("\n")
        )));
    }
    Ok(mask_config_text(&new_text))
}

// ============================================================================
// HTTP 服务
// ============================================================================
pub fn run_web_editor_blocking(docker: &DockerCompose, hint: &str) {
    let result = (|| -> MResult<()> {
        let listener =
            TcpListener::bind(("127.0.0.1", 0)).map_err(|e| ManageError(e.to_string()))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let password = generate_editor_password();
        let token = token_hex(16);
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&shutdown);
        let project = docker.project.clone();
        let pw_clone = password.clone();
        let token_clone = token.clone();

        let handle = thread::spawn(move || {
            while !stop_clone.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let token_c = token_clone.clone();
                        let pw_c = pw_clone.clone();
                        let proj_c = project.clone();
                        thread::spawn(move || {
                            let _ = handle_editor_conn(stream, &token_c, &pw_c, &proj_c);
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(100));
                    }
                    Err(_) => break,
                }
            }
        });

        out(format!("\n网页编辑器: http://127.0.0.1:{port}"));
        out(format!("临时密码: {password}"));
        out(if hint.is_empty() {
            "（按回车键关闭编辑器并返回上级菜单）"
        } else {
            hint
        });

        let mut buf = String::new();
        let _ = io::stdin().read_line(&mut buf);
        shutdown.store(true, Ordering::SeqCst);
        // 唤醒 accept 循环（若阻塞在 poll 前的 sleep 则最多等 100ms）
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        let _ = handle.join();
        out("网页编辑器已关闭。");
        Ok(())
    })();
    if let Err(e) = result {
        out(format!("! 网页编辑器异常: {e}"));
    }
}

fn handle_editor_conn(
    mut stream: TcpStream,
    token: &str,
    password: &str,
    project: &str,
) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("")
        .to_string();

    let mut auth_header = String::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("authorization") {
                auth_header = v.trim().to_string();
            } else if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }

    let authorized = constant_time_eq(
        auth_header.strip_prefix("Bearer ").unwrap_or("").as_bytes(),
        token.as_bytes(),
    ) && auth_header.starts_with("Bearer ");

    if method == "GET" {
        if path == "/" || path == "/index.html" {
            return send_response(
                &mut stream,
                200,
                "text/html; charset=utf-8",
                CONFIG_EDITOR_HTML.as_bytes(),
            );
        }
        if path == "/api/config" {
            if !authorized {
                return send_json(&mut stream, 401, &json!({"error": "未授权"}));
            }
            return match config_payload() {
                Ok(p) => send_json(&mut stream, 200, &p),
                Err(e) => send_json(&mut stream, 500, &json!({"error": e.0})),
            };
        }
        return send_json(&mut stream, 404, &json!({"error": "Not Found"}));
    }

    if method == "POST" {
        if content_length > (1 << 20) {
            return send_json(&mut stream, 400, &json!({"error": "请求体过大"}));
        }
        let mut raw = vec![0u8; content_length];
        if content_length > 0 && reader.read_exact(&mut raw).is_err() {
            return send_json(&mut stream, 400, &json!({"error": "读取请求体失败"}));
        }
        if content_length == 0 {
            raw = b"{}".to_vec();
        }
        let data: Value = match serde_json::from_slice(&raw) {
            Ok(Value::Object(m)) => Value::Object(m),
            Ok(_) => {
                return send_json(
                    &mut stream,
                    400,
                    &json!({"error": "请求体必须是 JSON 对象"}),
                );
            }
            Err(e) => {
                return send_json(
                    &mut stream,
                    400,
                    &json!({"error": format!("请求不是合法 JSON: {e}")}),
                );
            }
        };

        if path == "/api/auth" {
            let given = data.get("password").and_then(|v| v.as_str()).unwrap_or("");
            if constant_time_eq(given.as_bytes(), password.as_bytes()) {
                return send_json(&mut stream, 200, &json!({"token": token}));
            }
            thread::sleep(Duration::from_millis(500));
            return send_json(&mut stream, 401, &json!({"error": "临时密码错误"}));
        }

        if path == "/api/validate" {
            if !authorized {
                return send_json(&mut stream, 401, &json!({"error": "未授权"}));
            }
            let empty_arr = json!([]);
            let changes = data.get("changes").unwrap_or(&empty_arr);
            return match build_changes_text(changes) {
                Ok(new_text) => {
                    if let Err(e) = new_text.parse::<toml::Value>() {
                        return send_json(
                            &mut stream,
                            400,
                            &json!({"error": format!("变更后配置不是合法 TOML: {e}")}),
                        );
                    }
                    let issues = validate_full_text(&new_text);
                    let errors: Vec<Value> = issues
                        .into_iter()
                        .map(|(sec, key, message)| json!({"section": sec, "key": key, "message": message}))
                        .collect();
                    let ok = errors.is_empty();
                    send_json(&mut stream, 200, &json!({"ok": ok, "errors": errors}))
                }
                Err(e) => send_json(&mut stream, 400, &json!({"error": e.0})),
            };
        }

        if path == "/api/save" {
            if !authorized {
                return send_json(&mut stream, 401, &json!({"error": "未授权"}));
            }
            return match apply_changes(data.get("changes").unwrap_or(&json!([])), project) {
                Ok(preview) => send_json(
                    &mut stream,
                    200,
                    &json!({"ok": true, "preview": preview, "authoritative": true}),
                ),
                Err(e) => send_json(&mut stream, 400, &json!({"error": e.0})),
            };
        }

        return send_json(&mut stream, 404, &json!({"error": "Not Found"}));
    }

    send_json(&mut stream, 404, &json!({"error": "Not Found"}))
}

fn send_response(
    stream: &mut TcpStream,
    code: u16,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "OK",
    };
    write!(
        stream,
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

fn send_json(stream: &mut TcpStream, code: u16, payload: &Value) -> io::Result<()> {
    let body = serde_json::to_string(payload).unwrap_or_else(|_| "{}".into());
    send_response(
        stream,
        code,
        "application/json; charset=utf-8",
        body.as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_rules_cover_basics() {
        assert!(
            editor_rules().len() >= 105,
            "rules count {}",
            editor_rules().len()
        );
    }

    #[test]
    fn cross_key_validation() {
        let text = r#"
[Email]
FromAddress = "a@b.com"
[Email.Smtp]
Host = ""
"#;
        let issues = validate_full_text(text);
        assert!(
            issues
                .iter()
                .any(|(_, _, m)| m.contains("同时配置或同时留空"))
        );
    }
}
