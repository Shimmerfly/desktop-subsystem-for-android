//! The Android VM as the session's guest launcher on macOS.
//!
//! Each start makes a new VM from the configuration source, as the Windows host makes a new
//! compute system: the image may have changed since the last boot. The boot's secret reaches
//! the guest as a bootconfig appended to a copy of the image's initrd (with the user's device
//! identity, when they changed it, as a property file before it). The copy is readable only
//! by the user, and is deleted once the VM has started and read it.
//!
//! The session stops Android over the control channel; stopping ends a VM that still runs after
//! that outright. Memory grows and shrinks through the balloon; freezing pauses the VM.
//!
//! The guest's kernel runs with `panic=-1`, and the Virtualization framework resets a VM
//! that reboots in place: the VM never ends, so the session would see only its control
//! channel close while an orphaned boot ran on with no host. The launcher reads the console
//! as it grows ([`ConsoleWatch`]); a kernel panic or a new boot on it counts as the guest
//! ending, and the VM is stopped at once.
//!
//! The session hears of both at once and asks for neither ([`GuestLauncher::notify_exit`]):
//! the VM's delegate tells it when the VM stops, and a kqueue watch on the console log
//! (`EVFILT_VNODE`) wakes a thread each time the guest writes to it, which reads what was
//! written and tells the session when that shows a panic or a new boot.

use dsa_host_core::guest_crash::{ConsoleEvent, ConsoleWatch};
use dsa_host_core::session::GuestExit;
use dsa_host_core::start_failure::FailureSide;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_host_core::boot_signs::{
    explain_unfinished_boot, explain_unreachable_agent, BootSigns, BootWords,
};
use dsa_host_core::bootconfig;
use dsa_host_core::device_identity::{append_overlay, ramdisk_overlay};
use dsa_host_core::memory::growth_failed_line;
use dsa_host_core::session::{GuestLauncher, GuestStall, PrerequisiteChange};
use dsa_protocol::auth::{bootconfig_entry, BootSecret};

use crate::host_memory::{vm_processes, VmProcess};
use crate::vm_config::MacVmConfig;
use crate::vz::{PortChannels, VirtualMachine};

/// What one boot is made of.
pub struct BootPlan {
    /// The VM, with the image's own initrd; the launcher swaps in the boot's copy.
    pub vm: MacVmConfig,
    /// Android's ramdisk properties for this boot (the user's device identity), if any.
    pub properties: Option<String>,
    /// More bootconfig lines (`key = "value"`), beside the secret.
    pub bootconfig: String,
}

/// Supplies each boot's plan.
pub type PlanSource = Box<dyn FnMut() -> Result<BootPlan, String> + Send>;

/// Says what the VM cannot run without and is missing now.
pub type Prerequisite = Box<dyn FnMut() -> Option<String> + Send>;

/// The running VM, shared with what dials the guest's ports.
#[derive(Clone, Default)]
pub struct VmSlot(Arc<Mutex<Option<Arc<VirtualMachine>>>>);

impl VmSlot {
    pub fn get(&self) -> Option<Arc<VirtualMachine>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn set(&self, vm: Option<Arc<VirtualMachine>>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = vm;
    }
    /// Connects to the guest's vsock port `port`.
    pub fn connect(&self, port: u32, timeout: Duration) -> std::io::Result<std::os::fd::OwnedFd> {
        match self.get() {
            Some(vm) => vm.connect(port, timeout),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "Android is not running",
            )),
        }
    }
}

/// A file removed when this is dropped.
struct TransientFile(PathBuf);

impl Drop for TransientFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What this host tells the user about a late boot that no other host would.
const BOOT_WORDS: BootWords<'static> = BootWords {
    renderer_note:
        "The renderer (dsa-gfx) is started by DSA's window manager (dsa-wm), which must \
                    run in your login session; its log is in DSA's logs folder.",
    start_over: "run `dsa stop` and move",
};

/// How many lines of the console a failed start reports.
const CONSOLE_LINES: usize = 30;

pub struct MacVmLauncher {
    source: PlanSource,
    channels: Arc<PortChannels>,
    slot: VmSlot,
    boot_dir: PathBuf,
    console_log: Option<PathBuf>,
    /// What Android's log showed while it booted, which whoever reads that log fills in. Each
    /// boot starts it afresh.
    log_signs: Arc<Mutex<BootSigns>>,
    /// The writable disk of the last boot, which is Android's data.
    data_disk: Option<PathBuf>,
    prerequisite: Option<Prerequisite>,
    /// The memory the running VM started with and may grow to, in MiB.
    memory: Option<(u64, u64)>,
    boots: u64,
    /// The framework's process that runs the VM, for the memory report.
    process: VmProcess,
    /// What this boot's console has shown of a kernel crash or a reset in place, shared with
    /// the thread that follows the console.
    console: Arc<Mutex<Console>>,
    /// The thread that follows this boot's console, while the session listens.
    console_follow: Option<ConsoleFollow>,
    /// The VM that reset in place has been stopped.
    restart_stopped: bool,
    /// The size in MiB of the memory shared for print documents; `None` for the default, 0 for
    /// none.
    print_shared_memory_mb: Option<u64>,
    /// This boot's memory for print documents, as the service maps it.
    print_region: Option<Arc<dsa_host_unix::shared_region::SharedFileRegion>>,
}

/// This boot's console as far as it has been read.
#[derive(Default)]
struct Console {
    watch: ConsoleWatch,
    /// How much of the console the watch has read, in bytes.
    read: u64,
}

impl Console {
    /// Reads what `log` gained since the last look into the watch, and returns what it showed
    /// of a crash, the first time.
    fn read(&mut self, log: &Path) -> Option<ConsoleEvent> {
        let mut file = std::fs::File::open(log).ok()?;
        file.seek(SeekFrom::Start(self.read)).ok()?;
        let mut bytes = Vec::new();
        // At most a few MiB a look, so a flood of output never holds the session up; the rest
        // is read at the next write or look.
        file.take(4 << 20).read_to_end(&mut bytes).ok()?;
        // A multi-byte character cut at the end is read whole next time.
        let whole = match std::str::from_utf8(&bytes) {
            Ok(_) => bytes.len(),
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => bytes.len(),
        };
        self.read += whole as u64;
        self.watch.feed(&String::from_utf8_lossy(&bytes[..whole]))
    }
}

/// The identifier of the user event that ends a [`ConsoleFollow`].
const FOLLOW_END: usize = 1;

/// A thread that sleeps in `kevent` until the guest writes to the console log, reads what it
/// wrote, and tells the session when that shows a panic or a new boot. Dropping it ends the
/// thread at once, through a user event on the same kqueue.
struct ConsoleFollow {
    kq: libc::c_int,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn kevent_change(ident: usize, filter: i16, flags: u16, fflags: u32) -> libc::kevent {
    libc::kevent {
        ident,
        filter,
        flags,
        fflags,
        data: 0,
        udata: std::ptr::null_mut(),
    }
}

impl ConsoleFollow {
    fn start(
        log: PathBuf,
        console: Arc<Mutex<Console>>,
        exit: GuestExit,
    ) -> Result<ConsoleFollow, String> {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::open(&log)
            .map_err(|e| format!("the console log {} cannot be opened: {e}", log.display()))?;
        // SAFETY: a plain call that returns a new descriptor or -1.
        let kq = unsafe { libc::kqueue() };
        if kq < 0 {
            return Err(format!(
                "no kqueue for the console log: {}",
                std::io::Error::last_os_error()
            ));
        }
        let changes = [
            kevent_change(
                file.as_raw_fd() as usize,
                libc::EVFILT_VNODE,
                libc::EV_ADD | libc::EV_CLEAR,
                libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_DELETE | libc::NOTE_RENAME,
            ),
            kevent_change(
                FOLLOW_END,
                libc::EVFILT_USER,
                libc::EV_ADD | libc::EV_CLEAR,
                0,
            ),
        ];
        // SAFETY: two filled changes, no events asked back, on the kqueue just made.
        let added = unsafe {
            libc::kevent(
                kq,
                changes.as_ptr(),
                changes.len() as libc::c_int,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if added < 0 {
            let why = std::io::Error::last_os_error();
            // SAFETY: the kqueue made above, which nothing else holds.
            unsafe { libc::close(kq) };
            return Err(format!("the console log cannot be watched: {why}"));
        }
        let thread = std::thread::Builder::new()
            .name("dsa-vm-console".into())
            .spawn(move || {
                // The watch holds the file open for as long as it lasts.
                let _file = file;
                let look = || {
                    let found = console.lock().unwrap_or_else(|e| e.into_inner()).read(&log);
                    if found.is_some() {
                        exit.ended();
                    }
                };
                // What was written before the watch was set.
                look();
                loop {
                    // SAFETY: a zeroed kevent is a valid buffer for one event.
                    let mut event: libc::kevent = unsafe { std::mem::zeroed() };
                    // SAFETY: waits with no time limit for one event on our kqueue.
                    let got = unsafe {
                        libc::kevent(kq, std::ptr::null(), 0, &mut event, 1, std::ptr::null())
                    };
                    if got < 0 {
                        if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        return;
                    }
                    if got == 0 || event.filter == libc::EVFILT_USER {
                        return;
                    }
                    look();
                    // The log moved aside or went: the next boot writes a new one.
                    if event.fflags & (libc::NOTE_DELETE | libc::NOTE_RENAME) != 0 {
                        return;
                    }
                }
            });
        match thread {
            Ok(thread) => Ok(ConsoleFollow {
                kq,
                thread: Some(thread),
            }),
            Err(why) => {
                // SAFETY: the kqueue made above, which no thread holds.
                unsafe { libc::close(kq) };
                Err(format!("the console cannot be followed: {why}"))
            }
        }
    }
}

impl Drop for ConsoleFollow {
    fn drop(&mut self) {
        let end = [kevent_change(
            FOLLOW_END,
            libc::EVFILT_USER,
            0,
            libc::NOTE_TRIGGER,
        )];
        // SAFETY: triggers the user event registered at the start, on our kqueue.
        unsafe {
            libc::kevent(
                self.kq,
                end.as_ptr(),
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // SAFETY: the kqueue this follow made; its thread has ended.
        unsafe { libc::close(self.kq) };
    }
}

impl MacVmLauncher {
    pub fn new(
        source: PlanSource,
        channels: Arc<PortChannels>,
        boot_dir: PathBuf,
        console_log: Option<PathBuf>,
    ) -> MacVmLauncher {
        MacVmLauncher {
            source,
            channels,
            slot: VmSlot::default(),
            boot_dir,
            console_log,
            log_signs: Arc::default(),
            data_disk: None,
            prerequisite: None,
            memory: None,
            boots: 0,
            process: VmProcess::default(),
            console: Arc::default(),
            console_follow: None,
            restart_stopped: false,
            print_shared_memory_mb: None,
            print_region: None,
        }
    }

    /// The size in MiB of the memory the VM shares for print documents: `None` for the default,
    /// 0 for none.
    pub fn with_print_shared_memory(mut self, mb: Option<u64>) -> MacVmLauncher {
        self.print_shared_memory_mb = mb;
        self
    }

    /// Makes this boot's memory for print documents, when this macOS can share it with a VM, and
    /// says where the service maps it. `None`, with the reason in the log, otherwise.
    fn make_print_region(&mut self) -> Option<crate::print_region::PrintMemory> {
        use dsa_host_unix::shared_region::{region_len, RegionPlace, SharedFileRegion};
        self.print_region = None;
        let length = region_len(self.print_shared_memory_mb)?;
        if !crate::print_region::supported() {
            return None;
        }
        // SAFETY: no arguments.
        let uid = unsafe { libc::geteuid() };
        match SharedFileRegion::create(
            &RegionPlace::print_documents(uid),
            uid,
            length,
            dsa_host_core::print_region::write_header,
        ) {
            Ok(region) => {
                use dsa_host_core::video_slots::SharedRegion;
                let memory = crate::print_region::PrintMemory {
                    address: region.as_ptr() as usize,
                    length,
                };
                self.print_region = Some(Arc::new(region));
                Some(memory)
            }
            Err(why) => {
                eprintln!("{}", dsa_host_unix::shared_region::not_made(&why));
                None
            }
        }
    }

    pub fn with_prerequisite(mut self, prerequisite: Prerequisite) -> MacVmLauncher {
        self.prerequisite = Some(prerequisite);
        self
    }

    /// Reads the signs of a late boot from `signs` as well as from the console: whoever reads
    /// Android's log while it boots fills it in.
    pub fn with_log_signs(mut self, signs: Arc<Mutex<BootSigns>>) -> MacVmLauncher {
        self.log_signs = signs;
        self
    }

    /// What this boot's console and Android's log have shown about why it is late.
    fn signs(&self) -> BootSigns {
        let mut signs = self
            .console_log
            .as_ref()
            .and_then(|log| std::fs::read(log).ok())
            .map(|bytes| BootSigns::from_console(&String::from_utf8_lossy(&bytes)))
            .unwrap_or_default();
        signs.merge(&self.log_signs.lock().unwrap_or_else(|e| e.into_inner()));
        signs
    }

    /// Records the running VM's process in `process`.
    pub fn with_process(mut self, process: VmProcess) -> MacVmLauncher {
        self.process = process;
        self
    }

    /// The running VM, for dialing the guest's ports.
    pub fn slot(&self) -> VmSlot {
        self.slot.clone()
    }

    /// Writes this boot's initrd: the image's, the properties, then the secret and `more` as
    /// bootconfig. Readable only by this user.
    fn write_initrd(
        &self,
        image_initrd: &std::path::Path,
        properties: Option<&str>,
        secret: &BootSecret,
        more: &str,
    ) -> Result<TransientFile, String> {
        use std::os::unix::fs::OpenOptionsExt;
        // One missing from the image is the image's failure, not the host's.
        let mut image = dsa_host_core::start_failure::read_image_initrd(image_initrd)?;
        if let Some(properties) = properties {
            image = append_overlay(&image, &ramdisk_overlay(properties));
        }
        std::fs::create_dir_all(&self.boot_dir)
            .map_err(|e| format!("could not create {}: {e}", self.boot_dir.display()))?;
        let path = self
            .boot_dir
            .join(format!("boot-{}-{}.initrd", std::process::id(), self.boots));
        let file = TransientFile(path.clone());
        let text = format!("{}{more}", bootconfig_entry(secret));
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("could not write the boot's initrd {}: {e}", path.display()))?;
        std::io::Write::write_all(&mut out, &bootconfig::append(&image, &text))
            .map_err(|e| format!("could not write the boot's initrd {}: {e}", path.display()))?;
        Ok(file)
    }

    /// The last lines of the console log, and where the rest is.
    fn console_tail(&self) -> Option<String> {
        let log = self.console_log.as_ref()?;
        let text = std::fs::read_to_string(log).ok()?;
        let lines: Vec<&str> = text.lines().collect();
        let tail = lines[lines.len().saturating_sub(CONSOLE_LINES)..].join("\n");
        if tail.trim().is_empty() {
            return Some(format!(
                "the guest printed nothing on its console ({})",
                log.display()
            ));
        }
        Some(format!(
            "the guest's console ended with:\n{tail}\n(the whole console is in {})",
            log.display()
        ))
    }

    /// Reads what the console printed since the last look into the watch, and returns what
    /// it showed of a crash, the first time.
    fn read_console(&mut self) -> Option<ConsoleEvent> {
        let log = self.console_log.as_ref()?;
        self.console
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .read(log)
    }

    /// What this boot's console showed of a crash, by whoever read it.
    fn console_event(&self) -> Option<ConsoleEvent> {
        self.console
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watch
            .event()
            .cloned()
    }

    /// Keeps the previous boot's console as `<name>.1.log`, so each boot's log starts empty.
    fn rotate_console(&self) {
        if let Some(log) = &self.console_log {
            if log.exists() {
                let _ = std::fs::rename(log, log.with_extension("1.log"));
            }
        }
    }
}

impl GuestLauncher for MacVmLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        if self.slot.get().is_some() {
            return Err("Android's VM is already running".into());
        }
        if !crate::vz::supported() {
            return Err(
                "this Mac cannot run virtual machines: Apple's Virtualization framework \
                 reports no support (a Mac that is itself a VM needs nested virtualization)"
                    .into(),
            );
        }
        let mut plan = (self.source)()?;
        self.boots += 1;
        let initrd = self.write_initrd(
            &plan.vm.initrd,
            plan.properties.as_deref(),
            secret,
            &plan.bootconfig,
        )?;
        plan.vm.initrd = initrd.0.clone();
        plan.vm.console_log = self.console_log.clone();
        // The last boot's follow ends before its log moves aside.
        self.console_follow = None;
        self.rotate_console();
        *self.console.lock().unwrap_or_else(|e| e.into_inner()) = Console::default();
        self.restart_stopped = false;
        *self.log_signs.lock().unwrap_or_else(|e| e.into_inner()) = BootSigns::default();
        self.data_disk = plan
            .vm
            .disks
            .iter()
            .find(|disk| !disk.read_only)
            .map(|disk| disk.path.clone());
        self.channels.drain();
        plan.vm.print_memory = self.make_print_region();
        let before = vm_processes();
        let vm = Arc::new(VirtualMachine::create(&plan.vm, &self.channels)?);
        vm.start()?;
        self.process
            .set(vm_processes().into_iter().find(|pid| !before.contains(pid)));
        // The guest has read the initrd by the time it runs.
        drop(initrd);
        if plan.vm.memory_start_mb < plan.vm.memory_max_mb {
            if let Err(why) = vm.set_memory_mb(plan.vm.memory_start_mb) {
                eprintln!("memory: the balloon cannot hold the VM at its start size: {why}");
            }
        }
        self.memory = Some((plan.vm.memory_start_mb, plan.vm.memory_max_mb));
        self.slot.set(Some(vm));
        Ok(())
    }

    fn can_power_off(&self) -> bool {
        self.slot.get().is_some()
    }

    /// Presses the VM's power button, the one request the Virtualization framework has. Android
    /// takes it as a phone's, so what stops an Android that is slow is the guest's control
    /// daemon, which the session asks as well, also one that connects after this.
    fn ask_power_off(&mut self, _within: Duration) -> Result<(), String> {
        self.slot.get().ok_or("no VM runs")?.request_stop()
    }

    fn stop(&mut self, _timeout: Duration) -> Result<(), String> {
        let Some(vm) = self.slot.get() else {
            return Ok(());
        };
        if vm.ended().is_none() {
            vm.force_stop()?;
        }
        if vm.ended().is_none() {
            return Err("Android's VM did not stop".into());
        }
        self.slot.set(None);
        self.process.set(None);
        self.memory = None;
        self.console_follow = None;
        // The VM no longer maps it; it goes once the session and the device lender let their
        // views go too.
        self.print_region = None;
        if let Some(disk) = self.data_disk.clone() {
            dsa_host_core::disk::left_clean::log_raw_image(disk);
        }
        Ok(())
    }

    fn exited(&mut self) -> Option<String> {
        let vm = self.slot.get()?;
        let event = match self.console_event() {
            Some(event) => event,
            None => {
                if let Some(ended) = vm.ended() {
                    // A panic printed just before the end is read for the report.
                    let _ = self.read_console();
                    return Some(format!("Android's VM ended by itself ({ended})"));
                }
                self.read_console()?
            }
        };
        if !self.restart_stopped {
            self.restart_stopped = true;
            // The boot the VM reset into has no host: it is stopped before it gets further.
            eprintln!(
                "lifecycle: {}; stopping the VM that restarted",
                event.sentence()
            );
            if let Err(why) = vm.force_stop() {
                eprintln!("lifecycle: the VM that restarted by itself did not stop: {why}");
            }
        }
        Some(event.sentence().to_string())
    }

    /// The VM's delegate tells of its stop, and a kqueue watch on the console log of each
    /// write, which is read then for a panic or a new boot. Without a console log only the
    /// stop can be told, which is all that can be found then; when the log cannot be watched,
    /// the session asks instead.
    fn notify_exit(&mut self, exit: GuestExit) -> bool {
        let Some(vm) = self.slot.get() else {
            return false;
        };
        let told = exit.clone();
        vm.on_end(move || told.ended());
        self.console_follow = None;
        let Some(log) = self.console_log.clone() else {
            return true;
        };
        match ConsoleFollow::start(log, Arc::clone(&self.console), exit) {
            Ok(follow) => {
                self.console_follow = Some(follow);
                true
            }
            Err(why) => {
                eprintln!("lifecycle: {why}; the console is read about once a second instead");
                false
            }
        }
    }

    fn crash_console(&mut self) -> Option<String> {
        self.console
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watch
            .report()
    }

    /// A start that returned an error never ran the guest: the Virtualization framework
    /// refused to create or start the VM. A VM that ended during boot failed on the host when
    /// the guest printed nothing on its console, and when it had no console log, since then
    /// nothing shows the guest ran. So did one the framework stopped with an error, whatever
    /// the guest printed: the guest's own stop (it powered off) is told apart from it.
    fn failure_side(&mut self) -> FailureSide {
        let Some(vm) = self.slot.get() else {
            return FailureSide::Host;
        };
        FailureSide::from_ended_vm(
            vm.stopped_with_error(),
            self.console_log
                .as_ref()
                .map(|log| std::fs::metadata(log).is_ok_and(|meta| meta.len() > 0)),
        )
    }

    fn diagnostics(&mut self) -> Option<String> {
        self.console_tail()
    }

    /// A Mac runs the VM through Apple's Virtualization framework, which has no firmware
    /// switch, feature or boot setting to read (its support is checked before each start), so
    /// nothing is read here and the surfaces name all three causes.
    fn host_virtualization(&mut self) -> dsa_host_core::host_virtualization::HostVirtualization {
        eprintln!(
            "virtualization: not read on macOS (the Virtualization framework's support is \
             checked before each start); the user is told every cause"
        );
        dsa_host_core::host_virtualization::HostVirtualization::unknown()
    }

    /// The service's view of the memory for print documents, once the framework has mapped it
    /// into the VM. The guest finds the region on its own PCI bus, so the control channel names
    /// none ([`GuestLauncher::shared_memory`] stays empty).
    fn print_region(&self) -> Option<Arc<dyn dsa_host_core::video_slots::SharedRegion>> {
        let vm = self.slot.get()?;
        if !vm.print_memory_mapped() {
            return None;
        }
        let region = self.print_region.as_ref()?;
        Some(Arc::clone(region) as Arc<dyn dsa_host_core::video_slots::SharedRegion>)
    }

    fn vm_id(&self) -> Option<String> {
        self.slot
            .get()
            .map(|_| format!("vz-{}-{}", std::process::id(), self.boots))
    }

    fn prerequisite(&mut self) -> Option<String> {
        self.prerequisite.as_mut().and_then(|check| check())
    }

    /// The only prerequisite is the window manager the service keeps, whose comings and goings
    /// the session hears from the window manager itself.
    fn notify_prerequisite(&mut self, change: PrerequisiteChange) -> bool {
        let _ = change;
        true
    }

    fn keeps_window_manager(&self) -> bool {
        self.prerequisite.is_some()
    }

    fn explain_stall(&mut self, stall: GuestStall) -> Option<String> {
        let log = self.console_log.clone()?;
        let signs = self.signs();
        Some(match stall {
            GuestStall::BootUnfinished => explain_unfinished_boot(&signs, &log, &BOOT_WORDS),
            GuestStall::AgentUnreachable => {
                explain_unreachable_agent(&signs, &log, self.data_disk.as_deref(), &BOOT_WORDS)
            }
        })
    }

    fn agent_refused_for_keys(&mut self) -> bool {
        self.signs().agent_refused_for_keys()
    }

    fn freeze(&mut self) -> Result<(), String> {
        match self.slot.get() {
            Some(vm) => vm.pause(),
            None => Ok(()),
        }
    }

    fn thaw(&mut self) -> Result<(), String> {
        match self.slot.get() {
            Some(vm) => vm.resume(),
            None => Ok(()),
        }
    }

    fn memory_range_mb(&self) -> Option<(u64, u64)> {
        self.memory.filter(|(start, max)| start < max)
    }

    fn set_memory_mb(&mut self, mb: u64) -> Result<(), String> {
        match self.slot.get() {
            Some(vm) => vm.set_memory_mb(mb),
            None => Err("Android is not running".into()),
        }
    }

    fn memory_growth_failed(&mut self, why: &str) {
        eprintln!(
            "{}",
            growth_failed_line(why, self.memory.map(|(start, _)| start))
        );
    }
}
