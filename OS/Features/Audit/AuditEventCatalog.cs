namespace Pylaios.Features.Audit;

/// <summary>审计事件类型目录：value/label/group 单一事实来源，AdminUI 下拉由后端下发，不允许前端手写。</summary>
public sealed record AuditEventTypeInfo(string Value, string Label, string Group);

public static class AuditEventCatalog
{
    public const string GroupAuth = "auth";
    public const string GroupRegistration = "registration";
    public const string GroupOAuth = "oauth";
    public const string GroupAdmin = "admin";

    public static readonly AuditEventTypeInfo[] All =
    [
        // 认证与账户
        new(AuthConstants.EventTypes.Login, "登录成功", GroupAuth),
        new(AuthConstants.EventTypes.LoginFailure, "登录失败", GroupAuth),
        new(AuthConstants.EventTypes.LoginLockedOut, "登录锁定", GroupAuth),
        new(AuthConstants.EventTypes.LoginIpBanned, "登录 IP 封禁", GroupAuth),
        new(AuthConstants.EventTypes.PasswordReset, "密码重置", GroupAuth),
        new(AuthConstants.EventTypes.ExternalLoginBound, "绑定外部登录", GroupAuth),
        new(AuthConstants.EventTypes.ExternalLoginSignedIn, "外部登录成功", GroupAuth),
        new(AuthConstants.EventTypes.ExternalLoginUnbound, "解绑外部登录", GroupAuth),
        new(AuthConstants.EventTypes.Logout, "退出登录", GroupAuth),
        new(AuthConstants.EventTypes.MfaStepUpSkipped, "跳过 MFA Step-up", GroupAuth),
        new(AuthConstants.EventTypes.MfaCredentialDeleted, "删除 MFA 凭据", GroupAuth),
        new(AuthConstants.EventTypes.MfaCredentialRenamed, "重命名 MFA 凭据", GroupAuth),

        // 注册与邀请码
        new(AuthConstants.EventTypes.RegisterStarted, "开始注册", GroupRegistration),
        new(AuthConstants.EventTypes.RegisterCompleted, "完成注册", GroupRegistration),
        new(AuthConstants.EventTypes.InviteCodeRedeemed, "邀请码兑换成功", GroupRegistration),
        new(AuthConstants.EventTypes.InviteCodeRedeemFailed, "邀请码兑换失败", GroupRegistration),
        new(AuthConstants.EventTypes.InviteCodeCreated, "创建邀请码", GroupRegistration),
        new(AuthConstants.EventTypes.InviteCodeUpdated, "更新邀请码", GroupRegistration),
        new(AuthConstants.EventTypes.InviteCodeDeleted, "删除邀请码", GroupRegistration),
        new(AuthConstants.EventTypes.InviteCodeRevoked, "撤销邀请码", GroupRegistration),
        new(AuthConstants.EventTypes.EmailVerificationSent, "发送邮箱验证", GroupRegistration),
        new(AuthConstants.EventTypes.EmailSendSuppressed, "邮箱发送抑制", GroupRegistration),
        new(AuthConstants.EventTypes.EmailSendFailed, "邮箱发送失败", GroupRegistration),
        new(AuthConstants.EventTypes.EmailVerificationFailed, "邮箱验证失败", GroupRegistration),
        new(AuthConstants.EventTypes.EmailVerificationSuccess, "邮箱验证成功", GroupRegistration),
        new(AuthConstants.EventTypes.EmailVerificationExpired, "邮箱验证过期", GroupRegistration),
        new(AuthConstants.EventTypes.EmailVerificationMaxAttempts, "邮箱验证次数超限", GroupRegistration),
        new(AuthConstants.EventTypes.EmailVerificationIpBanned, "邮箱验证 IP 封禁", GroupRegistration),
        new(AuthConstants.EventTypes.EmailChanged, "邮箱变更", GroupRegistration),
        new(AuthConstants.EventTypes.UserCreated, "创建用户", GroupRegistration),

        // OAuth2 / OIDC
        new(AuthConstants.EventTypes.ConsentApproved, "同意授权", GroupOAuth),
        new(AuthConstants.EventTypes.ConsentDenied, "拒绝授权", GroupOAuth),
        new(AuthConstants.EventTypes.AuthorizationRevoked, "授权撤销", GroupOAuth),
        new(AuthConstants.EventTypes.ClientCreated, "创建客户端", GroupOAuth),
        new(AuthConstants.EventTypes.ClientUpdated, "更新客户端", GroupOAuth),
        new(AuthConstants.EventTypes.ClientDeleted, "删除客户端", GroupOAuth),
        new(AuthConstants.EventTypes.ClientDisabled, "禁用客户端", GroupOAuth),
        new(AuthConstants.EventTypes.ClientEnabled, "启用客户端", GroupOAuth),
        new(AuthConstants.EventTypes.ClientLogoUpdated, "更新客户端 Logo", GroupOAuth),
        new(AuthConstants.EventTypes.ClientLogoDeleted, "删除客户端 Logo", GroupOAuth),
        new(AuthConstants.EventTypes.TokenIssued, "签发令牌", GroupOAuth),
        new(AuthConstants.EventTypes.TokenRefreshed, "刷新令牌", GroupOAuth),
        new(AuthConstants.EventTypes.ClientCredentialsToken, "客户端凭据令牌", GroupOAuth),
        new(AuthConstants.EventTypes.TokenRequest, "令牌请求", GroupOAuth),
        new(AuthConstants.EventTypes.Authorize, "授权请求", GroupOAuth),
        new(AuthConstants.EventTypes.AuthorizeRedirect, "授权跳转", GroupOAuth),
        new(AuthConstants.EventTypes.UserInfo, "用户信息请求", GroupOAuth),
        new(AuthConstants.EventTypes.Introspect, "令牌自省", GroupOAuth),
        new(AuthConstants.EventTypes.Revoke, "令牌撤销", GroupOAuth),
        new(AuthConstants.EventTypes.Discovery, "OIDC Discovery", GroupOAuth),

        // 管理与安全
        new(AuthConstants.EventTypes.UserTokenCreated, "创建用户令牌", GroupAdmin),
        new(AuthConstants.EventTypes.UserTokenRefreshed, "刷新用户令牌", GroupAdmin),
        new(AuthConstants.EventTypes.UserTokenRevoked, "撤销用户令牌", GroupAdmin),
        new(AuthConstants.EventTypes.UserTokenQueried, "查询用户令牌", GroupAdmin),
        new(AuthConstants.EventTypes.ConfirmationSucceeded, "敏感确认成功", GroupAdmin),
        new(AuthConstants.EventTypes.ConfirmationFailed, "敏感确认失败", GroupAdmin),
        new(AuthConstants.EventTypes.AdminUserUpdated, "管理员更新用户", GroupAdmin),
        new(AuthConstants.EventTypes.AdminUserDeleted, "管理员删除用户", GroupAdmin),
        new(AuthConstants.EventTypes.AdminUserHardDeleted, "管理员硬删除用户", GroupAdmin),
        new(AuthConstants.EventTypes.SessionsRevokedAll, "撤销全部会话", GroupAdmin),
        new(AuthConstants.EventTypes.AdminAuthFailed, "管理员认证失败", GroupAdmin),
        new(AuthConstants.EventTypes.AdminResetPassword, "管理员重置密码", GroupAdmin),
        new(AuthConstants.EventTypes.AdminIpUnbanned, "管理员解除封禁", GroupAdmin),
        new(AuthConstants.EventTypes.SettingsChanged, "系统设置变更", GroupAdmin),
        new(AuthConstants.EventTypes.AltchaFailure, "ALTCHA 验证失败", GroupAdmin),
        new(AuthConstants.EventTypes.CliCommand, "CLI 命令", GroupAdmin),
        new(AuthConstants.EventTypes.ApiCall, "API 调用", GroupAdmin),
    ];
}
