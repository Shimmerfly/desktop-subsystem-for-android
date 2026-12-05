//! The Mac's motion, light and environment sensors, as the guest's sensor HAL asks for them.
//!
//! A Mac has no sensor of the kinds the guest can have that macOS lets a program read:
//!
//! - accelerometer, gyroscope, orientation: Core Motion's device motion
//!   (`CMMotionManager`) is not available on macOS, only on iOS, iPadOS, watchOS, visionOS
//!   and Mac Catalyst, where a Mac reports it unavailable;
//! - magnetometer: the same `CMMotionManager`, and no Mac carries one;
//! - barometer: Core Motion's `CMAltimeter` has the same availability, and no Mac carries
//!   one;
//! - proximity: only UIKit's `UIDevice.proximityMonitoringEnabled`, an iOS interface, and no
//!   Mac carries one;
//! - hinge angle: recent MacBooks measure the lid's angle with a sensor, but Apple documents
//!   no interface for it; the one known way to read it is a vendor-specific HID report, asked
//!   for over and over, which is neither public nor an event;
//! - light: the ambient light sensor has no public interface.
//!
//! So the sensor port is served, and the guest is told the truth: this computer lends it no
//! sensors. Its apps see a device without them, as on a desktop without a sensor hub, rather
//! than a port that refuses the connection.
//!
//! With no reading to turn, the screen's orientation changes nothing, and a Mac's built-in
//! screen does not turn with the device anyway: nothing is followed, and the screen stays not
//! turned (the default [`HostSensors::follow_screen`]).

use std::time::Duration;

use dsa_host_core::sensors::{HostSensorInfo, HostSensors, ReadingSink, RunningSensor, SensorKind};

/// The Mac's sensors: none that macOS lets a program read.
#[derive(Debug, Default)]
pub struct MacSensors;

impl HostSensors for MacSensors {
    fn available(&self) -> Vec<HostSensorInfo> {
        Vec::new()
    }

    fn start(
        &self,
        kind: SensorKind,
        _interval: Duration,
        _sink: ReadingSink,
    ) -> Result<Box<dyn RunningSensor>, String> {
        Err(format!(
            "this Mac has no {kind:?} sensor that macOS lets a program read"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_host_core::sensors::{ScreenOrientation, ScreenOrientationCell};
    use std::sync::Arc;

    #[test]
    fn fr26_a_mac_offers_the_guest_no_sensor_it_cannot_read() {
        let sensors = MacSensors;
        assert!(sensors.available().is_empty());
        let sink: ReadingSink = Arc::new(|_| {});
        for kind in SensorKind::ALL {
            let sink = Arc::clone(&sink);
            assert!(sensors
                .start(kind, Duration::from_millis(20), sink)
                .is_err());
        }
        let screen = ScreenOrientationCell::default();
        sensors.follow_screen(screen.clone());
        assert_eq!(screen.get(), ScreenOrientation::Deg0);
    }
}
