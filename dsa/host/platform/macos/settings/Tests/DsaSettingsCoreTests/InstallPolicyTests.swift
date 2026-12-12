import XCTest
@testable import DsaSettingsCore

/// Advanced > Management: how apps may be installed in Android (the install mode and the
/// allowlist of signing certificates), the settings the organization's policy decides and locks,
/// and the dropped APK the install policy refuses.
@MainActor
final class InstallPolicyTests: XCTestCase {
    private let sha = String(repeating: "ab", count: 32)
    private var colons: String { (0..<32).map { _ in "AB" }.joined(separator: ":") }

    private let openJson = #"{"render_gpu":"display","install_policy":"open","install_allowlist":[],"managed":[],"alternative_stores_allowed":true,"google_play_allowed":true}"#

    private func settings(_ json: String, administrator: Bool = false) async -> (FakeCli, SettingsViewModel) {
        let cli = FakeCli()
        cli.answer("settings --json", json)
        let vm = SettingsViewModel(service: DsaService(cli: cli), text: KeyText())
        vm.isAdministrator = administrator
        await vm.load()
        return (cli, vm)
    }

    func test_fr45_the_install_mode_is_chosen_with_a_line_on_what_each_lets_through() async {
        let (cli, vm) = await settings(openJson)
        XCTAssertEqual(vm.installPolicy, "open")
        XCTAssertEqual(vm.installPolicyIndex, 0)
        XCTAssertEqual(SettingsViewModel.installPolicies, ["open", "no-sideload", "allowlist"])
        XCTAssertEqual(vm.installPolicyChoices, ["InstallPolicy_Open", "InstallPolicy_NoSideload", "InstallPolicy_Allowlist"])
        XCTAssertEqual(vm.installPolicyDescriptions,
                       ["InstallPolicy_OpenDescription", "InstallPolicy_NoSideloadDescription", "InstallPolicy_AllowlistDescription"])
        XCTAssertTrue(vm.canChangeInstallPolicy)

        cli.answer("settings set install-policy no-sideload --json", openJson.replacingOccurrences(of: #""open""#, with: #""no-sideload""#))
        await vm.setInstallPolicy(1)
        XCTAssertNil(vm.installPolicyError)
        XCTAssertEqual(vm.installPolicy, "no-sideload")
        XCTAssertEqual(vm.installPolicyIndex, 1)
        XCTAssertEqual(vm.installPolicyDescription, "InstallPolicy_NoSideloadDescription")
        XCTAssertFalse(vm.isChangingInstallPolicy)

        // Choosing what is chosen sends nothing.
        let calls = cli.calls.count
        await vm.setInstallPolicy(1)
        XCTAssertEqual(cli.calls.count, calls)
    }

    func test_fr45_allowlist_entries_are_checked_before_they_are_sent() async {
        let (cli, vm) = await settings(openJson)
        XCTAssertFalse(vm.hasInstallAllowlist)

        // Not 64 hex digits: nothing is sent, and the section says what an entry takes.
        let short = await vm.addAllowlistEntry("12345")
        XCTAssertFalse(short)
        XCTAssertEqual(vm.installPolicyError, "InstallAllowlist_Invalid")
        XCTAssertFalse(cli.calls.contains { $0.contains("install-allowlist-add") })

        // With the colons keytool prints, and a package: sent as the digits and the package.
        let added = openJson.replacingOccurrences(of: #""install_allowlist":[]"#,
                                              with: #""install_allowlist":["\#(sha) com.example.notes"]"#)
        cli.answer("settings set install-allowlist-add \(sha) com.example.notes --json", added)
        let copied = await vm.addAllowlistEntry("  \(colons)   com.example.notes ")
        XCTAssertTrue(copied)
        XCTAssertNil(vm.installPolicyError)
        XCTAssertEqual(vm.installAllowlist, ["\(sha) com.example.notes"])

        // Removed as the list shows it.
        cli.answer("settings set install-allowlist-remove \(sha) com.example.notes --json", openJson)
        await vm.removeAllowlistEntry("\(sha) com.example.notes")
        XCTAssertTrue(cli.called("settings set install-allowlist-remove \(sha) com.example.notes --json"))
        XCTAssertEqual(vm.installAllowlist, [])
    }

    func test_fr45_allowlist_entries_read_in_the_forms_people_copy_them_in() {
        XCTAssertEqual(SettingsViewModel.allowlistEntry(sha), sha)
        XCTAssertEqual(SettingsViewModel.allowlistEntry(sha.uppercased()), sha)
        XCTAssertEqual(SettingsViewModel.allowlistEntry(colons), sha)
        XCTAssertEqual(SettingsViewModel.allowlistEntry("\(colons) org.example_1.app"), "\(sha) org.example_1.app")
        // Too short, not hex, colons in odd places, a package that is not one, three words.
        XCTAssertNil(SettingsViewModel.allowlistEntry(String(sha.dropLast())))
        XCTAssertNil(SettingsViewModel.allowlistEntry(String(repeating: "zz", count: 32)))
        XCTAssertNil(SettingsViewModel.allowlistEntry("ABC:" + String(colons.dropFirst(3))))
        XCTAssertNil(SettingsViewModel.allowlistEntry("\(sha) com..example"))
        XCTAssertNil(SettingsViewModel.allowlistEntry("\(sha) com.example/notes"))
        XCTAssertNil(SettingsViewModel.allowlistEntry("\(sha) com.example extra"))
        XCTAssertNil(SettingsViewModel.allowlistEntry(""))
    }

    func test_fr45_loosening_waits_for_approval_and_a_refusal_shows_dsas_reason() async {
        let strict = openJson.replacingOccurrences(of: #""open""#, with: #""allowlist""#)
        let (cli, vm) = await settings(strict)
        cli.fail("settings set install-policy open --json",
                 "dsa: loosening the app install policy needs one approval of the computer's administrators, and it was not given: cancelled")
        await vm.setInstallPolicy(0)
        XCTAssertEqual(
            vm.installPolicyError,
            "loosening the app install policy needs one approval of the computer's administrators, and it was not given: cancelled")
        // The mode stays as the service last reported it.
        XCTAssertEqual(vm.installPolicy, "allowlist")
        XCTAssertFalse(vm.isBusy)
    }

    func test_fr45_a_service_from_before_the_policy_reads_as_open_and_nothing_managed() async {
        let (_, vm) = await settings(#"{"render_gpu":"display","developer_mode":false}"#, administrator: true)
        XCTAssertEqual(vm.installPolicy, "open")
        XCTAssertEqual(vm.installAllowlist, [])
        XCTAssertTrue(vm.alternativeStoresAllowed)
        XCTAssertTrue(vm.googlePlayAllowed)
        XCTAssertFalse(vm.installPolicyManaged)
        XCTAssertTrue(vm.canChangeInstallPolicy)
        XCTAssertTrue(vm.canChangeInstallAllowlist)
        XCTAssertTrue(vm.canChangeRootElevation)
        XCTAssertTrue(vm.canChangeDeveloperMode)
    }

    func test_fr45_managed_settings_are_locked() async {
        let managed = #"{"render_gpu":"display","install_policy":"no-sideload","install_allowlist":["\#(sha)"],"root_elevation":true,"managed":["install-policy","install-allowlist","root-elevation","root-approval","developer-mode","alternative-stores","google-play"],"alternative_stores_allowed":false,"google_play_allowed":false}"#
        let (cli, vm) = await settings(managed, administrator: true)
        for name in ["install-policy", "install-allowlist", "root-elevation", "root-approval", "developer-mode"] {
            XCTAssertTrue(vm.isManaged(name), name)
        }
        XCTAssertFalse(vm.canChangeInstallPolicy)
        XCTAssertFalse(vm.canChangeInstallAllowlist)
        // Not even an administrator moves it, and no Change as administrator is offered.
        XCTAssertFalse(vm.canChangeRootElevation)
        XCTAssertFalse(vm.rootElevationNeedsAdministrator)
        XCTAssertFalse(vm.canChangeRootApproval)
        XCTAssertFalse(vm.canChangeDeveloperMode)
        XCTAssertFalse(vm.alternativeStoresAllowed)
        XCTAssertFalse(vm.googlePlayAllowed)

        // A locked control sends nothing.
        let calls = cli.calls.count
        await vm.setInstallPolicy(0)
        let locked = await vm.addAllowlistEntry(sha.uppercased() + " com.example.other")
        XCTAssertFalse(locked)
        await vm.removeAllowlistEntry(sha)
        XCTAssertEqual(cli.calls.count, calls)
    }

    func test_fr45_a_change_of_the_organization_policy_is_followed_without_a_timer() async {
        let (cli, vm) = await settings(openJson)
        XCTAssertFalse(vm.developerModeManaged)
        XCTAssertTrue(vm.googlePlayAllowed)
        // The organization's policy changed; the watch of the status says the settings changed.
        cli.answer("settings --json", openJson
            .replacingOccurrences(of: #""managed":[]"#, with: #""managed":["developer-mode","google-play"]"#)
            .replacingOccurrences(of: #""google_play_allowed":true"#, with: #""google_play_allowed":false"#))
        await vm.followSettings()
        XCTAssertTrue(vm.developerModeManaged)
        XCTAssertFalse(vm.canChangeDeveloperMode)
        XCTAssertFalse(vm.googlePlayAllowed)
        // The policy is dropped: unlocked again.
        cli.answer("settings --json", openJson)
        await vm.followSettings()
        XCTAssertTrue(vm.canChangeDeveloperMode)
        XCTAssertTrue(vm.googlePlayAllowed)
    }

    func test_fr45_a_dropped_app_the_policy_refuses_is_not_sent() async throws {
        let cli = FakeCli()
        let reason = "the install policy (allowlist) admits only apps signed by a certificate on the allowlist"
        cli.answer("apk-info /tmp/notes.apk --json",
                   #"{"package":"org.example.notes","label":"Notes","refused_by_policy":"\#(reason)"}"#)
        let install = InstallViewModel(service: DsaService(cli: cli), text: try LanguageText("en"))
        await install.drop(["/tmp/notes.apk"])
        XCTAssertFalse(cli.calls.contains { $0.first == "install" }, "a refused app was sent")
        XCTAssertEqual(install.severity, .error)
        XCTAssertEqual(install.title, "Organization policy blocked this installation")
        XCTAssertTrue(install.message.contains("Notes"), install.message)
        XCTAssertTrue(install.message.contains(reason), install.message)

        let korean = InstallViewModel(service: DsaService(cli: cli), text: try LanguageText("ko"))
        await korean.drop(["/tmp/notes.apk"])
        XCTAssertEqual(korean.title, "조직 정책으로 설치가 막혔습니다")
    }

    func test_fr45_an_app_the_policy_allows_is_installed_as_before() async {
        let cli = FakeCli()
        cli.answer("apk-info /tmp/notes.apk --json", #"{"package":"org.example.notes","label":"Notes","refused_by_policy":null}"#)
        cli.answer("install /tmp/notes.apk --json", #"{"installed":true,"status":"installed","package":"org.example.notes"}"#)
        let install = InstallViewModel(service: DsaService(cli: cli), text: KeyText())
        await install.drop(["/tmp/notes.apk"])
        XCTAssertTrue(cli.called("install /tmp/notes.apk --json"))
        XCTAssertEqual(install.title, "Install_DoneTitle")
        XCTAssertEqual(install.severity, .success)
    }

    /// The texts of Advanced > Management, the locks and the refused install.
    private static let managementKeys = [
        "ManagedByOrganization.Text", "GappsNotAllowed.Text", "AltStoresNotAllowed.Text", "ManagementHeader.Text",
        "ManagementCard.Description", "ManagementErrorBar.Title", "ManagementWaiting.Text", "InstallPolicyCard.Header",
        "InstallPolicyCard.Description", "InstallPolicy_Open", "InstallPolicy_OpenDescription", "InstallPolicy_NoSideload",
        "InstallPolicy_NoSideloadDescription", "InstallPolicy_Allowlist", "InstallPolicy_AllowlistDescription",
        "InstallAllowlistCard.Header", "InstallAllowlistCard.Description", "InstallAllowlistEmpty.Text",
        "InstallAllowlistAnyPackage.Text", "InstallAllowlistRemoveButton.Content", "InstallAllowlistAddCard.Header",
        "InstallAllowlistAddCard.Description", "InstallAllowlistAddPrompt.Text", "InstallAllowlistAddButton.Content",
        "InstallAllowlist_Invalid", "Install_PolicyBlockedTitle", "Install_PolicyBlocked",
    ]

    func test_fr45_management_strings_exist_in_every_language() throws {
        let emDash = String(Character(Unicode.Scalar(0x2014 as UInt32)!))
        XCTAssertEqual(InterfaceLanguage.all.count, 14)
        let english = try LanguageText("en")
        for language in InterfaceLanguage.all {
            let text = try LanguageText(language)
            for key in InstallPolicyTests.managementKeys {
                let value = text.get(key)
                XCTAssertNotEqual(value, key, "\(key) has no \(language) text")
                XCTAssertFalse(value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, "\(key) is empty in \(language)")
                XCTAssertFalse(value.contains(emDash), "\(key) has an em dash in \(language)")
                if language != "en" && key.hasSuffix("Description") {
                    XCTAssertNotEqual(value, english.get(key), "\(key) is not translated into \(language)")
                }
            }
        }
        let korean = try LanguageText("ko")
        XCTAssertEqual(korean.get("ManagedByOrganization.Text"), "조직에서 관리함")
        XCTAssertEqual(korean.get("Install_PolicyBlockedTitle"), "조직 정책으로 설치가 막혔습니다")
        XCTAssertEqual(english.get("ManagedByOrganization.Text"), "Managed by your organization")
        XCTAssertEqual(english.get("Install_PolicyBlockedTitle"), "Organization policy blocked this installation")
    }
}
