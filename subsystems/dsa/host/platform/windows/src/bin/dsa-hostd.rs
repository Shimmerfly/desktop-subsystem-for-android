//! dsa-hostd: runs each user's Android, its kernel a program of this host, and its control
//! channel.
//!
//! ```text
//! dsa-hostd <config.json>          this user's Android, driven from standard input
//! dsa-hostd serve <config.json>    the local API in the foreground, one Android per user
//! dsa-hostd service <config.json>  the same, as a Windows service
//! dsa-hostd remove-images <folder> removes the downloaded images (the uninstaller runs it)
//! dsa-hostd remove-updates <folder> removes the downloaded setup files (the same)
//! dsa-hostd remove-machine-data <folder> removes the settings, logs and tmp folder (the same)
//! dsa-hostd remove-user-data       removes every user's shortcuts, files and keys DSA made,
//!                                  keeping their Android disk (the same)
//! dsa-hostd stop-programs <folder> ends every DSA program running from the program folder or
//!                                  from a user's app windows, in every session (the
//!                                  installer runs it before it replaces the files)
//! dsa-hostd start-window-managers  starts the window manager beside this program for every
//!                                  signed-in user (the installer runs it at the end)
//! dsa-hostd hold-service           keeps the service from being started (the installer
//!                                  runs it before it stops the service)
//! dsa-hostd release-service [--start]
//!                                  lets the service start again and stops one started from
//!                                  the old files (the installer runs it once the new files
//!                                  are in place; with --start, when it rolls back)
//! dsa-hostd restart-service        waits for the service to stop, ends the programs left
//!                                  from the old files, and starts the service and the window
//!                                  managers again (the service runs it to restart into files
//!                                  setup replaced under it)
//! dsa-hostd remove-hvsocket-registrations
//!                                  removes the Hyper-V socket registrations of versions that
//!                                  ran Android in a VM (the installer runs it every time)
//! dsa-hostd set-firewall-rules <folder>
//!                                  makes the firewall's rules for the program of Android's
//!                                  processes in the program folder, unless they were made
//!                                  before (the installer runs it every time)
//! dsa-hostd undo-firewall-rules <folder>
//!                                  takes them back when the installation that made them fails
//! dsa-hostd remove-firewall-rules <folder>
//!                                  removes every rule of that program, and the apps' own
//!                                  programs with theirs (the uninstaller runs it)
//! dsa-hostd install-image <folder> [<config.json>]
//!                                  installs the Android image in <folder> (a signed
//!                                  hosted-images.json and its files) through the update checks, for
//!                                  `dsa android install-image`; the configuration is the
//!                                  installed one unless named
//! dsa-hostd check-setup <folder> [<config.json>]
//!                                  checks the setup file in <folder> against the signed
//!                                  program.json beside it, as an update is checked, and
//!                                  prints its version and path (the development build's
//!                                  install script runs it before setup)
//! ```
//!
//! Without a mode it starts the Android of the user who runs it, waits for the guest's channel
//! daemon to connect and pass the protocol handshake, and prints every state change. Commands
//! on standard input: `start`, `stop`, `freeze`, `status`, `quit`. End of input also quits;
//! quitting stops Android first.
//!
//! `serve` and `service` answer the local API on a named pipe and run each caller's own
//! Android. `serve` stops on Ctrl+C. `service` is what the installer registers; it writes its
//! messages to `log_file`, since a service has no console. Both stop every Android before they
//! exit.

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("dsa-hostd runs on Windows only");
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match windows_host::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dsa-hostd: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
mod windows_host {
    use std::io::BufRead;
    use std::sync::{Arc, OnceLock};
    use std::thread;
    use std::time::Duration;

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Console::{
        SetConsoleCtrlHandler, SetStdHandle, STD_ERROR_HANDLE,
    };

    use dsa_host_core::power::PowerHub;
    use dsa_host_core::queue::Bell;
    use dsa_host_core::session::SessionState;
    use dsa_host_windows::account::current_user_sid;
    use dsa_host_windows::host_config::{expand_locations, HostConfig};
    use dsa_host_windows::{scm, service};

    const USAGE: &str = "usage: dsa-hostd [serve | service] <config.json> | \
                         dsa-hostd remove-images <folder> | dsa-hostd remove-updates <folder> | \
                         dsa-hostd remove-machine-data <folder> | dsa-hostd remove-user-data | \
                         dsa-hostd stop-programs <folder> | dsa-hostd start-window-managers | \
                         dsa-hostd hold-service | dsa-hostd release-service [--start] | \
                         dsa-hostd restart-service | dsa-hostd remove-hvsocket-registrations | \
                         dsa-hostd set-firewall-rules <folder> | \
                         dsa-hostd undo-firewall-rules <folder> | \
                         dsa-hostd remove-firewall-rules <folder> | \
                         dsa-hostd install-image <folder> [<config.json>] | \
                         dsa-hostd ready-image <config.json> | \
                         dsa-hostd check-setup <folder> [<config.json>]";

    fn build() -> String {
        format!("dsa-hostd {}", dsa_host_windows::VERSION)
    }

    fn read_config(path: &str) -> Result<HostConfig, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))?;
        // The installer lets the user choose both folders, so the file names them as
        // {data} (the file's own folder) and {program} (this program's folder).
        let data = std::path::Path::new(path)
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_default();
        let program = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
            .unwrap_or_default();
        let mut config = HostConfig::parse(&expand_locations(&text, &data, &program))
            .map_err(|e| e.to_string())?;
        // Every installation records what its package carries beside the configuration,
        // which upgrades keep as the user left it.
        let package_path = data.join(dsa_host_windows::host_config::INSTALLED_PACKAGE_FILE);
        match std::fs::read_to_string(&package_path) {
            Ok(text) => match dsa_host_windows::host_config::InstalledPackage::parse(
                &expand_locations(&text, &data, &program),
            ) {
                Ok(package) => {
                    config.apply_package(&package);
                }
                Err(error) => config
                    .package_notes
                    .push(format!("ignoring {}: {error}", package_path.display())),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => config
                .package_notes
                .push(format!("reading {}: {error}", package_path.display())),
        }
        // A portable installation keeps the images beside its data folder rather than in it,
        // and the installer records where: the store is read there.
        if let (Some(images), Some(_)) = (
            dsa_host_windows::paths::images_folder(),
            config.images_dir.as_ref(),
        ) {
            config.images_dir = Some(images);
        }
        config.machine_root = Some(data);
        Ok(config)
    }

    pub fn run() -> Result<(), String> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.as_slice() {
            [mode, path] if mode == "serve" => serve_in_foreground(read_config(path)?),
            [mode, path] if mode == "service" => run_service(path.clone()),
            [mode, path] if mode == "remove-images" => {
                use dsa_host_windows::uninstall::{installer_folder, remove_downloaded_images};
                remove_downloaded_images(&installer_folder(path))
            }
            // The terminal's profiles, which the service wrote for every user.
            [mode] if mode == "remove-terminal-profiles" => {
                dsa_host_windows::terminal_profiles::remove()
            }
            [mode, path] if mode == "remove-updates" => {
                use dsa_host_windows::uninstall::{installer_folder, remove_downloaded_updates};
                remove_downloaded_updates(&installer_folder(path))
            }
            [mode, path] if mode == "remove-machine-data" => {
                use dsa_host_windows::paths::MachineRoot;
                use dsa_host_windows::uninstall::{installer_folder, remove_machine_files};
                for why in remove_machine_files(&MachineRoot::at(installer_folder(path))) {
                    eprintln!("{why}");
                }
                Ok(())
            }
            // remove-start-menu is the name earlier packages used.
            [mode] if mode == "remove-user-data" || mode == "remove-start-menu" => {
                remove_every_users_data();
                Ok(())
            }
            [mode, path] if mode == "stop-programs" => {
                use dsa_host_windows::installer_actions::stop_dsa_programs;
                use dsa_host_windows::uninstall::installer_folder;
                for why in stop_dsa_programs(&installer_folder(path)) {
                    eprintln!("{why}");
                }
                Ok(())
            }
            [mode] if mode == "start-window-managers" => {
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                // The window manager and DSA's notification area icon, as signing in starts both.
                for name in ["dsa-wm.exe", "dsa-tray.exe"] {
                    let program = exe.with_file_name(name);
                    for why in dsa_host_windows::window_manager::start_for_signed_in_users(&program)
                    {
                        eprintln!("{why}");
                    }
                }
                Ok(())
            }
            [mode] if mode == "hold-service" => hold_service(),
            [mode] if mode == "release-service" => release_service(false),
            [mode, start] if mode == "release-service" && start == "--start" => {
                release_service(true)
            }
            [mode] if mode == "restart-service" => restart_service(),
            // Versions that ran Android in a VM registered its Hyper-V socket ports for the
            // whole machine.
            [mode] if mode == "remove-hvsocket-registrations" => {
                use dsa_host_windows::earlier_registrations::{
                    remove_earlier_registrations, Removal,
                };
                let (done, failed) = remove_earlier_registrations();
                for removal in done {
                    match removal {
                        Removal::Removed(guid) => eprintln!("removed the registration of {guid}"),
                        Removal::NotOurs(guid, name) => eprintln!(
                            "left the registration of {guid}: another program's ({})",
                            name.as_deref().unwrap_or("no name")
                        ),
                        Removal::Absent(_) => {}
                    }
                }
                for why in failed {
                    eprintln!("{why}");
                }
                Ok(())
            }
            [mode, folder] if mode == "set-firewall-rules" => {
                use dsa_host_windows::firewall_rules::make;
                use dsa_host_windows::uninstall::installer_folder;
                use dsx_setup::firewall::Made;
                let made = make(&installer_folder(folder))?;
                eprintln!(
                    "{}",
                    match made {
                        Made::Rules => "the firewall's rules are made",
                        Made::Before =>
                            "the firewall's rules were made before and stay as they are",
                        Made::Answered => "the program has rules already, which stay as they are",
                    }
                );
                Ok(())
            }
            [mode, folder] if mode == "undo-firewall-rules" => {
                use dsa_host_windows::uninstall::installer_folder;
                dsa_host_windows::firewall_rules::undo(&installer_folder(folder))
            }
            [mode, folder] if mode == "remove-firewall-rules" => {
                use dsa_host_windows::uninstall::installer_folder;
                use dsa_host_windows::{app_programs, firewall_rules};
                let program_folder = installer_folder(folder);
                let of_apps = firewall_rules::OfApps {
                    program_folder: program_folder.clone(),
                };
                for left in app_programs::clear(&program_folder, &of_apps) {
                    eprintln!("{left}");
                }
                let notice = program_folder.join(app_programs::ends::NOTICE);
                if let Err(why) = dsx_setup::endings::clear(&notice) {
                    eprintln!("{why}");
                }
                firewall_rules::remove(&program_folder)
            }
            [mode, folder] if mode == "check-setup" => check_setup(folder, None),
            [mode, folder, config] if mode == "check-setup" => check_setup(folder, Some(config)),
            // The installer runs it once its files are in place: the image it brought is ready to
            // start, and its compressed system disk is gone.
            [mode, config] if mode == "ready-image" => ready_image(config),
            [mode, folder] if mode == "install-image" => install_image(folder, None),
            [mode, folder, config] if mode == "install-image" => {
                install_image(folder, Some(config))
            }
            [path] if path != "serve" && path != "service" => one_android(read_config(path)?),
            _ => Err(USAGE.into()),
        }
    }

    /// The installed configuration: `dsa-hostd.json` in the data folder the installer
    /// recorded, or in `%ProgramData%\DSA` when it recorded none.
    fn installed_config() -> std::path::PathBuf {
        dsa_host_windows::paths::MachineRoot::installed().config_file()
    }

    /// The keys the installed configuration (or the one named) trusts for the release lists.
    fn trusted_keys(
        config: Option<&String>,
    ) -> Result<(HostConfig, Vec<ed25519_dalek::VerifyingKey>), String> {
        let config_path = config
            .map(std::path::PathBuf::from)
            .unwrap_or_else(installed_config);
        let config = read_config(&config_path.to_string_lossy())?;
        let keys = config
            .update
            .as_ref()
            .ok_or_else(|| {
                format!(
                    "{} trusts no release key (it has no update settings), so nothing can be \
                     checked",
                    config_path.display()
                )
            })?
            .keys()
            .map_err(|e| e.to_string())?;
        Ok((config, keys))
    }

    /// Checks the setup file in `folder` against the signed program list beside it, as the
    /// service checks an update of DSA it downloaded, and prints its version and path.
    fn check_setup(folder: &str, config: Option<&String>) -> Result<(), String> {
        let (_, keys) = trusted_keys(config)?;
        let (list, path) = dsa_host_core::update::local::check_setup_in_folder(
            std::path::Path::new(folder),
            &keys,
        )
        .map_err(|e| e.text(dsa_host_core::update::program::PRODUCT))?;
        println!("{} {}", list.version, path.display());
        Ok(())
    }

    /// Makes the system disk of the image the installed package brought
    /// (`dsa_host_core::direct_mapped_disk::worker::ready_installed_image`).
    fn ready_image(config: &str) -> Result<(), String> {
        let config = read_config(config)?;
        let image = config
            .bundled_image
            .as_ref()
            .or(config.first_image.as_ref());
        let (Some(root), Some(image)) = (&config.images_dir, image) else {
            return Ok(());
        };
        let say = |line: &str| eprintln!("{line}");
        let disks =
            dsa_host_windows::hosted_disks::open(&config.machine_root().kernel_disks(), &say);
        dsa_host_core::direct_mapped_disk::worker::ready_installed_image(&disks, root, image, &say)
    }

    /// Installs the Android image in `folder` into the image store the service boots from,
    /// trusting the keys the service trusts: the same signature, rules and hash checks as a
    /// downloaded update. The service picks it up as it does a downloaded image: at the next
    /// start of Android, or by restarting a running Android once no app window is open.
    fn install_image(folder: &str, config: Option<&String>) -> Result<(), String> {
        use dsa_host_core::update::local::install_from_folder;
        use dsa_host_core::update::store::ImageStore;
        let (config, keys) = trusted_keys(config)?;
        let (Some(root), Some(configured)) = (&config.images_dir, &config.first_image) else {
            return Err(
                "the configuration names no image store (images_dir and first_image), so \
                 there is nothing to install into"
                    .into(),
            );
        };
        let first = config.bundled_image.as_ref().unwrap_or(configured);
        let store = ImageStore::open_as(root, first, &build()).map_err(|e| e.to_string())?;
        // This process records the image, not the service, so it updates the terminal's
        // profiles when the image brings another Android version.
        dsa_host_windows::terminal_profiles::follow(&store);
        let folder = std::path::Path::new(folder);
        let mut shown = None;
        let image = install_from_folder(&store, folder, &keys, &mut |copy| {
            let percent = (copy.done as u128 * 100)
                .checked_div(copy.total as u128)
                .unwrap_or(100);
            if shown != Some(percent / 10) {
                shown = Some(percent / 10);
                eprintln!("copying Android {}: {percent}%", copy.image.version);
            }
        })
        .map_err(|e| e.to_string())?;
        println!(
            "Android {} is installed and boots on trial at the next start of Android; a \
             running Android restarts into it once no app window is open (dsa android restart \
             restarts it now). If it does not finish booting, the service goes back to the \
             image before it.",
            image.version
        );
        Ok(())
    }

    /// The service the installer registers.
    const SERVICE: &str = "DsaHost";
    /// How long stopping the service may take: every user's Android stops first.
    const SERVICE_STOP_WAIT: Duration = Duration::from_secs(300);

    /// Before setup stops the service to replace it: holds it so nothing starts it again
    /// meanwhile. The `dsa` command starts a stopped service when a client cannot reach it,
    /// and the settings app runs it every few seconds, so the old service came back the moment
    /// setup stopped it and kept its files in use. It is stopped here as well: every user's
    /// Android shuts down first, and setup's own step gives a service half a minute before it
    /// ends it.
    fn hold_service() -> Result<(), String> {
        // A first installation has no service yet.
        if let Err(why) = scm::set_start_type(SERVICE, scm::StartType::Disabled) {
            eprintln!("{why}");
            return Ok(());
        }
        if let Err(why) = scm::stop_and_wait(SERVICE, SERVICE_STOP_WAIT) {
            eprintln!("{why}");
        }
        Ok(())
    }

    /// Once setup has put the new files in place (or, with `start`, when setup is rolled
    /// back): the service starts with Windows again. A service that is running now was
    /// started from the old files after setup stopped it, so it is stopped, for setup to start
    /// the new one; with `start` the service is started here, as setup's rollback cannot while
    /// it is held.
    fn release_service(start: bool) -> Result<(), String> {
        if let Err(why) = scm::set_start_type(SERVICE, scm::StartType::Automatic) {
            eprintln!("{why}");
            return Ok(());
        }
        if start {
            if let Err(why) =
                scm::WindowsServiceStarter::new(SERVICE, "DSA", SERVICE_STOP_WAIT).start()
            {
                eprintln!("{why}");
            }
            return Ok(());
        }
        match scm::stop_and_wait(SERVICE, SERVICE_STOP_WAIT) {
            Ok(true) => eprintln!(
                "the service was running from the old files while setup replaced them; it was \
                 stopped, so the new one starts"
            ),
            Ok(false) => {}
            Err(why) => eprintln!("{why}"),
        }
        Ok(())
    }

    /// Restarts the service into the program files installed now, as a service that setup
    /// installed past asks once it has stopped: waits for it to stop, ends every DSA program
    /// still running from the old files in every session (the window managers, their
    /// renderers, the app windows, the settings app; each speaks the old local API and would
    /// be refused), starts the service, and starts every signed-in user's window manager from
    /// the new files.
    fn restart_service() -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let folder = exe
            .parent()
            .map(std::path::Path::to_path_buf)
            .ok_or("this program is in no folder")?;
        scm::wait_until_stopped(SERVICE, SERVICE_STOP_WAIT)?;
        for why in dsa_host_windows::installer_actions::stop_dsa_programs(&folder) {
            eprintln!("{why}");
        }
        scm::WindowsServiceStarter::new(SERVICE, "DSA", Duration::from_secs(60)).start()?;
        for name in ["dsa-wm.exe", "dsa-tray.exe"] {
            for why in
                dsa_host_windows::window_manager::start_for_signed_in_users(&folder.join(name))
            {
                eprintln!("{why}");
            }
        }
        Ok(())
    }

    /// Removes, for every user with a profile, the Start menu shortcuts, files and registry
    /// keys DSA made for them, keeping their Android disk. A user whose local application data
    /// was moved is found where it went, and also where it would be by default.
    fn remove_every_users_data() {
        use dsa_host_windows::paths::{
            default_local_app_data, start_menu_programs_in_profile, UserRoot,
        };
        use dsa_host_windows::uninstall::remove_user_files;
        for (sid, profile) in dsa_host_windows::profile::profiles() {
            let programs = start_menu_programs_in_profile(&profile);
            let default_local = default_local_app_data(&profile);
            let local = dsa_host_windows::profile::local_app_data(&sid)
                .unwrap_or_else(|_| default_local.clone());
            let mut roots = vec![UserRoot::in_local_app_data(&local)];
            if local != default_local {
                roots.push(UserRoot::in_profile(&profile));
            }
            // The folder at the location the installer recorded, when it is another.
            if let Ok(root) = dsa_host_windows::paths::user_root_of(&sid) {
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
            for root in &roots {
                for why in remove_user_files(root, &programs) {
                    eprintln!("{sid}: {why}");
                }
            }
            for why in dsa_host_windows::user_registry::remove_user_keys(&sid, &local) {
                eprintln!("{sid}: {why}");
            }
            for why in dsa_host_windows::installed_apps::remove_for_user(&sid, &profile) {
                eprintln!("{why}");
            }
        }
    }

    static CONSOLE_STOP: OnceLock<dsa_transport::Stop> = OnceLock::new();

    unsafe extern "system" fn on_console_control(_kind: u32) -> BOOL {
        if let Some(stop) = CONSOLE_STOP.get() {
            stop.stop();
        }
        1
    }

    fn serve_in_foreground(config: HostConfig) -> Result<(), String> {
        let stop = dsa_transport::Stop::new();
        let _ = CONSOLE_STOP.set(stop.clone());
        // SAFETY: a handler with the right signature, installed once.
        unsafe { SetConsoleCtrlHandler(Some(on_console_control), 1) };
        service::serve(config, &build(), stop)
    }

    fn run_service(path: String) -> Result<(), String> {
        scm::run_as_service(Box::new(move |stop| {
            let config = read_config(&path)?;
            if let Some(log) = &config.log_file {
                redirect_stderr(log)?;
            }
            service::serve(config, &build(), stop)
        }))
    }

    /// Sends everything written to standard error to the end of `path`, and keeps the file
    /// bounded as every host log is (`dsa_host_core::log_file`): standard error becomes a pipe
    /// that a thread reads and writes through a `RotatingLog`, which moves the file aside when
    /// the bytes written add up to its check and the file is over the limit. Nothing looks at
    /// the file on a timer, and the thread wakes only when something is written.
    fn redirect_stderr(path: &std::path::Path) -> Result<(), String> {
        use std::os::windows::io::FromRawHandle;

        use dsa_host_core::log_file::{LogThread, RotatingLog};
        use windows_sys::Win32::System::Pipes::CreatePipe;

        let mut log = RotatingLog::open(path)
            .map_err(|e| format!("opening the log {}: {e}", path.display()))?;
        let mut read: HANDLE = std::ptr::null_mut();
        let mut write: HANDLE = std::ptr::null_mut();
        // SAFETY: out pointers to two handles; no security attributes, so neither is
        // inherited by a child process.
        if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 64 * 1024) } == 0 {
            return Err(format!(
                "making the log's pipe: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: the read end just made, owned by this file from now on.
        let reader = unsafe { std::fs::File::from_raw_handle(read as _) };
        // SAFETY: a valid handle, which standard error keeps for the life of the process.
        if unsafe { SetStdHandle(STD_ERROR_HANDLE, write) } == 0 {
            let why = std::io::Error::last_os_error();
            // SAFETY: the write end just made, which nothing else has.
            unsafe { CloseHandle(write) };
            return Err(format!("writing the log to {}: {why}", path.display()));
        }
        let log = LogThread::start(reader, move |bytes| {
            let _ = log.write(bytes);
        })
        .map_err(|e| format!("starting the service's log: {e}"))?;
        // The process ends soon after the service says it stopped, and the thread with it.
        let write = write as usize;
        scm::before_stopped(move || {
            // What is written from here on goes nowhere, as in a program without a standard
            // error.
            // SAFETY: a plain call.
            unsafe { SetStdHandle(STD_ERROR_HANDLE, std::ptr::null_mut()) };
            // SAFETY: the pipe's write end, which stays open as long as the process: a thread may
            // be writing a line to it right now.
            let write = unsafe { std::fs::File::from_raw_handle(write as _) };
            log.finish(&mut &*std::mem::ManuallyDrop::new(write));
        });
        Ok(())
    }

    /// The Android of the user who runs this, as the service runs it, driven from standard input.
    fn one_android(config: HostConfig) -> Result<(), String> {
        let sid = current_user_sid()?;
        let build = build();
        // The guest's battery follows the computer's power.
        let power = Arc::new(PowerHub::new(dsa_host_core::IDENTITY.guest));
        let disks = dsa_host_windows::hosted_disks::start(
            &config.machine_root().kernel_disks(),
            dsa_host_core::direct_mapped_disk::worker::current_image(
                None,
                config.configured_image_dir(),
            ),
            Arc::new(|line: &str| eprintln!("{line}")),
        );
        let android = service::create_user_android(
            &config,
            &build,
            &sid,
            None,
            Some(&power),
            Some(&disks),
            None,
        )?;
        let power_stop = dsa_transport::Stop::new();
        {
            let (power, stop) = (Arc::clone(&power), power_stop.clone());
            thread::spawn(move || dsa_host_windows::power::follow(power, stop));
        }
        // And the computer's sleep, for as long as this runs.
        let _sleep_watch = dsa_host_windows::power::watch_sleep(Arc::clone(&power))
            .map_err(|why| eprintln!("Android will not hear when the computer sleeps: {why}"))
            .ok();
        // Each change of the state is printed, as the session rings for it.
        let changed = Bell::new();
        android.ring_on_status_change(&changed);
        {
            let (android, changed) = (Arc::clone(&android), changed.clone());
            thread::spawn(move || {
                let (mut seen, mut last) = (0, None);
                while changed.wait(&mut seen) {
                    let now = (android.state(), android.last_reason());
                    if last.as_ref() != Some(&now) {
                        match &now.1 {
                            Some(reason) => println!("state: {} ({reason})", now.0),
                            None => println!("state: {}", now.0),
                        }
                        last = Some(now);
                    }
                }
            });
        }

        println!(
            "{build}: starting the Android of {sid}; commands: start, stop, freeze, status, quit"
        );
        android.start();
        for line in std::io::stdin().lock().lines() {
            match line.map_err(|e| e.to_string())?.trim() {
                "start" => android.start(),
                "stop" => android.stop(),
                "freeze" => {
                    if let Err(why) = android.freeze() {
                        println!("not frozen: {why}");
                    }
                }
                "status" => match android.last_reason() {
                    Some(reason) => println!("status: {} (last: {reason})", android.state()),
                    None => println!("status: {}", android.state()),
                },
                "quit" => break,
                "" => {}
                other => println!(
                    "unknown command {other:?}; commands: start, stop, freeze, status, quit"
                ),
            }
        }

        power_stop.stop();
        android.stop();
        let deadline =
            std::time::Instant::now() + Duration::from_secs(config.stop_timeout_secs + 15);
        let mut seen = 0;
        while android.state() != SessionState::Stopped {
            if !changed.wait_until(&mut seen, Some(deadline))
                || std::time::Instant::now() >= deadline
            {
                return Err(format!(
                    "Android did not stop: {}",
                    android.last_reason().unwrap_or_default()
                ));
            }
        }
        changed.close();
        Ok(())
    }
}
