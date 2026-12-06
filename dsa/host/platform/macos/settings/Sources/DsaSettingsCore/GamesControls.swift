import Foundation

/// A controller's buttons, sticks and triggers at one moment, as `dsa gamepads` reports them:
/// the sticks from -32768 to 32767, the triggers from 0 to 255.
public struct GamepadInput: Equatable, Sendable {
    public var held: [String]
    public var leftX, leftY, rightX, rightY, leftTrigger, rightTrigger: Int
}

/// One controller this Mac sees, whether Android has it or not.
public struct Gamepad: Equatable, Sendable {
    public var key, name, interface, link: String
    /// The charge in percent, or nil when the controller does not say.
    public var battery: Int?
    public var rumble, android: Bool
    public var input: GamepadInput
}

/// The controllers, and whether a window manager of the user reads them now.
public struct GamepadList: Equatable, Sendable {
    public var watched: Bool
    public var controllers: [Gamepad]
}

/// One control of a key map, as the Games page names it. A `mouse-view` takes no key: its
/// label is the shortcut that turns it on.
public struct KeyMapControl: Equatable, Sendable {
    public var kind, label: String
    /// A mouse view's touch pixels for each count of the mouse; 0 for the other kinds.
    public var sensitivity: Double = 0
    /// The mouse button that works it, as a bit (1 is the left one, which works it only while
    /// the mouse view is on); 0 for a key.
    public var mouseButton: Int = 0

    public init(kind: String, label: String, sensitivity: Double = 0, mouseButton: Int = 0) {
        self.kind = kind
        self.label = label
        self.sensitivity = sensitivity
        self.mouseButton = mouseButton
    }

    /// Whether the left button works it, which it does only while the mouse view is on.
    public var isLeftButton: Bool { mouseButton == 1 }

    /// The sensitivity as the page writes it: "1.5", with no needless zeros.
    public var sensitivityText: String {
        let hundredths = max(0, Int((sensitivity * 100).rounded()))
        let (whole, part) = (hundredths / 100, hundredths % 100)
        if part == 0 {
            return "\(whole)"
        }
        if part % 10 == 0 {
            return "\(whole).\(part / 10)"
        }
        return "\(whole)." + (part < 10 ? "0\(part)" : "\(part)")
    }
}

/// One app's keyboard to touch map.
public struct KeyMapEntry: Equatable, Sendable {
    public var package, label: String
    public var iconPng: Data
    public var on: Bool
    public var controls: [KeyMapControl]
}

/// What an import gave: every map then, and how many of the file's controls were left out
/// because they had no key or mouse button and would do nothing.
public struct KeyMapImport: Equatable, Sendable {
    public var maps: [KeyMapEntry]
    public var leftOut: Int
}

/// An app's key map as the Games page lists it.
public struct KeyMapRow: Equatable, Identifiable, Sendable {
    public var package, label, detail: String
    public var on: Bool
    public var icon: Data?
    public var id: String { package }
}

/// A controller as the Games page shows it. It stays the same object while the controller
/// stays connected, so its live values change in place and the row the user is looking at is
/// not drawn again.
@MainActor
public final class GamepadRow: ObservableObject, Identifiable {
    public let key: String
    public let name: String
    /// How it is connected: its interface and link.
    @Published public private(set) var detail = ""
    /// Its battery, or empty when it does not say.
    @Published public private(set) var battery = ""
    /// Its buttons, sticks and triggers now, for the input test.
    @Published public private(set) var values = ""
    /// Whether the user gives it to Android.
    @Published public private(set) var android = false
    /// Whether it can vibrate, which the test offers.
    @Published public private(set) var rumble = false

    public nonisolated var id: String { key }

    public var hasBattery: Bool { !battery.isEmpty }

    init(key: String, name: String) {
        self.key = key
        self.name = name
    }

    /// Takes what dsa last reported. A value that did not change is not set again, so a row
    /// redraws only for what moved.
    func update(_ pad: Gamepad, _ text: TextSource) {
        let link: String
        switch pad.link {
        case "wired": link = text.get("GamesControllerLink_Wired")
        case "wireless": link = text.get("GamesControllerLink_Wireless")
        case "bluetooth": link = text.get("GamesControllerLink_Bluetooth")
        default: link = text.get("GamesControllerLink_Unknown")
        }
        let detail = pad.interface.isEmpty ? link : text.format("GamesController_Detail", pad.interface, link)
        let battery = pad.battery.map { text.format("GamesController_Battery", $0) } ?? ""
        let input = pad.input
        let held = input.held.isEmpty ? text.get("GamesControllerTest_NoButtons") : input.held.joined(separator: " ")
        let values = text.format("GamesControllerTest_Values", held, input.leftX, input.leftY,
                                 input.rightX, input.rightY, input.leftTrigger, input.rightTrigger)
        if self.detail != detail {
            self.detail = detail
        }
        if self.battery != battery {
            self.battery = battery
        }
        if self.values != values {
            self.values = values
        }
        if android != pad.android {
            android = pad.android
        }
        if rumble != pad.rumble {
            rumble = pad.rumble
        }
    }
}

/// The Games page's controllers and key maps: `dsa gamepads` and `dsa keymap`.
extension DsaService {
    /// The arguments that print the controllers again each time they change.
    static let gamepadsWatchArgs = ["gamepads", "watch", "--json"]

    /// Reads what `dsa gamepads ... --json` prints: `watched` and `controllers`, each with its
    /// `key`, `name`, `interface`, `link`, `battery_percent` (null when unknown), `rumble`,
    /// `android` and `state`.
    static func readGamepads(_ json: Json) -> GamepadList {
        GamepadList(
            watched: json.bool("watched"),
            controllers: json["controllers"].items
                .filter(\.isObject)
                .map { pad in
                    let state = pad["state"]
                    let input = GamepadInput(
                        held: state.strings("held"),
                        leftX: state.int("left_x"), leftY: state.int("left_y"),
                        rightX: state.int("right_x"), rightY: state.int("right_y"),
                        leftTrigger: state.int("left_trigger"), rightTrigger: state.int("right_trigger"))
                    return Gamepad(key: pad.string("key"), name: pad.string("name"),
                                   interface: pad.string("interface"), link: pad.string("link"),
                                   battery: pad["battery_percent"].number?.intValue,
                                   rumble: pad.bool("rumble"), android: pad.bool("android"), input: input)
                }
                .filter { !$0.key.isEmpty })
    }

    /// One line of `dsa gamepads watch --json`; nil for a line that is not the list.
    static func parseGamepadsLine(_ line: String) -> GamepadList? {
        guard let json = try? Json.parse(line), json.isObject, json.has("controllers") || json.has("watched") else {
            return nil
        }
        return readGamepads(json)
    }

    /// The controllers this Mac sees.
    public func gamepads() async throws -> GamepadList {
        DsaService.readGamepads(try await runJson(["gamepads", "list"]))
    }

    /// Gives Android the controller of `key`, or keeps it away.
    public func setGamepadAndroid(_ key: String, _ on: Bool) async throws -> GamepadList {
        DsaService.readGamepads(try await runJson(["gamepads", "android", key, on ? "on" : "off"]))
    }

    /// Runs the controller's motors for a moment.
    public func rumbleGamepad(_ key: String) async throws {
        _ = try await runJson(["gamepads", "rumble", key])
    }

    /// Reads what `dsa keymap ... --json` prints: `maps`, each with its `package`, `label`,
    /// `icon_png`, `on` and `controls`.
    static func readKeyMaps(_ json: Json) -> [KeyMapEntry] {
        json["maps"].items
            .filter(\.isObject)
            .map { map in
                KeyMapEntry(package: map.string("package"), label: map.string("label"),
                            iconPng: map.base64("icon_png"), on: map.bool("on"),
                            controls: map["controls"].items.filter(\.isObject).map {
                                KeyMapControl(kind: $0.string("kind"), label: $0.string("label"),
                                              sensitivity: $0["sensitivity"].number?.doubleValue ?? 0,
                                              mouseButton: $0["mouse_button"].number?.intValue ?? 0)
                            })
            }
            .filter { !$0.package.isEmpty }
    }

    /// Every app's key map.
    public func keyMaps() async throws -> [KeyMapEntry] {
        DsaService.readKeyMaps(try await runJson(["keymap", "list"]))
    }

    /// Turns an app's key map on or off.
    public func setKeyMapOn(_ package: String, _ on: Bool) async throws -> [KeyMapEntry] {
        DsaService.readKeyMaps(try await runJson(["keymap", on ? "on" : "off", package]))
    }

    /// Removes an app's key map.
    public func deleteKeyMap(_ package: String) async throws -> [KeyMapEntry] {
        DsaService.readKeyMaps(try await runJson(["keymap", "delete", package]))
    }

    /// Writes an app's key map to `file`.
    public func exportKeyMap(_ package: String, _ file: String) async throws {
        _ = try await runJson(["keymap", "export", package, file])
    }

    /// Reads a key map from `file` for the app it names, and gives every map then, with how
    /// many of its controls it left out.
    public func importKeyMap(_ file: String) async throws -> KeyMapImport {
        let json = try await runJson(["keymap", "import", file])
        return KeyMapImport(maps: DsaService.readKeyMaps(json), leftOut: json.int("left_out"))
    }
}
