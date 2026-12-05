//! The computer's sensors for the guest: the rate Windows is asked for, the built-in screen's
//! orientation, and, on Windows, reading a computer that may have no sensors at all without
//! failing.

use std::time::Duration;

use dsa_host_core::sensors::ScreenOrientation;
use dsa_host_core::sensors::{MagneticAccuracy, PROXIMITY_FAR_CM};
use dsa_host_windows::sensors::display_config::*;
use dsa_host_windows::sensors::{
    built_in_orientation, magnetic_accuracy, proximity_range_cm, report_interval_ms,
};

#[test]
fn fr26_the_report_interval_is_never_shorter_than_the_sensor_gives() {
    assert_eq!(report_interval_ms(Duration::from_millis(5), 16), 16);
    assert_eq!(report_interval_ms(Duration::from_millis(50), 16), 50);
    // 0 would ask Windows for the sensor's default rate, not the fastest.
    assert_eq!(report_interval_ms(Duration::ZERO, 0), 1);
    let forever = Duration::from_secs(u64::MAX);
    assert_eq!(report_interval_ms(forever, 0), u32::MAX);
}

#[test]
fn fr26_the_screen_orientation_is_the_built_in_panels_rotation() {
    // DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL: a monitor on a DisplayPort cable.
    let external = (10, ROTATION_ROTATE180);
    for (rotation, wanted) in [
        (ROTATION_IDENTITY, ScreenOrientation::Deg0),
        // Portrait on a landscape panel: the device turned a quarter clockwise.
        (ROTATION_ROTATE90, ScreenOrientation::Deg90),
        (ROTATION_ROTATE180, ScreenOrientation::Deg180),
        (ROTATION_ROTATE270, ScreenOrientation::Deg270),
    ] {
        for technology in [
            OUTPUT_TECHNOLOGY_INTERNAL,
            OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
            OUTPUT_TECHNOLOGY_UDI_EMBEDDED,
        ] {
            // An external monitor turned its own way does not count, before or after.
            let paths = [external, (technology, rotation), external];
            assert_eq!(
                built_in_orientation(&paths),
                wanted,
                "{technology} {rotation}"
            );
        }
    }
    // A desktop, or a laptop closed on an external monitor: nothing the device carries turns.
    assert_eq!(built_in_orientation(&[external]), ScreenOrientation::Deg0);
    assert_eq!(built_in_orientation(&[]), ScreenOrientation::Deg0);
    // A rotation a later Windows might add reads as not turned.
    let unknown = [(OUTPUT_TECHNOLOGY_INTERNAL, 9)];
    assert_eq!(built_in_orientation(&unknown), ScreenOrientation::Deg0);
}

#[cfg(windows)]
#[test]
fn fr26_following_the_screen_orientation_never_fails() {
    use dsa_host_core::sensors::{HostSensors, ScreenOrientationCell};
    use dsa_host_windows::sensors::{ScreenWatch, WindowsSensors};

    // A build machine has no built-in panel, or one that is not turned; either answers, as
    // the port starts and on a display change.
    let watch = ScreenWatch::default();
    // A change announced before the port follows reads nothing and fails nothing.
    watch.display_changed();
    let screen = ScreenOrientationCell::default();
    WindowsSensors::new(watch.clone()).follow_screen(screen.clone());
    let started = screen.get();
    watch.display_changed();
    // Nothing turned between the two reads.
    assert_eq!(screen.get(), started);
}

#[cfg(windows)]
#[test]
fn fr26_listing_the_sensors_never_fails_and_names_each_kind_once() {
    use dsa_host_core::sensors::HostSensors;
    use dsa_host_windows::sensors::WindowsSensors;

    // A build machine usually has no sensors, and then the list is empty.
    let listed = WindowsSensors::default().available();
    for (i, sensor) in listed.iter().enumerate() {
        assert!(listed[..i].iter().all(|other| other.kind != sensor.kind));
    }
}

#[cfg(windows)]
#[test]
fn fr26_a_sensor_the_computer_lacks_does_not_start() {
    use std::sync::Arc;

    use dsa_host_core::sensors::{HostReading, HostSensors, ReadingSink, SensorKind};
    use dsa_host_windows::sensors::WindowsSensors;

    let listed = WindowsSensors::default().available();
    for kind in SensorKind::ALL {
        if listed.iter().any(|sensor| sensor.kind == kind) {
            continue;
        }
        let interval = Duration::from_millis(20);
        let sink: ReadingSink = Arc::new(|_: HostReading| {});
        let started = WindowsSensors::default().start(kind, interval, sink);
        assert!(started.is_err(), "the {} started", kind.name());
    }
}

#[test]
fn fr26_the_magnetometers_calibration_is_androids_sensor_status() {
    // MagnetometerAccuracy: Unknown, Unreliable, Approximate, High.
    assert_eq!(magnetic_accuracy(0), MagneticAccuracy::High);
    assert_eq!(magnetic_accuracy(1), MagneticAccuracy::Unreliable);
    assert_eq!(magnetic_accuracy(2), MagneticAccuracy::Medium);
    assert_eq!(magnetic_accuracy(3), MagneticAccuracy::High);
    assert_eq!(MagneticAccuracy::Unreliable.to_android(), 0.0);
    assert_eq!(MagneticAccuracy::High.to_android(), 3.0);
}

#[test]
fn fr26_a_proximity_sensors_range_is_in_centimetres() {
    assert_eq!(proximity_range_cm(Some(100)), 10.0);
    // A sensor that does not say how far it sees, or says 0, has the usual far reading.
    assert_eq!(proximity_range_cm(None), PROXIMITY_FAR_CM);
    assert_eq!(proximity_range_cm(Some(0)), PROXIMITY_FAR_CM);
}
