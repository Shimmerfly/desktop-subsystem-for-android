//! The control channel over Hyper-V sockets (`AF_HYPERV`).
//!
//! The WSL VM is a Hyper-V partition. Inside it the guest uses vsock; on the host the same
//! connection is a Hyper-V socket addressed by the VM's ID and a service ID, where vsock
//! port `p` maps to the service ID [`Guid::vsock_service`]`(p)`.
//!
//! Framing is the shared [`FramedConnection`]; this module only opens sockets.

use std::io::{self, Read, Write};
use std::mem::{size_of, zeroed};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use dsa_transport::stream::{
    accept_when_ready, FramedConnection, RawStreamConnection, Readiness, StreamSocket,
};
use dsa_transport::{Closer, Connection, Connector, Listener, TransportError};
use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
use windows_sys::Win32::Networking::WinSock::{
    accept, bind, closesocket, connect, listen, recv, send, setsockopt, shutdown, socket,
    WSADuplicateSocketW, WSAEnumNetworkEvents, WSAEventSelect, WSAGetLastError,
    WSAGetOverlappedResult, WSAPoll, WSASend, WSASocketW, WSAStartup, FD_ACCEPT, FD_CLOSE, FD_READ,
    FROM_PROTOCOL_INFO, INVALID_SOCKET, POLLWRNORM, SD_BOTH, SOCKADDR, SOCKET, SOCKET_ERROR,
    SOCK_STREAM, SOMAXCONN, WSABUF, WSADATA, WSAEAFNOSUPPORT, WSAEPROTONOSUPPORT,
    WSAESOCKTNOSUPPORT, WSAEVENT, WSAEWOULDBLOCK, WSANETWORKEVENTS, WSAPOLLFD, WSAPROTOCOL_INFOW,
    WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSA_IO_PENDING,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::System::IO::{CancelIoEx, OVERLAPPED};

use crate::guid::Guid;
use crate::pipe::{new_event, OwnedHandle};
use crate::stop_event::{StopEvent, Woken};

/// The Hyper-V socket address family.
const AF_HYPERV: i32 = 34;
/// The only protocol of `AF_HYPERV`.
const HV_PROTOCOL_RAW: i32 = 1;
/// Socket option (level `HV_PROTOCOL_RAW`): connect timeout in milliseconds.
const HVSOCKET_CONNECT_TIMEOUT: i32 = 1;

/// `SOCKADDR_HV` from `hvsocket.h`.
#[repr(C)]
struct SockaddrHv {
    family: u16,
    reserved: u16,
    vm_id: Guid,
    service_id: Guid,
}

fn sockaddr(vm_id: Guid, service_id: Guid) -> SockaddrHv {
    SockaddrHv {
        family: AF_HYPERV as u16,
        reserved: 0,
        vm_id,
        service_id,
    }
}

pub(crate) fn winsock_startup() -> io::Result<()> {
    static RESULT: OnceLock<i32> = OnceLock::new();
    let result = *RESULT.get_or_init(|| {
        // SAFETY: WSADATA is plain data that WSAStartup fills in.
        let mut data: WSADATA = unsafe { zeroed() };
        // SAFETY: no preconditions; the reference count it takes is never released, which
        // is what a process that keeps sockets until exit wants.
        unsafe { WSAStartup(0x0202, &mut data) }
    });
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result))
    }
}

fn last_error() -> io::Error {
    // SAFETY: no preconditions.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

/// Turns a socket creation failure into `Unsupported` when the machine has no Hyper-V
/// sockets, so callers can tell "not here" from "broken".
fn creation_error(error: io::Error) -> TransportError {
    match error.raw_os_error() {
        Some(code)
            if code == WSAEAFNOSUPPORT
                || code == WSAEPROTONOSUPPORT
                || code == WSAESOCKTNOSUPPORT =>
        {
            TransportError::Unsupported(format!(
                "this machine has no Hyper-V sockets ({error}); the Virtual Machine Platform \
                 feature that WSL 2 needs provides them"
            ))
        }
        _ => error.into(),
    }
}

/// The events a socket's waits sleep on: Winsock signals `ready` (through `WSAEventSelect`)
/// when the socket has a connection to accept, bytes to read or was closed, and the closer
/// sets `stop`.
struct SocketEvents {
    ready: OwnedHandle,
    stop: Arc<StopEvent>,
}

/// An owned Hyper-V socket.
///
/// A listener's and a connection's waits sleep in [`StopEvent::wait_with`] on the socket's
/// `WSAEventSelect` event and the closer's event, so another thread can end them at once:
/// Winsock does not wake a thread blocked on a socket when another shuts it down. Read
/// timeouts are that same wait, not `SO_RCVTIMEO`: when an `SO_RCVTIMEO` timeout expires on a
/// Hyper-V socket the connection is aborted, and a timeout has to leave the connection
/// usable. A socket with events is non-blocking, which `WSAEventSelect` sets.
struct HvSocket {
    raw: SOCKET,
    read_timeout: Option<Duration>,
    /// `None` for a plain blocking byte stream (developer mode's adb bridge) and for the
    /// second handle a sender writes on.
    events: Option<SocketEvents>,
    /// What the connection's closer sets, which ends a write that waits for the peer to take
    /// what was sent too. The second handle has the first one's; `None` for a plain stream.
    stop: Option<Arc<StopEvent>>,
}

impl HvSocket {
    fn new() -> Result<HvSocket, TransportError> {
        winsock_startup().map_err(creation_error)?;
        // SAFETY: plain socket creation; the result is checked.
        let raw = unsafe { socket(AF_HYPERV, SOCK_STREAM, HV_PROTOCOL_RAW) };
        if raw == INVALID_SOCKET {
            return Err(creation_error(last_error()));
        }
        Ok(HvSocket::from_raw(raw))
    }

    fn from_raw(raw: SOCKET) -> HvSocket {
        // Winsock sockets are inheritable. A process this one starts (the window manager's
        // graphics renderer, its app windows) would otherwise hold a copy of each, and a
        // listener's copy keeps its address bound after this process closes it, so the same
        // port cannot listen again when Android restarts in the same VM.
        // SAFETY: raw is a socket this process owns; a socket is a kernel handle.
        unsafe { SetHandleInformation(raw as HANDLE, HANDLE_FLAG_INHERIT, 0) };
        HvSocket {
            raw,
            read_timeout: None,
            events: None,
            stop: None,
        }
    }

    /// Has Winsock signal an event of this socket's own for `network_events` (which also
    /// makes the socket non-blocking), replacing any selection it inherited from its
    /// listener.
    fn select_events(&mut self, network_events: u32) -> io::Result<()> {
        let ready = new_event()?;
        let stop = StopEvent::new()?;
        // SAFETY: an owned socket and a valid event handle, which outlives the selection:
        // the socket is closed before the event (fields drop after `Drop::drop`).
        if unsafe { WSAEventSelect(self.raw, ready.0 as WSAEVENT, network_events as i32) }
            == SOCKET_ERROR
        {
            return Err(last_error());
        }
        self.stop = Some(Arc::clone(&stop));
        self.events = Some(SocketEvents { ready, stop });
        Ok(())
    }

    /// Waits for the socket's selected events, the closer, or `timeout`.
    fn wait(&self, timeout: Option<Duration>) -> io::Result<Readiness> {
        let Some(events) = &self.events else {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        };
        match events.stop.wait_with(events.ready.0, timeout)? {
            Woken::Stopped => Ok(Readiness::Closed),
            Woken::TimedOut => Ok(Readiness::TimedOut),
            Woken::Signalled => {
                // Reads and resets the event, so the next wait sleeps until something new.
                // SAFETY: zero is a valid WSANETWORKEVENTS; the call fills it in.
                let mut happened: WSANETWORKEVENTS = unsafe { zeroed() };
                // SAFETY: the socket and the event selected for it.
                if unsafe {
                    WSAEnumNetworkEvents(self.raw, events.ready.0 as WSAEVENT, &mut happened)
                } == SOCKET_ERROR
                {
                    return Err(last_error());
                }
                Ok(Readiness::Ready)
            }
        }
    }

    fn stopped(&self) -> bool {
        self.stop.as_ref().is_some_and(|stop| stop.is_set())
    }

    /// Writes some of `buf` once the peer takes it, or until `stop` is set: a peer that takes
    /// nothing any more would otherwise hold the writing thread for ever, as nothing about the
    /// socket changes. The write is an overlapped one, as Winsock ends no other that is under
    /// way: waiting for room with `WSAEventSelect` would take the reader's selection, which
    /// the handles of one socket share, and `WSAPoll` waits for sockets alone.
    fn write_until(&self, buf: &[u8], stop: &StopEvent) -> io::Result<usize> {
        let event = new_event()?;
        // SAFETY: OVERLAPPED is plain data; zero is its documented initial state.
        let mut overlapped: OVERLAPPED = unsafe { zeroed() };
        overlapped.hEvent = event.0;
        let piece = WSABUF {
            len: buf.len().min(u32::MAX as usize) as u32,
            buf: buf.as_ptr().cast_mut(),
        };
        // SAFETY: the buffer, which Winsock only reads, the event and the OVERLAPPED outlive
        // the write, whose end is waited for below.
        let started = unsafe {
            WSASend(
                self.raw,
                &piece,
                1,
                std::ptr::null_mut(),
                0,
                &mut overlapped,
                None,
            )
        };
        let mut stopped = false;
        if started == SOCKET_ERROR {
            let error = last_error();
            if error.raw_os_error() != Some(WSA_IO_PENDING) {
                return Err(error);
            }
            let woken = stop.wait_with(event.0, None);
            if !matches!(woken, Ok(Woken::Signalled)) {
                stopped = true;
                // SAFETY: cancels exactly this write; its end is waited for below.
                unsafe { CancelIoEx(self.raw as HANDLE, &overlapped) };
            }
        }
        let (mut written, mut flags) = (0u32, 0u32);
        // SAFETY: waits until the write has ended, so nothing uses the buffer or the
        // OVERLAPPED after this.
        let ended =
            unsafe { WSAGetOverlappedResult(self.raw, &overlapped, &mut written, 1, &mut flags) };
        if stopped {
            return Err(io::Error::from(io::ErrorKind::ConnectionAborted));
        }
        if ended == 0 {
            return Err(last_error());
        }
        Ok(written as usize)
    }

    /// Waits until a plain stream's socket can take more bytes; the wait sleeps until there is
    /// room.
    fn wait_writable(&self) -> io::Result<()> {
        let mut poll = WSAPOLLFD {
            fd: self.raw,
            events: POLLWRNORM,
            revents: 0,
        };
        // SAFETY: one valid WSAPOLLFD; -1 waits until the socket is writable or fails.
        if unsafe { WSAPoll(&mut poll, 1, -1) } == SOCKET_ERROR {
            return Err(last_error());
        }
        Ok(())
    }

    fn set_option_u32(&self, level: i32, name: i32, value: u32) -> io::Result<()> {
        let bytes = value.to_ne_bytes();
        // SAFETY: the option value is a 4-byte buffer that outlives the call.
        let result =
            unsafe { setsockopt(self.raw, level, name, bytes.as_ptr(), bytes.len() as i32) };
        if result == SOCKET_ERROR {
            return Err(last_error());
        }
        Ok(())
    }

    /// Readies a connected socket for framed use: its reads wait on its own events.
    fn into_connection(mut self) -> io::Result<HvSocket> {
        self.select_events(FD_READ | FD_CLOSE)?;
        Ok(self)
    }

    /// Accepts the next waiting connection, which `accept_when_ready` asks for once the
    /// listener's event says one may be there.
    fn try_accept(&self) -> io::Result<HvSocket> {
        // SAFETY: the peer address is not requested.
        let raw = unsafe { accept(self.raw, std::ptr::null_mut(), std::ptr::null_mut()) };
        if raw == INVALID_SOCKET {
            Err(last_error())
        } else {
            Ok(HvSocket::from_raw(raw))
        }
    }
}

fn would_block(error: &io::Error) -> bool {
    error.raw_os_error() == Some(WSAEWOULDBLOCK)
}

impl Drop for HvSocket {
    fn drop(&mut self) {
        // SAFETY: the socket is owned and closed exactly once.
        unsafe { closesocket(self.raw) };
    }
}

impl Read for HvSocket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(i32::MAX as usize) as i32;
        if self.events.is_none() {
            // A plain blocking stream.
            // SAFETY: buf is valid for len bytes.
            let read = unsafe { recv(self.raw, buf.as_mut_ptr(), len, 0) };
            if read == SOCKET_ERROR {
                return Err(last_error());
            }
            return Ok(read as usize);
        }
        loop {
            // A closed connection reads as end of stream from then on.
            if self.stopped() {
                return Ok(0);
            }
            // SAFETY: buf is valid for len bytes.
            let read = unsafe { recv(self.raw, buf.as_mut_ptr(), len, 0) };
            if read != SOCKET_ERROR {
                return Ok(read as usize);
            }
            let error = last_error();
            if !would_block(&error) {
                return Err(error);
            }
            match self.wait(self.read_timeout)? {
                Readiness::Ready => {}
                Readiness::Closed => return Ok(0),
                Readiness::TimedOut => return Err(io::Error::from(io::ErrorKind::TimedOut)),
            }
        }
    }
}

impl Write for HvSocket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len().min(i32::MAX as usize) as i32;
        loop {
            if self.stopped() {
                return Err(io::Error::from(io::ErrorKind::ConnectionAborted));
            }
            // SAFETY: buf is valid for len bytes.
            let written = unsafe { send(self.raw, buf.as_ptr(), len, 0) };
            if written != SOCKET_ERROR {
                return Ok(written as usize);
            }
            let error = last_error();
            if !would_block(&error) {
                return Err(error);
            }
            // Non-blocking through its events, and the peer has not taken what was sent.
            match &self.stop {
                Some(stop) => return self.write_until(buf, stop),
                None => self.wait_writable()?,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl StreamSocket for HvSocket {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.read_timeout = timeout;
        Ok(())
    }

    fn shutdown(&mut self) {
        // SAFETY: shutting down an owned socket.
        unsafe { shutdown(self.raw, SD_BOTH) };
    }

    fn try_clone(&self) -> io::Result<HvSocket> {
        // SAFETY: an all-zero WSAPROTOCOL_INFOW is a valid out-parameter.
        let mut info: WSAPROTOCOL_INFOW = unsafe { zeroed() };
        // SAFETY: duplicating an owned socket into this same process.
        if unsafe { WSADuplicateSocketW(self.raw, GetCurrentProcessId(), &mut info) }
            == SOCKET_ERROR
        {
            return Err(last_error());
        }
        // SAFETY: info describes the socket duplicated above.
        let raw = unsafe {
            WSASocketW(
                FROM_PROTOCOL_INFO,
                FROM_PROTOCOL_INFO,
                FROM_PROTOCOL_INFO,
                &info,
                0,
                WSA_FLAG_NO_HANDLE_INHERIT | WSA_FLAG_OVERLAPPED,
            )
        };
        if raw == INVALID_SOCKET {
            return Err(last_error());
        }
        // The second handle only sends; a `WSAEventSelect` on it would replace the reader's.
        Ok(HvSocket {
            raw,
            read_timeout: self.read_timeout,
            events: None,
            stop: self.stop.clone(),
        })
    }

    fn closer(&self) -> io::Result<Closer> {
        match &self.events {
            Some(events) => Ok(events.stop.closer()),
            None => Err(io::Error::from(io::ErrorKind::Unsupported)),
        }
    }
}

/// Listens for connections from a VM (or from the host, with [`Guid::LOOPBACK`]).
pub struct HvSocketListener {
    socket: HvSocket,
}

impl HvSocketListener {
    /// Listens on `service_id` for connections from the partition `vm_id`.
    pub fn bind(vm_id: Guid, service_id: Guid) -> Result<HvSocketListener, TransportError> {
        let mut socket = HvSocket::new()?;
        let address = sockaddr(vm_id, service_id);
        // SAFETY: address is a valid SOCKADDR_HV of the size passed.
        let bound = unsafe {
            bind(
                socket.raw,
                &address as *const SockaddrHv as *const SOCKADDR,
                size_of::<SockaddrHv>() as i32,
            )
        };
        if bound == SOCKET_ERROR {
            return Err(last_error().into());
        }
        // SAFETY: listening on a bound socket.
        if unsafe { listen(socket.raw, SOMAXCONN as i32) } == SOCKET_ERROR {
            return Err(last_error().into());
        }
        // Accepting waits on the event Winsock signals when a connection comes.
        socket.select_events(FD_ACCEPT)?;
        Ok(HvSocketListener { socket })
    }

    fn accept_socket(&mut self, timeout: Option<Duration>) -> Result<HvSocket, TransportError> {
        let socket = &self.socket;
        // The new socket's events are selected as part of taking it, so a client that left
        // in between is dropped and the listener goes on waiting.
        accept_when_ready(
            timeout,
            || socket.try_accept().and_then(HvSocket::into_connection),
            |timeout| socket.wait(timeout),
        )
    }

    fn listener_closer(&self) -> Closer {
        match &self.socket.events {
            Some(events) => events.stop.closer(),
            None => unreachable!("bind selects the listener's events"),
        }
    }
}

impl Listener for HvSocketListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let accepted = self.accept_socket(timeout)?;
        Ok(Box::new(FramedConnection::new(accepted)))
    }

    fn closer(&self) -> Closer {
        self.listener_closer()
    }
}

/// Listens on Hyper-V sockets and yields [RawStreamConnection]s without framing.
pub struct RawHvSocketListener {
    listener: HvSocketListener,
}

impl RawHvSocketListener {
    /// Listens on service_id for connections from the partition m_id.
    pub fn bind(vm_id: Guid, service_id: Guid) -> Result<RawHvSocketListener, TransportError> {
        Ok(RawHvSocketListener {
            listener: HvSocketListener::bind(vm_id, service_id)?,
        })
    }
}

impl Listener for RawHvSocketListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let accepted = self.listener.accept_socket(timeout)?;
        Ok(Box::new(RawStreamConnection::new(accepted)))
    }

    fn closer(&self) -> Closer {
        self.listener.listener_closer()
    }
}

impl dsa_host_core::adb_bridge::BridgeStream for HvSocket {
    fn try_clone_stream(&self) -> io::Result<Box<dyn dsa_host_core::adb_bridge::BridgeStream>> {
        Ok(Box::new(StreamSocket::try_clone(self)?))
    }

    fn shutdown_stream(&self) {
        // SAFETY: shutting down an owned socket.
        unsafe { shutdown(self.raw, SD_BOTH) };
    }
}

/// Opens a plain byte stream (no framing) to a service in a VM, such as the guest's adbd for
/// developer mode's bridge.
pub fn connect_stream(
    vm_id: Guid,
    service_id: Guid,
    timeout: Duration,
) -> io::Result<Box<dyn dsa_host_core::adb_bridge::BridgeStream>> {
    let socket = HvSocket::new().map_err(|error| io::Error::other(error.to_string()))?;
    let millis = timeout.as_millis().clamp(1, u32::MAX as u128) as u32;
    socket.set_option_u32(HV_PROTOCOL_RAW, HVSOCKET_CONNECT_TIMEOUT, millis)?;
    let address = sockaddr(vm_id, service_id);
    // SAFETY: address is a valid SOCKADDR_HV of the size passed.
    let connected = unsafe {
        connect(
            socket.raw,
            &address as *const SockaddrHv as *const SOCKADDR,
            size_of::<SockaddrHv>() as i32,
        )
    };
    if connected == SOCKET_ERROR {
        return Err(last_error());
    }
    Ok(Box::new(socket))
}

/// Connects to a service in a VM (or on the host, with [`Guid::LOOPBACK`]).
pub struct HvSocketConnector {
    pub vm_id: Guid,
    pub service_id: Guid,
}

impl Connector for HvSocketConnector {
    fn connect(&mut self, timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        let socket = HvSocket::new()?;
        let millis = timeout.as_millis().clamp(1, u32::MAX as u128) as u32;
        socket.set_option_u32(HV_PROTOCOL_RAW, HVSOCKET_CONNECT_TIMEOUT, millis)?;
        let address = sockaddr(self.vm_id, self.service_id);
        // SAFETY: address is a valid SOCKADDR_HV of the size passed.
        let connected = unsafe {
            connect(
                socket.raw,
                &address as *const SockaddrHv as *const SOCKADDR,
                size_of::<SockaddrHv>() as i32,
            )
        };
        if connected == SOCKET_ERROR {
            return Err(last_error().into());
        }
        Ok(Box::new(FramedConnection::new(socket.into_connection()?)))
    }
}
