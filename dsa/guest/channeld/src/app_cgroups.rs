//! The kernel's word that an app's process started, exited, froze or thawed.
//!
//! Android puts every process zygote starts in a cgroup v2 group of its own,
//! `uid_<uid>/pid_<pid>`, under `/sys/fs/cgroup` (or under `/sys/fs/cgroup/apps` and
//! `/sys/fs/cgroup/system` where it keeps apps and the system's own users apart). The group's
//! folder is made when the process starts and removed once it has exited, and the kernel marks
//! its `cgroup.events` file modified when the process freezes or thaws, or the group empties.
//! inotify tells the daemon of each, so it learns of a process starting, ending or thawing
//! without listing `/proc`, and sleeps while none does.
//!
//! The names are read and tested on any platform; [`system`] watches the folders on Linux and
//! Android.

use crate::pageout::{FIRST_APPLICATION_UID, NETWORK_STACK_UID, PER_USER_RANGE};

/// The folders that hold the `uid_<uid>` groups, in the layouts Android uses: all of them in
/// the root, or apps in `apps` and the system's users in `system`.
pub const PARENTS: [&str; 3] = [
    "/sys/fs/cgroup",
    "/sys/fs/cgroup/apps",
    "/sys/fs/cgroup/system",
];

/// The UID of a `uid_<uid>` folder.
pub fn uid_dir(name: &str) -> Option<u32> {
    name.strip_prefix("uid_")?.parse().ok()
}

/// The process ID of a `pid_<pid>` folder.
pub fn pid_dir(name: &str) -> Option<i32> {
    name.strip_prefix("pid_")?.parse().ok()
}

/// Whether the processes of `uid` are any of the daemon's concern: an app's (its app ID at
/// least 10000, any user) or the network stack's, the processes a pageout may take.
pub fn watched_uid(uid: u32) -> bool {
    uid % PER_USER_RANGE >= FIRST_APPLICATION_UID || uid == NETWORK_STACK_UID
}

/// What the kernel said since the last read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Change {
    /// App processes that started (their group appeared).
    pub started: usize,
    /// App processes whose group was removed: they have exited.
    pub exited: usize,
    /// `cgroup.events` files modified: a process froze, thawed, or its group emptied.
    pub events: usize,
    /// The kernel dropped events (its queue overflowed): anything may have happened.
    pub overflowed: bool,
}

impl Change {
    /// Whether anything happened.
    pub fn any(&self) -> bool {
        self.started > 0 || self.exited > 0 || self.events > 0 || self.overflowed
    }
}

/// The inotify watch on the groups, on Linux and Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use super::{pid_dir, uid_dir, watched_uid, Change, PARENTS};

    enum Watch {
        /// A folder that holds `uid_<uid>` groups.
        Parent(PathBuf),
        /// A `uid_<uid>` group, which holds `pid_<pid>` groups.
        Uid(PathBuf),
        /// A process group's `cgroup.events`.
        Events,
    }

    /// The watch: one inotify descriptor, which the caller polls for `POLLIN`.
    pub struct AppCgroups {
        fd: OwnedFd,
        watches: HashMap<i32, Watch>,
        /// Whether each process group's `cgroup.events` is watched too (freezing, thawing).
        events: bool,
        /// Folders or files that could not be watched, for the log; a process there is not
        /// heard of.
        failures: Vec<String>,
    }

    impl AppCgroups {
        /// Watches every app's group in the folders of [`PARENTS`] that exist, and the
        /// `cgroup.events` of each process group when `events` is set. Fails when inotify
        /// cannot be had or none of the folders can be watched.
        pub fn open(events: bool) -> std::io::Result<AppCgroups> {
            // SAFETY: inotify_init1 takes flags and returns a new descriptor or -1.
            let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: the descriptor was just made and is owned here alone.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let mut cgroups = AppCgroups {
                fd,
                watches: HashMap::new(),
                events,
                failures: Vec::new(),
            };
            let mut parents = 0;
            let mut last_error = None;
            for parent in PARENTS {
                let path = Path::new(parent);
                if !path.is_dir() {
                    continue;
                }
                match cgroups.add(path, libc::IN_CREATE | libc::IN_DELETE | libc::IN_ONLYDIR) {
                    Ok(wd) => {
                        cgroups
                            .watches
                            .insert(wd, Watch::Parent(path.to_path_buf()));
                        parents += 1;
                        let mut ignored = Change::default();
                        cgroups.scan_parent(path, &mut ignored);
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            if parents == 0 {
                return Err(last_error.unwrap_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "no cgroup v2 folder holds the apps' groups",
                    )
                }));
            }
            Ok(cgroups)
        }

        /// The descriptor to poll for `POLLIN`.
        pub fn fd(&self) -> RawFd {
            self.fd.as_raw_fd()
        }

        /// What could not be watched since the last call, for the log.
        pub fn take_failures(&mut self) -> Vec<String> {
            std::mem::take(&mut self.failures)
        }

        fn add(&self, path: &Path, mask: u32) -> std::io::Result<i32> {
            let name = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
            // SAFETY: the descriptor is this watch's own and the name a valid C string.
            let wd = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), name.as_ptr(), mask) };
            if wd < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(wd)
            }
        }

        fn note(&mut self, path: &Path, error: std::io::Error) {
            // A group removed before its watch was added is a process that came and went.
            if error.kind() != std::io::ErrorKind::NotFound {
                self.failures
                    .push(format!("cannot watch {}: {error}", path.display()));
            }
        }

        /// Watches the `uid_<uid>` groups in `parent` that are not watched yet.
        fn scan_parent(&mut self, parent: &Path, change: &mut Change) {
            let Ok(entries) = std::fs::read_dir(parent) else {
                return;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(uid) = name.to_str().and_then(uid_dir) {
                    self.watch_uid(&entry.path(), uid, change);
                }
            }
        }

        fn watch_uid(&mut self, path: &Path, uid: u32, change: &mut Change) {
            if !watched_uid(uid) {
                return;
            }
            if self
                .watches
                .values()
                .any(|w| matches!(w, Watch::Uid(p) if p == path))
            {
                return;
            }
            match self.add(path, libc::IN_CREATE | libc::IN_DELETE | libc::IN_ONLYDIR) {
                Ok(wd) => {
                    self.watches.insert(wd, Watch::Uid(path.to_path_buf()));
                    // Processes that started before the watch: each counts as started.
                    if let Ok(entries) = std::fs::read_dir(path) {
                        for entry in entries.flatten() {
                            if entry.file_name().to_str().and_then(pid_dir).is_some() {
                                change.started += 1;
                                self.watch_process(&entry.path());
                            }
                        }
                    }
                }
                Err(error) => self.note(path, error),
            }
        }

        fn watch_process(&mut self, group: &Path) {
            if !self.events {
                return;
            }
            let file = group.join("cgroup.events");
            match self.add(&file, libc::IN_MODIFY) {
                Ok(wd) => {
                    self.watches.insert(wd, Watch::Events);
                }
                Err(error) => self.note(&file, error),
            }
        }

        /// Reads every event the kernel has queued, without waiting, and watches the groups
        /// that appeared.
        pub fn read(&mut self) -> Change {
            let mut change = Change::default();
            // Room for many events; each is 16 bytes and the name.
            let mut buffer = [0u8; 4096];
            loop {
                // SAFETY: the buffer is valid for its length and the descriptor is owned here.
                let n = unsafe {
                    libc::read(
                        self.fd.as_raw_fd(),
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                    )
                };
                if n <= 0 {
                    break;
                }
                let n = n as usize;
                let mut at = 0;
                while at + 16 <= n {
                    let word = |i: usize| {
                        u32::from_ne_bytes([
                            buffer[at + i],
                            buffer[at + i + 1],
                            buffer[at + i + 2],
                            buffer[at + i + 3],
                        ])
                    };
                    let wd = word(0) as i32;
                    let mask = word(4);
                    let len = word(12) as usize;
                    let name_bytes = &buffer[(at + 16).min(n)..(at + 16 + len).min(n)];
                    let name_end = name_bytes
                        .iter()
                        .position(|b| *b == 0)
                        .unwrap_or(name_bytes.len());
                    let name = String::from_utf8_lossy(&name_bytes[..name_end]).into_owned();
                    at += 16 + len;
                    self.take(wd, mask, &name, &mut change);
                }
            }
            change
        }

        fn take(&mut self, wd: i32, mask: u32, name: &str, change: &mut Change) {
            if mask & libc::IN_Q_OVERFLOW != 0 {
                change.overflowed = true;
                // Groups made while the queue was full are watched now.
                let parents: Vec<PathBuf> = self
                    .watches
                    .values()
                    .filter_map(|w| match w {
                        Watch::Parent(p) => Some(p.clone()),
                        _ => None,
                    })
                    .collect();
                for parent in parents {
                    self.scan_parent(&parent, change);
                }
                return;
            }
            if mask & libc::IN_IGNORED != 0 {
                // The kernel removed the watch: its folder or file is gone.
                self.watches.remove(&wd);
                return;
            }
            let path = match self.watches.get(&wd) {
                Some(Watch::Parent(p)) => Watch::Parent(p.clone()),
                Some(Watch::Uid(p)) => Watch::Uid(p.clone()),
                Some(Watch::Events) => {
                    change.events += 1;
                    return;
                }
                None => return,
            };
            match path {
                Watch::Parent(parent) => {
                    if mask & libc::IN_CREATE != 0 {
                        if let Some(uid) = uid_dir(name) {
                            self.watch_uid(&parent.join(name), uid, change);
                        }
                    }
                }
                Watch::Uid(group) => {
                    if pid_dir(name).is_none() {
                        return;
                    }
                    if mask & libc::IN_CREATE != 0 {
                        change.started += 1;
                        self.watch_process(&group.join(name));
                    } else if mask & libc::IN_DELETE != 0 {
                        change.exited += 1;
                    }
                }
                Watch::Events => {}
            }
        }
    }
}
