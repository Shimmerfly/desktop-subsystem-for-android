//! The Start menu shortcuts of the apps installed in the user's Android: real shortcut files
//! made by the shell in a folder of this test's own, read back the way the Start menu and
//! Windows search read them, and the window manager that keeps them as Android's apps change.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::android_api::conformance::{FakeAndroids, RunningService};
use dsa_host_core::app_programs::WindowProgram;
use dsa_host_core::compositor::FakeRenderer;
use dsa_host_core::tasks::{AppInfo, TaskEvent};
use dsa_host_windows::app_programs::maker::Maker;
use dsa_host_windows::app_programs::window::{StartWindow, WindowPrograms};
use dsa_host_windows::app_programs::{user_folder, Rules, Said, DSA};
use dsa_host_windows::app_window::launch::{ensure_window_manager, prepare_app};
use dsa_host_windows::app_window::{
    this_process_app_user_model_id, use_app_user_model_id, PACKAGE_ARGUMENT,
};
use dsa_host_windows::compositor::{Compositor, CompositorConfig};
use dsa_host_windows::desktop_shortcuts::Desktop;
use dsa_host_windows::start_menu::{
    app_user_model_id, ComApartment, ShellLinks, Shortcut, Shortcuts, StartMenu, StartMenuSetup,
};
use dsa_transport::local::{self, MemoryLocalConnector, Peer};
use dsa_transport::{Connection, Connector, Listener, TransportError};

const WINDOW_HOST: &str = env!("CARGO_BIN_EXE_dsa-app-window");
const WAIT: Duration = Duration::from_secs(20);
const USER: &str = "test-user";

fn fresh_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("start-menu")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

const SID: &str = "S-1-5-21-1-2-3-1001";

/// A firewall that is not this computer's.
struct NoRules;

impl Rules for NoRules {
    fn make(&self, _: &Path, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn follow(&self, _: &Path, _: &Path, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn remove(&self, _: &[PathBuf]) -> Result<(), String> {
        Ok(())
    }
}

/// The service's part: the programs of the apps Android lists, made in a folder of the test's.
struct Service {
    dsa: PathBuf,
    apps: Mutex<Vec<AppInfo>>,
    /// Whether nobody answers.
    away: Mutex<bool>,
}

impl Service {
    fn maker(&self) -> Maker<'_> {
        Maker::with_access(&DSA, &self.dsa, SID, &NoRules, "D:P(A;OICI;FA;;;WD)".into())
    }

    /// Android lists `apps`, which the service hears before the window manager.
    fn lists(&self, apps: &[AppInfo]) {
        *self.apps.lock().unwrap() = apps.to_vec();
        for app in apps {
            let said = Said {
                package: app.package_name.clone(),
                label: app.label.clone(),
                icon: Some(app.icon_png.clone()),
                listed: true,
                ..Said::default()
            };
            assert_eq!(self.maker().follow(&said), Ok(Vec::new()));
        }
    }
}

impl WindowPrograms for Service {
    fn window_programs(
        &self,
        packages: &[&str],
    ) -> Result<Vec<Result<WindowProgram, String>>, String> {
        if *self.away.lock().unwrap() {
            return Err("nobody answers".into());
        }
        let of = |package: &&str| {
            let programs = self.maker().programs(package)?;
            let program = programs.ok_or("no installed app")?.window;
            Ok(WindowProgram {
                program: program.to_string_lossy().into_owned(),
                icon: "an icon".into(),
            })
        };
        Ok(packages.iter().map(of).collect())
    }

    fn window_opens(&self, _: &str, _: &mut StartWindow<'_>) -> Result<(), String> {
        unreachable!("no window opens here")
    }

    fn window_runs(&self, _: &str) -> Result<bool, String> {
        unreachable!("no window opens here")
    }

    fn shortcuts_followed(&self, package: &str) -> Result<(), String> {
        self.maker().shortcuts_followed(package)
    }
}

fn setup(name: &str) -> (StartMenuSetup, Arc<Service>) {
    let dir = fresh_dir(name);
    let dsa = dir.join("DSA");
    std::fs::create_dir_all(&dsa).unwrap();
    for program in ["dsa-app-window.exe", "dsa-process.exe", "dsa-app.exe"] {
        std::fs::copy(WINDOW_HOST, dsa.join(program)).unwrap();
    }
    let service = Arc::new(Service {
        dsa: dsa.clone(),
        apps: Mutex::default(),
        away: Mutex::default(),
    });
    let setup = StartMenuSetup {
        programs: service.clone(),
        programs_dir: user_folder(&dsa, SID),
        portable: false,
        apps_dir: dir.join("apps"),
        menu: StartMenu {
            dir: dir.join("Programs"),
            note: dir.join("start-menu.json"),
        },
        desktop: Some(Desktop {
            dir: dir.join("Desktop"),
            note: dir.join("desktop-shortcuts.json"),
        }),
        pins: vec![dir.join("TaskBar"), dir.join("ImplicitAppShortcuts")],
    };
    (setup, service)
}

/// Android lists `apps`, and the Start menu follows.
fn sync(setup: &(StartMenuSetup, Arc<Service>), apps: &[AppInfo]) -> Vec<String> {
    setup.1.lists(apps);
    setup.0.sync(apps, &ShellLinks)
}

/// The 256-pixel PNG of the DSA icon, standing in for an app's launcher icon.
fn png() -> Vec<u8> {
    let icon = include_bytes!("../installer/setup-ui/assets/logo.ico");
    dsa_exe_resources::parse_ico(icon)
        .unwrap()
        .into_iter()
        .find(|image| image.width == 0)
        .unwrap()
        .data
}

fn app(package: &str, label: &str) -> AppInfo {
    AppInfo {
        package_name: package.into(),
        label: label.into(),
        icon_png: png(),
        ..Default::default()
    }
}

fn shortcut(setup: &(StartMenuSetup, Arc<Service>), file: &str) -> Shortcut {
    ShellLinks
        .read(&setup.0.menu.dir.join(file))
        .unwrap_or_else(|why| panic!("{file}: {why}"))
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn fr7_each_installed_app_gets_a_shortcut_that_opens_it_under_its_own_app_id() {
    let _com = ComApartment::enter();
    let setup = setup("each");
    let problems = sync(
        &setup,
        &[
            app("com.example.clock", "Clock"),
            app("com.example.maps", "Maps"),
        ],
    );
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(
        files(&setup.0.menu.dir),
        vec!["Clock.lnk".to_string(), "Maps.lnk".to_string()]
    );

    let clock = shortcut(&setup, "Clock.lnk");
    let program = setup
        .0
        .programs_dir
        .join("com.example.clock")
        .join("Clock (DSA).exe");
    assert!(program.is_file(), "the app's window program is made");
    assert_eq!(clock.target, program);
    assert_eq!(
        clock.arguments,
        format!("{PACKAGE_ARGUMENT} com.example.clock")
    );
    assert_eq!(clock.icon, (program.clone(), 0));
    assert_eq!(clock.app_user_model_id, "Thisisthepy.DSA.com.example.clock");
    assert_eq!(
        clock.app_user_model_id,
        app_user_model_id("com.example.clock")
    );
    assert_ne!(
        shortcut(&setup, "Maps.lnk").app_user_model_id,
        clock.app_user_model_id,
        "each app is grouped on its own taskbar button"
    );
}

#[test]
fn fr7_a_removed_app_loses_its_shortcut() {
    let _com = ComApartment::enter();
    let setup = setup("removed");
    sync(
        &setup,
        &[
            app("com.example.clock", "Clock"),
            app("com.example.maps", "Maps"),
        ],
    );
    let problems = sync(&setup, &[app("com.example.clock", "Clock")]);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(files(&setup.0.menu.dir), vec!["Clock.lnk".to_string()]);

    sync(&setup, &[]);
    assert!(files(&setup.0.menu.dir).is_empty());
}

#[test]
fn fr7_a_renamed_app_has_its_shortcut_renamed() {
    let _com = ComApartment::enter();
    let setup = setup("renamed");
    let problems = sync(&setup, &[app("com.example.clock", "Clock")]);
    assert!(problems.is_empty(), "{problems:?}");
    let folder = setup.0.programs_dir.join("com.example.clock");
    let clock = folder.join("Clock (DSA).exe");
    // The user pinned the app to the taskbar (Windows copies the Start menu shortcut) and put
    // it on the desktop.
    let pinned = shortcut(&setup, "Clock.lnk");
    let pin = setup.0.pins[0].join("Clock.lnk");
    let implicit = setup.0.pins[1].join("abc123").join("Clock.lnk");
    std::fs::create_dir_all(pin.parent().unwrap()).unwrap();
    std::fs::create_dir_all(implicit.parent().unwrap()).unwrap();
    ShellLinks.write(&pin, &pinned).unwrap();
    ShellLinks.write(&implicit, &pinned).unwrap();
    let desktop = setup.0.desktop.as_ref().unwrap();
    let entry = dsa_host_windows::start_menu::MenuEntry {
        package: "com.example.clock".into(),
        label: "Clock".into(),
        program: clock.clone(),
    };
    desktop.place_app(&entry, &ShellLinks).unwrap();
    assert_eq!(files(&desktop.dir), vec!["Clock.lnk".to_string()]);

    let problems = sync(&setup, &[app("com.example.clock", "Alarm")]);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(files(&setup.0.menu.dir), vec!["Alarm.lnk".to_string()]);
    // The program's file follows the app's name, and the one of the old name is gone.
    let program = folder.join("Alarm (DSA).exe");
    assert!(program.is_file());
    assert!(!clock.exists());
    assert_eq!(shortcut(&setup, "Alarm.lnk").target, program);
    assert_eq!(shortcut(&setup, "Alarm.lnk").icon, (program.clone(), 0));
    // Every shortcut followed it in the same step.
    for pin in [&pin, &implicit] {
        let now = ShellLinks.read(pin).unwrap();
        assert_eq!(now.target, program, "{}", pin.display());
        assert_eq!(now.icon, (program.clone(), 0));
        assert_eq!(now.app_user_model_id, pinned.app_user_model_id);
        assert_eq!(now.arguments, pinned.arguments);
    }
    assert_eq!(files(&desktop.dir), vec!["Alarm.lnk".to_string()]);
    assert_eq!(
        ShellLinks
            .read(&desktop.dir.join("Alarm.lnk"))
            .unwrap()
            .target,
        program
    );
}

#[test]
fn fr7_a_shortcut_whose_program_is_gone_is_pointed_at_the_apps_program_again() {
    // An earlier release left the Start menu shortcut, the desktop shortcuts and the taskbar
    // pin pointing at a program it made in the user's folder, of a name that is gone, and one of
    // another name beside it.
    use dsa_host_windows::start_menu::{menu_entries, repair_pins};
    let _com = ComApartment::enter();
    let setup = setup("repair");
    let package = "com.android.vending";
    let folder = setup.0.apps_dir.join(package);
    std::fs::create_dir_all(&folder).unwrap();
    let other = folder.join("Google Play Store.exe");
    std::fs::copy(WINDOW_HOST, &other).unwrap();
    std::fs::write(folder.join("made.json"), b"{}").unwrap();
    let window = folder.join("window.json");
    std::fs::write(&window, b"what the window remembers").unwrap();
    let gone = folder.join("Store.exe");
    let stale = Shortcut {
        target: gone.clone(),
        arguments: format!("{PACKAGE_ARGUMENT} {package}"),
        icon: (gone.clone(), 0),
        working_dir: folder.clone(),
        description: "Play Store (Desktop Subsystem for Android)".into(),
        app_user_model_id: app_user_model_id(package),
    };
    std::fs::create_dir_all(&setup.0.menu.dir).unwrap();
    ShellLinks
        .write(&setup.0.menu.dir.join("Play Store.lnk"), &stale)
        .unwrap();
    std::fs::write(
        &setup.0.menu.note,
        format!(r#"{{"shortcuts":{{"{package}":"Play Store.lnk"}}}}"#),
    )
    .unwrap();
    let root = setup.0.menu.note.parent().unwrap().to_path_buf();
    let pins = root.join("TaskBar");
    std::fs::create_dir_all(&pins).unwrap();
    ShellLinks
        .write(&pins.join("Play Store.lnk"), &stale)
        .unwrap();
    // Someone else's pin is never touched, even when its program is gone too.
    let foreign = Shortcut {
        target: root.join("missing.exe"),
        arguments: String::new(),
        icon: (root.join("missing.exe"), 0),
        working_dir: root.clone(),
        description: String::new(),
        app_user_model_id: "Example.Other".into(),
    };
    ShellLinks.write(&pins.join("Other.lnk"), &foreign).unwrap();
    let desktop = setup.0.desktop.as_ref().unwrap();
    std::fs::create_dir_all(&desktop.dir).unwrap();
    let on_desktop = desktop.dir.join("Play Store.lnk");
    ShellLinks.write(&on_desktop, &stale).unwrap();
    let app_shortcut = desktop.dir.join("Search.lnk");
    let search = Shortcut {
        arguments: format!("{PACKAGE_ARGUMENT} {package} --shortcut search"),
        icon: (folder.join("shortcuts").join("search.ico"), 0),
        ..stale.clone()
    };
    ShellLinks.write(&app_shortcut, &search).unwrap();
    std::fs::write(
        &desktop.note,
        serde_json::json!({ "apps": { package: {
            "app": on_desktop,
            "shortcuts": { "search": app_shortcut },
        } } })
        .to_string(),
    )
    .unwrap();

    // DSA starts and Android lists the app: every shortcut to the app runs the program
    // the service made before the earlier ones go.
    let apps = [app(package, "Play Store")];
    let problems = sync(&setup, &apps);
    assert!(problems.is_empty(), "{problems:?}");
    let folder = setup.0.programs_dir.join(package);
    let program = folder.join("Play Store (DSA).exe");
    assert!(program.is_file(), "the program is named after the app");
    assert!(!other.exists());
    assert!(window.is_file(), "what is no program stays");
    assert_eq!(shortcut(&setup, "Play Store.lnk").target, program);

    let pin = ShellLinks.read(&pins.join("Play Store.lnk")).unwrap();
    assert_eq!(pin.target, program);
    assert_eq!(pin.icon, (program.clone(), 0));
    assert_eq!(pin.working_dir, folder);
    assert_eq!(pin.arguments, stale.arguments);
    assert_eq!(pin.app_user_model_id, app_user_model_id(package));
    assert_eq!(ShellLinks.read(&pins.join("Other.lnk")).unwrap(), foreign);

    assert_eq!(ShellLinks.read(&on_desktop).unwrap().target, program);
    let search_now = ShellLinks.read(&app_shortcut).unwrap();
    assert_eq!(search_now.target, program);
    assert_eq!(search_now.arguments, search.arguments);
    assert_eq!(search_now.icon, search.icon, "its own icon stays");

    // A pin left pointing at a program that is gone, with no other program beside the app's,
    // is pointed at it when the list of installed apps comes.
    let late = pins.join("Late.lnk");
    ShellLinks.write(&late, &stale).unwrap();
    let entries = menu_entries(&setup.0.programs_dir, &apps);
    assert!(repair_pins(std::slice::from_ref(&pins), &entries, &ShellLinks).is_empty());
    assert_eq!(ShellLinks.read(&late).unwrap().target, program);
    ShellLinks.write(&app_shortcut, &search).unwrap();
    assert!(desktop.keep_in_step(&entries, &ShellLinks).is_empty());
    assert_eq!(ShellLinks.read(&app_shortcut).unwrap().target, program);
}

#[test]
fn fr7_the_shortcuts_stay_while_the_service_does_not_answer() {
    let _com = ComApartment::enter();
    let setup = setup("away");
    let apps = [app("com.example.clock", "Clock")];
    assert!(sync(&setup, &apps).is_empty());
    let before = shortcut(&setup, "Clock.lnk");
    *setup.1.away.lock().unwrap() = true;
    assert_eq!(setup.0.sync(&apps, &ShellLinks).len(), 1);
    assert_eq!(shortcut(&setup, "Clock.lnk"), before);
}

#[test]
fn fr7_an_app_without_a_program_of_its_own_opens_in_dsas() {
    let _com = ComApartment::enter();
    let setup = setup("none");
    // The service has not heard of it.
    let problems = setup
        .0
        .sync(&[app("com.example.clock", "Clock")], &ShellLinks);
    assert_eq!(problems.len(), 1, "{problems:?}");
    let clock = shortcut(&setup, "Clock.lnk");
    assert_eq!(clock.target, setup.1.dsa.join("dsa-app-window.exe"));
    assert_eq!(clock.arguments, "--package com.example.clock");
}

#[test]
fn fr7_a_shortcut_dsa_did_not_make_is_never_touched() {
    let _com = ComApartment::enter();
    let setup = setup("foreign");
    std::fs::create_dir_all(&setup.0.menu.dir).unwrap();
    let foreign = Shortcut {
        target: PathBuf::from(r"C:\Windows\System32\notepad.exe"),
        arguments: String::new(),
        icon: (PathBuf::from(r"C:\Windows\System32\notepad.exe"), 0),
        working_dir: PathBuf::from(r"C:\Windows\System32"),
        description: "Someone else's clock".into(),
        app_user_model_id: "Example.Clock".into(),
    };
    ShellLinks
        .write(&setup.0.menu.dir.join("Clock.lnk"), &foreign)
        .unwrap();

    sync(&setup, &[app("com.example.clock", "Clock")]);
    assert_eq!(
        files(&setup.0.menu.dir),
        vec![
            "Clock (com.example.clock).lnk".to_string(),
            "Clock.lnk".to_string()
        ]
    );
    assert_eq!(shortcut(&setup, "Clock.lnk"), foreign);

    sync(&setup, &[]);
    assert_eq!(files(&setup.0.menu.dir), vec!["Clock.lnk".to_string()]);
    assert_eq!(shortcut(&setup, "Clock.lnk"), foreign);
}

#[test]
fn fr7_the_app_window_program_takes_its_apps_own_id() {
    use_app_user_model_id("com.example.clock").unwrap();
    assert_eq!(
        this_process_app_user_model_id().as_deref(),
        Some("Thisisthepy.DSA.com.example.clock")
    );
}

#[test]
fn fr7_opening_an_app_starts_the_window_manager_before_it_waits_for_android() {
    let order = std::cell::RefCell::new(Vec::new());
    prepare_app(
        || {
            order.borrow_mut().push("window manager");
            Ok(())
        },
        || {
            order.borrow_mut().push("android");
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(*order.borrow(), ["window manager", "android"]);

    let failed = prepare_app(
        || Err("not installed".to_string()),
        || panic!("Android would wait for a renderer that is not coming"),
    );
    assert!(failed.is_err());
}

/// Says the window manager's pipe began listening as many times as `events`, one for each
/// wait, and counts the waits and the deadlines they were given.
struct Listening {
    events: u32,
    waits: u32,
    deadlines: Vec<Instant>,
}

impl Listening {
    fn after(events: u32) -> Listening {
        Listening {
            events,
            waits: 0,
            deadlines: Vec::new(),
        }
    }
}

impl dsa_host_core::follower::ServiceStarts for Listening {
    fn arm(&mut self) {}
    fn wait(&mut self, _: &dsa_transport::Stop) {
        unreachable!("the wait for the window manager always has its time limit");
    }
    fn wait_until(&mut self, _: &dsa_transport::Stop, deadline: Instant) -> bool {
        self.waits += 1;
        self.deadlines.push(deadline);
        if self.events == 0 {
            return false;
        }
        self.events -= 1;
        true
    }
}

#[test]
fn fr7_opening_an_app_starts_the_window_manager_only_when_it_is_not_running() {
    let mut starts = 0;
    let mut listening = Listening::after(0);
    ensure_window_manager(
        &mut listening,
        || true,
        || {
            starts += 1;
            Ok(())
        },
        WAIT,
    )
    .unwrap();
    assert_eq!(starts, 0);
    assert_eq!(listening.waits, 0);

    let mut listening = Listening::after(1);
    let mut asked = 0;
    ensure_window_manager(
        &mut listening,
        || {
            asked += 1;
            asked > 2
        },
        || {
            starts += 1;
            Ok(())
        },
        WAIT,
    )
    .unwrap();
    assert_eq!(starts, 1);
    // Looked for before the start, once after it, and once when the pipe began listening.
    assert_eq!(asked, 3);

    let mut listening = Listening::after(0);
    let never = ensure_window_manager(&mut listening, || false, || Ok(()), WAIT);
    assert!(never.is_err());
}

#[test]
fn nfr3_the_wait_for_the_window_manager_wakes_once_per_listening_pipe_and_has_only_its_deadline() {
    // Three pipes of other window managers come and go before this one's: the wait wakes
    // once for each and looks once each time, and every wait ends at the same deadline.
    let mut listening = Listening::after(4);
    let mut looked = 0;
    let started = Instant::now();
    ensure_window_manager(
        &mut listening,
        || {
            looked += 1;
            looked > 5
        },
        || Ok(()),
        WAIT,
    )
    .unwrap();
    assert_eq!(listening.waits, 4);
    assert_eq!(looked, 6);
    let deadline = listening.deadlines[0];
    assert!(listening.deadlines.iter().all(|at| *at == deadline));
    assert!(deadline >= started + WAIT);
    assert!(deadline <= Instant::now() + WAIT);
}

/// Connects to the in-memory local API as [`USER`].
struct AsUser(MemoryLocalConnector);

impl Connector for AsUser {
    fn connect(&mut self, _: Duration) -> Result<Box<dyn Connection>, TransportError> {
        self.0.connect_as(Peer {
            user: USER.into(),
            administrator: false,
        })
    }
}

/// Waits until `check` holds of the files in `dir`, looking again each time Windows says a
/// file in it was made, renamed or deleted (`FindFirstChangeNotificationW`).
fn wait_for_files(dir: &std::path::Path, what: &str, mut check: impl FnMut() -> bool) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
        FILE_NOTIFY_CHANGE_FILE_NAME,
    };
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    std::fs::create_dir_all(dir).unwrap();
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: a change notification on the folder, closed below; the name outlives the call.
    let changes =
        unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 0, FILE_NOTIFY_CHANGE_FILE_NAME) };
    assert!(
        changes != INVALID_HANDLE_VALUE,
        "the changes in {} cannot be followed: {}",
        dir.display(),
        std::io::Error::last_os_error()
    );
    let deadline = Instant::now() + WAIT;
    // In place before the first look, so no change after it is missed.
    let held = loop {
        if check() {
            break true;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break false;
        }
        // SAFETY: waits on the notification this function owns, and arms it again.
        unsafe {
            WaitForSingleObject(
                changes,
                left.as_millis().min(u128::from(u32::MAX - 1)) as u32,
            );
            FindNextChangeNotification(changes);
        }
    };
    // SAFETY: closes the notification once.
    unsafe { FindCloseChangeNotification(changes) };
    assert!(held, "timed out waiting for {what}");
}

#[test]
fn fr7_the_window_manager_keeps_the_start_menu_in_step_with_androids_apps() {
    let (api_listener, api_connector) = local::pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(Box::new(api_listener), androids.clone());
    let unbound = || -> Result<Box<dyn Listener>, TransportError> {
        Err(TransportError::Unsupported("no VM in this test".into()))
    };
    let setup = setup("window-manager");
    setup.1.lists(&[
        app("com.example.clock", "Clock"),
        app("com.example.maps", "Maps"),
    ]);
    let menu_dir = setup.0.menu.dir.clone();
    let compositor = Compositor::with_custom_transport(
        CompositorConfig {
            ..Default::default()
        },
        Arc::new(FakeRenderer::new()),
        Box::new(move || Box::new(AsUser(api_connector.clone())) as Box<dyn Connector>),
        Box::new(move |_| unbound()),
        Box::new(move |_| unbound()),
    )
    .with_window_hosts(
        Box::new(|| {
            let (listener, _) = dsa_transport::memory::pair();
            Ok(Box::new(listener) as Box<dyn Listener>)
        }),
        Box::new(NoHosts),
    )
    .with_start_menu(setup.0);
    let stop = dsa_transport::Stop::new();
    let flag = stop.clone();
    let thread = thread::spawn(move || compositor.run(flag));

    // The fake Androids say when the window manager's watch made the user's.
    let android = androids
        .wait_until(WAIT, |androids| androids.get(USER).cloned())
        .expect("timed out waiting for the window manager to watch the tasks");
    android.publish(TaskEvent::Installed(vec![
        app("com.example.clock", "Clock"),
        app("com.example.maps", "Maps"),
    ]));
    wait_for_files(&menu_dir, "both shortcuts", || files(&menu_dir).len() == 2);

    android.publish(TaskEvent::Installed(vec![app(
        "com.example.clock",
        "Clock",
    )]));
    wait_for_files(&menu_dir, "the removed app's shortcut to go", || {
        files(&menu_dir) == vec!["Clock.lnk".to_string()]
    });

    stop.stop();
    let _ = thread.join();
}

/// Starts no window host: this test has no tasks.
struct NoHosts;

impl dsa_host_windows::compositor::hosts::HostLauncher<dsa_host_core::tasks::AppInfo> for NoHosts {
    fn start(&mut self, _: &str, _: Option<&AppInfo>) -> Result<(), String> {
        Ok(())
    }

    fn start_showing(
        &mut self,
        package: &str,
        app: Option<&dsa_host_core::tasks::AppInfo>,
    ) -> Result<dsa_host_windows::compositor::hosts::ProgramIcon, String> {
        self.start(package, app)
            .map(|()| dsa_host_windows::compositor::hosts::ProgramIcon::AsGiven)
    }

    fn ended(&mut self, _package: &str, _app: Option<&dsa_host_core::tasks::AppInfo>) {}

    fn exited(&mut self, _package: &str) {}
}
