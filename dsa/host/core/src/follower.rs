//! What the programs that follow the user's Android for a host share: the log line, the wait
//! before trying again that the stop ends at once, the connection that runs both ways with
//! no timer, and the thread that reports when it cannot start.

use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use dsa_transport::{Closer, Stop};

use crate::host_api::{HostApiClient, StatusNews, UNTIL_CLOSED};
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

/// Follows the caller's Android through a watch of its status
/// ([`crate::host_api::HostApiClient::watch_status`]) until `stop` comes.
///
/// `connect` opens a connection to the service. `news` gets everything the watch says: the
/// state as it is when each watch begins, then each change, and each save of settings.
/// `lost` gets why the service could not be reached, or why a watch ended; until the next
/// watch begins nothing is known of the state. Between watches the follower waits `retry`,
/// which the stop ends at once, since there is no event for a service that comes back.
/// Otherwise it waits on the watch with no time limit: nothing wakes it but what the service
/// says, and the stop ends that wait too.
pub fn follow_status(
    stop: &Stop,
    retry: Duration,
    mut connect: impl FnMut() -> Result<HostApiClient, String>,
    mut news: impl FnMut(StatusNews),
    mut lost: impl FnMut(&str),
) {
    while !stop.is_stopped() {
        let watched = connect().and_then(|client| {
            client
                .watch_status()
                .map_err(|error| format!("the status cannot be watched: {error}"))
        });
        let mut stream = match watched {
            Ok(stream) => stream,
            Err(why) => {
                lost(&why);
                wait(stop, retry);
                continue;
            }
        };
        // Every transport gives a closer; one that did not would hold the stop until the
        // service closed the watch.
        let _closing = match stream.closer() {
            Ok(closer) => Some(stop.close_on_stop(closer)),
            Err(error) => {
                lost(&format!(
                    "the watch of the status cannot be ended on a stop: {error}"
                ));
                None
            }
        };
        loop {
            match stream.next(UNTIL_CLOSED) {
                Ok(Some(said)) => news(said),
                Ok(None) => {}
                Err(error) => {
                    if !stop.is_stopped() {
                        lost(&format!("the watch of the status ended: {error}"));
                    }
                    break;
                }
            }
        }
        wait(stop, retry);
    }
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
