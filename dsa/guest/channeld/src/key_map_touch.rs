//! The host's key map, as a touchscreen of the guest's own.
//!
//! The host's key map turns keys into touches on a game's window. The agent puts the mouse,
//! the fingers and the pen into Android by injection, and the framework counts every injected
//! event as one device, whatever device it names: a key map touch held there refused the
//! mouse's every hover, in every window, and one left down kept the mouse out until Android
//! restarted. The key map's touches come here instead (the agent calls the daemon's `touch`
//! with each contact) and go to a multi-touch screen on uinput, a device of its own, whose
//! touches the framework tracks apart from everything injected.
//!
//! The device is made when the daemon starts, before Android's framework: a touchscreen that
//! appeared later would change every app's configuration (`touchscreen`) while it runs, and an
//! app that does not handle the change would restart. When the host goes away, or the agent
//! that drives the device does, every contact still down is cancelled, so none outlives the
//! window that put it down. The agent holds a contact's later events back until the app has had
//! its press in a frame, so a press can still reach the daemon after its host went away; until
//! a host connects again such a press presses nothing, since no window is left to lift it.
//!
//! [`Contacts`] turns contacts into the device's events and [`KeyMapTouchscreen`] keeps the
//! device. Neither knows about uinput: the platform makes the device ([`TouchDevice`]), so
//! the rules run and are tested on any platform. [`uinput`] is the Linux one.

use std::sync::Mutex;

use crate::gamepad::{InputEvent, EV_ABS, EV_KEY, EV_SYN, SYN_REPORT};

/// The touch key, down while any contact is.
pub const BTN_TOUCH: u16 = 0x14a;

/// The multi-touch axes: the slot an event is about, the contact's tracking ID (-1 lifts
/// it), its tool, and its place.
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TOOL_TYPE: u16 = 0x37;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;

/// The tools a contact may be: a finger, or a palm, which Android takes as a touch called
/// off (the app sees ACTION_CANCEL, or a pointer up marked cancelled).
pub const MT_TOOL_FINGER: i32 = 0;
pub const MT_TOOL_PALM: i32 = 2;

/// The most contacts down at once: the slots the device has.
pub const MAX_CONTACTS: usize = 16;

/// The largest value of each axis of the place: the device spans the display from 0 to this,
/// whatever the display's size, and Android scales it to the display.
pub const RANGE: i32 = 32767;

/// The largest tracking ID; the next contact after it starts again from 0.
const MAX_TRACKING_ID: i32 = 0xffff;

/// What a contact does, as the agent's `touch` call numbers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchAction {
    Down,
    Move,
    Up,
    /// The contact ends without completing: the app is told the touch was cancelled.
    Cancel,
}

impl TouchAction {
    /// The action the agent's call names: 0 down, 1 move, 2 up, 3 cancel.
    pub fn from_call(action: i32) -> Option<TouchAction> {
        match action {
            0 => Some(TouchAction::Down),
            1 => Some(TouchAction::Move),
            2 => Some(TouchAction::Up),
            3 => Some(TouchAction::Cancel),
            _ => None,
        }
    }
}

/// One contact down: which of the key map's touches it is, and its tracking ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Contact {
    pointer_id: i32,
    tracking_id: i32,
}

/// The contacts down on the device, by slot.
#[derive(Debug, Default)]
pub struct Contacts {
    slots: [Option<Contact>; MAX_CONTACTS],
    next_tracking_id: i32,
}

/// A fraction of the display as the device's axis value.
fn axis(fraction: f32) -> i32 {
    if !fraction.is_finite() {
        return 0;
    }
    (fraction.clamp(0.0, 1.0) * RANGE as f32).round() as i32
}

impl Contacts {
    /// How many contacts are down.
    pub fn down(&self) -> usize {
        self.slots.iter().flatten().count()
    }

    fn slot_of(&self, pointer_id: i32) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| slot.is_some_and(|contact| contact.pointer_id == pointer_id))
    }

    /// The events that lift the contact in `slot`, `cancelled` as a palm first; nothing when
    /// the slot is empty.
    fn lift(&mut self, slot: usize, cancelled: bool, events: &mut Vec<InputEvent>) {
        if self.slots[slot].take().is_none() {
            return;
        }
        events.push(InputEvent::new(EV_ABS, ABS_MT_SLOT, slot as i32));
        if cancelled {
            // Android calls the touch off when its tool turns into a palm.
            events.push(InputEvent::new(EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_PALM));
            events.push(InputEvent::new(EV_SYN, SYN_REPORT, 0));
            events.push(InputEvent::new(EV_ABS, ABS_MT_SLOT, slot as i32));
        }
        events.push(InputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, -1));
        if self.down() == 0 {
            events.push(InputEvent::new(EV_KEY, BTN_TOUCH, 0));
        }
        events.push(InputEvent::new(EV_SYN, SYN_REPORT, 0));
    }

    /// The events for the key map's touch `pointer_id` doing `action` at (`x`, `y`), fractions
    /// of the display. A down of a touch already down starts it again; a move, up or cancel
    /// of a touch not down, or a down with every slot taken, makes nothing.
    pub fn events(
        &mut self,
        pointer_id: i32,
        action: TouchAction,
        x: f32,
        y: f32,
    ) -> Vec<InputEvent> {
        let mut events = Vec::new();
        let slot = self.slot_of(pointer_id);
        match action {
            TouchAction::Down => {
                if let Some(slot) = slot {
                    // Its lift was lost on the way: it ends before it starts again.
                    self.lift(slot, true, &mut events);
                }
                let Some(free) = self.slots.iter().position(Option::is_none) else {
                    return events;
                };
                let first = self.down() == 0;
                let tracking_id = self.next_tracking_id;
                self.next_tracking_id = if tracking_id >= MAX_TRACKING_ID {
                    0
                } else {
                    tracking_id + 1
                };
                self.slots[free] = Some(Contact {
                    pointer_id,
                    tracking_id,
                });
                events.push(InputEvent::new(EV_ABS, ABS_MT_SLOT, free as i32));
                events.push(InputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, tracking_id));
                events.push(InputEvent::new(EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_FINGER));
                events.push(InputEvent::new(EV_ABS, ABS_MT_POSITION_X, axis(x)));
                events.push(InputEvent::new(EV_ABS, ABS_MT_POSITION_Y, axis(y)));
                if first {
                    events.push(InputEvent::new(EV_KEY, BTN_TOUCH, 1));
                }
                events.push(InputEvent::new(EV_SYN, SYN_REPORT, 0));
            }
            TouchAction::Move => {
                let Some(slot) = slot else {
                    return events;
                };
                events.push(InputEvent::new(EV_ABS, ABS_MT_SLOT, slot as i32));
                events.push(InputEvent::new(EV_ABS, ABS_MT_POSITION_X, axis(x)));
                events.push(InputEvent::new(EV_ABS, ABS_MT_POSITION_Y, axis(y)));
                events.push(InputEvent::new(EV_SYN, SYN_REPORT, 0));
            }
            TouchAction::Up | TouchAction::Cancel => {
                if let Some(slot) = slot {
                    self.lift(slot, action == TouchAction::Cancel, &mut events);
                }
            }
        }
        events
    }

    /// The events that call off every contact still down, each once.
    pub fn cancel_all(&mut self) -> Vec<InputEvent> {
        let mut events = Vec::new();
        for slot in 0..MAX_CONTACTS {
            self.lift(slot, true, &mut events);
        }
        events
    }
}

/// The key map's touchscreen in the guest.
pub trait TouchDevice: Send {
    /// Reports `events` on the device.
    fn write(&mut self, events: &[InputEvent]) -> Result<(), String>;
}

/// The key map's touchscreen and the contacts down on it.
pub struct KeyMapTouchscreen {
    state: Mutex<TouchState>,
}

struct TouchState {
    contacts: Contacts,
    device: Box<dyn TouchDevice>,
    /// Whether the host went away and has not connected again: nothing goes down then.
    without_host: bool,
}

impl KeyMapTouchscreen {
    pub fn new(device: Box<dyn TouchDevice>) -> KeyMapTouchscreen {
        KeyMapTouchscreen {
            state: Mutex::new(TouchState {
                contacts: Contacts::default(),
                device,
                without_host: false,
            }),
        }
    }

    /// The key map's touch `pointer_id` does `action` at (`x`, `y`), fractions of the display.
    pub fn touch(
        &self,
        pointer_id: i32,
        action: TouchAction,
        x: f32,
        y: f32,
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.without_host && action == TouchAction::Down {
            // A press the agent held back for the app's frame, whose host went away meanwhile.
            return Ok(());
        }
        let TouchState {
            contacts, device, ..
        } = &mut *state;
        let events = contacts.events(pointer_id, action, x, y);
        if events.is_empty() {
            return Ok(());
        }
        device.write(&events)
    }

    /// Calls off every contact still down, as when the host or the agent goes away. Says so
    /// when there were any.
    pub fn cancel_all(&self, why: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Self::cancel_locked(&mut state, why);
    }

    fn cancel_locked(state: &mut TouchState, why: &str) {
        let down = state.contacts.down();
        let events = state.contacts.cancel_all();
        if events.is_empty() {
            return;
        }
        eprintln!("dsa-channeld: {why}: calling off the key map's {down} touch(es) still down");
        if let Err(error) = state.device.write(&events) {
            eprintln!("dsa-channeld: the key map's touchscreen did not take the cancel: {error}");
        }
    }

    /// The host went away: every contact is called off, and nothing goes down until a host
    /// connects again ([`KeyMapTouchscreen::host_connected`]).
    pub fn host_lost(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.without_host = true;
        Self::cancel_locked(&mut state, "lost the host");
    }

    /// A host connected: its key map's touches go down again.
    pub fn host_connected(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .without_host = false;
    }

    /// How many of the key map's touches are down.
    pub fn down(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contacts
            .down()
    }
}

/// The key map's touchscreen through Linux's uinput.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod uinput {
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    use super::{
        TouchDevice, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_SLOT, ABS_MT_TOOL_TYPE,
        ABS_MT_TRACKING_ID, BTN_TOUCH, MAX_CONTACTS, MAX_TRACKING_ID, MT_TOOL_PALM, RANGE,
    };
    use crate::gamepad::uinput::{
        event_bytes, ioctl, set_bit, InputAbsinfo, InputId, UinputAbsSetup, UinputSetup, DEVICE,
        EVENT_SIZE, UI_ABS_SETUP, UI_DEV_CREATE, UI_DEV_SETUP, UI_SET_ABSBIT, UI_SET_EVBIT,
        UI_SET_KEYBIT, UI_SET_PROPBIT,
    };
    use crate::gamepad::{InputEvent, EV_ABS, EV_KEY, EV_SYN};

    /// A device the system makes, not one on a bus a person plugs in: Android takes it as
    /// built in, so it belongs to the one display.
    const BUS_VIRTUAL: u16 = 0x06;

    /// The device's touches land straight on the display under them.
    const INPUT_PROP_DIRECT: u16 = 0x01;

    /// The name Android lists the device by.
    const NAME: &str = "DSA key map touchscreen";

    /// Makes the key map's touchscreen on `/dev/uinput`.
    pub fn make() -> Result<Box<dyn TouchDevice>, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(DEVICE)
            .map_err(|e| format!("opening {DEVICE}: {e}"))?;
        set_bit(&file, UI_SET_EVBIT, EV_SYN)?;
        set_bit(&file, UI_SET_EVBIT, EV_KEY)?;
        set_bit(&file, UI_SET_EVBIT, EV_ABS)?;
        set_bit(&file, UI_SET_KEYBIT, BTN_TOUCH)?;
        set_bit(&file, UI_SET_PROPBIT, INPUT_PROP_DIRECT)?;
        let axes = [
            (ABS_MT_SLOT, 0, MAX_CONTACTS as i32 - 1),
            (ABS_MT_TRACKING_ID, 0, MAX_TRACKING_ID),
            (ABS_MT_TOOL_TYPE, 0, MT_TOOL_PALM),
            (ABS_MT_POSITION_X, 0, RANGE),
            (ABS_MT_POSITION_Y, 0, RANGE),
        ];
        for (code, _, _) in axes {
            set_bit(&file, UI_SET_ABSBIT, code)?;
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
        for (code, minimum, maximum) in axes {
            let mut axis = UinputAbsSetup {
                code,
                absinfo: InputAbsinfo {
                    value: 0,
                    minimum,
                    maximum,
                    fuzz: 0,
                    flat: 0,
                    resolution: 0,
                },
            };
            ioctl(&file, UI_ABS_SETUP, &mut axis)?;
        }
        ioctl(&file, UI_DEV_CREATE, std::ptr::null_mut::<u8>())?;
        Ok(Box::new(UinputTouchscreen { file }))
    }

    /// The touchscreen on uinput, destroyed when dropped.
    struct UinputTouchscreen {
        file: File,
    }

    impl TouchDevice for UinputTouchscreen {
        fn write(&mut self, events: &[InputEvent]) -> Result<(), String> {
            let mut bytes = Vec::with_capacity(events.len() * EVENT_SIZE);
            for event in events {
                bytes.extend_from_slice(&event_bytes(event));
            }
            self.file
                .write_all(&bytes)
                .map_err(|e| format!("writing to {DEVICE}: {e}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// What the device was told, as the input reader would take it: the contacts down by
    /// slot, each lifted once, and the palms.
    #[derive(Default)]
    struct Screen {
        slot: i32,
        tracking: [i32; MAX_CONTACTS],
        touching: bool,
        downs: usize,
        lifts: usize,
        palms: usize,
    }

    impl Screen {
        fn new() -> Screen {
            Screen {
                tracking: [-1; MAX_CONTACTS],
                ..Screen::default()
            }
        }

        fn read(&mut self, events: &[InputEvent]) {
            for event in events {
                match (event.kind, event.code) {
                    (EV_ABS, ABS_MT_SLOT) => self.slot = event.value,
                    (EV_ABS, ABS_MT_TRACKING_ID) => {
                        let slot = &mut self.tracking[self.slot as usize];
                        if event.value < 0 {
                            assert!(*slot >= 0, "slot {} lifted while up", self.slot);
                            self.lifts += 1;
                        } else {
                            assert!(*slot < 0, "slot {} went down twice", self.slot);
                            self.downs += 1;
                        }
                        *slot = event.value;
                    }
                    (EV_ABS, ABS_MT_TOOL_TYPE) if event.value == MT_TOOL_PALM => {
                        assert!(self.tracking[self.slot as usize] >= 0);
                        self.palms += 1;
                    }
                    (EV_KEY, BTN_TOUCH) => self.touching = event.value == 1,
                    _ => {}
                }
            }
            // Every report ends with a sync.
            if let Some(last) = events.last() {
                assert_eq!((last.kind, last.code), (EV_SYN, SYN_REPORT));
            }
        }

        fn down(&self) -> usize {
            self.tracking.iter().filter(|id| **id >= 0).count()
        }
    }

    struct Recorder(Arc<Mutex<Vec<Vec<InputEvent>>>>);

    impl TouchDevice for Recorder {
        fn write(&mut self, events: &[InputEvent]) -> Result<(), String> {
            self.0.lock().unwrap().push(events.to_vec());
            Ok(())
        }
    }

    const FIRST: i32 = 0x4b4d_0000;

    #[test]
    fn fr44_each_key_map_touch_goes_down_moves_and_lifts_on_its_own_slot() {
        let mut contacts = Contacts::default();
        let mut screen = Screen::new();
        screen.read(&contacts.events(FIRST, TouchAction::Down, 0.5, 0.25));
        screen.read(&contacts.events(FIRST + 2, TouchAction::Down, 0.1, 0.1));
        assert_eq!(screen.down(), 2);
        assert!(screen.touching);
        let moved = contacts.events(FIRST, TouchAction::Move, 1.0, 0.0);
        assert!(moved.contains(&InputEvent::new(EV_ABS, ABS_MT_SLOT, 0)));
        assert!(moved.contains(&InputEvent::new(EV_ABS, ABS_MT_POSITION_X, RANGE)));
        assert!(moved.contains(&InputEvent::new(EV_ABS, ABS_MT_POSITION_Y, 0)));
        screen.read(&moved);
        screen.read(&contacts.events(FIRST, TouchAction::Up, 1.0, 0.0));
        assert!(screen.touching);
        screen.read(&contacts.events(FIRST + 2, TouchAction::Up, 0.1, 0.1));
        assert!(!screen.touching);
        assert_eq!((screen.downs, screen.lifts, screen.palms), (2, 2, 0));
        // A lift of a touch not down makes nothing.
        assert!(contacts.events(FIRST, TouchAction::Up, 0.0, 0.0).is_empty());
        assert!(contacts
            .events(FIRST, TouchAction::Move, 0.0, 0.0)
            .is_empty());
    }

    #[test]
    fn fr44_a_cancelled_key_map_touch_turns_into_a_palm_before_it_lifts() {
        let mut contacts = Contacts::default();
        let mut screen = Screen::new();
        screen.read(&contacts.events(FIRST, TouchAction::Down, 0.5, 0.5));
        let cancelled = contacts.events(FIRST, TouchAction::Cancel, 0.5, 0.5);
        let palm = cancelled
            .iter()
            .position(|event| *event == InputEvent::new(EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_PALM))
            .unwrap();
        let lift = cancelled
            .iter()
            .position(|event| *event == InputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, -1))
            .unwrap();
        assert!(palm < lift);
        screen.read(&cancelled);
        assert_eq!((screen.downs, screen.lifts, screen.palms), (1, 1, 1));
        assert!(!screen.touching);
    }

    #[test]
    fn fr44_the_host_or_the_agent_going_away_cancels_every_key_map_touch_once() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let screen_device = KeyMapTouchscreen::new(Box::new(Recorder(Arc::clone(&written))));
        for id in [FIRST, FIRST + 2, FIRST + 1] {
            screen_device
                .touch(id, TouchAction::Down, 0.3, 0.4)
                .unwrap();
        }
        assert_eq!(screen_device.down(), 3);
        screen_device.cancel_all("lost the host");
        assert_eq!(screen_device.down(), 0);
        // Nothing more to call off.
        screen_device.cancel_all("lost the host");
        let mut screen = Screen::new();
        for events in written.lock().unwrap().iter() {
            screen.read(events);
        }
        assert_eq!((screen.downs, screen.lifts, screen.palms), (3, 3, 3));
        assert!(!screen.touching);
        assert_eq!(written.lock().unwrap().len(), 4);
    }

    #[test]
    fn fr44_a_press_held_back_past_the_hosts_departure_presses_nothing() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let screen_device = KeyMapTouchscreen::new(Box::new(Recorder(Arc::clone(&written))));
        screen_device
            .touch(FIRST, TouchAction::Down, 0.3, 0.4)
            .unwrap();
        screen_device.host_lost();
        assert_eq!(screen_device.down(), 0);
        // The agent's held-back lift and next press of a tap arrive after the host went away.
        screen_device
            .touch(FIRST, TouchAction::Up, 0.3, 0.4)
            .unwrap();
        screen_device
            .touch(FIRST, TouchAction::Down, 0.3, 0.4)
            .unwrap();
        assert_eq!(screen_device.down(), 0);
        // A host that connects again presses as before.
        screen_device.host_connected();
        screen_device
            .touch(FIRST, TouchAction::Down, 0.3, 0.4)
            .unwrap();
        assert_eq!(screen_device.down(), 1);
        let mut screen = Screen::new();
        for events in written.lock().unwrap().iter() {
            screen.read(events);
        }
        assert_eq!((screen.downs, screen.lifts, screen.palms), (2, 1, 1));
    }

    #[test]
    fn fr44_a_key_map_touch_that_goes_down_again_ends_first_and_slots_run_out_safely() {
        let mut contacts = Contacts::default();
        let mut screen = Screen::new();
        screen.read(&contacts.events(FIRST, TouchAction::Down, 0.5, 0.5));
        // Down again: its lift was lost; it is called off and starts again, on one slot.
        screen.read(&contacts.events(FIRST, TouchAction::Down, 0.6, 0.5));
        assert_eq!(screen.down(), 1);
        assert_eq!((screen.downs, screen.lifts, screen.palms), (2, 1, 1));
        for id in 1..MAX_CONTACTS as i32 {
            screen.read(&contacts.events(FIRST + id, TouchAction::Down, 0.1, 0.1));
        }
        assert_eq!(contacts.down(), MAX_CONTACTS);
        // One more than the slots: dropped, and its lift makes nothing.
        assert!(contacts
            .events(FIRST + 99, TouchAction::Down, 0.1, 0.1)
            .is_empty());
        assert!(contacts
            .events(FIRST + 99, TouchAction::Up, 0.1, 0.1)
            .is_empty());
        screen.read(&contacts.cancel_all());
        assert_eq!(screen.down(), 0);
    }

    #[test]
    fn fr44_a_place_outside_the_display_stays_on_its_edge() {
        assert_eq!(axis(-0.5), 0);
        assert_eq!(axis(2.0), RANGE);
        assert_eq!(axis(f32::NAN), 0);
        assert_eq!(axis(0.5), (RANGE as f32 * 0.5).round() as i32);
        assert_eq!(TouchAction::from_call(3), Some(TouchAction::Cancel));
        assert_eq!(TouchAction::from_call(4), None);
    }
}
