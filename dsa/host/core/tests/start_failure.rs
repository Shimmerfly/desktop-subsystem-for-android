//! Telling a start the host refused apart from one the image failed.

use dsa_host_core::start_failure::{
    host_problem, host_problem_reason, host_problem_text, localized_host_problem, FailureSide,
};
use dsa_host_core::ui_language::UiLanguage;

#[test]
fn fr14_a_guest_that_printed_nothing_failed_on_the_host() {
    assert_eq!(FailureSide::from_guest_output(false), FailureSide::Host);
    assert_eq!(FailureSide::from_guest_output(true), FailureSide::Guest);
    assert_eq!(FailureSide::default(), FailureSide::Guest);
}

#[test]
fn fr14_a_boot_whose_console_was_not_kept_does_not_blame_the_image() {
    // Without a console nothing shows that the guest's kernel ran: a VM worker that died at
    // start looks the same as a guest that died later.
    assert_eq!(FailureSide::from_console(None), FailureSide::Host);
    assert_eq!(FailureSide::from_console(Some(false)), FailureSide::Host);
    assert_eq!(FailureSide::from_console(Some(true)), FailureSide::Guest);
}

#[test]
fn fr14_nfr5_a_vm_the_host_ended_is_the_hosts_failure_whatever_the_guest_printed() {
    // Hyper-V's worker, crosvm or the Virtualization framework ended the VM under a guest that
    // had already printed: the image is not to blame.
    for printed in [None, Some(false), Some(true)] {
        assert_eq!(
            FailureSide::from_ended_vm(true, printed),
            FailureSide::Host,
            "{printed:?}"
        );
    }
    // The host did not end it: the console decides, as for any boot.
    assert_eq!(FailureSide::from_ended_vm(false, None), FailureSide::Host);
    assert_eq!(
        FailureSide::from_ended_vm(false, Some(false)),
        FailureSide::Host
    );
    assert_eq!(
        FailureSide::from_ended_vm(false, Some(true)),
        FailureSide::Guest
    );
}

#[test]
fn fr14_a_host_problem_keeps_its_reason() {
    let reason = host_problem("HcsStartComputeSystem failed (HRESULT 0x8007042b)");
    assert_eq!(
        host_problem_reason(&reason),
        Some("HcsStartComputeSystem failed (HRESULT 0x8007042b)")
    );
    assert_eq!(host_problem_reason("the guest did not start: x"), None);
}

#[test]
fn fr14_every_language_says_a_host_problem_with_its_reason() {
    let reason = format!("{}\nconsole tail", host_problem("0x803b0014"));
    for lang in UiLanguage::ALL {
        let text = localized_host_problem(lang, &reason).unwrap();
        assert!(text.ends_with("0x803b0014"), "{lang:?}: {text}");
        assert!(!text.contains("{why}"), "{lang:?}: {text}");
        if lang != UiLanguage::English {
            assert_ne!(
                text,
                host_problem_text(UiLanguage::English, "0x803b0014"),
                "{lang:?} is translated"
            );
        }
    }
    assert_eq!(
        localized_host_problem(UiLanguage::Korean, "stopped on request"),
        None
    );
}

/// What the hypervisor service answered on each attempt in #1065, where no hypervisor ran.
const HYPER_V_NOT_INSTALLED: &str = "HcsCreateComputeSystem failed (HRESULT 0x80370102): \
    {\"Error\":-2143878910,\"ErrorMessage\":\"The virtual machine could not be started because \
    a required feature is not installed.\",\"ErrorEvents\":[{\"Message\":\"Cannot create system \
    'dsa-android' since Hyper-V is not installed on the host.\"}]}";

#[test]
fn fr14_virtualization_off_is_read_from_the_hosts_words_and_codes() {
    use dsa_host_core::start_failure::{virtualization_off, HYPERVISOR_NOT_RUNNING};
    for reason in [
        HYPER_V_NOT_INSTALLED.to_string(),
        host_problem(HYPER_V_NOT_INSTALLED),
        format!("the guest did not start: {HYPER_V_NOT_INSTALLED}"),
        "HcsStartComputeSystem failed (HRESULT 0xC0351000)".to_string(),
        "Cannot create system 'x' since Hyper-V is not installed on the host.".to_string(),
        "opening HCS: the Host Compute System is not available".to_string(),
        host_problem(HYPERVISOR_NOT_RUNNING),
    ] {
        assert!(virtualization_off(&reason), "{reason}");
    }
    for reason in [
        "HcsStartComputeSystem failed (HRESULT 0x8007000e)",
        "it did not finish booting within 300 seconds",
        // The console's hex numbers below the first line are addresses, not error codes.
        "the guest did not start: x\n[    0.1] mapped 0x80370102",
        "",
    ] {
        assert!(!virtualization_off(reason), "{reason}");
    }
}

#[test]
fn fr14_a_failure_recorded_for_the_host_is_told_apart_from_the_images() {
    use dsa_host_core::start_failure::host_side_reason;
    assert!(host_side_reason(&host_problem(
        "the network service refused"
    )));
    assert!(host_side_reason(&format!(
        "the guest did not start: {HYPER_V_NOT_INSTALLED}"
    )));
    assert!(!host_side_reason("17.0.0-1 did not finish booting"));
    assert!(!host_side_reason(
        "the guest did not start: 17.0.0-1 has no kernel"
    ));
}

#[test]
fn fr14_an_initrd_the_image_does_not_bring_is_the_images_failure_not_the_hosts() {
    use dsa_host_core::start_failure::{
        host_side_reason, is_image_problem, no_initrd, read_image_initrd,
    };
    // An image without an initrd: no host boots it.
    let none = no_initrd();
    assert!(is_image_problem(&none), "{none}");
    assert!(none.contains("initrd"), "{none}");
    assert!(!host_side_reason(&none), "{none}");

    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("start-failure-initrd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // One the image names, or the host looked for in its folder, that is not there.
    let missing = read_image_initrd(&dir.join("initrd.img")).unwrap_err();
    assert!(is_image_problem(&missing), "{missing}");
    assert!(missing.contains("initrd.img"), "{missing}");
    // One that is there but cannot be read as a file (here a folder in its place) is the
    // host's: the same image boots once the host can read it.
    let folder = dir.join("folder.img");
    std::fs::create_dir_all(&folder).unwrap();
    let unreadable = read_image_initrd(&folder).unwrap_err();
    assert!(!is_image_problem(&unreadable), "{unreadable}");
    // One that is there is read as it is.
    std::fs::write(dir.join("initrd.img"), b"a ramdisk").unwrap();
    assert_eq!(
        read_image_initrd(&dir.join("initrd.img")).unwrap(),
        b"a ramdisk"
    );
    // A host problem, and a console line below the first, are not the image's.
    assert!(!is_image_problem(&host_problem(
        "HcsCreateComputeSystem failed"
    )));
    assert!(!is_image_problem(&format!(
        "the guest did not start: x\n{none}"
    )));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fr14_a_file_of_the_image_that_is_missing_or_not_what_its_boot_needs_is_the_images_failure() {
    use dsa_host_core::start_failure::{
        host_side_reason, image_read_error, is_image_problem, read_error_side,
    };
    use std::io::{Error, ErrorKind};
    // Contents that are not what the boot needs: a file cut short, or not the format it should
    // be (a system disk that is not a disk, one with no partition table, a bad header). In a
    // file the image brings, no host boots it. In a file the host made (its copy of the
    // image's disk, cut short by a crash or a full disk; a user's disk) it is the host's: the
    // copy is made again, and a user's disk says nothing about the image.
    for kind in [ErrorKind::InvalidData, ErrorKind::UnexpectedEof] {
        assert_eq!(
            read_error_side(&Error::new(kind, "not a disk"), true),
            FailureSide::Guest,
            "{kind:?} in a file the image brings"
        );
        assert_eq!(
            read_error_side(&Error::new(kind, "not a disk"), false),
            FailureSide::Host,
            "{kind:?} in a file the host made"
        );
        assert_eq!(
            image_read_error("cut short", &Error::new(kind, "not a disk"), false),
            None,
            "{kind:?} in a file the host made"
        );
    }
    // A file the image brings that is not there is the image's; a file of the host's that is
    // not there (its own copy of a disk, a user's disk) is the host's to make again.
    let missing = Error::from(ErrorKind::NotFound);
    assert_eq!(read_error_side(&missing, true), FailureSide::Guest);
    assert_eq!(read_error_side(&missing, false), FailureSide::Host);
    // What the host can fix stays the host's: access denied, a file another program locked or
    // holds without sharing. The same image boots once the host can read it.
    let mut fixable = vec![Error::from(ErrorKind::PermissionDenied)];
    #[cfg(windows)]
    fixable.extend([
        Error::from_raw_os_error(5),  // ERROR_ACCESS_DENIED
        Error::from_raw_os_error(32), // ERROR_SHARING_VIOLATION
        Error::from_raw_os_error(33), // ERROR_LOCK_VIOLATION
    ]);
    #[cfg(unix)]
    fixable.extend([
        Error::from_raw_os_error(13), // EACCES
        Error::from_raw_os_error(16), // EBUSY
    ]);
    for error in &fixable {
        for image_brings in [true, false] {
            assert_eq!(
                read_error_side(error, image_brings),
                FailureSide::Host,
                "{error}, a file the image brings: {image_brings}"
            );
        }
    }

    // The account of a start says which, so the session counts it against the image.
    let not_a_disk = Error::new(ErrorKind::InvalidData, "a read past the end of the disk");
    let why = format!("cannot read the system disk's partitions: {not_a_disk}");
    let account = image_read_error(&why, &not_a_disk, true).expect("the image's");
    assert!(is_image_problem(&account), "{account}");
    assert!(account.contains(&why), "{account}");
    assert!(!host_side_reason(&account), "{account}");
    let why = format!("cannot read system.vhdx: {missing}");
    let account = image_read_error(&why, &missing, true).expect("the image's");
    assert!(is_image_problem(&account), "{account}");
    assert!(account.contains(&why), "{account}");
    // The host's leaves the account to the caller, which says the host could not read it.
    assert_eq!(image_read_error(&why, &missing, false), None);
    for error in &fixable {
        assert_eq!(image_read_error(&why, error, true), None, "{error}");
    }
}

#[test]
fn fr14_every_language_says_virtualization_is_off_with_its_three_fixes() {
    use dsa_host_core::start_failure::{
        virtualization_notification, virtualization_off_text, virtualization_off_title,
    };
    let english = virtualization_off_text(UiLanguage::English);
    for words in [
        "virtualization is off",
        "Intel VT-x or AMD-V",
        "UEFI/BIOS",
        "Task Manager",
        "\"Virtualization: Enabled\"",
        "\"Virtual Machine Platform\"",
        "`hypervisorlaunchtype Off`",
        "`bcdedit /set hypervisorlaunchtype auto`",
        "The Android version in use is kept",
        "restart the computer",
    ] {
        assert!(english.contains(words), "{words:?} in {english}");
    }
    let reason = format!("{}\nconsole tail", host_problem(HYPER_V_NOT_INSTALLED));
    for lang in UiLanguage::ALL {
        let text = virtualization_off_text(lang);
        // The three causes in every language: the firmware's virtualization, the Windows
        // feature, the boot configuration.
        for words in [
            "VT-x",
            "AMD-V",
            "UEFI/BIOS",
            "Windows",
            "hypervisorlaunchtype Off",
            "1.",
            "2.",
            "3.",
        ] {
            assert!(text.contains(words), "{lang:?}: {words:?} in {text}");
        }
        assert!(text.starts_with(virtualization_off_title(lang)), "{lang:?}");
        assert!(
            !text.contains('\n'),
            "{lang:?}: one line, for the status line"
        );
        assert!(
            !text.contains(char::from_u32(0x2014).unwrap()),
            "{lang:?}: no em dash"
        );
        if lang != UiLanguage::English {
            assert_ne!(text, english, "{lang:?} is translated");
        }
        // Every surface that shows a status's reason says it this way, not the raw error.
        assert_eq!(localized_host_problem(lang, &reason), Some(text.clone()));
        let notice = virtualization_notification(lang, &reason);
        assert_eq!(notice.title, virtualization_off_title(lang));
        assert!(text.ends_with(&notice.text), "{lang:?}");
        assert!(
            notice.key.starts_with("dsa:recovery:"),
            "shown as DSA's own"
        );
    }
}

mod found {
    //! Naming only the causes of virtualization being off that the host found.

    use super::HYPER_V_NOT_INSTALLED;
    use dsa_host_core::host_virtualization::{
        causes_in_reason, with_reading, HostVirtualization, HypervisorLaunch, Reading,
        VirtualizationCause,
    };
    use dsa_host_core::start_failure::{
        host_problem, localized_host_problem, virtualization_cause_text,
        virtualization_notification, virtualization_off_text, virtualization_off_title,
        virtualization_text,
    };
    use dsa_host_core::ui_language::UiLanguage;

    /// A computer where everything the host reads is as it should be, but for what `change`
    /// sets.
    fn reading(change: impl FnOnce(&mut HostVirtualization)) -> HostVirtualization {
        let mut reading = HostVirtualization {
            firmware_virtualization: Reading::Known(true),
            vm_platform_feature: Reading::Known(true),
            hypervisor_launch: Reading::Known(HypervisorLaunch::Auto),
            hypervisor_running: false,
        };
        change(&mut reading);
        reading
    }

    /// The status's last reason for a start the host refused, with `reading`, and the guest's
    /// console below it.
    fn refused(reading: &HostVirtualization) -> String {
        format!(
            "{}\nconsole tail 0x80370102",
            host_problem(&with_reading(HYPER_V_NOT_INSTALLED, reading))
        )
    }

    /// Checks that every language names `cause` and only it for `reading`.
    fn names_only(reading: HostVirtualization, cause: VirtualizationCause) {
        let reason = refused(&reading);
        assert_eq!(causes_in_reason(&reason), Some(vec![cause]));
        for lang in UiLanguage::ALL {
            let text = virtualization_text(lang, &reason);
            assert_eq!(localized_host_problem(lang, &reason), Some(text.clone()));
            assert!(
                text.starts_with(virtualization_off_title(lang)),
                "{lang:?}: {text}"
            );
            assert!(
                text.contains(virtualization_cause_text(lang, cause)),
                "{lang:?}: {text}"
            );
            for other in VirtualizationCause::ALL {
                if other != cause {
                    assert!(
                        !text.contains(virtualization_cause_text(lang, other)),
                        "{lang:?}: {other:?} in {text}"
                    );
                }
            }
            // One cause is not numbered as a list of them.
            assert!(!text.contains("1. "), "{lang:?}: {text}");
            assert!(!text.contains("2. "), "{lang:?}: {text}");
            assert_ne!(text, virtualization_off_text(lang), "{lang:?}");
            let notice = virtualization_notification(lang, &reason);
            assert_eq!(notice.title, virtualization_off_title(lang));
            assert!(text.ends_with(&notice.text), "{lang:?}");
        }
    }

    #[test]
    fn fr14_only_the_launch_type_off_names_only_the_bcdedit_step() {
        // #1065: the firmware and the feature were on; the boot configuration was not.
        let off = reading(|r| r.hypervisor_launch = Reading::Known(HypervisorLaunch::Off));
        names_only(off, VirtualizationCause::HypervisorLaunchOff);
        let english = virtualization_text(UiLanguage::English, &refused(&off));
        assert_eq!(
            english,
            "This computer cannot run Android because virtualization is off. The Android \
             version in use is kept. The boot configuration keeps the hypervisor from starting \
             (`hypervisorlaunchtype Off`): run `bcdedit /set hypervisorlaunchtype auto` as an \
             administrator. Then restart the computer."
        );
        for lang in UiLanguage::ALL {
            let text = virtualization_text(lang, &refused(&off));
            assert!(
                text.contains("bcdedit /set hypervisorlaunchtype auto"),
                "{lang:?}: {text}"
            );
            assert!(!text.contains("UEFI/BIOS"), "{lang:?}: {text}");
            assert!(!text.contains("VT-x"), "{lang:?}: {text}");
        }
        assert!(!english.contains("Virtual Machine Platform"), "{english}");
    }

    #[test]
    fn fr14_firmware_off_names_only_the_uefi_step() {
        let off = reading(|r| r.firmware_virtualization = Reading::Known(false));
        names_only(off, VirtualizationCause::FirmwareOff);
        for lang in UiLanguage::ALL {
            let text = virtualization_text(lang, &refused(&off));
            assert!(text.contains("UEFI/BIOS"), "{lang:?}: {text}");
            assert!(text.contains("VT-x"), "{lang:?}: {text}");
            assert!(!text.contains("bcdedit"), "{lang:?}: {text}");
            assert!(!text.contains("hypervisorlaunchtype"), "{lang:?}: {text}");
        }
    }

    #[test]
    fn fr14_feature_off_names_only_the_feature_step() {
        let off = reading(|r| r.vm_platform_feature = Reading::Known(false));
        names_only(off, VirtualizationCause::PlatformFeatureOff);
        for lang in UiLanguage::ALL {
            let text = virtualization_text(lang, &refused(&off));
            assert!(!text.contains("UEFI/BIOS"), "{lang:?}: {text}");
            assert!(!text.contains("bcdedit"), "{lang:?}: {text}");
        }
        let english = virtualization_text(UiLanguage::English, &refused(&off));
        assert!(
            english.contains("\"Virtual Machine Platform\""),
            "{english}"
        );
    }

    #[test]
    fn fr14_several_causes_found_are_each_named_and_numbered() {
        let off = reading(|r| {
            r.firmware_virtualization = Reading::Known(false);
            r.hypervisor_launch = Reading::Known(HypervisorLaunch::Off);
        });
        let reason = refused(&off);
        assert_eq!(
            causes_in_reason(&reason),
            Some(vec![
                VirtualizationCause::FirmwareOff,
                VirtualizationCause::HypervisorLaunchOff
            ])
        );
        for lang in UiLanguage::ALL {
            let text = virtualization_text(lang, &reason);
            let firmware = text
                .find(&format!(
                    "1. {}",
                    virtualization_cause_text(lang, VirtualizationCause::FirmwareOff)
                ))
                .unwrap_or_else(|| panic!("{lang:?}: {text}"));
            let launch = text
                .find(&format!(
                    "2. {}",
                    virtualization_cause_text(lang, VirtualizationCause::HypervisorLaunchOff)
                ))
                .unwrap_or_else(|| panic!("{lang:?}: {text}"));
            assert!(firmware < launch, "{lang:?}: {text}");
            assert!(
                !text.contains(virtualization_cause_text(
                    lang,
                    VirtualizationCause::PlatformFeatureOff
                )),
                "{lang:?}: {text}"
            );
            assert!(!text.contains("3. "), "{lang:?}: {text}");
        }
    }

    #[test]
    fn fr14_all_unknown_gives_the_three_cause_text() {
        let nothing = HostVirtualization::unknown();
        // Nothing read, a reason from before the host read anything, and a reading where
        // nothing read explains it: the three causes, as before.
        let everything_fine = reading(|_| {});
        for reason in [
            refused(&nothing),
            host_problem(HYPER_V_NOT_INSTALLED),
            refused(&everything_fine),
        ] {
            assert_eq!(
                causes_in_reason(&reason),
                Some(VirtualizationCause::ALL.to_vec()),
                "{reason}"
            );
            for lang in UiLanguage::ALL {
                assert_eq!(
                    virtualization_text(lang, &reason),
                    virtualization_off_text(lang),
                    "{lang:?}: {reason}"
                );
                assert_eq!(
                    localized_host_problem(lang, &reason),
                    Some(virtualization_off_text(lang))
                );
            }
        }
        // A reason that is not about virtualization names no cause.
        assert_eq!(causes_in_reason("stopped on request"), None);
        assert_eq!(
            causes_in_reason(&host_problem("HcsStartComputeSystem failed (0x8007042b)")),
            None
        );
    }

    #[test]
    fn fr14_every_language_has_each_virtualization_text() {
        for lang in UiLanguage::ALL {
            for cause in VirtualizationCause::ALL {
                let text = virtualization_cause_text(lang, cause);
                assert!(!text.is_empty(), "{lang:?}: {cause:?}");
                assert!(!text.contains('\n'), "{lang:?}: {cause:?}: one line");
                assert!(
                    !text.contains(char::from_u32(0x2014).unwrap()),
                    "{lang:?}: {cause:?}: no em dash"
                );
                if lang != UiLanguage::English {
                    assert_ne!(
                        text,
                        virtualization_cause_text(UiLanguage::English, cause),
                        "{lang:?}: {cause:?} is translated"
                    );
                }
                let words: &[&str] = match cause {
                    VirtualizationCause::FirmwareOff => &["VT-x", "AMD-V", "UEFI/BIOS"],
                    VirtualizationCause::PlatformFeatureOff => &["Windows"],
                    VirtualizationCause::HypervisorLaunchOff => &[
                        "`hypervisorlaunchtype Off`",
                        "`bcdedit /set hypervisorlaunchtype auto`",
                    ],
                };
                for words in words {
                    assert!(text.contains(words), "{lang:?}: {words:?} in {text}");
                }
            }
            // Each found cause's text, and two of them together, read as one line too.
            for reading in [
                reading(|r| r.firmware_virtualization = Reading::Known(false)),
                reading(|r| r.vm_platform_feature = Reading::Known(false)),
                reading(|r| r.hypervisor_launch = Reading::Known(HypervisorLaunch::Off)),
                reading(|r| {
                    r.vm_platform_feature = Reading::Known(false);
                    r.hypervisor_launch = Reading::Known(HypervisorLaunch::Off);
                }),
            ] {
                let text = virtualization_text(lang, &refused(&reading));
                assert!(!text.contains('\n'), "{lang:?}: {text}");
                assert!(
                    !text.contains(char::from_u32(0x2014).unwrap()),
                    "{lang:?}: {text}"
                );
                assert!(!text.contains("[virtualization"), "{lang:?}: {text}");
                if lang != UiLanguage::English {
                    assert_ne!(
                        text,
                        virtualization_text(UiLanguage::English, &refused(&reading)),
                        "{lang:?} is translated"
                    );
                }
            }
        }
    }

    #[test]
    fn fr14_the_hosts_reading_travels_on_the_reasons_first_line() {
        let off = reading(|r| {
            r.vm_platform_feature = Reading::Unknown;
            r.hypervisor_launch = Reading::Known(HypervisorLaunch::Off);
        });
        let tagged = with_reading("HcsCreateComputeSystem failed\nsecond line", &off);
        assert_eq!(
            tagged,
            "HcsCreateComputeSystem failed [virtualization: firmware=on, \
             platform_feature=unknown, hypervisor_launch=off, hypervisor_running=no]\n\
             second line"
        );
        assert_eq!(HostVirtualization::from_reason(&tagged), Some(off));
        assert_eq!(
            HostVirtualization::from_reason(&host_problem(&tagged)),
            Some(off)
        );
        // Only the first line counts: the console below it is the guest's.
        assert_eq!(
            HostVirtualization::from_reason(&format!("x\n{}", off.tag())),
            None
        );
        assert_eq!(HostVirtualization::from_reason(HYPER_V_NOT_INSTALLED), None);
        // Every value round-trips, a value this build does not know reads as unknown.
        for launch in [
            Reading::Known(HypervisorLaunch::Off),
            Reading::Known(HypervisorLaunch::Auto),
            Reading::Known(HypervisorLaunch::Other),
            Reading::Unknown,
        ] {
            let all = HostVirtualization {
                firmware_virtualization: Reading::Known(false),
                vm_platform_feature: Reading::Known(true),
                hypervisor_launch: launch,
                hypervisor_running: true,
            };
            assert_eq!(
                HostVirtualization::from_reason(&with_reading("x", &all)),
                Some(all)
            );
        }
        assert_eq!(
            HostVirtualization::from_reason(
                "x [virtualization: firmware=maybe, hypervisor_launch=later, other=1]"
            ),
            Some(HostVirtualization::unknown())
        );
    }
}

#[test]
fn fr14_the_desktop_is_told_virtualization_is_off_at_first_look_and_at_each_new_stop() {
    use dsa_host_core::session::SessionState;
    use dsa_host_core::start_failure::VirtualizationNotices;
    let off = host_problem(HYPER_V_NOT_INSTALLED);
    let mut notices = VirtualizationNotices::new();
    // A window manager that starts after the service found it: told at once.
    assert!(notices.observe(SessionState::Stopped, Some(&off)));
    // Once only while nothing changes.
    assert!(!notices.observe(SessionState::Stopped, Some(&off)));
    // The user opens an app; the start is refused again: told again.
    assert!(!notices.observe(SessionState::Starting, Some(&off)));
    assert!(notices.observe(SessionState::Stopped, Some(&off)));
    // Any other stop is not this notice.
    assert!(!notices.observe(SessionState::Stopped, Some("stopped on request")));
    assert!(!notices.observe(SessionState::Stopped, None));
    let mut fresh = VirtualizationNotices::new();
    assert!(!fresh.observe(SessionState::Stopped, Some("stopped on request")));
}
