//! When a window manager looks at its windows' timers and at the window hosts that are late.
//!
//! A look ([`WindowSizing::tick`], the late window hosts, the windows kept through a GPU
//! reset, and the like) has work only when something changed since the last one: an event
//! came (a task changed, a window host reported, a GPU device was lost), or one of the timers
//! the windows keep came due. [`ManagerLooks`] says when the next look is, from those two
//! alone, so a window manager with nothing to wait for sleeps until an event comes.
//!
//! The looks keep the pace they always had: never closer together than [`MANAGER_TICK`].
//! The window rules were written for that pace (a move that crosses monitors reports the new
//! scale and then the new size, and a look that came between the two would ask the task for
//! a size twice), so an event never brings a look sooner than that after the last one. A
//! timer that comes due is looked at as soon as that allows.
//!
//! [`WindowSizing::tick`]: super::window_sizing::WindowSizing::tick

use std::time::Instant;

use super::window_sizing::MANAGER_TICK;

/// The earlier of `due` and `at`, into `due`: for gathering when the first of several timers
/// comes due.
pub fn earliest(due: &mut Option<Instant>, at: Option<Instant>) {
    if let Some(at) = at {
        *due = Some(due.map_or(at, |due| due.min(at)));
    }
}

/// When the last look was and whether an event came since.
#[derive(Debug, Clone, Copy)]
pub struct ManagerLooks {
    last: Instant,
    armed: bool,
}

impl ManagerLooks {
    /// A window manager that starts at `now`, with nothing to look at yet.
    pub fn new(now: Instant) -> ManagerLooks {
        ManagerLooks {
            last: now,
            armed: false,
        }
    }

    /// An event came: the next look is due once the pace allows.
    pub fn arm(&mut self) {
        self.armed = true;
    }

    /// When the next look is, given `due`, when the first of the windows' timers comes due.
    /// `None` while no event came and no timer runs: nothing is looked at until one does.
    pub fn next(&self, due: Option<Instant>) -> Option<Instant> {
        let paced = self.last + MANAGER_TICK;
        let mut next = None;
        earliest(&mut next, self.armed.then_some(paced));
        earliest(&mut next, due.map(|due| due.max(paced)));
        next
    }

    /// Whether a look is due at `now`.
    pub fn is_due(&self, now: Instant, due: Option<Instant>) -> bool {
        self.next(due).is_some_and(|next| next <= now)
    }

    /// The windows were looked at, at `now`.
    pub fn looked(&mut self, now: Instant) {
        self.last = now;
        self.armed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn nfr3_a_window_manager_with_nothing_to_wait_for_never_looks() {
        let start = Instant::now();
        let looks = ManagerLooks::new(start);
        assert_eq!(looks.next(None), None);
        assert!(!looks.is_due(start + Duration::from_secs(3600), None));
    }

    #[test]
    fn nfr3_an_event_brings_one_look_at_the_pace_the_looks_always_had() {
        let start = Instant::now();
        let mut looks = ManagerLooks::new(start);
        looks.arm();
        // An event right after the last look is looked at once the pace allows, not before.
        assert_eq!(looks.next(None), Some(start + MANAGER_TICK));
        assert!(!looks.is_due(start + MANAGER_TICK / 2, None));
        // Long after the last look, at once.
        let later = start + MANAGER_TICK * 10;
        assert!(looks.is_due(later, None));
        looks.looked(later);
        // One look per event: after it, nothing until the next.
        assert_eq!(looks.next(None), None);
    }

    #[test]
    fn nfr3_a_timer_is_looked_at_once_when_it_comes_due() {
        let start = Instant::now();
        let mut looks = ManagerLooks::new(start);
        let due = start + Duration::from_secs(2);
        assert_eq!(looks.next(Some(due)), Some(due));
        assert!(!looks.is_due(due - Duration::from_millis(1), Some(due)));
        assert!(looks.is_due(due, Some(due)));
        looks.looked(due);
        // A timer due sooner than the pace allows waits for it.
        let soon = due + MANAGER_TICK / 10;
        assert_eq!(looks.next(Some(soon)), Some(due + MANAGER_TICK));
        // The earlier of an event and a timer.
        looks.arm();
        let far = due + Duration::from_secs(30);
        assert_eq!(looks.next(Some(far)), Some(due + MANAGER_TICK));
    }

    #[test]
    fn nfr3_the_earliest_of_several_timers_is_the_one_waited_for() {
        let start = Instant::now();
        let mut due = None;
        earliest(&mut due, None);
        assert_eq!(due, None);
        earliest(&mut due, Some(start + Duration::from_secs(5)));
        earliest(&mut due, Some(start + Duration::from_secs(2)));
        earliest(&mut due, None);
        earliest(&mut due, Some(start + Duration::from_secs(9)));
        assert_eq!(due, Some(start + Duration::from_secs(2)));
    }
}
