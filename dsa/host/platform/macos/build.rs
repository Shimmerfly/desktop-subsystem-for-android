//! Links gfxstream's renderer into dsa-gfx and the tests that play it (see link_renderer.rs),
//! and every program of this crate for the macOS the app declares.

include!("../../../graphics/host/sys/link_renderer.rs");

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../../graphics/host/sys/link_renderer.rs");
    link_renderer();
    link_for_the_apps_macos();
}

/// Has rustc link this crate's programs for the oldest macOS DSA.app runs on, the one its
/// Info.plist declares. Without it rustc takes its own older default, and dsa-gfx said another
/// macOS than the app whenever it was built without the renderer, whose archive names one.
fn link_for_the_apps_macos() {
    const APP_PLIST: &str = "packaging/Info.plist";
    println!("cargo:rerun-if-changed={APP_PLIST}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let plist = std::fs::read_to_string(APP_PLIST)
        .unwrap_or_else(|error| panic!("reading {APP_PLIST}: {error}"));
    let target = plist
        .split_once("<key>LSMinimumSystemVersion</key>")
        .and_then(|(_, after)| after.split_once("<string>"))
        .and_then(|(_, after)| after.split_once("</string>"))
        .map(|(version, _)| version.trim())
        .unwrap_or_else(|| panic!("{APP_PLIST} names no LSMinimumSystemVersion"));
    println!("cargo:rustc-env=MACOSX_DEPLOYMENT_TARGET={target}");
}
