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
//! the user: it asks Windows Hello (`UserConsentVerifier`, over a window of its own that carries
//! the app's name and icon), and when Hello is not set up for the account, the account's own
//! Windows credential prompt, whose password it checks with Windows and whose account must be
//! the one it runs as. Its pass comes back through a pipe only SYSTEM and the session user may
//! open, from a client Windows says is the session user.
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
pub use self::os::{run_helper, screen_reader_running, UacPrompt};

#[cfg(windows)]
mod os {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use dsa_host_core::root_approval::{
        Account, ApprovalPrompt, ApprovalRequest, PromptAnswer, Purpose,
    };
    use dsa_transport::{Closer, Connector};
    use windows_sys::Win32::Foundation::{ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcessToken, TerminateProcess, WaitForSingleObject,
    };

    use super::{
        admin_approval_with, approval_arguments, elevates_without_dialog, exit, helper_mode,
        owner_arguments, owner_pipe_sddl, pipe_name, prompt_program, screen_reader_of_exit, uac_on,
        wait_for_delivery, AskedWords, HelperMode, PromptProcess, APPROVAL_PIPE_SDDL,
        APPROVED_ARGUMENT, NO_DIALOG, RECEIVED, SCREEN_READER_ARGUMENT,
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
        let wait = SCREEN_READER_WAIT.as_millis() as u32;
        // SAFETY: a process handle the call above returned and `process` owns.
        if unsafe { WaitForSingleObject(process.0, wait) } != WAIT_OBJECT_0 {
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
            // Switching to owner-only approval is DSA's own request, under its own name.
            if request.purpose == Purpose::OwnerMode {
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

    impl UacPrompt {
        /// Starts the program `request` is asked under in the user's session with the arguments
        /// `arguments` makes for a fresh pipe, which `sddl` (made from the session user's SID)
        /// guards, and waits at most `timeout` for a client `accepted` admits. The session
        /// user's SID is read from the started program's own token, as Windows holds it now.
        fn run(
            &self,
            request: &ApprovalRequest,
            timeout: Duration,
            sddl: &str,
            arguments: impl Fn(&str) -> String,
            accepted: &dyn Fn(&dsa_transport::local::Peer, &str) -> bool,
        ) -> Result<(super::Delivered, String), PromptAnswer> {
            let secret = dsa_protocol::auth::nonce().map_err(PromptAnswer::Unavailable)?;
            let pipe = pipe_name(&secret);
            let mut listener = NamedPipeListener::bind(&pipe, sddl).map_err(|error| {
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
            let delivered = wait_for_delivery(
                &mut listener,
                pipe.as_bytes(),
                &mut helper,
                timeout,
                &|peer| accepted(peer, &session_sid),
            )?;
            Ok((delivered, session_sid))
        }
    }

    impl ApprovalPrompt for UacPrompt {
        fn ask(&self, request: &ApprovalRequest, timeout: Duration) -> PromptAnswer {
            // The program's own words say how long it has, which is longer while a screen
            // reader runs.
            let words = AskedWords::of(request).within(timeout);
            let answered = self.run(
                request,
                timeout,
                APPROVAL_PIPE_SDDL,
                |pipe| approval_arguments(pipe, &words),
                &|peer, _| peer.administrator,
            );
            match answered {
                // The policy is read now, for this request: an administrator who changed it a
                // moment ago is asked by the rule that holds when the answer arrives.
                Ok((delivered, session_sid)) => PromptAnswer::ApprovedBy(admin_approval_with(
                    &delivered,
                    &session_sid,
                    elevates_without_dialog(
                        policy_value("EnableLUA"),
                        policy_value("ConsentPromptBehaviorAdmin"),
                    ),
                    &account_name,
                )),
                Err(answer) => answer,
            }
        }

        fn check_owner(&self, request: &ApprovalRequest, timeout: Duration) -> PromptAnswer {
            let words = AskedWords::of(request).within(timeout);
            // Only the account Android belongs to can pass: its pipe admits only that account
            // and SYSTEM, and the client has to be the account the program was started as.
            let answered = self.run(
                request,
                timeout,
                &owner_pipe_sddl(&self.sid),
                |pipe| owner_arguments(pipe, &words),
                &|peer, session_sid| peer.user == session_sid && peer.user == self.sid,
            );
            match answered {
                Ok((delivered, _)) if !delivered.no_dialog => PromptAnswer::Approved,
                Ok(_) => PromptAnswer::Denied,
                Err(answer) => answer,
            }
        }

        fn owner(&self) -> Option<Account> {
            Some(Account::new(&self.sid, &account_name(&self.sid)))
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
            HelperMode::Owner { pipe, words } => match owner_check::verify(&words) {
                owner_check::Checked::Passed => deliver(&pipe, pipe.as_bytes()),
                owner_check::Checked::Refused => exit::REFUSED,
                owner_check::Checked::Unavailable(why) => {
                    eprintln!("root: the owner check could not be shown: {why}");
                    exit::OWNER_CHECK_UNAVAILABLE
                }
            },
        })
    }

    /// Sends `said` to the service on `pipe`: the approval, as the elevated copy, or the owner
    /// check's pass.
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

    /// The owner check the window program runs in the user's session, as the user: Windows
    /// Hello, or the account's own Windows credential prompt when Hello is not set up for it.
    mod owner_check {
        use windows_sys::Win32::Foundation::{ERROR_CANCELLED, HANDLE, HWND};

        use super::{owner_check_text_for, wide, AskedWords, OwnedHandle};

        /// How the owner check ended.
        pub(super) enum Checked {
            Passed,
            Refused,
            Unavailable(String),
        }

        /// Asks the account's owner to confirm it is them, over a window of this program that
        /// carries the app's name and icon, so Windows names the app the check is for.
        pub(super) fn verify(words: &AskedWords) -> Checked {
            let message = owner_check_text_for(words);
            let caption = match words.label.trim() {
                "" => "Desktop Subsystem for Android".to_string(),
                label => label.to_string(),
            };
            let window = match OwnerWindow::new(&caption) {
                Ok(window) => window,
                Err(why) => return Checked::Unavailable(why),
            };
            match hello(window.0, &message) {
                Some(checked) => checked,
                None => credentials(window.0, &caption, &message),
            }
        }

        /// A small window of this program, in front, with the app's name and icon, that the
        /// owner check's dialog belongs to. Taken down when dropped.
        struct OwnerWindow(HWND);

        impl OwnerWindow {
            fn new(caption: &str) -> Result<OwnerWindow, String> {
                use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    CreateWindowExW, GetSystemMetrics, LoadIconW, SendMessageW,
                    SetForegroundWindow, ICON_BIG, ICON_SMALL, SM_CXSCREEN, SM_CYSCREEN,
                    WM_SETICON, WS_POPUP, WS_VISIBLE,
                };
                let class = wide("STATIC");
                let title = wide(caption);
                // SAFETY: this program's own module.
                let module = unsafe { GetModuleHandleW(std::ptr::null()) };
                // SAFETY: plain metrics queries.
                let (x, y) = unsafe {
                    (
                        GetSystemMetrics(SM_CXSCREEN) / 2,
                        GetSystemMetrics(SM_CYSCREEN) / 2,
                    )
                };
                // SAFETY: a system window class and NUL-terminated strings that outlive the
                // call; the window is destroyed when dropped.
                let window = unsafe {
                    CreateWindowExW(
                        0,
                        class.as_ptr(),
                        title.as_ptr(),
                        WS_POPUP | WS_VISIBLE,
                        x,
                        y,
                        1,
                        1,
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
                Ok(OwnerWindow(window))
            }
        }

        impl Drop for OwnerWindow {
            fn drop(&mut self) {
                use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
                // SAFETY: a window this thread made, destroyed once.
                unsafe { DestroyWindow(self.0) };
            }
        }

        /// Asks Windows Hello over `window`. `None` when Hello is not set up for the account
        /// (or not on this computer), and the credential prompt asks instead. The answer is
        /// waited for while this thread handles its window's messages; Windows' completion of
        /// the request ends the wait.
        fn hello(window: HWND, message: &str) -> Option<Checked> {
            use windows::core::HSTRING;
            use windows::Security::Credentials::UI::{
                UserConsentVerificationResult as Verification, UserConsentVerifier,
                UserConsentVerifierAvailability,
            };
            use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
            use windows_future::{AsyncOperationCompletedHandler, IAsyncOperation};
            use windows_sys::Win32::System::Threading::GetCurrentThreadId;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, GetMessageW, PostThreadMessageW, TranslateMessage, MSG, WM_QUIT,
            };
            let available = UserConsentVerifier::CheckAvailabilityAsync().and_then(|op| op.join());
            match available {
                Ok(available) if available == UserConsentVerifierAvailability::Available => {}
                Ok(_) => return None,
                Err(error) => {
                    eprintln!("root: Windows Hello cannot be asked, so the credential prompt asks: {error}");
                    return None;
                }
            }
            let interop = match windows::core::factory::<
                UserConsentVerifier,
                IUserConsentVerifierInterop,
            >() {
                Ok(interop) => interop,
                Err(error) => return Some(Checked::Unavailable(format!("Windows Hello: {error}"))),
            };
            // SAFETY: a window of this thread, and a message that outlives the call.
            let asked: windows::core::Result<IAsyncOperation<Verification>> = unsafe {
                interop.RequestVerificationForWindowAsync(
                    windows::Win32::Foundation::HWND(window),
                    &HSTRING::from(message),
                )
            };
            let operation = match asked {
                Ok(operation) => operation,
                Err(error) => return Some(Checked::Unavailable(format!("Windows Hello: {error}"))),
            };
            // SAFETY: a plain query.
            let thread = unsafe { GetCurrentThreadId() };
            let done = AsyncOperationCompletedHandler::new(move |_, _| {
                // SAFETY: a message to this program's own thread, which ends its loop below.
                unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
                Ok(())
            });
            if let Err(error) = operation.SetCompleted(&done) {
                return Some(Checked::Unavailable(format!("Windows Hello: {error}")));
            }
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
            let result = match operation.GetResults() {
                Ok(result) => result,
                Err(error) => return Some(Checked::Unavailable(format!("Windows Hello: {error}"))),
            };
            if result == Verification::Verified {
                Some(Checked::Passed)
            } else if result == Verification::NotConfiguredForUser
                || result == Verification::DeviceNotPresent
                || result == Verification::DisabledByPolicy
            {
                None
            } else if result == Verification::DeviceBusy {
                Some(Checked::Unavailable("Windows Hello is busy".to_string()))
            } else {
                // Cancelled, or too many tries.
                Some(Checked::Refused)
            }
        }

        /// Asks the account's own Windows credentials, as Windows' credential prompt shows them
        /// for the signed-in account, checks them with Windows, and passes only when they are
        /// this program's own account's.
        fn credentials(window: HWND, caption: &str, message: &str) -> Checked {
            use windows_sys::Win32::Security::Credentials::{
                CredUIParseUserNameW, CredUIPromptForWindowsCredentialsW,
                CredUnPackAuthenticationBufferW, CREDUIWIN_ENUMERATE_CURRENT_USER, CREDUI_INFOW,
            };
            use windows_sys::Win32::Security::{
                LogonUserW, LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT,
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
                return Checked::Refused;
            }
            if status != 0 {
                return Checked::Unavailable(format!(
                    "the credential prompt failed: {}",
                    std::io::Error::from_raw_os_error(status as i32)
                ));
            }
            let mut user = [0u16; 514];
            let mut domain = [0u16; 256];
            let mut password = [0u16; 512];
            let (mut user_len, mut domain_len, mut password_len) = (514u32, 256u32, 512u32);
            // SAFETY: the buffer the prompt gave, of its size, and output buffers of the sizes
            // given.
            let unpacked = unsafe {
                CredUnPackAuthenticationBufferW(
                    0,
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
            if !unpacked {
                clear(&mut password);
                return Checked::Unavailable("the credentials could not be read".to_string());
            }
            // "DOMAIN\name" or "name@domain" as the person typed it, split as Windows splits it.
            let mut name = [0u16; 514];
            let mut realm = [0u16; 256];
            // SAFETY: a NUL-terminated name and buffers of the sizes given.
            let parsed = unsafe {
                CredUIParseUserNameW(
                    user.as_ptr(),
                    name.as_mut_ptr(),
                    514,
                    realm.as_mut_ptr(),
                    256,
                )
            } == 0;
            let (account, realm_ptr) = if parsed && realm[0] != 0 {
                (name.as_ptr(), realm.as_ptr())
            } else {
                (user.as_ptr(), std::ptr::null())
            };
            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: NUL-terminated strings; the token is closed by OwnedHandle.
            let logged_on = unsafe {
                LogonUserW(
                    account,
                    realm_ptr,
                    password.as_ptr(),
                    LOGON32_LOGON_INTERACTIVE,
                    LOGON32_PROVIDER_DEFAULT,
                    &mut token,
                )
            } != 0;
            clear(&mut password);
            if !logged_on {
                return Checked::Refused;
            }
            let token = OwnedHandle(token);
            let theirs = crate::pipe::token_user_sid(&token);
            let mine = crate::pipe::current_user_sid();
            match (theirs, mine) {
                (Ok(theirs), Ok(mine)) if theirs == mine => Checked::Passed,
                (Ok(_), Ok(_)) => Checked::Refused,
                (Err(error), _) | (_, Err(error)) => {
                    Checked::Unavailable(format!("the account cannot be compared: {error}"))
                }
            }
        }

        /// Overwrites a password buffer so it does not stay in memory.
        fn clear(buffer: &mut [u16]) {
            for unit in buffer.iter_mut() {
                // SAFETY: a valid element of the buffer; volatile so the write is kept.
                unsafe { std::ptr::write_volatile(unit, 0) };
            }
        }
    }
}
