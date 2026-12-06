// The part of each platform crate's build script that links gfxstream's renderer into dsa-gfx
// and the integration tests, which play it, when the crate's `gfxstream` feature asks for it.
// Each platform's build.rs includes this file (include!), so the rule exists once.
//
// dsa-gfx-sys's build script found the static library and the system libraries it needs, and
// hands them on as DEP_DSA_GFX_BACKEND_LINK_ARGS. No other program of the crate is given them,
// so the service, the window manager and the other programs link none of the renderer.

/// Gives the renderer's link arguments to dsa-gfx and the integration tests; returns whether
/// the `gfxstream` feature asked for them.
fn link_renderer() -> bool {
    /// What dsa-gfx-sys puts between the arguments.
    const SEPARATOR: char = '\u{9}';
    if std::env::var_os("CARGO_FEATURE_GFXSTREAM").is_none() {
        return false;
    }
    let args = std::env::var("DEP_DSA_GFX_BACKEND_LINK_ARGS")
        .expect("dsa-gfx-sys hands on the renderer's link arguments with its `link` feature");
    if let Ok(archive) = std::env::var("DEP_DSA_GFX_BACKEND_ARCHIVE") {
        // A new archive relinks dsa-gfx.
        println!("cargo:rerun-if-changed={archive}");
    }
    for arg in args.split(SEPARATOR).filter(|arg| !arg.is_empty()) {
        println!("cargo:rustc-link-arg-bin=dsa-gfx={arg}");
        println!("cargo:rustc-link-arg-tests={arg}");
    }
    if let Ok(target) = std::env::var("DEP_DSA_GFX_BACKEND_MACOS_DEPLOYMENT_TARGET") {
        // rustc links for MACOSX_DEPLOYMENT_TARGET, or its own older default without it: the
        // crate's programs are linked for the macOS the archive was built for, the one the
        // app declares, whatever the environment of the cargo command says.
        println!("cargo:rustc-env=MACOSX_DEPLOYMENT_TARGET={target}");
    }
    true
}
