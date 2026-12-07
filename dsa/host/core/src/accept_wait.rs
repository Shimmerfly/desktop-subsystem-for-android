//! What an accept loop does when its listener fails for itself rather than for one client.
//!
//! A client that left, or that the system could not describe, is the listener's to turn away;
//! it never reaches the loop. What does reach it is a failure to take any connection at all:
//! the process or the system ran out of what a new connection needs (descriptors on Linux and
//! macOS, handles on Windows), or the listening socket itself is broken. The connection that
//! came is still waiting, so trying again at once fails again at once, and a pause before
//! trying again only guesses at when something is given back.
//!
//! What the loop can hear of is its own connections: each one it serves holds what it was
//! given, and gives it back when it ends. So the loop counts the connections it hands out
//! ([`Held::hold`]), and after a failure it sleeps until one of them ends
//! ([`Held::wait_for_release`]), then tries again: once per connection that ends, never on a
//! timer. When it holds none, nothing it can hear of will give anything back, and it ends and
//! reports the failure instead of waiting for nothing.
//!
//! A listener can know more than that: one that follows the guest's VM fails the same way for
//! as long as the VM stays, and knows that only another VM ends it. [`after_failure`] asks the
//! listener first ([`Listener::wait_to_accept_again`]) and waits for the loop's own connections
//! only when the listener knows of nothing.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use dsa_transport::{AcceptAgain, Closer, Connection, Listener, Stop, TransportError};

/// Accepts on `listener` until `stop` is set, and hands each connection to `serve` with the
/// [`Hold`] that counts it, which goes with the connection and is dropped after it. `failed`
/// hears each failure (not one the stop caused). After a failure the loop sleeps as
/// [`after_failure`] says, so it never tries again on a timer.
///
/// Returns `Ok` once `stop` is set or the listener is closed, and the failure when nothing the
/// loop can hear of could end it (the listener knows of nothing and no connection is open), so
/// the caller can say that its port takes no more connections.
pub fn accept_until_stopped(
    listener: &mut dyn Listener,
    stop: &Stop,
    mut failed: impl FnMut(&TransportError),
    mut serve: impl FnMut(Box<dyn Connection>, Hold),
) -> Result<(), TransportError> {
    let held = Held::new();
    let _closing = stop.close_on_stop(listener.closer());
    let _waking = stop.close_on_stop(held.closer());
    while !stop.is_stopped() {
        let since = held.mark();
        match listener.accept(None) {
            Ok(connection) => serve(connection, held.hold()),
            Err(_) if stop.is_stopped() => break,
            Err(error) => {
                failed(&error);
                if error == TransportError::Closed {
                    break;
                }
                match after_failure(listener, &held, since) {
                    Release::Released => {}
                    Release::Ended => break,
                    Release::NothingHeld => return Err(error),
                }
            }
        }
    }
    Ok(())
}

/// What an accept loop waits for after `listener` failed to accept with an error other than
/// [`dsa_transport::TransportError::Closed`]: what the listener knows ends its failure, or, when
/// it knows of nothing, a connection counted in `held` that ends after `since` (taken before
/// the accept). [`Release::Released`] means accept again; [`Release::Ended`] that the loop is
/// stopping (the listener's closer or `held`'s was used); [`Release::NothingHeld`] that nothing
/// the loop can hear of could end the failure, so it reports the failure and stops accepting.
pub fn after_failure(listener: &mut dyn Listener, held: &Held, since: Mark) -> Release {
    match listener.wait_to_accept_again() {
        AcceptAgain::Ready => Release::Released,
        AcceptAgain::Closed => Release::Ended,
        AcceptAgain::Unknown => held.wait_for_release(since),
    }
}

/// The connections an accept loop has handed out and not yet seen end.
#[derive(Debug, Default)]
pub struct Held {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct State {
    held: usize,
    /// How many connections have ended, ever: a wait compares it with a [`Mark`].
    released: u64,
    /// The closer was used.
    ended: bool,
}

/// How many connections had ended when it was taken ([`Held::mark`]), so a wait can tell a
/// connection that ended since from one that ended before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark(u64);

/// What [`Held::wait_for_release`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// A connection the loop handed out has ended since the mark: try again.
    Released,
    /// The closer was used ([`Held::closer`]): the loop is stopping.
    Ended,
    /// No connection is held and none ended since the mark, so nothing can give back what
    /// the listener lacks.
    NothingHeld,
}

/// One connection counted as held, until it is dropped.
#[derive(Debug)]
pub struct Hold(Arc<Held>);

impl Held {
    pub fn new() -> Arc<Held> {
        Arc::new(Held::default())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Counts one connection as held until the returned guard is dropped. The guard goes with
    /// the connection and is dropped after it.
    pub fn hold(self: &Arc<Self>) -> Hold {
        self.lock().held += 1;
        Hold(Arc::clone(self))
    }

    /// How many connections are held now.
    pub fn count(&self) -> usize {
        self.lock().held
    }

    /// Where the count of ended connections stands now. Taken before each accept, so a
    /// connection that ends while the accept fails counts as one to try again for.
    pub fn mark(&self) -> Mark {
        Mark(self.lock().released)
    }

    /// Ends a wait in [`Held::wait_for_release`] at once, and makes every later one end at
    /// once: for the loop's stop.
    pub fn closer(self: &Arc<Self>) -> Closer {
        let held = Arc::clone(self);
        Closer::new(move || {
            held.lock().ended = true;
            held.changed.notify_all();
        })
    }

    /// Sleeps until a connection handed out ends after `since`, or the closer is used. A
    /// connection that already ended after `since` returns at once; so does a loop that holds
    /// none, which has nothing to wait for. Nothing else wakes the thread.
    pub fn wait_for_release(&self, since: Mark) -> Release {
        let mut state = self.lock();
        loop {
            if state.ended {
                return Release::Ended;
            }
            if state.released != since.0 {
                return Release::Released;
            }
            if state.held == 0 {
                return Release::NothingHeld;
            }
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.held = state.held.saturating_sub(1);
        state.released = state.released.wrapping_add(1);
        drop(state);
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    //! The guest's device and service ports accept through [`accept_until_stopped`]. After a
    //! failure they once paused a fixed time and tried again (the video, camera, sensor, file,
    //! DNS, KeyMint and log ports 1 s, the audio port 50 ms), for as long as the failure lasted.

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use dsa_transport::memory;

    use super::*;

    const WAIT: Duration = Duration::from_secs(10);

    /// Longer than the longest pause the ports took before trying again.
    const QUIET: Duration = Duration::from_millis(1500);

    type Answer = Result<Box<dyn Connection>, TransportError>;

    /// The connections a loop took, each with the hold that counts it.
    type Taken = Arc<Mutex<Vec<(Box<dyn Connection>, Hold)>>>;

    fn failure() -> TransportError {
        TransportError::Io {
            kind: std::io::ErrorKind::Other,
            message: "no connection can be taken".into(),
        }
    }

    /// A listener whose accepts take their answers from the test, each counted. With `again`,
    /// it knows what ends its failure and waits for the test to say so; without, it knows of
    /// nothing. Its closer ends both waits.
    struct Scripted {
        accepts: Arc<AtomicUsize>,
        answers: mpsc::Receiver<Answer>,
        again: Option<mpsc::Receiver<AcceptAgain>>,
        ends: Arc<Mutex<(mpsc::Sender<Answer>, mpsc::Sender<AcceptAgain>)>>,
    }

    /// The test's ends of a [`Scripted`] listener.
    struct Script {
        accepts: Arc<AtomicUsize>,
        answer: mpsc::Sender<Answer>,
        again: mpsc::Sender<AcceptAgain>,
    }

    fn scripted(knows_the_end: bool) -> (Scripted, Script) {
        let (answer, answers) = mpsc::channel();
        let (again_tx, again) = mpsc::channel();
        let accepts = Arc::new(AtomicUsize::new(0));
        let listener = Scripted {
            accepts: Arc::clone(&accepts),
            answers,
            again: knows_the_end.then_some(again),
            ends: Arc::new(Mutex::new((answer.clone(), again_tx.clone()))),
        };
        let script = Script {
            accepts,
            answer,
            again: again_tx,
        };
        (listener, script)
    }

    impl Listener for Scripted {
        fn accept(&mut self, _: Option<Duration>) -> Answer {
            self.accepts.fetch_add(1, Ordering::SeqCst);
            self.answers.recv().unwrap_or(Err(TransportError::Closed))
        }
        fn closer(&self) -> Closer {
            let ends = Arc::clone(&self.ends);
            Closer::new(move || {
                let ends = ends.lock().unwrap();
                let _ = ends.0.send(Err(TransportError::Closed));
                let _ = ends.1.send(AcceptAgain::Closed);
            })
        }
        fn wait_to_accept_again(&mut self) -> AcceptAgain {
            match &self.again {
                Some(again) => again.recv().unwrap_or(AcceptAgain::Closed),
                None => AcceptAgain::Unknown,
            }
        }
    }

    /// What the loop's thread saw: its failures, the connections it took (kept with their
    /// holds until the test drops them), and how it ended.
    struct Run {
        failures: Arc<AtomicUsize>,
        taken: Taken,
        ended: mpsc::Receiver<Result<(), TransportError>>,
    }

    fn run(mut listener: Scripted, stop: &Stop) -> Run {
        let failures = Arc::new(AtomicUsize::new(0));
        let taken = Arc::new(Mutex::new(Vec::new()));
        let (done, ended) = mpsc::channel();
        let (counted, kept, stop) = (Arc::clone(&failures), Arc::clone(&taken), stop.clone());
        thread::spawn(move || {
            let result = accept_until_stopped(
                &mut listener,
                &stop,
                |_| {
                    counted.fetch_add(1, Ordering::SeqCst);
                },
                |connection, hold| kept.lock().unwrap().push((connection, hold)),
            );
            let _ = done.send(result);
        });
        Run {
            failures,
            taken,
            ended,
        }
    }

    /// Waits for the loop to have made `accepts` accepts.
    fn accepted(script: &Script, accepts: usize) {
        let deadline = std::time::Instant::now() + WAIT;
        while script.accepts.load(Ordering::SeqCst) < accepts {
            assert!(
                std::time::Instant::now() < deadline,
                "the loop never accepted"
            );
            thread::yield_now();
        }
    }

    #[test]
    fn nfr3_a_port_whose_listener_failed_sleeps_until_the_listener_can_accept_again() {
        let (listener, script) = scripted(true);
        let stop = Stop::new();
        let run = run(listener, &stop);

        script.answer.send(Err(failure())).unwrap();
        accepted(&script, 1);
        assert!(run.ended.recv_timeout(QUIET).is_err());
        assert_eq!(
            script.accepts.load(Ordering::SeqCst),
            1,
            "the port tried again before the listener said it could"
        );
        assert_eq!(run.failures.load(Ordering::SeqCst), 1);

        // The listener says what failed has changed: the port accepts again at once.
        script.again.send(AcceptAgain::Ready).unwrap();
        accepted(&script, 2);
        let (client, served) = memory::connection_pair();
        script.answer.send(Ok(Box::new(served))).unwrap();
        stop.stop();
        assert_eq!(run.ended.recv_timeout(WAIT), Ok(Ok(())));
        assert_eq!(run.taken.lock().unwrap().len(), 1);
        drop(client);
    }

    #[test]
    fn nfr3_a_port_whose_listener_knows_no_end_and_holds_nothing_gives_up_with_the_failure() {
        let (listener, script) = scripted(false);
        let stop = Stop::new();
        let run = run(listener, &stop);

        script.answer.send(Err(failure())).unwrap();
        assert_eq!(run.ended.recv_timeout(WAIT), Ok(Err(failure())));
        assert_eq!(script.accepts.load(Ordering::SeqCst), 1);
        assert_eq!(run.failures.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn nfr3_a_port_whose_listener_knows_no_end_waits_for_one_of_its_connections_to_end() {
        let (listener, script) = scripted(false);
        let stop = Stop::new();
        let run = run(listener, &stop);

        let (_client, served) = memory::connection_pair();
        script.answer.send(Ok(Box::new(served))).unwrap();
        script.answer.send(Err(failure())).unwrap();
        accepted(&script, 2);
        assert!(run.ended.recv_timeout(QUIET).is_err());
        assert_eq!(
            script.accepts.load(Ordering::SeqCst),
            2,
            "the port tried again while every connection it took was still open"
        );

        // The connection ends and gives back what it held: the port tries once more.
        run.taken.lock().unwrap().clear();
        accepted(&script, 3);
        script.answer.send(Err(TransportError::Closed)).unwrap();
        assert_eq!(run.ended.recv_timeout(WAIT), Ok(Ok(())));
        assert_eq!(script.accepts.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn nfr3_a_port_waiting_after_a_failure_ends_on_its_stop() {
        let (listener, script) = scripted(true);
        let stop = Stop::new();
        let run = run(listener, &stop);

        script.answer.send(Err(failure())).unwrap();
        accepted(&script, 1);
        assert!(run.ended.recv_timeout(QUIET).is_err());
        stop.stop();
        assert_eq!(run.ended.recv_timeout(WAIT), Ok(Ok(())));
        assert_eq!(script.accepts.load(Ordering::SeqCst), 1);
    }
}
