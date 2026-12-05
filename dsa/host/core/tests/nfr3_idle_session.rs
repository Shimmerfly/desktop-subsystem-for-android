//! A running session sleeps until something happens: a request, a message from the guest or
//! one of the lifecycle's deadlines. Nothing wakes it on a timer of its own, a deadline still
//! comes on time, and a guest that ends is heard of at once.

mod common;

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::session::{
    GuestExit, GuestLauncher, Session, SessionConfig, SessionState, StopReason,
};
use dsa_protocol::auth::BootSecret;
use dsa_protocol::control::{envelope::Body, Envelope, GuestBoot, Role};
use dsa_protocol::encode;
use dsa_protocol::handshake::{guest_connect, local_hello};
use dsa_transport::memory::{self, MemoryConnector};
use dsa_transport::{Connection, Connector};

const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Guest {
    secret: Option<BootSecret>,
    running: bool,
    /// Set when the guest ended by itself.
    ended: Option<String>,
    /// The session's notice for this boot's end.
    notice: Option<GuestExit>,
    /// How many times the session asked whether the guest ended, and what it cannot run
    /// without.
    exit_asks: usize,
    prerequisite_asks: usize,
}

/// A launcher that says when its guest ends, as Hyper-V and crosvm do.
#[derive(Clone, Default)]
struct TellingLauncher(Arc<Mutex<Guest>>);

impl TellingLauncher {
    fn secret(&self) -> BootSecret {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(secret) = self.0.lock().unwrap().secret.clone() {
                return secret;
            }
            assert!(Instant::now() < deadline, "the guest was never started");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Ends the guest as a VM that crashes does, and tells the session.
    fn end(&self, why: &str) {
        let notice = {
            let mut guest = self.0.lock().unwrap();
            guest.ended = Some(why.into());
            guest.notice.clone()
        };
        notice
            .expect("the session asked to hear of the end")
            .ended();
    }

    fn asks(&self) -> (usize, usize) {
        let guest = self.0.lock().unwrap();
        (guest.exit_asks, guest.prerequisite_asks)
    }
}

impl GuestLauncher for TellingLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        let mut guest = self.0.lock().unwrap();
        guest.secret = Some(secret.clone());
        guest.running = true;
        guest.ended = None;
        Ok(())
    }

    fn stop(&mut self, _timeout: Duration) -> Result<(), String> {
        let mut guest = self.0.lock().unwrap();
        guest.running = false;
        guest.secret = None;
        Ok(())
    }

    fn exited(&mut self) -> Option<String> {
        let mut guest = self.0.lock().unwrap();
        guest.exit_asks += 1;
        guest.ended.clone()
    }

    fn notify_exit(&mut self, exit: GuestExit) -> bool {
        self.0.lock().unwrap().notice = Some(exit);
        true
    }

    fn prerequisite(&mut self) -> Option<String> {
        self.0.lock().unwrap().prerequisite_asks += 1;
        None
    }
}

fn session(launcher: TellingLauncher, config: SessionConfig) -> (Session, MemoryConnector) {
    let (listener, connector) = memory::pair();
    let config = SessionConfig {
        connect_timeout: WAIT,
        stop_timeout: WAIT,
        ..config
    };
    (
        Session::new(
            launcher,
            Box::new(listener),
            ControlHandshake::new("dsa-host test", WAIT),
            config,
        ),
        connector,
    )
}

/// Connects as the guest's daemon and says Android is ready.
fn connect_guest(
    connector: &mut MemoryConnector,
    launcher: &TellingLauncher,
) -> Box<dyn Connection> {
    let secret = launcher.secret();
    let mut daemon = connector.connect(WAIT).expect("the daemon connects");
    guest_connect(
        daemon.as_mut(),
        &local_hello(Role::Guest, "dsa-guestd test"),
        &secret,
        WAIT,
    )
    .expect("the host accepts the daemon");
    let mut daemon: Box<dyn Connection> = Box::new(common::PastConnectSettings(daemon));
    daemon
        .send(&encode(&Envelope {
            body: Some(Body::GuestBoot(GuestBoot {
                boot_completed: true,
                agent_connected: true,
            })),
        }))
        .expect("the daemon sends");
    daemon
}

#[test]
fn nfr3_an_idle_session_wakes_for_nothing_but_its_deadlines() {
    let launcher = TellingLauncher::default();
    let (session, mut connector) = session(launcher.clone(), SessionConfig::default());
    session.start();
    let _daemon = connect_guest(&mut connector, &launcher);
    assert!(session.wait_for(SessionState::Active, WAIT));
    // What the connection brings settles first.
    thread::sleep(Duration::from_millis(300));

    let (exit_asks, prerequisite_asks) = launcher.asks();
    let turns = session.turns();
    let watched = Duration::from_millis(2500);
    thread::sleep(watched);
    let (exit_asks_after, prerequisite_asks_after) = launcher.asks();
    let woke = session.turns() - turns;
    let prerequisite_looks = prerequisite_asks_after - prerequisite_asks;

    assert_eq!(
        exit_asks_after, exit_asks,
        "the session asked whether the guest ended although the launcher tells it"
    );
    // The launcher is asked for what the guest cannot run without once a second, the one
    // deadline an idle session keeps besides the disk's every few seconds; nothing else wakes
    // it, where it used to wake fifty times a second.
    assert!(
        prerequisite_looks <= 3,
        "the prerequisite was asked for {prerequisite_looks} times in {watched:?}"
    );
    assert!(
        woke <= prerequisite_looks + 1,
        "an idle session woke {woke} times in {watched:?}, {prerequisite_looks} of them for \
         its prerequisite"
    );
}

#[test]
fn fr10_the_screen_goes_off_when_the_doze_delay_has_passed() {
    let doze_delay = Duration::from_millis(400);
    let launcher = TellingLauncher::default();
    let (session, mut connector) = session(
        launcher.clone(),
        SessionConfig {
            doze_delay,
            ..SessionConfig::default()
        },
    );
    session.start();
    let mut daemon = connect_guest(&mut connector, &launcher);
    assert!(session.wait_for(SessionState::Active, WAIT));
    // No window has been shown, so the delay counts from the moment Android is ready.
    let hidden = Instant::now();

    let deadline = hidden + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let frame = daemon
            .recv(Some(left))
            .expect("the screen goes off in time");
        let envelope = dsa_protocol::decode(&frame).expect("a control message");
        if let Some(Body::ScreenState(state)) = envelope.body {
            if !state.on {
                break;
            }
        }
    }
    let after = hidden.elapsed();
    assert!(
        after + Duration::from_millis(20) >= doze_delay,
        "the screen went off after {after:?}, before the delay of {doze_delay:?}"
    );
    assert!(
        after < doze_delay + Duration::from_millis(500),
        "the screen went off {after:?} after the windows were hidden, for a delay of \
         {doze_delay:?}"
    );
}

#[test]
fn nfr3_a_guest_that_ends_is_stopped_as_soon_as_the_launcher_says() {
    let launcher = TellingLauncher::default();
    let (session, mut connector) = session(launcher.clone(), SessionConfig::default());
    session.start();
    let _daemon = connect_guest(&mut connector, &launcher);
    assert!(session.wait_for(SessionState::Active, WAIT));
    thread::sleep(Duration::from_millis(200));

    let ended = Instant::now();
    launcher.end("the Android VM exited by itself");
    assert!(session.wait_for(SessionState::Stopped, WAIT));
    let after = ended.elapsed();
    assert!(
        after < Duration::from_millis(500),
        "the session took {after:?} to hear the guest had ended"
    );
    assert!(matches!(
        session.last_reason(),
        Some(StopReason::GuestExited { .. }) | Some(StopReason::GuestCrashed { .. })
    ));
}
