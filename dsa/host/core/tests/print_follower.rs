//! The follower that prints the documents of the user's Android: it waits for jobs with no
//! timer, and a job that finishes is reported at once, over the local API's in-memory pair.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::host_api_conformance::{
    sample_print_request, FakeAndroid, FakeAndroids, RunningService,
};
use dsa_host_core::print::{PrintEvent, PrintOutcome};
use dsa_host_core::print_follower::{
    follow_print_jobs, PrintConnect, PrintFollowing, PrintLog, PrintRegions, PrintRun,
};
use dsa_transport::{local, Closer, Connection, Connector, FrameSender, Stop, TransportError};

const WAIT: Duration = Duration::from_secs(10);

/// How long a check leaves the follower alone. The loop this replaces read its stream every
/// 100 ms, so a timer would show within it.
const QUIET: Duration = Duration::from_millis(600);

const FOLLOWING: PrintFollowing = PrintFollowing {
    build: "print follower test",
    answer: Duration::from_secs(5),
    thread_name: "print-follower-test",
};

/// A connection that counts each wait for a frame.
struct Counted {
    inner: Box<dyn Connection>,
    waits: Arc<AtomicUsize>,
}

impl Connection for Counted {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        self.inner.send(frame)
    }
    fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
        self.waits.fetch_add(1, Ordering::SeqCst);
        self.inner.recv(timeout)
    }
    fn close(&mut self) {
        self.inner.close()
    }
    fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
        self.inner.try_clone_sender()
    }
    fn closer(&self) -> Result<Closer, TransportError> {
        self.inner.closer()
    }
}

/// A connector whose connections count their waits.
struct Counting {
    inner: Box<dyn Connector>,
    waits: Arc<AtomicUsize>,
}

impl Connector for Counting {
    fn connect(&mut self, timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        let inner = self.inner.connect(timeout)?;
        Ok(Box::new(Counted {
            inner,
            waits: Arc::clone(&self.waits),
        }))
    }
}

fn the_android(androids: &FakeAndroids) -> Arc<FakeAndroid> {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(android) = androids.androids.lock().unwrap().values().next().cloned() {
            return android;
        }
        assert!(
            Instant::now() < deadline,
            "the print jobs were never watched"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn fr26_the_print_follower_does_not_wake_while_no_job_comes() {
    let (listener, connector) = local::pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(Box::new(listener), androids.clone());
    let waits = Arc::new(AtomicUsize::new(0));
    let stop = Stop::new();
    let printed = Arc::new(AtomicUsize::new(0));
    let following = {
        let (stop, waits, printed) = (stop.clone(), Arc::clone(&waits), Arc::clone(&printed));
        thread::spawn(move || {
            let connect: PrintConnect = Arc::new(Mutex::new(Box::new(Counting {
                inner: Box::new(connector),
                waits,
            })));
            let run: PrintRun = Arc::new(move |_| {
                printed.fetch_add(1, Ordering::SeqCst);
                PrintOutcome::Printed
            });
            let log: PrintLog = Arc::new(|_: &str| {});
            follow_print_jobs(
                connect,
                &mut dsa_host_core::follower::NoStarts,
                &FOLLOWING,
                &run,
                &stop,
                &log,
                PrintRegions::none(),
            );
        })
    };
    let android = the_android(&androids);

    // Watching, with nothing to print: the follower waits once and is not woken.
    thread::sleep(QUIET);
    let idle = waits.load(Ordering::SeqCst);
    thread::sleep(QUIET);
    assert_eq!(
        waits.load(Ordering::SeqCst),
        idle,
        "the print follower read its stream while no job came"
    );

    // A job is printed, and what became of it reaches Android without waiting for a timer.
    let job = sample_print_request(7);
    let deadline = Instant::now() + WAIT;
    while !android.print(PrintEvent::Job(job.clone())) {
        assert!(Instant::now() < deadline, "nobody took the print job");
        thread::sleep(Duration::from_millis(10));
    }
    let deadline = Instant::now() + WAIT;
    while android.print_results.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "no outcome reached Android");
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        android.print_results.lock().unwrap()[0],
        (7, PrintOutcome::Printed)
    );
    assert_eq!(printed.load(Ordering::SeqCst), 1);

    // The stop ends the follower at once, though it waits with no time limit.
    stop.stop();
    following.join().unwrap();
}
