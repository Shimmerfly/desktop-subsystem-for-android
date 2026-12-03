//! The window an app's window host shows while Android starts: the boot animation, drawn with
//! Core Graphics on the splash background of the user's appearance, until the app's own window
//! opens; then it fades out over it.
//!
//! What each frame shows, and when one is due, is `dsa_host_core::compositor::boot_animation`,
//! shared with every host; the fade and the window's size are
//! `dsa_host_core::compositor::boot_splash`. This only draws core's commands: a flipped view
//! (y downwards, as core's commands are) whose `drawRect:` draws the frame for now, and a
//! timer on the main run loop that asks for the next one while the window can be seen. With
//! "Reduce motion" on, the first frame stands still, no timer runs and the window goes at once.
//! The window's visible text is gone; its accessibility label still says Android is starting.
//!
//! The animation fills the whole window, as a task window's app runs under its title bar: the
//! title bar is transparent over full-size content, so the frames start at the window's top
//! edge and their centre is the window's centre, as core lays the waiting window out
//! (`boot_splash::SplashLayout`: the view is the whole window). The traffic lights
//! stay where AppKit puts them, and the app's name stands after them as on a task window's
//! title bar ([`super::title_bar::title_layout`]), in the text colour of the appearance the
//! animation's background calls for. Dragging the title bar moves the window, as AppKit does.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Instant;

use dsa_host_core::compositor::boot_animation::{self, BootAnimation, Frame, FrameStats};
use dsa_host_core::compositor::boot_splash;
use dsa_host_core::compositor::splash;
use objc2::encode::{Encoding, RefEncode};
use objc2::msg_send;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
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
    timer: *mut AnyObject,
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
            Ok(builder.register())
        })
        .clone()
}

unsafe extern "C-unwind" fn is_flipped(_this: &AnyObject, _: Sel) -> Bool {
    Bool::YES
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

/// Shows the window, titled `title`, on the main thread. It stays until [`dismiss`].
pub fn show(title: &str) {
    // SAFETY: AppKit calls on the main thread, on objects this keeps alive.
    if let Err(why) = unsafe { open(title) } {
        eprintln!("dsa-app-window: the starting window could not be shown: {why}");
    }
}

unsafe fn open(title: &str) -> Result<(), String> {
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
    let label = ns_string(dsa_host_core::ui_text::caption::starting_android(
        crate::ui_language::current(),
    ));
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
    let name = match add_name(&window, title) {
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
    let timer: *mut AnyObject = match interval {
        Some(every) => msg_send![
            class(c"NSTimer")?,
            scheduledTimerWithTimeInterval: every.as_secs_f64(),
            target: &*view,
            selector: sel!(bootAnimationTick:),
            userInfo: std::ptr::null::<AnyObject>(),
            repeats: true
        ],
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
            timer,
            animation,
            started: Instant::now(),
            dark,
            reduce_motion: reduce,
            stats: FrameStats::default(),
            size,
            dpi,
        })
    });

    let _: () = msg_send![&*window, center];
    let _: () = msg_send![&*window, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()];
    if !app.is_null() {
        let _: () = msg_send![app, activateIgnoringOtherApps: true];
    }
    Ok(())
}

/// The app's name as a label in the title bar the window buttons stand in, after the zoom
/// button and centred on the buttons, as a task window's title bar shows it.
///
/// # Safety
/// AppKit calls on the main thread, on a live window.
unsafe fn add_name(window: &AnyObject, title: &str) -> Result<Retained<AnyObject>, String> {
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
        zoom_frame.origin.x + zoom_frame.size.width,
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
    // SAFETY: AppKit calls on the main thread on a window and a timer this held.
    unsafe {
        if !shown.timer.is_null() {
            let _: () = msg_send![shown.timer, invalidate];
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

/// Runs the main thread's events for at most `seconds`, so the window stays responsive while
/// the launch waits for Android. The frame timer runs in it too.
pub fn pump(seconds: f64) {
    // SAFETY: AppKit calls on the main thread.
    unsafe {
        let Ok(app_class) = class(c"NSApplication") else {
            return;
        };
        let app: *mut AnyObject = msg_send![app_class, sharedApplication];
        let Ok(date_class) = class(c"NSDate") else {
            return;
        };
        let until: *mut AnyObject = msg_send![date_class, dateWithTimeIntervalSinceNow: seconds];
        let mode = ns_string("kCFRunLoopDefaultMode");
        loop {
            let event: *mut AnyObject = msg_send![
                app,
                nextEventMatchingMask: u64::MAX,
                untilDate: until,
                inMode: &*mode,
                dequeue: true
            ];
            if event.is_null() {
                break;
            }
            let _: () = msg_send![app, sendEvent: event];
        }
    }
}
