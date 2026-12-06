//! The window `dsa-compositor --launch` shows while Android starts: the boot animation on the
//! splash background of the desktop's colour scheme, until Android is ready and the app is
//! asked for; then it fades out.
//!
//! What each frame shows, and when one is due, is `dsa_host_core::compositor::boot_animation`,
//! shared with every host, and its rasteriser draws the frame into the window's shared memory
//! buffer; the fade and the window's size are `dsa_host_core::compositor::boot_splash`. Frames
//! are paced by the compositor's frame callbacks, so none is drawn while the window is hidden,
//! minimized or on another workspace, and none at all once the first frame stands still
//! (animations turned off on the desktop). A screen reader hears "Starting Android..." from
//! its frame on the accessibility bus. It stays until the app's window shows its first frame,
//! then fades out over it.
//!
//! The animation fills the whole window from its top edge, so its centre is the window's
//! centre (`boot_splash::layout`), and the window draws its title bar band over it, as a task
//! window draws its decorations over its app ([`super::title_bar::TitleBar::paint`]): the
//! robot head and the title at the left, minimize and close at the right, in the tone the
//! animation's background calls for. A press on the band moves the window, a press on the icon
//! or a right click opens the desktop's window menu, and the buttons minimize and close it, by
//! pointer and by touch.
//!
//! The window closes when the app's own window opens, so it does not show the app: its title
//! says that Android is starting, and its band carries core's green robot head
//! (`dsa_host_core::compositor::robot_head`), drawn from the same geometry at the band's icon
//! size for the window's scale. It opens under an app ID of its own, which the boot splash
//! desktop entry carries with the robot head as a scalable icon, so the desktop's taskbar or
//! dock shows it as its own item with the robot, apart from the app's.
//!
//! The same window plays the animation on its own for the settings app's About page
//! ([`run_preview`], `dsa-compositor --boot-animation`): titled and named as core's
//! [`SplashPurpose::Preview`] says, it loops until the user closes it (the close button, the
//! desktop's close or Esc), goes at once without the fade, and the program ends with it. Its
//! size, its frames and their pacing by frame callbacks are the waiting window's.
//!
//! Between frames both sleep until something happens: the desktop's events on the Wayland
//! connection, or, for the waiting window, the launch saying it is done ([`Stop`], an eventfd
//! the loop waits on beside the connection). Nothing wakes the loop on a schedule while the
//! window waits for those, and none while the desktop says the window is not seen at all.

use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dsa_host_core::compositor::boot_animation::{self, raster::Rasterizer, Frame, FrameStats};
use dsa_host_core::compositor::boot_splash::{self, SplashPurpose};
use dsa_host_core::compositor::caption::{
    scaled, title_bar_hit, CaptionButton, CaptionHit, CaptionLayout, CaptionState, CaptionTone,
    TitleBarHit, TitleBarMode, TITLE_TEXT_AT_100,
};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::protocol::wl_touch::{self, WlTouch};
use wayland_client::{delegate_noop, Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    Shape, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{
    self, ZxdgToplevelDecorationV1,
};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use super::title_bar::{place_text, BandArt, TitleBar};

/// `xdg_toplevel`'s `activated` state: the window has the focus.
const ACTIVATED: u32 = 4;

/// `xdg_toplevel`'s `suspended` state: the window is not seen at all.
const SUSPENDED: u32 = 9;

/// The left and right mouse buttons (`BTN_LEFT`, `BTN_RIGHT` of `linux/input-event-codes.h`).
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

/// What a press on the band asks the desktop for, done on the window's loop, which holds the
/// toplevel and the seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BandAction {
    /// Move the window, from the press with this serial.
    Move(u32),
    /// Open the window menu at this point (logical units), from the press with this serial.
    Menu(u32, i32, i32),
    Minimize,
}

/// The window shown while Android starts; it fades out and closes when dropped.
pub struct StartingWindow {
    stop: Arc<Stop>,
    thread: Option<JoinHandle<()>>,
}

impl StartingWindow {
    /// Shows the window on a thread of its own. When the desktop has no Wayland display,
    /// nothing is shown and the launch goes on.
    pub fn show() -> StartingWindow {
        let stop = match Stop::new() {
            Ok(stop) => Arc::new(stop),
            Err(why) => {
                // Without a way to be told to stop, the window could not be closed: none is shown.
                super::session::log(&format!("the starting window is not shown: {why}"));
                return StartingWindow {
                    stop: Arc::new(Stop::never()),
                    thread: None,
                };
            }
        };
        let shared = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("dsa-starting-window".into())
            .spawn(move || {
                if let Err(why) = run(SplashPurpose::Launch, &shared) {
                    super::session::log(&format!("the starting window is not shown: {why}"));
                }
            })
            .ok();
        StartingWindow { stop, thread }
    }
}

/// Plays the boot animation in the waiting window on the calling thread until the user closes
/// it, for the settings app's About page. Android is not started and the service is not asked
/// anything.
pub fn run_preview() -> Result<(), String> {
    run(SplashPurpose::Preview, &Stop::never())
}

/// How the launch tells the window's loop to fade out and close: a flag, and an eventfd the
/// loop waits on beside the Wayland connection, which wakes it the moment the flag is set.
struct Stop {
    asked: AtomicBool,
    /// The eventfd; `None` for a window nothing outside stops (the preview).
    wake: Option<OwnedFd>,
}

impl Stop {
    /// A stop with its eventfd.
    fn new() -> Result<Stop, String> {
        // SAFETY: makes a new eventfd, owned from here on.
        let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if raw < 0 {
            return Err(format!(
                "no eventfd to tell it to stop: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Stop {
            asked: AtomicBool::new(false),
            // SAFETY: the eventfd just made, which nothing else owns.
            wake: Some(unsafe { OwnedFd::from_raw_fd(raw) }),
        })
    }

    /// A stop that is never asked, for a window only its user closes.
    fn never() -> Stop {
        Stop {
            asked: AtomicBool::new(false),
            wake: None,
        }
    }

    /// Asks the loop to stop and wakes it.
    fn ask(&self) {
        self.asked.store(true, Ordering::Release);
        if let Some(wake) = &self.wake {
            let one = 1u64.to_ne_bytes();
            // SAFETY: writes 8 bytes to the eventfd this owns. It can only fail when the
            // counter is full, which a loop that has been woken already is.
            unsafe { libc::write(wake.as_raw_fd(), one.as_ptr().cast(), one.len()) };
        }
    }

    fn asked(&self) -> bool {
        self.asked.load(Ordering::Acquire)
    }

    /// Empties the eventfd after it woke the loop, so it does not wake it again.
    fn drain(&self) {
        if let Some(wake) = &self.wake {
            let mut count = [0u8; 8];
            // SAFETY: reads 8 bytes from the eventfd this owns into a buffer of 8; it does not
            // block.
            unsafe { libc::read(wake.as_raw_fd(), count.as_mut_ptr().cast(), count.len()) };
        }
    }
}

/// What woke the loop's wait.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Woken {
    /// The Wayland connection has something to read.
    display: bool,
    /// The launch asked the window to stop.
    stop: bool,
}

/// Sleeps until the Wayland connection `display` has something to read, `stop` is asked, or
/// `timeout` has passed; with no `timeout` only the first two end it.
fn wait_for_events(display: RawFd, stop: &Stop, timeout: Option<Duration>) -> Woken {
    let mut fds = [
        libc::pollfd {
            fd: display,
            events: libc::POLLIN,
            revents: 0,
        },
        // `poll` passes over an entry whose fd is negative.
        libc::pollfd {
            fd: stop.wake.as_ref().map_or(-1, |wake| wake.as_raw_fd()),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let timeout = timeout.map_or(-1, |wait| wait.as_millis().min(i32::MAX as u128) as i32);
    // SAFETY: two valid pollfd entries.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
    if ready <= 0 {
        return Woken::default();
    }
    let woken = Woken {
        display: fds[0].revents != 0,
        stop: fds[1].revents & libc::POLLIN != 0,
    };
    if woken.stop {
        stop.drain();
    }
    woken
}

/// How long the loop may sleep before it has to draw: until the fade's next step, or the
/// animation's next frame once the desktop has asked for one and the window is seen. `None`
/// waits for the desktop or the launch, with no timeout: for a frame callback, while the
/// window is not seen at all, or with nothing moving.
fn wake_after(
    every: Duration,
    fading: bool,
    moving: bool,
    frame_due: bool,
    suspended: bool,
) -> Option<Duration> {
    (fading || (moving && frame_due && !suspended)).then_some(every)
}

/// `KEY_ESC` of `linux/input-event-codes.h`, as `wl_keyboard` reports it.
const KEY_ESC: u32 = 1;

impl Drop for StartingWindow {
    fn drop(&mut self) {
        self.stop.ask();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct State {
    configured: bool,
    /// The size the desktop asked for, in logical units; 0 leaves it to the window.
    asked: (u32, u32),
    scale: u32,
    suspended: bool,
    closed: bool,
    frame_due: bool,
    dirty: bool,
    /// Whether the window has the focus; the band is fainter while it does not.
    active: bool,
    /// The band as last drawn, in buffer pixels, for the pointer's hit tests.
    band: Option<CaptionLayout>,
    /// Where the pointer is over the window, in logical units, while it is.
    pointer_at: Option<(f64, f64)>,
    /// The caption button the pointer (or a touch) is over, and the one it presses.
    hovered: Option<CaptionButton>,
    pressed: Option<CaptionButton>,
    /// Where the touch that presses is, in logical units.
    touch_at: Option<(i32, (f64, f64))>,
    /// What presses on the band asked for, for the loop to do.
    actions: Vec<BandAction>,
    cursor_shapes: Option<WpCursorShapeManagerV1>,
    cursor_device: Option<WpCursorShapeDeviceV1>,
    pointer: Option<WlPointer>,
    touch: Option<WlTouch>,
    /// Whether Esc closes the window; only then is the keyboard taken.
    escape_closes: bool,
    keyboard: Option<WlKeyboard>,
}

impl State {
    /// What the logical point (`x`, `y`) of the window is on: the band's icon, its drag area,
    /// a caption button, or the animation.
    fn hit(&self, (x, y): (f64, f64)) -> Option<TitleBarHit> {
        let band = self.band.as_ref()?;
        let scale = f64::from(self.scale.max(1));
        let hit = title_bar_hit(
            band,
            (x * scale) as i32,
            (y * scale) as i32,
            &TitleBarMode::default(),
        );
        (hit != TitleBarHit::Window(CaptionHit::Client)).then_some(hit)
    }

    /// The button at `at`, if any.
    fn button_at(&self, at: (f64, f64)) -> Option<CaptionButton> {
        match self.hit(at)? {
            TitleBarHit::Window(CaptionHit::Button(button)) => Some(button),
            _ => None,
        }
    }

    /// The pointer or a touch is over `at` now: the button under it lights up.
    fn hover(&mut self, at: Option<(f64, f64)>) {
        let button = at.and_then(|at| self.button_at(at));
        if self.hovered != button {
            self.hovered = button;
            self.dirty = true;
        }
    }

    /// A press at `at` (logical units), with `serial`: the left button or a touch (`menu`
    /// false), or the right button.
    fn press(&mut self, serial: u32, at: (f64, f64), menu: bool) {
        let point = (at.0 as i32, at.1 as i32);
        match self.hit(at) {
            Some(TitleBarHit::SystemMenu) => self
                .actions
                .push(BandAction::Menu(serial, point.0, point.1)),
            Some(TitleBarHit::Window(CaptionHit::Caption)) if menu => self
                .actions
                .push(BandAction::Menu(serial, point.0, point.1)),
            Some(TitleBarHit::Window(CaptionHit::Caption)) => {
                self.actions.push(BandAction::Move(serial))
            }
            Some(TitleBarHit::Window(CaptionHit::Button(button))) if !menu => {
                self.pressed = Some(button);
                self.dirty = true;
            }
            _ => {}
        }
    }

    /// The press ends at `at`: a button pressed and let go over itself does its work.
    fn release(&mut self, at: Option<(f64, f64)>) {
        let Some(pressed) = self.pressed.take() else {
            return;
        };
        self.dirty = true;
        if at.and_then(|at| self.button_at(at)) != Some(pressed) {
            return;
        }
        match pressed {
            CaptionButton::Close => self.closed = true,
            _ => self.actions.push(BandAction::Minimize),
        }
    }
}

/// Gives the window its own item on the desktop's taskbar or dock: writes the boot splash
/// entry and its robot head icon, when they are not there as they should be, and returns the
/// app ID that matches them. Without the user's folders the window still opens under that ID,
/// and the desktop shows its generic icon.
fn own_item() -> String {
    let folders = crate::shell::desktop_entry::Folders::of_user(
        std::env::var_os("XDG_DATA_HOME").map(std::path::PathBuf::from),
        std::env::var_os("HOME").map(std::path::PathBuf::from),
    );
    let program = std::env::current_exe().unwrap_or_default();
    match folders {
        Some(folders) => {
            if let Err(why) = crate::shell::desktop_entry::write_boot_splash(&folders, &program) {
                super::session::log(&format!(
                    "the starting window's entry was not written ({why}); the desktop may show \
                     no robot head for it"
                ));
            }
        }
        None => super::session::log(
            "the starting window's entry has no folder (neither XDG_DATA_HOME nor HOME is set)",
        ),
    }
    crate::shell::desktop_entry::boot_splash_app_id()
}

/// What the band was drawn from, so a frame that changes none of it draws it from its pixels.
type BandKey = (CaptionLayout, CaptionState, CaptionTone);

/// Draws `band` (premultiplied BGRA rows, `width` pixels wide) over the top rows of `frame`,
/// premultiplied BGRA rows of the same width.
fn draw_band_over(frame: &mut [u8], band: &[u8]) {
    for (out, top) in frame.chunks_exact_mut(4).zip(band.chunks_exact(4)) {
        let keep = 255 - u32::from(top[3]);
        for channel in 0..4 {
            let below = (u32::from(out[channel]) * keep + 127) / 255;
            out[channel] = (u32::from(top[channel]) + below).min(255) as u8;
        }
    }
}

/// One `ARGB8888` buffer, mapped into this process.
struct Buffer {
    buffer: WlBuffer,
    pool: WlShmPool,
    map: *mut u8,
    len: usize,
    size: (u32, u32),
    _fd: OwnedFd,
}

impl Buffer {
    fn new(
        shm: &WlShm,
        qh: &QueueHandle<State>,
        size: (u32, u32),
        free: Arc<AtomicBool>,
    ) -> Result<Buffer, String> {
        let (width, height) = (size.0.max(1), size.1.max(1));
        let stride = width as usize * 4;
        let len = stride * height as usize;
        // SAFETY: a new anonymous file, owned from here on, sized and mapped whole.
        let (fd, map) = unsafe {
            let raw = libc::memfd_create(c"dsa-starting".as_ptr(), libc::MFD_CLOEXEC);
            if raw < 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let fd = OwnedFd::from_raw_fd(raw);
            if libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) < 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let map = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            );
            if map == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error().to_string());
            }
            (fd, map.cast::<u8>())
        };
        let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            wl_shm::Format::Argb8888,
            qh,
            free,
        );
        Ok(Buffer {
            buffer,
            pool,
            map,
            len,
            size: (width, height),
            _fd: fd,
        })
    }

    /// Copies `pixels` (premultiplied BGRA, as large as the buffer) in, each at `opacity`.
    fn write(&mut self, pixels: &[u8], opacity: f32) {
        let len = pixels.len().min(self.len);
        // SAFETY: the map is `self.len` bytes and stays mapped while `self` lives; the
        // compositor does not read the buffer while it is not attached.
        let target = unsafe { std::slice::from_raw_parts_mut(self.map, len) };
        if opacity >= 1.0 {
            target.copy_from_slice(&pixels[..len]);
            return;
        }
        let weight = (opacity.clamp(0.0, 1.0) * 256.0).round() as u32;
        for (out, value) in target.iter_mut().zip(pixels) {
            *out = ((u32::from(*value) * weight) >> 8) as u8;
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
        // SAFETY: unmaps what `new` mapped, once.
        unsafe {
            libc::munmap(self.map.cast(), self.len);
        }
    }
}

/// The key of the starting window's frame among the provider's windows. The process has no
/// task windows, and the provider watches no tree for it.
const ACCESS_KEY: i32 = 0;

/// The starting window as an AT-SPI application, the way the compositor shows its windows:
/// one active frame named for `purpose` in `language` ("Starting Android..." while an app
/// opens), with no buttons and no tree. It joins the accessibility bus only while the
/// session's accessibility is on.
fn announce(
    purpose: SplashPurpose,
    language: dsa_host_core::ui_language::UiLanguage,
) -> Arc<crate::accessibility::watch::Shared> {
    use crate::accessibility::objects::{splash_window_facts, Access};
    use crate::accessibility::watch::Shared;
    let shared = Shared::new(
        Access::new(language, dsa_host_core::accessibility::PRESENCE_GRACE),
        None,
        Arc::new(|_| {}),
        Arc::new(|line: &str| super::session::log(line)),
    );
    crate::accessibility::bus::start(Arc::clone(&shared));
    shared.sync(ACCESS_KEY, splash_window_facts(purpose, language));
    shared
}

fn run(purpose: SplashPurpose, stop: &Stop) -> Result<(), String> {
    let connection = Connection::connect_to_env()
        .map_err(|error| format!("cannot reach the Wayland display: {error}"))?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)
        .map_err(|error| format!("the Wayland display did not list its globals: {error}"))?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals
        .bind(&qh, 4..=6, ())
        .map_err(|_| "the Wayland display has no wl_compositor".to_string())?;
    let shm: WlShm = globals
        .bind(&qh, 1..=1, ())
        .map_err(|_| "the Wayland display has no wl_shm".to_string())?;
    let wm_base: XdgWmBase = globals
        .bind(&qh, 1..=6, ())
        .map_err(|_| "the Wayland display has no xdg_wm_base".to_string())?;

    // The pointer and touch the band answers, the decorations the window draws itself, and the
    // pointer's shape over it; a desktop without one of them still shows the window.
    let seat: Option<WlSeat> = globals.bind(&qh, 1..=7, ()).ok();
    let decorations: Option<ZxdgDecorationManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
    let cursor_shapes: Option<WpCursorShapeManagerV1> = globals.bind(&qh, 1..=1, ()).ok();

    let (dark, reduce_motion) = crate::devices::settings::starting_look();
    let language = crate::interface_language::ui_language();
    // That Android is starting, or the animation's name for the preview; never the app's
    // name, as the window closes when the app's own window opens.
    let title = purpose.title(language).to_string();
    // The robot head in the band, drawn from core's geometry at the band's icon size, its
    // eyes in the animation's background; drawn again only when that size changes.
    let eyes = boot_splash::background(dark);
    let mut robot: Option<(u32, Vec<u8>)> = None;
    let text = crate::compositor::text::Text::load().ok();
    let tone = boot_splash::title_bar_tone(boot_splash::background(dark));
    let surface = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    // Its own item on the taskbar or dock, with the robot head, apart from the app's.
    toplevel.set_app_id(own_item());
    // The window draws its own band over the animation, as a task window draws its
    // decorations; a desktop that would draw its own title bar is asked not to.
    let decoration = decorations.as_ref().map(|manager| {
        let decoration = manager.get_toplevel_decoration(&toplevel, &qh, ());
        decoration.set_mode(zxdg_toplevel_decoration_v1::Mode::ClientSide);
        decoration
    });
    toplevel.set_title(title.clone());
    // A screen reader hears what the window waits for from its frame on the accessibility bus.
    let access = announce(purpose, language);
    surface.commit();

    let free = Arc::new(AtomicBool::new(true));
    let mut state = State {
        configured: false,
        asked: (0, 0),
        scale: 1,
        suspended: false,
        closed: false,
        frame_due: true,
        dirty: true,
        active: true,
        band: None,
        pointer_at: None,
        hovered: None,
        pressed: None,
        touch_at: None,
        actions: Vec::new(),
        cursor_shapes,
        cursor_device: None,
        pointer: None,
        touch: None,
        escape_closes: purpose.closes_on_escape(),
        keyboard: None,
    };
    let mut band_pixels: Option<(BandKey, Vec<u8>)> = None;
    let mut title_text: Option<((u32, u32), Vec<u8>)> = None;
    let animation = match boot_animation::embedded() {
        Ok(animation) => Some(animation),
        Err(why) => {
            super::session::log(&format!(
                "boot animation: not shown, the embedded file is wrong: {why}"
            ));
            None
        }
    };
    // How often a frame is due while the window is seen; none with animations off.
    let interval = animation.and_then(|a| a.frame_interval(reduce_motion, true));
    let every = interval.unwrap_or(boot_splash::FADE_STEP);
    let started = Instant::now();
    let mut fade: Option<Instant> = None;
    let mut buffer: Option<Buffer> = None;
    let mut rasterizer = Rasterizer::new();
    let mut pixels = Vec::new();
    let mut stats = FrameStats::default();
    let mut shown: Option<((u32, u32), u32)> = None;
    let mut last_draw = Instant::now()
        .checked_sub(every)
        .unwrap_or_else(Instant::now);
    loop {
        if fade.is_none() && (stop.asked() || state.closed) {
            // The preview has no app's window to fade into: it goes at once.
            if reduce_motion || !state.configured || !purpose.fades_on_close() {
                break;
            }
            fade = Some(Instant::now());
            state.frame_due = true;
        }
        let fade_left =
            fade.map(|since| boot_splash::crossfade_opacity(since.elapsed(), reduce_motion));
        if fade.is_some_and(|since| boot_splash::crossfade_done(since.elapsed(), reduce_motion)) {
            break;
        }
        let moving = fade.is_some() || interval.is_some();
        let draw = state.configured
            && free.load(Ordering::Acquire)
            && (state.dirty
                || (moving && state.frame_due && !state.suspended && last_draw.elapsed() >= every));
        if draw {
            let scale = state.scale.max(1);
            let dpi = 96 * scale;
            let logical = if state.asked.0 > 0 && state.asked.1 > 0 {
                state.asked
            } else {
                boot_splash::WINDOW_DIP
            };
            let view = (logical.0 * scale, logical.1 * scale);
            if shown.is_none() {
                super::session::log(&FrameStats::shown_line(
                    view,
                    dpi,
                    dark,
                    reduce_motion,
                    interval,
                ));
            }
            shown = Some((view, dpi));
            if buffer.as_ref().map(|b| b.size) != Some((view.0.max(1), view.1.max(1))) {
                buffer = None;
            }
            if buffer.is_none() {
                buffer = Some(Buffer::new(&shm, &qh, view, Arc::clone(&free))?);
            }
            let target = buffer.as_mut().expect("made above");
            let built = Instant::now();
            let frame = match animation {
                Some(animation) => {
                    let t = animation.time_at(started.elapsed(), reduce_motion);
                    animation.frame(t, view, dpi, dark)
                }
                None => Frame {
                    size: view,
                    dpi,
                    background: {
                        let argb = dsa_host_core::compositor::splash::background(dark);
                        [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8]
                    },
                    commands: Vec::new(),
                },
            };
            let build = built.elapsed();
            let drawn = Instant::now();
            rasterizer.draw_into(&frame, &mut pixels);
            // The band over the animation's top, at the height of a task window's title bar.
            let layout =
                boot_splash::layout(view, scaled(super::toplevel::CAPTION_AT_100, dpi), dpi)
                    .title_bar;
            state.band = Some(layout);
            let caption = CaptionState {
                hovered: state.hovered,
                pressed: state.pressed,
                maximized: false,
                active: state.active,
            };
            let key = (layout, caption, tone);
            if band_pixels.as_ref().map(|(at, _)| *at) != Some(key) {
                let title = match (layout.title_rect(), text.as_ref()) {
                    (Some((_, _, width, height)), Some(text)) => {
                        if title_text.as_ref().map(|(size, _)| *size) != Some((width, height)) {
                            let px = f64::from(scaled(TITLE_TEXT_AT_100, dpi));
                            title_text = text
                                .line(&title, px, Some(width))
                                .map(|line| ((width, height), place_text(&line, width, height)));
                        }
                        title_text.as_ref().map(|(_, coverage)| coverage.as_slice())
                    }
                    _ => None,
                };
                if robot.as_ref().map(|(side, _)| *side) != Some(layout.icon) {
                    robot = Some((layout.icon, purpose.band_icon(layout.icon, eyes)));
                }
                let icon = robot.as_ref().map(|(_, pixels)| pixels.as_slice());
                let painted = TitleBar::default().paint(
                    &layout,
                    dpi,
                    tone,
                    &caption,
                    BandArt {
                        icon,
                        title,
                        fill: None,
                    },
                );
                band_pixels = Some((key, painted));
            }
            if let Some((_, band)) = &band_pixels {
                draw_band_over(&mut pixels, band);
            }
            target.write(&pixels, fade_left.unwrap_or(1.0));
            stats.add(build, drawn.elapsed());
            surface.set_buffer_scale(scale as i32);
            surface.attach(Some(&target.buffer), 0, 0);
            surface.damage_buffer(0, 0, target.size.0 as i32, target.size.1 as i32);
            if moving {
                surface.frame(&qh, ());
                state.frame_due = false;
            }
            free.store(false, Ordering::Release);
            surface.commit();
            state.dirty = false;
            last_draw = Instant::now();
        }
        connection
            .flush()
            .map_err(|error| format!("the Wayland display went away: {error}"))?;
        // Woken by the desktop's events (a frame callback above all) or by the launch asking
        // the window to stop; on a timeout only when a fade step or a frame is due. While the
        // window cannot be seen, nothing wakes it until the desktop shows it again.
        let wait = wake_after(
            every,
            fade.is_some(),
            moving,
            state.frame_due,
            state.suspended,
        );
        if let Some(guard) = queue.prepare_read() {
            let woken = wait_for_events(guard.connection_fd().as_raw_fd(), stop, wait);
            if woken.display {
                let _ = guard.read();
            }
        }
        queue
            .dispatch_pending(&mut state)
            .map_err(|error| format!("a Wayland event could not be handled: {error}"))?;
        for action in std::mem::take(&mut state.actions) {
            match (action, seat.as_ref()) {
                (BandAction::Move(serial), Some(seat)) => toplevel._move(seat, serial),
                (BandAction::Menu(serial, x, y), Some(seat)) => {
                    toplevel.show_window_menu(seat, serial, x, y)
                }
                (BandAction::Minimize, _) => toplevel.set_minimized(),
                _ => {}
            }
        }
        if fade.is_some() {
            // The fade is stepped by time: a window that is not seen still goes.
            state.frame_due = true;
        }
    }
    drop(buffer);
    if let Some((view, dpi)) = shown {
        super::session::log(&stats.faded_line(view, dpi, started.elapsed()));
    }
    access.close(ACCESS_KEY);
    if let Some(device) = state.cursor_device.take() {
        device.destroy();
    }
    // `release` came with version 3 of the seat; before it, they go with the connection.
    if let Some(pointer) = state.pointer.take().filter(|p| p.version() >= 3) {
        pointer.release();
    }
    if let Some(touch) = state.touch.take().filter(|t| t.version() >= 3) {
        touch.release();
    }
    if let Some(keyboard) = state.keyboard.take().filter(|k| k.version() >= 3) {
        keyboard.release();
    }
    if let Some(decoration) = decoration {
        decoration.destroy();
    }
    toplevel.destroy();
    xdg.destroy();
    surface.destroy();
    let _ = connection.flush();
    Ok(())
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut State,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
    }
}

delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore ZxdgDecorationManagerV1);
delegate_noop!(State: ignore ZxdgToplevelDecorationV1);
delegate_noop!(State: ignore WpCursorShapeManagerV1);
delegate_noop!(State: ignore WpCursorShapeDeviceV1);

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut State,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<State>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        else {
            return;
        };
        if capabilities.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
            let pointer = seat.get_pointer(qh, ());
            if let Some(manager) = &state.cursor_shapes {
                state.cursor_device = Some(manager.get_pointer(&pointer, qh, ()));
            }
            state.pointer = Some(pointer);
        }
        if capabilities.contains(wl_seat::Capability::Touch) && state.touch.is_none() {
            state.touch = Some(seat.get_touch(qh, ()));
        }
        if state.escape_closes
            && capabilities.contains(wl_seat::Capability::Keyboard)
            && state.keyboard.is_none()
        {
            state.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for State {
    fn event(
        state: &mut State,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        // Esc closes the preview; the keymap's file is let go as it comes, as no other key
        // is read.
        if let wl_keyboard::Event::Key {
            key: KEY_ESC,
            state: WEnum::Value(wl_keyboard::KeyState::Pressed),
            ..
        } = event
        {
            state.closed = true;
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(
        state: &mut State,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                if let Some(device) = &state.cursor_device {
                    device.set_shape(serial, Shape::Default);
                }
                state.pointer_at = Some((surface_x, surface_y));
                state.hover(state.pointer_at);
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_at = Some((surface_x, surface_y));
                state.hover(state.pointer_at);
            }
            wl_pointer::Event::Leave { .. } => {
                state.pointer_at = None;
                state.hover(None);
                if state.pressed.take().is_some() {
                    state.dirty = true;
                }
            }
            wl_pointer::Event::Button {
                serial,
                button,
                state: WEnum::Value(pressed),
                ..
            } => {
                let Some(at) = state.pointer_at else {
                    return;
                };
                match (pressed, button) {
                    (wl_pointer::ButtonState::Pressed, BTN_LEFT) => state.press(serial, at, false),
                    (wl_pointer::ButtonState::Pressed, BTN_RIGHT) => state.press(serial, at, true),
                    (wl_pointer::ButtonState::Released, BTN_LEFT) => state.release(Some(at)),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlTouch, ()> for State {
    fn event(
        state: &mut State,
        _: &WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match event {
            wl_touch::Event::Down {
                serial, id, x, y, ..
            } if state.touch_at.is_none() => {
                state.touch_at = Some((id, (x, y)));
                state.hover(Some((x, y)));
                state.press(serial, (x, y), false);
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                if let Some((touch, at)) = state.touch_at.as_mut() {
                    if *touch == id {
                        *at = (x, y);
                        state.hover(Some((x, y)));
                    }
                }
            }
            wl_touch::Event::Up { id, .. } => {
                if let Some((touch, at)) = state.touch_at {
                    if touch == id {
                        state.touch_at = None;
                        state.release(Some(at));
                        state.hover(state.pointer_at);
                    }
                }
            }
            wl_touch::Event::Cancel => {
                state.touch_at = None;
                if state.pressed.take().is_some() {
                    state.dirty = true;
                }
                state.hover(state.pointer_at);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, Arc<AtomicBool>> for State {
    fn event(
        _: &mut State,
        _: &WlBuffer,
        event: wl_buffer::Event,
        free: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let wl_buffer::Event::Release = event {
            free.store(true, Ordering::Release);
        }
    }
}

impl Dispatch<WlSurface, ()> for State {
    fn event(
        state: &mut State,
        _: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let wl_surface::Event::PreferredBufferScale { factor } = event {
            let factor = factor.max(1) as u32;
            if factor != state.scale {
                state.scale = factor;
                state.dirty = true;
            }
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut State,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.frame_due = true;
        }
    }
}

impl Dispatch<XdgWmBase, ()> for State {
    fn event(
        _: &mut State,
        base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for State {
    fn event(
        state: &mut State,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.configured = true;
            state.dirty = true;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for State {
    fn event(
        state: &mut State,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let asked = (width.max(0) as u32, height.max(0) as u32);
                if asked != state.asked {
                    state.asked = asked;
                    state.dirty = true;
                }
                let has = |wanted: u32| {
                    states
                        .chunks_exact(4)
                        .any(|s| u32::from_ne_bytes([s[0], s[1], s[2], s[3]]) == wanted)
                };
                let suspended = has(SUSPENDED);
                let active = has(ACTIVATED);
                if active != state.active {
                    state.active = active;
                    state.dirty = true;
                }
                if state.suspended && !suspended {
                    state.frame_due = true;
                }
                state.suspended = suspended;
            }
            xdg_toplevel::Event::Close => state.closed = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: Duration = Duration::from_millis(16);

    #[test]
    fn fr7_boot_animation_hidden_window_wakes_nothing() {
        // Not seen at all: no wakeup for frames, whatever the animation would draw.
        assert_eq!(wake_after(EVERY, false, true, true, true), None);
        // Seen, but waiting for the desktop's frame callback, or with nothing moving
        // (animations off): no timeout either.
        assert_eq!(wake_after(EVERY, false, true, false, false), None);
        assert_eq!(wake_after(EVERY, false, false, true, false), None);
        // Seen with a frame due: at the animation's pace.
        assert_eq!(wake_after(EVERY, false, true, true, false), Some(EVERY));
        // The fade is stepped by time, seen or not.
        assert_eq!(wake_after(EVERY, true, true, false, true), Some(EVERY));
    }

    /// A pipe whose read end never becomes readable while the write end is kept: it stands
    /// in for a Wayland connection with nothing to say.
    fn quiet_display() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        // SAFETY: two fds for `pipe` to fill, owned from here on.
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) },
            0,
            "pipe2"
        );
        // SAFETY: the fds `pipe2` just made, which nothing else owns.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn fr7_waiting_window_wakes_once_when_the_launch_stops_it_and_not_before() {
        let (display, _keep) = quiet_display();
        let stop = Arc::new(Stop::new().expect("an eventfd"));
        // Nothing asked: nothing wakes the wait.
        assert_eq!(
            wait_for_events(display.as_raw_fd(), &stop, Some(Duration::ZERO)),
            Woken::default()
        );
        // The launch asks from another thread while the loop sleeps with no timeout: the wait
        // ends once, on the stop alone.
        let asker = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            asker.ask();
        });
        assert_eq!(
            wait_for_events(display.as_raw_fd(), &stop, None),
            Woken {
                display: false,
                stop: true,
            }
        );
        thread.join().unwrap();
        assert!(stop.asked());
        // Drained: it does not wake the loop again.
        assert_eq!(
            wait_for_events(display.as_raw_fd(), &stop, Some(Duration::ZERO)),
            Woken::default()
        );
    }

    #[test]
    fn fr17_boot_animation_preview_is_woken_only_by_the_desktop() {
        let (display, _keep) = quiet_display();
        let stop = Stop::never();
        assert_eq!(
            wait_for_events(display.as_raw_fd(), &stop, Some(Duration::ZERO)),
            Woken::default()
        );
        assert!(!stop.asked());
    }
}
