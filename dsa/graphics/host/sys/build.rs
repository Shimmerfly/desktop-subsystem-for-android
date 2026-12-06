//! Reads where the renderer's static library is, when the `link` feature asks for it, and
//! hands the link arguments on to the platform crates' build scripts.
//!
//! The arguments are not given to every program here: a platform crate builds several programs
//! (the service, the window manager and others), and only dsa-gfx and the tests that play it
//! call the renderer. The platform crate's build script gives them to those alone
//! (`cargo:rustc-link-arg-bin=dsa-gfx=...` and `cargo:rustc-link-arg-tests=...`), so no other
//! program's link even sees the archive or the system libraries it needs.

use std::path::PathBuf;

/// The variable that names the folder with the static library. It is set for the one cargo
/// command that builds with the renderer, never for the session.
const DIR_VARIABLE: &str = "DSA_GFX_BACKEND_DIR";

fn main() {
    println!("cargo:rerun-if-env-changed={DIR_VARIABLE}");
    if std::env::var_os("CARGO_FEATURE_LINK").is_none() {
        return;
    }
    let Some(dir) = std::env::var_os(DIR_VARIABLE).filter(|dir| !dir.is_empty()) else {
        panic!(
            "dsa-gfx is built with the renderer (feature `link`), but {DIR_VARIABLE} is not set: \
             set it to the folder dsa/graphics/host/build.ps1, build.sh or build-macos.sh put \
             dsa_gfx_backend.lib or libdsa_gfx_backend.a in (their dist/lib)"
        );
    };
    let dir = PathBuf::from(dir);
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let archive = dir.join(if msvc {
        "dsa_gfx_backend.lib"
    } else {
        "libdsa_gfx_backend.a"
    });
    let list = dir.join("dsa_gfx_backend.link");
    for file in [&archive, &list] {
        if !file.is_file() {
            panic!(
                "{} is not there: {DIR_VARIABLE} must name the folder the renderer's build put \
                 its static library and link list in",
                file.display()
            );
        }
        println!("cargo:rerun-if-changed={}", file.display());
    }
    let text = std::fs::read_to_string(&list)
        .unwrap_or_else(|error| panic!("reading {}: {error}", list.display()));
    let lines = link_list(&text).unwrap_or_else(|why| panic!("{}: {why}", list.display()));
    let mut args = vec![archive.display().to_string()];
    args.extend(lines);
    // Tabs never occur in a path or a linker flag the list holds.
    println!("cargo:link_args={}", args.join("\t"));
    println!("cargo:archive={}", archive.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // The platform crate links dsa-gfx for the macOS the archive was built for; rustc's
        // own default (11.0 on arm64) is older, and the linker then warns on every object.
        let Some(target) = macos_deployment_target(&text) else {
            panic!(
                "{} does not say which macOS the archive was built for: build it again with \
                 dsa/graphics/host/build-macos.sh",
                list.display()
            );
        };
        println!("cargo:macos_deployment_target={target}");
    }
}

/// The line on which the macOS renderer's list says which macOS its archive was built for.
const MACOS_TARGET_LINE: &str = "# macos-deployment-target ";

/// The macOS the archive was built for, as its list says.
fn macos_deployment_target(text: &str) -> Option<&str> {
    text.lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix(MACOS_TARGET_LINE.trim_end()))
        .map(str::trim)
        .filter(|target| {
            !target.is_empty() && target.chars().all(|c| c.is_ascii_digit() || c == '.')
        })
}

/// The linker arguments of the renderer's link list: one a line, blank lines and comments
/// skipped.
///
/// Each line goes to the linker as one argument. A flag with a space in it (`-ldl -lpthread`)
/// would reach the linker as a request for one library of that whole name, so it is refused
/// here, with the line, rather than at the link. A path may hold spaces; a flag may not.
fn link_list(text: &str) -> Result<Vec<String>, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            if line.starts_with('-') && line.contains(char::is_whitespace) {
                Err(format!(
                    "the line \"{line}\" holds several linker arguments; the renderer's build \
                     writes each on a line of its own (dsa/graphics/host/link_list.cmake)"
                ))
            } else {
                Ok(line.to_string())
            }
        })
        .collect()
}
