//! Where the parts of a widget window are, in its pixels: its size at a monitor's scale, the
//! edges that resize it, the room, frame and corner brackets of a widget being edited, and how the
//! widget's image sits in its window, never scaled.
//!
//! Every host measures its windows in device-independent pixels of 1/96 inch: Windows' DIPs,
//! a Wayland output's logical pixels, a Mac's points. A monitor at a scale of `s` has
//! `96 x s` of the host's pixels per inch, its `dpi` here. Android draws its desktop at its own
//! density there ([`android_density`]).

use std::time::{Duration, Instant};

use crate::widgets::{self, Placement};

/// The width of the edges a widget window is resized by, in device-independent pixels.
pub const BORDER_DIP: i32 = 6;

/// How long a press on the widget is held still before it is a long press, which edits the
/// widget as a long press does on a phone's home screen.
pub const HOLD_TO_MOVE: Duration = Duration::from_millis(500);

/// How far a finger or a pen may wander, at least, before its press is a drag rather than a
/// long press, in device-independent pixels: about Android's touch slop, as a finger is never
/// as still as a mouse.
pub const TOUCH_SLOP_DIP: u32 = 8;

/// How far the mouse may wander, at least, before its press is a drag rather than a long
/// press, in device-independent pixels: Windows' default drag threshold at 100%. A threshold
/// the system reports in unscaled pixels would be half as far at 200%, where a hand resting
/// on the mouse moves it further in pixels.
pub const MOUSE_SLOP_DIP: u32 = 4;

/// The room around a widget being edited, in device-independent pixels: for its frame
/// ([`FRAME_GAP_DIP`] out, [`BRACKET_DIP`] thick) and the reach of a press that grabs the frame
/// ([`HANDLE_HIT_DIP`]). Nothing else is drawn there: the widget is not lifted and casts no
/// shadow.
pub const EDIT_MARGIN_DIP: u32 = 16;

/// How far outside the widget's edge the frame of a widget being edited starts: the room
/// between the widget and the inner side of its corner brackets.
pub const FRAME_GAP_DIP: u32 = 6;

/// The thickness of each of the four white corner brackets that frame a widget being edited,
/// as a phone's home screen frames a widget it picked up.
pub const BRACKET_DIP: u32 = 3;

/// How far each arm of a corner bracket reaches along its edge from the corner, at most. A
/// small widget's brackets are shorter, so the four never meet.
pub const BRACKET_ARM_DIP: u32 = 18;

/// The width of the thin lines that join the brackets along the edges.
pub const FRAME_LINE_DIP: u32 = 1;

/// The width of the faint dark edge along the outer side of the frame's white strokes, which
/// keeps them visible on a white wallpaper.
pub const FRAME_OUTLINE_DIP: u32 = 1;

/// The least corner radius of the frame around a widget being edited: the radius of a
/// Windows 11 window. A widget with square corners still gets softly rounded brackets.
pub const EDIT_RADIUS_DIP: u32 = 8;

/// The largest corner radius the frame takes from a widget's own corners
/// ([`corner_radius`]). A widget whose corner is clear further in than this (a round clock,
/// a widget with a see-through background) gets the least radius instead.
pub const WIDGET_RADIUS_MAX_DIP: u32 = 32;

/// How long the frame of a widget being edited takes to fade in once the edit starts.
pub const EDIT_APPEAR: Duration = Duration::from_millis(180);

/// How far the frame of a widget whose edit began at `since` has faded in at `now`, from 0
/// to 1, easing out: quick at first, settling at the end.
pub fn appear_progress(since: Instant, now: Instant) -> f32 {
    let elapsed = now.saturating_duration_since(since).as_secs_f32();
    let t = (elapsed / EDIT_APPEAR.as_secs_f32()).clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// How far from a corner bracket a press still grabs it.
pub const HANDLE_HIT_DIP: u32 = 10;

/// The corner radius of a widget's own shape, in pixels, read from its image of `size`
/// pixels (premultiplied BGRA) on a monitor of `dpi`, so the brackets around a widget being
/// edited follow its corners. Along the diagonal of each corner, the first pixel the widget
/// covers at least half of lies `r x (1 - 1/sqrt 2)` in from a corner rounded to `r`. The
/// smallest corner found wins, kept between [`EDIT_RADIUS_DIP`] and
/// [`WIDGET_RADIUS_MAX_DIP`] and to half the widget's shorter side. A widget with no corner
/// found within that reach (round, or clear around its content) gets [`EDIT_RADIUS_DIP`].
pub fn corner_radius(image: &[u8], size: (usize, usize), dpi: u32) -> f32 {
    let (w, h) = size;
    let least = px_of_dip(EDIT_RADIUS_DIP, dpi) as f32;
    if w == 0 || h == 0 || image.len() < w * h * 4 {
        return least;
    }
    let inset = 1.0 - std::f32::consts::FRAC_1_SQRT_2;
    let most = (px_of_dip(WIDGET_RADIUS_MAX_DIP, dpi) as f32).min(w.min(h) as f32 / 2.0);
    let reach = ((most * inset).ceil() as usize).min(w / 2).min(h / 2);
    let alpha = |x: usize, y: usize| image[(y * w + x) * 4 + 3];
    let corners = [(false, false), (true, false), (false, true), (true, true)];
    let found = corners
        .iter()
        .filter_map(|&(right, bottom)| {
            (0..=reach).find(|&d| {
                let x = if right { w - 1 - d } else { d };
                let y = if bottom { h - 1 - d } else { d };
                alpha(x, y) >= 128
            })
        })
        .min();
    match found {
        Some(d) => ((d as f32 + 0.5) / inset).clamp(least, most.max(least)),
        None => least,
    }
}

/// The host's density at a scale of 100%.
pub const HOST_BASE_DPI: u32 = 96;

/// `dp` at a monitor of `dpi` (96 at a scale of 100%), in pixels, rounded to the nearest.
/// A dp is one device-independent pixel.
pub fn px_of_dip(dp: u32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { HOST_BASE_DPI } else { dpi };
    ((u64::from(dp) * u64::from(dpi) + u64::from(HOST_BASE_DPI) / 2) / u64::from(HOST_BASE_DPI))
        .min(i32::MAX as u64) as i32
}

/// `px` pixels at a monitor of `dpi`, in dp, rounded to the nearest.
pub fn dip_of_px(px: i32, dpi: u32) -> u32 {
    let dpi = if dpi == 0 { HOST_BASE_DPI } else { dpi };
    let px = px.max(0) as u64;
    ((px * u64::from(HOST_BASE_DPI) + u64::from(dpi) / 2) / u64::from(dpi)) as u32
}

/// Android's density for a monitor of `dpi`: 130 at a scale of 100%, as Android's desktop dp
/// is 1/117.23 inch and a device-independent pixel 1/96 inch.
pub fn android_density(dpi: u32) -> u32 {
    crate::compositor::window_sizing::density_for_dpi(dpi)
}

/// `dp` of Android's at a monitor of `dpi`, in pixels, rounded to the nearest: 0.819 of a
/// device-independent pixel each.
pub fn px_of_dp(dp: u32, dpi: u32) -> i32 {
    widgets::px_of(dp, android_density(dpi)).min(i32::MAX as u32) as i32
}

/// `px` pixels at a monitor of `dpi`, in Android's dp, rounded to the nearest.
pub fn dp_of_px(px: i32, dpi: u32) -> u32 {
    widgets::dp_of(px.max(0) as u32, android_density(dpi))
}

/// The size of a widget's window on a monitor of `dpi`, in pixels.
pub fn window_size(placement: &Placement, dpi: u32) -> (i32, i32) {
    (
        px_of_dp(placement.width_dp, dpi).max(1),
        px_of_dp(placement.height_dp, dpi).max(1),
    )
}

/// The placement of a window at `x`, `y` of `width` by `height` pixels on a monitor of `dpi`.
pub fn placement_of(x: i32, y: i32, width: i32, height: i32, dpi: u32) -> Placement {
    Placement {
        x,
        y,
        width_dp: dp_of_px(width, dpi).max(1),
        height_dp: dp_of_px(height, dpi).max(1),
        resized: false,
        stack: None,
    }
}

/// The smallest a widget's window may be made on a monitor of `dpi`, in pixels.
pub fn min_window_size(provider: &widgets::WidgetProvider, dpi: u32) -> (i32, i32) {
    let (width, height) = widgets::clamp_size(provider, 0, 0);
    (px_of_dp(width, dpi), px_of_dp(height, dpi))
}

/// The largest a widget's window may be made on a monitor of `dpi`, in pixels: the widget's
/// maximum, and its default along a side it cannot be resized along.
pub fn max_window_size(provider: &widgets::WidgetProvider, dpi: u32) -> (i32, i32) {
    let (width, height) = widgets::clamp_size(provider, widgets::MAX_SIDE, widgets::MAX_SIDE);
    (px_of_dp(width, dpi), px_of_dp(height, dpi))
}

/// How long a widget window waits for its first image from Android, after it opened, before
/// the window manager logs that it has none. Android draws a widget within a second of being
/// told its size, so a window still without an image after this shows only its
/// placeholder, and the log says so.
pub const NO_FRAME: Duration = Duration::from_secs(10);

/// Whether a window that has waited for an image since `waiting_since` (None: it has one) is
/// overdue at `now`, and not logged yet.
pub fn frame_overdue(waiting_since: Option<Instant>, noted: bool, now: Instant) -> bool {
    match waiting_since {
        Some(since) => !noted && now.saturating_duration_since(since) >= NO_FRAME,
        None => false,
    }
}

/// When a window that has waited for an image since `waiting_since` becomes overdue
/// ([`frame_overdue`]), for a timer set for that moment alone. `None` once its image came or
/// its wait was logged: nothing is then due, and no timer runs for it.
pub fn frame_check_at(waiting_since: Option<Instant>, noted: bool) -> Option<Instant> {
    if noted {
        return None;
    }
    waiting_since.map(|since| since + NO_FRAME)
}

/// The corner radius of a widget window's placeholder, in device-independent pixels.
const PLACEHOLDER_RADIUS_DIP: u32 = 12;

/// What a widget window shows until its first image from Android comes, or while the image
/// it has is all clear: a dark grey card with a lighter edge and rounded corners, as
/// premultiplied BGRA rows of `width` by `height` pixels on a monitor of `dpi`. It is mostly
/// opaque, so the user sees where the widget is and can grab it even when Android has not
/// drawn it yet; a window that showed nothing would look like no widget at all.
pub fn placeholder(width: usize, height: usize, dpi: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; width * height * 4];
    let radius = (px_of_dip(PLACEHOLDER_RADIUS_DIP, dpi).max(1) as usize)
        .min(width / 2)
        .min(height / 2) as i64;
    let edge = px_of_dip(1, dpi).max(1) as i64;
    let (w, h) = (width as i64, height as i64);
    // Premultiplied BGRA: #383838 at 0xd8 inside, #909090 at 0xe8 on the edge.
    let fill = [0x2f, 0x2f, 0x2f, 0xd8];
    let border = [0x83, 0x83, 0x83, 0xe8];
    for y in 0..h {
        for x in 0..w {
            // How far into a rounded corner's square the pixel is, 0 outside the squares.
            let cx = if x < radius {
                radius - x
            } else if x >= w - radius {
                x - (w - radius - 1)
            } else {
                0
            };
            let cy = if y < radius {
                radius - y
            } else if y >= h - radius {
                y - (h - radius - 1)
            } else {
                0
            };
            let in_corner = cx > 0 && cy > 0;
            if in_corner && cx * cx + cy * cy > radius * radius {
                continue;
            }
            let inner = (radius - edge).max(0);
            let on_edge = x < edge
                || y < edge
                || x >= w - edge
                || y >= h - edge
                || (in_corner && cx * cx + cy * cy > inner * inner);
            let at = ((y * w + x) * 4) as usize;
            pixels[at..at + 4].copy_from_slice(if on_edge { &border } else { &fill });
        }
    }
    pixels
}

/// Whether premultiplied BGRA `pixels` show nothing: every alpha is zero. A widget always
/// draws something, so such an image is a drawing that went wrong, and the window shows its
/// placeholder instead of a see-through hole.
pub fn all_clear(pixels: &[u8]) -> bool {
    pixels.chunks_exact(4).all(|pixel| pixel[3] == 0)
}

/// Where in a widget window a point is, which says what dragging it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// Inside the widget: input goes to Android.
    Client,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    /// Around a widget being edited, outside it: a press there ends the edit.
    Outside,
}

/// What `x`, `y` (from the window's top left corner) hits in a widget's window of `width` by
/// `height` pixels on a monitor of `dpi`, while the widget is `editing` or not. A widget
/// being edited is resized by its corner brackets and the sides of its frame
/// ([`edit_hit_test`]); one that is not, by a band of [`BORDER_DIP`] along its edges. Either
/// way only the edges the widget may be resized along (`resize_mode`) resize it, so no other
/// edge shows a resize cursor, and there is no band along the top of a widget that is not
/// resized along it: all of the rest is the widget's.
pub fn hit_test(
    editing: bool,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    dpi: u32,
    resize_mode: u32,
) -> Hit {
    if editing {
        return edit_hit_test(x, y, width, height, dpi, resize_mode);
    }
    let border = px_of_dip(BORDER_DIP as u32, dpi).max(1);
    let horizontal = resize_mode & widgets::RESIZE_HORIZONTAL != 0;
    let vertical = resize_mode & widgets::RESIZE_VERTICAL != 0;
    let left = horizontal && x < border;
    let right = horizontal && x >= width - border;
    let top = vertical && y < border;
    let bottom = vertical && y >= height - border;
    edge_of(left, right, top, bottom).unwrap_or(Hit::Client)
}

/// The edge or corner that these sides make, if any.
fn edge_of(left: bool, right: bool, top: bool, bottom: bool) -> Option<Hit> {
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => Hit::TopLeft,
        (_, true, true, _) => Hit::TopRight,
        (true, _, _, true) => Hit::BottomLeft,
        (_, true, _, true) => Hit::BottomRight,
        (true, ..) => Hit::Left,
        (_, true, ..) => Hit::Right,
        (_, _, true, _) => Hit::Top,
        (.., true) => Hit::Bottom,
        _ => return None,
    })
}

impl Hit {
    /// Whether a press here resizes the window, and along which sides: left, right, top and
    /// bottom.
    pub fn sides(self) -> Option<(bool, bool, bool, bool)> {
        Some(match self {
            Hit::Left => (true, false, false, false),
            Hit::Right => (false, true, false, false),
            Hit::Top => (false, false, true, false),
            Hit::Bottom => (false, false, false, true),
            Hit::TopLeft => (true, false, true, false),
            Hit::TopRight => (false, true, true, false),
            Hit::BottomLeft => (true, false, false, true),
            Hit::BottomRight => (false, true, false, true),
            Hit::Client | Hit::Outside => return None,
        })
    }

    /// The cursor shown over it.
    pub fn cursor(self) -> Cursor {
        match self {
            Hit::Left | Hit::Right => Cursor::SizeWestEast,
            Hit::Top | Hit::Bottom => Cursor::SizeNorthSouth,
            Hit::TopLeft | Hit::BottomRight => Cursor::SizeNorthWestSouthEast,
            Hit::TopRight | Hit::BottomLeft => Cursor::SizeNorthEastSouthWest,
            Hit::Client | Hit::Outside => Cursor::Arrow,
        }
    }
}

/// The cursors a widget window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cursor {
    Arrow,
    SizeWestEast,
    SizeNorthSouth,
    SizeNorthWestSouthEast,
    SizeNorthEastSouthWest,
}

/// The window's rectangle on the screen while it is resized by the `edge` it was pressed on:
/// it was `start` when the press went `down`, and the pointer is `at` now. The sides the edge
/// does not name stay where they were, and the size stays within `min` and `max` (width and
/// height in pixels), the sides being moved stopping where a limit is reached. The same for
/// the edges of a widget and the corner brackets of one being edited.
pub fn resize_rect(
    edge: Hit,
    start: ScreenRect,
    down: (i32, i32),
    at: (i32, i32),
    min: (i32, i32),
    max: (i32, i32),
) -> ScreenRect {
    let Some((left, right, top, bottom)) = edge.sides() else {
        return start;
    };
    let (dx, dy) = (at.0 - down.0, at.1 - down.1);
    let (min_w, min_h) = (min.0.max(1), min.1.max(1));
    let (max_w, max_h) = (max.0.max(min_w), max.1.max(min_h));
    let (mut l, mut t, mut r, mut b) = start;
    if left {
        l = (start.0 + dx).clamp(start.2 - max_w, start.2 - min_w);
    }
    if right {
        r = (start.2 + dx).clamp(start.0 + min_w, start.0 + max_w);
    }
    if top {
        t = (start.1 + dy).clamp(start.3 - max_h, start.3 - min_h);
    }
    if bottom {
        b = (start.3 + dy).clamp(start.1 + min_h, start.1 + max_h);
    }
    (l, t, r, b)
}

/// Where the parts of a widget being edited are in its window, which has
/// [`EDIT_MARGIN_DIP`] of room on every side of the widget. The widget stays exactly where
/// it is and as large as it is: it is neither lifted, moved nor scaled, and the frame is drawn
/// in the room around it.
#[derive(Debug, Clone, PartialEq)]
pub struct EditLayout {
    /// The widget's own place, left, top, width and height in the window's pixels: the same
    /// rectangle on the screen as when it is not edited.
    pub widget: (i32, i32, i32, i32),
    /// The line the frame's strokes run along, left, top, width and height: the widget grown
    /// on each side by [`FRAME_GAP_DIP`] and half a bracket's thickness, so the inner side of
    /// each bracket is [`FRAME_GAP_DIP`] outside the widget's edge.
    pub frame: (f32, f32, f32, f32),
    /// The thickness of a corner bracket, in pixels.
    pub thick: f32,
    /// The thickness of the thin lines between the brackets, in pixels.
    pub thin: f32,
    /// The four corner brackets of the frame, top left, top right, bottom left and bottom
    /// right.
    pub brackets: [Bracket; 4],
}

impl EditLayout {
    /// The outer edge of the frame's brackets, left, top, right and bottom in the window's
    /// pixels, rounded outwards: what the widget's card is placed against.
    pub fn outer(&self) -> (i32, i32, i32, i32) {
        let (x, y, w, h) = self.frame;
        let half = self.thick / 2.0;
        (
            (x - half).floor() as i32,
            (y - half).floor() as i32,
            (x + w + half).ceil() as i32,
            (y + h + half).ceil() as i32,
        )
    }
}

/// One corner bracket of the frame around a widget being edited: an L that bends around a
/// corner of the widget, its arms along the two edges that meet there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bracket {
    /// The corner it bends around: [`Hit::TopLeft`], [`Hit::TopRight`], [`Hit::BottomLeft`]
    /// or [`Hit::BottomRight`].
    pub corner: Hit,
    /// That corner of the frame's line ([`EditLayout::frame`]), in the window's pixels.
    pub at: (f32, f32),
    /// How far each arm reaches along its edge from the corner.
    pub arm: f32,
    /// What dragging it does: the corner for a widget resized both ways, the side it is on
    /// for one resized along one axis only, and nothing for a widget that cannot be resized,
    /// whose brackets only frame it.
    pub resize: Option<Hit>,
}

impl Bracket {
    /// How far the point `x`, `y` is from the bracket's L, in pixels.
    pub fn distance(&self, x: f32, y: f32) -> f32 {
        let (cx, cy) = self.at;
        let (sx, sy) = self.inward();
        let along = |from: f32, to: f32, p: f32| {
            let (low, high) = if from <= to { (from, to) } else { (to, from) };
            p.clamp(low, high)
        };
        // The arm along the top or bottom edge, then the one along the left or right edge.
        let hx = along(cx, cx + sx * self.arm, x);
        let horizontal = ((x - hx).powi(2) + (y - cy).powi(2)).sqrt();
        let vy = along(cy, cy + sy * self.arm, y);
        let vertical = ((x - cx).powi(2) + (y - vy).powi(2)).sqrt();
        horizontal.min(vertical)
    }

    /// Which way its arms point from its corner: +1 to the right or down, -1 to the left or
    /// up.
    pub fn inward(&self) -> (f32, f32) {
        match self.corner {
            Hit::TopRight => (-1.0, 1.0),
            Hit::BottomLeft => (1.0, -1.0),
            Hit::BottomRight => (-1.0, -1.0),
            _ => (1.0, 1.0),
        }
    }
}

/// What dragging the bracket on `corner` does for a widget resized as `resize_mode` allows.
fn bracket_resize(corner: Hit, resize_mode: u32) -> Option<Hit> {
    let horizontal = resize_mode & widgets::RESIZE_HORIZONTAL != 0;
    let vertical = resize_mode & widgets::RESIZE_VERTICAL != 0;
    let (left, top) = match corner {
        Hit::TopLeft => (true, true),
        Hit::TopRight => (false, true),
        Hit::BottomLeft => (true, false),
        _ => (false, false),
    };
    edge_of(
        horizontal && left,
        horizontal && !left,
        vertical && top,
        vertical && !top,
    )
}

/// The room around a widget being edited on a monitor of `dpi`, in pixels.
pub fn edit_margin(dpi: u32) -> i32 {
    px_of_dip(EDIT_MARGIN_DIP, dpi)
}

/// The parts of a widget being edited in a window of `width` by `height` pixels (the widget
/// and its margin) on a monitor of `dpi`, its brackets resizing it along the edges
/// `resize_mode` allows.
pub fn edit_layout(width: i32, height: i32, dpi: u32, resize_mode: u32) -> EditLayout {
    let margin = edit_margin(dpi);
    let (w, h) = ((width - 2 * margin).max(1), (height - 2 * margin).max(1));
    let thick = px_of_dip(BRACKET_DIP, dpi).max(2) as f32;
    let thin = px_of_dip(FRAME_LINE_DIP, dpi).max(1) as f32;
    let out = px_of_dip(FRAME_GAP_DIP, dpi) as f32 + thick / 2.0;
    let frame = (
        margin as f32 - out,
        margin as f32 - out,
        w as f32 + 2.0 * out,
        h as f32 + 2.0 * out,
    );
    let (left, top) = (frame.0, frame.1);
    let (right, bottom) = (frame.0 + frame.2, frame.1 + frame.3);
    // A third of the shorter side at most, so the brackets of a small widget never meet.
    let arm = (px_of_dip(BRACKET_ARM_DIP, dpi) as f32).min(frame.2.min(frame.3) / 3.0);
    let bracket = |corner: Hit, at: (f32, f32)| Bracket {
        corner,
        at,
        arm,
        resize: bracket_resize(corner, resize_mode),
    };
    EditLayout {
        widget: (margin, margin, w, h),
        frame,
        thick,
        thin,
        brackets: [
            bracket(Hit::TopLeft, (left, top)),
            bracket(Hit::TopRight, (right, top)),
            bracket(Hit::BottomLeft, (left, bottom)),
            bracket(Hit::BottomRight, (right, bottom)),
        ],
    }
}

/// What `x`, `y` (from the window's top left corner) hits in the window of a widget being
/// edited, `width` by `height` pixels on a monitor of `dpi`: a corner bracket or a side of
/// the frame resizes it along the edges `resize_mode` allows, inside the frame is the widget
/// (a drag moves it), and around it is [`Hit::Outside`].
pub fn edit_hit_test(x: i32, y: i32, width: i32, height: i32, dpi: u32, resize_mode: u32) -> Hit {
    let layout = edit_layout(width, height, dpi, resize_mode);
    let reach = px_of_dip(HANDLE_HIT_DIP, dpi) as f32;
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let nearest = layout
        .brackets
        .iter()
        .filter_map(|bracket| Some((bracket.resize?, bracket.distance(px, py))))
        .filter(|(_, distance)| *distance <= reach)
        .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((hit, _)) = nearest {
        return hit;
    }
    // The frame's line, in whole pixels: a side of it resizes, a band either side of it.
    let (fx, fy, fw, fh) = layout.frame;
    let (lx, ly) = (fx.round() as i32, fy.round() as i32);
    let (lw, lh) = ((fx + fw).round() as i32 - lx, (fy + fh).round() as i32 - ly);
    let band = px_of_dip(BORDER_DIP as u32, dpi).max(1);
    let horizontal = resize_mode & widgets::RESIZE_HORIZONTAL != 0;
    let vertical = resize_mode & widgets::RESIZE_VERTICAL != 0;
    let within_x = x >= lx - band && x < lx + lw + band;
    let within_y = y >= ly - band && y < ly + lh + band;
    if within_x && within_y {
        let left = horizontal && x < lx + band;
        let right = horizontal && x >= lx + lw - band;
        let top = vertical && y < ly + band;
        let bottom = vertical && y >= ly + lh - band;
        if let Some(edge) = edge_of(left, right, top, bottom) {
            return edge;
        }
    }
    if x >= lx && x < lx + lw && y >= ly && y < ly + lh {
        Hit::Client
    } else {
        Hit::Outside
    }
}

/// How far a press may move and still be a long press, at `drag` (the system's drag
/// threshold): that, or [`MOUSE_SLOP_DIP`] for the mouse and [`TOUCH_SLOP_DIP`] for a finger
/// or a pen at the monitor's scale when that is more.
pub fn press_threshold(drag: (i32, i32), touch: bool, dpi: u32) -> (i32, i32) {
    let slop = px_of_dip(
        if touch {
            TOUCH_SLOP_DIP
        } else {
            MOUSE_SLOP_DIP
        },
        dpi,
    );
    (drag.0.max(slop), drag.1.max(slop))
}

/// A circle in a window's pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Circle {
    pub cx: f32,
    pub cy: f32,
    pub radius: f32,
}

impl Circle {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (dx, dy) = (x - self.cx, y - self.cy);
        dx * dx + dy * dy <= self.radius * self.radius
    }

    /// The square of whole pixels around it: left, top, right and bottom.
    pub fn bounds(&self) -> (i32, i32, i32, i32) {
        (
            (self.cx - self.radius).floor() as i32,
            (self.cy - self.radius).floor() as i32,
            (self.cx + self.radius).ceil() as i32,
            (self.cy + self.radius).ceil() as i32,
        )
    }
}

/// A widget's image of `from` (width and height) shown in `to` pixels, premultiplied BGRA:
/// never scaled, as Android draws it at the size it was told, and an image of another size
/// is one drawn before a resize. Stretched to the new size it looked distorted until the
/// next image came; instead it keeps its own pixels from the top left corner, and the room
/// it does not fill stays clear. The next image, of the new size, fills it.
pub fn unscaled(image: &[u8], from: (usize, usize), to: (usize, usize)) -> Vec<u8> {
    if from == to && image.len() == from.0 * from.1 * 4 {
        return image.to_vec();
    }
    unscaled_at(image, from, to, (0, 0))
}

/// The same with the image's top left corner `at` pixels into the room: a widget being
/// being edited sits inside the room of its edit, at its own size.
pub fn unscaled_at(
    image: &[u8],
    from: (usize, usize),
    to: (usize, usize),
    at: (usize, usize),
) -> Vec<u8> {
    let (fw, fh) = from;
    let (tw, th) = to;
    let mut pixels = vec![0u8; tw * th * 4];
    let w = fw.min(tw.saturating_sub(at.0));
    let h = fh.min(th.saturating_sub(at.1));
    for row in 0..h {
        let src = row * fw * 4;
        let dst = ((row + at.1) * tw + at.0) * 4;
        if let (Some(src), Some(dst)) = (
            image.get(src..src + w * 4),
            pixels.get_mut(dst..dst + w * 4),
        ) {
            dst.copy_from_slice(src);
        }
    }
    pixels
}

/// Keeps every pixel of a widget's premultiplied BGRA `pixels` clickable: one the widget
/// leaves clear gets an alpha of 1, which shows nothing but still takes the pointer. Nothing
/// else is drawn over the widget.
pub fn keep_clickable(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        if pixel[3] == 0 {
            pixel[3] = 1;
        }
    }
}

/// A rectangle in screen pixels: left, top, right and bottom.
pub type ScreenRect = (i32, i32, i32, i32);

/// Where a window of `width` by `height` pixels asked for at `x`, `y` goes so the user can
/// reach it: where asked when enough of it is on a monitor's work area, else moved into the
/// first work area, as after a monitor was unplugged.
pub fn reachable_origin(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    areas: &[ScreenRect],
) -> (i32, i32) {
    const ENOUGH: i32 = 48;
    let on_screen = areas.iter().any(|&(left, top, right, bottom)| {
        let w = (x + width).min(right) - x.max(left);
        let h = (y + height).min(bottom) - y.max(top);
        w >= ENOUGH.min(width) && h >= ENOUGH.min(height) && y >= top - ENOUGH / 2
    });
    if on_screen || areas.is_empty() {
        return (x, y);
    }
    let (left, top, right, bottom) = areas[0];
    (
        x.clamp(left, (right - width).max(left)),
        y.clamp(top, (bottom - height).max(top)),
    )
}

/// A point in a widget's window, in the pixels of its frame of `frame` pixels, which may be
/// of another size than the window while a resize has not reached Android yet. The frame is
/// shown unscaled from the window's top left corner ([`unscaled`]), so a point is the same
/// pixel of it, kept inside it.
pub fn to_frame(x: i32, y: i32, frame: (u32, u32)) -> (f32, f32) {
    (
        (x as f32).clamp(0.0, frame.0 as f32),
        (y as f32).clamp(0.0, frame.1 as f32),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::{RESIZE_HORIZONTAL, RESIZE_VERTICAL};

    /// A window waiting for its first image needs one check, when its wait would be logged;
    /// one that has an image, or whose wait was logged, needs none, so nothing runs on a
    /// period while the widgets' images are there.
    #[test]
    fn nfr3_a_widget_window_needs_a_frame_check_only_while_it_waits_for_its_first_image() {
        let opened = Instant::now();
        assert_eq!(frame_check_at(Some(opened), false), Some(opened + NO_FRAME));
        assert!(frame_overdue(Some(opened), false, opened + NO_FRAME));
        assert_eq!(frame_check_at(Some(opened), true), None);
        assert_eq!(frame_check_at(None, false), None);
    }

    /// A widget being edited is framed by four corner brackets on the corners of its frame,
    /// and a resize starts on them: from a corner for a widget resized both ways,
    /// from the side for one resized along one axis, and not at all for one that cannot be
    /// resized.
    #[test]
    fn fr12_a_widget_being_edited_is_framed_by_corner_brackets_that_start_a_resize() {
        let dpi = 96;
        let margin = edit_margin(dpi);
        let (width, height) = (180 + 2 * margin, 110 + 2 * margin);
        let both = RESIZE_HORIZONTAL | RESIZE_VERTICAL;
        let layout = edit_layout(width, height, dpi, both);
        let (fx, fy, fw, fh) = layout.frame;
        let (lx, ly, lw, lh) = (fx as i32, fy as i32, fw as i32, fh as i32);
        let corners: Vec<Hit> = layout.brackets.iter().map(|b| b.corner).collect();
        assert_eq!(
            corners,
            [
                Hit::TopLeft,
                Hit::TopRight,
                Hit::BottomLeft,
                Hit::BottomRight
            ]
        );
        assert_eq!(layout.brackets[0].at, (fx, fy));
        assert_eq!(layout.brackets[3].at, (fx + fw, fy + fh));
        assert_eq!(
            layout.brackets[0].arm,
            px_of_dip(BRACKET_ARM_DIP, dpi) as f32
        );
        // On a bracket's arm, a little way from the corner, a drag resizes from the corner.
        let on_top_left = (lx + 12, ly - 1);
        assert_eq!(
            edit_hit_test(on_top_left.0, on_top_left.1, width, height, dpi, both),
            Hit::TopLeft
        );
        let on_bottom_right = (lx + lw + 1, ly + lh - 12);
        assert_eq!(
            edit_hit_test(
                on_bottom_right.0,
                on_bottom_right.1,
                width,
                height,
                dpi,
                both
            ),
            Hit::BottomRight
        );
        // Sideways only: the same bracket resizes its side.
        assert_eq!(
            edit_hit_test(
                on_top_left.0,
                on_top_left.1,
                width,
                height,
                dpi,
                RESIZE_HORIZONTAL
            ),
            Hit::Left
        );
        assert_eq!(
            edit_hit_test(
                on_top_left.0,
                on_top_left.1,
                width,
                height,
                dpi,
                RESIZE_VERTICAL
            ),
            Hit::Top
        );
        // A widget that cannot be resized keeps its brackets, which resize nothing.
        let fixed = edit_layout(width, height, dpi, 0);
        assert!(fixed.brackets.iter().all(|b| b.resize.is_none()));
        assert!(
            edit_hit_test(on_top_left.0, on_top_left.1, width, height, dpi, 0)
                .sides()
                .is_none()
        );
        // The middle stays the widget's, so a drag there moves it.
        assert_eq!(
            edit_hit_test(width / 2, height / 2, width, height, dpi, both),
            Hit::Client
        );
        // Far around it is outside, which ends the edit.
        assert_eq!(
            edit_hit_test(0, height / 2, width, height, dpi, both),
            Hit::Outside
        );
    }

    /// The brackets of a small widget stay a third of its shorter side, so they never meet.
    #[test]
    fn fr12_the_brackets_of_a_small_widget_never_meet() {
        let dpi = 192;
        let margin = edit_margin(dpi);
        let layout = edit_layout(60 + 2 * margin, 40 + 2 * margin, dpi, 3);
        let (_, _, lw, lh) = layout.frame;
        assert!(layout.brackets[0].arm * 2.0 < lw.min(lh));
    }

    /// The frame follows the widget's own corners: a widget rounded to 24 pixels gets
    /// brackets rounded so, a square one the least radius, and one clear in its corners
    /// (round) the least radius too.
    #[test]
    fn fr12_the_frame_follows_the_widgets_own_corners() {
        let rounded = |radius: f32, size: usize| -> Vec<u8> {
            let mut pixels = vec![0u8; size * size * 4];
            for y in 0..size {
                for x in 0..size {
                    let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                    let dx = (radius - cx).max(cx - (size as f32 - radius)).max(0.0);
                    let dy = (radius - cy).max(cy - (size as f32 - radius)).max(0.0);
                    if (dx * dx + dy * dy).sqrt() <= radius {
                        pixels[(y * size + x) * 4 + 3] = 255;
                    }
                }
            }
            pixels
        };
        let found = corner_radius(&rounded(24.0, 120), (120, 120), 96);
        assert!((found - 24.0).abs() <= 3.0, "{found}");
        let square = vec![255u8; 120 * 120 * 4];
        assert_eq!(
            corner_radius(&square, (120, 120), 96),
            px_of_dip(EDIT_RADIUS_DIP, 96) as f32
        );
        let clear = vec![0u8; 120 * 120 * 4];
        assert_eq!(
            corner_radius(&clear, (120, 120), 96),
            px_of_dip(EDIT_RADIUS_DIP, 96) as f32
        );
    }

    /// Editing a widget does not lift it: the widget's rectangle in the grown window is the
    /// window's old rectangle, at 100 % and at 200 %, so on the screen it neither moves nor
    /// changes size.
    #[test]
    fn fr12_editing_a_widget_keeps_its_rectangle() {
        for dpi in [96, 192] {
            let margin = edit_margin(dpi);
            let (w, h) = (180, 110);
            let layout = edit_layout(w + 2 * margin, h + 2 * margin, dpi, 3);
            assert_eq!(layout.widget, (margin, margin, w, h), "at {dpi} dpi");
            // The window grows by the margin on each side, so the widget's corner on the screen
            // is the window's corner before the edit.
            let origin = (500, 300);
            let grown = (origin.0 - margin, origin.1 - margin);
            assert_eq!(
                (grown.0 + layout.widget.0, grown.1 + layout.widget.1),
                origin
            );
            // The frame fits in the room around it.
            let (left, top, right, bottom) = layout.outer();
            assert!(left >= 0 && top >= 0);
            assert!(right <= w + 2 * margin && bottom <= h + 2 * margin);
        }
    }

    /// The frame has the sizes of a phone's: brackets 3 dp thick with arms of 18 dp, their
    /// inner side 6 dp outside the widget, joined by lines 1 dp thick; at 200 % each twice
    /// as many pixels.
    #[test]
    fn fr12_the_frame_strokes_have_the_reference_sizes() {
        for (dpi, scale) in [(96, 1.0), (192, 2.0)] {
            let margin = edit_margin(dpi);
            let layout = edit_layout(300 + 2 * margin, 200 + 2 * margin, dpi, 3);
            assert_eq!(layout.thick, 3.0 * scale);
            assert_eq!(layout.thin, 1.0 * scale);
            assert_eq!(layout.brackets[0].arm, 18.0 * scale);
            // The inner side of the bracket on the top left corner is 6 dp outside the widget.
            let inner = layout.frame.0 + layout.thick / 2.0;
            assert_eq!(margin as f32 - inner, 6.0 * scale);
        }
    }
}
