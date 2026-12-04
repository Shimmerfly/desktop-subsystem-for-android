//! The channel the guest's frames for the host go through, on their way to the control
//! channel's sending thread.
//!
//! It works like a standard `mpsc` channel (any number of [`ToHost`] senders, one
//! [`FromGuest`] receiver, and the same `send`, `recv`, `recv_timeout`, `try_recv` and
//! `try_iter`), with one addition: the pump can wake the thread that waits on it. A standard
//! receiver cannot be woken by anything but a frame or the last sender going away, so the
//! sending thread had to wake on a timer to see that its connection was lost; here it sleeps
//! until a frame comes or the pump ends it ([`FromGuest::wake`]).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvError, RecvTimeoutError, SendError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    frames: VecDeque<Vec<u8>>,
    senders: usize,
    receiver_gone: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Makes the channel: the senders the guest's parts hand frames to, and the receiver the
/// control channel takes them from.
pub fn channel() -> (ToHost, FromGuest) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            frames: VecDeque::new(),
            senders: 1,
            receiver_gone: false,
        }),
        changed: Condvar::new(),
    });
    (
        ToHost {
            shared: Arc::clone(&shared),
        },
        FromGuest { shared },
    )
}

/// Where a part of the guest hands a frame for the host.
pub struct ToHost {
    shared: Arc<Shared>,
}

impl ToHost {
    /// Queues `frame` for the host; gives it back when the receiver is gone.
    pub fn send(&self, frame: Vec<u8>) -> Result<(), SendError<Vec<u8>>> {
        let mut state = self.shared.lock();
        if state.receiver_gone {
            return Err(SendError(frame));
        }
        state.frames.push_back(frame);
        drop(state);
        self.shared.changed.notify_all();
        Ok(())
    }
}

impl Clone for ToHost {
    fn clone(&self) -> ToHost {
        self.shared.lock().senders += 1;
        ToHost {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Drop for ToHost {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.senders -= 1;
        drop(state);
        self.shared.changed.notify_all();
    }
}

/// Where the control channel takes the guest's frames for the host.
pub struct FromGuest {
    shared: Arc<Shared>,
}

impl FromGuest {
    /// Waits for the next frame; an error once every sender is gone and nothing is queued.
    pub fn recv(&self) -> Result<Vec<u8>, RecvError> {
        let mut state = self.shared.lock();
        loop {
            if let Some(frame) = state.frames.pop_front() {
                return Ok(frame);
            }
            if state.senders == 0 {
                return Err(RecvError);
            }
            state = self
                .shared
                .changed
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits at most `timeout` for the next frame.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Vec<u8>, RecvTimeoutError> {
        let deadline = Instant::now().checked_add(timeout);
        let mut state = self.shared.lock();
        loop {
            if let Some(frame) = state.frames.pop_front() {
                return Ok(frame);
            }
            if state.senders == 0 {
                return Err(RecvTimeoutError::Disconnected);
            }
            let Some(deadline) = deadline else {
                state = self
                    .shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            };
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The next frame if one is queued.
    pub fn try_recv(&self) -> Result<Vec<u8>, TryRecvError> {
        let mut state = self.shared.lock();
        match state.frames.pop_front() {
            Some(frame) => Ok(frame),
            None if state.senders == 0 => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }

    /// The frames queued now.
    pub fn try_iter(&self) -> impl Iterator<Item = Vec<u8>> + '_ {
        std::iter::from_fn(|| self.try_recv().ok())
    }

    /// Waits for the next frame until `ended` is set; `None` once it is. A waiting thread
    /// sleeps until a frame comes or [`FromGuest::wake`] is called; with every sender gone it
    /// sleeps on until the end, since no frame can come.
    pub fn next_until(&self, ended: &AtomicBool) -> Option<Vec<u8>> {
        let mut state = self.shared.lock();
        loop {
            if ended.load(Ordering::SeqCst) {
                return None;
            }
            if let Some(frame) = state.frames.pop_front() {
                return Some(frame);
            }
            state = self
                .shared
                .changed
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Wakes the thread in [`FromGuest::next_until`], to look at its `ended` again. A
    /// [`FromGuestWaker`] does the same from a thread that does not hold the receiver.
    pub fn wake(&self) {
        self.waker().wake();
    }

    /// A handle that wakes the receiving thread from another thread.
    pub fn waker(&self) -> FromGuestWaker {
        FromGuestWaker {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Drop for FromGuest {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.receiver_gone = true;
        state.frames.clear();
    }
}

/// Wakes the thread waiting in [`FromGuest::next_until`].
#[derive(Clone)]
pub struct FromGuestWaker {
    shared: Arc<Shared>,
}

impl FromGuestWaker {
    pub fn wake(&self) {
        // Taking the lock orders the wake after a flag the waiter reads under it.
        let _state = self.shared.lock();
        self.shared.changed.notify_all();
    }
}
