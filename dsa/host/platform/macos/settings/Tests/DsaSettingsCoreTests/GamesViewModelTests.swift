import XCTest
@testable import DsaSettingsCore

/// The Games page: the controllers `dsa gamepads` lists and follows, the key maps of
/// `dsa keymap`, and the keep game focus list: what `dsa games` lists, Add app, Remove and
/// Select all, as sent to dsa.
@MainActor
final class GamesViewModelTests: XCTestCase {
    private func app(_ package: String, _ label: String, game: Bool, on: Bool, icon: String = "") -> String {
        #"{"package":"\#(package)","label":"\#(label)","game":\#(game),"added":\#(!game),"removable":\#(!game),"keep_focus":\#(on),"icon_png":"\#(icon)"}"#
    }

    private func offered(_ package: String, _ label: String) -> String {
        #"{"package":"\#(package)","label":"\#(label)","game":false,"added":false,"removable":true,"keep_focus":false,"icon_png":"iVBORw=="}"#
    }

    private func list(_ apps: String...) -> String { #"{"apps":[\#(apps.joined(separator: ","))]}"# }

    private func valley(_ on: Bool) -> String { app("com.ustwo.monumentvalley", "Monument Valley", game: true, on: on, icon: "iVBORw==") }

    private func notes(_ on: Bool) -> String { app("com.example.notes", "", game: false, on: on) }

    private func pad(_ key: String, _ name: String, interface: String = "USB", link: String = "wired",
                     battery: String = "null", rumble: Bool = true, android: Bool = true, held: String = "",
                     leftX: Int = 0, rightTrigger: Int = 0) -> String {
        #"{"key":"\#(key)","name":"\#(name)","interface":"\#(interface)","link":"\#(link)","battery_percent":\#(battery),"rumble":\#(rumble),"android":\#(android),"pad_id":0,"state":{"buttons":0,"held":[\#(held)],"left_x":\#(leftX),"left_y":0,"right_x":0,"right_y":0,"left_trigger":0,"right_trigger":\#(rightTrigger)}}"#
    }

    private func pads(watched: Bool, _ controllers: String...) -> String {
        #"{"watched":\#(watched),"controllers":[\#(controllers.joined(separator: ","))]}"#
    }

    private func map(_ package: String, _ label: String, on: Bool, controls: String = "") -> String {
        #"{"package":"\#(package)","label":"\#(label)","icon_png":"iVBORw==","on":\#(on),"controls":[\#(controls)]}"#
    }

    private func maps(_ entries: String...) -> String { #"{"maps":[\#(entries.joined(separator: ","))]}"# }

    private let chessControls = #"{"kind":"tap","label":"Space","keys":["Space"]},{"kind":"joystick","label":"WASD"}"#

    /// The page's model. The page reads the controllers and the key maps with the list, so a
    /// test that does not name them is given none.
    private func model(_ cli: FakeCli, text: TextSource = KeyText()) -> GamesViewModel {
        if cli.answers["gamepads list --json"] == nil {
            cli.answer("gamepads list --json", pads(watched: true))
        }
        if cli.answers["keymap list --json"] == nil {
            cli.answer("keymap list --json", maps())
        }
        if cli.answers["games list --json"] == nil {
            cli.answer("games list --json", list())
        }
        return GamesViewModel(service: DsaService(cli: cli), text: text, stream: cli)
    }

    func test_fr44_the_list_shows_games_and_added_apps_with_keep_focus_off_by_default() async {
        let cli = FakeCli()
        cli.answer("games list --json", list(valley(false), notes(false)))
        let vm = model(cli)
        await vm.refresh()
        XCTAssertNil(vm.error)
        XCTAssertEqual(vm.apps.count, 2)
        XCTAssertEqual(vm.apps[0].label, "Monument Valley")
        XCTAssertEqual(vm.apps[0].detail, "Games_GameDetail")
        XCTAssertFalse(vm.apps[0].removable)
        XCTAssertNotNil(vm.apps[0].icon)
        XCTAssertEqual(vm.apps[1].label, "com.example.notes")
        XCTAssertEqual(vm.apps[1].detail, "Games_AddedDetail")
        XCTAssertTrue(vm.apps[1].removable)
        XCTAssertTrue(vm.apps.allSatisfy { !$0.keepFocus })
        XCTAssertFalse(vm.allOn)
    }

    func test_fr44_add_app_offers_the_apps_not_listed_and_adds_the_ones_picked() async {
        let cli = FakeCli()
        cli.answer("games list --json", list(valley(false)))
        cli.answer("games addable --json", list(offered("com.example.notes", "Notes"), offered("com.example.maps", "Maps")))
        cli.answer("games add com.example.notes com.example.maps --json",
                   list(valley(false), app("com.example.maps", "Maps", game: false, on: false),
                        app("com.example.notes", "Notes", game: false, on: false)))
        let vm = model(cli)
        await vm.refresh()
        await vm.openPicker()
        XCTAssertTrue(vm.pickerOpen)
        XCTAssertFalse(vm.canAddPicked)
        XCTAssertEqual(vm.pickerApps.map(\.package), ["com.example.notes", "com.example.maps"])
        vm.pickerSearch = "map"
        XCTAssertEqual(vm.pickerApps.map(\.label), ["Maps"])
        vm.setPicked("com.example.maps", true)
        vm.pickerSearch = "zzz"
        XCTAssertTrue(vm.pickerHasNoMatches)
        vm.pickerSearch = ""
        vm.setPicked("com.example.notes", true)
        XCTAssertTrue(vm.canAddPicked)
        await vm.addPicked()
        XCTAssertTrue(cli.called("games add com.example.notes com.example.maps --json"))
        XCTAssertFalse(vm.pickerOpen)
        XCTAssertEqual(vm.apps.count, 3)
    }

    func test_fr44_an_added_app_can_be_removed_and_a_game_cannot() async {
        let cli = FakeCli()
        cli.answer("games list --json", list(valley(true), notes(true)))
        cli.answer("games remove com.example.notes --json", list(valley(true)))
        let vm = model(cli)
        await vm.refresh()
        XCTAssertFalse(vm.apps[0].removable)
        await vm.remove("com.example.notes")
        XCTAssertEqual(vm.apps.map(\.package), ["com.ustwo.monumentvalley"])
    }

    func test_fr44_select_all_turns_every_app_on_and_pressed_again_off() async {
        let cli = FakeCli()
        cli.answer("games list --json", list(valley(true), notes(false)))
        cli.answer("games select-all --json", list(valley(true), notes(true)))
        let vm = model(cli)
        await vm.refresh()
        XCTAssertFalse(vm.allOn)
        await vm.selectAll()
        XCTAssertTrue(vm.allOn)
        cli.answer("games select-all --json", list(valley(false), notes(false)))
        await vm.selectAll()
        XCTAssertTrue(vm.apps.allSatisfy { !$0.keepFocus })
    }

    func test_fr44_the_list_follows_the_apps_as_they_are_installed_and_uninstalled() async throws {
        let cli = FakeCli()
        cli.answer("games list --json", list(valley(false), notes(false)))
        cli.streams["games watch --json"] = ["not json", list(notes(true))]
        let vm = model(cli)
        await vm.refresh()
        try await vm.watchOnce()
        XCTAssertEqual(vm.apps.map(\.package), ["com.example.notes"])
        XCTAssertTrue(vm.apps[0].keepFocus)
        XCTAssertNil(DsaService.parseGamesLine(#"{"event":"other"}"#))
    }

    func test_nfr1_the_games_page_lets_go_of_its_list_and_picker_when_left() async {
        let cli = FakeCli()
        cli.answer("games list --json", list(valley(false)))
        cli.answer("games addable --json", list(offered("com.example.notes", "Notes")))
        cli.answer("gamepads list --json", pads(watched: true, pad("usb:1", "Pad")))
        cli.answer("keymap list --json", maps(map("com.example.chess", "Chess", on: true, controls: chessControls)))
        let vm = model(cli)
        await vm.refresh()
        await vm.openPicker()
        XCTAssertEqual(vm.controllers.count, 1)
        XCTAssertEqual(vm.keyMaps.count, 1)
        vm.release()
        XCTAssertTrue(vm.apps.isEmpty)
        XCTAssertFalse(vm.pickerOpen)
        // The controllers, the maps and their icons go too, and no note claims there are none.
        XCTAssertTrue(vm.controllers.isEmpty)
        XCTAssertTrue(vm.keyMaps.isEmpty)
        XCTAssertNil(vm.keyMapList)
        XCTAssertFalse(vm.hasNoKeyMaps)
        XCTAssertFalse(vm.hasNoControllers)
        XCTAssertFalse(vm.controllersUnwatched)
    }

    func test_fr44_controllers_are_read_from_dsa_gamepads_list_with_their_battery_and_values() async throws {
        let cli = FakeCli()
        cli.answer("gamepads list --json", pads(
            watched: true,
            pad("usb:1", "Xbox Wireless Controller", held: #""A","LB""#, leftX: -32768, rightTrigger: 255),
            pad("bt:2", "DualSense", interface: "Bluetooth LE", link: "bluetooth", battery: "80", rumble: false,
                android: false)))
        let vm = model(cli, text: try LanguageText("en"))
        await vm.refresh()
        XCTAssertNil(vm.error)
        XCTAssertTrue(cli.called("gamepads list --json"))
        XCTAssertEqual(vm.controllers.map(\.key), ["usb:1", "bt:2"])
        XCTAssertFalse(vm.hasNoControllers)
        XCTAssertFalse(vm.controllersUnwatched)

        let wired = vm.controllers[0]
        XCTAssertEqual(wired.name, "Xbox Wireless Controller")
        XCTAssertEqual(wired.detail, "USB · Wired")
        // A controller that does not say its charge has no battery line.
        XCTAssertFalse(wired.hasBattery)
        XCTAssertEqual(wired.values, "Buttons: A LB\nLeft stick -32768, 0 · Right stick 0, 0\nTriggers 0, 255")
        XCTAssertTrue(wired.android)
        XCTAssertTrue(wired.rumble)

        let wireless = vm.controllers[1]
        XCTAssertEqual(wireless.detail, "Bluetooth LE · Bluetooth")
        XCTAssertTrue(wireless.hasBattery)
        XCTAssertEqual(wireless.battery, "Battery about 80%")
        XCTAssertEqual(wireless.values, "Buttons: none\nLeft stick 0, 0 · Right stick 0, 0\nTriggers 0, 0")
        XCTAssertFalse(wireless.android)
        XCTAssertFalse(wireless.rumble)
    }

    func test_fr44_a_controller_of_another_link_or_no_interface_says_only_its_link() async throws {
        let cli = FakeCli()
        cli.answer("gamepads list --json", pads(
            watched: true, pad("a", "A", interface: "", link: "wireless"), pad("b", "B", interface: "HID", link: "serial")))
        let vm = model(cli, text: try LanguageText("en"))
        await vm.refresh()
        XCTAssertEqual(vm.controllers.map(\.detail), ["Wireless", "HID · Connection unknown"])
    }

    func test_fr44_no_controller_connected_gives_the_none_note() async {
        let cli = FakeCli()
        cli.answer("gamepads list --json", pads(watched: true))
        let vm = model(cli)
        XCTAssertFalse(vm.hasNoControllers, "nothing is said before the controllers are read")
        await vm.refresh()
        XCTAssertTrue(vm.hasNoControllers)
        XCTAssertFalse(vm.controllersUnwatched)
    }

    func test_fr44_unwatched_controllers_give_the_unwatched_note_and_not_the_none_note() async {
        let cli = FakeCli()
        cli.answer("gamepads list --json", pads(watched: false))
        let vm = model(cli)
        await vm.refresh()
        XCTAssertNil(vm.error)
        XCTAssertTrue(vm.controllersUnwatched)
        XCTAssertFalse(vm.hasNoControllers)
        XCTAssertTrue(vm.controllers.isEmpty)
    }

    func test_fr44_a_controller_keeps_its_row_when_a_watch_line_changes_only_its_values() async throws {
        let cli = FakeCli()
        cli.answer("gamepads list --json", pads(watched: true, pad("usb:1", "Pad")))
        cli.streams["gamepads watch --json"] = [
            "not json",
            #"{"event":"other"}"#,
            pads(watched: true, pad("usb:1", "Pad", held: #""B""#, leftX: 1200)),
        ]
        let vm = model(cli, text: try LanguageText("en"))
        await vm.refresh()
        let row = vm.controllers[0]
        try await vm.watchControllersOnce()
        XCTAssertTrue(cli.called("gamepads watch --json"))
        XCTAssertTrue(vm.controllers[0] === row, "the row the user looks at stays")
        XCTAssertEqual(vm.controllers.count, 1)
        XCTAssertEqual(row.values, "Buttons: B\nLeft stick 1200, 0 · Right stick 0, 0\nTriggers 0, 0")
        XCTAssertNil(DsaService.parseGamepadsLine(#"{"event":"other"}"#))

        // A controller that comes gets a row of its own; the one there keeps its row.
        cli.streams["gamepads watch --json"] = [pads(watched: true, pad("usb:1", "Pad"), pad("bt:2", "DualSense"))]
        try await vm.watchControllersOnce()
        XCTAssertEqual(vm.controllers.map(\.key), ["usb:1", "bt:2"])
        XCTAssertTrue(vm.controllers[0] === row)
    }

    func test_fr44_nfr3_a_controllers_watch_that_ended_starts_again_only_on_a_status() async {
        let cli = FakeCli()
        cli.streams["gamepads watch --json"] = [pads(watched: true, pad("usb:1", "Pad"))]
        let vm = model(cli)
        let (news, said) = AsyncStream<StatusNews>.makeStream()
        let status = DsaService.parseStatusLine(#"{"event":"status","state":"Active","start_button":"restart"}"#)!
        said.yield(.settings)
        said.yield(.unreachable("away"))
        said.yield(status)
        said.yield(.androidVersions)
        said.finish()
        await vm.watchControllers(news: news)
        // Once at once, once after the one status; nothing else, and no timer, starts it.
        let watches = cli.calls.filter { $0.joined(separator: " ") == "gamepads watch --json" }
        XCTAssertEqual(watches.count, 2)
        XCTAssertEqual(vm.controllers.map(\.key), ["usb:1"])
    }

    func test_fr44_the_android_switch_and_rumble_go_through_dsa_gamepads() async {
        let cli = FakeCli()
        cli.answer("gamepads list --json", pads(watched: true, pad("usb:1", "Pad")))
        cli.answer("gamepads android usb:1 off --json", pads(watched: true, pad("usb:1", "Pad", android: false)))
        cli.answer("gamepads android usb:1 on --json", pads(watched: true, pad("usb:1", "Pad", android: true)))
        cli.answer("gamepads rumble usb:1 --json", #"{"rumbled":"usb:1"}"#)
        let vm = model(cli)
        await vm.refresh()
        let row = vm.controllers[0]
        await vm.setControllerAndroid("usb:1", false)
        XCTAssertTrue(cli.called("gamepads android usb:1 off --json"))
        XCTAssertFalse(row.android)
        XCTAssertTrue(vm.controllers[0] === row)
        await vm.setControllerAndroid("usb:1", true)
        XCTAssertTrue(cli.called("gamepads android usb:1 on --json"))
        XCTAssertTrue(row.android)
        await vm.rumble("usb:1")
        XCTAssertTrue(cli.called("gamepads rumble usb:1 --json"))
        XCTAssertNil(vm.error)
    }

    func test_fr44_key_maps_are_listed_with_their_controls_and_turned_on_and_off() async throws {
        let cli = FakeCli()
        cli.answer("keymap list --json", maps(map("com.example.chess", "Chess", on: false, controls: chessControls),
                                             map("com.example.racer", "", on: true)))
        cli.answer("keymap on com.example.chess --json", maps(map("com.example.chess", "Chess", on: true, controls: chessControls),
                                                             map("com.example.racer", "", on: true)))
        cli.answer("keymap off com.example.racer --json", maps(map("com.example.chess", "Chess", on: true, controls: chessControls),
                                                              map("com.example.racer", "", on: false)))
        let vm = model(cli, text: try LanguageText("en"))
        await vm.refresh()
        XCTAssertTrue(cli.called("keymap list --json"))
        XCTAssertFalse(vm.hasNoKeyMaps)
        XCTAssertEqual(vm.keyMaps.map(\.package), ["com.example.chess", "com.example.racer"])
        XCTAssertEqual(vm.keyMaps[0].label, "Chess")
        XCTAssertEqual(vm.keyMaps[0].detail, "2 controls: Space, WASD")
        XCTAssertNotNil(vm.keyMaps[0].icon)
        XCTAssertFalse(vm.keyMaps[0].on)
        // A map whose app has no name shows its package.
        XCTAssertEqual(vm.keyMaps[1].label, "com.example.racer")
        await vm.setKeyMapOn("com.example.chess", true)
        XCTAssertTrue(cli.called("keymap on com.example.chess --json"))
        XCTAssertTrue(vm.keyMaps[0].on)
        await vm.setKeyMapOn("com.example.racer", false)
        XCTAssertTrue(cli.called("keymap off com.example.racer --json"))
        XCTAssertFalse(vm.keyMaps[1].on)
        XCTAssertNil(vm.error)
    }

    func test_fr44_a_mouse_view_is_listed_with_its_shortcut_and_sensitivity() async throws {
        let controls = #"{"kind":"tap","label":"Space"},{"kind":"mouse-view","label":"⇧⌘M","sensitivity":1.5}"#
        let cli = FakeCli()
        cli.answer("keymap list --json", maps(map("com.example.shooter", "Shooter", on: true, controls: controls)))
        let vm = model(cli, text: try LanguageText("en"))
        await vm.refresh()
        XCTAssertEqual(vm.keyMaps[0].detail, "2 controls: Space, Mouse view (⇧⌘M, sensitivity ×1.5)")
        XCTAssertEqual(KeyMapControl(kind: "mouse-view", label: "", sensitivity: 0.25).sensitivityText, "0.25")
        XCTAssertEqual(KeyMapControl(kind: "mouse-view", label: "", sensitivity: 2).sensitivityText, "2")
    }

    func test_fr44_a_left_button_control_says_it_works_with_the_mouse_view() async throws {
        let controls = #"{"kind":"repeat","label":"LMB","mouse_button":1},{"kind":"tap","label":"RMB","mouse_button":2},"#
            + #"{"kind":"mouse-view","label":"⇧⌘M","sensitivity":1}"#
        let cli = FakeCli()
        cli.answer("keymap list --json", maps(map("com.example.shooter", "Shooter", on: true, controls: controls)))
        let vm = model(cli, text: try LanguageText("en"))
        await vm.refresh()
        XCTAssertEqual(vm.keyMaps[0].detail,
                       "3 controls: LMB (only while the mouse view is on), RMB, Mouse view (⇧⌘M, sensitivity ×1)")
    }

    func test_fr44_key_maps_are_imported_exported_and_deleted_through_dsa_keymap() async {
        let file = "/Users/me/Documents/com.example.chess.keymap.json"
        let cli = FakeCli()
        cli.answer("keymap list --json", maps())
        cli.answer("keymap import \(file) --json", maps(map("com.example.chess", "Chess", on: true, controls: chessControls)))
        cli.answer("keymap export com.example.chess \(file) --json", #"{"exported":"com.example.chess"}"#)
        cli.answer("keymap delete com.example.chess --json", maps())
        let vm = model(cli)
        await vm.refresh()
        XCTAssertTrue(vm.hasNoKeyMaps)
        await vm.importKeyMap(file)
        XCTAssertTrue(cli.called("keymap import \(file) --json"))
        XCTAssertEqual(vm.keyMaps.map(\.package), ["com.example.chess"])
        XCTAssertFalse(vm.hasNoKeyMaps)
        await vm.exportKeyMap("com.example.chess", file)
        XCTAssertTrue(cli.called("keymap export com.example.chess \(file) --json"))
        XCTAssertNil(vm.error)
        await vm.deleteKeyMap("com.example.chess")
        XCTAssertTrue(cli.called("keymap delete com.example.chess --json"))
        XCTAssertTrue(vm.hasNoKeyMaps)
    }

    func test_fr44_an_import_that_left_out_controls_without_a_key_says_how_many() async throws {
        let cli = FakeCli()
        cli.answer("keymap list --json", maps())
        let chess = map("com.example.chess", "Chess", on: true, controls: chessControls)
        cli.answer("keymap import /Users/me/old.json --json", #"{"maps":["# + chess + #"],"left_out":2}"#)
        cli.answer("keymap import /Users/me/chess.json --json", #"{"maps":["# + chess + #"],"left_out":0}"#)
        let vm = model(cli, text: try LanguageText("en"))
        await vm.refresh()
        XCTAssertNil(vm.keyMapNotice)
        await vm.importKeyMap("/Users/me/old.json")
        XCTAssertNil(vm.error)
        XCTAssertEqual(vm.keyMaps.map(\.package), ["com.example.chess"])
        XCTAssertEqual(vm.keyMapNotice, "Left out 2 controls with no key or mouse button, which would do nothing.")
        // The next import that leaves out nothing takes the notice away.
        await vm.importKeyMap("/Users/me/chess.json")
        XCTAssertNil(vm.keyMapNotice)
    }

    func test_fr44_a_refused_import_shows_why_and_keeps_the_maps() async {
        let cli = FakeCli()
        cli.answer("keymap list --json", maps(map("com.example.chess", "Chess", on: true, controls: chessControls)))
        cli.fail("keymap import /Users/me/bad.json --json", "dsa: this is not a DSA key map file")
        let vm = model(cli)
        await vm.refresh()
        await vm.importKeyMap("/Users/me/bad.json")
        XCTAssertNotNil(vm.error)
        XCTAssertEqual(vm.keyMaps.count, 1)
    }

    func test_fr44_refresh_reads_the_list_the_controllers_and_the_maps_even_when_one_fails() async {
        let cli = FakeCli()
        cli.fail("games list --json", "dsa: cannot reach the DSA service")
        cli.answer("gamepads list --json", pads(watched: true, pad("usb:1", "Pad")))
        cli.answer("keymap list --json", maps(map("com.example.chess", "Chess", on: true)))
        let vm = model(cli)
        await vm.refresh()
        XCTAssertNotNil(vm.error)
        XCTAssertEqual(vm.controllers.count, 1)
        XCTAssertEqual(vm.keyMaps.count, 1)
    }
}
