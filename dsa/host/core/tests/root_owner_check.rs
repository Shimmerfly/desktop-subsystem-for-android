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
