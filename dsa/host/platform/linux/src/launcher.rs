//! The Android VM as the session's guest launcher: crosvm under KVM, run as the user it is for.
//!
//! Each boot's secret reaches the guest as a bootconfig appended to a copy of the image's
//! initrd, readable only by the user, as on every host. The copy exists only while the VM
//! starts: crosvm has loaded it into the guest's memory by the time the guest kernel prints
//! its first line, and it is deleted then. The user's device identity, when they changed it,
//! travels in the same copy.
//!
//! The session stops Android over the control channel; where nothing in Android answers, the
//! launcher asks the guest's kernel to leave its file systems clean and power off (SysRq on the
//! console, see `crosvm::READ_ONLY_SEQUENCE`). Stopping ends a VM that still runs after that
//! through crosvm's control socket, and kills crosvm if that does not work either. Every guest
//! process has ended once `stop` returns `Ok`, because the VM itself is gone.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dsa_host_core::boot_signs::{
    explain_unfinished_boot, explain_unreachable_agent, BootSigns, BootWords,
};
use dsa_host_core::bootconfig;
use dsa_host_core::device_identity::{append_overlay, ramdisk_overlay};
use dsa_host_core::direct_mapped_disk::DirectMappedImages;
use dsa_host_core::host_api::NetworkStatus;
use dsa_host_core::memory::growth_failed_line;
use dsa_host_core::session::{GuestExit, GuestLauncher, GuestStall, PrerequisiteChange};
use dsa_host_core::start_failure::FailureSide;
use dsa_protocol::auth::{bootconfig_entry, BootSecret};

use crate::console::{boot_header, capture, Tail};
use crate::crosvm::{
    virtio_mem_bytes, GuestArch, NetworkBackend, VmConfig, POWER_OFF, READ_ONLY_SAID,
    READ_ONLY_SEQUENCE,
};
use crate::crosvm_control::{Control, Request};
use crate::image::ImageFiles;
use crate::network::{place_tap, VmNetwork};
use crate::users::{Account, BeforeExec};

/// What this host tells the user about a late boot that no other host would.
const BOOT_WORDS: BootWords<'static> = BootWords {
    renderer_note: "The renderer (dsa-gfx) is started by DSA's window manager, which must run in \
                    your desktop session.",
    start_over: "run `dsa reset`, or `dsa stop` and move",
};

/// How long crosvm may take to open its control socket and start the guest kernel.
const START_WAIT: Duration = Duration::from_secs(30);
/// How long crosvm may take to exit after it is told to stop or is killed.
const QUIT_GRACE: Duration = Duration::from_secs(10);
/// How long the guest's kernel may take to make its file systems read only. It takes a moment;
/// one that hangs is powered off all the same.
const READ_ONLY_WAIT: Duration = Duration::from_secs(5);

/// What one boot starts: the image's files and version, and its memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootPlan {
    pub files: ImageFiles,
    pub image_version: Option<String>,
    /// The memory the VM starts with, in MiB.
    pub memory_mb: u32,
    /// How far it may grow while it runs, in MiB.
    pub memory_max_mb: Option<u32>,
}

/// Supplies the plan of each boot.
pub type PlanSource = Box<dyn FnMut() -> Result<BootPlan, String> + Send>;
/// Supplies more bootconfig lines (`key = "value"`) for each boot of the image whose files it
/// is given, beside the secret.
pub type BootconfigSource = Box<dyn FnMut(&ImageFiles) -> String + Send>;
/// Supplies the properties each boot hands Android in its initrd, if any.
pub type BootProperties = Box<dyn FnMut(&ImageFiles) -> Option<String> + Send>;
/// Says what the VM cannot run without and is missing, and tries to provide it.
pub type Prerequisite = Box<dyn FnMut() -> Option<String> + Send>;
/// Whether the next boot's network is on the LAN (advanced networking) rather than NAT.
pub type AdvancedNetworking = Box<dyn FnMut() -> bool + Send>;
/// The network of a user's running VM, as the local API reports it.
pub type SharedNetworkStatus = Arc<Mutex<Option<NetworkStatus>>>;

/// The crosvm process of each running VM, by the VM's vsock address, for the memory report.
fn running_vms() -> &'static Mutex<HashMap<u32, u32>> {
    static VMS: OnceLock<Mutex<HashMap<u32, u32>>> = OnceLock::new();
    VMS.get_or_init(Default::default)
}

/// The process ID of the crosvm that runs the VM at `cid`.
pub fn vm_process(cid: u32) -> Option<u32> {
    running_vms()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&cid)
        .copied()
}

/// A file that is removed when this is dropped.
struct TransientFile(PathBuf);

impl Drop for TransientFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct Networking {
    advanced: AdvancedNetworking,
    network: VmNetwork,
    status: SharedNetworkStatus,
}

struct RunningVm {
    child: Child,
    console_input: Option<ChildStdin>,
    control: Control,
    readers: Vec<JoinHandle<()>>,
    /// The memory it started with and may grow to, in MiB, when it may grow. It boots with
    /// the first, and the rest is its virtio-mem region.
    memory: Option<(u64, u64)>,
}

impl RunningVm {
    fn exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    fn wait_exit(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.exited() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Has the guest's kernel leave its file systems clean, which it says on the console
    /// `console`, and power the VM off.
    fn ask_kernel_to_power_off(&mut self, console: &Tail, within: Duration) -> Result<(), String> {
        let input = self
            .console_input
            .as_mut()
            .ok_or("the VM's console takes no input")?;
        let mut write = |keys: &[u8]| {
            input
                .write_all(keys)
                .and_then(|()| input.flush())
                .map_err(|why| format!("writing to the VM's console failed: {why}"))
        };
        write(READ_ONLY_SEQUENCE)?;
        if !console.wait_for(READ_ONLY_SAID, within.min(READ_ONLY_WAIT)) {
            eprintln!(
                "lifecycle: the guest's kernel did not say its file systems are read only; it \
                 is powered off all the same"
            );
        }
        write(POWER_OFF)
    }
}

/// Starts and stops one user's Android VM.
pub struct LinuxVmLauncher {
    account: Account,
    name: String,
    guest_cid: u32,
    crosvm: PathBuf,
    sandbox: bool,
    arch: GuestArch,
    processors: u32,
    page_reporting_order: u8,
    data_disk: PathBuf,
    pstore_disk: Option<PathBuf>,
    /// The user's add-on disk, which each start readies and attaches while it holds add-ons.
    addon_disk: Option<PathBuf>,
    /// zram's backing disk, which each start makes new and attaches.
    zram_disk: Option<PathBuf>,
    /// The user's folder for this VM's sockets and each boot's initrd.
    run_dir: PathBuf,
    console_log: PathBuf,
    plan: PlanSource,
    bootconfig: Option<BootconfigSource>,
    boot_properties: Option<BootProperties>,
    prerequisite: Option<Prerequisite>,
    networking: Option<Networking>,
    /// Whether the VM may grow.
    grow: bool,
    /// Whether this start gives the VM room to grow: `grow`, until a start fails for it. The
    /// next start tries again.
    grow_this_start: bool,
    vm: Option<RunningVm>,
    /// The guest's console.
    tail: Tail,
    /// crosvm's own messages.
    vmm_tail: Tail,
    signs: Arc<Mutex<BootSigns>>,
    /// What the last finished boot's console says, for a start that failed.
    report: Option<String>,
    /// The service's maker of direct-mapped system disks, while the host's direct-mapped mode
    /// is on: each boot maps the read-only disks as virtio-pmem where it can.
    direct_mapped: Option<Arc<DirectMappedImages>>,
    /// Checks each boot's image before it boots, as a bootloader does (see
    /// `dsa_host_core::verified_boot`).
    verifier: Arc<dsa_host_core::verified_boot::Verifier>,
    /// The host's problem with the direct-mapped copy of the system disk that this start left
    /// out, booting the image's own disk instead, for the status (`GuestLauncher::left_out`).
    copy_left_out: Option<String>,
    /// The size in MiB of the memory shared for print documents; `None` for the default, 0 for
    /// none.
    print_shared_memory_mb: Option<u64>,
    /// Whether this start maps the memory for print documents: on, until crosvm refused to start
    /// with it. The next start tries again.
    print_this_start: bool,
    /// This boot's memory for print documents, as the service maps it, and where the VM sees it.
    print_region: Option<(
        Arc<dsa_host_unix::shared_region::SharedFileRegion>,
        dsa_protocol::control::GuestSharedMemory,
    )>,
}

/// What a launcher is made from: who it is for and where their files are.
pub struct LauncherSetup {
    pub account: Account,
    pub name: String,
    pub guest_cid: u32,
    /// The crosvm program.
    pub crosvm: PathBuf,
    /// Whether crosvm runs each device in its sandbox.
    pub sandbox: bool,
    pub processors: u32,
    pub page_reporting_order: u8,
    pub data_disk: PathBuf,
    pub pstore_disk: Option<PathBuf>,
    /// The user's add-on disk (raw), attached read only while it holds add-ons.
    pub addon_disk: Option<PathBuf>,
    /// The disk the guest's zram writes its coldest pages to (raw, sparse), made new at each
    /// start.
    pub zram_disk: Option<PathBuf>,
    pub run_dir: PathBuf,
    pub console_log: PathBuf,
    pub grow_memory: bool,
    /// The size in MiB of the memory the VM shares for print documents (`None` for the default,
    /// 0 for none).
    pub print_shared_memory_mb: Option<u64>,
}

impl LinuxVmLauncher {
    pub fn new(setup: LauncherSetup, plan: PlanSource) -> LinuxVmLauncher {
        LinuxVmLauncher {
            account: setup.account,
            name: setup.name,
            guest_cid: setup.guest_cid,
            crosvm: setup.crosvm,
            sandbox: setup.sandbox,
            arch: GuestArch::HOST,
            processors: setup.processors,
            page_reporting_order: setup.page_reporting_order,
            data_disk: setup.data_disk,
            pstore_disk: setup.pstore_disk,
            addon_disk: setup.addon_disk,
            zram_disk: setup.zram_disk,
            run_dir: setup.run_dir,
            console_log: setup.console_log,
            plan,
            bootconfig: None,
            boot_properties: None,
            prerequisite: None,
            networking: None,
            grow: setup.grow_memory,
            grow_this_start: setup.grow_memory,
            vm: None,
            tail: Tail::default(),
            vmm_tail: Tail::default(),
            signs: Arc::default(),
            report: None,
            direct_mapped: None,
            verifier: Arc::new(dsa_host_core::verified_boot::Verifier::built_in(None)),
            copy_left_out: None,
            print_shared_memory_mb: setup.print_shared_memory_mb,
            print_this_start: true,
            print_region: None,
        }
    }

    /// Maps the read-only disks (the uncompressed copy of the system disk `images` makes, and
    /// the add-on disk while there is one) as virtio-pmem at each boot whose image describes
    /// the direct-mapped mode, so the guest maps their files instead of caching them
    /// (`dsa_host_core::direct_mapped`). Without it, every boot attaches them as virtio-blk
    /// disks.
    pub fn with_direct_mapped(
        mut self,
        images: Option<Arc<DirectMappedImages>>,
    ) -> LinuxVmLauncher {
        self.direct_mapped = images;
        self
    }

    /// How this boot maps its read-only disks, when the direct-mapped mode is on and the image
    /// `files` names can: the image's support for it, and whether the add-on disk at
    /// `addon_disk` is in the layout the mode maps (it is written again in it if not).
    fn direct_mapped_disks(
        &self,
        files: &ImageFiles,
        addon_disk: Option<&Path>,
    ) -> Option<crate::crosvm::DirectMapped> {
        let images = self.direct_mapped.as_ref()?;
        let why = |why: &str| {
            eprintln!(
                "{}: {why}; Android starts with its disks on virtio-blk this time",
                self.name
            )
        };
        if files.system_disk.is_none() {
            why("the image has no separate system disk to map");
            return None;
        }
        let Some(dir) = files.initrd.as_deref().and_then(Path::parent) else {
            why("the image's folder cannot be named");
            return None;
        };
        let Some(version) = dsa_host_core::direct_mapped_disk::worker::image_version(dir) else {
            why("the image's version cannot be named");
            return None;
        };
        // The copy of the system disk, made and checked in the background; until then the
        // boot starts with the image's own disk, verified by dm-verity.
        let (ready, support) = match images.boot_disk(&version, dir) {
            Ok(found) => found,
            Err(reason) => {
                why(&reason);
                return None;
            }
        };
        let addons = addon_disk.is_some_and(|path| {
            let disk = dsa_host_core::addon_disk::AddonDisk::new(
                path,
                dsa_host_core::addon_disk::Format::Raw,
            );
            if let Err(e) = disk.bring_to_mappable_layout() {
                eprintln!(
                    "{}: direct-mapped: {e}; the add-on disk stays on virtio-blk",
                    self.name
                );
            }
            disk.is_mappable()
        });
        Some(crate::crosvm::DirectMapped {
            support,
            addons,
            system_disk: ready.path,
        })
    }

    /// Gives each boot a network adapter: on the LAN while `advanced` says so, else NAT. The
    /// network's state goes to `status` while the VM runs.
    pub fn with_networking(
        mut self,
        advanced: AdvancedNetworking,
        status: SharedNetworkStatus,
    ) -> LinuxVmLauncher {
        self.networking = Some(Networking {
            advanced,
            network: VmNetwork::default(),
            status,
        });
        self
    }

    pub fn with_bootconfig(mut self, source: BootconfigSource) -> LinuxVmLauncher {
        self.bootconfig = Some(source);
        self
    }

    /// Checks every boot with `verifier`, which keeps its hashes where the service says. Without
    /// it, the boot is checked with the key built into this host and nothing is kept between
    /// runs of the service.
    pub fn with_verified_boot(
        mut self,
        verifier: Arc<dsa_host_core::verified_boot::Verifier>,
    ) -> LinuxVmLauncher {
        self.verifier = verifier;
        self
    }

    /// Checks the image of the boot `files` describe (with the copy of the system disk
    /// `mapped` attaches instead, in the direct-mapped mode) before anything boots it.
    fn verify(
        &self,
        files: &ImageFiles,
        mapped: Option<&crate::crosvm::DirectMapped>,
    ) -> Result<dsa_host_core::verified_boot::CheckedBoot, String> {
        use dsa_host_core::verified_boot::{BootImage, MappedCopy};
        let system = files
            .system_disk
            .clone()
            .unwrap_or_else(|| self.data_disk.clone());
        let image_dir = files
            .initrd
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let image = BootImage {
            image_dir: &image_dir,
            kernel: &files.kernel,
            initrd: files.initrd.as_deref(),
            system_disk: &system,
            mapped_copy: mapped.map(|mapped| MappedCopy {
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
            let dir = files
                .initrd
                .as_deref()
                .and_then(Path::parent)
                .ok_or_else(|| "the image's folder cannot be named".to_string())?;
            let version = dsa_host_core::direct_mapped_disk::worker::image_version(dir)
                .ok_or_else(|| "the image's version cannot be named".to_string())?;
            images.remake(&version, dir)
        };
        match self.verifier.verify_remaking(&image, &remake) {
            Ok(checked) => {
                eprintln!("{}: {}", self.name, checked.verified().describe());
                Ok(checked)
            }
            Err(why) => {
                eprintln!("{}: {why}", self.name);
                Err(why)
            }
        }
    }

    pub fn with_boot_properties(mut self, properties: BootProperties) -> LinuxVmLauncher {
        self.boot_properties = Some(properties);
        self
    }

    pub fn with_prerequisite(mut self, prerequisite: Prerequisite) -> LinuxVmLauncher {
        self.prerequisite = Some(prerequisite);
        self
    }

    /// Reads the signs of a late boot from `signs` as well, which whoever reads Android's log
    /// while it boots fills in. Each boot starts it afresh.
    pub fn with_signs(mut self, signs: Arc<Mutex<BootSigns>>) -> LinuxVmLauncher {
        self.signs = signs;
        self
    }

    /// The initrd of one boot: the image's, the boot's properties, then the bootconfig with the
    /// secret.
    fn boot_initrd(
        &mut self,
        files: &ImageFiles,
        secret: &BootSecret,
        mapped: Option<&crate::crosvm::DirectMapped>,
        zram_disk: bool,
        verified: &dsa_host_core::verified_boot::VerifiedBoot,
    ) -> Result<TransientFile, String> {
        // The initrd is the image's: one that is missing is the image's failure, not the host's.
        let source = files
            .initrd
            .as_ref()
            .ok_or_else(dsa_host_core::start_failure::no_initrd)?;
        let mut image = dsa_host_core::start_failure::read_image_initrd(source)?;
        if let Some(properties) = self.boot_properties.as_mut().and_then(|p| p(files)) {
            image = append_overlay(&image, &ramdisk_overlay(&properties));
        }
        let mut more = self
            .bootconfig
            .as_mut()
            .map(|b| b(files))
            .unwrap_or_default();
        // In the direct-mapped mode the add-on images come from their own partitions on the
        // persistent memory, while the add-on disk is mapped.
        match mapped {
            Some(mapped) if mapped.addons => {
                more = dsa_host_core::addon_disk::direct_mapped_bootconfig(&more)
            }
            Some(_) => more.push_str(dsa_host_core::addon_disk::DIRECT_MAPPED_BOOTCONFIG),
            None => {}
        }
        if zram_disk {
            more.push_str(dsa_host_core::disk::zram_backing::BOOTCONFIG_ON);
        }
        {
            let name = &self.name;
            more.push_str(
                &verified.bootconfig_for_data(&self.data_disk, &|line| eprintln!("{name}: {line}")),
            );
        }
        let text = format!("{}{more}", bootconfig_entry(secret));
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = self.run_dir.join(format!("boot-{unique}.initrd"));
        self.account
            .write_private(&path, &bootconfig::append(&image, &text))?;
        Ok(TransientFile(path))
    }

    /// What the guest's console and crosvm last showed, saying the console `did` it.
    fn console_report(&self, did: &str) -> Option<String> {
        let tail = self.tail.text();
        let vmm = self.vmm_tail.text();
        let mut report = String::new();
        if !tail.trim().is_empty() {
            report.push_str(&format!("The Android VM's console {did}:\n{tail}\n"));
        }
        if !vmm.trim().is_empty() {
            report.push_str(&format!("crosvm said:\n{vmm}\n"));
        }
        (!report.is_empty()).then(|| {
            format!(
                "{report}The whole boot is in {}.",
                self.console_log.display()
            )
        })
    }

    fn finish(&mut self, mut vm: RunningVm) {
        let _ = vm.child.wait();
        drop(vm.console_input.take());
        for reader in vm.readers.drain(..) {
            let _ = reader.join();
        }
        let _ = std::fs::remove_file(vm.control.socket());
        running_vms()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.guest_cid);
        if let Some(networking) = &mut self.networking {
            networking.network.detach();
            *networking.status.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        // The VM no longer maps it; the file goes once the session and the window manager let
        // their views go too.
        self.print_region = None;
        self.report = self.console_report("ended with");
    }

    /// Makes this boot's memory for print documents, owned by the user, and says where the VM
    /// maps it. `None`, with the reason in the log, when it cannot be made or placed: every
    /// document then goes through the control channel.
    fn make_print_region(&mut self, memory_max_mb: u32) -> Option<crate::crosvm::FileMapping> {
        use dsa_host_unix::shared_region::{region_len, RegionPlace, SharedFileRegion};
        self.print_region = None;
        if !self.print_this_start {
            return None;
        }
        let length = region_len(self.print_shared_memory_mb)?;
        let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let Some(bits) = crate::crosvm::guest_phys_bits(self.arch, &cpuinfo) else {
            eprintln!(
                "{}: printed documents go through the control channel: the CPU's address size is \
                 unknown",
                self.name
            );
            return None;
        };
        let Some(address) =
            crate::crosvm::print_region_address(bits, length, u64::from(memory_max_mb))
        else {
            eprintln!(
                "{}: printed documents go through the control channel: a {bits}-bit address space \
                 has no room for their memory above the VM's",
                self.name
            );
            return None;
        };
        let place = RegionPlace::print_documents(self.account.uid);
        let RegionPlace::File(path) = place.clone() else {
            return None;
        };
        match SharedFileRegion::create(
            &place,
            self.account.uid,
            length,
            dsa_host_core::print_region::write_header,
        ) {
            Ok(region) => {
                self.print_region = Some((
                    std::sync::Arc::new(region),
                    dsa_protocol::control::GuestSharedMemory {
                        name: dsa_host_core::print_region::REGION_NAME.into(),
                        guest_physical_address: address,
                        length,
                    },
                ));
                Some(crate::crosvm::FileMapping {
                    path,
                    address,
                    length,
                })
            }
            Err(why) => {
                eprintln!(
                    "{}: {}",
                    self.name,
                    dsa_host_unix::shared_region::not_made(&why)
                );
                None
            }
        }
    }

    fn start_vm(&mut self, secret: &BootSecret) -> Result<(), String> {
        // A start that fails before crosvm runs has no console of its own; the last boot's
        // must not make it look as if the guest ran.
        self.tail = Tail::default();
        let plan = (self.plan)()?;
        self.account.make_dir(&self.run_dir)?;
        if let Some(logs) = self.console_log.parent() {
            self.account.make_dir(logs)?;
        }
        if let Some(pstore) = &self.pstore_disk {
            dsa_host_core::disk::pstore::ensure_raw(pstore)?;
            self.account.own(pstore)?;
        }
        // The add-on disk this start attaches: a change the user made while Android ran takes
        // the place of the disk before now, and a disk without add-ons is not attached. crosvm
        // opens it as the user.
        let addon_disk = match &self.addon_disk {
            Some(path) => {
                let disk = dsa_host_core::addon_disk::AddonDisk::new(
                    path,
                    dsa_host_core::addon_disk::Format::Raw,
                );
                if disk.prepare_for_boot().is_empty() {
                    None
                } else {
                    self.account.own(path)?;
                    Some(path.clone())
                }
            }
            None => None,
        };
        let mut direct_mapped = self.direct_mapped_disks(&plan.files, addon_disk.as_deref());
        if direct_mapped.is_some() {
            // A disk written again in the mode's layout is a new file, which crosvm opens as
            // the user.
            if let Some(path) = &addon_disk {
                self.account.own(path)?;
            }
        }
        // zram's backing disk, made new for this boot and sized from the memory it starts with.
        // Android starts without it when it cannot be made: zram then keeps all it holds.
        let zram_disk = match &self.zram_disk {
            Some(path) => {
                use dsa_host_core::disk::zram_backing::{make_for_boot, Format};
                match make_for_boot(path, Format::Raw, plan.memory_mb)
                    .and_then(|line| self.account.own(path).map(|()| line))
                {
                    Ok(line) => {
                        eprintln!("{}: {line}", self.name);
                        Some(path.clone())
                    }
                    Err(why) => {
                        eprintln!(
                            "{}: {why}; Android starts without it, so what stays cold in zram \
                             stays in memory",
                            self.name
                        );
                        None
                    }
                }
            }
            None => None,
        };
        // The host is the guest's bootloader: an image that fails its check is not booted.
        let verified = match self.verify(&plan.files, direct_mapped.as_ref())? {
            dsa_host_core::verified_boot::CheckedBoot::AsGiven(verified) => verified,
            // The direct-mapped copy does not pass and could not be made sound again, while the
            // image's own disk has just passed: this start goes on from that disk, outside the
            // direct-mapped mode, rather than stopping on a file of the host's. The copy is
            // given up until the service restarts, and the status says so while Android runs.
            dsa_host_core::verified_boot::CheckedBoot::OwnDisk {
                verified,
                copy_problem,
            } => {
                direct_mapped = None;
                let dir = plan.files.initrd.as_deref().and_then(Path::parent);
                let version =
                    dir.and_then(dsa_host_core::direct_mapped_disk::worker::image_version);
                match (&self.direct_mapped, version) {
                    (Some(images), Some(version)) => images.give_up(&version, &copy_problem),
                    _ => eprintln!("{}: direct-mapped: {copy_problem}", self.name),
                }
                self.copy_left_out = Some(copy_problem);
                verified
            }
        };
        let initrd = self.boot_initrd(
            &plan.files,
            secret,
            direct_mapped.as_ref(),
            zram_disk.is_some(),
            &verified,
        )?;
        let (backend, mac, tap) = match &mut self.networking {
            Some(networking) => {
                let advanced = (networking.advanced)();
                let choice = networking
                    .network
                    .attach(advanced, &self.account, &self.run_dir)?;
                *networking.status.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(choice.status.clone());
                (choice.backend, choice.mac_address, choice.tap)
            }
            None => (NetworkBackend::None, None, None),
        };
        let control_socket = self.run_dir.join("crosvm.sock");
        let _ = std::fs::remove_file(&control_socket);
        let sandbox_root = if self.sandbox {
            // An empty folder the sandbox makes each device's root.
            let root = self.run_dir.join("sandbox");
            self.account.make_dir(&root)?;
            Some(root)
        } else {
            None
        };
        let memory_max_mb = if self.grow_this_start {
            plan.memory_max_mb
        } else {
            None
        };
        let config = VmConfig {
            name: self.name.clone(),
            arch: self.arch,
            kernel: plan.files.kernel.clone(),
            initrd: initrd.0.clone(),
            kernel_cmdline: dsa_host_core::verified_boot::strip_cmdline(&plan.files.kernel_cmdline),
            memory_mb: plan.memory_mb,
            memory_max_mb,
            processors: self.processors,
            system_image: plan.files.system_disk.clone(),
            data_disk: self.data_disk.clone(),
            pstore_disk: self.pstore_disk.clone(),
            addon_disk,
            zram_disk,
            guest_cid: self.guest_cid,
            page_reporting_order: self.page_reporting_order,
            control_socket: control_socket.clone(),
            sandbox_root,
            network: backend,
            mac_address: mac.unwrap_or_else(|| crate::crosvm::mac_address(self.account.uid)),
            direct_mapped,
            print_region: self.make_print_region(memory_max_mb.unwrap_or(plan.memory_mb)),
        };
        let args = config.crosvm_args().map_err(|e| e.to_string())?;
        let mut command = Command::new(&self.crosvm);
        command
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let before: Option<BeforeExec> = tap
            .as_ref()
            .map(|tap| Box::new(place_tap(tap)) as BeforeExec);
        self.account.run_as(&mut command, before);
        self.tail = Tail::default();
        self.vmm_tail = Tail::default();
        *self.signs.lock().unwrap_or_else(|e| e.into_inner()) = BootSigns::default();
        self.report = None;
        let mut child = command.spawn().map_err(|e| {
            format!(
                "could not start {} for the Android VM: {e}",
                self.crosvm.display()
            )
        })?;
        // The child has its own copy of the tap.
        drop(tap);
        running_vms()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.guest_cid, child.id());
        let started = SystemTime::now();
        let header = boot_header(
            started,
            plan.image_version.as_deref(),
            &config.full_kernel_cmdline(),
        );
        let mut readers = Vec::new();
        if let Some(out) = child.stdout.take() {
            readers.extend(
                capture(
                    out,
                    Some(self.console_log.clone()),
                    Some(header),
                    self.tail.clone(),
                    Arc::clone(&self.signs),
                )
                .ok(),
            );
        }
        if let Some(err) = child.stderr.take() {
            readers.extend(
                capture(
                    err,
                    Some(self.console_log.clone()),
                    None,
                    self.vmm_tail.clone(),
                    Arc::clone(&self.signs),
                )
                .ok(),
            );
        }
        let console_input = child.stdin.take();
        let mut vm = RunningVm {
            child,
            console_input,
            control: Control::new(self.crosvm.clone(), control_socket.clone()),
            readers,
            memory: match config.memory_layout() {
                (base, Some(region)) => {
                    Some((u64::from(base), u64::from(base) + u64::from(region)))
                }
                (_, None) => None,
            },
        };
        // crosvm has loaded the kernel and the initrd once the guest kernel prints, and it
        // serves its control socket by then.
        let deadline = Instant::now() + START_WAIT;
        let started = loop {
            if control_socket.exists() && !self.tail.text().is_empty() {
                break Ok(());
            }
            if vm.exited() {
                break Err("crosvm exited while it started the Android VM".to_string());
            }
            if Instant::now() >= deadline {
                break Err(format!(
                    "the Android VM did not start within {} s: crosvm opened no control \
                     socket, or the guest kernel printed nothing",
                    START_WAIT.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        drop(initrd);
        match started {
            Ok(()) => {
                self.vm = Some(vm);
                Ok(())
            }
            Err(why) => {
                let _ = vm.child.kill();
                self.finish(vm);
                Err(why)
            }
        }
    }
}

impl GuestLauncher for LinuxVmLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        if let Some(mut vm) = self.vm.take() {
            // A VM left from an earlier start goes first; it has no secret this session knows.
            let _ = vm.child.kill();
            self.finish(vm);
        }
        self.grow_this_start = self.grow;
        self.print_this_start = true;
        self.copy_left_out = None;
        let mut started = self.start_vm(secret);
        if started.is_err() && self.grow_this_start && self.vmm_tail.contains("guest memory") {
            // A host that cannot map the VM's virtio-mem region: it keeps its starting size.
            self.memory_growth_failed("crosvm could not make the VM's hot-pluggable memory");
            started = self.start_vm(secret);
        }
        if let (Err(why), true) = (&started, self.print_region.is_some()) {
            // A crosvm or KVM that refuses the file mapping where it was placed: Android starts
            // without it, and printed documents go through the control channel.
            eprintln!(
                "{}: Android did not start with the memory shared for printed documents ({why}); \
                 it starts without it",
                self.name
            );
            self.print_this_start = false;
            self.print_region = None;
            started = self.start_vm(secret);
        }
        if started.is_err() {
            if let Some(networking) = &mut self.networking {
                networking.network.detach();
                *networking.status.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        started
    }

    fn can_power_off(&self) -> bool {
        self.vm.is_some()
    }

    fn ask_power_off(&mut self, within: Duration) -> Result<(), String> {
        let vm = self.vm.as_mut().ok_or("no VM runs")?;
        vm.ask_kernel_to_power_off(&self.tail, within)
    }

    fn stop(&mut self, _timeout: Duration) -> Result<(), String> {
        let Some(mut vm) = self.vm.take() else {
            if let Some(networking) = &mut self.networking {
                networking.network.detach();
            }
            return Ok(());
        };
        if !vm.exited() {
            let _ = vm.control.send(Request::Stop);
            if !vm.wait_exit(QUIT_GRACE) {
                let _ = vm.child.kill();
                if !vm.wait_exit(QUIT_GRACE) {
                    let pid = vm.child.id();
                    self.vm = Some(vm);
                    return Err(format!(
                        "the Android VM (crosvm, process {pid}) did not exit within {} s of \
                         being killed",
                        QUIT_GRACE.as_secs()
                    ));
                }
            }
        }
        self.finish(vm);
        dsa_host_core::disk::left_clean::log_raw_image(self.data_disk.clone());
        Ok(())
    }

    fn exited(&mut self) -> Option<String> {
        let vm = self.vm.as_mut()?;
        let status = vm.child.try_wait().ok().flatten()?;
        Some(format!("the Android VM exited by itself (crosvm {status})"))
    }

    /// A thread waits for crosvm to end with `waitid` and `WNOWAIT`, which leaves the child
    /// to be reaped by [`GuestLauncher::exited`] and [`GuestLauncher::stop`] as before.
    fn notify_exit(&mut self, exit: GuestExit) -> bool {
        let Some(vm) = self.vm.as_ref() else {
            return false;
        };
        let pid = vm.child.id() as libc::id_t;
        let spawned = std::thread::Builder::new()
            .name("dsa-vm-exit".into())
            .spawn(move || loop {
                // SAFETY: a zeroed siginfo_t is a valid buffer for waitid to fill.
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                // SAFETY: waits on our own child without reaping it.
                let waited = unsafe {
                    libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT)
                };
                if waited == 0 {
                    exit.ended();
                    return;
                }
                if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    // Already reaped: the launcher stopped it, and the session knows.
                    return;
                }
            });
        spawned.is_ok()
    }

    /// The guest ran once its kernel printed on the console. A start that failed before that
    /// (crosvm could not be spawned, or exited or hung before the kernel printed) and a VM
    /// that ended during boot without a line from the guest failed on the host. So did a boot
    /// whose crosvm was ended by a signal, whatever the guest printed: crosvm exits with a
    /// status of its own when the guest powers off, resets or crashes, so a signal means the
    /// process that runs the VM crashed or was killed, which says nothing about the image.
    fn failure_side(&mut self) -> FailureSide {
        use std::os::unix::process::ExitStatusExt;
        let killed = self.vm.as_mut().is_some_and(|vm| {
            vm.child
                .try_wait()
                .ok()
                .flatten()
                .is_some_and(|status| status.signal().is_some())
        });
        FailureSide::from_ended_vm(killed, Some(!self.tail.text().is_empty()))
    }

    /// Linux runs the VM on KVM, whose absence the prerequisite check names before a start
    /// (`/dev/kvm`); the firmware's switch, a hypervisor feature and a boot setting are
    /// Windows' words, so nothing of them is read here and the surfaces name all three causes.
    fn host_virtualization(&mut self) -> dsa_host_core::host_virtualization::HostVirtualization {
        eprintln!(
            "uid:{}: virtualization: not read on Linux (KVM is checked before each start as \
             /dev/kvm); the user is told every cause",
            self.account.uid
        );
        dsa_host_core::host_virtualization::HostVirtualization::unknown()
    }

    fn diagnostics(&mut self) -> Option<String> {
        self.report
            .clone()
            .or_else(|| self.console_report("last showed"))
    }

    fn shared_memory(&self) -> Vec<dsa_protocol::control::GuestSharedMemory> {
        self.print_region
            .iter()
            .map(|(_, told)| told.clone())
            .collect()
    }

    fn print_region(&self) -> Option<Arc<dyn dsa_host_core::video_slots::SharedRegion>> {
        let (region, _) = self.print_region.as_ref()?;
        Some(Arc::clone(region) as Arc<dyn dsa_host_core::video_slots::SharedRegion>)
    }

    fn vm_id(&self) -> Option<String> {
        self.vm.as_ref().map(|_| self.guest_cid.to_string())
    }

    /// The direct-mapped copy of the system disk this start left out, booting the image's own
    /// disk instead, and why.
    fn left_out(&self) -> Option<String> {
        self.copy_left_out.clone()
    }

    fn prerequisite(&mut self) -> Option<String> {
        for (device, what) in [
            ("/dev/kvm", "KVM, which runs the Android VM: turn virtualization on in the computer's firmware settings and load the kvm module"),
            ("/dev/vhost-vsock", "vhost-vsock, which connects the Android VM to DSA: load the vhost_vsock module"),
        ] {
            if !Path::new(device).exists() {
                return Some(format!("{device} is missing. DSA needs {what}."));
            }
        }
        if !self.crosvm.is_absolute() || !self.crosvm.exists() {
            return Some(format!(
                "{} is missing. DSA runs Android with the crosvm its package installs: \
                 reinstall DSA (the desktop-subsystem-for-android package).",
                self.crosvm.display()
            ));
        }
        self.prerequisite.as_mut().and_then(|check| check())
    }

    /// Nothing but the window manager can go missing while the VM runs, and the session hears
    /// its comings and goings from the window manager itself. crosvm holds `/dev/kvm` and
    /// `/dev/vhost-vsock` open, so neither the nodes nor their modules can go while it runs
    /// (a module in use cannot be unloaded), and the crosvm program is read only at a start,
    /// which is asked about before it begins.
    fn notify_prerequisite(&mut self, change: PrerequisiteChange) -> bool {
        let _ = change;
        true
    }

    fn keeps_window_manager(&self) -> bool {
        self.prerequisite.is_some()
    }

    fn explain_stall(&mut self, stall: GuestStall) -> Option<String> {
        let signs = self.signs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Some(match stall {
            GuestStall::BootUnfinished => {
                explain_unfinished_boot(&signs, &self.console_log, &BOOT_WORDS)
            }
            GuestStall::AgentUnreachable => explain_unreachable_agent(
                &signs,
                &self.console_log,
                Some(&self.data_disk),
                &BOOT_WORDS,
            ),
        })
    }

    fn agent_refused_for_keys(&mut self) -> bool {
        self.signs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .agent_refused_for_keys()
    }

    /// Pauses the whole VM. Its memory stays with crosvm, where Linux can reclaim and swap it
    /// like any process's, and nothing in the guest runs until the thaw.
    fn freeze(&mut self) -> Result<(), String> {
        let vm = self.vm.as_ref().ok_or("the Android VM is not running")?;
        vm.control
            .send(Request::Suspend)
            .map_err(|e| format!("the Android VM could not be paused: {e}"))
    }

    fn thaw(&mut self) -> Result<(), String> {
        let Some(vm) = self.vm.as_ref() else {
            return Ok(());
        };
        vm.control
            .send(Request::Resume)
            .map_err(|e| format!("the Android VM could not be resumed: {e}"))
    }

    fn memory_range_mb(&self) -> Option<(u64, u64)> {
        self.vm.as_ref()?.memory
    }

    /// Asks the guest to plug in memory up to `mb` MiB, or to unplug back down to it: the
    /// virtio-mem requested size is what `mb` adds to the memory the VM booted with. The guest
    /// plugs or unplugs blocks to reach it, and crosvm frees each unplugged block at once.
    fn set_memory_mb(&mut self, mb: u64) -> Result<(), String> {
        let vm = self.vm.as_mut().ok_or("the Android VM is not running")?;
        let (base, max) = vm
            .memory
            .ok_or("the Android VM keeps the size it started with")?;
        let mb = mb.clamp(base, max);
        vm.control
            .send(Request::VirtioMem {
                bytes: virtio_mem_bytes(base, mb),
            })
            .map_err(|e| format!("the Android VM's memory could not be set to {mb} MiB: {e}"))
    }

    fn memory_growth_failed(&mut self, why: &str) {
        // The guest keeps the memory it has, and this start retries without growth if it has
        // not come up. The next start tries to grow again.
        self.grow_this_start = false;
        eprintln!(
            "uid:{}: {}",
            self.account.uid,
            growth_failed_line(
                why,
                self.vm
                    .as_ref()
                    .and_then(|vm| vm.memory)
                    .map(|(start, _)| start)
            )
        );
    }
}
