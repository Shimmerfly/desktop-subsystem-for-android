//! Android with its kernel as a program of this computer, on a host with Unix sockets: the
//! session's guest launcher where there is no VM.
//!
//! A start puts the kernel program in the host's container (`dsx_process::contain`) with the
//! kernel, the boot's first files and the folders of Android's disks
//! (`dsa_host_core::kernel_boot`), and names one Unix socket for each program of the host that
//! Android's services reach ([`crate::kernel_link`]): the service's own (Android's control
//! channel, its log, KeyMint's root key, adb, the sound of each app), and those of the user's
//! other programs (the graphics streams, the graphics memory, the printed documents). The
//! container is let into those folders, into the user's own only while the user shares them
//! ([`KernelShares`]), and nothing else. What the kernel prints goes to the console log.
//!
//! Android's sound, microphone, video codecs, cameras and sensors have no socket: the kernel's
//! process uses those devices itself, as the user's own program, so what the host asks of a
//! program and shows of it applies to it.
//!
//! The kernel runs as the user whose Android it is. A service that runs as another account (a
//! Linux service running as root) makes each file of a start with the user's own rights
//! ([`KernelSetup::as_user`]). The disk Android's data is on is encrypted by the kernel with a key
//! made from the KeyMint root key ([`dsa_host_core::data_disk`]), which is written at the start of
//! the kernel's input, the only way into that process no other program has.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use dsa_host_core::backup::FileAccess;
use dsa_host_core::boot_initrd::{write_boot_initrd, TransientFile};
use dsa_host_core::boot_signs::{BootSigns, BootWords};
use dsa_host_core::console_record::{ConsoleFile, ConsoleLog};
use dsa_host_core::crash_record::Records;
use dsa_host_core::device_names as device;
use dsa_host_core::file_share::{ShareHost, Sharing, FOLDERS};
use dsa_host_core::host_keys::Secret;
use dsa_host_core::host_virtualization::HostVirtualization;
use dsa_host_core::hosted_boot::shared_folder;
use dsa_host_core::kernel_launch::{
    KernelFolder, KernelLink, KernelOffers, KernelOrders, KernelStart,
};
use dsa_host_core::kernel_record::KernelRecord;
use dsa_host_core::session::{GuestExit, GuestLauncher, GuestStall};
use dsa_host_core::start_failure::{cannot_run_programs, FailureSide};
use dsa_protocol::auth::BootSecret;
use dsx_process::contain::{Contained, Container};
use dsx_process::hypervisor::Unusable;
use dsx_process::orders::Quiet;

use crate::kernel_link::{place, Form, KernelProcess};
use crate::log_reader::LogReaderPlace;

/// The name of the container the kernel runs in.
pub const KERNEL_CONTAINER: &str = "dsa-kernel";

/// What the service itself serves, each as a device of the guest, and in which form.
pub const SERVICE_DEVICES: [(&str, Form); 8] = [
    (device::CONTROL, Form::Messages),
    (device::LOG, Form::Messages),
    (device::SHELL, Form::Messages),
    (device::KEYMINT, Form::Messages),
    (device::ADB, Form::Bytes),
    (APP_AUDIO, Form::Messages),
    (LISTENING_PORTS, Form::Messages),
    (KERNEL_MEMORY, Form::Messages),
];

/// The service's channel to the kernel's process that says which app each output of Android's
/// sound plays, and takes the volumes the user sets.
pub const APP_AUDIO: &str = "app-audio";

/// The service's channel to the kernel's process that says where Android's apps listen for
/// connections, each time that changes.
pub const LISTENING_PORTS: &str = "listening-ports";

/// The service's channel to the kernel's process that asks what Android's memory is, when the
/// user's memory is counted.
pub const KERNEL_MEMORY: &str = "kernel-memory";

/// Those of [`SERVICE_DEVICES`] that the kernel's process itself connects to: a name it is given,
/// not a device of the guest.
const CHANNELS: [&str; 3] = [APP_AUDIO, LISTENING_PORTS, KERNEL_MEMORY];

/// The renderer's devices of the guest, with the port number the renderer knows each by.
pub const GRAPHICS_DEVICES: [(&str, u32); 2] = [
    (
        device::GRAPHICS,
        dsa_host_core::compositor::GRAPHICS_COMMAND_PORT,
    ),
    (
        device::GRAPHICS_PROCESS,
        dsa_host_core::compositor::GRAPHICS_PROCESS_PIPE_PORT,
    ),
];

/// The devices whose connections carry memory, with what the program that takes it does: the
/// renderer writes the graphics memory and the device lender, which shows the print panel, reads
/// each document.
pub const LINK_MEMORY: [(&str, &str); 2] =
    [(device::GRAPHICS_MEMORY, "write"), (device::PRINT, "read")];

/// The user's folders that their Android may show, as the kernel's own folders: the kernel is given
/// every one of them by name at each start, and its container is let into one while the user shares
/// it. So it reads and writes the user's files with the host's own file calls, and no file server is
/// in between.
#[derive(Clone)]
pub struct KernelShares {
    host: Arc<dyn ShareHost>,
    now: Arc<Mutex<SharesNow>>,
}

#[derive(Default)]
struct SharesNow {
    /// The folders the user shares, by their names in Android.
    shared: Vec<&'static str>,
    /// The container of the kernel that runs.
    container: Option<Arc<Container>>,
}

impl KernelShares {
    pub fn new(host: Arc<dyn ShareHost>) -> KernelShares {
        KernelShares {
            host,
            now: Arc::default(),
        }
    }

    /// Each of the user's folders that their Android may show and that they have, by the name
    /// the kernel gives it.
    pub fn folders(&self) -> Vec<(String, PathBuf)> {
        FOLDERS
            .iter()
            .filter_map(|name| Some((shared_folder(name), self.host.folder(name)?)))
            .collect()
    }

    /// Lets the kernel's container into each folder `sharing` shares, and out of the others: the one
    /// that runs now, and each that starts from now on.
    pub fn follow(&self, sharing: &Sharing) {
        let mut now = lock(&self.now);
        now.shared = (FOLDERS.into_iter())
            .filter(|name| sharing.shares(name))
            .collect();
        if let Some(container) = &now.container {
            for name in FOLDERS {
                self.set(container, name, now.shared.contains(&name));
            }
        }
    }

    /// The kernel in `container` has started: it is let into what is shared. Its profile names none
    /// of these folders, since what a profile lets a program into cannot be taken back.
    fn started(&self, container: Arc<Container>) {
        let mut now = lock(&self.now);
        for name in &now.shared {
            self.set(&container, name, true);
        }
        now.container = Some(container);
    }

    fn ended(&self) {
        lock(&self.now).container = None;
    }

    fn set(&self, container: &Container, name: &str, shares: bool) {
        let Some(path) = self.host.folder(name) else {
            return;
        };
        let (done, what) = match shares {
            true => (container.admit_writing(&path), "let into"),
            false => (container.dismiss(&path), "let out of"),
        };
        if let Err(why) = done {
            eprintln!("Android could not be {what} {}: {why}", path.display());
        }
    }
}

/// What one start boots.
pub struct KernelBoot {
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    pub cmdline: String,
    pub version: String,
    pub memory_mb: u32,
    pub processors: u32,
    pub folders: Vec<KernelFolder>,
    /// What the bootconfig says of how the image was checked, and the rest of its lines.
    pub bootconfig: String,
    /// Android's ramdisk property file, when the start sets any.
    pub properties: Option<String>,
}

/// Where each start's [`KernelBoot`] comes from.
pub type KernelBootSource = Box<dyn FnMut() -> Result<KernelBoot, String> + Send>;

/// The key of the disk Android's data is on, or why there is none, asked at each start that
/// names that disk.
pub type DataDiskKey = Box<dyn FnMut() -> Result<Secret, String> + Send>;

/// What Android cannot run without, which the session asks for: the user's window manager.
pub type Prerequisite = Box<dyn dsa_host_core::window_manager::Kept>;

/// Runs what reads a kernel's console on a thread of its own, or says why there is none.
type Reading = Box<dyn FnMut(Box<dyn FnOnce() + Send>) -> io::Result<()> + Send>;

/// How long the last of the console may take to come once the kernel has ended.
const CONSOLE_DRAIN: Duration = Duration::from_secs(2);

/// What a host starts Android's kernel with.
pub struct KernelSetup {
    /// The user's name for their Android, which the log goes by.
    pub id: String,
    /// The account of the user whose Android it is, where this process runs as another; without
    /// it, the kernel runs as this process's own user.
    pub account: Option<String>,
    /// The kernel program, beside the program of the guest's processes.
    pub program: PathBuf,
    pub console_log: PathBuf,
    /// What this host says of a late boot that no other host would.
    pub words: BootWords<'static>,
    /// Where each start's first files are, in a folder of their own that goes with the start.
    pub boot_dir: PathBuf,
    /// The programs of the host that serve the guest ([`links`]).
    pub links: Vec<KernelLink>,
    /// The folders those programs' sockets are in, where the kernel says it listens again.
    pub link_folders: Vec<PathBuf>,
    /// The options that name the host's own devices as the user knows them, each with its value.
    pub names: Vec<(&'static str, String)>,
    /// Where the service reaches logd's reader socket through the kernel's process.
    pub log_reader: LogReaderPlace,
    /// What else of the host the kernel reads for its devices, where the host has it.
    pub reads: Vec<PathBuf>,
    /// The sockets of the host's other programs that the kernel's devices connect to, where the
    /// host has them.
    pub sockets: Vec<PathBuf>,
    /// Runs work on the user's files with the user's own rights, for a service that runs as
    /// another account; without it, this process is the user's.
    pub as_user: Option<FileAccess>,
}

/// Starts and stops Android's kernel process.
pub struct KernelLauncher {
    setup: KernelSetup,
    boot: KernelBootSource,
    prerequisite: Option<Prerequisite>,
    data_disk_key: Option<DataDiskKey>,
    /// The user's folders their Android may show: without them, it shows none.
    shares: Option<KernelShares>,
    reading: Reading,
    /// Where a program of the user's offers the kernel their folders, on a host that lets only
    /// such a program into them.
    offers: Option<PathBuf>,
    kernel: KernelProcess,
    /// What the kernel that runs is told.
    orders: KernelOrders,
    running: Option<Running>,
    /// What the boots showed, for a start that fails or is late.
    record: KernelRecord,
    /// Says whether this computer can run Android's programs now, before each start.
    hypervisor: fn() -> Result<(), Unusable>,
}

struct Running {
    /// The address of this start's Android.
    address: String,
    kernel: Arc<Contained>,
    /// The folder of the user's disk, whose volume `volume_watch` watches once Android has booted.
    #[cfg(target_os = "macos")]
    user_folder: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    volume_watch: Option<crate::volume_watch::VolumeWatch>,
}

/// The folder of the user's disk among the `folders` a kernel is given.
#[cfg(target_os = "macos")]
fn user_folder(folders: &[KernelFolder]) -> Option<PathBuf> {
    let user = |folder: &&KernelFolder| folder.name == dsa_host_core::hosted_boot::USER_FOLDER;
    folders.iter().find(user).map(|folder| folder.path.clone())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `work` with the user's own rights, where `as_user` gives them.
pub fn with_rights<T>(
    as_user: Option<&FileAccess>,
    work: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let Some(as_user) = as_user else {
        return work();
    };
    let (mut work, mut done) = (Some(work), None);
    as_user(&mut || done = work.take().map(|work| work()))?;
    done.unwrap_or_else(|| Err("nothing ran with the user's rights".to_owned()))
}

/// One boot's first files, in a folder of their own: they hold the boot's secret, and the
/// container is let into the whole folder.
struct BootFolder {
    files: Option<TransientFile>,
    folder: PathBuf,
    as_user: Option<FileAccess>,
}

impl Drop for BootFolder {
    fn drop(&mut self) {
        let files = self.files.take();
        let folder = &self.folder;
        let _ = with_rights(self.as_user.as_ref(), || {
            drop(files);
            std::fs::remove_dir(folder).map_err(|why| why.to_string())
        });
    }
}

/// The two ends of a pipe, to read from and to write to, which no program started later has.
fn pipe() -> io::Result<(File, File)> {
    let mut ends = [0; 2];
    // SAFETY: room for the two descriptors.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both were just made and nothing else holds them.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    for end in [&read, &write] {
        use std::os::fd::AsRawFd;
        // SAFETY: a descriptor of this process's.
        unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((File::from(read), File::from(write)))
}

/// An ID no other start has, for the folder of its first files.
fn new_id() -> Result<String, String> {
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).map_err(|why| format!("no random numbers: {why}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The links the kernel is given: the service's sockets in the folder `service`, which the kernel
/// checks to be the host's own service when `by_service`, the renderer's for each port of
/// [`GRAPHICS_DEVICES`], and those of the programs that take a connection's memory
/// ([`LINK_MEMORY`]) in the folder `lent`.
pub fn links(
    service: &Path,
    by_service: bool,
    graphics: impl Fn(&'static str, u32) -> PathBuf,
    lent: &Path,
) -> Vec<KernelLink> {
    let link = |device, path: PathBuf, by_service, memory| KernelLink {
        device,
        place: path.display().to_string(),
        by_service,
        memory,
    };
    let service = (SERVICE_DEVICES.iter())
        .filter(|(device, _)| !CHANNELS.contains(device))
        .map(|&(device, _)| link(device, place(service, device), by_service, None));
    let graphics = (GRAPHICS_DEVICES.iter())
        .map(|&(device, port)| link(device, graphics(device, port), false, None));
    let lent = (LINK_MEMORY.iter())
        .map(|&(device, access)| link(device, place(lent, device), false, Some(access)));
    service.chain(graphics).chain(lent).collect()
}

/// The options every host names the kernel's devices with, for the service's sockets in the
/// folder `service`.
pub fn names(service: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("--guest-name", dsa_host_core::IDENTITY.guest.to_owned()),
        ("--product-name", dsa_host_core::IDENTITY.product.to_owned()),
        (
            "--app-audio",
            place(service, APP_AUDIO).display().to_string(),
        ),
        (
            "--listening-ports",
            place(service, LISTENING_PORTS).display().to_string(),
        ),
        (
            "--kernel-memory",
            place(service, KERNEL_MEMORY).display().to_string(),
        ),
    ]
}

/// What stays of each boot of the Android whose console is in `console_log`: beside it.
pub fn records(console_log: &Path, as_user: Option<FileAccess>) -> Records {
    Records::new(records_folder(console_log), as_user)
}

fn records_folder(console_log: &Path) -> PathBuf {
    console_log.with_file_name("crash")
}

/// Makes `folder`, which only the user who makes it may look into.
fn private_folder(folder: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .map_err(|why| format!("creating {}: {why}", folder.display()))
}

/// Why this computer cannot run Android's programs, if it cannot.
pub fn cannot_run() -> Option<String> {
    let why = dsx_process::hypervisor::usable().err()?;
    Some(cannot_run_programs(why, false))
}

impl KernelLauncher {
    /// Starts the user's Android with `setup`, reading the rest from `boot` at each start.
    pub fn new(setup: KernelSetup, boot: KernelBootSource) -> KernelLauncher {
        let mut record = KernelRecord::new(setup.words);
        record.keep_in(records(&setup.console_log, setup.as_user.clone()));
        KernelLauncher {
            record,
            hypervisor: dsx_process::hypervisor::usable,
            setup,
            boot,
            prerequisite: None,
            data_disk_key: None,
            shares: None,
            reading: Box::new(|read| {
                let named = thread::Builder::new().name("dsa-kernel".into());
                named.spawn(read).map(drop)
            }),
            offers: None,
            kernel: KernelProcess::default(),
            orders: KernelOrders::default(),
            running: None,
        }
    }

    /// What tells the kernel that runs how fast Android works.
    pub fn orders(&self) -> KernelOrders {
        self.orders.clone()
    }

    /// Where whoever reads Android's log while it boots counts what it shows of a late boot.
    pub fn log_signs(&self) -> Arc<Mutex<BootSigns>> {
        self.record.log_signs()
    }

    /// Has `usable` say before each start whether this computer can run Android's programs, as a
    /// computer of another kind would.
    pub fn with_hypervisor(mut self, usable: fn() -> Result<(), Unusable>) -> KernelLauncher {
        self.hypervisor = usable;
        self
    }

    /// Has the data disk's key come from `key` at each start that names that disk.
    pub fn with_data_disk_key(mut self, key: DataDiskKey) -> KernelLauncher {
        self.data_disk_key = Some(key);
        self
    }

    /// Gives each kernel the user's folders of `shares`.
    pub fn with_shares(mut self, shares: KernelShares) -> KernelLauncher {
        self.shares = Some(shares);
        self
    }

    /// Has each kernel take the user's folders from the program of theirs that offers them at
    /// `place`, in place of being let into them ([`Self::with_shares`]).
    pub fn with_offers(mut self, place: PathBuf) -> KernelLauncher {
        self.offers = Some(place);
        self
    }

    /// Has the session ask `prerequisite` for what Android cannot run without.
    pub fn with_prerequisite(mut self, prerequisite: Prerequisite) -> KernelLauncher {
        self.prerequisite = Some(prerequisite);
        self
    }

    /// Which process is the kernel, for the service's listeners.
    pub fn kernel_process(&self) -> KernelProcess {
        self.kernel.clone()
    }

    fn run(&mut self, secret: &BootSecret) -> Result<Running, String> {
        let (boot, disk_key) =
            dsa_host_core::kernel_launch::boot_and_key(&mut self.boot, self.data_disk_key.as_mut());
        let boot = boot?;
        // Android's data is never on the host's disk unencrypted: no key, no start.
        let data_disk_key = match dsa_host_core::data_disk::names_data_disk(&boot.cmdline) {
            true => Some(
                disk_key
                    .unwrap_or_else(|| Err("this host keeps no such key".to_owned()))
                    .map_err(|why| {
                        format!("the key of the disk Android's data is on cannot be had: {why}")
                    })?,
            ),
            false => None,
        };
        let setup = &self.setup;
        let as_user = setup.as_user.as_ref();
        let start = new_id()?;
        let mut first = BootFolder {
            files: None,
            folder: setup.boot_dir.join(&start),
            as_user: setup.as_user.clone(),
        };
        let first_files = first.folder.join("first-files");
        let bootconfig = boot.bootconfig.clone() + &self.record.bootconfig();
        first.files = Some(with_rights(as_user, || {
            // The files hold the boot's secret.
            private_folder(&first.folder)?;
            write_boot_initrd(
                &boot.initrd,
                boot.properties.as_deref(),
                secret,
                &bootconfig,
                &first_files,
            )
        })?);
        if let Err(why) = with_rights(as_user, || {
            private_folder(&records_folder(&setup.console_log))
        }) {
            eprintln!("what stays of Android's boots may not be kept: {why}");
        }
        // Written with the user's own rights, so a folder of theirs may be a link.
        let kept = ConsoleFile {
            path: setup.console_log.clone(),
            user_folder: None,
        };
        let last_lines = self.record.begin_lines(&kept);
        let shared = (self.shares.as_ref()).map_or_else(Vec::new, KernelShares::folders);
        let arguments = dsa_host_core::kernel_launch::arguments(&KernelStart {
            // The one beside the kernel program.
            guest_program: None,
            memory_mb: boot.memory_mb,
            processors: boot.processors,
            kernel: &boot.kernel,
            cmdline: &boot.cmdline,
            first_files: &first_files,
            folders: &boot.folders,
            shared: &shared,
            offered: self.offers.as_ref().map(|place| KernelOffers {
                place: place.display().to_string(),
                by_service: false,
            }),
            links: &setup.links,
            // Who reads Android's log reads it from logd through the kernel, with nothing between.
            reaches: &[setup.log_reader.reach()],
            names: &setup.names,
            data_disk: data_disk_key.is_some(),
            last_lines: last_lines.as_deref().and_then(Path::to_str),
        });

        let container = match &setup.account {
            Some(account) => Container::open_for(KERNEL_CONTAINER, account),
            None => Container::open(KERNEL_CONTAINER),
        }
        .map(Arc::new)
        .map_err(|why| format!("the container for Android could not be made: {why}"))?;
        with_rights(as_user, || {
            let_in(
                &container,
                setup,
                &boot,
                &first.folder,
                last_lines.as_deref(),
            )
        })?;

        let header = dsa_host_core::console_log::boot_header(
            env!("CARGO_PKG_VERSION"),
            SystemTime::now(),
            Some(&boot.version),
            arguments.last().map_or("", String::as_str),
        );
        let console = with_rights(as_user, || Ok(ConsoleLog::begin_boot(&kept, &header)))?;
        // Where the user's apps and their data are.
        let data = (boot.folders.iter())
            .find(|folder| folder.writable)
            .map(|folder| folder.path.clone());
        let no_pipe = |why| format!("the kernel's console could not be made: {why}");
        let (mut printed, output) = pipe().map_err(no_pipe)?;
        let (input, mut orders) = pipe().map_err(no_pipe)?;
        self.record.watch(&mut orders)?;
        // The key is next on the input, which the pipe holds until the kernel reads it.
        if let Some(key) = &data_disk_key {
            orders
                .write_all(key.bytes())
                .map_err(|why| format!("the kernel's input could not be written: {why}"))?;
        }
        drop(data_disk_key);
        // The thread that reads what the kernel prints is there before the program runs, so
        // nothing after the program's start can fail and leave it, or its number, behind.
        let run = self.record.started(console, data);
        let started = run.clone();
        let (follow, followed) = mpsc::channel::<(Arc<Contained>, BootFolder)>();
        let reader = {
            let (process, shares) = (self.kernel.clone(), self.shares.clone());
            move || {
                // None comes when the program could not be started.
                let Ok((kernel, first)) = followed.recv() else {
                    return;
                };
                let mut first = Some(first);
                let mut bytes = vec![0; 16 * 1024];
                while let Ok(read @ 1..) = printed.read(&mut bytes) {
                    // It prints once it has read its first files, and needs them no more.
                    first = None;
                    for fallen in run.printed(&bytes[..read]) {
                        run.fell(&fallen, &kernel);
                    }
                }
                let code = kernel.wait().map_err(|why| why.to_string());
                drop(first);
                process.ended();
                if let Some(shares) = &shares {
                    shares.ended();
                }
                run.ended(code);
            }
        };
        (self.reading)(Box::new(reader))
            .map_err(|why| format!("nothing could read the kernel's console: {why}"))?;
        self.kernel.starting();
        let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let kernel = match container.start_into(&setup.program, &words, &input, &output) {
            Ok(kernel) => kernel,
            Err(why) => {
                self.kernel.ended();
                return Err(format!(
                    "{} could not be started: {why}",
                    setup.program.display()
                ));
            }
        };
        self.kernel.started(kernel.id());
        started.runs();
        if let Some(shares) = &self.shares {
            shares.started(Arc::clone(&container));
        }
        // The kernel's end is the only one left to write with, so reading ends when it does.
        drop((input, output));
        self.orders.begin(orders);
        let kernel = Arc::new(kernel);
        // The thread waits for this alone, so it is there to take it.
        let _ = follow.send((Arc::clone(&kernel), first));
        Ok(Running {
            address: setup.log_reader.address(&start),
            kernel,
            #[cfg(target_os = "macos")]
            user_folder: user_folder(&boot.folders),
            #[cfg(target_os = "macos")]
            volume_watch: None,
        })
    }
}

/// The program of each of Android's processes, beside the kernel's.
const GUEST_PROGRAM: &str = "dsa-process";

/// Lets `container` into what a start of `boot` with `setup` uses, whose first files are in
/// `first` and whose last lines go in the file `last_lines`.
fn let_in(
    container: &Container,
    setup: &KernelSetup,
    boot: &KernelBoot,
    first: &Path,
    last_lines: Option<&Path>,
) -> Result<(), String> {
    let admit = |folder: &Path, writing: bool| {
        match writing {
            true => container.admit_writing(folder),
            false => container.admit(folder),
        }
        .map_err(|why| format!("Android could not be let into {}: {why}", folder.display()))
    };
    for folder in [setup.program.parent(), boot.kernel.parent()]
        .into_iter()
        .flatten()
        .chain([first])
    {
        admit(folder, false)?;
    }
    let guests = setup.program.with_file_name(GUEST_PROGRAM);
    container
        .guests_run(&guests)
        .map_err(|why| format!("{} is not there to run: {why}", guests.display()))?;
    for folder in &boot.folders {
        admit(&folder.path, folder.writable)?;
    }
    for path in setup.reads.iter().filter(|path| path.exists()) {
        admit(path, false)?;
    }
    if let Some(file) = last_lines {
        admit(file, true)?;
    }
    // To connect to a Unix socket is to write to it.
    for path in setup.sockets.iter().filter(|path| path.exists()) {
        admit(path, true)?;
    }
    // The kernel makes its `.listens` sockets beside the programs' own.
    for folder in &setup.link_folders {
        std::fs::create_dir_all(folder)
            .map_err(|why| format!("creating {}: {why}", folder.display()))?;
        admit(folder, true)?;
        // The host's programs the guest reaches answer in these alone.
        #[cfg(target_os = "macos")]
        container.admit_connecting(folder).map_err(|why| {
            format!(
                "Android could not be let connect to {}: {why}",
                folder.display()
            )
        })?;
    }
    Ok(())
}

impl GuestLauncher for KernelLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        if self.running.is_some() {
            return Err("Android's kernel is already running".into());
        }
        self.record.starting();
        // The programs would not even start, and could not say why.
        (self.hypervisor)().map_err(|why| cannot_run_programs(why, false))?;
        match self.run(secret) {
            Ok(running) => {
                self.running = Some(running);
                Ok(())
            }
            Err(why) => {
                // No kernel ran, so there is nothing to say of one.
                self.record.starting();
                Err(why)
            }
        }
    }

    fn stop(&mut self, timeout: Duration) -> Result<(), String> {
        let Some(running) = &self.running else {
            return Ok(());
        };
        self.record.stopping();
        running
            .kernel
            .end()
            .map_err(|why| format!("Android's kernel could not be ended: {why}"))?;
        if !self.record.wait(timeout.max(CONSOLE_DRAIN)) {
            return Err("Android's kernel has not ended yet".into());
        }
        self.record.stopped();
        self.orders.end();
        self.running = None;
        Ok(())
    }

    /// The program that shows the print dialog takes each document's memory on the `print` link ([`LINK_MEMORY`]),
    /// so nothing is shared for print documents before an app prints.
    fn prints_through_links(&self) -> bool {
        true
    }

    fn notify_prerequisite(&mut self, change: dsa_host_core::session::PrerequisiteChange) {
        if let Some(kept) = &mut self.prerequisite {
            kept.tell(Arc::new(move || change.changed()));
        }
    }

    fn prerequisite(&mut self) -> Option<String> {
        self.prerequisite.as_mut().and_then(|kept| kept.missing())
    }

    fn prerequisite_again(&self) -> Option<Instant> {
        self.prerequisite.as_ref().and_then(|kept| kept.again())
    }

    fn can_power_off(&self) -> bool {
        self.running.is_some()
    }

    /// The kernel has the image shut Android down.
    fn ask_power_off(&mut self, _within: Duration) -> Result<(), String> {
        self.orders.power_off()
    }

    fn ask_kernel_to_end(&mut self) -> Result<(), String> {
        self.orders.write_and_end()
    }

    /// The guest's kernel freezes each group of Android's programs, as it does for Android's own
    /// app freezer, so no processor of the host runs any of them. Their memory stays theirs.
    fn freeze(&mut self) -> Result<(), String> {
        self.orders.freeze()
    }

    fn thaw(&mut self) -> Result<(), String> {
        match self.running {
            Some(_) => self.orders.thaw(),
            None => Ok(()),
        }
    }

    fn exited(&mut self) -> Option<String> {
        self.record.exited()
    }

    fn starts_again(&mut self, was_up: bool) -> bool {
        self.record.starts_again(was_up)
    }

    fn notify_exit(&mut self, exit: GuestExit) -> bool {
        self.record.notify_exit(&self.setup.id, exit)
    }

    /// The kernel's process does it by itself.
    fn let_go_of_unused(&mut self, quiet: Quiet) {
        let told = match quiet {
            Quiet::Soon => self.orders.let_go_before_resting(),
            Quiet::Rests => self.orders.let_go(),
        };
        if let Err(why) = told {
            eprintln!("memory: Android's kernel keeps what it does not use: {why}");
        }
    }

    fn app_opens(&mut self, package: &str) {
        // The app starts without it too, a little later.
        if let Err(why) = self.orders.opens(package) {
            eprintln!("Android's kernel was not told that {package} opens: {why}");
        }
    }

    #[cfg(target_os = "macos")]
    fn watch_disk_volume(&mut self, changed: dsa_host_core::host_volume::VolumeChanged) {
        let Some(running) = &mut self.running else {
            return;
        };
        let Some(folder) = &running.user_folder else {
            return;
        };
        match crate::volume_watch::VolumeWatch::start(folder, changed) {
            Ok(watch) => running.volume_watch = Some(watch),
            Err(why) => eprintln!(
                "disk: the volume of Android's data cannot be watched, so Android sees a change \
                 of its free space only at its own look, once a minute: {why}"
            ),
        }
    }

    /// Linux tells only a program with `CAP_SYS_ADMIN` of the changes on a whole file system
    /// (fanotify's marks on one), which the service does not have. Android sees the change at its
    /// own look, once a minute, which asks the host then.
    #[cfg(target_os = "linux")]
    fn watch_disk_volume(&mut self, _changed: dsa_host_core::host_volume::VolumeChanged) {}

    fn diagnostics(&mut self) -> Option<String> {
        self.record.diagnostics()
    }

    fn crash_console(&mut self) -> Option<String> {
        self.record.crash_console()
    }

    fn failure_side(&mut self) -> FailureSide {
        self.record.failure_side()
    }

    /// These hosts have no switch, feature or boot setting of virtualization to read: a start
    /// that cannot run here says why by itself, and never that virtualization is off.
    fn host_virtualization(&mut self) -> HostVirtualization {
        HostVirtualization::unknown()
    }

    fn explain_stall(&mut self, stall: GuestStall) -> Option<String> {
        self.record.explain_stall(stall)
    }

    fn agent_refused_for_keys(&mut self) -> bool {
        self.record.agent_refused_for_keys()
    }

    /// Which start of Android runs, and where the service reaches logd's reader socket of it. The
    /// programs beside the service find the kernel by the sockets in the user's folder.
    fn vm_id(&self) -> Option<String> {
        Some(self.running.as_ref()?.address.clone())
    }

    /// The renderer is told no cap here: it takes what the guest lends it.
    fn graphics_window(&self) -> Option<dsa_host_core::graphics_memory::DataWindow> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr29_the_kernel_is_given_the_users_folders_by_name_at_every_start() {
        // A user with two of the folders, the second under another name.
        let shares = KernelShares::new(Arc::new(dsa_host_core::file_share::PlainShareHost {
            folders: vec![
                ("Pictures".into(), "/home/ann/Pictures".into()),
                ("Videos".into(), "/home/ann/Movies".into()),
            ],
        }));
        // All the user has, shared or not: which of them the container is let into is the
        // setting's.
        assert_eq!(
            shares.folders(),
            [
                ("share-Pictures".to_owned(), "/home/ann/Pictures".into()),
                ("share-Videos".to_owned(), "/home/ann/Movies".into()),
            ]
        );
        // A kernel that starts is let into what is shared when it starts.
        let sharing = |on| Sharing {
            on,
            folders: vec!["Videos".into(), "Music".into()],
        };
        shares.follow(&sharing(true));
        assert_eq!(lock(&shares.now).shared, ["Music", "Videos"]);
        shares.follow(&sharing(false));
        assert!(lock(&shares.now).shared.is_empty());
    }

    /// A launcher whose program is `bin/dsa-kernel` in `folder`, with the program of Android's
    /// processes beside it as in every installation, where nothing is a program yet.
    fn launcher(folder: &Path) -> KernelLauncher {
        let _ = std::fs::remove_dir_all(folder);
        for made in ["bin", "image", "disks", "boots"] {
            std::fs::create_dir_all(folder.join(made)).unwrap();
        }
        let program = folder.join("bin/dsa-kernel");
        std::fs::write(&program, "not a program").unwrap();
        std::fs::write(program.with_file_name(GUEST_PROGRAM), "not a program").unwrap();
        let (kernel, initrd) = (folder.join("image/vmlinux"), folder.join("image/initrd"));
        std::fs::write(&kernel, "kernel").unwrap();
        std::fs::write(&initrd, "first files").unwrap();
        let disks = folder.join("disks");
        let setup = KernelSetup {
            id: "half".to_owned(),
            account: None,
            program,
            console_log: folder.join("console.log"),
            words: BootWords {
                renderer_note: "",
                start_over: "",
            },
            boot_dir: folder.join("boots"),
            links: Vec::new(),
            link_folders: Vec::new(),
            names: Vec::new(),
            log_reader: LogReaderPlace {
                folder: folder.join("boots"),
                keeper: dsx_kernel::links::Keeper::User,
            },
            reads: Vec::new(),
            sockets: Vec::new(),
            as_user: None,
        };
        KernelLauncher::new(
            setup,
            Box::new(move || {
                Ok(KernelBoot {
                    kernel: kernel.clone(),
                    initrd: initrd.clone(),
                    cmdline: String::new(),
                    version: String::new(),
                    memory_mb: 1024,
                    processors: 2,
                    folders: vec![KernelFolder {
                        name: "user",
                        path: disks.clone(),
                        writable: true,
                    }],
                    bootconfig: String::new(),
                    properties: None,
                })
            }),
        )
        // The programs started here are none of Android's, so they run without a hypervisor.
        .with_hypervisor(|| Ok(()))
    }

    fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("dsa-kernel-{name}-{}", std::process::id()))
    }

    /// Without a thread to read its console the program is never started: the start says that
    /// there is no thread, not that the program is none.
    #[test]
    fn fr2_no_kernel_is_started_that_nothing_would_read() {
        let folder = folder("unread");
        let mut launcher = launcher(&folder);
        launcher.reading = Box::new(|_| Err(io::ErrorKind::WouldBlock.into()));
        let secret = BootSecret::generate().unwrap();
        let why = launcher.start(&secret).unwrap_err();
        assert!(why.starts_with("nothing could read"), "{why}");
        assert!(!launcher.can_power_off(), "no guest runs");
        assert_eq!(launcher.diagnostics(), None, "no kernel ran");
        assert_eq!(std::fs::read_dir(folder.join("boots")).unwrap().count(), 0);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// On Linux the starter has to know the program of Android's processes, whose threads alone
    /// the kernel may have traced, so an installation without it starts nothing and says so.
    #[cfg(target_os = "linux")]
    #[test]
    fn fr2_a_start_without_the_program_of_androids_processes_names_it_and_leaves_nothing() {
        let folder = folder("alone");
        let mut launcher = launcher(&folder);
        std::fs::remove_file(folder.join("bin").join(GUEST_PROGRAM)).unwrap();
        let secret = BootSecret::generate().unwrap();
        let why = launcher.start(&secret).unwrap_err();
        assert!(why.contains("dsa-process is not there to run"), "{why}");
        assert!(!launcher.can_power_off(), "no guest runs");
        assert_eq!(launcher.diagnostics(), None, "no kernel ran");
        assert_eq!(std::fs::read_dir(folder.join("boots")).unwrap().count(), 0);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// A start that fails as the program is to run, which is its last step, leaves no file with
    /// the boot's secret and no running guest.
    #[test]
    fn fr2_a_start_that_fails_leaves_nothing_and_the_next_one_works() {
        let folder = folder("half");
        let mut launcher = launcher(&folder);
        let secret = BootSecret::generate().unwrap();
        let why = launcher.start(&secret).unwrap_err();
        assert!(why.contains("could not be started"), "{why}");
        assert!(!launcher.can_power_off(), "no guest runs");
        assert_eq!(launcher.diagnostics(), None, "no kernel ran");
        // It would wait for a start that never ends, had this one not been taken back.
        assert!(!launcher.kernel_process().is(std::process::id()));
        assert_eq!(std::fs::read_dir(folder.join("boots")).unwrap().count(), 0);

        // The Linux package gives the service the right to make a container, which a test program
        // may lack on a distribution that asks for it.
        #[cfg(target_os = "macos")]
        {
            std::fs::copy(std::env::current_exe().unwrap(), &launcher.setup.program).unwrap();
            launcher.start(&secret).unwrap();
            assert!(launcher.can_power_off());
            launcher.stop(Duration::from_secs(10)).unwrap();
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    fn links_of(by_service: bool) -> Vec<KernelLink> {
        links(
            Path::new("/s/kernel"),
            by_service,
            |_, port| PathBuf::from(format!("/u/vsock/{port}.sock")),
            Path::new("/u/vsock"),
        )
    }

    #[test]
    fn fr48_the_kernel_reaches_the_service_and_the_users_programs_where_they_listen() {
        let links = links_of(false);
        let control = links.iter().find(|link| link.device == device::CONTROL);
        assert_eq!(control.unwrap().place, "/s/kernel/control.sock");
        let graphics = links.iter().find(|link| link.device == device::GRAPHICS);
        assert_eq!(
            graphics.unwrap().place,
            format!(
                "/u/vsock/{}.sock",
                dsa_host_core::compositor::GRAPHICS_COMMAND_PORT
            )
        );
        // The renderer writes the memory it is lent, and the print dialog's program only reads.
        let lent: Vec<_> = (links.iter())
            .filter_map(|link| Some((link.place.as_str(), link.memory?)))
            .collect();
        assert_eq!(
            lent,
            [
                ("/u/vsock/graphics-memory.sock", "write"),
                ("/u/vsock/print.sock", "read")
            ]
        );
        // What the kernel's process connects to itself is a name it is given, not a device of
        // the guest.
        assert!(links.iter().all(|link| !CHANNELS.contains(&link.device)));
        let names = names(Path::new("/s"));
        assert!(names
            .iter()
            .any(|(option, place)| *option == "--listening-ports"
                && place.contains("listening-ports")));
        assert!(links.iter().all(|link| !link.by_service));
    }

    /// The kernel asks of the service's sockets alone that the host's own service answers there:
    /// the user's programs answer as the user, which the kernel runs as.
    #[test]
    fn fr48_only_the_services_devices_are_checked_to_be_the_services() {
        for link in links_of(true) {
            let service = SERVICE_DEVICES.iter().any(|(name, _)| *name == link.device);
            assert_eq!(link.by_service, service, "{}", link.device);
        }
    }

    #[test]
    fn fr48_a_starts_files_are_made_and_removed_with_the_users_rights() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let used = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&used);
        let as_user: FileAccess = Arc::new(move |run: &mut dyn FnMut()| {
            counted.fetch_add(1, Ordering::SeqCst);
            run();
            Ok(())
        });
        assert_eq!(with_rights(Some(&as_user), || Ok(3)), Ok(3));
        let folder = std::env::temp_dir().join(format!("dsa-first-files-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("first-files");
        std::fs::write(&file, b"secret").unwrap();
        drop(BootFolder {
            files: Some(TransientFile(file)),
            folder: folder.clone(),
            as_user: Some(as_user),
        });
        assert!(!folder.exists());
        assert_eq!(used.load(Ordering::SeqCst), 2);
        let refused: FileAccess = Arc::new(|_: &mut dyn FnMut()| Err("no such user".to_owned()));
        assert_eq!(
            with_rights(Some(&refused), || Ok(())),
            Err("no such user".to_owned())
        );
    }
}
