//! The installed service comes back when it ends with an error, as the Linux and macOS
//! services do, and stays stopped when someone stops it. Read from the installer's source
//! and from the exit code the service reports.
//!
//! The Service Control Manager runs a service's failure actions when its process dies without
//! reporting a stop. When the service reports itself stopped with an error exit code, it runs
//! them only if the service's "non-crash failures" flag is set
//! (`SERVICE_CONFIG_FAILURE_ACTIONS_FLAG`). dsa-hostd ends every failure of its own that way:
//! a configuration it cannot read, a local API whose listener fails with no connection open,
//! a panic. Without the flag, each of those left the service stopped until the next restart of
//! the computer.
#![cfg(windows)]

use dsa_host_windows::scm::{stopped_exit_code, SERVICE_NAME};

const INSTALLER: &str = include_str!("../installer/dsa.wxs");

/// The `ServiceInstall` element that installs DSA's service, from its start tag to its end.
fn service_install() -> &'static str {
    let tag = format!("<ServiceInstall Id=\"{SERVICE_NAME}\"");
    let start = INSTALLER
        .find(&tag)
        .unwrap_or_else(|| panic!("the installer has no {tag}"));
    let rest = &INSTALLER[start..];
    let end = rest
        .find("</ServiceInstall>")
        .expect("the service's ServiceInstall element is not closed");
    &rest[..end]
}

/// The attributes of the first element named exactly `name` inside `xml` (so
/// `ServiceConfig` does not match `util:ServiceConfig`), as name and value pairs.
fn attributes<'a>(xml: &'a str, name: &str) -> Vec<(&'a str, &'a str)> {
    let open = format!("<{name}");
    let start = xml
        .match_indices(&open)
        .map(|(at, _)| at)
        .find(|&at| {
            let after = xml[at + open.len()..].chars().next();
            let before = xml[..at].chars().next_back();
            after.is_some_and(char::is_whitespace) && before != Some(':')
        })
        .unwrap_or_else(|| panic!("the service's ServiceInstall has no <{name}> element"));
    let body = &xml[start + open.len()..];
    let body = &body[..body.find("/>").expect("the element is not closed")];
    let mut found = Vec::new();
    let mut rest = body;
    while let Some(eq) = rest.find("=\"") {
        let key = rest[..eq].trim();
        let value_start = eq + 2;
        let value_end = value_start
            + rest[value_start..]
                .find('"')
                .expect("an attribute value is not closed");
        found.push((key, &rest[value_start..value_end]));
        rest = &rest[value_end + 1..];
    }
    found
}

fn value<'a>(attributes: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| *value)
}

#[test]
fn nfr5_the_service_is_restarted_when_it_ends_with_an_error() {
    let service = service_install();

    // What the SCM does on a failure: restart, every time.
    let actions = attributes(service, "util:ServiceConfig");
    for which in [
        "FirstFailureActionType",
        "SecondFailureActionType",
        "ThirdFailureActionType",
    ] {
        assert_eq!(
            value(&actions, which),
            Some("restart"),
            "the service's {which} is not a restart: {actions:?}"
        );
    }

    // And that a service which reported itself stopped with an error is such a failure, not
    // only a process that died.
    let config = attributes(service, "ServiceConfig");
    assert_eq!(
        value(&config, "FailureActionsWhen"),
        Some("failedToStopOrReturnedError"),
        "the SCM restarts the service only when its process dies, not when it ends with an \
         error: {config:?}"
    );
    // Set when the package installs the service, and again when an upgrade or a repair puts
    // it over one installed before, so a service an earlier package installed gets it too.
    assert_eq!(
        value(&config, "OnInstall"),
        Some("yes"),
        "the flag is not set on installation: {config:?}"
    );
    assert_eq!(
        value(&config, "OnReinstall"),
        Some("yes"),
        "the flag is not set on a repair or reinstall: {config:?}"
    );

    // The service reports an error as a non-zero exit code, which the flag acts on, and a
    // stop someone asked for (setup replacing its files, the Services console) as success,
    // which it does not, so a stopped service stays stopped.
    assert_ne!(
        stopped_exit_code(false, true),
        0,
        "a service that ended on its own with an error reports success"
    );
    assert_eq!(stopped_exit_code(true, true), 0);
    assert_eq!(stopped_exit_code(true, false), 0);
    assert_eq!(stopped_exit_code(false, false), 0);
}
