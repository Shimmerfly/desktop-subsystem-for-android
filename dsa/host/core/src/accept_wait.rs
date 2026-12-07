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

use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use dsa_transport::Closer;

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
