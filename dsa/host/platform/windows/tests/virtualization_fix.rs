//! What `dsa virtualization fix` changes on Windows for each cause, decided from what the host
//! reads, and the privileges the boot configuration's reader and writer turn on.

use dsa_host_core::host_virtualization::VirtualizationCause;
use dsa_host_core::virtualization_fix::{decide, fixable_causes, Decision};
use dsa_host_windows::host_virtualization::{
    interpret, RawReadings, CURRENT_BOOT_ENTRY, FEATURE_DISABLED, FEATURE_ENABLED,
    HYPERVISOR_LAUNCH_AUTO, READ_PRIVILEGES, WRITE_PRIVILEGES,
};
use dsa_host_windows::paths::MachineRoot;
use dsa_host_windows::virtualization_fix::{log_file, FixStep, LOG_FILE};

const FEATURE: VirtualizationCause = VirtualizationCause::PlatformFeatureOff;
const LAUNCH: VirtualizationCause = VirtualizationCause::HypervisorLaunchOff;

fn raw(
    features: Result<Vec<(String, u32)>, String>,
    launch: Result<Option<u64>, String>,
) -> RawReadings {
    RawReadings {
        hypervisor_present: Some(false),
        firmware_enabled: Some(true),
        features,
        launch_type: launch,
    }
}

#[test]
fn fr1_only_a_cause_that_was_read_as_off_is_changed() {
    // #1065: the features on, the boot entry Off.
    let issue = interpret(&raw(
        Ok(vec![("VirtualMachinePlatform".into(), FEATURE_ENABLED)]),
        Ok(Some(0)),
    ));
    assert_eq!(fixable_causes(&issue), [LAUNCH]);
    let decided = decide(&[FEATURE, LAUNCH], &issue);
    assert_eq!(
        decided,
        [(FEATURE, Decision::AlreadyOn), (LAUNCH, Decision::Change)]
    );
    let steps: Vec<FixStep> = decided
        .iter()
        .filter(|(_, decision)| *decision == Decision::Change)
        .filter_map(|(cause, _)| FixStep::for_cause(*cause))
        .collect();
    assert_eq!(
        steps,
        [FixStep::SetBootInteger {
            object: CURRENT_BOOT_ENTRY,
            element: 0x2500_00f0,
            value: 1,
        }]
    );

    // The boot configuration not read (WMI refused, or it did not answer in time) and the
    // feature off: only the feature is changed.
    let unread = interpret(&raw(
        Ok(vec![("VirtualMachinePlatform".into(), FEATURE_DISABLED)]),
        Err("BcdStore.OpenStore: access denied".into()),
    ));
    assert_eq!(
        decide(&[FEATURE, LAUNCH], &unread),
        [(FEATURE, Decision::Change), (LAUNCH, Decision::NotRead)]
    );

    // A boot entry that does not set the value lets the hypervisor start: nothing to change.
    let not_set = interpret(&raw(
        Ok(vec![("VirtualMachinePlatform".into(), FEATURE_ENABLED)]),
        Ok(None),
    ));
    assert_eq!(decide(&[LAUNCH], &not_set), [(LAUNCH, Decision::AlreadyOn)]);
}

#[test]
fn fr1_each_change_is_the_one_windows_documents() {
    // Virtual Machine Platform, with the features it needs, through the DISM API.
    assert_eq!(
        FixStep::for_cause(FEATURE),
        Some(FixStep::EnableFeature {
            name: "VirtualMachinePlatform",
            enable_all: true,
        })
    );
    // hypervisorlaunchtype (BcdOSLoaderInteger_HypervisorLaunchType) of {current}, set to Auto.
    assert_eq!(CURRENT_BOOT_ENTRY, "{fa926493-6f1c-4193-a414-58f0b2456d1e}");
    assert_eq!(HYPERVISOR_LAUNCH_AUTO, 1);
    let launch = FixStep::for_cause(LAUNCH).unwrap();
    assert!(
        launch.describe().contains("0x250000f0, 1"),
        "{}",
        launch.describe()
    );
    assert!(
        launch.describe().contains(CURRENT_BOOT_ENTRY),
        "{}",
        launch.describe()
    );
    // The firmware cannot be changed from Windows.
    assert_eq!(FixStep::for_cause(VirtualizationCause::FirmwareOff), None);
    let feature = FixStep::for_cause(FEATURE).unwrap().describe();
    assert!(feature.contains("without a restart"), "{feature}");
}

#[test]
fn fr1_the_boot_configuration_is_read_with_backup_and_written_with_restore() {
    assert_eq!(READ_PRIVILEGES, ["SeBackupPrivilege"]);
    assert_eq!(
        WRITE_PRIVILEGES,
        ["SeBackupPrivilege", "SeRestorePrivilege"]
    );
}

#[test]
fn fr1_the_helper_logs_beside_the_service() {
    let root = MachineRoot::at(r"D:\DSA data");
    assert_eq!(log_file(&root), root.logs().join(LOG_FILE));
    assert_eq!(LOG_FILE, "virtualization-fix.log");
}
