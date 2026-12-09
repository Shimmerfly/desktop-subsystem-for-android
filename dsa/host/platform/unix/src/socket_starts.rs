//! What tells a client of the local API that the service has begun listening on its socket:
//! the socket appearing in its folder, which the kernel reports (inotify on Linux, a kqueue
//! vnode filter on the folder on macOS). A service binds its socket anew each time it starts,
//! under a name of its own, and renames it into place once it listens, over one an earlier run
//! left ([`crate::socket::UnixLocalListener::bind`]): the name appears again with every start,
//! and a client it wakes is never refused because the socket does not listen yet.
//!
//! While the socket's folder does not exist yet, the nearest folder above it that does is
//! watched instead, for the next folder on the way being made; the next try then arms on the
//! folder below it.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use dsa_host_core::follower::ServiceStarts;
use dsa_transport::stream::Readiness;
use dsa_transport::Stop;

use crate::paths::c_path;
use crate::wake::ListenWake;

/// Waits for the socket at `path` to be created: a [`ServiceStarts`] for the local API's
/// socket. Without a way to watch (no inotify or kqueue left, a folder that cannot be read),
/// nothing tells a start, and the wait lasts until the stop.
pub struct SocketStarts {
    path: PathBuf,
    events: Option<OwnedFd>,
    wake: Option<ListenWake>,
    /// The folder watched now and the name in it that matters.
    watched: Option<Watched>,
}

struct Watched {
    /// On Linux the watch descriptor; on macOS the folder opened for events.
    #[cfg(target_os = "linux")]
    descriptor: i32,
    #[cfg(not(target_os = "linux"))]
    _folder: OwnedFd,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    name: Vec<u8>,
}

impl SocketStarts {
    pub fn new(path: PathBuf) -> SocketStarts {
        SocketStarts {
            path,
            events: open_events().ok(),
            wake: ListenWake::new().ok(),
            watched: None,
        }
    }
}

/// The nearest folder above `path` that exists, and the name in it on the way to `path`.
fn nearest_existing(path: &Path) -> Option<(PathBuf, Vec<u8>)> {
    let mut child = path;
    while let Some(parent) = child.parent() {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if parent.is_dir() {
            let name = child.file_name()?.as_bytes().to_vec();
            return Some((parent.to_path_buf(), name));
        }
        child = parent;
    }
    None
}

#[cfg(target_os = "linux")]
fn open_events() -> io::Result<OwnedFd> {
    // SAFETY: plain flags.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor just made and owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(not(target_os = "linux"))]
fn open_events() -> io::Result<OwnedFd> {
    // SAFETY: no arguments.
    let fd = unsafe { libc::kqueue() };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor just made and owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(target_os = "linux")]
const INOTIFY_EVENT: usize = std::mem::size_of::<libc::inotify_event>();

/// Reads every event waiting, and says whether one of them is about `name` in the watched
/// folder, or the folder itself going away.
#[cfg(target_os = "linux")]
fn drain(events: &OwnedFd, name: Option<&[u8]>) -> bool {
    let mut buffer = [0u8; 4096];
    let mut relevant = false;
    loop {
        // SAFETY: a buffer of the length given.
        let read =
            unsafe { libc::read(events.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        if read <= 0 {
            return relevant;
        }
        let read = read as usize;
        let mut at = 0;
        while at + INOTIFY_EVENT <= read {
            // SAFETY: the kernel writes whole events; read unaligned from the byte buffer.
            let event: libc::inotify_event =
                unsafe { std::ptr::read_unaligned(buffer[at..].as_ptr().cast()) };
            let length = event.len as usize;
            let named = &buffer[at + INOTIFY_EVENT..(at + INOTIFY_EVENT + length).min(read)];
            let named = named.split(|b| *b == 0).next().unwrap_or_default();
            if event.mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED) != 0
                || name.is_some_and(|name| named == name)
            {
                relevant = true;
            }
            at += INOTIFY_EVENT + length;
        }
    }
}

/// Takes every event waiting, and says whether there was one: any change of the folder's
/// entries may be the socket's.
#[cfg(not(target_os = "linux"))]
fn drain(events: &OwnedFd, _name: Option<&[u8]>) -> bool {
    let mut any = false;
    loop {
        // SAFETY: a zeroed kevent is a valid value to be written over.
        let mut event: libc::kevent = unsafe { std::mem::zeroed() };
        let none = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: an empty change list and one event out, with a zero time-out.
        let got = unsafe {
            libc::kevent(
                events.as_raw_fd(),
                std::ptr::null(),
                0,
                &mut event,
                1,
                &none,
            )
        };
        if got <= 0 {
            return any;
        }
        any = true;
    }
}

impl SocketStarts {
    /// Watches the folder the socket is created in, or the nearest one above it that exists.
    fn watch(&mut self) -> io::Result<()> {
        let events = self
            .events
            .as_ref()
            .ok_or_else(|| io::Error::other("no event queue"))?;
        let (folder, name) = nearest_existing(&self.path)
            .ok_or_else(|| io::Error::other("no folder of the socket exists"))?;
        let folder_c = c_path(&folder)?;
        #[cfg(target_os = "linux")]
        {
            if let Some(old) = self.watched.take() {
                // SAFETY: a watch of this queue; one already gone is refused harmlessly.
                unsafe { libc::inotify_rm_watch(events.as_raw_fd(), old.descriptor) };
            }
            // SAFETY: a NUL-terminated path and plain flags.
            let descriptor = unsafe {
                libc::inotify_add_watch(
                    events.as_raw_fd(),
                    folder_c.as_ptr(),
                    libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF,
                )
            };
            if descriptor < 0 {
                return Err(io::Error::last_os_error());
            }
            self.watched = Some(Watched { descriptor, name });
        }
        #[cfg(not(target_os = "linux"))]
        {
            // The old folder's events go with its descriptor.
            self.watched = None;
            // SAFETY: a NUL-terminated path; the folder is opened for events only.
            let fd = unsafe { libc::open(folder_c.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a descriptor just opened and owned by nobody else.
            let folder = unsafe { OwnedFd::from_raw_fd(fd) };
            // SAFETY: zeroed is a valid kevent; the fields that matter are set below.
            let mut change: libc::kevent = unsafe { std::mem::zeroed() };
            change.ident = folder.as_raw_fd() as libc::uintptr_t;
            change.filter = libc::EVFILT_VNODE;
            change.flags = libc::EV_ADD | libc::EV_CLEAR;
            change.fflags = libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME;
            // SAFETY: one change in, no events out.
            let added = unsafe {
                libc::kevent(
                    events.as_raw_fd(),
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            };
            if added < 0 {
                return Err(io::Error::last_os_error());
            }
            self.watched = Some(Watched {
                _folder: folder,
                name,
            });
        }
        // What came before the arm is old news: the try that follows sees the socket as it is.
        drain(events, None);
        Ok(())
    }
}

impl ServiceStarts for SocketStarts {
    fn arm(&mut self) {
        if self.watch().is_err() {
            self.watched = None;
        }
    }

    fn wait(&mut self, stop: &Stop) {
        self.wait_for(stop, None);
    }

    fn wait_until(&mut self, stop: &Stop, deadline: Instant) -> bool {
        self.wait_for(stop, Some(deadline))
    }
}

impl SocketStarts {
    /// Waits for the socket's name to be made in its folder, the stop, or `deadline` (never,
    /// when `None`). True when the name was made.
    fn wait_for(&mut self, stop: &Stop, deadline: Option<Instant>) -> bool {
        let wait_out = |stop: &Stop| match deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if !left.is_zero() {
                    stop.wait_timeout(left);
                }
            }
            None => stop.wait(),
        };
        let (Some(events), Some(wake), Some(watched)) = (&self.events, &self.wake, &self.watched)
        else {
            wait_out(stop);
            return false;
        };
        let _waking = stop.close_on_stop(wake.closer());
        loop {
            let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                return false;
            }
            match wake.wait(events.as_raw_fd(), left) {
                Ok(Readiness::Ready) => {
                    if drain(events, Some(&watched.name)) {
                        return true;
                    }
                }
                Ok(_) => return false,
                Err(_) => {
                    wait_out(stop);
                    return false;
                }
            }
        }
    }
}
