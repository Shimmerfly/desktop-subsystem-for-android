//! Where a window that has grown shows its last frame until the app's frame at its new size
//! comes.
//!
//! A maximise (the button, a double click on the title bar, the keyboard) or a snap that makes
//! a window larger gives the window its new size at once, and the app needs some time to draw at
//! that size. Until its frame comes, the window shows the frame it already has:
//!
//! - neither stretched nor moved: it stays on the same screen pixels as before the window grew,
//!   so relative to the new window it sits at the old window's offset from it, kept inside the
//!   window when the old place is partly outside it;
//! - every other part of the window is filled with the app's colour, so no part of the window is
//!   transparent at any moment.
//!
//! Moved to the window's middle instead, the picture jumped and the rest of the window showed the
//! desktop for as long as the app took to draw.
//!
//! A window that has become smaller on either axis (a restore by the button, a double click on
//! the title bar or the keyboard, and a snap that makes it smaller) shows its last frame
//! ([`cropped_frame`]):
//!
//! - neither scaled nor squeezed: the frame's top left is at the window's top left, and only the
//!   part of it that fits the window is shown;
//! - where the frame is smaller than the window on an axis (a snap that is narrower but taller),
//!   the rest is filled with the app's colour, as around a grown window's frame.
//!
//! Scaled down to fit, the picture was squeezed and the strips beside it showed the desktop.
//! An edge drag and a move to another monitor are neither, and are placed as before
//! ([`window_sizing::shown_frame_placement`](super::window_sizing::shown_frame_placement)).
//!
//! When either applies is decided by [`FrameFollow`](super::frame_follow::FrameFollow): only
//! while a window that holds its size waits for the guest's answer to it. It names no window
//! system.

use super::window_sizing::{to_window_size, uncovered_fill, FramePlacement, Scale};

/// A window's client area on the screen, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenRect {
    /// The top left corner, in screen pixels.
    pub origin: (i32, i32),
    /// The width and the height.
    pub size: (u32, u32),
}

impl ScreenRect {
    fn right(&self) -> i64 {
        i64::from(self.origin.0) + i64::from(self.size.0)
    }

    fn bottom(&self) -> i64 {
        i64::from(self.origin.1) + i64::from(self.size.1)
    }

    /// Whether the two rectangles share at least one pixel.
    fn overlaps(&self, other: &ScreenRect) -> bool {
        i64::from(self.origin.0) < other.right()
            && i64::from(other.origin.0) < self.right()
            && i64::from(self.origin.1) < other.bottom()
            && i64::from(other.origin.1) < self.bottom()
    }
}

/// A part of a window's client area: its top left and its size, in window pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub origin: (u32, u32),
    pub size: (u32, u32),
}

impl Area {
    /// How many pixels it covers.
    pub fn pixels(&self) -> u64 {
        u64::from(self.size.0) * u64::from(self.size.1)
    }
}

/// How a held window's size changed while it waits for its frame at the new size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reshape {
    /// It grew ([`grown`]): the last frame stays where it was on the screen.
    Grown,
    /// It became smaller on an axis ([`shrunk`]): the last frame is shown from its top left,
    /// cropped to the window.
    Shrunk,
}

/// How a window whose size changed shows its last frame: where the frame goes, and the parts of
/// the window around it that are filled with the app's colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InPlaceFrame {
    /// How the window changed.
    pub change: Reshape,
    /// Where the last frame is placed in the new window, at the scale and the size it had on
    /// the screen before: for a grown window at the place it had there, for a shrunk one at the
    /// window's top left, where it may reach past the window's right or bottom edge.
    pub placement: FramePlacement,
    /// The window's size.
    pub view: (u32, u32),
    /// The parts of the window the frame does not cover (above, below, left of and right of
    /// it), each present only when it is not empty.
    fill: [Option<Area>; 4],
}

impl InPlaceFrame {
    /// The part of the window the frame shows: the frame's placement cut to the window. Nothing
    /// of the frame is drawn outside it.
    pub fn visible(&self) -> Area {
        let (x, y) = self.placement.origin;
        let (width, height) = self.placement.size;
        let right = x.saturating_add(width).min(self.view.0);
        let bottom = y.saturating_add(height).min(self.view.1);
        Area {
            origin: (x.min(right), y.min(bottom)),
            size: (right.saturating_sub(x), bottom.saturating_sub(y)),
        }
    }

    /// Whether part of the frame is cut away because it reaches past the window.
    pub fn cropped(&self) -> bool {
        self.visible().size != self.placement.size
    }

    /// The parts of the window around the frame, filled with the app's colour.
    pub fn filled(&self) -> impl Iterator<Item = Area> + '_ {
        self.fill.iter().flatten().copied()
    }

    /// How many pixels of the window are filled.
    pub fn filled_pixels(&self) -> u64 {
        self.filled().map(|area| area.pixels()).sum()
    }
}

/// Whether a window whose client area goes from `old` to `new` has grown: it is no smaller on
/// either axis, larger on at least one, and still on the place it was (the two rectangles
/// overlap). A window narrower or shorter than before (a restore, a snap to a smaller part of
/// the monitor) has not grown, and neither has one sent to another monitor.
pub fn grown(old: ScreenRect, new: ScreenRect) -> bool {
    let larger = new.size.0 >= old.size.0 && new.size.1 >= old.size.1 && new.size != old.size;
    larger && old.size.0 > 0 && old.size.1 > 0 && old.overlaps(&new)
}

/// Where a window whose client area went from `old` to `new` shows its last frame until its
/// frame at the new size comes, and what it fills around it, when it has [`grown`]. `shown` is
/// where the frame was in the old window. `None` when the window has not grown, or when the
/// frame would not fit the new window unchanged: it is then placed as before.
///
/// The frame keeps its screen pixels: its place in the new window is its old place on the
/// screen less the new window's origin, moved only as far as needed to stay inside the window.
pub fn in_place_frame(
    old: ScreenRect,
    new: ScreenRect,
    shown: FramePlacement,
) -> Option<InPlaceFrame> {
    if !grown(old, new) {
        return None;
    }
    let (width, height) = shown.size;
    let view = new.size;
    if width == 0 || height == 0 || width > view.0 || height > view.1 {
        return None;
    }
    let axis = |old_origin: i32, placed: u32, new_origin: i32, size: u32, view: u32| -> u32 {
        let on_screen = i64::from(old_origin) + i64::from(placed);
        let local = on_screen - i64::from(new_origin);
        // `size <= view`, checked above.
        local.clamp(0, i64::from(view - size)) as u32
    };
    let x = axis(old.origin.0, shown.origin.0, new.origin.0, width, view.0);
    let y = axis(old.origin.1, shown.origin.1, new.origin.1, height, view.1);
    let area = |origin: (u32, u32), size: (u32, u32)| {
        (size.0 > 0 && size.1 > 0).then_some(Area { origin, size })
    };
    let below = y + height;
    let right = x + width;
    let fill = [
        area((0, 0), (view.0, y)),
        area((0, below), (view.0, view.1 - below)),
        area((0, y), (x, height)),
        area((right, y), (view.0 - right, height)),
    ];
    Some(InPlaceFrame {
        change: Reshape::Grown,
        placement: FramePlacement {
            scale: shown.scale,
            origin: (x, y),
            size: shown.size,
        },
        view,
        fill,
    })
}

/// Whether a window whose client area goes from `old` to `new` has become smaller: narrower or
/// shorter than before (a restore, a snap to a smaller part of the monitor, including one that
/// is narrower but taller), and still on the place it was (the two rectangles overlap). A
/// window sent to another monitor, whose rectangles do not overlap, has not.
pub fn shrunk(old: ScreenRect, new: ScreenRect) -> bool {
    let smaller = new.size.0 < old.size.0 || new.size.1 < old.size.1;
    smaller && new.size.0 > 0 && new.size.1 > 0 && old.overlaps(&new)
}

/// Where a window whose client area went from `old` to `new` shows its last frame until its
/// frame at the new size comes, and what it fills around it, when it has [`shrunk`]. `frame` is
/// the last frame's size in task pixels and `scale` the scale it is shown at. `None` when the
/// window has not shrunk: the frame is then placed as before.
///
/// The frame is neither scaled nor squeezed: it keeps its size at `scale`, its top left goes at
/// the window's top left, and only the part that fits the window is shown
/// ([`InPlaceFrame::visible`]). Where it is smaller than the window on an axis, the rest of the
/// window is filled, so no part of it is transparent.
pub fn cropped_frame(
    old: ScreenRect,
    new: ScreenRect,
    frame: (u32, u32),
    scale: Scale,
) -> Option<InPlaceFrame> {
    if !shrunk(old, new) || frame.0 == 0 || frame.1 == 0 {
        return None;
    }
    let size = to_window_size(frame, scale);
    let view = new.size;
    let shown = (size.0.min(view.0), size.1.min(view.1));
    let area = |origin: (u32, u32), size: (u32, u32)| {
        (size.0 > 0 && size.1 > 0).then_some(Area { origin, size })
    };
    let fill = [
        None,
        area((0, shown.1), (view.0, view.1 - shown.1)),
        None,
        area((shown.0, 0), (view.0 - shown.0, shown.1)),
    ];
    Some(InPlaceFrame {
        change: Reshape::Shrunk,
        placement: FramePlacement {
            scale,
            origin: (0, 0),
            size,
        },
        view,
        fill,
    })
}

/// The colour (`0xAARRGGBB`, opaque) a grown or shrunk window fills around its last frame with: the
/// app's colour, as for the strips beside a frame that does not cover its window
/// ([`uncovered_fill`]: the frame's top edge, `band` then `fill`), else the colour the window's
/// title bar shows for the app (`title_bar`), else the app's splash background, else the
/// theme's window colour. `None` only for a `see_through` window, whose transparency is the
/// point.
pub fn in_place_fill(
    see_through: bool,
    band: Option<u32>,
    fill: Option<u32>,
    title_bar: Option<u32>,
    splash: Option<u32>,
    theme: impl FnOnce() -> u32,
) -> Option<u32> {
    uncovered_fill(see_through, band, fill, title_bar.or(splash), theme)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::frame_follow::{Arrival, FrameFollow};
    use crate::compositor::window_sizing::{frame_placement, shown_frame_placement};

    fn rect(x: i32, y: i32, width: u32, height: u32) -> ScreenRect {
        ScreenRect {
            origin: (x, y),
            size: (width, height),
        }
    }

    /// The placement a window that does not hold its size gives a frame of its own size.
    fn top_left(size: (u32, u32)) -> FramePlacement {
        frame_placement(size, size, (1, 1), false)
    }

    /// Whether `in_place` covers every pixel of its window exactly once: by the frame or by a
    /// filled area.
    fn covers_the_window_once(in_place: &InPlaceFrame) -> bool {
        let view = in_place.view;
        let frame = in_place.visible();
        let areas: Vec<Area> = std::iter::once(frame).chain(in_place.filled()).collect();
        let total: u64 = areas.iter().map(Area::pixels).sum();
        if total != u64::from(view.0) * u64::from(view.1) {
            return false;
        }
        let inside = |a: &Area| a.origin.0 + a.size.0 <= view.0 && a.origin.1 + a.size.1 <= view.1;
        let apart = |a: &Area, b: &Area| {
            a.origin.0 + a.size.0 <= b.origin.0
                || b.origin.0 + b.size.0 <= a.origin.0
                || a.origin.1 + a.size.1 <= b.origin.1
                || b.origin.1 + b.size.1 <= a.origin.1
        };
        areas.iter().all(inside)
            && areas
                .iter()
                .enumerate()
                .all(|(i, a)| areas[i + 1..].iter().all(|b| apart(a, b)))
    }

    /// FLO restored with its client area at (1200, 300), 471x831, on the 2880x1800 main monitor
    /// at 200%, maximised to the work area: the client area becomes (0, 0), 2880x1704.
    fn flo_maximised() -> (ScreenRect, ScreenRect) {
        (rect(1200, 300, 471, 831), rect(0, 0, 2880, 1704))
    }

    /// The window and its frames through a maximise, as the presenter drives them: the size is
    /// held, the client area grows, and the window is told where it was.
    fn maximise(old: ScreenRect, new: ScreenRect) -> FrameFollow {
        let mut follow = FrameFollow::new(old.size);
        follow.set_limit(Some((2880, 2880)));
        assert_eq!(follow.frame_arrived(old.size), Arrival::Show);
        follow.set_held(true);
        let shown = shown_frame_placement(old.size, old.size, (1, 1), true, follow.stretched());
        follow.view_taken(new.size);
        follow.grew(old, new, shown);
        follow
    }

    #[test]
    fn fr4_a_maximised_window_keeps_its_last_frame_where_it_was_until_its_frame_arrives() {
        let (old, new) = flo_maximised();
        let mut follow = maximise(old, new);
        assert!(follow.pending());
        let in_place = follow
            .in_place()
            .expect("a maximised window shows its frame in place");
        // The same screen pixels as before: 1:1, at the old client area's place.
        assert_eq!(
            in_place.placement,
            FramePlacement {
                scale: (1, 1),
                origin: (1200, 300),
                size: (471, 831),
            }
        );
        // FLO keeps drawing its old size meanwhile: still in place.
        assert_eq!(follow.frame_arrived((471, 831)), Arrival::Show);
        assert_eq!(follow.in_place(), Some(in_place));
        // The frame of the new size comes: shown as before this change, covering the window.
        assert_eq!(follow.frame_arrived((2880, 1704)), Arrival::Show);
        assert!(!follow.pending());
        assert_eq!(follow.in_place(), None);
        let placed = shown_frame_placement((2880, 1704), new.size, (1, 1), true, false);
        assert_eq!((placed.origin, placed.size), ((0, 0), (2880, 1704)));
        // A later frame of the old size does not bring the in-place frame back.
        follow.frame_arrived((471, 831));
        assert_eq!(follow.in_place(), None);
    }

    #[test]
    fn fr4_a_grown_window_has_no_transparent_area() {
        let (old, new) = flo_maximised();
        let follow = maximise(old, new);
        let in_place = follow.in_place().unwrap();
        assert!(covers_the_window_once(&in_place));
        assert_eq!(
            in_place.filled_pixels(),
            2880 * 1704 - 471 * 831,
            "every pixel the frame leaves is filled"
        );
        // A snap of the Clock app to the left half of a 1920x1032 work area, from a window at
        // its top left: the frame stays at the corner, the rest of the half is filled.
        let in_place = in_place_frame(
            rect(0, 0, 412, 731),
            rect(0, 0, 960, 1032),
            top_left((412, 731)),
        )
        .unwrap();
        assert_eq!(in_place.placement.origin, (0, 0));
        assert_eq!(in_place.filled().count(), 2);
        assert!(covers_the_window_once(&in_place));
        // Every place a frame can end up in leaves no part of the window uncovered.
        for (x, y) in [(-300, -200), (0, 0), (500, 400), (2600, 1500), (4000, 3000)] {
            let old = rect(x, y, 600, 800);
            if let Some(in_place) = in_place_frame(old, new, top_left((600, 800))) {
                assert!(covers_the_window_once(&in_place), "{x},{y}");
            }
        }
        // The fill is the app's colour: the frame's top edge first, then the title bar's
        // colour, never transparent and never the desktop.
        let theme = || 0x0020_2020;
        assert_eq!(
            in_place_fill(
                false,
                Some(0x0011_2233),
                None,
                Some(0x0044_5566),
                None,
                theme
            ),
            Some(0xFF11_2233)
        );
        assert_eq!(
            in_place_fill(
                false,
                None,
                None,
                Some(0x0044_5566),
                Some(0x0077_8899),
                theme
            ),
            Some(0xFF44_5566)
        );
        assert_eq!(
            in_place_fill(false, None, None, None, Some(0x0077_8899), theme),
            Some(0xFF77_8899)
        );
        assert_eq!(
            in_place_fill(false, None, None, None, None, theme),
            Some(0xFF20_2020)
        );
        assert_eq!(in_place_fill(true, Some(1), None, None, None, theme), None);
    }

    #[test]
    fn fr4_a_grown_window_keeps_its_frame_inside_when_the_old_place_is_partly_outside() {
        // The window was partly off the left and the bottom of the monitor.
        let old = rect(-200, 1200, 471, 831);
        let new = rect(0, 0, 2880, 1704);
        let in_place = in_place_frame(old, new, top_left((471, 831))).unwrap();
        assert_eq!(in_place.placement.origin, (0, 1704 - 831));
        assert_eq!(in_place.placement.size, (471, 831));
        assert!(covers_the_window_once(&in_place));
        // A window maximised on a secondary monitor to the left of the main one, whose client
        // area starts at a negative position.
        let old = rect(-2000, 200, 600, 900);
        let new = rect(-2560, 0, 2560, 1380);
        let in_place = in_place_frame(old, new, top_left((600, 900))).unwrap();
        assert_eq!(in_place.placement.origin, (560, 200));
    }

    #[test]
    fn fr4_a_snapped_window_that_grows_keeps_its_frame_where_the_snap_showed_it() {
        // Snapped to the left half (held, its own frame at its top left), then maximised: the
        // frame stays at the left, where it was on the screen.
        let snapped = rect(0, 0, 1440, 1704);
        let maximised = rect(0, 0, 2880, 1704);
        let shown = shown_frame_placement((1440, 1704), (1440, 1704), (1, 1), true, false);
        let in_place = in_place_frame(snapped, maximised, shown).unwrap();
        assert_eq!(in_place.placement.origin, (0, 0));
        assert_eq!(in_place.filled().count(), 1);
        // A task kept at another density keeps the scale it was shown at.
        let shown = frame_placement((700, 1000), (700, 1000), (3, 2), false);
        let in_place = in_place_frame(rect(100, 100, 1050, 1500), maximised, shown).unwrap();
        assert_eq!(in_place.placement.scale, (3, 2));
        assert_eq!(in_place.placement.size, (1050, 1500));
        assert_eq!(in_place.placement.origin, (100, 100));
    }

    /// The window and its frames through a restore (or a smaller snap), as the presenter drives
    /// them: the size is held, the client area shrinks from `old` to `new`, and the window is
    /// told where it was and the size of its last frame (`frame`, drawn 1:1).
    fn restore(old: ScreenRect, new: ScreenRect, frame: (u32, u32)) -> FrameFollow {
        let mut follow = FrameFollow::new(old.size);
        follow.set_limit(Some((2880, 2880)));
        follow.set_held(true);
        assert_eq!(follow.frame_arrived(frame), Arrival::Show);
        let shown = shown_frame_placement(frame, old.size, (1, 1), true, false);
        follow.view_taken(new.size);
        assert_eq!(
            follow.grew(old, new, shown),
            None,
            "a restore is not a growth"
        );
        follow.shrank(old, new, frame, (1, 1));
        follow
    }

    #[test]
    fn fr4_a_restored_window_shows_its_last_frame_cropped_from_its_top_left() {
        // FLO maximised to the 2880x1704 work area, restored to 471x831 at (1200, 300).
        let (restored, maximised) = flo_maximised();
        assert!(shrunk(maximised, restored));
        assert!(!grown(maximised, restored));
        let mut follow = restore(maximised, restored, (2880, 1704));
        assert!(follow.pending());
        let in_place = follow
            .in_place()
            .expect("a restored window shows its last frame cropped");
        assert_eq!(in_place.change, Reshape::Shrunk);
        // Neither scaled nor squeezed: 1:1, its top left at the window's top left.
        assert_eq!(
            in_place.placement,
            FramePlacement {
                scale: (1, 1),
                origin: (0, 0),
                size: (2880, 1704),
            }
        );
        // Only the part that fits the window is shown.
        assert!(in_place.cropped());
        assert_eq!(
            in_place.visible(),
            Area {
                origin: (0, 0),
                size: (471, 831),
            }
        );
        // The app keeps drawing its maximised size meanwhile: still cropped.
        assert_eq!(follow.frame_arrived((2880, 1704)), Arrival::Show);
        assert_eq!(follow.in_place(), Some(in_place));
        // The frame of the new size comes: shown as before, covering the window.
        assert_eq!(follow.frame_arrived((471, 831)), Arrival::Show);
        assert!(!follow.pending());
        assert_eq!(follow.in_place(), None);
        let placed = shown_frame_placement((471, 831), restored.size, (1, 1), true, false);
        assert_eq!((placed.origin, placed.size), ((0, 0), (471, 831)));
        // A later frame of the maximised size does not bring the crop back.
        follow.frame_arrived((2880, 1704));
        assert_eq!(follow.in_place(), None);
        // A task kept at another density keeps the scale it is shown at.
        let in_place = cropped_frame(maximised, restored, (1920, 1136), (3, 2)).unwrap();
        assert_eq!(in_place.placement.scale, (3, 2));
        assert_eq!(in_place.placement.size, (2880, 1704));
        assert_eq!(in_place.visible().size, (471, 831));
    }

    #[test]
    fn fr4_a_restored_window_has_no_transparent_area() {
        let (restored, maximised) = flo_maximised();
        let follow = restore(maximised, restored, (2880, 1704));
        let in_place = follow.in_place().unwrap();
        // The frame covers the whole window; nothing is left to fill.
        assert!(covers_the_window_once(&in_place));
        assert_eq!(in_place.filled_pixels(), 0);
        // A size-limited maximise on the secondary monitor (a 2400x1380 frame in a 2560x1380
        // window) restored to 1140x836: the frame still covers the window from its top left.
        let in_place = cropped_frame(
            rect(-2560, 0, 2560, 1380),
            rect(-2000, 300, 1140, 836),
            (2400, 1380),
            (1, 1),
        )
        .unwrap();
        assert_eq!(in_place.placement.origin, (0, 0));
        assert_eq!(in_place.visible().size, (1140, 836));
        assert!(covers_the_window_once(&in_place));
        // Whatever the sizes, every pixel of the window is the frame's or filled.
        for frame in [(100, 100), (471, 2000), (3000, 200), (2880, 1704), (1, 1)] {
            for window in [(471, 831), (1440, 1704), (2879, 1703), (300, 1800)] {
                let old = rect(0, 0, 2880, 1704);
                let new = rect(0, 0, window.0, window.1);
                if let Some(in_place) = cropped_frame(old, new, frame, (1, 1)) {
                    assert!(covers_the_window_once(&in_place), "{frame:?} in {window:?}");
                }
            }
        }
    }

    #[test]
    fn fr4_a_narrower_taller_snap_fills_what_the_frame_does_not_cover() {
        // A wide window (1600x900 at (100, 100)) snapped to the left half (1440x1704): narrower
        // but taller. It has shrunk, not grown.
        let old = rect(100, 100, 1600, 900);
        let new = rect(0, 0, 1440, 1704);
        assert!(!grown(old, new));
        assert!(shrunk(old, new));
        assert_eq!(in_place_frame(old, new, top_left((1600, 900))), None);
        let follow = restore(old, new, (1600, 900));
        let in_place = follow.in_place().unwrap();
        assert_eq!(in_place.placement.origin, (0, 0));
        assert_eq!(in_place.placement.size, (1600, 900));
        // Cut at the window's right edge, and filled below it.
        assert_eq!(in_place.visible().size, (1440, 900));
        let filled: Vec<Area> = in_place.filled().collect();
        assert_eq!(
            filled,
            vec![Area {
                origin: (0, 900),
                size: (1440, 1704 - 900),
            }]
        );
        assert!(covers_the_window_once(&in_place));
        // A frame smaller than the window on both axes is filled right of it and below it.
        let in_place = cropped_frame(
            rect(0, 0, 2880, 1704),
            rect(0, 0, 1440, 1704),
            (1000, 1000),
            (1, 1),
        )
        .unwrap();
        assert!(!in_place.cropped());
        assert_eq!(in_place.filled().count(), 2);
        assert_eq!(in_place.filled_pixels(), 1440 * 1704 - 1000 * 1000);
        assert!(covers_the_window_once(&in_place));
    }

    #[test]
    fn fr4_a_maximise_is_unchanged_by_the_restore_crop() {
        // A maximise is a growth, never a shrink: its frame stays where it was on the screen.
        let (old, new) = flo_maximised();
        assert!(!shrunk(old, new));
        assert_eq!(cropped_frame(old, new, (471, 831), (1, 1)), None);
        let mut follow = maximise(old, new);
        assert_eq!(follow.shrank(old, new, (471, 831), (1, 1)), None);
        let in_place = follow.in_place().unwrap();
        assert_eq!(in_place.change, Reshape::Grown);
        assert_eq!(in_place.placement.origin, (1200, 300));
        assert!(!in_place.cropped());
        // A snap that makes the window larger is a growth too.
        assert!(!shrunk(rect(0, 0, 1440, 1704), rect(0, 0, 2880, 1704)));
    }

    #[test]
    fn fr4_a_restore_that_lets_the_window_go_ends_the_crop() {
        // A window that takes its frames' size again shows them as before.
        let (restored, maximised) = flo_maximised();
        let mut follow = restore(maximised, restored, (2880, 1704));
        assert!(follow.in_place().is_some());
        follow.set_held(false);
        assert_eq!(follow.in_place(), None);
        // So does a grown one.
        let (old, new) = flo_maximised();
        let mut follow = maximise(old, new);
        assert!(follow.in_place().is_some());
        follow.set_held(false);
        assert_eq!(follow.in_place(), None);
        // A new monitor scale ends the crop as well.
        let mut follow = restore(maximised, restored, (2880, 1704));
        follow.scale_changed((700, 1240));
        assert_eq!(follow.in_place(), None);
        // A further size before the frame comes (snapped to the left half, then restored): the
        // crop follows the newest window.
        let snapped = rect(0, 0, 1440, 1704);
        let mut follow = restore(maximised, snapped, (2880, 1704));
        assert_eq!(follow.in_place().unwrap().visible().size, (1440, 1704));
        follow.view_taken(restored.size);
        assert_eq!(follow.in_place(), None);
        follow.shrank(snapped, restored, (2880, 1704), (1, 1));
        let in_place = follow.in_place().unwrap();
        assert_eq!(in_place.view, (471, 831));
        assert_eq!(in_place.visible().size, (471, 831));
        assert!(follow.pending());
    }

    #[test]
    fn fr4_edge_drags_and_monitor_moves_are_unchanged() {
        // An edge drag never holds the window's size, so FrameFollow never shows a frame in
        // place for it, whatever rectangles the window reports.
        let mut follow = FrameFollow::new((471, 831));
        follow.frame_arrived((471, 831));
        follow.view_taken((600, 900));
        follow.grew(
            rect(0, 0, 471, 831),
            rect(0, 0, 600, 900),
            top_left((471, 831)),
        );
        assert_eq!(follow.in_place(), None);
        // A maximised window sent to another monitor (Win+Shift+arrow): the two client areas do
        // not overlap, so it has not grown, even onto a larger monitor.
        assert!(!grown(rect(0, 0, 1920, 1032), rect(1920, 0, 2560, 1380)));
        // A held window whose monitor's scale changes lets any in-place frame go.
        let (old, new) = flo_maximised();
        let mut follow = maximise(old, new);
        follow.scale_changed((1920, 1136));
        assert_eq!(follow.in_place(), None);
    }

    #[test]
    fn fr4_a_size_limited_maximise_shows_the_limited_frame_as_before_once_it_comes() {
        // The secondary monitor's 2560x1380 work area is beyond the 2400 pixels the guest can
        // draw: while the answer is pending the last frame stays in place with the rest filled;
        // the guest's answer at its limit is then shown as before, in the middle, the strips
        // beside it filled.
        let old = rect(-2000, 300, 1140, 836);
        let new = rect(-2560, 0, 2560, 1380);
        let mut follow = FrameFollow::new(old.size);
        follow.set_limit(Some((2400, 2400)));
        follow.frame_arrived(old.size);
        follow.set_held(true);
        follow.view_taken(new.size);
        follow.grew(old, new, top_left(old.size));
        let in_place = follow.in_place().unwrap();
        assert_eq!(in_place.placement.origin, (560, 300));
        follow.frame_arrived((2400, 1380));
        assert_eq!(follow.in_place(), None);
        let placed = shown_frame_placement((2400, 1380), new.size, (1, 1), true, false);
        assert_eq!((placed.origin, placed.size), ((80, 0), (2400, 1380)));
        assert!(follow.strips_filled(placed));
    }
}
