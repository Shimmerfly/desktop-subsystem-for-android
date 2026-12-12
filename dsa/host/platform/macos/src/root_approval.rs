//! The administrator prompt on macOS: Authorization Services.
//!
//! When an Android app asks for root and the host's policy wants the administrator's word, the
//! agent asks Authorization Services for DSA's right (`io.github.thisisthepy.DSA.root-elevation`)
//! with interaction allowed. macOS then shows its own administrator dialog in the user's login
//! session, where the agent runs: an administrator's name and password approve. The dialog's
//! prompt names the app, its package and the command, and its icon is the app's own.
//!
//! The right is added to the authorization database the first time, with the system's
//! `authenticate-admin` rule: an administrator every time, nothing shared or kept, so each
//! grant is a fresh decision. DSA keeps its own per-app grace. Adding a right that does not
//! exist yet needs no prompt; a right that exists is left as the administrator has it.
//!
//! macOS has no call that takes the dialog down, so a prompt that times out stays until the
//! person answers it, and that late answer is ignored: the request has already failed.
//!
//! After an approval the agent reads which account the dialog authenticated
//! (`AuthorizationCopyInfo`, its `username`) and the account it runs as (the session user), and
//! reports both to the core ([`answer_of_rights`]); the core asks the owner check only when they
//! differ.
//!
//! The owner check is proof the core verifies, not a bare answer: a Secure Enclave key of the
//! account (tagged [`OWNER_KEY_TAG`], made at the account's first owner check) whose access
//! control needs the person's presence (`kSecAccessControlUserPresence`: Touch ID, or the
//! login password) signs the core's challenge, and the core checks the signature with the
//! public key it keeps for the account ([`MacOwnerKeys`]). Its dialog names the app, and is
//! withdrawn (`invalidate`) when it times out. Before the key is made, at the account's first
//! owner check and whenever it has to be made again, and on a Mac without a Secure Enclave,
//! the session owner's password is checked by Authorization Services itself (DSA's right
//! [`OWNER_RIGHT`], rule [`OWNER_RULE`]), whose answer comes to the agent from macOS directly.
//! The password window therefore comes first, and the key's Touch ID only after it passed.
//!
//! The rules (the right, the prompt's words, what each status means) are plain functions,
//! tested on every host through a fake [`Authorization`]; the calls into the Security framework
//! behind [`SecurityAuthorization`] are macOS only.

use std::path::{Path, PathBuf};

use std::time::Duration;

use dsa_host_core::owner_proof::{CredentialGate, OwnerChallenge, OwnerProof};
use dsa_host_core::root_approval::{
    Account, AdminApproval, ApprovalPrompt, ApprovalRequest, Approver, PromptAnswer, PromptIcon,
};
use dsa_host_core::ui_language::UiLanguage;

/// The words macOS's dialog shows: the sentence naming who asks in the user's language (an
/// app by its label with its package beside it, `adb shell` as the developer shell, Android's
/// own services in words), and the package or uid on a line of its own under it, as the
/// dialog has one text and no second line of its own.
pub fn prompt_text(request: &ApprovalRequest) -> String {
    let language = request.language();
    let message = request.message_in(language);
    match request.requester() {
        // The sentence already names the app's package, or the group's.
        dsa_host_core::root_requester::Requester::App
        | dsa_host_core::root_requester::Requester::SharedApps => message,
        _ => format!("{message}\n{}", request.detail_in(language)),
    }
}

/// DSA's right in the authorization database.
pub const RIGHT: &str = "io.github.thisisthepy.DSA.root-elevation";

/// The rule the right is added with: authenticate as an administrator, each time.
pub const RULE: &str = "authenticate-admin";

/// What the right is, as the authorization database describes it.
pub const DESCRIPTION: &str = "Run an Android app's command as root";

/// DSA's right that checks the session owner's own password, when the owner check's key has
/// to be made again or the Mac has no Secure Enclave to keep one.
pub const OWNER_RIGHT: &str = "io.github.thisisthepy.DSA.root-owner";

/// The rule the owner right is added with: the session owner authenticates, each time.
pub const OWNER_RULE: &str = "authenticate-session-owner";

/// What the owner right is, as the authorization database describes it.
pub const OWNER_DESCRIPTION: &str =
    "Confirm it is you before an Android app runs a command as root";

/// The application tag of the owner check's key in the Secure Enclave. The keychain is the
/// account's own, so one tag serves every account.
pub const OWNER_KEY_TAG: &str = "io.github.thisisthepy.DSA.root-owner";

/// What a failed signature by the owner check's key means: `code` is the `CFError`'s code
/// (an `OSStatus` or an `LAError`).
pub fn owner_sign_answer(code: i64, detail: &str) -> PromptAnswer {
    match code {
        // errSecUserCanceled.
        -128 => PromptAnswer::Cancelled,
        // errSecAuthFailed.
        -25293 => PromptAnswer::Denied,
        _ => owner_answer_of(false, code, detail),
    }
}

/// `errAuthorizationSuccess`.
pub const SUCCESS: i32 = 0;
/// `errAuthorizationDenied`: the credentials were wrong, or the account may not approve.
pub const DENIED: i32 = -60005;
/// `errAuthorizationCanceled`: the person closed the dialog.
pub const CANCELED: i32 = -60006;
/// `errAuthorizationInteractionNotAllowed`: no dialog can be shown, as outside a login
/// session.
pub const INTERACTION_NOT_ALLOWED: i32 = -60007;

/// What an Authorization Services status means for the request.
pub fn answer_of(status: i32) -> PromptAnswer {
    match status {
        SUCCESS => PromptAnswer::Approved,
        DENIED => PromptAnswer::Denied,
        CANCELED => PromptAnswer::Cancelled,
        INTERACTION_NOT_ALLOWED => PromptAnswer::Unavailable(
            "macOS would not show its administrator dialog outside a login session".to_string(),
        ),
        other => PromptAnswer::Unavailable(format!("Authorization Services failed ({other})")),
    }
}

/// Which account an approval in the rights dialog authenticated, as Authorization Services
/// said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authenticated {
    /// The implementation does not report it, and the approval counts as the session user's
    /// own, as it did before accounts were compared. Only a stand-in that shows no dialog
    /// answers this.
    NotReported,
    /// The account's name, as the dialog took it.
    Named(String),
    /// Authorization Services did not say.
    Unknown(String),
}

/// What the rights dialog's `status` and the account it authenticated mean for the request:
/// an approval names who gave it, and `session`, the account the agent runs as, so the core can
/// tell whether the owner check has to follow. `id_of` gives an account's ID (its uid) for a
/// name, so a long name and a short name of one account are the same account.
pub fn answer_of_rights(
    status: i32,
    authenticated: Authenticated,
    session: Option<Account>,
    id_of: &dyn Fn(&str) -> Option<String>,
) -> PromptAnswer {
    if status != SUCCESS {
        return answer_of(status);
    }
    let owner = session.unwrap_or_default();
    let approver = match authenticated {
        Authenticated::NotReported => return PromptAnswer::Approved,
        Authenticated::Named(name) => match id_of(&name) {
            Some(id) => Approver::Account(Account::new(&id, &name)),
            None => Approver::Unnamed {
                trace: format!("macOS named the account {name:?}, which it does not know"),
            },
        },
        Authenticated::Unknown(why) => Approver::Unnamed { trace: why },
    };
    PromptAnswer::ApprovedBy(AdminApproval { approver, owner })
}

/// What LocalAuthentication's answer means for the owner check: `error` is the `LAError` code
/// of a failure.
pub fn owner_answer_of(success: bool, error: i64, detail: &str) -> PromptAnswer {
    if success {
        return PromptAnswer::Approved;
    }
    match error {
        // LAErrorAuthenticationFailed.
        -1 => PromptAnswer::Denied,
        // LAErrorUserCancel, LAErrorSystemCancel, LAErrorAppCancel, LAErrorUserFallback.
        -2 | -4 | -9 | -3 => PromptAnswer::Cancelled,
        _ => PromptAnswer::Unavailable(format!(
            "macOS could not check that it is you ({error}): {detail}"
        )),
    }
}

/// Authorization Services, as the prompt uses it.
pub trait Authorization: Send + Sync {
    /// Adds DSA's right to the authorization database unless it is there.
    fn ensure_right(&self) -> Result<(), String>;
    /// Asks for DSA's right with the dialog showing `prompt` and the image at `icon`, and
    /// returns the status.
    fn copy_right(&self, prompt: &str, icon: Option<&Path>) -> i32;
    /// [`Self::copy_right`], with the account the dialog authenticated.
    fn copy_right_as(&self, prompt: &str, icon: Option<&Path>) -> (i32, Authenticated) {
        (self.copy_right(prompt, icon), Authenticated::NotReported)
    }
    /// The account the agent runs as, as macOS says now, and the ID of a named account.
    fn session_account(&self) -> Option<Account> {
        None
    }
    /// The ID (uid) of the account named `name`, when macOS knows it.
    fn account_id(&self, name: &str) -> Option<String> {
        let _ = name;
        None
    }
    /// Asks the account's owner to confirm it is them (Touch ID or the login password) with
    /// `reason`, and waits at most `timeout`.
    fn check_owner(&self, reason: &str, timeout: Duration) -> PromptAnswer {
        let _ = (reason, timeout);
        PromptAnswer::Unavailable("this Mac cannot check who is at it".to_string())
    }
    /// The owner check as proof: has the account's Secure Enclave key sign `challenge`, which
    /// asks the person with `reason`, and waits at most `timeout`. A round that makes the key
    /// has `gate` check the session owner's password first, and makes the key only once it
    /// passed.
    fn prove_owner(
        &self,
        reason: &str,
        challenge: &OwnerChallenge,
        gate: &CredentialGate,
        timeout: Duration,
    ) -> OwnerProof {
        let _ = (reason, challenge, gate, timeout);
        OwnerProof::Failed(PromptAnswer::Unavailable(
            "this Mac cannot check who is at it".to_string(),
        ))
    }
    /// Takes down the owner check's dialog after it timed out.
    fn withdraw_owner_check(&self) {}
}

/// The administrator prompt of the user's Android, through Authorization Services.
pub struct AuthorizationPrompt<A: Authorization> {
    api: A,
    /// Where an app's icon is written for the dialog to show.
    icons: PathBuf,
    /// The language the dialog's words are in, asked as each prompt opens; `None` keeps the
    /// request's own.
    language: Option<fn() -> UiLanguage>,
}

impl<A: Authorization> AuthorizationPrompt<A> {
    /// The prompt, writing the apps' icons for the dialog into `icons`. Its words are in the
    /// request's language until [`AuthorizationPrompt::in_language_of`] says otherwise.
    pub fn new(api: A, icons: PathBuf) -> AuthorizationPrompt<A> {
        AuthorizationPrompt {
            api,
            icons,
            language: None,
        }
    }

    /// Words the dialog in the language `language` gives as each prompt opens, such as the one
    /// the rest of the Mac's DSA reads ([`crate::ui_language`]): the first of the user's
    /// preferred languages that DSA has, where the request carries only the first of them.
    pub fn in_language_of(mut self, language: fn() -> UiLanguage) -> AuthorizationPrompt<A> {
        self.language = Some(language);
        self
    }

    /// Writes the icon of who asks where the dialog reads it: the app's launcher icon when the
    /// guest gave one (the first app's that has one, for apps sharing a user ID), a generic
    /// icon for the developer shell and Android's own services.
    fn icon_for(&self, request: &ApprovalRequest) -> Option<PathBuf> {
        let (stem, png) = match request.prompt_icon() {
            PromptIcon::App(png) => (safe_stem(request.package()), png.to_vec()),
            PromptIcon::Generic(icon) => (icon.file_stem().to_string(), icon.png()),
            PromptIcon::None => return None,
        };
        let path = self.icons.join(format!("{stem}.png"));
        std::fs::create_dir_all(&self.icons).ok()?;
        std::fs::write(&path, png).ok()?;
        Some(path)
    }
}

impl<A: Authorization> AuthorizationPrompt<A> {
    /// The owner check's sentence for `request`, naming the app, in the language the Mac shows.
    fn owner_reason(&self, request: &ApprovalRequest) -> String {
        let request = match self.language {
            Some(language) => request.clone().with_language(language().tag()),
            None => request.clone(),
        };
        request.owner_check_text_in(request.language())
    }
}

/// `package` as a file name: letters, digits, dots and underscores only.
fn safe_stem(package: &str) -> String {
    package
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl<A: Authorization> ApprovalPrompt for AuthorizationPrompt<A> {
    /// macOS has no call that takes the dialog down, so `_timeout` is the host's to keep: a
    /// late answer is ignored.
    fn ask(&self, request: &ApprovalRequest, _timeout: Duration) -> PromptAnswer {
        if let Err(why) = self.api.ensure_right() {
            return PromptAnswer::Unavailable(format!(
                "the right {RIGHT} is not in the authorization database: {why}"
            ));
        }
        let icon = self.icon_for(request);
        let text = match self.language {
            Some(language) => prompt_text(&request.clone().with_language(language().tag())),
            None => prompt_text(request),
        };
        let (status, authenticated) = self.api.copy_right_as(&text, icon.as_deref());
        answer_of_rights(status, authenticated, self.api.session_account(), &|name| {
            self.api.account_id(name)
        })
    }

    fn check_owner(&self, request: &ApprovalRequest, timeout: Duration) -> PromptAnswer {
        self.api.check_owner(&self.owner_reason(request), timeout)
    }

    fn prove_owner(
        &self,
        request: &ApprovalRequest,
        challenge: &OwnerChallenge,
        gate: &CredentialGate,
        timeout: Duration,
    ) -> OwnerProof {
        self.api
            .prove_owner(&self.owner_reason(request), challenge, gate, timeout)
    }

    fn withdraw_owner_check(&self, _request: &ApprovalRequest) {
        self.api.withdraw_owner_check();
    }

    fn owner(&self) -> Option<Account> {
        self.api.session_account()
    }
}

#[cfg(target_os = "macos")]
pub use security::{MacOwnerKeys, SecurityAuthorization};

/// Whether VoiceOver runs for this user, as `NSWorkspace`'s `isVoiceOverEnabled` says. The
/// agent runs as the user in their login session, so it asks AppKit directly, as each prompt is
/// about to open: while VoiceOver runs the dialog has longer to be answered, as hearing its
/// words and buttons read out takes longer than reading them. No on a macOS that cannot say.
#[cfg(target_os = "macos")]
pub fn voice_over_running() -> bool {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use objc2::sel;
    let Ok(class) = crate::objc::class(c"NSWorkspace") else {
        return false;
    };
    // SAFETY: NSWorkspace's shared instance may be used from any thread; each message is one it
    // answers, `isVoiceOverEnabled` only after it says it has it.
    objc2::rc::autoreleasepool(|_| unsafe {
        let workspace: *mut AnyObject = msg_send![class, sharedWorkspace];
        if workspace.is_null() {
            return false;
        }
        let answers: bool = msg_send![workspace, respondsToSelector: sel!(isVoiceOverEnabled)];
        if !answers {
            return false;
        }
        msg_send![workspace, isVoiceOverEnabled]
    })
}

#[cfg(target_os = "macos")]
mod security {
    use std::ffi::{c_char, c_void, CString};
    use std::path::Path;
    use std::ptr;

    use dsa_host_core::owner_proof::{
        CredentialCheck, CredentialGate, Credentials, OwnerChallenge, OwnerKeys, OwnerProof,
    };
    use dsa_host_core::root_approval::{Account, PromptAnswer};

    use super::{
        Authenticated, Authorization, DENIED, DESCRIPTION, OWNER_DESCRIPTION, OWNER_RIGHT,
        OWNER_RULE, RIGHT, RULE, SUCCESS,
    };

    #[repr(C)]
    struct AuthorizationItem {
        name: *const c_char,
        value_length: usize,
        value: *mut c_void,
        flags: u32,
    }

    #[repr(C)]
    struct AuthorizationItemSet {
        count: u32,
        items: *mut AuthorizationItem,
    }

    type AuthorizationRef = *mut c_void;
    type CFTypeRef = *const c_void;

    const FLAG_INTERACTION_ALLOWED: u32 = 1 << 0;
    const FLAG_EXTEND_RIGHTS: u32 = 1 << 1;
    const FLAG_DESTROY_RIGHTS: u32 = 1 << 3;
    const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn AuthorizationCreate(
            rights: *const AuthorizationItemSet,
            environment: *const AuthorizationItemSet,
            flags: u32,
            authorization: *mut AuthorizationRef,
        ) -> i32;
        fn AuthorizationCopyRights(
            authorization: AuthorizationRef,
            rights: *const AuthorizationItemSet,
            environment: *const AuthorizationItemSet,
            flags: u32,
            authorized_rights: *mut *mut AuthorizationItemSet,
        ) -> i32;
        fn AuthorizationFree(authorization: AuthorizationRef, flags: u32) -> i32;
        fn AuthorizationCopyInfo(
            authorization: AuthorizationRef,
            tag: *const c_char,
            info: *mut *mut AuthorizationItemSet,
        ) -> i32;
        fn AuthorizationFreeItemSet(set: *mut AuthorizationItemSet) -> i32;
        fn AuthorizationRightGet(right_name: *const c_char, definition: *mut CFTypeRef) -> i32;
        fn AuthorizationRightSet(
            authorization: AuthorizationRef,
            right_name: *const c_char,
            definition: CFTypeRef,
            description_key: CFTypeRef,
            bundle: CFTypeRef,
            locale_table_name: CFTypeRef,
        ) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithBytes(
            allocator: CFTypeRef,
            bytes: *const u8,
            length: isize,
            encoding: u32,
            external: u8,
        ) -> CFTypeRef;
        fn CFRelease(object: CFTypeRef);
    }

    /// A CoreFoundation string, released when dropped.
    struct CfString(CFTypeRef);

    impl CfString {
        fn new(text: &str) -> Option<CfString> {
            // SAFETY: the bytes are valid UTF-8 for their length, and the default allocator
            // is asked for.
            let string = unsafe {
                CFStringCreateWithBytes(
                    ptr::null(),
                    text.as_ptr(),
                    text.len() as isize,
                    CF_STRING_ENCODING_UTF8,
                    0,
                )
            };
            (!string.is_null()).then_some(CfString(string))
        }
    }

    impl Drop for CfString {
        fn drop(&mut self) {
            // SAFETY: the string was created here and is released once.
            unsafe { CFRelease(self.0) }
        }
    }

    /// An authorization reference, freed with its rights destroyed when dropped, so nothing
    /// granted outlives the one request.
    struct Session(AuthorizationRef);

    impl Session {
        fn create() -> Result<Session, i32> {
            let mut authorization: AuthorizationRef = ptr::null_mut();
            // SAFETY: no rights and no environment; the reference is written on success.
            let status =
                unsafe { AuthorizationCreate(ptr::null(), ptr::null(), 0, &mut authorization) };
            if status == SUCCESS && !authorization.is_null() {
                Ok(Session(authorization))
            } else {
                Err(status)
            }
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: the reference came from AuthorizationCreate and is freed once.
            unsafe {
                AuthorizationFree(self.0, FLAG_DESTROY_RIGHTS);
            }
        }
    }

    /// The Security framework's Authorization Services.
    pub struct SecurityAuthorization;

    /// Adds the right `name` to the authorization database with `rule` and `description`,
    /// unless it is there; a right that exists is left as the administrator has it.
    fn ensure(name: &str, rule: &str, description: &str) -> Result<(), String> {
        let right = CString::new(name).map_err(|e| e.to_string())?;
        let mut definition: CFTypeRef = ptr::null();
        // SAFETY: the name is a NUL-terminated string; the definition, when given, is
        // released below.
        let status = unsafe { AuthorizationRightGet(right.as_ptr(), &mut definition) };
        if !definition.is_null() {
            // SAFETY: AuthorizationRightGet handed over this dictionary.
            unsafe { CFRelease(definition) };
        }
        if status == SUCCESS {
            return Ok(());
        }
        if status != DENIED {
            return Err(format!("reading the right failed ({status})"));
        }
        let session = Session::create().map_err(|s| format!("no authorization ({s})"))?;
        let rule = CfString::new(rule).ok_or("no rule string")?;
        let description = CfString::new(description).ok_or("no description string")?;
        // SAFETY: every pointer is live for the call; no bundle and no table, so the
        // description is used as it is.
        let status = unsafe {
            AuthorizationRightSet(
                session.0,
                right.as_ptr(),
                rule.0,
                description.0,
                ptr::null(),
                ptr::null(),
            )
        };
        if status == SUCCESS {
            Ok(())
        } else {
            Err(format!("adding the right failed ({status})"))
        }
    }

    impl Authorization for SecurityAuthorization {
        fn ensure_right(&self) -> Result<(), String> {
            ensure(RIGHT, RULE, DESCRIPTION)
        }

        fn copy_right(&self, prompt: &str, icon: Option<&Path>) -> i32 {
            match Session::create() {
                Ok(session) => copy_right_in(&session, RIGHT, prompt, icon),
                Err(status) => status,
            }
        }
        fn copy_right_as(&self, prompt: &str, icon: Option<&Path>) -> (i32, Authenticated) {
            // The right is asked on a session of its own, so the account it authenticated is
            // read from that session before it is freed.
            let session = match Session::create() {
                Ok(session) => session,
                Err(status) => return (status, Authenticated::Unknown(String::new())),
            };
            let status = copy_right_in(&session, RIGHT, prompt, icon);
            if status != SUCCESS {
                return (status, Authenticated::Unknown(String::new()));
            }
            (status, authenticated_user(&session))
        }

        fn session_account(&self) -> Option<Account> {
            // SAFETY: plain queries of this process's user.
            let uid = unsafe { libc::getuid() };
            let name = user_name(uid).unwrap_or_default();
            Some(Account::new(&uid.to_string(), &name))
        }

        fn account_id(&self, name: &str) -> Option<String> {
            let name = CString::new(name).ok()?;
            // SAFETY: a NUL-terminated name; the record is read at once.
            let record = unsafe { libc::getpwnam(name.as_ptr()) };
            if record.is_null() {
                return None;
            }
            // SAFETY: a record getpwnam returned.
            Some(unsafe { (*record).pw_uid }.to_string())
        }

        fn prove_owner(
            &self,
            reason: &str,
            challenge: &OwnerChallenge,
            gate: &CredentialGate,
            _timeout: std::time::Duration,
        ) -> OwnerProof {
            owner_key::prove(reason, challenge, gate)
        }

        fn withdraw_owner_check(&self) {
            owner_key::withdraw();
        }
    }

    /// The owner check's key operations in the agent, which decides: the Secure Enclave key's
    /// signature checked against the account's registered public key, and the session owner's
    /// password checked by Authorization Services.
    pub struct MacOwnerKeys;

    impl OwnerKeys for MacOwnerKeys {
        fn verify(&self, public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
            owner_key::verify(public_key, message, signature)
        }

        /// macOS has no prompt that hands a password to a program. The agent, which decides,
        /// asks Authorization Services to check the session owner's password itself (DSA's
        /// owner right, rule `authenticate-session-owner`), so the answer comes from macOS to
        /// the deciding process directly; `credentials` names the account it is asked for.
        fn check_credentials(&self, account: &str, credentials: &Credentials) -> CredentialCheck {
            // SAFETY: a plain query of this process's user.
            let uid = unsafe { libc::getuid() }.to_string();
            // The agent serves its own account only ("uid:<uid>"), and the session owner is
            // the one Authorization Services checks.
            let own = account == format!("uid:{uid}") || account == uid;
            if !own || credentials.user != uid {
                return CredentialCheck::Refused;
            }
            if let Err(why) = ensure(OWNER_RIGHT, OWNER_RULE, OWNER_DESCRIPTION) {
                return CredentialCheck::Unavailable(format!(
                    "the right {OWNER_RIGHT} is not in the authorization database: {why}"
                ));
            }
            let session = match Session::create() {
                Ok(session) => session,
                Err(status) => {
                    return CredentialCheck::Unavailable(format!("no authorization ({status})"))
                }
            };
            let prompt = owner_key::reason();
            let prompt = if prompt.is_empty() {
                OWNER_DESCRIPTION.to_string()
            } else {
                prompt
            };
            match copy_right_in(&session, OWNER_RIGHT, &prompt, None) {
                SUCCESS => CredentialCheck::Passed,
                status => match super::answer_of(status) {
                    PromptAnswer::Unavailable(why) => CredentialCheck::Unavailable(why),
                    _ => CredentialCheck::Refused,
                },
            }
        }
    }

    /// The account's owner check key in the Secure Enclave: a P-256 key, permanent, on this Mac
    /// only, usable while it is unlocked, that signs only once the person at the Mac confirms
    /// it is them (`kSecAccessControlUserPresence`: Touch ID, or the login password).
    mod owner_key {
        use std::sync::Mutex;

        use objc2::msg_send;
        use objc2::rc::Retained;
        use objc2::runtime::AnyObject;

        use dsa_host_core::owner_proof::{
            CredentialCheck, CredentialGate, Credentials, KeyStep, OwnerChallenge, OwnerProof,
            Password,
        };
        use dsa_host_core::root_approval::PromptAnswer;

        use crate::secure_enclave::{ITEM_NOT_FOUND, NO_ENCLAVE};
        use crate::security::*;

        use super::super::{owner_sign_answer, OWNER_KEY_TAG};

        // LAContext, which the key's dialog is asked through, by its class name.
        #[link(name = "LocalAuthentication", kind = "framework")]
        extern "C" {}

        /// `kSecAccessControlUserPresence`.
        const USER_PRESENCE: usize = 1 << 0;
        /// `kSecAccessControlPrivateKeyUsage`.
        const PRIVATE_KEY_USAGE: usize = 1 << 30;

        /// The LocalAuthentication context of the check that is open, so a check that timed
        /// out can be taken down, and the sentence it shows.
        struct Open {
            context: Option<Context>,
            reason: String,
        }

        /// An `LAContext`.
        struct Context(Retained<AnyObject>);

        // SAFETY: an LAContext may be invalidated from any thread, which is all another
        // thread does with it here.
        unsafe impl Send for Context {}

        static OPEN: Mutex<Open> = Mutex::new(Open {
            context: None,
            reason: String::new(),
        });

        fn open() -> std::sync::MutexGuard<'static, Open> {
            OPEN.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// The sentence the open check shows, naming the app.
        pub(super) fn reason() -> String {
            open().reason.clone()
        }

        /// Takes down the open check's dialog; its signature then fails, and is ignored.
        pub(super) fn withdraw() {
            if let Some(context) = open().context.take() {
                // SAFETY: a live LAContext; its dialog is taken down.
                unsafe {
                    let _: () = msg_send![&*context.0, invalidate];
                }
            }
        }

        /// A fresh LAContext whose dialog says `reason`, kept as the open check's.
        fn context(reason: &str) -> Result<Retained<AnyObject>, String> {
            let class = crate::objc::class(c"LAContext")?;
            // SAFETY: a fresh LAContext, owned by the Retained.
            let context: Option<Retained<AnyObject>> = unsafe { msg_send![class, new] };
            let context = context.ok_or("macOS gave no LocalAuthentication context")?;
            let reason = crate::objc::ns_string(reason);
            // SAFETY: the context and a string that outlives the call.
            unsafe {
                let _: () = msg_send![&*context, setLocalizedReason: &*reason];
            }
            open().context = Some(Context(context.clone()));
            Ok(context)
        }

        /// The account's key, bound to a context whose dialog says `reason`; `None` when there
        /// is none.
        fn find(reason: &str) -> Result<Option<Cf>, (i64, String)> {
            // Not one of the codes that say the Mac has no Secure Enclave.
            let context = context(reason).map_err(|why| (-1, why))?;
            let tag = Cf::data(OWNER_KEY_TAG.as_bytes());
            let context_ref = Retained::as_ptr(&context) as CFTypeRef;
            // SAFETY: the keychain's constants are live CFTypes; so are the tag and the
            // context, which CoreFoundation retains as any object.
            let query = unsafe {
                Cf::dictionary(&[
                    (kSecClass, kSecClassKey),
                    (kSecAttrApplicationTag, tag.get()),
                    (kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom),
                    (kSecAttrTokenID, kSecAttrTokenIDSecureEnclave),
                    (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                    (kSecUseAuthenticationContext, context_ref),
                    (kSecReturnRef, kCFBooleanTrue),
                ])
            };
            let mut result: CFTypeRef = std::ptr::null();
            // SAFETY: a query dictionary and a place for the reference the call copies.
            let status = unsafe { SecItemCopyMatching(query.get(), &mut result) };
            // SAFETY: the call gave this code the reference it copied, or null.
            let key = unsafe { Cf::owned(result) };
            if status as i64 == ITEM_NOT_FOUND {
                return Ok(None);
            }
            if status != 0 || key.is_null() {
                return Err((status as i64, status_message(status)));
            }
            Ok(Some(key))
        }

        /// Makes the account's key, in place of any old one (which no longer verifies, or the
        /// core would not ask for a new one), and returns its public key.
        fn make() -> Result<Vec<u8>, (i64, String)> {
            let tag = Cf::data(OWNER_KEY_TAG.as_bytes());
            // SAFETY: the keychain's constants and the tag are live CFTypes.
            let old = unsafe {
                Cf::dictionary(&[
                    (kSecClass, kSecClassKey),
                    (kSecAttrApplicationTag, tag.get()),
                    (kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom),
                    (kSecAttrTokenID, kSecAttrTokenIDSecureEnclave),
                    (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                ])
            };
            // SAFETY: a query dictionary; a key that is not there is no error here.
            unsafe { SecItemDelete(old.get()) };
            let mut error: CFTypeRef = std::ptr::null();
            // SAFETY: the constants are live CFTypes; the call returns an object this code
            // owns, or null with an error it owns.
            let access = unsafe {
                Cf::owned(SecAccessControlCreateWithFlags(
                    std::ptr::null(),
                    kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
                    PRIVATE_KEY_USAGE | USER_PRESENCE,
                    &mut error,
                ))
            };
            // SAFETY: the call gave this code the error it made, or null.
            let error = unsafe { Cf::owned(error) };
            if access.is_null() {
                return Err(error_of(&error));
            }
            let bits = Cf::number(256);
            // SAFETY: the constants and objects are live CFTypes.
            let parameters = unsafe {
                let private = Cf::dictionary(&[
                    (kSecAttrIsPermanent, kCFBooleanTrue),
                    (kSecAttrApplicationTag, tag.get()),
                    (kSecAttrAccessControl, access.get()),
                ]);
                let parameters = Cf::dictionary(&[
                    (kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom),
                    (kSecAttrKeySizeInBits, bits.get()),
                    (kSecAttrTokenID, kSecAttrTokenIDSecureEnclave),
                    (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                    (kSecPrivateKeyAttrs, private.get()),
                ]);
                drop(private);
                parameters
            };
            let mut error: CFTypeRef = std::ptr::null();
            // SAFETY: a parameter dictionary; the call returns a key this code owns, or null
            // with an error it owns.
            let key = unsafe { Cf::owned(SecKeyCreateRandomKey(parameters.get(), &mut error)) };
            // SAFETY: as above.
            let error = unsafe { Cf::owned(error) };
            if key.is_null() {
                return Err(error_of(&error));
            }
            // SAFETY: a live key; the call returns its public half, which this code owns.
            let public = unsafe { Cf::owned(SecKeyCopyPublicKey(key.get())) };
            if public.is_null() {
                return Err((-50, "the key has no public half".into()));
            }
            let mut error: CFTypeRef = std::ptr::null();
            // SAFETY: a public key; the call returns its X9.63 bytes as a CFData this code
            // owns, or null with an error it owns.
            let bytes =
                unsafe { Cf::owned(SecKeyCopyExternalRepresentation(public.get(), &mut error)) };
            // SAFETY: as above.
            let error = unsafe { Cf::owned(error) };
            bytes.bytes().ok_or_else(|| error_of(&error))
        }

        /// Has `key` sign `message`, which shows the dialog of the context `key` is bound to.
        fn sign(key: &Cf, message: &[u8]) -> Result<Vec<u8>, PromptAnswer> {
            let data = Cf::data(message);
            let mut error: CFTypeRef = std::ptr::null();
            // SAFETY: a private key, the algorithm constant and a CFData; the call returns a
            // CFData this code owns, or null with an error it owns.
            let signature = unsafe {
                Cf::owned(SecKeyCreateSignature(
                    key.get(),
                    kSecKeyAlgorithmECDSASignatureMessageX962SHA256,
                    data.get(),
                    &mut error,
                ))
            };
            // SAFETY: as above.
            let error = unsafe { Cf::owned(error) };
            signature.bytes().ok_or_else(|| {
                let (code, detail) = error_of(&error);
                owner_sign_answer(code, &detail)
            })
        }

        /// The session owner, whose password Authorization Services checks: before a key is
        /// made, and when there is no key to sign with.
        fn session_owner() -> Credentials {
            // SAFETY: a plain query of this process's user.
            let uid = unsafe { libc::getuid() };
            Credentials {
                user: uid.to_string(),
                domain: String::new(),
                password: Password::new(Vec::new()),
            }
        }

        /// The owner check's proof for `challenge`, asked with `reason`; a round that makes the
        /// key has `gate` check the session owner's password first.
        pub(super) fn prove(
            reason: &str,
            challenge: &OwnerChallenge,
            gate: &CredentialGate,
        ) -> OwnerProof {
            open().reason = reason.to_string();
            let proof = prove_with(reason, challenge, gate);
            open().context = None;
            proof
        }

        fn prove_with(
            reason: &str,
            challenge: &OwnerChallenge,
            gate: &CredentialGate,
        ) -> OwnerProof {
            let asked = challenge.message.clone();
            let no_enclave = |code: i64| NO_ENCLAVE.contains(&code);
            let unavailable = |step: &str, (code, why): (i64, String)| {
                OwnerProof::Failed(PromptAnswer::Unavailable(format!(
                    "the Secure Enclave failed ({step}: {why}, {code})"
                )))
            };
            if challenge.step == KeyStep::Sign {
                return match find(reason) {
                    Ok(Some(key)) => match sign(&key, &asked) {
                        Ok(signature) => OwnerProof::Signed {
                            challenge: asked,
                            signature,
                        },
                        Err(answer) => OwnerProof::Failed(answer),
                    },
                    Ok(None) => OwnerProof::KeyMissing { challenge: asked },
                    Err((code, _)) if no_enclave(code) => OwnerProof::Credentials {
                        challenge: asked,
                        credentials: session_owner(),
                    },
                    Err(error) => unavailable("finding the key", error),
                };
            }
            // The account's first key, or a new one: the session owner's password first, which
            // the gate has Authorization Services check in this process, then the key and its
            // Touch ID.
            match gate.check(session_owner()) {
                CredentialCheck::Passed => {}
                refused => return OwnerProof::Failed(refused.answer()),
            }
            let public_key = match make() {
                Ok(public_key) => public_key,
                // No Secure Enclave on this Mac: the password that passed is the proof.
                Err((code, _)) if no_enclave(code) => {
                    return OwnerProof::CredentialsChecked { challenge: asked }
                }
                Err(error) => return unavailable("making the key", error),
            };
            let key = match find(reason) {
                Ok(Some(key)) => key,
                Ok(None) => {
                    return unavailable("finding the new key", (ITEM_NOT_FOUND, String::new()))
                }
                Err(error) => return unavailable("finding the new key", error),
            };
            match sign(&key, &asked) {
                Ok(signature) => OwnerProof::NewKey {
                    challenge: asked,
                    public_key,
                    signature,
                },
                Err(answer) => OwnerProof::Failed(answer),
            }
        }

        /// Whether `signature` is the Secure Enclave key `public_key`'s (an uncompressed P-256
        /// point) ECDSA SHA-256 signature of `message`.
        pub(super) fn verify(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
            let key_data = Cf::data(public_key);
            let bits = Cf::number(256);
            // SAFETY: the keychain's constants and the number are live CFTypes.
            let attributes = unsafe {
                Cf::dictionary(&[
                    (kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom),
                    (kSecAttrKeyClass, kSecAttrKeyClassPublic),
                    (kSecAttrKeySizeInBits, bits.get()),
                ])
            };
            let mut error: CFTypeRef = std::ptr::null();
            // SAFETY: a CFData and a dictionary; the call returns a key this code owns, or
            // null with an error it owns.
            let key = unsafe {
                Cf::owned(SecKeyCreateWithData(
                    key_data.get(),
                    attributes.get(),
                    &mut error,
                ))
            };
            // SAFETY: as above.
            drop(unsafe { Cf::owned(error) });
            if key.is_null() {
                return false;
            }
            let (data, signed) = (Cf::data(message), Cf::data(signature));
            let mut error: CFTypeRef = std::ptr::null();
            // SAFETY: a public key, the algorithm constant and two CFData; an error, if any, is
            // owned and released below.
            let verified = unsafe {
                SecKeyVerifySignature(
                    key.get(),
                    kSecKeyAlgorithmECDSASignatureMessageX962SHA256,
                    data.get(),
                    signed.get(),
                    &mut error,
                )
            } != 0;
            // SAFETY: as above.
            drop(unsafe { Cf::owned(error) });
            verified
        }
    }

    /// Asks for the right `name` on `session`, with the dialog showing `prompt` and the image
    /// at `icon`, and returns the status.
    fn copy_right_in(session: &Session, name: &str, prompt: &str, icon: Option<&Path>) -> i32 {
        let Ok(right) = CString::new(name) else {
            return -60008;
        };
        let mut right_item = AuthorizationItem {
            name: right.as_ptr(),
            value_length: 0,
            value: ptr::null_mut(),
            flags: 0,
        };
        let rights = AuthorizationItemSet {
            count: 1,
            items: &mut right_item,
        };
        // The dialog's text and icon: kAuthorizationEnvironmentPrompt and
        // kAuthorizationEnvironmentIcon.
        let prompt_key = c"prompt";
        let icon_key = c"icon";
        let mut prompt_bytes = prompt.as_bytes().to_vec();
        let mut icon_bytes = icon
            .map(|path| path.to_string_lossy().into_owned().into_bytes())
            .unwrap_or_default();
        let mut environment_items = vec![AuthorizationItem {
            name: prompt_key.as_ptr(),
            value_length: prompt_bytes.len(),
            value: prompt_bytes.as_mut_ptr().cast(),
            flags: 0,
        }];
        if !icon_bytes.is_empty() {
            environment_items.push(AuthorizationItem {
                name: icon_key.as_ptr(),
                value_length: icon_bytes.len(),
                value: icon_bytes.as_mut_ptr().cast(),
                flags: 0,
            });
        }
        let environment = AuthorizationItemSet {
            count: environment_items.len() as u32,
            items: environment_items.as_mut_ptr(),
        };
        // SAFETY: the sets and the strings they point to live until the call returns;
        // the granted rights are not asked for back.
        unsafe {
            AuthorizationCopyRights(
                session.0,
                &rights,
                &environment,
                FLAG_INTERACTION_ALLOWED | FLAG_EXTEND_RIGHTS,
                ptr::null_mut(),
            )
        }
    }

    /// The name of the account with `uid`, as the directory has it.
    fn user_name(uid: u32) -> Option<String> {
        // SAFETY: the record is read at once, before another lookup can replace it.
        unsafe {
            let record = libc::getpwuid(uid);
            if record.is_null() || (*record).pw_name.is_null() {
                return None;
            }
            Some(
                std::ffi::CStr::from_ptr((*record).pw_name)
                    .to_string_lossy()
                    .into_owned(),
            )
        }
    }

    /// The account the rights dialog authenticated on `session`: Authorization Services' side
    /// information `username`.
    fn authenticated_user(session: &Session) -> Authenticated {
        let mut info: *mut AuthorizationItemSet = ptr::null_mut();
        // SAFETY: a live session and the tag of the username; the set is freed below.
        let status = unsafe { AuthorizationCopyInfo(session.0, c"username".as_ptr(), &mut info) };
        if status != SUCCESS || info.is_null() {
            return Authenticated::Unknown(format!(
                "macOS did not say which account authenticated ({status}); the system log of \
                 authd names it"
            ));
        }
        // SAFETY: the set macOS handed back, read before it is freed once.
        let name = unsafe {
            let set = &*info;
            let items = std::slice::from_raw_parts(set.items, set.count as usize);
            let found = items
                .iter()
                .find(|item| std::ffi::CStr::from_ptr(item.name).to_bytes() == b"username")
                .map(|item| {
                    let bytes =
                        std::slice::from_raw_parts(item.value as *const u8, item.value_length);
                    String::from_utf8_lossy(bytes)
                        .trim_end_matches('\0')
                        .to_string()
                });
            AuthorizationFreeItemSet(info);
            found
        };
        match name {
            Some(name) if !name.is_empty() => Authenticated::Named(name),
            _ => Authenticated::Unknown(
                "macOS gave no account name for the approval; the system log of authd names it"
                    .to_string(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakeAuthorization {
        status: i32,
        right_missing: bool,
        asked: Mutex<Vec<(String, Option<PathBuf>)>>,
    }

    impl Authorization for FakeAuthorization {
        fn ensure_right(&self) -> Result<(), String> {
            if self.right_missing {
                Err("adding the right failed (-60005)".into())
            } else {
                Ok(())
            }
        }
        fn copy_right(&self, prompt: &str, icon: Option<&Path>) -> i32 {
            self.asked
                .lock()
                .unwrap()
                .push((prompt.to_string(), icon.map(Path::to_path_buf)));
            self.status
        }
    }

    fn fake(status: i32) -> FakeAuthorization {
        FakeAuthorization {
            status,
            right_missing: false,
            asked: Mutex::new(Vec::new()),
        }
    }

    fn request() -> ApprovalRequest {
        ApprovalRequest {
            request_id: 3,
            app: dsa_host_core::tasks::AppInfo {
                package_name: "com.example.backup".into(),
                label: "Backup".into(),
                icon_png: vec![0x89, b'P', b'N', b'G'],
                ..Default::default()
            },
            shared_apps: Vec::new(),
            uid: 10_200,
            command: vec!["id".into()],
            interactive: false,
            purpose: dsa_host_core::root_approval::Purpose::Run,
            language: String::new(),
        }
    }

    #[test]
    fn fr35_the_macos_dialog_names_an_app_by_its_label_in_the_users_language() {
        let mut korean = request();
        korean.app.label = "백업".into();
        let korean = korean.with_language("ko-KR");
        assert_eq!(
            prompt_text(&korean),
            "Android 앱 백업(com.example.backup)에서 다음 명령을 루트 권한으로 실행하려고 \
             합니다: `id`"
        );
    }

    #[test]
    fn fr17_the_macos_dialog_is_worded_in_every_language() {
        use dsa_host_core::ui_language::UiLanguage;
        let mut shell = request();
        shell.app.package_name = "com.android.shell".into();
        shell.app.label = "Shell".into();
        shell.uid = 2000;
        let english_app = prompt_text(&request());
        let english_shell = prompt_text(&shell);
        for lang in UiLanguage::ALL {
            let app = prompt_text(&request().with_language(lang.tag()));
            let adb = prompt_text(&shell.clone().with_language(lang.tag()));
            for text in [&app, &adb] {
                assert!(!text.trim().is_empty(), "{lang:?}");
                assert!(
                    text.contains("`id`"),
                    "{lang:?} leaves out the command: {text}"
                );
                assert!(
                    !text.contains(char::from_u32(0x2014).unwrap()),
                    "{lang:?}: {text}"
                );
            }
            assert!(app.contains("com.example.backup"), "{lang:?}: {app}");
            // The developer shell's line under the sentence names its package and uid.
            assert!(
                adb.ends_with("\ncom.android.shell (uid 2000)"),
                "{lang:?}: {adb}"
            );
            if lang != UiLanguage::English {
                assert_ne!(app, english_app, "{lang:?} is not translated");
                assert_ne!(adb, english_shell, "{lang:?} is not translated");
            }
        }
    }

    #[test]
    fn fr17_the_macos_dialog_speaks_the_language_the_mac_shows() {
        fn german() -> UiLanguage {
            UiLanguage::German
        }
        let dir = icons("language");
        let prompt = AuthorizationPrompt::new(fake(SUCCESS), dir.clone()).in_language_of(german);
        // The request carries the first preferred language only (Dutch, which DSA has no
        // words in); the dialog follows the Mac's list to German.
        let asked_for = request().with_language("nl-NL");
        assert_eq!(prompt.ask(&asked_for, WAIT), PromptAnswer::Approved);
        let asked = prompt.api.asked.lock().unwrap();
        assert_eq!(
            asked[0].0,
            prompt_text(&request().with_language("de")),
            "the dialog is not in German"
        );
        assert_ne!(asked[0].0, prompt_text(&request()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fr35_the_macos_dialog_names_the_adb_shell_as_the_adb_shell() {
        let dir = icons("shell");
        let mut shell = request();
        shell.app.package_name = "com.android.shell".into();
        shell.app.label = "Shell".into();
        shell.app.icon_png.clear();
        shell.uid = 2000;
        let shell = shell.with_language("ko");
        let prompt = AuthorizationPrompt::new(fake(SUCCESS), dir.clone());
        assert_eq!(prompt.ask(&shell, WAIT), PromptAnswer::Approved);
        let asked = prompt.api.asked.lock().unwrap();
        assert_eq!(
            asked[0].0,
            "adb 셸에서 다음 명령을 루트 권한으로 실행하려고 합니다: `id`\n\
             com.android.shell (uid 2000)"
        );
        // A generic terminal icon, drawn by the host, in place of none.
        let icon = asked[0].1.clone().expect("the developer shell's icon");
        let png = std::fs::read(&icon).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        let _ = std::fs::remove_dir_all(dir);
    }

    const WAIT: Duration = dsa_host_core::root_approval::PROMPT_TIMEOUT;

    fn icons(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("dsa-fr35-{name}-{}", std::process::id()))
    }

    #[test]
    fn fr35_authorization_statuses_map_to_approved_denied_and_cancelled() {
        assert_eq!(answer_of(SUCCESS), PromptAnswer::Approved);
        assert_eq!(answer_of(DENIED), PromptAnswer::Denied);
        assert_eq!(answer_of(CANCELED), PromptAnswer::Cancelled);
        assert!(matches!(
            answer_of(INTERACTION_NOT_ALLOWED),
            PromptAnswer::Unavailable(_)
        ));
        assert!(matches!(answer_of(-60008), PromptAnswer::Unavailable(_)));
    }

    #[test]
    fn fr35_the_macos_dialog_names_the_app_and_shows_its_icon() {
        let dir = icons("icon");
        let prompt = AuthorizationPrompt::new(fake(SUCCESS), dir.clone());
        assert_eq!(prompt.ask(&request(), WAIT), PromptAnswer::Approved);
        let asked = prompt.api.asked.lock().unwrap();
        assert_eq!(
            asked[0].0,
            "The Android app Backup (com.example.backup) wants to run `id` as root."
        );
        let icon = asked[0].1.clone().expect("the app's icon");
        assert_eq!(icon, dir.join("com.example.backup.png"));
        assert_eq!(std::fs::read(&icon).unwrap(), request().app.icon_png);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fr35_an_app_without_an_icon_is_asked_about_without_one() {
        let mut bare = request();
        bare.app.icon_png.clear();
        let prompt = AuthorizationPrompt::new(fake(CANCELED), icons("bare"));
        assert_eq!(prompt.ask(&bare, WAIT), PromptAnswer::Cancelled);
        assert_eq!(prompt.api.asked.lock().unwrap()[0].1, None);
    }

    #[test]
    fn fr35_a_right_that_cannot_be_added_refuses_without_a_dialog() {
        let prompt = AuthorizationPrompt::new(
            FakeAuthorization {
                status: SUCCESS,
                right_missing: true,
                asked: Mutex::new(Vec::new()),
            },
            icons("missing"),
        );
        assert!(matches!(
            prompt.ask(&request(), WAIT),
            PromptAnswer::Unavailable(_)
        ));
        assert!(prompt.api.asked.lock().unwrap().is_empty());
    }
    #[test]
    fn fr35_the_account_the_dialog_authenticated_decides_whether_the_owner_is_checked() {
        let session = Account::new("501", "ann");
        let id_of = |name: &str| match name {
            "ann" | "Ann Example" => Some("501".to_string()),
            "admin" => Some("502".to_string()),
            _ => None,
        };
        // The person approved with their own account, by its short or long name: one dialog.
        for name in ["ann", "Ann Example"] {
            let answer = answer_of_rights(
                SUCCESS,
                Authenticated::Named(name.into()),
                Some(session.clone()),
                &id_of,
            );
            let PromptAnswer::ApprovedBy(approval) = answer else {
                panic!("{name} did not approve");
            };
            assert!(!approval.needs_owner_check(), "{name}");
        }
        // An administrator's name and password for a standard user: the owner check follows.
        let PromptAnswer::ApprovedBy(approval) = answer_of_rights(
            SUCCESS,
            Authenticated::Named("admin".into()),
            Some(session.clone()),
            &id_of,
        ) else {
            panic!("the administrator did not approve");
        };
        assert!(approval.needs_owner_check());
        assert_eq!(approval.approver_shown(), "admin (502)");
        // macOS did not say who: the owner is checked.
        let PromptAnswer::ApprovedBy(approval) = answer_of_rights(
            SUCCESS,
            Authenticated::Unknown("no username".into()),
            Some(session),
            &id_of,
        ) else {
            panic!("not approved");
        };
        assert!(approval.needs_owner_check());
        // A refusal stays a refusal.
        assert_eq!(
            answer_of_rights(CANCELED, Authenticated::NotReported, None, &id_of),
            PromptAnswer::Cancelled
        );
    }

    #[test]
    fn fr35_local_authentication_answers_map_to_the_owner_check() {
        assert_eq!(owner_answer_of(true, 0, ""), PromptAnswer::Approved);
        assert_eq!(owner_answer_of(false, -1, "wrong"), PromptAnswer::Denied);
        assert_eq!(
            owner_answer_of(false, -2, "cancel"),
            PromptAnswer::Cancelled
        );
        assert!(matches!(
            owner_answer_of(false, -5, "no password"),
            PromptAnswer::Unavailable(_)
        ));
    }

    #[test]
    fn fr35_the_owner_check_names_the_app_in_the_macs_language() {
        struct Owner(Mutex<Vec<String>>);
        impl Authorization for Owner {
            fn ensure_right(&self) -> Result<(), String> {
                Ok(())
            }
            fn copy_right(&self, _prompt: &str, _icon: Option<&Path>) -> i32 {
                SUCCESS
            }
            fn check_owner(&self, reason: &str, _timeout: Duration) -> PromptAnswer {
                self.0.lock().unwrap().push(reason.to_string());
                PromptAnswer::Approved
            }
        }
        fn korean() -> UiLanguage {
            UiLanguage::Korean
        }
        let prompt = AuthorizationPrompt::new(Owner(Mutex::new(Vec::new())), icons("owner"))
            .in_language_of(korean);
        assert_eq!(prompt.check_owner(&request(), WAIT), PromptAnswer::Approved);
        let reasons = prompt.api.0.lock().unwrap();
        assert!(reasons[0].contains("Backup"), "{}", reasons[0]);
        assert!(reasons[0].contains("본인"), "{}", reasons[0]);
    }

    #[test]
    fn fr35_the_macos_owner_check_answers_the_challenge_with_its_key() {
        use dsa_host_core::owner_proof::{CredentialGate, KeyStep, OwnerChallenge, OwnerProof};
        /// A Secure Enclave that signs what it is given, and a dialog that can be withdrawn.
        struct Enclave {
            asked: Mutex<Vec<(String, Vec<u8>)>>,
            withdrawn: Mutex<bool>,
        }
        impl Authorization for Enclave {
            fn ensure_right(&self) -> Result<(), String> {
                Ok(())
            }
            fn copy_right(&self, _prompt: &str, _icon: Option<&Path>) -> i32 {
                SUCCESS
            }
            fn prove_owner(
                &self,
                reason: &str,
                challenge: &OwnerChallenge,
                _gate: &CredentialGate,
                _timeout: Duration,
            ) -> OwnerProof {
                self.asked
                    .lock()
                    .unwrap()
                    .push((reason.to_string(), challenge.message.clone()));
                OwnerProof::Signed {
                    challenge: challenge.message.clone(),
                    signature: b"signed".to_vec(),
                }
            }
            fn withdraw_owner_check(&self) {
                *self.withdrawn.lock().unwrap() = true;
            }
        }
        let prompt = AuthorizationPrompt::new(
            Enclave {
                asked: Mutex::new(Vec::new()),
                withdrawn: Mutex::new(false),
            },
            icons("enclave"),
        );
        let challenge = OwnerChallenge {
            step: KeyStep::Sign,
            message: b"the challenge".to_vec(),
        };
        // The challenge reaches the key as it was made, and the dialog names the app.
        assert_eq!(
            prompt.prove_owner(&request(), &challenge, &CredentialGate::none(), WAIT),
            OwnerProof::Signed {
                challenge: b"the challenge".to_vec(),
                signature: b"signed".to_vec(),
            }
        );
        let asked = prompt.api.asked.lock().unwrap().clone();
        assert!(asked[0].0.contains("Backup"), "{}", asked[0].0);
        assert_eq!(asked[0].1, b"the challenge");
        // A check that timed out is taken down.
        prompt.withdraw_owner_check(&request());
        assert!(*prompt.api.withdrawn.lock().unwrap());
        // What a failed signature means: dismissed, refused, or not possible.
        assert_eq!(owner_sign_answer(-128, ""), PromptAnswer::Cancelled);
        assert_eq!(owner_sign_answer(-2, ""), PromptAnswer::Cancelled);
        assert_eq!(owner_sign_answer(-25293, ""), PromptAnswer::Denied);
        assert_eq!(owner_sign_answer(-1, ""), PromptAnswer::Denied);
        assert!(matches!(
            owner_sign_answer(-34018, "entitlement"),
            PromptAnswer::Unavailable(_)
        ));
    }
}
