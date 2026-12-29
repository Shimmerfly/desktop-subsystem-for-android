import Foundation

/// Where the user's Android is in its life, as the service reports it.
public enum SessionState: String, CaseIterable, Sendable {
    case unknown = "Unknown"
    case stopped = "Stopped"
    case starting = "Starting"
    case active = "Active"
    case dozing = "Dozing"
    case frozen = "Frozen"
    case stopping = "Stopping"
    case stalled = "Stalled"

    public static func parse(_ state: String?) -> SessionState {
        guard let state, let known = SessionState(rawValue: state), known != .unknown else {
            return .unknown
        }
        return known
    }
}

public struct StatusInfo: Equatable, Sendable {
    public var state: SessionState
    public var lastReason: String?
    public var updateNotice: String?
    public var problem: String?
    /// Where an update of DSA itself stands, when one is under way or has just ended.
    public var programUpdate: ProgramUpdateProgress?
    /// The status card's first button, as the service decides it from the state.
    public var startButton: StartButtonKind

    public init(state: SessionState, lastReason: String? = nil, updateNotice: String? = nil, problem: String? = nil,
                programUpdate: ProgramUpdateProgress? = nil, startButton: StartButtonKind = .locked) {
        self.state = state
        self.lastReason = lastReason
        self.updateNotice = updateNotice
        self.problem = problem
        self.programUpdate = programUpdate
        self.startButton = startButton
    }
}

/// The status card's first button: `start_button` in `dsa status --json`, which the service
/// decides from the state, so every settings app shows the same button. The raw values are
/// the names it writes.
public enum StartButtonKind: String, Equatable, Sendable {
    /// The service did not say: the button is locked.
    case locked = ""
    /// Android is stopped: Start.
    case start
    /// Android runs: Restart, which asks first, as app windows close.
    case restart
    /// A start is under way: Start, locked, with progress.
    case starting
    /// A restart is under way: Restart, locked, with progress.
    case restarting
    /// Android is stopping: Start, locked, with progress.
    case stopping

    /// The button a name stands for. A missing or unknown name is locked.
    public static func parse(_ name: String?) -> StartButtonKind {
        guard let name, !name.isEmpty else {
            return .locked
        }
        return StartButtonKind(rawValue: name) ?? .locked
    }
}

/// How far an update of DSA itself has got, as the service and the settings app see it. The
/// raw values are the names `dsa status --json` writes.
public enum ProgramUpdatePhase: String, Equatable, Sendable {
    /// No update of DSA is under way.
    case none = ""
    /// The app asked the service to install now and waits for its first word.
    case starting = "starting"
    case downloading = "downloading"
    /// Every user's Android is being stopped so setup can run.
    case stoppingAndroid = "stopping_android"
    case installing = "installing"
    /// The service is restarting into the new version, or is away while setup replaces it.
    case restarting = "restarting"
    /// The new version runs.
    case applied = "applied"
    /// The update failed and the version before it is still installed.
    case failed = "failed"

    /// The phase a name of `dsa status --json` stands for. An unknown name, as a newer
    /// service may give, is none.
    public static func parse(_ name: String?) -> ProgramUpdatePhase {
        guard let name, let phase = ProgramUpdatePhase(rawValue: name), phase != .starting else {
            return .none
        }
        return phase
    }
}

/// Where an update of DSA stands: its phase and the version it installs.
public struct ProgramUpdateProgress: Equatable, Sendable {
    public var phase: ProgramUpdatePhase
    public var version: String

    public init(phase: ProgramUpdatePhase, version: String) {
        self.phase = phase
        self.version = version
    }
}

/// What the service answered when asked to install the newest version now: the version setup
/// installs, or nil when there is nothing newer, and its own words.
public struct ProgramUpdateAnswer: Equatable, Sendable {
    public var installing: String?
    public var detail: String
}

/// Which GPU the window manager renders on.
public enum RenderGpuKind: Equatable, Sendable {
    /// The GPU that drives the main display (the default).
    case display
    case integrated
    case discrete
    /// The first GPU whose name contains the setting.
    case named
}

/// What connects this Mac to the network, which is the network Android's apps use.
public enum NetworkConnection: Equatable, Sendable {
    /// The service did not say.
    case unknown
    /// Android is not running.
    case off
    /// Nothing connects this Mac now.
    case none
    case wired
    case wifi
    case cellular
}

/// A port of an Android app, and whether programs of this Mac reach it at localhost.
public struct PortInfo: Equatable, Sendable, Identifiable {
    public var port: Int
    /// The app's package; empty when it is not known whose port it is.
    public var owner: String
    public var name: String
    /// Whether the app listens there now.
    public var listening: Bool
    /// Whether the user opened it.
    public var open: Bool
    /// The port of this Mac it is reached at.
    public var hostPort: Int
    /// Whether something else has that one.
    public var taken: Bool
    /// Whether the user can open and close it.
    public var changeable: Bool
    /// Whether several apps, all named, have it together.
    public var shared: Bool
    /// Whether it is of UDP, and not of TCP.
    public var udp: Bool

    public var id: String { "\(owner):\(port)\(udp ? "/udp" : "")" }

    public init(port: Int, owner: String, name: String, listening: Bool, open: Bool, hostPort: Int, taken: Bool,
                changeable: Bool, shared: Bool, udp: Bool) {
        self.port = port
        self.owner = owner
        self.name = name
        self.listening = listening
        self.open = open
        self.hostPort = hostPort
        self.taken = taken
        self.changeable = changeable
        self.shared = shared
        self.udp = udp
    }
}

/// The network Android's apps are on, as the service reports it.
public struct NetworkInfo: Equatable, Sendable {
    public var connection: NetworkConnection
    /// The DNS servers this Mac asks, which answer Android's apps too.
    public var dnsServers: [String]
    /// The ports of Android's apps.
    public var ports: [PortInfo]

    public init(connection: NetworkConnection, dnsServers: [String] = [], ports: [PortInfo] = []) {
        self.connection = connection
        self.dnsServers = dnsServers
        self.ports = ports
    }
}

/// What became of a folder the user shares, on a Mac, which asks them before a program opens it.
public enum SharedFolderState: String, Equatable, Sendable {
    /// Android shows it.
    case shared
    /// Whether it may be opened is not known yet: the user has not answered, or what opens it has
    /// not started.
    case waiting
    /// The user's privacy settings keep it from being opened.
    case refused
}

/// Where attaching developer mode's port to this Mac's adb server stands.
public enum AdbAutoConnectState: String, CaseIterable, Equatable, Sendable {
    /// Developer mode or auto-connect is off.
    case off = "Off"
    /// No adb server runs on this Mac yet.
    case waitingForServer = "WaitingForServer"
    /// Android is not running, or adb in Android has not answered yet.
    case waitingForAndroid = "WaitingForAndroid"
    /// The adb server lists Android.
    case attached = "Attached"
    /// The user ran adb disconnect; it is attached again when the adb server restarts.
    case detached = "Detached"

    /// The state a name the service gives stands for. An empty or unknown name, as an older
    /// service gives, is off.
    public static func read(_ name: String?) -> AdbAutoConnectState {
        switch name {
        case "waiting-for-server": return .waitingForServer
        case "waiting-for-android": return .waitingForAndroid
        case "attached": return .attached
        case "detached": return .detached
        default: return .off
        }
    }

    /// The key of its text in the String Catalog.
    public var textKey: String { "AdbAutoConnect_\(rawValue)" }
}

/// A root certificate the service found added to the computer's trust settings.
public struct ImportedCertificate: Equatable, Sendable {
    /// Who the certificate is for and who signed it, as distinguished names ("CN=Example Root,
    /// O=Example").
    public var subject: String
    public var issuer: String
    /// Where it was found, as the service names it. On a Mac it is "admin" (the administrator
    /// trust settings) or "user" (the user's own trust settings).
    public var source: String
    /// The store or file it was found in, as the operating system names it.
    public var location: String
    /// The SHA-256 fingerprint, in lower-case hexadecimal.
    public var sha256: String
    /// When it stops being valid, in seconds since the Unix epoch; 0 when unknown.
    public var notAfter: Int64

    public init(subject: String, issuer: String, source: String, location: String = "", sha256: String = "",
                notAfter: Int64 = 0) {
        self.subject = subject
        self.issuer = issuer
        self.source = source
        self.location = location
        self.sha256 = sha256
        self.notAfter = notAfter
    }
}

public struct SettingsInfo: Equatable, Sendable {
    /// The folders that can be shared with Android, in the order the service keeps them.
    public static let allFolders = ["Documents", "Downloads", "Pictures", "Music", "Videos", "Desktop"]

    /// The loopback port adb connects to in developer mode unless the user picks another.
    public static let defaultAdbPort = 58526

    public var renderGpu: String = "display"
    public var freeze = false
    public var programUpdates = false
    public var imageUpdates = false
    public var programUpdatesAvailable = false
    /// Whether DSA takes pre-releases as well as stable releases: the pre-release channel.
    public var prereleaseUpdates = false
    /// Whether this installation follows a release channel at all.
    public var updateChannelAvailable = false
    public var imageUpdatesAvailable = false
    public var version = ""
    public var logDir: String?
    public var clipboard = true
    public var linksInAndroid = false
    public var androidVersion: String?
    public var developerMode = false
    public var adbPort = SettingsInfo.defaultAdbPort
    public var inputTrace = false
    public var resizeTrace = false
    public var memoryLimitMb = 0
    public var armTranslation = true
    public var stopWithoutAsking = false
    public var network: NetworkInfo?
    public var fileSharing = true
    public var sharedFolders: [String]?
    /// What became of each of them, by its name. A folder the user does not have is not in it.
    public var sharedFolderStates: [String: SharedFolderState] = [:]
    /// Whether developer mode's port is attached to this Mac's adb server by itself.
    public var adbAutoConnect = true
    /// Where that stands, as the service last said.
    public var adbAutoConnectState: AdbAutoConnectState = .off
    /// Whether apps in Android may ask for root through an administrator's approval. The
    /// computer's setting, off by default; it applies from the next start of Android.
    public var rootElevation = false
    /// How this account's root requests are approved: "admin" (an administrator's approval,
    /// and a check that it is you when another account gave it) or "owner" (only that check).
    public var rootApproval = "admin"
    /// Whether Android restarts by itself into an Android image the service downloaded. On by
    /// default; off, the image is used the next time the user starts Android.
    public var imageAutoRestart = true
    /// Whether Android starts when the user signs in. On by default; off, the window manager and
    /// the menu bar item still start, and Android starts when an app opens or from Start.
    public var startAtSignIn = true
    /// Whether the first setup is to be shown by itself now: after a new installation, until the
    /// user finished it or put it off.
    public var firstSetupDue = false
    /// Whether Android trusts, as system certificates, the root certificates a user or an
    /// administrator added to this Mac. On by default; a change applies at once.
    public var hostCertificates = true
    /// The root certificates the service found added to this Mac's trust settings, whether or
    /// not Android trusts them now.
    public var importedCertificates: [ImportedCertificate] = []
    /// How apps may be installed in Android: "open" (anything), "no-sideload" (only through an
    /// installed store, or signed by a certificate on the allowlist) or "allowlist" (only
    /// signed by a certificate on the allowlist). Open unless someone chose otherwise.
    public var installPolicy = "open"
    /// The allowlist as the service keeps it: each entry a certificate's SHA-256 in hex, then
    /// a space and a package when the entry names one.
    public var installAllowlist: [String] = []
    /// The settings the organization's policy decides on this computer, by their dsa names
    /// ("install-policy", "root-elevation" and so on). They cannot be changed here.
    public var managed: [String] = []
    /// Whether the organization lets the alternative stores and microG be installed.
    public var alternativeStoresAllowed = true
    /// Whether the organization lets Google Play be installed.
    public var googlePlayAllowed = true

    public init() {}

    /// The folders shared while file sharing is on: every one unless the user chose fewer.
    public var folders: [String] { sharedFolders ?? SettingsInfo.allFolders }

    /// What to type to connect adb while developer mode is on.
    public var adbConnect: String { "adb connect 127.0.0.1:\(adbPort)" }

    public var renderGpuKind: RenderGpuKind {
        switch renderGpu.lowercased() {
        case "display": return .display
        case "integrated": return .integrated
        case "discrete": return .discrete
        default: return .named
        }
    }
}

/// An ARM translation package, as it describes itself.
public struct ArmPackageInfo: Equatable, Sendable {
    public var name, version, library, license: String
}

/// What the running Android says of ARM translation.
public struct ArmGuestInfo: Equatable, Sendable {
    public var installed, active: Bool
    public var abilist: String
}

/// Where an ARM translator comes from.
public enum ArmSource: String, Equatable, Sendable {
    /// The default translator the image of this Android carries.
    case builtIn = "default"
    /// A package the user installed.
    case user
    /// Google's translator, which the user fetched.
    case google
}

/// The ARM translator Android uses: where it comes from, its name, version and licence.
public struct ArmTranslatorInfo: Equatable, Sendable {
    public var source: ArmSource
    public var name, version, license: String
}

/// Whether apps built only for 64-bit ARM can run, whether Google's translator can be
/// fetched here (not on an ARM64 Mac, whose Android runs ARM apps itself), the default package
/// the image carries (only an x86_64 image has one), and the translator Android uses from its
/// next start.
public struct ArmTranslationInfo: Equatable, Sendable {
    public var package: ArmPackageInfo?
    public var enabled: Bool
    public var supported: Bool
    public var android: ArmGuestInfo?
    public var restartNeeded: Bool
    public var googleFetchAvailable = false
    public var defaultPackage: ArmPackageInfo? = nil
    public var translator: ArmTranslatorInfo? = nil
}

/// One thing that holds memory. `about` is the word its description goes by, empty when nobody
/// described it; `title` is an app's own name, a process's name in Android, or the thing's name in
/// English, and `text` its description in English. `presence` is how an app is in use: `front`,
/// `background`, `cached` or empty. Memory that processes share has none in `processes`.
public struct MemoryUse: Equatable, Sendable {
    public var about: String
    public var title: String
    public var text: String
    public var package: String
    public var presence: String
    public var processes: Int
    public var sizeKb: UInt64
}

/// A part of the memory, its rows largest first: `apps`, `system`, `kernel` or `programs`.
public struct MemoryPart: Equatable, Sendable {
    public var part: String
    public var sizeKb: UInt64
    public var rows: [MemoryUse]
}

/// The memory of the user's Android and of DSA on this Mac, each page once. `totalKb` is
/// `privateKb` (what each process has alone) and `sharedKb` (what processes share, nil when it
/// could not be counted) together, and the parts together. `filesKb` is beside it: macOS drops
/// those pages when it needs the room.
public struct MemoryReport: Equatable, Sendable {
    public var totalKb: UInt64
    public var privateKb: UInt64
    public var sharedKb: UInt64?
    public var filesKb: UInt64
    public var parts: [MemoryPart]
}

public struct GpuInfo: Equatable, Sendable {
    public var name: String
    public var luid: String
    public var primaryDisplay: Bool
}

/// How installing an APK ended: `status` is `installed` or the stable reason dsa gives.
public struct InstallReport: Equatable, Sendable {
    public var installed: Bool
    public var status: String
    public var package: String?
    public var detail: String
}

/// What an APK says of itself before it is installed, and whether the computer's install
/// policy refuses it.
public struct ApkPolicyCheck: Equatable, Sendable {
    /// The app's name, when the APK gives one.
    public var label: String?
    public var package: String
    /// Why the install policy refuses the app, in dsa's words; nil when it is allowed.
    public var refusedByPolicy: String?
}

/// A widget an app in Android offers. Sizes are in device-independent pixels.
public struct WidgetOffer: Equatable, Sendable {
    public var provider, package, label: String
    public var previewPng: Data
    public var defaultWidthDp, defaultHeightDp: Int
    public var needsConfiguration: Bool
    public var appLabel: String
}

/// A widget placed on the desktop.
public struct PlacedWidget: Equatable, Sendable {
    public var id: Int
    public var provider, label, appLabel: String
    public var x, y, widthDp, heightDp: Int
}

public struct WidgetList: Equatable, Sendable {
    public var offers: [WidgetOffer]
    public var placed: [PlacedWidget]
    public var running: Bool = true

    public init(offers: [WidgetOffer], placed: [PlacedWidget], running: Bool = true) {
        self.offers = offers
        self.placed = placed
        self.running = running
    }
}

/// A change to the placed widgets, as `dsa widgets watch` reports it.
public enum WidgetChange: Equatable, Sendable {
    /// The widgets placed now, all of them.
    case all([PlacedWidget])
    /// A widget was placed, or described again.
    case placed(PlacedWidget)
    /// A widget was removed.
    case removed(Int)
}

/// An app that keeps running with no window because it runs a foreground service.
public struct BackgroundApp: Equatable, Sendable {
    public var package, label, title, text: String
    public var actions: [String]
    public var iconPng: Data
}

/// An app's active media session.
public struct MediaInfo: Equatable, Sendable {
    public var package, label, title, artist, album, playback: String
}

public struct BackgroundList: Equatable, Sendable {
    public var apps: [BackgroundApp]
    public var media: [MediaInfo]
}
