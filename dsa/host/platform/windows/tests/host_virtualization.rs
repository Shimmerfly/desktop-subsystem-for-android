//! Reading what Windows answered about its hypervisor as the host's virtualization.

use dsa_host_core::host_virtualization::{
    HostVirtualization, HypervisorLaunch, Reading, VirtualizationCause,
};
use dsa_host_windows::host_virtualization::{
    interpret, log_line, RawReadings, FEATURE_ABSENT, FEATURE_DISABLED, FEATURE_ENABLED,
    READ_PRIVILEGES,
};

/// #1065: no hypervisor ran; the firmware's virtualization and both features were on, and the
/// boot entry said `hypervisorlaunchtype Off`.
fn issue_1065() -> RawReadings {
    RawReadings {
        hypervisor_present: Some(false),
        firmware_enabled: Some(true),
        features: Ok(vec![
            ("VirtualMachinePlatform".into(), FEATURE_ENABLED),
            ("Microsoft-Hyper-V-Hypervisor".into(), FEATURE_ENABLED),
        ]),
        launch_type: Ok(Some(0)),
    }
}

#[test]
fn fr14_windows_reads_the_boot_configuration_turning_the_hypervisor_off() {
    let raw = issue_1065();
    let reading = interpret(&raw);
    assert_eq!(
        reading,
        HostVirtualization {
            firmware_virtualization: Reading::Known(true),
            vm_platform_feature: Reading::Known(true),
            hypervisor_launch: Reading::Known(HypervisorLaunch::Off),
            hypervisor_running: false,
        }
    );
    assert_eq!(
        reading.causes(),
        vec![VirtualizationCause::HypervisorLaunchOff]
    );
    let line = log_line(&raw, &reading);
    for words in [
        "hypervisor running (CPUID): no",
        "(PF_VIRT_FIRMWARE_ENABLED): on",
        "VirtualMachinePlatform enabled",
        "Microsoft-Hyper-V-Hypervisor enabled",
        "(BCD {current}): off (0)",
        "the user is told only: hypervisor_launch_off",
        "hypervisor_launch=off",
    ] {
        assert!(line.contains(words), "{words:?} in {line}");
    }
    assert!(!line.contains('\n'), "one line: {line}");
}

#[test]
fn fr14_windows_reads_the_firmware_only_while_no_hypervisor_runs() {
    // A running hypervisor hides the processor's virtualization: false then says nothing.
    let running = RawReadings {
        hypervisor_present: Some(true),
        firmware_enabled: Some(false),
        ..issue_1065()
    };
    let reading = interpret(&running);
    assert_eq!(reading.firmware_virtualization, Reading::Unknown);
    assert!(reading.hypervisor_running);
    assert!(log_line(&running, &reading).contains("it reads off while a hypervisor runs"));
    // Where CPUID cannot be read, neither.
    let unread = RawReadings {
        hypervisor_present: None,
        firmware_enabled: Some(false),
        ..issue_1065()
    };
    assert_eq!(interpret(&unread).firmware_virtualization, Reading::Unknown);
    // With none running, it is the firmware's own word.
    let off = RawReadings {
        firmware_enabled: Some(false),
        launch_type: Ok(Some(1)),
        ..issue_1065()
    };
    assert_eq!(
        interpret(&off).causes(),
        vec![VirtualizationCause::FirmwareOff]
    );
}

#[test]
fn fr14_windows_reads_the_feature_as_on_when_either_hypervisor_feature_is_on() {
    let features = |found: Vec<(&str, u32)>| RawReadings {
        features: Ok(found
            .into_iter()
            .map(|(name, state)| (name.to_string(), state))
            .collect()),
        launch_type: Ok(Some(1)),
        ..issue_1065()
    };
    let feature = |raw: RawReadings| interpret(&raw).vm_platform_feature;
    assert_eq!(
        feature(features(vec![
            ("VirtualMachinePlatform", FEATURE_DISABLED),
            ("Microsoft-Hyper-V-Hypervisor", FEATURE_ENABLED),
        ])),
        Reading::Known(true)
    );
    assert_eq!(
        feature(features(vec![("VirtualMachinePlatform", FEATURE_DISABLED)])),
        Reading::Known(false)
    );
    assert_eq!(
        feature(features(vec![
            ("VirtualMachinePlatform", FEATURE_ABSENT),
            ("Microsoft-Hyper-V-Hypervisor", FEATURE_DISABLED),
        ])),
        Reading::Known(false)
    );
    // Not listed, or in a state Windows does not know: not a cause.
    assert_eq!(feature(features(vec![])), Reading::Unknown);
    assert_eq!(
        feature(features(vec![("VirtualMachinePlatform", 4)])),
        Reading::Unknown
    );
    let off = features(vec![("VirtualMachinePlatform", FEATURE_DISABLED)]);
    assert_eq!(
        interpret(&off).causes(),
        vec![VirtualizationCause::PlatformFeatureOff]
    );
}

#[test]
fn fr14_windows_names_nothing_it_could_not_read() {
    let raw = RawReadings {
        hypervisor_present: Some(false),
        firmware_enabled: None,
        features: Err("WMI did not answer within 20 s".into()),
        launch_type: Err("BcdStore.OpenStore: access denied".into()),
    };
    let reading = interpret(&raw);
    assert_eq!(reading, HostVirtualization::unknown());
    assert!(reading.causes().is_empty());
    assert_eq!(reading.causes_to_name(), VirtualizationCause::ALL.to_vec());
    let line = log_line(&raw, &reading);
    for words in [
        "not read: WMI did not answer within 20 s",
        "not read: BcdStore.OpenStore: access denied",
        "no cause found, so the user is told all three",
    ] {
        assert!(line.contains(words), "{words:?} in {line}");
    }
    // A boot entry that does not set it, or sets another value, is not a cause either.
    for launch_type in [Ok(None), Ok(Some(3))] {
        let raw = RawReadings {
            launch_type,
            ..issue_1065()
        };
        assert_eq!(
            interpret(&raw).hypervisor_launch,
            Reading::Known(HypervisorLaunch::Other)
        );
        assert!(interpret(&raw).causes().is_empty());
    }
}

#[test]
fn fr1_the_boot_configuration_is_read_with_the_backup_privilege() {
    // The BCD WMI provider asks the reader to hold the backup privilege enabled, as Microsoft's
    // samples do; the service turns it on for the reading thread only.
    assert_eq!(READ_PRIVILEGES, ["SeBackupPrivilege"]);
}
