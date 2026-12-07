//! The in-memory fake passes the same conformance suite as the socket transports.

use dsa_transport::memory;
use dsa_transport::{Connection, Connector, Listener};

fn memory_pair() -> (Box<dyn Listener>, Box<dyn Connector>) {
    let (listener, connector) = memory::pair();
    (Box::new(listener), Box::new(connector))
}

dsa_transport::transport_conformance!(memory_pair());

#[test]
fn pr1_connecting_without_a_listener_is_reported_as_closed() {
    let (listener, mut connector) = memory::pair();
    drop(listener);
    assert_eq!(
        connector.connect(std::time::Duration::from_secs(1)).err(),
        Some(dsa_transport::TransportError::Closed)
    );
}

#[test]
fn pr1_a_cloned_sender_sends_while_another_thread_waits_to_receive() {
    let (mut listener, mut connector) = memory::pair();
    let mut near = connector
        .connect(std::time::Duration::from_secs(1))
        .unwrap();
    let mut far = listener
        .accept(Some(std::time::Duration::from_secs(1)))
        .unwrap();
    let mut sender = near
        .try_clone_sender()
        .expect("memory connections share a sender");
    let reader = std::thread::spawn(move || near.recv(Some(std::time::Duration::from_secs(5))));
    sender.send(b"one").unwrap();
    sender.send(b"two").unwrap();
    assert_eq!(
        far.recv(Some(std::time::Duration::from_secs(5))).unwrap(),
        b"one"
    );
    assert_eq!(
        far.recv(Some(std::time::Duration::from_secs(5))).unwrap(),
        b"two"
    );
    far.send(b"back").unwrap();
    assert_eq!(reader.join().unwrap().unwrap(), b"back");
}

/// A connection whose peer has left still gives a sender, as a socket does: its send and the
/// connection's recv report the end, rather than the connection seeming unable to share.
#[test]
fn pr1_a_sender_made_after_the_peer_left_reports_the_end() {
    let (near, far) = memory::connection_pair();
    drop(far);
    let mut near = near;
    let mut sender = near
        .try_clone_sender()
        .expect("a connection whose peer left still shares a sender");
    assert_eq!(
        sender.send(b"late"),
        Err(dsa_transport::TransportError::Closed)
    );
    assert_eq!(near.recv(None), Err(dsa_transport::TransportError::Closed));
}

/// How long the idle checks leave a waiting thread alone before they look at it.
const IDLE: std::time::Duration = std::time::Duration::from_millis(300);

/// An accept with no limit sleeps until something happens: in a quiet period its thread is
/// not woken once, and the stop then ends it at once.
#[test]
fn nfr3_an_idle_listener_waits_without_waking() {
    let (mut listener, _connector) = memory::pair();
    let wakeups = listener.wakeups();
    let stop = dsa_transport::Stop::new();
    let _registered = stop.close_on_stop(listener.closer());
    let waiter = std::thread::spawn(move || listener.accept(None).map(|_| ()));
    std::thread::sleep(IDLE);
    assert_eq!(wakeups.count(), 0, "the idle accept was woken");
    stop.stop();
    assert_eq!(
        waiter.join().unwrap(),
        Err(dsa_transport::TransportError::Closed)
    );
}

/// A recv with no limit sleeps until something happens, and its closer ends it at once.
#[test]
fn nfr3_an_idle_connection_waits_without_waking() {
    let (mut near, _far) = memory::connection_pair();
    let wakeups = near.wakeups();
    let closer = near.closer().unwrap();
    let waiter = std::thread::spawn(move || near.recv(None));
    std::thread::sleep(IDLE);
    assert_eq!(wakeups.count(), 0, "the idle recv was woken");
    closer.close();
    assert_eq!(
        waiter.join().unwrap(),
        Err(dsa_transport::TransportError::Closed)
    );
}

/// A frame that arrives wakes the waiting thread once, and nothing else does.
#[test]
fn nfr3_a_waiting_recv_wakes_only_for_what_arrives() {
    let (mut near, mut far) = memory::connection_pair();
    let wakeups = near.wakeups();
    let waiter = std::thread::spawn(move || near.recv(None));
    std::thread::sleep(IDLE);
    far.send(b"one").unwrap();
    assert_eq!(waiter.join().unwrap().unwrap(), b"one");
    assert!(wakeups.count() <= 1, "woken {} times", wakeups.count());
}
