//! The app window host of Desktop Subsystem for Android.
//!
//! Each Android app runs its own copy of this program,
//! `%LOCALAPPDATA%\DSA\apps\<package>\<Label>.exe`, which carries the app's name and icon, so
//! Task Manager and the taskbar show the app as itself. It connects to the DSA Window Manager
//! in the same session, opens the app's task
//! windows and shows their frames, and ends when the app's last window closes. Started by the
//! user rather than the window manager (from the app's Start menu shortcut, say), it starts
//! Android and the window manager when they are not running, then asks for the app.
//!
//! `dsa-app-window.exe --boot-animation`, which the settings app's About page runs, shows only
//! the waiting window's boot animation, looping until the user closes it; it starts nothing
//! and asks the service nothing.
#![windows_subsystem = "windows"]

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("dsa-app-window runs on Windows only");
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::sync::Arc;

    use dsa_host_windows::app_window::launch::{
        ensure_android, ensure_window_manager, pipe_exists, prepare_app, run_in_background,
        run_program, tell_user, window_manager_path, StartingWindow, START_WINDOW_MANAGER,
    };
    use dsa_host_windows::app_window::{
        argument, package_of, run, use_app_user_model_id, HostSetup, PACKAGE_ARGUMENT,
        PIPE_ARGUMENT, STARTED_BY_WINDOW_MANAGER,
    };
    use dsa_host_windows::compositor::current_session;
    use dsa_host_windows::compositor::hosts::pipe_name;
    use dsa_host_windows::compositor::log::{default_app_window_log_file, note, CompositorLogger};
    use dsa_host_windows::pipe::{NamedPipeConnector, SameUserPipeConnector};

    let logger = CompositorLogger::open(default_app_window_log_file())
        .ok()
        .map(Arc::new);
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Started by the settings app's About page: the waiting window plays the boot animation
    // until the user closes it, and the program ends with it. Android is not started, and
    // the process keeps Windows' usual scheduling, as nothing in it waits on Android.
    if dsa_host_core::compositor::boot_splash::SplashPurpose::of(&args)
        == dsa_host_core::compositor::boot_splash::SplashPurpose::Preview
    {
        dsa_host_windows::compositor::log::log_panics_to(logger.clone());
        dsa_host_windows::compositor::log::log_crashes_to(logger.clone());
        let mut api = dsa_host_windows::pipe::NamedPipeConnector {
            name: dsa_host_windows::host_config::DEFAULT_PIPE_NAME.into(),
        };
        return match dsa_host_windows::app_window::launch::preview_boot_animation(
            &mut api,
            logger.clone(),
        ) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(why) => {
                note(logger.as_deref(), &format!("boot animation preview: {why}"));
                std::process::ExitCode::FAILURE
            }
        };
    }
    // Its windows show frames and take touches whether or not one has the focus.
    if let Err(why) = dsa_host_windows::scheduling::raise_this_process() {
        note(logger.as_deref(), &why);
    }
    dsa_host_windows::compositor::log::input_trace_to(logger.clone());
    dsa_host_windows::compositor::log::log_panics_to(logger.clone());
    // A crash inside a driver or Windows never reaches the panic hook; this writes it too.
    dsa_host_windows::compositor::log::log_crashes_to(logger.clone());
    let program = std::env::current_exe().unwrap_or_default();
    // Run as the installed window host by an app's program that was made from an earlier
    // one: that program is made again and run in its place.
    if let Some(code) = dsa_host_windows::app_exe::run_hand_over(&args, &program, &|line| {
        note(logger.as_deref(), line)
    }) {
        return std::process::ExitCode::from(code);
    }
    // Started by the service to ask the computer's administrator to approve one of the app's
    // root requests (the UAC prompt under this program's name and icon), or to say whether a
    // screen reader runs in this session, which gives that prompt longer.
    if let Some(code) = dsa_host_windows::root_approval::run_helper(&args, &program) {
        note(
            logger.as_deref(),
            &format!("root approval: the helper ended with code {code}"),
        );
        return std::process::ExitCode::from(code.min(255) as u8);
    }
    // Opened on an .apk file or a split-APK bundle in Explorer: the app is installed in
    // Android, and the user is told how that went.
    if let Some(path) = dsa_host_windows::app_window::apk_install::install_request(&args) {
        use dsa_host_windows::app_window::apk_install;
        use dsa_host_windows::app_window::launch::tell_user_done;
        const TITLE: &str = "Desktop Subsystem for Android";
        // The install window shows the APK before installing it; the message box below is
        // for a machine without it.
        if let Some(window) = apk_install::install_window(&program) {
            match run_program(&window, &apk_install::install_window_arguments(&path)) {
                Ok(()) => return std::process::ExitCode::SUCCESS,
                Err(why) => note(
                    logger.as_deref(),
                    &format!("the APK install window did not start ({why}); installing here"),
                ),
            }
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let window_manager_pipe = pipe_name(current_session());
        let api_pipe = dsa_host_windows::host_config::DEFAULT_PIPE_NAME;
        let mut starting = None;
        let installed = apk_install::open(&path).and_then(|mut apk| {
            prepare_app(
                || {
                    ensure_window_manager(
                        &mut dsa_host_windows::pipe::PipeStarts::new(&window_manager_pipe),
                        || pipe_exists(&window_manager_pipe),
                        || match window_manager_path(Some(program.as_path())) {
                            Some(window_manager) => run_in_background(&window_manager, ""),
                            None => Err("the DSA Window Manager is not installed".into()),
                        },
                        START_WINDOW_MANAGER,
                    )
                },
                || {
                    ensure_android(
                        &mut NamedPipeConnector {
                            name: api_pipe.into(),
                        },
                        || starting = Some(StartingWindow::show(logger.clone())),
                    )
                },
            )?;
            let outcome = apk_install::install(
                &mut NamedPipeConnector {
                    name: api_pipe.into(),
                },
                &mut apk,
            );
            drop(starting.take());
            outcome
        });
        drop(starting);
        return match installed {
            Ok(outcome) => {
                let (text, good) = apk_install::result_text(
                    &name,
                    &outcome,
                    dsa_host_windows::ui_language::user_language(),
                );
                note(
                    logger.as_deref(),
                    &format!("{}: {} ({})", path.display(), outcome, outcome.status),
                );
                if good {
                    tell_user_done(TITLE, &text);
                    std::process::ExitCode::SUCCESS
                } else {
                    tell_user(TITLE, &text);
                    std::process::ExitCode::FAILURE
                }
            }
            Err(why) => {
                note(
                    logger.as_deref(),
                    &format!("{}: not installed: {why}", path.display()),
                );
                tell_user(
                    TITLE,
                    &apk_install::failure_text(
                        &name,
                        &why,
                        dsa_host_windows::ui_language::user_language(),
                    ),
                );
                std::process::ExitCode::FAILURE
            }
        };
    }

    // Opened from a file's context menu in Explorer: the file goes to Android, which asks the
    // user which app opens it.
    if let Some((path, action)) = dsa_host_windows::app_window::host_file::file_request(&args) {
        use dsa_host_windows::app_window::host_file;
        const TITLE: &str = "Desktop Subsystem for Android";
        let window_manager_pipe = pipe_name(current_session());
        let api_pipe = dsa_host_windows::host_config::DEFAULT_PIPE_NAME;
        let mut starting = None;
        let sent = host_file::read(&path, action).and_then(|file| {
            prepare_app(
                || {
                    ensure_window_manager(
                        &mut dsa_host_windows::pipe::PipeStarts::new(&window_manager_pipe),
                        || pipe_exists(&window_manager_pipe),
                        || match window_manager_path(Some(program.as_path())) {
                            Some(window_manager) => run_in_background(&window_manager, ""),
                            None => Err("the DSA Window Manager is not installed".into()),
                        },
                        START_WINDOW_MANAGER,
                    )
                },
                || {
                    ensure_android(
                        &mut NamedPipeConnector {
                            name: api_pipe.into(),
                        },
                        || starting = Some(StartingWindow::show(logger.clone())),
                    )
                },
            )?;
            let sent = host_file::send(
                &mut NamedPipeConnector {
                    name: api_pipe.into(),
                },
                &file,
            );
            drop(starting.take());
            sent
        });
        drop(starting);
        return match sent {
            Ok(()) => {
                note(
                    logger.as_deref(),
                    &format!("asked Android to {action} {}", path.display()),
                );
                std::process::ExitCode::SUCCESS
            }
            Err(why) => {
                note(
                    logger.as_deref(),
                    &format!("{}: not sent to Android: {why}", path.display()),
                );
                let file = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                tell_user(
                    TITLE,
                    &dsa_host_windows::app_window::messages::file_not_opened(&file, &why),
                );
                std::process::ExitCode::FAILURE
            }
        };
    }
    // Opened from a "DSA Files" shortcut an earlier version made and the user pinned: Android's
    // shared storage opens in Explorer, Android starting first when it is not running.
    if args
        .iter()
        .any(|arg| arg == dsa_host_windows::android_files::ANDROID_FILES_ARGUMENT)
    {
        use dsa_host_windows::android_files;
        const TITLE: &str = "Desktop Subsystem for Android";
        let api_pipe = dsa_host_windows::host_config::DEFAULT_PIPE_NAME;
        let mut starting = None;
        let opened = ensure_android(
            &mut NamedPipeConnector {
                name: api_pipe.into(),
            },
            || starting = Some(StartingWindow::show(logger.clone())),
        )
        .and_then(|()| {
            // The files door first, the address the navigation pane keeps; then the session's
            // own address. Explorer is only given a path that answers: given one that does not,
            // it opens the user's Documents instead and says nothing.
            const WAIT: std::time::Duration = std::time::Duration::from_secs(90);
            let door = android_files::register_in_navigation_pane();
            let door_error = match door {
                Ok(path) => match android_files::reachable(&path, WAIT) {
                    Ok(()) => return Ok(path),
                    Err(why) => why,
                },
                Err(why) => why,
            };
            note(
                logger.as_deref(),
                &format!("the files door did not answer: {door_error}"),
            );
            let path = android_files::locate(&mut NamedPipeConnector {
                name: api_pipe.into(),
            })?;
            android_files::reachable(&path, WAIT)
                .map(|()| path)
                .map_err(|why| format!("{why} (and the files door: {door_error})"))
        })
        .and_then(|path| android_files::open_in_explorer(&path).map(|()| path));
        drop(starting);
        return match opened {
            Ok(path) => {
                note(
                    logger.as_deref(),
                    &format!("opened Android's files at {path}"),
                );
                std::process::ExitCode::SUCCESS
            }
            Err(why) => {
                note(
                    logger.as_deref(),
                    &format!("Android's files were not opened: {why}"),
                );
                tell_user(
                    TITLE,
                    &dsa_host_windows::app_window::messages::files_not_opened(&why),
                );
                std::process::ExitCode::FAILURE
            }
        };
    }
    let Some(package) = package_of(&program, &args) else {
        note(
            logger.as_deref(),
            &format!(
                "{} names no Android app; name one with {PACKAGE_ARGUMENT}",
                program.display()
            ),
        );
        return std::process::ExitCode::FAILURE;
    };
    // "Create desktop shortcut" in the app's jump list: a shortcut to the app goes on the
    // desktop, which needs neither the window manager nor Android. The user hears of it only
    // when it fails; the shortcut appearing is the answer.
    if dsa_host_windows::desktop_shortcuts::creates_desktop_shortcut(&args) {
        return match dsa_host_windows::desktop_shortcuts::place_program_on_desktop(
            &package, &program,
        ) {
            Ok(path) => {
                note(
                    logger.as_deref(),
                    &format!(
                        "{package}: put a shortcut on the desktop: {}",
                        path.display()
                    ),
                );
                std::process::ExitCode::SUCCESS
            }
            Err(why) => {
                note(
                    logger.as_deref(),
                    &format!("{package}: no desktop shortcut: {why}"),
                );
                let name = program
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| package.clone());
                tell_user(
                    &name,
                    &dsa_host_windows::app_window::messages::shortcut_not_made(&name, &why),
                );
                std::process::ExitCode::FAILURE
            }
        };
    }
    // From a jump list task or a desktop shortcut: that shortcut of the app is started.
    let shortcut = dsa_host_windows::desktop_shortcuts::shortcut_of(&args);
    // The app's own ID, which its Start menu shortcut carries too, so the taskbar shows the
    // app on a button of its own.
    if let Err(why) = use_app_user_model_id(&package) {
        note(logger.as_deref(), &why);
    }
    let launch = !args.iter().any(|arg| arg == STARTED_BY_WINDOW_MANAGER);
    // Started by the user while still made from an earlier window host (a shortcut clicked
    // before the window manager made it again after an update): this is the earlier
    // program, so it hands over to the installed window host, which makes it again and runs
    // it, and ends before it shows anything.
    if launch {
        match dsa_host_windows::app_exe::hand_over_if_outdated(&program, &args) {
            Some(Ok(())) => return std::process::ExitCode::SUCCESS,
            Some(Err(why)) => note(
                logger.as_deref(),
                &format!("{package}: runs from an earlier window host: {why}"),
            ),
            None => {}
        }
    }
    let window_manager_pipe =
        argument(&args, PIPE_ARGUMENT).unwrap_or_else(|| pipe_name(current_session()));
    let api_pipe = dsa_host_windows::host_config::DEFAULT_PIPE_NAME;
    // The trace switches are the service's settings, read once before the first trace line.
    if let Err(why) = dsa_host_windows::compositor::log::read_trace_settings(
        api_pipe,
        &format!("dsa-app-window {}", dsa_host_windows::VERSION),
    ) {
        note(
            logger.as_deref(),
            &format!("the trace settings could not be read ({why}); the traces stay off"),
        );
    }
    let title = program
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| package.clone());

    // Opened by the user (from the Start menu, a pinned button or Windows search): the window
    // manager and Android are started first when they are not running.
    let mut starting = None;
    if launch {
        let prepared = prepare_app(
            || {
                ensure_window_manager(
                    &mut dsa_host_windows::pipe::PipeStarts::new(&window_manager_pipe),
                    || pipe_exists(&window_manager_pipe),
                    || match window_manager_path(Some(program.as_path())) {
                        Some(window_manager) => run_in_background(&window_manager, ""),
                        None => Err("the DSA Window Manager is not installed".into()),
                    },
                    START_WINDOW_MANAGER,
                )
            },
            || {
                ensure_android(
                    &mut NamedPipeConnector {
                        name: api_pipe.into(),
                    },
                    || starting = Some(StartingWindow::show(logger.clone())),
                )
            },
        );
        if let Err(why) = prepared {
            note(logger.as_deref(), &format!("{package}: {why}"));
            drop(starting);
            tell_user(
                &title,
                &dsa_host_windows::app_window::messages::app_not_opened(&title, &why),
            );
            return std::process::ExitCode::FAILURE;
        }
    }

    // The waiting window stays until the app's first window opens, so something the user
    // opened is never missing from the screen and the taskbar in between: the windows' thread
    // closes it as that window opens, and the app's own button appears beside the waiting
    // window's. An app that never opens a window does not leave it on the screen for longer
    // than core's wait.
    let first_window = starting.map(|window| {
        let control = window.detach();
        control.close_after(dsa_host_core::compositor::boot_splash::APP_WINDOW_WAIT);
        Box::new(move || control.close()) as dsa_host_windows::app_window::window::FirstWindow
    });

    let setup = HostSetup {
        package: package.clone(),
        launch,
        shortcut: shortcut.filter(|_| launch),
        connector: Box::new(SameUserPipeConnector {
            name: window_manager_pipe,
        }),
        input: Box::new(NamedPipeConnector {
            name: api_pipe.into(),
        }),
        process_id: std::process::id(),
        logger: logger.clone(),
        listing: Arc::default(),
        listed: None,
        first_window,
        accessibility: Some(Arc::new(move || {
            Box::new(NamedPipeConnector {
                name: api_pipe.into(),
            }) as Box<dyn dsa_transport::Connector>
        })),
    };
    match run(setup) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            note(logger.as_deref(), &format!("{package}: {why}"));
            std::process::ExitCode::FAILURE
        }
    }
}
