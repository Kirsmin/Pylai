using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;

namespace Pylaios.Features.Health;

[ApiController]
[Route("health")]
[AllowAnonymous]
public class HealthController : ControllerBase
{
    private readonly ISystemHealthProbe _probe;

    public HealthController(ISystemHealthProbe probe)
    {
        _probe = probe;
    }

    [HttpGet("live")]
    public IActionResult Live()
        => Ok(new { status = "alive", timestamp = DateTimeOffset.UtcNow });

    [HttpGet("ready")]
    [HttpGet("")]
    public async Task<IActionResult> Ready(CancellationToken ct)
    {
        var checks = await _probe.CheckAsync(ct);
        var hardHealthy = checks["database"] == "ok" && checks["redis"] == "ok";
        var smtpDegraded = checks["smtp"] == "error";
        var status = !hardHealthy ? "unhealthy" : smtpDegraded ? "degraded" : "healthy";
        var body = new { status, timestamp = DateTimeOffset.UtcNow, checks };

        return hardHealthy ? Ok(body) : StatusCode(StatusCodes.Status503ServiceUnavailable, body);
    }
}
