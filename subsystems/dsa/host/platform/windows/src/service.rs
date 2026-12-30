//! The DSA service: the local API on a named pipe, and one Android per user behind it, each
//! with its kernel as a program of this host (`crate::kernel_process`).
//!
//! `dsa-hostd` runs this in the foreground (`serve`) or as a Windows service (`service`).
//! Each caller's SID, as Windows reports it for the pipe connection, picks the Android: the
//! first request of a user creates their session, and every later one reaches the same session.
//!
//! With `images_dir`, every Android boots the image the update store calls current, and with
//! `update` a background thread checks the signed release list and downloads new images.
//! The next start of a user's Android boots a new image on trial and goes back to the
//! previous one when it does not finish booting; users are told through the local API.
//!
//! With `update.program_list_url`, another thread checks the signed program list and
//! downloads a newer setup file, and runs it once no user's Android is running, or at
//! once on `dsa update`. Setup stops this service and starts the new one, which tells the
//! users how the update went.
//!
//! Android cannot boot without the renderer in the user's window manager, so with
//! `keep_window_manager` each user's Android waits for it: the service starts it in the user's
//! session when their Android starts, and again if it dies (`window_manager`).
//!
//! The settings users change from the settings app live in the service's own folder
//! (`settings_dir`). Turning either kind of update off there stops the checks while the
//! service runs; the render GPU is for each user's window manager, which asks for it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::android_api::AndroidService;
use dsa_host_core::android_settings::AndroidOptionsOf;
use dsa_host_core::backup::FileAccess;
use dsa_host_core::device_identity::{BootIdentity, FileDeviceIdentities, ImageBuild};
use dsa_host_core::device_names as device;
use dsa_host_core::diagnostics::HostFile;
use dsa_host_core::direct_mapped_disk::DirectMappedImages;
use dsa_host_core::first_boot::FirstBoot;
use dsa_host_core::guest_display::{display_or_smallest, with_display_density, with_display_size};
use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::host_api::{PerUser, ServiceFacts, UserAndroid, UserGuests};
use dsa_host_core::host_config::{updates_config, HostConfigFile};
use dsa_host_core::input_trace::guest_traces_input;
use dsa_host_core::memory::{log_memory, HostMemory};
use dsa_host_core::power::PowerHub;
use dsa_host_core::session::Session;
use dsa_host_core::settings::SettingsStore;
use dsa_host_core::update::current::current_image;
use dsa_host_core::update::program_service::{
    ProgramStatus, ProgramUpdates, Timing, WithProgramStatus,
};
use dsa_host_core::update::restart::ImageRestart;
pub use dsa_host_core::update::service::Updates;
use dsa_host_core::update::service::{
    follow_waiting_image, open_updates_or_disable, run_update_checks, StoreVersions, UpdateCheck,
    UpdatingAndroid,
};
use dsa_host_core::update::store::ImageStore;
use dsa_host_core::update::web;
use dsa_host_core::window_manager::WindowManagerKeeper;
use dsa_transport::Stop;
use dsx_files::guest_view::Guests as GuestFiles;
use dsx_files::user_rights::Rights;

use crate::app_programs::ends::AppEnds;
use crate::compositor::log::PerformanceCounterClock;
use crate::guest_address;
use crate::guest_listener::GuestBoundListener;
use crate::host_config::{local_app_data, HostConfig, UserGuest};
use crate::host_memory::WindowsHostMemory;
use crate::kernel_process::KernelGuest;
use crate::monitors::{recorded_density, recorded_display};
use crate::pipe::{NamedPipeListener, DEFAULT_PIPE_SDDL};
use crate::render_gpu::previous_render_gpu;
use crate::setup::SetupInstaller;
use crate::window_manager::UserWindowManager;
use dsa_host_core::addon_disk::{AddonDisk, Format};
use dsa_host_core::clock_trace::ClockTrace;
use dsa_host_core::crash_record::Records;

/// Gives back the service's free heap memory and empties its working set once each time the
/// user's Android settles stopped (as [`Presence`] says), until the session is gone. What the
/// service needs again faults back in; nothing a running Android uses is touched, since none
/// runs.
///
/// The thread sleeps until the session changes state, which the session rings where it
/// changes it, or until the stop settles; the session rings once more as it goes away.
///
/// [`Presence`]: dsa_host_core::android_presence::Presence
fn trim_while_stopped(session: std::sync::Weak<Session>) {
    let changed = dsa_host_core::queue::Bell::new();
    match session.upgrade() {
        Some(session) => session.ring_on_change(&changed),
        None => return,
    }
    let mut seen = 0;
    let mut presence = dsa_host_core::android_presence::Presence::new();
    loop {
        let Some(session) = session.upgrade() else {
            return;
        };
        presence.observe(Some(session.state()), Instant::now());
        drop(session);
        if presence.release_due(Instant::now()) {
            crate::compositor::trim::give_back_minimized();
        }
        changed.wait_until(&mut seen, presence.release_at());
    }
}

/// Sizes the guest's display for the monitors the user's session recorded, and gives it the
/// main monitor's density, which every app starts at. This process runs in session 0 and
/// cannot see them itself. Without a record the display is the smallest square, so a window
/// can still be taller than the image's default display, at the density of a 100% monitor.
fn follow_monitors(guest: &mut KernelGuest, sid: &str) {
    let dir = crate::paths::user_root_of(sid)
        .ok()
        .map(|root| root.dir().to_path_buf());
    let display = dir.as_deref().and_then(recorded_display);
    let size = display.unwrap_or_else(|| display_or_smallest(None));
    guest.kernel_cmdline = with_display_size(&guest.kernel_cmdline, size);
    let density = match dir.as_deref() {
        Some(dir) => recorded_density(dir),
        None => dsa_host_core::guest_display::boot_density(None),
    };
    guest.kernel_cmdline = with_display_density(&guest.kernel_cmdline, density);
}

/// Where what stays of each boot of `sid`'s Android is kept. A dump holds what the user's apps
/// held, so it is with their data: in the machine's folder for them, which they read and no
/// other user, when their Android disk is in their profile, else near it.
fn crash_folder(config: &HostConfig, sid: &str) -> Result<PathBuf, String> {
    let user = config.user_guest(sid).map_err(|why| why.to_string())?;
    match user.disk_in_profile {
        true => Ok(config.machine_root().user_crash_dir(sid)),
        false => (user.android_disk.parent())
            .map(|folder| folder.join("crash"))
            .ok_or_else(|| "the user's disk is in no folder".to_owned()),
    }
}

/// The host's logs that go in `sid`'s diagnostics: the service's own (without the lines about
/// other users), the console of that user's Android, and the logs of the processes in their
/// session. Never another user's.
pub fn host_logs_of(config: &HostConfig, sid: &str) -> Vec<HostFile> {
    let mut files = Vec::new();
    // Each host log with the older copy it moved aside to when it grew too large
    // (dsa_host_core::log_file).
    let with_old_copy = |name: &str, path: PathBuf| {
        [
            (name.to_string(), path.clone()),
            (
                dsa_host_core::log_file::old_copy_name(name),
                dsa_host_core::console_log::old_copy_path(&path),
            ),
        ]
    };
    if let Some(log) = &config.log_file {
        for (name, path) in with_old_copy("host/dsa-hostd.log", log.clone()) {
            files.push(HostFile::open(name, &path, Some(sid.to_string())));
        }
    }
    let user_root = crate::paths::user_root_of(sid).ok();
    let theirs = |path: &Path| {
        (user_root.as_ref()).is_some_and(|root| crate::safe_fs::is_below(path, root.dir()))
    };
    let open = |name: String, path: &Path| match theirs(path) {
        true => HostFile {
            name,
            file: open_as(sid, path),
            only_user: None,
        },
        false => HostFile::open(name, path, None),
    };
    if let Ok(user) = config.user_guest(sid) {
        for (name, path) in dsa_host_core::console_log::diagnostic_files(&user.console.path) {
            files.push(open(name.into(), &path));
        }
    }
    if let Ok(folder) = crash_folder(config, sid) {
        files.extend(Records::new(folder, None).files_opened_by(open));
    }
    if let Some(root) = &user_root {
        let logs = with_old_copy("host/dsa-wm.log", root.window_manager_log())
            .into_iter()
            .chain(with_old_copy(
                "host/dsa-app-window.log",
                root.app_window_log(),
            ))
            .chain([(
                "host/renderer-color-buffers.txt".to_string(),
                root.renderer_color_buffers(),
            )]);
        for (name, path) in logs {
            files.push(open(name, &path));
        }
    }
    files
}

/// Opens the file at `path`, in the folder of the user `sid`, to read it for them: with their own
/// rights, or one they may read when they are not signed in. A link or a file with another name is
/// refused.
fn open_as(sid: &str, path: &Path) -> std::io::Result<std::fs::File> {
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_DATA;
    let open = || crate::safe_fs::open_to_read(path);
    let opened = crate::safe_fs::as_user(sid, open).unwrap_or_else(|_| {
        let Some(file) = open()? else {
            return Ok(None);
        };
        match Rights::of(sid)?.allow(&file, FILE_READ_DATA)? {
            true => Ok(Some(file)),
            false => Err(format!("{sid} may not read {}", path.display())),
        }
    });
    match opened {
        Ok(Some(file)) => Ok(file),
        Ok(None) => Err(std::io::ErrorKind::NotFound.into()),
        Err(why) => Err(std::io::Error::other(why)),
    }
}

/// The system services the host gives the user's Android: the backup of its apps' data in
/// `<profile>\DSA Backup`, passkeys (checked here, made and used by Windows Hello in the user's
/// desktop session, which watches for them) and the root key of its KeyMint on its own port.
/// The backup key and the KeyMint root key are sealed in the user's DSA folder
/// (`%LOCALAPPDATA%\DSA\keys`), never on the guest's disk; the KeyMint root key by the
/// computer's TPM first. Backup is off until the user turns it on, which the service keeps in
/// its own settings folder (`settings_dir`); until then neither the backup folder nor its key
/// is made. A part that cannot be set up is logged and left unavailable, which Android reports
/// as such; the rest goes on.
fn serve_host_services(
    session: &Session,
    sid: &str,
    build: &str,
    keymint: GuestBoundListener,
    settings_dir: &Path,
) {
    use dsa_host_core::backup::{BackupService, BackupSwitch, FileSwitch, MemorySwitch};
    use dsa_host_core::host_keys::{HostKeyStore, NoKeyStore};
    use dsa_host_core::passkeys::PasskeyService;

    let keys: Arc<dyn HostKeyStore> = match crate::paths::user_root_of(sid) {
        Ok(root) => Arc::new(crate::credential_store::for_user(sid, &root.keys())),
        Err(why) => {
            eprintln!(
                "{sid}: keys: the user's DSA folder cannot be found, so no key is kept: {why}"
            );
            Arc::new(NoKeyStore(format!(
                "the folder this user's keys are kept in cannot be found ({why})"
            )))
        }
    };
    session.set_keymint_keys(Arc::clone(&keys));
    // A portable folder carries Android's data between computers: its key, sealed by the
    // last one, must be restored before Android starts here.
    session.require_keymint_key(crate::paths::portable_folder().is_some());
    // The account's sign-in is Android's lock; its credential is kept with the other keys.
    session.serve_host_lock(Arc::new(dsa_host_core::host_lock::HostLock::new(
        Arc::new(crate::host_lock::WindowsSignIn::new(sid)),
        Arc::clone(&keys),
    )));
    session.serve_keymint_port(Box::new(keymint), build);
    match crate::profile::profile_folder(sid) {
        Ok(home) => {
            let folder = dsa_host_core::backup::folder_in(&home);
            let switch: Arc<dyn BackupSwitch> = match FileSwitch::for_user(settings_dir, sid) {
                Ok(switch) => Arc::new(switch),
                Err(why) => {
                    eprintln!("{sid}: backup: the choice cannot be kept, so it is off: {why}");
                    Arc::new(MemorySwitch::default())
                }
            };
            // Made at the first backup, never before the user turns backup on, and used
            // with the user's own rights.
            let owner = sid.to_string();
            let prepare = Arc::new(move |folder: &Path| {
                crate::folder_access::prepare_backup_folder(folder, &owner)
            });
            let made_on = crate::computer_identity::computer_name();
            session.serve_backup(Arc::new(
                BackupService::new(folder, keys, &made_on)
                    .with_switch(switch)
                    .with_prepare(prepare)
                    .with_file_access(rights_of(sid)),
            ));
        }
        Err(why) => eprintln!("{sid}: backup: the user's backups cannot be kept: {why}"),
    }
    // The root certificates added to the computer's and the user's trust stores.
    session.serve_host_certificates(Arc::new(
        crate::host_certificates::WindowsRootStore::for_user(sid),
    ));
    session.serve_passkeys(Arc::new(PasskeyService::new(Arc::new(web(crate::VERSION)))));
}

/// Work on files with the rights of the user `sid`, who must be signed in.
fn rights_of(sid: &str) -> FileAccess {
    let sid = sid.to_owned();
    Arc::new(move |work: &mut dyn FnMut()| crate::safe_fs::as_user(&sid, work))
}

/// The rights a start readies the disk of `user`, the Android of `sid`, with: the user's own
/// where the disk is in their folder. A folder the configuration names is the service's.
fn disk_rights(user: &UserGuest, sid: &str) -> Option<FileAccess> {
    user.disk_in_profile.then(|| rights_of(sid))
}

/// The user's Android and its session, created on their first request. With `power`, the
/// session hears the computer's power from it. `images` makes the copies of the image's system
/// disk the kernel boots from. With `guest_files`, Android serves its whole file tree to the
/// file view at `\\dsx\Android`.
///
/// A configuration without a kernel process makes no Android: the reason says to install DSA
/// again ([`HostConfig::kernel_process`]).
pub fn create_user_android(
    config: &HostConfig,
    build: &str,
    sid: &str,
    updates: Option<&Updates>,
    power: Option<&PowerHub>,
    images: Option<&Arc<DirectMappedImages>>,
    guest_files: Option<&Arc<GuestFiles>>,
) -> Result<Arc<dyn UserAndroid>, String> {
    let process = config.kernel_process()?;
    let images = images
        .cloned()
        .ok_or("the service makes no copies of the system disk to boot from")?;
    let user = config.user_guest(sid).map_err(|e| e.to_string())?;
    let host = Host {
        config,
        build,
        sid,
        updates,
        power,
        guest_files,
    };
    // The folder of the user's disk, which the kernel reads.
    let user_disks = crate::hosted_disks::user_disk_folder(&user.android_disk);
    let rights = disk_rights(&user, sid);
    let owner = sid.to_string();
    // Set each time a start's command line is made, which says whether the guest traces input.
    let trace_on = Arc::new(AtomicBool::new(false));
    let traced = Arc::clone(&trace_on);
    let image_restart = Arc::<ImageRestart>::default();
    let boot = dsa_host_core::kernel_boot::HostedBoot {
        id: user.name.clone(),
        store: host.updates.map(|updates| Arc::clone(&updates.store)),
        image_restart: Arc::clone(&image_restart),
        configured: config.configured_image_dir(),
        rules: config.image_rules(),
        images,
        // The hashes of the image's files are kept in the user's folder of the machine root,
        // which only SYSTEM and Administrators write, so each is made once per file.
        verifier: dsa_host_core::verified_boot::Verifier::built_in(Some(
            config
                .machine_root()
                .user_dir(sid)
                .join("verified-boot.json"),
        )),
        user_disks: user_disks.clone(),
        addon_disk: AddonDisk::of_user(user.addon_disk, Format::Vhd),
        data_disk_size_gb: user.data_disk_size_gb,
        make_sparse: crate::sparse_file::make_sparse,
        volume_bytes: crate::sparse_file::volume_bytes,
    };
    eprintln!("{}", boot.verifier.describe_key());
    let (store, key_owner) = (settings_store(config), sid.to_string());
    let next_boot = HostedBoot {
        boot,
        settings: Arc::clone(&store),
        user: key_owner.clone(),
        rights,
    };
    let keys_owner = sid.to_string();
    let data_disk_key = Box::new(move || user_data_disk_key(&keys_owner));
    // What this PC says it is, with what the user chose, read at each start: Android reads it
    // once while it boots.
    let identity = BootIdentity::new(
        Arc::new(FileDeviceIdentities::new(config.settings_dir())),
        sid,
        Arc::new(crate::computer_identity::read),
    );
    let boot_identity = Arc::clone(&identity);
    let shares = dsa_host_core::kernel_shares::KernelShares::new();
    let crashes = crash_folder(config, sid)?;
    if user.disk_in_profile {
        // Without it nothing is kept of a boot, which stops none.
        if let Err(why) = crate::machine_user_folder::prepare(&config.machine_root(), sid) {
            eprintln!("{sid}: what stays of Android's boots may not be kept: {why}");
        }
    }
    let (programs, ends) = app_programs(config, sid)?;
    // Before the first boot, which says whether there is a SIM. A computer without a cellular
    // adapter is asked for nothing more.
    let cellular = dsa_host_core::cellular::AndroidCellular::new(
        Box::new(dsa_host_core::cellular::Modems::new(sid)),
        settings_store(config),
        sid,
    );
    let modem = Arc::clone(&cellular);
    let first_boot = Arc::new(FirstBoot::new(&user_disks));
    let starts_with = Arc::clone(&first_boot);
    let own_programs = Arc::clone(&programs);
    let launcher = crate::kernel_process::KernelLauncher::new(
        &user.name,
        sid,
        process,
        user.console,
        config.machine_root().tmp(),
        Box::new(move || {
            let mut boot = next_boot.boot()?;
            follow_monitors(&mut boot.guest, &owner);
            // The first apps start before Android can say what they are.
            tell_apps_of_image(&own_programs, &boot.guest, &owner);
            traced.store(
                guest_traces_input(&boot.guest.kernel_cmdline),
                Ordering::Relaxed,
            );
            boot.properties =
                Some(boot_identity.boot_properties_of_initrd(boot.guest.initrd.as_deref()));
            Ok(boot)
        }),
        Box::new(move |guest: &KernelGuest| {
            let more = dsa_host_core::bootconfig::for_boot(
                &*store,
                &key_owner,
                guest.initrd.as_deref().and_then(std::path::Path::parent),
                &guest.addons,
                &crate::power::ComputerFacts,
                &crate::compositor::system_settings::SignedInUser(key_owner.clone()),
            );
            starts_with.starts_with(&dsa_host_core::bootconfig::addons_in(&more));
            more + &dsa_host_core::adb_keys::bootconfig(&crate::profile::adb_key_files(&key_owner))
                + &modem.bootconfig()
        }),
    )
    .with_records(Records::new(crashes, None))
    .with_ends(ends)
    .with_data_disk_key(data_disk_key)
    .with_graphics_cap(config.graphics_shared_memory_mb)
    .with_shares(Arc::clone(&shares));
    let launcher = match guest_files {
        // The server of its files ends then, unless a program has one open.
        Some(files) => {
            let (files, owner) = (Arc::clone(files), sid.to_string());
            launcher.with_rest(Box::new(move || files.at_rest(&owner)))
        }
        None => launcher,
    };
    let launcher = if config.keep_window_manager {
        let keeper = WindowManagerKeeper::new(UserWindowManager::new(sid), dsa_host_core::IDENTITY);
        launcher.with_prerequisite(Box::new(keeper))
    } else {
        launcher
    };
    let running = Running {
        guest: launcher.vm_id_slot(),
        orders: launcher.orders(),
        log_signs: launcher.log_signs(),
        image_restart,
        cellular,
        first_boot,
    };
    serve_android(
        host, launcher, running, shares, identity, trace_on, programs,
    )
}

/// What [`serve_android`] serves a user's Android with.
struct Host<'a> {
    config: &'a HostConfig,
    build: &'a str,
    sid: &'a str,
    updates: Option<&'a Updates>,
    power: Option<&'a PowerHub>,
    guest_files: Option<&'a Arc<GuestFiles>>,
}

/// The key of the disk the Android data of the user `sid` is on, when the kernel is a program
/// of this host. It comes from the KeyMint root key the user's credential store keeps, which the
/// computer's hardware seals, and is made for each use: nothing keeps it between uses.
fn user_data_disk_key(sid: &str) -> Result<dsa_host_core::host_keys::Secret, String> {
    let root = crate::paths::user_root_of(sid)
        .map_err(|why| format!("the user's DSA folder cannot be found ({why})"))?;
    let keys: Arc<dyn dsa_host_core::host_keys::HostKeyStore> =
        Arc::new(crate::credential_store::for_user(sid, &root.keys()));
    let root = dsa_host_core::keymint_root::root_key(&keys)?;
    Ok(dsa_host_core::data_disk::data_disk_key(&root))
}

/// What each start of a user's Android boots ([`dsa_host_core::kernel_boot`]), with this
/// computer's processors and its memory, which the kernel takes from Windows only as Android
/// uses them.
struct HostedBoot {
    boot: dsa_host_core::kernel_boot::HostedBoot,
    /// Where the user's limit of the memory is, and who the user is there.
    settings: Arc<dyn SettingsStore>,
    user: String,
    /// What the user's disk is made ready with, where it is not the service's own rights.
    rights: Option<FileAccess>,
}

impl HostedBoot {
    fn boot(&self) -> Result<crate::kernel_process::KernelBoot, String> {
        let image = self.boot.boot_as(self.rights.as_ref())?;
        // The guest sees this computer's memory and processors as its own. The kernel's memory
        // is an address range it gives pages to only as they are used, so all of it is offered
        // unless the user set a limit.
        let memory_kb =
            dsx_memory::host_facts::HostFacts::physical_memory_kb(&crate::power::ComputerFacts)
                .ok_or("Windows does not say how much memory this computer has")?;
        let guest = KernelGuest {
            kernel: image.kernel,
            initrd: image.initrd,
            kernel_cmdline: image.cmdline,
            memory_mb: dsa_host_core::kernel_launch::user_memory_mb(
                &*self.settings,
                &self.user,
                memory_kb,
            ),
            // Every processor of every group, as the kernel's process starts them.
            processors: u32::try_from(dsx_kernel::processors::count()).unwrap_or(u32::MAX),
            image_version: Some(image.version),
            addons: image.addons,
        };
        Ok(crate::kernel_process::KernelBoot {
            guest,
            folders: image.folders,
            bootconfig: image.bootconfig,
            // The device identity, which the start fills in for its user.
            properties: None,
        })
    }
}

/// What the service reaches a user's running Android by.
struct Running {
    /// Where it is while it runs.
    guest: crate::guest_listener::GuestSlot,
    /// What tells its kernel how fast it works.
    orders: dsa_host_core::kernel_launch::KernelOrders,
    /// Where what its log shows of a late boot is counted.
    log_signs: Arc<std::sync::Mutex<dsa_host_core::boot_signs::BootSigns>>,
    /// Which image each boot ran, and its restarts into new ones.
    image_restart: Arc<ImageRestart>,
    /// The computer's modem, which said what each boot has of telephony.
    cellular: Arc<dsa_host_core::cellular::AndroidCellular>,
    /// Whether Android has opened the user's data, and with which add-ons.
    first_boot: Arc<FirstBoot>,
}

/// Tells `programs` which apps come with the image that `guest`, the Android of `sid`, is about to
/// start from. An image from before the list leaves them to what Android says.
fn tell_apps_of_image(programs: &crate::app_programs::Keeper, guest: &KernelGuest, sid: &str) {
    use dsa_host_core::system_settings::UserLanguages;
    let folder = guest.initrd.as_deref().and_then(Path::parent);
    let apps = folder.map_or(Ok(None), dsa_host_core::image_apps::ImageApps::of);
    let apps = apps.unwrap_or_else(|why| {
        eprintln!("{sid}: programs of apps: {why}");
        None
    });
    let user = crate::compositor::system_settings::SignedInUser(sid.to_owned());
    let languages = user.read().unwrap_or_else(|why| {
        eprintln!("{sid}: programs of apps: in what language they are is not known: {why}");
        Vec::new()
    });
    programs.starts_from(apps, languages);
}

/// The programs of the apps of the user `sid`, in DSA's folder: they follow what Android says of
/// each app, and what its image says until Android runs.
fn app_programs(
    config: &HostConfig,
    sid: &str,
) -> Result<(Arc<crate::app_programs::Keeper>, Arc<AppEnds>), String> {
    let program_folder = std::env::current_exe().map_err(|why| why.to_string())?;
    let program_folder = program_folder
        .parent()
        .unwrap_or(Path::new(""))
        .to_path_buf();
    let process = config.kernel_process()?;
    let guest_program = process.guest_program();
    let own = crate::pipe::current_user_sid().map_err(|why| why.to_string())?;
    let ends = Arc::new(AppEnds::new(
        &crate::app_programs::DSA,
        &program_folder,
        &guest_program,
        own != sid,
    ));
    let rules = Arc::new(crate::firewall_rules::of_apps(&program_folder));
    let keeper = Arc::new(crate::app_programs::Keeper::new(
        &program_folder,
        &guest_program,
        sid,
        (rules, ends.clone()),
        crate::paths::user_root_of(sid).ok().map(|root| root.apps()),
        {
            let sid = sid.to_owned();
            Box::new(move || {
                let container = crate::guest_address::kernel_container(&sid);
                dsx_process::contain::Container::open_for(&container, &sid)
            })
        },
    ));
    Ok((keeper, ends))
}

/// Runs a user's Android, which `launcher` starts, with everything the service does for it.
fn serve_android(
    host: Host<'_>,
    launcher: impl dsa_host_core::session::GuestLauncher,
    running: Running,
    shares: Arc<dsa_host_core::kernel_shares::KernelShares>,
    boot_identity: Arc<BootIdentity>,
    trace_on: Arc<AtomicBool>,
    programs: Arc<crate::app_programs::Keeper>,
) -> Result<Arc<dyn UserAndroid>, String> {
    let Host {
        config,
        build,
        sid,
        updates,
        power,
        guest_files,
    } = host;
    let Running {
        guest,
        orders,
        log_signs,
        image_restart,
        cellular,
        first_boot,
    } = running;
    // What the guest asks the service itself for, each as a device of its kernel: in the
    // protocol's messages, or as plain bytes.
    let served_as = |device: &'static str, form: guest_address::Form| {
        let (slot, user) = (guest.clone(), sid.to_owned());
        GuestBoundListener::new(
            guest.clone(),
            Box::new(move |guest| {
                guest_address::listen_as_service(&slot, &user, guest, device, form)
            }),
        )
    };
    let served = |device| served_as(device, guest_address::Form::Messages);
    let listener = served(device::CONTROL);
    let log_listener = served(device::LOG);
    // Where the guest's control daemon asks for KeyMint's root key, each boot.
    let keymint_listener = served(device::KEYMINT);
    let session_config = config.session_config();
    let handshake = ControlHandshake::new(build, session_config.connect_timeout);
    let session = Session::new(launcher, Box::new(listener), handshake, session_config);
    // The PC's name becomes the guest's device name.
    session.set_device_name_source(Arc::new(move || boot_identity.device_name()));
    session.follow_first_boot(first_boot);
    // The host cannot open a socket of the guest: what the host reaches in it, the guest
    // connects to through its kernel.
    let links = dsa_host_core::adb_links::AdbLinks::start(Box::new(served_as(
        device::ADB,
        guest_address::Form::Bytes,
    )))
    .map_err(|why| format!("adb's connections cannot be taken: {why}"))?;
    session.set_adb_connect(Arc::new(move |_| links.take(Duration::from_secs(5))));
    // The user's adb key as it is when adb connects: adb may have made it since Android started.
    session.set_adb_key({
        let owner = sid.to_owned();
        Arc::new(move || dsa_host_core::adb_keys::current(&crate::profile::adb_key_files(&owner)))
    });
    // Its whole file tree, which the file view at \\dsx\Android shows.
    if let Some(files) = guest_files {
        session.set_android_files_location(dsx_files::guest_view::host::LOCATION);
        let listener = served_as(device::FILES, guest_address::Form::Bytes);
        if let Err(why) = files.take_from(sid, Box::new(listener)) {
            eprintln!("{sid}: Android's files cannot be shown at \\\\dsx\\Android: {why}");
        }
    }
    // The kernel's process is given the files it opens in the user's folders while they share
    // them: no file server is in between. Nothing looks at the folders here.
    session.share_through_the_kernel(
        dsa_host_core::file_share::LOCATION.to_owned(),
        Arc::new(move |sharing| shares.follow(sharing)),
    );
    // Its apps' connections are this computer's own, so Android shows them the same one.
    if let Err(why) = session.follow_host_connection(sid) {
        eprintln!("{sid}: Android cannot show this computer's connection: {why}");
    }
    // The computer's modem, for text messages in a boot with its SIM.
    session.serve_cellular(cellular);
    // Each app has its own programs, which follow what Android says of the app.
    session.set_app_programs(programs.clone());
    // The kernel's process plays each app's sound as that app in the volume mixer, and hears
    // from here which app each output plays and where its icon is. It may not read the apps'
    // programs itself: the mixer does, as the user.
    let player = served_as(
        crate::kernel_process::APP_AUDIO,
        guest_address::Form::Messages,
    );
    let own = programs.clone();
    session.serve_app_audio_player_with_icons(
        Box::new(player),
        build,
        Arc::new(move |package, _label| own.icon_of(package)),
    );
    // Each app's processes run from the app's own program, which the kernel's process asks for as
    // the first of them starts.
    let asked = served_as(
        crate::kernel_process::GUEST_PROGRAMS,
        guest_address::Form::Messages,
    );
    let own = programs.clone();
    session.serve_guest_programs(Box::new(asked), build, move |said| own.answer(said));
    // The network page shows where Android's apps listen, which the kernel's process says.
    let ports = served_as(
        crate::kernel_process::LISTENING_PORTS,
        guest_address::Form::Messages,
    );
    session.serve_listening_ports(Box::new(ports), build);
    // The kernel's process says, when the user's memory is counted, what Android's memory is.
    let memory = served_as(
        crate::kernel_process::KERNEL_MEMORY,
        guest_address::Form::Messages,
    );
    session.serve_kernel_memory(Box::new(memory), build, sid);
    // Developer mode's port is attached to the user's own adb server, and advertised over
    // mDNS on the loopback address, so adb finds it without `adb connect`.
    session.set_adb_server(crate::adb_discovery::adb_server_of(sid));
    session.set_adb_server_starts(crate::adb_discovery::adb_server_starts_of(sid));
    session.set_adb_advertise(crate::adb_discovery::advertiser());
    session.serve_log_port(Box::new(log_listener), build);
    // The shells of the user's terminal, each on a connection of its own.
    session.serve_shells(Box::new(served(device::SHELL)), build);
    // The clock lines go to the service's log, beside the guest's console log.
    let user_name = sid.to_string();
    session.set_clock_trace(Some(ClockTrace::new(
        trace_on,
        Arc::new(PerformanceCounterClock),
        Arc::new(move |line: &str| eprintln!("{user_name}: {line}")),
    )));
    // An app's su call is decided by the user's settings, and asked of the computer's
    // administrator through UAC under the app's own name and icon; each decision goes to this
    // log. While a screen reader runs in the user's session the prompt has longer, as hearing
    // it read out takes longer than reading it; that is asked as each prompt opens.
    // The owner check runs in the user's session, so the service takes it only as proof it
    // verifies itself: a Windows Hello signature of its challenge, checked against the
    // account's public key kept in the service's settings, or the account's credentials,
    // checked with Windows' logon.
    let reader_sid = sid.to_string();
    let root_store = settings_store(config);
    session.set_root_approval(Arc::new(
        dsa_host_core::root_approval::RootApproval::new(
            sid,
            Arc::clone(&root_store),
            Arc::new(crate::root_approval::UacPrompt::new(sid, programs)),
            dsa_host_core::root_approval::service_log(),
        )
        .with_owner_keys(Arc::new(crate::root_approval::WindowsOwnerKeys), root_store)
        .with_screen_reader(Arc::new(move || {
            crate::root_approval::screen_reader_running(&reader_sid)
        })),
    ));
    serve_host_services(
        &session,
        sid,
        build,
        keymint_listener,
        &config.settings_dir(),
    );
    // A computer that does not let programs use a hypervisor cannot start Android at all: the
    // status says so, and the one thing to turn on once the service has read it, before the
    // user's first start is refused for it.
    let session = Arc::new(session);
    if let Err(why) = dsx_process::hypervisor::usable() {
        let why = dsa_host_core::start_failure::cannot_run_programs(why, true);
        if dsa_host_core::start_failure::virtualization_off(&why) {
            let refused = Arc::downgrade(&session);
            crate::host_virtualization::when_read(move |reading| {
                if let Some(session) = refused.upgrade() {
                    session.report_host_unready(&dsa_host_core::host_virtualization::with_reading(
                        &why, &reading,
                    ));
                }
            });
        } else {
            session.report_host_unready(&why);
        }
    }
    // What Android's log shows while it boots, for the reason of a boot that is late.
    let (watched, user_name) = (Arc::downgrade(&session), sid.to_string());
    if let Err(error) = std::thread::Builder::new()
        .name("dsa-boot-signs".into())
        .spawn(move || dsa_host_core::boot_signs::watch_boot_signs(watched, log_signs))
    {
        eprintln!("{user_name}: guest log: cannot read Android's boot for its problems: {error}");
    }
    if let Some(power) = power {
        power.attach(&session);
    }
    // Once this user's Android has stopped, the buffers the service filled for it (its
    // console, its streams, its files) are free but stay committed in the heap and resident in
    // the working set: they go back, once for each stop.
    {
        let (watched, user_name) = (Arc::downgrade(&session), sid.to_string());
        if let Err(error) = std::thread::Builder::new()
            .name("dsa-idle-trim".into())
            .spawn(move || trim_while_stopped(watched))
        {
            eprintln!(
                "{user_name}: memory: cannot give back memory while Android is stopped: {error}"
            );
        }
    }
    // The guest's display refreshes as fast as the user's fastest monitor, which their session
    // records; energy saver, which comes with the power, caps it at 60 Hz.
    let followed = crate::paths::user_root_of(sid)
        .map_err(|why| why.to_string())
        .and_then(|root| {
            let dir = root.dir().to_path_buf();
            session
                .follow_monitor_refresh(dir.clone(), move || {
                    crate::monitors::recorded_refresh(&dir)
                })
                .map_err(|error| error.to_string())
        });
    if let Err(why) = followed {
        eprintln!("{sid}: display: cannot follow the monitors' refresh rate: {why}");
    }
    // How fast Android works follows its power HAL's hints and the user's input: the kernel's
    // process hears each change, and has the host treat Android's processes so.
    let hints = session.watch_power_hints();
    let user_name = sid.to_string();
    if let Err(error) = std::thread::Builder::new()
        .name("dsa-guest-power".into())
        .spawn(move || {
            dsa_host_core::power_hints::follow(hints, &user_name, |wanted| {
                orders.work(wanted.into())
            })
        })
    {
        eprintln!("{sid}: power: cannot follow Android's power hints: {error}");
    }
    // Each time a task's window opens, the session reads the monitors the user's session
    // recorded, and the guest's display grows when they need more of it.
    let owner = sid.to_string();
    session.set_monitor_source(Arc::new(move || {
        crate::paths::user_root_of(&owner)
            .map(|root| root.dir().to_path_buf())
            .ok()
            .and_then(|dir| crate::monitors::recorded_monitors(&dir))
    }));
    Ok(match updates {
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
    })
}

/// Starts the maker of the system disks the kernel boots from: it keeps the uncompressed system
/// disk of each image in the machine's `kernel-disks` folder, made in the background after the image
/// was installed or downloaded, and checked.
fn start_kernel_disks(
    config: &HostConfig,
    updates: Option<&Updates>,
    build: &str,
) -> Arc<DirectMappedImages> {
    let log_build = build.to_string();
    crate::hosted_disks::start(
        &config.machine_root().kernel_disks(),
        dsa_host_core::direct_mapped_disk::worker::current_image(
            updates.map(|u| Arc::clone(&u.store)),
            config.configured_image_dir(),
        ),
        Arc::new(move |line: &str| eprintln!("{log_build}: {line}")),
    )
}

/// Clears what earlier runs left in the machine's `tmp` folder and makes sure only SYSTEM and
/// Administrators can write there. Problems are logged; Android then fails to start with the
/// reason, rather than the service.
fn prepare_machine_tmp(config: &HostConfig, build: &str) {
    let tmp = config.machine_root().tmp();
    for why in crate::paths::clear_tmp(&tmp) {
        eprintln!("{build}: {why}");
    }
    if let Err(why) = std::fs::create_dir_all(&tmp) {
        eprintln!("{build}: creating {}: {why}", tmp.display());
        return;
    }
    if let Err(why) = crate::folder_access::protect_folder_as(&tmp, crate::paths::MACHINE_TMP_SDDL)
    {
        eprintln!("{build}: {why}");
    }
}

/// Removes what releases that ran Android in a VM left and nothing uses now: in the machine's
/// folder, and beside each disk kept in a folder only the service writes (a configured
/// `data_dir`). See [`crate::vm_leftovers`].
fn remove_vm_leftovers(config: &HostConfig, build: &str) {
    for note in crate::vm_leftovers::remove_machine_leftovers(&config.machine_root()) {
        eprintln!("{build}: {note}");
    }
    for (sid, _) in crate::profile::profiles() {
        let Ok(user) = config.user_guest(&sid) else {
            continue;
        };
        if user.disk_in_profile {
            continue;
        }
        let beside = crate::vm_leftovers::leftovers_beside(&user.android_disk);
        for note in dsa_host_core::vm_leftovers::remove(beside) {
            eprintln!("{build}: {note}");
        }
    }
}

/// Earlier releases turned the traces on with empty files named `input-trace` and
/// `resize-trace` in the machine's DSA folder and in each user's. A file that is there turns
/// its trace setting on, and goes once the setting is saved; if it cannot be saved the files
/// stay, to be taken over at the next start.
fn take_old_trace_markers(config: &HostConfig, store: &dyn SettingsStore, build: &str) {
    use crate::paths::{default_local_app_data, old_trace_markers, UserRoot};
    let mut markers = config.machine_root().old_trace_markers().to_vec();
    for (sid, profile) in crate::profile::profiles() {
        let local = local_app_data(&sid).unwrap_or_else(|_| default_local_app_data(&profile));
        markers.extend(UserRoot::in_local_app_data(&local).old_trace_markers());
    }
    let old = old_trace_markers(&markers);
    if old.found.is_empty() {
        return;
    }
    let mut machine = store.machine();
    machine.input_trace |= old.input_trace;
    machine.resize_trace |= old.resize_trace;
    if let Err(why) = store.set_machine(machine) {
        eprintln!("{build}: the trace switch files stay, the settings could not be saved: {why}");
        return;
    }
    for marker in &old.found {
        // A marker in a user's folder is removed as itself, never through a link.
        match crate::safe_fs::remove_plain_file(marker) {
            Ok(_) => eprintln!(
                "{build}: {} is now the trace setting, and the file is removed",
                marker.display()
            ),
            Err(why) => eprintln!("{build}: removing {}: {why}", marker.display()),
        }
    }
}

/// Moves the add-on disk of every user whose Android disk is in their profile out of their folder
/// into the machine's, and removes the pstore disk of their VM (see [`crate::machine_user_folder`]), then checks the
/// images on each add-on disk at low priority, so their first start need not.
fn move_user_disks(config: &HostConfig, build: &str) {
    let users: Vec<String> = crate::profile::profiles()
        .into_iter()
        .map(|(sid, _)| sid)
        .filter(|sid| crate::paths::is_sid(sid))
        .filter(|sid| {
            config
                .user_guest(sid)
                .is_ok_and(|user| user.disk_in_profile)
        })
        .collect();
    let machine = config.machine_root();
    for sid in &users {
        move_disks_of(&machine, sid, build);
    }
    let config = config.clone();
    let worker_build = build.to_string();
    let spawned = thread::Builder::new()
        .name("dsa-addon-check".into())
        .spawn(move || {
            let _ = crate::background_thread::lower_this_thread();
            for sid in users {
                if let Ok(user) = config.user_guest(&sid) {
                    let disk = AddonDisk::of_user(user.addon_disk, Format::Vhd);
                    if disk.path().exists() {
                        let intact = disk.verify();
                        eprintln!(
                            "{worker_build}: {sid}: the add-on disk is checked; {} intact images",
                            intact.len()
                        );
                    }
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("{build}: the add-on disks are checked at each start instead: {error}");
    }
}

/// Moves every user's DSA folder to the location the installer recorded, when it differs from
/// the one last applied. It runs as the service starts, before any user's Android does: an
/// installation that changes the location stops the service, and so Android, first. While
/// it moves, the service tells the service manager its start goes on after every file and every
/// 64 MiB copied, so a move across drives never runs past the start's wait hint.
fn move_user_data_folders(config: &HostConfig, build: &str) {
    let current = match crate::paths::UserDataLocation::recorded() {
        Ok(location) => location,
        Err(why) => {
            eprintln!("{build}: the users' DSA folders stay where they are: {why}");
            return;
        }
    };
    let users: Vec<String> = crate::profile::profiles()
        .into_iter()
        .map(|(sid, _)| sid)
        .filter(|sid| crate::paths::is_sid(sid))
        .collect();
    for note in crate::user_data_folder::apply_change(
        &config.machine_root(),
        &current,
        &users,
        &crate::paths::user_folder_of,
    ) {
        eprintln!("{build}: {note}");
    }
}

/// Moves one user's add-on disk out of their folder, as [`move_user_disks`] does.
fn move_disks_of(machine: &crate::paths::MachineRoot, sid: &str, build: &str) {
    let Ok(root) = crate::paths::user_root_of(sid) else {
        return;
    };
    for note in crate::machine_user_folder::migrate_disks(machine, &root, sid) {
        eprintln!("{build}: {sid}: {note}");
    }
}

/// The folder of the image a user's Android starts from next, which holds its `image.json`.
fn current_image_dir(
    config: &HostConfig,
    images: Option<&ImageStore>,
) -> Option<std::path::PathBuf> {
    // Without an update store the image is the one the configuration names.
    let configured = config.configured_image_dir();
    Some(current_image(images, configured.as_deref()).ok()?.dir)
}

/// The build of the image a user's Android starts from next, from its `image.json`.
fn current_image_build(config: &HostConfig, images: Option<&ImageStore>) -> Option<ImageBuild> {
    ImageBuild::from_image_dir(&current_image_dir(config, images)?)
}

/// The render GPU a user chose in their own `compositor.json` before they first saved
/// settings, found by their SID.
fn previous_gpu_of_sid() -> dsa_host_core::settings::PreviousRenderGpu {
    Box::new(|sid: &str| {
        crate::profile::local_app_data(sid)
            .ok()
            .and_then(|dir| previous_render_gpu(&dir))
    })
}

/// The settings in the service's own folder. A user who has never saved settings starts
/// from the render GPU in their own `compositor.json`, if they chose one there. A computer
/// whose settings record no release channel yet is on the channel of the installer that put
/// DSA here.
fn settings_store(config: &HostConfig) -> Arc<dyn SettingsStore> {
    dsa_host_core::host_config::settings_store(
        config.settings_dir(),
        Some(config.installer_channel(crate::VERSION)),
        Some(previous_gpu_of_sid()),
    )
}

/// [`settings_store`], with the release channel recorded first when the settings record none
/// yet: the installer's, so that every later upgrade keeps it.
fn service_settings_store(config: &HostConfig, build: &str) -> Arc<dyn SettingsStore> {
    dsa_host_core::host_config::service_settings_store(
        config.settings_dir(),
        config.installer_channel(crate::VERSION),
        Some(previous_gpu_of_sid()),
        build,
    )
}

/// Whether this host runs by hand beside an installation rather than as the installed service.
/// The installed service runs as SYSTEM (`S-1-5-18`), whatever its configuration says: an
/// installation on the kernel process names a kernel process just as a host run by hand does.
/// An account that cannot be read counts as beside, so the users' folders and disks are left
/// to the installed service.
pub fn runs_beside_installation(account_sid: Option<&str>) -> bool {
    account_sid != Some("S-1-5-18")
}

/// Serves the local API until `stop` is set, then stops every user's Android.
pub fn serve(config: HostConfig, build: &str, stop: Stop) -> Result<(), String> {
    // A service, yet every pointer event passes through this process.
    if let Err(why) = crate::scheduling::raise_this_process() {
        eprintln!("{why}");
    }
    serve_local_api(config, build, stop)
}

/// [`serve`] once the process is set up.
fn serve_local_api(config: HostConfig, build: &str, stop_signal: Stop) -> Result<(), String> {
    let sddl = config.pipe_sddl.as_deref().unwrap_or(DEFAULT_PIPE_SDDL);
    let listener = NamedPipeListener::bind(&config.pipe_name, sddl)
        .map_err(|e| format!("opening the pipe {:?}: {e}", config.pipe_name))?;
    eprintln!(
        "{build}: serving the local API on \\\\.\\pipe\\{}",
        config.pipe_name
    );
    // The pipe is there now: a client waiting for the service to start learns of it, and its
    // connection is answered once the service is ready.
    crate::scm::report_listening();
    // Every user's Android shuts down at once, and the service's own end comes after it.
    let grace = Duration::from_secs(config.stop_timeout_secs + 15);
    crate::scm::allow_shutdown_time(grace + Duration::from_secs(30));
    if config.test_package {
        eprintln!(
            "{build}: this is a TEST PACKAGE made to check the installer: its kernel and \
             graphics library are empty stand-ins and Android cannot run from it. Install \
             the real package instead"
        );
    }
    for note in &config.package_notes {
        eprintln!("{build}: {note}");
    }
    if config.kernel_process.is_none() {
        eprintln!("{build}: {}", crate::host_config::NO_KERNEL_PROCESS);
    }
    // Run by hand beside an installation, as a user and not as SYSTEM: the users' folders and
    // disks are the installation's, and the folder for a start's files is this user's to write.
    let beside_installation =
        runs_beside_installation(crate::account::current_user_sid().ok().as_deref());
    if beside_installation {
        for why in crate::paths::clear_tmp(&config.machine_root().tmp()) {
            eprintln!("{build}: {why}");
        }
    } else {
        move_user_data_folders(&config, build);
        prepare_machine_tmp(&config, build);
        remove_vm_leftovers(&config, build);
    }
    let store = service_settings_store(&config, build);
    // Group Policy wins over what users choose, and is followed without a restart.
    let org_policy = dsa_host_core::org_policy::OrganizationPolicy::follow(
        &dsa_host_core::android_policy::ENTRIES,
        Arc::new(crate::org_policy::GroupPolicy),
    );
    let store: Arc<dyn SettingsStore> = Arc::new(dsa_host_core::org_policy::ManagedSettings::new(
        store,
        Arc::clone(&org_policy),
    ));
    // A store that cannot be opened turns image updates off; Android still starts from the
    // image it has, and the reason is shown with the Android version.
    let preset_dir = installer_preset_dir();
    let (updates, updates_disabled) = match open_updates_or_disable(
        dsa_host_core::update::service::UpdatesConfig {
            preset_dir: preset_dir.as_deref(),
            ..updates_config(&config)
        },
        build,
    ) {
        Ok(updates) => (updates, None),
        Err(disabled) => (None, Some(disabled)),
    };
    // The terminal's profile, named after the installed Android's version: written now, so the
    // installation (which starts the service) adds it, and again when the image store records
    // another version. Without a store, it names no version.
    match &updates {
        Some(updates) => crate::terminal_profiles::follow(&updates.store),
        None => crate::terminal_profiles::write_or_log(None),
    }
    // Whether this computer can run Android's processes at all, asked here and before each start.
    let hypervisor = dsx_process::hypervisor::usable();
    if let Err(why) = hypervisor {
        eprintln!("{build}: Android cannot start: {why}; reading what is turned off");
        // Without waiting: WMI can take seconds, and the service answers meanwhile.
        crate::host_virtualization::read_in_background();
    }
    // Images an older build blamed for this computer's fault are tried again once it runs a
    // hypervisor.
    if let Some(line) = updates.as_ref().and_then(|updates| {
        dsa_host_core::update::service::retry_host_failures(&updates.store, hypervisor.is_ok())
    }) {
        eprintln!("{build}: {line}");
    }
    let image_updates_available = updates.is_some() && config.image_updates_available();
    let kernel_disks = start_kernel_disks(&config, updates.as_ref(), build);
    // The system disk of a new image is made as soon as the image is there, in the background,
    // before the next start of Android needs it.
    if let Some(updates) = &updates {
        kernel_disks.keep_only_copies(&updates.store);
    }
    if let (Some(updates), Some(settings)) = (&updates, config.update.clone()) {
        let check = UpdateCheck {
            settings,
            updates: updates.clone(),
            store: Arc::clone(&store),
            build: build.to_string(),
        };
        let stop = stop_signal.clone();
        if let Err(error) = thread::Builder::new()
            .name("dsa-updates".into())
            .spawn(move || run_update_checks(check, &web(crate::VERSION), &stop))
        {
            eprintln!("{build}: starting the update check failed: {error}");
        }
    }
    let program = match config.program_settings(crate::VERSION) {
        Ok(program) => program,
        Err(error) => {
            eprintln!("{build}: program updates disabled: {error}");
            None
        }
    };
    let facts = ServiceFacts {
        version: crate::VERSION.into(),
        log_dir: config
            .log_dir()
            .map(|dir| dir.to_string_lossy().into_owned()),
        program_updates_available: program.is_some() && config.program_updates_available(),
        update_channel_available: program.is_some() && config.program_updates_available(),
        image_updates_available,
        guest_version: config
            .bundled_image
            .as_ref()
            .or(config.first_image.as_ref())
            .map(|image| image.version.clone()),
    };
    // With an update store the image the next start boots is the store's current one, which
    // an update changes while the service runs.
    let android_version: Option<dsa_host_core::host_api::AndroidVersionSource> =
        updates.as_ref().map(|updates| {
            let store = Arc::clone(&updates.store);
            Arc::new(move || store.installed_version())
                as dsa_host_core::host_api::AndroidVersionSource
        });
    let program_status = Arc::new(ProgramStatus::default());
    // Every user's Android follows the computer's power.
    let power = Arc::new(PowerHub::new(dsa_host_core::IDENTITY.guest));
    // The memory log writes a line for each report of a guest's memory, and none while
    // nothing is reported.
    let memory_reports = dsa_host_core::queue::Bell::new();
    power.ring_on_memory_moments(dsa_host_core::memory::LOG_MOMENTS, memory_reports.clone());
    {
        let (power, stop) = (Arc::clone(&power), stop_signal.clone());
        if let Err(error) = thread::Builder::new()
            .name("dsa-power".into())
            .spawn(move || crate::power::follow(power, stop))
        {
            eprintln!("{build}: following the computer's power failed: {error}");
        }
    }
    // And its sleep: kept for as long as the service runs.
    let _sleep_watch = match crate::power::watch_sleep(Arc::clone(&power)) {
        Ok(watch) => Some(watch),
        Err(why) => {
            eprintln!("{build}: Android will not hear when the computer sleeps: {why}");
            None
        }
    };
    // And each setting of its clock while it is awake, which the SCM tells the service.
    {
        let power = Arc::clone(&power);
        crate::scm::on_clock_set(move |before, after| {
            power.host_clock_changed(before, after);
        });
    }
    let identity_images = updates.as_ref().map(|updates| Arc::clone(&updates.store));
    let translator_images = updates.as_ref().map(|updates| Arc::clone(&updates.store));
    let factory_config = config.clone();
    let factory_build = build.to_string();
    let factory_status = program.as_ref().map(|_| Arc::clone(&program_status));
    let factory_store = Arc::clone(&store);
    let version_store = updates.as_ref().map(|updates| StoreVersions {
        store: Arc::clone(&updates.store),
        notices: Arc::clone(&updates.notices),
        check_now: Arc::clone(&updates.check_now),
        shared_by_users: true,
    });
    // Every user's Android's whole file tree, at \\dsx\Android for every program of theirs.
    // Whether a user's Android runs is asked of the users' Androids, which are made next and see
    // these files.
    let running_androids = Arc::new(std::sync::OnceLock::<
        std::sync::Weak<dyn UserGuests<dyn UserAndroid>>,
    >::new());
    let guest_files = {
        let androids = Arc::clone(&running_androids);
        let android_of = move |sid: &str| {
            androids
                .get()
                .and_then(std::sync::Weak::upgrade)
                .and_then(|androids| androids.guest(sid).ok())
        };
        let asked = android_of.clone();
        GuestFiles::until_rest(
            Box::new(move |sid: &str| {
                android_of(sid).is_some_and(|android| android.state().running())
            }),
            Box::new(move |sid: &str| {
                if let Some(android) = asked(sid) {
                    android.device_port_listening(dsx_files::guest_view::SERVER_PORT);
                }
            }),
            dsx_files::guest_view::START_WAIT,
        )
    };
    let factory_guest_files = Arc::clone(&guest_files);
    let update_turns = updates.as_ref().map(|updates| Arc::clone(&updates.turns));
    let androids = Arc::new(PerUser::new(move |sid: &str| {
        let android = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            create_user_android(
                &factory_config,
                &factory_build,
                sid,
                updates.as_ref(),
                Some(power.as_ref()),
                Some(&kernel_disks),
                Some(&factory_guest_files),
            )
        })) {
            Ok(res) => res,
            Err(payload) => {
                let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "unknown panic".to_string()
                };
                Err(format!("setting up Android for {sid} panicked: {msg}"))
            }
        };
        match &android {
            // Freezing is the user's choice, kept with their settings; off unless they chose it.
            // So is clipboard sharing, kept with them too; on unless they turned it off.
            // Opening web links in Android rather than the browser is theirs too; off unless they
            // chose it.
            Ok(android) => {
                let settings = factory_store.get(sid).ok();
                android.freeze_when_idle(settings.as_ref().is_some_and(|s| s.freeze));
                android.share_clipboard(settings.as_ref().is_none_or(|s| s.clipboard));
                dsa_host_core::android_api::session_part(android.as_ref()).links_in_android(
                    settings
                        .as_ref()
                        .is_some_and(|s| s.android().links_in_android),
                );
                // So is restarting into a downloaded Android image by itself; on unless they
                // turned it off.
                android.image_auto_restart(settings.as_ref().is_none_or(|s| s.image_auto_restart));
                // So is trusting the root certificates added to the computer; on unless they
                // turned it off.
                android
                    .trust_host_certificates(settings.as_ref().is_none_or(|s| s.host_certificates));
                // So is file sharing, on with every folder unless they chose otherwise.
                android.share_folders(
                    settings.as_ref().is_none_or(|s| s.file_sharing),
                    settings
                        .as_ref()
                        .map_or_else(dsa_host_core::file_share::all_folders, |s| {
                            s.shared_folders.clone()
                        }),
                );
                // So is attaching developer mode's port to their adb server, on unless they
                // turned it off.
                dsa_host_core::android_api::session_part(android.as_ref()).adb_auto_connect(
                    settings
                        .as_ref()
                        .is_none_or(|s| s.android().adb_auto_connect),
                );
                // So is developer mode, off unless they turned it on, and its adb port.
                if let Some(settings) = settings.as_ref().filter(|s| s.android().developer_mode) {
                    if let Err(why) = dsa_host_core::android_api::session_part(android.as_ref())
                        .developer_mode(true, settings.android().adb_port)
                    {
                        eprintln!("{factory_build}: developer mode for {sid}: {why}");
                    }
                }
                // Root elevation: the computer's switch, and the level of each of their apps.
                dsa_host_core::root_elevation::apply(
                    dsa_host_core::android_api::session_part(android.as_ref()),
                    factory_store.as_ref(),
                    sid,
                );
                // The ports of their apps they opened at this computer's localhost.
                dsa_host_core::localhost_ports::follow(
                    dsa_host_core::android_api::session_part(android.as_ref()),
                    &factory_store,
                    sid,
                );
                // The install policy the guest's verifier is answered by.
                dsa_host_core::install_policy::apply(
                    dsa_host_core::android_api::session_part(android.as_ref()),
                    factory_store.as_ref(),
                );
            }
            Err(why) => eprintln!("{factory_build}: no Android for {sid}: {why}"),
        }
        // Tells about updates of DSA itself, and holds starts back while setup runs.
        match &factory_status {
            Some(status) => android.map(|android| {
                Arc::new(WithProgramStatus {
                    android,
                    status: Arc::clone(status),
                }) as Arc<dyn UserAndroid>
            }),
            None => android,
        }
    }));
    let users_androids: Arc<dyn UserGuests<dyn UserAndroid>> = androids.clone();
    let _ = running_androids.set(Arc::downgrade(&users_androids));
    // The file view stays for as long as the service runs, whether or not anyone's Android does.
    // Without WinFsp it is shown once WinFsp is installed, which the settings app offers.
    let _guest_drive = {
        let build = build.to_owned();
        dsx_files::guest_view::host::ShownDrive::start(
            guest_files,
            Arc::new(move |line: &str| eprintln!("{build}: {line}")),
        )
    };
    if !beside_installation {
        take_old_trace_markers(&config, &*store, build);
        move_user_disks(&config, build);
    }
    let host_memory: Arc<dyn HostMemory> = Arc::new(WindowsHostMemory);
    let mut service = dsa_host_core::android_api::service(androids.clone(), build)
        .with_data_reset(Arc::new(crate::data_reset::windows_data_reset(
            config.clone(),
        )))
        .with_settings(Arc::clone(&store), facts)
        .with_organization_policy(Arc::clone(&org_policy))
        .with_host_memory(Arc::clone(&host_memory))
        .with_widget_placements(Arc::new(dsa_host_core::widgets::FileWidgetPlacements::new(
            config.settings_dir(),
        )))
        .with_host_logs({
            let config = config.clone();
            Arc::new(move |sid: &str| host_logs_of(&config, sid))
        })
        // `dsa logcat` reads logd through Android's kernel: the service opens that connection,
        // which no user's program may, and gives it to the caller.
        .with_log_readers(Arc::new(|address, user, process| {
            guest_address::give_log_reader(address, user, process)
                .map(|handle| handle.map(dsa_host_core::host_api::LogReader::Put))
        }))
        .with_device_identities(
            Arc::new(FileDeviceIdentities::new(config.settings_dir())),
            {
                let config = config.clone();
                Arc::new(move |_: &str| current_image_build(&config, identity_images.as_deref()))
            },
        )
        // The defaults the settings show are what this PC says it is now.
        .with_computer_identity(Arc::new(crate::computer_identity::read))
        // The default ARM translator of the image the next start boots: only an x86_64 image
        // has one.
        .with_default_arm_translation({
            let config = config.clone();
            Arc::new(move |_: &str| {
                current_image_dir(&config, translator_images.as_deref())
                    .and_then(|dir| dsa_host_core::arm_translation::default_package(&dir))
            })
        });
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
    if let Some(source) = android_version {
        service = service.with_guest_version(source);
    }
    // Google Play, for a user who asks: downloaded from LiteGapps and made ready in the
    // service's own temporary folder, where nothing stays once the image is made. A DSA from
    // before kept the downloaded packages in the machine's DSA folder; what it kept there goes
    // as the service starts.
    service = service.with_gapps(
        dsa_host_core::gapps::Source::new(
            Arc::new(web(crate::VERSION)),
            config.machine_root().tmp().join("gapps"),
        )
        .with_old_package_dir(config.machine_root().gapps()),
    );
    // microG updates itself in the turns of the update checks.
    if let Some(turns) = update_turns {
        service = service.with_update_turns(turns);
    }
    // Each user's add-ons, on their add-on disk: in the machine's folder for them when their
    // Android disk is in their profile, else near it.
    service = service.with_addon_disks({
        let config = config.clone();
        Arc::new(move |sid: &str| {
            let user = config.user_guest(sid).map_err(|e| e.to_string())?;
            if user.disk_in_profile {
                crate::machine_user_folder::prepare(&config.machine_root(), sid)?;
            }
            Ok(AddonDisk::of_user(user.addon_disk, Format::Vhd))
        })
    });
    if let Some(versions) = version_store {
        service = service.with_android_versions(Arc::new(versions));
    } else if let Some(disabled) = updates_disabled {
        service = service.with_android_versions(Arc::new(disabled));
    }
    if let Some(settings) = program {
        let check_interval = config
            .update
            .as_ref()
            .map(|update| update.check_interval_hours.max(1))
            .unwrap_or(24);
        // Setup replaces this program's file; the service reads its version from there and
        // restarts into it when it is newer than this process.
        let installer = match std::env::current_exe() {
            Ok(program) => SetupInstaller::for_service(program, stop_signal.clone()),
            Err(error) => {
                eprintln!("{build}: this service cannot find its own program file: {error}");
                SetupInstaller::default()
            }
        };
        let updates = ProgramUpdates::new(
            settings,
            Box::new(web(crate::VERSION)),
            Box::new(installer),
            androids.clone(),
            program_status,
            build,
        );
        let switch = Arc::clone(&store);
        updates.follow_switch(Box::new(move || switch.machine().program_updates));
        let channel = Arc::clone(&store);
        updates.follow_channel(Box::new(move || channel.machine().release_channel()));
        store.ring_on_machine_change(updates.bell());
        service = service.with_program_updates(updates.clone());
        let stop = stop_signal.clone();
        if let Err(error) = thread::Builder::new()
            .name("dsa-program-updates".into())
            .spawn(move || {
                updates.run(
                    &stop,
                    Timing {
                        first_check: Duration::from_secs(60),
                        check_interval: Duration::from_secs(check_interval * 3600),
                        retry: Duration::from_secs(60),
                    },
                )
            })
        {
            eprintln!("{build}: starting the program update check failed: {error}");
        }
    }
    let service = Arc::new(service);
    let served = service.serve(Box::new(listener), stop_signal);
    eprintln!("{build}: stopping every user's Android");
    let not_stopped = androids.stop_all(grace);
    // Each step of the stop has its line, so that a stop that hangs says after which one.
    if not_stopped.is_empty() {
        eprintln!("{build}: every user's Android has stopped");
    } else {
        eprintln!("{build}: not every user's Android stopped in the time it has");
    }
    served
        .map_err(|error| format!("the local API could not take connections any more: {error}"))?;
    if not_stopped.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "these users' Android did not stop: {}",
            not_stopped
                .iter()
                .map(|(user, state)| format!("{user} ({state})"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// Where this installation's preset file would be. A preset installer (such as a16) leaves installer-preset.json beside the program.
fn installer_preset_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr5_a_start_readies_a_disk_in_the_users_folder_with_the_users_rights() {
        let me = crate::pipe::current_user_sid().unwrap();
        let folder = std::env::temp_dir().join("dsa-service-disk-rights");
        let json = serde_json::json!({
            "kernel": "C:\\Program Files\\DSA\\kernel\\vmlinux",
            "system_image": "C:\\Program Files\\DSA\\images\\16.0.2\\system.vhdx",
            "data_dir": folder,
        });
        let config = HostConfig::parse(&json.to_string()).unwrap();
        let mut guest = config.user_guest(&me).unwrap();
        assert!(
            disk_rights(&guest, &me).is_none(),
            "the configuration's folder is the service's own"
        );
        guest.disk_in_profile = true;
        let run = |sid: &str| {
            let mut ran = false;
            let done = disk_rights(&guest, sid).unwrap()(&mut || ran = true);
            (done, ran)
        };
        assert_eq!(run(&me), (Ok(()), true));
        let (why, ran) = run("S-1-5-21-1-2-3-999999");
        assert!(why.unwrap_err().contains("is not signed in"));
        assert!(!ran, "the work waits for the user's rights");
    }

    #[test]
    fn nfr5_a_log_of_a_user_is_only_opened_when_it_is_a_plain_file_they_may_read() {
        let me = crate::pipe::current_user_sid().unwrap();
        let dir = std::env::temp_dir().join(format!("dsa-service-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (log, linked) = (dir.join("dsa-wm.log"), dir.join("linked.log"));
        std::fs::write(&log, "wm: started").unwrap();
        let text = std::io::read_to_string(open_as(&me, &log).unwrap()).unwrap();
        assert_eq!(text, "wm: started");
        let missing = open_as(&me, &dir.join("missing.log")).unwrap_err();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
        std::fs::hard_link(&log, &linked).unwrap();
        assert!(open_as(&me, &linked).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
