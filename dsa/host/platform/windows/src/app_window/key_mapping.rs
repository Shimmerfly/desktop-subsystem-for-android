//! The keyboard to touch map on an app's windows: the window host's side of
//! [`dsa_host_core::key_map`].
//!
//! The window host watches the user's maps on the service's local API
//! ([`dsa_host_core::key_map_follow`]), so the Games page's switch, an import or a deletion
//! reaches open windows the moment it is made. What the map does with each key and mouse button, the shortcuts, the
//! editor and what the overlay shows are [`KeyMapWindows`]'s; this file is the Windows part:
//! the UI thread's message loop hands every key and mouse button message of a task window to
//! [`intercept`] before it translates or dispatches it, a key the map takes never makes a
//! character or reaches the app, and the map's touches go to the guest as multi-touch pointer
//! events in the task's own pixels, so they land on the same part of the app whatever the
//! window's size or its monitor's scale.
//!
//! Ctrl+Shift+K turns the map on or off while the user plays, Ctrl+Shift+H shows or hides the
//! key hints over the game, and Ctrl+Shift+E (or the window menu's "Key mapping") opens the
//! editor over the game window. The hints, the editor and the short notes are drawn on a
//! layered window the task window owns, placed over its client area; it lets the pointer
//! through except while the editor is open, and it is destroyed when nothing shows, so it
//! holds no memory while the user just plays.
//!
//! Ctrl+Shift+M turns the map's mouse view on or off: the task window then locks its pointer
//! (`super::pointer`, the same lock an app's pointer capture takes) and hands the mouse's raw
//! motion back here ([`view_motion`]), where it drags the view's touch.
//!
//! While a text field of the app has the focus, the map takes no key, so the user can type.
//!
//! `dsa key` presses keys in a task window through the window manager ([`press_keys`]): they go
//! through the same map, without the shortcuts, whether or not the window has the focus, and
//! the window is never activated for them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use dsa_host_core::input::{InputEvent, PointerEvent};
use dsa_host_core::key_map::{EditorPart, KeyMap, MapEnd, Modifiers, ShortcutStyle};
use dsa_host_core::key_map_follow::{self, KeyMapSaver};
use dsa_host_core::key_map_overlay::OverlayStyle;
use dsa_host_core::key_map_windows::{
    EditorCommand, EditorMenuEntry, Effects, KeyMapWindows, MouseCapture, MouseState, Scene,
    NOTE_TIME,
};
use dsa_host_core::keys::{KeyEvent, KeysOutcome};
use dsa_host_core::ui_text::key_map::{key_map_text, KeyMapText};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    ScreenToClient, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, MapVirtualKeyW, ReleaseCapture, SetCapture, MAPVK_VSC_TO_VK_EX,
    VK_CONTROL, VK_F4, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU, VK_PROCESSKEY, VK_RBUTTON,
    VK_RWIN, VK_SHIFT, VK_XBUTTON1, VK_XBUTTON2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW, IsIconic,
    IsWindowVisible, KillTimer, LoadCursorW, PostMessageW, RegisterClassExW,
    RegisterWindowMessageW, SetCursor, SetTimer, SetWindowLongPtrW, ShowWindow,
    UpdateLayeredWindow, GWL_EXSTYLE, HTCLIENT, IDC_ARROW, IDC_CROSS, IDC_SIZEALL, IDC_SIZENWSE,
    MA_NOACTIVATE, MSG, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN,
    WM_XBUTTONUP, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use super::accessibility::ApiConnect;
use super::keys::guest_key;
use crate::compositor::fluent_menu::{self, MenuEntry, MenuItem};
use crate::compositor::log::{input_trace, input_trace_on, note, CompositorLogger};

pub use dsa_host_core::key_map_windows::TaskFrame;

/// The `WM_SYSCOMMAND` of the window menu's "Key mapping" item, beside the Android items'
/// (which end at 0xE060), with its low four bits zero as Windows wants.
pub const MENU_COMMAND: u32 = 0xE070;

/// The task window's timer that sends the touches that come later (a swipe's moves, a
/// repeat's taps).
const TOUCH_TIMER: usize = 0x4b4d;

/// The overlay's timer that ends a note.
const NOTE_TIMER: usize = 0x4b4e;

/// The build the window host names itself by when it watches and saves the maps.
const BUILD: &str = "dsa-app-window key map";

/// What the window says of its task's frame, by window.
pub type FrameOf = unsafe fn(HWND) -> Option<TaskFrame>;

/// Locks a window's pointer for its mouse view (`true`), or lets it go.
pub type ViewLock = unsafe fn(HWND, bool);

/// The windows' maps on the UI thread.
struct State {
    package: String,
    host: KeyMapWindows<isize>,
    /// Where the maps the watch brings wait for the UI thread.
    arrived: Arc<Mutex<Option<Vec<KeyMap>>>>,
    /// Keeps the maps the user makes in the service.
    saver: KeyMapSaver,
    events: Sender<InputEvent>,
    frame_of: FrameOf,
    view_lock: ViewLock,
    /// The layered window over each task window, while something shows on it.
    overlays: HashMap<isize, Overlay>,
    painter: Option<Painter>,
    logger: Option<Arc<CompositorLogger>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// The message the watching thread posts to the UI thread's message window when the maps
/// changed.
pub fn map_changed_message() -> u32 {
    thread_local! {
        static MESSAGE: u32 = {
            let name: Vec<u16> = "DSA.KeyMapChanged".encode_utf16().chain([0]).collect();
            // SAFETY: a NUL-terminated name.
            unsafe { RegisterWindowMessageW(name.as_ptr()) }
        };
    }
    MESSAGE.with(|message| *message)
}

fn text() -> KeyMapText {
    key_map_text(crate::ui_language::user_language())
}

/// Starts the key map for the windows of `package` on this (the UI) thread: a thread watches
/// the maps on the local API (`api`) and posts [`map_changed_message`] to `wake` when they
/// change. Without `api` there is no map.
pub fn start(
    package: &str,
    api: Option<ApiConnect>,
    events: Sender<InputEvent>,
    frame_of: FrameOf,
    view_lock: ViewLock,
    wake: isize,
    logger: Option<Arc<CompositorLogger>>,
) {
    let Some(api) = api else {
        return;
    };
    let arrived: Arc<Mutex<Option<Vec<KeyMap>>>> = Arc::default();
    let log: key_map_follow::Log = {
        let logger = logger.clone();
        Arc::new(move |line: &str| note(logger.as_deref(), line))
    };
    let delivered = Arc::clone(&arrived);
    let on_maps = Box::new(move |maps: Vec<KeyMap>| {
        *delivered.lock().unwrap_or_else(|e| e.into_inner()) = Some(maps);
        // SAFETY: posting to a window of another thread; a stale handle only fails.
        unsafe {
            PostMessageW(wake as HWND, map_changed_message(), 0, 0);
        }
    });
    let saver = KeyMapSaver::new(api.clone(), BUILD, log.clone());
    // The watch is made again when the Service Control Manager says the service started.
    let starts = Box::new(crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME));
    if let Err(why) = key_map_follow::follow(
        api,
        starts,
        BUILD,
        "dsa-app-window-key-map",
        on_maps,
        saver.clone(),
        log,
    ) {
        note(
            logger.as_deref(),
            &format!("key map: could not start watching the maps: {why}"),
        );
        return;
    }
    STATE.with(|state| {
        *state.borrow_mut() = Some(State {
            package: package.to_string(),
            host: KeyMapWindows::new(ShortcutStyle::Control, text()),
            arrived,
            saver,
            events,
            frame_of,
            view_lock,
            overlays: HashMap::new(),
            painter: None,
            logger,
        });
    });
}

/// Runs `f` on the state, unless there is none or it is in use (a call made from inside
/// another, which then has already acted). The words follow the user's language.
fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with(|state| match state.try_borrow_mut() {
        Ok(mut state) => state.as_mut().map(|state| {
            state.host.set_text(text());
            f(state)
        }),
        Err(_) => None,
    })
}

/// A task window opened.
pub fn window_opened(window: isize, task_id: i32) {
    with_state(|state| {
        let package = state.package.clone();
        let out = state.host.window_opened(window, &package, task_id);
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// A task window is closing: its touches lift and its overlay goes.
pub fn window_closed(window: isize) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: the window is still live on this thread while it closes.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.window_closed(window, &frame);
        // SAFETY: the window is still live on this thread while it closes.
        unsafe { KillTimer(window as HWND, TOUCH_TIMER) };
        state.send(&out.input);
        if let Some(overlay) = state.overlays.remove(&window) {
            overlay.destroy();
        }
    });
}

/// The map changed in the service: every window takes it.
pub fn map_arrived() {
    with_state(|state| {
        let Some(maps) = state
            .arrived
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return;
        };
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.set_maps(&maps, &frame);
        // SAFETY: the windows are live on this thread.
        unsafe { state.apply(out) };
    });
}

/// A text field of the app took the keyboard focus in the window's task, or lost it.
pub fn text_field(window: isize, focused: bool) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.text_field(window, focused, &frame);
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// The window can no longer count on hearing the releases of what the map holds (it lost the
/// keyboard focus, a loop of the system's own took over its keys, another window took the
/// mouse): the touches the map holds lift, as
/// [`dsa_host_core::key_map::TouchMapper::end`] says for `why`.
pub fn ended(window: isize, why: MapEnd) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.ended(window, why, &frame);
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// The mouse moved by (`dx`, `dy`) of its own counts while the window's pointer is locked for
/// the mouse view: the view's touch drags by it.
pub fn view_motion(window: isize, dx: f32, dy: f32) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.view_motion(window, dx, dy, &frame);
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// The window's pointer lock took the mouse's motion from the mouse view (an app took pointer
/// capture): the view's touch lifts, and the view stays on.
pub fn view_lost(window: isize) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.view_lost(window, &frame);
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// Keys `dsa key` presses in a task window (`down`), or releases, as the keyboard's would
/// there: through the window's key map, which touches for a key it takes and sends the others
/// to the app as key events. Nothing activates or focuses the window. How the window took
/// them, for the press's answer; `None` when no key map runs for the window, and the caller
/// sends the keys to the app itself.
pub fn press_keys(window: isize, key_codes: &[u32], down: bool) -> Option<KeysOutcome> {
    with_state(|state| {
        if !state.host.has(window) {
            return None;
        }
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let (outcome, out) = state
            .host
            .press_keys(window, key_codes, down, &frame, Instant::now());
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
        Some(outcome)
    })
    .flatten()
}

/// The window moved, changed size or was minimized or restored: its overlay follows.
pub fn window_moved(window: isize) {
    with_state(|state| {
        if state.overlays.contains_key(&window) {
            // SAFETY: the window is live on this thread.
            unsafe { state.redraw(window as HWND) };
        }
    });
}

/// The window menu's "Key mapping": opens the editor, or closes it and keeps what it made.
pub fn toggle_editor(window: isize) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state
            .host
            .toggle_editor(window, true, &frame, Instant::now());
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// Takes a key or mouse button message of a task window before it is translated or
/// dispatched, when the map is the window's: true when the message is taken, and must go no
/// further.
///
/// # Safety
///
/// `message` was just taken from this thread's queue.
pub unsafe fn intercept(message: &MSG) -> bool {
    let hwnd = message.hwnd;
    if !STATE.with(|state| {
        state
            .try_borrow()
            .ok()
            .and_then(|state| state.as_ref().map(|state| state.host.has(hwnd as isize)))
            .unwrap_or(false)
    }) {
        return false;
    }
    match message.message {
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let down = matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN);
            key_message(hwnd, message.wParam, message.lParam, down)
        }
        // The left button works a control only while the mouse view has the mouse; the map
        // says no otherwise, and the click goes on to the window as before.
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => {
            mouse_message(hwnd, 1, message.message != WM_LBUTTONUP)
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP => {
            mouse_message(hwnd, 2, message.message != WM_RBUTTONUP)
        }
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK | WM_MBUTTONUP => {
            mouse_message(hwnd, 4, message.message != WM_MBUTTONUP)
        }
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
            let button = if (message.wParam >> 16) & 0xffff == 2 {
                16
            } else {
                8
            };
            mouse_message(hwnd, button, message.message != WM_XBUTTONUP)
        }
        WM_TIMER if message.wParam == TOUCH_TIMER => {
            with_state(|state| {
                let frame_of = state.frame_of;
                let frame = |hwnd: isize| frame_of(hwnd as HWND);
                let out = state.host.tick(hwnd as isize, &frame, Instant::now());
                state.apply(out);
            });
            true
        }
        _ => false,
    }
}

/// The guest's key code of a key message, with the key under an input method's
/// `VK_PROCESSKEY` found from its scan code.
unsafe fn key_code(wparam: WPARAM, lparam: LPARAM) -> Option<u32> {
    let scan = ((lparam >> 16) & 0xff) as u32;
    let extended = lparam & (1 << 24) != 0;
    let mut vk = wparam as u16;
    if vk == VK_PROCESSKEY {
        let with_prefix = if extended { scan | 0xe000 } else { scan };
        vk = MapVirtualKeyW(with_prefix, MAPVK_VSC_TO_VK_EX) as u16;
    }
    guest_key(vk, scan, extended)
}

fn held(key: u16) -> bool {
    // SAFETY: reads the thread's keyboard state.
    unsafe { GetKeyState(i32::from(key)) < 0 }
}

unsafe fn key_message(hwnd: HWND, wparam: WPARAM, lparam: LPARAM, down: bool) -> bool {
    let Some(code) = key_code(wparam, lparam) else {
        return false;
    };
    // Alt+F4 always closes the window.
    if wparam as u16 == VK_F4 && held(VK_MENU) {
        return false;
    }
    let modifiers = Modifiers {
        ctrl: held(VK_CONTROL),
        shift: held(VK_SHIFT),
        alt: held(VK_MENU),
        meta: held(VK_LWIN) || held(VK_RWIN),
    };
    with_state(|state| {
        let frame_of = state.frame_of;
        let frame = |hwnd: isize| frame_of(hwnd as HWND);
        let (taken, out) =
            state
                .host
                .key(hwnd as isize, code, down, modifiers, &frame, Instant::now());
        state.apply(out);
        taken
    })
    .unwrap_or(false)
}

unsafe fn mouse_message(hwnd: HWND, button: u32, down: bool) -> bool {
    let mouse = MouseState {
        has_capture: GetCapture() == hwnd,
        buttons_held: held(VK_LBUTTON)
            || held(VK_RBUTTON)
            || held(VK_MBUTTON)
            || held(VK_XBUTTON1)
            || held(VK_XBUTTON2),
        view_has_mouse: super::window::view_has_mouse(hwnd),
    };
    let Some((taken, capture)) = with_state(|state| {
        let frame_of = state.frame_of;
        let frame = |hwnd: isize| frame_of(hwnd as HWND);
        let (taken, mut out) =
            state
                .host
                .mouse(hwnd as isize, button, down, mouse, &frame, Instant::now());
        // Taking or releasing the capture sends the window a message at once, so it is done
        // once the map's state is put down.
        let capture = out.capture.take();
        state.apply(out);
        (taken, capture)
    }) else {
        return false;
    };
    match capture {
        Some((_, MouseCapture::Take)) => {
            SetCapture(hwnd);
        }
        Some((_, MouseCapture::Release)) => {
            ReleaseCapture();
        }
        None => {}
    }
    taken
}

impl State {
    /// Sends the map's touches to the guest.
    fn send(&self, events: &[PointerEvent]) {
        for event in events {
            if input_trace_on() {
                input_trace(
                    "app.keymap",
                    event.task_id,
                    &format!(
                        "phase={:?} pointer={:#x} x={:.1} y={:.1}",
                        event.action, event.pointer_id, event.x, event.y
                    ),
                );
            }
            // The sender ends only when the window host stops; input then has nowhere to go.
            let _ = self.events.send(InputEvent::Pointer(*event));
        }
    }

    /// Sends the keys of `dsa key` the map did not take to the guest, after its touches.
    fn send_keys(&self, events: &[KeyEvent]) {
        for event in events {
            let _ = self.events.send(InputEvent::Key(*event));
        }
    }

    /// Does what the map asked for after a call. The mouse capture is the caller's.
    ///
    /// # Safety
    ///
    /// The windows named are live windows of this thread.
    unsafe fn apply(&mut self, out: Effects<isize>) {
        for line in &out.log {
            note(self.logger.as_deref(), line);
        }
        self.send(&out.input);
        self.send_keys(&out.keys);
        if let Some(map) = out.save {
            self.saver.save(map);
        }
        // The touches the mouse view lifted are out first; then its pointer lock follows.
        for (window, on) in out.view_lock {
            (self.view_lock)(window as HWND, on);
        }
        for window in out.timers {
            self.schedule(window as HWND);
        }
        for window in out.redraw {
            self.redraw(window as HWND);
        }
    }

    unsafe fn schedule(&self, hwnd: HWND) {
        match self.host.touch_due(hwnd as isize) {
            Some(due) => {
                let wait = due.saturating_duration_since(Instant::now()).as_millis();
                SetTimer(hwnd, TOUCH_TIMER, (wait as u32).max(1), None);
            }
            None => {
                KillTimer(hwnd, TOUCH_TIMER);
            }
        }
    }

    /// Draws the overlay over `hwnd` as it is now, makes it, or destroys it when nothing
    /// shows.
    unsafe fn redraw(&mut self, hwnd: HWND) {
        let frame_of = self.frame_of;
        let frame = |window: isize| frame_of(window as HWND);
        let scene = if IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 {
            None
        } else {
            self.host.scene(hwnd as isize, &frame, Instant::now())
        };
        let Some(scene) = scene else {
            if let Some(overlay) = self.overlays.remove(&(hwnd as isize)) {
                overlay.destroy();
            }
            return;
        };
        let mut client = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        GetClientRect(hwnd, &mut client);
        let size = (
            (client.right - client.left).max(1) as u32,
            (client.bottom - client.top).max(1) as u32,
        );
        let mut origin = POINT { x: 0, y: 0 };
        ClientToScreen(hwnd, &mut origin);
        if let std::collections::hash_map::Entry::Vacant(entry) = self.overlays.entry(hwnd as isize)
        {
            if let Some(overlay) = Overlay::create(hwnd) {
                entry.insert(overlay);
            }
        }
        let Some(overlay) = self.overlays.get(&(hwnd as isize)) else {
            return;
        };
        overlay.set_editing(scene.editing);
        if scene.note.is_some() {
            SetTimer(overlay.hwnd, NOTE_TIMER, NOTE_TIME.as_millis() as u32, None);
        }
        if self.painter.is_none() {
            match Painter::new() {
                Ok(painter) => self.painter = Some(painter),
                Err(why) => {
                    note(
                        self.logger.as_deref(),
                        &format!("key map: cannot draw over the game: {why}"),
                    );
                    return;
                }
            }
        }
        let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        if let Some(painter) = &self.painter {
            if let Err(why) = painter.draw(overlay.hwnd, (origin.x, origin.y), size, dpi, &scene) {
                note(
                    self.logger.as_deref(),
                    &format!("key map: drawing over the game failed: {why}"),
                );
            }
        }
    }

    /// The task window the overlay window `overlay` belongs to.
    fn owner_of(&self, overlay: HWND) -> Option<HWND> {
        self.overlays
            .iter()
            .find(|(_, known)| known.hwnd == overlay)
            .map(|(hwnd, _)| *hwnd as HWND)
    }
}

/// The layered window over a task window's client area.
struct Overlay {
    hwnd: HWND,
}

impl Overlay {
    unsafe fn create(owner: HWND) -> Option<Overlay> {
        let class: Vec<u16> = "DsaKeyMapOverlay".encode_utf16().chain([0]).collect();
        thread_local! {
            static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        if !REGISTERED.with(|done| done.get()) {
            let window_class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(overlay_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: std::ptr::null_mut(),
                hIcon: std::ptr::null_mut(),
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class.as_ptr(),
                hIconSm: std::ptr::null_mut(),
            };
            RegisterClassExW(&window_class);
            REGISTERED.with(|done| done.set(true));
        }
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        (!hwnd.is_null()).then_some(Overlay { hwnd })
    }

    /// Lets the pointer through, or takes it for the editor.
    unsafe fn set_editing(&self, editing: bool) {
        let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
        let wanted = if editing {
            style & !WS_EX_TRANSPARENT
        } else {
            style | WS_EX_TRANSPARENT
        };
        if wanted != style {
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, wanted as isize);
        }
    }

    fn destroy(self) {
        // SAFETY: the overlay is a window of this thread.
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
            DestroyWindow(self.hwnd);
        }
    }
}

/// A point of an overlay message, in its (and its task window's) client pixels.
fn point_of(lparam: LPARAM) -> (f32, f32) {
    (
        f32::from((lparam & 0xffff) as u16 as i16),
        f32::from(((lparam >> 16) & 0xffff) as u16 as i16),
    )
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST => HTCLIENT as LRESULT,
        WM_TIMER if wparam == NOTE_TIMER => {
            KillTimer(hwnd, NOTE_TIMER);
            with_state(|state| {
                if let Some(owner) = state.owner_of(hwnd) {
                    state.redraw(owner);
                }
            });
            0
        }
        WM_SETCURSOR => {
            let mut point = POINT { x: 0, y: 0 };
            windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point);
            ScreenToClient(hwnd, &mut point);
            let cursor = with_state(|state| {
                let owner = state.owner_of(hwnd)?;
                let frame_of = state.frame_of;
                let frame = |window: isize| frame_of(window as HWND);
                state
                    .host
                    .editor_part(owner as isize, (point.x as f32, point.y as f32), &frame)
            })
            .flatten();
            let shape = match cursor {
                Some(EditorPart::Body) => IDC_SIZEALL,
                Some(EditorPart::Edge) => IDC_SIZENWSE,
                Some(EditorPart::SwipeEnd) => IDC_CROSS,
                None => IDC_ARROW,
            };
            SetCursor(LoadCursorW(std::ptr::null_mut(), shape));
            1
        }
        WM_LBUTTONDOWN => {
            let point = point_of(lparam);
            let dragging = with_state(|state| {
                let owner = state.owner_of(hwnd)?;
                let frame_of = state.frame_of;
                let frame = |window: isize| frame_of(window as HWND);
                let (dragging, out) = state.host.editor_press(owner as isize, point, &frame);
                state.apply(out);
                Some(dragging)
            })
            .flatten();
            if dragging == Some(true) {
                SetCapture(hwnd);
            }
            0
        }
        WM_MOUSEMOVE => {
            let point = point_of(lparam);
            with_state(|state| {
                let Some(owner) = state.owner_of(hwnd) else {
                    return;
                };
                let frame_of = state.frame_of;
                let frame = |window: isize| frame_of(window as HWND);
                let out = state.host.editor_drag(owner as isize, point, &frame);
                state.apply(out);
            });
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            with_state(|state| {
                if let Some(owner) = state.owner_of(hwnd) {
                    state.host.editor_release(owner as isize);
                }
            });
            0
        }
        WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            let button = match message {
                WM_MBUTTONDOWN => 4,
                _ if (wparam >> 16) & 0xffff == 2 => 16,
                _ => 8,
            };
            with_state(|state| {
                let Some(owner) = state.owner_of(hwnd) else {
                    return;
                };
                let out = state.host.editor_button(owner as isize, button);
                state.apply(out);
            });
            0
        }
        WM_RBUTTONUP => {
            editor_menu(hwnd, point_of(lparam));
            0
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

/// The editor's menu at `point` of the overlay `hwnd`: add a control there, or change or
/// remove the one there, then save or discard.
unsafe fn editor_menu(hwnd: HWND, point: (f32, f32)) {
    // What the menu is about, read before it opens: the menu runs its own message loop.
    let target = with_state(|state| {
        let owner = state.owner_of(hwnd)?;
        let frame_of = state.frame_of;
        let frame = |window: isize| frame_of(window as HWND);
        let menu = state.host.editor_menu(owner as isize, point, &frame)?;
        Some((owner, menu, state.host.text().menu_item))
    })
    .flatten();
    let Some((owner, menu, name)) = target else {
        return;
    };
    let entries: Vec<MenuEntry> = menu
        .entries
        .iter()
        .map(|entry| match entry {
            EditorMenuEntry::Separator => MenuEntry::Separator,
            EditorMenuEntry::Item {
                command,
                label,
                checked,
                shortcut,
            } => {
                let mut item = MenuItem::new(command.id(), label.clone()).with_check(*checked);
                if let Some(keys) = shortcut {
                    item = item.with_shortcut(*keys);
                }
                MenuEntry::Item(item)
            }
        })
        .collect();
    let mut screen = POINT {
        x: point.0 as i32,
        y: point.1 as i32,
    };
    ClientToScreen(hwnd, &mut screen);
    let chosen = fluent_menu::show(fluent_menu::Request {
        owner: hwnd as isize,
        anchor: fluent_menu::Anchor::Point {
            x: screen.x,
            y: screen.y,
        },
        entries: &entries,
        name,
        keyboard: false,
    });
    let Some(command) = chosen.and_then(EditorCommand::from_id) else {
        return;
    };
    with_state(|state| {
        let frame_of = state.frame_of;
        let frame = |window: isize| frame_of(window as HWND);
        let out = state
            .host
            .editor_command(owner as isize, &menu, command, &frame, Instant::now());
        state.apply(out);
    });
}

/// Direct2D and DirectWrite, for drawing the overlay into a bitmap.
struct Painter {
    factory: windows::Win32::Graphics::Direct2D::ID2D1Factory,
    target: windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget,
    write: windows::Win32::Graphics::DirectWrite::IDWriteFactory,
}

impl Painter {
    unsafe fn new() -> windows::core::Result<Painter> {
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
        };
        use windows::Win32::Graphics::Direct2D::{
            D2D1CreateFactory, ID2D1Factory, D2D1_FACTORY_TYPE_SINGLE_THREADED,
            D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
            D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
        };
        use windows::Win32::Graphics::DirectWrite::{
            DWriteCreateFactory, DWRITE_FACTORY_TYPE_SHARED,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let target = factory.CreateDCRenderTarget(&properties)?;
        let write = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        Ok(Painter {
            factory,
            target,
            write,
        })
    }

    /// Draws `scene` into a bitmap of `size` and shows it on the overlay `hwnd` at `origin`
    /// on the screen. `scale` is the monitor's (1.0 at 96 DPI).
    unsafe fn draw(
        &self,
        hwnd: HWND,
        origin: (i32, i32),
        size: (u32, u32),
        scale: f32,
        scene: &Scene,
    ) -> windows::core::Result<()> {
        let screen = GetDC(std::ptr::null_mut());
        let memory = CreateCompatibleDC(screen);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.0 as i32,
                biHeight: -(size.1 as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed()],
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(
            memory,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        let result = if bitmap.is_null() {
            Err(windows::core::Error::from_thread())
        } else {
            let old = SelectObject(memory, bitmap);
            let drawn = self.paint(memory, size, scale, scene);
            if drawn.is_ok() {
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let at = POINT {
                    x: origin.0,
                    y: origin.1,
                };
                let extent = SIZE {
                    cx: size.0 as i32,
                    cy: size.1 as i32,
                };
                let from = POINT { x: 0, y: 0 };
                UpdateLayeredWindow(
                    hwnd, screen, &at, &extent, memory, &from, 0, &blend, ULW_ALPHA,
                );
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            SelectObject(memory, old);
            DeleteObject(bitmap);
            drawn
        };
        DeleteDC(memory);
        ReleaseDC(std::ptr::null_mut(), screen);
        result
    }

    unsafe fn paint(
        &self,
        dc: windows_sys::Win32::Graphics::Gdi::HDC,
        size: (u32, u32),
        scale: f32,
        scene: &Scene,
    ) -> windows::core::Result<()> {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::RECT as WinRect;
        use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
        use windows::Win32::Graphics::Direct2D::{
            ID2D1StrokeStyle, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
            D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
        };
        use windows::Win32::Graphics::DirectWrite::{
            DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_WRAP,
        };
        use windows::Win32::Graphics::Gdi::HDC as WinHdc;
        use windows_numerics::Vector2;

        let color = |r: f32, g: f32, b: f32, a: f32| D2D1_COLOR_F { r, g, b, a };
        let target = &self.target;
        let bounds = WinRect {
            left: 0,
            top: 0,
            right: size.0 as i32,
            bottom: size.1 as i32,
        };
        target.BindDC(WinHdc(dc), &bounds)?;
        target.BeginDraw();
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        target.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
        let brush = target.CreateSolidColorBrush(&color(1.0, 1.0, 1.0, 1.0), None)?;
        let face: Vec<u16> = "Segoe UI".encode_utf16().chain([0]).collect();
        let locale: Vec<u16> = "en-us".encode_utf16().chain([0]).collect();
        let format = |px: f32, bold: bool| {
            self.write.CreateTextFormat(
                PCWSTR(face.as_ptr()),
                None,
                if bold {
                    DWRITE_FONT_WEIGHT_SEMI_BOLD
                } else {
                    DWRITE_FONT_WEIGHT_NORMAL
                },
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                px,
                PCWSTR(locale.as_ptr()),
            )
        };
        let text = |words: &str,
                    px: f32,
                    bold: bool,
                    rect: D2D_RECT_F,
                    colour: D2D1_COLOR_F|
         -> windows::core::Result<()> {
            let format = format(px, bold)?;
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            let wide: Vec<u16> = words.encode_utf16().collect();
            brush.SetColor(&colour);
            target.DrawText(
                &wide,
                &format,
                &rect,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                Default::default(),
            );
            Ok(())
        };
        let (width, height) = (size.0 as f32, size.1 as f32);
        let paint = |(r, g, b, a): (f32, f32, f32, f32)| color(r, g, b, a);
        let rect_of = |r: [f32; 4]| D2D_RECT_F {
            left: r[0],
            top: r[1],
            right: r[2],
            bottom: r[3],
        };
        if scene.editing {
            // The game shows dimmed under the editor, so the controls stand out.
            brush.SetColor(&paint(OverlayStyle::DIM));
            target.FillRectangle(&rect_of([0.0, 0.0, width, height]), &brush);
        }
        let line = OverlayStyle::LINE * scale;
        for mark in &scene.marks {
            let ellipse = D2D1_ELLIPSE {
                point: Vector2 {
                    X: mark.centre.0,
                    Y: mark.centre.1,
                },
                radiusX: mark.radius,
                radiusY: mark.radius,
            };
            if let Some((end_x, end_y)) = mark.swipe_end {
                brush.SetColor(&paint(OverlayStyle::SWIPE));
                target.DrawLine(
                    Vector2 {
                        X: mark.centre.0,
                        Y: mark.centre.1,
                    },
                    Vector2 { X: end_x, Y: end_y },
                    &brush,
                    line,
                    None::<&ID2D1StrokeStyle>,
                );
                let radius = OverlayStyle::SWIPE_END_RADIUS * scale;
                let end = D2D1_ELLIPSE {
                    point: Vector2 { X: end_x, Y: end_y },
                    radiusX: radius,
                    radiusY: radius,
                };
                target.FillEllipse(&end, &brush);
            }
            brush.SetColor(&paint(OverlayStyle::fill_of(mark.kind, scene.editing)));
            target.FillEllipse(&ellipse, &brush);
            let (outline, ring_width) = OverlayStyle::ring(mark.selected, mark.assigned, scale);
            brush.SetColor(&paint(outline));
            target.DrawEllipse(&ellipse, &brush, ring_width, None::<&ID2D1StrokeStyle>);
            let (box_half, px) = OverlayStyle::label(mark.radius, scale);
            let rect = rect_of([
                mark.centre.0 - box_half,
                mark.centre.1 - box_half,
                mark.centre.0 + box_half,
                mark.centre.1 + box_half,
            ]);
            text(&mark.label, px, true, rect, paint(OverlayStyle::LABEL))?;
        }
        let banner = |words: &str, top: f32| -> windows::core::Result<()> {
            let (outer, inner) = OverlayStyle::banner(width, top, scale);
            brush.SetColor(&paint(OverlayStyle::BANNER));
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect_of(outer),
                    radiusX: OverlayStyle::BANNER_RADIUS * scale,
                    radiusY: OverlayStyle::BANNER_RADIUS * scale,
                },
                &brush,
            );
            text(
                words,
                OverlayStyle::BANNER_TEXT_SIZE * scale,
                false,
                rect_of(inner),
                paint(OverlayStyle::BANNER_TEXT),
            )
        };
        let (instructions_top, note_top) = OverlayStyle::banner_tops(height, scale);
        if let Some(instructions) = &scene.instructions {
            banner(instructions, instructions_top)?;
        }
        if let Some(words) = &scene.note {
            banner(words, note_top)?;
        }
        target.EndDraw(None, None)?;
        let _ = &self.factory;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr44_the_editor_is_opened_by_a_window_menu_command_windows_does_not_use() {
        // An Android item's ID: low four bits zero, below Windows' own 0xF000 commands, and
        // none of the Android items'.
        const { assert!(MENU_COMMAND & 0xF == 0 && MENU_COMMAND < 0xF000) };
        for item in super::super::system_menu::ALL {
            assert_ne!(super::super::system_menu::command(item), MENU_COMMAND);
        }
    }
}
