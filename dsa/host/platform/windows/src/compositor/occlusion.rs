//! Which task windows the user cannot see although they are open and not minimized: on
//! another virtual desktop (cloaked by the desktop window manager), or wholly covered by the
//! windows above them.
//!
//! The window manager reads it from the task windows' own marks ([`window_marks`]), which any
//! process of the user may read, and the z-order of the desktop's top-level windows. A window
//! counts as covering only when it is visible, not minimized, not cloaked, and opaque to the
//! eye: a layered or click-through window (a translucent overlay, a notification, a tooltip)
//! may let the task show through, so it never counts. What a window covers is its frame as the
//! desktop window manager draws it, without the invisible resize borders `GetWindowRect`
//! includes, and only the part of a task window that is on a monitor counts as seen.
//!
//! [`window_marks`]: super::window_marks

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::Arc;

use dsa_host_core::compositor::shown_windows::{wholly_covered, ScreenRect};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetAncestor, GetMessageW, GetSystemMetrics, GetWindow, GetWindowLongPtrW,
    GetWindowRect, IsIconic, IsWindowVisible, PeekMessageW, PostThreadMessageW, CHILDID_SELF,
    EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_REORDER,
    EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, GA_ROOT, GWL_EXSTYLE, GW_HWNDPREV, MSG,
    OBJID_WINDOW, PM_NOREMOVE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, WINEVENT_OUTOFCONTEXT, WM_QUIT, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

use super::window_marks;

/// The most windows above a task window that are looked at; a desktop has far fewer.
const MAX_ABOVE: usize = 4096;

/// Whether the desktop window manager cloaks `hwnd`: on another virtual desktop, or hidden
/// by the shell.
unsafe fn cloaked(hwnd: HWND) -> bool {
    let mut value: u32 = 0;
    DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED as u32,
        &mut value as *mut u32 as *mut c_void,
        std::mem::size_of::<u32>() as u32,
    ) == 0
        && value != 0
}

/// The frame of `hwnd` as the desktop window manager draws it, or its window rectangle when
/// it does not say.
unsafe fn frame(hwnd: HWND) -> Option<ScreenRect> {
    let mut rect: RECT = std::mem::zeroed();
    let drawn = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS as u32,
        &mut rect as *mut RECT as *mut c_void,
        std::mem::size_of::<RECT>() as u32,
    ) == 0;
    if !drawn && GetWindowRect(hwnd, &mut rect) == 0 {
        return None;
    }
    Some((rect.left, rect.top, rect.right, rect.bottom))
}

/// Whether `hwnd` hides what is under it wherever it is.
unsafe fn covers(hwnd: HWND) -> bool {
    if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 || cloaked(hwnd) {
        return false;
    }
    let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    style & (WS_EX_LAYERED | WS_EX_TRANSPARENT) == 0
}

/// The part of the screen any monitor shows.
unsafe fn desktop() -> ScreenRect {
    let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
    let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
    (
        left,
        top,
        left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
        top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
    )
}

/// The task windows (by the task each shows, as the window marks it) that are open and not
/// minimized but that the user cannot see now: cloaked, or wholly covered by the windows above.
pub fn hidden_task_windows() -> BTreeSet<i32> {
    let mut hidden = BTreeSet::new();
    // SAFETY: reads of other windows' state, which fail harmlessly for a window that has gone
    // meanwhile; nothing is written.
    unsafe {
        let screen = desktop();
        for (hwnd, task_id) in window_marks::task_windows() {
            let hwnd = hwnd as HWND;
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                // Not shown at all; a minimized window is the window host's to report.
                continue;
            }
            if cloaked(hwnd) {
                hidden.insert(task_id);
                continue;
            }
            let Some((left, top, right, bottom)) = frame(hwnd) else {
                continue;
            };
            let target = (
                left.max(screen.0),
                top.max(screen.1),
                right.min(screen.2),
                bottom.min(screen.3),
            );
            let mut above = Vec::new();
            let mut next = GetWindow(hwnd, GW_HWNDPREV);
            while !next.is_null() && above.len() < MAX_ABOVE {
                if covers(next) {
                    if let Some(rect) = frame(next) {
                        above.push(rect);
                    }
                }
                next = GetWindow(next, GW_HWNDPREV);
            }
            if wholly_covered(target, &above) {
                hidden.insert(task_id);
            }
        }
    }
    hidden
}

/// The window events after which what covers a task window may have changed: a window shown,
/// hidden, destroyed, moved, resized, raised, minimized, restored or cloaked, a new foreground
/// window, another desktop. Each pair is a range of event numbers, hooked as one.
const COVER_EVENTS: [(u32, u32); 6] = [
    (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
    (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
    (EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_DESKTOPSWITCH),
    // Destroyed, shown, hidden and reordered are four numbers in a row.
    (EVENT_OBJECT_DESTROY, EVENT_OBJECT_REORDER),
    (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
    (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
];

thread_local! {
    /// What the hook thread's callback tells.
    static COVERS_CHANGED: std::cell::RefCell<Option<Arc<dyn Fn() + Send + Sync>>> =
        const { std::cell::RefCell::new(None) };
}

/// The hook's callback, on the hook's own thread. An object event about anything but a
/// top-level window (the cursor, a caret, a control inside a window) covers nothing, and is
/// let go at once.
unsafe extern "system" fn cover_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if event >= EVENT_OBJECT_DESTROY {
        if id_object != OBJID_WINDOW || id_child != CHILDID_SELF as i32 || hwnd.is_null() {
            return;
        }
        // SAFETY: reads the window's parentage, which fails harmlessly for a window that
        // has gone.
        if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
            return;
        }
    }
    COVERS_CHANGED.with(|changed| {
        if let Some(changed) = changed.borrow().as_ref() {
            changed();
        }
    });
}

/// Hears the desktop's window events that can change which task windows are covered, and
/// tells `changed` of each, on a thread of its own that sleeps in its message loop between
/// them. Windows delivers these hooks only to a thread that runs a message loop, and the
/// window manager's other threads run none. Dropping it unhooks and ends the thread.
pub struct CoverEvents {
    thread: Option<std::thread::JoinHandle<()>>,
    thread_id: u32,
}

impl CoverEvents {
    pub fn start(changed: Arc<dyn Fn() + Send + Sync>) -> Result<CoverEvents, String> {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("dsa-wm-covers".into())
            .spawn(move || {
                COVERS_CHANGED.with(|slot| *slot.borrow_mut() = Some(changed));
                // SAFETY: out-of-context hooks with a callback of the right signature, on
                // this thread, which runs the message loop they are delivered through.
                let hooks: Vec<HWINEVENTHOOK> = COVER_EVENTS
                    .iter()
                    .map(|(first, last)| unsafe {
                        SetWinEventHook(
                            *first,
                            *last,
                            std::ptr::null_mut(),
                            Some(cover_event),
                            0,
                            0,
                            WINEVENT_OUTOFCONTEXT,
                        )
                    })
                    .collect();
                let hooked = hooks.iter().all(|hook| !hook.is_null());
                // SAFETY: a look that makes this thread's message queue, so the WM_QUIT that
                // ends it can be posted from the moment it says it started.
                unsafe {
                    let mut message: MSG = std::mem::zeroed();
                    PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                }
                // SAFETY: a plain call.
                let thread_id = unsafe { GetCurrentThreadId() };
                let _ = started_tx.send(hooked.then_some(thread_id));
                if hooked {
                    // SAFETY: the thread's own message loop, which ends on WM_QUIT.
                    unsafe {
                        let mut message: MSG = std::mem::zeroed();
                        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                            DispatchMessageW(&message);
                        }
                    }
                }
                for hook in hooks.into_iter().filter(|hook| !hook.is_null()) {
                    // SAFETY: a hook this thread set.
                    unsafe { UnhookWinEvent(hook) };
                }
                COVERS_CHANGED.with(|slot| slot.borrow_mut().take());
            })
            .map_err(|e| format!("could not start the thread that hears window moves: {e}"))?;
        match started_rx.recv() {
            Ok(Some(thread_id)) => Ok(CoverEvents {
                thread: Some(thread),
                thread_id,
            }),
            _ => {
                let _ = thread.join();
                Err("Windows refused the hooks on window moves".into())
            }
        }
    }
}

impl Drop for CoverEvents {
    fn drop(&mut self) {
        // SAFETY: a plain call to a thread this started, which made its queue before it said
        // it had; its loop ends on WM_QUIT.
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
