//! The computer's power as Windows reports it, as the guest's battery state.

use dsa_host_core::power::PowerState;
use dsa_host_windows::power::from_system_status;

#[test]
fn fr10_a_laptop_on_battery_is_a_discharging_battery_at_its_charge() {
    assert_eq!(
        from_system_status(0, 1, 57, 0),
        PowerState {
            ac_online: false,
            battery_present: true,
            battery_percent: 57,
            charging: false,
            power_saver: false,
        }
    );
}

#[test]
fn fr10_a_charging_laptop_is_on_ac_power_and_charging() {
    let state = from_system_status(1, 8, 40, 0);
    assert!(state.ac_online && state.charging && state.battery_present);
    assert_eq!(state.battery_percent, 40);
    // Windows may not know the AC line while it knows the battery charges.
    assert!(from_system_status(255, 8, 40, 0).ac_online);
}

#[test]
fn fr10_battery_saver_on_the_host_is_battery_saver_in_the_guest() {
    assert!(from_system_status(0, 2, 15, 1).power_saver);
    assert!(from_system_status(1, 128, 255, 1).power_saver);
}

#[test]
fn fr10_a_desktop_without_a_battery_is_a_full_battery_on_ac_power() {
    assert_eq!(from_system_status(1, 128, 255, 0), PowerState::MAINS_ONLY);
    // A battery Windows cannot read counts as none.
    assert_eq!(from_system_status(255, 255, 255, 0), PowerState::MAINS_ONLY);
}

#[test]
fn fr10_an_unknown_charge_reads_as_full() {
    assert_eq!(from_system_status(1, 1, 255, 0).battery_percent, 100);
}

#[cfg(windows)]
#[test]
fn fr10_this_computers_power_can_be_read() {
    assert!(dsa_host_windows::power::read().is_some());
}

#[test]
fn fr10_windows_suspend_and_resume_notifications_are_the_hosts_sleep() {
    use dsa_host_windows::power::{sleep_event, SleepEvent};
    assert_eq!(sleep_event(0x4), Some(SleepEvent::Sleeping));
    assert_eq!(sleep_event(0x12), Some(SleepEvent::Woke));
    assert_eq!(sleep_event(0x7), Some(SleepEvent::Woke));
    // A power status or setting change is not sleep.
    assert_eq!(sleep_event(0xA), None);
    assert_eq!(sleep_event(0x8013), None);
}

#[test]
fn fr10_the_hosts_sleep_with_no_android_running_does_not_wait() {
    use dsa_host_windows::power::{on_sleep_event, SleepEvent};
    let hub = dsa_host_core::power::PowerHub::new();
    let started = std::time::Instant::now();
    on_sleep_event(&hub, SleepEvent::Sleeping);
    on_sleep_event(&hub, SleepEvent::Woke);
    assert!(started.elapsed() < std::time::Duration::from_millis(500));
}

#[cfg(windows)]
#[test]
fn fr10_the_service_can_follow_this_computers_sleep() {
    let hub = std::sync::Arc::new(dsa_host_core::power::PowerHub::new());
    let watch = dsa_host_windows::power::watch_sleep(hub).expect("the registration");
    drop(watch);
}

/// A `POWERBROADCAST_SETTING` as Windows lays it out: the GUID, the data's length, the data.
fn broadcast(guid: u128, value: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&((guid >> 96) as u32).to_le_bytes());
    bytes.extend_from_slice(&((guid >> 80) as u16).to_le_bytes());
    bytes.extend_from_slice(&((guid >> 64) as u16).to_le_bytes());
    bytes.extend_from_slice(&(guid as u64).to_be_bytes());
    bytes.extend_from_slice(&4u32.to_le_bytes());
    bytes.extend_from_slice(&value.to_le_bytes());
    bytes
}

#[test]
fn nfr3_fr10_power_setting_notifications_are_decoded() {
    use dsa_host_windows::power::{
        decode_setting, PowerSetting, GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING,
        GUID_ENERGY_SAVER_STATUS, GUID_POWER_SAVING_STATUS,
    };
    assert_eq!(
        decode_setting(&broadcast(GUID_ACDC_POWER_SOURCE, 0)),
        Some(PowerSetting::AcPower(true))
    );
    // On battery, and on a short-term source such as a UPS.
    assert_eq!(
        decode_setting(&broadcast(GUID_ACDC_POWER_SOURCE, 1)),
        Some(PowerSetting::AcPower(false))
    );
    assert_eq!(
        decode_setting(&broadcast(GUID_ACDC_POWER_SOURCE, 2)),
        Some(PowerSetting::AcPower(false))
    );
    assert_eq!(
        decode_setting(&broadcast(GUID_BATTERY_PERCENTAGE_REMAINING, 57)),
        Some(PowerSetting::BatteryPercent(57))
    );
    assert_eq!(
        decode_setting(&broadcast(GUID_POWER_SAVING_STATUS, 1)),
        Some(PowerSetting::BatterySaver(true))
    );
    assert_eq!(
        decode_setting(&broadcast(GUID_ENERGY_SAVER_STATUS, 2)),
        Some(PowerSetting::EnergySaver(2))
    );
}

#[test]
fn nfr3_the_guids_match_the_windows_sdk() {
    use dsa_host_windows::power::{
        GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING, GUID_ENERGY_SAVER_STATUS,
        GUID_POWER_SAVING_STATUS,
    };
    // As winnt.h of the Windows SDK 10.0.26100 writes them.
    let first = |guid: u128| broadcast(guid, 0)[..16].to_vec();
    assert_eq!(
        first(GUID_ACDC_POWER_SOURCE),
        [
            0x59, 0x9a, 0x3e, 0x5d, 0xd5, 0xe9, 0x00, 0x4b, 0xa6, 0xbd, 0xff, 0x34, 0xff, 0x51,
            0x65, 0x48
        ]
    );
    assert_eq!(
        first(GUID_BATTERY_PERCENTAGE_REMAINING),
        [
            0x41, 0x80, 0xad, 0xa7, 0x5a, 0xb4, 0xae, 0x4c, 0x87, 0xa3, 0xee, 0xcb, 0xb4, 0x68,
            0xa9, 0xe1
        ]
    );
    assert_eq!(
        first(GUID_POWER_SAVING_STATUS),
        [
            0xc0, 0x58, 0x09, 0xe0, 0x13, 0xc2, 0xce, 0x4a, 0xac, 0x77, 0xfe, 0xcc, 0xed, 0x2e,
            0xee, 0xa5
        ]
    );
    assert_eq!(
        first(GUID_ENERGY_SAVER_STATUS),
        [
            0x00, 0x84, 0x0e, 0x55, 0x9b, 0xe2, 0xd4, 0x41, 0xa7, 0x16, 0x44, 0x66, 0x55, 0x44,
            0x00, 0x00
        ]
    );
}

#[test]
fn nfr3_a_setting_this_does_not_follow_or_short_data_is_nothing() {
    use dsa_host_windows::power::{decode_setting, GUID_BATTERY_PERCENTAGE_REMAINING};
    // GUID_LIDSWITCH_STATE_CHANGE.
    assert_eq!(
        decode_setting(&broadcast(0xba3e0f4d_b817_4094_a2d1_d56379e6a0f3, 1)),
        None
    );
    let mut short = broadcast(GUID_BATTERY_PERCENTAGE_REMAINING, 57);
    short.truncate(22);
    assert_eq!(decode_setting(&short), None);
    assert_eq!(decode_setting(&[]), None);
    // A length that says more than there is.
    let mut long = broadcast(GUID_BATTERY_PERCENTAGE_REMAINING, 57);
    long[16..20].copy_from_slice(&64u32.to_le_bytes());
    assert_eq!(decode_setting(&long), None);
}

#[test]
fn fr10_energy_saver_on_windows_11_24h2_is_battery_saver_in_the_guest() {
    use dsa_host_core::guest_refresh::refresh_rate;
    use dsa_host_windows::power::{PowerSetting, PowerSettings};
    let read = from_system_status(1, 128, 255, 0);

    // Before any notification the read flag stands.
    let mut settings = PowerSettings::default();
    assert!(!settings.apply(read).power_saver);
    assert!(
        settings
            .apply(from_system_status(1, 128, 255, 1))
            .power_saver
    );

    // Windows before 11 24H2: battery saver.
    settings.take(PowerSetting::BatterySaver(true));
    assert!(settings.apply(read).power_saver);

    // Windows 11 24H2: energy saver wins over the older setting, which it keeps for old
    // programs, at either level.
    settings.take(PowerSetting::EnergySaver(0));
    assert!(!settings.apply(read).power_saver);
    settings.take(PowerSetting::EnergySaver(1));
    assert!(settings.apply(read).power_saver);
    settings.take(PowerSetting::EnergySaver(2));
    let state = settings.apply(read);
    assert!(state.power_saver);
    assert_eq!(refresh_rate(120, state.power_saver), 60);

    // The rest comes from the read, which alone says whether a battery charges.
    settings.take(PowerSetting::AcPower(false));
    settings.take(PowerSetting::BatteryPercent(3));
    let charging = from_system_status(1, 8, 40, 0);
    assert_eq!(
        settings.apply(charging),
        PowerState {
            power_saver: true,
            ..charging
        }
    );
}

#[cfg(windows)]
#[test]
fn nfr3_the_service_hears_this_computers_power_without_reading_it_again() {
    let hub = std::sync::Arc::new(dsa_host_core::power::PowerHub::new());
    let watch = dsa_host_windows::power::watch_power(hub).expect("the registrations");
    drop(watch);
}
