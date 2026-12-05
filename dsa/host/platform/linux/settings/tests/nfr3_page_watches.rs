//! The pages of DSA Settings for Linux that follow a `dsa` watch take its lines as they come
//! and watch again on the service's word, with no timer looking in between.

fn page(name: &str) -> String {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui");
    std::fs::read_to_string(root.join(name)).unwrap()
}

#[test]
fn nfr3_the_widgets_games_and_log_pages_wait_for_lines_and_never_look_on_a_timer() {
    for name in ["apps.rs", "games.rs", "logs.rs"] {
        let text = page(name);
        for timer in ["timeout_add_local(", "timeout_future(", "thread::sleep("] {
            assert!(!text.contains(timer), "{name} uses {timer}");
        }
    }
    assert!(page("apps.rs").contains("on_batches("));
    assert!(page("logs.rs").contains("on_batches("));
}

#[test]
fn nfr3_a_widgets_or_games_watch_that_ended_starts_again_on_a_status() {
    for name in ["apps.rs", "games.rs"] {
        let text = page(name);
        assert!(
            text.contains("follow_status("),
            "{name} does not follow the status"
        );
        assert!(
            text.contains("News::Status(_)"),
            "{name} does not wait for a status"
        );
    }
}
