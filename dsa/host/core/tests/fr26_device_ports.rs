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
