//! The daemon tells the host its memory after everything that gives memory back, so the host
//! hears of it at once and, while Android dozes with no app window open, empties the VM's
//! working set of what that work touched.
//!
//! What reads and writes the kernel's controls runs only in an Android guest, so this checks
//! the daemon's own source: each path that returns memory reports it once it has.

const DAEMON: &str = include_str!("../src/main.rs");

/// The body of the Android build of `fn <name>(`: from its signature to the line that closes
/// it at the daemon module's indent.
fn body(name: &str) -> &'static str {
    let signature = format!("    fn {name}(router: Arc<Router>) {{\n");
    let start = DAEMON
        .find(&signature)
        .unwrap_or_else(|| panic!("the daemon has no `fn {name}(router: Arc<Router>)`"));
    let rest = &DAEMON[start + signature.len()..];
    let end = rest
        .find("\n    }\n")
        .unwrap_or_else(|| panic!("`fn {name}` has no end"));
    &rest[..end]
}

#[test]
fn nfr1_the_daemon_reports_its_memory_after_each_thing_that_returns_some() {
    let report = "report_memory_now(&router);";
    // The reclaim and the trim, and an app whose processes have exited.
    let reclaim = body("reclaim_idle_memory");
    assert!(
        reclaim.matches(report).count() >= 2,
        "the reclaim must report the guest's memory after a reclaim or trim and after a closed \
         app's processes exit"
    );
    // A background app that woke and settled, paged out to zram again.
    let pageout = body("page_out_after_wakes");
    assert!(
        pageout.contains(report),
        "a pageout after a wake must report the guest's memory once it paged something out"
    );
    // Cold zram pages written to the backing file.
    let writeback = body("write_back_cold_zram");
    assert!(
        writeback.contains(report),
        "a zram writeback must report the guest's memory once it wrote pages out"
    );
    // The report itself reads the memory and sends a pressure report, the frame the host
    // takes as the guest having settled.
    assert!(
        DAEMON.contains("fn report_memory_now(router: &Router) {"),
        "the daemon has no report_memory_now"
    );
}
