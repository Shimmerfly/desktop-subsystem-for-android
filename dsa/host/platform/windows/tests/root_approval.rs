//! Acceptance tests for the Windows administrator approval of an Android app's su call, with
//! the in-memory local transport standing in for the approval pipe and a fake standing in for
//! the app's window program, so no real UAC prompt is shown.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::root_approval::{Account, ApprovalRequest, Approver, PromptAnswer, Purpose};
use dsa_host_core::tasks::AppInfo;
use dsa_host_core::ui_text::root_approval::AskedWords;
use dsa_host_windows::root_approval::{
    admin_approval, answer_of_exit, approval_arguments, exit, helper_mode, is_pipe_name,
    owner_arguments, owner_pipe_sddl, pipe_name, prompt_program, screen_reader_of_exit, uac_on,
    wait_for_answer, wait_for_delivery, Delivered, HelperMode, PromptProcess, APPROVAL_ARGUMENT,
    APPROVED_ARGUMENT, NO_DIALOG, RECEIVED, SCREEN_READER_ARGUMENT, SHARED_PROGRAM_KEY,
    SHELL_PROGRAM_KEY, SYSTEM_PROGRAM_KEY,
};
use dsa_host_windows::ui_language::UiLanguage;
use dsa_transport::local::{self, Peer};
use dsa_transport::TransportError;

/// A window program that ends with `code` after `after`, or runs until it is ended.
struct FakeProgram {
    started: Instant,
    ends: Option<(Duration, u32)>,
    ended: Arc<AtomicBool>,
}

impl FakeProgram {
    fn ending(after: Duration, code: u32) -> FakeProgram {
        FakeProgram {
            started: Instant::now(),
            ends: Some((after, code)),
            ended: Arc::default(),
        }
    }

    fn running() -> FakeProgram {
        FakeProgram {
            started: Instant::now(),
            ends: None,
            ended: Arc::default(),
        }
    }
}

impl PromptProcess for FakeProgram {
    fn exit_code(&mut self) -> Option<u32> {
        if self.ended.load(Ordering::Relaxed) {
            return Some(exit::FAILED);
        }
        self.ends
            .filter(|(after, _)| self.started.elapsed() >= *after)
            .map(|(_, code)| code)
    }

    fn end(&mut self) {
        self.ended.store(true, Ordering::Relaxed);
    }

    /// Ends the wait when the program would end, as the system tells of a real one's end.
    fn close_on_exit(&mut self, closer: dsa_transport::Closer) -> Result<(), String> {
        if let Some((after, _)) = self.ends {
            let left = after.saturating_sub(self.started.elapsed());
            thread::spawn(move || {
                thread::sleep(left);
                closer.close();
            });
        }
        Ok(())
    }
}

fn secret() -> String {
    pipe_name(&[0xab; 16])
}

fn administrator() -> Peer {
    Peer {
        user: "S-1-5-21-1-2-3-500".into(),
        administrator: true,
    }
}

#[test]
fn fr35_an_elevated_administrators_answer_approves() {
    let (mut listener, connector) = local::pair();
    let pipe = secret();
    let answer = {
        let pipe = pipe.clone();
        let mut connector = connector.clone();
        thread::spawn(move || {
            let mut elevated = connector.connect_as(administrator()).unwrap();
            elevated.send(pipe.as_bytes()).unwrap();
            elevated.recv(Some(Duration::from_secs(5))).unwrap()
        })
    };
    let mut program = FakeProgram::running();
    let got = wait_for_answer(
        &mut listener,
        pipe.as_bytes(),
        &mut program,
        Duration::from_secs(5),
    );
    assert_eq!(got, PromptAnswer::Approved);
    // The elevated copy is told the approval arrived.
    assert_eq!(answer.join().unwrap(), RECEIVED);
    drop(connector);
}

#[test]
fn fr35_an_answer_without_administrator_rights_does_not_approve() {
    let (mut listener, mut connector) = local::pair();
    let pipe = secret();
    // An unelevated process of the user, and an administrator that does not know the pipe's
    // name, both try.
    let mut unelevated = connector
        .connect_as(Peer {
            user: "S-1-5-21-1-2-3-1001".into(),
            administrator: false,
        })
        .unwrap();
    unelevated.send(pipe.as_bytes()).unwrap();
    let mut guesser = connector.connect_as(administrator()).unwrap();
    guesser.send(b"dsa-root-approval-00").unwrap();
    let mut program = FakeProgram::running();
    let got = wait_for_answer(
        &mut listener,
        pipe.as_bytes(),
        &mut program,
        Duration::from_millis(600),
    );
    assert_eq!(got, PromptAnswer::TimedOut);
}

#[test]
fn fr35_a_cancelled_uac_prompt_is_refused() {
    let (mut listener, _connector) = local::pair();
    let mut program = FakeProgram::ending(Duration::from_millis(50), exit::REFUSED);
    let started = Instant::now();
    let got = wait_for_answer(
        &mut listener,
        secret().as_bytes(),
        &mut program,
        Duration::from_secs(10),
    );
    assert_eq!(got, PromptAnswer::Denied);
    // The refusal comes as soon as the prompt closes, not at the limit.
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn fr35_a_standard_user_with_uac_off_is_refused() {
    let (mut listener, _connector) = local::pair();
    let mut program = FakeProgram::ending(Duration::ZERO, exit::NOT_ADMINISTRATOR);
    let got = wait_for_answer(
        &mut listener,
        secret().as_bytes(),
        &mut program,
        Duration::from_secs(10),
    );
    assert_eq!(got, PromptAnswer::NotAdministrator);
}

#[test]
fn fr35_an_unanswered_prompt_times_out_and_is_ended() {
    let (mut listener, _connector) = local::pair();
    let mut program = FakeProgram::running();
    let ended = Arc::clone(&program.ended);
    let started = Instant::now();
    let got = wait_for_answer(
        &mut listener,
        secret().as_bytes(),
        &mut program,
        Duration::from_millis(400),
    );
    assert_eq!(got, PromptAnswer::TimedOut);
    assert!(started.elapsed() >= Duration::from_millis(400));
    assert!(ended.load(Ordering::Relaxed), "the program was ended");
}

#[test]
fn fr35_a_program_that_ends_without_an_approval_never_approves() {
    // Only the pipe approves: an exit code, even the one the elevated copy ends with after
    // delivering, does not.
    for code in [
        exit::APPROVED,
        exit::FAILED,
        exit::NOT_DELIVERED,
        exit::ELEVATION_FAILED,
        exit::BAD_ARGUMENTS,
        77,
    ] {
        assert!(
            matches!(answer_of_exit(code), PromptAnswer::Unavailable(_)),
            "code {code}"
        );
    }
    assert_eq!(answer_of_exit(exit::REFUSED), PromptAnswer::Denied);
    assert_eq!(
        answer_of_exit(exit::NOT_ADMINISTRATOR),
        PromptAnswer::NotAdministrator
    );
}

#[test]
fn fr35_the_window_program_reads_what_the_service_asks() {
    let pipe = secret();
    assert!(is_pipe_name(&pipe));
    let words = AskedWords {
        label: "Backup \"Pro\"".into(),
        detail: "com.example.backup".into(),
        command: "sh -c 'echo hi'".into(),
        language: UiLanguage::Korean,
        seconds: 55,
    };
    let line = approval_arguments(&pipe, &words);
    let args: Vec<String> = line.split(' ').map(str::to_string).collect();
    assert_eq!(
        helper_mode(&args),
        Some(HelperMode::Ask {
            pipe: pipe.clone(),
            words: words.clone(),
        })
    );
    // An empty line still leaves every other flag its value.
    let bare = AskedWords {
        detail: String::new(),
        language: UiLanguage::English,
        ..words.clone()
    };
    let args: Vec<String> = approval_arguments(&pipe, &bare)
        .split(' ')
        .map(str::to_string)
        .collect();
    assert_eq!(
        helper_mode(&args),
        Some(HelperMode::Ask {
            pipe: pipe.clone(),
            words: bare,
        })
    );
    // Every language reaches the program as it was asked in.
    for language in UiLanguage::ALL {
        let asked = AskedWords {
            language,
            ..words.clone()
        };
        let args: Vec<String> = approval_arguments(&pipe, &asked)
            .split(' ')
            .map(str::to_string)
            .collect();
        let Some(HelperMode::Ask { words: read, .. }) = helper_mode(&args) else {
            panic!("the program was not asked to approve in {language:?}");
        };
        assert_eq!(read.language, language);
    }
    let elevated = vec![APPROVED_ARGUMENT.to_string(), pipe.clone()];
    assert_eq!(
        helper_mode(&elevated),
        Some(HelperMode::Deliver { pipe: pipe.clone() })
    );
    // A pipe that is not an approval pipe is refused, so nothing else can be dialled.
    let bad = vec![APPROVAL_ARGUMENT.to_string(), r"..\other-pipe".to_string()];
    assert_eq!(helper_mode(&bad), Some(HelperMode::Invalid));
    assert!(!is_pipe_name("dsa-root-approval-"));
    assert!(!is_pipe_name("dsa-root-approval-AB"));
    // A window host started for its app asks for nothing.
    assert_eq!(
        helper_mode(&["--package".into(), "com.example".into()]),
        None
    );
}

fn su_from(package: &str, uid: u32, label: &str, icon: &[u8]) -> ApprovalRequest {
    ApprovalRequest {
        request_id: 1,
        app: AppInfo {
            package_name: package.into(),
            label: label.into(),
            icon_png: icon.to_vec(),
            ..Default::default()
        },
        uid,
        command: vec!["id".into()],
        interactive: false,
        purpose: Purpose::Run,
        shared_apps: Vec::new(),
        language: "ko-KR".into(),
    }
}

#[test]
fn fr35_the_root_prompt_names_an_app_by_its_label_and_icon() {
    let icon = [0x89, b'P', b'N', b'G', 7];
    let request = su_from("com.example.backup", 10_200, "백업", &icon);
    // The app's own window program: its label is the name UAC shows, its icon the icon.
    let (folder, app) = prompt_program(&request);
    assert_eq!(folder, "com.example.backup");
    assert_eq!(app.label, "백업");
    assert_eq!(app.icon_png, icon);
}

#[test]
fn fr35_the_root_prompt_names_the_adb_shell_as_the_adb_shell() {
    let request = su_from("com.android.shell", 2000, "Shell", &[]);
    let (folder, app) = prompt_program(&request);
    // A program of its own, never the folder of an Android package.
    assert_eq!(folder, SHELL_PROGRAM_KEY);
    assert_eq!(app.package_name, SHELL_PROGRAM_KEY);
    assert_eq!(app.label, "adb 셸");
    // A generic terminal icon the host draws, in place of DSA's own.
    assert_eq!(&app.icon_png[1..4], b"PNG");
    let words = AskedWords::of(&request);
    assert_eq!(words.detail, "com.android.shell (uid 2000)");

    let mut english = request.clone();
    english.language = "en-US".into();
    assert_eq!(prompt_program(&english).1.label, "adb shell");

    let system = su_from("android", 1000, "Android System", &[]);
    let (folder, app) = prompt_program(&system);
    assert_eq!(folder, SYSTEM_PROGRAM_KEY);
    assert_eq!(app.label, "Android 시스템");
    assert_ne!(app.icon_png, prompt_program(&request).1.icon_png);
}

#[test]
fn fr35_the_root_prompt_names_a_shared_user_id_by_its_apps() {
    let icon = [0x89, b'P', b'N', b'G', 3];
    let mut request = su_from("com.shared.one, com.shared.two", 10_150, "", &[]);
    request.shared_apps = vec![
        AppInfo {
            package_name: "com.shared.one".into(),
            label: "하나".into(),
            ..Default::default()
        },
        AppInfo {
            package_name: "com.shared.two".into(),
            label: "둘".into(),
            icon_png: icon.to_vec(),
            ..Default::default()
        },
    ];
    let (folder, app) = prompt_program(&request);
    assert_eq!(folder, SHARED_PROGRAM_KEY);
    assert_eq!(app.label, "하나, 둘");
    assert_eq!(app.icon_png, icon);
}

#[test]
fn fr18_the_window_program_answers_whether_a_screen_reader_runs() {
    // The service asks the window program in the user's session, and reads the answer from
    // its exit code.
    assert_eq!(
        helper_mode(&[SCREEN_READER_ARGUMENT.to_string()]),
        Some(HelperMode::ScreenReader)
    );
    assert!(screen_reader_of_exit(exit::SCREEN_READER_RUNNING));
    assert!(!screen_reader_of_exit(exit::NO_SCREEN_READER));
    // A program that failed, or one too old to know the question, says no: the prompt keeps
    // its usual time rather than not opening.
    for code in [exit::FAILED, exit::BAD_ARGUMENTS, exit::APPROVED, 77] {
        assert!(!screen_reader_of_exit(code), "code {code}");
    }
    // The answers are not taken for an approval's.
    assert!(matches!(
        answer_of_exit(exit::SCREEN_READER_RUNNING),
        PromptAnswer::Unavailable(_)
    ));
}

#[test]
fn fr18_the_time_the_prompt_has_reaches_the_window_program() {
    let request = su_from("com.example.backup", 10_200, "Backup", &[]);
    let mut english = request.clone();
    english.language = "en-US".into();
    // The time the prompt has goes to the program, longer while a screen reader runs.
    let words = AskedWords::of(&english).within(Duration::from_secs(300));
    assert_eq!(words.seconds, 300);
    let args: Vec<String> = approval_arguments(&secret(), &words)
        .split(' ')
        .map(str::to_string)
        .collect();
    let Some(HelperMode::Ask { words: read, .. }) = helper_mode(&args) else {
        panic!("the program was not asked to approve");
    };
    assert_eq!(read.seconds, 300);
}

/// The account Android belongs to, in the tests below.
const SESSION_USER: &str = "S-1-5-21-1-2-3-1001";

fn named(sid: &str) -> String {
    match sid {
        SESSION_USER => "PC\\ann".into(),
        _ => "PC\\admin".into(),
    }
}

/// Delivers `said` on the pipe as `peer`, and returns what the service read within `limit`.
///
/// The client speaks before the service looks, as a pipe keeps what a client wrote until it is
/// read. The order is then fixed: no client thread races the service, which may turn a client
/// away before it would have spoken. The client hears [`RECEIVED`] exactly when the service
/// took the delivery, and otherwise finds the pipe closed.
fn delivered_as(peer: Peer, said: Vec<u8>, limit: Duration) -> Result<Delivered, PromptAnswer> {
    let (mut listener, mut connector) = local::pair();
    let pipe = secret();
    let mut client = connector.connect_as(peer).unwrap();
    client.send(&said).unwrap();
    let mut program = FakeProgram::running();
    let got = wait_for_delivery(
        &mut listener,
        pipe.as_bytes(),
        &mut program,
        limit,
        &|peer| peer.administrator,
    );
    // The service has answered or closed the pipe by the time it returns.
    let heard = client.recv(Some(Duration::ZERO));
    if got.is_ok() {
        assert_eq!(
            heard.as_deref(),
            Ok(RECEIVED),
            "the client is told it arrived"
        );
    } else {
        assert_eq!(
            heard,
            Err(TransportError::Closed),
            "the client is turned away"
        );
    }
    got
}

#[test]
fn fr35_a_client_without_administrator_rights_is_turned_away_unread() {
    // The service closes the pipe of a client Windows does not call an administrator without
    // reading it, whenever that client speaks. One that writes only afterwards finds the pipe
    // closed, and nothing it could have said approves.
    let pipe = secret();
    let (mut listener, mut connector) = local::pair();
    let mut late = connector
        .connect_as(Peer {
            user: SESSION_USER.into(),
            administrator: false,
        })
        .unwrap();
    let mut program = FakeProgram::running();
    let got = wait_for_delivery(
        &mut listener,
        pipe.as_bytes(),
        &mut program,
        Duration::from_millis(400),
        &|peer| peer.administrator,
    );
    assert_eq!(got, Err(PromptAnswer::TimedOut));
    assert_eq!(
        late.send(&[pipe.as_bytes(), NO_DIALOG].concat()),
        Err(TransportError::Closed)
    );
    assert_eq!(late.recv(Some(Duration::ZERO)), Err(TransportError::Closed));
}

#[test]
fn fr35_the_elevated_tokens_account_decides_whether_the_owner_is_checked() {
    let pipe = secret();
    // The session user elevated their own token (a consent click): one dialog.
    let own = delivered_as(
        Peer {
            user: SESSION_USER.into(),
            administrator: true,
        },
        pipe.as_bytes().to_vec(),
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(own.sid, SESSION_USER);
    let approval = admin_approval(&own, SESSION_USER, &named);
    assert!(!approval.needs_owner_check());
    assert_eq!(
        approval.approver,
        Approver::Account(Account::new(SESSION_USER, "PC\\ann"))
    );

    // Another administrator's credentials: the elevated token is theirs, so the owner check
    // follows, and both accounts are named.
    let other = delivered_as(
        administrator(),
        pipe.as_bytes().to_vec(),
        Duration::from_secs(5),
    )
    .unwrap();
    let approval = admin_approval(&other, SESSION_USER, &named);
    assert!(approval.needs_owner_check());
    assert_eq!(approval.approver_shown(), "PC\\admin (S-1-5-21-1-2-3-500)");
    assert_eq!(approval.owner, Account::new(SESSION_USER, "PC\\ann"));
}

#[test]
fn fr35_with_uac_off_the_approval_says_no_dialog_was_shown() {
    let pipe = secret();
    let said: Vec<u8> = [pipe.as_bytes(), NO_DIALOG].concat();
    let delivered = delivered_as(
        Peer {
            user: SESSION_USER.into(),
            administrator: true,
        },
        said,
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(delivered.no_dialog);
    let approval = admin_approval(&delivered, SESSION_USER, &named);
    assert_eq!(approval.approver, Approver::NoDialog);
    // No dialog means the owner check is the one check.
    assert!(approval.needs_owner_check());
    // Without administrator rights, saying it approves nothing: the wait runs to its limit.
    let refused = delivered_as(
        Peer {
            user: SESSION_USER.into(),
            administrator: false,
        },
        [pipe.as_bytes(), NO_DIALOG].concat(),
        Duration::from_millis(400),
    );
    assert_eq!(refused, Err(PromptAnswer::TimedOut));
}

#[test]
fn fr35_the_uac_policy_is_read_from_its_value() {
    assert!(!uac_on(Some(0)));
    assert!(uac_on(Some(1)));
    // Unreadable: on, as Windows has it by default.
    assert!(uac_on(None));
}

#[test]
fn fr35_the_owner_check_answers_only_as_the_session_user() {
    assert_eq!(
        owner_pipe_sddl(SESSION_USER),
        format!("D:P(A;;GA;;;SY)(A;;GA;;;{SESSION_USER})")
    );
    let pipe = secret();
    let words = AskedWords {
        label: "Backup".into(),
        detail: "com.example.backup".into(),
        command: "id".into(),
        language: UiLanguage::Korean,
        seconds: 55,
    };
    let args: Vec<String> = owner_arguments(&pipe, &words)
        .split(' ')
        .map(str::to_string)
        .collect();
    assert_eq!(
        helper_mode(&args),
        Some(HelperMode::Owner {
            pipe: pipe.clone(),
            words,
        })
    );
    // An administrator, or another account, cannot pass the owner's check for them.
    let (mut listener, mut connector) = local::pair();
    let mut stranger = connector.connect_as(administrator()).unwrap();
    stranger.send(pipe.as_bytes()).unwrap();
    let mut program = FakeProgram::running();
    let got = wait_for_delivery(
        &mut listener,
        pipe.as_bytes(),
        &mut program,
        Duration::from_millis(400),
        &|peer| peer.user == SESSION_USER,
    );
    assert_eq!(got, Err(PromptAnswer::TimedOut));
    // Neither Hello nor the credential prompt could be shown: the check fails, it does not
    // pass.
    assert!(matches!(
        answer_of_exit(exit::OWNER_CHECK_UNAVAILABLE),
        PromptAnswer::Unavailable(_)
    ));
    assert_eq!(answer_of_exit(exit::REFUSED), PromptAnswer::Denied);
}

/// A platform whose administrator approval is the one the test gives and whose owner check
/// passes, remembering which of the two it showed.
struct OnePlatform {
    admin: std::sync::Mutex<Option<PromptAnswer>>,
    shown: std::sync::Mutex<Vec<&'static str>>,
}

impl dsa_host_core::root_approval::ApprovalPrompt for OnePlatform {
    fn ask(&self, _request: &ApprovalRequest, _timeout: Duration) -> PromptAnswer {
        self.shown.lock().unwrap().push("admin");
        self.admin
            .lock()
            .unwrap()
            .take()
            .unwrap_or(PromptAnswer::Denied)
    }

    fn check_owner(&self, _request: &ApprovalRequest, _timeout: Duration) -> PromptAnswer {
        self.shown.lock().unwrap().push("owner");
        PromptAnswer::Approved
    }
}

/// What the core asks after the approval `answer`, for one su call of an app at the ask level.
fn asked_after(answer: PromptAnswer) -> Vec<&'static str> {
    use dsa_host_core::root_approval::RootApproval;
    use dsa_host_core::settings::{MachineSettings, MemorySettings, SettingsStore};
    let store = Arc::new(MemorySettings::default());
    store
        .set_machine(MachineSettings {
            root_elevation: true,
            ..Default::default()
        })
        .unwrap();
    store
        .set_root_app(SESSION_USER, "com.example.backup", "ask")
        .unwrap();
    let platform = Arc::new(OnePlatform {
        admin: std::sync::Mutex::new(Some(answer)),
        shown: std::sync::Mutex::new(Vec::new()),
    });
    let approval = RootApproval::new(
        SESSION_USER,
        store as Arc<dyn SettingsStore>,
        Arc::clone(&platform) as Arc<dyn dsa_host_core::root_approval::ApprovalPrompt>,
        Arc::new(|_: &str| {}),
    )
    .with_timeout(Duration::from_secs(5));
    let decision = approval.decide(
        &dsa_protocol::control::SuRequest {
            request_id: 1,
            package: "com.example.backup".into(),
            uid: 10_123,
            command: vec!["id".into()],
            interactive: false,
        },
        None,
    );
    assert!(decision.approved, "{}", decision.reason);
    let shown = platform.shown.lock().unwrap().clone();
    shown
}

#[test]
fn fr35_silent_elevation_asks_the_owner_check() {
    use dsa_host_windows::root_approval::{
        admin_approval_with, elevates_without_dialog, silent_elevation,
    };
    // `ConsentPromptBehaviorAdmin` 0 elevates an administrator without any dialog; every other
    // value, and one that cannot be read, shows one.
    assert!(silent_elevation(Some(0)));
    for shown in [Some(1), Some(2), Some(3), Some(4), Some(5), None] {
        assert!(!silent_elevation(shown), "{shown:?}");
    }
    assert!(elevates_without_dialog(Some(1), Some(0)));
    assert!(elevates_without_dialog(Some(0), Some(5)));
    assert!(!elevates_without_dialog(Some(1), Some(5)));
    assert!(!elevates_without_dialog(None, None));

    // An administrator's own request, elevated silently: no dialog was shown, so the owner
    // check is the one check.
    let pipe = secret();
    let own = delivered_as(
        Peer {
            user: SESSION_USER.into(),
            administrator: true,
        },
        pipe.as_bytes().to_vec(),
        Duration::from_secs(5),
    )
    .unwrap();
    let silent = admin_approval_with(
        &own,
        SESSION_USER,
        elevates_without_dialog(Some(1), Some(0)),
        &named,
    );
    assert_eq!(silent.approver, Approver::NoDialog);
    assert!(silent.needs_owner_check());
    assert_eq!(
        asked_after(PromptAnswer::ApprovedBy(silent)),
        vec!["admin", "owner"]
    );

    // The same request where UAC asks (the default, 5): the consent click was the one dialog.
    let asked = admin_approval_with(
        &own,
        SESSION_USER,
        elevates_without_dialog(Some(1), Some(5)),
        &named,
    );
    assert_eq!(
        asked.approver,
        Approver::Account(Account::new(SESSION_USER, "PC\\ann"))
    );
    assert_eq!(asked_after(PromptAnswer::ApprovedBy(asked)), vec!["admin"]);

    // Another administrator's password typed for a standard user went through a dialog of its
    // own, so it stays that account's, and the owner check follows as it always does.
    let other = delivered_as(
        administrator(),
        pipe.as_bytes().to_vec(),
        Duration::from_secs(5),
    )
    .unwrap();
    let theirs = admin_approval_with(
        &other,
        SESSION_USER,
        elevates_without_dialog(Some(1), Some(0)),
        &named,
    );
    assert_eq!(theirs.approver_shown(), "PC\\admin (S-1-5-21-1-2-3-500)");
    assert_eq!(
        asked_after(PromptAnswer::ApprovedBy(theirs)),
        vec!["admin", "owner"]
    );
}

#[test]
fn fr35_the_owner_check_takes_the_challenge_and_returns_proof_through_the_pipe() {
    use dsa_host_core::owner_proof::{CredentialGate, KeyStep, OwnerChallenge, OwnerProof};
    use dsa_host_windows::root_approval::wait_for_owner_proof;
    let pipe = secret();
    let challenge = OwnerChallenge {
        step: KeyStep::Sign,
        message: b"the challenge for this request".to_vec(),
    };
    let session = || Peer {
        user: SESSION_USER.into(),
        administrator: false,
    };

    // The session user's program says the pipe's name, gets the challenge, and answers it
    // with the signature Windows Hello made.
    let (mut listener, connector) = local::pair();
    let client = {
        let (mut connector, pipe) = (connector.clone(), pipe.clone());
        thread::spawn(move || {
            let mut client = connector.connect_as(session()).unwrap();
            client.send(pipe.as_bytes()).unwrap();
            let asked = client.recv(Some(Duration::from_secs(5))).unwrap();
            let asked = OwnerChallenge::decode(&asked).unwrap();
            let proof = OwnerProof::Signed {
                challenge: asked.message,
                signature: b"signed".to_vec(),
            };
            client.send(&proof.encode().unwrap()).unwrap();
            client.recv(Some(Duration::from_secs(5))).unwrap()
        })
    };
    let mut program = FakeProgram::running();
    let got = wait_for_owner_proof(
        &mut listener,
        pipe.as_bytes(),
        &mut program,
        Duration::from_secs(5),
        &|peer| peer.user == SESSION_USER,
        &challenge,
        &CredentialGate::none(),
    );
    assert_eq!(client.join().unwrap(), RECEIVED);
    assert_eq!(
        got,
        Ok(OwnerProof::Signed {
            challenge: challenge.message.clone(),
            signature: b"signed".to_vec(),
        })
    );
    drop(connector);

    // Another account never gets the challenge, and a bare "passed" is no proof: both are
    // ignored until the time runs out.
    let (mut listener, mut connector) = local::pair();
    let mut stranger = connector.connect_as(administrator()).unwrap();
    stranger.send(pipe.as_bytes()).unwrap();
    let mut own = connector.connect_as(session()).unwrap();
    own.send(pipe.as_bytes()).unwrap();
    own.send(b"passed").unwrap();
    let mut program = FakeProgram::running();
    let got = wait_for_owner_proof(
        &mut listener,
        pipe.as_bytes(),
        &mut program,
        Duration::from_millis(400),
        &|peer| peer.user == SESSION_USER,
        &challenge,
        &CredentialGate::none(),
    );
    assert_eq!(got, Err(PromptAnswer::TimedOut));
    assert!(stranger.recv(Some(Duration::from_millis(50))).is_err());
}

#[test]
fn fr35_the_owner_check_takes_the_credentials_before_the_key_through_the_pipe() {
    use dsa_host_core::owner_proof::{
        CredentialCheck, CredentialGate, Credentials, KeyStep, OwnerKeys, OwnerProof, OwnerProofs,
        Password,
    };
    use dsa_host_core::settings::{MemorySettings, SettingsStore};
    use dsa_host_windows::root_approval::wait_for_owner_proof;

    /// The service's checks: ann's password is "right", and every signature verifies.
    struct Keys;
    impl OwnerKeys for Keys {
        fn verify(&self, _public_key: &[u8], _message: &[u8], _signature: &[u8]) -> bool {
            true
        }
        fn check_credentials(&self, _account: &str, credentials: &Credentials) -> CredentialCheck {
            if credentials.password.as_bytes() == b"right" {
                CredentialCheck::Passed
            } else {
                CredentialCheck::Refused
            }
        }
    }
    let ann = |password: &str| Credentials {
        user: "PC\\ann".into(),
        domain: String::new(),
        password: Password::new(password.as_bytes().to_vec()),
    };
    let session = || Peer {
        user: SESSION_USER.into(),
        administrator: false,
    };
    let proofs = Arc::new(OwnerProofs::new(
        Arc::new(Keys),
        Arc::new(MemorySettings::default()) as Arc<dyn SettingsStore>,
    ));
    let request = ApprovalRequest::owner_mode("en");
    let pipe = secret();

    for (password, answered) in [
        ("right", CredentialCheck::Passed),
        ("wrong", CredentialCheck::Refused),
    ] {
        let challenge = proofs
            .issue(
                SESSION_USER,
                &request,
                KeyStep::Create,
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap();
        let gate = CredentialGate::new(&proofs, SESSION_USER, &challenge);
        // The program sends the credentials typed into the prompt, hears whether they passed,
        // and only then makes the key and sends it.
        let (mut listener, connector) = local::pair();
        let client = {
            let (mut connector, pipe) = (connector.clone(), pipe.clone());
            let credentials = ann(password).encode_for_gate();
            thread::spawn(move || {
                let mut client = connector.connect_as(session()).unwrap();
                client.send(pipe.as_bytes()).unwrap();
                let asked = client.recv(Some(Duration::from_secs(5))).unwrap();
                let asked = dsa_host_core::owner_proof::OwnerChallenge::decode(&asked).unwrap();
                client.send(&credentials).unwrap();
                let checked = client.recv(Some(Duration::from_secs(5))).unwrap();
                let checked = CredentialCheck::decode(&checked).unwrap();
                if checked == CredentialCheck::Passed {
                    let proof = OwnerProof::NewKey {
                        challenge: asked.message,
                        public_key: b"key".to_vec(),
                        signature: b"signed".to_vec(),
                    };
                    client.send(&proof.encode().unwrap()).unwrap();
                    client.recv(Some(Duration::from_secs(5))).unwrap();
                }
                checked
            })
        };
        let mut program = FakeProgram::running();
        let got = wait_for_owner_proof(
            &mut listener,
            pipe.as_bytes(),
            &mut program,
            Duration::from_secs(5),
            &|peer| peer.user == SESSION_USER,
            &challenge,
            &gate,
        );
        assert_eq!(client.join().unwrap(), answered);
        match answered {
            CredentialCheck::Passed => assert_eq!(
                got,
                Ok(OwnerProof::NewKey {
                    challenge: challenge.message.clone(),
                    public_key: b"key".to_vec(),
                    signature: b"signed".to_vec(),
                })
            ),
            _ => assert_eq!(got, Err(PromptAnswer::Denied)),
        }
        drop(connector);
    }
}
