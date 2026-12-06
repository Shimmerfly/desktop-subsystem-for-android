//! Links gfxstream's renderer into dsa-gfx and the tests that play it (see link_renderer.rs).

include!("../../../graphics/host/sys/link_renderer.rs");

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../../graphics/host/sys/link_renderer.rs");
    link_renderer();
}
