//! The administrator approval of an Android app's su call on Windows: the UAC prompt, shown in
//! the user's session under the app's own window program, so it names the app and shows its
//! icon.
//!
//! The service runs as SYSTEM in session 0, where no prompt can be seen. For each request it
//! [`UacPrompt`]:
//! 1. creates a one-off pipe, `\\.\pipe\dsa-root-approval-<random>`, that only SYSTEM and an
//!    elevated administrator may open (a token UAC filtered has the Administrators group for
//!    deny only, so it is refused);
//! 2. starts the app's window program (`%LOCALAPPDATA%\DSA\apps\<package>\<Label>.exe`, whose
//!    version information names the app and whose icon is the app's) in the user's session, as
//!    the user, with [`APPROVAL_ARGUMENT`] and the pipe's name. The developer shell
//!    (`adb shell`), Android's own services and apps that share a user ID ask under a program
//!    of their own instead ([`prompt_program`]), named in the user's language;
//! 3. that program asks Windows to run itself elevated (`ShellExecuteEx` with `runas`), which
//!    brings up the UAC prompt with the program's name and icon. An administrator clicks Yes; a
//!    standard user has to type an administrator's password. Cancelling ends the program with
//!    [`exit::REFUSED`];
//! 4. the elevated copy ([`APPROVED_ARGUMENT`]) opens the pipe and sends its name back. The
//!    service approves only an answer that came through the pipe from a client Windows says is
//!    an administrator acting with its rights. Nothing the unelevated program says can approve:
//!    its exit code can only refuse.
//!
//! The service reads the elevated copy's token user (its SID) from the pipe's client, as
//! Windows reports it at that moment, and the session user's from the unelevated program's own
//! token. When they differ (an administrator typed their password for a standard user), the
//! core asks the owner check after the approval ([`admin_approval`] reports which account it
//! was; the core decides).
//!
//! With UAC turned off, Windows shows no prompt. A user who is not one of the computer's
//! administrators is refused ([`exit::NOT_ADMINISTRATOR`]); for an administrator the program
//! delivers the approval saying no dialog was shown ([`NO_DIALOG`]), and the owner check is the
//! one check. UAC set to elevate administrators without asking (`ConsentPromptBehaviorAdmin`
//! 0) shows no prompt either: the service reads both policy values from the registry itself
//! at each request ([`elevates_without_dialog`]), and reports the session user's own silent
//! elevation as no dialog too ([`admin_approval_with`]), so root never opens with no check.
//!
//! The owner check ([`OWNER_ARGUMENT`]) runs the app's window program in the user's session as
//! the user, over a window of its own that carries the app's name, icon and what it asks. A
//! "passed" from that program would prove nothing, as any program in the same unlocked session
//! could send one, so it answers the service's challenge with proof instead
//! ([`wait_for_owner_proof`]), which the core verifies ([`WindowsOwnerKeys`]):
//! - Windows Hello signs the challenge with the account's DSA key (`KeyCredentialManager`,
//!   named [`OWNER_KEY_NAME`]), made through Hello at the account's first owner check; the
//!   service keeps its public key and checks the signature itself (RSA, SHA-256, through
//!   CNG). A key Hello no longer has, or one that no longer verifies, is replaced only after
//!   the account's credentials are checked;
//! - without Hello, the account's own Windows credential prompt (CredUI) hands what was typed
//!   to the service, which checks it with `LogonUserW`, requires the account to be the session
//!   user's, and wipes it. Nothing is stored or logged.
//!
//! The challenge and the proof go through a pipe only SYSTEM and the session user may open,
//! from a client Windows says is the session user.
//!
//! A prompt nobody answers in time is ended, and the request times out. The UAC dialog itself
//! belongs to Windows and may stay open; answering it after that runs nothing, as the pipe is
//! gone.
//!
//! A prompt has longer to be answered while a screen reader runs, because hearing its words and
//! buttons read out takes longer than reading them. Windows keeps that flag per session
//! (`SPI_GETSCREENREADER`, which Narrator, NVDA and JAWS set), and the service's session 0 is
//! not the user's, so [`screen_reader_running`] asks a copy of the window program started in
//! the user's session ([`SCREEN_READER_ARGUMENT`]), which answers with its exit code.
//!
//! Both prompts can be used with a screen reader and the keyboard alone. The UAC dialog is
//! Windows' own, which Narrator reads on the secure desktop. The owner check's dialogs
//! (Windows Hello, the credential prompt) are Windows' own too, and their text says how long
//! the request has as a fixed sentence, with no countdown that would be read out again and
//! again.
//!
//! [`wait_for_answer`] and the argument and exit code handling are platform neutral, so they are
//! tested without a real prompt.

use dsa_host_core::hex::encode as hex;
use std::time::{Duration, Instant};

use dsa_host_core::owner_proof::{
    CredentialCheck, CredentialGate, Credentials, OwnerChallenge, OwnerProof,
};
use dsa_host_core::root_approval::{
    Account, AdminApproval, ApprovalRequest, Approver, PromptAnswer, PromptIcon,
};
use dsa_host_core::root_requester::{GenericIcon, Requester};
use dsa_host_core::tasks::AppInfo;
use dsa_host_core::ui_language::UiLanguage;
use dsa_transport::local::LocalListener;

use dsa_host_core::ui_text::root_approval::AskedWords;
use dsa_transport::{Closer, TransportError};

/// The argument the service starts an app's window program with to ask for approval. The
/// pipe's name follows.
pub const APPROVAL_ARGUMENT: &str = "--root-approval";

/// The argument the elevated copy runs with. The pipe's name follows.
pub const APPROVED_ARGUMENT: &str = "--root-approved";

/// The argument the service starts an app's window program with to ask the account's owner to
/// confirm it is them. The pipe's name follows, then the same words as [`APPROVAL_ARGUMENT`].
pub const OWNER_ARGUMENT: &str = "--root-owner-check";

/// What follows the pipe's name in an approval delivered without an administrator dialog
/// (User Account Control off).
pub const NO_DIALOG: &[u8] = b"\nno-dialog";

/// The argument with the app's name, hex-encoded UTF-8, for the program's own dialog.
pub const LABEL_ARGUMENT: &str = "--root-label";

/// The argument with the command su runs, in words, hex-encoded UTF-8, for the program's own
/// dialog.
pub const COMMAND_ARGUMENT: &str = "--root-command";

/// The argument with the line under the name (the package, or the uid of a requester that is
/// not an app), hex-encoded UTF-8, for the program's own dialog.
pub const DETAIL_ARGUMENT: &str = "--root-detail";

/// The argument with the language of the program's own dialog, as its tag (`en`, `ko`,
/// `zh-TW`, ...).
pub const LANGUAGE_ARGUMENT: &str = "--root-language";

/// The argument with how many seconds the program's own dialog has to be answered, which it
/// says in its text.
pub const TIME_ARGUMENT: &str = "--root-time";

/// The argument the service starts the window program with in the user's session to learn
/// whether a screen reader runs there. It answers with [`exit::SCREEN_READER_RUNNING`] or
/// [`exit::NO_SCREEN_READER`] and shows nothing.
pub const SCREEN_READER_ARGUMENT: &str = "--screen-reader-query";

/// The folder, among the apps' own, of the program the developer shell (`adb shell`) asks
/// under. It is not an Android package's, so no app's program is ever replaced by it.
pub const SHELL_PROGRAM_KEY: &str = "io.github.thisisthepy.dsa.root.shell";

/// The folder of the program Android's own services ask under.
pub const SYSTEM_PROGRAM_KEY: &str = "io.github.thisisthepy.dsa.root.system";

/// The folder of the program apps that share one user ID ask under, named after all of them.
pub const SHARED_PROGRAM_KEY: &str = "io.github.thisisthepy.dsa.root.shared";

/// What the UAC prompt is shown under for `request`: the folder of the program it runs, and
/// the app that program is made for, whose name is the program's name in the prompt and
/// whose icon is its icon.
///
/// An app asks under its own window program, named by its label with its launcher icon, as
/// the taskbar shows it. The developer shell and Android's own services ask under a program
/// of their own, named in the user's language with a generic icon; apps that share a user ID
/// under one named after all of them, with the first icon among them. UAC shows a program's
/// name and icon only, so the package is in the program's folder, which "Show more details"
/// shows.
pub fn prompt_program(request: &ApprovalRequest) -> (String, AppInfo) {
    let language = request.language();
    let generic = |key: &str, icon: GenericIcon| {
        (
            key.to_string(),
            AppInfo {
                package_name: key.to_string(),
                label: request.name_in(language),
                icon_png: icon.png(),
                ..Default::default()
            },
        )
    };
    match request.requester() {
        Requester::DeveloperShell => generic(SHELL_PROGRAM_KEY, GenericIcon::Shell),
        Requester::System => generic(SYSTEM_PROGRAM_KEY, GenericIcon::System),
        Requester::SharedApps => {
            let icon_png = match request.prompt_icon() {
                PromptIcon::App(png) => png.to_vec(),
                _ => Vec::new(),
            };
            (
                SHARED_PROGRAM_KEY.to_string(),
                AppInfo {
                    package_name: SHARED_PROGRAM_KEY.to_string(),
                    label: request.name_in(language),
                    icon_png,
                    ..Default::default()
                },
            )
        }
        Requester::App => (request.app.package_name.clone(), request.app.clone()),
    }
}

/// What the start of every approval pipe's name is.
pub const PIPE_PREFIX: &str = "dsa-root-approval-";

/// Only SYSTEM and an elevated administrator may open an approval pipe.
pub const APPROVAL_PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)";

/// What the service answers an accepted approval with, so the elevated copy knows it arrived.
pub const RECEIVED: &[u8] = b"received";

/// How long the service waits for a connected client to say the pipe's name.
const ANSWER_READ: Duration = Duration::from_secs(5);

/// How the window program ends when it asks for approval.
pub mod exit {
    /// The elevated copy delivered the approval and the service received it.
    pub const APPROVED: u32 = 0;
    /// Something went wrong that the program could not say more about.
    pub const FAILED: u32 = 1;
    /// The UAC prompt, or the program's own dialog, was cancelled or refused.
    pub const REFUSED: u32 = 2;
    /// UAC is off and the user is not one of the computer's administrators.
    pub const NOT_ADMINISTRATOR: u32 = 3;
    /// The elevated copy ran but could not reach the service.
    pub const NOT_DELIVERED: u32 = 4;
    /// Windows could not run the program elevated, for a reason other than a refusal.
    pub const ELEVATION_FAILED: u32 = 5;
    /// The arguments did not name a valid approval pipe.
    pub const BAD_ARGUMENTS: u32 = 6;
    /// Asked with [`super::SCREEN_READER_ARGUMENT`]: a screen reader runs in this session.
    pub const SCREEN_READER_RUNNING: u32 = 7;
    /// Asked with [`super::SCREEN_READER_ARGUMENT`]: no screen reader runs in this session.
    pub const NO_SCREEN_READER: u32 = 8;
    /// Asked with [`super::OWNER_ARGUMENT`]: neither Windows Hello nor the credential prompt
    /// could be shown.
    pub const OWNER_CHECK_UNAVAILABLE: u32 = 9;
}

/// Whether the window program's exit `code`, asked with [`SCREEN_READER_ARGUMENT`], says a
/// screen reader runs. Any other code (the program failed, or is older than the question) says
/// no, which leaves the prompt its default time.
pub fn screen_reader_of_exit(code: u32) -> bool {
    code == exit::SCREEN_READER_RUNNING
}

/// What the window program's exit code says, when it ended before an approval arrived.
pub fn answer_of_exit(code: u32) -> PromptAnswer {
    match code {
        exit::REFUSED => PromptAnswer::Denied,
        exit::NOT_ADMINISTRATOR => PromptAnswer::NotAdministrator,
        exit::APPROVED => {
            PromptAnswer::Unavailable("the approval prompt ended without an answer".to_string())
        }
        exit::NOT_DELIVERED => {
            PromptAnswer::Unavailable("the approval could not reach the DSA service".to_string())
        }
        exit::ELEVATION_FAILED => PromptAnswer::Unavailable(
            "Windows could not show the User Account Control prompt".to_string(),
        ),
        exit::BAD_ARGUMENTS => {
            PromptAnswer::Unavailable("the approval prompt was started wrongly".to_string())
        }
        exit::OWNER_CHECK_UNAVAILABLE => PromptAnswer::Unavailable(
            "Windows could not show Windows Hello or the account's credential prompt".to_string(),
        ),
        other => PromptAnswer::Unavailable(format!("the approval prompt ended with code {other}")),
    }
}

/// The name of an approval pipe made from `secret`.
pub fn pipe_name(secret: &[u8]) -> String {
    format!("{PIPE_PREFIX}{}", hex(secret))
}

/// Whether `name` is the name of an approval pipe: the prefix and lowercase hex digits only,
/// so it can go on a command line unquoted.
pub fn is_pipe_name(name: &str) -> bool {
    name.strip_prefix(PIPE_PREFIX).is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    })
}

/// The arguments that start an app's window program to ask for approval on `pipe`.
pub fn approval_arguments(pipe: &str, words: &AskedWords) -> String {
    arguments_with(APPROVAL_ARGUMENT, pipe, words)
}

/// The arguments that start an app's window program to ask the account's owner to confirm it
/// is them, answering on `pipe`.
pub fn owner_arguments(pipe: &str, words: &AskedWords) -> String {
    arguments_with(OWNER_ARGUMENT, pipe, words)
}

fn arguments_with(mode: &str, pipe: &str, words: &AskedWords) -> String {
    format!(
        "{mode} {pipe} {LABEL_ARGUMENT} {} {DETAIL_ARGUMENT} {} \
         {COMMAND_ARGUMENT} {} {LANGUAGE_ARGUMENT} {} {TIME_ARGUMENT} {}",
        argument_hex(&words.label),
        argument_hex(&words.detail),
        argument_hex(&words.command),
        words.language.tag(),
        words.seconds,
    )
}

/// `text` hex-encoded for the command line; `-` for nothing, so every flag keeps a value.
fn argument_hex(text: &str) -> String {
    if text.is_empty() {
        "-".to_string()
    } else {
        hex(text.as_bytes())
    }
}

/// What a window program started for approval was asked: the pipe, and the words of its own
/// dialog. `None` when the arguments ask for no approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperMode {
    /// Not elevated: bring up the prompt.
    Ask { pipe: String, words: AskedWords },
    /// Elevated: deliver the approval.
    Deliver { pipe: String },
    /// Ask the account's owner to confirm it is them, and deliver the pass.
    Owner { pipe: String, words: AskedWords },
    /// An approval was asked for, but not with a valid pipe.
    Invalid,
    /// Asked whether a screen reader runs in this session: answer with the exit code.
    ScreenReader,
}

/// What `args` ask of the window program, when they ask for an approval.
pub fn helper_mode(args: &[String]) -> Option<HelperMode> {
    let value = |flag: &str| {
        args.iter()
            .position(|arg| arg == flag)
            .and_then(|at| args.get(at + 1))
            .cloned()
    };
    let text = |flag: &str| {
        value(flag)
            .and_then(|hex| dsa_host_core::hex::decode(&hex))
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    if args.iter().any(|arg| arg == SCREEN_READER_ARGUMENT) {
        return Some(HelperMode::ScreenReader);
    }
    if args.iter().any(|arg| arg == APPROVED_ARGUMENT) {
        return Some(match value(APPROVED_ARGUMENT) {
            Some(pipe) if is_pipe_name(&pipe) => HelperMode::Deliver { pipe },
            _ => HelperMode::Invalid,
        });
    }
    let words = || AskedWords {
        label: text(LABEL_ARGUMENT),
        detail: text(DETAIL_ARGUMENT),
        command: text(COMMAND_ARGUMENT),
        language: UiLanguage::from_tag_or_english(
            value(LANGUAGE_ARGUMENT).as_deref().unwrap_or_default(),
        ),
        seconds: value(TIME_ARGUMENT)
            .and_then(|seconds| seconds.parse().ok())
            .unwrap_or(0),
    };
    if args.iter().any(|arg| arg == OWNER_ARGUMENT) {
        return Some(match value(OWNER_ARGUMENT) {
            Some(pipe) if is_pipe_name(&pipe) => HelperMode::Owner {
                pipe,
                words: words(),
            },
            _ => HelperMode::Invalid,
        });
    }
    if args.iter().any(|arg| arg == APPROVAL_ARGUMENT) {
        return Some(match value(APPROVAL_ARGUMENT) {
            Some(pipe) if is_pipe_name(&pipe) => HelperMode::Ask {
                pipe,
                words: words(),
            },
            _ => HelperMode::Invalid,
        });
    }
    None
}

/// The window program the service started to ask, as the service waits on it.
pub trait PromptProcess {
    /// Its exit code once it has ended; `None` while it runs.
    fn exit_code(&mut self) -> Option<u32>;
    /// Ends it, when nobody answered in time.
    fn end(&mut self);
    /// Uses `closer` once it has ended (at once, when it already has), from whatever thread
    /// the system tells of the end on, so a wait for its answer ends with it.
    fn close_on_exit(&mut self, closer: Closer) -> Result<(), String>;
}

/// Waits at most `timeout` for the approval on `listener`: a client Windows says is an
/// administrator, that sends `secret` (the pipe's name). The program's exit before that says
/// why there is no approval. A client that is not an administrator, or says something else, is
/// ignored, so only a real elevation approves.
///
/// The accept sleeps until a client connects, the time is up or the program ends: its end
/// closes the listener through [`PromptProcess::close_on_exit`].
pub fn wait_for_answer(
    listener: &mut dyn LocalListener,
    secret: &[u8],
    helper: &mut dyn PromptProcess,
    timeout: Duration,
) -> PromptAnswer {
    match wait_for_delivery(listener, secret, helper, timeout, &|peer| {
        peer.administrator
    }) {
        Ok(_) => PromptAnswer::Approved,
        Err(answer) => answer,
    }
}

/// What came through the pipe with an accepted answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivered {
    /// The SID of the client's token user, as Windows reported it when the client connected.
    pub sid: String,
    /// Whether the client said no administrator dialog was shown ([`NO_DIALOG`]).
    pub no_dialog: bool,
}

/// [`wait_for_answer`] for a client `accepted` admits, which says who delivered: the SID of
/// its token's user, as Windows reports it for the connection, and whether it said no dialog
/// was shown. `Err` is the answer when nothing was delivered.
pub fn wait_for_delivery(
    listener: &mut dyn LocalListener,
    secret: &[u8],
    helper: &mut dyn PromptProcess,
    timeout: Duration,
    accepted: &dyn Fn(&dsa_transport::local::Peer) -> bool,
) -> Result<Delivered, PromptAnswer> {
    let deadline = Instant::now() + timeout;
    if let Err(why) = helper.close_on_exit(listener.closer()) {
        helper.end();
        return Err(PromptAnswer::Unavailable(format!(
            "the approval program's end cannot be followed: {why}"
        )));
    }
    let no_dialog: Vec<u8> = [secret, NO_DIALOG].concat();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            helper.end();
            return Err(PromptAnswer::TimedOut);
        }
        match listener.accept(Some(left)) {
            Ok((mut connection, peer)) => {
                if !accepted(&peer) {
                    continue;
                }
                let read = left.min(ANSWER_READ);
                if let Ok(frame) = connection.recv(Some(read)) {
                    if frame == secret || frame == no_dialog {
                        let _ = connection.send(RECEIVED);
                        return Ok(Delivered {
                            sid: peer.user,
                            no_dialog: frame == no_dialog,
                        });
                    }
                }
                continue;
            }
            Err(TransportError::Timeout) => {}
            // The program ended, which closed the listener.
            Err(TransportError::Closed) if helper.exit_code().is_some() => {}
            Err(error) => {
                helper.end();
                return Err(PromptAnswer::Unavailable(format!(
                    "the approval's pipe failed: {error}"
                )));
            }
        }
        if let Some(code) = helper.exit_code() {
            return Err(answer_of_exit(code));
        }
    }
}

/// Waits at most `timeout` for the owner check's proof on `listener`, from a client `accepted`
/// admits (the session user): the client says `secret` (the pipe's name), the service answers
/// with `challenge`, and the client sends its proof once the account's owner has passed
/// Windows Hello or the credential prompt. The proof is only read here; the core verifies it.
/// The frame it came in is wiped, as it may hold a password. The program's exit before that
/// says why there is no proof. A client that is not admitted, says something else first, or
/// sends no proof the core can read, is ignored.
///
/// In a round that makes a key, the client first sends the credentials typed into the
/// account's credential prompt. They go to `gate`, which has the core check them, and the
/// client is told the result before it has Windows Hello make the key. Credentials that do
/// not pass end the owner check here.
pub fn wait_for_owner_proof(
    listener: &mut dyn LocalListener,
    secret: &[u8],
    helper: &mut dyn PromptProcess,
    timeout: Duration,
    accepted: &dyn Fn(&dsa_transport::local::Peer) -> bool,
    challenge: &OwnerChallenge,
    gate: &CredentialGate,
) -> Result<OwnerProof, PromptAnswer> {
    let deadline = Instant::now() + timeout;
    if let Err(why) = helper.close_on_exit(listener.closer()) {
        helper.end();
        return Err(PromptAnswer::Unavailable(format!(
            "the owner check program's end cannot be followed: {why}"
        )));
    }
    // Whether the account's credentials passed the gate on a connection; the round is then
    // that connection's alone.
    let mut gate_passed = false;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            helper.end();
            return Err(PromptAnswer::TimedOut);
        }
        match listener.accept(Some(left)) {
            Ok((mut connection, peer)) => {
                if gate_passed || !accepted(&peer) {
                    continue;
                }
                let said = connection.recv(Some(left.min(ANSWER_READ)));
                if !matches!(said, Ok(ref frame) if frame == secret) {
                    continue;
                }
                if connection.send(&challenge.encode()).is_err() {
                    continue;
                }
                // The person answers Windows Hello or the credential prompt meanwhile.
                let left = deadline.saturating_duration_since(Instant::now());
                let Ok(mut frame) = connection.recv(Some(left)) else {
                    continue;
                };
                if let Some(credentials) = Credentials::decode_for_gate(&frame) {
                    dsa_host_core::owner_proof::wipe(&mut frame);
                    let check = gate.check(credentials);
                    if connection.send(&check.encode()).is_err() {
                        continue;
                    }
                    if check != CredentialCheck::Passed {
                        return Err(check.answer());
                    }
                    // Windows Hello makes the key now, and the proof follows on this same
                    // connection. No other client may finish the round: without this one's
                    // proof, it ends by the program's exit or the time.
                    gate_passed = true;
                    let left = deadline.saturating_duration_since(Instant::now());
                    let Ok(next) = connection.recv(Some(left)) else {
                        continue;
                    };
                    frame = next;
                }
                let proof = OwnerProof::decode(&frame);
                dsa_host_core::owner_proof::wipe(&mut frame);
                if let Some(proof) = proof {
                    let _ = connection.send(RECEIVED);
                    return Ok(proof);
                }
                continue;
            }
            Err(TransportError::Timeout) => {}
            // The program ended, which closed the listener.
            Err(TransportError::Closed) if helper.exit_code().is_some() => {}
            Err(error) => {
                helper.end();
                return Err(PromptAnswer::Unavailable(format!(
                    "the owner check's pipe failed: {error}"
                )));
            }
        }
        if let Some(code) = helper.exit_code() {
            return Err(answer_of_exit(code));
        }
    }
}

/// The name of the Windows Hello key of an account's owner check. Windows keeps Hello keys
/// per account, so one name serves every account.
pub const OWNER_KEY_NAME: &str = "Desktop Subsystem for Android root owner check";

/// The administrator approval `delivered` gave, for Android of the account with SID
/// `session_sid`: the account the elevated copy ran as, or no dialog at all. `name_of` names a
/// SID for the log. The core decides from it whether the owner check follows.
pub fn admin_approval(
    delivered: &Delivered,
    session_sid: &str,
    name_of: &dyn Fn(&str) -> String,
) -> AdminApproval {
    admin_approval_with(delivered, session_sid, false, name_of)
}

/// [`admin_approval`] on a computer whose policy, as the service read it for this request,
/// elevates an administrator without any dialog when `without_dialog` is set
/// ([`elevates_without_dialog`]). The session user's own elevation then showed nothing, so it
/// is reported as no dialog and the owner check becomes the one check. Another account's
/// elevation (an administrator's password typed for a standard user) went through a dialog
/// of its own and stays that account's.
pub fn admin_approval_with(
    delivered: &Delivered,
    session_sid: &str,
    without_dialog: bool,
    name_of: &dyn Fn(&str) -> String,
) -> AdminApproval {
    let silent = without_dialog && delivered.sid == session_sid;
    let approver = if delivered.no_dialog || silent {
        Approver::NoDialog
    } else {
        Approver::Account(Account::new(&delivered.sid, &name_of(&delivered.sid)))
    };
    AdminApproval {
        approver,
        owner: Account::new(session_sid, &name_of(session_sid)),
    }
}

/// Whether User Account Control is on, from the `EnableLUA` policy value as the registry holds
/// it (`None` when it cannot be read): on unless it is 0, as Windows has it by default.
pub fn uac_on(enable_lua: Option<u32>) -> bool {
    enable_lua != Some(0)
}

/// Whether User Account Control elevates an administrator without asking, from the
/// `ConsentPromptBehaviorAdmin` policy value as the registry holds it (`None` when it cannot
/// be read). 0 is "Elevate without prompting": no dialog appears at all. Every other value
/// shows one, and so does a value that cannot be read, as Windows asks by default.
pub fn silent_elevation(consent_prompt_behavior_admin: Option<u32>) -> bool {
    consent_prompt_behavior_admin == Some(0)
}

/// Whether an administrator's elevation on this computer shows no dialog: User Account
/// Control is off, or it elevates administrators without asking. Both values are read from
/// the registry at each request.
pub fn elevates_without_dialog(
    enable_lua: Option<u32>,
    consent_prompt_behavior_admin: Option<u32>,
) -> bool {
    !uac_on(enable_lua) || silent_elevation(consent_prompt_behavior_admin)
}

/// The security descriptor of the owner check's pipe: only SYSTEM and the account with SID
/// `sid` may open it.
pub fn owner_pipe_sddl(sid: &str) -> String {
    format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})")
}

#[cfg(windows)]
pub use self::os::{run_helper, screen_reader_running, UacPrompt, WindowsOwnerKeys};

#[cfg(windows)]
mod os {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use dsa_host_core::owner_proof::{
        CredentialCheck, CredentialGate, Credentials, OwnerChallenge, OwnerKeys, OwnerProof,
    };
    use dsa_host_core::root_approval::{Account, ApprovalPrompt, ApprovalRequest, PromptAnswer};
    use dsa_transport::{Closer, Connector};
    use windows_sys::Win32::Foundation::{ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcessToken, TerminateProcess, WaitForSingleObject,
    };

    use super::{
        admin_approval_with, approval_arguments, elevates_without_dialog, exit, helper_mode,
        owner_arguments, owner_pipe_sddl, pipe_name, prompt_program, screen_reader_of_exit, uac_on,
        wait_for_delivery, wait_for_owner_proof, AskedWords, HelperMode, PromptProcess,
        APPROVAL_PIPE_SDDL, APPROVED_ARGUMENT, NO_DIALOG, RECEIVED, SCREEN_READER_ARGUMENT,
    };
    use crate::pipe::{token_user_sid, wide, NamedPipeConnector, NamedPipeListener, OwnedHandle};
    use crate::stop_event::CloseOnSignal;
    use dsa_host_core::ui_text::root_approval::owner_check_text_for;

    /// How long the elevated copy tries to reach the service.
    const DELIVER_WAIT: Duration = Duration::from_secs(5);

    /// How long the service waits for the window program to say whether a screen reader runs.
    /// Starting a small program takes well under a second; one that hangs past this is ended,
    /// and the prompt opens with its default time rather than not at all.
    const SCREEN_READER_WAIT: Duration = Duration::from_secs(5);

    /// The installed window host, which every app's program is a copy of.
    fn window_host() -> Result<PathBuf, String> {
        let service = std::env::current_exe().ok();
        crate::app_window::launch::window_manager_path(service.as_deref())
            .and_then(|wm| {
                wm.parent()
                    .map(|dir| dir.join(crate::app_exe::TEMPLATE_NAME))
            })
            .filter(|path| path.is_file())
            .or_else(|| crate::app_exe::default_template().filter(|path| path.is_file()))
            .ok_or_else(|| {
                format!(
                    "{} is not installed; repair the installation",
                    crate::app_exe::TEMPLATE_NAME
                )
            })
    }

    /// Whether a screen reader runs in the session of the user with SID `sid`, as Windows'
    /// `SPI_GETSCREENREADER` says there. The service runs in session 0, whose flag is not the
    /// user's, so the installed window host is started in the user's session to read it and
    /// answer with its exit code. Asked as each prompt is about to open, since a screen reader
    /// can be started or stopped at any time. No when it cannot tell, which leaves the prompt
    /// its default time.
    pub fn screen_reader_running(sid: &str) -> bool {
        let asked = window_host().and_then(|program| {
            crate::window_manager::start_as_user(sid, &program, SCREEN_READER_ARGUMENT)
        });
        let process = match asked {
            Ok(process) => process,
            Err(why) => {
                eprintln!(
                    "root: cannot tell whether a screen reader runs for {sid}, so the prompt \
                     has its usual time: {why}"
                );
                return false;
            }
        };
        let deadline = crate::stop_event::deadline_after(Some(SCREEN_READER_WAIT));
        let ended = crate::stop_event::wait_until_deadline(deadline, |millis| {
            // SAFETY: a process handle the call above returned and `process` owns.
            unsafe { WaitForSingleObject(process.0, millis) }
        });
        if ended != WAIT_OBJECT_0 {
            // SAFETY: the same handle; ending an ended process does nothing.
            unsafe { TerminateProcess(process.0, exit::FAILED) };
            eprintln!(
                "root: the screen reader check for {sid} did not answer in time, so the \
                 prompt has its usual time"
            );
            return false;
        }
        let mut code = exit::FAILED;
        // SAFETY: the same handle, and an out pointer that outlives the call.
        if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
            return false;
        }
        screen_reader_of_exit(code)
    }

    /// Whether a screen reader runs in this process's session: the flag Narrator, NVDA, JAWS
    /// and other screen readers set while they run.
    fn screen_reader_here() -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETSCREENREADER,
        };
        let mut on: i32 = 0;
        // SAFETY: a get action that writes one BOOL into a local.
        let read = unsafe {
            SystemParametersInfoW(SPI_GETSCREENREADER, 0, (&mut on as *mut i32).cast(), 0)
        };
        read != 0 && on != 0
    }

    /// The UAC prompt for the su calls of the user with SID `sid`.
    pub struct UacPrompt {
        sid: String,
    }

    impl UacPrompt {
        pub fn new(sid: &str) -> UacPrompt {
            UacPrompt {
                sid: sid.to_string(),
            }
        }

        /// The program the prompt is shown under ([`prompt_program`]): the app's own window
        /// program, or the program of the developer shell, Android's services or a shared user
        /// ID, made when it is missing; the installed window host when it cannot be, which
        /// still brings up the prompt, under DSA's own name and icon.
        fn program(&self, request: &ApprovalRequest) -> Result<PathBuf, String> {
            let template = window_host()?;
            // Switching to owner-only approval and loosening the install policy are DSA's own
            // requests, under its own name.
            if request.asked_by_dsa() {
                return Ok(template);
            }
            let (package, app) = prompt_program(request);
            let package = &package;
            let apps_dir = crate::host_config::local_app_data(&self.sid)
                .map(|dir| crate::paths::UserRoot::in_local_app_data(&dir).apps());
            let apps_dir = match apps_dir {
                Ok(dir) => dir,
                Err(why) => {
                    eprintln!("root: asking under DSA's own name, as {package}'s program has no folder: {why}");
                    return Ok(template);
                }
            };
            let label = match app.label.trim() {
                "" => package.as_str(),
                label => label,
            };
            let existing = crate::app_exe::program_path(&apps_dir, package, label);
            // The app's program lives in the user's own folder, so it is checked and made
            // with the user's own rights.
            let made = crate::safe_fs::as_user(&self.sid, || -> Result<PathBuf, String> {
                if existing.is_file() {
                    return Ok(existing);
                }
                crate::app_exe::ensure(&template, &apps_dir, package, Some(&app))
                    .map(|(program, _)| program)
            });
            match made {
                Ok(Ok(program)) => Ok(program),
                Ok(Err(why)) | Err(why) => {
                    eprintln!(
                        "root: asking under DSA's own name, as {package}'s program cannot be \
                         made: {why}"
                    );
                    Ok(template)
                }
            }
        }
    }

    /// A window program started to ask, with the pipe it answers on.
    struct Started {
        listener: NamedPipeListener,
        pipe: String,
        helper: WindowsProcess,
        /// The account the program runs as, read from its own token as Windows holds it now.
        session_sid: String,
    }

    impl UacPrompt {
        /// Starts the program `request` is asked under in the user's session with the arguments
        /// `arguments` makes for a fresh pipe, which `sddl` (made from the session user's SID)
        /// guards. The session user's SID is read from the started program's own token.
        fn start(
            &self,
            request: &ApprovalRequest,
            sddl: &str,
            arguments: impl Fn(&str) -> String,
        ) -> Result<Started, PromptAnswer> {
            let secret = dsa_protocol::auth::nonce().map_err(PromptAnswer::Unavailable)?;
            let pipe = pipe_name(&secret);
            let listener = NamedPipeListener::bind(&pipe, sddl).map_err(|error| {
                PromptAnswer::Unavailable(format!("the approval pipe: {error}"))
            })?;
            let program = self.program(request).map_err(PromptAnswer::Unavailable)?;
            let process =
                crate::window_manager::start_as_user(&self.sid, &program, &arguments(&pipe))
                    .map_err(PromptAnswer::Unavailable)?;
            let mut helper = WindowsProcess {
                watch: None,
                process,
            };
            let session_sid = match process_user_sid(helper.process.0) {
                Ok(sid) => sid,
                Err(why) => {
                    helper.end();
                    return Err(PromptAnswer::Unavailable(format!(
                        "the account the prompt runs as cannot be read: {why}"
                    )));
                }
            };
            Ok(Started {
                listener,
                pipe,
                helper,
                session_sid,
            })
        }
    }

    impl ApprovalPrompt for UacPrompt {
        fn ask(&self, request: &ApprovalRequest, timeout: Duration) -> PromptAnswer {
            // The program's own words say how long it has, which is longer while a screen
            // reader runs.
            let words = AskedWords::of(request).within(timeout);
            let mut started = match self.start(request, APPROVAL_PIPE_SDDL, |pipe| {
                approval_arguments(pipe, &words)
            }) {
                Ok(started) => started,
                Err(answer) => return answer,
            };
            let delivered = wait_for_delivery(
                &mut started.listener,
                started.pipe.as_bytes(),
                &mut started.helper,
                timeout,
                &|peer| peer.administrator,
            );
            match delivered {
                // The policy is read now, for this request: an administrator who changed it a
                // moment ago is asked by the rule that holds when the answer arrives.
                Ok(delivered) => PromptAnswer::ApprovedBy(admin_approval_with(
                    &delivered,
                    &started.session_sid,
                    elevates_without_dialog(
                        policy_value("EnableLUA"),
                        policy_value("ConsentPromptBehaviorAdmin"),
                    ),
                    &account_name,
                )),
                Err(answer) => answer,
            }
        }

        /// The owner check, as proof the service verifies: the app's window program, started
        /// in the user's session, has Windows Hello sign `challenge` with the account's key
        /// (or make the key), or shows the account's credential prompt and hands over what was
        /// typed. Only the account Android belongs to can answer: the pipe admits only that
        /// account and SYSTEM, and the client has to be the account the program runs as. In a
        /// round that makes a key, the program shows the credential prompt first and the
        /// service checks what was typed through `gate` before Hello makes the key.
        fn prove_owner(
            &self,
            request: &ApprovalRequest,
            challenge: &OwnerChallenge,
            gate: &CredentialGate,
            timeout: Duration,
        ) -> OwnerProof {
            let words = AskedWords::of(request).within(timeout);
            let mut started = match self.start(request, &owner_pipe_sddl(&self.sid), |pipe| {
                owner_arguments(pipe, &words)
            }) {
                Ok(started) => started,
                Err(answer) => return OwnerProof::Failed(answer),
            };
            let session_sid = started.session_sid.clone();
            let proof = wait_for_owner_proof(
                &mut started.listener,
                started.pipe.as_bytes(),
                &mut started.helper,
                timeout,
                &|peer| peer.user == session_sid && peer.user == self.sid,
                challenge,
                gate,
            );
            proof.unwrap_or_else(OwnerProof::Failed)
        }

        fn owner(&self) -> Option<Account> {
            Some(Account::new(&self.sid, &account_name(&self.sid)))
        }
    }

    /// The owner check's key operations in the service: a Windows Hello signature checked
    /// against the account's registered public key, and an account's credentials checked with
    /// Windows' own logon.
    pub struct WindowsOwnerKeys;

    impl OwnerKeys for WindowsOwnerKeys {
        fn verify(&self, public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
            verify_hello_signature(public_key, message, signature)
        }

        fn check_credentials(&self, account: &str, credentials: &Credentials) -> CredentialCheck {
            check_logon(account, credentials)
        }
    }

    /// Whether `signature` is the Windows Hello key `public_key`'s signature of `message`.
    /// Hello keys are RSA, their public part an X.509 SubjectPublicKeyInfo, and they sign with
    /// RSASSA-PKCS1-v1_5 over SHA-256.
    fn verify_hello_signature(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
        use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
        use windows_sys::Win32::Security::Cryptography::{
            BCryptDestroyKey, BCryptHash, BCryptVerifySignature, CryptDecodeObjectEx,
            CryptImportPublicKeyInfoEx2, BCRYPT_KEY_HANDLE, BCRYPT_PAD_PKCS1,
            BCRYPT_PKCS1_PADDING_INFO, BCRYPT_SHA256_ALGORITHM, BCRYPT_SHA256_ALG_HANDLE,
            CERT_PUBLIC_KEY_INFO, CRYPT_DECODE_ALLOC_FLAG, PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
            X509_PUBLIC_KEY_INFO,
        };
        let (Ok(key_len), Ok(message_len), Ok(signature_len)) = (
            u32::try_from(public_key.len()),
            u32::try_from(message.len()),
            u32::try_from(signature.len()),
        ) else {
            return false;
        };
        let mut info: *mut CERT_PUBLIC_KEY_INFO = std::ptr::null_mut();
        let mut info_len = 0u32;
        // SAFETY: the key's bytes, of their length; Windows allocates the decoded structure,
        // freed below.
        let decoded = unsafe {
            CryptDecodeObjectEx(
                X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                X509_PUBLIC_KEY_INFO,
                public_key.as_ptr(),
                key_len,
                CRYPT_DECODE_ALLOC_FLAG,
                std::ptr::null(),
                (&mut info as *mut *mut CERT_PUBLIC_KEY_INFO).cast(),
                &mut info_len,
            )
        } != 0;
        if !decoded || info.is_null() {
            return false;
        }
        let mut key: BCRYPT_KEY_HANDLE = std::ptr::null_mut();
        // SAFETY: the structure decoded above; the key handle is destroyed below.
        let imported = unsafe {
            CryptImportPublicKeyInfoEx2(X509_ASN_ENCODING, info, 0, std::ptr::null(), &mut key)
        } != 0;
        // SAFETY: the structure CryptDecodeObjectEx allocated, freed once.
        unsafe { LocalFree(info as HLOCAL) };
        if !imported || key.is_null() {
            return false;
        }
        let mut hash = [0u8; 32];
        // SAFETY: the SHA-256 pseudo-handle, the message of its length and a buffer of 32 bytes.
        let hashed = unsafe {
            BCryptHash(
                BCRYPT_SHA256_ALG_HANDLE,
                std::ptr::null(),
                0,
                message.as_ptr(),
                message_len,
                hash.as_mut_ptr(),
                hash.len() as u32,
            )
        } == 0;
        let padding = BCRYPT_PKCS1_PADDING_INFO {
            pszAlgId: BCRYPT_SHA256_ALGORITHM,
        };
        // SAFETY: the imported key, its padding, the hash and the signature of their lengths.
        let verified = hashed
            && unsafe {
                BCryptVerifySignature(
                    key,
                    (&padding as *const BCRYPT_PKCS1_PADDING_INFO).cast(),
                    hash.as_ptr(),
                    hash.len() as u32,
                    signature.as_ptr(),
                    signature_len,
                    BCRYPT_PAD_PKCS1,
                )
            } == 0;
        // SAFETY: the key imported above, destroyed once.
        unsafe { BCryptDestroyKey(key) };
        verified
    }

    /// Checks `credentials` with Windows' own logon, in the service, and whether they are the
    /// account with SID `account`'s. The password is copied only into a buffer this function
    /// wipes before it returns.
    fn check_logon(account: &str, credentials: &Credentials) -> CredentialCheck {
        use windows_sys::Win32::Security::Credentials::CredUIParseUserNameW;
        use windows_sys::Win32::Security::{
            LogonUserW, LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT,
        };
        let Ok(typed) = std::str::from_utf8(credentials.password.as_bytes()) else {
            return CredentialCheck::Refused;
        };
        let mut password: Vec<u16> = typed.encode_utf16().chain(std::iter::once(0)).collect();
        let user = wide(&credentials.user);
        let given_domain = wide(&credentials.domain);
        // "DOMAIN\name" or "name@domain" as the person typed it, split as Windows splits it,
        // unless the credential prompt gave the domain apart.
        let mut name = [0u16; 514];
        let mut realm = [0u16; 256];
        // SAFETY: a NUL-terminated name and buffers of the sizes given.
        let parsed = credentials.domain.is_empty()
            && unsafe {
                CredUIParseUserNameW(
                    user.as_ptr(),
                    name.as_mut_ptr(),
                    514,
                    realm.as_mut_ptr(),
                    256,
                )
            } == 0;
        let (account_name, domain) = if parsed && realm[0] != 0 {
            (name.as_ptr(), realm.as_ptr())
        } else if !credentials.domain.is_empty() {
            (user.as_ptr(), given_domain.as_ptr())
        } else {
            (user.as_ptr(), std::ptr::null())
        };
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: NUL-terminated strings; the token is closed by OwnedHandle.
        let logged_on = unsafe {
            LogonUserW(
                account_name,
                domain,
                password.as_ptr(),
                LOGON32_LOGON_INTERACTIVE,
                LOGON32_PROVIDER_DEFAULT,
                &mut token,
            )
        } != 0;
        for unit in password.iter_mut() {
            // A volatile write, so the wipe is not optimised away.
            // SAFETY: a valid element of the buffer.
            unsafe { std::ptr::write_volatile(unit, 0) };
        }
        if !logged_on {
            return CredentialCheck::Refused;
        }
        let token = OwnedHandle(token);
        match token_user_sid(&token) {
            Ok(theirs) if theirs == account => CredentialCheck::Passed,
            // Right credentials, but another account's: they do not say the owner is here.
            Ok(_) => CredentialCheck::Refused,
            Err(error) => {
                CredentialCheck::Unavailable(format!("the account cannot be compared: {error}"))
            }
        }
    }

    /// The SID of the user the process `process` runs as, read from its token now.
    fn process_user_sid(process: HANDLE) -> Result<String, String> {
        use windows_sys::Win32::Security::TOKEN_QUERY;
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: a process handle the caller owns, opened by the service with full access.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        token_user_sid(&OwnedHandle(token)).map_err(|e| e.to_string())
    }

    /// The account with SID `sid` as `DOMAIN\name`, for the log; empty when Windows cannot
    /// name it.
    pub(super) fn account_name(sid: &str) -> String {
        use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
        use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
        use windows_sys::Win32::Security::{LookupAccountSidW, PSID};
        let text = wide(sid);
        let mut binary: PSID = std::ptr::null_mut();
        // SAFETY: a NUL-terminated string; the SID is freed below.
        if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut binary) } == 0 {
            return String::new();
        }
        let mut name = [0u16; 256];
        let mut domain = [0u16; 256];
        let (mut name_len, mut domain_len, mut kind) = (256u32, 256u32, 0);
        // SAFETY: a valid SID and buffers of the sizes given.
        let found = unsafe {
            LookupAccountSidW(
                std::ptr::null(),
                binary,
                name.as_mut_ptr(),
                &mut name_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut kind,
            )
        } != 0;
        // SAFETY: the SID ConvertStringSidToSidW allocated, freed once.
        unsafe { LocalFree(binary as HLOCAL) };
        if !found {
            return String::new();
        }
        let text = |buffer: &[u16], len: u32| {
            String::from_utf16_lossy(&buffer[..(len as usize).min(buffer.len())])
        };
        format!("{}\\{}", text(&domain, domain_len), text(&name, name_len))
    }

    struct WindowsProcess {
        /// The wait for the end; declared first, so it goes before the handle it waits on.
        watch: Option<CloseOnSignal>,
        process: OwnedHandle,
    }

    impl PromptProcess for WindowsProcess {
        fn exit_code(&mut self) -> Option<u32> {
            // SAFETY: a process handle this struct owns.
            if unsafe { WaitForSingleObject(self.process.0, 0) } != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0u32;
            // SAFETY: the same handle, and an out pointer that outlives the call.
            if unsafe { GetExitCodeProcess(self.process.0, &mut code) } == 0 {
                return Some(exit::FAILED);
            }
            Some(code)
        }

        fn end(&mut self) {
            // SAFETY: a process handle this struct owns; ending an ended process does nothing.
            unsafe { TerminateProcess(self.process.0, exit::FAILED) };
        }

        fn close_on_exit(&mut self, closer: Closer) -> Result<(), String> {
            let watch = CloseOnSignal::new(self.process.0, closer).map_err(|e| e.to_string())?;
            self.watch = Some(watch);
            Ok(())
        }
    }

    /// Runs the window program's part of an approval when `args` ask for one, and returns its
    /// exit code; `None` when they do not, and the program goes on as a window host.
    pub fn run_helper(args: &[String], program: &Path) -> Option<u32> {
        Some(match helper_mode(args)? {
            HelperMode::Invalid => exit::BAD_ARGUMENTS,
            HelperMode::ScreenReader => {
                if screen_reader_here() {
                    exit::SCREEN_READER_RUNNING
                } else {
                    exit::NO_SCREEN_READER
                }
            }
            HelperMode::Deliver { pipe } => deliver(&pipe, pipe.as_bytes()),
            HelperMode::Ask { pipe, words: _ } => {
                if uac_enabled() {
                    elevate(program, &pipe)
                } else if !crate::pipe::current_process_is_administrator() {
                    exit::NOT_ADMINISTRATOR
                } else {
                    // With UAC off there is no administrator dialog: an administrator's
                    // programs run with its rights already, and the service asks the owner
                    // check as the one check.
                    let said: Vec<u8> = [pipe.as_bytes(), NO_DIALOG].concat();
                    deliver(&pipe, &said)
                }
            }
            HelperMode::Owner { pipe, words } => owner_check::prove(&pipe, &words),
        })
    }

    /// Sends `said` to the service on `pipe`: the approval, as the elevated copy.
    fn deliver(pipe: &str, said: &[u8]) -> u32 {
        let mut connector = NamedPipeConnector {
            name: pipe.to_string(),
        };
        let Ok(mut connection) = connector.connect(DELIVER_WAIT) else {
            return exit::NOT_DELIVERED;
        };
        if connection.send(said).is_err() {
            return exit::NOT_DELIVERED;
        }
        match connection.recv(Some(DELIVER_WAIT)) {
            Ok(answer) if answer == RECEIVED => exit::APPROVED,
            _ => exit::NOT_DELIVERED,
        }
    }

    /// Whether UAC is on: `EnableLUA` is not 0. On when it cannot be read, as Windows has it by
    /// default.
    fn uac_enabled() -> bool {
        uac_on(policy_value("EnableLUA"))
    }

    /// The User Account Control policy value `name` (`EnableLUA`, `ConsentPromptBehaviorAdmin`)
    /// as the registry holds it now, or `None` when it cannot be read.
    fn policy_value(name: &str) -> Option<u32> {
        use windows_sys::Win32::System::Registry::{
            RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD,
        };
        let key = wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System");
        let value = wide(name);
        let mut data = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: NUL-terminated names and a DWORD buffer of the size given.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast(),
                &mut size,
            )
        };
        (status == 0).then_some(data)
    }

    /// Runs this program elevated to deliver the approval, which brings up the UAC prompt with
    /// its name and icon, and waits for it. Its exit code is the answer.
    fn elevate(program: &Path, pipe: &str) -> u32 {
        use windows_sys::Win32::System::Com::{
            CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        use windows_sys::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
        // SAFETY: this thread's COM, which the shell needs; kept for the life of the program.
        unsafe {
            CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        let verb = wide("runas");
        let file = wide(&program.to_string_lossy());
        let parameters = wide(&format!("{APPROVED_ARGUMENT} {pipe}"));
        // SAFETY: plain data, zero is its documented initial state.
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = parameters.as_ptr();
        info.nShow = SW_HIDE;
        // SAFETY: a filled structure whose strings outlive the call.
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            let error = std::io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                exit::REFUSED
            } else {
                exit::ELEVATION_FAILED
            };
        }
        if info.hProcess.is_null() {
            return exit::ELEVATION_FAILED;
        }
        let process = OwnedHandle(info.hProcess);
        // The service ends this program when nobody answers in time.
        // SAFETY: the elevated process's handle, owned above.
        unsafe { WaitForSingleObject(process.0, u32::MAX) };
        let mut code = exit::FAILED;
        // SAFETY: the same handle, and an out pointer that outlives the call.
        if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
            return exit::FAILED;
        }
        code
    }

    /// The owner check the window program runs in the user's session, as the user. It takes the
    /// service's challenge over the pipe and answers it with proof the service verifies itself:
    /// Windows Hello signs the challenge with the account's DSA key (made through Hello at the
    /// account's first check), or, for an account without Hello, the account's own Windows
    /// credential prompt hands over what was typed for the service to check with Windows. The
    /// key is made only after the account's credentials, typed into that same prompt, passed
    /// the service's check. This program decides nothing: a "passed" from it would prove
    /// nothing, so it sends none.
    mod owner_check {
        use dsa_host_core::owner_proof::{
            CredentialCheck, Credentials, KeyStep, OwnerChallenge, OwnerProof, Password,
        };
        use dsa_transport::Connector;
        use windows::core::HSTRING;
        use windows::Security::Credentials::{
            KeyCredential, KeyCredentialCreationOption, KeyCredentialManager, KeyCredentialStatus,
        };
        use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
        use windows_future::{AsyncOperationCompletedHandler, IAsyncOperation};
        use windows_sys::Win32::Foundation::{ERROR_CANCELLED, HWND};

        use super::{
            exit, owner_check_text_for, wide, AskedWords, NamedPipeConnector, DELIVER_WAIT,
            RECEIVED,
        };
        use crate::root_approval::OWNER_KEY_NAME;

        /// Why the owner check gives no proof.
        enum Ended {
            /// The person refused or dismissed it.
            Refused,
            /// It could not be shown; the detail says why.
            Unavailable(String),
        }

        /// A key Windows Hello made: its public key, and its signature of the challenge.
        type NewKey = (Vec<u8>, Vec<u8>);

        /// What Windows Hello did with a request.
        enum Hello<T> {
            Done(T),
            /// The person chose their password instead of Hello.
            PrefersPassword,
        }

        /// Answers the service's challenge on `pipe`, with `words` saying who asks and what it
        /// runs, and returns the program's exit code.
        pub(super) fn prove(pipe: &str, words: &AskedWords) -> u32 {
            let mut connector = NamedPipeConnector {
                name: pipe.to_string(),
            };
            let Ok(mut connection) = connector.connect(DELIVER_WAIT) else {
                return exit::NOT_DELIVERED;
            };
            if connection.send(pipe.as_bytes()).is_err() {
                return exit::NOT_DELIVERED;
            }
            let challenge = connection
                .recv(Some(DELIVER_WAIT))
                .ok()
                .and_then(|frame| OwnerChallenge::decode(&frame));
            let Some(challenge) = challenge else {
                return exit::NOT_DELIVERED;
            };
            // The service checks the credentials of a round that makes a key before the key is
            // made, and says whether they passed.
            let mut gate = |given: Credentials| -> Result<CredentialCheck, Ended> {
                let mut frame = given.encode_for_gate();
                drop(given);
                let sent = connection.send(&frame);
                dsa_host_core::owner_proof::wipe(&mut frame);
                let closed = |_| Ended::Unavailable("the service's pipe closed".to_string());
                sent.map_err(closed)?;
                // The service answers once Windows has checked them, or closes the pipe.
                let answer = connection.recv(None).map_err(closed)?;
                CredentialCheck::decode(&answer).ok_or_else(|| {
                    Ended::Unavailable("the service answered the credentials unreadably".into())
                })
            };
            let proof = match answer(&challenge, words, &mut gate) {
                Ok(proof) => proof,
                Err(Ended::Refused) => return exit::REFUSED,
                Err(Ended::Unavailable(why)) => {
                    eprintln!("root: the owner check could not be shown: {why}");
                    return exit::OWNER_CHECK_UNAVAILABLE;
                }
            };
            let Some(mut frame) = proof.encode() else {
                return exit::FAILED;
            };
            // The password, if any, is wiped with the proof here and with the frame below.
            drop(proof);
            let sent = connection.send(&frame);
            dsa_host_core::owner_proof::wipe(&mut frame);
            if sent.is_err() {
                return exit::NOT_DELIVERED;
            }
            match connection.recv(Some(DELIVER_WAIT)) {
                Ok(answer) if answer == RECEIVED => exit::APPROVED,
                _ => exit::NOT_DELIVERED,
            }
        }

        /// The proof for `challenge`, asked of the person over a window of this program that
        /// carries the app's name, icon and the sentence of what it asks, as Windows Hello's
        /// own dialog has no words of the app's. A round that makes a key shows the account's
        /// credential prompt first and hands what was typed to `gate`, the service's check;
        /// Windows Hello makes the key only once they passed.
        fn answer(
            challenge: &OwnerChallenge,
            words: &AskedWords,
            gate: &mut dyn FnMut(Credentials) -> Result<CredentialCheck, Ended>,
        ) -> Result<OwnerProof, Ended> {
            let message = owner_check_text_for(words);
            let caption = match words.label.trim() {
                "" => "Desktop Subsystem for Android".to_string(),
                label => label.to_string(),
            };
            let window = OwnerWindow::new(&caption, &message).map_err(Ended::Unavailable)?;
            let asked = challenge.message.clone();
            let credentials_only = |window: HWND| -> Result<OwnerProof, Ended> {
                Ok(OwnerProof::Credentials {
                    challenge: asked.clone(),
                    credentials: credentials(window, &caption, &message)?,
                })
            };
            if !hello_supported() {
                return credentials_only(window.0);
            }
            match challenge.step {
                KeyStep::Sign => {
                    let Some(key) = open_key()? else {
                        return Ok(OwnerProof::KeyMissing {
                            challenge: asked.clone(),
                        });
                    };
                    match sign(&key, &asked)? {
                        Hello::Done(signature) => Ok(OwnerProof::Signed {
                            challenge: asked.clone(),
                            signature,
                        }),
                        Hello::PrefersPassword => credentials_only(window.0),
                    }
                }
                // The account's first key, or a new one after the key no longer verified: the
                // account's credentials first, checked by the service, then the key.
                KeyStep::Create | KeyStep::Replace => {
                    let given = credentials(window.0, &caption, &message)?;
                    match gate(given)? {
                        CredentialCheck::Passed => {}
                        CredentialCheck::Refused => return Err(Ended::Refused),
                        CredentialCheck::Unavailable(why) => return Err(Ended::Unavailable(why)),
                    }
                    match new_key(&asked)? {
                        Hello::Done((public_key, signature)) => Ok(OwnerProof::NewKey {
                            challenge: asked.clone(),
                            public_key,
                            signature,
                        }),
                        // The credentials that passed are the proof; nothing is typed twice.
                        Hello::PrefersPassword => Ok(OwnerProof::CredentialsChecked {
                            challenge: asked.clone(),
                        }),
                    }
                }
            }
        }

        fn hello_error(error: windows::core::Error) -> Ended {
            Ended::Unavailable(format!("Windows Hello: {error}"))
        }

        /// What a Hello `status` means; `Ok(None)` for a key that is not there.
        fn hello_status(status: KeyCredentialStatus) -> Result<Option<Hello<()>>, Ended> {
            if status == KeyCredentialStatus::Success {
                Ok(Some(Hello::Done(())))
            } else if status == KeyCredentialStatus::NotFound {
                Ok(None)
            } else if status == KeyCredentialStatus::UserPrefersPassword {
                Ok(Some(Hello::PrefersPassword))
            } else if status == KeyCredentialStatus::UserCanceled {
                Err(Ended::Refused)
            } else if status == KeyCredentialStatus::SecurityDeviceLocked {
                Err(Ended::Unavailable(
                    "Windows Hello is locked after too many tries".to_string(),
                ))
            } else {
                Err(Ended::Unavailable(format!(
                    "Windows Hello answered with status {}",
                    status.0
                )))
            }
        }

        /// Whether Windows Hello is set up for this account. No when Windows cannot say, and
        /// the credential prompt asks instead.
        fn hello_supported() -> bool {
            match finish(KeyCredentialManager::IsSupportedAsync()) {
                Ok(supported) => supported,
                Err(Ended::Unavailable(why)) => {
                    eprintln!(
                        "root: Windows Hello cannot be asked, so the credential prompt asks: {why}"
                    );
                    false
                }
                Err(Ended::Refused) => false,
            }
        }

        /// The account's DSA key, or `None` when Windows Hello no longer has it.
        fn open_key() -> Result<Option<KeyCredential>, Ended> {
            let found = finish(KeyCredentialManager::OpenAsync(&HSTRING::from(
                OWNER_KEY_NAME,
            )))?;
            match hello_status(found.Status().map_err(hello_error)?)? {
                None => Ok(None),
                Some(_) => found.Credential().map(Some).map_err(hello_error),
            }
        }

        /// Makes the account's DSA key through Windows Hello, replacing any old one, and has it
        /// sign `message`: its public key and the signature.
        fn new_key(message: &[u8]) -> Result<Hello<NewKey>, Ended> {
            let made = finish(KeyCredentialManager::RequestCreateAsync(
                &HSTRING::from(OWNER_KEY_NAME),
                KeyCredentialCreationOption::ReplaceExisting,
            ))?;
            match hello_status(made.Status().map_err(hello_error)?)? {
                Some(Hello::Done(())) => {}
                Some(Hello::PrefersPassword) => return Ok(Hello::PrefersPassword),
                None => return Err(Ended::Unavailable("Windows Hello made no key".to_string())),
            }
            let key = made.Credential().map_err(hello_error)?;
            let public_key = bytes_of(
                &key.RetrievePublicKeyWithDefaultBlobType()
                    .map_err(hello_error)?,
            )?;
            Ok(match sign(&key, message)? {
                Hello::Done(signature) => Hello::Done((public_key, signature)),
                Hello::PrefersPassword => Hello::PrefersPassword,
            })
        }

        /// Has Windows Hello sign `message` with `key`, which asks the person first.
        fn sign(key: &KeyCredential, message: &[u8]) -> Result<Hello<Vec<u8>>, Ended> {
            let writer = DataWriter::new().map_err(hello_error)?;
            writer.WriteBytes(message).map_err(hello_error)?;
            let data = writer.DetachBuffer().map_err(hello_error)?;
            let signed = finish(key.RequestSignAsync(&data))?;
            match hello_status(signed.Status().map_err(hello_error)?)? {
                Some(Hello::Done(())) => Ok(Hello::Done(bytes_of(
                    &signed.Result().map_err(hello_error)?,
                )?)),
                Some(Hello::PrefersPassword) => Ok(Hello::PrefersPassword),
                None => Ok(Hello::PrefersPassword),
            }
        }

        fn bytes_of(buffer: &IBuffer) -> Result<Vec<u8>, Ended> {
            let length = buffer.Length().map_err(hello_error)?;
            let reader = DataReader::FromBuffer(buffer).map_err(hello_error)?;
            let mut bytes = vec![0u8; length as usize];
            reader.ReadBytes(&mut bytes).map_err(hello_error)?;
            Ok(bytes)
        }

        /// Waits for `operation` while this thread handles its window's messages, so the
        /// window with the app's name stays drawn; Windows' completion of the operation ends
        /// the wait, with no polling.
        fn finish<T: windows_core::RuntimeType + 'static>(
            operation: windows::core::Result<IAsyncOperation<T>>,
        ) -> Result<T, Ended> {
            use windows_sys::Win32::System::Threading::GetCurrentThreadId;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, GetMessageW, PostThreadMessageW, TranslateMessage, MSG, WM_QUIT,
            };
            let operation = operation.map_err(hello_error)?;
            // SAFETY: a plain query.
            let thread = unsafe { GetCurrentThreadId() };
            let done = AsyncOperationCompletedHandler::<T>::new(move |_, _| {
                // SAFETY: a message to this program's own thread, which ends its loop below.
                unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
                Ok(())
            });
            operation.SetCompleted(&done).map_err(hello_error)?;
            loop {
                // SAFETY: plain data, zero is its documented initial state.
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                // SAFETY: a message for any window of this thread; it waits without polling.
                if unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } <= 0 {
                    break;
                }
                // SAFETY: the message just taken.
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            operation.GetResults().map_err(hello_error)
        }

        /// A window of this program, in front, with the app's name and icon in its title bar
        /// and the owner check's sentence in it, that the owner check's dialogs belong to.
        /// Taken down when dropped.
        struct OwnerWindow(HWND, Option<windows_sys::Win32::Graphics::Gdi::HFONT>);

        impl OwnerWindow {
            fn new(caption: &str, message: &str) -> Result<OwnerWindow, String> {
                use windows_sys::Win32::Graphics::Gdi::{CreateFontIndirectW, HFONT};
                use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
                use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    CreateWindowExW, GetClientRect, GetSystemMetrics, LoadIconW, SendMessageW,
                    SetForegroundWindow, SystemParametersInfoW, ICON_BIG, ICON_SMALL,
                    NONCLIENTMETRICSW, SM_CXSCREEN, SM_CYSCREEN, SPI_GETNONCLIENTMETRICS,
                    WM_SETFONT, WM_SETICON, WS_CAPTION, WS_CHILD, WS_EX_TOPMOST, WS_POPUP,
                    WS_VISIBLE,
                };
                // The dialog class, so the window has a dialog's background and draws no text
                // of its own; the sentence is a static control in it.
                let class = wide("#32770");
                let static_class = wide("STATIC");
                let title = wide(caption);
                let text = wide(message);
                // SAFETY: this program's own module.
                let module = unsafe { GetModuleHandleW(std::ptr::null()) };
                // SAFETY: plain queries.
                let (dpi, screen_x, screen_y) = unsafe {
                    (
                        GetDpiForSystem().max(96) as i32,
                        GetSystemMetrics(SM_CXSCREEN),
                        GetSystemMetrics(SM_CYSCREEN),
                    )
                };
                let scaled = |n: i32| n * dpi / 96;
                let (width, height) = (scaled(460), scaled(170));
                // SAFETY: a system window class and NUL-terminated strings that outlive the
                // call; the window is destroyed when dropped.
                let window = unsafe {
                    CreateWindowExW(
                        WS_EX_TOPMOST,
                        class.as_ptr(),
                        title.as_ptr(),
                        WS_POPUP | WS_CAPTION | WS_VISIBLE,
                        (screen_x - width) / 2,
                        (screen_y - height) / 2,
                        width,
                        height,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        module,
                        std::ptr::null(),
                    )
                };
                if window.is_null() {
                    return Err(format!(
                        "no window for the owner check: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                // SAFETY: plain data, zero is its documented initial state.
                let mut client: windows_sys::Win32::Foundation::RECT =
                    unsafe { std::mem::zeroed() };
                // SAFETY: the window made above and a RECT to fill.
                unsafe { GetClientRect(window, &mut client) };
                let margin = scaled(16);
                // SAFETY: the window made above as parent, and strings that outlive the call.
                let sentence = unsafe {
                    CreateWindowExW(
                        0,
                        static_class.as_ptr(),
                        text.as_ptr(),
                        WS_CHILD | WS_VISIBLE,
                        margin,
                        margin,
                        (client.right - 2 * margin).max(1),
                        (client.bottom - 2 * margin).max(1),
                        window,
                        std::ptr::null_mut(),
                        module,
                        std::ptr::null(),
                    )
                };
                // The sentence in the font Windows uses for its own messages.
                // SAFETY: plain data, zero is its documented initial state.
                let mut metrics: NONCLIENTMETRICSW = unsafe { std::mem::zeroed() };
                metrics.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
                // SAFETY: a get action that fills the structure of the size given.
                let read = unsafe {
                    SystemParametersInfoW(
                        SPI_GETNONCLIENTMETRICS,
                        metrics.cbSize,
                        (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
                        0,
                    )
                } != 0;
                let font: Option<HFONT> = if read && !sentence.is_null() {
                    // SAFETY: the font Windows described; deleted when the window is dropped.
                    let font = unsafe { CreateFontIndirectW(&metrics.lfMessageFont) };
                    if !font.is_null() {
                        // SAFETY: the static control made above and the font made here.
                        unsafe { SendMessageW(sentence, WM_SETFONT, font as usize, 1) };
                    }
                    Some(font).filter(|font| !font.is_null())
                } else {
                    None
                };
                // The icon group by its resource number, as MAKEINTRESOURCE gives it: the app's,
                // as this program is the app's window program.
                let icon_name = dsa_exe_resources::ICON_GROUP_ID as usize as *const u16;
                // SAFETY: this program's module and its own icon resource.
                let icon = unsafe { LoadIconW(module, icon_name) };
                if !icon.is_null() {
                    // SAFETY: a window this thread made, and an icon loaded above.
                    unsafe {
                        SendMessageW(window, WM_SETICON, ICON_BIG as usize, icon as isize);
                        SendMessageW(window, WM_SETICON, ICON_SMALL as usize, icon as isize);
                    }
                }
                // SAFETY: the same window.
                unsafe { SetForegroundWindow(window) };
                Ok(OwnerWindow(window, font))
            }
        }

        impl Drop for OwnerWindow {
            fn drop(&mut self) {
                use windows_sys::Win32::Graphics::Gdi::DeleteObject;
                use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
                // SAFETY: a window this thread made, destroyed once with its static control.
                unsafe { DestroyWindow(self.0) };
                if let Some(font) = self.1 {
                    // SAFETY: the font made for the window, no longer used by it.
                    unsafe { DeleteObject(font) };
                }
            }
        }

        /// Asks the account's own Windows credentials in Windows' credential prompt, over
        /// `window`, and returns what was typed, for the service to check. Nothing here checks
        /// them; the password's copies are wiped.
        fn credentials(window: HWND, caption: &str, message: &str) -> Result<Credentials, Ended> {
            use windows_sys::Win32::Security::Credentials::{
                CredUIPromptForWindowsCredentialsW, CredUnPackAuthenticationBufferW,
                CREDUIWIN_ENUMERATE_CURRENT_USER, CREDUI_INFOW, CRED_PACK_PROTECTED_CREDENTIALS,
            };
            use windows_sys::Win32::System::Com::CoTaskMemFree;
            let caption = wide(caption);
            let text = wide(message);
            let info = CREDUI_INFOW {
                cbSize: std::mem::size_of::<CREDUI_INFOW>() as u32,
                hwndParent: window,
                pszMessageText: text.as_ptr(),
                pszCaptionText: caption.as_ptr(),
                hbmBanner: std::ptr::null_mut(),
            };
            let mut package = 0u32;
            let mut buffer: *mut core::ffi::c_void = std::ptr::null_mut();
            let mut size = 0u32;
            // SAFETY: a filled structure whose strings outlive the call; the buffer it hands
            // back is cleared and freed below.
            let status = unsafe {
                CredUIPromptForWindowsCredentialsW(
                    &info,
                    0,
                    &mut package,
                    std::ptr::null(),
                    0,
                    &mut buffer,
                    &mut size,
                    std::ptr::null_mut(),
                    CREDUIWIN_ENUMERATE_CURRENT_USER,
                )
            };
            if status == ERROR_CANCELLED {
                return Err(Ended::Refused);
            }
            if status != 0 {
                return Err(Ended::Unavailable(format!(
                    "the credential prompt failed: {}",
                    std::io::Error::from_raw_os_error(status as i32)
                )));
            }
            let mut user = [0u16; 514];
            let mut domain = [0u16; 256];
            let mut password = [0u16; 512];
            let (mut user_len, mut domain_len, mut password_len) = (514u32, 256u32, 512u32);
            // SAFETY: the buffer the prompt gave, of its size, and output buffers of the sizes
            // given. The protected password is decrypted here, in the account's own session,
            // as only this account can.
            let unpacked = unsafe {
                CredUnPackAuthenticationBufferW(
                    CRED_PACK_PROTECTED_CREDENTIALS,
                    buffer,
                    size,
                    user.as_mut_ptr(),
                    &mut user_len,
                    domain.as_mut_ptr(),
                    &mut domain_len,
                    password.as_mut_ptr(),
                    &mut password_len,
                )
            } != 0;
            // SAFETY: the prompt's buffer, cleared before it is freed once.
            unsafe {
                std::ptr::write_bytes(buffer.cast::<u8>(), 0, size as usize);
                CoTaskMemFree(buffer);
            }
            let text_of = |buffer: &[u16]| {
                let end = buffer
                    .iter()
                    .position(|&unit| unit == 0)
                    .unwrap_or(buffer.len());
                String::from_utf16_lossy(&buffer[..end])
            };
            let given = unpacked.then(|| {
                let end = password
                    .iter()
                    .position(|&unit| unit == 0)
                    .unwrap_or(password.len());
                // UTF-8 into a buffer that never grows, so no copy of the password is left
                // behind in memory a reallocation freed. One UTF-16 unit is at most 3 bytes.
                let mut typed = Vec::with_capacity(end * 3);
                for unit in char::decode_utf16(password[..end].iter().copied()) {
                    let mut utf8 = [0u8; 4];
                    let unit = unit.unwrap_or(char::REPLACEMENT_CHARACTER);
                    typed.extend_from_slice(unit.encode_utf8(&mut utf8).as_bytes());
                    dsa_host_core::owner_proof::wipe(&mut utf8);
                }
                Credentials {
                    user: text_of(&user),
                    domain: text_of(&domain),
                    password: Password::new(typed),
                }
            });
            for unit in password.iter_mut() {
                // A volatile write, so the wipe is not optimised away.
                // SAFETY: a valid element of the buffer.
                unsafe { std::ptr::write_volatile(unit, 0) };
            }
            given.ok_or_else(|| Ended::Unavailable("the credentials could not be read".to_string()))
        }
    }
}
