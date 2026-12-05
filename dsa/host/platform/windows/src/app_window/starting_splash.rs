//! The window an app's window program shows while Android starts: the boot animation, drawn
//! with Direct2D on the splash background of the user's theme, until the app's own window
//! opens; then it fades out over it.
//!
//! What each frame shows, and when one is due, is `dsa_host_core::compositor::boot_animation`,
//! which every host shares; the fade, the window's size and where its title bar band is are
//! `dsa_host_core::compositor::boot_splash`. This only draws core's commands: one window
//! titled that Android is starting, whose client area is a child window named with what the
//! window used to say ("Starting Android..."), so a screen reader still reads it although
//! nothing of it is written on the screen.
//!
//! The window closes when the app's own window opens, so it does not show the app: it carries
//! core's green robot head (`dsa_host_core::compositor::robot_head`), in its band and as its
//! small and big icon, drawn from the same geometry at the sizes Windows uses at the window's
//! DPI when it opens and again on `WM_DPICHANGED`. It stands on a taskbar button of its own:
//! the window's own AppUserModelID (core's `TaskbarItem::BootSplash`) sets it apart from the
//! app's, which the process carries, so the robot shows on the taskbar, and the app's button
//! appears beside it when the app's window opens. The button cannot be pinned, as nothing
//! could be started from it, and the window's properties are cleared before it is destroyed,
//! as the shell asks. A frame timer runs only while the
//! animation moves and the window can be seen: it stops when the window is minimized, and
//! never starts when the user turned animations off (the first frame then stands still). The
//! fade out goes through DWM's window opacity, so no frame is drawn for it at all. Once the
//! window is gone nothing of it is left: its thread ends and its Direct2D target is released.
//!
//! The window has no title bar above the animation. As a task window does
//! ([`super::caption`]), it keeps its standard frame, so Windows still gives it its taskbar
//! button, its shadow, its rounded corners, its system menu (Alt+Space) and Alt+F4, and only
//! the caption is taken away: `WM_NCCALCSIZE` makes the client area reach the window's top
//! edge, the animation fills it from there, and the band at the top is drawn over the
//! animation with core's caption code: the robot head and the title at the left, minimize and
//! close at the right, in the tone the animation's background calls for. `WM_NCHITTEST`
//! answers the band as Windows' caption (`HTCAPTION`, so dragging it moves the window), the
//! icon as `HTSYSMENU` and the buttons with their codes; the buttons are pressed here, on the
//! non-client mouse messages, which Windows also sends for a touch.
//!
//! The same window plays the animation on its own for the settings app's About page
//! ([`run_preview`], `dsa-app-window.exe --boot-animation`): titled and named as core's
//! [`SplashPurpose::Preview`] says, it loops until the user closes it (the close button,
//! Alt+F4 or Esc), goes at once without the fade, and the program ends with it. Its size, its
//! frames, its frame timer, its theme, its band's robot head and its taskbar button are the
//! waiting window's.
//!
//! Other threads reach the window only through its [`SplashControl`]: asking it to close, or
//! to close after a while if nothing closes it sooner, posts one message to the window's
//! thread, and nothing else wakes that thread but Windows' own messages for the window.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dsa_host_core::compositor::boot_animation::{self, BootAnimation, Frame, FrameStats};
use dsa_host_core::compositor::boot_splash::{self, SplashLayout, SplashPurpose};
use dsa_host_core::compositor::caption::{
    paint_title_bar, title_bar_hit, CaptionButton, CaptionHit, CaptionLayout, CaptionPalette,
    CaptionState, TitleBarContent, TitleBarHit, TitleBarMode,
};
use dsa_host_core::compositor::robot_head;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, InvalidateRect, ScreenToClient, HDC, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, IsIconic, KillTimer, LoadCursorW, MoveWindow, PostMessageW, PostQuitMessage,
    RegisterClassExW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, SystemParametersInfoW, TranslateMessage, CW_USEDEFAULT, GWL_EXSTYLE, HTCAPTION,
    HTCLIENT, HTCLOSE, HTMINBUTTON, HTSYSMENU, HTTRANSPARENT, IDC_APPSTARTING, LWA_ALPHA, MSG,
    NCCALCSIZE_PARAMS, SC_CLOSE, SC_MINIMIZE, SIZE_MINIMIZED, SPI_GETCLIENTAREAANIMATION,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SW_SHOW, TITLEBARINFOEX,
    WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_GETTITLEBARINFOEX,
    WM_KEYDOWN, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
    WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_PAINT, WM_SETTINGCHANGE, WM_SIZE,
    WM_SYSCOMMAND, WM_THEMECHANGED, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_EX_LAYERED,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
};

use super::caption::{palette, standard_frame, title_bar_height, title_bar_rects, title_mask};
use super::live_icon::WindowIcons;
use crate::compositor::log::{note, CompositorLogger};

/// The class of the window shown while the app is being opened.
const STARTING_CLASS: &str = "DsaStartingApp";

/// The class of its client area, which draws the animation and carries the accessible name.
const SPLASH_CLASS: &str = "DsaStartingSplash";

/// The timer that draws the animation's next frame.
const FRAME_TIMER: usize = 1;

/// The timer that steps the fade out.
const FADE_TIMER: usize = 2;

/// The timer that closes the window when nothing else has closed it in the time it was given
/// ([`SplashControl::close_after`]). It fires once.
const GIVE_UP_TIMER: usize = 3;

/// The message that tells the window's thread that its [`SplashControl`] was asked something.
const ASKED: u32 = WM_APP + 1;

/// What other threads have asked of the waiting window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Asked {
    /// Close now (fading out over the app's window).
    pub close: bool,
    /// Close once this long has passed since the window opened or since this was asked,
    /// whichever is later, unless something closes it sooner. Only the first such ask counts.
    pub close_after: Option<Duration>,
}

/// How other threads ask the waiting window to close. What is asked before the window is
/// open is done as it opens; what is asked after it is gone does nothing. Each new ask posts
/// one message to the window's thread, and nothing is ever looked at again on a schedule.
#[derive(Debug, Default)]
pub struct SplashControl {
    inner: Mutex<Control>,
}

#[derive(Debug, Default)]
struct Control {
    /// The window while it is open; 0 before it opens and after it is gone.
    window: isize,
    asked: Asked,
}

impl SplashControl {
    /// Asks the window to close: it fades out over the app's window that has just opened.
    pub fn close(&self) {
        self.ask(|asked| asked.close = true, post_asked);
    }

    /// Asks the window to close after `wait`, when nothing closes it sooner: an app that never
    /// opens a window must not leave it on the screen.
    pub fn close_after(&self, wait: Duration) {
        self.ask(
            |asked| {
                asked.close_after.get_or_insert(wait);
            },
            post_asked,
        );
    }

    /// Changes what is asked with `change`, and wakes the window's thread through `wake` when
    /// that changed anything and the window is open. The lock is held while waking it, so the
    /// window cannot be gone (and its handle given to another window) in between.
    fn ask(&self, change: impl FnOnce(&mut Asked), wake: impl FnOnce(isize)) {
        let mut control = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = control.asked;
        change(&mut control.asked);
        if control.asked != before && control.window != 0 {
            wake(control.window);
        }
    }

    /// The window is open: from now on asks wake its thread. Returns what was asked before.
    fn opened(&self, window: isize) -> Asked {
        let mut control = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        control.window = window;
        control.asked
    }

    /// What is asked now.
    fn asked(&self) -> Asked {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).asked
    }

    /// The window is being destroyed: no ask reaches it any more.
    fn gone(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).window = 0;
    }
}

/// Tells the window `window` that its control was asked something.
fn post_asked(window: isize) {
    // SAFETY: a window of this process, open while the control's lock is held.
    unsafe { PostMessageW(window as HWND, ASKED, 0, 0) };
}

/// The window's style: a captioned window that can be minimized but not maximized or
/// resized. The caption is Windows' only in its behaviour (the taskbar button, the system
/// menu, Alt+F4, the frame's shadow and corners); the band is drawn over the animation.
const STYLE: WINDOW_STYLE = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;

/// What the band was painted from, so a frame that changes none of it reuses the pixels.
type BandKey = (CaptionLayout, CaptionState, CaptionPalette, u32);

/// The band as last painted: what it was painted from, its pixels (premultiplied BGRA rows,
/// `layout.width` by `layout.height`) and a number that changes whenever they do, so the
/// painter uploads them again only then.
struct Band {
    key: BandKey,
    pixels: Vec<u8>,
    generation: u64,
}

/// The band's robot head, with the side and the eye colour it was drawn at.
type BandIcon = ((u32, [u8; 3]), Vec<u8>);

/// The title laid out as coverage, with the box and DPI it was laid out for.
type TitleText = ((u32, u32), u32, Option<Vec<u8>>);

/// What the window's thread keeps while it is open.
struct State {
    /// Why the window is open: an app waiting for Android, or the preview.
    purpose: SplashPurpose,
    started: Instant,
    fade: Option<Instant>,
    reduce_motion: bool,
    dark: bool,
    animation: Option<&'static BootAnimation>,
    painter: Option<Painter>,
    view: (u32, u32),
    dpi: u32,
    stats: FrameStats,
    child: HWND,
    logger: Option<Arc<CompositorLogger>>,
    /// The window's title, which the band shows: that Android is starting, or the
    /// animation's name for the preview.
    title: String,
    /// The caption button the pointer is over, and the one it presses.
    hovered: Option<CaptionButton>,
    pressed: Option<CaptionButton>,
    /// Whether the window is the active one; the band is fainter while it is not.
    active: bool,
    /// Whether Windows will say when the pointer leaves the non-client area.
    tracking: bool,
    /// The band's robot head as last drawn.
    icon: Option<BandIcon>,
    /// The window's small and big icons, the robot head at the window's DPI; kept while they
    /// are the window's.
    window_icons: Option<WindowIcons>,
    /// The name as last laid out, with the box and DPI it was laid out for.
    text: Option<TitleText>,
    band: Option<Band>,
    /// How other threads ask the window to close.
    control: Arc<SplashControl>,
    /// What of the control's asks the window has done.
    done: Asked,
}

impl State {
    /// Where the animation and the band are now.
    fn layout(&self) -> SplashLayout {
        boot_splash::layout(self.view, title_bar_height(STYLE, 0, self.dpi), self.dpi)
    }

    /// The frame for now: the animation at the client area's size in physical pixels and the
    /// window's DPI, so its shapes are drawn sharp at the monitor's scale.
    fn frame(&self) -> Frame {
        let view = self.layout().view;
        match self.animation {
            Some(animation) => {
                let t = animation.time_at(self.started.elapsed(), self.reduce_motion);
                animation.frame(t, view, self.dpi, self.dark)
            }
            None => Frame {
                size: view,
                dpi: self.dpi,
                background: boot_splash::background(self.dark),
                commands: Vec::new(),
            },
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Whether the user turned Windows' animations off (Settings > Accessibility > Visual
/// effects > Animation effects).
fn reduce_motion() -> bool {
    let mut on: i32 = 1;
    // SAFETY: a BOOL to fill, as SPI_GETCLIENTAREAANIMATION asks.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut on as *mut i32).cast(),
            0,
        )
    };
    read != 0 && on == 0
}

fn dark() -> bool {
    crate::compositor::system_settings::read().dark_mode
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: a window of this thread and a rectangle to fill.
    unsafe { GetClientRect(hwnd, &mut rect) };
    (
        (rect.right - rect.left).max(0) as u32,
        (rect.bottom - rect.top).max(0) as u32,
    )
}

/// Makes the windows this thread creates from now on per-monitor DPI aware (v2): their sizes
/// are the monitor's physical pixels, `GetDpiForWindow` says the monitor's DPI, and a move to
/// a monitor of another scale sends `WM_DPICHANGED` instead of having Windows stretch a 96 dpi
/// bitmap. The waiting window opens before the program's task windows make the whole process
/// aware, on a thread of its own, so it says it for its own thread.
fn use_monitor_dpi() {
    // SAFETY: a plain call that changes only this thread's awareness.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Takes the window's size for the next frames, and fits the client area to it. Its DPI is
/// taken when it opens and on `WM_DPICHANGED`, the only times it changes.
fn rebuild(hwnd: HWND, state: &mut State) {
    state.view = client_size(hwnd);
    if !state.child.is_null() {
        // SAFETY: the child of this window, on this thread.
        unsafe {
            MoveWindow(
                state.child,
                0,
                0,
                state.view.0 as i32,
                state.view.1 as i32,
                1,
            );
        }
    }
}

/// The timer's period for a frame `interval`. A Win32 timer fires on the system's timer tick
/// (15.6 ms unless a program asked for finer), at the first tick after its period has passed,
/// so a period a little shorter than the interval keeps it on every tick rather than every
/// other one. Each frame shows the moment it is drawn at, so a frame early is never wrong.
fn timer_period(interval: Duration) -> u32 {
    ((interval.as_secs_f64() * 1000.0).floor() as u32)
        .saturating_sub(2)
        .max(1)
}

/// Starts or stops the frame timer as the animation and the window's visibility ask.
fn schedule(hwnd: HWND, state: &State) {
    // SAFETY: a window of this thread.
    let visible = unsafe { IsIconic(hwnd) } == 0;
    let moving = state.fade.is_none();
    let interval = state
        .animation
        .and_then(|animation| animation.frame_interval(state.reduce_motion, visible && moving));
    match interval {
        // SAFETY: a timer of this thread's window; setting it again only resets it.
        Some(interval) => unsafe {
            SetTimer(hwnd, FRAME_TIMER, timer_period(interval), None);
        },
        // SAFETY: as above; killing a timer that is not set does nothing.
        None => unsafe {
            KillTimer(hwnd, FRAME_TIMER);
        },
    };
}

/// Lets DWM draw the window's shadow and border around a client area that reaches the
/// window's top edge, and gives the border the theme's mode.
///
/// # Safety
/// `hwnd` is this thread's window.
unsafe fn style_frame(hwnd: HWND, dark: bool) {
    let margins = MARGINS {
        cxLeftWidth: 0,
        cxRightWidth: 0,
        cyTopHeight: 1,
        cyBottomHeight: 0,
    };
    let dark = i32::from(dark);
    // SAFETY: as the caller promises; the margins and the flag outlive the calls.
    unsafe {
        DwmExtendFrameIntoClientArea(hwnd, &margins);
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &dark as *const i32 as *const std::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// Runs the preview of the boot animation on the calling thread until the user closes it:
/// the waiting window, titled with the animation's name in the user's language, which starts
/// nothing. What it showed goes to `logger`.
pub fn run_preview(logger: Option<Arc<CompositorLogger>>) {
    run(SplashPurpose::Preview, Arc::default(), logger);
}

/// Runs the window for `purpose` on the calling thread until it is closed, titled as core's
/// [`SplashPurpose::title`] says in the user's language; other threads close it through
/// `control`. What it shows and how long its frames took is written to `logger`.
pub fn run(
    purpose: SplashPurpose,
    control: Arc<SplashControl>,
    logger: Option<Arc<CompositorLogger>>,
) {
    let title = purpose.title(crate::ui_language::user_language());
    let Some(window) = open(title, purpose, &control, logger) else {
        return;
    };
    // SAFETY: this thread's window and its message loop.
    unsafe {
        ShowWindow(window, SW_SHOW);
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    // Nothing of the window outlives it.
    if let Some(state) = STATE.with(|cell| cell.borrow_mut().take()) {
        note(
            state.logger.as_deref(),
            &state
                .stats
                .faded_line(state.view, state.dpi, state.started.elapsed()),
        );
    }
}

/// Opens the window, titled `title`, for `purpose` on the calling thread, hidden, sized for
/// the monitor it opens on: its client area is the waiting window's size in that monitor's
/// physical pixels, and the animation is asked for its frames at that size and DPI. `None`
/// when it could not be made.
fn open(
    title: &str,
    purpose: SplashPurpose,
    control: &Arc<SplashControl>,
    logger: Option<Arc<CompositorLogger>>,
) -> Option<HWND> {
    use_monitor_dpi();
    let class = wide(STARTING_CLASS);
    let splash_class = wide(SPLASH_CLASS);
    let band_title = title.to_string();
    let title = wide(title);
    let name = wide(purpose.accessible_name(crate::ui_language::user_language()));
    let animation = match boot_animation::embedded() {
        Ok(animation) => Some(animation),
        Err(why) => {
            note(
                logger.as_deref(),
                &format!("boot animation: not shown, the embedded file is wrong: {why}"),
            );
            None
        }
    };
    // SAFETY: plain Win32 calls on this thread's own windows; the strings outlive them.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        // No class icon: the window's own icons, the robot head drawn at its DPI, are given
        // once it is made, so the app's icon never stands on its button.
        let icon = std::ptr::null_mut();
        let cursor = LoadCursorW(std::ptr::null_mut(), IDC_APPSTARTING);
        let frame_class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module,
            hIcon: icon,
            hCursor: cursor,
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: icon,
        };
        if RegisterClassExW(&frame_class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return None;
        }
        let child_class = WNDCLASSEXW {
            lpfnWndProc: Some(splash_proc),
            lpszClassName: splash_class.as_ptr(),
            hIcon: std::ptr::null_mut(),
            hIconSm: std::ptr::null_mut(),
            ..frame_class
        };
        if RegisterClassExW(&child_class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return None;
        }
        // Sized for the system DPI first and corrected for the monitor it opens on below.
        let outer = outer_size(GetDpiForSystem());
        let dark = dark();
        STATE.with(|cell| {
            *cell.borrow_mut() = Some(State {
                purpose,
                started: Instant::now(),
                fade: None,
                reduce_motion: reduce_motion(),
                dark,
                animation,
                painter: None,
                view: (0, 0),
                dpi: 96,
                stats: FrameStats::default(),
                child: std::ptr::null_mut(),
                logger,
                title: band_title,
                hovered: None,
                pressed: None,
                active: true,
                tracking: false,
                icon: None,
                window_icons: None,
                text: None,
                band: None,
                control: Arc::clone(control),
                done: Asked::default(),
            })
        });
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            outer.0,
            outer.1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            module,
            std::ptr::null(),
        );
        if window.is_null() {
            STATE.with(|cell| cell.borrow_mut().take());
            return None;
        }
        style_frame(window, dark);
        // The DPI of the monitor Windows opened it on; from here on only WM_DPICHANGED
        // changes it.
        let dpi = GetDpiForWindow(window).max(96);
        with_state(|state| state.dpi = dpi);
        // Before it is shown: its own taskbar button, and the robot head as its icons.
        if let Err(why) = taskbar_item(window, Some(purpose.taskbar_item().name())) {
            with_state(|state| {
                note(
                    state.logger.as_deref(),
                    &format!("the starting window shares the app's taskbar button: {why}"),
                )
            });
        }
        use_robot_icons(window, dpi);
        let outer = outer_size(dpi);
        // The frame is worked out again, so the client area reaches the window's top edge.
        SetWindowPos(
            window,
            std::ptr::null_mut(),
            0,
            0,
            outer.0,
            outer.1,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE | SWP_FRAMECHANGED,
        );
        // The client area, named with what the window is waiting for: a screen reader reads
        // the name, and nothing of it is drawn.
        let (width, height) = client_size(window);
        let child = CreateWindowExW(
            0,
            splash_class.as_ptr(),
            name.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            width as i32,
            height as i32,
            window,
            std::ptr::null_mut(),
            module,
            std::ptr::null(),
        );
        with_state(|state| {
            state.child = child;
            rebuild(window, state);
            schedule(window, state);
            let interval = state
                .animation
                .and_then(|animation| animation.frame_interval(state.reduce_motion, true));
            note(
                state.logger.as_deref(),
                &FrameStats::shown_line(
                    state.view,
                    state.dpi,
                    state.dark,
                    state.reduce_motion,
                    interval,
                ),
            );
        });
        // What was asked while the window opened is done now; what is asked later comes as a
        // message.
        do_asked(window, control.opened(window as isize));
        Some(window)
    }
}

/// The outer size of the window at `dpi`: its client area, which reaches the window's top
/// edge, is the waiting window's whole 16:9 size, and the frame adds only the borders Windows
/// keeps at the sides and the bottom, which it shows as the shadow.
fn outer_size(dpi: u32) -> (i32, i32) {
    let (width, height) = boot_splash::window_size(dpi);
    let (left, _, right, bottom) = standard_frame(STYLE, 0, dpi.max(96));
    (
        width as i32 + left.max(0) + right.max(0),
        height as i32 + bottom.max(0),
    )
}

/// Gives the window `hwnd` the robot head as its small and big icons, drawn from core's
/// geometry at the sizes Windows uses at `dpi`; the icons it had before go once these replace
/// them. Called when the window opens and when its DPI changes, the only times they change.
fn use_robot_icons(hwnd: HWND, dpi: u32) {
    // SAFETY: this thread's window.
    let icons = unsafe { super::live_icon::apply_drawn(hwnd, dpi, robot_head::paint_straight) };
    if icons.is_some() {
        with_state(|state| state.window_icons = icons);
    }
}

/// Puts the window `hwnd` on a taskbar button of its own, the one named `name` (through
/// the AppUserModelID an app's would have, from [`crate::start_menu::app_user_model_id`]), and
/// keeps that button from being pinned, as nothing could be started from it. `None` clears
/// both, which the shell asks of a window before it is destroyed.
fn taskbar_item(hwnd: HWND, name: Option<&str>) -> Result<(), String> {
    use std::mem::ManuallyDrop;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{PROPERTYKEY, VARIANT_BOOL};
    use windows::Win32::System::Com::StructuredStorage::{
        PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    };
    use windows::Win32::System::Variant::{VARENUM, VT_BOOL, VT_LPWSTR};
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IPropertyStore, SHGetPropertyStoreForWindow,
    };
    /// `System.AppUserModel.ID` and `System.AppUserModel.PreventPinning`.
    const FORMAT: windows::core::GUID =
        windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3);
    const ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: FORMAT,
        pid: 5,
    };
    const PREVENT_PINNING: PROPERTYKEY = PROPERTYKEY {
        fmtid: FORMAT,
        pid: 9,
    };
    // A value that borrows what it points at: never cleared, so nothing it borrows is freed.
    fn value(vt: VARENUM, inner: PROPVARIANT_0_0_0) -> ManuallyDrop<PROPVARIANT> {
        ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: inner,
                }),
            },
        })
    }
    let id = name.map(|name| wide(&crate::start_menu::app_user_model_id(name)));
    let fail = |what: &str, e: windows::core::Error| format!("{what}: {e}");
    crate::compositor::widgets::png::with_com(|| {
        // SAFETY: COM calls on this thread's window; each value borrows `id`, which outlives
        // the calls, and the store keeps copies.
        unsafe {
            let store: IPropertyStore =
                SHGetPropertyStoreForWindow(windows::Win32::Foundation::HWND(hwnd))
                    .map_err(|e| fail("the window's properties", e))?;
            match &id {
                // Pinning is ruled out before the ID is given, as the shell asks.
                Some(id) => {
                    let pinning = value(
                        VT_BOOL,
                        PROPVARIANT_0_0_0 {
                            boolVal: VARIANT_BOOL(-1),
                        },
                    );
                    store
                        .SetValue(&PREVENT_PINNING, &*pinning)
                        .map_err(|e| fail("the button's pinning", e))?;
                    let id = value(
                        VT_LPWSTR,
                        PROPVARIANT_0_0_0 {
                            pwszVal: PWSTR(id.as_ptr() as *mut u16),
                        },
                    );
                    store
                        .SetValue(&ID, &*id)
                        .map_err(|e| fail("the window's app ID", e))?;
                }
                None => {
                    let empty = PROPVARIANT::default();
                    store
                        .SetValue(&ID, &empty)
                        .map_err(|e| fail("the window's app ID", e))?;
                    store
                        .SetValue(&PREVENT_PINNING, &empty)
                        .map_err(|e| fail("the button's pinning", e))?;
                }
            }
        }
        Ok(())
    })
}

/// The button a hit test code names; the band has no maximize button.
fn button_of(code: u32) -> Option<CaptionButton> {
    match code {
        HTMINBUTTON => Some(CaptionButton::Minimize),
        HTCLOSE => Some(CaptionButton::Close),
        _ => None,
    }
}

/// The hit test code of the client point (`x`, `y`) of a band laid out as `layout`: the icon
/// opens the system menu as a caption icon does, the buttons are theirs, the rest of the band
/// is the caption, and the animation below it is the client area.
fn hit_code(layout: &CaptionLayout, x: i32, y: i32) -> u32 {
    match title_bar_hit(layout, x, y, &TitleBarMode::default()) {
        TitleBarHit::SystemMenu => HTSYSMENU,
        TitleBarHit::Window(CaptionHit::Caption) => HTCAPTION,
        TitleBarHit::Window(CaptionHit::Button(CaptionButton::Minimize)) => HTMINBUTTON,
        TitleBarHit::Window(CaptionHit::Button(CaptionButton::Close)) => HTCLOSE,
        // The band has no back arrow, no maximize button and no resize edge.
        _ => HTCLIENT,
    }
}

/// Runs `f` on the window's state, when it has one; `None` when it has none, or while it is
/// borrowed already (a message sent while another one is handled).
fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

/// The pointer is over `button` now, or over none: the band is drawn again when that changed.
fn hover(hwnd: HWND, button: Option<CaptionButton>) {
    if with_state(|state| std::mem::replace(&mut state.hovered, button) != button) == Some(true) {
        invalidate(hwnd);
    }
}

/// Handles the window's non-client messages: its frame, its hit test and its buttons. `None`
/// leaves the message to the window's other handlers.
///
/// # Safety
/// `hwnd` is this thread's window, and `wparam` and `lparam` are what Windows sent with
/// `message`.
unsafe fn handle_caption(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    // SAFETY: as the caller promises, for every call below.
    unsafe {
        match message {
            WM_NCCALCSIZE => {
                // The first rectangle is the window's; Windows makes it the client area. Its
                // top is put back, so the client area reaches the window's top edge. The
                // window is never maximized.
                let rect: *mut RECT = if wparam != 0 {
                    std::ptr::addr_of_mut!((*(lparam as *mut NCCALCSIZE_PARAMS)).rgrc[0])
                } else {
                    lparam as *mut RECT
                };
                let top = (*rect).top;
                let result = DefWindowProcW(hwnd, message, wparam, lparam);
                (*rect).top = top;
                Some(result)
            }
            WM_NCHITTEST => {
                // The side and bottom borders are Windows' own; the client area holds the band.
                let standard = DefWindowProcW(hwnd, message, wparam, lparam);
                if standard as u32 != HTCLIENT {
                    return Some(standard);
                }
                let mut point = POINT {
                    x: (lparam & 0xffff) as i16 as i32,
                    y: ((lparam >> 16) & 0xffff) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut point);
                let layout = with_state(|state| state.layout().title_bar)?;
                Some(hit_code(&layout, point.x, point.y) as LRESULT)
            }
            WM_NCMOUSEMOVE => {
                let start = with_state(|state| !std::mem::replace(&mut state.tracking, true));
                if start == Some(true) {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if TrackMouseEvent(&mut track) == 0 {
                        with_state(|state| state.tracking = false);
                    }
                }
                let button = button_of(wparam as u32);
                hover(hwnd, button);
                // Over the buttons Windows must not hot-track a classic button of its own.
                if button.is_some() {
                    Some(0)
                } else {
                    Some(DefWindowProcW(hwnd, message, wparam, lparam))
                }
            }
            WM_NCMOUSELEAVE => {
                let pressed = with_state(|state| {
                    state.tracking = false;
                    state.pressed.take().is_some()
                });
                hover(hwnd, None);
                if pressed == Some(true) {
                    invalidate(hwnd);
                }
                Some(DefWindowProcW(hwnd, message, wparam, lparam))
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
                let button = button_of(wparam as u32)?;
                with_state(|state| state.pressed = Some(button));
                invalidate(hwnd);
                Some(0)
            }
            WM_NCLBUTTONUP => {
                let pressed = with_state(|state| state.pressed.take()).flatten();
                let Some(button) = button_of(wparam as u32) else {
                    if pressed.is_some() {
                        invalidate(hwnd);
                    }
                    return None;
                };
                invalidate(hwnd);
                if pressed == Some(button) {
                    let command = match button {
                        CaptionButton::Close => SC_CLOSE,
                        _ => SC_MINIMIZE,
                    };
                    // Posted, as a click on Windows' own button does, so the window finishes
                    // this message before it changes.
                    PostMessageW(hwnd, WM_SYSCOMMAND, command as WPARAM, 0);
                }
                Some(0)
            }
            WM_GETTITLEBARINFOEX => {
                // Windows fills in which buttons the window has (minimize and close); where
                // they are is this window's to say, as its client area holds the band. UI
                // Automation's proxy then describes the buttons where they are drawn.
                let result = DefWindowProcW(hwnd, message, wparam, lparam);
                let info = lparam as *mut TITLEBARINFOEX;
                if info.is_null()
                    || (*info).cbSize as usize != std::mem::size_of::<TITLEBARINFOEX>()
                {
                    return Some(result);
                }
                let Some(layout) = with_state(|state| state.layout().title_bar) else {
                    return Some(result);
                };
                let mut origin = POINT { x: 0, y: 0 };
                ClientToScreen(hwnd, &mut origin);
                let (title, [minimize, _, close]) = title_bar_rects(&layout, origin.x, origin.y);
                (*info).rcTitleBar = title;
                // The order Windows gives them: the title bar, a reserved one, minimize,
                // maximize, help and close.
                (*info).rgrect[2] = minimize;
                (*info).rgrect[5] = close;
                Some(result)
            }
            WM_NCACTIVATE => {
                // Windows would paint its caption; there is none. -1 keeps it from painting
                // the frame, which DWM draws.
                let active = wparam != 0;
                if with_state(|state| std::mem::replace(&mut state.active, active) != active)
                    == Some(true)
                {
                    invalidate(hwnd);
                }
                Some(DefWindowProcW(hwnd, message, wparam, -1))
            }
            _ => None,
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Windows' own arguments for this thread's window.
    if let Some(result) = unsafe { handle_caption(hwnd, message, wparam, lparam) } {
        return result;
    }
    match message {
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            with_state(|state| {
                if wparam as u32 != SIZE_MINIMIZED {
                    rebuild(hwnd, state);
                }
                schedule(hwnd, state);
            });
            0
        }
        WM_DPICHANGED => {
            // SAFETY: Windows passes the suggested window rectangle for the new DPI.
            let rect = unsafe { &*(lparam as *const RECT) };
            // The waiting window's own size at the new DPI, where Windows suggests; WM_SIZE
            // then takes the new size and DPI.
            let dpi = u32::from((wparam >> 16) as u16).max(96);
            // The next frames, the band and the name are made at the new DPI.
            with_state(|state| state.dpi = dpi);
            let outer = outer_size(dpi);
            // SAFETY: this thread's window.
            unsafe {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    rect.left,
                    rect.top,
                    outer.0,
                    outer.1,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            // The window's icons, drawn again at the sizes of the new DPI.
            use_robot_icons(hwnd, dpi);
            // Drawn again at the new DPI even when the size in pixels came out the same.
            invalidate(hwnd);
            0
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            // The theme, high contrast or the animation setting may have changed.
            let dark = with_state(|state| {
                state.reduce_motion = reduce_motion();
                state.dark = dark();
                state.band = None;
                state.text = None;
                rebuild(hwnd, state);
                schedule(hwnd, state);
                state.dark
            });
            if let Some(dark) = dark {
                // SAFETY: this thread's window.
                unsafe { style_frame(hwnd, dark) };
            }
            invalidate(hwnd);
            0
        }
        WM_TIMER if wparam == FRAME_TIMER => {
            invalidate(hwnd);
            with_state(|state| schedule(hwnd, state));
            0
        }
        WM_TIMER if wparam == FADE_TIMER => {
            let left = with_state(|state| {
                let since = state.fade?.elapsed();
                (!boot_splash::crossfade_done(since, state.reduce_motion))
                    .then(|| boot_splash::crossfade_opacity(since, state.reduce_motion))
            })
            .flatten();
            match left {
                // SAFETY: this thread's window, layered since the fade began.
                Some(opacity) => unsafe {
                    SetLayeredWindowAttributes(hwnd, 0, (opacity * 255.0) as u8, LWA_ALPHA);
                },
                // SAFETY: this thread's window.
                None => unsafe {
                    KillTimer(hwnd, FADE_TIMER);
                    DestroyWindow(hwnd);
                },
            }
            0
        }
        WM_TIMER if wparam == GIVE_UP_TIMER => {
            // The app's window did not open in the time the window was given: it goes anyway.
            // SAFETY: this thread's window and its timer.
            unsafe {
                KillTimer(hwnd, GIVE_UP_TIMER);
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            with_state(|state| {
                note(
                    state.logger.as_deref(),
                    "the app's window did not open in time; the starting window goes",
                )
            });
            0
        }
        ASKED => {
            if let Some(asked) = with_state(|state| state.control.asked()) {
                do_asked(hwnd, asked);
            }
            0
        }
        WM_KEYDOWN
            if wparam == VK_ESCAPE as WPARAM
                && with_state(|state| state.purpose.closes_on_escape()) == Some(true) =>
        {
            // The preview closes on Esc, as the close button closes it.
            // SAFETY: this thread's window.
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
            0
        }
        WM_CLOSE => {
            // Fades out over the app's window, then goes. Asked again meanwhile, it only
            // goes on fading. With animations off it goes at once, and so does the preview,
            // which has no app's window to fade into.
            let fade = with_state(|state| {
                if state.reduce_motion || !state.purpose.fades_on_close() {
                    Some(false)
                } else if state.fade.is_some() {
                    None
                } else {
                    state.fade = Some(Instant::now());
                    Some(true)
                }
            })
            .unwrap_or(Some(false));
            match fade {
                // SAFETY: this thread's window; it becomes layered at full opacity, and the
                // fade timer steps DWM's opacity of it down.
                Some(true) => unsafe {
                    let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED as isize);
                    SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
                    KillTimer(hwnd, FRAME_TIMER);
                    SetTimer(hwnd, FADE_TIMER, timer_period(boot_splash::FADE_STEP), None);
                },
                // SAFETY: this thread's window.
                Some(false) => unsafe {
                    DestroyWindow(hwnd);
                },
                None => {}
            }
            0
        }
        WM_DESTROY => {
            // No ask reaches the window from here on, so its handle is never posted to again.
            with_state(|state| state.control.gone());
            // The shell asks for the window's own properties to be cleared before it goes.
            if let Err(why) = taskbar_item(hwnd, None) {
                with_state(|state| {
                    note(
                        state.logger.as_deref(),
                        &format!("the starting window's taskbar button was not cleared: {why}"),
                    )
                });
            }
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        // SAFETY: the default handling of every other message.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// Does what the window's control asks that the window has not done yet: closes it, or sets
/// the timer that closes it when nothing else has.
fn do_asked(hwnd: HWND, asked: Asked) {
    let Some(done) = with_state(|state| std::mem::replace(&mut state.done, asked)) else {
        return;
    };
    if let (Some(wait), None) = (asked.close_after, done.close_after) {
        let period = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX).max(1);
        // SAFETY: a timer of this thread's window.
        unsafe { SetTimer(hwnd, GIVE_UP_TIMER, period, None) };
    }
    if asked.close && !done.close {
        // SAFETY: this thread's window.
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

fn invalidate(hwnd: HWND) {
    let target = with_state(|state| state.child)
        .filter(|child| !child.is_null())
        .unwrap_or(hwnd);
    // SAFETY: a window of this thread.
    unsafe { InvalidateRect(target, std::ptr::null(), 0) };
}

unsafe extern "system" fn splash_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => 1,
        // Every point goes on to the window under it, which answers the band and its buttons
        // as its caption; the child only draws and carries the accessible name.
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_PAINT => {
            // SAFETY: painting this window, between BeginPaint and EndPaint.
            unsafe {
                let mut paint: PAINTSTRUCT = std::mem::zeroed();
                let dc = BeginPaint(hwnd, &mut paint);
                with_state(|state| draw_frame(dc, state));
                EndPaint(hwnd, &paint);
            }
            0
        }
        // SAFETY: the default handling of every other message.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// Paints the band again when something it shows changed: the robot head and the title at the
/// left and minimize and close at the right, over the animation, in the tone its background
/// calls for (the high contrast theme's colours under high contrast).
///
/// # Safety
/// Called on the window's thread (the name is laid out with GDI and DirectWrite).
unsafe fn refresh_band(state: &mut State) {
    let layout = state.layout().title_bar;
    if layout.width == 0 || layout.height == 0 {
        state.band = None;
        return;
    }
    let tone = boot_splash::title_bar_tone(boot_splash::background(state.dark));
    // SAFETY: reads the system's high contrast setting.
    let palette = unsafe { palette(tone) };
    let caption = CaptionState {
        hovered: state.hovered,
        pressed: state.pressed,
        maximized: false,
        active: state.active,
    };
    let key = (layout, caption, palette, state.dpi);
    if state.band.as_ref().map(|band| band.key) == Some(key) {
        return;
    }
    // The robot head at the size a task window's app icon has at this DPI, its eyes in the
    // band's background (the high contrast theme's under high contrast), drawn again only when
    // either changes.
    let side = layout.icon;
    let eyes = if palette.rest >> 24 != 0 {
        let rest = palette.rest;
        [(rest >> 16) as u8, (rest >> 8) as u8, rest as u8]
    } else {
        boot_splash::background(state.dark)
    };
    if state.icon.as_ref().map(|(at, _)| *at) != Some((side, eyes)) {
        state.icon = Some(((side, eyes), state.purpose.band_icon(side, eyes)));
    }
    let title = match layout.title_rect() {
        Some((_, _, width, height)) => {
            let at = ((width, height), state.dpi);
            if state.text.as_ref().map(|(size, dpi, _)| (*size, *dpi)) != Some(at) {
                // SAFETY: on the window's thread, as the caller promises.
                let mask = unsafe { title_mask(&state.title, at.0, at.1) };
                state.text = Some((at.0, at.1, mask));
            }
            state.text.as_ref().and_then(|(_, _, mask)| mask.clone())
        }
        None => None,
    };
    let content = TitleBarContent {
        fill: None,
        icon: state.icon.as_ref().map(|(_, pixels)| pixels.as_slice()),
        title: title.as_deref(),
        app_drawn: false,
        back: None,
    };
    let pixels = paint_title_bar(&layout, state.dpi, &palette, &caption, &content);
    let generation = state.band.as_ref().map_or(0, |band| band.generation + 1);
    state.band = Some(Band {
        key,
        pixels,
        generation,
    });
}

/// Builds the frame for now and draws it into `dc`, the client area's paint DC, with the band
/// over its top.
///
/// # Safety
/// `dc` is the DC of a `BeginPaint` on this thread, valid until its `EndPaint`.
unsafe fn draw_frame(dc: HDC, state: &mut State) {
    let (width, height) = state.view;
    if width == 0 || height == 0 {
        return;
    }
    let built = Instant::now();
    // The animation covers the whole window, under the band: its centre is the window's.
    let frame = state.frame();
    let build = built.elapsed();
    let drawn = Instant::now();
    if state.painter.is_none() {
        // SAFETY: Direct2D calls on this thread.
        state.painter = unsafe { Painter::new() }.ok();
    }
    // SAFETY: on the window's thread.
    unsafe { refresh_band(state) };
    let band = state.band.as_ref().map(|band| BandImage {
        pixels: &band.pixels,
        size: (band.key.0.width, band.key.0.height),
        generation: band.generation,
    });
    let Some(painter) = state.painter.as_ref() else {
        return;
    };
    // SAFETY: `dc` is valid for this paint, as the caller promises.
    let drew = unsafe { painter.draw(dc, &frame, band) };
    if drew.is_err() {
        // A lost target is made again for the next frame.
        state.painter = None;
        return;
    }
    state.stats.add(build, drawn.elapsed());
}

/// The band's pixels as the painter draws them over the frame.
#[derive(Clone, Copy)]
struct BandImage<'a> {
    /// Premultiplied BGRA rows, `size.0` by `size.1`.
    pixels: &'a [u8],
    size: (u32, u32),
    /// Changes whenever the pixels do, so they are uploaded again only then.
    generation: u64,
}

/// Direct2D's factory and a render target that draws into a GDI DC.
struct Painter {
    factory: windows::Win32::Graphics::Direct2D::ID2D1Factory,
    target: windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget,
    /// The band's pixels as a bitmap of the target, with the generation they were made from.
    band: RefCell<Option<(u64, windows::Win32::Graphics::Direct2D::ID2D1Bitmap)>>,
}

impl Painter {
    /// # Safety
    /// Called on the window's thread; the factory is single threaded.
    unsafe fn new() -> windows::core::Result<Painter> {
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
        };
        use windows::Win32::Graphics::Direct2D::{
            D2D1CreateFactory, ID2D1Factory, D2D1_FACTORY_TYPE_SINGLE_THREADED,
            D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
            D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        // SAFETY: as the caller promises.
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            // 96 DPI: one unit is one of the window's pixels, which core's commands are in.
            let properties = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    // Opaque alpha is written too: the top row of the client area is
                    // DWM's extended frame, which shows a pixel left at alpha 0 as glass.
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let target = factory.CreateDCRenderTarget(&properties)?;
            Ok(Painter {
                factory,
                target,
                band: RefCell::new(None),
            })
        }
    }

    /// Draws `frame`'s commands, back to front, over its background, and `band` over them at
    /// the frame's top left corner.
    ///
    /// # Safety
    /// `dc` is a valid DC of this thread for the whole call.
    unsafe fn draw(
        &self,
        dc: HDC,
        frame: &Frame,
        band: Option<BandImage>,
    ) -> windows::core::Result<()> {
        use boot_animation::{Paint, Shape};
        use windows::Win32::Foundation::RECT as WinRect;
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
            D2D1_FIGURE_END_CLOSED, D2D1_FILL_MODE_WINDING, D2D1_PIXEL_FORMAT, D2D_RECT_F,
            D2D_SIZE_F, D2D_SIZE_U,
        };
        use windows::Win32::Graphics::Direct2D::{
            ID2D1Brush, ID2D1PathGeometry, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            D2D1_BITMAP_PROPERTIES, D2D1_ROUNDED_RECT, D2D1_SWEEP_DIRECTION_CLOCKWISE,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        use windows::Win32::Graphics::Gdi::HDC as WinHdc;
        use windows_numerics::{Matrix3x2, Vector2};

        let color = |[r, g, b]: [u8; 3]| D2D1_COLOR_F {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a: 1.0,
        };
        let turned = |centre: [f32; 2], rotation: f32| {
            let (sin, cos) = rotation.sin_cos();
            Matrix3x2 {
                M11: cos,
                M12: sin,
                M21: -sin,
                M22: cos,
                M31: centre[0],
                M32: centre[1],
            }
        };
        let identity = turned([0.0, 0.0], 0.0);
        let bounds = WinRect {
            left: 0,
            top: 0,
            right: frame.size.0 as i32,
            bottom: frame.size.1 as i32,
        };
        // SAFETY: Direct2D calls on this thread, between BeginDraw and EndDraw, into the DC
        // the caller vouches for.
        unsafe {
            let target = &self.target;
            target.BindDC(WinHdc(dc), &bounds)?;
            target.BeginDraw();
            target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            target.SetTransform(&identity);
            target.Clear(Some(&color(frame.background)));
            let brush = target.CreateSolidColorBrush(&color([0, 0, 0]), None)?;
            for command in &frame.commands {
                brush.SetColor(&color(command.color));
                brush.SetOpacity(command.opacity);
                match &command.shape {
                    Shape::Polygon(points) => {
                        let Some((first, rest)) = points.split_first() else {
                            continue;
                        };
                        let geometry: ID2D1PathGeometry = self.factory.CreatePathGeometry()?;
                        let sink = geometry.Open()?;
                        sink.SetFillMode(D2D1_FILL_MODE_WINDING);
                        sink.BeginFigure(
                            Vector2 {
                                X: first[0],
                                Y: first[1],
                            },
                            D2D1_FIGURE_BEGIN_FILLED,
                        );
                        let rest: Vec<Vector2> =
                            rest.iter().map(|p| Vector2 { X: p[0], Y: p[1] }).collect();
                        sink.AddLines(&rest);
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        sink.Close()?;
                        target.SetTransform(&identity);
                        target.FillGeometry(&geometry, &brush, None::<&ID2D1Brush>);
                    }
                    Shape::RoundRect {
                        centre,
                        rotation,
                        width,
                        height,
                        radius,
                    } => {
                        let rounded = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: -width / 2.0,
                                top: -height / 2.0,
                                right: width / 2.0,
                                bottom: height / 2.0,
                            },
                            radiusX: *radius,
                            radiusY: *radius,
                        };
                        target.SetTransform(&turned(*centre, *rotation));
                        match command.paint {
                            Paint::Fill => target.FillRoundedRectangle(&rounded, &brush),
                            Paint::Stroke(line) => target.DrawRoundedRectangle(
                                &rounded,
                                &brush,
                                line,
                                None::<&ID2D1StrokeStyle>,
                            ),
                        }
                    }
                    Shape::HalfDisc {
                        centre,
                        rotation,
                        radius,
                        drop,
                    } => {
                        // The upper half of the circle around (0, drop): from its left end over
                        // the top to its right end, closed by the diameter.
                        let geometry: ID2D1PathGeometry = self.factory.CreatePathGeometry()?;
                        let sink = geometry.Open()?;
                        sink.BeginFigure(
                            Vector2 {
                                X: -radius,
                                Y: *drop,
                            },
                            D2D1_FIGURE_BEGIN_FILLED,
                        );
                        sink.AddArc(&D2D1_ARC_SEGMENT {
                            point: Vector2 {
                                X: *radius,
                                Y: *drop,
                            },
                            size: D2D_SIZE_F {
                                width: *radius,
                                height: *radius,
                            },
                            rotationAngle: 0.0,
                            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                            arcSize: D2D1_ARC_SIZE_SMALL,
                        });
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        sink.Close()?;
                        target.SetTransform(&turned(*centre, *rotation));
                        target.FillGeometry(&geometry, &brush, None::<&ID2D1Brush>);
                    }
                }
            }
            target.SetTransform(&identity);
            if let Some(band) = band.filter(|band| {
                band.size.0 > 0
                    && band.size.1 > 0
                    && band.pixels.len() >= (band.size.0 * band.size.1 * 4) as usize
            }) {
                let mut kept = self.band.borrow_mut();
                if kept.as_ref().map(|(generation, _)| *generation) != Some(band.generation) {
                    // The band is drawn over the animation with its own transparency.
                    let properties = D2D1_BITMAP_PROPERTIES {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                        },
                        dpiX: 96.0,
                        dpiY: 96.0,
                    };
                    let bitmap = target.CreateBitmap(
                        D2D_SIZE_U {
                            width: band.size.0,
                            height: band.size.1,
                        },
                        Some(band.pixels.as_ptr().cast()),
                        band.size.0 * 4,
                        &properties,
                    )?;
                    *kept = Some((band.generation, bitmap));
                }
                if let Some((_, bitmap)) = kept.as_ref() {
                    let place = D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: band.size.0 as f32,
                        bottom: band.size.1 as f32,
                    };
                    target.DrawBitmap(
                        bitmap,
                        Some(&place),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                        None,
                    );
                }
            }
            target.EndDraw(None, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asks `control` through `ask` and counts how often the window's thread is woken.
    fn wakes(control: &SplashControl, ask: impl FnOnce(&mut Asked)) -> usize {
        let mut woken = 0;
        control.ask(ask, |_| woken += 1);
        woken
    }

    #[test]
    fn fr7_waiting_window_is_woken_only_by_what_is_asked_of_it() {
        // Asked before it opens: nothing is woken, and the window does it as it opens.
        let control = SplashControl::default();
        assert_eq!(
            wakes(&control, |asked| {
                asked.close_after.get_or_insert(Duration::from_secs(60));
            }),
            0
        );
        assert_eq!(
            control.opened(7),
            Asked {
                close: false,
                close_after: Some(Duration::from_secs(60)),
            }
        );
        // Open: one wake for each new ask, none for one that changes nothing.
        assert_eq!(wakes(&control, |asked| asked.close = true), 1);
        assert_eq!(wakes(&control, |asked| asked.close = true), 0);
        assert_eq!(
            wakes(&control, |asked| {
                asked.close_after.get_or_insert(Duration::from_secs(5));
            }),
            0
        );
        assert_eq!(control.asked().close_after, Some(Duration::from_secs(60)));
        // Gone: nothing reaches it.
        let control = SplashControl::default();
        control.opened(7);
        control.gone();
        assert_eq!(wakes(&control, |asked| asked.close = true), 0);
    }

    /// Opens the waiting window hidden on this test's thread, which starts DPI unaware as the
    /// window program's own threads do.
    fn open_hidden() -> HWND {
        open(
            SplashPurpose::Launch.title(crate::ui_language::user_language()),
            SplashPurpose::Launch,
            &Arc::new(SplashControl::default()),
            None,
        )
        .expect("the waiting window opens")
    }

    /// Closes the window [`open_hidden`] opened and lets its state go.
    fn close(window: HWND) {
        // SAFETY: this thread's window.
        unsafe { DestroyWindow(window) };
        STATE.with(|cell| cell.borrow_mut().take());
    }

    /// The effective DPI of the monitor `window` is on, as a per-monitor aware thread reads it.
    fn monitor_dpi(window: HWND) -> u32 {
        use windows_sys::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        let (mut x, mut y) = (0u32, 0u32);
        // SAFETY: a window of this thread and two numbers to fill.
        unsafe {
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        }
        x.max(96)
    }

    #[test]
    fn fr4_waiting_window_asks_the_animation_for_physical_pixels_at_the_monitors_dpi() {
        use windows_sys::Win32::UI::HiDpi::{
            GetAwarenessFromDpiAwarenessContext, GetWindowDpiAwarenessContext,
            DPI_AWARENESS_PER_MONITOR_AWARE,
        };
        let window = open_hidden();
        // A window that is not per-monitor aware is told 96 dpi on every monitor and is
        // stretched by Windows, blurred and clipped.
        // SAFETY: a window of this thread.
        let awareness =
            unsafe { GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(window)) };
        assert_eq!(awareness, DPI_AWARENESS_PER_MONITOR_AWARE);
        let dpi = monitor_dpi(window);
        let frame = with_state(|state| state.frame()).expect("the window has its state");
        assert_eq!(frame.dpi, dpi);
        assert_eq!(frame.size, boot_splash::window_size(dpi));
        assert_eq!(frame.size, client_size(window));
        close(window);
    }

    #[test]
    fn fr4_waiting_window_redraws_at_the_new_dpi_on_a_dpi_change() {
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
        let window = open_hidden();
        let before = with_state(|state| state.frame()).expect("the window has its state");
        let dpi = if before.dpi == 192 { 144 } else { 192 };
        let outer = outer_size(dpi);
        let mut suggested = RECT {
            left: 0,
            top: 0,
            right: outer.0,
            bottom: outer.1,
        };
        // SAFETY: this thread's window, and the rectangle Windows would suggest.
        unsafe {
            SendMessageW(
                window,
                WM_DPICHANGED,
                ((dpi << 16) | dpi) as WPARAM,
                &mut suggested as *mut RECT as LPARAM,
            );
        }
        let after = with_state(|state| state.frame()).expect("the window has its state");
        assert_eq!(after.dpi, dpi);
        assert_eq!(after.size, client_size(window));
        assert_ne!(after.size, before.size);
        close(window);
    }

    #[test]
    fn fr7_waiting_window_closes_on_the_ask_that_reaches_its_window() {
        let control = SplashControl::default();
        control.opened(42);
        let mut posted = Vec::new();
        control.ask(|asked| asked.close = true, |window| posted.push(window));
        assert_eq!(posted, vec![42]);
        assert!(control.asked().close);
    }

    /// The window `window`'s own AppUserModelID, if it has one.
    fn window_app_id(window: HWND) -> Option<String> {
        use windows::Win32::Foundation::PROPERTYKEY;
        use windows::Win32::UI::Shell::PropertiesSystem::{
            IPropertyStore, SHGetPropertyStoreForWindow,
        };
        const ID: PROPERTYKEY = PROPERTYKEY {
            fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
            pid: 5,
        };
        crate::compositor::widgets::png::with_com(|| {
            // SAFETY: COM calls on this thread's window; the value is read, then dropped.
            unsafe {
                let store: IPropertyStore =
                    SHGetPropertyStoreForWindow(windows::Win32::Foundation::HWND(window)).ok()?;
                let value = store.GetValue(&ID).ok()?;
                let inner = &value.Anonymous.Anonymous;
                if inner.vt != windows::Win32::System::Variant::VT_LPWSTR {
                    return None;
                }
                inner.Anonymous.pwszVal.to_string().ok()
            }
        })
    }

    #[test]
    fn fr7_waiting_window_stands_on_its_own_taskbar_button_with_the_robot_icon() {
        use dsa_host_core::compositor::boot_splash::TaskbarItem;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SendMessageW, ICON_BIG, ICON_SMALL, WM_GETICON,
        };
        let window = open_hidden();
        // Its own ID, never the app's.
        let own = crate::start_menu::app_user_model_id(TaskbarItem::BootSplash.name());
        assert_eq!(window_app_id(window).as_deref(), Some(own.as_str()));
        assert_ne!(
            own,
            crate::start_menu::app_user_model_id("com.example.notes")
        );
        // Its small and big icons are the robot head's, drawn for its DPI.
        for kind in [ICON_SMALL, ICON_BIG] {
            // SAFETY: this thread's window.
            let icon = unsafe { SendMessageW(window, WM_GETICON, kind as WPARAM, 0) };
            assert_ne!(icon, 0, "the window has no icon of kind {kind}");
        }
        assert!(with_state(|state| state
            .window_icons
            .as_ref()
            .is_some_and(WindowIcons::is_complete))
        .unwrap_or(false));
        // The band shows the robot head at the size a task window's app icon has.
        let side = with_state(|state| state.layout().title_bar.icon).expect("state");
        let drawn = with_state(|state| {
            // SAFETY: on the window's thread.
            unsafe { refresh_band(state) };
            state
                .icon
                .as_ref()
                .map(|((at, eyes), pixels)| (*at, *eyes, pixels.clone()))
        })
        .flatten()
        .expect("the band's icon");
        assert_eq!(drawn.0, side);
        assert_eq!(drawn.2, robot_head::paint(side, Some(drawn.1)));
        // Its properties are cleared before it goes.
        assert!(taskbar_item(window, None).is_ok());
        assert_eq!(window_app_id(window), None);
        close(window);
    }
}
