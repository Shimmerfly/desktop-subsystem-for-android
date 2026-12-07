//! The control channel's transport on macOS: vsock connections the Virtualization framework
//! hands over as file descriptors.
//!
//! The guest dials the host's ports (the control channel, the log port, file sharing, the
//! graphics and device ports) as it does on Hyper-V: AF_VSOCK to the host, CID 2. The
//! framework delivers each connection to the listener of its port as a connected stream
//! socket; [`VsockListener`] takes them from the port's channel, so one listener serves
//! every boot of the user's VM. The host dials the guest's ports (adb, Android's files)
//! through [`crate::vz::VirtualMachine::connect`].

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use dsa_host_core::adb_bridge::BridgeStream;
use dsa_transport::stream::{
    shut_down_both_ways, FramedConnection, RawStreamConnection, StreamSocket,
};
use dsa_transport::{Closer, Connection, Listener, TransportError};

/// One vsock connection. The descriptor is a connected stream socket, which `UnixStream`
/// reads, writes, times and shuts down whatever its family.
pub struct VsockStream(UnixStream);

impl VsockStream {
    pub fn from_fd(fd: OwnedFd) -> VsockStream {
        VsockStream(UnixStream::from(fd))
    }
}

impl Read for VsockStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for VsockStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl StreamSocket for VsockStream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }
    fn shutdown(&mut self) {
        shut_down_both_ways(|how| self.0.shutdown(how));
    }
    fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(VsockStream)
    }
}

impl BridgeStream for VsockStream {
    fn try_clone_stream(&self) -> io::Result<Box<dyn BridgeStream>> {
        Ok(Box::new(VsockStream(self.0.try_clone()?)))
    }
    fn shutdown_stream(&self) {
        shut_down_both_ways(|how| self.0.shutdown(how));
    }
}

/// How a listener frames what arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// Length-prefixed frames, as the control channel and the log port speak.
    Framed,
    /// A plain byte stream, as the file server's 9P is.
    Raw,
}

/// Where the guest's connections to one host port wait for its listener. The framework's
/// listener delegate puts each one here; it outlives each VM, so one listener serves every
/// boot. A listener's thread sleeps on it until a connection comes or that listener's closer
/// is used.
#[derive(Clone, Default)]
pub struct PortConnections {
    inner: Arc<PortInner>,
}

#[derive(Default)]
struct PortInner {
    queue: Mutex<VecDeque<OwnedFd>>,
    changed: Condvar,
}

impl PortConnections {
    pub fn new() -> PortConnections {
        PortConnections::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<OwnedFd>> {
        self.inner.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands a connection to the port's listener.
    pub fn push(&self, fd: OwnedFd) {
        self.lock().push_back(fd);
        self.inner.changed.notify_all();
    }

    /// Drops the connections waiting now, which a previous VM left unaccepted.
    pub fn drain(&self) {
        self.lock().clear();
    }

    /// Whether `other` is the same port's queue.
    pub fn same_as(&self, other: &PortConnections) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Takes the next connection, waiting at most `timeout` (with no limit when `None`);
    /// `Closed` once `closed` is set.
    fn take(
        &self,
        closed: &AtomicBool,
        timeout: Option<Duration>,
    ) -> Result<OwnedFd, TransportError> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let mut queue = self.lock();
        loop {
            if closed.load(Ordering::SeqCst) {
                return Err(TransportError::Closed);
            }
            if let Some(fd) = queue.pop_front() {
                return Ok(fd);
            }
            queue = match deadline {
                None => self
                    .inner
                    .changed
                    .wait(queue)
                    .unwrap_or_else(|e| e.into_inner()),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(TransportError::Timeout);
                    }
                    self.inner
                        .changed
                        .wait_timeout(queue, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
            };
        }
    }

    /// Wakes the threads waiting on the port, to look at their own `closed` again.
    fn wake(&self) {
        let _queue = self.lock();
        self.inner.changed.notify_all();
    }
}

/// The guest's connections to one host port.
pub struct VsockListener {
    connections: PortConnections,
    framing: Framing,
    /// Set by this listener's closer; the port and its other listeners go on.
    closed: Arc<AtomicBool>,
}

impl VsockListener {
    pub fn new(connections: PortConnections, framing: Framing) -> VsockListener {
        VsockListener {
            connections,
            framing,
            closed: Arc::default(),
        }
    }
}

impl VsockListener {
    /// The next connection as the descriptor the framework handed over, for a port passed on
    /// whole (relayed to the user's programs). Waits at most `timeout` (with no limit when
    /// `None`); `Closed` once the closer was used.
    pub fn accept_fd(&mut self, timeout: Option<Duration>) -> Result<OwnedFd, TransportError> {
        self.connections.take(&self.closed, timeout)
    }
}

impl Listener for VsockListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let fd = self.connections.take(&self.closed, timeout)?;
        let stream = VsockStream::from_fd(fd);
        Ok(match self.framing {
            Framing::Framed => Box::new(FramedConnection::new(stream)),
            Framing::Raw => Box::new(RawStreamConnection::new(stream)),
        })
    }

    fn closer(&self) -> Closer {
        let (connections, closed) = (self.connections.clone(), Arc::clone(&self.closed));
        Closer::new(move || {
            closed.store(true, Ordering::SeqCst);
            connections.wake();
        })
    }
}
