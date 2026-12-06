//! Pointer lock: a task window that hides the pointer over itself, keeps it inside its client
//! area, and reads the mouse's own motion instead of the pointer's place.
//!
//! The window locks the pointer for a reason ([`LockReason`]). One is an app's pointer capture:
//! a view of the task's app called `View.requestPointerCapture`, as a first person game does to
//! turn its view with the mouse, and Android granted it. The guest says so, and the window
//! manager passes it on to the window ([`PointerLock::guest_capture`]). The other is the key
//! map's mouse view control, which turns the mouse's motion into a drag of a touch for a game
//! that only takes touch ([`PointerLock::mouse_view`]). The app's own capture goes first while
//! both hold: the motion is then the app's, and the mouse view has none until the app lets go
//! ([`LockStep::view_lost`], [`PointerLock::view_motion`]).
//!
//! [`PointerLock`] decides, for one window, whether the pointer is locked: while a reason holds,
//! the window is the active one, it is not minimized and it has not closed. While it is locked,
//! the mouse goes to Android as [`CapturedPointer`]s made from the mouse's raw motion, buttons
//! and wheel ([`PointerLock::raw`]), and none of the window's ordinary pointer events go out
//! ([`PointerLock::passes_pointer`]). When the window loses the focus, is minimized or closes
//! while the app holds capture, Android is asked to end it ([`CaptureInput::Release`]), so the
//! app is told and the user always gets the pointer back.
//!
//! Each step returns a [`LockStep`]: whether the platform locks or unlocks the pointer now, and
//! what to send Android. The platform supplies only the system's calls: hiding the pointer,
//! confining it to the client area (again after the window moves or changes size while it is
//! locked), and reading the mouse's raw motion only while it is locked. Nothing here names a
//! window system.

use std::collections::BTreeSet;

use crate::input::{CaptureInput, CapturedPointer, InputEvent, MouseButton, PointerMapper};

/// Why a window locks the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LockReason {
    /// A view of the task's app holds pointer capture in Android. It goes before any other
    /// reason: while it holds, the mouse is the app's.
    AppCapture,
    /// The key map's mouse view is on: the mouse's motion drags a touch in its area.
    MouseView,
}

/// What the mouse did, as the window system reads it from the device itself while the pointer
/// is locked: the motion without the system's pointer acceleration, the buttons that went down
/// and up, and the wheel. A report may carry several at once.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RawMouse {
    /// The motion in the mouse's own counts: positive `dx` to the right, positive `dy` toward
    /// the user.
    pub dx: f32,
    pub dy: f32,
    /// The buttons that went down in this report, as bits of [`crate::input::buttons`].
    pub pressed: u32,
    /// The buttons that went up in this report.
    pub released: u32,
    /// The wheel's turn in notches, a part of a notch as it comes: (horizontal, vertical),
    /// positive to the right and away from the user (up).
    pub wheel: (f32, f32),
}

impl RawMouse {
    /// A report of `button` going down or up.
    pub fn button(button: MouseButton, down: bool) -> RawMouse {
        let bit = button.bit();
        RawMouse {
            pressed: if down { bit } else { 0 },
            released: if down { 0 } else { bit },
            ..RawMouse::default()
        }
    }
}

/// What a step of the lock asks of the platform.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LockStep {
    /// `Some(true)`: hide the pointer over the window, confine it to the client area and start
    /// reading the mouse's raw motion. `Some(false)`: the reverse. `None`: as it is.
    pub lock: Option<bool>,
    /// What to send Android, in order.
    pub send: Vec<InputEvent>,
    /// The mouse view had the mouse's motion before this step and has it no longer (the app
    /// took capture, or the lock ended): the key map lifts the mouse view's touch, which the
    /// next motion it gets presses again.
    pub view_lost: bool,
}

/// One task window's pointer lock.
#[derive(Debug, Clone)]
pub struct PointerLock {
    task_id: i32,
    reasons: BTreeSet<LockReason>,
    /// Whether the window is the active one, which takes the keyboard and the mouse.
    active: bool,
    /// Whether the window is minimized.
    minimized: bool,
    /// Whether the user asked the window to close, and the app's capture was let go for it:
    /// the pointer stays free until the guest says the app took capture again, as it may when
    /// the window stays open because its task did not end.
    close_asked: bool,
    /// Whether the window is gone. Nothing locks it again.
    closed: bool,
    /// Whether the pointer is locked now, as the last step told the platform.
    locked: bool,
    /// The buttons held, as the captured mouse last went to Android.
    buttons: u32,
}

impl PointerLock {
    /// The lock of the window of task `task_id`, which opens active or not.
    pub fn new(task_id: i32, active: bool) -> PointerLock {
        PointerLock {
            task_id,
            reasons: BTreeSet::new(),
            active,
            minimized: false,
            close_asked: false,
            closed: false,
            locked: false,
            buttons: 0,
        }
    }

    /// Whether the pointer is locked now.
    pub fn locked(&self) -> bool {
        self.locked
    }

    /// Whether the window is the active one, as it was last told.
    pub fn active(&self) -> bool {
        self.active
    }

    /// Whether the window's ordinary pointer events (the mouse's place, its buttons and the
    /// wheel over the window) go to Android: not while the pointer is locked, when the mouse
    /// goes as [`CapturedPointer`]s instead. Touch and pen are not the mouse and always go.
    pub fn passes_pointer(&self) -> bool {
        !self.locked
    }

    /// The reason that has the mouse now: the first that holds.
    pub fn owner(&self) -> Option<LockReason> {
        self.reasons.iter().next().copied()
    }

    /// The guest says a view of the task's app holds pointer capture now (`captured`), or no
    /// longer does. `mapper` is the window's pointer state: a lock that begins ends the mouse's
    /// press and hover there first.
    pub fn guest_capture(&mut self, captured: bool, mapper: &mut PointerMapper) -> LockStep {
        self.step(mapper, |lock, mapper| {
            if captured {
                // A capture the app takes after a close request is a new one: the window
                // stayed.
                lock.close_asked = false;
                lock.reasons.insert(LockReason::AppCapture);
            } else {
                lock.reasons.remove(&LockReason::AppCapture);
                // The app let go: the buttons it held are no longer its, whatever has the
                // mouse next.
                if lock.locked {
                    lock.buttons = 0;
                }
            }
            lock.settle(mapper)
        })
    }

    /// The key map's mouse view turned on (`on`) or off. While it is on and no app holds
    /// capture, the pointer is locked and the mouse's motion is the mouse view's
    /// ([`PointerLock::view_motion`]).
    pub fn mouse_view(&mut self, on: bool, mapper: &mut PointerMapper) -> LockStep {
        self.step(mapper, |lock, mapper| {
            if on {
                lock.reasons.insert(LockReason::MouseView);
            } else {
                lock.reasons.remove(&LockReason::MouseView);
            }
            lock.settle(mapper)
        })
    }

    /// The window became the active one (`active`), or another window did: another window
    /// clicked, the task switcher, the system's key. Losing it lets go of an app's capture.
    pub fn focus(&mut self, active: bool, mapper: &mut PointerMapper) -> LockStep {
        if self.active == active {
            return LockStep::default();
        }
        self.step(mapper, |lock, mapper| {
            lock.active = active;
            let mut step = lock.settle(mapper);
            if !active {
                lock.release_app_capture(&mut step);
            }
            step
        })
    }

    /// The window was minimized (`minimized`), or shown again. Minimizing lets go of an app's
    /// capture.
    pub fn minimized(&mut self, minimized: bool, mapper: &mut PointerMapper) -> LockStep {
        if self.minimized == minimized {
            return LockStep::default();
        }
        self.step(mapper, |lock, mapper| {
            lock.minimized = minimized;
            let mut step = lock.settle(mapper);
            if minimized {
                lock.release_app_capture(&mut step);
            }
            step
        })
    }

    /// The user asked the window to close (its close button, Alt+F4, the system's close). An
    /// app's capture is let go and the pointer is freed, but only until the app takes capture
    /// again: Android may not end the task, and then the window stays open as it was.
    pub fn close_requested(&mut self, mapper: &mut PointerMapper) -> LockStep {
        if self.closed {
            return LockStep::default();
        }
        self.step(mapper, |lock, mapper| {
            lock.close_asked = true;
            let mut step = lock.settle(mapper);
            lock.release_app_capture(&mut step);
            step
        })
    }

    /// The window is gone (destroyed, or its task ended). An app's capture is let go, and the
    /// pointer is unlocked for good.
    pub fn closed(&mut self, mapper: &mut PointerMapper) -> LockStep {
        if self.closed {
            return LockStep::default();
        }
        self.step(mapper, |lock, mapper| {
            let asked = lock.close_asked;
            lock.closed = true;
            let mut step = lock.settle(mapper);
            // A capture already let go for the close request is not let go twice.
            if !asked {
                lock.release_app_capture(&mut step);
            }
            step
        })
    }

    /// Whether the mouse view has the mouse's motion now: the pointer is locked, and for it.
    pub fn view_has_mouse(&self) -> bool {
        self.locked && self.owner() == Some(LockReason::MouseView)
    }

    /// The motion of the mouse's raw report that the mouse view drags its touch by, in the
    /// mouse's own counts: `None` unless the mouse view has the mouse, or for a report that
    /// did not move. Its buttons and wheel are not the mouse view's.
    pub fn view_motion(&self, report: &RawMouse) -> Option<(f32, f32)> {
        if !self.view_has_mouse() {
            return None;
        }
        let finite = |value: f32| if value.is_finite() { value } else { 0.0 };
        let (dx, dy) = (finite(report.dx), finite(report.dy));
        (dx != 0.0 || dy != 0.0).then_some((dx, dy))
    }

    /// Runs one change of the lock, and says whether the mouse view lost the mouse by it.
    fn step(
        &mut self,
        mapper: &mut PointerMapper,
        change: impl FnOnce(&mut PointerLock, &mut PointerMapper) -> LockStep,
    ) -> LockStep {
        let had = self.view_has_mouse();
        let mut step = change(self, mapper);
        step.view_lost = had && !self.view_has_mouse();
        step
    }

    /// What the mouse's raw report comes to: while the pointer is locked for an app's capture,
    /// one [`CapturedPointer`] with its motion, the buttons held after it and its wheel (two
    /// when a button went both down and up in one report, so Android sees the click); nothing
    /// while it is not locked, or for a report that moved, pressed and turned nothing.
    pub fn raw(&mut self, report: RawMouse) -> Vec<InputEvent> {
        if !self.locked || self.owner() != Some(LockReason::AppCapture) {
            return Vec::new();
        }
        let finite = |value: f32| if value.is_finite() { value } else { 0.0 };
        let (dx, dy) = (finite(report.dx), finite(report.dy));
        let (scroll_x, scroll_y) = (finite(report.wheel.0), finite(report.wheel.1));
        let mut events = Vec::new();
        let clicked = report.pressed & report.released & !self.buttons;
        let after_press = (self.buttons | report.pressed) & !(report.released & !clicked);
        let moved = dx != 0.0 || dy != 0.0;
        let turned = scroll_x != 0.0 || scroll_y != 0.0;
        if moved || turned || after_press != self.buttons {
            self.buttons = after_press;
            events.push(self.captured(dx, dy, scroll_x, scroll_y));
        }
        if clicked != 0 {
            // A button that went down and up within one report: its release comes after the
            // press, so the app sees a click and not nothing.
            self.buttons &= !clicked;
            events.push(self.captured(0.0, 0.0, 0.0, 0.0));
        }
        events
    }

    fn captured(&self, dx: f32, dy: f32, scroll_x: f32, scroll_y: f32) -> InputEvent {
        InputEvent::Capture(CaptureInput::Pointer(CapturedPointer {
            task_id: self.task_id,
            dx,
            dy,
            buttons: self.buttons,
            scroll_x,
            scroll_y,
        }))
    }

    /// Asks Android to end the app's capture, when the app holds one. The window takes no
    /// capture back until the guest says the app holds one again.
    fn release_app_capture(&mut self, step: &mut LockStep) {
        if self.reasons.contains(&LockReason::AppCapture) {
            step.send.push(InputEvent::Capture(CaptureInput::Release {
                task_id: self.task_id,
            }));
        }
    }

    /// Locks or unlocks the pointer as the reasons and the window's state now say.
    fn settle(&mut self, mapper: &mut PointerMapper) -> LockStep {
        let wanted = !self.reasons.is_empty()
            && self.active
            && !self.minimized
            && !self.close_asked
            && !self.closed;
        let mut step = LockStep::default();
        if wanted == self.locked {
            return step;
        }
        self.locked = wanted;
        step.lock = Some(wanted);
        if wanted {
            // The mouse stops being a pointer in Android: what it held there ends first.
            step.send
                .extend(mapper.end_mouse().into_iter().map(InputEvent::Pointer));
        } else if self.buttons != 0 {
            // Buttons still held when the lock ends are let go, so the app keeps none down.
            self.buttons = 0;
            if self.reasons.contains(&LockReason::AppCapture) {
                step.send.push(self.captured(0.0, 0.0, 0.0, 0.0));
            }
        }
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{buttons, PointerAction, WindowGeometry, WindowInput};

    fn mapper() -> PointerMapper {
        PointerMapper::new(7)
    }

    fn captured(event: &InputEvent) -> CapturedPointer {
        match event {
            InputEvent::Capture(CaptureInput::Pointer(pointer)) => *pointer,
            other => panic!("expected a captured mouse, got {other:?}"),
        }
    }

    fn released(step: &LockStep) -> bool {
        step.send
            .contains(&InputEvent::Capture(CaptureInput::Release { task_id: 7 }))
    }

    #[test]
    fn fr5_pointer_capture_hides_the_cursor_and_sends_relative_motion() {
        let mut mouse = mapper();
        let geometry = WindowGeometry::one_to_one((800, 600), (800, 600));
        // The mouse hovers over the window when the app takes capture.
        mouse.handle(
            WindowInput::MouseMove {
                position: (100.0, 100.0),
            },
            geometry,
        );
        let mut lock = PointerLock::new(7, true);
        assert!(lock.passes_pointer());
        let step = lock.guest_capture(true, &mut mouse);
        // The pointer is hidden and held, and its hover in Android ends.
        assert_eq!(step.lock, Some(true));
        assert!(matches!(
            step.send.as_slice(),
            [InputEvent::Pointer(event)] if event.action == PointerAction::HoverExit
        ));
        assert!(lock.locked());
        assert!(!lock.passes_pointer());
        // The mouse's own motion goes as it is, with no pointer place.
        let moved = lock.raw(RawMouse {
            dx: 12.0,
            dy: -3.0,
            ..RawMouse::default()
        });
        assert_eq!(
            moved.iter().map(captured).collect::<Vec<_>>(),
            vec![CapturedPointer {
                task_id: 7,
                dx: 12.0,
                dy: -3.0,
                buttons: 0,
                scroll_x: 0.0,
                scroll_y: 0.0,
            }]
        );
        // Buttons and the wheel go captured too, a part of a notch as it comes.
        let pressed = lock.raw(RawMouse::button(MouseButton::Left, true));
        assert_eq!(captured(&pressed[0]).buttons, buttons::PRIMARY);
        let turned = lock.raw(RawMouse {
            wheel: (0.0, -0.5),
            ..RawMouse::default()
        });
        let turned = captured(&turned[0]);
        assert_eq!((turned.scroll_y, turned.buttons), (-0.5, buttons::PRIMARY));
        let up = lock.raw(RawMouse::button(MouseButton::Left, false));
        assert_eq!(captured(&up[0]).buttons, 0);
        // A report of nothing sends nothing.
        assert!(lock.raw(RawMouse::default()).is_empty());
    }

    #[test]
    fn fr5_pointer_capture_ends_when_the_window_loses_focus() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, true);
        lock.guest_capture(true, &mut mouse);
        lock.raw(RawMouse::button(MouseButton::Right, true));
        let step = lock.focus(false, &mut mouse);
        assert_eq!(step.lock, Some(false));
        // The button held is let go, then Android is asked to end the capture.
        assert_eq!(captured(&step.send[0]).buttons, 0);
        assert!(released(&step));
        assert!(lock.passes_pointer());
        // Nothing goes captured while the window is not active.
        assert!(lock
            .raw(RawMouse {
                dx: 1.0,
                ..RawMouse::default()
            })
            .is_empty());
        // The guest ends it; activating the window again locks nothing.
        lock.guest_capture(false, &mut mouse);
        assert_eq!(lock.focus(true, &mut mouse), LockStep::default());
    }

    #[test]
    fn fr5_pointer_capture_ends_when_the_window_minimizes() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, true);
        lock.guest_capture(true, &mut mouse);
        let step = lock.minimized(true, &mut mouse);
        assert_eq!(step.lock, Some(false));
        assert!(released(&step));
        // Shown again while the app still holds capture, before the guest ended it: the
        // pointer is held for the app again.
        assert_eq!(lock.minimized(false, &mut mouse).lock, Some(true));
    }

    #[test]
    fn fr5_pointer_capture_ends_when_the_window_closes() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, true);
        lock.guest_capture(true, &mut mouse);
        let step = lock.close_requested(&mut mouse);
        assert_eq!(step.lock, Some(false));
        assert!(released(&step));
        // Until the guest says, the capture it still reports locks nothing.
        assert_eq!(lock.focus(false, &mut mouse).lock, None);
        assert_eq!(lock.focus(true, &mut mouse).lock, None);
        assert!(lock.passes_pointer());
        // The window is gone: it never locks again, and the capture is not let go twice.
        let gone = lock.closed(&mut mouse);
        assert!(!released(&gone));
        assert_eq!(lock.guest_capture(true, &mut mouse).lock, None);
        assert!(lock.passes_pointer());
    }

    #[test]
    fn fr5_a_window_that_stays_open_after_a_close_request_can_lock_again() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, true);
        lock.guest_capture(true, &mut mouse);
        assert!(released(&lock.close_requested(&mut mouse)));
        // Android did not end the task: the app's capture ended, and the app takes it again.
        assert_eq!(lock.guest_capture(false, &mut mouse).lock, None);
        assert_eq!(lock.guest_capture(true, &mut mouse).lock, Some(true));
        assert!(!lock.passes_pointer());
    }

    #[test]
    fn fr5_a_window_destroyed_without_a_close_request_lets_the_capture_go() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, true);
        lock.guest_capture(true, &mut mouse);
        let step = lock.closed(&mut mouse);
        assert_eq!(step.lock, Some(false));
        assert!(released(&step));
        assert_eq!(lock.guest_capture(true, &mut mouse).lock, None);
    }

    #[test]
    fn fr5_pointer_capture_ends_when_the_app_lets_go() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, true);
        lock.guest_capture(true, &mut mouse);
        let step = lock.guest_capture(false, &mut mouse);
        assert_eq!(step.lock, Some(false));
        // The app let go itself: Android is asked for nothing.
        assert!(!released(&step));
        assert!(lock.passes_pointer());
        assert!(lock
            .raw(RawMouse {
                dx: 1.0,
                ..RawMouse::default()
            })
            .is_empty());
        // Losing the focus afterwards asks nothing either.
        assert!(!released(&lock.focus(false, &mut mouse)));
    }

    #[test]
    fn fr5_a_capture_taken_while_the_window_is_inactive_locks_once_it_is_active() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, false);
        let step = lock.guest_capture(true, &mut mouse);
        assert_eq!(step, LockStep::default());
        assert!(lock.passes_pointer());
        assert_eq!(lock.focus(true, &mut mouse).lock, Some(true));
    }

    #[test]
    fn fr5_a_click_within_one_raw_report_reaches_the_app_as_a_press_and_a_release() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, true);
        lock.guest_capture(true, &mut mouse);
        let clicked = lock.raw(RawMouse {
            dx: 2.0,
            pressed: buttons::PRIMARY,
            released: buttons::PRIMARY,
            ..RawMouse::default()
        });
        let buttons_sent: Vec<u32> = clicked
            .iter()
            .map(|event| captured(event).buttons)
            .collect();
        assert_eq!(buttons_sent, vec![buttons::PRIMARY, 0]);
        assert_eq!(captured(&clicked[0]).dx, 2.0);
    }

    fn moved(dx: f32, dy: f32) -> RawMouse {
        RawMouse {
            dx,
            dy,
            ..RawMouse::default()
        }
    }

    #[test]
    fn fr44_the_mouse_view_locks_the_pointer_and_takes_its_motion() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, true);
        let step = lock.mouse_view(true, &mut mouse);
        assert_eq!(step.lock, Some(true));
        assert!(!step.view_lost);
        assert!(lock.view_has_mouse());
        assert!(!lock.passes_pointer());
        assert_eq!(lock.view_motion(&moved(3.0, -2.0)), Some((3.0, -2.0)));
        // The motion is the mouse view's: nothing goes to the app as a captured mouse.
        assert!(lock.raw(moved(3.0, -2.0)).is_empty());
        assert_eq!(lock.view_motion(&RawMouse::default()), None);
        let step = lock.mouse_view(false, &mut mouse);
        assert_eq!(step.lock, Some(false));
        assert!(step.view_lost);
        assert_eq!(lock.view_motion(&moved(1.0, 0.0)), None);
        assert!(lock.passes_pointer());
    }

    #[test]
    fn fr44_an_apps_pointer_capture_comes_before_the_mouse_view() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, true);
        lock.mouse_view(true, &mut mouse);
        // The app takes capture: the pointer stays locked, and the motion is the app's.
        let step = lock.guest_capture(true, &mut mouse);
        assert_eq!(step.lock, None);
        assert!(step.view_lost);
        assert_eq!(lock.owner(), Some(LockReason::AppCapture));
        assert_eq!(lock.view_motion(&moved(4.0, 0.0)), None);
        assert_eq!(captured(&lock.raw(moved(4.0, 0.0))[0]).dx, 4.0);
        // The app holds a button and lets go of capture: the motion is the mouse view's again.
        lock.raw(RawMouse::button(MouseButton::Right, true));
        let step = lock.guest_capture(false, &mut mouse);
        assert_eq!(step.lock, None);
        assert!(!step.view_lost);
        assert_eq!(lock.view_motion(&moved(4.0, 0.0)), Some((4.0, 0.0)));
        // Turning the mouse view on while the app holds capture gives it nothing.
        let mut lock = PointerLock::new(7, true);
        lock.guest_capture(true, &mut mouse);
        let step = lock.mouse_view(true, &mut mouse);
        assert_eq!(step.lock, None);
        assert_eq!(lock.view_motion(&moved(1.0, 1.0)), None);
    }

    #[test]
    fn fr44_the_mouse_view_lets_the_pointer_go_with_the_focus() {
        let mut mouse = mapper();
        let mut lock = PointerLock::new(7, true);
        lock.mouse_view(true, &mut mouse);
        let step = lock.focus(false, &mut mouse);
        assert_eq!(step.lock, Some(false));
        assert!(step.view_lost);
        // No app capture was held, so Android is asked for nothing.
        assert!(!released(&step));
        let mut lock = PointerLock::new(7, true);
        lock.mouse_view(true, &mut mouse);
        let step = lock.minimized(true, &mut mouse);
        assert_eq!(step.lock, Some(false));
        assert!(step.view_lost);
    }

    #[test]
    fn fr5_a_lock_that_begins_calls_off_a_press_the_mouse_left_down() {
        let mut mouse = mapper();
        let geometry = WindowGeometry::one_to_one((800, 600), (800, 600));
        mouse.handle(
            WindowInput::MouseButton {
                button: MouseButton::Left,
                down: true,
                position: (10.0, 10.0),
            },
            geometry,
        );
        let mut lock = PointerLock::new(7, true);
        let step = lock.guest_capture(true, &mut mouse);
        assert!(matches!(
            step.send.as_slice(),
            [InputEvent::Pointer(event)] if event.action == PointerAction::Cancel
        ));
        assert_eq!(mouse.buttons(), 0);
    }
}
