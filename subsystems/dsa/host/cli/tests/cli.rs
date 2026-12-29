//! `dsa` against a running service, over the platform's real local transport.

use dsa_host_core::android_api::AndroidService;
use dsa_host_core::android_settings::{AndroidOptionsOf, AndroidSettings};
use dsa_host_core::ime::ImeEvent;
use dsa_host_core::input::PointerEvent;
use dsa_host_core::keys::KeyEvent;
use dsa_host_core::tasks::TaskRequestError;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use dsa_cli::{parse, Command as Cmd};
use dsa_host_core::android_api::conformance::{
    FakeAndroids, FakeProgramUpdates, LocalPair, RunningService,
};
use dsa_host_core::host_api::{ProgramUpdate, UserAndroid, UserGuest};
use dsa_host_core::session::SessionState;

fn args(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_string).collect()
}

#[test]
fn pr5_the_command_line_is_parsed() {
    let invocation = parse(&args("start --wait --timeout 5 --socket /tmp/x.sock")).unwrap();
    assert_eq!(invocation.command, Cmd::Start);
    assert!(invocation.wait);
    assert_eq!(invocation.timeout, Duration::from_secs(5));
    assert_eq!(invocation.endpoint.as_deref(), Some("/tmp/x.sock"));
    assert_eq!(parse(&args("status")).unwrap().command, Cmd::Status);
    assert!(parse(&args("")).unwrap_err().contains("usage"));
    assert!(
        parse(&args("start --user bob")).is_err(),
        "no option names another user"
    );
    assert!(parse(&args("stop --timeout soon")).is_err());
}

#[test]
fn pr3_settings_set_render_gpu_takes_only_what_dsa_gpus_lists() {
    use dsa_cli::render_gpu_choice;
    // What `dsa gpus --json` printed on the laptop of the report that `bogusvalue` was kept.
    let gpus = serde_json::json!({ "gpus": [
        { "name": "Intel(R) UHD Graphics", "luid": "00000000:00010e3c", "primary_display": true },
    ]});
    let refused = render_gpu_choice("bogusvalue", &gpus).unwrap_err();
    assert!(refused.contains("Intel(R) UHD Graphics"), "{refused}");
    assert_eq!(render_gpu_choice("uhd", &gpus).unwrap(), "uhd");
    // The automatic choice, and the other two keywords, whatever the list holds.
    assert_eq!(render_gpu_choice("display", &gpus).unwrap(), "display");
    assert_eq!(render_gpu_choice("Discrete", &gpus).unwrap(), "discrete");
    assert_eq!(
        render_gpu_choice("integrated", &gpus).unwrap(),
        "integrated"
    );
    // A platform whose `dsa gpus` lists nothing keeps a name as given.
    let none = serde_json::json!({ "gpus": [] });
    assert_eq!(render_gpu_choice("RTX", &none).unwrap(), "RTX");
}

#[test]
fn fr35_adb_shell_asks_for_root_like_an_app() {
    use dsa_cli::AppsAction;
    let invocation = parse(&args("apps root adb ask")).unwrap();
    assert_eq!(
        invocation.apps,
        Some(AppsAction::Root("com.android.shell".into(), "ask".into()))
    );
}

#[test]
fn fr21_dsa_logcat_takes_buffers_tag_filters_and_a_dump() {
    use dsa_host_core::guest_log::{LogBuffer, LogFilter, DEFAULT_BUFFERS, INFO, SILENT};
    let invocation = parse(&args(
        "logcat -d -b main,crash ActivityManager:I *:S --json",
    ))
    .unwrap();
    assert_eq!(invocation.command, Cmd::Logcat);
    assert!(invocation.dump);
    assert!(invocation.json);
    assert_eq!(
        invocation.log_filter,
        Some(LogFilter {
            buffers: LogBuffer::Main.bit() | LogBuffer::Crash.bit(),
            tags: vec![("ActivityManager".into(), INFO), ("*".into(), SILENT)],
        })
    );
    let plain = parse(&args("logcat")).unwrap();
    assert!(!plain.dump);
    assert_eq!(plain.log_filter.unwrap().buffers, DEFAULT_BUFFERS);
    assert!(parse(&args("logcat -b nope")).is_err());
    assert!(parse(&args("logcat Tag:Q")).is_err());

    let collect = parse(&args("logs collect -o diag.zip")).unwrap();
    assert_eq!(collect.command, Cmd::LogsCollect);
    assert_eq!(
        collect.output.as_deref(),
        Some(std::path::Path::new("diag.zip"))
    );
    assert!(parse(&args("logs collect")).is_err());
    assert!(parse(&args("logs")).is_err());
}

#[test]
fn fr21_dsa_logcat_prints_threadtime_or_one_json_object_a_line() {
    use dsa_host_core::guest_log::{LogBuffer, LogEntry, WARN};
    let entry = LogEntry {
        buffer: LogBuffer::System,
        priority: WARN,
        time_ns: 1_700_000_000_000_000_000,
        pid: 1,
        tid: 2,
        uid: 1000,
        tag: "Tag".into(),
        message: "hello".into(),
        dropped: 0,
    };
    let mut text = Vec::new();
    assert!(dsa_cli::logs::write_entries(
        &mut text,
        &[entry.clone(), LogEntry::dropped(3)],
        false
    ));
    assert_eq!(
        String::from_utf8(text).unwrap(),
        "2023-11-14 22:13:20.000     1     2 W Tag: hello\n--------- 3 records dropped\n"
    );
    let mut json = Vec::new();
    assert!(dsa_cli::logs::write_entries(&mut json, &[entry], true));
    let value: serde_json::Value =
        serde_json::from_slice(json.split(|b| *b == b'\n').next().unwrap()).unwrap();
    assert_eq!(value["priority"], "W");
    assert_eq!(value["buffer"], "system");
    assert_eq!(value["tag"], "Tag");
    assert_eq!(value["message"], "hello");
    assert_eq!(value["time"], "2023-11-14 22:13:20.000");
}

#[cfg(unix)]
fn local_pair() -> (LocalPair, String) {
    use dsa_host_unix::socket::{current_uid, UnixLocalConnector, UnixLocalListener};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    // Socket paths are limited to about 100 bytes, so the path is relative to the working
    // directory, which the `dsa` process inherits.
    fn relative_to_cwd(target: &Path) -> PathBuf {
        let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        let target = target.canonicalize().unwrap();
        let common = cwd
            .components()
            .zip(target.components())
            .take_while(|(a, b)| a == b)
            .count();
        let mut relative: PathBuf = cwd.components().skip(common).map(|_| "..").collect();
        relative.extend(target.components().skip(common));
        relative
    }
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cli");
    std::fs::create_dir_all(&dir).unwrap();
    let path = relative_to_cwd(&dir).join(format!(
        "{}-{}.sock",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let listener = UnixLocalListener::bind(&path, 0o600).unwrap();
    let endpoint = path.to_string_lossy().into_owned();
    (
        (
            Box::new(listener),
            Box::new(UnixLocalConnector { path }),
            format!("uid:{}", current_uid()),
        ),
        endpoint,
    )
}

#[cfg(windows)]
fn local_pair() -> (LocalPair, String) {
    use dsa_host_windows::pipe::{current_user_sid, NamedPipeConnector, NamedPipeListener};
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        "dsa-cli-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    // The test may run as a non-interactive account, which the default would not admit.
    let sddl = "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;AU)";
    let listener = NamedPipeListener::bind(&name, sddl).unwrap();
    (
        (
            Box::new(listener),
            Box::new(NamedPipeConnector { name: name.clone() }),
            current_user_sid().unwrap(),
        ),
        name,
    )
}

fn endpoint_flag() -> &'static str {
    if cfg!(windows) {
        "--pipe"
    } else {
        "--socket"
    }
}

fn dsa(endpoint: &str, line: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dsa"))
        .args(args(line))
        .args([endpoint_flag(), endpoint])
        .output()
        .expect("running dsa")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

#[test]
fn pr5_dsa_starts_and_stops_the_android_of_the_user_running_it() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());

    let status = dsa(&endpoint, "status");
    assert!(status.status.success(), "{}", stderr(&status));
    assert_eq!(
        stdout(&status),
        "Android: Stopped (last stopped: stopped on request)"
    );

    let started = dsa(&endpoint, "start --wait --timeout 10");
    assert!(started.status.success(), "{}", stderr(&started));
    assert_eq!(stdout(&started), "Android: Active");
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Active);

    let stopped = dsa(&endpoint, "stop --wait --timeout 10");
    assert!(stopped.status.success(), "{}", stderr(&stopped));
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);
}

#[test]
fn pr5_dsa_reports_why_the_service_refused() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids {
        refused: vec![user.clone()],
        ..FakeAndroids::default()
    });
    let _service = RunningService::start(listener, androids);
    let output = dsa(&endpoint, "start");
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains(&user), "{}", stderr(&output));
}

#[test]
fn pr5_dsa_says_when_the_service_is_not_running() {
    let ((listener, _, _), endpoint) = local_pair();
    drop(listener);
    let output = dsa(&endpoint, "status");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("cannot reach the DSA service"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn pr5_a_wrong_command_line_is_a_usage_error() {
    let output = Command::new(env!("CARGO_BIN_EXE_dsa"))
        .arg("launch")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("usage"));
}

#[test]
fn fr14_dsa_status_says_a_start_the_host_refused_is_a_host_problem() {
    use dsa_host_core::host_api::Status;
    let reason = dsa_host_core::start_failure::host_problem(
        "HcsCreateComputeSystem failed (HRESULT 0x803b0014)",
    );
    let line = dsa_cli::describe(&Status {
        state: SessionState::Stopped,
        last_reason: Some(reason.clone()),
        update_notice: None,
        problem: None,
        program_update: None,
    });
    assert!(
        line.contains("This computer could not run Android. This is a problem with the computer"),
        "{line}"
    );
    assert!(line.ends_with(&format!("details: {reason}")), "{line}");
}

#[test]
fn fr14_dsa_shows_news_about_an_update_on_its_own_line() {
    use dsa_host_core::host_api::Status;
    let line = dsa_cli::describe(&Status {
        state: SessionState::Active,
        last_reason: None,
        update_notice: Some("Android was updated to 16.0.3".into()),
        problem: None,
        program_update: None,
    });
    assert_eq!(
        line,
        "Android: Active\nUpdate: Android was updated to 16.0.3"
    );
}

#[test]
fn fr2_dsa_shows_the_guest_console_of_a_failed_start_below_the_status_line() {
    use dsa_host_core::host_api::Status;
    let line = dsa_cli::describe(&Status {
        state: SessionState::Stopped,
        last_reason: Some(
            "the Android VM exited during boot\nlast console lines:\n  Kernel panic".into(),
        ),
        update_notice: None,
        problem: None,
        program_update: None,
    });
    assert_eq!(
        line,
        "Android: Stopped (last stopped: the Android VM exited during boot)\n\
         last console lines:\n  Kernel panic"
    );
}

#[test]
fn nfr5_dsa_status_says_android_crashed_with_its_reason() {
    use dsa_host_core::host_api::Status;
    let line = dsa_cli::describe(&Status {
        state: SessionState::Stopped,
        last_reason: Some(
            "Android crashed (kernel panic in binder_transaction)\nthe guest's console at the crash:\n  Kernel panic"
                .into(),
        ),
        update_notice: None,
        problem: None,
        program_update: None,
    });
    assert_eq!(
        line,
        "Android: Stopped (last stopped: Android stopped unexpectedly. Open an app to start \
         Android again. Reason: kernel panic in binder_transaction)\n\
         details: Android crashed (kernel panic in binder_transaction)\n\
         the guest's console at the crash:\n  Kernel panic"
    );
}

#[test]
fn fr17_dsa_status_says_an_error_code_in_a_sentence_and_keeps_the_raw_line() {
    use dsa_host_core::host_api::Status;
    let raw =
        "the guest did not start: HcsStartComputeSystem failed (HRESULT 0x80070057): {\"Error\":1}";
    let line = dsa_cli::describe(&Status {
        state: SessionState::Stopped,
        last_reason: Some(raw.into()),
        update_notice: None,
        problem: None,
        program_update: None,
    });
    assert_eq!(
        line,
        format!(
            "Android: Stopped (last stopped: the host refused the settings for Android's virtual \
             machine; update or reinstall DSA)\ndetails: {raw}"
        )
    );
}

#[test]
fn fr17_dsa_status_gives_each_mapped_code_its_sentence() {
    use dsa_host_core::host_api::Status;
    for (code, sentence) in [
        ("0x80370102", "virtualization is off"),
        ("0xC0351000", "virtualization is off"),
        ("0x8007000e", "not enough memory"),
        ("0x80070070", "a disk problem"),
        ("0x80004005", "Android could not start"),
    ] {
        let line = dsa_cli::describe(&Status {
            state: SessionState::Stopped,
            last_reason: Some(format!("HcsStartComputeSystem failed (HRESULT {code})")),
            update_notice: None,
            problem: None,
            program_update: None,
        });
        let first = line.lines().next().unwrap();
        assert!(first.contains(sentence), "{code}: {line}");
        assert!(!first.contains(code), "{code}: {line}");
    }
}

#[test]
fn fr14_dsa_status_says_virtualization_is_off_and_how_to_turn_it_on() {
    use dsa_host_core::host_api::Status;
    use dsa_host_core::start_failure::{host_problem, HYPERVISOR_NOT_RUNNING};
    // The start the host refused on every attempt, as the session reports it, and the
    // service's own finding at its start that no hypervisor runs.
    let refused = "HcsCreateComputeSystem failed (HRESULT 0x80370102): {\"Error\":-2143878910,\
        \"ErrorMessage\":\"The virtual machine could not be started because a required feature \
        is not installed.\",\"ErrorEvents\":[{\"Message\":\"Cannot create system 'dsa-android' \
        since Hyper-V is not installed on the host.\"}]}";
    for why in [refused, HYPERVISOR_NOT_RUNNING] {
        let line = dsa_cli::describe(&Status {
            state: SessionState::Stopped,
            last_reason: Some(format!("{}\nconsole tail", host_problem(why))),
            update_notice: None,
            problem: None,
            program_update: None,
        });
        let first = line.lines().next().unwrap();
        for words in [
            "virtualization is off",
            "VT-x",
            "AMD-V",
            "Virtualization: Enabled",
            "Windows Hypervisor Platform",
            "hypervisorlaunchtype",
            "The Android version in use is kept",
        ] {
            assert!(first.contains(words), "{words:?} in {line}");
        }
        assert!(!first.contains("no Android image"), "{line}");
        // The raw account is still there, below the sentence.
        assert!(
            line.contains(&format!("details: {}", host_problem(why))),
            "{line}"
        );
    }
}

#[test]
fn fr14_dsa_status_names_only_the_causes_of_virtualization_being_off_the_host_found() {
    use dsa_host_core::host_api::Status;
    use dsa_host_core::host_virtualization::{
        with_reading, HostVirtualization, HypervisorLaunch, Reading,
    };
    use dsa_host_core::start_failure::host_problem;
    // #1065: the firmware's virtualization and Windows Hypervisor Platform were on; the boot
    // configuration kept the hypervisor from starting.
    let reading = HostVirtualization {
        firmware_virtualization: Reading::Known(true),
        vm_platform_feature: Reading::Known(true),
        hypervisor_launch: Reading::Known(HypervisorLaunch::Off),
        hypervisor_running: false,
        restart_pending: false,
    };
    let why = with_reading(
        "HcsCreateComputeSystem failed (HRESULT 0x80370102): Cannot create system \
         'dsa-android' since Hyper-V is not installed on the host.",
        &reading,
    );
    let status = Status {
        state: SessionState::Stopped,
        last_reason: Some(format!("{}\nconsole tail", host_problem(&why))),
        update_notice: None,
        problem: None,
        program_update: None,
    };
    let line = dsa_cli::describe(&status);
    let first = line.lines().next().unwrap();
    assert!(
        first.contains("bcdedit /set hypervisorlaunchtype auto"),
        "{line}"
    );
    for absent in ["UEFI/BIOS", "VT-x", "Windows Hypervisor Platform"] {
        assert!(!first.contains(absent), "{absent:?} in {line}");
    }
    // The reading is in the details, for whoever reads the raw account.
    assert!(line.contains("hypervisor_launch=off"), "{line}");
    let json = dsa_cli::status_json(&status);
    assert_eq!(
        json["virtualization_causes"],
        serde_json::json!(["hypervisor_launch_off"])
    );
    // Without a reading, all three; for any other reason, none.
    let unread = dsa_cli::status_json(&Status {
        last_reason: Some(host_problem(
            "HcsCreateComputeSystem failed (HRESULT 0x80370102)",
        )),
        ..status.clone()
    });
    assert_eq!(
        unread["virtualization_causes"],
        serde_json::json!([
            "firmware_virtualization_off",
            "hypervisor_platform_feature_off",
            "hypervisor_launch_off"
        ])
    );
    let other = dsa_cli::status_json(&Status {
        last_reason: Some("stopped on request".into()),
        ..status
    });
    assert!(other["virtualization_causes"].is_null());
}

#[test]
fn fr1_dsa_status_offers_the_fix_only_for_a_cause_read_as_off() {
    use dsa_host_core::host_api::Status;
    use dsa_host_core::host_virtualization::{
        with_reading, HostVirtualization, HypervisorLaunch, Reading,
    };
    use dsa_host_core::start_failure::host_problem;
    let status = |reading: Option<HostVirtualization>| Status {
        state: SessionState::Stopped,
        last_reason: Some(match reading {
            Some(reading) => host_problem(&with_reading(
                "HcsCreateComputeSystem failed (HRESULT 0x80370102)",
                &reading,
            )),
            None => host_problem("HcsCreateComputeSystem failed (HRESULT 0x80370102)"),
        }),
        update_notice: None,
        problem: None,
        program_update: None,
    };
    // #1065: the boot configuration only.
    let issue = HostVirtualization {
        firmware_virtualization: Reading::Known(true),
        vm_platform_feature: Reading::Known(true),
        hypervisor_launch: Reading::Known(HypervisorLaunch::Off),
        hypervisor_running: false,
        restart_pending: false,
    };
    let json = dsa_cli::status_json(&status(Some(issue)));
    assert_eq!(
        json["virtualization_fixes"],
        serde_json::json!(["hypervisor_launch_off"])
    );
    // Nothing read: all three causes are named, and none is offered.
    let unread = dsa_cli::status_json(&status(None));
    assert_eq!(unread["virtualization_causes"].as_array().unwrap().len(), 3);
    assert_eq!(unread["virtualization_fixes"], serde_json::json!([]));
    let unknown = dsa_cli::status_json(&status(Some(HostVirtualization::unknown())));
    assert_eq!(unknown["virtualization_fixes"], serde_json::json!([]));
    // The firmware alone: named, never offered.
    let firmware = HostVirtualization {
        firmware_virtualization: Reading::Known(false),
        hypervisor_launch: Reading::Known(HypervisorLaunch::Auto),
        ..issue
    };
    let json = dsa_cli::status_json(&status(Some(firmware)));
    assert_eq!(
        json["virtualization_causes"],
        serde_json::json!(["firmware_virtualization_off"])
    );
    assert_eq!(json["virtualization_fixes"], serde_json::json!([]));
    // Any other reason: null.
    let other = dsa_cli::status_json(&Status {
        last_reason: Some("stopped on request".into()),
        ..status(None)
    });
    assert!(other["virtualization_fixes"].is_null());
}

#[test]
fn fr1_dsa_virtualization_plan_shows_what_changes_and_changes_nothing() {
    let plan = dsa_cli::parse(&args(
        "virtualization plan hypervisor_launch_off --lang ko --json",
    ))
    .unwrap();
    assert_eq!(plan.command, Cmd::VirtualizationPlan);
    assert_eq!(plan.virtualization, ["hypervisor_launch_off"]);
    assert_eq!(plan.lang.as_deref(), Some("ko"));
    // The plan needs no service: the connector would fail if it were asked.
    let mut nothing = dsa_cli::connector(Some("dsa-no-such-endpoint")).unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&dsa_cli::run_with_starter(&plan, &mut *nothing, None).unwrap())
            .unwrap();
    assert_eq!(json["causes"], serde_json::json!(["hypervisor_launch_off"]));
    assert_eq!(
        json["arguments"],
        serde_json::json!(["virtualization", "fix", "hypervisor_launch_off"])
    );
    assert_eq!(json["button"], "고치고 다시 시작");
    let text = json["confirm"]["text"].as_str().unwrap();
    assert!(text.contains("hypervisorlaunchtype"), "{text}");
    assert!(!text.contains("Windows 하이퍼바이저 플랫폼"), "{text}");
    let outcomes = json["outcomes"].as_array().unwrap();
    assert_eq!(outcomes.len(), 6);
    let changed = outcomes.iter().find(|o| o["name"] == "changed").unwrap();
    assert_eq!(changed["exit_code"], 0);
    assert_eq!(changed["ask_restart"], true);
    let failed = outcomes.iter().find(|o| o["name"] == "failed").unwrap();
    assert_eq!(failed["ask_restart"], false);
    assert!(json["restart"]["question"]
        .as_str()
        .unwrap()
        .ends_with("있습니다."));

    // Only the firmware, or a name this build does not know: nothing to run.
    let firmware = dsa_cli::parse(&args(
        "virtualization plan firmware_virtualization_off secure_boot_off --json",
    ))
    .unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&dsa_cli::run_with_starter(&firmware, &mut *nothing, None).unwrap())
            .unwrap();
    assert!(json["arguments"].is_null());
    assert_eq!(json["causes"], serde_json::json!([]));
    assert_eq!(json["button"], "Fix and restart");
}

#[test]
fn fr1_dsa_virtualization_fix_takes_only_causes_software_can_change() {
    // What DSA Settings runs, and what setup runs.
    let fix = dsa_cli::parse(&args(
        "virtualization fix hypervisor_platform_feature_off hypervisor_launch_off",
    ))
    .unwrap();
    assert_eq!(fix.command, Cmd::VirtualizationFix);
    assert!(!fix.from_setup);
    let setup = dsa_cli::parse(&args("virtualization fix --from-setup 1")).unwrap();
    assert!(setup.from_setup);
    assert_eq!(setup.virtualization, ["1"]);
    // Refused before anything runs: nothing named, the firmware, an unknown name.
    for line in [
        "virtualization fix",
        "virtualization fix firmware_virtualization_off",
        "virtualization fix secure_boot_off",
        "virtualization",
        "virtualization undo",
    ] {
        assert!(dsa_cli::parse(&args(line)).is_err(), "{line}");
    }
    assert!(dsa_cli::USAGE.contains("virtualization [plan"));
}

#[test]
fn fr2_dsa_says_what_keeps_a_stalled_android_from_being_ready() {
    use dsa_host_core::host_api::Status;
    let status = Status {
        state: SessionState::Stalled,
        last_reason: None,
        update_notice: None,
        problem: Some("Android has not finished booting after 300 s\nthe log is there".into()),
        program_update: None,
    };
    assert_eq!(
        dsa_cli::describe(&status),
        "Android: Stalled\nProblem: Android has not finished booting after 300 s\n\
         Problem: the log is there"
    );
    let json = dsa_cli::status_json(&status);
    assert_eq!(json["state"], "Stalled");
    assert!(json["problem"]
        .as_str()
        .unwrap()
        .contains("has not finished booting"));
}

#[test]
fn fr2_dsa_start_waits_longer_than_android_may_take_to_be_called_stalled() {
    let start = parse(&args("start --wait")).unwrap();
    assert!(start.timeout > dsa_host_core::session::DEFAULT_READY_TIMEOUT);
    let stop = parse(&args("stop --wait")).unwrap();
    assert_eq!(stop.timeout, Duration::from_secs(120));
    let told = parse(&args("start --wait --timeout 5")).unwrap();
    assert_eq!(told.timeout, Duration::from_secs(5));
}

#[test]
fn fr2_dsa_start_wait_goes_on_through_a_stalled_boot_until_android_is_ready() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    // Asking for the status makes the user's Android.
    assert!(dsa(&endpoint, "status").status.success());
    let android = androids.of(&user).unwrap();
    *android.starts_stalled.lock().unwrap() = true;
    let bell = dsa_host_core::queue::Bell::new();
    android.ring_on_status_change(&bell);
    // A first boot past the host's limit: Stalled, then Active once it is done.
    let booting = Arc::clone(&android);
    let finisher = std::thread::spawn(move || {
        let mut seen = 0;
        while booting.state() != SessionState::Stalled {
            assert!(bell.wait(&mut seen));
        }
        booting.set_state(SessionState::Active);
    });
    let started = dsa(&endpoint, "start --wait --timeout 30");
    finisher.join().unwrap();
    assert!(started.status.success(), "{}", stderr(&started));
    assert_eq!(stdout(&started), "Android: Active");
}

#[test]
fn fr15_dsa_update_is_parsed() {
    let invocation = parse(&args("update --wait --timeout 300")).unwrap();
    assert_eq!(invocation.command, Cmd::Update);
    assert!(invocation.wait);
    assert_eq!(invocation.timeout, Duration::from_secs(300));
    assert!(dsa_cli::USAGE.contains("update"));
}

#[test]
fn fr15_dsa_update_asks_the_service_to_install_now_and_prints_its_answer() {
    let ((listener, _, _), endpoint) = local_pair();
    let program = Arc::new(FakeProgramUpdates::answering(Ok(ProgramUpdate {
        installing: Some("0.1.1".into()),
        detail: "installing DSA 0.1.1; the service restarts when setup is done".into(),
    })));
    let _service = RunningService::start_updating(
        listener,
        Arc::new(FakeAndroids::default()),
        program.clone(),
    );
    let output = dsa(&endpoint, "update");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "installing DSA 0.1.1; the service restarts when setup is done"
    );
    assert_eq!(*program.requests.lock().unwrap(), 1);
}

#[test]
fn fr15_dsa_update_json_says_which_version_setup_installs() {
    let ((listener, _, _), endpoint) = local_pair();
    let program = Arc::new(FakeProgramUpdates::answering(Ok(ProgramUpdate {
        installing: Some("0.1.1".into()),
        detail: "installing DSA 0.1.1".into(),
    })));
    let _service =
        RunningService::start_updating(listener, Arc::new(FakeAndroids::default()), program);
    let answer = json_of(&dsa(&endpoint, "update --json"));
    assert_eq!(answer["installing"], "0.1.1");
    assert_eq!(answer["detail"], "installing DSA 0.1.1");
    assert!(answer["status"].is_null());

    let ((listener, _, _), endpoint) = local_pair();
    let program = Arc::new(FakeProgramUpdates::answering(Ok(ProgramUpdate {
        installing: None,
        detail: "DSA 0.1.1 is up to date".into(),
    })));
    let _service =
        RunningService::start_updating(listener, Arc::new(FakeAndroids::default()), program);
    let answer = json_of(&dsa(&endpoint, "update --json"));
    assert!(answer["installing"].is_null(), "nothing newer: {answer}");
    assert_eq!(answer["detail"], "DSA 0.1.1 is up to date");
}

#[test]
fn fr15_dsa_update_reports_why_dsa_was_not_updated() {
    let ((listener, _, _), endpoint) = local_pair();
    let program = Arc::new(FakeProgramUpdates::answering(Err(
        "downloading the new version of DSA failed: setup-0.1.1.exe has SHA-256 00".into(),
    )));
    let _service =
        RunningService::start_updating(listener, Arc::new(FakeAndroids::default()), program);
    let output = dsa(&endpoint, "update");
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("SHA-256"), "{}", stderr(&output));
}

/// A program updater whose answer is followed by the service restarting, as setup does.
struct Restarting(std::sync::mpsc::Sender<()>);

impl dsa_host_core::host_api::UpdateProgram for Restarting {
    fn update_now(&self) -> Result<ProgramUpdate, String> {
        let _ = self.0.send(());
        Ok(ProgramUpdate {
            installing: Some("0.1.1".into()),
            detail: "installing DSA 0.1.1".into(),
        })
    }
}

/// A notice the restarted service gives.
struct Updated;

impl UserGuest for Updated {
    type Subsystem = dsa_host_core::host_api::Dsa;

    fn state(&self) -> SessionState {
        SessionState::Stopped
    }

    fn last_reason(&self) -> Option<String> {
        None
    }

    fn start(&self) {}

    fn stop(&self) {}

    fn update_notice(&self) -> Option<String> {
        Some("DSA was updated to 0.1.1".into())
    }

    fn pointer(&self, _: &PointerEvent) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed("no input here".into()))
    }

    fn key(&self, _: &KeyEvent) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed("no input here".into()))
    }

    fn ime(&self, _: &ImeEvent) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed("no input here".into()))
    }

    fn capture_frame(
        &self,
        _: i32,
        _: u64,
        _: dsa_host_core::screenshot::CaptureAsk,
    ) -> Result<bool, dsa_host_core::tasks::TaskRequestError> {
        Ok(false)
    }

    fn ready_task(&self, _: i32) {}

    fn captured(
        &self,
        _: &dsa_host_core::input::CaptureInput,
    ) -> Result<(), dsa_host_core::tasks::TaskRequestError> {
        Ok(())
    }

    fn share_clipboard(&self, _: bool) {}
}

impl UserAndroid for Updated {
    fn host_clipboard(&self, _: String) {}

    fn watch_clipboard(&self) -> Option<dsa_host_core::queue::Receiver<String>> {
        None
    }
}

#[test]
fn fr15_dsa_update_waits_for_the_service_to_restart_and_shows_how_it_went() {
    use dsa_host_core::host_api::PerUser;
    let ((listener, _, _), endpoint) = local_pair();
    let (asked, was_asked) = std::sync::mpsc::channel();
    let old = RunningService::start_updating(
        listener,
        Arc::new(FakeAndroids::default()),
        Arc::new(Restarting(asked)),
    );
    let child = Command::new(env!("CARGO_BIN_EXE_dsa"))
        .args(args("update --wait --timeout 30"))
        .args([endpoint_flag(), &endpoint])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    was_asked.recv_timeout(Duration::from_secs(20)).unwrap();
    // Setup stops the old service and starts the new one a moment later.
    std::thread::sleep(Duration::from_millis(300));
    drop(old);
    std::thread::sleep(Duration::from_millis(1000));
    let new = RunningService::start(
        listener_at(&endpoint),
        Arc::new(PerUser::new(|_: &str| {
            Ok(Arc::new(Updated) as Arc<dyn UserAndroid>)
        })),
    );
    let output = child.wait_with_output().unwrap();
    drop(new);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "installing DSA 0.1.1\nAndroid: Stopped\nUpdate: DSA was updated to 0.1.1"
    );
}

#[cfg(unix)]
fn listener_at(endpoint: &str) -> Box<dyn dsa_transport::local::LocalListener> {
    Box::new(
        dsa_host_unix::socket::UnixLocalListener::bind(std::path::Path::new(endpoint), 0o600)
            .unwrap(),
    )
}

#[cfg(windows)]
fn listener_at(endpoint: &str) -> Box<dyn dsa_transport::local::LocalListener> {
    let sddl = "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;AU)";
    Box::new(dsa_host_windows::pipe::NamedPipeListener::bind(endpoint, sddl).unwrap())
}

#[test]
fn fr15_dsa_shows_news_about_the_image_and_the_program_on_their_own_lines() {
    use dsa_host_core::host_api::Status;
    let line = dsa_cli::describe(&Status {
        state: SessionState::Stopped,
        last_reason: None,
        update_notice: Some(
            "Android was updated to 16.0.3\nDSA 0.1.1 is downloaded and installs when Android \
             is not running"
                .into(),
        ),
        problem: None,
        program_update: None,
    });
    assert_eq!(
        line,
        "Android: Stopped\nUpdate: Android was updated to 16.0.3\nUpdate: DSA 0.1.1 is \
         downloaded and installs when Android is not running"
    );
}

#[test]
fn fr15_dsa_update_says_when_the_service_did_not_restart_and_what_it_says_now() {
    let ((listener, _, _), endpoint) = local_pair();
    let program = Arc::new(FakeProgramUpdates::answering(Ok(ProgramUpdate {
        installing: Some("0.1.1".into()),
        detail: "installing DSA 0.1.1".into(),
    })));
    let _service =
        RunningService::start_updating(listener, Arc::new(FakeAndroids::default()), program);
    let output = dsa(&endpoint, "update --wait --timeout 1");
    assert_eq!(output.status.code(), Some(1));
    let said = stderr(&output);
    assert!(said.contains("has not restarted after 1 seconds"), "{said}");
    assert!(said.contains("Android: Stopped"), "{said}");
}

struct FakeStarter<F> {
    start: F,
}

impl<F> dsa_cli::ServiceStarter for FakeStarter<F>
where
    F: Fn() -> Result<(), String> + Send + Sync,
{
    fn start_service(&self) -> Result<(), String> {
        (self.start)()
    }
}

#[test]
fn fr2_dsa_start_starts_a_stopped_service_first() {
    let ((listener, mut connector, _user), _endpoint) = local_pair();
    let listener_slot = Arc::new(std::sync::Mutex::new(Some(listener)));
    let androids = Arc::new(FakeAndroids::default());
    let service_slot = Arc::new(std::sync::Mutex::new(None));
    let service_ref = Arc::clone(&service_slot);
    let fake_starter = FakeStarter {
        start: move || {
            let l = listener_slot.lock().unwrap().take().unwrap();
            *service_ref.lock().unwrap() = Some(RunningService::start(l, androids.clone()));
            Ok(())
        },
    };
    let invocation = parse(&args("start")).unwrap();
    let result = dsa_cli::run_with_starter(&invocation, &mut *connector, Some(&fake_starter));
    assert!(result.is_ok(), "result: {result:?}");
    let line = result.unwrap();
    assert_eq!(line, "Android: Active");
}

#[test]
fn fr2_dsa_start_reports_why_when_it_cannot_start_the_service() {
    let ((listener, mut connector, _), _) = local_pair();
    drop(listener);
    let fake_starter = FakeStarter {
        start: || Err("access denied (system error 5)".into()),
    };
    let invocation = parse(&args("start")).unwrap();
    let result = dsa_cli::run_with_starter(&invocation, &mut *connector, Some(&fake_starter));
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        err.contains("starting the service failed: access denied (system error 5)"),
        "{err}"
    );
}

#[test]
fn fr2_dsa_status_starts_a_stopped_service_when_pipe_is_missing() {
    let ((listener, mut connector, _user), _endpoint) = local_pair();
    let listener_slot = Arc::new(std::sync::Mutex::new(Some(listener)));
    let androids = Arc::new(FakeAndroids::default());
    let service_slot = Arc::new(std::sync::Mutex::new(None));
    let service_ref = Arc::clone(&service_slot);
    let fake_starter = FakeStarter {
        start: move || {
            let l = listener_slot.lock().unwrap().take().unwrap();
            *service_ref.lock().unwrap() = Some(RunningService::start(l, androids.clone()));
            Ok(())
        },
    };
    let invocation = parse(&args("status")).unwrap();
    let result = dsa_cli::run_with_starter(&invocation, &mut *connector, Some(&fake_starter));
    assert!(result.is_ok(), "result: {result:?}");
    assert_eq!(
        result.unwrap(),
        "Android: Stopped (last stopped: stopped on request)"
    );
}

#[test]
fn fr2_dsa_stop_does_not_start_stopped_service() {
    let ((listener, mut connector, _), _) = local_pair();
    drop(listener);
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started_ref = Arc::clone(&started);
    let fake_starter = FakeStarter {
        start: move || {
            started_ref.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        },
    };
    let invocation = parse(&args("stop")).unwrap();
    let result = dsa_cli::run_with_starter(&invocation, &mut *connector, Some(&fake_starter));
    assert!(result.is_err());
    assert!(!started.load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn fr10_dsa_freeze_freezes_a_running_android_and_says_when_none_runs() {
    assert_eq!(parse(&args("freeze")).unwrap().command, Cmd::Freeze);
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());

    let refused = dsa(&endpoint, "freeze");
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        stderr(&refused).contains("not running"),
        "{}",
        stderr(&refused)
    );

    assert!(dsa(&endpoint, "start").status.success());
    let frozen = dsa(&endpoint, "freeze");
    assert!(frozen.status.success(), "{}", stderr(&frozen));
    assert_eq!(stdout(&frozen), "Android: Frozen");
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Frozen);
}

#[test]
fn fr3_dsa_launch_and_dsa_tasks_are_parsed() {
    let launch = parse(&args("launch com.android.settings --pipe p")).unwrap();
    assert_eq!(launch.command, Cmd::Launch);
    assert_eq!(launch.package.as_deref(), Some("com.android.settings"));
    assert_eq!(launch.endpoint.as_deref(), Some("p"));
    assert_eq!(parse(&args("tasks")).unwrap().command, Cmd::Tasks);
    let missing = parse(&args("launch")).unwrap_err();
    assert!(missing.contains("package"), "{missing}");
    assert!(missing.contains("usage"), "{missing}");
    let odd = parse(&args("launch ../evil")).unwrap_err();
    assert!(odd.contains("not a package name"), "{odd}");
    assert!(parse(&args("launch a.b c.d")).is_err(), "one app at a time");
}

#[test]
fn nfr4_dsa_launch_can_wait_for_the_first_frame() {
    let launch = parse(&args(
        "launch com.android.settings --wait-first-frame --json",
    ))
    .unwrap();
    assert_eq!(launch.command, Cmd::Launch);
    assert!(launch.wait_first_frame);
    assert!(launch.json);
    assert!(
        !parse(&args("launch com.android.settings"))
            .unwrap()
            .wait_first_frame
    );
    assert!(
        parse(&args("status --wait-first-frame")).is_err(),
        "only a launch has a first frame"
    );
}

#[test]
fn nfr4_the_first_frame_times_count_from_the_launch_request() {
    use dsa_cli::{describe_first_frame, first_frame_json, FirstFrame};
    let ms = Duration::from_millis;
    let start = ms(10_000);
    let frame = FirstFrame::since(
        7,
        start,
        start + ms(12),
        start + Duration::from_micros(845_260),
        Some(start + ms(861)),
    );
    assert_eq!(frame.request, ms(12));
    assert_eq!(
        describe_first_frame("com.android.settings", &frame),
        "com.android.settings (task 7): first frame presented after 845.3 ms, shown after \
         861.0 ms; the launch request was answered after 12.0 ms"
    );
    let json = first_frame_json("com.android.settings", &frame);
    assert_eq!(json["task_id"], 7);
    assert_eq!(json["first_frame_ms"], 845.3);
    assert_eq!(json["first_shown_ms"], 861.0);
    assert_eq!(json["request_ms"], 12.0);

    let unshown = FirstFrame::since(7, start, start, start + ms(5), None);
    assert!(describe_first_frame("a.b", &unshown).contains("not known to be shown"));
    assert!(first_frame_json("a.b", &unshown)["first_shown_ms"].is_null());
    // A clock read before the start never makes a negative time.
    assert_eq!(
        FirstFrame::since(1, start, start, start - ms(1), None).presented,
        Duration::ZERO
    );
}

#[test]
fn fr5_dsa_tap_names_the_app_and_the_point() {
    let tap = parse(&args("tap com.android.settings 200 300 --json")).unwrap();
    assert_eq!(tap.command, Cmd::Tap);
    assert_eq!(tap.package.as_deref(), Some("com.android.settings"));
    assert_eq!(tap.point, Some((200, 300)));
    assert!(tap.json);
    for wrong in [
        "tap",
        "tap com.android.settings",
        "tap com.android.settings 200",
        "tap com.android.settings 200 x",
        "tap com.android.settings 200 -3",
        "tap com.android.settings 1 2 3",
    ] {
        assert!(parse(&args(wrong)).is_err(), "{wrong}");
    }
}

#[test]
fn fr5_dsa_tap_presses_and_releases_in_the_apps_task_through_the_local_api() {
    use dsa_host_core::android_api::conformance::sample_task;
    use dsa_host_core::input::{buttons, PointerAction};
    use dsa_host_core::tasks::TaskEvent;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    assert!(dsa(&endpoint, "start").status.success());
    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(3, "Old")));
    let mut focused = sample_task(5, "Focused");
    focused.focused = true;
    android.publish(TaskEvent::Updated(focused));
    android.publish(TaskEvent::Updated(sample_task(9, "Newest")));

    let output = dsa(&endpoint, "tap com.example.app 200 300");
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).starts_with("Tapped task 5 of com.example.app at (200, 300)"),
        "{}",
        stdout(&output)
    );
    // The fake Android rings its bell as it takes each pointer event.
    android.wait_until(Duration::from_secs(10), |android| {
        (android.pointers.lock().unwrap().len() >= 2).then_some(())
    });
    let pointers = android.pointers.lock().unwrap().clone();
    assert_eq!(pointers.len(), 2, "{pointers:?}");
    assert_eq!(pointers[0].task_id, 5);
    assert_eq!(pointers[0].action, PointerAction::Down);
    assert_eq!(pointers[0].buttons, buttons::PRIMARY);
    assert_eq!((pointers[0].x, pointers[0].y), (200.0, 300.0));
    assert_eq!(pointers[1].action, PointerAction::Up);
    assert_eq!(pointers[1].buttons, 0);

    let outside = dsa(&endpoint, "tap com.example.app 5000 300");
    assert_eq!(outside.status.code(), Some(1));
    assert!(stderr(&outside).contains("outside"), "{}", stderr(&outside));
    let missing = dsa(&endpoint, "tap com.example.none 1 1");
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("no task"), "{}", stderr(&missing));
}

#[test]
fn fr45_dsa_tap_reads_how_it_presses() {
    use dsx_window::gestures::{MouseButton, Space};
    let plain = parse(&args("tap com.example 1 2")).unwrap();
    assert_eq!(plain.tap, Default::default());
    let tap = parse(&args(
        "tap com.example 1 2 --button right --hold 800 --window",
    ))
    .unwrap()
    .tap;
    assert_eq!(tap.button, Some(MouseButton::Secondary));
    assert_eq!((tap.hold_ms, tap.space), (Some(800), Space::Window));
    assert!(
        parse(&args("tap com.example 1 2 --touch"))
            .unwrap()
            .tap
            .touch
    );
    for wrong in [
        "tap com.example 1 2 --button up",
        "tap com.example 1 2 --hold long",
        "launch com.example --touch",
        "agent tree com.example",
    ] {
        assert!(parse(&args(wrong)).is_err(), "{wrong}");
    }
}

#[test]
fn fr45_a_point_of_dsa_screenshot_is_the_point_the_app_gets() {
    use dsa_host_core::android_api::conformance::sample_task;
    use dsa_host_core::ime::ImeEvent;
    use dsa_host_core::input::{buttons, PointerAction, PointerTool};
    use dsa_host_core::tasks::TaskEvent;
    use dsx_window::screenshot::FrameCapture;
    let ((listener, mut connector, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    assert!(dsa(&endpoint, "start").status.success());
    let android = androids.of(&user).unwrap();
    let task = sample_task(5, "App");
    let size = (task.bounds.width(), task.bounds.height());
    android.publish(TaskEvent::Updated(task));

    // The window manager shows the task at half its size, with one mark on black at (200, 300).
    let connect = |connector: &mut dyn dsa_transport::Connector| {
        dsa_host_core::host_api::HostApiClient::connect(connector, "test", Duration::from_secs(10))
            .unwrap()
    };
    let mut watch = connect(&mut *connector)
        .watch_tasks_as_window_manager()
        .unwrap();
    let mut answers = connect(&mut *connector);
    std::thread::spawn(move || {
        while let Ok(event) = watch.next(Duration::from_secs(10)) {
            let Some(TaskEvent::CaptureFrame { capture_id, .. }) = event else {
                continue;
            };
            let frame = FrameCapture::of(capture_id, size, (1, 2), true, || {
                let mut pixels = [0, 0, 0, 0xff].repeat((size.0 * size.1) as usize);
                pixels[((300 * size.0 + 200) * 4) as usize] = 0xff;
                Ok(dsa_host_core::png::encode(
                    &dsa_host_core::png::Rgba {
                        width: size.0,
                        height: size.1,
                        pixels,
                    },
                    false,
                ))
            });
            if answers.answer_capture_frame(&frame).is_err() {
                return;
            }
        }
    });

    let folder = std::env::temp_dir().join(format!("dsa-cli-shot-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("app.png");
    let shot = Command::new(env!("CARGO_BIN_EXE_dsa"))
        .args(["screenshot", "com.example.app", "-o"])
        .arg(&file)
        .args([endpoint_flag(), &endpoint])
        .output()
        .expect("running dsa");
    assert!(shot.status.success(), "{}", stderr(&shot));
    let image = dsa_host_core::png::decode(&std::fs::read(&file).unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!((image.width, image.height), size);
    let mark = image
        .pixels
        .chunks_exact(4)
        .position(|pixel| pixel[0] == 0xff)
        .unwrap() as u32;
    let (x, y) = (mark % size.0, mark / size.0);

    // The mark's place in the picture, and in the window at half the size, is one point.
    for line in [
        format!("tap com.example.app {x} {y} --touch"),
        format!(
            "tap com.example.app {} {} --window --button right",
            x / 2,
            y / 2
        ),
    ] {
        let tap = dsa(&endpoint, &line);
        assert!(tap.status.success(), "{}", stderr(&tap));
    }
    let drag = dsa(&endpoint, "drag com.example.app 1,1;5,1 9,9;5,9 --ms 20");
    assert!(drag.status.success(), "{}", stderr(&drag));
    let text = dsa(&endpoint, "text com.example.app hello there");
    assert!(text.status.success(), "{}", stderr(&text));

    let typed = android.wait_until(Duration::from_secs(10), |android| {
        android.text.lock().unwrap().first().cloned()
    });
    assert_eq!(
        typed,
        Some(ImeEvent::Commit {
            task_id: 5,
            text: "hello there".into(),
        })
    );
    let pointers = android.pointers.lock().unwrap().clone();
    let downs: Vec<_> = pointers
        .iter()
        .filter(|event| event.action == PointerAction::Down)
        .collect();
    assert_eq!(downs.len(), 4, "{pointers:?}");
    assert_eq!(downs[0].tool, PointerTool::Touch);
    assert_eq!((downs[0].x, downs[0].y), (200.0, 300.0));
    assert_eq!(downs[1].buttons, buttons::SECONDARY);
    assert_eq!((downs[1].x, downs[1].y), (200.0, 300.0));
    assert_ne!(downs[2].pointer_id, downs[3].pointer_id);
}

/// `dsa mcp` for the apps of `apps`, as a program runs it.
fn mcp(endpoint: &str, apps: &[&str]) -> std::process::Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dsa"));
    command.arg("mcp");
    for app in apps {
        command.args(["--app", app]);
    }
    command
        .args([endpoint_flag(), endpoint])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("running dsa mcp")
}

/// Has `server` call the tool `name`, without waiting for its answer.
fn mcp_call(server: &mut std::process::Child, name: &str, arguments: serde_json::Value) {
    use std::io::Write;
    let call = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    writeln!(server.stdin.as_mut().unwrap(), "{call}").unwrap();
}

#[test]
fn fr45_an_mcp_connection_that_ends_lets_go_of_a_finger_it_holds() {
    use dsa_host_core::android_api::conformance::sample_task;
    use dsa_host_core::input::PointerAction;
    use dsa_host_core::tasks::TaskEvent;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    assert!(dsa(&endpoint, "start").status.success());
    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(5, "App")));
    let mut server = mcp(&endpoint, &["com.example.app"]);
    mcp_call(
        &mut server,
        "tap",
        serde_json::json!({
            "package": "com.example.app", "x": 1, "y": 1, "touch": true, "hold_ms": 60_000,
        }),
    );
    let action = |place: usize| {
        android.wait_until(Duration::from_secs(10), |android| {
            let pointers = android.pointers.lock().unwrap();
            pointers.get(place).map(|event| event.action)
        })
    };
    assert_eq!(action(0), Some(PointerAction::Down));
    drop(server.stdin.take());
    // Long before the hold is over.
    assert_eq!(action(1), Some(PointerAction::Cancel));
    assert!(server.wait().unwrap().success());
}

#[test]
fn fr45_an_mcp_connection_reads_no_tree_between_its_calls() {
    use dsa_host_core::accessibility::{GuestAccessibility, Node, TreeUpdate};
    use dsa_host_core::android_api::conformance::sample_task;
    use dsa_host_core::tasks::TaskEvent;
    use std::io::BufRead;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    assert!(dsa(&endpoint, "start").status.success());
    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(5, "App")));
    let mut server = mcp(&endpoint, &["com.example.app"]);
    let mut answers = std::io::BufReader::new(server.stdout.take().unwrap()).lines();
    for call in 1..=2 {
        mcp_call(
            &mut server,
            "tree",
            serde_json::json!({ "package": "com.example.app" }),
        );
        let watches = |count: usize| {
            let seen = android.wait_until(Duration::from_secs(10), |android| {
                let watches = android.accessibility_watches.lock().unwrap();
                (watches.len() >= count).then(|| watches.clone())
            });
            seen.expect("a word on the watch of the tree")
        };
        let begun = call as usize * 2 - 1;
        assert_eq!(watches(begun).last(), Some(&(5, true)));
        // An app still opening has no window to read: that is not its tree yet.
        let opening = TreeUpdate {
            task_id: 5,
            epoch: call,
            full: true,
            ..Default::default()
        };
        let shown = TreeUpdate {
            roots: vec![1],
            nodes: vec![Node {
                id: 1,
                stable_id: "1f-a".into(),
                ..Default::default()
            }],
            ..opening.clone()
        };
        for tree in [opening, shown] {
            android.publish_accessibility(5, GuestAccessibility::Tree(tree));
        }
        let answer = answers.next().unwrap().unwrap();
        assert!(answer.contains("1f-a"), "{answer}");
        // The call is answered, and the watch ends with it while the connection stays.
        assert_eq!(watches(begun + 1).last(), Some(&(5, false)));
    }
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
}

#[test]
fn fr44_dsa_key_names_the_app_the_keys_and_the_hold() {
    use dsa_host_core::keys::keycode;
    let key = parse(&args("key com.example.game Ctrl+C W --hold 250 --json")).unwrap();
    assert_eq!(key.command, Cmd::Key);
    assert!(key.json);
    let press = key.key.expect("the keys to press");
    assert_eq!(press.package, "com.example.game");
    assert_eq!(
        press.key_codes,
        vec![
            keycode::CTRL_LEFT,
            keycode::letter('c').unwrap(),
            keycode::letter('w').unwrap()
        ]
    );
    assert_eq!(press.hold_ms, 250);
    // The minus key is a key's name, not an option.
    let minus = parse(&args("key com.example.game -")).unwrap();
    assert_eq!(minus.key.unwrap().key_codes, vec![keycode::MINUS]);
    for wrong in [
        "key",
        "key com.example.game",
        "key com.example.game Jump",
        "key com.example.game W --hold",
        "key com.example.game W --hold later",
        "keymap list --hold 5",
    ] {
        assert!(parse(&args(wrong)).is_err(), "{wrong}");
    }
}

#[test]
fn fr44_dsa_key_presses_in_the_apps_window_and_is_refused_without_one() {
    use dsa_host_core::android_api::conformance::{fake_window_manager, sample_task};
    use dsa_host_core::keys::{keycode, KeysOutcome, PressedKeys};
    use dsa_host_core::tasks::TaskEvent;
    let ((listener, mut connector, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    assert!(dsa(&endpoint, "start").status.success());
    let android = androids.of(&user).unwrap();
    let mut focused = sample_task(5, "Focused");
    focused.focused = true;
    android.publish(TaskEvent::Updated(focused));
    android.publish(TaskEvent::Updated(sample_task(9, "Newest")));

    // No window manager runs: the app has no open window.
    let unshown = dsa(&endpoint, "key com.example.app W");
    assert_eq!(unshown.status.code(), Some(1));
    assert!(
        stderr(&unshown).contains("no window manager"),
        "{}",
        stderr(&unshown)
    );
    fake_window_manager(
        &mut *connector,
        Some(KeysOutcome::Pressed(PressedKeys {
            mapped: 1,
            key_events: 0,
        })),
    );
    let output = dsa(&endpoint, "key com.example.app W --hold 100");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "Pressed W in com.example.app for 100 ms, and released: 1 through the key map, 0 as \
         key events"
    );
    // The answer came after the release.
    let given: Vec<(i32, Vec<u32>, bool)> = android
        .window_keys
        .lock()
        .unwrap()
        .iter()
        .map(|(keys, _)| (keys.task_id, keys.key_codes.clone(), keys.down))
        .collect();
    let w = keycode::letter('w').unwrap();
    assert_eq!(given, vec![(5, vec![w], true), (5, vec![w], false)]);

    let missing = dsa(&endpoint, "key com.example.none W");
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        stderr(&missing).contains("com.example.none has no open window"),
        "{}",
        stderr(&missing)
    );
}

#[test]
fn nfr2_dsa_stop_app_names_the_app_to_stop() {
    let stop = parse(&args("stop-app com.example.music")).unwrap();
    assert_eq!(stop.command, Cmd::StopApp);
    assert_eq!(stop.package.as_deref(), Some("com.example.music"));
    let missing = parse(&args("stop-app")).unwrap_err();
    assert!(missing.contains("package"), "{missing}");
}

#[test]
fn nfr2_dsa_settings_set_memory_limit_takes_auto_or_a_size() {
    use dsa_cli::Change;
    let limit =
        |value: &str| parse(&args(&format!("settings set memory-limit {value}"))).map(|i| i.change);
    assert_eq!(limit("auto").unwrap(), Some(Change::MemoryLimit(0)));
    assert_eq!(limit("8192").unwrap(), Some(Change::MemoryLimit(8192)));
    assert_eq!(limit("8G").unwrap(), Some(Change::MemoryLimit(8192)));
    assert!(limit("512").unwrap_err().contains("2048"));
    assert!(limit("lots").is_err());
}

#[test]
fn fr3_dsa_launch_asks_the_users_android_to_start_the_app() {
    use dsa_host_core::tasks::TaskRequest;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    assert!(dsa(&endpoint, "start").status.success());

    let output = dsa(&endpoint, "launch com.example.clock");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Launching com.example.clock");
    assert_eq!(
        *androids.of(&user).unwrap().requests.lock().unwrap(),
        vec![TaskRequest::Launch {
            package_name: "com.example.clock".into()
        }]
    );
}

#[test]
fn fr3_dsa_launch_says_when_android_is_not_running() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let output = dsa(&endpoint, "launch com.example.clock");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("not running"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn fr3_dsa_tasks_lists_the_tasks_android_shows_as_windows() {
    use dsa_host_core::android_api::conformance::sample_task;
    use dsa_host_core::tasks::TaskEvent;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());

    let none = dsa(&endpoint, "tasks");
    assert!(none.status.success(), "{}", stderr(&none));
    assert_eq!(stdout(&none), "Android has no app tasks");

    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(3, "Clock")));
    let mut focused = sample_task(8, "");
    focused.focused = true;
    android.publish(TaskEvent::Updated(focused));
    android.publish(TaskEvent::Frames {
        task_id: 3,
        display_id: 2,
    });
    let output = dsa(&endpoint, "tasks");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "Task 3: Clock (com.example.app), 1080x1920, display 2\n\
         Task 8: com.example.app (com.example.app), 1080x1920, focused"
    );
}

fn settings_service(listener: Box<dyn dsa_transport::local::LocalListener>) -> RunningService {
    use dsa_host_core::host_api::{HostApiService, ServiceFacts};
    use dsa_host_core::settings::MemorySettings;
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_settings(
            Arc::new(MemorySettings::default()),
            ServiceFacts {
                version: "0.0.9".into(),
                log_dir: Some("C:\\ProgramData\\DSA\\logs".into()),
                program_updates_available: true,
                update_channel_available: true,
                image_updates_available: true,
                guest_version: Some("17.0.0-16373615-7".into()),
            },
        )
        .with_addon_disks(addon_disks());
    RunningService::start_service(listener, service)
}

/// Each user's add-on disk, a raw disk in a folder of its own for every service a test starts,
/// as the installed service keeps one in each user's data folder. The service puts the Google
/// apps and ARM translation packages there, not on Android's own disk.
fn addon_disks() -> dsa_host_core::android_api::AddonDiskSource {
    use dsa_host_core::addon_disk::{AddonDisk, Format};
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "dsa-cli-addons-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    Arc::new(move |user: &str| {
        let stem: String = user
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        Ok(AddonDisk::new(
            dir.join(format!("{stem}-addons.img")),
            Format::Raw,
        ))
    })
}

fn json_of(output: &Output) -> serde_json::Value {
    assert!(output.status.success(), "{}", stderr(output));
    serde_json::from_str(&stdout(output)).expect("dsa printed JSON")
}

#[test]
fn pr3_dsa_settings_set_vulkan_driver_takes_auto_native_or_dozen() {
    use dsa_cli::Change;
    assert_eq!(
        parse(&args("settings set vulkan-driver Dozen"))
            .unwrap()
            .change,
        Some(Change::VulkanDriver("dozen".into()))
    );
    assert_eq!(
        parse(&args("settings set vulkan-driver native"))
            .unwrap()
            .change,
        Some(Change::VulkanDriver("native".into()))
    );
    assert_eq!(
        parse(&args("settings set vulkan-driver auto"))
            .unwrap()
            .change,
        Some(Change::VulkanDriver("auto".into()))
    );
    let refused = parse(&args("settings set vulkan-driver swiftshader")).unwrap_err();
    assert!(refused.contains("dozen"), "{refused}");
}

#[test]
fn pr3_the_settings_show_the_vulkan_driver_and_what_the_renderer_runs_on() {
    use dsa_host_core::android_api::SettingsReport;
    use dsa_host_core::graphics_state::GraphicsState;
    let report = SettingsReport {
        install: Default::default(),
        settings: dsa_host_core::settings::Settings {
            vulkan_driver: "dozen".into(),
            ..Default::default()
        },
        facts: Default::default(),
        network: None,
        adb_auto_connect_state: Default::default(),
        touch_gestures: Default::default(),
        graphics: GraphicsState::LayeredOnCpu("Microsoft Basic Render Driver".into()),
        adb_shell_root: String::new(),
        root_approval: String::new(),
        root_approver_unrecorded: false,
        folder_states: Vec::new(),
        imported_certificates: Vec::new(),
    };
    let json = dsa_cli::settings_json(&report);
    assert_eq!(json["vulkan_driver"], "dozen");
    assert_eq!(json["graphics_state"], "dozen-cpu");
    let line = dsa_cli::describe_settings(&report)
        .lines()
        .find(|line| line.starts_with("Vulkan driver:"))
        .map(str::to_string)
        .expect("a Vulkan driver line");
    assert!(line.contains("dozen") && line.contains("CPU"), "{line}");
    let none = dsa_cli::describe_graphics(&GraphicsState::Unavailable("install it".into()));
    assert!(
        none.contains("does not start") && none.contains("install it"),
        "{none}"
    );
}

#[test]
fn pr3_dsa_gpus_lists_the_vulkan_devices_and_the_pack() {
    let vulkan = serde_json::json!({
        "devices": [
            {"name": "Intel(R) Arc(TM) Graphics", "kind": "native", "cpu": false},
            {"name": "Microsoft Direct3D12 (Intel(R) Arc(TM) Graphics)", "kind": "dozen", "cpu": false},
            {"name": "Microsoft Direct3D12 (Microsoft Basic Render Driver)", "kind": "dozen", "cpu": true},
        ],
        "compatibility_pack": "C:\\Program Files\\WindowsApps\\Microsoft.D3DMappingLayers",
        "auto": {"outcome": "native", "reason": "rendering on Intel(R) Arc(TM) Graphics"},
        "native": {"outcome": "native", "reason": "rendering on Intel(R) Arc(TM) Graphics"},
        "dozen": {"outcome": "dozen", "reason": "rendering through Dozen"},
    });
    let text = dsa_cli::describe_vulkan(&vulkan);
    assert!(
        text.contains("Intel(R) Arc(TM) Graphics (native driver)"),
        "{text}"
    );
    assert!(text.contains("(Dozen (Vulkan on Direct3D 12))"), "{text}");
    assert!(text.contains("(Dozen on the CPU)"), "{text}");
    assert!(text.contains("Compatibility Pack: installed"), "{text}");
    assert!(
        text.contains("vulkan-driver dozen: rendering through Dozen"),
        "{text}"
    );
    assert_eq!(dsa_cli::describe_vulkan(&serde_json::Value::Null), "");
}

#[test]
fn fr17_dsa_settings_set_is_parsed() {
    use dsa_cli::Change;
    let invocation = parse(&args("settings set render-gpu discrete --json")).unwrap();
    assert_eq!(invocation.command, Cmd::Settings);
    assert_eq!(
        invocation.change,
        Some(Change::RenderGpu("discrete".into()))
    );
    assert!(invocation.json);
    assert_eq!(
        parse(&args("settings set freeze on")).unwrap().change,
        Some(Change::Freeze(true))
    );
    assert_eq!(
        parse(&args("settings set program-updates off"))
            .unwrap()
            .change,
        Some(Change::ProgramUpdates(false))
    );
    assert_eq!(
        parse(&args("settings set clipboard off")).unwrap().change,
        Some(Change::Clipboard(false))
    );
    assert!(parse(&args("settings set freeze maybe")).is_err());
    assert!(parse(&args("settings set colour blue")).is_err());
    assert!(parse(&args("settings set render-gpu")).is_err());
    assert_eq!(parse(&args("memory --json")).unwrap().command, Cmd::Memory);
    assert_eq!(parse(&args("gpus")).unwrap().command, Cmd::Gpus);
    assert!(!parse(&args("status")).unwrap().json);
}

#[test]
fn fr19_trace_switches_are_settings_dsa_reads_and_parses() {
    use dsa_cli::Change;
    assert_eq!(
        parse(&args("settings set input-trace on")).unwrap().change,
        Some(Change::InputTrace(true))
    );
    assert_eq!(
        parse(&args("settings set resize-trace off"))
            .unwrap()
            .change,
        Some(Change::ResizeTrace(false))
    );
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["input_trace"], false);
    assert_eq!(settings["resize_trace"], false);
}

#[test]
fn fr20_adb_auto_connect_is_on_by_default_and_dsa_turns_it_off() {
    use dsa_cli::Change;
    assert_eq!(
        parse(&args("settings set adb-auto-connect off"))
            .unwrap()
            .change,
        Some(Change::AdbAutoConnect(false))
    );
    assert_eq!(
        parse(&args("settings set adb-auto-connect on"))
            .unwrap()
            .change,
        Some(Change::AdbAutoConnect(true))
    );
    assert!(parse(&args("settings set adb-auto-connect maybe")).is_err());
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["adb_auto_connect"], true);
    assert_eq!(settings["adb_auto_connect_state"], "off");
    let changed = json_of(&dsa(&endpoint, "settings set adb-auto-connect off --json"));
    assert_eq!(changed["adb_auto_connect"], false);
    let output = dsa(&endpoint, "settings");
    assert!(
        stdout(&output).contains("adb auto-connect: off"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn fr5_touch_gestures_off_is_on_by_default_and_dsa_turns_it_off() {
    use dsa_cli::Change;
    assert_eq!(
        parse(&args("settings set touch-gestures-off off"))
            .unwrap()
            .change,
        Some(Change::TouchGesturesOff(false))
    );
    assert_eq!(
        parse(&args("settings set touch-gestures-off on"))
            .unwrap()
            .change,
        Some(Change::TouchGesturesOff(true))
    );
    assert!(parse(&args("settings set touch-gestures-off maybe")).is_err());
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["touch_gestures_off"], true);
    assert_eq!(settings["touch_gestures_state"], "");
    assert_eq!(settings["touch_gestures_problem"], "");
    let changed = json_of(&dsa(
        &endpoint,
        "settings set touch-gestures-off off --json",
    ));
    assert_eq!(changed["touch_gestures_off"], false);
}

#[test]
fn fr28_host_certificates_are_on_by_default_and_dsa_turns_them_off() {
    use dsa_cli::Change;
    assert_eq!(
        parse(&args("settings set host-certificates off"))
            .unwrap()
            .change,
        Some(Change::HostCertificates(false))
    );
    assert!(parse(&args("settings set host-certificates maybe")).is_err());
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["host_certificates"], true);
    assert_eq!(settings["imported_certificates"], serde_json::json!([]));
    let changed = json_of(&dsa(&endpoint, "settings set host-certificates off --json"));
    assert_eq!(changed["host_certificates"], false);
}

#[test]
fn fr28_the_settings_list_the_root_certificates_found_and_where() {
    use dsa_host_core::android_api::SettingsReport;
    use dsa_host_core::host_certificates::ImportedCertificate;
    let report = SettingsReport {
        install: Default::default(),
        settings: dsa_host_core::settings::Settings::default(),
        facts: Default::default(),
        network: None,
        adb_auto_connect_state: Default::default(),
        touch_gestures: Default::default(),
        graphics: Default::default(),
        adb_shell_root: String::new(),
        root_approval: String::new(),
        root_approver_unrecorded: false,
        folder_states: Vec::new(),
        imported_certificates: vec![ImportedCertificate {
            subject: "CN=Filter Root, O=Example Filter".into(),
            issuer: "CN=Filter Root, O=Example Filter".into(),
            source: "machine_group_policy".into(),
            location: "HKLM\\SOFTWARE\\Policies\\Microsoft\\SystemCertificates\\Root".into(),
            sha256: "ab".repeat(32),
            not_after: 1_893_456_000,
        }],
    };
    let json = dsa_cli::settings_json(&report);
    let listed = &json["imported_certificates"][0];
    assert_eq!(listed["subject"], "CN=Filter Root, O=Example Filter");
    assert_eq!(listed["source"], "machine_group_policy");
    assert_eq!(listed["not_after"], 1_893_456_000);
    let text = dsa_cli::describe_settings(&report);
    assert!(
        text.contains("Trust the root certificates added to this computer: on (1 found)"),
        "{text}"
    );
    assert!(
        text.contains("Root certificate: CN=Filter Root, O=Example Filter")
            && text.contains("this computer's group policy"),
        "{text}"
    );
}

/// On a host that asks the user before a program opens a folder of theirs, the settings say what
/// became of each shared one, so that no refusal goes unseen.
#[test]
fn fr29_the_settings_say_what_became_of_each_shared_folder() {
    use dsa_host_core::android_api::SettingsReport;
    use dsa_host_core::held_folders::FolderState;
    use dsa_host_core::settings::Settings;
    let states = [
        ("Documents", FolderState::Refused),
        ("Downloads", FolderState::Waiting),
        ("Music", FolderState::Shared),
    ];
    let mut report = SettingsReport {
        settings: Settings::default(),
        facts: Default::default(),
        network: None,
        adb_auto_connect_state: Default::default(),
        touch_gestures: Default::default(),
        graphics: Default::default(),
        adb_shell_root: String::new(),
        root_approval: String::new(),
        root_approver_unrecorded: false,
        imported_certificates: Vec::new(),
        folder_states: states.map(|(name, state)| (name.to_owned(), state)).into(),
        install: Default::default(),
    };
    assert_eq!(
        dsa_cli::settings_json(&report)["shared_folder_states"],
        serde_json::json!([
            {"folder": "Documents", "state": "refused"},
            {"folder": "Downloads", "state": "waiting"},
            {"folder": "Music", "state": "shared"},
        ])
    );
    let text = dsa_cli::describe_settings(&report);
    assert!(
        text.contains("Documents: this computer's privacy settings keep DSA out"),
        "{text}"
    );
    assert!(text.contains("Downloads: waiting"), "{text}");
    assert!(!text.contains("Music: "), "{text}");
    // Where the host needs no consent, nothing is said of it.
    report.folder_states.clear();
    assert_eq!(
        dsa_cli::settings_json(&report)["shared_folder_states"],
        serde_json::json!([])
    );
}

#[test]
fn fr5_the_touch_gestures_line_says_why_it_cannot_be_used_and_is_hidden_without_gestures() {
    use dsa_host_core::android_api::SettingsReport;
    use dsa_host_core::touch_gestures::TouchGesturesState;
    let report = |state: TouchGesturesState| SettingsReport {
        install: Default::default(),
        settings: dsa_host_core::settings::Settings::default(),
        facts: Default::default(),
        network: None,
        adb_auto_connect_state: Default::default(),
        touch_gestures: state,
        graphics: Default::default(),
        adb_shell_root: String::new(),
        root_approval: String::new(),
        root_approver_unrecorded: false,
        folder_states: Vec::new(),
        imported_certificates: Vec::new(),
    };
    let line = |report: &SettingsReport| {
        dsa_cli::describe_settings(report)
            .lines()
            .find(|line| line.starts_with("Touch gestures off in DSA app windows:"))
            .map(str::to_string)
    };
    let failed = line(&report(TouchGesturesState::Failed(
        "access is denied".into(),
    )))
    .expect("a touch gestures line");
    assert!(failed.contains("access is denied"), "{failed}");
    assert!(failed.contains("ms-settings:devices-touch"), "{failed}");
    assert_eq!(line(&report(TouchGesturesState::Unsupported)), None);
    assert!(line(&report(TouchGesturesState::Available))
        .unwrap()
        .starts_with("Touch gestures off in DSA app windows: on"));
}

#[test]
fn fr20_the_auto_connect_state_is_described_in_words() {
    use dsa_host_core::adb_discovery::AutoConnectState;
    assert_eq!(
        dsa_cli::describe_auto_connect(AutoConnectState::Attached),
        "adb lists DSA"
    );
    assert!(dsa_cli::describe_auto_connect(AutoConnectState::Detached).contains("restarts"));
}

#[test]
fn fr20_developer_mode_is_off_by_default_and_dsa_turns_it_on_with_the_adb_address() {
    use dsa_cli::Change;
    assert_eq!(
        parse(&args("settings set developer-mode on"))
            .unwrap()
            .change,
        Some(Change::DeveloperMode(true))
    );
    assert_eq!(
        parse(&args("settings set adb-port 5037")).unwrap().change,
        Some(Change::AdbPort(5037))
    );
    assert!(parse(&args("settings set adb-port 0")).is_err());
    assert!(parse(&args("settings set adb-port 70000")).is_err());
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["developer_mode"], false);
    assert_eq!(settings["adb_port"], 58526);
    let changed = json_of(&dsa(&endpoint, "settings set developer-mode on --json"));
    assert_eq!(changed["developer_mode"], true);
    assert_eq!(changed["adb_address"], "127.0.0.1:58526");
    let output = dsa(&endpoint, "settings");
    assert!(
        stdout(&output).contains("Developer mode: on (adb connect 127.0.0.1:58526)"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn fr25_dsa_arm_translation_commands_are_parsed() {
    use dsa_cli::Change;
    assert_eq!(
        parse(&args("arm-translation")).unwrap().command,
        Cmd::ArmTranslationStatus
    );
    assert_eq!(
        parse(&args("arm-translation status --json"))
            .unwrap()
            .command,
        Cmd::ArmTranslationStatus
    );
    let install = parse(&args("arm-translation install C:\\packages\\digitalis")).unwrap();
    assert_eq!(install.command, Cmd::ArmTranslationInstall);
    assert_eq!(
        install.file.as_deref(),
        Some(std::path::Path::new("C:\\packages\\digitalis"))
    );
    assert_eq!(
        parse(&args("arm-translation remove")).unwrap().command,
        Cmd::ArmTranslationRemove
    );
    assert_eq!(
        parse(&args("arm-translation use-default --json"))
            .unwrap()
            .command,
        Cmd::ArmTranslationUseDefault
    );
    assert!(parse(&args("arm-translation install")).is_err());
    assert!(parse(&args("arm-translation enable")).is_err());
    let fetch = parse(&args("arm-translation fetch google")).unwrap();
    assert_eq!(fetch.command, Cmd::ArmTranslationFetchGoogle);
    assert!(!fetch.yes, "it asks first");
    let agreed = parse(&args("arm-translation fetch google --yes --json")).unwrap();
    assert_eq!(agreed.command, Cmd::ArmTranslationFetchGoogle);
    assert!(agreed.yes && agreed.json);
    assert!(parse(&args("arm-translation fetch")).is_err());
    assert!(parse(&args("arm-translation fetch houdini")).is_err());
    assert!(parse(&args("arm-translation status --yes")).is_err());
    assert_eq!(
        parse(&args("settings set arm-translation off"))
            .unwrap()
            .change,
        Some(Change::ArmTranslation(false))
    );
}

#[test]
fn fr25_dsa_installs_reports_and_removes_an_arm_translation_package() {
    let folder = std::env::temp_dir().join(format!("dsa-cli-arm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("arm-translation.json"),
        r#"{"name": "Translator", "version": "1.0", "library": "libtranslator.so",
            "abis": ["arm64-v8a"], "license": "Apache-2.0"}"#,
    )
    .unwrap();
    let mut image = vec![0u8; 8192];
    image[1024..1028].copy_from_slice(&0xE0F5_E1E2u32.to_le_bytes());
    std::fs::write(folder.join("system.img"), &image).unwrap();

    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let none = json_of(&dsa(&endpoint, "arm-translation --json"));
    assert!(none["package"].is_null());
    assert_eq!(none["supported"], false);
    assert_eq!(none["enabled"], true);

    let installed = dsa(
        &endpoint,
        &format!("arm-translation install {} --json", folder.display()),
    );
    let installed = json_of(&installed);
    assert_eq!(installed["package"]["name"], "Translator");
    assert_eq!(installed["supported"], true);
    assert_eq!(installed["android"]["installed"], true);
    assert_eq!(installed["restart_needed"], true);
    let text = stdout(&dsa(&endpoint, "arm-translation status"));
    assert!(
        text.contains("ARM apps: supported by Translator 1.0 (Apache-2.0)"),
        "{text}"
    );
    assert!(text.contains("Restart Android"), "{text}");

    let removed = json_of(&dsa(&endpoint, "arm-translation remove --json"));
    assert!(removed["package"].is_null());
    assert_eq!(removed["android"]["installed"], false);

    // A folder that is not a package is refused before Android is asked for anything.
    std::fs::write(folder.join("system.img"), vec![0u8; 8192]).unwrap();
    let refused = dsa(
        &endpoint,
        &format!("arm-translation install {}", folder.display()),
    );
    assert!(!refused.status.success());
    assert!(stderr(&refused).contains("erofs"), "{}", stderr(&refused));
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn fr25_dsa_uses_the_images_default_translator_until_a_package_replaces_it() {
    use dsa_host_core::arm_translation::Package;
    use dsa_host_core::host_api::{HostApiService, ServiceFacts};
    use dsa_host_core::settings::MemorySettings;
    let folder = std::env::temp_dir().join(format!("dsa-cli-arm-default-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("arm-translation.json"),
        r#"{"name": "Translator", "version": "1.0", "library": "libtranslator.so",
            "abis": ["arm64-v8a"], "license": "Apache-2.0"}"#,
    )
    .unwrap();
    let mut image = vec![0u8; 8192];
    image[1024..1028].copy_from_slice(&0xE0F5_E1E2u32.to_le_bytes());
    std::fs::write(folder.join("system.img"), &image).unwrap();
    let digitalis = Package {
        name: "Digitalis".into(),
        version: "17-abefbe2b1600".into(),
        library: "libberberis_arm64.so".into(),
        abis: vec!["arm64-v8a".into()],
        license: "Apache-2.0".into(),
    };
    let ((listener, _, _), endpoint) = local_pair();
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_settings(Arc::new(MemorySettings::default()), ServiceFacts::default())
        .with_default_arm_translation(Arc::new(move |_: &str| Some(digitalis.clone())))
        .with_addon_disks(addon_disks());
    let _service = RunningService::start_service(listener, service);

    // From the first start, with nothing installed.
    let first = json_of(&dsa(&endpoint, "arm-translation --json"));
    assert!(first["package"].is_null(), "{first}");
    assert_eq!(first["default"]["name"], "Digitalis");
    assert_eq!(first["translator"]["source"], "default");
    assert_eq!(first["translator"]["name"], "Digitalis");
    assert_eq!(first["translator"]["version"], "17-abefbe2b1600");
    assert_eq!(first["translator"]["license"], "Apache-2.0");
    assert_eq!(first["supported"], true);
    assert_eq!(first["restart_needed"], false);
    let text = stdout(&dsa(&endpoint, "arm-translation"));
    assert!(
        text.contains(
            "ARM apps: supported by Digitalis 17-abefbe2b1600 (Apache-2.0), this Android's default translator"
        ),
        "{text}"
    );
    let already = stdout(&dsa(&endpoint, "arm-translation use-default"));
    assert!(
        already.contains("already uses its default translator"),
        "{already}"
    );

    // A package the user installs replaces it, and use-default goes back.
    let installed = json_of(&dsa(
        &endpoint,
        &format!("arm-translation install {} --json", folder.display()),
    ));
    assert_eq!(installed["translator"]["source"], "user");
    assert_eq!(installed["translator"]["name"], "Translator");
    assert_eq!(installed["default"]["name"], "Digitalis");
    assert_eq!(installed["restart_needed"], true);
    let text = stdout(&dsa(&endpoint, "arm-translation status"));
    assert!(text.contains("the package you installed"), "{text}");
    assert!(text.contains("dsa arm-translation use-default"), "{text}");
    let back = json_of(&dsa(&endpoint, "arm-translation use-default --json"));
    assert!(back["package"].is_null(), "{back}");
    assert_eq!(back["translator"]["source"], "default");
    assert_eq!(back["android"]["installed"], false);

    // Turned off, nothing translates, and the default is still offered.
    let off = dsa(&endpoint, "settings set arm-translation off");
    assert!(off.status.success(), "{}", stderr(&off));
    let off = json_of(&dsa(&endpoint, "arm-translation --json"));
    assert!(off["translator"].is_null(), "{off}");
    assert_eq!(off["supported"], false);
    assert_eq!(off["default"]["name"], "Digitalis");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn fr25_dsa_offers_no_default_translator_where_the_image_has_none() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let none = json_of(&dsa(&endpoint, "arm-translation --json"));
    assert!(none["default"].is_null(), "{none}");
    assert!(none["translator"].is_null(), "{none}");
    let refused = dsa(&endpoint, "arm-translation use-default");
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("no default translator")
            || stderr(&refused).contains("no default ARM translator"),
        "{}",
        stderr(&refused)
    );
}

/// `dsa` with Google's repository replaced by the one in `repository`.
fn dsa_with_repository(endpoint: &str, line: &str, repository: &std::path::Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dsa"))
        .args(args(line))
        .args([endpoint_flag(), endpoint])
        .env("DSA_GOOGLE_REPOSITORY", repository)
        .output()
        .expect("running dsa")
}

#[test]
fn fr25_dsa_fetches_googles_translator_and_installs_it_only_when_agreed() {
    use dsa_host_core::arm_translation::google::fixture;
    let id = std::process::id();
    let repository = std::env::temp_dir().join(format!("dsa-cli-google-{id}"));
    let _ = std::fs::remove_dir_all(&repository);
    let zip = fixture::image_archive(true);
    fixture::write_repository(&repository, &zip, None, &["36", "37.0"]).unwrap();
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let status = json_of(&dsa(&endpoint, "arm-translation --json"));
    assert_eq!(
        status["google_fetch_available"],
        dsa_cli::GOOGLE_FETCH_AVAILABLE
    );
    let agreed = "arm-translation fetch google --yes --json";
    if !dsa_cli::GOOGLE_FETCH_AVAILABLE {
        // An ARM64 computer runs ARM apps itself.
        let refused = dsa_with_repository(&endpoint, agreed, &repository);
        assert!(!refused.status.success());
        assert!(stderr(&refused).contains("ARM64"), "{}", stderr(&refused));
        let _ = std::fs::remove_dir_all(&repository);
        return;
    }

    // Asked with nobody to answer, it says where the download comes from and its terms, and
    // downloads nothing.
    let asked = dsa_with_repository(&endpoint, "arm-translation fetch google", &repository);
    assert!(!asked.status.success());
    let said = stderr(&asked);
    assert!(said.contains("Android SDK License"), "{said}");
    assert!(
        said.contains("https://developer.android.com/studio/terms"),
        "{said}"
    );
    assert!(said.contains("nothing was changed"), "{said}");
    let none = json_of(&dsa(&endpoint, "arm-translation --json"));
    assert!(none["package"].is_null(), "{none}");

    let fetched = json_of(&dsa_with_repository(&endpoint, agreed, &repository));
    assert_eq!(fetched["package"]["name"], "Google ARM translator");
    assert_eq!(fetched["package"]["library"], "libndk_translation.so");
    assert_eq!(fetched["package"]["license"], "Android SDK License");
    assert_eq!(fetched["package"]["abis"][0], "arm64-v8a");
    assert_eq!(fetched["android"]["installed"], true);
    assert_eq!(fetched["restart_needed"], true);
    let _ = std::fs::remove_dir_all(&repository);
}

#[test]
fn fr25_dsa_refuses_googles_image_when_its_hash_differs() {
    use dsa_host_core::arm_translation::google::fixture;
    if !dsa_cli::GOOGLE_FETCH_AVAILABLE {
        return;
    }
    let id = std::process::id();
    let repository = std::env::temp_dir().join(format!("dsa-cli-google-hash-{id}"));
    let _ = std::fs::remove_dir_all(&repository);
    let zip = fixture::image_archive(true);
    let wrong = Some("0123456789012345678901234567890123456789");
    fixture::write_repository(&repository, &zip, wrong, &["36", "37.0"]).unwrap();
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let line = "arm-translation fetch google --yes";
    let refused = dsa_with_repository(&endpoint, line, &repository);
    assert!(!refused.status.success());
    assert!(stderr(&refused).contains("SHA-1"), "{}", stderr(&refused));
    let none = json_of(&dsa(&endpoint, "arm-translation --json"));
    assert!(none["package"].is_null(), "the stored state is unchanged");
    let _ = std::fs::remove_dir_all(&repository);
}

#[test]
fn fr37_dsa_drm_widevine_commands_are_parsed() {
    assert_eq!(
        parse(&args("drm widevine")).unwrap().command,
        Cmd::WidevineStatus
    );
    assert_eq!(
        parse(&args("drm widevine status --json")).unwrap().command,
        Cmd::WidevineStatus
    );
    let install = parse(&args("drm widevine install --yes")).unwrap();
    assert_eq!(install.command, Cmd::WidevineInstall);
    assert!(install.yes);
    assert_eq!(
        parse(&args("drm widevine remove")).unwrap().command,
        Cmd::WidevineRemove
    );
    assert!(parse(&args("drm playready")).is_err());
    assert!(parse(&args("drm widevine upgrade")).is_err());
    assert!(parse(&args("drm widevine remove --yes")).is_err());
}

#[test]
fn fr37_dsa_takes_widevine_from_googles_image_only_when_agreed_and_removes_it() {
    use dsa_host_core::widevine::{self, fixture};
    let id = std::process::id();
    let repository = std::env::temp_dir().join(format!("dsa-cli-widevine-{id}"));
    let _ = std::fs::remove_dir_all(&repository);
    let abi = widevine::guest_abi();
    let module = fixture::apex(widevine::MODULE, abi);
    // The service's facts say Android 17, so the image of API 37 is the one taken.
    let zip = fixture::image_archive("37", abi, Some(&module));
    fixture::write_repository(&repository, &[("37.0", abi, &zip)]).unwrap();
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let none = json_of(&dsa(&endpoint, "drm widevine --json"));
    assert!(none["package"].is_null(), "{none}");
    assert_eq!(none["installed"], false);
    assert_eq!(none["security_level"], "L3");

    // Asked with nobody to answer, it says where the download comes from and its terms, and
    // changes nothing.
    let asked = dsa_with_repository(&endpoint, "drm widevine install", &repository);
    assert!(!asked.status.success());
    let said = stderr(&asked);
    assert!(said.contains("Android SDK License"), "{said}");
    assert!(said.contains("nothing was changed"), "{said}");
    assert!(json_of(&dsa(&endpoint, "drm widevine --json"))["package"].is_null());

    let line = "drm widevine install --yes --json";
    let installed = json_of(&dsa_with_repository(&endpoint, line, &repository));
    assert_eq!(installed["installed"], true, "{installed}");
    assert_eq!(installed["on_disk"], true);
    assert_eq!(installed["package"]["abi"], abi);
    assert_eq!(installed["package"]["android_major"], 17);
    assert_eq!(
        installed["package"]["apex"],
        "com.google.android.widevine.apex"
    );
    assert_eq!(installed["package"]["size"], module.len());
    assert_eq!(
        installed["package"]["sha256"],
        widevine::sha256_hex(&module)
    );
    let text = stdout(&dsa(&endpoint, "drm widevine status"));
    assert!(text.contains("standard definition"), "{text}");
    assert!(text.contains("browser or app"), "{text}");

    let removed = json_of(&dsa(&endpoint, "drm widevine remove --json"));
    assert!(removed["package"].is_null());
    assert_eq!(removed["on_disk"], false);
    let _ = std::fs::remove_dir_all(&repository);
}

#[test]
fn fr37_dsa_refuses_an_image_without_widevine_and_changes_nothing() {
    use dsa_host_core::widevine::{self, fixture};
    let id = std::process::id();
    let repository = std::env::temp_dir().join(format!("dsa-cli-widevine-none-{id}"));
    let _ = std::fs::remove_dir_all(&repository);
    let abi = widevine::guest_abi();
    let zip = fixture::image_archive("37", abi, None);
    fixture::write_repository(&repository, &[("37.0", abi, &zip)]).unwrap();
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let refused = dsa_with_repository(&endpoint, "drm widevine install --yes", &repository);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("holds no Widevine module"),
        "{}",
        stderr(&refused)
    );
    let none = json_of(&dsa(&endpoint, "drm widevine --json"));
    assert!(none["package"].is_null(), "the stored state is unchanged");
    assert_eq!(none["on_disk"], false);
    let _ = std::fs::remove_dir_all(&repository);
}

#[test]
fn fr17_dsa_status_json_reports_the_state_and_the_last_reason() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let status = json_of(&dsa(&endpoint, "status --json"));
    assert_eq!(status["state"], "Stopped");
    assert_eq!(status["last_reason"], "stopped on request");
    assert!(status["update_notice"].is_null());
    let started = json_of(&dsa(&endpoint, "start --wait --timeout 10 --json"));
    assert_eq!(started["state"], "Active");
    assert!(
        status["program_update"].is_null(),
        "no update of DSA is reported by a service that does not update DSA"
    );
}

#[test]
fn fr17_the_start_button_becomes_restart_while_android_runs() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let stopped = json_of(&dsa(&endpoint, "status --json"));
    assert_eq!(stopped["start_button"], "start");
    let started = json_of(&dsa(&endpoint, "start --wait --timeout 10 --json"));
    assert_eq!(started["start_button"], "restart");
    // With no image waiting, the Restart button's command stops Android and starts it again.
    let restarted = json_of(&dsa(
        &endpoint,
        "android restart --wait --timeout 20 --json",
    ));
    assert_eq!(restarted["state"], "Active");
    assert_eq!(restarted["start_button"], "restart");
    assert!(restarted["restarting"].is_null());
}

#[test]
fn fr15_dsa_status_says_how_far_an_update_of_dsa_has_got() {
    use dsa_host_core::host_api::{ProgramPhase, ProgramProgress, Status};
    let status = |phase| Status {
        state: SessionState::Stopped,
        last_reason: None,
        update_notice: None,
        problem: None,
        program_update: Some(ProgramProgress::new(phase, "0.1.11")),
    };
    for (phase, name, said) in [
        (
            ProgramPhase::Downloading,
            "downloading",
            "downloading DSA 0.1.11",
        ),
        (
            ProgramPhase::StoppingGuest,
            "stopping_android",
            "stopping Android to install DSA 0.1.11",
        ),
        (
            ProgramPhase::Installing,
            "installing",
            "installing DSA 0.1.11",
        ),
        (
            ProgramPhase::Restarting,
            "restarting",
            "DSA is restarting to finish the update to 0.1.11",
        ),
    ] {
        let line = dsa_cli::describe(&status(phase));
        assert!(line.contains(&format!("\nUpdating DSA: {said}")), "{line}");
        if phase != ProgramPhase::Downloading {
            assert!(
                line.contains("do not close DSA or start Android apps"),
                "{line}"
            );
        }
        let json = dsa_cli::status_json(&status(phase));
        assert_eq!(json["program_update"]["phase"], name);
        assert_eq!(json["program_update"]["version"], "0.1.11");
        assert_eq!(json["program_update"]["in_progress"], true);
    }
    // An update that has ended is told by the news; the status line adds nothing.
    for (phase, name) in [
        (ProgramPhase::Applied, "applied"),
        (ProgramPhase::Failed, "failed"),
    ] {
        assert_eq!(dsa_cli::describe(&status(phase)), "Android: Stopped");
        let json = dsa_cli::status_json(&status(phase));
        assert_eq!(json["program_update"]["phase"], name);
        assert_eq!(json["program_update"]["in_progress"], false);
    }
}

#[test]
fn fr15_dsa_status_no_start_asks_a_running_service_only() {
    let invocation = parse(&args("status --no-start --json")).unwrap();
    assert_eq!(invocation.command, Cmd::Status);
    assert!(invocation.no_start);
    assert!(!parse(&args("status")).unwrap().no_start);
    assert!(
        parse(&args("start --no-start")).is_err(),
        "only a status can be asked for without starting the service"
    );
}

#[test]
fn nfr3_dsa_status_watch_is_one_process_that_follows_the_status() {
    let invocation = parse(&args("status --watch")).unwrap();
    assert_eq!(invocation.command, Cmd::Status);
    assert!(invocation.watch);
    assert!(!parse(&args("status")).unwrap().watch);
    assert!(
        parse(&args("start --watch")).is_err(),
        "only the status is watched"
    );
}

#[test]
fn fr17_dsa_settings_reads_and_changes_the_settings_through_the_service() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["render_gpu"], "display");
    assert_eq!(settings["freeze"], false);
    assert_eq!(settings["clipboard"], true);
    assert_eq!(settings["program_updates"], true);
    assert_eq!(settings["version"], "0.0.9");
    assert_eq!(settings["android_version"], "17.0.0-16373615-7");
    assert_eq!(settings["log_dir"], "C:\\ProgramData\\DSA\\logs");

    let changed = json_of(&dsa(&endpoint, "settings set render-gpu Integrated --json"));
    assert_eq!(changed["render_gpu"], "integrated");
    let changed = json_of(&dsa(&endpoint, "settings set freeze on --json"));
    assert_eq!(changed["freeze"], true);
    assert_eq!(
        changed["render_gpu"], "integrated",
        "one change keeps the others"
    );

    let changed = json_of(&dsa(&endpoint, "settings set clipboard off --json"));
    assert_eq!(changed["clipboard"], false);
    assert_eq!(changed["freeze"], true, "one change keeps the others");

    let text = dsa(&endpoint, "settings");
    assert!(text.status.success(), "{}", stderr(&text));
    assert!(
        stdout(&text).contains("Clipboard sharing: off"),
        "{}",
        stdout(&text)
    );
    assert!(
        stdout(&text).contains("Render GPU: integrated"),
        "{}",
        stdout(&text)
    );
    assert!(
        stdout(&text).contains("Freeze when idle: on"),
        "{}",
        stdout(&text)
    );
    assert!(
        stdout(&text).contains("Android image: 17.0.0-16373615-7"),
        "{}",
        stdout(&text)
    );
}

#[test]
fn fr17_dsa_settings_reports_why_a_value_was_refused() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let output = Command::new(env!("CARGO_BIN_EXE_dsa"))
        .args(["settings", "set", "render-gpu", "   ", "--json"])
        .args([endpoint_flag(), &endpoint])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("render GPU"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn nfr3_dsa_memory_watch_is_one_process_that_the_memory_page_follows() {
    let invocation = parse(&args("memory --watch")).unwrap();
    assert_eq!(invocation.command, Cmd::Memory);
    assert!(invocation.watch);
    assert!(!parse(&args("memory")).unwrap().watch);
    assert_eq!(dsa_cli::MEMORY_SAMPLE_EVERY, Duration::from_secs(1));
}

#[test]
fn nfr3_dsa_memory_watch_samples_only_the_working_sets_and_says_only_what_changed() {
    let ((listener, mut connector, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let stop = dsa_transport::Stop::new();
    let stopper = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            // Long enough for two samples of the working sets.
            std::thread::sleep(dsa_cli::MEMORY_SAMPLE_EVERY * 5 / 2);
            stop.stop();
        })
    };
    let mut lines = Vec::new();
    dsa_cli::follow_memory_json(Some(&endpoint), &mut *connector, &stop, |line| {
        lines.push(line)
    });
    stopper.join().unwrap();
    // The fake service's report stays the same, so it is said once however often it is read.
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["event"], "memory");
    assert!(lines[0]["guest"].is_null(), "{}", lines[0]);
}

#[test]
fn fr17_dsa_memory_json_says_what_it_knows_of_the_host_and_android() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let memory = json_of(&dsa(&endpoint, "memory --json"));
    assert!(memory["guest"].is_null(), "{memory}");
    assert!(memory["host"].as_array().unwrap().is_empty(), "{memory}");
    assert_eq!(memory["breakdown"]["total_kb"], 0);
    assert!(memory["breakdown"]["shared_kb"].is_null(), "{memory}");
}

#[test]
fn fr17_dsa_memory_json_carries_the_guest_breakdown_and_the_host_processes() {
    use dsa_host_core::memory::{
        GuestMemory, GuestMemoryReport, HostProcessMemory, HostRole, MemorySnapshot, ProcessMemory,
    };
    let json = dsa_cli::memory_json(&MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: GuestMemory {
                mem_total_kb: 4 * 1024 * 1024,
                mem_available_kb: 3 * 1024 * 1024,
                cached_kb: 200 * 1024,
                total_pss_kb: 500 * 1024,
                top_processes: vec![ProcessMemory {
                    pid: 42,
                    name: "system_server".into(),
                    pss_kb: 150 * 1024,
                    swap_pss_kb: 0,
                    google_play: false,
                    dax_pss_kb: 0,
                }],
                ..GuestMemory::default()
            },
            age: Duration::from_secs(12),
        }),
        host: vec![HostProcessMemory {
            role: HostRole::Kernel,
            pid: 10,
            working_set_kb: 900_000,
            private_kb: 880_000,
            private_working_set_kb: Some(700_000),
            elsewhere: None,
        }],
        ..MemorySnapshot::default()
    });
    assert_eq!(json["guest"]["mem_total_kb"], 4 * 1024 * 1024);
    assert_eq!(json["guest"]["total_pss_kb"], 500 * 1024);
    assert_eq!(json["guest"]["age_seconds"], 12);
    assert_eq!(json["guest"]["top_processes"][0]["name"], "system_server");
    assert_eq!(json["host"][0]["role"], "kernel");
    assert_eq!(json["host"][0]["working_set_kb"], 900_000);
    assert_eq!(json["host"][0]["private_working_set_kb"], 700_000);
}

#[test]
fn nfr1_dsa_memory_json_has_the_total_its_parts_and_the_balloon() {
    use dsa_host_core::memory::breakdown::{KernelMemory, Measured};
    use dsa_host_core::memory::{
        GuestMemory, GuestMemoryReport, HostProcessMemory, HostRole, MemorySnapshot,
    };
    const MIB: u64 = 1024;
    let process = |role, pid, working_set_mib: u64, alone_mib: u64| HostProcessMemory {
        role,
        pid,
        working_set_kb: working_set_mib * MIB,
        private_kb: working_set_mib * MIB,
        private_working_set_kb: Some(alone_mib * MIB),
        elsewhere: None,
    };
    let guest = GuestMemoryReport {
        memory: GuestMemory {
            ballooned_kb: 640 * MIB,
            ..GuestMemory::default()
        },
        age: Duration::from_secs(1),
    };
    let measured = Measured {
        processes: vec![
            process(HostRole::Kernel, 4, 645, 38),
            process(HostRole::Settings, 40, 324, 250),
            process(HostRole::Service, 2, 31, 9),
        ],
        kernel: Some(KernelMemory {
            in_use_kb: Some(600 * MIB),
            files_in_place_kb: 115 * MIB,
            ..KernelMemory::default()
        }),
        shared: None,
    };
    let json = dsa_cli::memory_json(&MemorySnapshot::new(Some(guest), measured, &[]));
    assert_eq!(json["guest"]["ballooned_kb"], 640 * MIB);
    assert_eq!(json["host"][1]["role"], "settings app");
    assert_eq!(json["host"][1]["private_working_set_kb"], 250 * MIB);
    // The settings app is what looking at the memory costs, and not in the total.
    assert_eq!(json["host"][1]["on_memory_page"], false);
    assert_eq!(json["host"][2]["on_memory_page"], true);
    let breakdown = &json["breakdown"];
    assert_eq!(breakdown["private_kb"], (38 + 9) * MIB);
    assert_eq!(breakdown["shared_kb"], (600 + 115) * MIB);
    assert_eq!(breakdown["total_kb"], (647 + 115) * MIB);
    assert_eq!(breakdown["files_kb"], 115 * MIB);
    let parts = breakdown["parts"].as_array().unwrap();
    let named: Vec<&str> = parts
        .iter()
        .map(|part| part["part"].as_str().unwrap())
        .collect();
    assert_eq!(named, ["system", "kernel", "programs"]);
    let sizes: u64 = parts
        .iter()
        .map(|part| part["size_kb"].as_u64().unwrap())
        .sum();
    assert_eq!(sizes, (647 + 115) * MIB);
    assert_eq!(parts[0]["rows"][0]["about"], "file_pages");
    assert_eq!(parts[2]["rows"][0]["about"], "service");
    assert_eq!(parts[2]["rows"][0]["title"], "DSA service");
}

#[test]
fn nfr2_dsa_memory_json_counts_zram_compressed_and_google_play_services_apart() {
    use dsa_host_core::memory::{
        GooglePlayMemory, GuestMemory, GuestMemoryReport, MemorySnapshot, ProcessMemory,
    };
    const MIB: u64 = 1024;
    let json = dsa_cli::memory_json(&MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: GuestMemory {
                zram_original_kb: 300 * MIB,
                zram_used_kb: 100 * MIB,
                total_pss_kb: 500 * MIB,
                swap_pss_kb: 300 * MIB,
                top_processes: vec![ProcessMemory {
                    pid: 700,
                    name: "com.google.android.gms".into(),
                    pss_kb: 81 * MIB,
                    swap_pss_kb: 75 * MIB,
                    google_play: true,
                    dax_pss_kb: 0,
                }],
                google_play: Some(GooglePlayMemory {
                    processes: 2,
                    pss_kb: 135 * MIB,
                    swap_pss_kb: 123 * MIB,
                }),
                ..GuestMemory::default()
            },
            age: Duration::from_secs(12),
        }),
        ..MemorySnapshot::default()
    });
    let guest = &json["guest"];
    assert_eq!(guest["apps"]["resident_kb"], 200 * MIB);
    assert_eq!(guest["apps"]["compressed_kb"], 100 * MIB);
    assert_eq!(guest["apps"]["total_kb"], 300 * MIB);
    assert_eq!(guest["google_play"]["processes"], 2);
    assert_eq!(guest["google_play"]["resident_kb"], 12 * MIB);
    assert_eq!(guest["google_play"]["compressed_kb"], 41 * MIB);
    assert_eq!(guest["google_play"]["total_kb"], 53 * MIB);
    let gms = &guest["top_processes"][0];
    assert_eq!(gms["google_play"], true);
    assert_eq!(gms["resident_kb"], 6 * MIB);
    assert_eq!(gms["compressed_kb"], 25 * MIB);

    let without = dsa_cli::memory_json(&MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: GuestMemory {
                total_pss_kb: 100 * MIB,
                swap_pss_kb: 40 * MIB,
                ..GuestMemory::default()
            },
            age: Duration::from_secs(1),
        }),
        ..MemorySnapshot::default()
    });
    assert!(without["guest"]["google_play"].is_null());
    assert!(without["guest"]["apps"]["compressed_kb"].is_null());
    assert_eq!(without["guest"]["apps"]["total_kb"], 60 * MIB);
}

#[test]
fn fr17_dsa_gpus_prints_a_list() {
    let output = Command::new(env!("CARGO_BIN_EXE_dsa"))
        .args(["gpus", "--json"])
        .output()
        .unwrap();
    let gpus = json_of(&output);
    assert!(gpus["gpus"].is_array());
}

#[test]
fn nfr1_dsa_memory_snapshot_saves_one_moment_to_a_file() {
    let snapshot = parse(&args("memory snapshot -o memory.zip")).unwrap();
    assert_eq!(snapshot.command, Cmd::MemorySnapshot);
    assert_eq!(
        snapshot.output.as_deref(),
        Some(std::path::Path::new("memory.zip"))
    );
    assert!(parse(&args("memory snapshot")).is_err());
}

#[test]
fn nfr1_dsa_memory_is_parsed() {
    assert_eq!(parse(&args("memory")).unwrap().command, Cmd::Memory);
    assert_eq!(
        parse(&args("memory --pipe p")).unwrap().endpoint.as_deref(),
        Some("p")
    );
}

#[test]
fn nfr1_dsa_memory_says_what_it_knows_of_the_host_and_android() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let output = dsa(&endpoint, "memory");
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.starts_with("Memory in use: 0 MiB"), "{text}");
    assert!(
        text.contains("no process of this Android is running"),
        "{text}"
    );
    assert!(text.contains("Android: no report yet"), "{text}");
}

/// A file in a folder of this test run, holding `content`.
fn apk_file(name: &str, content: &[u8]) -> std::path::PathBuf {
    // A folder of its own for each file: tests run at once and two may use the same name
    // (broken.apk) with different contents.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let call = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("apks-{}-{call}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path
}

fn scratch_file(name: &str, content: &[u8]) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("cli-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path
}

/// Runs dsa with `before`, then the path, then `after`, so a path with spaces stays whole.
fn dsa_with_path(endpoint: &str, before: &str, path: &std::path::Path, after: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dsa"))
        .args(args(before))
        .arg(path)
        .args(args(after))
        .args([endpoint_flag(), endpoint])
        .output()
        .expect("running dsa")
}

#[test]
fn fr11_dsa_install_is_parsed() {
    let install = parse(&args("install notes.apk --json")).unwrap();
    assert_eq!(install.command, Cmd::Install);
    assert_eq!(
        install.file.as_deref(),
        Some(std::path::Path::new("notes.apk"))
    );
    assert!(install.json);
    assert!(parse(&args("install"))
        .unwrap_err()
        .contains("needs the APK file"));
    assert!(
        parse(&args("install a.apk b.apk")).is_err(),
        "one APK at a time"
    );
}

#[test]
fn fr11_dsa_install_starts_android_and_installs_the_apk() {
    use dsa_host_core::android_api::conformance::INSTALLED_PACKAGE;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    let content: Vec<u8> = (0..3 * 1024 * 1024 + 5).map(|i| (i % 249) as u8).collect();
    let path = apk_file("My Notes.apk", &content);

    let output = dsa_with_path(&endpoint, "install", &path, "");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!("Installed {INSTALLED_PACKAGE} from My Notes.apk")
    );
    let android = androids.of(&user).unwrap();
    assert_eq!(
        android.state(),
        SessionState::Active,
        "Android was started first"
    );
    let installs = android.installs.lock().unwrap();
    assert_eq!(installs.len(), 1);
    assert_eq!(installs[0].0, "My Notes.apk");
    assert!(installs[0].1 == content, "the APK arrived changed");
}

#[test]
fn fr11_dsa_install_json_reports_the_package() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let path = apk_file("json.apk", b"PK\x03\x04 an apk");
    let json = json_of(&dsa_with_path(&endpoint, "install", &path, "--json"));
    assert_eq!(json["installed"], true);
    assert_eq!(json["status"], "installed");
    assert_eq!(json["package"], "com.example.installed");
}

#[test]
fn fr11_dsa_apk_info_and_install_progress_are_parsed() {
    let info = parse(&args("apk-info notes.apk --json")).unwrap();
    assert_eq!(info.command, Cmd::ApkInfo);
    assert_eq!(
        info.file.as_deref(),
        Some(std::path::Path::new("notes.apk"))
    );
    assert!(parse(&args("apk-info"))
        .unwrap_err()
        .contains("needs the APK file"));
    assert!(
        parse(&args("install notes.apk --progress"))
            .unwrap()
            .progress
    );
    assert!(parse(&args("status --progress")).is_err());
}

#[test]
fn fr11_dsa_apk_info_reads_the_apk_and_says_it_updates_the_installed_app() {
    use dsa_host_core::android_api::conformance::INSTALLED_VERSION;
    use dsa_host_core::apk_info::fixture::notes_apk;
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let path = apk_file("notes.apk", &notes_apk());

    // Before Android runs, everything comes from the file, and Android is not started.
    let json = json_of(&dsa_with_path(&endpoint, "apk-info", &path, "--json"));
    assert_eq!(json["package"], "com.example.notes");
    assert_eq!(json["label"], "Notes");
    assert_eq!(json["version_code"], 42);
    assert_eq!(json["version_name"], "4.2");
    assert_eq!(json["min_android"], "8.0");
    assert_eq!(json["target_android"], "14");
    assert_eq!(json["permissions"][0]["name"], "android.permission.CAMERA");
    assert_eq!(
        json["permissions"][0]["description"],
        "Take pictures and record video"
    );
    assert_eq!(json["icon"]["kind"], "image");
    assert_eq!(json["signer"]["scheme"], "v2");
    assert_eq!(json["android"], "stopped");
    assert!(json["install"].is_null());

    // With Android running, what it has of the package decides what installing does.
    assert!(dsa(&endpoint, "start --wait --timeout 10").status.success());
    let json = json_of(&dsa_with_path(&endpoint, "apk-info", &path, "--json"));
    assert_eq!(json["android"], "running");
    assert_eq!(json["installed"]["version_code"], INSTALLED_VERSION);
    assert_eq!(json["install"], "update");
    let text = stdout(&dsa_with_path(&endpoint, "apk-info", &path, ""));
    assert!(text.contains("Notes (com.example.notes)"), "{text}");
    assert!(text.contains("this APK updates it"), "{text}");
}

#[test]
fn fr25_dsa_apk_info_says_whether_android_runs_arm64_code() {
    use dsa_host_core::apk_info::fixture::notes_apk;
    use dsa_host_core::arm_translation::Package;
    use dsa_host_core::host_api::{HostApiService, ServiceFacts};
    use dsa_host_core::settings::MemorySettings;
    let digitalis = Package {
        name: "Digitalis".into(),
        version: "17-abefbe2b1600".into(),
        library: "libberberis_arm64.so".into(),
        abis: vec!["arm64-v8a".into()],
        license: "Apache-2.0".into(),
    };
    let ((listener, _, _), endpoint) = local_pair();
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_settings(Arc::new(MemorySettings::default()), ServiceFacts::default())
        .with_default_arm_translation(Arc::new(move |_: &str| Some(digitalis.clone())));
    let _service = RunningService::start_service(listener, service);
    let path = apk_file("notes-arm.apk", &notes_apk());

    // Before Android runs: it starts with the image's default translator, so an app with
    // arm64-v8a code runs, and the installer has nothing to warn of.
    let json = json_of(&dsa_with_path(&endpoint, "apk-info", &path, "--json"));
    assert_eq!(json["android"], "stopped");
    assert_eq!(json["runs_arm64"], true, "{json}");

    // With the translator turned off, it does not.
    let off = dsa(&endpoint, "settings set arm-translation off");
    assert!(off.status.success(), "{}", stderr(&off));
    let json = json_of(&dsa_with_path(&endpoint, "apk-info", &path, "--json"));
    assert_eq!(json["runs_arm64"], false, "{json}");
}

#[test]
fn fr25_dsa_apk_info_cannot_say_whether_arm64_code_runs_without_the_settings() {
    use dsa_host_core::apk_info::fixture::notes_apk;
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let path = apk_file("notes-unknown.apk", &notes_apk());
    let json = json_of(&dsa_with_path(&endpoint, "apk-info", &path, "--json"));
    assert!(json["runs_arm64"].is_null(), "{json}");
}

#[test]
fn fr11_dsa_apk_info_refuses_a_file_that_is_not_an_apk() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let path = apk_file("broken.apk", b"PK\x03\x04 not really");
    let output = dsa_with_path(&endpoint, "apk-info", &path, "--json");
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("not a ZIP archive"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn fr11_dsa_install_progress_says_each_step() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let content: Vec<u8> = (0..3 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    let path = apk_file("progress.apk", &content);
    let output = dsa_with_path(&endpoint, "install", &path, "--progress --json");
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "stage starting", "{text}");
    assert_eq!(lines[1], "stage sending", "{text}");
    assert!(lines.contains(&"progress 100"), "{text}");
    let installing = lines
        .iter()
        .position(|l| *l == "stage installing")
        .expect(&text);
    let result: serde_json::Value = serde_json::from_str(lines[installing + 1]).expect(&text);
    assert_eq!(result["installed"], true);
}

#[test]
fn fr11_dsa_install_says_why_android_refused_the_apk_and_fails() {
    use dsa_host_core::android_api::conformance::BAD_APK;
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let path = apk_file("broken.apk", BAD_APK);
    let output = dsa_with_path(&endpoint, "install", &path, "");
    assert_eq!(output.status.code(), Some(1));
    let error = stderr(&output);
    assert!(
        error.starts_with("dsa: not installed (invalid-apk): broken.apk"),
        "{error}"
    );
    assert!(error.contains("INSTALL_PARSE_FAILED_NOT_APK"), "{error}");
}

#[test]
fn fr25_dsa_install_refuses_an_arm64_only_app_with_its_reason_while_translation_is_off() {
    use dsa_host_core::apk_info::fixture::archive;
    use dsa_host_core::host_api::{HostApiService, ServiceFacts};
    use dsa_host_core::settings::MemorySettings;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_settings(Arc::new(MemorySettings::default()), ServiceFacts::default());
    let _service = RunningService::start_service(listener, service);
    let content = archive(
        &[
            ("AndroidManifest.xml", &b"manifest"[..]),
            ("lib/arm64-v8a/libgame.so", &b"\x7fELF"[..]),
        ],
        b"",
    );
    let path = apk_file("arm-game.apk", &content);

    // The running Android does not translate ARM code: refused with the reason, unsent.
    let output = dsa_with_path(&endpoint, "install", &path, "");
    assert_eq!(output.status.code(), Some(1));
    let error = stderr(&output);
    assert!(
        error.starts_with("dsa: not installed (translation-off): arm-game.apk: "),
        "{error}"
    );
    assert!(error.contains("ARM translation is not on"), "{error}");
    assert!(error.contains("Turn it on under ARM apps"), "{error}");
    let android = androids.of(&user).unwrap();
    assert!(android.installs.lock().unwrap().is_empty());

    // It does: installed as arm64-v8a.
    *android.translating.lock().unwrap() = true;
    let output = dsa_with_path(&endpoint, "install", &path, "");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        *android.install_abis.lock().unwrap(),
        vec![Some("arm64-v8a".to_string())]
    );
}

#[test]
fn fr11_dsa_install_refuses_a_file_that_is_no_apk_before_starting_android() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    let path = apk_file("notes.zip", b"PK");
    let output = dsa_with_path(&endpoint, "install", &path, "");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("not an APK file"),
        "{}",
        stderr(&output)
    );
    let missing = dsa(&endpoint, "install no-such-file.apk");
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        stderr(&missing).contains("cannot read"),
        "{}",
        stderr(&missing)
    );
    // Android was not started for either.
    assert!(androids
        .of(&user)
        .is_none_or(|android| android.state() == SessionState::Stopped));
}

/// An APKPure bundle of the notes app: its base APK, which has complete x86_64 and arm64-v8a
/// libraries, splits for two languages and two densities, and an expansion file.
fn notes_xapk() -> Vec<u8> {
    use dsa_host_core::apk_info::fixture::{archive, notes_apk, notes_split};
    let base = notes_apk();
    let en = notes_split("config.en", &[]);
    let fr = notes_split("config.fr", &[]);
    let mdpi = notes_split("config.mdpi", &[]);
    let xxxhdpi = notes_split("config.xxxhdpi", &[]);
    archive(
        &[
            ("manifest.json", &b"{}"[..]),
            ("com.example.notes.apk", &base[..]),
            ("config.en.apk", &en[..]),
            ("config.fr.apk", &fr[..]),
            ("config.mdpi.apk", &mdpi[..]),
            ("config.xxxhdpi.apk", &xxxhdpi[..]),
            (
                "Android/obb/com.example.notes/main.42.com.example.notes.obb",
                &b"expansion"[..],
            ),
        ],
        b"",
    )
}

#[test]
fn fr11_dsa_install_installs_the_splits_of_an_xapk_this_android_takes_in_one_install() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    let path = apk_file("Notes.xapk", &notes_xapk());

    let output = dsa_with_path(&endpoint, "install", &path, "--json");
    assert!(output.status.success(), "{}", stderr(&output));
    let android = androids.of(&user).unwrap();
    let installs = android.part_installs.lock().unwrap();
    assert_eq!(installs.len(), 1);
    assert_eq!(installs[0].name, "Notes.xapk");
    let names: Vec<&str> = installs[0]
        .parts
        .iter()
        .map(|part| part.name.as_str())
        .collect();
    // The base, one density, English (and the host's language, when it is French), and the
    // expansion file last.
    assert_eq!(names[0], "base.apk", "{names:?}");
    assert!(names.contains(&"split_config.en.apk"), "{names:?}");
    assert_eq!(
        names.iter().filter(|name| name.contains("dpi")).count(),
        1,
        "{names:?}"
    );
    assert_eq!(
        names.last(),
        Some(&"main.42.com.example.notes.obb"),
        "{names:?}"
    );
    assert!(installs[0].parts.last().unwrap().obb);
    // The base APK's x86_64 libraries are whole, so the app is x86_64.
    assert_eq!(installs[0].abi.as_deref(), Some("x86_64"));
    assert!(android.installs.lock().unwrap().is_empty());
}

#[test]
fn fr11_dsa_apk_info_reads_the_base_of_a_bundle_and_says_what_installing_sends() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    // Told by what is in it, whatever its name.
    let path = apk_file("notes.zip", &notes_xapk());
    let json = json_of(&dsa_with_path(&endpoint, "apk-info", &path, "--json"));
    assert_eq!(json["package"], "com.example.notes");
    assert_eq!(json["label"], "Notes");
    assert_eq!(json["format"], "xapk");
    assert_eq!(json["apks"][0], "base.apk");
    assert!(json["split_count"].as_u64().unwrap() >= 2, "{json}");
    assert_eq!(json["obbs"][0], "main.42.com.example.notes.obb");
    assert!(json["total_size"].as_u64().unwrap() > json["size"].as_u64().unwrap());
    let text = stdout(&dsa_with_path(&endpoint, "apk-info", &path, ""));
    assert!(text.contains("split-APK bundle (.xapk)"), "{text}");
    // One APK says it is one.
    let apk = apk_file("notes.apk", &dsa_host_core::apk_info::fixture::notes_apk());
    let json = json_of(&dsa_with_path(&endpoint, "apk-info", &apk, "--json"));
    assert_eq!(json["format"], "apk");
    assert_eq!(json["split_count"], 0);
    assert_eq!(json["total_size"], json["size"]);
}

#[test]
fn fr11_dsa_install_refuses_an_app_bundle_and_an_encrypted_bundle_with_their_reasons() {
    use dsa_host_core::apk_info::fixture::archive;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    let aab = archive(
        &[
            ("BundleConfig.pb", &b"\x0a\x00"[..]),
            ("base/manifest/AndroidManifest.xml", &b"\x03\x00"[..]),
        ],
        b"",
    );
    let aab = apk_file("notes.aab", &aab);
    let output = dsa_with_path(&endpoint, "install", &aab, "");
    assert_eq!(output.status.code(), Some(1));
    let error = stderr(&output);
    assert!(
        error.starts_with("dsa: not installed (app-bundle): notes.aab: "),
        "{error}"
    );
    assert!(error.contains("another key"), "{error}");
    let sealed = archive(
        &[
            ("info.json", &b"{}"[..]),
            ("base.apk", &b"\x13\x37 sealed"[..]),
        ],
        b"",
    );
    let sealed = apk_file("notes.apkm", &sealed);
    for command in ["install", "apk-info"] {
        let output = dsa_with_path(&endpoint, command, &sealed, "");
        assert_eq!(output.status.code(), Some(1), "{command}");
        let error = stderr(&output);
        assert!(
            error.starts_with("dsa: not installed (encrypted-bundle): notes.apkm: "),
            "{command}: {error}"
        );
    }
    // Android was not started for any of them.
    assert!(androids
        .of(&user)
        .is_none_or(|android| android.state() == SessionState::Stopped));
}

#[test]
fn fr11_two_dsa_installs_at_once_both_succeed_one_after_the_other() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    assert!(dsa(&endpoint, "start").status.success());
    *androids.of(&user).unwrap().install_time.lock().unwrap() = Duration::from_millis(300);
    let one = apk_file("one.apk", b"one");
    let two = apk_file("two.apk", b"two");
    let first = {
        let endpoint = endpoint.clone();
        std::thread::spawn(move || dsa_with_path(&endpoint, "install", &one, ""))
    };
    let second = dsa_with_path(&endpoint, "install", &two, "");
    let first = first.join().unwrap();
    assert!(first.status.success(), "{}", stderr(&first));
    assert!(second.status.success(), "{}", stderr(&second));
    let steps = androids
        .of(&user)
        .unwrap()
        .install_steps
        .lock()
        .unwrap()
        .clone();
    assert_eq!(steps.len(), 4, "{steps:?}");
    assert_eq!(
        steps[0][1..],
        steps[1][1..],
        "the installs overlapped: {steps:?}"
    );
}

#[test]
fn fr9_dsa_open_and_dsa_share_are_parsed() {
    use dsa_cli::Change;
    let open = parse(&args("open C:\\Users\\me\\photo.jpg")).unwrap();
    assert_eq!(open.command, Cmd::Open);
    assert_eq!(
        open.file.as_deref(),
        Some(std::path::Path::new("C:\\Users\\me\\photo.jpg"))
    );
    assert_eq!(parse(&args("share notes.txt")).unwrap().command, Cmd::Share);
    let missing = parse(&args("open")).unwrap_err();
    assert!(missing.contains("file"), "{missing}");
    assert!(
        parse(&args("share a.txt b.txt")).is_err(),
        "one file at a time"
    );
    assert_eq!(
        parse(&args("settings set links-in-android on"))
            .unwrap()
            .change,
        Some(Change::LinksInAndroid(true))
    );
}

#[test]
fn fr9_dsa_open_sends_the_file_to_the_users_android() {
    use dsa_host_core::files::FileAction;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    let path = scratch_file("report.pdf", b"%PDF-1.7 hello");

    // Android is started first when it is not running.
    let output = dsa(&endpoint, &format!("open {}", path.display()));
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("report.pdf"),
        "{}",
        stdout(&output)
    );
    let output = dsa(&endpoint, &format!("share {}", path.display()));
    assert!(output.status.success(), "{}", stderr(&output));

    let files = androids.of(&user).unwrap().files.lock().unwrap().clone();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].name, "report.pdf");
    assert_eq!(files[0].content, b"%PDF-1.7 hello");
    assert_eq!(files[0].action, FileAction::View);
    assert_eq!(files[1].action, FileAction::Send);
}

#[test]
fn fr9_dsa_open_refuses_a_file_larger_than_the_limit() {
    use dsa_host_core::files::MAX_FILE_BYTES;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    let path = scratch_file("movie.mkv", b"");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(MAX_FILE_BYTES + 1)
        .unwrap();
    let output = dsa(&endpoint, &format!("open {}", path.display()));
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("64 MiB"), "{}", stderr(&output));
    assert!(
        androids
            .of(&user)
            .is_none_or(|android| android.files.lock().unwrap().is_empty()),
        "nothing was sent"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn fr28_dsa_network_shows_the_connection_the_dns_servers_and_the_listening_ports() {
    use dsa_host_core::android_settings::AndroidSettings as _;
    use dsa_host_core::host_api::{
        HostApiService, HostConnectionKind, NetworkStatus, ServiceFacts, UserGuests,
    };
    use dsa_host_core::settings::{MemorySettings, SettingsStore};
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    androids.guest(&user).unwrap();
    (androids.of(&user).unwrap()).set_network(NetworkStatus {
        mode: NetworkStatus::HOST.into(),
        dns_servers: vec!["192.168.0.1".into(), "9.9.9.9".into()],
        connection: HostConnectionKind::Wifi,
        listening_ports: vec![8080, 9090],
        ports: vec![dsa_host_core::android_api::GuestPort {
            port: 8080,
            owner: "com.example.notes".into(),
            name: "Notes".into(),
            listening: true,
            host_port: 8080,
            changeable: true,
            shared: true,
            ..Default::default()
        }]
        .into_iter()
        .flat_map(|port| {
            // A server for datagrams of the same number, which is another port.
            let udp = dsa_host_core::android_api::GuestPort {
                udp: true,
                ..port.clone()
            };
            [port, udp]
        })
        .collect(),
        ..NetworkStatus::default()
    });
    let store: Arc<dyn SettingsStore> = Arc::new(MemorySettings::default());
    let service = HostApiService::new(androids, "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_settings(Arc::clone(&store), ServiceFacts::default());
    let _service = RunningService::start_service(listener, service);
    let status = json_of(&dsa(&endpoint, "network --json"));
    assert_eq!(status["mode"], "host");
    assert_eq!(status["connection"], "wifi");
    assert_eq!(status["dns_servers"][1], "9.9.9.9");
    assert_eq!(status["listening_ports"][0], 8080);
    let port = &status["ports"][0];
    assert_eq!(port["owner"], "com.example.notes");
    assert_eq!(port["changeable"], true);
    assert_eq!(port["shared"], true);
    assert_eq!(port["udp"], false);
    assert_eq!(status["ports"][1]["udp"], true);
    let said = stdout(&dsa(&endpoint, "network"));
    assert!(said.contains("8080, 9090, 8080/udp"), "{said}");
    // The settings app's way to open it.
    let set = |value: &str| {
        dsa(
            &endpoint,
            &format!("settings set localhost-port {value} --json"),
        )
    };
    let told = json_of(&set("com.example.notes:8080=on:9090"));
    assert_eq!(told["network"]["ports"][0]["port"], 8080);
    let choices = (store.localhost_ports(&user)).unwrap();
    let choice = choices.get("com.example.notes", 8080).unwrap();
    assert_eq!((choice.open, choice.host_port), (true, Some(9090)));
    assert!(set("com.example.notes:8080=off").status.success());
    assert!(store.localhost_ports(&user).unwrap().is_empty());
    let told = json_of(&set("com.example.notes:8080/udp=on"));
    assert_eq!(told["network"]["ports"][1]["udp"], true);
    let choices = (store.localhost_ports(&user)).unwrap();
    assert!(choices.get("com.example.notes", 8080).is_none());
    let udp: dsa_host_core::localhost_ports::Port = "8080/udp".parse().unwrap();
    assert!(choices.get("com.example.notes", udp).unwrap().open);
    assert!(set("com.example.notes:8080/udp=off").status.success());
    assert!(store.localhost_ports(&user).unwrap().is_empty());
    for wrong in [
        "com.example.notes:8080",
        "com.example.notes=on",
        "com.example.notes:8080=on:0",
        "com.example.notes:99999=on",
        "com.example.notes:8080/sctp=on",
        "com.example.maps:8080=on",
    ] {
        assert!(!set(wrong).status.success(), "{wrong}");
    }
    let text = stdout(&dsa(&endpoint, "network"));
    for line in [
        "Connection: Wi-Fi",
        "DNS servers: 192.168.0.1, 9.9.9.9",
        "Ports apps listen on: 8080, 9090",
    ] {
        assert!(text.contains(line), "{text}");
    }
}

#[test]
fn fr28_dsa_network_shows_the_address_and_who_answers_names() {
    use dsa_host_core::host_api::{HostApiService, NetworkStatus, ServiceFacts, UserGuests};
    use dsa_host_core::settings::MemorySettings;
    assert_eq!(
        parse(&args("network --json")).unwrap().command,
        Cmd::Network
    );
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    androids.guest(&user).unwrap();
    let android = androids.of(&user).unwrap();
    let network = NetworkStatus {
        mode: NetworkStatus::HOST.into(),
        addresses: vec!["192.168.0.7".into(), "2001:db8::7".into()],
        dns_servers: vec!["192.168.0.1".into()],
        gateway: "192.168.0.1".into(),
        ..NetworkStatus::default()
    };
    android.set_network(network.clone());
    let service = HostApiService::new(androids, "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_settings(Arc::new(MemorySettings::default()), ServiceFacts::default());
    let _service = RunningService::start_service(listener, service);

    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["network"]["mode"], "host");
    let status = json_of(&dsa(&endpoint, "network --json"));
    assert_eq!(status["addresses"][0], "192.168.0.7");
    assert_eq!(status["addresses"][1], "2001:db8::7");
    assert_eq!(status["dns_servers"][0], "192.168.0.1");
    assert_eq!(status["gateway"], "192.168.0.1");
    let text = stdout(&dsa(&endpoint, "network"));
    for line in [
        "Network: this computer's own",
        "Addresses: 192.168.0.7, 2001:db8::7",
        "DNS servers: 192.168.0.1",
    ] {
        assert!(text.contains(line), "{text}");
    }

    // Who answers Android's names, once it runs: this computer's resolver.
    android.set_network(NetworkStatus {
        dns_resolver: NetworkStatus::DNS_HOST.into(),
        ..network
    });
    let status = json_of(&dsa(&endpoint, "network --json"));
    assert_eq!(status["dns_resolver"], "host");
    let text = stdout(&dsa(&endpoint, "network"));
    assert!(
        text.contains("DNS: answered by this computer's resolver"),
        "{text}"
    );
}

/// Android is on the computer's own network, so a script that still chooses another is told why
/// nothing is changed.
#[test]
fn fr28_the_network_android_is_on_is_no_setting() {
    for value in ["on", "off", "lan"] {
        let why = parse(&args(&format!("settings set advanced-networking {value}"))).unwrap_err();
        assert!(why.contains("this computer's own network"), "{why}");
    }
    let why = parse(&args("settings set no-such-setting on")).unwrap_err();
    assert!(!why.contains("advanced-networking"), "{why}");
    let ((listener, _, _), endpoint) = local_pair();
    let service = dsa_host_core::host_api::HostApiService::new(
        Arc::new(FakeAndroids::default()),
        "test service",
    )
    .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
    .with_settings(
        Arc::new(dsa_host_core::settings::MemorySettings::default()),
        dsa_host_core::host_api::ServiceFacts::default(),
    );
    let _service = RunningService::start_service(listener, service);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert!(settings.get("advanced_networking").is_none(), "{settings}");
    for shown in ["settings", "network"] {
        let text = stdout(&dsa(&endpoint, shown));
        assert!(!text.contains("Advanced networking"), "{text}");
    }
}

#[test]
fn fr9_dsa_settings_turns_links_in_android_on_and_off() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["links_in_android"], false);
    let changed = json_of(&dsa(&endpoint, "settings set links-in-android on --json"));
    assert_eq!(changed["links_in_android"], true);
    let text = dsa(&endpoint, "settings");
    assert!(
        stdout(&text).contains("Web links open in: Android apps"),
        "{}",
        stdout(&text)
    );
    let changed = json_of(&dsa(&endpoint, "settings set links-in-android off --json"));
    assert_eq!(changed["links_in_android"], false);
}

#[test]
fn fr29_dsa_settings_turns_file_sharing_off_and_chooses_the_folders() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["file_sharing"], true);
    assert_eq!(
        settings["shared_folders"],
        serde_json::json!([
            "Documents",
            "Downloads",
            "Pictures",
            "Music",
            "Videos",
            "Desktop"
        ])
    );
    let changed = json_of(&dsa(
        &endpoint,
        "settings set shared-folders pictures,Documents --json",
    ));
    assert_eq!(
        changed["shared_folders"],
        serde_json::json!(["Documents", "Pictures"])
    );
    let changed = json_of(&dsa(&endpoint, "settings set file-sharing off --json"));
    assert_eq!(changed["file_sharing"], false);
    let text = dsa(&endpoint, "settings");
    assert!(
        stdout(&text).contains("File sharing: off (Documents, Pictures)"),
        "{}",
        stdout(&text)
    );
    let changed = json_of(&dsa(&endpoint, "settings set shared-folders none --json"));
    assert_eq!(changed["shared_folders"], serde_json::json!([]));
}

#[test]
fn fr29_dsa_settings_refuses_a_folder_it_cannot_share() {
    assert!(parse(&args("settings set shared-folders C:\\Windows")).is_err());
    assert_eq!(
        parse(&args("settings set shared-folders all"))
            .unwrap()
            .change,
        Some(dsa_cli::Change::SharedFolders(
            dsa_host_core::file_share::all_folders()
        ))
    );
}

#[test]
fn fr29_dsa_files_is_parsed() {
    assert_eq!(parse(&args("files")).unwrap().command, Cmd::Files);
    assert_eq!(parse(&args("files open")).unwrap().command, Cmd::FilesOpen);
}

#[test]
fn fr12_dsa_widgets_is_parsed() {
    use dsa_cli::WidgetAction;
    assert_eq!(
        parse(&args("widgets")).unwrap().widgets,
        Some(WidgetAction::List)
    );
    assert_eq!(
        parse(&args("widgets list --json")).unwrap().widgets,
        Some(WidgetAction::List)
    );
    assert_eq!(
        parse(&args("widgets add com.example.clock/.ClockWidget"))
            .unwrap()
            .widgets,
        Some(WidgetAction::Add(
            "com.example.clock/.ClockWidget".into(),
            0
        ))
    );
    // Create widget stack: the widget picked joins the stack of widget 12.
    assert_eq!(
        parse(&args(
            "widgets add com.example.clock/.ClockWidget --stack-with 12 --json"
        ))
        .unwrap()
        .widgets,
        Some(WidgetAction::Add(
            "com.example.clock/.ClockWidget".into(),
            12
        ))
    );
    assert!(parse(&args(
        "widgets add com.example.clock/.ClockWidget --stack-with 0"
    ))
    .is_err());
    assert!(parse(&args(
        "widgets add com.example.clock/.ClockWidget --stack-with"
    ))
    .is_err());
    assert_eq!(
        parse(&args("widgets remove 12")).unwrap().widgets,
        Some(WidgetAction::Remove(12))
    );
    assert_eq!(
        parse(&args("widgets watch --json")).unwrap().widgets,
        Some(WidgetAction::Watch)
    );
    assert!(parse(&args("widgets add")).is_err());
    assert!(parse(&args("widgets add clock")).is_err());
    assert!(parse(&args("widgets remove twelve")).is_err());
    assert!(parse(&args("widgets remove -1")).is_err());
    assert_eq!(
        parse(&args("widgets settings 12")).unwrap().widgets,
        Some(WidgetAction::Settings(12))
    );
    assert!(parse(&args("widgets settings")).is_err());
    assert!(parse(&args("widgets settings 0")).is_err());
    assert!(dsa_cli::USAGE.contains("settings <id>"));
    assert_eq!(parse(&args("status")).unwrap().widgets, None);
}

#[test]
fn fr12_widgets_watch_prints_one_json_line_per_change_with_the_app_name() {
    use dsa_host_core::widgets::{Placement, Widget, WidgetEvent};
    let widget = Widget {
        widget_id: 3,
        provider: dsa_host_core::android_api::conformance::sample_widget_provider(),
        placement: Placement {
            x: 64,
            y: 64,
            width_dp: 180,
            height_dp: 110,
            resized: false,
            stack: None,
        },
    };
    let first: serde_json::Value = serde_json::from_str(&dsa_cli::widgets_now_line(
        std::slice::from_ref(&widget),
        true,
    ))
    .unwrap();
    assert_eq!(first["event"], "widgets");
    assert_eq!(first["widgets"][0]["id"], 3);
    assert_eq!(first["widgets"][0]["app"], "Clock App");
    let placed: serde_json::Value = serde_json::from_str(
        &dsa_cli::widget_event_line(&WidgetEvent::Placed(widget.clone()), true).unwrap(),
    )
    .unwrap();
    assert_eq!(placed["event"], "placed");
    assert_eq!(placed["widget"]["label"], "Clock");
    let removed: serde_json::Value = serde_json::from_str(
        &dsa_cli::widget_event_line(&WidgetEvent::Removed { widget_id: 3 }, true).unwrap(),
    )
    .unwrap();
    assert_eq!(removed, serde_json::json!({ "event": "removed", "id": 3 }));
    assert_eq!(
        dsa_cli::widget_event_line(&WidgetEvent::Listed(vec![3]), true),
        None
    );
    assert_eq!(
        dsa_cli::widget_event_line(&WidgetEvent::Removed { widget_id: 3 }, false).unwrap(),
        "Removed widget 3"
    );
}

#[test]
fn fr12_previews_are_printed_in_base64() {
    assert_eq!(dsa_cli::base64(b""), "");
    assert_eq!(dsa_cli::base64(b"f"), "Zg==");
    assert_eq!(dsa_cli::base64(b"fo"), "Zm8=");
    assert_eq!(dsa_cli::base64(b"foobar"), "Zm9vYmFy");
    assert_eq!(dsa_cli::base64(&[0x89, b'P', b'N', b'G']), "iVBORw==");
}

fn offer_clock(androids: &FakeAndroids, user: &str) {
    use dsa_host_core::host_api::UserAndroids;
    let _ = androids.android(user).unwrap();
    androids
        .of(user)
        .unwrap()
        .widget_offer
        .lock()
        .unwrap()
        .push(dsa_host_core::android_api::conformance::sample_widget_provider());
}

#[test]
fn fr12_dsa_widgets_lists_adds_and_removes_widgets() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    offer_clock(&androids, &user);

    let output = dsa(&endpoint, "widgets list");
    assert!(output.status.success(), "{}", stderr(&output));
    let listed = stdout(&output);
    assert!(
        listed.contains("com.example.clock/.ClockWidget"),
        "{listed}"
    );
    assert!(listed.contains("No widget is placed."), "{listed}");
    assert_eq!(
        androids.of(&user).unwrap().state(),
        SessionState::Active,
        "Android was started first"
    );

    let output = dsa(&endpoint, "widgets add com.example.clock/.ClockWidget");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Placed Clock (widget 1)");

    let json = json_of(&dsa(&endpoint, "widgets list --json"));
    assert_eq!(
        json["providers"][0]["provider"],
        "com.example.clock/.ClockWidget"
    );
    assert_eq!(json["providers"][0]["preview_png"], "iVBORw==");
    assert_eq!(json["providers"][0]["default_width_dp"], 180);
    assert_eq!(json["widgets"][0]["id"], 1);
    assert_eq!(json["widgets"][0]["placement"]["width_dp"], 180);

    let output = dsa(&endpoint, "widgets remove 1");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Removed widget 1");
    let json = json_of(&dsa(&endpoint, "widgets list --json"));
    assert_eq!(json["widgets"].as_array().unwrap().len(), 0);
}

#[test]
fn fr12_dsa_widgets_lists_by_app_and_draws_the_previews_asked_for() {
    use dsa_host_core::widgets::{PreviewSource, WidgetPreview};
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    offer_clock(&androids, &user);
    androids
        .of(&user)
        .unwrap()
        .widget_previews
        .lock()
        .unwrap()
        .push(WidgetPreview {
            provider: "com.example.clock/.ClockWidget".into(),
            png: vec![0x89, b'P', b'N', b'G'],
            source: PreviewSource::Layout,
        });

    let json = json_of(&dsa(&endpoint, "widgets list --by-app --json"));
    let app = &json["apps"][0];
    assert_eq!(app["package"], "com.example.clock");
    assert_eq!(app["app"], "Clock App");
    assert!(!app["icon_png"].as_str().unwrap().is_empty());
    assert_eq!(
        app["widgets"][0]["provider"],
        "com.example.clock/.ClockWidget"
    );
    assert_eq!(app["widgets"][0]["preview_png"], "", "previews come later");
    assert_eq!(app["widgets"][0]["default_width_dp"], 180);
    assert_eq!(json["widgets"].as_array().unwrap().len(), 0);

    let output = dsa(&endpoint, "widgets list --by-app");
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("Clock App (com.example.clock): 1 widget"),
        "{}",
        stdout(&output)
    );

    let json = json_of(&dsa(
        &endpoint,
        "widgets previews com.example.clock/.ClockWidget --json",
    ));
    assert_eq!(
        json["previews"][0]["provider"],
        "com.example.clock/.ClockWidget"
    );
    assert_eq!(json["previews"][0]["source"], "layout");
    assert_eq!(json["previews"][0]["preview_png"], "iVBORw==");
}

#[test]
fn fr12_dsa_widgets_previews_and_by_app_are_parsed() {
    use dsa_cli::WidgetAction;
    assert_eq!(
        parse(&args("widgets list --by-app --json"))
            .unwrap()
            .widgets,
        Some(WidgetAction::ListByApp)
    );
    assert_eq!(
        parse(&args("widgets --by-app")).unwrap().widgets,
        Some(WidgetAction::ListByApp)
    );
    assert_eq!(
        parse(&args("widgets previews com.a/.One com.b/.Two --json"))
            .unwrap()
            .widgets,
        Some(WidgetAction::Previews(vec![
            "com.a/.One".into(),
            "com.b/.Two".into()
        ]))
    );
    assert!(parse(&args("widgets previews")).is_err());
    assert!(parse(&args("widgets previews clock")).is_err());
    assert!(parse(&args("widgets add com.a/.One --by-app")).is_err());
    let many = (0..=64)
        .map(|i| format!("com.a/.W{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(parse(&args(&format!("widgets previews {many}"))).is_err());
    assert!(dsa_cli::USAGE.contains("previews <provider>..."));
}

#[test]
fn fr12_dsa_widgets_says_why_a_widget_was_not_placed() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    offer_clock(&androids, &user);
    let output = dsa(&endpoint, "widgets add com.example.other/.Nothing");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("the widget was not placed"),
        "{}",
        stderr(&output)
    );
    let output = dsa(&endpoint, "widgets remove 77");
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn fr12_dsa_widgets_if_running_and_watch_do_not_start_a_stopped_android() {
    use dsa_cli::WidgetAction;
    use dsa_host_core::widgets::{PreviewSource, WidgetPreview};
    use std::io::{BufRead, BufReader};

    let list_if = parse(&args("widgets list --if-running --json")).unwrap();
    assert_eq!(list_if.widgets, Some(WidgetAction::List));
    assert!(list_if.if_running);
    let by_app_if = parse(&args("widgets list --by-app --if-running --json")).unwrap();
    assert_eq!(by_app_if.widgets, Some(WidgetAction::ListByApp));
    assert!(by_app_if.if_running);
    let previews_if = parse(&args("widgets previews com.a/.One --if-running --json")).unwrap();
    assert_eq!(
        previews_if.widgets,
        Some(WidgetAction::Previews(vec!["com.a/.One".into()]))
    );
    assert!(previews_if.if_running);
    assert!(parse(&args("widgets add com.a/.One --if-running")).is_err());
    assert!(parse(&args("widgets remove 1 --if-running")).is_err());
    assert!(parse(&args("widgets settings 1 --if-running")).is_err());
    assert!(parse(&args("widgets watch --if-running")).is_err());
    assert!(parse(&args("status --if-running")).is_err());

    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    offer_clock(&androids, &user);
    androids
        .of(&user)
        .unwrap()
        .widget_previews
        .lock()
        .unwrap()
        .push(WidgetPreview {
            provider: "com.example.clock/.ClockWidget".into(),
            png: vec![0x89, b'P', b'N', b'G'],
            source: PreviewSource::Layout,
        });

    let listed = json_of(&dsa(&endpoint, "widgets list --if-running --json"));
    assert_eq!(listed["running"], false);
    assert_eq!(listed["providers"].as_array().unwrap().len(), 0);
    assert_eq!(listed["widgets"].as_array().unwrap().len(), 0);
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    let by_app = json_of(&dsa(&endpoint, "widgets list --by-app --if-running --json"));
    assert_eq!(by_app["running"], false);
    assert_eq!(by_app["apps"].as_array().unwrap().len(), 0);
    assert_eq!(by_app["widgets"].as_array().unwrap().len(), 0);
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    let previews = json_of(&dsa(
        &endpoint,
        "widgets previews com.example.clock/.ClockWidget --if-running --json",
    ));
    assert_eq!(previews["running"], false);
    assert_eq!(previews["previews"].as_array().unwrap().len(), 0);
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    let text = dsa(&endpoint, "widgets list --if-running");
    assert!(text.status.success(), "{}", stderr(&text));
    assert_eq!(stdout(&text), "Android is not running.");
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    // Watching placed widgets does not start a stopped Android either.
    let mut child = Command::new(env!("CARGO_BIN_EXE_dsa"))
        .args(["widgets", "watch", "--json", endpoint_flag(), &endpoint])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let _ = child.kill();
    let _ = child.wait();
    let first: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(first["event"], "widgets");
    assert_eq!(first["widgets"].as_array().unwrap().len(), 0);
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    // Once Android runs, --if-running lists the gallery and previews normally.
    let started = dsa(&endpoint, "start --wait");
    assert!(started.status.success(), "{}", stderr(&started));
    let by_app = json_of(&dsa(&endpoint, "widgets list --by-app --if-running --json"));
    assert_eq!(by_app["running"], true);
    assert_eq!(by_app["apps"][0]["package"], "com.example.clock");
    let previews = json_of(&dsa(
        &endpoint,
        "widgets previews com.example.clock/.ClockWidget --if-running --json",
    ));
    assert_eq!(previews["running"], true);
    assert_eq!(
        previews["previews"][0]["provider"],
        "com.example.clock/.ClockWidget"
    );

    // A widget already placed on the desktop stays listed when Android stops later, without
    // starting Android again.
    let added = json_of(&dsa(
        &endpoint,
        "widgets add com.example.clock/.ClockWidget --json",
    ));
    let widget_id = added["id"].as_i64().unwrap();
    let stopped = dsa(&endpoint, "stop");
    assert!(stopped.status.success(), "{}", stderr(&stopped));
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    let listed = json_of(&dsa(&endpoint, "widgets list --if-running --json"));
    assert_eq!(listed["running"], false);
    assert_eq!(listed["providers"].as_array().unwrap().len(), 0);
    assert_eq!(listed["widgets"].as_array().unwrap().len(), 1);
    assert_eq!(listed["widgets"][0]["id"], widget_id);
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    let by_app = json_of(&dsa(&endpoint, "widgets list --by-app --if-running --json"));
    assert_eq!(by_app["running"], false);
    assert_eq!(by_app["apps"].as_array().unwrap().len(), 0);
    assert_eq!(by_app["widgets"].as_array().unwrap().len(), 1);
    assert_eq!(by_app["widgets"][0]["id"], widget_id);
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    let text = dsa(&endpoint, "widgets list --if-running");
    assert!(text.status.success(), "{}", stderr(&text));
    let text_out = stdout(&text);
    assert!(text_out.contains("Android is not running."), "{text_out}");
    assert!(text_out.contains("Placed widgets"), "{text_out}");
    assert!(
        text_out.contains("com.example.clock/.ClockWidget"),
        "{text_out}"
    );
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);
}

fn identity_service(listener: Box<dyn dsa_transport::local::LocalListener>) -> RunningService {
    identity_service_on(listener, None)
}

fn identity_service_on(
    listener: Box<dyn dsa_transport::local::LocalListener>,
    computer: Option<dsa_host_core::computer_identity::ComputerInfo>,
) -> RunningService {
    use dsa_host_core::device_identity::{ImageBuild, MemoryDeviceIdentities};
    use dsa_host_core::host_api::HostApiService;
    let build = ImageBuild {
        release: "16".into(),
        id: "BP2A".into(),
        incremental: "1.dsaab".into(),
        tags: "release-keys".into(),
        arch: "x86_64".into(),
    };
    let mut service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_device_identities(
            Arc::new(MemoryDeviceIdentities::default()),
            Arc::new(move |_: &str| Some(build.clone())),
        );
    if let Some(computer) = computer {
        service = service.with_computer_identity(Arc::new(move || computer.clone()));
    }
    RunningService::start_service(listener, service)
}

#[test]
fn fr17_dsa_shows_the_computers_identity_and_where_each_default_came_from() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = identity_service_on(
        listener,
        Some(dsa_host_core::computer_identity::ComputerInfo {
            system_manufacturer: "SAMSUNG ELECTRONICS CO., LTD.".into(),
            system_product: "960XGL".into(),
            system_family: "Galaxy Book4 Ultra".into(),
            system_version: "P10ALX".into(),
            baseboard_product: "NT960XGP-G72AG".into(),
            computer_name: "BREW-BOOK".into(),
            cpu_vendor: "GenuineIntel".into(),
            cpu_name: "Intel(R) Core(TM) Ultra 7 155H".into(),
            host_kind: dsa_host_core::computer_identity::HostKind::Desktop,
        }),
    );
    let shown = json_of(&dsa(&endpoint, "settings device --json"));
    assert_eq!(shown["effective"]["manufacturer"], "Samsung");
    assert_eq!(shown["effective"]["model"], "NT960XGP-G72AG");
    assert_eq!(shown["effective"]["model_name"], "Galaxy Book4 Ultra");
    assert_eq!(shown["effective"]["device_name"], "BREW-BOOK");
    assert_eq!(shown["effective"]["soc_manufacturer"], "Intel");
    assert_eq!(shown["effective"]["soc_model"], "Core Ultra 7 155H");
    assert_eq!(shown["sources"]["model"], "computer");
    assert_eq!(shown["sources"]["device_name"], "computer");
    assert_eq!(shown["sources"]["device"], "dsa");
    assert_eq!(shown["sources"]["fingerprint_type"], "dsa");

    let changed = json_of(&dsa(&endpoint, "settings set device.model Tab --json"));
    assert_eq!(changed["effective"]["model"], "Tab");
    assert_eq!(changed["defaults"]["model"], "NT960XGP-G72AG");
    let reset = json_of(&dsa(&endpoint, "settings reset device.model --json"));
    assert_eq!(reset["effective"]["model"], "NT960XGP-G72AG");

    let text = stdout(&dsa(&endpoint, "settings device"));
    assert!(
        text.contains("model: NT960XGP-G72AG (from this computer)"),
        "{text}"
    );
    assert!(text.contains("device: dsa_x86_64 (DSA's value)"), "{text}");
    assert!(
        text.contains("device_name: BREW-BOOK (from this computer)"),
        "{text}"
    );
}

fn dsa_words(endpoint: &str, words: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dsa"))
        .args(words)
        .args([endpoint_flag(), endpoint])
        .output()
        .expect("running dsa")
}

#[test]
fn fr17_dsa_settings_device_fields_are_parsed() {
    use dsa_cli::Change;
    use dsa_host_core::device_identity::Field;
    let words = ["settings", "set", "device.model", "My tablet"].map(String::from);
    assert_eq!(
        parse(&words).unwrap().change,
        Some(Change::Device(Field::Model, "My tablet".into()))
    );
    assert_eq!(
        parse(&args("settings set device.fingerprint.type userdebug"))
            .unwrap()
            .change,
        Some(Change::Device(Field::FingerprintType, "userdebug".into()))
    );
    assert_eq!(
        parse(&args("settings reset device")).unwrap().change,
        Some(Change::ResetDevice(None))
    );
    assert_eq!(
        parse(&args("settings reset device.brand")).unwrap().change,
        Some(Change::ResetDevice(Some(Field::Brand)))
    );
    assert_eq!(
        parse(&args("settings device --json")).unwrap().change,
        Some(Change::ShowDevice)
    );
    assert!(parse(&args("settings set device.serial X")).is_err());
    assert!(parse(&args("settings set device.brand two/parts")).is_err());
    assert!(parse(&args("settings reset gpu")).is_err());
}

#[test]
fn fr17_dsa_changes_and_resets_the_device_identity_through_the_service() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = identity_service(listener);
    let shown = json_of(&dsa(&endpoint, "settings device --json"));
    assert_eq!(shown["effective"]["model"], "Desktop Subsystem for Android");
    assert_eq!(shown["effective"]["manufacturer"], "thisisthepy");
    assert_eq!(shown["chosen"]["model"], "");

    let changed = json_of(&dsa_words(
        &endpoint,
        &["settings", "set", "device.model", "My tablet", "--json"],
    ));
    assert_eq!(changed["chosen"]["model"], "My tablet");
    assert_eq!(changed["effective"]["model"], "My tablet");
    let changed = json_of(&dsa(&endpoint, "settings set device.brand mine --json"));
    assert_eq!(
        changed["effective"]["model"], "My tablet",
        "one change keeps the others"
    );
    assert_eq!(
        changed["effective"]["fingerprint"],
        "mine/dsa_x86_64/dsa_x86_64:16/BP2A/1.dsaab:user/release-keys"
    );

    let refused = dsa(&endpoint, "settings set device.fingerprint not-one");
    assert_eq!(refused.status.code(), Some(2), "refused before it is sent");
    assert!(
        stderr(&refused).contains("fingerprint"),
        "{}",
        stderr(&refused)
    );

    let reset = json_of(&dsa(&endpoint, "settings reset device.brand --json"));
    assert_eq!(reset["effective"]["brand"], "DSA");
    assert_eq!(reset["chosen"]["model"], "My tablet");
    let reset = json_of(&dsa(&endpoint, "settings reset device --json"));
    assert_eq!(reset["effective"]["model"], "Desktop Subsystem for Android");

    let text = dsa(&endpoint, "settings device");
    assert!(text.status.success(), "{}", stderr(&text));
    assert!(stdout(&text).contains("model: Desktop Subsystem for Android"));
    assert!(stdout(&text).contains("next start"));
}

#[test]
fn fr23_dsa_apps_is_parsed() {
    use dsa_cli::AppsAction;
    assert_eq!(parse(&args("apps")).unwrap().apps, Some(AppsAction::List));
    assert_eq!(
        parse(&args("apps list --json")).unwrap().apps,
        Some(AppsAction::List)
    );
    assert_eq!(
        parse(&args("apps info com.example.notes")).unwrap().apps,
        Some(AppsAction::Info("com.example.notes".into()))
    );
    assert_eq!(
        parse(&args("apps uninstall com.example.notes"))
            .unwrap()
            .apps,
        Some(AppsAction::Uninstall("com.example.notes".into()))
    );
    assert_eq!(
        parse(&args("apps settings")).unwrap().apps,
        Some(AppsAction::Settings(None))
    );
    assert_eq!(
        parse(&args("apps settings com.example.notes"))
            .unwrap()
            .apps,
        Some(AppsAction::Settings(Some("com.example.notes".into())))
    );
    assert_eq!(parse(&args("apps")).unwrap().command, Cmd::Apps);
    assert!(parse(&args("apps uninstall"))
        .unwrap_err()
        .contains("needs the app's package"));
    assert!(parse(&args("apps uninstall ../evil"))
        .unwrap_err()
        .contains("not a package name"));
}

#[test]
fn fr23_dsa_apps_list_and_info_show_each_app_with_its_details() {
    use dsa_host_core::android_api::conformance::{KNOWN_PACKAGE, SYSTEM_PACKAGE};
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());

    let list = dsa(&endpoint, "apps list");
    assert!(list.status.success(), "{}", stderr(&list));
    let text = stdout(&list);
    assert!(
        text.contains("com.example.notes  Notes 4.1  2.9 MB"),
        "{text}"
    );
    assert!(text.contains("com.android.settings  Settings 16"), "{text}");
    assert!(text.contains("(system)"), "{text}");
    let android = androids.of(&user).unwrap();
    assert_eq!(
        android.state(),
        SessionState::Active,
        "Android was started first"
    );
    assert!(
        *android.app_refreshes.lock().unwrap() >= 1,
        "sizes were read again"
    );

    let json = json_of(&dsa(&endpoint, "apps list --json"));
    let apps = json["apps"].as_array().unwrap();
    assert_eq!(apps.len(), 2);
    let notes = apps
        .iter()
        .find(|app| app["package"] == KNOWN_PACKAGE)
        .unwrap();
    assert_eq!(notes["label"], "Notes");
    assert_eq!(notes["version_name"], "4.1");
    assert_eq!(notes["version_code"], 41);
    assert_eq!(notes["first_install_time_ms"], 1_700_000_000_000u64);
    assert_eq!(notes["system_app"], false);
    assert_eq!(notes["total_bytes"], 3_021_504);
    assert_eq!(notes["icon_png"], "iVBORwI=");
    let settings = apps
        .iter()
        .find(|app| app["package"] == SYSTEM_PACKAGE)
        .unwrap();
    assert_eq!(settings["system_app"], true);

    let info = dsa(&endpoint, "apps info com.example.notes");
    assert!(info.status.success(), "{}", stderr(&info));
    let text = stdout(&info);
    assert!(text.starts_with("Notes (com.example.notes)"), "{text}");
    assert!(text.contains("Version: 4.1 (41)"), "{text}");
    assert!(text.contains("Installed: 2023-11-14"), "{text}");
    let missing = dsa(&endpoint, "apps info com.example.missing");
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("no app of com.example.missing"));
}

#[test]
fn fr23_dsa_apps_list_if_running_does_not_start_a_stopped_android() {
    use dsa_cli::AppsAction;
    let listed = parse(&args("apps list --if-running --json")).unwrap();
    assert_eq!(listed.apps, Some(AppsAction::List));
    assert!(listed.if_running);
    let bare = parse(&args("apps --if-running")).unwrap();
    assert_eq!(bare.apps, Some(AppsAction::List));
    assert!(bare.if_running);
    assert!(!parse(&args("apps list")).unwrap().if_running);
    assert!(parse(&args("apps info com.example.notes --if-running")).is_err());
    assert!(parse(&args("apps uninstall com.example.notes --if-running")).is_err());
    assert!(parse(&args("apps settings --if-running")).is_err());

    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());

    let stopped = json_of(&dsa(&endpoint, "apps list --if-running --json"));
    assert_eq!(stopped["running"], false);
    assert_eq!(stopped["apps"].as_array().unwrap().len(), 0);
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    let text = dsa(&endpoint, "apps list --if-running");
    assert!(text.status.success(), "{}", stderr(&text));
    assert_eq!(stdout(&text), "Android is not running.");
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    let started = dsa(&endpoint, "start --wait");
    assert!(started.status.success(), "{}", stderr(&started));
    let running = json_of(&dsa(&endpoint, "apps list --if-running --json"));
    assert_eq!(running["running"], true);
    assert_eq!(running["apps"].as_array().unwrap().len(), 2);
}

#[test]
fn fr23_dsa_apps_list_if_running_shows_the_kept_apps_of_a_stopped_android() {
    use dsa_host_core::apps::LastApps;
    use dsa_host_core::host_api::{HostApiService, ServiceFacts};
    use dsa_host_core::settings::MemorySettings;
    let ((listener, _, user), endpoint) = local_pair();
    let store = Arc::new(MemorySettings::default());
    // What the service kept the last time Android listed its apps, before the host restarted.
    store
        .set_last_apps(
            &user,
            &[dsa_host_core::tasks::AppInfo {
                package_name: "com.example.clock".into(),
                label: "Clock".into(),
                ..Default::default()
            }],
        )
        .unwrap();
    let androids = Arc::new(FakeAndroids::default());
    let service = HostApiService::new(androids.clone(), "test service")
        .with_settings(store.clone(), ServiceFacts::default());
    let _service = RunningService::start_service(listener, service);

    let stopped = json_of(&dsa(&endpoint, "apps list --if-running --json"));
    assert_eq!(stopped["running"], false);
    let apps = stopped["apps"].as_array().unwrap();
    assert_eq!(apps.len(), 1, "{stopped}");
    assert_eq!(apps[0]["package"], "com.example.clock");
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);

    let text = dsa(&endpoint, "apps list --if-running");
    assert!(text.status.success(), "{}", stderr(&text));
    assert!(stdout(&text).starts_with("Android is not running."));
    assert!(stdout(&text).contains("Clock"), "{}", stdout(&text));
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);
}

#[test]
fn fr23_dsa_apps_uninstall_removes_a_user_app_and_refuses_a_system_app() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));

    let removed = dsa(&endpoint, "apps uninstall com.example.notes");
    assert!(removed.status.success(), "{}", stderr(&removed));
    assert_eq!(stdout(&removed), "Uninstalled com.example.notes");
    let json = json_of(&dsa(&endpoint, "apps list --json"));
    assert_eq!(json["apps"].as_array().unwrap().len(), 1, "the app is gone");

    let system = dsa(&endpoint, "apps uninstall com.android.settings");
    assert_eq!(system.status.code(), Some(1));
    assert!(
        stderr(&system).contains("not uninstalled (system-app)"),
        "{}",
        stderr(&system)
    );
    let gone = dsa(&endpoint, "apps uninstall com.example.notes");
    assert!(
        stderr(&gone).contains("not uninstalled (not-installed)"),
        "{}",
        stderr(&gone)
    );
}

#[test]
fn fr25_dsa_apps_run_as_arm_is_parsed() {
    use dsa_cli::AppsAction;
    let line = args("apps run-as-arm com.example.game on");
    let on = parse(&line).unwrap();
    assert_eq!(
        on.apps,
        Some(AppsAction::RunAsArm("com.example.game".into(), true))
    );
    assert!(!on.erase_data);
    let line = args("apps run-as-arm com.example.game off --erase-data");
    let erase = parse(&line).unwrap();
    assert_eq!(
        erase.apps,
        Some(AppsAction::RunAsArm("com.example.game".into(), false))
    );
    assert!(erase.erase_data);
    assert!(parse(&args("apps run-as-arm com.example.game")).is_err());
    assert!(parse(&args("apps run-as-arm com.example.game maybe")).is_err());
    assert!(parse(&args("apps run-as-arm not/a/package on")).is_err());
}

#[test]
fn fr7_dsa_apps_shortcut_and_desktop_shortcut_are_parsed() {
    use dsa_cli::AppsAction;
    assert_eq!(
        parse(&args("apps shortcut com.example.chat new-chat"))
            .unwrap()
            .apps,
        Some(AppsAction::Shortcut(
            "com.example.chat".into(),
            "new-chat".into()
        ))
    );
    assert_eq!(
        parse(&args("apps desktop-shortcut com.example.chat --json"))
            .unwrap()
            .apps,
        Some(AppsAction::DesktopShortcut("com.example.chat".into()))
    );
    assert!(parse(&args("apps shortcut com.example.chat")).is_err());
    assert!(parse(&args("apps shortcut not/a/package new-chat")).is_err());
    assert!(parse(&args("apps desktop-shortcut")).is_err());
}

#[test]
fn fr7_dsa_apps_shortcut_starts_the_shortcut_in_the_users_android() {
    use dsa_host_core::tasks::TaskRequest;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    let output = dsa(&endpoint, "apps shortcut com.example.chat new-chat --json");
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("\"started\":true"),
        "{}",
        stdout(&output)
    );
    assert!(androids
        .of(&user)
        .unwrap()
        .requests
        .lock()
        .unwrap()
        .contains(&TaskRequest::LaunchShortcut {
            package_name: "com.example.chat".into(),
            shortcut_id: "new-chat".into(),
        }));
}

#[test]
fn fr7_dsa_apps_lists_each_apps_shortcuts() {
    use dsa_host_core::tasks::{AppInfo, AppShortcut};
    let app = AppInfo {
        package_name: "com.example.chat".into(),
        label: "Chat".into(),
        shortcuts: vec![AppShortcut {
            id: "new-chat".into(),
            short_label: "New chat".into(),
            dynamic: true,
            icon_png: vec![1, 2, 3],
            ..Default::default()
        }],
        ..Default::default()
    };
    let listed = dsa_cli::app_json(&app, true);
    assert_eq!(listed["shortcuts"][0]["id"], "new-chat");
    assert_eq!(listed["shortcuts"][0]["label"], "New chat");
    assert_eq!(listed["shortcuts"][0]["in_jump_list"], true);
    assert_eq!(listed["shortcuts"][0]["pinned"], false);
    assert_eq!(listed["shortcuts"][0]["icon_png"], "AQID");
    assert!(dsa_cli::app_json(&app, false)["shortcuts"][0]
        .get("icon_png")
        .is_none());
}

#[test]
fn fr25_dsa_apps_run_as_arm_asks_before_erasing_data_and_lists_the_switch() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());

    let off = dsa(&endpoint, "apps run-as-arm com.example.notes on");
    assert_eq!(off.status.code(), Some(1));
    assert!(
        stderr(&off).contains("not changed (translation-off)"),
        "{}",
        stderr(&off)
    );
    *androids.of(&user).unwrap().translating.lock().unwrap() = true;
    let asks = dsa(&endpoint, "apps run-as-arm com.example.notes on");
    assert_eq!(asks.status.code(), Some(1));
    assert!(
        stderr(&asks).contains("not changed (data-would-be-erased)"),
        "{}",
        stderr(&asks)
    );
    let done = dsa(
        &endpoint,
        "apps run-as-arm com.example.notes on --erase-data --json",
    );
    assert!(done.status.success(), "{}", stderr(&done));
    let json = json_of(&done);
    assert_eq!(json["status"], "done");
    assert_eq!(json["on"], true);

    // The sample apps have no native code, so their switch cannot be changed.
    let list = json_of(&dsa(&endpoint, "apps list --json"));
    let notes = list["apps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|app| app["package"] == "com.example.notes")
        .expect("the notes app")
        .clone();
    assert_eq!(notes["run_as_arm"]["available"], false);
    assert_eq!(notes["run_as_arm"]["reason"], "no-arm-libraries");
    assert_eq!(notes["native_abis"], serde_json::json!([]));
}

#[test]
fn fr23_dsa_apps_settings_opens_androids_app_page_or_its_list_of_apps() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());

    let one = dsa(&endpoint, "apps settings com.example.notes");
    assert!(one.status.success(), "{}", stderr(&one));
    assert_eq!(stdout(&one), "Opening the settings of com.example.notes");
    let all = dsa(&endpoint, "apps settings");
    assert!(all.status.success(), "{}", stderr(&all));
    assert_eq!(
        *androids.of(&user).unwrap().app_settings.lock().unwrap(),
        vec![Some("com.example.notes".to_string()), None]
    );
}

#[test]
fn fr24_dsa_background_is_parsed() {
    use dsa_cli::BackgroundAction;
    assert_eq!(
        parse(&args("background")).unwrap().background,
        Some(BackgroundAction::List)
    );
    assert_eq!(
        parse(&args("background list --json")).unwrap().background,
        Some(BackgroundAction::List)
    );
    assert_eq!(
        parse(&args("background stop com.example.music"))
            .unwrap()
            .background,
        Some(BackgroundAction::Stop("com.example.music".into()))
    );
    assert_eq!(
        parse(&args("background open com.example.music"))
            .unwrap()
            .background,
        Some(BackgroundAction::Open("com.example.music".into()))
    );
    assert!(parse(&args("background stop")).is_err());
    assert!(parse(&args("background stop ../music")).is_err());
    assert_eq!(parse(&args("status")).unwrap().background, None);
    assert!(parse(&args("settings set stop-without-asking on")).is_ok());
    assert!(parse(&args("settings set stop-without-asking maybe")).is_err());
}

#[test]
fn fr24_dsa_background_lists_and_stops_the_apps_that_run_in_the_background() {
    use dsa_host_core::background::{BackgroundApp, BackgroundCommand, BackgroundEvent};
    use dsa_host_core::host_api::UserAndroids;
    use dsa_host_core::session::BackgroundRequest;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());

    let json = json_of(&dsa(&endpoint, "background --json"));
    assert_eq!(json["apps"].as_array().unwrap().len(), 0);
    let output = dsa(&endpoint, "background");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "No app runs in the background.");

    let _ = androids.android(&user).unwrap();
    let android = androids.of(&user).unwrap();
    android.background_event(BackgroundEvent::App(BackgroundApp {
        package_name: "com.example.music".into(),
        app_label: "Music".into(),
        icon_png: vec![0x89, b'P', b'N', b'G'],
        title: "Playing".into(),
        text: "Song".into(),
        actions: vec!["Pause".into()],
    }));
    let json = json_of(&dsa(&endpoint, "background list --json"));
    assert_eq!(json["apps"][0]["package"], "com.example.music");
    assert_eq!(json["apps"][0]["label"], "Music");
    assert_eq!(json["apps"][0]["title"], "Playing");
    assert_eq!(json["apps"][0]["actions"][0], "Pause");
    assert_eq!(json["apps"][0]["icon_png"], "iVBORw==");

    let output = dsa(&endpoint, "start --wait --timeout 5");
    assert!(output.status.success(), "{}", stderr(&output));
    let json = json_of(&dsa(&endpoint, "background stop com.example.music --json"));
    assert_eq!(json["stopped"], "com.example.music");
    assert_eq!(
        *android.background_requests.lock().unwrap(),
        vec![BackgroundRequest::App(
            "com.example.music".into(),
            BackgroundCommand::Stop
        )]
    );
}

#[test]
fn fr24_stopping_without_asking_is_a_setting_off_by_default() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["stop_without_asking"], false);
    let changed = json_of(&dsa(
        &endpoint,
        "settings set stop-without-asking on --json",
    ));
    assert_eq!(changed["stop_without_asking"], true);
}

#[test]
fn fr62_cli_sets_whether_android_uses_the_sim() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["cellular"], true);
    let shown = stdout(&dsa(&endpoint, "settings"));
    assert!(
        shown.contains("Text messages with this computer's SIM: on"),
        "{shown}"
    );
    let changed = json_of(&dsa(&endpoint, "settings set cellular off --json"));
    assert_eq!(changed["cellular"], false);
    let again = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(again["cellular"], false);
}

#[test]
fn fr2_cli_sets_start_at_sign_in() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let settings = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(settings["start_at_sign_in"], true);
    let shown = stdout(&dsa(&endpoint, "settings"));
    assert!(
        shown.contains("Start Android when you sign in: on"),
        "{shown}"
    );
    let changed = json_of(&dsa(&endpoint, "settings set start-at-sign-in off --json"));
    assert_eq!(changed["start_at_sign_in"], false);
    let again = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(again["start_at_sign_in"], false);
    assert!(parse(&args("settings set start-at-sign-in maybe")).is_err());
}

#[test]
fn fr30_dsa_app_window_is_parsed() {
    use dsa_cli::AppWindowAction;
    let list = parse(&args("app-window --json")).unwrap();
    assert_eq!(list.command, Cmd::AppWindow);
    assert_eq!(list.app_window, Some(AppWindowAction::List));
    assert_eq!(
        parse(&args("app-window com.example.notes"))
            .unwrap()
            .app_window,
        Some(AppWindowAction::Show("com.example.notes".into()))
    );
    assert_eq!(
        parse(&args(
            "app-window com.example.notes --fixed-size on --start-size 400x700"
        ))
        .unwrap()
        .app_window,
        Some(AppWindowAction::Set {
            package: "com.example.notes".into(),
            fixed_size: Some(true),
            start_size: Some(Some((400, 700))),
            dpi_scaling: None,
            fullscreen: None,
            immersive: None,
            below_title_bar: None,
            title_bar_contract: None,
            keep_focus: None,
            top_edge_reveal: None,
        })
    );
    assert_eq!(
        parse(&args("app-window com.example.notes --start-size auto"))
            .unwrap()
            .app_window,
        Some(AppWindowAction::Set {
            package: "com.example.notes".into(),
            fixed_size: None,
            start_size: Some(None),
            dpi_scaling: None,
            fullscreen: None,
            immersive: None,
            below_title_bar: None,
            title_bar_contract: None,
            keep_focus: None,
            top_edge_reveal: None,
        })
    );
    assert_eq!(
        parse(&args("app-window com.example.notes reset"))
            .unwrap()
            .app_window,
        Some(AppWindowAction::Reset("com.example.notes".into()))
    );
    assert!(parse(&args("app-window com.example.notes --fixed-size maybe")).is_err());
    assert!(parse(&args("app-window com.example.notes --start-size big")).is_err());
    assert!(parse(&args("app-window --fixed-size on")).is_err());
}

#[test]
fn fr30_dsa_app_window_changes_and_resets_an_apps_window_settings() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let none = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(none["apps"], serde_json::json!([]));
    let set = json_of(&dsa(
        &endpoint,
        "app-window com.example.notes --fixed-size on --start-size 400x700 --json",
    ));
    assert_eq!(set["apps"][0]["package"], "com.example.notes");
    assert_eq!(set["apps"][0]["fixed_size"], true);
    assert_eq!(set["apps"][0]["start_size"], serde_json::json!([400, 700]));
    // Changing one setting keeps the other.
    let resizable = json_of(&dsa(
        &endpoint,
        "app-window com.example.notes --fixed-size off --json",
    ));
    assert_eq!(resizable["apps"][0]["fixed_size"], false);
    assert_eq!(
        resizable["apps"][0]["start_size"],
        serde_json::json!([400, 700])
    );
    let listed = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(listed["apps"].as_array().unwrap().len(), 1);
    let output = dsa(&endpoint, "app-window com.example.notes");
    assert_eq!(
        stdout(&output).trim(),
        "com.example.notes: resizable, opens at 400 x 700 dp, scales its own way on another \
         monitor"
    );
    let reset = json_of(&dsa(&endpoint, "app-window com.example.notes reset --json"));
    assert_eq!(reset["apps"][0]["start_size"], serde_json::Value::Null);
    let none = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(none["apps"], serde_json::json!([]));
    let refused = dsa(&endpoint, "app-window com.example.notes --start-size 10x10");
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("start size"),
        "{}",
        stderr(&refused)
    );
}

#[test]
fn fr4_dsa_app_window_dpi_scaling_is_parsed() {
    use dsa_cli::AppWindowAction;
    use dsa_host_core::app_windows::DpiScaling;
    for (name, scaling) in [
        ("app", DpiScaling::App),
        ("system", DpiScaling::System),
        ("system-forced", DpiScaling::SystemForced),
        ("AUTO", DpiScaling::Auto),
    ] {
        assert_eq!(
            parse(&args(&format!(
                "app-window com.example.notes --dpi-scaling {name}"
            )))
            .unwrap()
            .app_window,
            Some(AppWindowAction::Set {
                package: "com.example.notes".into(),
                fixed_size: None,
                start_size: None,
                dpi_scaling: Some(scaling),
                fullscreen: None,
                immersive: None,
                below_title_bar: None,
                title_bar_contract: None,
                keep_focus: None,
                top_edge_reveal: None,
            })
        );
    }
    // With the other settings in one call, as the settings apps send it.
    assert_eq!(
        parse(&args(
            "app-window com.example.notes --fixed-size off --start-size auto --dpi-scaling system"
        ))
        .unwrap()
        .app_window,
        Some(AppWindowAction::Set {
            package: "com.example.notes".into(),
            fixed_size: Some(false),
            start_size: Some(None),
            dpi_scaling: Some(DpiScaling::System),
            fullscreen: None,
            immersive: None,
            below_title_bar: None,
            title_bar_contract: None,
            keep_focus: None,
            top_edge_reveal: None,
        })
    );
    assert!(parse(&args("app-window com.example.notes --dpi-scaling enhanced")).is_err());
    assert!(parse(&args("app-window com.example.notes --dpi-scaling")).is_err());
    assert!(parse(&args("app-window --dpi-scaling app")).is_err());
}

#[test]
fn fr4_dsa_app_window_sets_and_keeps_an_apps_dpi_scaling() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let none = json_of(&dsa(&endpoint, "app-window --json"));
    // The forced way does what it says.
    assert_eq!(none["system_forced_available"], true);
    let set = json_of(&dsa(
        &endpoint,
        "app-window com.example.notes --dpi-scaling system --json",
    ));
    assert_eq!(set["apps"][0]["dpi_scaling"], "system");
    // Changing another setting keeps it.
    let fixed = json_of(&dsa(
        &endpoint,
        "app-window com.example.notes --fixed-size on --json",
    ));
    assert_eq!(fixed["apps"][0]["dpi_scaling"], "system");
    assert_eq!(fixed["apps"][0]["fixed_size"], true);
    let output = dsa(&endpoint, "app-window com.example.notes");
    assert_eq!(
        stdout(&output).trim(),
        "com.example.notes: fixed size, opens at the size Android gives it, is scaled by DSA on \
         another monitor"
    );
    let forced = dsa(
        &endpoint,
        "app-window com.example.notes --dpi-scaling system-forced",
    );
    assert!(
        stdout(&forced).contains("without a restart"),
        "{}",
        stdout(&forced)
    );
    // Back to auto and resizable is the defaults: the entry goes.
    let auto = json_of(&dsa(
        &endpoint,
        "app-window com.example.notes --dpi-scaling auto --fixed-size off --json",
    ));
    assert_eq!(auto["apps"][0]["dpi_scaling"], "auto");
    let none = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(none["apps"], serde_json::json!([]));
}

#[test]
fn fr30_app_window_sets_and_shows_the_below_title_bar_switch() {
    use dsa_cli::AppWindowAction;
    assert_eq!(
        parse(&args("app-window com.example.player --below-title-bar on"))
            .unwrap()
            .app_window,
        Some(AppWindowAction::Set {
            package: "com.example.player".into(),
            fixed_size: None,
            start_size: None,
            dpi_scaling: None,
            fullscreen: None,
            immersive: None,
            below_title_bar: Some(true),
            title_bar_contract: None,
            keep_focus: None,
            top_edge_reveal: None,
        })
    );
    assert!(parse(&args(
        "app-window com.example.player --below-title-bar maybe"
    ))
    .is_err());
    assert!(parse(&args("app-window --below-title-bar on")).is_err());

    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    // Off by default, with no built-in list of apps.
    let none = json_of(&dsa(&endpoint, "app-window com.example.player --json"));
    assert_eq!(none["apps"][0]["below_title_bar"], false);
    assert_eq!(none["below_title_bar_by_default"], serde_json::json!([]));
    // Turned on, it is stored and read back, and the app's other settings stay.
    let on = json_of(&dsa(
        &endpoint,
        "app-window com.example.player --below-title-bar on --fixed-size on --json",
    ));
    assert_eq!(on["apps"][0]["below_title_bar"], true);
    assert_eq!(on["apps"][0]["fixed_size"], true);
    let kept = json_of(&dsa(
        &endpoint,
        "app-window com.example.player --fixed-size off --json",
    ));
    assert_eq!(kept["apps"][0]["below_title_bar"], true);
    let output = dsa(&endpoint, "app-window com.example.player");
    assert_eq!(
        stdout(&output).trim(),
        "com.example.player: resizable, opens at the size Android gives it, scales its own way \
         on another monitor, starts below the title bar"
    );
    // Turned off again, the app is back at the defaults and has no entry.
    let off = json_of(&dsa(
        &endpoint,
        "app-window com.example.player --below-title-bar off --json",
    ));
    assert_eq!(off["apps"][0]["below_title_bar"], false);
    let listed = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(listed["apps"], serde_json::json!([]));
}

#[test]
fn fr30_app_window_sets_and_shows_the_title_bar_contract_switch() {
    use dsa_cli::AppWindowAction;
    assert_eq!(
        parse(&args(
            "app-window org.mozilla.firefox --title-bar-contract off"
        ))
        .unwrap()
        .app_window,
        Some(AppWindowAction::Set {
            package: "org.mozilla.firefox".into(),
            fixed_size: None,
            start_size: None,
            dpi_scaling: None,
            fullscreen: None,
            immersive: None,
            below_title_bar: None,
            title_bar_contract: Some(false),
            keep_focus: None,
            top_edge_reveal: None,
        })
    );
    assert!(parse(&args(
        "app-window org.mozilla.firefox --title-bar-contract maybe"
    ))
    .is_err());
    assert!(parse(&args("app-window --title-bar-contract on")).is_err());

    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    // On for Firefox and Chrome by the built-in list, off for any other app, and the list is
    // shown.
    let firefox = json_of(&dsa(&endpoint, "app-window org.mozilla.firefox --json"));
    assert_eq!(firefox["apps"][0]["title_bar_contract"], true);
    assert_eq!(
        firefox["title_bar_contract_by_default"],
        serde_json::json!(dsa_host_core::app_windows::TITLE_BAR_CONTRACT_BY_DEFAULT)
    );
    let listed = firefox["title_bar_contract_by_default"].as_array().unwrap();
    assert!(listed.contains(&serde_json::json!("org.mozilla.firefox")));
    assert!(listed.contains(&serde_json::json!("com.android.chrome")));
    let chrome = json_of(&dsa(&endpoint, "app-window com.android.chrome --json"));
    assert_eq!(chrome["apps"][0]["title_bar_contract"], true);
    let notes = json_of(&dsa(&endpoint, "app-window com.example.notes --json"));
    assert_eq!(notes["apps"][0]["title_bar_contract"], false);
    // Turned off for Firefox, the choice is stored and read back, and the app's other settings
    // stay.
    let off = json_of(&dsa(
        &endpoint,
        "app-window org.mozilla.firefox --title-bar-contract off --fixed-size on --json",
    ));
    assert_eq!(off["apps"][0]["title_bar_contract"], false);
    assert_eq!(off["apps"][0]["fixed_size"], true);
    let kept = json_of(&dsa(
        &endpoint,
        "app-window org.mozilla.firefox --fixed-size off --json",
    ));
    assert_eq!(kept["apps"][0]["title_bar_contract"], false);
    let output = dsa(&endpoint, "app-window org.mozilla.firefox");
    assert_eq!(
        stdout(&output).trim(),
        "org.mozilla.firefox: resizable, opens at the size Android gives it, scales its own way \
         on another monitor, keeps its top bar below the title bar"
    );
    // Turned on again, Firefox is back at the list's choice and has no entry.
    let on = json_of(&dsa(
        &endpoint,
        "app-window org.mozilla.firefox --title-bar-contract on --json",
    ));
    assert_eq!(on["apps"][0]["title_bar_contract"], true);
    let listed = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(listed["apps"], serde_json::json!([]));
    // Another app turned on is an entry of its own.
    let browser = json_of(&dsa(
        &endpoint,
        "app-window org.example.browser --title-bar-contract on --json",
    ));
    assert_eq!(browser["apps"][0]["title_bar_contract"], true);
    let output = dsa(&endpoint, "app-window org.example.browser");
    assert!(stdout(&output).contains("draws its top bar in the title bar"));
}

#[test]
fn fr44_app_window_and_games_parse_the_keep_focus_switch() {
    use dsa_cli::{AppWindowAction, GamesAction};
    assert_eq!(
        parse(&args("app-window com.ustwo.monumentvalley --keep-focus on"))
            .unwrap()
            .app_window,
        Some(AppWindowAction::Set {
            package: "com.ustwo.monumentvalley".into(),
            fixed_size: None,
            start_size: None,
            dpi_scaling: None,
            fullscreen: None,
            immersive: None,
            below_title_bar: None,
            title_bar_contract: None,
            keep_focus: Some(true),
            top_edge_reveal: None,
        })
    );
    assert!(parse(&args("app-window com.example.chess --keep-focus maybe")).is_err());
    assert!(parse(&args("app-window --keep-focus on")).is_err());
    assert_eq!(
        parse(&args("games")).unwrap().games,
        Some(GamesAction::List)
    );
    assert_eq!(
        parse(&args("games list --json")).unwrap().games,
        Some(GamesAction::List)
    );
    assert_eq!(
        parse(&args("games select-all --json")).unwrap().games,
        Some(GamesAction::SelectAll)
    );
    assert_eq!(
        parse(&args(
            "games keep-focus off com.example.chess com.ustwo.monumentvalley --json"
        ))
        .unwrap()
        .games,
        Some(GamesAction::KeepFocus(
            false,
            vec![
                "com.example.chess".to_string(),
                "com.ustwo.monumentvalley".to_string()
            ]
        ))
    );
    assert!(parse(&args("games keep-focus on")).is_err());
    assert!(parse(&args("games keep-focus sometimes com.example.chess")).is_err());
    assert!(parse(&args("games keep-focus on not/a/package")).is_err());
}

#[test]
fn fr44_games_parses_add_remove_addable_and_watch() {
    use dsa_cli::GamesAction;
    assert_eq!(
        parse(&args(
            "games add com.example.notes com.example.chess --json"
        ))
        .unwrap()
        .games,
        Some(GamesAction::Add(vec![
            "com.example.notes".to_string(),
            "com.example.chess".to_string()
        ]))
    );
    assert_eq!(
        parse(&args("games remove com.example.notes"))
            .unwrap()
            .games,
        Some(GamesAction::Remove(vec!["com.example.notes".to_string()]))
    );
    assert_eq!(
        parse(&args("games addable --json")).unwrap().games,
        Some(GamesAction::Addable)
    );
    assert_eq!(
        parse(&args("games watch --json")).unwrap().games,
        Some(GamesAction::Watch)
    );
    assert!(parse(&args("games add")).is_err());
    assert!(parse(&args("games remove")).is_err());
    assert!(parse(&args("games add not/a/package")).is_err());
}

#[test]
fn fr44_dsa_games_lists_only_games_and_the_apps_added_until_removed() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    // The service knows the installed apps once Android has said which; dsa apps list starts
    // the fake Android, which then reports them.
    let apps = dsa(&endpoint, "apps list --json");
    assert!(apps.status.success(), "{}", stderr(&apps));
    // No installed app of the fake Android is a game, so the list starts empty, and Add app
    // offers every installed app.
    let list = json_of(&dsa(&endpoint, "games --json"));
    assert_eq!(list["apps"], serde_json::json!([]));
    let addable = json_of(&dsa(&endpoint, "games addable --json"));
    let offered: Vec<&str> = addable["apps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|app| app["package"].as_str().unwrap())
        .collect();
    assert!(offered.contains(&"com.example.notes"), "{offered:?}");
    // Added, the app is listed, kept by the service with the window settings, and no longer
    // offered.
    let added = dsa(&endpoint, "games add com.example.notes --json");
    assert!(added.status.success(), "{}", stderr(&added));
    let added = json_of(&added);
    assert_eq!(added["apps"][0]["package"], "com.example.notes");
    assert_eq!(added["apps"][0]["added"], true);
    assert_eq!(added["apps"][0]["removable"], true);
    assert_eq!(added["apps"][0]["keep_focus"], false);
    let again = json_of(&dsa(&endpoint, "games --json"));
    assert_eq!(again["apps"][0]["package"], "com.example.notes");
    let addable = json_of(&dsa(&endpoint, "games addable --json"));
    assert!(!addable["apps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|app| app["package"] == "com.example.notes"));
    // Select all covers the list.
    let all = json_of(&dsa(&endpoint, "games select-all --json"));
    assert_eq!(all["apps"][0]["keep_focus"], true);
    // Removed, it leaves the list and its switch is off.
    let removed = dsa(&endpoint, "games remove com.example.notes --json");
    assert!(removed.status.success(), "{}", stderr(&removed));
    assert_eq!(json_of(&removed)["apps"], serde_json::json!([]));
    let windows = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(windows["apps"], serde_json::json!([]));
    // An app that is not installed cannot be added.
    let gone = dsa(&endpoint, "games add com.example.gone --json");
    assert!(!gone.status.success());
    assert!(stderr(&gone).contains("not installed"), "{}", stderr(&gone));
}

#[test]
fn fr44_keep_game_focus_is_off_by_default_and_stored_with_the_window_settings() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    // Off for an app the user set nothing for.
    let none = json_of(&dsa(&endpoint, "app-window com.example.chess --json"));
    assert_eq!(none["apps"][0]["keep_focus"], false);
    // Turned on, it is kept by the service (as across a restart, with the other window
    // settings), and the app's other settings stay.
    let on = json_of(&dsa(
        &endpoint,
        "app-window com.example.chess --keep-focus on --fixed-size on --json",
    ));
    assert_eq!(on["apps"][0]["keep_focus"], true);
    assert_eq!(on["apps"][0]["fixed_size"], true);
    let kept = json_of(&dsa(
        &endpoint,
        "app-window com.example.chess --fixed-size off --json",
    ));
    assert_eq!(kept["apps"][0]["keep_focus"], true);
    let output = dsa(&endpoint, "app-window com.example.chess");
    assert!(
        stdout(&output).contains("keeps its focus while another app's window has it"),
        "{}",
        stdout(&output)
    );
    // dsa games turns it off and on for the apps named. Turned off, an app that is not a game
    // stays on the Games page's list, as an app the user added, until it is removed.
    let games = dsa(&endpoint, "games keep-focus off com.example.chess --json");
    assert!(games.status.success(), "{}", stdout(&games));
    assert!(json_of(&games)["apps"].is_array());
    let off = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(off["apps"][0]["package"], "com.example.chess");
    assert_eq!(off["apps"][0]["keep_focus"], false);
    assert_eq!(off["apps"][0]["in_games_list"], true);
    let removed = dsa(&endpoint, "games remove com.example.chess --json");
    assert!(removed.status.success(), "{}", stderr(&removed));
    let off = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(off["apps"], serde_json::json!([]));
    let games = dsa(
        &endpoint,
        "games keep-focus on com.example.chess com.example.notes --json",
    );
    assert!(games.status.success(), "{}", stdout(&games));
    let both = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(both["apps"][0]["package"], "com.example.chess");
    assert_eq!(both["apps"][0]["keep_focus"], true);
    assert_eq!(both["apps"][1]["package"], "com.example.notes");
    assert_eq!(both["apps"][1]["keep_focus"], true);
}

#[test]
fn fr4_dsa_app_window_shows_youtube_scales_the_system_way_by_default() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    // The settings apps learn the built-in list from here.
    let none = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(
        none["system_scaled_by_default"],
        serde_json::json!(["com.google.android.youtube"])
    );
    // YouTube with no choice of the user's is shown scaled by DSA, and why.
    let youtube = json_of(&dsa(
        &endpoint,
        "app-window com.google.android.youtube --json",
    ));
    assert_eq!(youtube["apps"][0]["dpi_scaling"], "auto");
    assert_eq!(youtube["apps"][0]["default_dpi_scaling"], "system");
    let output = dsa(&endpoint, "app-window com.google.android.youtube");
    assert_eq!(
        stdout(&output).trim(),
        "com.google.android.youtube: resizable, opens at the size Android gives it, is scaled \
         by DSA on another monitor (the default for this app, which breaks when its density \
         changes while it runs)"
    );
    // Any other app's default is its own way: the app way if it says it handles a change of
    // density, the system way if not.
    let notes = json_of(&dsa(&endpoint, "app-window com.example.notes --json"));
    assert_eq!(notes["apps"][0]["default_dpi_scaling"], "auto");
}

#[test]
fn fr4_the_users_choice_wins_over_the_built_in_list() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let set = json_of(&dsa(
        &endpoint,
        "app-window com.google.android.youtube --dpi-scaling app --json",
    ));
    assert_eq!(set["apps"][0]["dpi_scaling"], "app");
    let output = dsa(&endpoint, "app-window com.google.android.youtube");
    assert_eq!(
        stdout(&output).trim(),
        "com.google.android.youtube: resizable, opens at the size Android gives it, redraws at \
         another monitor's scale"
    );
}

#[test]
fn fr30_an_apps_full_screen_choice_wins_over_the_default() {
    use dsa_cli::AppWindowAction;
    use dsa_host_core::app_windows::FullScreenPlace;
    assert_eq!(
        parse(&args(
            "app-window com.example.video --fullscreen window --immersive SCREEN"
        ))
        .unwrap()
        .app_window,
        Some(AppWindowAction::Set {
            package: "com.example.video".into(),
            fixed_size: None,
            start_size: None,
            dpi_scaling: None,
            fullscreen: Some(FullScreenPlace::Window),
            immersive: Some(FullScreenPlace::Screen),
            below_title_bar: None,
            title_bar_contract: None,
            keep_focus: None,
            top_edge_reveal: None,
        })
    );
    assert!(parse(&args("app-window com.example.video --fullscreen monitor")).is_err());
    assert!(parse(&args("app-window --immersive window")).is_err());
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    // Without a choice, a clear request fills the screen and bars hidden alone stays inside.
    let none = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(none["defaults"]["fullscreen"], "screen");
    assert_eq!(none["defaults"]["immersive"], "window");
    let set = json_of(&dsa(
        &endpoint,
        "app-window com.example.video --fullscreen window --json",
    ));
    assert_eq!(set["apps"][0]["fullscreen"], "window");
    assert_eq!(set["apps"][0]["immersive"], "default");
    let output = dsa(&endpoint, "app-window com.example.video");
    assert!(
        stdout(&output).contains("full screen inside its window"),
        "{}",
        stdout(&output)
    );
    // The default for every app is a setting of its own.
    let changed = json_of(&dsa(&endpoint, "settings set app-immersive screen --json"));
    assert_eq!(changed["app_immersive"], "screen");
    assert_eq!(changed["app_fullscreen"], "screen");
    let listed = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(listed["defaults"]["immersive"], "screen");
    assert_eq!(listed["apps"][0]["fullscreen"], "window");
    let refused = dsa(&endpoint, "settings set app-fullscreen monitor");
    assert!(!refused.status.success());
    // Following the default again is the defaults: the entry goes.
    let back = json_of(&dsa(
        &endpoint,
        "app-window com.example.video --fullscreen default --json",
    ));
    assert_eq!(back["apps"][0]["fullscreen"], "default");
    let none = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(none["apps"], serde_json::json!([]));
}

#[test]
fn fr30_the_top_edge_reveal_is_off_by_default_and_each_app_can_override_it() {
    use dsa_cli::AppWindowAction;
    assert_eq!(
        parse(&args("app-window com.example.game --top-edge-reveal ON"))
            .unwrap()
            .app_window,
        Some(AppWindowAction::Set {
            package: "com.example.game".into(),
            fixed_size: None,
            start_size: None,
            dpi_scaling: None,
            fullscreen: None,
            immersive: None,
            below_title_bar: None,
            title_bar_contract: None,
            keep_focus: None,
            top_edge_reveal: Some(Some(true)),
        })
    );
    let parsed = |line: &str| match parse(&args(line)).unwrap().app_window {
        Some(AppWindowAction::Set {
            top_edge_reveal, ..
        }) => top_edge_reveal,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        parsed("app-window com.example.game --top-edge-reveal off"),
        Some(Some(false))
    );
    assert_eq!(
        parsed("app-window com.example.game --top-edge-reveal default"),
        Some(None)
    );
    assert!(parse(&args(
        "app-window com.example.game --top-edge-reveal always"
    ))
    .is_err());
    assert!(parse(&args("app-window --top-edge-reveal on")).is_err());
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    // Off for every app until the user turns it on.
    let none = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(none["defaults"]["top_edge_reveal"], false);
    // An app's own choice is stored and read back.
    let on = json_of(&dsa(
        &endpoint,
        "app-window com.example.game --top-edge-reveal on --json",
    ));
    assert_eq!(on["apps"][0]["top_edge_reveal"], "on");
    let output = dsa(&endpoint, "app-window com.example.game");
    assert!(
        stdout(&output).contains("full screen title bar at the top edge"),
        "{}",
        stdout(&output)
    );
    // The choice for every app is a setting of its own, which leaves the app's choice alone.
    let changed = json_of(&dsa(
        &endpoint,
        "settings set app-top-edge-reveal on --json",
    ));
    assert_eq!(changed["app_top_edge_reveal"], true);
    let listed = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(listed["defaults"]["top_edge_reveal"], true);
    assert_eq!(listed["apps"][0]["top_edge_reveal"], "on");
    assert!(!dsa(&endpoint, "settings set app-top-edge-reveal maybe")
        .status
        .success());
    // Following the default again is the defaults: the entry goes.
    let back = json_of(&dsa(
        &endpoint,
        "app-window com.example.game --top-edge-reveal default --json",
    ));
    assert_eq!(back["apps"][0]["top_edge_reveal"], "default");
    let none = json_of(&dsa(&endpoint, "app-window --json"));
    assert_eq!(none["apps"], serde_json::json!([]));
}

#[test]
fn fr31_there_is_no_run_mode_setting_to_stop_an_idle_android() {
    for name in [
        "run-mode continuous",
        "stop-after 5m",
        "keep-for-notifications on",
    ] {
        assert!(
            parse(&args(&format!("settings set {name}"))).is_err(),
            "{name}"
        );
    }
}

#[test]
fn fr31_dsa_reset_data_says_what_is_lost_and_resets_only_with_yes() {
    use dsa_host_core::data_reset::TemplateDataDisk;
    use dsa_host_core::host_api::HostApiService;
    let ((listener, _, user), endpoint) = local_pair();
    let dir = std::env::temp_dir().join(format!("dsa-cli-reset-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let disk = dir.join(format!("{}.vhdx", user.replace([':', '\\', '/'], "_")));
    std::fs::write(&disk, b"old data").unwrap();
    let reset = {
        let disk = disk.clone();
        TemplateDataDisk::new(
            Box::new(move |_: &str| Ok(disk.clone())),
            Box::new(|fresh: &std::path::Path| {
                std::fs::write(fresh, b"fresh").map_err(|e| e.to_string())
            }),
        )
    };
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_data_reset(Arc::new(reset));
    let _service = RunningService::start_service(listener, service);

    let asked = dsa(&endpoint, "reset-data");
    assert!(!asked.status.success());
    let warning = stderr(&asked);
    assert!(warning.contains("every app you installed"), "{warning}");
    assert!(warning.contains("accounts"), "{warning}");
    assert!(warning.contains("--yes"), "{warning}");
    assert_eq!(
        std::fs::read(&disk).unwrap(),
        b"old data",
        "nothing was reset"
    );

    let json = json_of(&dsa(&endpoint, "reset-data --yes --json"));
    assert_eq!(json["reset"], true);
    assert_eq!(std::fs::read(&disk).unwrap(), b"fresh");
    assert_eq!(
        parse(&args("reset-data --yes")).unwrap().command,
        Cmd::ResetData
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fr15_settings_say_where_program_updates_come_from() {
    use dsa_host_core::android_api::SettingsReport;
    use dsa_host_core::host_api::ServiceFacts;
    let report = SettingsReport {
        install: Default::default(),
        settings: dsa_host_core::settings::Settings::default(),
        facts: ServiceFacts {
            version: "0.0.9".into(),
            log_dir: None,
            program_updates_available: false,
            update_channel_available: false,
            image_updates_available: true,
            guest_version: None,
        },
        network: None,
        adb_auto_connect_state: Default::default(),
        touch_gestures: Default::default(),
        graphics: Default::default(),
        adb_shell_root: String::new(),
        root_approval: String::new(),
        root_approver_unrecorded: false,
        folder_states: Vec::new(),
        imported_certificates: Vec::new(),
    };
    let text = dsa_cli::describe_settings(&report);
    let line = text
        .lines()
        .find(|line| line.starts_with("Program updates:"))
        .expect("a program updates line");
    if cfg!(target_os = "linux") {
        assert!(line.contains("package manager"), "{line}");
    } else {
        assert!(line.contains("does not update it"), "{line}");
    }
}

/// Android versions kept in memory: 17 runs, and 16 can be chosen.
#[derive(Default)]
struct FakeVersions(std::sync::Mutex<dsa_host_core::update::versions::Channel>);

impl dsa_host_core::update::versions::AndroidVersions for FakeVersions {
    fn needs_administrator(&self) -> bool {
        false
    }
    fn report(&self) -> Result<dsa_host_core::update::versions::VersionReport, String> {
        use dsa_host_core::update::versions::{target_major, VersionReport};
        let channel = *self.0.lock().unwrap();
        Ok(VersionReport {
            version: "17.0.0-16373615-8".into(),
            android_major: 17,
            build: 1637361508,
            build_id: Some("16373615".into()),
            security_patch: Some("2026-06-05".into()),
            channel,
            supported_majors: vec![16, 17],
            target_major: target_major(channel, &[16, 17]).unwrap(),
            on_trial: false,
            notice: None,
            restart_pending: None,
        })
    }
    fn choose(
        &self,
        channel: dsa_host_core::update::versions::Channel,
        erase_data: bool,
    ) -> Result<
        dsa_host_core::update::versions::VersionReport,
        dsa_host_core::update::versions::ChooseError,
    > {
        use dsa_host_core::update::versions::{Channel, ChooseError};
        if channel == Channel::Major(16) && !erase_data {
            return Err(ChooseError::DataWouldBeLost("16 is older".into()));
        }
        *self.0.lock().unwrap() = channel;
        self.report().map_err(ChooseError::Store)
    }
}

#[test]
fn fr14_dsa_android_shows_the_version_and_moves_down_only_with_erase_data() {
    use dsa_host_core::host_api::HostApiService;
    use dsa_host_core::update::versions::Channel;
    let ((listener, _, _), endpoint) = local_pair();
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_android_versions(Arc::new(FakeVersions::default()));
    let _service = RunningService::start_service(listener, service);

    let shown = stdout(&dsa(&endpoint, "android version"));
    assert!(shown.contains("Android 17 (17.0.0-16373615-8)"), "{shown}");
    assert!(shown.contains("security patch 2026-06-05"), "{shown}");
    assert!(shown.contains("Supported: Android 16, 17"), "{shown}");
    let json = json_of(&dsa(&endpoint, "android --json"));
    assert_eq!(json["android_major"], 17);
    assert_eq!(json["channel"], "latest");

    let refused = dsa(&endpoint, "android use 16");
    assert!(!refused.status.success());
    let warning = stderr(&refused);
    assert!(warning.contains("accounts"), "{warning}");
    assert!(warning.contains("--erase-data"), "{warning}");
    let moved = json_of(&dsa(&endpoint, "android use 16 --erase-data --json"));
    assert_eq!(moved["channel"], "16");
    assert_eq!(moved["target_major"], 16);

    let parsed = parse(&args("android use latest")).unwrap();
    assert_eq!(parsed.command, Cmd::AndroidUse);
    assert_eq!(parsed.android, Some(Channel::Latest));
    assert!(parse(&args("android use seventeen")).is_err());
    assert!(parse(&args("android use")).is_err());
}

/// Android versions of an installation that bundled no image and has none yet.
struct NoImageVersions;

impl dsa_host_core::update::versions::AndroidVersions for NoImageVersions {
    fn needs_administrator(&self) -> bool {
        false
    }
    fn report(&self) -> Result<dsa_host_core::update::versions::VersionReport, String> {
        use dsa_host_core::update::versions::{Channel, VersionReport};
        Ok(VersionReport {
            version: "none".into(),
            android_major: 0,
            build: 0,
            build_id: None,
            security_patch: None,
            channel: Channel::Latest,
            supported_majors: vec![16, 17],
            target_major: 17,
            on_trial: false,
            notice: Some("No Android image is installed, because the images failed".into()),
            restart_pending: None,
        })
    }
    fn choose(
        &self,
        _: dsa_host_core::update::versions::Channel,
        _: bool,
    ) -> Result<
        dsa_host_core::update::versions::VersionReport,
        dsa_host_core::update::versions::ChooseError,
    > {
        self.report()
            .map_err(dsa_host_core::update::versions::ChooseError::Store)
    }
}

#[test]
fn fr14_dsa_android_version_with_no_image_says_none_is_installed() {
    use dsa_host_core::host_api::HostApiService;
    let ((listener, _, _), endpoint) = local_pair();
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_android_versions(Arc::new(NoImageVersions));
    let _service = RunningService::start_service(listener, service);

    let shown = stdout(&dsa(&endpoint, "android version"));
    assert!(
        shown.starts_with("No Android image is installed\n"),
        "{shown}"
    );
    assert!(!shown.contains("Android 0"), "{shown}");
    assert!(!shown.contains("(none)"), "{shown}");
    assert!(!shown.contains("unknown"), "{shown}");
    assert!(shown.contains("Supported: Android 16, 17"), "{shown}");
}

#[test]
fn fr14_dsa_android_install_image_takes_the_folder_and_refuses_one_without_a_list() {
    let parsed = parse(&args("android install-image dev-build")).unwrap();
    assert_eq!(parsed.command, Cmd::AndroidInstallImage);
    assert_eq!(
        parsed.file.as_deref(),
        Some(std::path::Path::new("dev-build"))
    );
    let why = parse(&args("android install-image")).unwrap_err();
    assert!(why.contains("folder"), "{why}");
    assert!(parse(&args("android install-image --json")).is_err());

    // A folder without a signed list is refused before anything runs, and no service is
    // needed to say so.
    let empty = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("install-image-empty-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dsa"))
        .arg("android")
        .arg("install-image")
        .arg(&empty)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("hosted-images.json"), "{said}");
    // An image of DSA 1.0 to 1.2 is not one this DSA starts, and the reason says so.
    std::fs::write(empty.join("images.json"), "{}").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dsa"))
        .arg("android")
        .arg("install-image")
        .arg(&empty)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("DSA 1.0 to 1.2"), "{said}");
}

#[test]
fn fr14_a_downloaded_image_is_applied_without_the_user_restarting() {
    use dsa_host_core::host_api::{HostApiService, ServiceFacts};
    use dsa_host_core::settings::MemorySettings;
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_android_versions(Arc::new(FakeVersions::default()))
        .with_settings(
            Arc::new(MemorySettings::default()),
            ServiceFacts {
                version: "0.0.9".into(),
                log_dir: None,
                program_updates_available: true,
                update_channel_available: true,
                image_updates_available: true,
                guest_version: None,
            },
        );
    let _service = RunningService::start_service(listener, service);

    // The setting is on by default, and the user's Android follows a change at once.
    assert_eq!(
        json_of(&dsa(&endpoint, "settings --json"))["image_auto_restart"],
        true
    );
    let shown = stdout(&dsa(&endpoint, "settings"));
    assert!(
        shown.contains("Restart into a downloaded Android image by itself: on"),
        "{shown}"
    );
    let changed = json_of(&dsa(
        &endpoint,
        "settings set image-auto-restart off --json",
    ));
    assert_eq!(changed["image_auto_restart"], false);
    let android = androids.of(&user).unwrap();
    assert_eq!(*android.image_auto_restart.lock().unwrap(), [false]);
    assert!(parse(&args("settings set image-auto-restart maybe")).is_err());

    // Nothing waits: `dsa android restart` says so and restarts nothing.
    let json = json_of(&dsa(&endpoint, "android --json"));
    assert_eq!(json["restart_pending"], serde_json::Value::Null);
    let nothing = json_of(&dsa(&endpoint, "android restart --json"));
    assert_eq!(nothing["restarting"], serde_json::Value::Null);
    assert!(android.restarted_into.lock().unwrap().is_empty());

    // An image waits: the version report says which, and the restart applies it.
    *android.restart_pending.lock().unwrap() = Some("17.0.0-16373615-9".into());
    let json = json_of(&dsa(&endpoint, "android version --json"));
    assert_eq!(json["restart_pending"], "17.0.0-16373615-9");
    let shown = stdout(&dsa(&endpoint, "android version"));
    assert!(shown.contains("dsa android restart"), "{shown}");
    let restart = dsa(&endpoint, "android restart");
    assert!(restart.status.success(), "{}", stderr(&restart));
    assert!(
        stdout(&restart).contains("17.0.0-16373615-9"),
        "{}",
        stdout(&restart)
    );
    assert_eq!(
        *android.restarted_into.lock().unwrap(),
        ["17.0.0-16373615-9"]
    );
    assert_eq!(
        parse(&args("android restart")).unwrap().command,
        Cmd::AndroidRestart
    );
}

#[test]
fn fr36_dsa_backup_commands_are_parsed() {
    assert_eq!(parse(&args("backup")).unwrap().command, Cmd::BackupStatus);
    assert_eq!(
        parse(&args("backup --json")).unwrap().command,
        Cmd::BackupStatus
    );
    assert_eq!(parse(&args("backup now")).unwrap().command, Cmd::BackupNow);
    assert_eq!(
        parse(&args("backup restore")).unwrap().command,
        Cmd::BackupRestore
    );
    assert_eq!(
        parse(&args("backup key show")).unwrap().command,
        Cmd::BackupKeyShow
    );
    let import = parse(&args("backup key import ABCDE FGHJK --json")).unwrap();
    assert_eq!(import.command, Cmd::BackupKeyImport);
    assert_eq!(import.backup_key.as_deref(), Some("ABCDE FGHJK"));
    assert!(import.json);
    assert!(parse(&args("backup key import")).is_err());
    assert!(parse(&args("backup key forget")).is_err());
    assert!(parse(&args("backup everything")).is_err());
    assert_eq!(parse(&args("backup on")).unwrap().command, Cmd::BackupOn);
    let off = parse(&args("backup off")).unwrap();
    assert_eq!(off.command, Cmd::BackupOff);
    assert!(!off.delete_backups, "the backups stay unless asked");
    let delete = parse(&args("backup off --delete-backups --json")).unwrap();
    assert_eq!(delete.command, Cmd::BackupOff);
    assert!(delete.delete_backups && delete.json);
    assert!(
        parse(&args("backup on --delete-backups")).is_err(),
        "deleting goes only with turning off"
    );
}

#[test]
fn fr36_dsa_backup_says_backup_is_off_and_offers_to_delete_what_is_kept() {
    let off = dsa_host_core::backup::BackupReport {
        folder: "C:\\Users\\ada\\DSA Backup".into(),
        ..Default::default()
    };
    let text = dsa_cli::describe_backup(Cmd::BackupStatus, &off);
    assert!(text.contains("Backup: off"), "{text}");
    assert!(text.contains("dsa backup on"), "{text}");
    assert!(text.contains("second copy"), "{text}");
    let kept = dsa_host_core::backup::BackupReport {
        packages: 4,
        size: 3 * 1024 * 1024,
        ..off.clone()
    };
    let text = dsa_cli::describe_backup(Cmd::BackupOff, &kept);
    assert!(text.contains("still kept"), "{text}");
    assert!(text.contains("--delete-backups"), "{text}");
    let text = dsa_cli::describe_backup(Cmd::BackupOff, &off);
    assert!(text.contains("no backups are kept"), "{text}");
    let on = dsa_host_core::backup::BackupReport {
        enabled: true,
        available: true,
        ..off
    };
    assert!(dsa_cli::describe_backup(Cmd::BackupOn, &on).contains("Backup is on"));
    assert_eq!(dsa_cli::backup_json(&on, None)["enabled"], true);
}

#[test]
fn fr36_dsa_status_says_what_seals_the_keymint_root_key() {
    use dsa_host_core::host_keys::KeyProtection;
    use dsa_host_core::session::KeyMintKeyState;
    let tpm = KeyMintKeyState {
        protection: Some(KeyProtection {
            sealed_by: "tpm".into(),
            hardware: true,
            description: "the computer's TPM 2.0 and DPAPI under your account".into(),
            fallback_reason: String::new(),
        }),
        problem: String::new(),
    };
    let text = dsa_cli::describe_keymint_key(&tpm);
    assert!(text.contains("sealed by the computer's TPM 2.0"), "{text}");
    let json = dsa_cli::keymint_key_json(&tpm);
    assert_eq!(json["sealed_by"], "tpm");
    assert_eq!(json["hardware"], true);
    assert_eq!(json["kept"], true);

    let dpapi = KeyMintKeyState {
        protection: Some(KeyProtection {
            sealed_by: "dpapi".into(),
            hardware: false,
            description: "DPAPI under your account".into(),
            fallback_reason: "this computer has no TPM".into(),
        }),
        problem: "the TPM is locked out".into(),
    };
    let text = dsa_cli::describe_keymint_key(&dpapi);
    assert!(
        text.contains("kept by DPAPI under your account only"),
        "{text}"
    );
    assert!(text.contains("this computer has no TPM"), "{text}");
    assert!(text.contains("the TPM is locked out"), "{text}");
    let none = KeyMintKeyState::default();
    assert!(dsa_cli::describe_keymint_key(&none).contains("no root key yet"));
    assert_eq!(dsa_cli::keymint_key_json(&none)["kept"], false);
}

#[test]
fn fr36_dsa_backup_describes_where_the_backup_stands() {
    let report = dsa_host_core::backup::BackupReport {
        available: true,
        folder: "C:\\Users\\ada\\DSA Backup".into(),
        last_backup_ms: 86_400_000 * 365,
        packages: 3,
        size: 5 * 1024 * 1024,
        ..Default::default()
    };
    let text = dsa_cli::describe_backup(Cmd::BackupStatus, &report);
    assert!(text.contains("DSA Backup"), "{text}");
    assert!(text.contains("1971-01-01 00:00 UTC"), "{text}");
    assert!(text.contains("Apps: 3 (5 MiB"), "{text}");
    let json = dsa_cli::backup_json(&report, None);
    assert_eq!(json["packages"], 3);
    assert_eq!(json["available"], true);
}

#[test]
fn fr32_dsa_gapps_commands_are_parsed() {
    assert_eq!(parse(&args("gapps")).unwrap().command, Cmd::GappsStatus);
    assert_eq!(
        parse(&args("gapps --json")).unwrap().command,
        Cmd::GappsStatus
    );
    assert_eq!(
        parse(&args("gapps status")).unwrap().command,
        Cmd::GappsStatus
    );
    let install = parse(&args("gapps install --progress")).unwrap();
    assert_eq!(install.command, Cmd::GappsInstall);
    assert!(install.progress);
    assert_eq!(
        parse(&args("gapps remove")).unwrap().command,
        Cmd::GappsRemove
    );
    assert!(parse(&args("gapps enable")).is_err());
}

#[test]
fn fr43_dsa_stores_install_names_one_of_three_stores() {
    assert_eq!(parse(&args("stores")).unwrap().command, Cmd::StoresStatus);
    assert_eq!(
        parse(&args("stores --json")).unwrap().command,
        Cmd::StoresStatus
    );
    for (name, code) in [
        ("onestore", "onestore"),
        ("Aurora", "aurora"),
        ("fdroid", "fdroid"),
        ("Accrescent", "accrescent"),
        ("microG", "microg"),
    ] {
        let install = parse(&args(&format!("stores install {name} --progress --json"))).unwrap();
        assert_eq!(install.command, Cmd::StoresInstall);
        assert_eq!(install.package.as_deref(), Some(code));
        assert!(install.progress);
        assert!(install.json);
    }
    assert!(parse(&args("stores install")).is_err());
    assert!(parse(&args("stores install playstore")).is_err());
    // microG alone is a part of the system; a store is an app.
    let remove = parse(&args("stores remove microG --json")).unwrap();
    assert_eq!(remove.command, Cmd::StoresRemove);
    assert!(parse(&args("stores remove aurora")).is_err());
    assert!(parse(&args("stores remove")).is_err());
}

#[test]
fn fr17_dsa_first_setup_commands_are_parsed() {
    use dsa_cli::first_setup::{Choices, FirstSetupAction};
    let action = |line: &str| {
        let parsed = parse(&args(line)).unwrap();
        assert_eq!(parsed.command, Cmd::FirstSetup);
        parsed.first_setup.unwrap()
    };
    assert_eq!(action("first-setup"), FirstSetupAction::Status);
    assert_eq!(
        action("first-setup status --json"),
        FirstSetupAction::Status
    );
    assert_eq!(action("first-setup close"), FirstSetupAction::Close);
    let made = |chosen: &[&str]| Choices {
        chosen: chosen.iter().map(|id| id.to_string()).collect(),
        ..Choices::default()
    };
    assert_eq!(
        action("first-setup downloads fdroid widevine --json"),
        FirstSetupAction::Downloads(made(&["fdroid", "widevine"]))
    );
    let line =
        "first-setup apply arm-own fdroid --arm-folder mine --cancel-with-input --yes --json";
    assert_eq!(
        action(line),
        FirstSetupAction::Apply(Choices {
            arm_folder: Some("mine".into()),
            cancel_with_input: true,
            ..made(&["arm-own", "fdroid"])
        })
    );
    let parsed = parse(&args(line)).unwrap();
    assert!(parsed.yes && parsed.json);
    assert!(parse(&args("first-setup finish")).is_err());
    assert!(parse(&args("first-setup close fdroid")).is_err());
    assert!(parse(&args("first-setup apply --arm-folder")).is_err());
}

/// Two choices that take something out of one image of Google's: it is downloaded once.
#[test]
fn fr17_dsa_first_setup_says_what_is_downloaded_from_whom_and_how_large() {
    use dsa_host_core::arm_translation::google::fixture;
    use dsa_host_core::first_setup::Task;
    struct Lists;
    impl dsa_host_core::update::store::Fetch for Lists {
        fn fetch(&self, url: &str, out: &mut dyn std::io::Write) -> Result<u64, String> {
            if !url.contains("sys-img") {
                return Err("away".into());
            }
            let mut offer = fixture::offer("36", 7, "x86_64-36_r07.zip");
            offer.size = 1_800_000_000;
            offer.sha1 = "0123456789012345678901234567890123456789";
            let list = fixture::list(&[offer]);
            out.write_all(list.as_bytes()).map_err(|e| e.to_string())?;
            Ok(list.len() as u64)
        }
    }
    let tasks = [
        Task::Store(dsa_host_core::alt_stores::StoreId::FDroid),
        Task::GooglePlay,
        Task::ArmGoogle,
        Task::Widevine,
        Task::Restart,
    ];
    let found = dsa_cli::first_setup::downloads(&tasks, 16, &Lists);
    let ids: Vec<_> = found.iter().map(|it| it.id).collect();
    assert_eq!(ids, ["fdroid", "google-play", "arm-google", "widevine"]);
    assert_eq!(found[0].from, "f-droid.org");
    assert_eq!(found[0].terms, None);
    // A list that cannot be read leaves the size out, not the download.
    assert_eq!(found[1].size, None);
    assert_eq!(found[1].terms, Some("https://policies.google.com/terms"));
    #[cfg(target_arch = "x86_64")]
    {
        assert_eq!(found[2].size, Some(1_800_000_000));
        assert_eq!(
            found[3].size, None,
            "the same image is not downloaded again"
        );
    }
    assert_eq!(found[3].from, "dl.google.com");
}

/// What the settings app reads: a new user's steps, a failure's reason, and that closing it is
/// kept by the service.
#[test]
fn fr17_dsa_first_setup_is_due_until_it_is_closed() {
    use dsa_host_core::first_setup::{State, Task};
    use dsa_host_core::host_api::{HostApiService, ServiceFacts};
    use dsa_host_core::settings::FileSettings;
    let dir = std::env::temp_dir().join(format!("dsa-cli-first-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = FileSettings::new(&dir, &dsa_host_core::android_settings::LAYOUT);
    dsa_host_core::first_setup::record_installation(&store, &dir).unwrap();
    let ((listener, _, _), endpoint) = local_pair();
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_settings(Arc::new(store), ServiceFacts::default());
    let _service = RunningService::start_service(listener, service);

    let status = json_of(&dsa(&endpoint, "first-setup --json"));
    assert_eq!(status["due"], true, "{status}");
    let due =
        |endpoint: &str| json_of(&dsa(endpoint, "settings --json"))["first_setup_due"].clone();
    assert_eq!(
        due(&endpoint),
        true,
        "the settings app reads it with its settings"
    );
    let steps = status["steps"].as_array().unwrap();
    assert_eq!(steps.first().unwrap()["id"], "welcome");
    assert_eq!(steps.last().unwrap()["id"], "check");
    let google = steps.iter().find(|step| step["id"] == "google").unwrap();
    assert_eq!(google["choices"][0]["id"], "google-play");
    assert_eq!(google["choices"][0]["recommended"], true);
    assert_eq!(google["choices"][0]["chosen"], false);
    assert_eq!(google["choices"][0]["can"], "choose");

    assert_eq!(
        json_of(&dsa(&endpoint, "first-setup close --json"))["due"],
        false
    );
    assert_eq!(json_of(&dsa(&endpoint, "first-setup --json"))["due"], false);
    let _ = std::fs::remove_dir_all(&dir);

    let line = dsa_cli::first_setup::news_json(&Task::Widevine, &State::Failed("away".into()));
    assert_eq!(
        line,
        serde_json::json!({"task": "widevine", "state": "failed", "problem": "away"})
    );
    let line = dsa_cli::first_setup::news_json(&Task::GooglePlay, &State::Working(Some(40)));
    assert_eq!(
        line,
        serde_json::json!({"task": "google-play", "state": "working", "percent": 40})
    );
}

#[test]
fn fr43_dsa_stores_json_lists_every_store_with_its_state() {
    use dsa_host_core::alt_stores;
    let app = dsa_host_core::tasks::AppInfo {
        package_name: "com.aurora.store".into(),
        version_name: "4.8.4".into(),
        ..Default::default()
    };
    let json = dsa_cli::stores_json(&dsa_cli::store_rows(
        &[app],
        true,
        false,
        &alt_stores::PlayPackages::default(),
        &alt_stores::MicrogSystem::default(),
    ));
    let stores = json["stores"].as_array().unwrap();
    let ids: Vec<&str> = stores.iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(ids, alt_stores::ALL.map(|id| id.code()));
    let one = |id: &str| stores.iter().find(|s| s["id"] == id).unwrap();
    assert_eq!(one("onestore")["installed"], false);
    assert_eq!(one("aurora")["installed"], true);
    assert_eq!(one("aurora")["version"], "4.8.4");
    assert_eq!(one("fdroid")["package"], "org.fdroid.fdroid");
    assert_eq!(one("microg")["package"], "com.google.android.gms");
    assert_eq!(one("microg")["homepage"], "https://microg.org/");
    for store in stores {
        assert!(store["blocked_by"].is_null(), "{store}");
        assert_eq!(store["restart_needed"], false, "{store}");
    }
}

#[test]
fn fr43_dsa_stores_shows_microg_apart_from_the_stores() {
    use dsa_host_core::alt_stores;
    let rows = dsa_cli::store_rows(
        &[],
        true,
        false,
        &alt_stores::PlayPackages::default(),
        &alt_stores::MicrogSystem::default(),
    );
    let json = dsa_cli::stores_json(&rows);
    let stores = json["stores"].as_array().unwrap();
    assert_eq!(stores[0]["id"], "microg");
    assert_eq!(stores[0]["role"], "foundation");
    assert!(stores[1..].iter().all(|store| store["role"] == "store"));
    // Two headings, with microG alone under the first.
    let text = dsa_cli::describe_stores(&rows);
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[0].starts_with("Replacement for Google services"),
        "{text}"
    );
    assert_eq!(lines[1], "  microG (microg): not installed");
    assert!(lines[2].starts_with("Alternative stores"), "{text}");
}

#[test]
fn fr43_microg_and_google_play_exclude_each_other() {
    use dsa_host_core::alt_stores;
    // Google Play installed: microG's row says so, with the reason, and the app stores do not.
    let rows = dsa_cli::store_rows(
        &[],
        true,
        true,
        &alt_stores::PlayPackages::default(),
        &alt_stores::MicrogSystem::default(),
    );
    let json = dsa_cli::stores_json(&rows);
    let stores = json["stores"].as_array().unwrap();
    assert_eq!(stores[0]["id"], "microg");
    assert_eq!(stores[0]["blocked_by"], "google_play");
    assert!(stores[0]["blocked_reason"]
        .as_str()
        .unwrap()
        .contains("Google Play is installed"));
    for store in &stores[1..] {
        assert!(store["blocked_by"].is_null(), "{store}");
    }
    let text = dsa_cli::describe_stores(&rows);
    assert!(
        text.contains("cannot be installed now: Google Play is installed"),
        "{text}"
    );
    // microG installed: Google Play's status says why it cannot be installed.
    let status = dsa_host_core::android_api::GappsStatus {
        package: None,
        guest: None,
        active: None,
        restart_needed: false,
        reinstall_needed: false,
        services_update_needed: false,
    };
    let json = dsa_cli::gapps_json(
        &status,
        Some(alt_stores::Block::Exclusion(
            alt_stores::Exclusion::MicrogInstalled,
        )),
    );
    assert_eq!(json["blocked_by"], "microg");
    assert!(json["blocked_reason"]
        .as_str()
        .unwrap()
        .contains("microG is installed"));
    assert!(dsa_cli::gapps_json(&status, None)["blocked_by"].is_null());
}

#[test]
fn fr43_dsa_stores_says_where_microg_stands_as_a_part_of_the_system() {
    use dsa_host_core::alt_stores::{self, MicrogSystem, PlayPackages};
    use dsa_host_core::apk::InstalledPackage;
    let signer: Vec<u8> = (0..32)
        .map(|i| {
            let hex = &alt_stores::MICROG_CERTIFICATE_SHA256[i * 2..i * 2 + 2];
            u8::from_str_radix(hex, 16).unwrap()
        })
        .collect();
    let has = PlayPackages {
        services: Some(InstalledPackage {
            version_code: 1,
            version_name: "0.3.18".into(),
            signer_sha256: vec![signer],
        }),
        store: None,
    };
    let system = |chosen: bool, active, restart_needed| MicrogSystem {
        chosen: chosen.then(|| "0.3.19".to_string()),
        active,
        restart_needed,
        updated_unix_ms: if chosen { 1_798_600_000_000 } else { 0 },
    };
    // Installed, waiting for a restart, and an app of the user's: what the settings apps read.
    for (play, microg, installed, waits, user_app, says) in [
        (
            &has,
            system(true, true, false),
            true,
            false,
            false,
            "installed, 0.3.18",
        ),
        (
            &PlayPackages::default(),
            system(true, false, true),
            true,
            true,
            false,
            "installed, 0.3.19; restart Android",
        ),
        (
            &has,
            system(false, true, true),
            false,
            true,
            false,
            "removed; restart Android",
        ),
        (
            &has,
            system(false, false, false),
            true,
            false,
            true,
            "keeps its data",
        ),
    ] {
        let rows = dsa_cli::store_rows(&[], true, false, play, &microg);
        let store = dsa_cli::stores_json(&rows)["stores"][0].clone();
        assert_eq!(store["id"], "microg");
        assert_eq!(store["installed"], installed, "{store}");
        assert_eq!(store["restart_needed"], waits, "{store}");
        assert_eq!(store["user_app"], user_app, "{store}");
        assert_eq!(store["updated_unix_ms"], microg.updated_unix_ms, "{store}");
        let text = dsa_cli::describe_stores(&rows);
        assert!(text.contains(says), "{text}");
        let dated = microg.updated_unix_ms > 0;
        assert_eq!(text.contains("last updated: "), dated, "{text}");
    }
}

#[test]
fn fr45_the_organization_lock_is_shown_before_the_microg_exclusion() {
    use dsa_host_core::alt_stores;
    // The policy forbids the alternative stores and microG while Google Play is installed:
    // every row, microG's included, names the organization, not Google Play.
    let rows = dsa_cli::store_rows(
        &[],
        false,
        true,
        &alt_stores::PlayPackages::default(),
        &alt_stores::MicrogSystem::default(),
    );
    let json = dsa_cli::stores_json(&rows);
    let stores = json["stores"].as_array().unwrap();
    assert_eq!(stores.len(), alt_stores::ALL.len());
    for store in stores {
        assert_eq!(store["blocked_by"], "organization", "{store}");
        assert!(store["blocked_reason"]
            .as_str()
            .unwrap()
            .contains("managed by your organization"));
    }
    let text = dsa_cli::describe_stores(&rows);
    assert!(!text.contains("Google Play is installed"), "{text}");
    // Google Play locked while microG is installed: the organization is named.
    let status = dsa_host_core::android_api::GappsStatus {
        package: None,
        guest: None,
        active: None,
        restart_needed: false,
        reinstall_needed: false,
        services_update_needed: false,
    };
    let json = dsa_cli::gapps_json(&status, Some(alt_stores::Block::OrganizationGooglePlay));
    assert_eq!(json["blocked_by"], "organization");
    assert!(json["blocked_reason"]
        .as_str()
        .unwrap()
        .contains("google-play"));
}

/// LiteGapps' file host, from memory: one x86_64 build for API level 36.
struct FakeLiteGapps(std::collections::HashMap<String, Vec<u8>>);

impl dsa_host_core::update::store::Fetch for FakeLiteGapps {
    fn fetch(&self, url: &str, out: &mut dyn std::io::Write) -> Result<u64, String> {
        let body = self.0.get(url).ok_or_else(|| format!("404 for {url}"))?;
        out.write_all(body).map_err(|e| e.to_string())?;
        Ok(body.len() as u64)
    }
}

fn gapps_service(listener: Box<dyn dsa_transport::local::LocalListener>) -> RunningService {
    use dsa_host_core::gapps::{listing, md5, package, Source};
    use dsa_host_core::host_api::{HostApiService, ServiceFacts};
    use dsa_host_core::settings::MemorySettings;
    let project = "https://litegapps.test/projects/litegapps";
    // The Android 16 build, and the Android 17 build Google Play services come from there.
    let mut served = std::collections::HashMap::new();
    for (sdk, android) in [(36, "16.0"), (37, "17.0")] {
        let path = format!(
            "/litegapps/x86_64/{sdk}/core/2026-10-01/\
             LiteGapps-core-x86_64-{android}-20261001-official.zip"
        );
        let zip = package::fixture::sample_for("x86_64", sdk);
        let mut digest = md5::Md5::new();
        digest.update(&zip);
        let feed = listing::fixture::feed(&[listing::fixture::item(
            &path,
            zip.len() as u64,
            &md5::hex(&digest.finish()),
        )]);
        served.insert(
            format!("{project}/rss?path=/litegapps/x86_64/{sdk}/core"),
            feed.into_bytes(),
        );
        served.insert(format!("{project}/files{path}/download"), zip);
    }
    let host = FakeLiteGapps(served);
    let work = std::env::temp_dir().join(format!("dsa-cli-gapps-{}", std::process::id()));
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_settings(Arc::new(MemorySettings::default()), ServiceFacts::default())
        .with_gapps(Source::new(Arc::new(host), work).with_project(project))
        .with_addon_disks(addon_disks());
    RunningService::start_service(listener, service)
}

#[test]
fn fr32_dsa_installs_reports_and_removes_google_play() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = gapps_service(listener);
    let none = json_of(&dsa(&endpoint, "gapps --json"));
    assert!(none["package"].is_null());
    assert_eq!(none["installed"], false);
    assert!(none["android"].is_null(), "Android is not running yet");
    assert_eq!(
        none["registration_url"],
        "https://www.google.com/android/uncertified/"
    );

    let installed = json_of(&dsa(&endpoint, "gapps install --json"));
    assert_eq!(installed["package"]["variant"], "core");
    assert_eq!(installed["package"]["version"], "20261001");
    assert_eq!(installed["package"]["android_version"], "16.0");
    assert_eq!(installed["package"]["arch"], "x86_64");
    // Both sources: Google Play services from the Android 17 build.
    assert_eq!(installed["package"]["services"]["android_version"], "17.0");
    assert_eq!(installed["package"]["services"]["sdk"], 37);
    assert_eq!(
        installed["package"]["services"]["services_version"],
        "26.26.34"
    );
    assert_eq!(
        installed["package"]["services"]["file"],
        "LiteGapps-core-x86_64-17.0-20261001-official.zip"
    );
    assert_eq!(installed["services_update_needed"], false);
    assert_eq!(installed["installed"], true);
    assert_eq!(installed["android"]["installed"], true);
    assert_eq!(installed["android"]["active"], false);
    assert_eq!(installed["restart_needed"], true);
    let text = stdout(&dsa(&endpoint, "gapps status"));
    assert!(
        text.contains("Google Play: LiteGapps core 20261001 for Android 16.0 (x86_64)"),
        "{text}"
    );
    assert!(
        text.contains(
            "Google Play services: 26.26.34 from LiteGapps core 20261001 for Android 17.0"
        ),
        "{text}"
    );
    // No package is kept once the image is made, and the status says so.
    assert!(
        text.contains("DSA keeps no downloaded package: each is deleted once the image is made"),
        "{text}"
    );
    assert!(text.contains("Restart Android"), "{text}");
    assert!(text.contains("google.com/android/uncertified"), "{text}");

    let removed = json_of(&dsa(&endpoint, "gapps remove --json"));
    assert!(removed["package"].is_null());
    assert_eq!(removed["android"]["installed"], false);
    assert_eq!(removed["restart_needed"], false);
}

#[test]
fn fr32_dsa_gapps_remove_works_while_android_is_stopped_and_starts_nothing() {
    // An Android that Google's apps keep from starting is exactly when they must go.
    use dsa_host_core::gapps::GappsPackage;
    use dsa_host_core::host_api::{HostApiService, ServiceFacts};
    use dsa_host_core::settings::MemorySettings;
    let ((listener, _, user), endpoint) = local_pair();
    let store = Arc::new(MemorySettings::default());
    // What 0.2.0 recorded, from an image this DSA no longer lays over.
    let old = GappsPackage {
        variant: "core".into(),
        version: "20261001".into(),
        android_version: "17.0".into(),
        sdk: 37,
        arch: "x86_64".into(),
        file: "LiteGapps-core-x86_64-17.0-20261001-official.zip".into(),
        source: "https://example.com/x.zip".into(),
        md5: "ea9945a6d63849fa9e51782edfe613a4".into(),
        image_format: 0,
        services: None,
        permissions: String::new(),
        updated_unix_ms: 0,
    };
    store.set_gapps(&user, Some(&old)).unwrap();
    let androids = Arc::new(FakeAndroids::default());
    let work = std::env::temp_dir().join(format!("dsa-cli-gapps-stopped-{}", std::process::id()));
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_settings(store.clone(), ServiceFacts::default())
        .with_gapps(dsa_host_core::gapps::Source::new(
            Arc::new(FakeLiteGapps(Default::default())),
            work,
        ));
    let _service = RunningService::start_service(listener, service);

    // Nothing is kept to make the image again from: the packages are downloaded again at
    // Android's next start, so the user need not install again yet.
    let status = json_of(&dsa(&endpoint, "gapps --json"));
    assert_eq!(status["reinstall_needed"], false);
    assert_eq!(status["package"]["image_format"], 0);
    let text = stdout(&dsa(&endpoint, "gapps status"));
    assert!(
        text.contains("DSA downloads the packages again and makes the image again"),
        "{text}"
    );
    assert!(!text.contains("Install Google Play again"), "{text}");
    assert!(!text.contains("Restart Android"), "{text}");

    let removed = json_of(&dsa(&endpoint, "gapps remove --json"));
    assert!(removed["package"].is_null());
    assert!(removed["android"].is_null(), "Android was not started");
    assert_eq!(removed["reinstall_needed"], false);
    assert_eq!(store.gapps(&user).unwrap(), None);
    let state = json_of(&dsa(&endpoint, "status --json"));
    assert_eq!(state["state"], "Stopped", "{state}");
    let text = stdout(&dsa(&endpoint, "gapps remove"));
    assert!(text.contains("from its next start"), "{text}");
}

#[test]
fn fr15_dsa_settings_chooses_whether_to_take_prereleases() {
    use dsa_cli::Change;
    let parse = |line: &str| {
        dsa_cli::parse(&line.split(' ').map(str::to_string).collect::<Vec<_>>())
            .unwrap()
            .change
    };
    assert_eq!(
        parse("settings set prerelease-updates on"),
        Some(Change::PrereleaseUpdates(true))
    );
    assert_eq!(
        parse("settings set prerelease-updates off"),
        Some(Change::PrereleaseUpdates(false))
    );
    assert!(dsa_cli::parse(
        &"settings set prerelease-updates later"
            .split(' ')
            .map(str::to_string)
            .collect::<Vec<_>>()
    )
    .is_err());

    use dsa_host_core::android_api::SettingsReport;
    use dsa_host_core::host_api::ServiceFacts;
    let report = |prereleases: bool, available: bool| SettingsReport {
        install: Default::default(),
        settings: dsa_host_core::settings::Settings {
            prerelease_updates: prereleases,
            ..Default::default()
        },
        facts: ServiceFacts {
            version: "0.1.10".into(),
            program_updates_available: available,
            update_channel_available: available,
            ..Default::default()
        },
        network: None,
        adb_auto_connect_state: Default::default(),
        touch_gestures: Default::default(),
        graphics: Default::default(),
        adb_shell_root: String::new(),
        root_approval: String::new(),
        root_approver_unrecorded: false,
        folder_states: Vec::new(),
        imported_certificates: Vec::new(),
    };
    let channel_line = |report: &SettingsReport| {
        dsa_cli::describe_settings(report)
            .lines()
            .find(|line| line.starts_with("Update channel:"))
            .expect("an update channel line")
            .to_string()
    };
    let line = channel_line(&report(true, true));
    assert!(line.contains("pre-release"), "{line}");
    let line = channel_line(&report(false, true));
    assert!(line.starts_with("Update channel: stable"), "{line}");
    let line = channel_line(&report(false, false));
    assert!(line.contains("does not update DSA"), "{line}");
    let json = dsa_cli::settings_json(&report(true, true));
    assert_eq!(json["prerelease_updates"], true);
    assert_eq!(json["update_channel_available"], true);
}

#[test]
fn fr35_the_settings_apps_read_root_elevation_and_each_apps_level() {
    use dsa_host_core::android_api::SettingsReport;
    use dsa_host_core::host_api::ServiceFacts;
    let report = SettingsReport {
        install: Default::default(),
        settings: dsa_host_core::settings::Settings::default()
            .with_android(|android| android.root_elevation = true),
        facts: ServiceFacts::default(),
        network: None,
        adb_auto_connect_state: Default::default(),
        touch_gestures: Default::default(),
        graphics: Default::default(),
        adb_shell_root: String::new(),
        root_approval: String::new(),
        root_approver_unrecorded: false,
        folder_states: Vec::new(),
        imported_certificates: Vec::new(),
    };
    assert_eq!(dsa_cli::settings_json(&report)["root_elevation"], true);
    let line = dsa_cli::describe_settings(&report)
        .lines()
        .find(|line| line.starts_with("Root elevation:"))
        .expect("a root elevation line")
        .to_string();
    assert!(line.contains("on"), "{line}");
    assert!(line.contains("next start of Android"), "{line}");

    for level in ["off", "ask", "remember", "unavailable"] {
        let app = dsa_host_core::tasks::AppInfo {
            package_name: "com.example.backup".into(),
            root: level.into(),
            ..Default::default()
        };
        assert_eq!(dsa_cli::app_json(&app, false)["root"], level);
        let described = dsa_cli::describe_app(&app);
        let root = described
            .lines()
            .find(|line| line.starts_with("Root: "))
            .expect("a root line");
        assert!(root.starts_with(&format!("Root: {level}")), "{root}");
    }
}

#[test]
fn fr35_dsa_settings_says_when_polkit_does_not_record_the_approver() {
    use dsa_host_core::android_api::SettingsReport;
    use dsa_host_core::root_approval::ui_text::POLKIT_INFO_COMMAND;
    let report = |unrecorded: bool| SettingsReport {
        install: Default::default(),
        settings: dsa_host_core::settings::Settings::default(),
        facts: Default::default(),
        network: None,
        adb_auto_connect_state: Default::default(),
        touch_gestures: Default::default(),
        graphics: Default::default(),
        adb_shell_root: String::new(),
        root_approval: "admin".into(),
        root_approver_unrecorded: unrecorded,
        folder_states: Vec::new(),
        imported_certificates: Vec::new(),
    };
    // The notice comes right under the root approval line, with the command that turns the
    // record on.
    let text = dsa_cli::describe_settings(&report(true));
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|line| line.starts_with("Root approval:"))
        .expect("a root approval line");
    assert!(lines[at + 1].contains("polkit"), "{text}");
    assert!(lines[at + 1].contains(POLKIT_INFO_COMMAND), "{text}");
    assert_eq!(
        dsa_cli::settings_json(&report(true))["root_approver_unrecorded"],
        true
    );
    // A polkit that records it, and every other host, says nothing about it.
    let text = dsa_cli::describe_settings(&report(false));
    assert!(!text.contains(POLKIT_INFO_COMMAND), "{text}");
    assert_eq!(
        dsa_cli::settings_json(&report(false))["root_approver_unrecorded"],
        false
    );
}

#[test]
fn fr35_dsa_settings_names_the_approval_mode_in_one_plain_sentence() {
    use dsa_host_core::android_api::SettingsReport;
    for mode in ["admin", "owner"] {
        let report = SettingsReport {
            install: Default::default(),
            settings: dsa_host_core::settings::Settings::default(),
            facts: Default::default(),
            network: None,
            adb_auto_connect_state: Default::default(),
            touch_gestures: Default::default(),
            graphics: Default::default(),
            adb_shell_root: String::new(),
            root_approval: mode.into(),
            root_approver_unrecorded: false,
            folder_states: Vec::new(),
            imported_certificates: Vec::new(),
        };
        let text = dsa_cli::describe_settings(&report);
        let line = text
            .lines()
            .find(|line| line.starts_with("Root approval:"))
            .expect("a root approval line");
        assert!(line.contains(mode), "{line}");
        assert!(!line.contains("  "), "a run of spaces in: {line}");
    }
}

#[test]
fn fr45_dsa_settings_sets_the_install_policy_and_refuses_what_the_organization_manages() {
    use dsa_cli::Change;
    use dsa_host_core::android_policy::AndroidPolicy;
    use dsa_host_core::host_api::{HostApiService, ServiceFacts};
    use dsa_host_core::install_policy::Mode;
    use dsa_host_core::org_policy::{ManagedSettings, OrganizationPolicy};
    use dsa_host_core::settings::MemorySettings;
    assert_eq!(
        parse(&args("settings set install-policy no-sideload"))
            .unwrap()
            .change,
        Some(Change::InstallPolicy(Mode::NoSideload))
    );
    assert!(parse(&args("settings set install-policy closed")).is_err());
    assert!(parse(&args("settings set install-allowlist-add nothex")).is_err());

    let policy = OrganizationPolicy::fixed(
        AndroidPolicy {
            developer_mode: Some(false),
            ..AndroidPolicy::default()
        }
        .to_policy(),
    );
    let store = Arc::new(ManagedSettings::new(
        Arc::new(MemorySettings::default()),
        policy.clone(),
    ));
    let ((listener, _, _), endpoint) = local_pair();
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<dsa_host_core::android_api::conformance::FakeAndroid>()
        .with_settings(store, ServiceFacts::default())
        .with_organization_policy(policy);
    let _service = RunningService::start_service(listener, service);

    let shown = json_of(&dsa(&endpoint, "settings --json"));
    assert_eq!(shown["install_policy"], "open");
    assert_eq!(shown["managed"][0], "developer-mode");
    assert_eq!(shown["alternative_stores_allowed"], true);
    // Tightening needs no approval.
    let tightened = json_of(&dsa(
        &endpoint,
        "settings set install-policy no-sideload --json",
    ));
    assert_eq!(tightened["install_policy"], "no-sideload");
    let entry = format!("{} com.example.notes", "ab".repeat(32));
    // Removing what is not there says so.
    let missing = dsa_words(
        &endpoint,
        &["settings", "set", "install-allowlist-remove", &entry],
    );
    assert!(!missing.status.success());
    // A managed setting is refused with why.
    let refused = dsa(&endpoint, "settings set developer-mode on");
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("managed by your organization"),
        "{}",
        stderr(&refused)
    );
    let text = stdout(&dsa(&endpoint, "settings"));
    assert!(text.contains("Install policy: no-sideload"), "{text}");
    assert!(
        text.contains("Developer mode: off (adb port 58526) [managed by your organization]"),
        "{text}"
    );
}

#[test]
fn fr29_dsa_files_says_whether_winfsp_is_installed_without_the_service() {
    let asked = dsa_cli::parse(&args("files winfsp --json")).unwrap();
    assert_eq!(asked.command, Cmd::FilesWinFsp);
    let install = dsa_cli::parse(&args("files install-winfsp")).unwrap();
    assert_eq!(install.command, Cmd::FilesInstallWinFsp);
    // Answered here: the service is never reached.
    let mut nothing = dsa_cli::connector(Some("dsa-no-such-endpoint")).unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&dsa_cli::run_with_starter(&asked, &mut *nothing, None).unwrap())
            .unwrap();
    assert_eq!(json["needed"], cfg!(windows));
    assert!(json["installed"].is_boolean());
    assert!(dsa_cli::USAGE.contains("files [open | winfsp | install-winfsp]"));
}

/// Runs `dsa` with `line` against the service at `endpoint`, for the commands that take every
/// word as the guest's and so have no option for the endpoint.
fn dsa_at(endpoint: &str, line: &str, input: &[u8]) -> Output {
    use std::io::Write;
    use std::process::Stdio;
    let variable = if cfg!(windows) {
        "DSA_PIPE"
    } else {
        "DSA_SOCKET"
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_dsa"))
        .args(args(line))
        .env(variable, endpoint)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("running dsa");
    // A command that has ended reads none of it.
    let _ = child.stdin.take().unwrap().write_all(input);
    child.wait_with_output().unwrap()
}

#[test]
fn fr46_dsa_shell_ends_with_the_commands_exit_code_and_works_in_a_pipeline() {
    let ((listener, _, user), endpoint) = local_pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());

    let failing = dsa_at(&endpoint, "shell -- false", b"");
    assert_eq!(failing.status.code(), Some(1), "{}", stderr(&failing));
    // Bytes pass unchanged, and what the command says as an error stays apart.
    let piped = dsa_at(&endpoint, "shell -- cat", b"\x00\xff\r\n");
    assert_eq!(piped.status.code(), Some(0), "{}", stderr(&piped));
    assert_eq!(piped.stdout, b"\x00\xff\r\n");
    assert_eq!(piped.stderr, b"read");
    let opened = androids.of(&user).unwrap();
    assert!(
        opened.shells_opened.lock().unwrap().iter().all(|s| !s.pty),
        "a pipe is no terminal"
    );
}

#[test]
fn fr46_dsa_path_gives_no_path_for_a_folder_whose_sharing_is_off() {
    let ((listener, _, _), endpoint) = local_pair();
    let _service = settings_service(listener);
    let shared = "path -w /sdcard/Host/Documents/a.txt";

    let set = dsa(&endpoint, "settings set file-sharing off");
    assert!(set.status.success(), "{}", stderr(&set));
    let off = dsa_at(&endpoint, shared, b"");
    assert_eq!(off.status.code(), Some(1));
    assert!(stderr(&off).contains("sharing is off"), "{}", stderr(&off));
    assert!(off.stdout.is_empty());
}
