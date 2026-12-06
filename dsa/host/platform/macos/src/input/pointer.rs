//! The mouse, the trackpad and the pen on macOS, as the window input the platform-neutral
//! pointer mapper takes.

use dsa_host_core::input::MouseButton;

/// A view's point (in points, from its bottom left, as AppKit gives it) as a client pixel
/// from the top left, which is what the task's frames and the guest measure from.
pub fn client_pixel(point: (f64, f64), view_height: f64, scale: f64) -> (f64, f64) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (point.0 * scale, (view_height - point.1) * scale)
}

/// The mouse button an `NSEvent`'s button number names. A click with Control held is the
/// secondary click on a Mac, and reaches the guest as the right button.
pub fn button(number: isize, control_held: bool) -> Option<MouseButton> {
    Some(match number {
        0 if control_held => MouseButton::Right,
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        3 => MouseButton::Back,
        4 => MouseButton::Forward,
        _ => return None,
    })
}

/// How many points of a trackpad's precise scroll make one wheel notch: a notch scrolls about
/// three lines of text.
pub const POINTS_PER_NOTCH: f32 = 40.0;

/// A scroll event's deltas as wheel notches (horizontal, vertical; positive is right and away
/// from the user). `precise` is a trackpad or Magic Mouse, whose deltas are in points; a
/// wheel's are in lines, one a notch. The deltas already follow the user's natural scrolling
/// setting, so the guest scrolls the way every Mac app does. macOS counts a horizontal delta
/// positive toward the left, the guest toward the right.
pub fn scroll_notches(delta: (f64, f64), precise: bool) -> (f32, f32) {
    let (x, y) = (delta.0 as f32, delta.1 as f32);
    let (x, y) = if precise {
        (x / POINTS_PER_NOTCH, y / POINTS_PER_NOTCH)
    } else {
        (x, y)
    };
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    (finite(-x), finite(y))
}

/// `NSEventSubtypeTabletPoint`: a mouse event that a pen on a graphics tablet made.
pub const SUBTYPE_TABLET_POINT: i16 = 1;

/// A pen's pressure as the guest takes it: from 0 to 1, `None` when unknown.
pub fn pen_pressure(pressure: f32) -> Option<f32> {
    pressure.is_finite().then(|| pressure.clamp(0.0, 1.0))
}

/// A pen's tilt in degrees, (toward the right, toward the user), from AppKit's scaled tilt:
/// -1 to 1 on each axis, where 1 lies flat, and y points up the screen.
pub fn pen_tilt((x, y): (f64, f64)) -> (f32, f32) {
    let degrees = |value: f64| {
        if value.is_finite() {
            (value.clamp(-1.0, 1.0) * 90.0) as f32
        } else {
            0.0
        }
    };
    (degrees(x), -degrees(y))
}

/// `NSEventSubtypeTouch`: a mouse event that a finger on a trackpad made.
pub const SUBTYPE_TOUCH: i16 = 3;

/// The HID usage page of the generic desktop controls, and its relative X and Y axes: a mouse's
/// motion in its own counts, before the system's pointer speed and acceleration.
pub const HID_GENERIC_DESKTOP: u32 = 0x01;
pub const HID_X: u32 = 0x30;
pub const HID_Y: u32 = 0x31;

/// A mouse's raw motion while the pointer is locked, gathered from its HID input values
/// (IOKit's `IOHIDValue`s) until the run loop has delivered all of one report.
///
/// A report's X and Y come as separate values, one after the other, in the same turn of the
/// run loop; they are summed here and taken ([`HidMotion::take`]) once that turn's sources are
/// done, so an app gets one captured motion per report with both axes, as Android's input
/// reader makes one per report of a real mouse. The counts are the mouse's own: positive X to
/// the right, positive Y toward the user, with no scaling.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HidMotion {
    dx: i64,
    dy: i64,
}

impl HidMotion {
    /// One input value of an element on `page` with `usage`, `relative` when the element
    /// reports changes rather than places (a mouse's axes do; a tablet's do not).
    pub fn value(&mut self, page: u32, usage: u32, relative: bool, count: i64) {
        if page != HID_GENERIC_DESKTOP || !relative {
            return;
        }
        match usage {
            HID_X => self.dx = self.dx.saturating_add(count),
            HID_Y => self.dy = self.dy.saturating_add(count),
            _ => {}
        }
    }

    /// The motion gathered since the last take, as (dx, dy); `None` when the mouse has not
    /// moved.
    pub fn take(&mut self) -> Option<(f32, f32)> {
        let motion = std::mem::take(self);
        (motion != HidMotion::default()).then_some((motion.dx as f32, motion.dy as f32))
    }
}

/// Whether the user lets this app read the mice (macOS's Input Monitoring), as
/// `IOHIDCheckAccess(kIOHIDRequestTypeListenEvent)` says it. Reading a mouse through
/// `IOHIDManager` needs it: without it, opening the mouse asks the user and waits for the
/// answer, and fails with `kIOReturnNotPermitted` once the user said no.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMonitoring {
    Granted,
    Denied,
    /// The user has not been asked yet.
    Unknown,
}

impl InputMonitoring {
    /// The `IOHIDAccessType` value: `kIOHIDAccessTypeGranted` (0), `kIOHIDAccessTypeDenied`
    /// (1) or `kIOHIDAccessTypeUnknown` (2).
    pub fn from_access_type(value: u32) -> InputMonitoring {
        match value {
            0 => InputMonitoring::Granted,
            1 => InputMonitoring::Denied,
            _ => InputMonitoring::Unknown,
        }
    }
}

/// What a pointer lock that begins does for the mouse's raw counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawMotionStart {
    /// Open the mice and read their counts.
    Open,
    /// Ask the user for Input Monitoring, away from the main thread (the request waits for the
    /// answer), and use the window's event deltas until the answer comes.
    Ask,
    /// Use the window's event deltas: the user said no, or the question is already asked.
    EventDeltas,
}

/// What a lock that begins does, with `access` as it is now and `asking` while an earlier
/// lock's question has no answer yet. The user is asked once; a later lock checks again, so
/// a grant made in System Settings since is used from the next lock on.
pub fn raw_motion_start(access: InputMonitoring, asking: bool) -> RawMotionStart {
    match access {
        InputMonitoring::Granted => RawMotionStart::Open,
        InputMonitoring::Denied => RawMotionStart::EventDeltas,
        InputMonitoring::Unknown if asking => RawMotionStart::EventDeltas,
        InputMonitoring::Unknown => RawMotionStart::Ask,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr5_captured_motion_asks_for_input_monitoring_once_and_uses_event_deltas_until_granted() {
        assert_eq!(
            InputMonitoring::from_access_type(0),
            InputMonitoring::Granted
        );
        assert_eq!(
            InputMonitoring::from_access_type(1),
            InputMonitoring::Denied
        );
        assert_eq!(
            InputMonitoring::from_access_type(2),
            InputMonitoring::Unknown
        );
        // Granted: the mice are opened at once.
        assert_eq!(
            raw_motion_start(InputMonitoring::Granted, false),
            RawMotionStart::Open
        );
        // Never asked: asked once; a lock that begins before the answer does not ask again.
        assert_eq!(
            raw_motion_start(InputMonitoring::Unknown, false),
            RawMotionStart::Ask
        );
        assert_eq!(
            raw_motion_start(InputMonitoring::Unknown, true),
            RawMotionStart::EventDeltas
        );
        // Refused: the event deltas, and no question the system would not show again.
        assert_eq!(
            raw_motion_start(InputMonitoring::Denied, false),
            RawMotionStart::EventDeltas
        );
    }

    #[test]
    fn fr5_captured_motion_on_macos_is_the_mouses_raw_counts() {
        let mut motion = HidMotion::default();
        // One report: X then Y, as the HID values come. The counts go as they are, with none of
        // the pointer speed or acceleration the system gives the cursor.
        motion.value(HID_GENERIC_DESKTOP, HID_X, true, 3);
        motion.value(HID_GENERIC_DESKTOP, HID_Y, true, -2);
        // A button, a wheel and an absolute axis (a tablet's) are not motion.
        motion.value(0x09, 0x01, false, 1);
        motion.value(HID_GENERIC_DESKTOP, 0x38, true, 1);
        motion.value(HID_GENERIC_DESKTOP, HID_X, false, 500);
        assert_eq!(motion.take(), Some((3.0, -2.0)));
        // Taken once; nothing moved since.
        assert_eq!(motion.take(), None);
        // Two reports in one turn of the run loop add up.
        motion.value(HID_GENERIC_DESKTOP, HID_X, true, 1);
        motion.value(HID_GENERIC_DESKTOP, HID_X, true, 1);
        assert_eq!(motion.take(), Some((2.0, 0.0)));
    }

    #[test]
    fn fr5_a_pens_tilt_is_in_degrees_toward_the_right_and_the_user() {
        assert_eq!(pen_tilt((0.0, 0.0)), (0.0, 0.0));
        assert_eq!(pen_tilt((0.5, 0.0)), (45.0, 0.0));
        // AppKit's y points up the screen; the guest's points down, toward the user.
        assert_eq!(pen_tilt((0.0, 1.0)), (0.0, -90.0));
        assert_eq!(pen_tilt((2.0, f64::NAN)), (90.0, 0.0));
    }

    #[test]
    fn fr5_a_point_is_measured_from_the_top_left_in_pixels() {
        assert_eq!(client_pixel((10.0, 290.0), 300.0, 2.0), (20.0, 20.0));
        assert_eq!(client_pixel((0.0, 0.0), 300.0, 1.0), (0.0, 300.0));
    }

    #[test]
    fn fr5_control_click_is_the_secondary_click() {
        assert_eq!(button(0, false), Some(MouseButton::Left));
        assert_eq!(button(0, true), Some(MouseButton::Right));
        assert_eq!(button(1, false), Some(MouseButton::Right));
        assert_eq!(button(3, false), Some(MouseButton::Back));
        assert_eq!(button(4, false), Some(MouseButton::Forward));
        assert_eq!(button(9, false), None);
    }

    #[test]
    fn fr5_the_mouses_back_and_forward_buttons_reach_the_guest_as_bits_8_and_16() {
        use dsa_host_core::input::buttons;
        // NSEvent numbers a mouse's fourth and fifth buttons 3 and 4.
        assert_eq!(button(3, false).map(MouseButton::bit), Some(buttons::BACK));
        assert_eq!(
            button(4, false).map(MouseButton::bit),
            Some(buttons::FORWARD)
        );
        assert_eq!(buttons::BACK, 8);
        assert_eq!(buttons::FORWARD, 16);
        // Control changes only the primary button.
        assert_eq!(button(3, true), Some(MouseButton::Back));
    }

    #[test]
    fn fr5_a_trackpad_scrolls_smoothly_and_a_wheel_by_notches() {
        assert_eq!(scroll_notches((0.0, 1.0), false), (0.0, 1.0));
        assert_eq!(scroll_notches((0.0, 20.0), true), (0.0, 0.5));
        assert_eq!(scroll_notches((40.0, 0.0), true), (-1.0, 0.0));
        assert_eq!(scroll_notches((f64::NAN, 1.0), false), (0.0, 1.0));
    }

    #[test]
    fn fr5_a_pens_pressure_stays_between_zero_and_one() {
        assert_eq!(pen_pressure(0.5), Some(0.5));
        assert_eq!(pen_pressure(1.5), Some(1.0));
        assert_eq!(pen_pressure(f32::NAN), None);
    }
}
