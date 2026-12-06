//! The window an app's window host shows while Android starts: the boot animation, drawn with
//! Core Graphics on the splash background of the user's appearance, until the app's own window
//! opens; then it fades out over it.
//!
//! What each frame shows, and when one is due, is `dsa_host_core::compositor::boot_animation`,
//! shared with every host; the fade and the window's size are
//! `dsa_host_core::compositor::boot_splash`. This only draws core's commands: a flipped view
//! (y downwards, as core's commands are) whose `drawRect:` draws the frame for now, and a
//! timer on the main run loop that asks for the next one while the window can be seen: it stops
//! whenever AppKit reports that no part of the window can be seen (minimized, covered or on
//! another Space) and starts again when it can. With "Reduce motion" on, the first frame stands
//! still, no timer runs and the window goes at once.
//! The window's visible text is gone; its accessibility label still says Android is starting.
//!
//! The animation fills the whole window, as a task window's app runs under its title bar: the
//! title bar is transparent over full-size content, so the frames start at the window's top
//! edge and their centre is the window's centre, as core lays the waiting window out
//! (`boot_splash::SplashLayout`: the view is the whole window). The traffic lights
//! stay where AppKit puts them; after them stand core's green robot head
//! (`dsa_host_core::compositor::robot_head`) and the title, centred on the buttons as a task
//! window's name is ([`super::title_bar::title_layout`]), the title in the text colour of the
//! appearance the animation's background calls for. Dragging the title bar moves the window, as
//! AppKit does. The robot is an image view, not the window's document icon, so no proxy icon
//! or path menu comes with it.
//!
//! The window closes when the app's own window opens, so it does not show the app: its title
//! says that Android is starting, and the robot head is the Dock's icon for the program and the
//! window's minimized image while it shows. Each icon carries the head drawn from core's
//! geometry at every pixel size AppKit may pick for the screen's scale, so it is sharp on every
//! display without being drawn again. The Dock gives one tile to a program, and the waiting
//! window lives in the app's own program, so its tile is the app's: it shows the robot while the
//! window waits, and the app's icon again from the moment the app's window opens.
//!
//! The same window plays the animation on its own for the settings app's About page
//! ([`run_preview`], `dsa-app-window --boot-animation`): titled and named as core's
//! [`SplashPurpose::Preview`] says, it loops until the user closes it (the close button or
//! Esc), goes at once without the fade, and the program ends with it. Its size, its frames, its
//! frame timer and its appearance are the waiting window's.
//!
//! While a launch waits for Android on another thread, the main thread sleeps in
//! [`wait_for_event`] until an event comes: the user's, AppKit's, a frame timer's, or the
//! [`wake`] the waiting thread sends when it has news. Nothing wakes it on a schedule.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use dsa_host_core::compositor::boot_animation::{self, BootAnimation, Frame, FrameStats};
use dsa_host_core::compositor::boot_splash::{self, SplashPurpose};
use dsa_host_core::compositor::robot_head;
use dsa_host_core::compositor::splash;
use objc2::encode::{Encoding, RefEncode};
use objc2::msg_send;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, MessageReceiver, Sel};
use objc2::sel;

use crate::objc::{class, ns_string, CGPoint, CGRect, CGSize};

/// `NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable`,
/// with `NSWindowStyleMaskFullSizeContentView`, so the animation runs under the title bar.
const STYLE: usize = 1 | 2 | 4 | (1 << 15);

/// `NSWindowTitleHidden`: AppKit draws no title; the name's label stands after the buttons.
const TITLE_HIDDEN: isize = 1;

/// `NSWindowOcclusionStateVisible`: some of the window can be seen.
const OCCLUSION_VISIBLE: usize = 1 << 1;

/// Core Graphics' drawing context, only ever behind a pointer.
#[repr(C)]
struct CGContext {
    _private: [u8; 0],
}

// SAFETY: `CGContextRef` is a pointer to the opaque `struct CGContext`, as AppKit's
// `-[NSGraphicsContext CGContext]` declares it.
unsafe impl RefEncode for CGContext {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGContext", &[]));
}

type CGContextRef = *mut CGContext;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGContextSaveGState(c: CGContextRef);
    fn CGContextRestoreGState(c: CGContextRef);
    fn CGContextScaleCTM(c: CGContextRef, sx: f64, sy: f64);
    fn CGContextTranslateCTM(c: CGContextRef, tx: f64, ty: f64);
    fn CGContextRotateCTM(c: CGContextRef, angle: f64);
    fn CGContextSetRGBFillColor(c: CGContextRef, r: f64, g: f64, b: f64, a: f64);
    fn CGContextSetRGBStrokeColor(c: CGContextRef, r: f64, g: f64, b: f64, a: f64);
    fn CGContextSetLineWidth(c: CGContextRef, width: f64);
    fn CGContextFillRect(c: CGContextRef, rect: CGRect);
    fn CGContextBeginPath(c: CGContextRef);
    fn CGContextMoveToPoint(c: CGContextRef, x: f64, y: f64);
    fn CGContextAddLineToPoint(c: CGContextRef, x: f64, y: f64);
    fn CGContextAddArcToPoint(c: CGContextRef, x1: f64, y1: f64, x2: f64, y2: f64, radius: f64);
    fn CGContextClosePath(c: CGContextRef);
    fn CGContextFillPath(c: CGContextRef);
    fn CGContextStrokePath(c: CGContextRef);
}

/// The waiting window while it is shown.
struct Shown {
    window: Retained<AnyObject>,
    _view: Retained<AnyObject>,
    _name: Option<Retained<AnyObject>>,
    _robot: Option<Retained<AnyObject>>,
    timer: *mut AnyObject,
    /// How often the timer fires; `None` when the first frame stands still.
    interval: Option<Duration>,
    /// Why the window is open: an app waiting for Android, or the preview.
    purpose: SplashPurpose,
    animation: Option<&'static BootAnimation>,
    started: Instant,
    dark: bool,
    reduce_motion: bool,
    stats: FrameStats,
    size: (u32, u32),
    dpi: u32,
}

thread_local! {
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

/// Whether the user turned on "Reduce motion".
unsafe fn reduce_motion() -> bool {
    let Ok(workspace) = class(c"NSWorkspace") else {
        return false;
    };
    let shared: *mut AnyObject = msg_send![workspace, sharedWorkspace];
    if shared.is_null() {
        return false;
    }
    msg_send![shared, accessibilityDisplayShouldReduceMotion]
}

/// Whether the user's appearance is dark.
unsafe fn dark() -> bool {
    (|| -> Option<bool> {
        let app: *mut AnyObject = msg_send![class(c"NSApplication").ok()?, sharedApplication];
        let appearance: *mut AnyObject = msg_send![app, effectiveAppearance];
        if appearance.is_null() {
            return None;
        }
        let name: *mut AnyObject = msg_send![appearance, name];
        Some(crate::objc::string_of(name).contains("Dark"))
    })()
    .unwrap_or(false)
}

/// The view that draws the animation: flipped, so its units run down as core's do.
fn view_class() -> Result<&'static AnyClass, String> {
    static CLASS: OnceLock<Result<&'static AnyClass, String>> = OnceLock::new();
    CLASS
        .get_or_init(|| unsafe {
            let mut builder = ClassBuilder::new(c"DSABootAnimationView", class(c"NSView")?)
                .ok_or("the boot animation's view class is already defined")?;
            builder.add_method(
                sel!(drawRect:),
                draw_rect as unsafe extern "C-unwind" fn(_, _, _),
            );
            builder.add_method(
                sel!(isFlipped),
                is_flipped as unsafe extern "C-unwind" fn(_, _) -> _,
            );
            builder.add_method(
                sel!(bootAnimationTick:),
                tick as unsafe extern "C-unwind" fn(_, _, _),
            );
            builder.add_method(
                sel!(acceptsFirstResponder),
                accepts_first_responder as unsafe extern "C-unwind" fn(_, _) -> _,
            );
            builder.add_method(
                sel!(keyDown:),
                key_down as unsafe extern "C-unwind" fn(_, _, _),
            );
            builder.add_method(
                sel!(bootAnimationWindowWillClose:),
                window_will_close as unsafe extern "C-unwind" fn(_, _, _),
            );
            builder.add_method(
                sel!(bootAnimationOcclusionChanged:),
                occlusion_changed as unsafe extern "C-unwind" fn(_, _, _),
            );
            Ok(builder.register())
        })
        .clone()
}

unsafe extern "C-unwind" fn is_flipped(_this: &AnyObject, _: Sel) -> Bool {
    Bool::YES
}

/// The purpose of the window shown now, if one is.
fn shown_purpose() -> Option<SplashPurpose> {
    SHOWN.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|shown| shown.as_ref().map(|s| s.purpose))
    })
}

/// The view takes the keyboard only when Esc closes the window (the preview); the waiting
/// window of a launch takes no keys, as before.
unsafe extern "C-unwind" fn accepts_first_responder(_this: &AnyObject, _: Sel) -> Bool {
    Bool::new(shown_purpose().is_some_and(SplashPurpose::closes_on_escape))
}

/// `kVK_Escape`, the key code AppKit reports for Esc.
const KEY_ESCAPE: u16 = 53;

/// Esc closes the preview, as its close button does. No other key does anything.
unsafe extern "C-unwind" fn key_down(this: &AnyObject, _: Sel, event: *mut AnyObject) {
    if event.is_null() || !shown_purpose().is_some_and(SplashPurpose::closes_on_escape) {
        return;
    }
    let code: u16 = msg_send![event, keyCode];
    if code != KEY_ESCAPE {
        return;
    }
    let window: *mut AnyObject = msg_send![this, window];
    if !window.is_null() {
        let _: () = msg_send![window, performClose: std::ptr::null::<AnyObject>()];
    }
}

/// The preview's window is closing: the program ends with it, so nothing of it is left.
unsafe extern "C-unwind" fn window_will_close(_this: &AnyObject, _: Sel, _note: *mut AnyObject) {
    if shown_purpose() != Some(SplashPurpose::Preview) {
        return;
    }
    // The window stays AppKit's until it has closed; only its timer is stopped here, and the
    // program's end lets go of the rest.
    SHOWN.with(|cell| {
        let Ok(mut shown) = cell.try_borrow_mut() else {
            return;
        };
        let Some(shown) = shown.as_mut() else {
            return;
        };
        eprintln!(
            "dsa-app-window: {}",
            shown
                .stats
                .faded_line(shown.size, shown.dpi, shown.started.elapsed())
        );
        if !shown.timer.is_null() {
            // SAFETY: a timer this scheduled and still holds; it is let go once.
            let _: () = unsafe { msg_send![shown.timer, invalidate] };
            shown.timer = std::ptr::null_mut();
        }
    });
    let Ok(app_class) = class(c"NSApplication") else {
        std::process::exit(0);
    };
    let app: *mut AnyObject = msg_send![app_class, sharedApplication];
    let _: () = msg_send![app, terminate: std::ptr::null::<AnyObject>()];
}

/// What the frame timer does when AppKit says whether any of the window can be seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerChange {
    /// Nothing changes.
    Keep,
    /// The running timer stops: nothing of the window can be seen.
    Stop,
    /// A timer starts at this interval, and a frame for now is drawn: the window can be seen
    /// again and its animation moves.
    Start(Duration),
}

/// What the frame timer does when the window becomes `visible` or not, while a timer is
/// `running` or not, for an animation that moves at `interval` (`None` when it stands still).
fn timer_change(visible: bool, running: bool, interval: Option<Duration>) -> TimerChange {
    match (visible, running, interval) {
        (false, true, _) => TimerChange::Stop,
        (true, false, Some(every)) => TimerChange::Start(every),
        _ => TimerChange::Keep,
    }
}

/// AppKit says whether any of the window can be seen: its frame timer runs only while some
/// can, and a frame for now is drawn when it can be seen again. The waiting window and the
/// preview both listen.
unsafe extern "C-unwind" fn occlusion_changed(this: &AnyObject, _: Sel, _note: *mut AnyObject) {
    let window: *mut AnyObject = msg_send![this, window];
    if window.is_null() {
        return;
    }
    let occlusion: usize = msg_send![window, occlusionState];
    let visible = occlusion & OCCLUSION_VISIBLE != 0;
    SHOWN.with(|cell| {
        let Ok(mut shown) = cell.try_borrow_mut() else {
            return;
        };
        let Some(shown) = shown.as_mut() else {
            return;
        };
        match timer_change(visible, !shown.timer.is_null(), shown.interval) {
            TimerChange::Stop => {
                // SAFETY: a timer this scheduled and still holds; it is let go once.
                let _: () = unsafe { msg_send![shown.timer, invalidate] };
                shown.timer = std::ptr::null_mut();
            }
            TimerChange::Start(every) => {
                // SAFETY: the main thread, with the view this window shows.
                unsafe {
                    shown.timer = schedule_frames(this, every);
                    let _: () = msg_send![this, setNeedsDisplay: true];
                }
            }
            TimerChange::Keep => {}
        }
    });
}

/// A timer on the main run loop that asks `view` for a frame `every` so often; null when
/// Foundation has no timers.
///
/// # Safety
/// On the main thread, with a live view of the boot animation's class.
unsafe fn schedule_frames(view: &AnyObject, every: Duration) -> *mut AnyObject {
    let Ok(timers) = class(c"NSTimer") else {
        return std::ptr::null_mut();
    };
    // SAFETY: as the caller promises.
    unsafe {
        msg_send![
            timers,
            scheduledTimerWithTimeInterval: every.as_secs_f64(),
            target: view,
            selector: sel!(bootAnimationTick:),
            userInfo: std::ptr::null::<AnyObject>(),
            repeats: true
        ]
    }
}

/// The timer: asks for the next frame while some of the window can be seen. A window that
/// is minimized or covered draws nothing.
unsafe extern "C-unwind" fn tick(this: &AnyObject, _: Sel, _timer: *mut AnyObject) {
    let window: *mut AnyObject = msg_send![this, window];
    if window.is_null() {
        return;
    }
    let occlusion: usize = msg_send![window, occlusionState];
    let minimized: bool = msg_send![window, isMiniaturized];
    let visible = occlusion & OCCLUSION_VISIBLE != 0 && !minimized;
    let due = SHOWN.with(|cell| {
        cell.try_borrow().ok().and_then(|shown| {
            let shown = shown.as_ref()?;
            shown
                .animation?
                .frame_interval(shown.reduce_motion, visible)
        })
    });
    if due.is_some() {
        let _: () = msg_send![this, setNeedsDisplay: true];
    }
}

/// Draws the frame for now into the view's context.
unsafe extern "C-unwind" fn draw_rect(this: &AnyObject, _: Sel, _dirty: CGRect) {
    let Ok(contexts) = class(c"NSGraphicsContext") else {
        return;
    };
    let current: *mut AnyObject = msg_send![contexts, currentContext];
    if current.is_null() {
        return;
    }
    let context: CGContextRef = msg_send![current, CGContext];
    if context.is_null() {
        return;
    }
    let bounds: CGRect = msg_send![this, bounds];
    let window: *mut AnyObject = msg_send![this, window];
    let scale: f64 = if window.is_null() {
        1.0
    } else {
        msg_send![window, backingScaleFactor]
    };
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let size = (
        (bounds.size.width * scale).round() as u32,
        (bounds.size.height * scale).round() as u32,
    );
    let dpi = (96.0 * scale).round() as u32;
    SHOWN.with(|cell| {
        let Ok(mut shown) = cell.try_borrow_mut() else {
            return;
        };
        let Some(shown) = shown.as_mut() else {
            return;
        };
        shown.size = size;
        shown.dpi = dpi;
        let built = Instant::now();
        let frame = match shown.animation {
            Some(animation) => {
                let t = animation.time_at(shown.started.elapsed(), shown.reduce_motion);
                animation.frame(t, size, dpi, shown.dark)
            }
            None => Frame {
                size,
                dpi,
                background: rgb(splash::background(shown.dark)),
                commands: Vec::new(),
            },
        };
        let build = built.elapsed();
        let drawn = Instant::now();
        // SAFETY: the context of this drawRect:, on the main thread.
        unsafe { paint(context, scale, &frame) };
        shown.stats.add(build, drawn.elapsed());
    });
}

/// `[r, g, b]` of `0xAARRGGBB`.
fn rgb(argb: u32) -> [u8; 3] {
    [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8]
}

/// Draws `frame`, whose units are device pixels, into `c`, whose units are points.
///
/// # Safety
/// `c` is the current Core Graphics context of a `drawRect:`.
unsafe fn paint(c: CGContextRef, scale: f64, frame: &Frame) {
    use boot_animation::{Paint, Shape};
    let channel = |v: u8| f64::from(v) / 255.0;
    // SAFETY: Core Graphics calls on the context the caller vouches for, balanced saves.
    unsafe {
        CGContextSaveGState(c);
        CGContextScaleCTM(c, 1.0 / scale, 1.0 / scale);
        let [r, g, b] = frame.background;
        CGContextSetRGBFillColor(c, channel(r), channel(g), channel(b), 1.0);
        CGContextFillRect(
            c,
            CGRect {
                origin: CGPoint::default(),
                size: CGSize {
                    width: f64::from(frame.size.0),
                    height: f64::from(frame.size.1),
                },
            },
        );
        for command in &frame.commands {
            let [r, g, b] = command.color;
            let alpha = f64::from(command.opacity);
            CGContextSetRGBFillColor(c, channel(r), channel(g), channel(b), alpha);
            CGContextSetRGBStrokeColor(c, channel(r), channel(g), channel(b), alpha);
            CGContextSaveGState(c);
            CGContextBeginPath(c);
            match &command.shape {
                Shape::Polygon(points) => {
                    for (i, p) in points.iter().enumerate() {
                        let (x, y) = (f64::from(p[0]), f64::from(p[1]));
                        if i == 0 {
                            CGContextMoveToPoint(c, x, y);
                        } else {
                            CGContextAddLineToPoint(c, x, y);
                        }
                    }
                    CGContextClosePath(c);
                }
                Shape::RoundRect {
                    centre,
                    rotation,
                    width,
                    height,
                    radius,
                } => {
                    CGContextTranslateCTM(c, f64::from(centre[0]), f64::from(centre[1]));
                    CGContextRotateCTM(c, f64::from(*rotation));
                    let (w, h, r) = (
                        f64::from(*width) / 2.0,
                        f64::from(*height) / 2.0,
                        f64::from(*radius),
                    );
                    CGContextMoveToPoint(c, -w + r, -h);
                    CGContextAddArcToPoint(c, w, -h, w, h, r);
                    CGContextAddArcToPoint(c, w, h, -w, h, r);
                    CGContextAddArcToPoint(c, -w, h, -w, -h, r);
                    CGContextAddArcToPoint(c, -w, -h, w, -h, r);
                    CGContextClosePath(c);
                }
                Shape::HalfDisc {
                    centre,
                    rotation,
                    radius,
                    drop,
                } => {
                    // The upper half of the circle around (0, drop): two quarter arcs from its
                    // left end over the top to its right end, closed by the diameter.
                    CGContextTranslateCTM(c, f64::from(centre[0]), f64::from(centre[1]));
                    CGContextRotateCTM(c, f64::from(*rotation));
                    let (r, d) = (f64::from(*radius), f64::from(*drop));
                    CGContextMoveToPoint(c, -r, d);
                    CGContextAddArcToPoint(c, -r, d - r, 0.0, d - r, r);
                    CGContextAddArcToPoint(c, r, d - r, r, d, r);
                    CGContextClosePath(c);
                }
            }
            match command.paint {
                Paint::Fill => CGContextFillPath(c),
                Paint::Stroke(line) => {
                    CGContextSetLineWidth(c, f64::from(line));
                    CGContextStrokePath(c);
                }
            }
            CGContextRestoreGState(c);
        }
        CGContextRestoreGState(c);
    }
}

/// Shows the window on the main thread, titled that Android is starting. It stays until
/// [`dismiss`].
pub fn show() {
    let purpose = SplashPurpose::Launch;
    let title = purpose.title(crate::ui_language::current());
    // SAFETY: AppKit calls on the main thread, on objects this keeps alive.
    if let Err(why) = unsafe { open(title, purpose) } {
        eprintln!("dsa-app-window: the starting window could not be shown: {why}");
    }
}

/// Plays the boot animation in the waiting window until the user closes it, for the settings
/// app's About page: Android is not started and the service is not asked anything. It runs
/// the application's run loop on the main thread, and the program ends when the window closes.
pub fn run_preview() -> Result<(), String> {
    if !crate::objc::is_main_thread() {
        return Err("the boot animation must run on the main thread".into());
    }
    let purpose = SplashPurpose::Preview;
    let title = purpose.title(crate::ui_language::current());
    // SAFETY: AppKit calls on the main thread, on objects this keeps alive.
    unsafe {
        let app: *mut AnyObject = msg_send![class(c"NSApplication")?, sharedApplication];
        // A regular app: in the Dock, and taking the keyboard, so Esc reaches the window.
        let _: bool = msg_send![app, setActivationPolicy: 0isize];
        open(title, purpose)?;
        let _: () = msg_send![app, run];
    }
    Ok(())
}

unsafe fn open(title: &str, purpose: SplashPurpose) -> Result<(), String> {
    let app: *mut AnyObject = msg_send![class(c"NSApplication")?, sharedApplication];
    let (width, height) = boot_splash::WINDOW_DIP;
    let rect = CGRect {
        origin: CGPoint::default(),
        size: CGSize {
            width: f64::from(width),
            height: f64::from(height),
        },
    };
    let allocated: Allocated<AnyObject> = msg_send![class(c"NSWindow")?, alloc];
    let window: Option<Retained<AnyObject>> = msg_send![
        allocated,
        initWithContentRect: rect,
        styleMask: STYLE,
        backing: 2usize,
        defer: false
    ];
    let window = window.ok_or("AppKit could not make the starting window")?;
    let _: () = msg_send![&*window, setReleasedWhenClosed: false];
    // The title bar is transparent over the animation; the title stays the window's name for
    // the Dock, Mission Control and VoiceOver, and the label below draws it.
    let _: () = msg_send![&*window, setTitlebarAppearsTransparent: true];
    let _: () = msg_send![&*window, setTitleVisibility: TITLE_HIDDEN];
    let _: () = msg_send![&*window, setTitle: &*ns_string(title)];
    let scale: f64 = msg_send![&*window, backingScaleFactor];
    let scale = if scale > 0.0 { scale } else { 1.0 };

    let allocated: Allocated<AnyObject> = msg_send![view_class()?, alloc];
    let view: Option<Retained<AnyObject>> = msg_send![allocated, initWithFrame: rect];
    let view = view.ok_or("AppKit could not make the starting window's view")?;
    let _: () = msg_send![&*window, setContentView: &*view];
    // Screen readers hear what the window waits for; nothing of it is drawn.
    let label = ns_string(purpose.accessible_name(crate::ui_language::current()));
    let _: () = msg_send![&*view, setAccessibilityLabel: &*label];
    let _: () = msg_send![&*window, setAccessibilityLabel: &*label];

    let animation = match boot_animation::embedded() {
        Ok(animation) => Some(animation),
        Err(why) => {
            eprintln!(
                "dsa-app-window: boot animation: not shown, the embedded file is wrong: {why}"
            );
            None
        }
    };
    let reduce = reduce_motion();
    let dark = dark();
    // The title bar's text takes the tone the animation's background calls for.
    let tone = boot_splash::title_bar_tone(boot_splash::background(dark));
    if let Ok(appearances) = class(c"NSAppearance") {
        let name = ns_string(super::title_bar::appearance_name(tone));
        let appearance: *mut AnyObject = msg_send![appearances, appearanceNamed: &*name];
        if !appearance.is_null() {
            let _: () = msg_send![&*window, setAppearance: appearance];
        }
    }
    // The robot head after the window buttons, its eyes in the animation's background, and
    // the title after it.
    let (robot, name_start) = match add_robot(&window, boot_splash::background(dark)) {
        Ok((robot, start)) => (Some(robot), Some(start)),
        Err(why) => {
            eprintln!("dsa-app-window: the starting window shows no robot head: {why}");
            (None, None)
        }
    };
    // The Dock's icon and the minimized window's image while the window shows.
    match robot_image(DOCK_POINTS, &boot_splash::SHELL_ICON_SIDES, None) {
        Ok(image) => {
            if !app.is_null() {
                let _: () = msg_send![app, setApplicationIconImage: &*image];
            }
            let _: () = msg_send![&*window, setMiniwindowImage: &*image];
        }
        Err(why) => eprintln!("dsa-app-window: the Dock shows no robot head: {why}"),
    }
    let name = match add_name(&window, title, name_start) {
        Ok(name) => Some(name),
        Err(why) => {
            eprintln!("dsa-app-window: the starting window shows no name: {why}");
            None
        }
    };
    let size = (
        (f64::from(width) * scale).round() as u32,
        (f64::from(height) * scale).round() as u32,
    );
    let dpi = (96.0 * scale).round() as u32;
    let interval = animation.and_then(|a| a.frame_interval(reduce, true));
    class(c"NSTimer")?;
    let timer: *mut AnyObject = match interval {
        Some(every) => schedule_frames(&view, every),
        None => std::ptr::null_mut(),
    };
    eprintln!(
        "dsa-app-window: {}",
        FrameStats::shown_line(size, dpi, dark, reduce, interval)
    );
    // Kept before the window is ordered in, so its first drawRect: finds it.
    SHOWN.with(|cell| {
        *cell.borrow_mut() = Some(Shown {
            window: window.clone(),
            _view: view,
            _name: name,
            _robot: robot,
            timer,
            interval,
            purpose,
            animation,
            started: Instant::now(),
            dark,
            reduce_motion: reduce,
            stats: FrameStats::default(),
            size,
            dpi,
        })
    });

    watch(&window, purpose)?;

    let _: () = msg_send![&*window, center];
    let _: () = msg_send![&*window, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()];
    if !app.is_null() {
        let _: () = msg_send![app, activateIgnoringOtherApps: true];
    }
    Ok(())
}

/// Lets the view hear what AppKit says of its window: whether any of it can be seen, which
/// starts and stops the frame timer, for both purposes; and for the preview, that it closes,
/// which ends the program. The preview's view also takes the keyboard, so Esc reaches it.
///
/// # Safety
/// AppKit calls on the main thread, on a live window whose content view is the animation's.
unsafe fn watch(window: &AnyObject, purpose: SplashPurpose) -> Result<(), String> {
    // SAFETY: as the caller promises.
    unsafe {
        let view: *mut AnyObject = msg_send![window, contentView];
        if view.is_null() {
            return Err("the window has no view to watch it".into());
        }
        let center: *mut AnyObject = msg_send![class(c"NSNotificationCenter")?, defaultCenter];
        let mut watched = vec![(
            sel!(bootAnimationOcclusionChanged:),
            "NSWindowDidChangeOcclusionStateNotification",
        )];
        if purpose == SplashPurpose::Preview {
            watched.push((
                sel!(bootAnimationWindowWillClose:),
                "NSWindowWillCloseNotification",
            ));
        }
        for (selector, name) in watched {
            let name = ns_string(name);
            let _: () = msg_send![
                center,
                addObserver: view,
                selector: selector,
                name: &*name,
                object: window
            ];
        }
        if purpose.closes_on_escape() {
            let _: bool = msg_send![window, makeFirstResponder: view];
        }
    }
    Ok(())
}

/// The side of the Dock's icon, in points; its images go up to four times as many pixels for
/// the Dock's magnification on a Retina display.
const DOCK_POINTS: f64 = 128.0;

/// The robot head as an image `points` square, with one representation for each pixel side of
/// `sides`, each drawn from core's geometry, so AppKit draws the one that matches the screen's
/// scale and nothing is ever stretched. Its eyes are `eyes`, or cut out when `None`.
///
/// # Safety
/// AppKit calls on the main thread.
unsafe fn robot_image(
    points: f64,
    sides: &[u32],
    eyes: Option<[u8; 3]>,
) -> Result<Retained<AnyObject>, String> {
    let size = CGSize {
        width: points,
        height: points,
    };
    // SAFETY: as the caller promises; every object is checked before it is messaged.
    unsafe {
        let image: Allocated<AnyObject> = msg_send![class(c"NSImage")?, alloc];
        let image: Option<Retained<AnyObject>> = msg_send![image, initWithSize: size];
        let image = image.ok_or("AppKit could not make the robot head's image")?;
        let reps = class(c"NSBitmapImageRep")?;
        let mut any = false;
        for &side in sides {
            let data = crate::objc::ns_data(&robot_head::png(side, eyes))?;
            let rep: *mut AnyObject = msg_send![reps, imageRepWithData: &*data];
            if rep.is_null() {
                continue;
            }
            let _: () = msg_send![rep, setSize: size];
            let _: () = msg_send![&*image, addRepresentation: rep];
            any = true;
        }
        if !any {
            return Err("AppKit read none of the robot head's images".into());
        }
        Ok(image)
    }
}

/// The robot head in the title bar the window buttons stand in, after the zoom button where a
/// task window's name starts, at the size of a task window's app icon at 100 % in points and
/// centred on the buttons, its eyes `eyes`. Returns its view and where the title starts after
/// it, the space a task window's title bar keeps between its icon and its name.
///
/// # Safety
/// AppKit calls on the main thread, on a live window.
unsafe fn add_robot(
    window: &AnyObject,
    eyes: [u8; 3],
) -> Result<(Retained<AnyObject>, f64), String> {
    use dsa_host_core::compositor::caption::{ICON_AT_100, TITLE_PADDING_AT_100};
    // SAFETY: as the caller promises; every object is checked before it is messaged.
    unsafe {
        let _: () = msg_send![window, layoutIfNeeded];
        let close: *mut AnyObject = msg_send![window, standardWindowButton: 0usize];
        let zoom: *mut AnyObject = msg_send![window, standardWindowButton: 2usize];
        if close.is_null() || zoom.is_null() {
            return Err("the window has no window buttons".into());
        }
        let bar: *mut AnyObject = msg_send![close, superview];
        if bar.is_null() {
            return Err("the window has no title bar to put it in".into());
        }
        let side = f64::from(ICON_AT_100);
        // Sharp at 1x, 2x and 3x, the scales a Mac's displays have.
        let sides = [ICON_AT_100, ICON_AT_100 * 2, ICON_AT_100 * 3];
        let image = robot_image(side, &sides, Some(eyes))?;
        let view: *mut AnyObject = msg_send![class(c"NSImageView")?, imageViewWithImage: &*image];
        if view.is_null() {
            return Err("AppKit could not make the robot head's view".into());
        }
        let close_frame: CGRect = msg_send![close, frame];
        let zoom_frame: CGRect = msg_send![zoom, frame];
        let left = zoom_frame.origin.x + zoom_frame.size.width + super::title_bar::NAME_GAP;
        let centre = close_frame.origin.y + close_frame.size.height / 2.0;
        let _: () = msg_send![
            view,
            setFrame: CGRect {
                origin: CGPoint { x: left, y: centre - side / 2.0 },
                size: CGSize { width: side, height: side },
            }
        ];
        // `NSImageScaleProportionallyUpOrDown`: the image fills the view it was drawn for.
        let _: () = msg_send![view, setImageScaling: 3usize];
        let _: () = msg_send![bar, addSubview: view];
        let view = Retained::retain(view).ok_or("the robot head's view went away")?;
        Ok((view, left + side + f64::from(TITLE_PADDING_AT_100)))
    }
}

/// The title as a label in the title bar the window buttons stand in, centred on the buttons,
/// as a task window's title bar shows its name: where a task window's name starts, after the
/// zoom button, or at `start` when the robot head stands there.
///
/// # Safety
/// AppKit calls on the main thread, on a live window.
unsafe fn add_name(
    window: &AnyObject,
    title: &str,
    start: Option<f64>,
) -> Result<Retained<AnyObject>, String> {
    let label: *mut AnyObject = msg_send![
        class(c"NSTextField")?,
        labelWithString: &*ns_string(title)
    ];
    if label.is_null() {
        return Err("AppKit could not make the name's label".into());
    }
    let font: *mut AnyObject = msg_send![
        class(c"NSFont")?,
        systemFontOfSize: 13.0f64,
        weight: 0.3f64
    ];
    if !font.is_null() {
        let _: () = msg_send![label, setFont: font];
    }
    // The tail of a name too long for the window gives way.
    let _: () = msg_send![label, setLineBreakMode: 4usize];
    let _: () = msg_send![window, layoutIfNeeded];
    let close: *mut AnyObject = msg_send![window, standardWindowButton: 0usize];
    let zoom: *mut AnyObject = msg_send![window, standardWindowButton: 2usize];
    if close.is_null() || zoom.is_null() {
        return Err("the window has no window buttons".into());
    }
    let bar: *mut AnyObject = msg_send![close, superview];
    if bar.is_null() {
        return Err("the window has no title bar to put it in".into());
    }
    let _: () = msg_send![bar, addSubview: label];
    let close_frame: CGRect = msg_send![close, frame];
    let zoom_frame: CGRect = msg_send![zoom, frame];
    let bounds: CGRect = msg_send![bar, bounds];
    let _: () = msg_send![label, sizeToFit];
    let natural: CGRect = msg_send![label, frame];
    let layout = super::title_bar::title_layout(
        bounds.size.width,
        close_frame.origin.y + close_frame.size.height / 2.0,
        // The layout starts the name a gap after this edge.
        start.map_or(zoom_frame.origin.x + zoom_frame.size.width, |start| {
            start - super::title_bar::NAME_GAP
        }),
        (natural.size.width, natural.size.height),
        false,
    );
    let (x, y, width) = layout.name;
    let _: () = msg_send![
        label,
        setFrame: CGRect {
            origin: CGPoint { x, y },
            size: CGSize { width, height: natural.size.height },
        }
    ];
    Retained::retain(label).ok_or_else(|| "the name's label went away".to_string())
}

/// Fades the window out over the app's window, which has just opened, and lets it go.
/// Nothing of it is left afterwards. Does nothing when it is not shown.
pub fn dismiss() {
    let Some(shown) = SHOWN.with(|cell| cell.borrow_mut().take()) else {
        return;
    };
    eprintln!(
        "dsa-app-window: {}",
        shown
            .stats
            .faded_line(shown.size, shown.dpi, shown.started.elapsed())
    );
    let window = shown.window;
    // SAFETY: AppKit calls on the main thread on a window, its view and a timer this held.
    unsafe {
        if !shown.timer.is_null() {
            let _: () = msg_send![shown.timer, invalidate];
        }
        // The app's window is there: the Dock shows the app's own icon again, the bundle's.
        if let Ok(apps) = class(c"NSApplication") {
            let app: *mut AnyObject = msg_send![apps, sharedApplication];
            if !app.is_null() {
                let _: () = msg_send![app, setApplicationIconImage: std::ptr::null::<AnyObject>()];
            }
        }
        // The window's visibility no longer matters to anything.
        if let Ok(centers) = class(c"NSNotificationCenter") {
            let center: *mut AnyObject = msg_send![centers, defaultCenter];
            if !center.is_null() {
                let _: () = msg_send![center, removeObserver: &*shown._view];
            }
        }
        let fade = boot_splash::CROSSFADE.as_secs_f64();
        if shown.reduce_motion {
            let _: () = msg_send![&*window, orderOut: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![&*window, close];
            return;
        }
        if let Ok(context) = class(c"NSAnimationContext") {
            let _: () = msg_send![context, beginGrouping];
            let current: *mut AnyObject = msg_send![context, currentContext];
            if !current.is_null() {
                let _: () = msg_send![current, setDuration: fade];
            }
            let animator: *mut AnyObject = msg_send![&*window, animator];
            if !animator.is_null() {
                let _: () = msg_send![animator, setAlphaValue: 0.0f64];
            }
            let _: () = msg_send![context, endGrouping];
        }
        // Closed once the fade is over; the run loop holds the window until then.
        let close: Sel = sel!(close);
        let _: () = msg_send![
            &*window,
            performSelector: close,
            withObject: std::ptr::null::<AnyObject>(),
            afterDelay: fade
        ];
    }
}

/// `NSEventTypeApplicationDefined`: an event a program posts to itself.
const APPLICATION_DEFINED: usize = 15;

/// The subtype of the event [`wake`] posts, so [`wait_for_event`] knows it for its own.
const WAKE_SUBTYPE: i16 = 0x4453;

/// Sleeps on the main thread until one event comes, and handles it: the user's input, AppKit's,
/// a frame timer firing (its run loop turns while this waits), or a [`wake`]. Returns after
/// each one, so the caller looks at what changed; nothing ends the wait on a schedule.
pub fn wait_for_event() {
    // SAFETY: AppKit calls on the main thread.
    unsafe {
        let Ok(app_class) = class(c"NSApplication") else {
            return;
        };
        let app: *mut AnyObject = msg_send![app_class, sharedApplication];
        let Ok(date_class) = class(c"NSDate") else {
            return;
        };
        let never: *mut AnyObject = msg_send![date_class, distantFuture];
        let mode = ns_string("kCFRunLoopDefaultMode");
        let event: *mut AnyObject = msg_send![
            app,
            nextEventMatchingMask: u64::MAX,
            untilDate: never,
            inMode: &*mode,
            dequeue: true
        ];
        if event.is_null() || is_wake(event) {
            return;
        }
        let _: () = msg_send![app, sendEvent: event];
    }
}

/// Whether `event` is the one [`wake`] posted.
///
/// # Safety
/// `event` is a live `NSEvent`, on the main thread.
unsafe fn is_wake(event: *mut AnyObject) -> bool {
    // SAFETY: as the caller promises.
    unsafe {
        // `type` is a keyword in Rust, so the selector is named rather than written.
        let kind: usize = event.send_message(Sel::register(c"type"), ());
        if kind != APPLICATION_DEFINED {
            return false;
        }
        let subtype: i16 = msg_send![event, subtype];
        subtype == WAKE_SUBTYPE
    }
}

/// Ends a [`wait_for_event`] on the main thread: posts it an event of its own. Called from
/// another thread, it goes through the main queue, which the waiting run loop serves.
pub fn wake() {
    crate::objc::on_main(|| {
        // SAFETY: AppKit calls on the main thread (`on_main`); the event is the application's
        // own and goes nowhere else.
        unsafe {
            let (Ok(app_class), Ok(events)) = (class(c"NSApplication"), class(c"NSEvent")) else {
                return;
            };
            let app: *mut AnyObject = msg_send![app_class, sharedApplication];
            let event: *mut AnyObject = msg_send![
                events,
                otherEventWithType: APPLICATION_DEFINED,
                location: CGPoint::default(),
                modifierFlags: 0usize,
                timestamp: 0.0f64,
                windowNumber: 0isize,
                context: std::ptr::null::<AnyObject>(),
                subtype: WAKE_SUBTYPE,
                data1: 0isize,
                data2: 0isize
            ];
            if !app.is_null() && !event.is_null() {
                let _: () = msg_send![app, postEvent: event, atStart: false];
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: Duration = Duration::from_millis(16);

    #[test]
    fn fr7_boot_animation_hidden_window_stops_its_frame_timer() {
        // Hidden while the timer runs: it stops, for the waiting window as for the preview.
        assert_eq!(timer_change(false, true, Some(EVERY)), TimerChange::Stop);
        // Hidden with no timer: nothing starts.
        assert_eq!(timer_change(false, false, Some(EVERY)), TimerChange::Keep);
        // Seen again: the timer starts at the animation's pace.
        assert_eq!(
            timer_change(true, false, Some(EVERY)),
            TimerChange::Start(EVERY)
        );
        // Seen with the timer running: nothing changes.
        assert_eq!(timer_change(true, true, Some(EVERY)), TimerChange::Keep);
        // Reduce motion: the first frame stands still and no timer ever starts.
        assert_eq!(timer_change(true, false, None), TimerChange::Keep);
    }
}
