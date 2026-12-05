//! The computer's sensors for the apps in the guest: the kernel's IIO devices, and
//! iio-sensor-proxy where the kernel's are not readable.
//!
//! A convertible or tablet carries an accelerometer, often a gyroscope, a light sensor, a
//! magnetometer, a fused orientation, sometimes a barometer and, on some convertibles, a hinge
//! angle sensor, which the kernel shows under `/sys/bus/iio/devices`. Each is read in the
//! units IIO gives once its scale and offset are applied (m/s^2, rad/s, lux, a unit
//! quaternion, gauss, kilopascals, radians), turned by the mount matrix the firmware gives so
//! its axes are the screen's, and handed on in the host's units, which the core turns into
//! Android's. A sensor is read only while an app in the guest listens to it, at the rate the
//! app asks for; a hinge, which Android reports only on change, is handed on only when its
//! angle changes.
//!
//! Where iio-sensor-proxy holds the devices (it buffers them, and some drivers then refuse
//! direct reads), the light level and the accelerometer's orientation come from the proxy
//! instead: the light in lux, and gravity along the screen edge that points down.
//!
//! The proximity sensor comes from iio-sensor-proxy only, as near or far
//! (`ProximityNear`): IIO's proximity channel has no unit on most sensors, and the proxy
//! applies the near threshold the device's hardware database gives. It is claimed while an app
//! listens and its changes come from the proxy's `PropertiesChanged` signal, so nothing is read
//! between them.
//!
//! The kernel's IIO devices raise no event when a value changes: a reading through sysfs is
//! taken when it is asked for, and the event path IIO has (a triggered buffer on
//! `/dev/iio:deviceN`) needs root to set up, while this service runs as the user. So the
//! sensors read from IIO are read at the rate the app asks for, and only while it asks.
//!
//! The readings stay on the device's own axes; the core turns them to the screen as the user
//! sees it, by how the desktop has turned the built-in screen, which [`LinuxSensors`] follows
//! (`follow_screen`). GNOME says so for each monitor: its display configuration
//! (`org.gnome.Mutter.DisplayConfig`) gives the built-in monitor's transform, read once when
//! the sensor port starts and again only on its `MonitorsChanged` signal. Other desktops name
//! no such thing on a bus, and turn their screens by iio-sensor-proxy's
//! `AccelerometerOrientation`, which the proxy keeps up to date while the desktop holds the
//! accelerometer for its own turning; that is read once and then taken from the proxy's
//! `PropertiesChanged` signal. DSA does not claim the accelerometer for this: a claim of its
//! own would make the property follow the device even where the desktop does not turn its
//! screen, and would keep the sensor powered. With neither service, the screen counts as not
//! turned and nothing is followed.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use std::collections::HashMap;

use dsa_host_core::sensors::{
    proximity_cm, HostReading, HostSensorInfo, HostSensors, MagneticAccuracy, ReadingSink,
    RunningSensor, ScreenOrientation, ScreenOrientationCell, SensorKind, PROXIMITY_FAR_CM,
    STANDARD_GRAVITY,
};
use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

use super::dbus::proxy;

const IIO_DEVICES: &str = "/sys/bus/iio/devices";

const PROXY_SERVICE: &str = "net.hadess.SensorProxy";
const PROXY_PATH: &str = "/net/hadess/SensorProxy";
const PROXY: &str = "net.hadess.SensorProxy";

/// Where a sensor's readings come from.
#[derive(Debug, Clone, PartialEq)]
enum Source {
    /// An IIO device's folder, and the channel prefix (`in_accel`, `in_anglvel`,
    /// `in_illuminance`, `in_rot_quaternion`, `in_magn`, `in_pressure`, `in_angl0`).
    Iio { dir: PathBuf, channel: &'static str },
    /// iio-sensor-proxy.
    Proxy,
}

const MUTTER_SERVICE: &str = "org.gnome.Mutter.DisplayConfig";
const MUTTER_PATH: &str = "/org/gnome/Mutter/DisplayConfig";
const MUTTER: &str = "org.gnome.Mutter.DisplayConfig";

const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// The computer's sensors.
#[derive(Debug, Default)]
pub struct LinuxSensors;

impl LinuxSensors {
    pub fn new() -> LinuxSensors {
        LinuxSensors
    }
}

/// How far a screen with the Wayland output transform `transform` (as GNOME and wlroots name
/// it: 0 normal, 1 to 3 a quarter, a half and three quarters, 4 to 7 the same mirrored) is
/// turned. A transform of 90 degrees draws the desktop a quarter counter-clockwise on the
/// panel, for a device turned a quarter clockwise. A mirror does not turn the axes, so a
/// mirrored transform counts as its turn alone.
pub fn orientation_for_transform(transform: u32) -> ScreenOrientation {
    match transform % 4 {
        1 => ScreenOrientation::Deg90,
        2 => ScreenOrientation::Deg180,
        3 => ScreenOrientation::Deg270,
        _ => ScreenOrientation::Deg0,
    }
}

/// How far the device is turned for the orientation iio-sensor-proxy names: "left-up" is its
/// left edge up, a quarter clockwise. Nothing for "undefined", which the proxy says before it
/// knows.
pub fn orientation_for_proxy(orientation: &str) -> Option<ScreenOrientation> {
    match orientation {
        "normal" => Some(ScreenOrientation::Deg0),
        "left-up" => Some(ScreenOrientation::Deg90),
        "bottom-up" => Some(ScreenOrientation::Deg180),
        "right-up" => Some(ScreenOrientation::Deg270),
        _ => None,
    }
}

/// A monitor as GNOME's display configuration names it: connector, vendor, product, serial.
type MonitorSpec = (String, String, String, String);
/// One mode of a monitor: id, width, height, refresh rate, preferred scale, supported scales,
/// properties.
type MonitorMode = (
    String,
    i32,
    i32,
    f64,
    f64,
    Vec<f64>,
    HashMap<String, OwnedValue>,
);
/// A monitor, its modes and its properties.
type Monitor = (MonitorSpec, Vec<MonitorMode>, HashMap<String, OwnedValue>);
/// A logical monitor: x, y, scale, transform, primary, the monitors it shows on, properties.
type LogicalMonitor = (
    i32,
    i32,
    f64,
    u32,
    bool,
    Vec<MonitorSpec>,
    HashMap<String, OwnedValue>,
);
/// GetCurrentState's answer: serial, monitors, logical monitors, properties.
type DisplayState = (
    u32,
    Vec<Monitor>,
    Vec<LogicalMonitor>,
    HashMap<String, OwnedValue>,
);

/// The transform of the logical monitor the built-in monitor shows, among `logical` (each its
/// transform and its monitors' connectors), with `built_in` the built-in monitors' connectors.
/// Nothing when no built-in monitor is on.
pub fn built_in_transform(built_in: &[String], logical: &[(u32, Vec<String>)]) -> Option<u32> {
    logical
        .iter()
        .find(|(_, connectors)| connectors.iter().any(|c| built_in.contains(c)))
        .map(|(transform, _)| *transform)
}

/// How GNOME has turned the built-in monitor, when GNOME's display configuration answers.
/// `None` on another desktop, and on GNOME with no built-in monitor on, where the proxy's
/// orientation does not say how any screen is turned either: `Some(Deg0)` then.
fn mutter_orientation(session: &Connection) -> Option<ScreenOrientation> {
    let mutter = proxy(session, MUTTER_SERVICE, MUTTER_PATH.into(), MUTTER).ok()?;
    let (_, monitors, logical, _): DisplayState = mutter.call("GetCurrentState", &()).ok()?;
    let built_in: Vec<String> = monitors
        .iter()
        .filter(|(_, _, properties)| {
            properties
                .get("is-builtin")
                .and_then(|value| bool::try_from(value).ok())
                .unwrap_or(false)
        })
        .map(|((connector, _, _, _), _, _)| connector.clone())
        .collect();
    let logical: Vec<(u32, Vec<String>)> = logical
        .iter()
        .map(|(_, _, _, transform, _, shown_on, _)| {
            let connectors = shown_on.iter().map(|(c, _, _, _)| c.clone()).collect();
            (*transform, connectors)
        })
        .collect();
    Some(
        built_in_transform(&built_in, &logical)
            .map_or(ScreenOrientation::Deg0, orientation_for_transform),
    )
}

/// The orientation iio-sensor-proxy keeps, when it runs and knows one.
fn proxy_orientation(system: &Connection) -> Option<ScreenOrientation> {
    let sensor_proxy = proxy(system, PROXY_SERVICE, PROXY_PATH.into(), PROXY).ok()?;
    let orientation: String = sensor_proxy.get_property("AccelerometerOrientation").ok()?;
    orientation_for_proxy(&orientation)
}

/// What a `PropertiesChanged` signal of iio-sensor-proxy says of its orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyChange {
    /// The new orientation, carried by the signal.
    Now(ScreenOrientation),
    /// The orientation changed, but the signal does not carry it: it is read.
    Read,
    /// Nothing to do: the signal is about something else, or the orientation is "undefined",
    /// which leaves the last one.
    Nothing,
}

/// What the `PropertiesChanged` signal of `interface`, with its `changed` and `invalidated`
/// properties, says of iio-sensor-proxy's orientation.
pub fn proxy_orientation_change(
    interface: &str,
    changed: &mut HashMap<String, OwnedValue>,
    invalidated: &[String],
) -> ProxyChange {
    const NAME: &str = "AccelerometerOrientation";
    if interface != PROXY {
        return ProxyChange::Nothing;
    }
    if let Some(value) = changed.remove(NAME) {
        let orientation = String::try_from(value).unwrap_or_default();
        return orientation_for_proxy(&orientation).map_or(ProxyChange::Nothing, ProxyChange::Now);
    }
    if invalidated.iter().any(|name| name == NAME) {
        return ProxyChange::Read;
    }
    ProxyChange::Nothing
}

/// Follows GNOME's turn of the built-in monitor on the session bus into `screen`: read now,
/// and again on each `MonitorsChanged`. Returns false at once, having set nothing, when GNOME's
/// display configuration does not answer; otherwise it returns only when the bus goes away.
fn follow_mutter(screen: &ScreenOrientationCell) -> bool {
    let Ok(session) = Connection::session() else {
        return false;
    };
    let Ok(mutter) = proxy(&session, MUTTER_SERVICE, MUTTER_PATH.into(), MUTTER) else {
        return false;
    };
    // Subscribed before the first read, so a change in between is not missed.
    let Ok(changes) = mutter.receive_signal("MonitorsChanged") else {
        return false;
    };
    let Some(now) = mutter_orientation(&session) else {
        return false;
    };
    screen.set(now);
    for _ in changes {
        if let Some(now) = mutter_orientation(&session) {
            screen.set(now);
        }
    }
    true
}

/// Follows iio-sensor-proxy's orientation on the system bus into `screen`: read now, and again
/// from each `PropertiesChanged` that names it. Returns at once when the proxy does not run;
/// otherwise only when the bus goes away. An "undefined" orientation leaves the last one.
fn follow_proxy(screen: &ScreenOrientationCell) {
    let Ok(system) = Connection::system() else {
        return;
    };
    let present = proxy(&system, PROXY_SERVICE, PROXY_PATH.into(), PROXY)
        .ok()
        .and_then(|p| p.get_property::<bool>("HasAccelerometer").ok())
        .is_some();
    if !present {
        return;
    }
    let Ok(properties) = proxy(&system, PROXY_SERVICE, PROXY_PATH.into(), PROPERTIES) else {
        return;
    };
    // Subscribed before the first read, so a change in between is not missed.
    let Ok(changes) = properties.receive_signal("PropertiesChanged") else {
        return;
    };
    if let Some(now) = proxy_orientation(&system) {
        screen.set(now);
    }
    for message in changes {
        type Change = (String, HashMap<String, OwnedValue>, Vec<String>);
        let Ok((interface, mut changed, invalidated)) = message.body().deserialize::<Change>()
        else {
            continue;
        };
        let now = match proxy_orientation_change(&interface, &mut changed, &invalidated) {
            ProxyChange::Now(now) => Some(now),
            ProxyChange::Read => proxy_orientation(&system),
            ProxyChange::Nothing => None,
        };
        if let Some(now) = now {
            screen.set(now);
        }
    }
}

/// The IIO channel prefix for a kind of sensor.
fn channel(kind: SensorKind) -> &'static str {
    match kind {
        SensorKind::Accelerometer => "in_accel",
        SensorKind::Gyroscope => "in_anglvel",
        SensorKind::RotationVector => "in_rot_quaternion",
        SensorKind::Light => "in_illuminance",
        SensorKind::MagneticField => "in_magn",
        SensorKind::Pressure => "in_pressure",
        // Read through iio-sensor-proxy, never from IIO.
        SensorKind::Proximity => "in_proximity",
        // The hinge angle sensor names its hinge channel 0, then the screen's and the
        // keyboard's angles.
        SensorKind::HingeAngle => "in_angl0",
    }
}

/// The type's prefix of an indexed channel (`in_angl0` is of type `in_angl`), for the scale
/// and offset a driver gives once for all its channels of that type.
fn type_prefix(prefix: &str) -> &str {
    prefix.trim_end_matches(|c: char| c.is_ascii_digit())
}

/// A channel with one value, in IIO's units: its `_input`, else its `_raw` with its own offset
/// and scale or its type's.
fn scalar_value(dir: &Path, prefix: &str) -> Option<f64> {
    if let Some(input) = read_number(&dir.join(format!("{prefix}_input"))) {
        return Some(input);
    }
    let raw = read_number(&dir.join(format!("{prefix}_raw")))?;
    let of_type = type_prefix(prefix);
    let number = |what: &str| {
        read_number(&dir.join(format!("{prefix}_{what}")))
            .or_else(|| read_number(&dir.join(format!("{of_type}_{what}"))))
    };
    Some((raw + number("offset").unwrap_or(0.0)) * number("scale").unwrap_or(1.0))
}

fn read_text(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|t| t.trim().to_string())
}

fn read_number(path: &Path) -> Option<f64> {
    read_text(path)?.parse().ok()
}

/// A channel's scale: its own, else its type's, else 1.
fn scale(dir: &Path, prefix: &str, axis: &str) -> f64 {
    read_number(&dir.join(format!("{prefix}_{axis}_scale")))
        .or_else(|| read_number(&dir.join(format!("{prefix}_scale"))))
        .unwrap_or(1.0)
}

fn offset(dir: &Path, prefix: &str, axis: &str) -> f64 {
    read_number(&dir.join(format!("{prefix}_{axis}_offset")))
        .or_else(|| read_number(&dir.join(format!("{prefix}_offset"))))
        .unwrap_or(0.0)
}

/// One axis of a channel, in IIO's units.
fn axis_value(dir: &Path, prefix: &str, axis: &str) -> Option<f64> {
    if let Some(input) = read_number(&dir.join(format!("{prefix}_{axis}_input"))) {
        return Some(input);
    }
    let raw = read_number(&dir.join(format!("{prefix}_{axis}_raw")))?;
    Some((raw + offset(dir, prefix, axis)) * scale(dir, prefix, axis))
}

/// Parses a mount matrix (`"x1, y1, z1; x2, y2, z2; x3, y3, z3"`).
pub fn parse_mount_matrix(text: &str) -> Option<[[f64; 3]; 3]> {
    let rows: Vec<Vec<f64>> = text
        .split(';')
        .map(|row| {
            row.split(',')
                .filter_map(|v| v.trim().parse().ok())
                .collect()
        })
        .collect();
    if rows.len() != 3 || rows.iter().any(|r| r.len() != 3) {
        return None;
    }
    let mut m = [[0.0; 3]; 3];
    for (i, row) in rows.iter().enumerate() {
        m[i].copy_from_slice(row);
    }
    Some(m)
}

fn mount_matrix(dir: &Path, prefix: &str) -> [[f64; 3]; 3] {
    read_text(&dir.join(format!("{prefix}_mount_matrix")))
        .or_else(|| read_text(&dir.join("mount_matrix")))
        .and_then(|t| parse_mount_matrix(&t))
        .unwrap_or([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])
}

fn turn(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

/// A reading of the sensor at `source`.
fn read(
    kind: SensorKind,
    source: &Source,
    sensor_proxy: Option<&zbus::blocking::Proxy<'_>>,
) -> Option<HostReading> {
    match source {
        Source::Iio { dir, channel } => read_iio(kind, dir, channel),
        Source::Proxy => read_proxy(kind, sensor_proxy?),
    }
}

fn read_iio(kind: SensorKind, dir: &Path, prefix: &str) -> Option<HostReading> {
    match kind {
        SensorKind::MagneticField => {
            let v = [
                axis_value(dir, prefix, "x")?,
                axis_value(dir, prefix, "y")?,
                axis_value(dir, prefix, "z")?,
            ];
            let [x, y, z] = turn(&mount_matrix(dir, prefix), v);
            // IIO gives gauss; one gauss is 100 microtesla. IIO says nothing of calibration;
            // the sensor hubs convertibles carry calibrate in their firmware.
            Some(HostReading::MagneticField {
                x: x * 100.0,
                y: y * 100.0,
                z: z * 100.0,
                accuracy: MagneticAccuracy::High,
            })
        }
        // IIO gives kilopascals; one is 10 hectopascals.
        SensorKind::Pressure => Some(HostReading::Pressure {
            hpa: scalar_value(dir, prefix)? * 10.0,
        }),
        // IIO gives radians.
        SensorKind::HingeAngle => Some(HostReading::HingeAngle {
            degrees: scalar_value(dir, prefix)?.to_degrees(),
        }),
        SensorKind::Proximity => None,
        SensorKind::Accelerometer | SensorKind::Gyroscope => {
            let v = [
                axis_value(dir, prefix, "x")?,
                axis_value(dir, prefix, "y")?,
                axis_value(dir, prefix, "z")?,
            ];
            let [x, y, z] = turn(&mount_matrix(dir, prefix), v);
            Some(if kind == SensorKind::Accelerometer {
                // IIO gives m/s^2; the host's unit is g.
                HostReading::Acceleration {
                    x: x / STANDARD_GRAVITY,
                    y: y / STANDARD_GRAVITY,
                    z: z / STANDARD_GRAVITY,
                }
            } else {
                // IIO gives rad/s; the host's unit is degrees a second.
                HostReading::AngularVelocity {
                    x: x.to_degrees(),
                    y: y.to_degrees(),
                    z: z.to_degrees(),
                }
            })
        }
        SensorKind::Light => {
            let lux = read_number(&dir.join(format!("{prefix}_input"))).or_else(|| {
                let raw = read_number(&dir.join(format!("{prefix}_raw")))?;
                Some(raw * read_number(&dir.join(format!("{prefix}_scale"))).unwrap_or(1.0))
            })?;
            Some(HostReading::Illuminance { lux })
        }
        SensorKind::RotationVector => {
            // Four components, "x y z w", one scale for all.
            let text = read_text(&dir.join(format!("{prefix}_raw")))?;
            let values: Vec<f64> = text
                .split_whitespace()
                .filter_map(|v| v.parse().ok())
                .collect();
            let [x, y, z, w] = <[f64; 4]>::try_from(values).ok()?;
            let s = read_number(&dir.join(format!("{prefix}_scale"))).unwrap_or(1.0);
            Some(HostReading::Orientation {
                w: w * s,
                x: x * s,
                y: y * s,
                z: z * s,
            })
        }
    }
}

/// Gravity, in the host's convention (a screen lying face up reads z = -1), for the
/// orientation iio-sensor-proxy names.
pub fn gravity_for(orientation: &str) -> Option<HostReading> {
    let (x, y) = match orientation {
        "normal" => (0.0, -1.0),
        "bottom-up" => (0.0, 1.0),
        "left-up" => (1.0, 0.0),
        "right-up" => (-1.0, 0.0),
        _ => return None,
    };
    Some(HostReading::Acceleration { x, y, z: 0.0 })
}

fn read_proxy(kind: SensorKind, proxy: &zbus::blocking::Proxy<'_>) -> Option<HostReading> {
    match kind {
        SensorKind::Light => {
            let level: f64 = proxy.get_property("LightLevel").ok()?;
            let unit: String = proxy.get_property("LightLevelUnit").ok()?;
            (unit == "lux").then_some(HostReading::Illuminance { lux: level })
        }
        SensorKind::Accelerometer => {
            let orientation: String = proxy.get_property("AccelerometerOrientation").ok()?;
            gravity_for(&orientation)
        }
        _ => None,
    }
}

/// The IIO devices that give `kind`, by their folders.
fn iio_sources(kind: SensorKind) -> Vec<Source> {
    let prefix = channel(kind);
    let probe = match kind {
        SensorKind::Accelerometer | SensorKind::Gyroscope | SensorKind::MagneticField => {
            format!("{prefix}_x_raw")
        }
        SensorKind::RotationVector
        | SensorKind::Light
        | SensorKind::Pressure
        | SensorKind::HingeAngle => format!("{prefix}_raw"),
        // Near or far comes from iio-sensor-proxy only.
        SensorKind::Proximity => return Vec::new(),
    };
    let has_input = matches!(kind, SensorKind::Light | SensorKind::Pressure);
    let mut found: Vec<PathBuf> = fs::read_dir(IIO_DEVICES)
        .map(|dir| dir.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    found.sort();
    found
        .into_iter()
        .filter(|dir| {
            dir.join(&probe).exists() || (has_input && dir.join(format!("{prefix}_input")).exists())
        })
        .map(|dir| Source::Iio {
            dir,
            channel: prefix,
        })
        .collect()
}

fn proxy_has(kind: SensorKind) -> bool {
    let property = match kind {
        SensorKind::Accelerometer => "HasAccelerometer",
        SensorKind::Light => "HasAmbientLight",
        SensorKind::Proximity => "HasProximity",
        _ => return false,
    };
    let Ok(connection) = Connection::system() else {
        return false;
    };
    proxy(&connection, PROXY_SERVICE, PROXY_PATH.into(), PROXY)
        .ok()
        .and_then(|p| p.get_property::<bool>(property).ok())
        .unwrap_or(false)
}

/// The source to read `kind` from: an IIO device that reads now, else the proxy.
fn source_for(kind: SensorKind) -> Option<(Source, String)> {
    for source in iio_sources(kind) {
        if let Source::Iio { dir, .. } = &source {
            if read_iio(kind, dir, channel(kind)).is_some() {
                let name = read_text(&dir.join("name")).unwrap_or_else(|| kind.name().into());
                return Some((source, name));
            }
        }
    }
    proxy_has(kind).then(|| (Source::Proxy, format!("{} (iio-sensor-proxy)", kind.name())))
}

impl HostSensors for LinuxSensors {
    fn available(&self) -> Vec<HostSensorInfo> {
        SensorKind::ALL
            .iter()
            .filter_map(|&kind| {
                let (source, name) = source_for(kind)?;
                let min_interval = match (kind, &source) {
                    (SensorKind::Light | SensorKind::Pressure | SensorKind::HingeAngle, _)
                    | (_, Source::Proxy) => Duration::from_millis(100),
                    _ => Duration::from_millis(10),
                };
                Some(HostSensorInfo {
                    kind,
                    name,
                    vendor: "Linux IIO".into(),
                    min_interval,
                    max_range: None,
                })
            })
            .collect()
    }

    fn start(
        &self,
        kind: SensorKind,
        interval: Duration,
        sink: ReadingSink,
    ) -> Result<Box<dyn RunningSensor>, String> {
        let (source, _) =
            source_for(kind).ok_or_else(|| format!("this computer has no {}", kind.name()))?;
        if kind == SensorKind::Proximity {
            return start_proxy_proximity(sink);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let micros = Arc::new(AtomicU64::new(interval.as_micros() as u64));
        let (thread_stop, thread_micros) = (Arc::clone(&stop), Arc::clone(&micros));
        let thread = thread::Builder::new()
            .name(format!("dsa-sensor-{}", channel(kind)))
            .spawn(move || {
                // The proxy hands out readings only to a client that claimed the sensor,
                // for as long as its connection lasts.
                let connection = (source == Source::Proxy)
                    .then(Connection::system)
                    .and_then(Result::ok);
                let sensor_proxy = connection
                    .as_ref()
                    .and_then(|c| proxy(c, PROXY_SERVICE, PROXY_PATH.into(), PROXY).ok());
                if let Some(proxy) = &sensor_proxy {
                    let claim = match kind {
                        SensorKind::Light => "ClaimLight",
                        _ => "ClaimAccelerometer",
                    };
                    let _ = proxy.call::<_, _, ()>(claim, &());
                }
                // Android reports a hinge only when its angle changes.
                let on_change = kind == SensorKind::HingeAngle;
                let mut last = None;
                while !thread_stop.load(Ordering::Relaxed) {
                    if let Some(reading) = read(kind, &source, sensor_proxy.as_ref()) {
                        if !(on_change && last == Some(reading)) {
                            last = Some(reading);
                            sink(reading);
                        }
                    }
                    let wait = Duration::from_micros(thread_micros.load(Ordering::Relaxed));
                    thread::sleep(wait.max(Duration::from_millis(5)));
                }
                if let Some(proxy) = &sensor_proxy {
                    let release = match kind {
                        SensorKind::Light => "ReleaseLight",
                        _ => "ReleaseAccelerometer",
                    };
                    let _ = proxy.call::<_, _, ()>(release, &());
                }
            })
            .map_err(|e| format!("cannot start the sensor's thread: {e}"))?;
        Ok(Box::new(Running {
            stop,
            micros,
            thread: Some(thread),
        }))
    }

    /// GNOME's turn of the built-in monitor, else iio-sensor-proxy's orientation, each read
    /// once and then on its own change signal, on a thread that waits on the bus and does
    /// nothing in between. With neither service the thread ends at once and the screen stays
    /// not turned.
    fn follow_screen(&self, screen: ScreenOrientationCell) {
        let _ = thread::Builder::new()
            .name("dsa-sensors-screen".into())
            .spawn(move || {
                if !follow_mutter(&screen) {
                    follow_proxy(&screen);
                }
            });
    }
}

/// What a `PropertiesChanged` signal of iio-sensor-proxy says of its proximity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NearChange {
    /// Near or not, carried by the signal.
    Now(bool),
    /// It changed, but the signal does not carry it: it is read.
    Read,
    /// The signal is about something else.
    Nothing,
}

/// What the `PropertiesChanged` signal of `interface`, with its `changed` and `invalidated`
/// properties, says of iio-sensor-proxy's proximity.
pub fn proxy_near_change(
    interface: &str,
    changed: &mut HashMap<String, OwnedValue>,
    invalidated: &[String],
) -> NearChange {
    const NAME: &str = "ProximityNear";
    if interface != PROXY {
        return NearChange::Nothing;
    }
    if let Some(value) = changed.remove(NAME) {
        return bool::try_from(value).map_or(NearChange::Read, NearChange::Now);
    }
    if invalidated.iter().any(|name| name == NAME) {
        return NearChange::Read;
    }
    NearChange::Nothing
}

/// Near or far, as Android's proximity sensor reports it: 0 cm when near, its far reading
/// when not.
pub fn proximity_for_near(near: bool) -> HostReading {
    HostReading::Proximity {
        cm: proximity_cm(near, None, PROXIMITY_FAR_CM),
    }
}

/// Starts the proximity sensor through iio-sensor-proxy: a connection of its own claims it,
/// hands on its state now, then each change the proxy signals, on a thread that waits on the
/// bus and does nothing in between. Stopping closes the connection, which ends the wait and,
/// as the client is gone, the claim.
fn start_proxy_proximity(sink: ReadingSink) -> Result<Box<dyn RunningSensor>, String> {
    let connection =
        Connection::system().map_err(|e| format!("cannot reach the system bus: {e}"))?;
    let sensor_proxy = proxy(&connection, PROXY_SERVICE, PROXY_PATH.into(), PROXY)
        .map_err(|e| format!("cannot reach iio-sensor-proxy: {e}"))?;
    let properties = proxy(&connection, PROXY_SERVICE, PROXY_PATH.into(), PROPERTIES)
        .map_err(|e| format!("cannot reach iio-sensor-proxy: {e}"))?;
    // Subscribed before the claim and the first read, so a change in between is not missed.
    let changes = properties
        .receive_signal("PropertiesChanged")
        .map_err(|e| format!("cannot follow iio-sensor-proxy: {e}"))?;
    sensor_proxy
        .call::<_, _, ()>("ClaimProximity", &())
        .map_err(|e| format!("iio-sensor-proxy did not lend the proximity sensor: {e}"))?;
    let read = move || sensor_proxy.get_property::<bool>("ProximityNear").ok();
    if let Some(near) = read() {
        sink(proximity_for_near(near));
    }
    let thread = thread::Builder::new()
        .name("dsa-sensor-in_proximity".into())
        .spawn(move || {
            for message in changes {
                type Change = (String, HashMap<String, OwnedValue>, Vec<String>);
                let Ok((interface, mut changed, invalidated)) =
                    message.body().deserialize::<Change>()
                else {
                    continue;
                };
                let near = match proxy_near_change(&interface, &mut changed, &invalidated) {
                    NearChange::Now(near) => Some(near),
                    NearChange::Read => read(),
                    NearChange::Nothing => None,
                };
                if let Some(near) = near {
                    sink(proximity_for_near(near));
                }
            }
        })
        .map_err(|e| format!("cannot start the sensor's thread: {e}"))?;
    Ok(Box::new(ProxyProximity {
        connection: Some(connection),
        thread: Some(thread),
    }))
}

/// The proximity sensor while iio-sensor-proxy lends it.
struct ProxyProximity {
    connection: Option<Connection>,
    thread: Option<JoinHandle<()>>,
}

impl RunningSensor for ProxyProximity {
    /// The proxy reports on change, at no rate a client sets.
    fn set_interval(&mut self, _interval: Duration) -> Result<(), String> {
        Ok(())
    }
}

impl Drop for ProxyProximity {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            let _ = connection.close();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Running {
    stop: Arc<AtomicBool>,
    micros: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl RunningSensor for Running {
    fn set_interval(&mut self, interval: Duration) -> Result<(), String> {
        self.micros
            .store(interval.as_micros() as u64, Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_device(files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dsa-iio-{}-{}",
            std::process::id(),
            files.len() * 31 + files[0].0.len()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for (name, value) in files {
            fs::write(dir.join(name), value).unwrap();
        }
        dir
    }

    #[test]
    fn fr26_an_iio_accelerometer_reads_in_g_on_the_screens_axes() {
        let dir = fake_device(&[
            ("in_accel_x_raw", "0\n"),
            ("in_accel_y_raw", "100\n"),
            ("in_accel_z_raw", "-1000\n"),
            ("in_accel_scale", "0.0098066500\n"),
            ("in_accel_mount_matrix", "0, 1, 0; 1, 0, 0; 0, 0, 1\n"),
        ]);
        let reading = read_iio(SensorKind::Accelerometer, &dir, "in_accel").unwrap();
        let HostReading::Acceleration { x, y, z } = reading else {
            panic!("not an acceleration: {reading:?}");
        };
        assert!((x - 0.1).abs() < 1e-6, "{x}");
        assert!(y.abs() < 1e-6, "{y}");
        assert!((z + 1.0).abs() < 1e-6, "{z}");
        let android = reading.to_android().unwrap();
        assert!((android[2] - 9.80665).abs() < 1e-3);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fr26_an_iio_light_sensor_reads_in_lux() {
        let dir = fake_device(&[("in_illuminance_raw", "250"), ("in_illuminance_scale", "2")]);
        assert_eq!(
            read_iio(SensorKind::Light, &dir, "in_illuminance"),
            Some(HostReading::Illuminance { lux: 500.0 })
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fr26_the_proxys_orientation_reads_as_gravity() {
        assert_eq!(
            gravity_for("normal"),
            Some(HostReading::Acceleration {
                x: 0.0,
                y: -1.0,
                z: 0.0
            })
        );
        assert_eq!(gravity_for("undefined"), None);
    }

    #[test]
    fn fr26_the_screen_orientation_is_the_desktops_turn_of_the_built_in_screen() {
        assert_eq!(orientation_for_transform(0), ScreenOrientation::Deg0);
        // Drawn a quarter counter-clockwise: the device is turned a quarter clockwise.
        assert_eq!(orientation_for_transform(1), ScreenOrientation::Deg90);
        assert_eq!(orientation_for_transform(2), ScreenOrientation::Deg180);
        assert_eq!(orientation_for_transform(3), ScreenOrientation::Deg270);
        // Mirrored: the turn alone.
        assert_eq!(orientation_for_transform(6), ScreenOrientation::Deg180);

        // GNOME turns the built-in screen a quarter for "left-up", as the proxy names it.
        assert_eq!(
            orientation_for_proxy("normal"),
            Some(ScreenOrientation::Deg0)
        );
        assert_eq!(
            orientation_for_proxy("left-up"),
            Some(ScreenOrientation::Deg90)
        );
        assert_eq!(
            orientation_for_proxy("bottom-up"),
            Some(ScreenOrientation::Deg180)
        );
        assert_eq!(
            orientation_for_proxy("right-up"),
            Some(ScreenOrientation::Deg270)
        );
        assert_eq!(orientation_for_proxy("undefined"), None);
        // "left-up" is the turn whose gravity pulls toward the device's right edge.
        assert_eq!(
            gravity_for("left-up"),
            Some(HostReading::Acceleration {
                x: 1.0,
                y: 0.0,
                z: 0.0
            })
        );

        let built_in = vec!["eDP-1".to_string()];
        let logical = vec![
            (2, vec!["DP-1".to_string()]),
            (3, vec!["eDP-1".to_string()]),
        ];
        assert_eq!(built_in_transform(&built_in, &logical), Some(3));
        // A laptop closed on an external monitor.
        assert_eq!(built_in_transform(&built_in, &logical[..1]), None);
        assert_eq!(built_in_transform(&[], &logical), None);
    }

    #[test]
    fn fr26_the_proxys_change_signal_says_the_new_orientation() {
        let named = |value: &str| -> HashMap<String, OwnedValue> {
            let value = zbus::zvariant::Value::from(value).try_to_owned().unwrap();
            HashMap::from([("AccelerometerOrientation".to_string(), value)])
        };
        assert_eq!(
            proxy_orientation_change(PROXY, &mut named("left-up"), &[]),
            ProxyChange::Now(ScreenOrientation::Deg90)
        );
        // Not known yet: the last orientation stays.
        assert_eq!(
            proxy_orientation_change(PROXY, &mut named("undefined"), &[]),
            ProxyChange::Nothing
        );
        // Changed without its value: it is read.
        assert_eq!(
            proxy_orientation_change(
                PROXY,
                &mut HashMap::new(),
                &["AccelerometerOrientation".to_string()]
            ),
            ProxyChange::Read
        );
        // The light level changed, or another interface did: nothing to read.
        assert_eq!(
            proxy_orientation_change(PROXY, &mut HashMap::new(), &["LightLevel".to_string()]),
            ProxyChange::Nothing
        );
        assert_eq!(
            proxy_orientation_change("org.example", &mut named("left-up"), &[]),
            ProxyChange::Nothing
        );
    }

    #[test]
    fn fr26_an_iio_magnetometer_reads_in_microtesla_on_the_screens_axes() {
        let dir = fake_device(&[
            ("in_magn_x_raw", "100\n"),
            ("in_magn_y_raw", "-200\n"),
            ("in_magn_z_raw", "-400\n"),
            ("in_magn_scale", "0.001\n"),
            ("in_magn_mount_matrix", "0, 1, 0; 1, 0, 0; 0, 0, 1\n"),
            ("name", "magn_3d\n"),
        ]);
        let reading = read_iio(SensorKind::MagneticField, &dir, "in_magn").unwrap();
        let HostReading::MagneticField { x, y, z, accuracy } = reading else {
            panic!("not a magnetic field: {reading:?}");
        };
        // 0.1 gauss is 10 microtesla, after the mount matrix swaps x and y.
        assert!((x + 20.0).abs() < 1e-6, "{x}");
        assert!((y - 10.0).abs() < 1e-6, "{y}");
        assert!((z + 40.0).abs() < 1e-6, "{z}");
        assert_eq!(accuracy, MagneticAccuracy::High);
        let android = reading.to_android().unwrap();
        assert_eq!(android.len(), 4);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fr26_an_iio_barometer_reads_in_hectopascals() {
        let dir = fake_device(&[("in_pressure_input", "101.325\n"), ("name", "bmp280\n")]);
        let Some(HostReading::Pressure { hpa }) =
            read_iio(SensorKind::Pressure, &dir, "in_pressure")
        else {
            panic!("no pressure");
        };
        assert!((hpa - 1013.25).abs() < 1e-9, "{hpa}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fr26_an_iio_hinge_reads_in_degrees() {
        // The hinge sensor gives raw values and one scale for all its angle channels.
        let dir = fake_device(&[
            ("in_angl0_raw", "15708\n"),
            ("in_angl1_raw", "0\n"),
            ("in_angl_scale", "0.0001\n"),
        ]);
        let Some(HostReading::HingeAngle { degrees }) =
            read_iio(SensorKind::HingeAngle, &dir, "in_angl0")
        else {
            panic!("no hinge angle");
        };
        assert!((degrees - 90.0).abs() < 0.01, "{degrees}");
        // IIO's proximity has no unit, so it is never read from IIO.
        assert_eq!(read_iio(SensorKind::Proximity, &dir, "in_proximity"), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fr26_the_proxys_proximity_reads_near_and_far_in_centimetres() {
        let near = |value: bool| -> HashMap<String, OwnedValue> {
            let value = zbus::zvariant::Value::from(value).try_to_owned().unwrap();
            HashMap::from([("ProximityNear".to_string(), value)])
        };
        assert_eq!(
            proxy_near_change(PROXY, &mut near(true), &[]),
            NearChange::Now(true)
        );
        assert_eq!(
            proxy_near_change(PROXY, &mut HashMap::new(), &["ProximityNear".to_string()]),
            NearChange::Read
        );
        assert_eq!(
            proxy_near_change(PROXY, &mut HashMap::new(), &["LightLevel".to_string()]),
            NearChange::Nothing
        );
        assert_eq!(
            proxy_near_change("org.example", &mut near(true), &[]),
            NearChange::Nothing
        );
        assert_eq!(proximity_for_near(true), HostReading::Proximity { cm: 0.0 });
        assert_eq!(
            proximity_for_near(false),
            HostReading::Proximity {
                cm: f64::from(PROXIMITY_FAR_CM)
            }
        );
    }

    #[test]
    fn fr26_mount_matrices_are_read_and_bad_ones_refused() {
        assert_eq!(
            parse_mount_matrix("1, 0, 0; 0, -1, 0; 0, 0, 1"),
            Some([[1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]])
        );
        assert_eq!(parse_mount_matrix("1, 0; 0, 1"), None);
    }
}
