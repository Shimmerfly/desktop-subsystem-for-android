//! How a task window's size and scale follow the user, and how its task follows the window.
//!
//! One guest pixel is one pixel of the window. A task's frames are shown 1:1, so they are as
//! sharp on a monitor at 200% as at 100%. What keeps an app the same size to the eye across
//! monitors is its density: the task draws at [`density_for_dpi`] of its window's monitor,
//! so a task that moves from a 100% to a 200% monitor draws at 262 dpi into about twice the
//! pixels, and its text stays sharp instead of being scaled up.
//!
//! The guest has one display, but density is set per task, so two windows on monitors of
//! different scales each get the density of their own monitor.
//!
//! That is the app way ([`ScalingMode::App`]). A task takes its new monitor's density once
//! per move, when the move ends, and never while the user drags the window: during the
//! move it keeps the density it draws at and its window shows it scaled, as the system way
//! does. When the move ends the task is asked for the monitor's density and for the
//! window's client size at it, 1:1, so the window keeps exactly its size in pixels and only
//! the app lays itself out again. The window goes on showing the last frame, scaled to fill
//! it, until the guest reports the task at the new density.
//!
//! Android relaunches an activity whose density
//! changes unless the app says it handles that itself, and no app may be restarted for a
//! move, so a task whose app does not say so keeps its density, and its window shows its
//! frames scaled to the new monitor instead ([`ScalingMode::System`]): a task at 130 dpi on a
//! 200% monitor is shown at 262 window pixels per 130 task pixels, the size a task drawn there
//! at 262 dpi would be. The window's client area is then in window pixels and the task's size in task pixels, and
//! [`WindowSizing::scale`] turns one into the other. A window opens at 1:1, and takes a scale
//! from the first monitor scale it reports.
//!
//! [`WindowSizing`] holds one window's side of this. The platform tells it what the user and
//! the window manager did (a new client size, a new monitor scale, a drag starting or
//! ending) and carries out what it returns: a request to the guest, or a size the window
//! must take. It names no window system, so a window process of any platform can use it.

use std::time::{Duration, Instant};

use super::manager_looks::earliest;
use super::task_windows::{fit_within, window_size};
pub use crate::app_windows::ScalingMode;
use crate::tasks::{Bounds, Task, TaskRequest};

/// How large a window shows each of its task's pixels: `.0` window pixels per `.1` task
/// pixels, in lowest terms. `(1, 1)` is 1:1.
pub type Scale = (u32, u32);

/// The scale that shows a task drawn at `task_density` the size a task drawn at
/// `window_density` would be: `window_density` over `task_density`, in lowest terms. 1:1 when
/// either is unknown (0).
pub fn scale_between(window_density: u32, task_density: u32) -> Scale {
    if window_density == 0 || task_density == 0 || window_density == task_density {
        return (1, 1);
    }
    let (mut a, mut b) = (window_density, task_density);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    (window_density / a, task_density / a)
}

/// `length` task pixels in window pixels at `scale`, rounded to the nearest.
pub fn to_window_length(length: u32, (numerator, denominator): Scale) -> u32 {
    if numerator == denominator || denominator == 0 {
        return length;
    }
    ((u64::from(length) * u64::from(numerator) + u64::from(denominator) / 2)
        / u64::from(denominator))
    .min(u64::from(u32::MAX)) as u32
}

/// `length` window pixels in task pixels at `scale`, rounded to the nearest.
pub fn to_task_length(length: u32, (numerator, denominator): Scale) -> u32 {
    to_window_length(length, (denominator, numerator))
}

/// `size` task pixels in window pixels at `scale`, never smaller than one pixel.
pub fn to_window_size((width, height): (u32, u32), scale: Scale) -> (u32, u32) {
    (
        to_window_length(width, scale).max(1),
        to_window_length(height, scale).max(1),
    )
}

/// `size` window pixels in task pixels at `scale`, never smaller than one pixel.
pub fn to_task_size((width, height): (u32, u32), scale: Scale) -> (u32, u32) {
    (
        to_task_length(width, scale).max(1),
        to_task_length(height, scale).max(1),
    )
}

/// The client size a frame (or task) of `size` task pixels fills at `scale`, given the client
/// sizes the window has or asked for (`views`). A window size goes to the guest rounded to
/// whole task pixels, and that task size rounded back can land a pixel off the window size it
/// came from (at 131:65 a 1009 pixel window asks for 501, and 501 is 1010 again). So a frame
/// of the size a view was turned into is that view, not the size rounded back: otherwise the
/// window would take a size a pixel off the one the user dragged to, and the frame it asked
/// for would never count as its size. Any other frame is its size at `scale`.
///
/// A frame of exactly a view's own size, which no view turns into at `scale`, is that view
/// 1:1: the task already draws at its new monitor's density. At the end of a move the task
/// is asked for the window's size 1:1 together with the new density, and its first frame at
/// that density can come before the guest reports the density, while the window still
/// shows the task at the move's scale. Measured at that scale the frame would be the ratio of
/// the two densities too large for one frame, and the window would follow it. A frame drawn
/// at the old density is never of a view's own size: the task was asked for each view turned
/// into task pixels at the scale.
pub fn window_size_of(size: (u32, u32), scale: Scale, views: &[(u32, u32)]) -> (u32, u32) {
    let real = |view: &(u32, u32)| view.0 != 0 && view.1 != 0;
    views
        .iter()
        .copied()
        .find(|view| real(view) && to_task_size(*view, scale) == size)
        .or_else(|| {
            views
                .iter()
                .copied()
                .find(|view| real(view) && *view == size)
        })
        .unwrap_or_else(|| to_window_size(size, scale))
}

/// A rectangle in task pixels in window pixels at `scale`.
pub fn to_window_rect(rect: Bounds, (numerator, denominator): Scale) -> Bounds {
    let at = |v: i32| -> i32 {
        if numerator == denominator || denominator == 0 {
            return v;
        }
        let scaled = (i64::from(v) * i64::from(numerator)).div_euclid(i64::from(denominator));
        scaled.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    };
    Bounds {
        left: at(rect.left),
        top: at(rect.top),
        right: at(rect.right),
        bottom: at(rect.bottom),
    }
}

/// A position `position` task pixels from the task's top left, in window pixels from the
/// client area's top left at `scale`, unrounded: where the window shows that task pixel. A
/// scale with a 0 in it is 1:1.
pub fn to_window_position(position: f64, (numerator, denominator): Scale) -> f64 {
    if numerator == denominator || numerator == 0 || denominator == 0 {
        position
    } else {
        position * f64::from(numerator) / f64::from(denominator)
    }
}

/// A position `position` window pixels from the client area's top left, in task pixels from
/// the task's top left at `scale`, unrounded: the task pixel the window shows there. The
/// inverse of [`to_window_position`].
pub fn to_task_position(position: f64, (numerator, denominator): Scale) -> f64 {
    to_window_position(position, (denominator, numerator))
}

/// A monitor's dots per inch at a scale of 100%: a host device-independent pixel (DIP) is
/// 1/96 inch.
pub const BASE_DPI: u32 = 96;

/// The density at which an app draws one pixel per density-independent pixel (Android's
/// `DENSITY_DEFAULT`): a length in dp is `dp x density / 160` pixels.
pub const BASE_DENSITY: u32 = 160;

/// Android's density per unit of monitor scale, before rounding: 131 dpi at 100%.
///
/// Android sizes a desktop monitor's touch target at 48 dp for 10.4 mm, so its desktop dp is
/// 10.4 / 48 mm, or 1/117.23 inch (the default density of Android 16's external displays). A
/// host DIP is 1/96 inch at a scale of 100% and 1/96 inch times the scale `s` at `s`. A dp is
/// then `density / 160` pixels of a monitor of `96 x s` pixels per inch when
/// `density = 96 x s x (10.4 / 25.4) x (160 / 48) = 131.0 x s`, and 1 dp = 0.819 DIP. An app's
/// buttons, icons and margins come out at the size of a host app's: the phone's dp (1/160
/// inch) makes them too small, and one dp per DIP (WSA) leaves them at their touch size.
/// Text follows the same ratio, so the guest's font scale is the host's text size alone
/// ([`crate::guest_display::font_scale`]).
pub const DENSITY_PER_SCALE: u32 = 131;

/// Android's density on a monitor at a scale of 100%: [`density_for_dpi`] of [`BASE_DPI`].
pub const DENSITY_AT_BASE_DPI: u32 = 130;

/// How long the guest has to take a size the host asked for before the window follows the
/// size the guest did take instead. The agent reports the size it is giving a task as soon
/// as it asks for it, so the answer normally arrives in a few milliseconds; this is for a
/// guest that cannot give the size at all.
pub const SETTLE: Duration = Duration::from_secs(2);

/// The pace of a window manager's looks at its windows' timers ([`WindowSizing::tick`],
/// [`WindowSizing::settle`]) and for window hosts that are late: at most one look in this
/// time. A quarter of [`SETTLE`], so a size the guest did not take is followed within a
/// little more than [`SETTLE`] on every host. A window manager that looks only when an event
/// came or a timer is due paces its looks with
/// [`ManagerLooks`](super::manager_looks::ManagerLooks).
pub const MANAGER_TICK: Duration = Duration::from_millis(500);

/// How long a window host may take to show a frame before the next one goes to it without
/// its answer, on every host.
pub const PRESENT_WAIT: Duration = Duration::from_millis(500);

/// The density a task draws at on a monitor of `dpi`, so it looks the size it would at 100%:
/// [`DENSITY_PER_SCALE`] times the monitor's scale, rounded to the nearest dpi and then down
/// to an even number: 130 at 96 dpi (100%), 164 at 120
/// (125%), 196 at 144 (150%), 228 at 168 (175%), 262 at 192 (200%), 328 at 240 (250%). A
/// monitor that reports no DPI counts as 100%.
pub fn density_for_dpi(dpi: u32) -> u32 {
    let dpi = if dpi == 0 { BASE_DPI } else { dpi };
    let density = (u64::from(dpi) * u64::from(DENSITY_PER_SCALE) + u64::from(BASE_DPI) / 2)
        / u64::from(BASE_DPI);
    (density & !1).min(u64::from(u32::MAX - 1)) as u32
}

/// `dp` density-independent pixels of an app drawn at `density`, in pixels, rounded to the
/// nearest. A density of 0 counts as the density at 100%.
pub fn dp_to_px(dp: u32, density: u32) -> u32 {
    let density = if density == 0 {
        DENSITY_AT_BASE_DPI
    } else {
        density
    };
    ((u64::from(dp) * u64::from(density) + u64::from(BASE_DENSITY) / 2) / u64::from(BASE_DENSITY))
        .min(u64::from(u32::MAX)) as u32
}

/// `px` pixels of an app drawn at `density`, in its density-independent pixels, rounded to
/// the nearest. A density of 0 counts as the density at 100%.
pub fn px_to_dp(px: u32, density: u32) -> u32 {
    let density = if density == 0 {
        DENSITY_AT_BASE_DPI
    } else {
        density
    };
    ((u64::from(px) * u64::from(BASE_DENSITY) + u64::from(density) / 2) / u64::from(density))
        .min(u64::from(u32::MAX)) as u32
}

/// `dip` host device-independent pixels on a monitor of `dpi`, in its pixels, rounded to the
/// nearest. A monitor that reports no DPI counts as 100%.
pub fn dip_to_px(dip: u32, dpi: u32) -> u32 {
    let dpi = if dpi == 0 { BASE_DPI } else { dpi };
    ((u64::from(dip) * u64::from(dpi) + u64::from(BASE_DPI) / 2) / u64::from(BASE_DPI))
        .min(u64::from(u32::MAX)) as u32
}

/// `size`, drawn at density `from`, rescaled to density `to`: the same size in
/// density-independent pixels. Unchanged when either density is unknown (0).
pub fn rescale(size: (u32, u32), from: u32, to: u32) -> (u32, u32) {
    if from == 0 || to == 0 || from == to {
        return size;
    }
    let scale = |length: u32| {
        let scaled = (u64::from(length) * u64::from(to) + u64::from(from) / 2) / u64::from(from);
        scaled.clamp(1, u64::from(u32::MAX)) as u32
    };
    (scale(size.0), scale(size.1))
}

/// `size` cut down to `max` in each direction, when there is a limit.
pub fn clamp_size(size: (u32, u32), max: Option<(u32, u32)>) -> (u32, u32) {
    match max {
        Some((width, height)) => (size.0.min(width.max(1)), size.1.min(height.max(1))),
        None => size,
    }
}

/// The size the guest gives a task asked to take `asked`: no less than its smallest size
/// `min` and no more than its largest `max` in each direction, the largest winning where the
/// two cross, as the agent sizes a task.
pub fn guest_choice(
    asked: (u32, u32),
    min: Option<(u32, u32)>,
    max: Option<(u32, u32)>,
) -> (u32, u32) {
    let fit = |length: u32, min: Option<u32>, max: Option<u32>| {
        let max = max.map_or(u32::MAX, |max| max.max(1));
        let min = min.unwrap_or(1).clamp(1, max);
        length.clamp(min, max)
    };
    (
        fit(asked.0, min.map(|m| m.0), max.map(|m| m.0)),
        fit(asked.1, min.map(|m| m.1), max.map(|m| m.1)),
    )
}

/// Where a maximised window of `outer` pixels goes, along one direction, on a work area
/// that starts at `start` and is `area` pixels long, when the window's border on that side
/// is `border` pixels thick. A maximised window smaller than the work area is centred on it
/// rather than left in its corner. A window that fills the work area hangs its border off the
/// work area's edge, so its client area starts exactly at `start`. That holds wherever the
/// window was before: a maximised window that takes a frame of the work area's size while it
/// still stands where a smaller one was centred goes to the work area's edge, rather than
/// staying put and running off the screen.
pub fn maximized_position(start: i32, area: i32, outer: i32, border: i32) -> i32 {
    if outer >= area {
        return start - border;
    }
    start + (area - outer) / 2
}

/// The outer size a maximised task window takes on a monitor whose work area is `work`
/// pixels, when the borders a maximised window hangs off the work area's edges add up to
/// `frame` pixels in each direction: its client area is the whole work area, and never the
/// whole monitor. The taskbar stays visible, and the guest is asked for the work area's size.
///
/// Windows does not give a task window that size by itself. It proposes a maximised size
/// measured on the primary monitor, and the client area of a window whose title bar is drawn
/// in its client area can come out as large as the monitor, under the taskbar. So the window
/// keeps every maximised size to this one, on its own monitor: on a monitor smaller than the
/// primary one, a size measured on the primary would also reach past its screen's edge.
pub fn maximized_outer(work: (i32, i32), frame: (i32, i32)) -> (i32, i32) {
    ((work.0 + frame.0).max(1), (work.1 + frame.1).max(1))
}

/// Where a window goes when it turns to the orientation its task's top activity declares, or
/// back from it: `old` is its outer rectangle now, `client` the client area it turns to, `frame`
/// what its frame adds around the client area (width, height), and `area` its monitor's work
/// area. Rectangles are (x, y, width, height), all in one unit and one direction of y.
///
/// The client area keeps its shape and shrinks only as far as the window must to fit in the
/// work area. The window keeps its centre, and moves only as far as an edge would leave the
/// work area. Returns the outer rectangle and the client area it holds.
pub fn turned_rect(
    old: (i32, i32, i32, i32),
    client: (u32, u32),
    frame: (i32, i32),
    area: (i32, i32, i32, i32),
) -> ((i32, i32, i32, i32), (u32, u32)) {
    let room = (
        (area.2 - frame.0).max(1) as u32,
        (area.3 - frame.1).max(1) as u32,
    );
    let client = super::task_windows::fit_within(client, room);
    let outer = (client.0 as i32 + frame.0, client.1 as i32 + frame.1);
    let place = |old_start: i32, old_length: i32, length: i32, start: i32, room: i32| {
        let centred = old_start + old_length / 2 - length / 2;
        centred.min(start + room - length).max(start)
    };
    let x = place(old.0, old.2, outer.0, area.0, area.2);
    let y = place(old.1, old.3, outer.1, area.1, area.3);
    ((x, y, outer.0, outer.1), client)
}

/// What the window system is doing with a window when a size is proposed for it, as far as
/// whose size it is goes ([`size_is_held`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SizeProposal {
    /// The window is maximised.
    pub maximized: bool,
    /// The window fills its monitor without a frame (full screen).
    pub fills_monitor: bool,
    /// The user is dragging one of the window's edges.
    pub user_sizing: bool,
    /// The window gives itself the size: for a frame of the task, for a change of mode, for
    /// a new monitor scale, or for a size the guest gave the task on its own.
    pub host_sizing: bool,
    /// The proposed size is not the size the window has when it is restored, outside all of
    /// the above: the desktop snapped the window to a part of its monitor.
    pub off_normal_size: bool,
}

/// Whether a window keeps the size the desktop gives it whatever size the guest gives its
/// task: while it is maximised, snapped or full screen. The desktop chose that size for the
/// window's place on the monitor, so a frame the guest keeps smaller (its display holds no
/// more) is shown in the window ([`frame_placement`]) rather than the window shrinking to it
/// and leaving its place. Only a size the user drags to, or one the window gives itself,
/// takes the size the guest gave the task as its answer.
pub fn size_is_held(proposal: SizeProposal) -> bool {
    if proposal.maximized || proposal.fills_monitor {
        return true;
    }
    if proposal.user_sizing || proposal.host_sizing {
        return false;
    }
    proposal.off_normal_size
}

/// Where a window shows its task's frame: at `scale` (window pixels per task pixels), with
/// its top left at `origin` in the client area, filling `size` of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramePlacement {
    pub scale: Scale,
    pub origin: (u32, u32),
    pub size: (u32, u32),
}

impl FramePlacement {
    /// The point of the frame a point of the client area (`position`, in window pixels) is
    /// on, in window pixels from the frame's top left at [`Self::scale`]. A point in the
    /// client area but beside the frame is on the frame's nearest edge, so a click there
    /// never reaches past the task on the guest's display. A point outside the client area
    /// (the mouse dragged out while a button is down) keeps going.
    pub fn to_frame(&self, (x, y): (f64, f64), view: (u32, u32)) -> (f64, f64) {
        let axis = |position: f64, origin: u32, size: u32, view: u32| -> f64 {
            let local = position - f64::from(origin);
            if (0.0..f64::from(view)).contains(&position) {
                local.clamp(0.0, f64::from(size.max(1) - 1))
            } else {
                local
            }
        };
        (
            axis(x, self.origin.0, self.size.0, view.0),
            axis(y, self.origin.1, self.size.1, view.1),
        )
    }
}

/// Where a window of `view` pixels shows a frame of `frame` task pixels at `scale`. Unless
/// the window holds its size ([`size_is_held`]), the window takes the size of each frame it
/// shows, so the frame is at its top left at `scale`. A window that holds its size shows a
/// frame of another size in its middle: 1:1 for a task drawn at its window's density, made
/// smaller only when it would not fit, and for a task that keeps its density (`scale` is not
/// 1:1, so it is already scaled) scaled to fit the window, keeping its shape.
pub fn frame_placement(
    frame: (u32, u32),
    view: (u32, u32),
    scale: Scale,
    held: bool,
) -> FramePlacement {
    let at_scale = to_window_size(frame, scale);
    let top_left = FramePlacement {
        scale,
        origin: (0, 0),
        size: at_scale,
    };
    if !held || frame.0 == 0 || frame.1 == 0 || view.0 == 0 || view.1 == 0 || at_scale == view {
        return top_left;
    }
    let one_to_one = scale.0 == scale.1;
    let fits = at_scale.0 <= view.0 && at_scale.1 <= view.1;
    if !(one_to_one && fits) {
        return fit_placement(frame, view);
    }
    let size = (at_scale.0.min(view.0), at_scale.1.min(view.1));
    FramePlacement {
        scale,
        origin: ((view.0 - size.0) / 2, (view.1 - size.1) / 2),
        size,
    }
}

/// Where a window of `view` pixels shows the last frame it has (`frame` task pixels, at
/// `scale`), stretched over the whole window when `stretched`
/// ([`FrameFollow::stretched`](super::frame_follow::FrameFollow::stretched)): only while a
/// window moved onto a monitor of another scale waits for a frame drawn for it, when the window
/// keeps its shape and the frame covers its client area. Its `size` is then the window's, and
/// its `scale` is the height's; each axis is scaled by [`placement_ratios`]. Otherwise,
/// including while a maximised, snapped or restored window waits for the frame of its new size,
/// the frame is placed as [`frame_placement`] says: never stretched to another shape.
pub fn shown_frame_placement(
    frame: (u32, u32),
    view: (u32, u32),
    scale: Scale,
    held: bool,
    stretched: bool,
) -> FramePlacement {
    let placed = frame_placement(frame, view, scale, held);
    if !stretched || frame.0 == 0 || frame.1 == 0 || view.0 == 0 || view.1 == 0 {
        return placed;
    }
    if to_window_size(frame, scale) == view {
        return placed;
    }
    FramePlacement {
        scale: scale_between(view.1, frame.1),
        origin: (0, 0),
        size: view,
    }
}

/// How much each axis of a frame of `frame` task pixels is scaled to cover `placement`: the
/// placement's own scale on both axes, unless the placement stretches the frame to a size of
/// another shape (more than a pixel off on an axis), when each axis is scaled to the size.
pub fn placement_ratios(frame: (u32, u32), placement: FramePlacement) -> (f64, f64) {
    let (numerator, denominator) = placement.scale;
    let ratio = f64::from(numerator) / f64::from(denominator.max(1));
    if frame.0 == 0 || frame.1 == 0 {
        return (ratio, ratio);
    }
    let at_scale = to_window_size(frame, placement.scale);
    let off = |a: u32, b: u32| a.abs_diff(b) > 1;
    let axis = |size: u32, at: u32, frame: u32| {
        if off(size, at) {
            f64::from(size) / f64::from(frame)
        } else {
            ratio
        }
    };
    (
        axis(placement.size.0, at_scale.0, frame.0),
        axis(placement.size.1, at_scale.1, frame.1),
    )
}

/// `frame` task pixels scaled to fit a window of `view` pixels, keeping their shape, centred.
fn fit_placement(frame: (u32, u32), view: (u32, u32)) -> FramePlacement {
    // The direction that fills the window first sets the scale.
    let wide = u64::from(view.0) * u64::from(frame.1) <= u64::from(view.1) * u64::from(frame.0);
    let scale = if wide {
        scale_between(view.0, frame.0)
    } else {
        scale_between(view.1, frame.1)
    };
    let size = to_window_size(frame, scale);
    let size = (size.0.min(view.0), size.1.min(view.1));
    FramePlacement {
        scale,
        origin: ((view.0 - size.0) / 2, (view.1 - size.1) / 2),
        size,
    }
}

/// The solid colour (`0xAARRGGBB`, opaque) under a task's frame, which shows wherever the
/// frame does not cover the window: beside a frame the guest keeps smaller than a window that
/// holds its size, once that frame is the guest's answer to the window's size
/// ([`FrameFollow::strips_filled`](super::frame_follow::FrameFollow::strips_filled)). While a
/// frame of the new size is pending, nothing is drawn around the last frame. It is the app's own
/// colour, never the desktop and never a white the app did not draw: the colour of the
/// frame's top edge
/// (`band`, then `fill`, as the title bar's band reads it) when it is known, else the app's
/// splash background, else the theme's window colour.
///
/// A window without a surface of its own behind its visuals (on Windows,
/// `WS_EX_NOREDIRECTIONBITMAP`) shows the desktop wherever no visual covers it, so every
/// host puts this colour under the frame. Only a `see_through` window, whose transparency is
/// the point, gets none. `theme` is asked only when nothing of the app's is known. The frame
/// itself is never scaled for it: it stays where [`frame_placement`] puts it.
pub fn uncovered_fill(
    see_through: bool,
    band: Option<u32>,
    fill: Option<u32>,
    splash: Option<u32>,
    theme: impl FnOnce() -> u32,
) -> Option<u32> {
    if see_through {
        return None;
    }
    Some(band.or(fill).or(splash).unwrap_or_else(theme) | 0xFF00_0000)
}

/// What the window system's move loop says of a window, and when the window reports that
/// the user drags it ([`WindowSizing::dragging`]). A click on the title bar enters the move
/// loop whether or not the window then moves, so entering it is not a drag: only once the
/// window moves or an edge is dragged is the drag reported, and its end only then. A click
/// that never moved (the first click of a double click on the title bar) reports nothing, so
/// a maximise by a double click takes the same path as the maximise button.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MoveLoop {
    inside: bool,
    reported: bool,
}

impl MoveLoop {
    /// The move loop started (a press on the title bar or an edge, or a move or size from the
    /// keyboard). Nothing is reported yet.
    pub fn entered(&mut self) {
        self.inside = true;
        self.reported = false;
    }

    /// The window moves or an edge is dragged inside the loop. Returns `Some(true)` the first
    /// time: the drag starts.
    pub fn moved(&mut self) -> Option<bool> {
        if self.inside && !self.reported {
            self.reported = true;
            return Some(true);
        }
        None
    }

    /// The move loop ended. Returns `Some(false)` when a drag was reported for it.
    pub fn exited(&mut self) -> Option<bool> {
        let reported = self.inside && self.reported;
        *self = MoveLoop::default();
        reported.then_some(false)
    }
}

/// How the desktop's move or size loop of a window started. Windows runs both loops from one
/// `WM_SYSCOMMAND` (`SC_SIZE` for an edge, `SC_MOVE` for the title bar, from the pointer or the
/// keyboard) and sends `WM_SIZING` in either: inside a move loop it changes the size itself
/// (restoring a snapped window as the drag starts, a snap preview, the drop on a snap zone).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoopKind {
    /// No loop is running.
    #[default]
    None,
    /// The window is moved: every size Windows proposes is its own choice.
    Move,
    /// The user drags an edge.
    Size,
}

impl LoopKind {
    /// The loop a `WM_SYSCOMMAND` starts, from whether its command is the size command and
    /// whether it is the move command; `None` for any other command (the loop kind stays).
    pub fn started_by(size_command: bool, move_command: bool) -> Option<LoopKind> {
        match (size_command, move_command) {
            (true, _) => Some(LoopKind::Size),
            (_, true) => Some(LoopKind::Move),
            _ => None,
        }
    }
}

/// Whether a `WM_SIZING` is the user dragging an edge: only inside a size loop. In a move loop
/// the sizes Windows proposes are taken as they are.
pub fn is_edge_drag(kind: LoopKind, wm_sizing: bool) -> bool {
    wm_sizing && kind == LoopKind::Size
}

/// What a window does when its maximise button is clicked or its title bar double clicked:
/// both are the same command, so both take the same path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaximizeCommand {
    Maximize,
    Restore,
}

/// The command for the maximise button or a double click on the title bar of a window that
/// is `maximized` or not.
pub fn maximize_command(maximized: bool) -> MaximizeCommand {
    if maximized {
        MaximizeCommand::Restore
    } else {
        MaximizeCommand::Maximize
    }
}

/// Where a window goes and how large it is (left, top, width, height, all of its outer
/// rectangle) when its monitor changes scale and the desktop suggests `suggested` for it.
/// That is the suggested rectangle itself, cut down to `limit`, the largest outer size the
/// window may have there: what the guest can draw, and no more than the work area of the
/// monitor it moves to. A rectangle that is cut down stays centred on the suggested one, so
/// it is still on the monitor the desktop chose, and the desktop does not move the window's
/// scale back.
pub fn rescaled_rect(suggested: (i32, i32, i32, i32), limit: (i32, i32)) -> (i32, i32, i32, i32) {
    let (left, top, width, height) = suggested;
    let (cut_width, cut_height) = (width.min(limit.0.max(1)), height.min(limit.1.max(1)));
    (
        left + (width - cut_width) / 2,
        top + (height - cut_height) / 2,
        cut_width,
        cut_height,
    )
}

/// The smallest a task window's client area gets, in density-independent pixels in each
/// direction: the smallest task Android's own freeform windows let a user make. Below it the
/// guest would keep the task larger than the window, so no frame could ever show 1:1, and
/// apps are not designed to be laid out in less.
pub const MIN_CLIENT_DP: u32 = 220;

/// The smallest client area a window on a monitor of `dpi` may have, in pixels: at least
/// `task`, the smallest the guest gives the task (an app may declare more than the default),
/// and within `max`, the most the guest can draw, when that is smaller.
pub fn min_client_size(dpi: u32, max: Option<(u32, u32)>, task: Option<(u32, u32)>) -> (u32, u32) {
    // Android's own minimum is in its dp, at the density the task draws at there.
    let side = dp_to_px(MIN_CLIENT_DP, density_for_dpi(dpi));
    let (task_width, task_height) = task.unwrap_or((0, 0));
    let (width, height) = (side.max(task_width), side.max(task_height));
    match max {
        Some((max_width, max_height)) => {
            (width.min(max_width.max(1)), height.min(max_height.max(1)))
        }
        None => (width, height),
    }
}

/// A task's size in the guest, and the largest and the smallest it can have.
pub type TaskSize = ((u32, u32), Option<(u32, u32)>, Option<(u32, u32)>);

/// One task window's size and density, as the host and the guest each see them.
#[derive(Debug, Clone)]
pub struct WindowSizing {
    task_id: i32,
    /// The task's size as the guest last reported it.
    guest: (u32, u32),
    /// The density the guest last reported for the task; 0 when unknown.
    density: u32,
    /// The largest size the guest can give the task.
    max: Option<(u32, u32)>,
    /// The smallest size the guest gives the task.
    min: Option<(u32, u32)>,
    /// The window's client size.
    view: (u32, u32),
    /// The size last asked of the guest that it has not yet reported, and when.
    asked: Option<((u32, u32), Instant)>,
    /// The density last asked of the guest.
    asked_density: Option<u32>,
    /// Whether the user is dragging the window's edge or moving it.
    dragging: bool,
    /// Whether the task was given a size live during this drag, so it must be reconfigured
    /// when the drag ends.
    resized_live: bool,
    /// Whether the task was given a size live outside a drag (a maximise, a snap) and still
    /// has to be reconfigured for it once it has taken it.
    reconfigure: bool,
    /// Whether the window has said which monitor scale it opened on.
    placed: bool,
    /// Whether the task follows its window's monitor's density or keeps its own.
    mode: ScalingMode,
    /// Whether the density requests go out forced: the task's app is set to System (forced)
    /// scaling, so the guest gives it a new density without relaunching its activity
    /// ([`set_forced`](Self::set_forced)).
    forced: bool,
    /// The density of the window's monitor, once the window has said; 0 until then.
    monitor_density: u32,
    /// The density the task keeps while its window is scaled ([`ScalingMode::System`]); 0
    /// while it follows its monitor. Fixed while the window is scaled, so a report of the task
    /// in between cannot change the scale under the window.
    kept_density: u32,
    /// The density a task that follows its monitor still draws at while its window is shown
    /// scaled: from a move onto a monitor of another scale until the guest reports the task
    /// at that monitor's density. 0 while the window shows its task 1:1.
    interim: u32,
    /// Whether a move onto a monitor of another scale has ended and the task is still to be
    /// asked for that monitor's density ([`settle`](Self::settle)).
    switch_due: bool,
    /// When the end of a move asked for the new density, so that a window whose task never
    /// takes it does not stay scaled for good ([`tick`](Self::tick)).
    interim_asked: Option<Instant>,
    /// A size asked of the guest and the other size the guest gave the task for it, until the
    /// window manager takes it to log ([`take_clamped`](Self::take_clamped)).
    clamped: Option<((u32, u32), (u32, u32))>,
    /// The sizes asked of the guest during the last drag, oldest first, each once at its latest
    /// place, until [`SETTLE`] after the drag ended.
    passed: Vec<(u32, u32)>,
    /// When the last drag ended, while its sizes are remembered.
    drag_ended: Option<Instant>,
    /// A late report of a size the drag passed, and the newer size the task keeps instead,
    /// until the window manager takes it to log ([`take_stale`](Self::take_stale)).
    stale: Option<((u32, u32), (u32, u32))>,
    /// The size of the last report left aside as late: a second report of it is taken.
    ignored: Option<(u32, u32)>,
    /// A size the window reported after a drag, of a size the drag passed, that was not asked
    /// of the guest, until the window manager takes it to log
    /// ([`take_late_echo`](Self::take_late_echo)).
    late_echo: Option<(u32, u32)>,
    /// Whether the window crossed onto a monitor of another scale during the drag under way:
    /// the sizes it reports until the drag ends are the desktop's rescaling of it, not sizes
    /// for the task ([`view_resized`](Self::view_resized)).
    rescaled_in_drag: bool,
    /// Whether the guest's display grew while the window was larger than the task could be,
    /// so the task is to be asked for more of the window ([`limit_grown`](Self::limit_grown)).
    limit_grew: bool,
    /// Whether the window keeps the size the desktop gave it (maximised, snapped or full
    /// screen) and ignores the sizes it is given ([`set_held`](Self::set_held)).
    held: bool,
    /// Whether the size last asked of the guest was asked a second time, by a window that keeps
    /// its size and whose task did not take it within [`SETTLE`] ([`tick`](Self::tick)).
    retried: bool,
    /// The size to ask of the guest once more, until the window manager takes the request
    /// ([`retry`](Self::retry)).
    retry: Option<(u32, u32)>,
    /// The size a window that keeps its size asked of the guest twice in vain, until the window
    /// manager takes it to log ([`take_given_up`](Self::take_given_up)).
    given_up: Option<(u32, u32)>,
}

/// The most task pixels, in either direction, by which the size a desktop gives a window for
/// a monitor of another scale can differ from its task's size at the window's new scale. The
/// desktop scales the whole window, frame included, by the ratio of the monitors' DPI, while
/// the task is shown at the ratio of the two densities, each rounded to an even number.
const RESCALE_ROUNDING: u32 = 4;

/// Whether `size` differs from `current` by more than the desktop's rounding of a rescaled
/// window ([`RESCALE_ROUNDING`]).
fn beyond_rescale_rounding(size: (u32, u32), current: (u32, u32)) -> bool {
    size.0.abs_diff(current.0) > RESCALE_ROUNDING || size.1.abs_diff(current.1) > RESCALE_ROUNDING
}

/// How many sizes of a drag are remembered to tell a late report from a new one.
const PASSED_KEPT: usize = 256;

impl WindowSizing {
    /// A window that shows `task` at the size the guest gave it, whose task follows its
    /// monitor's density.
    pub fn new(task: &Task) -> WindowSizing {
        WindowSizing::with_mode(task, ScalingMode::App)
    }

    /// A window that shows `task` at the size the guest gave it, following its monitor's
    /// scale in `mode`.
    pub fn with_mode(task: &Task, mode: ScalingMode) -> WindowSizing {
        let guest = window_size(&task.bounds);
        WindowSizing {
            task_id: task.task_id,
            guest,
            density: task.density_dpi,
            max: task.max_size(),
            min: task.min_size(),
            view: guest,
            asked: None,
            asked_density: None,
            dragging: false,
            resized_live: false,
            reconfigure: false,
            placed: false,
            mode,
            forced: false,
            monitor_density: 0,
            kept_density: match mode {
                ScalingMode::App => 0,
                ScalingMode::System => task.density_dpi,
            },
            interim: 0,
            switch_due: false,
            interim_asked: None,
            clamped: None,
            passed: Vec::new(),
            drag_ended: None,
            stale: None,
            ignored: None,
            late_echo: None,
            rescaled_in_drag: false,
            limit_grew: false,
            held: false,
            retried: false,
            retry: None,
            given_up: None,
        }
    }

    /// The window keeps the size the desktop gave it from now on (`held`: it is maximised,
    /// snapped or full screen), or takes its frames' size again. A window that keeps its size
    /// ignores a size it is given, so when its task does not take the window's size within
    /// [`SETTLE`] the guest is asked for it once more rather than the window being given the
    /// task's size ([`tick`](Self::tick)).
    pub fn set_held(&mut self, held: bool) {
        self.held = held;
    }

    /// Whether the window keeps the size the desktop gave it: it is maximised, snapped or full
    /// screen ([`set_held`](Self::set_held)).
    pub fn held(&self) -> bool {
        self.held
    }

    /// Whether the user is dragging the window now.
    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// The window's client size, as it last reported it or was last given.
    pub fn view(&self) -> (u32, u32) {
        self.view
    }

    /// Asks the guest for `size` from `now`: a new size, which a window that keeps its size
    /// may ask for a second time.
    fn ask(&mut self, size: (u32, u32), now: Instant) {
        self.asked = Some((size, now));
        self.retried = false;
    }

    /// Returns the request that asks the guest once more, live, for the size of a window that
    /// keeps its size, when its task did not take it within [`SETTLE`] ([`tick`](Self::tick)).
    /// The task is reconfigured for it once it has taken it, as for the first request
    /// ([`reconfigure`](Self::reconfigure)).
    pub fn retry(&mut self) -> Option<TaskRequest> {
        let size = self.retry.take()?;
        self.reconfigure = true;
        Some(TaskRequest::Resize {
            task_id: self.task_id,
            width: size.0,
            height: size.1,
            live: true,
        })
    }

    /// The size a window that keeps its size asked of the guest twice without its task taking
    /// it, once, when [`tick`](Self::tick) gave it up. The window manager logs it.
    pub fn take_given_up(&mut self) -> Option<(u32, u32)> {
        self.given_up.take()
    }

    /// Whether a size the task did not take within [`SETTLE`] is asked once more rather than
    /// given up: the window keeps its size, and the size was asked only once.
    fn retries(&self) -> bool {
        self.held && !self.retried
    }

    /// How the task follows its window's monitor now.
    pub fn mode(&self) -> ScalingMode {
        self.mode
    }

    /// Whether the density requests from now on go out forced: the task's app is set to System
    /// (forced) scaling, which follows the monitor's density as [`ScalingMode::App`] does, and
    /// the guest is to give it each density without relaunching its activity.
    pub fn set_forced(&mut self, forced: bool) {
        self.forced = forced;
    }

    /// The task's app now says it does (`App`) or does not handle a change of density, as the
    /// user's choice for it reads. A window being scaled goes on being scaled until its scale is
    /// 1:1 again, since giving the task its monitor's density then would change it. A task that
    /// stops following its monitor keeps the density it has.
    pub fn set_mode(&mut self, mode: ScalingMode) {
        match mode {
            ScalingMode::System if self.mode == ScalingMode::App => {
                self.mode = ScalingMode::System;
                self.kept_density = self.asked_density.unwrap_or(self.density);
                self.interim = 0;
                self.switch_due = false;
                self.interim_asked = None;
            }
            ScalingMode::App if self.mode == ScalingMode::System && self.scale() == (1, 1) => {
                self.mode = ScalingMode::App;
                self.kept_density = 0;
            }
            _ => {}
        }
    }

    /// How large the window shows each of the task's pixels: 1:1 while the task follows its
    /// monitor's density, else the monitor's density over the density the task keeps, or
    /// still draws at while a move to another monitor has not given it the new one yet.
    pub fn scale(&self) -> Scale {
        match self.mode {
            ScalingMode::App if self.interim != 0 => {
                scale_between(self.monitor_density, self.interim)
            }
            ScalingMode::App => (1, 1),
            ScalingMode::System => scale_between(self.monitor_density, self.kept_density),
        }
    }

    /// The scale the sizes asked of the guest are measured at: the window's, except once the
    /// end of a move has asked for the monitor's density, when the task is to draw 1:1 at the
    /// window's size though the window still shows its last frame scaled.
    fn asking_scale(&self) -> Scale {
        if self.mode == ScalingMode::App
            && self.interim != 0
            && !self.switch_due
            && self.asked_density == Some(self.monitor_density)
        {
            (1, 1)
        } else {
            self.scale()
        }
    }

    /// The largest client area the window may have: what the guest can draw, at the window's
    /// scale. A larger window could never match a frame of the task.
    pub fn max_client_size(&self) -> Option<(u32, u32)> {
        self.max.map(|max| to_window_size(max, self.scale()))
    }

    /// The task's size as the guest last reported it.
    pub fn guest_size(&self) -> (u32, u32) {
        self.guest
    }

    /// Whether the window is waiting for the guest to take a size it asked for.
    pub fn waiting(&self) -> bool {
        self.asked.is_some()
    }

    /// The window opened on a monitor of `dpi`. Returns the client size it opens at (the
    /// task's size rescaled to the monitor's density, within what the guest can draw) and
    /// the density request, if the task draws at another density. The window then reports
    /// its client size through [`view_resized`](Self::view_resized), which asks the guest
    /// for that size.
    ///
    /// A task that keeps its density opens at the same size to the eye: its window shows it
    /// scaled, and no density is asked for.
    pub fn opened(&mut self, dpi: u32) -> ((u32, u32), Option<TaskRequest>) {
        let wanted = density_for_dpi(dpi);
        self.monitor_density = wanted;
        let request = (self.mode == ScalingMode::App
            && self.asked_density.unwrap_or(self.density) != wanted)
            .then(|| {
                self.asked_density = Some(wanted);
                TaskRequest::SetDensity {
                    task_id: self.task_id,
                    density_dpi: wanted,
                    forced: self.forced,
                }
            });
        let size = rescale(self.guest, self.density, density_for_dpi(dpi));
        let size = match self.max_client_size() {
            Some(max) => fit_within(size, max),
            None => size,
        };
        (size, request)
    }

    /// The window reports the scale of its monitor. The first report is the monitor it
    /// opened on ([`opened`](Self::opened)): it returns the client size the window takes,
    /// when that differs from the size it has, and the density request. Every later report
    /// is a move to another monitor ([`dpi_changed`](Self::dpi_changed)).
    pub fn dpi_reported(&mut self, dpi: u32) -> (Option<(u32, u32)>, Option<TaskRequest>) {
        if self.placed {
            return (None, self.dpi_changed(dpi));
        }
        self.placed = true;
        let (size, request) = self.opened(dpi);
        if size == self.view {
            return (None, request);
        }
        self.view = size;
        (Some(size), request)
    }

    /// The task's size as the guest has it, which the window measures its pointer input in,
    /// and the largest and smallest client areas the window keeps to: the sizes the guest
    /// gives the task, at the window's scale.
    pub fn task_size(&self) -> TaskSize {
        let scale = self.scale();
        (
            self.guest,
            self.max.map(|max| to_window_size(max, scale)),
            self.min.map(|min| to_window_size(min, scale)),
        )
    }

    /// The window is now on a monitor of `dpi`: a move. Asks the guest for nothing. The
    /// window manager gives the window the size that keeps it the same to the eye, which is
    /// the task's own size at the window's new scale, so nothing is asked for that either.
    ///
    /// A task that follows its monitor ([`ScalingMode::App`]) keeps the density it draws at
    /// until the move ends, and its window shows it scaled meanwhile. A move the user drags
    /// ends with the drag ([`dragging`](Self::dragging)); one outside a drag (the desktop
    /// moved the window, or the monitor's scale changed) has ended already. Either way
    /// [`settle`](Self::settle) then asks for the monitor's density and the window's size at
    /// it, once. Back on a monitor of the density the task draws at, the window is 1:1 again
    /// and nothing is due.
    ///
    /// A task that keeps its density ([`ScalingMode::System`]) is never asked for another:
    /// its window takes the scale between the monitor's density and the task's.
    pub fn dpi_changed(&mut self, dpi: u32) -> Option<TaskRequest> {
        let wanted = density_for_dpi(dpi);
        if self.dragging && wanted != self.monitor_density {
            self.rescaled_in_drag = true;
        }
        self.monitor_density = wanted;
        if self.mode == ScalingMode::System {
            return None;
        }
        let current = self.asked_density.unwrap_or(self.density);
        if current == wanted {
            self.switch_due = false;
            if self.density == wanted {
                self.interim = 0;
                self.interim_asked = None;
            }
            return None;
        }
        if self.interim == 0 {
            self.interim = self.density;
        }
        self.switch_due = !self.dragging;
        None
    }

    /// The move that took the window onto a monitor of another scale has ended. Returns the
    /// requests that have the task draw at that monitor's density and take the window's
    /// client size at it, 1:1: the window keeps its size in pixels, and its task's size
    /// becomes that size. Empty while the user still drags the window, when nothing is due,
    /// and for a task that keeps its density. The size is given live and the task is
    /// reconfigured for it once the guest has taken it ([`reconfigure`](Self::reconfigure)).
    pub fn settle(&mut self, now: Instant) -> Vec<TaskRequest> {
        if !self.switch_due || self.dragging || self.mode == ScalingMode::System {
            return Vec::new();
        }
        self.switch_due = false;
        let wanted = self.monitor_density;
        if wanted == 0 || self.asked_density.unwrap_or(self.density) == wanted {
            return Vec::new();
        }
        self.asked_density = Some(wanted);
        self.interim_asked = Some(now);
        let mut requests = vec![TaskRequest::SetDensity {
            task_id: self.task_id,
            density_dpi: wanted,
            forced: self.forced,
        }];
        let size = clamp_size(self.view, self.max);
        let current = self.asked.map(|(size, _)| size).unwrap_or(self.guest);
        if size != current {
            self.ask(size, now);
            self.reconfigure = true;
            requests.push(TaskRequest::Resize {
                task_id: self.task_id,
                width: size.0,
                height: size.1,
                live: true,
            });
        }
        requests
    }

    /// The window's client area is now `view`. Returns the request that gives the task that
    /// size, unless the task has it or it was asked for already. Called for every step of a
    /// live resize; the requests are folded together before they are sent.
    ///
    /// The request is always live: the task takes the size without being reconfigured, so an
    /// app that does not handle a change of screen size is laid out again within a frame
    /// rather than recreated at the new size. Recreating an app can take longer than the
    /// guest holds a resized task's frames, and a maximise asked for at once then showed the
    /// old, small picture on black before the app had drawn again.
    ///
    /// The task is reconfigured afterwards, at a size it already has: at the end of the drag
    /// ([`dragging`](Self::dragging)), or, for a change of size outside a drag (a maximise,
    /// a snap, a move to a monitor of another scale), once the guest has taken the size
    /// ([`reconfigure`](Self::reconfigure)).
    pub fn view_resized(&mut self, view: (u32, u32), now: Instant) -> Option<TaskRequest> {
        if view.0 == 0 || view.1 == 0 {
            return None;
        }
        let size = clamp_size(to_task_size(view, self.asking_scale()), self.max);
        if !self.dragging
            && self.drag_ended.is_some()
            && self.passed.last() != Some(&size)
            && self.passed.contains(&size)
        {
            // A size the drag passed, after the drag ended at another: a late echo of an old
            // frame, never the user's choice. The size the user let go at stays the last one
            // Android is asked for.
            self.late_echo = Some(size);
            return None;
        }
        self.view = view;
        if self.dragging && self.rescaled_in_drag {
            // The desktop rescaled the window for the monitor it was dragged onto, rounding its
            // own way: the task keeps its size until the move ends, and its frames are shown
            // scaled meanwhile. Asked for the rounded size, the task would be resized under the
            // user's hand, and a frame of it would resize the window mid-drag. The end of the
            // move gives the task the window's size ([`settle`](Self::settle)).
            return None;
        }
        if self.dragging {
            self.pass(size);
        }
        let current = self.asked.map(|(size, _)| size).unwrap_or(self.guest);
        if size == current {
            return None;
        }
        self.ask(size, now);
        if self.dragging {
            self.resized_live = true;
        } else {
            self.reconfigure = true;
        }
        Some(TaskRequest::Resize {
            task_id: self.task_id,
            width: size.0,
            height: size.1,
            live: true,
        })
    }

    /// Returns the request (not live) that reconfigures the task for a size it was given
    /// live outside a drag, once the guest has taken that size, or once it has had
    /// [`SETTLE`] to and the window has gone back to the size the task has
    /// ([`tick`](Self::tick)). The task has that size already, so it is recreated in place
    /// and the window waits for nothing. `None` while there is nothing to reconfigure, while
    /// the guest is still on its way, and while the user drags the window, whose end
    /// reconfigures the task instead.
    pub fn reconfigure(&mut self, now: Instant) -> Option<TaskRequest> {
        if !self.reconfigure || self.dragging {
            return None;
        }
        if let Some((_, since)) = self.asked {
            // A window that keeps its size asks once more instead ([`tick`](Self::tick)).
            if now.saturating_duration_since(since) < SETTLE || self.retries() {
                return None;
            }
        }
        if self.retry.is_some() {
            return None;
        }
        self.reconfigure = false;
        Some(TaskRequest::Resize {
            task_id: self.task_id,
            width: self.guest.0,
            height: self.guest.1,
            live: false,
        })
    }

    /// Returns the request that gives the task more of its window once the guest's display
    /// has grown while the window was larger than the task could be, as a window maximised on
    /// a monitor the display was too small for is: the window's client size at its scale,
    /// within the new limit, given live as a maximise gives it, and reconfigured once taken
    /// ([`reconfigure`](Self::reconfigure)). `None` when the display did not grow under such a
    /// window, and while the user drags it, whose end asks for its size anyway.
    pub fn limit_grown(&mut self, now: Instant) -> Option<TaskRequest> {
        if !self.limit_grew || self.dragging {
            return None;
        }
        self.limit_grew = false;
        let size = clamp_size(to_task_size(self.view, self.asking_scale()), self.max);
        let current = self.asked.map(|(size, _)| size).unwrap_or(self.guest);
        if size == current {
            return None;
        }
        self.ask(size, now);
        self.reconfigure = true;
        Some(TaskRequest::Resize {
            task_id: self.task_id,
            width: size.0,
            height: size.1,
            live: true,
        })
    }

    /// The user started (`true`) or finished dragging the window. While they drag, the
    /// window never resizes itself under them. The guest has [`SETTLE`] from the end of the
    /// drag to take the last size.
    ///
    /// When a drag that resized the task live ends, returns the request (not live) that
    /// gives the task the window's size and reconfigures it for that size. It is sent even
    /// when the task has that size already: the live steps left the task with the
    /// configuration it had when the drag began. A drag that only moved the window asks
    /// nothing, unless it crossed monitor scales and ended at a size other than the task's: the
    /// task is then given the window's size live, as a maximise gives it.
    pub fn dragging(&mut self, active: bool, now: Instant) -> Option<TaskRequest> {
        if active {
            if !self.dragging {
                self.dragging = true;
                self.passed.clear();
                self.drag_ended = None;
                self.ignored = None;
                // A size given live just before the drag is reconfigured with the drag's.
                self.resized_live = std::mem::take(&mut self.reconfigure);
            }
            return None;
        }
        if !self.dragging {
            return None;
        }
        self.dragging = false;
        self.drag_ended = Some(now);
        let rescaled = std::mem::take(&mut self.rescaled_in_drag);
        if self.interim != 0
            && self.mode == ScalingMode::App
            && self.asked_density.unwrap_or(self.density) != self.monitor_density
        {
            // The drag took the window onto a monitor of another scale: its end is the end of
            // the move, and the switch to the new density gives the task its size too.
            self.switch_due = true;
            self.resized_live = false;
            return None;
        }
        if rescaled {
            // The window moved across scales (and maybe back): the task keeps the size it has,
            // and the window the size the desktop gave it for its monitor, which differs from
            // the task's at the window's scale only by the desktop's rounding. A size beyond
            // that rounding was the user's (an edge dragged in the same loop), and is asked.
            self.resized_live = false;
            let size = clamp_size(to_task_size(self.view, self.asking_scale()), self.max);
            let current = self.asked.map(|(size, _)| size).unwrap_or(self.guest);
            if beyond_rescale_rounding(size, current) {
                self.pass(size);
                self.ask(size, now);
                return Some(TaskRequest::Resize {
                    task_id: self.task_id,
                    width: size.0,
                    height: size.1,
                    live: false,
                });
            }
            if size == current {
                return None;
            }
            // Dropped after a move across scales (back on the monitor it began on, or not) at a
            // size a few pixels off the task's: since the scale changed, the window shows only
            // frames of its own size, so without this request no frame the app draws would ever
            // be shown again. The window keeps
            // the size the desktop gave it, and the task takes that size live, like a maximise,
            // so an app that does not handle a change of size is laid out again rather than
            // recreated; it is reconfigured at that size afterwards
            // ([`reconfigure`](Self::reconfigure)).
            self.pass(size);
            self.ask(size, now);
            self.reconfigure = true;
            return Some(TaskRequest::Resize {
                task_id: self.task_id,
                width: size.0,
                height: size.1,
                live: true,
            });
        }
        if !std::mem::take(&mut self.resized_live) {
            if let Some((size, _)) = self.asked {
                self.ask(size, now);
            }
            return None;
        }
        let size = clamp_size(to_task_size(self.view, self.asking_scale()), self.max);
        self.pass(size);
        // A task that has the size already reports the same bounds after it is
        // reconfigured, if it reports at all, so there is nothing to wait for.
        self.asked = (size != self.guest).then_some((size, now));
        self.retried = false;
        Some(TaskRequest::Resize {
            task_id: self.task_id,
            width: size.0,
            height: size.1,
            live: false,
        })
    }

    /// The guest reported the task. Returns the client size the window must take, when the
    /// guest resized the task on its own; `None` when the window keeps its size, as it does
    /// while the guest catches up with sizes the host asked for.
    pub fn guest_updated(&mut self, task: &Task) -> Option<(u32, u32)> {
        let size = window_size(&task.bounds);
        self.density = task.density_dpi;
        if self.interim != 0 && !self.switch_due && self.density == self.monitor_density {
            // The task draws at its monitor's density now: its window shows it 1:1 again.
            self.interim = 0;
            self.interim_asked = None;
        }
        if self.mode == ScalingMode::System && self.kept_density == 0 {
            // The agent could not read the density when the window opened.
            self.kept_density = task.density_dpi;
        }
        if let Some(max) = task.max_size() {
            let grew = self
                .max
                .is_some_and(|before| max.0 > before.0 || max.1 > before.1);
            if grew && self.view.0 > 0 && self.view.1 > 0 {
                // The guest's display grew. A window that is larger than its task could be
                // (maximised on a monitor the display was too small for) asks for more of
                // itself now.
                let wanted = to_task_size(self.view, self.asking_scale());
                if clamp_size(wanted, self.max) != clamp_size(wanted, Some(max)) {
                    self.limit_grew = true;
                }
            }
            self.max = Some(max);
        }
        if let Some(min) = task.min_size() {
            self.min = Some(min);
        }
        let previous = self.guest;
        if self.reported_late(size, previous) {
            // A report of a size the drag passed, after the guest already reported a newer
            // one it was asked for later: the task is on its way to, or at, the newer size.
            // Taking it would resize the window back to where the user dragged it before they
            // let go. The task is asked once more, not live, for the size it keeps; a guest
            // that reports the older size again after that has really settled there.
            self.stale = Some((size, previous));
            self.ignored = Some(size);
            if !self.dragging && self.asked.is_none() {
                self.reconfigure = true;
            }
            return None;
        }
        self.guest = size;
        let shown = window_size_of(size, self.scale(), &[self.view]);
        match self.asked {
            Some((asked, _)) if asked == size => {
                self.asked = None;
                None
            }
            // The guest gave the task the size it gives for the one asked: never less than the
            // task's smallest size, never more than its largest. That is its answer, and no
            // report of the size asked will ever come, so the window takes the task's size now
            // rather than show its frames out of shape until `SETTLE` runs out.
            Some((asked, _)) if guest_choice(asked, self.min, self.max) == size => {
                self.asked = None;
                self.clamped = Some((asked, size));
                if shown != self.view && !self.dragging {
                    self.view = shown;
                    Some(shown)
                } else {
                    None
                }
            }
            // Still on its way to the size last asked for.
            Some(_) => None,
            None if size != previous && shown != self.view && !self.dragging => {
                self.view = shown;
                Some(shown)
            }
            None => None,
        }
    }

    /// The size last asked of the guest and the other size the guest gave the task for it,
    /// once, when the guest's report answered a request with a size kept within the task's
    /// limits ([`guest_updated`](Self::guest_updated)). The window manager logs it.
    pub fn take_clamped(&mut self) -> Option<((u32, u32), (u32, u32))> {
        self.clamped.take()
    }

    /// A late report of a size the last drag passed, and the newer size the task keeps
    /// instead, once, when [`guest_updated`](Self::guest_updated) left it aside. The window
    /// manager logs it.
    pub fn take_stale(&mut self) -> Option<((u32, u32), (u32, u32))> {
        self.stale.take()
    }

    /// A window size of a size the last drag passed, reported after the drag ended and not
    /// asked of the guest ([`view_resized`](Self::view_resized)), once. The window manager logs it.
    pub fn take_late_echo(&mut self) -> Option<(u32, u32)> {
        self.late_echo.take()
    }

    /// Remembers `size` as the newest size asked during the drag.
    fn pass(&mut self, size: (u32, u32)) {
        if self.passed.last() == Some(&size) {
            return;
        }
        self.passed.retain(|p| *p != size);
        self.passed.push(size);
        if self.passed.len() > PASSED_KEPT {
            self.passed.remove(0);
        }
    }

    /// Whether a report of `size` comes after the guest reported `previous`, a size the last
    /// drag asked for after it, and is not a size already left aside once.
    fn reported_late(&self, size: (u32, u32), previous: (u32, u32)) -> bool {
        if size == previous || self.ignored == Some(size) {
            return false;
        }
        let at = |wanted: (u32, u32)| self.passed.iter().rposition(|p| *p == wanted);
        match (at(size), at(previous)) {
            (Some(late), Some(newer)) => late < newer,
            _ => false,
        }
    }

    /// Time has passed. Returns the client size the window must take when the guest has not
    /// taken the size the host asked for within [`SETTLE`]: the window then shows the task
    /// at the size it has, 1:1, rather than wait for a size that never comes.
    ///
    /// A window that keeps the size the desktop gave it ([`set_held`](Self::set_held)) ignores
    /// a size it is given, so it would keep showing the task's old frame in its corner. Its
    /// task is asked for the window's size once more instead ([`retry`](Self::retry)), and
    /// the window keeps its size. Only when the second request also goes unanswered for
    /// [`SETTLE`] does the window go back to the size the task has, as any other window does:
    /// a guest that cannot give the task that size is not asked for it every [`SETTLE`].
    ///
    /// A window shown scaled since the end of a move, whose task has not reported the new
    /// density within [`SETTLE`], shows it 1:1 again, without changing its size.
    pub fn tick(&mut self, now: Instant) -> Option<(u32, u32)> {
        if let Some(since) = self.interim_asked {
            if !self.dragging && now.saturating_duration_since(since) >= SETTLE {
                self.interim = 0;
                self.interim_asked = None;
            }
        }
        if let Some(ended) = self.drag_ended {
            if now.saturating_duration_since(ended) >= SETTLE {
                // The drag's late reports have all come by now.
                self.drag_ended = None;
                self.passed.clear();
            }
        }
        let (size, since) = self.asked?;
        if self.dragging || now.saturating_duration_since(since) < SETTLE {
            return None;
        }
        if self.retries() {
            self.retried = true;
            self.asked = Some((size, now));
            self.retry = Some(size);
            return None;
        }
        if self.retried {
            self.given_up = Some(size);
        }
        self.asked = None;
        let shown = window_size_of(self.guest, self.scale(), &[self.view]);
        if shown == self.view {
            return None;
        }
        self.view = shown;
        Some(shown)
    }

    /// When [`tick`](Self::tick) has something to do next if nothing else happens: the
    /// earliest of a size asked for, a scale shown while a density is awaited, and the late
    /// reports of an ended drag reaching [`SETTLE`]. `None` while it waits only for an event
    /// (the task's report, the end of a drag).
    pub fn next_due(&self) -> Option<Instant> {
        let mut due = None;
        if !self.dragging {
            earliest(&mut due, self.interim_asked.map(|since| since + SETTLE));
            earliest(&mut due, self.asked.map(|(_, since)| since + SETTLE));
        }
        earliest(&mut due, self.drag_ended.map(|ended| ended + SETTLE));
        due
    }
}

/// What a window's outer rectangle becomes when the desktop proposes `requested` (x, y, width,
/// height) and the window would rather have the size of the frame it shows (`frame_outer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRectRequest {
    pub requested: (i32, i32, i32, i32),
    /// The outer size of the frame the window shows, when the guest has not drawn the
    /// requested size yet. `None` before any frame.
    pub frame_outer: Option<(i32, i32)>,
    /// The user is dragging one of the window's edges right now. Nothing else holds a size:
    /// a snap, a maximise, a restore, the keyboard and a new monitor scale are the desktop
    /// placing the window, and its rectangle is taken as it is. The frame the guest draws for
    /// it is awaited with the last frame shown 1:1, and the guest is asked for the window's size.
    pub edge_drag: bool,
    /// The edges the user drags (left, top), as the desktop reported them when the drag
    /// started: an edge drag keeps the opposite edge where it is, whether the window grows or
    /// shrinks.
    pub moves: (bool, bool),
}

/// The rectangle a window takes for a proposed one ([`FrameRectRequest`]). A rectangle the
/// desktop places (a snap, a maximise, the keyboard, a new monitor scale) is taken as it is, so
/// a window the desktop put on a monitor stays on it. During the user's drag of an edge the
/// window takes the frame's size and keeps the edges the user is not dragging where the
/// proposal has them. Placing the frame at the proposed top left instead would push the right
/// or bottom edge out while the left or top edge shrinks the window, and the desktop would
/// compute the next proposal from the pushed rectangle, so the window would slide after the
/// mouse rather than resize.
pub fn frame_rect(request: FrameRectRequest) -> (i32, i32, i32, i32) {
    let (x, y, width, height) = request.requested;
    let Some((frame_width, frame_height)) = request.frame_outer.filter(|_| request.edge_drag)
    else {
        return request.requested;
    };
    let shift = |moved: bool, asked: i32, taken: i32| if moved { asked - taken } else { 0 };
    (
        x + shift(request.moves.0, width, frame_width),
        y + shift(request.moves.1, height, frame_height),
        frame_width,
        frame_height,
    )
}

/// The rectangle a proposal (`proposed`, x, y, width, height) stands for while the user drags
/// an edge: the one the pointer last asked for (`pointer`, as the desktop reported it while
/// sizing). Windows ends a size loop with one more proposal built from a rectangle the window
/// was held to earlier in the drag (the size of a frame it showed then), not from where the
/// pointer let go. Taken as it is, the guest was asked for that smaller, older size and the
/// window shrank to it after the release. Outside an edge drag, or before the pointer asked
/// for anything, the proposal stands.
pub fn edge_drag_proposal(
    pointer: Option<(i32, i32, i32, i32)>,
    proposed: (i32, i32, i32, i32),
    edge_drag: bool,
) -> (i32, i32, i32, i32) {
    match pointer {
        Some(pointer) if edge_drag => pointer,
        _ => proposed,
    }
}

/// What a window does when a frame of another size than its own is kept for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptFrame {
    /// The window takes the frame's size.
    TakeSize,
    /// The window keeps its rectangle and shows the frame in it. The guest is asked for the
    /// window's size instead.
    HoldAndAsk,
    /// Nothing to do: the window shows every frame as it comes.
    Ignore,
}

/// What to do with a kept frame: a window the desktop placed in an arranged (snapped) layout
/// keeps its rectangle, and one that holds its size already shows every frame as it comes.
pub fn kept_frame_action(held: bool, arranged: bool) -> KeptFrame {
    if held {
        KeptFrame::Ignore
    } else if arranged {
        KeptFrame::HoldAndAsk
    } else {
        KeptFrame::TakeSize
    }
}

/// Inputs and the decisions the sizing policy makes for them, which every host's adapter runs
/// through its own pure functions, so Windows and macOS decide alike for the same input.
pub mod vectors {
    use std::time::Duration;

    use super::{FramePlacement, Scale, SizeProposal};

    /// Where a frame goes in a window ([`super::frame_placement`]).
    #[derive(Debug, Clone, Copy)]
    pub struct PlacementCase {
        pub frame: (u32, u32),
        pub view: (u32, u32),
        pub scale: Scale,
        pub held: bool,
        pub expected: FramePlacement,
    }

    pub const PLACEMENTS: &[PlacementCase] = &[
        // A frame of the window's size fills it.
        PlacementCase {
            frame: (1000, 800),
            view: (1000, 800),
            scale: (1, 1),
            held: false,
            expected: FramePlacement {
                scale: (1, 1),
                origin: (0, 0),
                size: (1000, 800),
            },
        },
        // A window that does not hold its size shows a smaller frame at its top left, 1:1.
        PlacementCase {
            frame: (1000, 800),
            view: (1400, 900),
            scale: (1, 1),
            held: false,
            expected: FramePlacement {
                scale: (1, 1),
                origin: (0, 0),
                size: (1000, 800),
            },
        },
        // One that holds its size shows it 1:1 in its middle.
        PlacementCase {
            frame: (1000, 800),
            view: (1400, 900),
            scale: (1, 1),
            held: true,
            expected: FramePlacement {
                scale: (1, 1),
                origin: (200, 50),
                size: (1000, 800),
            },
        },
        // A task that keeps its density is shown at its window's scale.
        PlacementCase {
            frame: (500, 400),
            view: (1000, 800),
            scale: (2, 1),
            held: false,
            expected: FramePlacement {
                scale: (2, 1),
                origin: (0, 0),
                size: (1000, 800),
            },
        },
        // A frame too large for a window that holds its size is made to fit, in its middle.
        PlacementCase {
            frame: (2000, 1000),
            view: (1000, 1000),
            scale: (1, 1),
            held: true,
            expected: FramePlacement {
                scale: (1, 2),
                origin: (0, 250),
                size: (1000, 500),
            },
        },
    ];

    /// The colour beside a frame ([`super::uncovered_fill`]), with the theme `dark` or not.
    #[derive(Debug, Clone, Copy)]
    pub struct FillCase {
        pub see_through: bool,
        pub band: Option<u32>,
        pub fill: Option<u32>,
        pub splash: Option<u32>,
        pub dark: bool,
        pub expected: Option<u32>,
    }

    pub fn fills() -> Vec<FillCase> {
        let case = |see_through, band, fill, splash, dark, expected| FillCase {
            see_through,
            band,
            fill,
            splash,
            dark,
            expected,
        };
        vec![
            case(
                false,
                Some(0x0011_2233),
                Some(0x0044_5566),
                None,
                false,
                Some(0xFF11_2233),
            ),
            case(
                false,
                None,
                Some(0x0044_5566),
                Some(0x0077_8899),
                false,
                Some(0xFF44_5566),
            ),
            case(
                false,
                None,
                None,
                Some(0x0077_8899),
                true,
                Some(0xFF77_8899),
            ),
            case(
                false,
                None,
                None,
                None,
                true,
                Some(super::super::splash::background(true) | 0xFF00_0000),
            ),
            case(
                false,
                None,
                None,
                None,
                false,
                Some(super::super::splash::background(false) | 0xFF00_0000),
            ),
            case(true, Some(0x0011_2233), None, None, false, None),
        ]
    }

    /// Whether a window holds its size ([`super::size_is_held`]).
    #[derive(Debug, Clone, Copy)]
    pub struct HeldCase {
        pub proposal: SizeProposal,
        pub expected: bool,
    }

    const fn held(
        maximized: bool,
        fills_monitor: bool,
        user_sizing: bool,
        expected: bool,
    ) -> HeldCase {
        HeldCase {
            proposal: SizeProposal {
                maximized,
                fills_monitor,
                user_sizing,
                host_sizing: false,
                off_normal_size: false,
            },
            expected,
        }
    }

    pub const HELD: &[HeldCase] = &[
        held(true, false, false, true),
        held(false, true, false, true),
        held(false, false, false, false),
        held(false, false, true, false),
        held(false, true, true, true),
    ];

    /// The smallest client area ([`super::min_client_size`]).
    #[derive(Debug, Clone, Copy)]
    pub struct MinClientCase {
        pub dpi: u32,
        pub max: Option<(u32, u32)>,
        pub task: Option<(u32, u32)>,
        pub expected: (u32, u32),
    }

    pub const MIN_CLIENT: &[MinClientCase] = &[
        MinClientCase {
            dpi: 96,
            max: None,
            task: None,
            expected: (179, 179),
        },
        MinClientCase {
            dpi: 192,
            max: None,
            task: None,
            expected: (360, 360),
        },
        MinClientCase {
            dpi: 192,
            max: Some((300, 300)),
            task: None,
            expected: (300, 300),
        },
        MinClientCase {
            dpi: 192,
            max: None,
            task: Some((1000, 800)),
            expected: (1000, 800),
        },
    ];

    /// The times every window manager keeps.
    #[derive(Debug, Clone, Copy)]
    pub struct Timing {
        pub settle: Duration,
        pub tick: Duration,
        pub present_wait: Duration,
    }

    pub const TIMING: Timing = Timing {
        settle: Duration::from_secs(2),
        tick: Duration::from_millis(500),
        present_wait: Duration::from_millis(500),
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn fr30_a_turned_window_keeps_its_centre_within_the_work_area() {
        // A portrait window of 671 x 1197 with 16 x 8 of frame, in the middle of a 2560 x 1400
        // work area: it turns about its centre.
        let old = (937, 97, 687, 1205);
        let ((x, y, width, height), client) =
            super::turned_rect(old, (1197, 671), (16, 8), (0, 0, 2560, 1400));
        assert_eq!(client, (1197, 671));
        assert_eq!((width, height), (1213, 679));
        assert_eq!(x + width / 2, old.0 + old.2 / 2);
        assert_eq!(y + height / 2, old.1 + old.3 / 2);
        // Near the left edge, it moves right only as far as the work area needs.
        let ((x, _, _, _), _) = super::turned_rect(
            (10, 97, 687, 1205),
            (1197, 671),
            (16, 8),
            (0, 0, 2560, 1400),
        );
        assert_eq!(x, 0);
        // A work area too small for the turned window: it shrinks with its shape kept, and fits.
        let ((x, y, width, height), client) =
            super::turned_rect(old, (1197, 671), (16, 8), (0, 0, 1016, 1400));
        assert_eq!(client, (1000, 561));
        assert_eq!((x, width), (0, 1016));
        assert!(y >= 0 && y + height <= 1400);
    }

    use super::*;
    use crate::tasks::Bounds;

    fn task(width: i32, height: i32, density_dpi: u32) -> Task {
        Task {
            task_id: 7,
            bounds: Bounds {
                left: 30,
                top: 40,
                right: 30 + width,
                bottom: 40 + height,
            },
            package_name: "com.example.notes".into(),
            density_dpi,
            max_width: 1920,
            max_height: 1080,
            ..Task::default()
        }
    }

    /// FLO, task 149, a right edge drag on build 1.0.1-dev.12: the pointer asked for 1069x891
    /// while the window was held to the 1041x891 frame, the 1069 frame arrived and the window
    /// took it, and the size loop ended with a proposal of 1041x891. The guest was asked for
    /// 1041 and the window shrank to it 150 ms after the release.
    #[test]
    fn fr4_the_release_of_an_edge_drag_keeps_the_size_the_pointer_left() {
        let mut pointer = None;
        let mut shown = (343, 343, 1027, 891);
        // Each step: the pointer's rectangle (WM_SIZING), then Windows' proposal for it.
        for asked in [1041, 1055, 1069] {
            pointer = Some((343, 343, asked, 891));
            let taken = edge_drag_proposal(pointer, (343, 343, asked, 891), true);
            assert_eq!(taken, (343, 343, asked, 891));
            // Held to the frame shown, as keep_to_frame does.
            shown = frame_rect(FrameRectRequest {
                requested: taken,
                frame_outer: Some((shown.2, shown.3)),
                edge_drag: true,
                moves: (false, false),
            });
        }
        // The 1069 frame arrives and the window takes it.
        shown = (343, 343, 1069, 891);
        // The release: Windows proposes a rectangle the window was held to mid-drag.
        let released = edge_drag_proposal(pointer, (343, 343, 1041, 891), true);
        assert_eq!(released, (343, 343, 1069, 891));
        assert_eq!((released.2, released.3), (shown.2, shown.3));
        // Outside a drag a proposal is the desktop's and stands.
        assert_eq!(
            edge_drag_proposal(pointer, (0, 0, 800, 600), false),
            (0, 0, 800, 600)
        );
        assert_eq!(
            edge_drag_proposal(None, (343, 343, 1041, 891), true),
            (343, 343, 1041, 891)
        );
    }

    #[test]
    fn fr4_a_frame_at_the_new_density_before_its_report_is_shown_1_to_1() {
        // A move from 125% to 200% ends: the task is asked for 262 dpi and the window's
        // 1186x1693 1:1. Its first frame at 262 dpi comes before the guest reports the
        // density, while the window still shows the task at 262:164.
        let mut sizing = WindowSizing::new(&big(737, 1060, 164));
        let now = Instant::now();
        sizing.dpi_reported(120);
        sizing.dragging(true, now);
        sizing.dpi_changed(192);
        sizing.view_resized((1186, 1693), now);
        sizing.dragging(false, now);
        assert_eq!(
            sizing.settle(now),
            vec![density(262).unwrap(), live_resize(1186, 1693).unwrap()]
        );
        let scale = sizing.scale();
        assert_ne!(scale, (1, 1), "the report has not come yet");
        let views = [(1186, 1693)];
        // The frame at the new density fills the window 1:1, not 1.6 times it.
        assert_eq!(window_size_of((1186, 1693), scale, &views), (1186, 1693));
        // A frame still at the old density is measured at the move's scale.
        let old = window_size_of((737, 1060), scale, &views);
        assert_eq!(old, to_window_size((737, 1060), scale));
        assert_ne!(old, (1186, 1693));
        // After the report the same frame is 1:1 as well: the window never changes size.
        assert_eq!(sizing.guest_updated(&big(1186, 1693, 262)), None);
        assert_eq!(sizing.scale(), (1, 1));
        assert_eq!(
            window_size_of((1186, 1693), sizing.scale(), &views),
            (1186, 1693)
        );
    }

    /// A task on a display large enough for a 200% monitor.
    fn big(width: i32, height: i32, density_dpi: u32) -> Task {
        Task {
            max_width: 3840,
            max_height: 3840,
            ..task(width, height, density_dpi)
        }
    }

    fn resize(width: u32, height: u32) -> Option<TaskRequest> {
        Some(TaskRequest::Resize {
            task_id: 7,
            width,
            height,
            live: false,
        })
    }

    fn live_resize(width: u32, height: u32) -> Option<TaskRequest> {
        Some(TaskRequest::Resize {
            task_id: 7,
            width,
            height,
            live: true,
        })
    }

    fn density(density_dpi: u32) -> Option<TaskRequest> {
        Some(TaskRequest::SetDensity {
            task_id: 7,
            density_dpi,
            forced: false,
        })
    }

    #[test]
    fn fr4_sizes_asked_while_dragging_are_live_and_the_drag_end_reconfigures_once() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let now = Instant::now();
        assert_eq!(sizing.dragging(true, now), None);
        assert_eq!(sizing.view_resized((500, 300), now), live_resize(500, 300));
        assert_eq!(sizing.view_resized((600, 300), now), live_resize(600, 300));
        // The guest takes each live size and reports it as it would any other.
        assert_eq!(sizing.guest_updated(&task(500, 300, 130)), None);
        assert_eq!(sizing.guest_updated(&task(600, 300, 130)), None);
        assert!(!sizing.waiting());
        // The task has the size already; the end of the drag asks for it again, not live,
        // which is what reconfigures it, and waits for nothing.
        assert_eq!(sizing.dragging(false, now), resize(600, 300));
        assert!(!sizing.waiting());
        // The guest's report of it carries the same bounds and changes nothing.
        assert_eq!(sizing.guest_updated(&task(600, 300, 130)), None);
        assert_eq!(sizing.tick(now + SETTLE * 2), None);
        // A change of size outside a drag (a maximise, a snap) is live too.
        assert_eq!(sizing.view_resized((900, 700), now), live_resize(900, 700));
    }

    #[test]
    fn fr4_a_maximise_gives_the_task_its_size_live_then_reconfigures_it_at_that_size() {
        // A 608x1080 task on a monitor at 200%; the guest draws at most 1920x1080.
        let mut sizing = WindowSizing::new(&task(608, 1080, 320));
        let now = Instant::now();
        assert_eq!(sizing.reconfigure(now), None, "nothing to reconfigure");
        // The window is maximised to the most the guest can draw: no drag, one size.
        assert_eq!(
            sizing.view_resized((1920, 1080), now),
            live_resize(1920, 1080)
        );
        // Not before the guest has taken the size: the app would be recreated at a size it
        // has not drawn at, and the window would show the old picture on black meanwhile.
        assert_eq!(sizing.reconfigure(now), None);
        assert_eq!(sizing.guest_updated(&task(1920, 1080, 320)), None);
        // Then once, at the size the task has, which the window keeps.
        assert_eq!(sizing.reconfigure(now), resize(1920, 1080));
        assert_eq!(sizing.reconfigure(now), None, "asked once");
        assert_eq!(sizing.guest_updated(&task(1920, 1080, 320)), None);
        assert_eq!(sizing.tick(now + SETTLE * 2), None);
        // Restoring the window goes the same way.
        assert_eq!(
            sizing.view_resized((608, 1080), now),
            live_resize(608, 1080)
        );
        assert_eq!(sizing.guest_updated(&task(608, 1080, 320)), None);
        assert_eq!(sizing.reconfigure(now), resize(608, 1080));
    }

    #[test]
    fn fr4_a_maximise_on_a_monitor_larger_than_the_guest_asks_for_no_more_than_it_draws() {
        // A 4K monitor's work area at 200% is larger than the 1920x1080 the guest draws.
        let mut sizing = WindowSizing::new(&task(608, 1080, 320));
        assert_eq!(
            sizing.view_resized((3840, 2054), Instant::now()),
            live_resize(1920, 1080)
        );
        assert_eq!(sizing.max_client_size(), Some((1920, 1080)));
    }

    #[test]
    fn fr4_a_size_the_guest_never_takes_still_ends_with_the_task_reconfigured() {
        let mut sizing = WindowSizing::new(&task(608, 1080, 320));
        let start = Instant::now();
        sizing.view_resized((1920, 1080), start);
        assert_eq!(sizing.reconfigure(start + SETTLE / 2), None);
        // The window goes back to the task's size, and the task is reconfigured at it, so
        // it does not keep the configuration the live size held.
        assert_eq!(sizing.tick(start + SETTLE), Some((608, 1080)));
        assert_eq!(sizing.reconfigure(start + SETTLE), resize(608, 1080));
    }

    #[test]
    fn nfr3_a_size_asked_for_is_due_once_when_the_guest_has_had_its_time() {
        let mut sizing = WindowSizing::new(&task(608, 1080, 320));
        let start = Instant::now();
        assert_eq!(sizing.next_due(), None, "nothing waits");
        sizing.view_resized((1920, 1080), start);
        assert_eq!(sizing.next_due(), Some(start + SETTLE));
        assert_eq!(sizing.tick(start + SETTLE), Some((608, 1080)));
        assert_eq!(sizing.next_due(), None, "given up once, nothing waits");
        // While the user drags, a size asked for is not due: the drag's end is an event.
        let dragged = start + SETTLE * 2;
        sizing.dragging(true, dragged);
        sizing.view_resized((900, 1080), dragged);
        assert_eq!(sizing.next_due(), None);
        let ended = dragged + SETTLE / 4;
        sizing.dragging(false, ended);
        assert!(sizing
            .next_due()
            .is_some_and(|due| due >= dragged && due <= ended + SETTLE));
    }

    #[test]
    fn fr4_a_size_the_guest_keeps_within_the_tasks_limits_is_taken_as_its_answer() {
        let mut declared = task(800, 600, 130);
        declared.min_width = 700;
        declared.min_height = 500;
        let mut sizing = WindowSizing::new(&declared);
        let now = Instant::now();
        // A window one pixel narrower than the task's smallest size, as rounding at another
        // scale can make it.
        assert_eq!(sizing.view_resized((699, 650), now), live_resize(699, 650));
        // An earlier report, of the size the task had, is no answer.
        assert_eq!(sizing.guest_updated(&declared), None);
        assert!(sizing.waiting());
        assert_eq!(sizing.take_clamped(), None);
        // The guest gives the task its smallest width instead: that is the answer, at once.
        let mut given = declared.clone();
        given.bounds.right = given.bounds.left + 700;
        given.bounds.bottom = given.bounds.top + 650;
        assert_eq!(sizing.guest_updated(&given), Some((700, 650)));
        assert!(!sizing.waiting());
        assert_eq!(sizing.take_clamped(), Some(((699, 650), (700, 650))));
        assert_eq!(sizing.take_clamped(), None, "said once");
        // The task is reconfigured for its size without waiting for `SETTLE`.
        assert_eq!(sizing.reconfigure(now), resize(700, 650));
        assert_eq!(sizing.tick(now + SETTLE * 2), None);
        // Past the largest size the guest draws goes the same way.
        assert_eq!(
            guest_choice((2000, 400), Some((700, 500)), Some((1920, 1080))),
            (1920, 500)
        );
        assert_eq!(guest_choice((300, 200), None, None), (300, 200));
    }

    #[test]
    fn fr4_a_drag_that_starts_before_a_maximise_is_reconfigured_reconfigures_it_once() {
        let mut sizing = WindowSizing::new(&task(608, 1080, 320));
        let now = Instant::now();
        sizing.view_resized((1920, 1080), now);
        sizing.guest_updated(&task(1920, 1080, 320));
        // The user takes hold of the window before the reconfigure went out.
        assert_eq!(sizing.dragging(true, now), None);
        assert_eq!(sizing.reconfigure(now), None, "not under a drag");
        // A drag that only moves it still ends with the task reconfigured, once.
        assert_eq!(sizing.dragging(false, now), resize(1920, 1080));
        assert_eq!(sizing.reconfigure(now), None);
    }

    #[test]
    fn fr4_a_maximised_snapped_or_full_screen_window_keeps_its_size_and_only_a_drag_takes_the_guests(
    ) {
        let held = size_is_held;
        // Maximised or full screen: the desktop's size, whatever else goes on.
        for user_sizing in [false, true] {
            for host_sizing in [false, true] {
                let maximized = SizeProposal {
                    maximized: true,
                    user_sizing,
                    host_sizing,
                    ..SizeProposal::default()
                };
                assert!(held(maximized), "{maximized:?}");
                let full = SizeProposal {
                    fills_monitor: true,
                    ..maximized
                };
                assert!(held(SizeProposal {
                    maximized: false,
                    ..full
                }));
            }
        }
        // Snapped: the desktop proposes a size other than the restored one, and nobody drags.
        assert!(held(SizeProposal {
            off_normal_size: true,
            ..SizeProposal::default()
        }));
        // A drag of an edge takes the guest's answer, as does a size the window gives itself
        // (a frame's, a new scale's).
        assert!(!held(SizeProposal {
            off_normal_size: true,
            user_sizing: true,
            ..SizeProposal::default()
        }));
        assert!(!held(SizeProposal {
            off_normal_size: true,
            host_sizing: true,
            ..SizeProposal::default()
        }));
        // Restored to its own size.
        assert!(!held(SizeProposal::default()));
    }

    #[test]
    fn fr4_a_maximised_window_asks_the_guest_for_its_work_area_not_its_whole_monitor() {
        // A 2880x1800 monitor at 200% whose taskbar takes 96 pixels: the work area is
        // 2880x1704, and a maximised window hangs 13 pixels of border off each edge.
        let frame = (26, 26);
        let outer = maximized_outer((2880, 1704), frame);
        assert_eq!(outer, (2906, 1730));
        // Its client area is the work area, so the taskbar stays visible.
        let client = ((outer.0 - frame.0) as u32, (outer.1 - frame.1) as u32);
        assert_eq!(client, (2880, 1704));
        // The guest is asked for that size, not the monitor's 2880x1800.
        let mut settings = task(1041, 1495, 262);
        settings.max_width = 2880;
        settings.max_height = 2880;
        let mut sizing = WindowSizing::new(&settings);
        assert_eq!(
            sizing.view_resized(client, Instant::now()),
            live_resize(2880, 1704)
        );
        // Its client area starts at the work area's corner.
        assert_eq!(maximized_position(0, 2880, outer.0, 13), -13);
        assert_eq!(maximized_position(0, 1704, outer.1, 13), -13);
    }

    #[test]
    fn fr4_a_window_maximised_on_a_monitor_smaller_than_the_primary_stays_on_its_screen() {
        // A 2048x1152 monitor whose work area is 2048x1104, beside a larger primary one, at
        // 100%: the window fills its own work area, 2064x1120 with its borders, whatever size
        // Windows measured on the primary monitor.
        assert_eq!(maximized_outer((2048, 1104), (16, 16)), (2064, 1120));
        // On a 4K monitor it fills that work area as well: the guest's largest frame is shown
        // in it, and the window does not shrink to it.
        assert_eq!(maximized_outer((3840, 2112), (16, 16)), (3856, 2128));
        // A work area of nothing still gives a window.
        assert_eq!(maximized_outer((0, 0), (0, 0)), (1, 1));
    }

    #[test]
    fn fr4_a_maximised_window_holds_its_size_even_at_its_restored_size() {
        // The restored-size bookkeeping (a proposal of the window's restored size) never lets
        // a maximised window go: only a restore does, which is no longer maximised.
        for off_normal_size in [false, true] {
            for user_sizing in [false, true] {
                for host_sizing in [false, true] {
                    let proposal = SizeProposal {
                        maximized: true,
                        fills_monitor: false,
                        user_sizing,
                        host_sizing,
                        off_normal_size,
                    };
                    assert!(size_is_held(proposal), "{proposal:?}");
                }
            }
        }
        // Restored to its restored size, it takes its frames' size again.
        assert!(!size_is_held(SizeProposal {
            host_sizing: true,
            ..SizeProposal::default()
        }));
    }

    #[test]
    fn fr4_a_held_frame_that_is_not_pending_is_placed_as_before() {
        // Settings at 1041x1495, drawn at its window's density, maximised on the 2880x1800 main
        // monitor: a held frame of another size that is not pending (shown_frame_placement
        // stretches none) is placed 1:1 in the window's middle, as it always was.
        let placed = frame_placement((1041, 1495), (2880, 1704), (1, 1), true);
        assert_eq!(
            placed,
            FramePlacement {
                scale: (1, 1),
                origin: (919, 104),
                size: (1041, 1495),
            }
        );
        // The frame of the maximised size fills the window from its top left.
        let placed = frame_placement((2880, 1704), (2880, 1704), (1, 1), true);
        assert_eq!(placed.origin, (0, 0));
        assert_eq!(placed.size, (2880, 1704));
        // A window that does not hold its size shows its frame at its top left, as it always did.
        let placed = frame_placement((1041, 1495), (2880, 1704), (1, 1), false);
        assert_eq!(placed.origin, (0, 0));
        assert_eq!(placed.size, (1041, 1495));
    }

    #[test]
    fn fr4_a_maximise_shows_the_last_frame_as_1_0_0_does_never_changing_its_shape() {
        use crate::compositor::frame_follow::{Arrival, FrameFollow};
        let shown = |follow: &FrameFollow, frame: (u32, u32)| {
            shown_frame_placement(frame, follow.view(), (1, 1), true, follow.stretched())
        };
        // FLO restored at 471x831 on the 2880x1800 main monitor at 200%, maximised (the button,
        // a double click on the title bar and SC_MAXIMIZE take the same path): the client
        // becomes 2880x1704 and no frame of that size has come yet.
        let mut follow = FrameFollow::new((471, 831));
        follow.set_limit(Some((2880, 2880)));
        assert_eq!(follow.frame_arrived((471, 831)), Arrival::Show);
        follow.set_held(true);
        follow.view_taken((2880, 1704));
        assert!(follow.pending());
        assert!(!follow.stretched());
        // FLO keeps drawing its old size meanwhile: shown 1:1 in the window's middle, as 1.0.0
        // shows it, with the same scale on both axes, and nothing filled around it.
        assert_eq!(follow.frame_arrived((471, 831)), Arrival::Show);
        let placed = shown(&follow, (471, 831));
        assert_eq!(
            placed,
            frame_placement((471, 831), (2880, 1704), (1, 1), true)
        );
        assert_eq!(placed.scale, (1, 1));
        assert_eq!(placed.size, (471, 831));
        assert_eq!(placed.origin, ((2880 - 471) / 2, (1704 - 831) / 2));
        let (x, y) = placement_ratios((471, 831), placed);
        assert_eq!(x, y);
        assert!(!follow.strips_filled(placed));
        // The frame of the maximised size comes and covers the window 1:1.
        assert_eq!(follow.frame_arrived((2880, 1704)), Arrival::Show);
        assert!(!follow.pending());
        let placed = shown(&follow, (2880, 1704));
        assert_eq!((placed.origin, placed.size), ((0, 0), (2880, 1704)));
        assert!(!follow.strips_filled(placed));
        // Snapped or restored to a smaller size while held: the large frame is scaled down to
        // fit, keeping its shape, until the frame of the new size comes.
        follow.view_taken((1440, 1704));
        assert!(follow.pending());
        let placed = shown(&follow, (2880, 1704));
        assert_eq!(
            placed,
            frame_placement((2880, 1704), (1440, 1704), (1, 1), true)
        );
        let (x, y) = placement_ratios((2880, 1704), placed);
        assert_eq!(x, y);
        // Settings (1041x1495), and a task kept at another density, keep their shape too.
        let placed = shown_frame_placement((1041, 1495), (2880, 1704), (1, 1), true, false);
        assert_eq!((placed.size, placed.scale), ((1041, 1495), (1, 1)));
        let placed = frame_placement((1041, 1495), (2880, 1704), (82, 131), true);
        let (x, y) = placement_ratios((1041, 1495), placed);
        assert_eq!(x, y);
    }

    #[test]
    fn fr4_a_size_limited_maximise_on_a_secondary_monitor_fills_what_the_frame_leaves() {
        use crate::compositor::frame_follow::FrameFollow;
        let filled = |follow: &FrameFollow| {
            let frame = follow.shown().unwrap_or(follow.view());
            let placement =
                shown_frame_placement(frame, follow.view(), (1, 1), true, follow.stretched());
            follow.strips_filled(placement)
        };
        // On a 2560x1440 monitor at 125% the guest can draw at most 2400x1380 window pixels
        // for a task kept at the main monitor's density; the maximised window is 2560x1380.
        let mut follow = FrameFollow::new((1140, 836));
        follow.set_limit(Some((2400, 1380)));
        follow.frame_arrived((1140, 836));
        follow.set_held(true);
        follow.view_taken((2560, 1380));
        // The window is beyond what the guest can draw, so no frame will ever cover it: the
        // strips beside the unstretched last frame are filled from the start.
        assert!(follow.pending());
        assert!(!follow.stretched());
        let placed = shown_frame_placement((1140, 836), (2560, 1380), (1, 1), true, false);
        assert_eq!((placed.size, placed.scale), ((1140, 836), (1, 1)));
        assert!(filled(&follow));
        // The guest's answer at its limit: shown 1:1, the strips beside it filled.
        follow.frame_arrived((2400, 1380));
        assert!(!follow.pending());
        let placed = shown_frame_placement((2400, 1380), (2560, 1380), (1, 1), true, false);
        assert_eq!((placed.origin, placed.size), ((80, 0), (2400, 1380)));
        assert!(filled(&follow));
        // On the main monitor the frame of the maximised size covers the window: nothing is
        // filled, as in 1.0.0.
        let mut follow = FrameFollow::new((1041, 1495));
        follow.set_limit(Some((2880, 2880)));
        follow.frame_arrived((1041, 1495));
        follow.set_held(true);
        follow.view_taken((2880, 1704));
        assert!(!filled(&follow));
        follow.frame_arrived((2880, 1704));
        assert!(!filled(&follow));
    }

    #[test]
    fn fr4_a_capped_frame_is_shown_in_a_maximised_window_centred_or_scaled_to_fit() {
        // A task at the 200% main monitor's density, maximised on a 125% monitor: the window
        // is 2560x1380 and shows its task at 82:131, so it asked for 4087x2204 task pixels.
        // The guest's display holds 2880 across, so the frame is 2880x2205.
        let scale = scale_between(density_for_dpi(120), density_for_dpi(192));
        assert_eq!(scale, (82, 131));
        let view = (2560, 1380);
        let placed = frame_placement((2880, 2205), view, scale, true);
        // Scaled to fill the height, keeping its shape, and centred across.
        assert_eq!(placed.scale, (92, 147));
        assert_eq!(placed.size, (1802, 1380));
        assert_eq!(placed.origin, (379, 0));
        // A click beside the frame lands on its nearest edge; one on it, where it shows.
        assert_eq!(placed.to_frame((100.0, 10.0), view), (0.0, 10.0));
        assert_eq!(placed.to_frame((2559.0, 10.0), view), (1801.0, 10.0));
        assert_eq!(placed.to_frame((384.0, 7.0), view), (5.0, 7.0));
        // Dragged out of the window, it keeps going.
        assert_eq!(placed.to_frame((-10.0, 5.0), view), (-389.0, 5.0));

        // A task drawn at its window's density is shown 1:1 in the window's middle.
        let placed = frame_placement((3840, 2000), (4096, 2100), (1, 1), true);
        assert_eq!(
            placed,
            FramePlacement {
                scale: (1, 1),
                origin: (128, 50),
                size: (3840, 2000),
            }
        );
        // And made smaller only when it does not fit.
        let placed = frame_placement((2000, 1000), (1000, 1000), (1, 1), true);
        assert_eq!(placed.scale, (1, 2));
        assert_eq!(placed.size, (1000, 500));
        assert_eq!(placed.origin, (0, 250));

        // A window that does not hold its size has the size of its frame, at its top left.
        let placed = frame_placement((2880, 2205), view, scale, false);
        assert_eq!(placed.origin, (0, 0));
        assert_eq!(placed.scale, scale);
        assert_eq!(placed.size, to_window_size((2880, 2205), scale));
        // Nor is a frame that fills the window moved.
        let placed = frame_placement((1000, 800), (1000, 800), (1, 1), true);
        assert_eq!(placed.origin, (0, 0));
        assert_eq!(placed.size, (1000, 800));
    }

    #[test]
    fn fr4_a_window_maximised_smaller_than_the_work_area_is_centred_on_it() {
        // A 1920x1080 client (1936x1119 outer at 100%) on a 3840x2100 work area at (0, 0).
        assert_eq!(maximized_position(0, 3840, 1936, 8), 952);
        assert_eq!(maximized_position(0, 2100, 1119, 8), 490);
        // On a second monitor, from its own corner.
        assert_eq!(maximized_position(2560, 3840, 1936, 8), 2560 + 952);
        // A window as large as the work area, borders and all, hangs its border off the edge.
        assert_eq!(maximized_position(0, 1920, 1936, 8), -8);
        assert_eq!(maximized_position(0, 1920, 1920, 0), 0);
    }

    #[test]
    fn fr4_a_window_that_fills_the_work_area_starts_at_its_edge_wherever_it_was() {
        // A maximised window took the work area's frame (1040x736 outer at 100%, a 1024x720
        // client) while it still stood where its smaller frame was centred, at (304, 202).
        // Its client area starts at the work area's corner all the same.
        assert_eq!(maximized_position(0, 1024, 1040, 8), -8);
        assert_eq!(maximized_position(0, 720, 736, 8), -8);
        // On a second monitor to the right of the primary, and on one above it.
        assert_eq!(maximized_position(1920, 2048, 2064, 8), 1912);
        assert_eq!(maximized_position(-1152, 1104, 1120, 8), -1160);
    }

    #[test]
    fn nfr8_every_host_follows_its_windows_at_the_same_pace() {
        // The manager looks at its timers often enough that a size the guest did not take
        // is followed soon after SETTLE, and a window host is not waited for past one tick.
        assert!(MANAGER_TICK * 4 <= SETTLE);
        assert!(PRESENT_WAIT <= MANAGER_TICK);
        assert!(!PRESENT_WAIT.is_zero() && !MANAGER_TICK.is_zero());
    }

    #[test]
    fn nfr8_the_shared_vectors_are_the_cores_own_decisions() {
        use super::vectors::*;
        for case in PLACEMENTS {
            assert_eq!(
                frame_placement(case.frame, case.view, case.scale, case.held),
                case.expected,
                "{case:?}"
            );
        }
        for case in fills() {
            assert_eq!(
                uncovered_fill(case.see_through, case.band, case.fill, case.splash, || {
                    super::super::splash::background(case.dark)
                }),
                case.expected,
                "{case:?}"
            );
        }
        for case in HELD {
            assert_eq!(size_is_held(case.proposal), case.expected, "{case:?}");
        }
        for case in MIN_CLIENT {
            assert_eq!(
                min_client_size(case.dpi, case.max, case.task),
                case.expected,
                "{case:?}"
            );
        }
        assert_eq!(TIMING.settle, SETTLE);
        assert_eq!(TIMING.tick, MANAGER_TICK);
        assert_eq!(TIMING.present_wait, PRESENT_WAIT);
    }

    #[test]
    fn fr4_a_pending_frame_is_shown_unscaled_in_the_middle_of_the_window() {
        // A 1200x800 frame in a window maximised to 2560x1380 before the guest drew at that
        // size: shown 1:1, never stretched, in the window's middle.
        let placed = frame_placement((1200, 800), (2560, 1380), (1, 1), true);
        assert_eq!(placed.scale, (1, 1));
        assert_eq!(placed.size, (1200, 800));
        assert_eq!(placed.origin, (680, 290));
        // A window that is not held shows its last frame 1:1 at its top left.
        let placed = frame_placement((2560, 1380), (1280, 690), (1, 1), false);
        assert_eq!(placed.scale, (1, 1));
        assert_eq!(placed.size, (2560, 1380));
        assert_eq!(placed.origin, (0, 0));
    }

    #[test]
    fn fr4_the_strips_beside_an_unscaled_pending_frame_are_filled_with_the_apps_colour() {
        let unused = || -> u32 { panic!("the theme is read only when nothing else is known") };
        // The colour of the frame's top edge comes first.
        assert_eq!(
            uncovered_fill(
                false,
                Some(0xFF12_3456),
                Some(0xFF65_4321),
                Some(0xFFAB_CDEF),
                unused
            ),
            Some(0xFF12_3456)
        );
        assert_eq!(
            uncovered_fill(false, None, Some(0xFF65_4321), Some(0xFFAB_CDEF), unused),
            Some(0xFF65_4321)
        );
        // Then the splash background, then the theme's colour.
        assert_eq!(
            uncovered_fill(false, None, None, Some(0xFFAB_CDEF), unused),
            Some(0xFFAB_CDEF)
        );
        // Always opaque, even from a colour read without alpha, so the desktop never shows
        // through.
        assert_eq!(
            uncovered_fill(false, None, None, None, || 0x0020_2020),
            Some(0xFF20_2020)
        );
        assert_eq!(
            uncovered_fill(false, Some(0x0012_3456), None, None, unused),
            Some(0xFF12_3456)
        );
        // A see-through window keeps its transparency.
        assert_eq!(
            uncovered_fill(true, Some(0xFF12_3456), None, None, unused),
            None
        );
    }

    #[test]
    fn fr4_a_filled_window_does_not_scale_its_pending_frame() {
        // Left and right strips beside a 1:1 frame in a wider maximised window: the frame
        // keeps its size and the strips (680 pixels each side) are what the fill covers.
        let view = (2560, 1380);
        let placed = frame_placement((1200, 800), view, (1, 1), true);
        assert_eq!(placed.scale, (1, 1));
        assert_eq!(placed.size, (1200, 800));
        let left = placed.origin.0;
        let right = view.0 - placed.origin.0 - placed.size.0;
        assert_eq!((left, right), (680, 680));
        assert!(uncovered_fill(false, None, None, None, || 0).is_some());
    }

    #[test]
    fn fr4_the_maximise_button_and_a_title_bar_double_click_take_the_same_path() {
        // Both give the same command for the window's state.
        assert_eq!(maximize_command(false), MaximizeCommand::Maximize);
        assert_eq!(maximize_command(true), MaximizeCommand::Restore);
        // The first click of a double click enters the move loop and leaves it without moving:
        // no drag is reported, as for the button, so no pending size is taken early.
        let mut double_click = MoveLoop::default();
        double_click.entered();
        let reports = [double_click.exited()];
        assert_eq!(reports, [None]);
        // A real drag still reports its start once and its end.
        let mut drag = MoveLoop::default();
        drag.entered();
        assert_eq!(drag.moved(), Some(true));
        assert_eq!(drag.moved(), None);
        assert_eq!(drag.exited(), Some(false));
        // A move outside a loop reports nothing.
        assert_eq!(drag.moved(), None);
    }

    #[test]
    fn fr4_a_window_rescaled_larger_than_its_monitor_stays_within_it_and_on_it() {
        // A 2880x2707 window on a 125% monitor moves to a 200% one of 2880x1800 whose work area
        // is 2880x1728; the desktop suggests it 1.6 times larger. The guest draws 2880x2880,
        // which with the window's borders is 2912x2896: the work area is the smaller in both.
        let suggested = (-1700, -400, 4643, 4348);
        let limit = (2880, 1728);
        let (left, top, width, height) = rescaled_rect(suggested, limit);
        assert_eq!((width, height), (2880, 1728), "within the work area");
        // Centred on the suggested rectangle, whose middle stays where it was.
        assert_eq!(left + width / 2, -1700 + 4643 / 2);
        assert_eq!(top + height / 2, -400 + 4348 / 2);
        // A suggestion that fits is taken as it is.
        assert_eq!(
            rescaled_rect((100, 50, 1670, 1068), limit),
            (100, 50, 1670, 1068)
        );
    }

    #[test]
    fn fr4_the_drag_end_asks_for_a_size_the_guest_has_not_reported_yet() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let start = Instant::now();
        sizing.dragging(true, start);
        assert_eq!(
            sizing.view_resized((700, 300), start),
            live_resize(700, 300)
        );
        let end = start + SETTLE / 4;
        assert_eq!(sizing.dragging(false, end), resize(700, 300));
        assert!(sizing.waiting());
        // The answer to either request clears the wait.
        assert_eq!(sizing.guest_updated(&task(700, 300, 130)), None);
        assert!(!sizing.waiting());
        assert_eq!(sizing.tick(end + SETTLE * 2), None);
    }

    #[test]
    fn fr4_the_drag_end_asks_for_no_more_than_the_guest_can_draw() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let now = Instant::now();
        sizing.dragging(true, now);
        assert_eq!(
            sizing.view_resized((2560, 900), now),
            live_resize(1920, 900)
        );
        assert_eq!(sizing.dragging(false, now), resize(1920, 900));
    }

    #[test]
    fn fr4_a_drag_that_does_not_resize_the_task_asks_nothing_at_its_end() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let now = Instant::now();
        // The user only moves the window.
        assert_eq!(sizing.dragging(true, now), None);
        assert_eq!(sizing.dragging(false, now), None);
        // A size the task has already is not a resize either.
        sizing.dragging(true, now);
        assert_eq!(sizing.view_resized((400, 300), now), None);
        assert_eq!(sizing.dragging(false, now), None);
        // An end the window reports twice asks once.
        sizing.dragging(true, now);
        sizing.view_resized((500, 300), now);
        assert_eq!(sizing.dragging(false, now), resize(500, 300));
        assert_eq!(sizing.dragging(false, now), None);
    }

    #[test]
    fn fr4_a_start_the_window_reports_twice_does_not_forget_the_live_sizes() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let now = Instant::now();
        sizing.dragging(true, now);
        sizing.view_resized((500, 300), now);
        assert_eq!(sizing.dragging(true, now), None);
        assert_eq!(sizing.dragging(false, now), resize(500, 300));
    }

    #[test]
    fn fr4_a_window_stays_at_least_the_smallest_task_size_on_its_monitor() {
        // 220 dp at 130, 196 and 262 dpi.
        assert_eq!(min_client_size(96, None, None), (179, 179));
        assert_eq!(min_client_size(144, None, None), (270, 270));
        assert_eq!(min_client_size(192, Some((1920, 1080)), None), (360, 360));
        assert_eq!(
            min_client_size(0, None, None),
            (179, 179),
            "no DPI counts as 100%"
        );
        // A guest that draws less than that decides.
        assert_eq!(min_client_size(192, Some((200, 1080)), None), (200, 360));
    }

    #[test]
    fn fr4_a_window_respects_a_minimum_its_app_declares_above_the_default() {
        assert_eq!(min_client_size(96, None, Some((700, 500))), (700, 500));
        // Each direction on its own: the default still holds where the app asks for less.
        assert_eq!(min_client_size(96, None, Some((700, 100))), (700, 179));
        assert_eq!(min_client_size(192, None, Some((200, 500))), (360, 500));
        // Never more than the guest can draw.
        assert_eq!(
            min_client_size(96, Some((600, 1080)), Some((700, 500))),
            (600, 500)
        );
    }

    #[test]
    fn fr4_the_window_hears_its_tasks_minimum_and_any_change_to_it() {
        let mut declared = task(400, 300, 130);
        declared.min_width = 700;
        declared.min_height = 500;
        let mut sizing = WindowSizing::new(&declared);
        assert_eq!(sizing.task_size().2, Some((700, 500)));
        // Another activity on top of the task declares another minimum.
        declared.min_width = 800;
        sizing.guest_updated(&declared);
        assert_eq!(sizing.task_size().2, Some((800, 500)));
    }

    #[test]
    fn fr4_a_scaled_frame_of_the_asked_size_fills_exactly_the_size_dragged_to() {
        use crate::compositor::frame_follow::{Arrival, FrameFollow};
        use crate::compositor::resize_latency::ResizeLatency;
        // A 200% monitor showing a task drawn at 130 dpi: 1009x700 window pixels go to the
        // guest as 501x347, and 501x347 rounded back is 1010x699.
        let scale = scale_between(262, 130);
        assert_eq!(to_task_size((1009, 700), scale), (501, 347));
        assert_eq!(to_window_size((501, 347), scale), (1010, 699));
        // The frame of the size asked for is the size asked for.
        assert_eq!(
            window_size_of((501, 347), scale, &[(1009, 700)]),
            (1009, 700)
        );
        // Any other frame is its own size at the scale, and an empty size names nothing.
        assert_eq!(
            window_size_of((500, 347), scale, &[(1009, 700)]),
            (1008, 699)
        );
        assert_eq!(window_size_of((1, 1), scale, &[(0, 0)]), (2, 2));
        // 1:1 is the frame's size, as before.
        assert_eq!(
            window_size_of((800, 600), (1, 1), &[(801, 600)]),
            (800, 600)
        );

        // The window shows a 1009x700 frame and the user drags to 1009x700 from 900x700:
        // the frame of 501x347 is shown at once, not kept for a window a pixel off the drag.
        let mut follow = FrameFollow::new((900, 700));
        let mut latency = ResizeLatency::new();
        let now = Instant::now();
        let first = window_size_of((447, 347), scale, &[follow.view()]);
        assert_eq!(follow.frame_arrived(first), Arrival::Show);
        latency.frame_shown(first, now);
        follow.view_taken((1009, 700));
        latency.view_changed((1009, 700), now);
        let frame = window_size_of((501, 347), scale, &[follow.view(), (1009, 700)]);
        assert_eq!(follow.frame_arrived(frame), Arrival::Show);
        // And the wait for it ends with it, so it is neither lost from the summary nor
        // reported as a window stuck at its old size.
        assert!(latency
            .frame_shown(frame, now + Duration::from_millis(80))
            .is_some());
        assert_eq!(latency.stuck(now + Duration::from_secs(3)), None);
    }

    #[test]
    fn fr4_a_task_that_keeps_its_density_is_shown_at_the_same_physical_size() {
        assert_eq!(scale_between(262, 130), (131, 65));
        assert_eq!(scale_between(196, 130), (98, 65));
        assert_eq!(scale_between(160, 240), (2, 3));
        assert_eq!(scale_between(0, 130), (1, 1));
        assert_eq!(to_window_size((400, 300), (3, 2)), (600, 450));
        assert_eq!(to_task_size((600, 450), (3, 2)), (400, 300));
        let mut sizing = WindowSizing::with_mode(&task(400, 300, 130), ScalingMode::System);
        // It opens on a 150% monitor: the same size to the eye as a task drawn there at 196
        // dpi, and no density asked for.
        assert_eq!(sizing.dpi_reported(144), (Some((603, 452)), None));
        assert_eq!(sizing.scale(), (98, 65));
        assert_eq!(sizing.max_client_size(), Some((2895, 1628)));
        assert_eq!(
            sizing.task_size(),
            ((400, 300), Some((2895, 1628)), None),
            "the task keeps its size; the limits are the window's"
        );
        let now = Instant::now();
        assert_eq!(sizing.view_resized((603, 452), now), None);
        // A move to a 200% monitor asks nothing either.
        assert_eq!(sizing.dpi_changed(192), None);
        assert_eq!(sizing.scale(), (131, 65));
        assert_eq!(sizing.view_resized((806, 605), now), None);
        // The guest resizing the task on its own resizes the window at the scale.
        assert_eq!(
            sizing.guest_updated(&task(500, 300, 130)),
            Some((1008, 605))
        );
    }

    /// YouTube on build 1.0.1-dev.23, kept at 262 dpi (the 200% main monitor's) in the system
    /// way, maximised on a 2560x1440 secondary monitor at 125% (164 dpi) whose taskbar leaves
    /// a 2560x1380 work area. Its task asked for 4090x2205: the size a task drawn at 164 dpi
    /// in that window would be, at 262 dpi, so the app looks as large there as an app drawn
    /// at the monitor's own density. That is what the system way promises, not a task larger
    /// than its window needs; on the main monitor the same maximise is 1:1.
    #[test]
    fn fr4_a_system_mode_task_maximised_on_a_lower_scale_monitor_draws_at_its_own_density() {
        let mut settings = task(1229, 903, 262);
        settings.max_width = 4096;
        settings.max_height = 4096;
        let now = Instant::now();

        let mut secondary = WindowSizing::with_mode(&settings, ScalingMode::System);
        assert_eq!(secondary.dpi_reported(120), (Some((769, 565)), None));
        assert_eq!(secondary.scale(), (82, 131));
        // The 4096 pixel guest display is 2564 window pixels wide here, so the work area fits.
        assert_eq!(secondary.max_client_size(), Some((2564, 2564)));
        assert_eq!(
            secondary.view_resized((2560, 1380), now),
            live_resize(4090, 2205)
        );

        let mut main = WindowSizing::with_mode(&settings, ScalingMode::System);
        main.dpi_reported(192);
        assert_eq!(main.scale(), (1, 1));
        assert_eq!(
            main.view_resized((2880, 1704), now),
            live_resize(2880, 1704)
        );
    }

    #[test]
    fn fr4_density_follows_the_monitor_scale() {
        assert_eq!(density_for_dpi(96), 130);
        assert_eq!(density_for_dpi(120), 164);
        assert_eq!(density_for_dpi(144), 196);
        assert_eq!(density_for_dpi(168), 228);
        assert_eq!(density_for_dpi(192), 262);
        assert_eq!(density_for_dpi(240), 328);
        assert_eq!(density_for_dpi(288), 392);
        assert_eq!(density_for_dpi(96), DENSITY_AT_BASE_DPI);
        assert_eq!(
            density_for_dpi(0),
            130,
            "a monitor that reports nothing is 100%"
        );
        for dpi in 1..=960 {
            assert_eq!(density_for_dpi(dpi) % 2, 0, "{dpi} dpi: densities are even");
        }
    }

    #[test]
    fn fr4_dp_and_dip_convert_by_their_definitions_at_each_scale() {
        // Android's desktop dp is 10.4 / 48 mm (1/117.23 inch) and a DIP 1/96 inch at 100%, so
        // a dp is 0.819 DIP and Android draws at 131 x the scale, rounded to an even density.
        // (scale in percent, the monitor's DPI, Android's density there, 100 dp in pixels, the
        // smallest task Android allows, 220 dp, in pixels)
        let scales = [
            (100, 96, 130, 81, 179),
            (125, 120, 164, 103, 226),
            (150, 144, 196, 123, 270),
            (175, 168, 228, 143, 314),
            (200, 192, 262, 164, 360),
            (250, 240, 328, 205, 451),
        ];
        for (percent, dpi, density, px_100_dp, px_220_dp) in scales {
            assert_eq!(density_for_dpi(dpi), density, "{percent}%");
            assert_eq!(dp_to_px(100, density), px_100_dp, "{percent}%");
            assert_eq!(px_to_dp(px_100_dp, density), 100, "{percent}%");
            assert_eq!(min_client_size(dpi, None, None).0, px_220_dp, "{percent}%");
            // 100 dp is 81.9 DIP, which is 81.9 x the scale in the monitor's pixels. Rounding
            // the density to an even number moves it by less than 1%, and the pixel count
            // then rounds to a whole pixel, which at 100% is itself more than 1% of 81 pixels.
            let dip = 100.0 * 96.0 * (10.4 / 25.4) * (160.0 / 48.0) / 160.0;
            let wanted = dip * f64::from(percent) / 100.0;
            let exact_density = wanted * 160.0 / 100.0;
            assert!(
                (f64::from(density) - exact_density).abs() / exact_density < 0.01,
                "{percent}%: density {density} for {exact_density}"
            );
            assert!(
                (f64::from(px_100_dp) - wanted).abs() <= wanted * 0.01 + 0.5,
                "{percent}%: {px_100_dp} pixels for {wanted}"
            );
            assert_eq!(dip_to_px(100, dpi), percent, "{percent}%");
        }
    }

    #[test]
    fn fr4_a_size_keeps_its_density_independent_size_across_densities() {
        assert_eq!(rescale((548, 974), 160, 320), (1096, 1948));
        assert_eq!(rescale((1096, 1948), 320, 160), (548, 974));
        assert_eq!(rescale((548, 974), 160, 240), (822, 1461));
        assert_eq!(rescale((548, 974), 0, 320), (548, 974));
        assert_eq!(
            rescale((1, 1), 320, 160),
            (1, 1),
            "never shrinks to nothing"
        );
    }

    #[test]
    fn fr4_resizing_the_window_asks_the_guest_for_its_client_size() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let now = Instant::now();
        assert_eq!(sizing.view_resized((640, 480), now), live_resize(640, 480));
        // The same size again, or the size the task already has, asks nothing.
        assert_eq!(sizing.view_resized((640, 480), now), None);
        let mut fresh = WindowSizing::new(&task(400, 300, 130));
        assert_eq!(fresh.view_resized((400, 300), now), None);
        assert_eq!(
            fresh.view_resized((0, 300), now),
            None,
            "a minimised window"
        );
    }

    #[test]
    fn fr4_the_guest_is_never_asked_for_more_than_it_can_draw() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        assert_eq!(sizing.max_client_size(), Some((1920, 1080)));
        assert_eq!(
            sizing.view_resized((2560, 900), Instant::now()),
            live_resize(1920, 900)
        );
    }

    #[test]
    fn fr4_the_window_does_not_jump_while_the_guest_catches_up() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let now = Instant::now();
        sizing.dragging(true, now);
        sizing.view_resized((500, 300), now);
        sizing.view_resized((600, 300), now);
        // The guest reports the sizes on the way; the window keeps the user's size.
        assert_eq!(sizing.guest_updated(&task(500, 300, 130)), None);
        assert!(sizing.waiting());
        assert_eq!(sizing.guest_updated(&task(600, 300, 130)), None);
        assert!(!sizing.waiting());
        assert_eq!(sizing.dragging(false, now), resize(600, 300));
        assert_eq!(sizing.tick(now + SETTLE * 2), None);
    }

    #[test]
    fn fr4_a_size_the_guest_does_not_take_is_not_left_stretched() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let start = Instant::now();
        sizing.view_resized((700, 300), start);
        // The guest gives the task another size than the one asked for.
        assert_eq!(sizing.guest_updated(&task(650, 300, 130)), None);
        assert_eq!(sizing.tick(start + SETTLE / 2), None, "it may still come");
        assert_eq!(sizing.tick(start + SETTLE), Some((650, 300)));
        // Once the window has taken it, nothing more is asked.
        assert_eq!(sizing.view_resized((650, 300), start + SETTLE), None);
        assert_eq!(sizing.tick(start + SETTLE * 3), None);
    }

    #[test]
    fn fr4_the_window_never_resizes_itself_under_a_drag() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let start = Instant::now();
        sizing.dragging(true, start);
        sizing.view_resized((700, 300), start);
        assert_eq!(sizing.guest_updated(&task(650, 300, 130)), None);
        assert_eq!(sizing.tick(start + SETTLE * 5), None);
        // The guest has SETTLE from the end of the drag.
        let end = start + SETTLE * 5;
        assert_eq!(sizing.dragging(false, end), resize(700, 300));
        assert_eq!(sizing.tick(end + SETTLE / 2), None);
        assert_eq!(sizing.tick(end + SETTLE), Some((650, 300)));
    }

    #[test]
    fn fr4_a_task_the_guest_resizes_on_its_own_resizes_its_window() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        assert_eq!(sizing.guest_updated(&task(800, 600, 130)), Some((800, 600)));
        // The window reporting that size asks nothing back.
        assert_eq!(sizing.view_resized((800, 600), Instant::now()), None);
        // A task that only moves leaves its window alone.
        let mut moved = task(800, 600, 130);
        moved.bounds.left += 100;
        moved.bounds.right += 100;
        assert_eq!(sizing.guest_updated(&moved), None);
    }

    #[test]
    fn fr4_an_app_mode_window_moved_between_scales_keeps_its_pixel_size_and_takes_the_monitors_density_once(
    ) {
        // A task at 262 dpi on a 200% monitor, dragged onto a 125% one: the case measured
        // with a 528x950 window over an 840x1516 task.
        let flo = |width, height, density_dpi| Task {
            max_width: 3840,
            max_height: 3840,
            ..task(width, height, density_dpi)
        };
        let mut sizing = WindowSizing::new(&flo(840, 1516, 262));
        let now = Instant::now();
        sizing.dpi_reported(192);
        assert_eq!(sizing.dragging(true, now), None);
        // No density during the drag; the window shows the task scaled, as the system way does.
        assert_eq!(sizing.dpi_changed(120), None);
        assert_eq!(sizing.scale(), (82, 131));
        // The desktop gives the window the size that keeps it the same to the eye, which is
        // the task's own size at that scale: nothing is asked.
        let view = to_window_size((840, 1516), sizing.scale());
        assert_eq!(view, (526, 949));
        assert_eq!(sizing.view_resized(view, now), None);
        // The drag ends: the monitor's density, then the window's own size 1:1, once.
        assert_eq!(sizing.dragging(false, now), None);
        assert_eq!(
            sizing.settle(now),
            vec![density(164).unwrap(), live_resize(526, 949).unwrap()]
        );
        assert_eq!(sizing.settle(now), vec![], "once per move");
        // The window keeps its size throughout: the last frame stays on it, scaled to fill it.
        assert_eq!(sizing.scale(), (82, 131));
        assert_eq!(sizing.guest_updated(&flo(840, 1516, 262)), None);
        assert_eq!(sizing.guest_updated(&flo(526, 949, 164)), None);
        assert_eq!(sizing.scale(), (1, 1));
        assert!(!sizing.waiting());
        assert_eq!(sizing.tick(now + SETTLE * 2), None);
        // Then reconfigured once at the size it has, which the window keeps.
        assert_eq!(sizing.reconfigure(now + SETTLE), resize(526, 949));
        assert_eq!(sizing.dpi_changed(120), None);
    }

    #[test]
    fn fr4_a_drag_200_100_200_resizes_nothing_mid_drag_and_ends_at_the_size_it_started() {
        // One drag from a 200% monitor onto a 100% one and back. Windows suggests each size
        // by its own rounding (the whole window, frame included, at the ratio of the DPIs),
        // a few pixels off the task's size at the window's scale.
        for mode in [ScalingMode::App, ScalingMode::System] {
            let mut sizing = WindowSizing::with_mode(&big(1186, 1711, 262), mode);
            let now = Instant::now();
            sizing.dpi_reported(192);
            assert_eq!(sizing.dragging(true, now), None);
            assert_eq!(sizing.dpi_changed(96), None);
            assert_eq!(sizing.view_resized((595, 857), now), None, "{mode:?}");
            assert_eq!(sizing.dpi_changed(192), None);
            assert_eq!(sizing.view_resized((1188, 1712), now), None, "{mode:?}");
            // Back where it began, at the desktop's size a pixel or two off the task's: the drop
            // gives the task the window's size live, so a frame of the window's size comes and
            // is shown. Without it every frame of 1186x1711 stayed out of sight.
            assert_eq!(
                sizing.dragging(false, now),
                live_resize(1188, 1712),
                "{mode:?}"
            );
            assert_eq!(sizing.settle(now), vec![], "{mode:?}");
            assert_eq!(sizing.scale(), (1, 1));
            // The window keeps the size it ends at when the guest takes it.
            assert_eq!(
                sizing.guest_updated(&big(1188, 1712, 262)),
                None,
                "{mode:?}"
            );
            assert_eq!(sizing.task_size().0, (1188, 1712));
        }
    }

    #[test]
    fn fr4_moves_200_100_200_take_each_density_once_at_the_windows_size_and_nothing_mid_drag() {
        // Measured: a 755x1076 window at 125% was dragged onto the 200% monitor and given
        // 1208x1704 there; the rounded size was asked of the guest mid-drag (740x1058), and the
        // window shrank to it after the user let go before growing back. Each move now asks
        // nothing until it ends, and then the density and the window's own size, once.
        let mut sizing = WindowSizing::new(&big(1186, 1711, 262));
        let now = Instant::now();
        sizing.dpi_reported(192);
        // 200% to 100%.
        sizing.dragging(true, now);
        assert_eq!(sizing.dpi_changed(96), None);
        for view in [(596, 858), (595, 857)] {
            assert_eq!(sizing.view_resized(view, now), None, "nothing mid-drag");
        }
        assert_eq!(sizing.dragging(false, now), None);
        assert_eq!(
            sizing.settle(now),
            vec![density(130).unwrap(), live_resize(595, 857).unwrap()]
        );
        assert_eq!(sizing.guest_updated(&big(595, 857, 130)), None);
        assert_eq!(sizing.scale(), (1, 1));
        // 100% back to 200%.
        sizing.dragging(true, now);
        assert_eq!(sizing.dpi_changed(192), None);
        assert_eq!(
            sizing.view_resized((1188, 1712), now),
            None,
            "nothing mid-drag"
        );
        assert_eq!(sizing.dragging(false, now), None);
        assert_eq!(
            sizing.settle(now),
            vec![density(262).unwrap(), live_resize(1188, 1712).unwrap()]
        );
        assert_eq!(sizing.guest_updated(&big(1188, 1712, 262)), None);
        assert_eq!(sizing.scale(), (1, 1));
        assert_eq!(sizing.task_size().0, (1188, 1712));
    }

    #[test]
    fn fr4_an_edge_dragged_after_a_scale_change_in_the_same_loop_is_still_asked() {
        let mut sizing = WindowSizing::with_mode(&big(1186, 1711, 262), ScalingMode::System);
        let now = Instant::now();
        sizing.dpi_reported(192);
        sizing.dragging(true, now);
        sizing.dpi_changed(96);
        // Far beyond the desktop's rounding: the user's size.
        assert_eq!(sizing.view_resized((800, 857), now), None);
        let size = to_task_size((800, 857), sizing.scale());
        assert_eq!(sizing.dragging(false, now), resize(size.0, size.1));
    }

    #[test]
    fn fr4_the_window_limit_follows_the_display_when_it_grows() {
        // A task kept at the main monitor's 262 dpi (System scaling), maximised on a 125%
        // monitor: its 2560x1380 client area needs about 4090 guest pixels across, more than
        // a display of 3840 has.
        let mut sizing = WindowSizing::with_mode(&big(1186, 1711, 262), ScalingMode::System);
        let now = Instant::now();
        sizing.dpi_reported(120);
        let view = (2560, 1380);
        let wanted = to_task_size(view, sizing.scale());
        assert!(wanted.0 > 3840 && wanted.0 <= 4096, "{wanted:?}");
        assert_eq!(sizing.view_resized(view, now), live_resize(3840, wanted.1));
        assert_eq!(
            sizing.max_client_size(),
            Some(to_window_size((3840, 3840), sizing.scale()))
        );
        // The guest gives the task what its display holds; the window shows that frame with
        // the strips beside it filled.
        let taken = big(3840, wanted.1 as i32, 262);
        assert_eq!(sizing.guest_updated(&taken), None);
        assert_eq!(sizing.limit_grown(now), None);
        // The display grew to 4096, as the next window to open asked: the limit is the
        // display's new size, and the task is asked for the whole window.
        let grown = Task {
            max_width: 4096,
            max_height: 4096,
            ..taken.clone()
        };
        assert_eq!(sizing.guest_updated(&grown), None);
        assert_eq!(
            sizing.max_client_size(),
            Some(to_window_size((4096, 4096), sizing.scale()))
        );
        assert!(sizing.max_client_size().unwrap().0 >= view.0);
        assert_eq!(sizing.limit_grown(now), live_resize(wanted.0, wanted.1));
        // Once, and reconfigured when it has taken the size.
        assert_eq!(sizing.limit_grown(now), None);
        let full = Task {
            max_width: 4096,
            max_height: 4096,
            ..big(wanted.0 as i32, wanted.1 as i32, 262)
        };
        assert_eq!(sizing.guest_updated(&full), None);
        assert_eq!(sizing.reconfigure(now + SETTLE), resize(wanted.0, wanted.1));
    }

    #[test]
    fn fr4_a_window_the_display_held_nothing_back_from_asks_nothing_when_it_grows() {
        // A window of its task's own size on the main monitor: the display growing gives it
        // nothing to ask for, so its size stays exactly as it was.
        let mut sizing = WindowSizing::new(&big(1186, 1711, 262));
        let now = Instant::now();
        sizing.dpi_reported(192);
        assert_eq!(sizing.view_resized((1186, 1711), now), None);
        let grown = Task {
            max_width: 4096,
            max_height: 4096,
            ..big(1186, 1711, 262)
        };
        assert_eq!(sizing.guest_updated(&grown), None);
        assert_eq!(sizing.limit_grown(now), None);
        assert_eq!(sizing.reconfigure(now + SETTLE), None);
    }

    #[test]
    fn fr4_a_task_that_keeps_its_density_dragged_across_scales_shows_its_next_frame() {
        // Clock keeps its density: 812x1320 at 262 dpi, opened on a 125% monitor (120 dpi) and
        // dragged by its title bar onto the 200% one (192 dpi), where the desktop gives the
        // window 816x1323. The app goes on drawing 812x1320, which the window does not show, so
        // the picture froze on the frame from the old monitor until an edge drag resized it.
        use crate::compositor::frame_follow::{Arrival, FrameFollow};
        let mut sizing = WindowSizing::with_mode(&big(812, 1320, 262), ScalingMode::System);
        let now = Instant::now();
        assert_eq!(sizing.dpi_reported(120), (Some((508, 826)), None));
        assert_eq!(sizing.view_resized((508, 826), now), None);
        // What a frame of the task's `size` covers in the window, as the presenter measures it.
        let in_window =
            |sizing: &WindowSizing, size, view| window_size_of(size, sizing.scale(), &[view]);
        let mut follow = FrameFollow::new((508, 826));
        let frame = in_window(&sizing, (812, 1320), follow.view());
        assert_eq!(follow.frame_arrived(frame), Arrival::Show);

        // The drag: nothing is asked of the guest until it ends.
        assert_eq!(sizing.dragging(true, now), None);
        assert_eq!(sizing.dpi_changed(192), None);
        assert_eq!(sizing.scale(), (1, 1));
        follow.scale_changed((816, 1323));
        assert!(!follow.view_taken((816, 1323)));
        // The scale changes under the frame on the screen: it is not a size to take.
        let frame = in_window(&sizing, (812, 1320), follow.view());
        assert_eq!(frame, (812, 1320));
        assert_eq!(follow.rescaled(frame), Arrival::Stale);
        assert_eq!(
            sizing.view_resized((816, 1323), now),
            None,
            "nothing mid-drag"
        );
        assert_eq!(follow.frame_arrived(frame), Arrival::Stale);
        assert!(follow.stretched(), "the last frame stays over the window");

        // The drop asks for the window's size, live, once.
        let mut requests: Vec<TaskRequest> = sizing.dragging(false, now).into_iter().collect();
        requests.extend(sizing.settle(now));
        assert_eq!(requests, vec![live_resize(816, 1323).unwrap()]);
        assert!(sizing.waiting());
        // Frames the app drew before it took the size are still not shown, and the window keeps
        // the size the desktop gave it.
        assert_eq!(follow.frame_arrived(frame), Arrival::Stale);
        assert_eq!(sizing.guest_updated(&big(816, 1323, 262)), None);
        assert!(!sizing.waiting());
        // The frame that answers it is shown, 1:1, in the window of the same size.
        let answer = in_window(&sizing, (816, 1323), follow.view());
        assert_eq!(follow.frame_arrived(answer), Arrival::Show);
        assert_eq!(follow.shown(), Some((816, 1323)));
        assert_eq!(follow.view(), (816, 1323));
        assert!(!follow.stretched());
        // The task is reconfigured at the size it has, once; the window waits for nothing.
        assert_eq!(sizing.reconfigure(now + SETTLE), resize(816, 1323));
        assert_eq!(sizing.reconfigure(now + SETTLE), None);
        assert_eq!(sizing.tick(now + SETTLE * 2), None);
    }

    #[test]
    fn fr4_no_move_across_scales_leaves_every_frame_of_the_task_stale_with_nothing_asked() {
        // A drag from one monitor scale to another, or there and back to the monitor it began
        // on, for both ways a task follows its monitor, in both directions, with the desktop's
        // size where the drag ends a few pixels either side of the task's. However it ends, the
        // frame the task draws once the guest has answered what the drop asked (or at once,
        // when nothing was asked) is shown, and the window keeps the size the desktop gave it.
        use crate::compositor::frame_follow::{Arrival, FrameFollow};
        let moves: [&[u32]; 10] = [
            &[120, 192],
            &[192, 120],
            &[96, 192],
            &[192, 96],
            &[96, 144],
            &[144, 120],
            &[192, 96, 192],
            &[192, 120, 192],
            &[120, 192, 120],
            &[96, 144, 96],
        ];
        let offsets = [(0, 0), (1, 0), (0, 1), (2, 3), (4, 4), (-1, -2), (-3, 2)];
        for mode in [ScalingMode::System, ScalingMode::App] {
            for path in moves {
                let from = path[0];
                for (dx, dy) in offsets {
                    let case = format!("{mode:?} {path:?} dpi, desktop off by {dx},{dy}");
                    let density_dpi = match mode {
                        ScalingMode::System => 262,
                        ScalingMode::App => density_for_dpi(from),
                    };
                    let mut sizing = WindowSizing::with_mode(&big(812, 1320, density_dpi), mode);
                    let now = Instant::now();
                    let (opened, _) = sizing.dpi_reported(from);
                    let view = opened.unwrap_or((812, 1320));
                    if let Some(TaskRequest::Resize { width, height, .. }) =
                        sizing.view_resized(view, now)
                    {
                        sizing.guest_updated(&big(width as i32, height as i32, density_dpi));
                    }
                    let in_window = |sizing: &WindowSizing, view| {
                        window_size_of(sizing.guest_size(), sizing.scale(), &[view])
                    };
                    let mut follow = FrameFollow::new(view);
                    assert_eq!(
                        follow.frame_arrived(in_window(&sizing, view)),
                        Arrival::Show,
                        "{case}"
                    );

                    assert_eq!(sizing.dragging(true, now), None, "{case}");
                    let (mut dpi, mut suggested) = (from, view);
                    for (step, &to) in path[1..].iter().enumerate() {
                        // The desktop's own rounding is put where the drag ends.
                        let (dx, dy) = if step + 2 == path.len() {
                            (dx, dy)
                        } else {
                            (0, 0)
                        };
                        assert_eq!(sizing.dpi_changed(to), None, "{case}");
                        let rescaled = rescale(suggested, dpi, to);
                        suggested = (
                            (rescaled.0 as i32 + dx).max(1) as u32,
                            (rescaled.1 as i32 + dy).max(1) as u32,
                        );
                        dpi = to;
                        follow.scale_changed(suggested);
                        follow.view_taken(suggested);
                        let old = in_window(&sizing, suggested);
                        assert_ne!(follow.rescaled(old), Arrival::Keep, "{case}");
                        assert_eq!(sizing.view_resized(suggested, now), None, "{case}");
                        assert_ne!(follow.frame_arrived(old), Arrival::Keep, "{case}");
                    }

                    let mut requests: Vec<TaskRequest> =
                        sizing.dragging(false, now).into_iter().collect();
                    requests.extend(sizing.settle(now));
                    // The guest takes what it was asked.
                    let (mut size, mut density_now) = (sizing.guest_size(), density_dpi);
                    for request in &requests {
                        match *request {
                            TaskRequest::SetDensity { density_dpi, .. } => {
                                density_now = density_dpi
                            }
                            TaskRequest::Resize { width, height, .. } => size = (width, height),
                            _ => {}
                        }
                    }
                    if !requests.is_empty() {
                        let (before, drawn) = (sizing.scale(), sizing.guest_size());
                        let task = big(size.0 as i32, size.1 as i32, density_now);
                        assert_eq!(sizing.guest_updated(&task), None, "{case}: no snap");
                        if sizing.scale() != before {
                            // The scale changes under the old frame again: not a size to take.
                            let old = window_size_of(drawn, sizing.scale(), &[suggested]);
                            assert_ne!(follow.rescaled(old), Arrival::Keep, "{case}");
                        }
                    }
                    assert!(!sizing.waiting(), "{case}: the guest has answered");
                    assert_eq!(
                        follow.frame_arrived(in_window(&sizing, suggested)),
                        Arrival::Show,
                        "{case}: the task's frame is never left stale with nothing asked"
                    );
                    assert_eq!(follow.view(), suggested, "{case}");
                }
            }
        }
    }

    #[test]
    fn fr4_an_app_mode_task_takes_no_density_during_the_drag_and_none_back_on_its_own_scale() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let now = Instant::now();
        sizing.dpi_reported(96);
        sizing.dragging(true, now);
        assert_eq!(sizing.dpi_changed(120), None);
        assert_eq!(sizing.dpi_changed(192), None);
        assert_eq!(sizing.settle(now), vec![], "never during the drag");
        assert_eq!(sizing.dpi_changed(96), None);
        assert_eq!(sizing.scale(), (1, 1));
        assert_eq!(sizing.dragging(false, now), None);
        assert_eq!(sizing.settle(now), vec![]);
    }

    #[test]
    fn fr4_a_move_outside_a_drag_takes_the_density_at_the_size_the_window_was_given() {
        // The desktop moved the window (a keyboard shortcut, a monitor's scale changed).
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let now = Instant::now();
        sizing.dpi_reported(96);
        assert_eq!(sizing.dpi_changed(192), None);
        assert_eq!(sizing.view_resized((806, 605), now), None);
        assert_eq!(
            sizing.settle(now),
            vec![density(262).unwrap(), live_resize(806, 605).unwrap()]
        );
    }

    #[test]
    fn fr4_a_window_whose_task_never_takes_the_density_is_not_left_scaled() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        let now = Instant::now();
        sizing.dpi_reported(96);
        sizing.dpi_changed(192);
        sizing.view_resized((806, 605), now);
        sizing.settle(now);
        sizing.guest_updated(&task(806, 605, 130));
        assert_eq!(sizing.scale(), (131, 65));
        assert_eq!(sizing.tick(now + SETTLE), None, "the window keeps its size");
        assert_eq!(sizing.scale(), (1, 1));
    }

    #[test]
    fn fr4_a_system_mode_window_asks_for_no_density_through_a_move() {
        let mut sizing = WindowSizing::with_mode(&task(400, 300, 130), ScalingMode::System);
        let now = Instant::now();
        sizing.dpi_reported(96);
        sizing.dragging(true, now);
        assert_eq!(sizing.dpi_changed(192), None);
        // The desktop gives the window the task's size at its new scale.
        assert_eq!(sizing.view_resized((806, 605), now), None);
        assert_eq!(sizing.dragging(false, now), None);
        assert_eq!(sizing.settle(now), vec![]);
        assert_eq!(sizing.dpi_changed(120), None);
        assert_eq!(sizing.settle(now), vec![]);
        assert_eq!(sizing.scale(), (82, 65));
    }

    #[test]
    fn fr4_the_first_scale_a_window_reports_is_where_it_opened() {
        let mut sizing = WindowSizing::new(&task(400, 300, 130));
        assert_eq!(sizing.dpi_reported(192), (Some((806, 605)), density(262)));
        // The window reports its new size; the task is asked for it.
        assert_eq!(
            sizing.view_resized((806, 605), Instant::now()),
            live_resize(806, 605)
        );
        // A later report is a move: nothing is asked while it lasts, and once it has ended
        // the task is asked for the density of the monitor it is on.
        assert_eq!(sizing.dpi_reported(96), (None, None));
        assert_eq!(sizing.settle(Instant::now()).first(), density(130).as_ref());
        let mut at_100 = WindowSizing::new(&task(400, 300, 130));
        assert_eq!(at_100.dpi_reported(96), (None, None));
        assert_eq!(at_100.task_size(), ((400, 300), Some((1920, 1080)), None));
    }

    #[test]
    fn fr4_a_window_opens_at_its_monitors_scale() {
        let mut on_200 = WindowSizing::new(&task(548, 974, 130));
        assert_eq!(on_200.opened(192), ((607, 1080), density(262)));
        let mut on_100 = WindowSizing::new(&task(548, 974, 130));
        assert_eq!(on_100.opened(96), ((548, 974), None));
        let mut on_150 = WindowSizing::new(&task(400, 300, 130));
        assert_eq!(on_150.opened(144), ((603, 452), density(196)));
        // A task whose density the agent could not read keeps its size.
        let mut unknown = WindowSizing::new(&task(400, 300, 0));
        assert_eq!(unknown.opened(192), ((400, 300), density(262)));
    }

    #[test]
    fn fr4_a_snapped_request_keeps_its_rectangle_while_a_frame_of_another_size_is_pending() {
        // The trace: the desktop snaps a 854x1539 window to the top right quarter of a
        // 2880x1704 work area, and the old frame is still the one shown.
        let rect = frame_rect(FrameRectRequest {
            requested: (1429, 0, 1462, 863),
            frame_outer: Some((854, 1539)),
            edge_drag: false,
            moves: (true, true),
        });
        assert_eq!(rect, (1429, 0, 1462, 863));
    }

    #[test]
    fn fr4_no_desktop_placement_yields_a_position_outside_the_requested_rectangle() {
        let work = (0, 0, 2880, 1704);
        let requested = (1429, 0, 1462, 863);
        for frame in [(854, 1539), (300, 200), (1462, 863), (3000, 2000)] {
            for edge_drag in [false] {
                for moves in [(false, false), (true, false), (false, true), (true, true)] {
                    let (x, y, width, height) = frame_rect(FrameRectRequest {
                        requested,
                        frame_outer: Some(frame),
                        edge_drag,
                        moves,
                    });
                    assert!(
                        x >= requested.0 && y >= requested.1,
                        "{frame:?} {edge_drag} {moves:?}"
                    );
                    assert!(x <= requested.0 + requested.2 && y <= requested.1 + requested.3);
                    assert!(x >= work.0 && y >= work.1, "above or left of the work area");
                    assert!(width > 0 && height > 0);
                }
            }
        }
    }

    #[test]
    fn fr4_a_move_loop_is_never_an_edge_drag_even_when_windows_sends_wm_sizing() {
        // The trace: the title bar is dragged to the top right snap zone, and Windows sends
        // WM_SIZING for the zone's 1462x863 inside the move loop.
        assert!(!is_edge_drag(LoopKind::Move, true));
        assert!(!is_edge_drag(LoopKind::None, true));
        let rect = frame_rect(FrameRectRequest {
            requested: (1429, 0, 1462, 863),
            frame_outer: Some((914, 1252)),
            edge_drag: is_edge_drag(LoopKind::Move, true),
            moves: (true, true),
        });
        assert_eq!(rect, (1429, 0, 1462, 863));
    }

    #[test]
    fn fr4_a_size_loop_still_keeps_the_frames_size_with_the_undragged_edges_fixed() {
        assert!(is_edge_drag(LoopKind::Size, true));
        assert!(!is_edge_drag(LoopKind::Size, false));
        let rect = frame_rect(FrameRectRequest {
            requested: (100, 50, 900, 700),
            frame_outer: Some((800, 600)),
            edge_drag: is_edge_drag(LoopKind::Size, true),
            moves: (true, true),
        });
        assert_eq!(rect, (200, 150, 800, 600));
    }

    #[test]
    fn fr4_the_loop_kind_comes_from_the_command_that_starts_it() {
        assert_eq!(LoopKind::started_by(true, false), Some(LoopKind::Size));
        assert_eq!(LoopKind::started_by(false, true), Some(LoopKind::Move));
        assert_eq!(LoopKind::started_by(false, false), None);
    }

    #[test]
    fn fr4_an_edge_drag_keeps_the_edges_the_user_does_not_drag() {
        let rect = frame_rect(FrameRectRequest {
            requested: (100, 50, 900, 700),
            frame_outer: Some((800, 600)),
            edge_drag: true,
            moves: (true, true),
        });
        // The right and bottom edges stay at 1000 and 750.
        assert_eq!(rect, (200, 150, 800, 600));
        let right = frame_rect(FrameRectRequest {
            requested: (100, 50, 900, 700),
            frame_outer: Some((800, 600)),
            edge_drag: true,
            moves: (false, false),
        });
        assert_eq!(right, (100, 50, 800, 600));
    }

    #[test]
    fn fr4_shrinking_from_the_left_edge_keeps_the_right_edge() {
        // The frame shown is still the larger one the guest drew before the drag shrank the
        // window: the window must not slide right after the mouse.
        let (x, y, width, height) = frame_rect(FrameRectRequest {
            requested: (300, 50, 700, 700),
            frame_outer: Some((800, 700)),
            edge_drag: true,
            moves: (true, false),
        });
        assert_eq!((x, y, width, height), (200, 50, 800, 700));
        assert_eq!(
            x + width,
            1000,
            "the right edge stays where the proposal has it"
        );
    }

    #[test]
    fn fr4_shrinking_from_the_top_edge_keeps_the_bottom_edge() {
        let (x, y, width, height) = frame_rect(FrameRectRequest {
            requested: (100, 250, 800, 500),
            frame_outer: Some((800, 600)),
            edge_drag: true,
            moves: (false, true),
        });
        assert_eq!((x, y, width, height), (100, 150, 800, 600));
        assert_eq!(
            y + height,
            750,
            "the bottom edge stays where the proposal has it"
        );
    }

    #[test]
    fn fr4_growing_from_the_left_or_top_edge_keeps_the_opposite_edge() {
        let rect = frame_rect(FrameRectRequest {
            requested: (100, 50, 900, 700),
            frame_outer: Some((800, 600)),
            edge_drag: true,
            moves: (true, true),
        });
        assert_eq!(rect, (200, 150, 800, 600));
    }

    #[test]
    fn fr4_dragging_the_right_or_bottom_edge_keeps_the_top_left() {
        for frame in [(800, 600), (1000, 800)] {
            let (x, y, ..) = frame_rect(FrameRectRequest {
                requested: (100, 50, 900, 700),
                frame_outer: Some(frame),
                edge_drag: true,
                moves: (false, false),
            });
            assert_eq!((x, y), (100, 50), "{frame:?}");
        }
    }

    #[test]
    fn fr4_a_repeated_left_edge_shrink_does_not_walk_the_window() {
        // Each proposal comes from the rectangle the window took for the last one: with the
        // right edge kept, the window stays put while the frame lags behind.
        let mut rect = (200, 50, 800, 700);
        for _ in 0..10 {
            let proposed = (rect.0 + 20, rect.1, rect.2 - 20, rect.3);
            rect = frame_rect(FrameRectRequest {
                requested: proposed,
                frame_outer: Some((800, 700)),
                edge_drag: true,
                moves: (true, false),
            });
        }
        assert_eq!(rect, (200, 50, 800, 700));
    }

    #[test]
    fn fr4_a_snap_proposal_is_taken_as_it_is_whatever_frame_is_shown() {
        for frame in [(300, 200), (3000, 2000)] {
            let rect = frame_rect(FrameRectRequest {
                requested: (1429, 0, 1462, 863),
                frame_outer: Some(frame),
                edge_drag: false,
                moves: (true, true),
            });
            assert_eq!(rect, (1429, 0, 1462, 863));
        }
    }

    #[test]
    fn fr4_a_frame_of_another_size_for_an_arranged_window_asks_the_guest_for_the_windows_size() {
        assert_eq!(kept_frame_action(false, true), KeptFrame::HoldAndAsk);
        assert_eq!(kept_frame_action(false, false), KeptFrame::TakeSize);
        assert_eq!(kept_frame_action(true, true), KeptFrame::Ignore);
    }

    #[test]
    fn fr4_a_late_report_of_a_size_dragged_past_does_not_snap_the_window_back() {
        // FLO, dragged from 644x949 to 677x987: the guest reports each size it is asked for,
        // the app draws 677x987, and then a report of 670x977, a size the drag passed, comes
        // after the user let go.
        let mut sizing = WindowSizing::new(&task(644, 949, 130));
        let start = Instant::now();
        sizing.dragging(true, start);
        for size in [(670, 977), (676, 986), (677, 987)] {
            assert!(sizing.view_resized(size, start).is_some());
        }
        for (width, height) in [(670, 977), (676, 986), (677, 987)] {
            assert_eq!(sizing.guest_updated(&task(width, height, 130)), None);
        }
        assert_eq!(sizing.guest_size(), (677, 987));
        // The drag ends where the guest is already: the task is reconfigured at it.
        assert_eq!(sizing.dragging(false, start), resize(677, 987));
        // The late report changes neither the window nor the task's size.
        assert_eq!(sizing.guest_updated(&task(670, 977, 130)), None);
        assert_eq!(sizing.guest_size(), (677, 987));
        assert_eq!(sizing.take_stale(), Some(((670, 977), (677, 987))));
        assert_eq!(sizing.take_stale(), None, "said once");
        // Android is asked again for the size the user let go at.
        assert_eq!(sizing.reconfigure(start), resize(677, 987));
        assert_eq!(sizing.tick(start + SETTLE * 2), None);
    }

    #[test]
    fn fr4_a_size_dragged_past_that_the_guest_reports_again_is_its_answer() {
        let mut sizing = WindowSizing::new(&task(644, 949, 130));
        let start = Instant::now();
        sizing.dragging(true, start);
        sizing.view_resized((670, 977), start);
        sizing.view_resized((677, 987), start);
        sizing.guest_updated(&task(670, 977, 130));
        sizing.guest_updated(&task(677, 987, 130));
        sizing.dragging(false, start);
        assert_eq!(sizing.guest_updated(&task(670, 977, 130)), None);
        // Asked again, the guest still says 670x977: the task is there, and the window follows.
        assert_eq!(sizing.guest_updated(&task(670, 977, 130)), Some((670, 977)));
        assert_eq!(sizing.guest_size(), (670, 977));
    }

    #[test]
    fn fr4_once_the_drag_has_settled_the_guest_may_resize_the_task_to_any_size() {
        let mut sizing = WindowSizing::new(&task(644, 949, 130));
        let start = Instant::now();
        sizing.dragging(true, start);
        sizing.view_resized((670, 977), start);
        sizing.view_resized((677, 987), start);
        sizing.guest_updated(&task(670, 977, 130));
        sizing.guest_updated(&task(677, 987, 130));
        sizing.dragging(false, start);
        assert_eq!(sizing.tick(start + SETTLE), None);
        // The app resizes its task on its own later, to a size the drag once passed.
        assert_eq!(sizing.guest_updated(&task(670, 977, 130)), Some((670, 977)));
        assert_eq!(sizing.take_stale(), None);
    }

    #[test]
    fn fr3_a_size_limit_the_app_declares_holds_during_the_drag_not_after_it() {
        // An app that cannot be drawn wider than 700 pixels: the drag asks for no more, so
        // the guest's answer is the size the window was let go at and nothing jumps.
        let mut limited = task(644, 949, 130);
        limited.max_width = 700;
        limited.max_height = 990;
        let mut sizing = WindowSizing::new(&limited);
        assert_eq!(sizing.max_client_size(), Some((700, 990)));
        let start = Instant::now();
        sizing.dragging(true, start);
        assert_eq!(
            sizing.view_resized((760, 990), start),
            live_resize(700, 990)
        );
        assert_eq!(sizing.dragging(false, start), resize(700, 990));
        let mut given = limited.clone();
        given.bounds.right = given.bounds.left + 700;
        given.bounds.bottom = given.bounds.top + 990;
        assert_eq!(sizing.guest_updated(&given), None);
        assert_eq!(sizing.take_stale(), None);
    }
}
