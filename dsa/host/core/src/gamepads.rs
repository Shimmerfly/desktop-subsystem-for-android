//! The host's game controllers, which the guest shows its apps as gamepad input devices.
//!
//! The platform reads the controllers the user's session has (on Windows, through XInput) and
//! hands each change to the user's window manager, which passes it over the local API to the
//! service, and the service to the user's Android. The guest's control daemon makes each
//! controller a gamepad device of its own, so a game sees it as it would a USB or Bluetooth
//! gamepad: its buttons, sticks and triggers, its connection and disconnection, and its rumble,
//! which comes back the same way.
//!
//! Nothing here names a host operating system API.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dsa_protocol::control;
use dsa_protocol::host_api::types;
use dsa_transport::{Closer, Connector, Stop};

use crate::host_api::GamepadStream;
use crate::host_api::{ClientError, GamepadSender, HostApiClient};

/// The most controllers the guest is shown at once. XInput has four; this leaves room for
/// another kind of controller beside them.
pub const MAX_PADS: usize = 8;

/// The longest controller name passed on, in bytes.
pub const MAX_NAME: usize = 128;

/// The bits of [`GamepadState::buttons`], the same as the control protocol's `GamepadButton`.
pub mod buttons {
    pub const A: u32 = 1;
    pub const B: u32 = 2;
    pub const X: u32 = 4;
    pub const Y: u32 = 8;
    pub const LEFT_SHOULDER: u32 = 16;
    pub const RIGHT_SHOULDER: u32 = 32;
    pub const BACK: u32 = 64;
    pub const START: u32 = 128;
    pub const GUIDE: u32 = 256;
    pub const LEFT_THUMB: u32 = 512;
    pub const RIGHT_THUMB: u32 = 1024;
    pub const DPAD_UP: u32 = 2048;
    pub const DPAD_DOWN: u32 = 4096;
    pub const DPAD_LEFT: u32 = 8192;
    pub const DPAD_RIGHT: u32 = 16384;
    /// Every bit a controller may set.
    pub const ALL: u32 = 32767;
}

/// A controller that was connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamepadInfo {
    pub pad_id: u32,
    pub name: String,
    pub vendor_id: u16,
    pub product_id: u16,
    /// Whether it can rumble.
    pub rumble: bool,
}

/// Everything a controller's buttons, sticks and triggers say at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GamepadState {
    pub pad_id: u32,
    /// The buttons held, one bit each ([`buttons`]).
    pub buttons: u32,
    /// The sticks, from -32768 (left, or up) to 32767 (right, or down).
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
    /// The triggers, from 0 to 255.
    pub left_trigger: u8,
    pub right_trigger: u8,
}

/// A change to the host's controllers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GamepadEvent {
    Connected(GamepadInfo),
    Disconnected { pad_id: u32 },
    State(GamepadState),
}

impl GamepadEvent {
    pub fn pad_id(&self) -> u32 {
        match self {
            GamepadEvent::Connected(info) => info.pad_id,
            GamepadEvent::Disconnected { pad_id } => *pad_id,
            GamepadEvent::State(state) => state.pad_id,
        }
    }
}

/// A rumble effect an app plays on a controller: the strong (low frequency) and weak (high
/// frequency) motors from 0 to 65535, for `duration_ms` (0 until the next one).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GamepadRumble {
    pub pad_id: u32,
    pub strong: u16,
    pub weak: u16,
    pub duration_ms: u32,
}

impl GamepadRumble {
    /// The rumble a guest's message asks for, its strengths kept to what a motor takes.
    pub fn from_control(rumble: &control::GamepadRumble) -> GamepadRumble {
        GamepadRumble {
            pad_id: rumble.pad_id,
            strong: rumble.strong.min(u32::from(u16::MAX)) as u16,
            weak: rumble.weak.min(u32::from(u16::MAX)) as u16,
            duration_ms: rumble.duration_ms,
        }
    }
}

/// How a controller is linked to the computer, as far as the platform can tell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GamepadLink {
    #[default]
    Unknown,
    Wired,
    Wireless,
    Bluetooth,
}

impl GamepadLink {
    pub fn name(self) -> &'static str {
        match self {
            GamepadLink::Unknown => "unknown",
            GamepadLink::Wired => "wired",
            GamepadLink::Wireless => "wireless",
            GamepadLink::Bluetooth => "bluetooth",
        }
    }

    pub fn from_wire(link: i32) -> GamepadLink {
        match types::GamepadLink::try_from(link) {
            Ok(types::GamepadLink::Wired) => GamepadLink::Wired,
            Ok(types::GamepadLink::Wireless) => GamepadLink::Wireless,
            Ok(types::GamepadLink::Bluetooth) => GamepadLink::Bluetooth,
            _ => GamepadLink::Unknown,
        }
    }

    pub fn to_wire(self) -> i32 {
        (match self {
            GamepadLink::Unknown => types::GamepadLink::Unknown,
            GamepadLink::Wired => types::GamepadLink::Wired,
            GamepadLink::Wireless => types::GamepadLink::Wireless,
            GamepadLink::Bluetooth => types::GamepadLink::Bluetooth,
        }) as i32
    }
}

/// What the Games page shows of a controller beyond what Android is told.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GamepadDetails {
    /// Names the controller for the user's choice: stable while it stays connected and, where
    /// the platform can, after it comes back.
    pub key: String,
    /// Which of the host's interfaces reads it ("XInput", "GameInput").
    pub interface_name: String,
    pub link: GamepadLink,
    /// The battery's charge in percent; `None` when there is none the host can read.
    pub battery_percent: Option<u8>,
}

impl GamepadDetails {
    /// What a platform that knows no more says of a controller: a key from its pad ID.
    pub fn of(info: &GamepadInfo) -> GamepadDetails {
        GamepadDetails {
            key: format!("pad:{}", info.pad_id),
            ..GamepadDetails::default()
        }
    }
}

/// A controller as the Games page lists it: what the host sees of it, whether the user gives
/// it to Android, and its state now, read whether Android has it or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamepadReport {
    pub info: GamepadInfo,
    pub details: GamepadDetails,
    /// Whether the user gives it to Android.
    pub android: bool,
    pub state: GamepadState,
}

impl GamepadReport {
    pub fn to_wire(&self) -> types::GamepadReport {
        types::GamepadReport {
            key: self.details.key.clone(),
            name: clean_name(&self.info.name),
            interface_name: self.details.interface_name.clone(),
            link: self.details.link.to_wire(),
            battery_percent: self
                .details
                .battery_percent
                .map_or(-1, |percent| i32::from(percent.min(100))),
            rumble: self.info.rumble,
            android: self.android,
            pad_id: self.info.pad_id,
            state: Some(types::GamepadState {
                pad_id: self.info.pad_id,
                buttons: self.state.buttons & buttons::ALL,
                left_x: i32::from(self.state.left_x),
                left_y: i32::from(self.state.left_y),
                right_x: i32::from(self.state.right_x),
                right_y: i32::from(self.state.right_y),
                left_trigger: u32::from(self.state.left_trigger),
                right_trigger: u32::from(self.state.right_trigger),
            }),
        }
    }

    pub fn from_wire(report: &types::GamepadReport) -> GamepadReport {
        let state = report.state.unwrap_or_default();
        let stick = |value: i32| value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let trigger = |value: u32| value.min(255) as u8;
        GamepadReport {
            info: GamepadInfo {
                pad_id: report.pad_id,
                name: clean_name(&report.name),
                vendor_id: 0,
                product_id: 0,
                rumble: report.rumble,
            },
            details: GamepadDetails {
                key: report.key.chars().take(MAX_NAME).collect(),
                interface_name: report.interface_name.chars().take(32).collect(),
                link: GamepadLink::from_wire(report.link),
                battery_percent: u8::try_from(report.battery_percent)
                    .ok()
                    .map(|percent| percent.min(100)),
            },
            android: report.android,
            state: GamepadState {
                pad_id: report.pad_id,
                buttons: state.buttons & buttons::ALL,
                left_x: stick(state.left_x),
                left_y: stick(state.left_y),
                right_x: stick(state.right_x),
                right_y: stick(state.right_y),
                left_trigger: trigger(state.left_trigger),
                right_trigger: trigger(state.right_trigger),
            },
        }
    }
}

/// What the service sends on a connection that carries the controllers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromService {
    /// An app in Android plays a rumble effect.
    Rumble(GamepadRumble),
    /// The keys of the controllers the user keeps away from Android, now.
    Choices(Vec<String>),
    /// The Games page's rumble test on the controller of `key`.
    TestRumble {
        key: String,
        strong: u16,
        weak: u16,
        duration_ms: u32,
    },
}

/// The longest rumble test.
pub const MAX_TEST_RUMBLE_MS: u32 = 2000;

/// How often at most the window manager tells the service the controllers' states for the
/// Games page's input test: about as often as a screen shows them.
pub const INVENTORY_STATE_EVERY: Duration = Duration::from_millis(33);

/// Whether the window manager tells the service the controllers now: at once when one came or
/// went or changed anything but its state (its battery, the user's choice), and for a change
/// of state alone at most every [`INVENTORY_STATE_EVERY`].
pub fn inventory_due(
    last: Option<&[GamepadReport]>,
    now: &[GamepadReport],
    since_last: Duration,
) -> bool {
    let Some(last) = last else {
        return true;
    };
    let same_but_state = last.len() == now.len()
        && last
            .iter()
            .zip(now)
            .all(|(a, b)| a.info == b.info && a.details == b.details && a.android == b.android);
    if !same_but_state {
        return true;
    }
    let states_changed = last.iter().zip(now).any(|(a, b)| a.state != b.state);
    states_changed && since_last >= INVENTORY_STATE_EVERY
}

/// What the service hands a window manager's connection that carries the controllers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubCommand {
    Choices(Vec<String>),
    TestRumble {
        key: String,
        strong: u16,
        weak: u16,
        duration_ms: u32,
    },
}

#[derive(Default)]
struct HubUser {
    inventory: Vec<GamepadReport>,
    watchers: Vec<(u64, crate::queue::Sender<HubCommand>)>,
}

/// The service's view of each user's controllers: the latest list the user's window manager
/// sent, and a way to reach the window manager's connection with the user's choices and the
/// Games page's rumble test.
#[derive(Default)]
pub struct GamepadHub {
    users: Mutex<HashMap<String, HubUser>>,
    next_id: AtomicU64,
}

impl GamepadHub {
    /// A window manager of `user` carries the controllers from now on: its ID, and what the
    /// service sends it.
    pub fn join(&self, user: &str) -> (u64, crate::queue::Receiver<HubCommand>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = crate::queue::channel();
        self.lock()
            .entry(user.to_string())
            .or_default()
            .watchers
            .push((id, sender));
        (id, receiver)
    }

    /// The window manager `id` of `user` went away. With the last one, so does the list.
    pub fn leave(&self, user: &str, id: u64) {
        let mut users = self.lock();
        if let Some(entry) = users.get_mut(user) {
            entry.watchers.retain(|(known, _)| *known != id);
            if entry.watchers.is_empty() {
                users.remove(user);
            }
        }
    }

    /// The latest list of `user`'s controllers.
    pub fn report(&self, user: &str, inventory: Vec<GamepadReport>) {
        if let Some(entry) = self.lock().get_mut(user) {
            entry.inventory = inventory;
        }
    }

    /// `user`'s controllers, each with its choice as `not_in_android` says, and whether a
    /// window manager reads them.
    pub fn list(&self, user: &str, not_in_android: &[String]) -> (Vec<GamepadReport>, bool) {
        match self.lock().get(user) {
            Some(entry) => (
                entry
                    .inventory
                    .iter()
                    .map(|report| GamepadReport {
                        android: !not_in_android.contains(&report.details.key),
                        ..report.clone()
                    })
                    .collect(),
                !entry.watchers.is_empty(),
            ),
            None => (Vec::new(), false),
        }
    }

    /// Hands `command` to every window manager of `user`; false when none carries the
    /// controllers.
    pub fn send(&self, user: &str, command: HubCommand) -> bool {
        let mut users = self.lock();
        let Some(entry) = users.get_mut(user) else {
            return false;
        };
        entry
            .watchers
            .retain(|(_, sender)| sender.send(command.clone()).is_ok());
        !entry.watchers.is_empty()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, HubUser>> {
        self.users.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `name` cut to [`MAX_NAME`] bytes at a character boundary, without control characters.
fn clean_name(name: &str) -> String {
    let mut clean: String = name.chars().filter(|c| !c.is_control()).collect();
    if clean.len() > MAX_NAME {
        let mut end = MAX_NAME;
        while !clean.is_char_boundary(end) {
            end -= 1;
        }
        clean.truncate(end);
    }
    if clean.trim().is_empty() {
        "Gamepad".into()
    } else {
        clean
    }
}

impl GamepadEvent {
    /// The control message that carries this change to the guest.
    pub fn to_control(&self) -> control::envelope::Body {
        use control::envelope::Body;
        match self {
            GamepadEvent::Connected(info) => Body::GamepadConnected(control::GamepadConnected {
                pad_id: info.pad_id,
                name: clean_name(&info.name),
                vendor_id: u32::from(info.vendor_id),
                product_id: u32::from(info.product_id),
                rumble: info.rumble,
            }),
            GamepadEvent::Disconnected { pad_id } => {
                Body::GamepadDisconnected(control::GamepadDisconnected { pad_id: *pad_id })
            }
            GamepadEvent::State(state) => Body::GamepadState(control::GamepadState {
                pad_id: state.pad_id,
                buttons: state.buttons & buttons::ALL,
                left_x: i32::from(state.left_x),
                left_y: i32::from(state.left_y),
                right_x: i32::from(state.right_x),
                right_y: i32::from(state.right_y),
                left_trigger: u32::from(state.left_trigger),
                right_trigger: u32::from(state.right_trigger),
            }),
        }
    }
}

/// The controllers connected now and the latest state of each, so a guest that comes (a new
/// boot, a control daemon that restarted, a thaw) is given them all.
#[derive(Debug, Clone, Default)]
pub struct GamepadTable {
    pads: Vec<(GamepadInfo, Option<GamepadState>)>,
}

impl GamepadTable {
    pub fn new() -> GamepadTable {
        GamepadTable::default()
    }

    /// Takes in a change, and says whether the guest is to be told of it: a state of a
    /// controller that is not connected, a second connection of one that is, a disconnection
    /// of one that is not, a state that changed nothing, and a controller past [`MAX_PADS`]
    /// are not.
    pub fn apply(&mut self, event: &GamepadEvent) -> bool {
        let index = self
            .pads
            .iter()
            .position(|(info, _)| info.pad_id == event.pad_id());
        match (event, index) {
            (GamepadEvent::Connected(_), Some(_)) => false,
            (GamepadEvent::Connected(info), None) => {
                if self.pads.len() >= MAX_PADS {
                    return false;
                }
                self.pads.push((info.clone(), None));
                true
            }
            (GamepadEvent::Disconnected { .. }, Some(index)) => {
                self.pads.remove(index);
                true
            }
            (GamepadEvent::Disconnected { .. }, None) => false,
            (GamepadEvent::State(state), Some(index)) => {
                let last = &mut self.pads[index].1;
                if *last == Some(*state) {
                    return false;
                }
                *last = Some(*state);
                true
            }
            (GamepadEvent::State(_), None) => false,
        }
    }

    /// What a guest that has just come is told: every controller, then its latest state.
    pub fn replay(&self) -> Vec<GamepadEvent> {
        let mut events = Vec::new();
        for (info, state) in &self.pads {
            events.push(GamepadEvent::Connected(info.clone()));
            if let Some(state) = state {
                events.push(GamepadEvent::State(*state));
            }
        }
        events
    }

    /// The controllers connected now.
    pub fn connected(&self) -> Vec<u32> {
        self.pads.iter().map(|(info, _)| info.pad_id).collect()
    }
}

/// Reads the host's controllers for [`hear`], and runs their motors.
pub trait GamepadSource {
    /// The controllers connected now, each with its state now.
    fn read(&mut self) -> Vec<(GamepadInfo, GamepadState)>;
    /// Runs a controller's motors at these strengths until told otherwise.
    fn rumble(&mut self, pad_id: u32, strong: u16, weak: u16);
    /// What the Games page shows of a controller [`GamepadSource::read`] returned: its key,
    /// interface, link and battery. A platform that knows none of them keys it by its pad ID.
    fn details(&mut self, info: &GamepadInfo) -> GamepadDetails {
        GamepadDetails::of(info)
    }
    /// A controller came or went: the next read looks for every controller, however recently
    /// it last looked.
    fn arrived(&mut self) {}
    /// A controller's battery may have changed, or the user opened the Games page: the next
    /// read reads every controller's battery again, however recently it last did.
    fn battery(&mut self) {}
    /// Whether the platform itself says a controller is connected, which a read may not see
    /// yet (a controller whose slot is not given out yet); `None` when only a read can tell.
    fn connected(&mut self) -> Option<bool> {
        None
    }
}

/// The controllers of `now` the user gives to Android: those whose key is not among
/// `not_in_android`.
pub fn given_to_android(
    now: &[(GamepadInfo, GamepadState, GamepadDetails)],
    not_in_android: &[String],
) -> Vec<(GamepadInfo, GamepadState)> {
    now.iter()
        .filter(|(_, _, details)| !not_in_android.contains(&details.key))
        .map(|(info, state, _)| (info.clone(), *state))
        .collect()
}

/// Whether the controllers reach Android: while one of its windows is the active window, as
/// the keyboard does, and also while no window of Android is but the last one that was shows
/// an app that keeps its focus (the Games page's "keep game focus"), so a game that keeps
/// running in the background can still be played with a controller.
pub fn controllers_reach_android(any_window_active: bool, last_active_keeps_focus: bool) -> bool {
    any_window_active || last_active_keeps_focus
}

/// How often [`hear`] reads a connected controller where the platform cannot tell when one
/// sends input: a little faster than a game's frames.
pub const POLL: Duration = Duration::from_millis(8);

/// How long [`follow_events`] waits for the service to answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// What reading the controllers changed, compared with the controllers `known`: the new
/// ones, those that are gone, and each state. While `active` is false (no window of the
/// user's Android is in front) every state reads as nothing held, so a game does not act on
/// what the user does in another program.
pub fn changes(
    known: &[u32],
    now: &[(GamepadInfo, GamepadState)],
    active: bool,
) -> Vec<GamepadEvent> {
    let mut events = Vec::new();
    for pad_id in known {
        if !now.iter().any(|(info, _)| info.pad_id == *pad_id) {
            events.push(GamepadEvent::Disconnected { pad_id: *pad_id });
        }
    }
    for (info, state) in now {
        if !known.contains(&info.pad_id) {
            events.push(GamepadEvent::Connected(info.clone()));
        }
        let state = if active {
            GamepadState {
                pad_id: info.pad_id,
                ..*state
            }
        } else {
            GamepadState {
                pad_id: info.pad_id,
                ..GamepadState::default()
            }
        };
        events.push(GamepadEvent::State(state));
    }
    events
}

/// Where a [`Link`] sends the controllers: the service's connection.
pub trait PadSink {
    fn report(&mut self, inventory: &[GamepadReport]) -> Result<(), ClientError>;
    fn send(&mut self, event: &GamepadEvent) -> Result<(), ClientError>;
}

impl PadSink for GamepadStream {
    fn report(&mut self, inventory: &[GamepadReport]) -> Result<(), ClientError> {
        GamepadStream::report(self, inventory)
    }
    fn send(&mut self, event: &GamepadEvent) -> Result<(), ClientError> {
        GamepadStream::send(self, event)
    }
}

impl PadSink for GamepadSender {
    fn report(&mut self, inventory: &[GamepadReport]) -> Result<(), ClientError> {
        GamepadSender::report(self, inventory)
    }
    fn send(&mut self, event: &GamepadEvent) -> Result<(), ClientError> {
        GamepadSender::send(self, event)
    }
}

/// One connection's carrying of the controllers ([`follow_events`]): which controllers Android
/// has, the user's choices, the list the Games page sees, and the rumbles playing.
pub struct Link {
    table: GamepadTable,
    rumbling: Vec<(u32, Instant)>,
    not_in_android: Vec<String>,
    /// What the Games page was told last, and when.
    reported: Option<(Vec<GamepadReport>, Instant)>,
    /// Whether a change of state waits to be told the Games page (at most every
    /// [`INVENTORY_STATE_EVERY`]).
    report_waiting: bool,
    /// The controllers as read last.
    read: Vec<(GamepadInfo, GamepadState, GamepadDetails)>,
}

impl Default for Link {
    fn default() -> Link {
        Link::new()
    }
}

impl Link {
    /// A new connection knows no controller, and no choice until the service says.
    pub fn new() -> Link {
        Link {
            table: GamepadTable::new(),
            rumbling: Vec::new(),
            not_in_android: Vec::new(),
            reported: None,
            report_waiting: false,
            read: Vec::new(),
        }
    }

    /// The controllers read now: the Games page hears of them when [`inventory_due`] says,
    /// and Android of every change of those the user gives it. `active` says whether a window
    /// of the user's Android is in front. An error means the connection has ended.
    pub fn pads(
        &mut self,
        read: Vec<(GamepadInfo, GamepadState, GamepadDetails)>,
        active: bool,
        sink: &mut dyn PadSink,
        log: &dyn Fn(&str),
    ) -> Result<(), ClientError> {
        self.read = read;
        self.carry(active, sink, log)
    }

    /// Tells the service again what the controllers read last say now (after the user's
    /// choices changed, a window came in front, or a held report's time came).
    pub fn carry(
        &mut self,
        active: bool,
        sink: &mut dyn PadSink,
        log: &dyn Fn(&str),
    ) -> Result<(), ClientError> {
        let inventory: Vec<GamepadReport> = self
            .read
            .iter()
            .map(|(info, state, details)| GamepadReport {
                info: info.clone(),
                details: details.clone(),
                android: !self.not_in_android.contains(&details.key),
                state: *state,
            })
            .collect();
        let since = self
            .reported
            .as_ref()
            .map_or(Duration::MAX, |(_, at)| at.elapsed());
        let last = self.reported.as_ref().map(|(list, _)| list.as_slice());
        if inventory_due(last, &inventory, since) {
            sink.report(&inventory)?;
            self.reported = Some((inventory, Instant::now()));
            self.report_waiting = false;
        } else {
            self.report_waiting = last.is_some_and(|last| last != inventory.as_slice());
        }
        let now = given_to_android(&self.read, &self.not_in_android);
        for event in changes(&self.table.connected(), &now, active) {
            match &event {
                GamepadEvent::Connected(info) => log(&format!("gamepads: {} connected", info.name)),
                GamepadEvent::Disconnected { pad_id } => {
                    log(&format!("gamepads: controller {pad_id} disconnected"))
                }
                GamepadEvent::State(_) => {}
            }
            if self.table.apply(&event) {
                sink.send(&event)?;
            }
        }
        Ok(())
    }

    /// What the service sent: a rumble to play, the user's choices (true when they changed,
    /// and the controllers are to be carried again), or the Games page's test. `rumble` runs a
    /// controller's motors.
    pub fn message(
        &mut self,
        message: FromService,
        rumble: &mut dyn FnMut(u32, u16, u16),
        log: &dyn Fn(&str),
    ) -> bool {
        let effect = match message {
            FromService::Rumble(effect) => self
                .table
                .connected()
                .contains(&effect.pad_id)
                .then_some(effect),
            FromService::Choices(keys) => {
                let changed = keys != self.not_in_android;
                if changed {
                    log(&format!(
                        "gamepads: {} controller(s) kept away from Android",
                        keys.len()
                    ));
                }
                self.not_in_android = keys;
                return changed;
            }
            // The test runs on the controller the page names, whether Android has it or not,
            // and never longer than a moment.
            FromService::TestRumble {
                key,
                strong,
                weak,
                duration_ms,
            } => self
                .read
                .iter()
                .find(|(_, _, details)| details.key == key)
                .filter(|(info, _, _)| info.rumble)
                .map(|(info, _, _)| GamepadRumble {
                    pad_id: info.pad_id,
                    strong,
                    weak,
                    duration_ms: duration_ms.clamp(1, MAX_TEST_RUMBLE_MS),
                }),
        };
        if let Some(effect) = effect {
            rumble(effect.pad_id, effect.strong, effect.weak);
            self.rumbling.retain(|(pad_id, _)| *pad_id != effect.pad_id);
            let playing = effect.strong > 0 || effect.weak > 0;
            if playing && effect.duration_ms > 0 {
                let length = Duration::from_millis(effect.duration_ms.into());
                self.rumbling.push((effect.pad_id, Instant::now() + length));
            }
        }
        false
    }

    /// Stops the rumbles whose time is over at `now`.
    pub fn expire(&mut self, now: Instant, rumble: &mut dyn FnMut(u32, u16, u16)) {
        self.rumbling.retain(|(pad_id, until)| {
            if now >= *until {
                rumble(*pad_id, 0, 0);
                false
            } else {
                true
            }
        });
    }

    /// When something is next due: a rumble's end, or a held report to the Games page.
    pub fn next_due(&self) -> Option<Instant> {
        let report = self
            .report_waiting
            .then(|| {
                self.reported
                    .as_ref()
                    .map(|(_, at)| *at + INVENTORY_STATE_EVERY)
            })
            .flatten();
        self.rumbling
            .iter()
            .map(|(_, until)| *until)
            .chain(report)
            .min()
    }

    /// The connection ended: nothing keeps rumbling once nobody can stop it.
    pub fn end(self, rumble: &mut dyn FnMut(u32, u16, u16)) {
        for (pad_id, _) in self.rumbling {
            rumble(pad_id, 0, 0);
        }
    }
}

/// What `source` reads now, each controller with what the Games page shows of it.
fn source_read(source: &mut dyn GamepadSource) -> Vec<(GamepadInfo, GamepadState, GamepadDetails)> {
    source
        .read()
        .into_iter()
        .map(|(info, state)| {
            let details = source.details(&info);
            (info, state, details)
        })
        .collect()
}

/// What a platform that hears its controllers tells [`follow_events`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PadSignal {
    /// The controllers connected now, each with its state and what the Games page shows of it,
    /// after any of them came, went or changed.
    Pads(Vec<(GamepadInfo, GamepadState, GamepadDetails)>),
    /// Whether the controllers reach Android ([`controllers_reach_android`]) changed.
    Active(bool),
}

enum Wake {
    Signal(PadSignal),
    Service(u64, FromService),
    Ended(u64, String),
    /// The owner stopped the carrier.
    Stopped,
}

/// Where a platform that hears its controllers sends what it hears, from any thread; made by
/// [`pad_signals`].
#[derive(Clone)]
pub struct PadSignals {
    sender: Sender<Wake>,
}

impl PadSignals {
    /// The controllers connected now, after one came, went or changed.
    pub fn pads(&self, pads: Vec<(GamepadInfo, GamepadState, GamepadDetails)>) {
        let _ = self.sender.send(Wake::Signal(PadSignal::Pads(pads)));
    }

    /// Whether the controllers reach Android now.
    pub fn active(&self, active: bool) {
        let _ = self.sender.send(Wake::Signal(PadSignal::Active(active)));
    }
}

/// What [`follow_events`] waits on.
pub struct PadWaits {
    receiver: Receiver<Wake>,
    sender: Sender<Wake>,
    looks: Option<PadEar>,
}

impl PadWaits {
    /// Tells `ear` ([`PadEar::battery`]) each time the service sends the user's choices, which
    /// it does when the carrier connects and when the Games page opens, so the controllers'
    /// batteries are read again when someone looks at them.
    pub fn tell_looks(mut self, ear: PadEar) -> PadWaits {
        self.looks = Some(ear);
        self
    }
}

/// A way for a platform to tell [`follow_events`] of its controllers, and what it waits on.
pub fn pad_signals() -> (PadSignals, PadWaits) {
    let (sender, receiver) = std::sync::mpsc::channel();
    (
        PadSignals {
            sender: sender.clone(),
        },
        PadWaits {
            receiver,
            sender,
            looks: None,
        },
    )
}

/// Carries the host's controllers to the user's Android until `stop` is set: every connection,
/// disconnection and change of state, and each rumble effect an app plays back to the
/// controller's motors, for as long as it lasts. The platform tells it of its controllers as
/// they come, go and change ([`pad_signals`], or [`hear`] for a platform that reads them): it
/// waits on
/// what the platform signals and on what the service sends, and wakes on its own only when a
/// rumble ends or a held report to the Games page is due. No controller reaches Android until
/// the platform signals that they do ([`PadSignals::active`]); `rumble` runs a controller's
/// motors. What the service sends is
/// read on a thread of its own while the connection lasts; when the carrying ends (a stop, or
/// a connection that failed) the connection is closed, which ends that thread's wait and tells
/// the service that nothing reads the controllers any more. A lost connection is made again as
/// [`crate::follower::Reconnect`] says: at once after one that ended, and after a try that
/// could not reach the service only once `starts` says it listens. What the platform signals
/// meanwhile is kept, so the latest controllers go out once the service is there.
pub fn follow_events(
    connect: &mut dyn FnMut() -> Box<dyn Connector>,
    starts: &mut dyn crate::follower::ServiceStarts,
    build: &str,
    waits: PadWaits,
    stop: &Stop,
    rumble: &mut dyn FnMut(u32, u16, u16),
    log: &dyn Fn(&str),
) {
    // A stop wakes the wait at once, like any other signal.
    let _stopping = {
        let wake = waits.sender.clone();
        stop.close_on_stop(Closer::new(move || {
            let _ = wake.send(Wake::Stopped);
        }))
    };
    let mut warned = false;
    let mut pads: Vec<(GamepadInfo, GamepadState, GamepadDetails)> = Vec::new();
    let mut active = false;
    let mut connection: u64 = 0;
    let mut reach = crate::follower::Reconnect::new(starts);
    while reach.next(stop) {
        if !take_signals(&waits, &mut pads, &mut active) {
            return;
        }
        connection += 1;
        let mut connector = connect();
        let watch = HostApiClient::connect(&mut *connector, build, CONNECT_TIMEOUT)
            .and_then(|client| client.watch_gamepads());
        let started = watch.and_then(|mut stream| {
            let sender = stream.sender().ok_or_else(|| {
                ClientError::Malformed(
                    "the service connection cannot be written from a second handle".into(),
                )
            })?;
            let closer = stream.closer()?;
            let wake = waits.sender.clone();
            let id = connection;
            std::thread::Builder::new()
                .name("dsa-gamepads-service".into())
                .spawn(move || loop {
                    match stream.wait() {
                        Ok(message) => {
                            if wake.send(Wake::Service(id, message)).is_err() {
                                return;
                            }
                        }
                        Err(why) => {
                            let _ = wake.send(Wake::Ended(id, why.to_string()));
                            return;
                        }
                    }
                })
                .map_err(|why| ClientError::Malformed(format!("no thread to read on: {why}")))?;
            Ok((sender, closer))
        });
        let (mut sender, _closing) = match started {
            Ok((sender, closer)) => (sender, CloseWhenDone(closer)),
            Err(why) => {
                if !warned {
                    log(&format!(
                        "gamepads: cannot give Android the controllers yet: {why}"
                    ));
                    warned = true;
                }
                continue;
            }
        };
        warned = false;
        let mut link = Link::new();
        let mut alive = link.pads(pads.clone(), active, &mut sender, log).is_ok();
        while alive {
            let wake = match link.next_due() {
                Some(due) => match waits
                    .receiver
                    .recv_timeout(due.saturating_duration_since(Instant::now()))
                {
                    Ok(wake) => Some(wake),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match waits.receiver.recv() {
                    Ok(wake) => Some(wake),
                    Err(_) => return,
                },
            };
            let carried = match wake {
                Some(Wake::Signal(PadSignal::Pads(now))) => {
                    pads = now;
                    link.pads(pads.clone(), active, &mut sender, log)
                }
                Some(Wake::Signal(PadSignal::Active(now))) => {
                    active = now;
                    link.carry(active, &mut sender, log)
                }
                Some(Wake::Service(id, message)) if id == connection => {
                    if let (FromService::Choices(_), Some(ear)) = (&message, &waits.looks) {
                        ear.battery();
                    }
                    if link.message(message, rumble, log) {
                        link.carry(active, &mut sender, log)
                    } else {
                        Ok(())
                    }
                }
                Some(Wake::Ended(id, why)) if id == connection => {
                    log(&format!("gamepads: the service connection ended: {why}"));
                    alive = false;
                    Ok(())
                }
                Some(Wake::Stopped) => {
                    link.end(rumble);
                    return;
                }
                // What an earlier connection's reader said.
                Some(Wake::Service(..) | Wake::Ended(..)) => Ok(()),
                // A held report's time came.
                None => link.carry(active, &mut sender, log),
            };
            if let Err(why) = carried {
                log(&format!("gamepads: the service connection ended: {why}"));
                alive = false;
            }
            link.expire(Instant::now(), rumble);
        }
        link.end(rumble);
        reach.ended();
    }
}

/// Closes the service connection of one carrying when it goes out of scope, however the
/// carrying ended: the thread that waits for what the service sends holds the connection, and
/// would otherwise keep it open, and itself waiting, after the carrier is gone.
struct CloseWhenDone(Closer);

impl Drop for CloseWhenDone {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Takes what the platform signalled while no connection carried it, so the latest
/// controllers go out with the next one. False once the owner stopped the carrier.
fn take_signals(
    waits: &PadWaits,
    pads: &mut Vec<(GamepadInfo, GamepadState, GamepadDetails)>,
    active: &mut bool,
) -> bool {
    for wake in waits.receiver.try_iter() {
        match wake {
            Wake::Signal(PadSignal::Pads(now)) => *pads = now,
            Wake::Signal(PadSignal::Active(now)) => *active = now,
            Wake::Stopped => return false,
            // What an earlier connection's reader said.
            Wake::Service(..) | Wake::Ended(..) => {}
        }
    }
    true
}

/// What a platform that reads its controllers hears about them.
enum Heard {
    Arrived,
    Input,
    Battery,
    Stopped,
}

/// Where a platform whose controllers are read ([`GamepadSource`]) tells [`hear`] what it hears
/// about them, from any thread; made by [`pad_ear`].
#[derive(Clone)]
pub struct PadEar {
    sender: Sender<Heard>,
}

impl PadEar {
    /// A controller came or went, or the platform has just begun to listen: the controllers
    /// are read, looking for every one.
    pub fn arrived(&self) {
        let _ = self.sender.send(Heard::Arrived);
    }

    /// A controller sent input that differs from what it sent before: the controllers are read.
    pub fn input(&self) {
        let _ = self.sender.send(Heard::Input);
    }

    /// A controller's battery may have changed, or the user looks at the controllers: they
    /// are read with every battery read again ([`GamepadSource::battery`]).
    pub fn battery(&self) {
        let _ = self.sender.send(Heard::Battery);
    }
}

/// What [`hear`] waits on.
pub struct PadEarWaits {
    receiver: Receiver<Heard>,
    sender: Sender<Heard>,
}

/// A way for a platform to tell [`hear`] what it hears, and what it waits on.
pub fn pad_ear() -> (PadEar, PadEarWaits) {
    let (sender, receiver) = std::sync::mpsc::channel();
    (
        PadEar {
            sender: sender.clone(),
        },
        PadEarWaits { receiver, sender },
    )
}

/// Reads `source` only when the platform hears something of its controllers, until `stop`,
/// and tells `signals` (for [`follow_events`]) each time what it read changed.
///
/// A controller that comes or goes is read when the platform says so ([`PadEar::arrived`]).
/// Where the platform hears each change of a controller's input (`input_heard`), it is read
/// on that word ([`PadEar::input`]), or with every battery read again on the word that a
/// battery may have changed or the user looks ([`PadEar::battery`]) while one is connected,
/// and on nothing else: with no controller connected, or one connected and left alone,
/// nothing is read. Where it cannot, a connected controller is
/// read every [`POLL`] while one is connected (by what was read, or by the platform's own
/// word, [`GamepadSource::connected`]), and nothing is read while none is. Words that come
/// while a read runs make one read after it.
pub fn hear(
    source: &mut dyn GamepadSource,
    waits: PadEarWaits,
    input_heard: bool,
    signals: &PadSignals,
    stop: &Stop,
) {
    // A stop wakes the wait at once.
    let _stopping = {
        let wake = waits.sender.clone();
        stop.close_on_stop(Closer::new(move || {
            let _ = wake.send(Heard::Stopped);
        }))
    };
    let mut told: Option<Vec<(GamepadInfo, GamepadState, GamepadDetails)>> = None;
    let mut polling = false;
    loop {
        let first = if polling {
            match waits.receiver.recv_timeout(POLL) {
                Ok(heard) => Some(heard),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match waits.receiver.recv() {
                Ok(heard) => Some(heard),
                Err(_) => return,
            }
        };
        // A wait that ran out is a poll's turn: a controller is connected.
        let polled = first.is_none();
        let (mut arrived, mut input, mut battery) = (false, false, false);
        for heard in first.into_iter().chain(waits.receiver.try_iter()) {
            match heard {
                Heard::Arrived => arrived = true,
                Heard::Input => input = true,
                Heard::Battery => battery = true,
                Heard::Stopped => return,
            }
        }
        if stop.is_stopped() {
            return;
        }
        if arrived {
            source.arrived();
        }
        if battery {
            source.battery();
        }
        // A word about batteries alone reads nothing while no controller is connected (none
        // read yet, or none in the last read, and the platform does not say one is): there is
        // no battery to read. The carrier passes such a word on each time it connects to the
        // service, before the platform may even have begun to listen.
        if !(polled || arrived || input)
            && !(told.as_ref().is_some_and(|told| !told.is_empty())
                || source.connected() == Some(true))
        {
            continue;
        }
        let read = source_read(source);
        polling = !input_heard && (!read.is_empty() || source.connected() == Some(true));
        if told.as_ref() != Some(&read) {
            signals.pads(read.clone());
            told = Some(read);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(pad_id: u32) -> GamepadInfo {
        GamepadInfo {
            pad_id,
            name: "Xbox Controller".into(),
            vendor_id: 0x045e,
            product_id: 0x028e,
            rumble: true,
        }
    }

    #[test]
    fn fr30_a_guest_that_comes_is_given_every_controller_and_its_latest_state() {
        let mut table = GamepadTable::new();
        assert!(table.apply(&GamepadEvent::Connected(pad(1))));
        assert!(table.apply(&GamepadEvent::Connected(pad(2))));
        let pressed = GamepadState {
            pad_id: 1,
            buttons: buttons::A,
            left_x: -32768,
            ..GamepadState::default()
        };
        assert!(table.apply(&GamepadEvent::State(pressed)));
        assert!(!table.apply(&GamepadEvent::State(pressed)));
        assert!(table.apply(&GamepadEvent::Disconnected { pad_id: 2 }));
        assert_eq!(
            table.replay(),
            vec![
                GamepadEvent::Connected(pad(1)),
                GamepadEvent::State(pressed)
            ]
        );
    }

    #[test]
    fn fr30_a_state_of_a_controller_that_is_not_connected_is_not_passed_on() {
        let mut table = GamepadTable::new();
        assert!(!table.apply(&GamepadEvent::State(GamepadState {
            pad_id: 3,
            ..GamepadState::default()
        })));
        assert!(!table.apply(&GamepadEvent::Disconnected { pad_id: 3 }));
        for pad_id in 0..(MAX_PADS as u32 + 2) {
            table.apply(&GamepadEvent::Connected(pad(pad_id)));
        }
        assert_eq!(table.connected().len(), MAX_PADS);
    }

    #[test]
    fn fr30_a_controllers_state_reaches_the_guest_with_the_same_values() {
        let state = GamepadState {
            pad_id: 1,
            buttons: buttons::B | buttons::DPAD_LEFT,
            left_x: 32767,
            left_y: -100,
            right_x: -32768,
            right_y: 5,
            left_trigger: 255,
            right_trigger: 3,
        };
        assert_eq!(
            GamepadEvent::State(state).to_control(),
            control::envelope::Body::GamepadState(control::GamepadState {
                pad_id: 1,
                buttons: buttons::B | buttons::DPAD_LEFT,
                left_x: 32767,
                left_y: -100,
                right_x: -32768,
                right_y: 5,
                left_trigger: 255,
                right_trigger: 3,
            })
        );
    }

    #[test]
    fn fr30_a_controllers_name_is_cleaned_before_it_reaches_the_guest() {
        let info = GamepadInfo {
            name: format!("Pad\n{}", "x".repeat(300)),
            ..pad(1)
        };
        let control::envelope::Body::GamepadConnected(connected) =
            GamepadEvent::Connected(info).to_control()
        else {
            panic!("expected a connection");
        };
        assert!(connected.name.starts_with("Padx"));
        assert_eq!(connected.name.len(), MAX_NAME);
        assert_eq!(clean_name("  "), "Gamepad");
    }

    fn report(pad_id: u32, key: &str) -> GamepadReport {
        GamepadReport {
            info: pad(pad_id),
            details: GamepadDetails {
                key: key.into(),
                interface_name: "XInput".into(),
                link: GamepadLink::Bluetooth,
                battery_percent: Some(60),
            },
            android: true,
            state: GamepadState {
                pad_id,
                ..GamepadState::default()
            },
        }
    }

    #[test]
    fn fr44_controllers_reach_a_game_that_keeps_focus_after_its_window_loses_it() {
        assert!(controllers_reach_android(true, false));
        assert!(controllers_reach_android(false, true));
        // An app that does not keep its focus gets nothing once no window of Android is
        // active, as before.
        assert!(!controllers_reach_android(false, false));
    }

    #[test]
    fn fr44_a_controller_kept_away_from_android_is_not_given_to_it() {
        let read = vec![
            (pad(0), GamepadState::default(), GamepadDetails::of(&pad(0))),
            (
                pad(1),
                GamepadState {
                    pad_id: 1,
                    buttons: buttons::A,
                    ..GamepadState::default()
                },
                GamepadDetails::of(&pad(1)),
            ),
        ];
        assert_eq!(given_to_android(&read, &[]).len(), 2);
        let given = given_to_android(&read, &["pad:0".to_string()]);
        assert_eq!(given.len(), 1);
        assert_eq!(given[0].0.pad_id, 1);
        // Taken away while Android has it: Android hears it disconnect, and connect again
        // when it is given back.
        let events = changes(&[0, 1], &given, true);
        assert!(events.contains(&GamepadEvent::Disconnected { pad_id: 0 }));
        let back = changes(&[1], &given_to_android(&read, &[]), true);
        assert!(back.contains(&GamepadEvent::Connected(pad(0))));
    }

    #[test]
    fn fr44_the_games_page_hears_of_a_change_at_once_and_of_states_a_few_dozen_times_a_second() {
        let first = vec![report(0, "xinput:0")];
        assert!(inventory_due(None, &first, Duration::ZERO));
        assert!(!inventory_due(Some(&first), &first, Duration::from_secs(1)));
        let mut pressed = first.clone();
        pressed[0].state.buttons = buttons::B;
        assert!(!inventory_due(
            Some(&first),
            &pressed,
            Duration::from_millis(5)
        ));
        assert!(inventory_due(Some(&first), &pressed, INVENTORY_STATE_EVERY));
        let mut drained = first.clone();
        drained[0].details.battery_percent = Some(20);
        assert!(inventory_due(Some(&first), &drained, Duration::ZERO));
        let mut more = first.clone();
        more.push(report(1, "xinput:1"));
        assert!(inventory_due(Some(&first), &more, Duration::ZERO));
    }

    #[test]
    fn fr44_a_report_reaches_the_games_page_with_the_same_values() {
        let mut sent = report(3, "gameinput:abc");
        sent.state = GamepadState {
            pad_id: 3,
            buttons: buttons::X | buttons::DPAD_UP,
            left_x: -32768,
            left_y: 32767,
            right_x: 12,
            right_y: -5,
            left_trigger: 255,
            right_trigger: 1,
        };
        let back = GamepadReport::from_wire(&sent.to_wire());
        assert_eq!(back.details, sent.details);
        assert_eq!(back.state, sent.state);
        assert_eq!(back.info.name, sent.info.name);
        assert!(back.android);
        let mut wired = sent.clone();
        wired.details.battery_percent = None;
        assert_eq!(wired.to_wire().battery_percent, -1);
        assert_eq!(
            GamepadReport::from_wire(&wired.to_wire())
                .details
                .battery_percent,
            None
        );
    }

    #[test]
    fn fr44_the_hub_lists_a_users_controllers_with_their_choices_and_reaches_the_window_manager() {
        let hub = GamepadHub::default();
        assert_eq!(hub.list("alice", &[]), (Vec::new(), false));
        assert!(!hub.send("alice", HubCommand::Choices(Vec::new())));
        let (id, commands) = hub.join("alice");
        hub.report("alice", vec![report(0, "xinput:0"), report(1, "xinput:1")]);
        let (list, watched) = hub.list("alice", &["xinput:1".to_string()]);
        assert!(watched);
        assert!(list[0].android && !list[1].android);
        // Another user sees none of them.
        assert_eq!(hub.list("bob", &[]).0.len(), 0);
        assert!(hub.send("alice", HubCommand::Choices(vec!["xinput:1".into()])));
        assert_eq!(
            commands.try_recv().unwrap(),
            HubCommand::Choices(vec!["xinput:1".into()])
        );
        hub.leave("alice", id);
        assert_eq!(hub.list("alice", &[]), (Vec::new(), false));
    }

    #[test]
    fn fr30_a_rumble_from_the_guest_is_kept_to_what_a_motor_takes() {
        let rumble = GamepadRumble::from_control(&control::GamepadRumble {
            pad_id: 2,
            strong: 70_000,
            weak: 1000,
            duration_ms: 250,
        });
        assert_eq!(
            rumble,
            GamepadRumble {
                pad_id: 2,
                strong: u16::MAX,
                weak: 1000,
                duration_ms: 250
            }
        );
    }

    #[derive(Default)]
    struct Sink {
        reports: Vec<Vec<GamepadReport>>,
        events: Vec<GamepadEvent>,
    }

    impl PadSink for Sink {
        fn report(&mut self, inventory: &[GamepadReport]) -> Result<(), ClientError> {
            self.reports.push(inventory.to_vec());
            Ok(())
        }
        fn send(&mut self, event: &GamepadEvent) -> Result<(), ClientError> {
            self.events.push(event.clone());
            Ok(())
        }
    }

    fn heard(pad_id: u32, buttons: u32) -> (GamepadInfo, GamepadState, GamepadDetails) {
        (
            pad(pad_id),
            GamepadState {
                pad_id,
                buttons,
                ..GamepadState::default()
            },
            GamepadDetails::of(&pad(pad_id)),
        )
    }

    #[test]
    fn fr44_a_controller_heard_by_events_reaches_android_and_the_games_page_as_one_read() {
        let mut link = Link::new();
        let mut sink = Sink::default();
        let log = |_: &str| {};
        link.pads(vec![heard(0, buttons::A)], true, &mut sink, &log)
            .unwrap();
        assert_eq!(sink.reports.len(), 1);
        assert_eq!(
            sink.events,
            vec![
                GamepadEvent::Connected(pad(0)),
                GamepadEvent::State(heard(0, buttons::A).1)
            ]
        );
        // A change of state alone is held for the Games page, and due a moment later.
        link.pads(vec![heard(0, buttons::B)], true, &mut sink, &log)
            .unwrap();
        assert_eq!(sink.reports.len(), 1);
        assert!(link.next_due().is_some());
        // Taken away on the Games page: Android hears it go.
        let mut motors = |_: u32, _: u16, _: u16| {};
        assert!(link.message(
            FromService::Choices(vec!["pad:0".into()]),
            &mut motors,
            &log
        ));
        link.carry(true, &mut sink, &log).unwrap();
        assert_eq!(
            sink.events.last(),
            Some(&GamepadEvent::Disconnected { pad_id: 0 })
        );
    }

    #[test]
    fn fr44_a_rumble_from_android_runs_until_its_time_is_over() {
        let mut link = Link::new();
        let mut sink = Sink::default();
        let log = |_: &str| {};
        link.pads(vec![heard(0, 0)], true, &mut sink, &log).unwrap();
        let mut played = Vec::new();
        link.message(
            FromService::Rumble(GamepadRumble {
                pad_id: 0,
                strong: 100,
                weak: 5,
                duration_ms: 50,
            }),
            &mut |pad, strong, weak| played.push((pad, strong, weak)),
            &log,
        );
        assert_eq!(played, vec![(0, 100, 5)]);
        let due = link.next_due().expect("the rumble ends");
        link.expire(due, &mut |pad, strong, weak| {
            played.push((pad, strong, weak))
        });
        assert_eq!(played.last(), Some(&(0, 0, 0)));
        assert_eq!(link.next_due(), None);
    }

    #[test]
    fn fr44_controllers_go_quiet_in_android_while_no_window_of_it_is_in_front() {
        let mut link = Link::new();
        let mut sink = Sink::default();
        let log = |_: &str| {};
        link.pads(vec![heard(0, buttons::A)], false, &mut sink, &log)
            .unwrap();
        assert_eq!(
            sink.events.last(),
            Some(&GamepadEvent::State(GamepadState {
                pad_id: 0,
                ..GamepadState::default()
            }))
        );
        link.carry(true, &mut sink, &log).unwrap();
        assert_eq!(
            sink.events.last(),
            Some(&GamepadEvent::State(heard(0, buttons::A).1))
        );
    }
}
