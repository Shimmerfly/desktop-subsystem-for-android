//! The host's end of vsock (`AF_VSOCK` over vhost-vsock): the guest's ports, served by address.
//!
//! Every VM on the machine reaches the host at CID 2, on the same ports, so one socket per
//! port serves all of them. A [`VsockHub`] accepts on a port and hands each connection to the
//! listener registered for the CID it comes from, which the kernel reports and the guest
//! cannot choose: vhost-vsock stamps every packet with the CID crosvm was given. A connection
//! from a CID nobody registered is closed at once.
//!
//! Each user's session has a [`CidListener`] for its VM's CID on each port it serves, so one
//! user's guest never reaches another user's session.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dsa_host_core::accept_wait::{Held, Hold, Release};
use dsa_host_core::adb_bridge::BridgeStream;
use dsa_transport::stream::{FramedConnection, RawStreamConnection, StreamSocket};
use dsa_transport::{Closer, Connection, Listener, TransportError};

/// Any CID: a listener bound to it accepts from every guest.
pub const VMADDR_CID_ANY: u32 = libc::VMADDR_CID_ANY;
/// This machine, through the vsock loopback transport (tests).
pub const VMADDR_CID_LOCAL: u32 = 1;

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn address(cid: u32, port: u32) -> libc::sockaddr_vm {
    // SAFETY: sockaddr_vm is plain data; zero is a valid starting value.
    let mut address: libc::sockaddr_vm = unsafe { zeroed() };
    address.svm_family = libc::AF_VSOCK as libc::sa_family_t;
    address.svm_cid = cid;
    address.svm_port = port;
    address
}

/// Turns a socket creation failure into `Unsupported` when the kernel has no vsock.
fn creation_error(error: io::Error) -> TransportError {
    match error.raw_os_error() {
        Some(libc::EAFNOSUPPORT) | Some(libc::EPROTONOSUPPORT) => TransportError::Unsupported(
            format!("this kernel has no vsock support ({error}); load the vhost_vsock module"),
        ),
        _ => error.into(),
    }
}

/// A connected vsock stream.
pub struct VsockStream {
    fd: OwnedFd,
    /// For a stream a [`VsockHub`] took: counted as held by the hub until this stream and
    /// every clone of it are gone, so a hub that ran out of descriptors hears when one is
    /// given back.
    held: Option<Arc<Hold>>,
}

impl VsockStream {
    fn socket() -> Result<OwnedFd, TransportError> {
        // SAFETY: plain socket creation; the result is checked.
        let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        let fd = check(fd).map_err(creation_error)?;
        // SAFETY: fd was just created and nothing else owns it.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Connects to `port` of the guest at `cid`, waiting at most `timeout`.
    pub fn connect(cid: u32, port: u32, timeout: Duration) -> io::Result<VsockStream> {
        let fd = VsockStream::socket().map_err(|e| io::Error::other(e.to_string()))?;
        set_nonblocking(fd.as_raw_fd(), true)?;
        let address = address(cid, port);
        // SAFETY: address is a valid sockaddr_vm of the size passed.
        let result = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&address as *const libc::sockaddr_vm).cast(),
                size_of::<libc::sockaddr_vm>() as libc::socklen_t,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(error);
            }
            let mut poll = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            let millis = timeout.as_millis().min(libc::c_int::MAX as u128) as libc::c_int;
            // SAFETY: one valid pollfd.
            if check(unsafe { libc::poll(&mut poll, 1, millis) })? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("vsock port {port} of the guest at {cid} did not answer"),
                ));
            }
            let mut status: libc::c_int = 0;
            let mut len = size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: SO_ERROR writes one c_int.
            check(unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    (&mut status as *mut libc::c_int).cast(),
                    &mut len,
                )
            })?;
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status));
            }
        }
        set_nonblocking(fd.as_raw_fd(), false)?;
        Ok(VsockStream { fd, held: None })
    }
}

fn set_nonblocking(fd: RawFd, nonblocking: bool) -> io::Result<()> {
    // SAFETY: F_GETFL/F_SETFL on a descriptor the caller owns.
    let flags = check(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
    let flags = if nonblocking {
        flags | libc::O_NONBLOCK
    } else {
        flags & !libc::O_NONBLOCK
    };
    // SAFETY: as above.
    check(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) })?;
    Ok(())
}

impl Read for VsockStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: buf is valid for buf.len() bytes.
        let read = unsafe { libc::recv(self.fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if read < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(read as usize)
    }
}

impl Write for VsockStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // MSG_NOSIGNAL: a closed peer is an error to report, not a SIGPIPE.
        // SAFETY: buf is valid for buf.len() bytes.
        let written = unsafe {
            libc::send(
                self.fd(),
                buf.as_ptr().cast(),
                buf.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if written < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(written as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl StreamSocket for VsockStream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        // A zero timeval means no timeout.
        let timeout = timeout.unwrap_or(Duration::ZERO);
        let value = libc::timeval {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_usec: timeout.subsec_micros() as libc::suseconds_t,
        };
        // SAFETY: the option value is a timeval that outlives the call.
        check(unsafe {
            libc::setsockopt(
                self.fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                (&value as *const libc::timeval).cast(),
                size_of::<libc::timeval>() as libc::socklen_t,
            )
        })?;
        Ok(())
    }

    fn shutdown(&mut self) {
        // SAFETY: shutting down an owned descriptor.
        unsafe { libc::shutdown(self.fd(), libc::SHUT_RDWR) };
    }

    fn try_clone(&self) -> io::Result<VsockStream> {
        Ok(VsockStream {
            fd: self.fd.try_clone()?,
            held: self.held.clone(),
        })
    }
}

impl BridgeStream for VsockStream {
    fn try_clone_stream(&self) -> io::Result<Box<dyn BridgeStream>> {
        Ok(Box::new(StreamSocket::try_clone(self)?))
    }

    fn shutdown_stream(&self) {
        // SAFETY: shutting down an owned descriptor; every handle on it sees the end.
        unsafe { libc::shutdown(self.fd(), libc::SHUT_RDWR) };
    }
}

/// Opens a plain byte stream to `port` of the guest at `cid`, such as its adbd for developer
/// mode's bridge.
pub fn connect_stream(cid: u32, port: u32, timeout: Duration) -> io::Result<Box<dyn BridgeStream>> {
    Ok(Box::new(VsockStream::connect(cid, port, timeout)?))
}

/// How many accepted connections may wait for their session.
const QUEUE: usize = 16;

/// The connections waiting for one guest's listener. The hub's thread fills it; the
/// listener's thread sleeps on it until a connection comes, the listener is replaced by a
/// newer one for the same guest, or its closer ends it.
struct Route {
    state: Mutex<RouteState>,
    changed: Condvar,
}

#[derive(Default)]
struct RouteState {
    streams: VecDeque<VsockStream>,
    /// A newer listener took the guest's connections.
    replaced: bool,
    /// The listener's closer was used.
    closed: bool,
}

impl Route {
    fn new() -> Arc<Route> {
        Arc::new(Route {
            state: Mutex::new(RouteState::default()),
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RouteState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands `stream` to the listener; a full queue means the session is not taking
    /// connections, and this one goes.
    fn offer(&self, stream: VsockStream) {
        let mut state = self.lock();
        if state.closed || state.replaced || state.streams.len() >= QUEUE {
            return;
        }
        state.streams.push_back(stream);
        drop(state);
        self.changed.notify_all();
    }

    fn end(&self, replaced: bool) {
        let mut state = self.lock();
        if replaced {
            state.replaced = true;
        } else {
            state.closed = true;
        }
        state.streams.clear();
        drop(state);
        self.changed.notify_all();
    }

    fn take(&self, timeout: Option<Duration>) -> Result<VsockStream, TransportError> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let mut state = self.lock();
        loop {
            if state.closed || state.replaced {
                return Err(TransportError::Closed);
            }
            if let Some(stream) = state.streams.pop_front() {
                return Ok(stream);
            }
            state = match deadline {
                None => self.changed.wait(state).unwrap_or_else(|e| e.into_inner()),
                Some(deadline) => {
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
        }
    }
}

/// One port of the host, served for every guest, each connection handed to its CID's listener.
pub struct VsockHub {
    port: u32,
    routes: Mutex<HashMap<u32, (u64, Arc<Route>)>>,
    generations: AtomicU64,
    /// The connections this hub took that are still open somewhere.
    held: Arc<Held>,
    /// The socket takes nothing more ([`VsockHub::end`]); set under the routes' lock.
    ended: AtomicBool,
}

/// The hubs [`VsockHub::shared`] made, by port.
fn shared_hubs() -> &'static Mutex<HashMap<u32, Arc<VsockHub>>> {
    static HUBS: OnceLock<Mutex<HashMap<u32, Arc<VsockHub>>>> = OnceLock::new();
    HUBS.get_or_init(Default::default)
}

/// What a failed `accept4` on a hub's socket means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptFailure {
    /// It concerns the one connection being taken, which is gone (it was aborted, or a
    /// network error Linux passes on from it): the next is taken at once. The next accept
    /// sleeps until one comes, so nothing spins.
    Connection,
    /// The process or the system ran out of what a new connection needs (descriptors,
    /// buffers, memory). The connection still waits in the socket, so trying again at once
    /// would fail again at once: the hub sleeps until a connection it routed ends.
    Resources,
    /// The socket itself cannot take connections any more.
    Socket,
}

/// Which [`AcceptFailure`] the error number `errno` of `accept4` is.
pub fn accept_failure(errno: Option<i32>) -> AcceptFailure {
    match errno {
        // accept(2): Linux passes the network errors already pending on the new connection
        // to the accept, to be taken like EAGAIN.
        Some(
            libc::EINTR
            | libc::EAGAIN
            | libc::ECONNABORTED
            | libc::EPROTO
            | libc::EPERM
            | libc::ENETDOWN
            | libc::ENOPROTOOPT
            | libc::EHOSTDOWN
            | libc::ENONET
            | libc::EHOSTUNREACH
            | libc::ENETUNREACH,
        ) => AcceptFailure::Connection,
        Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM) => {
            AcceptFailure::Resources
        }
        _ => AcceptFailure::Socket,
    }
}

impl VsockHub {
    /// Listens on `port` for connections addressed to `cid` (usually [`VMADDR_CID_ANY`]) and
    /// routes them from a thread of its own.
    pub fn bind(cid: u32, port: u32) -> Result<Arc<VsockHub>, TransportError> {
        let fd = VsockStream::socket()?;
        let address = address(cid, port);
        // SAFETY: address is a valid sockaddr_vm of the size passed.
        check(unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&address as *const libc::sockaddr_vm).cast(),
                size_of::<libc::sockaddr_vm>() as libc::socklen_t,
            )
        })?;
        // SAFETY: listening on a bound socket.
        check(unsafe { libc::listen(fd.as_raw_fd(), libc::SOMAXCONN) })?;
        let hub = Arc::new(VsockHub::new(port));
        let routing = Arc::clone(&hub);
        std::thread::Builder::new()
            .name(format!("dsa-vsock-{port}"))
            .spawn(move || routing.route(fd))
            .map_err(TransportError::from)?;
        Ok(hub)
    }

    fn new(port: u32) -> VsockHub {
        VsockHub {
            port,
            routes: Mutex::new(HashMap::new()),
            generations: AtomicU64::new(0),
            held: Held::new(),
            ended: AtomicBool::new(false),
        }
    }

    /// The hub of `port` for every guest, made on first use, and made again after the one
    /// before it ended.
    pub fn shared(port: u32) -> Result<Arc<VsockHub>, TransportError> {
        let mut hubs = shared_hubs().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hub) = hubs.get(&port) {
            return Ok(Arc::clone(hub));
        }
        let hub = VsockHub::bind(VMADDR_CID_ANY, port)?;
        hubs.insert(port, Arc::clone(&hub));
        Ok(hub)
    }

    pub fn port(&self) -> u32 {
        self.port
    }

    fn route(&self, fd: OwnedFd) {
        self.route_from(|| {
            // SAFETY: sockaddr_vm is plain data; accept4 fills it in.
            let mut peer: libc::sockaddr_vm = unsafe { zeroed() };
            let mut len = size_of::<libc::sockaddr_vm>() as libc::socklen_t;
            // SAFETY: the peer buffer is a sockaddr_vm of the length passed.
            let accepted = unsafe {
                libc::accept4(
                    fd.as_raw_fd(),
                    (&mut peer as *mut libc::sockaddr_vm).cast(),
                    &mut len,
                    libc::SOCK_CLOEXEC,
                )
            };
            if accepted < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: accept4 returned a descriptor nothing else owns.
            Ok((unsafe { OwnedFd::from_raw_fd(accepted) }, peer.svm_cid))
        });
    }

    /// Routes each connection `accept` takes (blocking until one comes), with the CID it came
    /// from, until the socket can take none any more. A failure that concerns one connection
    /// takes the next at once; one for want of descriptors sleeps until a connection this hub
    /// routed ends, and ends the hub when it routed none that is still open; a broken socket
    /// ends the hub. Nothing waits on a timer.
    fn route_from(&self, mut accept: impl FnMut() -> io::Result<(OwnedFd, u32)>) {
        loop {
            let mark = self.held.mark();
            let (fd, cid) = match accept() {
                Ok(accepted) => accepted,
                Err(error) => match accept_failure(error.raw_os_error()) {
                    AcceptFailure::Connection => continue,
                    AcceptFailure::Resources => {
                        eprintln!(
                            "vsock port {}: accepting failed: {error}; the connection waits until \
                             one this port carries ends",
                            self.port
                        );
                        match self.held.wait_for_release(mark) {
                            Release::Released => continue,
                            Release::Ended | Release::NothingHeld => {
                                self.end(&error);
                                return;
                            }
                        }
                    }
                    AcceptFailure::Socket => {
                        self.end(&error);
                        return;
                    }
                },
            };
            let stream = VsockStream {
                fd,
                held: Some(Arc::new(self.held.hold())),
            };
            let route = self
                .routes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&cid)
                .map(|(_, route)| Arc::clone(route));
            match route {
                Some(route) => route.offer(stream),
                None => eprintln!(
                    "vsock port {}: closed a connection from the guest at {cid}, which no \
                     session runs",
                    self.port
                ),
            }
        }
    }

    /// Ends the hub for good, after its socket failed with `error`: every listener hears it
    /// as the end of its connections at once, a listener asked for later ends at once too, and
    /// the next [`VsockHub::shared`] of the port binds it anew.
    fn end(&self, error: &io::Error) {
        eprintln!(
            "vsock port {}: no connection can be taken any more ({error}), so the sessions' \
             listeners on it end",
            self.port
        );
        let routes: Vec<Arc<Route>> = {
            let mut routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
            self.ended.store(true, Ordering::SeqCst);
            routes.drain().map(|(_, (_, route))| route).collect()
        };
        for route in routes {
            route.end(false);
        }
        let mut hubs = shared_hubs().lock().unwrap_or_else(|e| e.into_inner());
        if hubs
            .get(&self.port)
            .is_some_and(|hub| std::ptr::eq(Arc::as_ptr(hub), self))
        {
            hubs.remove(&self.port);
        }
    }

    /// Takes the connections that come from the guest at `cid`, framed (the control channel
    /// and the log port) or as plain bytes (`raw`, the file server). A listener registered
    /// for the same CID before is replaced. On a hub that has ended, the listener has ended
    /// too.
    pub fn listener(self: &Arc<Self>, cid: u32, raw: bool) -> CidListener {
        let route = Route::new();
        let generation = self.generations.fetch_add(1, Ordering::Relaxed);
        let replaced = {
            let mut routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
            if self.ended.load(Ordering::SeqCst) {
                route.end(false);
                None
            } else {
                routes.insert(cid, (generation, Arc::clone(&route)))
            }
        };
        // The listener this one replaces hears it at once.
        if let Some((_, old)) = replaced {
            old.end(true);
        }
        CidListener {
            hub: Arc::clone(self),
            cid,
            generation,
            raw,
            route,
        }
    }
}

/// The connections of one port that come from one guest.
pub struct CidListener {
    hub: Arc<VsockHub>,
    cid: u32,
    generation: u64,
    raw: bool,
    route: Arc<Route>,
}

impl CidListener {
    /// The next connection from this listener's guest as the plain stream, for a port the
    /// service passes on whole (the device ports, relayed to the user's device lender). Waits
    /// at most `timeout` (with no limit when `None`); `Closed` once a newer listener took the
    /// guest's connections or the closer was used.
    pub fn accept_stream(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<VsockStream, TransportError> {
        self.route.take(timeout)
    }
}

impl Listener for CidListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let stream = self.route.take(timeout)?;
        Ok(if self.raw {
            Box::new(RawStreamConnection::new(stream))
        } else {
            Box::new(FramedConnection::new(stream))
        })
    }

    fn closer(&self) -> Closer {
        let route = Arc::clone(&self.route);
        Closer::new(move || route.end(false))
    }
}

impl Drop for CidListener {
    fn drop(&mut self) {
        let mut routes = self.hub.routes.lock().unwrap_or_else(|e| e.into_inner());
        // Only its own route: a newer listener for the same guest keeps its own.
        if routes
            .get(&self.cid)
            .is_some_and(|(generation, _)| *generation == self.generation)
        {
            routes.remove(&self.cid);
        }
    }
}

#[cfg(test)]
mod tests {
    //! The hub's accept loop after `accept4` fails, with the accepts answered by the test: the
    //! hub once slept 500 ms after any failure it did not know and tried again, for ever.

    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;

    use super::*;

    /// How long a test waits for what comes at once before it calls the hub stuck.
    const WAIT: Duration = Duration::from_secs(10);

    fn failed(errno: i32) -> io::Result<(OwnedFd, u32)> {
        Err(io::Error::from_raw_os_error(errno))
    }

    fn closed(listener: &mut CidListener) -> bool {
        matches!(
            listener.accept(Some(Duration::ZERO)),
            Err(TransportError::Closed)
        )
    }

    #[test]
    fn nfr5_failures_are_told_apart_by_what_they_concern() {
        for errno in [
            libc::ECONNABORTED,
            libc::EPROTO,
            libc::EINTR,
            libc::ENETUNREACH,
        ] {
            assert_eq!(
                accept_failure(Some(errno)),
                AcceptFailure::Connection,
                "{errno}"
            );
        }
        for errno in [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM] {
            assert_eq!(
                accept_failure(Some(errno)),
                AcceptFailure::Resources,
                "{errno}"
            );
        }
        for errno in [
            Some(libc::EBADF),
            Some(libc::EINVAL),
            Some(libc::ENOTSOCK),
            None,
        ] {
            assert_eq!(accept_failure(errno), AcceptFailure::Socket, "{errno:?}");
        }
    }

    #[test]
    fn nfr5_a_hub_out_of_descriptors_with_no_connection_open_ends_its_listeners_instead_of_trying_again(
    ) {
        let hub = Arc::new(VsockHub::new(1));
        let mut listener = hub.listener(7, false);
        let mut asked = 0;
        hub.route_from(|| {
            asked += 1;
            failed(libc::EMFILE)
        });
        // No connection it routed is open to give a descriptor back: the hub ends rather than
        // asking the socket again.
        assert_eq!(asked, 1);
        assert!(closed(&mut listener));
        // A listener asked for later has ended too.
        assert!(closed(&mut hub.listener(8, false)));
    }

    #[test]
    fn nfr5_a_hub_takes_the_next_connection_at_once_and_waits_for_one_it_routed_to_end_when_out_of_descriptors(
    ) {
        let hub = Arc::new(VsockHub::new(2));
        let mut listener = hub.listener(7, true);
        let (answer, answers) = mpsc::channel::<io::Result<(OwnedFd, u32)>>();
        let (asking, asked) = mpsc::channel();
        let routing = Arc::clone(&hub);
        let thread = std::thread::spawn(move || {
            routing.route_from(move || {
                let _ = asking.send(());
                answers.recv().unwrap_or_else(|_| failed(libc::EBADF))
            })
        });
        // A failure of the connection being taken: the next is taken at once.
        asked.recv_timeout(WAIT).unwrap();
        answer.send(failed(libc::ECONNABORTED)).unwrap();
        asked.recv_timeout(WAIT).unwrap();
        answer.send(failed(libc::EPROTO)).unwrap();
        asked.recv_timeout(WAIT).unwrap();
        let (ours, _theirs) = UnixStream::pair().unwrap();
        answer.send(Ok((OwnedFd::from(ours), 7))).unwrap();
        let connection = listener.accept(Some(WAIT)).unwrap();
        assert_eq!(hub.held.count(), 1);
        // Out of descriptors while that connection is open: the hub asks again once it ends.
        asked.recv_timeout(WAIT).unwrap();
        answer.send(failed(libc::EMFILE)).unwrap();
        drop(connection);
        asked.recv_timeout(WAIT).unwrap();
        assert_eq!(hub.held.count(), 0);
        // A broken socket ends the hub and its listeners.
        answer.send(failed(libc::EBADF)).unwrap();
        thread.join().unwrap();
        assert!(closed(&mut listener));
    }
}
