//! The stop signal: it ends every closer registered with it, at once.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dsa_transport::{Closer, Stop};

fn counting() -> (Closer, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    (
        Closer::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }),
        count,
    )
}

#[test]
fn nfr3_a_stop_uses_every_registered_closer_once() {
    let stop = Stop::new();
    let (first, first_count) = counting();
    let (second, second_count) = counting();
    let _a = stop.close_on_stop(first);
    let _b = stop.close_on_stop(second);
    assert!(!stop.is_stopped());
    stop.stop();
    stop.stop();
    assert!(stop.is_stopped());
    assert_eq!(first_count.load(Ordering::SeqCst), 1);
    assert_eq!(second_count.load(Ordering::SeqCst), 1);
}

#[test]
fn nfr3_a_closer_registered_after_the_stop_is_used_at_once() {
    let stop = Stop::new();
    stop.stop();
    let (closer, count) = counting();
    let _registered = stop.close_on_stop(closer);
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn nfr3_a_dropped_registration_is_not_used() {
    let stop = Stop::new();
    let (closer, count) = counting();
    drop(stop.close_on_stop(closer));
    stop.stop();
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

/// A pause before trying again ends the moment the stop comes, not when the pause is over.
#[test]
fn nfr3_a_pause_ends_when_the_stop_comes() {
    let stop = Stop::new();
    let other = stop.clone();
    let started = Instant::now();
    let stopper = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        other.stop();
    });
    assert!(stop.wait_timeout(Duration::from_secs(60)));
    assert!(started.elapsed() < Duration::from_secs(30));
    stopper.join().unwrap();
    assert!(!Stop::new().wait_timeout(Duration::from_millis(10)));
}
