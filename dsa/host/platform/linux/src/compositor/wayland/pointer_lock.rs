//! The pointer lock of a task window on Linux: the desktop's protocols behind
//! `dsa_host_core::pointer_lock`, which decides when the window locks the pointer.
//!
//! While the pointer is locked the window holds it in place on its surface
//! (`zwp_pointer_constraints_v1.lock_pointer`, which the desktop activates while the pointer is
//! over the window, so it never leaves it), hides it (`wl_pointer.set_cursor` with no surface),
//! and reads the mouse's own motion (`zwp_relative_pointer_v1.relative_motion`, the unaccelerated
//! deltas). Its buttons and wheel still come as `wl_pointer` events, which go to the app's
//! capture instead of the window. Both objects are made when the lock begins and destroyed when
//! it ends, so no relative motion reaches the window otherwise.
//!
//! The key map's mouse view locks the pointer the same way while no app holds capture: its
//! motion then goes to the key map, which drags a touch by it, and the buttons the map works
//! still touch the game.

use dsa_host_core::input::PointerMapper;
use dsa_host_core::key_map::MapEnd;
use dsa_host_core::pointer_lock::{LockStep, PointerLock, RawMouse};
use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
    zwp_pointer_constraints_v1::{self, ZwpPointerConstraintsV1},
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};

use super::State;

/// What holds the pointer for one window while it is locked.
pub struct HeldPointer {
    locked: ZwpLockedPointerV1,
    relative: ZwpRelativePointerV1,
}

impl State {
    /// The window whose pointer is locked now, if any.
    pub(crate) fn locked_task(&self) -> Option<i32> {
        self.windows
            .iter()
            .find(|(_, window)| window.lock.locked())
            .map(|(task_id, _)| *task_id)
    }

    /// Whether a view of the task's app holds pointer capture now, as the guest says.
    pub(crate) fn pointer_capture(&mut self, task_id: i32, captured: bool) {
        self.lock_step(task_id, |lock, mapper| lock.guest_capture(captured, mapper));
    }

    /// The task's window became the active one, or stopped being it.
    pub(crate) fn lock_focus(&mut self, task_id: i32, active: bool) {
        self.lock_step(task_id, |lock, mapper| lock.focus(active, mapper));
    }

    /// The key map's mouse view of the task's window turned on or off: the pointer is locked
    /// for it while no app holds capture.
    pub(crate) fn lock_mouse_view(&mut self, task_id: i32, on: bool) {
        self.lock_step(task_id, |lock, mapper| lock.mouse_view(on, mapper));
    }

    /// Whether the task's window holds the pointer for the key map's mouse view now.
    pub(crate) fn view_has_mouse(&self, task_id: i32) -> bool {
        self.windows
            .get(&task_id)
            .is_some_and(|window| window.lock.view_has_mouse())
    }

    /// The task's window was minimized (the desktop suspended it), or shown again. The key
    /// map's mouse view turns off with it, and its touches lift.
    pub(crate) fn lock_shown(&mut self, task_id: i32, shown: bool) {
        self.lock_step(task_id, |lock, mapper| lock.minimized(!shown, mapper));
        if !shown {
            self.key_map_ended(task_id, MapEnd::Minimized);
        }
    }

    /// The user asked the task's window to close: a pointer capture it held the pointer for
    /// is let go, and the pointer is free until the app takes capture again, as it may when
    /// the window stays open.
    pub(crate) fn lock_close_requested(&mut self, task_id: i32) {
        self.lock_step(task_id, |lock, mapper| lock.close_requested(mapper));
    }

    /// The task's window is gone: a pointer capture it held the pointer for is let go.
    pub(crate) fn lock_closed(&mut self, task_id: i32) {
        self.lock_step(task_id, |lock, mapper| lock.closed(mapper));
    }

    /// The mouse while the task's window holds the pointer: to the app's capture, or its
    /// motion to the key map's mouse view.
    pub(crate) fn locked_raw(&mut self, task_id: i32, report: RawMouse) {
        let Some(window) = self.windows.get_mut(&task_id) else {
            return;
        };
        let events = window.lock.raw(report);
        let motion = window.lock.view_motion(&report);
        for event in events {
            self.input(event);
        }
        if let Some((dx, dy)) = motion {
            self.key_map_view_motion(task_id, dx, dy);
        }
    }

    /// Hides the pointer over a locked window again, after it entered the window anew.
    pub(crate) fn hide_locked_pointer(&self) {
        if let Some(pointer) = &self.pointer {
            pointer.set_cursor(self.seat_state.enter_serial, None, 0, 0);
        }
    }

    /// Takes a step of the window's pointer lock, sends what it sends Android, and holds or
    /// lets go of the pointer as it asks.
    fn lock_step(
        &mut self,
        task_id: i32,
        step: impl FnOnce(&mut PointerLock, &mut PointerMapper) -> LockStep,
    ) {
        let Some(window) = self.windows.get_mut(&task_id) else {
            return;
        };
        let step = step(&mut window.lock, &mut window.pointer);
        for event in step.send {
            self.input(event);
        }
        match step.lock {
            Some(true) => self.hold_pointer(task_id),
            Some(false) => self.free_pointer(task_id),
            None => {}
        }
        // The app took the mouse's motion from the key map's mouse view (or the lock ended):
        // its touch lifts.
        if step.view_lost {
            self.key_map_view_lost(task_id);
        }
    }

    fn hold_pointer(&mut self, task_id: i32) {
        let (Some(constraints), Some(relatives), Some(pointer)) = (
            &self.pointer_constraints,
            &self.relative_pointers,
            &self.pointer,
        ) else {
            crate::compositor::session::log(
                "the desktop offers no pointer lock (zwp_pointer_constraints_v1 and \
                 zwp_relative_pointer_manager_v1): a game that holds the pointer gets no motion",
            );
            return;
        };
        let Some(window) = self.windows.get_mut(&task_id) else {
            return;
        };
        let locked = constraints.lock_pointer(
            &window.surface,
            pointer,
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &self.qh,
            task_id,
        );
        let relative = relatives.get_relative_pointer(pointer, &self.qh, task_id);
        if let Some(old) = window.held.replace(HeldPointer { locked, relative }) {
            old.locked.destroy();
            old.relative.destroy();
        }
        pointer.set_cursor(self.seat_state.enter_serial, None, 0, 0);
        self.seat_state.reset_shape();
    }

    fn free_pointer(&mut self, task_id: i32) {
        let held = self
            .windows
            .get_mut(&task_id)
            .and_then(|window| window.held.take());
        if let Some(held) = held {
            held.locked.destroy();
            held.relative.destroy();
        }
        // The pointer shows again where it is.
        self.seat_state.reset_shape();
        if self.seat_state.pointer_focus == Some(task_id) {
            self.set_shape(Shape::Default);
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, i32> for State {
    fn event(
        state: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        task_id: &i32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(report) = captured_motion(&event) {
            state.locked_raw(*task_id, report);
        }
    }
}

/// The mouse's motion in a relative pointer event: the unaccelerated deltas (`dx_unaccel`,
/// `dy_unaccel`), the counts the mouse itself reported, as Android gives a captured mouse's.
/// The accelerated ones (`dx`, `dy`) carry the desktop's pointer speed and acceleration, which
/// a game turning its view by the mouse must not get.
pub(crate) fn captured_motion(event: &zwp_relative_pointer_v1::Event) -> Option<RawMouse> {
    match event {
        zwp_relative_pointer_v1::Event::RelativeMotion {
            dx_unaccel,
            dy_unaccel,
            ..
        } => Some(RawMouse {
            dx: *dx_unaccel as f32,
            dy: *dy_unaccel as f32,
            ..RawMouse::default()
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr5_captured_motion_on_linux_is_the_unaccelerated_delta() {
        // The desktop accelerated a 3, -2 count motion to 7.5, -5: the app gets the counts.
        let event = zwp_relative_pointer_v1::Event::RelativeMotion {
            utime_hi: 0,
            utime_lo: 16_000,
            dx: 7.5,
            dy: -5.0,
            dx_unaccel: 3.0,
            dy_unaccel: -2.0,
        };
        let report = captured_motion(&event).expect("a motion");
        assert_eq!((report.dx, report.dy), (3.0, -2.0));
        // Only motion: no button and no wheel.
        assert_eq!((report.pressed, report.released), (0, 0));
        assert_eq!(report.wheel, (0.0, 0.0));
    }
}

impl Dispatch<ZwpLockedPointerV1, i32> for State {
    fn event(
        _: &mut Self,
        _: &ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        _: &i32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // The desktop activates the lock while the pointer is over the window and lifts it
        // when it is not (`locked`, `unlocked`); the lock persists until the window lets go,
        // so nothing needs doing on either.
        let _ = event;
    }
}

delegate_noop!(State: ignore ZwpPointerConstraintsV1);
delegate_noop!(State: ignore ZwpRelativePointerManagerV1);
