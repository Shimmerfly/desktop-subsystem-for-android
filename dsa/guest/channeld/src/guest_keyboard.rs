//! The guest's keyboard: the input device the host's keys come from.
//!
//! The agent injects the host's keys as key events into the task the user typed in. The input
//! dispatcher counts every injected event as the virtual keyboard's (device -1), and an app that
//! asks a key for its device (`KeyEvent.getDevice()`) then finds a virtual keyboard, which some
//! games refuse to take keys from: they wait for a physical one. So the daemon makes a physical
//! keyboard on uinput, "DSA keyboard", and the agent names it as the device of every key it
//! injects; the framework keeps the device of such a key (a patch to its input manager).
//!
//! Android lists a uinput device as a keyboard when it has keys, and as an alphabetic (full)
//! keyboard when its key layout gives it the letters Q to P; with no vendor or product its
//! layout is `Generic.kl` and its character map `Generic.kcm`, a full US keyboard as the
//! virtual keyboard's is. It declares every key of a keyboard (`KEY_ESC` to `KEY_MICMUTE`),
//! which covers every key the host sends, and no button, axis or LED. Nothing is ever written
//! to it: the agent's injection carries every key to the task it is for, with the host's
//! modifiers, repeats and cancellations, so the device holds no key state of its own. Text and
//! composition still go through the input method, never through this device.
//!
//! It is made when the daemon starts, before Android's framework, with the mouse and the key
//! map's touchscreen: a keyboard that appeared while apps run would change their configuration
//! (`keyboard`) and could restart them. [`capabilities`] says what the device declares, on any
//! platform, so it is tested there; [`uinput`] is the Linux maker.

use crate::gamepad::{EV_KEY, EV_SYN};

/// The first and the last key of a keyboard in Linux's numbering: Esc and the microphone
/// mute key. Everything above `KEY_MICMUTE` up to the buttons (0x100) is unused, and the
/// buttons would make the device a mouse or a gamepad.
pub const KEY_ESC: u16 = 1;
pub const KEY_MICMUTE: u16 = 248;

/// The letter keys Android looks for to call a keyboard alphabetic, and Space.
pub const KEY_Q: u16 = 16;
pub const KEY_P: u16 = 25;
pub const KEY_A: u16 = 30;
pub const KEY_Z: u16 = 44;
pub const KEY_SPACE: u16 = 57;

/// The name Android lists the device by, which the agent finds it by.
pub const NAME: &str = "DSA keyboard";

/// The event types the device declares.
pub const EVENT_TYPES: [u16; 2] = [EV_SYN, EV_KEY];

/// The keys the device declares.
pub fn keys() -> std::ops::RangeInclusive<u16> {
    KEY_ESC..=KEY_MICMUTE
}

/// What the device declares, as (event type, code): the event types first, then the keys.
pub fn capabilities() -> Vec<(u16, u16)> {
    let mut all: Vec<(u16, u16)> = EVENT_TYPES.iter().map(|kind| (EV_SYN, *kind)).collect();
    all.extend(keys().map(|key| (EV_KEY, key)));
    all
}

/// The guest's keyboard through Linux's uinput.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod uinput {
    use std::fs::{File, OpenOptions};
    use std::os::unix::fs::OpenOptionsExt;

    use super::{capabilities, NAME};
    use crate::gamepad::uinput::{
        ioctl, set_bit, InputId, UinputSetup, DEVICE, UI_DEV_CREATE, UI_DEV_SETUP, UI_SET_EVBIT,
        UI_SET_KEYBIT,
    };
    use crate::gamepad::{EV_KEY, EV_SYN};

    /// A device the system makes, not one on a bus a person plugs in: Android takes it as
    /// built in.
    const BUS_VIRTUAL: u16 = 0x06;

    /// The guest's keyboard on uinput, destroyed when dropped (when the daemon ends).
    pub struct GuestKeyboard {
        _file: File,
    }

    /// Makes the guest's keyboard on `/dev/uinput`.
    pub fn make() -> Result<GuestKeyboard, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(DEVICE)
            .map_err(|e| format!("opening {DEVICE}: {e}"))?;
        for (kind, code) in capabilities() {
            let request = match kind {
                EV_SYN => UI_SET_EVBIT,
                EV_KEY => UI_SET_KEYBIT,
                _ => {
                    return Err(format!(
                        "the keyboard declares an event type {kind:#x} it cannot set"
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
        Ok(GuestKeyboard { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declares(kind: u16, code: u16) -> bool {
        capabilities().contains(&(kind, code))
    }

    #[test]
    fn fr5_keys_come_from_a_physical_keyboard_device() {
        // Android calls a keyboard alphabetic when its layout has the letters Q to P; the
        // generic layout maps Linux's letter keys to them.
        for key in (KEY_Q..=KEY_P)
            .chain(KEY_A..=KEY_Z)
            .chain([KEY_SPACE, KEY_ESC])
        {
            assert!(declares(EV_KEY, key), "the keyboard lacks key {key}");
        }
        let all = capabilities();
        // Event types come before any code of theirs.
        let at = all.iter().position(|c| *c == (EV_SYN, EV_KEY));
        let first = all.iter().position(|c| c.0 == EV_KEY);
        assert!(at.is_some() && at < first);
        // No button (BTN_* from 0x100), which would make it a mouse or a gamepad, and no axis,
        // which would make it a pointer or a joystick.
        assert!(all
            .iter()
            .all(|(kind, code)| *kind != EV_KEY || *code < 0x100));
        assert!(all
            .iter()
            .all(|(kind, _)| *kind == EV_SYN || *kind == EV_KEY));
        assert_eq!(NAME, "DSA keyboard");
        assert!(NAME.len() < 80);
    }
}
