using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;
using Microsoft.EntityFrameworkCore;

namespace Pylaios.Features.Admin;

[ApiController]
[Route("api/admin")]
[Authorize(Policy = AuthConstants.Policies.MaxApi)]
public class AdminOverviewController : ControllerBase
{
    private readonly ApplicationDbContext _context;
    private readonly ISystemHealthProbe _healthProbe;
    private readonly IConfirmationRateLimitService _confirmationRateLimit;
    private readonly MainConfig _config;

    public AdminOverviewController(
        ApplicationDbContext context,
        ISystemHealthProbe healthProbe,
        IConfirmationRateLimitService confirmationRateLimit,
        MainConfig config)
    {
        _context = context;
        _healthProbe = healthProbe;
        _confirmationRateLimit = confirmationRateLimit;
        _config = config;
    }

    [HttpGet("overview")]
    public async Task<IActionResult> Overview(CancellationToken ct)
    {
        var checks = await _healthProbe.CheckAsync(ct);

        // 需要关注：当前活跃封禁总数（含账号级 confirm 封禁）
        var now = DateTimeOffset.UtcNow;
        var activeBans = await _context.Set<LoginFailure>().CountAsync(f => f.BanId != null && (f.BanExpiresAt == null || f.BanExpiresAt > now), ct)
            + await _context.Set<InviteCodeFailure>().CountAsync(f => f.BanId != null && (f.BanExpiresAt == null || f.BanExpiresAt > now), ct)
            + await _context.Set<EmailVerificationBlock>().CountAsync(f => f.BanId != null && (f.BanExpiresAt == null || f.BanExpiresAt > now), ct)
            + await _context.Set<AdminAuthFailure>().CountAsync(f => f.BanId != null && (f.BanExpiresAt == null || f.BanExpiresAt > now), ct)
            + (await _confirmationRateLimit.GetActiveBansAsync()).Count;

        // 最近 24h 登录失败次数
        var since = now.AddHours(-24);
        var loginFailures24h = await _context.AuditLogs.CountAsync(
            l => l.EventType == AuthConstants.EventTypes.LoginFailure && l.Timestamp >= since, ct);
        var loginSuccesses24h = await _context.AuditLogs.CountAsync(
            l => l.EventType == AuthConstants.EventTypes.Login && l.Timestamp >= since, ct);

        // 最近 7 天（含当天，UTC 日）登录趋势：先按事件拉取再按日内存分组，避免数据库方言差异
        var trendSince = new DateTimeOffset(now.AddDays(-6).Date, TimeSpan.Zero);
        var loginRows = await _context.AuditLogs.AsNoTracking()
            .Where(l => l.Timestamp >= trendSince &&
                (l.EventType == AuthConstants.EventTypes.Login || l.EventType == AuthConstants.EventTypes.LoginFailure))
            .Select(l => new { l.EventType, l.Timestamp })
            .ToListAsync(ct);
        var loginTrend = Enumerable.Range(0, 7)
            .Select(offset => trendSince.AddDays(offset).ToString("yyyy-MM-dd"))
            .Select(date => new AdminOverviewLoginTrendPoint
            {
                Date = date,
                Successes = loginRows.Count(r => r.EventType == AuthConstants.EventTypes.Login && r.Timestamp.ToString("yyyy-MM-dd") == date),
                Failures = loginRows.Count(r => r.EventType == AuthConstants.EventTypes.LoginFailure && r.Timestamp.ToString("yyyy-MM-dd") == date)
            })
            .ToList();

        // 当前账户 MFA 提醒
        var user = await this.GetCurrentUserAsync(_context);
        var mfaConfigured = false;
        if (user is not null)
        {
            var settings = await _context.UserMfaSettings.AsNoTracking().FirstOrDefaultAsync(x => x.UserUid == user.Uid, ct);
            var totpEnabled = settings?.TotpEnabled == true && !string.IsNullOrWhiteSpace(settings.EncryptedTotpSecret);
            var passkeys = await _context.WebAuthnCredentials.CountAsync(x => x.UserUid == user.Uid, ct);
            mfaConfigured = totpEnabled || passkeys > 0;
        }

        var usersCount = await _context.Users.CountAsync(u => u.Status != UserStatus.Deleted, ct);
        var inviteCodesCount = await _context.InviteCodes.CountAsync(ct);
        var clientsCount = await _context.Set<OpenIddict.EntityFrameworkCore.Models.OpenIddictEntityFrameworkCoreApplication>().CountAsync(ct);

        var recentEvents = await _context.AuditLogs.AsNoTracking()
            .OrderByDescending(l => l.Timestamp)
            .Take(8)
            .Select(l => new AdminAuditLogItem
            {
                Id = l.Id,
                EventType = l.EventType,
                UserId = l.UserId,
                UserEmail = l.UserEmail,
                Endpoint = l.Endpoint,
                Method = l.Method,
                IpAddress = l.IpAddress,
                Success = l.Success,
                Timestamp = l.Timestamp.ToString("yyyy-MM-dd HH:mm:ss UTC"),
                Details = l.Details
            })
            .ToListAsync(ct);

        return Ok(new AdminOverviewResponse
        {
            Success = true,
            System = new AdminOverviewSystem { Database = checks["database"], Redis = checks["redis"], Smtp = checks["smtp"] },
            Attention = new AdminOverviewAttention
            {
                ActiveBans = activeBans,
                LoginFailures24h = loginFailures24h,
                MfaConfigured = mfaConfigured
            },
            Counts = new AdminOverviewCounts
            {
                Users = usersCount,
                InviteCodes = inviteCodesCount,
                Clients = clientsCount
            },
            LoginSuccesses24h = loginSuccesses24h,
            LoginTrend = loginTrend,
            RecentEvents = recentEvents,
            QuickActions = BuildQuickActions(user?.Group)
        });
    }

    private static List<AdminQuickAction> BuildQuickActions(string? group)
    {
        var actions = new List<AdminQuickAction>
        {
            new() { Key = "users", Label = "用户管理", Route = "/users" },
            new() { Key = "security", Label = "账户安全", Route = "/security" }
        };
        if (group == AuthConstants.Roles.Max)
        {
            actions.AddRange(
            [
                new AdminQuickAction { Key = "inviteCodes", Label = "邀请码", Route = "/invite-codes" },
                new AdminQuickAction { Key = "clients", Label = "OAuth 应用", Route = "/clients" },
                new AdminQuickAction { Key = "bans", Label = "封禁管理", Route = "/bans" },
                new AdminQuickAction { Key = "auditLogs", Label = "审计日志", Route = "/audit-logs" }
            ]);
        }
        return actions;
    }
}
