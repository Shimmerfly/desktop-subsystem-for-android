//! The guest's control daemon hears each device port the host starts listening on: at once
//! while it is connected, even before Android has finished booting, and again each time it
//! connects. Its HALs wait for that word instead of trying their ports on a timer. Through the
//! session's public surface over the in-memory transport.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::session::{GuestLauncher, Session, SessionConfig};
use dsa_protocol::auth::BootSecret;
use dsa_protocol::control::{envelope::Body, Role};
use dsa_protocol::handshake::{guest_connect, local_hello};
use dsa_transport::memory::{self, MemoryConnector};
use dsa_transport::{Connection, Connector, TransportError};

const WAIT: Duration = Duration::from_secs(10);
const CAMERA_PORT: u32 = dsa_host_core::camera::CAMERA_PORT;
const AUDIO_PORT: u32 = dsa_host_core::audio::AUDIO_PORT;

#[derive(Clone, Default)]
struct Launcher {
    secret: Arc<Mutex<Option<BootSecret>>>,
}

impl GuestLauncher for Launcher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        *self.secret.lock().unwrap() = Some(secret.clone());
        Ok(())
    }
    fn stop(&mut self, _timeout: Duration) -> Result<(), String> {
        *self.secret.lock().unwrap() = None;
        Ok(())
    }
}

fn secret_of(launcher: &Launcher) -> BootSecret {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(secret) = launcher.secret.lock().unwrap().clone() {
            return secret;
        }
        assert!(Instant::now() < deadline, "the guest never started");
        thread::sleep(Duration::from_millis(5));
    }
}

fn started() -> (Arc<Session>, MemoryConnector, Launcher) {
    let launcher = Launcher::default();
    let handshake = ControlHandshake::new("dsa-host test", WAIT);
    let (listener, connector) = memory::pair();
    let config = SessionConfig {
        connect_timeout: WAIT,
        stop_timeout: WAIT,
        ..SessionConfig::default()
    };
    let session = Arc::new(Session::new(
        launcher.clone(),
        Box::new(listener),
        handshake,
        config,
    ));
    (session, connector, launcher)
}

fn daemon(connector: &mut MemoryConnector, launcher: &Launcher) -> Box<dyn Connection> {
    let secret = secret_of(launcher);
    let mut guest = connector.connect(WAIT).expect("the daemon connects");
    guest_connect(
        guest.as_mut(),
        &local_hello(Role::Guest, "dsa-channeld test"),
        &secret,
        WAIT,
    )
    .expect("the host accepts the daemon");
    guest
}

/// The device ports the host names to the guest within `within`, skipping other messages.
fn ports_heard(guest: &mut Box<dyn Connection>, within: Duration) -> Vec<u32> {
    let deadline = Instant::now() + within;
    let mut ports = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return ports;
        }
        match guest.recv(Some(left)) {
            Ok(frame) => {
                let body = dsa_protocol::decode(&frame).expect("well formed").body;
                if let Some(Body::DevicePortListening(listening)) = body {
                    ports.push(listening.port);
                }
            }
            Err(TransportError::Timeout) => return ports,
            Err(error) => panic!("the control channel failed: {error}"),
        }
    }
}

#[test]
fn fr26_a_device_port_the_host_listens_on_before_the_daemon_connects_is_told_when_it_does() {
    let (session, mut connector, launcher) = started();
    session.start();
    session.device_port_listening(CAMERA_PORT);
    session.device_port_listening(AUDIO_PORT);
    let mut guest = daemon(&mut connector, &launcher);
    let mut ports = ports_heard(&mut guest, Duration::from_secs(2));
    ports.sort_unstable();
    assert_eq!(ports, vec![AUDIO_PORT, CAMERA_PORT]);
    session.stop();
}

#[test]
fn fr26_a_device_port_the_host_listens_on_while_the_guest_boots_is_told_at_once() {
    let (session, mut connector, launcher) = started();
    session.start();
    let mut guest = daemon(&mut connector, &launcher);
    // Nothing was listening yet, so nothing is said, and nothing comes on its own later.
    assert!(ports_heard(&mut guest, Duration::from_millis(300)).is_empty());
    session.device_port_listening(CAMERA_PORT);
    assert_eq!(
        ports_heard(&mut guest, Duration::from_secs(2)),
        vec![CAMERA_PORT]
    );
    // Told once per start of listening: the daemon is not told again while nothing changes.
    assert!(ports_heard(&mut guest, Duration::from_millis(300)).is_empty());
    session.stop();
}

/// An Android that records the device ports the host says it listens on.
#[derive(Default)]
struct Listening {
    ports: Mutex<Vec<u32>>,
}

impl dsa_host_core::host_api::UserAndroid for Listening {
    fn state(&self) -> dsa_host_core::session::SessionState {
        dsa_host_core::session::SessionState::Starting
    }
    fn last_reason(&self) -> Option<String> {
        None
    }
    fn start(&self) {}
    fn stop(&self) {}
    fn pointer(
        &self,
        _: &dsa_host_core::input::PointerEvent,
    ) -> Result<(), dsa_host_core::tasks::TaskRequestError> {
        Ok(())
    }
    fn key(
        &self,
        _: &dsa_host_core::keys::KeyEvent,
    ) -> Result<(), dsa_host_core::tasks::TaskRequestError> {
        Ok(())
    }
    fn ime(
        &self,
        _: &dsa_host_core::ime::ImeEvent,
    ) -> Result<(), dsa_host_core::tasks::TaskRequestError> {
        Ok(())
    }
    fn captured(
        &self,
        _: &dsa_host_core::input::CaptureInput,
    ) -> Result<(), dsa_host_core::tasks::TaskRequestError> {
        Ok(())
    }
    fn share_clipboard(&self, _: bool) {}
    fn host_clipboard(&self, _: String) {}
    fn watch_clipboard(&self) -> Option<dsa_host_core::queue::Receiver<String>> {
        None
    }
    fn device_port_listening(&self, port: u32) {
        self.ports.lock().unwrap().push(port);
    }
}

#[test]
fn fr26_the_window_manager_or_device_lender_tells_the_users_android_of_each_port_it_binds() {
    use dsa_host_core::host_api::{HostApiService, PerUser, ServiceFacts, UserAndroid};
    use dsa_host_core::host_api_conformance::RunningService;
    use dsa_transport::local;

    let android = Arc::new(Listening::default());
    let (listener, mut connector) = local::pair();
    let shared = Arc::clone(&android);
    let androids = Arc::new(PerUser::new(move |_: &str| {
        Ok(Arc::clone(&shared) as Arc<dyn UserAndroid>)
    }));
    let service = HostApiService::new(androids, "test service").with_settings(
        Arc::new(dsa_host_core::settings::MemorySettings::default()),
        ServiceFacts::default(),
    );
    let _service = RunningService::start_service(Box::new(listener), service);

    // Answered while Android still boots: its HALs are the ones waiting for the word.
    dsa_host_core::host_api::report_device_port(&mut connector, "test", CAMERA_PORT)
        .expect("the service is told");
    dsa_host_core::host_api::report_device_port(&mut connector, "test", AUDIO_PORT)
        .expect("the service is told");
    assert_eq!(
        *android.ports.lock().unwrap(),
        vec![CAMERA_PORT, AUDIO_PORT]
    );
}
