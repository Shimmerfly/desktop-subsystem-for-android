//! The pointer lock of a task window on Windows: the system's calls behind
//! `dsa_host_core::pointer_lock`, which decides when the window locks the pointer.
//!
//! While the pointer is locked the window hides it over itself (`SetCursor` with no cursor, and
//! again at each `WM_SETCURSOR`), keeps it inside its client area (`ClipCursor`, in screen
//! coordinates, again after the window moves or changes size), and reads the mouse itself
//! (`RegisterRawInputDevices` for the generic mouse, `WM_INPUT`): its motion as the device
//! reports it, before the system's pointer acceleration, its buttons and its wheel. The window
//! registers for raw input only while the pointer is locked, and removes the registration
//! (`RIDEV_REMOVE`) when it unlocks, so no raw input reaches it otherwise, and it asks for none
//! while it is in the background (no `RIDEV_INPUTSINK`).
//!
//! Decoding a raw mouse report is apart from the calls ([`RawDecoder`]), so it runs in tests.

use dsa_host_core::input::buttons;
use dsa_host_core::pointer_lock::RawMouse;
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HID_USAGE_GENERIC_MOUSE, HID_USAGE_PAGE_GENERIC,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, MOUSE_MOVE_ABSOLUTE,
    MOUSE_VIRTUAL_DESKTOP, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_REMOVE, RID_INPUT,
    RIM_TYPEMOUSE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ClipCursor, GetClientRect, GetSystemMetrics, LoadCursorW, SetCursor, IDC_ARROW,
    RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_4_UP, RI_MOUSE_BUTTON_5_DOWN, RI_MOUSE_BUTTON_5_UP,
    RI_MOUSE_HWHEEL, RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP,
    RI_MOUSE_MIDDLE_BUTTON_DOWN, RI_MOUSE_MIDDLE_BUTTON_UP, RI_MOUSE_RIGHT_BUTTON_DOWN,
    RI_MOUSE_RIGHT_BUTTON_UP, RI_MOUSE_WHEEL, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, WHEEL_DELTA,
};

/// The fields of one raw mouse report (`RAWMOUSE`) that a lock reads, apart from Win32's union.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RawMouseReport {
    /// `usFlags`: `MOUSE_MOVE_ABSOLUTE` for a device that reports places (a pen tablet, a
    /// remote desktop's mouse), with `MOUSE_VIRTUAL_DESKTOP` when they span every monitor.
    pub flags: u16,
    /// `usButtonFlags`: the `RI_MOUSE_*` transitions of this report.
    pub button_flags: u16,
    /// `usButtonData`: the wheel's turn with `RI_MOUSE_WHEEL` or `RI_MOUSE_HWHEEL`, in
    /// `WHEEL_DELTA` (120) parts of a notch, signed.
    pub button_data: u16,
    /// `lLastX`, `lLastY`: the motion in the device's counts, or, for an absolute device, its
    /// place from 0 to 65535 across the screen.
    pub last_x: i32,
    pub last_y: i32,
}

/// Turns raw mouse reports into what the lock takes ([`RawMouse`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct RawDecoder {
    /// The last place of an absolute device, from 0 to 65535, whose next place makes a motion.
    last_absolute: Option<(i32, i32)>,
}

impl RawDecoder {
    /// Decodes `report`. `swapped` is whether the user swapped the primary and secondary
    /// buttons (`SM_SWAPBUTTON`), which raw input does not apply: the physical left button is
    /// then the secondary one. `screen` is the size in pixels of what an absolute device's
    /// places span (the primary monitor, or the whole desktop with `MOUSE_VIRTUAL_DESKTOP`).
    pub fn decode(
        &mut self,
        report: RawMouseReport,
        swapped: bool,
        screen: (i32, i32),
    ) -> RawMouse {
        let (dx, dy) = if report.flags & MOUSE_MOVE_ABSOLUTE != 0 {
            let here = (report.last_x, report.last_y);
            match self.last_absolute.replace(here) {
                // A place, not a motion: the motion is the way from the last place, in pixels.
                Some(before) => (
                    absolute_to_pixels(here.0 - before.0, screen.0),
                    absolute_to_pixels(here.1 - before.1, screen.1),
                ),
                None => (0.0, 0.0),
            }
        } else {
            (report.last_x as f32, report.last_y as f32)
        };
        let flags = u32::from(report.button_flags);
        let (primary, secondary) = if swapped {
            (buttons::SECONDARY, buttons::PRIMARY)
        } else {
            (buttons::PRIMARY, buttons::SECONDARY)
        };
        let mut pressed = 0;
        let mut released = 0;
        for (down, up, bit) in [
            (RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP, primary),
            (
                RI_MOUSE_RIGHT_BUTTON_DOWN,
                RI_MOUSE_RIGHT_BUTTON_UP,
                secondary,
            ),
            (
                RI_MOUSE_MIDDLE_BUTTON_DOWN,
                RI_MOUSE_MIDDLE_BUTTON_UP,
                buttons::TERTIARY,
            ),
            (RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_4_UP, buttons::BACK),
            (
                RI_MOUSE_BUTTON_5_DOWN,
                RI_MOUSE_BUTTON_5_UP,
                buttons::FORWARD,
            ),
        ] {
            if flags & down != 0 {
                pressed |= bit;
            }
            if flags & up != 0 {
                released |= bit;
            }
        }
        // A part of a notch as it comes, never gathered into whole notches.
        let turn = f32::from(report.button_data as i16) / WHEEL_DELTA as f32;
        let wheel = (
            if flags & RI_MOUSE_HWHEEL != 0 {
                turn
            } else {
                0.0
            },
            if flags & RI_MOUSE_WHEEL != 0 {
                turn
            } else {
                0.0
            },
        );
        RawMouse {
            dx,
            dy,
            pressed,
            released,
            wheel,
        }
    }
}

/// A move of an absolute device, in its 0 to 65535 range, as pixels of a screen `extent` wide.
fn absolute_to_pixels(moved: i32, extent: i32) -> f32 {
    moved as f32 * extent.max(1) as f32 / 65535.0
}

/// Locks the pointer for `hwnd`: hides it, keeps it inside the client area and starts reading
/// the mouse's raw reports.
///
/// # Safety
///
/// `hwnd` is a window of this thread.
pub(super) unsafe fn lock(hwnd: HWND) {
    let device = RAWINPUTDEVICE {
        usUsagePage: HID_USAGE_PAGE_GENERIC,
        usUsage: HID_USAGE_GENERIC_MOUSE,
        dwFlags: 0,
        hwndTarget: hwnd,
    };
    if RegisterRawInputDevices(&device, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32) == 0 {
        eprintln!(
            "pointer lock: Windows refused to give the window the mouse's own motion \
             (error {}); a game that holds the pointer gets no motion",
            std::io::Error::last_os_error()
        );
    }
    clip(hwnd);
    SetCursor(std::ptr::null_mut());
}

/// Lets the pointer go: stops reading raw reports, frees it and shows it again.
///
/// # Safety
///
/// Called on the thread of the window that locked it.
pub(super) unsafe fn unlock() {
    let device = RAWINPUTDEVICE {
        usUsagePage: HID_USAGE_PAGE_GENERIC,
        usUsage: HID_USAGE_GENERIC_MOUSE,
        dwFlags: RIDEV_REMOVE,
        hwndTarget: std::ptr::null_mut(),
    };
    RegisterRawInputDevices(&device, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32);
    ClipCursor(std::ptr::null());
    SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW));
}

/// Keeps the pointer inside the client area of `hwnd` as it is on the screen now.
///
/// # Safety
///
/// `hwnd` is a window of this thread.
pub(super) unsafe fn clip(hwnd: HWND) {
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    GetClientRect(hwnd, &mut client);
    let mut top_left = POINT {
        x: client.left,
        y: client.top,
    };
    let mut bottom_right = POINT {
        x: client.right,
        y: client.bottom,
    };
    ClientToScreen(hwnd, &mut top_left);
    ClientToScreen(hwnd, &mut bottom_right);
    let screen = RECT {
        left: top_left.x,
        top: top_left.y,
        right: bottom_right.x,
        bottom: bottom_right.y,
    };
    ClipCursor(&screen);
}

/// Keeps the pointer hidden over the window while it is locked (`WM_SETCURSOR`).
///
/// # Safety
///
/// Called on a window's thread.
pub(super) unsafe fn hide() {
    SetCursor(std::ptr::null_mut());
}

/// The mouse report of a `WM_INPUT` whose `lparam` is `raw`; `None` for a report of another
/// device, or one that could not be read.
///
/// # Safety
///
/// `raw` is the `lparam` of a `WM_INPUT` being handled now.
pub(super) unsafe fn read(raw: LPARAM) -> Option<(RawMouseReport, (i32, i32))> {
    let mut input: RAWINPUT = std::mem::zeroed();
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    let read = GetRawInputData(
        raw as HRAWINPUT,
        RID_INPUT,
        (&mut input as *mut RAWINPUT).cast(),
        &mut size,
        std::mem::size_of::<RAWINPUTHEADER>() as u32,
    );
    if read == u32::MAX || read == 0 || input.header.dwType != RIM_TYPEMOUSE {
        return None;
    }
    let mouse = input.data.mouse;
    let buttons = mouse.Anonymous.Anonymous;
    let report = RawMouseReport {
        flags: mouse.usFlags,
        button_flags: buttons.usButtonFlags,
        button_data: buttons.usButtonData,
        last_x: mouse.lLastX,
        last_y: mouse.lLastY,
    };
    let screen = if mouse.usFlags & MOUSE_VIRTUAL_DESKTOP != 0 {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    } else {
        (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
    };
    Some((report, screen))
}

/// Whether the user swapped the primary and secondary mouse buttons.
///
/// # Safety
///
/// A plain Win32 call.
pub(super) unsafe fn buttons_swapped() -> bool {
    GetSystemMetrics(SM_SWAPBUTTON) != 0
}
