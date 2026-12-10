//! Each app's own window program: a copy of the built app window host, rewritten to carry the
//! app's name and icon, read back the way Windows reads them.
#![cfg(windows)]

use std::path::{Path, PathBuf};

use dsa_exe_resources::{
    parse_ico, CAPTION_ICON_ID, LANG_EN_US, RT_GROUP_ICON, RT_ICON, RT_RCDATA, RT_VERSION,
    SPLASH_ICON_ID,
};
use dsa_host_core::tasks::AppInfo;
use dsa_host_windows::app_exe::{
    ensure, ensure_following, ensure_installed, ensure_installed_following, program_name,
    program_path, refresh_all, refresh_waiting, template_stamp, ProgramLauncher, Refresh,
    NOTE_NAME,
};
use dsa_host_windows::start_menu::MenuEntry;
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::System::LibraryLoader::{
    FindResourceExW, LoadLibraryExW, LoadResource, LockResource, SizeofResource,
    LOAD_LIBRARY_AS_DATAFILE,
};

const TEMPLATE: &str = env!("CARGO_BIN_EXE_dsa-app-window");

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("app-exe")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// The 256-pixel PNG of the DSA icon, standing in for an app's launcher icon.
fn png() -> Vec<u8> {
    let icon = include_bytes!("../installer/setup-ui/assets/logo.ico");
    parse_ico(icon)
        .unwrap()
        .into_iter()
        .find(|image| image.width == 0)
        .unwrap()
        .data
}

fn clock() -> AppInfo {
    AppInfo {
        package_name: "com.example.clock".into(),
        label: "Clock".into(),
        icon_png: png(),
        ..Default::default()
    }
}

/// The file's `FileDescription`, as Task Manager reads it.
fn description(path: &Path) -> String {
    let path = wide(&path.to_string_lossy());
    unsafe {
        let size = GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut());
        assert!(size > 0, "no version information");
        let mut data = vec![0u8; size as usize];
        assert_ne!(
            GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()),
            0
        );
        let query = wide("\\StringFileInfo\\040904B0\\FileDescription");
        let mut value: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut length = 0u32;
        assert_ne!(
            VerQueryValueW(
                data.as_ptr().cast(),
                query.as_ptr(),
                &mut value,
                &mut length
            ),
            0,
            "no English FileDescription"
        );
        let text = std::slice::from_raw_parts(value as *const u16, length as usize);
        String::from_utf16_lossy(text)
            .trim_end_matches('\0')
            .to_string()
    }
}

/// The bytes of one resource of the file, or `None` when it has none.
fn resource(path: &Path, kind: u16, id: u16, language: u16) -> Option<Vec<u8>> {
    let path = wide(&path.to_string_lossy());
    unsafe {
        let module = LoadLibraryExW(
            path.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_AS_DATAFILE,
        );
        assert!(!module.is_null());
        let found = FindResourceExW(
            module,
            kind as usize as *const u16,
            id as usize as *const u16,
            language,
        );
        let bytes = (!found.is_null()).then(|| {
            let loaded = LoadResource(module, found);
            let size = SizeofResource(module, found) as usize;
            std::slice::from_raw_parts(LockResource(loaded) as *const u8, size).to_vec()
        });
        FreeLibrary(module);
        bytes
    }
}

#[test]
fn fr3_the_installed_window_host_carries_its_own_name() {
    assert_eq!(description(Path::new(TEMPLATE)), "DSA app window");
}

#[test]
fn fr3_an_apps_window_program_carries_its_name_and_icon() {
    let dir = fresh_dir("named");
    let (program, note) = ensure(
        Path::new(TEMPLATE),
        &dir,
        "com.example.clock",
        Some(&clock()),
    )
    .expect("making the window program");
    assert!(note.is_none());
    assert_eq!(program, dir.join("com.example.clock").join("Clock.exe"));
    assert!(dir.join("com.example.clock").join(NOTE_NAME).exists());
    assert_eq!(description(&program), "Clock");
    // The icon is the app's alone: its PNG is the first image, and the group lists only it.
    assert_eq!(resource(&program, RT_ICON, 1, 0), Some(png()));
    assert_eq!(resource(&program, RT_ICON, 2, 0), None);
    let group = resource(&program, RT_GROUP_ICON, 1, 0).expect("an icon group");
    assert_eq!(u16::from_le_bytes([group[4], group[5]]), 1);
    assert!(resource(&program, RT_VERSION, 1, LANG_EN_US).is_some());
}

#[test]
fn fr3_an_app_without_a_name_or_icon_is_named_by_its_package() {
    let dir = fresh_dir("bare");
    let (program, _) =
        ensure(Path::new(TEMPLATE), &dir, "org.example.bare", None).expect("making it");
    assert_eq!(
        program,
        dir.join("org.example.bare").join("org.example.bare.exe")
    );
    assert_eq!(description(&program), "org.example.bare");
    // It keeps the window host's own icon.
    assert!(resource(&program, RT_ICON, 2, 0).is_some());
}

#[test]
fn fr3_a_window_program_is_made_again_only_when_its_app_changes() {
    let dir = fresh_dir("again");
    let template = Path::new(TEMPLATE);
    let (program, _) = ensure(template, &dir, "com.example.clock", Some(&clock())).unwrap();
    let made = std::fs::metadata(&program).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    ensure(template, &dir, "com.example.clock", Some(&clock())).unwrap();
    assert_eq!(
        std::fs::metadata(&program).unwrap().modified().unwrap(),
        made
    );

    let renamed = AppInfo {
        label: "World Clock".into(),
        ..clock()
    };
    let (renamed_program, _) = ensure_following(
        template,
        &dir,
        "com.example.clock",
        Some(&renamed),
        &no_shortcuts,
    )
    .unwrap();
    // The program's file is named after the app, as Task Manager's Details tab shows it.
    assert_eq!(
        renamed_program,
        dir.join("com.example.clock").join("World Clock.exe")
    );
    assert_eq!(description(&renamed_program), "World Clock");
    // The program under the app's old name is gone.
    assert!(!program.exists());
}

/// A rename's shortcuts, where a test has none.
fn no_shortcuts(_: &MenuEntry) -> Vec<String> {
    Vec::new()
}

#[test]
fn fr7_a_renamed_app_gets_a_program_of_its_new_name_and_every_shortcut_follows_it() {
    use std::cell::RefCell;
    // The Play Store, named "Play Store" by the list, then described as "Google Play Store"
    // when its window opened after its data was cleared.
    let dir = fresh_dir("follows");
    let template = Path::new(TEMPLATE);
    let folder = dir.join("com.example.clock");
    let listed = AppInfo {
        label: "Play Store".into(),
        ..listed_clock(png(), 1)
    };
    let followed: RefCell<Vec<MenuEntry>> = RefCell::new(Vec::new());
    // Every shortcut is pointed at the new program while the old one is still there, so none
    // runs a file that is gone at any moment.
    let follow = |entry: &MenuEntry| {
        assert!(entry.program.is_file(), "the new program is made first");
        assert_eq!(
            std::fs::read_dir(&folder)
                .unwrap()
                .flatten()
                .filter(|file| file.path().extension().is_some_and(|ext| ext == "exe"))
                .count(),
            2,
            "the old program is removed only after the shortcuts follow"
        );
        followed.borrow_mut().push(entry.clone());
        Vec::new()
    };
    let (program, _) = ensure_installed_following(template, &dir, &listed, &follow).unwrap();
    assert_eq!(program, folder.join("Play Store.exe"));
    assert!(followed.borrow().is_empty(), "nothing was renamed");
    let window = AppInfo {
        label: "Google Play Store".into(),
        ..clock()
    };
    let (opened, _) =
        ensure_following(template, &dir, "com.example.clock", Some(&window), &follow).unwrap();
    // The list's name stays: the window's description does not rename the app.
    assert_eq!(opened, program);
    assert_eq!(description(&program), "Play Store");
    assert_eq!(
        program_path(&dir, "com.example.clock", "Google Play Store"),
        program,
        "a caller naming the app by its application label finds the program the list named"
    );
    assert!(followed.borrow().is_empty());

    // A real rename, from the list: a program of the new name, and the shortcuts follow it.
    let renamed = AppInfo {
        label: "Store".into(),
        ..listed_clock(png(), 2)
    };
    let (store, note) = ensure_installed_following(template, &dir, &renamed, &follow).unwrap();
    assert!(note.is_none(), "{note:?}");
    assert_eq!(store, folder.join("Store.exe"));
    assert_eq!(description(&store), "Store");
    assert!(!program.exists(), "the program of the old name is gone");
    assert_eq!(
        *followed.borrow(),
        vec![MenuEntry {
            package: "com.example.clock".into(),
            label: "Store".into(),
            program: store.clone(),
        }]
    );
    assert_eq!(program_path(&dir, "com.example.clock", "Store"), store);
    assert_eq!(
        dsa_host_windows::app_exe::program_label(&store).as_deref(),
        Some("Store")
    );

    // A shortcut that cannot follow keeps the old program, so it still runs something.
    let stuck = |_: &MenuEntry| vec!["the desktop is read-only".to_string()];
    let again = AppInfo {
        label: "Shop".into(),
        ..listed_clock(png(), 3)
    };
    let (shop, note) = ensure_installed_following(template, &dir, &again, &stuck).unwrap();
    assert_eq!(shop, folder.join("Shop.exe"));
    assert!(note.is_some());
    assert!(
        store.exists(),
        "the old program stays while a shortcut runs it"
    );
    followed.borrow_mut().clear();
    let (_, note) = ensure_installed_following(template, &dir, &again, &follow).unwrap();
    assert!(note.is_none(), "{note:?}");
    assert!(!store.exists());
    assert_eq!(followed.borrow().len(), 1);
}

#[test]
fn fr7_a_renamed_apps_old_program_that_runs_goes_once_its_windows_close() {
    let dir = fresh_dir("rename-running");
    let template = Path::new(TEMPLATE);
    let (clock_program, _) = ensure_installed(template, &dir, &listed_clock(png(), 1)).unwrap();
    let held = hold(&clock_program);
    let renamed = AppInfo {
        label: "Alarm".into(),
        ..listed_clock(png(), 2)
    };
    let followed = std::cell::Cell::new(0);
    let follow = |entry: &MenuEntry| {
        assert_eq!(
            entry.program,
            dir.join("com.example.clock").join("Alarm.exe")
        );
        followed.set(followed.get() + 1);
        Vec::new()
    };
    let (alarm, note) = ensure_installed_following(template, &dir, &renamed, &follow).unwrap();
    // The shortcuts run the new program already; the old one waits for its windows.
    assert_eq!(alarm, dir.join("com.example.clock").join("Alarm.exe"));
    assert_eq!(description(&alarm), "Alarm");
    assert_eq!(followed.get(), 1);
    assert!(clock_program.exists());
    assert!(
        note.is_some(),
        "it is tried again while the old program runs"
    );
    drop(held);
    let (_, note) = ensure_installed_following(template, &dir, &renamed, &follow).unwrap();
    assert!(note.is_none(), "{note:?}");
    assert!(!clock_program.exists());
    assert!(alarm.exists());
}

#[test]
fn fr3_a_window_program_is_named_after_its_app() {
    assert_eq!(program_name("com.example.clock", "Clock"), "Clock");
    assert_eq!(
        program_name("com.example.clock", "  World Clock  "),
        "World Clock"
    );
    assert_eq!(program_name("com.example.x", "시계"), "시계");
    // What Windows does not allow in a file name is taken out.
    assert_eq!(
        program_name("com.example.x", r#"a<b>c:d"e/f\g|h?i*j"#),
        "abcdefghij"
    );
    assert_eq!(program_name("com.example.x", "tab\there\n"), "tabhere");
    // Windows drops trailing dots and spaces, so they never end a name.
    assert_eq!(program_name("com.example.x", "Notes. . ."), "Notes");
    // Device names would open the device rather than a file.
    assert_eq!(program_name("com.example.x", "CON"), "CON_");
    assert_eq!(program_name("com.example.x", "nul.txt"), "nul.txt_");
    assert_eq!(program_name("com.example.x", "Com1"), "Com1_");
    assert_eq!(program_name("com.example.x", "LPT9"), "LPT9_");
    assert_eq!(program_name("com.example.x", "Console"), "Console");
    assert_eq!(program_name("com.example.x", "COM10"), "COM10");
    // A long name is cut short.
    assert_eq!(
        program_name("com.example.x", &"a".repeat(300))
            .chars()
            .count(),
        64
    );
    // Nothing usable left: the package stands in.
    for empty in ["", "   ", "...", "???", "\u{7}"] {
        assert_eq!(
            program_name("com.example.x", empty),
            "com.example.x",
            "{empty:?}"
        );
    }
}

#[test]
fn fr3_apps_of_the_same_name_get_programs_of_their_own() {
    let dir = Path::new(r"C:\apps");
    let one = program_path(dir, "com.example.notes", "Notes");
    let two = program_path(dir, "org.other.notes", "Notes");
    assert_eq!(one, Path::new(r"C:\apps\com.example.notes\Notes.exe"));
    assert_eq!(two, Path::new(r"C:\apps\org.other.notes\Notes.exe"));
}

#[test]
fn fr3_a_program_of_the_earlier_layout_is_replaced() {
    let dir = fresh_dir("layout");
    std::fs::create_dir_all(&dir).unwrap();
    let old = dir.join("com.example.clock.exe");
    std::fs::copy(TEMPLATE, &old).unwrap();
    std::fs::write(dir.join("com.example.clock.json"), "{}").unwrap();
    std::fs::write(dir.join("com.example.clock.exe.new"), "").unwrap();
    let (program, _) = ensure(
        Path::new(TEMPLATE),
        &dir,
        "com.example.clock",
        Some(&clock()),
    )
    .unwrap();
    assert_eq!(program, dir.join("com.example.clock").join("Clock.exe"));
    assert!(!old.exists());
    assert!(!dir.join("com.example.clock.json").exists());
    assert!(!dir.join("com.example.clock.exe.new").exists());
}

#[test]
fn fr3_a_running_program_under_an_old_name_does_not_keep_the_old_name() {
    let dir = fresh_dir("running");
    let template = Path::new(TEMPLATE);
    let (bare, _) = ensure(template, &dir, "com.example.clock", None).unwrap();
    // Opened without sharing deletion, as a running program's file is held.
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ only
            .open(&bare)
            .unwrap()
    };
    let (program, note) = ensure_following(
        template,
        &dir,
        "com.example.clock",
        Some(&clock()),
        &no_shortcuts,
    )
    .unwrap();
    assert_eq!(program, dir.join("com.example.clock").join("Clock.exe"));
    assert_eq!(description(&program), "Clock");
    // The old one cannot go while it runs, and goes the next time once it has ended; until
    // then it is reported, so it is tried again.
    assert!(note.is_some());
    assert!(bare.exists());
    drop(held);
    let (_, note) = ensure_following(
        template,
        &dir,
        "com.example.clock",
        Some(&clock()),
        &no_shortcuts,
    )
    .unwrap();
    assert!(note.is_none(), "{note:?}");
    assert!(!bare.exists());
    assert!(program.exists());
}

/// The same icon drawn another way: other bytes of a PNG Windows reads just as well.
fn other_png() -> Vec<u8> {
    let mut png = png();
    png.push(0);
    png
}

/// `clock()` as the list of installed apps describes it, at `version`.
fn listed_clock(icon: Vec<u8>, version: i64) -> AppInfo {
    AppInfo {
        icon_png: icon,
        version_code: version,
        last_update_time_ms: 1_700_000_000_000,
        ..clock()
    }
}

/// Opens `path` without sharing deletion, as a running program's file is held.
fn hold(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ only
        .open(path)
        .unwrap()
}

/// The copies in the app's folder `folder` that were begun and never took the program's
/// place (`*.new`), by name.
fn unfinished_copies(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.to_ascii_lowercase().ends_with(".new"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn fr11_an_app_opened_as_it_is_installed_gets_its_window_program() {
    // "Launch when ready": the app's window opens while the list of installed apps, which
    // now names the app, makes the same program for its Start menu shortcut. Each used to
    // copy the window host to the same `<App>.exe.new`, and the one that came second failed
    // with "being used by another process", so the window never opened.
    let template = Path::new(TEMPLATE);
    for round in 0..12 {
        let dir = fresh_dir(&format!("installed-and-opened-{round}"));
        let start = std::sync::Barrier::new(2);
        let (window, listed) = std::thread::scope(|scope| {
            let window = scope.spawn(|| {
                start.wait();
                ensure(template, &dir, "com.example.clock", Some(&clock()))
            });
            let listed = scope.spawn(|| {
                start.wait();
                ensure_installed(template, &dir, &listed_clock(png(), 1))
            });
            (window.join().unwrap(), listed.join().unwrap())
        });
        let (program, _) = window.unwrap_or_else(|why| panic!("round {round}, window: {why}"));
        let (same, _) = listed.unwrap_or_else(|why| panic!("round {round}, list: {why}"));
        assert_eq!(program, same);
        assert_eq!(program, dir.join("com.example.clock").join("Clock.exe"));
        assert_eq!(description(&program), "Clock");
        // The note describes the program that is there.
        assert_eq!(note_of(&dir, "com.example.clock")["label"], "Clock");
        assert_eq!(
            note_of(&dir, "com.example.clock")["template"],
            template_stamp(template).unwrap()
        );
        assert_eq!(
            unfinished_copies(&dir.join("com.example.clock")),
            Vec::<String>::new()
        );
    }
}

#[test]
fn fr11_a_copy_something_else_holds_never_stops_the_program_being_made() {
    // The earlier temporary name, held open the way the other maker's copy held it.
    let dir = fresh_dir("held-copy");
    let folder = dir.join("com.example.clock");
    std::fs::create_dir_all(&folder).unwrap();
    let stale = folder.join("Clock.exe.new");
    std::fs::write(&stale, "").unwrap();
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&stale)
            .unwrap()
    };
    let (program, _) = ensure(
        Path::new(TEMPLATE),
        &dir,
        "com.example.clock",
        Some(&clock()),
    )
    .expect("the program is made beside a held copy");
    assert_eq!(description(&program), "Clock");
    drop(held);
}

#[test]
fn fr7_the_start_menu_keeps_the_program_its_window_made_until_the_app_is_updated() {
    let dir = fresh_dir("sources");
    let template = Path::new(TEMPLATE);
    let (program, _) = ensure(template, &dir, "com.example.clock", Some(&clock())).unwrap();
    let made = std::fs::metadata(&program).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    // The list draws the same icon smaller: the program the window made stays, even while
    // it runs, so no "in use" is reported.
    let held = hold(&program);
    let (same, note) = ensure_installed(template, &dir, &listed_clock(other_png(), 1)).unwrap();
    assert_eq!(same, program);
    assert!(note.is_none(), "{note:?}");
    assert_eq!(
        std::fs::metadata(&program).unwrap().modified().unwrap(),
        made
    );
    assert_eq!(resource(&program, RT_ICON, 1, 0), Some(png()));
    drop(held);
    // An update of the app brings its icon from the list.
    ensure_installed(template, &dir, &listed_clock(other_png(), 2)).unwrap();
    assert_eq!(resource(&program, RT_ICON, 1, 0), Some(other_png()));
}

#[test]
fn fr7_a_running_program_takes_its_new_icon_once_its_windows_close() {
    let dir = fresh_dir("in-use");
    let template = Path::new(TEMPLATE);
    // Made before the guest could draw the app's icon: the window host's own icon.
    let bare = AppInfo {
        icon_png: Vec::new(),
        ..clock()
    };
    let (program, _) = ensure(template, &dir, "com.example.clock", Some(&bare)).unwrap();
    assert!(resource(&program, RT_ICON, 2, 0).is_some());
    let held = hold(&program);
    let (_, note) = ensure_installed(template, &dir, &listed_clock(png(), 1)).unwrap();
    assert!(note.is_some(), "a running program cannot be replaced");
    drop(held);
    let (_, note) = ensure_installed(template, &dir, &listed_clock(png(), 1)).unwrap();
    assert!(note.is_none());
    assert_eq!(resource(&program, RT_ICON, 1, 0), Some(png()));
}

#[test]
fn fr7_a_program_that_ran_without_its_icon_takes_it_when_its_window_host_ends() {
    use dsa_host_windows::compositor::hosts::HostLauncher;
    let dir = fresh_dir("ended");
    let template = Path::new(TEMPLATE);
    let bare = AppInfo {
        icon_png: Vec::new(),
        ..clock()
    };
    let (program, _) = ensure(template, &dir, "com.example.clock", Some(&bare)).unwrap();
    let mut launcher = ProgramLauncher::new(template.to_path_buf(), dir.clone(), None);
    // The icon became known while the program ran, and its process is still ending.
    let held = hold(&program);
    launcher.ended("com.example.clock", Some(&clock()));
    // Still the window host's own icon, with all its sizes.
    assert!(resource(&program, RT_ICON, 2, 0).is_some());
    // The process ends, letting the file go, and the window manager hears of its end.
    drop(held);
    launcher.exited("com.example.clock");
    assert_eq!(resource(&program, RT_ICON, 1, 0), Some(png()));
    assert_eq!(resource(&program, RT_ICON, 2, 0), None);
}

/// The note beside the program of `package` in `dir`, as JSON.
fn note_of(dir: &Path, package: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(dir.join(package).join(NOTE_NAME)).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// Makes the note of `package` in `dir` say its program was made from another window host,
/// as the note of a program made before DSA was updated says.
fn made_from_an_older_window_host(dir: &Path, package: &str) {
    let mut note = note_of(dir, package);
    note["template"] = serde_json::Value::from("1-1");
    std::fs::write(
        dir.join(package).join(NOTE_NAME),
        serde_json::to_string(&note).unwrap(),
    )
    .unwrap();
}

/// `note` without what it says of the window host.
fn without_template(mut note: serde_json::Value) -> serde_json::Value {
    note.as_object_mut().unwrap().remove("template");
    note
}

/// Clock with its title bar's icon beside its launcher icon, made first from the list of
/// installed apps and then from its window's description, so its note has every field.
fn clock_made_from_both(dir: &Path) -> PathBuf {
    let template = Path::new(TEMPLATE);
    ensure_installed(template, dir, &listed_clock(png(), 1)).unwrap();
    let window = AppInfo {
        caption_icon_png: png(),
        ..clock()
    };
    let (program, _) = ensure(template, dir, "com.example.clock", Some(&window)).unwrap();
    program
}

#[test]
fn fr7_a_program_of_an_older_window_host_is_made_again_at_start_with_its_name_and_icon() {
    let dir = fresh_dir("refresh");
    let program = clock_made_from_both(&dir);
    let before = note_of(&dir, "com.example.clock");
    assert_eq!(before["source"], "window");
    assert_eq!(before["updated"], "1-1700000000000");
    assert_ne!(before["caption_icon"], "");
    made_from_an_older_window_host(&dir, "com.example.clock");

    // The window manager starts after DSA was updated, with Android stopped.
    let report = refresh_all(Path::new(TEMPLATE), &dir).unwrap();
    assert_eq!(report.remade, vec!["com.example.clock".to_string()]);
    assert!(report.running.is_empty(), "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");

    // The same file, so every shortcut, pin and AppUserModelID still runs it.
    assert_eq!(program, dir.join("com.example.clock").join("Clock.exe"));
    assert_eq!(description(&program), "Clock");
    assert_eq!(resource(&program, RT_ICON, 1, 0), Some(png()));
    assert_eq!(resource(&program, RT_ICON, 2, 0), None);
    assert_eq!(
        resource(&program, RT_RCDATA, SPLASH_ICON_ID, 0),
        Some(png())
    );
    assert_eq!(
        resource(&program, RT_RCDATA, CAPTION_ICON_ID, 0),
        Some(png())
    );
    // The note says the installed window host, and keeps everything else it said.
    let after = note_of(&dir, "com.example.clock");
    assert_eq!(
        after["template"],
        template_stamp(Path::new(TEMPLATE)).unwrap()
    );
    assert_eq!(without_template(after), without_template(before));
    assert_eq!(
        unfinished_copies(&dir.join("com.example.clock")),
        Vec::<String>::new()
    );

    // The next start has nothing left to do.
    let again = refresh_all(Path::new(TEMPLATE), &dir).unwrap();
    assert_eq!(again.current, 1);
    assert!(again.remade.is_empty(), "{again:?}");
}

#[test]
fn fr22_a_window_host_update_followed_by_the_installed_list_keeps_the_caption_icon() {
    let dir = fresh_dir("list-after-update");
    let template = Path::new(TEMPLATE);
    let program = clock_made_from_both(&dir);
    made_from_an_older_window_host(&dir, "com.example.clock");
    // The list of installed apps comes before the window manager made the program again: it
    // draws the same icon smaller, and has no title bar's icon.
    let (same, note) = ensure_installed(template, &dir, &listed_clock(other_png(), 1)).unwrap();
    assert_eq!(same, program);
    assert!(note.is_none(), "{note:?}");
    // Made from the installed window host, with the icons the window's description drew.
    let after = note_of(&dir, "com.example.clock");
    assert_eq!(after["template"], template_stamp(template).unwrap());
    assert_eq!(after["source"], "window");
    assert_ne!(after["caption_icon"], "");
    assert_eq!(resource(&program, RT_ICON, 1, 0), Some(png()));
    assert_eq!(
        resource(&program, RT_RCDATA, CAPTION_ICON_ID, 0),
        Some(png())
    );
}

#[test]
fn fr22_a_changed_app_icon_replaces_both_icons_of_the_program() {
    let dir = fresh_dir("list-new-icon");
    let template = Path::new(TEMPLATE);
    let program = clock_made_from_both(&dir);
    made_from_an_older_window_host(&dir, "com.example.clock");
    // The app was updated with a new icon while DSA was updated too.
    ensure_installed(template, &dir, &listed_clock(other_png(), 2)).unwrap();
    assert_eq!(resource(&program, RT_ICON, 1, 0), Some(other_png()));
    assert_eq!(resource(&program, RT_RCDATA, CAPTION_ICON_ID, 0), None);
    assert_eq!(note_of(&dir, "com.example.clock")["caption_icon"], "");
}

#[test]
fn fr22_a_program_that_lost_its_caption_icon_takes_it_from_the_next_window() {
    // An earlier release made the program again from the list, without the title bar's icon.
    let dir = fresh_dir("recover-caption");
    let template = Path::new(TEMPLATE);
    let (program, _) = ensure_installed(template, &dir, &listed_clock(png(), 1)).unwrap();
    made_from_an_older_window_host(&dir, "com.example.clock");
    // DSA is updated again: the window manager carries over what the program holds, and the
    // list leaves it as it is.
    refresh_all(template, &dir).unwrap();
    ensure_installed(template, &dir, &listed_clock(png(), 1)).unwrap();
    assert_eq!(resource(&program, RT_RCDATA, CAPTION_ICON_ID, 0), None);
    // The first description the agent sends for the app brings the foreground back.
    let window = AppInfo {
        icon_png: other_png(),
        caption_icon_png: png(),
        ..clock()
    };
    ensure(template, &dir, "com.example.clock", Some(&window)).unwrap();
    assert_eq!(
        resource(&program, RT_RCDATA, CAPTION_ICON_ID, 0),
        Some(png())
    );
    // And the next list keeps it.
    ensure_installed(template, &dir, &listed_clock(png(), 1)).unwrap();
    assert_eq!(
        resource(&program, RT_RCDATA, CAPTION_ICON_ID, 0),
        Some(png())
    );
}

#[test]
fn fr7_a_running_program_of_an_older_window_host_is_skipped_and_made_again_later() {
    use dsa_host_windows::compositor::hosts::HostLauncher;
    let dir = fresh_dir("refresh-running");
    let template = Path::new(TEMPLATE);
    let (program, _) = ensure(template, &dir, "com.example.clock", Some(&clock())).unwrap();
    made_from_an_older_window_host(&dir, "com.example.clock");
    let held = hold(&program);
    let report = refresh_all(template, &dir).unwrap();
    assert_eq!(report.running, vec!["com.example.clock".to_string()]);
    assert!(
        report.remade.is_empty() && report.failed.is_empty(),
        "{report:?}"
    );
    assert_eq!(note_of(&dir, "com.example.clock")["template"], "1-1");
    assert!(program.exists());
    assert_eq!(
        unfinished_copies(&dir.join("com.example.clock")),
        Vec::<String>::new()
    );

    // Its windows close: it is made again then, as any outdated program is.
    drop(held);
    let mut launcher = ProgramLauncher::new(template.to_path_buf(), dir.clone(), None);
    launcher.ended("com.example.clock", Some(&clock()));
    assert_eq!(
        note_of(&dir, "com.example.clock")["template"],
        template_stamp(template).unwrap()
    );

    // Or at the next start, when it had not closed before.
    made_from_an_older_window_host(&dir, "com.example.clock");
    let report = refresh_all(template, &dir).unwrap();
    assert_eq!(report.remade, vec!["com.example.clock".to_string()]);
    assert_eq!(description(&program), "Clock");
    assert_eq!(resource(&program, RT_ICON, 1, 0), Some(png()));
}

#[test]
fn fr7_a_program_of_the_installed_window_host_is_left_alone_at_start() {
    let dir = fresh_dir("refresh-current");
    let program = clock_made_from_both(&dir);
    let before = note_of(&dir, "com.example.clock");
    let made = std::fs::metadata(&program).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    let report = refresh_all(Path::new(TEMPLATE), &dir).unwrap();
    assert_eq!(report.current, 1);
    assert!(report.remade.is_empty() && report.running.is_empty() && report.failed.is_empty());
    assert_eq!(
        std::fs::metadata(&program).unwrap().modified().unwrap(),
        made
    );
    assert_eq!(note_of(&dir, "com.example.clock"), before);
}

#[test]
fn fr7_a_program_whose_icon_cannot_be_carried_over_is_left_for_the_guest() {
    // The note names an icon the program does not hold: making it again from the window host
    // would lose the icon, so it is left as it is, and the guest's description makes it.
    let dir = fresh_dir("refresh-no-icon");
    let (program, _) = ensure(
        Path::new(TEMPLATE),
        &dir,
        "com.example.clock",
        Some(&clock()),
    )
    .unwrap();
    let mut note = note_of(&dir, "com.example.clock");
    note["template"] = serde_json::Value::from("1-1");
    note["icon"] = serde_json::Value::from("beef");
    std::fs::write(
        dir.join("com.example.clock").join(NOTE_NAME),
        serde_json::to_string(&note).unwrap(),
    )
    .unwrap();
    let made = std::fs::metadata(&program).unwrap().modified().unwrap();
    let report = refresh_all(Path::new(TEMPLATE), &dir).unwrap();
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.failed[0].0, "com.example.clock");
    assert_eq!(
        std::fs::metadata(&program).unwrap().modified().unwrap(),
        made
    );
    assert_eq!(note_of(&dir, "com.example.clock"), note);
}

#[test]
fn fr7_a_launch_of_an_outdated_program_waits_for_its_refresh_at_most_two_seconds() {
    use std::time::{Duration, Instant};
    let dir = fresh_dir("refresh-launch");
    let template = Path::new(TEMPLATE);
    let (program, _) = ensure(template, &dir, "com.example.clock", Some(&clock())).unwrap();
    made_from_an_older_window_host(&dir, "com.example.clock");

    // The copy the user started hands over and ends a moment later: the refresh waits for it.
    // Its end is what lets go of the program, so the wait for it is the wait for the release.
    let held = hold(&program);
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
    });
    let waited = std::cell::Cell::new(false);
    let outcome = refresh_waiting(
        template,
        &program,
        Instant::now() + Duration::from_secs(2),
        || {
            release.join().unwrap();
            waited.set(true)
        },
    );
    assert!(waited.get(), "it waits for the copy that handed over first");
    assert_eq!(outcome, Ok(Refresh::Remade));
    assert_eq!(description(&program), "Clock");
    assert_eq!(resource(&program, RT_ICON, 1, 0), Some(png()));

    // Held for good (another window of the app runs it): the wait ends at its bound, and the
    // program runs as it is.
    made_from_an_older_window_host(&dir, "com.example.clock");
    let held = hold(&program);
    let started = Instant::now();
    let outcome = refresh_waiting(
        template,
        &program,
        started + Duration::from_millis(500),
        || {},
    );
    assert!(matches!(outcome, Ok(Refresh::Running(_))), "{outcome:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(note_of(&dir, "com.example.clock")["template"], "1-1");
    drop(held);
    assert_eq!(
        refresh_waiting(template, &program, Instant::now(), || {}),
        Ok(Refresh::Remade)
    );
    // A program already made from the installed window host needs no wait.
    assert_eq!(
        refresh_waiting(template, &program, Instant::now(), || {}),
        Ok(Refresh::Current)
    );
}

#[test]
fn nfr5_a_package_that_is_not_one_never_becomes_a_file() {
    let dir = fresh_dir("bad");
    for bad in [r"..\evil", "a/b", "", "con."] {
        assert!(
            ensure(Path::new(TEMPLATE), &dir, bad, None).is_err(),
            "{bad}"
        );
    }
    assert!(!dir.exists());
}

/// Rings a bell at each window event of one process (a window made, shown, hidden or
/// renamed), heard through `SetWinEventHook` on a thread of its own, whose message loop the
/// out-of-context hook needs. The hook is in place when [`WindowEvents::of`] returns, and is
/// removed when this is dropped.
struct WindowEvents {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WindowEvents {
    fn of(pid: u32, bell: dsa_host_core::queue::Bell) -> WindowEvents {
        use std::cell::RefCell;
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::Accessibility::{
            SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, PeekMessageW, EVENT_OBJECT_CREATE,
            EVENT_OBJECT_NAMECHANGE, MSG, PM_NOREMOVE, WINEVENT_OUTOFCONTEXT,
        };

        thread_local! {
            static RINGS: RefCell<Option<dsa_host_core::queue::Bell>> = const { RefCell::new(None) };
        }
        unsafe extern "system" fn heard(
            _hook: HWINEVENTHOOK,
            _event: u32,
            _hwnd: HWND,
            _object: i32,
            _child: i32,
            _thread: u32,
            _time: u32,
        ) {
            RINGS.with(|bell| {
                if let Some(bell) = &*bell.borrow() {
                    bell.ring();
                }
            });
        }

        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            RINGS.with(|rings| *rings.borrow_mut() = Some(bell));
            // SAFETY: this thread's own hook and message queue; the hook is removed before
            // the thread ends.
            unsafe {
                let mut message: MSG = std::mem::zeroed();
                // Makes the queue, so the quit posted on drop is not lost.
                PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                // Made, destroyed, shown, hidden, ... renamed: a run of event numbers.
                let hook = SetWinEventHook(
                    EVENT_OBJECT_CREATE,
                    EVENT_OBJECT_NAMECHANGE,
                    std::ptr::null_mut(),
                    Some(heard),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                let _ = ready_tx.send((GetCurrentThreadId(), !hook.is_null()));
                if hook.is_null() {
                    return;
                }
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                    DispatchMessageW(&message);
                }
                UnhookWinEvent(hook);
            }
        });
        let (thread_id, hooked) = ready_rx.recv().expect("the window event thread started");
        assert!(
            hooked,
            "no window event hook: {}",
            std::io::Error::last_os_error()
        );
        WindowEvents {
            thread_id,
            thread: Some(thread),
        }
    }
}

impl Drop for WindowEvents {
    fn drop(&mut self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        // SAFETY: ends the hook thread's message loop.
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Waits at most `limit` for `child` to end, on its process handle, and returns how it ended.
fn wait_for_exit(
    child: &mut std::process::Child,
    limit: std::time::Duration,
) -> Option<std::process::ExitStatus> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let millis = limit.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: the child's own process handle, which `child` keeps open.
    unsafe { WaitForSingleObject(child.as_raw_handle() as _, millis) };
    child.try_wait().unwrap()
}

/// The windows of process `pid` titled `title`.
fn windows_titled(pid: u32, title: &str) -> Vec<isize> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId,
    };
    struct Search {
        pid: u32,
        title: String,
        found: Vec<isize>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
        let search = &mut *(lparam as *mut Search);
        let mut owner = 0u32;
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner == search.pid {
            let mut buffer = [0u16; 256];
            let length = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
            if String::from_utf16_lossy(&buffer[..length.max(0) as usize]) == search.title {
                search.found.push(hwnd as isize);
            }
        }
        1
    }
    let mut search = Search {
        pid,
        title: title.to_string(),
        found: Vec::new(),
    };
    unsafe { EnumWindows(Some(each), &mut search as *mut Search as LPARAM) };
    search.found
}

/// The real thing: the app's own program, started as the window manager starts it, opens its
/// window and shows a frame from a texture another process made, over the real pipe. The
/// program makes no Direct3D device: this test stands in for the window manager and does the
/// GPU work the program asks for, as the window manager does.
#[test]
fn fr3_an_apps_window_program_shows_a_frame_made_in_another_process() {
    use std::time::{Duration, Instant};

    use dsa_host_core::compositor::window_hosts::{accept_window_host, answer_attached};
    use dsa_host_windows::compositor::present::Gpu;
    use dsa_host_windows::compositor::surfaces::WindowSurfaces;
    use dsa_host_windows::pipe::{current_user_only_sddl, NamedPipeListener};
    use dsa_protocol::window_host::types::{envelope::Body, CloseWindow, Frame, ShowWindow};
    use dsa_protocol::window_host::{decode, send};
    use dsa_transport::local::LocalListener;
    use windows_sys::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE,
    };

    const WAIT: Duration = Duration::from_secs(10);
    let dir = fresh_dir("process");
    let (program, _) = ensure(
        Path::new(TEMPLATE),
        &dir,
        "com.example.clock",
        Some(&clock()),
    )
    .unwrap();
    let pipe = format!("dsa-test-wm-{}", std::process::id());
    let mut listener = NamedPipeListener::bind(&pipe, &current_user_only_sddl().unwrap()).unwrap();
    let mut child = std::process::Command::new(&program)
        .args(["--started-by-window-manager", "--pipe", &pipe])
        .spawn()
        .unwrap();

    let (mut connection, _) = listener
        .accept(Some(WAIT))
        .expect("the window host connects");
    let attach = accept_window_host(&mut *connection, "test", WAIT).unwrap();
    assert_eq!(attach.package_name, "com.example.clock");
    assert_eq!(attach.process_id, child.id());
    assert!(!attach.launch);
    answer_attached(&mut *connection, None).unwrap();
    // Heard from before the window is asked for, so its opening is not missed.
    let opened = dsa_host_core::queue::Bell::new();
    let window_events = WindowEvents::of(child.id(), opened.clone());
    send(
        &mut *connection,
        Body::ShowWindow(ShowWindow {
            task_id: 1,
            title: "Alarm".into(),
            width: 400,
            height: 300,
            focused: false,
        }),
    )
    .unwrap();
    let deadline = Instant::now() + WAIT;
    let mut seen = 0;
    while windows_titled(child.id(), "Alarm").is_empty() {
        // The bell's wait returns at the deadline too, so the deadline is looked at here.
        assert!(Instant::now() < deadline, "the window did not open");
        opened.wait_until(&mut seen, Some(deadline));
    }
    drop(window_events);

    match Gpu::new(None) {
        Err(why) => eprintln!("skipping the frame: no Direct3D 11 device here ({why})"),
        Ok(gpu) => {
            let texture = std::sync::Arc::new(gpu.shared_texture(400, 300).unwrap());
            // SAFETY: opened only to place handles in it, closed at the end.
            let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, child.id()) };
            assert!(!process.is_null());
            let place = |handle: isize| -> Option<u64> {
                let mut placed = std::ptr::null_mut();
                // SAFETY: duplicates a handle of this process into the child.
                let ok = unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        handle as _,
                        process,
                        &mut placed,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    )
                };
                (ok != 0).then_some(placed as usize as u64)
            };
            let mut surfaces = WindowSurfaces::new(1, std::sync::Arc::clone(&gpu), None).unwrap();
            // Reads until the window host answers frame `sequence`, doing the GPU work it asks
            // for meanwhile.
            let mut until_presented = |connection: &mut Box<dyn dsa_transport::Connection>| loop {
                let frame = connection
                    .recv(Some(WAIT))
                    .expect("the window host answers");
                match decode(&frame).unwrap().body {
                    Some(Body::FramePresented(presented)) => break presented,
                    Some(Body::SurfaceCall(call)) => {
                        let answers = surfaces.call(
                            &call,
                            Some((std::sync::Arc::clone(&texture), 1)),
                            &place,
                        );
                        for answer in answers {
                            send(&mut **connection, Body::SurfaceAnswer(answer)).unwrap();
                        }
                    }
                    _ => {}
                }
            };
            send(
                &mut *connection,
                Body::Frame(Frame {
                    task_id: 1,
                    texture_id: 1,
                    sequence: 1,
                    width: 400,
                    height: 300,
                }),
            )
            .unwrap();
            let presented = until_presented(&mut connection);
            assert_eq!((presented.task_id, presented.sequence), (1, 1));
            // Frames that fill only part of the texture, as a resizing task's do, and one
            // that says no size, are each shown from the same texture.
            for (sequence, (width, height)) in [(2, (320, 240)), (3, (360, 280)), (4, (0, 0))] {
                send(
                    &mut *connection,
                    Body::Frame(Frame {
                        task_id: 1,
                        texture_id: 1,
                        sequence,
                        width,
                        height,
                    }),
                )
                .unwrap();
                let presented = until_presented(&mut connection);
                assert_eq!((presented.task_id, presented.sequence), (1, sequence));
            }
            // SAFETY: the handle opened above, closed once.
            unsafe { CloseHandle(process) };
        }
    }

    send(
        &mut *connection,
        Body::CloseWindow(CloseWindow { task_id: 1 }),
    )
    .unwrap();
    connection.close();
    drop(connection);
    let status = wait_for_exit(&mut child, WAIT).expect("the window host did not end");
    assert!(status.success(), "{status}");
}
