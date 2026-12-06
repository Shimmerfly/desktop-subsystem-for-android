import Foundation

/// One app of the Games page's keep game focus list, or of what Add app offers, as
/// `dsa games` prints it. What the list holds (the installed games and the apps the user
/// added) and its order (games first) are the service's.
public struct GameApp: Equatable, Sendable {
    public var package, label: String
    /// Whether Android calls the app a game; a game is always listed.
    public var game: Bool
    /// Whether the user added the app.
    public var added: Bool
    /// Whether the user may take the app off the list: every app but a game.
    public var removable: Bool
    public var keepFocus: Bool
    public var iconPng: Data
}

/// An app as the Games page lists it.
public struct GameAppRow: Equatable, Identifiable, Sendable {
    public var package, label, detail: String
    public var keepFocus, removable: Bool
    public var icon: Data?
    public var id: String { package }
}

/// An installed app that Add app offers, with whether the user picked it.
public struct GamePickRow: Equatable, Identifiable, Sendable {
    public var package, label: String
    public var picked: Bool
    public var icon: Data?
    public var id: String { package }
}

extension DsaService {
    /// The arguments that print the list again each time an app installed or uninstalled
    /// changes it.
    static let gamesWatchArgs = ["games", "watch", "--json"]

    /// Reads what `dsa games ... --json` prints: `apps`, each with its `package`, `label`,
    /// `game`, `added`, `removable`, `keep_focus` and `icon_png`.
    static func readGames(_ json: Json) -> [GameApp] {
        json["apps"].items.map {
            GameApp(package: $0.string("package"), label: $0.string("label"), game: $0.bool("game"),
                    added: $0.bool("added"), removable: $0.bool("removable"),
                    keepFocus: $0.bool("keep_focus"), iconPng: $0.base64("icon_png"))
        }
        .filter { !$0.package.isEmpty }
    }

    /// One line of `dsa games watch --json`; nil for a line that is not the list.
    static func parseGamesLine(_ line: String) -> [GameApp]? {
        guard let json = try? Json.parse(line), json.isObject, json.has("apps") else {
            return nil
        }
        return readGames(json)
    }

    public func games() async throws -> [GameApp] {
        DsaService.readGames(try await runJson(["games", "list"]))
    }

    public func setGameKeepFocus(_ package: String, _ on: Bool) async throws -> [GameApp] {
        DsaService.readGames(try await runJson(["games", "keep-focus", on ? "on" : "off", package]))
    }

    public func selectAllGames() async throws -> [GameApp] {
        DsaService.readGames(try await runJson(["games", "select-all"]))
    }

    public func addableGames() async throws -> [GameApp] {
        DsaService.readGames(try await runJson(["games", "addable"]))
    }

    public func addGames(_ packages: [String]) async throws -> [GameApp] {
        DsaService.readGames(try await runJson(["games", "add"] + packages))
    }

    public func removeGame(_ package: String) async throws -> [GameApp] {
        DsaService.readGames(try await runJson(["games", "remove", package]))
    }
}

/// The Games page. Its sections are, top to bottom, the game controllers, the keyboard to touch
/// maps, and last game convenience. The controllers section lists every controller this Mac
/// sees, each given to Android or kept away, with its battery and a live input test that
/// follows `dsa gamepads watch`. The key map section lists every app's keyboard to touch map,
/// with its switch, export, import and delete; the maps are made on the game's window itself.
/// Game convenience holds "Keep game focus": the installed games and the apps the user added,
/// each with a switch, games first, off for every app until the user turns it on. "Add app"
/// opens a picker of the other installed apps, searchable by name and package, and adds the
/// ones picked; an added app stays until the user removes it, and a game cannot be removed.
/// "Select all" turns every app of the list on, and pressed again every one off. What the list
/// holds is the service's (`dsa games`); the page only shows it, and follows it as apps are
/// installed and uninstalled. Reading the list never starts Android.
@MainActor
public final class GamesViewModel: ObservableObject {
    private let service: DsaService
    private let text: TextSource
    private let stream: LogStream?

    @Published public private(set) var list: [GameApp]?
    /// What Add app offers while its picker is open; nil while it is closed.
    @Published public private(set) var addable: [GameApp]?
    @Published public private(set) var picked: Set<String> = []
    /// What the user typed in the picker: matched against an app's name and package.
    @Published public var pickerSearch = ""
    @Published public private(set) var error: String?
    @Published public private(set) var isBusy = false

    /// The controllers, each keeping its row while it stays connected.
    @Published public private(set) var controllers: [GamepadRow] = []
    /// Whether a window manager of the user reads the controllers, as dsa last said.
    @Published public private(set) var controllersWatched = false
    /// Whether dsa said what the controllers are since the page was shown.
    @Published public private(set) var controllersRead = false
    /// Every app's key map; nil until read.
    @Published public private(set) var keyMapList: [KeyMapEntry]?
    /// What the last import left out, said under the key maps; nil when it left out nothing.
    @Published public private(set) var keyMapNotice: String?

    public init(service: DsaService, text: TextSource, stream: LogStream? = nil) {
        self.service = service
        self.text = text
        self.stream = stream
    }

    public var hasNone: Bool { list?.isEmpty == true }

    /// Whether every app keeps its focus, so Select all turns every app off.
    public var allOn: Bool { !(list ?? []).isEmpty && (list ?? []).allSatisfy(\.keepFocus) }

    public var apps: [GameAppRow] {
        (list ?? []).map {
            GameAppRow(package: $0.package, label: $0.label.isEmpty ? $0.package : $0.label,
                       detail: text.format($0.game ? "Games_GameDetail" : "Games_AddedDetail", $0.package),
                       keepFocus: $0.keepFocus, removable: $0.removable,
                       icon: $0.iconPng.isEmpty ? nil : $0.iconPng)
        }
    }

    /// Whether the controllers are read and none is connected.
    public var hasNoControllers: Bool { controllersRead && controllersWatched && controllers.isEmpty }

    /// Whether no window manager of the user reads the controllers, so none can be listed.
    public var controllersUnwatched: Bool { controllersRead && !controllersWatched }

    public var keyMaps: [KeyMapRow] {
        (keyMapList ?? []).map {
            KeyMapRow(package: $0.package, label: $0.label.isEmpty ? $0.package : $0.label,
                      detail: text.format("GamesKeyMap_Detail", $0.controls.count,
                                          $0.controls.map(controlLabel).joined(separator: ", ")),
                      on: $0.on, icon: $0.iconPng.isEmpty ? nil : $0.iconPng)
        }
    }

    /// How a control is named in its map's line: its key, or for a mouse view, which takes no
    /// key, what it is with the shortcut that turns it on and its sensitivity. A control the
    /// left button works says it does so only while the mouse view is on.
    private func controlLabel(_ control: KeyMapControl) -> String {
        if control.kind == "mouse-view" {
            return text.format("GamesKeyMap_MouseView", control.label, control.sensitivityText)
        }
        return control.isLeftButton ? text.format("GamesKeyMap_LeftButton", control.label) : control.label
    }

    public var hasNoKeyMaps: Bool { keyMapList?.isEmpty == true }

    public var pickerOpen: Bool { addable != nil }

    /// The apps the picker offers that match the search, in the service's order.
    public var pickerApps: [GamePickRow] {
        let query = pickerSearch.trimmingCharacters(in: .whitespaces)
        return (addable ?? [])
            .filter {
                query.isEmpty || $0.label.localizedCaseInsensitiveContains(query)
                    || $0.package.localizedCaseInsensitiveContains(query)
            }
            .map {
                GamePickRow(package: $0.package, label: $0.label.isEmpty ? $0.package : $0.label,
                            picked: picked.contains($0.package), icon: $0.iconPng.isEmpty ? nil : $0.iconPng)
            }
    }

    /// Whether every installed app is on the list already.
    public var pickerHasNone: Bool { addable?.isEmpty == true }

    /// Whether the picker has apps, but none matches the search.
    public var pickerHasNoMatches: Bool { addable?.isEmpty == false && pickerApps.isEmpty }

    public var canAddPicked: Bool { !picked.isEmpty && !isBusy }

    private func run(_ work: () async throws -> Void) async {
        if isBusy {
            return
        }
        isBusy = true
        do {
            try await work()
            error = nil
        } catch {
            self.error = Format.problem(text, error)
        }
        isBusy = false
    }

    /// Reads the list and its switches, the controllers and the key maps. Each is read even
    /// when another fails, and the first failure is shown.
    public func refresh() async {
        await run {
            var failure: Error?
            do {
                list = try await service.games()
            } catch {
                failure = error
            }
            do {
                applyControllers(try await service.gamepads())
            } catch {
                failure = failure ?? error
            }
            do {
                keyMapList = try await service.keyMaps()
            } catch {
                failure = failure ?? error
            }
            if let failure {
                throw failure
            }
        }
    }

    public func setKeepFocus(_ package: String, _ on: Bool) async {
        await run { list = try await service.setGameKeepFocus(package, on) }
    }

    /// Turns every app of the list on, or every one off when every one is on already.
    public func selectAll() async {
        await run { list = try await service.selectAllGames() }
    }

    /// Takes an app the user added off the list. A game has no Remove.
    public func remove(_ package: String) async {
        await run { list = try await service.removeGame(package) }
    }

    /// Add app: reads the installed apps that are not on the list and opens the picker with
    /// none picked.
    public func openPicker() async {
        await run {
            picked = []
            pickerSearch = ""
            addable = try await service.addableGames()
        }
    }

    public func setPicked(_ package: String, _ on: Bool) {
        if on {
            picked.insert(package)
        } else {
            picked.remove(package)
        }
    }

    /// Adds the apps picked to the list and closes the picker.
    public func addPicked() async {
        // In the picker's order, as the user saw them.
        let packages = (addable ?? []).map(\.package).filter { picked.contains($0) }
        if packages.isEmpty {
            return
        }
        await run {
            list = try await service.addGames(packages)
            closePicker()
        }
    }

    /// Closes the picker without adding anything.
    public func closePicker() {
        addable = nil
        picked = []
        pickerSearch = ""
    }

    /// Takes the list as `dsa games watch` last printed it, after an app was installed or
    /// uninstalled. An open picker reads what it offers again, because that changes too.
    public func applyWatched(_ apps: [GameApp]) async {
        if list == nil || isBusy {
            return
        }
        list = apps
        if pickerOpen, let offered = try? await service.addableGames() {
            addable = offered
            picked = picked.intersection(offered.map(\.package))
        }
    }

    /// Follows the list through `dsa games watch` once, until it ends or the task is
    /// cancelled. The watch prints only when the installed apps change the list, so nothing is
    /// read while nothing changes. Does nothing without a stream.
    public func watchOnce() async throws {
        guard let stream else {
            return
        }
        for try await line in stream.lines(DsaService.gamesWatchArgs) {
            if let apps = DsaService.parseGamesLine(line) {
                await applyWatched(apps)
            }
        }
    }

    /// Follows the list until the task is cancelled. When the watch ends, as it does when the
    /// service restarts, it watches again once `news` says a status: the app's one watch of
    /// the status says one when the service listens again and when Android's state changes,
    /// so a service that is away wakes nothing here.
    public func watch(news: AsyncStream<StatusNews>) async {
        await watchAgainOnStatus(news) { try await self.watchOnce() }
    }

    /// Takes the controllers as dsa last reported them. A controller already shown keeps its
    /// row and only its values change; the list itself changes only when one comes or goes.
    public func applyControllers(_ reported: GamepadList) {
        let keys = reported.controllers.map(\.key)
        if controllers.map(\.key) != keys {
            var kept: [String: GamepadRow] = [:]
            for row in controllers {
                kept[row.key] = row
            }
            controllers = reported.controllers.map { kept[$0.key] ?? GamepadRow(key: $0.key, name: $0.name) }
        }
        for (row, pad) in zip(controllers, reported.controllers) {
            row.update(pad, text)
        }
        if controllersWatched != reported.watched {
            controllersWatched = reported.watched
        }
        if !controllersRead {
            controllersRead = true
        }
    }

    /// Gives Android a controller, or keeps it away.
    public func setControllerAndroid(_ key: String, _ on: Bool) async {
        await run { applyControllers(try await service.setGamepadAndroid(key, on)) }
    }

    /// Runs a controller's motors for a moment.
    public func rumble(_ key: String) async {
        await run { try await service.rumbleGamepad(key) }
    }

    public func setKeyMapOn(_ package: String, _ on: Bool) async {
        await run { keyMapList = try await service.setKeyMapOn(package, on) }
    }

    public func deleteKeyMap(_ package: String) async {
        await run { keyMapList = try await service.deleteKeyMap(package) }
    }

    /// Writes an app's key map to `file`, which the user chose.
    public func exportKeyMap(_ package: String, _ file: String) async {
        await run { try await service.exportKeyMap(package, file) }
    }

    /// Reads a key map from `file`, which the user chose, for the app it names.
    public func importKeyMap(_ file: String) async {
        keyMapNotice = nil
        await run {
            let imported = try await service.importKeyMap(file)
            keyMapList = imported.maps
            // Controls the file held with no key or mouse button were left out: say how many.
            if imported.leftOut > 0 {
                keyMapNotice = text.format("GamesKeyMap_LeftOut", imported.leftOut)
            }
        }
    }

    /// Follows the controllers through `dsa gamepads watch` once, until it ends or the task is
    /// cancelled. The watch prints a line only when a controller comes, goes or moves, so the
    /// input test shows what the controller does without the page asking. Does nothing
    /// without a stream.
    public func watchControllersOnce() async throws {
        guard let stream else {
            return
        }
        for try await line in stream.lines(DsaService.gamepadsWatchArgs) {
            if let reported = DsaService.parseGamepadsLine(line) {
                applyControllers(reported)
            }
        }
    }

    /// Follows the controllers until the task is cancelled. When the watch ends, as it does
    /// when the service restarts, it watches again once `news` says a status, so a service
    /// that is away wakes nothing here.
    public func watchControllers(news: AsyncStream<StatusNews>) async {
        await watchAgainOnStatus(news) { try await self.watchControllersOnce() }
    }

    /// Follows the apps and the controllers together while the page is shown, until the task
    /// is cancelled. Each watch hears the status on a stream of its own (`appsNews` and
    /// `controllersNews`), since a stream has one reader.
    public func watchPage(appsNews: AsyncStream<StatusNews>, controllersNews: AsyncStream<StatusNews>) async {
        async let apps: Void = watch(news: appsNews)
        async let pads: Void = watchControllers(news: controllersNews)
        _ = await (apps, pads)
    }

    /// Lets go of the list, the picker, the controllers, the key maps and their icons, for a
    /// page that is left. The page reads them afresh when it is shown again.
    public func release() {
        if isBusy {
            return
        }
        list = nil
        closePicker()
        controllers = []
        controllersWatched = false
        controllersRead = false
        keyMapList = nil
    }
}
