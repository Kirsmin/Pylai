using MailKit.Net.Smtp;
using MailKit.Security;
using Microsoft.EntityFrameworkCore;
using StackExchange.Redis;

namespace Pylaios.Features.Health;

/// <summary>系统健康探针：PG / Redis / SMTP 三类检查，HealthController 与管理概览共用。</summary>
public interface ISystemHealthProbe
{
    Task<Dictionary<string, string>> CheckAsync(CancellationToken ct = default);
}

public class SystemHealthProbe : ISystemHealthProbe
{
    private readonly ApplicationDbContext _db;
    private readonly IConnectionMultiplexer _redis;
    private readonly MainConfig _config;
    private readonly ILogger<SystemHealthProbe> _logger;

    public SystemHealthProbe(
        ApplicationDbContext db,
        IConnectionMultiplexer redis,
        MainConfig config,
        ILogger<SystemHealthProbe> logger)
    {
        _db = db;
        _redis = redis;
        _config = config;
        _logger = logger;
    }

    public async Task<Dictionary<string, string>> CheckAsync(CancellationToken ct = default)
    {
        var checks = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);

        try
        {
            await _db.Database.ExecuteSqlRawAsync("SELECT 1", ct);
            checks["database"] = "ok";
        }
        catch (Exception ex)
        {
            checks["database"] = "error";
            _logger.LogWarning(ex, "健康检查：PostgreSQL 不可用");
        }

        try
        {
            await _redis.GetDatabase().PingAsync();
            checks["redis"] = "ok";
        }
        catch (Exception ex)
        {
            checks["redis"] = "error";
            _logger.LogWarning(ex, "健康检查：Redis 不可用");
        }

        if (string.IsNullOrWhiteSpace(_config.Email.Smtp.Host))
        {
            checks["smtp"] = "disabled";
        }
        else
        {
            try
            {
                using var client = new SmtpClient { Timeout = 5000 };
                await client.ConnectAsync(
                    _config.Email.Smtp.Host,
                    _config.Email.Smtp.Port,
                    ResolveSecurity(_config.Email.Smtp.Security), ct);

                if (!string.IsNullOrWhiteSpace(_config.Email.Smtp.Username))
                    await client.AuthenticateAsync(_config.Email.Smtp.Username, _config.Email.Smtp.Password, ct);

                await client.DisconnectAsync(true, ct);
                checks["smtp"] = "ok";
            }
            catch (Exception ex)
            {
                checks["smtp"] = "error";
                _logger.LogWarning(ex, "健康检查：SMTP 不可用");
            }
        }

        return checks;
    }

    private static SecureSocketOptions ResolveSecurity(string? security)
        => security?.Trim().ToLowerInvariant() switch
        {
            "none" => SecureSocketOptions.None,
            "starttls" => SecureSocketOptions.StartTls,
            "sslonconnect" => SecureSocketOptions.SslOnConnect,
            _ => throw new InvalidOperationException(
                $"无效 SMTP 加密方式: {security}（可用: None / StartTls / SslOnConnect）")
        };
}
