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

/// How many times the thread waiting on one in-memory listener or connection was woken
/// without returning, so a test can show that a waiting thread sleeps while nothing happens.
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
}

struct MailboxState<T> {
    items: VecDeque<T>,
    /// The writers still alive. With none left and nothing queued, the reader sees the end.
    writers: usize,
    /// Set by the reader's closer: everything waiting or later reports the end.
    closed: bool,
}

impl<T> Mailbox<T> {
    /// A mailbox with one writer.
    pub(crate) fn new() -> Arc<Mailbox<T>> {
        Arc::new(Mailbox {
            state: Mutex::new(MailboxState {
                items: VecDeque::new(),
                writers: 1,
                closed: false,
            }),
            changed: Condvar::new(),
            wakeups: Arc::default(),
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
        drop(state);
        self.changed.notify_all();
    }

    /// Queues `item`, or gives it back when the reader closed the mailbox.
    pub(crate) fn put(&self, item: T) -> Result<(), T> {
        let mut state = self.lock();
        if state.closed {
            return Err(item);
        }
        state.items.push_back(item);
        drop(state);
        self.changed.notify_all();
        Ok(())
    }

    /// Closes the mailbox for its reader, and wakes it.
    pub(crate) fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.items.clear();
        drop(state);
        self.changed.notify_all();
    }

    /// Takes the next item, waiting at most `timeout` (with no limit when `None`).
    pub(crate) fn take(&self, timeout: Option<Duration>) -> Result<T, TransportError> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let mut state = self.lock();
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
            state = match (timeout, deadline) {
                (None, _) | (Some(_), None) => {
                    self.changed.wait(state).unwrap_or_else(|e| e.into_inner())
                }
                (Some(_), Some(deadline)) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(TransportError::Timeout);
                    }
                    self.changed
                        .wait_timeout(state, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
            };
            self.wakeups.fetch_add(1, Ordering::SeqCst);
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
