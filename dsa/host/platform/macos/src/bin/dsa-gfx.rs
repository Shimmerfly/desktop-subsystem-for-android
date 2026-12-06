//! `dsa-gfx`, the graphics renderer of Desktop Subsystem for Android on macOS.
//!
//! The window manager (`dsa-wm`) starts it from DSA.app with its end of a socket pair
//! (`--window-manager <descriptor>`) and starts it again whenever it ends. gfxstream is linked
//! into it (built with the `gfxstream` feature); it serves the guest's graphics streams, and
//! copies each task's frames into the window manager's surfaces. It ends with the window
//! manager.

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("this build of dsa-gfx runs on macOS only");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(feature = "gfxstream")]
    let renderer = Some(dsa_gfx_sys::linked!());
    #[cfg(not(feature = "gfxstream"))]
    let renderer = None;
    dsa_host_macos::gfx::process::run(&args, renderer)
}
