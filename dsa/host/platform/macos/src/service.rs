//! The macOS agent: the local API on the user's socket, and the user's Android VM behind it.
//!
//! One agent runs per user, as that user (see `launchd`), so it serves exactly one user:
//! the socket lives in the user's own DSA folder with mode 0600, and a connection from any
//! other user ID is refused all the same.
//!
//! The agent reaches the guest through the VM's vsock device. The control channel, the log
//! port and the file server are served here, as the Windows service serves them. The other
//! ports the guest connects to can only be accepted by the process that owns the VM, so the
//! agent relays each such connection to a Unix socket, `<user folder>/vsock/<port>.sock`
//! ([`relay_socket`]): the graphics ports to the window manager (`dsa-wm`), and the device
//! ports (sound, video, sensors, cameras) to the user's device lender (`dsa-devices`). A
//! connection goes only to a socket the user owns, in a folder the user owns.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::boot::{BootPlanner, MemoryInputs};
use dsa_host_core::boot_signs::{watch_boot_signs, BootSigns};
use dsa_host_core::device_identity::{BootIdentity, FileDeviceIdentities, ImageBuild};
use dsa_host_core::diagnostics::HostFile;
use dsa_host_core::guest_display::{
    boot_density, display_or_smallest, with_display_density, with_display_size,
};
use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::host_api::{HostApiService, PerUser, ServiceFacts, UserAndroid};
use dsa_host_core::host_config::{service_settings_store, HostConfigFile};
use dsa_host_core::host_facts::HostFacts;
use dsa_host_core::image_files::ImageFiles;
use dsa_host_core::memory::GrowthCeiling;
use dsa_host_core::memory::{log_memory, HostMemory};
use dsa_host_core::power::PowerHub;
use dsa_host_core::root_approval::RootApproval;
use dsa_host_core::session::Session;
use dsa_host_core::settings::SettingsStore;
use dsa_host_core::update::current::current_image;
use dsa_host_core::update::service::{
    follow_waiting_image, open_updates_or_disable, run_update_checks, StoreVersions, UpdateCheck,
    Updates, UpdatingAndroid, WAITING_IMAGE_CHECK,
};
use dsa_host_core::update::store::ImageStore;
use dsa_host_core::window_manager::{WindowManagerHost, WindowManagerKeeper};
use dsa_host_unix::socket::UnixLocalListener;
use dsa_transport::{Listener, Stop};

use crate::android_vm::{BootPlan, MacVmLauncher, VmSlot};
use crate::fetch::CurlFetch;
use crate::host_config::{MacHostConfig, UserFolders};
use crate::host_memory::{MacHostMemory, VmProcess};
use crate::user_disk::{ensure_pstore_disk, MacDisks};
use crate::vm_config::{
    check_published, image_rules, kernel_fits, mac_address_for, Disk, GuestArch, MacVmConfig,
};
use crate::vsock::{Framing, VsockListener, VsockStream};
use crate::vz::PortChannels;

pub use crate::host_config::{relay_socket, DEVICE_PORTS, GRAPHICS_PORTS, RELAYED_PORTS};

/// The user this agent runs as, as the local API names its callers.
pub fn local_user() -> String {
    format!("uid:{}", dsa_host_unix::socket::current_uid())
}

/// What this Mac says about itself.
pub struct MacFacts;

impl HostFacts for MacFacts {
    fn physical_memory_kb(&self) -> Option<u64> {
        let mut bytes: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        let name = c"hw.memsize";
        // SAFETY: hw.memsize is a 64-bit integer, and the buffer holds one.
        let result = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&mut bytes as *mut u64).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (result == 0).then_some(bytes / 1024)
    }
}

/// Keeps the window manager running. Installed, it has a launchd agent of its own, which is
/// asked to start it (`launchctl kickstart`), so it runs with its Mach service; run by hand,
/// it is started as a child of the agent. It runs when its socket answers.
struct ProgramWindowManager {
    program: PathBuf,
    /// The window manager's launchd service target, when its agent is installed.
    launchd: Option<String>,
    /// The socket the window hosts dial, which the window manager answers on.
    socket: PathBuf,
    child: Option<Child>,
}

impl WindowManagerHost for ProgramWindowManager {
    fn running(&mut self) -> bool {
        if let Some(child) = &mut self.child {
            if matches!(child.try_wait(), Ok(None)) {
                return true;
            }
            self.child = None;
        }
        UnixStream::connect(&self.socket).is_ok()
    }

    fn start(&mut self) -> Result<(), String> {
        if let Some(target) = &self.launchd {
            let kickstart = ["kickstart".to_string(), target.clone()];
            return crate::launchd::launchctl(&kickstart);
        }
        let child = Command::new(&self.program).spawn().map_err(|e| {
            let program = self.program.display();
            format!("the window manager {program} could not start: {e}")
        })?;
        self.child = Some(child);
        Ok(())
    }
}

/// The window manager to keep running: the one the configuration names, else the one
/// installed beside this program. `None` runs Android without windows.
fn window_manager(config: &MacHostConfig) -> Option<ProgramWindowManager> {
    let program = config.window_manager.clone().or_else(|| {
        let this = std::env::current_exe().ok()?;
        crate::launchd::window_manager_beside(&this)
    })?;
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let uid = dsa_host_unix::socket::current_uid();
    // The agent runs the installed program, so a program the configuration names is run
    // directly. The agent is DSA.app's own (SMAppService) or a legacy one in
    // ~/Library/LaunchAgents; either has the same service target.
    let target = crate::launchd::wm_service_target(uid);
    let agent = config.window_manager.is_none()
        && (crate::launchd::wm_plist_path(&home).exists() || crate::app_service::loaded(&target));
    let launchd = agent.then_some(target);
    let support = crate::host_config::user_root_in(&home);
    Some(ProgramWindowManager {
        program,
        launchd,
        socket: crate::compositor::window_host::window_manager_socket(&support),
        child: None,
    })
}

/// The check of an image's files the framework needs before anything is made from them: the
/// published form, and a kernel it boots.
fn check_image(files: &ImageFiles) -> Result<(), String> {
    let dir = files.kernel.parent().unwrap_or(Path::new(""));
    check_published(dir, files)?;
    let mut head = vec![0u8; 0x1000];
    let read = std::fs::File::open(&files.kernel)
        .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
        .map_err(|e| format!("reading the kernel {}: {e}", files.kernel.display()))?;
    if !kernel_fits(&head[..read], GuestArch::HOST) {
        return Err(format!(
            "{} is not a kernel Apple's Virtualization framework boots on this Mac (an \
             uncompressed arm64 Image on Apple silicon, a bzImage on Intel)",
            files.kernel.display()
        ));
    }
    Ok(())
}

/// Builds each boot's plan.
struct Planner {
    config: MacHostConfig,
    user: UserFolders,
    name: String,
    boot: BootPlanner<MacDisks>,
    settings: Arc<dyn SettingsStore>,
    identity: Arc<BootIdentity>,
    /// Checks each boot's image before it boots, as a bootloader does (see
    /// `dsa_host_core::verified_boot`).
    verifier: Arc<dsa_host_core::verified_boot::Verifier>,
}

impl Planner {
    fn plan(&self) -> Result<BootPlan, String> {
        let boot = self.boot.plan()?;
        let files = boot.files;
        // The image's own folder, which holds its initrd.img (the host's check made sure).
        let initrd = files
            .initrd
            .clone()
            .ok_or_else(dsa_host_core::start_failure::no_initrd)?;
        let dir = initrd.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut disks = Vec::new();
        if let Some(system) = &files.system_disk {
            disks.push(Disk {
                path: system.clone(),
                read_only: true,
            });
        }
        disks.push(Disk {
            path: self.user.disk(),
            read_only: false,
        });
        if self.config.pstore {
            ensure_pstore_disk(&self.user.pstore_disk())?;
            disks.push(Disk {
                path: self.user.pstore_disk(),
                read_only: false,
            });
        }
        // The add-on disk this start attaches: a change the user made while Android ran takes
        // the place of the disk before now, and a disk without add-ons is not attached.
        let attached = dsa_host_core::addon_disk::AddonDisk::new(
            self.user.addon_disk(),
            dsa_host_core::addon_disk::Format::Raw,
        )
        .prepare_for_boot();
        if !attached.is_empty() {
            disks.push(Disk {
                path: self.user.addon_disk(),
                read_only: true,
            });
        }
        // zram's backing disk, last, made new for this boot and sized from the memory it starts
        // with. Android starts without it when it cannot be made: zram then keeps all it holds.
        let zram_disk = {
            use dsa_host_core::disk::zram_backing::{make_for_boot, Format};
            let path = self.user.zram_disk();
            match make_for_boot(&path, Format::Raw, boot.memory.start_mb) {
                Ok(line) => {
                    eprintln!("{}: {line}", self.name);
                    disks.push(Disk {
                        path,
                        read_only: false,
                    });
                    true
                }
                Err(why) => {
                    eprintln!(
                        "{}: {why}; Android starts without it, so what stays cold in zram stays \
                         in memory",
                        self.name
                    );
                    false
                }
            }
        };
        // The host is the guest's bootloader: it checks the image it is about to boot, and an
        // image that fails is not booted.
        let system = files
            .system_disk
            .clone()
            .unwrap_or_else(|| self.user.disk());
        let verified = self
            .verifier
            .verify(&dsa_host_core::verified_boot::BootImage {
                image_dir: &dir,
                kernel: &files.kernel,
                initrd: files.initrd.as_deref(),
                system_disk: &system,
                mapped_copy: None,
            })
            .inspect_err(|why| eprintln!("{}: {why}", self.name))?;
        eprintln!("{}: {}", self.name, verified.describe());
        let cmdline = crate::cmdline::for_virtualization_framework(
            &dsa_host_core::verified_boot::strip_cmdline(&files.kernel_cmdline),
            &self.config.kernel_cmdline,
            self.config.pstore,
        );
        let cmdline = with_display_size(&cmdline, display_or_smallest(None));
        // Every app starts at the density of a window on the main display, so the windows that
        // open there ask for no other.
        let cmdline = with_display_density(
            &cmdline,
            boot_density(crate::display_power::main_display_dpi()),
        );
        let start = u64::from(boot.memory.start_mb);
        let max = boot.memory.grows_to_mb();
        let mut listen_ports = vec![
            self.config.control_port,
            self.config.log_port,
            dsa_host_core::file_share::SHARE_PORT,
        ];
        listen_ports.extend(RELAYED_PORTS);
        listen_ports.extend(crate::host_services::listen_ports());
        let vm = MacVmConfig {
            kernel: files.kernel.clone(),
            initrd,
            cmdline,
            memory_max_mb: max,
            memory_start_mb: start,
            processors: self.config.processors,
            disks,
            console_log: None,
            network: self.config.network,
            mac_address: Some(mac_address_for(&self.name)),
            listen_ports,
            // The launcher maps this boot's memory for print documents when it starts the VM.
            print_memory: None,
        };
        // The user's device identity on this Mac, read again at each start.
        let properties = self
            .identity
            .boot_properties(ImageBuild::from_image_dir(&dir).as_ref());
        Ok(BootPlan {
            vm,
            properties: Some(properties),
            // The memory the VM may grow to, which apps see as the device's memory.
            bootconfig: dsa_host_core::bootconfig::for_boot(
                &*self.settings,
                &self.name,
                Some(dir.as_path()),
                &attached,
                &MacFacts,
                Some(max),
            ) + (if zram_disk {
                dsa_host_core::disk::zram_backing::BOOTCONFIG_ON
            } else {
                ""
            }) + &verified.bootconfig_for_data(&self.user.disk(), &|line| {
                eprintln!("{}: {line}", self.name)
            })
                // The user's adb public key, so developer mode's adb connects without a prompt
                // the guest cannot show.
                + &dsa_host_core::adb_keys::bootconfig(&dsa_host_core::adb_keys::key_files(
                    &user_folders().home,
                    std::env::var_os("ANDROID_USER_HOME")
                        .map(PathBuf::from)
                        .as_deref(),
                )),
        })
    }
}

/// Relays each of the guest's connections to `port` to the socket of the user's program that
/// serves it: the window manager for graphics, the device lender for the devices. A socket
/// that is missing, or that is not the user's own, takes nothing: the guest's connection is
/// closed, which its HAL reads as a device that is not there.
fn relay_port(mut listener: VsockListener, socket: PathBuf, stop: Stop) {
    let owner = dsa_host_unix::socket::current_uid();
    let mut warned = false;
    // The wait sleeps until the guest connects; the stop ends it at once.
    let _closing = stop.close_on_stop(listener.closer());
    while !stop.is_stopped() {
        let fd = match listener.accept_fd(None) {
            Ok(fd) => fd,
            Err(_) => return,
        };
        let guest = UnixStream::from(fd);
        let host = dsa_host_unix::device_socket::owned_by(&socket, owner)
            .and_then(|()| UnixStream::connect(&socket).map_err(|e| e.to_string()));
        let host = match host {
            Ok(host) => {
                warned = false;
                host
            }
            Err(why) => {
                // Said once until it works again: a HAL that retries must not fill the log.
                if !warned {
                    eprintln!(
                        "relay: the guest's connection is dropped, nothing of this user's listens on {} ({why})",
                        socket.display()
                    );
                    warned = true;
                }
                continue;
            }
        };
        pump(guest, host);
    }
}

/// Copies bytes both ways between `a` and `b` until either side ends.
fn pump(a: UnixStream, b: UnixStream) {
    let pair = [(a.try_clone(), b.try_clone()), (Ok(b), Ok(a))];
    for (from, to) in pair {
        let (Ok(mut from), Ok(mut to)) = (from, to) else {
            continue;
        };
        let _ = thread::Builder::new()
            .name("dsa-relay".into())
            .spawn(move || {
                let _ = std::io::copy(&mut from, &mut to);
                let _ = to.shutdown(std::net::Shutdown::Both);
                let _ = from.shutdown(std::net::Shutdown::Both);
            });
    }
}

/// Everything the user's Android needs that outlives one call.
struct Shared {
    config: MacHostConfig,
    user: UserFolders,
    build: String,
    /// The image update store, when the configuration names one and it opened.
    updates: Option<Updates>,
    settings: Arc<dyn SettingsStore>,
    process: VmProcess,
    /// The Mac's power and sleep, handed to the user's Android.
    power: Arc<PowerHub>,
    stop: Stop,
}

impl Shared {
    /// The store the next boot's image comes from, if there is one.
    fn store(&self) -> Option<&ImageStore> {
        self.updates.as_ref().map(|updates| updates.store.as_ref())
    }
}

/// The user's Android: their VM and session.
fn create_android(shared: &Shared, name: &str) -> Result<Arc<dyn UserAndroid>, String> {
    let config = &shared.config;
    let channels = Arc::new(PortChannels::default());
    let boot_identity = BootIdentity::new(
        Arc::new(FileDeviceIdentities::new(config.settings_dir(&shared.user))),
        name,
        Arc::new(crate::computer_identity::read),
    );
    let planner = Planner {
        config: config.clone(),
        user: shared.user.clone(),
        name: name.to_string(),
        boot: BootPlanner {
            store: shared.updates.as_ref().map(|u| Arc::clone(&u.store)),
            configured_dir: config.image_dir.clone(),
            rules: image_rules(GuestArch::HOST),
            check: Some(Box::new(check_image)),
            data_disk: shared.user.disk(),
            // An image without a disk to make the user's from is refused before a blank one
            // could be made.
            data_disk_size_gb: 0,
            image_cache: Some(shared.user.image_cache()),
            backend: MacDisks,
            memory: MemoryInputs {
                fixed_mb: config.memory_mb,
                settings: Arc::clone(&shared.settings),
                user: name.to_string(),
                // Memory is shared with the GPU on a Mac, so with no limit the VM grows to
                // half of it, and no more than the framework allows.
                ceiling: GrowthCeiling::HalfHost,
                facts: Arc::new(MacFacts),
                hypervisor_max_mb: Some(crate::vz::max_memory_mb()),
            },
        },
        settings: Arc::clone(&shared.settings),
        identity: Arc::clone(&boot_identity),
        verifier: {
            // The hashes of the image's files, kept beside the user's disk, so each is made
            // once per file.
            let verifier = dsa_host_core::verified_boot::Verifier::built_in(Some(
                shared.user.disk().with_file_name("verified-boot.json"),
            ));
            eprintln!("{}", verifier.describe_key());
            Arc::new(verifier)
        },
    };
    let launcher = MacVmLauncher::new(
        Box::new(move || planner.plan()),
        Arc::clone(&channels),
        shared.user.boot_dir(),
        Some(shared.user.console_log()),
    )
    .with_process(shared.process.clone())
    .with_print_shared_memory(config.print_shared_memory_mb);
    let boot_signs = Arc::new(Mutex::new(BootSigns::default()));
    let launcher = launcher.with_log_signs(Arc::clone(&boot_signs));
    let launcher = match window_manager(config) {
        Some(window_manager) => {
            let mut keeper = WindowManagerKeeper::new(window_manager);
            launcher.with_prerequisite(Box::new(move || keeper.check(Instant::now())))
        }
        None => launcher,
    };
    let slot: VmSlot = launcher.slot();
    let control = VsockListener::new(channels.receiver(config.control_port), Framing::Framed);
    let log = VsockListener::new(channels.receiver(config.log_port), Framing::Framed);
    let share = VsockListener::new(
        channels.receiver(dsa_host_core::file_share::SHARE_PORT),
        Framing::Raw,
    );
    for port in RELAYED_PORTS {
        let (rx, socket, stop) = (
            VsockListener::new(channels.receiver(port), Framing::Raw),
            relay_socket(&shared.user, port),
            shared.stop.clone(),
        );
        if let Err(why) = thread::Builder::new()
            .name(format!("dsa-relay-{port}"))
            .spawn(move || relay_port(rx, socket, stop))
        {
            eprintln!("relay: port {port} cannot be relayed: {why}");
        }
    }
    let session_config = config.session_config();
    let handshake = ControlHandshake::new(&shared.build, session_config.connect_timeout);
    let session = Session::new(
        launcher,
        Box::new(control) as Box<dyn Listener>,
        handshake,
        session_config,
    );
    session.serve_log_port(Box::new(log), &shared.build);
    // The Mac's name becomes the guest's device name.
    session.set_device_name_source(Arc::new(move || boot_identity.device_name()));
    session.serve_file_shares(Box::new(share), Arc::new(user_folders()));
    // App data backups in ~/DSA Backup (once the user turns backup on), the passkey check,
    // and KeyMint's root key, sealed by the Secure Enclave first.
    let keymint = VsockListener::new(
        channels.receiver(dsa_host_core::keymint_root::KEYMINT_PORT),
        Framing::Framed,
    );
    crate::host_services::serve(
        &session,
        &user_folders().home,
        Box::new(keymint),
        &shared.build,
        &config.settings_dir(&shared.user),
        name,
    );
    // The guest's DNS queries, answered by the Mac's resolver.
    let dns = VsockListener::new(
        channels.receiver(dsa_host_core::dns::DNS_PORT),
        Framing::Framed,
    );
    session.serve_dns_port(
        Box::new(dns),
        Arc::new(dsa_host_unix::dns_resolver::SystemResolver),
        &shared.build,
    );
    let dial = |port: u32| {
        let slot = slot.clone();
        Arc::new(move |_vm_id: &str| {
            slot.connect(port, Duration::from_secs(5)).map(|fd| {
                Box::new(VsockStream::from_fd(fd))
                    as Box<dyn dsa_host_core::adb_bridge::BridgeStream>
            })
        })
    };
    session.set_adb_connect(dial(dsa_host_core::adb_bridge::GUEST_ADB_PORT));
    // Developer mode's port is attached to the user's adb server, and advertised over mDNS on
    // the loopback address, so adb finds it without `adb connect`.
    session.set_adb_server(crate::adb_discovery::adb_server());
    session.set_adb_advertise(crate::adb_discovery::advertiser());
    session.set_android_files_connect(dial(dsa_host_core::file_share::ANDROID_FILES_PORT));
    // An app's root request that needs the administrator is asked through macOS's own
    // administrator dialog, by the levels in the user's settings, in the language the rest of
    // DSA on this Mac shows.
    let prompt = Arc::new(
        crate::root_approval::AuthorizationPrompt::new(
            crate::root_approval::SecurityAuthorization,
            shared.user.boot_dir().join("prompt-icons"),
        )
        .in_language_of(crate::ui_language::current),
    );
    // While VoiceOver runs the dialog has longer to be answered, as hearing it read out takes
    // longer than reading it.
    session.set_root_approval(Arc::new(
        RootApproval::new(
            name,
            Arc::clone(&shared.settings),
            prompt,
            dsa_host_core::root_approval::service_log(),
        )
        // The owner check is a signature of the agent's challenge by the account's Secure
        // Enclave key, checked against the public key kept in the settings.
        .with_owner_keys(
            Arc::new(crate::root_approval::MacOwnerKeys),
            Arc::clone(&shared.settings),
        )
        .with_screen_reader(Arc::new(crate::root_approval::voice_over_running)),
    ));
    let session = Arc::new(session);
    {
        let watched = Arc::downgrade(&session);
        if let Err(error) = thread::Builder::new()
            .name("dsa-boot-signs".into())
            .spawn(move || watch_boot_signs(watched, boot_signs))
        {
            eprintln!("guest log: cannot read Android's boot for its problems: {error}");
        }
    }
    // The guest's battery follows the Mac's, and its data is on disk before the Mac sleeps.
    shared.power.attach(&session);
    // The guest's display refreshes as fast as the Mac's fastest display, and at 60 Hz in Low
    // Power Mode, which comes with the power.
    let watched = Arc::downgrade(&session);
    if let Err(why) = thread::Builder::new()
        .name("dsa-display-power".into())
        .spawn(move || crate::display_power::follow(watched))
    {
        eprintln!("display: cannot follow the displays' refresh rate: {why}");
    }
    Ok(match &shared.updates {
        None => session as Arc<dyn UserAndroid>,
        Some(updates) => {
            let android = Arc::new(UpdatingAndroid {
                session,
                store: Arc::clone(&updates.store),
                notices: Arc::clone(&updates.notices),
                boot_timeout: updates.boot_timeout,
                trial_running: Arc::clone(&updates.trial_running),
                rollback: Default::default(),
                image_restart: Default::default(),
                check_now: Arc::clone(&updates.check_now),
            });
            // An image downloaded while the user's Android runs is applied by restarting it.
            follow_waiting_image(&android, WAITING_IMAGE_CHECK);
            android as Arc<dyn UserAndroid>
        }
    })
}

/// The user's own folders, shared with their Android. The agent runs as the user, so the
/// file system checks each access against the user's own rights.
fn user_folders() -> crate::devices::shared_folders::MacFolders {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    crate::devices::shared_folders::MacFolders { home }
}

/// Applies the user's saved choices to their Android, as the Windows service does when it
/// creates one.
fn apply_settings(
    android: &Arc<dyn UserAndroid>,
    settings: Option<dsa_host_core::settings::Settings>,
    build: &str,
) {
    android.freeze_when_idle(settings.as_ref().is_some_and(|s| s.freeze));
    android.share_clipboard(settings.as_ref().is_none_or(|s| s.clipboard));
    android.links_in_android(settings.as_ref().is_some_and(|s| s.links_in_android));
    android.image_auto_restart(settings.as_ref().is_none_or(|s| s.image_auto_restart));
    android.trust_host_certificates(settings.as_ref().is_none_or(|s| s.host_certificates));
    android.share_folders(
        settings.as_ref().is_none_or(|s| s.file_sharing),
        settings
            .as_ref()
            .map_or_else(dsa_host_core::file_share::all_folders, |s| {
                s.shared_folders.clone()
            }),
    );
    android.adb_auto_connect(settings.as_ref().is_none_or(|s| s.adb_auto_connect));
    if let Some(settings) = settings.as_ref().filter(|s| s.developer_mode) {
        if let Err(why) = android.developer_mode(true, settings.adb_port) {
            eprintln!("{build}: developer mode: {why}");
        }
    }
}

/// Checks the raw copy of the current image's system disk byte by byte, in the background at
/// the lowest priority: one that changed while the agent was not running is removed, and the
/// next boot makes it again from the image's VHDX. The same check as the Linux service's.
fn check_raw_system_disk(
    config: &MacHostConfig,
    user: &UserFolders,
    updates: Option<&Updates>,
    build: &str,
) {
    let (image_dir, cache_root) = (config.image_dir.clone(), user.image_cache());
    let store = updates.map(|u| Arc::clone(&u.store));
    let build = build.to_string();
    let label = build.clone();
    let spawned = thread::Builder::new()
        .name("dsa-check-system-disk".into())
        .spawn(move || {
            // SAFETY: a plain call that sets the calling thread's quality of service.
            unsafe {
                libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0);
            }
            let Ok(current) = current_image(store.as_deref(), image_dir.as_deref()) else {
                return;
            };
            let cache = cache_root.join(current.cache_key());
            dsa_host_core::disk::raw_copy::verify_raw_copy_logged(
                &cache.join("system.img"),
                &current.dir.join("system.vhdx"),
                &current.dir,
                &build,
            );
        });
    if let Err(why) = spawned {
        eprintln!("{label}: the raw system disk is not checked: {why}");
    }
}

/// Serves the local API for the user whose home is `home` until `stop` is set, then stops
/// their Android.
pub fn serve(
    config: MacHostConfig,
    home: &Path,
    build: &str,
    stop_signal: Stop,
) -> Result<(), String> {
    // The workers below read the flag between pieces of work; the local API's accept and
    // the relayed ports' waits are ended by `stop_signal` itself, at once.
    let stop = stop_signal.shared_flag();
    let user = config.user(home);
    for dir in [
        &user.root,
        &user.logs(),
        &user.boot_dir(),
        &user.root.join("vsock"),
    ] {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    // The user's folder holds their Android and the socket: only they may enter it.
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&user.root, std::fs::Permissions::from_mode(0o700));
    }
    // Initrds a stopped start left behind carry an old secret.
    if let Ok(entries) = std::fs::read_dir(user.boot_dir()) {
        for entry in entries.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let socket = config.socket(&user);
    let listener = UnixLocalListener::bind(&socket, 0o600)
        .map_err(|e| format!("opening the socket {}: {e}", socket.display()))?;
    eprintln!("{build}: serving the local API on {}", socket.display());
    if !crate::vz::supported() {
        eprintln!(
            "{build}: this Mac reports no support for virtual machines; Android cannot start"
        );
    }
    // A computer whose settings record no release channel yet starts on the one this version
    // was published on, and keeps it through upgrades.
    let settings = service_settings_store(
        config.settings_dir(&user),
        config.installer_channel(crate::VERSION),
        None,
        build,
    );
    // The organization's configuration profile wins over what the user chooses, and is
    // followed without a restart.
    let org_policy = dsa_host_core::org_policy::OrganizationPolicy::follow(Arc::new(
        crate::org_policy::ManagedPreferences,
    ));
    let settings: Arc<dyn SettingsStore> = Arc::new(
        dsa_host_core::org_policy::ManagedSettings::new(settings, Arc::clone(&org_policy)),
    );
    // A store that cannot be opened turns image updates off; Android still starts from the
    // image it has, and the reason is shown with the Android version.
    let preset_dir = installer_preset_dir();
    let (updates, updates_disabled) = match open_updates_or_disable(
        dsa_host_core::update::service::UpdatesConfig {
            preset_dir: preset_dir.as_deref(),
            ..config.updates_config_for(&user)
        },
        build,
    ) {
        Ok(updates) => (updates, None),
        Err(disabled) => (None, Some(disabled)),
    };
    // Images an older build blamed for this computer's fault are tried again: a start that
    // fails for the computer's sake now is not blamed on them.
    if let Some(line) = updates.as_ref().and_then(|updates| {
        dsa_host_core::update::service::retry_host_failures(&updates.store, true)
    }) {
        eprintln!("{build}: {line}");
    }
    if let (Some(updates), Some(update)) = (&updates, config.update.clone()) {
        let check = UpdateCheck {
            settings: update,
            updates: updates.clone(),
            store: Arc::clone(&settings),
            build: build.to_string(),
            on_new_image: None,
        };
        let stop = Arc::clone(&stop);
        if let Err(why) = thread::Builder::new()
            .name("dsa-updates".into())
            .spawn(move || run_update_checks(check, &CurlFetch, stop))
        {
            eprintln!("{build}: starting the update check failed: {why}");
        }
    }
    check_raw_system_disk(&config, &user, updates.as_ref(), build);
    let process = VmProcess::default();
    // The Mac's battery, Low Power Mode and sleep, for every Android this agent runs.
    let power = Arc::new(PowerHub::new());
    if let Err(why) = crate::power::watch(Arc::clone(&power), Arc::clone(&stop)) {
        eprintln!("{build}: {why}");
    }
    // The memory log writes a line for each report of the guest's memory, and none while
    // nothing is reported.
    let memory_reports = dsa_host_core::queue::Bell::new();
    power.ring_on_memory_moments(dsa_host_core::memory::LOG_MOMENTS, memory_reports.clone());
    let shared = Arc::new(Shared {
        config: config.clone(),
        user: user.clone(),
        build: build.to_string(),
        updates: updates.clone(),
        settings: Arc::clone(&settings),
        process: process.clone(),
        power,
        stop: stop_signal.clone(),
    });
    let me = local_user();
    let factory = Arc::clone(&shared);
    let androids = Arc::new(PerUser::new(move |name: &str| {
        if name != me {
            return Err(format!(
                "this agent serves {me} only; {name} has an agent of their own"
            ));
        }
        let android = create_android(&factory, name)?;
        apply_settings(&android, factory.settings.get(name).ok(), &factory.build);
        // Root elevation: the computer's switch, and the level of each of the user's apps.
        dsa_host_core::root_elevation::apply(android.as_ref(), factory.settings.as_ref(), name);
        // The install policy the guest's verifier is answered by.
        dsa_host_core::install_policy::apply(android.as_ref(), factory.settings.as_ref());
        Ok(android)
    }));
    let facts = ServiceFacts {
        version: crate::VERSION.into(),
        log_dir: Some(user.logs().to_string_lossy().into_owned()),
        program_updates_available: false,
        // No updater of its own here, so no release channel to follow.
        update_channel_available: false,
        image_updates_available: updates.is_some() && config.update.is_some(),
        android_version: config.first_image.as_ref().map(|i| i.version.clone()),
    };
    let reset_shared = Arc::clone(&shared);
    let reset = dsa_host_core::data_reset::TemplateDataDisk::new(
        {
            let disk = user.disk();
            Box::new(move |_: &str| Ok(disk.clone()))
        },
        Box::new(move |disk: &Path| {
            if disk != reset_shared.user.disk() {
                return Err(format!("{} is not this user's disk", disk.display()));
            }
            dsa_host_core::boot::make_fresh_disk(
                &MacDisks,
                &image_rules(GuestArch::HOST),
                (
                    reset_shared.store(),
                    reset_shared.config.image_dir.as_deref(),
                ),
                Some(&reset_shared.user.image_cache()),
                disk,
                0,
            )
        }),
    )
    .with_beside("image-version");
    let trimmed_vm = process.clone();
    let host_memory: Arc<dyn HostMemory> = Arc::new(MacHostMemory { vm: process });
    let logs_user = user.clone();
    let identity_shared = Arc::clone(&shared);
    let mut service = HostApiService::new(androids.clone(), build)
        .with_data_reset(Arc::new(reset))
        .with_settings(Arc::clone(&settings), facts)
        .with_organization_policy(Arc::clone(&org_policy))
        .with_host_memory(Arc::clone(&host_memory))
        .with_widget_placements(Arc::new(dsa_host_core::widgets::FileWidgetPlacements::new(
            config.settings_dir(&user),
        )))
        .with_host_logs(Arc::new(move |_: &str| {
            vec![
                HostFile {
                    name: "host/dsa-hostd.log".into(),
                    path: logs_user.agent_log(),
                    only_user: None,
                },
                HostFile {
                    name: "host/android-console.log".into(),
                    path: logs_user.console_log(),
                    only_user: None,
                },
                HostFile {
                    name: "host/android-console.1.log".into(),
                    path: logs_user.console_log().with_extension("1.log"),
                    only_user: None,
                },
            ]
        }))
        .with_device_identities(
            Arc::new(FileDeviceIdentities::new(config.settings_dir(&user))),
            Arc::new(move |_: &str| {
                current_image(
                    identity_shared.store(),
                    identity_shared.config.image_dir.as_deref(),
                )
                .ok()
                .and_then(|current| ImageBuild::from_image_dir(&current.dir))
            }),
        )
        // The defaults the settings show are what this Mac says it is now.
        .with_computer_identity(Arc::new(crate::computer_identity::read))
        // An arm64 image runs ARM apps itself and has no default translator; this reports
        // whatever the image says, which for every image this host boots is none.
        .with_default_arm_translation({
            let shared = Arc::clone(&shared);
            Arc::new(move |_: &str| {
                current_image(shared.store(), shared.config.image_dir.as_deref())
                    .ok()
                    .and_then(|current| {
                        dsa_host_core::arm_translation::default_package(&current.dir)
                    })
            })
        });
    // The memory of the user's Android is logged at each report of the guest's memory, as on
    // the other hosts, and not while nothing is reported.
    {
        let androids = androids.clone();
        let (worker_build, stop) = (build.to_string(), stop_signal.clone());
        let reports = memory_reports;
        if let Err(error) = thread::Builder::new()
            .name("dsa-memory-log".into())
            .spawn(move || log_memory(&*androids, &*host_memory, &worker_build, &stop, &reports))
        {
            eprintln!("{build}: starting the memory log failed: {error}");
        }
    }
    // The other hosts empty an idle VM's working set; this one cannot, and the log says why
    // once.
    {
        let androids = androids.clone();
        let (worker_build, stop) = (build.to_string(), stop_signal.clone());
        if let Err(error) = thread::Builder::new()
            .name("dsa-idle-vm-trim".into())
            .spawn(move || {
                let vm = crate::vm_working_set::MacVmWorkingSet { vm: trimmed_vm };
                dsa_host_core::idle_vm_trim::run(&*androids, &vm, &worker_build, &stop)
            })
        {
            eprintln!("{build}: starting the idle VM trim failed: {error}");
        }
    }
    // Google Play, for a user who asks: downloaded from LiteGapps and made ready in the
    // user's own folder.
    service = service.with_gapps(dsa_host_core::gapps::Source::new(
        Arc::new(CurlFetch),
        config.settings_dir(&user).with_file_name("gapps"),
    ));
    // The user's add-ons, on the add-on disk in their folder, which their VM attaches read
    // only. This agent serves its own user alone.
    service = service.with_addon_disks({
        let addons = user.addon_disk();
        Arc::new(move |_: &str| {
            Ok(dsa_host_core::addon_disk::AddonDisk::new(
                &addons,
                dsa_host_core::addon_disk::Format::Raw,
            ))
        })
    });
    if let Some(updates) = &updates {
        // The agent keeps this user's own images, so the choice is theirs alone.
        service = service.with_android_versions(Arc::new(StoreVersions {
            store: Arc::clone(&updates.store),
            notices: Arc::clone(&updates.notices),
            check_now: Arc::clone(&updates.check_now),
            shared_by_users: false,
        }));
        let store = Arc::clone(&updates.store);
        service = service.with_android_version(Arc::new(move || store.installed_version()));
    } else if let Some(disabled) = updates_disabled {
        service = service.with_android_versions(Arc::new(disabled));
    }
    let service = Arc::new(service);
    let served = service.serve(Box::new(listener), stop_signal);
    eprintln!("{build}: stopping Android");
    let grace = Duration::from_secs(config.stop_timeout_secs + 15);
    let not_stopped = dsa_host_core::host_api::UserAndroids::stop_all(&*androids, grace);
    dsa_host_core::disk::left_clean::wait_until_logged(dsa_host_core::disk::left_clean::END_WAIT);
    served
        .map_err(|error| format!("the local API could not take connections any more: {error}"))?;
    if not_stopped.is_empty() {
        Ok(())
    } else {
        Err("Android's VM did not stop".into())
    }
}

/// Where this installation's preset file would be. A preset installer (such as a16) carries installer-preset.json in DSA.app's resources.
fn installer_preset_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok().and_then(|exe| {
        exe.parent()?
            .parent()
            .map(|contents| contents.join("Resources"))
    })
}
