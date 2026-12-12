//! A launch of an app's program made from an earlier window host hands over to the installed
//! one, which makes the program again once the copy that handed over has ended. What else
//! may still hold the program is waited for only when something will say it let go: a copy
//! that runs it ends. Nothing tries the file again on a timer.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dsa_exe_resources::parse_ico;
use dsa_host_core::tasks::AppInfo;
use dsa_host_windows::app_exe::{ensure, refresh_waiting, Refresh, NOTE_NAME};

const TEMPLATE: &str = env!("CARGO_BIN_EXE_dsa-app-window");

fn fresh_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("app-exe-hand-over")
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

/// Records that the program was made from an earlier window host.
fn made_from_an_older_window_host(dir: &Path, package: &str) {
    let path = dir.join(package).join(NOTE_NAME);
    let mut note: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    note["template"] = serde_json::Value::from("1-1");
    std::fs::write(&path, serde_json::to_string(&note).unwrap()).unwrap();
}

/// Opens `path` the way a reader that does not share deleting holds it, so it cannot be
/// replaced while this is open.
fn hold(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ only
        .open(path)
        .unwrap()
}

#[test]
fn nfr3_a_program_held_by_no_running_copy_is_not_tried_again_until_the_deadline() {
    let dir = fresh_dir("held");
    let template = Path::new(TEMPLATE);
    let (program, _) = ensure(template, &dir, "com.example.clock", Some(&clock())).unwrap();
    made_from_an_older_window_host(&dir, "com.example.clock");

    // Held by an open handle, not by a copy that runs it: no process ends to say it let go,
    // so the program runs as it is at once instead of being tried again until the deadline.
    let held = hold(&program);
    let deadline = Duration::from_secs(10);
    let started = Instant::now();
    let outcome = refresh_waiting(template, &program, started + deadline, || {});
    let took = started.elapsed();
    assert!(matches!(outcome, Ok(Refresh::Running(_))), "{outcome:?}");
    assert!(
        took < deadline / 2,
        "a program nothing will release was tried for {took:?}"
    );

    // Let go, it is made again at the next launch.
    drop(held);
    assert_eq!(
        refresh_waiting(template, &program, Instant::now(), || {}),
        Ok(Refresh::Remade)
    );
}
