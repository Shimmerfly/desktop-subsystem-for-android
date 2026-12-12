//! The Memory page of DSA Settings for Linux keeps its numbers live while it is seen, and
//! reads nothing while it is not.

use dsa_settings_linux::model::Memory;
use dsa_settings_linux::view::{LiveRefresh, LiveStep};

#[test]
fn nfr3_the_memory_page_follows_its_watch_only_while_it_is_seen() {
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
    // A checkout on Windows has CRLF line breaks; the searches below are written with LF.
    let source = |name: &str| {
        std::fs::read_to_string(root.join(name))
            .unwrap()
            .replace("\r\n", "\n")
    };
    let status = source("status.rs");
    let memory = &status[status.find("pub fn memory(").unwrap()..];
    let memory = &memory[..memory.find("\nfn memory_row").unwrap()];
    // rustfmt may put the call's arguments on lines of their own.
    let joined: String = memory.split_whitespace().collect();
    assert!(joined.contains("live(&page.root"));
    // The page follows one `dsa memory --watch`, which says each change as it comes.
    assert!(memory.contains("\"--watch\""));
    let common = source("common.rs");
    let live = &common[common.find("pub fn live(").unwrap()..];
    for event in ["connect_map", "connect_unmap", "connect_suspended_notify"] {
        assert!(
            live.contains(event),
            "the live page does not follow {event}"
        );
    }
    let live = &live[..live.find("\n}\n").unwrap()];
    assert!(
        !live.contains("timeout_add"),
        "the live page reads on a timer"
    );
}

#[test]
fn nfr3_each_line_of_the_memory_watch_is_one_report_or_why_there_is_none() {
    let line = r#"{"event":"memory","guest":null,"host":[],"host_total_kb":0}"#;
    assert!(matches!(Memory::from_watch_line(line), Some(Ok(_))));
    let line = r#"{"event":"unreachable","reason":"cannot reach the DSA service"}"#;
    assert!(matches!(Memory::from_watch_line(line), Some(Err(_))));
    let line = r#"{"event":"error","reason":"Android is not running"}"#;
    assert!(matches!(Memory::from_watch_line(line), Some(Err(_))));
    assert!(Memory::from_watch_line(r#"{"event":"status"}"#).is_none());
    assert!(Memory::from_watch_line("not json").is_none());
}
