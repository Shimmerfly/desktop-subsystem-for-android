//! The guest channel daemon against a host that runs the real handshake, over the
//! in-memory transport.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use dsa_guest_channeld::{
    connect, pump, run, ChannelError, ChannelEvent, Credentials, RetryPolicy,
};
use dsa_protocol::auth::BootSecret;
use dsa_protocol::control::{RejectReason, Role};
use dsa_protocol::handshake::{host_accept, local_hello};
use dsa_transport::memory::{self, MemoryConnector, MemoryListener};
use dsa_transport::{Closer, Connection, Connector, FrameSender, Listener, Stop, TransportError};

const WAIT: Duration = Duration::from_secs(10);

fn fast() -> RetryPolicy {
    RetryPolicy {
        first_delay: Duration::from_millis(5),
        max_delay: Duration::from_millis(20),
        attempt_timeout: WAIT,
    }
}

/// The secret the host gave this boot.
fn secret() -> BootSecret {
    BootSecret::from_bytes([0x11; 32])
}

fn credentials(hello: dsa_protocol::control::Hello) -> Credentials {
    Credentials {
        hello,
        secret: secret(),
    }
}

fn guest_hello() -> dsa_protocol::control::Hello {
    local_hello(Role::Guest, "dsa-channeld test")
}

/// Accepts one connection and runs the host side of the handshake on it.
fn host_accepts(listener: &mut MemoryListener) -> Box<dyn Connection> {
    let mut connection = listener.accept(Some(WAIT)).expect("the daemon connects");
    host_accept(
        connection.as_mut(),
        &local_hello(Role::Host, "dsa-hostd test"),
        &secret(),
        WAIT,
    )
    .expect("accepted");
    connection
}

/// A connector that fails a given number of times before connecting, as a host that is
/// still starting would.
struct FlakyConnector {
    inner: MemoryConnector,
    failures_left: Arc<AtomicU32>,
    attempts: Arc<AtomicU32>,
}

impl Connector for FlakyConnector {
    fn connect(&mut self, timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        self.attempts.fetch_add(1, Ordering::Relaxed);
        if self.failures_left.load(Ordering::Relaxed) > 0 {
            self.failures_left.fetch_sub(1, Ordering::Relaxed);
            return Err(TransportError::Io {
                kind: std::io::ErrorKind::ConnectionRefused,
                message: "no listener yet".into(),
            });
        }
        self.inner.connect(timeout)
    }
}

#[test]
fn fr2_the_daemon_connects_once_the_host_listens() {
    let (mut listener, connector) = memory::pair();
    let attempts = Arc::new(AtomicU32::new(0));
    let mut flaky = FlakyConnector {
        inner: connector,
        failures_left: Arc::new(AtomicU32::new(3)),
        attempts: Arc::clone(&attempts),
    };
    let host = thread::spawn(move || host_accepts(&mut listener));
    let stop = Stop::new();
    let (_connection, host_hello) =
        connect(&mut flaky, &credentials(guest_hello()), fast(), &stop).expect("connects");
    assert_eq!(host_hello.build, "dsa-hostd test");
    assert_eq!(
        attempts.load(Ordering::Relaxed),
        4,
        "three refused attempts, then one that worked"
    );
    host.join().unwrap();
}

#[test]
fn fr2_a_refusing_host_is_not_retried() {
    let (mut listener, mut connector) = memory::pair();
    let host = thread::spawn(move || {
        let mut connection = listener.accept(Some(WAIT)).unwrap();
        let host = local_hello(Role::Host, "dsa-hostd test");
        let _ = host_accept(connection.as_mut(), &host, &secret(), WAIT);
        // A second attempt would show up here.
        listener.accept(Some(Duration::from_millis(200))).is_ok()
    });
    let mut stale = guest_hello();
    stale.schema_hash = vec![0x11; 32];
    let stop = Stop::new();
    match connect(&mut connector, &credentials(stale.clone()), fast(), &stop) {
        Err(ChannelError::Refused { reason, detail }) => {
            assert_eq!(reason, RejectReason::SchemaHashMismatch);
            assert!(detail.contains("different protocol definition"), "{detail}");
        }
        Err(other) => panic!("expected a refusal, got {other:?}"),
        Ok(_) => panic!("expected a refusal, got a connection"),
    }
    assert!(
        !host.join().unwrap(),
        "the daemon must not try again after a refusal"
    );
}

#[test]
fn fr2_stopping_ends_the_retries() {
    let (listener, connector) = memory::pair();
    drop(listener);
    let mut flaky = FlakyConnector {
        inner: connector,
        failures_left: Arc::new(AtomicU32::new(u32::MAX)),
        attempts: Arc::new(AtomicU32::new(0)),
    };
    let stop = Stop::new();
    let stopper = {
        let stop = stop.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            stop.stop();
        })
    };
    assert_eq!(
        connect(&mut flaky, &credentials(guest_hello()), fast(), &stop).err(),
        Some(ChannelError::Stopped)
    );
    stopper.join().unwrap();
}

#[test]
fn fr2_frames_flow_both_ways_and_a_lost_channel_is_reconnected() {
    let (mut listener, mut connector) = memory::pair();
    let (to_guest_tx, to_guest_rx) = mpsc::channel();
    let (from_guest_tx, from_guest_rx) = dsa_guest_channeld::to_host::channel();
    let (events_tx, events_rx) = mpsc::channel();
    let stop = Stop::new();
    let daemon = {
        let stop = stop.clone();
        thread::spawn(move || {
            run(
                &mut connector,
                &credentials(guest_hello()),
                fast(),
                &to_guest_tx,
                &from_guest_rx,
                &events_tx,
                &stop,
            )
        })
    };

    // First connection: frames both ways, then the host side drops it.
    let mut first = host_accepts(&mut listener);
    assert_eq!(
        events_rx.recv_timeout(WAIT).unwrap(),
        ChannelEvent::Connected {
            host_build: "dsa-hostd test".into()
        }
    );
    first.send(b"to the guest").unwrap();
    assert_eq!(to_guest_rx.recv_timeout(WAIT).unwrap(), b"to the guest");
    from_guest_tx.send(b"to the host".to_vec()).unwrap();
    assert_eq!(first.recv(Some(WAIT)).unwrap(), b"to the host");
    drop(first);
    assert!(matches!(
        events_rx.recv_timeout(WAIT).unwrap(),
        ChannelEvent::Lost(_)
    ));

    // The daemon connects again by itself.
    let mut second = host_accepts(&mut listener);
    assert!(matches!(
        events_rx.recv_timeout(WAIT).unwrap(),
        ChannelEvent::Connected { .. }
    ));
    from_guest_tx.send(b"again".to_vec()).unwrap();
    assert_eq!(second.recv(Some(WAIT)).unwrap(), b"again");

    stop.stop();
    assert_eq!(daemon.join().unwrap(), ChannelError::Stopped);
}

/// A connection whose host says nothing until the test lets it, however long the wait asked.
struct SilentHost {
    release: mpsc::Receiver<()>,
    /// What its closer uses to end the wait, as a real connection's closer does.
    ends: mpsc::Sender<()>,
    sent: mpsc::Sender<Vec<u8>>,
}

struct SilentHostSender(mpsc::Sender<Vec<u8>>);

impl FrameSender for SilentHostSender {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        self.0
            .send(frame.to_vec())
            .map_err(|_| TransportError::Closed)
    }
}

impl Connection for SilentHost {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        self.sent
            .send(frame.to_vec())
            .map_err(|_| TransportError::Closed)
    }
    fn recv(&mut self, _timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
        let _ = self.release.recv();
        Err(TransportError::Closed)
    }
    fn close(&mut self) {}
    fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
        Some(Box::new(SilentHostSender(self.sent.clone())))
    }
    fn closer(&self) -> Result<Closer, TransportError> {
        let ends = std::sync::Mutex::new(self.ends.clone());
        Ok(Closer::new(move || {
            let _ = ends.lock().unwrap().send(());
        }))
    }
}

#[test]
fn fr5_a_frame_for_the_host_does_not_wait_for_the_hosts_next_frame() {
    let (release, released) = mpsc::channel();
    let ends = release.clone();
    let (sent_tx, sent) = mpsc::channel();
    let (to_host, from_guest) = dsa_guest_channeld::to_host::channel();
    let (to_guest, _from_host) = mpsc::channel();
    let pumping = thread::spawn(move || {
        let stop = Stop::new();
        let mut host = SilentHost {
            release: released,
            ends,
            sent: sent_tx,
        };
        pump(&mut host, &to_guest, &from_guest, &stop)
    });
    // Let the pump settle into its wait for the host.
    thread::sleep(Duration::from_millis(100));
    to_host.send(vec![1, 2, 3]).unwrap();
    let frame = sent.recv_timeout(Duration::from_secs(2));
    release.send(()).unwrap();
    assert_eq!(frame.expect("the frame goes at once"), vec![1, 2, 3]);
    assert_eq!(pumping.join().unwrap(), TransportError::Closed);
}

#[test]
fn fr5_the_daemon_answers_a_clock_probe_itself_with_the_guests_clock() {
    use dsa_protocol::control::envelope::Body;
    use dsa_protocol::control::{ClockProbe, Envelope};

    let (mut listener, mut connector) = memory::pair();
    let (to_guest_tx, to_guest_rx) = mpsc::channel();
    // Nobody in the guest sends or reads anything: the answer waits on no one.
    let (_from_guest_tx, from_guest_rx) = dsa_guest_channeld::to_host::channel();
    let (events_tx, _events_rx) = mpsc::channel();
    let stop = Stop::new();
    let daemon = {
        let stop = stop.clone();
        thread::spawn(move || {
            run(
                &mut connector,
                &credentials(guest_hello()),
                fast(),
                &to_guest_tx,
                &from_guest_rx,
                &events_tx,
                &stop,
            )
        })
    };
    let mut host = host_accepts(&mut listener);
    let before = dsa_guest_channeld::guest_monotonic();
    host.send(&dsa_protocol::encode(&Envelope {
        body: Some(Body::ClockProbe(ClockProbe {
            host_sent_ns: 1_234_567,
        })),
    }))
    .unwrap();
    let answer = dsa_protocol::decode(&host.recv(Some(WAIT)).unwrap()).unwrap();
    let after = dsa_guest_channeld::guest_monotonic();
    let Some(Body::ClockAnswer(answer)) = answer.body else {
        panic!("the daemon did not answer the probe: {answer:?}");
    };
    assert_eq!(answer.host_sent_ns, 1_234_567);
    assert!(answer.guest_mono_ns >= before.as_nanos() as u64);
    assert!(answer.guest_mono_ns <= after.as_nanos() as u64);
    // The probe is the daemon's own; the guest's clients never see it.
    assert!(to_guest_rx
        .recv_timeout(Duration::from_millis(200))
        .is_err());

    stop.stop();
    assert_eq!(daemon.join().unwrap(), ChannelError::Stopped);
}

#[test]
fn fr5_only_a_clock_probe_gets_an_answer() {
    let frame = dsa_protocol::encode(&dsa_protocol::control::Envelope {
        body: Some(dsa_protocol::control::envelope::Body::ScreenState(
            dsa_protocol::control::ScreenState { on: true },
        )),
    });
    assert_eq!(
        dsa_guest_channeld::clock_answer(&frame, Duration::from_secs(1)),
        None
    );
    assert_eq!(
        dsa_guest_channeld::clock_answer(b"not a message", Duration::from_secs(1)),
        None
    );
}

#[test]
fn fr10_the_daemon_writes_the_guests_data_and_answers_before_the_host_sleeps() {
    use dsa_protocol::control::{envelope::Body, Envelope, GuestSleepReady, HostSleep};
    let frame = |asleep: bool, ms: u64| {
        dsa_protocol::encode(&Envelope {
            body: Some(Body::HostSleep(HostSleep {
                asleep,
                host_unix_time_ms: ms,
            })),
        })
    };
    let written = AtomicBool::new(false);
    let answer = dsa_guest_channeld::sleep_answer(&frame(true, 0), || {
        written.store(true, Ordering::Relaxed)
    })
    .expect("an answer to the host");
    assert!(written.load(Ordering::Relaxed), "the data is written first");
    assert_eq!(
        dsa_protocol::decode(&answer).unwrap().body,
        Some(Body::GuestSleepReady(GuestSleepReady {}))
    );
    // The word that the host woke, with its clock, goes on to the agent.
    let woke = AtomicBool::new(false);
    assert_eq!(
        dsa_guest_channeld::sleep_answer(&frame(false, 1_700_000_000_000), || {
            woke.store(true, Ordering::Relaxed)
        }),
        None
    );
    assert!(!woke.load(Ordering::Relaxed));
    assert_eq!(
        dsa_guest_channeld::sleep_answer(b"not a message", || {}),
        None
    );
}

/// Runs the pump over `near` on a thread of its own, with frames for the host on a channel
/// the test keeps.
fn pump_in_background(
    mut near: memory::MemoryConnection,
    stop: Stop,
) -> (
    mpsc::Receiver<TransportError>,
    dsa_guest_channeld::to_host::ToHost,
) {
    let (to_host, from_guest) = dsa_guest_channeld::to_host::channel();
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let (to_guest, _from_host) = mpsc::channel();
        let _ = done.send(pump(&mut near, &to_guest, &from_guest, &stop));
    });
    (finished, to_host)
}

/// With nothing to carry, the pump's threads sleep: the one waiting for the host is not woken
/// once, and the stop ends both at once.
#[test]
fn nfr3_an_idle_pump_waits_without_waking_and_a_stop_ends_it() {
    let (near, _far) = memory::connection_pair();
    let wakeups = near.wakeups();
    let stop = Stop::new();
    let (finished, _to_host) = pump_in_background(near, stop.clone());
    thread::sleep(Duration::from_millis(300));
    assert_eq!(wakeups.count(), 0, "the idle pump was woken");
    assert!(finished.try_recv().is_err(), "the pump ended on its own");
    stop.stop();
    assert_eq!(
        finished
            .recv_timeout(WAIT)
            .expect("the stop ended the pump"),
        TransportError::Closed
    );
}

/// A lost connection ends the pump at once: the thread waiting for the guest's next frame is
/// woken by the one that saw the connection go, not by a timer.
#[test]
fn pr1_a_lost_connection_ends_the_pump_at_once() {
    let (near, far) = memory::connection_pair();
    let (finished, _to_host) = pump_in_background(near, Stop::new());
    thread::sleep(Duration::from_millis(100));
    drop(far);
    assert_eq!(
        finished.recv_timeout(WAIT).expect("the pump ended"),
        TransportError::Closed
    );
}

/// Frames handed over while no connection is up wait in the channel and go to the next one.
#[test]
fn pr1_a_frame_handed_over_between_connections_goes_to_the_next() {
    let (near, far) = memory::connection_pair();
    let (to_host, from_guest) = dsa_guest_channeld::to_host::channel();
    drop(far);
    let (to_guest, _from_host) = mpsc::channel();
    let mut near = near;
    assert_eq!(
        pump(&mut near, &to_guest, &from_guest, &Stop::new()),
        TransportError::Closed
    );
    to_host.send(b"later".to_vec()).unwrap();
    let (mut next, mut host) = memory::connection_pair();
    let stop = Stop::new();
    let pumping = {
        let stop = stop.clone();
        thread::spawn(move || pump(&mut next, &to_guest, &from_guest, &stop))
    };
    assert_eq!(host.recv(Some(WAIT)).unwrap(), b"later");
    stop.stop();
    assert_eq!(pumping.join().unwrap(), TransportError::Closed);
}
