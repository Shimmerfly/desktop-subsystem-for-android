//! Acceptance tests for who is asked when an Android app asks for root: the administrator
//! approval, the check that the account's owner is present, and the owner-only mode, with a
//! fake platform standing in for UAC, Authorization Services, polkit, Windows Hello and the
//! rest, so no real dialog is shown.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_host_core::root_approval::{
    Account, AdminApproval, ApprovalMode, ApprovalPrompt, ApprovalRequest, Approver, LogLine,
    PromptAnswer, Purpose, RootApproval,
};
use dsa_host_core::settings::{MachineSettings, MemorySettings, SettingsStore};
use dsa_host_core::tasks::AppInfo;
use dsa_protocol::control::SuRequest;

const USER: &str = "S-1-5-21-1-2-3-1001";
const ADMIN: &str = "S-1-5-21-1-2-3-500";
const ASK_APP: &str = "com.example.backup";

/// Which dialog the fake showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Admin,
    Owner,
}

/// A platform whose administrator approval and owner check answer what the test says, and
/// which remembers each dialog it showed, in order.
#[derive(Default)]
struct FakePlatform {
    admin: Mutex<Vec<PromptAnswer>>,
    owner: Mutex<Vec<PromptAnswer>>,
    shown: Mutex<Vec<(Shown, ApprovalRequest)>>,
}

impl FakePlatform {
    fn answering(admin: Vec<PromptAnswer>, owner: Vec<PromptAnswer>) -> Arc<FakePlatform> {
        Arc::new(FakePlatform {
            admin: Mutex::new(admin),
            owner: Mutex::new(owner),
            ..Default::default()
        })
    }

    fn shown(&self) -> Vec<Shown> {
        self.shown.lock().unwrap().iter().map(|(s, _)| *s).collect()
    }

    fn next(answers: &Mutex<Vec<PromptAnswer>>) -> PromptAnswer {
        let mut answers = answers.lock().unwrap();
        if answers.is_empty() {
            PromptAnswer::Unavailable("the test gave no answer".into())
        } else {
            answers.remove(0)
        }
    }
}

impl ApprovalPrompt for FakePlatform {
    fn ask(&self, request: &ApprovalRequest, _timeout: Duration) -> PromptAnswer {
        self.shown
            .lock()
            .unwrap()
            .push((Shown::Admin, request.clone()));
        FakePlatform::next(&self.admin)
    }

    fn check_owner(&self, request: &ApprovalRequest, _timeout: Duration) -> PromptAnswer {
        self.shown
            .lock()
            .unwrap()
            .push((Shown::Owner, request.clone()));
        FakePlatform::next(&self.owner)
    }

    fn owner(&self) -> Option<Account> {
        Some(Account::new(USER, "PC\\ann"))
    }
}

/// The administrator approval as the platform reports it: given by `approver`, for Android of
/// the account [`USER`].
fn approved_by(approver: Approver) -> PromptAnswer {
    PromptAnswer::ApprovedBy(AdminApproval {
        approver,
        owner: Account::new(USER, "PC\\ann"),
    })
}

fn account(id: &str, name: &str) -> Approver {
    Approver::Account(Account::new(id, name))
}

struct Fixture {
    store: Arc<MemorySettings>,
    platform: Arc<FakePlatform>,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn new(admin: Vec<PromptAnswer>, owner: Vec<PromptAnswer>) -> Fixture {
        let store = Arc::new(MemorySettings::default());
        store
            .set_machine(MachineSettings {
                root_elevation: true,
                ..Default::default()
            })
            .unwrap();
        store.set_root_app(USER, ASK_APP, "ask").unwrap();
        Fixture {
            store,
            platform: FakePlatform::answering(admin, owner),
            lines: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn approval(&self) -> RootApproval {
        let lines = Arc::clone(&self.lines);
        let log: LogLine = Arc::new(move |line: &str| lines.lock().unwrap().push(line.into()));
        RootApproval::new(
            USER,
            Arc::clone(&self.store) as Arc<dyn SettingsStore>,
            Arc::clone(&self.platform) as Arc<dyn ApprovalPrompt>,
            log,
        )
        .with_timeout(Duration::from_secs(5))
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

fn su(request_id: u64) -> SuRequest {
    SuRequest {
        request_id,
        package: ASK_APP.into(),
        uid: 10_123,
        command: vec!["id".into()],
        interactive: false,
    }
}

fn backup_app() -> AppInfo {
    AppInfo {
        package_name: ASK_APP.into(),
        label: "Backup".into(),
        icon_png: vec![0x89, b'P', b'N', b'G'],
        ..Default::default()
    }
}

#[test]
fn fr35_owner_is_checked_only_when_another_account_approved() {
    // The same account approves, even with a consent click and no credentials: one dialog.
    let fixture = Fixture::new(vec![approved_by(account(USER, "PC\\ann"))], vec![]);
    let decision = fixture.approval().decide(&su(1), Some(&backup_app()));
    assert!(decision.approved, "{}", decision.reason);
    assert_eq!(fixture.platform.shown(), vec![Shown::Admin]);
    let line = fixture.lines()[0].clone();
    assert!(line.contains("mode admin"), "{line}");
    assert!(
        line.contains(&format!("administrator approval: PC\\ann ({USER})")),
        "{line}"
    );
    assert!(line.contains("owner check: not asked"), "{line}");

    // A platform that only says the session's own account approved: one dialog too.
    let fixture = Fixture::new(vec![PromptAnswer::Approved], vec![]);
    assert!(
        fixture
            .approval()
            .decide(&su(2), Some(&backup_app()))
            .approved
    );
    assert_eq!(fixture.platform.shown(), vec![Shown::Admin]);

    // Another administrator typed their password for this standard user: the owner check
    // follows, with the app's name, and both accounts are logged.
    let fixture = Fixture::new(
        vec![approved_by(account(ADMIN, "PC\\admin"))],
        vec![PromptAnswer::Approved],
    );
    let decision = fixture.approval().decide(&su(3), Some(&backup_app()));
    assert!(decision.approved, "{}", decision.reason);
    assert_eq!(fixture.platform.shown(), vec![Shown::Admin, Shown::Owner]);
    let asked = fixture.platform.shown.lock().unwrap()[1].1.clone();
    assert_eq!(asked.app_name(), "Backup");
    assert!(asked
        .owner_check_text_in(asked.language())
        .contains("Backup"));
    let line = fixture.lines()[0].clone();
    assert!(
        line.contains(&format!("administrator approval: PC\\admin ({ADMIN})")),
        "{line}"
    );
    assert!(
        line.contains(&format!("owner check: PC\\ann ({USER})")),
        "{line}"
    );

    // Refusing the owner check fails su with its reason, and starts no grace.
    let fixture = Fixture::new(
        vec![
            approved_by(account(ADMIN, "PC\\admin")),
            approved_by(account(ADMIN, "PC\\admin")),
        ],
        vec![PromptAnswer::Denied, PromptAnswer::Cancelled],
    );
    let approval = fixture.approval();
    let refused = approval.decide(&su(4), Some(&backup_app()));
    assert!(!refused.approved);
    assert!(refused.reason.contains("owner"), "{}", refused.reason);
    let dismissed = approval.decide(&su(5), Some(&backup_app()));
    assert!(!dismissed.approved);
    assert_eq!(
        fixture.platform.shown(),
        vec![Shown::Admin, Shown::Owner, Shown::Admin, Shown::Owner]
    );
    assert!(fixture.lines()[0].contains("refused"));

    // User Account Control off: no administrator dialog, so the owner check is the one check.
    let fixture = Fixture::new(
        vec![approved_by(Approver::NoDialog)],
        vec![PromptAnswer::Approved],
    );
    let decision = fixture.approval().decide(&su(6), Some(&backup_app()));
    assert!(decision.approved, "{}", decision.reason);
    assert_eq!(fixture.platform.shown(), vec![Shown::Admin, Shown::Owner]);
    assert!(fixture.lines()[0].contains("no administrator dialog"));

    // ... and a user outside the Administrators group is refused without an owner check.
    let fixture = Fixture::new(vec![PromptAnswer::NotAdministrator], vec![]);
    let refused = fixture.approval().decide(&su(7), Some(&backup_app()));
    assert!(!refused.approved);
    assert!(
        refused.reason.contains("administrators"),
        "{}",
        refused.reason
    );
    assert_eq!(fixture.platform.shown(), vec![Shown::Admin]);

    // An approval whose account the platform cannot name (polkit's auth_admin) asks the owner,
    // and the log keeps what finds the system's own record.
    let fixture = Fixture::new(
        vec![approved_by(Approver::Unnamed {
            trace: "polkit action io.github.thisisthepy.DSA.root-elevation".into(),
        })],
        vec![PromptAnswer::Approved],
    );
    assert!(
        fixture
            .approval()
            .decide(&su(8), Some(&backup_app()))
            .approved
    );
    assert_eq!(fixture.platform.shown(), vec![Shown::Admin, Shown::Owner]);
    assert!(fixture.lines()[0].contains("polkit action io.github.thisisthepy.DSA.root-elevation"));

    // Letting an app keep root takes the same procedure.
    let fixture = Fixture::new(
        vec![approved_by(account(ADMIN, "PC\\admin"))],
        vec![PromptAnswer::Denied],
    );
    assert!(fixture.approval().approve_keep_root(backup_app()).is_err());
    assert_eq!(fixture.platform.shown(), vec![Shown::Admin, Shown::Owner]);
}

#[test]
fn fr35_owner_mode_needs_one_admin_approval() {
    let fixture = Fixture::new(
        vec![
            approved_by(account(ADMIN, "PC\\admin")),
            approved_by(account(USER, "PC\\ann")),
        ],
        vec![PromptAnswer::Approved, PromptAnswer::Approved],
    );
    let approval = fixture.approval();

    // Switching takes one administrator approval, asked in DSA's name, and no owner check.
    let approver = approval
        .approve_owner_mode(ApprovalRequest::owner_mode("en"))
        .unwrap();
    assert!(approver.contains("PC\\admin"), "{approver}");
    assert_eq!(fixture.platform.shown(), vec![Shown::Admin]);
    let asked = fixture.platform.shown.lock().unwrap()[0].1.clone();
    assert_eq!(asked.purpose, Purpose::OwnerMode);
    assert!(asked.message().contains("Desktop Subsystem for Android"));
    fixture
        .store
        .set_root_approval(USER, ApprovalMode::Owner)
        .unwrap();

    // From then on each request asks the owner check alone.
    let decision = approval.decide(&su(1), Some(&backup_app()));
    assert!(decision.approved, "{}", decision.reason);
    assert_eq!(fixture.platform.shown(), vec![Shown::Admin, Shown::Owner]);
    let line = fixture.lines().last().unwrap().clone();
    assert!(line.contains("mode owner"), "{line}");
    assert!(line.contains("administrator approval: not asked"), "{line}");
    approval.restart();
    assert!(approval.approve_keep_root(backup_app()).is_ok());
    assert_eq!(
        fixture.platform.shown(),
        vec![Shown::Admin, Shown::Owner, Shown::Owner]
    );

    // Switching back needs nothing, and the next request asks the administrator again.
    fixture
        .store
        .set_root_approval(USER, ApprovalMode::Admin)
        .unwrap();
    approval.restart();
    assert!(approval.decide(&su(2), Some(&backup_app())).approved);
    assert_eq!(
        fixture.platform.shown(),
        vec![Shown::Admin, Shown::Owner, Shown::Owner, Shown::Admin]
    );

    // A refused switch says why and leaves nothing approved.
    let fixture = Fixture::new(vec![PromptAnswer::Denied], vec![]);
    assert!(fixture
        .approval()
        .approve_owner_mode(ApprovalRequest::owner_mode("ko"))
        .is_err());
}

/// The mode survives a restart of the service: it is kept in the service's settings folder.
#[test]
fn fr35_owner_mode_is_kept_per_account_across_restarts() {
    let dir = std::env::temp_dir().join(format!("dsa-root-approval-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = dsa_host_core::settings::FileSettings::new(dir.clone());
    assert_eq!(store.root_approval(USER).unwrap(), ApprovalMode::Admin);
    store.set_root_approval(USER, ApprovalMode::Owner).unwrap();
    let again = dsa_host_core::settings::FileSettings::new(dir.clone());
    assert_eq!(again.root_approval(USER).unwrap(), ApprovalMode::Owner);
    assert_eq!(again.root_approval(ADMIN).unwrap(), ApprovalMode::Admin);
    again.set_root_approval(USER, ApprovalMode::Admin).unwrap();
    assert_eq!(store.root_approval(USER).unwrap(), ApprovalMode::Admin);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The owner check and the switch speak every interface language, with no em dash and no
/// placeholder left.
#[test]
fn fr17_the_owner_check_reads_in_every_language() {
    use dsa_host_core::ui_language::UiLanguage;
    let request = ApprovalRequest::from_su(&su(1), Some(&backup_app()));
    let switch = ApprovalRequest::owner_mode("en");
    let dash = char::from_u32(0x2014).unwrap();
    for language in UiLanguage::ALL {
        for text in [
            request.owner_check_text_in(language),
            switch.message_in(language),
            switch.command_text_in(language),
        ] {
            assert!(!text.trim().is_empty(), "{language:?}");
            assert!(!text.contains(dash), "{language:?}: {text}");
            assert!(!text.contains('{'), "{language:?}: {text}");
        }
        assert!(request.owner_check_text_in(language).contains("Backup"));
        assert!(request.owner_check_text_in(language).contains("id"));
    }
}

mod proof {
    //! The owner check as proof the service verifies: a fake key store stands in for Windows
    //! Hello and the Secure Enclave, with HMAC standing in for their signatures, so a "key"
    //! here is the HMAC key and the "public key" the service keeps is the same bytes.

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use dsa_host_core::owner_proof::{
        CredentialCheck, CredentialGate, Credentials, KeyStep, OwnerChallenge, OwnerKeys,
        OwnerProof, Password,
    };
    use dsa_host_core::root_approval::{
        ApprovalMode, ApprovalPrompt, ApprovalRequest, PromptAnswer, RootApproval,
    };
    use dsa_host_core::settings::{MachineSettings, MemorySettings, SettingsStore};
    use dsa_protocol::auth::hmac_sha256;

    use super::{backup_app, su, ASK_APP, USER};

    const ANN_KEY: &[u8] = b"ann's key, made through Hello";
    const ANN_NEW_KEY: &[u8] = b"ann's key, made after Hello was set up again";
    const BOB_KEY: &[u8] = b"bob's key";

    fn sign(key: &[u8], message: &[u8]) -> Vec<u8> {
        hmac_sha256(key, message).to_vec()
    }

    /// What happened in an owner check, in order, on the platform's side and the service's.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Event {
        /// The platform showed the account's credential prompt.
        CredentialsAsked,
        /// The service checked the credentials with the OS.
        CredentialsChecked,
        /// The platform made a key, while the service held the key given here.
        KeyMade { registered: Option<Vec<u8>> },
    }

    type Events = Arc<Mutex<Vec<Event>>>;

    type Answer = Box<dyn FnMut(&OwnerChallenge, &CredentialGate) -> OwnerProof + Send>;

    /// A platform whose owner check answers what the test says, and which keeps each
    /// challenge it was given.
    struct KeyStore {
        answer: Mutex<Answer>,
        challenges: Mutex<Vec<OwnerChallenge>>,
    }

    impl KeyStore {
        fn answering(
            &self,
            answer: impl FnMut(&OwnerChallenge, &CredentialGate) -> OwnerProof + Send + 'static,
        ) {
            *self.answer.lock().unwrap() = Box::new(answer);
        }

        fn steps(&self) -> Vec<KeyStep> {
            self.challenges
                .lock()
                .unwrap()
                .iter()
                .map(|c| c.step)
                .collect()
        }
    }

    impl ApprovalPrompt for KeyStore {
        fn ask(&self, _request: &ApprovalRequest, _timeout: Duration) -> PromptAnswer {
            PromptAnswer::Unavailable("the owner-only mode asks no administrator".into())
        }

        fn check_owner(&self, _request: &ApprovalRequest, _timeout: Duration) -> PromptAnswer {
            // A program in the session that only says the check passed.
            PromptAnswer::Approved
        }

        fn prove_owner(
            &self,
            _request: &ApprovalRequest,
            challenge: &OwnerChallenge,
            gate: &CredentialGate,
            _timeout: Duration,
        ) -> OwnerProof {
            self.challenges.lock().unwrap().push(challenge.clone());
            (self.answer.lock().unwrap())(challenge, gate)
        }
    }

    /// The service's key operations: HMAC for a signature, and ann's password, "right", for
    /// her credentials.
    struct ServiceKeys {
        checked: Mutex<Vec<String>>,
        events: Events,
    }

    impl OwnerKeys for ServiceKeys {
        fn verify(&self, public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
            sign(public_key, message) == signature
        }

        fn check_credentials(&self, account: &str, credentials: &Credentials) -> CredentialCheck {
            self.checked.lock().unwrap().push(account.to_string());
            self.events.lock().unwrap().push(Event::CredentialsChecked);
            if account == USER
                && credentials.user == "PC\\ann"
                && credentials.password.as_bytes() == b"right"
            {
                CredentialCheck::Passed
            } else {
                CredentialCheck::Refused
            }
        }
    }

    fn ann(password: &str) -> Credentials {
        Credentials {
            user: "PC\\ann".into(),
            domain: String::new(),
            password: Password::new(password.as_bytes().to_vec()),
        }
    }

    struct Service {
        store: Arc<MemorySettings>,
        platform: Arc<KeyStore>,
        keys: Arc<ServiceKeys>,
        events: Events,
        approval: RootApproval,
        lines: Arc<Mutex<Vec<String>>>,
    }

    impl Service {
        /// A service whose account takes the owner check alone, so each su call asks it once.
        fn new() -> Service {
            let store = Arc::new(MemorySettings::default());
            store
                .set_machine(MachineSettings {
                    root_elevation: true,
                    ..Default::default()
                })
                .unwrap();
            store.set_root_app(USER, ASK_APP, "ask").unwrap();
            store.set_root_approval(USER, ApprovalMode::Owner).unwrap();
            let platform = Arc::new(KeyStore {
                answer: Mutex::new(Box::new(|_, _| OwnerProof::Failed(PromptAnswer::Denied))),
                challenges: Mutex::new(Vec::new()),
            });
            let events = Events::default();
            let keys = Arc::new(ServiceKeys {
                checked: Mutex::new(Vec::new()),
                events: Arc::clone(&events),
            });
            let lines = Arc::new(Mutex::new(Vec::<String>::new()));
            let logged = Arc::clone(&lines);
            let approval = RootApproval::new(
                USER,
                Arc::clone(&store) as Arc<dyn SettingsStore>,
                Arc::clone(&platform) as Arc<dyn ApprovalPrompt>,
                Arc::new(move |line: &str| logged.lock().unwrap().push(line.into())),
            )
            .with_owner_keys(
                Arc::clone(&keys) as Arc<dyn OwnerKeys>,
                Arc::clone(&store) as Arc<dyn SettingsStore>,
            )
            .with_timeout(Duration::from_secs(5));
            Service {
                store,
                platform,
                keys,
                events,
                approval,
                lines,
            }
        }

        /// One su call, after a restart of Android, so no grace from an earlier one applies.
        fn su(&self, request_id: u64) -> dsa_protocol::control::SuDecision {
            self.approval.restart();
            self.approval.decide(&su(request_id), Some(&backup_app()))
        }

        fn key(&self) -> Option<Vec<u8>> {
            self.store.root_owner_key(USER).unwrap()
        }

        fn last_line(&self) -> String {
            self.lines
                .lock()
                .unwrap()
                .last()
                .cloned()
                .unwrap_or_default()
        }

        /// The events since the last call.
        fn take_events(&self) -> Vec<Event> {
            std::mem::take(&mut *self.events.lock().unwrap())
        }

        /// A platform's round that makes `key` the way every platform does: it shows the
        /// credential prompt, where ann types `password`, hands what was typed to the gate,
        /// and makes the key and signs only once the gate passed them.
        fn credentials_then_key(
            &self,
            password: &'static str,
            key: &'static [u8],
        ) -> impl FnMut(&OwnerChallenge, &CredentialGate) -> OwnerProof + Send + 'static {
            let (events, store) = (Arc::clone(&self.events), Arc::clone(&self.store));
            move |c: &OwnerChallenge, gate: &CredentialGate| {
                events.lock().unwrap().push(Event::CredentialsAsked);
                let check = gate.check(ann(password));
                if check != CredentialCheck::Passed {
                    return OwnerProof::Failed(check.answer());
                }
                events.lock().unwrap().push(Event::KeyMade {
                    registered: store.root_owner_key(USER).unwrap(),
                });
                OwnerProof::NewKey {
                    challenge: c.message.clone(),
                    public_key: key.to_vec(),
                    signature: sign(key, &c.message),
                }
            }
        }
    }

    #[test]
    fn fr35_the_owner_check_needs_a_signature_the_service_verifies() {
        let service = Service::new();

        // The account's first key, offered without the account's credentials, as another
        // program in the session could offer its own before the owner's first check: not
        // registered.
        service.platform.answering(|c, _| OwnerProof::NewKey {
            challenge: c.message.clone(),
            public_key: BOB_KEY.to_vec(),
            signature: sign(BOB_KEY, &c.message),
        });
        let unproven = service.su(101);
        assert!(!unproven.approved);
        assert_eq!(service.platform.steps(), vec![KeyStep::Create]);
        assert_eq!(service.key(), None);
        assert!(
            service
                .last_line()
                .contains("before the account's credentials passed"),
            "{}",
            service.last_line()
        );

        // ... nor after wrong credentials, even by a platform that offers the key anyway.
        service.platform.answering(|c, gate| {
            assert_eq!(gate.check(ann("wrong")), CredentialCheck::Refused);
            OwnerProof::NewKey {
                challenge: c.message.clone(),
                public_key: BOB_KEY.to_vec(),
                signature: sign(BOB_KEY, &c.message),
            }
        });
        assert!(!service.su(102).approved);
        assert_eq!(
            service.platform.steps(),
            vec![KeyStep::Create, KeyStep::Create]
        );
        assert_eq!(service.key(), None);

        // The account's first check takes its credentials, then makes its key, through Hello,
        // and the service keeps the public key once the key's signature of the challenge
        // verifies.
        service
            .platform
            .answering(service.credentials_then_key("right", ANN_KEY));
        let first = service.su(1);
        assert!(first.approved, "{}", first.reason);
        assert_eq!(
            service.platform.steps(),
            vec![KeyStep::Create, KeyStep::Create, KeyStep::Create]
        );
        assert_eq!(service.key().as_deref(), Some(ANN_KEY));
        assert!(
            service
                .last_line()
                .contains("the account's credentials, then a signature by its first key"),
            "{}",
            service.last_line()
        );
        // The rounds above are done with: they are left out of what follows.
        let skip = 2;

        // The challenge is bound to the account, the app and the request, and is fresh.
        let challenges = service.platform.challenges.lock().unwrap()[skip..].to_vec();
        let text = String::from_utf8(challenges[0].message.clone()).unwrap();
        assert!(text.contains(&format!("account {USER}\n")), "{text}");
        assert!(text.contains(&format!("app {ASK_APP}\n")), "{text}");
        assert!(text.contains("request 1\n"), "{text}");
        assert!(text.contains("issued "), "{text}");

        // A correct signature by the account's key passes.
        service.platform.answering(|c, _| OwnerProof::Signed {
            challenge: c.message.clone(),
            signature: sign(ANN_KEY, &c.message),
        });
        let signed = service.su(2);
        assert!(signed.approved, "{}", signed.reason);
        assert!(
            service
                .last_line()
                .contains("a signature by the account's key"),
            "{}",
            service.last_line()
        );
        let challenges = service.platform.challenges.lock().unwrap()[skip..].to_vec();
        assert_ne!(challenges[0].message, challenges[1].message);
        assert_eq!(challenges[1].step, KeyStep::Sign);

        // A bare "passed", as a program in the session could send, is refused.
        service.platform.answering(|_, _| OwnerProof::Passed);
        let bare = service.su(3);
        assert!(!bare.approved);
        assert!(bare.reason.contains("owner"), "{}", bare.reason);
        assert!(
            service.last_line().contains("no proof"),
            "{}",
            service.last_line()
        );

        // A replayed challenge, with the signature that once passed, is refused at once.
        let used = challenges[1].message.clone();
        let used_signature = sign(ANN_KEY, &used);
        let before = service.platform.steps().len();
        service.platform.answering(move |_, _| OwnerProof::Signed {
            challenge: used.clone(),
            signature: used_signature.clone(),
        });
        assert!(!service.su(4).approved);
        assert_eq!(service.platform.steps().len(), before + 1);
        assert!(
            service.last_line().contains("already used"),
            "{}",
            service.last_line()
        );

        // A signature over another challenge, or by another account's key, does not verify:
        // the service asks for the account's credentials, which the forger does not have.
        for forged in [
            sign(ANN_KEY, b"another challenge"),
            sign(BOB_KEY, b"the challenge, signed by bob"),
        ] {
            let before = service.platform.steps().len();
            let wrong_key = forged.clone();
            let mut round = 0;
            service.platform.answering(move |c, _| {
                round += 1;
                match round {
                    1 => OwnerProof::Signed {
                        challenge: c.message.clone(),
                        signature: wrong_key.clone(),
                    },
                    _ => OwnerProof::Credentials {
                        challenge: c.message.clone(),
                        credentials: ann("wrong"),
                    },
                }
            });
            let refused = service.su(5);
            assert!(!refused.approved);
            assert_eq!(
                service.platform.steps()[before..],
                [KeyStep::Sign, KeyStep::Replace]
            );
            assert_eq!(service.key().as_deref(), Some(ANN_KEY));
        }
        // ... and bob's key itself, signing the real challenge, is not ann's.
        let before = service.platform.steps().len();
        service.platform.answering(|c, _| match c.step {
            KeyStep::Sign => OwnerProof::Signed {
                challenge: c.message.clone(),
                signature: sign(BOB_KEY, &c.message),
            },
            // Offering bob's key as ann's new one, without her credentials.
            _ => OwnerProof::NewKey {
                challenge: c.message.clone(),
                public_key: BOB_KEY.to_vec(),
                signature: sign(BOB_KEY, &c.message),
            },
        });
        assert!(!service.su(6).approved);
        assert_eq!(
            service.platform.steps()[before..],
            [KeyStep::Sign, KeyStep::Replace]
        );
        assert_eq!(service.key().as_deref(), Some(ANN_KEY));

        // Hello was set up again, so the key that signs is not the registered one: the account's
        // credentials are checked, then the new key replaces the old.
        let before = service.platform.steps().len();
        let mut replace = service.credentials_then_key("right", ANN_NEW_KEY);
        service.platform.answering(move |c, gate| match c.step {
            KeyStep::Sign => OwnerProof::Signed {
                challenge: c.message.clone(),
                signature: sign(ANN_NEW_KEY, &c.message),
            },
            _ => replace(c, gate),
        });
        let replaced = service.su(7);
        assert!(replaced.approved, "{}", replaced.reason);
        assert_eq!(
            service.platform.steps()[before..],
            [KeyStep::Sign, KeyStep::Replace]
        );
        assert_eq!(service.key().as_deref(), Some(ANN_NEW_KEY));
        assert_eq!(service.keys.checked.lock().unwrap().last().unwrap(), USER);

        // A key the store no longer has asks the same: credentials, then a new key.
        let mut replace = service.credentials_then_key("right", ANN_KEY);
        service.platform.answering(move |c, gate| match c.step {
            KeyStep::Sign => OwnerProof::KeyMissing {
                challenge: c.message.clone(),
            },
            _ => replace(c, gate),
        });
        assert!(service.su(8).approved);
        assert_eq!(service.key().as_deref(), Some(ANN_KEY));

        // The new key with wrong credentials replaces nothing, even offered anyway.
        service.platform.answering(|c, gate| match c.step {
            KeyStep::Sign => OwnerProof::KeyMissing {
                challenge: c.message.clone(),
            },
            _ => {
                assert_eq!(gate.check(ann("wrong")), CredentialCheck::Refused);
                OwnerProof::NewKey {
                    challenge: c.message.clone(),
                    public_key: BOB_KEY.to_vec(),
                    signature: sign(BOB_KEY, &c.message),
                }
            }
        });
        assert!(!service.su(9).approved);
        assert_eq!(service.key().as_deref(), Some(ANN_KEY));

        // An account without Hello answers with its credentials, which the service checks.
        service.platform.answering(|c, _| OwnerProof::Credentials {
            challenge: c.message.clone(),
            credentials: ann("right"),
        });
        assert!(service.su(10).approved);
        assert!(
            service
                .last_line()
                .contains("the account's own credentials"),
            "{}",
            service.last_line()
        );
        service.platform.answering(|c, _| OwnerProof::Credentials {
            challenge: c.message.clone(),
            credentials: ann("wrong"),
        });
        assert!(!service.su(11).approved);

        // A check the person refused stays refused.
        service
            .platform
            .answering(|_, _| OwnerProof::Failed(PromptAnswer::Cancelled));
        assert!(!service.su(12).approved);
    }

    /// The person sees the credential check before the key is made, at the first key and at a
    /// replacement alike: the round hands the credentials to the service first, the service
    /// checks them, and only then is the key made and registered.
    #[test]
    fn fr35_the_credentials_are_asked_before_the_key_is_made() {
        let service = Service::new();

        // The first key.
        service
            .platform
            .answering(service.credentials_then_key("right", ANN_KEY));
        let first = service.su(1);
        assert!(first.approved, "{}", first.reason);
        assert_eq!(service.platform.steps(), vec![KeyStep::Create]);
        assert_eq!(
            service.take_events(),
            vec![
                Event::CredentialsAsked,
                Event::CredentialsChecked,
                Event::KeyMade { registered: None },
            ]
        );
        assert_eq!(service.key().as_deref(), Some(ANN_KEY));

        // A replacement, after the registered key no longer verified.
        let mut replace = service.credentials_then_key("right", ANN_NEW_KEY);
        service.platform.answering(move |c, gate| match c.step {
            KeyStep::Sign => OwnerProof::Signed {
                challenge: c.message.clone(),
                signature: sign(ANN_NEW_KEY, &c.message),
            },
            _ => replace(c, gate),
        });
        let replaced = service.su(2);
        assert!(replaced.approved, "{}", replaced.reason);
        assert_eq!(
            service.platform.steps()[1..],
            [KeyStep::Sign, KeyStep::Replace]
        );
        assert_eq!(
            service.take_events(),
            vec![
                Event::CredentialsAsked,
                Event::CredentialsChecked,
                Event::KeyMade {
                    registered: Some(ANN_KEY.to_vec())
                },
            ]
        );
        assert_eq!(service.key().as_deref(), Some(ANN_NEW_KEY));

        // Credentials that do not pass end the round before any key is made.
        let mut replace = service.credentials_then_key("wrong", BOB_KEY);
        service.platform.answering(move |c, gate| match c.step {
            KeyStep::Sign => OwnerProof::KeyMissing {
                challenge: c.message.clone(),
            },
            _ => replace(c, gate),
        });
        assert!(!service.su(3).approved);
        assert_eq!(
            service.take_events(),
            vec![Event::CredentialsAsked, Event::CredentialsChecked]
        );
        assert_eq!(service.key().as_deref(), Some(ANN_NEW_KEY));

        // A round that only signs takes no credentials at its gate.
        service.platform.answering(|c, gate| {
            assert_eq!(gate.check(ann("right")), CredentialCheck::Refused);
            OwnerProof::Signed {
                challenge: c.message.clone(),
                signature: sign(ANN_NEW_KEY, &c.message),
            }
        });
        assert!(service.su(4).approved);
        assert_eq!(service.take_events(), vec![]);

        // Credentials that passed, with no key made after them (the person chose the password
        // over Hello), are the proof; said without them, they are not.
        service.platform.answering(|c, gate| match c.step {
            KeyStep::Sign => OwnerProof::KeyMissing {
                challenge: c.message.clone(),
            },
            _ => {
                assert_eq!(gate.check(ann("right")), CredentialCheck::Passed);
                OwnerProof::CredentialsChecked {
                    challenge: c.message.clone(),
                }
            }
        });
        assert!(service.su(5).approved);
        assert!(
            service
                .last_line()
                .contains("the account's own credentials"),
            "{}",
            service.last_line()
        );
        service.platform.answering(|c, _| match c.step {
            KeyStep::Sign => OwnerProof::KeyMissing {
                challenge: c.message.clone(),
            },
            _ => OwnerProof::CredentialsChecked {
                challenge: c.message.clone(),
            },
        });
        assert!(!service.su(6).approved);
        assert_eq!(service.key().as_deref(), Some(ANN_NEW_KEY));
    }

    #[test]
    fn fr35_a_proof_crosses_a_process_boundary_intact() {
        let challenge = OwnerChallenge {
            step: KeyStep::Replace,
            message: b"challenge".to_vec(),
        };
        assert_eq!(
            OwnerChallenge::decode(&challenge.encode()),
            Some(challenge.clone())
        );
        for proof in [
            OwnerProof::Signed {
                challenge: b"c".to_vec(),
                signature: b"s".to_vec(),
            },
            OwnerProof::NewKey {
                challenge: b"c".to_vec(),
                public_key: b"k".to_vec(),
                signature: b"s".to_vec(),
            },
            OwnerProof::Credentials {
                challenge: b"c".to_vec(),
                credentials: ann("right"),
            },
            OwnerProof::CredentialsChecked {
                challenge: b"c".to_vec(),
            },
            OwnerProof::KeyMissing {
                challenge: b"c".to_vec(),
            },
        ] {
            let frame = proof.encode().unwrap();
            // A proof is never taken for credentials at a gate.
            assert_eq!(Credentials::decode_for_gate(&frame), None);
            assert_eq!(OwnerProof::decode(&frame), Some(proof));
            // A frame cut short, or with bytes after it, is no proof.
            assert_eq!(OwnerProof::decode(&frame[..frame.len() - 1]), None);
            assert_eq!(OwnerProof::decode(&[frame.as_slice(), b"x"].concat()), None);
        }
        // "Passed" cannot be sent at all.
        assert_eq!(OwnerProof::Passed.encode(), None);
        // Credentials for a gate cross whole, and are never taken for a proof.
        let frame = ann("right").encode_for_gate();
        assert_eq!(Credentials::decode_for_gate(&frame), Some(ann("right")));
        assert_eq!(OwnerProof::decode(&frame), None);
        assert_eq!(
            Credentials::decode_for_gate(&frame[..frame.len() - 1]),
            None
        );
        // So does the gate's answer.
        for check in [
            CredentialCheck::Passed,
            CredentialCheck::Refused,
            CredentialCheck::Unavailable("no logon service".into()),
        ] {
            assert_eq!(CredentialCheck::decode(&check.encode()), Some(check));
        }
        assert_eq!(CredentialCheck::decode(b""), None);
        // A gate with no service behind it passes nothing.
        assert_ne!(
            CredentialGate::none().check(ann("right")),
            CredentialCheck::Passed
        );
        // A password's Debug says nothing of it.
        assert_eq!(
            format!("{:?}", Password::new(b"right".to_vec())),
            "Password(..)"
        );
    }
}
