//! When a task window's title bar is drawn while the window takes a new size, relative to the
//! window's content.
//!
//! The title bar is one image as wide as the window, with its buttons at the image's right
//! end ([`super::caption::CaptionLayout`]). While the window takes a new size, its content (the
//! frame of that size, or its last frame placed in the window) goes up in one commit of the
//! window's visuals, and the window then waits until the desktop has composed it, so the next
//! step of a drag does not queue a newer size before this one is on the screen. A title bar
//! drawn only after that wait leaves the old image on the screen for at least one composed
//! frame: the content already reaches the new right edge while the buttons still stand where
//! the old one was, and then they jump. So the title bar of the new size is drawn first, and
//! the content's commit carries it ([`caption_goes_with_content`]).
//!
//! A window taking a monitor's other scale is the one exception. Its new size comes inside the
//! desktop's own move of the window, and drawing the title bar at the new scale there (its name
//! laid out again, its image sent to the GPU) held that move up. Its title bar is drawn right
//! after the move instead, with no wait for the desktop in between.
//!
//! [`CaptionFollow`] keeps, for one window, when its title bar was drawn against when its
//! content was committed, so the resize trace can say for every step whether the buttons went
//! up with the content or how far behind it ([`CaptionPlacement`]).

use std::time::{Duration, Instant};

use crate::resize_trace::millis;

/// The resize trace stage that says when a window's title bar was placed against its content.
pub const CAPTION_STAGE: &str = "app.caption";

/// Whether a window's title bar of its new size is drawn before the content of that size is
/// committed, so the one commit shows both. `rescaling`: the window is taking a monitor's
/// other scale, inside the desktop's move of it; its title bar is drawn once that move
/// returns.
pub fn caption_goes_with_content(rescaling: bool) -> bool {
    !rescaling
}

/// When a title bar of a window's new width was placed, against the commit of the window's
/// content at that width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionPlacement {
    /// Drawn before the content's commit and shown by it; `ahead` is how long before the
    /// commit the drawing was done.
    WithContent { ahead: Duration },
    /// Drawn after the content had been committed at that width; `behind` is how long after.
    AfterContent { behind: Duration },
}

impl CaptionPlacement {
    /// The detail of a resize trace line for this placement of a title bar whose buttons end
    /// at `buttons_right` pixels from the window's left edge.
    pub fn trace_detail(&self, buttons_right: u32) -> String {
        match self {
            CaptionPlacement::WithContent { ahead } => format!(
                "placed=with_content ahead_ms={} buttons_right={buttons_right}",
                millis(*ahead)
            ),
            CaptionPlacement::AfterContent { behind } => format!(
                "placed=after_content behind_ms={} buttons_right={buttons_right}",
                millis(*behind)
            ),
        }
    }
}

/// One window's title bar drawings against its content's commits.
#[derive(Debug, Clone, Default)]
pub struct CaptionFollow {
    /// The width of the title bar last drawn; 0 before the first.
    drawn_width: u32,
    /// A title bar drawn for the content's next commit: when, and how wide.
    staged: Option<(Instant, u32)>,
    /// Content committed at a width the title bar has not been drawn at yet: when, and how
    /// wide.
    owed: Option<(Instant, u32)>,
}

impl CaptionFollow {
    pub fn new() -> CaptionFollow {
        CaptionFollow::default()
    }

    /// Whether a title bar drawn for the content's next commit waits for that commit.
    pub fn staged(&self) -> bool {
        self.staged.is_some()
    }

    /// A title bar `width` pixels wide was drawn at `now`: for the content's next commit
    /// (`with_content`), or on its own, shown by its own commit. Returns its placement when it
    /// was drawn on its own for content already committed at that width.
    pub fn caption_drawn(
        &mut self,
        width: u32,
        now: Instant,
        with_content: bool,
    ) -> Option<CaptionPlacement> {
        self.drawn_width = width;
        if with_content {
            self.staged = Some((now, width));
            return None;
        }
        // A title bar drawn on its own shows whatever was staged before it.
        self.staged = None;
        match self.owed {
            Some((at, owed)) if owed == width => {
                self.owed = None;
                Some(CaptionPlacement::AfterContent {
                    behind: now.saturating_duration_since(at),
                })
            }
            _ => None,
        }
    }

    /// The window's content was committed at `now` for a client area `width` pixels wide.
    /// Returns the placement of a title bar drawn for this commit. A width the title bar has
    /// not been drawn at is owed one, whose placement comes when it is drawn
    /// ([`Self::caption_drawn`]); a change of height alone owes nothing.
    pub fn content_committed(&mut self, width: u32, now: Instant) -> Option<CaptionPlacement> {
        if let Some((at, staged)) = self.staged.take() {
            if staged == width {
                self.owed = None;
                return Some(CaptionPlacement::WithContent {
                    ahead: now.saturating_duration_since(at),
                });
            }
        }
        self.owed = (width != self.drawn_width).then_some((now, width));
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::caption::{
        paint_title_bar, CaptionButton, CaptionLayout, CaptionPalette, CaptionState, CaptionTone,
        TitleBarContent,
    };

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn fr22_the_caption_of_a_new_size_goes_up_with_its_content() {
        // An edge drag, a snap, a maximise and a restore: drawn before the content's commit.
        assert!(caption_goes_with_content(false));
        // A move onto a monitor of another scale: drawn once the desktop's move returns.
        assert!(!caption_goes_with_content(true));
    }

    #[test]
    fn fr22_the_buttons_stand_at_the_right_edge_at_every_size_step() {
        // Every width of an edge drag from narrow to wide and back, at each monitor scale,
        // restored (with a top edge) and maximised (without one): the buttons end exactly at
        // the window's right edge, close rightmost, and the drawn image puts them there.
        for (dpi, height, border) in [(96, 31, 8), (120, 39, 10), (144, 47, 12), (192, 62, 16)] {
            let palette = CaptionPalette::of(CaptionTone::DarkGlyphs);
            let state = CaptionState {
                hovered: Some(CaptionButton::Close),
                active: true,
                ..CaptionState::default()
            };
            let widths = (200u32..=1400)
                .step_by(37)
                .chain((200u32..=1400).rev().step_by(53));
            for width in widths {
                for resize_border in [border, 0] {
                    let layout = CaptionLayout::new(width, height, dpi, resize_border);
                    let (close, _, close_width, _) = layout.button_rect(CaptionButton::Close);
                    assert_eq!(
                        close + close_width as i32,
                        width as i32,
                        "close ends at the right edge at {width} wide, {dpi} dpi"
                    );
                    let (maximize, _, _, _) = layout.button_rect(CaptionButton::Maximize);
                    let (minimize, _, _, _) = layout.button_rect(CaptionButton::Minimize);
                    assert_eq!(maximize + layout.button_width as i32, close);
                    assert_eq!(minimize + layout.button_width as i32, maximize);
                    // The same width gives the same layout, whatever size came before it.
                    assert_eq!(
                        layout,
                        CaptionLayout::new(width, height, dpi, resize_border)
                    );

                    let image = paint_title_bar(
                        &layout,
                        dpi,
                        &palette,
                        &state,
                        &TitleBarContent::default(),
                    );
                    assert_eq!(image.len(), (width * height * 4) as usize);
                    // The hovered close button's red reaches the image's last column and
                    // starts at the button's left edge.
                    let at = |x: u32, y: u32| {
                        let index = ((y * width + x) * 4) as usize;
                        [
                            image[index],
                            image[index + 1],
                            image[index + 2],
                            image[index + 3],
                        ]
                    };
                    let red = [0x1C, 0x2B, 0xC4, 0xFF];
                    assert_eq!(at(width - 1, 2), red, "{width} wide, {dpi} dpi");
                    assert_eq!(at(close as u32, 2), red, "{width} wide, {dpi} dpi");
                    assert_ne!(at(close as u32 - 1, 2), red, "{width} wide, {dpi} dpi");
                }
            }
        }
    }

    #[test]
    fn fr22_a_caption_drawn_before_the_contents_commit_goes_up_with_it() {
        let start = Instant::now();
        let mut follow = CaptionFollow::new();
        assert_eq!(follow.caption_drawn(800, start, false), None);
        for (step, width) in [(1u64, 820u32), (2, 845), (3, 870)] {
            let drawn = start + ms(step * 16);
            assert_eq!(follow.caption_drawn(width, drawn, true), None);
            assert!(follow.staged());
            assert_eq!(
                follow.content_committed(width, drawn + ms(2)),
                Some(CaptionPlacement::WithContent { ahead: ms(2) })
            );
            assert!(!follow.staged());
        }
    }

    #[test]
    fn fr22_a_caption_drawn_after_the_content_says_how_far_behind_it_is() {
        // The old order, and a window taking a monitor's other scale: the content of the new
        // width is committed first, and the title bar is drawn after.
        let start = Instant::now();
        let mut follow = CaptionFollow::new();
        follow.caption_drawn(800, start, false);
        assert_eq!(follow.content_committed(900, start + ms(10)), None);
        assert_eq!(
            follow.caption_drawn(900, start + ms(27), false),
            Some(CaptionPlacement::AfterContent { behind: ms(17) })
        );
        // Said once.
        assert_eq!(follow.caption_drawn(900, start + ms(40), false), None);
    }

    #[test]
    fn fr22_a_change_of_height_alone_owes_no_caption() {
        let start = Instant::now();
        let mut follow = CaptionFollow::new();
        follow.caption_drawn(800, start, false);
        assert_eq!(follow.content_committed(800, start + ms(5)), None);
        // A later drawing at the same width (a hover) is not placed against that commit.
        assert_eq!(follow.caption_drawn(800, start + ms(30), false), None);
    }

    #[test]
    fn fr22_a_caption_staged_for_another_width_is_not_placed_with_the_content() {
        let start = Instant::now();
        let mut follow = CaptionFollow::new();
        follow.caption_drawn(800, start, false);
        follow.caption_drawn(820, start + ms(1), true);
        // The content went up at another width: the title bar of that width is still owed.
        assert_eq!(follow.content_committed(840, start + ms(3)), None);
        assert!(!follow.staged());
        assert_eq!(
            follow.caption_drawn(840, start + ms(20), false),
            Some(CaptionPlacement::AfterContent { behind: ms(17) })
        );
    }

    #[test]
    fn fr22_the_trace_says_where_the_buttons_went_up_against_the_content() {
        assert_eq!(
            CaptionPlacement::WithContent {
                ahead: Duration::from_micros(1_200)
            }
            .trace_detail(1024),
            "placed=with_content ahead_ms=1.2 buttons_right=1024"
        );
        assert_eq!(
            CaptionPlacement::AfterContent { behind: ms(17) }.trace_detail(900),
            "placed=after_content behind_ms=17.0 buttons_right=900"
        );
    }
}
