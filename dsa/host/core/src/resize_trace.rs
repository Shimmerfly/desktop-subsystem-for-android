//! A trace of where the time goes between a task window taking a new size and the window
//! showing a frame of that size.
//!
//! Every process on the path (the app window host, the window manager, the service, and in
//! the guest the agent and the hwcomposer) writes lines of the same shape to its log:
//!
//! ```text
//! resize-trace task=7 size=800x600 stage=app.view utc=2026-10-26T06:23:03.123Z mono=1234.567 ...
//! ```
//!
//! `utc` is the wall clock, so lines from the host and the guest can be merged; the two
//! clocks are not synchronised, so a gap between a host line and a guest line includes their
//! offset. `mono` is milliseconds on the process's own monotonic clock, for gaps within one
//! process.
//!
//! The trace stays quiet in normal use. A summary line (`stage=...summary`) comes at most
//! once per task every [`SUMMARY_INTERVAL`], and says how many it left out. The per-stage
//! lines come only when detail is turned on ([`detail_requested`]), and then at most once
//! per task, stage and size in a row, so a stage repeated for every frame of one size is
//! logged once.

use std::collections::HashMap;
use std::fmt::Write;
use std::time::{Duration, Instant, SystemTime};

/// The word every trace line starts with, to find them in a log.
pub const TAG: &str = "resize-trace";

/// The environment variable that turns on the per-stage lines: any value but empty or `0`.
pub const DETAIL_ENV: &str = "DSA_RESIZE_TRACE";

/// The stage of a live request for a task's size, which the task takes without being
/// reconfigured.
pub const REQUEST_STAGE: &str = "wm.request";

/// The stage of the request (not live) that ends a change of a task's size: the end of a drag,
/// or the reconfiguring of a task for a size it was given live. It is most often the size the
/// last live request asked for, so it has a stage of its own. A live request of another size
/// starts a new change, so the request that ends it is logged even at the size the last
/// change ended at ([`ResizeTrace::stage`]): a task that did not take a size and is
/// reconfigured at the one it kept is the case to see.
pub const REQUEST_END_STAGE: &str = "wm.request_end";

/// The shortest gap between two summary lines of one task.
pub const SUMMARY_INTERVAL: Duration = Duration::from_millis(500);

/// Whether the per-stage lines are wanted: the environment variable [`DETAIL_ENV`] holds
/// `env_value`, and the `resize_trace` setting is `setting`.
pub fn detail_requested(env_value: Option<&str>, setting: bool) -> bool {
    let env = env_value.is_some_and(|value| {
        let value = value.trim();
        !value.is_empty() && value != "0"
    });
    env || setting
}

/// The wall clock as a time since the Unix epoch.
pub fn wall_now() -> Duration {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
}

/// `since_epoch` as an ISO 8601 UTC time with milliseconds: `2026-10-26T06:23:03.123Z`.
pub fn utc_stamp(since_epoch: Duration) -> String {
    let secs = since_epoch.as_secs();
    let millis = since_epoch.subsec_millis();
    let (year, month, day) = civil_from_days((secs / 86_400) as i64);
    let of_day = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        of_day / 3600,
        (of_day / 60) % 60,
        of_day % 60
    )
}

/// The calendar date `days` days after 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Decides which trace lines one process writes, and formats them.
#[derive(Debug)]
pub struct ResizeTrace {
    detailed: bool,
    origin: Instant,
    /// The size each task's stage was last logged at.
    stages: HashMap<(i32, &'static str), (u32, u32)>,
    /// When each task's last summary went out, and how many were left out since.
    summaries: HashMap<i32, (Instant, usize)>,
    /// The size each task was last given live, and when.
    live: HashMap<i32, ((u32, u32), Instant)>,
    /// Each task's drag: when its last move line went out, how many were left out since,
    /// and the last one left out.
    moves: HashMap<i32, Moves>,
}

/// The move left out of a drag's trace, to log when the drag ends.
type PendingMove = ((i32, i32), (u32, u32), Instant, Duration);

/// A task window's drag, for [`ResizeTrace::moving`].
#[derive(Debug)]
struct Moves {
    last: Instant,
    skipped: usize,
    pending: Option<PendingMove>,
}

/// The shortest gap between two move lines of one drag.
pub const MOVE_INTERVAL: Duration = Duration::from_millis(250);

impl ResizeTrace {
    /// A trace whose monotonic clock starts at `origin`. `detailed` turns on the per-stage
    /// lines.
    pub fn new(detailed: bool, origin: Instant) -> ResizeTrace {
        ResizeTrace {
            detailed,
            origin,
            stages: HashMap::new(),
            summaries: HashMap::new(),
            live: HashMap::new(),
            moves: HashMap::new(),
        }
    }

    /// Whether the per-stage lines are on.
    pub fn detailed(&self) -> bool {
        self.detailed
    }

    /// The line for `stage` of the resize of `task_id` to `size`, or `None` when detail is
    /// off or this stage was last logged at the same size. A [`REQUEST_STAGE`] of a size other
    /// than the last [`REQUEST_END_STAGE`] logged starts a new change of size, so the next
    /// [`REQUEST_END_STAGE`] is logged whatever its size.
    pub fn stage(
        &mut self,
        task_id: i32,
        stage: &'static str,
        size: (u32, u32),
        detail: &str,
        now: Instant,
        wall: Duration,
    ) -> Option<String> {
        if !self.detailed {
            return None;
        }
        if stage == REQUEST_STAGE
            && self
                .stages
                .get(&(task_id, REQUEST_END_STAGE))
                .is_some_and(|ended| *ended != size)
        {
            self.stages.remove(&(task_id, REQUEST_END_STAGE));
        }
        if self.stages.insert((task_id, stage), size) == Some(size) {
            return None;
        }
        Some(self.line(task_id, stage, size, detail, now, wall))
    }

    /// The summary line `stage` for the resize of `task_id` to `size`, or `None` when the
    /// task's last summary went out less than [`SUMMARY_INTERVAL`] ago. A line after some
    /// were left out says how many (`skipped=`).
    pub fn summary(
        &mut self,
        task_id: i32,
        stage: &'static str,
        size: (u32, u32),
        detail: &str,
        now: Instant,
        wall: Duration,
    ) -> Option<String> {
        let skipped = match self.summaries.get_mut(&task_id) {
            Some((last, skipped)) if now.saturating_duration_since(*last) < SUMMARY_INTERVAL => {
                *skipped += 1;
                return None;
            }
            Some((_, skipped)) => *skipped,
            None => 0,
        };
        self.summaries.insert(task_id, (now, 0));
        let mut detail = detail.to_string();
        if skipped > 0 {
            if !detail.is_empty() {
                detail.push(' ');
            }
            let _ = write!(detail, "skipped={skipped}");
        }
        Some(self.line(task_id, stage, size, &detail, now, wall))
    }

    /// `task_id` was given `size` live at `now`.
    pub fn live_sent(&mut self, task_id: i32, size: (u32, u32), now: Instant) {
        self.live.insert(task_id, (size, now));
    }

    /// How long ago `task_id` was given `size` live, when that was the last size it was given
    /// live: the host gives a window's new size live first and reconfigures the task at that
    /// size once the guest took it, and only the second is summarised, so this tells when the
    /// first went.
    pub fn since_live(&self, task_id: i32, size: (u32, u32), now: Instant) -> Option<Duration> {
        match self.live.get(&task_id) {
            Some((live, at)) if *live == size => Some(now.saturating_duration_since(*at)),
            _ => None,
        }
    }

    /// The task has ended: what was kept for it goes.
    pub fn forget(&mut self, task_id: i32) {
        self.stages.retain(|(task, _), _| *task != task_id);
        self.summaries.remove(&task_id);
        self.live.remove(&task_id);
        self.moves.remove(&task_id);
    }

    /// The line for `stage` of `task_id`'s window placed at `pos` with `size`, or `None` when
    /// detail is off. Placements are events, so none is left out for being repeated.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &mut self,
        task_id: i32,
        stage: &'static str,
        pos: (i32, i32),
        size: (u32, u32),
        detail: &str,
        now: Instant,
        wall: Duration,
    ) -> Option<String> {
        if !self.detailed {
            return None;
        }
        let detail = with_pos(pos, detail);
        Some(self.line(task_id, stage, size, &detail, now, wall))
    }

    /// The `win.move_loop` line for `task_id`'s window dragged to `pos` with `size`: the
    /// first of a drag, then at most one every [`MOVE_INTERVAL`]. The last one left out comes
    /// from [`ResizeTrace::move_ended`], so the log shows where the drag let go.
    pub fn moving(
        &mut self,
        task_id: i32,
        pos: (i32, i32),
        size: (u32, u32),
        now: Instant,
        wall: Duration,
    ) -> Option<String> {
        if !self.detailed {
            return None;
        }
        let skipped = match self.moves.get_mut(&task_id) {
            Some(moves) if now.saturating_duration_since(moves.last) < MOVE_INTERVAL => {
                moves.skipped += 1;
                moves.pending = Some((pos, size, now, wall));
                return None;
            }
            Some(moves) => moves.skipped,
            None => 0,
        };
        self.moves.insert(
            task_id,
            Moves {
                last: now,
                skipped: 0,
                pending: None,
            },
        );
        Some(self.move_line(task_id, pos, size, skipped, now, wall))
    }

    /// `task_id`'s drag has ended: the line of the last move left out, if one was.
    pub fn move_ended(&mut self, task_id: i32) -> Option<String> {
        let moves = self.moves.remove(&task_id)?;
        let (pos, size, now, wall) = moves.pending?;
        Some(self.move_line(task_id, pos, size, moves.skipped, now, wall))
    }

    fn move_line(
        &self,
        task_id: i32,
        pos: (i32, i32),
        size: (u32, u32),
        skipped: usize,
        now: Instant,
        wall: Duration,
    ) -> String {
        let mut detail = String::from("event=moving");
        if skipped > 0 {
            let _ = write!(detail, " skipped={skipped}");
        }
        let detail = with_pos(pos, &detail);
        self.line(task_id, "win.move_loop", size, &detail, now, wall)
    }

    fn line(
        &self,
        task_id: i32,
        stage: &str,
        (width, height): (u32, u32),
        detail: &str,
        now: Instant,
        wall: Duration,
    ) -> String {
        let mono = now.saturating_duration_since(self.origin);
        let mut line = format!(
            "{TAG} task={task_id} size={width}x{height} stage={stage} utc={} mono={}.{:03}",
            utc_stamp(wall),
            mono.as_millis(),
            mono.subsec_micros() % 1000
        );
        if !detail.is_empty() {
            line.push(' ');
            line.push_str(detail);
        }
        line
    }
}

/// `detail` after the position `pos=x,y`.
fn with_pos((x, y): (i32, i32), detail: &str) -> String {
    if detail.is_empty() {
        format!("pos={x},{y}")
    } else {
        format!("pos={x},{y} {detail}")
    }
}

/// `duration` in milliseconds with one decimal, for a trace line's detail.
pub fn millis(duration: Duration) -> String {
    format!("{:.1}", duration.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn fr4_trace_times_are_utc_with_milliseconds() {
        assert_eq!(utc_stamp(Duration::ZERO), "1970-01-01T00:00:00.000Z");
        // 2026-10-26 06:23:03.123 UTC.
        assert_eq!(
            utc_stamp(Duration::from_millis(1_792_995_783_123)),
            "2026-10-26T06:23:03.123Z"
        );
        // A leap day.
        assert_eq!(
            utc_stamp(Duration::from_secs(951_782_400)),
            "2000-02-29T00:00:00.000Z"
        );
    }

    #[test]
    fn fr4_the_reconfiguring_request_says_how_long_ago_its_size_went_live() {
        let start = Instant::now();
        let mut trace = ResizeTrace::new(false, start);
        assert_eq!(trace.since_live(3, (800, 600), start), None);
        trace.live_sent(3, (800, 600), start);
        assert_eq!(
            trace.since_live(3, (800, 600), start + ms(140)),
            Some(ms(140))
        );
        // Another size, or another task, went live at no known time.
        assert_eq!(trace.since_live(3, (810, 600), start + ms(140)), None);
        assert_eq!(trace.since_live(4, (800, 600), start + ms(140)), None);
        trace.forget(3);
        assert_eq!(trace.since_live(3, (800, 600), start + ms(150)), None);
    }

    #[test]
    fn fr4_stage_lines_are_off_unless_asked_for() {
        assert!(!detail_requested(None, false));
        assert!(!detail_requested(Some(""), false));
        assert!(!detail_requested(Some("0"), false));
        assert!(detail_requested(Some("1"), false));
        assert!(detail_requested(None, true));

        let start = Instant::now();
        let mut trace = ResizeTrace::new(false, start);
        assert_eq!(
            trace.stage(1, "app.view", (640, 480), "", start, ms(0)),
            None
        );
    }

    #[test]
    fn fr4_a_stage_is_logged_once_per_size() {
        let start = Instant::now();
        let mut trace = ResizeTrace::new(true, start);
        let line = trace
            .stage(
                7,
                "app.present",
                (800, 600),
                "took=1.0",
                start + ms(1234),
                ms(0),
            )
            .unwrap();
        assert_eq!(
            line,
            "resize-trace task=7 size=800x600 stage=app.present \
             utc=1970-01-01T00:00:00.000Z mono=1234.000 took=1.0"
        );
        // Every frame of that size presents again; only the first is logged.
        assert_eq!(
            trace.stage(7, "app.present", (800, 600), "", start + ms(1250), ms(0)),
            None
        );
        // Another stage, another task, or another size is.
        assert!(trace
            .stage(7, "app.view", (800, 600), "", start, ms(0))
            .is_some());
        assert!(trace
            .stage(8, "app.present", (800, 600), "", start, ms(0))
            .is_some());
        assert!(trace
            .stage(7, "app.present", (640, 480), "", start, ms(0))
            .is_some());
        // Back to a size it had before is a new resize.
        assert!(trace
            .stage(7, "app.present", (800, 600), "", start, ms(0))
            .is_some());
        trace.forget(7);
        assert!(trace
            .stage(7, "app.present", (800, 600), "", start, ms(0))
            .is_some());
    }

    #[test]
    fn fr4_the_request_that_ends_a_size_change_is_traced_after_a_live_request_of_another_size() {
        let start = Instant::now();
        let mut trace = ResizeTrace::new(true, start);
        let mut stage = |stage, size| trace.stage(15, stage, size, "", start, ms(0));
        assert!(stage(REQUEST_STAGE, (1270, 1009)).is_some());
        assert!(stage(REQUEST_END_STAGE, (1270, 1009)).is_some());
        // A maximise asks for another size live; Android does not take it, and the task is
        // reconfigured at the size it kept. That end is the line to see.
        assert!(stage(REQUEST_STAGE, (2880, 1704)).is_some());
        assert!(stage(REQUEST_END_STAGE, (1270, 1009)).is_some());
        // The same end again, with no live request of another size between, is not.
        assert!(stage(REQUEST_END_STAGE, (1270, 1009)).is_none());
        assert!(stage(REQUEST_STAGE, (1270, 1009)).is_some());
        assert!(stage(REQUEST_END_STAGE, (1270, 1009)).is_none());
    }

    #[test]
    fn fr4_summaries_are_rate_limited_and_count_what_they_left_out() {
        let start = Instant::now();
        let mut trace = ResizeTrace::new(false, start);
        assert!(trace
            .summary(3, "app.summary", (500, 400), "waited=80.0", start, ms(0))
            .is_some());
        assert_eq!(
            trace.summary(3, "app.summary", (510, 400), "", start + ms(100), ms(0)),
            None
        );
        assert_eq!(
            trace.summary(3, "app.summary", (520, 400), "", start + ms(200), ms(0)),
            None
        );
        // Another task has its own allowance.
        assert!(trace
            .summary(4, "app.summary", (520, 400), "", start + ms(200), ms(0))
            .is_some());
        let line = trace
            .summary(
                3,
                "app.summary",
                (530, 400),
                "waited=90.0",
                start + SUMMARY_INTERVAL,
                ms(0),
            )
            .unwrap();
        assert!(line.ends_with("waited=90.0 skipped=2"), "{line}");
        assert!(line.contains("size=530x400 stage=app.summary"), "{line}");
    }

    #[test]
    fn fr4_a_placement_line_gives_position_and_size() {
        let start = Instant::now();
        let mut trace = ResizeTrace::new(true, start);
        let line = trace
            .place(
                5,
                "wm.set_pos",
                (-8, 462),
                (1436, 850),
                "why=frame_arrived",
                start,
                ms(0),
            )
            .unwrap();
        assert!(
            line.starts_with("resize-trace task=5 size=1436x850 stage=wm.set_pos utc="),
            "{line}"
        );
        assert!(line.ends_with(" pos=-8,462 why=frame_arrived"), "{line}");
        // The same placement again is another event, and is logged again.
        let again = trace
            .place(5, "wm.set_pos", (-8, 462), (1436, 850), "", start, ms(0))
            .unwrap();
        assert!(again.ends_with(" pos=-8,462"), "{again}");
        assert!(ResizeTrace::new(false, start)
            .place(5, "wm.set_pos", (0, 0), (1, 1), "", start, ms(0))
            .is_none());
    }

    #[test]
    fn fr4_a_drag_logs_its_first_move_then_a_few_a_second_and_its_last() {
        let start = Instant::now();
        let mut trace = ResizeTrace::new(true, start);
        let first = trace.moving(2, (10, 20), (800, 600), start, ms(0)).unwrap();
        assert!(first.contains("stage=win.move_loop"), "{first}");
        assert!(first.ends_with(" pos=10,20 event=moving"), "{first}");
        assert!(trace
            .moving(2, (11, 20), (800, 600), start + ms(100), ms(0))
            .is_none());
        assert!(trace
            .moving(2, (12, 20), (800, 600), start + ms(200), ms(0))
            .is_none());
        let next = trace
            .moving(2, (13, 20), (800, 600), start + ms(260), ms(0))
            .unwrap();
        assert!(
            next.ends_with(" pos=13,20 event=moving skipped=2"),
            "{next}"
        );
        assert!(trace
            .moving(2, (1440, 0), (800, 600), start + ms(300), ms(0))
            .is_none());
        let last = trace.move_ended(2).unwrap();
        assert!(
            last.ends_with(" pos=1440,0 event=moving skipped=1"),
            "{last}"
        );
        // A drag whose last move went out has nothing left to log.
        assert_eq!(trace.move_ended(2), None);
        trace.moving(2, (0, 0), (800, 600), start + ms(310), ms(0));
        assert_eq!(trace.move_ended(2), None);
        assert!(ResizeTrace::new(false, start)
            .moving(2, (0, 0), (1, 1), start, ms(0))
            .is_none());
    }
}
