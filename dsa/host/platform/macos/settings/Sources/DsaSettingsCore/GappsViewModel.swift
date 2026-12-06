import Foundation

/// The Google apps package installed for the user, as `dsa gapps` reports it.
public struct GappsPackageInfo: Equatable, Sendable {
    public var variant: String
    /// The package's build date, such as 20261001.
    public var version: String
    /// The Android version the package is for, such as 16.0.
    public var androidVersion: String
    public var sdk: Int
    public var arch: String
    /// The file that was downloaded, and where from.
    public var file: String
    public var source: String
    /// The package of another Android version Google Play services were taken from, when they
    /// are not this package's own: on Android 16, the one for Android 17.
    public var services: GappsServicesInfo? = nil
}

/// The LiteGapps package of another Android version that Google Play services were taken from.
public struct GappsServicesInfo: Equatable, Sendable {
    /// The package's build date, such as 20261001.
    public var version: String
    /// The Android version that package is for, such as 17.0.
    public var androidVersion: String
    public var sdk: Int
    public var file: String
    public var source: String
    /// Google Play services' own version, such as 26.26.34; empty when they name none.
    public var servicesVersion: String
}

/// What the running Android says of the Google apps.
public struct GappsGuestInfo: Equatable, Sendable {
    /// The package's image is on the add-on disk.
    public var installed: Bool
    /// This boot runs with the Google apps laid over the system.
    public var active: Bool
    public var sdk: Int
    public var abi: String
    public var abilist: String
    /// The Google Services Framework's Android ID, which Google's registration page asks for;
    /// empty until it is known.
    public var deviceId: String
}

/// Where Google Play stands for the user.
public struct GappsInfo: Equatable, Sendable {
    public var package: GappsPackageInfo?
    public var android: GappsGuestInfo?
    public var restartNeeded: Bool
    public var termsUrl: String
    public var registrationUrl: String
    /// The package's image was made by an older DSA or is lost, so Android starts without
    /// Google's apps, and the service could not download the packages again to make it again (it
    /// tries again later). Installing Google Play does it at once.
    public var reinstallNeeded: Bool = false
    /// The package's own Google Play services are in use on an Android where they do not work,
    /// so Google sign-in fails until the image is made again: by an install, or by the service
    /// at Android's next start, which downloads the packages again since none is kept.
    public var servicesUpdateNeeded: Bool = false
    /// What stands in the way of installing Google Play: `microg` while microG is installed,
    /// since both take the same package names; empty when nothing does.
    public var blockedBy: String = ""

    public static let defaultTermsUrl = "https://policies.google.com/terms"
    public static let defaultRegistrationUrl = "https://www.google.com/android/uncertified/"
}

public extension DsaService {
    /// Reads what `dsa gapps` printed. A field a service does not report reads as empty.
    static func readGapps(_ json: Json) -> GappsInfo {
        let p = json["package"]
        let s = p["services"]
        let a = json["android"]
        let terms = json.string("terms_url")
        let registration = json.string("registration_url")
        return GappsInfo(
            package: p.isObject
                ? GappsPackageInfo(
                    variant: p.string("variant"), version: p.string("version"),
                    androidVersion: p.string("android_version"), sdk: p.int("sdk"), arch: p.string("arch"),
                    file: p.string("file"), source: p.string("source"),
                    services: s.isObject
                        ? GappsServicesInfo(
                            version: s.string("version"), androidVersion: s.string("android_version"),
                            sdk: s.int("sdk"), file: s.string("file"), source: s.string("source"),
                            servicesVersion: s.string("services_version"))
                        : nil)
                : nil,
            android: a.isObject
                ? GappsGuestInfo(
                    installed: a.bool("installed"), active: a.bool("active"), sdk: a.int("sdk"),
                    abi: a.string("abi"), abilist: a.string("abilist"), deviceId: a.string("device_id"))
                : nil,
            restartNeeded: json.bool("restart_needed"),
            termsUrl: terms.isEmpty ? GappsInfo.defaultTermsUrl : terms,
            registrationUrl: registration.isEmpty ? GappsInfo.defaultRegistrationUrl : registration,
            reinstallNeeded: json.bool("reinstall_needed"),
            servicesUpdateNeeded: json.bool("services_update_needed"),
            blockedBy: json.string("blocked_by"))
    }

    func gapps() async throws -> GappsInfo {
        DsaService.readGapps(try await runJson(["gapps", "status"]))
    }

    /// Downloads the Google apps package for the user's Android, makes its image and sends it
    /// there. It takes minutes; Android is started first when it is not running.
    func installGapps() async throws -> GappsInfo {
        DsaService.readGapps(try await runJson(["gapps", "install"]))
    }

    /// Removes the Google apps; they are gone from the next start of Android. Android is not
    /// started for it, so this works while Google's apps keep Android from starting.
    func removeGapps() async throws -> GappsInfo {
        DsaService.readGapps(try await runJson(["gapps", "remove"]))
    }
}

/// The Google Play item on the Advanced page: whether Google's apps are installed, installing
/// and removing them, and how to register this device with Google.
@MainActor
public final class GappsViewModel: ObservableObject {
    /// What the item says, as the page shows it.
    public enum State: Equatable, Sendable {
        /// No package is installed and Android runs without one.
        case notInstalled
        /// A package is installed and Android runs with it, or will at its next start.
        case installed
        /// What is installed differs from what Android started with.
        case restartPending
        /// The installed package's image was made by an older DSA, which this one no longer
        /// uses: Android starts without Google's apps until Google Play is installed again.
        case reinstallNeeded
    }

    private let service: DsaService
    private let text: TextSource

    @Published public private(set) var info: GappsInfo?
    @Published public private(set) var error: String?
    @Published public private(set) var isBusy = false
    @Published public private(set) var isInstalling = false
    /// Run after Google Play is installed or removed: microG and Google Play take the same
    /// package names, so the alternative stores item reads where microG stands again.
    public var googlePlayChanged: (() async -> Void)?

    public init(service: DsaService, text: TextSource) {
        self.service = service
        self.text = text
    }

    public var loaded: Bool { info != nil }
    public var canChange: Bool { loaded && !isBusy }
    public var hasPackage: Bool { info?.package != nil }
    /// Install is offered while no package is installed, while the installed one must be
    /// installed again, and while its Google Play services do not work on this Android.
    public var canInstall: Bool { canInstall(allowed: true) }
    /// Install as the organization's policy leaves it (`allowed`): never while it forbids
    /// Google Play.
    public func canInstall(allowed: Bool) -> Bool {
        canChange && block(allowed: allowed).isEmpty
            && (!hasPackage || reinstallNeeded || servicesUpdateNeeded)
    }
    /// What stands in the way of installing Google Play, in the order every host checks: the
    /// organization's policy (`organization`, shown as managed by the organization), then
    /// microG (`microg`); empty when nothing does. The policy (`allowed`) comes from the
    /// settings, which follow its changes as they come; a status read while it held may still
    /// name the organization.
    public func block(allowed: Bool) -> String {
        if !allowed {
            return "organization"
        }
        let by = info?.blockedBy ?? ""
        return by == "organization" ? "" : by
    }
    /// microG is installed, which takes the same package names as Google Play, so Google Play
    /// cannot be installed until microG is removed.
    public var blocked: Bool { info?.blockedBy == "microg" }
    /// Whether the microG note shows under the organization's policy (`allowed`): the lock
    /// comes first and is shown instead.
    public func microgBlocks(allowed: Bool) -> Bool { block(allowed: allowed) == "microg" }
    /// Why Install is off while microG is installed; empty otherwise.
    public var blockedText: String { blocked ? text.get("Gapps_BlockedByMicrog") : "" }
    /// The installed package's own Google Play services do not work on this Android.
    public var servicesUpdateNeeded: Bool { hasPackage && (info?.servicesUpdateNeeded ?? false) }
    /// What to do about Google Play services that do not work here; empty otherwise.
    public var servicesUpdateText: String {
        servicesUpdateNeeded ? text.get("Gapps_ServicesUpdateNeeded") : ""
    }
    /// Where Google Play services came from when they are not the package's own; empty
    /// otherwise.
    public var servicesText: String {
        guard let services = info?.package?.services else {
            return ""
        }
        return text.format(
            "Gapps_ServicesSource",
            services.servicesVersion.isEmpty ? "?" : services.servicesVersion,
            services.androidVersion.isEmpty ? "?" : services.androidVersion,
            services.file.isEmpty ? services.source : services.file)
    }
    public var canRemove: Bool { canChange && hasPackage }
    public var restartNeeded: Bool { info?.restartNeeded ?? false }
    public var reinstallNeeded: Bool { hasPackage && (info?.reinstallNeeded ?? false) }

    public var state: State {
        if reinstallNeeded {
            return .reinstallNeeded
        }
        if restartNeeded {
            return .restartPending
        }
        return hasPackage ? .installed : .notInstalled
    }

    /// One line on the install state.
    public var statusText: String {
        guard let info else {
            return text.get("Gapps_Unknown")
        }
        switch state {
        case .notInstalled:
            return text.get("Gapps_NotInstalled")
        case .installed:
            return installedText(info)
        case .restartPending:
            return info.package == nil ? text.get("Gapps_RemovedRestart") : text.get("Gapps_InstalledRestart")
        case .reinstallNeeded:
            guard let package = info.package else {
                return text.get("Gapps_NotInstalled")
            }
            return text.format(
                "Gapps_ReinstallNeeded", package.version,
                package.androidVersion.isEmpty ? "?" : package.androidVersion,
                package.arch.isEmpty ? "?" : package.arch)
        }
    }

    /// The package's version and where it came from; empty without one.
    public var packageText: String {
        guard let info, info.package != nil else {
            return ""
        }
        return installedText(info)
    }

    private func installedText(_ info: GappsInfo) -> String {
        guard let package = info.package else {
            return ""
        }
        let version = package.androidVersion.isEmpty ? "?" : package.androidVersion
        let arch = package.arch.isEmpty ? "?" : package.arch
        let file = package.file.isEmpty ? package.source : package.file
        return text.format("Gapps_Installed", package.version, version, arch, file)
    }

    public var termsUrl: String { info?.termsUrl ?? GappsInfo.defaultTermsUrl }
    public var registrationUrl: String { info?.registrationUrl ?? GappsInfo.defaultRegistrationUrl }

    /// The ID Google's registration page asks for; empty until Android reports it.
    public var deviceId: String { info?.android?.deviceId ?? "" }
    public var hasDeviceId: Bool { !deviceId.isEmpty }

    private func act(installing: Bool, _ work: () async throws -> GappsInfo) async {
        isBusy = true
        isInstalling = installing
        error = nil
        do {
            info = try await work()
        } catch {
            self.error = Format.problem(text, error)
        }
        isBusy = false
        isInstalling = false
        await googlePlayChanged?()
    }

    /// Reads where Google Play stands. A service that cannot say leaves the item unknown, with
    /// its buttons off.
    public func load() async {
        info = try? await service.gapps()
    }

    public func install(allowed: Bool = true) async {
        if !canInstall(allowed: allowed) { return }
        await act(installing: true) { try await service.installGapps() }
    }

    public func remove() async {
        if !canRemove { return }
        await act(installing: false) { try await service.removeGapps() }
    }
}
