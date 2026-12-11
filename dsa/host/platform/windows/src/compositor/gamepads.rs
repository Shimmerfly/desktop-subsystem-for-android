//! The user's game controllers for their Android, read through XInput and
//! Windows.Gaming.Input when Windows says something of them.
//!
//! The service runs in session 0, where no controller is read, so the window manager, which
//! runs in the user's session, reads them and gives them to the service
//! ([`dsa_host_core::gamepads::follow_events`]). XInput sees every controller Windows treats as
//! an Xbox controller, which covers the Xbox controllers and the many that present themselves
//! as one, wired or wireless. Every other controller Windows sees (a DualShock 4 or DualSense,
//! a Switch Pro controller, any HID gamepad) is read through Windows.Gaming.Input's
//! RawGameController, with its own button layout or a generic one; those have no rumble. Each
//! becomes a gamepad of its own in Android, with the USB IDs of
//! an Xbox 360 controller so Android's own key layout for it applies. The buttons, sticks and
//! triggers reach Android only while one of its windows is in front (or the last one shows an
//! app that keeps its focus), and a game's rumble runs the controller's motors.
//!
//! The controllers are read only when Windows says something of them
//! ([`dsa_host_core::gamepads::hear`]): Windows.Gaming.Input says when one arrives or leaves,
//! and GameInput when one sends new input ([`super::game_input`]). Where Windows has no
//! GameInput (Windows 10 before the May 2019 update, or a later one without it), raw input says
//! when one sends a report that changes ([`super::raw_input`]); raw input also says when one
//! arrives or leaves. With none connected, or one connected and left alone, nothing is read.
//! Only if Windows gives neither (raw input cannot be registered) is a connected controller
//! read every few milliseconds, and nothing is read while none is.
//!
//! The Games page also sees each controller's key, interface, link and battery: XInput's
//! battery information for an Xbox controller, and Windows.Gaming.Input's for the others.
//! Neither says when a battery changes, so a battery is read again when Windows says it may
//! have changed (a battery controller's report, [`BatteryReports`], or a controller's report
//! of its battery strength through raw input), when a controller arrives, when the Games page
//! opens, and with input at most every [`BATTERY_ON_INPUT`].

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dsa_host_core::gamepads::{
    self, buttons, GamepadDetails, GamepadInfo, GamepadLink, GamepadSource, GamepadState, PadEar,
};
use dsa_transport::{Connection, Connector, TransportError};

use super::log::{note, CompositorLogger};

/// The build the window manager names itself by when it carries the controllers.
const BUILD: &str = "dsa-wm gamepads";

/// XInput's controller slots.
const SLOTS: u32 = 4;

/// How often a slot with no controller is looked at again by the reads between arrivals:
/// asking XInput about an empty slot takes long enough that it is not done on every read. A
/// controller that arrives has every slot looked at on the next read.
const EMPTY_SLOT_POLL: Duration = Duration::from_secs(1);

/// The USB IDs the guest's gamepad reports: an Xbox 360 controller's, whose key layout every
/// Android has.
const XBOX_VENDOR: u16 = 0x045e;
const XBOX_PRODUCT: u16 = 0x028e;

/// XInput's button bits (`XINPUT_GAMEPAD_*`).
mod xinput {
    pub const DPAD_UP: u16 = 0x0001;
    pub const DPAD_DOWN: u16 = 0x0002;
    pub const DPAD_LEFT: u16 = 0x0004;
    pub const DPAD_RIGHT: u16 = 0x0008;
    pub const START: u16 = 0x0010;
    pub const BACK: u16 = 0x0020;
    pub const LEFT_THUMB: u16 = 0x0040;
    pub const RIGHT_THUMB: u16 = 0x0080;
    pub const LEFT_SHOULDER: u16 = 0x0100;
    pub const RIGHT_SHOULDER: u16 = 0x0200;
    pub const A: u16 = 0x1000;
    pub const B: u16 = 0x2000;
    pub const X: u16 = 0x4000;
    pub const Y: u16 = 0x8000;
}

/// The buttons of an XInput `wButtons` as the control protocol's bits.
pub fn buttons_from_xinput(pressed: u16) -> u32 {
    const MAP: [(u16, u32); 14] = [
        (xinput::DPAD_UP, buttons::DPAD_UP),
        (xinput::DPAD_DOWN, buttons::DPAD_DOWN),
        (xinput::DPAD_LEFT, buttons::DPAD_LEFT),
        (xinput::DPAD_RIGHT, buttons::DPAD_RIGHT),
        (xinput::START, buttons::START),
        (xinput::BACK, buttons::BACK),
        (xinput::LEFT_THUMB, buttons::LEFT_THUMB),
        (xinput::RIGHT_THUMB, buttons::RIGHT_THUMB),
        (xinput::LEFT_SHOULDER, buttons::LEFT_SHOULDER),
        (xinput::RIGHT_SHOULDER, buttons::RIGHT_SHOULDER),
        (xinput::A, buttons::A),
        (xinput::B, buttons::B),
        (xinput::X, buttons::X),
        (xinput::Y, buttons::Y),
    ];
    MAP.iter()
        .filter(|(bit, _)| pressed & bit != 0)
        .fold(0, |all, (_, ours)| all | ours)
}

/// A stick's vertical axis: XInput's grows upward, Android's downward.
pub fn flip_axis(value: i16) -> i16 {
    (-i32::from(value)).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// The state of a controller in `slot`, from the fields of its `XINPUT_GAMEPAD`.
#[allow(clippy::too_many_arguments)]
pub fn state_from_xinput(
    slot: u32,
    pressed: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
) -> GamepadState {
    GamepadState {
        pad_id: slot,
        buttons: buttons_from_xinput(pressed),
        left_x: thumb_lx,
        left_y: flip_axis(thumb_ly),
        right_x: thumb_rx,
        right_y: flip_axis(thumb_ry),
        left_trigger,
        right_trigger,
    }
}

/// How often at most a controller's input makes its battery be read again. A battery is read
/// when a controller arrives, when Windows says a battery may have changed (a battery
/// controller's report, or a controller's own report of its battery strength), and when the
/// Games page opens; XInput and Windows.Gaming.Input have no word of their own for it. Input
/// also reads it, but no more often than this, as reading a battery takes longer than reading
/// the controller and a game sends input many times a second. Nothing reads it because time
/// passed.
const BATTERY_ON_INPUT: Duration = Duration::from_secs(10);

/// The link and battery of an XInput controller from its `XINPUT_BATTERY_INFORMATION`: a wired
/// one has no battery; a wireless one reports a level of four, not a percentage.
pub fn xinput_battery(battery_type: u8, level: u8) -> (GamepadLink, Option<u8>) {
    // BATTERY_TYPE_DISCONNECTED, _WIRED, _ALKALINE, _NIMH and _UNKNOWN.
    match battery_type {
        1 => (GamepadLink::Wired, None),
        2 | 3 => (
            GamepadLink::Wireless,
            Some(match level {
                0 => 0,
                1 => 25,
                2 => 60,
                _ => 100,
            }),
        ),
        255 => (GamepadLink::Wireless, None),
        _ => (GamepadLink::Unknown, None),
    }
}

/// The controllers XInput reports.
pub struct XInputPads {
    /// Each slot's controller while one is there.
    present: [bool; SLOTS as usize],
    /// When each empty slot was last looked at.
    looked: [Option<Instant>; SLOTS as usize],
    /// Each slot's link and battery, and when they were read.
    battery: [Option<(GamepadLink, Option<u8>, Instant)>; SLOTS as usize],
    /// Whether the next read reads every battery again, and whether this one does.
    battery_next: bool,
    battery_now: bool,
}

impl Default for XInputPads {
    fn default() -> XInputPads {
        XInputPads {
            present: [false; SLOTS as usize],
            looked: [None; SLOTS as usize],
            battery: [None; SLOTS as usize],
            battery_next: false,
            battery_now: false,
        }
    }
}

impl XInputPads {
    fn details(&mut self, slot: u32) -> GamepadDetails {
        use windows_sys::Win32::UI::Input::XboxController::{
            XInputGetBatteryInformation, BATTERY_DEVTYPE_GAMEPAD, XINPUT_BATTERY_INFORMATION,
        };
        let index = slot as usize;
        let fresh = !self.battery_now
            && self.battery[index].is_some_and(|(_, _, read)| read.elapsed() < BATTERY_ON_INPUT);
        if !fresh {
            // SAFETY: a plain structure XInput fills in.
            let mut info: XINPUT_BATTERY_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: a slot index, the gamepad's device type and a valid pointer.
            let result =
                unsafe { XInputGetBatteryInformation(slot, BATTERY_DEVTYPE_GAMEPAD, &mut info) };
            let (link, percent) = if result == 0 {
                xinput_battery(info.BatteryType, info.BatteryLevel)
            } else {
                (GamepadLink::Unknown, None)
            };
            self.battery[index] = Some((link, percent, Instant::now()));
        }
        let (link, battery_percent) = self.battery[index]
            .map(|(link, percent, _)| (link, percent))
            .unwrap_or_default();
        GamepadDetails {
            key: format!("xinput:{slot}"),
            interface_name: "XInput".into(),
            link,
            battery_percent,
        }
    }
}

impl GamepadSource for XInputPads {
    fn read(&mut self) -> Vec<(GamepadInfo, GamepadState)> {
        use windows_sys::Win32::UI::Input::XboxController::{XInputGetState, XINPUT_STATE};
        self.battery_now = std::mem::take(&mut self.battery_next);
        let mut pads = Vec::new();
        for slot in 0..SLOTS {
            let index = slot as usize;
            if !self.present[index] {
                if let Some(looked) = self.looked[index] {
                    if looked.elapsed() < EMPTY_SLOT_POLL {
                        continue;
                    }
                }
                self.looked[index] = Some(Instant::now());
            }
            // SAFETY: a plain structure XInput fills in.
            let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
            // SAFETY: a slot index XInput takes and a valid pointer to that structure.
            let result = unsafe { XInputGetState(slot, &mut state) };
            self.present[index] = result == 0;
            if result != 0 {
                self.battery[index] = None;
                continue;
            }
            let pad = state.Gamepad;
            pads.push((
                GamepadInfo {
                    pad_id: slot,
                    name: format!("Xbox Controller {}", slot + 1),
                    vendor_id: XBOX_VENDOR,
                    product_id: XBOX_PRODUCT,
                    rumble: true,
                },
                state_from_xinput(
                    slot,
                    pad.wButtons as u16,
                    pad.bLeftTrigger,
                    pad.bRightTrigger,
                    pad.sThumbLX,
                    pad.sThumbLY,
                    pad.sThumbRX,
                    pad.sThumbRY,
                ),
            ));
        }
        pads
    }

    fn rumble(&mut self, pad_id: u32, strong: u16, weak: u16) {
        xinput_rumble(pad_id, strong, weak);
    }

    fn arrived(&mut self) {
        self.looked = [None; SLOTS as usize];
    }
}

/// Runs the motors of the XInput controller `pad_id` (its slot); a controller of another
/// interface has none XInput runs.
pub fn xinput_rumble(pad_id: u32, strong: u16, weak: u16) {
    use windows_sys::Win32::UI::Input::XboxController::{XInputSetState, XINPUT_VIBRATION};
    if pad_id >= SLOTS {
        return;
    }
    // The left motor is the strong, low-frequency one.
    let vibration = XINPUT_VIBRATION {
        wLeftMotorSpeed: strong,
        wRightMotorSpeed: weak,
    };
    // SAFETY: a slot index XInput takes and a valid pointer to the structure.
    unsafe { XInputSetState(pad_id, &vibration) };
}

/// The window manager's one connector to the service, for each connection the carrier makes.
struct SharedConnector(Arc<Mutex<Box<dyn Connector>>>);

impl Connector for SharedConnector {
    fn connect(&mut self, timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .connect(timeout)
    }
}

/// Carries the user's controllers to their Android until `stop` is set.
///
/// This thread reads them when Windows says something of them, and a thread of the carrier's
/// own carries what it read to the service and runs the motors, waiting on what this one
/// signals, on the service and on whether the controllers reach Android
/// ([`super::hosts::follow_controllers_reach`]).
pub fn follow(
    connector: Box<dyn Connector>,
    stop: dsa_transport::Stop,
    logger: Option<Arc<CompositorLogger>>,
) {
    // The factories of Windows.Gaming.Input's classes outlive this thread.
    crate::com_apartment::keep_for_process();
    // Windows.Gaming.Input is WinRT, used from this thread in the multithreaded apartment.
    // SAFETY: initialises COM for this thread, which ends with it.
    let _ = unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        )
    };
    let (signals, waits) = gamepads::pad_signals();
    let (ear, heard) = gamepads::pad_ear();
    // The Games page opening reads the batteries again.
    let waits = waits.tell_looks(ear.clone());
    super::hosts::follow_controllers_reach(Some(Box::new({
        let signals = signals.clone();
        move |reach| signals.active(reach)
    })));
    let carrier = {
        let (stop, logger) = (stop.clone(), logger.clone());
        let connector = Arc::new(Mutex::new(connector));
        std::thread::Builder::new()
            .name("dsa-wm-gamepads-carry".into())
            .spawn(move || {
                let mut connect = move || -> Box<dyn Connector> {
                    Box::new(SharedConnector(Arc::clone(&connector)))
                };
                let log = |line: &str| note(logger.as_deref(), line);
                gamepads::follow_events(
                    &mut connect,
                    &mut crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME),
                    BUILD,
                    waits,
                    &stop,
                    &mut xinput_rumble,
                    &log,
                );
            })
    };
    let carrier = match carrier {
        Ok(carrier) => carrier,
        Err(why) => {
            note(
                logger.as_deref(),
                &format!("gamepads: the controllers cannot be carried: {why}"),
            );
            super::hosts::follow_controllers_reach(None);
            return;
        }
    };
    let arrivals = match Arrivals::watch(&ear) {
        Ok(arrivals) => Some(arrivals),
        Err(why) => {
            note(
                logger.as_deref(),
                &format!("gamepads: Windows cannot say when a controller arrives: {why}"),
            );
            None
        }
    };
    let readings = match super::game_input::Readings::start(ear.clone()) {
        Ok(readings) => Some(readings),
        Err(why) => {
            note(
                logger.as_deref(),
                &format!("gamepads: {why}; raw input tells of the controllers' input"),
            );
            None
        }
    };
    // Raw input runs either way: it says when a controller's own report of its battery
    // changes, and where there is no GameInput, when its input does.
    let raw_input = match super::raw_input::RawInput::start(ear.clone(), readings.is_none()) {
        Ok(raw_input) => Some(raw_input),
        Err(why) => {
            note(
                logger.as_deref(),
                &if readings.is_some() {
                    format!("gamepads: {why}; no controller's own battery report is heard")
                } else {
                    format!(
                        "gamepads: {why}; a connected controller is read every {} ms",
                        gamepads::POLL.as_millis()
                    )
                },
            );
            None
        }
    };
    let battery_reports = match BatteryReports::watch(&ear) {
        Ok(reports) => Some(reports),
        Err(why) => {
            note(
                logger.as_deref(),
                &format!("gamepads: Windows cannot say when a battery changes: {why}"),
            );
            None
        }
    };
    // The controllers connected before Windows was asked to tell of them are read once now.
    ear.arrived();
    let mut pads = HostPads::default();
    let input_heard = readings.is_some() || raw_input.is_some();
    gamepads::hear(&mut pads, heard, input_heard, &signals, &stop);
    drop(battery_reports);
    drop(raw_input);
    drop(readings);
    drop(arrivals);
    super::hosts::follow_controllers_reach(None);
    let _ = carrier.join();
}

/// The first pad ID of the controllers read through Windows.Gaming.Input, past XInput's.
const RAW_FIRST_ID: u32 = 16;

/// How a controller that is not an Xbox controller lays out its buttons and axes, as
/// Windows.Gaming.Input's RawGameController reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawLayout {
    /// Sony's DualShock 4 and DualSense: Square, Cross, Circle, Triangle, L1, R1, L2, R2,
    /// Share/Create, Options, L3, R3, PS; axes left X and Y, right X, L2, R2, right Y.
    PlayStation,
    /// Nintendo's Switch Pro controller: B, A, Y, X, L, R, ZL, ZR, Minus, Plus, left and
    /// right stick, Home; axes left X and Y, right X and Y.
    SwitchPro,
    /// Anything else: the first buttons as A, B, X, Y, the shoulders, Back, Start and the
    /// sticks, and the axes as left X and Y, right X and Y.
    Generic,
}

/// The layout of a controller with these USB IDs.
pub fn raw_layout(vendor: u16, product: u16) -> RawLayout {
    match (vendor, product) {
        // DualShock 4 (both revisions, and the wireless adapter), DualSense, DualSense Edge.
        (0x054c, 0x05c4 | 0x09cc | 0x0ba0 | 0x0ce6 | 0x0df2) => RawLayout::PlayStation,
        // Switch Pro controller.
        (0x057e, 0x2009) => RawLayout::SwitchPro,
        _ => RawLayout::Generic,
    }
}

/// Which button each of a layout's buttons is, in the order the controller reports them.
fn raw_buttons(layout: RawLayout) -> &'static [u32] {
    match layout {
        RawLayout::PlayStation => &[
            buttons::X,
            buttons::A,
            buttons::B,
            buttons::Y,
            buttons::LEFT_SHOULDER,
            buttons::RIGHT_SHOULDER,
            0,
            0,
            buttons::BACK,
            buttons::START,
            buttons::LEFT_THUMB,
            buttons::RIGHT_THUMB,
            buttons::GUIDE,
        ],
        // Nintendo's A is on the right, where Android's B is, so positions are kept.
        RawLayout::SwitchPro => &[
            buttons::A,
            buttons::B,
            buttons::X,
            buttons::Y,
            buttons::LEFT_SHOULDER,
            buttons::RIGHT_SHOULDER,
            0,
            0,
            buttons::BACK,
            buttons::START,
            buttons::LEFT_THUMB,
            buttons::RIGHT_THUMB,
            buttons::GUIDE,
        ],
        RawLayout::Generic => &[
            buttons::A,
            buttons::B,
            buttons::X,
            buttons::Y,
            buttons::LEFT_SHOULDER,
            buttons::RIGHT_SHOULDER,
            buttons::BACK,
            buttons::START,
            buttons::LEFT_THUMB,
            buttons::RIGHT_THUMB,
            buttons::GUIDE,
        ],
    }
}

/// A RawGameController axis (0.0 to 1.0, 0.5 at rest) as a stick value.
pub fn raw_stick(value: f64) -> i16 {
    ((value.clamp(0.0, 1.0) * 65535.0).round() as i32 - 32768) as i16
}

/// A RawGameController axis as a trigger value.
pub fn raw_trigger(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// The directional pad bits for a GameControllerSwitchPosition (0 at rest, 1 up, clockwise
/// to 8, up left).
pub fn raw_dpad(position: i32) -> u32 {
    let (up, right, down, left) = (
        buttons::DPAD_UP,
        buttons::DPAD_RIGHT,
        buttons::DPAD_DOWN,
        buttons::DPAD_LEFT,
    );
    match position {
        1 => up,
        2 => up | right,
        3 => right,
        4 => down | right,
        5 => down,
        6 => down | left,
        7 => left,
        8 => up | left,
        _ => 0,
    }
}

/// The state of a raw controller from what it reported: its buttons, its first switch (the
/// directional pad) and its axes.
pub fn raw_state(
    pad_id: u32,
    layout: RawLayout,
    pressed: &[bool],
    dpad: i32,
    axes: &[f64],
) -> GamepadState {
    let mut held = raw_dpad(dpad);
    for (index, bit) in raw_buttons(layout).iter().enumerate() {
        if pressed.get(index).copied().unwrap_or(false) {
            held |= bit;
        }
    }
    let axis = |index: usize| axes.get(index).copied().unwrap_or(0.5);
    let trigger_button = |index: usize| pressed.get(index).copied().unwrap_or(false);
    let (right_x, right_y, left_trigger, right_trigger) = match layout {
        RawLayout::PlayStation => (
            raw_stick(axis(2)),
            raw_stick(axis(5)),
            raw_trigger(axes.get(3).copied().unwrap_or(0.0)),
            raw_trigger(axes.get(4).copied().unwrap_or(0.0)),
        ),
        // Its triggers are buttons.
        RawLayout::SwitchPro => (
            raw_stick(axis(2)),
            raw_stick(axis(3)),
            if trigger_button(6) { 255 } else { 0 },
            if trigger_button(7) { 255 } else { 0 },
        ),
        RawLayout::Generic => (
            raw_stick(axis(2)),
            raw_stick(axis(3)),
            raw_trigger(axes.get(4).copied().unwrap_or(0.0)),
            raw_trigger(axes.get(5).copied().unwrap_or(0.0)),
        ),
    };
    GamepadState {
        pad_id,
        buttons: held,
        left_x: raw_stick(axis(0)),
        left_y: raw_stick(axis(1)),
        right_x,
        right_y,
        left_trigger,
        right_trigger,
    }
}

/// How a controller Windows.Gaming.Input reads is linked, from its device identifier and
/// whether Windows says it is wireless: the HID over Bluetooth (classic or low energy) service
/// in its identifier names Bluetooth.
pub fn raw_link(device_id: &str, wireless: bool) -> GamepadLink {
    let id = device_id.to_ascii_lowercase();
    // The Human Interface Device service over Bluetooth classic, and over Bluetooth LE.
    let bluetooth = id.contains("00001124-0000-1000-8000-00805f9b34fb")
        || id.contains("00001812-0000-1000-8000-00805f9b34fb")
        || id.contains("bthenum")
        || id.contains("bthledevice");
    if bluetooth {
        GamepadLink::Bluetooth
    } else if wireless {
        GamepadLink::Wireless
    } else {
        GamepadLink::Wired
    }
}

/// A battery's charge in percent from what Windows reports in milliwatt hours.
pub fn battery_percent(remaining: i32, full: i32) -> Option<u8> {
    (full > 0 && remaining >= 0)
        .then(|| ((i64::from(remaining) * 100 / i64::from(full)).min(100)) as u8)
}

/// The controllers Windows.Gaming.Input sees that are not Xbox controllers (those come through
/// XInput, with their rumble): each with its layout from its USB IDs.
#[derive(Default)]
pub struct RawPads {
    /// The pad ID given to each controller, by its NonRoamableId.
    ids: std::collections::HashMap<String, u32>,
    /// What the Games page shows of each controller seen, by pad ID, and when its battery
    /// was read.
    details: std::collections::HashMap<u32, (GamepadDetails, Instant)>,
    /// Whether the next read reads every battery again, and whether this one does.
    battery_next: bool,
    battery_now: bool,
    warned: bool,
}

impl RawPads {
    fn read(&mut self) -> Vec<(GamepadInfo, GamepadState)> {
        self.battery_now = std::mem::take(&mut self.battery_next);
        match self.try_read() {
            Ok(pads) => pads,
            Err(why) => {
                if !self.warned {
                    eprintln!("gamepads: Windows.Gaming.Input cannot be read: {why}");
                    self.warned = true;
                }
                Vec::new()
            }
        }
    }

    fn try_read(&mut self) -> windows::core::Result<Vec<(GamepadInfo, GamepadState)>> {
        use windows::core::Interface;
        use windows::Gaming::Input::{
            GameControllerSwitchPosition, Gamepad, IGameController, RawGameController,
        };
        let mut pads = Vec::new();
        let controllers = RawGameController::RawGameControllers()?;
        for raw in controllers {
            // An Xbox controller is XInput's to read.
            if Gamepad::FromGameController(&raw.cast::<IGameController>()?).is_ok() {
                continue;
            }
            let key = raw.NonRoamableId()?.to_string();
            let next = RAW_FIRST_ID + self.ids.len() as u32;
            let pad_id = *self.ids.entry(key).or_insert(next);
            let (vendor, product) = (raw.HardwareVendorId()?, raw.HardwareProductId()?);
            let layout = raw_layout(vendor, product);
            let mut pressed = vec![false; raw.ButtonCount()?.max(0) as usize];
            let mut switches =
                vec![GameControllerSwitchPosition::Center; raw.SwitchCount()?.max(0) as usize];
            let mut axes = vec![0.5f64; raw.AxisCount()?.max(0) as usize];
            raw.GetCurrentReading(&mut pressed, &mut switches, &mut axes)?;
            let dpad = switches.first().map(|position| position.0).unwrap_or(0);
            let name = raw
                .DisplayName()
                .map(|name| name.to_string())
                .unwrap_or_default();
            let stale = self.battery_now
                || self
                    .details
                    .get(&pad_id)
                    .is_none_or(|(_, read)| read.elapsed() >= BATTERY_ON_INPUT);
            if stale {
                let id = raw
                    .NonRoamableId()
                    .map(|id| id.to_string())
                    .unwrap_or_default();
                let wireless = raw.IsWireless().unwrap_or(false);
                let battery = raw.TryGetBatteryReport().ok().and_then(|report| {
                    let remaining = report
                        .RemainingCapacityInMilliwattHours()
                        .ok()?
                        .Value()
                        .ok()?;
                    let full = report
                        .FullChargeCapacityInMilliwattHours()
                        .ok()?
                        .Value()
                        .ok()?;
                    battery_percent(remaining, full)
                });
                let details = GamepadDetails {
                    key: format!("gameinput:{id}"),
                    interface_name: "GameInput".into(),
                    link: raw_link(&id, wireless),
                    battery_percent: battery,
                };
                self.details.insert(pad_id, (details, Instant::now()));
            }
            pads.push((
                GamepadInfo {
                    pad_id,
                    name: if name.is_empty() {
                        format!("Gamepad {pad_id}")
                    } else {
                        name
                    },
                    vendor_id: vendor,
                    product_id: product,
                    rumble: false,
                },
                raw_state(pad_id, layout, &pressed, dpad, &axes),
            ));
        }
        Ok(pads)
    }
}

/// Windows.Gaming.Input's word that a controller arrived or left, told to an ear for as long
/// as this lives: `Gamepad`'s for the Xbox and XInput-compatible controllers, and
/// `RawGameController`'s for every controller.
struct Arrivals {
    gamepad_added: Option<i64>,
    gamepad_removed: Option<i64>,
    raw_added: Option<i64>,
    raw_removed: Option<i64>,
}

impl Arrivals {
    fn watch(ear: &PadEar) -> windows::core::Result<Arrivals> {
        use windows::Foundation::EventHandler;
        use windows::Gaming::Input::{Gamepad, RawGameController};
        // Each registration is kept as soon as it is made, so a later one that fails leaves
        // nothing registered behind it.
        let mut arrivals = Arrivals {
            gamepad_added: None,
            gamepad_removed: None,
            raw_added: None,
            raw_removed: None,
        };
        let gamepad = |ear: PadEar| {
            EventHandler::<Gamepad>::new(move |_, _| {
                ear.arrived();
                Ok(())
            })
        };
        let raw = |ear: PadEar| {
            EventHandler::<RawGameController>::new(move |_, _| {
                ear.arrived();
                Ok(())
            })
        };
        arrivals.gamepad_added = Some(Gamepad::GamepadAdded(&gamepad(ear.clone()))?);
        arrivals.gamepad_removed = Some(Gamepad::GamepadRemoved(&gamepad(ear.clone()))?);
        arrivals.raw_added = Some(RawGameController::RawGameControllerAdded(
            &raw(ear.clone()),
        )?);
        arrivals.raw_removed = Some(RawGameController::RawGameControllerRemoved(&raw(
            ear.clone()
        ))?);
        Ok(arrivals)
    }
}

impl Drop for Arrivals {
    fn drop(&mut self) {
        use windows::Gaming::Input::{Gamepad, RawGameController};
        if let Some(token) = self.gamepad_added {
            let _ = Gamepad::RemoveGamepadAdded(token);
        }
        if let Some(token) = self.gamepad_removed {
            let _ = Gamepad::RemoveGamepadRemoved(token);
        }
        if let Some(token) = self.raw_added {
            let _ = RawGameController::RemoveRawGameControllerAdded(token);
        }
        if let Some(token) = self.raw_removed {
            let _ = RawGameController::RemoveRawGameControllerRemoved(token);
        }
    }
}

/// The container of the computer itself, which holds its own batteries: every device inside
/// the PC is in it, and a device plugged in or paired has a container of its own.
const COMPUTER_CONTAINER: windows::core::GUID =
    windows::core::GUID::from_u128(0x00000000_0000_0000_ffff_ffffffffffff);

/// The property that names a device's container.
const CONTAINER_ID: &str = "System.Devices.ContainerId";

/// Windows' word that a battery outside the computer changed, told to an ear
/// ([`PadEar::battery`]) for as long as this lives: a `DeviceWatcher` of the battery
/// controllers (`Battery.GetDeviceSelector`), and each one's `Battery.ReportUpdated`, which
/// Windows raises when its charge, capacity or status changes. A controller whose battery
/// Windows lists among the batteries (a HID power device) is heard this way. The computer's
/// own batteries are left out, so its charging wakes nothing here.
struct BatteryReports {
    watcher: windows::Devices::Enumeration::DeviceWatcher,
    tokens: [i64; 3],
    batteries:
        Arc<Mutex<std::collections::HashMap<String, (windows::Devices::Power::Battery, i64)>>>,
}

impl BatteryReports {
    fn watch(ear: &PadEar) -> windows::core::Result<BatteryReports> {
        use windows::core::{IInspectable, Interface, HSTRING};
        use windows::Devices::Enumeration::{
            DeviceInformation, DeviceInformationUpdate, DeviceWatcher,
        };
        use windows::Devices::Power::Battery;
        use windows::Foundation::{IReference, TypedEventHandler};
        let selector = Battery::GetDeviceSelector()?;
        let properties: windows_collections::IIterable<HSTRING> =
            vec![HSTRING::from(CONTAINER_ID)].into();
        let watcher = DeviceInformation::CreateWatcherAqsFilterAndAdditionalProperties(
            &selector,
            &properties,
        )?;
        let batteries: Arc<Mutex<std::collections::HashMap<String, (Battery, i64)>>> =
            Arc::default();
        let added = {
            let (ear, batteries) = (ear.clone(), Arc::clone(&batteries));
            watcher.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(
                move |_, info| {
                    let Some(info) = info.as_ref() else {
                        return Ok(());
                    };
                    let container = info
                        .Properties()
                        .and_then(|properties| properties.Lookup(&HSTRING::from(CONTAINER_ID)))
                        .and_then(|value| value.cast::<IReference<windows::core::GUID>>())
                        .and_then(|value| value.Value());
                    if container.is_ok_and(|container| container == COMPUTER_CONTAINER) {
                        return Ok(());
                    }
                    let id = info.Id()?;
                    let battery = Battery::FromIdAsync(&id)?.join()?;
                    let told = ear.clone();
                    let token = battery.ReportUpdated(
                        &TypedEventHandler::<Battery, IInspectable>::new(move |_, _| {
                            told.battery();
                            Ok(())
                        }),
                    )?;
                    batteries
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id.to_string(), (battery, token));
                    // A battery that comes may be a controller's that has just arrived.
                    ear.battery();
                    Ok(())
                },
            ))?
        };
        let removed = {
            let batteries = Arc::clone(&batteries);
            watcher.Removed(
                &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(
                    move |_, update| {
                        let Some(update) = update.as_ref() else {
                            return Ok(());
                        };
                        let gone = batteries
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&update.Id()?.to_string());
                        if let Some((battery, token)) = gone {
                            let _ = battery.RemoveReportUpdated(token);
                        }
                        Ok(())
                    },
                ),
            )?
        };
        // A watcher lists its devices only with a handler for each of its three events; a
        // battery's update is heard through its own report.
        let updated = watcher
            .Updated(
                &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(|_, _| Ok(())),
            )?;
        let reports = BatteryReports {
            watcher,
            tokens: [added, removed, updated],
            batteries,
        };
        reports.watcher.Start()?;
        Ok(reports)
    }
}

// SAFETY: a WinRT device watcher and batteries are agile, and may be stopped and have their
// handlers removed from any thread.
unsafe impl Send for BatteryReports {}

impl Drop for BatteryReports {
    fn drop(&mut self) {
        let _ = self.watcher.Stop();
        let [added, removed, updated] = self.tokens;
        let _ = self.watcher.RemoveAdded(added);
        let _ = self.watcher.RemoveRemoved(removed);
        let _ = self.watcher.RemoveUpdated(updated);
        let batteries =
            std::mem::take(&mut *self.batteries.lock().unwrap_or_else(|e| e.into_inner()));
        for (_, (battery, token)) in batteries {
            let _ = battery.RemoveReportUpdated(token);
        }
    }
}

/// Every controller the user has: the Xbox ones through XInput, the rest through
/// Windows.Gaming.Input.
#[derive(Default)]
pub struct HostPads {
    xinput: XInputPads,
    raw: RawPads,
}

impl GamepadSource for HostPads {
    fn read(&mut self) -> Vec<(GamepadInfo, GamepadState)> {
        let mut pads = self.xinput.read();
        pads.extend(self.raw.read());
        pads
    }

    fn rumble(&mut self, pad_id: u32, strong: u16, weak: u16) {
        self.xinput.rumble(pad_id, strong, weak);
    }

    fn arrived(&mut self) {
        self.xinput.arrived();
    }

    fn battery(&mut self) {
        self.xinput.battery_next = true;
        self.raw.battery_next = true;
    }

    /// Windows.Gaming.Input knows a controller as soon as it arrives, before XInput may have
    /// given it a slot.
    fn connected(&mut self) -> Option<bool> {
        use windows::Gaming::Input::RawGameController;
        RawGameController::RawGameControllers()
            .and_then(|controllers| controllers.Size())
            .ok()
            .map(|count| count > 0)
    }

    fn details(&mut self, info: &GamepadInfo) -> GamepadDetails {
        if info.pad_id < SLOTS {
            return self.xinput.details(info.pad_id);
        }
        self.raw
            .details
            .get(&info.pad_id)
            .map(|(details, _)| details.clone())
            .unwrap_or_else(|| GamepadDetails::of(info))
    }
}

#[cfg(test)]
mod raw_tests {
    use super::*;

    #[test]
    fn fr44_the_games_page_learns_each_controllers_link_and_battery() {
        assert_eq!(xinput_battery(1, 3), (GamepadLink::Wired, None));
        assert_eq!(xinput_battery(3, 2), (GamepadLink::Wireless, Some(60)));
        assert_eq!(xinput_battery(2, 0), (GamepadLink::Wireless, Some(0)));
        assert_eq!(xinput_battery(0, 0), (GamepadLink::Unknown, None));
        let bluetooth = r"\\?\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&0002054c_PID&0ce6#9&1";
        assert_eq!(raw_link(bluetooth, true), GamepadLink::Bluetooth);
        assert_eq!(
            raw_link(r"\\?\HID#VID_054C&PID_0CE6#7&1", false),
            GamepadLink::Wired
        );
        assert_eq!(
            raw_link(r"\\?\HID#VID_054C&PID_0CE6#7&1", true),
            GamepadLink::Wireless
        );
        assert_eq!(battery_percent(2500, 5000), Some(50));
        assert_eq!(battery_percent(6000, 5000), Some(100));
        assert_eq!(battery_percent(10, 0), None);
    }

    #[test]
    fn fr30_a_dualsense_and_a_switch_pro_controller_get_their_own_layouts() {
        assert_eq!(raw_layout(0x054c, 0x0ce6), RawLayout::PlayStation);
        assert_eq!(raw_layout(0x054c, 0x05c4), RawLayout::PlayStation);
        assert_eq!(raw_layout(0x057e, 0x2009), RawLayout::SwitchPro);
        assert_eq!(raw_layout(0x1234, 0x5678), RawLayout::Generic);
    }

    #[test]
    fn fr30_a_playstation_controllers_cross_is_android_a_and_its_axes_land_where_they_belong() {
        let mut pressed = vec![false; 14];
        pressed[1] = true; // Cross
        pressed[3] = true; // Triangle
        let axes = [0.0, 1.0, 0.5, 1.0, 0.0, 0.5];
        let state = raw_state(16, RawLayout::PlayStation, &pressed, 3, &axes);
        assert_eq!(state.buttons, buttons::A | buttons::Y | buttons::DPAD_RIGHT);
        assert_eq!(state.left_x, -32768);
        assert_eq!(state.left_y, 32767);
        assert_eq!(state.left_trigger, 255);
        assert_eq!(state.right_trigger, 0);
    }

    #[test]
    fn fr30_a_switch_pro_controllers_triggers_are_buttons_and_an_unknown_pad_reads_generically() {
        let mut pressed = vec![false; 14];
        pressed[7] = true; // ZR
        let state = raw_state(17, RawLayout::SwitchPro, &pressed, 0, &[0.5; 4]);
        assert_eq!((state.left_trigger, state.right_trigger), (0, 255));
        assert_eq!(state.buttons, 0);
        let mut pressed = vec![false; 4];
        pressed[0] = true;
        let state = raw_state(18, RawLayout::Generic, &pressed, 8, &[]);
        assert_eq!(
            state.buttons,
            buttons::A | buttons::DPAD_UP | buttons::DPAD_LEFT
        );
        assert_eq!(state.left_x, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr30_xinputs_buttons_become_androids_gamepad_buttons() {
        assert_eq!(
            buttons_from_xinput(xinput::A | xinput::DPAD_LEFT | xinput::RIGHT_SHOULDER),
            buttons::A | buttons::DPAD_LEFT | buttons::RIGHT_SHOULDER
        );
        assert_eq!(buttons_from_xinput(0), 0);
        assert_eq!(buttons_from_xinput(0xffff) & buttons::GUIDE, 0);
    }

    #[test]
    fn fr30_a_stick_pushed_up_reads_as_up_in_android() {
        let state = state_from_xinput(1, 0, 10, 255, 100, 32767, -32768, -32768);
        assert_eq!(state.pad_id, 1);
        assert_eq!(state.left_y, -32767);
        assert_eq!(state.right_x, -32768);
        assert_eq!(state.right_y, 32767);
        assert_eq!((state.left_trigger, state.right_trigger), (10, 255));
    }
}
