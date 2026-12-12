//! The ports the host serves wait for the guest with no timer: a port with nobody connecting
//! is not woken at all, and the stop ends it at once.
//!
//! The in-memory listener counts every time its waiting thread was woken without a
//! connection. A loop that woke on a timer to look at a stop flag shows here as wakeups
//! during the quiet period, and an accept that could not be ended from outside shows as a
//! thread that does not return after the stop.

use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use dsa_host_core::camera::{self, Camera, CameraStream, CameraWatch, Cameras, Frame, Mode};
use dsa_host_core::host_api::HostApiService;
use dsa_host_core::host_api_conformance::FakeAndroids;
use dsa_transport::{local, memory, Listener, Stop};

/// How long each check leaves the port alone. Every loop this replaces woke at least every
/// 250 ms, so a timer would show within it.
const QUIET: Duration = Duration::from_millis(600);

/// How long a stopped port may take to return before the test calls it stuck.
const WAIT: Duration = Duration::from_secs(10);

/// Cameras that are never asked for anything: no guest connects in these tests.
struct NoCameras;

impl Cameras for NoCameras {
    fn list(&self) -> Vec<Camera> {
        Vec::new()
    }
    fn watch(&self, _: Box<dyn Fn() + Send + Sync>) -> Result<CameraWatch, String> {
        Ok(Box::new(()))
    }
    fn open(&self, _: &str, _: Mode, _: u32) -> Result<Box<dyn CameraStream>, String> {
        Err("no cameras in this test".into())
    }
    fn encode_jpeg(&self, _: &Frame, _: u8) -> Result<Vec<u8>, String> {
        Err("no cameras in this test".into())
    }
}

/// Runs `serve` on a thread, checks that its listener is not woken while nobody connects,
/// then stops it and checks that it returns at once.
fn idle_then_stopped(wakeups: memory::Wakeups, stop: &Stop, serve: impl FnOnce() + Send + 'static) {
    let (done, finished) = mpsc::channel();
    let server = thread::spawn(move || {
        serve();
        let _ = done.send(());
    });
    thread::sleep(QUIET);
    assert_eq!(
        wakeups.count(),
        0,
        "the idle port's thread woke while nobody connected"
    );
    assert!(
        finished.try_recv().is_err(),
        "the port ended before the stop"
    );
    stop.stop();
    finished
        .recv_timeout(WAIT)
        .expect("the stop did not end the port's wait");
    server.join().expect("the port's thread");
}

#[test]
fn nfr3_an_idle_camera_port_waits_without_waking() {
    let (listener, _connector) = memory::pair();
    let wakeups = listener.wakeups();
    let stop = Stop::new();
    let served = stop.clone();
    idle_then_stopped(wakeups, &stop, move || {
        let listener: Box<dyn Listener> = Box::new(listener);
        camera::serve(
            listener,
            Arc::new(NoCameras),
            "dsa-host test".into(),
            served,
            Arc::new(|_: &str| {}),
        )
    });
}

#[test]
fn nfr3_an_idle_local_api_waits_without_waking() {
    let (listener, _connector) = local::pair();
    let wakeups = listener.wakeups();
    let stop = Stop::new();
    let served = stop.clone();
    let service = Arc::new(HostApiService::new(
        Arc::new(FakeAndroids::default()),
        "dsa-host test",
    ));
    idle_then_stopped(wakeups, &stop, move || {
        service
            .serve(Box::new(listener), served)
            .expect("the stop ends the local API without an error");
    });
}
