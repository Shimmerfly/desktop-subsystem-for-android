//! The helpers the followers of the user's Android share.

use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::follower::{reach_until, spawn, Log, NoStarts, Reconnect, ServiceStarts};
use dsa_transport::Stop;

/// Records what a follower asks of its starts; each `wait` returns when the test sends, or
/// once the test lets go of its end.
struct Recorded {
    calls: Arc<Mutex<Vec<&'static str>>>,
    started: mpsc::Receiver<()>,
}

impl ServiceStarts for Recorded {
    fn arm(&mut self) {
        self.calls.lock().unwrap().push("arm");
    }
    fn wait(&mut self, _stop: &Stop) {
        self.calls.lock().unwrap().push("wait");
        let _ = self.started.recv();
    }
}

#[test]
fn nfr3_a_follower_tries_at_once_and_after_a_failure_only_when_the_service_starts() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (start, started) = mpsc::channel();
    let mut starts = Recorded {
        calls: Arc::clone(&calls),
        started,
    };
    let stop = Stop::new();
    let mut reach = Reconnect::new(&mut starts);
    // The first try comes at once, armed first.
    assert!(reach.next(&stop));
    assert_eq!(*calls.lock().unwrap(), ["arm"]);
    // It failed: the next one waits for a start.
    start.send(()).unwrap();
    assert!(reach.next(&stop));
    assert_eq!(*calls.lock().unwrap(), ["arm", "wait", "arm"]);
}

#[test]
fn nfr3_a_follower_whose_connection_ended_tries_again_at_once() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (_start, started) = mpsc::channel();
    let mut starts = Recorded {
        calls: Arc::clone(&calls),
        started,
    };
    let stop = Stop::new();
    let mut reach = Reconnect::new(&mut starts);
    assert!(reach.next(&stop));
    reach.ended();
    // No start is sent: a wait here would hang the test.
    assert!(reach.next(&stop));
    assert_eq!(*calls.lock().unwrap(), ["arm", "arm"]);
}

/// [`NoStarts`], which says when its wait for a start begins.
struct SaysWhenWaiting(mpsc::Sender<()>);

impl ServiceStarts for SaysWhenWaiting {
    fn arm(&mut self) {
        NoStarts.arm();
    }
    fn wait(&mut self, stop: &Stop) {
        let _ = self.0.send(());
        NoStarts.wait(stop);
    }
}

#[test]
fn nfr3_a_stop_ends_the_wait_for_the_service_at_once() {
    let stop = Stop::new();
    let stopping = stop.clone();
    let (waiting, began) = mpsc::channel();
    // The stop comes as the wait for a start begins.
    let stopper = thread::spawn(move || {
        let _ = began.recv();
        stopping.stop();
    });
    let mut starts = SaysWhenWaiting(waiting);
    let mut reach = Reconnect::new(&mut starts);
    assert!(reach.next(&stop));
    let started = Instant::now();
    // The try failed; nothing will start the service, so only the stop ends the wait.
    assert!(!reach.next(&stop));
    let waited = started.elapsed();
    stopper.join().unwrap();
    assert!(
        waited < Duration::from_millis(1000),
        "the wait went on {waited:?} after the stop"
    );
}

#[test]
fn nfr3_a_stopped_follower_tries_nothing() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (_start, started) = mpsc::channel();
    let mut starts = Recorded {
        calls: Arc::clone(&calls),
        started,
    };
    let stop = Stop::new();
    stop.stop();
    let mut reach = Reconnect::new(&mut starts);
    assert!(!reach.next(&stop));
    assert!(calls.lock().unwrap().is_empty());
}

#[test]
fn d9_a_spawned_thread_runs_its_work() {
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&lines);
    let log: Log = Arc::new(move |line: &str| sink.lock().unwrap().push(line.to_string()));
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    let handle = spawn("test-follower", &log, move || {
        flag.store(true, std::sync::atomic::Ordering::Relaxed)
    })
    .unwrap();
    handle.join().unwrap();
    assert!(ran.load(std::sync::atomic::Ordering::Relaxed));
    assert!(lines.lock().unwrap().is_empty());
}

/// A service that starts when the test says, told the way a platform tells it: each
/// `wait_until` returns once the test sends, or at its deadline.
struct StartsByHand {
    waits: Arc<Mutex<Vec<Instant>>>,
    started: mpsc::Receiver<()>,
}

impl ServiceStarts for StartsByHand {
    fn arm(&mut self) {}
    fn wait(&mut self, _stop: &Stop) {
        let _ = self.started.recv();
    }
    fn wait_until(&mut self, _stop: &Stop, deadline: Instant) -> bool {
        self.waits.lock().unwrap().push(deadline);
        let left = deadline.saturating_duration_since(Instant::now());
        self.started.recv_timeout(left).is_ok()
    }
}

#[test]
fn nfr3_a_command_tries_the_service_at_once_and_again_only_when_it_starts() {
    let waits = Arc::new(Mutex::new(Vec::new()));
    let (start, started) = mpsc::channel();
    let mut starts = StartsByHand {
        waits: Arc::clone(&waits),
        started,
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut tries = 0;
    start.send(()).unwrap();
    let reached = reach_until(&mut starts, deadline, || {
        tries += 1;
        // The service listens from the second try on.
        (tries == 2).then_some("reached")
    });
    assert_eq!(reached, Some("reached"));
    // One try at once, one after the start: nothing in between, and each wait has the
    // command's deadline and no other.
    assert_eq!(tries, 2);
    assert_eq!(*waits.lock().unwrap(), vec![deadline]);
}

#[test]
fn nfr3_a_command_gives_up_at_its_deadline_and_tries_nothing_meanwhile() {
    let waits = Arc::new(Mutex::new(Vec::new()));
    let (_start, started) = mpsc::channel();
    let mut starts = StartsByHand {
        waits: Arc::clone(&waits),
        started,
    };
    let deadline = Instant::now() + Duration::from_millis(300);
    let mut tries = 0;
    let reached: Option<()> = reach_until(&mut starts, deadline, || {
        tries += 1;
        None
    });
    assert_eq!(reached, None);
    assert!(Instant::now() >= deadline);
    // No start came: the one try at once was the only one.
    assert_eq!(tries, 1);
    assert_eq!(waits.lock().unwrap().len(), 1);
}

#[test]
fn nfr3_a_service_nothing_announces_is_waited_for_until_the_deadline_only() {
    let deadline = Instant::now() + Duration::from_millis(200);
    assert!(!NoStarts.wait_until(&Stop::new(), deadline));
    assert!(Instant::now() >= deadline);
}
