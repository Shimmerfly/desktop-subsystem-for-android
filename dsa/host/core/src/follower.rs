//! What the programs that follow the user's Android for a host share: the log line, the wait
//! before trying again that the stop ends at once, the connection that runs both ways with
//! no timer, and the thread that reports when it cannot start.

use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use dsa_transport::{Closer, Stop};

use crate::queue::Bell;

/// Where a follower writes the lines it reports.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// Waits `time` before a follower tries the service again, or less when `stop` comes: the
/// stop ends it at once. There is no event for a port that opens, so a follower that lost the
/// service tries again after a pause.
pub fn wait(stop: &Stop, time: Duration) {
    stop.wait_timeout(time);
}

/// Runs one connection of a follower both ways until it ends.
///
/// `inbound` waits on the connection with no time limit (a stream's `next` with
/// [`crate::host_api::UNTIL_CLOSED`]) and handles what came; it returns false once the
/// connection ended. `outbound` runs on a thread of its own, once at the start and again each
/// time `bell` rings: it sends what the host has for the service, and returns false once the
/// connection is over on its side, which ends the wait on the connection through `closer`.
/// The connection ending closes the bell, which ends that thread; `stop` ends both at once.
/// Nothing wakes either thread on a timer.
pub fn both_ways(
    stop: &Stop,
    closer: Closer,
    bell: Bell,
    outbound: impl FnMut() -> bool + Send,
    mut inbound: impl FnMut() -> bool,
) {
    let _closing = stop.close_on_stop(closer.clone());
    let _ringing = stop.close_on_stop(bell.closer());
    thread::scope(|scope| {
        let ringing = bell.clone();
        let mut outbound = outbound;
        let spawned = thread::Builder::new()
            .name("dsa-follower-out".into())
            .spawn_scoped(scope, move || {
                let mut seen = 0;
                while outbound() {
                    if !ringing.wait(&mut seen) {
                        return;
                    }
                }
                closer.close();
            });
        if spawned.is_err() {
            // Without the sending thread the connection carries nothing to the service.
            return;
        }
        while inbound() {}
        bell.close();
    });
}

/// Runs one watch of a follower whose own work finishes on other threads (a print dialog, a
/// passkey prompt) until the watch ends or `stop`.
///
/// A thread of the watch's own waits in `next` with no time limit and passes on each event;
/// this thread sleeps on `bell` until an event comes or the follower's other work rings it,
/// and then calls `each` with every event that came (and once with `None`, for the other
/// work). `closer` ends the wait in `next`. Returns why the watch ended, or `None` on the stop.
/// Nothing wakes either thread on a timer.
pub fn watch_until_ended<E: Send>(
    stop: &Stop,
    bell: &Bell,
    closer: Closer,
    mut next: impl FnMut() -> Result<Option<E>, String> + Send,
    mut each: impl FnMut(Option<E>),
) -> Option<String> {
    let (events, came) = crate::queue::channel::<Result<E, String>>();
    came.ring(bell);
    let _closing = stop.close_on_stop(closer.clone());
    thread::scope(|scope| {
        let reading = thread::Builder::new()
            .name("dsa-follower-in".into())
            .spawn_scoped(scope, move || loop {
                match next() {
                    Ok(None) => {}
                    Ok(Some(event)) => {
                        if events.send(Ok(event)).is_err() {
                            return;
                        }
                    }
                    Err(why) => {
                        let _ = events.send(Err(why));
                        return;
                    }
                }
            });
        if let Err(why) = reading {
            return Some(format!("the watch's reader did not start: {why}"));
        }
        let mut seen = 0;
        let ended = 'watching: loop {
            each(None);
            for item in came.try_iter() {
                match item {
                    Ok(event) => each(Some(event)),
                    Err(why) => break 'watching Some(why),
                }
            }
            if stop.is_stopped() || !bell.wait(&mut seen) {
                break None;
            }
        };
        // The reader ends with the connection.
        closer.close();
        if stop.is_stopped() {
            None
        } else {
            ended
        }
    })
}

/// Runs `run` on a thread named `name`. A thread that cannot start is logged, and `None`
/// says so.
pub fn spawn(name: &str, log: &Log, run: impl FnOnce() + Send + 'static) -> Option<JoinHandle<()>> {
    match thread::Builder::new().name(name.into()).spawn(run) {
        Ok(handle) => Some(handle),
        Err(error) => {
            log(&format!("could not start {name}: {error}"));
            None
        }
    }
}
