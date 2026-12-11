//! Emptying the working set of a VM that has no app window open.
//!
//! While a user's Android has no app window open, the guest keeps running (push messages,
//! alarms and sync go on as before), but it touches little of its memory. The host still keeps
//! all of what the guest once touched in RAM: an operating system takes a process's pages out of
//! RAM only when it runs short. So the host empties the VM process's working set once the guest
//! has settled, and again each time the guest says it has settled after touching its memory
//! again. What the guest touches again comes straight back (from RAM when the host has not
//! written it out yet, from the page file when it has); what it does not goes to the page file
//! and leaves the RAM to the rest of the host.
//!
//! Nothing here runs on a period. A guest that has said nothing since the last trim has touched
//! nothing worth a trim, so with no word from it nothing is emptied again, and the thread sleeps.
//! The guest settles, as the trims hear it ([`TrimCause`]):
//!
//! - Its device goes into deep idle (Doze), as its agent says: once its screen is off after the
//!   last window closed, and again each time a maintenance window of Doze (deferred jobs and
//!   syncs) ends.
//! - While it is in deep idle, its control daemon reports that it gave memory back, and how
//!   much: its own reclaims and trims, an app's processes ending, an app that a push or an alarm
//!   woke in the background paged back out to zram, a zram writeback run. A report that says
//!   nothing came free is not one, whatever it was sent for (tasks that began to wait on
//!   memory, or ceased to). Nor is one during a maintenance window: the guest is still at work.
//!   Nor, yet, one while tasks wait on memory: what it gave back counts once a report says they
//!   no longer do.
//! - While it is in deep idle, a wake that an alarm or a push began there ends: the guest's power
//!   manager let go of the last wake lock, as its agent says. The wake may have read back memory
//!   the host had taken without giving any back, so neither of the above would say it.
//! - It is frozen.
//!
//! A trim cannot lead to another. What it takes out of the host's RAM is still the guest's: the
//! guest's own count of its free pages does not move, neither then nor when it reads those pages
//! back, so none of that is memory it gave back. Reading them back does make the guest slower,
//! and a guest that waits on memory for it reports a stall and then its end; those reports say
//! nothing came free. Each trim for memory given back therefore uses up pages that the guest
//! itself had taken and freed since the last.
//!
//! The first trim after the last window closes waits for the first of these. The guest gives
//! back what it can by itself first (the closed app's processes end, its reclaim runs, and at
//! Doze the agent ends the cached apps), and what it frees then reaches the host as free pages,
//! which the host drops without writing anything; a trim before that would write those pages to
//! the page file only for the guest to free them a moment later.
//!
//! On the owner's PC (1.0.1-dev.39) a trim every minute took an idle VM from about 400 MiB to
//! 135 MiB on average over ten minutes, and Settings opened right after a trim showed its first
//! frame no later than without one. One trim alone came back to about 260 MiB within five
//! minutes: what the guest touched after it.
//!
//! - [`IdleVmTrim`] decides for one boot of one VM: when to empty its working set, and what the
//!   log says of it.
//! - [`IdleVmTrims`] follows every user's Android: whether it runs, whether any of its app windows
//!   is open, what its guest says, and which VM it runs in.
//! - [`run`] drives it on a thread of the service's own.
//!
//! The platform supplies [`VmWorkingSet`]: what the VM's process holds in RAM, how much the host
//! has written to its page file, and the call that empties the working set. A platform that has
//! no such call says so, and the log says it once.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::mpsc::TryRecvError;
use std::time::Instant;

use dsa_transport::Stop;

use crate::host_api::{UserAndroid, UserAndroids};
use crate::memory::{mib, GivenBack};
use crate::queue::Bell;
use crate::session::{GuestIdleEvent, GuestIdleWatch, SessionState};
use crate::tasks::{TaskEvent, TaskWatch};

/// A memory report from the guest whose stall share is under this, in percent, says the guest
/// is calm. It is where the guest's control daemon itself takes a stall to have died down.
pub const CALM_STALL_PERCENT: f64 = 1.0;

/// What the platform can tell about a VM's memory at one moment; `None` for what it cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VmMemoryLook {
    /// What the VM's process holds in RAM for itself, in KiB: on Windows its private working set
    /// (what Task Manager's Memory column shows), on Linux the resident memory of the VM's
    /// process.
    pub resident_kb: Option<u64>,
    /// How much the host has written to its page file (swap) since it started, in KiB. The
    /// operating systems count this for the whole host, not for one process, so what one trim
    /// wrote is the growth of this count after it; on an idle host the trims are what make it
    /// grow.
    pub paged_out_kb: Option<u64>,
}

/// Why the platform did not empty the VM's working set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmptyRefused {
    /// This host has no way to take another process's memory out of RAM, and why. It is said once
    /// and not tried again.
    Unsupported(String),
    /// It has one, but it did not work this time, and why. It is tried again the next time the
    /// guest settles.
    Failed(String),
}

/// The platform's part: looking at the VM's memory and emptying its working set. `vm_id` is the
/// VM's runtime ID, as the session reports it.
pub trait VmWorkingSet: Send + Sync {
    /// What the VM's process holds now, and the host's page file writes so far.
    fn look(&self, vm_id: &str) -> VmMemoryLook;
    /// Takes every page of the VM's process out of RAM that the operating system can take: what
    /// the guest touches again comes back on its own. The guest keeps running.
    fn empty(&self, vm_id: &str) -> Result<(), EmptyRefused>;
}

/// Where a VM stands, as the trims see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmActivity {
    /// Android is running and ready, and none of its app windows is open.
    Idle,
    /// An app window is open, shown or minimized, or the windows cannot be told.
    WindowOpen,
    /// Android is not running and ready: it is starting, stalled, stopping or stopped.
    NotReady,
}

impl VmActivity {
    /// What ended a trim's stretch, for its log line.
    fn ended_by(self) -> &'static str {
        match self {
            VmActivity::Idle => "the next trim",
            VmActivity::WindowOpen => "an app window opened",
            VmActivity::NotReady => "Android left its idle state",
        }
    }
}

/// What said the guest had settled, so its VM's working set was emptied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimCause {
    /// The guest's device went into deep idle (Doze), or back into it after a maintenance
    /// window.
    Doze,
    /// The guest's control daemon said it gave this much memory back, and that no task waits on
    /// memory, while the guest was in deep idle.
    GaveBack(GivenBack),
    /// A wake that began while the guest's device was in deep idle (an alarm, a push) ended
    /// there.
    WakeEnded,
    /// The guest was frozen.
    Frozen,
}

impl TrimCause {
    /// The cause, for the trim's log line.
    fn said(self) -> String {
        match self {
            TrimCause::Doze => "the guest went into Doze".into(),
            TrimCause::GaveBack(given) => format!("the guest gave memory back ({given})"),
            TrimCause::WakeEnded => "a wake in Doze ended".into(),
            TrimCause::Frozen => "the guest was frozen".into(),
        }
    }
}

/// The last trim of a VM: when, why, and what the VM held in RAM just before and just after, in
/// KiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastTrim {
    pub at: Instant,
    pub cause: TrimCause,
    pub before_kb: Option<u64>,
    pub after_kb: Option<u64>,
}

/// A trim whose log line waits for the end of its stretch, when what came back and what was
/// written are known.
#[derive(Debug, Clone, Copy)]
struct OpenTrim {
    at: Instant,
    cause: TrimCause,
    before_kb: Option<u64>,
    after_kb: Option<u64>,
    paged_out_kb: Option<u64>,
}

fn show_mib(kb: Option<u64>) -> String {
    kb.map_or("?".to_string(), |kb| mib(kb).to_string())
}

/// What a count that only grows grew by from `from` to `to`; unknown when either is, or when it
/// went back (a counter that wrapped or was reset).
fn growth(from: Option<u64>, to: Option<u64>) -> Option<u64> {
    let (from, to) = (from?, to?);
    to.checked_sub(from)
}

impl OpenTrim {
    /// The trim's log line, written at `now`, when its stretch ended for `ended_by` with the VM
    /// as `look` found it.
    fn line(&self, now: Instant, look: VmMemoryLook, ended_by: &str) -> String {
        format!(
            "idle VM trim: after {}, emptying the VM's working set took its memory in RAM from {} \
             to {} MiB; in the {} s until {ended_by}, it came back to {} MiB and the host wrote \
             {} MiB to its page file (counted for all of the host's processes)",
            self.cause.said(),
            show_mib(self.before_kb),
            show_mib(self.after_kb),
            now.saturating_duration_since(self.at).as_secs(),
            show_mib(look.resident_kb),
            show_mib(growth(self.paged_out_kb, look.paged_out_kb)),
        )
    }
}

/// What the trims did in one stretch with no app window open, for the line that sums it up when
/// it ends.
#[derive(Debug, Clone, Default)]
struct Stretch {
    started: Option<Instant>,
    first_paged_out_kb: Option<u64>,
    last_paged_out_kb: Option<u64>,
    /// Trims after the guest went into Doze, after it gave memory back, after a wake in Doze
    /// ended, after it was frozen.
    doze: u32,
    gave_back: u32,
    wake_ended: u32,
    frozen: u32,
    failures: u32,
    /// The guest's memory reports since the first trim that said nothing came free.
    gave_nothing: u32,
}

impl Stretch {
    /// A trim is tried at `now`, with the VM as `look` found it just before.
    fn tried(&mut self, now: Instant, look: VmMemoryLook) {
        if self.started.is_none() {
            self.started = Some(now);
            self.first_paged_out_kb = look.paged_out_kb;
        }
        self.seen(look);
    }

    /// The page file's count from a look after the trims.
    fn seen(&mut self, look: VmMemoryLook) {
        if self.started.is_some() && look.paged_out_kb.is_some() {
            self.last_paged_out_kb = look.paged_out_kb;
        }
    }

    fn count(&mut self, cause: TrimCause) {
        match cause {
            TrimCause::Doze => self.doze += 1,
            TrimCause::GaveBack(_) => self.gave_back += 1,
            TrimCause::WakeEnded => self.wake_ended += 1,
            TrimCause::Frozen => self.frozen += 1,
        }
    }

    /// The summary line, if anything was tried in the stretch; the next stretch starts empty.
    fn close(&mut self, now: Instant) -> Option<String> {
        let stretch = std::mem::take(self);
        let started = stretch.started?;
        let trims = stretch.doze + stretch.gave_back + stretch.wake_ended + stretch.frozen;
        if trims == 0 && stretch.failures == 0 {
            return None;
        }
        let mut line = format!(
            "idle VM trim: {trims} {} in {} s with no app window open ({} after the guest went \
             into Doze, {} after it gave memory back, {} after a wake in Doze ended, {} after it \
             was frozen); the host wrote {} MiB to its page file meanwhile (counted for all of \
             the host's processes)",
            if trims == 1 { "trim" } else { "trims" },
            now.saturating_duration_since(started).as_secs(),
            stretch.doze,
            stretch.gave_back,
            stretch.wake_ended,
            stretch.frozen,
            show_mib(growth(
                stretch.first_paged_out_kb,
                stretch.last_paged_out_kb
            )),
        );
        if stretch.failures > 0 {
            line.push_str(&format!("; {} failed", stretch.failures));
        }
        if stretch.gave_nothing > 0 {
            line.push_str(&format!(
                "; {} of the guest's memory reports said it gave nothing back and led to no trim",
                stretch.gave_nothing
            ));
        }
        Some(line)
    }
}

/// Decides when the host empties the working set of one boot of one VM, and what the log says of
/// it.
///
/// While Android is running and ready with no app window open, the VM's working set is emptied
/// once for each time the guest settles ([`TrimCause`]): its device goes into deep idle
/// ([`IdleVmTrim::guest`] with [`GuestIdleEvent::DeepIdle`]), it reports that it gave memory back
/// while in deep idle ([`GuestIdleEvent::MemoryReported`]), a wake that began in deep idle ends there
/// ([`GuestIdleEvent::DozeWakeEnded`]), or it is frozen ([`IdleVmTrim::frozen`]).
/// Nothing else empties it, and nothing waits for a time. An app window that opens, shown or
/// minimized, stops it at once, and so does Android leaving its running states. Never while a
/// window is open.
///
/// Each trim has one log line: why it ran, what the VM held in RAM just before and just after,
/// and at the end of its stretch (the next trim, or what stopped the trims) what had come back
/// and how much the host wrote to its page file meanwhile. When the stretch with no window open
/// ends, a line sums up its trims.
#[derive(Debug, Clone)]
pub struct IdleVmTrim {
    activity: VmActivity,
    /// Whether the guest's device is in deep idle, as it last said.
    deep_idle: bool,
    /// The trim the guest's word has made due.
    due: Option<TrimCause>,
    /// What the guest gave back while tasks still waited on memory: a trim is due for it once
    /// they no longer do.
    unsettled: GivenBack,
    open: Option<OpenTrim>,
    stretch: Stretch,
    unsupported: Option<String>,
    /// A failure was logged in this idle stretch; the rest are counted in the summary.
    failure_told: bool,
    last: Option<LastTrim>,
}

impl Default for IdleVmTrim {
    fn default() -> Self {
        IdleVmTrim::new()
    }
}

impl IdleVmTrim {
    /// For a VM that has just been seen, not yet idle, whose device is not in deep idle.
    pub fn new() -> IdleVmTrim {
        IdleVmTrim {
            activity: VmActivity::NotReady,
            deep_idle: false,
            due: None,
            unsettled: GivenBack::default(),
            open: None,
            stretch: Stretch::default(),
            unsupported: None,
            failure_told: false,
            last: None,
        }
    }

    /// Takes in whether the guest's device is in deep idle when the VM is first seen. It makes no
    /// trim due: only a change the guest reports does.
    pub fn set_deep_idle(&mut self, deep_idle: bool) {
        self.deep_idle = deep_idle;
    }

    /// Takes in where the VM stands. Becoming idle makes no trim due by itself: the guest settles
    /// first. Anything else ends the trims at once.
    pub fn set_activity(&mut self, activity: VmActivity) {
        if activity != VmActivity::Idle {
            self.due = None;
            self.unsettled = GivenBack::default();
            self.failure_told = false;
        }
        self.activity = activity;
    }

    /// Takes in what the guest said. Going into deep idle makes a trim due, and so does memory
    /// it gave back (at once when its tasks do not wait on memory, else with the first report
    /// that says they no longer do) or the end of a wake while it is in deep idle, as long as no
    /// app window is open. Words that come while a trim is already due add none. Leaving deep
    /// idle (a maintenance window began) puts off a trim that was due until it ends.
    pub fn guest(&mut self, event: GuestIdleEvent) {
        match event {
            GuestIdleEvent::DeepIdle(true) => {
                if !self.deep_idle && self.activity == VmActivity::Idle {
                    self.due = Some(TrimCause::Doze);
                }
                self.deep_idle = true;
            }
            GuestIdleEvent::DeepIdle(false) => {
                self.deep_idle = false;
                self.due = None;
                self.unsettled = GivenBack::default();
            }
            GuestIdleEvent::MemoryReported {
                stall_percent,
                given_back,
            } => self.memory_reported(stall_percent, given_back),
            GuestIdleEvent::DozeWakeEnded => {
                if self.deep_idle && self.activity == VmActivity::Idle && self.due.is_none() {
                    self.due = Some(TrimCause::WakeEnded);
                }
            }
        }
    }

    /// The guest reported its memory: `given_back` came free, with tasks having waited on memory
    /// for `stall_percent` of the last 10 seconds.
    fn memory_reported(&mut self, stall_percent: f64, given_back: GivenBack) {
        if !self.deep_idle || self.activity != VmActivity::Idle {
            return;
        }
        if given_back.is_empty() && self.stretch.started.is_some() {
            self.stretch.gave_nothing += 1;
        }
        self.unsettled.add(given_back);
        if stall_percent >= CALM_STALL_PERCENT || self.unsettled.is_empty() {
            return;
        }
        let given = std::mem::take(&mut self.unsettled);
        match &mut self.due {
            None => self.due = Some(TrimCause::GaveBack(given)),
            Some(TrimCause::GaveBack(due)) => due.add(given),
            Some(_) => {}
        }
    }

    /// The guest was frozen: nothing in it touches its memory until it thaws, so a trim is due
    /// while no app window is open.
    pub fn frozen(&mut self) {
        if self.activity == VmActivity::Idle {
            self.due = Some(TrimCause::Frozen);
        }
    }

    /// Whether a trim is due, for [`IdleVmTrim::tick`].
    pub fn due(&self) -> Option<TrimCause> {
        self.due.filter(|_| self.unsupported.is_none())
    }

    /// The last trim, if this VM has had one.
    pub fn last_trim(&self) -> Option<LastTrim> {
        self.last
    }

    /// Why this host cannot empty a VM's working set, once the platform has said so.
    pub fn unsupported(&self) -> Option<&str> {
        self.unsupported.as_deref()
    }

    /// Does what the VM's state and the guest's word have made due at `now` to the VM `vm_id`
    /// through `vm`, and returns the log lines it wrote. It looks at the VM only for a trim or the
    /// end of a stretch.
    pub fn tick(&mut self, now: Instant, vm_id: &str, vm: &dyn VmWorkingSet) -> Vec<String> {
        let mut lines = Vec::new();
        if self.activity != VmActivity::Idle {
            let ended_by = self.activity.ended_by();
            if let Some(open) = self.open.take() {
                let look = vm.look(vm_id);
                self.stretch.seen(look);
                lines.push(open.line(now, look, ended_by));
            }
            lines.extend(self.stretch.close(now));
            return lines;
        }
        let Some(cause) = self.due() else {
            return lines;
        };
        self.due = None;
        let before = vm.look(vm_id);
        self.stretch.tried(now, before);
        if let Some(open) = self.open.take() {
            lines.push(open.line(now, before, VmActivity::Idle.ended_by()));
        }
        match vm.empty(vm_id) {
            Ok(()) => {
                let after = vm.look(vm_id);
                self.stretch.count(cause);
                self.open = Some(OpenTrim {
                    at: now,
                    cause,
                    before_kb: before.resident_kb,
                    after_kb: after.resident_kb,
                    paged_out_kb: before.paged_out_kb.or(after.paged_out_kb),
                });
                self.last = Some(LastTrim {
                    at: now,
                    cause,
                    before_kb: before.resident_kb,
                    after_kb: after.resident_kb,
                });
            }
            Err(EmptyRefused::Unsupported(why)) => {
                self.unsupported = Some(why);
            }
            Err(EmptyRefused::Failed(why)) => {
                self.stretch.failures += 1;
                if !self.failure_told {
                    self.failure_told = true;
                    lines.push(format!(
                        "idle VM trim: emptying the VM's working set failed ({why}); it is \
                         tried again the next time the guest settles while no app window is \
                         open, and the summary counts the failures"
                    ));
                }
            }
        }
        lines
    }
}

/// Which app windows of one user's Android are open, from its task watch.
struct OpenTasks {
    watch: Option<TaskWatch>,
    open: BTreeSet<i32>,
    /// Rung at each change of the tasks, for whoever waits for one.
    changed: Option<Bell>,
}

impl OpenTasks {
    fn new(android: &dyn UserAndroid, changed: Option<Bell>) -> OpenTasks {
        let mut tasks = OpenTasks {
            watch: None,
            open: BTreeSet::new(),
            changed,
        };
        tasks.rewatch(android);
        tasks
    }

    fn rewatch(&mut self, android: &dyn UserAndroid) {
        self.open.clear();
        self.watch = android.watch_tasks();
        if let (Some(watch), Some(changed)) = (&self.watch, &self.changed) {
            watch.events.ring(changed);
        }
        let current: Vec<TaskEvent> = self
            .watch
            .as_ref()
            .map(|watch| watch.current.clone())
            .unwrap_or_default();
        for event in &current {
            self.apply(event);
        }
    }

    fn apply(&mut self, event: &TaskEvent) {
        match event {
            TaskEvent::Updated(task) => {
                self.open.insert(task.task_id);
            }
            TaskEvent::Removed { task_id } => {
                self.open.remove(task_id);
            }
            _ => {}
        }
    }

    /// Whether any app window is open now (every task has one, shown or minimized); `None` when
    /// the tasks cannot be told.
    fn any_open(&mut self, android: &dyn UserAndroid) -> Option<bool> {
        let mut events = Vec::new();
        let mut lost = false;
        if let Some(watch) = &self.watch {
            loop {
                match watch.events.try_recv() {
                    Ok(event) => events.push(event),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        lost = true;
                        break;
                    }
                }
            }
        }
        for event in &events {
            self.apply(event);
        }
        if lost || self.watch.is_none() {
            self.rewatch(android);
        }
        self.watch.as_ref()?;
        Some(!self.open.is_empty())
    }
}

/// What one user's guest says about its idleness, from its watch.
struct GuestWord {
    watch: Option<GuestIdleWatch>,
    /// Whether the guest's device is in deep idle, as of the last word taken in.
    deep_idle: bool,
    /// Rung at each word, for whoever waits for one.
    changed: Option<Bell>,
}

impl GuestWord {
    fn new(android: &dyn UserAndroid, changed: Option<Bell>) -> GuestWord {
        let mut word = GuestWord {
            watch: None,
            deep_idle: false,
            changed,
        };
        word.rewatch(android);
        word
    }

    fn rewatch(&mut self, android: &dyn UserAndroid) {
        self.watch = android.watch_guest_idle();
        if let Some(watch) = &self.watch {
            if let Some(changed) = &self.changed {
                watch.events.ring(changed);
            }
            self.deep_idle = watch.deep_idle;
        }
    }

    /// Whether the guest's device was in deep idle before the words that came since the last
    /// call, and those words. A watch that ended is begun again; what was missed in between is
    /// in its current state, not in words.
    fn take(&mut self, android: &dyn UserAndroid) -> (bool, Vec<GuestIdleEvent>) {
        let before = self.deep_idle;
        let mut events = Vec::new();
        let mut lost = self.watch.is_none();
        if let Some(watch) = &self.watch {
            loop {
                match watch.events.try_recv() {
                    Ok(event) => events.push(event),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        lost = true;
                        break;
                    }
                }
            }
        }
        for event in &events {
            if let GuestIdleEvent::DeepIdle(idle) = event {
                self.deep_idle = *idle;
            }
        }
        if lost {
            self.rewatch(android);
        }
        (before, events)
    }
}

/// One user's Android, as the trims follow it.
struct Followed {
    tasks: OpenTasks,
    guest: GuestWord,
    /// Its state at the last look, so freezing is seen once.
    state: Option<SessionState>,
}

/// Follows every user's Android and empties the working set of each VM that has no app window
/// open, as [`IdleVmTrim`] decides.
#[derive(Default)]
pub struct IdleVmTrims {
    vms: HashMap<(String, String), IdleVmTrim>,
    followed: HashMap<String, Followed>,
    /// The platform said it cannot, and the log has said so.
    unsupported: bool,
    /// Rung at each change of a followed Android's tasks and at each word of its guest
    /// ([`IdleVmTrims::ring_on_change`]).
    changed: Option<Bell>,
}

impl IdleVmTrims {
    pub fn new() -> IdleVmTrims {
        IdleVmTrims::default()
    }

    /// Rings `bell` whenever an app window of an Android followed from now on opens or closes,
    /// and whenever its guest says something about its idleness, so the caller sleeps until
    /// then.
    pub fn ring_on_change(&mut self, bell: &Bell) {
        self.changed = Some(bell.clone());
    }

    /// Whether the platform has said it cannot empty a VM's working set; nothing is tried after.
    pub fn unsupported(&self) -> bool {
        self.unsupported
    }

    /// Takes in every user's Android in `androids` at `now`, does what that has made due through
    /// `vm`, and returns the log lines, each after the user it is about.
    pub fn tick(
        &mut self,
        androids: &dyn UserAndroids,
        vm: &dyn VmWorkingSet,
        now: Instant,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let mut running = HashSet::new();
        for (user, state) in androids.running() {
            let Ok(android) = androids.android(&user) else {
                continue;
            };
            let changed = self.changed.clone();
            let followed = self
                .followed
                .entry(user.clone())
                .or_insert_with(|| Followed {
                    tasks: OpenTasks::new(&*android, changed.clone()),
                    guest: GuestWord::new(&*android, changed),
                    state: None,
                });
            let any_open = followed.tasks.any_open(&*android);
            let (deep_idle_before, words) = followed.guest.take(&*android);
            let froze = state == SessionState::Frozen && followed.state != Some(state);
            followed.state = Some(state);
            let Some(vm_id) = android.vm_id() else {
                continue;
            };
            let ready = matches!(
                state,
                SessionState::Active | SessionState::Dozing | SessionState::Frozen
            );
            let activity = match (ready, any_open) {
                (true, Some(false)) => VmActivity::Idle,
                (true, _) => VmActivity::WindowOpen,
                (false, _) => VmActivity::NotReady,
            };
            let key = (user.clone(), vm_id.clone());
            running.insert(key.clone());
            let trim = self.vms.entry(key).or_insert_with(|| {
                let mut trim = IdleVmTrim::new();
                trim.set_deep_idle(deep_idle_before);
                trim
            });
            // Where the VM stands first, so the guest's word is weighed against it.
            trim.set_activity(activity);
            for word in words {
                trim.guest(word);
            }
            if froze {
                trim.frozen();
            }
            if self.unsupported {
                continue;
            }
            lines.extend(
                trim.tick(now, &vm_id, vm)
                    .into_iter()
                    .map(|line| format!("{user}: {line}")),
            );
            if let Some(why) = trim.unsupported() {
                self.unsupported = true;
                lines.push(format!(
                    "{user}: idle VM trim: this host cannot empty a VM's working set ({why}); \
                     an idle VM keeps in RAM what it holds while no app window is open"
                ));
            }
        }
        // A VM that stopped, or that a new boot replaced: its last trim's line, and the summary.
        let gone: Vec<(String, String)> = self
            .vms
            .keys()
            .filter(|key| !running.contains(*key))
            .cloned()
            .collect();
        for key in gone {
            if let Some(mut trim) = self.vms.remove(&key) {
                trim.set_activity(VmActivity::NotReady);
                let (user, vm_id) = key;
                lines.extend(
                    trim.tick(now, &vm_id, vm)
                        .into_iter()
                        .map(|line| format!("{user}: {line}")),
                );
            }
        }
        lines
    }
}

/// Empties the working set of every idle VM of `androids` through `vm` until `stop` is set, as
/// [`IdleVmTrims`] decides, and writes what it did to the service's log (standard error) after
/// `build`. It runs on a thread of its own, until the platform says it cannot empty a working
/// set at all. Between its looks it sleeps, with no time limit, until an Android changes (its
/// state or VM, an app window opening or closing, or its guest's word on its idleness), or the
/// stop.
pub fn run(androids: &dyn UserAndroids, vm: &dyn VmWorkingSet, build: &str, stop: &Stop) {
    let changed = Bell::new();
    androids.ring_on_change(&changed);
    let _closing = stop.close_on_stop(changed.closer());
    let mut trims = IdleVmTrims::new();
    trims.ring_on_change(&changed);
    let mut seen = 0;
    while !stop.is_stopped() && !trims.unsupported() {
        for line in trims.tick(androids, vm, Instant::now()) {
            eprintln!("{build}: {line}");
        }
        if trims.unsupported() {
            break;
        }
        if !changed.wait(&mut seen) {
            break;
        }
    }
    // A closed bell is let go by what rings it at its next change.
    changed.close();
}

#[cfg(test)]
mod tests {
    //! [`run`] once looked at every Android every second, and then woke for a trim every minute.
    //! It now sleeps until an Android changes or the stop.

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::host_api_conformance::FakeAndroids;

    const WAIT: Duration = Duration::from_secs(10);

    /// Longer than two of the old one-second looks.
    const QUIET: Duration = Duration::from_millis(2500);

    /// Every user's Android, with how many times the trims asked which run.
    #[derive(Default)]
    struct Counted {
        androids: FakeAndroids,
        looks: AtomicUsize,
    }

    impl UserAndroids for Counted {
        fn android(&self, user: &str) -> Result<Arc<dyn UserAndroid>, String> {
            self.androids.android(user)
        }
        fn running(&self) -> Vec<(String, SessionState)> {
            self.looks.fetch_add(1, Ordering::SeqCst);
            self.androids.running()
        }
        fn stop_all(&self, timeout: Duration) -> Vec<(String, SessionState)> {
            self.androids.stop_all(timeout)
        }
        fn ring_on_change(&self, bell: &Bell) {
            self.androids.ring_when_made(bell);
        }
    }

    struct Vm;

    impl VmWorkingSet for Vm {
        fn look(&self, _: &str) -> VmMemoryLook {
            VmMemoryLook::default()
        }
        fn empty(&self, _: &str) -> Result<(), EmptyRefused> {
            Ok(())
        }
    }

    fn looks(androids: &Counted) -> usize {
        androids.looks.load(Ordering::SeqCst)
    }

    fn looked(androids: &Counted, at_least: usize) {
        let deadline = Instant::now() + WAIT;
        while looks(androids) < at_least {
            assert!(Instant::now() < deadline, "the trims never looked");
            thread::yield_now();
        }
    }

    #[test]
    fn nfr3_the_idle_vm_trim_sleeps_until_an_android_changes_or_the_stop() {
        let androids = Arc::new(Counted::default());
        let stop = Stop::new();
        let (done, ended) = mpsc::channel();
        {
            let (androids, stop) = (Arc::clone(&androids), stop.clone());
            thread::spawn(move || {
                run(&*androids, &Vm, "test", &stop);
                let _ = done.send(());
            });
        }
        looked(&androids, 1);
        thread::sleep(QUIET);
        assert_eq!(
            looks(&androids),
            1,
            "the trims looked again while no Android changed"
        );

        // A user's Android is made: the trims look at once.
        androids.androids.android("alice").expect("an Android");
        looked(&androids, 2);

        let asked = Instant::now();
        stop.stop();
        ended.recv_timeout(WAIT).expect("the trims ended");
        assert!(
            asked.elapsed() < Duration::from_millis(500),
            "the trims ended {:?} after the stop",
            asked.elapsed()
        );
    }
}
