//! What an app's window shows while Android is still starting: the boot animation
//! ([`super::boot_animation`]) on the splash background of the user's theme, until the app's
//! window opens and the waiting window fades out over it.
//!
//! Every host draws the same thing with the same timing, so the rules live here once: how the
//! fade into the app ends, how large the window is, and when the app's window is there. The
//! frames themselves, and when one is due, are [`super::boot_animation`]'s. A host only
//! supplies its clock, the window's DPI, the theme and whether the user turned animations
//! off, and draws the frames with its own 2D API.
//!
//! The window's visible text is gone, but what it says to a screen reader is not: the host
//! names the window with [`SplashPurpose::accessible_name`].
//!
//! The same window also shows the animation on its own, opened from the settings app's About
//! page ([`SplashPurpose::Preview`]): Android is not started, the animation loops until the
//! user closes the window, and the program that shows it ends with it. What differs between
//! the two is [`SplashPurpose`]'s, so every host opens, names and closes the preview alike;
//! the size, the frames, the timing, the theme and the animations-off setting are the same
//! rules for both.

use std::time::Duration;

use dsa_transport::Connector;

use super::boot_animation::{BootAnimation, Frame};
use super::caption::{caption_tone, CaptionLayout, CaptionTone};
use crate::tasks::StatusBarAppearance;
use crate::ui_language::UiLanguage;

/// The argument that makes a host's window program show the boot animation on its own
/// ([`SplashPurpose::Preview`]) instead of an app: the settings apps start it with this.
pub const PREVIEW_ARGUMENT: &str = "--boot-animation";

/// Why the waiting window is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplashPurpose {
    /// An app waits for Android: the window stays until the app's window shows its first
    /// frame, then fades out over it.
    Launch,
    /// The boot animation on its own, from the settings app's About page: Android is not
    /// started, it loops until the user closes the window, and the program ends with it.
    Preview,
}

impl SplashPurpose {
    /// The purpose `args` (a window program's arguments, without the program) ask for.
    pub fn of(args: &[String]) -> SplashPurpose {
        if args.iter().any(|arg| arg == PREVIEW_ARGUMENT) {
            SplashPurpose::Preview
        } else {
            SplashPurpose::Launch
        }
    }

    /// Whether the window waits for Android, which is started when it is not running.
    pub fn starts_android(self) -> bool {
        self == SplashPurpose::Launch
    }

    /// Whether closing the window fades it out. The fade blends the window into the app's
    /// window under it; the preview has none, so it goes at once, as any window does.
    pub fn fades_on_close(self) -> bool {
        self == SplashPurpose::Launch
    }

    /// Whether Esc closes the window. The waiting window is not the user's to dismiss while
    /// the app opens; the preview is a window the user opened to look at, and closes like a
    /// dialog.
    pub fn closes_on_escape(self) -> bool {
        self == SplashPurpose::Preview
    }

    /// The window's title, which its band, the taskbar or dock and the window switcher show,
    /// in `language`: that Android is starting while an app waits, the animation's name for
    /// the preview. The waiting window closes when the app's own window opens, so it does not
    /// name the app it was opened for.
    pub fn title(self, language: UiLanguage) -> &'static str {
        match self {
            SplashPurpose::Launch => crate::ui_text::caption::starting_android_title(language),
            SplashPurpose::Preview => crate::ui_text::caption::boot_animation_preview(language),
        }
    }

    /// The taskbar or Dock item the window stands on. For both purposes it is the waiting
    /// window's own item, never the app's: the window shows the robot head, and the app's
    /// button appears beside it when the app's window opens.
    pub fn taskbar_item(self) -> TaskbarItem<'static> {
        TaskbarItem::BootSplash
    }

    /// The icon of the band's icon cell, `side` pixels square (the layout's
    /// [`CaptionLayout::icon`], the size a task window's app icon has at that DPI), as rows of
    /// premultiplied BGRA pixels: the green robot head, its eyes in the band's `background`.
    /// The same for both purposes, as the preview shows the waiting window.
    pub fn band_icon(self, side: u32, background: [u8; 3]) -> Vec<u8> {
        super::robot_head::paint(side, Some(background))
    }
}

/// The name the waiting window's taskbar item is told apart by: one word, which no Android
/// package can be (a package has at least two parts), so it never matches an app's.
pub const BOOT_SPLASH_ITEM: &str = "BootSplash";

/// Which taskbar or Dock item a window stands on. A host turns [`TaskbarItem::name`] into its
/// own identity the way it does for an app (Windows' AppUserModelID, a Linux desktop's app ID),
/// so the waiting window gets an item of its own with the robot head, apart from the app's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarItem<'a> {
    /// The app of this package: its windows share one item with the app's icon.
    App(&'a str),
    /// The waiting window's own item.
    BootSplash,
}

impl TaskbarItem<'_> {
    /// The name the host builds the item's identity from: the package, or
    /// [`BOOT_SPLASH_ITEM`].
    pub fn name(&self) -> &str {
        match self {
            TaskbarItem::App(package) => package,
            TaskbarItem::BootSplash => BOOT_SPLASH_ITEM,
        }
    }
}

/// The sides of the robot icons a host that keeps an icon as images (the Dock, a desktop's
/// icon theme) is given, from the smallest list entry to the largest Retina Dock icon.
pub const SHELL_ICON_SIDES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];

impl SplashPurpose {
    /// What the window says of itself to a screen reader in `language`: that Android is
    /// starting, or, for the preview, which starts nothing, the animation's name.
    pub fn accessible_name(self, language: UiLanguage) -> &'static str {
        match self {
            SplashPurpose::Launch => crate::ui_text::caption::starting_android(language),
            SplashPurpose::Preview => crate::ui_text::caption::boot_animation_preview(language),
        }
    }
}

/// Readies Android for a waiting window opened for `purpose`, then has `waiting` show it when
/// it has to wait. For a launch, the service at `api` is asked to start the user's Android when
/// it is stopped, and this waits at most `timeout` for it on a watch of the status; `waiting` is
/// called once when it has to wait. The preview starts nothing and asks the service nothing:
/// `waiting` is called at once and `api` is never connected.
pub fn ready_android(
    purpose: SplashPurpose,
    api: &mut dyn Connector,
    build: &str,
    timeout: Duration,
    mut waiting: impl FnMut(),
) -> Result<(), String> {
    if !purpose.starts_android() {
        waiting();
        return Ok(());
    }
    crate::host_api::ensure_android_for_app(api, build, timeout, waiting)
}

/// The frame a waiting window shows first, for either purpose: the animation's frame at the
/// moment the window opens, which is also the frame that stands still with animations off.
pub fn first_frame(
    animation: &BootAnimation,
    view: (u32, u32),
    dpi: u32,
    dark: bool,
    reduce_motion: bool,
) -> Frame {
    animation.frame(
        animation.time_at(Duration::ZERO, reduce_motion),
        view,
        dpi,
        dark,
    )
}

/// How long the waiting window takes to fade out once the app's window is there.
pub const CROSSFADE: Duration = Duration::from_millis(250);

/// The step of the fade out: 60 a second, as smooth as the animation itself.
pub const FADE_STEP: Duration = Duration::from_millis(16);

/// The waiting window's size in DIPs (pixels at 100 %): 16:9, landscape, so the boot
/// animation has the room a screen gives it. It is the whole window, its title bar band
/// included: the window has no title bar above the animation, only a band drawn over it.
pub const WINDOW_DIP: (u32, u32) = (640, 360);

/// Where the waiting window's parts are, in its pixels.
///
/// The boot animation covers the whole window from its top edge, so its centre is the
/// window's centre, and the title bar is a band drawn over its top, as a task window's app
/// runs under its integrated title bar: the app's icon and name at the left, minimize and
/// close at the right. The window cannot be maximized or resized, so the band has no maximize
/// button and no resize edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplashLayout {
    /// The view the animation's frames are built for, from the window's top left corner.
    pub view: (u32, u32),
    /// The title bar band over the animation's top.
    pub title_bar: CaptionLayout,
}

impl SplashLayout {
    /// Where the animation's centre is, in the window's pixels.
    pub fn centre(&self) -> (f64, f64) {
        (f64::from(self.view.0) / 2.0, f64::from(self.view.1) / 2.0)
    }
}

/// The layout of a waiting window of `window` pixels on a monitor of `dpi`, whose title bar
/// is `title_bar_height` pixels high: the height the platform gives a task window's title bar
/// at that DPI, so the band is the band a task window has. A band taller than the window is
/// cut to it.
pub fn layout(window: (u32, u32), title_bar_height: u32, dpi: u32) -> SplashLayout {
    SplashLayout {
        view: window,
        title_bar: CaptionLayout::new(window.0, title_bar_height.min(window.1), dpi, 0)
            .without_maximize(),
    }
}

/// The tone of the band's glyphs, name and buttons over the animation's `background`: dark
/// over the light theme's background, light over the dark one's, as over a task window's band
/// filled with that color.
pub fn title_bar_tone(background: [u8; 3]) -> CaptionTone {
    let [r, g, b] = background;
    let argb = 0xFF00_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
    caption_tone(StatusBarAppearance::Unspecified, argb)
}

/// The animation's background in the user's theme, which the band's glyphs stand on.
pub fn background(dark: bool) -> [u8; 3] {
    match super::boot_animation::embedded() {
        Ok(animation) => animation.background(dark),
        Err(_) => {
            let argb = super::splash::background(dark);
            [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8]
        }
    }
}

/// How much of the waiting window is still seen, `since` the app's window opened: from 1 to
/// 0 over [`CROSSFADE`], easing out (fast at first, gentle at the end). With animations
/// turned off it is gone at once.
pub fn crossfade_opacity(since: Duration, reduce_motion: bool) -> f32 {
    if reduce_motion || since >= CROSSFADE {
        return 0.0;
    }
    let t = since.as_secs_f32() / CROSSFADE.as_secs_f32();
    let eased = 1.0 - (1.0 - t) * (1.0 - t);
    (1.0 - eased).clamp(0.0, 1.0)
}

/// Whether the fade into the app has finished, so the waiting window can go and nothing of
/// it is drawn again.
pub fn crossfade_done(since: Duration, reduce_motion: bool) -> bool {
    crossfade_opacity(since, reduce_motion) <= 0.0
}

/// The waiting window's size in pixels on a monitor of `dpi` dots per inch, its title bar
/// band included.
pub fn window_size(dpi: u32) -> (u32, u32) {
    let dpi = dpi.max(96);
    (WINDOW_DIP.0 * dpi / 96, WINDOW_DIP.1 * dpi / 96)
}

/// How long the starting window waits for the app's window after Android is ready before it
/// fades out anyway: an app that never opens a window must not leave the logo on the screen.
pub const APP_WINDOW_WAIT: Duration = Duration::from_secs(60);

/// Watches the tasks for the app's first frame, for a host whose starting window lives in
/// another process than the app's window: it fades out once a task of `package` has frames,
/// which is when the app's window shows its first frame.
#[derive(Debug, Clone)]
pub struct AppWindowWait {
    package: String,
    tasks: Vec<i32>,
    shown: bool,
}

impl AppWindowWait {
    /// Starts from the tasks there are (`tasks`) and the tasks whose frames are placed
    /// (`frames`): an app that already shows a window counts as shown.
    pub fn new(
        package: &str,
        tasks: &[crate::tasks::Task],
        frames: &[(i32, u32)],
    ) -> AppWindowWait {
        let mut wait = AppWindowWait {
            package: package.to_string(),
            tasks: Vec::new(),
            shown: false,
        };
        for task in tasks {
            wait.see(&crate::tasks::TaskEvent::Updated(task.clone()));
        }
        for &(task_id, display_id) in frames {
            wait.see(&crate::tasks::TaskEvent::Frames {
                task_id,
                display_id,
            });
        }
        wait
    }

    /// Takes one task event; returns whether the app's window now shows a frame.
    pub fn see(&mut self, event: &crate::tasks::TaskEvent) -> bool {
        use crate::tasks::TaskEvent;
        match event {
            TaskEvent::Updated(task) if task.package_name == self.package => {
                if !self.tasks.contains(&task.task_id) {
                    self.tasks.push(task.task_id);
                }
            }
            TaskEvent::Removed { task_id } => self.tasks.retain(|id| id != task_id),
            TaskEvent::Frames { task_id, .. } if self.tasks.contains(task_id) => {
                self.shown = true;
            }
            _ => {}
        }
        self.shown
    }

    /// Whether the app's window shows a frame.
    pub fn shown(&self) -> bool {
        self.shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(task_id: i32, package: &str) -> crate::tasks::Task {
        crate::tasks::Task {
            task_id,
            package_name: package.into(),
            ..Default::default()
        }
    }

    #[test]
    fn fr7_boot_splash_fades_only_when_the_apps_window_shows_a_frame() {
        use crate::tasks::TaskEvent;
        let mut wait = AppWindowWait::new("com.example.notes", &[task(3, "other.app")], &[(3, 0)]);
        assert!(!wait.shown());
        // Another app's frames and the app's task without frames are not enough.
        assert!(!wait.see(&TaskEvent::Frames {
            task_id: 3,
            display_id: 1
        }));
        assert!(!wait.see(&TaskEvent::Updated(task(7, "com.example.notes"))));
        assert!(wait.see(&TaskEvent::Frames {
            task_id: 7,
            display_id: 2
        }));
        // An app that already shows a window counts as shown from the start.
        let open = AppWindowWait::new(
            "com.example.notes",
            &[task(7, "com.example.notes")],
            &[(7, 2)],
        );
        assert!(open.shown());
        // A task that ended before its frames came does not count.
        let mut gone = AppWindowWait::new("com.example.notes", &[], &[]);
        gone.see(&TaskEvent::Updated(task(9, "com.example.notes")));
        gone.see(&TaskEvent::Removed { task_id: 9 });
        assert!(!gone.see(&TaskEvent::Frames {
            task_id: 9,
            display_id: 1
        }));
        assert!(APP_WINDOW_WAIT >= Duration::from_secs(5));
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn fr7_boot_animation_fade_ends_with_nothing_left_to_draw() {
        assert_eq!(crossfade_opacity(ms(0), false), 1.0);
        let mid = crossfade_opacity(ms(125), false);
        assert!(mid > 0.0 && mid < 0.5, "eases out: {mid}");
        assert_eq!(crossfade_opacity(CROSSFADE, false), 0.0);
        assert_eq!(crossfade_opacity(ms(10_000), false), 0.0);
        assert!(!crossfade_done(ms(100), false));
        assert!(crossfade_done(CROSSFADE, false));
        let mut last = 1.0;
        for t in 0..=250 {
            let now = crossfade_opacity(ms(t), false);
            assert!(now <= last);
            last = now;
        }
        // With animations off the window goes at once.
        assert_eq!(crossfade_opacity(ms(0), true), 0.0);
        assert!(crossfade_done(ms(0), true));
        assert!(FADE_STEP < CROSSFADE);
    }

    #[test]
    fn fr7_boot_splash_window_is_sized_for_its_dpi() {
        assert_eq!(window_size(96), (640, 360));
        assert_eq!(window_size(120), (800, 450));
        assert_eq!(window_size(192), (1280, 720));
        assert_eq!(window_size(72), (640, 360));
        // 16:9 at every scale.
        for dpi in [96, 120, 144, 168, 192, 240] {
            let (w, h) = window_size(dpi);
            assert_eq!(w * 9, h * 16, "{dpi}");
        }
    }

    #[test]
    fn fr7_boot_splash_animation_fills_the_whole_window_and_is_centred_on_it() {
        use crate::compositor::boot_animation;
        for dpi in [96, 120, 144, 192] {
            let window = window_size(dpi);
            let band = crate::compositor::caption::scaled(32, dpi);
            let layout = layout(window, band, dpi);
            // The animation starts at the window's top edge, under the band, so its view is
            // the whole window and its centre the window's centre.
            assert_eq!(layout.view, window, "{dpi}");
            assert_eq!(
                layout.centre(),
                (f64::from(window.0) / 2.0, f64::from(window.1) / 2.0),
                "{dpi}"
            );
            let animation = boot_animation::embedded().expect("the embedded animation parses");
            let frame = animation.frame(0.0, layout.view, dpi, false);
            assert_eq!(frame.size, window, "{dpi}");
        }
    }

    #[test]
    fn fr7_boot_splash_title_bar_is_a_task_windows_band_with_minimize_and_close() {
        use crate::compositor::caption::{CaptionButton, CaptionHit, CaptionLayout};
        let dpi = 144;
        let window = window_size(dpi);
        let height = 45;
        let band = layout(window, height, dpi).title_bar;
        // As high as the task window's band the platform gives at that DPI, as wide as the
        // window, with the same icon, name and button metrics.
        let task = CaptionLayout::new(window.0, height, dpi, 0);
        assert_eq!(band.height, height);
        assert_eq!(band.width, window.0);
        assert_eq!(band.button_width, task.button_width);
        assert_eq!(band.icon_rect(), task.icon_rect());
        // Minimize and close only, close at the right end; no maximize, no resize edge.
        assert_eq!(band.buttons(), &CaptionButton::WITHOUT_MAXIMIZE);
        assert_eq!(band.resize_border, 0);
        let close = band.button_rect(CaptionButton::Close);
        assert_eq!(close.0 + close.2 as i32, window.0 as i32);
        let minimize = band.button_rect(CaptionButton::Minimize);
        assert_eq!(minimize.0 + minimize.2 as i32, close.0);
        assert_eq!(band.button_rect(CaptionButton::Maximize).2, 0);
        assert_eq!(band.buttons_left(), minimize.0);
        assert_eq!(
            band.hit(minimize.0 + 1, 1),
            CaptionHit::Button(CaptionButton::Minimize)
        );
        assert_eq!(
            band.hit(close.0 + 1, 0),
            CaptionHit::Button(CaptionButton::Close)
        );
        // Where a task window's minimize button stands, the band drags the window.
        let (task_minimize, ..) = task.button_rect(CaptionButton::Minimize);
        assert_eq!(
            band.hit(task_minimize + 1, height as i32 / 2),
            CaptionHit::Caption
        );
        // The name runs on to the minimize button.
        let (title_left, _, title_width, _) = band.title_rect().expect("room for the name");
        assert!(title_left + title_width as i32 > task.buttons_left());
        // Below the band is the animation.
        assert_eq!(band.hit(10, height as i32), CaptionHit::Client);
        // A band never runs past a tiny window.
        assert_eq!(layout((200, 20), height, dpi).title_bar.height, 20);
    }

    #[test]
    fn fr7_boot_splash_title_bar_glyphs_stand_out_on_the_animations_background() {
        use crate::compositor::caption::{paint_title_bar, CaptionPalette, CaptionState};
        use crate::compositor::caption::{CaptionTone, TitleBarContent};
        assert_eq!(title_bar_tone(background(false)), CaptionTone::DarkGlyphs);
        assert_eq!(title_bar_tone(background(true)), CaptionTone::LightGlyphs);
        // The band paints only minimize and close: its strip is two buttons wide.
        let dpi = 96;
        let band = layout(window_size(dpi), 32, dpi).title_bar;
        let pixels = paint_title_bar(
            &band,
            dpi,
            &CaptionPalette::of(title_bar_tone(background(true))),
            &CaptionState {
                active: true,
                ..CaptionState::default()
            },
            &TitleBarContent::default(),
        );
        assert_eq!(pixels.len(), (band.width * band.height * 4) as usize);
        let width = band.width as usize;
        let lit = |left: i32| {
            let mut any = false;
            for y in 0..band.height as usize {
                for x in left as usize..left as usize + band.button_width as usize {
                    any |= pixels[(y * width + x) * 4 + 3] > 0;
                }
            }
            any
        };
        assert!(lit(band.buttons_left()));
        assert!(lit(band.buttons_left() + band.button_width as i32));
        // Nothing where a maximize button would stand.
        assert!(!lit(band.buttons_left() - band.button_width as i32));
    }

    /// A local API that records every connection asked of it, and refuses each: a request
    /// to the service cannot be made without one.
    #[derive(Default)]
    struct RecordingApi {
        connections: usize,
    }

    impl Connector for RecordingApi {
        fn connect(
            &mut self,
            _: Duration,
        ) -> Result<Box<dyn dsa_transport::Connection>, dsa_transport::TransportError> {
            self.connections += 1;
            Err(dsa_transport::TransportError::Closed)
        }
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn fr17_boot_animation_preview_asks_the_local_api_for_nothing() {
        let purpose = SplashPurpose::of(&args(&[PREVIEW_ARGUMENT]));
        assert_eq!(purpose, SplashPurpose::Preview);
        let mut api = RecordingApi::default();
        let mut shown = 0;
        let ready = ready_android(purpose, &mut api, "test", ms(1000), || shown += 1);
        assert_eq!(ready, Ok(()));
        assert_eq!(shown, 1, "the preview's window opens at once");
        assert_eq!(
            api.connections, 0,
            "the preview asked the service for something"
        );
        // A launch asks the service to start Android, through the same function.
        let launch = SplashPurpose::of(&args(&["--package", "com.example.notes"]));
        assert_eq!(launch, SplashPurpose::Launch);
        let mut api = RecordingApi::default();
        let ready = ready_android(launch, &mut api, "test", ms(1000), || {});
        assert!(ready.is_err());
        assert!(
            api.connections > 0,
            "a launch must ask the service for Android"
        );
    }

    #[test]
    fn fr17_boot_animation_preview_shows_the_waiting_windows_animation_and_first_frame() {
        use crate::compositor::boot_animation;
        // One animation, the embedded file: the preview has no data of its own.
        let animation = boot_animation::embedded().expect("the embedded animation parses");
        let again = boot_animation::embedded().expect("the embedded animation parses");
        assert!(std::ptr::eq(animation, again));
        for dpi in [96, 144, 192] {
            let view = layout(window_size(dpi), 32, dpi).view;
            for dark in [false, true] {
                for reduce_motion in [false, true] {
                    let first = first_frame(animation, view, dpi, dark, reduce_motion);
                    // The frame the waiting window draws when it opens, as it builds it.
                    let t = animation.time_at(Duration::ZERO, reduce_motion);
                    assert_eq!(first, animation.frame(t, view, dpi, dark));
                    assert_eq!(first.size, window_size(dpi));
                    assert_eq!(first.background, background(dark));
                }
            }
        }
        // With animations off the first frame stands still, and no frame clock runs.
        assert!(animation.frame_interval(true, true).is_none());
        // The same window rules: it opens at the waiting window's size for its DPI.
        assert_eq!(window_size(144), (960, 540));
    }

    #[test]
    fn fr17_boot_animation_preview_loops_until_the_user_closes_it() {
        let animation = crate::compositor::boot_animation::embedded().expect("parses");
        let turn = animation.loop_length();
        // A turn later it shows the same moment again: it loops rather than ends.
        let later = turn * 3 + ms(400);
        let a = animation.time_at(ms(400), false);
        let b = animation.time_at(later, false);
        assert!((a - b).abs() < 1e-6, "{a} {b}");
        // Shown, it keeps asking for frames; nothing in it ends the window.
        assert!(animation.frame_interval(false, true).is_some());
        // The user closes it with the close button or Esc, and it goes at once.
        let preview = SplashPurpose::Preview;
        assert!(preview.closes_on_escape());
        assert!(!preview.fades_on_close());
        assert!(!preview.starts_android());
        // The waiting window of a launch keeps its fade, and Esc does not dismiss it.
        let launch = SplashPurpose::Launch;
        assert!(launch.fades_on_close());
        assert!(!launch.closes_on_escape());
        assert!(launch.starts_android());
    }

    #[test]
    fn fr17_boot_animation_preview_is_titled_for_itself_and_says_android_does_not_start() {
        for language in UiLanguage::ALL {
            let title = SplashPurpose::Preview.title(language);
            assert!(!title.trim().is_empty(), "{language:?}");
            assert_eq!(
                SplashPurpose::Preview.accessible_name(language),
                title,
                "{language:?}"
            );
            // A screen reader is not told that Android starts: the preview starts nothing.
            assert_ne!(
                SplashPurpose::Preview.accessible_name(language),
                crate::ui_text::caption::starting_android(language)
            );
            // A launch is titled that Android starts, not with the app's name, and says so.
            assert_eq!(
                SplashPurpose::Launch.title(language),
                crate::ui_text::caption::starting_android_title(language)
            );
            assert_ne!(
                SplashPurpose::Launch.title(language),
                SplashPurpose::Preview.title(language)
            );
            assert_eq!(
                SplashPurpose::Launch.accessible_name(language),
                crate::ui_text::caption::starting_android(language)
            );
        }
    }

    #[test]
    fn fr7_boot_splash_shows_the_android_robot_and_title_in_every_language() {
        use crate::compositor::caption::{
            paint_title_bar, CaptionLayout, CaptionPalette, CaptionState, TitleBarContent,
        };
        use crate::compositor::robot_head::{self, GREEN_RGB};
        let [r, g, b] = GREEN_RGB;
        assert_eq!([r, g, b], [0x2E, 0x9E, 0x62]);
        for dpi in [96, 120, 144, 192] {
            let band = layout(window_size(dpi), 32 * dpi / 96, dpi).title_bar;
            // The icon has the size and place a task window's app icon has in its band.
            let task = CaptionLayout::new(band.width, band.height, dpi, 0);
            assert_eq!(band.icon_rect(), task.icon_rect(), "{dpi}");
            let side = band.icon;
            for dark in [false, true] {
                let ground = background(dark);
                for purpose in [SplashPurpose::Launch, SplashPurpose::Preview] {
                    // The band's icon is the robot head drawn from core's geometry at the
                    // window's DPI, its eyes in the band's background.
                    let icon = purpose.band_icon(side, ground);
                    assert_eq!(icon, robot_head::paint(side, Some(ground)), "{dpi}");
                    let face = robot_head::HEAD.coverage(side, side / 2, side * 13 / 24);
                    assert_eq!(face, (1.0, 0.0));
                    let at = (((side * 13 / 24) * side + side / 2) * 4) as usize;
                    assert_eq!(&icon[at..at + 4], &[b, g, r, 255], "{dpi}");
                }
                // Drawn in the band where a task window draws its app's icon.
                let icon = SplashPurpose::Launch.band_icon(side, ground);
                let pixels = paint_title_bar(
                    &band,
                    dpi,
                    &CaptionPalette::of(title_bar_tone(ground)),
                    &CaptionState {
                        active: true,
                        ..CaptionState::default()
                    },
                    &TitleBarContent {
                        icon: Some(&icon),
                        ..TitleBarContent::default()
                    },
                );
                let (left, top, ..) = band.icon_rect().expect("room for the icon");
                let (x, y) = (left as u32 + side / 2, top as u32 + side * 13 / 24);
                let at = ((y * band.width + x) * 4) as usize;
                assert_eq!(&pixels[at..at + 4], &[b, g, r, 255], "{dpi}");
            }
        }
        // The title says that Android starts, in every interface language, and it is no
        // longer the app's name.
        for language in UiLanguage::ALL {
            let title = SplashPurpose::Launch.title(language);
            assert!(!title.trim().is_empty(), "{language:?}");
            assert!(title.contains("Android"), "{language:?}: {title}");
            assert!(!title.contains(char::from_u32(0x2014).unwrap()));
            if language != UiLanguage::English {
                assert_ne!(title, SplashPurpose::Launch.title(UiLanguage::English));
            }
        }
        assert_eq!(
            SplashPurpose::Launch.title(UiLanguage::Korean),
            "Android 시작 중"
        );
        // The waiting window stands on a taskbar item of its own, never the app's.
        for purpose in [SplashPurpose::Launch, SplashPurpose::Preview] {
            let item = purpose.taskbar_item();
            assert_eq!(item, TaskbarItem::BootSplash);
            for package in ["com.example.notes", "android", "BootSplash.app"] {
                assert_ne!(item, TaskbarItem::App(package));
                assert_ne!(item.name(), TaskbarItem::App(package).name());
            }
            assert!(!crate::compositor::window_hosts::is_valid_package(
                item.name()
            ));
        }
    }
}
