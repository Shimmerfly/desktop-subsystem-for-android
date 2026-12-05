//! DirectComposition in an app window host: how a task's frames appear in its window.
//!
//! An app window host makes no Direct3D device and no DXGI factory. Its process has one
//! DirectComposition device made without a rendering device (`DCompositionCreateDevice2` with
//! none), which can build visual trees and show surfaces another process draws, and nothing
//! else. The window manager, which has each task's frame texture on its own Direct3D device,
//! owns each window's swapchains (the frame's, the title bar's, the splash's and the
//! one-pixel fill's), each made for a DirectComposition surface handle it places in this
//! process (see `surfaces`). [`WindowPresenter`] shows each surface in the window's visual
//! tree (`CreateSurfaceFromHandle`), keeps the tree's transforms, and commits it; what is done
//! on the GPU it asks of the window manager over [`SurfaceLink`], and waits for the answer.
//! That saves each app process the driver memory of a device of its own.
//!
//! A frame is never scaled to its window: the window takes the size of the frame it shows
//! (`FrameFollow`). The one exception is a window that holds the size the desktop gave it
//! (maximised, snapped, full screen) while the guest keeps its task smaller: the frame is
//! shown in the window's middle, scaled to fit for a task that keeps its density
//! ([`WindowPresenter::set_held`]). No frame passes through the CPU.
//!
//! The frame swapchain's buffers have the texture's size, the largest a frame of the task can
//! be, and each frame sets only the swapchain's source size to the region it fills, so a window
//! resize never resizes the buffers. DirectComposition stretches the source region over the
//! whole of the buffers, so the visual scales from the buffers' size back to the frame's own
//! size (`frame_scale`).
//!
//! A frame of the window's size is presented at once. A frame of another size is copied into
//! the back buffer but not presented, and the window is told
//! ([`WindowPresenter::on_frame_ready`]). The window takes that size
//! ([`WindowPresenter::size_for`] in `WM_WINDOWPOSCHANGING`), and the frame is presented and the
//! visual committed in its `WM_SIZE` ([`WindowPresenter::view_resized`]), so the new window size
//! and the frame of that size reach the screen together.
//!
//! When the window manager's devices are made again (a GPU reset), every answer says so by a new
//! generation: the window draws its caption, fill and splash again, and the next frame comes in
//! a new swapchain whose surface replaces the old one. Until then the old surface keeps what it
//! last showed, so the window keeps its last frame. When this process's DirectComposition
//! device fails, the tree is made again and shows the same surfaces again from the handles the
//! window keeps.
//!
//! Each presenter measures how long its window waited for a frame of its new size
//! (`ResizeLatency`), and logs when its window presented its first frame and when that frame was
//! shown, and says both on the window (`window_marks`), where `dsa launch --wait-first-frame`
//! reads them. While the input trace is on, it logs `app.shown` for each present the frame
//! statistics show to be on the screen (see `PresentWatch`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dsa_host_core::compositor::caption::BandSample;
use dsa_host_core::compositor::caption_pieces::{
    drawn_detail, CaptionFollow, CaptionImage, CaptionPlacement, CAPTION_DRAWN_STAGE,
    CAPTION_STAGE, FILL_COLUMN, FILL_STRETCH,
};
use dsa_host_core::compositor::frame_buffers::{
    buffers_after_frame, frame_keeps_pace, frame_scale, swapchain_buffers,
    wanted_swapchain_buffers, HiddenBuffers, HiddenFrame, IDLE_SWAPCHAIN_DELAY,
};
use dsa_host_core::compositor::frame_follow::{Arrival, FrameFollow};
use dsa_host_core::compositor::grown_window::{
    in_place_fill, Area, InPlaceFrame, Reshape, ScreenRect,
};
use dsa_host_core::compositor::present_watch::{FrameStatistics, PresentWatch};
use dsa_host_core::compositor::resize_latency::ResizeLatency;
use dsa_host_core::compositor::splash;
use dsa_host_core::compositor::surface_calls::{
    assemble_read, band_from_answer, PendingCalls, SURFACE_OP_CAPTION, SURFACE_OP_FILL,
    SURFACE_OP_PRESENT_FRAME, SURFACE_OP_PRESENT_KEPT, SURFACE_OP_READ_FRAME,
    SURFACE_OP_RELEASE_ALL, SURFACE_OP_RELEASE_FRAME, SURFACE_OP_RELEASE_SPLASH, SURFACE_OP_SPLASH,
    SURFACE_OP_TICK,
};
use dsa_host_core::compositor::window_sizing::{
    placement_ratios, shown_frame_placement, to_task_length, uncovered_fill, window_size_of,
    FramePlacement, Scale,
};
use dsa_protocol::window_host::encode_body;
use dsa_protocol::window_host::types::{envelope::Body, SurfaceAnswer, SurfaceCall};
use dsa_transport::FrameSender;
use windows::core::IUnknown;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionClip, IDCompositionDesktopDevice, IDCompositionTarget,
    IDCompositionVisual, IDCompositionVisual2,
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_BORDER_MODE_HARD,
};
use windows_numerics::Matrix3x2;

pub use super::gpu::{Devices, Gpu, SharedTexture};
use super::log::{
    host_clock, input_trace, input_trace_on, note, qpc_frequency, trace_stage, trace_summary,
    CompositorLogger,
};
use super::surfaces::STALE_FRAME;
use super::window_marks;
use dsa_host_core::resize_trace::millis;

fn failed(what: &str, error: windows::core::Error) -> String {
    format!("{what}: {error}")
}

/// How long a call to the window manager waits for its answer.
const CALL_WAIT: Duration = Duration::from_secs(2);

/// How long reading a frame back waits for every part of it.
const READ_WAIT: Duration = Duration::from_secs(5);

/// The connection a window host asks the window manager's GPU over: it sends each
/// [`SurfaceCall`] and waits for its answer, which the thread that reads the connection hands
/// in ([`SurfaceLink::answered`]).
pub struct SurfaceLink {
    sender: Arc<Mutex<Box<dyn FrameSender>>>,
    calls: PendingCalls,
}

impl SurfaceLink {
    pub fn new(sender: Arc<Mutex<Box<dyn FrameSender>>>) -> Arc<SurfaceLink> {
        Arc::new(SurfaceLink {
            sender,
            calls: PendingCalls::new(),
        })
    }

    /// Sends `call` and returns its answers. An error when the connection is gone or the
    /// window manager did not answer in time.
    fn call(&self, mut call: SurfaceCall, wait: Duration) -> Result<Vec<SurfaceAnswer>, String> {
        let id = self.calls.begin().map_err(|e| e.to_string())?;
        call.call_id = id;
        let frame = encode_body(Body::SurfaceCall(call));
        let sent = self
            .sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(&frame);
        if let Err(why) = sent {
            self.calls.abandon(id);
            return Err(format!("could not ask the window manager: {why}"));
        }
        self.calls.wait(id, wait).map_err(|e| e.to_string())
    }

    /// An answer came from the window manager.
    pub fn answered(&self, answer: SurfaceAnswer) {
        self.calls.deliver(answer);
    }

    /// The connection ended: every call waiting on it ends, and none starts until
    /// [`SurfaceLink::reopen`].
    pub fn close(&self) {
        self.calls.close();
    }

    /// A new window manager replaced the one that ended: calls go to it, over the sender this
    /// link was made with, which now reaches it.
    pub fn reopen(&self) {
        self.calls.reopen();
    }

    /// Whether the window manager can be asked: false from the end of its connection until a
    /// new window manager has replaced it.
    pub fn is_up(&self) -> bool {
        !self.calls.is_closed()
    }
}

/// This process's DirectComposition device, made without a rendering device, and how many
/// times it was made. Every task window of the process shares it.
struct Composition {
    device: Option<IDCompositionDesktopDevice>,
    generation: u64,
}

// SAFETY: the DirectComposition device is used only under the lock below.
unsafe impl Send for Composition {}

fn composition() -> &'static Mutex<Composition> {
    static COMPOSITION: OnceLock<Mutex<Composition>> = OnceLock::new();
    COMPOSITION.get_or_init(|| {
        Mutex::new(Composition {
            device: None,
            generation: 0,
        })
    })
}

/// The device and its generation, made when there is none.
fn composition_device() -> Result<(IDCompositionDesktopDevice, u64), String> {
    let mut composition = composition().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(device) = &composition.device {
        return Ok((device.clone(), composition.generation));
    }
    // SAFETY: no rendering device; the device can show surfaces other processes draw.
    let device: IDCompositionDesktopDevice =
        unsafe { DCompositionCreateDevice2(None::<&IUnknown>) }
            .map_err(|e| failed("creating the DirectComposition device", e))?;
    composition.generation += 1;
    composition.device = Some(device.clone());
    Ok((device, composition.generation))
}

/// The device of `generation` failed: the next window to ask makes a new one.
fn composition_failed(generation: u64) {
    let mut composition = composition().lock().unwrap_or_else(|e| e.into_inner());
    if composition.generation == generation {
        composition.device = None;
    }
}

/// A surface handle the window manager placed in this process, closed when dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a handle placed in this process for this window, closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// A task window's DirectComposition target and its visuals: the frame's, the title bar's
/// fill, band and buttons above it (three visuals of one image, [`caption_pieces`]), the
/// splash's under it and the solid fill under all of them.
///
/// [`caption_pieces`]: dsa_host_core::compositor::caption_pieces
struct Tree {
    device: IDCompositionDesktopDevice,
    generation: u64,
    _target: IDCompositionTarget,
    visual: IDCompositionVisual2,
    /// The band's fill column of the title bar's image, stretched under the whole title bar,
    /// so the band's colour reaches the buttons while the band drawn for an older width or
    /// scale does not.
    caption_fill: IDCompositionVisual2,
    /// The title bar's band (fill, icon, name), cut before the buttons.
    caption: IDCompositionVisual2,
    /// The title bar's buttons, above the band, at the window's right edge.
    caption_buttons: IDCompositionVisual2,
    splash: IDCompositionVisual2,
    fill: IDCompositionVisual2,
}

/// Puts the visuals of a task window on the window `hwnd`.
fn compose_window(hwnd: isize) -> Result<Tree, String> {
    let (device, generation) = composition_device()?;
    // SAFETY: `hwnd` is a live window of this process; the rest are plain COM calls.
    let made = unsafe {
        (|| -> Result<Tree, String> {
            let target = device
                .CreateTargetForHwnd(HWND(hwnd as *mut c_void), true)
                .map_err(|e| failed("attaching DirectComposition to a task window", e))?;
            let visual = || {
                device
                    .CreateVisual()
                    .map_err(|e| failed("creating a task window's visual", e))
            };
            let root = visual()?;
            let frame = visual()?;
            // The caption buttons are drawn over the app, whose content runs under them.
            let caption = visual()?;
            root.AddVisual(&frame, false, None::<&IDCompositionVisual>)
                .map_err(|e| failed("adding a task window's frame visual", e))?;
            // Under the band, its fill column stretched past any width the window takes: one
            // column of the title bar's image, cut out by the clip (in the visual's own
            // coordinates, before its transform) and stretched by the transform, nearest and
            // with hard edges so it stays one solid colour. It is placed once, here.
            let caption_fill = visual()?;
            root.AddVisual(&caption_fill, true, &frame)
                .map_err(|e| failed("adding a task window's caption fill visual", e))?;
            let _ = caption_fill.SetBitmapInterpolationMode(
                DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            );
            let _ = caption_fill.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD);
            let _ = caption_fill.SetClip2(&D2D_RECT_F {
                left: FILL_COLUMN as f32,
                top: 0.0,
                right: (FILL_COLUMN + 1) as f32,
                bottom: 1.0e6,
            });
            let _ = caption_fill.SetTransform2(&Matrix3x2 {
                M11: FILL_STRETCH,
                M12: 0.0,
                M21: 0.0,
                M22: 1.0,
                M31: -(FILL_COLUMN as f32) * FILL_STRETCH,
                M32: 0.0,
            });
            root.AddVisual(&caption, true, &caption_fill)
                .map_err(|e| failed("adding a task window's caption visual", e))?;
            // The buttons are a visual of their own over the band, so a new width moves them in
            // the commit that shows the content at that width.
            let caption_buttons = visual()?;
            root.AddVisual(&caption_buttons, true, &caption)
                .map_err(|e| failed("adding a task window's caption buttons visual", e))?;
            // Until the first frame the window shows a splash under where the frame goes.
            let splash = visual()?;
            root.AddVisual(&splash, false, &frame)
                .map_err(|e| failed("adding a task window's splash visual", e))?;
            // Under everything, a solid fill in the app's colour: what shows wherever the
            // frame does not cover the window, so the desktop never shows through it.
            let fill = visual()?;
            root.AddVisual(&fill, false, &splash)
                .map_err(|e| failed("adding a task window's fill visual", e))?;
            // One pixel stretched to the window: nearest, with hard edges, so it stays solid.
            let _ = fill.SetBitmapInterpolationMode(
                DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            );
            let _ = fill.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD);
            target
                .SetRoot(&root)
                .map_err(|e| failed("setting a task window's visual", e))?;
            device
                .Commit()
                .map_err(|e| failed("committing a task window's visual", e))?;
            Ok(Tree {
                device: device.clone(),
                generation,
                _target: target,
                visual: frame,
                caption_fill,
                caption,
                caption_buttons,
                splash,
                fill,
            })
        })()
    };
    if made.is_err() {
        composition_failed(generation);
    }
    made
}

/// The surface the handle `handle` names, on `device`.
///
/// # Safety
///
/// `handle` is a live surface handle of this process.
unsafe fn surface_of(
    device: &IDCompositionDesktopDevice,
    handle: &Handle,
) -> Result<IUnknown, String> {
    device
        .CreateSurfaceFromHandle(handle.0)
        .map_err(|e| failed("opening a task window's surface", e))
}

/// What a visual is committed for: the buffers' size, the frame's, where the window shows the
/// frame, the window's size, the fill's colour and the part of the window the frame is cut to.
type Committed = (
    (u32, u32),
    (u32, u32),
    FramePlacement,
    (u32, u32),
    Option<u32>,
    Option<Area>,
);

/// The newest frame: the window manager's texture it came in and the region it fills.
type Newest = (u64, (u32, u32));

/// Places the title bar's visuals as `placement` says, shown or (`hidden`) moved far above
/// the window. Plain property changes: the next commit shows them, together with whatever
/// else it carries. The fill column's visual keeps the place it was given when it was made.
///
/// # Safety
///
/// Plain COM calls on the tree's visuals, under the state's lock.
unsafe fn place_caption_visuals(tree: &Tree, placement: CaptionPlacement, hidden: bool) {
    let top = if hidden { -1.0e6 } else { 0.0 };
    let _ = tree.caption_fill.SetOffsetY2(top);
    for (visual, offset, clip) in [
        (&tree.caption, placement.band_offset, placement.band_clip),
        (
            &tree.caption_buttons,
            placement.buttons_offset,
            placement.buttons_clip,
        ),
    ] {
        let _ = visual.SetOffsetX2(offset as f32);
        let _ = visual.SetOffsetY2(top);
        let rect = D2D_RECT_F {
            left: clip.0 as f32,
            top: 0.0,
            right: clip.1 as f32,
            bottom: 1.0e6,
        };
        let _ = visual.SetClip2(&rect);
    }
}

struct State {
    tree: Option<Tree>,
    /// The surfaces the window shows, as the window manager placed them in this process.
    frame_surface: Option<Handle>,
    caption_surface: Option<Handle>,
    splash_surface: Option<Handle>,
    fill_surface: Option<Handle>,
    /// The generation of the window manager's devices the answers last named; 0 before any.
    wm_generation: u64,
    /// The title bar last drawn, drawn again after a GPU reset.
    caption_image: Option<CaptionImage>,
    /// Where its visuals are, and for which width and middle button ([`CaptionFollow`]).
    caption_follow: CaptionFollow,
    caption_hidden: bool,
    /// Whether the window filled its monitor when its title bar was last drawn: its middle
    /// button then restores it, as it does while the window is maximized.
    caption_full_screen: bool,
    /// Whether the splash's surface is shown, at which client size.
    splash_shown: Option<(u32, u32)>,
    splash_image: Option<SplashImage>,
    splash_background: Option<u32>,
    fill_colour: Option<u32>,
    /// The size of the frame swapchain's buffers: the texture's, not a frame's.
    buffers: Option<(u32, u32)>,
    buffer_count: u32,
    wanted_buffers: u32,
    last_frame_at: Option<Instant>,
    /// When a frame last kept pace with the display (`frame_keeps_pace`): the third swapchain
    /// buffer goes once this is long enough ago.
    paced_at: Option<Instant>,
    /// The size of the last frame shown: the swapchain's source size.
    frame: (u32, u32),
    asked: (u32, u32),
    committed: Option<Committed>,
    scale: Scale,
    kept_region: Option<(u32, u32)>,
    follow: FrameFollow,
    closed: bool,
    latency: ResizeLatency,
    presents: PresentWatch,
    no_statistics: bool,
    first_frame: Option<u32>,
    first_shown: bool,
    hidden: HiddenBuffers,
    newest: Option<Newest>,
    /// A new window manager replaced the one this window's surfaces came from: the caption and
    /// the splash are drawn again at the next tick, on the new window manager's device.
    redraw_due: bool,
    /// The height of the title bar's band over the frame while it is shown; 0 otherwise.
    band: u32,
    band_sample: BandSample,
    /// Whether frames came since the last tick, and whether the window manager still has a
    /// read of the band waiting: either makes the next tick ask.
    frames_since_tick: bool,
    band_pending: bool,
    /// When the band and the statistics were last read: the next read waits [`READ_EVERY`]
    /// after it.
    last_read: Option<Instant>,
    /// When the window's thread runs [`WindowPresenter::tick`] next for this window, as it
    /// last said; something due sooner rings it ([`WindowPresenter::on_tick_due`]).
    tick_coming: Option<Instant>,
    /// Whether a buffer of a still swapchain was due to go back but could not (the window
    /// was minimized or held a frame for a new size): the change that ends that rings a tick.
    idle_blocked: bool,
    capture_wanted: bool,
    captured: Option<Result<CapturedFrame, String>>,
    /// Where the frame on the screen is in the window, as last committed.
    placed: Option<FramePlacement>,
    /// While a window that grew shows its last frame in place, or one that shrank shows it
    /// cropped: since when, whether that has been logged, and which of the two.
    in_place_since: Option<(Instant, bool, Reshape)>,
    /// When the window last began to hold the size the desktop gives it, for the log line that
    /// says how its frame of a new size came before the window took that size.
    held_since: Option<Instant>,
    /// The part of the window the frame's visual was last cut to, while a shrunk window shows
    /// its last frame cropped.
    frame_clip: Option<Area>,
    /// The colour the window's title bar shows for the app, when it shows one.
    title_bar_colour: Option<u32>,
}

/// A frame read back for a screenshot: `width` by `height` pixels as RGBA rows, top row
/// first, and the height of the title bar's band over the frame's top while the window shows
/// one (0 in a window that fills its monitor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub band: u32,
}

/// How long a screenshot of a window whose app is drawing waits for the app's next frame.
const CAPTURE_WAIT: Duration = Duration::from_millis(100);

/// A window whose last frame came longer ago than this has an app that is not drawing, so its
/// newest frame is whole in its texture and is read from there at once.
const CAPTURE_STILL_FOR: Duration = Duration::from_millis(50);

/// What a window's splash is drawn from: its background as `0xAARRGGBB`, the app's icon as
/// rows of premultiplied BGRA pixels and their size, and the monitor's dots per inch.
pub struct SplashImage {
    pub background: u32,
    pub icon: Option<(Vec<u8>, (u32, u32))>,
    pub dpi: u32,
}

/// A press a window has to watch: the point in guest pixels and when it came on the host clock.
type Press = ((f32, f32), Duration);

fn frame_in_window(state: &State, region: (u32, u32)) -> (u32, u32) {
    window_size_of(region, state.scale, &[state.follow.view(), state.asked])
}

fn presses() -> &'static Mutex<HashMap<i32, Press>> {
    static PRESSES: OnceLock<Mutex<HashMap<i32, Press>>> = OnceLock::new();
    PRESSES.get_or_init(Mutex::default)
}

/// A traced press came at `point`, in guest pixels, in the window of task `task_id`: the
/// window manager compares its next frames with what was on the screen until one visibly
/// changes the area around the point.
pub fn pressed(task_id: i32, point: (f32, f32)) {
    presses()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(task_id, (point, host_clock()));
}

/// How many resizes go between two summaries of their waits in the log.
const SUMMARY_EVERY: usize = 20;

/// The longest a frame waits for the window to take the size of the frame kept before it.
const CLAIM_WAIT: Duration = Duration::from_millis(100);

/// Tells a window that a frame of another size is kept for it to take.
pub type FrameReady = Box<dyn Fn() + Send + Sync>;

/// Tells a window what the app's frame shows under its title bar.
pub type BandColour = Box<dyn Fn(BandSample) + Send + Sync>;

/// Tells the window's thread that something of the window is due sooner than the tick it
/// has coming: it runs [`WindowPresenter::tick`] then.
pub type TickDue = Box<dyn Fn() + Send + Sync>;

/// The least time between two reads of the band and the frame statistics while frames come:
/// the window manager samples the band from the newest frame, and a read for every frame
/// would cost a round trip each.
const READ_EVERY: Duration = Duration::from_millis(200);

/// What showing one frame changed.
struct Shown {
    new_size: bool,
    resize_buffers: Option<Duration>,
}

/// Shows one task's frames in its window.
pub struct WindowPresenter {
    task_id: i32,
    hwnd: isize,
    link: Arc<SurfaceLink>,
    state: Mutex<State>,
    claim_released: Condvar,
    frame_ready: Mutex<Option<FrameReady>>,
    band_colour: Mutex<Option<BandColour>>,
    tick_due: Mutex<Option<TickDue>>,
    /// The newest client size the guest was asked for while the window holds its size, not yet
    /// taken into the state ([`WindowPresenter::held_size_asked`]). Apart from the state's lock,
    /// which the frame thread holds across a window manager round trip, so the window's own
    /// thread never waits on it to record an ask.
    held_asked: Mutex<Option<(u32, u32)>>,
    capture_done: Condvar,
    logger: Option<Arc<CompositorLogger>>,
    see_through: bool,
}

// SAFETY: every COM object in the state is used under the state's lock.
unsafe impl Send for WindowPresenter {}
unsafe impl Sync for WindowPresenter {}

impl WindowPresenter {
    /// Puts a visual on the window `hwnd` of task `task_id`, whose client area is `view`
    /// pixels. Called on the thread that owns the window.
    pub fn new(
        task_id: i32,
        link: Arc<SurfaceLink>,
        hwnd: isize,
        view: (u32, u32),
        logger: Option<Arc<CompositorLogger>>,
    ) -> Result<Arc<Self>, String> {
        WindowPresenter::with_transparency(task_id, link, hwnd, view, logger, false)
    }

    /// As [`WindowPresenter::new`], for the window of an app overlay window: the frames keep
    /// their own transparency (premultiplied alpha).
    pub fn new_see_through(
        task_id: i32,
        link: Arc<SurfaceLink>,
        hwnd: isize,
        view: (u32, u32),
        logger: Option<Arc<CompositorLogger>>,
    ) -> Result<Arc<Self>, String> {
        WindowPresenter::with_transparency(task_id, link, hwnd, view, logger, true)
    }

    fn with_transparency(
        task_id: i32,
        link: Arc<SurfaceLink>,
        hwnd: isize,
        view: (u32, u32),
        logger: Option<Arc<CompositorLogger>>,
        see_through: bool,
    ) -> Result<Arc<Self>, String> {
        let tree = compose_window(hwnd)?;
        Ok(Arc::new(WindowPresenter {
            task_id,
            hwnd,
            link,
            state: Mutex::new(State {
                tree: Some(tree),
                frame_surface: None,
                caption_surface: None,
                splash_surface: None,
                fill_surface: None,
                wm_generation: 0,
                caption_image: None,
                caption_follow: CaptionFollow::new(),
                caption_hidden: false,
                caption_full_screen: false,
                splash_shown: None,
                splash_image: None,
                splash_background: None,
                fill_colour: None,
                buffers: None,
                buffer_count: 0,
                wanted_buffers: swapchain_buffers(),
                last_frame_at: None,
                paced_at: None,
                frame: (0, 0),
                asked: view,
                committed: None,
                scale: (1, 1),
                kept_region: None,
                follow: FrameFollow::new(view),
                closed: false,
                latency: ResizeLatency::new(),
                presents: PresentWatch::new(),
                no_statistics: false,
                first_frame: None,
                first_shown: false,
                hidden: HiddenBuffers::new(),
                newest: None,
                redraw_due: false,
                band: 0,
                band_sample: BandSample::default(),
                frames_since_tick: false,
                band_pending: false,
                last_read: None,
                tick_coming: None,
                idle_blocked: false,
                capture_wanted: false,
                captured: None,
                placed: None,
                in_place_since: None,
                held_since: None,
                frame_clip: None,
                title_bar_colour: None,
            }),
            claim_released: Condvar::new(),
            frame_ready: Mutex::new(None),
            band_colour: Mutex::new(None),
            tick_due: Mutex::new(None),
            held_asked: Mutex::new(None),
            capture_done: Condvar::new(),
            logger,
            see_through,
        }))
    }

    /// The guest is asked for the client size `size` of the window, which holds the size the
    /// desktop gives it (a maximise, a snap, a restore while snapped) and takes `size` when
    /// the desktop applies it. Called before the ask goes out, so a frame that answers it is
    /// taken in after it: a frame of another size than the one on the screen now, shown
    /// before the window takes `size`, is the answer whatever order the two come in
    /// ([`FrameFollow::held_size_asked`]). Waits for no lock the frame thread holds long.
    pub fn held_size_asked(&self, size: (u32, u32)) {
        *self.held_asked.lock().unwrap_or_else(|e| e.into_inner()) = Some(size);
    }

    /// Takes the ask [`held_size_asked`](Self::held_size_asked) recorded into the window's
    /// frames, before a frame or a new size is.
    fn take_held_ask(&self, state: &mut State) {
        let asked = self
            .held_asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(size) = asked {
            state.follow.held_size_asked(size);
        }
    }

    pub fn on_frame_ready(&self, ready: FrameReady) {
        *self.frame_ready.lock().unwrap_or_else(|e| e.into_inner()) = Some(ready);
    }

    pub fn on_band_colour(&self, told: BandColour) {
        *self.band_colour.lock().unwrap_or_else(|e| e.into_inner()) = Some(told);
    }

    /// `due` is rung when something of the window comes due sooner than the tick its thread
    /// has coming for it; the thread then runs [`tick`](Self::tick), which says when it is
    /// due next. Nothing else runs it.
    pub fn on_tick_due(&self, due: TickDue) {
        *self.tick_due.lock().unwrap_or_else(|e| e.into_inner()) = Some(due);
    }

    /// Something of the window is due at `at`: the window's thread is rung unless a tick it
    /// has coming comes by then. So frames that come faster than [`READ_EVERY`] ring it once
    /// for each read, not once for each frame.
    fn want_tick(&self, state: &mut State, at: Instant) {
        if state.closed || state.tick_coming.is_some_and(|coming| coming <= at) {
            return;
        }
        state.tick_coming = Some(at);
        if let Some(due) = self
            .tick_due
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            due();
        }
    }

    /// When the band and the statistics may be read next: at once, or [`READ_EVERY`] after
    /// the last read.
    fn read_at(state: &State, now: Instant) -> Instant {
        state.last_read.map_or(now, |at| (at + READ_EVERY).max(now))
    }

    /// What kept a still swapchain's buffer from going back may have ended: the window's
    /// thread looks again now.
    fn unblocked(&self, state: &mut State) {
        if state.idle_blocked && !state.hidden.hidden() && state.follow.kept().is_none() {
            state.idle_blocked = false;
            self.want_tick(state, Instant::now());
        }
    }

    fn tell_band(&self, sample: Option<BandSample>) {
        let Some(sample) = sample else {
            return;
        };
        if let Some(told) = self
            .band_colour
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            told(sample);
        }
    }

    fn tell_frame_ready(&self) {
        if let Some(ready) = self
            .frame_ready
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            ready();
        }
    }

    /// Asks the window manager for `call` on this window, and takes in what every answer says
    /// besides its result: a new generation of the window manager's devices, new surfaces, the
    /// band, the statistics. Returns the answers, or why there are none.
    fn ask(
        &self,
        state: &mut State,
        mut call: SurfaceCall,
        wait: Duration,
    ) -> Result<Vec<SurfaceAnswer>, String> {
        call.task_id = self.task_id;
        call.see_through = self.see_through;
        let answers = self.link.call(call, wait)?;
        let Some(first) = answers.first().cloned() else {
            return Err("the window manager gave no answer".into());
        };
        if state.wm_generation != 0 && first.generation != state.wm_generation {
            self.wm_devices_replaced(state);
        }
        state.wm_generation = first.generation;
        // SAFETY: plain COM calls on this window's tree; the handles were placed in this
        // process for it.
        unsafe { self.take_surfaces(state, &first) };
        if first.buffer_width != 0 && first.buffer_height != 0 {
            state.buffers = Some((first.buffer_width, first.buffer_height));
        }
        state.band_pending = first.band_pending;
        if state.band_pending {
            let at = Self::read_at(state, Instant::now());
            self.want_tick(state, at);
        }
        if let Some(sample) = band_from_answer(&first) {
            state.band_sample = sample;
        }
        self.take_statistics(state, &first);
        if !first.error.is_empty() {
            return Err(first.error);
        }
        Ok(answers)
    }

    /// The window manager's devices were made again: everything it drew for this window is
    /// gone. The surfaces shown keep their last content until new ones replace them; the
    /// caption, the fill and the splash are drawn again, and the frame with the next one.
    fn wm_devices_replaced(&self, state: &mut State) {
        note(
            self.logger.as_deref(),
            &format!(
                "task {}: the window manager made new Direct3D devices; the window draws again \
                 and shows the app's next frame",
                self.task_id
            ),
        );
        state.buffers = None;
        state.buffer_count = 0;
        state.committed = None;
        state.frame = (0, 0);
        state.fill_colour = None;
        state.newest = None;
        state.kept_region = None;
        state.follow.release();
        state.presents.forget();
        if !state.first_shown && state.first_frame.is_some() {
            state.first_frame = Some(0);
        }
        self.claim_released.notify_all();
        // Drawn again after this answer is taken in, so their new surfaces come with them.
        state.splash_shown = None;
    }

    /// A new window manager replaced the one that ended (a crash or a restart). What the old
    /// one drew for this window is gone from it, but the visuals keep showing the surfaces they
    /// had, so the window keeps its last frame. Nothing is asked of the window manager here: this
    /// runs on the thread that reads its answers. The next frame brings new surfaces, and the
    /// caption and the splash are drawn again at the next tick.
    pub fn window_manager_replaced(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return;
        }
        self.wm_devices_replaced(&mut state);
        // The new window manager's generation is taken as it is, not as a second replacement.
        state.wm_generation = 0;
        state.redraw_due = true;
        self.want_tick(&mut state, Instant::now());
    }

    /// Shows the surfaces an answer placed in this process, in place of the ones before.
    unsafe fn take_surfaces(&self, state: &mut State, answer: &SurfaceAnswer) {
        let Some(tree) = &state.tree else {
            for value in [
                answer.frame_surface,
                answer.caption_surface,
                answer.splash_surface,
                answer.fill_surface,
            ] {
                if value != 0 {
                    drop(Handle(HANDLE(value as usize as *mut c_void)));
                }
            }
            return;
        };
        // The title bar's image is the content of its three visuals: the fill column, the band
        // and the buttons.
        type Slot<'a> = (u64, Vec<&'a IDCompositionVisual2>, &'a mut Option<Handle>);
        let slots: [Slot; 4] = [
            (
                answer.frame_surface,
                vec![&tree.visual],
                &mut state.frame_surface,
            ),
            (
                answer.caption_surface,
                vec![&tree.caption_fill, &tree.caption, &tree.caption_buttons],
                &mut state.caption_surface,
            ),
            (
                answer.splash_surface,
                vec![&tree.splash],
                &mut state.splash_surface,
            ),
            (
                answer.fill_surface,
                vec![&tree.fill],
                &mut state.fill_surface,
            ),
        ];
        for (value, visuals, slot) in slots {
            if value == 0 {
                continue;
            }
            let handle = Handle(HANDLE(value as usize as *mut c_void));
            match surface_of(&tree.device, &handle) {
                Ok(surface) => {
                    for visual in visuals {
                        let _ = visual.SetContent(&surface);
                    }
                }
                Err(why) => note(self.logger.as_deref(), &why),
            }
            *slot = Some(handle);
        }
        // The content is new: the next commit shows it.
        state.committed = None;
    }

    /// Takes in the frame statistics and the present count an answer carries.
    fn take_statistics(&self, state: &mut State, answer: &SurfaceAnswer) {
        if answer.no_statistics && !state.no_statistics {
            state.no_statistics = true;
            state.presents.forget();
            note(
                self.logger.as_deref(),
                &format!(
                    "task {}: this window's swapchain gives no frame statistics, so the input \
                     trace has no app.shown lines for it",
                    self.task_id
                ),
            );
        }
        if answer.presented && answer.has_present_count && !state.no_statistics {
            state.presents.presented(answer.present_count);
        }
        if !answer.has_statistics || state.no_statistics {
            return;
        }
        let tracing = input_trace_on();
        let shown = state.presents.statistics(
            FrameStatistics {
                present_count: answer.statistics_present_count,
                sync_qpc: answer.statistics_sync_qpc,
            },
            qpc_frequency(),
        );
        for present in shown {
            let shows_first = state
                .first_frame
                .is_some_and(|first| present.present >= first);
            if shows_first && !state.first_shown {
                state.first_shown = true;
                self.first_frame_shown(present.present, present.vblank, present.exact);
            }
            if tracing {
                input_trace(
                    "app.shown",
                    self.task_id,
                    &format!(
                        "present={} vblank={:.3} exact={}",
                        present.present,
                        present.vblank.as_secs_f64() * 1000.0,
                        present.exact
                    ),
                );
            }
        }
        if !tracing && state.first_shown {
            state.presents.forget();
        }
    }

    /// Whether the statistics are wanted: while the input trace is on, and until the first
    /// frame is known to be on the screen.
    fn watching(state: &State) -> bool {
        (input_trace_on() || !state.first_shown) && !state.no_statistics
    }

    /// Draws again, after the window manager's devices were made again, what this window
    /// drew: the caption buttons and the splash. The fill follows at the next commit.
    fn redraw(&self, state: &mut State) {
        if let Some(image) = state.caption_image.clone() {
            // At the width the buttons are placed for now, which a resize may have moved past
            // the width the band was drawn for.
            let width = state
                .caption_follow
                .placed()
                .map_or(image.pieces.band, |placed| placed.width);
            let restores = self.caption_restores(state);
            if let Err(why) = self.draw_caption(state, &image, width, restores) {
                note(self.logger.as_deref(), &why);
            }
        }
        if state.first_frame.is_none() && state.splash_image.is_some() {
            let view = state.asked;
            if let Err(why) = self.draw_splash(state, view) {
                note(self.logger.as_deref(), &why);
            }
        }
    }

    /// Commits the tree. A failure makes the process's DirectComposition device again and the
    /// tree on it, showing the same surfaces.
    fn commit(&self, state: &mut State) -> bool {
        let Some(tree) = &state.tree else {
            self.recompose(state);
            return false;
        };
        // SAFETY: a plain COM call on the device.
        match unsafe { tree.device.Commit() } {
            Ok(()) => true,
            Err(error) => {
                note(
                    self.logger.as_deref(),
                    &failed(
                        &format!("task {}: committing the window's visual", self.task_id),
                        error,
                    ),
                );
                composition_failed(tree.generation);
                self.recompose(state);
                false
            }
        }
    }

    /// Makes the window's tree again on the current DirectComposition device and shows the
    /// surfaces it showed.
    fn recompose(&self, state: &mut State) {
        state.tree = None;
        match compose_window(self.hwnd) {
            Ok(tree) => {
                // SAFETY: plain COM calls; the handles are this window's.
                unsafe {
                    let slots = [
                        (&state.frame_surface, &tree.visual),
                        (&state.caption_surface, &tree.caption_fill),
                        (&state.caption_surface, &tree.caption),
                        (&state.caption_surface, &tree.caption_buttons),
                        (&state.splash_surface, &tree.splash),
                        (&state.fill_surface, &tree.fill),
                    ];
                    for (handle, visual) in slots {
                        if let Some(handle) = handle {
                            if let Ok(surface) = surface_of(&tree.device, handle) {
                                let _ = visual.SetContent(&surface);
                            }
                        }
                    }
                    if let Some(placement) = state.caption_follow.placed() {
                        place_caption_visuals(&tree, placement, state.caption_hidden);
                    } else if state.caption_hidden {
                        let _ = tree.caption_fill.SetOffsetY2(-1.0e6);
                        let _ = tree.caption.SetOffsetY2(-1.0e6);
                        let _ = tree.caption_buttons.SetOffsetY2(-1.0e6);
                    }
                    let _ = tree.device.Commit();
                }
                state.tree = Some(tree);
                state.committed = None;
                note(
                    self.logger.as_deref(),
                    &format!(
                        "task {}: the window's visuals were made again on a new \
                         DirectComposition device",
                        self.task_id
                    ),
                );
            }
            Err(why) => note(
                self.logger.as_deref(),
                &format!(
                    "task {}: the window's visuals cannot be made again yet: {why}",
                    self.task_id
                ),
            ),
        }
    }

    pub fn kept_size(&self) -> Option<(u32, u32)> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.follow.kept()
    }

    pub fn size_for(&self, proposed: (u32, u32)) -> Option<(u32, u32)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return None;
        }
        let taken = state.follow.size_for(proposed);
        if taken.is_some_and(|taken| taken != proposed) && proposed != state.asked {
            state.asked = proposed;
            self.size_asked(&mut state, proposed);
        }
        taken
    }

    pub fn scale_changed(&self, proposed: (u32, u32)) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return;
        }
        state.follow.scale_changed(proposed);
        if proposed != state.asked {
            state.asked = proposed;
            self.size_asked(&mut state, proposed);
        }
        drop(state);
        self.claim_released.notify_all();
    }

    pub fn set_scale(&self, scale: Scale) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.scale == scale {
            return;
        }
        state.scale = scale;
        let Some((texture, region)) = state.newest else {
            return;
        };
        if state.hidden.frame() == HiddenFrame::Hold {
            return;
        }
        // The same frame measured at the new scale: shown if it fits the window, never a size
        // for the window to take.
        self.take_held_ask(&mut state);
        let shown = frame_in_window(&state, region);
        match state.follow.rescaled(shown) {
            Arrival::Show => {}
            Arrival::Stale => {
                let view = state.follow.view();
                trace_stage(
                    self.logger.as_deref(),
                    self.task_id,
                    "app.frame_stale",
                    region,
                    &format!(
                        "view={}x{} why=the scale changed under a frame drawn before it: not \
                         followed",
                        view.0, view.1
                    ),
                );
                self.commit_visual(&mut state);
                return;
            }
            Arrival::Keep | Arrival::Wait => {
                self.commit_visual(&mut state);
                return;
            }
        }
        if let Err(why) = self.present_locked(&mut state, texture, region, false, false) {
            note(self.logger.as_deref(), &why);
        }
    }

    pub fn view_resized(&self, view: (u32, u32)) {
        self.view_moved(None, view, None);
    }

    /// The window's client area is now `view` pixels at `now` on the screen, and was at `before`
    /// (`None`: not known, as for a window taking a new monitor scale). A window that holds its
    /// size and has grown shows its last frame at its top left, unstretched, until its frame of
    /// the new size comes, with the rest of the window filled, as core places it
    /// ([`FrameFollow::grew`]).
    pub fn view_resized_on_screen(&self, before: Option<ScreenRect>, now: ScreenRect) {
        self.view_moved(before, now.size, Some(now));
    }

    fn view_moved(&self, before: Option<ScreenRect>, view: (u32, u32), now: Option<ScreenRect>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return;
        }
        if state.first_frame.is_none() && state.splash_image.is_some() {
            if let Err(why) = self.draw_splash(&mut state, view) {
                note(self.logger.as_deref(), &why);
            }
        }
        // The app's frame of the new size can come before the window takes that size (a
        // maximise whose animation holds the window's own resize back): it is shown as it is,
        // and the window waits for nothing.
        self.take_held_ask(&mut state);
        if state.follow.answered_before_view(view) {
            let shown = state.follow.shown().unwrap_or_default();
            let held_for = state
                .held_since
                .map_or_else(|| "unknown".to_string(), |since| millis(since.elapsed()));
            note(
                self.logger.as_deref(),
                &format!(
                    "task {}: window {}x{} took its size with the app's frame of it already \
                     shown: frame={}x{}, held_for={} ms",
                    self.task_id, view.0, view.1, shown.0, shown.1, held_for
                ),
            );
        }
        let took_frame = state.follow.view_taken(view);
        // An in-place frame the new size replaced ends here, before a new one starts.
        self.note_in_place_end(&mut state);
        if let (Some(before), Some(now), Some(placed)) = (before, now, state.placed) {
            // A window that grew keeps its last frame where it was on the screen; one that
            // became smaller shows it unscaled from its top left, cropped to the window.
            let (frame, scale) = (state.frame, state.scale);
            let reshaped = state
                .follow
                .grew(before, now, placed)
                .or_else(|| state.follow.shrank(before, now, frame, scale));
            if let Some(reshaped) = reshaped {
                state.in_place_since = Some((Instant::now(), false, reshaped.change));
            }
        }
        if took_frame {
            let started = Instant::now();
            let region = state.kept_region.take().unwrap_or(view);
            match self.present_back_buffer(&mut state, region) {
                Ok(new_size) => self.frame_shown(&mut state, view, new_size, None, started),
                Err(why) => note(self.logger.as_deref(), &why),
            }
        }
        // The title bar's buttons move to the new right edge in the commit below, which shows
        // the content at the new width, with the middle button the window's new state calls
        // for (Restore once it is maximized): property changes on their visual, with nothing
        // drawn, no window manager call and no wait. The band is drawn again for its new width
        // after this returns, as before; until then its fill column carries its colour to the
        // buttons.
        let restores = self.caption_restores(&state);
        let caption_moved = state.caption_follow.resized(view.0, restores);
        if let (Some(placement), Some(tree)) = (caption_moved, &state.tree) {
            // SAFETY: plain COM calls on this window's visuals, under the state's lock.
            unsafe {
                place_caption_visuals(tree, placement, state.caption_hidden);
            }
        }
        let committed = self.commit_visual(&mut state);
        if let Some(placement) = caption_moved {
            let detail = state
                .caption_follow
                .moved(placement, committed, Instant::now());
            trace_stage(
                self.logger.as_deref(),
                self.task_id,
                CAPTION_STAGE,
                view,
                &detail,
            );
        }
        // Not while the window moves onto a monitor of another scale: this runs inside the
        // desktop's SetWindowPos of the suggested rectangle, which the wait held up.
        let wait = committed && state.follow.waits_for_commit();
        let device = state.tree.as_ref().map(|tree| tree.device.clone());
        // A frame kept for the new size may have been taken.
        self.unblocked(&mut state);
        drop(state);
        self.claim_released.notify_all();
        if wait {
            if let Some(device) = device {
                // SAFETY: a plain COM call on the device.
                unsafe {
                    let _ = device.WaitForCommitCompletion();
                }
            }
        }
        if took_frame {
            // Waiting until the desktop has composed the new size and its frame keeps the next
            // step of a drag from queueing a newer size before this one is on the screen.
            // SAFETY: a plain call with no arguments.
            unsafe {
                let _ = windows_sys::Win32::Graphics::Dwm::DwmFlush();
            }
        }
    }

    /// The largest client area the guest can draw for the task at the window's scale
    /// (`None`: not known), so a held window larger than it fills the strips it leaves.
    pub fn set_limit(&self, limit: Option<(u32, u32)>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.follow.limit() == limit {
            return;
        }
        state.follow.set_limit(limit);
        // Committed again with the next frame or tick, with or without the fill.
        state.committed = None;
    }

    pub fn set_held(&self, held: bool) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.follow.held() == held {
            return;
        }
        // An ask from before the window began or stopped holding its size answers nothing now.
        self.held_asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        state.follow.set_held(held);
        state.held_since = held.then(Instant::now);
        self.unblocked(&mut state);
        if let Some(region) = state.kept_region.take().filter(|_| held) {
            let started = Instant::now();
            match self.present_back_buffer(&mut state, region) {
                Ok(new_size) => {
                    let in_window = frame_in_window(&state, region);
                    self.frame_shown(&mut state, in_window, new_size, None, started);
                }
                Err(why) => note(self.logger.as_deref(), &why),
            }
        }
        self.commit_visual(&mut state);
        drop(state);
        self.claim_released.notify_all();
    }

    pub fn release_claim(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.follow.release();
        self.unblocked(&mut state);
        drop(state);
        self.claim_released.notify_all();
    }

    fn size_asked(&self, state: &mut State, view: (u32, u32)) {
        state.latency.view_changed(view, Instant::now());
        if let Some(at) = state.latency.stuck_due() {
            self.want_tick(state, at);
        }
        trace_stage(
            self.logger.as_deref(),
            self.task_id,
            "app.view",
            view,
            &format!("frame={}x{}", state.frame.0, state.frame.1),
        );
    }

    /// Does what of the window is due now, and says when something is due next (`None`:
    /// nothing until an event rings [`on_tick_due`](Self::on_tick_due)). Due are: drawing the
    /// title bar and the splash again on a new window manager; reading the band and the
    /// frame statistics, at most every [`READ_EVERY`] once frames came or while a read is
    /// still owed; giving a buffer back once the swapchain has been still for
    /// `IDLE_SWAPCHAIN_DELAY`; and logging a window that has waited `STUCK` for a frame of the
    /// size asked for. A tree that could not be made again is tried again here, and by the
    /// next frame's commit.
    pub fn tick(&self) -> Option<Instant> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return None;
        }
        let now = Instant::now();
        // The tick is now: what comes due meanwhile does not ring for another.
        state.tick_coming = Some(now);
        if state.tree.is_none() {
            self.recompose(&mut state);
        }
        if state.redraw_due && self.link.is_up() {
            state.redraw_due = false;
            self.redraw(&mut state);
            self.commit_visual(&mut state);
        }
        let watching = Self::watching(&state) && state.presents.pending() > 0;
        let owed = state.frames_since_tick || state.band_pending || watching;
        let mut band_changed = None;
        if owed && Self::read_at(&state, now) <= now {
            state.frames_since_tick = false;
            state.last_read = Some(now);
            let before = state.band_sample;
            let generation = state.wm_generation;
            let call = SurfaceCall {
                op: SURFACE_OP_TICK,
                band: to_task_length(state.band, state.scale),
                statistics: watching,
                ..Default::default()
            };
            match self.ask(&mut state, call, CALL_WAIT) {
                Ok(_) => {}
                Err(why) => note(self.logger.as_deref(), &why),
            }
            if state.band_sample != before {
                band_changed = Some(state.band_sample);
                state.committed = None;
                self.commit_visual(&mut state);
            }
            if generation != 0 && generation != state.wm_generation {
                self.redraw(&mut state);
                self.commit_visual(&mut state);
            }
        }
        self.release_idle_buffer(&mut state);
        if let Some(((width, height), waited)) = state.latency.stuck(Instant::now()) {
            note(
                self.logger.as_deref(),
                &format!(
                    "a task window keeps its size: no {width}x{height} frame came in the {} ms \
                     since it was asked for that size",
                    waited.as_millis()
                ),
            );
        }
        let next = Self::next_due(&mut state, Instant::now());
        state.tick_coming = next;
        drop(state);
        self.tell_band(band_changed);
        next
    }

    /// When something of the window is due next after `now`, as [`tick`](Self::tick) does it.
    fn next_due(state: &mut State, now: Instant) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut due = |at: Instant| next = Some(next.map_or(at, |next| next.min(at)));
        let watching = Self::watching(state) && state.presents.pending() > 0;
        if state.frames_since_tick || state.band_pending || watching {
            due(Self::read_at(state, now).max(now));
        }
        if state.buffers.is_some() && state.buffer_count > wanted_swapchain_buffers(Duration::MAX) {
            if let Some(at) = state.paced_at.map(|at| at + IDLE_SWAPCHAIN_DELAY) {
                if at > now {
                    due(at);
                } else {
                    // Due but kept back: the change that ends that rings a tick.
                    state.idle_blocked = true;
                }
            }
        }
        if let Some(at) = state.latency.stuck_due() {
            due(at.max(now));
        }
        next
    }

    fn release_idle_buffer(&self, state: &mut State) {
        if state.hidden.hidden() || state.buffers.is_none() || state.follow.kept().is_some() {
            return;
        }
        let Some(since_paced) = state.paced_at.map(|at| at.elapsed()) else {
            return;
        };
        let wanted = wanted_swapchain_buffers(since_paced);
        if wanted >= state.buffer_count {
            return;
        }
        let Some((texture, region)) = state.newest else {
            return;
        };
        state.wanted_buffers = wanted;
        if let Err(why) = self.present_locked(state, texture, region, false, false) {
            note(self.logger.as_deref(), &why);
        }
    }

    pub fn hide_caption(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return;
        }
        state.band = 0;
        state.caption_hidden = true;
        if let Some(tree) = &state.tree {
            // SAFETY: plain COM calls on this window's visuals.
            unsafe {
                let _ = tree.caption_fill.SetOffsetY2(-1.0e6);
                let _ = tree.caption.SetOffsetY2(-1.0e6);
                let _ = tree.caption_buttons.SetOffsetY2(-1.0e6);
            }
        }
        self.commit(&mut state);
    }

    /// Shows `image`, the title bar drawn for a window `width` pixels wide, in its visuals. A
    /// window that fills its monitor (`full_screen`) has Restore as its middle button.
    pub fn show_caption(
        &self,
        image: CaptionImage,
        width: u32,
        full_screen: bool,
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (image_width, height) = image.pieces.size();
        if state.closed || image_width == 0 || height == 0 {
            return Ok(());
        }
        if image.pixels.len() < (image_width * height * 4) as usize {
            return Err("the caption image is smaller than its size".into());
        }
        state.band = height;
        state.caption_hidden = false;
        state.caption_full_screen = full_screen;
        let generation = state.wm_generation;
        let restores = self.caption_restores(&state);
        let drawn = self.draw_caption(&mut state, &image, width, restores);
        state.caption_image = Some(image);
        if generation != 0 && generation != state.wm_generation {
            // Everything else this window drew went with the old devices.
            self.redraw(&mut state);
        }
        drawn
    }

    /// Whether the window's middle caption button restores it now: it is maximized, or it
    /// filled its monitor when its title bar was last drawn.
    fn caption_restores(&self, state: &State) -> bool {
        // SAFETY: a plain call that reads the window's state; no message is sent.
        let zoomed = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::IsZoomed(
                self.hwnd as windows_sys::Win32::Foundation::HWND,
            ) != 0
        };
        zoomed || state.caption_full_screen
    }

    /// Hands `image` to the window manager, which shows it at once, and commits where its
    /// visuals go in a window `width` pixels wide whose middle button restores it or not
    /// (`restores`). The fill column and the buttons' slots sit at the same place in every
    /// image ([`caption_pieces`]), so an image shown before that commit already has them where
    /// the placement committed before puts them.
    ///
    /// [`caption_pieces`]: dsa_host_core::compositor::caption_pieces
    fn draw_caption(
        &self,
        state: &mut State,
        image: &CaptionImage,
        width: u32,
        restores: bool,
    ) -> Result<(), String> {
        let (image_width, height) = image.pieces.size();
        let call = SurfaceCall {
            op: SURFACE_OP_CAPTION,
            width: image_width,
            height,
            pixels: image.pixels.clone(),
            ..Default::default()
        };
        self.ask(state, call, CALL_WAIT)?;
        let (placement, behind) =
            state
                .caption_follow
                .drawn(image.pieces, width, restores, Instant::now());
        if let Some(tree) = &state.tree {
            // SAFETY: plain COM calls on this window's visuals, under the state's lock.
            unsafe {
                place_caption_visuals(tree, placement, false);
            }
        }
        self.commit(state);
        if let Some(behind) = behind {
            trace_stage(
                self.logger.as_deref(),
                self.task_id,
                CAPTION_DRAWN_STAGE,
                (width, height),
                &drawn_detail(width, behind),
            );
        }
        Ok(())
    }

    /// The window was minimized. The window manager lets its frame swapchain go: a minimized
    /// window shows nothing, and its buffers hold tens of MiB of the task's full size.
    pub fn hide(&self) {
        // Without a window manager the surface cannot be made again when the window is shown, so
        // it keeps showing the last frame.
        if !self.link.is_up() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || !state.hidden.hide() {
            return;
        }
        if let Some(tree) = &state.tree {
            // SAFETY: a plain COM call on this window's visual.
            unsafe {
                let _ = tree.visual.SetContent(None::<&IUnknown>);
            }
        }
        self.commit(&mut state);
        state.frame_surface = None;
        let call = SurfaceCall {
            op: SURFACE_OP_RELEASE_FRAME,
            ..Default::default()
        };
        if let Err(why) = self.ask(&mut state, call, CALL_WAIT) {
            note(self.logger.as_deref(), &why);
        }
        state.buffers = None;
        state.buffer_count = 0;
        state.committed = None;
        state.frame = (0, 0);
        state.presents.forget();
        if !state.first_shown && state.first_frame.is_some() {
            state.first_frame = Some(0);
        }
        drop(state);
        self.claim_released.notify_all();
    }

    /// The window was restored: the newest frame is shown at once from the texture.
    pub fn show(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || !state.hidden.show() {
            return;
        }
        // A swapchain made again for the restored window gives its buffer back when still.
        self.want_tick(&mut state, Instant::now());
        let Some((texture, region)) = state.newest else {
            return;
        };
        if let Err(why) = self.present_locked(&mut state, texture, region, false, false) {
            note(self.logger.as_deref(), &why);
        }
    }

    /// The window is closing: nothing more is shown in it. Its content stays, so the close
    /// animation shows the window whole.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.closed {
            if let Some(summary) = state.latency.summary() {
                note(
                    self.logger.as_deref(),
                    &format!("a task window closed after {summary}"),
                );
            }
        }
        state.closed = true;
        drop(state);
        self.capture_done.notify_all();
        self.claim_released.notify_all();
    }

    /// The window is gone: what it showed is let go, here and in the window manager.
    pub fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        let call = SurfaceCall {
            op: SURFACE_OP_RELEASE_ALL,
            ..Default::default()
        };
        // Not waited on for long: a window manager that is gone has let everything go.
        let _ = self.ask(&mut state, call, CALL_WAIT);
        state.newest = None;
        state.buffers = None;
        state.committed = None;
        state.splash_image = None;
        state.caption_image = None;
        state.caption_follow.forget();
        state.frame_surface = None;
        state.caption_surface = None;
        state.splash_surface = None;
        state.fill_surface = None;
        state.tree = None;
        state.presents.forget();
    }

    /// The frame the window shows, read back for a screenshot, or `None` before the app's
    /// first frame. While the app draws, the screenshot takes the next frame as it is shown,
    /// waiting [`CAPTURE_WAIT`] at most; a still app's newest frame is read at once.
    pub fn capture(&self) -> Result<Option<CapturedFrame>, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Ok(None);
        }
        let drawing = state
            .last_frame_at
            .is_some_and(|at| at.elapsed() < CAPTURE_STILL_FOR);
        if drawing {
            state.capture_wanted = true;
            state.captured = None;
            let deadline = Instant::now() + CAPTURE_WAIT;
            while state.captured.is_none() && !state.closed {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                state = self
                    .capture_done
                    .wait_timeout(state, left)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            state.capture_wanted = false;
            if let Some(captured) = state.captured.take() {
                return captured.map(Some);
            }
            if state.closed {
                return Ok(None);
            }
        }
        if state.newest.is_none() {
            return Ok(None);
        }
        let band = to_task_length(state.band, state.scale);
        let call = SurfaceCall {
            op: SURFACE_OP_READ_FRAME,
            ..Default::default()
        };
        let answers = self.ask(&mut state, call, READ_WAIT)?;
        Ok(assemble_read(&answers)?.map(|frame| CapturedFrame {
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba,
            band,
        }))
    }

    /// Shows the frame the window manager has in texture `texture_id`, which fills its
    /// top-left `content` pixels, and returns once the window manager has copied it out, so
    /// the texture may be written again.
    pub fn present(&self, texture_id: u64, content: (u32, u32)) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Ok(());
        }
        // A frame that says no size fills the whole texture, whose size the buffers have.
        let region = if content.0 == 0 || content.1 == 0 {
            state.buffers.unwrap_or(state.asked)
        } else {
            content
        };
        state.newest = Some((texture_id, region));
        let now = Instant::now();
        let since_last = state
            .last_frame_at
            .map(|at| now.saturating_duration_since(at));
        state.wanted_buffers = buffers_after_frame(state.wanted_buffers, since_last);
        if frame_keeps_pace(since_last) {
            state.paced_at = Some(now);
        }
        state.last_frame_at = Some(now);
        state.frames_since_tick = true;
        let at = Self::read_at(&state, now);
        self.want_tick(&mut state, at);
        if state.hidden.frame() == HiddenFrame::Hold {
            return Ok(());
        }
        let started = Instant::now();
        let deadline = started + CLAIM_WAIT;
        // A size asked for before this frame came: the frame may be its answer.
        self.take_held_ask(&mut state);
        let arrival = loop {
            let shown = frame_in_window(&state, region);
            match state.follow.frame_arrived(shown) {
                Arrival::Wait => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        state.follow.release();
                        continue;
                    }
                    state = self
                        .claim_released
                        .wait_timeout(state, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                    if state.closed {
                        return Ok(());
                    }
                }
                arrival => break arrival,
            }
        };
        let view = state.follow.view();
        if arrival == Arrival::Stale {
            let why = if state.follow.dragged_past(frame_in_window(&state, region)) {
                "a size the window was dragged past before its own, drawn late: not followed"
            } else {
                "drawn for the monitor scale the window had before"
            };
            trace_stage(
                self.logger.as_deref(),
                self.task_id,
                "app.frame_stale",
                region,
                &format!("view={}x{} why={why}", view.0, view.1),
            );
            return Ok(());
        }
        let keep = arrival == Arrival::Keep;
        if keep {
            // The window takes this frame's size: say so, since it is what resizes the window
            // on its own after the user let go.
            trace_stage(
                self.logger.as_deref(),
                self.task_id,
                "app.frame_kept",
                region,
                &format!(
                    "view={}x{} the window takes the frame's size",
                    view.0, view.1
                ),
            );
        }
        if keep {
            state.kept_region = Some(region);
        }
        let band_before = state.band_sample;
        let shown = match self.present_locked(&mut state, texture_id, region, keep, true) {
            Ok(shown) => shown,
            Err(why) if why == STALE_FRAME => return Ok(()),
            Err(why) => return Err(why),
        };
        let band_changed = (state.band_sample != band_before).then_some(state.band_sample);
        if keep {
            trace_stage(
                self.logger.as_deref(),
                self.task_id,
                "app.frame_kept",
                region,
                &format!("view={}x{}", state.follow.view().0, state.follow.view().1),
            );
        } else {
            let in_window = frame_in_window(&state, region);
            self.frame_shown(
                &mut state,
                in_window,
                shown.new_size,
                shown.resize_buffers,
                started,
            );
        }
        drop(state);
        self.tell_band(band_changed);
        if keep {
            self.tell_frame_ready();
        }
        Ok(())
    }

    /// A frame of `region` pixels reached the screen, `started` being when its showing began.
    fn frame_shown(
        &self,
        state: &mut State,
        region: (u32, u32),
        new_size: bool,
        resized: Option<Duration>,
        started: Instant,
    ) {
        let presented = Instant::now();
        let buffers = state.buffers.unwrap_or_default();
        if new_size {
            trace_stage(
                self.logger.as_deref(),
                self.task_id,
                "app.present",
                region,
                &format!(
                    "buffers={}x{} resize_buffers={} present={}",
                    buffers.0,
                    buffers.1,
                    millis(resized.unwrap_or_default()),
                    millis(presented.saturating_duration_since(started))
                ),
            );
        }
        if let Some(waited) = state.latency.frame_shown(region, presented) {
            trace_summary(
                self.logger.as_deref(),
                self.task_id,
                "app.summary",
                region,
                &format!(
                    "waited={} resize_buffers={} present={}",
                    millis(waited),
                    resized.map(millis).unwrap_or_else(|| "0.0".into()),
                    millis(presented.saturating_duration_since(started))
                ),
            );
            if state.latency.count() % SUMMARY_EVERY == 0 {
                if let Some(summary) = state.latency.summary() {
                    note(self.logger.as_deref(), &format!("task window: {summary}"));
                }
            }
        }
    }

    /// Scales the visual so the frame shows 1:1, fills the window under it with the app's
    /// colour, and commits, unless that is what is on the compositor already. Returns whether
    /// it committed.
    fn commit_visual(&self, state: &mut State) -> bool {
        let Some(buffers) = state.buffers else {
            return false;
        };
        let view = state.follow.view();
        self.note_in_place_end(state);
        // A window that grew (a maximise, a snap that makes it larger) shows its last frame
        // where it was on the screen, and fills the rest of itself, until its frame of the new
        // size comes. One that became smaller (a restore, a snap that makes it smaller) shows
        // it unscaled from its top left, cut to the window, and fills what it does not cover.
        // Core says where (FrameFollow::in_place).
        let in_place = state.follow.in_place();
        let clip = in_place
            .filter(|in_place| in_place.change == Reshape::Shrunk)
            .map(|in_place| in_place.visible());
        let placement = match in_place {
            Some(in_place) => in_place.placement,
            None => shown_frame_placement(
                state.frame,
                view,
                state.scale,
                state.follow.held(),
                state.follow.stretched(),
            ),
        };
        // The window has no redirection surface (WS_EX_NOREDIRECTIONBITMAP) and paints no
        // background (WM_ERASEBKGND), so wherever the frame's visual does not reach, beside a
        // frame shown in a larger window, the desktop shows through unless the fill under the
        // frame covers it. Core decides from where the frame is (FrameFollow::strips_filled):
        // only when the placed frame does not cover a held window and cannot (the window is
        // beyond what the guest can draw) or no longer will (nothing is pending). A grown
        // window's frame in place, and a shrunk window's cropped frame, always have the rest of
        // the window filled.
        let colour = if in_place.is_some() {
            in_place_fill(
                self.see_through,
                state.band_sample.band,
                state.band_sample.fill,
                state.title_bar_colour,
                state.splash_background,
                || splash::background(super::system_settings::read().dark_mode),
            )
        } else if state.follow.strips_filled(placement) {
            fill_colour(
                self.see_through,
                state.band_sample,
                state.splash_background,
                || super::system_settings::read().dark_mode,
            )
        } else {
            None
        };
        let wanted = (buffers, state.frame, placement, view, colour, clip);
        if state.committed == Some(wanted) {
            return false;
        }
        // A fill that could not be drawn is not committed as shown: the next commit asks again
        // rather than leaving the strips beside the frame transparent.
        let mut fill_shown = true;
        if let Some(colour) = colour {
            if state.fill_colour != Some(colour) || state.fill_surface.is_none() {
                let call = SurfaceCall {
                    op: SURFACE_OP_FILL,
                    colour,
                    ..Default::default()
                };
                match self.ask(state, call, CALL_WAIT) {
                    Ok(_) => state.fill_colour = Some(colour),
                    Err(why) => {
                        note(self.logger.as_deref(), &why);
                        fill_shown = false;
                    }
                }
            }
            fill_shown &= state.fill_colour == Some(colour) && state.fill_surface.is_some();
        }
        let (x, y, dx, dy) =
            frame_transform(frame_scale(buffers, state.frame), state.frame, placement);
        let matrix = Matrix3x2 {
            M11: x,
            M12: 0.0,
            M21: 0.0,
            M22: y,
            M31: dx,
            M32: dy,
        };
        // No colour: the fill's one pixel is scaled to nothing, so it covers nothing.
        let fill_size = if colour.is_some() { view } else { (0, 0) };
        let fill = Matrix3x2 {
            M11: fill_size.0 as f32,
            M12: 0.0,
            M21: 0.0,
            M22: fill_size.1 as f32,
            M31: 0.0,
            M32: 0.0,
        };
        let drop_splash = state.splash_shown.is_some() && state.first_frame.is_some();
        if let Some(tree) = &state.tree {
            // SAFETY: plain COM calls on this window's visuals.
            unsafe {
                let _ = tree.fill.SetTransform2(&fill);
                let _ = tree.visual.SetTransform2(&matrix);
                // A shrunk window's last frame reaches past the window's right or bottom edge:
                // it is cut to the window, never scaled. The clip is in the visual's own
                // coordinates, before its transform. Any other frame has no clip, as before.
                match clip {
                    Some(area) => {
                        let rect = clip_in_frame(area, (x, y, dx, dy));
                        let _ = tree.visual.SetClip2(&rect);
                    }
                    None if state.frame_clip.is_some() => {
                        let _ = tree.visual.SetClip(None::<&IDCompositionClip>);
                    }
                    None => {}
                }
                if drop_splash {
                    // The first frame is presented, and this commit shows it: the splash
                    // under it goes in the same commit, so nothing shows between the two.
                    let _ = tree.splash.SetContent(None::<&IUnknown>);
                }
            }
        }
        if state.tree.is_some() {
            state.frame_clip = clip;
        }
        let committed = self.commit(state);
        if drop_splash {
            state.splash_shown = None;
            state.splash_surface = None;
            let call = SurfaceCall {
                op: SURFACE_OP_RELEASE_SPLASH,
                ..Default::default()
            };
            let _ = self.ask(state, call, CALL_WAIT);
        }
        if state.first_frame.is_some() {
            state.splash_image = None;
        }
        if committed {
            state.placed = Some(placement);
        }
        if committed && fill_shown {
            state.committed = Some(wanted);
            if let Some(in_place) = in_place {
                self.note_in_place_start(state, &in_place, colour);
            }
        }
        committed
    }

    /// Logs, once, that a grown window shows its last frame in place, or a shrunk one shows it
    /// cropped: where in the window, how much of it is shown, and what is filled around it with
    /// which colour.
    fn note_in_place_start(&self, state: &mut State, in_place: &InPlaceFrame, colour: Option<u32>) {
        let Some((since, logged, _)) = state.in_place_since.as_mut() else {
            return;
        };
        if *logged {
            return;
        }
        *logged = true;
        let committed_after = since.elapsed();
        let placement = in_place.placement;
        let areas: Vec<String> = in_place
            .filled()
            .map(|area| {
                format!(
                    "{}x{}+{}+{}",
                    area.size.0, area.size.1, area.origin.0, area.origin.1
                )
            })
            .collect();
        let colour = colour.map_or_else(|| "none".to_string(), |c| format!("#{c:08X}"));
        let message = match in_place.change {
            Reshape::Grown => format!(
                "task {}: grown window {}x{} keeps its last frame in place: frame={}x{} at \
                 {},{} in the window, filled={} px [{}] colour={} committed_after={} ms",
                self.task_id,
                in_place.view.0,
                in_place.view.1,
                placement.size.0,
                placement.size.1,
                placement.origin.0,
                placement.origin.1,
                in_place.filled_pixels(),
                areas.join(" "),
                colour,
                millis(committed_after),
            ),
            Reshape::Shrunk => {
                let visible = in_place.visible();
                format!(
                    "task {}: shrunk window {}x{} shows its last frame cropped: frame={}x{} at \
                     {},{} in the window, shown={}x{} scale={}/{}, filled={} px [{}] \
                     colour={} committed_after={} ms",
                    self.task_id,
                    in_place.view.0,
                    in_place.view.1,
                    placement.size.0,
                    placement.size.1,
                    placement.origin.0,
                    placement.origin.1,
                    visible.size.0,
                    visible.size.1,
                    placement.scale.0,
                    placement.scale.1,
                    in_place.filled_pixels(),
                    areas.join(" "),
                    colour,
                    millis(committed_after),
                )
            }
        };
        note(self.logger.as_deref(), &message);
    }

    /// Logs the end of a grown window's in-place frame, or a shrunk window's cropped frame, once
    /// core no longer places one: how long
    /// the window waited, and whether its frame of the new size came or the window changed
    /// again first.
    fn note_in_place_end(&self, state: &mut State) {
        if state.follow.in_place().is_some() {
            return;
        }
        let Some((since, _, change)) = state.in_place_since.take() else {
            return;
        };
        let waited = millis(since.elapsed());
        let view = state.follow.view();
        let (window, showing) = match change {
            Reshape::Grown => ("grown", "keeping its last frame in place"),
            Reshape::Shrunk => ("shrunk", "showing its last frame cropped"),
        };
        let message = if state.follow.held() && !state.follow.pending() {
            let frame = state.follow.shown().unwrap_or_default();
            format!(
                "task {}: {} window {}x{} got its frame after waited={} ms: frame={}x{}",
                self.task_id, window, view.0, view.1, waited, frame.0, frame.1
            )
        } else {
            format!(
                "task {}: {} window stopped {} after waited={} ms without its frame: the \
                 window changed again (now {}x{}, held={})",
                self.task_id,
                window,
                showing,
                waited,
                view.0,
                view.1,
                state.follow.held()
            )
        };
        note(self.logger.as_deref(), &message);
    }

    /// The colour the window's title bar shows for the app (`None` while it shows none of its
    /// own): a grown window fills around its last frame with it while the app's own colour is
    /// not known yet.
    pub fn set_title_bar_colour(&self, colour: Option<u32>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.title_bar_colour = colour;
    }

    /// Shows `image` as the window's splash until its first frame. Returns once the compositor
    /// has taken it, so the window can be shown with it.
    pub fn show_splash(&self, image: SplashImage) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.first_frame.is_some() {
            return;
        }
        state.splash_background = Some(image.background);
        state.splash_image = Some(image);
        let view = state.asked;
        let drawn = self.draw_splash(&mut state, view);
        let device = state.tree.as_ref().map(|tree| tree.device.clone());
        drop(state);
        match drawn {
            Ok(()) => {
                if let Some(device) = device {
                    // SAFETY: a plain COM call on the device.
                    unsafe {
                        let _ = device.WaitForCommitCompletion();
                    }
                }
            }
            Err(why) => note(self.logger.as_deref(), &why),
        }
    }

    pub fn splash_dpi_changed(&self, dpi: u32) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.first_frame.is_some() {
            return;
        }
        let Some(image) = state.splash_image.as_mut() else {
            return;
        };
        if image.dpi == dpi {
            return;
        }
        image.dpi = dpi;
        let view = state.asked;
        if let Err(why) = self.draw_splash(&mut state, view) {
            note(self.logger.as_deref(), &why);
        }
    }

    /// Has the window manager draw the splash at the size of a `view` pixel client area, and
    /// commits it.
    fn draw_splash(&self, state: &mut State, view: (u32, u32)) -> Result<(), String> {
        let Some(image) = state.splash_image.as_ref() else {
            return Ok(());
        };
        if view.0 == 0 || view.1 == 0 {
            return Ok(());
        }
        let (pixels, (icon_width, icon_height)) = match &image.icon {
            Some((pixels, size)) => (pixels.clone(), *size),
            None => (Vec::new(), (0, 0)),
        };
        let call = SurfaceCall {
            op: SURFACE_OP_SPLASH,
            width: view.0,
            height: view.1,
            colour: image.background,
            pixels,
            icon_width,
            icon_height,
            dpi: image.dpi,
            ..Default::default()
        };
        self.ask(state, call, CALL_WAIT)?;
        state.splash_shown = Some(view);
        self.commit(state);
        Ok(())
    }

    /// Presents what is in the back buffer, of `size` pixels. Returns whether that size
    /// differs from the last one shown.
    fn present_back_buffer(&self, state: &mut State, size: (u32, u32)) -> Result<bool, String> {
        if state.buffers.is_none() {
            return Ok(false);
        }
        let new_size = state.frame != size;
        let call = SurfaceCall {
            op: SURFACE_OP_PRESENT_KEPT,
            width: size.0,
            height: size.1,
            statistics: Self::watching(state),
            ..Default::default()
        };
        let answers = self.ask(state, call, CALL_WAIT)?;
        let count = answers
            .first()
            .filter(|answer| answer.has_present_count)
            .map(|answer| answer.present_count);
        state.frame = size;
        self.first_presented(state, size, count);
        Ok(new_size)
    }

    fn first_presented(&self, state: &mut State, size: (u32, u32), count: Option<u32>) {
        if state.first_frame.is_none() {
            state.first_frame = Some(count.unwrap_or(0));
            self.first_frame_presented(size, count);
            // The window stops saying it is loading to the clients that read it.
            self.want_tick(state, Instant::now());
        }
    }

    fn first_frame_presented(&self, (width, height): (u32, u32), count: Option<u32>) {
        let at = host_clock();
        window_marks::mark_time(self.hwnd, window_marks::FIRST_FRAME_PROPERTY, at);
        note(
            self.logger.as_deref(),
            &format!(
                "task {}: the window presented its first frame ({width}x{height}) at host={:.3}",
                self.task_id,
                at.as_secs_f64() * 1000.0
            ),
        );
        input_trace(
            "app.first_frame",
            self.task_id,
            &format!(
                "size={width}x{height} present={}",
                count.map(|c| c.to_string()).unwrap_or_else(|| "-".into())
            ),
        );
    }

    fn first_frame_shown(&self, present: u32, vblank: Duration, exact: bool) {
        window_marks::mark_time(self.hwnd, window_marks::FIRST_SHOWN_PROPERTY, vblank);
        note(
            self.logger.as_deref(),
            &format!(
                "task {}: the window's first frame was shown at host={:.3}",
                self.task_id,
                vblank.as_secs_f64() * 1000.0
            ),
        );
        input_trace(
            "app.first_shown",
            self.task_id,
            &format!(
                "present={present} vblank={:.3} exact={exact}",
                vblank.as_secs_f64() * 1000.0
            ),
        );
    }

    /// Asks the window manager to copy the frame of `texture` filling `region` into the frame
    /// swapchain and, unless `stage`, to present it; then commits the visual that goes with
    /// it. `frame` says this is a new frame of the app's, which the band is sampled from and a
    /// waiting screenshot or press reads.
    fn present_locked(
        &self,
        state: &mut State,
        texture: u64,
        region: (u32, u32),
        stage: bool,
        frame: bool,
    ) -> Result<Shown, String> {
        let press = if frame && !stage {
            presses()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.task_id)
        } else {
            None
        };
        let capture = frame && state.capture_wanted;
        let call = SurfaceCall {
            op: SURFACE_OP_PRESENT_FRAME,
            texture_id: texture,
            width: region.0,
            height: region.1,
            keep: stage,
            buffer_count: state.wanted_buffers,
            band: to_task_length(state.band, state.scale),
            probe_band: frame,
            capture,
            press: press.is_some(),
            press_x: press.map_or(0.0, |((x, _), _)| x),
            press_y: press.map_or(0.0, |((_, y), _)| y),
            press_at_us: press.map_or(0, |(_, at)| at.as_micros() as u64),
            statistics: Self::watching(state),
            ..Default::default()
        };
        let generation = state.wm_generation;
        let answers = match self.ask(state, call, CALL_WAIT) {
            Ok(answers) => answers,
            Err(why) => {
                if generation != 0 && generation != state.wm_generation {
                    self.redraw(state);
                }
                return Err(why);
            }
        };
        if generation != 0 && generation != state.wm_generation {
            self.redraw(state);
        }
        let first = answers.first().cloned().unwrap_or_default();
        if capture {
            state.capture_wanted = false;
            let band = to_task_length(state.band, state.scale);
            state.captured = Some(assemble_read(&answers).and_then(|frame| {
                frame
                    .map(|frame| CapturedFrame {
                        width: frame.width,
                        height: frame.height,
                        rgba: frame.rgba,
                        band,
                    })
                    .ok_or_else(|| "the window manager had no frame to read".to_string())
            }));
            self.capture_done.notify_all();
        }
        state.buffer_count = state.wanted_buffers;
        let remade = first.remade;
        if remade {
            if !state.first_shown && state.first_frame.is_some() {
                state.first_frame = Some(0);
            }
            state.frame = (0, 0);
        }
        let mut new_size = remade || state.frame != region;
        if !stage {
            new_size = new_size || state.frame != region;
            state.frame = region;
            let count = first.has_present_count.then_some(first.present_count);
            self.first_presented(state, region, count);
            self.commit_visual(state);
        }
        Ok(Shown {
            new_size,
            resize_buffers: remade.then(|| Duration::from_micros(first.resize_us)),
        })
    }
}

/// The colour under a window's frame, from core ([`uncovered_fill`]): the app's colours read
/// from its frame, its splash background, else the theme's, `dark` asked only when needed.
fn fill_colour(
    see_through: bool,
    sample: BandSample,
    splash_background: Option<u32>,
    dark: impl FnOnce() -> bool,
) -> Option<u32> {
    uncovered_fill(
        see_through,
        sample.band,
        sample.fill,
        splash_background,
        || splash::background(dark()),
    )
}

/// The frame visual's scale and offset (x scale, y scale, x, y) that shows the frame where
/// core places it (`placement`), for a swapchain whose buffers the frame fills at
/// `buffer_scale`.
fn frame_transform(
    buffer_scale: (f32, f32),
    frame: (u32, u32),
    placement: FramePlacement,
) -> (f32, f32, f32, f32) {
    // Each axis on its own: a frame stretched over the window while it moves onto a monitor
    // of another scale may be a pixel off on one axis. Any other placement keeps its shape.
    let (x, y) = placement_ratios(frame, placement);
    (
        buffer_scale.0 * x as f32,
        buffer_scale.1 * y as f32,
        placement.origin.0 as f32,
        placement.origin.1 as f32,
    )
}

/// `area` of the window, in the coordinates of the frame's visual before its `transform`
/// (`frame_transform`'s scale on each axis, then offset): the clip that cuts the frame to that
/// part of the window.
fn clip_in_frame(area: Area, (x, y, dx, dy): (f32, f32, f32, f32)) -> D2D_RECT_F {
    let local = |position: u32, offset: f32, scale: f32| {
        if scale == 0.0 {
            0.0
        } else {
            (position as f32 - offset) / scale
        }
    };
    D2D_RECT_F {
        left: local(area.origin.0, dx, x),
        top: local(area.origin.1, dy, y),
        right: local(area.origin.0 + area.size.0, dx, x),
        bottom: local(area.origin.1 + area.size.1, dy, y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_host_core::compositor::window_sizing::{frame_placement, vectors};

    #[test]
    fn fr4_a_shrunk_windows_clip_cuts_its_frame_to_the_window_unscaled() {
        // The restored FLO window, 471x831, shows the top left of its 2880x1704 frame 1:1.
        let area = Area {
            origin: (0, 0),
            size: (471, 831),
        };
        let rect = clip_in_frame(area, (1.0, 1.0, 0.0, 0.0));
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (0.0, 0.0, 471.0, 831.0)
        );
        // A swapchain at half the window's pixels (scaled by 2): the clip is in its pixels.
        let rect = clip_in_frame(area, (2.0, 2.0, 0.0, 0.0));
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (0.0, 0.0, 235.5, 415.5)
        );
    }

    #[test]
    fn nfr8_windows_places_each_frame_as_the_shared_vectors_say() {
        for case in vectors::PLACEMENTS {
            let placement = frame_placement(case.frame, case.view, case.scale, case.held);
            let (x, y, dx, dy) = frame_transform((1.0, 1.0), case.frame, placement);
            let expected = case.expected;
            assert_eq!(
                (dx, dy),
                (expected.origin.0 as f32, expected.origin.1 as f32)
            );
            assert!(
                (case.frame.0 as f32 * x - expected.size.0 as f32).abs() <= 1.0,
                "{case:?}"
            );
            assert!(
                (case.frame.1 as f32 * y - expected.size.1 as f32).abs() <= 1.0,
                "{case:?}"
            );
        }
    }

    #[test]
    fn nfr8_windows_fills_beside_the_frame_as_the_shared_vectors_say() {
        for case in vectors::fills() {
            let sample = BandSample {
                band: case.band,
                fill: case.fill,
                ..BandSample::default()
            };
            assert_eq!(
                fill_colour(case.see_through, sample, case.splash, || case.dark),
                case.expected,
                "{case:?}"
            );
        }
    }
}
