namespace Dsa.Settings.Core;

/// <summary>Where the user's Android is in its life, as the service reports it.</summary>
public enum SessionState
{
    Unknown,
    Stopped,
    Starting,
    Active,
    Dozing,
    Frozen,
    Stopping,
    Stalled,
}

public sealed record StatusInfo(
    SessionState State,
    string? LastReason,
    string? UpdateNotice,
    string? Problem = null,
    ProgramUpdateProgress? ProgramUpdate = null,
    StartButtonKind StartButton = StartButtonKind.None,
    IReadOnlyList<string>? VirtualizationCauses = null,
    IReadOnlyList<string>? VirtualizationFixes = null);

/// <summary>The status card's first button, as the service decides it from the state
/// (<c>start_button</c> in <c>dsa status --json</c>). The app does not work it out itself, so
/// every settings app shows the same button.</summary>
public enum StartButtonKind
{
    /// <summary>The service did not say: the button is locked.</summary>
    None,
    /// <summary>Android is stopped: [Start].</summary>
    Start,
    /// <summary>Android runs: [Restart], which asks first, as app windows close.</summary>
    Restart,
    /// <summary>A start is under way: [Start], locked, with progress.</summary>
    Starting,
    /// <summary>A restart is under way: [Restart], locked, with progress.</summary>
    Restarting,
    /// <summary>Android is stopping: [Start], locked, with progress.</summary>
    Stopping,
}

/// <summary>How far an update of DSA itself has got, as the service and the settings app see
/// it.</summary>
public enum ProgramUpdatePhase
{
    /// <summary>No update of DSA is under way.</summary>
    None,
    /// <summary>The app asked the service to install now and waits for its first word.</summary>
    Starting,
    Downloading,
    /// <summary>Every user's Android is being stopped so setup can run.</summary>
    StoppingAndroid,
    /// <summary>Setup is installing the new version.</summary>
    Installing,
    /// <summary>The service is restarting into the new version, or is away while setup
    /// replaces it.</summary>
    Restarting,
    /// <summary>The new version runs.</summary>
    Applied,
    /// <summary>The update failed and the version before it is still installed.</summary>
    Failed,
}

/// <summary>Where an update of DSA stands: its phase and the version it installs.</summary>
public sealed record ProgramUpdateProgress(ProgramUpdatePhase Phase, string Version);

/// <summary>What the service answered when asked to install the newest version now: the
/// version setup installs, or null when there is nothing newer, and its own words.</summary>
public sealed record ProgramUpdateAnswer(string? Installing, string Detail);

/// <summary>Which GPU the window manager renders on.</summary>
public enum RenderGpuKind
{
    /// <summary>The GPU that drives the primary monitor (the default).</summary>
    Display,
    Integrated,
    Discrete,
    /// <summary>The first GPU whose name contains <see cref="SettingsInfo.RenderGpu"/>.</summary>
    Named,
}

public sealed record SettingsInfo(
    string RenderGpu,
    bool Freeze,
    bool ProgramUpdates,
    bool ImageUpdates,
    bool ProgramUpdatesAvailable,
    bool ImageUpdatesAvailable,
    string Version,
    string? LogDir,
    bool Clipboard = true,
    bool LinksInAndroid = false,
    string? AndroidVersion = null,
    bool DeveloperMode = false,
    int AdbPort = SettingsInfo.DefaultAdbPort,
    bool InputTrace = false,
    bool ResizeTrace = false,
    int MemoryLimitMb = 0,
    bool ArmTranslation = true,
    bool StopWithoutAsking = false,
    bool AdvancedNetworking = false,
    NetworkInfo? Network = null,
    bool FileSharing = true,
    IReadOnlyList<string>? SharedFolders = null,
    bool AdbAutoConnect = true,
    AdbAutoConnectState AdbAutoConnectState = AdbAutoConnectState.Off,
    bool PrereleaseUpdates = false,
    bool UpdateChannelAvailable = false,
    bool TouchGesturesOff = true,
    TouchGesturesState TouchGesturesState = TouchGesturesState.Unknown,
    string? TouchGesturesProblem = null,
    bool RootElevation = false,
    bool ImageAutoRestart = true,
    bool HostCertificates = true,
    IReadOnlyList<ImportedCertificate>? ImportedCertificates = null,
    FullScreenPlace AppFullScreen = FullScreenPlace.Screen,
    FullScreenPlace AppImmersive = FullScreenPlace.Window,
    string VulkanDriver = "auto",
    GraphicsState Graphics = GraphicsState.Unknown,
    string? GraphicsDetail = null,
    bool AppTopEdgeReveal = false,
    string RootApproval = "admin",
    string InstallPolicy = "open",
    IReadOnlyList<string>? InstallAllowlist = null,
    IReadOnlyList<string>? Managed = null,
    bool AlternativeStoresAllowed = true,
    bool GooglePlayAllowed = true)
{
    /// <summary>The allowlist's entries, each "&lt;sha256&gt;" or "&lt;sha256&gt; &lt;package&gt;";
    /// none from a service that does not report it.</summary>
    public IReadOnlyList<string> Allowlist => InstallAllowlist ?? Array.Empty<string>();

    /// <summary>The settings the organization's policy decides on this computer, by the names
    /// <c>dsa settings set</c> takes; none from a service that does not report them.</summary>
    public IReadOnlyList<string> ManagedSettings => Managed ?? Array.Empty<string>();

    /// <summary>The Windows folders that can be shared with Android, in the order the service
    /// keeps them.</summary>
    public static readonly IReadOnlyList<string> AllFolders =
        new[] { "Documents", "Downloads", "Pictures", "Music", "Videos", "Desktop" };

    /// <summary>The folders shared while file sharing is on: every one unless the user chose
    /// fewer.</summary>
    public IReadOnlyList<string> Folders => SharedFolders ?? AllFolders;

    /// <summary>The loopback port adb connects to in developer mode unless the user picks
    /// another.</summary>
    public const int DefaultAdbPort = 58526;

    /// <summary>What to type to connect adb while developer mode is on.</summary>
    public string AdbConnect => $"adb connect 127.0.0.1:{AdbPort}";

    public RenderGpuKind RenderGpuKind => RenderGpu.ToLowerInvariant() switch
    {
        "display" => RenderGpuKind.Display,
        "integrated" => RenderGpuKind.Integrated,
        "discrete" => RenderGpuKind.Discrete,
        _ => RenderGpuKind.Named,
    };
}

/// <summary>Where attaching developer mode's port to this computer's adb server stands, as
/// the service reports it.</summary>
public enum AdbAutoConnectState
{
    /// <summary>Developer mode or auto-connect is off.</summary>
    Off,
    /// <summary>No adb server runs on this computer yet.</summary>
    WaitingForServer,
    /// <summary>Android is not running, or adb in Android has not answered yet.</summary>
    WaitingForAndroid,
    /// <summary>The adb server lists DSA.</summary>
    Attached,
    /// <summary>The user ran adb disconnect; DSA is attached again when the adb server
    /// restarts.</summary>
    Detached,
}

/// <summary>Whether the window manager can turn Windows' three- and four-finger touch gestures
/// off while a DSA app window is in front, as it last told the service.</summary>
public enum TouchGesturesState
{
    /// <summary>The window manager has not said yet, as when it is not running.</summary>
    Unknown,
    /// <summary>This Windows has no such gestures (Windows 10, Windows Server 2022).</summary>
    Unsupported,
    /// <summary>The window manager can turn them off.</summary>
    Available,
    /// <summary>Windows refused; <see cref="SettingsInfo.TouchGesturesProblem"/> says why.</summary>
    Failed,
}

/// <summary>What the graphics renderer runs on, as the window manager last told the
/// service.</summary>
public enum GraphicsState
{
    /// <summary>The window manager has not said yet, or the service is older.</summary>
    Unknown,
    /// <summary>A native Vulkan driver of a GPU.</summary>
    Native,
    /// <summary>Dozen (Vulkan on Direct3D 12) on a GPU.</summary>
    Dozen,
    /// <summary>Dozen on Windows' software Direct3D 12 device: the CPU draws.</summary>
    DozenCpu,
    /// <summary>No Vulkan to draw on, so Android is not started.</summary>
    Unavailable,
}

/// <summary>How Android reaches the network.</summary>
public enum NetworkMode
{
    /// <summary>The service did not say.</summary>
    Unknown,
    /// <summary>Behind a NAT network of its own.</summary>
    Nat,
    /// <summary>On this computer's network as a device of its own.</summary>
    Advanced,
    /// <summary>Android is not running, so it has no network yet.</summary>
    Off,
}

/// <summary>Who answers Android's DNS queries.</summary>
public enum DnsResolver
{
    /// <summary>The service did not say: Android is still starting, or the service is older.</summary>
    Unknown,
    /// <summary>This PC's resolver, so its hosts file, VPN and DNS filters apply.</summary>
    Host,
    /// <summary>This PC's resolver does not answer, so Android asks the network's DNS servers
    /// itself.</summary>
    Network,
}

/// <summary>Android's network as the service reports it: the mode, the addresses (IPv4
/// first), the DNS servers, the gateway, a problem when the network is not what the
/// setting asks for, and who answers Android's DNS queries.</summary>
public sealed record NetworkInfo(
    NetworkMode Mode,
    IReadOnlyList<string> Addresses,
    IReadOnlyList<string> DnsServers,
    string Gateway,
    string? Problem,
    DnsResolver DnsResolver = DnsResolver.Unknown);

/// <summary>A root certificate a user or an administrator added to this computer, as the service
/// found it: who it is for and who signed it (distinguished names), the store it was found in
/// (<c>machine</c>, <c>user</c>, <c>machine_group_policy</c> and so on), that store's registry
/// path, its SHA-256 fingerprint in lower-case hexadecimal, and when it stops being valid, in
/// seconds since the Unix epoch (0 when unknown).</summary>
public sealed record ImportedCertificate(string Subject, string Issuer, string Source, string Location,
    string Sha256, long NotAfter);

/// <summary>An ARM translation package, as it describes itself.</summary>
public sealed record ArmPackageInfo(string Name, string Version, string Library, string License);

/// <summary>What the running Android says of ARM translation.</summary>
public sealed record ArmGuestInfo(bool Installed, bool Active, string Abilist);

/// <summary>Where an ARM translator comes from.</summary>
public enum ArmSource
{
    /// <summary>The default translator the image of this Android carries.</summary>
    Default,
    /// <summary>A package the user installed.</summary>
    User,
    /// <summary>Google's translator, which the user fetched.</summary>
    Google,
}

/// <summary>The ARM translator Android uses: where it comes from, its name, version and
/// licence.</summary>
public sealed record ArmTranslatorInfo(ArmSource Source, string Name, string Version, string License);

/// <summary>Whether apps built only for 64-bit ARM can run: the package the user installed,
/// the setting, what the running Android booted with, whether a restart is due, whether
/// Google's translator can be fetched here, the default package the image carries (only an
/// x86_64 image has one), and the translator Android uses from its next start.</summary>
public sealed record ArmTranslationInfo(
    ArmPackageInfo? Package,
    bool Enabled,
    bool Supported,
    ArmGuestInfo? Android,
    bool RestartNeeded,
    bool GoogleFetchAvailable = false,
    ArmPackageInfo? Default = null,
    ArmTranslatorInfo? Translator = null);

/// <summary>What a host process does for the user's Android.</summary>
public enum HostRole
{
    Vm,
    WindowManager,
    /// <summary>The graphics renderer (dsa-gfx.exe), which the window manager starts.</summary>
    Renderer,
    AppWindow,
    /// <summary>The service that runs the VM (dsa-hostd.exe), shared by every user of the
    /// PC.</summary>
    Service,
}

/// <summary>One host process the Memory page shows. <see cref="MappedKb"/> is the part of the
/// working set that is pages of the disk files the VM maps directly: clean file pages Windows
/// drops without writing, so <see cref="OwnKb"/> is what the process holds for itself.
/// <see cref="Role"/> is null for a role this app does not know.</summary>
public sealed record HostProcess(HostRole? Role, uint Pid, ulong WorkingSetKb, ulong PrivateKb, ulong MappedKb = 0)
{
    public ulong OwnKb => WorkingSetKb - Math.Min(MappedKb, WorkingSetKb);
}

/// <summary>What some of Android's processes cost, in KiB: their pages in memory, and their
/// share of compressed memory (zram) at the compression zram measures. PSS counts what is
/// swapped out at its size before compression, which is two or three times this.
/// <see cref="CompressedKb"/> is null when the compression could not be measured.</summary>
public sealed record MemoryShare(ulong ResidentKb, ulong? CompressedKb)
{
    public ulong TotalKb => ResidentKb + (CompressedKb ?? 0);
}

/// <summary>One of Android's largest processes. <see cref="Cost"/> is what it costs, null from
/// a service that does not say; <see cref="GooglePlay"/> says it belongs to Google Play
/// services.</summary>
public sealed record GuestProcess(int Pid, string Name, ulong PssKb, ulong SwapPssKb,
    bool GooglePlay = false, MemoryShare? Cost = null);

/// <summary>Every process of Google Play services together: how many, and what they cost.</summary>
public sealed record GooglePlayMemory(uint Processes, MemoryShare Cost);

public sealed record GuestMemoryInfo(
    ulong TotalKb,
    ulong FreeKb,
    ulong AvailableKb,
    ulong BuffersKb,
    ulong CachedKb,
    ulong AnonPagesKb,
    ulong ShmemKb,
    ulong SlabReclaimableKb,
    ulong SwapTotalKb,
    ulong SwapFreeKb,
    ulong ZramOriginalKb,
    ulong ZramUsedKb,
    ulong TotalPssKb,
    IReadOnlyList<GuestProcess> TopProcesses,
    ulong AgeSeconds,
    GuestKernelInfo? Kernel = null,
    MemoryShare? Apps = null,
    GooglePlayMemory? GooglePlay = null);

/// <summary>What the guest kernel holds for itself, as <c>dsa memory</c> reports it, in KiB.
/// <see cref="ReservedAtBootKb"/> is null when the guest could not count its memory.</summary>
public sealed record GuestKernelInfo(
    ulong SlabUnreclaimableKb,
    ulong KernelStackKb,
    ulong PageTablesKb,
    ulong VmallocUsedKb,
    ulong PercpuKb,
    ulong CmaTotalKb,
    ulong MemOnlineKb,
    ulong UnaccountedKb,
    ulong? ReservedAtBootKb);

/// <summary>The memory of the user's Android. <see cref="Host"/> holds the processes the Memory
/// page shows, as dsa decides them, and <see cref="PageTotalKb"/> is the page's total, which dsa
/// works out from exactly those processes. <see cref="VmBeyondGuestKb"/> is what the VM holds on
/// the host beyond what Android uses, null until Android has reported.</summary>
public sealed record MemoryReport(GuestMemoryInfo? Guest, IReadOnlyList<HostProcess> Host, ulong PageTotalKb,
    ulong? VmBeyondGuestKb = null);

public sealed record GpuInfo(string Name, string Luid, bool PrimaryDisplay);

/// <summary>How installing an APK ended: <see cref="Status"/> is <c>installed</c> or the
/// stable reason dsa gives (<c>incompatible</c>, <c>conflicting-signature</c>,
/// <c>invalid-apk</c>, <c>insufficient-storage</c>, <c>downgrade</c>, <c>blocked</c> or
/// <c>other</c>). <see cref="Detail"/> is what dsa said, in English.</summary>
public sealed record InstallReport(bool Installed, string Status, string? Package, string Detail);

/// <summary>A widget an app in Android offers: <see cref="Provider"/> names it to dsa, and the
/// sizes are in device-independent pixels.</summary>
public sealed record WidgetOffer(string Provider, string Package, string Label, byte[] PreviewPng,
    int DefaultWidthDp, int DefaultHeightDp, bool NeedsConfiguration, string AppLabel = "");

/// <summary>A widget placed on the desktop, where its window is and how large, in
/// device-independent pixels.</summary>
public sealed record PlacedWidget(int Id, string Provider, string Label, string AppLabel, int X, int Y, int WidthDp, int HeightDp);

/// <summary>An app that offers widgets, as dsa groups them: its name (else its package), its
/// icon and its widgets in label order, each without its preview, which
/// <see cref="DsaService.WidgetPreviewsAsync"/> draws when the app is opened.</summary>
public sealed record WidgetApp(string Package, string AppLabel, byte[] IconPng, IReadOnlyList<WidgetOffer> Widgets);

/// <summary>The widgets on offer grouped by app, in app name order, and the ones placed.</summary>
public sealed record WidgetGallery(IReadOnlyList<WidgetApp> Apps, IReadOnlyList<PlacedWidget> Placed);

/// <summary>A widget's preview as Android drew it: <see cref="Source"/> says where it came
/// from (<c>layout</c>, <c>image</c>, <c>icon</c> or <c>none</c>), and <see cref="Png"/> is
/// empty when there is none.</summary>
public sealed record WidgetPreview(string Provider, string Source, byte[] Png);

/// <summary>An app in Android that keeps running with no window because it runs a foreground
/// service, with the notification the service keeps shown.</summary>
public sealed record BackgroundApp(string Package, string Label, string Title, string Text,
    IReadOnlyList<string> Actions, byte[] IconPng);

/// <summary>An app's active media session: what it plays, and whether it plays
/// (<c>playing</c>, <c>paused</c> or <c>stopped</c>).</summary>
public sealed record MediaInfo(string Package, string Label, string Title, string Artist, string Album,
    string Playback);

/// <summary>The apps that run in the background, and the media sessions.</summary>
public sealed record BackgroundList(IReadOnlyList<BackgroundApp> Apps, IReadOnlyList<MediaInfo> Media);
