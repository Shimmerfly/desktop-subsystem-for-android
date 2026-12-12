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
//! A process that stays unfrozen and runs where it is (a binder call or an alarm wakes it) does
//! none of those. For it, the pageout's watch arms a CPU stall trigger ([`RUN_TRIGGER`]) on the
//! `cpu.pressure` file of each process group as the group appears, and the kernel wakes the
//! watch with `POLLPRI` when that process has run ([`RunTriggers`]). The trigger is closed when
//! the group goes.
//!
//! The names and the triggers' bookkeeping are read and tested on any platform; [`system`]
//! watches the folders and arms the triggers on Linux and Android.

use std::collections::BTreeMap;

use crate::pageout::{FIRST_APPLICATION_UID, NETWORK_STACK_UID, PER_USER_RANGE};

/// The trigger the pageout arms on each app process group's `cpu.pressure`: wake the watch when
/// the group's tasks have waited at least 1 microsecond in total for a CPU within 2 seconds.
///
/// Why 1 microsecond: a process that is idle has no task that can run, so its group's CPU stall
/// does not grow at all, and no threshold above zero fires for it. A process that runs has a task
/// made runnable before it is on a CPU (a binder thread woken by a call, a looper woken by an
/// alarm), and the kernel counts that wait, from the wakeup to the switch onto the CPU, as stall
/// of the group: a few microseconds on an idle virtual CPU, more when it waits behind another
/// task, and once for each thread a run wakes. 1 is the smallest threshold the kernel takes (it
/// refuses 0), so the shortest run is heard, and an idle process never is.
///
/// Why 2 seconds: the shortest window the kernel lets a process without `CAP_SYS_RESOURCE` use.
/// Such a trigger is checked by the kernel's own averaging work, which runs every 2 seconds and
/// only while the group has activity; a privileged one would start a real-time kernel thread
/// (`psimon`) for every process group. The kernel signals a trigger at most once per window, so
/// a process that keeps running costs one read of its own `/proc` files every 2 seconds, and an
/// idle one nothing.
pub const RUN_TRIGGER: &str = "some 1 2000000";

/// The `cpu.pressure` file in a process group's folder, where [`RUN_TRIGGER`] is armed.
pub const CPU_PRESSURE: &str = "cpu.pressure";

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

/// Arms [`RUN_TRIGGER`] on one process group: the kernel's `cpu.pressure`, or a test's fake. The
/// trigger stays armed while the value lives, and dropping it closes it.
pub trait ArmTrigger {
    type Trigger;
    /// Arms the trigger on the process group in the folder `group`. An error of kind
    /// `NotFound` means the group is already gone: its process came and went.
    fn arm(&mut self, group: &str) -> std::io::Result<Self::Trigger>;
}

/// What a wait saw on one armed trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// The kernel signalled it (`POLLPRI`): the group's process ran.
    Fired,
    /// The file is no longer there (`POLLERR`): the group was removed.
    Gone,
}

/// The armed CPU stall triggers of the app process groups, one for each group, by its folder.
pub struct RunTriggers<A: ArmTrigger> {
    arm: A,
    armed: BTreeMap<String, (i32, A::Trigger)>,
}

impl<A: ArmTrigger> RunTriggers<A> {
    pub fn new(arm: A) -> RunTriggers<A> {
        RunTriggers {
            arm,
            armed: BTreeMap::new(),
        }
    }

    /// The process group of `pid` appeared in the folder `group`: arms its trigger, unless it is
    /// armed already. `Err` says why it cannot be armed, for the log; a group already gone is
    /// not an error.
    pub fn appeared(&mut self, group: &str, pid: i32) -> Result<(), String> {
        if self.armed.contains_key(group) {
            return Ok(());
        }
        match self.arm.arm(group) {
            Ok(trigger) => {
                self.armed.insert(group.to_string(), (pid, trigger));
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "cannot arm a CPU stall trigger on {group}/{CPU_PRESSURE}: {error}"
            )),
        }
    }

    /// The process group in the folder `group` was removed: closes its trigger. Whether one
    /// was armed.
    pub fn gone(&mut self, group: &str) -> bool {
        self.armed.remove(group).is_some()
    }

    /// Whether a trigger is armed on the group in the folder `group`.
    pub fn is_armed(&self, group: &str) -> bool {
        self.armed.contains_key(group)
    }

    /// The armed triggers, by the folder of their group.
    pub fn armed(&self) -> impl Iterator<Item = (&str, &A::Trigger)> {
        self.armed
            .iter()
            .map(|(group, (_, trigger))| (group.as_str(), trigger))
    }

    /// The folders of the groups armed, for a check of which still exist.
    pub fn groups(&self) -> Vec<String> {
        self.armed.keys().cloned().collect()
    }

    /// Takes in what a wait saw, by the folder of each group, and says which processes ran.
    /// A trigger whose group is gone is closed.
    pub fn seen(&mut self, seen: &[(String, Seen)]) -> Vec<i32> {
        let mut ran = Vec::new();
        for (group, what) in seen {
            match what {
                Seen::Fired => {
                    if let Some((pid, _)) = self.armed.get(group) {
                        ran.push(*pid);
                    }
                }
                Seen::Gone => {
                    self.gone(group);
                }
            }
        }
        ran
    }
}

/// The inotify watch on the groups and the CPU stall triggers, on Linux and Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use super::{pid_dir, uid_dir, watched_uid, Change, PARENTS};
    use super::{ArmTrigger, RunTriggers, Seen, CPU_PRESSURE, RUN_TRIGGER};

    /// `CAP_DAC_OVERRIDE`: reaching a file whose mode does not let the caller reach it. Only the
    /// opening of a group's `cpu.pressure` ([`KernelArm`]) and the watch on a group made a moment
    /// ago ([`AppCgroups`]) use it.
    pub const CAP_DAC_OVERRIDE: u32 = 1;
    /// `CAP_SYS_RESOURCE`: with it in effect, the kernel takes a stall trigger as a privileged
    /// one and starts a real-time thread for its group.
    pub const CAP_SYS_RESOURCE: u32 = 24;
    /// `CAP_SYS_ADMIN`: the kernel asks it of `FITRIM`, which the disk trim makes once for
    /// each build (`crate::data_disk`). It is in effect only around that call
    /// ([`with_capability`]).
    pub const CAP_SYS_ADMIN: u32 = 21;

    const CAPABILITY_VERSION_3: u32 = 0x2008_0522;

    #[repr(C)]
    struct CapHeader {
        version: u32,
        pid: libc::c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CapData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }

    /// The calling thread's capability sets. Capabilities belong to each thread: `pid` 0 is the
    /// thread itself.
    fn capabilities() -> std::io::Result<[CapData; 2]> {
        let mut header = CapHeader {
            version: CAPABILITY_VERSION_3,
            pid: 0,
        };
        let mut data = [CapData::default(); 2];
        // SAFETY: the header and the two data words live through the call, as version 3 asks.
        let done = unsafe {
            libc::syscall(
                libc::SYS_capget,
                &mut header as *mut CapHeader,
                data.as_mut_ptr(),
            )
        };
        if done < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(data)
    }

    fn set_capabilities(data: &[CapData; 2]) -> std::io::Result<()> {
        let mut header = CapHeader {
            version: CAPABILITY_VERSION_3,
            pid: 0,
        };
        // SAFETY: the header and the two data words live through the call, as version 3 asks.
        let done = unsafe {
            libc::syscall(
                libc::SYS_capset,
                &mut header as *mut CapHeader,
                data.as_ptr(),
            )
        };
        if done < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn set_effective(data: &mut [CapData; 2], cap: u32, on: bool) {
        let (word, bit) = ((cap / 32) as usize, 1u32 << (cap % 32));
        if on && data[word].permitted & bit != 0 {
            data[word].effective |= bit;
        } else {
            data[word].effective &= !bit;
        }
    }

    /// Takes `cap` out of the calling thread's effective set. It stays permitted, so a thread
    /// can put it in effect again for one call; threads started from this one afterwards start
    /// without it in effect too.
    pub fn lower_capability(cap: u32) -> std::io::Result<()> {
        let mut data = capabilities()?;
        set_effective(&mut data, cap, false);
        set_capabilities(&data)
    }

    /// Runs `call` with `cap` in the calling thread's effective set, and takes it out again at
    /// once. `cap` must be permitted; one that is not stays out of effect, and the call then
    /// fails as the kernel refuses it.
    pub fn with_capability<T>(cap: u32, call: impl FnOnce() -> T) -> std::io::Result<T> {
        let saved = capabilities()?;
        let mut raised = saved;
        set_effective(&mut raised, cap, true);
        set_capabilities(&raised)?;
        // A call that fails reads its error inside `call`, before this changes it.
        let result = call();
        set_capabilities(&saved)?;
        Ok(result)
    }

    /// Opens a group's `cpu.pressure` for writing a trigger. zygote makes each app process's
    /// group as root, so the file is root's and mode 0644: the thread puts `CAP_DAC_OVERRIDE`
    /// in effect for this one open and takes it out again at once. It also takes
    /// `CAP_SYS_RESOURCE` out for the open, since the kernel decides from the opener's
    /// capabilities whether a trigger is privileged, and a privileged one would start a
    /// real-time kernel thread for each group instead of riding on its averaging work.
    fn open_for_trigger(path: &Path) -> std::io::Result<OwnedFd> {
        let name = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        let saved = capabilities()?;
        let mut opening = saved;
        set_effective(&mut opening, CAP_DAC_OVERRIDE, true);
        set_effective(&mut opening, CAP_SYS_RESOURCE, false);
        set_capabilities(&opening)?;
        // SAFETY: open takes a valid C string and flags and returns a descriptor or -1.
        let fd = unsafe {
            libc::open(
                name.as_ptr(),
                libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        let error = std::io::Error::last_os_error();
        let restored = set_capabilities(&saved);
        if fd < 0 {
            return Err(error);
        }
        // SAFETY: the descriptor was just opened and is owned here alone.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        restored?;
        Ok(fd)
    }

    /// Arms [`RUN_TRIGGER`] on a group's `cpu.pressure`, which the kernel then signals with
    /// `POLLPRI` each time the group's process has run.
    pub struct KernelArm;

    impl ArmTrigger for KernelArm {
        type Trigger = OwnedFd;

        fn arm(&mut self, group: &str) -> std::io::Result<OwnedFd> {
            let fd = open_for_trigger(&Path::new(group).join(CPU_PRESSURE))?;
            let text = format!("{RUN_TRIGGER}\0");
            // SAFETY: the buffer is valid for its length; the kernel copies it.
            let written = unsafe { libc::write(fd.as_raw_fd(), text.as_ptr().cast(), text.len()) };
            if written < 0 {
                let error = std::io::Error::last_os_error();
                // The group was removed between the open and the write.
                if error.raw_os_error() == Some(libc::ENODEV) {
                    return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
                }
                return Err(error);
            }
            Ok(fd)
        }
    }

    enum Watch {
        /// A folder that holds `uid_<uid>` groups.
        Parent(PathBuf),
        /// A `uid_<uid>` group, which holds `pid_<pid>` groups.
        Uid(PathBuf),
        /// A process group's `cgroup.events`.
        Events,
    }

    /// The watch: one inotify descriptor, which the caller polls for `POLLIN`, and, when each
    /// process is watched, a CPU stall trigger on each process group, polled for `POLLPRI`.
    pub struct AppCgroups {
        fd: OwnedFd,
        watches: HashMap<i32, Watch>,
        /// Each process group is watched too: its `cgroup.events` (freezing, thawing) and its
        /// CPU stall trigger (running in place).
        processes: Option<RunTriggers<KernelArm>>,
        /// Folders or files that could not be watched, for the log; a process there is not
        /// heard of.
        failures: Vec<String>,
    }

    impl AppCgroups {
        /// Watches every app's group in the folders of [`PARENTS`] that exist, and, when
        /// `processes` is set, each process group: its `cgroup.events` and its CPU stall trigger.
        /// Fails when inotify cannot be had or none of the folders can be watched.
        pub fn open(processes: bool) -> std::io::Result<AppCgroups> {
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
                processes: processes.then(|| RunTriggers::new(KernelArm)),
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

        /// The armed CPU stall triggers' descriptors, in the order [`AppCgroups::triggers_seen`]
        /// takes them back, to poll for `POLLPRI`.
        pub fn trigger_fds(&self) -> Vec<RawFd> {
            self.processes.as_ref().map_or_else(Vec::new, |triggers| {
                triggers.armed().map(|(_, fd)| fd.as_raw_fd()).collect()
            })
        }

        /// Takes in the `revents` a poll gave the descriptors of [`AppCgroups::trigger_fds`], in
        /// the same order and before anything else changes the watch, and says which processes
        /// ran. A trigger whose group was removed is closed.
        pub fn triggers_seen(&mut self, revents: &[libc::c_short]) -> Vec<i32> {
            let Some(triggers) = &mut self.processes else {
                return Vec::new();
            };
            let seen: Vec<(String, Seen)> = triggers
                .armed()
                .zip(revents)
                .filter_map(|((group, _), revents)| {
                    if revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                        Some((group.to_string(), Seen::Gone))
                    } else if revents & libc::POLLPRI != 0 {
                        Some((group.to_string(), Seen::Fired))
                    } else {
                        None
                    }
                })
                .collect();
            triggers.seen(&seen)
        }

        /// What could not be watched since the last call, for the log.
        pub fn take_failures(&mut self) -> Vec<String> {
            std::mem::take(&mut self.failures)
        }

        /// Adds a watch on `path` with `CAP_DAC_OVERRIDE` in effect for that one call.
        ///
        /// libprocessgroup makes each `uid_<uid>` and `pid_<pid>` group with mkdir in the app's
        /// process while it is still root, and only then gives the folder and its files the
        /// owner and mode of the folder above it (`MkdirAndChown`). The kernel reports the
        /// folder at mkdir, so the watch that follows can land before the chown and the chmod,
        /// while the folder is root's and closed to everyone else. The daemon runs as the
        /// system user, and without the capability the kernel refused that watch ("Permission
        /// denied"), on the folder or on the `cgroup.events` inside it, and the process was
        /// never heard of. The kernel checks only for read and search here.
        fn add(&self, path: &Path, mask: u32) -> std::io::Result<i32> {
            let name = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
            with_capability(CAP_DAC_OVERRIDE, || {
                // SAFETY: the descriptor is this watch's own and the name a valid C string.
                let wd =
                    unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), name.as_ptr(), mask) };
                if wd < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(wd)
                }
            })
            .and_then(|added| added)
        }

        /// Lists a `uid_<uid>` group, which may still be root's alone for the same reason as in
        /// [`AppCgroups::add`]. Only the open needs the capability; reading the entries of an
        /// open folder is not checked again.
        fn list(group: &Path) -> Option<std::fs::ReadDir> {
            with_capability(CAP_DAC_OVERRIDE, || std::fs::read_dir(group))
                .ok()?
                .ok()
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
                    if let Some(entries) = Self::list(path) {
                        for entry in entries.flatten() {
                            if let Some(pid) = entry.file_name().to_str().and_then(pid_dir) {
                                change.started += 1;
                                self.watch_process(&entry.path(), pid);
                            }
                        }
                    }
                }
                Err(error) => self.note(path, error),
            }
        }

        fn watch_process(&mut self, group: &Path, pid: i32) {
            let Some(triggers) = &mut self.processes else {
                return;
            };
            if let Err(why) = triggers.appeared(&group.to_string_lossy(), pid) {
                self.failures.push(why);
            }
            let file = group.join("cgroup.events");
            match self.add(&file, libc::IN_MODIFY) {
                Ok(wd) => {
                    self.watches.insert(wd, Watch::Events);
                }
                Err(error) => self.note(&file, error),
            }
        }

        /// After the kernel dropped events: closes the triggers of groups that are gone, and
        /// watches the process groups that appeared meanwhile in the `uid_<uid>` groups already
        /// watched (each counts as started).
        fn rescan_processes(&mut self, change: &mut Change) {
            let Some(triggers) = &mut self.processes else {
                return;
            };
            for group in triggers.groups() {
                if !Path::new(&group).is_dir() && triggers.gone(&group) {
                    change.exited += 1;
                }
            }
            let uids: Vec<PathBuf> = self
                .watches
                .values()
                .filter_map(|w| match w {
                    Watch::Uid(p) => Some(p.clone()),
                    _ => None,
                })
                .collect();
            for uid in uids {
                let Some(entries) = Self::list(&uid) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let Some(pid) = entry.file_name().to_str().and_then(pid_dir) else {
                        continue;
                    };
                    let group = entry.path();
                    let armed = self
                        .processes
                        .as_ref()
                        .is_some_and(|t| t.is_armed(&group.to_string_lossy()));
                    if !armed {
                        change.started += 1;
                        self.watch_process(&group, pid);
                    }
                }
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
                self.rescan_processes(change);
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
                    let Some(pid) = pid_dir(name) else {
                        return;
                    };
                    if mask & libc::IN_CREATE != 0 {
                        change.started += 1;
                        self.watch_process(&group.join(name), pid);
                    } else if mask & libc::IN_DELETE != 0 {
                        change.exited += 1;
                        if let Some(triggers) = &mut self.processes {
                            triggers.gone(&group.join(name).to_string_lossy());
                        }
                    }
                }
                Watch::Events => {}
            }
        }
    }
}
