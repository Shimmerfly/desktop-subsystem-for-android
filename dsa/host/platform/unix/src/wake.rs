//! The wait a Unix listener sleeps in: `poll(2)` on the listening socket together with one
//! end of a socket pair that the listener's closer writes to.
//!
//! A blocked `accept` cannot be ended by shutting the listening socket down everywhere:
//! Linux's vsock returns `ENOTCONN` for a listener and wakes nothing, and macOS refuses
//! `shutdown` on a socket that is not connected. A byte on a socket pair wakes `poll` on
//! every Unix, and since nothing reads it, every later wait ends at once too.

use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_transport::stream::Readiness;
use dsa_transport::Closer;

/// The socket pair a listener's waits watch beside the listening socket.
pub struct ListenWake {
    watched: UnixStream,
    written: Arc<Mutex<UnixStream>>,
}

impl ListenWake {
    pub fn new() -> io::Result<ListenWake> {
        let (watched, written) = UnixStream::pair()?;
        // The closer must never block, even with a byte already waiting.
        written.set_nonblocking(true)?;
        Ok(ListenWake {
            watched,
            written: Arc::new(Mutex::new(written)),
        })
    }

    /// A closer that ends every wait, now and later.
    pub fn closer(&self) -> Closer {
        let written = Arc::clone(&self.written);
        Closer::new(move || {
            // A full buffer already wakes the waiter, so a failed write needs nothing more.
            let _ = written
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .write(&[1]);
        })
    }

    /// Sleeps until `listening` has a connection to accept, the closer is used or `timeout`
    /// passes (never, when `None`).
    pub fn wait(&self, listening: RawFd, timeout: Option<Duration>) -> io::Result<Readiness> {
        let mut fds = [
            libc::pollfd {
                fd: self.watched.as_raw_fd(),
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
