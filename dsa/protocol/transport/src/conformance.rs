//! The behaviour every transport must have, as tests that run against any of them.
//!
//! A crate that implements a transport runs the whole suite with
//! [`transport_conformance!`](crate::transport_conformance), passing an expression that
//! makes a fresh listener and a connector that reaches it. The in-memory fake runs the
//! same suite, which is what lets tests above the transport trust the fake.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::{Connection, Connector, Listener, Stop, TransportError, MAX_FRAME_LEN};

/// Makes a fresh listener and a connector that reaches it.
pub type MakeTransport<'a> = &'a mut dyn FnMut() -> (Box<dyn Listener>, Box<dyn Connector>);

const WAIT: Duration = Duration::from_secs(10);

/// How long a test lets a thread wait before it ends the wait, so the thread is asleep in
/// the platform's wait rather than still on its way there.
const SETTLE: Duration = Duration::from_millis(100);

/// Generates one `#[test]` per conformance check, named after the requirement it defends.
///
/// ```text
/// dsa_transport::transport_conformance!(memory_pair());
/// ```
///
/// `transport_conformance!(framing_only: make())` leaves out the check that a closer ends a
/// `recv` waiting with no limit, for a test vehicle that only exercises the shared framing
/// and whose socket cannot be woken that way (a TCP socket on Windows). Every transport the
/// product uses runs the full suite.
#[macro_export]
macro_rules! transport_conformance {
    ($make:expr) => {
        $crate::transport_conformance!(framing_only: $make);

        #[test]
        fn pr1_a_closer_ends_a_recv_that_waits_without_a_limit() {
            $crate::conformance::a_closer_ends_a_recv_that_waits_without_a_limit(&mut || $make);
        }
        #[test]
        fn fr2_a_closer_ends_a_send_the_peer_takes_nothing_of() {
            $crate::conformance::a_closer_ends_a_send_the_peer_takes_nothing_of(&mut || $make);
        }
        #[test]
        fn fr3_closing_after_the_closer_woke_the_recv_ends_the_connection_for_the_peer() {
            $crate::conformance::closing_after_the_closer_woke_the_recv_ends_the_connection_for_the_peer(
                &mut || $make,
            );
        }
    };
    (framing_only: $make:expr) => {
        #[test]
        fn pr1_frames_arrive_whole_and_in_order() {
            $crate::conformance::frames_arrive_whole_and_in_order(&mut || $make);
        }
        #[test]
        fn pr1_frames_travel_in_both_directions() {
            $crate::conformance::frames_travel_in_both_directions(&mut || $make);
        }
        #[test]
        fn pr1_a_receive_timeout_leaves_the_connection_usable() {
            $crate::conformance::a_receive_timeout_leaves_the_connection_usable(&mut || $make);
        }
        #[test]
        fn pr1_frames_sent_before_close_arrive_then_close_is_reported() {
            $crate::conformance::frames_sent_before_close_arrive_then_close_is_reported(
                &mut || $make,
            );
        }
        #[test]
        fn pr1_a_dropped_connection_is_reported_as_closed() {
            $crate::conformance::a_dropped_connection_is_reported_as_closed(&mut || $make);
        }
        #[test]
        fn pr1_an_oversized_frame_is_refused_before_sending() {
            $crate::conformance::an_oversized_frame_is_refused_before_sending(&mut || $make);
        }
        #[test]
        fn pr1_accept_times_out_when_nobody_connects() {
            $crate::conformance::accept_times_out_when_nobody_connects(&mut || $make);
        }
        #[test]
        fn nfr3_a_stop_ends_an_accept_that_waits_without_a_limit() {
            $crate::conformance::a_stop_ends_an_accept_that_waits_without_a_limit(
                &mut || $make,
            );
        }
        #[test]
        fn pr1_a_closed_listener_accepts_nothing_more() {
            $crate::conformance::a_closed_listener_accepts_nothing_more(&mut || $make);
        }
        #[test]
        fn pr1_an_accept_without_a_limit_takes_a_connection() {
            $crate::conformance::an_accept_without_a_limit_takes_a_connection(&mut || $make);
        }
        #[test]
        fn nfr5_a_client_that_left_before_it_was_accepted_leaves_the_listener_listening() {
            $crate::conformance::a_client_that_left_before_it_was_accepted_leaves_the_listener_listening(
                &mut || $make,
            );
        }
    };
}

fn connect(
    make: MakeTransport<'_>,
) -> (Box<dyn Listener>, Box<dyn Connection>, Box<dyn Connection>) {
    let (mut listener, mut connector) = make();
    let client = connector.connect(WAIT).expect("connect");
    let server = listener.accept(Some(WAIT)).expect("accept");
    (listener, server, client)
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

pub fn frames_arrive_whole_and_in_order(make: MakeTransport<'_>) {
    let (_listener, mut server, mut client) = connect(make);
    // Sizes around the header length and the read chunk, plus the largest allowed frame.
    let sizes = [
        0,
        1,
        3,
        4,
        5,
        1000,
        65_535,
        65_536,
        65_537,
        1 << 20,
        MAX_FRAME_LEN,
    ];
    let sender = thread::spawn(move || {
        for (seed, len) in sizes.iter().enumerate() {
            client.send(&pattern(*len, seed as u8)).expect("send");
        }
        client
    });
    for (seed, len) in sizes.iter().enumerate() {
        let frame = server.recv(Some(WAIT)).expect("recv");
        assert_eq!(frame.len(), *len, "frame {seed} has the wrong length");
        assert!(
            frame == pattern(*len, seed as u8),
            "frame {seed} arrived corrupted"
        );
    }
    drop(sender.join().expect("sender thread"));
}

pub fn frames_travel_in_both_directions(make: MakeTransport<'_>) {
    let (_listener, mut server, mut client) = connect(make);
    for round in 0..100u32 {
        client.send(&round.to_le_bytes()).expect("client send");
        let got = server.recv(Some(WAIT)).expect("server recv");
        assert_eq!(got, round.to_le_bytes());
        server
            .send(&(round + 1).to_le_bytes())
            .expect("server send");
        let got = client.recv(Some(WAIT)).expect("client recv");
        assert_eq!(got, (round + 1).to_le_bytes());
    }
}

pub fn a_receive_timeout_leaves_the_connection_usable(make: MakeTransport<'_>) {
    let (_listener, mut server, mut client) = connect(make);
    assert_eq!(
        server.recv(Some(Duration::from_millis(50))),
        Err(TransportError::Timeout)
    );
    assert_eq!(
        server.recv(Some(Duration::ZERO)),
        Err(TransportError::Timeout)
    );
    client.send(b"after the timeout").expect("send");
    assert_eq!(server.recv(Some(WAIT)).expect("recv"), b"after the timeout");
}

pub fn frames_sent_before_close_arrive_then_close_is_reported(make: MakeTransport<'_>) {
    let (_listener, mut server, mut client) = connect(make);
    client.send(b"one").expect("send");
    client.send(b"two").expect("send");
    client.close();
    assert_eq!(server.recv(Some(WAIT)).expect("recv"), b"one");
    assert_eq!(server.recv(Some(WAIT)).expect("recv"), b"two");
    assert_eq!(server.recv(Some(WAIT)), Err(TransportError::Closed));
    assert_eq!(client.recv(Some(WAIT)), Err(TransportError::Closed));
}

pub fn a_dropped_connection_is_reported_as_closed(make: MakeTransport<'_>) {
    let (_listener, mut server, client) = connect(make);
    drop(client);
    assert_eq!(server.recv(Some(WAIT)), Err(TransportError::Closed));
}

pub fn an_oversized_frame_is_refused_before_sending(make: MakeTransport<'_>) {
    let (_listener, mut server, mut client) = connect(make);
    let oversized = vec![0u8; MAX_FRAME_LEN + 1];
    assert_eq!(
        client.send(&oversized),
        Err(TransportError::FrameTooLarge {
            len: MAX_FRAME_LEN + 1,
            max: MAX_FRAME_LEN
        })
    );
    client.send(b"still fine").expect("send after the refusal");
    assert_eq!(server.recv(Some(WAIT)).expect("recv"), b"still fine");
}

pub fn accept_times_out_when_nobody_connects(make: MakeTransport<'_>) {
    let (mut listener, _connector) = make();
    match listener.accept(Some(Duration::from_millis(50))) {
        Err(TransportError::Timeout) => {}
        Err(other) => panic!("expected a timeout, got {other}"),
        Ok(_) => panic!("expected a timeout, got a connection"),
    }
}

/// An `accept` with no time limit sleeps until the listener's closer, through a [`Stop`],
/// ends it; it returns `Closed` at once rather than at the next look at a flag. A wait that
/// does not wake would leave the thread asleep and the test failing after [`WAIT`].
pub fn a_stop_ends_an_accept_that_waits_without_a_limit(make: MakeTransport<'_>) {
    let (mut listener, _connector) = make();
    let stop = Stop::new();
    let _registered = stop.close_on_stop(listener.closer());
    let (done, finished) = mpsc::channel();
    let waiter = thread::spawn(move || {
        let result = listener.accept(None).map(|_| ());
        let _ = done.send(result);
    });
    thread::sleep(SETTLE);
    assert!(
        finished.try_recv().is_err(),
        "accept returned before anyone connected or stopped it"
    );
    stop.stop();
    match finished.recv_timeout(WAIT) {
        Ok(Err(TransportError::Closed)) => {}
        Ok(other) => panic!("expected the stopped accept to report Closed, got {other:?}"),
        Err(_) => panic!("the stop did not wake the accept"),
    }
    waiter.join().expect("accepting thread");
}

/// Once closed, a listener reports `Closed` at once, even with a connection waiting.
pub fn a_closed_listener_accepts_nothing_more(make: MakeTransport<'_>) {
    let (mut listener, mut connector) = make();
    let _client = connector.connect(WAIT);
    listener.closer().close();
    match listener.accept(Some(WAIT)) {
        Err(TransportError::Closed) => {}
        Err(other) => panic!("expected Closed, got {other}"),
        Ok(_) => panic!("a closed listener accepted a connection"),
    }
}

/// An `accept` with no time limit returns the connection that comes.
pub fn an_accept_without_a_limit_takes_a_connection(make: MakeTransport<'_>) {
    let (mut listener, mut connector) = make();
    let dialler = thread::spawn(move || {
        thread::sleep(SETTLE);
        let mut client = connector.connect(WAIT).expect("connect");
        client.send(b"hello").expect("send");
        (client, connector)
    });
    let mut server = listener.accept(None).expect("accept");
    assert_eq!(server.recv(Some(WAIT)).expect("recv"), b"hello");
    drop(dialler.join().expect("dialling thread"));
}

/// A client that connects and goes before the listener accepts it (a command that gave up
/// waiting) never ends the listener: `accept` does not report `Closed` for it, and the next
/// client is accepted. The client that left is dropped by the listener, or handed over as a
/// connection that has already ended, when the transport cannot tell before a read.
pub fn a_client_that_left_before_it_was_accepted_leaves_the_listener_listening(
    make: MakeTransport<'_>,
) {
    let (mut listener, mut connector) = make();
    drop(connector.connect(WAIT).expect("connect"));
    // On another thread, since a transport may let the next client in only once the
    // listener has let the last one go.
    let dialler = thread::spawn(move || {
        let mut client = connector
            .connect(WAIT)
            .expect("the listener is still there for the next client");
        client.send(b"next").expect("send");
        (client, connector)
    });
    let mut arrived = None;
    for _ in 0..2 {
        let mut server = match listener.accept(Some(WAIT)) {
            Ok(server) => server,
            Err(error) => panic!("the listener ended after a client that left: {error}"),
        };
        match server.recv(Some(WAIT)) {
            Ok(frame) => {
                arrived = Some(frame);
                break;
            }
            // The client that left, handed over before the listener could tell.
            Err(TransportError::Closed) => {}
            Err(error) => panic!("expected the next client's frame, got {error}"),
        }
    }
    assert_eq!(arrived.as_deref(), Some(&b"next"[..]));
    drop(dialler.join().expect("dialling thread"));
}

/// A `recv` with no time limit sleeps until the connection's closer ends it, and returns
/// `Closed` at once; later calls report `Closed` too.
pub fn a_closer_ends_a_recv_that_waits_without_a_limit(make: MakeTransport<'_>) {
    let (_listener, mut server, _client) = connect(make);
    let closer = server.closer().expect("closer");
    let (done, finished) = mpsc::channel();
    let waiter = thread::spawn(move || {
        let first = server.recv(None);
        let later = server.recv(Some(Duration::ZERO));
        let _ = done.send((first, later));
    });
    thread::sleep(SETTLE);
    assert!(
        finished.try_recv().is_err(),
        "recv returned before anything arrived or it was closed"
    );
    closer.close();
    match finished.recv_timeout(WAIT) {
        Ok((first, later)) => {
            assert_eq!(first, Err(TransportError::Closed));
            assert_eq!(later, Err(TransportError::Closed));
        }
        Err(_) => panic!("the closer did not wake the recv"),
    }
    waiter.join().expect("receiving thread");
}

/// A sender whose peer takes nothing any more, as one that hangs, waits once the transport is
/// full. The connection's closer ends that wait, which is what lets the host stop a guest that
/// hangs. A transport that never waits (the in-memory one) has nothing to end.
pub fn a_closer_ends_a_send_the_peer_takes_nothing_of(make: MakeTransport<'_>) {
    let (_listener, server, _client) = connect(make);
    let closer = server.closer().expect("closer");
    let mut sender = server
        .try_clone_sender()
        .expect("a second handle that sends");
    let (sent, sends) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let writer = thread::spawn(move || {
        // More than any socket holds, in frames that leave room for a write of part of one.
        let frame = vec![7u8; 1 << 20];
        for _ in 0..64 {
            if let Err(error) = sender.send(&frame) {
                let _ = done.send(Err(error));
                return;
            }
            let _ = sent.send(());
        }
        let _ = done.send(Ok(()));
    });
    // Until a send has been under way for as long as a wait takes to settle.
    while sends.recv_timeout(SETTLE).is_ok() {}
    closer.close();
    match finished.recv_timeout(WAIT) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => assert!(
            matches!(error, TransportError::Closed | TransportError::Io { .. }),
            "the send ended with {error}"
        ),
        Err(_) => panic!("the closer did not end the send"),
    }
    writer.join().expect("sending thread");
}

/// How the window manager ends an app's window program once its last window closed: it drops
/// the sender it shares with the reading thread and uses the connection's closer; the reading
/// thread, woken with `Closed`, closes the connection and then keeps it while it waits for the
/// program to exit. The peer's `recv` must report `Closed` then, with the connection not yet
/// dropped: the program ends only when it sees the end, so an end that came only with the drop
/// would never come.
pub fn closing_after_the_closer_woke_the_recv_ends_the_connection_for_the_peer(
    make: MakeTransport<'_>,
) {
    let (_listener, mut server, mut client) = connect(make);
    let sender = server.try_clone_sender();
    let closer = server.closer().expect("closer");
    let (done, finished) = mpsc::channel();
    let reader = thread::spawn(move || {
        let woken = server.recv(None);
        server.close();
        let _ = done.send(woken);
        // Kept, not dropped, until the test has looked at the peer.
        server
    });
    thread::sleep(SETTLE);
    drop(sender);
    closer.close();
    match finished.recv_timeout(WAIT) {
        Ok(woken) => assert_eq!(woken, Err(TransportError::Closed)),
        Err(_) => panic!("the closer did not wake the recv"),
    }
    assert_eq!(
        client.recv(Some(WAIT)),
        Err(TransportError::Closed),
        "the peer did not see the end of a connection closed after its closer was used"
    );
    drop(reader.join().expect("reading thread"));
}
