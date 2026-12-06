//! A game controller's evdev buttons and axes as the guest's gamepad state.
//!
//! The kernel's gamepad drivers report the standard layout (`BTN_SOUTH` for A, `ABS_X` for
//! the left stick, `ABS_Z` for the left trigger, a hat for the d-pad on most controllers and
//! `BTN_DPAD_*` on a few). Each axis has its own range, which the device states; this scales
//! it to the guest's.

use dsa_host_core::gamepads::{buttons, GamepadDetails, GamepadLink, GamepadState};

/// The evdev codes a gamepad reports.
pub mod codes {
    pub const BTN_SOUTH: u16 = 0x130;
    pub const BTN_EAST: u16 = 0x131;
    pub const BTN_NORTH: u16 = 0x133;
    pub const BTN_WEST: u16 = 0x134;
    pub const BTN_TL: u16 = 0x136;
    pub const BTN_TR: u16 = 0x137;
    pub const BTN_TL2: u16 = 0x138;
    pub const BTN_TR2: u16 = 0x139;
    pub const BTN_SELECT: u16 = 0x13a;
    pub const BTN_START: u16 = 0x13b;
    pub const BTN_MODE: u16 = 0x13c;
    pub const BTN_THUMBL: u16 = 0x13d;
    pub const BTN_THUMBR: u16 = 0x13e;
    pub const BTN_DPAD_UP: u16 = 0x220;
    pub const BTN_DPAD_DOWN: u16 = 0x221;
    pub const BTN_DPAD_LEFT: u16 = 0x222;
    pub const BTN_DPAD_RIGHT: u16 = 0x223;

    pub const ABS_X: u16 = 0x00;
    pub const ABS_Y: u16 = 0x01;
    pub const ABS_Z: u16 = 0x02;
    pub const ABS_RX: u16 = 0x03;
    pub const ABS_RY: u16 = 0x04;
    pub const ABS_RZ: u16 = 0x05;
    pub const ABS_GAS: u16 = 0x09;
    pub const ABS_BRAKE: u16 = 0x0a;
    pub const ABS_HAT0X: u16 = 0x10;
    pub const ABS_HAT0Y: u16 = 0x11;
}

/// The guest's button for an evdev button code.
pub fn button_bit(code: u16) -> Option<u32> {
    use codes::*;
    Some(match code {
        BTN_SOUTH => buttons::A,
        BTN_EAST => buttons::B,
        BTN_NORTH => buttons::Y,
        BTN_WEST => buttons::X,
        BTN_TL => buttons::LEFT_SHOULDER,
        BTN_TR => buttons::RIGHT_SHOULDER,
        BTN_SELECT => buttons::BACK,
        BTN_START => buttons::START,
        BTN_MODE => buttons::GUIDE,
        BTN_THUMBL => buttons::LEFT_THUMB,
        BTN_THUMBR => buttons::RIGHT_THUMB,
        BTN_DPAD_UP => buttons::DPAD_UP,
        BTN_DPAD_DOWN => buttons::DPAD_DOWN,
        BTN_DPAD_LEFT => buttons::DPAD_LEFT,
        BTN_DPAD_RIGHT => buttons::DPAD_RIGHT,
        _ => return None,
    })
}

/// An axis's range as the device states it (`EVIOCGABS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AxisRange {
    pub minimum: i32,
    pub maximum: i32,
}

impl AxisRange {
    /// `value` on a stick, from -32768 to 32767.
    pub fn stick(&self, value: i32) -> i16 {
        let span = i64::from(self.maximum) - i64::from(self.minimum);
        if span <= 0 {
            return 0;
        }
        let offset = i64::from(value.clamp(self.minimum, self.maximum)) - i64::from(self.minimum);
        (offset * 65535 / span - 32768) as i16
    }

    /// `value` on a trigger, from 0 to 255.
    pub fn trigger(&self, value: i32) -> u8 {
        let span = i64::from(self.maximum) - i64::from(self.minimum);
        if span <= 0 {
            return 0;
        }
        let offset = i64::from(value.clamp(self.minimum, self.maximum)) - i64::from(self.minimum);
        (offset * 255 / span) as u8
    }
}

/// What a controller reports at one moment: the evdev buttons held, and each axis's value
/// with its range.
#[derive(Debug, Clone, Default)]
pub struct RawPad {
    pub held: Vec<u16>,
    pub axes: Vec<(u16, i32, AxisRange)>,
}

/// The guest's state for what a controller reports. A trigger that only has a button
/// (`BTN_TL2`) reads as fully pressed while it is held.
pub fn state(pad_id: u32, raw: &RawPad) -> GamepadState {
    use codes::*;
    let mut state = GamepadState {
        pad_id,
        ..GamepadState::default()
    };
    for code in &raw.held {
        if let Some(bit) = button_bit(*code) {
            state.buttons |= bit;
        }
        match *code {
            BTN_TL2 => state.left_trigger = 255,
            BTN_TR2 => state.right_trigger = 255,
            _ => {}
        }
    }
    for (code, value, range) in &raw.axes {
        match *code {
            ABS_X => state.left_x = range.stick(*value),
            ABS_Y => state.left_y = range.stick(*value),
            ABS_RX => state.right_x = range.stick(*value),
            ABS_RY => state.right_y = range.stick(*value),
            ABS_Z | ABS_BRAKE => state.left_trigger = range.trigger(*value),
            ABS_RZ | ABS_GAS => state.right_trigger = range.trigger(*value),
            ABS_HAT0X if *value < 0 => state.buttons |= buttons::DPAD_LEFT,
            ABS_HAT0X if *value > 0 => state.buttons |= buttons::DPAD_RIGHT,
            ABS_HAT0Y if *value < 0 => state.buttons |= buttons::DPAD_UP,
            ABS_HAT0Y if *value > 0 => state.buttons |= buttons::DPAD_DOWN,
            _ => {}
        }
    }
    state
}

/// Whether a device with these capabilities is a game controller: it has the south face
/// button and a stick. A keyboard or a mouse has neither.
pub fn is_gamepad(has_south_button: bool, has_left_stick: bool) -> bool {
    has_south_button && has_left_stick
}

/// The kernel's bus types (`BUS_*` of `struct input_id`) that say how a controller is linked.
pub mod bus {
    pub const USB: u16 = 0x03;
    pub const BLUETOOTH: u16 = 0x05;
}

/// How a controller on the kernel's bus `bustype` is linked to the computer.
pub fn link_of_bus(bustype: u16) -> GamepadLink {
    match bustype {
        bus::USB => GamepadLink::Wired,
        bus::BLUETOOTH => GamepadLink::Bluetooth,
        _ => GamepadLink::Unknown,
    }
}

/// The key that names a controller for the user's choice on the Games page: its unique
/// identifier (a Bluetooth controller's address) when the kernel knows one, so the choice
/// stays when it comes back, else where it is plugged in, else its USB IDs.
pub fn key_of(uniq: &str, phys: &str, vendor: u16, product: u16) -> String {
    let uniq = uniq.trim();
    let phys = phys.trim();
    if !uniq.is_empty() {
        format!("evdev:{uniq}")
    } else if !phys.is_empty() {
        format!("evdev:{phys}")
    } else {
        format!("evdev:{vendor:04x}:{product:04x}")
    }
}

/// What the Games page shows of a controller the kernel reads.
pub fn details(
    uniq: &str,
    phys: &str,
    ids: (u16, u16, u16),
    battery_percent: Option<u8>,
) -> GamepadDetails {
    let (bustype, vendor, product) = ids;
    GamepadDetails {
        key: key_of(uniq, phys, vendor, product),
        interface_name: "evdev".into(),
        link: link_of_bus(bustype),
        battery_percent,
    }
}

/// A battery's charge from a power supply's `capacity` file, in percent.
pub fn battery_of(capacity: &str) -> Option<u8> {
    capacity
        .trim()
        .parse::<u32>()
        .ok()
        .map(|percent| percent.min(100) as u8)
}

/// Whether a file of `/dev/input` is a device's event node (`event0`, `event12`).
pub fn is_event_node(name: &str) -> bool {
    name.strip_prefix("event")
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether a kernel uevent (its `KEY=value` lines, NUL separated) says a power supply
/// changed: a controller's battery, which the Games page shows.
pub fn is_power_supply_uevent(message: &[u8]) -> bool {
    message
        .split(|byte| *byte == 0)
        .any(|field| field == b"SUBSYSTEM=power_supply")
}

/// The events of one `read` of an evdev device: whether a report ended in them (`SYN_REPORT`,
/// or `SYN_DROPPED` after which the state is read whole), from the bytes of whole
/// `struct input_event`s of `size` bytes, whose type and code sit at `size - 8`.
pub fn ends_report(bytes: &[u8], size: usize) -> bool {
    const EV_SYN: u16 = 0x00;
    const SYN_REPORT: u16 = 0;
    const SYN_DROPPED: u16 = 3;
    if size < 8 {
        return false;
    }
    bytes.chunks_exact(size).any(|event| {
        let at = size - 8;
        let kind = u16::from_ne_bytes([event[at], event[at + 1]]);
        let code = u16::from_ne_bytes([event[at + 2], event[at + 3]]);
        kind == EV_SYN && (code == SYN_REPORT || code == SYN_DROPPED)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STICK: AxisRange = AxisRange {
        minimum: -32768,
        maximum: 32767,
    };
    const BYTE_STICK: AxisRange = AxisRange {
        minimum: 0,
        maximum: 255,
    };
    const TRIGGER: AxisRange = AxisRange {
        minimum: 0,
        maximum: 1023,
    };

    #[test]
    fn fr30_face_buttons_and_shoulders_are_named_as_the_guest_names_them() {
        let raw = RawPad {
            held: vec![
                codes::BTN_SOUTH,
                codes::BTN_WEST,
                codes::BTN_TR,
                codes::BTN_START,
            ],
            axes: vec![],
        };
        let state = state(2, &raw);
        assert_eq!(state.pad_id, 2);
        assert_eq!(
            state.buttons,
            buttons::A | buttons::X | buttons::RIGHT_SHOULDER | buttons::START
        );
    }

    #[test]
    fn fr30_sticks_and_triggers_scale_to_the_guests_ranges() {
        let raw = RawPad {
            held: vec![],
            axes: vec![
                (codes::ABS_X, 32767, STICK),
                (codes::ABS_Y, -32768, STICK),
                (codes::ABS_RX, 0, BYTE_STICK),
                (codes::ABS_RY, 255, BYTE_STICK),
                (codes::ABS_Z, 1023, TRIGGER),
                (codes::ABS_RZ, 0, TRIGGER),
            ],
        };
        let state = state(0, &raw);
        assert_eq!(state.left_x, 32767);
        assert_eq!(state.left_y, -32768);
        assert_eq!(state.right_x, -32768);
        assert_eq!(state.right_y, 32767);
        assert_eq!(state.left_trigger, 255);
        assert_eq!(state.right_trigger, 0);
    }

    #[test]
    fn fr30_the_hat_is_the_dpad() {
        let hat = AxisRange {
            minimum: -1,
            maximum: 1,
        };
        let raw = RawPad {
            held: vec![],
            axes: vec![(codes::ABS_HAT0X, -1, hat), (codes::ABS_HAT0Y, 1, hat)],
        };
        assert_eq!(
            state(0, &raw).buttons,
            buttons::DPAD_LEFT | buttons::DPAD_DOWN
        );
    }

    #[test]
    fn fr30_a_digital_trigger_reads_as_fully_pressed() {
        let raw = RawPad {
            held: vec![codes::BTN_TL2],
            axes: vec![],
        };
        assert_eq!(state(0, &raw).left_trigger, 255);
    }

    #[test]
    fn fr30_a_device_without_a_face_button_or_a_stick_is_not_a_controller() {
        assert!(is_gamepad(true, true));
        assert!(!is_gamepad(false, true));
        assert!(!is_gamepad(true, false));
    }

    #[test]
    fn fr44_the_games_page_learns_each_controllers_link_key_and_battery() {
        assert_eq!(link_of_bus(bus::USB), GamepadLink::Wired);
        assert_eq!(link_of_bus(bus::BLUETOOTH), GamepadLink::Bluetooth);
        assert_eq!(link_of_bus(0x06), GamepadLink::Unknown);
        assert_eq!(
            key_of("a4:ae:11:22:33:44", "x", 1, 2),
            "evdev:a4:ae:11:22:33:44"
        );
        assert_eq!(
            key_of("", "usb-0000:00:14.0-2/input0", 1, 2),
            "evdev:usb-0000:00:14.0-2/input0"
        );
        assert_eq!(key_of(" ", "", 0x054c, 0x0ce6), "evdev:054c:0ce6");
        let found = details("", "usb-1", (bus::USB, 0x045e, 0x028e), battery_of("87\n"));
        assert_eq!(found.interface_name, "evdev");
        assert_eq!(found.battery_percent, Some(87));
        assert_eq!(battery_of("120"), Some(100));
        assert_eq!(battery_of("unknown"), None);
    }

    #[test]
    fn fr44_a_controller_plugged_in_is_found_by_its_event_node_and_its_battery_by_uevent() {
        assert!(is_event_node("event3"));
        assert!(is_event_node("event12"));
        assert!(!is_event_node("event"));
        assert!(!is_event_node("js0"));
        assert!(!is_event_node("mouse0"));
        assert!(is_power_supply_uevent(
            b"change@/devices/x/power_supply/ps-controller-battery\0ACTION=change\0SUBSYSTEM=power_supply\0"
        ));
        assert!(!is_power_supply_uevent(
            b"add@/devices/x\0SUBSYSTEM=input\0"
        ));
    }

    #[test]
    fn fr44_a_report_ends_at_syn_report_and_after_dropped_events() {
        // A 64-bit `struct input_event`: 16 bytes of time, then type, code and value.
        fn event(kind: u16, code: u16, value: i32) -> Vec<u8> {
            let mut bytes = vec![0u8; 16];
            bytes.extend(kind.to_ne_bytes());
            bytes.extend(code.to_ne_bytes());
            bytes.extend(value.to_ne_bytes());
            bytes
        }
        let mut press = event(0x01, codes::BTN_SOUTH, 1);
        assert!(!ends_report(&press, 24));
        press.extend(event(0x00, 0, 0));
        assert!(ends_report(&press, 24));
        assert!(ends_report(&event(0x00, 3, 0), 24));
    }
}
