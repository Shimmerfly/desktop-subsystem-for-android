//! The VM-following listener, over the in-memory transport.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use dsa_host_windows::guid::Guid;
use dsa_host_windows::vm_listener::{VmBoundListener, VmIdSlot};
use dsa_transport::memory::{self, MemoryConnector, Wakeups};
use dsa_transport::{Connector, Listener, Stop, TransportError};

const WAIT: Duration = Duration::from_secs(10);

/// How long the idle checks leave a waiting listener alone. The listener this replaces
/// looked at the slot every 20 ms, so a timer would show many times within it.
const QUIET: Duration = Duration::from_millis(300);

/// Every binding made so far: the VM ID, the connector that reaches it and the wakeups of the
/// thread waiting on its listener.
type Binds = Arc<Mutex<Vec<(Guid, MemoryConnector, Wakeups)>>>;

/// Rung after each binding is recorded. Shared by the tests of this file, which only makes a
/// wait look once more than it needs to.
fn bound() -> &'static dsa_host_core::queue::Bell {
    static BOUND: std::sync::OnceLock<dsa_host_core::queue::Bell> = std::sync::OnceLock::new();
    BOUND.get_or_init(dsa_host_core::queue::Bell::new)
}

/// The connector of the first binding `pick` takes, once the listener has made it.
fn connector_of(binds: &Binds, pick: impl Fn(&Guid) -> bool) -> MemoryConnector {
    let deadline = std::time::Instant::now() + WAIT;
    // A ring counted after the look makes the wait return at once, so nothing is missed.
    let mut seen = 0;
    loop {
        if let Some((_, connector, _)) = binds.lock().unwrap().iter().find(|(id, _, _)| pick(id)) {
            return connector.clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the listener never bound"
        );
        bound().wait_until(&mut seen, Some(deadline));
    }
}

/// A listener whose bind function records every ID it was asked for and hands out the
/// connector for that binding.
fn listener() -> (VmBoundListener, VmIdSlot, Binds) {
    let slot = VmIdSlot::default();
    let binds: Binds = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&binds);
    let listener = VmBoundListener::new(
        slot.clone(),
        Box::new(move |id| {
            let (listener, connector) = memory::pair();
            record
                .lock()
                .unwrap()
                .push((id, connector, listener.wakeups()));
            bound().ring();
            Ok(Box::new(listener))
        }),
    );
    (listener, slot, binds)
}

fn id(n: u32) -> Guid {
    Guid::new(n, 0, 0, [0; 8])
}

/// Runs an accept with no time limit on a thread of its own.
fn accept_in_background(
    mut listener: VmBoundListener,
) -> mpsc::Receiver<Result<(), TransportError>> {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(listener.accept(None).map(|_| ()));
    });
    finished
}

#[test]
fn pr1_without_a_running_vm_accept_times_out_without_binding() {
    let (mut listener, _slot, binds) = listener();
    assert!(matches!(
        listener.accept(Some(Duration::from_millis(60))),
        Err(TransportError::Timeout)
    ));
    assert!(binds.lock().unwrap().is_empty());
}

#[test]
fn pr1_the_listener_binds_to_the_vm_once_its_id_is_published() {
    let (mut listener, slot, binds) = listener();
    let publisher = {
        let slot = slot.clone();
        let binds = Arc::clone(&binds);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            slot.set(Some(id(1)));
            // The guest connects once the host is listening.
            connector_of(&binds, |_| true).connect(WAIT).unwrap()
        })
    };
    let mut accepted = listener
        .accept(Some(WAIT))
        .expect("accepts once the VM exists");
    let mut guest = publisher.join().unwrap();
    guest.send(b"hello").unwrap();
    assert_eq!(accepted.recv(Some(WAIT)).unwrap(), b"hello");
    assert_eq!(binds.lock().unwrap()[0].0, id(1));
}

#[test]
fn pr1_a_restarted_vm_with_a_new_id_gets_a_new_binding() {
    let (mut listener, slot, binds) = listener();
    slot.set(Some(id(1)));
    assert!(matches!(
        listener.accept(Some(Duration::from_millis(30))),
        Err(TransportError::Timeout)
    ));
    slot.set(Some(id(1)));
    assert!(matches!(
        listener.accept(Some(Duration::from_millis(30))),
        Err(TransportError::Timeout)
    ));
    assert_eq!(
        binds.lock().unwrap().len(),
        1,
        "the same VM keeps its binding"
    );

    slot.set(Some(id(2)));
    assert!(matches!(
        listener.accept(Some(Duration::from_millis(30))),
        Err(TransportError::Timeout)
    ));
    let ids: Vec<Guid> = binds.lock().unwrap().iter().map(|(id, _, _)| *id).collect();
    assert_eq!(ids, [id(1), id(2)]);
}

#[test]
fn pr1_a_failed_bind_is_reported() {
    let slot = VmIdSlot::with(Some(id(7)));
    let mut listener = VmBoundListener::new(
        slot,
        Box::new(|_| Err(TransportError::Unsupported("no Hyper-V sockets".into()))),
    );
    assert_eq!(
        listener.accept(Some(WAIT)).err(),
        Some(TransportError::Unsupported("no Hyper-V sockets".into()))
    );
}

/// With no VM the accept sleeps on the slot: it is not woken until the stop comes, and the
/// stop ends it at once.
#[test]
fn nfr3_without_a_vm_an_idle_listener_waits_without_waking_and_a_stop_ends_it() {
    let (listener, _slot, binds) = listener();
    let stop = Stop::new();
    let _registered = stop.close_on_stop(listener.closer());
    let finished = accept_in_background(listener);
    thread::sleep(QUIET);
    assert!(finished.try_recv().is_err(), "accept returned on its own");
    assert!(binds.lock().unwrap().is_empty());
    stop.stop();
    assert_eq!(
        finished
            .recv_timeout(WAIT)
            .expect("the stop ended the wait"),
        Err(TransportError::Closed)
    );
}

/// Bound to a running VM, the accept sleeps in the VM's listener, which is not woken while
/// nobody connects, and the stop ends it at once.
#[test]
fn nfr3_with_a_vm_an_idle_listener_waits_without_waking_and_a_stop_ends_it() {
    let (listener, slot, binds) = listener();
    slot.set(Some(id(1)));
    let stop = Stop::new();
    let _registered = stop.close_on_stop(listener.closer());
    let finished = accept_in_background(listener);
    thread::sleep(QUIET);
    assert!(finished.try_recv().is_err(), "accept returned on its own");
    let wakeups = binds.lock().unwrap()[0].2.clone();
    assert_eq!(wakeups.count(), 0, "the idle accept was woken");
    stop.stop();
    assert_eq!(
        finished
            .recv_timeout(WAIT)
            .expect("the stop ended the wait"),
        Err(TransportError::Closed)
    );
}

/// An ID published while the accept waits wakes it, and the listener binds to that VM and
/// takes its guest's connection.
#[test]
fn pr1_an_id_published_during_a_wait_without_a_limit_is_followed_at_once() {
    let (listener, slot, binds) = listener();
    let finished = accept_in_background(listener);
    thread::sleep(QUIET);
    slot.set(Some(id(1)));
    let mut connector = connector_of(&binds, |_| true);
    let _guest = connector.connect(WAIT).unwrap();
    assert_eq!(finished.recv_timeout(WAIT).expect("accepted"), Ok(()));
}

/// A VM that restarts with a new ID ends the accept on the old VM's listener, and the
/// listener follows to the new one without waiting for a timer.
#[test]
fn pr1_a_new_vm_during_a_wait_without_a_limit_is_followed_at_once() {
    let (listener, slot, binds) = listener();
    slot.set(Some(id(1)));
    let finished = accept_in_background(listener);
    thread::sleep(QUIET);
    slot.set(Some(id(2)));
    let mut connector = connector_of(&binds, |bound| *bound == id(2));
    let _guest = connector.connect(WAIT).unwrap();
    assert_eq!(finished.recv_timeout(WAIT).expect("accepted"), Ok(()));
}

#[test]
fn nfr3_a_watcher_of_the_vm_hears_each_change_and_nothing_while_it_stays() {
    let slot = VmIdSlot::default();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&heard);
    let reader = slot.clone();
    // The watcher may read the slot: it is called outside the slot's lock.
    slot.watch(move || record.lock().unwrap().push(reader.get()));
    thread::sleep(QUIET);
    assert!(
        heard.lock().unwrap().is_empty(),
        "nothing changed, so nothing is heard"
    );

    slot.set(Some(id(1)));
    // The same ID again is no change.
    slot.set(Some(id(1)));
    slot.update(|_| Some(id(2)));
    slot.set(None);
    thread::sleep(QUIET);
    assert_eq!(*heard.lock().unwrap(), vec![Some(id(1)), Some(id(2)), None]);
}
