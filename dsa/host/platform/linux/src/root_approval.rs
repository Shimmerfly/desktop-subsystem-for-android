//! The administrator prompt on Linux: polkit.
//!
//! When an Android app asks for root and the host's policy wants the administrator's word, the
//! service asks polkit to authorize DSA's action (`io.github.thisisthepy.DSA.root-elevation`,
//! installed in `/usr/share/polkit-1/actions` by the packages) for the requesting user's
//! desktop session, with user interaction allowed. The polkit agent of that session then asks
//! for an administrator's password, as it does for any other program; the action's default is
//! `auth_admin` and polkit keeps no authorization, so each grant is a fresh decision. The
//! details name the app, its package and the command, and set the prompt's message to them.
//!
//! polkit agents take an icon by theme name only (`polkit.icon_name`, which polkit honours
//! for a caller running as root, as the service does). The user's compositor keeps each
//! app's icon in the user's icon theme under the app's entry ID, so the prompt names that
//! icon, and DSA's own only for an app whose icon is not there.
//!
//! A prompt that times out is cancelled (`CancelCheckAuthorization`), which takes the agent's
//! dialog down. A dismissed dialog is a refusal.
//!
//! Who approved: polkit does not tell the program which account authenticated, so when the
//! session's user is one of polkit's administrator identities, the service asks DSA's second
//! action ([`OWNER_ACTION_ID`], `auth_self`) instead: the user's own authentication confirms
//! both the authority and the owner, and the session's user is the approver. Otherwise it asks
//! `auth_admin`, and the core follows it with the owner check (the same `auth_self` action);
//! the log then keeps the action and the time, which polkitd's own record in the system log
//! (ident `polkitd`, facility `authpriv`) names the authenticated account under.
//!
//! polkit has no call that lists its administrator identities (the rules' `addAdminRule`), so
//! the service reads the rules as polkit does, in its order, and takes an answer only from a
//! rule that returns a plain list ([`admin_identities`]). A rule it cannot read for sure makes
//! the user not an administrator here, which asks `auth_admin` and then the owner: one more
//! dialog, never one less.
//!
//! The rules (the details, which session is asked, what each answer means) are plain
//! functions, tested on every host through a fake [`Authority`]; the system bus behind
//! [`SystemBusAuthority`] is Linux only.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dsa_host_core::root_approval::{
    Account, AdminApproval, ApprovalPrompt, ApprovalRequest, Approver, PromptAnswer, Purpose,
};
use dsa_host_core::root_requester::Requester;

use crate::shell::desktop_entry;

/// DSA's polkit action, as the policy file defines it.
pub const ACTION_ID: &str = "io.github.thisisthepy.DSA.root-elevation";

/// DSA's polkit action for the owner check: the account's own authentication (`auth_self`).
pub const OWNER_ACTION_ID: &str = "io.github.thisisthepy.DSA.root-owner";

/// Where polkit (0.106 and later) reads its JavaScript rules. For one file name, the one in
/// `/etc` comes first.
pub const RULES_DIRS: [&str; 2] = ["/etc/polkit-1/rules.d", "/usr/share/polkit-1/rules.d"];

/// Where polkit 0.105 reads `AdminIdentities`, which it takes from the last file that sets it.
pub const LOCAL_AUTHORITY_DIR: &str = "/etc/polkit-1/localauthority.conf.d";

/// Files polkit reads, each its name and its text.
pub type RuleFiles = Vec<(String, String)>;

/// A host account as the OS has it: its uid, name and groups.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnixAccount {
    pub uid: u32,
    pub name: String,
    pub groups: Vec<String>,
}

/// polkit's administrator identities (`unix-user:<name or uid>`, `unix-group:<name>`), from
/// its JavaScript rules in the order it runs them (`rules`, each a file name and its text), or
/// from polkit 0.105's `AdminIdentities` (`local_authority`) when there are no rules. The first
/// `addAdminRule` decides, as in polkit. `None` when that rule does anything but return a plain
/// list, as DSA cannot tell then what polkit would answer. Without any, polkit's own default:
/// the root user.
pub fn admin_identities(
    rules: &[(String, String)],
    local_authority: &[(String, String)],
) -> Option<Vec<String>> {
    for (_, text) in rules {
        let text = without_comments(text);
        if let Some(at) = text.find("addAdminRule") {
            let rest = &text[at + "addAdminRule".len()..];
            let open = rest.find('{')?;
            return plain_list(matching_body(&rest[open..])?);
        }
    }
    if rules.is_empty() {
        let mut found = None;
        for (_, text) in local_authority {
            for line in text.lines() {
                if let Some(value) = line.trim().strip_prefix("AdminIdentities=") {
                    found = Some(
                        value
                            .split(';')
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                            .map(str::to_string)
                            .collect(),
                    );
                }
            }
        }
        if found.is_some() {
            return found;
        }
    }
    Some(vec!["unix-user:0".to_string()])
}

/// `text` with its `//` and `/* */` comments taken out (outside strings).
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                out.push(c);
                if c == '\\' {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                } else if c == q {
                    quote = None;
                }
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                out.push(c);
            }
            None if c == '/' && chars.peek() == Some(&'/') => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            None if c == '/' && chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for next in chars.by_ref() {
                    if last == '*' && next == '/' {
                        break;
                    }
                    last = next;
                }
                out.push(' ');
            }
            None => out.push(c),
        }
    }
    out
}

/// What is between the brace `text` starts with and the one that closes it.
fn matching_body(text: &str) -> Option<&str> {
    let mut depth = 0usize;
    for (at, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[1..at]);
                }
            }
            _ => {}
        }
    }
    None
}

/// The identities of a function body that is only `return ["...", ...];`.
fn plain_list(body: &str) -> Option<Vec<String>> {
    let list = body.trim().strip_prefix("return")?.trim();
    let list = list.strip_suffix(';').unwrap_or(list).trim();
    let inner = list.strip_prefix('[')?.strip_suffix(']')?;
    let mut identities = Vec::new();
    for item in inner.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let unquoted = item
            .strip_prefix('"')
            .and_then(|i| i.strip_suffix('"'))
            .or_else(|| item.strip_prefix('\'').and_then(|i| i.strip_suffix('\'')))?;
        if unquoted.contains(['"', '\'', '\\']) {
            return None;
        }
        identities.push(unquoted.to_string());
    }
    Some(identities)
}

/// Whether `account` is one of `identities`.
pub fn is_admin_identity(identities: &[String], account: &UnixAccount) -> bool {
    identities.iter().any(|identity| {
        if let Some(user) = identity.strip_prefix("unix-user:") {
            user == account.name || user == account.uid.to_string()
        } else if let Some(group) = identity.strip_prefix("unix-group:") {
            account.groups.iter().any(|mine| mine == group)
        } else {
            false
        }
    })
}

/// The policy file's name, in the packaging folder and once installed.
pub const POLICY_FILE: &str = "io.github.thisisthepy.DSA.policy";

/// Where the packages install the policy file, the folder polkit reads actions from.
pub const POLICY_DIR: &str = "/usr/share/polkit-1/actions";

/// The icon the prompt shows: DSA's, from the hicolor theme the packages install it in.
pub const ICON_NAME: &str = "io.github.thisisthepy.DSA";

/// `CheckAuthorization`'s flag that lets polkit ask the person.
pub const ALLOW_USER_INTERACTION: u32 = 1;

/// The D-Bus error polkit answers with when the check was cancelled.
pub const CANCELLED_ERROR: &str = "org.freedesktop.PolicyKit1.Error.Cancelled";

/// The details the check carries. `polkit.message` and `polkit.icon_name` set the agent's
/// message and icon (polkit lets only a root caller set them, and the service is root); the
/// rest name the request for the agent and for rules that read them.
///
/// The message names who asks in the user's language: an app by its label with its package
/// beside it, `adb shell` as the developer shell, Android's own services in words.
pub fn details(request: &ApprovalRequest, icon_name: &str) -> Vec<(String, String)> {
    let language = request.language();
    // With no command named, the words say what is asked instead (any command, a shell), as
    // every host's prompt does, set in parentheses.
    let command = match request.purpose {
        Purpose::Run if !request.command.is_empty() => request.command_line(),
        _ => format!("({})", request.command_text_in(language)),
    };
    vec![
        ("polkit.message".into(), request.message_in(language)),
        ("polkit.icon_name".into(), icon_name.into()),
        ("app".into(), request.name_in(language)),
        ("package".into(), request.package().to_string()),
        ("detail".into(), request.detail_in(language)),
        ("command".into(), command),
    ]
}

/// The icon theme name the prompt shows for who asks: the app's own icon (the first app's that
/// has one, for apps sharing a user ID), a terminal for the developer shell, the system
/// settings icon for Android's own services, and DSA's when none of those is there. The
/// generic names are the freedesktop icon naming specification's, which every icon theme has.
pub fn prompt_icon_name(request: &ApprovalRequest, theme: Option<&Path>) -> String {
    match request.requester() {
        Requester::DeveloperShell => SHELL_ICON_NAME.to_string(),
        Requester::System => SYSTEM_ICON_NAME.to_string(),
        Requester::SharedApps => request
            .shared_apps
            .iter()
            .map(|app| icon_name_for(&app.package_name, theme))
            .find(|name| name != ICON_NAME)
            .unwrap_or_else(|| ICON_NAME.to_string()),
        Requester::App => icon_name_for(request.package(), theme),
    }
}

/// The icon the prompt shows for the developer shell: a terminal.
pub const SHELL_ICON_NAME: &str = "utilities-terminal";

/// The icon the prompt shows for Android's own services: the system settings.
pub const SYSTEM_ICON_NAME: &str = "preferences-system";

/// The icon theme name the prompt shows for `package`: the app's own, when the user's
/// compositor has put it in the user's icon theme folder `theme`
/// (`~/.local/share/icons/hicolor`), else DSA's.
pub fn icon_name_for(package: &str, theme: Option<&Path>) -> String {
    let installed = theme.is_some_and(|theme| {
        desktop_entry::THEME_SIZES
            .into_iter()
            .any(|size| desktop_entry::theme_icon_path(theme, package, size).is_file())
    });
    if installed {
        desktop_entry::icon_name(package)
    } else {
        ICON_NAME.to_string()
    }
}

/// The ID the check is cancelled by, unique to the request.
pub fn cancellation_id(uid: u32, request: &ApprovalRequest) -> String {
    format!("dsa-root-{uid}-{}", request.request_id)
}

/// One login session, as logind lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSession {
    pub id: String,
    pub uid: u32,
    /// Whether the session is in front on its seat.
    pub active: bool,
    /// `wayland`, `x11`, `tty` and so on.
    pub kind: String,
    /// Whether the session is a remote one (ssh).
    pub remote: bool,
}

impl LoginSession {
    fn graphical(&self) -> bool {
        matches!(self.kind.as_str(), "wayland" | "x11" | "mir")
    }
}

/// The session the prompt goes to: the user's desktop session in front, else any desktop
/// session of theirs, else any local session of theirs. Their windows, and so the app's, are
/// in the desktop session; its polkit agent is the one that asks.
pub fn pick_session(sessions: &[LoginSession], uid: u32) -> Option<String> {
    let mine: Vec<&LoginSession> = sessions
        .iter()
        .filter(|s| s.uid == uid && !s.remote)
        .collect();
    let rank = |s: &&LoginSession| match (s.graphical(), s.active) {
        (true, true) => 0,
        (true, false) => 1,
        (false, true) => 2,
        (false, false) => 3,
    };
    mine.into_iter().min_by_key(rank).map(|s| s.id.clone())
}

/// What `CheckAuthorization` answered.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CheckResult {
    pub is_authorized: bool,
    pub is_challenge: bool,
    pub details: HashMap<String, String>,
}

/// Why `CheckAuthorization` gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    /// The check was cancelled, as after a timeout.
    Cancelled,
    /// polkit could not be reached, or refused the call; the detail says why.
    Failed(String),
}

/// What the check's answer means for the request. A dialog the person closed is a refusal
/// polkit marks `polkit.dismissed`; a cancelled check is the host's own withdrawal.
pub fn answer_of(result: Result<CheckResult, CheckError>) -> PromptAnswer {
    match result {
        Ok(result) if result.is_authorized => PromptAnswer::Approved,
        Ok(result) => {
            if result.details.get("polkit.dismissed").map(String::as_str) == Some("true") {
                PromptAnswer::Cancelled
            } else if result.is_challenge {
                // Only returned without user interaction, which is always allowed here.
                PromptAnswer::Unavailable("polkit would not ask the person".to_string())
            } else {
                PromptAnswer::Denied
            }
        }
        Err(CheckError::Cancelled) => PromptAnswer::Cancelled,
        Err(CheckError::Failed(why)) => PromptAnswer::Unavailable(why),
    }
}

/// polkit and logind, as the prompt uses them.
pub trait Authority: Send + Sync {
    /// Every login session.
    fn sessions(&self) -> Result<Vec<LoginSession>, String>;
    /// Checks the polkit action `action` for the session, letting polkit ask the person, and
    /// waits for the answer.
    fn check_as(
        &self,
        action: &str,
        session_id: &str,
        details: &[(String, String)],
        cancellation_id: &str,
    ) -> Result<CheckResult, CheckError> {
        let _ = action;
        self.check(session_id, details, cancellation_id)
    }
    /// The account with `uid`, as the OS has it now. `None` when it cannot say; the prompt then
    /// asks the administrator alone and counts the approval as the session user's, as before
    /// accounts were compared, which only a stand-in that shows no dialog does.
    fn account(&self, uid: u32) -> Option<UnixAccount> {
        let _ = uid;
        None
    }
    /// polkit's rules files in the order it runs them, and polkit 0.105's local authority
    /// files, each a file name and its text, as they are on disk now.
    fn admin_rules(&self) -> (RuleFiles, RuleFiles) {
        (Vec::new(), Vec::new())
    }
    /// Checks DSA's action for the session, letting polkit ask the person, and waits for the
    /// answer.
    fn check(
        &self,
        session_id: &str,
        details: &[(String, String)],
        cancellation_id: &str,
    ) -> Result<CheckResult, CheckError>;
    /// Cancels the check made with `cancellation_id`.
    fn cancel(&self, cancellation_id: &str);
}

/// The administrator prompt of one user's Android, through polkit.
pub struct PolkitPrompt<A: Authority> {
    authority: A,
    uid: u32,
    /// The user's icon theme folder, where their apps' icons are looked for.
    theme: Option<PathBuf>,
}

impl<A: Authority> PolkitPrompt<A> {
    /// The prompt for the user `uid`, asked in their desktop session.
    pub fn new(authority: A, uid: u32) -> PolkitPrompt<A> {
        PolkitPrompt {
            authority,
            uid,
            theme: None,
        }
    }

    /// The same, showing each app's own icon from the icon theme of the user whose home is
    /// `home`, where their compositor keeps it.
    pub fn with_home(mut self, home: &Path) -> PolkitPrompt<A> {
        self.theme = Some(home.join(".local/share/icons/hicolor"));
        self
    }
}

impl<A: Authority> PolkitPrompt<A> {
    /// The user's desktop session to ask in.
    fn session(&self) -> Result<String, PromptAnswer> {
        let sessions = self
            .authority
            .sessions()
            .map_err(|why| PromptAnswer::Unavailable(format!("logind: {why}")))?;
        pick_session(&sessions, self.uid).ok_or_else(|| {
            PromptAnswer::Unavailable(format!(
                "user {} has no login session on this computer to ask in",
                self.uid
            ))
        })
    }

    fn account_of(account: &UnixAccount) -> Account {
        Account::new(&account.uid.to_string(), &account.name)
    }
}

/// The ID the owner check is cancelled by, unique to the request.
pub fn owner_cancellation_id(uid: u32, request: &ApprovalRequest) -> String {
    format!("{}-owner", cancellation_id(uid, request))
}

impl<A: Authority> ApprovalPrompt for PolkitPrompt<A> {
    /// polkit's dialog has no time limit of its own; the host withdraws it after `_timeout`.
    fn ask(&self, request: &ApprovalRequest, _timeout: Duration) -> PromptAnswer {
        let session = match self.session() {
            Ok(session) => session,
            Err(answer) => return answer,
        };
        let icon = prompt_icon_name(request, self.theme.as_deref());
        let details = details(request, &icon);
        let cancel = cancellation_id(self.uid, request);
        // Read now, as an account's groups and polkit's rules can change at any time.
        let Some(account) = self.authority.account(self.uid) else {
            return answer_of(self.authority.check(&session, &details, &cancel));
        };
        let (rules, local_authority) = self.authority.admin_rules();
        let administrator = admin_identities(&rules, &local_authority)
            .is_some_and(|identities| is_admin_identity(&identities, &account));
        let owner = Self::account_of(&account);
        if administrator {
            // The user's own authentication confirms both their authority and that it is them.
            return match answer_of(self.authority.check_as(
                OWNER_ACTION_ID,
                &session,
                &details,
                &cancel,
            )) {
                PromptAnswer::Approved => PromptAnswer::ApprovedBy(AdminApproval {
                    approver: Approver::Account(owner.clone()),
                    owner,
                }),
                other => other,
            };
        }
        match answer_of(
            self.authority
                .check_as(ACTION_ID, &session, &details, &cancel),
        ) {
            PromptAnswer::Approved => PromptAnswer::ApprovedBy(AdminApproval {
                approver: Approver::Unnamed {
                    trace: format!(
                        "polkit action {ACTION_ID}; polkitd writes the account that \
                         authenticated to the system log (ident polkitd, facility authpriv) \
                         at this time"
                    ),
                },
                owner,
            }),
            other => other,
        }
    }

    fn withdraw(&self, request: &ApprovalRequest) {
        self.authority.cancel(&cancellation_id(self.uid, request));
    }

    /// The owner check is polkit's `auth_self`, which the service asks of polkitd itself over
    /// the system bus. polkitd has its agent authenticate the session's user and answers the
    /// service directly, so its answer is already verified: no program in the user's session
    /// can stand in for it. That is why the Linux host needs no key and no challenge of its own
    /// (the core's owner proofs stay off here), unlike Windows and macOS, whose owner checks
    /// run outside the deciding process or through a key store.
    fn check_owner(&self, request: &ApprovalRequest, _timeout: Duration) -> PromptAnswer {
        let session = match self.session() {
            Ok(session) => session,
            Err(answer) => return answer,
        };
        let icon = prompt_icon_name(request, self.theme.as_deref());
        let mut details = details(request, &icon);
        let language = request.language();
        for (key, value) in &mut details {
            if key == "polkit.message" {
                *value = request.owner_check_text_in(language);
            }
        }
        answer_of(self.authority.check_as(
            OWNER_ACTION_ID,
            &session,
            &details,
            &owner_cancellation_id(self.uid, request),
        ))
    }

    fn withdraw_owner_check(&self, request: &ApprovalRequest) {
        self.authority
            .cancel(&owner_cancellation_id(self.uid, request));
    }

    fn owner(&self) -> Option<Account> {
        self.authority
            .account(self.uid)
            .map(|account| Self::account_of(&account))
    }
}

#[cfg(target_os = "linux")]
pub use system_bus::SystemBusAuthority;

#[cfg(target_os = "linux")]
mod system_bus {
    use std::collections::HashMap;

    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, Value};

    use super::{
        Authority, CheckError, CheckResult, LoginSession, RuleFiles, UnixAccount, ACTION_ID,
        ALLOW_USER_INTERACTION, CANCELLED_ERROR, LOCAL_AUTHORITY_DIR, RULES_DIRS,
    };

    const POLKIT: &str = "org.freedesktop.PolicyKit1";
    const POLKIT_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
    const POLKIT_AUTHORITY: &str = "org.freedesktop.PolicyKit1.Authority";
    const LOGIND: &str = "org.freedesktop.login1";
    const LOGIND_PATH: &str = "/org/freedesktop/login1";
    const LOGIND_MANAGER: &str = "org.freedesktop.login1.Manager";
    const LOGIND_SESSION: &str = "org.freedesktop.login1.Session";

    /// polkit and logind on the system bus. One connection makes both the check and its
    /// cancellation, as polkit takes a cancellation only from the caller that made the check.
    pub struct SystemBusAuthority {
        connection: Connection,
    }

    impl SystemBusAuthority {
        pub fn connect() -> Result<SystemBusAuthority, String> {
            let connection = Connection::system().map_err(|e| format!("the system bus: {e}"))?;
            Ok(SystemBusAuthority { connection })
        }
    }

    impl Authority for SystemBusAuthority {
        fn sessions(&self) -> Result<Vec<LoginSession>, String> {
            let reply = self
                .connection
                .call_method(
                    Some(LOGIND),
                    LOGIND_PATH,
                    Some(LOGIND_MANAGER),
                    "ListSessions",
                    &(),
                )
                .map_err(|e| format!("listing the sessions: {e}"))?;
            let listed: Vec<(String, u32, String, String, OwnedObjectPath)> = reply
                .body()
                .deserialize()
                .map_err(|e| format!("the session list is unreadable: {e}"))?;
            let mut sessions = Vec::new();
            for (id, uid, _user, _seat, path) in listed {
                let Ok(session) =
                    Proxy::new(&self.connection, LOGIND, path.as_str(), LOGIND_SESSION)
                else {
                    continue;
                };
                sessions.push(LoginSession {
                    id,
                    uid,
                    active: session.get_property::<bool>("Active").unwrap_or(false),
                    kind: session.get_property::<String>("Type").unwrap_or_default(),
                    remote: session.get_property::<bool>("Remote").unwrap_or(false),
                });
            }
            Ok(sessions)
        }

        fn check(
            &self,
            session_id: &str,
            details: &[(String, String)],
            cancellation_id: &str,
        ) -> Result<CheckResult, CheckError> {
            self.check_as(ACTION_ID, session_id, details, cancellation_id)
        }

        fn check_as(
            &self,
            action: &str,
            session_id: &str,
            details: &[(String, String)],
            cancellation_id: &str,
        ) -> Result<CheckResult, CheckError> {
            let mut subject: HashMap<&str, Value<'_>> = HashMap::new();
            subject.insert("session-id", Value::from(session_id));
            let details: HashMap<&str, &str> = details
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            let reply = self.connection.call_method(
                Some(POLKIT),
                POLKIT_PATH,
                Some(POLKIT_AUTHORITY),
                "CheckAuthorization",
                &(
                    ("unix-session", subject),
                    action,
                    details,
                    ALLOW_USER_INTERACTION,
                    cancellation_id,
                ),
            );
            let reply = match reply {
                Ok(reply) => reply,
                Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == CANCELLED_ERROR => {
                    return Err(CheckError::Cancelled)
                }
                Err(e) => return Err(CheckError::Failed(format!("polkit: {e}"))),
            };
            let (is_authorized, is_challenge, details): (bool, bool, HashMap<String, String>) =
                reply
                    .body()
                    .deserialize()
                    .map_err(|e| CheckError::Failed(format!("polkit's answer: {e}")))?;
            Ok(CheckResult {
                is_authorized,
                is_challenge,
                details,
            })
        }

        fn account(&self, uid: u32) -> Option<UnixAccount> {
            account(uid)
        }

        fn admin_rules(&self) -> (RuleFiles, RuleFiles) {
            let mut rules: Vec<(String, String)> = Vec::new();
            for dir in RULES_DIRS {
                let mut found = files(dir, ".rules");
                // For one file name, the one in /etc comes first, as polkit runs it.
                found.retain(|(name, _)| !rules.iter().any(|(seen, _)| seen == name));
                rules.extend(found);
            }
            rules.sort_by(|a, b| a.0.cmp(&b.0));
            (rules, files(LOCAL_AUTHORITY_DIR, ".conf"))
        }

        fn cancel(&self, cancellation_id: &str) {
            if let Err(e) = self.connection.call_method(
                Some(POLKIT),
                POLKIT_PATH,
                Some(POLKIT_AUTHORITY),
                "CancelCheckAuthorization",
                &(cancellation_id,),
            ) {
                eprintln!("root: the timed out administrator prompt was not taken down: {e}");
            }
        }
    }

    /// The files in `dir` whose names end with `suffix`, by name, with their text.
    fn files(dir: &str, suffix: &str) -> Vec<(String, String)> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut found: Vec<(String, String)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.ends_with(suffix) {
                    return None;
                }
                let text = std::fs::read_to_string(entry.path()).ok()?;
                Some((name, text))
            })
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        found
    }

    /// The account with `uid` and the names of its groups, as the OS has them now.
    fn account(uid: u32) -> Option<UnixAccount> {
        use std::ffi::{CStr, CString};
        // SAFETY: the record is copied out at once, before another lookup can replace it.
        let (name, gid) = unsafe {
            let record = libc::getpwuid(uid);
            if record.is_null() || (*record).pw_name.is_null() {
                return None;
            }
            (
                CStr::from_ptr((*record).pw_name)
                    .to_string_lossy()
                    .into_owned(),
                (*record).pw_gid,
            )
        };
        let c_name = CString::new(name.clone()).ok()?;
        let mut count: libc::c_int = 64;
        let mut gids: Vec<libc::gid_t> = vec![0; count as usize];
        loop {
            // SAFETY: a NUL-terminated name and a buffer of `count` group IDs.
            let read =
                unsafe { libc::getgrouplist(c_name.as_ptr(), gid, gids.as_mut_ptr(), &mut count) };
            if read >= 0 {
                gids.truncate(count as usize);
                break;
            }
            gids.resize(count.max(1) as usize * 2, 0);
            count = gids.len() as libc::c_int;
        }
        let groups = gids
            .into_iter()
            .filter_map(|gid| {
                // SAFETY: the record is copied out at once.
                unsafe {
                    let group = libc::getgrgid(gid);
                    if group.is_null() || (*group).gr_name.is_null() {
                        return None;
                    }
                    Some(
                        CStr::from_ptr((*group).gr_name)
                            .to_string_lossy()
                            .into_owned(),
                    )
                }
            })
            .collect();
        Some(UnixAccount { uid, name, groups })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_host_core::ui_language::UiLanguage;
    use std::sync::Mutex;

    /// One check: the session, the details and the cancellation ID.
    type Check = (String, Vec<(String, String)>, String);

    struct FakeAuthority {
        sessions: Vec<LoginSession>,
        answer: Result<CheckResult, CheckError>,
        checks: Mutex<Vec<Check>>,
        cancelled: Mutex<Vec<String>>,
    }

    impl FakeAuthority {
        fn answering(answer: Result<CheckResult, CheckError>) -> FakeAuthority {
            FakeAuthority {
                sessions: vec![
                    session("c1", 1000, false, "tty"),
                    session("2", 1000, true, "wayland"),
                    session("3", 1001, true, "wayland"),
                ],
                answer,
                checks: Mutex::new(Vec::new()),
                cancelled: Mutex::new(Vec::new()),
            }
        }
    }

    impl Authority for FakeAuthority {
        fn sessions(&self) -> Result<Vec<LoginSession>, String> {
            Ok(self.sessions.clone())
        }
        fn check(
            &self,
            session_id: &str,
            details: &[(String, String)],
            cancellation_id: &str,
        ) -> Result<CheckResult, CheckError> {
            self.checks.lock().unwrap().push((
                session_id.to_string(),
                details.to_vec(),
                cancellation_id.to_string(),
            ));
            self.answer.clone()
        }
        fn cancel(&self, cancellation_id: &str) {
            self.cancelled
                .lock()
                .unwrap()
                .push(cancellation_id.to_string());
        }
    }

    fn session(id: &str, uid: u32, active: bool, kind: &str) -> LoginSession {
        LoginSession {
            id: id.into(),
            uid,
            active,
            kind: kind.into(),
            remote: false,
        }
    }

    fn request() -> ApprovalRequest {
        ApprovalRequest {
            request_id: 42,
            app: dsa_host_core::tasks::AppInfo {
                package_name: "com.example.backup".into(),
                label: "Backup".into(),
                ..Default::default()
            },
            shared_apps: Vec::new(),
            uid: 10_200,
            command: vec!["id".into()],
            interactive: false,
            purpose: Purpose::Run,
            language: String::new(),
        }
    }

    #[test]
    fn fr35_the_polkit_prompt_names_an_app_by_its_label_in_the_users_language() {
        let mut korean = request();
        korean.app.label = "백업".into();
        let korean = korean.with_language("ko-KR");
        let details = details(&korean, ICON_NAME);
        assert_eq!(
            detail(&details, "polkit.message"),
            "Android 앱 백업(com.example.backup)에서 다음 명령을 루트 권한으로 실행하려고 \
             합니다: `id`"
        );
        assert_eq!(detail(&details, "app"), "백업");
        assert_eq!(detail(&details, "detail"), "com.example.backup");
    }

    #[test]
    fn fr35_the_polkit_prompt_names_the_adb_shell_as_the_adb_shell() {
        let mut shell = request();
        shell.app.package_name = "com.android.shell".into();
        shell.app.label = "Shell".into();
        shell.uid = 2000;
        let shell = shell.with_language("ko_KR.UTF-8");
        let prompt = PolkitPrompt::new(FakeAuthority::answering(authorized(true, false)), 1000);
        assert_eq!(prompt.ask(&shell, WAIT), PromptAnswer::Approved);
        let checks = prompt.authority.checks.lock().unwrap();
        let details = &checks[0].1;
        assert_eq!(detail(details, "app"), "adb 셸");
        assert_eq!(
            detail(details, "polkit.message"),
            "adb 셸에서 다음 명령을 루트 권한으로 실행하려고 합니다: `id`"
        );
        // A terminal, not DSA's icon and not a package's.
        assert_eq!(detail(details, "polkit.icon_name"), SHELL_ICON_NAME);
        drop(checks);

        let mut system = request();
        system.app.package_name = "android".into();
        system.uid = 1000;
        assert_eq!(prompt_icon_name(&system, None), SYSTEM_ICON_NAME);
        assert_eq!(detail(&details_of(&system), "app"), "Android system");
    }

    fn details_of(request: &ApprovalRequest) -> Vec<(String, String)> {
        details(request, ICON_NAME)
    }

    const WAIT: Duration = dsa_host_core::root_approval::PROMPT_TIMEOUT;

    fn detail(details: &[(String, String)], key: &str) -> String {
        details
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .unwrap()
    }

    fn authorized(yes: bool, dismissed: bool) -> Result<CheckResult, CheckError> {
        let mut details = HashMap::new();
        if dismissed {
            details.insert("polkit.dismissed".to_string(), "true".to_string());
        }
        Ok(CheckResult {
            is_authorized: yes,
            is_challenge: false,
            details,
        })
    }

    #[test]
    fn fr35_polkit_answers_map_to_approved_denied_and_dismissed() {
        assert_eq!(answer_of(authorized(true, false)), PromptAnswer::Approved);
        assert_eq!(answer_of(authorized(false, false)), PromptAnswer::Denied);
        assert_eq!(answer_of(authorized(false, true)), PromptAnswer::Cancelled);
        assert_eq!(
            answer_of(Err(CheckError::Cancelled)),
            PromptAnswer::Cancelled
        );
        assert!(matches!(
            answer_of(Err(CheckError::Failed("no polkit".into()))),
            PromptAnswer::Unavailable(_)
        ));
    }

    #[test]
    fn fr35_the_polkit_check_names_the_app_in_the_users_desktop_session() {
        let prompt = PolkitPrompt::new(FakeAuthority::answering(authorized(true, false)), 1000);
        assert_eq!(prompt.ask(&request(), WAIT), PromptAnswer::Approved);
        let checks = prompt.authority.checks.lock().unwrap();
        let (session, details, cancel) = &checks[0];
        assert_eq!(session, "2");
        assert_eq!(cancel, "dsa-root-1000-42");
        let detail = |key: &str| detail(details, key);
        assert_eq!(
            detail("polkit.message"),
            "The Android app Backup (com.example.backup) wants to run `id` as root."
        );
        assert_eq!(detail("polkit.icon_name"), ICON_NAME);
        assert_eq!(detail("app"), "Backup");
        assert_eq!(detail("package"), "com.example.backup");
        assert_eq!(detail("command"), "id");
    }

    #[test]
    fn fr35_a_user_without_a_session_is_not_asked_and_is_refused() {
        let prompt = PolkitPrompt::new(FakeAuthority::answering(authorized(true, false)), 2000);
        assert!(matches!(
            prompt.ask(&request(), WAIT),
            PromptAnswer::Unavailable(_)
        ));
        assert!(prompt.authority.checks.lock().unwrap().is_empty());
    }

    #[test]
    fn fr35_the_polkit_dialog_shows_the_apps_own_icon_from_the_users_icon_theme() {
        let home = std::env::temp_dir().join(format!("dsa-polkit-icon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let theme = home.join(".local/share/icons/hicolor");
        let icon = desktop_entry::theme_icon_path(&theme, "com.example.backup", 192);
        std::fs::create_dir_all(icon.parent().unwrap()).unwrap();
        std::fs::write(&icon, b"\x89PNG").unwrap();

        let prompt = PolkitPrompt::new(FakeAuthority::answering(authorized(true, false)), 1000)
            .with_home(&home);
        assert_eq!(prompt.ask(&request(), WAIT), PromptAnswer::Approved);
        let mut other = request();
        other.app.package_name = "com.example.noicon".into();
        assert_eq!(prompt.ask(&other, WAIT), PromptAnswer::Approved);
        let checks = prompt.authority.checks.lock().unwrap();
        // The app's own icon, by the name its launcher entry and its windows use.
        assert_eq!(
            detail(&checks[0].1, "polkit.icon_name"),
            "dsa-com.example.backup"
        );
        // An app with no icon in the theme falls back to DSA's.
        assert_eq!(detail(&checks[1].1, "polkit.icon_name"), ICON_NAME);
        drop(checks);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn fr35_keeping_root_is_asked_through_polkit_without_a_command() {
        let keep = ApprovalRequest::keep_root(request().app);
        let details = details(&keep, ICON_NAME);
        assert_eq!(
            detail(&details, "command"),
            "(any command, from now on without asking each time)"
        );
        assert!(detail(&details, "polkit.message").contains("without asking each time"));
    }

    #[test]
    fn fr17_the_polkit_prompt_speaks_every_interface_language() {
        for language in UiLanguage::ALL {
            // Every detail is filled in the language the request asks in, and a named command
            // stays as it is.
            let asked = request().with_language(language.tag());
            let details = details(&asked, ICON_NAME);
            for (key, value) in &details {
                assert!(!value.trim().is_empty(), "{language:?} {key}");
                assert!(
                    !value.contains(char::from_u32(0x2014).unwrap()),
                    "{language:?} {key}: {value}"
                );
            }
            assert_eq!(detail(&details, "command"), "id");
            let kept = ApprovalRequest::keep_root(request().app).with_language(language.tag());
            assert_eq!(
                detail(&details_of(&kept), "command"),
                format!("({})", kept.command_text_in(language))
            );
            let mut shell_request = request().with_language(language.tag());
            shell_request.command.clear();
            assert_eq!(
                detail(&details_of(&shell_request), "command"),
                format!("({})", shell_request.command_text_in(language))
            );
        }
    }

    #[test]
    fn fr35_a_timed_out_polkit_check_is_cancelled_by_its_id() {
        let prompt = PolkitPrompt::new(FakeAuthority::answering(authorized(true, false)), 1000);
        prompt.withdraw(&request());
        assert_eq!(
            *prompt.authority.cancelled.lock().unwrap(),
            vec!["dsa-root-1000-42".to_string()]
        );
    }

    #[test]
    fn fr35_a_remote_session_is_never_asked() {
        let mut remote = session("9", 1000, true, "wayland");
        remote.remote = true;
        assert_eq!(pick_session(&[remote], 1000), None);
        assert_eq!(
            pick_session(
                &[
                    session("a", 1000, false, "wayland"),
                    session("b", 1000, true, "tty")
                ],
                1000
            ),
            Some("a".into())
        );
    }

    /// The packaging's policy file defines the action the prompt checks, asking for an
    /// administrator every time.
    #[test]
    fn fr35_the_polkit_policy_defines_the_action_for_administrators() {
        let policy = include_str!("../packaging/polkit/io.github.thisisthepy.DSA.policy");
        assert!(policy.contains(&format!("<action id=\"{ACTION_ID}\">")));
        for default in ["allow_any", "allow_inactive", "allow_active"] {
            assert!(
                policy.contains(&format!("<{default}>auth_admin</{default}>")),
                "{default} is not auth_admin"
            );
        }
        assert!(!policy.contains("auth_admin_keep"));
    }

    /// The policy's description and message, which an agent shows when the details do not
    /// set the message, are in every interface language, under the locale names polkit
    /// looks up.
    #[test]
    fn fr17_the_polkit_policy_speaks_every_interface_language() {
        let policy = include_str!("../packaging/polkit/io.github.thisisthepy.DSA.policy");
        assert!(!policy.contains(char::from_u32(0x2014).unwrap()));
        for language in UiLanguage::ALL {
            for key in crate::interface_language::locale_keys(language) {
                for tag in ["description", "message"] {
                    let open = format!("<{tag} xml:lang=\"{key}\">");
                    let at = policy
                        .find(&open)
                        .unwrap_or_else(|| panic!("the policy has no {tag} in {key}"));
                    let rest = &policy[at + open.len()..];
                    let text = &rest[..rest.find(&format!("</{tag}>")).unwrap()];
                    assert!(!text.trim().is_empty(), "{tag} in {key} is empty");
                    assert!(text.contains("Android"), "{tag} in {key}: {text}");
                }
            }
        }
    }

    /// Both packages install the policy file where polkit reads actions.
    #[test]
    fn fr35_the_packages_install_the_polkit_policy() {
        let script = include_str!("../packaging/build-packages.sh");
        let installed = format!("{POLICY_DIR}/{POLICY_FILE}");
        assert!(
            script.contains(&format!("\"$here/polkit/{POLICY_FILE}\"")),
            "build-packages.sh does not install the polkit policy"
        );
        assert!(
            script.contains(&format!("\"$stage{POLICY_DIR}/\"")),
            "build-packages.sh does not install into {installed}"
        );
        let workflow = include_str!("../../../../../.github/workflows/test-linux-package.yml");
        assert!(
            workflow.contains(&installed),
            "the package test does not look for {installed}"
        );
    }
    fn rules(files: &[(&str, &str)]) -> Vec<(String, String)> {
        files
            .iter()
            .map(|(name, text)| (name.to_string(), text.to_string()))
            .collect()
    }

    #[test]
    fn fr35_polkits_administrator_identities_are_read_as_polkit_runs_its_rules() {
        // Fedora and Arch: the wheel group.
        let fedora = rules(&[(
            "50-default.rules",
            "/* the default */\npolkit.addAdminRule(function(action, subject) {\n    return [\"unix-group:wheel\"];\n});\n",
        )]);
        assert_eq!(
            admin_identities(&fedora, &[]),
            Some(vec!["unix-group:wheel".to_string()])
        );
        // Debian and Ubuntu: a rule of their own runs before polkit's default.
        let debian = rules(&[
            (
                "40-debian-sudo.rules",
                "// sudo\npolkit.addAdminRule(function(action, subject) { return ['unix-group:sudo', \"unix-user:0\"]; });",
            ),
            (
                "50-default.rules",
                "polkit.addAdminRule(function(action, subject) { return [\"unix-user:0\"]; });",
            ),
        ]);
        assert_eq!(
            admin_identities(&debian, &[]),
            Some(vec![
                "unix-group:sudo".to_string(),
                "unix-user:0".to_string()
            ])
        );
        // A rule that decides by condition cannot be read for sure: nobody is taken for an
        // administrator, so the administrator and the owner are both asked.
        let conditional = rules(&[(
            "10-site.rules",
            "polkit.addAdminRule(function(action, subject) { if (subject.local) { return [\"unix-group:wheel\"]; } return null; });",
        )]);
        assert_eq!(admin_identities(&conditional, &[]), None);
        // polkit 0.105: no rules, AdminIdentities from the last file that sets it.
        let local = rules(&[
            (
                "50-localauthority.conf",
                "[Configuration]\nAdminIdentities=unix-user:0\n",
            ),
            (
                "51-debian-sudo.conf",
                "[Configuration]\nAdminIdentities=unix-group:sudo;unix-user:0\n",
            ),
        ]);
        assert_eq!(
            admin_identities(&[], &local),
            Some(vec![
                "unix-group:sudo".to_string(),
                "unix-user:0".to_string()
            ])
        );
        // Nothing at all: polkit's own default, the root user.
        assert_eq!(
            admin_identities(&[], &[]),
            Some(vec!["unix-user:0".to_string()])
        );
        let ann = UnixAccount {
            uid: 1000,
            name: "ann".into(),
            groups: vec!["ann".into(), "wheel".into()],
        };
        assert!(is_admin_identity(&["unix-group:wheel".into()], &ann));
        assert!(is_admin_identity(&["unix-user:ann".into()], &ann));
        assert!(is_admin_identity(&["unix-user:1000".into()], &ann));
        assert!(!is_admin_identity(&["unix-group:sudo".into()], &ann));
    }

    /// polkit and logind for a user whose account and groups the test gives, recording which
    /// action each check was for.
    struct AccountAuthority {
        groups: Vec<String>,
        rules: RuleFiles,
        answer: Result<CheckResult, CheckError>,
        checks: Mutex<Vec<Check>>,
    }

    impl Authority for AccountAuthority {
        fn sessions(&self) -> Result<Vec<LoginSession>, String> {
            Ok(vec![session("2", 1000, true, "wayland")])
        }
        fn check(
            &self,
            session_id: &str,
            details: &[(String, String)],
            cancellation_id: &str,
        ) -> Result<CheckResult, CheckError> {
            self.check_as(ACTION_ID, session_id, details, cancellation_id)
        }
        fn check_as(
            &self,
            action: &str,
            _session_id: &str,
            details: &[(String, String)],
            cancellation_id: &str,
        ) -> Result<CheckResult, CheckError> {
            self.checks.lock().unwrap().push((
                action.to_string(),
                details.to_vec(),
                cancellation_id.to_string(),
            ));
            self.answer.clone()
        }
        fn cancel(&self, _cancellation_id: &str) {}
        fn account(&self, uid: u32) -> Option<UnixAccount> {
            Some(UnixAccount {
                uid,
                name: "ann".into(),
                groups: self.groups.clone(),
            })
        }
        fn admin_rules(&self) -> (RuleFiles, RuleFiles) {
            (self.rules.clone(), Vec::new())
        }
    }

    fn account_authority(groups: &[&str]) -> AccountAuthority {
        AccountAuthority {
            groups: groups.iter().map(|g| g.to_string()).collect(),
            rules: rules(&[(
                "50-default.rules",
                "polkit.addAdminRule(function(action, subject) { return [\"unix-group:wheel\"]; });",
            )]),
            answer: authorized(true, false),
            checks: Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn fr35_a_polkit_administrator_is_asked_once_with_their_own_authentication() {
        let prompt = PolkitPrompt::new(account_authority(&["ann", "wheel"]), 1000);
        let PromptAnswer::ApprovedBy(approval) = prompt.ask(&request(), WAIT) else {
            panic!("not approved");
        };
        // auth_self confirmed both: the owner check does not follow.
        assert!(!approval.needs_owner_check());
        assert_eq!(approval.approver_shown(), "ann (1000)");
        let checks = prompt.authority.checks.lock().unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].0, OWNER_ACTION_ID);
    }

    #[test]
    fn fr35_a_standard_polkit_user_is_asked_for_an_administrator_and_then_the_owner() {
        let prompt = PolkitPrompt::new(account_authority(&["ann"]), 1000);
        let PromptAnswer::ApprovedBy(approval) = prompt.ask(&request(), WAIT) else {
            panic!("not approved");
        };
        // polkit does not name the administrator: the owner check follows, and the log keeps
        // what finds polkitd's own record.
        assert!(approval.needs_owner_check());
        assert!(approval.approver_shown().contains(ACTION_ID));
        assert!(approval.approver_shown().contains("polkitd"));
        assert_eq!(prompt.check_owner(&request(), WAIT), PromptAnswer::Approved);
        let checks = prompt.authority.checks.lock().unwrap();
        assert_eq!(checks[0].0, ACTION_ID);
        assert_eq!(checks[1].0, OWNER_ACTION_ID);
        assert_eq!(checks[1].2, "dsa-root-1000-42-owner");
        assert!(detail(&checks[1].1, "polkit.message").contains("Backup"));
        drop(checks);
        assert_eq!(prompt.owner(), Some(Account::new("1000", "ann")));
    }

    /// The owner check's action asks the account's own authentication.
    #[test]
    fn fr35_the_polkit_policy_defines_the_owner_check_as_the_users_own_authentication() {
        let policy = include_str!("../packaging/polkit/io.github.thisisthepy.DSA.policy");
        let at = policy
            .find(&format!("<action id=\"{OWNER_ACTION_ID}\">"))
            .expect("the policy has no owner check action");
        let action = &policy[at..];
        let action = &action[..action.find("</action>").unwrap()];
        for default in ["allow_any", "allow_inactive", "allow_active"] {
            assert!(
                action.contains(&format!("<{default}>auth_self</{default}>")),
                "{default} is not auth_self"
            );
        }
        for language in UiLanguage::ALL {
            for key in crate::interface_language::locale_keys(language) {
                assert!(
                    action.contains(&format!("<message xml:lang=\"{key}\">")),
                    "no message in {key}"
                );
            }
        }
    }
}
