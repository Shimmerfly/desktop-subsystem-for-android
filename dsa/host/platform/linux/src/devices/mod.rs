//! The host's devices, lent to the apps in the guest: sound out and in, the cameras, the
//! location, the sensors, printing, the user's folders, the user's settings, web links and
//! the computer's power, and the desktop's speech and spelling.
//!
//! Each device has a platform-neutral half in `dsa-host-core` (the guest's port, the rules,
//! the messages) and a Linux half here that reaches the desktop's own service for it:
//!
//! ```text
//! sound out and in   PulseAudio (PipeWire serves it through pipewire-pulse), each app in
//!                    its own line of the mixer
//! cameras            Video4Linux2, else the camera portal through PipeWire
//! location           GeoClue2, on the system bus
//! sensors            the kernel's IIO devices, and iio-sensor-proxy for the light level
//!                    and the proximity sensor
//! printing           the print portal's dialog, else CUPS' lp
//! folders            the XDG user folders, opened with the user's own rights
//! settings           the time zone, the locale, and the portal's appearance settings
//! web links          xdg-open
//! address lookups    the administrative boundaries in /usr/lib/dsa/geodata
//! sharing            the OpenURI portal's app chooser, else xdg-open
//! power              UPower, power-profiles-daemon, logind and /proc/meminfo
//! speech             Speech Dispatcher; no speech recognition
//! spelling           Enchant
//! ```
//!
//! The devices that need the user's desktop session (sound, cameras, location, sensors,
//! printing, links, settings, address lookups and shares) run in a process of the user's:
//! [`start_guest_ports`] serves
//! the guest's device ports, which the service relays from the user's own VM to sockets in
//! the user's runtime folder ([`relay`]), and [`start_followers`] follows the local API. In an
//! X11 session without Wayland [`start_monitor_refresh`] records the monitors' refresh rate,
//! as the window manager does in a Wayland session. The folders and the power belong to the service: [`file_share::UserFolders`] and
//! [`power::follow`].
//!
//! Nothing here takes the host down. A device the computer does not have, or a service that
//! is not running, is logged; the guest sees no such device, and everything else goes on.

pub mod audio;
pub mod camera;
pub mod dbus;
pub mod file_share;
pub mod iio_buffer;
pub mod language;
pub mod links;
pub mod location;
pub mod portal_camera;
pub mod power;
pub mod print;
pub mod pulse_stream;
pub mod relay;
pub mod sensors;
pub mod settings;
pub mod share;
pub mod v4l2;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread::JoinHandle;

use dsa_transport::{Connector, Listener, Stop};

pub use dsa_host_core::follower::{spawn, Log};
/// Makes a new connection to the local API for each follower.
pub type ConnectorFactory = Arc<dyn Fn() -> Box<dyn Connector> + Send + Sync>;

/// What tells a follower that the service listens again on the local API's socket `socket`:
/// the socket appearing in its folder.
fn starts(socket: &std::path::Path) -> Box<dyn dsa_host_core::follower::ServiceStarts> {
    Box::new(dsa_host_unix::socket_starts::SocketStarts::new(
        socket.to_path_buf(),
    ))
}

/// The build each device names itself by.
fn build(device: &str) -> String {
    format!("dsa-devices {} {device}", crate::VERSION)
}

/// Listens on vsock `port` for the guest, or logs why it cannot. Once it listens it tells the
/// service through `connect`, so the guest's HAL for the port, which waits for that word rather
/// than trying the port on a timer, connects now.
fn listen(
    connect: &ConnectorFactory,
    port: u32,
    what: &str,
    log: &Log,
) -> Option<Box<dyn Listener>> {
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_absolute())
    else {
        log(&format!(
            "{what} is not lent to Android: this session has no XDG_RUNTIME_DIR"
        ));
        return None;
    };
    let path = relay::device_socket(&runtime, port);
    match relay::DeviceSocketListener::bind(&path) {
        Ok(listener) => {
            let reported =
                dsa_host_core::host_api::report_device_port(&mut *connect(), &build("ports"), port);
            if let Err(why) = reported {
                log(&why);
            }
            Some(Box::new(listener))
        }
        Err(error) => {
            log(&format!(
                "{what} is not lent to Android: {} cannot be opened ({error})",
                path.display()
            ));
            None
        }
    }
}

/// Serves the guest's device ports (sound, cameras, sensors) on vsock until `stop`, each on
/// a thread of its own. A port that cannot be opened is logged and left out. The sound plays
/// each app's output as that app, at the volume Android gives it, which a thread of its own
/// follows over the local API through `connect`, waiting for the service at `socket` while it
/// is away; a volume the user sets in the desktop's mixer goes back to Android the same way.
pub fn start_guest_ports(
    connect: &ConnectorFactory,
    socket: &std::path::Path,
    stop: &Stop,
    log: &Log,
) -> Vec<JoinHandle<()>> {
    let mut threads = Vec::new();

    if let Some(mut listener) = listen(connect, dsa_host_core::audio::AUDIO_PORT, "sound", log) {
        let volumes = dsa_host_core::app_audio::AppVolumes::new();
        {
            let (mut connector, stop, log) = (connect(), stop.clone(), Arc::clone(log));
            let volumes = Arc::clone(&volumes);
            let mut starts = starts(socket);
            threads.extend(spawn("dsa-app-audio", &Arc::clone(&log), move || {
                dsa_host_core::app_audio::follow(
                    &mut *connector,
                    &mut *starts,
                    &build("app audio"),
                    &volumes,
                    &stop,
                    &*log,
                    &|_: &[dsa_host_core::app_audio::AppStream]| {},
                )
            }));
        }
        let (stop, log) = (stop.clone(), Arc::clone(log));
        let device: Arc<dyn dsa_host_core::audio::AudioDevice> =
            Arc::new(audio::PulseAudio::new(volumes));
        threads.extend(spawn("dsa-audio", &Arc::clone(&log), move || {
            dsa_host_core::audio::serve_port(&mut *listener, device, &build("audio"), &stop, log)
        }));
    }

    if let Some(listener) = listen(
        connect,
        dsa_host_core::camera::CAMERA_PORT,
        "the cameras",
        log,
    ) {
        let (stop, log) = (stop.clone(), Arc::clone(log));
        let cameras = Arc::new(portal_camera::HostCameras::new(Arc::clone(&log)));
        threads.extend(spawn("dsa-camera", &Arc::clone(&log), move || {
            dsa_host_core::camera::serve(listener, cameras, build("camera"), stop, log)
        }));
    }

    if let Some(listener) = listen(
        connect,
        dsa_host_core::sensors::SENSOR_PORT,
        "the sensors",
        log,
    ) {
        let (stop, log) = (stop.clone(), Arc::clone(log));
        let sensors = Arc::new(sensors::LinuxSensors::new());
        threads.extend(spawn("dsa-sensors", &Arc::clone(&log), move || {
            dsa_host_core::sensors::serve(listener, sensors, build("sensors"), stop, log)
        }));
    }

    threads
}

/// Records the monitors' refresh rate from the X display until `stop`, in an X11 session
/// without Wayland, where no window manager hears it from Wayland
/// ([`crate::monitor_refresh::follow_x11`]). In any other session it starts nothing.
pub fn start_monitor_refresh(stop: &Arc<AtomicBool>, log: &Log) -> Option<JoinHandle<()>> {
    if !crate::monitor_refresh::in_x11_only_session() {
        return None;
    }
    let (stop, run_log) = (Arc::clone(stop), Arc::clone(log));
    spawn("dsa-monitor-refresh", log, move || {
        if let Err(why) = crate::monitor_refresh::follow_x11(stop, &*run_log) {
            run_log(&format!(
                "display: the monitors' refresh rate is not followed, so Android keeps the \
                 rate it booted with: {why}"
            ));
        }
    })
}

/// Which followers of the local API to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Followers {
    pub location: bool,
    pub print: bool,
    pub links: bool,
    pub settings: bool,
    /// Speech synthesis, speech recognition and spell checking for Android.
    pub language: bool,
    /// The address lookups of the apps in Android.
    pub geocoding: bool,
    /// What the apps in Android share with the PC.
    pub share: bool,
}

impl Default for Followers {
    fn default() -> Followers {
        Followers {
            location: true,
            print: true,
            links: true,
            settings: true,
            language: true,
            geocoding: true,
            share: true,
        }
    }
}

/// Follows the local API for the devices it carries (the location, print jobs, web links, the
/// user's settings, speech and spelling, address lookups and shares) until `stop`, each on a
/// thread of its own with its own connection. `socket` is the local API's, whose appearance
/// says the service listens again.
pub fn start_followers(
    connect: ConnectorFactory,
    socket: std::path::PathBuf,
    which: Followers,
    stop: &Stop,
    log: &Log,
) -> Vec<JoinHandle<()>> {
    let mut threads = Vec::new();
    if which.location {
        let (connector, starts, stop, log) =
            (connect(), starts(&socket), stop.clone(), Arc::clone(log));
        threads.extend(spawn("dsa-location", &Arc::clone(&log), move || {
            location::follow(connector, starts, stop, log)
        }));
    }
    if which.print {
        let (connector, starts, stop, log) =
            (connect(), starts(&socket), stop.clone(), Arc::clone(log));
        threads.extend(spawn("dsa-print", &Arc::clone(&log), move || {
            let printer: Arc<dyn print::Printer> = Arc::new(print::DesktopPrinter);
            print::serve(connector, starts, printer, stop, log)
        }));
    }
    if which.links {
        let (connector, starts, stop, log) =
            (connect(), starts(&socket), stop.clone(), Arc::clone(log));
        threads.extend(spawn("dsa-links", &Arc::clone(&log), move || {
            links::follow(connector, starts, &mut links::XdgOpener, stop, log)
        }));
    }
    if which.settings {
        let (connector, stop, log) = (connect(), stop.clone(), Arc::clone(log));
        let socket = socket.clone();
        threads.extend(spawn("dsa-settings", &Arc::clone(&log), move || {
            settings::follow(connector, socket, stop, log)
        }));
    }
    if which.language {
        let (connector, starts, stop, log) =
            (connect(), starts(&socket), stop.clone(), Arc::clone(log));
        threads.extend(spawn("dsa-language", &Arc::clone(&log), move || {
            language::serve(connector, starts, stop, log)
        }));
    }
    if which.geocoding {
        let (connector, starts, stop, log) =
            (connect(), starts(&socket), stop.clone(), Arc::clone(log));
        threads.extend(spawn("dsa-geocode", &Arc::clone(&log), move || {
            dsa_host_core::geocode::serve_follower(connector, starts, stop, log)
        }));
    }
    if which.share {
        let (connector, starts, stop, log) =
            (connect(), starts(&socket), stop.clone(), Arc::clone(log));
        threads.extend(spawn("dsa-share", &Arc::clone(&log), move || {
            share::serve(connector, starts, stop, log)
        }));
    }
    threads
}
