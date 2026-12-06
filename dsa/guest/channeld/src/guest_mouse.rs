//! The guest's mouse: the input device the host's mouse wheel comes from.
//!
//! The agent injects the host's wheel as `ACTION_SCROLL` at the pointer's exact place, in
//! fractions of a notch. An app that asks the event for its device
//! (`MotionEvent.getDevice()`) must find a mouse with a wheel there, with `SOURCE_MOUSE` and
//! the ranges of `AXIS_VSCROLL` and `AXIS_HSCROLL`, so it can tell a mouse's wheel from
//! anything else. So the daemon makes that mouse on uinput, and the agent names it as the
//! wheel's device; the framework keeps the device of such a scroll (a patch to its input
//! manager), where it would otherwise count every injected event as the virtual keyboard's.
//!
//! Android lists a uinput device as a mouse when it has a mouse button and relative movement
//! on both axes, and gives it the wheel axes, each from -1 to 1, when it has `REL_WHEEL` and
//! `REL_HWHEEL`. The high resolution wheels (`REL_WHEEL_HI_RES`, `REL_HWHEEL_HI_RES`) say the
//! wheel turns in parts of a notch, as the host's does. Nothing is ever written to the device:
//! the agent's injection carries every event, at its exact place, so the device holds no
//! pointer position of its own and never moves the framework's pointer. It costs one open
//! file and the framework's record of one more input device; nothing runs for it.
//!
//! It is made when the daemon starts, before Android's framework, as the key map's
//! touchscreen is: a device that appeared while apps run would reach every app as an input
//! device change. [`CAPABILITIES`] says what the device declares, on any platform, so it is
//! tested there; [`uinput`] is the Linux maker.

use crate::gamepad::{EV_KEY, EV_SYN};

/// Relative axes.
pub const EV_REL: u16 = 0x02;

/// The axes of a mouse: movement, the wheel, the tilt wheel and their high resolution forms
/// (120 to a notch).
pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;
pub const REL_WHEEL_HI_RES: u16 = 0x0b;
pub const REL_HWHEEL_HI_RES: u16 = 0x0c;

/// A mouse's buttons: left (`BTN_MOUSE`, which makes Android take the device as a mouse),
/// right, middle, back and forward.
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const BTN_SIDE: u16 = 0x113;
pub const BTN_EXTRA: u16 = 0x114;

/// The name Android lists the device by, which the agent finds it by.
pub const NAME: &str = "DSA mouse";

/// What the device declares, as (event type, code): the event types first.
pub const CAPABILITIES: &[(u16, u16)] = &[
    (EV_SYN, EV_SYN),
    (EV_SYN, EV_KEY),
    (EV_SYN, EV_REL),
    (EV_KEY, BTN_LEFT),
    (EV_KEY, BTN_RIGHT),
    (EV_KEY, BTN_MIDDLE),
    (EV_KEY, BTN_SIDE),
    (EV_KEY, BTN_EXTRA),
    (EV_REL, REL_X),
    (EV_REL, REL_Y),
    (EV_REL, REL_WHEEL),
    (EV_REL, REL_HWHEEL),
    (EV_REL, REL_WHEEL_HI_RES),
    (EV_REL, REL_HWHEEL_HI_RES),
];

/// The guest's mouse through Linux's uinput.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod uinput {
    use std::fs::{File, OpenOptions};
    use std::os::unix::fs::OpenOptionsExt;

    use super::{CAPABILITIES, EV_REL, NAME};
    use crate::gamepad::uinput::{
        ioctl, set_bit, InputId, UinputSetup, DEVICE, UI_DEV_CREATE, UI_DEV_SETUP, UI_SET_EVBIT,
        UI_SET_KEYBIT,
    };
    use crate::gamepad::{EV_KEY, EV_SYN};

    /// `UI_SET_RELBIT`: `_IOW('U', 102, int)`.
    const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;

    /// A device the system makes, not one on a bus a person plugs in: Android takes it as
    /// built in, so it belongs to the one display.
    const BUS_VIRTUAL: u16 = 0x06;

    /// The guest's mouse on uinput, destroyed when dropped (when the daemon ends).
    pub struct GuestMouse {
        _file: File,
    }

    /// Makes the guest's mouse on `/dev/uinput`.
    pub fn make() -> Result<GuestMouse, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(DEVICE)
            .map_err(|e| format!("opening {DEVICE}: {e}"))?;
        for &(kind, code) in CAPABILITIES {
            let request = match kind {
                EV_SYN => UI_SET_EVBIT,
                EV_KEY => UI_SET_KEYBIT,
                EV_REL => UI_SET_RELBIT,
                _ => {
                    return Err(format!(
                        "the mouse declares an event type {kind:#x} it cannot set"
                    ))
                }
            };
            set_bit(&file, request, code)?;
        }
        let mut name = [0u8; 80];
        name[..NAME.len()].copy_from_slice(NAME.as_bytes());
        let mut setup = UinputSetup {
            id: InputId {
                bustype: BUS_VIRTUAL,
                vendor: 0,
                product: 0,
                version: 1,
            },
            name,
            ff_effects_max: 0,
        };
        ioctl(&file, UI_DEV_SETUP, &mut setup)?;
        ioctl(&file, UI_DEV_CREATE, std::ptr::null_mut::<u8>())?;
        Ok(GuestMouse { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declares(kind: u16, code: u16) -> bool {
        CAPABILITIES.contains(&(kind, code))
    }

    #[test]
    fn fr5_the_guests_mouse_is_a_mouse_with_both_wheels_in_parts_of_a_notch() {
        // Android lists a device as a mouse (SOURCE_MOUSE) when it has BTN_MOUSE and moves
        // on both axes, and gives it AXIS_VSCROLL and AXIS_HSCROLL for the two wheels.
        for (kind, code) in [
            (EV_KEY, BTN_LEFT),
            (EV_REL, REL_X),
            (EV_REL, REL_Y),
            (EV_REL, REL_WHEEL),
            (EV_REL, REL_HWHEEL),
            (EV_REL, REL_WHEEL_HI_RES),
            (EV_REL, REL_HWHEEL_HI_RES),
        ] {
            assert!(declares(kind, code), "the mouse lacks {kind:#x}/{code:#x}");
        }
        // Each event type it uses is declared, before any code of that type.
        for kind in [EV_KEY, EV_REL] {
            let at = CAPABILITIES.iter().position(|c| *c == (EV_SYN, kind));
            let first = CAPABILITIES.iter().position(|c| c.0 == kind);
            assert!(at.is_some() && at < first, "event type {kind:#x}");
        }
        // No absolute axis and no touch: Android would take it for a touchscreen.
        assert!(CAPABILITIES.iter().all(|c| c.0 != 0x03));
        assert!(!declares(EV_KEY, 0x14a));
        // The agent finds it by this name.
        assert_eq!(NAME, "DSA mouse");
        assert!(NAME.len() < 80);
    }
}
