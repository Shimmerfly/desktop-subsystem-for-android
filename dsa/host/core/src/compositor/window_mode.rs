//! How a task window is shown: as an ordinary window, filling its monitor, or as a small
//! picture-in-picture window above the others.
//!
//! The app decides first: a task whose app asks to fill the screen gets a window that fills
//! its monitor when the user's setting for that kind of request says the whole screen, or keeps
//! its window when it says inside the window ([`crate::app_windows::full_screen_place`]), and a
//! task in picture-in-picture a small window that stays on top. The user's F11 then turns full
//! screen on or off over that, until the app asks for something else. [`ModeState`] holds one
//! window's side of this; the window host carries out the mode it returns. It names no window
//! system.
//!
//! A window that fills its monitor has no title bar. Where the user's settings for the app turn
//! the top edge reveal on, it shows one while the pointer is at the monitor's top edge
//! ([`caption_revealed`], [`pointer_reveals_caption`]); off, the default, the pointer never
//! brings it out, because in a game the pointer reaches the top all the time. The keyboard
//! brings it out either way (Alt pressed and released), so minimize and close stay in reach.
//!
//! A window that changes mode still changes size only together with a frame of the new size:
//! the size of the monitor (or of the small window) is proposed like any other, the guest is
//! asked for it, and the window takes it when the app has drawn a frame of it.

/// How a task's window is shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum WindowMode {
    /// An ordinary window with a title bar.
    #[default]
    Normal,
    /// Covers its whole monitor with no title bar; Alt brings the bar out, and so does the
    /// pointer at the top edge where the user turned that on.
    Fullscreen,
    /// A small window that stays above the others.
    PictureInPicture,
    /// The window shows an app overlay window, not a task: no border, no title bar and no
    /// close button, above the others, see-through where the app drew nothing, and placed by
    /// [`super::overlay_windows`]. Only a window that opened for an overlay has it, and it
    /// never leaves it.
    Overlay,
}

impl WindowMode {
    /// The mode a task's window takes: `fullscreen` when the app asks to fill the screen and
    /// the user's setting puts that on the whole screen.
    pub fn of(fullscreen: bool, picture_in_picture: bool) -> WindowMode {
        if picture_in_picture {
            WindowMode::PictureInPicture
        } else if fullscreen {
            WindowMode::Fullscreen
        } else {
            WindowMode::Normal
        }
    }
}

/// One window's mode: what the app asked for, and the user's F11 over it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModeState {
    app: WindowMode,
    /// What the user's last F11 chose (`true` for full screen) since the app last asked.
    user_fullscreen: Option<bool>,
}

impl ModeState {
    pub fn new() -> ModeState {
        ModeState::default()
    }

    /// The mode the window is shown in.
    pub fn effective(&self) -> WindowMode {
        match self.user_fullscreen {
            Some(true) => WindowMode::Fullscreen,
            Some(false) if self.app == WindowMode::Fullscreen => WindowMode::Normal,
            Some(false) | None => self.app,
        }
    }

    /// The app asks for `mode`. A new request ends what the user chose with F11; the same
    /// request again leaves it. Returns the mode the window is shown in now.
    pub fn app_asks(&mut self, mode: WindowMode) -> WindowMode {
        if mode != self.app {
            self.app = mode;
            self.user_fullscreen = None;
        }
        self.effective()
    }

    /// The user pressed F11: a window in full screen leaves it, any other fills its monitor.
    /// Returns the mode the window is shown in now.
    pub fn toggle_fullscreen(&mut self) -> WindowMode {
        self.user_fullscreen = Some(self.effective() != WindowMode::Fullscreen);
        self.effective()
    }
}

/// How far below a full screen window's top edge the pointer brings its title bar out, in
/// pixels at `dpi`: the top two rows at 100%, so a pointer pushed against the top of the
/// monitor always reaches it.
pub fn reveal_edge(dpi: u32) -> i32 {
    (2 * dpi.max(96) / 96) as i32
}

/// Whether a window that fills its monitor shows its title bar, with the pointer at `pointer_y`
/// (client pixels from its top; `None` while the pointer is not over the window), the bar's
/// band `band` pixels high and the window at `dpi`. It comes out when the pointer reaches the
/// top edge, and stays while the pointer is over the band, so its buttons can be pressed; it
/// hides once the pointer goes below the band or leaves the window. `shown` is whether it
/// shows now.
pub fn caption_revealed(shown: bool, pointer_y: Option<i32>, band: u32, dpi: u32) -> bool {
    match pointer_y {
        None => false,
        Some(y) if y < reveal_edge(dpi) => true,
        Some(y) => shown && y < band as i32,
    }
}

/// Whether the pointer keeps a full screen window's title bar out, as [`caption_revealed`]
/// says, when the user's settings for the app turn the top edge reveal on (`top_edge_reveal`,
/// [`crate::app_windows::top_edge_reveals`]). Off, the pointer never brings the bar out, and
/// takes away one it brought out before the setting was turned off; a bar the keyboard brought
/// out is the keyboard's to take away, and the window does not ask this for it.
pub fn pointer_reveals_caption(
    top_edge_reveal: bool,
    shown: bool,
    pointer_y: Option<i32>,
    band: u32,
    dpi: u32,
) -> bool {
    top_edge_reveal && caption_revealed(shown, pointer_y, band, dpi)
}

/// Whether a window shown in `mode` may draw its title bar now: always where it has one, and
/// in a window that fills its monitor only while the bar is brought out (`revealed`, by the
/// pointer where the setting allows it, or by the keyboard). Everything else that would draw
/// the bar (a new title, tone or band colour from the app's frames, the window's activation,
/// the app's own title bar controls) waits while it is hidden, whatever way the window came
/// to fill its monitor: F11, or the app asking for it as its window opens, before its first
/// frame. An overlay window has no title bar.
pub fn caption_on_screen(mode: WindowMode, revealed: bool) -> bool {
    match mode {
        WindowMode::Normal | WindowMode::PictureInPicture => true,
        WindowMode::Fullscreen => revealed,
        WindowMode::Overlay => false,
    }
}

/// Where a picture-in-picture window of a task `task` pixels in size goes on a work area of
/// `work` (left, top, right, bottom): a quarter of the work area's width at most, a third of
/// its height, the task's shape kept, and `margin` pixels from its bottom right corner. A task
/// smaller than that keeps its size. Returns the client area's left, top, width and height.
pub fn picture_in_picture_place(
    task: (u32, u32),
    work: (i32, i32, i32, i32),
    margin: i32,
) -> (i32, i32, u32, u32) {
    let (left, top, right, bottom) = work;
    let area_width = (right - left).max(1) as u32;
    let area_height = (bottom - top).max(1) as u32;
    let bound = ((area_width / 4).max(1), (area_height / 3).max(1));
    let (width, height) = super::task_windows::fit_within(task, bound);
    let x = (right - margin - width as i32).max(left);
    let y = (bottom - margin - height as i32).max(top);
    (x, y, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr30_an_app_that_fills_the_screen_gets_a_window_that_fills_its_monitor() {
        let mut mode = ModeState::new();
        assert_eq!(mode.effective(), WindowMode::Normal);
        assert_eq!(
            mode.app_asks(WindowMode::of(true, false)),
            WindowMode::Fullscreen
        );
        assert_eq!(
            mode.app_asks(WindowMode::of(false, false)),
            WindowMode::Normal
        );
    }

    #[test]
    fn fr30_f11_turns_full_screen_on_and_off_over_what_the_app_asked() {
        let mut mode = ModeState::new();
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Fullscreen);
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Normal);
        // An app in full screen leaves it for the user's F11, and the same request again does
        // not take it back.
        mode.app_asks(WindowMode::Fullscreen);
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Normal);
        assert_eq!(mode.app_asks(WindowMode::Fullscreen), WindowMode::Normal);
        // A new request from the app ends the user's choice.
        assert_eq!(mode.app_asks(WindowMode::Normal), WindowMode::Normal);
        assert_eq!(
            mode.app_asks(WindowMode::Fullscreen),
            WindowMode::Fullscreen
        );
    }

    #[test]
    fn fr30_f11_toggles_whole_screen_full_screen_whatever_the_setting() {
        // An app whose full screen the setting keeps inside its window: its window is an
        // ordinary one, and F11 still fills the monitor and comes back.
        let mut mode = ModeState::new();
        assert_eq!(
            mode.app_asks(WindowMode::of(false, false)),
            WindowMode::Normal
        );
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Fullscreen);
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Normal);
        // One the setting puts on the whole screen leaves it with F11.
        assert_eq!(
            mode.app_asks(WindowMode::of(true, false)),
            WindowMode::Fullscreen
        );
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Normal);
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Fullscreen);
    }

    #[test]
    fn fr30_the_caption_appears_at_the_top_edge_in_full_screen() {
        let band = 32;
        // Hidden while the pointer is in the app.
        assert!(!caption_revealed(false, Some(400), band, 96));
        assert!(!caption_revealed(false, Some(10), band, 96));
        // The top edge brings it out, at every scale.
        assert!(caption_revealed(false, Some(0), band, 96));
        assert!(caption_revealed(false, Some(1), band, 96));
        assert!(!caption_revealed(false, Some(2), band, 96));
        assert!(caption_revealed(false, Some(3), band * 2, 192));
        // It stays while the pointer is over the band, so minimize and close can be pressed.
        assert!(caption_revealed(true, Some(20), band, 96));
        assert!(caption_revealed(true, Some(31), band, 96));
        // It hides below the band and when the pointer leaves the window.
        assert!(!caption_revealed(true, Some(32), band, 96));
        assert!(!caption_revealed(true, None, band, 96));
    }

    #[test]
    fn fr30_the_pointer_at_the_top_edge_shows_nothing_unless_the_setting_is_on() {
        let band = 32;
        // Off, the default: the top edge brings nothing out, at any scale or place.
        for y in [Some(0), Some(1), Some(20), Some(400), None] {
            assert!(!pointer_reveals_caption(false, false, y, band, 96));
            assert!(!pointer_reveals_caption(false, false, y, band * 2, 192));
        }
        // A bar the pointer brought out before the setting went off goes at the next move.
        assert!(!pointer_reveals_caption(false, true, Some(10), band, 96));
        // On, it is today's reveal: out at the top edge, kept over the band, gone below it.
        assert!(pointer_reveals_caption(true, false, Some(0), band, 96));
        assert!(pointer_reveals_caption(true, false, Some(3), band * 2, 192));
        assert!(!pointer_reveals_caption(true, false, Some(10), band, 96));
        assert!(pointer_reveals_caption(true, true, Some(31), band, 96));
        assert!(!pointer_reveals_caption(true, true, Some(32), band, 96));
        assert!(!pointer_reveals_caption(true, true, None, band, 96));
    }

    #[test]
    fn fr30_a_window_opened_full_screen_by_its_app_hides_its_caption_by_default() {
        let band = 32;
        // A window opens as an ordinary one, with its title bar.
        let mut mode = ModeState::new();
        assert!(caption_on_screen(mode.effective(), false));
        // The app asks for full screen as its window opens, before its first frame: the bar
        // is hidden, and the frames, tone and activation that follow do not bring it back.
        let shown = mode.app_asks(WindowMode::of(true, false));
        assert_eq!(shown, WindowMode::Fullscreen);
        let mut revealed = false;
        assert!(!caption_on_screen(shown, revealed));
        // The pointer at the top edge brings nothing out with the default setting.
        for y in [Some(0), Some(1), Some(20), None] {
            revealed = pointer_reveals_caption(false, revealed, y, band, 96);
            assert!(!caption_on_screen(shown, revealed));
        }
        // Alt brings it out, and taking it away hides it again.
        assert!(caption_on_screen(shown, true));
        assert!(!caption_on_screen(shown, false));
        // Leaving full screen gives the window its title bar back, as F11 does.
        let shown = mode.toggle_fullscreen();
        assert_eq!(shown, WindowMode::Normal);
        assert!(caption_on_screen(shown, false));
        // The same holds when F11 is the way in, and for the app's later request.
        let shown = mode.toggle_fullscreen();
        assert!(!caption_on_screen(shown, false));
        let shown = mode.app_asks(WindowMode::Normal);
        assert!(caption_on_screen(shown, false));
        let shown = mode.app_asks(WindowMode::Fullscreen);
        assert!(!caption_on_screen(shown, false));
        // A picture-in-picture window keeps its title bar; an overlay never has one.
        assert!(caption_on_screen(WindowMode::PictureInPicture, false));
        assert!(!caption_on_screen(WindowMode::Overlay, true));
    }

    #[test]
    fn fr30_picture_in_picture_wins_over_full_screen() {
        assert_eq!(WindowMode::of(true, true), WindowMode::PictureInPicture);
        let mut mode = ModeState::new();
        assert_eq!(
            mode.app_asks(WindowMode::PictureInPicture),
            WindowMode::PictureInPicture
        );
    }

    #[test]
    fn fr30_a_picture_in_picture_window_is_small_and_sits_in_the_bottom_right_corner() {
        let (x, y, width, height) = picture_in_picture_place((1280, 720), (0, 0, 1920, 1040), 16);
        assert_eq!((width, height), (480, 270));
        assert_eq!((x, y), (1920 - 16 - 480, 1040 - 16 - 270));
        // A task smaller than that keeps its size.
        let (_, _, width, height) = picture_in_picture_place((320, 180), (0, 0, 1920, 1040), 16);
        assert_eq!((width, height), (320, 180));
    }
}
