import XCTest
@testable import DsaSettingsCore

/// The General, Display, Updates, Network, Advanced and Memory pages, through the dsa command
/// the Windows settings app runs as well.
@MainActor
final class SettingsViewModelTests: XCTestCase {
    private func make() -> (FakeCli, DsaService) {
        let cli = FakeCli()
        return (cli, DsaService(cli: cli))
    }

    func test_fr17_general_page_shows_the_state_the_service_reports() async {
        let (cli, service) = make()
        cli.answer("status --json", #"{"state":"Active","last_reason":"stopped by the user"}"#)
        let general = GeneralViewModel(service: service, text: KeyText())
        await general.refresh()
        XCTAssertEqual(general.state, .active)
        XCTAssertEqual(general.stateText, "State_Active")
        XCTAssertTrue(general.canStop)
        XCTAssertFalse(general.canStart)
        XCTAssertTrue(general.canFreeze)
        XCTAssertEqual(general.lastReason, "stopped by the user")
        XCTAssertNil(general.error)
    }

    func test_fr14_a_start_the_host_refused_reads_as_a_host_problem() async throws {
        let (cli, service) = make()
        cli.answer("status --json", #"{"state":"Stopped","last_reason":"this computer could not run Android (a problem with the host, not with Android's image): HcsCreateComputeSystem failed (HRESULT 0x803b0014)\nconsole tail"}"#)
        let general = GeneralViewModel(service: service, text: try LanguageText("ko"))
        await general.refresh()
        XCTAssertTrue(general.lastReason.hasPrefix("이 컴퓨터에서 Android를 실행하지 못했습니다"), general.lastReason)
        XCTAssertTrue(general.lastReason.hasSuffix("HcsCreateComputeSystem failed (HRESULT 0x803b0014)"), general.lastReason)
    }

    func test_fr17_start_and_stop_wait_for_the_service() async {
        let (cli, service) = make()
        cli.answer("start --wait --timeout 360 --json", #"{"state":"Active"}"#)
        cli.answer("stop --wait --timeout 120 --json", #"{"state":"Stopped","start_button":"start"}"#)
        let general = GeneralViewModel(service: service, text: KeyText())
        await general.start()
        XCTAssertEqual(general.state, .active)
        await general.stop()
        XCTAssertEqual(general.state, .stopped)
        XCTAssertTrue(general.canStart)
    }

    func test_fr17_a_service_that_is_not_running_is_said_in_the_users_language() async {
        let (cli, service) = make()
        cli.fail("status --json", "dsa: cannot reach the DSA service: no socket")
        let general = GeneralViewModel(service: service, text: KeyText())
        await general.refresh()
        XCTAssertEqual(general.error, "Problem_ServiceUnreachable (cannot reach the DSA service: no socket)")
    }

    func test_fr17_choosing_a_render_gpu_goes_through_the_local_api() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"render_gpu":"display","version":"0.1.0"}"#)
        cli.answer("arm-translation status --json", #"{"supported":false}"#)
        cli.answer("gpus --json", #"{"gpus":[{"name":"Apple M2","luid":"1","primary_display":true}]}"#)
        cli.answer("settings set render-gpu discrete --json", #"{"render_gpu":"discrete"}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        XCTAssertEqual(settings.gpuChoices.map(\.value), ["display", "integrated", "discrete", "Apple M2"])
        XCTAssertEqual(settings.displayGpuName, "Apple M2")
        await settings.setRenderGpu("discrete")
        XCTAssertTrue(cli.called("settings set render-gpu discrete --json"))
        XCTAssertEqual(settings.renderGpu, "discrete")
        XCTAssertEqual(settings.selectedGpu, "discrete")
    }

    func test_fr14_image_auto_restart_is_on_by_default_and_turned_off_through_the_service() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"render_gpu":"display"}"#)
        cli.answer("settings set image-auto-restart off --json", #"{"render_gpu":"display","image_auto_restart":false}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        XCTAssertTrue(settings.imageAutoRestart, "on when the service does not say")
        await settings.setImageAutoRestart(false)
        XCTAssertTrue(cli.called("settings set image-auto-restart off --json"))
        XCTAssertFalse(settings.imageAutoRestart)
    }

    func test_fr17_a_gpu_name_chosen_before_still_shows_as_chosen() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"render_gpu":"Radeon"}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        XCTAssertEqual(settings.gpuChoices.last, GpuChoice(label: "Radeon", value: "Radeon"))
        XCTAssertEqual(settings.selectedGpu, "Radeon")
    }

    func test_fr17_a_refused_change_leaves_the_switch_as_the_service_keeps_it() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"freeze":false}"#)
        cli.fail("settings set freeze on --json", "dsa: the service said no")
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        await settings.setFreeze(true)
        XCTAssertFalse(settings.freeze)
        XCTAssertEqual(settings.error, "Problem_Refused (the service said no)")
    }

    func test_fr17_clearing_a_shared_folder_keeps_the_other_choices() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"file_sharing":true,"shared_folders":["Documents","Pictures"]}"#)
        cli.answer("settings set shared-folders Documents --json", #"{"shared_folders":["Documents"]}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        XCTAssertTrue(settings.isFolderShared("Pictures"))
        XCTAssertFalse(settings.isFolderShared("Music"))
        await settings.setFolderShared("Pictures", false)
        XCTAssertTrue(cli.called("settings set shared-folders Documents --json"))
        XCTAssertFalse(settings.isFolderShared("Pictures"))
    }

    func test_fr17_a_switch_missing_from_an_older_service_reads_as_its_default() async {
        let (cli, service) = make()
        cli.answer("settings --json", "{}")
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        XCTAssertTrue(settings.clipboard)
        XCTAssertTrue(settings.fileSharing)
        XCTAssertTrue(settings.armTranslation)
        XCTAssertEqual(settings.adbPort, 58526)
        XCTAssertEqual(settings.adbConnect, "adb connect 127.0.0.1:58526")
        XCTAssertEqual(settings.armStatus, "Arm_NotSupported")
        XCTAssertEqual(settings.armAbis, "Arm_NotRunning")
    }

    func test_fr17_an_adb_port_out_of_range_sends_nothing() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"developer_mode":true,"adb_port":58526}"#)
        cli.answer("settings set adb-port 5555 --json", #"{"developer_mode":true,"adb_port":5555}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        await settings.setAdbPort("70000")
        await settings.setAdbPort("port")
        XCTAssertFalse(cli.calls.contains { $0.contains("adb-port") })
        await settings.setAdbPort(" 5555 ")
        XCTAssertEqual(settings.adbConnect, "adb connect 127.0.0.1:5555")
    }

    func test_fr17_memory_limit_offers_automatic_the_sizes_and_one_set_elsewhere() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"memory_limit_mb":5000}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        XCTAssertEqual(settings.memoryLimitChoices.map(\.mb), [0, 2048, 3072, 4096, 5000, 6144, 8192, 12288, 16384])
        XCTAssertEqual(settings.memoryLimitChoices[0].label, "MemoryLimit_Auto")
        XCTAssertEqual(settings.memoryLimitText, "5000 MB")
        await settings.setMemoryLimit(1024)
        XCTAssertFalse(cli.calls.contains { $0.contains("memory-limit") })
        cli.answer("settings set memory-limit auto --json", "{}")
        await settings.setMemoryLimit(0)
        XCTAssertEqual(settings.memoryLimitMb, 0)
    }

    func test_fr17_update_switches_are_changed_only_by_an_administrator() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"program_updates_available":true,"image_updates_available":false}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        XCTAssertTrue(settings.needsAdministrator)
        XCTAssertTrue(settings.programUpdatesNeedAdministrator)
        XCTAssertFalse(settings.canChangeProgramUpdates)
        XCTAssertFalse(settings.imageUpdatesNeedAdministrator)
        XCTAssertTrue(settings.canUpdateNow)
        XCTAssertTrue(settings.tracesNeedAdministrator)
        settings.isAdministrator = true
        XCTAssertTrue(settings.canChangeProgramUpdates)
        XCTAssertTrue(settings.canChangeTraces)
        XCTAssertFalse(settings.needsAdministrator)
    }

    func test_fr15_the_release_channel_is_chosen_only_by_an_administrator() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"update_channel_available":true,"prerelease_updates":true}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        XCTAssertTrue(settings.prereleaseUpdates)
        XCTAssertTrue(settings.prereleaseUpdatesNeedAdministrator)
        XCTAssertFalse(settings.canChangePrereleaseUpdates)
        XCTAssertTrue(settings.needsAdministrator)
        settings.isAdministrator = true
        XCTAssertTrue(settings.canChangePrereleaseUpdates)
        cli.answer("settings set prerelease-updates off --json", #"{"update_channel_available":true,"prerelease_updates":false}"#)
        await settings.setPrereleaseUpdates(false)
        XCTAssertFalse(settings.prereleaseUpdates)
        XCTAssertTrue(cli.calls.contains(["settings", "set", "prerelease-updates", "off", "--json"]))
    }

    func test_fr17_network_page_says_when_a_restart_applies_the_switch() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"advanced_networking":true,"network":{"mode":"nat","addresses":["10.0.2.15"],"dns_servers":[],"gateway":"10.0.2.2"}}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        XCTAssertEqual(settings.networkModeText, "Network_ModeNat")
        XCTAssertEqual(settings.networkAddresses, "10.0.2.15")
        XCTAssertEqual(settings.networkDns, "Network_None")
        XCTAssertEqual(settings.networkGateway, "10.0.2.2")
        XCTAssertTrue(settings.networkRestartNeeded)
        cli.answer("network --json", #"{"mode":"advanced","addresses":["192.168.1.20"]}"#)
        await settings.refreshNetwork()
        XCTAssertFalse(settings.networkRestartNeeded)
        XCTAssertEqual(settings.networkModeText, "Network_ModeAdvanced")
    }

    func test_fr28_network_page_says_this_macs_resolver_answers_androids_names_and_when_it_does_not() async {
        let (cli, service) = make()
        cli.answer("settings --json", #"{"advanced_networking":false,"network":{"mode":"nat","addresses":["10.0.2.15"],"dns_servers":["10.0.2.3"],"gateway":"10.0.2.2","dns_resolver":"host"}}"#)
        let settings = SettingsViewModel(service: service, text: DnsText())
        await settings.load()
        XCTAssertEqual(settings.network?.dnsResolver, .host)
        XCTAssertEqual(settings.networkDns, "Network_DnsHost")
        // The guest no longer reaches this Mac's resolver: Android asks the network's servers.
        cli.answer("network --json", #"{"mode":"nat","addresses":["10.0.2.15"],"dns_servers":["10.0.2.3"],"gateway":"10.0.2.2","dns_resolver":"network"}"#)
        await settings.refreshNetwork()
        XCTAssertEqual(settings.network?.dnsResolver, .network)
        XCTAssertEqual(settings.networkDns, "dns fallback: 10.0.2.3")
        // A service that does not say who answers shows the servers.
        cli.answer("network --json", #"{"mode":"nat","addresses":["10.0.2.15"],"dns_servers":["10.0.2.3"],"gateway":"10.0.2.2"}"#)
        await settings.refreshNetwork()
        XCTAssertEqual(settings.network?.dnsResolver, .unknown)
        XCTAssertEqual(settings.networkDns, "10.0.2.3")
    }

    func test_fr17_arm_translation_status_names_the_package() async {
        let (cli, service) = make()
        cli.answer("settings --json", "{}")
        cli.answer("arm-translation status --json",
                   #"{"enabled":true,"supported":true,"package":{"name":"libndk","version":"1.0","library":"x","license":"Apache-2.0"},"android":{"installed":true,"active":true,"abilist":"x86_64,arm64-v8a"},"restart_needed":true}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        await settings.load()
        XCTAssertEqual(settings.armStatus, "Arm_Supported")
        XCTAssertTrue(settings.armRestartNeeded)
        XCTAssertTrue(settings.canRemoveArmTranslation)
    }

    func test_fr17_resetting_data_goes_through_the_service() async {
        let (cli, service) = make()
        cli.answer("reset-data --yes --json", #"{"reset":true}"#)
        let settings = SettingsViewModel(service: service, text: KeyText())
        XCTAssertEqual(settings.resetWarning, "ResetData_Warning")
        await settings.resetData()
        XCTAssertTrue(settings.resetDone)
        XCTAssertFalse(settings.isResetting)
    }

    func test_fr17_memory_page_shows_the_vm_and_the_guest_breakdown() async {
        let (cli, service) = make()
        cli.answer("memory --json", """
        {"host":[{"role":"vm","pid":10,"working_set_kb":1048576,"private_kb":2048,"on_memory_page":true},
                 {"role":"window manager","pid":11,"working_set_kb":10240,"private_kb":1024,"on_memory_page":true},
                 {"role":"graphics renderer","pid":12,"working_set_kb":20480,"private_kb":2048,"on_memory_page":true}],
         "host_total_kb":1058816,"memory_page_total_kb":1079296,"vm_beyond_guest_kb":204800,
         "guest":{"mem_total_kb":2097152,"mem_available_kb":1048576,"mem_free_kb":524288,"cached_kb":102400,
                  "buffers_kb":0,"total_pss_kb":409600,"age_seconds":30,
                  "top_processes":[{"pid":400,"name":"system_server","pss_kb":102400}],
                  "kernel":{"slab_unreclaimable_kb":10240,"mem_online_kb":2097152,"cma_total_kb":0,"reserved_at_boot_kb":65536}}}
        """)
        let memory = MemoryViewModel(service: service, text: KeyText())
        await memory.refresh()
        let en = Locale(identifier: "en_US")
        XCTAssertEqual(Format.size(1048576, locale: en), "1.00 GB")
        XCTAssertEqual(memory.hostRows.map(\.label), ["Role_Vm", "Role_WindowManager", "Role_Renderer"])
        XCTAssertTrue(memory.hasVmSize)
        XCTAssertTrue(memory.hasVmBeyondGuest)
        XCTAssertEqual(memory.guestUsedFraction, 0.5, accuracy: 0.0001)
        XCTAssertEqual(memory.guestRows.map(\.label).first, "Memory_Apps")
        XCTAssertEqual(memory.kernelRows.last?.label, "Memory_KernelReserved")
        XCTAssertEqual(memory.guestProcessRows.first?.label, "system_server")
        XCTAssertEqual(memory.guestAge, "Memory_ReportAge")
    }

    func test_fr17_memory_page_rows_add_up_to_its_total_without_the_settings_app() async {
        let (cli, service) = make()
        // As dsa memory prints it with the settings app open, and with a role this app does not
        // know: dsa puts that one on the page, so it needs a row too.
        cli.answer("memory --json", """
        {"host":[{"role":"vm","pid":10,"working_set_kb":409600,"private_kb":400000,"mapped_kb":102400,"on_memory_page":true},
                 {"role":"window manager","pid":11,"working_set_kb":28979,"private_kb":20000,"on_memory_page":true},
                 {"role":"settings app","pid":40,"working_set_kb":214016,"private_kb":200000,"on_memory_page":false},
                 {"role":"service","pid":2,"working_set_kb":31744,"private_kb":30000,"on_memory_page":true},
                 {"role":"a role added later","pid":50,"working_set_kb":10240,"private_kb":5000,"on_memory_page":true}],
         "host_total_kb":694579,"memory_page_total_kb":378163,"guest":null}
        """)
        let memory = MemoryViewModel(service: service, text: KeyText())
        await memory.refresh()
        XCTAssertEqual(memory.hostRows.map(\.label), ["Role_Vm", "Role_WindowManager", "Role_Service", "Role_Other"])
        XCTAssertEqual(memory.hostRows[2].detail, "Memory_ServiceDetail")
        let shown = (memory.report?.host ?? []).reduce(UInt64(0)) { $0 + $1.ownKb }
        XCTAssertEqual(shown, memory.report?.pageTotalKb)
        XCTAssertEqual(memory.hostTotal, Format.size(378163))
        XCTAssertTrue(memory.hostRunning)

        cli.answer("memory --json", """
        {"host":[{"role":"service","pid":2,"working_set_kb":31744,"private_kb":30000,"on_memory_page":true}],
         "host_total_kb":31744,"memory_page_total_kb":31744,"guest":null}
        """)
        await memory.refresh()
        XCTAssertEqual(memory.hostRows.map(\.label), ["Role_Service"])
        XCTAssertTrue(memory.hostNotRunning, "the service runs for the whole Mac, Android does not")
    }

    func test_fr17_every_memory_row_has_a_description_in_every_language() async throws {
        for language in InterfaceLanguage.all {
            let (cli, service) = make()
            cli.answer("memory --json", """
            {"host":[{"role":"vm","pid":10,"working_set_kb":1048576,"private_kb":1000,"on_memory_page":true},
                     {"role":"window manager","pid":11,"working_set_kb":2048,"private_kb":1024,"on_memory_page":true}],
             "host_total_kb":1050624,"vm_beyond_guest_kb":262144,
             "guest":{"mem_total_kb":2097152,"mem_available_kb":1310720,"mem_free_kb":1000000,
                      "total_pss_kb":409600,"cached_kb":1024,"buffers_kb":0,"shmem_kb":2048,
                      "zram_original_kb":4096,"zram_used_kb":1024,"age_seconds":3,
                      "google_play":{"processes":2,"pss_kb":1024,"swap_pss_kb":0,"resident_kb":1024,
                                     "compressed_kb":0,"swapped_out_kb":0,"total_kb":1024},
                      "top_processes":[{"pid":400,"name":"system_server","pss_kb":102400}],
                      "kernel":{"slab_unreclaimable_kb":51200,"kernel_stack_kb":10240,"page_tables_kb":20480,
                                "vmalloc_used_kb":30720,"percpu_kb":1024,"cma_total_kb":0,"mem_online_kb":2228224,
                                "unaccounted_kb":40960,"reserved_at_boot_kb":131072}}}
            """)
            let memory = MemoryViewModel(service: service, text: try LanguageText(language))
            await memory.refresh()
            XCTAssertEqual(memory.kernelRows.count, 7)
            for row in memory.hostRows + memory.guestRows + memory.kernelRows + memory.guestProcessRows {
                // A text the catalog lacks comes back as its key, which starts with the page's name.
                XCTAssertFalse(row.detail.trimmingCharacters(in: .whitespaces).isEmpty,
                               "\(language): \"\(row.label)\" has no description")
                XCTAssertFalse(row.detail.contains("Memory_"), "\(language): \(row.detail)")
            }
        }
    }

    func test_nfr2_memory_page_counts_zram_compressed_and_google_play_services_apart() async {
        let (cli, service) = make()
        cli.answer("memory --json", """
        {"host":[],"host_total_kb":0,
         "guest":{"mem_total_kb":4194304,"mem_free_kb":1048576,"total_pss_kb":512000,"swap_pss_kb":307200,
                  "zram_original_kb":307200,"zram_used_kb":102400,"age_seconds":12,
                  "apps":{"resident_kb":204800,"compressed_kb":102400,"swapped_out_kb":307200,"total_kb":307200},
                  "google_play":{"processes":2,"pss_kb":138240,"swap_pss_kb":125952,"resident_kb":12288,
                                 "compressed_kb":41984,"swapped_out_kb":125952,"total_kb":54272},
                  "top_processes":[{"pid":700,"name":"com.google.android.gms","pss_kb":82944,"swap_pss_kb":76800,
                                    "google_play":true,"resident_kb":6144,"compressed_kb":25600},
                                   {"pid":42,"name":"system_server","pss_kb":153600,"swap_pss_kb":0,
                                    "google_play":false,"resident_kb":153600,"compressed_kb":0}]}}
        """)
        let memory = MemoryViewModel(service: service, text: KeyText())
        await memory.refresh()
        let guest = memory.report?.guest
        XCTAssertEqual(guest?.apps, MemoryShare(residentKb: 204800, compressedKb: 102400))
        XCTAssertEqual(guest?.googlePlay?.processes, 2)
        XCTAssertEqual(guest?.googlePlay?.cost.totalKb, 54272)
        XCTAssertEqual(memory.guestRows.map(\.label).prefix(2), ["Memory_Apps", "Memory_GooglePlay"])
        XCTAssertEqual(memory.guestRows[0].size, Format.size(307200))
        XCTAssertEqual(memory.guestRows[1].size, Format.size(54272))
        XCTAssertEqual(memory.guestProcessRows[0].size, Format.size(31744))
        XCTAssertEqual(memory.guestProcessRows[0].detail, "Memory_GuestProcessGooglePlay")
        XCTAssertEqual(memory.guestProcessRows[1].detail, "Memory_GuestProcessDetail")
    }

    func test_nfr2_memory_page_leaves_google_play_out_and_says_when_zram_is_unmeasured() async {
        let (cli, service) = make()
        cli.answer("memory --json", """
        {"host":[],"host_total_kb":0,
         "guest":{"mem_total_kb":4194304,"total_pss_kb":204800,"swap_pss_kb":102400,"age_seconds":1,
                  "apps":{"resident_kb":102400,"compressed_kb":null,"swapped_out_kb":102400,"total_kb":102400},
                  "google_play":null,"top_processes":[]}}
        """)
        let memory = MemoryViewModel(service: service, text: KeyText())
        await memory.refresh()
        XCTAssertEqual(memory.report?.guest?.apps, MemoryShare(residentKb: 102400, compressedKb: nil))
        XCTAssertNil(memory.report?.guest?.googlePlay)
        XCTAssertFalse(memory.guestRows.map(\.label).contains("Memory_GooglePlay"))
        XCTAssertEqual(memory.guestRows[0].size, Format.size(102400))
    }

    func test_fr17_sizes_follow_the_users_number_format() {
        XCTAssertEqual(Format.size(512, locale: Locale(identifier: "en_US")), "0.5 MB")
        XCTAssertEqual(Format.size(3 * 1024 * 1024 / 2, locale: Locale(identifier: "de_DE")), "1,50 GB")
        XCTAssertEqual(Format.fill("{0} of {1}", ["3", "7"]), "3 of 7")
    }

    // The card once showed "dsa status | dsa settings | dsa memory" on one line, which reads as
    // a shell pipeline and could not be copied. Each command is its own row with a copy button.
    func test_fr17_the_command_line_card_offers_one_copy_button_per_command() throws {
        XCTAssertEqual(SettingsViewModel.commandLineCommands, ["dsa status", "dsa settings", "dsa memory"])
        for command in SettingsViewModel.commandLineCommands {
            XCTAssertFalse(command.contains(" | "), "\(command) reads as a pipeline")
        }
        let package = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let page = try String(contentsOf: package.appendingPathComponent("Sources/DsaSettings/AndroidPages.swift"), encoding: .utf8)
        XCTAssertFalse(page.contains(" | dsa "), "the Advanced page still shows the commands as one line")
        XCTAssertTrue(page.contains("ForEach(SettingsViewModel.commandLineCommands, id: \\.self) { command in"))
        XCTAssertTrue(page.contains("CommandRow(command: command)"))
        XCTAssertTrue(page.contains("CopyButton(text: vm.adbConnect, item:"))
        let components = try String(contentsOf: package.appendingPathComponent("Sources/DsaSettings/Components.swift"), encoding: .utf8)
        XCTAssertTrue(components.contains("CopyButton(text: command, item: command)"))
        XCTAssertTrue(components.contains(".help(T(\"CopyButton.ToolTip\"))"))
        XCTAssertTrue(components.contains("copied ? \"checkmark\" : \"doc.on.doc\""))
    }
}
