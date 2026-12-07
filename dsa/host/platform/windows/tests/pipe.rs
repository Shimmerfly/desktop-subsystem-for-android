//! The local API over a real named pipe.
#![cfg(windows)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use dsa_host_windows::pipe::{
    NamedPipeConnector, NamedPipeListener, PipeStarts, DEFAULT_PIPE_SDDL,
};
use dsa_transport::local::{LocalListener, PeerIgnoringListener};
use dsa_transport::{Connector, Listener};

/// Grants the current user too, since CI runs tests in a service session, not
/// interactively, and IU would not match.
const TEST_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;OW)(A;;GRGW;;;AU)";

fn fresh_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "dsa-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn pipe_pair() -> (Box<dyn Listener>, Box<dyn Connector>) {
    let name = fresh_name();
    let listener = NamedPipeListener::bind(&name, TEST_SDDL).expect("creating the pipe");
    (
        Box::new(PeerIgnoringListener(listener)),
        Box::new(NamedPipeConnector { name }),
    )
}

dsa_transport::transport_conformance!(pipe_pair());

fn pipe_local_pair() -> dsa_host_core::host_api_conformance::LocalPair {
    let name = fresh_name();
    let listener = NamedPipeListener::bind(&name, TEST_SDDL).expect("creating the pipe");
    (
        Box::new(listener),
        Box::new(NamedPipeConnector { name }),
        dsa_host_windows::pipe::current_user_sid().unwrap(),
    )
}

/// The local API itself over a real named pipe.
mod host_api {
    use super::*;
    dsa_host_core::host_api_conformance!(pipe_local_pair());
}

#[test]
fn pr5_the_service_learns_the_clients_user_from_windows() {
    let name = fresh_name();
    let mut listener = NamedPipeListener::bind(&name, TEST_SDDL).unwrap();
    let _client = NamedPipeConnector { name }
        .connect(Duration::from_secs(5))
        .unwrap();
    let (_, peer) = listener.accept(Some(Duration::from_secs(5))).unwrap();
    let expected = dsa_host_windows::pipe::current_user_sid().unwrap();
    assert_eq!(peer.user, expected);
}

#[test]
fn fr17_the_service_learns_whether_the_client_is_an_administrator() {
    let name = fresh_name();
    let mut listener = NamedPipeListener::bind(&name, TEST_SDDL).unwrap();
    let _client = NamedPipeConnector { name }
        .connect(Duration::from_secs(5))
        .unwrap();
    let (_, peer) = listener.accept(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(
        peer.administrator,
        dsa_host_windows::pipe::current_process_is_administrator()
    );
}

/// A client that gives up (a `dsa` whose answer did not come in time) and goes before the
/// service accepts it must not end the service's listening: the next client is accepted.
#[test]
fn nfr5_a_client_that_left_before_it_was_accepted_leaves_the_pipe_listening() {
    let name = fresh_name();
    let mut listener = NamedPipeListener::bind(&name, TEST_SDDL).unwrap();
    let left = NamedPipeConnector { name: name.clone() }
        .connect(Duration::from_secs(5))
        .unwrap();
    drop(left);
    let next = std::thread::spawn(move || {
        let mut client = NamedPipeConnector { name }
            .connect(Duration::from_secs(5))
            .expect("the pipe is still there for the next client");
        client.send(b"next").unwrap();
        client
    });
    let (mut accepted, _) = listener
        .accept(Some(Duration::from_secs(5)))
        .expect("the listener goes on after a client that left");
    assert_eq!(
        accepted.recv(Some(Duration::from_secs(5))).unwrap(),
        b"next"
    );
    drop(next.join().unwrap());
}

#[test]
fn pr5_a_second_server_cannot_take_over_the_name() {
    let name = fresh_name();
    let _first = NamedPipeListener::bind(&name, TEST_SDDL).unwrap();
    assert!(NamedPipeListener::bind(&name, TEST_SDDL).is_err());
}

#[test]
fn pr5_an_invalid_security_descriptor_is_refused() {
    assert!(NamedPipeListener::bind(&fresh_name(), "not sddl").is_err());
    assert!(DEFAULT_PIPE_SDDL.starts_with("D:P"));
}

/// The window manager sends each app window its frames from one thread while another waits
/// for what the window says back, over one pipe.
#[test]
fn pr1_a_pipe_sends_from_a_clone_while_another_thread_receives() {
    let (mut listener, mut connector) = pipe_pair();
    let mut near = connector.connect(Duration::from_secs(5)).unwrap();
    let mut far = listener.accept(Some(Duration::from_secs(5))).unwrap();
    let mut sender = near
        .try_clone_sender()
        .expect("a pipe can share its handle");
    let reader = std::thread::spawn(move || near.recv(Some(Duration::from_secs(5))));
    std::thread::sleep(Duration::from_millis(50));
    let started = std::time::Instant::now();
    sender.send(b"frame").unwrap();
    assert_eq!(far.recv(Some(Duration::from_secs(5))).unwrap(), b"frame");
    assert!(started.elapsed() < Duration::from_secs(1));
    far.send(b"presented").unwrap();
    assert_eq!(reader.join().unwrap().unwrap(), b"presented");
}

#[test]
fn nfr3_a_client_waits_for_the_pipe_to_listen_and_not_on_a_timer() {
    use dsa_host_core::follower::ServiceStarts;
    use std::time::Instant;
    let name = fresh_name();
    let mut starts = PipeStarts::new(&name);
    let stop = dsa_transport::Stop::new();
    // No listener: the wait lasts until its deadline, and says nothing came.
    starts.arm();
    let deadline = Instant::now() + Duration::from_millis(300);
    assert!(!starts.wait_until(&stop, deadline));
    assert!(Instant::now() >= deadline);
    // A listener that comes ends the wait as it binds the pipe.
    starts.arm();
    let binding = {
        let name = name.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            NamedPipeListener::bind(&name, TEST_SDDL).expect("creating the pipe")
        })
    };
    let started = Instant::now();
    assert!(starts.wait_until(&stop, started + Duration::from_secs(10)));
    assert!(started.elapsed() < Duration::from_secs(5));
    let listener = binding.join().unwrap();
    // While it listens, a client that armed after it was told already tries at once; one
    // that armed and found it gone waits for the next.
    drop(listener);
    starts.arm();
    let deadline = Instant::now() + Duration::from_millis(200);
    assert!(!starts.wait_until(&stop, deadline));
}
