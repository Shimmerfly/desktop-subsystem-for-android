//! Stopping Android so that nothing it wrote is lost.
//!
//! A stop leaves the guest to power itself off, as an Android device does: that is what puts
//! what it wrote on its disk and unmounts `/data`. The session asks, and waits for the VM's own
//! end. It asks in the way that loses least first:
//!
//! 1. The control channel's `PowerOff`, which has Android shut down: apps and the system's
//!    services save what they hold, then init unmounts `/data` and powers the VM off. It has the
//!    first [`android_share`] of the time a stop may take.
//! 2. Then `PowerOff` with `at_once`, and the launcher's own request
//!    ([`GuestLauncher::ask_power_off`]): init alone, with no word to apps. This comes at once
//!    when nothing serves the control channel, as in a guest that is still booting.
//!
//! The two are never sent together, as the second would cut the first short. A guest that has
//! done neither when the time is up is ended by force, and the log says so.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use dsa_protocol::control::{self, envelope::Body};
use dsa_transport::{Closer, Connection, FrameSender};

use super::{Command, Shared, Worker, EXIT_POLL};

/// How long what is sent to the guest may hold a stop up. A guest takes a message at once; one
/// that has taken nothing for this long, with everything between it and the host full, hangs,
/// and is stopped without its control channel.
const SEND_LIMIT: Duration = Duration::from_secs(5);

/// [`SEND_LIMIT`], or less for a stop of so little time that it would take most of it.
fn send_limit(stop_timeout: Duration) -> Duration {
    SEND_LIMIT.min(stop_timeout / 3)
}

/// Ends what is sent on a connection unless it is done in time: closes the connection, which
/// ends a send that waits for the guest, in whichever thread it is. Dropping this says that
/// it is done.
pub(super) struct SendLimit {
    _done: Sender<()>,
}

impl SendLimit {
    /// The thread that waits for the time to be up ends with the sending, which takes no time
    /// unless the guest hangs.
    fn new(closer: Closer, limit: Duration) -> SendLimit {
        let (done, sent) = mpsc::channel::<()>();
        let spawned = thread::Builder::new()
            .name("dsa-stop-send-limit".into())
            .spawn(move || {
                if sent.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
                    eprintln!(
                        "lifecycle: Android did not take what it was sent within {:.1} s, so \
                         it is stopped without its control channel",
                        limit.as_secs_f64()
                    );
                    closer.close();
                }
            });
        if let Err(error) = spawned {
            eprintln!("lifecycle: nothing limits what is sent to Android as it stops: {error}");
        }
        SendLimit { _done: done }
    }
}

/// A stop asked for, until the session's thread takes it up.
pub(super) struct StopAsked {
    at: Instant,
    _taken_up: Sender<()>,
}

impl Shared {
    /// A stop is about to be asked of the session's thread. That thread may wait in a send that
    /// the guest does not take, or for another thread's, and would never come to the stop: the
    /// channel of a guest that holds it up for [`SEND_LIMIT`] is closed, which ends the send.
    pub(super) fn stop_asked(self: &Arc<Self>) {
        let (taken_up, waiting) = mpsc::channel::<()>();
        self.stops_asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(StopAsked {
                at: Instant::now(),
                _taken_up: taken_up,
            });
        let shared = Arc::clone(self);
        // The thread ends once the stop is taken up, which takes no time unless something
        // holds the session's thread up.
        let spawned = thread::Builder::new()
            .name("dsa-stop-asked".into())
            .spawn(move || {
                if waiting.recv_timeout(SEND_LIMIT) == Err(RecvTimeoutError::Timeout) {
                    shared.end_send();
                }
            });
        if let Err(error) = spawned {
            eprintln!("lifecycle: nothing looks after the stop that was asked for: {error}");
        }
    }

    /// The session's thread takes up the stops asked for. Returns how long the first waited.
    pub(super) fn stop_taken_up(&self) -> Duration {
        let mut asked = self.stops_asked.lock().unwrap_or_else(|e| e.into_inner());
        let waited = asked.first().map(|stop| stop.at.elapsed());
        asked.clear();
        waited.unwrap_or_default()
    }

    /// Closes the channel if a send on it is under way.
    fn end_send(&self) {
        if !matches!(self.sender.try_lock(), Err(TryLockError::WouldBlock)) {
            return;
        }
        let closer = self
            .channel_closer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(closer) = closer {
            eprintln!(
                "lifecycle: Android takes nothing it is sent and is to stop, so its control \
                 channel is closed"
            );
            closer.close();
        }
    }
}

/// How much of `timeout`, the time a stop may take, Android has to shut itself down before init
/// is asked to end it. Of the default 45 s that is 30: Android gives apps 10 s to take its
/// shutdown broadcast and its activities another 10, and init the services and `/data` 6. init
/// alone needs no more than the 15 left.
pub(super) fn android_share(timeout: Duration) -> Duration {
    timeout * 2 / 3
}

/// How a stop ended, for the log.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The VM ended by itself, and how, as the launcher tells it. Whether Android left `/data`
    /// clean is another matter, which its disk says ([`crate::disk::left_clean`]).
    Ended(String),
    /// It did not within the time.
    TooLate,
    /// Nothing could ask it.
    NotAsked,
}

impl Outcome {
    /// The log's line for a stop that took `after`, having asked `asked`, in order.
    fn describe(&self, after: Duration, asked: &[String]) -> String {
        let after = format!("{:.1} s", after.as_secs_f64());
        let asked = if asked.is_empty() {
            "nothing".to_string()
        } else {
            asked.join("; ")
        };
        match self {
            Outcome::Ended(how) => {
                format!("Android's VM ended by itself after {after}: {how} (asked: {asked})")
            }
            Outcome::TooLate => format!(
                "Android did not power itself off within {after}, so it is ended by force and \
                 what it had not yet written to its disk is lost (asked: {asked})"
            ),
            Outcome::NotAsked => format!(
                "Android could not be asked to power itself off, so after {after} it is ended by \
                 force and what it had not yet written to its disk is lost (asked: {asked})"
            ),
        }
    }
}

/// Does `what` with a connection that is not the running channel, within `limit`. A connection
/// that cannot be closed from outside is not used.
fn limited(
    connection: &mut Box<dyn Connection>,
    limit: Duration,
    what: impl FnOnce(&mut Box<dyn Connection>) -> bool,
) -> bool {
    let Ok(closer) = connection.closer() else {
        return false;
    };
    let _limit = SendLimit::new(closer, limit);
    what(connection)
}

/// The host's message that stops Android.
fn message(at_once: bool) -> Vec<u8> {
    dsa_protocol::encode(&control::Envelope {
        body: Some(Body::PowerOff(control::PowerOff { at_once })),
    })
}

impl Worker {
    /// Limits what is sent on the guest's control channel from now on, for a stop; `None` when
    /// there is no channel.
    pub(super) fn channel_send_limit(&self) -> Option<SendLimit> {
        let channel = self.channel.as_ref()?;
        Some(SendLimit::new(
            channel.closer.clone(),
            send_limit(self.config.stop_timeout),
        ))
    }

    /// Leaves the running guest to power itself off, and waits until its VM has ended or the
    /// time a stop may take is up. Whatever is left of it then is the launcher's to end
    /// ([`super::GuestLauncher::stop`]). `runs` is false for a guest that could not be thawed,
    /// which can do nothing of it. `limit` bounds the wait for the sender, which another
    /// thread may be sending with, and the first message.
    pub(super) fn power_off(&mut self, runs: bool, limit: Option<SendLimit>) {
        // Nothing else is sent to the guest from here on.
        let mut sender = self
            .shared
            .sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if self.launcher.can_power_off() && self.launcher.exited().is_none() {
            // What the stop waited for a send that this thread was in counts too: whoever asked
            // has one time for all of it.
            let waited = self.stop_waited.min(SEND_LIMIT);
            let began = self.launcher.awake_time().saturating_sub(waited);
            let mut asked = Vec::new();
            let outcome = if runs {
                self.ask_and_wait(began, &mut sender, limit, &mut asked)
            } else {
                asked.push("the frozen VM did not resume".to_string());
                Outcome::NotAsked
            };
            let took = self.since(began);
            eprintln!("lifecycle: {}", outcome.describe(took, &asked));
        }
        self.stop_waited = Duration::ZERO;
        drop(sender);
        self.close_channel();
    }

    /// How long ago `then` was on the launcher's clock, in which a stop's time is counted: a
    /// computer that sleeps meanwhile lets the guest do nothing.
    fn since(&self, then: Duration) -> Duration {
        self.launcher.awake_time().saturating_sub(then)
    }

    fn ask_and_wait(
        &mut self,
        began: Duration,
        sender: &mut Option<Box<dyn FrameSender>>,
        limit: Option<SendLimit>,
        asked: &mut Vec<String>,
    ) -> Outcome {
        let deadline = began + self.config.stop_timeout;
        // Until when Android may take over its own shutdown; `None` once init was asked.
        let mut android_until = sender
            .as_mut()
            .is_some_and(|sender| match sender.send(&message(false)) {
                Ok(()) => true,
                Err(error) => {
                    asked.push(format!("Android, which did not hear it ({error})"));
                    false
                }
            })
            .then(|| began + android_share(self.config.stop_timeout));
        drop(limit);
        if android_until.is_some() {
            asked.push("Android to shut down".to_string());
        } else if !self.ask_launcher(deadline, asked) {
            return Outcome::NotAsked;
        }
        let send_time = send_limit(self.config.stop_timeout);
        // A start asked for meanwhile begins once the guest has stopped.
        let mut starts = Vec::new();
        // The daemon that connected while the guest stops, held so it is not told to try again.
        let mut late: Option<Box<dyn Connection>> = None;
        let mut look = true;
        let outcome = loop {
            if std::mem::take(&mut look) {
                if let Some(how) = self.launcher.exited() {
                    break Outcome::Ended(how);
                }
            }
            let now = self.launcher.awake_time();
            if now >= deadline {
                break Outcome::TooLate;
            }
            if android_until.is_some_and(|until| now >= until) {
                android_until = None;
                let limit = self.channel_send_limit();
                let first = sender
                    .as_mut()
                    .is_some_and(|sender| sender.send(&message(true)).is_ok());
                drop(limit);
                let again = late.as_mut().is_some_and(|daemon| {
                    limited(daemon, send_time, |daemon| {
                        daemon.send(&message(true)).is_ok()
                    })
                });
                if first || again {
                    asked.push(format!(
                        "init, after {:.1} s",
                        self.since(began).as_secs_f64()
                    ));
                }
                self.ask_launcher(deadline, asked);
                look = true;
                continue;
            }
            let mut wake = android_until.unwrap_or(deadline);
            if !self.exit_notified {
                wake = wake.min(now + EXIT_POLL);
            }
            match self.next_command(Some(Instant::now() + (wake - now))) {
                Ok(Command::GuestExited) => look = true,
                Ok(Command::Start(reason)) => starts.push(Command::Start(reason)),
                // A start that was asked for since is off again.
                Ok(Command::Stop) => starts.clear(),
                Ok(Command::Shutdown) => {
                    starts.clear();
                    self.shutting_down = true;
                }
                Ok(Command::GuestConnected(mut connection)) => {
                    let at_once = android_until.is_none();
                    let told = limited(&mut connection, send_time, |connection| {
                        self.secret.as_ref().is_some_and(|secret| {
                            self.handshake.accept(connection.as_mut(), secret).is_ok()
                        }) && connection.send(&message(at_once)).is_ok()
                    });
                    if told {
                        asked.push(format!(
                            "its control daemon, which connected after {:.1} s",
                            self.since(began).as_secs_f64()
                        ));
                        late = Some(connection);
                    } else {
                        connection.close();
                    }
                }
                // The guest goes on sending until its processes end; none of it is for anyone.
                Ok(Command::Frame(generation, _)) => {
                    if generation == self.channel_generation {
                        if let Some(channel) = &self.channel {
                            let _ = channel.took.send(());
                        }
                    }
                }
                Ok(command) => self.handle_not_running(command),
                Err(RecvTimeoutError::Timeout) => look = !self.exit_notified,
                Err(RecvTimeoutError::Disconnected) => break Outcome::TooLate,
            }
        };
        if let Some(mut connection) = late {
            connection.close();
        }
        self.deferred.extend(starts);
        outcome
    }

    /// Asks the VM itself to power off. Returns whether it was asked.
    fn ask_launcher(&mut self, deadline: Duration, asked: &mut Vec<String>) -> bool {
        let left = deadline.saturating_sub(self.launcher.awake_time());
        match self.launcher.ask_power_off(left) {
            Ok(()) => {
                asked.push("the VM to power off".to_string());
                true
            }
            Err(why) => {
                asked.push(format!("the VM to power off, which failed ({why})"));
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr2_the_log_says_how_a_stop_ended_how_long_it_took_and_what_was_asked() {
        let asked = [
            "Android to shut down".to_string(),
            "the VM to power off".into(),
        ];
        let ended = Outcome::Ended("the guest powered off".into());
        assert_eq!(
            ended.describe(Duration::from_millis(4210), &asked[..1]),
            "Android's VM ended by itself after 4.2 s: the guest powered off (asked: Android to \
             shut down)"
        );
        let forced = Outcome::TooLate.describe(Duration::from_secs(45), &asked);
        assert!(forced.contains("within 45.0 s"), "{forced}");
        assert!(forced.contains("by force"), "{forced}");
        assert!(
            forced.contains("(asked: Android to shut down; the VM to power off)"),
            "{forced}"
        );
        let mute = Outcome::NotAsked.describe(Duration::ZERO, &[]);
        assert!(mute.contains("by force"), "{mute}");
        assert!(mute.contains("(asked: nothing)"), "{mute}");
    }

    #[test]
    fn fr2_android_has_most_of_the_time_and_init_alone_the_rest() {
        assert_eq!(
            android_share(Duration::from_secs(45)),
            Duration::from_secs(30)
        );
    }
}
