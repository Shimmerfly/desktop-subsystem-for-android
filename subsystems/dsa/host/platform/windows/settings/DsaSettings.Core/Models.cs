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
    bool GooglePlayAllowed = true,
    bool StartAtSignIn = true,
    NetworkInfo? Network = null,
    bool Cellular = true)
{
    /// <summary>Whether the first setup is to be shown by itself now: after a new installation, until
    /// the user finished it or put it off.</summary>
    public bool FirstSetupDue { get; init; }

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

/// <summary>One thing that holds memory. <see cref="About"/> is the word its description goes by,
/// empty when nobody described it; <see cref="Title"/> is an app's own name, a process's name in
/// Android, or the thing's name in English, and <see cref="Text"/> its description in English.
/// <see cref="Presence"/> is how an app is in use: <c>front</c>, <c>background</c>,
/// <c>cached</c> or empty. Memory that processes share has none in <see cref="Processes"/>.</summary>
public sealed record MemoryUse(string About, string Title, string Text, string Package, string Presence,
    int Processes, ulong SizeKb);

/// <summary>A part of the memory, its rows largest first: <c>apps</c>, <c>system</c>,
/// <c>kernel</c> or <c>programs</c>.</summary>
public sealed record MemoryPart(string Part, ulong SizeKb, IReadOnlyList<MemoryUse> Rows);

/// <summary>The memory of the user's Android and of DSA on this PC, each page once.
/// <see cref="TotalKb"/> is <see cref="PrivateKb"/> (what each process has alone) and
/// <see cref="SharedKb"/> (what processes share, null when it could not be counted) together, and
/// the parts together. <see cref="FilesKb"/> is beside it: Windows drops those pages when it
/// needs the room.</summary>
public sealed record MemoryReport(ulong TotalKb, ulong PrivateKb, ulong? SharedKb, ulong FilesKb,
    IReadOnlyList<MemoryPart> Parts);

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

/// <summary>The widgets on offer grouped by app, in app name order, and the ones placed.
/// <paramref name="Running"/> is false when Android is stopped and was not started to read them.</summary>
public sealed record WidgetGallery(IReadOnlyList<WidgetApp> Apps, IReadOnlyList<PlacedWidget> Placed, bool Running = true);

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

/// <summary>What connects this PC to the network, which is the network Android's apps use.</summary>
public enum NetworkConnection
{
    /// <summary>The service did not say.</summary>
    Unknown,
    /// <summary>Nothing connects this PC now.</summary>
    None,
    Wired,
    Wifi,
    Cellular,
}

/// <summary>The network Android's apps are on as the service reports it: what connects this PC,
/// the DNS servers it asks, and the ports of the apps. Off while Android does not run.</summary>
public sealed record NetworkInfo(bool Off, NetworkConnection Connection, IReadOnlyList<string> DnsServers,
    IReadOnlyList<PortInfo> Ports);

/// <summary>A port of an Android app, and whether programs of this PC reach it at localhost: whose
/// it is (a package; empty when that is not known), the name to show, whether the app listens
/// there now, whether the user opened it, the port of this PC it is reached at, whether that one is
/// another's, whether the user can open and close it, whether several apps, all named, have it
/// together, and whether it is of UDP and not of TCP.</summary>
public sealed record PortInfo(int Port, string Owner, string Name, bool Listening, bool Open, int HostPort,
    bool Taken, bool Changeable, bool Shared, bool Udp);
