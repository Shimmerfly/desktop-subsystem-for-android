//! The keyboard to touch map on an app's windows: what every host's window code does with the
//! maps of [`crate::key_map`], with no window system in it.
//!
//! A host keeps one [`KeyMapWindows`] on the thread that runs its task windows, keyed by its own
//! window handle. It hands it each key and mouse button of a task window before the window
//! translates or sends it, the events after which the window can no longer count on hearing a
//! release ([`MapEnd`]), a text field of the app taking or losing the focus, and the editor's
//! pointer and menu. Each call says whether the map took the key, and what the host does next
//! ([`Effects`]): the touches to send the guest, the windows whose overlay and timer change, a
//! map to keep, the mouse to take or let go. The host draws the overlay from [`KeyMapWindows::scene`]
//! and calls [`KeyMapWindows::tick`] at [`KeyMapWindows::due`].
//!
//! The shortcuts (Ctrl+Shift+K turns the map on or off, Ctrl+Shift+H shows or hides the key
//! hints, Ctrl+Shift+E opens or closes the editor, Ctrl+Shift+M turns the mouse view on or
//! off; Command in place of Ctrl on a Mac) are taken only while the app's map has a control
//! (a mouse view, for the last), but for the editor's. While the editor is open every key is
//! the editor's, and none reaches the app.
//!
//! While the mouse view is on, the window locks the pointer for it ([`Effects::view_lock`],
//! which the host hands to [`crate::pointer_lock::PointerLock::mouse_view`]) and gives the
//! mouse's own motion to [`KeyMapWindows::view_motion`] while the lock says the mouse view has
//! it. The mouse view turns off with every event that ends the map's touches but the mouse
//! letting go of a button, with the map turned off and with a text field taking the focus.
//!
//! `dsa key` presses keys in a window that may not have the focus ([`KeyMapWindows::press_keys`]):
//! they go through the map as the keyboard's keys do, but never work a shortcut, and what the
//! map does not take goes to the app as key events ([`Effects::keys`]). Nothing activates or
//! focuses the window for them.
//!
//! Nothing here names a host operating system API.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use crate::input::{PointerAction, PointerEvent, PointerTool};
use crate::key_map::{
    self, editor_hit, marks, sensitivity_hundredths, sensitivity_label, shortcut_in, ControlKind,
    EditorKey, EditorPart, KeyMap, KeyMapEditor, MapEnd, MapShortcut, Mark, Modifiers,
    ShortcutStyle, Touch, TouchMapper, TouchPhase, Trigger, REPEAT_CHOICES, SENSITIVITY_CHOICES,
};
use crate::keys::{chord_events, KeyEvent, KeysOutcome, PressedKeys};
use crate::ui_text::key_map::KeyMapText;

/// How long a note ("Key mapping on") shows over the game.
pub const NOTE_TIME: Duration = Duration::from_millis(1500);

/// Where a task's frame is in its window: its size in the task's own pixels, and where it
/// shows in the window's client area (left, top, width, height, in client pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TaskFrame {
    pub task_size: (u32, u32),
    pub in_client: (f32, f32, f32, f32),
}

impl TaskFrame {
    /// The frame's own point and size, for the editor, from a client point of the window.
    pub fn in_frame(&self, (x, y): (f32, f32)) -> ((f32, f32), (f32, f32)) {
        let (left, top, width, height) = self.in_client;
        ((x - left, y - top), (width, height))
    }
}

/// The pointer events that send `touches` (in the task's pixels) to task `task_id` of
/// `task_size`, each kept inside the task.
pub fn pointer_events(task_id: i32, task_size: (u32, u32), touches: &[Touch]) -> Vec<PointerEvent> {
    let (width, height) = (task_size.0.max(1) as f32, task_size.1.max(1) as f32);
    touches
        .iter()
        .map(|touch| {
            let action = match touch.phase {
                TouchPhase::Down => PointerAction::Down,
                TouchPhase::Move => PointerAction::Move,
                TouchPhase::Up => PointerAction::Up,
            };
            let mut event = PointerEvent::new(
                task_id,
                action,
                PointerTool::Touch,
                (
                    touch.x.clamp(0.0, width - 1.0),
                    touch.y.clamp(0.0, height - 1.0),
                ),
            );
            event.pointer_id = touch.pointer_id;
            event.pressure = if touch.phase == TouchPhase::Up {
                0.0
            } else {
                1.0
            };
            event
        })
        .collect()
}

/// What a mouse button asks of the window's hold on the mouse, on a host where a window takes
/// the mouse to hear a button's release off it (Windows). A host whose window system gives the
/// release to the window that saw the press does nothing with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseCapture {
    Take,
    Release,
}

/// The mouse as the host sees it when a button goes down or up: whether the window holds the
/// mouse, whether any button is still held, and whether the window's pointer is locked for the
/// key map's mouse view now ([`crate::pointer_lock::PointerLock::view_has_mouse`]), which the
/// left button's control needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MouseState {
    pub has_capture: bool,
    pub buttons_held: bool,
    pub view_has_mouse: bool,
}

/// What the host does after a call.
#[derive(Debug, Clone, PartialEq)]
pub struct Effects<W> {
    /// The touches to send the guest, in order.
    pub input: Vec<PointerEvent>,
    /// The key events to send the guest after the touches, in order: the keys of `dsa key` the
    /// map did not take.
    pub keys: Vec<KeyEvent>,
    /// The windows whose overlay is drawn again from [`KeyMapWindows::scene`].
    pub redraw: Vec<W>,
    /// The windows whose timer is set again to [`KeyMapWindows::due`] (or
    /// [`KeyMapWindows::touch_due`]).
    pub timers: Vec<W>,
    /// A map the user made, to keep in the service.
    pub save: Option<KeyMap>,
    pub capture: Option<(W, MouseCapture)>,
    /// The windows whose mouse view turned on (`true`: lock the pointer for it) or off, in
    /// order. A closing window is not named: its lock ends with it.
    pub view_lock: Vec<(W, bool)>,
    /// Lines for the host's log.
    pub log: Vec<String>,
}

impl<W> Default for Effects<W> {
    fn default() -> Effects<W> {
        Effects {
            input: Vec::new(),
            keys: Vec::new(),
            redraw: Vec::new(),
            timers: Vec::new(),
            save: None,
            capture: None,
            view_lock: Vec::new(),
            log: Vec::new(),
        }
    }
}

impl<W: Copy + PartialEq> Effects<W> {
    fn redraw(&mut self, window: W) {
        if !self.redraw.contains(&window) {
            self.redraw.push(window);
        }
    }

    fn timer(&mut self, window: W) {
        if !self.timers.contains(&window) {
            self.timers.push(window);
        }
    }

    /// Takes in what another call asked for, after this one's.
    pub fn extend(&mut self, other: Effects<W>) {
        self.input.extend(other.input);
        self.keys.extend(other.keys);
        for window in other.redraw {
            self.redraw(window);
        }
        for window in other.timers {
            self.timer(window);
        }
        if other.save.is_some() {
            self.save = other.save;
        }
        if other.capture.is_some() {
            self.capture = other.capture;
        }
        self.view_lock.extend(other.view_lock);
        self.log.extend(other.log);
    }
}

/// What the overlay over a window shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub marks: Vec<Mark>,
    /// Whether the editor is open: the overlay then takes the pointer and dims the game.
    pub editing: bool,
    /// A short note across the middle.
    pub note: Option<String>,
    /// The editor's instructions across the top.
    pub instructions: Option<String>,
}

/// What a command of the editor's menu does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditorCommand {
    Add(ControlKind),
    Delete,
    /// The right mouse button works the control.
    RightButton,
    /// The left mouse button works the control, while the mouse view is on.
    LeftButton,
    /// A repeat's interval, in milliseconds.
    Interval(u32),
    /// A mouse view's sensitivity, in hundredths ([`SENSITIVITY_CHOICES`]).
    Sensitivity(u32),
    SaveClose,
    Discard,
}

impl EditorCommand {
    const ADD: u32 = 1;
    const DELETE: u32 = 20;
    const RIGHT_BUTTON: u32 = 21;
    const LEFT_BUTTON: u32 = 22;
    const INTERVAL: u32 = 30;
    const SAVE: u32 = 40;
    const DISCARD: u32 = 41;
    const SENSITIVITY: u32 = 50;

    /// The command's number in a host's menu: never 0, which a menu returns for none.
    pub fn id(self) -> u32 {
        match self {
            EditorCommand::Add(kind) => {
                Self::ADD
                    + ControlKind::ALL
                        .iter()
                        .position(|known| *known == kind)
                        .unwrap_or(0) as u32
            }
            EditorCommand::Delete => Self::DELETE,
            EditorCommand::RightButton => Self::RIGHT_BUTTON,
            EditorCommand::LeftButton => Self::LEFT_BUTTON,
            EditorCommand::Interval(ms) => {
                Self::INTERVAL
                    + REPEAT_CHOICES
                        .iter()
                        .position(|known| *known == ms)
                        .unwrap_or(0) as u32
            }
            EditorCommand::Sensitivity(hundredths) => {
                Self::SENSITIVITY
                    + SENSITIVITY_CHOICES
                        .iter()
                        .position(|known| *known == hundredths)
                        .unwrap_or(0) as u32
            }
            EditorCommand::SaveClose => Self::SAVE,
            EditorCommand::Discard => Self::DISCARD,
        }
    }

    /// The command numbered `id` ([`EditorCommand::id`]).
    pub fn from_id(id: u32) -> Option<EditorCommand> {
        let kinds = ControlKind::ALL.len() as u32;
        let intervals = REPEAT_CHOICES.len() as u32;
        let sensitivities = SENSITIVITY_CHOICES.len() as u32;
        Some(match id {
            id if (Self::SENSITIVITY..Self::SENSITIVITY + sensitivities).contains(&id) => {
                EditorCommand::Sensitivity(SENSITIVITY_CHOICES[(id - Self::SENSITIVITY) as usize])
            }
            Self::DELETE => EditorCommand::Delete,
            Self::RIGHT_BUTTON => EditorCommand::RightButton,
            Self::LEFT_BUTTON => EditorCommand::LeftButton,
            Self::SAVE => EditorCommand::SaveClose,
            Self::DISCARD => EditorCommand::Discard,
            id if (Self::ADD..Self::ADD + kinds).contains(&id) => {
                EditorCommand::Add(ControlKind::ALL[(id - Self::ADD) as usize])
            }
            id if (Self::INTERVAL..Self::INTERVAL + intervals).contains(&id) => {
                EditorCommand::Interval(REPEAT_CHOICES[(id - Self::INTERVAL) as usize])
            }
            _ => return None,
        })
    }
}

/// One line of the editor's menu.
#[derive(Debug, Clone, PartialEq)]
pub enum EditorMenuEntry {
    Item {
        command: EditorCommand,
        label: String,
        checked: bool,
        /// The key that does the same, shown beside the label.
        shortcut: Option<&'static str>,
    },
    Separator,
}

/// The editor's menu, opened at `point` of the window's client area on the control `hit` (or
/// none): what it offers, and what its commands act on.
#[derive(Debug, Clone, PartialEq)]
pub struct EditorMenu {
    pub point: (f32, f32),
    pub hit: Option<usize>,
    pub entries: Vec<EditorMenuEntry>,
}

/// The menu the editor offers at a control (`hit`, with the control), or at an empty place:
/// remove the control, give it the right mouse button or the left one (whose label says it works
/// only while the mouse view is on), a repeat's interval or a mouse view's
/// sensitivity, then a control of each kind to add, and save or discard.
pub fn editor_menu_entries(
    text: &KeyMapText,
    control: Option<&key_map::KeyControl>,
) -> Vec<EditorMenuEntry> {
    let item = |command: EditorCommand, label: &str, checked: bool| EditorMenuEntry::Item {
        command,
        label: label.to_string(),
        checked,
        shortcut: None,
    };
    let mut entries = Vec::new();
    if let Some(control) = control {
        entries.push(item(EditorCommand::Delete, text.delete, false));
        if !matches!(control.kind, ControlKind::Joystick | ControlKind::MouseView) {
            entries.push(item(
                EditorCommand::RightButton,
                text.right_button,
                control.mouse_button == 2,
            ));
            entries.push(item(
                EditorCommand::LeftButton,
                text.left_button,
                control.mouse_button == key_map::LEFT_BUTTON,
            ));
        }
        if control.kind == ControlKind::Repeat {
            for ms in REPEAT_CHOICES {
                entries.push(item(
                    EditorCommand::Interval(ms),
                    &text.every_ms.replace("{ms}", &ms.to_string()),
                    control.interval_ms == ms,
                ));
            }
        }
        if control.kind == ControlKind::MouseView {
            let now = sensitivity_hundredths(control.sensitivity);
            for hundredths in SENSITIVITY_CHOICES {
                entries.push(item(
                    EditorCommand::Sensitivity(hundredths),
                    &text.sensitivity.replace(
                        "{value}",
                        &sensitivity_label(key_map::sensitivity_of(hundredths)),
                    ),
                    now == hundredths,
                ));
            }
        }
        entries.push(EditorMenuEntry::Separator);
    }
    for kind in ControlKind::ALL {
        let label = kind_label(text, kind);
        entries.push(item(EditorCommand::Add(kind), label, false));
    }
    entries.push(EditorMenuEntry::Separator);
    entries.push(EditorMenuEntry::Item {
        command: EditorCommand::SaveClose,
        label: text.save_close.to_string(),
        checked: false,
        shortcut: Some("Esc"),
    });
    entries.push(item(EditorCommand::Discard, text.discard, false));
    entries
}

/// What a control of `kind` is called in the user's language.
pub fn kind_label(text: &KeyMapText, kind: ControlKind) -> &'static str {
    match kind {
        ControlKind::Tap => text.tap,
        ControlKind::Hold => text.hold,
        ControlKind::Joystick => text.joystick,
        ControlKind::Swipe => text.swipe,
        ControlKind::Repeat => text.repeat,
        ControlKind::MouseView => text.mouse_view,
    }
}

/// One task window's map.
#[derive(Debug, Clone)]
struct MappedWindow {
    package: String,
    task_id: i32,
    mapper: TouchMapper,
    /// The key codes whose release is the map's, after a shortcut it took.
    swallow_up: Vec<u32>,
    editor: Option<KeyMapEditor>,
    /// A short note over the game, and when it ends.
    note: Option<(String, Instant)>,
    /// Whether the window took the mouse for a mapped button.
    captured: bool,
    /// Whether the window was last told to lock the pointer for the mouse view.
    view_locked: bool,
    /// The keys of `dsa key` that went to the app as key events and are still down, in the
    /// order they went down.
    pressed: Vec<u32>,
}

/// The key maps of a host's task windows, on the thread that runs them. `W` is the host's
/// window handle.
#[derive(Debug, Clone)]
pub struct KeyMapWindows<W> {
    style: ShortcutStyle,
    text: KeyMapText,
    /// Each app's map as the service keeps it.
    maps: HashMap<String, KeyMap>,
    /// Whether the key hints show over the game while the map is on.
    hints: bool,
    windows: HashMap<W, MappedWindow>,
    /// Where the clock of the key events this makes starts.
    epoch: Instant,
}

/// Where each window's task frame is, as the host knows it.
pub type FrameOf<'a, W> = &'a dyn Fn(W) -> Option<TaskFrame>;

fn task_size<W: Copy>(frame: FrameOf<'_, W>, window: W) -> (u32, u32) {
    frame(window).map_or((1, 1), |frame| frame.task_size)
}

impl<W: Copy + Eq + Hash> KeyMapWindows<W> {
    /// No window yet, every map empty until the service's arrive, the hints on.
    pub fn new(style: ShortcutStyle, text: KeyMapText) -> KeyMapWindows<W> {
        KeyMapWindows {
            style,
            text,
            maps: HashMap::new(),
            hints: true,
            windows: HashMap::new(),
            epoch: Instant::now(),
        }
    }

    /// The words in the user's language, from now on.
    pub fn set_text(&mut self, text: KeyMapText) {
        self.text = text;
    }

    pub fn text(&self) -> &KeyMapText {
        &self.text
    }

    /// `package`'s map as it is now.
    pub fn map(&self, package: &str) -> KeyMap {
        self.maps
            .get(package)
            .cloned()
            .unwrap_or_else(|| KeyMap::empty(package))
    }

    /// Whether `window` is a task window this keeps a map for.
    pub fn has(&self, window: W) -> bool {
        self.windows.contains_key(&window)
    }

    /// Whether the editor is open over `window`.
    pub fn editing(&self, window: W) -> bool {
        self.windows
            .get(&window)
            .is_some_and(|mapped| mapped.editor.is_some())
    }

    /// The windows this keeps a map for.
    pub fn windows(&self) -> Vec<W> {
        self.windows.keys().copied().collect()
    }

    /// Tells the host of every window whose mouse view turned on or off since it was last told,
    /// so it locks or unlocks the pointer for it.
    fn sync_views(&mut self, out: &mut Effects<W>) {
        for (window, mapped) in self.windows.iter_mut() {
            let on = mapped.mapper.view_on();
            if on != mapped.view_locked {
                mapped.view_locked = on;
                out.view_lock.push((*window, on));
            }
        }
    }

    fn lifted(&self, window: W, touches: &[Touch], frame: FrameOf<'_, W>, out: &mut Effects<W>) {
        if let Some(mapped) = self.windows.get(&window) {
            out.input.extend(pointer_events(
                mapped.task_id,
                task_size(frame, window),
                touches,
            ));
        }
        out.timer(window);
    }

    /// The service's maps, every one the user has: each window whose app's map changed takes
    /// it, lifting its touches. A window whose map is the same keeps its touches.
    pub fn set_maps(&mut self, maps: &[KeyMap], frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let mut packages: Vec<String> = maps.iter().map(|map| map.package_name.clone()).collect();
        for mapped in self.windows.values() {
            if !packages.contains(&mapped.package) {
                packages.push(mapped.package.clone());
            }
        }
        for package in packages {
            let map = key_map::map_of(maps, &package);
            if self.maps.get(&package) == Some(&map) {
                continue;
            }
            self.maps.insert(package.clone(), map.clone());
            let windows: Vec<W> = self
                .windows
                .iter()
                .filter(|(_, mapped)| mapped.package == package)
                .map(|(window, _)| *window)
                .collect();
            for window in windows {
                let touches = match self.windows.get_mut(&window) {
                    Some(mapped) => mapped.mapper.set_map(map.clone()),
                    None => continue,
                };
                self.lifted(window, &touches, frame, &mut out);
                out.redraw(window);
            }
        }
        self.sync_views(&mut out);
        out
    }

    /// A task window of `package` opened, showing task `task_id`.
    pub fn window_opened(&mut self, window: W, package: &str, task_id: i32) -> Effects<W> {
        let mapper = TouchMapper::new(self.map(package));
        self.windows.insert(
            window,
            MappedWindow {
                package: package.to_string(),
                task_id,
                mapper,
                swallow_up: Vec::new(),
                editor: None,
                note: None,
                captured: false,
                view_locked: false,
                pressed: Vec::new(),
            },
        );
        let mut out = Effects::default();
        out.redraw(window);
        out
    }

    /// The window shows task `task_id` from now on (a task recreated under a new ID).
    pub fn set_task(&mut self, window: W, task_id: i32, frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if mapped.task_id == task_id {
            return out;
        }
        let touches = mapped.mapper.end(MapEnd::WindowClosed);
        self.lifted(window, &touches, frame, &mut out);
        if let Some(mapped) = self.windows.get_mut(&window) {
            mapped.task_id = task_id;
        }
        self.sync_views(&mut out);
        out
    }

    /// A task window is closing: its touches lift, and it is forgotten. The host stops its
    /// timer and drops its overlay.
    pub fn window_closed(&mut self, window: W, frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mut mapped) = self.windows.remove(&window) else {
            return out;
        };
        let touches = mapped.mapper.end(MapEnd::WindowClosed);
        out.input = pointer_events(mapped.task_id, task_size(frame, window), &touches);
        out
    }

    /// A text field of the app took the keyboard focus in the window's task, or lost it: the
    /// map takes no key while one has it.
    pub fn text_field(&mut self, window: W, focused: bool, frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        let touches = mapped.mapper.set_text_field(focused);
        self.lifted(window, &touches, frame, &mut out);
        out.redraw(window);
        self.sync_views(&mut out);
        out
    }

    /// The window can no longer count on hearing the releases of what the map holds: the
    /// touches the map holds lift, as [`TouchMapper::end`] says for `why`.
    pub fn ended(&mut self, window: W, why: MapEnd, frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if why == MapEnd::MouseLost {
            mapped.captured = false;
        }
        let touches = mapped.mapper.end(why);
        self.lifted(window, &touches, frame, &mut out);
        self.sync_views(&mut out);
        out
    }

    /// Whether the mouse view is on in `window`.
    pub fn view_on(&self, window: W) -> bool {
        self.windows
            .get(&window)
            .is_some_and(|mapped| mapped.mapper.view_on())
    }

    /// The mouse moved by (`dx`, `dy`) of its own counts while the window's pointer lock says
    /// the mouse view has its motion ([`crate::pointer_lock::PointerLock::view_motion`]): the
    /// view's touch drags by it.
    pub fn view_motion(
        &mut self,
        window: W,
        dx: f32,
        dy: f32,
        frame: FrameOf<'_, W>,
    ) -> Effects<W> {
        let mut out = Effects::default();
        let size = frame(window).map(|frame| frame.task_size);
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if let Some((width, height)) = size {
            mapped.mapper.set_size(width as f32, height as f32);
        }
        let touches = mapped.mapper.view_motion(dx, dy);
        if let Some(mapped) = self.windows.get(&window) {
            out.input.extend(pointer_events(
                mapped.task_id,
                task_size(frame, window),
                &touches,
            ));
        }
        out
    }

    /// The window's pointer lock took the mouse's motion from the mouse view for a while (an
    /// app of the window took pointer capture; [`crate::pointer_lock::LockStep::view_lost`]):
    /// the view's touch lifts, and it stays on.
    pub fn view_lost(&mut self, window: W, frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        let touches = mapped.mapper.view_paused();
        self.lifted(window, &touches, frame, &mut out);
        out
    }

    /// The mouse view turns on or off in the window, as its shortcut does, and the window says
    /// so for a moment. It turns on only while the map is on (a note says how to turn it on
    /// otherwise).
    pub fn toggle_view(&mut self, window: W, frame: FrameOf<'_, W>, now: Instant) -> Effects<W> {
        let mut out = Effects::default();
        let size = frame(window).map(|frame| frame.task_size);
        let style = self.style;
        let text = self.text;
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if let Some((width, height)) = size {
            mapped.mapper.set_size(width as f32, height as f32);
        }
        let on = !mapped.mapper.view_on();
        let touches = mapped.mapper.set_view(on);
        let note = if on && !mapped.mapper.view_on() {
            format!("{} ({})", text.off, MapShortcut::Toggle.keys_in(style))
        } else if on {
            text.view_on.to_string()
        } else {
            text.view_off.to_string()
        };
        mapped.note = Some((note, now + NOTE_TIME));
        self.lifted(window, &touches, frame, &mut out);
        out.redraw(window);
        self.sync_views(&mut out);
        out
    }

    fn has_view(&self, package: &str) -> bool {
        self.maps
            .get(package)
            .is_some_and(|map| map.view_control().is_some())
    }

    /// Whether the map holds a mouse button on `window`, whose release the window must hear.
    pub fn holds_mouse(&self, window: W) -> bool {
        self.windows
            .get(&window)
            .is_some_and(|mapped| mapped.mapper.holds_mouse())
    }

    /// When the window's next touch is due (a swipe's step, a repeat's tap).
    pub fn touch_due(&self, window: W) -> Option<Instant> {
        self.windows.get(&window)?.mapper.next_due()
    }

    /// When the window's note ends.
    pub fn note_until(&self, window: W) -> Option<Instant> {
        self.windows
            .get(&window)?
            .note
            .as_ref()
            .map(|(_, until)| *until)
    }

    /// When [`KeyMapWindows::tick`] is next due for the window: its next touch or the end of
    /// its note, whichever comes first.
    pub fn due(&self, window: W) -> Option<Instant> {
        match (self.touch_due(window), self.note_until(window)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Sends what is due at `now` on the window, and ends a note whose time is over.
    pub fn tick(&mut self, window: W, frame: FrameOf<'_, W>, now: Instant) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        let touches = mapped.mapper.tick(now);
        if mapped.note.as_ref().is_some_and(|(_, until)| now >= *until) {
            mapped.note = None;
            out.redraw(window);
        }
        self.lifted(window, &touches, frame, &mut out);
        out
    }

    fn has_controls(&self, package: &str) -> bool {
        self.maps
            .get(package)
            .is_some_and(|map| map.controls.iter().any(key_map::KeyControl::is_assigned))
    }

    /// A key of the window went down or up, with `held` modifiers: whether the map took it
    /// (and so it goes no further), and what the host does.
    pub fn key(
        &mut self,
        window: W,
        code: u32,
        down: bool,
        held: Modifiers,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> (bool, Effects<W>) {
        let (taken, mut out) = self.key_in(window, code, down, held, frame, now);
        self.sync_views(&mut out);
        (taken, out)
    }

    fn key_in(
        &mut self,
        window: W,
        code: u32,
        down: bool,
        held: Modifiers,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> (bool, Effects<W>) {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return (false, out);
        };
        if !down {
            if let Some(at) = mapped.swallow_up.iter().position(|known| *known == code) {
                mapped.swallow_up.remove(at);
                return (true, out);
            }
        }
        let package = mapped.package.clone();
        if down {
            let pressed = shortcut_in(self.style, code, held);
            let taken = match pressed {
                Some(MapShortcut::Edit) => true,
                Some(MapShortcut::Toggle | MapShortcut::Hints) => self.has_controls(&package),
                // Not while the editor is open: the mouse is the editor's then.
                Some(MapShortcut::View) => {
                    self.has_view(&package)
                        && self
                            .windows
                            .get(&window)
                            .is_some_and(|mapped| mapped.editor.is_none())
                }
                None => false,
            };
            if taken {
                if let Some(mapped) = self.windows.get_mut(&window) {
                    mapped.swallow_up.push(code);
                }
                match pressed {
                    Some(MapShortcut::Edit) => out = self.toggle_editor(window, true, frame, now),
                    Some(MapShortcut::Toggle) => out = self.toggle_on(window, frame, now),
                    Some(MapShortcut::View) => out = self.toggle_view(window, frame, now),
                    Some(MapShortcut::Hints) => {
                        self.hints = !self.hints;
                        for other in self.windows() {
                            out.redraw(other);
                        }
                    }
                    None => {}
                }
                return (true, out);
            }
        }
        let Some(mapped) = self.windows.get_mut(&window) else {
            return (false, out);
        };
        if let Some(editor) = mapped.editor.as_mut() {
            // Every key is the editor's while it is open, and none reaches the app.
            if down {
                match editor.key(code) {
                    EditorKey::Close => out = self.toggle_editor(window, true, frame, now),
                    EditorKey::Changed => out.redraw(window),
                    EditorKey::Nothing => {}
                }
            }
            return (true, out);
        }
        let size = frame(window).map(|frame| frame.task_size);
        if let Some((width, height)) = size {
            mapped.mapper.set_size(width as f32, height as f32);
        }
        match mapped.mapper.press(Trigger::Key(code), down, now) {
            Some(touches) => {
                self.lifted(window, &touches, frame, &mut out);
                (true, out)
            }
            None => (false, out),
        }
    }

    /// Keys `dsa key` presses in the window together, in the order given (`down`), or releases
    /// in the reverse order, as the keyboard's would there: the app's map takes a key it has
    /// a control for and touches for it, and the others go to the app as key events with the
    /// modifiers among them held. A shortcut of the map is never taken from them, and nothing
    /// here activates or focuses the window. While the editor is open over the window, every
    /// key is the editor's, so a press is refused ([`KeysOutcome::EditorOpen`]); a release
    /// still lifts what an earlier press did. A window this keeps no map for has none
    /// ([`KeysOutcome::NoWindow`]). The outcome says how the window took the keys, for the
    /// press's answer.
    pub fn press_keys(
        &mut self,
        window: W,
        key_codes: &[u32],
        down: bool,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> (KeysOutcome, Effects<W>) {
        let mut out = Effects::default();
        let time_ms = now.saturating_duration_since(self.epoch).as_millis() as u32;
        let size = frame(window).map(|frame| frame.task_size);
        let Some(mapped) = self.windows.get_mut(&window) else {
            return (KeysOutcome::NoWindow, out);
        };
        if let Some((width, height)) = size {
            mapped.mapper.set_size(width as f32, height as f32);
        }
        let mut touches = Vec::new();
        let mut pressed = PressedKeys::default();
        let to_app: Vec<u32> = if down {
            if mapped.editor.is_some() {
                out.log.push(format!(
                    "key map: refused the keys dsa key pressed in a window of {}: the key map \
                     editor is open over it",
                    mapped.package
                ));
                return (KeysOutcome::EditorOpen, out);
            }
            let mut to_app = Vec::new();
            for code in key_codes {
                if mapped.pressed.contains(code) {
                    continue;
                }
                match mapped.mapper.press(Trigger::Key(*code), true, now) {
                    Some(lifted) => {
                        touches.extend(lifted);
                        pressed.mapped += 1;
                    }
                    None => to_app.push(*code),
                }
            }
            mapped.pressed.extend(&to_app);
            to_app
        } else {
            let to_app: Vec<u32> = key_codes
                .iter()
                .copied()
                .filter(|code| mapped.pressed.contains(code))
                .collect();
            mapped.pressed.retain(|code| !to_app.contains(code));
            for code in key_codes.iter().rev() {
                if to_app.contains(code) {
                    continue;
                }
                if let Some(lifted) = mapped.mapper.press(Trigger::Key(*code), false, now) {
                    touches.extend(lifted);
                }
            }
            to_app
        };
        out.keys = chord_events(mapped.task_id, &to_app, down, time_ms);
        if down {
            pressed.key_events = to_app.len() as u32;
        }
        self.lifted(window, &touches, frame, &mut out);
        self.sync_views(&mut out);
        (KeysOutcome::Pressed(pressed), out)
    }

    /// A mouse button of the window went down or up (`button` is a bit of
    /// [`crate::input::buttons`]): whether the map took it, and what the host does. A mapped
    /// button takes the mouse while it is down, so its release comes back to the window even
    /// off it; the window lets go once the map holds no button and no other button is down.
    /// The left button works its control only while the mouse view is on and has the mouse
    /// (`mouse.view_has_mouse`); otherwise it is the app's, as a click or, while the app holds
    /// pointer capture, as the captured mouse's button ([`TouchMapper::mouse`]).
    pub fn mouse(
        &mut self,
        window: W,
        button: u32,
        down: bool,
        mouse: MouseState,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> (bool, Effects<W>) {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return (false, out);
        };
        if mapped.editor.is_some() {
            return (false, out);
        }
        if let Some(frame) = frame(window) {
            mapped
                .mapper
                .set_size(frame.task_size.0 as f32, frame.task_size.1 as f32);
        }
        let Some(touches) = mapped.mapper.mouse(button, down, mouse.view_has_mouse, now) else {
            return (false, out);
        };
        out.capture = if down && mapped.mapper.holds_mouse() && !mouse.has_capture {
            mapped.captured = true;
            Some((window, MouseCapture::Take))
        } else if !down && mapped.captured && !mapped.mapper.holds_mouse() && !mouse.buttons_held {
            mapped.captured = false;
            mouse.has_capture.then_some((window, MouseCapture::Release))
        } else {
            None
        };
        self.lifted(window, &touches, frame, &mut out);
        (true, out)
    }

    /// The map turns on or off for the window's app, and is kept so: every window of the app
    /// takes it, and the window says so for a moment.
    pub fn toggle_on(&mut self, window: W, frame: FrameOf<'_, W>, now: Instant) -> Effects<W> {
        let mut out = Effects::default();
        let Some(package) = self
            .windows
            .get(&window)
            .map(|mapped| mapped.package.clone())
        else {
            return out;
        };
        let mut map = self.map(&package);
        map.on = !map.on;
        let on = map.on;
        self.maps.insert(package.clone(), map.clone());
        out.save = Some(map);
        let note = if on { self.text.on } else { self.text.off }.to_string();
        for other in self.windows() {
            let Some(mapped) = self.windows.get_mut(&other) else {
                continue;
            };
            if mapped.package != package {
                continue;
            }
            let touches = mapped.mapper.set_on(on);
            if other == window {
                mapped.note = Some((note.clone(), now + NOTE_TIME));
            }
            self.lifted(other, &touches, frame, &mut out);
            out.redraw(other);
        }
        self.sync_views(&mut out);
        out
    }

    /// Opens the editor over the window, or closes it, keeping what it made when `keep`.
    pub fn toggle_editor(
        &mut self,
        window: W,
        keep: bool,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> Effects<W> {
        let mut out = Effects::default();
        let Some(package) = self
            .windows
            .get(&window)
            .map(|mapped| mapped.package.clone())
        else {
            return out;
        };
        let current = self.map(&package);
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        match mapped.editor.take() {
            Some(editor) => {
                if keep {
                    let (made, left_out) = editor.finished();
                    if left_out > 0 {
                        // A control with no key or mouse button would do nothing: it is not
                        // kept, and the note over the game says so.
                        out.log.push(format!(
                            "key map: left out {left_out} control(s) of {package} with no key or mouse button"
                        ));
                        if let Some(mapped) = self.windows.get_mut(&window) {
                            mapped.note = Some((self.text.not_kept.to_string(), now + NOTE_TIME));
                        }
                        out.timer(window);
                    }
                    if made != current {
                        // Saved as edited, on or off as it was: a map stays off until the user
                        // turns it on, so a map that is off says how, unless the note already
                        // says what was not kept.
                        match made.checked() {
                            Ok(map) => {
                                if !map.on && !map.controls.is_empty() && left_out == 0 {
                                    let note = format!(
                                        "{} ({})",
                                        self.text.off,
                                        MapShortcut::Toggle.keys_in(self.style)
                                    );
                                    if let Some(mapped) = self.windows.get_mut(&window) {
                                        mapped.note = Some((note, now + NOTE_TIME));
                                    }
                                    out.timer(window);
                                }
                                self.maps.insert(package.clone(), map.clone());
                                out.save = Some(map);
                            }
                            Err(why) => out
                                .log
                                .push(format!("key map: the edited map was not kept: {why}")),
                        }
                    }
                }
                let map = self.map(&package);
                for other in self.windows() {
                    let Some(mapped) = self.windows.get_mut(&other) else {
                        continue;
                    };
                    if mapped.package != package {
                        continue;
                    }
                    // Each window's touches lift at their own window's size.
                    let touches = mapped.mapper.set_map(map.clone());
                    self.lifted(other, &touches, frame, &mut out);
                    out.redraw(other);
                }
            }
            None => {
                let touches = mapped.mapper.end(MapEnd::EditorOpened);
                mapped.editor = Some(KeyMapEditor::new(current));
                self.lifted(window, &touches, frame, &mut out);
                out.redraw(window);
            }
        }
        self.sync_views(&mut out);
        out
    }

    /// What the overlay over the window shows at `now`, or `None` when nothing does.
    pub fn scene(&mut self, window: W, frame: FrameOf<'_, W>, now: Instant) -> Option<Scene> {
        let frame = frame(window);
        let hints = self.hints;
        let instructions = self.text.instructions.to_string();
        let mapped = self.windows.get_mut(&window)?;
        if mapped.note.as_ref().is_some_and(|(_, until)| now >= *until) {
            mapped.note = None;
        }
        let frame = frame?;
        let (left, top, width, height) = frame.in_client;
        let editing = mapped.editor.is_some();
        let mut marks = match &mapped.editor {
            Some(editor) => marks(&editor.map, (left, top), (width, height), editor.selected),
            None if hints && mapped.mapper.active() => {
                marks(mapped.mapper.map(), (left, top), (width, height), None)
            }
            None => Vec::new(),
        };
        // A mouse view is worked by its shortcut, written as this host writes it.
        for mark in &mut marks {
            if mark.kind == ControlKind::MouseView {
                mark.label = MapShortcut::View.keys_in(self.style).to_string();
            }
        }
        let note = mapped.note.as_ref().map(|(text, _)| text.clone());
        if !editing && marks.is_empty() && note.is_none() {
            return None;
        }
        Some(Scene {
            marks,
            editing,
            note,
            instructions: editing.then_some(instructions),
        })
    }

    /// The part of a control under `point` (client pixels) while the editor is open, for the
    /// pointer's shape.
    pub fn editor_part(
        &self,
        window: W,
        point: (f32, f32),
        frame: FrameOf<'_, W>,
    ) -> Option<EditorPart> {
        let frame = frame(window)?;
        let editor = self.windows.get(&window)?.editor.as_ref()?;
        let (at, size) = frame.in_frame(point);
        editor_hit(&editor.map, size, at).map(|(_, part)| part)
    }

    /// The editor's left button went down at `point` (client pixels): whether a drag began,
    /// which wants the pointer until the button comes up.
    pub fn editor_press(
        &mut self,
        window: W,
        point: (f32, f32),
        frame: FrameOf<'_, W>,
    ) -> (bool, Effects<W>) {
        let mut out = Effects::default();
        let Some(frame) = frame(window) else {
            return (false, out);
        };
        let Some(editor) = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
        else {
            return (false, out);
        };
        let (at, size) = frame.in_frame(point);
        editor.press(at, size);
        out.redraw(window);
        (editor.dragging(), out)
    }

    /// The editor's pointer moved to `point` (client pixels).
    pub fn editor_drag(
        &mut self,
        window: W,
        point: (f32, f32),
        frame: FrameOf<'_, W>,
    ) -> Effects<W> {
        let mut out = Effects::default();
        let Some(frame) = frame(window) else {
            return out;
        };
        let changed = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
            .is_some_and(|editor| {
                let (at, size) = frame.in_frame(point);
                editor.drag_to(at, size)
            });
        if changed {
            out.redraw(window);
        }
        out
    }

    /// The editor's left button came up.
    pub fn editor_release(&mut self, window: W) {
        if let Some(editor) = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
        {
            editor.release();
        }
    }

    /// A mouse button other than the left and right ones went down in the editor: the
    /// selected control takes it.
    pub fn editor_button(&mut self, window: W, button: u32) -> Effects<W> {
        let mut out = Effects::default();
        let assigned = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
            .is_some_and(|editor| editor.assign(Trigger::Mouse(button)));
        if assigned {
            out.redraw(window);
        }
        out
    }

    /// The editor's menu at `point` (client pixels), read before it opens: a host's menu may
    /// run its own loop.
    pub fn editor_menu(
        &self,
        window: W,
        point: (f32, f32),
        frame: FrameOf<'_, W>,
    ) -> Option<EditorMenu> {
        let frame = frame(window)?;
        let editor = self.windows.get(&window)?.editor.as_ref()?;
        let (at, size) = frame.in_frame(point);
        let hit = editor_hit(&editor.map, size, at).map(|(index, _)| index);
        let control = hit.and_then(|index| editor.map.controls.get(index));
        Some(EditorMenu {
            point,
            hit,
            entries: editor_menu_entries(&self.text, control),
        })
    }

    /// Does `command` chosen in `menu`.
    pub fn editor_command(
        &mut self,
        window: W,
        menu: &EditorMenu,
        command: EditorCommand,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> Effects<W> {
        match command {
            EditorCommand::SaveClose => return self.toggle_editor(window, true, frame, now),
            EditorCommand::Discard => return self.toggle_editor(window, false, frame, now),
            _ => {}
        }
        let mut out = Effects::default();
        let Some(task_frame) = frame(window) else {
            return out;
        };
        let Some(editor) = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
        else {
            return out;
        };
        let (at, size) = task_frame.in_frame(menu.point);
        match (command, menu.hit) {
            (EditorCommand::Delete, Some(index)) => editor.delete(index),
            (EditorCommand::RightButton, Some(index)) => {
                editor.selected = Some(index);
                editor.assign(Trigger::Mouse(2));
            }
            (EditorCommand::LeftButton, Some(index)) => {
                editor.selected = Some(index);
                editor.assign(Trigger::Mouse(key_map::LEFT_BUTTON));
            }
            (EditorCommand::Interval(ms), Some(index)) => editor.set_interval(index, ms),
            (EditorCommand::Sensitivity(hundredths), Some(index)) => {
                editor.set_sensitivity(index, hundredths)
            }
            (EditorCommand::Add(kind), _) => {
                editor.add(kind, at, size);
            }
            _ => {}
        }
        out.redraw(window);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_map::{KeyControl, KeyMap};
    use crate::keys::{keycode, KeysOutcome, PressedKeys};
    use crate::ui_language::UiLanguage;
    use crate::ui_text::key_map::key_map_text;

    const GAME: &str = "com.example.game";

    fn frame(_: u32) -> Option<TaskFrame> {
        Some(TaskFrame {
            task_size: (1000, 500),
            in_client: (0.0, 0.0, 1000.0, 500.0),
        })
    }

    fn space_tap(on: bool) -> KeyMap {
        let mut control = KeyControl::new(ControlKind::Tap, 0.5, 0.5);
        control.keys = vec![keycode::SPACE];
        KeyMap {
            package_name: GAME.into(),
            on,
            controls: vec![control],
        }
    }

    fn host() -> KeyMapWindows<u32> {
        KeyMapWindows::new(ShortcutStyle::Control, key_map_text(UiLanguage::English))
    }

    fn ctrl_shift() -> Modifiers {
        Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        }
    }

    #[test]
    fn fr44_a_tap_key_touches_its_point_down_and_up_and_never_reaches_the_app() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        let (taken, out) = windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        assert!(taken);
        // The press and the lift go together; the guest gives the lift a frame of its own.
        let actions: Vec<PointerAction> = out.input.iter().map(|event| event.action).collect();
        assert_eq!(actions, vec![PointerAction::Down, PointerAction::Up]);
        for event in &out.input {
            assert_eq!((event.x, event.y), (500.0, 250.0));
            assert_eq!(event.task_id, 7);
        }
        assert_eq!(windows.due(1), None, "nothing waits on a timer");
        let (taken, out) = windows.key(1, keycode::SPACE, false, Modifiers::default(), &frame, now);
        assert!(taken);
        assert!(out.input.is_empty());
    }

    #[test]
    fn fr44_the_map_is_off_by_default_and_the_shortcut_turns_it_on_and_keeps_it() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(false)], &frame);
        let now = Instant::now();
        let (taken, _) = windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        assert!(!taken, "a map that is off takes no key");
        let k = keycode::letter('k').unwrap();
        let (taken, out) = windows.key(1, k, true, ctrl_shift(), &frame, now);
        assert!(taken);
        assert!(out.save.as_ref().is_some_and(|map| map.on));
        assert!(windows.scene(1, &frame, now).and_then(|s| s.note).is_some());
        // The shortcut's release is the map's too.
        assert!(windows.key(1, k, false, ctrl_shift(), &frame, now).0);
        // The service's echo of the same map lifts nothing.
        let (_, out) = windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        assert_eq!(out.input.len(), 2);
        let echoed = windows.set_maps(&[space_tap(true)], &frame);
        assert!(echoed.input.is_empty());
    }

    #[test]
    fn fr44_every_event_that_ends_the_map_lifts_a_held_touch_once() {
        for why in [
            MapEnd::FocusLost,
            MapEnd::SystemLoop,
            MapEnd::EditorOpened,
            MapEnd::WindowClosed,
        ] {
            let mut windows = host();
            windows.window_opened(1, GAME, 7);
            let mut map = space_tap(true);
            map.controls[0].kind = ControlKind::Hold;
            windows.set_maps(&[map], &frame);
            let now = Instant::now();
            windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
            let out = match why {
                MapEnd::WindowClosed => windows.window_closed(1, &frame),
                MapEnd::EditorOpened => windows.toggle_editor(1, true, &frame, now),
                why => windows.ended(1, why, &frame),
            };
            let ups = out
                .input
                .iter()
                .filter(|event| event.action == PointerAction::Up)
                .count();
            assert_eq!(ups, 1, "{why:?}");
            let again = windows.ended(1, MapEnd::FocusLost, &frame);
            assert!(again.input.is_empty(), "{why:?}");
        }
    }

    #[test]
    fn fr44_a_mapped_mouse_button_lifts_when_the_window_loses_the_mouse() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let mut map = space_tap(true);
        map.controls[0].kind = ControlKind::Hold;
        map.controls[0].keys.clear();
        map.controls[0].mouse_button = 2;
        windows.set_maps(&[map], &frame);
        let now = Instant::now();
        let (taken, out) = windows.mouse(1, 2, true, MouseState::default(), &frame, now);
        assert!(taken);
        assert_eq!(out.capture, Some((1, MouseCapture::Take)));
        assert!(windows.holds_mouse(1));
        let out = windows.ended(1, MapEnd::MouseLost, &frame);
        assert_eq!(out.input[0].action, PointerAction::Up);
        assert!(!windows.holds_mouse(1));
    }

    #[test]
    fn fr44_text_fields_still_get_keys() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        windows.text_field(1, true, &frame);
        let (taken, _) = windows.key(
            1,
            keycode::SPACE,
            true,
            Modifiers::default(),
            &frame,
            Instant::now(),
        );
        assert!(!taken);
    }

    #[test]
    fn fr44_the_editor_opens_takes_every_key_and_saves_what_it_made_on_esc() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        let (taken, _) = windows.key(1, e, true, ctrl_shift(), &frame, now);
        assert!(taken && windows.editing(1));
        let menu = windows.editor_menu(1, (100.0, 100.0), &frame).unwrap();
        assert_eq!(menu.hit, None);
        assert!(menu.entries.iter().any(|entry| matches!(
            entry,
            EditorMenuEntry::Item {
                command: EditorCommand::Add(ControlKind::Joystick),
                ..
            }
        )));
        windows.editor_command(1, &menu, EditorCommand::Add(ControlKind::Tap), &frame, now);
        let (taken, _) = windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        assert!(taken, "the key is the editor's");
        let scene = windows.scene(1, &frame, now).unwrap();
        assert!(scene.editing && scene.instructions.is_some());
        assert_eq!(scene.marks.len(), 1);
        let (_, out) = windows.key(1, keycode::ESCAPE, true, Modifiers::default(), &frame, now);
        let saved = out.save.expect("the map is kept");
        assert_eq!(saved.controls[0].keys, vec![keycode::SPACE]);
        assert!(!saved.on, "a new map stays off until the user turns it on");
        assert!(!windows.editing(1));
    }

    #[test]
    fn fr44_the_editor_keeps_no_control_without_a_key_and_says_so() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        // A hold is added and closed over with no key given to it.
        let menu = windows.editor_menu(1, (100.0, 100.0), &frame).unwrap();
        windows.editor_command(1, &menu, EditorCommand::Add(ControlKind::Hold), &frame, now);
        assert_eq!(windows.scene(1, &frame, now).unwrap().marks.len(), 2);
        let (_, out) = windows.key(1, keycode::ESCAPE, true, Modifiers::default(), &frame, now);
        assert!(!windows.editing(1));
        // The map stays as it was: nothing to save, and the window keeps only the tap.
        assert_eq!(out.save, None);
        assert_eq!(windows.map(GAME).controls.len(), 1);
        assert!(out.log.iter().any(|line| line.contains("no key")));
        let text = key_map_text(UiLanguage::English);
        assert_eq!(
            windows.scene(1, &frame, now).and_then(|scene| scene.note),
            Some(text.not_kept.to_string())
        );
    }

    #[test]
    fn fr44_the_editor_menus_commands_keep_their_numbers() {
        for kind in ControlKind::ALL {
            let command = EditorCommand::Add(kind);
            assert_eq!(EditorCommand::from_id(command.id()), Some(command));
        }
        for ms in REPEAT_CHOICES {
            let command = EditorCommand::Interval(ms);
            assert_eq!(EditorCommand::from_id(command.id()), Some(command));
        }
        for command in [
            EditorCommand::Delete,
            EditorCommand::RightButton,
            EditorCommand::LeftButton,
            EditorCommand::SaveClose,
            EditorCommand::Discard,
        ] {
            assert_eq!(EditorCommand::from_id(command.id()), Some(command));
            assert_ne!(command.id(), 0);
        }
        assert_eq!(EditorCommand::from_id(0), None);
    }

    #[test]
    fn fr44_a_point_of_the_window_is_made_a_point_of_the_frame() {
        let frame = TaskFrame {
            task_size: (1000, 500),
            in_client: (100.0, 50.0, 1000.0, 500.0),
        };
        assert_eq!(
            frame.in_frame((600.0, 300.0)),
            ((500.0, 250.0), (1000.0, 500.0))
        );
    }

    fn view_map(on: bool) -> KeyMap {
        let mut map = space_tap(on);
        let mut view = KeyControl::new(ControlKind::MouseView, 0.5, 0.5);
        view.radius = 0.2;
        map.controls.push(view);
        map
    }

    fn m() -> u32 {
        keycode::letter('m').unwrap()
    }

    #[test]
    fn fr44_the_mouse_view_shortcut_turns_it_on_and_off_with_the_pointer_lock() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(true)], &frame);
        let now = Instant::now();
        let (taken, out) = windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert!(taken);
        assert_eq!(out.view_lock, vec![(1, true)]);
        assert!(windows.view_on(1));
        let text = key_map_text(UiLanguage::English);
        assert_eq!(
            windows.scene(1, &frame, now).and_then(|scene| scene.note),
            Some(text.view_on.to_string())
        );
        // Its release is the map's too.
        assert!(windows.key(1, m(), false, ctrl_shift(), &frame, now).0);
        // The mouse's motion drags a touch from the area's centre, in the task's pixels.
        let out = windows.view_motion(1, 10.0, 0.0, &frame);
        let actions: Vec<PointerAction> = out.input.iter().map(|event| event.action).collect();
        assert_eq!(actions, vec![PointerAction::Down, PointerAction::Move]);
        assert_eq!((out.input[1].x, out.input[1].y), (510.0, 250.0));
        assert_eq!(out.input[1].task_id, 7);
        // Pressed again, it turns off: the touch lifts and the pointer is let go.
        let (_, out) = windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert_eq!(out.view_lock, vec![(1, false)]);
        assert_eq!(out.input.len(), 1);
        assert_eq!(out.input[0].action, PointerAction::Up);
        assert!(windows.view_motion(1, 10.0, 0.0, &frame).input.is_empty());
        // A map with no mouse view leaves the shortcut to the app.
        let mut plain = host();
        plain.window_opened(1, GAME, 7);
        plain.set_maps(&[space_tap(true)], &frame);
        assert!(!plain.key(1, m(), true, ctrl_shift(), &frame, now).0);
    }

    #[test]
    fn fr44_the_mouse_view_stays_off_while_the_map_is_off() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(false)], &frame);
        let now = Instant::now();
        let (taken, out) = windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert!(taken);
        assert!(out.view_lock.is_empty());
        assert!(!windows.view_on(1));
        let note = windows.scene(1, &frame, now).and_then(|scene| scene.note);
        assert!(note.is_some_and(|note| note.contains("Ctrl+Shift+K")));
    }

    #[test]
    fn fr44_every_end_of_the_map_turns_the_mouse_view_off_and_lets_the_pointer_go() {
        for why in [
            MapEnd::FocusLost,
            MapEnd::SystemLoop,
            MapEnd::EditorOpened,
            MapEnd::Minimized,
        ] {
            let mut windows = host();
            windows.window_opened(1, GAME, 7);
            windows.set_maps(&[view_map(true)], &frame);
            let now = Instant::now();
            windows.key(1, m(), true, ctrl_shift(), &frame, now);
            windows.view_motion(1, 5.0, 5.0, &frame);
            let out = match why {
                MapEnd::EditorOpened => windows.toggle_editor(1, true, &frame, now),
                why => windows.ended(1, why, &frame),
            };
            assert_eq!(out.view_lock, vec![(1, false)], "{why:?}");
            let ups = out
                .input
                .iter()
                .filter(|event| event.action == PointerAction::Up)
                .count();
            assert_eq!(ups, 1, "{why:?}");
            assert!(!windows.view_on(1), "{why:?}");
        }
        // A text field taking the focus, and the map turned off, do the same.
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(true)], &frame);
        let now = Instant::now();
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert_eq!(
            windows.text_field(1, true, &frame).view_lock,
            vec![(1, false)]
        );
        windows.text_field(1, false, &frame);
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        let k = keycode::letter('k').unwrap();
        let (_, out) = windows.key(1, k, true, ctrl_shift(), &frame, now);
        assert_eq!(out.view_lock, vec![(1, false)]);
        // The mouse letting go of a mapped button leaves it on.
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(true)], &frame);
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        let out = windows.ended(1, MapEnd::MouseLost, &frame);
        assert!(out.view_lock.is_empty());
        assert!(windows.view_on(1));
    }

    /// The view map with its tap on the left button.
    fn left_view_map() -> KeyMap {
        let mut map = view_map(true);
        map.controls[0].keys.clear();
        map.controls[0].mouse_button = key_map::LEFT_BUTTON;
        map
    }

    fn locked_for_view() -> MouseState {
        MouseState {
            view_has_mouse: true,
            ..MouseState::default()
        }
    }

    #[test]
    fn fr44_the_left_button_triggers_its_control_only_while_the_mouse_view_is_on() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[left_view_map()], &frame);
        let now = Instant::now();
        // The mouse view is off: the left button goes to the app as its click.
        let (taken, out) = windows.mouse(1, 1, true, MouseState::default(), &frame, now);
        assert!(!taken);
        assert!(out.input.is_empty());
        assert!(
            !windows
                .mouse(1, 1, false, MouseState::default(), &frame, now)
                .0
        );
        // On, with the pointer locked for it: the left button taps the control's point, and
        // neither its press nor its release reaches the app.
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert!(windows.view_on(1));
        let (taken, out) = windows.mouse(1, 1, true, locked_for_view(), &frame, now);
        assert!(taken);
        let actions: Vec<PointerAction> = out.input.iter().map(|event| event.action).collect();
        assert_eq!(actions, vec![PointerAction::Down, PointerAction::Up]);
        assert_eq!((out.input[0].x, out.input[0].y), (500.0, 250.0));
        assert_eq!(out.input[0].task_id, 7);
        assert!(windows.mouse(1, 1, false, locked_for_view(), &frame, now).0);
        // While the app holds pointer capture the pointer is locked for the app, not the mouse
        // view: the captured left button is the app's.
        windows.view_lost(1, &frame);
        assert!(windows.view_on(1));
        assert!(
            !windows
                .mouse(1, 1, true, MouseState::default(), &frame, now)
                .0
        );
        assert!(
            !windows
                .mouse(1, 1, false, MouseState::default(), &frame, now)
                .0
        );
        // Turned off: the app's click again.
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert!(!windows.view_on(1));
        assert!(!windows.mouse(1, 1, true, locked_for_view(), &frame, now).0);
        assert!(!windows.mouse(1, 1, false, locked_for_view(), &frame, now).0);
    }

    #[test]
    fn fr44_the_left_buttons_hold_lifts_when_the_mouse_view_turns_off_and_its_release_is_kept() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let mut map = left_view_map();
        map.controls[0].kind = ControlKind::Hold;
        windows.set_maps(&[map], &frame);
        let now = Instant::now();
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        let (taken, out) = windows.mouse(1, 1, true, locked_for_view(), &frame, now);
        assert!(taken);
        assert_eq!(out.capture, Some((1, MouseCapture::Take)));
        assert!(windows.holds_mouse(1));
        // The shortcut turns the view off with the button still down: the hold lifts once.
        let (_, out) = windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert_eq!(out.view_lock, vec![(1, false)]);
        let ups = out
            .input
            .iter()
            .filter(|event| event.action == PointerAction::Up)
            .count();
        assert_eq!(ups, 1);
        // The release the app never saw pressed stays the map's, and lets the mouse go.
        let held = MouseState {
            has_capture: true,
            ..MouseState::default()
        };
        let (taken, out) = windows.mouse(1, 1, false, held, &frame, now);
        assert!(taken);
        assert!(out.input.is_empty());
        assert_eq!(out.capture, Some((1, MouseCapture::Release)));
    }

    #[test]
    fn fr44_the_editor_gives_a_control_the_left_button_and_says_it_needs_the_mouse_view() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(true)], &frame);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        // The tap sits at the view's centre, over it: its menu.
        let menu = windows.editor_menu(1, (500.0, 250.0), &frame).unwrap();
        let text = key_map_text(UiLanguage::English);
        assert!(menu.entries.iter().any(|entry| matches!(
            entry,
            EditorMenuEntry::Item {
                command: EditorCommand::LeftButton,
                label,
                checked: false,
                ..
            } if label == text.left_button
        )));
        assert!(text.left_button.contains("mouse view"));
        windows.editor_command(1, &menu, EditorCommand::LeftButton, &frame, now);
        let scene = windows.scene(1, &frame, now).unwrap();
        assert_eq!(scene.marks[0].label, "LMB");
        let (_, out) = windows.key(1, keycode::ESCAPE, true, Modifiers::default(), &frame, now);
        let saved = out.save.expect("the map is kept");
        assert_eq!(saved.controls[0].mouse_button, key_map::LEFT_BUTTON);
        assert!(saved.controls[0].keys.is_empty());
    }

    #[test]
    fn fr44_an_apps_capture_lifts_the_mouse_views_touch_and_leaves_it_on() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(true)], &frame);
        let now = Instant::now();
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        windows.view_motion(1, 5.0, 0.0, &frame);
        let out = windows.view_lost(1, &frame);
        assert_eq!(out.input.len(), 1);
        assert_eq!(out.input[0].action, PointerAction::Up);
        assert!(out.view_lock.is_empty());
        assert!(windows.view_on(1));
        // Back from the app, the next motion presses at the centre again.
        let out = windows.view_motion(1, 5.0, 0.0, &frame);
        assert_eq!(out.input[0].action, PointerAction::Down);
        assert_eq!((out.input[0].x, out.input[0].y), (500.0, 250.0));
    }

    #[test]
    fn fr44_the_editor_adds_a_mouse_view_and_sets_its_sensitivity() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        let menu = windows.editor_menu(1, (500.0, 250.0), &frame).unwrap();
        let text = key_map_text(UiLanguage::English);
        assert!(menu.entries.iter().any(|entry| matches!(
            entry,
            EditorMenuEntry::Item {
                command: EditorCommand::Add(ControlKind::MouseView),
                label,
                ..
            } if label == text.mouse_view
        )));
        windows.editor_command(
            1,
            &menu,
            EditorCommand::Add(ControlKind::MouseView),
            &frame,
            now,
        );
        // Its menu offers the sensitivities, the one it has checked, and no mouse button.
        let menu = windows.editor_menu(1, (500.0, 250.0), &frame).unwrap();
        assert_eq!(menu.hit, Some(0));
        let choices: Vec<(u32, bool)> = menu
            .entries
            .iter()
            .filter_map(|entry| match entry {
                EditorMenuEntry::Item {
                    command: EditorCommand::Sensitivity(hundredths),
                    checked,
                    ..
                } => Some((*hundredths, *checked)),
                _ => None,
            })
            .collect();
        assert_eq!(choices.len(), SENSITIVITY_CHOICES.len());
        assert!(choices.contains(&(100, true)));
        assert!(!menu.entries.iter().any(|entry| matches!(
            entry,
            EditorMenuEntry::Item {
                command: EditorCommand::RightButton,
                ..
            }
        )));
        assert!(menu.entries.iter().any(|entry| matches!(
            entry,
            EditorMenuEntry::Item { label, .. } if label == "Sensitivity \u{d7}2"
        )));
        windows.editor_command(1, &menu, EditorCommand::Sensitivity(200), &frame, now);
        let scene = windows.scene(1, &frame, now).unwrap();
        assert_eq!(scene.marks[0].label, "Ctrl+Shift+M");
        assert_eq!(scene.marks[0].radius, 0.3 * 500.0);
        // Esc keeps it, with no key.
        let (_, out) = windows.key(1, keycode::ESCAPE, true, Modifiers::default(), &frame, now);
        let saved = out.save.expect("the mouse view is kept");
        assert_eq!(saved.controls[0].kind, ControlKind::MouseView);
        assert_eq!(saved.controls[0].sensitivity, 2.0);
        // The sensitivity commands keep their numbers.
        for hundredths in SENSITIVITY_CHOICES {
            let command = EditorCommand::Sensitivity(hundredths);
            assert_eq!(EditorCommand::from_id(command.id()), Some(command));
        }
    }

    fn joystick_map(on: bool) -> KeyMap {
        let mut joystick = KeyControl::new(ControlKind::Joystick, 0.25, 0.5);
        joystick.keys = key_map::WASD.to_vec();
        KeyMap {
            package_name: GAME.into(),
            on,
            controls: vec![joystick],
        }
    }

    fn w() -> u32 {
        keycode::letter('w').unwrap()
    }

    #[test]
    fn fr44_dsa_key_goes_through_the_key_map_without_moving_focus() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[joystick_map(true)], &frame);
        let now = Instant::now();
        // `dsa key <app> W --hold 500`: the joystick's finger lands and moves up...
        let (outcome, out) = windows.press_keys(1, &[w()], true, &frame, now);
        // The answer says the map took it.
        assert_eq!(
            outcome,
            KeysOutcome::Pressed(PressedKeys {
                mapped: 1,
                key_events: 0
            })
        );
        let actions: Vec<PointerAction> = out.input.iter().map(|event| event.action).collect();
        assert_eq!(actions, vec![PointerAction::Down, PointerAction::Move]);
        let pointer = out.input[0].pointer_id;
        assert!(pointer >= key_map::FIRST_POINTER_ID, "a key map pointer");
        assert!(out.input.iter().all(|event| event.pointer_id == pointer
            && event.task_id == 7
            && event.tool == PointerTool::Touch));
        assert!(out.input[1].y < out.input[0].y, "W moves the finger up");
        assert!(out.keys.is_empty(), "the map took W");
        // ...and nothing asks the window to take the focus or the mouse.
        assert_eq!(out.capture, None);
        assert!(out.view_lock.is_empty() && out.save.is_none());
        // Held until the release comes, 500 ms later: nothing waits on the window's timer.
        assert_eq!(windows.due(1), None);
        let (_, out) =
            windows.press_keys(1, &[w()], false, &frame, now + Duration::from_millis(500));
        let actions: Vec<PointerAction> = out.input.iter().map(|event| event.action).collect();
        assert_eq!(actions, vec![PointerAction::Up]);
        assert_eq!(out.input[0].pointer_id, pointer);
        assert_eq!(out.capture, None);
        assert!(out.keys.is_empty());
    }

    #[test]
    fn fr44_dsa_key_without_a_map_is_a_key_event() {
        use crate::keys::KeyAction;
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[joystick_map(false)], &frame);
        let now = Instant::now();
        let (outcome, down) = windows.press_keys(1, &[w()], true, &frame, now);
        assert_eq!(
            outcome,
            KeysOutcome::Pressed(PressedKeys {
                mapped: 0,
                key_events: 1
            })
        );
        assert!(down.input.is_empty(), "no touch while the map is off");
        let (_, up) =
            windows.press_keys(1, &[w()], false, &frame, now + Duration::from_millis(500));
        let keys: Vec<(u32, KeyAction, i32)> = down
            .keys
            .iter()
            .chain(&up.keys)
            .map(|event| (event.key_code, event.action, event.task_id))
            .collect();
        assert_eq!(
            keys,
            vec![(w(), KeyAction::Down, 7), (w(), KeyAction::Up, 7)]
        );
        assert_eq!(
            up.keys[0]
                .event_time_ms
                .wrapping_sub(down.keys[0].event_time_ms),
            500,
            "held as long as asked"
        );
    }

    #[test]
    fn fr44_dsa_key_never_works_a_shortcut_and_holds_its_modifiers() {
        use crate::keys::{meta, KeyAction};
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[joystick_map(false)], &frame);
        let now = Instant::now();
        let k = keycode::letter('k').unwrap();
        let chord = [keycode::CTRL_LEFT, keycode::SHIFT_LEFT, k];
        let (_, out) = windows.press_keys(1, &chord, true, &frame, now);
        // Ctrl+Shift+K reaches the app; the map stays off.
        assert!(out.save.is_none());
        assert!(
            windows.scene(1, &frame, now).is_none(),
            "no note over the game"
        );
        let last = out.keys.last().unwrap();
        assert_eq!((last.key_code, last.action), (k, KeyAction::Down));
        assert_eq!(
            last.meta_state,
            meta::CTRL_ON | meta::CTRL_LEFT_ON | meta::SHIFT_ON | meta::SHIFT_LEFT_ON
        );
        let (_, out) = windows.press_keys(1, &chord, false, &frame, now);
        let order: Vec<u32> = out.keys.iter().map(|event| event.key_code).collect();
        assert_eq!(order, vec![k, keycode::SHIFT_LEFT, keycode::CTRL_LEFT]);
        assert_eq!(out.keys.last().unwrap().meta_state, 0);
    }

    #[test]
    fn fr44_dsa_key_is_refused_while_the_key_map_editor_is_open() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[joystick_map(true)], &frame);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        // The editor takes every key: the press is refused, and nothing reaches the app.
        let (outcome, out) = windows.press_keys(1, &[w()], true, &frame, now);
        assert_eq!(outcome, KeysOutcome::EditorOpen);
        assert!(out.keys.is_empty() && out.input.is_empty());
        assert!(windows.editing(1), "the editor stays open");
        // A window the map does not know shows no task.
        let (outcome, _) = windows.press_keys(2, &[w()], true, &frame, now);
        assert_eq!(outcome, KeysOutcome::NoWindow);
    }

    #[test]
    fn fr44_a_window_of_another_app_keeps_its_own_map() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.window_opened(2, "com.example.other", 8);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        assert!(
            windows
                .key(1, keycode::SPACE, true, Modifiers::default(), &frame, now)
                .0
        );
        assert!(
            !windows
                .key(2, keycode::SPACE, true, Modifiers::default(), &frame, now)
                .0
        );
    }
}
