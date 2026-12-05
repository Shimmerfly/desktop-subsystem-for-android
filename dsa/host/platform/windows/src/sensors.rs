//! The host's motion, light and environment sensors on Windows, read through
//! `Windows.Devices.Sensors`.
//!
//! Each kind the guest can have is the computer's default sensor of that kind: its
//! accelerometer, its gyrometer, its orientation sensor (which Windows fuses from the
//! accelerometer, the gyrometer and the magnetometer, so it points north when the computer
//! has one), its light sensor, its magnetometer, its barometer and its hinge angle sensor
//! (`HingeAngleSensor.GetDefaultAsync`). A proximity sensor has no default in Windows, so the
//! first one its device selector finds is used. A kind the computer does not have, or that
//! Windows does not let DSA read, has no sensor and is left out of the guest's list.
//!
//! A sensor runs only while its reading handler is attached: it is attached when the guest
//! turns the sensor on and removed when it turns it off, so Windows can power the sensor down
//! the rest of the time. Every reading comes from the sensor's `ReadingChanged` event; nothing
//! asks a sensor on a timer. The proximity and hinge sensors report only on change, so their
//! value is also read once as they start, because Android expects such a sensor to report its
//! value when it is turned on. The readings go to the core ([`dsa_host_core::sensors`]) as
//! Windows gives them, in g, degrees per second, a quaternion, lux, microtesla, hectopascals,
//! near or far with millimetres, and degrees; the core converts them.
//!
//! The readings keep the device's own axes: no sensor's `ReadingTransform` is set, so Windows
//! reports them in the built-in screen's natural orientation. The core turns them to the
//! screen as the user sees it, by the orientation this host gives it
//! ([`HostSensors::follow_screen`]): the rotation the display configuration
//! (`QueryDisplayConfig`) gives the built-in panel, which is how far the desktop is turned on
//! the screen the sensors are built into. It is read once when the sensor port starts and
//! again only when Windows announces a display change (`WM_DISPLAYCHANGE`, which Windows sends
//! every top-level window when a display's mode changes, a rotation included), which the
//! window manager's hidden settings window hears and hands to [`ScreenWatch`]. An external
//! monitor does not turn with the device, so its rotation is not asked. The two agree with
//! Microsoft's own table for `ReadingTransform` and `DisplayOrientations`: a panel whose
//! desktop is turned 90 degrees clockwise (`DISPLAYCONFIG_ROTATION_ROTATE90`, Portrait on a
//! landscape panel) reads the device's y as the screen's x and the device's -x as its y,
//! which is the core's turn of 90 degrees.
//!
//! [`report_interval_ms`] is the rate rule and [`built_in_orientation`] the choice of the
//! panel's rotation, and both are tested on every platform; the rest is Windows only.
//!
//! [`HostSensors::follow_screen`]: dsa_host_core::sensors::HostSensors::follow_screen

use std::time::Duration;

use dsa_host_core::sensors::{MagneticAccuracy, ScreenOrientation, PROXIMITY_FAR_CM};

/// How well a magnetometer is calibrated, from what Windows says (`MagnetometerAccuracy`: 0
/// unknown, 1 unreliable, 2 approximate, 3 high). Unknown, which a driver that does not report
/// its calibration gives for every reading, counts as high, as every other sensor here does:
/// read as low, it would have Android's compass apps ask the user to calibrate a sensor that
/// never says it is done.
pub fn magnetic_accuracy(windows: i32) -> MagneticAccuracy {
    match windows {
        1 => MagneticAccuracy::Unreliable,
        2 => MagneticAccuracy::Medium,
        _ => MagneticAccuracy::High,
    }
}

/// A proximity sensor's far reading in centimetres, from the farthest it sees in millimetres
/// when Windows says (`MaxDistanceInMillimeters`); otherwise the usual far reading of a sensor
/// that only knows near or far.
pub fn proximity_range_cm(max_mm: Option<u32>) -> f32 {
    match max_mm {
        Some(mm) if mm > 0 => mm as f32 / 10.0,
        _ => PROXIMITY_FAR_CM,
    }
}

/// The report interval, in milliseconds, Windows is asked for when a reading is wanted about
/// every `interval`: never shorter than the sensor's `minimum_ms`, and never 0, which would
/// ask for the sensor's default rate instead.
pub fn report_interval_ms(interval: Duration, minimum_ms: u32) -> u32 {
    let asked = u32::try_from(interval.as_millis()).unwrap_or(u32::MAX);
    asked.max(minimum_ms).max(1)
}

/// The display configuration's names for a path's output technology and rotation
/// (`DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY`, `DISPLAYCONFIG_ROTATION`), kept here so the choice
/// is tested on every platform.
pub mod display_config {
    pub const OUTPUT_TECHNOLOGY_INTERNAL: i32 = i32::MIN;
    pub const OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED: i32 = 11;
    pub const OUTPUT_TECHNOLOGY_UDI_EMBEDDED: i32 = 13;
    pub const ROTATION_IDENTITY: i32 = 1;
    pub const ROTATION_ROTATE90: i32 = 2;
    pub const ROTATION_ROTATE180: i32 = 3;
    pub const ROTATION_ROTATE270: i32 = 4;
}

/// How the built-in screen is turned, from the active display paths, each its output
/// technology and its rotation: the rotation of the first path to a built-in panel (one wired
/// inside the computer, as a laptop's or a tablet's is). Not turned when no built-in panel is
/// on, as with a desktop or a laptop closed on an external monitor: the device is then not
/// held in front of a screen it carries.
pub fn built_in_orientation(paths: &[(i32, i32)]) -> ScreenOrientation {
    use display_config::*;
    let built_in = paths.iter().find(|(technology, _)| {
        matches!(
            *technology,
            OUTPUT_TECHNOLOGY_INTERNAL
                | OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                | OUTPUT_TECHNOLOGY_UDI_EMBEDDED
        )
    });
    match built_in.map(|(_, rotation)| *rotation) {
        Some(ROTATION_ROTATE90) => ScreenOrientation::Deg90,
        Some(ROTATION_ROTATE180) => ScreenOrientation::Deg180,
        Some(ROTATION_ROTATE270) => ScreenOrientation::Deg270,
        // ROTATION_IDENTITY, none, or a value a later Windows adds.
        _ => ScreenOrientation::Deg0,
    }
}

#[cfg(windows)]
pub use system::{ScreenWatch, WindowsSensors};

#[cfg(windows)]
mod system {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use dsa_host_core::sensors::{
        proximity_cm, HostReading, HostSensorInfo, HostSensors, ReadingSink, RunningSensor,
        ScreenOrientationCell, SensorKind,
    };
    use windows::core::{Error as WinError, Result as WinResult};
    use windows::Devices::Enumeration::DeviceInformation;
    use windows::Devices::Sensors::{
        Accelerometer, AccelerometerReadingChangedEventArgs, Barometer,
        BarometerReadingChangedEventArgs, Gyrometer, GyrometerReadingChangedEventArgs,
        HingeAngleSensor, HingeAngleSensorReadingChangedEventArgs, LightSensor,
        LightSensorReadingChangedEventArgs, Magnetometer, MagnetometerReadingChangedEventArgs,
        OrientationSensor, OrientationSensorReadingChangedEventArgs, ProximitySensor,
        ProximitySensorReading, ProximitySensorReadingChangedEventArgs,
    };
    use windows::Foundation::TypedEventHandler;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    use windows_sys::Win32::Devices::Display::{
        GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_PATH_INFO, QDC_ONLY_ACTIVE_PATHS,
    };
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};

    use super::{built_in_orientation, magnetic_accuracy, proximity_range_cm, report_interval_ms};

    // The names this file keeps for the display configuration are Windows' own.
    const _: () = {
        use super::display_config as ours;
        use windows_sys::Win32::Devices::Display as sys;
        assert!(ours::OUTPUT_TECHNOLOGY_INTERNAL == sys::DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL);
        assert!(
            ours::OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                == sys::DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
        );
        assert!(
            ours::OUTPUT_TECHNOLOGY_UDI_EMBEDDED
                == sys::DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
        );
        assert!(ours::ROTATION_IDENTITY == sys::DISPLAYCONFIG_ROTATION_IDENTITY);
        assert!(ours::ROTATION_ROTATE90 == sys::DISPLAYCONFIG_ROTATION_ROTATE90);
        assert!(ours::ROTATION_ROTATE180 == sys::DISPLAYCONFIG_ROTATION_ROTATE180);
        assert!(ours::ROTATION_ROTATE270 == sys::DISPLAYCONFIG_ROTATION_ROTATE270);
    };

    /// Each active display path's output technology and rotation.
    fn display_paths() -> Result<Vec<(i32, i32)>, String> {
        // The configuration can change between asking for the sizes and reading it.
        for _ in 0..3 {
            let mut path_count = 0u32;
            let mut mode_count = 0u32;
            // SAFETY: both counts are valid out pointers.
            let status = unsafe {
                GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            };
            if status != ERROR_SUCCESS {
                return Err(format!(
                    "could not size the display configuration (error {status})"
                ));
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            // SAFETY: the arrays hold the counts passed with them; no topology is asked for
            // with QDC_ONLY_ACTIVE_PATHS.
            let status = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut path_count,
                    paths.as_mut_ptr(),
                    &mut mode_count,
                    modes.as_mut_ptr(),
                    std::ptr::null_mut(),
                )
            };
            if status == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if status != ERROR_SUCCESS {
                return Err(format!(
                    "could not read the display configuration (error {status})"
                ));
            }
            paths.truncate(path_count as usize);
            return Ok(paths
                .iter()
                .map(|path| (path.targetInfo.outputTechnology, path.targetInfo.rotation))
                .collect());
        }
        Err("the display configuration kept changing while it was read".into())
    }

    /// Where a sensor's handler hands its readings, until the sensor stops. Emptied before
    /// the handler is removed, so a reading Windows delivers while it is being removed goes
    /// nowhere.
    type Shared = Arc<Mutex<Option<ReadingSink>>>;

    fn give(shared: &Shared, reading: HostReading) {
        let sink = shared.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sink) = sink.as_ref() {
            sink(reading);
        }
    }

    /// What DSA needs of each kind of Windows sensor.
    trait WindowsSensor: Sized + 'static {
        fn open() -> WinResult<Self>;
        fn minimum_ms(&self) -> WinResult<u32>;
        fn set_report_ms(&self, ms: u32) -> WinResult<()>;
        fn attach(&self, shared: Shared) -> WinResult<i64>;
        fn detach(&self, token: i64) -> WinResult<()>;

        /// The largest value the sensor gives, in Android's units, when Windows says.
        fn max_range(&self) -> Option<f32> {
            None
        }

        /// Gives the sensor's reading now, once, as it starts. Android expects a sensor that
        /// reports on change to report its value when it is turned on, and Windows raises
        /// `ReadingChanged` only on the next change. A sensor that reports continuously gives
        /// its next reading at once anyway, and does nothing here.
        fn give_current(&self, shared: &Shared) {
            let _ = shared;
        }
    }

    /// A sensor found by its device selector (`GetDeviceSelector`), which Windows offers for
    /// sensors that have no default: the first one present. The search answers from the
    /// device database and is waited for on its completion, not polled.
    fn first_device(
        selector: WinResult<windows::core::HSTRING>,
    ) -> WinResult<windows::core::HSTRING> {
        let devices = DeviceInformation::FindAllAsyncAqsFilter(&selector?)?.join()?;
        if devices.Size()? == 0 {
            return Err(WinError::empty());
        }
        devices.GetAt(0)?.Id()
    }

    impl WindowsSensor for Magnetometer {
        fn open() -> WinResult<Self> {
            Magnetometer::GetDefault()
        }

        fn minimum_ms(&self) -> WinResult<u32> {
            self.MinimumReportInterval()
        }

        fn set_report_ms(&self, ms: u32) -> WinResult<()> {
            self.SetReportInterval(ms)
        }

        fn attach(&self, shared: Shared) -> WinResult<i64> {
            type Handler = TypedEventHandler<Magnetometer, MagnetometerReadingChangedEventArgs>;
            let handler = Handler::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let reading = args.Reading()?;
                    let accuracy = reading.DirectionalAccuracy().map(|a| a.0).unwrap_or(0);
                    // Microtesla, on the same axes as the accelerometer's.
                    let field = HostReading::MagneticField {
                        x: f64::from(reading.MagneticFieldX()?),
                        y: f64::from(reading.MagneticFieldY()?),
                        z: f64::from(reading.MagneticFieldZ()?),
                        accuracy: magnetic_accuracy(accuracy),
                    };
                    give(&shared, field);
                }
                Ok(())
            });
            self.ReadingChanged(&handler)
        }

        fn detach(&self, token: i64) -> WinResult<()> {
            self.RemoveReadingChanged(token)
        }
    }

    impl WindowsSensor for Barometer {
        fn open() -> WinResult<Self> {
            Barometer::GetDefault()
        }

        fn minimum_ms(&self) -> WinResult<u32> {
            self.MinimumReportInterval()
        }

        fn set_report_ms(&self, ms: u32) -> WinResult<()> {
            self.SetReportInterval(ms)
        }

        fn attach(&self, shared: Shared) -> WinResult<i64> {
            type Handler = TypedEventHandler<Barometer, BarometerReadingChangedEventArgs>;
            let handler = Handler::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let hpa = args.Reading()?.StationPressureInHectopascals()?;
                    give(&shared, HostReading::Pressure { hpa });
                }
                Ok(())
            });
            self.ReadingChanged(&handler)
        }

        fn detach(&self, token: i64) -> WinResult<()> {
            self.RemoveReadingChanged(token)
        }
    }

    /// A proximity reading in centimetres, for a sensor whose far reading is `far_cm`.
    fn proximity(reading: &ProximitySensorReading, far_cm: f32) -> WinResult<HostReading> {
        let detected = reading.IsDetected()?;
        let distance_mm = reading.DistanceInMillimeters().and_then(|d| d.Value()).ok();
        Ok(HostReading::Proximity {
            cm: proximity_cm(detected, distance_mm, far_cm),
        })
    }

    impl WindowsSensor for ProximitySensor {
        fn open() -> WinResult<Self> {
            ProximitySensor::FromId(&first_device(ProximitySensor::GetDeviceSelector())?)
        }

        /// Windows reports a proximity sensor on each change, at no rate it lets a program set.
        fn minimum_ms(&self) -> WinResult<u32> {
            Ok(0)
        }

        fn set_report_ms(&self, _ms: u32) -> WinResult<()> {
            Ok(())
        }

        fn attach(&self, shared: Shared) -> WinResult<i64> {
            type Handler =
                TypedEventHandler<ProximitySensor, ProximitySensorReadingChangedEventArgs>;
            let far_cm = self
                .max_range()
                .unwrap_or(dsa_host_core::sensors::PROXIMITY_FAR_CM);
            let handler = Handler::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    give(&shared, proximity(&args.Reading()?, far_cm)?);
                }
                Ok(())
            });
            self.ReadingChanged(&handler)
        }

        fn detach(&self, token: i64) -> WinResult<()> {
            self.RemoveReadingChanged(token)
        }

        fn max_range(&self) -> Option<f32> {
            let max_mm = self.MaxDistanceInMillimeters().and_then(|d| d.Value()).ok();
            Some(proximity_range_cm(max_mm))
        }

        fn give_current(&self, shared: &Shared) {
            let far_cm = self
                .max_range()
                .unwrap_or(dsa_host_core::sensors::PROXIMITY_FAR_CM);
            if let Ok(reading) = self.GetCurrentReading().and_then(|r| proximity(&r, far_cm)) {
                give(shared, reading);
            }
        }
    }

    impl WindowsSensor for HingeAngleSensor {
        fn open() -> WinResult<Self> {
            HingeAngleSensor::GetDefaultAsync()?.join()
        }

        /// Windows reports a hinge on each change past its threshold, at no rate it lets a
        /// program set.
        fn minimum_ms(&self) -> WinResult<u32> {
            Ok(0)
        }

        fn set_report_ms(&self, _ms: u32) -> WinResult<()> {
            Ok(())
        }

        fn attach(&self, shared: Shared) -> WinResult<i64> {
            type Handler =
                TypedEventHandler<HingeAngleSensor, HingeAngleSensorReadingChangedEventArgs>;
            let handler = Handler::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let degrees = args.Reading()?.AngleInDegrees()?;
                    give(&shared, HostReading::HingeAngle { degrees });
                }
                Ok(())
            });
            self.ReadingChanged(&handler)
        }

        fn detach(&self, token: i64) -> WinResult<()> {
            self.RemoveReadingChanged(token)
        }

        fn give_current(&self, shared: &Shared) {
            let current = self.GetCurrentReadingAsync().and_then(|op| op.join());
            if let Ok(degrees) = current.and_then(|reading| reading.AngleInDegrees()) {
                give(shared, HostReading::HingeAngle { degrees });
            }
        }
    }

    impl WindowsSensor for Accelerometer {
        fn open() -> WinResult<Self> {
            Accelerometer::GetDefault()
        }

        fn minimum_ms(&self) -> WinResult<u32> {
            self.MinimumReportInterval()
        }

        fn set_report_ms(&self, ms: u32) -> WinResult<()> {
            self.SetReportInterval(ms)
        }

        fn attach(&self, shared: Shared) -> WinResult<i64> {
            type Handler = TypedEventHandler<Accelerometer, AccelerometerReadingChangedEventArgs>;
            let handler = Handler::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let reading = args.Reading()?;
                    let acceleration = HostReading::Acceleration {
                        x: reading.AccelerationX()?,
                        y: reading.AccelerationY()?,
                        z: reading.AccelerationZ()?,
                    };
                    give(&shared, acceleration);
                }
                Ok(())
            });
            self.ReadingChanged(&handler)
        }

        fn detach(&self, token: i64) -> WinResult<()> {
            self.RemoveReadingChanged(token)
        }
    }

    impl WindowsSensor for Gyrometer {
        fn open() -> WinResult<Self> {
            Gyrometer::GetDefault()
        }

        fn minimum_ms(&self) -> WinResult<u32> {
            self.MinimumReportInterval()
        }

        fn set_report_ms(&self, ms: u32) -> WinResult<()> {
            self.SetReportInterval(ms)
        }

        fn attach(&self, shared: Shared) -> WinResult<i64> {
            type Handler = TypedEventHandler<Gyrometer, GyrometerReadingChangedEventArgs>;
            let handler = Handler::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let reading = args.Reading()?;
                    let rotation = HostReading::AngularVelocity {
                        x: reading.AngularVelocityX()?,
                        y: reading.AngularVelocityY()?,
                        z: reading.AngularVelocityZ()?,
                    };
                    give(&shared, rotation);
                }
                Ok(())
            });
            self.ReadingChanged(&handler)
        }

        fn detach(&self, token: i64) -> WinResult<()> {
            self.RemoveReadingChanged(token)
        }
    }

    impl WindowsSensor for OrientationSensor {
        fn open() -> WinResult<Self> {
            OrientationSensor::GetDefault()
        }

        fn minimum_ms(&self) -> WinResult<u32> {
            self.MinimumReportInterval()
        }

        fn set_report_ms(&self, ms: u32) -> WinResult<()> {
            self.SetReportInterval(ms)
        }

        fn attach(&self, shared: Shared) -> WinResult<i64> {
            type Handler =
                TypedEventHandler<OrientationSensor, OrientationSensorReadingChangedEventArgs>;
            let handler = Handler::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let quaternion = args.Reading()?.Quaternion()?;
                    let orientation = HostReading::Orientation {
                        w: f64::from(quaternion.W()?),
                        x: f64::from(quaternion.X()?),
                        y: f64::from(quaternion.Y()?),
                        z: f64::from(quaternion.Z()?),
                    };
                    give(&shared, orientation);
                }
                Ok(())
            });
            self.ReadingChanged(&handler)
        }

        fn detach(&self, token: i64) -> WinResult<()> {
            self.RemoveReadingChanged(token)
        }
    }

    impl WindowsSensor for LightSensor {
        fn open() -> WinResult<Self> {
            LightSensor::GetDefault()
        }

        fn minimum_ms(&self) -> WinResult<u32> {
            self.MinimumReportInterval()
        }

        fn set_report_ms(&self, ms: u32) -> WinResult<()> {
            self.SetReportInterval(ms)
        }

        fn attach(&self, shared: Shared) -> WinResult<i64> {
            type Handler = TypedEventHandler<LightSensor, LightSensorReadingChangedEventArgs>;
            let handler = Handler::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let lux = f64::from(args.Reading()?.IlluminanceInLux()?);
                    give(&shared, HostReading::Illuminance { lux });
                }
                Ok(())
            });
            self.ReadingChanged(&handler)
        }

        fn detach(&self, token: i64) -> WinResult<()> {
            self.RemoveReadingChanged(token)
        }
    }

    /// A Windows sensor while its handler is attached.
    struct Running<S: WindowsSensor> {
        sensor: S,
        token: i64,
        minimum_ms: u32,
        shared: Shared,
    }

    // SAFETY: the sensor classes of Windows.Devices.Sensors are agile, so they may be used
    // and released on any thread; the rest of the fields are Send.
    unsafe impl<S: WindowsSensor> Send for Running<S> {}

    impl<S: WindowsSensor> RunningSensor for Running<S> {
        fn set_interval(&mut self, interval: Duration) -> Result<(), String> {
            let ms = report_interval_ms(interval, self.minimum_ms);
            self.sensor.set_report_ms(ms).map_err(|e| e.to_string())
        }
    }

    impl<S: WindowsSensor> Drop for Running<S> {
        fn drop(&mut self) {
            *self.shared.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let _ = self.sensor.detach(self.token);
            // 0 gives the sensor back its default rate, and lets Windows power it down.
            let _ = self.sensor.set_report_ms(0);
        }
    }

    /// Makes sure this thread can use Windows Runtime objects. Calling it again is harmless.
    fn com() {
        // SAFETY: joins this thread to the multithreaded apartment, which it keeps for its
        // life; a thread already in one is left as it is.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    }

    fn describe<S: WindowsSensor>(kind: SensorKind) -> Option<HostSensorInfo> {
        let sensor = S::open().ok()?;
        let minimum_ms = sensor.minimum_ms().unwrap_or(16);
        Some(HostSensorInfo {
            kind,
            name: format!("Host {}", kind.name()),
            vendor: "DSA".into(),
            min_interval: Duration::from_millis(u64::from(minimum_ms)),
            max_range: sensor.max_range(),
        })
    }

    fn start<S: WindowsSensor>(
        kind: SensorKind,
        interval: Duration,
        sink: ReadingSink,
    ) -> Result<Box<dyn RunningSensor>, String> {
        let name = kind.name();
        let sensor = match S::open() {
            Ok(sensor) => sensor,
            Err(e) => return Err(format!("this computer's {name} is gone: {e}")),
        };
        let minimum_ms = sensor.minimum_ms().unwrap_or(16);
        let ms = report_interval_ms(interval, minimum_ms);
        if let Err(e) = sensor.set_report_ms(ms) {
            return Err(format!("the {name} did not take a rate of {ms} ms: {e}"));
        }
        let shared: Shared = Arc::new(Mutex::new(Some(sink)));
        let token = match sensor.attach(Arc::clone(&shared)) {
            Ok(token) => token,
            Err(e) => {
                let _ = sensor.set_report_ms(0);
                return Err(format!("the {name} gives no readings: {e}"));
            }
        };
        sensor.give_current(&shared);
        Ok(Box::new(Running {
            sensor,
            token,
            minimum_ms,
            shared,
        }))
    }

    /// How the built-in panel is turned now. A configuration that cannot be read counts as
    /// not turned: the readings still go out, on the device's own axes.
    fn built_in_now() -> dsa_host_core::sensors::ScreenOrientation {
        display_paths()
            .map(|paths| built_in_orientation(&paths))
            .unwrap_or_default()
    }

    /// Where the sensor port follows the screen's orientation, shared with the window that
    /// hears Windows announce a display change. Clones share it. It reads the display
    /// configuration only when the port starts following and when [`ScreenWatch::display_changed`]
    /// is called, never per reading.
    #[derive(Debug, Default, Clone)]
    pub struct ScreenWatch(Arc<Mutex<Option<ScreenOrientationCell>>>);

    impl ScreenWatch {
        /// Windows announced a display change, or the window that hears of them has just
        /// been made: the built-in panel's rotation is read once and given to the port, when
        /// it follows the screen. Nothing is read before it does.
        pub fn display_changed(&self) {
            let cell = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cell) = cell.as_ref() {
                cell.set(built_in_now());
            }
        }

        /// The port starts following the screen through `cell`: it is told the rotation now.
        /// Read under the lock, so a change announced meanwhile is not overwritten by an older
        /// read.
        fn follow(&self, cell: ScreenOrientationCell) {
            let mut followed = self.0.lock().unwrap_or_else(|e| e.into_inner());
            cell.set(built_in_now());
            *followed = Some(cell);
        }
    }

    /// The computer's default sensors, opened when the guest asks for them, and the watch
    /// the screen's orientation is followed through.
    #[derive(Debug, Default, Clone)]
    pub struct WindowsSensors {
        screen: ScreenWatch,
    }

    impl WindowsSensors {
        /// The sensors, following the screen through `screen`, which the window that hears of
        /// display changes also holds.
        pub fn new(screen: ScreenWatch) -> WindowsSensors {
            WindowsSensors { screen }
        }
    }

    impl HostSensors for WindowsSensors {
        fn available(&self) -> Vec<HostSensorInfo> {
            com();
            SensorKind::ALL
                .into_iter()
                .filter_map(|kind| match kind {
                    SensorKind::Accelerometer => describe::<Accelerometer>(kind),
                    SensorKind::Gyroscope => describe::<Gyrometer>(kind),
                    SensorKind::RotationVector => describe::<OrientationSensor>(kind),
                    SensorKind::Light => describe::<LightSensor>(kind),
                    SensorKind::MagneticField => describe::<Magnetometer>(kind),
                    SensorKind::Pressure => describe::<Barometer>(kind),
                    SensorKind::Proximity => describe::<ProximitySensor>(kind),
                    SensorKind::HingeAngle => describe::<HingeAngleSensor>(kind),
                })
                .collect()
        }

        fn start(
            &self,
            kind: SensorKind,
            interval: Duration,
            sink: ReadingSink,
        ) -> Result<Box<dyn RunningSensor>, String> {
            com();
            match kind {
                SensorKind::Accelerometer => start::<Accelerometer>(kind, interval, sink),
                SensorKind::Gyroscope => start::<Gyrometer>(kind, interval, sink),
                SensorKind::RotationVector => start::<OrientationSensor>(kind, interval, sink),
                SensorKind::Light => start::<LightSensor>(kind, interval, sink),
                SensorKind::MagneticField => start::<Magnetometer>(kind, interval, sink),
                SensorKind::Pressure => start::<Barometer>(kind, interval, sink),
                SensorKind::Proximity => start::<ProximitySensor>(kind, interval, sink),
                SensorKind::HingeAngle => start::<HingeAngleSensor>(kind, interval, sink),
            }
        }

        /// The built-in panel's rotation, now and on each display change the watch is told
        /// of.
        fn follow_screen(&self, screen: ScreenOrientationCell) {
            self.screen.follow(screen);
        }
    }
}
