//! `dsa-wm` on macOS: the window manager of Desktop Subsystem for Android.
//!
//! Runs as the user, from its launchd agent (installed by `dsa-hostd install-agent` beside
//! the service's own) or started by `dsa-hostd` when there is no agent. It starts the graphics
//! renderer (`dsa-gfx`), which serves the guest's graphics streams, shows each Android task
//! in a window of the app's own window host, shows the widgets placed on the desktop as panels
//! of its own (its main thread runs AppKit for them), and exits cleanly on SIGTERM, which
//! launchd sends at logout.
//!
//! `DSA_RENDERER` names the renderer library to load instead of the one in DSA.app.

/// The program's Info.plist, the same one its helper bundle (`DSA Window Manager.app` in
/// DSA.app's `Contents/Helpers`) carries. In DSA.app macOS reads the bundle's copy; this one
/// gives a development build run outside the bundle the same identity and `LSUIElement`, so it
/// has no Dock icon and no menu bar either.
#[cfg(target_os = "macos")]
#[used]
#[link_section = "__TEXT,__info_plist"]
static INFO_PLIST: [u8; include_bytes!("../../packaging/dsa-wm-Info.plist").len()] =
    *include_bytes!("../../packaging/dsa-wm-Info.plist");

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("dsa-wm: this build is the macOS window manager and runs on macOS only");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use std::path::PathBuf;

    use dsa_host_macos::wm::run::{run, Places};
    use dsa_transport::Stop;

    dsa_host_macos::app_service::log_to_agent_file();

    if std::env::args().any(|arg| arg == "version") {
        println!("dsa-wm {}", dsa_host_macos::VERSION);
        return std::process::ExitCode::SUCCESS;
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        eprintln!("dsa-wm: HOME is not set, so DSA's folder cannot be found");
        return std::process::ExitCode::FAILURE;
    };
    // SIGTERM and SIGINT end the window manager the moment they come.
    let stop = Stop::new();
    if let Err(error) = dsa_host_unix::signals::stop_on_signals(stop.clone()) {
        eprintln!("dsa-wm: the stop signals cannot be handled: {error}");
        return std::process::ExitCode::FAILURE;
    }
    // SAFETY: ignoring a signal has no preconditions.
    unsafe {
        // A window host that goes away mid-write must not end the window manager.
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    match run(Places::for_home(&home), stop) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("dsa-wm: {why}");
            std::process::ExitCode::FAILURE
        }
    }
}
