//! The Android VM as the session's guest launcher.
//!
//! With a console log, each boot's serial console is kept in that file (see
//! `console_pipe`), the session hears at once when the VM exits during boot, and a start
//! that fails reports the console's last lines.
//!
//! Each boot's secret reaches the guest as a bootconfig appended to a copy of the image's
//! initrd. The copy exists only while the VM may read it (see `dsa_host_core::boot_files`): on
//! x86_64 the VM has read it by the time it runs, and it is deleted then; on ARM64 the VM's
//! firmware reads it from the boot's folder after the VM has started, so the folder stays until
//! the VM has stopped. The user's device identity, when they changed it, travels in the
//! same copy, as a property file in an archive between the image's initrd and the bootconfig.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use dsa_host_core::boot_files::BootFilesKeeper;
use dsa_host_core::boot_signs::{explain_unfinished_boot, explain_unreachable_agent, BootSigns};
use dsa_host_core::bootconfig;
use dsa_host_core::device_identity::{append_overlay, ramdisk_overlay};
use dsa_host_core::direct_mapped_disk::DirectMappedImages;
use dsa_host_core::disk::space::{DiskFacts, GuestSpace};
use dsa_host_core::memory::growth_failed_line;
use dsa_host_core::session::{
    GuestExit, GuestLauncher, GuestStall, MemoryResizer, PrerequisiteChange,
};
use dsa_protocol::auth::{bootconfig_entry, BootSecret};

use crate::console_log::{boot_header, ConsoleLog, BOOT_WORDS};
use crate::console_pipe::ConsoleCapture;
use crate::guid::Guid;
use crate::hcs::{grant_vm_access, ComputeSystem};
use crate::vm::{
    gpu_assignment_request, start_dropping_shared_memory, AndroidVmConfig, GuestArch, StartAttempt,
};
use crate::vm_listener::VmIdSlot;
use dsa_host_core::start_failure::FailureSide;

/// How long a single HCS call (create, start, terminate) may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the VM may take to exit after it is terminated.
const TERMINATE_GRACE: Duration = Duration::from_secs(10);
/// How long a stopped VM's console may take to deliver its last output.
const CONSOLE_DRAIN: Duration = Duration::from_secs(2);

/// Starts and stops the Android VM.
///
/// The session has Android power itself off first; stopping ends a VM that still runs after that
/// outright. Either way every guest process has ended once `stop` returns `Ok`, because the VM
/// itself is gone.
/// Supplies the VM's configuration each time it starts.
pub type ConfigSource = Box<dyn FnMut() -> Result<AndroidVmConfig, String> + Send>;

pub struct AndroidVmLauncher {
    /// The user's name for the VM: its network, its console and the log go by it.
    id: String,
    /// The name HCS knows the VM by: `id`, unless Hyper-V kept a partition with its VM ID after
    /// a worker ended (see `crate::compute_id`).
    compute_id: crate::compute_id::ComputeId,
    config: ConfigSource,
    /// The user's disk, which every start waits for before anything opens it.
    users_disk: PathBuf,
    /// Shared with the memory resizer's thread, which holds it only while it resizes.
    system: Option<Arc<ComputeSystem>>,
    vm_id: VmIdSlot,
    /// Where each boot's console is kept. Without it the VM gets no serial port.
    console_log: Option<PathBuf>,
    /// The running boot's console.
    console: Option<ConsoleCapture>,
    /// What the last finished boot's console says, for a start that failed.
    console_report: Option<String>,
    /// Where each boot's initrd, with its secret, is written while the VM may read it.
    boot_dir: PathBuf,
    /// The running boot's files, for as long as its VM may read them.
    boot_files: BootFilesKeeper<BootFiles>,
    /// The user's own folder the Android disk is in, when it is in one: its folders are held
    /// and the disk checked while the VM is let into it (see `crate::safe_fs`).
    user_root: Option<PathBuf>,
    /// Says what the VM cannot run without and is missing, and tries to provide it.
    prerequisite: Option<Prerequisite>,
    /// The disk the running VM boots from, for what a stalled boot tells the user to do.
    data_disk: Option<PathBuf>,
    /// What Android's log has shown during this boot, which the console no longer carries.
    log_signs: Arc<Mutex<BootSigns>>,
    /// How far the running VM may grow, in MiB, as the configuration source last set it;
    /// `None` keeps it at the size it started with.
    memory_max: MemoryMax,
    /// The size the running VM started with, in MiB.
    memory_base: Option<u64>,
    /// More bootconfig for each boot, beside the secret.
    bootconfig: Option<BootconfigSource>,
    /// The properties each boot hands Android in its initrd, if any.
    boot_properties: Option<BootProperties>,
    /// The VM's network, made at each start and removed at each stop. Without it the VM has
    /// no network adapter.
    networking: Option<crate::hcn::VmNetworking>,
    /// The service's maker of direct-mapped system disks, while the host's direct-mapped mode
    /// is on: each boot maps the read-only disks as persistent memory where it can.
    direct_mapped: Option<Arc<DirectMappedImages>>,
    /// The section the running VM shares with the window manager for decoded video pictures,
    /// held while the VM runs (see `crate::picture_region`).
    picture_section: Option<crate::picture_region::PictureSection>,
    /// The sections of the graphics memory's grants table and release slots, made for the next
    /// start (see `crate::graphics_region`); the device takes them when the VM is made.
    graphics_sections: Option<crate::graphics_region::GraphicsSections>,
    /// The device the running VM's graphics memory comes through, with the pieces of its data
    /// window, held while the VM runs (see `crate::graphics_device`).
    graphics_device: Option<crate::graphics_device::GraphicsDevice>,
    /// The two shared memory regions the graphics memory goes through instead of the device,
    /// when the device cannot start this boot, held while the VM runs (see
    /// `crate::graphics_region::GraphicsRegion::in_fixed_regions`).
    fixed_graphics: Option<crate::graphics_region::FixedGraphicsSections>,
    /// Why this boot runs without the graphics memory device although the settings ask for
    /// it: what refused it, for the renderer and the user to read (see
    /// `GuestLauncher::graphics_memory_unavailable`).
    graphics_unavailable: Option<String>,
    /// Where the record of the graphics memory device having ended Hyper-V's VM worker is kept
    /// (`dsa_host_core::device_crash`); without it the device is tried at every start.
    device_crash_record: Option<PathBuf>,
    /// What this boot left out because of that record, for the status
    /// (`GuestLauncher::left_out`).
    left_out: Option<String>,
    /// Whether the log has said so since the service started.
    left_out_logged: bool,
    /// The host's problem with the direct-mapped copy of the system disk that this boot left
    /// out, booting the image's own disk instead, for the status (`GuestLauncher::left_out`).
    copy_left_out: Option<String>,
    /// The section the VM shares for print documents, with the service's view of it, held while
    /// the VM runs (see `crate::print_section`).
    print_section: Option<crate::print_section::PrintSection>,
    /// Where that memory is in the running VM, as HCS said once it started, for the guest's
    /// control daemon.
    shared_memory: Vec<dsa_protocol::control::GuestSharedMemory>,
    /// How `/data` stood at the guest's last report this boot, for compacting the disk file
    /// after the VM stops.
    guest_disk: Option<GuestSpace>,
    /// Whether reading the disk's volume failed, already said in the log this boot.
    volume_error_logged: bool,
    /// The watch of the disk's volume while Android runs, which tells the session when the
    /// volume's free space has moved (see `crate::disk_return::VolumeWatch`).
    volume_watch: Option<crate::disk_return::VolumeWatch>,
    /// The running boot's zram backing disk, made new at each start and removed at each stop.
    zram_disk: Option<PathBuf>,
    /// Checks each boot's image before it boots, as a bootloader does (see
    /// `dsa_host_core::verified_boot`).
    verifier: Arc<dsa_host_core::verified_boot::Verifier>,
}

/// How the boot `config` describes maps its read-only disks in the host's direct-mapped mode:
/// the system disk as the uncompressed copy `images` made of the image's and checked, and the
/// add-on disk, brought to the layout the mode maps, while there is one. An error says why
/// this boot cannot, and the boot then attaches its disks as SCSI disks, the image's own system
/// disk verified by dm-verity as outside the mode: a host other than x86_64, an image from
/// before the mode, or a copy that is not made and checked yet (being made in the background).
pub fn direct_mapped_disks(
    config: &AndroidVmConfig,
    images: &DirectMappedImages,
) -> Result<crate::vm::DirectMapped, String> {
    if GuestArch::HOST != GuestArch::X86_64 {
        return Err("the direct-mapped mode is for x86_64 hosts only".into());
    }
    let system = config
        .system_image
        .as_ref()
        .ok_or("the image has no separate system disk to map")?;
    let (version, dir) =
        crate::pmem_disk::image_of(system).ok_or("the image's folder cannot be named")?;
    let (ready, support) = images.boot_disk(&version, &dir)?;
    let (system_disk, system_bytes) = (ready.path, ready.disk_bytes);
    let addon_bytes = match &config.addon_disk {
        None => None,
        Some(path) => {
            let disk = dsa_host_core::addon_disk::AddonDisk::new(
                path,
                dsa_host_core::addon_disk::Format::Vhd,
            );
            match disk.bring_to_mappable_layout() {
                Ok(()) if disk.is_mappable() => crate::pmem_disk::fixed_vhd_disk_bytes(path).ok(),
                Ok(()) => None,
                Err(why) => {
                    eprintln!("direct-mapped: {why}; the add-on disk stays on SCSI");
                    None
                }
            }
        }
    };
    Ok(crate::vm::DirectMapped {
        system_disk,
        system_bytes,
        addon_bytes,
        support,
    })
}

/// Supplies more bootconfig lines (`key = "value"`) for each boot of the VM configured so.
/// See [`AndroidVmLauncher::with_bootconfig`].
pub type BootconfigSource = Box<dyn FnMut(&AndroidVmConfig) -> String + Send>;

/// See [`AndroidVmLauncher::with_boot_properties`].
pub type BootProperties = Box<dyn FnMut(&AndroidVmConfig) -> Option<String> + Send>;

/// See [`AndroidVmLauncher::with_prerequisite`].
pub type Prerequisite = Box<dyn FnMut() -> Option<String> + Send>;

/// Where the configuration source says how far the next VM may grow, in MiB. See
/// [`AndroidVmLauncher::with_memory_max`].
pub type MemoryMax = Arc<Mutex<Option<u64>>>;

/// A file that is removed when this is dropped.
pub struct TransientFile(pub PathBuf);

impl Drop for TransientFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Writes `initrd`, then `properties` as Android's ramdisk property file when there are any,
/// with `secret` and `more` appended as bootconfig, to `path`, readable only by the account
/// the host runs as until the VM is let in.
pub fn write_boot_initrd(
    initrd: &Path,
    properties: Option<&str>,
    secret: &BootSecret,
    more: &str,
    path: &Path,
) -> Result<TransientFile, String> {
    let mut image = dsa_host_core::start_failure::read_image_initrd(initrd)?;
    if let Some(properties) = properties {
        image = append_overlay(&image, &ramdisk_overlay(properties));
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|e| format!("could not create {}: {e}", folder.display()))?;
    }
    let file = TransientFile(path.to_path_buf());
    let text = format!("{}{more}", bootconfig_entry(secret));
    std::fs::write(path, bootconfig::append(&image, &text))
        .map_err(|e| format!("could not write the boot's initrd {}: {e}", path.display()))?;
    Ok(file)
}

/// A folder that is removed, with what is in it, when this is dropped.
struct TransientDir(PathBuf);

impl Drop for TransientDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One boot's files: the initrd with the boot's secret and, on ARM64, the folder the VM's
/// firmware boots from. Everything is removed when this is dropped, which the launcher does
/// once the VM may no longer read them (`dsa_host_core::boot_files`).
pub struct BootFiles {
    // Dropped in this order: the initrd, then the folder that may hold it.
    initrd: TransientFile,
    folder: Option<TransientDir>,
    kernel_copy: Option<PathBuf>,
}

impl BootFiles {
    /// The boot's initrd.
    pub fn initrd(&self) -> &Path {
        &self.initrd.0
    }

    /// What the VM must be let in to before it starts.
    pub fn vm_access(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(folder) = &self.folder {
            paths.push(folder.0.clone());
        }
        paths.extend(self.kernel_copy.clone());
        paths.push(self.initrd.0.clone());
        paths
    }
}

/// Writes the files of one boot of `config` into `boot_dir` and points `config` at them.
///
/// On x86_64 that is `<unique>.initrd`, the image's initrd with `secret` appended. On ARM64
/// the VM's firmware reads the kernel and the initrd from one folder, and the VM can read all
/// of that folder, so each boot gets a folder of its own, `<unique>`, holding a copy of the
/// kernel and `initrd.img`: no other boot's secret is ever in it.
pub fn prepare_boot(
    arch: GuestArch,
    config: &mut AndroidVmConfig,
    properties: Option<&str>,
    secret: &BootSecret,
    more: &str,
    boot_dir: &Path,
    unique: &str,
) -> Result<BootFiles, String> {
    // The initrd is the image's: one that is missing is the image's failure, not the host's.
    let Some(initrd) = config.initrd.clone() else {
        return Err(dsa_host_core::start_failure::no_initrd());
    };
    let mut folder = None;
    let mut kernel_copy = None;
    let initrd_path = if arch.boots_from_a_folder() {
        let dir = boot_dir.join(unique);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        folder = Some(TransientDir(dir.clone()));
        let name = config
            .kernel
            .file_name()
            .ok_or_else(|| format!("the kernel {} is not a file", config.kernel.display()))?;
        let copy = dir.join(name);
        std::fs::copy(&config.kernel, &copy).map_err(|e| {
            format!(
                "could not copy the kernel {} to {}: {e}",
                config.kernel.display(),
                copy.display()
            )
        })?;
        config.kernel = copy.clone();
        kernel_copy = Some(copy);
        dir.join("initrd.img")
    } else {
        boot_dir.join(format!("{unique}.initrd"))
    };
    let written = write_boot_initrd(&initrd, properties, secret, more, &initrd_path)?;
    config.initrd = Some(initrd_path);
    Ok(BootFiles {
        initrd: written,
        folder,
        kernel_copy,
    })
}

impl AndroidVmLauncher {
    /// `id` names the compute system in HCS; it must be unique on the machine.
    pub fn new(id: &str, config: AndroidVmConfig) -> AndroidVmLauncher {
        let users_disk = config.data_disk.clone();
        AndroidVmLauncher::with_source(id, users_disk, Box::new(move || Ok(config.clone())))
    }

    /// Like [`new`](Self::new), but asks `config` for the configuration at every start, so
    /// that a VM started after an update boots the image current then. `users_disk` is the
    /// data disk every configuration names: `config` may open it, and is asked only once the
    /// last stop has let go of it.
    pub fn with_source(id: &str, users_disk: PathBuf, config: ConfigSource) -> AndroidVmLauncher {
        // What Android has a time to do is timed by a clock that stops in sleep, as it does.
        dsa_host_core::awake::use_clock(crate::power::awake_time);
        AndroidVmLauncher {
            id: id.to_string(),
            compute_id: crate::compute_id::ComputeId::new(id),
            config,
            users_disk,
            system: None,
            vm_id: VmIdSlot::default(),
            console_log: None,
            console: None,
            console_report: None,
            boot_dir: crate::paths::MachineRoot::default_location().tmp(),
            boot_files: BootFilesKeeper::new(GuestArch::HOST.boot_file_reads()),
            prerequisite: None,
            data_disk: None,
            log_signs: Arc::new(Mutex::new(BootSigns::default())),
            memory_max: MemoryMax::default(),
            memory_base: None,
            bootconfig: None,
            boot_properties: None,
            networking: None,
            direct_mapped: None,
            user_root: None,
            picture_section: None,
            graphics_sections: None,
            graphics_device: None,
            fixed_graphics: None,
            graphics_unavailable: None,
            device_crash_record: None,
            left_out: None,
            left_out_logged: false,
            copy_left_out: None,
            print_section: None,
            shared_memory: Vec::new(),
            guest_disk: None,
            volume_error_logged: false,
            volume_watch: None,
            zram_disk: None,
            verifier: Arc::new(dsa_host_core::verified_boot::Verifier::built_in(None)),
        }
    }

    /// Checks every boot with `verifier`, which keeps its hashes where the service says. Without
    /// it, the boot is checked with the key built into this host and nothing is kept between
    /// runs of the service.
    pub fn with_verified_boot(
        mut self,
        verifier: Arc<dsa_host_core::verified_boot::Verifier>,
    ) -> AndroidVmLauncher {
        self.verifier = verifier;
        self
    }

    /// Gets the user's disk ready for this boot (see `crate::disk_return`): sparse where this
    /// Windows build's HCS and virtdisk both open sparse disk files, grown to its volume and its partition
    /// table fitted. A disk that cannot be is started as it is; the reason goes to the log.
    fn prepare_data_disk(&mut self, disk: &Path) -> Result<(), String> {
        self.guest_disk = None;
        self.volume_error_logged = false;
        let sparse = crate::disk_return::sparse_disk_files_supported_here();
        let _guard = crate::service::guard_android_disk(self.user_root.as_deref(), disk)?;
        if let Err(why) = crate::disk_return::prepare_data_disk(disk, sparse) {
            eprintln!(
                "{}: {why}; Android starts with its disk as it is, and its free space is still \
                 matched to the volume's",
                self.id
            );
        }
        Ok(())
    }

    /// After the VM has stopped: compacts the user's disk when `compact` and that gives space
    /// back, and removes the boot's zram backing disk, which the next start makes new.
    fn give_disk_back(&mut self, compact: bool) {
        let guest = self.guest_disk.take();
        if let Some(disk) = self.data_disk.clone().filter(|_| compact) {
            crate::disk_return::Compactions::global().after_stop(
                &disk,
                self.user_root.as_deref(),
                guest,
            );
        }
        if let Some(zram) = self.zram_disk.take() {
            let guard = match self
                .user_root
                .as_deref()
                .filter(|root| crate::safe_fs::is_below(&zram, root))
            {
                Some(root) => crate::safe_fs::guard_files(root, &[&zram]).map(Some),
                None => Ok(None),
            };
            match guard {
                Ok(_guard) => match std::fs::remove_file(&zram) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => eprintln!(
                        "{}: zram's backing disk {} stays until the next start: {e}",
                        self.id,
                        zram.display()
                    ),
                },
                Err(why) => eprintln!(
                    "{}: zram's backing disk {} stays until the next start: {why}",
                    self.id,
                    zram.display()
                ),
            }
        }
    }

    /// Makes the grants table's and release slots' sections of the graphics memory the VM
    /// `config` describes, with the table's header. Sections that cannot be made are left out of
    /// this boot, which then sends every host-visible byte through the graphics stream; the
    /// reason is logged.
    fn make_graphics_sections(&mut self, config: &mut AndroidVmConfig) {
        self.graphics_sections = None;
        self.fixed_graphics = None;
        self.left_out = None;
        let Some(region) = config.graphics_region.clone() else {
            return;
        };
        let Some(user) = config.socket_sids.first() else {
            config.graphics_region = None;
            return;
        };
        // A device that ended Hyper-V's VM worker under this build is left out until a new build
        // is installed: the memory goes through the regions of a fixed size instead, as when
        // the device is refused. The log says so once, the status at every start it holds for.
        let crashed = self
            .device_crash_record
            .as_deref()
            .filter(|_| region.is_device())
            .and_then(|path| {
                dsa_host_core::device_crash::DeviceCrash::holding(path, crate::VERSION)
            });
        if let Some(record) = crashed {
            let notice = record.notice();
            if !self.left_out_logged {
                eprintln!("{}: {notice}", self.id);
                self.left_out_logged = true;
            }
            self.left_out = Some(notice.clone());
            config.graphics_region = Some(region.in_fixed_regions());
            self.make_fixed_graphics_sections(config, &notice);
            return;
        }
        // A build without the device virtualization API would refuse the VM that names the
        // device; the memory goes through shared memory regions of a fixed size instead, and
        // Android starts at once.
        if let Err(why) = crate::graphics_device::available() {
            config.graphics_region = Some(region.in_fixed_regions());
            self.make_fixed_graphics_sections(
                config,
                &format!("this Windows cannot host the device it comes through ({why})"),
            );
            return;
        }
        let sddl = crate::picture_region::section_sddl(user);
        let made = crate::graphics_region::GraphicsSections::create(&region, &sddl)
            .map_err(|why| format!("the memory shared for it could not be made ({why})"));
        match made {
            Ok(sections) => self.graphics_sections = Some(sections),
            Err(why) => {
                eprintln!(
                    "{}: host-visible graphics memory goes through the graphics stream this boot: \
                     {why}",
                    self.id
                );
                self.graphics_unavailable = Some(why);
                config.graphics_region = None;
            }
        }
    }

    /// Makes the two shared memory regions of a fixed size the graphics memory of `config` goes
    /// through when the device cannot start, `because` saying why it cannot, as it went before
    /// the device: the grants table and the data region, which only reserve their size. Regions
    /// that cannot be made are left out of this boot, which then sends every host-visible byte
    /// through the graphics stream; the reason is logged.
    fn make_fixed_graphics_sections(&mut self, config: &mut AndroidVmConfig, because: &str) {
        self.fixed_graphics = None;
        let Some(region) = config.graphics_region.clone().filter(|r| !r.is_device()) else {
            return;
        };
        let sddl = crate::picture_region::section_sddl(&region.user_sid);
        match crate::graphics_region::FixedGraphicsSections::create(&region, &sddl) {
            Ok(sections) => {
                self.fixed_graphics = Some(sections);
                self.graphics_unavailable = Some(format!(
                    "{because}; host-visible graphics memory goes through shared memory of a \
                     fixed size instead"
                ));
            }
            Err(why) => {
                eprintln!(
                    "{}: host-visible graphics memory goes through the graphics stream this boot: \
                     {because}, and the shared memory instead could not be made ({why})",
                    self.id
                );
                self.graphics_unavailable = Some(format!(
                    "{because}, and the shared memory instead could not be made ({why})"
                ));
                config.graphics_region = None;
            }
        }
    }

    /// Asks the running VM where the graphics memory's fixed regions are, for the guest's
    /// control daemon, which hears of both or of neither.
    fn find_fixed_graphics_regions(&mut self, system: &ComputeSystem, config: &AndroidVmConfig) {
        let Some((region, fixed)) = config
            .graphics_region
            .as_ref()
            .and_then(|region| Some((region, region.fixed?)))
        else {
            return;
        };
        use crate::picture_region::{guest_address_from_properties, properties_query};
        let found = system
            .properties(&properties_query(), CALL_TIMEOUT)
            .map(|document| {
                (
                    guest_address_from_properties(&document, &region.data_section()),
                    guest_address_from_properties(&document, region.grants_section()),
                    document,
                )
            });
        match found {
            Ok((Some(data), Some(grants), _)) => {
                eprintln!(
                    "{}: host-visible graphics memory goes through {} MiB of shared memory, which \
                     HCS places at {data:#x} in the VM (its grants at {grants:#x})",
                    self.id,
                    fixed.data_bytes >> 20
                );
                self.shared_memory
                    .push(dsa_protocol::control::GuestSharedMemory {
                        name: dsa_host_core::graphics_memory::GRANTS_NAME.into(),
                        guest_physical_address: grants,
                        length: fixed.grants_bytes,
                    });
                self.shared_memory
                    .push(dsa_protocol::control::GuestSharedMemory {
                        name: dsa_host_core::graphics_memory::DATA_NAME.into(),
                        guest_physical_address: data,
                        length: fixed.data_bytes,
                    });
            }
            Ok((_, _, document)) => eprintln!(
                "{}: host-visible graphics memory goes through the graphics stream this boot: HCS \
                 did not say where the shared memory is ({document})",
                self.id
            ),
            Err(why) => eprintln!(
                "{}: host-visible graphics memory goes through the graphics stream this boot: HCS \
                 did not say where the shared memory is ({why})",
                self.id
            ),
        }
    }

    /// Makes the section the VM `config` describes shares for print documents, with its header and
    /// the service's view. A section that cannot be made is left out of this boot, which then
    /// sends every document through the control channel; the reason is logged.
    fn make_print_section(&mut self, config: &mut AndroidVmConfig) {
        self.print_section = None;
        let Some(region) = config.print_region.clone() else {
            return;
        };
        let Some(user) = config.socket_sids.first() else {
            config.print_region = None;
            return;
        };
        let sddl = crate::picture_region::section_sddl(user);
        match crate::print_section::PrintSection::create(&region.section_name, &sddl, region.length)
        {
            Ok(section) => self.print_section = Some(section),
            Err(why) => {
                eprintln!(
                    "{}: printed documents go through the control channel this boot: the memory \
                     shared for them could not be made ({why})",
                    self.id
                );
                config.print_region = None;
            }
        }
    }

    /// Asks the running VM where the print documents' section is, for the guest's control
    /// daemon.
    fn find_print_region(&mut self, system: &ComputeSystem, config: &AndroidVmConfig) {
        let Some(region) = &config.print_region else {
            return;
        };
        use crate::picture_region::{guest_address_from_properties, properties_query};
        let found = system
            .properties(&properties_query(), CALL_TIMEOUT)
            .map(|document| {
                (
                    guest_address_from_properties(&document, &region.section_name),
                    document,
                )
            });
        match found {
            Ok((Some(address), _)) => {
                eprintln!(
                    "{}: printed documents go through {} MiB of shared memory, which HCS places \
                     at {address:#x} in the VM",
                    self.id,
                    region.length >> 20
                );
                self.shared_memory
                    .push(dsa_protocol::control::GuestSharedMemory {
                        name: dsa_host_core::print_region::REGION_NAME.into(),
                        guest_physical_address: address,
                        length: region.length,
                    });
            }
            Ok((None, document)) => eprintln!(
                "{}: printed documents go through the control channel this boot: HCS did not say \
                 where the shared memory is ({document})",
                self.id
            ),
            Err(why) => eprintln!(
                "{}: printed documents go through the control channel this boot: HCS did not say \
                 where the shared memory is ({why})",
                self.id
            ),
        }
    }

    /// Makes the section the VM `config` describes shares for decoded pictures, with its
    /// header. A section that cannot be made is left out of this boot, which then sends every
    /// picture through the video port; the reason is logged.
    fn make_picture_section(&mut self, config: &mut AndroidVmConfig) {
        self.picture_section = None;
        let Some(region) = config.picture_region.clone() else {
            return;
        };
        let Some(user) = config.socket_sids.first() else {
            config.picture_region = None;
            return;
        };
        let sddl = crate::picture_region::section_sddl(user);
        match crate::picture_region::PictureSection::create(
            &region.section_name,
            &sddl,
            region.length,
        ) {
            Ok(section) => self.picture_section = Some(section),
            Err(why) => {
                eprintln!(
                    "{}: decoded video pictures go through the video port this boot: the memory \
                     shared for them could not be made ({why})",
                    self.id
                );
                config.picture_region = None;
            }
        }
    }

    /// Asks the running VM where the picture section is, for the guest's control daemon.
    fn find_picture_region(&mut self, system: &ComputeSystem, config: &AndroidVmConfig) {
        self.shared_memory.clear();
        let Some(region) = &config.picture_region else {
            return;
        };
        use crate::picture_region::{guest_address_from_properties, properties_query};
        match system.properties(&properties_query(), CALL_TIMEOUT) {
            Ok(document) => match guest_address_from_properties(&document, &region.section_name) {
                Some(address) => {
                    eprintln!(
                        "{}: decoded video pictures go through {} MiB of shared memory, which \
                         HCS places at {address:#x} in the VM",
                        self.id,
                        region.length >> 20
                    );
                    self.shared_memory
                        .push(dsa_protocol::control::GuestSharedMemory {
                            name: dsa_host_core::video_slots::REGION_NAME.into(),
                            guest_physical_address: address,
                            length: region.length,
                        });
                }
                None => eprintln!(
                    "{}: decoded video pictures go through the video port this boot: HCS did not \
                     say where the shared memory is ({document})",
                    self.id
                ),
            },
            Err(why) => eprintln!(
                "{}: decoded video pictures go through the video port this boot: HCS did not say \
                 where the shared memory is ({why})",
                self.id
            ),
        }
    }

    /// Maps the read-only disks (the uncompressed copy of the system disk `images` makes, and
    /// the add-on disk while there is one) as virtual persistent memory at each boot where the
    /// host and the image can, so the guest maps their files instead of caching them (see
    /// [`direct_mapped_disks`]). Without it, every boot attaches them as SCSI disks.
    pub fn with_direct_mapped(
        mut self,
        images: Option<Arc<DirectMappedImages>>,
    ) -> AndroidVmLauncher {
        self.direct_mapped = images;
        self
    }

    /// Says the Android disk is in the user's own folder `root`, which the user can change.
    /// Keeps the record of the graphics memory device having ended Hyper-V's VM worker at
    /// `path`: a worker that ends while the VM has the device writes it, and the starts after go
    /// without the device until a new build is installed.
    pub fn with_device_crash_record(mut self, path: PathBuf) -> AndroidVmLauncher {
        self.device_crash_record = Some(path);
        self
    }

    pub fn with_user_root(mut self, root: Option<PathBuf>) -> AndroidVmLauncher {
        self.user_root = root;
        self
    }

    /// Gives each boot a network adapter on the network `networking` makes for it.
    pub fn with_networking(mut self, networking: crate::hcn::VmNetworking) -> AndroidVmLauncher {
        self.networking = Some(networking);
        self
    }

    /// Lets the running VM grow to the size in `max`, which the configuration source sets
    /// before each start: it starts at its configured memory and memory is hot-added while the
    /// guest is short of it.
    pub fn with_memory_max(mut self, max: MemoryMax) -> AndroidVmLauncher {
        self.memory_max = max;
        self
    }

    /// Asks `source` at each start for more bootconfig lines, beside the boot's secret: what
    /// the guest is to know before its init reads any property, such as which ARM translation
    /// package to use. It is given the VM's configuration, whose files say which image boots.
    pub fn with_bootconfig(mut self, source: BootconfigSource) -> AndroidVmLauncher {
        self.bootconfig = Some(source);
        self
    }

    /// Asks `properties` at every start for the property file to hand Android in the boot's
    /// initrd: the user's device identity, which Android reads once while it boots.
    pub fn with_boot_properties(mut self, properties: BootProperties) -> AndroidVmLauncher {
        self.boot_properties = Some(properties);
        self
    }

    /// Reads the signs of a late boot from `signs` as well as from the console: whoever reads
    /// Android's log while it boots fills it in. Each boot starts it afresh.
    pub fn with_log_signs(mut self, signs: Arc<Mutex<BootSigns>>) -> AndroidVmLauncher {
        self.log_signs = signs;
        self
    }

    /// What this boot's console and Android's log have shown about why it is late.
    fn signs(&self) -> BootSigns {
        let mut signs = self
            .console
            .as_ref()
            .map(ConsoleCapture::signs)
            .unwrap_or_default();
        signs.merge(&self.log_signs.lock().unwrap_or_else(|e| e.into_inner()));
        signs
    }

    /// Has the session ask `prerequisite` for what the VM cannot run without: it tries to
    /// provide that, and says what is missing, if anything. The VM does not start without it.
    pub fn with_prerequisite(mut self, prerequisite: Prerequisite) -> AndroidVmLauncher {
        self.prerequisite = Some(prerequisite);
        self
    }

    /// Writes each boot's initrd into `dir` instead of the machine's `tmp` folder in
    /// `%ProgramData%\DSA`.
    pub fn with_boot_dir(mut self, dir: PathBuf) -> AndroidVmLauncher {
        self.boot_dir = dir;
        self
    }

    /// Keeps every boot's serial console in the file at `path`, and reports its last lines
    /// when a start fails.
    pub fn with_console_log(mut self, path: PathBuf) -> AndroidVmLauncher {
        self.console_log = Some(path);
        self
    }

    /// Serves the console pipe `config` names and starts the boot's entry in the log.
    /// Returns the pipe to give the VM, or `None` when the console cannot be kept this time:
    /// the VM then boots without a serial port rather than not at all.
    fn begin_console(&mut self, config: &AndroidVmConfig) -> Option<String> {
        let (Some(pipe), Some(path)) = (&config.console_pipe, &self.console_log) else {
            return None;
        };
        if let Some(root) = self
            .user_root
            .as_deref()
            .filter(|root| crate::safe_fs::is_below(path, root))
        {
            let old = crate::console_log::old_copy_path(path);
            if let Err(why) = crate::safe_fs::guard_files(root, &[path, &old]) {
                let why = format!("the Android console is not kept for this boot: {why}");
                eprintln!("{}: {why}", self.id);
                self.console_report = Some(why);
                return None;
            }
        }
        let header = boot_header(
            SystemTime::now(),
            config.image_version.as_deref(),
            &config.full_kernel_cmdline(),
        );
        match ConsoleCapture::start(pipe, ConsoleLog::begin_boot(path, &header)) {
            Ok(capture) => {
                self.console = Some(capture);
                Some(pipe.clone())
            }
            Err(failed) => {
                let (error, mut log) = *failed;
                let why = format!("the Android console is not kept for this boot: {error}");
                eprintln!("{}: {why}", self.id);
                log.note(&why);
                self.console_report = Some(format!("{why} (log: {})", path.display()));
                None
            }
        }
    }

    /// Ends the console capture, keeping what it says for [`diagnostics`](GuestLauncher::diagnostics).
    fn end_console(&mut self, drain: Duration) {
        if let Some(mut console) = self.console.take() {
            if !console.finish(drain) {
                eprintln!(
                    "{}: the Android console's reader did not end; it ends by itself once \
                     the VM closes the pipe",
                    self.id
                );
            }
            self.console_report = Some(console.failure_report());
        }
    }

    /// Creates and starts the VM `config` describes, booting from `boot`.
    /// Gives the next attempt a new network endpoint. A VM whose worker process ended while it
    /// started can leave its endpoint attached, and HCN then refuses the next VM that names it
    /// (HRESULT 0x803B0014, `HCN_E_ENDPOINT_ALREADY_ATTACHED`).
    fn renew_network(&mut self, config: &mut AndroidVmConfig) {
        if let Some(networking) = &mut self.networking {
            config.network_adapter = networking.attach(&self.id);
        }
    }

    fn create_and_start(
        &mut self,
        config: &AndroidVmConfig,
        boot: &BootFiles,
    ) -> Result<(), String> {
        let document = config
            .to_hcs_document()
            .map_err(|e| e.to_string())?
            .to_string();
        // What is left of the VM before is cleared first: a compute system by this name is
        // ended, and a partition Hyper-V kept after its worker ended gets the VM a fresh name.
        let system = crate::compute_id::create_clearing_leftovers(
            &mut crate::hcs::Hcs {
                timeout: CALL_TIMEOUT,
            },
            &mut self.compute_id,
            &document,
            &mut |line| eprintln!("{line}"),
        )
        .map_err(|e| e.to_string())?;
        // The document names the graphics memory device; its host must be there before the VM
        // starts. A host that cannot be made fails this attempt, and the same start goes on at
        // once without the device (`start_dropping_shared_memory`).
        self.graphics_device = None;
        if let Some(region) = config.graphics_region.as_ref().filter(|r| r.is_device()) {
            let sections = self.graphics_sections.take().ok_or_else(|| {
                "the graphics memory's sections were not made for this start".to_string()
            })?;
            let sddl = crate::picture_region::section_sddl(&region.user_sid);
            let device = crate::graphics_device::GraphicsDevice::create(
                &system,
                sections,
                region.window,
                &region.user_sid,
                &sddl,
            )?;
            self.graphics_device = Some(device);
        }
        let started = self.grant_and_start(&system, config, boot);
        if let Err(why) = started {
            // Torn down before the VM it belongs to goes.
            self.graphics_device = None;
            return Err(why);
        }
        // Nothing is in the device's bars yet: the guest turns its memory space on as it finds
        // the device, and the renderer's first request after that puts the table's first unit
        // there (`crate::graphics_device`).
        if let (Some(_), Some(region)) = (&self.graphics_device, &config.graphics_region) {
            eprintln!(
                "{}: host-visible graphics memory goes through a window of {} MiB the VM sees as \
                 a PCI device, {}; each piece is backed only while an app holds it",
                self.id,
                region.window.window_bytes >> 20,
                match region.window.cap_bytes {
                    Some(cap) => format!("capped at {} MiB by the settings", cap >> 20),
                    None => "with no cap but the host's memory".to_string(),
                }
            );
        }
        // HCS assigns GPUs only to a running VM, as WSL does it. A host whose driver cannot
        // paravirtualize its GPU refuses; Android still renders through the host renderer, so
        // the VM keeps running and the reason goes to the log.
        if config.gpu_paravirtualization {
            if let Err(e) = system.modify(&gpu_assignment_request(), CALL_TIMEOUT) {
                eprintln!(
                    "the Android VM got no paravirtualized GPU and renders through the host \
                     renderer only: {e}"
                );
            }
        }
        // Without its ID nothing can reach the VM, so a VM whose ID cannot be read is of no
        // use.
        let vm_id = match system.runtime_id(CALL_TIMEOUT) {
            Ok(id) => id,
            Err(e) => {
                self.graphics_device = None;
                return Err(format!(
                    "the Android VM started but its ID could not be read: {e}"
                ));
            }
        };
        self.vm_id.set(Some(vm_id));
        self.find_picture_region(&system, config);
        // After the pictures', which starts the list afresh.
        self.find_fixed_graphics_regions(&system, config);
        self.find_print_region(&system, config);
        self.system = Some(Arc::new(system));
        self.memory_base = Some(u64::from(config.memory_mb));
        Ok(())
    }

    /// Lets the VM `system` into its files and starts it.
    fn grant_and_start(
        &mut self,
        system: &ComputeSystem,
        config: &AndroidVmConfig,
        boot: &BootFiles,
    ) -> Result<(), String> {
        // The VM opens its disk when it starts. A disk in the user's profile admits only the
        // user, SYSTEM and administrators, so the VM is let in to that one file first. The
        // direct-mapped system disk is not: its folder lets every VM read it and none write it.
        let mut access = vec![config.data_disk.clone()];
        access.extend(boot.vm_access());
        access.extend(config.pstore_disk.iter().cloned());
        access.extend(config.addon_disk.iter().cloned());
        access.extend(config.zram_disk.iter().cloned());
        // Changing a file's access list as SYSTEM, in a folder its user can change, only on
        // the very file checked: the folders are held until the VM has it open.
        let _guard =
            crate::service::guard_android_disk(self.user_root.as_deref(), &config.data_disk)?;
        // The VM's account follows the name HCS made it under.
        let compute_id = self.compute_id.current().to_string();
        for path in &access {
            grant_vm_access(&compute_id, path).map_err(|e| {
                format!(
                    "the Android VM could not be given access to {}: {e}",
                    path.display()
                )
            })?;
        }
        // On any failure the caller drops the system, which closes the handle and so removes
        // the VM.
        system.start(CALL_TIMEOUT).map_err(|e| e.to_string())
    }

    /// Holds the running VM's ID, for the control channel's listener to bind to. It is set
    /// once the VM has started and cleared once it has stopped.
    pub fn vm_id_slot(&self) -> VmIdSlot {
        VmIdSlot::clone(&self.vm_id)
    }

    /// The running VM's ID, which the control channel's Hyper-V sockets are bound to.
    pub fn runtime_id(&self) -> Result<Guid, String> {
        self.vm_id
            .get()
            .ok_or_else(|| "the Android VM is not running".to_string())
    }
}

impl GuestLauncher for AndroidVmLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        if self.system.is_some() {
            return Err("the Android VM is already running".into());
        }
        // A previous boot's console is finished by its stop; this is only a safety net, so
        // the pipe's name is free again.
        self.end_console(Duration::ZERO);
        self.console_report = None;
        self.copy_left_out = None;
        *self.log_signs.lock().unwrap_or_else(|e| e.into_inner()) = BootSigns::default();
        // Before anything opens the user's disk, which the configuration does: the last stop
        // may still be giving its space back, with the file to itself.
        crate::disk_return::Compactions::global().wait(&self.users_disk);
        let mut config = (self.config)()?;
        config.check_settings().map_err(|e| e.to_string())?;
        self.data_disk = Some(config.data_disk.clone());
        let disk = config.data_disk.clone();
        self.prepare_data_disk(&disk)?;
        // The add-on disk this start attaches: a change the user made while Android ran takes
        // the place of the disk before now, and a disk without add-ons is not attached.
        if let Some(path) = config.addon_disk.clone() {
            let disk = dsa_host_core::addon_disk::AddonDisk::new(
                path,
                dsa_host_core::addon_disk::Format::Vhd,
            );
            if disk.prepare_for_boot().is_empty() {
                config.addon_disk = None;
            }
        }
        if let Some(images) = &self.direct_mapped {
            match direct_mapped_disks(&config, images) {
                Ok(mapped) => config.direct_mapped = Some(mapped),
                Err(why) => eprintln!(
                    "{}: {why}; Android starts with its disks on SCSI this time",
                    self.id
                ),
            }
        }
        // The host is the guest's bootloader: it checks the image it is about to boot, the
        // disk it attaches, the kernel and the initrd, and tells the guest how it was booted.
        // An image that fails is not booted.
        let (verified, copy_problem) = {
            use dsa_host_core::verified_boot::{BootImage, CheckedBoot, MappedCopy};
            let system = config
                .system_image
                .clone()
                .unwrap_or_else(|| config.data_disk.clone());
            let image_dir = config
                .initrd
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| system.parent().map(Path::to_path_buf).unwrap_or_default());
            let image = BootImage {
                image_dir: &image_dir,
                kernel: &config.kernel,
                initrd: config.initrd.as_deref(),
                system_disk: &system,
                mapped_copy: config.direct_mapped.as_ref().map(|mapped| MappedCopy {
                    path: &mapped.system_disk,
                    disk: &mapped.support.system_disk,
                }),
            };
            // The direct-mapped copy is the host's: one that does not pass while the image's own
            // disk does is made again from the image, once, as part of this start.
            let remake = || -> Result<(), String> {
                let images = self
                    .direct_mapped
                    .as_ref()
                    .ok_or_else(|| "this host makes no direct-mapped copies".to_string())?;
                let (version, dir) = config
                    .system_image
                    .as_deref()
                    .and_then(crate::pmem_disk::image_of)
                    .ok_or_else(|| "the image's folder cannot be named".to_string())?;
                images.remake(&version, &dir)
            };
            let checked = match self.verifier.verify_remaking(&image, &remake) {
                Ok(checked) => checked,
                Err(why) => {
                    eprintln!("{}: {why}", self.id);
                    return Err(why);
                }
            };
            eprintln!("{}: {}", self.id, checked.verified().describe());
            match checked {
                CheckedBoot::AsGiven(verified) => (verified, None),
                CheckedBoot::OwnDisk {
                    verified,
                    copy_problem,
                } => (verified, Some(copy_problem)),
            }
        };
        // The direct-mapped copy does not pass and could not be made sound again, while the
        // image's own disk has just passed: this start goes on from that disk, outside the
        // direct-mapped mode, rather than stopping on a file of the host's. The copy is given up
        // until the service restarts, and the status says so while Android runs.
        if let Some(problem) = copy_problem {
            config.direct_mapped = None;
            let image = config
                .system_image
                .as_deref()
                .and_then(crate::pmem_disk::image_of);
            match (&self.direct_mapped, image) {
                (Some(images), Some((version, _))) => images.give_up(&version, &problem),
                _ => eprintln!("{}: direct-mapped: {problem}", self.id),
            }
            self.copy_left_out = Some(problem);
        }
        config.kernel_cmdline = dsa_host_core::verified_boot::strip_cmdline(&config.kernel_cmdline);
        // zram's backing disk, made new for this boot and sized from the memory it starts with.
        // Android starts without it when it cannot be made: zram then keeps all it holds.
        if let Some(path) = config.zram_disk.clone() {
            use dsa_host_core::disk::zram_backing::{make_for_boot, Format};
            match make_for_boot(&path, Format::DynamicVhd, config.memory_mb) {
                Ok(line) => eprintln!("{}: {line}", self.id),
                Err(why) => {
                    eprintln!(
                        "{}: {why}; Android starts without it, so what stays cold in zram stays \
                         in memory",
                        self.id
                    );
                    config.zram_disk = None;
                }
            }
        }
        let mut more = self
            .bootconfig
            .as_mut()
            .map(|source| source(&config))
            .unwrap_or_default();
        if let Some(mapped) = &config.direct_mapped {
            // The add-on images come from their own partitions on the persistent memory, while
            // the add-on disk is mapped; the system's from the image's table for the mode.
            if mapped.addon_bytes.is_some() {
                more = dsa_host_core::addon_disk::direct_mapped_bootconfig(&more);
            } else {
                more.push_str(dsa_host_core::addon_disk::DIRECT_MAPPED_BOOTCONFIG);
            }
        }
        if config.zram_disk.is_some() {
            more.push_str(dsa_host_core::disk::zram_backing::BOOTCONFIG_ON);
        }
        // The host volume's size and its room for /data: the guest's kernel shows them as
        // /data's size and free space, holds /data to the room, and grows it as it fills. A
        // new install's /data starts small only with them; without them Android formats the
        // whole partition and shows its real size.
        match crate::disk_return::volume(&config.data_disk) {
            Ok(volume) => {
                more.push_str(&dsa_host_core::disk::space::data_space_bootconfig(&volume))
            }
            Err(why) => eprintln!(
                "{}: {why}; Android sees /data's own size and free space this boot, not the \
                 volume's",
                self.id
            ),
        }
        {
            let id = &self.id;
            more.push_str(
                &verified.bootconfig_for_data(&config.data_disk, &|line| eprintln!("{id}: {line}")),
            );
        }
        self.zram_disk = config.zram_disk.clone();
        let properties = self
            .boot_properties
            .as_mut()
            .and_then(|properties| properties(&config));
        config.kernel_cmdline = format!("{} {}", config.kernel_cmdline, bootconfig::CMDLINE_FLAG);
        // Before the console's header, which records the kernel command line: fine-grained
        // memory tells the guest's kernel the host's fault cluster.
        // What this build's HCS does not know, or what ends its VM worker, is left out of the
        // document from the start, so the first attempt is one the host accepts. A build that
        // cannot be read keeps the shared memory, and the attempts below drop it if refused.
        config.fine_grained_memory = false;
        self.graphics_unavailable = None;
        if let Some((build, ubr)) = windows_build() {
            let had_graphics = config.graphics_region.is_some();
            if config.fit_to_build(build, ubr) {
                if had_graphics {
                    self.graphics_unavailable = Some(format!(
                        "Windows build {build} cannot share memory with a VM"
                    ));
                }
                eprintln!(
                    "{}: Windows build {build} cannot share memory with a VM; Android starts \
                     without memory shared for graphics and decoded video pictures",
                    self.id
                );
            }
        }
        // The console is kept from here, so a boot whose files cannot be prepared is still
        // in the log with its reason.
        config.console_pipe = self.begin_console(&config);
        // Removed when this function returns if the VM did not start, since nothing reads them
        // then, and otherwise once the VM may no longer read them (`self.boot_files`).
        let boot = prepare_boot(
            GuestArch::HOST,
            &mut config,
            properties.as_deref(),
            secret,
            &more,
            &self.boot_dir,
            &crate::paths::unique_name(&self.id, ""),
        )?;
        // The guest kernel's last log of the boot before is on this disk; one that is missing
        // or damaged is made again, empty, and Android starts either way.
        if let Some(pstore) = &config.pstore_disk {
            if let Err(why) = dsa_host_core::disk::pstore::ensure(pstore) {
                eprintln!("{why}; Android starts without its last log");
                config.pstore_disk = None;
            }
        }
        if let Some(networking) = &mut self.networking {
            config.network_adapter = networking.attach(&self.id);
        }
        self.make_picture_section(&mut config);
        self.make_graphics_sections(&mut config);
        self.make_print_section(&mut config);
        // A host that refuses the graphics memory device refuses the whole VM: Android then
        // starts at once without the device alone. A Windows build whose HCS does not take the
        // shared memory regions refuses the whole VM too: Android then starts without the
        // regions the guest writes, then without any. Every attempt's reason goes to the log,
        // and the session reports the first and the last.
        let id = self.id.clone();
        // The print documents' region goes with the graphics memory: both are written by the
        // guest.
        let (graphics_device, graphics, pictures) = (
            config
                .graphics_region
                .as_ref()
                .is_some_and(|region| region.is_device()),
            config.graphics_region.is_some() || config.print_region.is_some(),
            config.picture_region.is_some(),
        );
        let mut started = start_dropping_shared_memory(
            &id,
            graphics_device,
            graphics,
            pictures,
            &mut |attempt, refused| {
                match attempt {
                    StartAttempt::AsConfigured => {}
                    StartAttempt::WithoutGraphicsDevice => {
                        // The memory goes through shared memory regions of a fixed size
                        // instead, as it did before the device; what refused the device is what
                        // the renderer and the user read.
                        let because = format!(
                            "Android did not start with the device it comes through ({})",
                            refused.unwrap_or("refused")
                        );
                        self.graphics_unavailable = Some(because.clone());
                        self.graphics_sections = None;
                        self.graphics_device = None;
                        config.graphics_region = config
                            .graphics_region
                            .take()
                            .map(crate::graphics_region::GraphicsRegion::in_fixed_regions);
                        self.make_fixed_graphics_sections(&mut config, &because);
                        self.renew_network(&mut config);
                    }
                    StartAttempt::WithoutGraphicsMemory => {
                        if config.graphics_region.is_some() {
                            self.graphics_unavailable = refused.map(|why| {
                                format!(
                                    "Android did not start with memory shared with the VM ({why})"
                                )
                            });
                        }
                        config.graphics_region = None;
                        self.graphics_sections = None;
                        self.graphics_device = None;
                        self.fixed_graphics = None;
                        config.print_region = None;
                        self.print_section = None;
                        self.renew_network(&mut config);
                    }
                    StartAttempt::WithoutPictureMemory => {
                        config.picture_region = None;
                        self.picture_section = None;
                        self.renew_network(&mut config);
                    }
                }
                self.create_and_start(&config, &boot)
            },
            &mut |line| eprintln!("{line}"),
        );
        // A host that refuses zram's backing disk must not keep Android from starting: one more
        // attempt goes without it, and the guest, which finds no partition for zram, swaps to
        // zram alone.
        if let (Err(why), Some(zram)) = (&started, &config.zram_disk) {
            eprintln!(
                "{id}: the Android VM did not start with zram's backing disk {} ({why}); \
                 starting it without",
                zram.display()
            );
            config.zram_disk = None;
            self.renew_network(&mut config);
            started = self.create_and_start(&config, &boot);
        }
        // A VM that did not come up leaves no network behind, whether or not the session
        // stops it afterwards.
        if started.is_err() {
            if let Some(networking) = &mut self.networking {
                networking.detach();
            }
        } else {
            self.boot_files.started(boot);
        }
        started
    }

    fn can_power_off(&self) -> bool {
        self.system.is_some()
    }

    /// The guest kernel's Hyper-V shutdown driver takes the request, and has the image shut
    /// Android down (dsa-power-off.rc).
    fn ask_power_off(&mut self, within: Duration) -> Result<(), String> {
        let system = self.system.as_ref().ok_or("no VM runs")?;
        system
            .request_shutdown(within.min(CALL_TIMEOUT))
            .map_err(|why| why.to_string())
    }

    fn stop(&mut self, _timeout: Duration) -> Result<(), String> {
        // The volume no longer matters to a guest that is stopping.
        self.volume_watch = None;
        let Some(system) = self.system.as_ref() else {
            // A start that failed part of the way may have served the console already, and
            // made the network.
            self.end_console(CONSOLE_DRAIN);
            if let Some(networking) = &mut self.networking {
                networking.detach();
            }
            self.boot_files.stopped();
            // A start that failed made zram's disk; the user's disk was never written.
            self.give_disk_back(false);
            return Ok(());
        };
        // A VM that has already exited (it died during boot, or crashed) only needs its handle
        // closed, unless its worker process ended under it: then it is also ended through HCS,
        // which asks HCS to let go of whatever is left of it (the log says what HCS answered).
        // A partition HCS still keeps after that is met at the next start
        // (`crate::compute_id`).
        if let Some(exit) = system
            .exit_document()
            .map(|document| crate::vm_exit::VmExit::parse(&document))
            .filter(crate::vm_exit::VmExit::worker_died)
        {
            match system.terminate(CALL_TIMEOUT) {
                Ok(()) => eprintln!(
                    "{}: ended the VM {} through HCS after its worker process ended ({})",
                    self.id,
                    self.compute_id.current(),
                    exit.describe()
                ),
                Err(why) => eprintln!(
                    "{}: HCS did not end the VM {} after its worker process ended ({why}); its \
                     handle is closed now",
                    self.id,
                    self.compute_id.current()
                ),
            }
        } else if !system.wait_exited(Duration::ZERO) {
            // Android did not power itself off.
            system.terminate(CALL_TIMEOUT).map_err(|e| e.to_string())?;
            if !system.wait_exited(TERMINATE_GRACE) {
                return Err(format!(
                    "the Android VM did not exit within {} s of being terminated",
                    TERMINATE_GRACE.as_secs()
                ));
            }
        }
        // The device first, while the compute system is still open. The VM has exited, so its
        // ranges went with it: the device asks no worker to take them out, and only closes
        // their sections and its host.
        if let Some(device) = &mut self.graphics_device {
            device.vm_ended();
        }
        self.graphics_device = None;
        self.system = None;
        self.memory_base = None;
        self.vm_id.set(None);
        // The VM no longer maps the picture section; it goes once the window manager lets
        // its view go too.
        self.shared_memory.clear();
        self.picture_section = None;
        self.graphics_sections = None;
        self.fixed_graphics = None;
        self.print_section = None;
        // Nothing reads the boot's files any more.
        self.boot_files.stopped();
        // The VM is gone, so its end of the console pipe closes and the rest is read.
        self.end_console(CONSOLE_DRAIN);
        // Its network goes with it.
        if let Some(networking) = &mut self.networking {
            networking.detach();
        }
        // The disks are the host's again.
        self.give_disk_back(true);
        Ok(())
    }

    fn exited(&mut self) -> Option<String> {
        let system = self.system.as_ref()?;
        if !system.wait_exited(Duration::ZERO) {
            return None;
        }
        let exit = crate::vm_exit::VmExit::parse(&system.exit_document().unwrap_or_default());
        Some(if exit.worker_died() {
            format!(
                "Hyper-V's VM worker process ended unexpectedly, and the Android VM with it ({})",
                exit.describe()
            )
        } else if exit.host_failed() {
            format!(
                "a virtual device Hyper-V gives the Android VM failed, and the VM ended with it \
                 ({})",
                exit.describe()
            )
        } else {
            "the Android VM exited by itself".to_string()
        })
    }

    /// HCS reports the VM's exit as an event, which the session hears at once. An end nobody
    /// asked for goes to the log once, with what HCS said. A worker that ended while the VM had
    /// the graphics memory device, or a failure HCS lays on that device, is recorded, so the
    /// starts after go without the device until a new build is installed.
    fn notify_exit(&mut self, exit: GuestExit) -> bool {
        let id = self.id.clone();
        let crash_record = self
            .device_crash_record
            .clone()
            .filter(|_| self.graphics_device.is_some());
        match self.system.as_ref() {
            Some(system) => {
                system.on_exit(Box::new(move |document| {
                    let ended = crate::vm_exit::VmExit::parse(document);
                    if ended.worker_died() {
                        eprintln!(
                            "{id}: Hyper-V's VM worker process ended unexpectedly, and the \
                             Android VM with it ({})",
                            ended.describe()
                        );
                    } else if ended.unexpected() {
                        eprintln!(
                            "{id}: the Android VM ended by itself ({})",
                            ended.describe()
                        );
                    }
                    let device_ended_it = ended.worker_died()
                        || ended.names_device(crate::graphics_region::INSTANCE_ID);
                    if let Some(path) = crash_record.as_deref().filter(|_| device_ended_it) {
                        let record = dsa_host_core::device_crash::DeviceCrash {
                            build: crate::VERSION.to_string(),
                            device: "the graphics memory device".into(),
                            why: ended.describe(),
                        };
                        match record.write(path) {
                            Ok(()) => eprintln!(
                                "{id}: the VM had the graphics memory device when its worker \
                                 ended; DSA {} leaves the device out of every start from now \
                                 until a new build is installed",
                                crate::VERSION
                            ),
                            Err(why) => eprintln!(
                                "{id}: the VM had the graphics memory device when its worker \
                                 ended, but {} could not be written ({why}); the next start \
                                 tries the device again",
                                path.display()
                            ),
                        }
                    }
                    exit.ended()
                }));
                true
            }
            None => false,
        }
    }

    /// A start that returned an error never ran the guest: HCS or HCN refused the VM, or its
    /// files could not be prepared. The session counts a file the image does not bring against
    /// the image before it asks this. A VM that ended during boot failed on the host when its
    /// kernel printed nothing on the console, as when the VM worker process dies at start, and
    /// when no console could be kept for the boot, since then nothing shows the kernel ran.
    fn failure_side(&mut self) -> FailureSide {
        let Some(system) = self.system.as_ref() else {
            return FailureSide::Host;
        };
        // A worker process that ended under a booting guest, or a device the host gives the VM
        // that failed, is the host's failure, whatever the guest printed: it does not count
        // against the image.
        let host_ended_it = system
            .exit_document()
            .is_some_and(|document| crate::vm_exit::VmExit::parse(&document).host_failed());
        FailureSide::from_ended_vm(
            host_ended_it,
            self.console
                .as_ref()
                .map(crate::console_pipe::ConsoleCapture::guest_printed),
        )
    }

    fn diagnostics(&mut self) -> Option<String> {
        self.console_report
            .clone()
            .or_else(|| self.console.as_ref().map(ConsoleCapture::failure_report))
    }

    /// Read again at each refused start, not kept from the service's start: the user may have
    /// changed the boot configuration or a feature meanwhile.
    fn host_virtualization(&mut self) -> dsa_host_core::host_virtualization::HostVirtualization {
        crate::host_virtualization::read()
    }

    fn vm_id(&self) -> Option<String> {
        self.runtime_id().ok().map(|g| g.to_string())
    }

    fn shared_memory(&self) -> Vec<dsa_protocol::control::GuestSharedMemory> {
        self.shared_memory.clone()
    }

    /// The running VM's graphics memory window, whose pieces the renderer backs and drops.
    fn graphics_memory(
        &self,
    ) -> Option<std::sync::Arc<dyn dsa_host_core::graphics_memory::GraphicsMemoryHost>> {
        self.graphics_device.as_ref().map(|device| device.host())
    }

    /// What this boot left out and why: the graphics memory device a crash record holds out,
    /// and the direct-mapped copy of the system disk that could not be made sound again.
    fn left_out(&self) -> Option<String> {
        match (&self.left_out, &self.copy_left_out) {
            (Some(device), Some(copy)) => Some(format!("{device}; {copy}")),
            (device, copy) => device.clone().or_else(|| copy.clone()),
        }
    }

    fn graphics_memory_unavailable(&self) -> Option<String> {
        if self.graphics_device.is_some() || self.system.is_none() {
            return None;
        }
        self.graphics_unavailable.clone()
    }

    /// The data window the running VM's fixed graphics memory regions were made for, while the
    /// graphics memory goes through them instead of the device.
    fn fixed_graphics_memory(&self) -> Option<dsa_host_core::graphics_memory::DataWindow> {
        self.system
            .as_ref()
            .and(self.fixed_graphics.as_ref())
            .map(|sections| sections.window)
    }

    /// The service's view of the print documents' section, while HCS has said where the VM sees
    /// it: the guest is told of it only then.
    fn print_region(&self) -> Option<std::sync::Arc<dyn dsa_host_core::video_slots::SharedRegion>> {
        let told = self
            .shared_memory
            .iter()
            .any(|region| region.name == dsa_host_core::print_region::REGION_NAME);
        if !told {
            return None;
        }
        self.print_section.as_ref().map(|section| section.region())
    }

    /// The window manager the service keeps is the only prerequisite that can go while the VM
    /// runs, and the session hears its comings and goings from the window manager itself.
    /// Following the host's network is done here too, so the launcher tells the session when
    /// Windows reports a change of the host's routes or interfaces, or a move is ready.
    fn notify_prerequisite(&mut self, change: PrerequisiteChange) -> bool {
        match &mut self.networking {
            Some(networking) => networking.notify(change),
            None => true,
        }
    }

    fn keeps_window_manager(&self) -> bool {
        self.prerequisite.is_some()
    }

    fn prerequisite(&mut self) -> Option<String> {
        // Asked when the host's network changed (or about once a second when Windows would
        // not say): the time to keep an advanced network on the adapter the host uses now.
        if let (Some(networking), Some(system)) = (&mut self.networking, &self.system) {
            networking.follow(&self.id, &|request: &str| {
                system
                    .modify(request, CALL_TIMEOUT)
                    .map_err(|e| e.to_string())
            });
        }
        self.prerequisite.as_mut().and_then(|check| check())
    }

    fn agent_refused_for_keys(&mut self) -> bool {
        self.signs().agent_refused_for_keys()
    }

    fn explain_stall(&mut self, stall: GuestStall) -> Option<String> {
        let log = self.console.as_ref()?.log_path();
        let signs = self.signs();
        Some(match stall {
            GuestStall::BootUnfinished => explain_unfinished_boot(&signs, &log, &BOOT_WORDS),
            GuestStall::AgentUnreachable => {
                explain_unreachable_agent(&signs, &log, self.data_disk.as_deref(), &BOOT_WORDS)
            }
        })
    }

    /// Pauses the whole VM. Its memory stays allocated to the VM process, where Windows can
    /// page it out like any process's, and nothing in the guest runs until the thaw.
    fn freeze(&mut self) -> Result<(), String> {
        let system = self
            .system
            .as_ref()
            .ok_or("the Android VM is not running")?;
        system
            .pause(CALL_TIMEOUT)
            .map_err(|e| format!("the Android VM could not be paused: {e}"))
    }

    fn thaw(&mut self) -> Result<(), String> {
        let Some(system) = self.system.as_ref() else {
            return Ok(());
        };
        system
            .resume(CALL_TIMEOUT)
            .map_err(|e| format!("the Android VM could not be resumed: {e}"))
    }

    fn memory_range_mb(&self) -> Option<(u64, u64)> {
        self.system.as_ref()?;
        let base = self.memory_base?;
        let max = (*self.memory_max.lock().unwrap_or_else(|e| e.into_inner()))?;
        (max > base).then_some((base, max))
    }

    fn set_memory_mb(&mut self, mb: u64) -> Result<(), String> {
        let system = self
            .system
            .as_ref()
            .ok_or("the Android VM is not running")?;
        system
            .modify(&crate::vm::memory_resize_request(mb), CALL_TIMEOUT)
            .map_err(|e| format!("the Android VM's memory could not be set to {mb} MiB: {e}"))
    }

    fn memory_resizer(&mut self) -> Option<Box<dyn MemoryResizer>> {
        let system = self.system.as_ref()?;
        Some(Box::new(VmMemoryResizer(Arc::downgrade(system))))
    }

    fn memory_growth_failed(&mut self, why: &str) {
        // The guest keeps the memory it started with. Whether to start it larger instead is
        // a decision about idle memory, so it is reported rather than made here.
        eprintln!("{}", growth_failed_line(why, self.memory_base));
    }

    fn disk_facts(&mut self) -> Option<DiskFacts> {
        self.system.as_ref()?;
        let disk = self.data_disk.as_ref()?;
        match crate::disk_return::volume(disk) {
            Ok(volume) => {
                self.volume_error_logged = false;
                Some(DiskFacts { volume })
            }
            Err(why) => {
                if !std::mem::replace(&mut self.volume_error_logged, true) {
                    eprintln!(
                        "{}: {why}; Android's free space is not matched to the volume's",
                        self.id
                    );
                }
                None
            }
        }
    }

    fn guest_disk_space(&mut self, space: &GuestSpace) {
        self.guest_disk = Some(*space);
    }

    fn watch_disk_volume(&mut self, changed: dsa_host_core::disk::space::VolumeChanged) {
        self.volume_watch = None;
        if self.system.is_none() {
            return;
        }
        let Some(disk) = self.data_disk.as_ref() else {
            return;
        };
        match crate::disk_return::VolumeWatch::start(disk, changed) {
            Ok(watch) => self.volume_watch = Some(watch),
            Err(why) => eprintln!(
                "{}: {why}; Android's free space follows the volume only when Android starts or \
                 reports",
                self.id
            ),
        }
    }
}

/// Resizes the running VM's memory on the session's resize thread. HCS can take a minute over a
/// resize (it answered one that took 1.5 GiB back after 45 s), and the session must not wait
/// for it. It holds the VM weakly: a VM that stopped meanwhile is not kept open by it.
struct VmMemoryResizer(std::sync::Weak<ComputeSystem>);

impl MemoryResizer for VmMemoryResizer {
    fn set_memory_mb(&mut self, mb: u64) -> Result<(), String> {
        let system = self
            .0
            .upgrade()
            .ok_or("the Android VM stopped before its memory could be set")?;
        system
            .modify(&crate::vm::memory_resize_request(mb), CALL_TIMEOUT)
            .map_err(|e| format!("the Android VM's memory could not be set to {mb} MiB: {e}"))
    }
}

/// This Windows build's number and update revision, as the registry records them.
pub(crate) fn windows_build() -> Option<(u32, u32)> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    };
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let key = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let build_name = wide("CurrentBuildNumber");
    let ubr_name = wide("UBR");
    let mut build = [0u16; 16];
    let mut size = std::mem::size_of_val(&build) as u32;
    // SAFETY: the buffer and its size in bytes describe the same memory.
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            build_name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            build.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if code != ERROR_SUCCESS {
        return None;
    }
    let len = build.iter().position(|&c| c == 0).unwrap_or(build.len());
    let build: u32 = String::from_utf16_lossy(&build[..len])
        .trim()
        .parse()
        .ok()?;
    let mut ubr = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: as above, for a DWORD. A build without UBR reads as revision 0.
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            ubr_name.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut ubr as *mut u32).cast(),
            &mut size,
        )
    };
    if code != ERROR_SUCCESS {
        ubr = 0;
    }
    Some((build, ubr))
}
