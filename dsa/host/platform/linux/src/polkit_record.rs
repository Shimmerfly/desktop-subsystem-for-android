//! Whether this computer's polkit records which administrator approved a root request.
//!
//! polkitd writes the account an administrator authenticated as to the system log ("Operator
//! of ... successfully authenticated as ..."). Up to version 126 it writes that line at the
//! NOTICE level, which its default threshold keeps. Later versions write it at INFO, below the
//! default threshold, so at the default settings no record of the approving administrator
//! remains. polkit does not tell a program which account authenticated, so on such a polkit
//! nothing at all names the administrator who approved.
//!
//! The service reads the installed polkit's version from polkit itself (`pkaction --version`)
//! once when it starts, and again when the package manager puts a new `pkaction` in place,
//! which inotify reports on its folder. Nothing reads it on a timer. The settings then carry the
//! notice that says so and how to lower polkit's log level to INFO (the core's
//! `approver_unrecorded_notice`).

/// polkit's command-line tool, which says the installed polkit's version.
pub const PKACTION: &str = "pkaction";

/// The last polkit version that records the approving administrator at its default log level.
pub const LAST_RECORDING_VERSION: u32 = 126;

/// The version in what `pkaction --version` printed ("pkaction version 126"), if it names one.
pub fn version_of(output: &str) -> Option<String> {
    output
        .lines()
        .find(|line| line.contains("version"))
        .and_then(|line| line.split_whitespace().last())
        .filter(|version| version.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_string)
}

/// Whether polkit `version` records the approving administrator at its default log level: the
/// 0.x series (0.105, 0.120) and 121 to 126 do, later versions do not. `None` for a version it
/// cannot read.
pub fn records_approver_by_default(version: &str) -> Option<bool> {
    let major = version
        .trim()
        .split(['.', '-', '+', '~'])
        .next()?
        .parse::<u32>()
        .ok()?;
    Some(major <= LAST_RECORDING_VERSION)
}

#[cfg(target_os = "linux")]
pub use self::os::follow;

#[cfg(target_os = "linux")]
mod os {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use dsa_host_core::host_api::ApproverRecordSource;

    use super::{records_approver_by_default, version_of, PKACTION};

    /// Where `pkaction` is: the first folder of the service's `PATH` that has it, resolved past
    /// links, so the folder the package manager writes to is the one followed.
    fn pkaction_path() -> Option<PathBuf> {
        let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
        std::env::split_paths(&path)
            .map(|dir| dir.join(PKACTION))
            .find(|candidate| candidate.is_file())
            .map(|found| std::fs::canonicalize(&found).unwrap_or(found))
    }

    /// Reads the version of the polkit at `program` now, and records whether it leaves the
    /// approving administrator unrecorded in `unrecorded`. A version it cannot read leaves the
    /// notice off: it says only what polkit itself said.
    fn read(program: &Path, unrecorded: &AtomicBool) {
        let output = match std::process::Command::new(program)
            .arg("--version")
            .output()
        {
            Ok(output) => output,
            Err(error) => {
                eprintln!(
                    "root: polkit's version cannot be read from {}: {error}",
                    program.display()
                );
                return;
            }
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let Some(version) = version_of(&text) else {
            eprintln!("root: {} did not say polkit's version", program.display());
            return;
        };
        match records_approver_by_default(&version) {
            Some(records) => {
                unrecorded.store(!records, Ordering::Relaxed);
                if records {
                    eprintln!(
                        "root: polkit {version} records the approving administrator in the \
                         system log"
                    );
                } else {
                    eprintln!(
                        "root: polkit {version} records the approving administrator only at \
                         its INFO log level, below its default; the settings say so"
                    );
                }
            }
            None => eprintln!("root: polkit's version {version:?} cannot be read"),
        }
    }

    /// Reads polkit's version now, and again each time the package manager puts a new
    /// `pkaction` in place, and says whether the approving administrator goes unrecorded. The
    /// watch sleeps in the kernel until its folder changes, so it costs nothing while nothing is
    /// installed.
    pub fn follow() -> ApproverRecordSource {
        let unrecorded = Arc::new(AtomicBool::new(false));
        let answer: ApproverRecordSource = {
            let unrecorded = Arc::clone(&unrecorded);
            Arc::new(move || unrecorded.load(Ordering::Relaxed))
        };
        let Some(program) = pkaction_path() else {
            eprintln!("root: polkit is not installed, so its version is not read");
            return answer;
        };
        read(&program, &unrecorded);
        let (Some(folder), Some(name)) = (program.parent(), program.file_name()) else {
            return answer;
        };
        let (folder, name) = (folder.to_path_buf(), name.to_os_string());
        let watched = std::thread::Builder::new()
            .name("dsa-polkit-version".into())
            .stack_size(256 * 1024)
            .spawn(move || watch(&folder, name.as_bytes(), &program, &unrecorded));
        if let Err(error) = watched {
            eprintln!("root: polkit upgrades cannot be followed: {error}");
        }
        answer
    }

    /// Waits in the kernel for `name` to be created, replaced or written in `folder`, and reads
    /// the version again each time it is.
    fn watch(folder: &Path, name: &[u8], program: &Path, unrecorded: &AtomicBool) {
        // SAFETY: a new blocking inotify descriptor, which this thread keeps for its life.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            eprintln!(
                "root: polkit upgrades cannot be followed: {}",
                std::io::Error::last_os_error()
            );
            return;
        }
        let Ok(path) = CString::new(folder.as_os_str().as_bytes()) else {
            // SAFETY: the descriptor opened above, closed once.
            unsafe { libc::close(fd) };
            return;
        };
        // A package manager writes the new file under another name and renames it over the old
        // one (dpkg, rpm), or writes it in place.
        let mask = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE;
        // SAFETY: an open inotify descriptor and a NUL-terminated path.
        if unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) } < 0 {
            eprintln!(
                "root: polkit upgrades cannot be followed in {}: {}",
                folder.display(),
                std::io::Error::last_os_error()
            );
            // SAFETY: the descriptor opened above, closed once.
            unsafe { libc::close(fd) };
            return;
        }
        let mut buffer = [0u8; 4096];
        loop {
            // SAFETY: an open descriptor and a buffer of its length; the read sleeps until an
            // event arrives.
            let read_len = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
            if read_len < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if events_name(&buffer[..read_len as usize], name) {
                read(program, unrecorded);
            }
        }
        // SAFETY: the descriptor opened above, closed once.
        unsafe { libc::close(fd) };
    }

    /// Whether any of the inotify events in `events` is about the file `name`.
    fn events_name(events: &[u8], name: &[u8]) -> bool {
        let header = std::mem::size_of::<libc::inotify_event>();
        let mut at = 0;
        while at + header <= events.len() {
            // SAFETY: a whole event header lies at `at`; it is read unaligned.
            let event: libc::inotify_event =
                unsafe { std::ptr::read_unaligned(events[at..].as_ptr().cast()) };
            let len = event.len as usize;
            let start = at + header;
            let end = (start + len).min(events.len());
            let named = &events[start..end];
            let named = named.split(|&b| b == 0).next().unwrap_or_default();
            if named == name {
                return true;
            }
            at = start + len;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr35_the_polkit_version_says_whether_the_approver_is_recorded() {
        assert_eq!(version_of("pkaction version 126\n").as_deref(), Some("126"));
        assert_eq!(
            version_of("pkaction version 0.105\n").as_deref(),
            Some("0.105")
        );
        assert_eq!(version_of("no such thing"), None);
        // 0.105, 0.120 and 121 to 126 log the authenticated account at NOTICE, which the
        // default threshold keeps.
        for recorded in ["0.105", "0.120", "121", "124", "125", "126"] {
            assert_eq!(
                records_approver_by_default(recorded),
                Some(true),
                "{recorded}"
            );
        }
        // Later versions log it at INFO, below the default.
        for unrecorded in ["127", "127.1", "130-1"] {
            assert_eq!(
                records_approver_by_default(unrecorded),
                Some(false),
                "{unrecorded}"
            );
        }
        assert_eq!(records_approver_by_default("unknown"), None);
    }
}
