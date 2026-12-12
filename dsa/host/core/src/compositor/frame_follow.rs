//! How a task window's size follows the frames its app draws, so the window is never shown at
//! a size other than the frame in it.
//!
//! A native window lays itself out within the resize, so its content always fits it. An
//! Android app needs tens to hundreds of milliseconds to draw at a new size, and anything the
//! window showed meanwhile (the last frame stretched, cropped, or with a margin filled in) did
//! not match the window. So the window takes a size only together with a frame of that size:
//!
//! - When the user drags an edge (or anything else proposes a size), the size goes to the
//!   guest, and the window stays at the size of the frame it shows, or takes the size of a
//!   newer frame that has arrived and is waiting ([`FrameFollow::size_for`]).
//! - A frame of the window's size is shown at once. A frame of another size is kept out of
//!   sight, and the window is told to take its size; the frame is shown in the same
//!   composition commit as the new window size ([`FrameFollow::view_taken`]).
//! - Between the window choosing a kept frame's size and taking it, that frame is claimed:
//!   a newer frame waits rather than replace it, so the size taken always has its frame.
//! - A move to a monitor of another scale is the one size the window takes at once, before a
//!   frame of it ([`FrameFollow::scale_changed`]). The desktop suggests that size so the window
//!   keeps its size to the eye, and it decides which monitor the window is on from the window's
//!   rectangle. A window that kept its old pixel size there would be too large or too small on
//!   the new monitor by the ratio of the two scales, its rectangle would fall back on the
//!   monitor it came from, and the desktop would change its scale back and suggest the size
//!   scaled the other way: the window and its task would flap between two sizes for as long
//!   as the window stayed near the edge. Until the app has drawn for the new scale, the window
//!   shows its last frame over its whole client area, whatever its size in pixels and whatever
//!   scale the frame is measured at ([`FrameFollow::stretched`]): the window and the app in it
//!   keep their size to the eye, before the window takes its new rectangle and after. Frames
//!   the app still draws at the old size are neither shown nor followed.
//!
//! - A window that holds the size the desktop gives it (maximised, snapped, full screen; see
//!   [`size_is_held`](super::window_sizing::size_is_held)) takes every size proposed at once
//!   and shows every frame as it comes, in the window's middle if it is of another size
//!   ([`FrameFollow::set_held`]). The guest may keep the task smaller than the window (its
//!   display holds no more), and a window that took that size as its answer would leave the
//!   place the desktop gave it.
//!
//! The window therefore follows the mouse as fast as the app draws, and the last size of a
//! drag, which the guest is asked for when the drag ends, arrives as a frame like any other.
//! It names no window system.

use super::grown_window::{cropped_frame, in_place_frame, InPlaceFrame, ScreenRect};
use super::window_sizing::{FramePlacement, Scale};

/// What to do with a frame that arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrival {
    /// It is the window's size: show it now.
    Show,
    /// Another size: keep it out of sight and have the window take its size.
    Keep,
    /// The window is taking the size of the frame kept before it: wait until it has.
    Wait,
    /// It is of the size the window had before its monitor's scale changed, or of a size the
    /// user dragged past before the size of the frame on the screen: keep it out of sight and
    /// leave the window at the size it has.
    Stale,
}

/// How many sizes proposed for a window are remembered, to tell a late frame of a size dragged
/// past from a new one.
const PROPOSALS_KEPT: usize = 256;

/// One window's frames and size.
#[derive(Debug, Clone, Default)]
pub struct FrameFollow {
    /// The window's client size.
    view: (u32, u32),
    /// The size of the frame on the screen, once one is.
    shown: Option<(u32, u32)>,
    /// A frame that arrived at another size than the window's, not yet shown.
    kept: Option<(u32, u32)>,
    /// Whether the window has chosen the kept frame's size and not yet taken it.
    claimed: bool,
    /// The size of the frame shown when the window's monitor changed scale, until a frame of
    /// another size is shown: frames of it were drawn for the old scale.
    stale: Option<(u32, u32)>,
    /// Whether the frame on the screen was drawn before the window's monitor changed scale,
    /// until a frame drawn for the window is shown ([`FrameFollow::stretched`]).
    scale_hold: bool,
    /// Whether the window holds the size the desktop gave it ([`FrameFollow::set_held`]).
    held: bool,
    /// The sizes proposed for the window, oldest first, each once at its latest place.
    proposals: Vec<(u32, u32)>,
    /// While a window that holds its size waits for the guest's answer to a new size: the size
    /// of the frame it showed when the size changed. Frames of that size are the app's old
    /// drawing; the first frame of another size is the guest's answer
    /// ([`FrameFollow::strips_filled`]).
    waiting_from: Option<Option<(u32, u32)>>,
    /// Whether the wait in `waiting_from` was set when the window began to hold its size
    /// ([`FrameFollow::set_held`]), before the window took its new client size
    /// ([`FrameFollow::view_taken`]). The guest is asked for the new size when it is proposed,
    /// and its frame can come before the window takes that size: a maximise on a monitor whose
    /// animation holds the window's own resize back for a few hundred milliseconds.
    waiting_ahead: bool,
    /// The largest client area the guest can draw for the task, in window pixels, when known
    /// ([`FrameFollow::set_limit`]).
    limit: Option<(u32, u32)>,
    /// While a window that holds its size has asked the guest for a client size it has not
    /// taken yet ([`FrameFollow::held_size_asked`]): that size, and what has been shown since.
    asked: Option<HeldAsk>,
    /// While a window that grew or shrank waits for its frame at the new size: where it shows
    /// the frame it had, and what it fills around it ([`FrameFollow::grew`],
    /// [`FrameFollow::shrank`]).
    grown: Option<InPlaceFrame>,
}

/// A client size a window that holds its size asked the guest for before taking it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeldAsk {
    /// The size asked for.
    size: (u32, u32),
    /// The size of the frame on the screen when it was asked: frames of it are the app's old
    /// drawing.
    from: (u32, u32),
    /// Sizes asked for before this one and not taken: frames of them answer those, not this.
    superseded: Vec<(u32, u32)>,
    /// Whether a frame of another size has been shown since: the guest's answer.
    answered: bool,
}

/// How many sizes asked for before the newest one are remembered.
const SUPERSEDED_KEPT: usize = 8;

impl FrameFollow {
    /// A window whose client area is `view` pixels and that has shown nothing yet.
    pub fn new(view: (u32, u32)) -> Self {
        FrameFollow {
            view,
            ..Self::default()
        }
    }

    /// The window's client size.
    pub fn view(&self) -> (u32, u32) {
        self.view
    }

    /// The size of the frame on the screen.
    pub fn shown(&self) -> Option<(u32, u32)> {
        self.shown
    }

    /// The size of a frame kept out of sight for the window to take.
    pub fn kept(&self) -> Option<(u32, u32)> {
        self.kept
    }

    /// Whether a frame that arrives now must wait.
    pub fn claimed(&self) -> bool {
        self.claimed
    }

    /// Whether the window holds the size the desktop gave it.
    pub fn held(&self) -> bool {
        self.held
    }

    /// Whether what the frame leaves of the window is filled with the app's colour, decided
    /// by geometry: the frame where the window shows it (`placement`) does not cover the
    /// window, and it cannot, or no longer will. Only a window that holds its size has such
    /// strips; any other takes its frame's size.
    ///
    /// - A held window larger than the largest client area the guest can draw
    ///   ([`FrameFollow::set_limit`]) can never be covered, whatever frame comes (including
    ///   one of the size already shown, a window already at the limit maximised again), so
    ///   its strips are filled at once.
    /// - Within the limit, the strips beside a settled frame that does not cover the window
    ///   are filled. While the window's new size is pending (the moment of a maximise, a snap
    ///   or a restore), the app is still catching up and its last frame is shown
    ///   with nothing drawn around it.
    pub fn strips_filled(&self, placement: FramePlacement) -> bool {
        if !self.held {
            return false;
        }
        let view = self.view;
        let covers =
            placement.origin == (0, 0) && placement.size.0 >= view.0 && placement.size.1 >= view.1;
        if covers {
            return false;
        }
        let beyond_limit = self
            .limit
            .is_some_and(|limit| view.0 > limit.0 || view.1 > limit.1);
        beyond_limit || !self.pending()
    }

    /// The largest client area the guest can draw for the task at the window's scale: its
    /// display's size, or the largest task size, in window pixels. `None` while not known.
    pub fn set_limit(&mut self, limit: Option<(u32, u32)>) {
        self.limit = limit;
    }

    /// Whether a window that holds its size still waits for the guest's answer to it: the
    /// frame on the screen is the app's drawing of the size before, shown unstretched where
    /// [`frame_placement`](super::window_sizing::frame_placement) puts it until the answer
    /// comes.
    pub fn pending(&self) -> bool {
        self.held && self.waiting_from.is_some()
    }

    /// Whether the last frame is shown stretched over the whole window
    /// ([`shown_frame_placement`](super::window_sizing::shown_frame_placement)'s `pending`).
    /// Only a window moved onto a monitor of another scale does, until a frame drawn for the
    /// window is shown: the frame covers the window's client area and nothing else, so it keeps
    /// the window's size to the eye. Placed at the scale it is measured at, it would shrink or
    /// grow inside the window by the ratio of the two scales whenever the scale and the window's
    /// rectangle change at different moments (the scale before the rectangle, which the desktop
    /// applies later, and back to 1:1 when the task takes the new density at the end of the
    /// move). The window keeps its shape through such a move, so the app's does not change.
    ///
    /// A window that holds a new size (a maximise, a snap, a restore) never stretches its last
    /// frame: that would change the app's shape on the screen. It shows the frame where
    /// [`frame_placement`](super::window_sizing::frame_placement) puts it until the frame of
    /// the new size comes.
    pub fn stretched(&self) -> bool {
        self.scale_hold && !self.held
    }

    /// Whether a change of the window's client size waits, inside the call that changed it,
    /// until the desktop has composed the frame placed for it. It does for every size the
    /// window takes with a frame of it (a step of an edge drag, a maximise or a restore), so
    /// the next size is not queued before this one is on the screen. It does not while the
    /// window moves onto a monitor of another scale: the frame on the screen only follows the
    /// window's rectangle, and waiting there held the desktop's move of the window (the
    /// rectangle it suggests for the new monitor) for hundreds of milliseconds, with the window
    /// at its old size in pixels on the new monitor all that time.
    pub fn waits_for_commit(&self) -> bool {
        !(self.scale_hold && !self.held)
    }

    /// The limit [`FrameFollow::set_limit`] gave.
    pub fn limit(&self) -> Option<(u32, u32)> {
        self.limit
    }

    /// Whether a window that holds its size, about to take the client size `view`, already
    /// shows the guest's answer to it: a frame of `view` itself, the frame that ended the wait
    /// [`set_held`](Self::set_held) began before the window took any new size, or a frame of
    /// another size than the one on the screen when `view` was asked for
    /// ([`held_size_asked`](Self::held_size_asked)). Each came in the time between the size
    /// going to the guest and the window taking it.
    pub fn answered_before_view(&self, view: (u32, u32)) -> bool {
        if !self.held || view == self.view {
            return false;
        }
        self.shown == Some(view)
            || (self.waiting_ahead && self.waiting_from.is_none())
            || self
                .asked
                .as_ref()
                .is_some_and(|asked| asked.size == view && asked.answered)
    }

    /// The guest was asked for the client size `size` of a window that holds its size (a
    /// maximise, a snap, a restore while snapped), which the window takes when the desktop
    /// applies it. A frame of another size than the one on the screen now, shown before the
    /// window takes `size`, is the guest's answer to it, whatever order the frame and the
    /// window's new size come in ([`answered_before_view`](Self::answered_before_view)). Only
    /// the newest size asked counts: a frame of a size asked for before it answers that one.
    /// A window that does not hold its size asks through [`size_for`](Self::size_for)
    /// instead, and this does nothing for it.
    pub fn held_size_asked(&mut self, size: (u32, u32)) {
        if !self.held || size == self.view {
            return;
        }
        // Before any frame, the first one to come is not told apart from the app's old drawing.
        let Some(from) = self.shown else {
            return;
        };
        if self.asked.as_ref().is_some_and(|asked| asked.size == size) {
            return;
        }
        let mut superseded = Vec::new();
        if let Some(before) = self.asked.take() {
            superseded = before.superseded;
            superseded.retain(|older| *older != size && *older != before.size);
            superseded.push(before.size);
            if superseded.len() > SUPERSEDED_KEPT {
                superseded.remove(0);
            }
        }
        self.asked = Some(HeldAsk {
            size,
            from,
            superseded,
            answered: false,
        });
    }

    /// A frame of `size` is on the screen of a window that holds its size.
    fn held_frame_shown(&mut self, size: (u32, u32)) {
        if self.waiting_from.is_some_and(|from| from != Some(size)) {
            self.waiting_from = None;
            self.grown = None;
        }
        if let Some(asked) = self.asked.as_mut() {
            if asked.from != size && !asked.superseded.contains(&size) {
                asked.answered = true;
            }
        }
        self.shown = Some(size);
    }

    /// The window's client area went from `old` to `new` on the screen, after
    /// [`view_taken`](Self::view_taken) of `new`'s size, and the frame on the screen was at
    /// `shown` in the old window. A window that holds its size and has grown (a maximise, a snap
    /// that makes it larger) shows that frame at its top left, unstretched, with the rest of the
    /// window filled, until the guest answers its new size ([`in_place`](Self::in_place)).
    /// Returns how, or `None` when the window has not grown and places the frame as before.
    pub fn grew(
        &mut self,
        old: ScreenRect,
        new: ScreenRect,
        shown: FramePlacement,
    ) -> Option<InPlaceFrame> {
        if !self.pending() || new.size != self.view {
            return None;
        }
        self.grown = in_place_frame(old, new, shown);
        self.grown
    }

    /// The window's client area went from `old` to `new` on the screen, after
    /// [`view_taken`](Self::view_taken) of `new`'s size, and its last frame is `frame` task
    /// pixels shown at `scale`. A window that holds its size and has become smaller (a restore,
    /// a snap that makes it smaller) shows that frame unscaled from its top left, cropped to the
    /// window, with what it does not cover filled, until the guest answers its new size
    /// ([`in_place`](Self::in_place)). Returns how, or `None` when the window has not shrunk; an
    /// in-place frame [`grew`](Self::grew) set is then left as it is.
    pub fn shrank(
        &mut self,
        old: ScreenRect,
        new: ScreenRect,
        frame: (u32, u32),
        scale: Scale,
    ) -> Option<InPlaceFrame> {
        if !self.pending() || new.size != self.view {
            return None;
        }
        let cropped = cropped_frame(old, new, frame, scale)?;
        self.grown = Some(cropped);
        self.grown
    }

    /// How the window shows its last frame while it has grown or shrunk and waits for its frame
    /// at the new size ([`grew`](Self::grew), [`shrank`](Self::shrank)). `None` once that frame
    /// comes, or when the window has neither grown nor shrunk: the frame is then placed as
    /// [`shown_frame_placement`](super::window_sizing::shown_frame_placement) says.
    pub fn in_place(&self) -> Option<InPlaceFrame> {
        self.grown.filter(|_| self.pending())
    }

    /// The window holds the size the desktop gives it (`true`: it is maximised, snapped or
    /// full screen) or takes the size of its frames again. While it holds its size, every size
    /// proposed is taken at once and every frame is shown as it comes, whatever its size: the
    /// window shows it in its middle. Nothing is kept or claimed. When the window lets go, it
    /// keeps the size it has until a frame of the size it is proposed next arrives, as it would
    /// after any frame of its size.
    pub fn set_held(&mut self, held: bool) {
        if self.held == held {
            return;
        }
        self.held = held;
        self.kept = None;
        self.claimed = false;
        self.stale = None;
        self.scale_hold = false;
        self.proposals.clear();
        self.waiting_from = held.then_some(self.shown);
        // Only a wait from a frame on the screen: before any frame, the first one to come is
        // not told apart from the app's old drawing.
        self.waiting_ahead = held && self.shown.is_some();
        self.asked = None;
        self.grown = None;
        if !held {
            self.shown = Some(self.view);
        }
    }

    /// A frame of `size` arrived.
    pub fn frame_arrived(&mut self, size: (u32, u32)) -> Arrival {
        if self.claimed {
            return Arrival::Wait;
        }
        if self.held {
            self.held_frame_shown(size);
            self.kept = None;
            return Arrival::Show;
        }
        if size == self.view {
            self.shown = Some(size);
            self.kept = None;
            self.stale = None;
            self.scale_hold = false;
            Arrival::Show
        } else if self.stale == Some(size) {
            Arrival::Stale
        } else if self.dragged_past(size) {
            // A late frame of a size the user dragged past: the window has a newer size, whose
            // frame the app drew or is drawing. Following it would shrink or grow the window
            // back to that older size after the user let go. Only Android refusing the size
            // the user let go at moves the window there: the window manager then resizes the
            // window to the task's size, and frames of it are of the window's size.
            Arrival::Stale
        } else {
            self.kept = Some(size);
            Arrival::Keep
        }
    }

    /// Whether a frame of `size` is of a size proposed for the window before the size the
    /// window has now. A window whose size was never proposed (the guest resized it) has no
    /// order to go by, and every frame of another size is followed.
    pub fn dragged_past(&self, size: (u32, u32)) -> bool {
        let at = |wanted: (u32, u32)| self.proposals.iter().rposition(|p| *p == wanted);
        match (at(size), at(self.view)) {
            (Some(frame), Some(view)) => frame < view,
            _ => false,
        }
    }

    /// Remembers `size` as the newest size proposed for the window.
    fn remember(&mut self, size: (u32, u32)) {
        if self.proposals.last() == Some(&size) {
            return;
        }
        self.proposals.retain(|p| *p != size);
        self.proposals.push(size);
        if self.proposals.len() > PROPOSALS_KEPT {
            self.proposals.remove(0);
        }
    }

    /// Something proposes a client size for the window (a step of a drag, a maximise, a move
    /// to another monitor). Returns the size the window takes instead: a kept frame's, which
    /// is claimed until the window has taken it, or the size of the frame it shows. `None`
    /// before any frame has arrived, when the window takes what is proposed.
    ///
    /// After a change of monitor scale, and until the app has drawn for it, the size the
    /// window took for the new scale: the frame on the screen has the old scale's size, and
    /// going back to it would start the flapping [`scale_changed`](Self::scale_changed)
    /// prevents. A proposal of that old size itself (the window gives up on the new one,
    /// because the guest did not take it) is taken, and frames of it are followed again.
    pub fn size_for(&mut self, proposed: (u32, u32)) -> Option<(u32, u32)> {
        if self.held {
            return None;
        }
        if let Some(kept) = self.kept {
            self.claimed = true;
            return Some(kept);
        }
        self.remember(proposed);
        if let Some(stale) = self.stale {
            if proposed == stale {
                self.stale = None;
                return Some(proposed);
            }
            return Some(self.view);
        }
        self.shown
    }

    /// The window's monitor changed scale, and the desktop suggests a client area of
    /// `proposed` pixels for it there, which keeps it the same size to the eye. Returns the
    /// size the window takes: `proposed` itself, at once, whatever frame there is. A frame
    /// kept for the old scale is let go, and frames of the size shown until now, which the app
    /// may still be drawing, are not followed ([`Arrival::Stale`]) until a frame of another
    /// size is shown.
    pub fn scale_changed(&mut self, proposed: (u32, u32)) -> (u32, u32) {
        self.claimed = false;
        self.kept = None;
        // Sizes of the old scale say nothing about the order of the new scale's frames.
        self.proposals.clear();
        // A window that holds its size shows every frame anyway.
        self.stale = self.shown.filter(|shown| !self.held && *shown != proposed);
        // The frame on the screen keeps the window's size to the eye until one drawn for the
        // window comes.
        self.scale_hold = !self.held && self.shown.is_some();
        // A window that grew is now on a monitor of another scale: its frame goes where it
        // goes there.
        self.grown = None;
        proposed
    }

    /// The scale the window shows its task at changed, and the newest frame, which the app drew
    /// before, now covers `size` window pixels. Its size changed only because the same frame
    /// is measured at another scale, not because the app drew a new size: it is shown if it
    /// fits the window, and never resizes the window. Followed like a new frame, it would
    /// shrink or grow the window by the ratio of the two scales the moment the task changes
    /// density at the end of a move to another monitor, and the next frame, drawn for the new
    /// density at the window's size, would put it back: a snap after the user let go.
    ///
    /// Further frames of `size` are of the same old drawing and are not followed either, until
    /// a frame of another size is shown ([`Arrival::Stale`]).
    pub fn rescaled(&mut self, size: (u32, u32)) -> Arrival {
        if self.claimed {
            return Arrival::Wait;
        }
        if self.held || size == self.view {
            if self.held {
                self.held_frame_shown(size);
            } else {
                self.shown = Some(size);
            }
            self.kept = None;
            if !self.held {
                self.stale = None;
            }
            return Arrival::Show;
        }
        // A frame kept at the old scale's measure is let go: its size means another now.
        self.kept = None;
        self.stale = Some(size);
        // The same old drawing stays on the screen, over the window, as before.
        self.scale_hold = self.shown.is_some();
        Arrival::Stale
    }

    /// The window's client area is now `view`. Returns whether the kept frame is of that size
    /// and is to be shown with it. Ends any claim.
    ///
    /// A window that holds its size waits from here for the guest's answer to its new size,
    /// unless that answer is already on the screen ([`answered_before_view`]): the frame the
    /// window shows is of the new size, or it ended the wait that began when the window began
    /// to hold its size. Waiting again from that frame would take it for the app's old drawing,
    /// and every later frame of the same size with it, so the window would show its last frame
    /// at its top left until it changed size again.
    ///
    /// [`answered_before_view`]: Self::answered_before_view
    pub fn view_taken(&mut self, view: (u32, u32)) -> bool {
        if self.held && view != self.view {
            self.waiting_from = if self.answered_before_view(view) {
                None
            } else {
                Some(self.shown)
            };
            // Whether it grew is told after this, by `grew`.
            self.grown = None;
        }
        if view != self.view {
            // The size asked for is taken, or another one is: either way the ask is over.
            self.asked = None;
        }
        self.waiting_ahead = false;
        self.view = view;
        self.claimed = false;
        if self.kept == Some(view) {
            self.shown = self.kept.take();
            self.stale = None;
            self.scale_hold = false;
            true
        } else {
            false
        }
    }

    /// The window settled without taking the size it chose (the window system did not apply
    /// it): frames no longer wait for it.
    pub fn release(&mut self) {
        self.claimed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::window_sizing::{clamp_size, rescale, shown_frame_placement};

    /// Whether the strips beside the frame `follow` shows (1:1, as core places it) are filled.
    fn filled(follow: &FrameFollow) -> bool {
        let frame = follow.shown().unwrap_or(follow.view());
        let placement = shown_frame_placement(
            frame,
            follow.view(),
            (1, 1),
            follow.held(),
            follow.stretched(),
        );
        follow.strips_filled(placement)
    }

    /// A window and its app, stepped by hand: what is on the screen after each step.
    struct Screen {
        follow: FrameFollow,
        /// What the frame on the screen is, as the compositor shows it.
        on_screen: Option<(u32, u32)>,
    }

    impl Screen {
        fn new(view: (u32, u32), first: (u32, u32)) -> Screen {
            let mut screen = Screen {
                follow: FrameFollow::new(view),
                on_screen: None,
            };
            screen.frame(first);
            screen
        }

        /// The window proposes `size`, takes what it is given, and shows the kept frame with
        /// it when that is its size.
        fn propose(&mut self, size: (u32, u32)) {
            let taken = self.follow.size_for(size).unwrap_or(size);
            if self.follow.view_taken(taken) {
                self.on_screen = self.follow.shown();
            }
            self.check();
        }

        /// The app drew a frame of `size`; a kept one has the window follow it at once.
        fn frame(&mut self, size: (u32, u32)) {
            match self.follow.frame_arrived(size) {
                Arrival::Show => self.on_screen = Some(size),
                Arrival::Keep => {
                    // The window is told, and takes the size of the kept frame.
                    let kept = self.follow.kept().expect("a kept frame");
                    self.propose(kept);
                }
                Arrival::Wait => panic!("no claim is open between steps"),
                // A frame of the size before a scale change: out of sight, and the window
                // keeps the size it took.
                Arrival::Stale => {}
            }
            self.check();
        }

        fn check(&self) {
            if let Some(frame) = self.on_screen {
                assert_eq!(
                    self.follow.view(),
                    frame,
                    "the window is {:?} but shows a frame of {frame:?}",
                    self.follow.view()
                );
            }
        }
    }

    #[test]
    fn fr4_the_window_stays_at_its_frames_size_until_a_frame_of_the_new_size_arrives() {
        let mut screen = Screen::new((800, 600), (800, 600));
        // The drag proposes larger sizes; the app has drawn none of them yet.
        for width in [820, 860, 900] {
            screen.propose((width, 600));
            assert_eq!(screen.follow.view(), (800, 600));
        }
        // The app draws the size it was asked for: the window takes it with the frame.
        screen.frame((860, 600));
        assert_eq!(screen.follow.view(), (860, 600));
        assert_eq!(screen.on_screen, Some((860, 600)));
    }

    #[test]
    fn fr4_the_window_is_never_shown_at_a_size_other_than_its_frame() {
        // A drag out and back, with the app drawing every third size late.
        let mut screen = Screen::new((800, 600), (800, 600));
        let mut drawn = Vec::new();
        for step in 0..60u32 {
            let width = 800 + (step % 30) * 10 - if step >= 30 { (step - 30) * 20 } else { 0 };
            let size = (width.max(400), 600 + step % 7);
            screen.propose(size);
            drawn.push(size);
            if step % 3 == 2 {
                let late = drawn[drawn.len() / 2];
                screen.frame(late);
            }
        }
        screen.check();
    }

    #[test]
    fn fr4_the_last_size_of_a_drag_is_reached_exactly() {
        let mut screen = Screen::new((800, 600), (800, 600));
        for width in (810..=1000).step_by(10) {
            screen.propose((width, 700));
        }
        // The drag ended at 1000x700; the app draws an older size first, then that one.
        screen.frame((900, 700));
        screen.frame((1000, 700));
        assert_eq!(screen.follow.view(), (1000, 700));
        assert_eq!(screen.on_screen, Some((1000, 700)));
    }

    #[test]
    fn fr4_a_newer_frame_waits_while_the_window_takes_the_kept_one() {
        let mut follow = FrameFollow::new((800, 600));
        follow.frame_arrived((800, 600));
        assert_eq!(follow.frame_arrived((900, 600)), Arrival::Keep);
        assert_eq!(follow.size_for((950, 600)), Some((900, 600)));
        // Between choosing the size and taking it, the kept frame is not replaced.
        assert_eq!(follow.frame_arrived((950, 600)), Arrival::Wait);
        assert!(follow.view_taken((900, 600)));
        assert_eq!(follow.shown(), Some((900, 600)));
        assert_eq!(follow.frame_arrived((950, 600)), Arrival::Keep);
    }

    #[test]
    fn fr4_a_size_the_window_system_did_not_apply_lets_frames_go_again() {
        let mut follow = FrameFollow::new((800, 600));
        follow.frame_arrived((800, 600));
        follow.frame_arrived((900, 600));
        follow.size_for((900, 600));
        follow.release();
        assert_eq!(follow.frame_arrived((800, 600)), Arrival::Show);
    }

    #[test]
    fn fr4_a_maximised_window_keeps_its_size_when_the_guest_keeps_the_task_smaller() {
        // A window of 1401x1649 on a 125% monitor shows a task at the 200% main monitor's
        // density. Maximised, it is proposed 2560x1380; the guest's display holds 2880 task
        // pixels across, so the task's frame comes back 1802x1380 in window pixels.
        let mut follow = FrameFollow::new((1401, 1649));
        assert_eq!(follow.frame_arrived((1401, 1649)), Arrival::Show);
        follow.set_held(true);
        assert!(follow.held());
        // The window takes the maximised size at once, not the size of its last frame.
        assert_eq!(follow.size_for((2560, 1380)), None);
        assert!(!follow.view_taken((2560, 1380)));
        // The old frame and the capped one are shown in it; neither is kept for the window to
        // take, so the window never goes back to either size.
        assert_eq!(follow.frame_arrived((1401, 1649)), Arrival::Show);
        assert_eq!(follow.frame_arrived((1802, 1380)), Arrival::Show);
        assert_eq!(follow.kept(), None);
        assert_eq!(follow.view(), (2560, 1380));
        // Another size the desktop gives it (snapped to the other half, say) is taken as well.
        assert_eq!(follow.size_for((1280, 1380)), None);
        // A change of monitor scale leaves no frame stale while it holds its size.
        follow.scale_changed((2000, 1100));
        assert_eq!(follow.frame_arrived((1802, 1380)), Arrival::Show);

        // Restored, the window follows its frames again: it stays at its size until the app
        // draws the size it is proposed, then takes that.
        let mut follow = FrameFollow::new((2560, 1380));
        follow.set_held(true);
        follow.frame_arrived((1802, 1380));
        follow.set_held(false);
        assert_eq!(follow.size_for((1401, 1649)), Some((2560, 1380)));
        assert_eq!(follow.frame_arrived((1401, 1649)), Arrival::Keep);
        assert_eq!(follow.size_for((1401, 1649)), Some((1401, 1649)));
        assert!(follow.view_taken((1401, 1649)));
    }

    #[test]
    fn fr4_a_maximise_on_the_main_monitor_shows_the_last_frame_as_before_with_nothing_filled() {
        // Settings at 1041x1495 is maximised on the 2880x1800 main monitor (work area
        // 2880x1704). Until the app draws the new size, the last frame is shown as it was before
        // the strips beside it were ever filled: no solid colour is drawn around it.
        let mut follow = FrameFollow::new((1041, 1495));
        follow.frame_arrived((1041, 1495));
        follow.set_held(true);
        assert!(!filled(&follow));
        assert_eq!(follow.size_for((2880, 1704)), None);
        follow.view_taken((2880, 1704));
        assert!(!filled(&follow));
        // The app draws its old size once more: still the old drawing, still nothing filled.
        assert_eq!(follow.frame_arrived((1041, 1495)), Arrival::Show);
        assert!(!filled(&follow));
        // The frame of the maximised size covers the window; nothing is left to fill.
        assert_eq!(follow.frame_arrived((2880, 1704)), Arrival::Show);
        // Restored, the window follows its frames and never fills anything.
        follow.set_held(false);
        assert!(!filled(&follow));
        // A window that never holds its size never fills anything either.
        let mut follow = FrameFollow::new((800, 600));
        follow.frame_arrived((800, 600));
        follow.size_for((900, 600));
        follow.frame_arrived((900, 600));
        assert!(!filled(&follow));
    }

    #[test]
    fn fr4_a_size_limited_maximise_on_a_secondary_monitor_leaves_no_transparent_strip() {
        // A task kept at the 200% main monitor's density is maximised on a 2560x1440 monitor
        // at 125%: the window is 2560x1380, the guest's display holds 3840 task pixels across,
        // and the task comes back 3840x2205, shown 2400x1380 in the window. The strips beside
        // it would stay for as long as the window is maximised, so they are filled.
        let mut follow = FrameFollow::new((1140, 836));
        follow.frame_arrived((1140, 836));
        follow.set_held(true);
        follow.view_taken((2560, 1380));
        assert!(!filled(&follow));
        assert_eq!(follow.frame_arrived((2400, 1380)), Arrival::Show);
        assert!(filled(&follow));
        // Snapped to another size, the window waits for the answer to it again.
        follow.view_taken((1280, 1380));
        assert!(!filled(&follow));
        assert_eq!(follow.frame_arrived((2400, 1380)), Arrival::Show);
        assert!(!filled(&follow));
        assert_eq!(follow.frame_arrived((1200, 1380)), Arrival::Show);
        assert!(filled(&follow));
    }

    #[test]
    fn fr4_a_window_already_at_the_limit_maximised_again_leaves_no_transparent_strip() {
        // A task at the 200% main monitor's density on a 2560x1440 monitor at 125%: the guest
        // can draw at most 2400x1380 window pixels for it. Snapped to that limit, then
        // maximised to 2560x1380, the guest answers with the same 2400x1380 frame.
        let mut follow = FrameFollow::new((2400, 1380));
        follow.set_limit(Some((2400, 1380)));
        follow.frame_arrived((2400, 1380));
        follow.set_held(true);
        follow.view_taken((2560, 1380));
        // Beyond the limit, the strips are filled at once and stay filled.
        assert!(filled(&follow));
        assert_eq!(follow.frame_arrived((2400, 1380)), Arrival::Show);
        assert!(filled(&follow));
        // Restored, the window follows its frames again: it goes back to the limit's size with
        // the app's frame of it, and fills nothing.
        follow.set_held(false);
        assert!(!filled(&follow));
        assert_eq!(follow.size_for((2400, 1380)), Some((2560, 1380)));
        assert_eq!(follow.frame_arrived((2400, 1380)), Arrival::Keep);
        assert_eq!(follow.size_for((2400, 1380)), Some((2400, 1380)));
        assert!(follow.view_taken((2400, 1380)));
        assert!(!filled(&follow));
        // Maximised again: the same, the strips filled at once.
        follow.set_held(true);
        follow.view_taken((2560, 1380));
        assert!(filled(&follow));

        // On the main monitor the limit is above the maximised size, and a maximise the app
        // catches up with fills nothing meanwhile, as before.
        let mut follow = FrameFollow::new((1041, 1495));
        follow.set_limit(Some((2880, 2880)));
        follow.frame_arrived((1041, 1495));
        follow.set_held(true);
        follow.view_taken((2880, 1704));
        assert!(!filled(&follow));
    }

    #[test]
    fn fr4_a_maximised_window_stays_maximised_when_frames_of_its_size_or_its_restored_size_arrive()
    {
        // Settings at 1041x1495 is maximised on a 2880x1800 monitor whose work area is
        // 2880x1704: the window's client area becomes the work area at once.
        let mut follow = FrameFollow::new((1041, 1495));
        assert_eq!(follow.frame_arrived((1041, 1495)), Arrival::Show);
        follow.set_held(true);
        assert_eq!(follow.size_for((2880, 1704)), None);
        assert!(!follow.view_taken((2880, 1704)));
        assert_eq!(follow.view(), (2880, 1704));
        // Frames the app still draws at the restored size are shown in it, and none is kept
        // for the window to take: a kept frame is what would move it back to that size.
        assert_eq!(follow.frame_arrived((1041, 1495)), Arrival::Show);
        assert_eq!(follow.kept(), None);
        assert_eq!(follow.view(), (2880, 1704));
        // The frame of the maximised size fills it.
        assert_eq!(follow.frame_arrived((2880, 1704)), Arrival::Show);
        assert_eq!(follow.shown(), Some((2880, 1704)));
        assert_eq!(follow.view(), (2880, 1704));
        // Windows proposes the maximised size again (a change of frame or of the work area):
        // the window takes it as it is, and nothing claims a size for it.
        assert_eq!(follow.size_for((2880, 1704)), None);
        assert!(!follow.claimed());
        // A frame of the restored size that the guest sends on its own is shown in it too.
        assert_eq!(follow.frame_arrived((1041, 1495)), Arrival::Show);
        assert_eq!(follow.kept(), None);
        assert_eq!(follow.size_for((2880, 1704)), None);
        assert!(!follow.view_taken((2880, 1704)));
        assert_eq!(follow.view(), (2880, 1704));
    }

    #[test]
    fn fr4_a_maximise_whose_frame_comes_before_the_window_takes_its_size_shows_that_frame() {
        // The Clock app at 2048x1622 is maximised on the 2880x1800 main monitor at 200%. The
        // window begins to hold its size and the guest is asked for 2880x1704 when Windows
        // proposes it; Windows' maximise animation holds the window's own resize back for
        // about 400 ms, and the app's frame of 2880x1704 comes after 231 ms, before it.
        let mut follow = FrameFollow::new((2048, 1622));
        follow.set_limit(Some((2880, 2880)));
        assert_eq!(follow.frame_arrived((2048, 1622)), Arrival::Show);
        follow.set_held(true);
        assert!(follow.pending());
        assert_eq!(follow.size_for((2880, 1704)), None);
        assert_eq!(follow.frame_arrived((2880, 1704)), Arrival::Show);
        assert!(!follow.pending(), "the frame of the new size is the answer");
        assert!(follow.answered_before_view((2880, 1704)));
        // The window takes the size afterwards: the answer stays the answer. Before, the window
        // began to wait again from that frame, kept its last frame at its top left with the rest
        // filled, and took every later frame of 2880x1704 for the old drawing until it was
        // restored.
        assert!(!follow.view_taken((2880, 1704)));
        assert!(!follow.pending());
        let (old, new) = (
            ScreenRect {
                origin: (120, 120),
                size: (2048, 1622),
            },
            ScreenRect {
                origin: (0, 0),
                size: (2880, 1704),
            },
        );
        let shown = FramePlacement {
            scale: (1, 1),
            origin: (0, 0),
            size: (2048, 1622),
        };
        assert_eq!(follow.grew(old, new, shown), None);
        assert_eq!(follow.in_place(), None);
        assert!(!filled(&follow));
        assert_eq!(follow.frame_arrived((2880, 1704)), Arrival::Show);
        assert!(!follow.pending());

        // The answer may be another size than the window when the guest keeps the task
        // smaller: it ends the wait all the same, and the strips it leaves are filled.
        let mut follow = FrameFollow::new((2048, 1622));
        follow.set_limit(Some((2880, 2880)));
        follow.frame_arrived((2048, 1622));
        follow.set_held(true);
        assert_eq!(follow.frame_arrived((2600, 1704)), Arrival::Show);
        assert!(follow.answered_before_view((2880, 1704)));
        follow.view_taken((2880, 1704));
        assert!(!follow.pending());
        assert!(filled(&follow));

        // A window already held (snapped) and then maximised began no wait ahead: a frame of the
        // new size that comes first is still the answer.
        let mut follow = FrameFollow::new((1440, 1704));
        follow.frame_arrived((1440, 1704));
        follow.set_held(true);
        follow.view_taken((1440, 1704));
        assert_eq!(follow.frame_arrived((2880, 1704)), Arrival::Show);
        assert!(follow.answered_before_view((2880, 1704)));
        follow.view_taken((2880, 1704));
        assert!(!follow.pending());
    }

    /// Where a window that holds its size shows its last frame after it took `new` from `old`,
    /// as the window does it at WM_SIZE: `view_taken`, then `grew`.
    fn take_held_size(follow: &mut FrameFollow, old: (u32, u32), new: (u32, u32)) {
        follow.view_taken(new);
        let shown = follow.shown().unwrap_or(old);
        let placed = shown_frame_placement(shown, old, (1, 1), true, false);
        follow.grew(
            ScreenRect {
                origin: (0, 0),
                size: old,
            },
            ScreenRect {
                origin: (0, 0),
                size: new,
            },
            placed,
        );
    }

    #[test]
    fn fr4_a_snapped_window_whose_answer_of_another_size_comes_before_it_takes_its_size_shows_it() {
        // A task at the 200% main monitor's density on a 2560x1440 monitor at 125%: the guest
        // draws at most 2400x1380 window pixels for it. Snapped to the left half (1280x1380),
        // the window holds its size and has its frame of that size. Maximised from there, it is
        // proposed 2560x1380 and the guest is asked for it while the window still is 1280x1380:
        // set_held began no wait, the window held its size already. The guest keeps the task at
        // 2400x1380 and that frame comes before WM_SIZE (anything slow ahead of view_taken there
        // gives it the time, as a title bar once drawn there did). The window must not wait again
        // from that frame: every later frame of 2400x1380 would be taken for the app's old
        // drawing, and the window would show a shrunk copy of it at its top left, the rest
        // filled, until it changed size again.
        let mut follow = FrameFollow::new((1000, 800));
        follow.set_limit(Some((2400, 1380)));
        follow.frame_arrived((1000, 800));
        follow.set_held(true);
        take_held_size(&mut follow, (1000, 800), (1280, 1380));
        assert_eq!(follow.frame_arrived((1280, 1380)), Arrival::Show);
        assert!(!follow.pending());

        follow.held_size_asked((2560, 1380));
        assert_eq!(follow.frame_arrived((2400, 1380)), Arrival::Show);
        assert!(follow.answered_before_view((2560, 1380)));
        take_held_size(&mut follow, (1280, 1380), (2560, 1380));
        assert!(!follow.pending(), "the frame that came first is the answer");
        assert_eq!(follow.in_place(), None);
        assert_eq!(follow.frame_arrived((2400, 1380)), Arrival::Show);
        assert!(!follow.pending());
        // The answer leaves strips the guest can never cover: they are filled.
        assert!(filled(&follow));
    }

    #[test]
    fn fr4_a_held_window_waits_for_the_answer_to_the_size_it_takes_not_to_an_older_one() {
        // A frame of the size already on the screen is the app's old drawing, not the answer.
        let mut follow = FrameFollow::new((1280, 1380));
        follow.frame_arrived((1280, 1380));
        follow.set_held(true);
        take_held_size(&mut follow, (1280, 1380), (1280, 1380));
        follow.frame_arrived((1280, 1380));
        follow.held_size_asked((2560, 1380));
        assert_eq!(follow.frame_arrived((1280, 1380)), Arrival::Show);
        assert!(!follow.answered_before_view((2560, 1380)));
        take_held_size(&mut follow, (1280, 1380), (2560, 1380));
        assert!(
            follow.pending(),
            "the last frame waits in place as in 1.1.0"
        );
        assert!(follow.in_place().is_some());
        assert_eq!(follow.frame_arrived((2560, 1380)), Arrival::Show);
        assert!(!follow.pending());

        // A frame that answered a size proposed before the one the window takes is not the
        // answer to it: the window waits for its own.
        let mut follow = FrameFollow::new((1280, 1380));
        follow.frame_arrived((1280, 1380));
        follow.set_held(true);
        take_held_size(&mut follow, (1280, 1380), (1280, 1380));
        follow.frame_arrived((1280, 1380));
        follow.held_size_asked((1920, 1380));
        follow.held_size_asked((2560, 1380));
        follow.frame_arrived((1920, 1380));
        assert!(!follow.answered_before_view((2560, 1380)));
        take_held_size(&mut follow, (1280, 1380), (2560, 1380));
        assert!(follow.pending());

        // A window that takes the size it was asked for ends that ask: a later frame of another
        // size answers nothing it takes next.
        let mut follow = FrameFollow::new((1280, 1380));
        follow.frame_arrived((1280, 1380));
        follow.set_held(true);
        take_held_size(&mut follow, (1280, 1380), (1280, 1380));
        follow.frame_arrived((1280, 1380));
        follow.held_size_asked((2560, 1380));
        take_held_size(&mut follow, (1280, 1380), (2560, 1380));
        assert_eq!(follow.frame_arrived((2560, 1380)), Arrival::Show);
        assert!(!follow.answered_before_view((1280, 1380)));

        // A window that does not hold its size asks nothing this way: its drag goes through
        // size_for.
        let mut follow = FrameFollow::new((800, 600));
        follow.frame_arrived((800, 600));
        follow.held_size_asked((900, 600));
        follow.frame_arrived((900, 600));
        assert!(!follow.answered_before_view((900, 600)));
    }

    #[test]
    fn fr4_a_maximise_whose_frame_comes_after_the_window_takes_its_size_still_waits_for_it() {
        // As in 1.1.0: the window takes its size first, then shows its last frame in place
        // until the frame of the new size comes. Frames of the old size do not end the wait.
        let mut follow = FrameFollow::new((2048, 1622));
        follow.set_limit(Some((2880, 2880)));
        follow.frame_arrived((2048, 1622));
        follow.set_held(true);
        assert!(!follow.answered_before_view((2880, 1704)));
        follow.view_taken((2880, 1704));
        assert!(follow.pending());
        assert_eq!(follow.frame_arrived((2048, 1622)), Arrival::Show);
        assert!(follow.pending());
        assert_eq!(follow.frame_arrived((2880, 1704)), Arrival::Show);
        assert!(!follow.pending());
        // Restored by the keyboard while still held (snapped to the left half): a frame of the
        // old, maximised size does not end the wait for the new one.
        assert!(!follow.answered_before_view((1440, 1704)));
        follow.view_taken((1440, 1704));
        assert!(follow.pending());
        assert_eq!(follow.frame_arrived((2880, 1704)), Arrival::Show);
        assert!(follow.pending());
        assert_eq!(follow.frame_arrived((1440, 1704)), Arrival::Show);
        assert!(!follow.pending());
    }

    #[test]
    fn fr4_a_dragged_window_takes_the_size_the_guest_keeps_the_task_at() {
        // A drag past what the guest's display holds: the window is never held, so it keeps the
        // size of the largest frame the guest draws rather than show it with a margin.
        let mut screen = Screen::new((1800, 1200), (1800, 1200));
        screen.propose((2400, 1200));
        assert_eq!(screen.follow.view(), (1800, 1200));
        // The guest gives the task the most its display holds.
        screen.frame((2000, 1200));
        assert_eq!(screen.follow.view(), (2000, 1200));
        assert_eq!(screen.on_screen, Some((2000, 1200)));
    }

    #[test]
    fn fr4_before_any_frame_the_window_takes_what_is_proposed() {
        let mut follow = FrameFollow::new((800, 600));
        assert_eq!(follow.size_for((900, 700)), None);
        assert!(!follow.view_taken((900, 700)));
        assert_eq!(follow.frame_arrived((900, 700)), Arrival::Show);
    }

    /// The monitor that holds a point of the desktop, by its scale: a 125% monitor (120 dpi)
    /// left of the 200% primary one (192 dpi), which starts at x = 0.
    fn dpi_at(x: i64) -> u32 {
        if x < 0 {
            120
        } else {
            192
        }
    }

    /// The most the guest draws: its display, which is larger than either monitor.
    const GUEST_MAX: (u32, u32) = (2880, 2880);

    /// A task window the user moves by the middle of its title bar, and the desktop, which
    /// gives the window the scale of the monitor that holds the middle of its rectangle.
    struct Desktop {
        follow: FrameFollow,
        /// The window's left edge.
        left: i64,
        /// The scale the window has now.
        dpi: u32,
        /// Every size the guest was asked for, in order.
        asked: Vec<(u32, u32)>,
        /// How many times the window's scale changed.
        scale_changes: usize,
    }

    impl Desktop {
        fn new(view: (u32, u32), cursor: i64) -> Desktop {
            let mut follow = FrameFollow::new(view);
            assert_eq!(follow.frame_arrived(view), Arrival::Show);
            let mut desktop = Desktop {
                follow,
                left: 0,
                dpi: dpi_at(cursor),
                asked: Vec::new(),
                scale_changes: 0,
            };
            desktop.drag_to(cursor);
            desktop
        }

        fn middle(&self) -> i64 {
            self.left + i64::from(self.follow.view().0) / 2
        }

        /// The user moves the window so the cursor, in the middle of its title bar, is at
        /// `cursor`.
        fn drag_to(&mut self, cursor: i64) {
            self.left = cursor - i64::from(self.follow.view().0) / 2;
            self.settle(cursor);
        }

        /// The desktop gives the window the scale of the monitor it is on, and does so again
        /// whenever the size the window takes puts it on the other one. It suggests the size
        /// that keeps the window the same size to the eye, around the cursor; the window keeps
        /// that within what the guest draws, and the guest is asked for it, as for every size
        /// the window is proposed.
        fn settle(&mut self, cursor: i64) {
            for _ in 0..10 {
                let dpi = dpi_at(self.middle());
                if dpi == self.dpi {
                    return;
                }
                let suggested =
                    clamp_size(rescale(self.follow.view(), self.dpi, dpi), Some(GUEST_MAX));
                self.dpi = dpi;
                self.scale_changes += 1;
                self.asked.push(suggested);
                let taken = self.follow.scale_changed(suggested);
                self.left = cursor - i64::from(suggested.0) / 2;
                self.follow.view_taken(taken);
            }
        }

        /// The app draws a frame of `size`. The window takes the size of a frame it keeps,
        /// with its left edge where it is, and the desktop looks at where that leaves it.
        fn frame(&mut self, size: (u32, u32), cursor: i64) -> Arrival {
            let arrival = self.follow.frame_arrived(size);
            if arrival == Arrival::Keep {
                let kept = self.follow.size_for(size).expect("a kept frame");
                assert!(self.follow.view_taken(kept));
                self.settle(cursor);
            }
            arrival
        }
    }

    #[test]
    fn fr4_a_window_moved_onto_a_monitor_of_another_scale_settles_at_one_size() {
        // Chromium's window, 2637x1691 on the 200% monitor, is moved by its title bar onto the
        // 125% one. A window that kept its old pixel size there, waiting for a frame of the
        // suggested 1648x1057, was too wide for its middle to stay on the 125% monitor: it went
        // back to 200%, was suggested 1.6 times its size (2880x2706 within what the guest
        // draws), was put on the 125% monitor again, and so on. The guest was asked for
        // 1648x1057 and 2880x2706 in turn, and every frame it drew of either moved the window
        // again, up to the 2880x2880 the guest draws at most.
        let mut desktop = Desktop::new((2637, 1691), 200);
        for cursor in (-1000..=100).rev().step_by(100) {
            desktop.drag_to(cursor);
        }
        assert_eq!(desktop.scale_changes, 1, "the scale went back and forth");
        assert_eq!(desktop.asked, vec![(1648, 1057)]);
        assert_eq!(desktop.follow.view(), (1648, 1057));
        // The app still draws at the old size for a moment: that frame does not move the
        // window back. Then it draws the new size, which the window has already.
        assert_eq!(desktop.frame((2637, 1691), -1000), Arrival::Stale);
        assert_eq!(desktop.follow.view(), (1648, 1057));
        assert_eq!(desktop.frame((1648, 1057), -1000), Arrival::Show);
        assert_eq!(desktop.follow.shown(), Some((1648, 1057)));
        assert_eq!(desktop.scale_changes, 1);
        assert_eq!(desktop.asked, vec![(1648, 1057)]);
    }

    #[test]
    fn fr4_a_change_of_scale_is_taken_at_once_and_holds_until_its_frame_comes() {
        let mut follow = FrameFollow::new((2637, 1691));
        follow.frame_arrived((2637, 1691));
        assert_eq!(follow.scale_changed((1648, 1057)), (1648, 1057));
        assert!(!follow.view_taken((1648, 1057)), "no frame of it yet");
        // A move that proposes the window's size again keeps it, rather than the size of the
        // frame on the screen, which was drawn for the old scale.
        assert_eq!(follow.size_for((1648, 1057)), Some((1648, 1057)));
        assert_eq!(follow.frame_arrived((2637, 1691)), Arrival::Stale);
        // A frame the app draws at another size is followed as any other.
        assert_eq!(follow.frame_arrived((1700, 1057)), Arrival::Keep);
        assert_eq!(follow.size_for((1648, 1057)), Some((1700, 1057)));
        assert!(follow.view_taken((1700, 1057)));
        // The old scale's frames count as any other size again once it is shown.
        assert_eq!(follow.frame_arrived((2637, 1691)), Arrival::Keep);
    }

    #[test]
    fn fr4_a_frame_measured_at_a_new_scale_never_resizes_the_window_200_100_200() {
        // An app-way window of 1186x1711 on a 200% monitor is dragged onto a 100% one and,
        // in a later drag, back. Each time the desktop gives it its new size at once, and the
        // task's last frame, drawn at the old density, is measured at the window's new scale
        // until the task takes the new density. Measured: that frame (740x1058 at 1:1) was
        // followed when the scale went back to 1:1 at the end of the move, and the window shrank
        // to it after the user let go, then grew back with the next frame.
        let mut screen = Screen::new((1186, 1711), (1186, 1711));
        let mut sizes = vec![screen.follow.view()];
        for (suggested, old_frame_now, new_frame) in [
            // 200% to 100%: the old frame shows scaled to 593x856, then at 1:1 as 1186x1711.
            ((595, 857), [(593, 856), (1186, 1711)], (595, 857)),
            // 100% back to 200%: the old frame shows scaled, then at 1:1 as itself.
            ((1188, 1712), [(1190, 1714), (595, 857)], (1188, 1712)),
        ] {
            let taken = screen.follow.scale_changed(suggested);
            screen.follow.view_taken(taken);
            sizes.push(screen.follow.view());
            // The scale changes under the frame on the screen, twice: to the move's interim
            // scale, and back to 1:1 once the task has the new density.
            for measured in old_frame_now {
                assert_ne!(screen.follow.rescaled(measured), Arrival::Keep);
                sizes.push(screen.follow.view());
                // The app still sends frames of that drawing: not followed either.
                assert_eq!(screen.follow.frame_arrived(measured), Arrival::Stale);
                sizes.push(screen.follow.view());
            }
            // The task's first frame at the new density is of the window's size.
            screen.frame(new_frame);
            assert_eq!(screen.on_screen, Some(new_frame));
            sizes.push(screen.follow.view());
        }
        sizes.dedup();
        assert_eq!(
            sizes,
            vec![(1186, 1711), (595, 857), (1188, 1712)],
            "the window took only the sizes the desktop gave it"
        );
    }

    #[test]
    fn fr4_a_frame_that_fits_the_window_at_its_new_scale_is_shown() {
        let mut follow = FrameFollow::new((800, 600));
        follow.frame_arrived((800, 600));
        follow.scale_changed((1600, 1200));
        follow.view_taken((1600, 1200));
        assert_eq!(follow.rescaled((1600, 1200)), Arrival::Show);
        assert_eq!(follow.shown(), Some((1600, 1200)));
    }

    #[test]
    fn fr4_a_window_that_goes_back_to_its_old_size_follows_its_frames_again() {
        // The guest did not take the size of the new scale, and the window takes the size the
        // task kept: frames of that size are the task's frames again.
        let mut follow = FrameFollow::new((2637, 1691));
        follow.frame_arrived((2637, 1691));
        follow.scale_changed((1648, 1057));
        follow.view_taken((1648, 1057));
        assert_eq!(follow.size_for((2637, 1691)), Some((2637, 1691)));
        follow.view_taken((2637, 1691));
        assert_eq!(follow.frame_arrived((2637, 1691)), Arrival::Show);
    }

    #[test]
    fn fr4_a_late_frame_of_a_size_dragged_past_does_not_snap_the_window_back() {
        // FLO, dragged to 677x987: the app draws 670x977, 676x986 and 677x987, and then, after
        // the user let go, more frames of 670x977, a size the drag passed.
        let mut screen = Screen::new((644, 949), (644, 949));
        for size in [(670, 977), (675, 985), (676, 986)] {
            screen.propose(size);
        }
        screen.frame((670, 977));
        assert_eq!(screen.follow.view(), (670, 977));
        screen.propose((677, 987));
        screen.frame((676, 986));
        screen.propose((677, 987));
        screen.frame((677, 987));
        assert_eq!(screen.follow.view(), (677, 987));
        for _ in 0..4 {
            assert_eq!(screen.follow.frame_arrived((670, 977)), Arrival::Stale);
        }
        assert_eq!(screen.follow.view(), (677, 987));
        assert_eq!(screen.follow.kept(), None);
        assert_eq!(screen.on_screen, Some((677, 987)));
        // A frame of the window's size goes on being shown.
        assert_eq!(screen.follow.frame_arrived((677, 987)), Arrival::Show);
    }

    #[test]
    fn fr4_frames_of_a_size_dragged_past_move_the_window_only_once_android_refused_the_size() {
        let mut follow = FrameFollow::new((644, 949));
        follow.frame_arrived((644, 949));
        follow.size_for((670, 977));
        follow.size_for((677, 987));
        assert_eq!(follow.frame_arrived((677, 987)), Arrival::Keep);
        follow.size_for((677, 987));
        assert!(follow.view_taken((677, 987)));
        // However many late frames come, the window keeps the size the user let go at.
        for _ in 0..200 {
            assert_eq!(follow.frame_arrived((670, 977)), Arrival::Stale);
        }
        assert_eq!(follow.view(), (677, 987));
        // Android kept the task at 670x977 although asked again: the window manager resizes
        // the window to it, and its frames are shown.
        assert!(!follow.view_taken((670, 977)));
        assert_eq!(follow.frame_arrived((670, 977)), Arrival::Show);
    }

    #[test]
    fn fr4_a_frame_of_a_size_proposed_after_the_windows_is_followed() {
        // A drag that goes on: the app is behind, and its frames of newer sizes are followed.
        let mut follow = FrameFollow::new((644, 949));
        follow.frame_arrived((644, 949));
        follow.size_for((660, 960));
        follow.size_for((670, 977));
        assert_eq!(follow.frame_arrived((660, 960)), Arrival::Keep);
        follow.size_for((670, 977));
        assert!(follow.view_taken((660, 960)));
        assert_eq!(follow.frame_arrived((670, 977)), Arrival::Keep);
        follow.size_for((670, 977));
        assert!(follow.view_taken((670, 977)));
        // A size the drag comes back to is newer again.
        follow.size_for((660, 960));
        assert_eq!(follow.frame_arrived((660, 960)), Arrival::Keep);
    }

    #[test]
    fn fr4_a_move_onto_a_monitor_of_another_scale_keeps_the_app_its_size_to_the_eye() {
        // FLO (task 147) dragged from the 192 dpi monitor onto a 120 dpi one: the window, of
        // 735x1211 client pixels with a frame of that size, is suggested 458x756 there. The
        // scale reached the frame before the desktop applied the new rectangle (329 ms later),
        // and the frame was shown at 459x757 in the window still 735x1211 pixels wide: the app
        // shrank inside its window, and grew again when the task took the new density.
        use crate::compositor::window_sizing::{to_window_size, Scale};
        const OLD_DPI: u32 = 192;
        const NEW_DPI: u32 = 120;
        let interim: Scale = (5, 8);
        let old_frame = (735, 1211);
        let suggested = (458, 756);
        let eye = |px: (u32, u32), dpi: u32| {
            (
                f64::from(px.0) * 96.0 / f64::from(dpi),
                f64::from(px.1) * 96.0 / f64::from(dpi),
            )
        };
        let mut follow = FrameFollow::new(old_frame);
        assert_eq!(follow.frame_arrived(old_frame), Arrival::Show);
        let mut views = vec![follow.view()];
        let mut seen = Vec::new();
        // Where the frame on the screen is, given the scale it is measured at: it must cover
        // the window's client area exactly, so the app is the window's size to the eye.
        let mut check = |follow: &FrameFollow, frame: (u32, u32), scale: Scale, dpi: u32| {
            let placed =
                shown_frame_placement(frame, follow.view(), scale, false, follow.stretched());
            assert_eq!(placed.origin, (0, 0), "the frame moved inside the window");
            assert_eq!(
                placed.size,
                follow.view(),
                "the frame is shown at another size than the window"
            );
            seen.push(eye(placed.size, dpi));
        };
        check(&follow, old_frame, (1, 1), OLD_DPI);

        // WM_DPICHANGED: the window takes the desktop's suggestion, once.
        assert_eq!(follow.scale_changed(suggested), suggested);
        // The scale may reach the frame before the window has its new rectangle.
        let measured = to_window_size(old_frame, interim);
        assert_eq!(measured, (459, 757));
        assert_eq!(follow.rescaled(measured), Arrival::Stale);
        // The window still has its old rectangle, of the old monitor's size to the eye.
        check(&follow, old_frame, interim, OLD_DPI);
        assert!(!follow.waits_for_commit(), "the move is not held");
        // The desktop applies the rectangle.
        assert!(!follow.view_taken(suggested));
        views.push(follow.view());
        check(&follow, old_frame, interim, NEW_DPI);
        // The app goes on drawing at the old density while the user drags.
        for _ in 0..3 {
            assert_eq!(follow.frame_arrived(measured), Arrival::Stale);
            check(&follow, old_frame, interim, NEW_DPI);
        }
        // The move ends: the task takes the new density, and the old frame is measured 1:1.
        assert_eq!(follow.rescaled(old_frame), Arrival::Stale);
        check(&follow, old_frame, (1, 1), NEW_DPI);
        // The frame drawn for the new density replaces it, at the same size.
        assert_eq!(follow.frame_arrived(suggested), Arrival::Show);
        assert!(!follow.stretched());
        assert!(follow.waits_for_commit());
        check(&follow, suggested, (1, 1), NEW_DPI);
        views.push(follow.view());
        views.dedup();
        assert_eq!(
            views,
            vec![old_frame, suggested],
            "the window took the desktop's suggestion once and nothing after"
        );
        // To the eye nothing changed: within a pixel at 96 dpi of what it was on the old monitor.
        let first = seen[0];
        for size in &seen {
            assert!(
                (size.0 - first.0).abs() <= 1.5 && (size.1 - first.1).abs() <= 1.5,
                "the app changed size to the eye: {size:?} after {first:?}"
            );
        }
    }
}
