//! Every vsock port the host and the guest talk on, and which side of the host owns each.
//!
//! A host that can limit who may listen on or dial a port of the guest's VM (Hyper-V sockets
//! on Windows take a security descriptor per service) builds that limit from this table, so
//! the rule "which process may use which port" lives once and every host follows it. A port
//! the table does not name is the service's alone: a host denies it to the user's session.

use crate::adb_bridge::GUEST_ADB_PORT;
use crate::audio::AUDIO_PORT;
use crate::camera::CAMERA_PORT;
use crate::compositor::{GRAPHICS_COMMAND_PORT, GRAPHICS_PROCESS_PIPE_PORT};
use crate::dns::DNS_PORT;
use crate::file_share::{ANDROID_FILES_PORT, SHARE_PORT};
use crate::keymint_root::KEYMINT_PORT;
use crate::sensors::SENSOR_PORT;
use crate::video::VIDEO_PORT;

/// Who uses one end of a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortUser {
    /// The host's privileged service, which creates the VM. On Windows, SYSTEM.
    Service,
    /// The user the VM runs for, in their session: the window manager and its graphics
    /// renderer.
    UserSession,
    /// The guest, Android in the VM.
    Guest,
}

/// One vsock port: who listens on it and who dials it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VsockPort {
    pub port: u32,
    /// What the port carries, for logs and documentation.
    pub purpose: &'static str,
    /// The side that listens (binds) on the port.
    pub listener: PortUser,
    /// The side that dials (connects to) the port.
    pub dialer: PortUser,
}

impl VsockPort {
    const fn host_listens(port: u32, purpose: &'static str, listener: PortUser) -> VsockPort {
        VsockPort {
            port,
            purpose,
            listener,
            dialer: PortUser::Guest,
        }
    }

    const fn guest_listens(port: u32, purpose: &'static str, dialer: PortUser) -> VsockPort {
        VsockPort {
            port,
            purpose,
            listener: PortUser::Guest,
            dialer,
        }
    }

    /// Whether `user` on the host may listen on this port.
    pub fn host_may_listen(&self, user: PortUser) -> bool {
        // The service may always listen: it owns the VM, and a port it does not serve is
        // one nobody else may take either.
        user == PortUser::Service || self.listener == user
    }

    /// Whether `user` on the host may dial this port of the guest.
    pub fn host_may_dial(&self, user: PortUser) -> bool {
        self.listener == PortUser::Guest && self.dialer == user
    }
}

/// The number of ports in [`vsock_ports`].
pub const VSOCK_PORT_COUNT: usize = 13;

/// Every vsock port of the guest's VM. `control_port` and `log_port` are the host
/// configuration's, which a test may move; the others are fixed.
pub fn vsock_ports(control_port: u32, log_port: u32) -> [VsockPort; VSOCK_PORT_COUNT] {
    use PortUser::{Service, UserSession};
    [
        VsockPort::host_listens(control_port, "control channel", Service),
        VsockPort::host_listens(log_port, "Android's log and diagnostics", Service),
        VsockPort::host_listens(SHARE_PORT, "file server of the shared folders", Service),
        VsockPort::host_listens(KEYMINT_PORT, "KeyMint root key", Service),
        VsockPort::host_listens(DNS_PORT, "DNS queries", Service),
        VsockPort::host_listens(
            GRAPHICS_COMMAND_PORT,
            "graphics command stream",
            UserSession,
        ),
        VsockPort::host_listens(
            GRAPHICS_PROCESS_PIPE_PORT,
            "graphics process pipe",
            UserSession,
        ),
        VsockPort::host_listens(AUDIO_PORT, "audio", UserSession),
        VsockPort::host_listens(VIDEO_PORT, "video decoding", UserSession),
        VsockPort::host_listens(CAMERA_PORT, "camera", UserSession),
        VsockPort::host_listens(SENSOR_PORT, "sensors", UserSession),
        VsockPort::guest_listens(GUEST_ADB_PORT, "adb (developer mode)", Service),
        VsockPort::guest_listens(ANDROID_FILES_PORT, "Android's shared storage", Service),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_config::{default_control_port, default_log_port};

    fn ports() -> [VsockPort; VSOCK_PORT_COUNT] {
        vsock_ports(default_control_port(), default_log_port())
    }

    fn port(number: u32) -> VsockPort {
        ports()
            .into_iter()
            .find(|p| p.port == number)
            .unwrap_or_else(|| panic!("port {number} is not in the table"))
    }

    #[test]
    fn pr1_every_port_appears_once() {
        let mut numbers: Vec<u32> = ports().iter().map(|p| p.port).collect();
        numbers.sort_unstable();
        numbers.dedup();
        assert_eq!(numbers.len(), VSOCK_PORT_COUNT);
    }

    #[test]
    fn pr1_the_service_alone_listens_on_its_ports() {
        for number in [5000, 5001, SHARE_PORT, KEYMINT_PORT, DNS_PORT] {
            let p = port(number);
            assert!(p.host_may_listen(PortUser::Service), "{number}");
            assert!(!p.host_may_listen(PortUser::UserSession), "{number}");
            assert_eq!(p.dialer, PortUser::Guest, "{number}");
        }
    }

    #[test]
    fn pr1_the_window_manager_and_renderer_listen_on_theirs() {
        for number in [
            GRAPHICS_COMMAND_PORT,
            GRAPHICS_PROCESS_PIPE_PORT,
            AUDIO_PORT,
            VIDEO_PORT,
            CAMERA_PORT,
            SENSOR_PORT,
        ] {
            let p = port(number);
            assert!(p.host_may_listen(PortUser::UserSession), "{number}");
            assert!(p.host_may_listen(PortUser::Service), "{number}");
            assert!(!p.host_may_dial(PortUser::UserSession), "{number}");
            assert!(!p.host_may_dial(PortUser::Service), "{number}");
        }
    }

    #[test]
    fn pr1_only_the_service_dials_the_guests_ports() {
        for number in [GUEST_ADB_PORT, ANDROID_FILES_PORT] {
            let p = port(number);
            assert!(p.host_may_dial(PortUser::Service), "{number}");
            assert!(!p.host_may_dial(PortUser::UserSession), "{number}");
            assert!(!p.host_may_listen(PortUser::UserSession), "{number}");
        }
    }

    #[test]
    fn pr1_a_moved_control_or_log_port_moves_in_the_table() {
        let moved = vsock_ports(6000, 6001);
        assert!(moved
            .iter()
            .any(|p| p.port == 6000 && p.listener == PortUser::Service));
        assert!(moved
            .iter()
            .any(|p| p.port == 6001 && p.listener == PortUser::Service));
        assert!(!moved.iter().any(|p| p.port == 5000 || p.port == 5001));
    }
}
