//! Framing over a byte stream, shared by every socket transport.
//!
//! On the wire a frame is its length as a little-endian `u32`, then that many bytes. The
//! socket transports (hvsocket on Windows, vsock in the guest, Unix sockets on Linux)
//! differ only in how the socket is opened; once it is, they wrap it in
//! [`FramedConnection`] and behave the same.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::{check_frame_len, Closer, Connection, FrameSender, TransportError};

const HEADER_LEN: usize = 4;

/// Shuts a socket down in both directions through its `shutdown(2)`, one direction at a time,
/// so the peer sees the end of the stream and a read blocked on the socket in another thread
/// ends.
///
/// One call for both directions is not enough on macOS. Once the peer has ended its side, the
/// read direction is already shut, and the kernel then refuses the whole call (`ENOTCONN`)
/// before it reaches the write direction, so the peer never sees this end. Shutting the write
/// direction by itself first sends the end whatever the read direction's state; the read
/// direction follows, which wakes a blocked read. A direction that is already shut stays
/// shut, so the errors are ignored. The hosts' Unix sockets, macOS's vsock connections and TCP
/// sockets shut down through this. Linux's vsock sockets keep one call: Linux shuts both
/// directions whatever the peer has done.
pub fn shut_down_both_ways(mut shutdown: impl FnMut(Shutdown) -> io::Result<()>) {
    let _ = shutdown(Shutdown::Write);
    let _ = shutdown(Shutdown::Read);
}

/// A connected stream socket that [`FramedConnection`] can drive.
pub trait StreamSocket: Read + Write + Send {
    /// Sets how long a `read` may block; `None` blocks indefinitely.
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()>;

    /// Shuts the socket down in both directions, so the peer sees end of stream, also after
    /// the peer has ended its own side. A standard library socket does it through
    /// [`shut_down_both_ways`].
    fn shutdown(&mut self);

    /// A second handle on the same socket, for a writer on another thread than the reader.
    fn try_clone(&self) -> io::Result<Self>
    where
        Self: Sized,
    {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// A handle that ends a `read` blocked on this socket in another thread: that read, and
    /// every later one, reports end of stream. A blocked `write` ends too, on any handle to
    /// the socket, with an error.
    ///
    /// The default shuts a second handle on the socket down. On Unix sockets and vsock the
    /// kernel then wakes every thread blocked on the socket: a read returns end of stream,
    /// and a write fails. Winsock does not wake a blocked thread on `shutdown`, so a Windows
    /// socket overrides this with an event its reads and writes wait on.
    fn closer(&self) -> io::Result<Closer>
    where
        Self: Sized + 'static,
    {
        let second = Mutex::new(self.try_clone()?);
        Ok(Closer::new(move || {
            second.lock().unwrap_or_else(|e| e.into_inner()).shutdown();
        }))
    }
}

/// A [`Connection`] that frames messages over a [`StreamSocket`].
pub struct FramedConnection<S: StreamSocket> {
    socket: S,
    /// Bytes received but not yet returned: a partial frame kept across timeouts.
    pending: Vec<u8>,
    /// Set once the stream position is unknown (an oversized length) or the socket closed.
    broken: bool,
    /// Set once this end has shut its socket down. Apart from `broken`: a stream that ended
    /// because the peer left or the closer woke its read still holds its socket, and the peer
    /// sees the end only once this end lets the socket go.
    shut: bool,
}

impl<S: StreamSocket> FramedConnection<S> {
    pub fn new(socket: S) -> Self {
        FramedConnection {
            socket,
            pending: Vec::new(),
            broken: false,
            shut: false,
        }
    }

    fn shut_down(&mut self) {
        if !self.shut {
            self.socket.shutdown();
            self.shut = true;
        }
        self.broken = true;
    }

    /// Returns a complete frame from `pending`, if there is one.
    fn take_frame(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        if self.pending.len() < HEADER_LEN {
            return Ok(None);
        }
        let mut header = [0u8; HEADER_LEN];
        header.copy_from_slice(&self.pending[..HEADER_LEN]);
        let len = u32::from_le_bytes(header) as usize;
        if let Err(error) = check_frame_len(len) {
            self.broken = true;
            self.pending.clear();
            return Err(error);
        }
        if self.pending.len() < HEADER_LEN + len {
            return Ok(None);
        }
        let frame = self.pending[HEADER_LEN..HEADER_LEN + len].to_vec();
        self.pending.drain(..HEADER_LEN + len);
        Ok(Some(frame))
    }
}

/// One frame as it goes on the wire: its length, then its bytes, written in one piece so a
/// second handle's frames never land in the middle of it.
fn write_frame(socket: &mut impl Write, frame: &[u8]) -> io::Result<()> {
    let mut wire = Vec::with_capacity(HEADER_LEN + frame.len());
    wire.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    wire.extend_from_slice(frame);
    socket.write_all(&wire).and_then(|()| socket.flush())
}

impl<S: StreamSocket + 'static> Connection for FramedConnection<S> {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        check_frame_len(frame.len())?;
        if self.broken {
            return Err(TransportError::Closed);
        }
        let result = write_frame(&mut self.socket, frame);
        result.map_err(|error| {
            let error = TransportError::from(error);
            if error == TransportError::Closed {
                self.broken = true;
            }
            error
        })
    }

    fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
        if self.broken {
            return Err(TransportError::Closed);
        }
        if let Some(frame) = self.take_frame()? {
            return Ok(frame);
        }
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        let mut chunk = vec![0u8; 64 * 1024];
        let mut first_read = true;
        loop {
            let remaining = match deadline {
                None => None,
                Some(deadline) => {
                    let now = Instant::now();
                    // Always read once, so a zero timeout still picks up what has arrived.
                    if now >= deadline && !first_read {
                        return Err(TransportError::Timeout);
                    }
                    // A zero read timeout means "block forever" to the OS, so never pass one.
                    Some(
                        deadline
                            .saturating_duration_since(now)
                            .max(Duration::from_millis(1)),
                    )
                }
            };
            first_read = false;
            match self.socket.set_read_timeout(remaining) {
                Ok(()) => {}
                // macOS refuses to set a timeout on a socket whose both directions are shut
                // down, as after the peer has gone. Such a read cannot block, and it reports
                // the end of stream after any data still buffered, so go on and read.
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
                Err(error) => return Err(error.into()),
            }
            match self.socket.read(&mut chunk) {
                Ok(0) => {
                    self.broken = true;
                    return Err(TransportError::Closed);
                }
                Ok(read) => {
                    self.pending.extend_from_slice(&chunk[..read]);
                    if let Some(frame) = self.take_frame()? {
                        return Ok(frame);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    let error = TransportError::from(error);
                    if error == TransportError::Closed {
                        self.broken = true;
                    }
                    return Err(error);
                }
            }
        }
    }

    fn close(&mut self) {
        self.shut_down();
    }

    /// A sender on a second handle to the socket. Whoever holds both must not send on
    /// both at once from different threads: each sends whole frames, but two writers could
    /// still interleave theirs.
    fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
        if self.broken {
            return None;
        }
        let socket = self.socket.try_clone().ok()?;
        Some(Box::new(FramedSender { socket }))
    }

    fn closer(&self) -> Result<Closer, TransportError> {
        Ok(self.socket.closer()?)
    }
}

/// The sending half of a [`FramedConnection`], on a second handle to its socket. Dropping
/// it leaves the connection open.
pub struct FramedSender<S: StreamSocket> {
    socket: S,
}

impl<S: StreamSocket> FrameSender for FramedSender<S> {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        check_frame_len(frame.len())?;
        write_frame(&mut self.socket, frame).map_err(TransportError::from)
    }
}

impl<S: StreamSocket> Drop for FramedConnection<S> {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// A [Connection] that carries raw byte sequences over a [StreamSocket].
///
/// Unlike [FramedConnection], frames are sent without length prefixes, and receives
/// return whatever byte chunks arrive from the underlying socket.
pub struct RawStreamConnection<S: StreamSocket> {
    socket: S,
    closed: bool,
    /// Set once this end has shut its socket down, as in [`FramedConnection`]: a stream that
    /// reached its end still lets its socket go when it is closed.
    shut: bool,
    /// The read timeout the socket has now, once one was set: a read with the same timeout
    /// does not set it again, so a stream read in a loop makes one system call a read.
    read_timeout: Option<Option<Duration>>,
}

impl<S: StreamSocket> RawStreamConnection<S> {
    pub fn new(socket: S) -> Self {
        RawStreamConnection {
            socket,
            closed: false,
            shut: false,
            read_timeout: None,
        }
    }

    fn shut_down(&mut self) {
        if !self.shut {
            self.socket.shutdown();
            self.shut = true;
        }
        self.closed = true;
    }

    fn use_read_timeout(&mut self, timeout: Option<Duration>) -> Result<(), TransportError> {
        if self.read_timeout == Some(timeout) {
            return Ok(());
        }
        match self.socket.set_read_timeout(timeout) {
            Ok(()) => {
                self.read_timeout = Some(timeout);
                Ok(())
            }
            // As in `recv`: a socket shut down both ways cannot block, so the read goes on.
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// One read into `buffer`. 0 bytes is the end of the stream.
    fn read_some(&mut self, buffer: &mut [u8]) -> Result<usize, TransportError> {
        loop {
            match self.socket.read(buffer) {
                Ok(0) => {
                    self.closed = true;
                    return Err(TransportError::Closed);
                }
                Ok(read) => return Ok(read),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    let error = TransportError::from(error);
                    if error == TransportError::Closed {
                        self.closed = true;
                    }
                    return Err(error);
                }
            }
        }
    }
}

impl<S: StreamSocket + 'static> Connection for RawStreamConnection<S> {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        self.socket
            .write_all(frame)
            .and_then(|()| self.socket.flush())
            .map_err(|error| {
                let error = TransportError::from(error);
                if error == TransportError::Closed {
                    self.closed = true;
                }
                error
            })
    }

    fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        self.use_read_timeout(timeout)?;
        let mut chunk = vec![0u8; 64 * 1024];
        let read = self.read_some(&mut chunk)?;
        chunk.truncate(read);
        Ok(chunk)
    }

    fn recv_into(&mut self, buffer: &mut [u8]) -> Option<Result<usize, TransportError>> {
        if self.closed {
            return Some(Err(TransportError::Closed));
        }
        if buffer.is_empty() {
            return Some(Ok(0));
        }
        Some(
            self.use_read_timeout(None)
                .and_then(|()| self.read_some(buffer)),
        )
    }

    fn close(&mut self) {
        self.shut_down();
    }

    fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
        if self.closed {
            return None;
        }
        let socket = self.socket.try_clone().ok()?;
        Some(Box::new(RawStreamSender { socket }))
    }

    fn closer(&self) -> Result<Closer, TransportError> {
        Ok(self.socket.closer()?)
    }
}

/// The sending half of a [`RawStreamConnection`], on a second handle to its socket.
/// Dropping it leaves the connection open.
pub struct RawStreamSender<S: StreamSocket> {
    socket: S,
}

impl<S: StreamSocket> FrameSender for RawStreamSender<S> {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        self.socket
            .write_all(frame)
            .and_then(|()| self.socket.flush())
            .map_err(TransportError::from)
    }
}

impl<S: StreamSocket> Drop for RawStreamConnection<S> {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// What a wait on a listening socket found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    /// A connection may be waiting: try to accept it.
    Ready,
    /// The listener's closer was used.
    Closed,
    /// The time given passed with neither.
    TimedOut,
}

/// Accepts on a non-blocking listening socket, sleeping in `wait` while nothing is waiting.
///
/// `try_accept` must return `WouldBlock` while nothing is waiting. `wait` blocks until the
/// socket has a connection to accept, the listener's closer is used, or the time it is given
/// passes (never, when `None`); it is the platform's own readiness wait (`poll(2)` on Unix,
/// an event wait on Windows) and must report [`Readiness::Closed`] from then on once the
/// closer was used, even when it is asked with a zero time. Every socket listener accepts
/// through this, so a timeout and an end from another thread behave the same everywhere.
///
/// `try_accept` takes one connection and reads what the listener needs about it (who the
/// peer is, say). When it fails because that client has already gone, the client is dropped
/// and the wait goes on for the next: [`TransportError::Closed`] comes only from `wait`, once
/// the listener's closer was used, so an accept loop never ends for one client that left.
pub fn accept_when_ready<T>(
    timeout: Option<Duration>,
    mut try_accept: impl FnMut() -> io::Result<T>,
    mut wait: impl FnMut(Option<Duration>) -> io::Result<Readiness>,
) -> Result<T, TransportError> {
    let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
    // A closed listener accepts nothing more, even what is already waiting.
    if wait(Some(Duration::ZERO)).map_err(listener_failed)? == Readiness::Closed {
        return Err(TransportError::Closed);
    }
    loop {
        match try_accept() {
            Ok(accepted) => return Ok(accepted),
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::Interrupted => {}
            // That client left before it was accepted: the listener is fine, and sleeps
            // until the next one comes.
            Err(error) if crate::peer_left(&error) => {}
            Err(error) => return Err(error.into()),
        }
        let left = match (timeout, deadline) {
            (None, _) | (Some(_), None) => None,
            (Some(_), Some(deadline)) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(TransportError::Timeout);
                }
                Some(left)
            }
        };
        match wait(left) {
            Ok(Readiness::Ready) => {}
            Ok(Readiness::Closed) => return Err(TransportError::Closed),
            Ok(Readiness::TimedOut) => return Err(TransportError::Timeout),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(listener_failed(error)),
        }
    }
}

/// A failed wait on the listening socket itself. It never reads as
/// [`TransportError::Closed`], which only the listener's closer gives.
fn listener_failed(error: io::Error) -> TransportError {
    if crate::peer_left(&error) {
        TransportError::Io {
            kind: error.kind(),
            message: error.to_string(),
        }
    } else {
        error.into()
    }
}
