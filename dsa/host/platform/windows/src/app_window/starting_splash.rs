//! The window an app's window program shows while Android starts: the boot animation, drawn
//! with Direct2D on the splash background of the user's theme, until the app's own window
//! opens; then it fades out over it.
//!
//! What each frame shows, and when one is due, is `dsa_host_core::compositor::boot_animation`,
//! which every host shares; the fade and the window's size are
//! `dsa_host_core::compositor::boot_splash`. This only draws core's commands: one window of the
//! app's name and icon (so the taskbar shows the app), whose client area is a child window
//! named with what the window used to say ("Starting Android..."), so a screen reader still
//! reads it although nothing of it is written on the screen. A frame timer runs only while the
//! animation moves and the window can be seen: it stops when the window is minimized, and
//! never starts when the user turned animations off (the first frame then stands still). The
//! fade out goes through DWM's window opacity, so no frame is drawn for it at all. Once the
//! window is gone nothing of it is left: its thread ends and its Direct2D target is released.

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dsa_host_core::compositor::boot_animation::{self, BootAnimation, Frame, FrameStats};
use dsa_host_core::compositor::boot_splash;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, HDC, PAINTSTRUCT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, IsIconic, KillTimer, LoadCursorW, LoadIconW, MoveWindow, PostQuitMessage,
    RegisterClassExW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, SystemParametersInfoW, TranslateMessage, CW_USEDEFAULT, GWL_EXSTYLE,
    IDC_APPSTARTING, LWA_ALPHA, MSG, SIZE_MINIMIZED, SPI_GETCLIENTAREAANIMATION, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SW_SHOW, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND,
    WM_PAINT, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_CHILD,
    WS_EX_LAYERED, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
};

use crate::compositor::log::{note, CompositorLogger};

/// The class of the window shown while the app is being opened.
const STARTING_CLASS: &str = "DsaStartingApp";

/// The class of its client area, which draws the animation and carries the accessible name.
const SPLASH_CLASS: &str = "DsaStartingSplash";

/// The program's own icon: the app's, in an app's copy of the window host.
const ICON_ID: usize = 1;

/// The timer that draws the animation's next frame.
const FRAME_TIMER: usize = 1;

/// The timer that steps the fade out.
const FADE_TIMER: usize = 2;

/// What the window's thread keeps while it is open.
struct State {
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

/// Takes the window's size and DPI for the next frames, and fits the client area to it.
fn rebuild(hwnd: HWND, state: &mut State) {
    state.view = client_size(hwnd);
    // SAFETY: a window of this thread.
    state.dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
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

/// Runs the window, titled `title`, on the calling thread until it is closed; `hwnd` gets
/// the window once it is open. What it shows and how long its frames took is written to
/// `logger`.
pub fn run(title: &str, hwnd: &AtomicIsize, logger: Option<Arc<CompositorLogger>>) {
    let class = wide(STARTING_CLASS);
    let splash_class = wide(SPLASH_CLASS);
    let title = wide(title);
    let name = wide(super::launch::starting_text());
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
        let icon = LoadIconW(module, ICON_ID as *const u16);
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
            return;
        }
        let child_class = WNDCLASSEXW {
            lpfnWndProc: Some(splash_proc),
            lpszClassName: splash_class.as_ptr(),
            hIcon: std::ptr::null_mut(),
            hIconSm: std::ptr::null_mut(),
            ..frame_class
        };
        if RegisterClassExW(&child_class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return;
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        // Sized for the system DPI first and corrected for the monitor it opens on below.
        let outer = outer_size(GetDpiForSystem(), style);
        STATE.with(|cell| {
            *cell.borrow_mut() = Some(State {
                started: Instant::now(),
                fade: None,
                reduce_motion: reduce_motion(),
                dark: dark(),
                animation,
                painter: None,
                view: (0, 0),
                dpi: 96,
                stats: FrameStats::default(),
                child: std::ptr::null_mut(),
                logger,
            })
        });
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            style,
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
            return;
        }
        let dpi = GetDpiForWindow(window).max(96);
        let outer = outer_size(dpi, style);
        SetWindowPos(
            window,
            std::ptr::null_mut(),
            0,
            0,
            outer.0,
            outer.1,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE,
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
        STATE.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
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
            }
        });
        hwnd.store(window as isize, Ordering::SeqCst);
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

/// The outer size of a window of `style` whose client area is the splash's size at `dpi`.
fn outer_size(dpi: u32, style: u32) -> (i32, i32) {
    let (width, height) = boot_splash::window_size(dpi);
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width as i32,
        bottom: height as i32,
    };
    // SAFETY: a rectangle to adjust.
    unsafe { AdjustWindowRectExForDpi(&mut rect, style, 0, 0, dpi.max(96)) };
    (rect.right - rect.left, rect.bottom - rect.top)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    if wparam as u32 != SIZE_MINIMIZED {
                        rebuild(hwnd, state);
                    }
                    schedule(hwnd, state);
                }
            });
            0
        }
        WM_DPICHANGED => {
            // SAFETY: Windows passes the suggested window rectangle for the new DPI.
            let rect = unsafe { &*(lparam as *const RECT) };
            // SAFETY: this thread's window. WM_SIZE then takes the new size and DPI.
            unsafe {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            0
        }
        WM_SETTINGCHANGE => {
            // The theme or the animation setting may have changed.
            STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    state.reduce_motion = reduce_motion();
                    state.dark = dark();
                    rebuild(hwnd, state);
                    schedule(hwnd, state);
                }
            });
            invalidate(hwnd);
            0
        }
        WM_TIMER if wparam == FRAME_TIMER => {
            invalidate(hwnd);
            STATE.with(|cell| {
                if let Some(state) = cell.borrow().as_ref() {
                    schedule(hwnd, state);
                }
            });
            0
        }
        WM_TIMER if wparam == FADE_TIMER => {
            let left = STATE.with(|cell| {
                let state = cell.borrow();
                let state = state.as_ref()?;
                let since = state.fade?.elapsed();
                (!boot_splash::crossfade_done(since, state.reduce_motion))
                    .then(|| boot_splash::crossfade_opacity(since, state.reduce_motion))
            });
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
        WM_CLOSE => {
            // Fades out over the app's window, then goes. Asked again meanwhile, it only
            // goes on fading. With animations off it goes at once.
            let fade = STATE.with(|cell| match cell.borrow_mut().as_mut() {
                Some(state) if state.reduce_motion => Some(false),
                Some(state) if state.fade.is_some() => None,
                Some(state) => {
                    state.fade = Some(Instant::now());
                    Some(true)
                }
                None => Some(false),
            });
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
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        // SAFETY: the default handling of every other message.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn invalidate(hwnd: HWND) {
    STATE.with(|cell| {
        if let Some(state) = cell.borrow().as_ref() {
            let target = if state.child.is_null() {
                hwnd
            } else {
                state.child
            };
            // SAFETY: a window of this thread.
            unsafe { InvalidateRect(target, std::ptr::null(), 0) };
        }
    });
}

unsafe extern "system" fn splash_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            // SAFETY: painting this window, between BeginPaint and EndPaint.
            unsafe {
                let mut paint: PAINTSTRUCT = std::mem::zeroed();
                let dc = BeginPaint(hwnd, &mut paint);
                STATE.with(|cell| {
                    if let Some(state) = cell.borrow_mut().as_mut() {
                        draw_frame(dc, state);
                    }
                });
                EndPaint(hwnd, &paint);
            }
            0
        }
        // SAFETY: the default handling of every other message.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// Builds the frame for now and draws it into `dc`, the client area's paint DC.
///
/// # Safety
/// `dc` is the DC of a `BeginPaint` on this thread, valid until its `EndPaint`.
unsafe fn draw_frame(dc: HDC, state: &mut State) {
    let (width, height) = state.view;
    if width == 0 || height == 0 {
        return;
    }
    let built = Instant::now();
    let frame = match state.animation {
        Some(animation) => {
            let t = animation.time_at(state.started.elapsed(), state.reduce_motion);
            animation.frame(t, state.view, state.dpi, state.dark)
        }
        None => Frame {
            size: state.view,
            dpi: state.dpi,
            background: rgb(dsa_host_core::compositor::splash::background(state.dark)),
            commands: Vec::new(),
        },
    };
    let build = built.elapsed();
    let drawn = Instant::now();
    if state.painter.is_none() {
        // SAFETY: Direct2D calls on this thread.
        state.painter = unsafe { Painter::new() }.ok();
    }
    let Some(painter) = state.painter.as_ref() else {
        return;
    };
    // SAFETY: `dc` is valid for this paint, as the caller promises.
    if unsafe { painter.draw(dc, &frame) }.is_err() {
        // A lost target is made again for the next frame.
        state.painter = None;
        return;
    }
    state.stats.add(build, drawn.elapsed());
}

/// `[r, g, b]` of `0xAARRGGBB`.
fn rgb(argb: u32) -> [u8; 3] {
    [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8]
}

/// Direct2D's factory and a render target that draws into a GDI DC.
struct Painter {
    factory: windows::Win32::Graphics::Direct2D::ID2D1Factory,
    target: windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget,
}

impl Painter {
    /// # Safety
    /// Called on the window's thread; the factory is single threaded.
    unsafe fn new() -> windows::core::Result<Painter> {
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT,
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
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let target = factory.CreateDCRenderTarget(&properties)?;
            Ok(Painter { factory, target })
        }
    }

    /// Draws `frame`'s commands, back to front, over its background.
    ///
    /// # Safety
    /// `dc` is a valid DC of this thread for the whole call.
    unsafe fn draw(&self, dc: HDC, frame: &Frame) -> windows::core::Result<()> {
        use boot_animation::{Paint, Shape};
        use windows::Win32::Foundation::RECT as WinRect;
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FILL_MODE_WINDING,
            D2D_RECT_F, D2D_SIZE_F,
        };
        use windows::Win32::Graphics::Direct2D::{
            ID2D1Brush, ID2D1PathGeometry, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL, D2D1_ROUNDED_RECT,
            D2D1_SWEEP_DIRECTION_CLOCKWISE,
        };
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
            target.EndDraw(None, None)
        }
    }
}
