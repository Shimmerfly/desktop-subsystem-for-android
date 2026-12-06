//! Gives each program its name, version and icon, so Task Manager and the taskbar show
//! "Desktop Subsystem for Android Service", "DSA Window Manager" and "Graphics renderer for
//! Android" rather than a file name.

use dsa_exe_resources::{
    embed, embed_with, icon_resources, names, shell_string_tables, FILES_ICON_FIRST_IMAGE_ID,
    FILES_ICON_GROUP_ID,
};

const ICON: &str = "installer/setup-ui/assets/logo.ico";
/// The icon of Android's entry in Explorer's navigation pane (DSA Files).
const FILES_ICON: &str = "resources/icons/files.ico";

fn main() {
    link_windows_renderer();
    embed("dsa-hostd", names::SERVICE, None, ICON);
    // The window manager and the renderer are named in every interface language.
    embed(
        "dsa-wm",
        names::WINDOW_MANAGER,
        Some(&names::WINDOW_MANAGER_NAMES),
        ICON,
    );
    embed(
        "dsa-gfx",
        names::RENDERER,
        Some(&names::RENDERER_NAMES),
        ICON,
    );
    // Each app's copy of the window host gets the app's name and icon instead. The installed
    // one also carries the words Explorer and the Start menu show for DSA, in every interface
    // language, which the installer points at as indirect strings, and the icon of Android's
    // entry in Explorer's navigation pane as its second icon.
    println!("cargo:rerun-if-changed={FILES_ICON}");
    let mut extra = shell_string_tables();
    let files = std::fs::read(FILES_ICON)
        .map_err(|e| e.to_string())
        .and_then(|file| icon_resources(&file, FILES_ICON_GROUP_ID, FILES_ICON_FIRST_IMAGE_ID))
        .unwrap_or_else(|why| panic!("reading the icon {FILES_ICON}: {why}"));
    extra.extend(files);
    embed_with("dsa-app-window", names::APP_WINDOW, None, ICON, extra);
}

include!("../../../graphics/host/sys/link_renderer.rs");

/// Links gfxstream's renderer into dsa-gfx.exe and the tests that play it (see
/// link_renderer.rs), and gives dsa-gfx.exe a PDB: the archive's objects carry the renderer's
/// debug information, so a crash in the renderer, or in a GPU driver it calls, can be read
/// with the debugger, as with gfxstream_backend.pdb before. Nothing ships the PDB.
fn link_windows_renderer() {
    if link_renderer() && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for arg in ["/DEBUG", "/OPT:REF", "/OPT:ICF"] {
            println!("cargo:rustc-link-arg-bin=dsa-gfx={arg}");
        }
    }
}
