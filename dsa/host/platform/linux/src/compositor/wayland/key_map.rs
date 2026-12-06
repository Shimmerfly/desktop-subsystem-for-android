//! The keyboard to touch map on the task windows: the compositor's side of
//! [`dsa_host_core::key_map_windows::KeyMapWindows`].
//!
//! What the map does with each key and mouse button, the shortcuts (Ctrl+Shift+K, H, E and M),
//! the editor and what shows over the game are core's; this is the Wayland part. The seat
//! hands each key and mouse button of a task window here before the window takes it; a key
//! the map takes never makes text or reaches the app, and its touches go to the guest as
//! multi-touch pointer events in the task's own pixels. The events after which a window can no
//! longer count on hearing a release (the keyboard leaving, a move, a resize or a menu of the
//! desktop's taking the pointer, the pointer leaving with a mapped button down, the window
//! closing) lift the map's touches once.
//!
//! The hints, the editor and the notes are drawn on a subsurface over the window, painted by
//! core with Pango's text, which exists only while something shows on it. It lets the pointer
//! through (an empty input region) except while the editor is open. The touches that come
//! later (a swipe's steps, a repeat's taps) and a note's end are due at the times core says,
//! which the compositor's loop waits for ([`State::key_map_due`]).
//!
//! `dsa key` presses keys in a window through the window manager
//! ([`State::key_map_press_keys`]): through the same map, without its shortcuts, whether or
//! not the window is activated, and without activating it.

use std::collections::HashMap;
use std::time::Instant;

use dsa_host_core::input::InputEvent;
use dsa_host_core::key_map::{KeyMap, MapEnd, Modifiers, ShortcutStyle};
use dsa_host_core::key_map_follow::KeyMapSaver;
use dsa_host_core::key_map_overlay::{paint, TextImage};
use dsa_host_core::key_map_windows::{
    EditorCommand, EditorMenu, Effects, KeyMapWindows, MouseState, TaskFrame,
};
use dsa_host_core::ui_language::UiLanguage;
use dsa_host_core::ui_text::key_map::key_map_text;
use wayland_client::delegate_noop;
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_shm::Format;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::WlSurface;

use super::shm::ShmBuffer;
use super::State;
use crate::compositor::session::log;
use crate::compositor::window_menu::MenuPlace;
use crate::input::pointer::{evdev_button, key_map_button};

/// The subsurface over one window.
struct Overlay {
    surface: WlSurface,
    subsurface: WlSubsurface,
    buffer: Option<ShmBuffer>,
    /// Whether it takes the pointer, for the editor.
    editing: bool,
    /// The window's size and scale it was drawn for.
    drawn_for: ((u32, u32), u32),
}

impl Overlay {
    fn destroy(self) {
        self.subsurface.destroy();
        self.surface.destroy();
    }
}

/// The task windows' maps.
pub struct KeyMaps {
    host: KeyMapWindows<i32>,
    overlays: HashMap<i32, Overlay>,
    saver: Option<KeyMapSaver>,
    /// The overlay the pointer is on while its editor is open, and where, in logical units.
    pointer_on: Option<(i32, (f64, f64))>,
}

impl KeyMaps {
    pub fn new(language: UiLanguage) -> KeyMaps {
        KeyMaps {
            host: KeyMapWindows::new(ShortcutStyle::Control, key_map_text(language)),
            overlays: HashMap::new(),
            saver: None,
            pointer_on: None,
        }
    }
}

delegate_noop!(State: ignore WlRegion);

/// Where task `task_id`'s frame is in its window: the task's size, and the window's pixels it
/// fills (the task is shown from the window's top left corner).
fn frame_of(
    windows: &std::collections::BTreeMap<i32, super::window::Window>,
    task_id: i32,
) -> Option<TaskFrame> {
    let window = windows.get(&task_id)?;
    let (width, height) = window.model.shown;
    Some(TaskFrame {
        task_size: window.model.task,
        in_client: (0.0, 0.0, width as f32, height as f32),
    })
}

impl State {
    /// Keeps the maps the user makes on the game through `saver`.
    pub fn set_key_map_saver(&mut self, saver: KeyMapSaver) {
        self.key_maps.saver = Some(saver);
    }

    /// Does what the map asked for after a call.
    fn key_map_apply(&mut self, out: Effects<i32>) {
        for line in &out.log {
            log(line);
        }
        for event in out.input {
            self.input(InputEvent::Pointer(event));
        }
        // The keys of `dsa key` the map did not take, after its touches.
        for event in out.keys {
            self.input(InputEvent::Key(event));
        }
        if let Some(map) = out.save {
            match &self.key_maps.saver {
                Some(saver) => saver.save(map),
                None => log("key map: the map is not kept: no service to keep it"),
            }
        }
        // The touches the mouse view lifted are out first; then its pointer lock follows.
        for (task_id, on) in out.view_lock {
            self.lock_mouse_view(task_id, on);
        }
        // The window system gives a button's release to the window that saw its press, so
        // the mouse is never taken here.
        for task_id in out.redraw {
            self.key_map_redraw(task_id);
        }
    }

    /// The mouse moved by (`dx`, `dy`) of its own counts while task `task_id`'s window holds
    /// the pointer for the mouse view: the view's touch drags by it.
    pub(crate) fn key_map_view_motion(&mut self, task_id: i32, dx: f32, dy: f32) {
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let out = self.key_maps.host.view_motion(task_id, dx, dy, &frame);
        self.key_map_apply(out);
    }

    /// Task `task_id`'s pointer lock took the mouse's motion from the mouse view (an app took
    /// pointer capture): the view's touch lifts, and the view stays on.
    pub(crate) fn key_map_view_lost(&mut self, task_id: i32) {
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let out = self.key_maps.host.view_lost(task_id, &frame);
        self.key_map_apply(out);
    }

    /// The service's maps, every one the user has.
    pub fn key_map_set_maps(&mut self, maps: &[KeyMap]) {
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let out = self.key_maps.host.set_maps(maps, &frame);
        self.key_map_apply(out);
    }

    /// Task `task_id`'s window of `package` opened.
    pub(crate) fn key_map_opened(&mut self, task_id: i32, package: &str) {
        let out = self.key_maps.host.window_opened(task_id, package, task_id);
        self.key_map_apply(out);
    }

    /// Task `task_id`'s window is closing: its touches lift and its overlay goes.
    pub(crate) fn key_map_closed(&mut self, task_id: i32) {
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let out = self.key_maps.host.window_closed(task_id, &frame);
        for event in out.input {
            self.input(InputEvent::Pointer(event));
        }
        if let Some(overlay) = self.key_maps.overlays.remove(&task_id) {
            overlay.destroy();
        }
        if self
            .key_maps
            .pointer_on
            .is_some_and(|(on, _)| on == task_id)
        {
            self.key_maps.pointer_on = None;
        }
    }

    /// The window can no longer count on hearing the releases of what the map holds.
    pub(crate) fn key_map_ended(&mut self, task_id: i32, why: MapEnd) {
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let out = self.key_maps.host.ended(task_id, why, &frame);
        self.key_map_apply(out);
    }

    /// A text field of the app took the keyboard focus in task `task_id`, or lost it.
    pub(crate) fn key_map_text_field(&mut self, task_id: i32, focused: bool) {
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let out = self.key_maps.host.text_field(task_id, focused, &frame);
        self.key_map_apply(out);
    }

    /// A key of task `task_id`'s window (the guest's key code) went down or up: whether the
    /// map took it.
    pub(crate) fn key_map_key(&mut self, task_id: i32, code: u32, down: bool) -> bool {
        let held = match self.xkb.as_ref() {
            Some(xkb) => Modifiers {
                ctrl: xkb.ctrl(),
                shift: xkb.shift(),
                alt: xkb.alt(),
                meta: xkb.logo(),
            },
            None => Modifiers::default(),
        };
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let (taken, out) =
            self.key_maps
                .host
                .key(task_id, code, down, held, &frame, Instant::now());
        self.key_map_apply(out);
        taken
    }

    /// Keys `dsa key` presses in task `task_id`'s window (`down`), or releases, as the keyboard's
    /// would there: the map touches for a key it takes and sends the others to the app as key
    /// events. Every task window has its map from the moment it opens. Nothing activates the
    /// window. A press (`down`) is answered at once with how the window took it, or that it has
    /// none.
    pub(crate) fn key_map_press_keys(
        &mut self,
        task_id: i32,
        key_codes: &[u32],
        down: bool,
        press_id: u64,
    ) {
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let (outcome, out) =
            self.key_maps
                .host
                .press_keys(task_id, key_codes, down, &frame, Instant::now());
        self.key_map_apply(out);
        if down {
            self.report(
                dsa_host_core::compositor::window_hosts::FromHost::KeysAnswered {
                    task_id,
                    press_id,
                    outcome,
                },
            );
        }
    }

    /// A mouse button (evdev `code`) of task `task_id`'s window went down or up: whether the
    /// map took it. The left button's control needs the window's pointer locked for the mouse
    /// view, which the window's lock says.
    pub(crate) fn key_map_mouse(&mut self, task_id: i32, code: u32, down: bool) -> bool {
        let Some(button) = key_map_button(code) else {
            return false;
        };
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let mouse = MouseState {
            view_has_mouse: self.view_has_mouse(task_id),
            ..MouseState::default()
        };
        let (taken, out) =
            self.key_maps
                .host
                .mouse(task_id, button, down, mouse, &frame, Instant::now());
        self.key_map_apply(out);
        taken
    }

    /// Whether the map holds a mouse button on task `task_id`'s window.
    pub(crate) fn key_map_holds_mouse(&self, task_id: i32) -> bool {
        self.key_maps.host.holds_mouse(task_id)
    }

    /// The window menu's Key mapping: opens the editor over the window, or closes it and keeps
    /// what it made.
    pub(crate) fn key_map_toggle_editor(&mut self, task_id: i32) {
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let out = self
            .key_maps
            .host
            .toggle_editor(task_id, true, &frame, Instant::now());
        self.key_map_apply(out);
    }

    /// A command of the editor's menu was chosen.
    pub(crate) fn key_map_editor_command(
        &mut self,
        task_id: i32,
        menu: &EditorMenu,
        command: EditorCommand,
    ) {
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let out = self
            .key_maps
            .host
            .editor_command(task_id, menu, command, &frame, Instant::now());
        self.key_map_apply(out);
    }

    /// When the map next has something to do on any window.
    pub fn key_map_due(&self) -> Option<Instant> {
        self.key_maps
            .host
            .windows()
            .into_iter()
            .filter_map(|task_id| self.key_maps.host.due(task_id))
            .min()
    }

    /// Does what is due at `now`.
    pub(crate) fn key_map_tick(&mut self, now: Instant) {
        for task_id in self.key_maps.host.windows() {
            if self.key_maps.host.due(task_id).is_none_or(|due| due > now) {
                continue;
            }
            let windows = &self.windows;
            let frame = |task_id: i32| frame_of(windows, task_id);
            let out = self.key_maps.host.tick(task_id, &frame, now);
            self.key_map_apply(out);
        }
    }

    /// The window was drawn: an overlay over it follows its size and scale.
    pub(crate) fn key_map_follow_window(&mut self, task_id: i32) {
        let Some(overlay) = self.key_maps.overlays.get(&task_id) else {
            return;
        };
        let Some(window) = self.windows.get(&task_id) else {
            return;
        };
        if overlay.drawn_for != (window.model.shown, window.model.scale) {
            self.key_map_redraw(task_id);
        }
    }

    /// Draws the overlay over task `task_id`'s window as it is now, makes it, or takes it
    /// away when nothing shows.
    pub(crate) fn key_map_redraw(&mut self, task_id: i32) {
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let scene = match windows.get(&task_id) {
            // A window in picture-in-picture shows only the app.
            Some(window) if window.pip.is_none() => {
                self.key_maps.host.scene(task_id, &frame, Instant::now())
            }
            _ => None,
        };
        let Some(scene) = scene else {
            if let Some(overlay) = self.key_maps.overlays.remove(&task_id) {
                overlay.destroy();
            }
            return;
        };
        let Some(subcompositor) = self.subcompositor.clone() else {
            return;
        };
        let Some(window) = self.windows.get(&task_id) else {
            return;
        };
        let size = (window.model.shown.0.max(1), window.model.shown.1.max(1));
        let scale = window.model.scale.max(1);
        let parent = window.surface.clone();
        let text = self.text.as_ref();
        let pixels = paint(&scene, size, scale as f32, &mut |words, px, bold, width| {
            let coverage = text?.paragraph(words, f64::from(px), width, bold)?;
            Some(TextImage {
                width: coverage.width,
                height: coverage.height,
                alpha: coverage.alpha,
            })
        });
        if !self.key_maps.overlays.contains_key(&task_id) {
            // The overlay's surface carries no task: a press on it is the editor's, never the
            // app's.
            let surface = self.compositor.create_surface(&self.qh, -1);
            let subsurface = subcompositor.get_subsurface(&surface, &parent, &self.qh, ());
            // Drawn on its own, whenever it changes, without waiting for the window's frame.
            subsurface.set_desync();
            subsurface.set_position(0, 0);
            self.key_maps.overlays.insert(
                task_id,
                Overlay {
                    surface,
                    subsurface,
                    buffer: None,
                    editing: true,
                    drawn_for: ((0, 0), 0),
                },
            );
        }
        let (compositor, shm, qh) = (self.compositor.clone(), self.shm.clone(), self.qh.clone());
        let Some(overlay) = self.key_maps.overlays.get_mut(&task_id) else {
            return;
        };
        if overlay.editing != scene.editing || overlay.drawn_for.0 == (0, 0) {
            if scene.editing {
                overlay.surface.set_input_region(None);
            } else {
                // The pointer goes through to the game.
                let region = compositor.create_region(&qh, ());
                overlay.surface.set_input_region(Some(&region));
                region.destroy();
            }
            overlay.editing = scene.editing;
        }
        let reuse = overlay
            .buffer
            .as_ref()
            .is_some_and(|buffer| buffer.size == size && !buffer.is_busy());
        if !reuse {
            overlay.buffer = match ShmBuffer::with_format(&shm, &qh, size, Format::Argb8888) {
                Ok(buffer) => Some(buffer),
                Err(why) => {
                    log(&format!("key map: cannot draw over the game: {why}"));
                    None
                }
            };
        }
        let Some(buffer) = overlay.buffer.as_mut() else {
            return;
        };
        buffer.write(&pixels);
        buffer.set_busy();
        overlay.surface.set_buffer_scale(scale as i32);
        overlay.surface.attach(Some(&buffer.buffer), 0, 0);
        overlay
            .surface
            .damage_buffer(0, 0, size.0 as i32, size.1 as i32);
        overlay.surface.commit();
        overlay.drawn_for = (size, scale);
    }

    /// The window whose overlay `surface` is, while it takes the pointer.
    pub(crate) fn key_map_overlay_of(&self, surface: &WlSurface) -> Option<i32> {
        self.key_maps
            .overlays
            .iter()
            .find(|(_, overlay)| &overlay.surface == surface)
            .map(|(task_id, _)| *task_id)
    }

    /// The pointer came onto, or moved on, the editor over task `task_id`'s window, at
    /// `position` (logical units).
    pub(crate) fn key_map_pointer(&mut self, task_id: i32, position: (f64, f64)) {
        self.key_maps.pointer_on = Some((task_id, position));
        let Some(point) = self
            .windows
            .get(&task_id)
            .map(|window| window.model.point_to_pixels(position))
        else {
            return;
        };
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        let out = self
            .key_maps
            .host
            .editor_drag(task_id, (point.0 as f32, point.1 as f32), &frame);
        self.key_map_apply(out);
    }

    /// The pointer left the editor.
    pub(crate) fn key_map_pointer_left(&mut self) {
        if let Some((task_id, _)) = self.key_maps.pointer_on.take() {
            self.key_maps.host.editor_release(task_id);
        }
    }

    /// Whether the pointer is on an editor.
    pub(crate) fn key_map_has_pointer(&self) -> bool {
        self.key_maps.pointer_on.is_some()
    }

    /// The editor the pointer is on, and where (logical units).
    pub(crate) fn key_maps_pointer_on(&self) -> Option<(i32, (f64, f64))> {
        self.key_maps.pointer_on
    }

    /// A button (evdev `code`) went down or up on the editor the pointer is on, from the
    /// press `serial`: the left button selects and drags, the right one opens the editor's
    /// menu, and the others are given to the selected control.
    pub(crate) fn key_map_button(&mut self, serial: u32, code: u32, down: bool) {
        let Some((task_id, position)) = self.key_maps.pointer_on else {
            return;
        };
        let Some(point) = self
            .windows
            .get(&task_id)
            .map(|window| window.model.point_to_pixels(position))
        else {
            return;
        };
        let point = (point.0 as f32, point.1 as f32);
        let windows = &self.windows;
        let frame = |task_id: i32| frame_of(windows, task_id);
        match (code, down) {
            (evdev_button::LEFT, true) => {
                let (_, out) = self.key_maps.host.editor_press(task_id, point, &frame);
                self.key_map_apply(out);
            }
            (evdev_button::LEFT, false) => self.key_maps.host.editor_release(task_id),
            (evdev_button::RIGHT, false) => {
                let Some(menu) = self.key_maps.host.editor_menu(task_id, point, &frame) else {
                    return;
                };
                let place = MenuPlace::At(position.0 as i32, position.1 as i32);
                if !self.open_editor_menu(task_id, menu, place, serial) {
                    log("key map: the editor's menu cannot be drawn without Pango");
                }
            }
            (code, true) => {
                if let Some(button) = key_map_button(code) {
                    let out = self.key_maps.host.editor_button(task_id, button);
                    self.key_map_apply(out);
                }
            }
            _ => {}
        }
    }
}
