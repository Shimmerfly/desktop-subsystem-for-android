//! The service's own log is kept bounded by what is written to it, not by a timer.

#[test]
fn nfr3_the_service_log_is_bounded_as_it_is_written_and_never_looked_at_on_a_timer() {
    let source = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bin/dsa-hostd.rs"),
    )
    .unwrap();
    let start = source.find("fn redirect_stderr(").unwrap();
    let end = start
        + source[start..]
            .find("\n    fn ")
            .unwrap_or(source.len() - start);
    let redirect = &source[start..end];
    assert!(redirect.contains("RotatingLog::open("));
    assert!(redirect.contains("CreatePipe("));
    for timer in ["thread::sleep(", "CHECK_INTERVAL", "wait_timeout"] {
        assert!(!redirect.contains(timer), "the service's log uses {timer}");
    }
}
