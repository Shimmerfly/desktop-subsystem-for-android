//! The wait the guest's vsock listener sleeps in: `poll(2)` on the listening socket together
//! with an `eventfd` that the listener's closer signals.
//!
//! Linux ends no wait on a listening vsock socket when it is shut down (`shutdown` returns
//! `ENOTCONN` for a socket that is not connected and wakes nothing), so the end comes
//! through the eventfd. Nothing reads it, so once signalled it ends every later wait too.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::time::Duration;

use dsa_transport::stream::Readiness;
use dsa_transport::Closer;

/// The eventfd a listener's waits watch beside the listening socket.
pub struct ListenWake {
    event: Arc<OwnedFd>,
}

impl ListenWake {
    pub fn new() -> io::Result<ListenWake> {
        // SAFETY: plain eventfd creation; the result is checked.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ListenWake {
            // SAFETY: a fresh descriptor nothing else owns.
            event: Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }),
        })
    }

    /// A closer that ends every wait, now and later.
    pub fn closer(&self) -> Closer {
        let event = Arc::clone(&self.event);
        Closer::new(move || {
            let one: u64 = 1;
            // SAFETY: an eventfd takes an 8-byte count; a full counter already wakes waiters.
            unsafe {
                libc::write(
                    event.as_raw_fd(),
                    (&one as *const u64).cast(),
                    std::mem::size_of::<u64>(),
                )
            };
        })
    }

    /// Sleeps until `listening` has a connection to accept, the closer is used or `timeout`
    /// passes (never, when `None`).
    pub fn wait(&self, listening: RawFd, timeout: Option<Duration>) -> io::Result<Readiness> {
        let mut fds = [
            libc::pollfd {
                fd: self.event.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: listening,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let millis = match timeout {
            None => -1,
            Some(timeout) => timeout.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32,
        };
        // SAFETY: two valid pollfd entries that outlive the call.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        if fds[0].revents != 0 {
            return Ok(Readiness::Closed);
        }
        if fds[1].revents != 0 {
            // Readable, or failed, which the accept that follows reports.
            return Ok(Readiness::Ready);
        }
        Ok(Readiness::TimedOut)
    }
}
