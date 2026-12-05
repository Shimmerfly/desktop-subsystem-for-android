//! Ending waits from another thread.
//!
//! A thread that serves a listener or a connection waits in `accept` or `recv` with no time
//! limit. Whoever ends it does not wait for it to look at a flag: it uses the [`Closer`] the
//! listener or the connection gave, and the wait returns [`TransportError::Closed`] at once.
//! [`Stop`] gathers the closers of everything one owner runs, so that a single
//! [`Stop::stop`] ends them all.
//!
//! [`TransportError::Closed`]: crate::TransportError::Closed

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// Ends a listener or a connection from any thread. Each transport makes its own, with the
/// event its platform waits on, so using it wakes the waiting thread rather than leaving it
/// to notice later. Using it more than once does nothing more.
#[derive(Clone)]
pub struct Closer(Arc<dyn Fn() + Send + Sync>);

impl Closer {
    /// A closer that runs `close`, which must be safe to run more than once and from any
    /// thread.
    pub fn new(close: impl Fn() + Send + Sync + 'static) -> Closer {
        Closer(Arc::new(close))
    }

    /// Ends the listener or the connection: the wait in progress returns
    /// [`crate::TransportError::Closed`], and so does every later one.
    pub fn close(&self) {
        (self.0)()
    }
}

impl fmt::Debug for Closer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Closer")
    }
}

/// A signal that ends everything registered with it, once. Clones share it.
///
/// [`Stop::stop`] sets it, uses every [`Closer`] registered with [`Stop::close_on_stop`] and
/// wakes every thread in [`Stop::wait_timeout`]. A closer registered after the stop is used
/// at once.
#[derive(Clone, Default)]
pub struct Stop {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    /// Set once; read without the lock by [`Stop::is_stopped`] and [`Stop::flag`].
    stopped: Arc<AtomicBool>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    next: u64,
    closers: Vec<(u64, Closer)>,
}

impl Stop {
    pub fn new() -> Stop {
        Stop::default()
    }

    /// Sets the signal and ends everything registered with it.
    pub fn stop(&self) {
        let closers = {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if self.inner.stopped.swap(true, Ordering::SeqCst) {
                return;
            }
            std::mem::take(&mut state.closers)
        };
        self.inner.changed.notify_all();
        for (_, closer) in closers {
            closer.close();
        }
    }

    /// Whether [`Stop::stop`] was called.
    pub fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::SeqCst)
    }

    /// The signal as a flag, for code that only reads it between pieces of work it does
    /// anyway. Setting the flag directly ends nothing; only [`Stop::stop`] does.
    pub fn flag(&self) -> &AtomicBool {
        &self.inner.stopped
    }

    /// The same flag as [`Stop::flag`], owned, for code that keeps it on a thread of its own.
    /// Setting it directly ends nothing; only [`Stop::stop`] does.
    pub fn shared_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.inner.stopped)
    }

    /// Uses `closer` when the signal is set (at once, when it already is). The registration
    /// lasts as long as the returned guard, so a listener that is replaced does not stay
    /// registered.
    #[must_use = "the closer is unregistered when the guard is dropped"]
    pub fn close_on_stop(&self, closer: Closer) -> StopRegistration {
        let id = {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if !self.inner.stopped.load(Ordering::SeqCst) {
                let id = state.next;
                state.next += 1;
                state.closers.push((id, closer));
                Some(id)
            } else {
                drop(state);
                closer.close();
                None
            }
        };
        StopRegistration {
            stop: Arc::downgrade(&self.inner),
            id,
        }
    }

    /// Waits until the signal is set or `timeout` passes, whichever comes first, and says
    /// whether it is set. For a pause before trying again after a failure, which then ends at
    /// once when the signal comes.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.inner.stopped.load(Ordering::SeqCst) {
                return true;
            }
            let left = match deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                None => Duration::MAX,
            };
            if left.is_zero() {
                return false;
            }
            state = match deadline {
                Some(_) => {
                    self.inner
                        .changed
                        .wait_timeout(state, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                None => self
                    .inner
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    /// Waits until the signal is set.
    pub fn wait(&self) {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        while !self.inner.stopped.load(Ordering::SeqCst) {
            state = self
                .inner
                .changed
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl fmt::Debug for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stop")
            .field("stopped", &self.is_stopped())
            .finish()
    }
}

/// Keeps a closer registered with a [`Stop`]; dropping it unregisters the closer.
pub struct StopRegistration {
    stop: Weak<Inner>,
    id: Option<u64>,
}

impl Drop for StopRegistration {
    fn drop(&mut self) {
        let (Some(id), Some(inner)) = (self.id, self.stop.upgrade()) else {
            return;
        };
        let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closers.retain(|(registered, _)| *registered != id);
    }
}
