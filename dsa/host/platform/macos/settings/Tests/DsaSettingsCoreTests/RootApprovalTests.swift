import XCTest
@testable import DsaSettingsCore

/// Who approves this account's root requests: an administrator (the default) or only the
/// account's owner, chosen beside the root elevation switch.
@MainActor
final class RootApprovalTests: XCTestCase {
    private let onAdmin = #"{"render_gpu":"display","root_elevation":true,"root_approval":"admin"}"#
    private let onOwner = #"{"render_gpu":"display","root_elevation":true,"root_approval":"owner"}"#

    func test_fr35_owner_mode_needs_one_admin_approval_and_is_the_accounts_own_choice() async {
        let cli = FakeCli()
        cli.answer("settings --json", onAdmin)
        cli.answer("settings set root-approval owner --json", onOwner)
        cli.answer("settings set root-approval admin --json", onAdmin)
        let settings = SettingsViewModel(service: DsaService(cli: cli), text: KeyText())
        await settings.load()
        XCTAssertEqual(settings.rootApproval, "admin")
        XCTAssertEqual(settings.rootApprovalIndex, 0)
        XCTAssertEqual(settings.rootApprovalChoices, ["RootApproval_Admin", "RootApproval_Owner"])
        // Not an administrator, and still the account's own to change while the feature is on.
        XCTAssertTrue(settings.canChangeRootApproval)

        await settings.setRootApproval(1)
        XCTAssertNil(settings.error)
        XCTAssertEqual(settings.rootApproval, "owner")
        XCTAssertTrue(cli.called("settings set root-approval owner --json"))

        await settings.setRootApproval(0)
        XCTAssertEqual(settings.rootApproval, "admin")
        // Choosing what is chosen sends nothing.
        let calls = cli.calls.count
        await settings.setRootApproval(0)
        XCTAssertEqual(cli.calls.count, calls)
    }

    func test_fr35_the_mode_waits_for_root_elevation_to_be_on() async {
        let cli = FakeCli()
        cli.answer("settings --json", #"{"render_gpu":"display"}"#)
        let settings = SettingsViewModel(service: DsaService(cli: cli), text: KeyText())
        await settings.load()
        // A service from before the mode: admin.
        XCTAssertEqual(settings.rootApproval, "admin")
        XCTAssertFalse(settings.canChangeRootApproval)
    }
}
