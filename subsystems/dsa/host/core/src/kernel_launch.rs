//! What every host does the same way when Android's kernel is a program of the host: the kernel
//! program's arguments for a start, and the end of its process as the session hears of it.
//!
//! A host supplies where things are (its folders, the places its programs serve the guest's
//! devices at) and the names its own devices are shown under; it starts the program in its
//! container and reads its console. The rest is here, so every host starts the kernel alike.

use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// What the kernel is told while it runs, as every subsystem tells it.
pub use dsx_process::orders::KernelOrders;
use dsx_process::priority::Speed;

use crate::bootconfig::CMDLINE_FLAG;
use crate::power_hints::Performance;
use crate::session::GuestExit;
use crate::settings::SettingsStore;

/// A folder of the host the kernel reads Android's disks from, by the name its command line
/// gives the files in it (`hosted_disk=system=image/<file>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelFolder {
    pub name: &'static str,
    pub path: PathBuf,
    /// Whether the kernel may write there: the user's disk is, the system disk is not.
    pub writable: bool,
}

/// A program of the host that serves one of the guest's devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelLink {
    /// The guest's name of the device (`/dev/host-<device>`).
    pub device: &'static str,
    /// Where the program answers, in the host's own form.
    pub place: String,
    /// Whether the host's service serves it, which the kernel checks of whoever answers.
    pub by_service: bool,
    /// What the program may do with the memory the guest's program makes for its connection
    /// (`read` or `write`), when it takes that memory.
    pub memory: Option<&'static str>,
}

/// Where a program of the host offers the kernel the user's folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelOffers {
    /// Where it answers, in the host's own form.
    pub place: String,
    /// Whether it is the host's service, which the kernel checks of whoever answers.
    pub by_service: bool,
}

/// What one start of the kernel program is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelStart<'a> {
    /// The program of each of Android's processes: none, and it is the one the kernel program
    /// finds beside itself.
    pub guest_program: Option<&'a Path>,
    /// The memory the guest sees as its own, in MiB: the kernel takes it from the host only as
    /// Android uses it.
    pub memory_mb: u32,
    pub processors: u32,
    pub kernel: &'a Path,
    /// The image's command line, as checked.
    pub cmdline: &'a str,
    /// The boot's first files, with its bootconfig at the end.
    pub first_files: &'a Path,
    pub folders: &'a [KernelFolder],
    /// The user's folders their Android may show, by the names the guest mounts them by, where
    /// the kernel's process opens their files itself.
    pub shared: &'a [(String, PathBuf)],
    /// The program of the host that opens the files of the user's folders for the kernel
    /// ([`crate::kernel_shares`]).
    pub offered: Option<KernelOffers>,
    pub links: &'a [KernelLink],
    /// The guest's sockets that programs of the host connect to through the kernel, each as
    /// `--reach` takes it: `<place>=<path in the guest>`.
    pub reaches: &'a [String],
    /// The options that name the host's own devices as the user knows them, each with its value.
    pub names: &'a [(&'static str, String)],
    /// Whether the key of the disk Android's data is on comes first on the kernel's input.
    pub data_disk: bool,
    /// The file for the last lines of Android's log, in the host's own form
    /// ([`dsx_process::last_lines`]).
    pub last_lines: Option<&'a str>,
}

/// The memory a start gives the kernel, in MiB: all the host has (`host_kb`), or the user's limit
/// (`limit_mb`, 0 for none) when that is less. It is what Android may use, not what it is given:
/// the kernel takes each page from the host as it is first used, so nothing is kept for it.
pub fn memory_mb(host_kb: u64, limit_mb: u32) -> u32 {
    let host = u32::try_from(host_kb / 1024).unwrap_or(u32::MAX);
    match limit_mb {
        0 => host,
        limit => limit.min(host),
    }
}

/// [`memory_mb`] with the limit `user` has in `settings` as a start asks for it. Settings that
/// cannot be read stop no start: the log says so, and there is no limit then.
pub fn user_memory_mb(settings: &dyn SettingsStore, user: &str, host_kb: u64) -> u32 {
    let limit = match settings.get(user) {
        Ok(settings) => settings.memory_limit_mb,
        Err(why) => {
            eprintln!("Android starts with no limit of its memory: {why}");
            0
        }
    };
    memory_mb(host_kb, limit)
}

/// The kernel program's arguments for `start`.
pub fn arguments(start: &KernelStart<'_>) -> Vec<String> {
    let mut arguments = Vec::new();
    if let Some(program) = start.guest_program {
        arguments.extend(["--guest-program".to_owned(), program.display().to_string()]);
    }
    arguments.extend([
        "--power-button".to_owned(),
        "--orders".to_owned(),
        // It says when it ends wrongly, in the word the record gives it first on its input.
        dsx_process::crash::OPTION.to_owned(),
        "--memory".to_owned(),
        start.memory_mb.to_string(),
    ]);
    let mut option = |name: &str, value: String| arguments.extend([name.to_owned(), value]);
    option("--first-files", start.first_files.display().to_string());
    for (name, value) in start.names {
        option(name, value.clone());
    }
    for folder in start.folders {
        option(
            "--folder",
            format!("{}={}", folder.name, folder.path.display()),
        );
    }
    for (name, path) in start.shared {
        option("--folder", format!("{name}={}", path.display()));
    }
    if let Some(offers) = &start.offered {
        let kind = match offers.by_service {
            true => "--service-offered",
            false => "--offered",
        };
        option(kind, offers.place.clone());
    }
    if start.data_disk {
        option("--disk-key", crate::data_disk::DATA_DISK.to_owned());
    }
    if let Some(file) = start.last_lines {
        option(dsx_process::last_lines::OPTION, file.to_owned());
    }
    for link in start.links {
        let kind = match link.by_service {
            true => "--service-link",
            false => "--link",
        };
        option(kind, format!("{}={}", link.device, link.place));
    }
    for link in start.links {
        if let Some(access) = link.memory {
            option("--link-memory", format!("{}={access}", link.device));
        }
    }
    for reach in start.reaches {
        option("--reach", reach.clone());
    }
    arguments.push(start.kernel.display().to_string());
    // The boot's secret is in the bootconfig at the end of the first files.
    arguments.push(format!(
        "maxcpus={} {} {}",
        start.processors,
        CMDLINE_FLAG,
        start.cmdline.trim()
    ));
    arguments
}

/// Android works as `performance` says by the priority the host gives its processes.
impl From<Performance> for Speed {
    fn from(performance: Performance) -> Speed {
        match performance {
            Performance::Full => Speed::Full,
            Performance::Normal => Speed::Usual,
            Performance::Efficient => Speed::Frugal,
        }
    }
}

/// The end of the kernel's process, which the thread that reads its console tells.
#[derive(Default)]
pub struct KernelEnd {
    end: Mutex<End>,
    ended: Condvar,
}

#[derive(Default)]
struct End {
    /// The code the kernel's process ended with, or why that is not known.
    code: Option<Result<u32, String>>,
    tell: Option<GuestExit>,
}

impl KernelEnd {
    fn lock(&self) -> MutexGuard<'_, End> {
        self.end.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The kernel's process ended with `code`: whoever waits or asked to be told hears it.
    pub fn ended(&self, code: Result<u32, String>) {
        let tell = {
            let mut end = self.lock();
            end.code = Some(code);
            end.tell.take()
        };
        self.ended.notify_all();
        if let Some(tell) = tell {
            tell.ended();
        }
    }

    /// Waits up to `timeout` for the end, and says whether it came.
    pub fn wait(&self, timeout: Duration) -> bool {
        let (end, _) = self
            .ended
            .wait_timeout_while(self.lock(), timeout, |end| end.code.is_none())
            .unwrap_or_else(|e| e.into_inner());
        end.code.is_some()
    }

    /// The code the kernel's process ended with, or why that is not known, once it has.
    pub fn code(&self) -> Option<Result<u32, String>> {
        self.lock().code.clone()
    }

    /// How the kernel ended by itself, once it has.
    pub fn exited(&self) -> Option<String> {
        self.lock().code.as_ref().map(how)
    }

    /// Tells `exit` when the kernel has ended (at once, when it has), with a line in the log of
    /// `id`, the user's name for their Android.
    pub fn tell(&self, id: &str, exit: GuestExit) {
        let mut end = self.lock();
        if end.code.is_some() {
            drop(end);
            exit.ended();
            return;
        }
        let id = id.to_owned();
        end.tell = Some(GuestExit::new(move || {
            eprintln!("{id}: Android's kernel has ended");
            exit.ended();
        }));
    }
}

/// How a kernel's process that ended with `code` did.
fn how(code: &Result<u32, String>) -> String {
    match code {
        Ok(code) => match dsx_process::ended::by_the_host(*code) {
            Some(why) => format!("the computer's system ended Android's kernel: {why}"),
            None => format!("Android's kernel ended by itself (code {code})"),
        },
        Err(why) => format!("Android's kernel ended by itself ({why})"),
    }
}

/// What a start boots, as `boot` finds and checks it, and what `key` gives for the disk Android's
/// data is on. The computer's hardware takes its time to open the key, and neither tells the other
/// anything, so both are asked at once.
pub fn boot_and_key<B>(
    boot: impl FnOnce() -> Result<B, String>,
    key: Option<impl FnOnce() -> Result<crate::host_keys::Secret, String> + Send>,
) -> (
    Result<B, String>,
    Option<Result<crate::host_keys::Secret, String>>,
) {
    std::thread::scope(|scope| {
        let key = key.map(|key| scope.spawn(key));
        (boot(), key.map(joined))
    })
}

/// What the thread `of` a start came to. One that ended in a panic stops the start, as an error
/// of its work does.
pub fn joined<T>(of: std::thread::ScopedJoinHandle<'_, Result<T, String>>) -> Result<T, String> {
    of.join()
        .unwrap_or_else(|_| Err("a part of the start ended before it was done".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// What is booted waits here until the key is asked for, which a start that did one after the
    /// other would never do.
    #[test]
    fn nfr4_the_data_disks_key_is_asked_for_while_the_start_looks_at_what_it_boots() {
        let (asked, hear) = std::sync::mpsc::channel();
        let key = move || {
            let _ = asked.send(());
            Err("no key here".to_owned())
        };
        let boot = || {
            hear.recv_timeout(std::time::Duration::from_secs(20))
                .map_err(|why| format!("the key was not asked for: {why}"))
        };
        let (boot, key) = boot_and_key(boot, Some(key));
        assert_eq!(boot, Ok(()));
        assert_eq!(key.unwrap().err(), Some("no key here".to_owned()));
    }

    #[test]
    fn fr32_the_kernel_is_given_the_users_limit_or_all_the_host_has() {
        const HOST_KB: u64 = 16 << 20;
        let settings = crate::settings::MemorySettings::default();
        assert_eq!(user_memory_mb(&settings, "me", HOST_KB), 16384, "no limit");
        let limited = |mb| {
            let mut changed = settings.get("me").unwrap();
            changed.memory_limit_mb = mb;
            settings.set("me", &changed).unwrap();
            // The next start asks again.
            user_memory_mb(&settings, "me", HOST_KB)
        };
        assert_eq!(limited(4096), 4096);
        assert_eq!(limited(65536), 16384, "never more than the host has");
        assert_eq!(limited(0), 16384, "the limit is gone");
        limited(4096);
        assert_eq!(
            user_memory_mb(&settings, "another", HOST_KB),
            16384,
            "each user has their own"
        );
    }

    #[test]
    fn fr48_the_kernel_program_is_given_the_same_arguments_on_every_host() {
        let folders = [KernelFolder {
            name: "image",
            path: PathBuf::from("/i"),
            writable: false,
        }];
        let links = [
            KernelLink {
                device: "control",
                place: "/s/control".into(),
                by_service: true,
                memory: None,
            },
            KernelLink {
                device: "graphics",
                place: "/u/graphics".into(),
                by_service: false,
                memory: Some("write"),
            },
        ];
        let names = [("--guest-name", "Android".to_owned())];
        let shared = [("share-Pictures".to_owned(), PathBuf::from("/h/Pictures"))];
        let arguments = arguments(&KernelStart {
            guest_program: Some(Path::new("/p/guest")),
            memory_mb: 8192,
            processors: 8,
            kernel: Path::new("/k/Image"),
            cmdline: " ro ",
            first_files: Path::new("/b/first-files"),
            folders: &folders,
            shared: &shared,
            offered: Some(KernelOffers {
                place: "/s/shares".into(),
                by_service: true,
            }),
            links: &links,
            reaches: &["/s/logdr=/dev/socket/logdr".to_owned()],
            names: &names,
            data_disk: true,
            last_lines: Some("lines"),
        });
        let expected = [
            "--guest-program",
            "/p/guest",
            "--power-button",
            "--orders",
            "--crash-watch",
            "--memory",
            "8192",
            "--first-files",
            "/b/first-files",
            "--guest-name",
            "Android",
            "--folder",
            "image=/i",
            "--folder",
            "share-Pictures=/h/Pictures",
            "--service-offered",
            "/s/shares",
            "--disk-key",
            crate::data_disk::DATA_DISK,
            "--last-lines",
            "lines",
            "--service-link",
            "control=/s/control",
            "--link",
            "graphics=/u/graphics",
            "--link-memory",
            "graphics=write",
            "--reach",
            "/s/logdr=/dev/socket/logdr",
            "/k/Image",
        ];
        assert_eq!(arguments[..expected.len()], expected);
        assert_eq!(
            arguments.last().unwrap(),
            &format!("maxcpus=8 {CMDLINE_FLAG} ro")
        );
    }

    #[test]
    fn fr10_android_works_as_fast_as_the_power_hints_want() {
        for (wanted, speed) in [
            (Performance::Full, Speed::Full),
            (Performance::Normal, Speed::Usual),
            (Performance::Efficient, Speed::Frugal),
        ] {
            assert_eq!(Speed::from(wanted), speed);
        }
    }

    #[test]
    fn fr48_the_session_hears_of_the_kernels_end_once() {
        let end = KernelEnd::default();
        assert!(!end.wait(Duration::ZERO));
        assert_eq!(end.exited(), None);
        let told = Arc::new(AtomicBool::new(false));
        let heard = Arc::clone(&told);
        end.tell(
            "a",
            GuestExit::new(move || heard.store(true, Ordering::SeqCst)),
        );
        end.ended(Ok(3));
        assert!(told.load(Ordering::SeqCst));
        assert!(end.wait(Duration::ZERO));
        assert_eq!(
            end.exited().as_deref(),
            Some("Android's kernel ended by itself (code 3)")
        );
    }

    /// The user's folders are the kernel's own, by the names the guest mounts them by: no file
    /// server and no connection carries them.
    #[test]
    fn fr29_the_kernel_is_given_the_users_folders_by_the_names_the_guest_mounts() {
        let folders = [KernelFolder {
            name: crate::hosted_boot::USER_FOLDER,
            path: PathBuf::from("/disks"),
            writable: true,
        }];
        let shared = [(
            crate::hosted_boot::shared_folder("Pictures"),
            PathBuf::from("/home/a/Pictures"),
        )];
        let arguments = arguments(&KernelStart {
            guest_program: None,
            memory_mb: 1,
            processors: 1,
            kernel: Path::new("/k"),
            cmdline: "",
            first_files: Path::new("/f"),
            folders: &folders,
            shared: &shared,
            offered: None,
            links: &[],
            reaches: &[],
            names: &[],
            data_disk: false,
            last_lines: None,
        });
        let given: Vec<&str> = (arguments.windows(2))
            .filter(|pair| pair[0] == "--folder")
            .map(|pair| pair[1].as_str())
            .collect();
        assert_eq!(given, ["user=/disks", "share-Pictures=/home/a/Pictures"]);
    }

    /// A kernel's process that the computer's system ended said nothing itself.
    #[test]
    fn nfr5_a_kernel_that_the_computers_system_ended_is_told_with_what_ended_it() {
        let (code, what) = if cfg!(windows) {
            (0xC000_0005, "exception 0xc0000005")
        } else {
            (128 + 9, "signal 9 ")
        };
        let end = KernelEnd::default();
        end.ended(Ok(code));
        let said = end.exited().unwrap();
        assert!(said.contains(what), "{said}");
    }
}
