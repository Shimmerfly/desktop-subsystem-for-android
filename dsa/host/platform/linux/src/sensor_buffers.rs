//! The service's sensor buffer lender: sets up an IIO sensor's buffer, which only root may
//! do, and hands its device node to the user's device lender, which waits on it for each new
//! reading ([`crate::iio_scan`] says why a buffer is the only place the kernel tells of one).
//!
//! It listens on its own socket beside the local API's (`sensors.sock` in the same folder),
//! because the answer carries a file descriptor (`SCM_RIGHTS`). A connection asks for one
//! device and its scan elements (`OpenSensorBuffer`). The service checks the names, opens the
//! device node (the kernel lets one program have it open at a time, so a buffer
//! iio-sensor-proxy reads is refused rather than taken), turns off every scan element the
//! request does not name, sets the device's own trigger where none is set, the rate where the
//! device has one, a watermark of one sample, and turns the buffer on. Then it sends the node
//! and sleeps on the connection: a new rate (`SetSensorBufferRate`) is written, and the end of
//! the connection turns the buffer off, so the sensor powers down as soon as no app listens.
//!
//! Every user may ask, as every user may use the local API: an IIO sensor holds nothing of
//! one user's, and iio-sensor-proxy lends the same sensors to every desktop session.

use std::fs;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use dsa_host_unix::fd_frames::FdConnection;
use dsa_protocol::host_api::types::{
    envelope::Body, Envelope, OpenSensorBuffer, Role, SensorBufferOpened, SensorBufferRefused,
};
use dsa_transport::{Connection, TransportError};

/// Where the kernel lists its IIO devices and triggers.
pub const IIO_DEVICES: &str = "/sys/bus/iio/devices";

/// Where their device nodes are.
pub const DEVICE_NODES: &str = "/dev";

/// How long a client has to send its Hello and its request.
const REQUEST_TIME: Duration = Duration::from_secs(5);

/// The lender's socket beside the local API's socket `api`.
pub fn socket_beside(api: &Path) -> PathBuf {
    api.with_file_name("sensors.sock")
}

/// Whether `name` is an IIO device's folder name: "iio:device" and its number.
pub fn valid_device(name: &str) -> bool {
    name.strip_prefix("iio:device")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `name` is a scan element an input channel may have: "in_", then lower-case
/// letters, digits and underscores, so it names a file in the scan folder and nothing else.
pub fn valid_channel(name: &str) -> bool {
    name.len() > 3
        && name.starts_with("in_")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The buffer's control folder: `buffer0` on current kernels, `buffer` on older ones.
fn control_dir(device: &Path) -> PathBuf {
    let current = device.join("buffer0");
    if current.join("enable").exists() {
        current
    } else {
        device.join("buffer")
    }
}

fn write(path: &Path, value: &str) -> io::Result<()> {
    fs::write(path, value)
}

fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|t| t.trim().to_string())
}

/// The sampling frequency files a device may have for `channels`: the shared one and each
/// channel type's (`in_magn_sampling_frequency` for `in_magn_x`).
fn frequency_files(device: &Path, channels: &[String]) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = channels
        .iter()
        .map(|c| {
            let of_type = c
                .trim_end_matches(|ch: char| ch.is_ascii_digit())
                .trim_end_matches("_x")
                .trim_end_matches("_y")
                .trim_end_matches("_z");
            device.join(format!("{of_type}_sampling_frequency"))
        })
        .chain(std::iter::once(device.join("sampling_frequency")))
        .filter(|p| p.exists())
        .collect();
    files.dedup();
    files
}

/// Hertz for an interval in microseconds, as IIO's fixed-point text.
pub fn frequency_text(interval_us: u32) -> Option<String> {
    (interval_us > 0).then(|| format!("{:.3}", 1_000_000.0 / f64::from(interval_us)))
}

/// A buffer that is on. Dropping it turns the buffer off.
#[derive(Debug)]
pub struct Lent {
    enable: PathBuf,
    frequencies: Vec<PathBuf>,
}

impl Lent {
    /// Writes a new rate where the device has one; a device without one keeps its own.
    pub fn set_rate(&self, interval_us: u32) {
        if let Some(text) = frequency_text(interval_us) {
            for file in &self.frequencies {
                let _ = write(file, &text);
            }
        }
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        let _ = write(&self.enable, "0");
    }
}

/// Sets up the buffer the request names, under the IIO folder `devices` and the node folder
/// `nodes`, and returns the open node and the buffer that is on.
pub fn set_up(
    devices: &Path,
    nodes: &Path,
    request: &OpenSensorBuffer,
) -> Result<(OwnedFd, Lent), String> {
    let name = &request.device;
    if !valid_device(name) {
        return Err(format!("{name:?} is not an IIO device"));
    }
    if request.channels.is_empty() {
        return Err("no scan element was asked for".into());
    }
    if let Some(bad) = request.channels.iter().find(|c| !valid_channel(c)) {
        return Err(format!("{bad:?} is not an input channel's scan element"));
    }
    let device = devices.join(name);
    let scan = crate::iio_scan::scan_dir(&device)
        .ok_or_else(|| format!("{name} has no buffer, so the kernel cannot report its changes"))?;
    for channel in &request.channels {
        if !scan.join(format!("{channel}_en")).exists() {
            return Err(format!("{name} cannot buffer {channel}"));
        }
    }
    let control = control_dir(&device);
    let enable = control.join("enable");
    if read(&enable).as_deref() == Some("1") {
        return Err(format!(
            "another program reads {name}'s buffer (iio-sensor-proxy, for one)"
        ));
    }
    // The kernel lets one program at a time have the node open; that is the claim.
    let node: OwnedFd = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(nodes.join(name))
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::EBUSY) {
                format!("another program has {name} open")
            } else {
                format!("cannot open {name}'s device node: {e}")
            }
        })?
        .into();
    let entries =
        fs::read_dir(&scan).map_err(|e| format!("cannot list {name}'s scan elements: {e}"))?;
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(element) = file.to_str().and_then(|f| f.strip_suffix("_en")) else {
            continue;
        };
        let on = request.channels.iter().any(|c| c == element);
        write(&entry.path(), if on { "1" } else { "0" })
            .map_err(|e| format!("cannot choose {name}'s scan element {element}: {e}"))?;
    }
    // A device that brings its own trigger (a HID sensor hub's is "<name>-dev<N>") is given it
    // when none is set; one with a trigger already set keeps it.
    let current = device.join("trigger").join("current_trigger");
    if current.exists() && read(&current).unwrap_or_default().is_empty() {
        if let Some(own) = own_trigger(devices, &device) {
            write(&current, &own).map_err(|e| format!("cannot give {name} its trigger: {e}"))?;
        }
    }
    let lent = Lent {
        enable: enable.clone(),
        frequencies: frequency_files(&device, &request.channels),
    };
    lent.set_rate(request.interval_us);
    let watermark = control.join("watermark");
    if watermark.exists() {
        let _ = write(&watermark, "1");
    }
    write(&enable, "1").map_err(|e| format!("{name}'s buffer did not start: {e}"))?;
    Ok((node, lent))
}

/// The device's own trigger, by the name its driver gives it: the device's name, "-dev" and
/// its number.
fn own_trigger(devices: &Path, device: &Path) -> Option<String> {
    let name = read(&device.join("name"))?;
    let number = device
        .file_name()?
        .to_str()?
        .strip_prefix("iio:device")?
        .to_string();
    let wanted = format!("{name}-dev{number}");
    fs::read_dir(devices)
        .ok()?
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("trigger"))
        })
        .filter_map(|e| read(&e.path().join("name")))
        .find(|n| *n == wanted)
}

fn refuse(connection: &mut FdConnection, detail: String) {
    let _ = dsa_protocol::host_api::send(
        connection,
        Body::SensorBufferRefused(SensorBufferRefused { detail }),
    );
}

/// Serves one connection: the handshake, the request, the node, then the rate until the end.
fn lend(stream: UnixStream, build: &str) {
    let Ok(mut connection) = FdConnection::new(stream) else {
        return;
    };
    let hello = dsa_protocol::host_api::local_hello(Role::Service, build);
    if dsa_protocol::host_api::service_accept(&mut connection, &hello, REQUEST_TIME).is_err() {
        return;
    }
    let request = match connection
        .recv(Some(REQUEST_TIME))
        .ok()
        .and_then(|frame| dsa_protocol::host_api::decode(&frame).ok())
    {
        Some(Envelope {
            body: Some(Body::OpenSensorBuffer(request)),
        }) => request,
        _ => {
            refuse(
                &mut connection,
                "the first request was not OpenSensorBuffer".into(),
            );
            return;
        }
    };
    let (node, lent) = match set_up(Path::new(IIO_DEVICES), Path::new(DEVICE_NODES), &request) {
        Ok(set) => set,
        Err(detail) => {
            refuse(&mut connection, detail);
            return;
        }
    };
    let opened = dsa_protocol::host_api::encode(&Envelope {
        body: Some(Body::SensorBufferOpened(SensorBufferOpened {})),
    });
    if connection
        .sender()
        .send_with_fds(&opened, &[node.as_fd()])
        .is_err()
    {
        return;
    }
    // The service keeps no copy: the lender's is the only one.
    drop(node);
    loop {
        match connection.recv(None) {
            Ok(frame) => {
                if let Ok(Envelope {
                    body: Some(Body::SetSensorBufferRate(rate)),
                }) = dsa_protocol::host_api::decode(&frame)
                {
                    lent.set_rate(rate.interval_us);
                }
            }
            Err(TransportError::Timeout) => {}
            Err(_) => break,
        }
    }
    // The lender is gone: `lent` turns the buffer off.
}

/// Listens on `path` and lends buffers on a thread of their own for as long as the service
/// runs; each connection has its thread, which sleeps on its socket.
pub fn serve(path: &Path, build: &str) -> Result<(), String> {
    use std::os::unix::fs::FileTypeExt;
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
        let _ = fs::remove_file(path);
    }
    let listener =
        UnixListener::bind(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o666))
        .map_err(|e| format!("opening {} to every user: {e}", path.display()))?;
    let build = build.to_string();
    thread::Builder::new()
        .name("dsa-sensor-buffers".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let build = build.clone();
                let _ = thread::Builder::new()
                    .name("dsa-sensor-buffer".into())
                    .spawn(move || lend(stream, &build));
            }
        })
        .map(|_| ())
        .map_err(|e| format!("starting the sensor buffer lender: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dsa-sensor-buffers-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A HID hinge sensor as the kernel shows it: three angle channels and a timestamp, a
    /// buffer that is off, a trigger of its own not yet set, and a sampling frequency.
    fn hinge(root: &Path) -> (PathBuf, PathBuf) {
        let devices = root.join("sys");
        let nodes = root.join("dev");
        let device = devices.join("iio:device3");
        for dir in [
            device.join("scan_elements"),
            device.join("buffer0"),
            device.join("trigger"),
            devices.join("trigger2"),
            nodes.clone(),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        for (file, text) in [
            ("name", "hinge\n"),
            ("scan_elements/in_angl0_en", "0\n"),
            ("scan_elements/in_angl1_en", "1\n"),
            ("scan_elements/in_angl2_en", "1\n"),
            ("scan_elements/in_timestamp_en", "1\n"),
            ("buffer0/enable", "0\n"),
            ("buffer0/watermark", "4\n"),
            ("trigger/current_trigger", "\n"),
            ("in_angl_sampling_frequency", "0\n"),
        ] {
            fs::write(device.join(file), text).unwrap();
        }
        fs::write(devices.join("trigger2/name"), "hinge-dev3\n").unwrap();
        fs::write(nodes.join("iio:device3"), b"").unwrap();
        (devices, nodes)
    }

    fn request(channels: &[&str], interval_us: u32) -> OpenSensorBuffer {
        OpenSensorBuffer {
            device: "iio:device3".into(),
            channels: channels.iter().map(|c| (*c).to_string()).collect(),
            interval_us,
        }
    }

    #[test]
    fn fr26_the_service_turns_on_only_the_scan_elements_asked_for_and_its_own_trigger() {
        let root = scratch("set-up");
        let (devices, nodes) = hinge(&root);
        let device = devices.join("iio:device3");
        let (_node, lent) = set_up(&devices, &nodes, &request(&["in_angl0"], 100_000)).unwrap();
        let text = |file: &str| read(&device.join(file)).unwrap();
        assert_eq!(text("scan_elements/in_angl0_en"), "1");
        assert_eq!(text("scan_elements/in_angl1_en"), "0");
        assert_eq!(text("scan_elements/in_angl2_en"), "0");
        assert_eq!(text("scan_elements/in_timestamp_en"), "0");
        assert_eq!(text("trigger/current_trigger"), "hinge-dev3");
        assert_eq!(text("in_angl_sampling_frequency"), "10.000");
        assert_eq!(text("buffer0/watermark"), "1");
        assert_eq!(text("buffer0/enable"), "1");
        lent.set_rate(20_000);
        assert_eq!(text("in_angl_sampling_frequency"), "50.000");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn nfr3_the_buffer_goes_off_when_the_lender_lets_it_go() {
        let root = scratch("off");
        let (devices, nodes) = hinge(&root);
        let (_node, lent) = set_up(&devices, &nodes, &request(&["in_angl0"], 0)).unwrap();
        let enable = devices.join("iio:device3/buffer0/enable");
        assert_eq!(read(&enable).as_deref(), Some("1"));
        drop(lent);
        assert_eq!(read(&enable).as_deref(), Some("0"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fr26_the_service_refuses_what_is_not_a_free_iio_buffer() {
        let root = scratch("refuse");
        let (devices, nodes) = hinge(&root);
        let bad_device = OpenSensorBuffer {
            device: "../../etc".into(),
            ..request(&["in_angl0"], 0)
        };
        assert!(set_up(&devices, &nodes, &bad_device).is_err());
        assert!(set_up(&devices, &nodes, &request(&["in_angl0/../x"], 0)).is_err());
        assert!(set_up(&devices, &nodes, &request(&[], 0)).is_err());
        assert!(set_up(&devices, &nodes, &request(&["in_magn_x"], 0)).is_err());
        // Another program's buffer is not taken.
        fs::write(devices.join("iio:device3/buffer0/enable"), "1\n").unwrap();
        let err = set_up(&devices, &nodes, &request(&["in_angl0"], 0)).unwrap_err();
        assert!(err.contains("another program"), "{err}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fr26_names_are_checked_before_any_file_is_touched() {
        assert!(valid_device("iio:device0"));
        assert!(valid_device("iio:device12"));
        assert!(!valid_device("iio:device"));
        assert!(!valid_device("iio:device1/../x"));
        assert!(!valid_device("trigger0"));
        assert!(valid_channel("in_magn_x"));
        assert!(valid_channel("in_angl0"));
        assert!(!valid_channel("in_"));
        assert!(!valid_channel("out_voltage0"));
        assert!(!valid_channel("in_Magn"));
        assert!(!valid_channel("in_x/../y"));
        assert_eq!(frequency_text(0), None);
        assert_eq!(frequency_text(4_000).as_deref(), Some("250.000"));
        assert_eq!(
            socket_beside(Path::new("/run/dsa/host.sock")),
            PathBuf::from("/run/dsa/sensors.sock")
        );
    }
}
