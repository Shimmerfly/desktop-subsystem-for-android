//! The computer's sensors for the apps in the guest: the kernel's IIO devices, and
//! iio-sensor-proxy where the kernel's are not readable.
//!
//! A convertible or tablet carries an accelerometer, often a gyroscope, a light sensor, a
//! magnetometer, a fused orientation, sometimes a barometer and, on some convertibles, a hinge
//! angle sensor, which the kernel shows under `/sys/bus/iio/devices`. Each is read in the
//! units IIO gives once its scale and offset are applied (m/s^2, rad/s, lux, a unit
//! quaternion, gauss, kilopascals, radians), turned by the mount matrix the firmware gives so
//! its axes are the screen's, and handed on in the host's units, which the core turns into
//! Android's. A sensor runs only while an app in the guest listens to it.
//!
//! An IIO device tells a program of a new reading only through its buffer
//! (`/dev/iio:deviceN`): a channel's sysfs file is read when asked and never signals a change
//! ([`crate::iio_scan`]). Setting a buffer up needs root, so the service does it and lends this
//! program the open device node ([`super::iio_buffer`], [`crate::sensor_buffers`]); a thread
//! sleeps on the node and wakes only for a sample the device pushed. A HID sensor hub pushes
//! one when its value moves past the sensitivity it keeps, so an unchanged sensor wakes
//! nobody, and the rate the app asks for is written as the device's sampling frequency. A
//! light sensor or a hinge, which Android reports only on change, hands on a sample only when
//! it differs from the last.
//!
//! Without a buffer (a device whose driver has none, or one another program, such as
//! iio-sensor-proxy, has open), a continuous sensor (accelerometer, gyroscope, orientation,
//! magnetometer, barometer) is read from sysfs at the rate the app asks for, which is the rate
//! Android asks it to report at. A hinge is not sampled: without its buffer it is not
//! offered. A light sensor without a buffer comes from iio-sensor-proxy when it runs, and is
//! read from sysfs at the app's rate, handed on only when it changes, only where neither
//! exists: the kernel gives no other way to learn of its change.
//!
//! Where iio-sensor-proxy holds the devices (it buffers them, and some drivers then refuse
//! direct reads), the light level and the accelerometer's orientation come from the proxy
//! instead: the light in lux, and gravity along the screen edge that points down. The proximity
//! sensor comes from iio-sensor-proxy only, as near or far (`ProximityNear`): IIO's proximity
//! channel has no unit on most sensors, and the proxy applies the near threshold the device's
//! hardware database gives. Each is claimed while an app listens, and its changes come from the
//! proxy's `PropertiesChanged` signal, which the proxy sends only when the value changes, so
//! nothing is read between them.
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
use super::iio_buffer;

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
#[derive(Debug)]
pub struct LinuxSensors {
    /// Where the service lends IIO buffers.
    lender: PathBuf,
}

impl LinuxSensors {
    pub fn new() -> LinuxSensors {
        LinuxSensors {
            lender: PathBuf::from(iio_buffer::LENDER_SOCKET),
        }
    }
}

impl Default for LinuxSensors {
    fn default() -> LinuxSensors {
        LinuxSensors::new()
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

/// A reading of `kind` from `values` in IIO's units (three axes, one value, or a quaternion's
/// x, y, z, w), the axes turned by the mount matrix `matrix`.
fn reading_from(kind: SensorKind, values: &[f64], matrix: &[[f64; 3]; 3]) -> Option<HostReading> {
    let axes = || -> Option<[f64; 3]> {
        let v: [f64; 3] = values.get(..3)?.try_into().ok()?;
        Some(turn(matrix, v))
    };
    let one = || values.first().copied();
    match kind {
        SensorKind::MagneticField => {
            let [x, y, z] = axes()?;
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
        SensorKind::Pressure => Some(HostReading::Pressure { hpa: one()? * 10.0 }),
        // IIO gives radians.
        SensorKind::HingeAngle => Some(HostReading::HingeAngle {
            degrees: one()?.to_degrees(),
        }),
        SensorKind::Proximity => None,
        // IIO gives m/s^2; the host's unit is g.
        SensorKind::Accelerometer => {
            let [x, y, z] = axes()?;
            Some(HostReading::Acceleration {
                x: x / STANDARD_GRAVITY,
                y: y / STANDARD_GRAVITY,
                z: z / STANDARD_GRAVITY,
            })
        }
        // IIO gives rad/s; the host's unit is degrees a second.
        SensorKind::Gyroscope => {
            let [x, y, z] = axes()?;
            Some(HostReading::AngularVelocity {
                x: x.to_degrees(),
                y: y.to_degrees(),
                z: z.to_degrees(),
            })
        }
        SensorKind::Light => Some(HostReading::Illuminance { lux: one()? }),
        SensorKind::RotationVector => {
            let [x, y, z, w]: [f64; 4] = values.get(..4)?.try_into().ok()?;
            Some(HostReading::Orientation { w, x, y, z })
        }
    }
}

/// The scan elements a kind's buffered samples carry.
fn scan_channels(kind: SensorKind) -> &'static [&'static str] {
    match kind {
        SensorKind::Accelerometer => &["in_accel_x", "in_accel_y", "in_accel_z"],
        SensorKind::Gyroscope => &["in_anglvel_x", "in_anglvel_y", "in_anglvel_z"],
        SensorKind::MagneticField => &["in_magn_x", "in_magn_y", "in_magn_z"],
        SensorKind::RotationVector => &["in_rot_quaternion"],
        SensorKind::Light => &["in_illuminance"],
        SensorKind::Pressure => &["in_pressure"],
        SensorKind::HingeAngle => &["in_angl0"],
        SensorKind::Proximity => &[],
    }
}

/// Whether Android reports `kind` only when it changes.
fn on_change(kind: SensorKind) -> bool {
    matches!(
        kind,
        SensorKind::Light | SensorKind::HingeAngle | SensorKind::Proximity
    )
}

/// What turns a buffered sample's raw values into IIO's units: each scan element's offset and
/// scale, read once when the sensor starts, and the mount matrix.
#[derive(Debug, Clone, PartialEq)]
pub struct Calibration {
    channels: Vec<(String, f64, f64)>,
    matrix: [[f64; 3]; 3],
}

/// A channel's own offset or scale, else its type's.
fn scalar_number(dir: &Path, prefix: &str, what: &str) -> Option<f64> {
    read_number(&dir.join(format!("{prefix}_{what}")))
        .or_else(|| read_number(&dir.join(format!("{}_{what}", type_prefix(prefix)))))
}

fn calibration(kind: SensorKind, dir: &Path) -> Calibration {
    let prefix = channel(kind);
    let channels: Vec<(String, f64, f64)> = match kind {
        SensorKind::Accelerometer | SensorKind::Gyroscope | SensorKind::MagneticField => {
            ["x", "y", "z"]
                .iter()
                .map(|axis| {
                    (
                        format!("{prefix}_{axis}"),
                        offset(dir, prefix, axis),
                        scale(dir, prefix, axis),
                    )
                })
                .collect()
        }
        _ => vec![(
            prefix.to_string(),
            scalar_number(dir, prefix, "offset").unwrap_or(0.0),
            scalar_number(dir, prefix, "scale").unwrap_or(1.0),
        )],
    };
    Calibration {
        channels,
        matrix: mount_matrix(dir, prefix),
    }
}

/// A reading of `kind` from one buffered sample.
pub fn buffered_reading(
    kind: SensorKind,
    layout: &crate::iio_scan::Layout,
    sample: &[u8],
    calibration: &Calibration,
) -> Option<HostReading> {
    let mut values = Vec::with_capacity(4);
    for (name, offset, scale) in &calibration.channels {
        for raw in layout.values(sample, name)? {
            values.push((raw + offset) * scale);
        }
    }
    reading_from(kind, &values, &calibration.matrix)
}

fn read_iio(kind: SensorKind, dir: &Path, prefix: &str) -> Option<HostReading> {
    let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    match kind {
        SensorKind::Accelerometer | SensorKind::Gyroscope | SensorKind::MagneticField => {
            let v = [
                axis_value(dir, prefix, "x")?,
                axis_value(dir, prefix, "y")?,
                axis_value(dir, prefix, "z")?,
            ];
            reading_from(kind, &v, &mount_matrix(dir, prefix))
        }
        SensorKind::Pressure | SensorKind::HingeAngle => {
            reading_from(kind, &[scalar_value(dir, prefix)?], &identity)
        }
        SensorKind::Proximity => None,
        SensorKind::Light => {
            let lux = read_number(&dir.join(format!("{prefix}_input"))).or_else(|| {
                let raw = read_number(&dir.join(format!("{prefix}_raw")))?;
                Some(raw * read_number(&dir.join(format!("{prefix}_scale"))).unwrap_or(1.0))
            })?;
            reading_from(kind, &[lux], &identity)
        }
        SensorKind::RotationVector => {
            // Four components, "x y z w", one scale for all.
            let text = read_text(&dir.join(format!("{prefix}_raw")))?;
            let s = read_number(&dir.join(format!("{prefix}_scale"))).unwrap_or(1.0);
            let values: Vec<f64> = text
                .split_whitespace()
                .filter_map(|v| v.parse::<f64>().ok())
                .map(|v| v * s)
                .collect();
            if values.len() != 4 {
                return None;
            }
            reading_from(kind, &values, &identity)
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
        SensorKind::Proximity => {
            let near: bool = proxy.get_property("ProximityNear").ok()?;
            Some(proximity_for_near(near))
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

/// Whether the IIO device at `dir` can buffer every scan element `kind` needs.
fn buffered(kind: SensorKind, dir: &Path) -> bool {
    let channels = scan_channels(kind);
    !channels.is_empty()
        && channels
            .iter()
            .all(|c| crate::iio_scan::has_scan_element(dir, c))
}

/// The source to read `kind` from: an IIO device that reads now (one with a buffer first),
/// else the proxy. A hinge comes only from a device with a buffer, and a light sensor without
/// one only when the proxy has none either.
fn source_for(kind: SensorKind) -> Option<(Source, String)> {
    let reads: Vec<PathBuf> = iio_sources(kind)
        .into_iter()
        .filter_map(|source| match source {
            Source::Iio { dir, .. } => read_iio(kind, &dir, channel(kind)).map(|_| dir),
            Source::Proxy => None,
        })
        .collect();
    let named = |dir: &PathBuf| {
        let name = read_text(&dir.join("name")).unwrap_or_else(|| kind.name().into());
        (
            Source::Iio {
                dir: dir.clone(),
                channel: channel(kind),
            },
            name,
        )
    };
    if let Some(dir) = reads.iter().find(|dir| buffered(kind, dir)) {
        return Some(named(dir));
    }
    let proxy =
        || proxy_has(kind).then(|| (Source::Proxy, format!("{} (iio-sensor-proxy)", kind.name())));
    match kind {
        SensorKind::HingeAngle => None,
        SensorKind::Light => proxy().or_else(|| reads.first().map(named)),
        _ => reads.first().map(named).or_else(proxy),
    }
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
        let Source::Iio { dir, channel } = source else {
            return start_proxy_sensor(kind, sink);
        };
        if buffered(kind, &dir) {
            match iio_buffer::borrow(&self.lender, &dir, scan_channels(kind), interval) {
                Ok(lent) => return start_buffered(kind, &dir, lent, sink),
                Err(why) => {
                    if kind == SensorKind::Light && proxy_has(kind) {
                        return start_proxy_sensor(kind, sink);
                    }
                    if kind == SensorKind::HingeAngle {
                        return Err(format!(
                            "the hinge angle is reported only on change, and its buffer is \
                             not lent: {why}"
                        ));
                    }
                }
            }
        }
        start_sampled(kind, dir, channel, interval, sink)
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

/// Reads an IIO sensor without a buffer from sysfs, at the rate the app asks for, on a thread
/// of its own; an on-change sensor is handed on only when it changes.
fn start_sampled(
    kind: SensorKind,
    dir: PathBuf,
    channel: &'static str,
    interval: Duration,
    sink: ReadingSink,
) -> Result<Box<dyn RunningSensor>, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let micros = Arc::new(AtomicU64::new(interval.as_micros() as u64));
    let (thread_stop, thread_micros) = (Arc::clone(&stop), Arc::clone(&micros));
    let thread = thread::Builder::new()
        .name(format!("dsa-sensor-{channel}"))
        .spawn(move || {
            let mut last = None;
            while !thread_stop.load(Ordering::Relaxed) {
                if let Some(reading) = read_iio(kind, &dir, channel) {
                    if !(on_change(kind) && last == Some(reading)) {
                        last = Some(reading);
                        sink(reading);
                    }
                }
                let wait = Duration::from_micros(thread_micros.load(Ordering::Relaxed));
                thread::sleep(wait.max(Duration::from_millis(5)));
            }
        })
        .map_err(|e| format!("cannot start the sensor's thread: {e}"))?;
    Ok(Box::new(Sampled {
        stop,
        micros,
        thread: Some(thread),
    }))
}

/// A sensor read from sysfs at the app's rate.
struct Sampled {
    stop: Arc<AtomicBool>,
    micros: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl RunningSensor for Sampled {
    fn set_interval(&mut self, interval: Duration) -> Result<(), String> {
        self.micros
            .store(interval.as_micros() as u64, Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for Sampled {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Hands on the readings of the samples in `bytes`, whole samples of `layout`; an on-change
/// sensor's only when one differs from `last`, which it updates.
pub fn hand_on_samples(
    kind: SensorKind,
    layout: &crate::iio_scan::Layout,
    calibration: &Calibration,
    bytes: &[u8],
    last: &mut Option<HostReading>,
    sink: &dyn Fn(HostReading),
) {
    for sample in bytes.chunks_exact(layout.sample_bytes.max(1)) {
        let Some(reading) = buffered_reading(kind, layout, sample, calibration) else {
            continue;
        };
        if on_change(kind) && *last == Some(reading) {
            continue;
        }
        *last = Some(reading);
        sink(reading);
    }
}

/// Follows an IIO sensor through the buffer the service lent: a thread sleeps in `poll` on the
/// device node and an event descriptor that ends it, with no time limit, and turns each sample
/// the device pushes into a reading. Stopping wakes the thread, and closing the connection has
/// the service turn the buffer off.
fn start_buffered(
    kind: SensorKind,
    dir: &Path,
    lent: iio_buffer::LentBuffer,
    sink: ReadingSink,
) -> Result<Box<dyn RunningSensor>, String> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let elements = crate::iio_scan::scan_elements(dir, scan_channels(kind))
        .ok_or_else(|| format!("cannot read the scan elements of {}", dir.display()))?;
    let layout = crate::iio_scan::layout(elements);
    let calibration = calibration(kind, dir);
    // SAFETY: eventfd returns a new descriptor or -1.
    let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
    if raw < 0 {
        return Err(format!(
            "cannot make the sensor's stop event: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `raw` is a descriptor this process just made and nothing else owns.
    let stop = unsafe { OwnedFd::from_raw_fd(raw) };
    let thread_stop = stop
        .try_clone()
        .map_err(|e| format!("cannot share the sensor's stop event: {e}"))?;
    let node = lent.node;
    let thread = thread::Builder::new()
        .name(format!("dsa-sensor-{}", channel(kind)))
        .spawn(move || {
            let mut buffer = vec![0u8; layout.sample_bytes.max(1) * 32];
            let mut last = None;
            'wait: loop {
                let mut fds = [
                    libc::pollfd {
                        fd: node.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: thread_stop.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: two valid pollfds; no time limit, so it sleeps until one is ready.
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if ready < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if fds[1].revents != 0 || fds[0].revents & libc::POLLIN == 0 {
                    // Stopped, or the device went away.
                    break;
                }
                loop {
                    // SAFETY: reads into a buffer of the length given.
                    let read = unsafe {
                        libc::read(node.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len())
                    };
                    if read == 0 {
                        // Ready yet nothing to read: the node would only wake the thread
                        // again for nothing, so it is left.
                        break 'wait;
                    }
                    if read < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
                        {
                            break;
                        }
                        break 'wait;
                    }
                    hand_on_samples(
                        kind,
                        &layout,
                        &calibration,
                        &buffer[..read as usize],
                        &mut last,
                        &*sink,
                    );
                }
            }
        })
        .map_err(|e| format!("cannot start the sensor's thread: {e}"))?;
    Ok(Box::new(Buffered {
        stop,
        thread: Some(thread),
        connection: lent.connection,
    }))
}

/// A sensor followed through its lent buffer.
struct Buffered {
    stop: std::os::fd::OwnedFd,
    thread: Option<JoinHandle<()>>,
    connection: dsa_host_unix::fd_frames::FdConnection,
}

impl RunningSensor for Buffered {
    /// The device's sampling frequency, which the service writes.
    fn set_interval(&mut self, interval: Duration) -> Result<(), String> {
        iio_buffer::set_rate(&mut self.connection, interval)
    }
}

impl Drop for Buffered {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        let one = 1u64.to_ne_bytes();
        // SAFETY: writes eight bytes to the event descriptor this sensor owns.
        unsafe {
            libc::write(self.stop.as_raw_fd(), one.as_ptr().cast(), one.len());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // The service sees the connection end and turns the buffer off.
        dsa_transport::Connection::close(&mut self.connection);
    }
}

/// What a `PropertiesChanged` signal of iio-sensor-proxy says of a sensor it lends.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ProxyReading {
    /// The new reading, carried by the signal.
    Now(HostReading),
    /// It changed, but the signal does not carry all of it: it is read.
    Read,
    /// Nothing to hand on: the signal is about something else, or the new value says nothing
    /// (an orientation not known yet, a light level not in lux).
    Nothing,
}

/// The proxy's property a kind reads, and its claim and release methods.
fn proxy_sensor(kind: SensorKind) -> Option<(&'static str, &'static str, &'static str)> {
    match kind {
        SensorKind::Light => Some(("LightLevel", "ClaimLight", "ReleaseLight")),
        SensorKind::Accelerometer => Some((
            "AccelerometerOrientation",
            "ClaimAccelerometer",
            "ReleaseAccelerometer",
        )),
        SensorKind::Proximity => Some(("ProximityNear", "ClaimProximity", "ReleaseProximity")),
        _ => None,
    }
}

/// What the `PropertiesChanged` signal of `interface`, with its `changed` and `invalidated`
/// properties, says of the proxy's sensor for `kind`. The proxy sends the light level with
/// its unit, and only "lux" is a reading.
pub fn proxy_reading_change(
    kind: SensorKind,
    interface: &str,
    changed: &mut HashMap<String, OwnedValue>,
    invalidated: &[String],
) -> ProxyReading {
    let Some((property, _, _)) = proxy_sensor(kind) else {
        return ProxyReading::Nothing;
    };
    if interface != PROXY {
        return ProxyReading::Nothing;
    }
    if let Some(value) = changed.remove(property) {
        return match kind {
            SensorKind::Light => {
                let Ok(level) = f64::try_from(value) else {
                    return ProxyReading::Read;
                };
                match changed.remove("LightLevelUnit").map(String::try_from) {
                    Some(Ok(unit)) if unit == "lux" => {
                        ProxyReading::Now(HostReading::Illuminance { lux: level })
                    }
                    Some(Ok(_)) => ProxyReading::Nothing,
                    _ => ProxyReading::Read,
                }
            }
            SensorKind::Accelerometer => String::try_from(value)
                .ok()
                .and_then(|orientation| gravity_for(&orientation))
                .map_or(ProxyReading::Nothing, ProxyReading::Now),
            SensorKind::Proximity => bool::try_from(value).map_or(ProxyReading::Read, |near| {
                ProxyReading::Now(proximity_for_near(near))
            }),
            _ => ProxyReading::Nothing,
        };
    }
    if invalidated.iter().any(|name| name == property) {
        return ProxyReading::Read;
    }
    ProxyReading::Nothing
}

/// Near or far, as Android's proximity sensor reports it: 0 cm when near, its far reading
/// when not.
pub fn proximity_for_near(near: bool) -> HostReading {
    HostReading::Proximity {
        cm: proximity_cm(near, None, PROXIMITY_FAR_CM),
    }
}

/// Starts a sensor through iio-sensor-proxy: a connection of its own claims it, hands on its
/// value now, then each change the proxy signals, on a thread that waits on the bus and does
/// nothing in between. The proxy reports at no rate a client sets and signals only a value
/// that changed, so an accelerometer from the proxy (its orientation, as gravity) is handed on
/// when the device turns. Stopping releases the claim and closes the connection, which ends
/// the wait.
fn start_proxy_sensor(
    kind: SensorKind,
    sink: ReadingSink,
) -> Result<Box<dyn RunningSensor>, String> {
    let (_, claim, release) =
        proxy_sensor(kind).ok_or_else(|| format!("iio-sensor-proxy has no {}", kind.name()))?;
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
        .call::<_, _, ()>(claim, &())
        .map_err(|e| format!("iio-sensor-proxy did not lend the {}: {e}", kind.name()))?;
    if let Some(reading) = read_proxy(kind, &sensor_proxy) {
        sink(reading);
    }
    let reader = sensor_proxy.clone();
    let thread = thread::Builder::new()
        .name(format!("dsa-sensor-proxy-{}", channel(kind)))
        .spawn(move || {
            for message in changes {
                type Change = (String, HashMap<String, OwnedValue>, Vec<String>);
                let Ok((interface, mut changed, invalidated)) =
                    message.body().deserialize::<Change>()
                else {
                    continue;
                };
                let reading =
                    match proxy_reading_change(kind, &interface, &mut changed, &invalidated) {
                        ProxyReading::Now(reading) => Some(reading),
                        ProxyReading::Read => read_proxy(kind, &reader),
                        ProxyReading::Nothing => None,
                    };
                if let Some(reading) = reading {
                    sink(reading);
                }
            }
        })
        .map_err(|e| format!("cannot start the sensor's thread: {e}"))?;
    Ok(Box::new(ProxySensor {
        sensor_proxy,
        release,
        connection: Some(connection),
        thread: Some(thread),
    }))
}

/// A sensor while iio-sensor-proxy lends it.
struct ProxySensor {
    sensor_proxy: zbus::blocking::Proxy<'static>,
    release: &'static str,
    connection: Option<Connection>,
    thread: Option<JoinHandle<()>>,
}

impl RunningSensor for ProxySensor {
    /// The proxy reports on change, at no rate a client sets.
    fn set_interval(&mut self, _interval: Duration) -> Result<(), String> {
        Ok(())
    }
}

impl Drop for ProxySensor {
    fn drop(&mut self) {
        let _ = self.sensor_proxy.call::<_, _, ()>(self.release, &());
        if let Some(connection) = self.connection.take() {
            let _ = connection.close();
        }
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

    fn named<T: Into<zbus::zvariant::Value<'static>>>(
        pairs: Vec<(&str, T)>,
    ) -> HashMap<String, OwnedValue> {
        pairs
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.into().try_to_owned().unwrap()))
            .collect()
    }

    #[test]
    fn fr26_the_proxys_proximity_reads_near_and_far_in_centimetres() {
        let near = |value: bool| named(vec![("ProximityNear", value)]);
        let change = |interface: &str, changed: &mut HashMap<String, OwnedValue>, gone: &[&str]| {
            let gone: Vec<String> = gone.iter().map(|g| g.to_string()).collect();
            proxy_reading_change(SensorKind::Proximity, interface, changed, &gone)
        };
        assert_eq!(
            change(PROXY, &mut near(true), &[]),
            ProxyReading::Now(HostReading::Proximity { cm: 0.0 })
        );
        assert_eq!(
            change(PROXY, &mut HashMap::new(), &["ProximityNear"]),
            ProxyReading::Read
        );
        assert_eq!(
            change(PROXY, &mut HashMap::new(), &["LightLevel"]),
            ProxyReading::Nothing
        );
        assert_eq!(
            change("org.example", &mut near(true), &[]),
            ProxyReading::Nothing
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
    fn nfr3_the_proxys_light_comes_from_its_change_signal_in_lux() {
        // The proxy signals the level with its unit, only when the level changes.
        let mut lux = named(vec![
            ("LightLevel", zbus::zvariant::Value::from(320.0f64)),
            ("LightLevelUnit", zbus::zvariant::Value::from("lux")),
        ]);
        assert_eq!(
            proxy_reading_change(SensorKind::Light, PROXY, &mut lux, &[]),
            ProxyReading::Now(HostReading::Illuminance { lux: 320.0 })
        );
        // A level in the vendor's percent is no reading in lux.
        let mut vendor = named(vec![
            ("LightLevel", zbus::zvariant::Value::from(40.0f64)),
            ("LightLevelUnit", zbus::zvariant::Value::from("vendor")),
        ]);
        assert_eq!(
            proxy_reading_change(SensorKind::Light, PROXY, &mut vendor, &[]),
            ProxyReading::Nothing
        );
        // A level without its unit is read whole.
        let mut level = named(vec![("LightLevel", 5.0f64)]);
        assert_eq!(
            proxy_reading_change(SensorKind::Light, PROXY, &mut level, &[]),
            ProxyReading::Read
        );
        // The orientation changing says nothing of the light.
        let mut turned = named(vec![("AccelerometerOrientation", "left-up")]);
        assert_eq!(
            proxy_reading_change(SensorKind::Light, PROXY, &mut turned, &[]),
            ProxyReading::Nothing
        );
    }

    #[test]
    fn nfr3_the_proxys_accelerometer_comes_from_its_change_signal() {
        let mut turned = named(vec![("AccelerometerOrientation", "left-up")]);
        assert_eq!(
            proxy_reading_change(SensorKind::Accelerometer, PROXY, &mut turned, &[]),
            ProxyReading::Now(HostReading::Acceleration {
                x: 1.0,
                y: 0.0,
                z: 0.0
            })
        );
        let mut unknown = named(vec![("AccelerometerOrientation", "undefined")]);
        assert_eq!(
            proxy_reading_change(SensorKind::Accelerometer, PROXY, &mut unknown, &[]),
            ProxyReading::Nothing
        );
        // A kind the proxy does not lend.
        assert_eq!(
            proxy_reading_change(SensorKind::HingeAngle, PROXY, &mut turned, &[]),
            ProxyReading::Nothing
        );
    }

    /// A HID hinge sensor's folder: one angle channel in a 32-bit word and its timestamp, with
    /// the hub's scale from degrees to radians.
    fn buffered_hinge(tag: &str) -> PathBuf {
        // The tag gives each test a folder of its own.
        let dir = fake_device(&[
            (tag, ""),
            ("name", "hinge\n"),
            ("in_angl0_raw", "90\n"),
            ("in_angl_scale", "0.017453293\n"),
        ]);
        fs::create_dir_all(dir.join("scan_elements")).unwrap();
        for (file, text) in [
            ("in_angl0_en", "0\n"),
            ("in_angl0_index", "0\n"),
            ("in_angl0_type", "le:s32/32>>0\n"),
            ("in_timestamp_en", "0\n"),
            ("in_timestamp_index", "3\n"),
            ("in_timestamp_type", "le:s64/64>>0\n"),
        ] {
            fs::write(dir.join("scan_elements").join(file), text).unwrap();
        }
        dir
    }

    #[test]
    fn fr26_a_buffered_hinge_reads_in_degrees() {
        let dir = buffered_hinge("degrees");
        assert!(buffered(SensorKind::HingeAngle, &dir));
        assert!(!buffered(SensorKind::MagneticField, &dir));
        let elements =
            crate::iio_scan::scan_elements(&dir, scan_channels(SensorKind::HingeAngle)).unwrap();
        let layout = crate::iio_scan::layout(elements);
        assert_eq!(layout.sample_bytes, 4);
        let calibration = calibration(SensorKind::HingeAngle, &dir);
        let Some(HostReading::HingeAngle { degrees }) = buffered_reading(
            SensorKind::HingeAngle,
            &layout,
            &135i32.to_le_bytes(),
            &calibration,
        ) else {
            panic!("no hinge angle");
        };
        assert!((degrees - 135.0).abs() < 0.001, "{degrees}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn nfr3_a_buffered_on_change_sensor_hands_on_only_what_changed() {
        let dir = buffered_hinge("only-changes");
        let layout =
            crate::iio_scan::layout(crate::iio_scan::scan_elements(&dir, &["in_angl0"]).unwrap());
        let calibration = calibration(SensorKind::HingeAngle, &dir);
        let mut bytes = Vec::new();
        for angle in [90i32, 90, 91, 91, 90] {
            bytes.extend_from_slice(&angle.to_le_bytes());
        }
        let handed = std::sync::Mutex::new(Vec::new());
        let mut last = None;
        hand_on_samples(
            SensorKind::HingeAngle,
            &layout,
            &calibration,
            &bytes,
            &mut last,
            &|reading| handed.lock().unwrap().push(reading),
        );
        let degrees: Vec<i64> = handed
            .lock()
            .unwrap()
            .iter()
            .map(|r| match r {
                HostReading::HingeAngle { degrees } => degrees.round() as i64,
                other => panic!("not a hinge angle: {other:?}"),
            })
            .collect();
        assert_eq!(degrees, vec![90, 91, 90]);
        // A continuous sensor hands on every sample the device pushed.
        assert!(!on_change(SensorKind::MagneticField));
        assert!(on_change(SensorKind::Light));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fr26_a_buffered_magnetometer_reads_in_microtesla_on_the_screens_axes() {
        let dir = fake_device(&[
            ("in_magn_x_raw", "0\n"),
            ("in_magn_y_raw", "0\n"),
            ("in_magn_z_raw", "0\n"),
            ("in_magn_scale", "0.001\n"),
            ("in_magn_mount_matrix", "0, 1, 0; 1, 0, 0; 0, 0, 1\n"),
        ]);
        let element = |name: &str, index: u32| crate::iio_scan::ScanElement {
            name: name.into(),
            index,
            kind: crate::iio_scan::parse_scan_type("le:s32/32>>0").unwrap(),
        };
        let layout = crate::iio_scan::layout(vec![
            element("in_magn_x", 0),
            element("in_magn_y", 1),
            element("in_magn_z", 2),
        ]);
        let mut sample = Vec::new();
        for raw in [100i32, -200, -400] {
            sample.extend_from_slice(&raw.to_le_bytes());
        }
        let calibration = calibration(SensorKind::MagneticField, &dir);
        let Some(HostReading::MagneticField { x, y, z, .. }) =
            buffered_reading(SensorKind::MagneticField, &layout, &sample, &calibration)
        else {
            panic!("no magnetic field");
        };
        // The same reading as through sysfs: 0.1 gauss is 10 microtesla, x and y swapped.
        assert!((x + 20.0).abs() < 1e-6, "{x}");
        assert!((y - 10.0).abs() < 1e-6, "{y}");
        assert!((z + 40.0).abs() < 1e-6, "{z}");
        let _ = fs::remove_dir_all(dir);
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
