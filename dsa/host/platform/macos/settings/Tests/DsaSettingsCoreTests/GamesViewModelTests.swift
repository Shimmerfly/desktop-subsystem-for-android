import XCTest
@testable import DsaSettingsCore

/// The Games page's keep game focus list: what `dsa games` lists, Add app, Remove and Select
/// all, as sent to dsa.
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

    private func model(_ cli: FakeCli) -> GamesViewModel {
        GamesViewModel(service: DsaService(cli: cli), text: KeyText(), stream: cli)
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
        let vm = model(cli)
        await vm.refresh()
        await vm.openPicker()
        vm.release()
        XCTAssertTrue(vm.apps.isEmpty)
        XCTAssertFalse(vm.pickerOpen)
    }
}
