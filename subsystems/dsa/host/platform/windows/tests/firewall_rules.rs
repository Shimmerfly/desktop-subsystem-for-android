//! The names of the firewall's rules for Android's processes. Who may connect is tested in the
//! shared core, and the rules on a computer by the installer's own test.
#![cfg(windows)]

use dsa_host_windows::app_programs::names::MARK;
use dsa_host_windows::firewall_rules::shared_rule_name;
use dsx_apps::programs::rules::{renamed, rule_name};
use dsx_setup::firewall::Network;

#[test]
fn fr28_the_rules_keep_the_names_that_installed_ones_have() {
    assert_eq!(
        Network::ALL.map(shared_rule_name),
        [
            "Desktop Subsystem for Android apps (private networks)",
            "Desktop Subsystem for Android apps (public networks)",
            "Desktop Subsystem for Android apps (domain networks)",
        ]
    );
    assert_eq!(
        rule_name(MARK, "A|B", Network::Public),
        "DSA: A B (public networks)"
    );
}

#[test]
fn fr28_a_rule_follows_its_apps_name_and_the_users_own_name_stays() {
    assert_eq!(
        renamed(MARK, "DSA: Old (private networks)", "New").as_deref(),
        Some("DSA: New (private networks)")
    );
    for of_the_user in ["My rule (private networks)", "DSA: Old", "DSA: Old (home)"] {
        assert_eq!(renamed(MARK, of_the_user, "New"), None, "{of_the_user}");
    }
}
