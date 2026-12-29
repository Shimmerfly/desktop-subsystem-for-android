//! The macOS agent: the local API on the user's socket, and the user's Android behind it.
//!
//! One agent runs per user, as that user (see `launchd`), so it serves exactly one user:
//! the socket lives in the user's own DSA folder with mode 0600, and a connection from any
//! other user ID is refused all the same.
//!
//! Android's kernel is a program of this Mac ([`dsa_host_unix::kernel_process`]). What Android asks the agent
//! for (its control channel, its log, KeyMint's root key, adb) comes on Unix sockets that only the
//! running kernel's process gets an answer on. The window manager (`dsa-wm`) and the device lender
//! (`dsa-devices`) listen on sockets of their own in the user's folder, which the kernel's process
//! reaches itself: nothing goes through the agent.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use dsa_host_core::android_api::AndroidService;
use dsa_host_core::android_settings::AndroidOptionsOf;
use dsa_host_core::data_reset::{TemplateDataDisk, UserDataReset};
use dsa_host_core::device_identity::{BootIdentity, FileDeviceIdentities, ImageBuild};
use dsa_host_core::diagnostics::HostFile;
use dsa_host_core::guest_display::{
    boot_density, display_or_smallest, with_display_density, with_display_size,
};
use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::host_api::{PerUser, ServiceFacts, UserAndroid};
use dsa_host_core::host_config::{service_settings_store, HostConfigFile};
use dsa_host_core::hosted_boot::{DATA_FILE, VERSION_EXTENSION};
use dsa_host_core::kernel_boot::{prepare_data_disk, sparse_already};
use dsa_host_core::memory::{log_memory, HostMemory};
use dsa_host_core::power::PowerHub;
use dsa_host_core::root_approval::{ApprovalPrompt, RootApproval};
use dsa_host_core::session::Session;
use dsa_host_core::settings::SettingsStore;
use dsa_host_core::update::current::current_image;
use dsa_host_core::update::restart::ImageRestart;
use dsa_host_core::update::service::{
    follow_waiting_image, open_updates_or_disable, run_update_checks, StoreVersions, UpdateCheck,
    Updates, UpdatingAndroid,
};
use dsa_host_core::update::store::ImageStore;
use dsa_host_core::update::web;
use dsa_host_core::window_manager::{
    Changed, Followed, NotStarted, WindowManagerHost, WindowManagerKeeper,
};
use dsa_host_unix::socket::UnixLocalListener;
use dsa_transport::{Listener, Stop};

use crate::host_config::{MacHostConfig, UserFolders};
use crate::host_memory::MacHostMemory;

pub use crate::host_config::{relay_socket, GRAPHICS_PORTS};

/// The user this agent runs as, as the local API names its callers.
pub fn local_user() -> String {
    format!("uid:{}", dsa_host_unix::socket::current_uid())
}

pub use dsx_memory::host_facts::host::MacFacts;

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
    /// Says when the one that runs ends.
    followed: Followed,
}

impl WindowManagerHost for ProgramWindowManager {
    fn running(&mut self) -> bool {
        if let Some(child) = &mut self.child {
            if matches!(child.try_wait(), Ok(None)) {
                return true;
            }
            self.child = None;
        }
        let Ok(answers) = dsa_transport::socket_path::connect(&self.socket) else {
            return false;
        };
        match dsx_process::link_listener::peer_process(&answers) {
            Ok(process) => self.followed.follow(process),
            Err(why) => eprintln!("window manager: which program it is cannot be told: {why}"),
        }
        true
    }

    fn tell(&mut self, changed: Changed) {
        self.followed.tell(changed);
    }

    fn start(&mut self) -> Result<(), NotStarted> {
        if let Some(target) = &self.launchd {
            // The menu bar item's [Stop all] disables the agent to keep it down; Android
            // starting again by any way (an app opened, [Start]) brings it back.
            let _ = crate::launchd::launchctl(&["enable".to_string(), target.clone()]);
            let process = crate::launchd::kickstart(target).map_err(NotStarted::Failed)?;
            if let Some(process) = process {
                self.followed.follow(process);
            }
            return Ok(());
        }
        let child = Command::new(&self.program).spawn().map_err(|e| {
            let program = self.program.display();
            NotStarted::Failed(format!("the window manager {program} could not start: {e}"))
        })?;
        self.followed.follow(child.id());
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
        followed: Followed::default(),
    })
}

/// Everything the user's Android needs that outlives one call.
struct Shared {
    config: MacHostConfig,
    user: UserFolders,
    build: String,
    /// The image update store, when the configuration names one and it opened.
    updates: Option<Updates>,
    settings: Arc<dyn SettingsStore>,
    /// The Mac's power and sleep, handed to the user's Android.
    power: Arc<PowerHub>,
}

impl Shared {
    /// The store the next boot's image comes from, if there is one.
    fn store(&self) -> Option<&ImageStore> {
        self.updates.as_ref().map(|updates| updates.store.as_ref())
    }
}

/// Gives the user's Android, in `session`, the Mac's administrator, whom `prompt` asks, its power,
/// its displays and the image updates, and returns it as the local API serves it. `image_restart`
/// is the one its boots say their image to.
fn serve_user(
    session: Arc<Session>,
    shared: &Shared,
    name: &str,
    prompt: Arc<dyn ApprovalPrompt>,
    image_restart: Arc<ImageRestart>,
) -> Arc<dyn UserAndroid> {
    // Android's display grows to the monitors connected as a window opens.
    session.set_monitor_source(Arc::new(crate::display_power::connected_monitors));
    // An app's root request that needs the administrator is asked through macOS's own
    // administrator dialog, by the levels in the user's settings.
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
    // The guest's battery follows the Mac's, and its data is on disk before the Mac sleeps.
    shared.power.attach(&session);
    // The guest's display refreshes as fast as the Mac's fastest display, and at 60 Hz in Low
    // Power Mode, which comes with the power.
    let tmp = shared.user.tmp();
    let followed = session.follow_monitor_refresh(tmp.clone(), move || {
        dsa_host_core::guest_refresh::read_record(&tmp)
    });
    if let Err(why) = followed {
        eprintln!("display: cannot follow the displays' refresh rate: {why}");
    }
    match &shared.updates {
        None => session as Arc<dyn UserAndroid>,
        Some(updates) => {
            let android = Arc::new(UpdatingAndroid {
                session,
                store: Arc::clone(&updates.store),
                notices: Arc::clone(&updates.notices),
                boot_timeout: updates.boot_timeout,
                trial_running: Arc::clone(&updates.trial_running),
                rollback: Default::default(),
                image_restart,
                check_now: Arc::clone(&updates.check_now),
            });
            // An image downloaded while the user's Android runs is applied by restarting it.
            follow_waiting_image(&android);
            android as Arc<dyn UserAndroid>
        }
    }
}

/// Takes the calling thread to the Mac's background band (lowest CPU and I/O priority) for as
/// long as it runs: the copy of the system disk is made without slowing the user's work.
fn lower_this_thread() -> Result<(), String> {
    /// `PRIO_DARWIN_THREAD` and `PRIO_DARWIN_BG`, which macOS's headers give.
    const PRIO_DARWIN_THREAD: libc::c_int = 3;
    const PRIO_DARWIN_BG: libc::c_int = 0x1000;
    // SAFETY: plain values; it changes this thread alone.
    if unsafe { libc::setpriority(PRIO_DARWIN_THREAD, 0, PRIO_DARWIN_BG) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

/// macOS's administrator dialog, in the language the rest of DSA on this Mac shows.
fn administrator_prompt(user: &UserFolders) -> Arc<dyn ApprovalPrompt> {
    Arc::new(
        crate::root_approval::AuthorizationPrompt::new(
            crate::root_approval::SecurityAuthorization,
            user.boot_dir().join("prompt-icons"),
        )
        .in_language_of(crate::ui_language::current),
    )
}

/// What this host tells the user about a late boot that no other host would.
const BOOT_WORDS: dsa_host_core::boot_signs::BootWords<'static> =
    dsa_host_core::boot_signs::BootWords {
        renderer_note: "The renderer (dsa-gfx) is started by DSA's window manager (dsa-wm), which \
                        must run in your login session; its log is in DSA's logs folder.",
        start_over: "run `dsa stop` and move",
    };

/// Where the user's adb keeps its public key.
fn adb_key_files() -> Vec<PathBuf> {
    dsa_host_core::adb_keys::key_files(
        &user_folders().home,
        std::env::var_os("ANDROID_USER_HOME")
            .map(PathBuf::from)
            .as_deref(),
    )
}

/// The user's Android, whose kernel is a program of this Mac (`kernel_process` in the
/// configuration), with its session and everything the agent serves it.
fn create_android(shared: &Shared, name: &str) -> Result<Arc<dyn UserAndroid>, String> {
    use dsa_host_core::direct_mapped_disk::{worker::DirectMappedImages, Store};
    use dsa_host_unix::kernel_link::{place, KernelLinkListener};
    use dsa_host_unix::kernel_process::{
        links, names, KernelBoot, KernelLauncher, KernelSetup, APP_AUDIO, KERNEL_MEMORY,
        LISTENING_PORTS, SERVICE_DEVICES,
    };
    let (config, user) = (&shared.config, &shared.user);
    let process = config.kernel_process()?;
    let build = &shared.build;
    // The uncompressed copy of the image's system disk the kernel boots from, made in the
    // background after the image was installed or downloaded, and checked.
    let images = {
        let store = shared.updates.as_ref().map(|u| Arc::clone(&u.store));
        let log_build = build.clone();
        DirectMappedImages::start(
            Store::new(user.kernel_disks()),
            dsa_host_core::direct_mapped_disk::worker::current_image(
                store,
                config.image_dir.clone(),
            ),
            Box::new(lower_this_thread),
            Arc::new(move |line: &str| eprintln!("{log_build}: {line}")),
        )
    };
    if let Some(updates) = &shared.updates {
        images.keep_only_copies(&updates.store);
    }
    let image_restart = Arc::<ImageRestart>::default();
    let next_boot = dsa_host_core::kernel_boot::HostedBoot {
        id: name.to_string(),
        store: shared.updates.as_ref().map(|u| Arc::clone(&u.store)),
        image_restart: Arc::clone(&image_restart),
        configured: config.image_dir.clone(),
        rules: config.image_rules(process),
        images,
        verifier: dsa_host_core::verified_boot::Verifier::built_in(Some(
            user.kernel_disk().with_file_name("verified-boot.json"),
        )),
        user_disks: user.kernel_disk(),
        addon_disk: dsa_host_core::addon_disk::AddonDisk::of_user(
            user.addon_disk(),
            dsa_host_core::addon_disk::Format::Raw,
        ),
        data_disk_size_gb: config.data_disk_size_gb,
        // APFS makes a file sparse as it is made.
        make_sparse: sparse_already,
        volume_bytes: dsa_host_unix::paths::volume_bytes,
    };
    eprintln!("{}", next_boot.verifier.describe_key());
    let (settings, owner) = (Arc::clone(&shared.settings), name.to_string());
    let identity = BootIdentity::new(
        Arc::new(FileDeviceIdentities::new(config.settings_dir(user))),
        name,
        Arc::new(crate::computer_identity::read),
    );
    let boot_identity = Arc::clone(&identity);
    let boot = Box::new(move || {
        let image = next_boot.boot()?;
        let initrd = image
            .initrd
            .clone()
            .ok_or_else(dsa_host_core::start_failure::no_initrd)?;
        let dir = initrd.parent().map(Path::to_path_buf).unwrap_or_default();
        // The guest sees this Mac's memory and processors as its own: the kernel takes pages
        // from the Mac only as Android uses them, so all of it is offered unless the user set a
        // limit.
        let memory_kb =
            dsx_memory::host_facts::HostFacts::physical_memory_kb(&MacFacts).unwrap_or(0);
        let memory_mb = dsa_host_core::kernel_launch::user_memory_mb(&*settings, &owner, memory_kb);
        let monitors = crate::display_power::connected_monitors();
        let cmdline = with_display_size(&image.cmdline, display_or_smallest(monitors.as_deref()));
        let cmdline = with_display_density(
            &cmdline,
            boot_density(crate::display_power::main_display_dpi()),
        );
        let bootconfig = image.bootconfig
            + &dsa_host_core::bootconfig::for_boot(
                &*settings,
                &owner,
                Some(dir.as_path()),
                &image.addons,
                &MacFacts,
                &crate::devices::settings::languages_at_start(),
            )
            + &dsa_host_core::adb_keys::bootconfig(&adb_key_files());
        Ok(KernelBoot {
            kernel: image.kernel,
            initrd,
            cmdline,
            version: image.version,
            memory_mb,
            processors: u32::try_from(dsx_kernel::processors::count()).unwrap_or(u32::MAX),
            folders: image.folders,
            bootconfig,
            // The user's device identity on this Mac, read again at each start.
            properties: Some(
                boot_identity.boot_properties(ImageBuild::from_image_dir(&dir).as_ref()),
            ),
        })
    });
    let served = user.kernel_links();
    let launcher = KernelLauncher::new(
        KernelSetup {
            id: name.to_string(),
            // The agent runs as the user whose Android it is.
            account: None,
            program: process.program.clone(),
            console_log: user.console_log(),
            words: BOOT_WORDS,
            boot_dir: user.boot_dir(),
            // The agent is the user's own program, as the kernel is: no service of the Mac's.
            links: links(
                &served,
                false,
                |_, port| relay_socket(user, port),
                &user.relay_dir(),
            ),
            link_folders: vec![served.clone(), user.relay_dir()],
            names: names(&served),
            // To the kernel the service is the agent, which started it: no other program of the
            // user's opens this one.
            log_reader: dsa_host_unix::log_reader::LogReaderPlace {
                folder: served.clone(),
                keeper: dsx_kernel::links::Keeper::Service,
            },
            reads: Vec::new(),
            sockets: Vec::new(),
            as_user: None,
        },
        boot,
    )
    .with_offers(user.shared_folders())
    .with_data_disk_key(Box::new(|| {
        let keys: Arc<dyn dsa_host_core::host_keys::HostKeyStore> =
            Arc::new(crate::keychain::KeychainKeys);
        let root = dsa_host_core::keymint_root::root_key(&keys)?;
        Ok(dsa_host_core::data_disk::data_disk_key(&root))
    }));
    let launcher = match window_manager(config) {
        Some(window_manager) => {
            let keeper = WindowManagerKeeper::new(window_manager, dsa_host_core::IDENTITY);
            launcher.with_prerequisite(Box::new(keeper))
        }
        None => launcher,
    };
    let (kernel, orders) = (launcher.kernel_process(), launcher.orders());
    let log_signs = launcher.log_signs();
    // The agent's sockets, which take the connections of the running kernel alone.
    let mut listeners = std::collections::HashMap::new();
    for (device, form) in SERVICE_DEVICES {
        let listener = KernelLinkListener::bind(&place(&served, device), form, kernel.clone())
            .map_err(|why| format!("Android's {device} cannot be served: {why}"))?;
        listeners.insert(device, Box::new(listener) as Box<dyn Listener>);
    }
    let mut take = |device: &str| {
        listeners
            .remove(device)
            .expect("every device of the agent has its listener")
    };
    let session_config = config.session_config();
    let handshake = ControlHandshake::new(build, session_config.connect_timeout);
    let session = Session::new(
        launcher,
        take(dsa_host_core::device_names::CONTROL),
        handshake,
        session_config,
    );
    session.serve_log_port(take(dsa_host_core::device_names::LOG), build);
    // The shells of the user's terminal, each on a connection of its own.
    session.serve_shells(take(dsa_host_core::device_names::SHELL), build);
    session.set_device_name_source(Arc::new(move || identity.device_name()));
    crate::host_services::serve(
        &session,
        &user_folders().home,
        take(dsa_host_core::device_names::KEYMINT),
        build,
        &config.settings_dir(user),
        name,
    );
    // adb's connections come from the guest, as the kernel opens them for developer mode.
    let links = dsa_host_core::adb_links::AdbLinks::start(take(dsa_host_core::device_names::ADB))
        .map_err(|why| format!("adb's connections cannot be taken: {why}"))?;
    session.set_adb_connect(Arc::new(move |_| links.take(Duration::from_secs(5))));
    // The user's adb key as it is when adb connects: adb may have made it since Android started.
    session.set_adb_key(Arc::new(|| {
        dsa_host_core::adb_keys::current(&adb_key_files())
    }));
    session.set_adb_server(crate::adb_discovery::adb_server());
    session.set_adb_server_starts(crate::adb_discovery::adb_server_starts());
    session.set_adb_advertise(crate::adb_discovery::advertiser());
    // macOS asks the user which program may open their folders, and the window manager is that one:
    // it opens their files for the kernel, and no file server is in between.
    let process = kernel.clone();
    session.share_held_folders(dsa_host_core::file_share::LOCATION.to_owned(), move |id| {
        process.is(id)
    });
    // Its apps' connections are this Mac's own, so Android shows them the same one.
    if let Err(why) = session.follow_host_connection(name) {
        eprintln!("{name}: Android cannot show this Mac's connection: {why}");
    }
    // The kernel's process plays each app's sound as that app, and hears from here which app
    // each output plays.
    session.serve_app_audio_player(take(APP_AUDIO), build);
    // The network page shows where Android's apps listen, which the kernel's process says.
    session.serve_listening_ports(take(LISTENING_PORTS), build);
    // It says too, when the user's memory is counted, what Android's memory is.
    session.serve_kernel_memory(take(KERNEL_MEMORY), build, name);
    // How fast Android works follows its power HAL's hints and the user's input: the kernel's
    // process hears each change, and has the host treat Android's processes so.
    let hints = session.watch_power_hints();
    let user_name = name.to_string();
    if let Err(error) = std::thread::Builder::new()
        .name("dsa-guest-power".into())
        .spawn(move || {
            dsa_host_core::power_hints::follow(hints, &user_name, |wanted| {
                orders.work(wanted.into())
            })
        })
    {
        eprintln!("{name}: power: cannot follow Android's power hints: {error}");
    }
    // A Mac that does not give programs its hypervisor cannot start Android at all: the status
    // says so before the user's first start is refused for it.
    if let Some(why) = dsa_host_unix::kernel_process::cannot_run() {
        session.report_host_unready(&why);
    }
    let session = Arc::new(session);
    // What Android's log shows while it boots, for the reason of a boot that is late.
    let (watched, user_name) = (Arc::downgrade(&session), name.to_string());
    if let Err(error) = std::thread::Builder::new()
        .name("dsa-boot-signs".into())
        .spawn(move || dsa_host_core::boot_signs::watch_boot_signs(watched, log_signs))
    {
        eprintln!("{user_name}: guest log: cannot read Android's boot for its problems: {error}");
    }
    let prompt = administrator_prompt(user);
    Ok(serve_user(session, shared, name, prompt, image_restart))
}
/// The user's own folders, shared with their Android. The agent runs as the user, so the
/// file system checks each access against the user's own rights.
fn user_folders() -> crate::devices::shared_folders::MacFolders {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    crate::devices::shared_folders::MacFolders { home }
}

/// Puts an empty disk in place of the user's, the way a new user's is made: the kernel makes its
/// file system at the next start.
struct KernelDiskReset {
    /// The folder of the user's disk.
    folder: PathBuf,
    size_gb: u32,
}

impl UserDataReset for KernelDiskReset {
    fn replace_disk(&self, user: &str) -> Result<(), String> {
        let disk = self.folder.join(DATA_FILE);
        // What the disk's files held is beside it, and goes with it.
        if self.folder.is_dir() {
            dsa_host_core::hosted_boot::erase_user_disk(&self.folder)?;
        }
        let (folder, size_gb) = (self.folder.clone(), self.size_gb);
        TemplateDataDisk::new(
            Box::new(move |_: &str| Ok(disk.clone())),
            Box::new(move |disk: &Path| {
                let volume = dsa_host_unix::paths::volume_bytes(disk)?;
                prepare_data_disk(&folder, size_gb, volume, sparse_already).map(|_| ())
            }),
        )
        .with_beside(VERSION_EXTENSION)
        .replace_disk(user)
    }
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
    dsa_host_core::android_api::session_part(android.as_ref()).links_in_android(
        settings
            .as_ref()
            .is_some_and(|s| s.android().links_in_android),
    );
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
    dsa_host_core::android_api::session_part(android.as_ref()).adb_auto_connect(
        settings
            .as_ref()
            .is_none_or(|s| s.android().adb_auto_connect),
    );
    if let Some(settings) = settings.as_ref().filter(|s| s.android().developer_mode) {
        if let Err(why) = dsa_host_core::android_api::session_part(android.as_ref())
            .developer_mode(true, settings.android().adb_port)
        {
            eprintln!("{build}: developer mode: {why}");
        }
    }
}

/// Removes from the user's DSA folder what only the VM of earlier releases used: its pstore and zram
/// backing disks, and the raw copies of the images' disks. Returns a line for each thing removed,
/// and for each that stays and why. The disk of that VM is not among them: it holds the user's
/// data, and this version neither reads nor removes it.
fn remove_vm_leftovers(user: &UserFolders) -> Vec<String> {
    dsa_host_core::vm_leftovers::remove(user.vm_leftovers())
}

/// Where the Terminal app's profiles go, in the user's own DSA folder.
pub fn terminal_profiles_folder(home: &std::path::Path) -> std::path::PathBuf {
    home.join("Library/Application Support/DSA/Terminal Profiles")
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
    if let Err(why) = config.kernel_process() {
        eprintln!("{build}: {why}");
    }
    for note in remove_vm_leftovers(&user) {
        eprintln!("{build}: {note}");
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
    let org_policy = dsa_host_core::org_policy::OrganizationPolicy::follow(
        &dsa_host_core::android_policy::ENTRIES,
        Arc::new(crate::org_policy::ManagedPreferences),
    );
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
    // The Terminal app's profile, named after the installed Android's version, as a `.terminal`
    // file in the user's DSA folder: written now and again when the image store records another
    // version. The menu bar item opens it.
    {
        let write = {
            let (folder, build) = (terminal_profiles_folder(home), build.to_string());
            move |major: Option<u32>| {
                let written = std::env::current_exe()
                    .map_err(|e| e.to_string())
                    .and_then(|exe| {
                        let dsa = exe.with_file_name("dsa").display().to_string();
                        let profile =
                            dsa_host_core::terminal::android_profile(&dsa, "", "~", major);
                        dsa_host_core::terminal::host::write_in(
                            &folder,
                            std::slice::from_ref(&profile),
                        )
                    });
                if let Err(why) = written {
                    eprintln!("{build}: terminal profiles: could not write them ({why})");
                }
            }
        };
        match &updates {
            Some(updates) => {
                if let Err(why) = updates.store.follow_installed_android(write) {
                    eprintln!("{build}: terminal profiles: the version could not be read ({why})");
                }
            }
            None => write(None),
        }
    }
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
        };
        let stop = stop_signal.clone();
        if let Err(why) = thread::Builder::new()
            .name("dsa-updates".into())
            .spawn(move || run_update_checks(check, &web(crate::VERSION), &stop))
        {
            eprintln!("{build}: starting the update check failed: {why}");
        }
    }
    // The Mac's battery, Low Power Mode and sleep, for every Android this agent runs.
    let power = Arc::new(PowerHub::new(dsa_host_core::IDENTITY.guest));
    if let Err(why) = crate::power::watch(Arc::clone(&power), Arc::clone(&stop)) {
        eprintln!("{build}: {why}");
    }
    // And each setting of its clock, which Foundation tells.
    let _clock_watch = {
        let power = Arc::clone(&power);
        crate::power::watch_clock(move |before, after| {
            power.host_clock_changed(before, after);
        })
        .inspect_err(|why| eprintln!("{build}: Android will not hear when the clock is set: {why}"))
        .ok()
    };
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
        power,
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
        dsa_host_core::root_elevation::apply(
            dsa_host_core::android_api::session_part(android.as_ref()),
            factory.settings.as_ref(),
            name,
        );
        // The ports of their apps they opened at this computer's localhost.
        dsa_host_core::localhost_ports::follow(
            dsa_host_core::android_api::session_part(android.as_ref()),
            &factory.settings,
            name,
        );
        // The install policy the guest's verifier is answered by.
        dsa_host_core::install_policy::apply(
            dsa_host_core::android_api::session_part(android.as_ref()),
            factory.settings.as_ref(),
        );
        Ok(android)
    }));
    let facts = ServiceFacts {
        version: crate::VERSION.into(),
        log_dir: Some(user.logs().to_string_lossy().into_owned()),
        program_updates_available: false,
        // No updater of its own here, so no release channel to follow.
        update_channel_available: false,
        image_updates_available: updates.is_some() && config.update.is_some(),
        guest_version: config.first_image.as_ref().map(|i| i.version.clone()),
    };
    let reset = KernelDiskReset {
        folder: user.kernel_disk(),
        size_gb: config.data_disk_size_gb,
    };
    let host_memory: Arc<dyn HostMemory> = Arc::new(MacHostMemory);
    let logs_user = user.clone();
    let logs_home = home.to_path_buf();
    let identity_shared = Arc::clone(&shared);
    let mut service = dsa_host_core::android_api::service(androids.clone(), build)
        .with_data_reset(Arc::new(reset))
        // `dsa logcat` reads logd through Android's kernel where it is a program of this host:
        // the service connects, and passes the connection on.
        .with_log_readers(Arc::new(dsa_host_unix::log_reader::pass_log_reader))
        .with_settings(Arc::clone(&settings), facts)
        .with_organization_policy(Arc::clone(&org_policy))
        .with_host_memory(Arc::clone(&host_memory))
        .with_widget_placements(Arc::new(dsa_host_core::widgets::FileWidgetPlacements::new(
            config.settings_dir(&user),
        )))
        .with_host_logs(Arc::new(move |_: &str| {
            let console_log = logs_user.console_log();
            let logs = dsa_host_core::console_log::diagnostic_files(&console_log);
            (logs.into_iter())
                .chain([("host/dsa-hostd.log", logs_user.agent_log())])
                .map(|(name, path)| HostFile::open(name, &path, None))
                // What is kept of the boots that ended, and macOS' own reports of the programs
                // that ended wrongly.
                .chain(dsa_host_unix::kernel_process::records(&console_log, None).files())
                .chain(dsa_host_core::crash_record::system_reports(&logs_home))
                .collect()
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
    // Google Play, for a user who asks: downloaded from LiteGapps and made ready in the
    // user's own folder.
    service = service.with_gapps(dsa_host_core::gapps::Source::new(
        Arc::new(web(crate::VERSION)),
        config.settings_dir(&user).with_file_name("gapps"),
    ));
    // microG updates itself in the turns of the update checks.
    if let Some(updates) = &updates {
        service = service.with_update_turns(Arc::clone(&updates.turns));
    }
    // The user's add-ons, on the add-on disk in their folder. This agent serves its own user
    // alone.
    service = service.with_addon_disks({
        let addons = user.addon_disk();
        Arc::new(move |_: &str| {
            Ok(dsa_host_core::addon_disk::AddonDisk::of_user(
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
        service = service.with_guest_version(Arc::new(move || store.installed_version()));
    } else if let Some(disabled) = updates_disabled {
        service = service.with_android_versions(Arc::new(disabled));
    }
    let service = Arc::new(service);
    let served = service.serve(Box::new(listener), stop_signal);
    eprintln!("{build}: stopping Android");
    let grace = Duration::from_secs(config.stop_timeout_secs + 15);
    let not_stopped = dsa_host_core::host_api::UserGuests::stop_all(&*androids, grace);
    served
        .map_err(|error| format!("the local API could not take connections any more: {error}"))?;
    if not_stopped.is_empty() {
        Ok(())
    } else {
        Err("Android did not stop".into())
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use dsa_host_core::root_approval::{ApprovalRequest, PromptAnswer};
    use dsa_host_core::settings::MemorySettings;
    use dsa_host_core::test_guest::TestGuest;
    use dsa_protocol::auth::BootSecret;

    struct NoGuest;

    impl TestGuest for NoGuest {
        fn start(&mut self, _: &BootSecret) -> Result<(), String> {
            Err("this test starts no Android".into())
        }
        fn stop(&mut self, _: Duration) -> Result<(), String> {
            Ok(())
        }
    }

    /// An administrator who approves, and counts how often they were asked.
    #[derive(Default)]
    struct Administrator(Mutex<u32>);

    impl ApprovalPrompt for Administrator {
        fn ask(&self, _: &ApprovalRequest, _: Duration) -> PromptAnswer {
            *self.0.lock().unwrap() += 1;
            PromptAnswer::Approved
        }

        fn withdraw(&self, _: &dsa_host_core::root_approval::ApprovalRequest) {}

        fn check_owner(
            &self,
            _: &dsa_host_core::root_approval::ApprovalRequest,
            _: std::time::Duration,
        ) -> dsa_host_core::root_approval::PromptAnswer {
            dsa_host_core::root_approval::PromptAnswer::Unavailable(
                "this test asks no owner".into(),
            )
        }

        fn withdraw_owner_check(&self, _: &dsa_host_core::root_approval::ApprovalRequest) {}

        fn owner(&self) -> Option<dsa_host_core::root_approval::Account> {
            None
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dsa-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn fr35_android_on_the_kernel_process_asks_the_macs_administrator_for_root() {
        let root = scratch("root-approval");
        let config = MacHostConfig::parse(r#"{"image_dir": "/tmp/image"}"#).unwrap();
        let session_config = config.session_config();
        let control = dsa_host_unix::kernel_link::KernelLinkListener::bind(
            &root.join("c"),
            dsa_host_unix::kernel_link::Form::Messages,
            dsa_host_unix::kernel_link::KernelProcess::default(),
        )
        .unwrap();
        let session = Arc::new(Session::new(
            NoGuest,
            Box::new(control) as Box<dyn Listener>,
            ControlHandshake::new("test", session_config.connect_timeout),
            session_config,
        ));
        let shared = Shared {
            config,
            user: UserFolders { root: root.clone() },
            build: "test".into(),
            updates: None,
            settings: Arc::new(MemorySettings::default()),
            power: Arc::new(PowerHub::new("Android")),
        };
        let administrator = Arc::new(Administrator::default());
        // Without this the session answers every request that nobody can be asked.
        assert!(session.approve_owner_mode().is_err());
        let _android = serve_user(
            Arc::clone(&session),
            &shared,
            "uid:501",
            Arc::clone(&administrator) as Arc<dyn ApprovalPrompt>,
            Default::default(),
        );
        session
            .approve_owner_mode()
            .expect("the administrator approved");
        assert_eq!(*administrator.0.lock().unwrap(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn fr31_a_reset_empties_the_kernels_disk() {
        let folder = scratch("disk-reset").join("kernel-disk");
        std::fs::create_dir_all(folder.join("contents")).unwrap();
        let disk = folder.join(DATA_FILE);
        std::fs::write(&disk, "the user's apps").unwrap();
        std::fs::write(folder.join("contents").join("1"), "a file's bytes").unwrap();
        std::fs::write(disk.with_extension(VERSION_EXTENSION), "17").unwrap();
        let reset = KernelDiskReset {
            folder: folder.clone(),
            size_gb: 1,
        };
        reset.replace_disk("uid:501").unwrap();
        let volume = dsa_host_unix::paths::volume_bytes(&disk).unwrap();
        assert_eq!(
            std::fs::metadata(&disk).unwrap().len(),
            dsa_host_core::hosted_boot::data_disk_bytes(1, volume)
        );
        let mut start = [1u8; 16];
        std::io::Read::read_exact(&mut std::fs::File::open(&disk).unwrap(), &mut start).unwrap();
        assert_eq!(start, [0; 16]);
        assert!(!folder.join("contents").join("1").exists());
        assert!(!disk.with_extension(VERSION_EXTENSION).exists());
        std::fs::remove_dir_all(folder.parent().unwrap()).unwrap();
    }

    #[test]
    fn nfr9_what_only_the_vm_used_goes_and_the_vms_disk_stays() {
        let root = scratch("vm-leftovers");
        let user = UserFolders { root: root.clone() };
        for path in user.vm_leftovers() {
            match path.extension() {
                None => std::fs::create_dir_all(&path).unwrap(),
                Some(_) => std::fs::write(&path, "a VM's").unwrap(),
            }
        }
        std::fs::write(user.vm_disk(), "the user's data").unwrap();
        assert_eq!(remove_vm_leftovers(&user).len(), user.vm_leftovers().len());
        assert!(user.vm_leftovers().iter().all(|path| !path.exists()));
        assert!(user.vm_disk().exists());
        assert!(remove_vm_leftovers(&user).is_empty(), "a second start");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
