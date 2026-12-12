//! The memory report's count of the graphics memory's fixed regions. Without the device, the
//! renderer commits each grant's pages in the shared data region, and the commit stays until the
//! VM stops; the report bounds the VM's share of the sections by what they have committed, so a
//! region it does not count makes the graphics memory look smaller than it is.
#![cfg(windows)]

use dsa_host_core::graphics_memory::FIXED_SLOT_BYTES;
use dsa_host_windows::graphics_region::{
    graphics_region, FixedGraphicsSections, GraphicsSectionNames, RendererGraphicsMemory,
};
use dsa_host_windows::host_memory::graphics_sections_committed_kb;

#[test]
fn pr7_the_memory_report_counts_what_the_fixed_regions_commit() {
    let user = dsa_host_windows::account::current_user_sid().expect("this process's user");
    let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{user})");
    let mut region = graphics_region(Some(&user), None, 16 << 30).expect("on by default");
    // Names of this test's own, in this session's namespace.
    region.names = GraphicsSectionNames::under(
        &format!(r"Local\DSA-Test-{}-report-Graphics", std::process::id()),
        &user,
    );
    let names = region.names.clone();
    assert_eq!(
        graphics_sections_committed_kb(&names),
        0,
        "nothing made yet"
    );

    let region = region.in_fixed_regions();
    let fixed = region.fixed.expect("fixed regions");
    let sections = FixedGraphicsSections::create(&region, &sddl).expect("the fixed regions");
    // From the start: the table's units and the release slots.
    let at_start = (fixed.table_bytes + FIXED_SLOT_BYTES) / 1024;
    assert_eq!(graphics_sections_committed_kb(&names), at_start);

    // A grant's pages, committed by the renderer as an app allocates, are counted too.
    let renderer = RendererGraphicsMemory::open_named(&names).expect("the fixed regions");
    let grant = 4 << 20;
    renderer
        .commit_piece(FIXED_SLOT_BYTES, grant)
        .expect("a grant's pages");
    assert_eq!(
        graphics_sections_committed_kb(&names),
        at_start + grant / 1024
    );
    // Its pages go back once the guest lets go, but the commit stays until the VM stops, and
    // the report keeps counting it.
    renderer.unmap_piece(FIXED_SLOT_BYTES);
    assert_eq!(
        graphics_sections_committed_kb(&names),
        at_start + grant / 1024
    );
    drop(sections);
}
