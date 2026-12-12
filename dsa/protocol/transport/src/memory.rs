//! The in-memory transport: a fake for tests, with the same behaviour as the socket
//! transports.
//!
//! [`pair`] returns a listener and a connector that only reach each other. Frames travel
//! through queues guarded by a condition variable, so no socket or second process is needed,
//! a waiting thread wakes only when something arrives or it is closed, and the frame size
//! limit is enforced exactly as on a real transport.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::{
    check_frame_len, Closer, Connection, Connector, FrameSender, Listener, TransportError,
};

/// How many times the thread waiting on one in-memory listener or connection was woken, by
/// something sent to it or by its time limit, so a test can show that a waiting thread sleeps
/// while nothing happens.
///
/// A return of the condition variable that neither came with a notification nor ended a time
/// limit is not counted: the OS may end a wait spuriously (Windows' `WaitOnAddress`, which
/// the standard library's condition variable waits in, says so), nothing in the program asked
/// for it, and the thread goes back to sleep at once. Counting it made an idle accept look
/// woken now and then on Windows.
#[derive(Clone)]
pub struct Wakeups(Arc<AtomicUsize>);

impl Wakeups {
    /// The wakeups so far.
    pub fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// A queue with any number of writers and one reader, which the reader can close.
pub(crate) struct Mailbox<T> {
    state: Mutex<MailboxState<T>>,
    changed: Condvar,
    wakeups: Arc<AtomicUsize>,
    /// Told each time the reader is about to wait, so a unit test knows it sleeps.
    #[cfg(test)]
    waiting: Condvar,
}

struct MailboxState<T> {
    items: VecDeque<T>,
    /// The writers still alive. With none left and nothing queued, the reader sees the end.
    writers: usize,
    /// Set by the reader's closer: everything waiting or later reports the end.
    closed: bool,
    /// Counts the notifications of `changed`, so a waiting reader can tell a return that one
    /// caused from a spurious one.
    notified: u64,
    /// The waits the reader began, for a unit test.
    #[cfg(test)]
    waits: usize,
}

impl<T> Mailbox<T> {
    /// A mailbox with one writer.
    pub(crate) fn new() -> Arc<Mailbox<T>> {
        Arc::new(Mailbox {
            state: Mutex::new(MailboxState {
                items: VecDeque::new(),
                writers: 1,
                closed: false,
                notified: 0,
                #[cfg(test)]
                waits: 0,
            }),
            changed: Condvar::new(),
            wakeups: Arc::default(),
            #[cfg(test)]
            waiting: Condvar::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MailboxState<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn add_writer(&self) {
        self.lock().writers += 1;
    }

    pub(crate) fn remove_writer(&self) {
        let mut state = self.lock();
        state.writers = state.writers.saturating_sub(1);
        self.notify(state);
    }

    /// Queues `item`, or gives it back when the reader closed the mailbox.
    pub(crate) fn put(&self, item: T) -> Result<(), T> {
        let mut state = self.lock();
        if state.closed {
            return Err(item);
        }
        state.items.push_back(item);
        self.notify(state);
        Ok(())
    }

    /// Closes the mailbox for its reader, and wakes it.
    pub(crate) fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.items.clear();
        self.notify(state);
    }

    /// Wakes the reader after `state` changed, noting that it was woken.
    fn notify(&self, mut state: std::sync::MutexGuard<'_, MailboxState<T>>) {
        state.notified = state.notified.wrapping_add(1);
        drop(state);
        self.changed.notify_all();
    }

    /// Takes the next item, waiting at most `timeout` (with no limit when `None`).
    pub(crate) fn take(&self, timeout: Option<Duration>) -> Result<T, TransportError> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let mut state = self.lock();
        // Whether the last wait returned with nothing sent: the time limit, or the OS (see
        // `Wakeups`). Only a time limit that then turns out to have ended counts.
        let mut unsent_return = false;
        loop {
            if state.closed {
                return Err(TransportError::Closed);
            }
            if let Some(item) = state.items.pop_front() {
                return Ok(item);
            }
            if state.writers == 0 {
                return Err(TransportError::Closed);
            }
            let left = match deadline {
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        if unsent_return {
                            // The timer woke the last wait.
                            self.wakeups.fetch_add(1, Ordering::SeqCst);
                        }
                        return Err(TransportError::Timeout);
                    }
                    Some(left)
                }
                // No limit, or one too far away to name as an instant.
                None => None,
            };
            let seen = state.notified;
            #[cfg(test)]
            {
                state.waits += 1;
                self.waiting.notify_all();
            }
            state = match left {
                None => self.changed.wait(state).unwrap_or_else(|e| e.into_inner()),
                Some(left) => {
                    self.changed
                        .wait_timeout(state, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
            };
            // A notification since the wait began woke the reader. A return without one is the
            // time limit's or the OS's, which the next turn tells apart by the clock.
            unsent_return = state.notified == seen;
            if !unsent_return {
                self.wakeups.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    pub(crate) fn wakeups(&self) -> Wakeups {
        Wakeups(Arc::clone(&self.wakeups))
    }

    /// A closer that closes this mailbox for its reader.
    pub(crate) fn closer(self: &Arc<Self>) -> Closer
    where
        T: Send + 'static,
    {
        let mailbox = Arc::clone(self);
        Closer::new(move || mailbox.close())
    }
}

/// Returns a listener and the one connector that reaches it.
pub fn pair() -> (MemoryListener, MemoryConnector) {
    let incoming = Mailbox::new();
    (
        MemoryListener {
            incoming: Arc::clone(&incoming),
        },
        MemoryConnector { listener: incoming },
    )
}

/// The accepting end of [`pair`].
pub struct MemoryListener {
    incoming: Arc<Mailbox<MemoryConnection>>,
}

/// The dialling end of [`pair`]. It can be cloned to connect from several places; the
/// listener reports [`TransportError::Closed`] once every connector is gone.
pub struct MemoryConnector {
    listener: Arc<Mailbox<MemoryConnection>>,
}

impl Clone for MemoryConnector {
    fn clone(&self) -> MemoryConnector {
        self.listener.add_writer();
        MemoryConnector {
            listener: Arc::clone(&self.listener),
        }
    }
}

impl Drop for MemoryConnector {
    fn drop(&mut self) {
        self.listener.remove_writer();
    }
}

/// One end of an in-memory connection.
pub struct MemoryConnection {
    /// Where this end's frames go; the peer reads it.
    outgoing: Arc<Mailbox<Vec<u8>>>,
    /// Where the peer's frames arrive.
    incoming: Arc<Mailbox<Vec<u8>>>,
    /// Shared with this end's closers.
    end: Arc<End>,
}

/// What closing one end of a connection does, from the connection or from its closer.
struct End {
    closed: AtomicBool,
    outgoing: Arc<Mailbox<Vec<u8>>>,
    incoming: Arc<Mailbox<Vec<u8>>>,
}

impl End {
    fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            // The connection's own place among the writers; the peer sees the end once the
            // senders made from it are gone too.
            self.outgoing.remove_writer();
            self.incoming.close();
        }
    }
}

impl MemoryConnection {
    fn pair() -> (MemoryConnection, MemoryConnection) {
        let a_to_b = Mailbox::new();
        let b_to_a = Mailbox::new();
        let end =
            |outgoing: &Arc<Mailbox<Vec<u8>>>, incoming: &Arc<Mailbox<Vec<u8>>>| MemoryConnection {
                outgoing: Arc::clone(outgoing),
                incoming: Arc::clone(incoming),
                end: Arc::new(End {
                    closed: AtomicBool::new(false),
                    outgoing: Arc::clone(outgoing),
                    incoming: Arc::clone(incoming),
                }),
            };
        (end(&a_to_b, &b_to_a), end(&b_to_a, &a_to_b))
    }
}

/// Two ends of one connection, without a listener, for a test that needs the ends
/// themselves (to count their wakeups, say).
pub fn connection_pair() -> (MemoryConnection, MemoryConnection) {
    MemoryConnection::pair()
}

impl MemoryConnection {
    /// Counts the wakeups of the thread waiting in [`Connection::recv`] on this end.
    pub fn wakeups(&self) -> Wakeups {
        self.incoming.wakeups()
    }
}

impl Drop for MemoryConnection {
    fn drop(&mut self) {
        self.end.close();
    }
}

impl MemoryListener {
    /// Counts the wakeups of the thread waiting in [`Listener::accept`] on this listener.
    pub fn wakeups(&self) -> Wakeups {
        self.incoming.wakeups()
    }
}

impl Drop for MemoryListener {
    fn drop(&mut self) {
        self.incoming.close();
    }
}

impl Listener for MemoryListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        self.incoming
            .take(timeout)
            .map(|connection| Box::new(connection) as Box<dyn Connection>)
    }

    fn closer(&self) -> Closer {
        self.incoming.closer()
    }
}

impl Connector for MemoryConnector {
    fn connect(&mut self, _timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        let (ours, theirs) = MemoryConnection::pair();
        self.listener
            .put(theirs)
            .map_err(|_| TransportError::Closed)?;
        Ok(Box::new(ours))
    }
}

impl Connection for MemoryConnection {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        check_frame_len(frame.len())?;
        if self.end.closed.load(Ordering::SeqCst) {
            return Err(TransportError::Closed);
        }
        self.outgoing
            .put(frame.to_vec())
            .map_err(|_| TransportError::Closed)
    }

    fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
        if self.end.closed.load(Ordering::SeqCst) {
            return Err(TransportError::Closed);
        }
        self.incoming.take(timeout)
    }

    fn close(&mut self) {
        self.end.close();
    }

    /// `None` only once this end is closed. A peer that has left does not stop the sender
    /// from being made, as a socket's handle can still be duplicated then: its sends report
    /// [`TransportError::Closed`], and a `recv` on this end reports the end.
    fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
        if self.end.closed.load(Ordering::SeqCst) {
            return None;
        }
        self.outgoing.add_writer();
        Some(Box::new(MemorySender {
            outgoing: Arc::clone(&self.outgoing),
        }))
    }

    fn closer(&self) -> Result<Closer, TransportError> {
        let end = Arc::clone(&self.end);
        Ok(Closer::new(move || end.close()))
    }
}

/// The sending half of a [`MemoryConnection`]. The peer sees the connection end once the
/// connection and every sender are gone.
pub struct MemorySender {
    outgoing: Arc<Mailbox<Vec<u8>>>,
}

impl FrameSender for MemorySender {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        check_frame_len(frame.len())?;
        self.outgoing
            .put(frame.to_vec())
            .map_err(|_| TransportError::Closed)
    }
}

impl Drop for MemorySender {
    fn drop(&mut self) {
        self.outgoing.remove_writer();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl<T> Mailbox<T> {
        /// Holds the lock once the reader has begun `waits` waits. The reader says so under the
        /// lock just before it waits, and only the wait gives the lock back, so the reader is
        /// asleep in its wait when this returns.
        fn reader_asleep(&self, waits: usize) -> std::sync::MutexGuard<'_, MailboxState<T>> {
            let mut state = self.lock();
            while state.waits < waits {
                state = self.waiting.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state
        }
    }

    /// The OS may end a wait with nothing sent to it (a spurious wakeup). The reader sleeps
    /// again at once, and that return is not counted: nothing in the program woke it.
    #[test]
    fn nfr3_a_wait_the_os_ends_with_nothing_sent_is_no_wakeup() {
        let mailbox: Arc<Mailbox<u32>> = Mailbox::new();
        let wakeups = mailbox.wakeups();
        let reader = {
            let mailbox = Arc::clone(&mailbox);
            std::thread::spawn(move || mailbox.take(None))
        };
        drop(mailbox.reader_asleep(1));
        // What a spurious wakeup looks like to the reader: its wait returns, nothing changed.
        mailbox.changed.notify_all();
        drop(mailbox.reader_asleep(2));
        assert_eq!(wakeups.count(), 0, "a spurious return was counted");
        mailbox.put(7).unwrap();
        assert_eq!(reader.join().unwrap(), Ok(7));
        assert_eq!(wakeups.count(), 1, "the item that came is one wakeup");
    }

    /// A time limit that ends is a wakeup: a reader that waits with a limit and gets nothing is
    /// woken by its timer, once, however often the OS ended its wait before.
    #[test]
    fn nfr3_a_wait_its_time_limit_ends_is_a_wakeup() {
        let mailbox: Arc<Mailbox<u32>> = Mailbox::new();
        let wakeups = mailbox.wakeups();
        assert_eq!(
            mailbox.take(Some(Duration::from_millis(20))),
            Err(TransportError::Timeout)
        );
        // No wait at all only when the limit had passed before the first one began.
        let waits = mailbox.lock().waits;
        let expected = usize::from(waits > 0);
        assert_eq!(wakeups.count(), expected, "after {waits} waits");
    }
}
