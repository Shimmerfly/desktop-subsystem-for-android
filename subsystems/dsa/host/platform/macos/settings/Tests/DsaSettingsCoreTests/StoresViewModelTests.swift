import XCTest
@testable import DsaSettingsCore

/// The alternative stores item under Google Play, through `dsa stores` as the other settings
/// apps run it.
@MainActor
final class StoresViewModelTests: XCTestCase {
    private func stores(auroraInstalled: Bool) -> String {
        #"{"stores":[{"id":"onestore","name":"ONE store","package":"com.skt.skaf.A000Z00040","homepage":"https://m.onestore.co.kr/","installed":false,"version":""},"#
            + #"{"id":"aurora","name":"Aurora Store","package":"com.aurora.store","homepage":"https://auroraoss.com/","installed":"#
            + (auroraInstalled ? #"true,"version":"4.8.4"}"# : #"false,"version":""}"#)
            + #",{"id":"fdroid","name":"F-Droid","package":"org.fdroid.fdroid","homepage":"https://f-droid.org/","installed":false,"version":""}]}"#
    }

    private func make() -> (FakeCli, StoresViewModel) {
        let cli = FakeCli()
        return (cli, StoresViewModel(service: DsaService(cli: cli), text: KeyText()))
    }

    func test_fr43_each_store_offers_install_until_it_is_installed_then_open() async {
        let (cli, vm) = make()
        cli.answer("stores status --json", stores(auroraInstalled: false))
        cli.answer("stores install aurora --json", stores(auroraInstalled: true))
        await vm.load()
        XCTAssertEqual(vm.stores.map(\.name), ["ONE store", "Aurora Store", "F-Droid"])
        for store in vm.stores {
            XCTAssertEqual(vm.status(store), "AltStore_NotInstalled")
            XCTAssertTrue(vm.canInstall(store))
            XCTAssertFalse(vm.canOpen(store))
        }
        await vm.install("aurora")
        XCTAssertTrue(cli.called("stores install aurora --json"))
        let aurora = vm.stores[1]
        XCTAssertTrue(aurora.installed)
        XCTAssertEqual(aurora.version, "4.8.4")
        XCTAssertEqual(vm.status(aurora), "AltStore_InstalledVersion")
        XCTAssertFalse(vm.canInstall(aurora))
        XCTAssertTrue(vm.canOpen(aurora))
        cli.answer("launch com.aurora.store", "")
        await vm.open("aurora")
        XCTAssertTrue(cli.called("launch com.aurora.store"))
    }

    func test_fr43_a_refused_install_says_why_and_keeps_install_offered() async {
        let (cli, vm) = make()
        cli.answer("stores status --json", stores(auroraInstalled: false))
        cli.fail("stores install fdroid --json", "dsa: the file downloaded for F-Droid is signed by another certificate")
        await vm.load()
        await vm.install("fdroid")
        let fdroid = vm.stores[2]
        XCTAssertEqual(vm.status(fdroid), "AltStore_Failed")
        XCTAssertTrue(vm.canInstall(fdroid))
    }

    func test_fr43_a_service_that_cannot_list_the_stores_still_offers_every_store() async {
        let (_, vm) = make()
        await vm.load()
        XCTAssertEqual(vm.stores.first?.id, "microg")
        // microG is no store: it has its own section.
        XCTAssertEqual(vm.foundations.map(\.id), ["microg"])
        XCTAssertEqual(vm.appStores.map(\.id),
                       ["onestore", "aurora", "fdroid", "epic", "appgallery", "taptap", "qooapp", "apkpure",
                        "droidify", "neostore", "obtainium", "accrescent"])
    }

    private func microg(_ fields: String) -> String {
        #"{"stores":[{"id":"fdroid","name":"F-Droid","package":"org.fdroid.fdroid","homepage":"https://f-droid.org/","installed":false,"version":""},"#
            + #"{"id":"microg","role":"foundation","name":"microG","package":"com.google.android.gms","homepage":"https://microg.org/","#
            + fields + "}]}"
    }

    private func gapps(blockedBy: String?) -> String {
        #"{"package":null,"installed":false,"android":null,"restart_needed":false,"blocked_by":"#
            + (blockedBy.map { "\"\($0)\"" } ?? "null")
            + #","terms_url":"https://policies.google.com/terms","registration_url":"https://www.google.com/android/uncertified/"}"#
    }

    func test_fr43_microg_and_google_play_exclude_each_other() async {
        // Google Play installed: microG's button is off and its row says why.
        let (cli, vm) = make()
        cli.answer("stores status --json", microg(#""installed":false,"version":"","blocked_by":"google_play""#))
        await vm.load()
        let blocked = vm.stores[1]
        XCTAssertEqual(blocked.id, "microg")
        XCTAssertFalse(vm.canInstall(blocked))
        XCTAssertEqual(vm.status(blocked), "AltStore_BlockedByGooglePlay")
        XCTAssertTrue(vm.canInstall(vm.stores[0]))
        await vm.install("microg")
        XCTAssertFalse(cli.called("stores install microg --json"))

        // microG installed: the Google Play item reads where it stands again, and its Install
        // is off with the reason.
        let gappsCli = FakeCli()
        let gappsVm = GappsViewModel(service: DsaService(cli: gappsCli), text: KeyText())
        gappsCli.answer("gapps status --json", gapps(blockedBy: nil))
        await gappsVm.load()
        XCTAssertTrue(gappsVm.canInstall)
        XCTAssertFalse(gappsVm.blocked)
        let (storesCli, storesVm) = make()
        storesVm.microgChanged = { await gappsVm.load() }
        storesCli.answer("stores status --json", microg(#""installed":false,"version":"","blocked_by":null"#))
        storesCli.answer("stores install microg --json",
                         microg(#""installed":true,"version":"0.3.18.252432","blocked_by":null"#))
        await storesVm.load()
        XCTAssertTrue(storesVm.canInstall(storesVm.stores[1]))
        gappsCli.answer("gapps status --json", gapps(blockedBy: "microg"))
        await storesVm.install("microg")
        XCTAssertTrue(storesCli.called("stores install microg --json"))
        XCTAssertEqual(storesVm.status(storesVm.stores[1]), "AltStore_InstalledVersion")
        XCTAssertTrue(gappsVm.blocked)
        XCTAssertFalse(gappsVm.canInstall)
        XCTAssertEqual(gappsVm.blockedText, "Gapps_BlockedByMicrog")
    }

    func test_fr43_microg_says_its_version_and_when_it_was_last_updated() async {
        let (cli, vm) = make()
        cli.answer("stores status --json",
                   microg(#""installed":true,"version":"0.3.20","updated_unix_ms":1798600000000"#))
        await vm.load()
        XCTAssertEqual(vm.status(vm.stores[1]), "AltStore_InstalledVersion\nAltStore_Updated")
        // One from before this was recorded says its version alone.
        cli.answer("stores status --json", microg(#""installed":true,"version":"0.3.20","updated_unix_ms":0"#))
        await vm.load()
        XCTAssertEqual(vm.status(vm.stores[1]), "AltStore_InstalledVersion")
    }

    func test_fr43_microg_waits_for_a_restart_and_is_removed_from_its_row() async {
        let (cli, vm) = make()
        cli.answer("stores status --json",
                   microg(#""installed":true,"version":"0.3.18","restart_needed":false,"user_app":true"#))
        cli.answer("stores install microg --json",
                   microg(#""installed":true,"version":"0.3.19","restart_needed":true,"user_app":false"#))
        cli.answer("stores remove microg --json",
                   microg(#""installed":false,"version":"","restart_needed":true,"user_app":false"#))
        await vm.load()
        // An app of the user's goes on working, and Install makes it a part of the system.
        XCTAssertEqual(vm.status(vm.stores[1]), "AltStore_UserApp")
        XCTAssertTrue(vm.canInstall(vm.stores[1]))
        XCTAssertTrue(vm.canOpen(vm.stores[1]))
        await vm.install("microg")
        XCTAssertEqual(vm.status(vm.stores[1]), "AltStore_WaitsForRestart")
        XCTAssertFalse(vm.canInstall(vm.stores[1]))
        XCTAssertFalse(vm.canOpen(vm.stores[1]))
        XCTAssertTrue(vm.canRemove(vm.stores[1]))
        XCTAssertFalse(vm.canRemove(vm.stores[0]))
        await vm.removeMicrog()
        XCTAssertTrue(cli.called("stores remove microg --json"))
        XCTAssertEqual(vm.status(vm.stores[1]), "AltStore_RemovedAtRestart")
        XCTAssertFalse(vm.canRemove(vm.stores[1]))
    }

    func test_fr45_the_organization_lock_is_shown_before_the_microg_exclusion() async {
        // The policy forbids the stores, microG and Google Play while Google Play stands in
        // microG's way and microG in Google Play's: nothing installs and neither names the other.
        let (cli, vm) = make()
        cli.answer("stores status --json", microg(#""installed":false,"version":"","blocked_by":"google_play""#))
        await vm.load()
        for store in vm.stores {
            XCTAssertEqual(vm.block(store, allowed: false), "organization")
            XCTAssertFalse(vm.canInstall(store, allowed: false))
            XCTAssertEqual(vm.status(store, allowed: false), "AltStore_NotInstalled")
        }
        await vm.install("fdroid", allowed: false)
        XCTAssertFalse(cli.called("stores install fdroid --json"))
        let gappsCli = FakeCli()
        let gappsVm = GappsViewModel(service: DsaService(cli: gappsCli), text: KeyText())
        gappsCli.answer("gapps status --json", gapps(blockedBy: "microg"))
        await gappsVm.load()
        XCTAssertEqual(gappsVm.block(allowed: false), "organization")
        XCTAssertFalse(gappsVm.microgBlocks(allowed: false))
        XCTAssertFalse(gappsVm.canInstall(allowed: false))
        await gappsVm.install(allowed: false)
        XCTAssertFalse(gappsCli.called("gapps install --json"))

        // The policy lifts: a list read while it held no longer blocks, and the exclusion shows.
        let (staleCli, staleVm) = make()
        staleCli.answer("stores status --json", microg(#""installed":false,"version":"","blocked_by":"google_play""#)
            .replacingOccurrences(of: #""version":""},"#, with: #""version":"","blocked_by":"organization"},"#))
        await staleVm.load()
        XCTAssertEqual(staleVm.stores[0].blockedBy, "organization")
        XCTAssertTrue(staleVm.canInstall(staleVm.stores[0], allowed: true))
        XCTAssertEqual(staleVm.status(staleVm.stores[1], allowed: true), "AltStore_BlockedByGooglePlay")
        XCTAssertTrue(gappsVm.microgBlocks(allowed: true))
        XCTAssertFalse(gappsVm.canInstall(allowed: true))
    }

    func test_fr43_alternative_store_strings_exist_in_every_language() throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("Resources/Localizable.xcstrings")
        let root = try XCTUnwrap(try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let strings = try XCTUnwrap(root["strings"] as? [String: Any])
        let keys = ["Foundation_Header", "Foundation_Description", "AltStore_Updated", "MicrogRemoveCard.Header",
                    "MicrogRemoveConfirm.Title",
                    "MicrogRemoveConfirm.Body", "MicrogRemoveConfirm.AppBody", "AltStoresHeader.Text", "AltStoresCard.Description", "AltStore_NotInstalled", "AltStore_Installed",
                    "AltStore_InstalledVersion", "AltStore_Installing", "AltStore_Failed",
                    "AltStoreInstallButton.Content", "AltStoreOpenButton.Content",
                    "AltStore_BlockedByGooglePlay", "Gapps_BlockedByMicrog",
                    "AltStore_WaitsForRestart", "AltStore_RemovedAtRestart", "AltStore_UserApp"]
        for key in keys {
            let localizations = try XCTUnwrap((strings[key] as? [String: Any])?["localizations"] as? [String: Any], key)
            for language in InterfaceLanguage.all {
                let value = ((localizations[language] as? [String: Any])?["stringUnit"] as? [String: Any])?["value"] as? String
                XCTAssertFalse((value ?? "").isEmpty, "\(key) has no \(language) text")
            }
        }
    }
}
