using Microsoft.EntityFrameworkCore;
using OpenIddict.Abstractions;

namespace Pylaios.Features.Database;

public static class DbBootstrap
{
    public static async Task BootstrapAsync(IServiceProvider serviceProvider, MainConfig config)
    {
        using var scope = serviceProvider.CreateScope();

        var scopeManager = scope.ServiceProvider.GetRequiredService<IOpenIddictScopeManager>();

        await MigrateLegacyScopesAsync(scope.ServiceProvider);
        await SeedScopesAsync(scopeManager, config);
    }

    /// <summary>把历史自造 scope 名（profile:basic / profile:mail / profile:role）原地替换为标准名，幂等。</summary>
    private static async Task MigrateLegacyScopesAsync(IServiceProvider serviceProvider)
    {
        var db = serviceProvider.GetRequiredService<ApplicationDbContext>();

        // OpenIddictApplications.Permissions 里的 scope 授权以 scp: 前缀存储，其余旧名互不为前缀，替换顺序无关。
        await db.Database.ExecuteSqlRawAsync("""
            UPDATE "OpenIddictApplications"
               SET "Permissions" = replace(replace(replace("Permissions",
                       'scp:profile:basic', 'scp:profile'),
                       'scp:profile:mail', 'scp:email'),
                       'scp:profile:role', 'scp:roles')
             WHERE "Permissions" LIKE '%scp:profile:%'
            """);

        await db.Database.ExecuteSqlRawAsync("""
            UPDATE "OpenIddictAuthorizations"
               SET "Scopes" = replace(replace(replace("Scopes",
                       'profile:basic', 'profile'),
                       'profile:mail', 'email'),
                       'profile:role', 'roles')
             WHERE "Scopes" LIKE '%profile:%'
            """);

        await db.Database.ExecuteSqlRawAsync("""
            DELETE FROM "OpenIddictScopes"
                  WHERE "Name" IN ('profile:basic', 'profile:mail', 'profile:role')
            """);
    }

    private static async Task SeedScopesAsync(IOpenIddictScopeManager scopeManager, MainConfig config)
    {
        var scopeDefs = new Dictionary<string, (string? displayName, string? description)>
        {
            [AuthConstants.Scopes.OpenId] = (null, null),
            [AuthConstants.Scopes.Profile] = ("个人资料", "用户名、显示名等基础信息"),
            [AuthConstants.Scopes.Email] = ("邮箱地址", "你的邮箱地址"),
            [AuthConstants.Scopes.Roles] = ("用户权限组", "当前账户所属用户权限组"),
            [AuthConstants.Scopes.OfflineAccess] = (null, null),
        };

        var enabledScopes = config.OpenIddict.Scopes.Enabled();

        foreach (var scopeName in enabledScopes)
        {
            if (scopeDefs.TryGetValue(scopeName, out var def))
            {
                await CreateScopeIfNotExists(scopeManager, scopeName, def.displayName, def.description);
            }
        }
    }

    private static async Task CreateScopeIfNotExists(
        IOpenIddictScopeManager scopeManager, string name, string? displayName, string? description)
    {
        if (await scopeManager.FindByNameAsync(name) is not null)
            return;

        await scopeManager.CreateAsync(new OpenIddictScopeDescriptor
        {
            Name = name,
            DisplayName = displayName,
            Description = description
        });
    }
}
