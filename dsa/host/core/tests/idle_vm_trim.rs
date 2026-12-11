//! Emptying an idle VM's working set: once each time the guest says it has settled while no app
//! window is open, never without such a word, never while a window is open, through the core's
//! API with a fake VM and a fake Android.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dsa_host_core::host_api::{PerUser, UserAndroid, UserAndroids};
use dsa_host_core::idle_vm_trim::{
    EmptyRefused, IdleVmTrim, IdleVmTrims, TrimCause, VmActivity, VmMemoryLook, VmWorkingSet,
};
use dsa_host_core::ime::ImeEvent;
use dsa_host_core::input::PointerEvent;
use dsa_host_core::keys::KeyEvent;
use dsa_host_core::memory::GivenBack;
use dsa_host_core::session::{GuestIdleEvent, GuestIdleWatch, SessionState};
use dsa_host_core::tasks::{Task, TaskEvent, TaskRequestError, TaskWatch};

const MIB: u64 = 1024;

/// What the guest's control daemon reports when no task waits on memory.
const CALM: f64 = 0.0;

/// What it reports when the kernel's stall trigger has just fired: a twentieth of one second
/// spent waiting is under a hundredth of the last ten.
const JUST_STALLED: f64 = 0.6;

/// What it reports while tasks wait on memory.
const STALLED: f64 = 12.5;

/// Nothing given back.
const NOTHING: GivenBack = GivenBack {
    reclaim_kb: 0,
    app_exit_kb: 0,
    pageout_kb: 0,
    writeback_kb: 0,
};

/// What a reclaim gave back.
const RECLAIM: GivenBack = reclaimed(40 * MIB);

const fn reclaimed(kb: u64) -> GivenBack {
    GivenBack {
        reclaim_kb: kb,
        ..NOTHING
    }
}

const fn paged_out(kb: u64) -> GivenBack {
    GivenBack {
        pageout_kb: kb,
        ..NOTHING
    }
}

const fn written_back(kb: u64) -> GivenBack {
    GivenBack {
        writeback_kb: kb,
        ..NOTHING
    }
}

/// A VM whose memory the test sets, and that records every time its working set is emptied.
struct FakeVm {
    state: Mutex<VmState>,
}

struct VmState {
    resident_kb: u64,
    paged_out_kb: u64,
    /// What the VM holds in RAM right after a trim.
    after_trim_kb: u64,
    refuse: Option<EmptyRefused>,
    emptied: Vec<String>,
    /// Every call to empty, refused or not.
    tries: usize,
}

impl FakeVm {
    fn new(resident_mib: u64, after_trim_mib: u64) -> FakeVm {
        FakeVm {
            state: Mutex::new(VmState {
                resident_kb: resident_mib * MIB,
                paged_out_kb: 0,
                after_trim_kb: after_trim_mib * MIB,
                refuse: None,
                emptied: Vec::new(),
                tries: 0,
            }),
        }
    }

    fn set(&self, resident_mib: u64, paged_out_mib: u64) {
        let mut state = self.state.lock().unwrap();
        state.resident_kb = resident_mib * MIB;
        state.paged_out_kb = paged_out_mib * MIB;
    }

    fn refuse(&self, refused: Option<EmptyRefused>) {
        self.state.lock().unwrap().refuse = refused;
    }

    fn trims(&self) -> usize {
        self.state.lock().unwrap().emptied.len()
    }

    fn tries(&self) -> usize {
        self.state.lock().unwrap().tries
    }
}

impl VmWorkingSet for FakeVm {
    fn look(&self, _vm_id: &str) -> VmMemoryLook {
        let state = self.state.lock().unwrap();
        VmMemoryLook {
            resident_kb: Some(state.resident_kb),
            paged_out_kb: Some(state.paged_out_kb),
        }
    }

    fn empty(&self, vm_id: &str) -> Result<(), EmptyRefused> {
        let mut state = self.state.lock().unwrap();
        state.tries += 1;
        if let Some(refused) = state.refuse.clone() {
            return Err(refused);
        }
        state.emptied.push(vm_id.to_string());
        state.resident_kb = state.after_trim_kb;
        Ok(())
    }
}

/// An Android whose state, app windows and guest's word the test sets.
struct FakeAndroid {
    state: Mutex<SessionState>,
    vm_id: String,
    tasks: Mutex<Vec<i32>>,
    watchers: Mutex<Vec<dsa_host_core::queue::Sender<TaskEvent>>>,
    deep_idle: Mutex<bool>,
    guest_watchers: Mutex<Vec<dsa_host_core::queue::Sender<GuestIdleEvent>>>,
}

impl FakeAndroid {
    fn new(state: SessionState, vm_id: &str) -> Arc<FakeAndroid> {
        Arc::new(FakeAndroid {
            state: Mutex::new(state),
            vm_id: vm_id.to_string(),
            tasks: Mutex::new(Vec::new()),
            watchers: Mutex::new(Vec::new()),
            deep_idle: Mutex::new(false),
            guest_watchers: Mutex::new(Vec::new()),
        })
    }

    fn set_state(&self, state: SessionState) {
        *self.state.lock().unwrap() = state;
    }

    fn tell(&self, event: TaskEvent) {
        self.watchers
            .lock()
            .unwrap()
            .retain(|watcher| watcher.send(event.clone()).is_ok());
    }

    /// A task appears: its window opens, whether it is then shown or minimized.
    fn open_window(&self, task_id: i32) {
        self.tasks.lock().unwrap().push(task_id);
        self.tell(TaskEvent::Updated(Task {
            task_id,
            ..Task::default()
        }));
    }

    fn close_window(&self, task_id: i32) {
        self.tasks.lock().unwrap().retain(|id| *id != task_id);
        self.tell(TaskEvent::Removed { task_id });
    }

    fn say(&self, event: GuestIdleEvent) {
        if let GuestIdleEvent::DeepIdle(idle) = event {
            *self.deep_idle.lock().unwrap() = idle;
        }
        self.guest_watchers
            .lock()
            .unwrap()
            .retain(|watcher| watcher.send(event).is_ok());
    }

    /// The agent says the device went into deep idle: at Doze, or when a maintenance window
    /// ends.
    fn deep_idle(&self) {
        self.say(GuestIdleEvent::DeepIdle(true));
    }

    /// The agent says the device left deep idle: a maintenance window began.
    fn maintenance(&self) {
        self.say(GuestIdleEvent::DeepIdle(false));
    }

    /// The control daemon reports the guest's memory, with nothing given back.
    fn report(&self, stall_percent: f64) {
        self.report_of(stall_percent, NOTHING);
    }

    /// The control daemon reports what the guest gave back, with no task waiting on memory.
    fn gave_back(&self, given_back: GivenBack) {
        self.report_of(CALM, given_back);
    }

    fn report_of(&self, stall_percent: f64, given_back: GivenBack) {
        self.say(GuestIdleEvent::MemoryReported {
            stall_percent,
            given_back,
        });
    }

    /// The agent says a wake that began in deep idle (an alarm, a push) ended there: the
    /// guest's power manager let go of the last wake lock.
    fn wake_ended(&self) {
        self.say(GuestIdleEvent::DozeWakeEnded);
    }
}

impl UserAndroid for FakeAndroid {
    fn state(&self) -> SessionState {
        *self.state.lock().unwrap()
    }
    fn last_reason(&self) -> Option<String> {
        None
    }
    fn start(&self) {}
    fn stop(&self) {}
    fn vm_id(&self) -> Option<String> {
        (self.state() != SessionState::Stopped).then(|| self.vm_id.clone())
    }
    fn watch_tasks(&self) -> Option<TaskWatch> {
        let (tx, events) = dsa_host_core::queue::channel();
        self.watchers.lock().unwrap().push(tx);
        let current = self
            .tasks
            .lock()
            .unwrap()
            .iter()
            .map(|task_id| {
                TaskEvent::Updated(Task {
                    task_id: *task_id,
                    ..Task::default()
                })
            })
            .collect();
        Some(TaskWatch { current, events })
    }
    fn watch_guest_idle(&self) -> Option<GuestIdleWatch> {
        let (tx, events) = dsa_host_core::queue::channel();
        self.guest_watchers.lock().unwrap().push(tx);
        Some(GuestIdleWatch {
            deep_idle: *self.deep_idle.lock().unwrap(),
            events,
        })
    }
    fn pointer(&self, _: &PointerEvent) -> Result<(), TaskRequestError> {
        Ok(())
    }
    fn key(&self, _: &KeyEvent) -> Result<(), TaskRequestError> {
        Ok(())
    }
    fn ime(&self, _: &ImeEvent) -> Result<(), TaskRequestError> {
        Ok(())
    }
    fn captured(
        &self,
        _: &dsa_host_core::input::CaptureInput,
    ) -> Result<(), dsa_host_core::tasks::TaskRequestError> {
        Ok(())
    }
    fn share_clipboard(&self, _: bool) {}
    fn host_clipboard(&self, _: String) {}
    fn watch_clipboard(&self) -> Option<dsa_host_core::queue::Receiver<String>> {
        None
    }
}

/// The users' Androids, each made on first use.
fn androids(users: Vec<(&str, Arc<FakeAndroid>)>) -> Arc<dyn UserAndroids> {
    let list: Vec<(String, Arc<FakeAndroid>)> = users
        .into_iter()
        .map(|(user, android)| (user.to_string(), android))
        .collect();
    let names: Vec<String> = list.iter().map(|(user, _)| user.clone()).collect();
    let androids = Arc::new(PerUser::new(move |user: &str| {
        list.iter()
            .find(|(name, _)| name == user)
            .map(|(_, android)| Arc::clone(android) as Arc<dyn UserAndroid>)
            .ok_or_else(|| format!("no Android for {user}"))
    }));
    for user in names {
        androids.android(&user).unwrap();
    }
    androids
}

fn androids_of_one(user: &str, android: &Arc<FakeAndroid>) -> Arc<dyn UserAndroids> {
    androids(vec![(user, Arc::clone(android))])
}

/// Ticks `trims` once a second from `from` to `to` seconds after `start`, both included, and
/// returns the log lines. The service's thread ticks only when something changes; ticking every
/// second shows that time alone makes nothing due.
fn tick_seconds(
    trims: &mut IdleVmTrims,
    androids: &dyn UserAndroids,
    vm: &FakeVm,
    start: Instant,
    from: u64,
    to: u64,
) -> Vec<String> {
    (from..=to)
        .flat_map(|second| trims.tick(androids, vm, start + Duration::from_secs(second)))
        .collect()
}

fn at(start: Instant, seconds: u64) -> Instant {
    start + Duration::from_secs(seconds)
}

#[test]
fn nfr1_with_no_event_the_idle_vm_trim_does_not_run_again() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Active, "vm-1");
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();

    // Ready with no app window, but the guest has not settled: an hour goes by, no trim.
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 3600);
    assert_eq!(vm.trims(), 0);

    // It goes into Doze: one trim.
    android.set_state(SessionState::Dozing);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 3601, 3601);
    assert_eq!(vm.trims(), 1);
    assert_eq!(vm.state.lock().unwrap().emptied[0], "vm-1");

    // Then nothing from the guest for two hours: never again.
    tick_seconds(&mut trims, &*androids, &vm, start, 3602, 3 * 3600);
    assert_eq!(vm.trims(), 1);
}

#[test]
fn nfr1_each_settling_event_runs_the_idle_vm_trim_once() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Dozing, "vm-1");
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 10);
    assert_eq!(vm.trims(), 0);

    // The device goes into deep idle: one trim, however long the ticks go on after it.
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 11, 100);
    assert_eq!(vm.trims(), 1);

    // The control daemon gave memory back (a reclaim, a pageout after a wake, a writeback).
    android.gave_back(RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 101, 200);
    assert_eq!(vm.trims(), 2);
    android.gave_back(RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 201, 300);
    assert_eq!(vm.trims(), 3);

    // A report that nothing came free, while tasks wait on memory or not, is none.
    android.report(CALM);
    tick_seconds(&mut trims, &*androids, &vm, start, 301, 350);
    android.report(STALLED);
    tick_seconds(&mut trims, &*androids, &vm, start, 351, 400);
    assert_eq!(vm.trims(), 3);

    // A maintenance window: what is reported during it waits for its end, which is one trim.
    android.maintenance();
    tick_seconds(&mut trims, &*androids, &vm, start, 401, 410);
    android.gave_back(RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 411, 420);
    assert_eq!(vm.trims(), 3);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 421, 500);
    assert_eq!(vm.trims(), 4);

    // Words that arrive together, before the thread wakes, make one trim.
    android.gave_back(RECLAIM);
    android.gave_back(RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 501, 600);
    assert_eq!(vm.trims(), 5);

    // The guest is frozen: once.
    android.set_state(SessionState::Frozen);
    tick_seconds(&mut trims, &*androids, &vm, start, 601, 1200);
    assert_eq!(vm.trims(), 6);
}

#[test]
fn nfr1_a_wake_that_ends_in_doze_runs_the_idle_vm_trim_once() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Dozing, "vm-1");
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 10);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 11, 100);
    assert_eq!(vm.trims(), 1);

    // An alarm wakes the guest; its work reads back memory the trim took, and gives none
    // back, so the daemon reports nothing. The wake's end alone is one trim, with its own line.
    vm.set(260, 0);
    android.wake_ended();
    let lines = tick_seconds(&mut trims, &*androids, &vm, start, 101, 400);
    assert_eq!(vm.trims(), 2);
    assert_eq!(
        trims_of(&lines, "after a wake in Doze ended"),
        0,
        "the line of a trim is written when its stretch ends: {lines:?}"
    );

    // A push later: one more, however long the ticks go on.
    android.wake_ended();
    let lines = tick_seconds(&mut trims, &*androids, &vm, start, 401, 3600);
    assert_eq!(vm.trims(), 3);
    assert_eq!(
        trims_of(&lines, "after a wake in Doze ended"),
        1,
        "{lines:?}"
    );

    // Two wakes that end before the thread wakes, or a wake that ends with the daemon's report
    // of what it gave back: one trim.
    android.wake_ended();
    android.wake_ended();
    tick_seconds(&mut trims, &*androids, &vm, start, 3601, 3700);
    assert_eq!(vm.trims(), 4);
    android.gave_back(RECLAIM);
    android.wake_ended();
    tick_seconds(&mut trims, &*androids, &vm, start, 3701, 3800);
    assert_eq!(vm.trims(), 5);

    // A wake whose end comes during a maintenance window waits for the window's end, which is
    // one trim.
    android.maintenance();
    android.wake_ended();
    tick_seconds(&mut trims, &*androids, &vm, start, 3801, 3900);
    assert_eq!(vm.trims(), 5);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 3901, 4000);
    assert_eq!(vm.trims(), 6);

    // The summary counts them by cause when a window opens.
    android.open_window(1);
    let lines = tick_seconds(&mut trims, &*androids, &vm, start, 4001, 4001);
    assert!(
        lines.iter().any(|line| line.contains(
            "(2 after the guest went into Doze, 1 after it gave memory \
                 back, 3 after a wake in Doze ended, 0 after it was frozen)"
        )),
        "{lines:?}"
    );
}

/// How many of `lines` are the line of a trim that ran for `cause`.
fn trims_of(lines: &[String], cause: &str) -> usize {
    lines
        .iter()
        .filter(|line| line.contains(&format!("idle VM trim: {cause}, emptying")))
        .count()
}

#[test]
fn nfr1_with_no_wake_the_idle_vm_trim_does_not_run() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Dozing, "vm-1");
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 10);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 11, 20);
    assert_eq!(vm.trims(), 1);

    // The guest sleeps in Doze for a day: no alarm, no push, so nothing ends and nothing runs,
    // whatever the VM holds.
    vm.set(400, 0);
    tick_seconds(&mut trims, &*androids, &vm, start, 21, 24 * 3600);
    assert_eq!(vm.trims(), 1);

    // A wake's end said while Android is not ready, or while its device is not in deep idle,
    // runs nothing either.
    let starting = FakeAndroid::new(SessionState::Starting, "vm-2");
    let androids = androids_of_one("bob", &starting);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 10);
    starting.wake_ended();
    tick_seconds(&mut trims, &*androids, &vm, start, 11, 100);
    starting.set_state(SessionState::Active);
    starting.wake_ended();
    tick_seconds(&mut trims, &*androids, &vm, start, 101, 600);
    assert_eq!(vm.trims(), 0);
}

#[test]
fn nfr1_wakes_while_a_window_is_open_run_no_idle_vm_trim() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Dozing, "vm-1");
    android.open_window(1);
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 10);

    // A window is open (minimized, so the device may doze): its wakes run nothing.
    android.deep_idle();
    android.wake_ended();
    tick_seconds(&mut trims, &*androids, &vm, start, 11, 600);
    android.wake_ended();
    tick_seconds(&mut trims, &*androids, &vm, start, 601, 1200);
    assert_eq!(vm.trims(), 0);

    // A wake that ends right before the window opens: the window wins, as it opened before the
    // thread woke.
    android.close_window(1);
    tick_seconds(&mut trims, &*androids, &vm, start, 1201, 1300);
    assert_eq!(vm.trims(), 0);
    android.wake_ended();
    android.open_window(2);
    tick_seconds(&mut trims, &*androids, &vm, start, 1301, 2000);
    assert_eq!(vm.trims(), 0);

    // And with the window closed again, the next wake's end is one trim.
    android.close_window(2);
    tick_seconds(&mut trims, &*androids, &vm, start, 2001, 2100);
    android.wake_ended();
    tick_seconds(&mut trims, &*androids, &vm, start, 2101, 2200);
    assert_eq!(vm.trims(), 1);
}

#[test]
fn nfr1_the_idle_vm_trim_waits_for_the_guest_to_settle_after_the_last_window_closes() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Active, "vm-1");
    android.open_window(1);
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 100);

    // The last window closes. The guest ends the app's processes and reclaims, and reports
    // it, before it dozes: that report is not a trim, since the guest is still giving back.
    android.close_window(1);
    tick_seconds(&mut trims, &*androids, &vm, start, 101, 105);
    android.gave_back(RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 106, 130);
    assert_eq!(vm.trims(), 0);

    // Its screen goes off and it dozes: the first trim.
    android.set_state(SessionState::Dozing);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 131, 131);
    assert_eq!(vm.trims(), 1);

    // A window opens minimized while the guest dozes: nothing while it is open.
    android.open_window(2);
    tick_seconds(&mut trims, &*androids, &vm, start, 140, 141);
    android.gave_back(RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 142, 200);
    assert_eq!(vm.trims(), 1);

    // It closes while the guest dozes: the closing alone is no trim, the guest's report that it
    // gave the app's memory back is.
    android.close_window(2);
    tick_seconds(&mut trims, &*androids, &vm, start, 201, 300);
    assert_eq!(vm.trims(), 1);
    android.gave_back(RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 301, 301);
    assert_eq!(vm.trims(), 2);
}

#[test]
fn nfr1_the_idle_vm_trim_stops_at_once_when_a_window_opens() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Dozing, "vm-1");
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 59);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 60, 60);
    assert_eq!(vm.trims(), 1);

    // An app opens at 90 s; the session is still Dozing for a moment (the screen comes on
    // after), but the window is what counts.
    android.open_window(5);
    let lines = tick_seconds(&mut trims, &*androids, &vm, start, 90, 90);
    assert_eq!(vm.trims(), 1);
    assert!(
        lines.iter().any(|line| line
            .starts_with("alice: idle VM trim: after the guest went into Doze, emptying")
            && line.contains("in the 30 s until an app window opened")),
        "{lines:?}"
    );

    // Whatever the guest says while the window is open, shown or minimized: never.
    android.gave_back(RECLAIM);
    android.maintenance();
    android.deep_idle();
    android.set_state(SessionState::Frozen);
    tick_seconds(&mut trims, &*androids, &vm, start, 91, 400);
    assert_eq!(vm.trims(), 1);

    // An Android whose window was open all along is never trimmed.
    let busy = FakeAndroid::new(SessionState::Dozing, "vm-2");
    busy.open_window(3);
    let androids = androids_of_one("bob", &busy);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 0);
    busy.deep_idle();
    busy.report(CALM);
    tick_seconds(&mut trims, &*androids, &vm, start, 1, 1200);
    assert_eq!(vm.trims(), 0);
}

#[test]
fn nfr1_the_idle_vm_trim_waits_while_android_is_not_ready() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Starting, "vm-1");
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();
    android.gave_back(RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 300);
    assert_eq!(vm.trims(), 0);

    // Ready with no window and dozing.
    android.set_state(SessionState::Dozing);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 301, 361);
    assert_eq!(vm.trims(), 1);

    // A guest whose agent is unreachable is not trimmed, whatever it reports.
    android.set_state(SessionState::Stalled);
    android.gave_back(RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 362, 600);
    assert_eq!(vm.trims(), 1);
}

#[test]
fn nfr1_each_idle_vm_trim_logs_its_working_set_and_page_file_writes() {
    let start = Instant::now();
    let vm = FakeVm::new(396, 154);
    vm.set(396, 1000);
    let mut trim = IdleVmTrim::new();
    trim.set_activity(VmActivity::Idle);
    assert!(trim.tick(at(start, 59), "vm", &vm).is_empty());
    trim.guest(GuestIdleEvent::DeepIdle(true));
    assert!(trim.tick(at(start, 60), "vm", &vm).is_empty());
    assert_eq!(vm.trims(), 1);
    let last = trim.last_trim().unwrap();
    assert_eq!(last.at, at(start, 60));
    assert_eq!(last.cause, TrimCause::Doze);
    assert_eq!(
        (last.before_kb, last.after_kb),
        (Some(396 * MIB), Some(154 * MIB))
    );

    // What the guest touched came back, and the host wrote to its page file meanwhile; then the
    // guest gave memory back.
    vm.set(262, 1180);
    trim.guest(GuestIdleEvent::MemoryReported {
        stall_percent: CALM,
        given_back: RECLAIM,
    });
    let lines = trim.tick(at(start, 120), "vm", &vm);
    assert_eq!(
        lines,
        [
            "idle VM trim: after the guest went into Doze, emptying the VM's working set took its \
             memory in RAM from 396 to 154 MiB; in the 60 s until the next trim, it came back to \
             262 MiB and the host wrote 180 MiB to its page file (counted for all of the host's \
             processes)"
        ]
    );
    assert_eq!(vm.trims(), 2);
    assert_eq!(
        trim.last_trim().unwrap().cause,
        TrimCause::GaveBack(RECLAIM)
    );

    // A window opens: the last trim's line, then the sum of the stretch.
    vm.set(300, 1200);
    trim.set_activity(VmActivity::WindowOpen);
    let lines = trim.tick(at(start, 150), "vm", &vm);
    assert_eq!(
        lines,
        [
            "idle VM trim: after the guest gave memory back (reclaim 40 MiB), emptying the VM's \
             working set took its memory in RAM from 262 to 154 MiB; in the 30 s until an app window opened, it \
             came back to 300 MiB and the host wrote 20 MiB to its page file (counted for all of \
             the host's processes)",
            "idle VM trim: 2 trims in 90 s with no app window open (1 after the guest went into \
             Doze, 1 after it gave memory back, 0 after a wake in Doze ended, 0 after it was \
             frozen); the host wrote 200 MiB to its page file meanwhile (counted for all of the \
             host's processes)",
        ]
    );
    // Nothing more until it is idle again and the guest settles.
    assert!(trim.tick(at(start, 400), "vm", &vm).is_empty());
    trim.set_activity(VmActivity::Idle);
    assert!(trim.tick(at(start, 500), "vm", &vm).is_empty());
    assert_eq!(vm.trims(), 2);
}

#[test]
fn nfr1_a_host_that_cannot_empty_a_working_set_says_so_once() {
    let start = Instant::now();
    let alice = FakeAndroid::new(SessionState::Dozing, "vm-1");
    let bob = FakeAndroid::new(SessionState::Dozing, "vm-2");
    let androids = androids(vec![
        ("alice", Arc::clone(&alice)),
        ("bob", Arc::clone(&bob)),
    ]);
    let vm = FakeVm::new(400, 150);
    vm.refuse(Some(EmptyRefused::Unsupported(
        "the operating system has no such call".into(),
    )));
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 10);
    alice.deep_idle();
    bob.deep_idle();
    let mut lines = tick_seconds(&mut trims, &*androids, &vm, start, 11, 600);
    alice.gave_back(RECLAIM);
    bob.gave_back(RECLAIM);
    lines.extend(tick_seconds(&mut trims, &*androids, &vm, start, 601, 1200));
    let said: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("this host cannot empty a VM's working set"))
        .collect();
    assert_eq!(said.len(), 1, "{lines:?}");
    assert!(said[0].contains("(the operating system has no such call)"));
    assert_eq!(vm.trims(), 0);
    assert_eq!(vm.tries(), 1);
    // The service's thread stops there.
    assert!(trims.unsupported());
}

#[test]
fn nfr1_a_failed_idle_vm_trim_is_logged_once_and_tried_again_the_next_time_the_guest_settles() {
    let start = Instant::now();
    let vm = FakeVm::new(400, 150);
    vm.refuse(Some(EmptyRefused::Failed("access denied".into())));
    let mut trim = IdleVmTrim::new();
    trim.set_activity(VmActivity::Idle);
    trim.guest(GuestIdleEvent::DeepIdle(true));
    let mut lines = Vec::new();
    for second in 0..=180 {
        lines.extend(trim.tick(at(start, second), "vm", &vm));
    }
    assert_eq!(
        lines,
        ["idle VM trim: emptying the VM's working set failed (access denied); it is tried again \
          the next time the guest settles while no app window is open, and the summary counts \
          the failures"]
    );
    // Not tried again on a timer.
    assert_eq!(vm.tries(), 1);

    // The guest settles again: tried, and it fails quietly this time.
    trim.guest(GuestIdleEvent::MemoryReported {
        stall_percent: CALM,
        given_back: RECLAIM,
    });
    assert!(trim.tick(at(start, 200), "vm", &vm).is_empty());
    assert_eq!(vm.tries(), 2);

    // It works on the next settling, and only then.
    vm.refuse(None);
    for second in 201..=400 {
        trim.tick(at(start, second), "vm", &vm);
    }
    assert_eq!(vm.trims(), 0);
    trim.guest(GuestIdleEvent::MemoryReported {
        stall_percent: CALM,
        given_back: RECLAIM,
    });
    trim.tick(at(start, 401), "vm", &vm);
    assert_eq!(vm.trims(), 1);
}

#[test]
fn nfr1_a_vm_that_stops_gets_the_line_of_its_last_trim() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Dozing, "vm-1");
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 150);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 59);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 60, 60);
    assert_eq!(vm.trims(), 1);
    android.set_state(SessionState::Stopped);
    let lines = tick_seconds(&mut trims, &*androids, &vm, start, 70, 70);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("until Android left its idle state")),
        "{lines:?}"
    );
    android.gave_back(RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 71, 400);
    assert_eq!(vm.trims(), 1);
}

/// What the guest said before one trim of the recorded stretch.
#[derive(Clone, Copy)]
enum Word {
    Doze,
    /// Reports that gave nothing back: tasks began to wait on memory and ceased to.
    Nothing,
    Gave(GivenBack),
    WakeEnded,
}

/// The idle stretch of 1.1.1-dev.90 on the owner's PC that emptied the VM 27 times in 470 s:
/// what the guest said before each trim, the seconds until the next one, and what the VM held
/// by then, in MiB. The service's log gives the times and the sizes; what gave memory back, and
/// how much, is from the guest's own log of the same stretch. At six of the trims that log has
/// nothing that gave any back.
const RECORDED: [(Word, u64, u64); 27] = [
    (Word::Doze, 26, 1253),
    (Word::Nothing, 0, 194),
    (Word::Gave(paged_out(9 * MIB)), 26, 1111),
    (Word::Nothing, 17, 367),
    (Word::Gave(paged_out(2 * MIB)), 4, 150),
    (Word::Gave(paged_out(13 * MIB)), 1, 255),
    (Word::Gave(paged_out(7 * MIB)), 1, 158),
    (Word::Gave(reclaimed(634 * MIB)), 7, 183),
    (Word::Gave(paged_out(MIB)), 2, 179),
    (Word::Gave(paged_out(3 * MIB)), 24, 191),
    (Word::Gave(paged_out(6 * MIB)), 6, 259),
    (Word::Nothing, 8, 279),
    (Word::Gave(paged_out(3 * MIB)), 10, 249),
    (Word::Nothing, 0, 65),
    (Word::Nothing, 1, 361),
    (Word::Gave(reclaimed(411 * MIB)), 22, 430),
    (Word::Nothing, 39, 409),
    (Word::Gave(reclaimed(292 * MIB)), 5, 108),
    (Word::WakeEnded, 6, 180),
    (Word::Gave(written_back(14 * MIB)), 30, 168),
    (Word::Gave(written_back(11 * MIB)), 28, 265),
    (Word::Gave(written_back(11 * MIB)), 28, 215),
    (Word::Gave(written_back(8)), 21, 870),
    (Word::Gave(reclaimed(462 * MIB)), 59, 1357),
    (Word::Gave(reclaimed(464 * MIB)), 65, 639),
    (Word::WakeEnded, 14, 638),
    (Word::Gave(paged_out(47 * MIB)), 9, 41),
];

/// Plays `words` as the recorded stretch went, and says at which of them the VM was emptied, and
/// what the log said once a window opened after it.
fn replay(words: &[(Word, u64, u64)]) -> (Vec<usize>, Vec<String>) {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Dozing, "vm-1");
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(3102, 10);
    let mut trims = IdleVmTrims::new();
    let mut lines = trims.tick(&*androids, &vm, start);
    let (mut second, mut trimmed_at) = (0, Vec::new());
    for (index, (word, gap, came_back)) in words.iter().enumerate() {
        match word {
            Word::Doze => android.deep_idle(),
            Word::WakeEnded => android.wake_ended(),
            Word::Gave(given) => android.gave_back(*given),
            Word::Nothing => {
                android.report(JUST_STALLED);
                lines.extend(trims.tick(&*androids, &vm, at(start, second)));
                android.report(CALM);
            }
        }
        let before = vm.trims();
        lines.extend(trims.tick(&*androids, &vm, at(start, second)));
        if vm.trims() > before {
            trimmed_at.push(index);
        }
        // The guest reads back what the trim took.
        second += gap;
        vm.set(*came_back, 0);
    }
    android.open_window(1);
    lines.extend(trims.tick(&*androids, &vm, at(start, second)));
    (trimmed_at, lines)
}

#[test]
fn nfr1_the_recorded_idle_stretch_trims_only_after_memory_was_given_back() {
    let (trimmed_at, lines) = replay(&RECORDED);
    let gave_nothing: Vec<usize> = (0..RECORDED.len())
        .filter(|index| matches!(RECORDED[*index].0, Word::Nothing))
        .collect();
    let expected: Vec<usize> = (0..RECORDED.len())
        .filter(|index| !gave_nothing.contains(index))
        .collect();
    assert_eq!(trimmed_at, expected, "{lines:?}");
    assert_eq!(trimmed_at.len(), 21);
    // Each line says what gave memory back and how much.
    assert_eq!(
        trims_of(&lines, "after the guest gave memory back (reclaim 634 MiB)"),
        1,
        "{lines:?}"
    );
    assert_eq!(
        trims_of(
            &lines,
            "after the guest gave memory back (zram writeback 8 KiB)"
        ),
        1,
        "{lines:?}"
    );
    assert!(
        lines.last().unwrap().ends_with(
            "; 12 of the guest's memory reports said it gave nothing back and led to no trim"
        ),
        "{lines:?}"
    );
}

#[test]
fn nfr1_the_recorded_idle_stretch_with_nothing_given_back_trims_for_its_other_events_alone() {
    let words: Vec<(Word, u64, u64)> = RECORDED
        .iter()
        .map(|(word, gap, came_back)| match word {
            Word::Gave(_) => (Word::Nothing, *gap, *came_back),
            word => (*word, *gap, *came_back),
        })
        .collect();
    let (trimmed_at, lines) = replay(&words);
    let others: Vec<usize> = (0..RECORDED.len())
        .filter(|index| matches!(RECORDED[*index].0, Word::Doze | Word::WakeEnded))
        .collect();
    assert_eq!(trimmed_at, others, "{lines:?}");
}

#[test]
fn nfr1_what_a_trim_took_and_the_guest_read_back_never_leads_to_another_trim() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Dozing, "vm-1");
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 10);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 0);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 1, 1);
    assert_eq!(vm.trims(), 1);

    // The guest reads the pages back from the page file, and its tasks wait on memory for it:
    // the stall's report, reports while it lasts, and the one that says it is over. All it has
    // freed is nothing, so however often this goes round, nothing is emptied.
    for round in 0..1000 {
        vm.set(400, 0);
        let second = 2 + round * 10;
        for (later, stall) in [(0, JUST_STALLED), (2, STALLED), (4, CALM)] {
            android.report(stall);
            tick_seconds(
                &mut trims,
                &*androids,
                &vm,
                start,
                second + later,
                second + later,
            );
        }
    }
    assert_eq!(vm.trims(), 1);
}

#[test]
fn nfr1_memory_given_back_while_tasks_wait_on_memory_is_trimmed_for_once_they_do_not() {
    let start = Instant::now();
    let android = FakeAndroid::new(SessionState::Dozing, "vm-1");
    let androids = androids_of_one("alice", &android);
    let vm = FakeVm::new(400, 10);
    let mut trims = IdleVmTrims::new();
    tick_seconds(&mut trims, &*androids, &vm, start, 0, 0);
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 1, 1);
    assert_eq!(vm.trims(), 1);

    // An app ends and a reclaim runs while tasks wait on memory: not yet.
    android.report_of(STALLED, RECLAIM);
    android.report_of(STALLED, paged_out(5 * MIB));
    android.report(STALLED);
    tick_seconds(&mut trims, &*androids, &vm, start, 2, 60);
    assert_eq!(vm.trims(), 1);

    // They no longer do: one trim, for all of it.
    android.report(CALM);
    tick_seconds(&mut trims, &*androids, &vm, start, 61, 61);
    assert_eq!(vm.trims(), 2);
    android.report(CALM);
    tick_seconds(&mut trims, &*androids, &vm, start, 62, 200);
    assert_eq!(vm.trims(), 2);
    android.open_window(1);
    let lines = tick_seconds(&mut trims, &*androids, &vm, start, 201, 201);
    assert_eq!(
        trims_of(
            &lines,
            "after the guest gave memory back (reclaim 40 MiB, pageout 5 MiB)"
        ),
        1,
        "{lines:?}"
    );

    // What it gave back before a window opened, or before a maintenance window began, is
    // nothing to trim for after it.
    android.close_window(1);
    tick_seconds(&mut trims, &*androids, &vm, start, 202, 202);
    android.report_of(STALLED, RECLAIM);
    tick_seconds(&mut trims, &*androids, &vm, start, 203, 203);
    android.maintenance();
    android.deep_idle();
    tick_seconds(&mut trims, &*androids, &vm, start, 204, 204);
    assert_eq!(vm.trims(), 3);
    android.report(CALM);
    tick_seconds(&mut trims, &*androids, &vm, start, 205, 300);
    assert_eq!(vm.trims(), 3);
}
