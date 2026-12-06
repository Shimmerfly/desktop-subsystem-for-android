//! The grants table's first unit across boots. The renderer keeps the views of the boots before
//! for as long as it runs, so when Android starts again the last boot's first unit is still
//! open; refusing it sent every boot after the first through the copy path.
#![cfg(windows)]

use dsa_host_core::graphics_memory::{GRANTS_MAGIC, GRANT_ENTRY_BYTES, UNIT_TABLE_BYTES};
use dsa_host_windows::graphics_region::{graphics_region, GraphicsSections};

#[test]
fn pr7_android_started_again_takes_the_table_a_renderer_still_holds() {
    let user = dsa_host_windows::account::current_user_sid().expect("this process's user");
    let mut region = graphics_region(Some(&user), None, 16 << 30).expect("on by default");
    // A name of this test's own, in this session's namespace.
    region.grants_section = format!(r"Local\DSA-GraphicsGrants-test-{}", std::process::id());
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
