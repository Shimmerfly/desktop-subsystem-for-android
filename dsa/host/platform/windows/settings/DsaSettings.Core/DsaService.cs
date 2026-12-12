using System.Text.Json;
using System.Text.RegularExpressions;

namespace Dsa.Settings.Core;

/// <summary>Asks the DSA service, through the dsa command, for what the pages show, and
/// changes the settings through it. Every change goes through the service; the app writes no
/// settings file of its own.</summary>
public sealed partial class DsaService
{
    private readonly IDsaCli _cli;

    public DsaService(IDsaCli cli)
    {
        _cli = cli;
    }

    private async Task<JsonElement> RunJsonAsync(params string[] args)
    {
        var all = new List<string>(args) { "--json" };
        var result = await _cli.RunAsync(all).ConfigureAwait(true);
        if (result.ExitCode != 0)
        {
            var detail = result.Error.StartsWith("dsa: ", StringComparison.Ordinal)
                ? result.Error["dsa: ".Length..]
                : result.Error;
            var problem = detail.Contains("cannot reach the DSA service", StringComparison.Ordinal)
                ? Problem.ServiceUnreachable
                : Problem.Refused;
            throw new DsaException(problem, detail.Length > 0 ? detail : $"dsa ended with code {result.ExitCode}");
        }
        try
        {
            using var document = JsonDocument.Parse(result.Output);
            return document.RootElement.Clone();
        }
        catch (JsonException e)
        {
            throw new DsaException(Problem.Unreadable, $"dsa printed something other than JSON: {e.Message}");
        }
    }

    private static string? OptionalString(JsonElement element, string name) =>
        element.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String
            ? value.GetString()
            : null;

    private static string String(JsonElement element, string name) => OptionalString(element, name) ?? "";

    private static bool Bool(JsonElement element, string name) =>
        element.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.True;

    /// <summary>The switch <paramref name="name"/>, or <paramref name="missing"/> when a service
    /// from before it existed does not report it.</summary>
    private static bool Bool(JsonElement element, string name, bool missing) =>
        element.TryGetProperty(name, out var value)
            ? value.ValueKind == JsonValueKind.True
            : missing;

    private static ulong Number(JsonElement element, string name) =>
        element.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.Number
            ? value.GetUInt64()
            : 0;

    public static SessionState ParseState(string? state) => state switch
    {
        "Stopped" => SessionState.Stopped,
        "Starting" => SessionState.Starting,
        "Active" => SessionState.Active,
        "Dozing" => SessionState.Dozing,
        "Frozen" => SessionState.Frozen,
        "Stopping" => SessionState.Stopping,
        "Stalled" => SessionState.Stalled,
        _ => SessionState.Unknown,
    };

    /// <summary>The status in <c>dsa status --json</c>'s shape, which each line of
    /// <c>dsa status --watch</c> has too.</summary>
    public static StatusInfo ReadStatus(JsonElement json) => new(
        ParseState(OptionalString(json, "state")),
        OptionalString(json, "last_reason"),
        OptionalString(json, "update_notice"),
        OptionalString(json, "problem"),
        json.TryGetProperty("program_update", out var update) && update.ValueKind == JsonValueKind.Object
            ? ReadProgramUpdate(update)
            : null,
        ParseStartButton(OptionalString(json, "start_button")),
        OptionalStrings(json, "virtualization_causes"),
        OptionalStrings(json, "virtualization_fixes"));

    /// <summary>The array of strings <paramref name="name"/>, or null when it is missing or
    /// null.</summary>
    private static IReadOnlyList<string>? OptionalStrings(JsonElement element, string name) =>
        element.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.Array
            ? value.EnumerateArray()
                .Where(item => item.ValueKind == JsonValueKind.String)
                .Select(item => item.GetString()!)
                .ToList()
            : null;

    /// <summary>The button a <c>start_button</c> name stands for. A missing or unknown name is
    /// none, and the button stays locked.</summary>
    public static StartButtonKind ParseStartButton(string? name) => name switch
    {
        "start" => StartButtonKind.Start,
        "restart" => StartButtonKind.Restart,
        "starting" => StartButtonKind.Starting,
        "restarting" => StartButtonKind.Restarting,
        "stopping" => StartButtonKind.Stopping,
        _ => StartButtonKind.None,
    };

    /// <summary>The phase a name of <c>dsa status --json</c> stands for. An unknown name, as
    /// a newer service may give, is none.</summary>
    public static ProgramUpdatePhase ReadProgramUpdatePhase(string? name) => name switch
    {
        "downloading" => ProgramUpdatePhase.Downloading,
        "stopping_android" => ProgramUpdatePhase.StoppingAndroid,
        "installing" => ProgramUpdatePhase.Installing,
        "restarting" => ProgramUpdatePhase.Restarting,
        "applied" => ProgramUpdatePhase.Applied,
        "failed" => ProgramUpdatePhase.Failed,
        _ => ProgramUpdatePhase.None,
    };

    private static ProgramUpdateProgress? ReadProgramUpdate(JsonElement json) =>
        ReadProgramUpdatePhase(OptionalString(json, "phase")) is var phase and not ProgramUpdatePhase.None
            ? new ProgramUpdateProgress(phase, String(json, "version"))
            : null;

    public async Task<StatusInfo> StatusAsync() => ReadStatus(await RunJsonAsync("status").ConfigureAwait(true));

    /// <summary>The status from a running service only. While setup has stopped the service
    /// this fails rather than start the old service again under setup.</summary>
    public async Task<StatusInfo> RunningStatusAsync() =>
        ReadStatus(await RunJsonAsync("status", "--no-start").ConfigureAwait(true));

    /// <summary>Starts Android and waits until it has started or failed.</summary>
    public async Task<StatusInfo> StartAsync() =>
        ReadStatus(await RunJsonAsync("start", "--wait", "--timeout", "360").ConfigureAwait(true));

    /// <summary>Restarts Android, as <c>dsa android restart</c> does, and waits until it runs
    /// again: into a downloaded image if one waits, and otherwise by stopping and starting it.
    /// Its app windows close.</summary>
    public async Task<StatusInfo> RestartAsync() =>
        ReadStatus(await RunJsonAsync("android", "restart", "--wait", "--timeout", "360").ConfigureAwait(true));

    /// <summary>Stops Android and waits until it has stopped.</summary>
    public async Task<StatusInfo> StopAsync() =>
        ReadStatus(await RunJsonAsync("stop", "--wait", "--timeout", "120").ConfigureAwait(true));

    private static SettingsInfo ReadSettings(JsonElement json) => new(
        String(json, "render_gpu"),
        Bool(json, "freeze"),
        Bool(json, "program_updates"),
        Bool(json, "image_updates"),
        Bool(json, "program_updates_available"),
        Bool(json, "image_updates_available"),
        String(json, "version"),
        OptionalString(json, "log_dir"),
        Bool(json, "clipboard", missing: true),
        Bool(json, "links_in_android"),
        OptionalString(json, "android_version"),
        Bool(json, "developer_mode"),
        Int(json, "adb_port") is > 0 and var port ? port : SettingsInfo.DefaultAdbPort,
        Bool(json, "input_trace"),
        Bool(json, "resize_trace"),
        Int(json, "memory_limit_mb"),
        Bool(json, "arm_translation", missing: true),
        Bool(json, "stop_without_asking"),
        Bool(json, "advanced_networking"),
        json.TryGetProperty("network", out var network) && network.ValueKind == JsonValueKind.Object
            ? ReadNetwork(network)
            : null,
        Bool(json, "file_sharing", missing: true),
        json.TryGetProperty("shared_folders", out var shared) && shared.ValueKind == JsonValueKind.Array
            ? Strings(json, "shared_folders")
            : null,
        Bool(json, "adb_auto_connect", missing: true),
        ReadAdbAutoConnectState(OptionalString(json, "adb_auto_connect_state")),
        Bool(json, "prerelease_updates"),
        Bool(json, "update_channel_available"),
        Bool(json, "touch_gestures_off", missing: true),
        ReadTouchGesturesState(OptionalString(json, "touch_gestures_state")),
        OptionalString(json, "touch_gestures_problem") is { Length: > 0 } problem ? problem : null,
        Bool(json, "root_elevation"),
        Bool(json, "image_auto_restart", missing: true),
        Bool(json, "host_certificates", missing: true),
        ReadImportedCertificates(json),
        FullScreenPlaces.Parse(OptionalString(json, "app_fullscreen"), FullScreenPlace.Screen),
        FullScreenPlaces.Parse(OptionalString(json, "app_immersive"), FullScreenPlace.Window),
        OptionalString(json, "vulkan_driver") is { Length: > 0 } vulkan ? vulkan : "auto",
        ReadGraphicsState(OptionalString(json, "graphics_state")),
        OptionalString(json, "graphics_detail") is { Length: > 0 } detail ? detail : null,
        Bool(json, "app_top_edge_reveal"),
        OptionalString(json, "root_approval") is { Length: > 0 } approval ? approval : "admin",
        OptionalString(json, "install_policy") is { Length: > 0 } install ? install : "open",
        Strings(json, "install_allowlist"),
        Strings(json, "managed"),
        Bool(json, "alternative_stores_allowed", missing: true),
        Bool(json, "google_play_allowed", missing: true));

    /// <summary>The graphics state a name stands for. An empty or unknown name, as an older
    /// service gives, is unknown.</summary>
    public static GraphicsState ReadGraphicsState(string? name) => name switch
    {
        "native" => GraphicsState.Native,
        "dozen" => GraphicsState.Dozen,
        "dozen-cpu" => GraphicsState.DozenCpu,
        "unavailable" => GraphicsState.Unavailable,
        _ => GraphicsState.Unknown,
    };

    /// <summary>Which Vulkan implementation the renderer uses: <c>auto</c>, <c>native</c> or
    /// <c>dozen</c>. It applies when the window manager starts again.</summary>
    public Task<SettingsInfo> SetVulkanDriverAsync(string value) => SetAsync("vulkan-driver", value);

    /// <summary>The root certificates a user or an administrator added to this computer, as the
    /// settings list them. An older service lists none.</summary>
    private static IReadOnlyList<ImportedCertificate> ReadImportedCertificates(JsonElement json) =>
        json.TryGetProperty("imported_certificates", out var list) && list.ValueKind == JsonValueKind.Array
            ? list.EnumerateArray()
                .Where(item => item.ValueKind == JsonValueKind.Object)
                .Select(item => new ImportedCertificate(
                    String(item, "subject"),
                    String(item, "issuer"),
                    String(item, "source"),
                    String(item, "location"),
                    String(item, "sha256"),
                    Long(item, "not_after")))
                .ToList()
            : Array.Empty<ImportedCertificate>();

    /// <summary>The touch gestures state a name stands for. An empty or unknown name, as an
    /// older service gives, is unknown.</summary>
    public static TouchGesturesState ReadTouchGesturesState(string? name) => name switch
    {
        "unsupported" => TouchGesturesState.Unsupported,
        "available" => TouchGesturesState.Available,
        "failed" => TouchGesturesState.Failed,
        _ => TouchGesturesState.Unknown,
    };

    /// <summary>The auto-connect state a name stands for. An empty or unknown name, as an older
    /// service gives, is off.</summary>
    public static AdbAutoConnectState ReadAdbAutoConnectState(string? name) => name switch
    {
        "waiting-for-server" => AdbAutoConnectState.WaitingForServer,
        "waiting-for-android" => AdbAutoConnectState.WaitingForAndroid,
        "attached" => AdbAutoConnectState.Attached,
        "detached" => AdbAutoConnectState.Detached,
        _ => AdbAutoConnectState.Off,
    };

    private static IReadOnlyList<string> Strings(JsonElement element, string name) =>
        element.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.Array
            ? value.EnumerateArray()
                .Where(item => item.ValueKind == JsonValueKind.String)
                .Select(item => item.GetString() ?? "")
                .ToList()
            : Array.Empty<string>();

    /// <summary>The network as <c>dsa network --json</c> and the settings print it.</summary>
    public static NetworkInfo ReadNetwork(JsonElement json) => new(
        OptionalString(json, "mode") switch
        {
            "nat" => NetworkMode.Nat,
            "advanced" => NetworkMode.Advanced,
            "off" => NetworkMode.Off,
            _ => NetworkMode.Unknown,
        },
        Strings(json, "addresses"),
        Strings(json, "dns_servers"),
        String(json, "gateway"),
        OptionalString(json, "problem") is { Length: > 0 } problem ? problem : null,
        OptionalString(json, "dns_resolver") switch
        {
            "host" => DnsResolver.Host,
            "network" => DnsResolver.Network,
            _ => DnsResolver.Unknown,
        });

    /// <summary>Android's network as it stands now.</summary>
    public async Task<NetworkInfo> NetworkAsync() =>
        ReadNetwork(await RunJsonAsync("network").ConfigureAwait(true));

    /// <summary>Puts Android on this computer's network, or back behind NAT, from its next
    /// start.</summary>
    public Task<SettingsInfo> SetAdvancedNetworkingAsync(bool on) =>
        SetAsync("advanced-networking", on ? "on" : "off");

    /// <summary>Whether Android trusts the root certificates a user or an administrator added to
    /// this computer. It applies at once.</summary>
    public Task<SettingsInfo> SetHostCertificatesAsync(bool on) =>
        SetAsync("host-certificates", on ? "on" : "off");

    public async Task<SettingsInfo> SettingsAsync() =>
        ReadSettings(await RunJsonAsync("settings").ConfigureAwait(true));

    private async Task<SettingsInfo> SetAsync(string name, string value) =>
        ReadSettings(await RunJsonAsync("settings", "set", name, value).ConfigureAwait(true));

    public Task<SettingsInfo> SetRenderGpuAsync(string value) => SetAsync("render-gpu", value);

    public Task<SettingsInfo> SetFreezeAsync(bool on) => SetAsync("freeze", on ? "on" : "off");

    public Task<SettingsInfo> SetLinksInAndroidAsync(bool on) => SetAsync("links-in-android", on ? "on" : "off");

    public Task<SettingsInfo> SetClipboardAsync(bool on) => SetAsync("clipboard", on ? "on" : "off");

    public Task<SettingsInfo> SetDeveloperModeAsync(bool on) => SetAsync("developer-mode", on ? "on" : "off");

    /// <summary>Whether developer mode's port is attached to this computer's adb server by
    /// itself.</summary>
    public Task<SettingsInfo> SetAdbAutoConnectAsync(bool on) => SetAsync("adb-auto-connect", on ? "on" : "off");

    /// <summary>Whether Windows' three- and four-finger touch gestures are off while a DSA app
    /// window is in front.</summary>
    public Task<SettingsInfo> SetTouchGesturesOffAsync(bool on) => SetAsync("touch-gestures-off", on ? "on" : "off");

    /// <summary>Where every app without its own choice shows a clear full screen request.</summary>
    public Task<SettingsInfo> SetAppFullScreenAsync(FullScreenPlace place) =>
        SetAsync("app-fullscreen", FullScreenPlaces.Code(place));

    /// <summary>Where every app without its own choice shows its bars hidden alone.</summary>
    public Task<SettingsInfo> SetAppImmersiveAsync(FullScreenPlace place) =>
        SetAsync("app-immersive", FullScreenPlaces.Code(place));

    /// <summary>Whether a full screen window shows its title bar when the pointer reaches the
    /// top edge of the screen, for every app without its own choice.</summary>
    public Task<SettingsInfo> SetAppTopEdgeRevealAsync(bool on) =>
        SetAsync("app-top-edge-reveal", on ? "on" : "off");

    /// <summary>Whether Android restarts by itself into an Android image the service
    /// downloaded.</summary>
    public Task<SettingsInfo> SetImageAutoRestartAsync(bool on) => SetAsync("image-auto-restart", on ? "on" : "off");

    /// <summary>Whether stopping an app from the notification area skips the question that
    /// confirms it.</summary>
    public Task<SettingsInfo> SetStopWithoutAskingAsync(bool on) =>
        SetAsync("stop-without-asking", on ? "on" : "off");

    /// <summary>Erases the user's Android data: the service stops Android and puts a fresh data
    /// disk in place of theirs. The Android image and the settings stay.</summary>
    public async Task ResetDataAsync() =>
        await RunJsonAsync("reset-data", "--yes").ConfigureAwait(true);

    public Task<SettingsInfo> SetAdbPortAsync(int port) =>
        SetAsync("adb-port", port.ToString(System.Globalization.CultureInfo.InvariantCulture));

    public Task<SettingsInfo> SetArmTranslationAsync(bool on) => SetAsync("arm-translation", on ? "on" : "off");

    /// <summary>Whether the chosen Windows folders show in Android's shared storage.</summary>
    public Task<SettingsInfo> SetFileSharingAsync(bool on) => SetAsync("file-sharing", on ? "on" : "off");

    /// <summary>Which Windows folders are shared, in the order the service keeps them.</summary>
    public Task<SettingsInfo> SetSharedFoldersAsync(IEnumerable<string> folders)
    {
        var list = string.Join(",", folders);
        return SetAsync("shared-folders", list.Length == 0 ? "none" : list);
    }

    /// <summary>Opens Android's shared storage in Explorer, starting Android when it is not
    /// running, and returns the path Explorer opened.</summary>
    public async Task<string> OpenAndroidFilesAsync()
    {
        var json = await RunJsonAsync("files", "open").ConfigureAwait(true);
        return String(json, "path");
    }

    private static ArmPackageInfo? ReadArmPackage(JsonElement json, string name) =>
        json.TryGetProperty(name, out var p) && p.ValueKind == JsonValueKind.Object
            ? new ArmPackageInfo(String(p, "name"), String(p, "version"), String(p, "library"), String(p, "license"))
            : null;

    private static ArmTranslationInfo ReadArmTranslation(JsonElement json)
    {
        var package = ReadArmPackage(json, "package");
        var enabled = Bool(json, "enabled", missing: true);
        ArmGuestInfo? android = null;
        if (json.TryGetProperty("android", out var a) && a.ValueKind == JsonValueKind.Object)
        {
            android = new ArmGuestInfo(Bool(a, "installed"), Bool(a, "active"), String(a, "abilist"));
        }
        ArmTranslatorInfo? translator = null;
        if (json.TryGetProperty("translator", out var t))
        {
            if (t.ValueKind == JsonValueKind.Object)
            {
                ArmSource? source = String(t, "source") switch
                {
                    "default" => ArmSource.Default,
                    "user" => ArmSource.User,
                    "google" => ArmSource.Google,
                    _ => (ArmSource?)null,
                };
                if (source is { } known)
                {
                    translator = new ArmTranslatorInfo(known, String(t, "name"), String(t, "version"),
                        String(t, "license"));
                }
            }
        }
        else if (package is not null && enabled)
        {
            // A dsa from before the default translator: the installed package, while on.
            translator = new ArmTranslatorInfo(ArmSource.User, package.Name, package.Version, package.License);
        }
        return new ArmTranslationInfo(package, enabled, Bool(json, "supported"),
            android, Bool(json, "restart_needed"), Bool(json, "google_fetch_available"),
            ReadArmPackage(json, "default"), translator);
    }

    /// <summary>Whether ARM apps can run, and with which translation package.</summary>
    public async Task<ArmTranslationInfo> ArmTranslationAsync() =>
        ReadArmTranslation(await RunJsonAsync("arm-translation", "status").ConfigureAwait(true));

    /// <summary>Removes the ARM translation package; Android goes without it from its next
    /// start, back to the default translator where the image has one.</summary>
    public async Task<ArmTranslationInfo> RemoveArmTranslationAsync() =>
        ReadArmTranslation(await RunJsonAsync("arm-translation", "remove").ConfigureAwait(true));

    /// <summary>Goes back to the default translator the image carries, removing the package
    /// installed in its place. It applies from the next start of Android.</summary>
    public async Task<ArmTranslationInfo> UseDefaultArmTranslatorAsync() =>
        ReadArmTranslation(await RunJsonAsync("arm-translation", "use-default").ConfigureAwait(true));

    public Task<SettingsInfo> SetProgramUpdatesAsync(bool on) => SetAsync("program-updates", on ? "on" : "off");

    /// <summary>Chooses the release channel: on takes pre-releases as well as stable
    /// releases. Moving to the stable channel never installs a lower version.</summary>
    public Task<SettingsInfo> SetPrereleaseUpdatesAsync(bool on) => SetAsync("prerelease-updates", on ? "on" : "off");

    public Task<SettingsInfo> SetImageUpdatesAsync(bool on) => SetAsync("image-updates", on ? "on" : "off");

    /// <summary>Lets apps in Android ask for root through an administrator's approval, or
    /// not. The computer's setting, so only an administrator changes it; it applies from the
    /// next start of Android.</summary>
    public Task<SettingsInfo> SetRootElevationAsync(bool on) => SetAsync("root-elevation", on ? "on" : "off");

    /// <summary>How this account's root requests are approved: "admin" (an administrator's
    /// approval, and a check that it is you when another account gave it) or "owner" (only the
    /// check that it is you). Switching to "owner" waits for one administrator approval, which
    /// Windows asks for in this session; switching back needs none.</summary>
    public Task<SettingsInfo> SetRootApprovalAsync(string mode) => SetAsync("root-approval", mode);

    /// <summary>The dsa arguments that turn root elevation on and set <paramref name="account"/>'s
    /// approval mode to <paramref name="mode"/> in one run, so the one administrator approval that
    /// turning the feature on needs also gives the mode.</summary>
    public static string[] RootElevationOnArguments(string mode, string account) =>
        ["settings", "set", "root-elevation", "on", "--root-approval", mode, "--account", account];

    /// <summary>Turns root elevation on with the chosen approval mode, for an app that runs as
    /// an administrator already.</summary>
    public async Task<SettingsInfo> TurnRootElevationOnAsync(string mode, string account) =>
        ReadSettings(await RunJsonAsync(RootElevationOnArguments(mode, account)).ConfigureAwait(true));

    /// <summary>Which apps this computer lets Android install: "open", "no-sideload" or
    /// "allowlist". A stricter mode needs no approval; a freer one makes the service ask the
    /// computer's administrators, and the command waits for their answer.</summary>
    public Task<SettingsInfo> SetInstallPolicyAsync(string mode) => SetAsync("install-policy", mode);

    /// <summary>Adds a signing certificate, optionally for one package, to the install
    /// allowlist: "&lt;sha256&gt;" or "&lt;sha256&gt; &lt;package&gt;". Adding loosens the policy, so the
    /// service asks the computer's administrators first.</summary>
    public Task<SettingsInfo> AddInstallAllowlistEntryAsync(string entry) => SetAsync("install-allowlist-add", entry);

    /// <summary>Takes an entry off the install allowlist, as the settings list it. Removing needs
    /// no approval.</summary>
    public Task<SettingsInfo> RemoveInstallAllowlistEntryAsync(string entry) => SetAsync("install-allowlist-remove", entry);

    public Task<SettingsInfo> SetInputTraceAsync(bool on) => SetAsync("input-trace", on ? "on" : "off");

    public Task<SettingsInfo> SetResizeTraceAsync(bool on) => SetAsync("resize-trace", on ? "on" : "off");

    /// <summary>Sets the most memory the user's Android may grow to, in MiB; 0 is automatic.</summary>
    public Task<SettingsInfo> SetMemoryLimitAsync(int mb) =>
        SetAsync("memory-limit", mb == 0 ? "auto" : mb.ToString(System.Globalization.CultureInfo.InvariantCulture));

    /// <summary>Freezes Android now: every process stops until one of its windows is shown
    /// again.</summary>
    public async Task<StatusInfo> FreezeAsync() => ReadStatus(await RunJsonAsync("freeze").ConfigureAwait(true));

    private static HostRole? ParseRole(string? role) => role switch
    {
        "vm" => HostRole.Vm,
        "window manager" => HostRole.WindowManager,
        "graphics renderer" => HostRole.Renderer,
        "app window" => HostRole.AppWindow,
        "service" => HostRole.Service,
        _ => null,
    };

    public async Task<MemoryReport> MemoryAsync() => ReadMemory(await RunJsonAsync("memory").ConfigureAwait(true));

    /// <summary>The report in what <c>dsa memory --json</c> prints, or a line of
    /// <c>dsa memory --watch</c>.</summary>
    public static MemoryReport ReadMemory(JsonElement json)
    {
        var host = new List<HostProcess>();
        if (json.TryGetProperty("host", out var list) && list.ValueKind == JsonValueKind.Array)
        {
            foreach (var p in list.EnumerateArray())
            {
                // dsa decides which processes the page shows and adds exactly those into
                // memory_page_total_kb, so every one of them gets a row, its role known here
                // or not, and no other process does.
                if (Bool(p, "on_memory_page", false))
                {
                    host.Add(new HostProcess(ParseRole(OptionalString(p, "role")), (uint)Number(p, "pid"),
                        Number(p, "working_set_kb"), Number(p, "private_kb"), Number(p, "mapped_kb")));
                }
            }
        }
        GuestMemoryInfo? guest = null;
        if (json.TryGetProperty("guest", out var g) && g.ValueKind == JsonValueKind.Object)
        {
            var top = new List<GuestProcess>();
            if (g.TryGetProperty("top_processes", out var processes) && processes.ValueKind == JsonValueKind.Array)
            {
                foreach (var p in processes.EnumerateArray())
                {
                    var pid = p.TryGetProperty("pid", out var id) && id.ValueKind == JsonValueKind.Number ? id.GetInt32() : 0;
                    top.Add(new GuestProcess(pid, String(p, "name"), Number(p, "pss_kb"), Number(p, "swap_pss_kb"),
                        Bool(p, "google_play", false),
                        p.TryGetProperty("resident_kb", out _) ? ReadShare(p) : null));
                }
            }
            guest = new GuestMemoryInfo(
                Number(g, "mem_total_kb"), Number(g, "mem_free_kb"), Number(g, "mem_available_kb"),
                Number(g, "buffers_kb"), Number(g, "cached_kb"), Number(g, "anon_pages_kb"),
                Number(g, "shmem_kb"), Number(g, "slab_reclaimable_kb"), Number(g, "swap_total_kb"),
                Number(g, "swap_free_kb"), Number(g, "zram_original_kb"), Number(g, "zram_used_kb"),
                Number(g, "total_pss_kb"), top, Number(g, "age_seconds"), ReadKernel(g),
                g.TryGetProperty("apps", out var apps) && apps.ValueKind == JsonValueKind.Object ? ReadShare(apps) : null,
                g.TryGetProperty("google_play", out var play) && play.ValueKind == JsonValueKind.Object
                    ? new GooglePlayMemory((uint)Number(play, "processes"), ReadShare(play))
                    : null);
        }
        return new MemoryReport(guest, host, Number(json, "memory_page_total_kb"), OptionalNumber(json, "vm_beyond_guest_kb"));
    }

    private static ulong? OptionalNumber(JsonElement element, string name) =>
        element.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.Number
            ? value.GetUInt64()
            : null;

    /// <summary>What processes cost, from an object with <c>resident_kb</c> and
    /// <c>compressed_kb</c> (null when zram's compression is unknown).</summary>
    private static MemoryShare ReadShare(JsonElement share) =>
        new(Number(share, "resident_kb"), OptionalNumber(share, "compressed_kb"));

    /// <summary>The kernel's own memory, or null from a service that does not report it.</summary>
    private static GuestKernelInfo? ReadKernel(JsonElement guest)
    {
        if (!guest.TryGetProperty("kernel", out var k) || k.ValueKind != JsonValueKind.Object)
        {
            return null;
        }
        return new GuestKernelInfo(
            Number(k, "slab_unreclaimable_kb"), Number(k, "kernel_stack_kb"), Number(k, "page_tables_kb"),
            Number(k, "vmalloc_used_kb"), Number(k, "percpu_kb"), Number(k, "cma_total_kb"),
            Number(k, "mem_online_kb"), Number(k, "unaccounted_kb"), OptionalNumber(k, "reserved_at_boot_kb"));
    }

    public async Task<IReadOnlyList<GpuInfo>> GpusAsync()
    {
        var json = await RunJsonAsync("gpus").ConfigureAwait(true);
        var gpus = new List<GpuInfo>();
        if (json.TryGetProperty("gpus", out var list) && list.ValueKind == JsonValueKind.Array)
        {
            foreach (var gpu in list.EnumerateArray())
            {
                gpus.Add(new GpuInfo(String(gpu, "name"), String(gpu, "luid"), Bool(gpu, "primary_display")));
            }
        }
        return gpus;
    }

    /// <summary>The start of dsa's line for an APK Android refused: the reason's code, then the
    /// detail.</summary>
    private static readonly Regex Refusal = new(@"^not installed \(([a-z-]+)\): (.*)$", RegexOptions.Singleline);

    /// <summary>Installs the APK at <paramref name="path"/> in Android, starting Android first
    /// when it is not running. A refusal by Android is a report with its reason; anything else
    /// that keeps the APK from Android is a <see cref="DsaException"/>.</summary>
    public async Task<InstallReport> InstallAsync(string path)
    {
        var result = await _cli.RunAsync(new[] { "install", path, "--json" }).ConfigureAwait(true);
        if (result.ExitCode != 0)
        {
            var detail = result.Error.StartsWith("dsa: ", StringComparison.Ordinal)
                ? result.Error["dsa: ".Length..]
                : result.Error;
            var refused = Refusal.Match(detail);
            if (refused.Success)
            {
                return new InstallReport(false, refused.Groups[1].Value, null, refused.Groups[2].Value);
            }
            var problem = detail.Contains("cannot reach the DSA service", StringComparison.Ordinal)
                ? Problem.ServiceUnreachable
                : Problem.Refused;
            throw new DsaException(problem, detail.Length > 0 ? detail : $"dsa ended with code {result.ExitCode}");
        }
        try
        {
            using var document = JsonDocument.Parse(result.Output);
            var json = document.RootElement;
            return new InstallReport(Bool(json, "installed"), String(json, "status"),
                OptionalString(json, "package"), String(json, "message"));
        }
        catch (JsonException e)
        {
            throw new DsaException(Problem.Unreadable, $"dsa printed something other than JSON: {e.Message}");
        }
    }

    private static int Int(JsonElement element, string name) =>
        element.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.Number &&
        value.TryGetInt32(out var number)
            ? number
            : 0;

    private static byte[] Base64(JsonElement element, string name)
    {
        try
        {
            return Convert.FromBase64String(String(element, name));
        }
        catch (FormatException)
        {
            return Array.Empty<byte>();
        }
    }

    internal static PlacedWidget ReadPlaced(JsonElement json)
    {
        var placement = json.TryGetProperty("placement", out var p) && p.ValueKind == JsonValueKind.Object
            ? p
            : default;
        return new PlacedWidget(Int(json, "id"), String(json, "provider"), String(json, "label"), String(json, "app"),
            placement.ValueKind == JsonValueKind.Object ? Int(placement, "x") : 0,
            placement.ValueKind == JsonValueKind.Object ? Int(placement, "y") : 0,
            placement.ValueKind == JsonValueKind.Object ? Int(placement, "width_dp") : 0,
            placement.ValueKind == JsonValueKind.Object ? Int(placement, "height_dp") : 0);
    }

    /// <summary>Reads one line of <c>dsa widgets watch --json</c>; null for a line that is no
    /// change it knows.</summary>
    public static WidgetChange? ParseWidgetChange(string line)
    {
        try
        {
            using var document = JsonDocument.Parse(line);
            var json = document.RootElement;
            if (json.ValueKind != JsonValueKind.Object)
            {
                return null;
            }
            return String(json, "event") switch
            {
                "widgets" => new WidgetChange.All(Items(json, "widgets").Select(ReadPlaced).ToList()),
                "placed" when json.TryGetProperty("widget", out var widget) && widget.ValueKind == JsonValueKind.Object =>
                    new WidgetChange.Placed(ReadPlaced(widget)),
                "removed" => new WidgetChange.Removed(Int(json, "id")),
                _ => null,
            };
        }
        catch (JsonException)
        {
            return null;
        }
    }

    private static IEnumerable<JsonElement> Items(JsonElement element, string name) =>
        element.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.Array
            ? value.EnumerateArray()
            : Enumerable.Empty<JsonElement>();

    private static WidgetOffer ReadOffer(JsonElement p) =>
        new(String(p, "provider"), String(p, "package"), String(p, "label"),
            Base64(p, "preview_png"), Int(p, "default_width_dp"), Int(p, "default_height_dp"),
            Bool(p, "needs_configuration"), String(p, "app"));

    /// <summary>The widgets the apps in Android offer, grouped by app as dsa groups them, with
    /// each app's icon and no widget's preview, and the ones placed on the desktop, starting
    /// Android first when it is not running.</summary>
    public async Task<WidgetGallery> WidgetGalleryAsync()
    {
        var json = await RunJsonAsync("widgets", "list", "--by-app").ConfigureAwait(true);
        var apps = Items(json, "apps")
            .Select(a => new WidgetApp(String(a, "package"), String(a, "app"), Base64(a, "icon_png"),
                Items(a, "widgets").Select(ReadOffer).ToList()))
            .ToList();
        var placed = Items(json, "widgets").Select(ReadPlaced).ToList();
        return new WidgetGallery(apps, placed);
    }

    /// <summary>The most previews one call asks dsa for.</summary>
    public const int MaxPreviewsAsked = 64;

    /// <summary>The previews of the widgets <paramref name="providers"/> names (at most
    /// <see cref="MaxPreviewsAsked"/>), each the best its app gives, in the order asked. A
    /// widget that is not on offer has none.</summary>
    public async Task<IReadOnlyList<WidgetPreview>> WidgetPreviewsAsync(IReadOnlyList<string> providers)
    {
        if (providers.Count == 0)
        {
            return Array.Empty<WidgetPreview>();
        }
        var args = new List<string> { "widgets", "previews" };
        args.AddRange(providers.Take(MaxPreviewsAsked));
        var json = await RunJsonAsync(args.ToArray()).ConfigureAwait(true);
        return Items(json, "previews")
            .Select(p => new WidgetPreview(String(p, "provider"), String(p, "source"), Base64(p, "preview_png")))
            .ToList();
    }

    /// <summary>Places a widget of <paramref name="provider"/> on the desktop. When its app asks
    /// for a setup, this waits for the user to finish it.</summary>
    public async Task<PlacedWidget> AddWidgetAsync(string provider) =>
        await AddWidgetAsync(provider, 0).ConfigureAwait(true);

    /// <summary>Places a widget of <paramref name="provider"/> as <see cref="AddWidgetAsync(string)"/>
    /// does, in the widget stack of <paramref name="stackWith"/> when it is above 0: it takes the
    /// stack's size and is the one the stack shows. A widget that cannot take that size is not
    /// kept, and the error says why.</summary>
    public async Task<PlacedWidget> AddWidgetAsync(string provider, int stackWith) =>
        ReadPlaced(await (stackWith > 0
            ? RunJsonAsync("widgets", "add", provider, "--stack-with",
                stackWith.ToString(System.Globalization.CultureInfo.InvariantCulture))
            : RunJsonAsync("widgets", "add", provider)).ConfigureAwait(true));

    /// <summary>Removes the widget <paramref name="id"/> from the desktop.</summary>
    public async Task RemoveWidgetAsync(int id) =>
        await RunJsonAsync("widgets", "remove", id.ToString(System.Globalization.CultureInfo.InvariantCulture))
            .ConfigureAwait(true);

    /// <summary>The apps that run in the background in Android, and its media sessions. It
    /// never starts Android; one that is not running has none.</summary>
    public async Task<BackgroundList> BackgroundAsync()
    {
        var json = await RunJsonAsync("background", "list").ConfigureAwait(true);
        var apps = Items(json, "apps")
            .Select(a => new BackgroundApp(String(a, "package"), String(a, "label"), String(a, "title"),
                String(a, "text"),
                Items(a, "actions").Where(t => t.ValueKind == JsonValueKind.String)
                    .Select(t => t.GetString() ?? "").ToList(),
                Base64(a, "icon_png")))
            .ToList();
        var media = Items(json, "media")
            .Select(m => new MediaInfo(String(m, "package"), String(m, "label"), String(m, "title"),
                String(m, "artist"), String(m, "album"), String(m, "playback")))
            .ToList();
        return new BackgroundList(apps, media);
    }

    /// <summary>Stops <paramref name="package"/>: Android force-stops it, which ends what it
    /// does in the background and frees its memory.</summary>
    public async Task StopBackgroundAsync(string package) =>
        await RunJsonAsync("background", "stop", package).ConfigureAwait(true);

    /// <summary>Opens the window of <paramref name="package"/>, which runs in the
    /// background.</summary>
    public async Task OpenBackgroundAsync(string package) =>
        await RunJsonAsync("background", "open", package).ConfigureAwait(true);

    /// <summary>Saves the diagnostics of Android and of DSA on this computer to
    /// <paramref name="path"/>, as one zip archive. Returns what dsa said.</summary>
    public async Task<string> CollectDiagnosticsAsync(string path)
    {
        var result = await _cli.RunAsync(new[] { "logs", "collect", "-o", path }).ConfigureAwait(true);
        if (result.ExitCode != 0)
        {
            var detail = result.Error.StartsWith("dsa: ", StringComparison.Ordinal) ? result.Error[5..] : result.Error;
            var problem = detail.Contains("cannot reach the DSA service", StringComparison.Ordinal)
                ? Problem.ServiceUnreachable
                : Problem.Refused;
            throw new DsaException(problem, detail.Length > 0 ? detail : $"dsa ended with code {result.ExitCode}");
        }
        return result.Output;
    }

    /// <summary>Installs the newest version of DSA now. Returns the version setup installs, or
    /// none when DSA is up to date, with what the service said.</summary>
    public async Task<ProgramUpdateAnswer> UpdateNowAsync()
    {
        var json = await RunJsonAsync("update").ConfigureAwait(true);
        return new ProgramUpdateAnswer(
            OptionalString(json, "installing") is { Length: > 0 } version ? version : null,
            String(json, "detail"));
    }
}
