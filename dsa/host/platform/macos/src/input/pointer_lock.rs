//! The pointer lock of a task window on macOS: the system's calls behind
//! `dsa_host_core::pointer_lock`, which decides when the window locks the pointer.
//!
//! While the pointer is locked it is hidden (`NSCursor hide`), put in the middle of the window's
//! content (`CGWarpMouseCursorPosition`) and held there: the mouse no longer moves it
//! (`CGAssociateMouseAndMouseCursorPosition(false)`), so it never leaves the window, while the
//! window's mouse events still come, each with the mouse's motion in its deltas (`deltaX`,
//! `deltaY`). Unlocking lets the mouse move the pointer again and shows it.

use objc2::msg_send;
use objc2::runtime::AnyObject;

use crate::objc::{class, CGPoint, CGRect};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    /// `connected` is a `boolean_t`; the result a `CGError`, 0 on success.
    fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
    fn CGWarpMouseCursorPosition(position: CGPoint) -> i32;
}

/// Hides the pointer, puts it in the middle of `view` and holds it there.
///
/// # Safety
///
/// `view` is a view in a window, on the main thread.
pub unsafe fn lock(view: &AnyObject) {
    if let Some(middle) = middle_on_display(view) {
        CGWarpMouseCursorPosition(middle);
    }
    if CGAssociateMouseAndMouseCursorPosition(0) != 0 {
        eprintln!(
            "pointer lock: macOS did not hold the pointer still; it may leave the window of a \
             game that holds it"
        );
    }
    if let Ok(cursors) = class(c"NSCursor") {
        let _: () = msg_send![cursors, hide];
    }
}

/// Lets the mouse move the pointer again and shows it.
///
/// # Safety
///
/// On the main thread, once for each [`lock`].
pub unsafe fn unlock() {
    CGAssociateMouseAndMouseCursorPosition(1);
    if let Ok(cursors) = class(c"NSCursor") {
        let _: () = msg_send![cursors, unhide];
    }
}

/// The middle of `view` in the displays' global coordinates, which start at the top left of
/// the main display and grow downward; `None` for a view in no window.
unsafe fn middle_on_display(view: &AnyObject) -> Option<CGPoint> {
    let window: *mut AnyObject = msg_send![view, window];
    if window.is_null() {
        return None;
    }
    let bounds: CGRect = msg_send![view, bounds];
    let in_window: CGRect =
        msg_send![view, convertRect: bounds, toView: std::ptr::null::<AnyObject>()];
    let on_screen: CGRect = msg_send![window, convertRectToScreen: in_window];
    // AppKit's screen coordinates start at the bottom left of the main display.
    let screens = class(c"NSScreen").ok()?;
    let all: *mut AnyObject = msg_send![screens, screens];
    if all.is_null() {
        return None;
    }
    let count: usize = msg_send![all, count];
    if count == 0 {
        return None;
    }
    let main: *mut AnyObject = msg_send![all, objectAtIndex: 0usize];
    let main_frame: CGRect = msg_send![main, frame];
    Some(CGPoint {
        x: on_screen.origin.x + on_screen.size.width / 2.0,
        y: main_frame.size.height - (on_screen.origin.y + on_screen.size.height / 2.0),
    })
}
