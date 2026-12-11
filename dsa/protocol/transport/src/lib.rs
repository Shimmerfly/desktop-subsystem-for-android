//! The control channel's transport.
//!
//! The control channel carries frames: opaque byte strings, delivered whole and in order.
//! What a frame contains is the protocol's business; this crate only moves frames between
//! the host and the guest.
//!
//! Every transport implements the same two traits, [`Connection`] and [`Listener`] (and
//! [`Connector`] on the side that dials), so the code above it does not know whether it is
//! talking over hvsocket, vsock, a Unix socket or the in-memory fake in [`memory`]. The
//! socket transports share one framing implementation in [`stream`].
//!
//! A transport never panics on what the peer sends. A malformed or oversized frame is an
//! error on that connection, reported to the caller, so a bad guest cannot take the host
//! down.
//!
//! A thread that serves a listener or a connection waits with no time limit and wakes only
//! for something that arrived. It is ended from outside through the listener's or the
//! connection's [`Closer`], usually gathered in a [`Stop`], never by waking it on a timer to
//! look at a flag.

use std::fmt;
use std::io;
use std::time::Duration;

pub mod local;
pub mod memory;
pub mod stop;
pub mod stream;

pub use stop::{Closer, Stop, StopRegistration};

#[cfg(feature = "conformance")]
pub mod conformance;

/// The largest frame either side accepts, in bytes.
///
/// A peer that announces a larger frame is treated as broken rather than trusted with an
/// allocation of that size.
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// What can go wrong on a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// Nothing arrived within the time the caller allowed. The connection is still usable.
    Timeout,
    /// The peer closed the connection, or it was lost.
    Closed,
    /// A frame was larger than [`MAX_FRAME_LEN`]. On send nothing was written; on receive the
    /// connection is no longer usable, because the stream position is unknown.
    FrameTooLarge { len: usize, max: usize },
    /// This transport cannot be used here, for example because the platform lacks the
    /// socket family.
    Unsupported(String),
    /// Any other I/O failure.
    Io {
        kind: io::ErrorKind,
        message: String,
    },
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::Timeout => write!(f, "timed out"),
            TransportError::Closed => write!(f, "the connection is closed"),
            TransportError::FrameTooLarge { len, max } => {
                write!(
                    f,
                    "frame of {len} bytes is larger than the limit of {max} bytes"
                )
            }
            TransportError::Unsupported(why) => write!(f, "transport unavailable: {why}"),
            TransportError::Io { kind, message } => write!(f, "I/O error ({kind:?}): {message}"),
        }
    }
}

impl std::error::Error for TransportError {}

/// Whether an I/O error says that the peer of one connection has gone: on a connection it
/// reads as [`TransportError::Closed`]; while a listener takes a connection it is that one
/// client's end, never the listener's.
pub(crate) fn peer_left(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::NotConnected
    )
}

impl From<io::Error> for TransportError {
    fn from(error: io::Error) -> Self {
        if peer_left(&error) {
            return TransportError::Closed;
        }
        match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => TransportError::Timeout,
            kind => TransportError::Io {
                kind,
                message: error.to_string(),
            },
        }
    }
}

/// One established connection between the host and the guest.
pub trait Connection: Send {
    /// Sends one frame. Returns once the frame is handed to the transport.
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError>;

    /// Receives the next frame, waiting at most `timeout` (forever when `None`).
    ///
    /// A [`TransportError::Timeout`] leaves the connection usable: a frame that was partly
    /// received is kept and completed by a later call.
    fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError>;

    /// Receives what has come into `buffer`, waiting with no time limit until at least one
    /// byte has, and returns how many bytes it wrote there. Only a transport that carries raw
    /// bytes rather than frames has it: a caller that reads a byte stream into its own buffer
    /// then needs no allocation and no second copy for each read. `None` when the transport
    /// has no such read; the caller uses [`Connection::recv`] instead.
    fn recv_into(&mut self, buffer: &mut [u8]) -> Option<Result<usize, TransportError>> {
        let _ = buffer;
        None
    }

    /// Closes the connection. The peer's next `recv` reports [`TransportError::Closed`].
    /// Dropping a connection closes it too.
    fn close(&mut self);

    /// A second handle that sends on this connection, so one thread can send while another
    /// waits in `recv`. `None` when the transport cannot share the connection.
    fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
        None
    }

    /// A handle that closes this connection from another thread, as [`Connection::close`]
    /// does: a `recv` waiting now returns [`TransportError::Closed`] at once, and so does
    /// every later one. A `send` that waits for a peer that takes nothing more fails at once
    /// too, on this handle and on a sender's. An error when the platform cannot make one (out of handles).
    fn closer(&self) -> Result<Closer, TransportError>;
}

/// The sending half of a [`Connection`], from [`Connection::try_clone_sender`].
pub trait FrameSender: Send {
    /// Sends one frame, as [`Connection::send`] does.
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError>;
}

/// The accepting side: where the host waits for the guest to connect.
pub trait Listener: Send {
    /// Waits at most `timeout` for the next connection (with no limit when `None`). The
    /// thread sleeps until a connection comes, the time passes or the listener's [`Closer`]
    /// is used; nothing wakes it in between.
    ///
    /// [`TransportError::Closed`] means only that the listener has ended (its closer was
    /// used, or nothing can reach it any more), so a caller may stop accepting on it. A client
    /// that left before it was accepted never ends it: the listener drops that client and
    /// waits for the next, or, when it cannot tell before a read, hands it over as a
    /// connection whose `recv` reports `Closed`.
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError>;

    /// A handle that ends this listener from another thread: the `accept` waiting now
    /// returns [`TransportError::Closed`] at once, and so does every later one.
    fn closer(&self) -> Closer;

    /// Called after `accept` failed with an error other than [`TransportError::Closed`] or
    /// [`TransportError::Timeout`]: arranges for `again` to be used once what made it fail has
    /// changed, when this listener knows what that is, and returns at once.
    ///
    /// Calling `accept` again at once would only fail the same way, and trying again on a timer
    /// spins for as long as the cause stays. A listener that knows what ends its failure (a new
    /// VM to bind for) uses `again` when that happens, or at once when it already has, and when
    /// its closer is used. It does not wait itself, so its caller can sleep on `again` together
    /// with what only the caller hears of: one of its own connections ending, which gives back
    /// what a new connection needs (descriptors, handles, buffers), and its stop.
    ///
    /// One that knows of nothing returns [`AcceptAgain::Unknown`], which is the default, and
    /// never uses `again`.
    fn watch_accept_again(&mut self, _again: Closer) -> AcceptAgain {
        AcceptAgain::Unknown
    }
}

/// What [`Listener::watch_accept_again`] arranged.
#[derive(Debug)]
pub enum AcceptAgain {
    /// The listener uses the closer it was given once what made the accept fail has changed.
    /// Dropping the watch withdraws the closer, so a wait that ended for another reason leaves
    /// nothing behind.
    Watching(AcceptWatch),
    /// The listener knows of nothing that ends its failure. What the caller can hear of is its
    /// own connections: one that ends gives back what a new connection needs. With none open,
    /// nothing will, and the caller reports the failure and stops accepting.
    Unknown,
}

/// Keeps the closer a listener was given in [`Listener::watch_accept_again`] registered with
/// it; dropping the watch withdraws the closer.
pub struct AcceptWatch {
    withdraw: Option<Box<dyn FnOnce() + Send>>,
}

impl AcceptWatch {
    /// A watch that runs `withdraw` when dropped, to take the closer back from wherever the
    /// listener registered it.
    pub fn new(withdraw: impl FnOnce() + Send + 'static) -> AcceptWatch {
        AcceptWatch {
            withdraw: Some(Box::new(withdraw)),
        }
    }

    /// A watch with nothing to withdraw: the listener used the closer at once, or keeps it
    /// where dropping it later costs nothing.
    pub fn done() -> AcceptWatch {
        AcceptWatch { withdraw: None }
    }
}

impl Drop for AcceptWatch {
    fn drop(&mut self) {
        if let Some(withdraw) = self.withdraw.take() {
            withdraw();
        }
    }
}

impl fmt::Debug for AcceptWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AcceptWatch")
    }
}

/// The dialling side.
pub trait Connector: Send {
    /// Opens a connection to the listener this connector was made for.
    fn connect(&mut self, timeout: Duration) -> Result<Box<dyn Connection>, TransportError>;
}

/// Rejects a frame length larger than [`MAX_FRAME_LEN`].
pub fn check_frame_len(len: usize) -> Result<(), TransportError> {
    if len > MAX_FRAME_LEN {
        Err(TransportError::FrameTooLarge {
            len,
            max: MAX_FRAME_LEN,
        })
    } else {
        Ok(())
    }
}
