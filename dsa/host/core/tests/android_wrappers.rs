//! The service never hands the local API the session itself: it wraps it in the Android that
//! follows image updates (`UpdatingAndroid`), and, where DSA updates itself, in the one that
//! adds the program's status (`WithProgramStatus`). Most of `UserAndroid`'s methods have a
//! default that says "this Android does not do that", so a method the session answers and a
//! wrapper does not forward is refused on every installed build while tests of the session
//! alone pass. This happened to Bluetooth and to widget stacks.
//!
//! The check reads the source: every method the session's `UserAndroid` implementation
//! defines must be defined in each wrapper's implementation too. The behaviour of each such
//! method is tested where it belongs; this keeps a new one from being left behind.

use std::collections::BTreeSet;

const SESSION: &str = include_str!("../src/host_api.rs");
const UPDATING: &str = include_str!("../src/update/service.rs");
const PROGRAM: &str = include_str!("../src/update/program_service.rs");

/// The methods defined in the block that starts at the line `header`, up to the `}` that
/// closes it at the start of a line.
fn methods(source: &str, header: &str) -> BTreeSet<String> {
    let start = source
        .lines()
        .position(|line| line.trim_end() == header)
        .unwrap_or_else(|| panic!("no line `{header}` in the source"));
    source
        .lines()
        .skip(start + 1)
        .take_while(|line| !line.starts_with('}'))
        .filter_map(|line| line.strip_prefix("    fn "))
        .map(|rest| {
            rest.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .collect()
}

fn session_answers() -> BTreeSet<String> {
    let answered = methods(SESSION, "impl UserAndroid for Session {");
    // The check would pass with nothing to compare: make sure the block was read.
    assert!(
        answered.contains("serve_bluetooth") && answered.len() > 50,
        "the session's UserAndroid methods were not read: {answered:?}"
    );
    answered
}

fn assert_forwards(wrapper: &str, forwarded: BTreeSet<String>) {
    let missing: Vec<String> = session_answers().difference(&forwarded).cloned().collect();
    assert!(
        missing.is_empty(),
        "{wrapper} does not forward {missing:?} to the Android it wraps, so the trait's default \
         answers in the service even though the session does it"
    );
}

#[test]
fn fr26_updating_android_forwards_every_method_the_session_answers() {
    assert_forwards(
        "UpdatingAndroid",
        methods(UPDATING, "impl UserAndroid for UpdatingAndroid {"),
    );
}

#[test]
fn fr26_with_program_status_forwards_every_method_the_session_answers() {
    assert_forwards(
        "WithProgramStatus",
        methods(PROGRAM, "impl UserAndroid for WithProgramStatus {"),
    );
}
