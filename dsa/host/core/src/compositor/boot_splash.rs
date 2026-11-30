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
//! names the window with [`crate::ui_text::caption::starting_android`].

use std::time::Duration;

use super::caption::{caption_tone, CaptionLayout, CaptionTone};
use crate::tasks::StatusBarAppearance;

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
pub const APP_WINDOW_WAIT: Duration = Duration::from_secs(20);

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
}
