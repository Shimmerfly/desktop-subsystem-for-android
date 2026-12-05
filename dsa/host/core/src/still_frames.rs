//! Knows when a stream of frames has stopped, with one timer that costs nothing per frame.
//!
//! The timer is armed once, by the first frame after it last rang (or when the alarm is put in
//! place). Each frame only notes its time in memory. When the timer fires it looks at that
//! time: if a frame came within the quiet span it is armed again for what remains of the span
//! after that frame, and otherwise the frames have stopped and it rings. So a window that keeps
//! drawing costs one memory store a frame and one timer callback per quiet span, and a still
//! window rings once.
//!
//! The platform owns the timer; this type says when to arm it and what a firing means. Times
//! are milliseconds on a clock the platform chooses, the same for every call.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// What a firing of the timer means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StillFired {
    /// No frame came for the quiet span: the frames have stopped. The timer stays unarmed until
    /// the next frame arms it.
    Ring,
    /// A frame came within the span: arm the timer again for this long.
    Rearm(Duration),
    /// A frame that came while the timer was being let go of armed it already.
    Nothing,
}

/// The state shared by the frame path and the timer's callback.
#[derive(Debug)]
pub struct StillFrames {
    after_ms: u64,
    armed: AtomicBool,
    last_ms: AtomicU64,
}

impl StillFrames {
    /// Frames count as stopped once none has come for `after`.
    pub fn new(after: Duration) -> StillFrames {
        StillFrames {
            after_ms: after.as_millis() as u64,
            armed: AtomicBool::new(false),
            last_ms: AtomicU64::new(0),
        }
    }

    /// The quiet span.
    pub fn after(&self) -> Duration {
        Duration::from_millis(self.after_ms)
    }

    /// When the last frame came (or the alarm was put in place), in the platform's
    /// milliseconds; 0 before either.
    pub fn last_ms(&self) -> u64 {
        self.last_ms.load(Ordering::SeqCst)
    }

    /// The alarm is put in place at `now_ms`: it counts as a frame, so the alarm rings once
    /// the span from now passes without one. True when the timer must be armed for
    /// [`StillFrames::after`] now.
    pub fn start(&self, now_ms: u64) -> bool {
        self.frame(now_ms)
    }

    /// A frame came at `now_ms`. True only for the first frame since the timer last rang (or
    /// was never armed): the caller arms the timer for [`StillFrames::after`] then. Every other
    /// frame only notes its time.
    pub fn frame(&self, now_ms: u64) -> bool {
        // Both sides use sequentially consistent order: a frame either sees the timer unarmed
        // and arms it, or the timer's callback sees the frame's time and arms itself again.
        self.last_ms.store(now_ms, Ordering::SeqCst);
        !self.armed.load(Ordering::SeqCst) && !self.armed.swap(true, Ordering::SeqCst)
    }

    /// The timer fired at `now_ms`.
    pub fn fired(&self, now_ms: u64) -> StillFired {
        if let Some(left) = self.left(now_ms) {
            return StillFired::Rearm(left);
        }
        self.armed.store(false, Ordering::SeqCst);
        // A frame that came after the look above saw the timer armed and did not arm it.
        if let Some(left) = self.left(now_ms) {
            return if self.armed.swap(true, Ordering::SeqCst) {
                StillFired::Nothing
            } else {
                StillFired::Rearm(left)
            };
        }
        StillFired::Ring
    }

    /// What remains of the quiet span after the last frame, if any does.
    fn left(&self, now_ms: u64) -> Option<Duration> {
        let since = now_ms.saturating_sub(self.last_ms.load(Ordering::SeqCst));
        (since < self.after_ms).then(|| Duration::from_millis(self.after_ms - since))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr3_the_still_alarm_is_armed_once_when_frames_start_not_on_every_frame() {
        let still = StillFrames::new(Duration::from_secs(5));
        assert!(still.frame(1_000), "the first frame arms the timer");
        for at in (1_016..4_000).step_by(16) {
            assert!(!still.frame(at), "a frame at {at} ms armed the timer again");
        }
    }

    #[test]
    fn nfr3_the_still_alarm_rearms_for_the_remainder_while_frames_come_and_rings_once_they_stop() {
        let still = StillFrames::new(Duration::from_secs(5));
        assert!(still.frame(0));
        assert!(!still.frame(3_000));
        // Fired 5 s after it was armed: the last frame was 2 s ago, so 3 s remain.
        assert_eq!(
            still.fired(5_000),
            StillFired::Rearm(Duration::from_secs(3))
        );
        // No frame since: the frames have stopped.
        assert_eq!(still.fired(8_000), StillFired::Ring);
        // The next frame arms it again, once.
        assert!(still.frame(20_000));
        assert!(!still.frame(20_016));
    }

    #[test]
    fn nfr3_a_frame_just_before_the_alarm_fires_rearms_it_for_the_whole_span() {
        let still = StillFrames::new(Duration::from_secs(5));
        assert!(still.frame(0));
        assert!(!still.frame(5_000));
        assert_eq!(
            still.fired(5_000),
            StillFired::Rearm(Duration::from_secs(5))
        );
        assert!(!still.frame(5_010), "armed already");
    }

    #[test]
    fn nfr3_the_still_alarm_rings_once_when_no_frame_comes_after_it_is_put_in_place() {
        let still = StillFrames::new(Duration::from_secs(5));
        assert!(still.start(100));
        assert_eq!(still.fired(5_100), StillFired::Ring);
        assert_eq!(still.last_ms(), 100);
    }
}
