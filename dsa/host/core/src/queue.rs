//! A queue whose waiting reader can be ended from another thread.
//!
//! It works as `std::sync::mpsc` does, with the same method and error names, and adds one
//! thing: [`Receiver::closer`], which wakes the thread waiting in [`Receiver::recv`] at once.
//! A stream to a client waits on such a queue for what to send while another thread waits on
//! the connection for what the client sends; when the client goes away, that thread ends the
//! wait with the closer, so nothing has to wake on a timer to notice.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{RecvError, RecvTimeoutError, SendError, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dsa_transport::Closer;

/// A queue that holds at most `bound` items: [`SyncSender::try_send`] refuses one more.
pub fn sync_channel<T>(bound: usize) -> (SyncSender<T>, Receiver<T>) {
    let (sender, receiver) = channel();
    (
        SyncSender {
            sender,
            bound: bound.max(1),
        },
        receiver,
    )
}

/// The sending end of a queue from [`sync_channel`].
pub struct SyncSender<T> {
    sender: Sender<T>,
    bound: usize,
}

impl<T> SyncSender<T> {
    /// Queues `item` unless the queue holds its bound already or its receiver is gone.
    pub fn try_send(&self, item: T) -> Result<(), TrySendError<T>> {
        let shared = &self.sender.shared;
        let mut state = shared.lock();
        if state.closed {
            return Err(TrySendError::Disconnected(item));
        }
        if state.items.len() >= self.bound {
            return Err(TrySendError::Full(item));
        }
        state.items.push_back(item);
        state.bells.retain(|bell| !bell.is_closed());
        let bells = state.bells.clone();
        drop(state);
        shared.changed.notify_all();
        for bell in bells {
            bell.ring();
        }
        Ok(())
    }
}

impl<T> fmt::Debug for SyncSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SyncSender { .. }")
    }
}

/// A new queue: its sending and its receiving end.
pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            items: VecDeque::new(),
            senders: 1,
            closed: false,
            bells: Vec::new(),
        }),
        changed: Condvar::new(),
        wakeups: Arc::default(),
    });
    (
        Sender {
            shared: Arc::clone(&shared),
        },
        Receiver { shared },
    )
}

struct Shared<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
    wakeups: Arc<AtomicUsize>,
}

struct State<T> {
    items: VecDeque<T>,
    /// The senders still alive. With none left and nothing queued, the reader sees the end.
    senders: usize,
    /// Set by the receiver's closer or when it is dropped: what is queued is dropped, every
    /// wait ends and every later send fails.
    closed: bool,
    /// Rung on every item and when the last sender goes ([`Receiver::ring`]).
    bells: Vec<Bell>,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn close(&self) {
        let dropped = {
            let mut state = self.lock();
            state.closed = true;
            std::mem::take(&mut state.items)
        };
        self.changed.notify_all();
        // Dropped outside the lock, so an item's own drop may use the queue.
        drop(dropped);
    }
}

/// The sending end. Clones send to the same queue.
pub struct Sender<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Sender<T> {
    /// Queues `item`, or gives it back when the receiver is gone or closed.
    pub fn send(&self, item: T) -> Result<(), SendError<T>> {
        let mut state = self.shared.lock();
        if state.closed {
            return Err(SendError(item));
        }
        state.items.push_back(item);
        state.bells.retain(|bell| !bell.is_closed());
        let bells = state.bells.clone();
        drop(state);
        self.shared.changed.notify_all();
        for bell in bells {
            bell.ring();
        }
        Ok(())
    }

    /// Waits until the receiver is dropped or closed, for at most until `deadline`. True when
    /// it was. The receiver's end wakes the wait, so whoever waits looks at nothing on a timer.
    pub fn wait_closed(&self, deadline: Instant) -> bool {
        let mut state = self.shared.lock();
        while !state.closed {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Sender<T> {
        self.shared.lock().senders += 1;
        Sender {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.senders = state.senders.saturating_sub(1);
        let last = state.senders == 0;
        let bells = if last {
            state.bells.clone()
        } else {
            Vec::new()
        };
        drop(state);
        if last {
            self.shared.changed.notify_all();
        }
        for bell in bells {
            bell.ring();
        }
    }
}

impl<T> fmt::Debug for Sender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sender { .. }")
    }
}

/// The receiving end.
pub struct Receiver<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Receiver<T> {
    /// Waits for the next item, until the queue is closed or every sender is gone and
    /// nothing is left.
    pub fn recv(&self) -> Result<T, RecvError> {
        self.wait(None).map_err(|_| RecvError)
    }

    /// Waits at most `timeout` for the next item.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        match Instant::now().checked_add(timeout) {
            Some(deadline) => self.wait(Some(deadline)),
            None => self.wait(None),
        }
    }

    /// The next item if there is one now.
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let mut state = self.shared.lock();
        if state.closed {
            return Err(TryRecvError::Disconnected);
        }
        match state.items.pop_front() {
            Some(item) => Ok(item),
            None if state.senders == 0 => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }

    /// The items queued now, without waiting.
    pub fn try_iter(&self) -> impl Iterator<Item = T> + '_ {
        std::iter::from_fn(move || self.try_recv().ok())
    }

    /// Every item until the queue ends.
    pub fn iter(&self) -> impl Iterator<Item = T> + '_ {
        std::iter::from_fn(move || self.recv().ok())
    }

    /// A handle that ends this queue from another thread: the `recv` waiting now returns an
    /// error at once, and so does every later one; what is queued is dropped, and every later
    /// send fails, so whoever publishes to it lets it go.
    pub fn closer(&self) -> Closer
    where
        T: Send + 'static,
    {
        let shared = Arc::downgrade(&self.shared);
        Closer::new(move || {
            if let Some(shared) = shared.upgrade() {
                shared.close();
            }
        })
    }

    /// Rings `bell` for every item sent from now on and when the last sender goes, so one
    /// thread can wait for this queue and others at once. It rings at once for what is queued
    /// already.
    pub fn ring(&self, bell: &Bell) {
        let mut state = self.shared.lock();
        state.bells.push(bell.clone());
        let now = !state.items.is_empty() || state.senders == 0;
        drop(state);
        if now {
            bell.ring();
        }
    }

    /// How many times a thread waiting on this queue woke without an item to return, so a
    /// test can show that a waiting thread sleeps while nothing happens.
    pub fn wakeups(&self) -> usize {
        self.shared.wakeups.load(Ordering::SeqCst)
    }

    fn wait(&self, deadline: Option<Instant>) -> Result<T, RecvTimeoutError> {
        let mut state = self.shared.lock();
        loop {
            if state.closed {
                return Err(RecvTimeoutError::Disconnected);
            }
            if let Some(item) = state.items.pop_front() {
                return Ok(item);
            }
            if state.senders == 0 {
                return Err(RecvTimeoutError::Disconnected);
            }
            let timed_out;
            (state, timed_out) = match deadline {
                None => (
                    self.shared
                        .changed
                        .wait(state)
                        .unwrap_or_else(|e| e.into_inner()),
                    false,
                ),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(RecvTimeoutError::Timeout);
                    }
                    let (state, result) = self
                        .shared
                        .changed
                        .wait_timeout(state, left)
                        .unwrap_or_else(|e| e.into_inner());
                    (state, result.timed_out())
                }
            };
            // The time running out is what the caller waited for, not a wakeup.
            if !timed_out && !state.closed && state.items.is_empty() && state.senders > 0 {
                self.shared.wakeups.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        self.shared.close();
    }
}

impl<T> fmt::Debug for Receiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Receiver { .. }")
    }
}

impl<'a, T> IntoIterator for &'a Receiver<T> {
    type Item = T;
    type IntoIter = Box<dyn Iterator<Item = T> + 'a>;

    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

/// Wakes a thread that waits for any of several things to change: each queue it reads rings
/// it on every item ([`Receiver::ring`]), and so does whatever else it follows
/// ([`Bells`]). Clones ring the same bell.
#[derive(Clone, Default)]
pub struct Bell {
    inner: Arc<BellInner>,
}

#[derive(Default)]
struct BellInner {
    /// How many times it rang, and whether it was closed.
    state: Mutex<(u64, bool)>,
    changed: Condvar,
    wakeups: AtomicUsize,
}

impl Bell {
    pub fn new() -> Bell {
        Bell::default()
    }

    /// Wakes whoever waits on the bell, or makes their next wait return at once.
    pub fn ring(&self) {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 = state.0.wrapping_add(1);
        drop(state);
        self.inner.changed.notify_all();
    }

    /// Waits until the bell rings after the ring `seen` counts, and counts it. False once the
    /// bell is closed.
    pub fn wait(&self, seen: &mut u64) -> bool {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.1 {
                return false;
            }
            if state.0 != *seen {
                *seen = state.0;
                return true;
            }
            state = self
                .inner
                .changed
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
            if !state.1 && state.0 == *seen {
                self.inner.wakeups.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// As [`Bell::wait`], but returns true also once `deadline` passes, for a thread that has a
    /// deadline of its own besides what rings it. `None` waits as [`Bell::wait`] does.
    pub fn wait_until(&self, seen: &mut u64, deadline: Option<Instant>) -> bool {
        let Some(deadline) = deadline else {
            return self.wait(seen);
        };
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.1 {
                return false;
            }
            if state.0 != *seen {
                *seen = state.0;
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            let (next, result) = self
                .inner
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
            if !result.timed_out() && !state.1 && state.0 == *seen {
                self.inner.wakeups.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// Ends every wait on the bell, now and later.
    pub fn close(&self) {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        self.inner.changed.notify_all();
    }

    /// Whether the bell was closed, so whoever keeps it to ring lets it go.
    pub fn is_closed(&self) -> bool {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).1
    }

    /// A handle that closes the bell from another thread.
    pub fn closer(&self) -> Closer {
        let bell = self.clone();
        Closer::new(move || bell.close())
    }

    /// How many times a waiting thread woke with nothing rung, for tests.
    pub fn wakeups(&self) -> usize {
        self.inner.wakeups.load(Ordering::SeqCst)
    }
}

impl fmt::Debug for Bell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Bell { .. }")
    }
}

/// The bells to ring when something changes, for whatever is followed that way. A bell that
/// was closed is let go at the next ring.
#[derive(Default)]
pub struct Bells(Mutex<Vec<Bell>>);

impl Bells {
    /// Rings `bell` at every later change.
    pub fn add(&self, bell: Bell) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(bell);
    }

    /// Rings every bell.
    pub fn ring(&self) {
        let mut bells = self.0.lock().unwrap_or_else(|e| e.into_inner());
        bells.retain(|bell| !bell.is_closed());
        for bell in bells.iter() {
            bell.ring();
        }
    }
}

impl fmt::Debug for Bells {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Bells { .. }")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn pr5_items_arrive_in_order_and_the_end_follows_the_last_sender() {
        let (tx, rx) = channel();
        tx.send(1).unwrap();
        let second = tx.clone();
        second.send(2).unwrap();
        drop(tx);
        drop(second);
        assert_eq!(rx.recv(), Ok(1));
        assert_eq!(rx.try_recv(), Ok(2));
        assert_eq!(rx.recv(), Err(RecvError));
    }

    #[test]
    fn nfr3_a_closer_ends_a_wait_with_no_limit_at_once() {
        let (tx, rx) = channel::<u32>();
        let closer = rx.closer();
        let waiter = thread::spawn(move || {
            let result = rx.recv();
            (result, rx.wakeups())
        });
        thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        closer.close();
        let (result, wakeups) = waiter.join().unwrap();
        assert_eq!(result, Err(RecvError));
        assert_eq!(wakeups, 0, "the wait woke before it was ended");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(tx.send(1).is_err(), "a closed queue still took an item");
    }

    #[test]
    fn nfr3_an_idle_wait_does_not_wake() {
        let (tx, rx) = channel::<u32>();
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(300)),
            Err(RecvTimeoutError::Timeout)
        );
        assert_eq!(rx.wakeups(), 0);
        tx.send(7).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(7));
    }

    #[test]
    fn pr5_a_dropped_receiver_refuses_what_is_sent() {
        let (tx, rx) = channel::<u32>();
        drop(rx);
        assert_eq!(tx.send(3), Err(SendError(3)));
    }
}
