//! The host's Bluetooth as the service serves it: a desktop session's client asks the service
//! to serve its user's Android, and the Android the service holds is the real session wrapped
//! as the service wraps it (its image updates, and DSA's own). The guest's messages reach the
//! client, the client's reach the guest, and a client that goes away fails what it had not
//! answered. Everything runs over the in-memory transports.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::host_api::{HostApiClient, PerUser, UserAndroid};
use dsa_host_core::host_api_conformance::RunningService;
use dsa_host_core::session::{GuestLauncher, Session, SessionConfig, SessionState};
use dsa_host_core::update::policy::InstalledImage;
use dsa_host_core::update::program_service::{ProgramStatus, WithProgramStatus};
use dsa_host_core::update::service::{UpdateNotices, UpdatingAndroid};
use dsa_host_core::update::store::ImageStore;
use dsa_protocol::auth::BootSecret;
use dsa_protocol::control::{self, envelope::Body, Envelope, Role};
use dsa_protocol::encode;
use dsa_protocol::handshake::{guest_connect, local_hello};
use dsa_transport::memory::{self, MemoryConnector};
use dsa_transport::{local, Connection, Connector};

const WAIT: Duration = Duration::from_secs(10);

const HEADPHONES: u64 = 0x00_1a_7d_da_71_13;

/// A guest that only records the secret each boot was given.
#[derive(Clone, Default)]
struct FakeLauncher(Arc<Mutex<Option<BootSecret>>>);

impl FakeLauncher {
    fn secret(&self) -> BootSecret {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(secret) = self.0.lock().unwrap().clone() {
                return secret;
            }
            assert!(Instant::now() < deadline, "the guest never started");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl GuestLauncher for FakeLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(secret.clone());
        Ok(())
    }
    fn stop(&mut self, _timeout: Duration) -> Result<(), String> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

fn send_body(agent: &mut Box<dyn Connection>, body: Body) {
    agent
        .send(&encode(&Envelope { body: Some(body) }))
        .expect("the agent sends");
}

/// A running session and its guest's agent, connected and booted.
fn running_session() -> (Arc<Session>, Box<dyn Connection>) {
    let launcher = FakeLauncher::default();
    let (listener, mut connector): (_, MemoryConnector) = memory::pair();
    let session = Arc::new(Session::new(
        launcher.clone(),
        Box::new(listener),
        ControlHandshake::new("dsa-host test", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    ));
    session.start();
    let secret = launcher.secret();
    let mut agent = connector.connect(WAIT).expect("the agent connects");
    guest_connect(
        agent.as_mut(),
        &local_hello(Role::Guest, "dsa-guestd test"),
        &secret,
        WAIT,
    )
    .expect("the host accepts the agent");
    send_body(
        &mut agent,
        Body::GuestBoot(control::GuestBoot {
            boot_completed: true,
            agent_connected: true,
        }),
    );
    assert!(session.wait_for(SessionState::Active, WAIT));
    (session, agent)
}

/// The next message to the guest that `pick` takes, skipping the others the host sends.
fn guest_hears<T>(agent: &mut Box<dyn Connection>, mut pick: impl FnMut(Body) -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(Instant::now() < deadline, "the guest was never told");
        let frame = agent.recv(Some(WAIT)).expect("a message for the guest");
        let body = dsa_protocol::decode(&frame)
            .expect("well formed")
            .body
            .expect("a body");
        if let Some(found) = pick(body) {
            return found;
        }
    }
}

fn fresh_store() -> Arc<ImageStore> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "bluetooth-service-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("images/16.0.1")).unwrap();
    let installed = InstalledImage {
        version: "16.0.1".into(),
        android_major: 16,
        build: 1,
    };
    Arc::new(ImageStore::open(&root, &installed).unwrap())
}

/// The session as the service holds it while it updates Android's image.
fn updating(session: Arc<Session>) -> Arc<dyn UserAndroid> {
    Arc::new(UpdatingAndroid {
        session,
        store: fresh_store(),
        notices: Arc::new(UpdateNotices::default()),
        boot_timeout: WAIT,
        trial_running: Arc::new(AtomicBool::new(false)),
        rollback: Default::default(),
        image_restart: Default::default(),
        check_now: Default::default(),
    })
}

/// The session as a service that also updates DSA holds it: the image's updates inside, the
/// program's status around them.
fn with_program_status(session: Arc<Session>) -> Arc<dyn UserAndroid> {
    Arc::new(WithProgramStatus {
        android: updating(session),
        status: Arc::new(ProgramStatus::default()),
    })
}

/// Serves the Bluetooth of the Android `wrap` makes of a running session through the host
/// API, and checks that messages go both ways and that a client that leaves fails what it held.
fn bluetooth_is_served_through(wrap: fn(Arc<Session>) -> Arc<dyn UserAndroid>) {
    let (session, mut agent) = running_session();
    let android = wrap(Arc::clone(&session));
    let (listener, mut connector) = local::pair();
    let androids = Arc::new(PerUser::new(move |_: &str| Ok(Arc::clone(&android))));
    let _service = RunningService::start(Box::new(listener), androids);

    let client = HostApiClient::connect(&mut connector, "dsa-wm test", WAIT).unwrap();
    let mut stream = client
        .serve_bluetooth()
        .expect("the service serves this Android's Bluetooth");

    // An app that uses Bluetooth opens in the guest: the client hears it.
    send_body(
        &mut agent,
        Body::BluetoothUse(control::BluetoothUse {
            radio: true,
            hal: false,
            busy: false,
        }),
    );
    let next = |stream: &mut dsa_host_core::host_api::BluetoothServiceStream| {
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(Instant::now() < deadline, "the client was never told");
            if let Some(envelope) = stream.next(Duration::from_millis(100)).unwrap() {
                return envelope.body.expect("a body");
            }
        }
    };
    assert_eq!(
        next(&mut stream),
        Body::BluetoothUse(control::BluetoothUse {
            radio: true,
            hal: false,
            busy: false,
        })
    );

    // The client tells the guest about the host's adapter: the guest hears it.
    stream
        .send(&Envelope {
            body: Some(Body::HostBluetoothAdapter(control::HostBluetoothAdapter {
                radio: control::BluetoothRadio::On as i32,
                address: 0x00_11_22_33_44_55,
                name: "DESK".into(),
                ..Default::default()
            })),
        })
        .unwrap();
    let adapter = guest_hears(&mut agent, |body| match body {
        Body::HostBluetoothAdapter(adapter) => Some(adapter),
        _ => None,
    });
    assert_eq!(adapter.radio, control::BluetoothRadio::On as i32);
    assert_eq!(adapter.name, "DESK");

    // The guest asks for a connection, and the client goes away before it answers: the guest
    // is told the request failed rather than waiting for it forever.
    send_body(
        &mut agent,
        Body::BluetoothConnect(control::BluetoothConnect {
            request_id: 9,
            address: HEADPHONES,
            address_type: control::BluetoothAddressType::Public as i32,
            transport: control::BluetoothTransport::Classic as i32,
            wait: false,
        }),
    );
    assert!(matches!(
        next(&mut stream),
        Body::BluetoothConnect(control::BluetoothConnect { request_id: 9, .. })
    ));
    drop(stream);
    let failed = guest_hears(&mut agent, |body| match body {
        Body::BluetoothConnected(connected) if connected.request_id == 9 => Some(connected),
        _ => None,
    });
    assert_ne!(failed.outcome, control::BluetoothOutcome::Ok as i32);
    assert_eq!(
        failed.detail,
        dsa_host_core::bluetooth::relay::GONE,
        "the guest hears that the session serving it went away"
    );

    session.stop();
}

#[test]
fn fr26_update_service_serves_bluetooth() {
    bluetooth_is_served_through(updating);
}

#[test]
fn fr26_program_update_service_serves_bluetooth() {
    bluetooth_is_served_through(with_program_status);
}
