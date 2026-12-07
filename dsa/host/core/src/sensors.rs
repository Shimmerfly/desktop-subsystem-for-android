//! The host's motion, light and environment sensors, read by the guest's sensors HAL.
//!
//! The guest's sensors HAL (`android.hardware.sensors`) opens one connection to the sensor
//! port. The host answers its Hello (a Hello of [`Role::GuestSensors`], which needs no
//! secret) with the sensors this computer has ([`SensorList`]): its accelerometer,
//! gyroscope, orientation, light, magnetic field, pressure, proximity and hinge angle
//! sensors, each only when it is there and the user lets DSA read it. A sensor runs only
//! while the HAL has it on (`SensorActivate`), which is while an app in the guest listens to
//! it, and every sensor stops when the connection ends. Readings go out as they arrive, so
//! nothing runs or wakes for a sensor that is off or that gives nothing.
//!
//! Readings are converted here to Android's units and axes, so the guest passes them on as
//! they come: gravity in g becomes m/s^2 and its sign turns (a host reports which way gravity
//! pulls, Android the acceleration that holds the device up), degrees per second become
//! radians per second, and the orientation is a unit quaternion whose real part is never
//! negative. The magnetic field stays in microtesla and carries the sensor's calibration,
//! pressure stays in hectopascals, a proximity sensor's near or far becomes centimetres
//! ([`proximity_cm`]) and the hinge angle stays in degrees.
//!
//! With a magnetometer, Android's own sensor service fuses it with the accelerometer into
//! the geomagnetic rotation vector, and with the gyroscope too into the rotation vector when
//! the host lends none of its own, so the orientation apps read points north. A host's own
//! orientation sensor fuses the host's magnetometer on the host, so it points north as well.
//!
//! The axes are the screen's as the user sees it now, not the device's own ([`to_screen`]).
//! The host turns each app window with its desktop when the user turns a convertible, and the
//! guest's display never turns, so an app's x axis has to be the screen's right however the
//! device is held: a game steered by tilting turns the way the picture does. The platform
//! says how the screen is turned through a [`ScreenOrientationCell`]
//! ([`HostSensors::follow_screen`]): once when the sensor port starts, and again when its
//! display system announces a change. Each reading is turned by the orientation the cell holds
//! as the reading arrives, so the first reading after a turn is on the new axes, and nothing
//! asks the display system while readings flow.
//!
//! Any guest process can reach the port, so every message is checked and nothing the peer
//! sends can take the host down: a bad message ends that connection only.
//!
//! Nothing here names a host operating system API. The platform reads its sensors through
//! [`HostSensors`].

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{
    Envelope, Role, SensorDescription, SensorList, SensorReading, SensorReadings,
};
use dsa_protocol::handshake::{host_accept_open, local_hello};
use dsa_protocol::{decode, encode};
use dsa_transport::{Connection, FrameSender, Listener, Stop, TransportError};

/// The vsock port the guest's sensors HAL connects to.
pub const SENSOR_PORT: u32 = 5580;

/// How long the host waits for the guest's Hello.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// The most connections served at once. The guest has one sensors HAL; a second covers the
/// moment a restarted HAL connects before the old connection is seen to close.
pub const MAX_CONNECTIONS: usize = 2;

/// The shortest time between readings the host asks a sensor for. Android asks for 200 Hz at
/// most.
pub const MIN_INTERVAL: Duration = Duration::from_millis(5);

/// The longest time between readings the host asks a sensor for. A slower sensor is of no
/// use to an app.
pub const MAX_INTERVAL: Duration = Duration::from_secs(1);

/// The most readings kept waiting to be sent. A guest that does not read cannot make the
/// host keep more: later readings are dropped until it does.
pub const MAX_QUEUED: usize = 512;

/// Standard gravity, in m/s^2.
pub const STANDARD_GRAVITY: f64 = 9.80665;

/// A sensor the host shows to the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SensorKind {
    Accelerometer,
    Gyroscope,
    RotationVector,
    Light,
    /// The magnetometer, which lets Android's orientation know where north is.
    MagneticField,
    /// The barometer.
    Pressure,
    Proximity,
    /// The angle between a foldable's or a convertible's two halves.
    HingeAngle,
}

impl SensorKind {
    /// Every kind, in the order the guest lists them.
    pub const ALL: [SensorKind; 8] = [
        SensorKind::Accelerometer,
        SensorKind::Gyroscope,
        SensorKind::RotationVector,
        SensorKind::Light,
        SensorKind::MagneticField,
        SensorKind::Pressure,
        SensorKind::Proximity,
        SensorKind::HingeAngle,
    ];

    /// The kind a control message names, if it is one.
    pub fn from_control(kind: i32) -> Option<SensorKind> {
        use dsa_protocol::control::SensorKind as Control;
        match Control::try_from(kind) {
            Ok(Control::Accelerometer) => Some(SensorKind::Accelerometer),
            Ok(Control::Gyroscope) => Some(SensorKind::Gyroscope),
            Ok(Control::RotationVector) => Some(SensorKind::RotationVector),
            Ok(Control::Light) => Some(SensorKind::Light),
            Ok(Control::MagneticField) => Some(SensorKind::MagneticField),
            Ok(Control::Pressure) => Some(SensorKind::Pressure),
            Ok(Control::Proximity) => Some(SensorKind::Proximity),
            Ok(Control::HingeAngle) => Some(SensorKind::HingeAngle),
            _ => None,
        }
    }

    pub fn to_control(self) -> dsa_protocol::control::SensorKind {
        use dsa_protocol::control::SensorKind as Control;
        match self {
            SensorKind::Accelerometer => Control::Accelerometer,
            SensorKind::Gyroscope => Control::Gyroscope,
            SensorKind::RotationVector => Control::RotationVector,
            SensorKind::Light => Control::Light,
            SensorKind::MagneticField => Control::MagneticField,
            SensorKind::Pressure => Control::Pressure,
            SensorKind::Proximity => Control::Proximity,
            SensorKind::HingeAngle => Control::HingeAngle,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SensorKind::Accelerometer => "accelerometer",
            SensorKind::Gyroscope => "gyroscope",
            SensorKind::RotationVector => "orientation sensor",
            SensorKind::Light => "light sensor",
            SensorKind::MagneticField => "magnetometer",
            SensorKind::Pressure => "barometer",
            SensorKind::Proximity => "proximity sensor",
            SensorKind::HingeAngle => "hinge angle sensor",
        }
    }

    /// The largest value the guest is told to expect, in Android's units, when the platform
    /// does not say its sensor's range: 4 g, 2000 degrees per second, a unit quaternion, full
    /// sunlight, 2000 microtesla (more than twice what Android asks a magnetometer to cover),
    /// 1100 hectopascals (above the highest sea-level pressure recorded), 5 centimetres (the
    /// far reading of a proximity sensor that only knows near or far) and a full turn of a
    /// hinge. These cover the sensors PCs carry.
    pub fn max_range(self) -> f32 {
        match self {
            SensorKind::Accelerometer => (4.0 * STANDARD_GRAVITY) as f32,
            SensorKind::Gyroscope => 2000f64.to_radians() as f32,
            SensorKind::RotationVector => 1.0,
            SensorKind::Light => 100_000.0,
            SensorKind::MagneticField => 2000.0,
            SensorKind::Pressure => 1100.0,
            SensorKind::Proximity => PROXIMITY_FAR_CM,
            SensorKind::HingeAngle => 360.0,
        }
    }

    /// The smallest step the guest is told to expect, in Android's units.
    pub fn resolution(self) -> f32 {
        match self {
            SensorKind::Accelerometer => (0.001 * STANDARD_GRAVITY) as f32,
            SensorKind::Gyroscope => 0.1f64.to_radians() as f32,
            SensorKind::RotationVector => 0.0001,
            SensorKind::Light => 1.0,
            SensorKind::MagneticField => 0.1,
            SensorKind::Pressure => 0.01,
            SensorKind::Proximity => 0.1,
            SensorKind::HingeAngle => 1.0,
        }
    }
}

/// The far reading, in centimetres, of a proximity sensor that does not say how far it sees.
pub const PROXIMITY_FAR_CM: f32 = 5.0;

/// The distance a proximity sensor reports to Android, in centimetres, from what a host says:
/// whether something is near and, when the sensor measures it, how far in millimetres.
/// Android reads a distance below the sensor's range as near and its range as far, so nothing
/// near reads `max_range_cm`, and something near reads its distance, or 0 when the sensor does
/// not measure one or measures one at or past its own range.
pub fn proximity_cm(detected: bool, distance_mm: Option<u32>, max_range_cm: f32) -> f64 {
    let far = f64::from(max_range_cm);
    if !detected {
        return far;
    }
    match distance_mm.map(|mm| f64::from(mm) / 10.0) {
        Some(cm) if cm < far => cm,
        _ => 0.0,
    }
}

/// How well a magnetometer is calibrated, as Android's sensor status names it. Android's
/// compass apps ask the user to calibrate when it is low or unreliable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagneticAccuracy {
    Unreliable,
    Low,
    Medium,
    High,
}

impl MagneticAccuracy {
    /// Android's number for it (`SensorManager.SENSOR_STATUS_ACCURACY_*`).
    pub fn to_android(self) -> f32 {
        match self {
            MagneticAccuracy::Unreliable => 0.0,
            MagneticAccuracy::Low => 1.0,
            MagneticAccuracy::Medium => 2.0,
            MagneticAccuracy::High => 3.0,
        }
    }
}

/// One sensor this computer has.
#[derive(Debug, Clone, PartialEq)]
pub struct HostSensorInfo {
    pub kind: SensorKind,
    /// What the guest's sensor list calls it.
    pub name: String,
    pub vendor: String,
    /// The shortest time between readings the sensor gives.
    pub min_interval: Duration,
    /// The largest value the sensor gives, in Android's units, when the platform knows it;
    /// otherwise the kind's ([`SensorKind::max_range`]). A proximity sensor's far reading is
    /// this.
    pub max_range: Option<f32>,
}

impl HostSensorInfo {
    /// The range the guest is told.
    pub fn range(&self) -> f32 {
        self.max_range
            .filter(|range| range.is_finite() && *range > 0.0)
            .unwrap_or_else(|| self.kind.max_range())
    }
}

/// One reading, in the host's own units and on the device's own axes: x to the right of the
/// screen and y up it as the device stands in its natural position, z out of the screen
/// toward the user. [`to_screen`] turns them to the screen as the user holds it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HostReading {
    /// Gravity and acceleration in g, as a host reports them: a device lying face up reads
    /// z = -1.
    Acceleration { x: f64, y: f64, z: f64 },
    /// Rate of rotation in degrees per second, counter-clockwise about each axis positive.
    AngularVelocity { x: f64, y: f64, z: f64 },
    /// Orientation as a quaternion.
    Orientation { w: f64, x: f64, y: f64, z: f64 },
    /// Illuminance in lux.
    Illuminance { lux: f64 },
    /// The magnetic field in microtesla, on the same axes as the acceleration, and how well
    /// the sensor is calibrated.
    MagneticField {
        x: f64,
        y: f64,
        z: f64,
        accuracy: MagneticAccuracy,
    },
    /// Air pressure in hectopascals.
    Pressure { hpa: f64 },
    /// The distance to the nearest object in centimetres, as [`proximity_cm`] gives it.
    Proximity { cm: f64 },
    /// The hinge angle in degrees.
    HingeAngle { degrees: f64 },
}

impl HostReading {
    pub fn kind(&self) -> SensorKind {
        match self {
            HostReading::Acceleration { .. } => SensorKind::Accelerometer,
            HostReading::AngularVelocity { .. } => SensorKind::Gyroscope,
            HostReading::Orientation { .. } => SensorKind::RotationVector,
            HostReading::Illuminance { .. } => SensorKind::Light,
            HostReading::MagneticField { .. } => SensorKind::MagneticField,
            HostReading::Pressure { .. } => SensorKind::Pressure,
            HostReading::Proximity { .. } => SensorKind::Proximity,
            HostReading::HingeAngle { .. } => SensorKind::HingeAngle,
        }
    }

    /// The reading in Android's units and on its axes, in the order Android's sensor event
    /// gives them. Nothing for a reading that is not a number, which a sensor sometimes
    /// gives as it starts.
    pub fn to_android(self) -> Option<Vec<f32>> {
        let values = match self {
            // Android reports the acceleration that holds the device up: +9.81 on z when it
            // lies face up, where the host reports gravity's pull, -1 g.
            HostReading::Acceleration { x, y, z } => vec![
                (-x * STANDARD_GRAVITY) as f32,
                (-y * STANDARD_GRAVITY) as f32,
                (-z * STANDARD_GRAVITY) as f32,
            ],
            HostReading::AngularVelocity { x, y, z } => vec![
                x.to_radians() as f32,
                y.to_radians() as f32,
                z.to_radians() as f32,
            ],
            HostReading::Orientation { w, x, y, z } => {
                let norm = (w * w + x * x + y * y + z * z).sqrt();
                if !(norm.is_finite() && norm > 0.0) {
                    return None;
                }
                // q and -q are the same rotation; Android's has cos(angle / 2) >= 0.
                let sign = if w < 0.0 { -1.0 } else { 1.0 };
                let scale = sign / norm;
                vec![
                    (x * scale) as f32,
                    (y * scale) as f32,
                    (z * scale) as f32,
                    (w * scale) as f32,
                ]
            }
            HostReading::Illuminance { lux } => vec![lux.max(0.0) as f32],
            // Microtesla on the device's axes, as Android's; then the calibration.
            HostReading::MagneticField { x, y, z, accuracy } => {
                vec![x as f32, y as f32, z as f32, accuracy.to_android()]
            }
            HostReading::Pressure { hpa } => vec![hpa.max(0.0) as f32],
            HostReading::Proximity { cm } => vec![cm.max(0.0) as f32],
            HostReading::HingeAngle { degrees } => vec![degrees.clamp(0.0, 360.0) as f32],
        };
        values.iter().all(|v| v.is_finite()).then_some(values)
    }
}

/// How the screen the sensors are built into is turned now, from the device's natural
/// position: how far the user has turned the device clockwise, as they look at the screen,
/// with the host's picture turned back as far so that it reads upright. A computer whose
/// screen is not turned, or that cannot say, is at [`ScreenOrientation::Deg0`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenOrientation {
    #[default]
    Deg0,
    /// Turned a quarter clockwise: the device's top edge is at the user's right.
    Deg90,
    /// Upside down: the device's top edge is at the bottom.
    Deg180,
    /// Turned a quarter counter-clockwise: the device's top edge is at the user's left.
    Deg270,
}

impl ScreenOrientation {
    /// The orientation `degrees` clockwise, for a whole number of quarter turns; nothing for
    /// another angle.
    pub fn from_degrees(degrees: u32) -> Option<ScreenOrientation> {
        match degrees % 360 {
            0 => Some(ScreenOrientation::Deg0),
            90 => Some(ScreenOrientation::Deg90),
            180 => Some(ScreenOrientation::Deg180),
            270 => Some(ScreenOrientation::Deg270),
            _ => None,
        }
    }

    /// How far the device is turned clockwise, in degrees.
    pub fn degrees(self) -> u32 {
        match self {
            ScreenOrientation::Deg0 => 0,
            ScreenOrientation::Deg90 => 90,
            ScreenOrientation::Deg180 => 180,
            ScreenOrientation::Deg270 => 270,
        }
    }

    fn from_index(index: u8) -> ScreenOrientation {
        match index {
            1 => ScreenOrientation::Deg90,
            2 => ScreenOrientation::Deg180,
            3 => ScreenOrientation::Deg270,
            _ => ScreenOrientation::Deg0,
        }
    }

    fn index(self) -> u8 {
        match self {
            ScreenOrientation::Deg0 => 0,
            ScreenOrientation::Deg90 => 1,
            ScreenOrientation::Deg180 => 2,
            ScreenOrientation::Deg270 => 3,
        }
    }
}

/// How the screen the sensors are built into is turned, as the platform last said. The
/// platform holds one clone and sets it when its display system announces a turn; the sensor
/// port holds the others and turns each reading by what it holds as the reading arrives.
/// Reading it is one atomic load, so nothing is asked of the platform per reading. Clones share
/// one value. A new cell holds [`ScreenOrientation::Deg0`].
#[derive(Debug, Clone, Default)]
pub struct ScreenOrientationCell(Arc<AtomicU8>);

impl ScreenOrientationCell {
    /// A cell holding `screen`.
    pub fn new(screen: ScreenOrientation) -> ScreenOrientationCell {
        ScreenOrientationCell(Arc::new(AtomicU8::new(screen.index())))
    }

    /// Says the screen is turned `screen` now. Every reading that arrives after this returns
    /// is turned by it.
    pub fn set(&self, screen: ScreenOrientation) {
        self.0.store(screen.index(), Ordering::Release);
    }

    /// How the screen is turned now, as the platform last said.
    pub fn get(&self) -> ScreenOrientation {
        ScreenOrientation::from_index(self.0.load(Ordering::Acquire))
    }
}

/// `reading`, taken on the device's own axes, on the axes of the screen as the user sees it
/// when the device is turned `screen`: x to the screen's right, y up it, z out of it. z stays,
/// since turning a screen in its own plane does not move it.
///
/// Turned clockwise by an angle a, the screen's right is the device's x turned by a toward
/// its y, and its up is the device's y turned by a away from its x. A vector (acceleration,
/// angular velocity, magnetic field) is read along those: x' = x cos a + y sin a,
/// y' = y cos a - x sin a. A quarter clockwise makes x' = y and y' = -x, as the device's top
/// edge, its y, is then the screen's right. The orientation's quaternion turns the device's axes into the world's; the
/// screen's are the device's turned by a about z, so the screen's quaternion is the device's
/// times the half-angle quaternion of that turn, (cos a/2, 0, 0, sin a/2), on the right.
/// Illuminance, pressure, proximity and the hinge angle have no axes.
pub fn to_screen(reading: HostReading, screen: ScreenOrientation) -> HostReading {
    // cos a and sin a, exact for the four quarter turns.
    let (cos, sin) = match screen {
        ScreenOrientation::Deg0 => (1.0, 0.0),
        ScreenOrientation::Deg90 => (0.0, 1.0),
        ScreenOrientation::Deg180 => (-1.0, 0.0),
        ScreenOrientation::Deg270 => (0.0, -1.0),
    };
    let turn = |x: f64, y: f64| (x * cos + y * sin, y * cos - x * sin);
    match reading {
        HostReading::Acceleration { x, y, z } => {
            let (x, y) = turn(x, y);
            HostReading::Acceleration { x, y, z }
        }
        HostReading::AngularVelocity { x, y, z } => {
            let (x, y) = turn(x, y);
            HostReading::AngularVelocity { x, y, z }
        }
        HostReading::Orientation { w, x, y, z } => {
            // cos a/2 and sin a/2. The quaternion of 270 degrees is the negative of the one
            // of -90, the same turn.
            let half = std::f64::consts::FRAC_1_SQRT_2;
            let (c, s) = match screen {
                ScreenOrientation::Deg0 => (1.0, 0.0),
                ScreenOrientation::Deg90 => (half, half),
                ScreenOrientation::Deg180 => (0.0, 1.0),
                ScreenOrientation::Deg270 => (-half, half),
            };
            // (w, x, y, z) * (c, 0, 0, s), the Hamilton product.
            HostReading::Orientation {
                w: w * c - z * s,
                x: x * c + y * s,
                y: y * c - x * s,
                z: z * c + w * s,
            }
        }
        HostReading::MagneticField { x, y, z, accuracy } => {
            let (x, y) = turn(x, y);
            HostReading::MagneticField { x, y, z, accuracy }
        }
        // No axes.
        reading @ (HostReading::Illuminance { .. }
        | HostReading::Pressure { .. }
        | HostReading::Proximity { .. }
        | HostReading::HingeAngle { .. }) => reading,
    }
}

/// Where a running sensor hands its readings. It may be called on any thread.
pub type ReadingSink = Arc<dyn Fn(HostReading) + Send + Sync>;

/// A sensor that runs on the host. Dropping it stops the sensor; no reading reaches the sink
/// after the drop returns.
pub trait RunningSensor: Send {
    /// Asks for a reading about every `interval`.
    fn set_interval(&mut self, interval: Duration) -> Result<(), String>;
}

/// The host's sensors.
pub trait HostSensors: Send + Sync {
    /// The sensors this computer has and its user lets DSA read. Asked once for each
    /// connection.
    fn available(&self) -> Vec<HostSensorInfo>;
    /// Starts the sensor of `kind`, with a reading about every `interval`.
    fn start(
        &self,
        kind: SensorKind,
        interval: Duration,
        sink: ReadingSink,
    ) -> Result<Box<dyn RunningSensor>, String>;
    /// Starts telling `screen` how the screen the sensors are built into is turned: once now,
    /// read from the display system, and again each time the display system announces a
    /// change, never by asking on a timer. Called once, when the sensor port starts serving,
    /// before any connection. A host whose screen never turns, or that cannot tell, leaves
    /// the cell at not turned, which is what this default does.
    fn follow_screen(&self, screen: ScreenOrientationCell) {
        let _ = screen;
    }
}

/// Why a connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SensorEnd {
    /// The guest closed it.
    Closed,
    /// It ended on an error; the detail says what.
    Failed(String),
}

/// The sensors running for one connection.
type Running = BTreeMap<SensorKind, Box<dyn RunningSensor>>;

fn send(connection: &mut dyn Connection, body: Body) -> Result<(), TransportError> {
    connection.send(&encode(&Envelope { body: Some(body) }))
}

fn micros(duration: Duration) -> u32 {
    u32::try_from(duration.as_micros()).unwrap_or(u32::MAX)
}

/// The interval the host asks a sensor for when the guest asks for `interval_us`: never
/// shorter than the sensor gives, and within [`MIN_INTERVAL`] and [`MAX_INTERVAL`].
pub fn interval_for(interval_us: u32, sensor: &HostSensorInfo) -> Duration {
    let asked = Duration::from_micros(u64::from(interval_us));
    let shortest = sensor.min_interval;
    asked.max(shortest).clamp(MIN_INTERVAL, MAX_INTERVAL)
}

/// A reading as a sensor gave it, and when, in microseconds since the connection began.
type Taken = (HostReading, u64);

/// What goes from the sensors' threads to the thread that sends readings: a reading, or
/// `None` once the connection is over.
type Queued = Option<Taken>;

/// The sink the sensors of one connection hand their readings to. Each reading is turned to
/// the screen as `screen` holds it when it arrives and queued for the sending thread, which
/// wakes for it. A full queue means the guest is behind, and the reading is dropped.
fn queue_sink(tx: SyncSender<Queued>, screen: ScreenOrientationCell) -> ReadingSink {
    let started = Instant::now();
    Arc::new(move |reading: HostReading| {
        let elapsed = started.elapsed().as_micros();
        let timestamp_us = u64::try_from(elapsed).unwrap_or(u64::MAX);
        let reading = to_screen(reading, screen.get());
        let _ = tx.try_send(Some((reading, timestamp_us)));
    })
}

/// The kinds running now on one connection, a bit each: set by the thread that turns sensors
/// on and off, read by the thread that sends readings, so a reading still queued when its
/// sensor stopped is not sent.
#[derive(Debug, Clone, Default)]
struct Active(Arc<AtomicU32>);

impl Active {
    fn bit(kind: SensorKind) -> u32 {
        1 << (kind as u32)
    }

    fn set(&self, kind: SensorKind, on: bool) {
        if on {
            self.0.fetch_or(Self::bit(kind), Ordering::AcqRel);
        } else {
            self.0.fetch_and(!Self::bit(kind), Ordering::AcqRel);
        }
    }

    fn has(&self, kind: SensorKind) -> bool {
        self.0.load(Ordering::Acquire) & Self::bit(kind) != 0
    }
}

/// Sends one connection's readings as they arrive: it sleeps until a reading is queued, takes
/// every other one queued with it, and sends them in one message. Nothing wakes it while no
/// sensor gives a reading. It returns at `None`, when every sink is gone, or when the guest
/// can no longer be sent to.
fn send_readings(rx: Receiver<Queued>, mut sender: Box<dyn FrameSender>, active: Active) {
    while let Ok(Some(first)) = rx.recv() {
        let mut taken = vec![first];
        let mut over = false;
        while let Ok(queued) = rx.try_recv() {
            match queued {
                Some(more) => taken.push(more),
                None => {
                    over = true;
                    break;
                }
            }
        }
        taken.retain(|(reading, _)| active.has(reading.kind()));
        let readings = for_guest(taken);
        if !readings.is_empty() {
            let body = Body::SensorReadings(SensorReadings { readings });
            if sender
                .send(&encode(&Envelope { body: Some(body) }))
                .is_err()
            {
                return;
            }
        }
        if over {
            return;
        }
    }
}

/// `taken`, already on the screen's axes, in Android's units, without the readings that are
/// not numbers.
fn for_guest(taken: Vec<Taken>) -> Vec<SensorReading> {
    taken
        .into_iter()
        .filter_map(|(reading, timestamp_us)| {
            let values = reading.to_android()?;
            Some(SensorReading {
                kind: reading.kind().to_control() as i32,
                timestamp_us,
                values,
            })
        })
        .collect()
}

/// Runs one connection on the sensor port to its end. Readings are turned to the screen as
/// `screen` holds it when each arrives. `build` names this host in its Hello; `log` takes a
/// line for each sensor that would not start.
pub fn serve_connection(
    mut connection: Box<dyn Connection>,
    sensors: &dyn HostSensors,
    screen: &ScreenOrientationCell,
    build: &str,
    log: &dyn Fn(&str),
) -> SensorEnd {
    let local = local_hello(Role::Host, build);
    let accepted = host_accept_open(
        connection.as_mut(),
        &local,
        Role::GuestSensors,
        OPEN_TIMEOUT,
    );
    if let Err(error) = accepted {
        return SensorEnd::Failed(format!("the handshake failed: {error}"));
    }

    // One sensor of each kind, the first the platform names.
    let mut available: Vec<HostSensorInfo> = Vec::new();
    for sensor in sensors.available() {
        if !available.iter().any(|s| s.kind == sensor.kind) {
            available.push(sensor);
        }
    }
    let list = SensorList {
        sensors: available
            .iter()
            .map(|sensor| SensorDescription {
                kind: sensor.kind.to_control() as i32,
                name: sensor.name.chars().take(128).collect(),
                vendor: sensor.vendor.chars().take(128).collect(),
                max_range: sensor.range(),
                resolution: sensor.kind.resolution(),
                min_interval_us: micros(sensor.min_interval.clamp(MIN_INTERVAL, MAX_INTERVAL)),
            })
            .collect(),
    };
    if let Err(error) = send(connection.as_mut(), Body::SensorList(list)) {
        return SensorEnd::Failed(format!("the sensor list did not go out: {error}"));
    }

    // Readings go out from a thread of their own, as they arrive, while this one waits for
    // the guest's requests: neither wakes for nothing.
    let Some(sender) = connection.try_clone_sender() else {
        return SensorEnd::Failed("the connection cannot send from a second thread".into());
    };
    let (tx, rx) = mpsc::sync_channel::<Queued>(MAX_QUEUED);
    let active = Active::default();
    let sending = {
        let active = active.clone();
        thread::Builder::new()
            .name("dsa-sensors-send".into())
            .spawn(move || send_readings(rx, sender, active))
    };
    let sending = match sending {
        Ok(sending) => sending,
        Err(error) => {
            return SensorEnd::Failed(format!("cannot start the thread that sends: {error}"));
        }
    };
    let sink = queue_sink(tx.clone(), screen.clone());

    let mut running: Running = BTreeMap::new();
    let end = loop {
        let frame = match connection.recv(None) {
            Ok(frame) => frame,
            Err(TransportError::Closed) => break SensorEnd::Closed,
            Err(error) => break SensorEnd::Failed(format!("the connection failed: {error}")),
        };
        let Some(Body::SensorActivate(activate)) = decode(&frame).ok().and_then(|e| e.body) else {
            let why = "the guest sent a message the sensor port does not take";
            break SensorEnd::Failed(why.into());
        };
        let Some(kind) = SensorKind::from_control(activate.kind) else {
            continue;
        };
        let name = kind.name();
        if !activate.enabled {
            active.set(kind, false);
            running.remove(&kind);
            continue;
        }
        let Some(sensor) = available.iter().find(|s| s.kind == kind) else {
            // Not in the list this connection had, so the guest cannot have it.
            continue;
        };
        let interval = interval_for(activate.interval_us, sensor);
        if let Some(current) = running.get_mut(&kind) {
            if let Err(why) = current.set_interval(interval) {
                log(&format!("sensors: the {name} kept its rate: {why}"));
            }
            continue;
        }
        // On before it starts, so its first reading, which some sensors give at once, goes out.
        active.set(kind, true);
        match sensors.start(kind, interval, Arc::clone(&sink)) {
            Ok(started) => {
                running.insert(kind, started);
            }
            Err(why) => {
                active.set(kind, false);
                log(&format!("sensors: the {name} did not start: {why}"));
            }
        }
    };

    // Every sensor stops, and no reading reaches the sink after.
    for kind in SensorKind::ALL {
        active.set(kind, false);
    }
    drop(running);
    drop(sink);
    // A send the guest no longer reads returns, and the sending thread is told the connection
    // is over; it may have ended already, and then the message has nowhere to go.
    connection.close();
    let _ = tx.send(None);
    drop(tx);
    let _ = sending.join();
    end
}

/// Accepts connections on `listener` until `stop` is set, and runs each on a thread of its
/// own, at most [`MAX_CONNECTIONS`] at once. The platform is asked once, first, to follow the
/// screen's orientation ([`HostSensors::follow_screen`]); every connection shares what it
/// says. `log` takes a line for each connection that ends on an error. A listener that fails
/// sleeps until it can accept again ([`crate::accept_wait::accept_until_stopped`]): for the
/// guest's VM, until the VM changes; otherwise until one of its connections ends.
pub fn serve(
    mut listener: Box<dyn Listener>,
    sensors: Arc<dyn HostSensors>,
    build: String,
    stop: Stop,
    log: Arc<dyn Fn(&str) + Send + Sync>,
) {
    let screen = ScreenOrientationCell::default();
    sensors.follow_screen(screen.clone());
    let running = Arc::new(AtomicUsize::new(0));
    let ended = crate::accept_wait::accept_until_stopped(
        &mut *listener,
        &stop,
        |error| {
            log(&format!(
                "sensors: the sensor port took no connection: {error}"
            ))
        },
        |mut connection, hold| {
            if running.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                log(&format!(
                    "sensors: refused a connection; {MAX_CONNECTIONS} are already open"
                ));
                connection.close();
                return;
            }
            running.fetch_add(1, Ordering::SeqCst);
            let (sensors, screen, build, counter, log) = (
                Arc::clone(&sensors),
                screen.clone(),
                build.clone(),
                Arc::clone(&running),
                Arc::clone(&log),
            );
            let spawned = thread::Builder::new()
                .name("dsa-sensors".into())
                .spawn(move || {
                    let _hold = hold;
                    let report = |line: &str| log(line);
                    let end =
                        serve_connection(connection, sensors.as_ref(), &screen, &build, &report);
                    if let SensorEnd::Failed(why) = end {
                        log(&format!("sensors: a connection ended: {why}"));
                    }
                    counter.fetch_sub(1, Ordering::SeqCst);
                });
            if spawned.is_err() {
                running.fetch_sub(1, Ordering::SeqCst);
            }
        },
    );
    if let Err(error) = ended {
        log(&format!(
            "sensors: the sensor port takes no more connections: none is open whose end could \
             give back what it lacks ({error})"
        ));
    }
}
