//! Local connections, where the operating system tells the server who connected.
//!
//! The local API between the host service and the user's apps runs over a named pipe on
//! Windows and a Unix socket on Linux and macOS. Unlike the control channel, the server
//! must know which user is on the other end, and it learns that from the OS (pipe client
//! impersonation, `SO_PEERCRED`, `getpeereid`), never from the messages. A
//! [`LocalListener`] therefore hands back the [`Peer`] with each connection.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::memory::{self, Mailbox, Wakeups};
use crate::{Closer, Connection, Connector, Listener, TransportError};

/// The user on the other end of a local connection, as the OS identified them: a SID
/// (`S-1-5-21-...`) on Windows, `uid:<n>` on Linux and macOS.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Peer {
    pub user: String,
    /// Whether the OS says the caller acts as an administrator now: on Windows, a token that
    /// is a member of BUILTIN\Administrators, which takes an elevated process when UAC is on;
    /// on Linux and macOS, root. Settings that apply to every user of the machine need it.
    pub administrator: bool,
}

impl fmt::Display for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.user)
    }
}

/// The accepting side of the local API.
pub trait LocalListener: Send {
    /// Waits at most `timeout` (with no limit when `None`) for the next connection and says
    /// who made it. The thread sleeps until a connection comes, the time passes or the
    /// listener's [`Closer`] is used.
    ///
    /// As with [`Listener::accept`], [`TransportError::Closed`] means only that the listener
    /// has ended. A client that left before it was accepted, or before the OS said who it
    /// was, never ends it, and nor does any other failure that concerns one client (the OS
    /// could not say who it is): that client is turned away and the wait goes on. Any other
    /// error is the listener's own: it could not take a connection at all (the process ran
    /// out of handles or descriptors, say), and the next call may fail the same way until
    /// something is given back.
    fn accept(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<(Box<dyn Connection>, Peer), TransportError>;

    /// A handle that ends this listener from another thread: the `accept` waiting now
    /// returns [`TransportError::Closed`] at once, and so does every later one.
    fn closer(&self) -> Closer;
}

/// Uses a [`LocalListener`] where a plain [`Listener`] is expected, dropping the peer. For
/// running the transport conformance suite over local transports.
pub struct PeerIgnoringListener<L: LocalListener>(pub L);

impl<L: LocalListener> Listener for PeerIgnoringListener<L> {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        self.0.accept(timeout).map(|(connection, _)| connection)
    }

    fn closer(&self) -> Closer {
        self.0.closer()
    }
}

type Accepted = (Box<dyn Connection>, Peer);

/// The in-memory local transport: the test says who each connection comes from, standing
/// in for what the OS would report.
pub fn pair() -> (MemoryLocalListener, MemoryLocalConnector) {
    let incoming = Mailbox::new();
    (
        MemoryLocalListener {
            incoming: Arc::clone(&incoming),
        },
        MemoryLocalConnector { listener: incoming },
    )
}

pub struct MemoryLocalListener {
    incoming: Arc<Mailbox<Accepted>>,
}

impl MemoryLocalListener {
    /// Counts the wakeups of the thread waiting in [`LocalListener::accept`] on this listener.
    pub fn wakeups(&self) -> Wakeups {
        self.incoming.wakeups()
    }
}

impl Drop for MemoryLocalListener {
    fn drop(&mut self) {
        self.incoming.close();
    }
}

pub struct MemoryLocalConnector {
    listener: Arc<Mailbox<Accepted>>,
}

impl Clone for MemoryLocalConnector {
    fn clone(&self) -> MemoryLocalConnector {
        self.listener.add_writer();
        MemoryLocalConnector {
            listener: Arc::clone(&self.listener),
        }
    }
}

impl Drop for MemoryLocalConnector {
    fn drop(&mut self) {
        self.listener.remove_writer();
    }
}

impl MemoryLocalConnector {
    /// Connects as `peer`.
    pub fn connect_as(&mut self, peer: Peer) -> Result<Box<dyn Connection>, TransportError> {
        let (mut listener, mut connector) = memory::pair();
        let ours = connector.connect(Duration::ZERO)?;
        let theirs = listener.accept(Some(Duration::ZERO))?;
        self.listener
            .put((theirs, peer))
            .map_err(|_| TransportError::Closed)?;
        Ok(ours)
    }
}

/// Connects as the user `test`, so the fake also runs the plain conformance suite.
impl Connector for MemoryLocalConnector {
    fn connect(&mut self, _timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        self.connect_as(Peer {
            user: "test".into(),
            administrator: false,
        })
    }
}

impl LocalListener for MemoryLocalListener {
    fn accept(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<(Box<dyn Connection>, Peer), TransportError> {
        self.incoming.take(timeout)
    }

    fn closer(&self) -> Closer {
        self.incoming.closer()
    }
}
