//! COM across window managers that start and stop in one process. It has a program of its own:
//! in one with other tests, another test's thread would keep COM for this one.

#![cfg(windows)]

use std::thread;
use std::time::Duration;

use dsa_host_windows::compositor::gamepads;
use dsa_transport::{Connection, Connector, Stop, TransportError};

struct NoService;

impl Connector for NoService {
    fn connect(&mut self, _: Duration) -> Result<Box<dyn Connection>, TransportError> {
        Err(TransportError::Closed)
    }
}

#[test]
fn nfr5_the_controllers_are_followed_again_after_the_last_thread_left_com() {
    for _ in 0..3 {
        let stop = Stop::new();
        stop.stop();
        // Its thread is the only one in COM, and is gone before the next one starts.
        thread::spawn(move || gamepads::follow(Box::new(NoService), stop, None))
            .join()
            .expect("the controllers' thread panicked");
    }
}
