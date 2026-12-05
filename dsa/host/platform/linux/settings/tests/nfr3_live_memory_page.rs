//! The Memory page of DSA Settings for Linux keeps its numbers live while it is seen, and
//! reads nothing while it is not.

use dsa_settings_linux::view::{LiveRefresh, LiveStep, LIVE_REFRESH};

#[test]
fn nfr3_the_memory_page_is_read_at_a_ui_rate_only_while_it_is_seen() {
    assert_eq!(LIVE_REFRESH, std::time::Duration::from_secs(1));
    let mut live = LiveRefresh::default();
    // Mapped in a suspended window (minimised, hidden): nothing.
    assert_eq!(live.seen(true, true), LiveStep::Keep);
    assert!(!live.running());
    // Seen: read now and start.
    assert_eq!(live.seen(true, false), LiveStep::Start);
    // Another event while seen starts nothing more.
    assert_eq!(live.seen(true, false), LiveStep::Keep);
    // Minimised: stops at once.
    assert_eq!(live.seen(true, true), LiveStep::Stop);
    assert_eq!(live.seen(true, false), LiveStep::Start);
    // Left (unmapped): stops at once.
    assert_eq!(live.seen(false, false), LiveStep::Stop);
    assert_eq!(live.seen(false, true), LiveStep::Keep);
    assert!(!live.running());
}

#[test]
fn nfr3_the_memory_page_is_kept_live_by_its_own_visibility_events() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui");
    let status = std::fs::read_to_string(root.join("status.rs")).unwrap();
    let memory = &status[status.find("pub fn memory(").unwrap()..];
    let memory = &memory[..memory.find("\nfn memory_row").unwrap()];
    assert!(memory.contains("live(&page.root"));
    let common = std::fs::read_to_string(root.join("common.rs")).unwrap();
    let live = &common[common.find("pub fn live(").unwrap()..];
    for event in ["connect_map", "connect_unmap", "connect_suspended_notify"] {
        assert!(
            live.contains(event),
            "the live page does not follow {event}"
        );
    }
}
