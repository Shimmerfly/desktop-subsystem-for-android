//! The computer's location for the user's Android, from GeoClue2.
//!
//! GeoClue2 is the location service of the Linux desktops. It asks the desktop's agent (the
//! one that shows the location switch and the per-app prompt), so the user's own location
//! settings apply to DSA as to any app. DSA names itself `dsa`, the desktop file the package
//! installs. The client runs only while Android wants a location
//! ([`dsa_host_core::location::follow`]) and is stopped as soon as it does not. Each new
//! position comes from the client's `LocationUpdated` signal. While the location is refused,
//! the desktop's change of it is heard from GeoClue's manager (`AvailableAccuracyLevel`, which
//! the agent sets from the location switch) and from the permission store's `Changed` for
//! the location table, which keeps the per-app answer. Nothing is read on a timer.

use dsa_host_core::queue::Sender;
use std::collections::HashMap;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dsa_host_core::follower::ServiceStarts;
use dsa_host_core::location::{self, Access, AccessWatch, Fix, LocationEvent, LocationProvider};
use dsa_transport::Connector;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use super::dbus::{failure_of, proxy, Failure};
use super::Log;

const SERVICE: &str = "org.freedesktop.GeoClue2";
const MANAGER_PATH: &str = "/org/freedesktop/GeoClue2/Manager";
const MANAGER: &str = "org.freedesktop.GeoClue2.Manager";
const CLIENT: &str = "org.freedesktop.GeoClue2.Client";
const LOCATION: &str = "org.freedesktop.GeoClue2.Location";

/// The desktop file DSA is known to GeoClue by.
pub const DESKTOP_ID: &str = "dsa";

/// `GCLUE_ACCURACY_LEVEL_EXACT`: as exact as the computer can tell.
const ACCURACY_EXACT: u32 = 8;

/// The build the follower names itself by.
const BUILD: &str = "dsa-devices location";

/// Gives the user's Android the computer's location until `stop` is set.
pub fn follow(
    mut connector: Box<dyn Connector>,
    mut starts: Box<dyn ServiceStarts>,
    stop: dsa_transport::Stop,
    log: Log,
) {
    let mut provider = GeoClue::default();
    let log = move |line: &str| log(line);
    location::follow(
        &mut *connector,
        &mut *starts,
        BUILD,
        &mut provider,
        &stop,
        &log,
    );
}

/// The desktop's permission store, where the location portal and GNOME's agent keep each
/// app's answer.
const PERMISSION_STORE: &str = "org.freedesktop.impl.portal.PermissionStore";
const PERMISSION_STORE_PATH: &str = "/org/freedesktop/impl/portal/PermissionStore";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// GeoClue2's client while it runs: its connection, its path, and the thread that reads its
/// signals.
struct Running {
    connection: Connection,
    client_path: String,
    thread: JoinHandle<()>,
}

/// GeoClue2's client, running while Android wants a location.
#[derive(Default)]
pub struct GeoClue {
    running: Option<Running>,
}

/// A thread that waits on a bus for a signal and calls `changed` for each that `matters`.
/// Dropping it closes its connection, which ends the thread.
struct SignalWatch {
    connection: Connection,
    thread: Option<JoinHandle<()>>,
}

impl SignalWatch {
    fn start(
        connection: Connection,
        destination: &'static str,
        path: &str,
        interface: &'static str,
        signal: &'static str,
        matters: fn(&zbus::Message) -> bool,
        changed: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<SignalWatch, String> {
        let source = proxy(&connection, destination, path.to_string(), interface)?;
        let signals = source
            .receive_signal(signal)
            .map_err(|e| format!("{destination} gives no {signal}: {e}"))?;
        let thread = thread::Builder::new()
            .name("dsa-location-access".into())
            .spawn(move || {
                for message in signals {
                    if matters(&message) {
                        changed();
                    }
                }
            })
            .map_err(|e| format!("cannot start the location permission's watch: {e}"))?;
        Ok(SignalWatch {
            connection,
            thread: Some(thread),
        })
    }
}

impl Drop for SignalWatch {
    fn drop(&mut self) {
        // Closing the connection ends its signal stream, and with it the thread.
        let _ = self.connection.clone().close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Whether a `PropertiesChanged` of GeoClue's manager names the accuracy the agent allows.
fn accuracy_changed(message: &zbus::Message) -> bool {
    type Change = (String, HashMap<String, OwnedValue>, Vec<String>);
    message
        .body()
        .deserialize::<Change>()
        .is_ok_and(|(interface, changed, invalidated)| {
            interface == MANAGER
                && (changed.contains_key("AvailableAccuracyLevel")
                    || invalidated
                        .iter()
                        .any(|name| name == "AvailableAccuracyLevel"))
        })
}

/// Whether a permission store's `Changed` is of the location table.
fn location_table(message: &zbus::Message) -> bool {
    message
        .body()
        .deserialize::<(
            String,
            String,
            bool,
            OwnedValue,
            HashMap<String, Vec<String>>,
        )>()
        .is_ok_and(|(table, ..)| table == "location")
}

/// GeoClue says "unknown" with these.
fn known(value: f64, unknown_below: f64) -> Option<f64> {
    (value.is_finite() && value > unknown_below).then_some(value)
}

/// The fix GeoClue's location object holds, from its properties.
pub fn fix_from(
    latitude: f64,
    longitude: f64,
    accuracy: f64,
    altitude: f64,
    speed: f64,
    heading: f64,
    unix_time_ms: u64,
) -> Fix {
    Fix {
        latitude_degrees: latitude,
        longitude_degrees: longitude,
        horizontal_accuracy_meters: known(accuracy, 0.0).map(|a| a as f32),
        // GeoClue gives -DBL_MAX for an altitude it does not know.
        altitude_meters: known(altitude, -1.0e300),
        vertical_accuracy_meters: None,
        // And -1 for a speed or heading it does not know.
        speed_meters_per_second: known(speed, -0.5).map(|s| s as f32),
        bearing_degrees: known(heading, -0.5).map(|h| h as f32),
        unix_time_ms,
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn access_of(why: &str) -> Access {
    match failure_of(why) {
        Failure::Denied => Access::Denied,
        Failure::Unavailable => Access::Unavailable,
    }
}

/// Reads the location object at `path`.
fn read_fix(connection: &Connection, path: &str) -> Result<Fix, String> {
    let location = proxy(connection, SERVICE, path.to_string(), LOCATION)?;
    let read = |name: &str| -> Result<f64, String> {
        location
            .get_property::<f64>(name)
            .map_err(|e| format!("reading the location's {name}: {e}"))
    };
    Ok(fix_from(
        read("Latitude")?,
        read("Longitude")?,
        read("Accuracy").unwrap_or(-1.0),
        read("Altitude").unwrap_or(f64::MIN),
        read("Speed").unwrap_or(-1.0),
        read("Heading").unwrap_or(-1.0),
        now_ms(),
    ))
}

impl LocationProvider for GeoClue {
    fn start(
        &mut self,
        interval: Duration,
        events: Sender<LocationEvent>,
    ) -> Result<(), (Access, String)> {
        self.stop();
        let unavailable = |why: String| (Access::Unavailable, why);
        let connection = Connection::system()
            .map_err(|e| unavailable(format!("the system bus cannot be reached: {e}")))?;
        let manager =
            proxy(&connection, SERVICE, MANAGER_PATH.to_string(), MANAGER).map_err(unavailable)?;
        let client_path: OwnedObjectPath = manager.call("GetClient", &()).map_err(|e| {
            let why = format!("GeoClue gives DSA no location client: {e}");
            (access_of(&why), why)
        })?;
        let client_path = client_path.as_str().to_string();
        let client =
            proxy(&connection, SERVICE, client_path.clone(), CLIENT).map_err(unavailable)?;
        let seconds = u32::try_from(interval.as_secs()).unwrap_or(u32::MAX);
        let setup = client
            .set_property("DesktopId", DESKTOP_ID)
            .and_then(|()| client.set_property("RequestedAccuracyLevel", ACCURACY_EXACT))
            .and_then(|()| client.set_property("TimeThreshold", seconds));
        if let Err(e) = setup {
            let why = format!("GeoClue's client cannot be set up: {e}");
            return Err((access_of(&why), why));
        }

        // Subscribed before the start, so the first position is not missed.
        let updates = client
            .receive_signal("LocationUpdated")
            .map_err(|e| unavailable(format!("GeoClue gives no location updates: {e}")))?;
        client.call::<_, _, ()>("Start", &()).map_err(|e| {
            let why = format!("GeoClue does not give DSA the location: {e}");
            (access_of(&why), why)
        })?;

        let reader = connection.clone();
        let thread = thread::Builder::new()
            .name("dsa-geoclue".into())
            .spawn(move || {
                for message in updates {
                    let Ok((_, new)) = message
                        .body()
                        .deserialize::<(OwnedObjectPath, OwnedObjectPath)>()
                    else {
                        continue;
                    };
                    if new.as_str() == "/" {
                        continue;
                    }
                    match read_fix(&reader, new.as_str()) {
                        Ok(fix) => {
                            if events.send(LocationEvent::Fix(fix)).is_err() {
                                break;
                            }
                        }
                        Err(why) => eprintln!("location: {why}"),
                    }
                }
            })
            .map_err(|e| unavailable(format!("cannot start the location's thread: {e}")))?;
        self.running = Some(Running {
            connection,
            client_path,
            thread,
        });
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            if let Ok(client) = proxy(&running.connection, SERVICE, running.client_path, CLIENT) {
                let _ = client.call::<_, _, ()>("Stop", &());
            }
            // Closing the connection ends the signal stream the thread reads.
            let _ = running.connection.clone().close();
            let _ = running.thread.join();
        }
    }

    fn watch_access(
        &mut self,
        changed: Box<dyn Fn() + Send + Sync>,
    ) -> Result<AccessWatch, String> {
        let changed: Arc<dyn Fn() + Send + Sync> = Arc::from(changed);
        let manager = Connection::system()
            .map_err(|e| e.to_string())
            .and_then(|system| {
                SignalWatch::start(
                    system,
                    SERVICE,
                    MANAGER_PATH,
                    PROPERTIES,
                    "PropertiesChanged",
                    accuracy_changed,
                    Arc::clone(&changed),
                )
            });
        let store = Connection::session()
            .map_err(|e| e.to_string())
            .and_then(|session| {
                SignalWatch::start(
                    session,
                    PERMISSION_STORE,
                    PERMISSION_STORE_PATH,
                    PERMISSION_STORE,
                    "Changed",
                    location_table,
                    changed,
                )
            });
        match (manager, store) {
            (Err(manager), Err(store)) => Err(format!(
                "neither GeoClue ({manager}) nor the permission store ({store}) can be followed"
            )),
            (manager, store) => Ok(Box::new((manager.ok(), store.ok()))),
        }
    }
}

impl Drop for GeoClue {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr26_geoclue_values_it_does_not_know_are_left_out() {
        let fix = fix_from(37.5, 127.0, 25.0, f64::MIN, -1.0, -1.0, 1_000);
        assert_eq!(fix.latitude_degrees, 37.5);
        assert_eq!(fix.longitude_degrees, 127.0);
        assert_eq!(fix.horizontal_accuracy_meters, Some(25.0));
        assert_eq!(fix.altitude_meters, None);
        assert_eq!(fix.speed_meters_per_second, None);
        assert_eq!(fix.bearing_degrees, None);
        assert!(fix.checked().is_ok());
    }

    #[test]
    fn fr26_geoclue_values_it_knows_reach_the_guest() {
        let fix = fix_from(-33.9, 151.2, 5.0, 40.0, 0.0, 90.0, 7);
        assert_eq!(fix.altitude_meters, Some(40.0));
        assert_eq!(fix.speed_meters_per_second, Some(0.0));
        assert_eq!(fix.bearing_degrees, Some(90.0));
        assert_eq!(fix.unix_time_ms, 7);
    }

    #[test]
    fn fr26_a_refused_client_is_denied_access() {
        assert_eq!(
            access_of("org.freedesktop.DBus.Error.AccessDenied: 'dsa' disallowed, no agent"),
            Access::Denied
        );
        assert_eq!(
            access_of("org.freedesktop.DBus.Error.ServiceUnknown"),
            Access::Unavailable
        );
    }
}
