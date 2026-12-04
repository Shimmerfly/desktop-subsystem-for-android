//! The host's motion and light sensors on Windows, read through `Windows.Devices.Sensors`.
//!
//! Each kind the guest can have is the computer's default sensor of that kind: its
//! accelerometer, its gyrometer, its orientation sensor (which Windows fuses from the
//! accelerometer, the gyrometer and the compass) and its light sensor. A kind the computer
//! does not have, or that Windows does not let DSA read, has no default sensor and is left
//! out of the guest's list.
//!
//! A sensor runs only while its reading handler is attached: it is attached when the guest
//! turns the sensor on and removed when it turns it off, so Windows can power the sensor down
//! the rest of the time. The readings go to the core ([`dsa_host_core::sensors`]) as Windows
//! gives them, in g, degrees per second, a quaternion and lux; the core converts them.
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

use dsa_host_core::sensors::ScreenOrientation;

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
        HostReading, HostSensorInfo, HostSensors, ReadingSink, RunningSensor,
        ScreenOrientationCell, SensorKind,
    };
    use windows::core::Result as WinResult;
    use windows::Devices::Sensors::{
        Accelerometer, AccelerometerReadingChangedEventArgs, Gyrometer,
        GyrometerReadingChangedEventArgs, LightSensor, LightSensorReadingChangedEventArgs,
        OrientationSensor, OrientationSensorReadingChangedEventArgs,
    };
    use windows::Foundation::TypedEventHandler;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    use windows_sys::Win32::Devices::Display::{
        GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_PATH_INFO, QDC_ONLY_ACTIVE_PATHS,
    };
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};

    use super::{built_in_orientation, report_interval_ms};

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
            }
        }

        /// The built-in panel's rotation, now and on each display change the watch is told
        /// of.
        fn follow_screen(&self, screen: ScreenOrientationCell) {
            self.screen.follow(screen);
        }
    }
}
