//! The pointer lock of a task window on macOS: the system's calls behind
//! `dsa_host_core::pointer_lock`, which decides when the window locks the pointer.
//!
//! While the pointer is locked it is hidden (`NSCursor hide`), put in the middle of the window's
//! content (`CGWarpMouseCursorPosition`) and held there: the mouse no longer moves it
//! (`CGAssociateMouseAndMouseCursorPosition(false)`), so it never leaves the window. Unlocking
//! lets the mouse move the pointer again and shows it.
//!
//! The mouse's motion while locked is read raw, as Android gives a captured mouse's: the counts
//! each mouse reports on IOKit's HID interface (`IOHIDManager`, the generic desktop X and Y of
//! every mouse and pointing device), before the system's pointer speed and acceleration, which
//! the window's mouse events (`deltaX`, `deltaY`) carry. The manager is made, opened and put on
//! the main run loop when the lock begins, and closed and released when it ends, so nothing is
//! read and nothing runs while no window holds the pointer. The run loop delivers each report's
//! values as they come; a run loop observer takes what one turn of the loop brought as one
//! motion ([`HidMotion`]), once the turn's sources are done, so a report's X and Y go together
//! and no timer waits for anything.
//!
//! A trackpad has no counts of its own (its fingers move the pointer), so its motion still comes
//! from the window's events (subtype `NSEventSubtypeTouch`). While the HID manager has matched
//! no mouse, the window's deltas are the motion; if it cannot be opened at all, that is logged
//! and they stay the motion for the lock.
//!
//! Reading a mouse needs the user's Input Monitoring permission. Without it, opening a mouse
//! (`IOHIDDeviceOpen`, which `IOHIDManagerOpen` does for each) asks the user itself and waits
//! for the answer, which on the main thread would stop every window, and once the user said no
//! it fails with `kIOReturnNotPermitted`. So the lock checks first (`IOHIDCheckAccess`, which
//! asks nothing) and opens the mice only when it is granted. The first lock that finds it not
//! yet asked asks once (`IOHIDRequestAccess`) on a queue of the system's, says so in one log
//! line, and uses the window's event deltas meanwhile; the answer comes back to the main queue
//! and, granted, opens the mice for the lock still held, so the raw counts start then. Refused,
//! the event deltas stay, with one log line. Each later lock checks again, so a grant made in
//! System Settings since is used from the next lock on: macOS sends no event when it changes
//! there.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;

use super::pointer::{raw_motion_start, HidMotion, InputMonitoring, RawMotionStart};
use crate::objc::{class, ns_string, CGPoint, CGRect};

type CFTypeRef = *const c_void;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    /// `connected` is a `boolean_t`; the result a `CGError`, 0 on success.
    fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
    fn CGWarpMouseCursorPosition(position: CGPoint) -> i32;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOHIDManagerCreate(allocator: CFTypeRef, options: u32) -> CFTypeRef;
    fn IOHIDManagerSetDeviceMatchingMultiple(manager: CFTypeRef, multiple: CFTypeRef);
    fn IOHIDManagerRegisterDeviceMatchingCallback(
        manager: CFTypeRef,
        callback: Option<DeviceCallback>,
        context: *mut c_void,
    );
    fn IOHIDManagerRegisterDeviceRemovalCallback(
        manager: CFTypeRef,
        callback: Option<DeviceCallback>,
        context: *mut c_void,
    );
    fn IOHIDManagerRegisterInputValueCallback(
        manager: CFTypeRef,
        callback: Option<ValueCallback>,
        context: *mut c_void,
    );
    fn IOHIDManagerScheduleWithRunLoop(manager: CFTypeRef, run_loop: CFTypeRef, mode: CFTypeRef);
    fn IOHIDManagerUnscheduleFromRunLoop(manager: CFTypeRef, run_loop: CFTypeRef, mode: CFTypeRef);
    /// The result is an `IOReturn`, 0 on success.
    fn IOHIDManagerOpen(manager: CFTypeRef, options: u32) -> i32;
    fn IOHIDManagerClose(manager: CFTypeRef, options: u32) -> i32;
    fn IOHIDValueGetElement(value: CFTypeRef) -> CFTypeRef;
    fn IOHIDValueGetIntegerValue(value: CFTypeRef) -> isize;
    fn IOHIDElementGetUsagePage(element: CFTypeRef) -> u32;
    fn IOHIDElementGetUsage(element: CFTypeRef) -> u32;
    /// A `Boolean`.
    fn IOHIDElementIsRelative(element: CFTypeRef) -> u8;
    /// `IOHIDAccessType IOHIDCheckAccess(IOHIDRequestType)`: asks nothing.
    fn IOHIDCheckAccess(request: u32) -> u32;
    /// `bool IOHIDRequestAccess(IOHIDRequestType)`: asks the user if not yet asked, and waits
    /// for the answer.
    fn IOHIDRequestAccess(request: u32) -> bool;
}

/// `kIOHIDRequestTypeListenEvent`: reading input devices, which Input Monitoring grants.
const LISTEN_EVENT: u32 = 1;

/// A dispatch queue, which only the system's calls look into.
#[repr(C)]
struct DispatchQueue {
    _private: [u8; 0],
}

// libdispatch, in libSystem.
extern "C" {
    /// The main queue, which `dispatch_get_main_queue()` returns.
    static _dispatch_main_q: DispatchQueue;
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *const DispatchQueue;
    fn dispatch_async_f(
        queue: *const DispatchQueue,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
}

/// `QOS_CLASS_USER_INITIATED`: the user is waiting for the answer.
const QOS_USER_INITIATED: isize = 0x19;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: CFTypeRef;
    fn CFRunLoopGetMain() -> CFTypeRef;
    fn CFRunLoopObserverCreate(
        allocator: CFTypeRef,
        activities: usize,
        repeats: u8,
        order: isize,
        callout: ObserverCallback,
        context: *const c_void,
    ) -> CFTypeRef;
    fn CFRunLoopAddObserver(run_loop: CFTypeRef, observer: CFTypeRef, mode: CFTypeRef);
    fn CFRunLoopObserverInvalidate(observer: CFTypeRef);
    fn CFRelease(object: CFTypeRef);
}

/// `IOHIDDeviceCallback`: (context, result, sender, device).
type DeviceCallback = unsafe extern "C" fn(*mut c_void, i32, *mut c_void, CFTypeRef);
/// `IOHIDValueCallback`: (context, result, sender, value).
type ValueCallback = unsafe extern "C" fn(*mut c_void, i32, *mut c_void, CFTypeRef);
/// `CFRunLoopObserverCallBack`: (observer, activity, info).
type ObserverCallback = unsafe extern "C" fn(CFTypeRef, usize, *mut c_void);

/// `kCFRunLoopBeforeTimers | kCFRunLoopBeforeWaiting`: the start of each turn of the run loop,
/// which follows the turn that handled a device's report, and the moment it would sleep.
const TURN_DONE: usize = (1 << 1) | (1 << 5);
/// The generic desktop usages of a mouse and of a pointing device.
const USAGE_MOUSE: i32 = 0x02;
const USAGE_POINTER: i32 = 0x01;

/// What reads one locked window's mouse.
struct RawReader {
    /// The window's content view, kept while the reader lives; the motion goes to it.
    view: Retained<AnyObject>,
    on_motion: fn(&AnyObject, f32, f32),
    /// The HID manager and the run loop observer; null when the manager could not be opened.
    manager: CFTypeRef,
    observer: CFTypeRef,
    /// The mice the manager has matched and not seen removed.
    devices: usize,
    motion: HidMotion,
}

thread_local! {
    /// The reader of the window whose pointer is locked; there is at most one, on the main
    /// thread, where the locks and the run loop's callbacks are.
    static READER: RefCell<Option<RawReader>> = const { RefCell::new(None) };
    /// Whether the user is being asked for Input Monitoring now.
    static ASKING: Cell<bool> = const { Cell::new(false) };
    /// Whether the log already says the event deltas stand in for want of Input Monitoring.
    static TOLD: Cell<bool> = const { Cell::new(false) };
}

/// Hides the pointer, puts it in the middle of `view`, holds it there, and starts reading the
/// mouse's raw motion, which goes to `on_motion` with the view.
///
/// # Safety
///
/// `view` is a view in a window, on the main thread.
pub unsafe fn lock(view: &AnyObject, on_motion: fn(&AnyObject, f32, f32)) {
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
    stop_reading();
    start_reading(view, on_motion);
}

/// Stops reading the mouse, lets it move the pointer again and shows it.
///
/// # Safety
///
/// On the main thread, once for each [`lock`].
pub unsafe fn unlock() {
    stop_reading();
    CGAssociateMouseAndMouseCursorPosition(1);
    if let Ok(cursors) = class(c"NSCursor") {
        let _: () = msg_send![cursors, unhide];
    }
}

/// Whether a mouse's motion while the pointer is locked comes from its raw HID counts. When it
/// does, the window's mouse events carry the same motion accelerated and are not used for it;
/// a trackpad's still are.
pub fn reads_raw_motion() -> bool {
    READER.with(|reader| {
        reader
            .borrow()
            .as_ref()
            .is_some_and(|reader| !reader.manager.is_null() && reader.devices > 0)
    })
}

/// Starts the reader for the lock of `view`: the mice's raw counts when Input Monitoring is
/// granted, the window's event deltas until then.
unsafe fn start_reading(view: &AnyObject, on_motion: fn(&AnyObject, f32, f32)) {
    let Some(view_kept) = Retained::retain(view as *const AnyObject as *mut AnyObject) else {
        return;
    };
    READER.with(|slot| {
        *slot.borrow_mut() = Some(RawReader {
            view: view_kept,
            on_motion,
            manager: std::ptr::null(),
            observer: std::ptr::null(),
            devices: 0,
            motion: HidMotion::default(),
        })
    });
    let access = InputMonitoring::from_access_type(IOHIDCheckAccess(LISTEN_EVENT));
    match raw_motion_start(access, ASKING.with(Cell::get)) {
        RawMotionStart::Open => open_mice(),
        RawMotionStart::Ask => {
            ASKING.with(|asking| asking.set(true));
            tell_once(
                "pointer lock: asking for Input Monitoring to read the mouse's own motion; a \
                 game that holds the pointer gets the cursor's accelerated motion until it is \
                 granted",
            );
            dispatch_async_f(
                dispatch_get_global_queue(QOS_USER_INITIATED, 0),
                std::ptr::null_mut(),
                ask_for_input_monitoring,
            );
        }
        RawMotionStart::EventDeltas => {
            if access == InputMonitoring::Denied {
                tell_once(
                    "pointer lock: Input Monitoring is not granted in System Settings, so a \
                     game that holds the pointer gets the cursor's accelerated motion",
                );
            }
        }
    }
}

/// Writes `line` to the log, once for all the locks of the program.
fn tell_once(line: &str) {
    if !TOLD.with(|told| told.replace(true)) {
        eprintln!("{line}");
    }
}

/// Asks the user for Input Monitoring, on a queue of the system's: the request waits for the
/// answer. The answer goes to the main queue.
unsafe extern "C" fn ask_for_input_monitoring(_: *mut c_void) {
    let granted = IOHIDRequestAccess(LISTEN_EVENT);
    dispatch_async_f(
        std::ptr::addr_of!(_dispatch_main_q),
        usize::from(granted) as *mut c_void,
        input_monitoring_answered,
    );
}

/// The user answered, on the main queue: granted, the mice open for the lock still held, so
/// its motion is their raw counts from now on.
unsafe extern "C" fn input_monitoring_answered(granted: *mut c_void) {
    ASKING.with(|asking| asking.set(false));
    if granted.is_null() {
        // The next line says why the event deltas stay; the first said they stood in.
        TOLD.with(|told| told.set(false));
        tell_once(
            "pointer lock: Input Monitoring was not granted, so a game that holds the pointer \
             gets the cursor's accelerated motion",
        );
        return;
    }
    let waiting = READER.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|reader| reader.manager.is_null())
    });
    if waiting {
        open_mice();
    }
}

/// Makes, opens and schedules the HID manager for the reader in place.
unsafe fn open_mice() {
    let manager = IOHIDManagerCreate(std::ptr::null(), 0);
    if manager.is_null() {
        eprintln!(
            "pointer lock: macOS made no HID manager; a game that holds the pointer gets the \
             cursor's accelerated motion"
        );
        return;
    }
    let matching = mice_matching();
    IOHIDManagerSetDeviceMatchingMultiple(
        manager,
        Retained::as_ptr(&matching) as *const AnyObject as CFTypeRef,
    );
    IOHIDManagerRegisterDeviceMatchingCallback(manager, Some(device_matched), std::ptr::null_mut());
    IOHIDManagerRegisterDeviceRemovalCallback(manager, Some(device_removed), std::ptr::null_mut());
    IOHIDManagerRegisterInputValueCallback(manager, Some(input_value), std::ptr::null_mut());
    let run_loop = CFRunLoopGetMain();
    IOHIDManagerScheduleWithRunLoop(manager, run_loop, kCFRunLoopCommonModes);
    // The reader knows the manager before it opens: opening reports the mice already there.
    READER.with(|slot| {
        if let Some(reader) = slot.borrow_mut().as_mut() {
            reader.manager = manager;
        }
    });
    let opened = IOHIDManagerOpen(manager, 0);
    if opened != 0 {
        eprintln!(
            "pointer lock: macOS did not open the mice for reading (IOReturn {opened:#x}); a game \
             that holds the pointer gets the cursor's accelerated motion"
        );
        IOHIDManagerUnscheduleFromRunLoop(manager, run_loop, kCFRunLoopCommonModes);
        CFRelease(manager);
        READER.with(|slot| {
            if let Some(reader) = slot.borrow_mut().as_mut() {
                reader.manager = std::ptr::null();
                reader.devices = 0;
            }
        });
        return;
    }
    let observer = CFRunLoopObserverCreate(
        std::ptr::null(),
        TURN_DONE,
        1,
        0,
        turn_done,
        std::ptr::null(),
    );
    if !observer.is_null() {
        CFRunLoopAddObserver(run_loop, observer, kCFRunLoopCommonModes);
    }
    READER.with(|slot| {
        if let Some(reader) = slot.borrow_mut().as_mut() {
            reader.observer = observer;
        }
    });
}

/// Closes and releases the HID manager and the observer, if a reader runs.
unsafe fn stop_reading() {
    let Some(reader) = READER.with(|slot| slot.borrow_mut().take()) else {
        return;
    };
    if !reader.observer.is_null() {
        CFRunLoopObserverInvalidate(reader.observer);
        CFRelease(reader.observer);
    }
    if !reader.manager.is_null() {
        IOHIDManagerUnscheduleFromRunLoop(
            reader.manager,
            CFRunLoopGetMain(),
            kCFRunLoopCommonModes,
        );
        IOHIDManagerClose(reader.manager, 0);
        CFRelease(reader.manager);
    }
}

/// The devices to read: every mouse and pointing device on the generic desktop page.
unsafe fn mice_matching() -> Retained<AnyObject> {
    let numbers = class(c"NSNumber").expect("Foundation has NSNumber");
    let dictionaries = class(c"NSMutableDictionary").expect("Foundation has NSMutableDictionary");
    let arrays = class(c"NSArray").expect("Foundation has NSArray");
    let page_key = ns_string("DeviceUsagePage");
    let usage_key = ns_string("DeviceUsage");
    let page: *mut AnyObject = msg_send![numbers, numberWithInt: 0x01i32];
    let mut each: Vec<*mut AnyObject> = Vec::new();
    for usage in [USAGE_MOUSE, USAGE_POINTER] {
        let usage: *mut AnyObject = msg_send![numbers, numberWithInt: usage];
        let dictionary: *mut AnyObject = msg_send![dictionaries, dictionary];
        let _: () = msg_send![dictionary, setObject: page, forKey: &*page_key];
        let _: () = msg_send![dictionary, setObject: usage, forKey: &*usage_key];
        each.push(dictionary);
    }
    let array: *mut AnyObject =
        msg_send![arrays, arrayWithObjects: each.as_ptr(), count: each.len()];
    Retained::retain(array).expect("NSArray makes an array")
}

unsafe extern "C" fn device_matched(_: *mut c_void, _: i32, _: *mut c_void, _: CFTypeRef) {
    READER.with(|slot| {
        if let Some(reader) = slot.borrow_mut().as_mut() {
            reader.devices += 1;
        }
    });
}

unsafe extern "C" fn device_removed(_: *mut c_void, _: i32, _: *mut c_void, _: CFTypeRef) {
    READER.with(|slot| {
        if let Some(reader) = slot.borrow_mut().as_mut() {
            reader.devices = reader.devices.saturating_sub(1);
        }
    });
}

unsafe extern "C" fn input_value(_: *mut c_void, _: i32, _: *mut c_void, value: CFTypeRef) {
    if value.is_null() {
        return;
    }
    let element = IOHIDValueGetElement(value);
    if element.is_null() {
        return;
    }
    let page = IOHIDElementGetUsagePage(element);
    let usage = IOHIDElementGetUsage(element);
    let relative = IOHIDElementIsRelative(element) != 0;
    let count = IOHIDValueGetIntegerValue(value) as i64;
    READER.with(|slot| {
        if let Some(reader) = slot.borrow_mut().as_mut() {
            reader.motion.value(page, usage, relative, count);
        }
    });
}

/// A turn of the run loop is done: the motion it brought goes to the view, as one report.
unsafe extern "C" fn turn_done(_: CFTypeRef, _: usize, _: *mut c_void) {
    // Taken out first: the motion's handling may end the lock, which drops the reader.
    let taken = READER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let reader = slot.as_mut()?;
        let (dx, dy) = reader.motion.take()?;
        Some((reader.view.clone(), reader.on_motion, dx, dy))
    });
    if let Some((view, on_motion, dx, dy)) = taken {
        on_motion(&view, dx, dy);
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
