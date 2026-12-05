//! The keyboard to touch map on an app's windows: the window host's side of
//! [`dsa_host_core::key_map`].
//!
//! The window host reads its app's map from the service's local API, and again each time the
//! service says the settings were saved, so the Games page's switch, an import or a deletion
//! reaches open windows without a restart. Each task window has a [`TouchMapper`]. The UI thread's message loop
//! hands every key and mouse button message of a task window to [`intercept`] before it
//! translates or dispatches it: a key the map takes never makes a character or reaches the
//! app; the mapper's touches go to the guest as multi-touch pointer events in the task's own
//! pixels, so they land on the same part of the app whatever the window's size or its
//! monitor's scale.
//!
//! Ctrl+Shift+K turns the map on or off while the user plays, Ctrl+Shift+H shows or hides the
//! key hints over the game, and Ctrl+Shift+E (or the window menu's "Key mapping") opens the
//! editor over the game window. The hints, the editor and the short notes are drawn on a
//! layered window the task window owns, placed over its client area; it lets the pointer
//! through except while the editor is open, and it is destroyed when nothing shows, so it
//! holds no memory while the user just plays.
//!
//! While a text field of the app has the focus, the map takes no key, so the user can type.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::follower::follow_status;
use dsa_host_core::host_api::{HostApiClient, StatusNews};
use dsa_host_core::input::{InputEvent, PointerAction, PointerEvent, PointerTool};
use dsa_host_core::key_map::{
    self, editor_hit, marks, shortcut, ControlKind, EditorKey, EditorPart, KeyMap, KeyMapEditor,
    MapEnd, MapShortcut, Mark, Touch, TouchMapper, TouchPhase, Trigger, REPEAT_CHOICES,
};
use dsa_host_core::ui_text::key_map::{key_map_text, KeyMapText};
use dsa_transport::Stop;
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
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_NCHITTEST, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::accessibility::ApiConnect;
use super::keys::guest_key;
use crate::compositor::fluent_menu::{self, MenuEntry, MenuItem};
use crate::compositor::log::{input_trace, input_trace_on, note, CompositorLogger};

/// The `WM_SYSCOMMAND` of the window menu's "Key mapping" item, beside the Android items'
/// (which end at 0xE060), with its low four bits zero as Windows wants.
pub const MENU_COMMAND: u32 = 0xE070;

/// The task window's timer that sends the touches that come later (a tap's lift, a swipe's
/// moves, a repeat's taps).
const TOUCH_TIMER: usize = 0x4b4d;

/// The overlay's timer that ends a note.
const NOTE_TIMER: usize = 0x4b4e;

/// How long a note ("Key mapping on") shows.
const NOTE_TIME: Duration = Duration::from_millis(1500);

/// How long reading or saving the map waits for the service.
const API_TIMEOUT: Duration = Duration::from_secs(5);

/// The build the window host names itself by when it reads and saves the map.
const BUILD: &str = "dsa-app-window key map";

/// Where a task's frame is in its window: its size in the task's own pixels, and where it
/// shows in the window's client area (left, top, width, height, in client pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TaskFrame {
    pub task_size: (u32, u32),
    pub in_client: (f32, f32, f32, f32),
}

/// What the window says of its task's frame, by window.
pub type FrameOf = unsafe fn(HWND) -> Option<TaskFrame>;

/// One task window's map.
struct MappedWindow {
    task_id: i32,
    mapper: TouchMapper,
    /// The key codes whose release is the map's, after a shortcut it took.
    swallow_up: Vec<u32>,
    overlay: Option<Overlay>,
    editor: Option<KeyMapEditor>,
    /// A short note over the game, and when it ends.
    note: Option<(String, Instant)>,
    text_field: bool,
    /// Whether the window took the mouse for a mapped button, so the button's release comes
    /// back to it wherever the pointer is then.
    captured: bool,
}

/// What a mouse button message asks of the window's mouse capture, done once the map's state
/// is put down (taking or releasing the capture sends the window a message at once).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MouseCapture {
    Take,
    Release,
}

/// The windows' maps on the UI thread.
struct State {
    /// The app's map as the service keeps it.
    map: KeyMap,
    /// Where the map read from the service waits for the UI thread.
    arrived: Arc<Mutex<Option<KeyMap>>>,
    /// Where a map to keep goes, to the thread that saves it.
    saves: Sender<KeyMap>,
    events: Sender<InputEvent>,
    frame_of: FrameOf,
    /// Whether the key hints show over the game while the map is on.
    hints: bool,
    windows: HashMap<isize, MappedWindow>,
    painter: Option<Painter>,
    logger: Option<Arc<CompositorLogger>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// The message the reading thread posts to the UI thread's message window when the map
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

/// Starts the key map for the windows of `package` on this (the UI) thread: a thread reads the
/// map from the local API (`api`) and posts [`map_changed_message`] to `wake`. Without `api`
/// there is no map.
pub fn start(
    package: &str,
    api: Option<ApiConnect>,
    events: Sender<InputEvent>,
    frame_of: FrameOf,
    wake: isize,
    logger: Option<Arc<CompositorLogger>>,
) {
    let Some(api) = api else {
        return;
    };
    let arrived: Arc<Mutex<Option<KeyMap>>> = Arc::default();
    let (saves, to_save) = mpsc::channel();
    {
        let (package, arrived, thread_logger) =
            (package.to_string(), Arc::clone(&arrived), logger.clone());
        let started = std::thread::Builder::new()
            .name("dsa-app-window-key-map".into())
            .spawn(move || follow(api, package, arrived, to_save, wake, thread_logger));
        if let Err(why) = started {
            note(
                logger.as_deref(),
                &format!("key map: could not start reading the map: {why}"),
            );
            return;
        }
    }
    STATE.with(|state| {
        *state.borrow_mut() = Some(State {
            map: KeyMap::empty(package),
            arrived,
            saves,
            events,
            frame_of,
            hints: true,
            windows: HashMap::new(),
            painter: None,
            logger,
        });
    });
}

/// Reads the app's map until the UI thread ends, and saves the maps it is handed.
///
/// The map is read when a watch of the status begins and each time it says the settings were
/// saved, which a change of a key map anywhere (the Games page, another window's editor) is.
/// Between watches the follower waits for the service to start ([`follow_status`]), and the
/// maps are saved on a thread of their own as they are handed. A map that could not be saved
/// is saved when the next watch begins. Nothing reads the map on a timer.
fn follow(
    api: ApiConnect,
    package: String,
    arrived: Arc<Mutex<Option<KeyMap>>>,
    to_save: Receiver<KeyMap>,
    wake: isize,
    logger: Option<Arc<CompositorLogger>>,
) {
    let last: Mutex<Option<KeyMap>> = Mutex::new(None);
    let unsaved: Mutex<Option<KeyMap>> = Mutex::new(None);
    let warned = AtomicBool::new(false);
    let publish = |map: KeyMap| {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref() != Some(&map) {
            *arrived.lock().unwrap_or_else(|e| e.into_inner()) = Some(map.clone());
            *last = Some(map);
            // SAFETY: posting to a window of another thread; a stale handle only fails.
            unsafe {
                PostMessageW(wake as HWND, map_changed_message(), 0, 0);
            }
        }
    };
    let failed = |why: &str| {
        if !warned.swap(true, Ordering::Relaxed) {
            note(
                logger.as_deref(),
                &format!("key map: cannot reach the service: {why}"),
            );
        }
    };
    let connect = || {
        let mut connector = api();
        HostApiClient::connect(&mut *connector, BUILD, API_TIMEOUT)
    };
    // Saves `map`, or reads the maps when there is none, and publishes the app's.
    let exchange = |map: Option<KeyMap>| {
        let result = connect().and_then(|mut client| match &map {
            Some(map) => client.set_key_map(map),
            None => client.key_maps(),
        });
        match result {
            Ok(maps) => {
                warned.store(false, Ordering::Relaxed);
                publish(key_map::map_of(&maps, &package));
            }
            Err(why) => {
                failed(&why.to_string());
                if let Some(map) = map {
                    // Kept for the next watch, unless a newer map came meanwhile.
                    unsaved
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_or_insert(map);
                }
            }
        }
    };
    // The UI thread ending drops the sender of the maps, which ends the saving thread, and its
    // stop ends the watch.
    let stop = Stop::new();
    thread::scope(|scope| {
        let saving = thread::Builder::new()
            .name("dsa-app-window-key-map-save".into())
            .spawn_scoped(scope, || {
                // The receiver moves to this thread, which alone reads it.
                let to_save = to_save;
                while let Ok(map) = to_save.recv() {
                    // Only the newest of the maps handed meanwhile is saved.
                    let map = to_save.try_iter().last().unwrap_or(map);
                    unsaved.lock().unwrap_or_else(|e| e.into_inner()).take();
                    exchange(Some(map));
                }
                stop.stop();
            });
        if let Err(why) = saving {
            note(
                logger.as_deref(),
                &format!("key map: the maps made here cannot be saved: {why}"),
            );
            stop.stop();
            return;
        }
        // Whether the next status begins a watch, when the map is read again.
        let begins = AtomicBool::new(true);
        follow_status(
            &stop,
            &mut crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME),
            || connect().map_err(|why| why.to_string()),
            |news| {
                let read = match news {
                    StatusNews::Status(_) => begins.swap(false, Ordering::Relaxed),
                    StatusNews::SettingsChanged => true,
                    StatusNews::AndroidVersionsChanged => false,
                };
                if read {
                    let map = unsaved.lock().unwrap_or_else(|e| e.into_inner()).take();
                    exchange(map);
                }
            },
            |why| {
                begins.store(true, Ordering::Relaxed);
                failed(why);
            },
        );
    });
}

/// Runs `f` on the state, unless there is none or it is in use (a call made from inside
/// another, which then has already acted).
fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with(|state| match state.try_borrow_mut() {
        Ok(mut state) => state.as_mut().map(f),
        Err(_) => None,
    })
}

/// A task window opened.
pub fn window_opened(window: isize, task_id: i32) {
    let hwnd = window as HWND;
    with_state(|state| {
        let mapper = TouchMapper::new(state.map.clone());
        state.windows.insert(
            hwnd as isize,
            MappedWindow {
                task_id,
                mapper,
                swallow_up: Vec::new(),
                overlay: None,
                editor: None,
                note: None,
                text_field: false,
                captured: false,
            },
        );
        // SAFETY: the window is live on this thread.
        unsafe { state.redraw(hwnd) };
    });
}

/// A task window is closing: its touches lift and its overlay goes.
pub fn window_closed(window: isize) {
    let hwnd = window as HWND;
    with_state(|state| {
        let frame = state.frame(hwnd);
        if let Some(mut window) = state.windows.remove(&(hwnd as isize)) {
            let lifted = window.mapper.end(MapEnd::WindowClosed);
            // SAFETY: the window is still live on this thread while it closes.
            unsafe { KillTimer(hwnd, TOUCH_TIMER) };
            state.send(
                window.task_id,
                frame.map_or((1, 1), |f| f.task_size),
                &lifted,
                None,
            );
            if let Some(overlay) = window.overlay.take() {
                overlay.destroy();
            }
        }
    });
}

/// The map changed in the service: every window takes it, but for one being edited.
pub fn map_arrived() {
    with_state(|state| {
        let Some(map) = state
            .arrived
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return;
        };
        state.map = map;
        let hwnds: Vec<isize> = state.windows.keys().copied().collect();
        for hwnd in hwnds {
            let map = state.map.clone();
            let frame = unsafe { (state.frame_of)(hwnd as HWND) };
            if let Some(window) = state.windows.get_mut(&hwnd) {
                let lifted = window.mapper.set_map(map);
                let task_id = window.task_id;
                state.send(
                    task_id,
                    frame.map_or((1, 1), |f| f.task_size),
                    &lifted,
                    Some(hwnd as HWND),
                );
            }
            // SAFETY: the window is live on this thread.
            unsafe { state.redraw(hwnd as HWND) };
        }
    });
}

/// A text field of the app took the keyboard focus in the window's task, or lost it.
pub fn text_field(window: isize, focused: bool) {
    let hwnd = window as HWND;
    with_state(|state| {
        let frame = unsafe { (state.frame_of)(hwnd) };
        let Some(window) = state.windows.get_mut(&(hwnd as isize)) else {
            return;
        };
        window.text_field = focused;
        let lifted = window.mapper.set_text_field(focused);
        let task_id = window.task_id;
        state.send(
            task_id,
            frame.map_or((1, 1), |f| f.task_size),
            &lifted,
            Some(hwnd),
        );
        // SAFETY: the window is live on this thread.
        unsafe { state.redraw(hwnd) };
    });
}

/// The window can no longer count on hearing the releases of what the map holds (it lost the
/// keyboard focus, a loop of the system's own took over its keys, another window took the
/// mouse): the touches the map holds lift, as [`TouchMapper::end`] says for `why`.
pub fn ended(window: isize, why: MapEnd) {
    let hwnd = window as HWND;
    with_state(|state| {
        let frame = state.frame(hwnd);
        let Some(window) = state.windows.get_mut(&(hwnd as isize)) else {
            return;
        };
        if why == MapEnd::MouseLost {
            // The window no longer holds the mouse for the map's buttons.
            window.captured = false;
        }
        let lifted = window.mapper.end(why);
        let task_id = window.task_id;
        state.send(
            task_id,
            frame.map_or((1, 1), |f| f.task_size),
            &lifted,
            Some(hwnd),
        );
    });
}

/// The window moved, changed size or was minimized or restored: its overlay follows.
pub fn window_moved(window: isize) {
    let hwnd = window as HWND;
    with_state(|state| {
        if state
            .windows
            .get(&(hwnd as isize))
            .is_some_and(|window| window.overlay.is_some())
        {
            // SAFETY: the window is live on this thread.
            unsafe { state.redraw(hwnd) };
        }
    });
}

/// The window menu's "Key mapping": opens the editor, or closes it and keeps what it made.
pub fn toggle_editor(window: isize) {
    let hwnd = window as HWND;
    with_state(|state| {
        // SAFETY: the window is live on this thread.
        unsafe { state.toggle_editor(hwnd, true) };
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
            .and_then(|state| {
                state
                    .as_ref()
                    .map(|state| state.windows.contains_key(&(hwnd as isize)))
            })
            .unwrap_or(false)
    }) {
        return false;
    }
    match message.message {
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let down = matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN);
            key_message(hwnd, message.wParam, message.lParam, down)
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
            with_state(|state| state.tick(hwnd));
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
    with_state(|state| state.key(hwnd, code, down)).unwrap_or(false)
}

unsafe fn mouse_message(hwnd: HWND, button: u32, down: bool) -> bool {
    let Some((taken, capture)) = with_state(|state| state.mouse(hwnd, button, down)) else {
        return false;
    };
    match capture {
        Some(MouseCapture::Take) => {
            SetCapture(hwnd);
        }
        Some(MouseCapture::Release) => {
            ReleaseCapture();
        }
        None => {}
    }
    taken
}

impl State {
    fn frame(&self, hwnd: HWND) -> Option<TaskFrame> {
        // SAFETY: called on the windows' thread for one of its windows.
        unsafe { (self.frame_of)(hwnd) }
    }

    /// Sends `touches` (in the task's pixels) to the task, and sets the window's timer for
    /// what comes later when `hwnd` is given.
    fn send(&self, task_id: i32, task_size: (u32, u32), touches: &[Touch], hwnd: Option<HWND>) {
        let (width, height) = (task_size.0.max(1) as f32, task_size.1.max(1) as f32);
        for touch in touches {
            let action = match touch.phase {
                TouchPhase::Down => PointerAction::Down,
                TouchPhase::Move => PointerAction::Move,
                TouchPhase::Up => PointerAction::Up,
            };
            let mut event = PointerEvent::new(
                task_id,
                action,
                PointerTool::Touch,
                (
                    touch.x.clamp(0.0, width - 1.0),
                    touch.y.clamp(0.0, height - 1.0),
                ),
            );
            event.pointer_id = touch.pointer_id;
            event.pressure = if touch.phase == TouchPhase::Up {
                0.0
            } else {
                1.0
            };
            if input_trace_on() {
                input_trace(
                    "app.keymap",
                    task_id,
                    &format!(
                        "phase={:?} pointer={:#x} x={:.1} y={:.1} task={}x{}",
                        touch.phase, touch.pointer_id, event.x, event.y, task_size.0, task_size.1
                    ),
                );
            }
            // The sender ends only when the window host stops; input then has nowhere to go.
            let _ = self.events.send(InputEvent::Pointer(event));
        }
        if let Some(hwnd) = hwnd {
            self.schedule(hwnd);
        }
    }

    fn schedule(&self, hwnd: HWND) {
        let due = self
            .windows
            .get(&(hwnd as isize))
            .and_then(|window| window.mapper.next_due());
        // SAFETY: a timer of a live window of this thread.
        unsafe {
            match due {
                Some(due) => {
                    let wait = due.saturating_duration_since(Instant::now()).as_millis();
                    SetTimer(hwnd, TOUCH_TIMER, (wait as u32).max(1), None);
                }
                None => {
                    KillTimer(hwnd, TOUCH_TIMER);
                }
            }
        }
    }

    fn tick(&mut self, hwnd: HWND) {
        let frame = self.frame(hwnd);
        let Some(window) = self.windows.get_mut(&(hwnd as isize)) else {
            return;
        };
        let touches = window.mapper.tick(Instant::now());
        let task_id = window.task_id;
        self.send(
            task_id,
            frame.map_or((1, 1), |f| f.task_size),
            &touches,
            Some(hwnd),
        );
    }

    fn has_controls(&self) -> bool {
        self.map
            .controls
            .iter()
            .any(key_map::KeyControl::is_assigned)
    }

    unsafe fn key(&mut self, hwnd: HWND, code: u32, down: bool) -> bool {
        let frame = self.frame(hwnd);
        let has_controls = self.has_controls();
        let Some(window) = self.windows.get_mut(&(hwnd as isize)) else {
            return false;
        };
        if !down {
            if let Some(at) = window.swallow_up.iter().position(|known| *known == code) {
                window.swallow_up.remove(at);
                return true;
            }
        }
        if down {
            let meta = held(VK_LWIN) || held(VK_RWIN);
            let pressed = shortcut(code, held(VK_CONTROL), held(VK_SHIFT), held(VK_MENU), meta);
            let taken = match pressed {
                Some(MapShortcut::Edit) => true,
                Some(MapShortcut::Toggle | MapShortcut::Hints) => has_controls,
                None => false,
            };
            if taken {
                window.swallow_up.push(code);
                match pressed {
                    Some(MapShortcut::Edit) => self.toggle_editor(hwnd, true),
                    Some(MapShortcut::Toggle) => self.toggle_on(hwnd),
                    Some(MapShortcut::Hints) => {
                        self.hints = !self.hints;
                        let hwnds: Vec<isize> = self.windows.keys().copied().collect();
                        for other in hwnds {
                            self.redraw(other as HWND);
                        }
                    }
                    None => {}
                }
                return true;
            }
        }
        if let Some(editor) = window.editor.as_mut() {
            // Every key is the editor's while it is open, and none reaches the app.
            if down {
                match editor.key(code) {
                    EditorKey::Close => self.toggle_editor(hwnd, true),
                    EditorKey::Changed => self.redraw(hwnd),
                    EditorKey::Nothing => {}
                }
            }
            return true;
        }
        if let Some(frame) = frame {
            window
                .mapper
                .set_size(frame.task_size.0 as f32, frame.task_size.1 as f32);
        }
        let task_id = window.task_id;
        match window
            .mapper
            .press(Trigger::Key(code), down, Instant::now())
        {
            Some(touches) => {
                self.send(
                    task_id,
                    frame.map_or((1, 1), |f| f.task_size),
                    &touches,
                    Some(hwnd),
                );
                true
            }
            None => false,
        }
    }

    /// A mouse button went down or up: whether the map took it, and what the window's mouse
    /// capture must do. A mapped button takes the mouse while it is down, so its release comes
    /// back to the window even off it; the window lets go once the map holds no button and no
    /// other button is down (the window's own press keeps the capture it took).
    fn mouse(&mut self, hwnd: HWND, button: u32, down: bool) -> (bool, Option<MouseCapture>) {
        let frame = self.frame(hwnd);
        let Some(window) = self.windows.get_mut(&(hwnd as isize)) else {
            return (false, None);
        };
        if window.editor.is_some() {
            return (false, None);
        }
        if let Some(frame) = frame {
            window
                .mapper
                .set_size(frame.task_size.0 as f32, frame.task_size.1 as f32);
        }
        let task_id = window.task_id;
        let Some(touches) = window
            .mapper
            .press(Trigger::Mouse(button), down, Instant::now())
        else {
            return (false, None);
        };
        // SAFETY: reads this thread's capture.
        let has_capture = unsafe { GetCapture() } == hwnd;
        let capture = if down && window.mapper.holds_mouse() && !has_capture {
            window.captured = true;
            Some(MouseCapture::Take)
        } else if !down
            && window.captured
            && !window.mapper.holds_mouse()
            && !held(VK_LBUTTON)
            && !held(VK_RBUTTON)
            && !held(VK_MBUTTON)
            && !held(VK_XBUTTON1)
            && !held(VK_XBUTTON2)
        {
            window.captured = false;
            has_capture.then_some(MouseCapture::Release)
        } else {
            None
        };
        self.send(
            task_id,
            frame.map_or((1, 1), |f| f.task_size),
            &touches,
            Some(hwnd),
        );
        (true, capture)
    }

    /// Ctrl+Shift+K: the map goes on or off for the app, and is kept so.
    unsafe fn toggle_on(&mut self, hwnd: HWND) {
        let on = !self.map.on;
        self.map.on = on;
        let _ = self.saves.send(self.map.clone());
        let words = text();
        let hwnds: Vec<isize> = self.windows.keys().copied().collect();
        for other in hwnds {
            let frame = self.frame(other as HWND);
            if let Some(window) = self.windows.get_mut(&other) {
                let lifted = window.mapper.set_on(on);
                let task_id = window.task_id;
                if other == hwnd as isize {
                    window.note = Some((
                        if on { words.on } else { words.off }.to_string(),
                        Instant::now() + NOTE_TIME,
                    ));
                }
                self.send(
                    task_id,
                    frame.map_or((1, 1), |f| f.task_size),
                    &lifted,
                    Some(other as HWND),
                );
            }
            self.redraw(other as HWND);
        }
    }

    /// Opens the editor over `hwnd`, or closes it, keeping what it made when `keep`.
    unsafe fn toggle_editor(&mut self, hwnd: HWND, keep: bool) {
        let frame = self.frame(hwnd);
        let Some(window) = self.windows.get_mut(&(hwnd as isize)) else {
            return;
        };
        match window.editor.take() {
            Some(editor) => {
                if keep {
                    let made = editor.finished();
                    if made != self.map {
                        // Saved as edited, on or off as it was: a map stays off until the user
                        // turns it on, so a map that is off says how.
                        match made.clone().checked() {
                            Ok(map) => {
                                if !map.on && !map.controls.is_empty() {
                                    let words = text();
                                    window.note = Some((
                                        format!("{} ({})", words.off, MapShortcut::Toggle.keys()),
                                        Instant::now() + NOTE_TIME,
                                    ));
                                }
                                self.map = map.clone();
                                let _ = self.saves.send(map);
                            }
                            Err(why) => note(
                                self.logger.as_deref(),
                                &format!("key map: the edited map was not kept: {why}"),
                            ),
                        }
                    }
                }
                let map = self.map.clone();
                let hwnds: Vec<isize> = self.windows.keys().copied().collect();
                for other in hwnds {
                    // Each window's touches lift at their own window's size.
                    let other_frame = self.frame(other as HWND);
                    if let Some(window) = self.windows.get_mut(&other) {
                        let lifted = window.mapper.set_map(map.clone());
                        let task_id = window.task_id;
                        self.send(
                            task_id,
                            other_frame.map_or((1, 1), |f| f.task_size),
                            &lifted,
                            Some(other as HWND),
                        );
                    }
                    self.redraw(other as HWND);
                }
            }
            None => {
                let lifted = window.mapper.end(MapEnd::EditorOpened);
                window.editor = Some(KeyMapEditor::new(self.map.clone()));
                let task_id = window.task_id;
                self.send(
                    task_id,
                    frame.map_or((1, 1), |f| f.task_size),
                    &lifted,
                    Some(hwnd),
                );
                self.redraw(hwnd);
            }
        }
    }

    /// What the overlay over `hwnd` shows now, or `None` when nothing does.
    fn scene(&mut self, hwnd: HWND) -> Option<Scene> {
        let frame = self.frame(hwnd);
        let hints = self.hints;
        let window = self.windows.get_mut(&(hwnd as isize))?;
        if window
            .note
            .as_ref()
            .is_some_and(|(_, until)| Instant::now() >= *until)
        {
            window.note = None;
        }
        let frame = frame?;
        let (left, top, width, height) = frame.in_client;
        let editing = window.editor.is_some();
        let marks = match &window.editor {
            Some(editor) => marks(&editor.map, (left, top), (width, height), editor.selected),
            None if hints && window.mapper.active() => {
                marks(window.mapper.map(), (left, top), (width, height), None)
            }
            None => Vec::new(),
        };
        let note = window.note.as_ref().map(|(text, _)| text.clone());
        if !editing && marks.is_empty() && note.is_none() {
            return None;
        }
        Some(Scene {
            marks,
            editing,
            note,
            instructions: editing.then(|| text().instructions.to_string()),
        })
    }

    /// Draws the overlay over `hwnd` as it is now, makes it, or destroys it when nothing
    /// shows.
    unsafe fn redraw(&mut self, hwnd: HWND) {
        let scene = if IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 {
            None
        } else {
            self.scene(hwnd)
        };
        let Some(window) = self.windows.get_mut(&(hwnd as isize)) else {
            return;
        };
        let Some(scene) = scene else {
            if let Some(overlay) = window.overlay.take() {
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
        if window.overlay.is_none() {
            window.overlay = Overlay::create(hwnd);
        }
        let Some(overlay) = window.overlay.as_ref() else {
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

    /// The overlay window `overlay` belongs to, as its task window.
    fn owner_of(&self, overlay: HWND) -> Option<HWND> {
        self.windows
            .iter()
            .find(|(_, window)| {
                window
                    .overlay
                    .as_ref()
                    .is_some_and(|known| known.hwnd == overlay)
            })
            .map(|(hwnd, _)| *hwnd as HWND)
    }
}

/// What the overlay draws.
struct Scene {
    marks: Vec<Mark>,
    editing: bool,
    note: Option<String>,
    instructions: Option<String>,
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

/// The frame's own point and size, for the editor, from a client point of the window.
fn in_frame(frame: &TaskFrame, (x, y): (f32, f32)) -> ((f32, f32), (f32, f32)) {
    let (left, top, width, height) = frame.in_client;
    ((x - left, y - top), (width, height))
}

/// Menu command IDs in the editor's menu.
mod editor_menu {
    pub const ADD: u32 = 1;
    pub const DELETE: u32 = 20;
    pub const RIGHT_BUTTON: u32 = 21;
    pub const INTERVAL: u32 = 30;
    pub const SAVE: u32 = 40;
    pub const DISCARD: u32 = 41;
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
                let frame = state.frame(owner)?;
                let window = state.windows.get(&(owner as isize))?;
                let editor = window.editor.as_ref()?;
                let (at, size) = in_frame(&frame, (point.x as f32, point.y as f32));
                editor_hit(&editor.map, size, at).map(|(_, part)| part)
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
            with_state(|state| {
                let Some(owner) = state.owner_of(hwnd) else {
                    return;
                };
                let Some(frame) = state.frame(owner) else {
                    return;
                };
                if let Some(editor) = state
                    .windows
                    .get_mut(&(owner as isize))
                    .and_then(|window| window.editor.as_mut())
                {
                    let (at, size) = in_frame(&frame, point);
                    editor.press(at, size);
                    if editor.dragging() {
                        SetCapture(hwnd);
                    }
                }
                state.redraw(owner);
            });
            0
        }
        WM_MOUSEMOVE => {
            let point = point_of(lparam);
            with_state(|state| {
                let Some(owner) = state.owner_of(hwnd) else {
                    return;
                };
                let Some(frame) = state.frame(owner) else {
                    return;
                };
                let changed = state
                    .windows
                    .get_mut(&(owner as isize))
                    .and_then(|window| window.editor.as_mut())
                    .is_some_and(|editor| {
                        let (at, size) = in_frame(&frame, point);
                        editor.drag_to(at, size)
                    });
                if changed {
                    state.redraw(owner);
                }
            });
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            with_state(|state| {
                if let Some(owner) = state.owner_of(hwnd) {
                    if let Some(editor) = state
                        .windows
                        .get_mut(&(owner as isize))
                        .and_then(|window| window.editor.as_mut())
                    {
                        editor.release();
                    }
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
                let assigned = state
                    .windows
                    .get_mut(&(owner as isize))
                    .and_then(|window| window.editor.as_mut())
                    .is_some_and(|editor| editor.assign(Trigger::Mouse(button)));
                if assigned {
                    state.redraw(owner);
                }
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
    let words = text();
    // What the menu is about, read before it opens: the menu runs its own message loop.
    let target = with_state(|state| {
        let owner = state.owner_of(hwnd)?;
        let frame = state.frame(owner)?;
        let editor = state.windows.get(&(owner as isize))?.editor.as_ref()?;
        let (at, size) = in_frame(&frame, point);
        let hit = editor_hit(&editor.map, size, at).map(|(index, _)| index);
        let control = hit.and_then(|index| editor.map.controls.get(index).cloned());
        Some((owner, hit, control))
    })
    .flatten();
    let Some((owner, hit, control)) = target else {
        return;
    };
    let mut entries: Vec<MenuEntry> = Vec::new();
    if let (Some(_), Some(control)) = (hit, &control) {
        entries.push(MenuEntry::Item(MenuItem::new(
            editor_menu::DELETE,
            words.delete,
        )));
        if control.kind != ControlKind::Joystick {
            entries.push(MenuEntry::Item(
                MenuItem::new(editor_menu::RIGHT_BUTTON, words.right_button)
                    .with_check(control.mouse_button == 2),
            ));
        }
        if control.kind == ControlKind::Repeat {
            for (index, ms) in REPEAT_CHOICES.iter().enumerate() {
                let label = words.every_ms.replace("{ms}", &ms.to_string());
                entries.push(MenuEntry::Item(
                    MenuItem::new(editor_menu::INTERVAL + index as u32, label)
                        .with_check(control.interval_ms == *ms),
                ));
            }
        }
        entries.push(MenuEntry::Separator);
    }
    for (index, kind) in ControlKind::ALL.iter().enumerate() {
        let label = match kind {
            ControlKind::Tap => words.tap,
            ControlKind::Hold => words.hold,
            ControlKind::Joystick => words.joystick,
            ControlKind::Swipe => words.swipe,
            ControlKind::Repeat => words.repeat,
        };
        entries.push(MenuEntry::Item(MenuItem::new(
            editor_menu::ADD + index as u32,
            label,
        )));
    }
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::Item(
        MenuItem::new(editor_menu::SAVE, words.save_close).with_shortcut("Esc"),
    ));
    entries.push(MenuEntry::Item(MenuItem::new(
        editor_menu::DISCARD,
        words.discard,
    )));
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
        name: words.menu_item,
        keyboard: false,
    });
    let Some(chosen) = chosen else {
        return;
    };
    with_state(|state| {
        let Some(frame) = state.frame(owner) else {
            return;
        };
        match chosen {
            editor_menu::SAVE => return state.toggle_editor(owner, true),
            editor_menu::DISCARD => return state.toggle_editor(owner, false),
            _ => {}
        }
        let Some(editor) = state
            .windows
            .get_mut(&(owner as isize))
            .and_then(|window| window.editor.as_mut())
        else {
            return;
        };
        let (at, size) = in_frame(&frame, point);
        match (chosen, hit) {
            (editor_menu::DELETE, Some(index)) => editor.delete(index),
            (editor_menu::RIGHT_BUTTON, Some(index)) => {
                editor.selected = Some(index);
                editor.assign(Trigger::Mouse(2));
            }
            (id, Some(index))
                if (editor_menu::INTERVAL..editor_menu::INTERVAL + REPEAT_CHOICES.len() as u32)
                    .contains(&id) =>
            {
                editor.set_interval(index, REPEAT_CHOICES[(id - editor_menu::INTERVAL) as usize]);
            }
            (id, _) if (editor_menu::ADD..editor_menu::ADD + 5).contains(&id) => {
                editor.add(ControlKind::ALL[(id - editor_menu::ADD) as usize], at, size);
            }
            _ => {}
        }
        state.redraw(owner);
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
        if scene.editing {
            // The game shows dimmed under the editor, so the controls stand out.
            brush.SetColor(&color(0.0, 0.0, 0.0, 0.25));
            target.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: width,
                    bottom: height,
                },
                &brush,
            );
        }
        let accent = color(0.30, 0.65, 1.0, 1.0);
        let line = 2.0 * scale;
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
                brush.SetColor(&color(1.0, 1.0, 1.0, 0.8));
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
                let end = D2D1_ELLIPSE {
                    point: Vector2 { X: end_x, Y: end_y },
                    radiusX: 5.0 * scale,
                    radiusY: 5.0 * scale,
                };
                target.FillEllipse(&end, &brush);
            }
            brush.SetColor(&color(
                0.0,
                0.0,
                0.0,
                if scene.editing { 0.55 } else { 0.35 },
            ));
            target.FillEllipse(&ellipse, &brush);
            let outline = if mark.selected {
                accent
            } else if mark.assigned {
                color(1.0, 1.0, 1.0, 0.85)
            } else {
                color(1.0, 0.55, 0.2, 0.9)
            };
            brush.SetColor(&outline);
            target.DrawEllipse(
                &ellipse,
                &brush,
                if mark.selected { line * 2.0 } else { line },
                None::<&ID2D1StrokeStyle>,
            );
            let box_half = mark.radius.max(18.0 * scale);
            let rect = D2D_RECT_F {
                left: mark.centre.0 - box_half,
                top: mark.centre.1 - box_half,
                right: mark.centre.0 + box_half,
                bottom: mark.centre.1 + box_half,
            };
            let px = (mark.radius * 0.5).clamp(10.0 * scale, 22.0 * scale);
            text(&mark.label, px, true, rect, color(1.0, 1.0, 1.0, 0.95))?;
        }
        let banner = |words: &str, top: f32| -> windows::core::Result<()> {
            let margin = 12.0 * scale;
            let box_width = (width - 2.0 * margin).min(720.0 * scale);
            let box_height = 64.0 * scale;
            let left = (width - box_width) / 2.0;
            let rect = D2D_RECT_F {
                left,
                top,
                right: left + box_width,
                bottom: top + box_height,
            };
            brush.SetColor(&color(0.12, 0.12, 0.12, 0.88));
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect,
                    radiusX: 8.0 * scale,
                    radiusY: 8.0 * scale,
                },
                &brush,
            );
            let inner = D2D_RECT_F {
                left: rect.left + margin,
                top: rect.top,
                right: rect.right - margin,
                bottom: rect.bottom,
            };
            text(words, 13.0 * scale, false, inner, color(1.0, 1.0, 1.0, 1.0))
        };
        if let Some(instructions) = &scene.instructions {
            banner(instructions, 48.0 * scale)?;
        }
        if let Some(words) = &scene.note {
            banner(words, height / 2.0 - 32.0 * scale)?;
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

    #[test]
    fn fr44_a_point_of_the_window_is_made_a_point_of_the_frame() {
        let frame = TaskFrame {
            task_size: (1000, 500),
            in_client: (100.0, 50.0, 1000.0, 500.0),
        };
        assert_eq!(
            in_frame(&frame, (600.0, 300.0)),
            ((500.0, 250.0), (1000.0, 500.0))
        );
    }
}
