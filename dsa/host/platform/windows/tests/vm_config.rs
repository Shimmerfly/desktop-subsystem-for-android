//! The Android VM's HCS document.

use std::path::PathBuf;

use dsa_host_windows::guid::Guid;
use dsa_host_windows::vm::{
    fine_grained_memory_supported, hosting_process_name_suffix_supported, memory_resize_request,
    runtime_id_from_properties, shared_memory_regions_supported, sparse_files_setting_supported,
    AndroidVmConfig, GuestArch, HOSTING_PROCESS_NAME_SUFFIX,
};

#[test]
fn fr28_the_hcs_document_has_a_network_adapter_on_the_vms_endpoint() {
    use dsa_host_windows::vm::NetworkAdapter;
    let mut vm = config();
    // Without an endpoint the VM has no network adapter at all.
    assert!(document(&vm)["VirtualMachine"]["Devices"]
        .get("NetworkAdapters")
        .is_none());
    let endpoint: Guid = "6d5a0d5a-0000-4d5a-8d5a-00000000e0e0".parse().unwrap();
    vm.network_adapter = Some(NetworkAdapter {
        endpoint_id: endpoint,
        mac_address: "00-15-5D-12-34-56".into(),
    });
    for arch in [GuestArch::X86_64, GuestArch::Arm64] {
        let config = match arch {
            GuestArch::X86_64 => vm.clone(),
            GuestArch::Arm64 => {
                let mut arm = arm64_config();
                arm.network_adapter = vm.network_adapter.clone();
                arm
            }
        };
        let doc = config.to_hcs_document_for(arch).unwrap();
        let adapter = &doc["VirtualMachine"]["Devices"]["NetworkAdapters"]["eth0"];
        assert_eq!(adapter["EndpointId"], endpoint.to_string());
        assert_eq!(adapter["MacAddress"], "00-15-5D-12-34-56");
    }
}

#[test]
fn nfr2_the_memory_resize_request_names_the_vm_memory_size() {
    let request: Value = serde_json::from_str(&memory_resize_request(4609)).unwrap();
    assert_eq!(
        request["ResourcePath"],
        "VirtualMachine/ComputeTopology/Memory/SizeInMB"
    );
    assert_eq!(request["RequestType"], "Update");
    assert_eq!(request["Settings"], 4608);
}
use serde_json::Value;

const USER_SID: &str = "S-1-5-21-1004336348-1177238915-682003330-1001";

fn config() -> AndroidVmConfig {
    AndroidVmConfig {
        owner: "DSA".into(),
        kernel: PathBuf::from(r"C:\Program Files\DSA\vm\kernel"),
        initrd: None,
        kernel_cmdline: "androidboot.hardware=dsa".into(),
        memory_mb: 4097,
        processors: 4,
        system_image: Some(PathBuf::from(r"C:\Program Files\DSA\vm\system.vhdx")),
        data_disk: PathBuf::from(r"C:\Users\me\AppData\Local\DSA\data.vhdx"),
        pstore_disk: Some(PathBuf::from(r"C:\Users\me\AppData\Local\DSA\pstore.vhd")),
        addon_disk: None,
        zram_disk: None,
        socket_sids: vec![USER_SID.into()],
        socket_ports: dsa_host_windows::vm::SocketPorts::default(),
        page_reporting_order: 5,
        console_pipe: Some(r"\\.\pipe\dsa-console-dsa-android-S-1-5-21-1".into()),
        image_version: Some("17.0.0-1".into()),
        hosting_process_name_suffix: None,
        fine_grained_memory: false,
        always_allow_sparse_files: true,
        network_adapter: None,
        direct_mapped: None,
        picture_region: None,
        graphics_region: None,
        print_region: None,
        gpu_paravirtualization: false,
    }
}

#[test]
fn pr7_the_hcs_document_shares_the_picture_section_read_only_with_the_guest() {
    use dsa_host_windows::picture_region::{
        hcs_section_name, picture_region, section_name, section_sddl,
    };
    let mut vm = config();
    assert!(document(&vm)["VirtualMachine"]["Devices"]
        .get("SharedMemory")
        .is_none());
    vm.picture_region = picture_region(Some(USER_SID), None);
    let region = vm.picture_region.clone().expect("on by default");
    assert_eq!(region.section_name, section_name(USER_SID));
    assert!(region.section_name.starts_with(r"Global\"));
    assert!(region.section_name.ends_with(USER_SID));
    assert_eq!(region.length, 64 << 20);
    let doc = document(&vm);
    let regions = &doc["VirtualMachine"]["Devices"]["SharedMemory"]["Regions"];
    assert_eq!(regions.as_array().map(Vec::len), Some(1));
    // HCS opens the section by its kernel object path; the Win32 `Global\` name fails to start.
    assert_eq!(
        regions[0]["SectionName"],
        hcs_section_name(&region.section_name)
    );
    assert_eq!(
        regions[0]["SectionName"],
        format!(r"\BaseNamedObjects\DSA-VideoPictures-{USER_SID}")
    );
    assert_eq!(regions[0]["StartOffset"], 0);
    assert_eq!(regions[0]["Length"], 64u64 << 20);
    assert_eq!(regions[0]["AllowGuestWrite"], false);
    assert_eq!(regions[0]["HiddenFromGuest"], false);
    // SYSTEM, the VM workers and the user; nobody else.
    assert_eq!(
        section_sddl(USER_SID),
        format!("D:P(A;;GA;;;SY)(A;;GA;;;S-1-5-83-0)(A;;GRGW;;;{USER_SID})")
    );
    // The user's setting: 0 is none, another size is rounded up to whole 2 MiB, and a VM with
    // no user to name it after has none.
    assert_eq!(picture_region(Some(USER_SID), Some(0)), None);
    assert_eq!(
        picture_region(Some(USER_SID), Some(33)).map(|r| r.length),
        Some(34 << 20)
    );
    assert_eq!(picture_region(Some(USER_SID), Some(1)), None, "too small");
    assert_eq!(picture_region(None, None), None);
}

#[test]
fn pr7_the_hcs_document_gives_the_graphics_memory_as_a_device_with_a_window_that_follows_use() {
    use dsa_host_windows::graphics_region::{
        grants_section_name, graphics_region, EMULATOR_ID, INSTANCE_ID,
    };
    use dsa_host_windows::picture_region::{hcs_section_name, picture_region};
    const GIB: u64 = 1 << 30;
    let mut vm = config();
    vm.graphics_region = graphics_region(Some(USER_SID), None, 32 * GIB);
    let region = vm.graphics_region.clone().expect("on by default");
    assert_eq!(region.grants_section(), grants_section_name(USER_SID));
    assert!(
        region.grants_section().starts_with(r"Global\")
            && region.grants_section().ends_with(USER_SID)
    );
    // No cap: the window is the host's memory, far past the 512 MiB the region once was.
    assert_eq!(region.window.window_bytes, 32 * GIB);
    assert_eq!(region.window.cap_bytes, None);
    let doc = document(&vm);
    let devices = &doc["VirtualMachine"]["Devices"];
    // No shared memory region of a fixed size: the device, whose host the service is.
    assert!(devices.get("SharedMemory").is_none(), "{devices}");
    assert_eq!(
        devices["FlexibleIov"][INSTANCE_ID]["EmulatorId"],
        EMULATOR_ID
    );
    assert_eq!(
        devices["FlexibleIov"][INSTANCE_ID]["HostingModel"],
        "External"
    );
    // Room in the high MMIO window for the data bar wherever HCS places it, and for the table's
    // bars at their largest.
    let gap = doc["VirtualMachine"]["ComputeTopology"]["Memory"]["HighMmioGapInMB"]
        .as_u64()
        .unwrap();
    let most = dsa_host_core::graphics_memory::grants_bar_bytes(&region.window)
        + dsa_host_core::graphics_memory::slots_bar_bytes(&region.window);
    assert!(gap * (1 << 20) >= 2 * (32 * GIB + most), "{gap}");
    // With the pictures' region: that region alone in SharedMemory, under its kernel path.
    vm.picture_region = picture_region(Some(USER_SID), None);
    let doc = document(&vm);
    let regions = &doc["VirtualMachine"]["Devices"]["SharedMemory"]["Regions"];
    assert_eq!(regions.as_array().map(Vec::len), Some(1));
    assert_eq!(
        regions[0]["SectionName"],
        hcs_section_name(&vm.picture_region.unwrap().section_name)
    );
    // A cap is kept as set; 0 turns it off; no user, none. The window holds the cap's layout,
    // in which a grant that fits under the cap always finds a free range, so the cap is what
    // refuses (768 MiB: 23 GiB, a 32 GiB window; the 1 GiB power of two past the cap it was ran
    // out of free ranges before the cap). The VM's high MMIO room follows it.
    let capped = graphics_region(Some(USER_SID), Some(768), 32 * GIB).unwrap();
    assert_eq!(capped.window.cap_bytes, Some(768 << 20));
    assert_eq!(capped.window.window_bytes, 32 * GIB);
    let mut capped_vm = config();
    capped_vm.graphics_region = Some(capped.clone());
    let capped_gap = document(&capped_vm)["VirtualMachine"]["ComputeTopology"]["Memory"]
        ["HighMmioGapInMB"]
        .as_u64()
        .unwrap();
    assert!(capped_gap * (1 << 20) >= 2 * 32 * GIB, "{capped_gap}");
    assert_eq!(graphics_region(Some(USER_SID), Some(0), 32 * GIB), None);
    assert_eq!(graphics_region(None, None, 32 * GIB), None);
}

#[test]
fn pr7_a_vm_without_the_device_shares_graphics_memory_through_two_fixed_regions() {
    use dsa_host_windows::graphics_region::{
        data_section_name, fixed_grants_section_name, grants_section_name, graphics_region,
    };
    use dsa_host_windows::picture_region::hcs_section_name;
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;
    // The device was refused: the memory goes where it went before the device, two shared
    // memory regions the guest maps, not copies through the stream.
    let mut vm = config();
    vm.graphics_region =
        graphics_region(Some(USER_SID), None, 32 * GIB).map(|region| region.in_fixed_regions());
    let region = vm.graphics_region.clone().unwrap();
    assert!(!region.is_device());
    let doc = document(&vm);
    let devices = &doc["VirtualMachine"]["Devices"];
    assert!(devices.get("FlexibleIov").is_none(), "{devices}");
    assert!(doc["VirtualMachine"]["ComputeTopology"]["Memory"]
        .get("HighMmioGapInMB")
        .is_none());
    let regions = devices["SharedMemory"]["Regions"].as_array().unwrap();
    assert_eq!(regions.len(), 2, "{regions:?}");
    // The data region, which the guest writes: 512 MiB with no cap, as before the device.
    assert_eq!(
        regions[0]["SectionName"],
        hcs_section_name(&data_section_name(USER_SID, 512 * MIB))
    );
    assert_eq!(regions[0]["Length"], 512 * MIB);
    assert_eq!(regions[0]["AllowGuestWrite"], true);
    // The grants table, which it only reads, under a name of its own: the device's first unit,
    // which a renderer may still hold from a boot before at a smaller size, is never in its way.
    assert_eq!(
        regions[1]["SectionName"],
        hcs_section_name(&fixed_grants_section_name(USER_SID))
    );
    assert_ne!(
        fixed_grants_section_name(USER_SID),
        grants_section_name(USER_SID)
    );
    assert_eq!(regions[1]["Length"], 2 * MIB);
    assert_eq!(regions[1]["AllowGuestWrite"], false);
    // A cap is kept, up to what the guest kernel's release slots cover.
    let capped = graphics_region(Some(USER_SID), Some(256), 32 * GIB)
        .unwrap()
        .in_fixed_regions();
    assert_eq!(capped.fixed.unwrap().data_bytes, 256 * MIB);
    // A data region of another size has another name, so one a renderer still holds from a boot
    // with another cap is never in the way either.
    assert_eq!(
        capped.data_section(),
        data_section_name(USER_SID, 256 * MIB)
    );
    assert_ne!(capped.data_section(), region.data_section());
    // Beside the pictures' region, all three are in SharedMemory.
    vm.picture_region = dsa_host_windows::picture_region::picture_region(Some(USER_SID), None);
    let doc = document(&vm);
    let regions = doc["VirtualMachine"]["Devices"]["SharedMemory"]["Regions"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(regions, 3);
    // A Windows 10 host still gets none of them.
    let mut old = vm.clone();
    assert!(old.fit_to_build(19045, 3392));
    assert!(document(&old)["VirtualMachine"]["Devices"]
        .get("SharedMemory")
        .is_none());
}

#[test]
fn pr7_each_piece_has_a_section_name_of_its_own_boot_and_offset() {
    use dsa_host_windows::graphics_region::piece_section_name;
    let a = piece_section_name(USER_SID, 0x1234, 0x10000);
    assert!(
        a.starts_with(r"Global\DSA-GraphicsPiece-") && a.contains(USER_SID),
        "{a}"
    );
    assert_ne!(a, piece_section_name(USER_SID, 0x1234, 0x20000));
    // A piece a renderer kept from the boot before is never this boot's.
    assert_ne!(a, piece_section_name(USER_SID, 0x1235, 0x10000));
}

#[test]
fn pr7_each_unit_of_the_grants_table_has_a_section_name_of_its_own_boot_and_unit() {
    use dsa_host_windows::graphics_region::{
        grants_section_name, piece_section_name, table_unit_section_name,
    };
    let a = table_unit_section_name(USER_SID, 0x1234, 1);
    assert!(
        a.starts_with(r"Global\DSA-GraphicsTable-") && a.contains(USER_SID),
        "{a}"
    );
    assert_ne!(a, table_unit_section_name(USER_SID, 0x1234, 2));
    assert_ne!(a, table_unit_section_name(USER_SID, 0x1235, 1));
    // Never a piece's, nor the first unit's, which is there for the whole boot.
    assert_ne!(a, piece_section_name(USER_SID, 0x1234, 1));
    assert_ne!(a, grants_section_name(USER_SID));
}

#[test]
fn pr7_the_guest_address_of_the_picture_section_is_read_from_the_vms_properties() {
    use dsa_host_windows::picture_region::{guest_address_from_properties, properties_query};
    let query: Value = serde_json::from_str(&properties_query()).unwrap();
    assert_eq!(query["PropertyTypes"][0], "SharedMemoryRegion");
    let name = r"Global\DSA-VideoPictures-S-1-5-21-1";
    let properties = format!(
        r#"{{"Id":"dsa","SharedMemoryRegionInfo":[{{"SectionName":"Global\\other","GuestPhysicalAddress":1}},{{"SectionName":"{}","GuestPhysicalAddress":4429185024}}]}}"#,
        name.replace('\\', "\\\\")
    );
    assert_eq!(
        guest_address_from_properties(&properties, name),
        Some(0x1_0800_0000)
    );
    assert_eq!(
        guest_address_from_properties(&properties, "Global\\missing"),
        None
    );
    // HCS reports the section under the kernel path the document named it by.
    let reported = r#"{"SharedMemoryRegionInfo":[{"SectionName":"\\BaseNamedObjects\\DSA-VideoPictures-S-1-5-21-1","GuestPhysicalAddress":131072}]}"#;
    assert_eq!(guest_address_from_properties(reported, name), Some(131072));
    assert_eq!(guest_address_from_properties("not json", name), None);
    assert_eq!(guest_address_from_properties("{}", name), None);
}

fn document(config: &AndroidVmConfig) -> Value {
    config
        .to_hcs_document_for(GuestArch::X86_64)
        .expect("a valid configuration")
}

const BOOT_FOLDER: &str = r"C:\ProgramData\DSA\tmp\dsa-android-7-0";

/// An ARM64 VM's configuration: the kernel and the initrd in one boot folder, as the launcher
/// lays them out.
fn arm64_config() -> AndroidVmConfig {
    let mut config = config();
    let folder = PathBuf::from(BOOT_FOLDER);
    config.kernel = folder.join("Image");
    config.initrd = Some(folder.join("initrd.img"));
    config
}

fn arm64_document(config: &AndroidVmConfig) -> Value {
    config
        .to_hcs_document_for(GuestArch::Arm64)
        .expect("a valid ARM64 configuration")
}

#[test]
fn fr27_the_host_architecture_picks_the_guest_architecture() {
    let expected = if cfg!(target_arch = "aarch64") {
        GuestArch::Arm64
    } else {
        GuestArch::X86_64
    };
    assert_eq!(GuestArch::HOST, expected);
    let config = if GuestArch::HOST == GuestArch::Arm64 {
        arm64_config()
    } else {
        config()
    };
    assert_eq!(
        config.to_hcs_document().unwrap(),
        config.to_hcs_document_for(GuestArch::HOST).unwrap()
    );
    assert_eq!(
        config.full_kernel_cmdline(),
        config.full_kernel_cmdline_for(GuestArch::HOST)
    );
}

#[test]
fn fr27_an_arm64_boot_folder_stays_while_the_vm_runs() {
    use dsa_host_core::boot_files::BootFileReads;
    // ARM64's firmware reads the kernel and the initrd from the folder once the VM runs; an
    // empty folder left the VM running without a kernel.
    assert_eq!(
        GuestArch::Arm64.boot_file_reads(),
        BootFileReads::WhileRunning
    );
    // x86_64's direct kernel boot has read its files by the time the VM runs.
    assert_eq!(GuestArch::X86_64.boot_file_reads(), BootFileReads::AtStart);
}

#[test]
fn fr27_an_arm64_kernel_keeps_to_its_ram_and_off_the_shared_memory() {
    // HCS places the shared memory right after the VM's RAM. The ARM64 kernel took it for
    // RAM and faulted writing its page tables into the grants table; told its RAM (the size
    // HCS gives, rounded down to 2 MiB), it leaves everything above alone.
    let mut shared = arm64_config();
    shared.graphics_region = dsa_host_windows::graphics_region::graphics_region(
        Some("S-1-5-21-1-2-3-1001"),
        None,
        16 << 30,
    );
    let doc = arm64_document(&shared);
    assert_eq!(
        doc["VirtualMachine"]["ComputeTopology"]["Memory"]["SizeInMB"],
        4096
    );
    let options = doc["VirtualMachine"]["Chipset"]["Uefi"]["BootThis"]["OptionalData"]
        .as_str()
        .unwrap();
    let words: Vec<&str> = options.split_whitespace().collect();
    let mem: Vec<&&str> = words.iter().filter(|w| w.starts_with("mem=")).collect();
    assert_eq!(mem, [&"mem=4096M"], "{options}");
    // The firmware's memory map goes to the console, the record of how it described the
    // regions.
    assert!(words.contains(&"efi=debug"), "{options}");
    // The same with no shared memory, so the console's header, written before the regions
    // are made or dropped, records the command line every attempt boots with.
    assert_eq!(
        arm64_config().full_kernel_cmdline_for(GuestArch::Arm64),
        shared.full_kernel_cmdline_for(GuestArch::Arm64)
    );
    // x86_64's firmware marks the regions reserved, and its RAM is not capped.
    let x86 = config().full_kernel_cmdline_for(GuestArch::X86_64);
    assert!(
        !x86.split_whitespace()
            .any(|w| w.starts_with("mem=") || w == "efi=debug"),
        "{x86}"
    );
}

#[test]
fn fr27_an_arm64_vm_boots_the_kernels_efi_stub_from_its_boot_folder() {
    let doc = arm64_document(&arm64_config());
    let chipset = &doc["VirtualMachine"]["Chipset"];
    assert!(
        chipset.get("LinuxKernelDirect").is_none(),
        "Hyper-V on ARM64 has no direct Linux boot"
    );
    assert_eq!(chipset["UseUtc"], true);
    let entry = &chipset["Uefi"]["BootThis"];
    assert_eq!(entry["DeviceType"], "VmbFs");
    assert_eq!(entry["VmbFsRootPath"], BOOT_FOLDER);
    assert_eq!(entry["DevicePath"], r"\Image");
    let options = entry["OptionalData"].as_str().unwrap();
    assert!(
        options.starts_with(
            "initrd=\\initrd.img earlycon=pl011,0xeffec000,115200 console=ttyAMA0,115200 \
             panic=-1 page_reporting.page_reporting_order=5"
        ),
        "{options}"
    );
    assert!(options.ends_with("androidboot.hardware=dsa"), "{options}");
    assert_eq!(
        entry.as_object().unwrap().len(),
        4,
        "only the fields HCS knows: {entry}"
    );
}

#[test]
fn fr27_an_arm64_kernel_gets_no_x86_parameters() {
    let options = arm64_config().full_kernel_cmdline_for(GuestArch::Arm64);
    for x86 in ["uart8250", "ttyS0", "memmap=", "ramoops.mem_address"] {
        assert!(!options.contains(x86), "{x86} in {options}");
    }
    // The last log lives on the pstore disk on both architectures, so no RAM is reserved.
    assert!(!options.contains("ramoops"), "{options}");
    let x86 = config().full_kernel_cmdline_for(GuestArch::X86_64);
    for arm in ["pl011", "ttyAMA0", "reserve_mem="] {
        assert!(!x86.contains(arm), "{arm} in {x86}");
    }
}

#[test]
fn fr27_an_arm64_vm_keeps_the_same_devices_memory_and_console_pipe() {
    let arm = arm64_document(&arm64_config());
    let x86 = document(&arm64_config());
    for key in ["ComputeTopology", "Devices"] {
        let (arm, x86) = (&arm["VirtualMachine"][key], &x86["VirtualMachine"][key]);
        assert_eq!(arm, x86, "{key}");
    }
    assert_eq!(
        arm["VirtualMachine"]["Devices"]["ComPorts"]["0"]["NamedPipe"],
        r"\\.\pipe\dsa-console-dsa-android-S-1-5-21-1"
    );
    assert_eq!(arm["VirtualMachine"]["StopOnReset"], true);
    assert_eq!(arm["SchemaVersion"]["Minor"], 3);
}

#[test]
fn fr27_an_arm64_vm_without_an_initrd_names_none() {
    let mut config = arm64_config();
    config.initrd = None;
    let doc = arm64_document(&config);
    let options = doc["VirtualMachine"]["Chipset"]["Uefi"]["BootThis"]["OptionalData"]
        .as_str()
        .unwrap();
    assert!(options.starts_with("earlycon=pl011"), "{options}");
}

#[test]
fn fr27_an_arm64_initrd_outside_the_kernels_folder_is_refused() {
    // The firmware reads only the boot folder, so it could not load the initrd.
    let mut outside = config();
    outside.initrd = Some(PathBuf::from(r"C:\ProgramData\DSA\initrd.img"));
    let error = outside
        .to_hcs_document_for(GuestArch::Arm64)
        .unwrap_err()
        .to_string();
    assert!(error.contains("kernel's folder"), "{error}");
    // x86_64 boots the files from wherever they are.
    document(&outside);
}

#[test]
fn fr2_the_vm_boots_its_kernel_directly_with_the_android_command_line() {
    let doc = document(&config());
    let kernel = &doc["VirtualMachine"]["Chipset"]["LinuxKernelDirect"];
    assert_eq!(kernel["KernelFilePath"], r"C:\Program Files\DSA\vm\kernel");
    assert!(
        kernel.get("InitRdPath").is_none(),
        "no initrd was configured"
    );
    let cmdline = kernel["KernelCmdLine"].as_str().unwrap();
    assert!(
        cmdline.starts_with(
            "earlycon=uart8250,io,0x3f8,115200 console=ttyS0,115200 panic=-1 \
             page_reporting.page_reporting_order=5"
        ),
        "{cmdline}"
    );
    assert!(!cmdline.contains("hvc0"), "{cmdline}");
    assert!(cmdline.ends_with("androidboot.hardware=dsa"), "{cmdline}");
    assert_eq!(doc["SchemaVersion"]["Major"], 2);
    assert_eq!(doc["ShouldTerminateOnLastHandleClosed"], true);
}

#[test]
fn nfr2_the_vm_faults_and_frees_memory_in_small_pieces_where_the_build_can() {
    let mut fine = config();
    fine.fine_grained_memory = true;
    let doc = document(&fine);
    let memory = &doc["VirtualMachine"]["ComputeTopology"]["Memory"];
    assert_eq!(memory["BackingPageSize"], "Small");
    assert_eq!(memory["FaultClusterSizeShift"], 4);
    assert_eq!(memory["DirectMapFaultClusterSizeShift"], 4);

    let doc = document(&config());
    let memory = &doc["VirtualMachine"]["ComputeTopology"]["Memory"];
    assert_eq!(memory.get("BackingPageSize"), None);
    assert_eq!(memory.get("FaultClusterSizeShift"), None);
    assert_eq!(memory.get("DirectMapFaultClusterSizeShift"), None);
}

#[test]
fn nfr2_the_guest_is_told_the_fault_cluster_and_compacts_only_for_whole_block_reporting() {
    // Small backing pages with 64 KiB fault clusters, reporting every free 4 KiB page: the
    // guest reports again the free pages Hyper-V backs again with a neighbour, and does not
    // compact, which would only move memory into pages Hyper-V had taken back.
    let mut fine = config();
    fine.fine_grained_memory = true;
    fine.page_reporting_order = 0;
    let cmdline = fine.full_kernel_cmdline_for(GuestArch::X86_64);
    assert!(
        cmdline
            .contains("page_reporting.page_reporting_order=0 page_reporting.fault_cluster_order=4"),
        "{cmdline}"
    );
    assert!(!cmdline.contains("memory_compaction"), "{cmdline}");
    // The same words reach the ARM64 firmware's boot entry.
    let arm = fine.full_kernel_cmdline_for(GuestArch::Arm64);
    assert!(
        arm.contains("page_reporting.fault_cluster_order=4"),
        "{arm}"
    );

    // Large backing pages, reporting 2 MiB blocks: no cluster to tell, and compaction
    // gathers the blocks.
    let mut blocks = config();
    blocks.page_reporting_order = 9;
    let cmdline = blocks.full_kernel_cmdline_for(GuestArch::X86_64);
    assert!(!cmdline.contains("fault_cluster_order"), "{cmdline}");
    assert!(
        cmdline
            .contains("page_reporting.page_reporting_order=9 androidboot.dsa.memory_compaction=on"),
        "{cmdline}"
    );
}

#[test]
fn nfr1_the_guest_waits_a_second_before_it_reports_freed_pages() {
    // A 4K video frees and allocates 11 MiB pictures 30 times a second; reported at once,
    // the host took each back and faulted it in again, 20 GiB a minute. With the wait, what is
    // freed and reused within it stays with the guest, at every reporting order.
    for order in [0, 9] {
        let mut vm = config();
        vm.fine_grained_memory = order == 0;
        vm.page_reporting_order = order;
        for arch in [GuestArch::X86_64, GuestArch::Arm64] {
            let cmdline = vm.full_kernel_cmdline_for(arch);
            assert_eq!(
                cmdline.matches("page_reporting.delay_ms=1000").count(),
                1,
                "{cmdline}"
            );
        }
    }
}

#[test]
fn nfr2_fine_grained_memory_is_only_used_on_builds_with_the_teardown_fix() {
    assert!(fine_grained_memory_supported(26100, 0));
    assert!(fine_grained_memory_supported(26300, 0));
    assert!(fine_grained_memory_supported(22000, 2360));
    assert!(fine_grained_memory_supported(22631, 2360));
    assert!(!fine_grained_memory_supported(22000, 1969));
    assert!(fine_grained_memory_supported(20348, 1970));
    assert!(!fine_grained_memory_supported(20348, 1969));
    assert!(fine_grained_memory_supported(19045, 3393));
    assert!(!fine_grained_memory_supported(19045, 3392));
    assert!(!fine_grained_memory_supported(19041, 9999));
}

#[test]
fn nfr2_the_vm_memory_is_set_up_to_return_to_the_host() {
    let doc = document(&config());
    let memory = &doc["VirtualMachine"]["ComputeTopology"]["Memory"];
    assert_eq!(memory["AllowOvercommit"], true);
    assert_eq!(memory["EnableDeferredCommit"], true);
    assert_eq!(memory["EnableColdDiscardHint"], true);
    assert_eq!(memory["EnableColdHint"], true);
    assert_eq!(memory.get("EnableHotHint"), None);
    assert_eq!(
        memory["SizeInMB"], 4096,
        "rounded down to the 2 MiB granularity"
    );
    assert_eq!(
        doc["VirtualMachine"]["ComputeTopology"]["Processor"]["Count"],
        4
    );
}

#[test]
fn fr2_the_system_image_is_read_only_and_the_data_disk_writable_and_sparse() {
    let doc = document(&config());
    let disks = &doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"];
    assert_eq!(disks["0"]["Path"], r"C:\Program Files\DSA\vm\system.vhdx");
    assert_eq!(disks["0"]["ReadOnly"], true);
    assert_eq!(
        disks["1"]["Path"],
        r"C:\Users\me\AppData\Local\DSA\data.vhdx"
    );
    assert_eq!(disks["1"]["ReadOnly"], false);
    assert_eq!(disks["1"]["AlwaysAllowSparseFiles"], true);
}

#[test]
fn fr21_the_pstore_disk_is_attached_writable_after_the_other_disks() {
    let doc = document(&config());
    let disks = &doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"];
    assert_eq!(
        disks["2"]["Path"],
        r"C:\Users\me\AppData\Local\DSA\pstore.vhd"
    );
    assert_eq!(disks["2"]["ReadOnly"], false);
    assert_eq!(disks["2"]["Type"], "VirtualDisk");

    let mut one_disk = config();
    one_disk.system_image = None;
    let doc = document(&one_disk);
    let disks = &doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"];
    assert_eq!(
        disks["0"]["Path"],
        r"C:\Users\me\AppData\Local\DSA\data.vhdx"
    );
    assert_eq!(
        disks["1"]["Path"],
        r"C:\Users\me\AppData\Local\DSA\pstore.vhd"
    );
}

#[test]
fn nfr1_the_zram_backing_disk_is_attached_writable_after_every_other_disk() {
    let zram = r"C:\ProgramData\DSA\users\S-1-5-21-1\zram-backing.vhd";
    let mut vm = config();
    vm.addon_disk = Some(PathBuf::from(r"C:\Users\me\AppData\Local\DSA\addons.vhd"));
    vm.zram_disk = Some(PathBuf::from(zram));
    let doc = document(&vm);
    let disks = &doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"];
    // The disks before it keep their places: system, data, pstore, add-ons.
    assert_eq!(
        disks["3"]["Path"],
        r"C:\Users\me\AppData\Local\DSA\addons.vhd"
    );
    assert_eq!(disks["4"]["Path"], zram);
    assert_eq!(disks["4"]["ReadOnly"], false);
    assert_eq!(disks["4"]["Type"], "VirtualDisk");
    // Without one there is no such disk.
    let doc = document(&config());
    let disks = doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"]
        .as_object()
        .unwrap()
        .clone();
    assert!(disks
        .values()
        .all(|d| !d["Path"].as_str().unwrap().ends_with("zram-backing.vhd")));
    // A relative path is refused like any other disk's.
    vm.zram_disk = Some(PathBuf::from("zram-backing.vhd"));
    assert!(vm.to_hcs_document_for(GuestArch::X86_64).is_err());
    assert_eq!(
        dsa_host_windows::paths::zram_disk_beside(std::path::Path::new(
            r"D:\DSA\users\S-1\android.vhdx"
        )),
        PathBuf::from(r"D:\DSA\users\S-1\zram-backing.vhd")
    );
}

#[test]
fn fr32_the_addon_disk_is_attached_read_only_after_the_pstore_disk() {
    let mut with_addons = config();
    with_addons.addon_disk = Some(PathBuf::from(r"C:\Users\me\AppData\Local\DSA\addons.vhd"));
    let doc = document(&with_addons);
    let disks = &doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"];
    assert_eq!(
        disks["3"]["Path"],
        r"C:\Users\me\AppData\Local\DSA\addons.vhd"
    );
    assert_eq!(disks["3"]["ReadOnly"], true);
    assert_eq!(disks["3"]["Type"], "VirtualDisk");
    // Without add-ons there is no fourth disk.
    let doc = document(&config());
    assert!(doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"]["3"].is_null());
    assert_eq!(
        dsa_host_windows::paths::addon_disk_beside(std::path::Path::new(
            r"C:\Users\me\AppData\Local\DSA\android.vhdx"
        )),
        PathBuf::from(r"C:\Users\me\AppData\Local\DSA\addons.vhd")
    );
}

#[test]
fn fr21_the_kernel_keeps_its_last_log_on_the_pstore_disk_not_in_ram() {
    let doc = document(&config());
    let cmdline = doc["VirtualMachine"]["Chipset"]["LinuxKernelDirect"]["KernelCmdLine"]
        .as_str()
        .unwrap();
    assert!(
        cmdline.contains(&format!(
            "pstore_blk.blkdev=PARTUUID={}",
            dsa_host_core::disk::pstore::PARTITION_UUID
        )),
        "{cmdline}"
    );
    assert!(cmdline.contains("pstore_blk.best_effort=y"), "{cmdline}");
    // A panic ends the VM, so a RAM region would keep nothing and only cost memory.
    assert!(!cmdline.contains("ramoops"), "{cmdline}");
    assert!(!cmdline.contains("memmap="), "{cmdline}");

    let mut without = config();
    without.pstore_disk = None;
    let doc = document(&without);
    let cmdline = doc["VirtualMachine"]["Chipset"]["LinuxKernelDirect"]["KernelCmdLine"]
        .as_str()
        .unwrap();
    assert!(!cmdline.contains("pstore_blk"), "{cmdline}");
    assert!(doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"]["2"].is_null());
}

const SYSTEM_ONLY: &str = "D:P(A;;FA;;;SY)";

/// The service table entry of vsock `port` in `doc`.
fn socket_entry(doc: &Value, port: u32) -> Value {
    let guid = Guid::vsock_service(port).to_string();
    doc["VirtualMachine"]["Devices"]["HvSocket"]["HvSocketConfig"]["ServiceTable"][&guid].clone()
}

#[test]
fn pr1_a_port_the_table_does_not_name_is_systems_alone() {
    let doc = document(&config());
    let sockets = &doc["VirtualMachine"]["Devices"]["HvSocket"]["HvSocketConfig"];
    assert_eq!(sockets["DefaultBindSecurityDescriptor"], SYSTEM_ONLY);
    assert_eq!(sockets["DefaultConnectSecurityDescriptor"], SYSTEM_ONLY);
}

#[test]
fn pr1_only_system_binds_the_services_ports() {
    let doc = document(&config());
    // Control, log, folder sharing, KeyMint and DNS.
    for port in [5000, 5001, 5590, 5604, 5605] {
        let entry = socket_entry(&doc, port);
        assert_eq!(entry["BindSecurityDescriptor"], SYSTEM_ONLY, "port {port}");
        assert_eq!(
            entry["ConnectSecurityDescriptor"], SYSTEM_ONLY,
            "port {port}"
        );
    }
}

#[test]
fn pr1_the_vms_user_binds_the_window_managers_and_renderers_ports() {
    let doc = document(&config());
    let user = format!("D:P(A;;FA;;;SY)(A;;FA;;;{USER_SID})");
    // Graphics command stream and process pipe, audio, video, camera, sensors.
    for port in [5566, 5567, 5568, 5569, 5572, 5580] {
        let entry = socket_entry(&doc, port);
        assert_eq!(
            entry["BindSecurityDescriptor"],
            user.as_str(),
            "port {port}"
        );
        // The guest dials these; nobody on the host does.
        assert_eq!(
            entry["ConnectSecurityDescriptor"], SYSTEM_ONLY,
            "port {port}"
        );
    }
}

#[test]
fn pr1_only_system_dials_the_guests_own_ports() {
    let doc = document(&config());
    // adb in developer mode, and Android's shared storage.
    for port in [5555, 5591] {
        let entry = socket_entry(&doc, port);
        assert_eq!(
            entry["ConnectSecurityDescriptor"], SYSTEM_ONLY,
            "port {port}"
        );
        assert_eq!(entry["BindSecurityDescriptor"], SYSTEM_ONLY, "port {port}");
    }
}

#[test]
fn pr1_the_table_names_every_port_dsa_uses_and_no_other() {
    let doc = document(&config());
    let table = doc["VirtualMachine"]["Devices"]["HvSocket"]["HvSocketConfig"]["ServiceTable"]
        .as_object()
        .expect("a service table");
    let mut ports: Vec<u32> = table
        .keys()
        .map(|guid| {
            guid.parse::<Guid>()
                .ok()
                .and_then(|g| g.vsock_port())
                .unwrap_or_else(|| panic!("{guid} is not a vsock port's service ID"))
        })
        .collect();
    ports.sort_unstable();
    assert_eq!(
        ports,
        [5000, 5001, 5555, 5566, 5567, 5568, 5569, 5572, 5580, 5590, 5591, 5604, 5605]
    );
}

#[test]
fn pr1_moved_control_and_log_ports_keep_their_rights() {
    let mut cfg = config();
    cfg.socket_ports.control_port = 6000;
    cfg.socket_ports.log_port = 6001;
    let doc = document(&cfg);
    for port in [6000, 6001] {
        assert_eq!(
            socket_entry(&doc, port)["BindSecurityDescriptor"],
            SYSTEM_ONLY
        );
    }
    assert!(socket_entry(&doc, 5000).is_null());
}

#[test]
fn pr1_dsa_hostd_run_by_hand_binds_the_services_ports_as_its_own_account() {
    let admin = "S-1-5-21-1004336348-1177238915-682003330-500";
    let mut cfg = config();
    cfg.socket_ports.service_sid = Some(admin.into());
    let doc = document(&cfg);
    let service = format!("D:P(A;;FA;;;SY)(A;;FA;;;{admin})");
    assert_eq!(
        socket_entry(&doc, 5000)["BindSecurityDescriptor"],
        service.as_str()
    );
    assert_eq!(
        doc["VirtualMachine"]["Devices"]["HvSocket"]["HvSocketConfig"]
            ["DefaultBindSecurityDescriptor"],
        service.as_str()
    );
    assert_eq!(
        socket_entry(&doc, 5566)["BindSecurityDescriptor"],
        format!("{service}(A;;FA;;;{USER_SID})").as_str()
    );
    // Running for themselves, the account is named once.
    cfg.socket_ports.service_sid = Some(USER_SID.into());
    let doc = document(&cfg);
    assert_eq!(
        socket_entry(&doc, 5566)["BindSecurityDescriptor"],
        format!("D:P(A;;FA;;;SY)(A;;FA;;;{USER_SID})").as_str()
    );
}

#[test]
fn fr3_every_user_of_the_vm_binds_the_window_managers_ports() {
    let mut cfg = config();
    let second_sid = "S-1-5-21-999999999-888888888-777777777-1002";
    cfg.socket_sids.push(second_sid.to_string());
    let doc = document(&cfg);
    let bind_sddl = socket_entry(&doc, 5566)["BindSecurityDescriptor"]
        .as_str()
        .expect("BindSecurityDescriptor string")
        .to_string();
    assert!(bind_sddl.contains(&format!("(A;;FA;;;{USER_SID})")));
    assert!(bind_sddl.contains(&format!("(A;;FA;;;{second_sid})")));
    assert!(bind_sddl.starts_with(SYSTEM_ONLY));
    assert_eq!(
        socket_entry(&doc, 5000)["BindSecurityDescriptor"],
        SYSTEM_ONLY
    );
}

#[test]
fn fr2_an_initrd_is_passed_when_configured() {
    let mut with_initrd = config();
    with_initrd.initrd = Some(PathBuf::from(r"C:\Program Files\DSA\vm\initrd.img"));
    let doc = document(&with_initrd);
    assert_eq!(
        doc["VirtualMachine"]["Chipset"]["LinuxKernelDirect"]["InitRdPath"],
        r"C:\Program Files\DSA\vm\initrd.img"
    );
}

/// One way to break a valid configuration.
type Breakage = Box<dyn Fn(&mut AndroidVmConfig)>;

#[test]
fn fr2_configurations_that_cannot_make_a_vm_are_refused_with_the_reason() {
    let cases: Vec<(&str, Breakage)> = vec![
        (
            "must be absolute",
            Box::new(|c| c.kernel = PathBuf::from("kernel")),
        ),
        (
            "must be absolute",
            Box::new(|c| c.data_disk = PathBuf::from(r"data\disk.vhdx")),
        ),
        ("too little", Box::new(|c| c.memory_mb = 256)),
        ("at least one processor", Box::new(|c| c.processors = 0)),
        (
            "not a SID",
            Box::new(|c| c.socket_sids = vec!["S-1-5-x)(A;;FA;;;WD".into()]),
        ),
        (
            "not a SID",
            Box::new(|c| c.socket_ports.service_sid = Some("S-1-5-x)(A;;FA;;;WD".into())),
        ),
        ("outside 0 to 10", Box::new(|c| c.page_reporting_order = 12)),
    ];
    for (expected, break_it) in cases {
        let mut broken = config();
        break_it(&mut broken);
        let error = broken
            .to_hcs_document_for(GuestArch::X86_64)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(expected),
            "expected {expected:?} in {error:?}"
        );
    }
}

#[test]
fn fr2_the_runtime_id_is_read_from_the_vm_properties() {
    let id = "1c4f0e0a-6b2d-4a7e-9f3b-2d5c8e7a9b10";
    let expected: Guid = id.parse().unwrap();
    for document in [
        format!(r#"{{"Id":"dsa","RuntimeId":"{id}","State":"Running"}}"#),
        format!(r#"{{"RuntimeID":"{{{id}}}"}}"#),
    ] {
        assert_eq!(
            runtime_id_from_properties(&document),
            Some(expected),
            "{document}"
        );
    }
    assert_eq!(runtime_id_from_properties("not json"), None);
    assert_eq!(runtime_id_from_properties(r#"{"RuntimeId":"nope"}"#), None);
}

#[test]
fn fr2_the_guest_console_goes_to_a_named_pipe_on_the_first_serial_port() {
    let doc = document(&config());
    let ports = &doc["VirtualMachine"]["Devices"]["ComPorts"];
    assert_eq!(
        ports,
        &serde_json::json!({ "0": { "NamedPipe": r"\\.\pipe\dsa-console-dsa-android-S-1-5-21-1" } })
    );
    let cmdline = doc["VirtualMachine"]["Chipset"]["LinuxKernelDirect"]["KernelCmdLine"]
        .as_str()
        .unwrap();
    assert!(
        cmdline.contains("earlycon=uart8250,io,0x3f8,115200"),
        "COM1 from the first instruction: {cmdline}"
    );
    assert!(cmdline.contains("console=ttyS0,115200"), "{cmdline}");
    // The other devices are still there.
    assert!(doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"]["1"].is_object());
    assert!(doc["VirtualMachine"]["Devices"]["HvSocket"].is_object());
}

#[test]
fn fr2_each_vm_has_its_own_console_pipe() {
    use dsa_host_windows::vm::console_pipe_path;
    assert_eq!(
        console_pipe_path("dsa-android-S-1-5-21-1-2-3-1001"),
        r"\\.\pipe\dsa-console-dsa-android-S-1-5-21-1-2-3-1001"
    );
    assert_ne!(console_pipe_path("a"), console_pipe_path("b"));
}

#[test]
fn fr2_without_a_console_pipe_the_vm_has_no_serial_port() {
    let mut without = config();
    without.console_pipe = None;
    let doc = document(&without);
    assert!(doc["VirtualMachine"]["Devices"].get("ComPorts").is_none());
}

#[test]
fn fr2_a_console_pipe_that_is_not_a_local_pipe_is_refused() {
    for bad in [
        r"C:\console",
        r"\\.\pipe\",
        r"\\server\pipe\x",
        r#"\\.\pipe\a"b"#,
    ] {
        let mut broken = config();
        broken.console_pipe = Some(bad.into());
        let error = broken
            .to_hcs_document_for(GuestArch::X86_64)
            .unwrap_err()
            .to_string();
        assert!(error.contains("console pipe"), "{bad:?}: {error}");
    }
}

#[test]
fn the_memory_process_is_named_vmmem_dsa_when_a_suffix_is_set() {
    let mut config = config();
    config.hosting_process_name_suffix = Some(HOSTING_PROCESS_NAME_SUFFIX.into());
    let doc = document(&config);
    let memory = &doc["VirtualMachine"]["ComputeTopology"]["Memory"];
    assert_eq!(memory["HostingProcessNameSuffix"], "DSA");
}

#[test]
fn the_memory_process_keeps_its_plain_name_without_a_suffix() {
    let doc = document(&config());
    let memory = &doc["VirtualMachine"]["ComputeTopology"]["Memory"];
    assert!(
        memory.get("HostingProcessNameSuffix").is_none(),
        "a build that does not know the field rejects the whole document"
    );
}

#[test]
fn the_memory_process_suffix_is_only_used_where_hcs_accepts_it() {
    assert!(!hosting_process_name_suffix_supported(19045, 5000));
    assert!(!hosting_process_name_suffix_supported(22000, 70));
    assert!(hosting_process_name_suffix_supported(22000, 71));
    assert!(hosting_process_name_suffix_supported(22138, 0));
    assert!(!hosting_process_name_suffix_supported(22350, 0));
    assert!(!hosting_process_name_suffix_supported(22419, 0));
    assert!(hosting_process_name_suffix_supported(22420, 0));
    assert!(hosting_process_name_suffix_supported(26100, 0));
}

#[test]
fn nfr2_the_guest_kernel_sets_little_memory_aside_at_boot() {
    for arch in [GuestArch::X86_64, GuestArch::Arm64] {
        let cmdline = if arch == GuestArch::Arm64 {
            arm64_config().full_kernel_cmdline_for(arch)
        } else {
            config().full_kernel_cmdline_for(arch)
        };
        let words: Vec<&str> = cmdline.split_whitespace().collect();
        // No bounce buffer on x86_64, whose VMBus devices never use one. arm64 keeps 4 MiB, not
        // the 64 MiB default: without one its kmalloc rounds every allocation up to 128 bytes.
        let swiotlb: Vec<&&str> = words.iter().filter(|w| w.starts_with("swiotlb=")).collect();
        let expected = if arch == GuestArch::Arm64 {
            "swiotlb=2048"
        } else {
            "swiotlb=noforce"
        };
        assert_eq!(swiotlb, [&expected], "{cmdline}");
        // No KFENCE pool, and hash tables sized for a desktop guest rather than its memory.
        for word in [
            "kfence.sample_interval=0",
            "dhash_entries=65536",
            "ihash_entries=32768",
            "thash_entries=16384",
            "uhash_entries=1024",
        ] {
            assert!(words.contains(&word), "{word} in {cmdline}");
        }
        // Nothing reserves RAM for a crash kernel or a RAM log.
        for reserving in ["crashkernel=", "ramoops.mem_size", "memmap=", "cma="] {
            assert!(!cmdline.contains(reserving), "{reserving} in {cmdline}");
        }
        // The user's own parameters still come last, so they can override these.
        assert!(cmdline.ends_with("androidboot.hardware=dsa"), "{cmdline}");
    }
}

fn direct_mapped(addon_bytes: Option<u64>) -> dsa_host_windows::vm::DirectMapped {
    dsa_host_windows::vm::DirectMapped {
        system_disk: PathBuf::from(r"C:\ProgramData\DSA\direct-mapped\17.0.0-1.vhd"),
        system_bytes: 1800 << 20,
        addon_bytes,
        support: dsa_host_core::direct_mapped::ImageSupport {
            fstab_suffix: "dsa_dax".into(),
            system_disk: dsa_host_core::direct_mapped_disk::SystemDisk {
                format: dsa_host_core::direct_mapped_disk::FORMAT,
                bytes: 1800 << 20,
                sha256: "ab".repeat(32),
                super_bytes: 1600 << 20,
            },
            verified_partitions: vec!["odm".into()],
        },
    }
}

#[test]
fn nfr1_a_direct_mapped_vm_maps_its_read_only_disks_as_persistent_memory() {
    let mut vm = config();
    vm.addon_disk = Some(PathBuf::from(r"C:\Users\me\AppData\Local\DSA\addons.vhd"));
    vm.kernel_cmdline =
        "androidboot.boot_devices=vmbus androidboot.fstab_suffix=dsa androidboot.hardware=dsa"
            .into();
    vm.direct_mapped = Some(direct_mapped(Some(300 << 20)));
    let doc = document(&vm);
    let devices = &doc["VirtualMachine"]["Devices"];
    // The system disk and the add-on disk are read-only persistent memory, mapped from their
    // flat VHD files, and no longer SCSI disks; the user's disk and the pstore disk stay there.
    let pmem = &devices["VirtualPMem"];
    assert_eq!(
        pmem["Devices"]["0"]["HostPath"],
        r"C:\ProgramData\DSA\direct-mapped\17.0.0-1.vhd"
    );
    assert_eq!(
        pmem["Devices"]["1"]["HostPath"],
        r"C:\Users\me\AppData\Local\DSA\addons.vhd"
    );
    for device in ["0", "1"] {
        assert_eq!(pmem["Devices"][device]["ReadOnly"], true, "{device}");
        assert_eq!(pmem["Devices"][device]["ImageFormat"], "Vhd1", "{device}");
    }
    assert_eq!(pmem["MaximumCount"], 2, "no empty devices");
    assert_eq!(pmem["MaximumSizeBytes"], 1800u64 << 20);
    // Backed by a mapping of the file, which the host can drop and read again, never by
    // memory of the VM's own.
    assert_eq!(pmem["Backing"], "Virtual");
    let disks = devices["Scsi"]["0"]["Attachments"].as_object().unwrap();
    let mut paths: Vec<&str> = disks
        .values()
        .map(|d| d["Path"].as_str().unwrap())
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            r"C:\Users\me\AppData\Local\DSA\data.vhdx",
            r"C:\Users\me\AppData\Local\DSA\pstore.vhd"
        ]
    );
    assert_eq!(disks["0"]["ReadOnly"], false);
    // The guest boots the image's mount table for the mode, with the persistent memory's
    // platform device among the boot devices, each named once.
    let cmdline = vm.full_kernel_cmdline_for(GuestArch::X86_64);
    assert!(
        cmdline.contains(" androidboot.boot_devices=vmbus,nfit "),
        "{cmdline}"
    );
    assert!(
        cmdline.contains(" androidboot.fstab_suffix=dsa_dax "),
        "{cmdline}"
    );
    assert_eq!(cmdline.matches("androidboot.fstab_suffix=").count(), 1);
    assert!(cmdline.ends_with("androidboot.hardware=dsa"), "{cmdline}");
}

#[test]
fn nfr1_without_the_direct_mapped_mode_the_disks_stay_on_scsi() {
    let mut vm = config();
    vm.addon_disk = Some(PathBuf::from(r"C:\Users\me\AppData\Local\DSA\addons.vhd"));
    let doc = document(&vm);
    assert!(doc["VirtualMachine"]["Devices"]
        .get("VirtualPMem")
        .is_none());
    let disks = &doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"];
    assert_eq!(disks["0"]["Path"], r"C:\Program Files\DSA\vm\system.vhdx");
    assert_eq!(
        disks["3"]["Path"],
        r"C:\Users\me\AppData\Local\DSA\addons.vhd"
    );
    assert!(!vm
        .full_kernel_cmdline_for(GuestArch::X86_64)
        .contains("dsa_dax"));
    // A direct-mapped boot with no add-on disk to map keeps an attached one on SCSI.
    vm.direct_mapped = Some(direct_mapped(None));
    let doc = document(&vm);
    let pmem = &doc["VirtualMachine"]["Devices"]["VirtualPMem"];
    assert_eq!(pmem["MaximumCount"], 1);
    assert!(pmem["Devices"].get("1").is_none());
    let disks = &doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"];
    assert_eq!(
        disks["2"]["Path"],
        r"C:\Users\me\AppData\Local\DSA\addons.vhd"
    );
}

#[test]
fn nfr1_a_direct_mapped_vm_that_could_not_map_its_disks_is_refused() {
    let mut vm = config();
    let mut mapped = direct_mapped(None);
    mapped.system_bytes = (1800 << 20) + 4096;
    vm.direct_mapped = Some(mapped);
    let why = vm
        .to_hcs_document_for(GuestArch::X86_64)
        .unwrap_err()
        .to_string();
    assert!(why.contains("whole number of 2 MiB"), "{why}");
    let mut arm = arm64_config();
    arm.direct_mapped = Some(direct_mapped(None));
    let why = arm
        .to_hcs_document_for(GuestArch::Arm64)
        .unwrap_err()
        .to_string();
    assert!(why.contains("x86_64"), "{why}");
}

#[test]
fn nfr1_the_mapped_disks_views_are_named_as_windows_names_them() {
    use dsa_host_windows::mapped_pages::{device_path, drive_of};
    let volume = r"\Device\HarddiskVolume3";
    assert_eq!(
        device_path(r"C:\ProgramData\DSA\direct-mapped", volume).as_deref(),
        Some(r"\Device\HarddiskVolume3\ProgramData\DSA\direct-mapped")
    );
    assert_eq!(
        device_path(
            r"\\?\C:\ProgramData\DSA\users\S-1-5-21-1\addons.vhd\",
            volume
        )
        .as_deref(),
        Some(r"\Device\HarddiskVolume3\ProgramData\DSA\users\S-1-5-21-1\addons.vhd")
    );
    assert_eq!(
        device_path("C:/ProgramData/DSA", volume).as_deref(),
        Some(r"\Device\HarddiskVolume3\ProgramData\DSA")
    );
    assert_eq!(device_path(r"\\server\share\x.vhd", volume), None);
    assert_eq!(
        drive_of(std::path::Path::new(r"c:\ProgramData\DSA")).as_deref(),
        Some("C:")
    );
    assert_eq!(drive_of(std::path::Path::new(r"\\server\share")), None);
}

#[test]
fn nfr1_only_the_views_of_the_mapped_disks_are_given_back() {
    use dsa_host_windows::mapped_pages::is_within;
    let folder = r"\Device\HarddiskVolume3\ProgramData\DSA\direct-mapped";
    let addons = r"\Device\HarddiskVolume3\ProgramData\DSA\users\S-1-5-21-1\addons.vhd";
    // As the VM's memory process names its view of the system disk.
    let system =
        r"\Device\HarddiskVolume3\ProgramData\DSA\direct-mapped\17.0.0-16373615-15-dev.14.vhd";
    assert!(is_within(system, folder));
    assert!(is_within(&system.to_ascii_uppercase(), folder));
    assert!(is_within(addons, addons));
    // A folder that starts with the same name, another user's disk, another volume.
    assert!(!is_within(
        r"\Device\HarddiskVolume3\ProgramData\DSA\direct-mapped-old\a.vhd",
        folder
    ));
    assert!(!is_within(
        r"\Device\HarddiskVolume3\ProgramData\DSA\users\S-1-5-21-2\addons.vhd",
        addons
    ));
    assert!(!is_within(
        r"\Device\HarddiskVolume4\ProgramData\DSA\direct-mapped\a.vhd",
        folder
    ));
}

#[test]
fn fr2_a_windows_10_host_gets_a_document_with_schema_2_3_settings_only() {
    let mut config = config();
    config.picture_region =
        dsa_host_windows::picture_region::picture_region(Some("S-1-5-21-1-2-3-1001"), None);
    config.graphics_region = dsa_host_windows::graphics_region::graphics_region(
        Some("S-1-5-21-1-2-3-1001"),
        None,
        16 << 30,
    );
    for (build, ubr) in [(19041, 1), (19044, 6456), (19045, 3392)] {
        let mut fitted = config.clone();
        assert!(fitted.fit_to_build(build, ubr));
        let doc = document(&fitted);
        let vm = &doc["VirtualMachine"];
        let disks = &vm["Devices"]["Scsi"]["0"]["Attachments"];
        assert!(disks["1"].get("AlwaysAllowSparseFiles").is_none());
        assert!(vm["Devices"].get("SharedMemory").is_none());
        let memory = &vm["ComputeTopology"]["Memory"];
        assert!(memory.get("BackingPageSize").is_none());
        assert!(memory.get("HostingProcessNameSuffix").is_none());
    }
}

#[test]
fn pr3_without_gpu_paravirtualization_the_vm_has_no_gpu_settings() {
    for (arch, config) in [
        (GuestArch::X86_64, config()),
        (GuestArch::Arm64, arm64_config()),
    ] {
        let doc = config.to_hcs_document_for(arch).unwrap();
        let memory = &doc["VirtualMachine"]["ComputeTopology"]["Memory"];
        assert!(memory.get("HighMmioGapInMB").is_none(), "{memory}");
        assert!(doc["VirtualMachine"]["ComputeTopology"]
            .get("Gpu")
            .is_none());
        let cmdline = config.full_kernel_cmdline_for(arch);
        assert!(!cmdline.contains("androidboot.dsa.gpu"), "{cmdline}");
        assert!(!cmdline.contains("androidboot.dsa.vulkan"), "{cmdline}");
    }
}

#[test]
fn fr2_a_newer_host_keeps_sparse_disks_and_shared_memory() {
    let mut config = config();
    config.graphics_region = dsa_host_windows::graphics_region::graphics_region(
        Some("S-1-5-21-1-2-3-1001"),
        None,
        16 << 30,
    );
    assert!(!config.fit_to_build(26100, 1));
    let doc = document(&config);
    let vm = &doc["VirtualMachine"];
    assert_eq!(
        vm["Devices"]["Scsi"]["0"]["Attachments"]["1"]["AlwaysAllowSparseFiles"],
        true
    );
    assert!(vm["Devices"].get("FlexibleIov").is_some());
    assert_eq!(
        vm["ComputeTopology"]["Memory"]["HostingProcessNameSuffix"],
        HOSTING_PROCESS_NAME_SUFFIX
    );
}

#[test]
fn pr3_gpu_paravirtualization_widens_the_high_mmio_window_and_tells_the_guest() {
    use dsa_host_windows::vm::{GPU_HIGH_MMIO_GAP_MB, GPU_PARAVIRTUALIZATION_CMDLINE};
    for (arch, mut config) in [
        (GuestArch::X86_64, config()),
        (GuestArch::Arm64, arm64_config()),
    ] {
        let without = config.to_hcs_document_for(arch).unwrap();
        config.gpu_paravirtualization = true;
        let doc = config.to_hcs_document_for(arch).unwrap();
        let memory = &doc["VirtualMachine"]["ComputeTopology"]["Memory"];
        assert_eq!(memory["HighMmioGapInMB"], GPU_HIGH_MMIO_GAP_MB);
        assert_eq!(GPU_HIGH_MMIO_GAP_MB, 16 * 1024);
        // HCS places the window: a fixed base would cap how far the VM's memory can grow.
        assert!(memory.get("HighMmioBaseInMB").is_none());
        // The GPU is assigned to the running VM, not in the document that creates it.
        assert!(doc["VirtualMachine"]["ComputeTopology"]
            .get("Gpu")
            .is_none());
        // Apart from the window and the boot's command line, nothing changes.
        let comparable = |doc: &Value| -> Value {
            let mut doc = doc.clone();
            doc["VirtualMachine"]["Chipset"] = Value::Null;
            if let Some(memory) = doc["VirtualMachine"]["ComputeTopology"]["Memory"].as_object_mut()
            {
                memory.remove("HighMmioGapInMB");
            }
            doc
        };
        assert_eq!(comparable(&doc), comparable(&without));
        let cmdline = config.full_kernel_cmdline_for(arch);
        assert!(
            cmdline.contains(GPU_PARAVIRTUALIZATION_CMDLINE),
            "{cmdline}"
        );
        let words: Vec<&str> = cmdline.split_whitespace().collect();
        assert!(words.contains(&"androidboot.dsa.gpu=dxg"), "{cmdline}");
        assert!(words.contains(&"androidboot.dsa.vulkan=dxg"), "{cmdline}");
    }
}

#[test]
fn pr3_a_vulkan_driver_named_in_the_configured_command_line_wins_over_dxg() {
    let mut config = config();
    config.gpu_paravirtualization = true;
    config.kernel_cmdline = "androidboot.dsa.vulkan=ranchu".into();
    let cmdline = config.full_kernel_cmdline_for(GuestArch::X86_64);
    let dxg = cmdline.find("androidboot.dsa.vulkan=dxg").unwrap();
    let own = cmdline.find("androidboot.dsa.vulkan=ranchu").unwrap();
    // Android keeps the last value of a repeated androidboot key.
    assert!(dxg < own, "{cmdline}");
    assert!(
        cmdline.ends_with("androidboot.dsa.vulkan=ranchu"),
        "{cmdline}"
    );
}

#[test]
fn fr2_the_sparse_disk_setting_and_shared_memory_follow_the_build() {
    assert!(!sparse_files_setting_supported(19045));
    assert!(!sparse_files_setting_supported(20348));
    assert!(sparse_files_setting_supported(22000));
    assert!(!shared_memory_regions_supported(19044));
    assert!(!shared_memory_regions_supported(19045));
    assert!(shared_memory_regions_supported(20348));
    assert!(shared_memory_regions_supported(26100));
}

#[test]
fn nfr9_a_host_side_attach_of_the_users_disk_passes_the_sparse_flag_on_builds_that_know_it() {
    use dsa_host_windows::vm::{
        user_disk_open_flags, OPEN_VIRTUAL_DISK_FLAG_SUPPORT_SPARSE_FILES_ANY_FS,
    };
    // virtdisk.h: "Open the backing store even if it is a sparse file, on any file system."
    assert_eq!(OPEN_VIRTUAL_DISK_FLAG_SUPPORT_SPARSE_FILES_ANY_FS, 0x400);
    for build in [22000, 22621, 26100, 26300] {
        assert_eq!(
            user_disk_open_flags(Some(build)),
            OPEN_VIRTUAL_DISK_FLAG_SUPPORT_SPARSE_FILES_ANY_FS,
            "build {build} opens the disk with the sparse file support"
        );
    }
    // An older virtdisk refuses a flag it does not know, so nothing is passed there.
    for build in [Some(19041), Some(19045), Some(20348), None] {
        assert_eq!(user_disk_open_flags(build), 0, "build {build:?}");
    }
}

#[test]
fn nfr9_a_build_that_does_not_know_the_sparse_flag_never_makes_the_disk_sparse() {
    use dsa_host_windows::vm::{sparse_disk_files_supported, user_disk_open_flags};
    for build in [Some(19041), Some(19045), Some(20348), None] {
        assert!(
            !sparse_disk_files_supported(build),
            "build {build:?} keeps the disk a plain file"
        );
    }
    // Wherever the disk is made sparse, HCS attaches it sparse and every host-side open passes
    // the flag: the three always agree.
    for build in [19045, 20348, 21999, 22000, 22631, 26100, 26300] {
        let sparse = sparse_disk_files_supported(Some(build));
        assert_eq!(
            sparse,
            sparse_files_setting_supported(build),
            "build {build}"
        );
        assert_eq!(
            sparse,
            user_disk_open_flags(Some(build)) != 0,
            "build {build}"
        );
        let mut vm = config();
        vm.fit_to_build(build, 0);
        assert_eq!(vm.always_allow_sparse_files, sparse, "build {build}");
    }
}

#[test]
fn pr3_the_gpu_assignment_request_gives_the_vm_every_host_gpu() {
    use dsa_host_windows::vm::{gpu_assignment_request, GPU_RESOURCE_PATH};
    let request: Value = serde_json::from_str(&gpu_assignment_request()).unwrap();
    assert_eq!(
        request["ResourcePath"],
        "VirtualMachine/ComputeTopology/Gpu"
    );
    assert_eq!(request["ResourcePath"], GPU_RESOURCE_PATH);
    assert_eq!(request["RequestType"], "Update");
    let settings = request["Settings"].as_object().unwrap();
    assert_eq!(settings["AssignmentMode"], "Mirror");
    assert_eq!(settings["AllowVendorExtension"], true);
    // Builds before 22545 refuse a request with the settings that turn presentation and GDI
    // acceleration off, so they are never sent.
    assert_eq!(settings.len(), 2, "{request}");
}

/// What HCS answered on each attempt in #1065, on a computer where no hypervisor ran.
const HYPER_V_NOT_INSTALLED: &str = "HcsCreateComputeSystem failed (HRESULT 0x80370102): \
    {\"Error\":-2143878910,\"ErrorMessage\":\"The virtual machine could not be started because \
    a required feature is not installed.\",\"ErrorEvents\":[{\"Message\":\"Cannot create system \
    'dsa-android' since Hyper-V is not installed on the host.\"}]}";

/// Runs [`start_dropping_shared_memory`] with the regions given, on a host that answers each
/// attempt from `answers` in turn. Returns the attempts made, the log, and the result.
fn start_against(
    graphics: bool,
    pictures: bool,
    answers: &[Result<(), &str>],
) -> (
    Vec<dsa_host_windows::vm::StartAttempt>,
    Vec<String>,
    Result<(), String>,
) {
    let (attempts, log, result) = start_with_device_against(false, graphics, pictures, answers);
    (
        attempts.into_iter().map(|(attempt, _)| attempt).collect(),
        log,
        result,
    )
}

/// An attempt at starting the VM, with the refusal of the attempt before.
type AttemptHeard = (dsa_host_windows::vm::StartAttempt, Option<String>);

/// As [`start_against`], with the graphics memory device or without it; each attempt comes
/// with the refusal it was told of.
fn start_with_device_against(
    graphics_device: bool,
    graphics: bool,
    pictures: bool,
    answers: &[Result<(), &str>],
) -> (Vec<AttemptHeard>, Vec<String>, Result<(), String>) {
    use dsa_host_windows::vm::start_dropping_shared_memory;
    let mut attempts = Vec::new();
    let mut log = Vec::new();
    let result = start_dropping_shared_memory(
        "dsa-android-test",
        graphics_device,
        graphics,
        pictures,
        &mut |attempt, refused| {
            let answer = answers[attempts.len()];
            attempts.push((attempt, refused.map(str::to_string)));
            answer.map_err(str::to_string)
        },
        &mut |line| log.push(line.to_string()),
    );
    (attempts, log, result)
}

#[test]
fn pr7_a_refused_graphics_memory_device_still_starts_android_with_shared_memory_not_copies() {
    use dsa_host_windows::vm::StartAttempt;
    // HDV would not let the service host the device: the same start goes on at once without
    // it, the graphics memory in fixed shared memory regions as before the device (never copied
    // through the stream), and nothing is reported as a failed start.
    let refused = "HCS would not let the service host the VM's devices (0x80070032)";
    let (attempts, log, result) =
        start_with_device_against(true, true, true, &[Err(refused), Ok(())]);
    assert_eq!(result, Ok(()), "no failed start");
    assert_eq!(
        attempts,
        [
            (StartAttempt::AsConfigured, None),
            (
                StartAttempt::WithoutGraphicsDevice,
                Some(refused.to_string())
            ),
        ],
        "only the device is left out, and the attempt hears why"
    );
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains(refused), "{log:?}");
    assert!(
        log[0].contains("goes through shared memory of a fixed size instead"),
        "{log:?}"
    );
    assert!(!log[0].contains("copied"), "{log:?}");
    assert!(!log[0].contains("  "), "one space between words: {log:?}");

    // A VM that HCS refuses as it is created with the device, or as it starts, goes the same way.
    let refused = "HcsCreateComputeSystem failed (HRESULT 0x80070057)";
    let (attempts, _, result) =
        start_with_device_against(true, false, false, &[Err(refused), Ok(())]);
    assert_eq!(result, Ok(()));
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[1].0, StartAttempt::WithoutGraphicsDevice);

    // A host that refuses every VM is not blamed on the device: every step is tried, and the
    // reason keeps the first and the last.
    let refused = Err(HYPER_V_NOT_INSTALLED);
    let (attempts, log, result) =
        start_with_device_against(true, true, true, &[refused, refused, refused, refused]);
    assert_eq!(
        attempts
            .iter()
            .map(|(attempt, _)| *attempt)
            .collect::<Vec<_>>(),
        [
            StartAttempt::AsConfigured,
            StartAttempt::WithoutGraphicsDevice,
            StartAttempt::WithoutGraphicsMemory,
            StartAttempt::WithoutPictureMemory
        ]
    );
    assert_eq!(log.len(), 4, "{log:?}");
    assert!(result.unwrap_err().contains("all 4 attempts"));
}

#[test]
fn fr14_a_vm_the_host_refuses_on_every_attempt_is_logged_and_keeps_its_first_and_last_reason() {
    use dsa_host_core::start_failure::virtualization_off;
    use dsa_host_windows::vm::StartAttempt;
    // #1065: refused with the memory shared for graphics, without it, and without the memory
    // for decoded video pictures. 1.0.0 logged only the first two.
    let refused = Err(HYPER_V_NOT_INSTALLED);
    let (attempts, log, result) = start_against(true, true, &[refused, refused, refused]);
    assert_eq!(
        attempts,
        [
            StartAttempt::AsConfigured,
            StartAttempt::WithoutGraphicsMemory,
            StartAttempt::WithoutPictureMemory
        ]
    );
    assert_eq!(
        log.len(),
        3,
        "every attempt's reason is in the log: {log:?}"
    );
    assert!(log[0].contains("memory shared for graphics") && log[0].contains("0x80370102"));
    assert!(log[1].contains("decoded video pictures") && log[1].contains("0x80370102"));
    assert_eq!(
        log[2],
        format!("dsa-android-test: Android did not start ({HYPER_V_NOT_INSTALLED})")
    );
    let why = result.unwrap_err();
    assert!(why.starts_with(HYPER_V_NOT_INSTALLED), "{why}");
    assert!(why.contains("all 3 attempts"), "{why}");
    assert!(virtualization_off(&why), "{why}");

    // Different reasons: the session's reason keeps the first beside the last.
    let (_, log, result) = start_against(
        true,
        true,
        &[
            Err("HcsCreateComputeSystem failed (HRESULT 0x8037010d)"),
            Err("HcsCreateComputeSystem failed (HRESULT 0x8037010d)"),
            refused,
        ],
    );
    assert_eq!(log.len(), 3);
    let why = result.unwrap_err();
    assert!(
        why.starts_with(HYPER_V_NOT_INSTALLED),
        "the last first: {why}"
    );
    assert!(
        why.contains(
            "the first attempt, with shared memory, failed with: \
             HcsCreateComputeSystem failed (HRESULT 0x8037010d)"
        ),
        "{why}"
    );

    // A VM that starts once the graphics memory is left out says only what was left out.
    let (attempts, log, result) = start_against(true, true, &[refused, Ok(())]);
    assert!(result.is_ok());
    assert_eq!(attempts.len(), 2);
    assert_eq!(log.len(), 1, "{log:?}");

    // Without shared memory there is one attempt, and its reason as it is.
    let (attempts, log, result) = start_against(false, false, &[refused]);
    assert_eq!(attempts, [StartAttempt::AsConfigured]);
    assert_eq!(log.len(), 1);
    assert_eq!(result.unwrap_err(), HYPER_V_NOT_INSTALLED);
}

#[test]
fn fr26_the_hcs_document_shares_the_print_documents_section_for_the_guest_to_write() {
    use dsa_host_windows::print_section::{print_region, section_name};
    let mut vm = config();
    vm.print_region = print_region(Some(USER_SID), None);
    let region = vm.print_region.clone().expect("on by default");
    assert_eq!(region.section_name, section_name(USER_SID));
    assert!(region.section_name.starts_with(r"Global\"));
    assert_eq!(region.length, 64 << 20);
    let doc = document(&vm);
    let regions = &doc["VirtualMachine"]["Devices"]["SharedMemory"]["Regions"];
    assert_eq!(regions.as_array().map(Vec::len), Some(1));
    assert_eq!(
        regions[0]["SectionName"],
        format!(r"\BaseNamedObjects\DSA-PrintDocuments-{USER_SID}")
    );
    assert_eq!(regions[0]["Length"], 64u64 << 20);
    // The agent writes each document there.
    assert_eq!(regions[0]["AllowGuestWrite"], true);
    // The user's setting: 0 is none, another size is rounded up to whole 2 MiB.
    assert_eq!(print_region(Some(USER_SID), Some(0)), None);
    assert_eq!(
        print_region(Some(USER_SID), Some(33)).map(|r| r.length),
        Some(34 << 20)
    );
    assert_eq!(print_region(Some(USER_SID), Some(1)), None, "too small");
    assert_eq!(print_region(None, None), None);
}

#[test]
fn fr26_a_windows_build_without_shared_memory_regions_starts_without_the_print_documents_one() {
    let mut vm = config();
    vm.print_region = dsa_host_windows::print_section::print_region(Some(USER_SID), None);
    assert!(vm.fit_to_build(19044, 0));
    assert_eq!(vm.print_region, None);
}
