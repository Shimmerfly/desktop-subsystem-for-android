//! The graphics memory's sections across boots. The renderer keeps the views of the boots before
//! for as long as it runs, so when Android starts again the last boot's sections are still open:
//! refusing the device's first unit sent every boot after the first through the copy path, and
//! the device's first unit, smaller than the fixed grants region, did the same to a boot whose
//! device was refused after one that worked.
#![cfg(windows)]

use dsa_host_core::graphics_memory::{
    FIXED_SLOT_BYTES, GRANTS_MAGIC, GRANT_ENTRY_BYTES, UNIT_TABLE_BYTES,
};
use dsa_host_windows::graphics_region::{
    graphics_region, FixedGraphicsSections, GraphicsSectionNames, GraphicsSections,
    RendererGraphicsMemory,
};

/// Section names of this test's own, in this session's namespace.
fn names(user: &str, test: &str) -> GraphicsSectionNames {
    GraphicsSectionNames::under(
        &format!(r"Local\DSA-Test-{}-{test}-Graphics", std::process::id()),
        user,
    )
}

#[test]
fn pr7_android_started_again_takes_the_table_a_renderer_still_holds() {
    let user = dsa_host_windows::account::current_user_sid().expect("this process's user");
    let mut region = graphics_region(Some(&user), None, 16 << 30).expect("on by default");
    region.names = names(&user, "again");
    let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{user})");
    // The first boot's table, with an entry and a release slot in use; the renderer's view of it
    // stays (here: the first boot's sections are kept).
    let first = GraphicsSections::create(&region, &sddl).expect("the first boot's table");
    // SAFETY: inside the committed first unit: an entry's length, and a release slot.
    unsafe {
        let view = first.view.as_ptr();
        std::ptr::write_volatile(view.add(GRANT_ENTRY_BYTES as usize + 16).cast::<u64>(), 1);
        std::ptr::write_volatile(view.add(UNIT_TABLE_BYTES as usize + 8).cast::<u64>(), 3);
    }
    // Android starts again: the table is taken, cleared, and given the new boot's header.
    let second = GraphicsSections::create(&region, &sddl).expect("taken, not refused");
    assert_ne!(first.id, second.id);
    let len = second.view.len();
    // SAFETY: the whole view of the second boot's first unit, committed.
    let unit = unsafe { std::slice::from_raw_parts(second.view.as_ptr(), len) };
    assert_eq!(unit[..8], GRANTS_MAGIC);
    assert_eq!(
        u64::from_le_bytes(unit[8..16].try_into().unwrap()),
        second.id
    );
    assert!(
        unit[64..].iter().all(|&byte| byte == 0),
        "nothing of the boot before"
    );
    // The view the boot before left sees the same memory: the renderer finds the new id there.
    // SAFETY: inside the first view, which maps the same section.
    let seen = unsafe { std::ptr::read_volatile(first.view.as_ptr().add(8).cast::<u64>()) };
    assert_eq!(seen, second.id);
}

#[test]
fn pr7_a_device_refused_after_one_that_worked_still_gets_fixed_regions_not_copies() {
    let user = dsa_host_windows::account::current_user_sid().expect("this process's user");
    let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{user})");
    let mut region = graphics_region(Some(&user), None, 16 << 30).expect("on by default");
    region.names = names(&user, "refused");

    // A boot with the device, whose first unit the renderer maps and keeps after the VM stops.
    let device = GraphicsSections::create(&region, &sddl).expect("the device's first unit");
    let renderer = RendererGraphicsMemory::open_named(&region.names).expect("the device's table");
    assert!(!renderer.is_fixed());
    assert_eq!(renderer.region_id(), Some(device.id));
    drop(device);

    // The next boot's device is refused: the fixed regions are made all the same, although the
    // renderer still holds the device's first unit, which is smaller than the grants region.
    let fixed_region = region.clone().in_fixed_regions();
    let fixed = FixedGraphicsSections::create(&fixed_region, &sddl)
        .expect("the fixed regions, not blocked by the device's first unit a renderer holds");
    // The table the renderer holds names no boot any more, so it opens again, and finds the
    // fixed regions: host-visible memory goes through shared memory the guest maps, not copies.
    assert_eq!(renderer.region_id(), None);
    let reopened =
        RendererGraphicsMemory::open_named(&region.names).expect("this boot's fixed regions");
    assert!(reopened.is_fixed());
    assert_eq!(reopened.region_id(), Some(fixed.id));
    reopened
        .commit_piece(FIXED_SLOT_BYTES, 1 << 20)
        .expect("a grant's pages in the shared data region");
    drop(fixed);

    // A boot with another cap: a data region of another size, while the renderer still holds
    // the 512 MiB one, is made under its own name, and the renderer finds it.
    let mut smaller = graphics_region(Some(&user), Some(256), 16 << 30).expect("capped");
    smaller.names = region.names.clone();
    let smaller = smaller.in_fixed_regions();
    let second = FixedGraphicsSections::create(&smaller, &sddl)
        .expect("a data region of another size, not blocked by the one a renderer holds");
    // The fixed table the renderer holds is this boot's again, with a new id in its header.
    assert_eq!(reopened.region_id(), Some(second.id));
    let resized =
        RendererGraphicsMemory::open_named(&region.names).expect("this boot's fixed regions");
    assert!(resized.is_fixed());
    assert_eq!(resized.region_id(), Some(second.id));
    assert_eq!(resized.window().1, 256 << 20);
    drop(second);

    // The device works again: the fixed table the renderer holds is cleared, and it finds the
    // device's.
    let again = GraphicsSections::create(&region, &sddl).expect("the device's first unit again");
    assert_eq!(resized.region_id(), None);
    let back = RendererGraphicsMemory::open_named(&region.names).expect("the device's table");
    assert!(!back.is_fixed());
    assert_eq!(back.region_id(), Some(again.id));
}
