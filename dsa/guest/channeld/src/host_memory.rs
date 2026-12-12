//! Which apps see which memory as the device's memory.
//!
//! The VM starts small and grows, up to a maximum the host sets, so its size says nothing about
//! what an app may use, and apps decide by it: a game refuses to start under its requirement,
//! and Google Play gives a device under 8 GB a build of Chrome whose browser is 32-bit, which
//! this 64-bit only guest cannot start. The host passes two sizes at each start in the
//! bootconfig: the memory the VM may grow to (`kernel.dsa_host_memory.total_kb`) and the
//! computer's physical memory (`kernel.dsa_host_memory.store_total_kb`). Two places show them:
//!
//! - the guest kernel, as `MemTotal` in `/proc/meminfo` and the total of `sysinfo()`, with what
//!   the VM may still grow added to free and available memory, for every app process (an app
//!   ID of 10000 or more);
//! - the framework, as `ActivityManager.MemoryInfo.totalMem` and `availMem`, which
//!   system_server computes in its own process for whichever app asks: it reads the same kernel
//!   parameters and answers a binder caller by the same rules.
//!
//! The daemon names two kinds of app, by their uids from the package manager's list, which
//! exists only once Android has booted and changes when an app is installed or removed:
//!
//! - [`APPS`], the Play Store and Google Play services, which see the computer's memory as
//!   their total, in [`PROPERTY`] (the kernel's `uids`);
//! - [`REAL_SIZE_APPS`], DSA's agent, which reports the guest's memory to the host and so sees
//!   the VM's own size, as Android's system processes do, in [`REAL_SIZE_PROPERTY`] (the
//!   kernel's `real_uids`).
//!
//! init writes them to the kernel (`dsa-memory.rc`): only init and the daemon may set the
//! properties, and only init may write the kernel's lists.

use std::collections::{BTreeSet, HashMap};

/// The apps that see the computer's memory: the Play Store and Google Play services (all of
/// whose processes run as its uid).
pub const APPS: [&str; 2] = ["com.android.vending", "com.google.android.gms"];

/// The property that names [`APPS`]' uids, comma separated, or [`NONE`].
pub const PROPERTY: &str = "vendor.dsa.host_memory.uids";

/// The apps that see the VM's own memory, as Android's system processes do: DSA's agent, which
/// measures the guest's memory and reports it to the host.
pub const REAL_SIZE_APPS: [&str; 1] = ["io.github.thisisthepy.dsa.agent"];

/// The property that names [`REAL_SIZE_APPS`]' uids, comma separated, or [`NONE`].
pub const REAL_SIZE_PROPERTY: &str = "vendor.dsa.host_memory.real_uids";

/// The value that names no app: an empty property cannot be set.
pub const NONE: &str = "none";

/// How often the daemon reads the package list again, so an install or removal is followed
/// while Android runs, when the list cannot be watched ([`ListWatch`]).
pub const POLL: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use watch::ListWatch;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod watch {
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// What changes a file in place or puts another in its place. The package manager writes
    /// the list to a new file and renames it over the old one, which the old file hears as a
    /// change of its link count (`IN_ATTRIB`); a file written in place is closed after the
    /// write (`IN_CLOSE_WRITE`).
    const MASK: u32 =
        libc::IN_CLOSE_WRITE | libc::IN_ATTRIB | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;

    /// An inotify watch on one file, kept on whichever file is at its path: each change wakes
    /// [`ListWatch::wait`] once, and nothing else does.
    pub struct ListWatch {
        fd: OwnedFd,
        path: CString,
        /// The watch on the file now at the path.
        wd: i32,
    }

    impl ListWatch {
        /// Watches the file at `path`. Fails when inotify cannot be had or the file cannot be
        /// watched (it does not exist yet, or the policy refuses).
        pub fn new(path: &Path) -> io::Result<ListWatch> {
            let path = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            // SAFETY: inotify_init1 takes flags and returns a new descriptor or -1.
            let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the descriptor was just made and is owned here alone.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let mut watch = ListWatch { fd, path, wd: -1 };
            watch.wd = watch.add()?;
            Ok(watch)
        }

        fn add(&self) -> io::Result<i32> {
            // SAFETY: an inotify descriptor and a NUL-terminated path.
            let wd =
                unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), self.path.as_ptr(), MASK) };
            if wd < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(wd)
            }
        }

        /// Waits until the file changes, for at most `limit` (`None`: for as long as it takes),
        /// and then watches the file now at the path, so the caller reads it after the watch is
        /// on it and a change in between is not lost. `Ok(true)` when it changed, `Ok(false)`
        /// when the time ran out. Events of a file that was replaced, which come after it is
        /// let go, wake nothing.
        pub fn wait(&mut self, limit: Option<Duration>) -> io::Result<bool> {
            let deadline = limit.map(|limit| Instant::now() + limit);
            loop {
                let timeout = match deadline {
                    None => -1,
                    Some(at) => {
                        let left = at.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Ok(false);
                        }
                        left.as_millis().clamp(1, i32::MAX as u128) as i32
                    }
                };
                let mut poll = libc::pollfd {
                    fd: self.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one pollfd that outlives the call.
                let ready = unsafe { libc::poll(&mut poll, 1, timeout) };
                if ready < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                if ready == 0 {
                    continue;
                }
                if self.drain()? {
                    self.wd = self.add()?;
                    return Ok(true);
                }
            }
        }

        /// Reads every event there is. True when one was of the file watched now.
        fn drain(&self) -> io::Result<bool> {
            let mut changed = false;
            // inotify_event is 4-byte aligned; a buffer of u32 keeps it so.
            let mut buffer = [0u32; 1024];
            loop {
                // SAFETY: a buffer of its own size.
                let read = unsafe {
                    libc::read(
                        self.fd.as_raw_fd(),
                        buffer.as_mut_ptr().cast(),
                        std::mem::size_of_val(&buffer),
                    )
                };
                if read < 0 {
                    let error = io::Error::last_os_error();
                    return match error.kind() {
                        io::ErrorKind::WouldBlock => Ok(changed),
                        io::ErrorKind::Interrupted => continue,
                        _ => Err(error),
                    };
                }
                let read = read as usize;
                let bytes = buffer.as_ptr().cast::<u8>();
                let mut at = 0;
                while at + std::mem::size_of::<libc::inotify_event>() <= read {
                    // SAFETY: the kernel wrote whole events into the buffer, each starting
                    // where the last one's name ended.
                    let event = unsafe {
                        std::ptr::read_unaligned(bytes.add(at).cast::<libc::inotify_event>())
                    };
                    if event.wd == self.wd && event.mask & libc::IN_IGNORED == 0 {
                        changed = true;
                    }
                    at += std::mem::size_of::<libc::inotify_event>() + event.len as usize;
                }
            }
        }
    }
}

/// The property value for the uids `uids` (the package manager's list) gives [`APPS`].
pub fn property_value(uids: &HashMap<String, u32>) -> String {
    property_value_for(&APPS, uids)
}

/// The property value for the uids `uids` (the package manager's list) gives `apps`: their app
/// IDs (a uid modulo 100000, the same app for every Android user), in order, comma separated,
/// or [`NONE`] when none is installed.
pub fn property_value_for(apps: &[&str], uids: &HashMap<String, u32>) -> String {
    let found: BTreeSet<u32> = apps
        .iter()
        .filter_map(|package| uids.get(*package))
        .map(|uid| uid % 100_000)
        .collect();
    if found.is_empty() {
        NONE.to_string()
    } else {
        found
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Sets a property from the package list each time it changes, starting with the first list
/// read.
pub struct HostMemoryApps {
    apps: &'static [&'static str],
    last: Option<String>,
}

impl Default for HostMemoryApps {
    fn default() -> Self {
        Self::new()
    }
}

impl HostMemoryApps {
    /// For [`APPS`], which [`PROPERTY`] names.
    pub fn new() -> HostMemoryApps {
        HostMemoryApps::for_apps(&APPS)
    }

    /// For `apps`.
    pub fn for_apps(apps: &'static [&'static str]) -> HostMemoryApps {
        HostMemoryApps { apps, last: None }
    }

    /// The value to set now, if it differs from the one set last: from the package list
    /// `packages_list` (its text), or nothing while it cannot be read.
    pub fn look(&mut self, packages_list: Option<&str>) -> Option<String> {
        let text = packages_list?;
        let value = property_value_for(self.apps, &crate::su_relay::uids_from_packages_list(text));
        if self.last.as_deref() == Some(value.as_str()) {
            return None;
        }
        Some(value)
    }

    /// Remembers that `value` was set, so it is not set again until it changes.
    pub fn set(&mut self, value: String) {
        self.last = Some(value);
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod tests {
    use super::ListWatch;
    use std::path::PathBuf;
    use std::time::Duration;

    const QUIET: Duration = Duration::from_millis(300);
    const WAIT: Duration = Duration::from_secs(5);

    /// A folder of its own for one test, with a package list in it.
    fn list(test: &str) -> (PathBuf, PathBuf) {
        let folder =
            std::env::temp_dir().join(format!("dsa-channeld-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("packages.list");
        std::fs::write(
            &path,
            "com.android.vending 10010 0 /data/user/0/com.android.vending\n",
        )
        .unwrap();
        (folder, path)
    }

    /// Writes the list as the package manager does: to a new file, renamed over the old one.
    fn replace(path: &PathBuf, text: &str) {
        let temp = path.with_extension("list.tmp");
        std::fs::write(&temp, text).unwrap();
        std::fs::rename(&temp, path).unwrap();
    }

    #[test]
    fn nfr3_the_package_list_watch_wakes_for_nothing_while_the_list_stays() {
        let (folder, path) = list("stays");
        let mut watch = ListWatch::new(&path).unwrap();
        // Reading it is no change.
        let _ = std::fs::read_to_string(&path).unwrap();
        assert!(!watch.wait(Some(QUIET)).unwrap(), "woke with no change");
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn nfr3_each_new_package_list_wakes_the_watch_once() {
        let (folder, path) = list("replaced");
        let mut watch = ListWatch::new(&path).unwrap();
        for app in 0..3 {
            replace(&path, &format!("com.example.app{app} 1010{app} 0 /data\n"));
            assert!(
                watch.wait(Some(WAIT)).unwrap(),
                "a new list was not heard of"
            );
            assert!(
                !watch.wait(Some(QUIET)).unwrap(),
                "one new list woke the watch more than once"
            );
        }
        // A list written in place is heard of too.
        std::fs::write(&path, "com.google.android.gms 10020 0 /data\n").unwrap();
        assert!(
            watch.wait(Some(WAIT)).unwrap(),
            "a list written in place was not heard of"
        );
        assert!(!watch.wait(Some(QUIET)).unwrap());
        let _ = std::fs::remove_dir_all(folder);
    }
}
