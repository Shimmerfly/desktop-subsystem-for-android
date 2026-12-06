//! Pointer input: what the mouse, a finger or a pen does in a task's window, as the guest
//! task receives it.
//!
//! A platform's window turns its own messages into [`WindowInput`], in the window's client
//! pixels, and hands them to the window's [`PointerMapper`]. The mapper keeps the mouse's
//! state (which buttons are down, whether it hovers), converts every position to the task's
//! pixels on the guest display, and returns the [`PointerEvent`]s to send, with whether the
//! window must hold on to the mouse while a button is down. Nothing here names a window
//! system, so the rules run in tests and in whichever process owns the window.

use dsa_protocol::control;
use dsa_protocol::host_api::types as wire;

use crate::compositor::window_sizing::{to_task_position, to_window_position, Scale};

/// The buttons held down, as bits of [`PointerEvent::buttons`]. The values are the guest's
/// own, so they pass through unchanged.
pub mod buttons {
    pub const PRIMARY: u32 = 1;
    pub const SECONDARY: u32 = 2;
    pub const TERTIARY: u32 = 4;
    pub const BACK: u32 = 8;
    pub const FORWARD: u32 = 16;
    /// A pen's first barrel button.
    pub const STYLUS_PRIMARY: u32 = 32;
    /// A pen's second barrel button.
    pub const STYLUS_SECONDARY: u32 = 64;
}

/// What a pointer did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerAction {
    /// The pointer touched down, or a mouse's first button went down.
    Down,
    /// The pointer moved while down, or a mouse's buttons changed while one stays down.
    Move,
    /// The pointer lifted, or a mouse's last button went up.
    Up,
    /// The gesture ended without completing; the guest drops it.
    Cancel,
    /// The wheel turned.
    Scroll,
    /// The pointer moved over the window without touching it.
    HoverMove,
    /// The pointer left the window, or a pen went out of range.
    HoverExit,
}

/// What kind of pointer it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerTool {
    Mouse,
    Touch,
    Pen,
    /// A pen's eraser end.
    Eraser,
}

/// One pointer event for a guest task.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerEvent {
    pub task_id: i32,
    pub action: PointerAction,
    pub tool: PointerTool,
    /// Tells the fingers of one touch apart; the same from down to up.
    pub pointer_id: u32,
    /// The position relative to the task's top left corner, in guest display pixels.
    pub x: f32,
    pub y: f32,
    /// The buttons held down after this event ([`buttons`]).
    pub buttons: u32,
    /// From 0 to 1.
    pub pressure: f32,
    /// For [`PointerAction::Scroll`]: notches; positive scrolls right.
    pub scroll_x: f32,
    /// For [`PointerAction::Scroll`]: notches; positive scrolls up.
    pub scroll_y: f32,
    /// A pen's tilt in degrees from upright, from -90 to 90: positive leans its top to the
    /// right. 0 for a pointer that does not measure it.
    pub tilt_x: f32,
    /// As `tilt_x`; positive leans its top toward the bottom of the screen (the user).
    pub tilt_y: f32,
}

impl PointerEvent {
    /// An event with no buttons, no pressure and no scroll.
    pub fn new(
        task_id: i32,
        action: PointerAction,
        tool: PointerTool,
        (x, y): (f32, f32),
    ) -> PointerEvent {
        PointerEvent {
            task_id,
            action,
            tool,
            pointer_id: 0,
            x,
            y,
            buttons: 0,
            pressure: 0.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            tilt_x: 0.0,
            tilt_y: 0.0,
        }
    }

    /// The event as the control channel carries it to the guest.
    pub fn to_control(&self) -> control::PointerEvent {
        control::PointerEvent {
            task_id: self.task_id,
            action: match self.action {
                PointerAction::Down => control::PointerAction::Down,
                PointerAction::Move => control::PointerAction::Move,
                PointerAction::Up => control::PointerAction::Up,
                PointerAction::Cancel => control::PointerAction::Cancel,
                PointerAction::Scroll => control::PointerAction::Scroll,
                PointerAction::HoverMove => control::PointerAction::HoverMove,
                PointerAction::HoverExit => control::PointerAction::HoverExit,
            } as i32,
            tool: match self.tool {
                PointerTool::Mouse => control::PointerTool::Mouse,
                PointerTool::Touch => control::PointerTool::Touch,
                PointerTool::Pen => control::PointerTool::Pen,
                PointerTool::Eraser => control::PointerTool::Eraser,
            } as i32,
            pointer_id: self.pointer_id,
            x: self.x,
            y: self.y,
            buttons: self.buttons,
            pressure: self.pressure,
            scroll_x: self.scroll_x,
            scroll_y: self.scroll_y,
            tilt_x: self.tilt_x,
            tilt_y: self.tilt_y,
        }
    }

    /// The event as the local API carries it to the service.
    pub fn to_wire(&self) -> wire::PointerEvent {
        wire::PointerEvent {
            task_id: self.task_id,
            action: match self.action {
                PointerAction::Down => wire::PointerAction::Down,
                PointerAction::Move => wire::PointerAction::Move,
                PointerAction::Up => wire::PointerAction::Up,
                PointerAction::Cancel => wire::PointerAction::Cancel,
                PointerAction::Scroll => wire::PointerAction::Scroll,
                PointerAction::HoverMove => wire::PointerAction::HoverMove,
                PointerAction::HoverExit => wire::PointerAction::HoverExit,
            } as i32,
            tool: match self.tool {
                PointerTool::Mouse => wire::PointerTool::Mouse,
                PointerTool::Touch => wire::PointerTool::Touch,
                PointerTool::Pen => wire::PointerTool::Pen,
                PointerTool::Eraser => wire::PointerTool::Eraser,
            } as i32,
            pointer_id: self.pointer_id,
            x: self.x,
            y: self.y,
            buttons: self.buttons,
            pressure: self.pressure,
            scroll_x: self.scroll_x,
            scroll_y: self.scroll_y,
            tilt_x: self.tilt_x,
            tilt_y: self.tilt_y,
        }
    }

    /// The event the local API carried, or a reason it makes no sense: an action or tool
    /// this side does not know, or a position that is not a number.
    pub fn from_wire(event: &wire::PointerEvent) -> Result<PointerEvent, String> {
        let action = match wire::PointerAction::try_from(event.action) {
            Ok(wire::PointerAction::Down) => PointerAction::Down,
            Ok(wire::PointerAction::Move) => PointerAction::Move,
            Ok(wire::PointerAction::Up) => PointerAction::Up,
            Ok(wire::PointerAction::Cancel) => PointerAction::Cancel,
            Ok(wire::PointerAction::Scroll) => PointerAction::Scroll,
            Ok(wire::PointerAction::HoverMove) => PointerAction::HoverMove,
            Ok(wire::PointerAction::HoverExit) => PointerAction::HoverExit,
            Ok(wire::PointerAction::Unspecified) | Err(_) => {
                return Err(format!("unknown pointer action {}", event.action))
            }
        };
        let tool = match wire::PointerTool::try_from(event.tool) {
            Ok(wire::PointerTool::Mouse) => PointerTool::Mouse,
            Ok(wire::PointerTool::Touch) => PointerTool::Touch,
            Ok(wire::PointerTool::Pen) => PointerTool::Pen,
            Ok(wire::PointerTool::Eraser) => PointerTool::Eraser,
            Ok(wire::PointerTool::Unspecified) | Err(_) => {
                return Err(format!("unknown pointer tool {}", event.tool))
            }
        };
        let numbers = [
            event.x,
            event.y,
            event.pressure,
            event.scroll_x,
            event.scroll_y,
            event.tilt_x,
            event.tilt_y,
        ];
        if numbers.iter().any(|number| !number.is_finite()) {
            return Err("a pointer position, pressure, scroll or tilt is not a number".into());
        }
        Ok(PointerEvent {
            task_id: event.task_id,
            action,
            tool,
            pointer_id: event.pointer_id,
            x: event.x,
            y: event.y,
            buttons: event.buttons,
            pressure: event.pressure.clamp(0.0, 1.0),
            scroll_x: event.scroll_x,
            scroll_y: event.scroll_y,
            tilt_x: event.tilt_x.clamp(-90.0, 90.0),
            tilt_y: event.tilt_y.clamp(-90.0, 90.0),
        })
    }
}

/// The mouse of a task window while the task holds pointer capture: the mouse's own motion
/// since the previous one, without the host's pointer acceleration, the buttons held after it,
/// and the wheel's turn. Android hands it to the view that holds capture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CapturedPointer {
    pub task_id: i32,
    /// In the mouse's own counts: positive `dx` to the right, positive `dy` toward the user.
    pub dx: f32,
    pub dy: f32,
    /// The buttons held down after this event ([`buttons`]).
    pub buttons: u32,
    /// Notches, as [`PointerEvent::scroll_x`]: positive scrolls right.
    pub scroll_x: f32,
    /// Notches, as [`PointerEvent::scroll_y`]: positive scrolls up.
    pub scroll_y: f32,
}

/// What a task window sends Android about pointer capture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CaptureInput {
    /// The mouse, while the task holds capture and the window holds the pointer for it.
    Pointer(CapturedPointer),
    /// The window let the task's capture go (it lost the focus, was minimized or closed), so
    /// Android ends it and the app is told.
    Release { task_id: i32 },
}

impl CaptureInput {
    /// The task the event is for.
    pub fn task_id(&self) -> i32 {
        match self {
            CaptureInput::Pointer(pointer) => pointer.task_id,
            CaptureInput::Release { task_id } => *task_id,
        }
    }

    /// The event as the control channel carries it to the guest.
    pub fn to_control(&self) -> control::envelope::Body {
        match self {
            CaptureInput::Pointer(pointer) => {
                control::envelope::Body::CapturedPointer(control::CapturedPointer {
                    task_id: pointer.task_id,
                    dx: pointer.dx,
                    dy: pointer.dy,
                    buttons: pointer.buttons,
                    scroll_x: pointer.scroll_x,
                    scroll_y: pointer.scroll_y,
                })
            }
            CaptureInput::Release { task_id } => {
                control::envelope::Body::PointerCapture(control::PointerCapture {
                    task_id: *task_id,
                    captured: false,
                })
            }
        }
    }

    /// The event as the local API carries it to the service.
    pub fn to_wire(&self) -> wire::envelope::Body {
        match self {
            CaptureInput::Pointer(pointer) => {
                wire::envelope::Body::CapturedPointer(wire::CapturedPointer {
                    task_id: pointer.task_id,
                    dx: pointer.dx,
                    dy: pointer.dy,
                    buttons: pointer.buttons,
                    scroll_x: pointer.scroll_x,
                    scroll_y: pointer.scroll_y,
                })
            }
            CaptureInput::Release { task_id } => {
                wire::envelope::Body::PointerCapture(wire::PointerCapture {
                    task_id: *task_id,
                    captured: false,
                })
            }
        }
    }

    /// The captured mouse the local API carried, or a reason it makes no sense: a motion or a
    /// wheel that is not a number.
    pub fn from_wire_pointer(pointer: &wire::CapturedPointer) -> Result<CaptureInput, String> {
        let numbers = [pointer.dx, pointer.dy, pointer.scroll_x, pointer.scroll_y];
        if numbers.iter().any(|number| !number.is_finite()) {
            return Err("a captured motion or wheel is not a number".into());
        }
        Ok(CaptureInput::Pointer(CapturedPointer {
            task_id: pointer.task_id,
            dx: pointer.dx,
            dy: pointer.dy,
            buttons: pointer.buttons,
            scroll_x: pointer.scroll_x,
            scroll_y: pointer.scroll_y,
        }))
    }

    /// The release the local API carried, or a reason it makes no sense: a window takes a
    /// capture only from Android, so it never asks for one.
    pub fn from_wire_capture(capture: &wire::PointerCapture) -> Result<CaptureInput, String> {
        if capture.captured {
            return Err(format!(
                "a window asked for pointer capture of task {}, which only the app in it takes",
                capture.task_id
            ));
        }
        Ok(CaptureInput::Release {
            task_id: capture.task_id,
        })
    }

    /// The same event for task `task_id` ([`InputEvent::for_task`]).
    fn for_task(self, task_id: i32) -> CaptureInput {
        match self {
            CaptureInput::Pointer(pointer) => {
                CaptureInput::Pointer(CapturedPointer { task_id, ..pointer })
            }
            CaptureInput::Release { .. } => CaptureInput::Release { task_id },
        }
    }
}

/// One event of a task window's input, of any kind, in the order the window saw them.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    Pointer(PointerEvent),
    Key(crate::keys::KeyEvent),
    /// Text the window's input method composed or committed, or a key typed.
    Ime(crate::ime::ImeEvent),
    /// The mouse of a task that holds pointer capture, or the end of the capture.
    Capture(CaptureInput),
}

impl InputEvent {
    /// The task the event is for.
    pub fn task_id(&self) -> i32 {
        match self {
            InputEvent::Pointer(event) => event.task_id,
            InputEvent::Key(event) => event.task_id,
            InputEvent::Ime(event) => event.task_id(),
            InputEvent::Capture(event) => event.task_id(),
        }
    }

    /// The same event for task `task_id`: a window that a task took over after a GPU reset
    /// knows only the task it opened for.
    pub fn for_task(self, task_id: i32) -> InputEvent {
        use crate::ime::ImeEvent;
        match self {
            InputEvent::Pointer(event) => InputEvent::Pointer(PointerEvent { task_id, ..event }),
            InputEvent::Key(event) => InputEvent::Key(crate::keys::KeyEvent { task_id, ..event }),
            InputEvent::Capture(event) => InputEvent::Capture(event.for_task(task_id)),
            InputEvent::Ime(event) => InputEvent::Ime(match event {
                ImeEvent::Composition { text, cursor, .. } => ImeEvent::Composition {
                    task_id,
                    text,
                    cursor,
                },
                ImeEvent::Commit { text, .. } => ImeEvent::Commit { task_id, text },
                ImeEvent::DeleteSurrounding { before, after, .. } => ImeEvent::DeleteSurrounding {
                    task_id,
                    before,
                    after,
                },
                ImeEvent::SetSelection { start, end, .. } => ImeEvent::SetSelection {
                    task_id,
                    start,
                    end,
                },
                ImeEvent::SetComposingRegion { start, end, .. } => ImeEvent::SetComposingRegion {
                    task_id,
                    start,
                    end,
                },
            }),
        }
    }
}

impl From<crate::ime::ImeEvent> for InputEvent {
    fn from(event: crate::ime::ImeEvent) -> InputEvent {
        InputEvent::Ime(event)
    }
}

impl From<PointerEvent> for InputEvent {
    fn from(event: PointerEvent) -> InputEvent {
        InputEvent::Pointer(event)
    }
}

impl From<CaptureInput> for InputEvent {
    fn from(event: CaptureInput) -> InputEvent {
        InputEvent::Capture(event)
    }
}

impl From<crate::keys::KeyEvent> for InputEvent {
    fn from(event: crate::keys::KeyEvent) -> InputEvent {
        InputEvent::Key(event)
    }
}

/// The sizes a window's input is converted between: its client area, in the window
/// system's pixels, and the task it shows, in guest display pixels, with the scale the window
/// shows the task's frames at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowGeometry {
    pub client: (u32, u32),
    pub task: (u32, u32),
    /// Window pixels per task pixels (`.0` per `.1`), as the window shows the task's frames:
    /// `(1, 1)` for a task drawn at its window's density, and the window's density over the
    /// task's for a task that keeps its density on a monitor of another scale.
    pub scale: Scale,
}

impl WindowGeometry {
    /// A window that shows its task's frames 1:1.
    pub fn one_to_one(client: (u32, u32), task: (u32, u32)) -> WindowGeometry {
        WindowGeometry {
            client,
            task,
            scale: (1, 1),
        }
    }

    /// Converts a point in the client area to the task's guest pixels.
    ///
    /// The window shows the task's frames from its client area's top left corner at
    /// [`Self::scale`], so a point is the task pixel shown under it: its position over the
    /// scale. At 1:1 that is the same pixel. A task that keeps 130 dpi on a monitor at 125%
    /// (164 dpi) is shown at 164 window pixels per 130 task pixels, and a click 1640 pixels
    /// into the window is 1300 pixels into the task. The task's size can lead the frame for a
    /// moment (the guest has taken a new size and not drawn it yet), so a point inside the
    /// client area is kept inside the task, and a click on the window's edge never reaches
    /// the task beside it on the guest display. A point outside (the mouse dragged out of the
    /// window while a button is down) keeps going, as it would on a phone's screen edge.
    pub fn to_guest(&self, (x, y): (f64, f64)) -> (f32, f32) {
        let axis = |position: f64, client: u32, task: u32| -> f32 {
            let landed = to_task_position(position, self.scale);
            if client == 0 || task == 0 {
                return landed as f32;
            }
            if (0.0..f64::from(client)).contains(&position) {
                landed.clamp(0.0, f64::from(task - 1)) as f32
            } else {
                landed as f32
            }
        };
        (
            axis(x, self.client.0, self.task.0),
            axis(y, self.client.1, self.task.1),
        )
    }

    /// The task pixel shown at `point` of the client area (window pixels from its top left),
    /// in task pixels from the task's top left, unrounded and not kept inside the task: what
    /// a hit test of the task's own layout asks about.
    pub fn to_task_point(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (
            to_task_position(x, self.scale),
            to_task_position(y, self.scale),
        )
    }

    /// Where the window shows the task's `point` (task pixels from its top left): window
    /// pixels from the client area's top left, unrounded. The inverse of
    /// [`Self::to_task_point`].
    pub fn to_window_point(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (
            to_window_position(x, self.scale),
            to_window_position(y, self.scale),
        )
    }

    /// Where the window shows the task's rectangle `rect` (task pixels), in window pixels
    /// from the client area's top left: left, top, right and bottom, unrounded.
    pub fn to_window_bounds(&self, rect: crate::tasks::Bounds) -> (f64, f64, f64, f64) {
        let (left, top) = self.to_window_point((f64::from(rect.left), f64::from(rect.top)));
        let (right, bottom) = self.to_window_point((f64::from(rect.right), f64::from(rect.bottom)));
        (left, top, right, bottom)
    }
}

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl MouseButton {
    /// The button's bit in [`PointerEvent::buttons`]. The right button is the secondary
    /// button, which the guest treats as a context click rather than a long press.
    pub fn bit(self) -> u32 {
        match self {
            MouseButton::Left => buttons::PRIMARY,
            MouseButton::Right => buttons::SECONDARY,
            MouseButton::Middle => buttons::TERTIARY,
            MouseButton::Back => buttons::BACK,
            MouseButton::Forward => buttons::FORWARD,
        }
    }
}

/// Where a finger or a pen is in its contact with the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContactPhase {
    /// It touched the screen.
    Down,
    /// It moved while touching.
    Move,
    /// It lifted.
    Up,
    /// The window system took the contact away (a gesture of its own, say).
    Cancel,
    /// A pen moved in range without touching.
    Hover,
    /// A pen went out of range, or left the window.
    HoverExit,
}

/// What happened in a window, in its client pixels, before any of it means anything to
/// the guest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowInput {
    /// The mouse moved to `position`.
    MouseMove { position: (f64, f64) },
    /// A mouse button went down or up at `position`.
    MouseButton {
        button: MouseButton,
        down: bool,
        position: (f64, f64),
    },
    /// The wheel turned with the mouse at `position`, by `notches` (horizontal, vertical;
    /// positive is right and away from the user).
    Wheel {
        position: (f64, f64),
        notches: (f32, f32),
    },
    /// The mouse left the window.
    MouseLeave,
    /// The window lost hold of the mouse while it had it (another window took it, or the
    /// user switched away).
    CaptureLost,
    /// A finger or a pen.
    Contact {
        tool: PointerTool,
        pointer_id: u32,
        phase: ContactPhase,
        position: (f64, f64),
        /// From 0 to 1; `None` when the device does not measure it.
        pressure: Option<f32>,
        /// A pen's barrel buttons ([`buttons::STYLUS_PRIMARY`], [`buttons::STYLUS_SECONDARY`]).
        buttons: u32,
        /// A pen's tilt in degrees from upright, (toward the right, toward the user), as
        /// [`PointerEvent::tilt_x`] and [`PointerEvent::tilt_y`]; (0, 0) when not measured.
        tilt: (f32, f32),
    },
}

/// Whether the window must take or give up hold of the mouse, so that a drag that leaves
/// the window still reaches the task and ends there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capture {
    Take,
    Release,
}

/// What a [`WindowInput`] comes to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mapped {
    /// The events to send to the guest, in order.
    pub events: Vec<PointerEvent>,
    pub capture: Option<Capture>,
}

/// `value`, or 0 when it is not a number.
fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// One window's pointer state.
#[derive(Debug, Clone)]
pub struct PointerMapper {
    task_id: i32,
    /// The mouse buttons down now.
    buttons: u32,
    /// Whether the mouse is hovering over the window with no button down.
    hovering: bool,
    /// Where the mouse last was, in guest pixels.
    last: (f32, f32),
}

impl PointerMapper {
    pub fn new(task_id: i32) -> PointerMapper {
        PointerMapper {
            task_id,
            buttons: 0,
            hovering: false,
            last: (0.0, 0.0),
        }
    }

    /// The mouse buttons down now.
    pub fn buttons(&self) -> u32 {
        self.buttons
    }

    /// The window stops sending the mouse as a pointer (it holds the pointer for a pointer
    /// capture): a press it left down is called off, as when the window loses the mouse, and a
    /// hover ends where it last was, as when the mouse leaves. Afterwards nothing is down or
    /// hovering.
    pub fn end_mouse(&mut self) -> Vec<PointerEvent> {
        let mut events = Vec::new();
        if self.buttons != 0 {
            let mut cancel = self.mouse(PointerAction::Cancel, self.last);
            self.buttons = 0;
            cancel.buttons = 0;
            events.push(cancel);
        }
        if self.hovering {
            self.hovering = false;
            events.push(self.mouse(PointerAction::HoverExit, self.last));
        }
        events
    }

    fn mouse(&self, action: PointerAction, position: (f32, f32)) -> PointerEvent {
        let mut event = PointerEvent::new(self.task_id, action, PointerTool::Mouse, position);
        event.buttons = self.buttons;
        event.pressure = if self.buttons != 0 { 1.0 } else { 0.0 };
        event
    }

    /// Turns one thing that happened in the window into what the guest receives.
    pub fn handle(&mut self, input: WindowInput, geometry: WindowGeometry) -> Mapped {
        let mut mapped = Mapped::default();
        match input {
            WindowInput::MouseMove { position } => {
                let position = geometry.to_guest(position);
                self.last = position;
                if self.buttons != 0 {
                    mapped
                        .events
                        .push(self.mouse(PointerAction::Move, position));
                } else {
                    self.hovering = true;
                    mapped
                        .events
                        .push(self.mouse(PointerAction::HoverMove, position));
                }
            }
            WindowInput::MouseButton {
                button,
                down,
                position,
            } => {
                let position = geometry.to_guest(position);
                self.last = position;
                let bit = button.bit();
                let before = self.buttons;
                if down {
                    if before & bit != 0 {
                        return mapped;
                    }
                    if before == 0 && self.hovering {
                        // The guest's pointer stops hovering before it presses.
                        self.hovering = false;
                        mapped
                            .events
                            .push(self.mouse(PointerAction::HoverExit, position));
                    }
                    self.buttons |= bit;
                    if before == 0 {
                        mapped
                            .events
                            .push(self.mouse(PointerAction::Down, position));
                        mapped.capture = Some(Capture::Take);
                    } else {
                        mapped
                            .events
                            .push(self.mouse(PointerAction::Move, position));
                    }
                } else {
                    if before & bit == 0 {
                        return mapped;
                    }
                    self.buttons &= !bit;
                    if self.buttons == 0 {
                        let mut up = self.mouse(PointerAction::Up, position);
                        // The pressure of the press that ends, as the guest expects of an up.
                        up.pressure = 1.0;
                        mapped.events.push(up);
                        mapped.capture = Some(Capture::Release);
                    } else {
                        mapped
                            .events
                            .push(self.mouse(PointerAction::Move, position));
                    }
                }
            }
            WindowInput::Wheel { position, notches } => {
                let position = geometry.to_guest(position);
                self.last = position;
                let mut event = self.mouse(PointerAction::Scroll, position);
                event.scroll_x = notches.0;
                event.scroll_y = notches.1;
                mapped.events.push(event);
            }
            WindowInput::MouseLeave => {
                if self.buttons == 0 && self.hovering {
                    self.hovering = false;
                    mapped
                        .events
                        .push(self.mouse(PointerAction::HoverExit, self.last));
                }
            }
            WindowInput::CaptureLost => {
                if self.buttons != 0 {
                    // Neither a click nor a drop: the guest is told the gesture is off.
                    let mut cancel = self.mouse(PointerAction::Cancel, self.last);
                    self.buttons = 0;
                    cancel.buttons = 0;
                    mapped.events.push(cancel);
                }
            }
            WindowInput::Contact {
                tool,
                pointer_id,
                phase,
                position,
                pressure,
                buttons,
                tilt,
            } => {
                let action = match phase {
                    ContactPhase::Down => PointerAction::Down,
                    ContactPhase::Move => PointerAction::Move,
                    ContactPhase::Up => PointerAction::Up,
                    ContactPhase::Cancel => PointerAction::Cancel,
                    ContactPhase::Hover => PointerAction::HoverMove,
                    ContactPhase::HoverExit => PointerAction::HoverExit,
                };
                let touching = matches!(phase, ContactPhase::Down | ContactPhase::Move);
                let mut event =
                    PointerEvent::new(self.task_id, action, tool, geometry.to_guest(position));
                event.pointer_id = pointer_id;
                event.buttons = buttons;
                event.tilt_x = finite_or_zero(tilt.0).clamp(-90.0, 90.0);
                event.tilt_y = finite_or_zero(tilt.1).clamp(-90.0, 90.0);
                event.pressure = match (pressure, phase) {
                    (Some(pressure), _) => pressure.clamp(0.0, 1.0),
                    (None, ContactPhase::Up) => 1.0,
                    (None, _) if touching => 1.0,
                    (None, _) => 0.0,
                };
                mapped.events.push(event);
            }
        }
        mapped
    }
}

/// The pointers one stream of input (one window program's connection) has down or hovering,
/// as its events said, so that when the stream ends Android can be told to drop them.
///
/// A window program that ends or loses its connection mid-gesture never sends the lift, and
/// its task may go on in Android: a finger, a mapped key's touch or a mouse press it left
/// down would stay down there, and a hover would stay. [`StreamPointers::ended`] gives the
/// events that end them: a cancel for each pointer down, a hover exit for each hover.
#[derive(Debug, Clone, Default)]
pub struct StreamPointers {
    /// The last event of each pointer down, by task, kind and pointer ID.
    down: Vec<PointerEvent>,
    /// The last hover of each mouse or pen, by task and kind.
    hovering: Vec<PointerEvent>,
    /// The tasks the stream sent a captured mouse for and has not let go of since: their
    /// window held the pointer for an app's pointer capture.
    captured: Vec<i32>,
}

/// The kinds of pointer that are one device each in the guest: a pen and its eraser are one.
fn device_of(tool: PointerTool) -> u8 {
    match tool {
        PointerTool::Mouse => 0,
        PointerTool::Touch => 1,
        PointerTool::Pen | PointerTool::Eraser => 2,
    }
}

impl StreamPointers {
    /// Whether `a` and `b` are the same pointer of the same task.
    fn same(a: &PointerEvent, b: &PointerEvent) -> bool {
        a.task_id == b.task_id
            && device_of(a.tool) == device_of(b.tool)
            && a.pointer_id == b.pointer_id
    }

    /// Notes `event`, which the stream sent on to Android.
    pub fn saw(&mut self, event: &PointerEvent) {
        match event.action {
            PointerAction::Down | PointerAction::Move => {
                // A press ends the hover of its device, wherever it hovered.
                self.hovering
                    .retain(|hover| device_of(hover.tool) != device_of(event.tool));
                match self.down.iter_mut().find(|known| Self::same(known, event)) {
                    Some(known) => *known = *event,
                    // A move of a pointer the stream never put down is Android's to drop.
                    None if event.action == PointerAction::Down => self.down.push(*event),
                    None => {}
                }
            }
            PointerAction::Up | PointerAction::Cancel => {
                self.down.retain(|known| !Self::same(known, event));
            }
            PointerAction::HoverMove => {
                self.hovering.retain(|hover| {
                    !(hover.task_id == event.task_id
                        && device_of(hover.tool) == device_of(event.tool))
                });
                self.hovering.push(*event);
            }
            PointerAction::HoverExit => {
                self.hovering.retain(|hover| {
                    !(hover.task_id == event.task_id
                        && device_of(hover.tool) == device_of(event.tool))
                });
            }
            PointerAction::Scroll => {}
        }
    }

    /// Notes `event`, which the stream sent on to Android.
    pub fn saw_capture(&mut self, event: &CaptureInput) {
        match event {
            CaptureInput::Pointer(pointer) => {
                if !self.captured.contains(&pointer.task_id) {
                    self.captured.push(pointer.task_id);
                }
            }
            CaptureInput::Release { task_id } => self.captured.retain(|task| task != task_id),
        }
    }

    /// The stream ended: the releases of every pointer capture its window held the pointer
    /// for, each once, so the app is told and a window that comes back starts without one.
    /// Afterwards it holds none.
    pub fn ended_captures(&mut self) -> Vec<CaptureInput> {
        self.captured
            .drain(..)
            .map(|task_id| CaptureInput::Release { task_id })
            .collect()
    }

    /// The stream ended: the events that drop what it left, each once. Afterwards it holds
    /// nothing.
    pub fn ended(&mut self) -> Vec<PointerEvent> {
        let cancels = self.down.drain(..).map(|event| PointerEvent {
            action: PointerAction::Cancel,
            buttons: 0,
            pressure: 0.0,
            ..event
        });
        let exits = self.hovering.drain(..).map(|event| PointerEvent {
            action: PointerAction::HoverExit,
            buttons: 0,
            pressure: 0.0,
            ..event
        });
        cancels.chain(exits).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(task_id: i32, action: PointerAction, tool: PointerTool, pointer_id: u32) -> PointerEvent {
        PointerEvent {
            pointer_id,
            ..PointerEvent::new(task_id, action, tool, (10.0, 20.0))
        }
    }

    #[test]
    fn fr44_a_stream_that_ends_drops_every_pointer_it_left_down_once() {
        let mut pointers = StreamPointers::default();
        let mapped = 0x4b4d_0000;
        // Three of the key map's touches and a finger down, the mouse pressed in another task.
        for id in [mapped, mapped + 2, mapped + 1, 3] {
            pointers.saw(&at(7, PointerAction::Down, PointerTool::Touch, id));
        }
        pointers.saw(&at(7, PointerAction::Move, PointerTool::Touch, mapped + 1));
        pointers.saw(&at(8, PointerAction::HoverMove, PointerTool::Mouse, 0));
        pointers.saw(&at(8, PointerAction::Down, PointerTool::Mouse, 0));
        // The finger lifted on its own; the mapped touch at +2 lifted too.
        pointers.saw(&at(7, PointerAction::Up, PointerTool::Touch, 3));
        pointers.saw(&at(7, PointerAction::Up, PointerTool::Touch, mapped + 2));
        let ended = pointers.ended();
        let mut cancelled: Vec<(i32, PointerTool, u32)> = ended
            .iter()
            .map(|event| {
                assert_eq!(event.action, PointerAction::Cancel);
                (event.task_id, event.tool, event.pointer_id)
            })
            .collect();
        cancelled.sort_by_key(|(task, _, id)| (*task, *id));
        assert_eq!(
            cancelled,
            vec![
                (7, PointerTool::Touch, mapped),
                (7, PointerTool::Touch, mapped + 1),
                (8, PointerTool::Mouse, 0),
            ]
        );
        // Each once: ending again drops nothing more.
        assert!(pointers.ended().is_empty());
    }

    #[test]
    fn fr44_a_stream_that_ends_ends_its_hovers_and_leaves_nothing_it_completed() {
        let mut pointers = StreamPointers::default();
        pointers.saw(&at(4, PointerAction::HoverMove, PointerTool::Pen, 0));
        pointers.saw(&at(5, PointerAction::HoverMove, PointerTool::Mouse, 0));
        pointers.saw(&at(5, PointerAction::HoverExit, PointerTool::Mouse, 0));
        pointers.saw(&at(6, PointerAction::Down, PointerTool::Touch, 1));
        pointers.saw(&at(6, PointerAction::Cancel, PointerTool::Touch, 1));
        // A move of a pointer that never went down here is not one to drop.
        pointers.saw(&at(6, PointerAction::Move, PointerTool::Touch, 2));
        let ended = pointers.ended();
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].action, PointerAction::HoverExit);
        assert_eq!((ended[0].task_id, ended[0].tool), (4, PointerTool::Pen));
    }

    #[test]
    fn nfr5_input_in_a_window_a_task_took_over_after_a_gpu_reset_reaches_that_task() {
        use crate::ime::ImeEvent;
        let commit = InputEvent::Ime(ImeEvent::Commit {
            task_id: 7,
            text: "안녕".into(),
        });
        assert_eq!(commit.task_id(), 7);
        assert_eq!(
            commit.for_task(9),
            InputEvent::Ime(ImeEvent::Commit {
                task_id: 9,
                text: "안녕".into(),
            })
        );
        let selection = InputEvent::Ime(ImeEvent::SetSelection {
            task_id: 7,
            start: 1,
            end: 3,
        });
        assert_eq!(selection.for_task(9).task_id(), 9);
    }

    #[test]
    fn fr5_a_point_lands_on_the_same_pixel_of_the_task() {
        // The guest reports a task smaller than the window for a moment.
        let grown = WindowGeometry::one_to_one((1300, 900), (900, 700));
        for point in [(0.0, 0.0), (87.0, 54.0), (450.0, 350.0), (899.0, 699.0)] {
            assert_eq!(grown.to_guest(point), (point.0 as f32, point.1 as f32));
        }
        // Past the task's edge but inside the window: the task's nearest edge.
        assert_eq!(grown.to_guest((1200.0, 100.0)), (899.0, 100.0));
        assert_eq!(grown.to_guest((1299.0, 899.0)), (899.0, 699.0));
        // A task larger than the window for a moment: points still land 1:1.
        let shrunk = WindowGeometry::one_to_one((600, 500), (900, 700));
        assert_eq!(shrunk.to_guest((599.0, 499.0)), (599.0, 499.0));
        assert_eq!(shrunk.to_guest((300.0, 20.0)), (300.0, 20.0));
    }

    #[test]
    fn fr5_a_point_is_relative_to_the_task_window() {
        let geometry = WindowGeometry::one_to_one((400, 300), (400, 300));
        assert_eq!(geometry.to_guest((10.0, 20.0)), (10.0, 20.0));
        assert_eq!(geometry.to_guest((399.0, 299.0)), (399.0, 299.0));
    }

    /// The Settings window the offset was reported on: placed at 900 by 1100 window pixels on
    /// a 2880 by 1800 monitor at 200%. Windows draws the side and bottom borders outside the
    /// client area, and the window's messages carry client coordinates, so those borders never
    /// reach the mapping. The title bar is inside the client area, over the app, and its band
    /// is answered by the window's hit test before any point reaches the mapping. The task is the client area's size,
    /// one guest pixel per window pixel, in sizes that are not whole dp at 320 dpi.
    fn settings_at_200_percent() -> WindowGeometry {
        WindowGeometry::one_to_one((869, 1031), (869, 1031))
    }

    #[test]
    fn fr22_under_the_title_bar_the_app_gets_the_points_below_the_band_unmoved() {
        use crate::compositor::caption::{CaptionHit, CaptionLayout};
        // The Settings window at 200%, now with its client area reaching the window's top
        // edge: the task is the whole client area, title bar band included, and the band (62
        // pixels, a standard caption at 192 dpi) belongs to Windows.
        let geometry = settings_at_200_percent();
        let layout = CaptionLayout::new(geometry.client.0, 62, 192, 16);
        let (width, height) = geometry.client;
        for y in 0..height {
            for x in 0..width {
                let hit = layout.hit(x as i32, y as i32);
                if y < 62 {
                    assert_ne!(hit, CaptionHit::Client, "({x}, {y}) is in the band");
                    continue;
                }
                assert_eq!(hit, CaptionHit::Client, "({x}, {y}) is below the band");
                let landed = geometry.to_guest((f64::from(x), f64::from(y)));
                assert_eq!(landed, (x as f32, y as f32), "client pixel ({x}, {y})");
            }
        }
        // The bottom corners reach the app exactly; the top ones are the window's.
        for corner in [(0, height - 1), (width - 1, height - 1)] {
            let landed = geometry.to_guest((f64::from(corner.0), f64::from(corner.1)));
            assert_eq!(landed, (corner.0 as f32, corner.1 as f32));
        }
        assert_ne!(layout.hit(0, 0), CaptionHit::Client);
        assert_ne!(layout.hit(width as i32 - 1, 0), CaptionHit::Client);
    }

    #[test]
    fn fr5_at_200_percent_every_client_pixel_lands_on_the_same_task_pixel() {
        let geometry = settings_at_200_percent();
        for y in 0..geometry.client.1 {
            for x in 0..geometry.client.0 {
                let landed = geometry.to_guest((f64::from(x), f64::from(y)));
                assert_eq!(
                    landed,
                    (x as f32, y as f32),
                    "client pixel ({x}, {y}) of a window shown 1:1 landed elsewhere"
                );
            }
        }
    }

    #[test]
    fn fr5_at_200_percent_a_hover_and_a_click_on_the_back_button_land_on_the_same_point() {
        // The back arrow of Settings' toolbar, in client pixels.
        let arrow = (87.0, 54.0);
        let mut mapper = PointerMapper::new(7);
        let geometry = settings_at_200_percent();
        let hover = mapper.handle(WindowInput::MouseMove { position: arrow }, geometry);
        let press = mapper.handle(button(MouseButton::Left, true, arrow), geometry);
        let hovered = hover.events[0];
        assert_eq!(hovered.action, PointerAction::HoverMove);
        let down = press
            .events
            .iter()
            .find(|event| event.action == PointerAction::Down)
            .expect("a press is a down");
        assert_eq!((hovered.x, hovered.y), (87.0, 54.0));
        assert_eq!((down.x, down.y), (hovered.x, hovered.y));
    }

    #[test]
    fn fr5_a_drag_out_of_the_window_keeps_its_position() {
        let geometry = WindowGeometry::one_to_one((800, 600), (400, 300));
        assert_eq!(geometry.to_guest((-20.0, 700.0)), (-20.0, 700.0));
    }

    /// The Play Store window the offset was reported on: its task (2286 by 1376) keeps the
    /// density of the main monitor at 100% and is shown on a monitor at 125% (window DPI 120),
    /// so the window shows each task pixel at the monitor's density over the task's.
    fn play_store_at_125_percent() -> WindowGeometry {
        use crate::compositor::window_sizing::{density_for_dpi, scale_between, to_window_size};
        let scale = scale_between(density_for_dpi(120), density_for_dpi(96));
        let task = (2286, 1376);
        WindowGeometry {
            client: to_window_size(task, scale),
            task,
            scale,
        }
    }

    #[test]
    fn fr4_a_click_on_a_window_at_another_scale_lands_on_the_task_pixel_shown_under_it() {
        let geometry = play_store_at_125_percent();
        // 131 dpi per unit of scale, rounded to an even density: 164 at 125%, 130 at 100%.
        assert_eq!(geometry.scale, (82, 65));
        assert_eq!(geometry.client, (2884, 1736));
        // A click 1640 window pixels across is 1300 task pixels across, not 1640: the window
        // shows the task's pixel 1300 there.
        assert_eq!(geometry.to_guest((1640.0, 820.0)), (1300.0, 650.0));
        assert_eq!(geometry.to_guest((0.0, 0.0)), (0.0, 0.0));
        let (width, height) = geometry.client;
        for y in (0..height).step_by(7) {
            for x in (0..width).step_by(7) {
                let (gx, gy) = geometry.to_guest((f64::from(x), f64::from(y)));
                // Shown back at the window's scale, the task pixel is where the click was.
                let shown = |guest: f32| f64::from(guest) * 82.0 / 65.0;
                assert!(
                    (shown(gx) - f64::from(x)).abs() < 1.0
                        && (shown(gy) - f64::from(y)).abs() < 1.0,
                    "client pixel ({x}, {y}) landed on task pixel ({gx}, {gy})"
                );
            }
        }
        // The far corner is the task's far corner, inside the task.
        let corner = geometry.to_guest((f64::from(width - 1), f64::from(height - 1)));
        assert!(corner.0 <= 2285.0 && corner.0 > 2284.0, "{corner:?}");
        assert!(corner.1 <= 1375.0 && corner.1 > 1374.0, "{corner:?}");
    }

    #[test]
    fn fr4_at_another_scale_a_hover_and_a_click_land_on_the_same_task_pixel() {
        let geometry = play_store_at_125_percent();
        let at = (2000.0, 1000.0);
        let mut mapper = PointerMapper::new(5);
        let hover = mapper.handle(WindowInput::MouseMove { position: at }, geometry);
        let press = mapper.handle(button(MouseButton::Left, true, at), geometry);
        let release = mapper.handle(button(MouseButton::Left, false, at), geometry);
        let expected = (2000.0 * 65.0 / 82.0, 1000.0 * 65.0 / 82.0);
        for event in hover
            .events
            .iter()
            .chain(&press.events)
            .chain(&release.events)
        {
            assert!(
                (f64::from(event.x) - expected.0).abs() < 0.01
                    && (f64::from(event.y) - expected.1).abs() < 0.01,
                "{:?} at ({}, {}), expected {expected:?}",
                event.action,
                event.x,
                event.y
            );
        }
    }

    #[test]
    fn fr22_at_another_scale_the_point_below_the_title_bar_is_below_the_status_bar_inset() {
        use crate::compositor::caption::{CaptionHit, CaptionLayout};
        use crate::compositor::window_sizing::to_task_length;
        // The title bar is drawn in window pixels, 40 high at 120 dpi; the task's status bar
        // inset is the same band in task pixels, as the window tells the guest.
        let geometry = play_store_at_125_percent();
        let band = 40;
        let inset = to_task_length(band, geometry.scale);
        let layout = CaptionLayout::new(geometry.client.0, band, 120, 8);
        let x = geometry.client.0 / 2;
        assert_ne!(layout.hit(x as i32, band as i32 - 1), CaptionHit::Client);
        assert_eq!(layout.hit(x as i32, band as i32), CaptionHit::Client);
        // The first window row below the band reaches the app's first row below its inset,
        // where its toolbar is drawn, not a row a band's height further down.
        let (_, y) = geometry.to_guest((f64::from(x), f64::from(band)));
        assert!(
            (f64::from(y) - f64::from(inset)).abs() <= 1.0,
            "the row below the band landed on task row {y}, the inset ends at {inset}"
        );
        // The bottom row of the window is the bottom row of the task.
        let (_, bottom) = geometry.to_guest((f64::from(x), f64::from(geometry.client.1 - 1)));
        assert!(bottom > 1374.0 && bottom <= 1375.0, "{bottom}");
    }

    #[test]
    fn fr4_a_window_whose_frame_has_another_size_maps_at_its_scale_and_keeps_inside_the_task() {
        let scaled = play_store_at_125_percent();
        // The guest took a smaller size and has not drawn it yet: the window still shows the
        // old frame at its full size. A point is still the task pixel under it at the scale,
        // kept inside the new task.
        let smaller = WindowGeometry {
            task: (1600, 1000),
            ..scaled
        };
        assert_eq!(smaller.to_guest((820.0, 410.0)), (650.0, 325.0));
        assert_eq!(smaller.to_guest((2800.0, 1700.0)), (1599.0, 999.0));
        // The guest took a larger size first: points inside the window still land at the
        // scale, never 1:1.
        let larger = WindowGeometry {
            task: (3000, 2000),
            ..scaled
        };
        assert_eq!(larger.to_guest((1640.0, 820.0)), (1300.0, 650.0));
        // A drag that leaves the window keeps going at the same scale.
        assert_eq!(scaled.to_guest((-82.0, 2050.0)), (-65.0, 1625.0));
    }

    /// A window larger than the task it shows for a moment: points land 1:1.
    fn geometry() -> WindowGeometry {
        WindowGeometry::one_to_one((800, 600), (400, 300))
    }

    fn button(button: MouseButton, down: bool, at: (f64, f64)) -> WindowInput {
        WindowInput::MouseButton {
            button,
            down,
            position: at,
        }
    }

    fn actions(mapped: &Mapped) -> Vec<(PointerAction, u32)> {
        mapped
            .events
            .iter()
            .map(|event| (event.action, event.buttons))
            .collect()
    }

    #[test]
    fn fr5_a_left_click_is_a_down_and_an_up_with_the_mouse_held_between() {
        let mut mapper = PointerMapper::new(7);
        let down = mapper.handle(button(MouseButton::Left, true, (100.0, 50.0)), geometry());
        assert_eq!(
            actions(&down),
            vec![(PointerAction::Down, buttons::PRIMARY)]
        );
        assert_eq!(down.capture, Some(Capture::Take));
        let event = down.events[0];
        assert_eq!((event.task_id, event.tool), (7, PointerTool::Mouse));
        assert_eq!((event.x, event.y), (100.0, 50.0));
        assert_eq!(event.pressure, 1.0);

        let drag = mapper.handle(
            WindowInput::MouseMove {
                position: (120.0, 60.0),
            },
            geometry(),
        );
        assert_eq!(
            actions(&drag),
            vec![(PointerAction::Move, buttons::PRIMARY)]
        );
        assert_eq!(drag.capture, None);

        let up = mapper.handle(button(MouseButton::Left, false, (120.0, 60.0)), geometry());
        assert_eq!(actions(&up), vec![(PointerAction::Up, 0)]);
        assert_eq!(up.capture, Some(Capture::Release));
    }

    #[test]
    fn fr5_a_right_click_is_a_secondary_click_not_a_long_press() {
        let mut mapper = PointerMapper::new(7);
        let down = mapper.handle(button(MouseButton::Right, true, (10.0, 10.0)), geometry());
        assert_eq!(
            actions(&down),
            vec![(PointerAction::Down, buttons::SECONDARY)]
        );
        let up = mapper.handle(button(MouseButton::Right, false, (10.0, 10.0)), geometry());
        assert_eq!(actions(&up), vec![(PointerAction::Up, 0)]);
    }

    #[test]
    fn fr5_a_second_button_changes_the_buttons_without_a_second_down() {
        let mut mapper = PointerMapper::new(7);
        mapper.handle(button(MouseButton::Left, true, (10.0, 10.0)), geometry());
        let second = mapper.handle(button(MouseButton::Right, true, (10.0, 10.0)), geometry());
        assert_eq!(
            actions(&second),
            vec![(PointerAction::Move, buttons::PRIMARY | buttons::SECONDARY)]
        );
        assert_eq!(second.capture, None);
        let first_up = mapper.handle(button(MouseButton::Left, false, (10.0, 10.0)), geometry());
        assert_eq!(
            actions(&first_up),
            vec![(PointerAction::Move, buttons::SECONDARY)]
        );
        assert_eq!(first_up.capture, None);
        let last_up = mapper.handle(button(MouseButton::Right, false, (10.0, 10.0)), geometry());
        assert_eq!(actions(&last_up), vec![(PointerAction::Up, 0)]);
        assert_eq!(last_up.capture, Some(Capture::Release));
    }

    #[test]
    fn fr5_a_button_the_window_never_saw_go_down_is_ignored() {
        let mut mapper = PointerMapper::new(7);
        assert!(mapper
            .handle(button(MouseButton::Left, false, (10.0, 10.0)), geometry())
            .events
            .is_empty());
        mapper.handle(button(MouseButton::Left, true, (10.0, 10.0)), geometry());
        assert!(mapper
            .handle(button(MouseButton::Left, true, (10.0, 10.0)), geometry())
            .events
            .is_empty());
    }

    #[test]
    fn fr5_the_mouse_hovers_until_it_presses_and_after_it_leaves_it_exits() {
        let mut mapper = PointerMapper::new(7);
        let hover = mapper.handle(
            WindowInput::MouseMove {
                position: (40.0, 40.0),
            },
            geometry(),
        );
        assert_eq!(actions(&hover), vec![(PointerAction::HoverMove, 0)]);
        assert_eq!(hover.events[0].pressure, 0.0);
        let down = mapper.handle(button(MouseButton::Left, true, (40.0, 40.0)), geometry());
        assert_eq!(
            actions(&down),
            vec![
                (PointerAction::HoverExit, 0),
                (PointerAction::Down, buttons::PRIMARY)
            ]
        );
        mapper.handle(button(MouseButton::Left, false, (40.0, 40.0)), geometry());
        mapper.handle(
            WindowInput::MouseMove {
                position: (60.0, 40.0),
            },
            geometry(),
        );
        let leave = mapper.handle(WindowInput::MouseLeave, geometry());
        assert_eq!(actions(&leave), vec![(PointerAction::HoverExit, 0)]);
        assert_eq!((leave.events[0].x, leave.events[0].y), (60.0, 40.0));
        assert!(mapper
            .handle(WindowInput::MouseLeave, geometry())
            .events
            .is_empty());
    }

    #[test]
    fn fr5_the_wheel_scrolls_where_the_mouse_is() {
        let mut mapper = PointerMapper::new(7);
        let scroll = mapper.handle(
            WindowInput::Wheel {
                position: (200.0, 100.0),
                notches: (0.0, -2.0),
            },
            geometry(),
        );
        assert_eq!(actions(&scroll), vec![(PointerAction::Scroll, 0)]);
        let event = scroll.events[0];
        assert_eq!((event.x, event.y), (200.0, 100.0));
        assert_eq!((event.scroll_x, event.scroll_y), (0.0, -2.0));
    }

    #[test]
    fn fr5_parts_of_a_notch_reach_the_guest_as_they_came_never_gathered() {
        // A high resolution wheel or a precise touchpad turns less than a notch at a time;
        // each turn goes to the guest at once, as the part of a notch it is.
        let mut mapper = PointerMapper::new(7);
        let mut sent = Vec::new();
        for notches in [(0.0, 0.5), (0.0, 0.25), (0.125, 0.0), (0.0, -0.5)] {
            let mapped = mapper.handle(
                WindowInput::Wheel {
                    position: (200.0, 100.0),
                    notches,
                },
                geometry(),
            );
            assert_eq!(actions(&mapped), vec![(PointerAction::Scroll, 0)]);
            let control = mapped.events[0].to_control();
            sent.push((control.scroll_x, control.scroll_y));
        }
        assert_eq!(
            sent,
            vec![(0.0, 0.5), (0.0, 0.25), (0.125, 0.0), (0.0, -0.5)]
        );
    }

    #[test]
    fn fr5_losing_the_mouse_mid_drag_cancels_the_gesture() {
        let mut mapper = PointerMapper::new(7);
        mapper.handle(button(MouseButton::Left, true, (10.0, 10.0)), geometry());
        let lost = mapper.handle(WindowInput::CaptureLost, geometry());
        assert_eq!(actions(&lost), vec![(PointerAction::Cancel, 0)]);
        assert_eq!(mapper.buttons(), 0);
        // Releasing the mouse after its own up ends nothing more.
        assert!(mapper
            .handle(WindowInput::CaptureLost, geometry())
            .events
            .is_empty());
        assert!(mapper
            .handle(button(MouseButton::Left, false, (10.0, 10.0)), geometry())
            .events
            .is_empty());
    }

    fn contact(
        tool: PointerTool,
        pointer_id: u32,
        phase: ContactPhase,
        at: (f64, f64),
    ) -> WindowInput {
        WindowInput::Contact {
            tool,
            pointer_id,
            phase,
            position: at,
            pressure: None,
            buttons: 0,
            tilt: (0.0, 0.0),
        }
    }

    #[test]
    fn fr5_each_finger_of_a_touch_keeps_its_own_pointer() {
        let mut mapper = PointerMapper::new(3);
        let first = mapper.handle(
            contact(PointerTool::Touch, 11, ContactPhase::Down, (100.0, 100.0)),
            geometry(),
        );
        let second = mapper.handle(
            contact(PointerTool::Touch, 12, ContactPhase::Down, (300.0, 100.0)),
            geometry(),
        );
        let lift = mapper.handle(
            contact(PointerTool::Touch, 11, ContactPhase::Up, (100.0, 120.0)),
            geometry(),
        );
        let events: Vec<(PointerAction, u32, f32, f32)> = [first, second, lift]
            .iter()
            .map(|mapped| {
                let event = mapped.events[0];
                assert_eq!(event.tool, PointerTool::Touch);
                assert_eq!(mapped.capture, None);
                (event.action, event.pointer_id, event.x, event.y)
            })
            .collect();
        assert_eq!(
            events,
            vec![
                (PointerAction::Down, 11, 100.0, 100.0),
                (PointerAction::Down, 12, 300.0, 100.0),
                (PointerAction::Up, 11, 100.0, 120.0),
            ]
        );
    }

    #[test]
    fn fr5_a_pen_brings_its_pressure_buttons_and_hover() {
        let mut mapper = PointerMapper::new(3);
        let hover = mapper.handle(
            WindowInput::Contact {
                tool: PointerTool::Pen,
                pointer_id: 2,
                phase: ContactPhase::Hover,
                position: (10.0, 10.0),
                pressure: None,
                buttons: buttons::STYLUS_PRIMARY,
                tilt: (0.0, 0.0),
            },
            geometry(),
        );
        let event = hover.events[0];
        assert_eq!(event.action, PointerAction::HoverMove);
        assert_eq!(event.buttons, buttons::STYLUS_PRIMARY);
        assert_eq!(event.pressure, 0.0);
        let press = mapper.handle(
            WindowInput::Contact {
                tool: PointerTool::Eraser,
                pointer_id: 2,
                phase: ContactPhase::Down,
                position: (10.0, 10.0),
                pressure: Some(0.4),
                buttons: 0,
                tilt: (25.0, -40.0),
            },
            geometry(),
        );
        let event = press.events[0];
        assert_eq!(
            (event.action, event.tool),
            (PointerAction::Down, PointerTool::Eraser)
        );
        assert_eq!(event.pressure, 0.4);
        assert_eq!((event.tilt_x, event.tilt_y), (25.0, -40.0));
        let control = event.to_control();
        assert_eq!((control.tilt_x, control.tilt_y), (25.0, -40.0));
        let back = PointerEvent::from_wire(&event.to_wire()).unwrap();
        assert_eq!((back.tilt_x, back.tilt_y), (25.0, -40.0));
    }

    #[test]
    fn fr5_a_tilt_past_lying_flat_or_not_a_number_is_kept_in_range() {
        let mut mapper = PointerMapper::new(3);
        let press = mapper.handle(
            WindowInput::Contact {
                tool: PointerTool::Pen,
                pointer_id: 2,
                phase: ContactPhase::Down,
                position: (10.0, 10.0),
                pressure: Some(0.4),
                buttons: 0,
                tilt: (120.0, f32::NAN),
            },
            geometry(),
        );
        let event = press.events[0];
        assert_eq!((event.tilt_x, event.tilt_y), (90.0, 0.0));
    }

    #[test]
    fn fr5_events_cross_the_local_api_unchanged() {
        let mut event = PointerEvent::new(9, PointerAction::Scroll, PointerTool::Mouse, (1.5, 2.0));
        event.scroll_y = -1.0;
        event.buttons = buttons::SECONDARY;
        assert_eq!(PointerEvent::from_wire(&event.to_wire()), Ok(event));
        let control = event.to_control();
        assert_eq!(control.action, control::PointerAction::Scroll as i32);
        assert_eq!(control.scroll_y, -1.0);
        assert_eq!(control.buttons, buttons::SECONDARY);
    }

    #[test]
    fn nfr5_a_pointer_event_that_makes_no_sense_is_refused() {
        let good = PointerEvent::new(1, PointerAction::Down, PointerTool::Touch, (1.0, 1.0));
        let mut unknown = good.to_wire();
        unknown.action = 99;
        assert!(PointerEvent::from_wire(&unknown).is_err());
        let mut no_tool = good.to_wire();
        no_tool.tool = 0;
        assert!(PointerEvent::from_wire(&no_tool).is_err());
        let mut nan = good.to_wire();
        nan.x = f32::NAN;
        assert!(PointerEvent::from_wire(&nan).is_err());
    }
}
