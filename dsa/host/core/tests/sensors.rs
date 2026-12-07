//! The sensor port: the handshake, the sensor list, sensors that run only while the guest
//! has them on, and readings in Android's units on the axes of the screen as the user holds
//! it, with fake sensors standing in for the platform's.

use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, PI};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::queue::Bell;
use dsa_host_core::sensors::{
    interval_for, proximity_cm, serve, serve_connection, to_screen, HostReading, HostSensorInfo,
    HostSensors, MagneticAccuracy, ReadingSink, RunningSensor, ScreenOrientation,
    ScreenOrientationCell, SensorEnd, SensorKind, MAX_INTERVAL, MIN_INTERVAL, PROXIMITY_FAR_CM,
    STANDARD_GRAVITY,
};
use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{
    Envelope, Role, SensorActivate, SensorDescription, SensorKind as ControlKind, SensorReading,
};
use dsa_protocol::handshake::local_hello;
use dsa_protocol::{decode, encode};
use dsa_transport::memory;
use dsa_transport::{Connection, Connector, Listener, Stop};

const WAIT: Duration = Duration::from_secs(5);

type Log = Arc<Mutex<Vec<String>>>;
type Sinks = Arc<Mutex<Vec<(SensorKind, ReadingSink)>>>;

/// Rung after the fake sensors log a line or hand out a sink. Shared by the tests of this
/// file, which only makes a wait look once more than it needs to.
fn changed() -> &'static Bell {
    static CHANGED: std::sync::OnceLock<Bell> = std::sync::OnceLock::new();
    CHANGED.get_or_init(Bell::new)
}

/// What the fake platform did when asked to follow the screen: how many times it read the
/// display system, and the cell it tells of turns.
#[derive(Default)]
struct Followed {
    reads: AtomicUsize,
    cell: Mutex<Option<ScreenOrientationCell>>,
}

impl Followed {
    /// The fake display system announces a turn: the platform reads it once and tells the
    /// cell, as a platform does on its display system's event.
    fn turn_to(&self, screen: ScreenOrientation) {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let cell = self.cell.lock().unwrap();
        cell.as_ref()
            .expect("the port follows the screen")
            .set(screen);
    }
}

/// A sensor that says when it changes rate and when it stops.
struct FakeRunning {
    kind: SensorKind,
    log: Log,
}

impl RunningSensor for FakeRunning {
    fn set_interval(&mut self, interval: Duration) -> Result<(), String> {
        let line = format!("rate {} {}ms", self.kind.name(), interval.as_millis());
        self.log.lock().unwrap().push(line);
        changed().ring();
        Ok(())
    }
}

impl Drop for FakeRunning {
    fn drop(&mut self) {
        let line = format!("stop {}", self.kind.name());
        self.log.lock().unwrap().push(line);
        changed().ring();
    }
}

/// The sensors of a computer that has `present`, whose screen is turned `initial` when the
/// port starts following it. Its light sensor fails to start when `broken_light` is set, as one
/// the user turned off after the list was made does.
struct FakeSensors {
    present: Vec<HostSensorInfo>,
    broken_light: bool,
    log: Log,
    sinks: Sinks,
    initial: ScreenOrientation,
    follows: Arc<AtomicUsize>,
    followed: Arc<Followed>,
}

impl HostSensors for FakeSensors {
    fn available(&self) -> Vec<HostSensorInfo> {
        self.present.clone()
    }

    fn start(
        &self,
        kind: SensorKind,
        interval: Duration,
        sink: ReadingSink,
    ) -> Result<Box<dyn RunningSensor>, String> {
        if kind == SensorKind::Light && self.broken_light {
            return Err("access denied".into());
        }
        let line = format!("start {} {}ms", kind.name(), interval.as_millis());
        self.log.lock().unwrap().push(line);
        self.sinks.lock().unwrap().push((kind, sink));
        changed().ring();
        Ok(Box::new(FakeRunning {
            kind,
            log: Arc::clone(&self.log),
        }))
    }

    fn follow_screen(&self, screen: ScreenOrientationCell) {
        self.follows.fetch_add(1, Ordering::SeqCst);
        // Read once, as the port starts.
        self.followed.reads.fetch_add(1, Ordering::SeqCst);
        screen.set(self.initial);
        *self.followed.cell.lock().unwrap() = Some(screen);
    }
}

fn sensor(kind: SensorKind, min_interval_ms: u64) -> HostSensorInfo {
    HostSensorInfo {
        kind,
        name: format!("Test {}", kind.name()),
        vendor: "DSA".into(),
        min_interval: Duration::from_millis(min_interval_ms),
        max_range: None,
    }
}

fn every_sensor() -> Vec<HostSensorInfo> {
    vec![
        sensor(SensorKind::Accelerometer, 16),
        sensor(SensorKind::Gyroscope, 16),
        sensor(SensorKind::RotationVector, 16),
        sensor(SensorKind::Light, 100),
    ]
}

fn send(connection: &mut dyn Connection, body: Body) {
    connection
        .send(&encode(&Envelope { body: Some(body) }))
        .expect("send");
}

fn next(connection: &mut dyn Connection) -> Body {
    let frame = connection
        .recv(Some(WAIT))
        .expect("a message from the host");
    decode(&frame).expect("decodes").body.expect("has a body")
}

/// Turns the sensor of `kind` on, at a reading every `interval_us`, or off.
fn turn(guest: &mut dyn Connection, kind: ControlKind, enabled: bool, interval_us: u32) {
    let body = Body::SensorActivate(SensorActivate {
        kind: kind as i32,
        enabled,
        interval_us,
    });
    send(guest, body);
}

/// Waits until the log holds `line`.
fn wait_for(log: &Log, line: &str) {
    let deadline = Instant::now() + WAIT;
    let mut seen = 0;
    while Instant::now() < deadline {
        if log.lock().unwrap().iter().any(|l| l == line) {
            return;
        }
        changed().wait_until(&mut seen, Some(deadline));
    }
    panic!("never logged {line:?}; logged {:?}", log.lock().unwrap());
}

/// Waits until a sensor of `kind` has started, and returns where it hands its readings.
fn sink_of(sinks: &Sinks, kind: SensorKind) -> ReadingSink {
    let deadline = Instant::now() + WAIT;
    let mut seen = 0;
    while Instant::now() < deadline {
        let started = sinks.lock().unwrap();
        if let Some((_, sink)) = started.iter().rev().find(|(k, _)| *k == kind) {
            return Arc::clone(sink);
        }
        drop(started);
        changed().wait_until(&mut seen, Some(deadline));
    }
    panic!("the {} never started", kind.name());
}

/// The next readings the host sends.
fn readings(guest: &mut dyn Connection) -> Vec<SensorReading> {
    match next(guest) {
        Body::SensorReadings(readings) => readings.readings,
        other => panic!("expected readings, got {other:?}"),
    }
}

struct Connected {
    guest: Box<dyn Connection>,
    host: thread::JoinHandle<SensorEnd>,
    log: Log,
    sinks: Sinks,
    host_log: Log,
    /// What the connection turns its readings by, which the test sets as a platform does.
    screen: ScreenOrientationCell,
}

fn connect_as(role: Role, present: Vec<HostSensorInfo>, broken_light: bool) -> Connected {
    let (mut listener, mut connector) = memory::pair();
    let log: Log = Arc::default();
    let sinks: Sinks = Arc::default();
    let host_log: Log = Arc::default();
    let screen = ScreenOrientationCell::default();
    let sensors = FakeSensors {
        present,
        broken_light,
        log: Arc::clone(&log),
        sinks: Arc::clone(&sinks),
        initial: ScreenOrientation::Deg0,
        follows: Arc::default(),
        followed: Arc::default(),
    };
    let lines = Arc::clone(&host_log);
    let host_screen = screen.clone();
    let host = thread::spawn(move || {
        let connection = listener.accept(Some(WAIT)).expect("accepts");
        let report = |line: &str| lines.lock().unwrap().push(line.to_string());
        serve_connection(connection, &sensors, &host_screen, "dsa-host test", &report)
    });
    let mut guest = connector.connect(WAIT).expect("connects");
    let hello = local_hello(role, "dsa-sensors test");
    send(guest.as_mut(), Body::Hello(hello));
    Connected {
        guest,
        host,
        log,
        sinks,
        host_log,
        screen,
    }
}

/// Connects as the guest's sensors HAL, past the handshake, and returns the sensor list too.
fn connect_with(
    present: Vec<HostSensorInfo>,
    broken_light: bool,
) -> (Connected, Vec<SensorDescription>) {
    let mut connected = connect_as(Role::GuestSensors, present, broken_light);
    let accepted = next(connected.guest.as_mut());
    assert!(matches!(accepted, Body::HelloAccepted(_)), "{accepted:?}");
    let list = match next(connected.guest.as_mut()) {
        Body::SensorList(list) => list.sensors,
        other => panic!("expected the sensor list, got {other:?}"),
    };
    (connected, list)
}

fn connect(present: Vec<HostSensorInfo>) -> (Connected, Vec<SensorDescription>) {
    connect_with(present, false)
}

/// Closes the guest's end, and returns how the host's end ended and what the sensors did.
fn close(connected: Connected) -> (SensorEnd, Vec<String>) {
    let Connected {
        mut guest,
        host,
        log,
        ..
    } = connected;
    guest.close();
    let end = host.join().expect("the host's thread ends");
    let lines = log.lock().unwrap().clone();
    (end, lines)
}

#[test]
fn fr26_the_list_names_only_the_sensors_the_computer_has() {
    let present = vec![
        sensor(SensorKind::Accelerometer, 16),
        sensor(SensorKind::Light, 100),
    ];
    let (connected, list) = connect(present);
    let kinds: Vec<i32> = list.iter().map(|s| s.kind).collect();
    let expected = [ControlKind::Accelerometer, ControlKind::Light];
    assert_eq!(kinds, expected.map(|k| k as i32));
    let (end, log) = close(connected);
    assert_eq!(end, SensorEnd::Closed);
    // Listing a sensor does not start it.
    assert!(log.is_empty(), "{log:?}");
}

#[test]
fn fr26_a_computer_without_sensors_lists_none() {
    let (connected, list) = connect(Vec::new());
    assert!(list.is_empty());
    assert_eq!(close(connected).0, SensorEnd::Closed);
}

#[test]
fn fr26_the_list_carries_ranges_and_rates_in_android_units() {
    let (connected, list) = connect(every_sensor());
    assert_eq!(list.len(), 4);
    let accelerometer = &list[0];
    assert_eq!(accelerometer.name, "Test accelerometer");
    assert_eq!(accelerometer.vendor, "DSA");
    assert!((accelerometer.max_range - 39.2266).abs() < 0.001);
    assert_eq!(accelerometer.min_interval_us, 16_000);
    assert!((list[1].max_range - 34.9066).abs() < 0.001);
    assert_eq!(list[2].max_range, 1.0);
    assert_eq!(list[3].min_interval_us, 100_000);
    assert_eq!(close(connected).0, SensorEnd::Closed);
}

#[test]
fn fr26_a_sensor_runs_only_while_the_guest_has_it_on() {
    let (mut connected, _) = connect(every_sensor());
    let guest = connected.guest.as_mut();
    // Nothing runs before the guest asks.
    thread::sleep(Duration::from_millis(50));
    assert!(connected.log.lock().unwrap().is_empty());

    turn(guest, ControlKind::Accelerometer, true, 20_000);
    wait_for(&connected.log, "start accelerometer 20ms");
    turn(guest, ControlKind::Accelerometer, true, 50_000);
    wait_for(&connected.log, "rate accelerometer 50ms");
    turn(guest, ControlKind::Accelerometer, false, 0);
    wait_for(&connected.log, "stop accelerometer");

    let (end, log) = close(connected);
    assert_eq!(end, SensorEnd::Closed);
    let expected = [
        "start accelerometer 20ms",
        "rate accelerometer 50ms",
        "stop accelerometer",
    ];
    assert_eq!(log, expected);
}

#[test]
fn fr26_closing_the_connection_stops_every_sensor() {
    let (mut connected, _) = connect(every_sensor());
    let guest = connected.guest.as_mut();
    turn(guest, ControlKind::Gyroscope, true, 10_000);
    turn(guest, ControlKind::Light, true, 200_000);
    // The gyroscope gives no more than one reading every 16 ms.
    wait_for(&connected.log, "start gyroscope 16ms");
    wait_for(&connected.log, "start light sensor 200ms");
    let (end, log) = close(connected);
    assert_eq!(end, SensorEnd::Closed);
    assert!(log.iter().any(|line| line == "stop gyroscope"));
    assert!(log.iter().any(|line| line == "stop light sensor"));
}

#[test]
fn fr26_a_sensor_the_computer_lacks_never_starts() {
    let present = vec![sensor(SensorKind::Light, 100)];
    let (mut connected, _) = connect(present);
    let guest = connected.guest.as_mut();
    turn(guest, ControlKind::Gyroscope, true, 10_000);
    turn(guest, ControlKind::Light, true, 100_000);
    wait_for(&connected.log, "start light sensor 100ms");
    let (end, log) = close(connected);
    assert_eq!(end, SensorEnd::Closed);
    assert!(!log.iter().any(|line| line.contains("gyroscope")));
}

#[test]
fn fr26_readings_reach_the_guest_in_android_units() {
    let (mut connected, _) = connect(every_sensor());
    let guest = connected.guest.as_mut();

    turn(guest, ControlKind::Accelerometer, true, 20_000);
    let sink = sink_of(&connected.sinks, SensorKind::Accelerometer);
    // Lying face up and tilted: the host reports gravity's pull, -1 g on z when flat.
    sink(HostReading::Acceleration {
        x: 0.0,
        y: 0.5,
        z: -1.0,
    });
    let got = readings(guest);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].kind, ControlKind::Accelerometer as i32);
    let values: Vec<f64> = got[0].values.iter().map(|v| f64::from(*v)).collect();
    assert_eq!(values.len(), 3);
    assert!(values[0].abs() < 1e-6);
    assert!((values[1] + 0.5 * STANDARD_GRAVITY).abs() < 1e-4);
    assert!((values[2] - STANDARD_GRAVITY).abs() < 1e-4);

    turn(guest, ControlKind::Gyroscope, true, 20_000);
    let sink = sink_of(&connected.sinks, SensorKind::Gyroscope);
    sink(HostReading::AngularVelocity {
        x: 180.0,
        y: -90.0,
        z: 0.0,
    });
    let got = readings(guest);
    assert_eq!(got[0].kind, ControlKind::Gyroscope as i32);
    let values: Vec<f64> = got[0].values.iter().map(|v| f64::from(*v)).collect();
    assert!((values[0] - PI).abs() < 1e-5);
    assert!((values[1] + FRAC_PI_2).abs() < 1e-5);
    assert!(values[2].abs() < 1e-6);

    turn(guest, ControlKind::Light, true, 100_000);
    let sink = sink_of(&connected.sinks, SensorKind::Light);
    sink(HostReading::Illuminance { lux: 320.0 });
    let got = readings(guest);
    assert_eq!(got[0].kind, ControlKind::Light as i32);
    assert_eq!(got[0].values, [320.0]);
    assert_eq!(close(connected).0, SensorEnd::Closed);
}

#[test]
fn fr26_readings_that_arrive_together_keep_their_order_and_times() {
    let (mut connected, _) = connect(every_sensor());
    let guest = connected.guest.as_mut();
    turn(guest, ControlKind::Light, true, 100_000);
    let sink = sink_of(&connected.sinks, SensorKind::Light);
    for lux in [1.0, 2.0, 3.0] {
        sink(HostReading::Illuminance { lux });
    }
    let mut got = Vec::new();
    while got.len() < 3 {
        got.extend(readings(guest));
    }
    let lux: Vec<f32> = got.iter().map(|r| r.values[0]).collect();
    assert_eq!(lux, [1.0, 2.0, 3.0]);
    let times: Vec<u64> = got.iter().map(|r| r.timestamp_us).collect();
    let mut sorted = times.clone();
    sorted.sort_unstable();
    assert_eq!(times, sorted);
    assert_eq!(close(connected).0, SensorEnd::Closed);
}

#[test]
fn fr26_a_sensor_that_will_not_start_is_logged_and_the_rest_go_on() {
    let (mut connected, _) = connect_with(every_sensor(), true);
    let guest = connected.guest.as_mut();
    turn(guest, ControlKind::Light, true, 100_000);
    turn(guest, ControlKind::Gyroscope, true, 20_000);
    wait_for(&connected.log, "start gyroscope 20ms");
    let line = "sensors: the light sensor did not start: access denied";
    wait_for(&connected.host_log, line);
    assert_eq!(close(connected).0, SensorEnd::Closed);
}

#[test]
fn fr26_a_bad_message_ends_only_that_connection() {
    let (mut connected, _) = connect(every_sensor());
    let guest = connected.guest.as_mut();
    turn(guest, ControlKind::Accelerometer, true, 20_000);
    wait_for(&connected.log, "start accelerometer 20ms");
    guest.send(b"not an envelope").expect("send");
    let end = connected.host.join().expect("the host's thread ends");
    assert!(matches!(end, SensorEnd::Failed(_)), "{end:?}");
    // The sensor it had on stops with it.
    wait_for(&connected.log, "stop accelerometer");
}

#[test]
fn fr26_the_control_role_is_refused_on_the_sensor_port() {
    let mut connected = connect_as(Role::Guest, every_sensor(), false);
    let answer = next(connected.guest.as_mut());
    assert!(matches!(answer, Body::HelloRejected(_)), "{answer:?}");
    let end = connected.host.join().expect("the host's thread ends");
    assert!(matches!(end, SensorEnd::Failed(_)), "{end:?}");
    assert!(connected.log.lock().unwrap().is_empty());
}

#[test]
fn fr26_the_orientation_is_a_unit_quaternion_whose_real_part_is_not_negative() {
    let turned = HostReading::Orientation {
        w: -2.0,
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    assert_eq!(turned.to_android(), Some(vec![0.0, 0.0, 0.0, 1.0]));
    let scaled = HostReading::Orientation {
        w: 0.0,
        x: 0.0,
        y: 3.0,
        z: 4.0,
    };
    assert_eq!(scaled.to_android(), Some(vec![0.0, 0.6, 0.8, 0.0]));
    let empty = HostReading::Orientation {
        w: 0.0,
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    assert_eq!(empty.to_android(), None);
    let broken = HostReading::Acceleration {
        x: f64::NAN,
        y: 0.0,
        z: 0.0,
    };
    assert_eq!(broken.to_android(), None);
}

#[test]
fn fr26_the_rate_stays_within_what_the_sensor_gives() {
    let accelerometer = sensor(SensorKind::Accelerometer, 16);
    let sixteen = Duration::from_millis(16);
    let fifty = Duration::from_millis(50);
    assert_eq!(interval_for(1_000, &accelerometer), sixteen);
    assert_eq!(interval_for(50_000, &accelerometer), fifty);
    assert_eq!(interval_for(u32::MAX, &accelerometer), MAX_INTERVAL);
    let fast = sensor(SensorKind::Gyroscope, 0);
    assert_eq!(interval_for(0, &fast), MIN_INTERVAL);
}

/// Device axes as the four ways a screen can be turned show them, for a vector (x, y, z)
/// read on the device's own axes: x' = x cos a + y sin a, y' = y cos a - x sin a.
fn turned(screen: ScreenOrientation, x: f64, y: f64, z: f64) -> [f64; 3] {
    match screen {
        ScreenOrientation::Deg0 => [x, y, z],
        // The device's top edge, its y, is at the screen's right.
        ScreenOrientation::Deg90 => [y, -x, z],
        ScreenOrientation::Deg180 => [-x, -y, z],
        // The device's top edge is at the screen's left.
        ScreenOrientation::Deg270 => [-y, x, z],
    }
}

const SCREENS: [ScreenOrientation; 4] = [
    ScreenOrientation::Deg0,
    ScreenOrientation::Deg90,
    ScreenOrientation::Deg180,
    ScreenOrientation::Deg270,
];

/// `v` turned by the unit quaternion (w, x, y, z).
fn rotate(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let [w, x, y, z] = q;
    let m = [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - w * z),
            2.0 * (x * z + w * y),
        ],
        [
            2.0 * (x * y + w * z),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - w * x),
        ],
        [
            2.0 * (x * z - w * y),
            2.0 * (y * z + w * x),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ];
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

fn assert_close(got: &[f64], wanted: &[f64], what: &str) {
    assert_eq!(got.len(), wanted.len(), "{what}: {got:?}");
    for (g, w) in got.iter().zip(wanted) {
        assert!(
            (g - w).abs() < 1e-4,
            "{what}: got {got:?}, wanted {wanted:?}"
        );
    }
}

fn values(reading: &SensorReading) -> Vec<f64> {
    reading.values.iter().map(|v| f64::from(*v)).collect()
}

#[test]
fn fr26_sensor_axes_follow_the_host_screen_orientation() {
    // The same device reading reaches the guest on the axes of the screen as the user holds
    // it, for every way a screen can be turned and every sensor with axes.
    let g = STANDARD_GRAVITY;
    // The device leans back and to its right, as a convertible on a lap does.
    let (ax, ay, az) = (0.3, -0.5, -0.8);
    let (gx, gy, gz) = (10.0, -20.0, 30.0);
    // Turned 30 degrees about the device's x axis, then 20 about the world's z.
    let tilt = [15f64.to_radians().cos(), 15f64.to_radians().sin(), 0.0, 0.0];
    let heading = [10f64.to_radians().cos(), 0.0, 0.0, 10f64.to_radians().sin()];
    let q = [
        heading[0] * tilt[0] - heading[3] * tilt[3],
        heading[0] * tilt[1] - heading[3] * tilt[2],
        heading[0] * tilt[2] + heading[3] * tilt[1],
        heading[0] * tilt[3] + heading[3] * tilt[0],
    ];
    for screen in SCREENS {
        let what = format!("{screen:?}");
        let (mut connected, _) = connect(every_sensor());
        connected.screen.set(screen);
        let guest = connected.guest.as_mut();

        turn(guest, ControlKind::Accelerometer, true, 20_000);
        let sink = sink_of(&connected.sinks, SensorKind::Accelerometer);
        sink(HostReading::Acceleration {
            x: ax,
            y: ay,
            z: az,
        });
        let got = readings(guest);
        assert_eq!(got[0].kind, ControlKind::Accelerometer as i32);
        // Android's sign: the acceleration that holds the device up.
        let wanted = turned(screen, ax, ay, az).map(|v| -v * g);
        assert_close(&values(&got[0]), &wanted, &format!("accelerometer {what}"));

        turn(guest, ControlKind::Gyroscope, true, 20_000);
        let sink = sink_of(&connected.sinks, SensorKind::Gyroscope);
        sink(HostReading::AngularVelocity {
            x: gx,
            y: gy,
            z: gz,
        });
        let got = readings(guest);
        assert_eq!(got[0].kind, ControlKind::Gyroscope as i32);
        let wanted = turned(screen, gx, gy, gz).map(f64::to_radians);
        assert_close(&values(&got[0]), &wanted, &format!("gyroscope {what}"));

        turn(guest, ControlKind::RotationVector, true, 20_000);
        let sink = sink_of(&connected.sinks, SensorKind::RotationVector);
        sink(HostReading::Orientation {
            w: q[0],
            x: q[1],
            y: q[2],
            z: q[3],
        });
        let got = readings(guest);
        assert_eq!(got[0].kind, ControlKind::RotationVector as i32);
        let v = values(&got[0]);
        // Android gives x, y, z, then w, which is never negative.
        assert!(v[3] >= 0.0, "{what}: {v:?}");
        let screen_q = [v[3], v[0], v[1], v[2]];
        // The screen's quaternion takes the screen's right and up to where the device's
        // quaternion takes the device vectors that are the screen's right and up now. A
        // screen vector written on the device's axes is turned() backwards: turned() is a
        // rotation, so its inverse is its transpose.
        let on_device = |sx: f64, sy: f64| -> [f64; 3] {
            let ex = turned(screen, 1.0, 0.0, 0.0);
            let ey = turned(screen, 0.0, 1.0, 0.0);
            [sx * ex[0] + sy * ex[1], sx * ey[0] + sy * ey[1], 0.0]
        };
        assert_close(
            &rotate(screen_q, [1.0, 0.0, 0.0]),
            &rotate(q, on_device(1.0, 0.0)),
            &format!("rotation vector's screen right {what}"),
        );
        assert_close(
            &rotate(screen_q, [0.0, 1.0, 0.0]),
            &rotate(q, on_device(0.0, 1.0)),
            &format!("rotation vector's screen up {what}"),
        );
        assert_close(
            &rotate(screen_q, [0.0, 0.0, 1.0]),
            &rotate(q, [0.0, 0.0, 1.0]),
            &format!("rotation vector's z {what}"),
        );

        // Light has no axes.
        turn(guest, ControlKind::Light, true, 100_000);
        let sink = sink_of(&connected.sinks, SensorKind::Light);
        sink(HostReading::Illuminance { lux: 250.0 });
        let got = readings(guest);
        assert_eq!(got[0].values, [250.0], "light {what}");
        assert_eq!(close(connected).0, SensorEnd::Closed);
    }
}

#[test]
fn fr26_the_screens_quaternion_is_the_devices_turned_about_z() {
    // A device lying flat with its natural top to the north: the screen's top points north
    // when not turned, east when turned a quarter clockwise, and so on.
    let flat = HostReading::Orientation {
        w: 1.0,
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    let half = FRAC_1_SQRT_2 as f32;
    let wanted = [
        (ScreenOrientation::Deg0, [0.0, 0.0, 0.0, 1.0]),
        (ScreenOrientation::Deg90, [0.0, 0.0, half, half]),
        (ScreenOrientation::Deg180, [0.0, 0.0, 1.0, 0.0]),
        // -90 degrees about z, with its real part made positive.
        (ScreenOrientation::Deg270, [0.0, 0.0, -half, half]),
    ];
    for (screen, values) in wanted {
        let got = to_screen(flat, screen).to_android().unwrap();
        let got: Vec<f64> = got.iter().map(|v| f64::from(*v)).collect();
        let values: Vec<f64> = values.iter().map(|v| f64::from(*v)).collect();
        assert_close(&got, &values, &format!("{screen:?}"));
    }
}

/// Gravity as a host reports it for a device held so that it pulls down the screen as the
/// user sees it, when the screen is turned `screen`: the device's own axes turned back. A host
/// reports gravity's pull, so the reading points down the screen.
fn gravity_down_the_screen(screen: ScreenOrientation) -> HostReading {
    let [x, y, _] = match screen {
        // Down the screen is down the device: its -y.
        ScreenOrientation::Deg0 => [0.0, -1.0, 0.0],
        // Turned a quarter clockwise, the device's top edge is at the screen's right and its
        // right edge at the bottom: down the screen is the device's +x.
        ScreenOrientation::Deg90 => [1.0, 0.0, 0.0],
        // Upside down: down the screen is the device's +y, toward its top edge.
        ScreenOrientation::Deg180 => [0.0, 1.0, 0.0],
        // Turned a quarter counter-clockwise, the device's left edge is at the bottom: down
        // the screen is the device's -x.
        ScreenOrientation::Deg270 => [-1.0, 0.0, 0.0],
    };
    HostReading::Acceleration { x, y, z: 0.0 }
}

#[test]
fn fr26_the_first_reading_after_a_turn_is_on_the_new_axes_and_no_reading_asks_the_platform() {
    let (listener, mut connector) = memory::pair();
    let sinks: Sinks = Arc::default();
    let follows = Arc::new(AtomicUsize::new(0));
    let followed = Arc::new(Followed::default());
    let sensors: Arc<dyn HostSensors> = Arc::new(FakeSensors {
        present: every_sensor(),
        broken_light: false,
        log: Arc::default(),
        sinks: Arc::clone(&sinks),
        // The convertible is already turned a quarter when the port starts.
        initial: ScreenOrientation::Deg90,
        follows: Arc::clone(&follows),
        followed: Arc::clone(&followed),
    });
    let stop = Stop::new();
    let port = {
        let stop = stop.clone();
        let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_: &str| {});
        let listener: Box<dyn Listener> = Box::new(listener);
        thread::spawn(move || serve(listener, sensors, "dsa-host test".into(), stop, log))
    };
    let mut guest = connector.connect(WAIT).expect("connects");
    send(
        guest.as_mut(),
        Body::Hello(local_hello(Role::GuestSensors, "dsa-sensors test")),
    );
    assert!(matches!(next(guest.as_mut()), Body::HelloAccepted(_)));
    assert!(matches!(next(guest.as_mut()), Body::SensorList(_)));
    let guest = guest.as_mut();
    turn(guest, ControlKind::Accelerometer, true, 20_000);
    let sink = sink_of(&sinks, SensorKind::Accelerometer);
    // Android reads +g up the screen's y however the screen is turned, as long as the
    // reading is turned by the screen's orientation at the moment it is taken.
    let upright = [0.0, STANDARD_GRAVITY, 0.0];

    // The orientation read as the port started is applied to the very first reading.
    sink(gravity_down_the_screen(ScreenOrientation::Deg90));
    assert_close(
        &values(&readings(guest)[0]),
        &upright,
        "as the port started",
    );

    // Each turn is announced, and the reading the sensor gives right after it, with no wait
    // between, is on the new axes: no reading goes out on the old ones.
    let turns = [
        ScreenOrientation::Deg180,
        ScreenOrientation::Deg270,
        ScreenOrientation::Deg0,
        ScreenOrientation::Deg90,
        ScreenOrientation::Deg0,
    ];
    let mut sent = 1;
    for screen in turns {
        followed.turn_to(screen);
        // Many readings between turns, none of which may make the platform read anything.
        for _ in 0..20 {
            sink(gravity_down_the_screen(screen));
            let got = readings(guest);
            assert_eq!(got.len(), 1, "{screen:?}");
            assert_close(
                &values(&got[0]),
                &upright,
                &format!("right after {screen:?}"),
            );
            sent += 1;
        }
    }
    assert_eq!(sent, 101);
    // Asked to follow once, read once as it started and once per announced turn: never per
    // reading.
    assert_eq!(follows.load(Ordering::SeqCst), 1);
    assert_eq!(followed.reads.load(Ordering::SeqCst), 1 + turns.len());

    guest.close();
    stop.stop();
    port.join().expect("the port's thread ends");
}

#[test]
fn fr26_screen_orientations_are_whole_quarter_turns_clockwise() {
    for screen in SCREENS {
        assert_eq!(
            ScreenOrientation::from_degrees(screen.degrees()),
            Some(screen)
        );
    }
    assert_eq!(
        ScreenOrientation::from_degrees(450),
        Some(ScreenOrientation::Deg90)
    );
    assert_eq!(ScreenOrientation::from_degrees(45), None);
    assert_eq!(ScreenOrientation::default(), ScreenOrientation::Deg0);
}

#[test]
fn fr26_readings_go_out_as_they_arrive_and_nothing_goes_out_without_one() {
    let (mut connected, _) = connect(every_sensor());
    let guest = connected.guest.as_mut();
    turn(guest, ControlKind::Light, true, 100_000);
    let sink = sink_of(&connected.sinks, SensorKind::Light);
    // A sensor that is on but gives nothing sends nothing: no empty message on a timer.
    match guest.recv(Some(Duration::from_millis(100))) {
        Err(dsa_transport::TransportError::Timeout) => {}
        other => panic!("the host sent without a reading: {other:?}"),
    }
    sink(HostReading::Illuminance { lux: 42.0 });
    let got = readings(guest);
    assert_eq!(got[0].values, [42.0]);
    // A reading still queued after its sensor stopped does not go out.
    turn(guest, ControlKind::Light, false, 0);
    wait_for(&connected.log, "stop light sensor");
    sink(HostReading::Illuminance { lux: 7.0 });
    match guest.recv(Some(Duration::from_millis(100))) {
        Err(dsa_transport::TransportError::Timeout) => {}
        other => panic!("a stopped sensor's reading went out: {other:?}"),
    }
    assert_eq!(close(connected).0, SensorEnd::Closed);
}

/// A convertible with a magnetometer, a barometer, a proximity sensor that sees 10 cm and a
/// hinge.
fn more_sensors() -> Vec<HostSensorInfo> {
    let mut proximity = sensor(SensorKind::Proximity, 0);
    proximity.max_range = Some(10.0);
    vec![
        sensor(SensorKind::MagneticField, 20),
        sensor(SensorKind::Pressure, 100),
        proximity,
        sensor(SensorKind::HingeAngle, 0),
    ]
}

#[test]
fn fr26_magnetometer_barometer_proximity_and_hinge_are_listed_only_when_present() {
    let (connected, list) = connect(more_sensors());
    let kinds: Vec<i32> = list.iter().map(|s| s.kind).collect();
    let expected = [
        ControlKind::MagneticField,
        ControlKind::Pressure,
        ControlKind::Proximity,
        ControlKind::HingeAngle,
    ];
    assert_eq!(kinds, expected.map(|k| k as i32));
    // Ranges in Android's units: microtesla, hectopascals, the proximity sensor's own far
    // reading in centimetres, and degrees.
    assert_eq!(list[0].max_range, 2000.0);
    assert_eq!(list[1].max_range, 1100.0);
    assert_eq!(list[2].max_range, 10.0);
    assert_eq!(list[3].max_range, 360.0);
    assert_eq!(close(connected).0, SensorEnd::Closed);

    // A computer with only a hinge lists only the hinge.
    let (connected, list) = connect(vec![sensor(SensorKind::HingeAngle, 0)]);
    let kinds: Vec<i32> = list.iter().map(|s| s.kind).collect();
    assert_eq!(kinds, [ControlKind::HingeAngle as i32]);
    // A proximity sensor that does not say how far it sees reads 5 cm when far.
    let (connected2, list) = connect(vec![sensor(SensorKind::Proximity, 0)]);
    assert_eq!(list[0].max_range, PROXIMITY_FAR_CM);
    assert_eq!(close(connected).0, SensorEnd::Closed);
    assert_eq!(close(connected2).0, SensorEnd::Closed);
}

#[test]
fn fr26_magnetometer_barometer_proximity_and_hinge_reach_the_guest_in_android_units() {
    let (mut connected, _) = connect(more_sensors());
    let guest = connected.guest.as_mut();

    // Microtesla stay microtesla, then the calibration as Android's sensor status.
    turn(guest, ControlKind::MagneticField, true, 20_000);
    let sink = sink_of(&connected.sinks, SensorKind::MagneticField);
    sink(HostReading::MagneticField {
        x: 12.5,
        y: -20.0,
        z: -40.25,
        accuracy: MagneticAccuracy::Medium,
    });
    let got = readings(guest);
    assert_eq!(got[0].kind, ControlKind::MagneticField as i32);
    assert_eq!(got[0].values, [12.5, -20.0, -40.25, 2.0]);

    // Hectopascals stay hectopascals.
    turn(guest, ControlKind::Pressure, true, 200_000);
    let sink = sink_of(&connected.sinks, SensorKind::Pressure);
    sink(HostReading::Pressure { hpa: 1013.25 });
    let got = readings(guest);
    assert_eq!(got[0].kind, ControlKind::Pressure as i32);
    assert_eq!(got[0].values, [1013.25]);

    // Near and far in centimetres: far is the sensor's range.
    turn(guest, ControlKind::Proximity, true, 200_000);
    let sink = sink_of(&connected.sinks, SensorKind::Proximity);
    sink(HostReading::Proximity {
        cm: proximity_cm(true, Some(32), 10.0),
    });
    sink(HostReading::Proximity {
        cm: proximity_cm(false, None, 10.0),
    });
    let mut got = Vec::new();
    while got.len() < 2 {
        got.extend(readings(guest));
    }
    assert_eq!(got[0].kind, ControlKind::Proximity as i32);
    assert_eq!(got[0].values, [3.2]);
    assert_eq!(got[1].values, [10.0]);

    // Degrees stay degrees, within a full turn.
    turn(guest, ControlKind::HingeAngle, true, 200_000);
    let sink = sink_of(&connected.sinks, SensorKind::HingeAngle);
    sink(HostReading::HingeAngle { degrees: 135.0 });
    sink(HostReading::HingeAngle { degrees: 400.0 });
    let mut got = Vec::new();
    while got.len() < 2 {
        got.extend(readings(guest));
    }
    assert_eq!(got[0].kind, ControlKind::HingeAngle as i32);
    assert_eq!(got[0].values, [135.0]);
    assert_eq!(got[1].values, [360.0]);
    assert_eq!(close(connected).0, SensorEnd::Closed);
}

#[test]
fn fr26_a_proximity_sensor_reads_near_and_far_in_centimetres() {
    // Nothing near: the far reading, whatever the distance says.
    assert_eq!(proximity_cm(false, None, 5.0), 5.0);
    assert_eq!(proximity_cm(false, Some(20), 5.0), 5.0);
    // Something near, measured: its distance.
    assert_eq!(proximity_cm(true, Some(25), 5.0), 2.5);
    // Something near that the sensor does not measure, or measures at its edge: 0, so it
    // never reads as far.
    assert_eq!(proximity_cm(true, None, 5.0), 0.0);
    assert_eq!(proximity_cm(true, Some(50), 5.0), 0.0);
}

#[test]
fn fr26_the_magnetic_field_follows_the_host_screen_orientation() {
    let (mx, my, mz) = (5.0, 22.0, -40.0);
    for screen in SCREENS {
        let (mut connected, _) = connect(more_sensors());
        connected.screen.set(screen);
        let guest = connected.guest.as_mut();
        turn(guest, ControlKind::MagneticField, true, 20_000);
        let sink = sink_of(&connected.sinks, SensorKind::MagneticField);
        sink(HostReading::MagneticField {
            x: mx,
            y: my,
            z: mz,
            accuracy: MagneticAccuracy::High,
        });
        let got = readings(guest);
        let v = values(&got[0]);
        let wanted = turned(screen, mx, my, mz);
        assert_close(&v[..3], &wanted, &format!("magnetic field {screen:?}"));
        assert_eq!(v[3], 3.0, "{screen:?}");

        // Pressure, proximity and the hinge have no axes.
        turn(guest, ControlKind::HingeAngle, true, 200_000);
        let sink = sink_of(&connected.sinks, SensorKind::HingeAngle);
        sink(HostReading::HingeAngle { degrees: 90.0 });
        assert_eq!(readings(guest)[0].values, [90.0], "{screen:?}");
        assert_eq!(close(connected).0, SensorEnd::Closed);
    }
}

#[test]
fn fr26_every_kind_survives_the_protocol() {
    for kind in SensorKind::ALL {
        assert_eq!(
            SensorKind::from_control(kind.to_control() as i32),
            Some(kind)
        );
    }
    assert_eq!(SensorKind::from_control(0), None);
    assert_eq!(SensorKind::from_control(99), None);
}
