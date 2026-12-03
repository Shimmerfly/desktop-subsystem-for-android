//! A widget stack's window, whichever host draws it ([`crate::widget_stacks`] keeps the
//! stacks themselves).
//!
//! The window of the widget a stack shows is the stack's window. The other widgets' windows
//! are hidden and hold no picture: a hidden widget keeps the last image its app drew, still
//! compressed, and is decoded and drawn only once the stack shows it.
//!
//! The mouse wheel ([`WheelSteps`]), a horizontal swipe of a finger or a pen ([`swipe`]) and
//! the arrow keys ([`arrow_step`]) show the next or the previous widget. Under the stack, a
//! row of position dots ([`dots_rect`], [`draw_dots`]) shows how many widgets it holds and
//! which one is shown, as a phone's home screen does: small round dots, the one shown white
//! and the others a dimmer white, over a faint dark edge so they show on a white wallpaper too.
//!
//! Dropping a widget being moved on another widget, or on a stack, puts it in that stack
//! ([`drop_target`]).

use super::geometry::{px_of_dip, ScreenRect};
use super::keyboard::Key;
use super::paint::{Argb, Canvas, Image};

/// The diameter of a position dot.
pub const DOT_DIP: u32 = 6;

/// The room between two dots.
pub const DOT_GAP_DIP: u32 = 6;

/// The room between the bottom of the widget and the middle of its dots.
pub const DOTS_BELOW_DIP: u32 = 10;

/// The height of the row of dots, with room for their edge.
pub const DOTS_HEIGHT_DIP: u32 = 12;

/// The dot of the widget shown: white.
pub const DOT_SHOWN: Argb = 0xF2FF_FFFF;

/// The dots of the other widgets: white, half see-through.
pub const DOT_OTHER: Argb = 0x80FF_FFFF;

/// The faint dark edge around each dot.
pub const DOT_EDGE: Argb = 0x40000000;

/// How far a finger or a pen must move across before a press on a stack is a swipe that shows
/// another widget, and how much more across than up or down it must have gone.
pub const SWIPE_DIP: u32 = 40;

/// How much the mouse wheel turns for one step: one notch, as Windows and most hosts count it.
pub const WHEEL_NOTCH: i32 = 120;

/// Where the dots of a stack of `count` widgets go under the widget shown at `widget` on the
/// screen (left, top, right, bottom) on a monitor of `dpi`: centred under it, just below its
/// bottom edge. Left, top, right and bottom.
pub fn dots_rect(widget: ScreenRect, count: usize, dpi: u32) -> ScreenRect {
    let dot = px_of_dip(DOT_DIP, dpi).max(2);
    let gap = px_of_dip(DOT_GAP_DIP, dpi).max(1);
    let height = px_of_dip(DOTS_HEIGHT_DIP, dpi).max(dot + 2);
    let count = count.max(1) as i32;
    // One pixel of room on each side for the dots' edge.
    let width = count * dot + (count - 1) * gap + 2;
    let middle = (widget.0 + widget.2) / 2;
    let centre_y = widget.3 + px_of_dip(DOTS_BELOW_DIP, dpi);
    let left = middle - width / 2;
    let top = centre_y - height / 2;
    (left, top, left + width, top + height)
}

/// The picture of the dots of a stack of `count` widgets showing the one at `index`, at the
/// size [`dots_rect`] gives on a monitor of `dpi`.
pub fn draw_dots(count: usize, index: usize, dpi: u32) -> Image {
    let (l, t, r, b) = dots_rect((0, 0, 0, 0), count, dpi);
    let (width, height) = ((r - l).max(1) as usize, (b - t).max(1) as usize);
    let mut pixels = vec![0u8; width * height * 4];
    let dot = px_of_dip(DOT_DIP, dpi).max(2) as f32;
    let gap = px_of_dip(DOT_GAP_DIP, dpi).max(1) as f32;
    let mut canvas = Canvas {
        width,
        height,
        pixels: &mut pixels,
    };
    let top = (height as f32 - dot) / 2.0;
    for at in 0..count.max(1) {
        let x = 1.0 + at as f32 * (dot + gap);
        canvas.fill_rounded(x - 1.0, top - 1.0, dot + 2.0, dot + 2.0, dot, DOT_EDGE);
        let color = if at == index { DOT_SHOWN } else { DOT_OTHER };
        canvas.fill_rounded(x, top, dot, dot, dot / 2.0, color);
    }
    Image {
        width: width as u32,
        height: height as u32,
        pixels,
    }
}

/// Whether a press of a finger or a pen on a stack that moved `dx`, `dy` pixels on a monitor
/// of `dpi` is a swipe, and which way: `Some(true)` to the left, which shows the next widget,
/// `Some(false)` to the right, which shows the previous one, None for no swipe.
pub fn swipe(dx: i32, dy: i32, dpi: u32) -> Option<bool> {
    let far = px_of_dip(SWIPE_DIP, dpi).max(1);
    (dx.abs() >= far && dx.abs() > 2 * dy.abs()).then_some(dx < 0)
}

/// What an arrow key does on a stack that has the keyboard: Right and Down show the next
/// widget (`Some(true)`), Left and Up the previous one (`Some(false)`).
pub fn arrow_step(key: Key) -> Option<bool> {
    match key {
        Key::Right | Key::Down => Some(true),
        Key::Left | Key::Up => Some(false),
        _ => None,
    }
}

/// The mouse wheel's turns on a stack, counted into steps: a notch towards the user (as a page
/// scrolls down) shows the next widget, one away from them the previous one. A wheel that turns
/// in finer amounts (a touchpad) adds up to a step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WheelSteps {
    turned: i32,
}

impl WheelSteps {
    /// Adds a turn of `delta` (positive away from the user, as Windows and most hosts count
    /// it) and returns the steps it makes: positive for next widgets, negative for previous.
    pub fn add(&mut self, delta: i32) -> i32 {
        // A turn back the other way starts afresh.
        if (delta > 0 && self.turned < 0) || (delta < 0 && self.turned > 0) {
            self.turned = 0;
        }
        self.turned = self.turned.saturating_add(delta);
        let steps = self.turned / WHEEL_NOTCH;
        self.turned -= steps * WHEEL_NOTCH;
        -steps
    }
}

/// The widget a widget dropped at `dropped` on the screen (its own rectangle) joins the stack
/// of: the one among `others` (each widget shown, and its rectangle) that the dropped widget's
/// middle is over, the one on top first. None when it is over none, as for a plain move.
pub fn drop_target(
    widget_id: i32,
    dropped: ScreenRect,
    others: &[(i32, ScreenRect)],
) -> Option<i32> {
    let (cx, cy) = ((dropped.0 + dropped.2) / 2, (dropped.1 + dropped.3) / 2);
    others
        .iter()
        .find(|(id, (l, t, r, b))| *id != widget_id && cx >= *l && cx < *r && cy >= *t && cy < *b)
        .map(|(id, _)| *id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr12_a_stacks_dots_sit_centred_under_it_and_show_which_widget_is_shown() {
        let widget = (100, 100, 300, 220);
        let (l, t, r, b) = dots_rect(widget, 3, 96);
        assert_eq!((l + r) / 2, 200, "centred under the widget");
        assert!(t >= 220, "below the widget, not over it");
        assert_eq!(r - l, 3 * 6 + 2 * 6 + 2);
        // Twice the size at 200%.
        let (l2, _, r2, b2) = dots_rect(widget, 3, 192);
        assert_eq!(r2 - l2, 3 * 12 + 2 * 12 + 2);
        assert!(b2 - t > b - t);
        let image = draw_dots(3, 1, 96);
        assert_eq!((image.width as i32, image.height as i32), (r - l, b - t));
        // The middle of each dot: the shown one is brighter than the others.
        let alpha = |x: u32| {
            let y = image.height / 2;
            image.pixels[((y * image.width + x) * 4 + 3) as usize]
        };
        let centre = |at: u32| 1 + at * 12 + 3;
        assert!(alpha(centre(1)) > alpha(centre(0)));
        assert!(alpha(centre(0)) > 0x60);
        assert_eq!(alpha(centre(0)), alpha(centre(2)));
    }

    #[test]
    fn fr12_a_horizontal_swipe_shows_the_next_or_previous_widget() {
        assert_eq!(swipe(-60, 5, 96), Some(true), "to the left: the next");
        assert_eq!(swipe(60, -5, 96), Some(false), "to the right: the previous");
        assert_eq!(swipe(30, 0, 96), None, "too short");
        assert_eq!(
            swipe(60, 40, 96),
            None,
            "too steep: the widget's own scroll"
        );
        assert_eq!(swipe(-60, 0, 192), None, "short at 200%");
        assert_eq!(swipe(-90, 0, 192), Some(true));
    }

    #[test]
    fn fr12_the_wheel_and_the_arrow_keys_show_the_next_or_previous_widget() {
        let mut wheel = WheelSteps::default();
        assert_eq!(wheel.add(-120), 1, "a notch down: the next");
        assert_eq!(wheel.add(120), -1, "a notch up: the previous");
        assert_eq!(wheel.add(-60), 0, "half a notch: not yet");
        assert_eq!(wheel.add(-60), 1);
        assert_eq!(wheel.add(-240), 2);
        assert_eq!(wheel.add(-60), 0);
        assert_eq!(wheel.add(120), -1, "turned back: starts afresh");
        assert_eq!(arrow_step(Key::Right), Some(true));
        assert_eq!(arrow_step(Key::Down), Some(true));
        assert_eq!(arrow_step(Key::Left), Some(false));
        assert_eq!(arrow_step(Key::Up), Some(false));
        assert_eq!(arrow_step(Key::Enter), None);
    }

    #[test]
    fn fr12_a_widget_dropped_on_another_joins_its_stack() {
        let others = [
            (1, (0, 0, 200, 100)),
            (2, (300, 0, 500, 100)),
            (3, (0, 0, 50, 50)),
        ];
        // Its middle over widget 2.
        assert_eq!(drop_target(3, (280, 20, 420, 80), &others), Some(2));
        // Over none: a plain move.
        assert_eq!(drop_target(3, (600, 600, 700, 700), &others), None);
        // Never itself.
        assert_eq!(drop_target(1, (0, 0, 60, 60), &others), Some(3));
        assert_eq!(
            drop_target(1, (150, 50, 250, 150), &[(1, (0, 0, 400, 400))]),
            None
        );
    }
}
