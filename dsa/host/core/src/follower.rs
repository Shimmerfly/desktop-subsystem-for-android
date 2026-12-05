//! What the programs that follow the user's Android for a host share: the log line, the one
//! wait for the service to be reachable again, the connection that runs both ways with no
//! timer, and the thread that reports when it cannot start.

use std::sync::Arc;
use std::thread::{self, JoinHandle};

use dsa_transport::{Closer, Stop};

use crate::host_api::{HostApiClient, StatusNews, UNTIL_CLOSED};
use crate::queue::Bell;

/// Where a follower writes the lines it reports.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// The one wait of every follower for the service to be reachable again. A follower's loop
/// asks [`next`](Self::next) before each try to reach the service, and says
/// [`ended`](Self::ended) after a connection that was made and has ended.
///
/// The first try comes at once, and so does the try after a connection that ended: the
/// service may still be listening. After a try that could not reach the service, the next one
/// comes only once `starts` says the service has begun listening, so a service that is away
/// wakes no follower. The stop ends the wait at once. Nothing in it waits on a timer.
pub struct Reconnect<'a> {
    starts: &'a mut dyn ServiceStarts,
    try_now: bool,
}

impl<'a> Reconnect<'a> {
    pub fn new(starts: &'a mut dyn ServiceStarts) -> Reconnect<'a> {
        Reconnect {
            starts,
            try_now: true,
        }
    }

    /// Waits until the next try may reach the service, and arms `starts` for it. False once
    /// `stop` has come: the follower ends then.
    pub fn next(&mut self, stop: &Stop) -> bool {
        if stop.is_stopped() {
            return false;
        }
        if !self.try_now {
            self.starts.wait(stop);
            if stop.is_stopped() {
                return false;
            }
        }
        // Until the follower says a connection ended, the try fails.
        self.try_now = false;
        self.starts.arm();
        true
    }

    /// A connection was made and has ended: the next try comes at once.
    pub fn ended(&mut self) {
        self.try_now = true;
    }
}

/// What tells a follower that the service has begun listening on its local API, so that a
/// follower that could not reach it, or whose watch ended, tries again then and not on a
/// timer. Each host gives one for its transport: on Windows the service's start as the
/// Service Control Manager reports it (a client cannot wait for a named pipe that does not
/// exist yet: `WaitNamedPipe` returns at once then), and on Linux and macOS the socket
/// appearing in its folder.
pub trait ServiceStarts: Send {
    /// Called before each try to reach the service, so that a start during the try is not
    /// missed by the [`wait`](Self::wait) after it.
    fn arm(&mut self);
    /// Called after a try failed or a watch ended: returns once the service may have begun
    /// listening since the last [`arm`](Self::arm), or once `stop` comes. A service that was
    /// already listening at the arm, and refused or ended the watch, is waited for until it
    /// starts again.
    fn wait(&mut self, stop: &Stop);
}

/// A [`ServiceStarts`] for a service nothing announces: it waits for the stop. For a test,
/// or a host whose transport has no way to tell a start.
pub struct NoStarts;

impl ServiceStarts for NoStarts {
    fn arm(&mut self) {}
    fn wait(&mut self, stop: &Stop) {
        stop.wait();
    }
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
/// watch begins nothing is known of the state. Between watches the follower waits as
/// [`Reconnect`] says: a watch that ended is tried again at once, and one that could not be
/// made only once `starts` says the service has begun listening. Otherwise it waits on the
/// watch with no time limit: nothing wakes it but what the service says, and the stop ends
/// that wait too. No wait in it has a time limit.
pub fn follow_status(
    stop: &Stop,
    starts: &mut dyn ServiceStarts,
    mut connect: impl FnMut() -> Result<HostApiClient, String>,
    mut news: impl FnMut(StatusNews),
    mut lost: impl FnMut(&str),
) {
    let mut reach = Reconnect::new(starts);
    while reach.next(stop) {
        let watched = connect().and_then(|client| {
            client
                .watch_status()
                .map_err(|error| format!("the status cannot be watched: {error}"))
        });
        let mut stream = match watched {
            Ok(stream) => stream,
            Err(why) => {
                lost(&why);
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
        reach.ended();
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
