//! The time the computer was awake, for what a guest has a time to do: while the computer
//! sleeps, the guest does nothing.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

static CLOCK: OnceLock<fn() -> Duration> = OnceLock::new();

/// Has [`now`] read `clock`, on a platform where [`Instant`] runs on while the computer sleeps.
/// It is called before anything asks for the time; a later call does nothing.
pub fn use_clock(clock: fn() -> Duration) {
    let _ = CLOCK.set(clock);
}

/// The time on a clock that stands still while the computer sleeps. It says nothing but how
/// long after another such time it is.
pub fn now() -> Duration {
    static FIRST: OnceLock<Instant> = OnceLock::new();
    match CLOCK.get() {
        Some(clock) => clock(),
        None => FIRST.get_or_init(Instant::now).elapsed(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr2_the_clock_goes_on_while_the_computer_is_awake() {
        let before = now();
        std::thread::sleep(Duration::from_millis(20));
        let passed = now() - before;
        assert!(passed >= Duration::from_millis(10), "{passed:?}");
    }
}
