//! The local API over a Windows named pipe.
//!
//! The service creates the pipe with a security descriptor that decides who may open it,
//! and learns each client's user by impersonating the client for a moment and reading the
//! thread token's user SID. It never trusts a user named in a message.
//!
//! I/O is overlapped so that accepting and reading can time out, which the shared framing
//! needs; a timed-out read is cancelled and leaves the connection usable.

use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dsa_transport::local::{LocalListener, Peer};
use dsa_transport::stream::{FramedConnection, RawStreamConnection, StreamSocket};
use dsa_transport::{Closer, Connection, Connector, Listener, TransportError};

use dsx_files::folder::Passing;
use dsx_process::contain::Container;

use crate::stop_event::{StopEvent, Woken};
pub use dsx_base::user::current_user_sid;
pub use dsx_base::user::{process_user_sid as process_sid, token_user_sid, OwnedHandle};
use windows_sys::Win32::Foundation::{
    DuplicateHandle, LocalFree, DUPLICATE_SAME_ACCESS, ERROR_BROKEN_PIPE, ERROR_CANNOT_IMPERSONATE,
    ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, DuplicateToken, RevertToSelf, SecurityIdentification,
    WinBuiltinAdministratorsSid, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_DUPLICATE,
    TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeInfo, GetNamedPipeServerProcessId, ImpersonateNamedPipeClient, WaitNamedPipeW,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_SERVER_END, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentThread, OpenEventW, OpenProcess, OpenProcessToken,
    OpenThreadToken, ResetEvent, SetEvent, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// Only SYSTEM and interactively signed-in users may open the pipe; the service then
/// checks which user each client is.
pub const DEFAULT_PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)";

const BUFFER_SIZE: u32 = 64 * 1024;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// `\\.\pipe\<name>`.
pub fn pipe_path(name: &str) -> String {
    format!(r"\\.\pipe\{name}")
}

pub use dsx_base::wait::new_event;

pub fn millis(timeout: Option<Duration>) -> u32 {
    match timeout {
        None => u32::MAX, // INFINITE
        Some(timeout) => timeout.as_millis().clamp(1, u32::MAX as u128 - 1) as u32,
    }
}

/// Whether `error` means the other end of the pipe is gone.
fn is_closed_pipe(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA)
    )
}

/// One end of a connected pipe.
pub struct PipeStream {
    /// `None` once shut down: closing the handle is what lets the peer read end of stream
    /// after the data already in the pipe.
    handle: Option<OwnedHandle>,
    event: OwnedHandle,
    read_timeout: Option<Duration>,
    /// Set by the connection's closer: a wait in progress ends at once, and every later
    /// operation reports the connection closed.
    stop: Arc<StopEvent>,
}

/// What an operation reports once the closer was used: the read side turns it into end of
/// stream, the write side into a closed connection.
fn closed_by_closer() -> io::Error {
    io::Error::from(io::ErrorKind::ConnectionAborted)
}

impl PipeStream {
    /// The process at the other end, which opened the pipe.
    fn client_process(&self) -> io::Result<u32> {
        let handle = self.handle.as_ref().ok_or(io::ErrorKind::NotConnected)?;
        let mut process = 0;
        // SAFETY: a connected instance and an out pointer.
        if unsafe { GetNamedPipeClientProcessId(handle.0, &mut process) } == 0 {
            return Err(last_error());
        }
        Ok(process)
    }

    pub fn new(handle: OwnedHandle) -> io::Result<PipeStream> {
        PipeStream::with_stop(handle, StopEvent::new()?)
    }

    /// A stream whose waits end when `stop` is set, as they do when its closer is used, for a
    /// thread that already sleeps on that event for another reason.
    pub fn with_stop(handle: OwnedHandle, stop: Arc<StopEvent>) -> io::Result<PipeStream> {
        Ok(PipeStream {
            handle: Some(handle),
            event: new_event()?,
            read_timeout: None,
            stop,
        })
    }

    /// The pipe itself, to be given to another process. Dropping it closes this process's end.
    fn into_handle(mut self) -> Option<OwnedHandle> {
        self.handle.take()
    }

    /// Runs one overlapped read or write and waits for it, at most `timeout`, or until the
    /// closer is used.
    fn overlapped(
        &mut self,
        timeout: Option<Duration>,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        let handle = match &self.handle {
            Some(handle) => handle.0,
            None => return Err(io::Error::from(io::ErrorKind::NotConnected)),
        };
        if self.stop.is_set() {
            return Err(closed_by_closer());
        }
        // SAFETY: OVERLAPPED is plain data; zero is its documented initial state.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = self.event.0;
        let mut transferred = 0u32;
        if start(handle, &mut overlapped) == 0 {
            let error = last_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
            let woken = self.stop.wait_with(self.event.0, timeout)?;
            if woken != Woken::Signalled {
                // SAFETY: cancels exactly this operation, then waits for it to finish so the
                // OVERLAPPED and the buffer are no longer in use.
                let finished = unsafe {
                    CancelIoEx(handle, &overlapped);
                    GetOverlappedResult(handle, &overlapped, &mut transferred, 1)
                };
                // The operation may have completed just before the cancel; its bytes count.
                if finished != 0 && transferred > 0 {
                    return Ok(transferred as usize);
                }
                return Err(match woken {
                    Woken::Stopped => closed_by_closer(),
                    _ => io::Error::from(io::ErrorKind::TimedOut),
                });
            }
        }
        // SAFETY: the operation has completed.
        if unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 0) } == 0 {
            return Err(last_error());
        }
        Ok(transferred as usize)
    }
}

/// The pipe, for what asks Windows about the process at its other end, such as taking the
/// memory a kernel process lends on it (`dsx_kernel::links::lent`). Null once shut down, which
/// every such call refuses.
impl std::os::windows::io::AsHandle for PipeStream {
    fn as_handle(&self) -> std::os::windows::io::BorrowedHandle<'_> {
        let raw = self
            .handle
            .as_ref()
            .map_or(std::ptr::null_mut(), |handle| handle.0);
        // SAFETY: the handle is this stream's and stays open while the borrow lasts; a null
        // handle is a valid borrowed handle that no call accepts.
        unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(raw as _) }
    }
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(u32::MAX as usize) as u32;
        let ptr = buf.as_mut_ptr();
        let timeout = self.read_timeout;
        match self.overlapped(timeout, |handle, overlapped| {
            // SAFETY: the buffer outlives the operation, which `overlapped` waits for.
            unsafe { ReadFile(handle, ptr, len, std::ptr::null_mut(), overlapped) }
        }) {
            // A closed pipe, or one its closer ended, reads as end of stream, like a socket.
            Err(error)
                if is_closed_pipe(&error) || error.kind() == io::ErrorKind::ConnectionAborted =>
            {
                Ok(0)
            }
            other => other,
        }
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len().min(u32::MAX as usize) as u32;
        let ptr = buf.as_ptr();
        self.overlapped(None, |handle, overlapped| {
            // SAFETY: the buffer outlives the operation, which `overlapped` waits for.
            unsafe { WriteFile(handle, ptr, len, std::ptr::null_mut(), overlapped) }
        })
        .map_err(|error| {
            // Writing to a pipe the peer has closed reports a closed connection.
            if is_closed_pipe(&error) {
                io::Error::from(io::ErrorKind::BrokenPipe)
            } else {
                error
            }
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl StreamSocket for PipeStream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.read_timeout = timeout;
        Ok(())
    }

    fn shutdown(&mut self) {
        // Closing, rather than DisconnectNamedPipe, keeps what is already in the pipe
        // readable by the peer, which then reads end of stream. Nothing is pending here:
        // every operation is waited for before it returns.
        self.handle = None;
    }

    /// A second handle on the same pipe, with its own event, so one thread can write while
    /// another waits in a read. The closer ends what waits on either. The peer reads end of stream once every handle is closed.
    fn try_clone(&self) -> io::Result<PipeStream> {
        let handle = match &self.handle {
            Some(handle) => handle.0,
            None => return Err(io::Error::from(io::ErrorKind::NotConnected)),
        };
        let mut copy: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates a handle of this process into this process.
        let duplicated = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle,
                GetCurrentProcess(),
                &mut copy,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if duplicated == 0 {
            return Err(last_error());
        }
        PipeStream::with_stop(OwnedHandle(copy), Arc::clone(&self.stop))
    }

    /// Sets the stream's own stop event, which the read waiting on it wakes for at once.
    fn closer(&self) -> io::Result<Closer> {
        Ok(self.stop.closer())
    }

    /// The process at the other end, as Windows names it: the one that opened the pipe, from
    /// the server's end, and the one that serves it, from the client's.
    fn peer_process(&self) -> Option<u32> {
        let handle = self.handle.as_ref()?.0;
        let mut flags = 0;
        // SAFETY: an open pipe and an out pointer; the rest is not asked for.
        let known = unsafe {
            GetNamedPipeInfo(
                handle,
                &mut flags,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if known == 0 {
            return None;
        }
        if flags & PIPE_SERVER_END != 0 {
            return self.client_process().ok();
        }
        let mut process = 0;
        // SAFETY: a connected pipe and an out pointer.
        (unsafe { GetNamedPipeServerProcessId(handle, &mut process) } != 0).then_some(process)
    }
}

/// Reads the user SID of the client on `pipe` by impersonating it for a moment.
///
/// Windows may refuse to impersonate before anything has been read from the pipe; then the
/// user is read from the client process's token instead, which the service, running as
/// SYSTEM, may always open.
fn client_sid(pipe: HANDLE) -> io::Result<(String, bool)> {
    // SAFETY: a connected pipe; impersonation is undone below on every path.
    if unsafe { ImpersonateNamedPipeClient(pipe) } == 0 {
        let error = last_error();
        if error.raw_os_error() == Some(ERROR_CANNOT_IMPERSONATE as i32) {
            return client_process_sid(pipe);
        }
        return Err(error);
    }
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the current thread's impersonation token, checked against our own access.
    let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) };
    let open_error = last_error();
    // SAFETY: ends the impersonation started above.
    unsafe { RevertToSelf() };
    if opened == 0 {
        return Err(open_error);
    }
    let token = OwnedHandle(token);
    // The thread's token is an impersonation token, which a membership check takes as it is.
    Ok((token_user_sid(&token)?, is_administrator(token.0)))
}

/// Whether `token` (an impersonation or identification token) is a member of
/// BUILTIN\Administrators. A token that UAC filtered has that group for deny only, so this
/// is true for an elevated process only.
fn is_administrator(token: HANDLE) -> bool {
    let mut sid = [0u8; 68];
    let mut size = sid.len() as u32;
    // SAFETY: the buffer holds `size` bytes, enough for any SID.
    if unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            std::ptr::null_mut(),
            sid.as_mut_ptr().cast(),
            &mut size,
        )
    } == 0
    {
        return false;
    }
    let mut member = 0;
    // SAFETY: a valid token and SID.
    let checked = unsafe { CheckTokenMembership(token, sid.as_mut_ptr().cast(), &mut member) };
    checked != 0 && member != 0
}

/// The user SID of the process at the client end of `pipe`, and whether it runs as an
/// administrator.
fn client_process_sid(pipe: HANDLE) -> io::Result<(String, bool)> {
    let mut pid = 0u32;
    // SAFETY: a connected pipe.
    if unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) } == 0 {
        return Err(last_error());
    }
    Ok((process_sid(pid)?, process_is_administrator(pid)))
}

/// Whether the process `pid` runs as an administrator. False when that cannot be read.
fn process_is_administrator(pid: u32) -> bool {
    // SAFETY: opened for query only, closed by OwnedHandle.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return false;
    }
    let process = OwnedHandle(process);
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: a process handle with query access.
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY | TOKEN_DUPLICATE, &mut token) } == 0 {
        return false;
    }
    let token = OwnedHandle(token);
    // A membership check needs an impersonation token; an identification copy is enough.
    let mut copy: HANDLE = std::ptr::null_mut();
    // SAFETY: a primary token opened for duplication; the copy is closed by OwnedHandle.
    if unsafe { DuplicateToken(token.0, SecurityIdentification, &mut copy) } == 0 {
        return false;
    }
    is_administrator(OwnedHandle(copy).0)
}

/// Whether this process runs as an administrator, as the service would see it as a client.
pub fn current_process_is_administrator() -> bool {
    process_is_administrator(std::process::id())
}

/// The server end: creates one pipe instance at a time and hands each client over.
pub struct NamedPipeListener {
    path: Vec<u16>,
    descriptor: PSECURITY_DESCRIPTOR,
    first: bool,
    pending: Option<OwnedHandle>,
    /// Set by the listener's closer: the accept waiting now ends, and so does every later one.
    stop: Arc<StopEvent>,
    /// The event that says the pipe listens ([`PipeStarts`]), set while the listener lives.
    listening: Option<OwnedHandle>,
}

// SAFETY: the descriptor is only read, and the handles are kernel handles.
unsafe impl Send for NamedPipeListener {}

impl NamedPipeListener {
    /// Serves `\\.\pipe\<name>` to the callers `sddl` allows. The first instance is created
    /// with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so another process cannot squat on the name, and
    /// remote clients are refused.
    pub fn bind(name: &str, sddl: &str) -> Result<NamedPipeListener, TransportError> {
        let stop = StopEvent::new()?;
        let sddl_w = wide(sddl);
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: a NUL-terminated SDDL string; the descriptor is freed on drop.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(TransportError::Io {
                kind: io::ErrorKind::InvalidInput,
                message: format!(
                    "{sddl:?} is not a valid security descriptor: {}",
                    last_error()
                ),
            });
        }
        let mut listener = NamedPipeListener {
            path: wide(&pipe_path(name)),
            descriptor,
            first: true,
            pending: None,
            stop,
            listening: None,
        };
        // Create the first instance now, so the name is ours from the start.
        listener.pending = Some(listener.create_instance()?);
        // Then say so, for a client that waits for the pipe to listen.
        listener.listening = announce_listening(name);
        Ok(listener)
    }

    fn create_instance(&mut self) -> io::Result<OwnedHandle> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor,
            bInheritHandle: 0,
        };
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if self.first {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: a NUL-terminated name and valid security attributes.
        let handle = unsafe {
            CreateNamedPipeW(
                self.path.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                BUFFER_SIZE,
                BUFFER_SIZE,
                0,
                &attributes,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        self.first = false;
        Ok(OwnedHandle(handle))
    }
}

impl Drop for NamedPipeListener {
    fn drop(&mut self) {
        if let Some(listening) = &self.listening {
            // SAFETY: an event this listener opened; it no longer listens.
            unsafe { ResetEvent(listening.0) };
        }
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.descriptor as HLOCAL) };
    }
}

/// `SYNCHRONIZE` and `EVENT_MODIFY_STATE`: what a client needs of the listening event, to
/// wait for it and to clear it before a try.
const LISTENING_EVENT_ACCESS: u32 = 0x0010_0000 | 0x0002;

/// The name of the event that says the pipe `name` listens, in `scope` (`Global` or `Local`).
fn listening_event_name(scope: &str, name: &str) -> Vec<u16> {
    // An object name takes no backslash past its namespace.
    wide(&format!(
        r"{scope}\dsa-pipe-listening-{}",
        name.replace('\\', "_")
    ))
}

/// Sets the event that says the pipe `name` now listens, and keeps it open. A named pipe gives
/// no notice when it is created (`WaitNamedPipe` returns at once for a name that does not
/// exist), so a client that could not reach the pipe waits for this event instead of trying
/// again on a timer. The service creates it in the global namespace, so every user's session
/// sees it; a listener that may not (one run by a user, as a test is) creates it in its own
/// session. `None` when neither can be made: a client then hears of the pipe some other way.
fn announce_listening(name: &str) -> Option<OwnedHandle> {
    // SYSTEM and administrators may do anything with it; signed-in users may wait for it and
    // clear it before they try the pipe.
    let sddl = wide("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x100002;;;IU)(A;;0x100002;;;AU)");
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: a NUL-terminated SDDL string; the descriptor is freed below.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: if made != 0 {
            descriptor
        } else {
            std::ptr::null_mut()
        },
        bInheritHandle: 0,
    };
    let event = ["Global", "Local"].iter().find_map(|scope| {
        let name = listening_event_name(scope, name);
        // SAFETY: valid attributes and a NUL-terminated name; manual reset, so it stays set
        // for every client until one clears it before its own try.
        let mut event = unsafe { CreateEventW(&attributes, 1, 0, name.as_ptr()) };
        if event.is_null() {
            // A client holds the one of a listener before, which its rights let a user set but not make again.
            // SAFETY: a NUL-terminated name; the access that it takes to set the event.
            event = unsafe { OpenEventW(LISTENING_EVENT_ACCESS, 0, name.as_ptr()) };
        }
        (!event.is_null()).then_some(OwnedHandle(event))
    });
    if made != 0 {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(descriptor as HLOCAL) };
    }
    let event = event?;
    // SAFETY: an event just opened.
    unsafe { SetEvent(event.0) };
    Some(event)
}

/// What tells a client that the pipe `name` has begun listening: the event its listener sets
/// once the pipe is made ([`NamedPipeListener::bind`]). For a client of a pipe other than the
/// installed service's, whose start the Service Control Manager tells instead
/// ([`crate::scm::ServiceStartWatch`]): a service run in a console, or a test's.
pub struct PipeStarts {
    name: String,
    event: Option<OwnedHandle>,
}

impl PipeStarts {
    pub fn new(name: &str) -> PipeStarts {
        PipeStarts {
            name: name.to_string(),
            event: None,
        }
    }

    /// The listening event, where a listener of the same standing makes it: the global one if
    /// it is there, or if this process may make it (as a listener of its standing would), else
    /// this session's. One made here is the one the listener sets when it comes.
    fn open(&self) -> Option<OwnedHandle> {
        let global = listening_event_name("Global", &self.name);
        // SAFETY: a NUL-terminated name; the access a waiter needs.
        let event = unsafe { OpenEventW(LISTENING_EVENT_ACCESS, 0, global.as_ptr()) };
        if !event.is_null() {
            return Some(OwnedHandle(event));
        }
        ["Global", "Local"].iter().find_map(|scope| {
            let name = listening_event_name(scope, &self.name);
            // SAFETY: a NUL-terminated name; opens the event a listener made, or makes it for
            // the listener to set.
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
            (!event.is_null()).then_some(OwnedHandle(event))
        })
    }

    /// Waits for the listening event, the stop, or `deadline` (never, when `None`), and does not
    /// return false before the deadline. True when the pipe may listen now.
    fn wait_for(&mut self, stop: &dsa_transport::Stop, deadline: Option<Instant>) -> bool {
        let wait_out = |stop: &dsa_transport::Stop| match deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if !left.is_zero() {
                    stop.wait_timeout(left);
                }
            }
            None => stop.wait(),
        };
        let (Some(event), Ok(stopped)) = (&self.event, StopEvent::new()) else {
            wait_out(stop);
            return false;
        };
        let _closing = stop.close_on_stop(stopped.closer());
        // It times out only once the deadline has passed, though Windows ends a timed wait on
        // its clock tick, which can come before it.
        matches!(
            stopped.wait_with_until(event.0, deadline),
            Ok(Woken::Signalled)
        )
    }
}

impl dsa_host_core::follower::ServiceStarts for PipeStarts {
    fn arm(&mut self) {
        if self.event.is_none() {
            self.event = self.open();
        }
        if let Some(event) = &self.event {
            // Cleared before the try: a listener that comes after it sets it again.
            // SAFETY: an event this value opened with the right to clear it.
            unsafe { ResetEvent(event.0) };
        }
    }

    fn wait(&mut self, stop: &dsa_transport::Stop) {
        self.wait_for(stop, None);
    }

    fn wait_until(&mut self, stop: &dsa_transport::Stop, deadline: Instant) -> bool {
        self.wait_for(stop, Some(deadline))
    }
}

impl NamedPipeListener {
    /// [`LocalListener::accept`], with the pipe itself.
    fn accept_pipe(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<(PipeStream, Peer), TransportError> {
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        loop {
            if self.stop.is_set() {
                return Err(TransportError::Closed);
            }
            let instance = match self.pending.take() {
                Some(instance) => instance,
                None => self.create_instance()?,
            };
            let event = new_event()?;
            // SAFETY: OVERLAPPED is plain data.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.0;
            // SAFETY: a listening instance and an OVERLAPPED that outlives the wait below.
            let connected = unsafe { ConnectNamedPipe(instance.0, &mut overlapped) } != 0;
            let mut failed = None;
            if !connected {
                let error = last_error();
                match error.raw_os_error() {
                    // A client connected between creation and this call.
                    Some(code) if code == ERROR_PIPE_CONNECTED as i32 => {}
                    Some(code) if code == ERROR_IO_PENDING as i32 => {
                        // Sleeps until a client connects, the deadline passes or the closer
                        // is used.
                        let woken = self.stop.wait_with_until(event.0, deadline)?;
                        if woken != Woken::Signalled {
                            let mut ignored = 0u32;
                            // SAFETY: cancel and wait for this operation before reusing
                            // anything.
                            unsafe {
                                CancelIoEx(instance.0, &overlapped);
                                GetOverlappedResult(instance.0, &overlapped, &mut ignored, 1);
                            }
                            // The instance stays pending for the next call.
                            self.pending = Some(instance);
                            return Err(match woken {
                                Woken::Stopped => TransportError::Closed,
                                _ => TransportError::Timeout,
                            });
                        }
                        let mut ignored = 0u32;
                        // SAFETY: the operation has completed.
                        if unsafe { GetOverlappedResult(instance.0, &overlapped, &mut ignored, 0) }
                            == 0
                        {
                            failed = Some(last_error());
                        }
                    }
                    _ => failed = Some(error),
                }
            }
            if let Some(error) = failed {
                if !is_closed_pipe(&error) {
                    return Err(error.into());
                }
                // The client opened the pipe and went away before it was accepted (it gave up
                // waiting for an answer, say). That says nothing about the listener, which
                // would otherwise report itself closed: the instance lets go of that client and
                // listens again, so the name is never missing, and the wait goes on.
                // SAFETY: an instance of this listener; it is not in use by any operation.
                if unsafe { DisconnectNamedPipe(instance.0) } == 0 {
                    return Err(last_error().into());
                }
                self.pending = Some(instance);
                continue;
            }
            // Keep an instance waiting at all times, so a client that connects before the next
            // accept finds the pipe instead of "not found". Failing here only delays that.
            if let Ok(next) = self.create_instance() {
                self.pending = Some(next);
            }
            let (sid, administrator) = match client_sid(instance.0) {
                Ok(who) => who,
                // Gone before it could be asked who it is: the next client is waited for.
                Err(error) if is_closed_pipe(&error) => continue,
                // Windows could not say who it is (its process ended between the connect and
                // the question, say). That concerns this client alone: it is turned away, its
                // instance closed with it, and the next client is waited for. The listener
                // itself is fine, and its caller never hears of it.
                Err(error) => {
                    eprintln!(
                        "a pipe client was turned away: who it is could not be read ({error})"
                    );
                    continue;
                }
            };
            return Ok((
                PipeStream::new(instance)?,
                Peer {
                    user: sid,
                    administrator,
                },
            ));
        }
    }
}

impl LocalListener for NamedPipeListener {
    fn accept(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<(Box<dyn Connection>, Peer), TransportError> {
        let (pipe, peer) = self.accept_pipe(timeout)?;
        Ok((Box::new(FramedConnection::new(pipe)), peer))
    }

    fn closer(&self) -> Closer {
        self.stop.closer()
    }
}

/// What a guest's connections carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkForm {
    /// The messages of the protocol, each a frame.
    Messages,
    /// Bytes as they are, such as a graphics stream's.
    Bytes,
}

/// Says whether the process with that number may connect.
pub type OnlyProcess = Box<dyn FnMut(u32) -> bool + Send>;

/// Reading from a pipe and writing to it (`FILE_GENERIC_READ | FILE_GENERIC_WRITE`), without the
/// right to serve it too (`FILE_CREATE_PIPE_INSTANCE`).
const USE_PIPE: u32 = 0x12_019b;

/// Where the kernel's process runs: in the host's container with this SID, in this session.
pub use dsx_kernel::links::Inside;

/// Takes the guest's connections where the guest's kernel is a program of this host: the kernel
/// opens the pipe for a program of the guest, and what that program writes comes out here. Only
/// the user the listener is for may open the pipe, which Windows sees to, and the pipe is that
/// user's, which the kernel checks before it hands a connection to the guest.
///
/// Once it listens, it tells the kernel's process so, which wakes the guest's programs that
/// wait for it: a program that started again is connected to at once, and nobody tries on a
/// timer meanwhile.
pub struct LinkListener {
    pipe: NamedPipeListener,
    /// Says of a process whether it may connect, where not every one of the user's may.
    only: Option<OnlyProcess>,
    user: String,
    form: LinkForm,
}

impl LinkListener {
    /// Listens on `\\.\pipe\<name>` for the kernel `user` (a SID) runs, or that the service runs
    /// for nobody but itself: `S-1-5-18`, SYSTEM. A kernel in a container of the host is let in
    /// with `inside`, where it runs; without, the kernel runs as this process does.
    pub fn bind(
        name: &str,
        user: &str,
        inside: Option<Inside<'_>>,
        form: LinkForm,
    ) -> Result<LinkListener, TransportError> {
        Self::bind_as(name, user, user, inside, form)
    }

    /// Listens as `own`, this process's user, for the one process of the user `user` that `only`
    /// says yes to: the kernel, which runs `inside` a container.
    pub fn bind_for_process(
        name: &str,
        own: &str,
        user: &str,
        inside: Inside<'_>,
        form: LinkForm,
        only: OnlyProcess,
    ) -> Result<LinkListener, TransportError> {
        let mut listener = Self::bind_as(name, own, user, Some(inside), form)?;
        listener.only = Some(only);
        Ok(listener)
    }

    fn bind_as(
        name: &str,
        own: &str,
        user: &str,
        inside: Option<Inside<'_>>,
        form: LinkForm,
    ) -> Result<LinkListener, TransportError> {
        let mut who = format!("O:{own}D:P(A;;GA;;;{own})");
        // Of a program in a container Windows asks both: that its user may, and that its
        // container may. So this lets in no other user. The container's kernel alone is let in, and
        // the processes of its guest are not.
        let kernel = (inside.map(|inside| Container::kernel_of(inside.container)))
            .transpose()
            .map_err(|why| TransportError::Io {
                kind: why.kind(),
                message: format!("the container's kernel has no name to let in: {why}"),
            })?;
        let others = (Some(user).filter(|user| *user != own))
            .into_iter()
            .chain(kernel.as_deref());
        for other in others {
            who.push_str(&format!("(A;;{USE_PIPE:#x};;;{other})"));
        }
        let listener = LinkListener {
            pipe: NamedPipeListener::bind(name, &who)?,
            only: None,
            user: user.to_owned(),
            form,
        };
        // The pipe takes connections from here on: the kernel's process hears so, and its guest
        // connects again where it lost the program. No kernel's process that hears it is one that
        // has not started yet, and its guest connects when it does.
        match dsx_kernel::links::listening_again(&pipe_path(name), inside) {
            Err(why) if why.kind() != io::ErrorKind::NotFound => {
                eprintln!("the guest is not told that {name} listens again: {why}");
            }
            _ => {}
        }
        Ok(listener)
    }
}

impl LinkListener {
    /// Waits for the kernel to open the pipe for a program of the guest.
    fn accept_stream(&mut self, timeout: Option<Duration>) -> Result<PipeStream, TransportError> {
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        loop {
            let left = deadline.map(|at| at.saturating_duration_since(Instant::now()));
            let (pipe, peer) = self.pipe.accept_pipe(left)?;
            // The descriptor lets in nobody else. An administrator could change it.
            if peer.user != self.user {
                eprintln!(
                    "a pipe client was turned away: it is {peer}, not {}",
                    self.user
                );
                continue;
            }
            if let Some(only) = &mut self.only {
                let process = match pipe.client_process() {
                    Ok(process) => process,
                    Err(why) => {
                        eprintln!("a pipe client was turned away: which it is is unknown ({why})");
                        continue;
                    }
                };
                if !only(process) {
                    eprintln!(
                        "a pipe client was turned away: process {process} is not Android's kernel"
                    );
                    continue;
                }
            }
            return Ok(pipe);
        }
    }
}

impl LinkListener {
    /// Waits for the kernel to connect, and gives a connection that open files go to it over.
    pub fn accept_passing(&mut self) -> Result<Passing, TransportError> {
        loop {
            let pipe = self.accept_stream(None)?;
            let served = (pipe.client_process()).and_then(|client| Passing::served(pipe, client));
            match served {
                Ok(connection) => return Ok(connection),
                // It ended meanwhile, which says nothing about the next one.
                Err(why) => {
                    eprintln!("a pipe client was turned away: no file can go to it ({why})")
                }
            }
        }
    }
}

impl Listener for LinkListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let pipe = self.accept_stream(timeout)?;
        Ok(match self.form {
            LinkForm::Messages => Box::new(FramedConnection::new(pipe)),
            LinkForm::Bytes => Box::new(RawStreamConnection::new(pipe)),
        })
    }

    fn closer(&self) -> Closer {
        LocalListener::closer(&self.pipe)
    }
}

/// Takes the guest's connections as [`LinkListener`] does and passes each on as the handle it is,
/// for another process to serve. Its accept never gives a connection.
pub struct PassingListener {
    link: LinkListener,
    pass: Box<dyn FnMut(OwnedHandle) + Send>,
}

impl PassingListener {
    pub fn new(
        link: LinkListener,
        pass: impl FnMut(OwnedHandle) + Send + 'static,
    ) -> PassingListener {
        PassingListener {
            link,
            pass: Box::new(pass),
        }
    }
}

impl Listener for PassingListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        loop {
            let left = deadline.map(|at| at.saturating_duration_since(Instant::now()));
            if let Some(handle) = self.link.accept_stream(left)?.into_handle() {
                (self.pass)(handle);
            }
        }
    }

    fn closer(&self) -> Closer {
        Listener::closer(&self.link)
    }
}

/// Serves the bytes of a guest's connection that another process took and gave to this one.
pub fn given_stream(handle: OwnedHandle) -> Result<Box<dyn Connection>, TransportError> {
    Ok(Box::new(RawStreamConnection::new(PipeStream::new(handle)?)))
}

/// The client end.
pub struct NamedPipeConnector {
    pub name: String,
}

impl Connector for NamedPipeConnector {
    fn connect(&mut self, timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        let handle = open_client(&self.name, timeout)?;
        Ok(Box::new(FramedConnection::new(PipeStream::new(handle)?)))
    }
}

/// The client end of a pipe that only a process of the same user may serve: before anything
/// is sent, it checks who runs the process at the other end, so another user who took the
/// pipe's name first is never talked to.
pub struct SameUserPipeConnector {
    pub name: String,
}

impl SameUserPipeConnector {
    /// [`connect`](Connector::connect), with the ID of the process that serves the pipe.
    pub fn connect_to_server(
        &mut self,
        timeout: Duration,
    ) -> Result<(Box<dyn Connection>, u32), TransportError> {
        let handle = open_client(&self.name, timeout)?;
        let mut pid = 0u32;
        // SAFETY: a connected pipe.
        if unsafe { GetNamedPipeServerProcessId(handle.0, &mut pid) } == 0 {
            return Err(last_error().into());
        }
        let server = process_sid(pid)?;
        let own = current_user_sid()?;
        if server != own {
            return Err(TransportError::Io {
                kind: io::ErrorKind::PermissionDenied,
                message: format!(
                    "{} is served by another user ({server}), not this one",
                    pipe_path(&self.name)
                ),
            });
        }
        Ok((
            Box::new(FramedConnection::new(PipeStream::new(handle)?)),
            pid,
        ))
    }
}

impl Connector for SameUserPipeConnector {
    fn connect(&mut self, timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        let handle = open_client(&self.name, timeout)?;
        let server = server_process_sid(handle.0)?;
        let own = current_user_sid()?;
        if server != own {
            return Err(TransportError::Io {
                kind: io::ErrorKind::PermissionDenied,
                message: format!(
                    "{} is served by another user ({server}), not this one",
                    pipe_path(&self.name)
                ),
            });
        }
        Ok(Box::new(FramedConnection::new(PipeStream::new(handle)?)))
    }
}

/// The user SID of the process at the server end of `pipe`.
fn server_process_sid(pipe: HANDLE) -> io::Result<String> {
    let mut pid = 0u32;
    // SAFETY: a connected pipe.
    if unsafe { GetNamedPipeServerProcessId(pipe, &mut pid) } == 0 {
        return Err(last_error());
    }
    process_sid(pid)
}

/// The security descriptor of a pipe only the current user may open.
pub fn current_user_only_sddl() -> io::Result<String> {
    Ok(format!("D:P(A;;GA;;;{})", current_user_sid()?))
}

/// Opens the client end of `\\.\pipe\<name>`, waiting at most `timeout` for a free instance.
fn open_client(name: &str, timeout: Duration) -> Result<OwnedHandle, TransportError> {
    let path = wide(&pipe_path(name));
    let deadline = Instant::now() + timeout;
    loop {
        // SAFETY: a NUL-terminated name. Identification level lets the server read our
        // user without being able to act as us.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut::<c_void>(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            return Ok(OwnedHandle(handle));
        }
        let error = last_error();
        if error.raw_os_error() != Some(ERROR_PIPE_BUSY as i32) {
            return Err(error.into());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(TransportError::Timeout);
        }
        // SAFETY: a NUL-terminated name.
        unsafe { WaitNamedPipeW(path.as_ptr(), millis(Some(left))) };
    }
}
