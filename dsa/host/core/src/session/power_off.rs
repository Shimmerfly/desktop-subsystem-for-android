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

use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use dsa_protocol::control::{self, envelope::Body};
use dsa_transport::{Connection, FrameSender};

use super::{Command, Worker, EXIT_POLL};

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
    /// The guest powered itself off.
    PoweredOff,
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
            Outcome::PoweredOff => {
                format!("Android powered itself off after {after} (asked: {asked})")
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

/// The host's message that stops Android.
fn message(at_once: bool) -> Vec<u8> {
    dsa_protocol::encode(&control::Envelope {
        body: Some(Body::PowerOff(control::PowerOff { at_once })),
    })
}

impl Worker {
    /// Leaves the running guest to power itself off, and waits until its VM has ended or the
    /// time a stop may take is up. Whatever is left of it then is the launcher's to end
    /// ([`super::GuestLauncher::stop`]). `runs` is false for a guest that could not be thawed,
    /// which can do nothing of it.
    pub(super) fn power_off(&mut self, runs: bool) {
        // Nothing else is sent to the guest from here on.
        let mut sender = self
            .shared
            .sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if self.launcher.can_power_off() && self.launcher.exited().is_none() {
            let began = Instant::now();
            let mut asked = Vec::new();
            let outcome = if runs {
                self.ask_and_wait(began, &mut sender, &mut asked)
            } else {
                asked.push("the frozen VM did not resume".to_string());
                Outcome::NotAsked
            };
            eprintln!("lifecycle: {}", outcome.describe(began.elapsed(), &asked));
        }
        drop(sender);
        self.close_channel();
    }

    fn ask_and_wait(
        &mut self,
        began: Instant,
        sender: &mut Option<Box<dyn FrameSender>>,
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
        if android_until.is_some() {
            asked.push("Android to shut down".to_string());
        } else if !self.ask_launcher(deadline, asked) {
            return Outcome::NotAsked;
        }
        // A start asked for meanwhile begins once the guest has stopped.
        let mut starts = Vec::new();
        // The daemon that connected while the guest stops, held so it is not told to try again.
        let mut late: Option<Box<dyn Connection>> = None;
        let mut look = true;
        let outcome = loop {
            if std::mem::take(&mut look) && self.launcher.exited().is_some() {
                break Outcome::PoweredOff;
            }
            let now = Instant::now();
            if now >= deadline {
                break Outcome::TooLate;
            }
            if android_until.is_some_and(|until| now >= until) {
                android_until = None;
                let first = sender
                    .as_mut()
                    .is_some_and(|sender| sender.send(&message(true)).is_ok());
                let again = late
                    .as_mut()
                    .is_some_and(|daemon| daemon.send(&message(true)).is_ok());
                if first || again {
                    asked.push(format!(
                        "init, after {:.1} s",
                        began.elapsed().as_secs_f64()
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
            match self.next_command(Some(wake)) {
                Ok(Command::GuestExited) => look = true,
                Ok(Command::Start(reason)) => starts.push(Command::Start(reason)),
                // A start that was asked for since is off again.
                Ok(Command::Stop) => starts.clear(),
                Ok(Command::Shutdown) => {
                    starts.clear();
                    self.shutting_down = true;
                }
                Ok(Command::GuestConnected(mut connection)) => {
                    let daemon = self.secret.as_ref().is_some_and(|secret| {
                        self.handshake.accept(connection.as_mut(), secret).is_ok()
                    });
                    let at_once = android_until.is_none();
                    if daemon && connection.send(&message(at_once)).is_ok() {
                        asked.push(format!(
                            "its control daemon, which connected after {:.1} s",
                            began.elapsed().as_secs_f64()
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
    fn ask_launcher(&mut self, deadline: Instant, asked: &mut Vec<String>) -> bool {
        let left = deadline.saturating_duration_since(Instant::now());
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
        let clean = Outcome::PoweredOff.describe(Duration::from_millis(4210), &asked[..1]);
        assert_eq!(
            clean,
            "Android powered itself off after 4.2 s (asked: Android to shut down)"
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
