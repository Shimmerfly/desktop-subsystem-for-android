using System.Text.Json;

namespace Dsa.Settings.Core;

/// <summary>microG, which stands in for Google services, and the alternative stores, which
/// <c>dsa stores</c> downloads from each project's official site, checks and installs on the
/// user's request.</summary>
public sealed partial class DsaService
{
    /// <summary>The stores, as a service from before <c>dsa stores</c> would have listed them, so
    /// the section still shows its buttons when the service cannot say where they stand.</summary>
    public static readonly IReadOnlyList<AltStoreInfo> DefaultStores = new[]
    {
        new AltStoreInfo("microg", "microG", "com.google.android.gms", "https://microg.org/", false, "") { IsFoundation = true },
        new AltStoreInfo("onestore", "ONE store", "com.skt.skaf.A000Z00040", "https://m.onestore.co.kr/", false, ""),
        new AltStoreInfo("aurora", "Aurora Store", "com.aurora.store", "https://auroraoss.com/", false, ""),
        new AltStoreInfo("fdroid", "F-Droid", "org.fdroid.fdroid", "https://f-droid.org/", false, ""),
        new AltStoreInfo("epic", "Epic Games Store", "com.epicgames.portal", "https://store.epicgames.com/mobile/android", false, ""),
        new AltStoreInfo("appgallery", "AppGallery", "com.huawei.appmarket", "https://consumer.huawei.com/en/mobileservices/appgallery/", false, ""),
        new AltStoreInfo("taptap", "TapTap", "com.taptap.global", "https://www.taptap.io/", false, ""),
        new AltStoreInfo("qooapp", "QooApp", "com.qooapp.qoohelper", "https://www.qoo-app.com/", false, ""),
        new AltStoreInfo("apkpure", "APKPure", "com.apkpure.aegon", "https://apkpure.com/apkpure-app.html", false, ""),
        new AltStoreInfo("droidify", "Droid-ify", "com.looker.droidify", "https://github.com/Droid-ify/client", false, ""),
        new AltStoreInfo("neostore", "Neo Store", "com.machiav3lli.fdroid", "https://github.com/NeoApplications/Neo-Store", false, ""),
        new AltStoreInfo("obtainium", "Obtainium", "dev.imranr.obtainium", "https://obtainium.imranr.dev/", false, ""),
        new AltStoreInfo("accrescent", "Accrescent", "app.accrescent.client", "https://accrescent.app/", false, ""),
    };

    /// <summary>Reads what <c>dsa stores ... --json</c> prints: <c>stores</c>, each with its
    /// <c>id</c>, <c>role</c> (<c>foundation</c> for microG, which is no store), <c>name</c>,
    /// <c>package</c>, <c>homepage</c>, <c>installed</c>,
    /// <c>version</c> and <c>blocked_by</c> (what stands in the way of installing it:
    /// <c>google_play</c> for microG while Google Play is installed), and for microG
    /// <c>restart_needed</c>, <c>user_app</c> and <c>updated_unix_ms</c>.</summary>
    public static IReadOnlyList<AltStoreInfo> ReadStores(JsonElement json)
    {
        if (!json.TryGetProperty("stores", out var stores) || stores.ValueKind != JsonValueKind.Array)
        {
            return DefaultStores;
        }
        return stores.EnumerateArray()
            .Where(s => s.ValueKind == JsonValueKind.Object)
            .Select(s => new AltStoreInfo(String(s, "id"), String(s, "name"), String(s, "package"),
                WebAddress(s, "homepage", ""), Bool(s, "installed"), String(s, "version"))
            {
                BlockedBy = String(s, "blocked_by"),
                IsFoundation = String(s, "role") == "foundation",
                RestartNeeded = Bool(s, "restart_needed"),
                UserApp = Bool(s, "user_app"),
                UpdatedUnixMs = Long(s, "updated_unix_ms"),
            })
            .Where(s => s.Id.Length > 0)
            .ToList();
    }

    /// <summary>Whether each store is installed in the user's Android.</summary>
    public async Task<IReadOnlyList<AltStoreInfo>> StoresAsync() =>
        ReadStores(await RunJsonAsync("stores", "status").ConfigureAwait(true));

    /// <summary>Downloads the store's newest APK from its official site, checks its package and
    /// signer, and installs it, starting Android first when it is not running.</summary>
    public async Task<IReadOnlyList<AltStoreInfo>> InstallStoreAsync(string id) =>
        ReadStores(await RunJsonAsync("stores", "install", id).ConfigureAwait(true));

    /// <summary>Takes microG out of the system, from the next start of Android. A store is an app and
    /// is removed as one.</summary>
    public async Task<IReadOnlyList<AltStoreInfo>> RemoveMicrogAsync() =>
        ReadStores(await RunJsonAsync("stores", "remove", "microg").ConfigureAwait(true));

    /// <summary>Opens the installed store in a window of its own.</summary>
    public async Task OpenStoreAsync(string package)
    {
        var result = await _cli.RunAsync(new[] { "launch", package }).ConfigureAwait(true);
        if (result.ExitCode != 0)
        {
            var detail = result.Error.StartsWith("dsa: ", StringComparison.Ordinal)
                ? result.Error["dsa: ".Length..]
                : result.Error;
            throw new DsaException(Problem.Refused, detail.Length > 0 ? detail : $"dsa ended with code {result.ExitCode}");
        }
    }
}

/// <summary>One alternative store, as <c>dsa stores</c> describes it.</summary>
public sealed record AltStoreInfo(
    string Id,
    string Name,
    string Package,
    string Homepage,
    bool Installed,
    string Version)
{
    /// <summary>What stands in the way of installing it: <c>google_play</c> for microG while
    /// Google Play is installed, since both take the same package names; empty when
    /// nothing does.</summary>
    public string BlockedBy { get; init; } = "";

    /// <summary>It is no store but what apps are built on (microG), and is shown apart.</summary>
    public bool IsFoundation { get; init; }

    /// <summary>microG was installed or removed, and Android's next start applies it: it is a part
    /// of the system, as Google Play is.</summary>
    public bool RestartNeeded { get; init; }

    /// <summary>microG is an app of the user's, as a DSA from before installed it. Installing it
    /// makes it a part of the system and keeps its data.</summary>
    public bool UserApp { get; init; }

    /// <summary>When microG was last installed or updated, in milliseconds since the Unix epoch; 0
    /// for a store, and where that is not known.</summary>
    public long UpdatedUnixMs { get; init; }
}
