//! Whether a screen reader runs in a user's desktop session, which gives the administrator
//! prompt for an Android app's root request longer: hearing its words and buttons read out
//! takes longer than reading them.
//!
//! The desktop says it on the session bus: `org.a11y.Bus` at `/org/a11y/bus`, whose
//! `org.a11y.Status` property `ScreenReaderEnabled` is true while Orca (or another screen
//! reader) runs. GNOME keeps it in step with its `screen-reader-enabled` setting, and Orca sets
//! it when it starts. The service runs as root and the bus accepts only its own user, so the
//! question runs in a short helper started as the user (`dsa-linux-hostd
//! screen-reader-helper`, with the user's IDs and their bus's address), which answers with its
//! exit code. It is asked as each prompt is about to open, since a screen reader can be started
//! or stopped at any time.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

use crate::secret_service::user_bus;
use crate::users::Account;

/// The hidden subcommand of `dsa-linux-hostd` that runs the helper.
pub const HELPER_ARG: &str = "screen-reader-helper";

/// The helper's exit code when a screen reader runs.
pub const RUNNING: u8 = 10;

/// The helper's exit code when none runs, or the session cannot say.
pub const NOT_RUNNING: u8 = 11;

/// How long the service waits for the helper. Reading one property takes milliseconds; a
/// helper that hangs past this is ended, and the prompt opens with its default time rather
/// than not at all.
const HELPER_WAIT: Duration = Duration::from_secs(5);

const A11Y_BUS: &str = "org.a11y.Bus";
const A11Y_BUS_PATH: &str = "/org/a11y/bus";
const STATUS: &str = "org.a11y.Status";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// Whether the helper's exit `code` says a screen reader runs. Any other code (the helper
/// failed, was ended, or is older than the question) says no.
pub fn running_of_exit(code: Option<i32>) -> bool {
    code == Some(i32::from(RUNNING))
}

/// `dsa-linux-hostd screen-reader-helper`: reads `ScreenReaderEnabled` on the session bus
/// `DBUS_SESSION_BUS_ADDRESS` names and answers with [`RUNNING`] or [`NOT_RUNNING`].
pub fn helper_main() -> ExitCode {
    let running = Connection::session()
        .ok()
        .and_then(|session| {
            session
                .call_method(
                    Some(A11Y_BUS),
                    A11Y_BUS_PATH,
                    Some(PROPERTIES),
                    "Get",
                    &(STATUS, "ScreenReaderEnabled"),
                )
                .ok()
        })
        .and_then(|reply| reply.body().deserialize::<OwnedValue>().ok())
        .and_then(|value| bool::try_from(value).ok())
        .unwrap_or(false);
    ExitCode::from(if running { RUNNING } else { NOT_RUNNING })
}

/// Asks whether a screen reader runs in `account`'s desktop session, through the helper
/// started as them. No when they have no session bus or the helper cannot tell, which leaves
/// the prompt its default time.
pub fn running_for(account: &Account) -> bool {
    let (address, socket) = user_bus(account.uid);
    if !socket.exists() {
        return false;
    }
    let mut command = Command::new(PathBuf::from("/proc/self/exe"));
    command.arg(HELPER_ARG);
    account.run_as(&mut command, None);
    command
        .env("DBUS_SESSION_BUS_ADDRESS", address)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            eprintln!(
                "root: cannot tell whether a screen reader runs for {}, so the prompt has its \
                 usual time: {error}",
                account.name
            );
            return false;
        }
    };
    match exit_by(&mut child, Instant::now() + HELPER_WAIT) {
        Some(status) => running_of_exit(status.code()),
        None => {
            let _ = child.kill();
            let _ = child.wait();
            eprintln!(
                "root: the screen reader check for {} did not answer in time, so the prompt \
                 has its usual time",
                account.name
            );
            false
        }
    }
}

/// Waits until `child` ends, or until `until`: its exit status, or `None` at the deadline
/// (the child then still runs). The wait is the kernel's: a pidfd that becomes readable when
/// the child ends, polled with the time left as its only timeout, so it wakes once, when the
/// child ends or the time is up. A kernel without pidfds (before 5.3) gets a thread that waits
/// for the child and says so on a channel, with the same deadline.
fn exit_by(child: &mut Child, until: Instant) -> Option<ExitStatus> {
    // SAFETY: a plain system call on this process's own child, which is not reaped yet.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0) };
    if fd < 0 {
        return exit_by_thread(child, until);
    }
    // SAFETY: a descriptor the call above just opened, owned from here.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
    loop {
        let left = until.saturating_duration_since(Instant::now());
        // Rounded up: poll counts whole milliseconds, and a timeout rounded down would give up
        // up to a millisecond before the deadline.
        let millis = i32::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
        let mut poll = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd that lives through the call.
        let ready = unsafe { libc::poll(&mut poll, 1, millis) };
        if ready > 0 {
            // The child has ended: reaping it does not block.
            return child.wait().ok();
        }
        if ready == 0 {
            if Instant::now() >= until {
                return None;
            }
            // Woken a little early by the clock's granularity: wait out the rest.
            continue;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return exit_by_thread(child, until);
        }
    }
}

/// [`exit_by`] for a kernel without pidfds: a thread reaps the child by its ID and sends its
/// status, and the wait for it has the deadline as its timeout.
fn exit_by_thread(child: &mut Child, until: Instant) -> Option<ExitStatus> {
    use std::os::unix::process::ExitStatusExt;
    let pid = child.id() as libc::pid_t;
    let (said, heard) = std::sync::mpsc::channel();
    let waiter = std::thread::Builder::new()
        .name("dsa-screen-reader-wait".into())
        .spawn(move || {
            let mut status = 0;
            // SAFETY: waits for this process's own child, which only this thread reaps.
            let reaped = unsafe { libc::waitpid(pid, &mut status, 0) };
            let _ = said.send((reaped == pid).then(|| ExitStatus::from_raw(status)));
        })
        .ok()?;
    let left = until.saturating_duration_since(Instant::now());
    match heard.recv_timeout(left) {
        Ok(status) => {
            let _ = waiter.join();
            status
        }
        Err(_) => {
            // The caller kills the child; the thread reaps it then and ends.
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr18_the_helpers_exit_code_says_whether_a_screen_reader_runs() {
        assert!(running_of_exit(Some(i32::from(RUNNING))));
        assert!(!running_of_exit(Some(i32::from(NOT_RUNNING))));
        // A helper that failed, was ended by a signal, or does not know the question says no.
        assert!(!running_of_exit(Some(0)));
        assert!(!running_of_exit(Some(1)));
        assert!(!running_of_exit(Some(2)));
        assert!(!running_of_exit(None));
        assert_ne!(RUNNING, NOT_RUNNING);
    }

    #[test]
    fn nfr3_the_screen_reader_helper_is_waited_for_on_its_exit_with_only_a_deadline() {
        // A helper that ends at once is heard as it ends, long before the deadline.
        let far = Instant::now() + Duration::from_secs(60);
        let mut quick = Command::new("sh")
            .args(["-c", "exit 10"])
            .spawn()
            .expect("sh starts");
        let started = Instant::now();
        let status = exit_by(&mut quick, far).expect("the helper's exit is heard");
        assert!(running_of_exit(status.code()));
        assert!(started.elapsed() < Duration::from_secs(30));

        // A helper that hangs is given up at the deadline, not before, and still runs.
        let mut hung = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep starts");
        let deadline = Instant::now() + Duration::from_millis(100);
        assert!(exit_by(&mut hung, deadline).is_none());
        assert!(Instant::now() >= deadline);
        assert!(hung.try_wait().expect("the child can be asked").is_none());
        let _ = hung.kill();
        let _ = hung.wait();
    }
}
