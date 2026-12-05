//! The helpers the followers of the user's Android share.

use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::follower::{spawn, Log, NoStarts, Reconnect, ServiceStarts};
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

#[test]
fn nfr3_a_stop_ends_the_wait_for_the_service_at_once() {
    let stop = Stop::new();
    let stopping = stop.clone();
    let stopper = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        stopping.stop();
    });
    let mut starts = NoStarts;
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
