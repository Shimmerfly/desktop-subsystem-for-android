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

/// How long the waiting window takes to fade out once the app's window is there.
pub const CROSSFADE: Duration = Duration::from_millis(250);

/// The step of the fade out: 60 a second, as smooth as the animation itself.
pub const FADE_STEP: Duration = Duration::from_millis(16);

/// The waiting window's client size in DIPs (pixels at 100 %): 16:9, landscape, so the boot
/// animation has the room a screen gives it.
pub const WINDOW_DIP: (u32, u32) = (640, 360);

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

/// The waiting window's client size in pixels on a monitor of `dpi` dots per inch.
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
}
