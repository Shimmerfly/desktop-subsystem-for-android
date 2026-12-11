//! Paging an idle app's memory back to zram soon after something woke it.
//!
//! The idle reclaim ([`crate::reclaim`]) moves cold anonymous memory to zram for the whole
//! guest, but only when the guest goes idle or grows. Between those, a background process that
//! wakes (Google Play services checking in, a broadcast, even `dumpsys` asking it for its
//! state) reads its swapped-out pages back, and they stay resident until the next global
//! reclaim. Google Play services went from 30 to 73 MiB resident on each wake that way.
//!
//! So the daemon watches the app processes that no window shows, and when one has used the CPU
//! and then gone quiet for a few seconds, it asks the kernel to page that process's anonymous
//! memory out (`process_madvise` with `MADV_PAGEOUT`). The kernel moves only the pages nothing
//! else maps, to zram, where they take about a third of their size; what the process touches
//! again comes back on demand.
//!
//! Which processes: an app's (its app ID at least 10000), never one whose package has a task
//! window open, never the foreground app or one the user can see (`oom_score_adj` below
//! [`VISIBLE_APP_ADJ`]), and otherwise one at perceptible importance or lower
//! (`oom_score_adj` [`PERCEPTIBLE_APP_ADJ`] and up). Google Play services' processes, which
//! other apps and the system bind and so often sit just above perceptible without anything to
//! show, are taken from [`VISIBLE_APP_ADJ`] up. The system's resident services (the extension
//! services, the media provider and the network stack, [`is_resident_service`]) are taken at
//! any importance: the system keeps them bound or persistent, and they show nothing. Each
//! process is paged out at most every [`PageoutPolicy::min_interval`] (a resident service every
//! [`PageoutPolicy::resident_min_interval`]), only after it has grown by
//! [`PageoutPolicy::min_growth_kb`] since the last time, and one process at most per look, so
//! the daemon never competes with the apps for the CPU. A process that reads back all a
//! pageout took at its next wake waits twice as long for the next, up to
//! [`PageoutPolicy::max_interval`]: those are the pages it touches on every wake.
//!
//! Never a process that is exiting (state `X` or `Z`, or no address space left): paging out
//! the memory of a process the kernel is tearing down raced with its exit, and the kernel then
//! reported a bad rss-counter and later panicked in binder. Never one that used the CPU within
//! [`QUIET_AFTER_WAKE`] either, checked again right before the pageout, so a process that
//! woke (or began to exit) after the look is left alone.
//!
//! When: the daemon looks only when something that matters has happened, and sleeps without a
//! limit otherwise. It looks at every app process when Android has booted, when an app's
//! process starts, exits, freezes or thaws (its cgroup appears, goes, or its `cgroup.events`
//! changes, [`crate::app_cgroups`]), and at the moment a decision it is waiting for falls due
//! ([`Pageout::next_look`]): a process that woke has been quiet for [`QUIET_AFTER_WAKE`], or its
//! wait between two pageouts is over. A process that stays unfrozen and runs where it is (a
//! binder call or an alarm wakes it) does none of those: the kernel tells of it through the CPU
//! stall trigger on its group ([`crate::app_cgroups::RUN_TRIGGER`]), and the daemon then reads
//! that one process ([`Pageout::ran`]). Either way it compares each process's CPU time with the
//! last read, so a process that ran in between counts as woken, and its quiet period starts
//! there. Once every process that woke has been decided, nothing is due and the daemon reads
//! nothing until the next event: in Doze it does not wake at all on its own.
//!
//! The decision runs and is tested on any platform; [`system`] reads `/proc` and asks the
//! kernel on Linux and Android.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;
use std::time::Duration;

/// How often the daemon looks at the app processes when the kernel cannot tell it of their
/// cgroups (no cgroup v2, or inotify refused), as it did before it had those events.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);

/// The least time between two looks that page out: one process at most per look and per this,
/// so the daemon never competes with the apps for the CPU when several fall due together.
pub const PAGEOUT_GAP: Duration = Duration::from_secs(2);

/// The activity manager's `oom_score_adj` for a process the user can see (a visible activity,
/// or something a visible app is bound to). Below it is the foreground app and the system.
pub const VISIBLE_APP_ADJ: i32 = 100;

/// The activity manager's `oom_score_adj` for a process the user can perceive without seeing
/// it (music, a foreground service's notification). From it up are the services, the previous
/// app and the cached processes.
pub const PERCEPTIBLE_APP_ADJ: i32 = 200;

/// The first app ID; below it are the system's own users.
pub const FIRST_APPLICATION_UID: u32 = 10_000;

/// Android gives each user's apps a range of this many UIDs: a UID's app ID is its remainder.
pub const PER_USER_RANGE: u32 = 100_000;

/// How long a process must have used no CPU, after it woke, before it is paged out. A process
/// that has just run may be in the middle of something (a binder call, an exit, the runtime's
/// collector) whose pages it is about to touch again; paging them out then only brings them
/// back at once, and paging out a process that is exiting raced with the kernel tearing its
/// memory down. A process quiet for six seconds has gone back to sleep.
pub const QUIET_AFTER_WAKE: Duration = Duration::from_secs(6);

/// What the daemon reads of one process at a look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSample {
    pub pid: i32,
    /// The process name, as `/proc/<pid>/cmdline` gives it.
    pub name: String,
    pub uid: u32,
    pub oom_score_adj: i32,
    /// The CPU time it has used, user and system, in clock ticks.
    pub cpu_ticks: u64,
    /// Its anonymous memory resident in RAM, in KiB (`RssAnon`).
    pub rss_anon_kb: u64,
    /// It is exiting: dead or a zombie (state `X` or `Z` in `/proc/<pid>/stat`), or its address
    /// space is already gone (no `VmSize` in `/proc/<pid>/status`).
    pub exiting: bool,
}

/// A process to page out now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub pid: i32,
    pub name: String,
    pub oom_score_adj: i32,
    pub google_play: bool,
    /// How much its resident anonymous memory grew since it was last paged out (or since the
    /// daemon first saw it), in KiB.
    pub grown_kb: u64,
    /// The CPU time it had used at the look, in clock ticks: any more right before the
    /// pageout means it woke since, and it is left alone.
    pub cpu_ticks: u64,
}

/// Whether a process of this name belongs to Google Play services: Google's apps
/// (`com.google.android.*`), the Play Store (`com.android.vending`), and the shared processes
/// the services framework runs (`com.google.process.*`).
pub fn is_google_play(name: &str) -> bool {
    let base = name.split(':').next().unwrap_or("");
    base.starts_with("com.google.android.")
        || base == "com.android.vending"
        || base.starts_with("com.google.process.")
}

/// The network stack's user (`AID_NETWORK_STACK`): its process is a resident service
/// ([`is_resident_service`]) that runs under this system user rather than an app's.
pub const NETWORK_STACK_UID: u32 = 1073;

/// The process names, before any `:`, of the system's resident services: the extension services
/// (notification assistant, text classifier, autofill suggestions), the media provider (the
/// shared storage's file system and database) and the network stack. The system keeps them
/// running for good, bound or persistent, so they sit at an importance (`oom_score_adj` 100,
/// -700 and -800 on the owner's PC) that no other process is paged out at. They have no window
/// and nothing to draw, and between the system's calls they sleep like Google Play services.
const RESIDENT_SERVICES: &[&str] = &[
    "android.ext.services",
    "com.google.android.ext.services",
    "com.android.providers.media.module",
    "com.google.android.providers.media.module",
    "com.android.networkstack.process",
];

/// Whether a process of this name is one of the system's resident services, paged out after
/// it wakes whatever its importance.
pub fn is_resident_service(name: &str) -> bool {
    let base = name.split(':').next().unwrap_or("");
    RESIDENT_SERVICES.contains(&base)
}

/// Whether a process of this name runs the code of one of `packages` (those with a task
/// window open): Android names an app's processes after its package, its other processes
/// `<package>:<name>` or `<package>.<name>`.
pub fn has_window(name: &str, packages: &BTreeSet<String>) -> bool {
    let base = name.split(':').next().unwrap_or("");
    packages.iter().any(|package| {
        base == package
            || base
                .strip_prefix(package.as_str())
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

/// Whether the process may be paged out at all, whatever its recent activity.
pub fn eligible(sample: &ProcessSample, windows: &BTreeSet<String>) -> bool {
    if sample.exiting {
        return false;
    }
    if is_resident_service(&sample.name) {
        return !has_window(&sample.name, windows);
    }
    if sample.uid % PER_USER_RANGE < FIRST_APPLICATION_UID {
        return false;
    }
    if sample.oom_score_adj < VISIBLE_APP_ADJ || has_window(&sample.name, windows) {
        return false;
    }
    sample.oom_score_adj >= PERCEPTIBLE_APP_ADJ || is_google_play(&sample.name)
}

/// The decision's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageoutPolicy {
    /// How long a process must use no CPU after a wake before it is paged out.
    pub quiet: Duration,
    /// The least time between two pageouts of one process.
    pub min_interval: Duration,
    /// The same for a resident service ([`is_resident_service`]). The system calls on them for
    /// the apps in use (a file opened in shared storage, a text selection, a network change), so
    /// what one pageout takes may be wanted again soon; five minutes keeps a busy one from being
    /// paged out and read back every half minute.
    pub resident_min_interval: Duration,
    /// How much its resident anonymous memory must have grown since the last pageout, in KiB:
    /// below it the wake brought too little back to be worth a pageout.
    pub min_growth_kb: u64,
    /// The most processes paged out at one look.
    pub per_look: usize,
    /// The longest a process's wait between two pageouts grows to. A process that reads back
    /// all a pageout took (nine tenths or more of it) at its next wake touches those pages on
    /// every wake: paging them out again only makes it read them from zram once more. So its
    /// wait doubles each time, from `min_interval` (or `resident_min_interval`) up to this, and
    /// goes back to the start after a pageout of which less comes back. On the owner's PC
    /// (1.0.1-dev.39) Google Play services was paged out from 9 to 6 MiB after six of its wakes
    /// in ten minutes, and read the same 3 MiB back each time.
    pub max_interval: Duration,
}

impl Default for PageoutPolicy {
    fn default() -> Self {
        PageoutPolicy {
            quiet: QUIET_AFTER_WAKE,
            min_interval: Duration::from_secs(30),
            resident_min_interval: Duration::from_secs(5 * 60),
            min_growth_kb: 2 * 1024,
            per_look: 1,
            max_interval: Duration::from_secs(16 * 60),
        }
    }
}

#[derive(Debug, Clone)]
struct Tracked {
    name: String,
    cpu_ticks: u64,
    /// When it last used the CPU (or was first seen).
    last_active: Duration,
    /// It has woken since it was last paged out, or since it was first seen.
    woke: bool,
    /// Its resident anonymous memory just after the last pageout, in KiB.
    rss_after_kb: u64,
    last_pageout: Option<Duration>,
    /// Its resident anonymous memory when the last pageout was chosen, in KiB.
    rss_before_kb: u64,
    /// What the last pageout took, in KiB ([`Pageout::paged`]); 0 until it is known.
    took_kb: u64,
    /// Nearly all the last pageout took has come back, and its wait has doubled for it.
    came_back: bool,
    /// At the last look it could be paged out once quiet and past its wait: a decision on it
    /// falls due without any event ([`Pageout::next_look`]).
    candidate: bool,
    /// Its wait between two pageouts now, once it has grown past the policy's
    /// ([`PageoutPolicy::max_interval`]).
    interval: Option<Duration>,
}

/// Decides, at each look, which quiet process to page out.
#[derive(Debug, Clone)]
pub struct Pageout {
    policy: PageoutPolicy,
    tracked: BTreeMap<i32, Tracked>,
    /// The resident services are left alone: the policy refused a pageout of one.
    residents_stopped: bool,
}

impl Pageout {
    pub fn new(policy: PageoutPolicy) -> Pageout {
        Pageout {
            policy,
            tracked: BTreeMap::new(),
            residents_stopped: false,
        }
    }

    /// Leaves the resident services ([`is_resident_service`]) alone from now on: the kernel or
    /// the policy refused to page one out. They run under other users and SELinux domains than
    /// the apps, so a refusal for them says nothing about the apps, which go on being paged out.
    pub fn stop_resident_services(&mut self) {
        self.residents_stopped = true;
    }

    /// Takes in a look at `now` (any monotonic clock) at the processes in `samples`, with
    /// `windows` the packages that have a task window open, and says which to page out now,
    /// most grown first. Each one returned counts as paged out; [`Pageout::paged`] then says
    /// how much it kept.
    pub fn look(
        &mut self,
        now: Duration,
        samples: &[ProcessSample],
        windows: &BTreeSet<String>,
    ) -> Vec<Target> {
        // A process that is gone, or a pid used again by another process, starts over.
        self.tracked.retain(|pid, tracked| {
            samples
                .iter()
                .any(|s| s.pid == *pid && s.name == tracked.name)
        });
        let mut due = Vec::new();
        for sample in samples {
            if let Some(target) = self.observe(now, sample, windows) {
                due.push(target);
            }
        }
        due.sort_by(|a, b| b.grown_kb.cmp(&a.grown_kb).then(a.pid.cmp(&b.pid)));
        due.truncate(self.policy.per_look);
        for target in &due {
            if let Some(tracked) = self.tracked.get_mut(&target.pid) {
                if tracked.took_kb > 0 && !tracked.came_back {
                    // Less of the last pageout came back than it took: it lasted, and the wait
                    // starts over.
                    tracked.interval = None;
                }
                tracked.woke = false;
                tracked.candidate = false;
                tracked.last_pageout = Some(now);
                tracked.rss_before_kb = tracked.rss_after_kb.saturating_add(target.grown_kb);
                tracked.took_kb = 0;
                tracked.came_back = false;
            }
        }
        due
    }

    /// Takes in a read at `now` of only the processes in `samples`, which the kernel said have
    /// run where they were (their group's CPU stall trigger fired), with `windows` as at a
    /// look. Each is taken in as a look takes it in: a CPU time that moved since the last read
    /// is a wake, and its quiet period starts now. The other processes are left as they are,
    /// and none is paged out here: a decision that falls due is taken at the look
    /// [`Pageout::next_look`] asks for.
    pub fn ran(&mut self, now: Duration, samples: &[ProcessSample], windows: &BTreeSet<String>) {
        for sample in samples {
            // A pid used again by another process starts over, as at a look.
            if self
                .tracked
                .get(&sample.pid)
                .is_some_and(|tracked| tracked.name != sample.name)
            {
                self.tracked.remove(&sample.pid);
            }
            self.observe(now, sample, windows);
        }
    }

    /// Takes in one process as read at `now`, and says whether it is due for a pageout.
    fn observe(
        &mut self,
        now: Duration,
        sample: &ProcessSample,
        windows: &BTreeSet<String>,
    ) -> Option<Target> {
        let tracked = self.tracked.entry(sample.pid).or_insert_with(|| Tracked {
            name: sample.name.clone(),
            cpu_ticks: sample.cpu_ticks,
            last_active: now,
            // Whatever it did before the daemon looked counts as one wake.
            woke: true,
            rss_after_kb: 0,
            last_pageout: None,
            rss_before_kb: 0,
            took_kb: 0,
            came_back: false,
            candidate: false,
            interval: None,
        });
        tracked.candidate = false;
        if sample.cpu_ticks != tracked.cpu_ticks {
            tracked.cpu_ticks = sample.cpu_ticks;
            tracked.last_active = now;
            tracked.woke = true;
        }
        let resident = is_resident_service(&sample.name);
        let base_interval = if resident {
            self.policy.resident_min_interval
        } else {
            self.policy.min_interval
        };
        let grown_kb = sample.rss_anon_kb.saturating_sub(tracked.rss_after_kb);
        if !tracked.came_back
            && tracked.took_kb > 0
            && grown_kb.saturating_mul(10) >= tracked.took_kb.saturating_mul(9)
        {
            // It read back (nearly) all the last pageout took: the next one waits longer.
            tracked.came_back = true;
            tracked.interval = Some(
                tracked
                    .interval
                    .unwrap_or(base_interval)
                    .saturating_mul(2)
                    .min(self.policy.max_interval)
                    .max(base_interval),
            );
        }
        if !tracked.woke || !eligible(sample, windows) {
            return None;
        }
        if resident && self.residents_stopped {
            return None;
        }
        tracked.candidate = true;
        if now.saturating_sub(tracked.last_active) < self.policy.quiet {
            return None;
        }
        let min_interval = tracked.interval.unwrap_or(base_interval);
        if tracked
            .last_pageout
            .is_some_and(|at| now.saturating_sub(at) < min_interval)
        {
            return None;
        }
        if grown_kb < self.policy.min_growth_kb {
            // The wake brought little back: nothing to do until the next one.
            tracked.woke = false;
            tracked.candidate = false;
            return None;
        }
        Some(Target {
            pid: sample.pid,
            name: sample.name.clone(),
            oom_score_adj: sample.oom_score_adj,
            google_play: is_google_play(&sample.name),
            grown_kb,
            cpu_ticks: sample.cpu_ticks,
        })
    }

    /// The process `pid` was paged out and keeps `rss_anon_kb` resident: the next pageout waits
    /// until it has grown past that again, and longer if it reads all of it back
    /// ([`PageoutPolicy::max_interval`]).
    pub fn paged(&mut self, pid: i32, rss_anon_kb: u64) {
        if let Some(tracked) = self.tracked.get_mut(&pid) {
            tracked.took_kb = tracked.rss_before_kb.saturating_sub(rss_anon_kb);
            tracked.rss_after_kb = rss_anon_kb;
        }
    }

    /// How long after `now` (the last look's clock) the next look should be, for a decision that
    /// falls due without any event: a process that woke and could be paged out becomes quiet
    /// for long enough, or its wait between two pageouts ends. At least [`PAGEOUT_GAP`] after a
    /// look that paged out, so one that was due but left for the next look waits its turn.
    /// `None` when nothing is due: every process that woke has been decided, or can only be
    /// paged out after something else changes (it becomes less important, its window closes),
    /// which comes with an event of its own.
    pub fn next_look(&self, now: Duration) -> Option<Duration> {
        let due = self
            .tracked
            .values()
            .filter(|t| t.woke && t.candidate)
            .map(|t| {
                let base = if is_resident_service(&t.name) {
                    self.policy.resident_min_interval
                } else {
                    self.policy.min_interval
                };
                let quiet_at = t.last_active.saturating_add(self.policy.quiet);
                let free_at = t.last_pageout.map_or(Duration::ZERO, |at| {
                    at.saturating_add(t.interval.unwrap_or(base))
                });
                quiet_at.max(free_at).saturating_sub(now)
            })
            .min()?;
        let paged_now = self.tracked.values().any(|t| t.last_pageout == Some(now));
        Some(if paged_now { due.max(PAGEOUT_GAP) } else { due })
    }

    /// Whether the pageouts of the look at `now` end their batch: no other process falls due
    /// within [`PAGEOUT_GAP`], the pace at which one that was due but left for the next look is
    /// taken. The batch is reported to the host once, when it ends.
    pub fn batch_over(&self, now: Duration) -> bool {
        self.next_look(now).is_none_or(|wait| wait > PAGEOUT_GAP)
    }

    /// How long `pid` now waits between two pageouts, for the log: longer than the policy's
    /// while it keeps reading back all a pageout takes. `None` for a process not tracked.
    pub fn interval(&self, pid: i32) -> Option<Duration> {
        let tracked = self.tracked.get(&pid)?;
        Some(
            tracked
                .interval
                .unwrap_or(if is_resident_service(&tracked.name) {
                    self.policy.resident_min_interval
                } else {
                    self.policy.min_interval
                }),
        )
    }
}

/// What woke the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wake {
    /// An app's process started, exited, froze or thawed, or the kernel's events are missing
    /// and the wait's time is up: every app process is looked at ([`Pageout::look`]).
    Any,
    /// The wait's time is up with the kernel's events working: nothing happened, but a pageout
    /// fell due. Every app process is looked at, as for [`Wake::Any`].
    Due,
    /// Only these processes ran where they were: the CPU stall trigger on each one's group fired
    /// and nothing else happened. Only they are read ([`Pageout::ran`]).
    Ran(Vec<i32>),
}

/// Where the daemon's wakes come from: the kernel's cgroup events and CPU stall triggers, or a
/// test's fake.
pub trait Wakes {
    /// Waits for an event, at most `timeout` (`None`: no limit). `None` when the source is
    /// gone and the watch ends.
    fn wait(&mut self, timeout: Option<Duration>) -> Option<Wake>;
}

/// Looks once at every process, then again at each wake of `wakes`, each time waiting as long
/// as `look` says (its [`Pageout::next_look`]). `look` reads what the wake names (every process,
/// or only the ones that ran) and pages out what is due; it breaks to end the watch (the kernel
/// refused pageouts altogether).
pub fn watch(
    wakes: &mut impl Wakes,
    mut look: impl FnMut(&Wake) -> ControlFlow<(), Option<Duration>>,
) {
    let mut next = match look(&Wake::Any) {
        ControlFlow::Continue(next) => next,
        ControlFlow::Break(()) => return,
    };
    while let Some(wake) = wakes.wait(next) {
        next = match look(&wake) {
            ControlFlow::Continue(next) => next,
            ControlFlow::Break(()) => return,
        };
    }
}

/// How `target` is right before its pageout, read again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recheck {
    pub oom_score_adj: i32,
    pub cpu_ticks: u64,
    pub exiting: bool,
}

/// Why `target`, chosen at the last look, is not to be paged out after all as it is `now`:
/// it began to exit, it used the CPU since the look (it woke again), or it became more
/// important. `None` when the pageout may go ahead.
pub fn skip_reason(target: &Target, now: &Recheck) -> Option<String> {
    if now.exiting {
        return Some(format!("{} (pid {}) is exiting", target.name, target.pid));
    }
    if now.cpu_ticks != target.cpu_ticks {
        return Some(format!(
            "{} (pid {}) used the CPU since the look",
            target.name, target.pid
        ));
    }
    let adj = now.oom_score_adj;
    if is_resident_service(&target.name) {
        // Taken at any importance: it is the system's, with nothing on screen.
        return None;
    }
    if adj < VISIBLE_APP_ADJ || (!target.google_play && adj < PERCEPTIBLE_APP_ADJ) {
        return Some(format!(
            "{} became more important (oom_score_adj {adj})",
            target.name
        ));
    }
    None
}

/// The process state in `/proc/<pid>/stat` (`R`, `S`, `Z`, `X`, ...), the field after the name.
pub fn state(stat: &str) -> Option<char> {
    stat[stat.rfind(')')? + 1..]
        .split_whitespace()
        .next()?
        .chars()
        .next()
}

/// Whether a process whose `/proc/<pid>/stat` and `/proc/<pid>/status` read so is exiting: dead
/// or a zombie, or with no address space left.
pub fn is_exiting(stat: &str, status: &Status) -> bool {
    matches!(state(stat), Some('X' | 'Z' | 'x')) || !status.has_mm
}

/// The user and system CPU time in `/proc/<pid>/stat`, in clock ticks. The name in brackets
/// may hold spaces and brackets of its own, so the fields are counted from the last `)`.
pub fn cpu_ticks(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After the name: state (field 3), ..., utime (field 14) and stime (field 15).
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime + stime)
}

/// What `/proc/<pid>/status` says of a process, in KiB.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Status {
    /// The real UID.
    pub uid: u32,
    pub rss_anon_kb: u64,
    /// What it has in swap, at its size before compression.
    pub swap_kb: u64,
    /// It still has an address space (a `VmSize` line): an exiting process loses it before it
    /// is gone.
    pub has_mm: bool,
}

impl Status {
    /// How much of the process's memory a pageout between `self` and `after` took out of RAM,
    /// in KiB: what went to swap, or what is resident less, whichever says more. What the
    /// process took for itself meanwhile hides the second and not the first.
    pub fn paged_out_kb(&self, after: &Status) -> u64 {
        self.rss_anon_kb
            .saturating_sub(after.rss_anon_kb)
            .max(after.swap_kb.saturating_sub(self.swap_kb))
    }

    /// Reads the `Uid`, `RssAnon` and `VmSwap` lines; a line it cannot read stays 0.
    pub fn parse(text: &str) -> Status {
        let mut status = Status::default();
        for line in text.lines() {
            let Some((name, rest)) = line.split_once(':') else {
                continue;
            };
            let value = rest.split_whitespace().next().unwrap_or("");
            match name {
                "Uid" => status.uid = value.parse().unwrap_or(0),
                "RssAnon" => status.rss_anon_kb = value.parse().unwrap_or(0),
                "VmSwap" => status.swap_kb = value.parse().unwrap_or(0),
                "VmSize" => status.has_mm = true,
                _ => {}
            }
        }
        status
    }
}

/// The address ranges of `/proc/<pid>/maps` worth paging out, as (start, length): private
/// mappings no file backs (the heaps, the runtime's own, named `[anon:...]`), which go to zram.
/// Mappings with no access at all (guard pages), the stack, file mappings and shared memory
/// are left: there is nothing in them to page out, or paging them out is not this process's
/// alone to decide.
pub fn anonymous_ranges(maps: &str) -> Vec<(usize, usize)> {
    maps.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let range = fields.next()?;
            let perms = fields.next()?;
            let _offset = fields.next()?;
            let _device = fields.next()?;
            let inode = fields.next()?;
            let path = fields.collect::<Vec<_>>().join(" ");
            if perms.len() < 4 || !perms.ends_with('p') || perms.starts_with("---") {
                return None;
            }
            if inode != "0" {
                return None;
            }
            if !(path.is_empty() || path == "[heap]" || path.starts_with("[anon:")) {
                return None;
            }
            let (start, end) = range.split_once('-')?;
            let start = usize::from_str_radix(start, 16).ok()?;
            let end = usize::from_str_radix(end, 16).ok()?;
            (end > start).then_some((start, end - start))
        })
        .collect()
}

/// How the daemon reads the processes and asks the kernel to page one out, on Linux and
/// Android. The daemon holds `CAP_SYS_NICE` (which `process_madvise` asks of a caller acting on
/// another process) and `CAP_SYS_PTRACE` (which reading another app's address space asks), and
/// the policy lets it read an app's `/proc` entries.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use super::{anonymous_ranges, cpu_ticks, is_exiting, skip_reason, ProcessSample, Recheck};
    use super::{Status, Target};
    use super::{FIRST_APPLICATION_UID, NETWORK_STACK_UID, PER_USER_RANGE};

    /// The system call numbers, the same on every architecture since Linux 5.1.
    const SYS_PIDFD_OPEN: libc::c_long = 434;
    const SYS_PROCESS_MADVISE: libc::c_long = 440;
    const MADV_PAGEOUT: libc::c_int = 21;
    /// The most ranges one `process_madvise` takes (`UIO_MAXIOV`).
    const MOST_RANGES: usize = 1024;

    /// The app processes now, and the network stack's. A process is an app's when the folder its
    /// `/proc` entry is owned by an app's UID, which the daemon reads without opening anything;
    /// only those, and the ones owned by the network stack's user, are read.
    pub fn samples() -> std::io::Result<Vec<ProcessSample>> {
        let mut samples = Vec::new();
        for entry in std::fs::read_dir("/proc")?.flatten() {
            let file_name = entry.file_name();
            let Some(pid) = file_name.to_str().and_then(|n| n.parse::<i32>().ok()) else {
                continue;
            };
            samples.extend(read_process(pid, &entry.path()));
        }
        Ok(samples)
    }

    /// The processes of `pids` that are still there, read as [`samples`] reads each: what the
    /// daemon reads when only they ran.
    pub fn samples_of(pids: &[i32]) -> Vec<ProcessSample> {
        pids.iter()
            .filter_map(|pid| read_process(*pid, Path::new(&format!("/proc/{pid}"))))
            .collect()
    }

    /// One process, from its `/proc` folder `dir`, when it is an app's or the network stack's.
    fn read_process(pid: i32, dir: &Path) -> Option<ProcessSample> {
        let metadata = std::fs::metadata(dir).ok()?;
        if metadata.uid() % PER_USER_RANGE < FIRST_APPLICATION_UID
            && metadata.uid() != NETWORK_STACK_UID
        {
            return None;
        }
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        let (Some(cmdline), Some(adj), Some(stat), Some(status)) = (
            read("cmdline"),
            read("oom_score_adj"),
            read("stat"),
            read("status"),
        ) else {
            return None;
        };
        let name = cmdline.split('\0').next().unwrap_or("").to_string();
        let (Ok(oom_score_adj), Some(cpu)) = (adj.trim().parse::<i32>(), cpu_ticks(&stat)) else {
            return None;
        };
        if name.is_empty() {
            return None;
        }
        let status = Status::parse(&status);
        Some(ProcessSample {
            pid,
            name,
            uid: status.uid,
            oom_score_adj,
            cpu_ticks: cpu,
            rss_anon_kb: status.rss_anon_kb,
            exiting: is_exiting(&stat, &status),
        })
    }

    /// The kernel's wakes for the pageouts: the apps' cgroups appearing, going, freezing and
    /// thawing, and the CPU stall trigger on each app process group firing when that process
    /// runs where it is ([`crate::app_cgroups`]), all in one `poll`. Without them (no cgroup v2,
    /// inotify refused, or a group that could not be watched or armed) it falls back to a look
    /// every [`super::SAMPLE_INTERVAL`] at most, so no wake is missed, and says so once.
    pub struct KernelWakes {
        cgroups: Option<crate::app_cgroups::system::AppCgroups>,
        /// A process's start, exit, thaw or run may go unheard: looks are capped at
        /// [`super::SAMPLE_INTERVAL`].
        degraded: bool,
        /// Lines for the log since the last call.
        notes: Vec<String>,
    }

    impl KernelWakes {
        /// Opens the watch on the calling thread, which arms the CPU stall triggers: the thread
        /// must hold `CAP_DAC_OVERRIDE` in its permitted set (see
        /// [`crate::app_cgroups::system::KernelArm`]).
        pub fn open() -> KernelWakes {
            match crate::app_cgroups::system::AppCgroups::open(true) {
                Ok(mut cgroups) => {
                    let failures = cgroups.take_failures();
                    let degraded = !failures.is_empty();
                    let notes = failures
                        .into_iter()
                        .map(|why| {
                            format!(
                                "{why}: an app is looked at every {} s for wakes, not only \
                                 when one starts, exits, thaws or runs",
                                super::SAMPLE_INTERVAL.as_secs()
                            )
                        })
                        .collect();
                    KernelWakes {
                        cgroups: Some(cgroups),
                        degraded,
                        notes,
                    }
                }
                Err(error) => KernelWakes {
                    cgroups: None,
                    degraded: true,
                    notes: vec![format!(
                        "cannot watch the apps' cgroups ({error}): apps are looked at every {} \
                         s for wakes, as without the kernel's events",
                        super::SAMPLE_INTERVAL.as_secs()
                    )],
                },
            }
        }

        /// What to log since the last call.
        pub fn take_notes(&mut self) -> Vec<String> {
            std::mem::take(&mut self.notes)
        }
    }

    impl super::Wakes for KernelWakes {
        fn wait(&mut self, timeout: Option<Duration>) -> Option<super::Wake> {
            let timeout = if self.degraded {
                Some(timeout.map_or(super::SAMPLE_INTERVAL, |t| t.min(super::SAMPLE_INTERVAL)))
            } else {
                timeout
            };
            let Some(cgroups) = &mut self.cgroups else {
                if let Some(t) = timeout {
                    std::thread::sleep(t);
                }
                return Some(super::Wake::Any);
            };
            let deadline = timeout.map(|t| Instant::now() + t);
            loop {
                // The cgroups' inotify descriptor first, then each process group's trigger.
                let mut fds = vec![libc::pollfd {
                    fd: cgroups.fd(),
                    events: libc::POLLIN,
                    revents: 0,
                }];
                fds.extend(cgroups.trigger_fds().into_iter().map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLPRI,
                    revents: 0,
                }));
                let millis = deadline.map_or(-1, |at| {
                    at.saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(i32::MAX as u128) as i32
                });
                // SAFETY: the vector lives through the call and its length is passed with it.
                let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
                if n < 0 {
                    if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return None;
                }
                if n == 0 {
                    // Without some of the kernel's events, the time being up stands for them.
                    return Some(if self.degraded {
                        super::Wake::Any
                    } else {
                        super::Wake::Due
                    });
                }
                // The triggers are taken in before the cgroups' events, which may close some.
                let revents: Vec<libc::c_short> = fds[1..].iter().map(|fd| fd.revents).collect();
                let ran = cgroups.triggers_seen(&revents);
                let change = if fds[0].revents != 0 {
                    cgroups.read()
                } else {
                    crate::app_cgroups::Change::default()
                };
                let failures = cgroups.take_failures();
                if !failures.is_empty() {
                    self.degraded = true;
                    self.notes.extend(failures);
                }
                if change.any() {
                    return Some(super::Wake::Any);
                }
                if !ran.is_empty() {
                    return Some(super::Wake::Ran(ran));
                }
            }
        }
    }

    /// What one pageout did.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Outcome {
        pub before: Status,
        pub after: Status,
        /// The bytes the kernel was asked to page out, and how many of the ranges it refused.
        pub advised_bytes: u64,
        pub refused_ranges: usize,
        pub took: Duration,
    }

    /// Why a pageout did not happen.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Refused {
        /// The process is gone, or no longer one to page out (it came to the foreground).
        Skipped(String),
        /// The kernel or the policy does not let the daemon do it at all: no pageout will work.
        NotAllowed(String),
    }

    fn status(pid: i32) -> Option<Status> {
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .map(|text| Status::parse(&text))
    }

    /// Pages `target`'s anonymous memory out to zram, if it is still the process it was and
    /// still not shown: the foreground app's memory is never touched, however the look raced.
    pub fn page_out(target: &Target) -> Result<Outcome, Refused> {
        let started = Instant::now();
        let gone = || Refused::Skipped(format!("pid {} is gone", target.pid));
        let adj: i32 = std::fs::read_to_string(format!("/proc/{}/oom_score_adj", target.pid))
            .map_err(|_| gone())?
            .trim()
            .parse()
            .map_err(|_| gone())?;
        let stat =
            std::fs::read_to_string(format!("/proc/{}/stat", target.pid)).map_err(|_| gone())?;
        let before = status(target.pid).ok_or_else(gone)?;
        let now = Recheck {
            oom_score_adj: adj,
            cpu_ticks: cpu_ticks(&stat).ok_or_else(gone)?,
            exiting: is_exiting(&stat, &before),
        };
        if let Some(why) = skip_reason(target, &now) {
            return Err(Refused::Skipped(why));
        }
        // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor or -1.
        let pidfd = unsafe { libc::syscall(SYS_PIDFD_OPEN, target.pid, 0) };
        if pidfd < 0 {
            return Err(gone());
        }
        let pidfd = pidfd as libc::c_int;
        let result = advise(pidfd, target);
        // SAFETY: the descriptor is this function's own.
        unsafe { libc::close(pidfd) };
        let (advised_bytes, refused_ranges) = result?;
        let after = status(target.pid).unwrap_or(before);
        Ok(Outcome {
            before,
            after,
            advised_bytes,
            refused_ranges,
            took: started.elapsed(),
        })
    }

    fn advise(pidfd: libc::c_int, target: &Target) -> Result<(u64, usize), Refused> {
        // The maps are read after the pidfd is open, so they are this process's own.
        let maps = std::fs::read_to_string(format!("/proc/{}/maps", target.pid)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                Refused::NotAllowed(format!(
                    "cannot read the address space of {} (pid {}): {e}",
                    target.name, target.pid
                ))
            } else {
                Refused::Skipped(format!("pid {} is gone", target.pid))
            }
        })?;
        let ranges: Vec<libc::iovec> = anonymous_ranges(&maps)
            .into_iter()
            .map(|(start, len)| libc::iovec {
                iov_base: start as *mut libc::c_void,
                iov_len: len,
            })
            .collect();
        let mut advised = 0u64;
        let mut refused = 0usize;
        let mut next = 0usize;
        while next < ranges.len() {
            let batch = &ranges[next..(next + MOST_RANGES).min(ranges.len())];
            // SAFETY: the ranges are addresses in the other process, which the kernel checks;
            // this process only passes the vector, which lives through the call.
            let done = unsafe {
                libc::syscall(
                    SYS_PROCESS_MADVISE,
                    pidfd,
                    batch.as_ptr(),
                    batch.len(),
                    MADV_PAGEOUT,
                    0u32,
                )
            };
            if done < 0 {
                let error = std::io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EPERM) | Some(libc::EACCES) | Some(libc::ENOSYS) => {
                        return Err(Refused::NotAllowed(format!(
                            "process_madvise on {} (pid {}) was refused: {error}",
                            target.name, target.pid
                        )));
                    }
                    Some(libc::ESRCH) => {
                        return Err(Refused::Skipped(format!("pid {} is gone", target.pid)));
                    }
                    // A range the kernel will not page out (locked, or unmapped since the maps
                    // were read) ends the call at it: the rest goes on without it.
                    _ => {
                        refused += 1;
                        next += 1;
                        continue;
                    }
                }
            }
            // The kernel stops at the first range it refuses and says how far it got.
            let mut left = done as u64;
            advised += left;
            let mut consumed = 0;
            for range in batch {
                if left < range.iov_len as u64 {
                    break;
                }
                left -= range.iov_len as u64;
                consumed += 1;
            }
            if consumed < batch.len() {
                // The range it stopped at is the one it refused.
                refused += 1;
                consumed += 1;
            }
            next += consumed;
        }
        Ok((advised, refused))
    }
}
