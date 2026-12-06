//! Keyboard to touch mapping: a user's map, for one app, of keyboard keys and mouse buttons to
//! touches at points of the app's window, for games that only take touch.
//!
//! A map holds controls of five kinds ([`ControlKind`]): a tap, a touch held while the key is
//! down, a virtual joystick that four keys move around a centre, a swipe, and a tap repeated
//! while the key is down. Every position and size is a fraction of the window's client area,
//! so a control touches the same place of the window whatever its size or its monitor's scale.
//!
//! The service keeps the maps beside the user's other game settings
//! ([`crate::games::GameSettings`]); the settings apps turn a map on or off, export and import
//! it, and the window that shows the app edits it on the game itself. While a map is on, the
//! window hands each key and mouse button to a [`TouchMapper`], which says whether the key is
//! the map's (and so never reaches the app as a key) and which touches to send instead. While a
//! text field of the game has the focus, the mapper takes no key, so the user can type.
//!
//! Nothing here names a host operating system API.

use std::time::{Duration, Instant};

use dsa_protocol::host_api::types;
use serde::{Deserialize, Serialize};

use crate::keys::keycode;

/// The most controls one map holds.
pub const MAX_CONTROLS: usize = 64;

/// The most apps the user keeps a map for.
pub const MAX_MAPS: usize = 500;

/// The smallest and largest radius of a control, as a fraction of the window's smaller side.
pub const MIN_RADIUS: f32 = 0.02;
pub const MAX_RADIUS: f32 = 0.5;

/// The radius a new control gets.
pub const DEFAULT_RADIUS: f32 = 0.05;

/// The radius a new joystick gets.
pub const DEFAULT_JOYSTICK_RADIUS: f32 = 0.12;

/// The shortest and longest time between a repeat control's taps.
pub const MIN_INTERVAL_MS: u32 = 20;
pub const MAX_INTERVAL_MS: u32 = 10_000;

/// The time a new repeat control waits between taps.
pub const DEFAULT_INTERVAL_MS: u32 = 100;

/// How long a swipe takes from its point to its end.
pub const SWIPE_TIME: Duration = Duration::from_millis(150);

/// How many moves a swipe makes on its way.
const SWIPE_STEPS: u32 = 6;

/// The pointer ID of a map's first control. The window's own fingers have Windows' pointer
/// IDs, which stay far below this, and the guest gives every finger of the one touch its own
/// slot whatever its ID, so a mapped touch and a real finger never take each other's place.
pub const FIRST_POINTER_ID: u32 = 0x4b4d_0000;

/// The mouse buttons a control may take, as the bits of a pointer event's buttons: secondary,
/// middle, back and forward. The primary button stays the user's own, to click the game.
pub const MOUSE_BUTTONS: [u32; 4] = [2, 4, 8, 16];

/// What a control does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ControlKind {
    /// The key touches the point once.
    Tap,
    /// The key holds a touch at the point for as long as it is down.
    Hold,
    /// Four keys (up, left, down, right) move a touch around the centre as far as the radius.
    Joystick,
    /// The key swipes from the point by its direction, and lifts.
    Swipe,
    /// The key taps the point again and again for as long as it is down.
    Repeat,
}

impl ControlKind {
    pub const ALL: [ControlKind; 5] = [
        ControlKind::Tap,
        ControlKind::Hold,
        ControlKind::Joystick,
        ControlKind::Swipe,
        ControlKind::Repeat,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ControlKind::Tap => "tap",
            ControlKind::Hold => "hold",
            ControlKind::Joystick => "joystick",
            ControlKind::Swipe => "swipe",
            ControlKind::Repeat => "repeat",
        }
    }

    fn from_wire(kind: i32) -> Option<ControlKind> {
        match types::KeyControlKind::try_from(kind).ok()? {
            types::KeyControlKind::Unspecified => None,
            types::KeyControlKind::Tap => Some(ControlKind::Tap),
            types::KeyControlKind::Hold => Some(ControlKind::Hold),
            types::KeyControlKind::Joystick => Some(ControlKind::Joystick),
            types::KeyControlKind::Swipe => Some(ControlKind::Swipe),
            types::KeyControlKind::Repeat => Some(ControlKind::Repeat),
        }
    }

    fn to_wire(self) -> i32 {
        (match self {
            ControlKind::Tap => types::KeyControlKind::Tap,
            ControlKind::Hold => types::KeyControlKind::Hold,
            ControlKind::Joystick => types::KeyControlKind::Joystick,
            ControlKind::Swipe => types::KeyControlKind::Swipe,
            ControlKind::Repeat => types::KeyControlKind::Repeat,
        }) as i32
    }
}

/// What works a control: a key, named by the guest's key code, or a mouse button, named by its
/// bit ([`MOUSE_BUTTONS`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Trigger {
    Key(u32),
    Mouse(u32),
}

/// One control of a map. Positions and sizes are fractions of the window's client area: `x`
/// and `dx` of its width, `y` and `dy` of its height, `radius` of its smaller side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyControl {
    pub kind: ControlKind,
    /// The keys: one, or none while the control is worked by a mouse button or has no key yet;
    /// a joystick's four in the order up, left, down, right.
    #[serde(default)]
    pub keys: Vec<u32>,
    /// A mouse button in place of a key; 0 for none.
    #[serde(default)]
    pub mouse_button: u32,
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    /// A swipe's direction and distance.
    #[serde(default)]
    pub dx: f32,
    #[serde(default)]
    pub dy: f32,
    /// A repeat's time between taps, in milliseconds.
    #[serde(default)]
    pub interval_ms: u32,
}

impl KeyControl {
    /// A new control of `kind` at (`x`, `y`) with no key yet, but for a joystick, which starts
    /// on W, A, S and D, and a swipe, which starts upward.
    pub fn new(kind: ControlKind, x: f32, y: f32) -> KeyControl {
        KeyControl {
            kind,
            keys: if kind == ControlKind::Joystick {
                WASD.to_vec()
            } else {
                Vec::new()
            },
            mouse_button: 0,
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
            radius: if kind == ControlKind::Joystick {
                DEFAULT_JOYSTICK_RADIUS
            } else {
                DEFAULT_RADIUS
            },
            dx: 0.0,
            dy: if kind == ControlKind::Swipe {
                -0.2
            } else {
                0.0
            },
            interval_ms: if kind == ControlKind::Repeat {
                DEFAULT_INTERVAL_MS
            } else {
                0
            },
        }
    }

    /// What works this control: its keys, or its mouse button.
    pub fn triggers(&self) -> Vec<Trigger> {
        let mut triggers: Vec<Trigger> = self.keys.iter().map(|key| Trigger::Key(*key)).collect();
        if self.mouse_button != 0 {
            triggers.push(Trigger::Mouse(self.mouse_button));
        }
        triggers
    }

    /// Whether the control does anything: it has a key or a mouse button.
    pub fn is_assigned(&self) -> bool {
        !self.triggers().is_empty()
    }

    fn checked(&self) -> Result<(), String> {
        if !self.is_assigned() {
            return Err(format!(
                "a {} control has no key or mouse button, so it would do nothing",
                self.kind.name()
            ));
        }
        let unit = |value: f32| value.is_finite() && (0.0..=1.0).contains(&value);
        let signed_unit = |value: f32| value.is_finite() && (-1.0..=1.0).contains(&value);
        if !unit(self.x) || !unit(self.y) {
            return Err(format!(
                "a control at ({}, {}) is outside the window",
                self.x, self.y
            ));
        }
        if !self.radius.is_finite() || !(MIN_RADIUS..=MAX_RADIUS).contains(&self.radius) {
            return Err(format!(
                "a control's size of {} is not between {MIN_RADIUS} and {MAX_RADIUS}",
                self.radius
            ));
        }
        if !signed_unit(self.dx) || !signed_unit(self.dy) {
            return Err("a swipe goes past the window".into());
        }
        for key in &self.keys {
            if *key == 0 || *key > keycode::MAX {
                return Err(format!("{key} is not a key code"));
            }
        }
        if self.mouse_button != 0 && !MOUSE_BUTTONS.contains(&self.mouse_button) {
            return Err(format!(
                "{} is not a mouse button a control can take",
                self.mouse_button
            ));
        }
        match self.kind {
            ControlKind::Joystick => {
                if self.keys.len() != 4 || self.mouse_button != 0 {
                    return Err("a joystick takes four keys: up, left, down and right".into());
                }
                let mut keys = self.keys.clone();
                keys.sort_unstable();
                keys.dedup();
                if keys.len() != 4 {
                    return Err("a joystick's four keys must differ".into());
                }
            }
            _ => {
                if self.keys.len() > 1 || (self.keys.len() == 1 && self.mouse_button != 0) {
                    return Err(format!(
                        "a {} control takes one key or one mouse button",
                        self.kind.name()
                    ));
                }
            }
        }
        if self.kind == ControlKind::Swipe && self.dx == 0.0 && self.dy == 0.0 {
            return Err("a swipe needs a direction".into());
        }
        if self.kind == ControlKind::Repeat
            && !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&self.interval_ms)
        {
            return Err(format!(
                "a repeat's interval of {} ms is not between {MIN_INTERVAL_MS} and \
                 {MAX_INTERVAL_MS}",
                self.interval_ms
            ));
        }
        Ok(())
    }

    pub fn from_wire(control: &types::KeyControl) -> Option<KeyControl> {
        Some(KeyControl {
            kind: ControlKind::from_wire(control.kind)?,
            keys: control.key_codes.clone(),
            mouse_button: control.mouse_button,
            x: control.x,
            y: control.y,
            radius: control.radius,
            dx: control.dx,
            dy: control.dy,
            interval_ms: control.interval_ms,
        })
    }

    pub fn to_wire(&self) -> types::KeyControl {
        types::KeyControl {
            kind: self.kind.to_wire(),
            key_codes: self.keys.clone(),
            mouse_button: self.mouse_button,
            x: self.x,
            y: self.y,
            radius: self.radius,
            dx: self.dx,
            dy: self.dy,
            interval_ms: self.interval_ms,
        }
    }
}

/// W, A, S and D as a joystick's up, left, down and right.
pub const WASD: [u32; 4] = [
    keycode::A + (b'w' - b'a') as u32,
    keycode::A,
    keycode::A + (b's' - b'a') as u32,
    keycode::A + (b'd' - b'a') as u32,
];

/// The arrow keys as a joystick's up, left, down and right.
pub const ARROWS: [u32; 4] = [
    keycode::DPAD_UP,
    keycode::DPAD_LEFT,
    keycode::DPAD_DOWN,
    keycode::DPAD_RIGHT,
];

/// The user's key map for one app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyMap {
    pub package_name: String,
    /// Whether the map is on for the app. Off until the user turns it on.
    #[serde(default)]
    pub on: bool,
    #[serde(default)]
    pub controls: Vec<KeyControl>,
}

impl KeyMap {
    /// An empty map for `package`, off.
    pub fn empty(package: &str) -> KeyMap {
        KeyMap {
            package_name: package.to_string(),
            on: false,
            controls: Vec::new(),
        }
    }

    /// Whether the map says nothing: off and without controls. Such a map is not kept.
    pub fn is_empty(&self) -> bool {
        !self.on && self.controls.is_empty()
    }

    /// Checks the map, as a client sent it: an Android package name, at most
    /// [`MAX_CONTROLS`] controls, each with a key or mouse button, within the window and of a
    /// valid shape, and no key or mouse button that works two controls.
    pub fn checked(self) -> Result<KeyMap, String> {
        if !crate::compositor::window_hosts::is_valid_package(&self.package_name) {
            return Err(format!(
                "{:?} is not an Android package name",
                self.package_name
            ));
        }
        if self.controls.len() > MAX_CONTROLS {
            return Err(format!(
                "a key map holds {MAX_CONTROLS} controls at most, not {}",
                self.controls.len()
            ));
        }
        let mut seen: Vec<Trigger> = Vec::new();
        for control in &self.controls {
            control.checked()?;
            for trigger in control.triggers() {
                if seen.contains(&trigger) {
                    return Err(format!(
                        "{} works two controls; a key or button works one",
                        trigger_label(trigger)
                    ));
                }
                seen.push(trigger);
            }
        }
        Ok(self)
    }

    /// The map a local API message carries; a control of a kind this host does not know is
    /// left out.
    pub fn from_wire(map: &types::KeyMap) -> KeyMap {
        KeyMap {
            package_name: map.package_name.clone(),
            on: map.on,
            controls: map
                .controls
                .iter()
                .filter_map(KeyControl::from_wire)
                .collect(),
        }
    }

    pub fn to_wire(&self) -> types::KeyMap {
        types::KeyMap {
            package_name: self.package_name.clone(),
            on: self.on,
            controls: self.controls.iter().map(KeyControl::to_wire).collect(),
        }
    }

    /// The control `trigger` works, if any.
    pub fn control_of(&self, trigger: Trigger) -> Option<usize> {
        self.controls
            .iter()
            .position(|control| control.triggers().contains(&trigger))
    }

    /// The map with `trigger` working the control at `index` alone: it is taken from any other
    /// control that had it. A joystick takes an arrow key as the four arrows and any of W, A, S
    /// and D as those four; any other key leaves it as it is.
    pub fn assigned(&self, index: usize, trigger: Trigger) -> KeyMap {
        let mut map = self.clone();
        let Some(control) = map.controls.get(index).cloned() else {
            return map;
        };
        let wanted: Vec<u32> = match (control.kind, trigger) {
            (ControlKind::Joystick, Trigger::Key(key)) if ARROWS.contains(&key) => ARROWS.to_vec(),
            (ControlKind::Joystick, Trigger::Key(key)) if WASD.contains(&key) => WASD.to_vec(),
            (ControlKind::Joystick, _) => return map,
            (_, Trigger::Key(key)) => vec![key],
            (_, Trigger::Mouse(_)) => Vec::new(),
        };
        let taken: Vec<Trigger> = match trigger {
            Trigger::Mouse(button) => vec![Trigger::Mouse(button)],
            Trigger::Key(_) => wanted.iter().map(|key| Trigger::Key(*key)).collect(),
        };
        for (other_index, other) in map.controls.iter_mut().enumerate() {
            if other_index == index {
                continue;
            }
            if other.kind == ControlKind::Joystick {
                // A joystick gives up all four keys or none: half a joystick does nothing.
                if other
                    .keys
                    .iter()
                    .any(|key| taken.contains(&Trigger::Key(*key)))
                {
                    other.keys.clear();
                }
            } else {
                other
                    .keys
                    .retain(|key| !taken.contains(&Trigger::Key(*key)));
            }
            if taken.contains(&Trigger::Mouse(other.mouse_button)) {
                other.mouse_button = 0;
            }
        }
        let control = &mut map.controls[index];
        match trigger {
            Trigger::Key(_) => {
                control.keys = wanted;
                control.mouse_button = 0;
            }
            Trigger::Mouse(button) => {
                control.keys.clear();
                control.mouse_button = button;
            }
        }
        map
    }

    /// The map without the controls that cannot work, and how many it left out: a control
    /// with no key or mouse button (its mark shows "?"), which would do nothing, and a joystick
    /// that gave up its keys. What the editor made, a map read from a file and a map read from
    /// the settings are kept this way, so no map anyone keeps holds such a control.
    pub fn without_broken(&self) -> (KeyMap, usize) {
        let mut map = self.clone();
        map.controls.retain(|control| {
            control.is_assigned()
                && (control.kind != ControlKind::Joystick || control.keys.len() == 4)
        });
        let left_out = self.controls.len() - map.controls.len();
        (map, left_out)
    }
}

/// `maps` with `map` in place of its app's: removed when it says nothing, otherwise added or
/// replaced, sorted by package name.
pub fn replace(maps: &[KeyMap], map: KeyMap) -> Result<Vec<KeyMap>, String> {
    let mut list: Vec<KeyMap> = maps
        .iter()
        .filter(|known| known.package_name != map.package_name)
        .cloned()
        .collect();
    if !map.is_empty() {
        if list.len() >= MAX_MAPS {
            return Err(format!(
                "key maps are kept for {MAX_MAPS} apps at most; delete another app's first"
            ));
        }
        list.push(map);
    }
    list.sort_by(|a, b| a.package_name.cmp(&b.package_name));
    Ok(list)
}

/// The map of `package` among `maps`, or an empty one.
pub fn map_of(maps: &[KeyMap], package: &str) -> KeyMap {
    maps.iter()
        .find(|map| map.package_name == package)
        .cloned()
        .unwrap_or_else(|| KeyMap::empty(package))
}

/// What the first line of an exported map says it is.
pub const EXPORT_FORMAT: &str = "dsa-key-map";

/// The version of the export format this host writes and reads.
pub const EXPORT_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Exported {
    format: String,
    version: u32,
    #[serde(flatten)]
    map: KeyMap,
}

/// A map as a file the user keeps or gives to someone: JSON that names its format.
pub fn export(map: &KeyMap) -> String {
    let exported = Exported {
        format: EXPORT_FORMAT.into(),
        version: EXPORT_VERSION,
        map: map.clone(),
    };
    serde_json::to_string_pretty(&exported).unwrap_or_default() + "\n"
}

/// The map a file made by [`export`] holds, checked as the service checks a map, and how many
/// controls it left out because they could not work ([`KeyMap::without_broken`]): a file
/// exported before such controls were refused may hold some.
pub fn import(text: &str) -> Result<(KeyMap, usize), String> {
    let exported: Exported = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("this is not a DSA key map file: {e}"))?;
    if exported.format != EXPORT_FORMAT {
        return Err(format!(
            "this file holds {:?}, not a DSA key map",
            exported.format
        ));
    }
    if exported.version != EXPORT_VERSION {
        return Err(format!(
            "this key map file is of version {}; this DSA reads version {EXPORT_VERSION}",
            exported.version
        ));
    }
    let (map, left_out) = exported.map.without_broken();
    Ok((map.checked()?, left_out))
}

/// How a key or button is written on its control's mark: short, as on a key cap.
pub fn trigger_label(trigger: Trigger) -> String {
    match trigger {
        Trigger::Key(key) => key_label(key),
        Trigger::Mouse(button) => mouse_label(button).to_string(),
    }
}

/// How a mouse button is written on a control's mark.
pub fn mouse_label(button: u32) -> &'static str {
    match button {
        2 => "RMB",
        4 => "MMB",
        8 => "M4",
        16 => "M5",
        _ => "?",
    }
}

/// How a key is written on a control's mark.
pub fn key_label(key: u32) -> String {
    use keycode::*;
    if (A..=Z).contains(&key) {
        return char::from(b'A' + (key - A) as u8).to_string();
    }
    if (NUM_0..=NUM_9).contains(&key) {
        return char::from(b'0' + (key - NUM_0) as u8).to_string();
    }
    if (NUMPAD_0..=NUMPAD_9).contains(&key) {
        return format!("Num{}", key - NUMPAD_0);
    }
    if (F1..=F12).contains(&key) {
        return format!("F{}", key - F1 + 1);
    }
    let name = match key {
        DPAD_UP => "\u{2191}",
        DPAD_DOWN => "\u{2193}",
        DPAD_LEFT => "\u{2190}",
        DPAD_RIGHT => "\u{2192}",
        SPACE => "Space",
        ENTER | NUMPAD_ENTER => "Enter",
        TAB => "Tab",
        ESCAPE => "Esc",
        DEL => "Bksp",
        FORWARD_DEL => "Del",
        SHIFT_LEFT => "LShift",
        SHIFT_RIGHT => "RShift",
        CTRL_LEFT => "LCtrl",
        CTRL_RIGHT => "RCtrl",
        ALT_LEFT => "LAlt",
        ALT_RIGHT => "RAlt",
        CAPS_LOCK => "Caps",
        GRAVE => "`",
        MINUS => "-",
        EQUALS => "=",
        LEFT_BRACKET => "[",
        RIGHT_BRACKET => "]",
        BACKSLASH => "\\",
        SEMICOLON => ";",
        APOSTROPHE => "'",
        COMMA => ",",
        PERIOD => ".",
        SLASH => "/",
        PAGE_UP => "PgUp",
        PAGE_DOWN => "PgDn",
        MOVE_HOME => "Home",
        MOVE_END => "End",
        INSERT => "Ins",
        NUMPAD_DIVIDE => "Num/",
        NUMPAD_MULTIPLY => "Num*",
        NUMPAD_SUBTRACT => "Num-",
        NUMPAD_ADD => "Num+",
        NUMPAD_DOT => "Num.",
        _ => return format!("#{key}"),
    };
    name.to_string()
}

/// The label of a whole control: its key, its mouse button, a joystick's four keys, or
/// nothing yet.
pub fn control_label(control: &KeyControl) -> String {
    if control.kind == ControlKind::Joystick {
        if control.keys == WASD {
            return "WASD".into();
        }
        if control.keys == ARROWS {
            return "\u{2191}\u{2190}\u{2193}\u{2192}".into();
        }
        return control
            .keys
            .iter()
            .map(|key| key_label(*key))
            .collect::<Vec<_>>()
            .join("");
    }
    control
        .triggers()
        .first()
        .map(|trigger| trigger_label(*trigger))
        .unwrap_or_else(|| "?".into())
}

/// The shortcuts a window with a key map takes while the user plays: Ctrl+Shift with a
/// letter, which a game rarely asks for and typing never makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapShortcut {
    /// Ctrl+Shift+K: turns the app's map on or off.
    Toggle,
    /// Ctrl+Shift+H: shows or hides the key hints over the game.
    Hints,
    /// Ctrl+Shift+E: opens the editor over the game, or closes it.
    Edit,
}

impl MapShortcut {
    /// How the shortcut is written, as Windows and the Linux desktops write a shortcut.
    pub fn keys(self) -> &'static str {
        self.keys_in(ShortcutStyle::Control)
    }

    /// How the shortcut is written on a host whose shortcuts take `style`'s modifier.
    pub fn keys_in(self, style: ShortcutStyle) -> &'static str {
        match (style, self) {
            (ShortcutStyle::Control, MapShortcut::Toggle) => "Ctrl+Shift+K",
            (ShortcutStyle::Control, MapShortcut::Hints) => "Ctrl+Shift+H",
            (ShortcutStyle::Control, MapShortcut::Edit) => "Ctrl+Shift+E",
            (ShortcutStyle::Command, MapShortcut::Toggle) => "\u{21e7}\u{2318}K",
            (ShortcutStyle::Command, MapShortcut::Hints) => "\u{21e7}\u{2318}H",
            (ShortcutStyle::Command, MapShortcut::Edit) => "\u{21e7}\u{2318}E",
        }
    }
}

/// Which modifier a host's own shortcuts take with Shift: Ctrl on Windows and Linux, as their
/// programs' shortcuts do, and Command on macOS, where every program's commands are on Command
/// and Ctrl is left to what runs inside (here, the game).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutStyle {
    Control,
    Command,
}

/// The modifiers held with a key, as the host reads them. `meta` is the Windows key, the
/// Super key, or the Mac's Command key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

/// The shortcut a key pressed with `held` is, if any, on a host of `style`: its modifier and
/// Shift, and no other.
pub fn shortcut_in(style: ShortcutStyle, key: u32, held: Modifiers) -> Option<MapShortcut> {
    let (ctrl, meta) = match style {
        ShortcutStyle::Control => (held.ctrl, held.meta),
        // On a Mac Command takes Ctrl's place, and Ctrl the system key's.
        ShortcutStyle::Command => (held.meta, held.ctrl),
    };
    shortcut(key, ctrl, held.shift, held.alt, meta)
}

/// The shortcut a key pressed with these modifiers is, if any. Alt or the system key with it
/// makes none, so AltGr (Ctrl+Alt) never does.
pub fn shortcut(key: u32, ctrl: bool, shift: bool, alt: bool, meta: bool) -> Option<MapShortcut> {
    if !ctrl || !shift || alt || meta {
        return None;
    }
    let letter = |c: char| keycode::letter(c);
    if Some(key) == letter('k') {
        Some(MapShortcut::Toggle)
    } else if Some(key) == letter('h') {
        Some(MapShortcut::Hints)
    } else if Some(key) == letter('e') {
        Some(MapShortcut::Edit)
    } else {
        None
    }
}

/// What a mapped touch does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Down,
    Move,
    Up,
}

/// One touch a [`TouchMapper`] sends, at a point of the window's client area in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Touch {
    pub pointer_id: u32,
    pub phase: TouchPhase,
    pub x: f32,
    pub y: f32,
}

/// A touch to send later: a swipe's moves and lift.
#[derive(Debug, Clone, Copy)]
struct Pending {
    at: Instant,
    touch: Touch,
}

/// An event after which the window can no longer count on seeing the release of a key or
/// mouse button the map holds, or after which the map must not touch: each one ends the map's
/// touches, as [`TouchMapper::end`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapEnd {
    /// The window lost the keyboard focus: the keys' releases go to another window.
    FocusLost,
    /// The window entered a loop of the system's own (moving or sizing it with the pointer, its
    /// window menu) that takes the keys and buttons before the window's map sees them.
    SystemLoop,
    /// The editor opened over the window: every key is the editor's while it is open.
    EditorOpened,
    /// The window is closing: nothing is left to lift its touches later.
    WindowClosed,
    /// The mapped mouse buttons were released where the window does not hear it: another
    /// window took the mouse from it. Only the controls the mouse works end.
    MouseLost,
}

/// The state of one control while its key is down.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Held {
    /// A hold's touch, or a joystick's at its point.
    Down { x: f32, y: f32 },
    /// A repeat, with when it taps next.
    Repeating { next: Instant },
}

/// Turns keys and mouse buttons into touches by one app's map, for one window.
///
/// The window gives it every key and mapped mouse button while the window has the keyboard
/// focus ([`TouchMapper::press`]), and calls [`TouchMapper::tick`] by
/// [`TouchMapper::next_due`] for the touches that come later. A key the mapper takes never
/// reaches the app as a key: neither its press, its repeats nor its release.
///
/// Every touch the mapper puts down is lifted exactly once: by its own key's release, at once
/// (a tap, each of a repeat's taps), by its own time (a swipe), or by an event that ends the
/// map's touches ([`MapEnd`], a new map, the map turned off, a text field taking the focus).
/// After such an event a key still held works nothing until it is pressed again, since its
/// release may never come.
///
/// A tap's press and lift, and a joystick's press and first move, go out together. The guest
/// holds a contact's later events back until the app has had its press in a frame of its
/// own, so a game that reads its touches once a frame sees the press; a fixed wait here would
/// be either too short for a slow frame or a delay on every tap for a fast one.
#[derive(Debug, Clone)]
pub struct TouchMapper {
    map: KeyMap,
    /// The window's client area, in pixels.
    size: (f32, f32),
    /// Whether a text field of the app has the focus, which turns the map off.
    text_field: bool,
    /// The keys and buttons the mapper took and that are still down.
    down: Vec<Trigger>,
    /// The keys the mapper took before an event ended its touches, whose releases are still
    /// the mapper's (so the app never sees a release it never saw pressed), but which work no
    /// control until they are pressed again.
    released_unseen: Vec<Trigger>,
    /// Each control's state while its key is down, by index.
    held: Vec<Option<Held>>,
    /// The pointers that are down, by control index.
    touching: Vec<Option<(f32, f32)>>,
    pending: Vec<Pending>,
}

impl TouchMapper {
    pub fn new(map: KeyMap) -> TouchMapper {
        let count = map.controls.len();
        TouchMapper {
            map,
            size: (0.0, 0.0),
            text_field: false,
            down: Vec::new(),
            released_unseen: Vec::new(),
            held: vec![None; count],
            touching: vec![None; count],
            pending: Vec::new(),
        }
    }

    pub fn map(&self) -> &KeyMap {
        &self.map
    }

    /// Whether keys turn into touches now: the map is on, has a control, and no text field has
    /// the focus.
    pub fn active(&self) -> bool {
        self.map.on && !self.text_field && self.map.controls.iter().any(KeyControl::is_assigned)
    }

    /// Takes a new map, lifting every touch of the old one first.
    pub fn set_map(&mut self, map: KeyMap) -> Vec<Touch> {
        let lifted = self.release_all();
        let count = map.controls.len();
        self.map = map;
        self.held = vec![None; count];
        self.touching = vec![None; count];
        lifted
    }

    /// Turns the map on or off, as the shortcut does; off lifts every touch.
    pub fn set_on(&mut self, on: bool) -> Vec<Touch> {
        self.map.on = on;
        if on {
            Vec::new()
        } else {
            self.release_all()
        }
    }

    /// The window's client area changed size.
    pub fn set_size(&mut self, width: f32, height: f32) {
        self.size = (width.max(0.0), height.max(0.0));
    }

    /// A text field of the app took the focus, or lost it. While one has it, keys reach the
    /// app as they are, so the user can type, and the mapper lifts every touch it holds.
    pub fn set_text_field(&mut self, focused: bool) -> Vec<Touch> {
        self.text_field = focused;
        if focused {
            self.release_all()
        } else {
            Vec::new()
        }
    }

    fn pointer(index: usize) -> u32 {
        FIRST_POINTER_ID + index as u32
    }

    /// Where control `index` sits on the window now, in pixels.
    fn point(&self, index: usize) -> (f32, f32) {
        let control = &self.map.controls[index];
        (control.x * self.size.0, control.y * self.size.1)
    }

    fn touch(&mut self, index: usize, phase: TouchPhase, (x, y): (f32, f32)) -> Touch {
        self.touching[index] = match phase {
            TouchPhase::Up => None,
            _ => Some((x, y)),
        };
        Touch {
            pointer_id: Self::pointer(index),
            phase,
            x,
            y,
        }
    }

    /// Lifts control `index`'s touch now if it is down, dropping what was still to come of it.
    fn lift_now(&mut self, index: usize, out: &mut Vec<Touch>) {
        let pointer = Self::pointer(index);
        self.pending
            .retain(|pending| pending.touch.pointer_id != pointer);
        if let Some(at) = self.touching[index] {
            out.push(self.touch(index, TouchPhase::Up, at));
        }
    }

    /// A tap at control `index`'s point: down and up together. The guest puts the lift in a
    /// later frame of the app than the press.
    fn tap(&mut self, index: usize, out: &mut Vec<Touch>) {
        self.lift_now(index, out);
        let point = self.point(index);
        out.push(self.touch(index, TouchPhase::Down, point));
        out.push(self.touch(index, TouchPhase::Up, point));
    }

    fn swipe(&mut self, index: usize, now: Instant, out: &mut Vec<Touch>) {
        self.lift_now(index, out);
        let (x, y) = self.point(index);
        let control = &self.map.controls[index];
        let (end_x, end_y) = (
            (control.x + control.dx).clamp(0.0, 1.0) * self.size.0,
            (control.y + control.dy).clamp(0.0, 1.0) * self.size.1,
        );
        out.push(self.touch(index, TouchPhase::Down, (x, y)));
        let pointer_id = Self::pointer(index);
        for step in 1..=SWIPE_STEPS {
            let part = step as f32 / SWIPE_STEPS as f32;
            let at = now + SWIPE_TIME * step / SWIPE_STEPS;
            let point = (x + (end_x - x) * part, y + (end_y - y) * part);
            self.pending.push(Pending {
                at,
                touch: Touch {
                    pointer_id,
                    phase: TouchPhase::Move,
                    x: point.0,
                    y: point.1,
                },
            });
        }
        self.pending.push(Pending {
            at: now + SWIPE_TIME + Duration::from_millis(1),
            touch: Touch {
                pointer_id,
                phase: TouchPhase::Up,
                x: end_x,
                y: end_y,
            },
        });
    }

    /// Where a joystick's touch belongs while the keys in `self.down` are held: its centre
    /// moved toward the direction they make together, as far as its radius.
    fn joystick_point(&self, index: usize) -> (f32, f32) {
        let control = &self.map.controls[index];
        let held = |slot: usize| {
            control
                .keys
                .get(slot)
                .is_some_and(|key| self.down.contains(&Trigger::Key(*key)))
        };
        let x = f32::from(u8::from(held(3))) - f32::from(u8::from(held(1)));
        let y = f32::from(u8::from(held(2))) - f32::from(u8::from(held(0)));
        let length = (x * x + y * y).sqrt();
        let (centre_x, centre_y) = self.point(index);
        if length == 0.0 {
            return (centre_x, centre_y);
        }
        let reach = control.radius * self.size.0.min(self.size.1);
        (
            (centre_x + x / length * reach).clamp(0.0, self.size.0),
            (centre_y + y / length * reach).clamp(0.0, self.size.1),
        )
    }

    /// A key or mapped mouse button went down (`down`) or up. `None` when the mapper does not
    /// take it, so it reaches the app as it is; otherwise the touches to send now (perhaps
    /// none, for a key's repeats).
    pub fn press(&mut self, trigger: Trigger, down: bool, now: Instant) -> Option<Vec<Touch>> {
        if let Some(at) = self
            .released_unseen
            .iter()
            .position(|known| *known == trigger)
        {
            self.released_unseen.remove(at);
            if !down {
                // The release of a key held when the map's touches ended: still the mapper's,
                // and it lifts nothing, since nothing of it is down.
                return Some(Vec::new());
            }
            // Pressed again (or repeating after the window got the focus back): a press like
            // any other from here.
        }
        let taken = self.down.contains(&trigger);
        if !down {
            if !taken {
                return None;
            }
            self.down.retain(|known| *known != trigger);
            let mut out = Vec::new();
            if let Some(index) = self.map.control_of(trigger) {
                self.released(index, now, &mut out);
            }
            return Some(out);
        }
        if taken {
            // A repeat of a key the mapper holds.
            return Some(Vec::new());
        }
        if !self.active() {
            return None;
        }
        let index = self.map.control_of(trigger)?;
        self.down.push(trigger);
        let mut out = Vec::new();
        match self.map.controls[index].kind {
            ControlKind::Tap => self.tap(index, &mut out),
            ControlKind::Hold => {
                self.lift_now(index, &mut out);
                let point = self.point(index);
                out.push(self.touch(index, TouchPhase::Down, point));
                self.held[index] = Some(Held::Down {
                    x: point.0,
                    y: point.1,
                });
            }
            ControlKind::Swipe => self.swipe(index, now, &mut out),
            ControlKind::Repeat => {
                let interval = self.interval(index);
                self.tap(index, &mut out);
                self.held[index] = Some(Held::Repeating {
                    next: now + interval,
                });
            }
            ControlKind::Joystick => {
                let point = self.joystick_point(index);
                if self.touching[index].is_none() {
                    // The finger lands on the centre and then moves, as a player's would, so
                    // the game sees a drag.
                    let centre = self.point(index);
                    out.push(self.touch(index, TouchPhase::Down, centre));
                }
                out.push(self.touch(index, TouchPhase::Move, point));
                self.held[index] = Some(Held::Down {
                    x: point.0,
                    y: point.1,
                });
            }
        }
        Some(out)
    }

    fn interval(&self, index: usize) -> Duration {
        Duration::from_millis(u64::from(
            self.map.controls[index]
                .interval_ms
                .clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS),
        ))
    }

    fn released(&mut self, index: usize, _now: Instant, out: &mut Vec<Touch>) {
        match self.map.controls[index].kind {
            // A tap and a swipe finish on their own.
            ControlKind::Tap | ControlKind::Swipe => {}
            ControlKind::Hold => {
                self.held[index] = None;
                self.lift_now(index, out);
            }
            ControlKind::Repeat => {
                // The last tap has lifted; no new one starts.
                self.held[index] = None;
            }
            ControlKind::Joystick => {
                let any_down = self.map.controls[index]
                    .keys
                    .iter()
                    .any(|key| self.down.contains(&Trigger::Key(*key)));
                if any_down {
                    let point = self.joystick_point(index);
                    out.push(self.touch(index, TouchPhase::Move, point));
                    self.held[index] = Some(Held::Down {
                        x: point.0,
                        y: point.1,
                    });
                } else {
                    self.held[index] = None;
                    self.lift_now(index, out);
                }
            }
        }
    }

    /// The touches that are due by `now`: a swipe's steps, a repeat's next tap.
    pub fn tick(&mut self, now: Instant) -> Vec<Touch> {
        let mut out = Vec::new();
        self.pending.sort_by_key(|pending| pending.at);
        while self.pending.first().is_some_and(|first| first.at <= now) {
            let pending = self.pending.remove(0);
            let index = (pending.touch.pointer_id - FIRST_POINTER_ID) as usize;
            if index < self.touching.len() {
                out.push(self.touch(
                    index,
                    pending.touch.phase,
                    (pending.touch.x, pending.touch.y),
                ));
            }
        }
        for index in 0..self.held.len() {
            if let Some(Held::Repeating { next }) = self.held[index] {
                if next <= now {
                    let interval = self.interval(index);
                    self.tap(index, &mut out);
                    // A late tick does not make up the taps it missed.
                    let base = now
                        .checked_sub(interval)
                        .map_or(next, |early| next.max(early));
                    self.held[index] = Some(Held::Repeating {
                        next: base + interval,
                    });
                }
            }
        }
        out
    }

    /// When [`TouchMapper::tick`] has something to do next, if anything.
    pub fn next_due(&self) -> Option<Instant> {
        let pending = self.pending.iter().map(|pending| pending.at);
        let repeats = self.held.iter().filter_map(|held| match held {
            Some(Held::Repeating { next }) => Some(*next),
            _ => None,
        });
        pending.chain(repeats).min()
    }

    /// Ends the map's touches for `why`: the touches to send now. Every event but
    /// [`MapEnd::MouseLost`] lifts every touch, drops what was still to come (a swipe's steps,
    /// a repeat's taps) and lets go of every key and button the mapper holds:
    /// their releases, if they come, are still the mapper's, but a key works nothing again
    /// until it is pressed again. [`MapEnd::MouseLost`] does that for the mouse buttons alone,
    /// whose releases will not come.
    pub fn end(&mut self, why: MapEnd) -> Vec<Touch> {
        match why {
            MapEnd::FocusLost
            | MapEnd::SystemLoop
            | MapEnd::EditorOpened
            | MapEnd::WindowClosed => self.release_all(),
            MapEnd::MouseLost => {
                let mut out = Vec::new();
                let buttons: Vec<Trigger> = self
                    .down
                    .iter()
                    .copied()
                    .filter(|trigger| matches!(trigger, Trigger::Mouse(_)))
                    .collect();
                self.released_unseen
                    .retain(|trigger| !matches!(trigger, Trigger::Mouse(_)));
                for button in buttons {
                    self.down.retain(|known| *known != button);
                    if let Some(index) = self.map.control_of(button) {
                        // A tap and a swipe finish on their own; a hold or a repeat ends as if
                        // the button came up.
                        self.released(index, Instant::now(), &mut out);
                    }
                }
                out
            }
        }
    }

    /// Lifts every touch at once and lets go of every key it holds.
    fn release_all(&mut self) -> Vec<Touch> {
        let mut out = Vec::new();
        self.pending.clear();
        for index in 0..self.touching.len() {
            self.held[index] = None;
            if let Some(at) = self.touching[index] {
                out.push(self.touch(index, TouchPhase::Up, at));
            }
        }
        for trigger in self.down.drain(..) {
            if !self.released_unseen.contains(&trigger) {
                self.released_unseen.push(trigger);
            }
        }
        out
    }

    /// Whether `trigger` is a key or button the mapper holds, whose release is its own.
    pub fn holds(&self, trigger: Trigger) -> bool {
        self.down.contains(&trigger) || self.released_unseen.contains(&trigger)
    }

    /// Whether any touch of the map is down now.
    pub fn touching(&self) -> bool {
        self.touching.iter().any(Option::is_some)
    }

    /// Whether the mapper holds a mouse button, whose release the window must hear.
    pub fn holds_mouse(&self) -> bool {
        self.down
            .iter()
            .any(|trigger| matches!(trigger, Trigger::Mouse(_)))
    }
}

/// The part of a control the pointer is on, in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorPart {
    /// The control's mark: dragging it moves the control.
    Body,
    /// The ring at the mark's edge: dragging it resizes the control.
    Edge,
    /// A swipe's end: dragging it sets the swipe's direction and distance.
    SwipeEnd,
}

/// The control and part of it at `point` (client pixels) of a window of `size`, in the editor:
/// the topmost (last) control whose part is there. A swipe's end is looked at first, then the
/// edges, then the bodies, so a small control is never hidden by a large one's body.
pub fn editor_hit(
    map: &KeyMap,
    size: (f32, f32),
    point: (f32, f32),
) -> Option<(usize, EditorPart)> {
    let smaller = size.0.min(size.1);
    let edge_width = (smaller * 0.012).max(6.0);
    let distance = |x: f32, y: f32| ((point.0 - x).powi(2) + (point.1 - y).powi(2)).sqrt();
    for (index, control) in map.controls.iter().enumerate().rev() {
        if control.kind == ControlKind::Swipe {
            let end = (
                (control.x + control.dx) * size.0,
                (control.y + control.dy) * size.1,
            );
            if distance(end.0, end.1) <= edge_width * 1.5 {
                return Some((index, EditorPart::SwipeEnd));
            }
        }
    }
    for (index, control) in map.controls.iter().enumerate().rev() {
        let radius = control.radius * smaller;
        let from_centre = distance(control.x * size.0, control.y * size.1);
        if (from_centre - radius).abs() <= edge_width {
            return Some((index, EditorPart::Edge));
        }
    }
    for (index, control) in map.controls.iter().enumerate().rev() {
        let radius = control.radius * smaller;
        if distance(control.x * size.0, control.y * size.1) < radius {
            return Some((index, EditorPart::Body));
        }
    }
    None
}

/// `control` as `part` of it is dragged to `point` (client pixels) of a window of `size`,
/// starting from `start` as it was when the drag began and the pointer at `from`.
pub fn editor_drag(
    start: &KeyControl,
    part: EditorPart,
    size: (f32, f32),
    from: (f32, f32),
    point: (f32, f32),
) -> KeyControl {
    let mut control = start.clone();
    if size.0 <= 0.0 || size.1 <= 0.0 {
        return control;
    }
    let smaller = size.0.min(size.1);
    match part {
        EditorPart::Body => {
            control.x = (start.x + (point.0 - from.0) / size.0).clamp(0.0, 1.0);
            control.y = (start.y + (point.1 - from.1) / size.1).clamp(0.0, 1.0);
            // A swipe keeps its end inside the window.
            control.dx = control.dx.clamp(-control.x, 1.0 - control.x);
            control.dy = control.dy.clamp(-control.y, 1.0 - control.y);
        }
        EditorPart::Edge => {
            let centre = (start.x * size.0, start.y * size.1);
            let reach = ((point.0 - centre.0).powi(2) + (point.1 - centre.1).powi(2)).sqrt();
            control.radius = (reach / smaller).clamp(MIN_RADIUS, MAX_RADIUS);
        }
        EditorPart::SwipeEnd => {
            let end_x = (point.0 / size.0).clamp(0.0, 1.0);
            let end_y = (point.1 / size.1).clamp(0.0, 1.0);
            control.dx = end_x - start.x;
            control.dy = end_y - start.y;
            if control.dx == 0.0 && control.dy == 0.0 {
                control.dy = start.dy;
                control.dx = start.dx;
            }
        }
    }
    control
}

/// The intervals the editor offers a repeat control, in milliseconds.
pub const REPEAT_CHOICES: [u32; 4] = [50, 100, 200, 500];

/// One control as the window draws it over the game: where, how large, and its label, in the
/// window's client pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub index: usize,
    pub kind: ControlKind,
    pub centre: (f32, f32),
    pub radius: f32,
    pub label: String,
    /// Whether the editor has it selected.
    pub selected: bool,
    /// A swipe's end.
    pub swipe_end: Option<(f32, f32)>,
    /// Whether it has a key or button yet.
    pub assigned: bool,
}

/// The marks of `map`'s controls over a frame at `origin` of `size` (client pixels), with the
/// control at `selected` marked so.
pub fn marks(
    map: &KeyMap,
    origin: (f32, f32),
    size: (f32, f32),
    selected: Option<usize>,
) -> Vec<Mark> {
    let smaller = size.0.min(size.1);
    map.controls
        .iter()
        .enumerate()
        .map(|(index, control)| Mark {
            index,
            kind: control.kind,
            centre: (origin.0 + control.x * size.0, origin.1 + control.y * size.1),
            radius: (control.radius * smaller).max(4.0),
            label: control_label(control),
            selected: selected == Some(index),
            swipe_end: (control.kind == ControlKind::Swipe).then_some((
                origin.0 + (control.x + control.dx) * size.0,
                origin.1 + (control.y + control.dy) * size.1,
            )),
            assigned: control.is_assigned(),
        })
        .collect()
}

/// What a key does in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorKey {
    /// Esc: the editor closes and keeps what it made.
    Close,
    /// The key changed the map (deleted or assigned a control).
    Changed,
    /// Nothing to do (no control selected).
    Nothing,
}

/// The editor over a game's window: the map being edited, the control selected, and the drag
/// under way. Points are in the frame's own pixels, from its top left; `size` is the frame's.
#[derive(Debug, Clone)]
pub struct KeyMapEditor {
    pub map: KeyMap,
    pub selected: Option<usize>,
    drag: Option<(usize, EditorPart, KeyControl, (f32, f32))>,
}

impl KeyMapEditor {
    pub fn new(map: KeyMap) -> KeyMapEditor {
        KeyMapEditor {
            map,
            selected: None,
            drag: None,
        }
    }

    /// The left button went down at `point`: the control there is selected and its drag
    /// begins, or nothing is selected.
    pub fn press(&mut self, point: (f32, f32), size: (f32, f32)) {
        match editor_hit(&self.map, size, point) {
            Some((index, part)) => {
                self.selected = Some(index);
                self.drag = Some((index, part, self.map.controls[index].clone(), point));
            }
            None => {
                self.selected = None;
                self.drag = None;
            }
        }
    }

    /// The pointer moved to `point`; true when a drag changed the map.
    pub fn drag_to(&mut self, point: (f32, f32), size: (f32, f32)) -> bool {
        let Some((index, part, start, from)) = &self.drag else {
            return false;
        };
        let moved = editor_drag(start, *part, size, *from, point);
        if self.map.controls.get(*index) == Some(&moved) {
            return false;
        }
        self.map.controls[*index] = moved;
        true
    }

    /// The left button went up: the drag ends.
    pub fn release(&mut self) {
        self.drag = None;
    }

    /// Whether a drag is under way.
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Adds a control of `kind` at `point` and selects it; false when the map is full.
    pub fn add(&mut self, kind: ControlKind, point: (f32, f32), size: (f32, f32)) -> bool {
        if self.map.controls.len() >= MAX_CONTROLS || size.0 <= 0.0 || size.1 <= 0.0 {
            return false;
        }
        let mut control = KeyControl::new(kind, point.0 / size.0, point.1 / size.1);
        // A swipe keeps its end inside the window.
        control.dy = control.dy.clamp(-control.y, 1.0 - control.y);
        if control.kind == ControlKind::Swipe && control.dy == 0.0 {
            control.dy = 0.2_f32.min(1.0 - control.y);
        }
        self.map.controls.push(control);
        let index = self.map.controls.len() - 1;
        // A joystick starts on W, A, S and D: any other control that had them gives them up.
        if kind == ControlKind::Joystick {
            self.map = self.map.assigned(index, Trigger::Key(WASD[0]));
        }
        self.selected = Some(index);
        self.drag = None;
        true
    }

    /// Removes the control at `index`.
    pub fn delete(&mut self, index: usize) {
        if index < self.map.controls.len() {
            self.map.controls.remove(index);
        }
        self.selected = None;
        self.drag = None;
    }

    /// A repeat control's interval.
    pub fn set_interval(&mut self, index: usize, interval_ms: u32) {
        if let Some(control) = self.map.controls.get_mut(index) {
            control.interval_ms = interval_ms.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS);
        }
    }

    /// Gives the selected control `trigger`; false when none is selected.
    pub fn assign(&mut self, trigger: Trigger) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        self.map = self.map.assigned(index, trigger);
        true
    }

    /// A key pressed while the editor is open: Esc closes it, Delete or Backspace removes the
    /// selected control, and any other key is given to the selected control.
    pub fn key(&mut self, key: u32) -> EditorKey {
        if key == keycode::ESCAPE {
            return EditorKey::Close;
        }
        let Some(index) = self.selected else {
            return EditorKey::Nothing;
        };
        if key == keycode::FORWARD_DEL || key == keycode::DEL {
            self.delete(index);
            return EditorKey::Changed;
        }
        self.assign(Trigger::Key(key));
        EditorKey::Changed
    }

    /// What the editor made, to keep, and how many controls it left out: the map without the
    /// controls that cannot work ([`KeyMap::without_broken`]).
    pub fn finished(&self) -> (KeyMap, usize) {
        self.map.without_broken()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPACE: u32 = keycode::SPACE;

    #[test]
    fn fr44_the_editor_places_moves_assigns_and_removes_controls() {
        let size = (1000.0, 500.0);
        let mut editor = KeyMapEditor::new(KeyMap::empty("com.example.game"));
        assert!(editor.add(ControlKind::Tap, (500.0, 250.0), size));
        assert_eq!(editor.selected, Some(0));
        assert_eq!(editor.key(SPACE), EditorKey::Changed);
        assert_eq!(editor.map.controls[0].keys, vec![SPACE]);
        // Dragged by its body to the right.
        editor.press((500.0, 250.0), size);
        assert!(editor.dragging());
        assert!(editor.drag_to((600.0, 250.0), size));
        editor.release();
        assert!((editor.map.controls[0].x - 0.6).abs() < 1e-6);
        // A joystick added takes WASD; a key with nothing selected does nothing.
        assert!(editor.add(ControlKind::Joystick, (200.0, 350.0), size));
        assert_eq!(editor.map.controls[1].keys, WASD.to_vec());
        editor.press((900.0, 30.0), size);
        assert_eq!(editor.selected, None);
        assert_eq!(
            editor.key(keycode::letter('q').unwrap()),
            EditorKey::Nothing
        );
        // Delete removes the selected control; Esc closes.
        editor.press((600.0, 250.0), size);
        assert_eq!(editor.key(keycode::FORWARD_DEL), EditorKey::Changed);
        assert_eq!(editor.map.controls.len(), 1);
        assert_eq!(editor.key(keycode::ESCAPE), EditorKey::Close);
        let (kept, left_out) = editor.finished();
        assert_eq!(left_out, 0);
        assert!(kept.clone().checked().is_ok());
        assert_eq!(kept.controls[0].kind, ControlKind::Joystick);
        // The marks follow the frame.
        let marks = marks(&kept, (10.0, 20.0), size, Some(0));
        assert_eq!(marks[0].centre, (210.0, 370.0));
        assert!(marks[0].selected);
        assert_eq!(marks[0].label, "WASD");
    }

    fn key(letter: char) -> u32 {
        keycode::letter(letter).unwrap()
    }

    fn tap_at(x: f32, y: f32, k: u32) -> KeyControl {
        KeyControl {
            keys: vec![k],
            ..KeyControl::new(ControlKind::Tap, x, y)
        }
    }

    fn game_map() -> KeyMap {
        KeyMap {
            package_name: "com.example.game".into(),
            on: true,
            controls: vec![
                tap_at(0.9, 0.8, SPACE),
                KeyControl {
                    x: 0.2,
                    y: 0.7,
                    ..KeyControl::new(ControlKind::Joystick, 0.2, 0.7)
                },
                KeyControl {
                    keys: vec![key('f')],
                    ..KeyControl::new(ControlKind::Hold, 0.5, 0.5)
                },
                KeyControl {
                    keys: vec![key('r')],
                    interval_ms: 100,
                    ..KeyControl::new(ControlKind::Repeat, 0.6, 0.4)
                },
                KeyControl {
                    keys: vec![key('q')],
                    dx: 0.0,
                    dy: -0.2,
                    ..KeyControl::new(ControlKind::Swipe, 0.5, 0.5)
                },
                KeyControl {
                    mouse_button: 2,
                    ..KeyControl::new(ControlKind::Tap, 0.1, 0.1)
                },
            ],
        }
    }

    fn mapper() -> TouchMapper {
        let mut mapper = TouchMapper::new(game_map());
        mapper.set_size(1000.0, 500.0);
        mapper
    }

    #[test]
    fn fr44_a_tap_key_sends_one_touch_down_and_up_at_its_point() {
        let mut mapper = mapper();
        let now = Instant::now();
        let tapped = mapper.press(Trigger::Key(SPACE), true, now).unwrap();
        let at = |phase| Touch {
            pointer_id: FIRST_POINTER_ID,
            phase,
            x: 900.0,
            y: 400.0,
        };
        assert_eq!(tapped, vec![at(TouchPhase::Down), at(TouchPhase::Up)]);
        // Its repeats and its release are the mapper's and send nothing more.
        assert_eq!(mapper.press(Trigger::Key(SPACE), true, now), Some(vec![]));
        assert_eq!(mapper.press(Trigger::Key(SPACE), false, now), Some(vec![]));
        assert!(!mapper.touching());
    }

    #[test]
    fn fr44_a_tap_sends_its_press_and_its_lift_together_with_no_timer() {
        // The host waits for nothing: the guest puts the lift in a later frame of the app.
        let mut mapper = mapper();
        let now = Instant::now();
        let tapped = mapper.press(Trigger::Key(SPACE), true, now).unwrap();
        let phases: Vec<TouchPhase> = tapped.iter().map(|touch| touch.phase).collect();
        assert_eq!(phases, vec![TouchPhase::Down, TouchPhase::Up]);
        assert_eq!(mapper.next_due(), None, "no lift is left for a timer");
        // A repeat's every tap is a press and a lift together too.
        let first = mapper.press(Trigger::Key(key('r')), true, now).unwrap();
        let phases: Vec<TouchPhase> = first.iter().map(|touch| touch.phase).collect();
        assert_eq!(phases, vec![TouchPhase::Down, TouchPhase::Up]);
        assert_eq!(mapper.next_due(), Some(now + Duration::from_millis(100)));
        let next = mapper.tick(now + Duration::from_millis(100));
        let phases: Vec<TouchPhase> = next.iter().map(|touch| touch.phase).collect();
        assert_eq!(phases, vec![TouchPhase::Down, TouchPhase::Up]);
        assert!(!mapper.touching());
    }

    #[test]
    fn fr44_a_held_joystick_key_moves_the_touch_from_the_centre_and_holds_it_until_release() {
        let mut mapper = mapper();
        let now = Instant::now();
        let reach = DEFAULT_JOYSTICK_RADIUS * 500.0;
        let pressed = mapper.press(Trigger::Key(key('d')), true, now).unwrap();
        let pointer = FIRST_POINTER_ID + 1;
        assert_eq!(
            pressed,
            vec![
                Touch {
                    pointer_id: pointer,
                    phase: TouchPhase::Down,
                    x: 200.0,
                    y: 350.0
                },
                Touch {
                    pointer_id: pointer,
                    phase: TouchPhase::Move,
                    x: 200.0 + reach,
                    y: 350.0
                }
            ]
        );
        // Held: nothing lifts it.
        assert!(mapper.tick(now + Duration::from_secs(5)).is_empty());
        // W as well: up and right together, at the same reach.
        let both = mapper.press(Trigger::Key(key('w')), true, now).unwrap();
        assert_eq!(both.len(), 1);
        let diagonal = reach / 2f32.sqrt();
        assert!((both[0].x - (200.0 + diagonal)).abs() < 0.01);
        assert!((both[0].y - (350.0 - diagonal)).abs() < 0.01);
        // D up: straight up.
        let up_only = mapper.press(Trigger::Key(key('d')), false, now).unwrap();
        assert_eq!(up_only[0].phase, TouchPhase::Move);
        assert!((up_only[0].y - (350.0 - reach)).abs() < 0.01);
        // W up: every key is up, and the touch ends.
        let end = mapper.press(Trigger::Key(key('w')), false, now).unwrap();
        assert_eq!(end.len(), 1);
        assert_eq!(end[0].phase, TouchPhase::Up);
    }

    #[test]
    fn fr44_hold_swipe_repeat_and_a_mouse_button_touch_as_their_kinds_say() {
        let mut mapper = mapper();
        let now = Instant::now();
        // Hold: down while the key is, up when it is released.
        let hold = mapper.press(Trigger::Key(key('f')), true, now).unwrap();
        assert_eq!(hold[0].phase, TouchPhase::Down);
        assert!(mapper.tick(now + Duration::from_secs(1)).is_empty());
        let lifted = mapper.press(Trigger::Key(key('f')), false, now).unwrap();
        assert_eq!(lifted[0].phase, TouchPhase::Up);

        // Swipe: down at its point, moves up, lifts at its end.
        let start = mapper.press(Trigger::Key(key('q')), true, now).unwrap();
        assert_eq!((start[0].x, start[0].y), (500.0, 250.0));
        let rest = mapper.tick(now + SWIPE_TIME + Duration::from_millis(5));
        assert_eq!(rest.last().unwrap().phase, TouchPhase::Up);
        assert!((rest.last().unwrap().y - 150.0).abs() < 0.01);
        assert!(rest[..rest.len() - 1]
            .iter()
            .all(|touch| touch.phase == TouchPhase::Move));

        // Repeat: a tap now, and another every interval while held.
        let first = mapper.press(Trigger::Key(key('r')), true, now).unwrap();
        assert_eq!(first[0].phase, TouchPhase::Down);
        let later = mapper.tick(now + Duration::from_millis(100));
        let downs = later
            .iter()
            .filter(|touch| touch.phase == TouchPhase::Down)
            .count();
        assert_eq!(downs, 1);
        mapper.press(Trigger::Key(key('r')), false, now);
        let after = mapper.tick(now + Duration::from_millis(500));
        assert!(after.iter().all(|touch| touch.phase != TouchPhase::Down));

        // The secondary mouse button works its tap.
        let click = mapper.press(Trigger::Mouse(2), true, now).unwrap();
        assert_eq!((click[0].x, click[0].y), (100.0, 50.0));
        // A key the map does not name reaches the app.
        assert_eq!(mapper.press(Trigger::Key(key('z')), true, now), None);
    }

    #[test]
    fn fr44_controls_touch_the_same_place_of_the_window_whatever_its_size() {
        let mut mapper = mapper();
        let now = Instant::now();
        for (width, height) in [(1000.0, 500.0), (2560.0, 1440.0), (640.0, 360.0)] {
            mapper.set_size(width, height);
            let touch = mapper.press(Trigger::Key(SPACE), true, now).unwrap()[0];
            assert!((touch.x / width - 0.9).abs() < 1e-6);
            assert!((touch.y / height - 0.8).abs() < 1e-6);
            mapper.press(Trigger::Key(SPACE), false, now);
        }
    }

    #[test]
    fn fr44_a_focused_text_field_lets_mapped_keys_through_as_typing() {
        let mut mapper = mapper();
        let now = Instant::now();
        let hold = mapper.press(Trigger::Key(key('f')), true, now).unwrap();
        assert_eq!(hold.len(), 1);
        // A text field takes the focus: the held touch lifts, and keys go to the field.
        let lifted = mapper.set_text_field(true);
        assert_eq!(lifted[0].phase, TouchPhase::Up);
        assert_eq!(mapper.press(Trigger::Key(SPACE), true, now), None);
        assert_eq!(mapper.press(Trigger::Key(SPACE), false, now), None);
        // The F that was down before is still the mapper's to release.
        assert_eq!(
            mapper.press(Trigger::Key(key('f')), false, now),
            Some(vec![])
        );
        // The field loses the focus: the map works again.
        mapper.set_text_field(false);
        assert!(mapper.press(Trigger::Key(SPACE), true, now).is_some());
    }

    #[test]
    fn fr44_a_map_that_is_off_takes_no_key_and_turning_it_off_lifts_every_touch() {
        let mut mapper = mapper();
        let now = Instant::now();
        mapper.press(Trigger::Key(key('f')), true, now);
        let lifted = mapper.set_on(false);
        assert_eq!(lifted.len(), 1);
        assert_eq!(mapper.press(Trigger::Key(SPACE), true, now), None);
        assert!(!mapper.active());
        let mut off = TouchMapper::new(KeyMap {
            on: false,
            ..game_map()
        });
        off.set_size(100.0, 100.0);
        assert_eq!(off.press(Trigger::Key(SPACE), true, now), None);
    }

    /// What the guest sees of the mapper's touches: every pointer down, and every one lifted.
    /// It fails a test on a pointer put down twice, lifted twice or lifted without going down.
    #[derive(Default)]
    struct Sink {
        down: Vec<u32>,
        downs: usize,
        ups: usize,
    }

    impl Sink {
        fn take(&mut self, touches: &[Touch]) {
            for touch in touches {
                match touch.phase {
                    TouchPhase::Down => {
                        assert!(
                            !self.down.contains(&touch.pointer_id),
                            "pointer {:#x} went down twice",
                            touch.pointer_id
                        );
                        self.down.push(touch.pointer_id);
                        self.downs += 1;
                    }
                    TouchPhase::Move => assert!(
                        self.down.contains(&touch.pointer_id),
                        "pointer {:#x} moved while up",
                        touch.pointer_id
                    ),
                    TouchPhase::Up => {
                        let at = self
                            .down
                            .iter()
                            .position(|id| *id == touch.pointer_id)
                            .unwrap_or_else(|| {
                                panic!("pointer {:#x} lifted while up", touch.pointer_id)
                            });
                        self.down.remove(at);
                        self.ups += 1;
                    }
                }
            }
        }

        /// Every pointer that went down came up, once.
        fn all_lifted(&self) {
            assert!(self.down.is_empty(), "still down: {:x?}", self.down);
            assert_eq!(self.downs, self.ups);
        }
    }

    /// The mapper with a hold on F, the WASD joystick, a repeat on R and a swipe on Q down,
    /// and a tap on Space.
    fn everything_held(mapper: &mut TouchMapper, sink: &mut Sink, now: Instant) {
        for trigger in [
            Trigger::Key(key('f')),
            Trigger::Key(key('w')),
            Trigger::Key(key('d')),
            Trigger::Key(key('r')),
            Trigger::Key(key('q')),
            Trigger::Key(SPACE),
        ] {
            sink.take(&mapper.press(trigger, true, now).unwrap());
        }
        sink.take(&mapper.tick(now + Duration::from_millis(10)));
        assert!(mapper.touching());
        assert!(!sink.down.is_empty());
    }

    /// After an event ended the touches: the releases that come still are the mapper's and
    /// lift nothing, time sends nothing, and every touch came up once.
    fn nothing_after(mapper: &mut TouchMapper, sink: &mut Sink, now: Instant) {
        sink.all_lifted();
        assert!(!mapper.touching());
        assert_eq!(mapper.next_due(), None);
        for trigger in [
            Trigger::Key(key('f')),
            Trigger::Key(key('w')),
            Trigger::Key(key('d')),
            Trigger::Key(key('r')),
            Trigger::Key(key('q')),
            Trigger::Key(SPACE),
        ] {
            assert_eq!(mapper.press(trigger, false, now), Some(vec![]));
        }
        sink.take(&mapper.tick(now + Duration::from_secs(10)));
        sink.all_lifted();
    }

    #[test]
    fn fr44_every_ending_event_lifts_every_touch_of_the_map_once() {
        for why in [
            MapEnd::FocusLost,
            MapEnd::SystemLoop,
            MapEnd::EditorOpened,
            MapEnd::WindowClosed,
        ] {
            let mut mapper = mapper();
            let mut sink = Sink::default();
            let now = Instant::now();
            everything_held(&mut mapper, &mut sink, now);
            sink.take(&mapper.end(why));
            nothing_after(&mut mapper, &mut sink, now);
            // Ending again lifts nothing more.
            assert!(mapper.end(why).is_empty(), "{why:?} lifted twice");
        }
    }

    #[test]
    fn fr44_turning_the_map_off_a_new_map_or_a_text_field_lifts_every_touch_once() {
        let now = Instant::now();
        let ends: [fn(&mut TouchMapper) -> Vec<Touch>; 3] = [
            |mapper| mapper.set_on(false),
            |mapper| mapper.set_map(game_map()),
            |mapper| mapper.set_text_field(true),
        ];
        for end in ends {
            let mut mapper = mapper();
            let mut sink = Sink::default();
            everything_held(&mut mapper, &mut sink, now);
            sink.take(&end(&mut mapper));
            nothing_after(&mut mapper, &mut sink, now);
        }
    }

    #[test]
    fn fr44_a_key_held_through_a_lost_focus_does_not_hold_the_joystick_afterwards() {
        let mut mapper = mapper();
        let mut sink = Sink::default();
        let now = Instant::now();
        // W down; the window loses the focus and W comes up in another window.
        sink.take(&mapper.press(Trigger::Key(key('w')), true, now).unwrap());
        sink.take(&mapper.end(MapEnd::FocusLost));
        sink.all_lifted();
        // Back in the window: D alone moves the joystick right, not up and right, and its
        // release ends the touch, which W (whose release never came) does not hold down.
        let pressed = mapper.press(Trigger::Key(key('d')), true, now).unwrap();
        sink.take(&pressed);
        let reach = DEFAULT_JOYSTICK_RADIUS * 500.0;
        assert!((pressed.last().unwrap().x - (200.0 + reach)).abs() < 0.01);
        assert!((pressed.last().unwrap().y - 350.0).abs() < 0.01);
        sink.take(&mapper.press(Trigger::Key(key('d')), false, now).unwrap());
        sink.all_lifted();
        // W pressed again works as any press.
        sink.take(&mapper.press(Trigger::Key(key('w')), true, now).unwrap());
        assert!(mapper.touching());
        sink.take(&mapper.press(Trigger::Key(key('w')), false, now).unwrap());
        sink.all_lifted();
    }

    #[test]
    fn fr44_a_mouse_button_released_out_of_hearing_lifts_its_touch_once() {
        let mut map = game_map();
        // A hold on the middle button and a repeat on the back button.
        map.controls.push(KeyControl {
            mouse_button: 4,
            ..KeyControl::new(ControlKind::Hold, 0.3, 0.3)
        });
        map.controls.push(KeyControl {
            mouse_button: 8,
            interval_ms: 100,
            ..KeyControl::new(ControlKind::Repeat, 0.4, 0.4)
        });
        let mut mapper = TouchMapper::new(map);
        mapper.set_size(1000.0, 500.0);
        let mut sink = Sink::default();
        let now = Instant::now();
        sink.take(&mapper.press(Trigger::Mouse(4), true, now).unwrap());
        sink.take(&mapper.press(Trigger::Mouse(8), true, now).unwrap());
        sink.take(&mapper.press(Trigger::Key(key('f')), true, now).unwrap());
        assert!(mapper.holds_mouse());
        sink.take(&mapper.end(MapEnd::MouseLost));
        assert!(!mapper.holds_mouse());
        // The repeat taps no more once its last tap lifts; the key's hold is untouched.
        sink.take(&mapper.tick(now + Duration::from_secs(5)));
        assert_eq!(sink.down, vec![FIRST_POINTER_ID + 2]);
        sink.take(&mapper.press(Trigger::Key(key('f')), false, now).unwrap());
        sink.all_lifted();
    }

    #[test]
    fn fr44_a_tap_is_lifted_once_whatever_ends_the_map_after_it() {
        let mut mapper = mapper();
        let mut sink = Sink::default();
        let now = Instant::now();
        sink.take(&mapper.press(Trigger::Key(SPACE), true, now).unwrap());
        sink.take(&mapper.end(MapEnd::FocusLost));
        sink.take(&mapper.tick(now + Duration::from_secs(1)));
        sink.all_lifted();
        assert_eq!(sink.downs, 1);
    }

    #[test]
    fn fr44_key_mapping_is_off_for_every_app_until_turned_on() {
        let map = map_of(&[], "com.example.game");
        assert!(!map.on);
        assert!(map.controls.is_empty());
        assert!(map.is_empty());
        // An imported or edited map is off unless it says on.
        let parsed: KeyMap =
            serde_json::from_str(r#"{"package_name":"com.example.game"}"#).unwrap();
        assert!(!parsed.on);
    }

    #[test]
    fn fr44_an_exported_map_imports_as_the_same_map() {
        let map = game_map();
        let text = export(&map);
        assert!(text.contains("\"format\": \"dsa-key-map\""));
        assert_eq!(import(&text).unwrap(), (map.clone(), 0));
        assert!(import("{}").is_err());
        assert!(import(&text.replace("dsa-key-map", "something-else")).is_err());
        assert!(import(&text.replace("\"version\": 1", "\"version\": 9")).is_err());
        // It survives the local API as well.
        assert_eq!(KeyMap::from_wire(&map.to_wire()), map);
    }

    #[test]
    fn fr44_a_control_without_a_key_is_never_kept() {
        let mut map = game_map();
        map.controls
            .push(KeyControl::new(ControlKind::Hold, 0.3, 0.3));
        // Sent as it is, the map is refused.
        assert!(map.clone().checked().is_err());
        // A file that holds one imports without it, and says how many it left out.
        let (imported, left_out) = import(&export(&map)).unwrap();
        assert_eq!(left_out, 1);
        assert_eq!(imported, game_map());
        // The editor leaves it out of what it keeps.
        let mut editor = KeyMapEditor::new(game_map());
        assert!(editor.add(ControlKind::Tap, (300.0, 150.0), (1000.0, 500.0)));
        let (kept, left_out) = editor.finished();
        assert_eq!((kept, left_out), (game_map(), 1));
        // A joystick that gave up its keys is not kept either.
        let mut broken = game_map();
        broken.controls[1].keys.clear();
        assert_eq!(broken.without_broken().1, 1);
    }

    #[test]
    fn fr44_a_map_with_a_bad_control_or_a_key_on_two_controls_is_refused() {
        assert!(game_map().checked().is_ok());
        let mut two = game_map();
        two.controls.push(tap_at(0.3, 0.3, SPACE));
        assert!(two.checked().is_err());
        let mut outside = game_map();
        outside.controls[0].x = 1.5;
        assert!(outside.checked().is_err());
        let mut left_button = game_map();
        left_button.controls[5].mouse_button = 1;
        assert!(left_button.checked().is_err());
        let mut short_joystick = game_map();
        short_joystick.controls[1].keys.pop();
        assert!(short_joystick.checked().is_err());
        let mut fast = game_map();
        fast.controls[3].interval_ms = 5;
        assert!(fast.checked().is_err());
        let bad_package = KeyMap {
            package_name: "not a package".into(),
            ..game_map()
        };
        assert!(bad_package.checked().is_err());
    }

    #[test]
    fn fr44_assigning_a_key_takes_it_from_the_control_that_had_it() {
        let map = game_map();
        // Space goes to the hold control: the tap gives it up.
        let moved = map.assigned(2, Trigger::Key(SPACE));
        assert_eq!(moved.controls[2].keys, vec![SPACE]);
        assert!(moved.controls[0].keys.is_empty());
        // The tap, left with no key, is not kept.
        assert!(moved.clone().checked().is_err());
        let (kept, left_out) = moved.without_broken();
        assert_eq!(left_out, 1);
        assert!(kept.checked().is_ok());
        // An arrow makes the joystick the arrows; S on a tap takes the joystick's WASD away.
        let arrows = map.assigned(1, Trigger::Key(keycode::DPAD_LEFT));
        assert_eq!(arrows.controls[1].keys, ARROWS.to_vec());
        let broken = map.assigned(0, Trigger::Key(key('s')));
        assert!(broken.controls[1].keys.is_empty());
        assert_eq!(broken.without_broken().0.controls.len(), 5);
        // A mouse button replaces a key.
        let mouse = map.assigned(0, Trigger::Mouse(4));
        assert_eq!(mouse.controls[0].mouse_button, 4);
        assert!(mouse.controls[0].keys.is_empty());
    }

    #[test]
    fn fr44_the_shortcuts_toggle_the_map_show_the_hints_and_open_the_editor() {
        assert_eq!(
            shortcut(key('k'), true, true, false, false),
            Some(MapShortcut::Toggle)
        );
        assert_eq!(
            shortcut(key('h'), true, true, false, false),
            Some(MapShortcut::Hints)
        );
        assert_eq!(
            shortcut(key('e'), true, true, false, false),
            Some(MapShortcut::Edit)
        );
        // Not without Shift, and never with Alt (AltGr).
        assert_eq!(shortcut(key('k'), true, false, false, false), None);
        assert_eq!(shortcut(key('k'), true, true, true, false), None);
    }

    #[test]
    fn fr44_a_mac_takes_the_shortcuts_on_command_and_shift() {
        let command_shift = Modifiers {
            meta: true,
            shift: true,
            ..Modifiers::default()
        };
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            shortcut_in(ShortcutStyle::Command, key('e'), command_shift),
            Some(MapShortcut::Edit)
        );
        // Ctrl+Shift stays the game's on a Mac, and Command+Shift the guest's elsewhere.
        assert_eq!(
            shortcut_in(ShortcutStyle::Command, key('e'), ctrl_shift),
            None
        );
        assert_eq!(
            shortcut_in(ShortcutStyle::Control, key('k'), ctrl_shift),
            Some(MapShortcut::Toggle)
        );
        assert_eq!(
            shortcut_in(ShortcutStyle::Control, key('k'), command_shift),
            None
        );
        assert_eq!(MapShortcut::Edit.keys(), "Ctrl+Shift+E");
        assert_eq!(
            MapShortcut::Edit.keys_in(ShortcutStyle::Command),
            "\u{21e7}\u{2318}E"
        );
    }

    #[test]
    fn fr44_the_editor_moves_resizes_and_points_a_swipe() {
        let map = game_map();
        let size = (1000.0, 500.0);
        // The tap's body at (900, 400), radius 25 px.
        assert_eq!(
            editor_hit(&map, size, (900.0, 400.0)),
            Some((0, EditorPart::Body))
        );
        assert_eq!(
            editor_hit(&map, size, (925.0, 400.0)),
            Some((0, EditorPart::Edge))
        );
        assert_eq!(editor_hit(&map, size, (700.0, 50.0)), None);
        let moved = editor_drag(
            &map.controls[0],
            EditorPart::Body,
            size,
            (900.0, 400.0),
            (800.0, 300.0),
        );
        assert!((moved.x - 0.8).abs() < 1e-6 && (moved.y - 0.6).abs() < 1e-6);
        let grown = editor_drag(
            &map.controls[0],
            EditorPart::Edge,
            size,
            (925.0, 400.0),
            (950.0, 400.0),
        );
        assert!((grown.radius - 0.1).abs() < 1e-6);
        // The swipe's end, at (500, 150), dragged to the right.
        assert_eq!(
            editor_hit(&map, size, (500.0, 150.0)),
            Some((4, EditorPart::SwipeEnd))
        );
        let pointed = editor_drag(
            &map.controls[4],
            EditorPart::SwipeEnd,
            size,
            (500.0, 150.0),
            (700.0, 250.0),
        );
        assert!((pointed.dx - 0.2).abs() < 1e-6 && pointed.dy.abs() < 1e-6);
    }

    #[test]
    fn fr44_keys_are_labelled_as_on_a_key_cap() {
        assert_eq!(key_label(key('w')), "W");
        assert_eq!(key_label(SPACE), "Space");
        assert_eq!(key_label(keycode::F1 + 4), "F5");
        assert_eq!(control_label(&game_map().controls[1]), "WASD");
        assert_eq!(control_label(&game_map().controls[5]), "RMB");
        assert_eq!(
            control_label(&KeyControl::new(ControlKind::Tap, 0.5, 0.5)),
            "?"
        );
    }
}
