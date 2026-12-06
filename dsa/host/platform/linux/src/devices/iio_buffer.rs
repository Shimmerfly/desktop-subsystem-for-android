//! An IIO sensor's buffer: the kernel's way of telling a program of each new reading.
//!
//! A channel's sysfs file (`in_magn_x_raw`) is read when a program asks: the kernel never
//! signals a change on it (`iio_read_channel_info` in drivers/iio/industrialio-core.c formats
//! the driver's value and nothing more). The buffer is the one place a reading arrives by
//! itself: the driver pushes a sample when the device reports one (a HID sensor hub reports
//! on change, past the sensitivity it is given), and `poll` on `/dev/iio:deviceN` wakes the
//! reader when a sample is there (`iio_buffer_poll`, with a watermark of one sample by
//! default). A thread that waits there sleeps until the sensor has something new.
//!
//! Setting a buffer up writes files only root may write (its scan elements, its trigger,
//! `buffer/enable`), and the device node is root's alone, so the service does that and hands
//! the open node to the user's lender ([`crate::sensor_buffers`], over
//! [`LENDER_SOCKET`]). This module is the lender's half: asking the service for the node.
//! How a sample is laid out is [`crate::iio_scan`].

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use dsa_host_unix::fd_frames::FdConnection;
use dsa_protocol::host_api::types::{envelope::Body, Envelope, OpenSensorBuffer, Role};
use dsa_transport::Connection;

/// Where the service lends sensor buffers.
pub const LENDER_SOCKET: &str = "/run/dsa/sensors.sock";

/// How long the service has to answer.
const ANSWER_TIME: Duration = Duration::from_secs(5);

/// A buffer the service has lent: the device node, open for reading, and the connection whose
/// end turns the buffer off.
pub struct LentBuffer {
    pub node: OwnedFd,
    pub connection: FdConnection,
}

/// What the service said to a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LendAnswer {
    Opened,
    Refused(String),
    Unexpected,
}

/// What a frame from the service says.
pub fn lend_answer(frame: &[u8]) -> LendAnswer {
    match dsa_protocol::host_api::decode(frame) {
        Ok(Envelope {
            body: Some(Body::SensorBufferOpened(_)),
        }) => LendAnswer::Opened,
        Ok(Envelope {
            body: Some(Body::SensorBufferRefused(refused)),
        }) => LendAnswer::Refused(refused.detail),
        _ => LendAnswer::Unexpected,
    }
}

/// The request for the device folder `device` and its scan elements `channels`.
pub fn open_request(device: &Path, channels: &[&str], interval: Duration) -> Option<Body> {
    let name = device.file_name()?.to_str()?.to_string();
    Some(Body::OpenSensorBuffer(OpenSensorBuffer {
        device: name,
        channels: channels.iter().map(|c| (*c).to_string()).collect(),
        interval_us: interval_us(interval),
    }))
}

/// An interval as the service takes it, at least a microsecond.
pub fn interval_us(interval: Duration) -> u32 {
    interval.as_micros().clamp(1, u128::from(u32::MAX)) as u32
}

/// Asks the service at `socket` for the buffer of `device` with `channels` enabled.
pub fn borrow(
    socket: &Path,
    device: &Path,
    channels: &[&str],
    interval: Duration,
) -> Result<LentBuffer, String> {
    let request = open_request(device, channels, interval)
        .ok_or_else(|| format!("{} is not an IIO device", device.display()))?;
    let stream = UnixStream::connect(socket)
        .map_err(|e| format!("cannot reach the service at {}: {e}", socket.display()))?;
    let mut connection =
        FdConnection::new(stream).map_err(|e| format!("cannot use the service's socket: {e}"))?;
    let hello = dsa_protocol::host_api::local_hello(Role::Client, crate::VERSION);
    dsa_protocol::host_api::client_connect(&mut connection, &hello, ANSWER_TIME)
        .map_err(|e| format!("the service did not take the connection: {e:?}"))?;
    dsa_protocol::host_api::send(&mut connection, request)
        .map_err(|e| format!("cannot ask the service: {e:?}"))?;
    let frame = connection
        .recv(Some(ANSWER_TIME))
        .map_err(|e| format!("the service did not answer: {e:?}"))?;
    match lend_answer(&frame) {
        LendAnswer::Opened => {
            let node = connection
                .fds()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
                .ok_or("the service said the buffer is open but sent no device node")?;
            Ok(LentBuffer { node, connection })
        }
        LendAnswer::Refused(detail) => Err(detail),
        LendAnswer::Unexpected => Err("the service answered with something else".into()),
    }
}

/// Asks for a new rate on a lent buffer.
pub fn set_rate(connection: &mut FdConnection, interval: Duration) -> Result<(), String> {
    use dsa_protocol::host_api::types::SetSensorBufferRate;
    dsa_protocol::host_api::send(
        connection,
        Body::SetSensorBufferRate(SetSensorBufferRate {
            interval_us: interval_us(interval),
        }),
    )
    .map_err(|e| format!("cannot tell the service the new rate: {e:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr26_the_lender_finds_the_service_beside_the_local_api() {
        assert_eq!(
            Path::new(LENDER_SOCKET),
            crate::sensor_buffers::socket_beside(Path::new(crate::config::DEFAULT_SOCKET))
        );
    }

    #[test]
    fn fr26_the_lender_asks_for_the_device_by_its_folder_name() {
        let body = open_request(
            Path::new("/sys/bus/iio/devices/iio:device3"),
            &["in_angl0"],
            Duration::from_millis(100),
        )
        .unwrap();
        let Body::OpenSensorBuffer(request) = body else {
            panic!("not a request");
        };
        assert_eq!(request.device, "iio:device3");
        assert_eq!(request.channels, vec!["in_angl0".to_string()]);
        assert_eq!(request.interval_us, 100_000);
        assert_eq!(interval_us(Duration::ZERO), 1);
    }
}
