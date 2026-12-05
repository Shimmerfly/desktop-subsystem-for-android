//! An Android app's window host on macOS: the program inside each app's bundle in
//! `~/Applications/DSA Apps`, which owns the app's task windows.
//!
//! `dsa-app-window [--package <name>] [--shortcut <id>] [--launch]`. Without `--package` the
//! package is the one the bundle's `Info.plist` names. Started from Launchpad, Spotlight or the
//! Dock it asks for the app to be started, or with `--shortcut` for one of its shortcuts; the
//! window manager passes `--shown-by-window-manager` when it starts the program itself. Run
//! from the bundle of a pinned shortcut on the Desktop, it starts that shortcut and ends.
//! `dsa-app-window --boot-animation`, which the settings app's About page runs, shows only the
//! waiting window's boot animation until the user closes it, starting nothing.

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("dsa-app-window runs on macOS only");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use dsa_host_macos::compositor::window_host::{
        host_api_socket, package_of, pinned_shortcut, run, shortcut_argument, start_pinned,
        support_folder, window_manager_socket, HostSetup,
    };

    let args: Vec<String> = std::env::args().skip(1).collect();
    // Started by the settings app's About page: the waiting window plays the boot animation
    // until the user closes it, and the program ends with it. It starts nothing and asks the
    // service nothing.
    if dsa_host_core::compositor::boot_splash::SplashPurpose::of(&args)
        == dsa_host_core::compositor::boot_splash::SplashPurpose::Preview
    {
        return match dsa_host_macos::compositor::starting_splash::run_preview() {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(why) => {
                eprintln!("dsa-app-window: the boot animation is not shown: {why}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    let Some(package) = package_of(&args) else {
        eprintln!("dsa-app-window: no app to show; pass --package or run it from an app bundle");
        return std::process::ExitCode::FAILURE;
    };
    let Some(support) = support_folder() else {
        eprintln!("dsa-app-window: HOME is not set, so DSA's folder cannot be found");
        return std::process::ExitCode::FAILURE;
    };
    // A pinned shortcut's bundle shows no windows of its own: the shortcut's task opens in
    // the app's window host.
    if let Some(id) = pinned_shortcut() {
        return match start_pinned(&host_api_socket(&support), &package, &id) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(why) => {
                eprintln!("dsa-app-window: the shortcut {id:?} of {package} did not start: {why}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    let setup = HostSetup {
        package,
        window_manager: window_manager_socket(&support),
        host_api: host_api_socket(&support),
        launch: !args.iter().any(|a| a == "--shown-by-window-manager"),
        shortcut: shortcut_argument(&args),
    };
    match run(setup) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("dsa-app-window: {why}");
            std::process::ExitCode::FAILURE
        }
    }
}
