//! Android with its kernel as a program of this host: the session's guest launcher where there
//! is no VM.
//!
//! A start puts `dsa-kernel` in the host's container with the kernel, the boot's first files and
//! the folders of Android's disks (`dsa_host_core::hosted_boot`), and gives it one named pipe for
//! each program of the host that Android's services reach. The kernel starts `dsa-process`, which
//! is beside it, for each of Android's processes. The container is let into the folders of both
//! programs, those folders and pipes, and nothing else. What the kernel prints goes to the console
//! log.
//!
//! The container starts the kernel in a job of this process's that ends it when the job's last
//! handle closes, and every Android process the kernel starts is in that job too: when the
//! service ends, however it ends, no process of Android's is left.
//!
//! Android's sound, microphone, video codecs, cameras and sensors have no pipe: the kernel's
//! process uses those devices itself, as the user's own program, so Windows' privacy settings
//! and its in-use indicator apply to it. It is only told what the user sees them called.
//!
//! The kernel runs as the user whose Android it is, so it reaches no more than that user may. The
//! service, which is not that user, starts it with their rights. What only the service may serve
//! (Android's control channel, its log, KeyMint's root key) it serves on pipes of its own, which
//! the kernel checks, and lets in the kernel's process alone.
//!
//! The user's shared folders stay closed to the container, and nobody's access to any file of the
//! user's is changed: the service opens each file Android opens there, with the user's rights,
//! and gives the kernel's process the open file (`dsa_host_core::kernel_shares`). The kernel reads
//! and writes it with Windows' own file calls, and no file server is in between.
//!
//! The folder of the user's disk, which only DSA writes, holds a file for each of Android's files.
//! Windows keeps who may open a file on the file itself, so letting the container in or out there
//! writes to every one of them: the container is let into it once, while it is new, and stays so.
//!
//! The disk Android's data is on is encrypted by the kernel with a key made from the KeyMint
//! root key ([`dsa_host_core::data_disk`]). The service writes it at the start of the kernel's
//! input, the only way into that process no other program has.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use dsa_host_core::boot_signs::BootSigns;
use dsa_host_core::device_names as device;
use dsa_host_core::graphics_memory::{data_window, DataWindow};
use dsa_host_core::host_keys::Secret;
use dsa_host_core::host_virtualization::HostVirtualization;
use dsa_host_core::kernel_launch::{KernelLink, KernelOffers, KernelOrders, KernelStart};
use dsa_host_core::kernel_record::KernelRecord;
use dsa_host_core::kernel_shares::{KernelShares, KernelSharing};
use dsa_host_core::session::{GuestExit, GuestLauncher, GuestStall};
use dsa_host_core::start_failure::{cannot_run_programs, FailureSide};
use dsa_protocol::auth::BootSecret;
use dsx_memory::host_facts::HostFacts;
use dsx_process::contain::{Contained, Container, Reachable};
use dsx_process::hypervisor::Unusable;
use dsx_process::last_lines;
use dsx_process::orders::Quiet;
use dsx_process::sign::Signing;
use dsx_process::told_ends::{Ends, Kept, OPTION};
use windows_sys::Win32::System::Pipes::CreatePipe;

use crate::app_programs::ends::AppEnds;
use crate::console_log::{boot_header, ConsoleFile, ConsoleLog, BOOT_WORDS};
use crate::guest_address::{
    kernel_container, passing_listener, pipe_name, GuestAddress, LOG_READER, LOG_READER_PATH,
};
use crate::guest_listener::GuestSlot;
use crate::guid::Guid;
use crate::host_config::KernelProcess;
use crate::pipe::LinkListener;
use dsa_host_core::boot_initrd::{write_boot_initrd, TransientFile};

/// What the service itself serves, each as a device of the guest.
const SERVICE_DEVICES: [&str; 6] = [
    device::CONTROL,
    device::LOG,
    device::SHELL,
    device::KEYMINT,
    device::ADB,
    device::FILES,
];

/// What the user's window manager and renderer serve, each as a device of the guest.
const USER_DEVICES: [&str; 4] = [
    device::GRAPHICS,
    device::GRAPHICS_PROCESS,
    device::GRAPHICS_MEMORY,
    device::PRINT,
];

/// The programs of the host that take the memory a connection of the guest's makes, and what
/// they may do with it: the renderer writes the graphics memory's grants and reads and writes
/// what apps map, and the window manager only reads the documents apps print.
const LINK_MEMORY: [(&str, &str); 2] =
    [(device::GRAPHICS_MEMORY, "write"), (device::PRINT, "read")];

/// The service's channel to the kernel's process that says which app each output of Android's
/// sound plays, so each plays as that app in Windows' volume mixer, and takes the volumes the
/// user sets there.
pub const APP_AUDIO: &str = "app-audio";

/// The service's channel to the kernel's process that says where Android's apps listen for
/// connections, each time that changes.
pub const LISTENING_PORTS: &str = "listening-ports";

/// The kernel's channel to the service on which it asks which program of an app the app's processes
/// run from.
pub const GUEST_PROGRAMS: &str = "guest-programs";

/// Where the kernel's process asks the service for the files of the user's shared folders.
const SHARES: &str = "shares";

pub use dsa_host_core::kernel_launch::KernelFolder;

/// The service's channel to the kernel's process that asks what Android's memory is, when the
/// user's memory is counted.
pub const KERNEL_MEMORY: &str = "kernel-memory";

/// The guest one start boots: its kernel and command line, and the memory and processors it
/// sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelGuest {
    /// The kernel `dsa-kernel.exe` runs.
    pub kernel: PathBuf,
    /// The image's initial ramdisk, which each start writes again with its own secrets.
    pub initrd: Option<PathBuf>,
    pub kernel_cmdline: String,
    /// The memory the guest sees, in MiB: this computer's, which the kernel takes from Windows
    /// only as Android uses it.
    pub memory_mb: u32,
    /// The processors the guest sees: this computer's.
    pub processors: u32,
    /// The version of the image this start boots.
    pub image_version: Option<String>,
    /// The add-ons this start attaches.
    pub addons: dsa_host_core::addon_disk::AttachedAddons,
}

/// Supplies more bootconfig lines (`key = "value"`) for each start of the guest.
pub type BootconfigSource = Box<dyn FnMut(&KernelGuest) -> String + Send>;

/// Checked before each start: the reason the guest cannot start yet, or `None`.
pub type Prerequisite = Box<dyn dsa_host_core::window_manager::Kept>;

/// What one start boots: the guest, the folders of its disks, and what the bootconfig says of
/// how the image was checked.
pub struct KernelBoot {
    pub guest: KernelGuest,
    pub folders: Vec<KernelFolder>,
    pub bootconfig: String,
    /// Android's ramdisk property file (the user's device identity), when the start sets any.
    pub properties: Option<String>,
}

/// Where each start's [`KernelBoot`] comes from.
pub type KernelConfigSource = Box<dyn FnMut() -> Result<KernelBoot, String> + Send>;

/// The key of the disk Android's data is on, or why there is none, asked at each start that
/// names that disk.
pub type DataDiskKey = Box<dyn FnMut() -> Result<Secret, String> + Send>;

/// How long the last of the console may take to come once the kernel has ended.
const CONSOLE_DRAIN: Duration = Duration::from_secs(2);

/// Starts and stops Android's kernel process.
pub struct KernelLauncher {
    /// The user's name for it, which the log goes by.
    id: String,
    /// The SID of the user whose Android it is.
    user: String,
    config: KernelConfigSource,
    bootconfig: BootconfigSource,
    /// What Android cannot run without, which the session asks for: the user's window manager.
    prerequisite: Option<Prerequisite>,
    /// Where the data disk's key comes from: none, and a start whose image names that disk
    /// fails.
    data_disk_key: Option<DataDiskKey>,
    /// The user's folders their Android may show: none, and it shows none.
    shares: Option<Arc<KernelShares>>,
    /// The graphics memory the guest may lend the renderer, with the cap the settings put on it:
    /// none, and it lends none.
    graphics: Option<DataWindow>,
    /// `dsa-kernel.exe`.
    program: PathBuf,
    /// `dsa-process.exe`, the program of each of Android's processes.
    guest_program: PathBuf,
    /// Has Windows tell of the ends of Android's processes: none, and nobody hears of them.
    ends: Option<Arc<AppEnds>>,
    console: ConsoleFile,
    boot_dir: PathBuf,
    slot: GuestSlot,
    /// What the kernel that runs is told.
    orders: KernelOrders,
    running: Option<Running>,
    /// What the boots showed, for a start that fails or is late.
    record: KernelRecord,
    /// Told each time the guest comes to rest with no window shown.
    at_rest: Option<Box<dyn Fn() + Send>>,
    /// Says whether this computer can run Android's programs now, before each start.
    hypervisor: fn() -> Result<(), Unusable>,
}

struct Running {
    kernel: Arc<Contained>,
    /// The folder of the user's disk, whose volume `volume_watch` watches once Android has booted.
    user_folder: Option<PathBuf>,
    volume_watch: Option<crate::volume_watch::VolumeWatch>,
    /// What opens the files of the user's shared folders for the kernel, as long as it runs.
    _sharing: Option<KernelSharing>,
    /// What makes the user's sign-in for a proxy that asks for it, as long as the kernel runs.
    _signing: Signing,
    /// What hears of the ends of Android's processes before they come, for the kernel.
    _ends: Option<Ends>,
    /// What lets programs of this computer connect to what Android's apps listen on over its own
    /// addresses, as other computers do, taken back when this goes.
    _reachable: Reachable,
    /// What lets the container into the folders it needs, taken back when this goes.
    _admitted: Admitted,
}

/// The folder of the user's disk among the `folders` a kernel is given.
fn user_folder(folders: &[KernelFolder]) -> Option<PathBuf> {
    let user = |folder: &&KernelFolder| folder.name == dsa_host_core::hosted_boot::USER_FOLDER;
    folders.iter().find(user).map(|folder| folder.path.clone())
}

/// The folders a container was let into, which are closed to it again when this is dropped, but
/// for those it stays let into.
struct Admitted {
    container: Container,
    folders: Vec<PathBuf>,
}

impl Admitted {
    fn open(name: &str, user: &str) -> Result<Admitted, String> {
        Ok(Admitted {
            container: Container::open_for(name, user)
                .map_err(|why| format!("the container for Android could not be made: {why}"))?,
            folders: Vec::new(),
        })
    }

    /// Lets the container read the folder while this is kept: one of few files, as each is
    /// written to now and once more then.
    fn admit(&mut self, folder: &Path) -> Result<(), String> {
        self.let_in(folder, Container::admit)?;
        self.folders.push(folder.to_path_buf());
        Ok(())
    }

    /// As [`Admitted::admit`], for the kernel's process and not for Android's.
    fn admit_kernel(&mut self, folder: &Path) -> Result<(), String> {
        self.let_in(folder, Container::admit_kernel)?;
        self.folders.push(folder.to_path_buf());
        Ok(())
    }

    /// Lets the kernel's process write in the folder of the user's disk, for good: where it is let
    /// in already, nothing is written.
    fn admit_for_good(&self, folder: &Path) -> Result<(), String> {
        self.let_in(folder, Container::admit_writing)
    }

    fn let_in(
        &self,
        folder: &Path,
        admit: fn(&Container, &Path) -> io::Result<()>,
    ) -> Result<(), String> {
        admit(&self.container, folder)
            .map_err(|why| format!("Android could not be let into {}: {why}", folder.display()))
    }
}

impl Drop for Admitted {
    fn drop(&mut self) {
        for folder in &self.folders {
            match self.container.dismiss(folder) {
                // The boot's own folder goes as soon as the kernel has read it.
                Err(why) if why.kind() == io::ErrorKind::NotFound => {}
                Err(why) => eprintln!("{} stays open to Android: {why}", folder.display()),
                Ok(()) => {}
            }
        }
    }
}

/// What a start lets the container do before its programs run: read and write in the folders it
/// needs, sign in to the user's proxy, and be reached from this computer.
struct LetIn {
    signing: Signing,
    reachable: Reachable,
    admitted: Admitted,
}

impl LetIn {
    /// For the Android of `user`: into the folders of `programs` (the kernel's process and the
    /// one each of Android's runs from) and of `kernel`, and into `folders`.
    fn of(
        user: &str,
        (program, guest_program): (&Path, &Path),
        kernel: &Path,
        folders: &[KernelFolder],
    ) -> Result<LetIn, String> {
        let mut admitted = Admitted::open(&kernel_container(user), user)?;
        // Each folder once: what is let in is taken back as often. Android's processes start from
        // one of them, and the others are the kernel's process's alone.
        let theirs = guest_program.parent();
        let mut programs: Vec<&Path> = [program.parent(), theirs, kernel.parent()]
            .into_iter()
            .flatten()
            .collect();
        programs.sort();
        programs.dedup();
        for folder in programs {
            match Some(folder) == theirs {
                true => admitted.admit(folder)?,
                false => admitted.admit_kernel(folder)?,
            }
        }
        for folder in folders {
            match folder.writable {
                true => admitted.admit_for_good(&folder.path)?,
                false => admitted.admit_kernel(&folder.path)?,
            }
        }
        // A proxy that asks who the user is hears it from here, with the user's rights: the
        // programs inside may not make it.
        let signing = Signing::start(&admitted.container)
            .map_err(|why| format!("the user's sign-in for proxies could not be offered: {why}"))?;
        // An app that listens is reached from this computer too (LocalSend, KDE Connect), not only
        // from other computers. Windows drops that otherwise, as it comes to a container.
        let reachable = admitted.container.reachable_from_host().map_err(|why| {
            format!("programs of this computer could not be let reach Android's apps: {why}")
        })?;
        Ok(LetIn {
            signing,
            reachable,
            admitted,
        })
    }
}

/// What the thread `of` a start came to. One that ended in a panic stops the start, as an error
/// of its work does.
fn joined<T>(of: thread::ScopedJoinHandle<'_, Result<T, String>>) -> Result<T, String> {
    of.join()
        .unwrap_or_else(|_| Err("a part of the start ended before it was done".to_owned()))
}

/// One boot's first files, in a folder of their own: they hold the boot's secret, and the
/// container is let into the whole folder.
struct BootFolder {
    files: Option<TransientFile>,
    folder: PathBuf,
}

impl Drop for BootFolder {
    fn drop(&mut self) {
        self.files = None;
        let _ = std::fs::remove_dir(&self.folder);
    }
}

/// The two ends of a pipe, to read from and to write to.
fn pipe() -> io::Result<(File, File)> {
    let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: places of this function's for two handles, which no child inherits.
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 64 * 1024) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both handles were just made and nothing else holds them.
    Ok(unsafe {
        (
            File::from_raw_handle(read.cast()),
            File::from_raw_handle(write.cast()),
        )
    })
}

/// An ID no other start has.
fn new_id() -> Result<Guid, String> {
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).map_err(|why| format!("no random numbers: {why}"))?;
    let number = u128::from_ne_bytes(bytes);
    Ok(Guid::new(
        number as u32,
        (number >> 32) as u16,
        (number >> 48) as u16,
        ((number >> 64) as u64).to_ne_bytes(),
    ))
}

/// The programs of the host the guest connects to, each with the pipe it listens on and what it
/// may do with the memory its connections make. Without `graphics_memory` the guest has no
/// graphics memory to lend: its kernel refuses that device, and apps' host-visible memory is
/// copied through the graphics stream.
fn links(id: Guid, by_service: bool, graphics_memory: bool) -> Vec<KernelLink> {
    (SERVICE_DEVICES.map(|device| (device, by_service)))
        .into_iter()
        .chain(USER_DEVICES.map(|device| (device, false)))
        .filter(|(device, _)| graphics_memory || *device != device::GRAPHICS_MEMORY)
        .map(|(device, by_service)| KernelLink {
            device,
            place: crate::pipe::pipe_path(&pipe_name(id, device)),
            by_service,
            memory: LINK_MEMORY
                .iter()
                .find(|(takes, _)| *takes == device)
                .map(|(_, access)| *access),
        })
        .collect()
}

/// The graphics memory a guest may lend the renderer for a setting of `mb` MiB, on this computer.
fn graphics_window(mb: Option<u64>) -> Option<DataWindow> {
    let host_bytes = crate::power::ComputerFacts
        .physical_memory_kb()
        .map_or(0, |kb| kb.saturating_mul(1024));
    data_window(mb, host_bytes)
}

/// The guest's socket that the host's log readers reach through the kernel's process: logd's
/// reader socket, as `--reach` gives it. A reader that falls behind loses the oldest records and
/// is told how many, rather than hold logd back. Only the service connects, and hands the
/// connection to the user's own `dsa logcat`, so no other program of the user reads the log.
fn log_reader(id: Guid) -> String {
    dsx_kernel::links::Reach {
        place: pipe_name(id, LOG_READER),
        path: LOG_READER_PATH.to_owned(),
        drops: true,
        keeper: dsx_kernel::links::Keeper::Service,
    }
    .argument()
}

/// The kernel program's arguments for one start.
#[allow(clippy::too_many_arguments)]
fn arguments(
    guest_program: &Path,
    vm: &KernelGuest,
    id: Guid,
    first_files: &Path,
    folders: &[KernelFolder],
    shares: bool,
    by_service: bool,
    data_disk: bool,
    last_lines: bool,
    graphics_memory: bool,
) -> Vec<String> {
    // The devices the kernel's process uses itself, under the names the user knows.
    let identity = dsa_host_core::IDENTITY;
    let names = [
        ("--guest-name", identity.guest.to_owned()),
        (
            "--sound-name",
            dsa_host_core::app_audio::SHARED_LABEL.to_owned(),
        ),
        ("--sound-identity", identity.desktop_id.to_owned()),
        // Each app's sound plays as that app.
        (
            "--app-audio",
            crate::pipe::pipe_path(&pipe_name(id, APP_AUDIO)),
        ),
        (
            "--listening-ports",
            crate::pipe::pipe_path(&pipe_name(id, LISTENING_PORTS)),
        ),
        // Which program an app's processes run from, asked as the first of them starts.
        (
            "--guest-programs",
            crate::pipe::pipe_path(&pipe_name(id, GUEST_PROGRAMS)),
        ),
        // What Android's memory is, asked when memory is counted.
        (
            "--kernel-memory",
            crate::pipe::pipe_path(&pipe_name(id, KERNEL_MEMORY)),
        ),
    ];
    dsa_host_core::kernel_launch::arguments(&KernelStart {
        // Each of Android's processes is DSA's own program, not the core's.
        guest_program: Some(guest_program),
        memory_mb: vm.memory_mb,
        processors: vm.processors,
        kernel: &vm.kernel,
        cmdline: &vm.kernel_cmdline,
        first_files,
        folders,
        shared: &[],
        offered: shares.then(|| KernelOffers {
            place: crate::pipe::pipe_path(&pipe_name(id, SHARES)),
            by_service,
        }),
        links: &links(id, by_service, graphics_memory),
        // Who reads Android's log reads it from logd through the kernel, with nothing between.
        reaches: &[log_reader(id)],
        names: &names,
        data_disk,
        // Only the service writes in its folder: it gives the kernel's process the open file.
        last_lines: last_lines.then_some(last_lines::ON_INPUT),
    })
}

impl KernelLauncher {
    /// Starts the Android of the user `user` (a SID) as `process` says,
    /// reading the rest from `config` at each start.
    pub fn new(
        id: &str,
        user: &str,
        process: &KernelProcess,
        console: ConsoleFile,
        boot_dir: PathBuf,
        config: KernelConfigSource,
        bootconfig: BootconfigSource,
    ) -> KernelLauncher {
        KernelLauncher {
            id: id.to_owned(),
            user: user.to_owned(),
            config,
            bootconfig,
            prerequisite: None,
            data_disk_key: None,
            shares: None,
            graphics: graphics_window(None),
            program: process.program.clone(),
            guest_program: process.guest_program(),
            ends: None,
            console,
            boot_dir,
            slot: GuestSlot::default(),
            orders: KernelOrders::default(),
            running: None,
            record: KernelRecord::new(BOOT_WORDS),
            at_rest: None,
            hypervisor: dsx_process::hypervisor::usable,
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

    /// Has `at_rest` told each time the guest comes to rest with no window shown, so that what
    /// the host keeps running in it for nobody may end.
    pub fn with_rest(mut self, at_rest: Box<dyn Fn() + Send>) -> KernelLauncher {
        self.at_rest = Some(at_rest);
        self
    }

    /// Has what stays of each boot kept in `records`.
    pub fn with_records(mut self, records: dsa_host_core::crash_record::Records) -> KernelLauncher {
        self.record.keep_in(records);
        self
    }

    /// Has Windows tell of the ends of Android's processes as `ends` says.
    pub fn with_ends(mut self, ends: Arc<AppEnds>) -> KernelLauncher {
        self.ends = Some(ends);
        self
    }

    /// Has the data disk's key come from `key` at each start that names that disk.
    pub fn with_data_disk_key(mut self, key: DataDiskKey) -> KernelLauncher {
        self.data_disk_key = Some(key);
        self
    }

    /// Has the guest lend the renderer at most `mb` MiB of graphics memory: no cap when `None`,
    /// and none at all when 0.
    pub fn with_graphics_cap(mut self, mb: Option<u64>) -> KernelLauncher {
        self.graphics = graphics_window(mb);
        self
    }

    /// Offers the kernel the user's folders that `shares` says are shared, as they come and go.
    pub fn with_shares(mut self, shares: Arc<KernelShares>) -> KernelLauncher {
        self.shares = Some(shares);
        self
    }

    /// Has the session ask `prerequisite` for what Android cannot run without: it tries to
    /// provide that, and says what is missing, if anything. Android does not start without it.
    pub fn with_prerequisite(mut self, prerequisite: Prerequisite) -> KernelLauncher {
        self.prerequisite = Some(prerequisite);
        self
    }

    /// Where the running guest is, for whoever listens for it.
    pub fn vm_id_slot(&self) -> GuestSlot {
        self.slot.clone()
    }

    /// Offers `shares` to the kernel that starts under `id` in the host's session `session`.
    fn offer(
        &self,
        shares: &Arc<KernelShares>,
        id: Guid,
        session: u32,
    ) -> Result<KernelSharing, String> {
        let no_share = |why| format!("the user's folders could not be shared: {why}");
        // The kernel goes on when the user signs out, and so do their folders.
        let folders = crate::file_share::UserFolders::signed_in(&self.user)
            .map_err(|why| no_share(why.to_string()))?;
        let listener = passing_listener(&self.slot, &self.user, id, session, SHARES)
            .map_err(|why| no_share(why.to_string()))?;
        shares.begin(Arc::new(folders), listener, LinkListener::accept_passing)
    }

    fn run(&mut self, secret: &BootSecret) -> Result<Running, String> {
        // The computer's hardware takes its time to open the key, and nothing of what the start
        // boots tells it anything, so both are asked at once.
        let (config, disk_key) = (&mut self.config, self.data_disk_key.as_mut());
        let (boot, disk_key) = thread::scope(|scope| {
            let disk_key = disk_key.map(|key| scope.spawn(key));
            (config(), disk_key.map(joined))
        });
        let KernelBoot {
            guest: vm,
            folders,
            bootconfig: checked,
            properties,
        } = boot?;
        let id = new_id()?;
        let initrd = vm
            .initrd
            .clone()
            .ok_or_else(dsa_host_core::start_failure::no_initrd)?;
        // Android's data is never on the host's disk unencrypted: no key, no start.
        let data_disk_key = match dsa_host_core::data_disk::names_data_disk(&vm.kernel_cmdline) {
            true => Some(
                disk_key
                    .unwrap_or_else(|| Err("this host keeps no such key".to_owned()))
                    .map_err(|why| {
                        format!("the key of the disk Android's data is on cannot be had: {why}")
                    })?,
            ),
            false => None,
        };
        let own = crate::pipe::current_user_sid().map_err(|why| why.to_string())?;
        let by_service = own != self.user;
        let mut boot = BootFolder {
            files: None,
            folder: self.boot_dir.join(id.to_string()),
        };
        let first_files = boot.folder.join("first-files");
        std::fs::create_dir_all(&boot.folder)
            .map_err(|why| format!("creating {}: {why}", boot.folder.display()))?;
        if by_service {
            // The kernel reads it as the user, whom the service's own folder lets into nothing.
            crate::folder_access::protect_folder_as(
                &boot.folder,
                &crate::machine_user_folder::folder_sddl(&self.user),
            )?;
        }
        // The first files are written while the container is let in where it needs to be: neither
        // asks for anything of the other's. Their own folder comes after both, as a file that is
        // made while a folder's access list is written may miss the new entry.
        let programs = (self.program.as_path(), self.guest_program.as_path());
        let user = self.user.as_str();
        let (bootconfig, record) = (&mut self.bootconfig, &mut self.record);
        let (files, let_in) = thread::scope(|scope| {
            let let_in = scope.spawn(|| LetIn::of(user, programs, &vm.kernel, &folders));
            let more = checked + &bootconfig(&vm) + &record.bootconfig();
            let files =
                write_boot_initrd(&initrd, properties.as_deref(), secret, &more, &first_files);
            (files, joined(let_in))
        });
        // What was written goes with `boot` when the container could not be let in, and the
        // container is closed out again when nothing was written.
        boot.files = files.map(Some)?;
        let LetIn {
            signing,
            reachable,
            mut admitted,
        } = let_in?;
        admitted.admit_kernel(&boot.folder)?;
        let last_lines = self.record.begin_lines(&self.console).is_some();
        let mut arguments = arguments(
            &self.guest_program,
            &vm,
            id,
            &first_files,
            &folders,
            self.shares.is_some(),
            by_service,
            data_disk_key.is_some(),
            last_lines,
            self.graphics.is_some(),
        );

        // Another program that ends one of Android's processes waits until that did what it does for the
        // kernel. The kernel hears of it from here.
        let told = match self.ends.as_ref().map(|ends| ends.all()) {
            Some(Ok(Kept::Told)) => true,
            Some(Err(why)) => {
                eprintln!("nobody hears of one of Android's processes before it is ended: {why}");
                false
            }
            _ => false,
        };
        let ends = (told.then(|| Ends::start(&admitted.container)).transpose())
            .map_err(|why| format!("the ends of Android's processes are not heard of: {why}"))?;
        if ends.is_some() {
            arguments.splice(0..0, [OPTION.to_owned(), Ends::for_kernel()]);
        }

        let header = boot_header(
            SystemTime::now(),
            vm.image_version.as_deref(),
            arguments.last().map_or("", String::as_str),
        );
        let console = ConsoleLog::begin_boot(&self.console, &header);
        // Where the user's apps and their data are.
        let data = (folders.iter())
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
        // The programs that listen for the guest do so before it looks for them. The kernel runs
        // in this process's session (`Container::start_into`), where they tell it they listen.
        let session = crate::compositor::current_session();
        self.slot.set(Some(GuestAddress::Kernel(id, session)));
        let sharing = match &self.shares {
            Some(shares) => Some(self.offer(shares, id, session)?),
            None => None,
        };
        // The thread that reads what the kernel prints is there before the program runs, so
        // there is nothing after it that can fail and leave it running with nobody to end it.
        let run = self.record.started(console, data);
        let started = run.clone();
        let (follow, followed) = std::sync::mpsc::channel::<(Arc<Contained>, BootFolder)>();
        let reader = move || {
            // None comes when the program could not be started.
            let Ok((kernel, boot)) = followed.recv() else {
                return;
            };
            let mut boot = Some(boot);
            let mut bytes = vec![0; 16 * 1024];
            while let Ok(read @ 1..) = printed.read(&mut bytes) {
                // It prints once it has read its first files, and needs them no more.
                boot = None;
                for fallen in run.printed(&bytes[..read]) {
                    run.fell(&fallen, &kernel);
                }
            }
            let code = kernel.wait().map_err(|why| why.to_string());
            drop(boot);
            run.ended(code);
        };
        thread::Builder::new()
            .name("dsa-kernel".into())
            .spawn(reader)
            .map_err(|why| format!("nothing could read the kernel's console: {why}"))?;
        let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let kernel = admitted
            .container
            .start_into(&self.program, &words, &input, &output)
            .map_err(|why| format!("{} could not be started: {why}", self.program.display()))?;
        self.slot.set_process(kernel.id());
        started.runs();
        if let Some(Err(why)) = started.with_lines(|lines| lines.give(&kernel, &mut orders)) {
            eprintln!("the end of Android's log will not be kept: {why}");
        }
        // The kernel's end is the only one left to write with, so reading ends when it does.
        drop((input, output));
        self.orders.begin(orders);
        let kernel = Arc::new(kernel);
        // The thread waits for this alone, so it is there to take it.
        let _ = follow.send((Arc::clone(&kernel), boot));
        Ok(Running {
            kernel,
            user_folder: user_folder(&folders),
            volume_watch: None,
            _sharing: sharing,
            _signing: signing,
            _ends: ends,
            _reachable: reachable,
            _admitted: admitted,
        })
    }
}

impl GuestLauncher for KernelLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        if self.running.is_some() {
            return Err("Android's kernel is already running".into());
        }
        self.record.starting();
        // The programs would not even start, and could not say why.
        (self.hypervisor)().map_err(|why| cannot_run_programs(why, true))?;
        match self.run(secret) {
            Ok(running) => {
                self.running = Some(running);
                Ok(())
            }
            Err(why) => {
                self.slot.set(None);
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
        self.slot.set(None);
        self.orders.end();
        self.running = None;
        Ok(())
    }

    /// The window manager takes each print document's memory on the `print` link
    /// (`LINK_MEMORY`), so nothing is shared for print documents before an app prints.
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
        self.record.notify_exit(&self.id, exit)
    }

    /// The kernel's process does it and tells each of Android's, which do it by themselves.
    fn let_go_of_unused(&mut self, quiet: Quiet) {
        // First, so that a process that ends is not asked.
        if let Some(at_rest) = &self.at_rest {
            at_rest();
        }
        let told = match quiet {
            Quiet::Soon => self.orders.let_go_before_resting(),
            Quiet::Rests => self.orders.let_go(),
        };
        if let Err(why) = told {
            eprintln!("memory: Android's processes keep what they do not use: {why}");
        }
    }

    fn app_opens(&mut self, package: &str) {
        // The app starts without it too, a little later.
        if let Err(why) = self.orders.opens(package) {
            eprintln!("Android's kernel was not told that {package} opens: {why}");
        }
    }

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

    fn diagnostics(&mut self) -> Option<String> {
        self.record.diagnostics()
    }

    fn crash_console(&mut self) -> Option<String> {
        self.record.crash_console()
    }

    fn failure_side(&mut self) -> FailureSide {
        self.record.failure_side()
    }

    fn host_virtualization(&mut self) -> HostVirtualization {
        crate::host_virtualization::read()
    }

    fn explain_stall(&mut self, stall: GuestStall) -> Option<String> {
        self.record.explain_stall(stall)
    }

    fn agent_refused_for_keys(&mut self) -> bool {
        self.record.agent_refused_for_keys()
    }

    fn vm_id(&self) -> Option<String> {
        self.slot.get().map(|address| address.to_string())
    }

    /// What the renderer is told the settings' cap from: it hands out what the guest lends, and
    /// keeps to the cap itself.
    fn graphics_window(&self) -> Option<DataWindow> {
        self.graphics
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The renderer and the window manager are given the memory of the graphics memory's and
    /// the print documents' connections, so nothing of it is copied.
    #[test]
    fn pr7_the_renderer_and_the_window_manager_take_their_links_memory() {
        let id = new_id().unwrap();
        let links = links(id, true, true);
        for (device, access) in [(device::GRAPHICS_MEMORY, "write"), (device::PRINT, "read")] {
            let pipe = crate::pipe::pipe_path(&pipe_name(id, device));
            let link = links.iter().find(|link| link.device == device).unwrap();
            assert_eq!(link.place, pipe);
            assert!(
                !link.by_service,
                "{device} is served by the user's programs"
            );
            assert_eq!(link.memory, Some(access));
        }
        let lent = links.iter().filter(|link| link.memory.is_some());
        assert_eq!(lent.count(), 2, "no other program takes memory");
    }

    fn launcher(mb: Option<u64>) -> KernelLauncher {
        KernelLauncher::new(
            "test",
            "S-1-5-21-1-2-3-1001",
            &KernelProcess {
                program: "dsa-kernel.exe".into(),
            },
            ConsoleFile {
                path: "console.log".into(),
                user_folder: None,
            },
            "boots".into(),
            Box::new(|| Err("nothing starts".into())),
            Box::new(|_| String::new()),
        )
        .with_graphics_cap(mb)
    }

    /// The renderer learns the cap from what the launcher answers, and a setting of 0 leaves the
    /// guest without the link its graphics memory goes over.
    #[test]
    fn pr7_the_configured_cap_on_graphics_memory_reaches_the_renderer() {
        let cap = |mb| launcher(mb).graphics_window().map(|it| it.cap_bytes);
        assert_eq!(cap(Some(512)), Some(Some(512 << 20)));
        assert_eq!(cap(None), Some(None), "no cap but the computer's memory");
        assert_eq!(cap(Some(0)), None);

        let id = new_id().unwrap();
        let lends = |mb| {
            let graphics = launcher(mb).graphics.is_some();
            let links = links(id, true, graphics);
            let devices: Vec<_> = links.iter().map(|link| link.device).collect();
            assert!(devices.contains(&device::GRAPHICS), "Android still draws");
            devices.contains(&device::GRAPHICS_MEMORY)
        };
        assert!(lends(None) && lends(Some(512)));
        assert!(!lends(Some(0)));
    }

    /// The configuration waits here until the key is asked for, which a start that did one after
    /// the other would never do.
    #[test]
    fn nfr4_the_data_disks_key_is_asked_for_while_the_start_looks_at_what_it_boots() {
        let (asked, hear) = std::sync::mpsc::channel();
        let mut start = launcher(None)
            .with_hypervisor(|| Ok(()))
            .with_data_disk_key(Box::new(move || {
                let _ = asked.send(());
                Err("no key here".into())
            }));
        start.config = Box::new(move || {
            Err(match hear.recv_timeout(Duration::from_secs(20)) {
                Ok(()) => "nothing to boot".to_owned(),
                Err(why) => format!("the key was not asked for: {why}"),
            })
        });
        // What is wrong with the image is said first, as before.
        let why = start.start(&BootSecret::generate().unwrap()).unwrap_err();
        assert_eq!(why, "nothing to boot");
    }

    #[test]
    fn pr1_every_start_has_an_id_of_its_own() {
        assert_ne!(new_id().unwrap(), new_id().unwrap());
    }

    #[test]
    fn fr21_log_readers_reach_logd_through_the_kernel_of_this_start() {
        let id = new_id().unwrap();
        assert_eq!(
            log_reader(id),
            format!("dsa.{id}.logdr=/dev/socket/logdr,drops,service")
        );
    }
}
