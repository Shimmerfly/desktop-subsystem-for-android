//! [Fix and restart]: which causes of virtualization being off it changes, the helper's
//! arguments and outcomes, and its words in every language.

use dsa_host_core::host_virtualization::{
    with_reading, HostVirtualization, HypervisorLaunch, Reading, VirtualizationCause,
};
use dsa_host_core::start_failure::host_problem;
use dsa_host_core::ui_language::UiLanguage;
use dsa_host_core::virtualization_fix::{
    all_texts, button_text, change_text, confirm_text, decide, fix_arguments, fixable_causes,
    fixes_in_reason, log_line, outcome, outcome_text, parse_requested, plan, ChangeResult,
    Decision, FixOutcome, FIX_COMMAND,
};

const FEATURE: VirtualizationCause = VirtualizationCause::PlatformFeatureOff;
const LAUNCH: VirtualizationCause = VirtualizationCause::HypervisorLaunchOff;
const FIRMWARE: VirtualizationCause = VirtualizationCause::FirmwareOff;

/// The refusal HCS gave in #1065 when no hypervisor ran.
const REFUSED: &str = "HcsCreateComputeSystem failed (HRESULT 0x80370102): Cannot create system \
     'dsa-android' since Hyper-V is not installed on the host.";

fn reading(
    firmware: Reading<bool>,
    feature: Reading<bool>,
    launch: Reading<HypervisorLaunch>,
) -> HostVirtualization {
    HostVirtualization {
        firmware_virtualization: firmware,
        vm_platform_feature: feature,
        hypervisor_launch: launch,
        hypervisor_running: false,
    }
}

/// #1065: the firmware and the feature on, the boot configuration keeping the hypervisor off.
fn issue_1065() -> HostVirtualization {
    reading(
        Reading::Known(true),
        Reading::Known(true),
        Reading::Known(HypervisorLaunch::Off),
    )
}

fn reason_with(reading: &HostVirtualization) -> String {
    format!(
        "{}\nconsole tail 0xdeadbeef",
        host_problem(&with_reading(REFUSED, reading))
    )
}

#[test]
fn fr1_only_a_cause_that_was_read_as_off_is_changed() {
    // Nothing read: the surfaces name all three causes, but nothing is offered or changed.
    let unknown = HostVirtualization::unknown();
    assert!(fixable_causes(&unknown).is_empty());
    assert!(fixes_in_reason(&reason_with(&unknown)).is_empty());
    assert_eq!(
        decide(&[FEATURE, LAUNCH], &unknown),
        [(FEATURE, Decision::NotRead), (LAUNCH, Decision::NotRead)]
    );

    // #1065: only the boot configuration was read as off, so only it changes, even when the
    // helper is asked for both.
    assert_eq!(fixable_causes(&issue_1065()), [LAUNCH]);
    assert_eq!(
        decide(&[FEATURE, LAUNCH], &issue_1065()),
        [(FEATURE, Decision::AlreadyOn), (LAUNCH, Decision::Change)]
    );

    // A cause read as off but not asked for is left alone: the user approved only the others.
    let both_off = reading(
        Reading::Known(true),
        Reading::Known(false),
        Reading::Known(HypervisorLaunch::Off),
    );
    assert_eq!(decide(&[LAUNCH], &both_off), [(LAUNCH, Decision::Change)]);

    // The feature read as off and the boot configuration not read: only the feature changes.
    let feature_off = reading(Reading::Unknown, Reading::Known(false), Reading::Unknown);
    assert_eq!(fixable_causes(&feature_off), [FEATURE]);
    assert_eq!(
        decide(&[FEATURE, LAUNCH], &feature_off),
        [(FEATURE, Decision::Change), (LAUNCH, Decision::NotRead)]
    );

    // A boot entry that sets another value, or none, does not turn the hypervisor off.
    let other = reading(
        Reading::Unknown,
        Reading::Known(true),
        Reading::Known(HypervisorLaunch::Other),
    );
    assert_eq!(decide(&[LAUNCH], &other), [(LAUNCH, Decision::AlreadyOn)]);

    // The firmware is never changed, whatever is read and asked.
    let firmware_off = reading(
        Reading::Known(false),
        Reading::Known(true),
        Reading::Known(HypervisorLaunch::Auto),
    );
    assert!(fixable_causes(&firmware_off).is_empty());
    assert!(decide(&[FIRMWARE], &firmware_off).is_empty());
}

#[test]
fn fr1_the_button_shows_only_for_a_fixable_cause_read_as_off() {
    // #1065.
    assert_eq!(fixes_in_reason(&reason_with(&issue_1065())), [LAUNCH]);
    // Both off: the feature first, then the boot configuration.
    let both = reading(
        Reading::Known(true),
        Reading::Known(false),
        Reading::Known(HypervisorLaunch::Off),
    );
    assert_eq!(fixes_in_reason(&reason_with(&both)), [FEATURE, LAUNCH]);
    // Only the firmware off: no button, only the instructions.
    let firmware_off = reading(
        Reading::Known(false),
        Reading::Known(true),
        Reading::Known(HypervisorLaunch::Auto),
    );
    assert!(fixes_in_reason(&reason_with(&firmware_off)).is_empty());
    // The firmware and the feature off: only the feature.
    let firmware_and_feature = reading(
        Reading::Known(false),
        Reading::Known(false),
        Reading::Known(HypervisorLaunch::Auto),
    );
    assert_eq!(
        fixes_in_reason(&reason_with(&firmware_and_feature)),
        [FEATURE]
    );
    // A reason without a reading (an older service, or no reading taken), and any reason that
    // is not virtualization being off, offer nothing.
    assert!(fixes_in_reason(&host_problem(REFUSED)).is_empty());
    assert!(fixes_in_reason("stopped on request").is_empty());
    assert!(fixes_in_reason(&host_problem(
        "the network service refused the VM's adapter"
    ))
    .is_empty());
    // A reading of the boot configuration as off on a line that is not the reason's first is
    // the console's, not the host's.
    let console = format!(
        "stopped on request\n{}",
        with_reading(REFUSED, &issue_1065())
    );
    assert!(fixes_in_reason(&console).is_empty());
}

#[test]
fn fr1_linux_and_macos_offer_no_fix() {
    // Those hosts read none of the three, and say so with the unknown reading.
    let reason = reason_with(&HostVirtualization::unknown());
    assert!(fixes_in_reason(&reason).is_empty());
    for lang in UiLanguage::ALL {
        let plan = plan(lang, &fixes_in_reason(&reason));
        assert!(plan.causes.is_empty());
        assert_eq!(plan.arguments, None);
    }
}

#[test]
fn fr1_the_helper_is_asked_for_exactly_the_causes_the_button_offers() {
    assert_eq!(
        fix_arguments(&[LAUNCH]).unwrap(),
        ["virtualization", "fix", "hypervisor_launch_off"]
    );
    // In the order the user fixes them, each once, without the firmware.
    assert_eq!(
        fix_arguments(&[LAUNCH, FIRMWARE, FEATURE, LAUNCH]).unwrap(),
        [
            "virtualization",
            "fix",
            "vm_platform_feature_off",
            "hypervisor_launch_off"
        ]
    );
    assert_eq!(fix_arguments(&[FIRMWARE]), None);
    assert_eq!(fix_arguments(&[]), None);
    // What the helper reads back is what was asked.
    let arguments = fix_arguments(&[FEATURE, LAUNCH]).unwrap();
    assert_eq!(&arguments[..2], FIX_COMMAND);
    let names: Vec<&str> = arguments[2..].iter().map(String::as_str).collect();
    assert_eq!(parse_requested(&names).unwrap(), [FEATURE, LAUNCH]);
}

#[test]
fn fr1_the_helper_reads_what_it_is_asked_for_and_refuses_the_rest() {
    assert_eq!(
        parse_requested(&["hypervisor_launch_off"]).unwrap(),
        [LAUNCH]
    );
    // Setup passes its property as one word, names separated by commas, or "1" or "all".
    assert_eq!(
        parse_requested(&["hypervisor_launch_off,vm_platform_feature_off"]).unwrap(),
        [FEATURE, LAUNCH]
    );
    assert_eq!(parse_requested(&["1"]).unwrap(), [FEATURE, LAUNCH]);
    assert_eq!(parse_requested(&["all"]).unwrap(), [FEATURE, LAUNCH]);
    // Nothing named, the firmware, or a name this build does not know: refused, and nothing
    // runs.
    assert!(parse_requested(&[]).is_err());
    assert!(parse_requested(&[""]).is_err());
    let firmware = parse_requested(&["firmware_virtualization_off"]).unwrap_err();
    assert!(firmware.contains("firmware"), "{firmware}");
    assert!(parse_requested(&["hypervisor_launch_off", "secure_boot_off"]).is_err());
    assert!(parse_requested(&["0"]).is_err());
}

#[test]
fn fr1_the_outcome_says_whether_to_ask_for_a_restart() {
    let changed = (LAUNCH, ChangeResult::Changed);
    let on = (FEATURE, ChangeResult::AlreadyOn);
    let failed = (
        FEATURE,
        ChangeResult::Failed("DismEnableFeature: 0x800f0922".into()),
    );
    let unread = (FEATURE, ChangeResult::NotRead);
    assert_eq!(outcome(&[on.clone(), changed.clone()]), FixOutcome::Changed);
    assert_eq!(
        outcome(std::slice::from_ref(&on)),
        FixOutcome::NothingToChange
    );
    assert_eq!(outcome(&[]), FixOutcome::NothingToChange);
    assert_eq!(
        outcome(&[failed.clone(), changed.clone()]),
        FixOutcome::PartlyChanged
    );
    assert_eq!(
        outcome(&[unread.clone(), changed]),
        FixOutcome::PartlyChanged
    );
    assert_eq!(outcome(std::slice::from_ref(&failed)), FixOutcome::Failed);
    assert_eq!(outcome(&[unread, on]), FixOutcome::Failed);

    for each in FixOutcome::ALL {
        assert_eq!(
            FixOutcome::from_exit_code(i32::from(each.exit_code())),
            each
        );
    }
    // The codes dsa ends with on its own, and anything unknown, are failures.
    for code in [1, 2, 3, -1, 3010] {
        assert_eq!(FixOutcome::from_exit_code(code), FixOutcome::Failed);
    }
    assert_eq!(FixOutcome::Changed.exit_code(), 0);
    assert!(FixOutcome::Changed.asks_restart());
    assert!(FixOutcome::PartlyChanged.asks_restart());
    assert!(FixOutcome::NothingToChange.asks_restart());
    assert!(!FixOutcome::Failed.asks_restart());
    assert!(!FixOutcome::NotAdministrator.asks_restart());
    assert!(!FixOutcome::Unsupported.asks_restart());

    let line = log_line(&[failed], FixOutcome::Failed);
    assert!(
        line.contains("vm_platform_feature_off: failed: DismEnableFeature"),
        "{line}"
    );
    assert!(line.contains("exit code 22"), "{line}");
}

#[test]
fn fr1_the_question_shows_exactly_what_will_change() {
    for lang in UiLanguage::ALL {
        let launch = change_text(lang, LAUNCH).unwrap();
        let feature = change_text(lang, FEATURE).unwrap();
        assert_eq!(change_text(lang, FIRMWARE), None);
        // #1065: the boot configuration alone.
        let text = confirm_text(lang, &[LAUNCH]);
        assert!(text.contains(launch), "{lang:?}: {text}");
        assert!(!text.contains(feature), "{lang:?}: {text}");
        assert_eq!(text.lines().count(), 2, "{lang:?}: {text}");
        // Both, the feature first.
        let text = confirm_text(lang, &[LAUNCH, FIRMWARE, FEATURE]);
        let (f, l) = (text.find(feature).unwrap(), text.find(launch).unwrap());
        assert!(f < l, "{lang:?}: {text}");
        assert_eq!(text.lines().count(), 3, "{lang:?}: {text}");

        let plan = plan(lang, &[LAUNCH]);
        assert_eq!(plan.causes, [LAUNCH]);
        assert_eq!(plan.confirm_text, confirm_text(lang, &[LAUNCH]));
        assert_eq!(plan.button, button_text(lang));
        assert_eq!(plan.outcomes.len(), FixOutcome::ALL.len());
        for (outcome, text) in &plan.outcomes {
            assert_eq!(*text, outcome_text(lang, *outcome));
        }
    }
}

#[test]
fn fr1_every_language_has_every_text_of_the_fix() {
    let english = all_texts(UiLanguage::English);
    for lang in UiLanguage::ALL {
        let texts = all_texts(lang);
        assert_eq!(texts.len(), english.len());
        for ((name, text), (_, in_english)) in texts.iter().zip(&english) {
            assert!(!text.trim().is_empty(), "{lang:?} {name} is empty");
            assert!(
                !text.contains(char::from_u32(0x2014).unwrap()),
                "{lang:?} {name} has an em dash: {text}"
            );
            assert!(
                !text.contains('{'),
                "{lang:?} {name} has a placeholder: {text}"
            );
            if lang != UiLanguage::English && *name != "confirm_action" {
                assert_ne!(text, in_english, "{lang:?} {name} is not translated");
            }
        }
        let get = |name: &str| texts.iter().find(|(n, _)| *n == name).unwrap().1;
        // The value set and the command words stay as Windows spells them.
        let launch = get("launch_change");
        assert!(
            launch.contains("hypervisorlaunchtype"),
            "{lang:?}: {launch}"
        );
        assert!(launch.contains("Auto"), "{lang:?}: {launch}");
        assert!(launch.contains("Off"), "{lang:?}: {launch}");
        assert!(get("feature_change").contains("Windows"), "{lang:?}");
        for name in ["partly", "failed"] {
            assert!(
                get(name).contains("virtualization-fix.log"),
                "{lang:?} {name}"
            );
        }
    }
    // The feature's name as each language's Windows calls it, as the cause's sentence does.
    assert!(change_text(UiLanguage::Korean, FEATURE)
        .unwrap()
        .contains("가상 머신 플랫폼"));
    assert!(change_text(UiLanguage::German, FEATURE)
        .unwrap()
        .contains("VM-Plattform"));
    assert_eq!(button_text(UiLanguage::Korean), "고치고 다시 시작");
    assert_eq!(button_text(UiLanguage::English), "Fix and restart");
}

#[test]
fn fr17_korean_fix_sentences_end_formally() {
    let labels = ["button", "confirm_action", "restart_now", "restart_later"];
    for (name, text) in all_texts(UiLanguage::Korean) {
        if labels.contains(&name) {
            continue;
        }
        assert!(
            text.ends_with("니다.")
                || text.ends_with("십시오.")
                || text.ends_with("니까?")
                || text.ends_with("니다)."),
            "{name}: {text}"
        );
    }
}
