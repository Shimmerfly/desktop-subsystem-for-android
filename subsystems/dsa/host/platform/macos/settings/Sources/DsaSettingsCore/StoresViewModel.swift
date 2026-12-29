import Foundation

/// One alternative store, as `dsa stores` describes it.
public struct AltStoreInfo: Equatable, Sendable {
    public var id: String
    /// The store's plain name, a trademark of its owner.
    public var name: String
    public var package: String
    public var homepage: String
    public var installed: Bool
    /// The installed version; empty when it is not installed or Android does not say.
    public var version: String
    /// What stands in the way of installing it: `google_play` for microG while Google Play is
    /// installed, since both take the same package names; empty when nothing does.
    public var blockedBy: String
    /// It is no store but what apps are built on (microG), and is shown apart.
    public var isFoundation: Bool
    /// It was installed or removed since Android started, and applies from the next start, as
    /// the service says.
    public var restartNeeded: Bool

    public init(id: String, name: String, package: String, homepage: String, installed: Bool, version: String,
                blockedBy: String = "", isFoundation: Bool = false, restartNeeded: Bool = false) {
        self.id = id
        self.name = name
        self.package = package
        self.homepage = homepage
        self.installed = installed
        self.version = version
        self.blockedBy = blockedBy
        self.isFoundation = isFoundation
        self.restartNeeded = restartNeeded
    }

    /// The stores, as a service from before `dsa stores` would have listed them, so the item
    /// still shows its buttons when the service cannot say where they stand.
    public static let defaults: [AltStoreInfo] = [
        AltStoreInfo(id: "microg", name: "microG", package: "com.google.android.gms",
                     homepage: "https://microg.org/", installed: false, version: "", isFoundation: true),
        AltStoreInfo(id: "onestore", name: "ONE store", package: "com.skt.skaf.A000Z00040",
                     homepage: "https://m.onestore.co.kr/", installed: false, version: ""),
        AltStoreInfo(id: "aurora", name: "Aurora Store", package: "com.aurora.store",
                     homepage: "https://auroraoss.com/", installed: false, version: ""),
        AltStoreInfo(id: "fdroid", name: "F-Droid", package: "org.fdroid.fdroid",
                     homepage: "https://f-droid.org/", installed: false, version: ""),
    ]
}

public extension DsaService {
    /// Reads what `dsa stores ... --json` printed.
    static func readStores(_ json: Json) -> [AltStoreInfo] {
        guard json["stores"].isArray else {
            return AltStoreInfo.defaults
        }
        return json["stores"].items.compactMap { s in
            let id = s.string("id")
            guard !id.isEmpty else { return nil }
            return AltStoreInfo(id: id, name: s.string("name"), package: s.string("package"),
                                homepage: s.string("homepage"), installed: s.bool("installed"),
                                version: s.string("version"), blockedBy: s.string("blocked_by"),
                                isFoundation: s.string("kind") == "foundation",
                                restartNeeded: s.bool("restart_needed"))
        }
    }

    func stores() async throws -> [AltStoreInfo] {
        DsaService.readStores(try await runJson(["stores", "status"]))
    }

    /// Downloads the store's newest APK from its official site, checks its package and signer,
    /// and installs it, starting Android first when it is not running.
    func installStore(_ id: String) async throws -> [AltStoreInfo] {
        DsaService.readStores(try await runJson(["stores", "install", id]))
    }

    /// Opens the installed store in a window of its own.
    func openStore(_ package: String) async throws {
        _ = try await runText(["launch", package])
    }
}

/// The alternative stores item on the Advanced page, under Google Play: a button for each
/// store that installs it, or opens it once it is installed. A store is removed from the app
/// list like any other app. microG's button is off while Google Play is installed, and the row
/// says why.
@MainActor
public final class StoresViewModel: ObservableObject {
    private let service: DsaService
    private let text: TextSource

    @Published public private(set) var stores: [AltStoreInfo] = AltStoreInfo.defaults
    @Published public private(set) var installing: String?
    @Published public private(set) var errors: [String: String] = [:]
    /// Run after microG is installed: microG and Google Play take the same package names, so
    /// the Google Play item reads where it stands again.
    public var microgChanged: (() async -> Void)?

    public init(service: DsaService, text: TextSource) {
        self.service = service
        self.text = text
    }

    public var isBusy: Bool { installing != nil }

    /// microG, which is no store: it stands in for the Google services apps are built on, so it
    /// has a section of its own above the stores.
    public var foundations: [AltStoreInfo] { stores.filter(\.isFoundation) }
    /// The stores, in the order the service lists them.
    public var appStores: [AltStoreInfo] { stores.filter { !$0.isFoundation } }

    /// What stands in the way of installing `store`, in the order every host checks: the
    /// organization's policy (`organization`, shown as managed by the organization), then
    /// Google Play for microG (`google_play`); empty when nothing does. The policy (`allowed`)
    /// comes from the settings, which follow its changes as they come; a list read while it
    /// held may still name the organization.
    public func block(_ store: AltStoreInfo, allowed: Bool = true) -> String {
        if !allowed {
            return "organization"
        }
        return store.blockedBy == "organization" ? "" : store.blockedBy
    }

    public func canInstall(_ store: AltStoreInfo, allowed: Bool = true) -> Bool {
        !isBusy && !store.installed && block(store, allowed: allowed).isEmpty
    }
    public func canOpen(_ store: AltStoreInfo) -> Bool { !isBusy && store.installed && !store.restartNeeded }

    /// One line on where the store stands.
    public func status(_ store: AltStoreInfo, allowed: Bool = true) -> String {
        if installing == store.id {
            return text.get("AltStore_Installing")
        }
        if let error = errors[store.id] {
            return text.format("AltStore_Failed", error)
        }
        if block(store, allowed: allowed) == "google_play" && !store.installed {
            return text.get("AltStore_BlockedByGooglePlay")
        }
        if store.restartNeeded {
            return text.get(store.installed ? "AltStore_InstalledPending" : "AltStore_RemovedPending")
        }
        if store.installed {
            return store.version.isEmpty ? text.get("AltStore_Installed") : text.format("AltStore_InstalledVersion", store.version)
        }
        return text.get("AltStore_NotInstalled")
    }

    /// Reads where the stores stand. A service that cannot say leaves every store offered for
    /// install.
    public func load() async {
        stores = (try? await service.stores()) ?? AltStoreInfo.defaults
    }

    public func install(_ id: String, allowed: Bool = true) async {
        guard !isBusy, let store = stores.first(where: { $0.id == id }),
              block(store, allowed: allowed).isEmpty else { return }
        installing = id
        errors[id] = nil
        do {
            stores = try await service.installStore(id)
        } catch {
            errors[id] = Format.problem(text, error)
        }
        installing = nil
        if id == "microg" {
            await microgChanged?()
        }
    }

    public func open(_ id: String) async {
        guard let store = stores.first(where: { $0.id == id }), store.installed else { return }
        errors[id] = nil
        do {
            try await service.openStore(store.package)
        } catch {
            errors[id] = Format.problem(text, error)
        }
    }
}
