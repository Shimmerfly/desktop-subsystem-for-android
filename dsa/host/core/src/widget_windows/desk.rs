//! The widget windows of a host that draws them itself: what each window shows, where it is,
//! and what the user's presses, moves, keys and menu choices do to it, with no window system
//! in it.
//!
//! The host makes one borderless window per widget on its desktop layer and passes on what
//! happens in it: the pointer in the window's own pixels ([`Desk::down`], [`Desk::moved`],
//! [`Desk::up`]), the keyboard ([`Desk::key`], [`Desk::focus`]), the time ([`Desk::tick`]),
//! and the end of the widget's menu ([`Desk::menu_closed`]). The desk answers with
//! [`Effect`]s, which the host carries out: open, move, resize, draw or close a window, show
//! the widget's menu as the desktop's own, take the keyboard. What goes to the service (where
//! a window is, the pointer in the widget, Remove, Widget settings) comes out as the
//! [`WindowReport`]s the watch sends ([`super::service::sync`]).
//!
//! Positions are in the host's pixels: a window's top left corner on the screen
//! ([`DeskWindow::origin`]) and its size, at its monitor's `dpi`, 96 times the monitor's
//! scale. The host converts from its own units (a Wayland output's logical pixels times its
//! scale, a Mac's points times the backing scale, from the top of the screen).
//!
//! A window that is resized by its edges is resized here, not by the desktop: a layer
//! surface, an X11 desktop window and a borderless Mac panel have no edges of the desktop's
//! own to drag. While it is resized its size goes to the service when the drag pauses and when
//! it ends ([`ResizeReports`]), and the widget's last image shows unscaled meanwhile; the host
//! keeps calling [`Desk::tick`] while [`Desk::busy`] says so.
//!
//! A widget stack ([`crate::widget_stacks`]) has one window open: the one of the widget it
//! shows. A hidden widget's window is closed and keeps only the last image its app drew, still
//! compressed, so a stack holds no more pictures than the widgets placed apart would. Under
//! the stack, its position dots are a window of their own, with no widget of its own: the
//! desk names it with the stack's ID made negative ([`dots_window`]), and its picture is the
//! dots ([`Desk::picture`]). The wheel ([`Desk::wheel`]), a horizontal swipe of a finger or a
//! pen and the arrow keys show the next or the previous widget, and dropping a widget being
//! moved on another puts it in that widget's stack.

use std::collections::BTreeMap;
use std::time::Instant;

use dsa_protocol::host_api::types::PointerAction;

use super::geometry::{
    all_clear, edit_layout, edit_margin, frame_overdue, hit_test, keep_clickable, max_window_size,
    min_window_size, placeholder, placement_of, press_threshold, px_of_dip, reachable_origin,
    to_frame, unscaled, window_size, Hit, ScreenRect, HOLD_TO_MOVE,
};
use super::gesture::{menu_closed_by, Gesture, MenuClosed, Press, ResizePoll, ResizeReports, Step};
use super::keyboard::{self, KeyStep, KeyboardEdit, KeyboardMode};
use super::menu::{self, choice_of, size_choices, Entry, MenuChoice, MenuText};
use super::paint::{draw_edited, Image, Look};
use super::service::{placed_report, WindowCommand, WindowReport};
use super::stack::{arrow_step, dots_rect, draw_dots, drop_target, swipe, WheelSteps};
use crate::ui_language::UiLanguage;
use crate::widget_stacks::{self, StackChange};
use crate::widgets::{Placement, Widget, WidgetFrame};

/// How far the pointer moves before a press is a drag, in device-independent pixels: the
/// drag threshold of Windows and GTK at a scale of 100%.
pub const DRAG_DIP: u32 = 4;

/// Turns a widget's PNG frame into its pixels.
pub type Decode = Box<dyn Fn(&[u8]) -> Result<Image, String> + Send>;

/// A mouse button, or a finger or a pen, which press like the left one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// The left button, a finger or a pen.
    Primary,
    /// The right button, or a two-finger click.
    Secondary,
}

/// A key the widget windows answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// Ends an edit; puts back a widget being moved or resized with the keyboard.
    Escape,
    /// Space, the menu key or Shift+F10: opens the widget's menu.
    Menu,
    /// Enter: finishes a keyboard move or resize, and otherwise opens the widget's menu.
    Enter,
    /// An arrow key, with Ctrl held when `fine`: moves or resizes a widget after its menu's
    /// Move or Size.
    Arrow { arrow: Arrow, fine: bool },
}

/// An arrow key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrow {
    Left,
    Right,
    Up,
    Down,
}

impl Arrow {
    fn key(self) -> keyboard::Key {
        match self {
            Arrow::Left => keyboard::Key::Left,
            Arrow::Right => keyboard::Key::Right,
            Arrow::Up => keyboard::Key::Up,
            Arrow::Down => keyboard::Key::Down,
        }
    }
}

/// The desk's key for a host's key: `key` as [`keyboard::Key`] names it, with Shift and Ctrl
/// held as `shift` and `ctrl` say. None for a key the widget windows do not answer.
pub fn key_of(key: keyboard::Key, shift: bool, ctrl: bool) -> Option<Key> {
    let arrow = |arrow| Some(Key::Arrow { arrow, fine: ctrl });
    match key {
        keyboard::Key::Escape => Some(Key::Escape),
        keyboard::Key::Enter => Some(Key::Enter),
        keyboard::Key::Left => arrow(Arrow::Left),
        keyboard::Key::Right => arrow(Arrow::Right),
        keyboard::Key::Up => arrow(Arrow::Up),
        keyboard::Key::Down => arrow(Arrow::Down),
        other if keyboard::opens_menu(other, shift) => Some(Key::Menu),
        _ => None,
    }
}

/// Where the widget's menu opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// Under this rectangle on the screen (left, top, right, bottom): the widget, after a long
    /// press or from the keyboard.
    Below(ScreenRect),
    /// At this point on the screen, where the widget was right-clicked.
    At(i32, i32),
}

/// What the host does for the desk.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Open the widget's window at `origin`, `size` pixels, on the desktop layer.
    Open {
        widget_id: i32,
        origin: (i32, i32),
        size: (i32, i32),
    },
    /// Move or resize the widget's window.
    Place {
        widget_id: i32,
        origin: (i32, i32),
        size: (i32, i32),
    },
    /// Show the window's picture again ([`Desk::picture`]).
    Redraw { widget_id: i32 },
    /// Close the widget's window.
    Close { widget_id: i32 },
    /// Show the widget's menu where `anchor` says, as a menu of the desktop's own, and tell
    /// [`Desk::menu_closed`] what the user chose. `name` is what assistive technology calls it.
    Menu {
        widget_id: i32,
        anchor: Anchor,
        entries: Vec<Entry>,
        name: String,
    },
    /// The window takes the keyboard while its widget is edited, so Esc ends the edit and a
    /// click on another window does too.
    Focus { widget_id: i32 },
    /// Open the widget picker (the settings app's widget page) for a widget that joins the
    /// stack of widget `stack_with`, as the edit menu's Create widget stack asks.
    PickWidget { stack_with: i32 },
    /// A line for the window manager's log.
    Log(String),
}

/// The work area a widget at `widget` on the screen is kept on: the one its middle is on, else
/// the first; None when the host has said of none.
fn area_of(areas: &[ScreenRect], widget: ScreenRect) -> Option<ScreenRect> {
    let (cx, cy) = ((widget.0 + widget.2) / 2, (widget.1 + widget.3) / 2);
    areas
        .iter()
        .find(|(l, t, r, b)| cx >= *l && cx < *r && cy >= *t && cy < *b)
        .or_else(|| areas.first())
        .copied()
}

/// One widget's window, as the desk keeps it.
#[derive(Debug, Clone)]
pub struct DeskWindow {
    pub widget: Widget,
    /// The window's top left corner on the screen, in the host's pixels.
    pub origin: (i32, i32),
    /// The window's size in pixels, with the room around a widget being edited.
    pub size: (i32, i32),
    /// Its monitor's density: 96 at a scale of 100%.
    pub dpi: u32,
    /// The latest frame, and the last one that had something in it.
    frame: Option<Image>,
    kept: Option<Image>,
    gesture: Gesture,
    /// When the widget's size is passed on while it is resized, and whether the resize ended
    /// with its last size perhaps still to pass on.
    resizes: ResizeReports<ScreenRect>,
    resize_ended: bool,
    /// The room around the widget while it is edited.
    edit: Option<i32>,
    /// Some while the widget is moved or resized with the arrow keys, after its menu's Move or
    /// Size; it is edited (lifted) meanwhile.
    keyboard: Option<KeyboardEdit>,
    focused: bool,
    menu_open: bool,
    /// Whether Android has a press of this window.
    pressed: bool,
    /// Where the pointer was last, on the screen, and whether a finger or a pen put it there.
    pointer: (i32, i32),
    touch: bool,
    waiting_since: Option<Instant>,
    noted: bool,
    /// Whether the widget is hidden in its stack: its window is closed and it is not drawn.
    hidden: bool,
    /// The last image its app drew, still compressed, kept while it is hidden.
    png: Option<Vec<u8>>,
    /// The mouse wheel's turns on a stack.
    wheel: WheelSteps,
    /// Where a finger or a pen went down on the window, on the screen, for a swipe.
    pressed_at: Option<(i32, i32)>,
}

/// The window of the position dots of stack `stack`: the stack's ID made negative, so it is
/// never a widget's.
pub fn dots_window(stack: u32) -> i32 {
    -(stack.min(i32::MAX as u32) as i32)
}

impl DeskWindow {
    /// Whether the widget is being edited.
    pub fn editing(&self) -> bool {
        self.edit.is_some()
    }

    /// Whether the widget is being moved or resized with the keyboard, and which.
    pub fn keyboard_mode(&self) -> Option<KeyboardMode> {
        self.keyboard.as_ref().map(|edit| edit.mode)
    }

    /// The widget's own rectangle in the window: all of it, less the room around a widget
    /// being edited. Left, top, width and height.
    pub fn widget_rect(&self) -> (i32, i32, i32, i32) {
        let margin = self.edit.unwrap_or(0);
        (
            margin,
            margin,
            (self.size.0 - 2 * margin).max(1),
            (self.size.1 - 2 * margin).max(1),
        )
    }

    fn margin(&self) -> i32 {
        self.edit.unwrap_or(0)
    }

    fn screen(&self, local: (i32, i32)) -> (i32, i32) {
        (self.origin.0 + local.0, self.origin.1 + local.1)
    }

    fn hit(&self, local: (i32, i32)) -> Hit {
        let resize_mode = self.widget.provider.resize_mode;
        let (w, h) = self.size;
        hit_test(
            self.editing(),
            local.0,
            local.1,
            w,
            h,
            self.dpi,
            resize_mode,
        )
    }

    /// The window's rectangle on the screen.
    fn rect(&self) -> ScreenRect {
        let (x, y) = self.origin;
        (x, y, x + self.size.0, y + self.size.1)
    }

    /// The widget's own rectangle on the screen, without the room of an edit.
    fn widget_on_screen(&self) -> ScreenRect {
        let (x, y, w, h) = self.widget_rect();
        let (left, top) = self.screen((x, y));
        (left, top, left + w, top + h)
    }

    /// The smallest and largest the window may be made now, width and height in pixels: what
    /// the widget allows, with the room around it while it is edited.
    fn size_limits(&self) -> ((i32, i32), (i32, i32)) {
        let provider = &self.widget.provider;
        let room = 2 * self.margin();
        let (min_w, min_h) = min_window_size(provider, self.dpi);
        let (max_w, max_h) = max_window_size(provider, self.dpi);
        (
            (min_w + room, min_h + room),
            (max_w.max(min_w) + room, max_h.max(min_h) + room),
        )
    }

    fn threshold(&self) -> (i32, i32) {
        let drag = px_of_dip(DRAG_DIP, self.dpi).max(1);
        press_threshold((drag, drag), self.touch, self.dpi)
    }

    /// Where the window's widget is now, as the service keeps it.
    fn placement(&self) -> Placement {
        let (x, y, w, h) = self.widget_rect();
        placement_of(self.origin.0 + x, self.origin.1 + y, w, h, self.dpi)
    }

    fn report(&self) -> WindowReport {
        placed_report(self.widget.widget_id, self.widget_on_screen(), self.dpi)
    }

    /// The outer edge of the widget's frame on the screen while it is edited, else the
    /// widget's rectangle: what its card or menu is placed against.
    fn shown_on_screen(&self) -> ScreenRect {
        if !self.editing() {
            let (x, y, w, h) = self.widget_rect();
            let (left, top) = self.screen((x, y));
            return (left, top, left + w, top + h);
        }
        let (left, top, right, bottom) = edit_layout(
            self.size.0,
            self.size.1,
            self.dpi,
            self.widget.provider.resize_mode,
        )
        .outer();
        let (x, y) = self.screen((left, top));
        (x, y, x + right - left, y + bottom - top)
    }

    /// The image the widget shows: its latest frame, or the last that had something in it
    /// when Android sent one with nothing.
    fn image(&self) -> Option<&Image> {
        match &self.frame {
            Some(frame) if !all_clear(&frame.pixels) => Some(frame),
            _ => self.kept.as_ref(),
        }
    }
}

/// The widget windows of one host.
pub struct Desk {
    windows: BTreeMap<i32, DeskWindow>,
    effects: Vec<Effect>,
    reports: Vec<WindowReport>,
    /// The colors the windows are drawn in.
    pub look: Look,
    /// The density a new window opens at, until its host says which monitor it is on.
    pub dpi: u32,
    /// The monitors' work areas on the screen, which a window is kept on.
    areas: Vec<ScreenRect>,
    text: MenuText,
    decode: Decode,
    /// The position dots shown, by their window ([`dots_window`]): where, how many dots, the
    /// one shown, and the density they are drawn at.
    dots: BTreeMap<i32, (ScreenRect, usize, usize, u32)>,
}

impl Desk {
    /// A desk with no windows, drawn in `look`, opening windows at `dpi`, with its menu in
    /// `lang`, and its frames decoded by `decode`.
    pub fn new(look: Look, dpi: u32, lang: UiLanguage, decode: Decode) -> Desk {
        Desk {
            windows: BTreeMap::new(),
            effects: Vec::new(),
            reports: Vec::new(),
            look,
            dpi: dpi.max(1),
            areas: Vec::new(),
            text: menu::menu_text(lang),
            decode,
            dots: BTreeMap::new(),
        }
    }

    /// The placements of the widgets that have windows, as the stacks see them.
    fn placements(&self) -> BTreeMap<i32, Placement> {
        self.windows
            .iter()
            .map(|(id, w)| (*id, w.widget.placement))
            .collect()
    }

    /// The position dots of each stack whose widget shown is not being edited, as windows:
    /// opened, moved or closed to match.
    fn sync_dots(&mut self) {
        let all = self.placements();
        let mut wanted: BTreeMap<i32, (ScreenRect, usize, usize, u32)> = BTreeMap::new();
        for (widget_id, window) in &self.windows {
            let Some(slot) = window.widget.placement.stack else {
                continue;
            };
            if window.hidden || window.editing() {
                continue;
            }
            if let Some((count, index)) = widget_stacks::dots(&all, *widget_id) {
                if count > 1 {
                    let rect = dots_rect(window.widget_on_screen(), count, window.dpi);
                    wanted.insert(dots_window(slot.id), (rect, count, index, window.dpi));
                }
            }
        }
        let gone: Vec<i32> = self
            .dots
            .keys()
            .filter(|id| !wanted.contains_key(id))
            .copied()
            .collect();
        for widget_id in gone {
            self.dots.remove(&widget_id);
            self.effects.push(Effect::Close { widget_id });
        }
        for (widget_id, dots) in wanted {
            let (l, t, r, b) = dots.0;
            let (origin, size) = ((l, t), (r - l, b - t));
            match self.dots.insert(widget_id, dots) {
                None => self.effects.push(Effect::Open {
                    widget_id,
                    origin,
                    size,
                }),
                Some(was) if was == dots => continue,
                Some(_) => self.effects.push(Effect::Place {
                    widget_id,
                    origin,
                    size,
                }),
            }
            self.effects.push(Effect::Redraw { widget_id });
        }
    }

    /// Asks the service to show the widget after (`forward`) or before the one the stack of
    /// `widget_id` shows. Nothing for a widget in no stack.
    fn switch(&mut self, widget_id: i32, forward: bool) {
        if let Some(next) = widget_stacks::step(&self.placements(), widget_id, forward) {
            self.reports.push(WindowReport::Stack {
                widget_id: next,
                change: StackChange::Show,
            });
        }
    }

    /// The mouse wheel turned by `delta` over the window (positive away from the user, 120 a
    /// notch): on a stack, it shows the next widget (towards the user) or the previous one.
    pub fn wheel(&mut self, widget_id: i32, delta: i32) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        if window.widget.placement.stack.is_none() || window.editing() {
            return;
        }
        let steps = window.wheel.add(delta);
        if steps != 0 {
            self.switch(widget_id, steps > 0);
        }
    }

    /// Says `text` at the widget, as a menu of one line the user closes.
    fn notice(&mut self, widget_id: i32, text: String) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        window.menu_open = true;
        let anchor = Anchor::Below(window.widget_on_screen());
        self.effects.push(Effect::Menu {
            widget_id,
            anchor,
            entries: vec![Entry::Item {
                command: 0,
                label: text.clone(),
                checked: false,
            }],
            name: text,
        });
    }

    /// A widget moved by a drag that ended over another widget joins that widget's stack, when
    /// it can take the stack's size; else it stays where it was dropped, and the user is told
    /// why. True when it was put in a stack.
    fn drop_on_stack(&mut self, widget_id: i32) -> bool {
        let Some(window) = self.windows.get(&widget_id) else {
            return false;
        };
        let dropped = window.widget_on_screen();
        let provider = window.widget.provider.clone();
        let others: Vec<(i32, ScreenRect)> = self
            .windows
            .iter()
            .filter(|(id, w)| **id != widget_id && !w.hidden)
            .map(|(id, w)| (*id, w.widget_on_screen()))
            .collect();
        let Some(onto) = drop_target(widget_id, dropped, &others) else {
            return false;
        };
        let target = self.windows[&onto].widget.placement;
        if !widget_stacks::fits(&provider, target.width_dp, target.height_dp) {
            let text = menu::stack_refused(&self.text, target.width_dp, target.height_dp);
            self.effects.push(Effect::Log(format!(
                "widget {widget_id} was not put in the stack of widget {onto}: it cannot be {} by {} dp",
                target.width_dp, target.height_dp
            )));
            self.notice(widget_id, text);
            return false;
        }
        self.reports.push(WindowReport::Stack {
            widget_id,
            change: StackChange::Join { onto },
        });
        true
    }

    /// What the host has to do, in order.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// What goes to the service, in order.
    pub fn take_reports(&mut self) -> Vec<WindowReport> {
        std::mem::take(&mut self.reports)
    }

    /// The window of widget `widget_id`.
    pub fn window(&self, widget_id: i32) -> Option<&DeskWindow> {
        self.windows.get(&widget_id)
    }

    /// The widgets that have windows.
    pub fn ids(&self) -> Vec<i32> {
        self.windows.keys().copied().collect()
    }

    /// Whether the desk needs [`Desk::tick`] soon: a press may become a long press, or a
    /// resize has a size to pass on.
    pub fn busy(&self, _now: Instant) -> bool {
        self.windows.values().any(|w| {
            matches!(
                w.gesture,
                Gesture::Widget { slid: false, .. } | Gesture::Resizing { .. }
            ) || w.resize_ended
                || w.keyboard_mode() == Some(KeyboardMode::Size)
        })
    }

    /// The monitors' work areas are `areas` now, on the screen in the host's pixels.
    pub fn set_areas(&mut self, areas: Vec<ScreenRect>) {
        self.areas = areas;
    }

    /// Carries out what the watch asks.
    pub fn command(&mut self, command: WindowCommand, now: Instant) {
        match command {
            WindowCommand::Place(widget) => self.place(widget, now),
            WindowCommand::Frame(frame) => self.frame(frame),
            WindowCommand::Remove(widget_id) => {
                if let Some(window) = self.windows.remove(&widget_id) {
                    if !window.hidden {
                        self.effects.push(Effect::Close { widget_id });
                    }
                }
                self.sync_dots();
            }
        }
    }

    fn place(&mut self, widget: Widget, now: Instant) {
        self.place_window(widget, now);
        self.sync_dots();
    }

    /// Hides the window of a widget its stack does not show: closed, its pictures dropped but
    /// for the last one compressed.
    fn hide(&mut self, widget_id: i32, widget: Widget) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        window.widget = widget;
        if window.hidden {
            return;
        }
        window.hidden = true;
        window.frame = None;
        window.kept = None;
        window.gesture = Gesture::Idle;
        window.pressed = false;
        self.effects.push(Effect::Close { widget_id });
    }

    fn place_window(&mut self, widget: Widget, now: Instant) {
        let widget_id = widget.widget_id;
        let drawn = widget_stacks::is_drawn(&widget.placement);
        if !drawn {
            if let Some(window) = self.windows.get(&widget_id) {
                if !window.hidden {
                    self.leave_edit(widget_id);
                }
                self.hide(widget_id, widget);
                return;
            }
        }
        // A widget its stack shows again: its window opens anew, with its last image.
        let shown_again = self.windows.get(&widget_id).is_some_and(|w| w.hidden) && drawn;
        if shown_again {
            if let Some(mut window) = self.windows.remove(&widget_id) {
                window.hidden = false;
                if let Some(png) = window.png.take() {
                    match (self.decode)(&png) {
                        Ok(image) => {
                            if !all_clear(&image.pixels) {
                                window.kept = Some(image.clone());
                            }
                            window.frame = Some(image);
                        }
                        Err(why) => self.effects.push(Effect::Log(format!(
                            "a picture of widget {widget_id} could not be read: {why}"
                        ))),
                    }
                }
                self.place_new(widget, window, now);
            }
            return;
        }
        let opened = !self.windows.contains_key(&widget_id);
        if let Some(window) = self.windows.get_mut(&widget_id) {
            if window.keyboard.is_some() {
                // Described again while the user moves or resizes it with the keyboard, as
                // Android does when it draws the widget at the size the keys gave it: the
                // window stays where the keys put it.
                window.widget = widget;
                return;
            }
        }
        if !opened {
            // Placed anew (described again, as when Android restarts): an edit ends, and the
            // window goes where the placement says.
            self.leave_edit(widget_id);
        }
        let dpi = self.windows.get(&widget_id).map_or(self.dpi, |w| w.dpi);
        let size = window_size(&widget.placement, dpi);
        let origin = reachable_origin(
            widget.placement.x,
            widget.placement.y,
            size.0,
            size.1,
            &self.areas,
        );
        match self.windows.get_mut(&widget_id) {
            Some(window) => {
                window.widget = widget;
                window.origin = origin;
                window.size = size;
                self.effects.push(Effect::Place {
                    widget_id,
                    origin,
                    size,
                });
            }
            None => {
                let hidden = !drawn;
                self.windows.insert(
                    widget_id,
                    DeskWindow {
                        widget,
                        origin,
                        size,
                        dpi,
                        frame: None,
                        kept: None,
                        gesture: Gesture::Idle,
                        resizes: ResizeReports::new(),
                        resize_ended: false,
                        edit: None,
                        keyboard: None,
                        focused: false,
                        menu_open: false,
                        pressed: false,
                        pointer: origin,
                        touch: false,
                        waiting_since: Some(now),
                        noted: false,
                        hidden,
                        png: None,
                        wheel: WheelSteps::default(),
                        pressed_at: None,
                    },
                );
                if hidden {
                    // A widget hidden in its stack opens no window until the stack shows it.
                    return;
                }
                self.effects.push(Effect::Open {
                    widget_id,
                    origin,
                    size,
                });
            }
        }
        self.effects.push(Effect::Redraw { widget_id });
        self.report(widget_id);
    }

    /// Opens the window of `widget` again, keeping what `kept` had (its pictures, its density),
    /// as its stack shows it again.
    fn place_new(&mut self, widget: Widget, kept: DeskWindow, now: Instant) {
        let widget_id = widget.widget_id;
        let dpi = kept.dpi;
        let size = window_size(&widget.placement, dpi);
        let origin = reachable_origin(
            widget.placement.x,
            widget.placement.y,
            size.0,
            size.1,
            &self.areas,
        );
        self.windows.insert(
            widget_id,
            DeskWindow {
                widget,
                origin,
                size,
                gesture: Gesture::Idle,
                edit: None,
                keyboard: None,
                pressed: false,
                pointer: origin,
                hidden: false,
                waiting_since: if kept.frame.is_some() {
                    None
                } else {
                    Some(now)
                },
                ..kept
            },
        );
        self.effects.push(Effect::Open {
            widget_id,
            origin,
            size,
        });
        self.effects.push(Effect::Redraw { widget_id });
        self.report(widget_id);
    }

    fn frame(&mut self, frame: WidgetFrame) {
        let widget_id = frame.widget_id;
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        if window.hidden {
            // Kept as it came, and drawn only once its stack shows it.
            window.png = Some(frame.png);
            window.waiting_since = None;
            return;
        }
        match (self.decode)(&frame.png) {
            Ok(image) => {
                let Some(window) = self.windows.get_mut(&widget_id) else {
                    return;
                };
                if !all_clear(&image.pixels) {
                    window.kept = Some(image.clone());
                }
                window.frame = Some(image);
                window.waiting_since = None;
                self.effects.push(Effect::Redraw { widget_id });
            }
            Err(why) => self.effects.push(Effect::Log(format!(
                "a picture of widget {widget_id} could not be read: {why}"
            ))),
        }
    }

    fn report(&mut self, widget_id: i32) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        if window.hidden {
            return;
        }
        let report = window.report();
        let stack = window.widget.placement.stack;
        window.widget.placement = Placement {
            stack,
            ..window.placement()
        };
        self.reports.push(report);
    }

    fn place_effect(&mut self, widget_id: i32) {
        if let Some(window) = self.windows.get(&widget_id) {
            if window.hidden {
                return;
            }
            self.effects.push(Effect::Place {
                widget_id,
                origin: window.origin,
                size: window.size,
            });
            self.effects.push(Effect::Redraw { widget_id });
        }
        self.sync_dots();
    }

    /// Starts editing the widget: its window grows by the room for the frame on each side,
    /// the widget staying exactly where it was and as large, and takes the keyboard. One
    /// widget is edited at a time.
    fn enter_edit(&mut self, widget_id: i32) {
        self.end_other_edits(widget_id);
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        if window.editing() {
            return;
        }
        let margin = edit_margin(window.dpi);
        window.edit = Some(margin);
        window.gesture.regrab((margin, margin));
        window.origin = (window.origin.0 - margin, window.origin.1 - margin);
        window.size = (window.size.0 + 2 * margin, window.size.1 + 2 * margin);
        self.effects.push(Effect::Log(format!(
            "widget {widget_id}: editing it after a long press"
        )));
        self.place_effect(widget_id);
        self.effects.push(Effect::Focus { widget_id });
    }

    /// Ends the widget's edit, if it is being edited: its window shrinks back around the
    /// widget, which stays where the edit left it. A keyboard move or resize still going on
    /// ends with it and is kept, as Enter keeps it: the widget stays where the keys put it.
    fn leave_edit(&mut self, widget_id: i32) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        let keyed = window.keyboard.take().is_some();
        if let Some(margin) = window.edit.take() {
            window.gesture.regrab((-margin, -margin));
            window.origin = (window.origin.0 + margin, window.origin.1 + margin);
            window.size = (
                (window.size.0 - 2 * margin).max(1),
                (window.size.1 - 2 * margin).max(1),
            );
            self.place_effect(widget_id);
        }
        if keyed {
            self.report(widget_id);
        }
    }

    /// Starts moving or resizing the widget with the arrow keys, after its menu's Move or
    /// Size: it lifts as an edit does and takes the keyboard.
    fn start_keyboard(&mut self, widget_id: i32, mode: KeyboardMode) {
        self.enter_edit(widget_id);
        let areas = self.areas.clone();
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        let widget = window.widget_on_screen();
        let area = area_of(&areas, widget);
        window.keyboard = Some(KeyboardEdit::new(
            mode,
            widget,
            &window.widget.provider,
            window.dpi,
            area,
        ));
        if mode == KeyboardMode::Size {
            window.resizes.restart();
            window.resize_ended = false;
        }
        let what = match mode {
            KeyboardMode::Move => "moving",
            KeyboardMode::Size => "resizing",
        };
        self.effects.push(Effect::Log(format!(
            "widget {widget_id}: {what} it with the arrow keys; Enter keeps it, Esc puts it back"
        )));
        self.effects.push(Effect::Focus { widget_id });
    }

    /// Puts the widget, being edited, at `rect` on the screen: its window keeps the room of
    /// the edit around it.
    fn show_widget_at(&mut self, widget_id: i32, rect: ScreenRect, now: Instant) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        let margin = window.margin();
        let (l, t, r, b) = rect;
        window.origin = (l - margin, t - margin);
        window.size = ((r - l).max(1) + 2 * margin, (b - t).max(1) + 2 * margin);
        if window.keyboard_mode() == Some(KeyboardMode::Size) {
            window.resizes.moved(rect, now);
        }
        self.place_effect(widget_id);
    }

    /// Does what a key did to a keyboard move or resize. True when there was one.
    fn keyboard_key(&mut self, widget_id: i32, key: keyboard::Key, fine: bool) -> bool {
        let now = Instant::now();
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return false;
        };
        let Some(edit) = window.keyboard.as_mut() else {
            return false;
        };
        match edit.key(key, fine) {
            KeyStep::Nothing => {}
            KeyStep::Show(rect) => self.show_widget_at(widget_id, rect, now),
            KeyStep::Finish(_) => {
                // Kept as the end of a drag keeps it: the edit ends and the service is told.
                self.leave_edit(widget_id);
            }
            KeyStep::Restore { to, resized } => {
                window.keyboard = None;
                window.resizes.restart();
                self.show_widget_at(widget_id, to, now);
                self.leave_edit(widget_id);
                if resized {
                    // Android drew it at the sizes the keys gave it: it is told the old one.
                    self.report(widget_id);
                }
            }
        }
        true
    }

    fn end_other_edits(&mut self, widget_id: i32) {
        let others: Vec<i32> = self
            .windows
            .iter()
            .filter(|(id, w)| **id != widget_id && w.editing())
            .map(|(id, _)| *id)
            .collect();
        for other in others {
            self.leave_edit(other);
        }
    }

    /// Opens the widget's menu where `anchor` says, with the size it has now marked.
    fn open_menu(&mut self, widget_id: i32, anchor: Anchor) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        window.menu_open = true;
        let placement = window.placement();
        let provider = window.widget.provider.clone();
        let stack = widget_stacks::dots(&self.placements(), widget_id);
        let entries = menu::entries_with_stack(&self.text, &provider, &placement, stack);
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        let name = menu::menu_name(&self.text, &window.widget.provider);
        self.effects.push(Effect::Menu {
            widget_id,
            anchor,
            entries,
            name,
        });
    }

    /// Opens the widget's menu under it, lifted or not, as the keyboard does.
    fn open_menu_below(&mut self, widget_id: i32) {
        let Some(window) = self.windows.get(&widget_id) else {
            return;
        };
        let anchor = Anchor::Below(window.shown_on_screen());
        self.open_menu(widget_id, anchor);
    }

    /// Reports pointer input inside the widget, at `local` in its window, in its frame's
    /// pixels. Moves count only while Android has the press.
    fn pointer(&mut self, widget_id: i32, action: PointerAction, local: (i32, i32)) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        if action == PointerAction::Move && !window.pressed {
            return;
        }
        match action {
            PointerAction::Down => window.pressed = true,
            PointerAction::Up | PointerAction::Cancel => window.pressed = false,
            _ => {}
        }
        let (x, y, w, h) = window.widget_rect();
        let frame = window
            .image()
            .map(|f| (f.width, f.height))
            .unwrap_or((w.max(1) as u32, h.max(1) as u32));
        let (fx, fy) = to_frame(local.0 - x, local.1 - y, frame);
        self.reports.push(WindowReport::Pointer {
            widget_id,
            action,
            x: fx,
            y: fy,
        });
    }

    /// Does what a step of the window's gesture asks, at `now`.
    fn step(&mut self, widget_id: i32, step: Step, local: (i32, i32), now: Instant) {
        match step {
            // A hold checked early is checked again on the next tick; one that slid is the
            // widget's own drag.
            Step::Nothing | Step::HoldOn(_) | Step::HoldRefused(_) => {}
            Step::Android(action) => self.pointer(widget_id, action, local),
            Step::Lift => {
                // The long press is not the widget's: Android's press is cancelled, so it
                // never becomes a click, before the widget lifts.
                self.pointer(widget_id, PointerAction::Cancel, local);
                self.enter_edit(widget_id);
            }
            Step::EditMenu => {
                if let Some(window) = self.windows.get(&widget_id) {
                    let anchor = Anchor::Below(window.shown_on_screen());
                    self.open_menu(widget_id, anchor);
                }
            }
            Step::StartMove { to } | Step::MoveTo(to) => {
                if let Some(window) = self.windows.get_mut(&widget_id) {
                    window.origin = to;
                }
                self.place_effect(widget_id);
            }
            Step::EndMove => {
                // Dropped on another widget, it joins that widget's stack; the service places
                // it there.
                if !self.drop_on_stack(widget_id) {
                    self.report(widget_id);
                }
                // A finished move ends the edit, as on a phone's home screen.
                self.leave_edit(widget_id);
            }
            Step::StartResize(_) => {
                if let Some(window) = self.windows.get_mut(&widget_id) {
                    window.resizes.restart();
                    window.resize_ended = false;
                }
            }
            Step::ResizeTo((left, top, right, bottom)) => {
                let Some(window) = self.windows.get_mut(&widget_id) else {
                    return;
                };
                let (origin, size) = ((left, top), ((right - left).max(1), (bottom - top).max(1)));
                if (origin, size) == (window.origin, window.size) {
                    return;
                }
                window.origin = origin;
                window.size = size;
                let widget = window.widget_on_screen();
                window.resizes.moved(widget, now);
                self.place_effect(widget_id);
            }
            Step::EndResize => {
                // The last size is passed on now, or as soon as the last one passed on is far
                // enough behind, and the service keeps it.
                if let Some(window) = self.windows.get_mut(&widget_id) {
                    window.resize_ended = true;
                    let (_, _, w, h) = window.widget_rect();
                    self.effects.push(Effect::Log(format!(
                        "widget {widget_id}: resized to {w}x{h} pixels"
                    )));
                }
                self.poll_resize(widget_id, now);
                // A finished resize ends the edit, as on a phone's home screen.
                self.leave_edit(widget_id);
            }
        }
    }

    /// Passes the widget's size on if its resize has one due ([`ResizeReports::poll`]).
    fn poll_resize(&mut self, widget_id: i32, now: Instant) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        let ended = window.resize_ended;
        let poll = window.resizes.poll(now, ended);
        if ended && poll != ResizePoll::Wait {
            window.resize_ended = false;
        }
        if let ResizePoll::Send(_) = poll {
            self.report(widget_id);
        }
    }

    /// A button went down at `local` in the widget's window; `touch` when a finger or a pen
    /// pressed.
    pub fn down(
        &mut self,
        widget_id: i32,
        local: (i32, i32),
        button: Button,
        touch: bool,
        now: Instant,
    ) {
        if !self.windows.contains_key(&widget_id) {
            return;
        }
        // A press on any widget ends the edit of every other one.
        self.end_other_edits(widget_id);
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        let at = window.screen(local);
        window.pointer = at;
        window.touch = touch;
        window.pressed_at = touch.then_some(at);
        if button == Button::Secondary {
            self.open_menu(widget_id, Anchor::At(at.0, at.1));
            return;
        }
        let editing = window.editing();
        let hit = window.hit(local);
        if hit == Hit::Outside {
            self.leave_edit(widget_id);
            return;
        }
        let (min, max) = window.size_limits();
        let press = Press {
            hit,
            editing,
            window: window.rect(),
            min,
            max,
        };
        let step = window.gesture.press(press, at, now);
        self.step(widget_id, step, local, now);
    }

    /// The pointer moved to `local` in the widget's window.
    pub fn moved(&mut self, widget_id: i32, local: (i32, i32)) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        let at = window.screen(local);
        window.pointer = at;
        let (origin, threshold) = (window.origin, window.threshold());
        let step = window.gesture.moved(at, origin, threshold);
        self.step(widget_id, step, local, Instant::now());
    }

    /// The button went up at `local` in the widget's window.
    pub fn up(&mut self, widget_id: i32, local: (i32, i32), button: Button) {
        if button != Button::Primary {
            return;
        }
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        // A finger or a pen that swiped across a stack shows the next or the previous widget;
        // the widget's own press is cancelled, so it never becomes a click.
        let swiped = match window.pressed_at.take() {
            Some(from) if window.widget.placement.stack.is_some() && !window.editing() => {
                let to = window.screen(local);
                swipe(to.0 - from.0, to.1 - from.1, window.dpi)
            }
            _ => None,
        };
        let step = window.gesture.up();
        if let (Some(forward), Step::Android(PointerAction::Up) | Step::Nothing) = (swiped, step) {
            if window.pressed {
                self.pointer(widget_id, PointerAction::Cancel, local);
            }
            self.switch(widget_id, forward);
            return;
        }
        self.step(widget_id, step, local, Instant::now());
    }

    /// The window lost the pointer before the button went up, as when the desktop took it.
    pub fn cancel(&mut self, widget_id: i32) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        let local = (
            window.pointer.0 - window.origin.0,
            window.pointer.1 - window.origin.1,
        );
        let step = window.gesture.cancel();
        self.step(widget_id, step, local, Instant::now());
    }

    /// The pointer came into the window, at `local`. Nothing is drawn over the widget for it,
    /// so its own buttons stay free to click in every corner; the host shows the cursor of
    /// [`Desk::hit`].
    pub fn entered(&mut self, widget_id: i32, local: (i32, i32)) {
        if let Some(window) = self.windows.get_mut(&widget_id) {
            window.pointer = window.screen(local);
        }
    }

    /// The pointer left the window.
    pub fn left(&mut self, _widget_id: i32) {}

    /// The window took the keyboard, or lost it. Losing it to another window ends an edit;
    /// its own menu taking it ends nothing.
    pub fn focus(&mut self, widget_id: i32, focused: bool) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        window.focused = focused;
        let menu_open = window.menu_open;
        if !focused && !menu_open {
            // A keyboard move or resize ends with the edit and is kept.
            self.leave_edit(widget_id);
        }
    }

    /// A key went down in the window. While the widget is moved or resized with the
    /// keyboard, the arrows step it, Enter keeps it and Esc puts it back; otherwise Esc ends
    /// an edit and Enter, Space, the menu key and Shift+F10 open the menu under the widget.
    pub fn key(&mut self, widget_id: i32, key: Key) {
        let keyboard = match key {
            Key::Escape => Some((keyboard::Key::Escape, false)),
            Key::Enter => Some((keyboard::Key::Enter, false)),
            Key::Arrow { arrow, fine } => Some((arrow.key(), fine)),
            Key::Menu => None,
        };
        if let Some((key, fine)) = keyboard {
            if self.keyboard_key(widget_id, key, fine) {
                return;
            }
        } else if self
            .windows
            .get(&widget_id)
            .is_some_and(|w| w.keyboard.is_some())
        {
            // The menu does not open over a keyboard move or resize.
            return;
        }
        match key {
            Key::Escape => self.leave_edit(widget_id),
            Key::Menu | Key::Enter => self.open_menu_below(widget_id),
            // On a stack, the arrows show the next or the previous widget.
            Key::Arrow { arrow, .. } => {
                if let Some(forward) = arrow_step(arrow.key()) {
                    self.switch(widget_id, forward);
                }
            }
        }
    }

    /// The widget's menu closed with `command` chosen (an entry's command, None when it was
    /// dismissed). `pressed_beside` says it was dismissed by a press outside the widget, on
    /// the desktop or another window, and `by_key` that a key (Esc) dismissed it: either ends
    /// an edit, so one Esc leaves nothing of the edit on the desktop. Dismissed by a press on
    /// the widget, the edit goes on.
    pub fn menu_closed(
        &mut self,
        widget_id: i32,
        command: Option<u32>,
        pressed_beside: bool,
        by_key: bool,
    ) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        window.menu_open = false;
        let editing = window.editing();
        let choice = command.and_then(|c| choice_of(c, &size_choices(&window.widget.provider)));
        match choice {
            Some(MenuChoice::Resize {
                width_dp,
                height_dp,
            }) => {
                // The edit ends first, so the window is the widget's own size again.
                self.leave_edit(widget_id);
                if let Some(window) = self.windows.get_mut(&widget_id) {
                    let placement = Placement {
                        width_dp,
                        height_dp,
                        ..window.widget.placement
                    };
                    window.size = window_size(&placement, window.dpi);
                }
                self.place_effect(widget_id);
                self.report(widget_id);
            }
            Some(MenuChoice::Remove) => {
                self.leave_edit(widget_id);
                self.reports.push(WindowReport::Remove { widget_id });
            }
            Some(MenuChoice::Settings) => {
                // The setup opens as the app's window, which takes the keyboard.
                self.leave_edit(widget_id);
                self.reports.push(WindowReport::Reconfigure { widget_id });
            }
            Some(MenuChoice::Move) => self.start_keyboard(widget_id, KeyboardMode::Move),
            Some(MenuChoice::Size) => self.start_keyboard(widget_id, KeyboardMode::Size),
            // Only the widget's card has the info button, and this desk shows the menu, so
            // nothing more than the end of the edit comes of it here.
            Some(MenuChoice::AppInfo) => self.leave_edit(widget_id),
            Some(MenuChoice::CreateStack) => {
                // The picker is the settings app's window, which takes the keyboard.
                self.leave_edit(widget_id);
                self.effects.push(Effect::PickWidget {
                    stack_with: widget_id,
                });
            }
            Some(MenuChoice::Stack(edit)) => {
                self.leave_edit(widget_id);
                let order = self
                    .windows
                    .get(&widget_id)
                    .and_then(|w| w.widget.placement.stack)
                    .map_or(0, |slot| slot.order);
                self.reports.push(WindowReport::Stack {
                    widget_id,
                    change: edit.change(order),
                });
            }
            None if editing => {
                // The rule of a window system that reports the pointer and the buttons, with a
                // press beside the widget as a press outside its window.
                let hit = if pressed_beside {
                    Hit::Outside
                } else {
                    Hit::Client
                };
                if let MenuClosed::EndEdit { .. } =
                    menu_closed_by(hit, pressed_beside, false, true, by_key)
                {
                    self.leave_edit(widget_id);
                }
            }
            None => {}
        }
    }

    /// The window is on a monitor of `dpi` now: an edit ends, and the widget keeps its size
    /// in dp, so it looks the same size there.
    pub fn scale_changed(&mut self, widget_id: i32, dpi: u32) {
        let dpi = dpi.max(1);
        if self.windows.get(&widget_id).is_none_or(|w| w.dpi == dpi) {
            return;
        }
        self.leave_edit(widget_id);
        if let Some(window) = self.windows.get_mut(&widget_id) {
            let placement = window.placement();
            window.dpi = dpi;
            window.size = window_size(&placement, dpi);
        }
        self.place_effect(widget_id);
        self.report(widget_id);
    }

    /// The desktop put the window at `origin` itself, as an X11 window manager may.
    pub fn moved_by_desktop(&mut self, widget_id: i32, origin: (i32, i32)) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        if window.origin == origin || window.gesture.dragging() {
            return;
        }
        window.origin = origin;
        self.report(widget_id);
    }

    /// A press on the widget firm enough to be a long press at once, as a trackpad's force
    /// click: it lifts the widget for editing as holding it would, unless it already slid.
    pub fn force_press(&mut self, widget_id: i32) {
        let Some(window) = self.windows.get_mut(&widget_id) else {
            return;
        };
        let Gesture::Widget { since, .. } = window.gesture else {
            return;
        };
        let (at, origin) = (window.pointer, window.origin);
        let step = window.gesture.held(at, origin, since + HOLD_TO_MOVE);
        let local = (at.0 - origin.0, at.1 - origin.1);
        self.step(widget_id, step, local, Instant::now());
    }

    /// What is due at `now`: a press held still long enough lifts its widget, a resize that
    /// paused or ended passes its size on, and a window still waiting for its first picture is
    /// logged once.
    pub fn tick(&mut self, now: Instant) {
        let ids = self.ids();
        for widget_id in ids {
            let Some(window) = self.windows.get_mut(&widget_id) else {
                continue;
            };
            let (at, origin) = (window.pointer, window.origin);
            let step = window.gesture.held(at, origin, now);
            let local = (at.0 - origin.0, at.1 - origin.1);
            if frame_overdue(window.waiting_since, window.noted, now) {
                window.noted = true;
                self.effects.push(Effect::Log(format!(
                    "widget {widget_id} has shown no picture from Android yet; its window shows its placeholder"
                )));
            }
            self.step(widget_id, step, local, now);
            self.poll_resize(widget_id, now);
        }
    }

    /// What the pointer at `local` in the window would do, for its cursor: an edge resizes,
    /// the rest is the widget's.
    pub fn hit(&self, widget_id: i32, local: (i32, i32)) -> Option<Hit> {
        let window = self.windows.get(&widget_id)?;
        if let Gesture::Resizing { edge, .. } = window.gesture {
            return Some(edge);
        }
        Some(window.hit(local))
    }

    /// The window's picture at its size now: the widget's image at its own size, never
    /// scaled, from the window's top left corner (while a resize has not reached Android yet
    /// it is the last one, and the room it does not fill stays clear), or its placeholder
    /// until Android has drawn it; just where it is, with no shadow, inside its frame while
    /// it is edited. Every pixel takes the pointer, so the whole window can be pressed.
    pub fn picture(&self, widget_id: i32, _now: Instant) -> Option<Image> {
        if let Some((_, count, index, dpi)) = self.dots.get(&widget_id) {
            return Some(draw_dots(*count, *index, *dpi));
        }
        let window = self.windows.get(&widget_id)?;
        if window.hidden {
            // A widget hidden in its stack is not drawn.
            return None;
        }
        let (width, height) = (window.size.0.max(1) as usize, window.size.1.max(1) as usize);
        let (_, _, ww, wh) = window.widget_rect();
        let card;
        let image = match window.image() {
            Some(image) => image,
            None => {
                let (w, h) = (ww.max(1) as u32, wh.max(1) as u32);
                card = Image {
                    width: w,
                    height: h,
                    pixels: placeholder(w as usize, h as usize, window.dpi),
                };
                &card
            }
        };
        let mut pixels = if window.editing() {
            let resize_mode = window.widget.provider.resize_mode;
            draw_edited(image, width, height, window.dpi, resize_mode, &self.look)
        } else {
            let from = (image.width as usize, image.height as usize);
            unscaled(&image.pixels, from, (width, height))
        };
        keep_clickable(&mut pixels);
        Some(Image {
            width: width as u32,
            height: height as u32,
            pixels,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::WidgetProvider;
    use std::time::Duration;

    use super::super::geometry::{android_density, dp_of_px};

    fn clock(reconfigurable: bool) -> Widget {
        Widget {
            widget_id: 7,
            provider: WidgetProvider {
                provider: "com.example.clock/.ClockWidget".into(),
                label: "Clock".into(),
                min_width_dp: 110,
                min_height_dp: 40,
                default_width_dp: 180,
                default_height_dp: 110,
                resize_mode: 3,
                reconfigurable,
                ..WidgetProvider::default()
            },
            placement: Placement {
                x: 100,
                y: 200,
                width_dp: 180,
                height_dp: 110,
                resized: false,
                stack: None,
            },
        }
    }

    /// The size of the clock's window at `dpi`, in pixels.
    fn clock_size(dpi: u32) -> (i32, i32) {
        window_size(&clock(false).placement, dpi)
    }

    fn desk(dpi: u32) -> Desk {
        Desk::new(
            Look::new(false, 0xFF35_84E4),
            dpi,
            UiLanguage::English,
            Box::new(|png: &[u8]| {
                crate::png::decode(png)
                    .map(|image| Image::from_rgba(image.width, image.height, &image.pixels))
            }),
        )
    }

    /// The clock, as widget `widget_id` in stack 1 at place `order`, shown or not.
    fn stacked(widget_id: i32, order: u32, shown: bool) -> Widget {
        let clock = clock(false);
        Widget {
            widget_id,
            placement: Placement {
                resized: true,
                stack: Some(crate::widget_stacks::StackSlot {
                    id: 1,
                    order,
                    shown,
                }),
                ..clock.placement
            },
            ..clock
        }
    }

    /// A desk with a stack of the clocks 7 and 8, 8 shown, and the frames it decoded counted.
    fn stack_desk() -> (
        Desk,
        Instant,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let decoded = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&decoded);
        let mut desk = Desk::new(
            Look::new(false, 0xFF35_84E4),
            96,
            UiLanguage::English,
            Box::new(move |png: &[u8]| {
                counter.fetch_add(1, Ordering::SeqCst);
                crate::png::decode(png)
                    .map(|image| Image::from_rgba(image.width, image.height, &image.pixels))
            }),
        );
        let now = Instant::now();
        desk.command(WindowCommand::Place(stacked(7, 0, false)), now);
        desk.command(WindowCommand::Place(stacked(8, 1, true)), now);
        (desk, now, decoded)
    }

    fn shown_next(reports: Vec<WindowReport>) -> Vec<i32> {
        reports
            .into_iter()
            .filter_map(|r| match r {
                WindowReport::Stack {
                    widget_id,
                    change: StackChange::Show,
                } => Some(widget_id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn fr12_a_hidden_widget_in_a_stack_is_not_drawn() {
        use std::sync::atomic::Ordering;
        let (mut desk, now, decoded) = stack_desk();
        let effects = desk.take_effects();
        // Only the widget shown has a window, and the stack's dots one of their own.
        assert!(!effects
            .iter()
            .any(|e| matches!(e, Effect::Open { widget_id: 7, .. })));
        assert!(effects
            .iter()
            .any(|e| matches!(e, Effect::Open { widget_id: 8, .. })));
        assert!(effects
            .iter()
            .any(|e| matches!(e, Effect::Open { widget_id, .. } if *widget_id == dots_window(1))));
        // The hidden widget's frames still come, kept compressed, and are never decoded.
        desk.command(WindowCommand::Frame(frame_of(4, 4, [255, 0, 0, 255])), now);
        assert_eq!(decoded.load(Ordering::SeqCst), 0);
        assert!(desk.picture(7, now).is_none());
        assert!(desk.picture(8, now).is_some());
        // No placement of a hidden widget goes to the service.
        assert!(!desk
            .take_reports()
            .iter()
            .any(|r| matches!(r, WindowReport::Placed { widget_id: 7, .. })));
        // The dots: two, the second shown.
        let dots = desk.picture(dots_window(1), now).unwrap();
        assert_eq!(dots, draw_dots(2, 1, 96));
        // Shown again, it opens with the image it kept, decoded once, and the other hides.
        desk.take_effects();
        desk.command(WindowCommand::Place(stacked(7, 0, true)), now);
        desk.command(WindowCommand::Place(stacked(8, 1, false)), now);
        assert_eq!(decoded.load(Ordering::SeqCst), 1);
        assert!(desk.picture(7, now).is_some());
        assert!(desk.picture(8, now).is_none());
        let effects = desk.take_effects();
        assert!(effects.contains(&Effect::Close { widget_id: 8 }));
        assert!(effects
            .iter()
            .any(|e| matches!(e, Effect::Open { widget_id: 7, .. })));
        assert_eq!(
            desk.picture(dots_window(1), now).unwrap(),
            draw_dots(2, 0, 96)
        );
    }

    #[test]
    fn fr12_the_wheel_the_arrows_and_a_swipe_switch_a_stack() {
        let (mut desk, now, _) = stack_desk();
        desk.take_reports();
        desk.wheel(8, -120);
        assert_eq!(
            shown_next(desk.take_reports()),
            vec![7],
            "comes round to the first"
        );
        desk.wheel(8, 120);
        assert_eq!(shown_next(desk.take_reports()), vec![7]);
        desk.key(
            8,
            Key::Arrow {
                arrow: Arrow::Right,
                fine: false,
            },
        );
        assert_eq!(shown_next(desk.take_reports()), vec![7]);
        // A finger swiping left across it: the next, and the widget's press is cancelled.
        desk.down(8, (100, 40), Button::Primary, true, now);
        desk.moved(8, (70, 42));
        desk.moved(8, (20, 44));
        desk.up(8, (20, 44), Button::Primary);
        let reports = desk.take_reports();
        assert!(!pointers(&reports).contains(&PointerAction::Up));
        assert_eq!(shown_next(reports), vec![7]);
        // A tap is still the widget's.
        desk.down(8, (100, 40), Button::Primary, true, now);
        desk.up(8, (100, 40), Button::Primary);
        let reports = desk.take_reports();
        assert!(pointers(&reports).contains(&PointerAction::Up));
        assert!(shown_next(reports).is_empty());
        // A widget in no stack does not switch.
        let (mut plain, _) = placed(96, false);
        plain.take_reports();
        plain.wheel(7, -120);
        assert!(plain.take_reports().is_empty());
    }

    #[test]
    fn fr12_the_stack_menu_creates_reorders_takes_out_and_breaks() {
        let (mut desk, _, _) = stack_desk();
        desk.take_effects();
        desk.key(8, Key::Menu);
        let (_, entries) = menu_of(&desk.take_effects()).expect("the menu opens");
        assert!(entries.iter().any(|e| matches!(
            e,
            Entry::Item { command: menu::CREATE_STACK, label, .. } if label == "Create widget stack"
        )));
        let Some(Entry::Sizes { sizes, .. }) = entries
            .iter()
            .find(|e| matches!(e, Entry::Sizes { label, .. } if label == "Edit stack"))
        else {
            panic!("no Edit stack in {entries:?}");
        };
        // The last of two: it moves left, not right.
        let commands: Vec<u32> = sizes
            .iter()
            .filter_map(|e| match e {
                Entry::Item { command, .. } => Some(*command),
                _ => None,
            })
            .collect();
        assert_eq!(
            commands,
            vec![menu::STACK_EARLIER, menu::STACK_TAKE_OUT, menu::STACK_BREAK]
        );
        desk.menu_closed(8, Some(menu::STACK_EARLIER), false, false);
        desk.key(8, Key::Menu);
        desk.menu_closed(8, Some(menu::STACK_TAKE_OUT), false, false);
        desk.key(8, Key::Menu);
        desk.menu_closed(8, Some(menu::STACK_BREAK), false, false);
        let changes: Vec<StackChange> = desk
            .take_reports()
            .into_iter()
            .filter_map(|r| match r {
                WindowReport::Stack {
                    widget_id: 8,
                    change,
                } => Some(change),
                _ => None,
            })
            .collect();
        assert_eq!(
            changes,
            vec![
                StackChange::Move { to: 0 },
                StackChange::TakeOut,
                StackChange::Break
            ]
        );
        desk.key(8, Key::Menu);
        desk.take_effects();
        desk.menu_closed(8, Some(menu::CREATE_STACK), false, false);
        assert!(desk
            .take_effects()
            .contains(&Effect::PickWidget { stack_with: 8 }));
        // A widget in no stack offers Create widget stack, and no Edit stack.
        let (mut plain, _) = placed(96, false);
        plain.key(7, Key::Menu);
        let (_, entries) = menu_of(&plain.take_effects()).unwrap();
        assert!(entries.iter().any(|e| matches!(
            e,
            Entry::Item {
                command: menu::CREATE_STACK,
                ..
            }
        )));
        assert!(!entries
            .iter()
            .any(|e| matches!(e, Entry::Sizes { label, .. } if label == "Edit stack")));
        assert!(matches!(
            entries.last(),
            Some(Entry::Item {
                command: menu::REMOVE,
                ..
            })
        ));
    }

    /// Lifts widget 7 of `desk` and drags it 500 pixels right, onto widget 9.
    fn drag_onto_nine(desk: &mut Desk, now: Instant) {
        let margin = edit_margin(96);
        desk.down(7, (20, 20), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(600));
        desk.moved(7, (20 + margin + 10, 20 + margin));
        desk.moved(7, (20 + margin + 500, 20 + margin));
        desk.up(7, (20 + margin + 500, 20 + margin), Button::Primary);
    }

    /// The clock 7, which allows at most `max_width_dp` across, and widget 9 of 400 by 300 dp
    /// to its right.
    fn desk_of_two(now: Instant, max_width_dp: u32) -> Desk {
        let mut desk = desk(96);
        let clock = clock(false);
        let first = Widget {
            provider: WidgetProvider {
                max_width_dp,
                ..clock.provider.clone()
            },
            ..clock.clone()
        };
        desk.command(WindowCommand::Place(first), now);
        desk.command(
            WindowCommand::Place(Widget {
                widget_id: 9,
                placement: Placement {
                    x: 600,
                    y: 200,
                    width_dp: 400,
                    height_dp: 300,
                    ..clock.placement
                },
                ..clock
            }),
            now,
        );
        desk.take_reports();
        desk.take_effects();
        desk
    }

    #[test]
    fn fr12_a_widget_dropped_on_another_joins_its_stack_or_is_told_why_not() {
        let now = Instant::now();
        let mut desk = desk_of_two(now, 0);
        drag_onto_nine(&mut desk, now);
        let reports = desk.take_reports();
        assert!(
            reports.contains(&WindowReport::Stack {
                widget_id: 7,
                change: StackChange::Join { onto: 9 },
            }),
            "{reports:?}"
        );
        // One that cannot take the other's size stays a plain move, and the user is told.
        let mut desk = desk_of_two(now, 200);
        drag_onto_nine(&mut desk, now);
        let reports = desk.take_reports();
        assert!(!reports
            .iter()
            .any(|r| matches!(r, WindowReport::Stack { .. })));
        assert!(reports
            .iter()
            .any(|r| matches!(r, WindowReport::Placed { widget_id: 7, .. })));
        let (_, entries) = menu_of(&desk.take_effects()).expect("the user is told why");
        assert!(matches!(
            &entries[0],
            Entry::Item { label, .. } if label.contains("400 × 300")
        ));
    }

    fn placed(dpi: u32, reconfigurable: bool) -> (Desk, Instant) {
        let mut desk = desk(dpi);
        let now = Instant::now();
        desk.command(WindowCommand::Place(clock(reconfigurable)), now);
        (desk, now)
    }

    fn pointers(reports: &[WindowReport]) -> Vec<PointerAction> {
        reports
            .iter()
            .filter_map(|r| match r {
                WindowReport::Pointer { action, .. } => Some(*action),
                _ => None,
            })
            .collect()
    }

    fn menu_of(effects: &[Effect]) -> Option<(Anchor, Vec<Entry>)> {
        effects.iter().find_map(|e| match e {
            Effect::Menu {
                anchor, entries, ..
            } => Some((*anchor, entries.clone())),
            _ => None,
        })
    }

    fn frame_of(width: u32, height: u32, rgba: [u8; 4]) -> WidgetFrame {
        WidgetFrame {
            widget_id: 7,
            width,
            height,
            png: crate::png::encode(
                &crate::png::Rgba {
                    width,
                    height,
                    pixels: rgba.repeat((width * height) as usize),
                },
                true,
            ),
        }
    }

    #[test]
    fn fr12_a_widget_window_opens_at_its_placement_sized_in_dp_at_its_monitors_scale() {
        // At a scale of 150% (144 dpi) the window is the widget's size in dp at Android's
        // density there, the same physical size as on any other monitor.
        let (mut desk, _) = placed(144, false);
        let size = clock_size(144);
        assert_eq!(
            size,
            (
                crate::widgets::px_of(180, android_density(144)) as i32,
                crate::widgets::px_of(110, android_density(144)) as i32
            )
        );
        let effects = desk.take_effects();
        assert_eq!(
            effects[0],
            Effect::Open {
                widget_id: 7,
                origin: (100, 200),
                size,
            }
        );
        let reports = desk.take_reports();
        assert_eq!(
            reports,
            vec![WindowReport::Placed {
                widget_id: 7,
                placement: Placement {
                    x: 100,
                    y: 200,
                    width_dp: 180,
                    height_dp: 110,
                    resized: false,
                    stack: None,
                },
                width: size.0 as u32,
                height: size.1 as u32,
                density_dpi: android_density(144),
            }]
        );
        // A window off every monitor comes back into view.
        let mut desk = desk_with_area();
        desk.command(
            WindowCommand::Place(Widget {
                placement: Placement {
                    x: 5000,
                    y: 5000,
                    ..clock(false).placement
                },
                ..clock(false)
            }),
            Instant::now(),
        );
        let window = desk.window(7).unwrap();
        let (w, h) = clock_size(96);
        assert_eq!(window.origin, (1920 - w, 1080 - h));
    }

    fn desk_with_area() -> Desk {
        let mut desk = desk(96);
        desk.set_areas(vec![(0, 0, 1920, 1080)]);
        desk
    }

    #[test]
    fn fr12_a_tap_and_a_drag_on_the_widget_stay_the_widgets() {
        let (mut desk, now) = placed(160, false);
        desk.take_reports();
        desk.down(7, (40, 40), Button::Primary, false, now);
        desk.moved(7, (41, 40));
        desk.up(7, (41, 40), Button::Primary);
        assert_eq!(
            pointers(&desk.take_reports()),
            vec![PointerAction::Down, PointerAction::Move, PointerAction::Up]
        );
        // A drag past the threshold before the hold is the widget's own (a list scrolls): it
        // never lifts the widget, however long it then stays.
        desk.down(7, (40, 40), Button::Primary, false, now);
        desk.moved(7, (40, 80));
        desk.tick(now + Duration::from_secs(2));
        assert!(!desk.window(7).unwrap().editing());
        desk.up(7, (40, 80), Button::Primary);
        assert_eq!(
            pointers(&desk.take_reports()),
            vec![PointerAction::Down, PointerAction::Move, PointerAction::Up]
        );
    }

    #[test]
    fn fr12_a_point_in_the_window_is_the_same_pixel_of_the_widgets_unscaled_frame() {
        // A frame drawn at another size than the window (one from before a resize) is shown
        // from the window's top left corner at its own size, so a press is the same pixel of
        // it, kept inside it.
        let (mut desk, now) = placed(160, false);
        desk.command(WindowCommand::Frame(frame_of(60, 36, [255; 4])), now);
        desk.take_reports();
        desk.down(7, (20, 13), Button::Primary, false, now);
        desk.up(7, (20, 13), Button::Primary);
        desk.down(7, (100, 80), Button::Primary, false, now);
        let reports = desk.take_reports();
        let points: Vec<(f32, f32)> = reports
            .iter()
            .filter_map(|r| match r {
                WindowReport::Pointer {
                    action: PointerAction::Down,
                    x,
                    y,
                    ..
                } => Some((*x, *y)),
                _ => None,
            })
            .collect();
        assert_eq!(points, vec![(20.0, 13.0), (60.0, 36.0)]);
    }

    #[test]
    fn fr12_long_pressing_a_widget_edits_it_like_a_home_screen() {
        let (mut desk, now) = placed(160, true);
        desk.take_effects();
        desk.take_reports();
        let margin = edit_margin(160);
        let (w0, h0) = clock_size(160);

        // A press held still for half a second lifts the widget: Android's press is
        // cancelled, so the long press never clicks, and the window grows by the room for the
        // frame, keeping the widget where it was and as large, and takes the keyboard.
        desk.down(7, (50, 50), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(300));
        assert!(!desk.window(7).unwrap().editing());
        desk.tick(now + Duration::from_millis(500));
        let window = desk.window(7).unwrap();
        assert!(window.editing());
        assert_eq!(window.origin, (100 - margin, 200 - margin));
        assert_eq!(window.size, (w0 + 2 * margin, h0 + 2 * margin));
        // Not lifted: the widget is on the same pixels of the screen, as large as before.
        assert_eq!(window.widget_on_screen(), (100, 200, 100 + w0, 200 + h0));
        assert_eq!(
            pointers(&desk.take_reports()),
            vec![PointerAction::Down, PointerAction::Cancel]
        );
        let effects = desk.take_effects();
        assert!(effects.contains(&Effect::Focus { widget_id: 7 }));

        // Letting go without moving opens the menu under the lifted widget, with Widget
        // settings first, as the widget can be set up again.
        desk.up(7, (50 + margin, 50 + margin), Button::Primary);
        let (anchor, entries) = menu_of(&desk.take_effects()).expect("the menu opens");
        let Anchor::Below((left, top, right, bottom)) = anchor else {
            panic!("the menu opens under the widget, not at {anchor:?}");
        };
        assert!(left < 100 && top < 200 && right > 100 + w0 && bottom > 200 + h0);
        assert!(
            matches!(&entries[0], Entry::Item { command: menu::SETTINGS, label, .. } if label == "Widget settings")
        );
        assert!(matches!(&entries[1], Entry::Sizes { .. }));

        // Choosing Widget settings ends the edit and opens the widget's setup again.
        desk.menu_closed(7, Some(menu::SETTINGS), false, false);
        assert!(!desk.window(7).unwrap().editing());
        assert_eq!(
            desk.take_reports(),
            vec![WindowReport::Reconfigure { widget_id: 7 }]
        );

        // Lifted again, dragging moves it, and letting go ends the edit and tells the service.
        desk.down(7, (50, 50), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(600));
        desk.take_reports();
        desk.moved(7, (50 + margin + 30, 50 + margin + 20));
        desk.up(7, (50 + margin + 30, 50 + margin + 20), Button::Primary);
        let window = desk.window(7).unwrap();
        assert!(!window.editing());
        assert_eq!(window.origin, (130, 220));
        let reports = desk.take_reports();
        assert!(
            matches!(reports.last(), Some(WindowReport::Placed { placement, .. }) if (placement.x, placement.y) == (130, 220)),
            "{reports:?}"
        );
        assert!(
            pointers(&reports).is_empty(),
            "a move is never the widget's: {reports:?}"
        );

        // Lifted again, an edge resizes it within what the widget allows, and letting go
        // ends the edit with the new size in dp.
        desk.down(7, (50, 50), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(600));
        desk.up(7, (50 + margin, 50 + margin), Button::Primary);
        desk.menu_closed(7, None, false, false);
        assert!(
            desk.window(7).unwrap().editing(),
            "a press on it keeps the edit"
        );
        desk.take_reports();
        let size = desk.window(7).unwrap().size;
        let layout = edit_layout(size.0, size.1, 160, 3);
        // The middle of the frame's right side, between its corner brackets.
        let (fx, fy, fw, fh) = layout.frame;
        let handle = ((fx + fw) as i32, (fy + fh / 2.0) as i32);
        assert_eq!(desk.hit(7, handle), Some(Hit::Right));
        desk.down(7, handle, Button::Primary, false, now);
        desk.moved(7, (handle.0 + 60, handle.1));
        desk.up(7, (handle.0 + 60, handle.1), Button::Primary);
        let window = desk.window(7).unwrap();
        assert!(!window.editing());
        assert_eq!(window.size, (w0 + 60, h0));
        let reports = desk.take_reports();
        let wider = dp_of_px(w0 + 60, 160);
        assert!(
            matches!(reports.last(), Some(WindowReport::Placed { placement, width, .. }) if placement.width_dp == wider && *width == (w0 + 60) as u32),
            "{reports:?}"
        );
        assert!(
            pointers(&reports).is_empty(),
            "a resize is never the widget's: {reports:?}"
        );

        // An edge never makes it smaller than the widget allows.
        desk.down(7, (50, 50), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(600));
        let size = desk.window(7).unwrap().size;
        let layout = edit_layout(size.0, size.1, 160, 3);
        let (fx, fy, fw, fh) = layout.frame;
        let handle = ((fx + fw / 2.0) as i32, (fy + fh) as i32);
        desk.up(7, (50 + margin, 50 + margin), Button::Primary);
        desk.menu_closed(7, None, false, false);
        desk.down(7, handle, Button::Primary, false, now);
        desk.moved(7, (handle.0, handle.1 - 500));
        desk.up(7, (handle.0, handle.1 - 500), Button::Primary);
        let smallest = min_window_size(&clock(true).provider, 160);
        assert_eq!(desk.window(7).unwrap().size.1, smallest.1);

        // Esc ends an edit; a press beside the lifted widget ends it too.
        desk.down(7, (50, 50), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(600));
        desk.up(7, (50 + margin, 50 + margin), Button::Primary);
        desk.menu_closed(7, None, false, false);
        desk.key(7, Key::Escape);
        assert!(!desk.window(7).unwrap().editing());
        desk.down(7, (50, 50), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(600));
        desk.up(7, (50 + margin, 50 + margin), Button::Primary);
        desk.menu_closed(7, None, true, false);
        assert!(!desk.window(7).unwrap().editing());
        desk.down(7, (50, 50), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(600));
        desk.up(7, (50 + margin, 50 + margin), Button::Primary);
        desk.menu_closed(7, None, false, false);
        desk.down(7, (1, 1), Button::Primary, false, now);
        assert!(
            !desk.window(7).unwrap().editing(),
            "a press in the room around it ends it"
        );
    }

    #[test]
    fn fr12_a_long_press_anywhere_on_the_widget_edits_it() {
        // Every part of the widget but the edges it is resized by is the widget's, the top
        // right corner too: no button sits there, so a long press there lifts it as anywhere
        // else does.
        let (w0, h0) = clock_size(160);
        for at in [(w0 - 20, 15), (15, 15), (w0 / 2, h0 / 2), (15, h0 - 15)] {
            let (mut desk, now) = placed(160, false);
            assert_eq!(desk.hit(7, at), Some(Hit::Client), "{at:?}");
            desk.down(7, at, Button::Primary, false, now);
            desk.tick(now + HOLD_TO_MOVE);
            assert!(desk.window(7).unwrap().editing(), "{at:?}");
        }
    }

    #[test]
    fn fr12_a_widget_that_cannot_be_set_up_again_has_no_widget_settings() {
        let (mut desk, now) = placed(160, false);
        desk.take_effects();
        desk.down(7, (50, 50), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(500));
        let margin = edit_margin(160);
        desk.up(7, (50 + margin, 50 + margin), Button::Primary);
        let (_, entries) = menu_of(&desk.take_effects()).unwrap();
        assert!(!entries.iter().any(|e| matches!(
            e,
            Entry::Item {
                command: menu::SETTINGS,
                ..
            }
        )));
        assert!(matches!(&entries[0], Entry::Sizes { .. }));
    }

    #[test]
    fn fr12_right_clicking_a_widget_offers_resize_and_remove() {
        let (mut desk, now) = placed(160, false);
        desk.take_effects();
        desk.take_reports();
        desk.down(7, (30, 20), Button::Secondary, false, now);
        let (anchor, entries) =
            menu_of(&desk.take_effects()).expect("a right click opens the menu");
        assert_eq!(anchor, Anchor::At(130, 220));
        assert!(matches!(&entries[0], Entry::Sizes { label, .. } if label == "Resize"));
        assert!(matches!(
            entries.last(),
            Some(Entry::Item {
                command: menu::REMOVE,
                ..
            })
        ));
        assert!(
            pointers(&desk.take_reports()).is_empty(),
            "a right click is not the widget's"
        );
        // Large is one and a half times its default size.
        let Entry::Sizes { sizes, .. } = &entries[0] else {
            unreachable!()
        };
        let large = sizes
            .iter()
            .find_map(|s| match s {
                Entry::Item { command, label, .. } if label.starts_with("Large") => Some(*command),
                _ => None,
            })
            .unwrap();
        desk.menu_closed(7, Some(large), false, false);
        let large_size = window_size(
            &Placement {
                width_dp: 270,
                height_dp: 165,
                ..clock(false).placement
            },
            160,
        );
        assert_eq!(desk.window(7).unwrap().size, large_size);
        assert!(matches!(
            desk.take_reports().last(),
            Some(WindowReport::Placed { placement, .. }) if (placement.width_dp, placement.height_dp) == (270, 165)
        ));
        desk.down(7, (30, 20), Button::Secondary, false, now);
        desk.menu_closed(7, Some(menu::REMOVE), false, false);
        assert_eq!(
            desk.take_reports(),
            vec![WindowReport::Remove { widget_id: 7 }]
        );
        // The window closes once the service says the widget is gone.
        assert!(desk.window(7).is_some());
        desk.command(WindowCommand::Remove(7), now);
        assert!(desk.window(7).is_none());
        assert!(desk
            .take_effects()
            .contains(&Effect::Close { widget_id: 7 }));
    }

    #[test]
    fn fr12_a_widget_window_is_resized_by_its_edges_in_dp_within_what_the_widget_allows() {
        // At 200% (192 dpi) the window's right edge dragged 120 pixels makes the widget that
        // much wider, in dp at Android's density there.
        let (mut desk, now) = placed(192, false);
        desk.take_reports();
        let (w, h) = desk.window(7).unwrap().size;
        assert_eq!((w, h), clock_size(192));
        assert_eq!(desk.hit(7, (w - 1, h / 2)), Some(Hit::Right));
        desk.down(7, (w - 1, h / 2), Button::Primary, false, now);
        desk.moved(7, (w - 1 + 120, h / 2));
        desk.up(7, (w - 1 + 120, h / 2), Button::Primary);
        assert_eq!(desk.window(7).unwrap().size, (w + 120, h));
        let reports = desk.take_reports();
        assert_eq!(
            reports,
            vec![WindowReport::Placed {
                widget_id: 7,
                placement: Placement {
                    x: 100,
                    y: 200,
                    width_dp: dp_of_px(w + 120, 192),
                    height_dp: dp_of_px(h, 192),
                    resized: false,
                    stack: None,
                },
                width: (w + 120) as u32,
                height: h as u32,
                density_dpi: android_density(192),
            }]
        );
        // From the left edge the right edge stays.
        desk.down(7, (0, h / 2), Button::Primary, false, now);
        desk.moved(7, (-60, h / 2));
        desk.up(7, (-60, h / 2), Button::Primary);
        let window = desk.window(7).unwrap();
        assert_eq!((window.origin.0, window.size.0), (40, w + 180));
        // On a monitor of another scale it keeps its size in dp.
        let before = placement_of(40, 200, w + 180, h, 192);
        desk.take_reports();
        desk.scale_changed(7, 96);
        let window = desk.window(7).unwrap();
        assert_eq!(window.size, window_size(&before, 96));
        assert!(matches!(
            desk.take_reports().last(),
            Some(WindowReport::Placed { density_dpi, .. }) if *density_dpi == android_density(96)
        ));
    }

    #[test]
    fn fr12_a_resized_widget_passes_its_size_on_when_the_drag_pauses() {
        // Each size Android is told makes it draw the widget anew, so a size is passed on
        // when the drag pauses on it and when it ends, not at every step of the drag.
        let (mut desk, now) = placed(160, false);
        desk.take_reports();
        let (w, h) = desk.window(7).unwrap().size;
        let placed_widths = |desk: &mut Desk| -> Vec<u32> {
            desk.take_reports()
                .iter()
                .filter_map(|r| match r {
                    WindowReport::Placed { width, .. } => Some(*width),
                    _ => None,
                })
                .collect()
        };
        desk.down(7, (w - 1, h / 2), Button::Primary, false, now);
        desk.moved(7, (w - 1 + 10, h / 2));
        assert!(desk.busy(now), "a resize has a size to pass on");
        desk.tick(now);
        assert!(placed_widths(&mut desk).is_empty(), "not before a pause");
        desk.tick(now + Duration::from_millis(200));
        assert_eq!(placed_widths(&mut desk), vec![(w + 10) as u32]);
        // The next pause is passed on no sooner than a quarter of a second after the last.
        desk.moved(7, (w - 1 + 20, h / 2));
        desk.tick(now + Duration::from_millis(300));
        assert!(placed_widths(&mut desk).is_empty());
        desk.tick(now + Duration::from_millis(460));
        assert_eq!(placed_widths(&mut desk), vec![(w + 20) as u32]);
        // Letting go passes the last size on once that much time has gone by, and its image
        // shows unscaled meanwhile: the window is the new size, the picture too.
        desk.moved(7, (w - 1 + 30, h / 2));
        desk.up(7, (w - 1 + 30, h / 2), Button::Primary);
        assert!(desk.busy(now), "the last size is still to pass on");
        desk.tick(now + Duration::from_millis(800));
        assert_eq!(placed_widths(&mut desk), vec![(w + 30) as u32]);
        assert!(!desk.busy(now + Duration::from_millis(800)));
        let picture = desk.picture(7, now).unwrap();
        assert_eq!((picture.width, picture.height), ((w + 30) as u32, h as u32));
    }

    #[test]
    fn fr12_nothing_is_drawn_over_a_widget_and_the_keyboard_opens_its_menu_under_it() {
        let (mut desk, now) = placed(160, false);
        let (w, h) = clock_size(160);
        desk.command(
            WindowCommand::Frame(frame_of(w as u32, h as u32, [10, 20, 30, 255])),
            now,
        );
        // The pointer over the widget draws nothing over it: the picture is the widget's own.
        desk.entered(7, (w - 20, 15));
        desk.moved(7, (w - 20, 15));
        let picture = desk.picture(7, now).unwrap();
        assert!(picture
            .pixels
            .chunks_exact(4)
            .all(|p| p == [30, 20, 10, 255]));
        // A press in its top right corner is the widget's.
        desk.take_reports();
        desk.down(7, (w - 20, 15), Button::Primary, false, now);
        desk.up(7, (w - 20, 15), Button::Primary);
        assert_eq!(
            pointers(&desk.take_reports()),
            vec![PointerAction::Down, PointerAction::Up]
        );
        // The menu key opens the menu under the widget.
        desk.take_effects();
        desk.key(7, Key::Menu);
        let (anchor, _) = menu_of(&desk.take_effects()).expect("the menu key opens the menu");
        assert_eq!(anchor, Anchor::Below((100, 200, 100 + w, 200 + h)));
    }

    fn placed_at(desk: &Desk) -> Option<(i32, i32, u32, u32)> {
        desk.window(7).map(|w| {
            let p = w.widget.placement;
            (p.x, p.y, p.width_dp, p.height_dp)
        })
    }

    fn reported(reports: &[WindowReport]) -> usize {
        reports
            .iter()
            .filter(|r| matches!(r, WindowReport::Placed { .. }))
            .count()
    }

    /// The menu's Move lifts the widget and the arrows move it; Enter keeps where it went, as
    /// the end of a drag does, and tells the service. The keys that open the menu go to it.
    #[test]
    fn fr18_enter_saves_the_placement_of_a_keyboard_move() {
        let (mut desk, now) = placed(96, false);
        desk.set_areas(vec![(0, 0, 1920, 1040)]);
        desk.command(WindowCommand::Frame(frame_of(4, 4, [1, 2, 3, 255])), now);
        desk.take_reports();
        // Shift+F10 opens the menu; Move is on it.
        let menu_key = key_of(keyboard::Key::F10, true, false).unwrap();
        assert_eq!(menu_key, Key::Menu);
        assert_eq!(key_of(keyboard::Key::F10, false, false), None);
        desk.key(7, menu_key);
        let (_, entries) = menu_of(&desk.take_effects()).expect("Shift+F10 opens the menu");
        assert!(entries.iter().any(|e| matches!(
            e,
            Entry::Item {
                command: menu::MOVE,
                ..
            }
        )));
        desk.menu_closed(7, Some(menu::MOVE), false, false);
        let window = desk.window(7).unwrap();
        assert_eq!(window.keyboard_mode(), Some(KeyboardMode::Move));
        assert!(window.editing(), "it lifts while it is moved");
        assert!(desk
            .take_effects()
            .iter()
            .any(|e| matches!(e, Effect::Focus { widget_id: 7 })));
        let step = px_of_dip(keyboard::MOVE_STEP_DIP, 96);
        desk.key(
            7,
            Key::Arrow {
                arrow: Arrow::Right,
                fine: false,
            },
        );
        desk.key(
            7,
            Key::Arrow {
                arrow: Arrow::Down,
                fine: false,
            },
        );
        // Nothing is kept while it moves.
        assert_eq!(reported(&desk.take_reports()), 0);
        // The menu does not open over the move.
        desk.take_effects();
        desk.key(7, Key::Menu);
        assert!(menu_of(&desk.take_effects()).is_none());
        desk.key(7, Key::Enter);
        let window = desk.window(7).unwrap();
        assert_eq!(window.keyboard_mode(), None);
        assert!(!window.editing());
        assert_eq!(window.origin, (100 + step, 200 + step));
        assert_eq!(reported(&desk.take_reports()), 1);
        assert_eq!(
            placed_at(&desk).map(|p| (p.0, p.1)),
            Some((100 + step, 200 + step))
        );
    }

    /// Esc puts a widget moved or resized with the keyboard back where it was; a resize tells
    /// Android its old size again.
    #[test]
    fn fr18_escape_restores_the_placement_of_a_keyboard_move_and_size() {
        let (mut desk, now) = placed(96, false);
        desk.set_areas(vec![(0, 0, 1920, 1040)]);
        let before = desk.window(7).map(|w| (w.origin, w.size)).unwrap();
        desk.take_reports();
        desk.menu_closed(7, Some(menu::MOVE), false, false);
        for _ in 0..3 {
            desk.key(
                7,
                Key::Arrow {
                    arrow: Arrow::Left,
                    fine: true,
                },
            );
        }
        desk.key(7, Key::Escape);
        let window = desk.window(7).unwrap();
        assert_eq!((window.origin, window.size), before);
        assert!(!window.editing());
        assert_eq!(
            reported(&desk.take_reports()),
            0,
            "a move put back keeps nothing"
        );
        // A keyboard resize passes its size on as it pauses, and Esc tells the old size again.
        desk.menu_closed(7, Some(menu::SIZE), false, false);
        desk.key(
            7,
            Key::Arrow {
                arrow: Arrow::Right,
                fine: false,
            },
        );
        assert!(desk.busy(now));
        let later = Instant::now() + Duration::from_secs(2);
        desk.tick(later);
        assert_eq!(
            reported(&desk.take_reports()),
            1,
            "the new size reaches Android"
        );
        desk.key(7, Key::Escape);
        let window = desk.window(7).unwrap();
        assert_eq!((window.origin, window.size), before);
        assert_eq!(reported(&desk.take_reports()), 1, "the old size goes back");
        assert_eq!(placed_at(&desk), Some((100, 200, 180, 110)));
    }

    #[test]
    fn fr18_shift_f10_and_menu_key_open_the_widget_menu() {
        for (key, shift) in [
            (keyboard::Key::Menu, false),
            (keyboard::Key::F10, true),
            (keyboard::Key::Space, false),
        ] {
            assert_eq!(key_of(key, shift, false), Some(Key::Menu), "{key:?}");
        }
        assert_eq!(key_of(keyboard::Key::Enter, false, false), Some(Key::Enter));
        assert_eq!(
            key_of(keyboard::Key::Up, false, true),
            Some(Key::Arrow {
                arrow: Arrow::Up,
                fine: true
            })
        );
        assert_eq!(key_of(keyboard::Key::Other, true, true), None);
        // Enter opens the menu when nothing is being moved.
        let (mut desk, _) = placed(96, false);
        desk.take_effects();
        desk.key(7, Key::Enter);
        assert!(menu_of(&desk.take_effects()).is_some());
    }

    #[test]
    fn fr12_a_widget_window_shows_a_placeholder_then_its_picture() {
        let (mut desk, now) = placed(160, false);
        let picture = desk.picture(7, now).unwrap();
        let (w, h) = clock_size(160);
        assert_eq!((picture.width, picture.height), (w as u32, h as u32));
        assert!(
            !all_clear(&picture.pixels),
            "the placeholder shows where it is"
        );
        desk.command(WindowCommand::Frame(frame_of(2, 2, [255, 0, 0, 255])), now);
        let picture = desk.picture(7, now).unwrap();
        assert_eq!(&picture.pixels[0..4], &[0, 0, 255, 255]);
        // Its own size, never scaled: beside the 2 x 2 image the window is clear, but still
        // takes the pointer.
        assert_eq!(&picture.pixels[8..12], &[0, 0, 0, 1]);
        // A picture with nothing in it keeps the last that had something.
        desk.command(WindowCommand::Frame(frame_of(2, 2, [0; 4])), now);
        assert_eq!(
            &desk.picture(7, now).unwrap().pixels[0..4],
            &[0, 0, 255, 255]
        );
        // A broken picture is logged, and the window keeps what it had.
        desk.take_effects();
        desk.command(
            WindowCommand::Frame(WidgetFrame {
                widget_id: 7,
                width: 2,
                height: 2,
                png: b"\x89PNG broken".to_vec(),
            }),
            now,
        );
        assert!(matches!(desk.take_effects().as_slice(), [Effect::Log(_)]));
    }

    #[test]
    fn fr12_one_widget_is_edited_at_a_time() {
        let mut desk = desk(160);
        let now = Instant::now();
        desk.command(WindowCommand::Place(clock(false)), now);
        desk.command(
            WindowCommand::Place(Widget {
                widget_id: 8,
                placement: Placement {
                    x: 600,
                    ..clock(false).placement
                },
                ..clock(false)
            }),
            now,
        );
        desk.down(7, (50, 50), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(500));
        let margin = edit_margin(160);
        desk.up(7, (50 + margin, 50 + margin), Button::Primary);
        desk.menu_closed(7, None, false, false);
        assert!(desk.window(7).unwrap().editing());
        desk.down(8, (50, 50), Button::Primary, false, now);
        assert!(!desk.window(7).unwrap().editing());
        // Losing the keyboard to another window ends an edit, but not to its own menu.
        desk.up(8, (50, 50), Button::Primary);
        desk.down(7, (50, 50), Button::Primary, false, now);
        desk.tick(now + Duration::from_millis(500));
        desk.up(7, (50 + margin, 50 + margin), Button::Primary);
        desk.focus(7, false);
        assert!(desk.window(7).unwrap().editing(), "its menu is open");
        desk.menu_closed(7, None, false, false);
        desk.focus(7, false);
        assert!(!desk.window(7).unwrap().editing());
    }

    #[test]
    fn fr12_esc_that_closes_the_widgets_menu_ends_the_edit() {
        let (mut desk, now) = placed(160, true);
        let margin = edit_margin(160);
        let lift = |desk: &mut Desk| {
            desk.down(7, (50, 50), Button::Primary, false, now);
            desk.tick(now + Duration::from_millis(600));
            desk.up(7, (50 + margin, 50 + margin), Button::Primary);
            assert!(desk.window(7).unwrap().editing());
        };

        // Esc on the menu closes it and the frame with it: one Esc leaves nothing of the edit.
        lift(&mut desk);
        desk.menu_closed(7, None, false, true);
        assert!(
            !desk.window(7).unwrap().editing(),
            "a key that closed the menu ends the edit"
        );
        // A press beside it still ends the edit, the key or not.
        lift(&mut desk);
        desk.menu_closed(7, None, true, true);
        assert!(!desk.window(7).unwrap().editing());
        lift(&mut desk);
        desk.menu_closed(7, None, true, false);
        assert!(!desk.window(7).unwrap().editing());
        // A press on the widget that closed the menu keeps the frame.
        lift(&mut desk);
        desk.menu_closed(7, None, false, false);
        assert!(
            desk.window(7).unwrap().editing(),
            "a press on it keeps the edit"
        );
        // A key with nothing edited leaves the widget as it is.
        desk.key(7, Key::Escape);
        assert!(!desk.window(7).unwrap().editing());
        desk.menu_closed(7, None, false, true);
        assert!(!desk.window(7).unwrap().editing());
        // A choice made with the keyboard goes on as a choice: Move starts a keyboard move.
        lift(&mut desk);
        desk.menu_closed(7, Some(menu::MOVE), false, true);
        assert!(desk.window(7).unwrap().editing());
    }

    #[test]
    fn fr12_a_finger_may_wander_a_little_and_still_long_press() {
        let (mut desk, now) = placed(160, false);
        desk.down(7, (50, 50), Button::Primary, true, now);
        // A force click on a trackpad lifts it at once, as holding it would.
        let (mut forced, now) = placed(160, false);
        forced.down(7, (50, 50), Button::Primary, false, now);
        forced.force_press(7);
        assert!(forced.window(7).unwrap().editing());
        // Ten pixels at 160 dpi is past the mouse's threshold (4 device-independent pixels,
        // 7 here), not a finger's (8, 13 here).
        desk.moved(7, (60, 50));
        desk.tick(now + Duration::from_millis(500));
        assert!(desk.window(7).unwrap().editing());
    }
}
