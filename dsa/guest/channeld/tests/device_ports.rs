//! The count the guest's HALs wait on for the host's device ports: each port the host starts
//! listening on changes it, a daemon that restarts goes on from it, and it is given a value
//! only when it has none.

use dsa_guest_channeld::device_ports::{first_value, next_count, PROPERTY};

#[test]
fn fr26_each_device_port_coming_up_changes_the_count() {
    assert_eq!(PROPERTY, "vendor.dsa.device_ports");
    assert_eq!(next_count(""), "1");
    assert_eq!(next_count("0"), "1");
    assert_eq!(next_count("41"), "42");
}

#[test]
fn fr26_a_restarted_daemon_never_sets_a_count_a_hal_has_seen() {
    // It goes on from the property rather than from zero.
    assert_eq!(next_count("7"), "8");
    // And it still changes at the largest value.
    assert_eq!(next_count(&u32::MAX.to_string()), "0");
    // A value it cannot read starts over, which is still a change for a HAL that saw it.
    assert_eq!(next_count("garbled"), "1");
}

#[test]
fn fr26_the_count_is_started_only_when_it_has_no_value() {
    assert_eq!(first_value(""), Some("0"));
    assert_eq!(first_value("3"), None);
}
