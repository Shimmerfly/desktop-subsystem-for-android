//! The daemon tells the host its memory after everything that gives memory back, so the host
//! hears of it at once and, while Android dozes with no app window open, empties the VM's
//! working set of what that work touched.
//!
//! What reads and writes the kernel's controls runs only in an Android guest, so this checks
//! the daemon's own source: each path that returns memory reports it once it has.

/// The daemon's source with its line ends as git stores them. A Windows checkout
/// (`core.autocrlf`) ends every line with CR LF, and the searches below look for whole lines.
fn daemon() -> String {
    include_str!("../src/main.rs").replace("\r\n", "\n")
}

/// The body of the Android build of `fn <name>(` in `daemon`: from its signature to the line
/// that closes it at the daemon module's indent.
fn body<'a>(daemon: &'a str, name: &str) -> &'a str {
    let signature = format!("    fn {name}(router: Arc<Router>) {{\n");
    let start = daemon
        .find(&signature)
        .unwrap_or_else(|| panic!("the daemon has no `fn {name}(router: Arc<Router>)`"));
    let rest = &daemon[start + signature.len()..];
    let end = rest
        .find("\n    }\n")
        .unwrap_or_else(|| panic!("`fn {name}` has no end"));
    &rest[..end]
}

#[test]
fn nfr1_the_daemon_reports_its_memory_after_each_thing_that_returns_some() {
    let daemon = daemon();
    let report = "report_memory_now(&router);";
    // The reclaim and the trim, and an app whose processes have exited.
    let reclaim = body(&daemon, "reclaim_idle_memory");
    assert!(
        reclaim.matches(report).count() >= 2,
        "the reclaim must report the guest's memory after a reclaim or trim and after a closed \
         app's processes exit"
    );
    // A background app that woke and settled, paged out to zram again.
    let pageout = body(&daemon, "page_out_after_wakes");
    assert!(
        pageout.contains(report),
        "a pageout after a wake must report the guest's memory once it paged something out"
    );
    // Cold zram pages written to the backing file.
    let writeback = body(&daemon, "write_back_cold_zram");
    assert!(
        writeback.contains(report),
        "a zram writeback must report the guest's memory once it wrote pages out"
    );
    // The report itself reads the memory and sends a pressure report, the frame the host
    // takes as the guest having settled.
    assert!(
        daemon.contains("fn report_memory_now(router: &Router) {"),
        "the daemon has no report_memory_now"
    );
}
