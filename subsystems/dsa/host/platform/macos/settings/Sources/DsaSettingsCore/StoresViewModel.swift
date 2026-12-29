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
    /// microG was installed or removed, and Android's next start applies it: it is a part of the
    /// system, as Google Play is.
    public var restartNeeded: Bool
    /// microG is an app of the user's, as a DSA from before installed it. Installing it makes it a
    /// part of the system and keeps its data.
    public var userApp: Bool

    public init(id: String, name: String, package: String, homepage: String, installed: Bool, version: String,
                blockedBy: String = "", restartNeeded: Bool = false, userApp: Bool = false) {
        self.id = id
        self.name = name
        self.package = package
        self.homepage = homepage
        self.installed = installed
        self.version = version
        self.blockedBy = blockedBy
        self.restartNeeded = restartNeeded
        self.userApp = userApp
    }

    /// The stores, as a service from before `dsa stores` would have listed them, so the item
    /// still shows its buttons when the service cannot say where they stand.
    public static let defaults: [AltStoreInfo] = [
        AltStoreInfo(id: "onestore", name: "ONE store", package: "com.skt.skaf.A000Z00040",
                     homepage: "https://m.onestore.co.kr/", installed: false, version: ""),
        AltStoreInfo(id: "aurora", name: "Aurora Store", package: "com.aurora.store",
                     homepage: "https://auroraoss.com/", installed: false, version: ""),
        AltStoreInfo(id: "fdroid", name: "F-Droid", package: "org.fdroid.fdroid",
                     homepage: "https://f-droid.org/", installed: false, version: ""),
        AltStoreInfo(id: "microg", name: "microG", package: "com.google.android.gms",
                     homepage: "https://microg.org/", installed: false, version: ""),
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
                                restartNeeded: s.bool("restart_needed"), userApp: s.bool("user_app"))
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

    /// Takes microG out of the system, from the next start of Android, which deletes its accounts
    /// and data. A store is an app and is removed as one.
    func removeMicrog() async throws -> [AltStoreInfo] {
        DsaService.readStores(try await runJson(["stores", "remove", "microg"]))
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
    @Published private var removing = false
    @Published public private(set) var errors: [String: String] = [:]
    /// Run after microG is installed: microG and Google Play take the same package names, so
    /// the Google Play item reads where it stands again.
    public var microgChanged: (() async -> Void)?

    public init(service: DsaService, text: TextSource) {
        self.service = service
        self.text = text
    }

    public var isBusy: Bool { installing != nil || removing }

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
        !isBusy && offersInstall(store) && block(store, allowed: allowed).isEmpty
    }
    /// Whether the row has Install: also for a microG that is an app of the user's.
    public func offersInstall(_ store: AltStoreInfo) -> Bool { !store.installed || store.userApp }
    /// microG that waits for a restart is not there to open yet.
    public func canOpen(_ store: AltStoreInfo) -> Bool { !isBusy && store.installed && !store.restartNeeded }
    /// microG, a part of the system, is removed from its row; a store from the app list.
    public func canRemove(_ store: AltStoreInfo) -> Bool { !isBusy && store.id == "microg" && store.installed }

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
            return store.installed ? text.format("AltStore_WaitsForRestart", store.version)
                : text.get("AltStore_RemovedAtRestart")
        }
        if store.userApp {
            return text.format("AltStore_UserApp", store.version)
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
        guard let store = stores.first(where: { $0.id == id }),
              block(store, allowed: allowed).isEmpty else { return }
        guard !isBusy else { return }
        installing = id
        await change(id) { try await self.service.installStore(id) }
        installing = nil
        await followed(id)
    }

    /// Removes microG, which Android's next start applies and which deletes its accounts and data.
    public func removeMicrog() async {
        guard !isBusy else { return }
        removing = true
        await change("microg") { try await self.service.removeMicrog() }
        removing = false
        await followed("microg")
    }

    private func change(_ id: String, _ run: () async throws -> [AltStoreInfo]) async {
        errors[id] = nil
        do {
            stores = try await run()
        } catch {
            errors[id] = Format.problem(text, error)
        }
    }

    /// Has the Google Play item read where it stands after a change of microG.
    private func followed(_ id: String) async {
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
