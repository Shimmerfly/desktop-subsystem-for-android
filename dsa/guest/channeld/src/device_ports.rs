//! The count of the host's device ports coming up, which the guest's HALs wait on.
//!
//! The host says each time it starts listening on one of the guest's device ports (sound,
//! video decoding, sensors, cameras). The daemon counts those in [`PROPERTY`]: a HAL that could
//! not reach its port notes the count before it tries, and after a failure it waits for the
//! count to change (bionic's `__system_property_wait`) instead of trying again on a timer.
//!
//! Only a change matters to a HAL, so the count goes on from what the property holds: a daemon
//! that restarts within a boot never sets a value a HAL has seen already.

/// The property the daemon counts in (`dsa-channeld.rc` and `channeld.cil` give it its type).
pub const PROPERTY: &str = "vendor.dsa.device_ports";

/// The count after `current`, the property's value now ("" while it is unset, which counts as
/// zero). It wraps rather than stopping at the largest value, so it always changes.
pub fn next_count(current: &str) -> String {
    let now: u32 = current.trim().parse().unwrap_or(0);
    now.wrapping_add(1).to_string()
}

/// The value the daemon gives the property when it starts and finds it unset, so the HALs
/// that started first wait on the property itself rather than on every property's change.
pub fn first_value(current: &str) -> Option<&'static str> {
    current.trim().is_empty().then_some("0")
}
