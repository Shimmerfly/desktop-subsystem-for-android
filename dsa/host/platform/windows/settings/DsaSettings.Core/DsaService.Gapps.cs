using System.Text.Json;

namespace Dsa.Settings.Core;

/// <summary>Google Play: the public GApps package the service downloads and installs on the
/// user's request.</summary>
public sealed partial class DsaService
{
    /// <summary>Google's terms, shown when the service does not name the page.</summary>
    public const string DefaultGappsTermsUrl = "https://policies.google.com/terms";

    /// <summary>Google's page for registering a device it has not certified, shown when the
    /// service does not name it.</summary>
    public const string DefaultGappsRegistrationUrl = "https://www.google.com/android/uncertified/";

    /// <summary>A web address the page may open: an https one, else <paramref name="fallback"/>,
    /// so nothing else dsa prints is handed to the shell.</summary>
    private static string WebAddress(JsonElement json, string name, string fallback) =>
        OptionalString(json, name) is { } url && url.StartsWith("https://", StringComparison.OrdinalIgnoreCase)
            ? url
            : fallback;

    /// <summary>Reads what <c>dsa gapps ... --json</c> prints. A field a service from before it
    /// existed does not print reads as empty.</summary>
    public static GappsInfo ReadGapps(JsonElement json)
    {
        GappsPackageInfo? package = null;
        if (json.TryGetProperty("package", out var p) && p.ValueKind == JsonValueKind.Object)
        {
            GappsServicesInfo? services = null;
            if (p.TryGetProperty("services", out var s) && s.ValueKind == JsonValueKind.Object)
            {
                services = new GappsServicesInfo(String(s, "version"), String(s, "android_version"), Int(s, "sdk"),
                    String(s, "file"), String(s, "source"), String(s, "md5"), String(s, "services_version"));
            }
            package = new GappsPackageInfo(String(p, "variant"), String(p, "version"), String(p, "android_version"),
                Int(p, "sdk"), String(p, "arch"), String(p, "file"), String(p, "source"), String(p, "md5"))
            {
                Services = services,
            };
        }
        GappsGuestInfo? android = null;
        if (json.TryGetProperty("android", out var a) && a.ValueKind == JsonValueKind.Object)
        {
            android = new GappsGuestInfo(Bool(a, "installed"), Bool(a, "active"), Int(a, "sdk"), String(a, "abi"),
                String(a, "abilist"), String(a, "device_id"));
        }
        return new GappsInfo(package, android, Bool(json, "restart_needed"),
            WebAddress(json, "terms_url", DefaultGappsTermsUrl),
            WebAddress(json, "registration_url", DefaultGappsRegistrationUrl))
        {
            ReinstallNeeded = Bool(json, "reinstall_needed"),
            ServicesUpdateNeeded = Bool(json, "services_update_needed"),
            BlockedBy = String(json, "blocked_by"),
        };
    }

    /// <summary>Whether Google Play is installed, and what the running Android has.</summary>
    public async Task<GappsInfo> GappsAsync() =>
        ReadGapps(await RunJsonAsync("gapps", "status").ConfigureAwait(true));

    /// <summary>Downloads the newest package for this Android and installs it, starting Android
    /// first when it is not running. It takes minutes: the package is a few hundred MB.</summary>
    public async Task<GappsInfo> InstallGappsAsync() =>
        ReadGapps(await RunJsonAsync("gapps", "install").ConfigureAwait(true));

    /// <summary>Removes Google Play; Android goes without it from its next start. It never starts
    /// Android, so it also works while Google's apps keep Android from starting.</summary>
    public async Task<GappsInfo> RemoveGappsAsync() =>
        ReadGapps(await RunJsonAsync("gapps", "remove").ConfigureAwait(true));
}

/// <summary>The GApps package the service installed, as it describes it.</summary>
public sealed record GappsPackageInfo(
    string Variant,
    string Version,
    string AndroidVersion,
    int Sdk,
    string Arch,
    string File,
    string Source,
    string Md5)
{
    /// <summary>The package of another Android version Google Play services were taken from,
    /// when they are not this package's own; absent when its own are used.</summary>
    public GappsServicesInfo? Services { get; init; }
}

/// <summary>The LiteGapps package of another Android version that Google Play services were
/// taken from: on Android 16, whose own package carries Play services that do not work there,
/// the one for Android 17.</summary>
public sealed record GappsServicesInfo(
    string Version,
    string AndroidVersion,
    int Sdk,
    string File,
    string Source,
    string Md5,
    string ServicesVersion);

/// <summary>What the running Android says of Google Play: whether the image is on the add-on
/// disk, whether this boot has it, and the ID Google's registration page asks for.</summary>
public sealed record GappsGuestInfo(
    bool Installed,
    bool Active,
    int Sdk,
    string Abi,
    string Abilist,
    string DeviceId);

/// <summary>Where Google Play stands for the user.</summary>
public sealed record GappsInfo(
    GappsPackageInfo? Package,
    GappsGuestInfo? Android,
    bool RestartNeeded,
    string TermsUrl,
    string RegistrationUrl)
{
    /// <summary>The package's image was made by an older DSA or is lost, so Android starts
    /// without Google's apps, and the service could not download the packages again to make it
    /// again (it tries again later). Installing Google Play does it at once.</summary>
    public bool ReinstallNeeded { get; init; }

    /// <summary>The package's own Google Play services are in use on an Android where they do
    /// not work, so Google sign-in fails until the image is made again: by an install, or by the
    /// service at Android's next start, which downloads the packages again since none is kept.</summary>
    public bool ServicesUpdateNeeded { get; init; }

    /// <summary>What stands in the way of installing Google Play: <c>microg</c> while microG is
    /// installed, since both take the same package names; empty when nothing does.</summary>
    public string BlockedBy { get; init; } = "";
}
