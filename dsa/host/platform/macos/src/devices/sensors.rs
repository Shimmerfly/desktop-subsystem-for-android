//! The Mac's motion, light and environment sensors, as the guest's sensor HAL asks for them.
//!
//! A Mac has no sensor of the kinds the guest can have that macOS lets a program read. Each
//! is checked against the platforms Apple's documentation lists for the interface (the
//! `platforms` of its page, which leaves out macOS where the interface is not there; "Mac
//! Catalyst" is an iPad app on a Mac, which reports the sensor unavailable):
//!
//! - accelerometer, gyroscope, orientation: Core Motion's `CMMotionManager`, listed for iOS,
//!   iPadOS, Mac Catalyst, visionOS and watchOS, not macOS
//!   (<https://developer.apple.com/documentation/coremotion/cmmotionmanager>);
//! - magnetometer: the same `CMMotionManager`, whose `isMagnetometerAvailable` and
//!   `startMagnetometerUpdates(to:withHandler:)` are listed for iOS, iPadOS, Mac Catalyst and
//!   watchOS only. `CMMagnetometerData` is listed for macOS 10.15, but no macOS interface
//!   produces it (<https://developer.apple.com/documentation/coremotion/cmmotionmanager/ismagnetometeravailable>);
//! - barometer: Core Motion's `CMAltimeter`, `isRelativeAltitudeAvailable()` and
//!   `CMAltitudeData` are listed for iOS, iPadOS, Mac Catalyst and watchOS, and
//!   `CMAbsoluteAltitudeData` for those and visionOS, never macOS
//!   (<https://developer.apple.com/documentation/coremotion/cmaltimeter>);
//! - proximity: UIKit's `UIDevice.isProximityMonitoringEnabled` and `proximityState`,
//!   listed for iOS, iPadOS, Mac Catalyst, tvOS and visionOS, not macOS
//!   (<https://developer.apple.com/documentation/uikit/uidevice/isproximitymonitoringenabled>).
//!   `CMHeadphoneMotionManager` is on macOS 14, but it reports the motion of headphones, not
//!   of the Mac;
//! - hinge angle: MacBooks since the 2019 16-inch MacBook Pro measure the lid's angle, but
//!   Apple documents no interface for it. The device answers on IOKit's HID interface
//!   (Apple's vendor 0x05AC, product 0x8104, the sensor page's orientation usage), and the
//!   one known reader (github.com/samhenrigold/LidAngleSensor) asks it for feature report 1
//!   with `IOHIDDeviceGetReport` 30 times a second. Apple's page for that call says it
//!   blocks until the device answers and is meant for feature reports; a change arrives only
//!   as an input report (`IOHIDDeviceRegisterInputReportCallback`), and none is documented or
//!   known for this device. Android reports a hinge only when its angle changes, so a reader
//!   that asks over and over would wake the Mac for an angle that rarely moves; it is not
//!   done (<https://developer.apple.com/documentation/iokit/1588659-iohiddevicegetreport>);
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
