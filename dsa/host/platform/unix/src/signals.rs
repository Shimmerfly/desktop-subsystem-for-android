//! Ending a program's [`Stop`] on SIGTERM and SIGINT, which a service manager, launchd and a
//! terminal send.
//!
//! The handler writes a byte to a pipe that a thread blocks reading, so the stop comes the
//! moment the signal does and nothing looks for it in between. A handler may only make
//! async-signal-safe calls, which `write` is; the thread does the rest.

use std::io;
use std::sync::atomic::{AtomicI32, Ordering};

use dsa_transport::Stop;

/// The end of the pipe the handler writes to; -1 until it exists.
static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
    let fd = SIGNAL_PIPE.load(Ordering::SeqCst);
    if fd >= 0 {
        let byte = 1u8;
        // SAFETY: write is async-signal-safe; one byte from a live local.
        unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
    }
}

/// Stops `stop` when SIGTERM or SIGINT comes. Called once, by the program's main.
pub fn stop_on_signals(stop: Stop) -> io::Result<()> {
    let mut pipe = [-1; 2];
    // SAFETY: pipe fills two descriptors.
    if unsafe { libc::pipe(pipe.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for fd in pipe {
        // Kept from the programs this one starts.
        // SAFETY: an open descriptor this process owns.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let read_end = pipe[0];
    std::thread::Builder::new()
        .name("dsa-stop-signals".into())
        .spawn(move || {
            let mut byte = 0u8;
            loop {
                // SAFETY: a blocking read of one byte into a live local.
                let read = unsafe { libc::read(read_end, (&mut byte as *mut u8).cast(), 1) };
                if read >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break;
                }
            }
            stop.stop();
        })?;
    SIGNAL_PIPE.store(pipe[1], Ordering::SeqCst);
    let handler: extern "C" fn(libc::c_int) = on_signal;
    // SAFETY: the handler only writes to a pipe, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGTERM, handler as libc::sighandler_t);
        libc::signal(libc::SIGINT, handler as libc::sighandler_t);
    }
    Ok(())
}
