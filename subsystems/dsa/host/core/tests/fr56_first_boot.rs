//! Whether Android opened the data it was given, as the session finds out and writes down:
//! through the session's public API and the control channel, over the in-memory transport, with
//! a guest whose agent answers as Android's does.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dsa_host_core::addon_disk::Addon;
use dsa_host_core::android_api::conformance::Waited;
use dsa_host_core::first_boot::{FirstBoot, REPORT_FILE};
use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::queue::Bell;
use dsa_host_core::session::{Session, SessionConfig, SessionState};
use dsa_host_core::test_guest::TestGuest;
use dsa_protocol::auth::BootSecret;
use dsa_protocol::control::{self, envelope::Body, Envelope, Role};
use dsa_protocol::encode;
use dsa_protocol::handshake::{guest_connect, local_hello};
use dsa_transport::memory::{self, MemoryConnector};
use dsa_transport::{Connection, Connector};

const WAIT: Duration = Duration::from_secs(10);

/// A guest that keeps the secret of its boot, and what the report said as it was started.
#[derive(Clone)]
struct FakeLauncher {
    secret: Arc<Waited<Option<BootSecret>>>,
    folder: PathBuf,
    first: Arc<FirstBoot>,
}

impl TestGuest for FakeLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        assert!(
            self.folder.join(REPORT_FILE).exists(),
            "a start is counted before it is made"
        );
        self.first.starts_with(&Addon::ALL);
        self.secret.set(Some(secret.clone()));
        Ok(())
    }
    fn stop(&mut self, _timeout: Duration) -> Result<(), String> {
        self.secret.set(None);
        Ok(())
    }
}

struct Rig {
    folder: PathBuf,
    launcher: FakeLauncher,
    session: Arc<Session>,
    connector: MemoryConnector,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let folder =
            std::env::temp_dir().join(format!("dsa-fr56-first-boot-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let launcher = FakeLauncher {
            secret: Arc::default(),
            folder: folder.clone(),
            first: Arc::new(FirstBoot::new(&folder)),
        };
        let (listener, connector) = memory::pair();
        let config = SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        };
        let session = Session::new(
            launcher.clone(),
            Box::new(listener),
            ControlHandshake::new("dsa-host test", WAIT),
            config,
        );
        session.follow_first_boot(Arc::clone(&launcher.first));
        Rig {
            folder,
            launcher,
            session: Arc::new(session),
            connector,
        }
    }

    fn report(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.folder.join(REPORT_FILE)).unwrap()).unwrap()
    }

    /// The agent goes away. The session reads in order, so when it has heard this it has
    /// also taken what the guest sent before.
    fn agent_goes(&self, guest: &mut Box<dyn Connection>) {
        let heard = Bell::new();
        self.session.ring_when_agent_changed(&heard);
        send(
            guest,
            Body::GuestBoot(control::GuestBoot {
                boot_completed: true,
                agent_connected: false,
            }),
        );
        let mut rung = 0;
        heard.wait_until(&mut rung, Some(Instant::now() + WAIT));
        assert_ne!(rung, 0, "the session never heard the guest");
    }

    /// Starts Android until its agent is connected.
    fn boot(&mut self) -> Box<dyn Connection> {
        self.session.start();
        let secret = self
            .launcher
            .secret
            .wait_for(WAIT, |secret| secret.clone())
            .expect("the guest never started");
        let mut guest = self.connector.connect(WAIT).expect("the daemon connects");
        guest_connect(
            guest.as_mut(),
            &local_hello(Role::Guest, "dsa-channeld test"),
            &secret,
            WAIT,
        )
        .expect("the host accepts the daemon");
        // The session rings after it told the agent what a new one is told. Heard here, that is not
        // taken for the agent's going later.
        let heard = Bell::new();
        self.session.ring_when_agent_changed(&heard);
        send(
            &mut guest,
            Body::GuestBoot(control::GuestBoot {
                boot_completed: true,
                agent_connected: true,
            }),
        );
        let mut rung = 0;
        heard.wait_until(&mut rung, Some(Instant::now() + WAIT));
        assert_ne!(rung, 0, "the session never heard that the agent came");
        guest
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.session.stop();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn send(guest: &mut Box<dyn Connection>, body: Body) {
    guest
        .send(&encode(&Envelope { body: Some(body) }))
        .expect("the guest sends");
}

fn next(guest: &mut Box<dyn Connection>, what: &str, wanted: impl Fn(&Body) -> bool) {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        let frame = guest.recv(Some(WAIT)).expect("a message for the guest");
        let body = dsa_protocol::decode(&frame).expect("well formed").body;
        if body.as_ref().is_some_and(&wanted) {
            return;
        }
    }
    panic!("the host never sent {what}");
}

fn checked(problem: &str) -> Body {
    Body::DataChecked(control::DataChecked {
        file_system: 0x4ccf_e824_4332_5efa,
        apps: 3,
        problem: problem.into(),
    })
}

#[test]
fn fr56_the_data_is_opened_once_the_agent_read_its_apps() {
    let mut rig = Rig::new("opened");
    let mut guest = rig.boot();
    next(&mut guest, "CheckData", |body| {
        matches!(body, Body::CheckData(_))
    });
    assert!(rig.report().get("outcome").is_none());
    send(&mut guest, checked(""));
    rig.agent_goes(&mut guest);
    let report = rig.report();
    assert_eq!(report["outcome"], "opened");
    assert_eq!(report["file_system"], "4ccfe82443325efa");
    assert_eq!(report["attempts"], 1);
}

#[test]
fn fr56_an_add_on_android_says_it_runs_without_is_not_in_the_report() {
    let mut rig = Rig::new("addons");
    let mut guest = rig.boot();
    next(&mut guest, "GappsQuery", |body| {
        matches!(body, Body::GappsQuery(_))
    });
    send(&mut guest, Body::GappsState(control::GappsState::default()));
    next(&mut guest, "ArmTranslationQuery", |body| {
        matches!(body, Body::ArmTranslationQuery(_))
    });
    send(
        &mut guest,
        Body::ArmTranslationState(control::ArmTranslationState {
            active: true,
            ..Default::default()
        }),
    );
    next(&mut guest, "CheckData", |body| {
        matches!(body, Body::CheckData(_))
    });
    send(&mut guest, checked(""));
    rig.agent_goes(&mut guest);
    let report = rig.report();
    assert_eq!(report["outcome"], "opened");
    assert_eq!(
        report["addons"],
        serde_json::json!(["arm-translation.img", "widevine.img"])
    );
}

#[test]
fn fr56_data_whose_apps_cannot_be_read_is_reported_as_failed() {
    let mut rig = Rig::new("failed");
    let mut guest = rig.boot();
    next(&mut guest, "CheckData", |body| {
        matches!(body, Body::CheckData(_))
    });
    send(&mut guest, checked("org.example.notes: Input/output error"));
    rig.agent_goes(&mut guest);
    let report = rig.report();
    assert_eq!(report["outcome"], "failed");
    assert_eq!(report["detail"], "org.example.notes: Input/output error");
}

#[test]
fn fr56_a_start_stopped_by_the_user_leaves_no_word_of_the_data() {
    let mut rig = Rig::new("stopped");
    let _guest = rig.boot();
    rig.session.stop();
    assert!(rig.session.wait_for(SessionState::Stopped, WAIT));
    let report = rig.report();
    assert_eq!(report["attempts"], 0);
    assert!(report.get("outcome").is_none());
}
