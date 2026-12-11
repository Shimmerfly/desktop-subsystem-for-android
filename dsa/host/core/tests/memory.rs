//! A user's Android's memory from end to end: the guest's agent reports it on the control
//! channel, a real session keeps it, and `dsa memory` reads it through the local API with
//! the host processes beside it, all over the in-memory transports.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::host_api::{HostApiClient, HostApiService, PerUser, UserAndroid, UserAndroids};
use dsa_host_core::host_api_conformance::RunningService;
use dsa_host_core::memory::{
    held_line, snapshot_from_wire, snapshot_json, snapshot_to_wire, summary_lines,
    GooglePlayMemory, GuestMemory, GuestMemoryReport, HeldMemory, HostMemory, HostProcessMemory,
    HostRole, IdleTrim, MemorySnapshot, ProcessMemory,
};

fn pressure(total_mb: u64, available_mb: u64, stall: f64) -> memory_pressure::GuestPressure {
    memory_pressure::GuestPressure {
        mem_total_kb: total_mb * MIB,
        mem_available_kb: available_mb * MIB,
        stall_percent: stall,
    }
}

mod memory_pressure {
    pub use dsa_host_core::memory::GuestPressure;
}

#[test]
fn nfr2_the_vm_grows_when_the_guest_runs_short_up_to_its_maximum() {
    use dsa_host_core::memory::{GrowthAction, MemoryGrowth};
    let start = Instant::now();
    let mut growth = MemoryGrowth::new(3072, 6144);
    // Plenty free: nothing to do.
    assert_eq!(growth.on_pressure(&pressure(2900, 1500, 0.0), start), None);
    // Short, and its tasks stall on memory: grows to what it uses (2600 MiB) plus a third
    // again, in whole 128 MiB blocks.
    assert_eq!(
        growth.on_pressure(&pressure(2900, 300, 12.0), start),
        Some(GrowthAction::Resize(3584))
    );
    growth.applied();
    // The guest sees it; still short a while later: grows on, to the maximum and no further.
    let mut later = start;
    for (total, grown) in [(3400, 4224), (4100, 5120), (4900, 6144)] {
        later += Duration::from_secs(6);
        assert_eq!(
            growth.on_pressure(&pressure(total, 300, 20.0), later),
            Some(GrowthAction::Resize(grown))
        );
        growth.applied();
    }
    let later = later + Duration::from_secs(6);
    assert_eq!(growth.on_pressure(&pressure(5900, 300, 20.0), later), None);
    assert_eq!(growth.current_mb(), 6144);
}

#[test]
fn nfr2_the_vm_grows_only_as_far_as_the_guest_needs_since_added_memory_keeps_its_page_records() {
    use dsa_host_core::memory::{GrowthAction, MemoryGrowth};
    let start = Instant::now();
    let mut growth = MemoryGrowth::new(2048, 29042);
    // As on the owner's PC: Android had grown to 2560 MiB (2483 MiB after the kernel's own)
    // and ran short with 509 MiB available. Half the size again took it to 3840 MiB; what it
    // uses plus 768 MiB of headroom, and at least 512 MiB more, is 3072 MiB.
    assert_eq!(
        growth.on_pressure(&pressure(1950, 450, 12.0), start),
        Some(GrowthAction::Resize(2560))
    );
    growth.applied();
    let t = start + Duration::from_secs(6);
    // 2.7% stalled is a guest that reclaim and zram keep up with: it keeps its size.
    assert!(!matches!(
        growth.on_pressure(&pressure(2483, 509, 2.7), t),
        Some(GrowthAction::Resize(_))
    ));
    // Once its tasks wait on memory, it grows by what it needs, not by half its size.
    assert_eq!(
        growth.on_pressure(&pressure(2483, 509, 12.0), t),
        Some(GrowthAction::Resize(3072))
    );
    growth.applied();
    // A guest that uses almost all of it grows by about a third again.
    let t = t + Duration::from_secs(6);
    assert_eq!(
        growth.on_pressure(&pressure(2995, 100, 30.0), t),
        Some(GrowthAction::Resize(3968))
    );
}

/// The guest of a 1536 MiB VM: 62 MiB of it the kernel keeps for itself from boot.
const BOOT_TOTAL_MB: u64 = 1536 - 62;

#[test]
fn nfr2_a_boot_burst_that_reclaim_and_zram_absorb_does_not_grow_the_vm() {
    use dsa_host_core::memory::{GrowthAction, MemoryGrowth};
    // dev.39 on the owner's PC, no app open (check-dev39/snap/host/dsa-hostd.log): the VM
    // started at 1536 MiB and grew three times in the first 45 s, on reports of 435 MiB
    // available with 0.0% stalled, 257 MiB with 3.4% and 385 MiB with 2.5%. Ten minutes later
    // Android used 487 MiB, and the 1536 MiB added kept 24 MiB of page structures for the rest
    // of the run. Not one of those reports had tasks waiting on memory long enough to matter.
    let start = Instant::now();
    let mut growth = MemoryGrowth::new(1536, 29042);
    let reports = [(435, 0.0), (257, 3.4), (385, 2.5), (300, 4.9), (420, 0.6)];
    let mut t = start;
    let mut said = Vec::new();
    for _ in 0..12 {
        for (available, stall) in reports {
            match growth.on_pressure(&pressure(BOOT_TOTAL_MB, available, stall), t) {
                None => {}
                Some(GrowthAction::Wait(line)) => said.push(line),
                other => panic!("{available} MiB available, {stall}% stalled: {other:?}"),
            }
            t += Duration::from_secs(2);
        }
    }
    assert_eq!(growth.current_mb(), 1536, "the VM keeps its start size");
    // It says why it does not grow, with the numbers, once for the stretch rather than at
    // every report.
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("435 MiB available"), "{}", said[0]);
    assert!(said[0].contains("0.0% stalled"), "{}", said[0]);
    assert!(said[0].contains("stays at 1536 MiB"), "{}", said[0]);
}

#[test]
fn nfr2_a_vm_held_at_its_size_says_so_once_a_stretch_and_every_five_minutes_while_it_lasts() {
    use dsa_host_core::memory::{GrowthAction, MemoryGrowth};
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);
    let mut growth = MemoryGrowth::new(1536, 29042);
    let short = || pressure(BOOT_TOTAL_MB, 450, 1.0);
    let calm = || pressure(BOOT_TOTAL_MB, 700, 0.0);
    let waits = |action: Option<GrowthAction>| matches!(action, Some(GrowthAction::Wait(_)));
    assert!(waits(growth.on_pressure(&short(), at(0))));
    assert!(!waits(growth.on_pressure(&short(), at(2))));
    // A new stretch within the minute is not said again; one after it is.
    assert!(!waits(growth.on_pressure(&calm(), at(10))));
    assert!(!waits(growth.on_pressure(&short(), at(20))));
    assert!(!waits(growth.on_pressure(&calm(), at(40))));
    assert!(waits(growth.on_pressure(&short(), at(70))));
    // A stretch that lasts is said again every five minutes.
    let mut said = 0;
    for s in (72..=670).step_by(2) {
        said += usize::from(waits(growth.on_pressure(&short(), at(s))));
    }
    assert_eq!(said, 2, "at 370 s and 670 s");
}

#[test]
fn nfr2_the_vm_grows_at_once_when_the_guests_tasks_stall_on_memory() {
    use dsa_host_core::memory::{GrowthAction, GrowthReason, MemoryGrowth};
    let start = Instant::now();
    let mut growth = MemoryGrowth::new(1536, 29042);
    // The same 435 MiB available, but tasks waited on memory 12% of the last 10 s: what it
    // uses (1039 MiB) plus 768 MiB of headroom is under the least step, 512 MiB.
    assert_eq!(
        growth.on_pressure(&pressure(BOOT_TOTAL_MB, 435, 12.0), start),
        Some(GrowthAction::Resize(2048))
    );
    assert_eq!(growth.last_reason(), Some(GrowthReason::Stalled));
    assert!(GrowthReason::Stalled.to_string().contains("10%"));
}

#[test]
fn nfr2_the_vm_grows_at_once_when_the_guest_is_nearly_out_of_memory() {
    use dsa_host_core::memory::{GrowthAction, GrowthReason, MemoryGrowth};
    let start = Instant::now();
    let mut growth = MemoryGrowth::new(1536, 29042);
    // Under 128 MiB available (a sixteenth of the guest, at least 128 MiB) with nothing stalled
    // yet: an app that is allocating fast gets the memory before lmkd ends anything.
    assert_eq!(
        growth.on_pressure(&pressure(BOOT_TOTAL_MB, 100, 0.0), start),
        Some(GrowthAction::Resize(2176))
    );
    assert_eq!(
        growth.last_reason(),
        Some(GrowthReason::NearlyOut { floor_mb: 128 })
    );
    // On a larger guest the floor is a sixteenth of it.
    let mut large = MemoryGrowth::new(4096, 29042);
    assert!(matches!(
        large.on_pressure(&pressure(4000, 240, 0.0), start),
        Some(GrowthAction::Resize(_))
    ));
    assert_eq!(
        large.last_reason(),
        Some(GrowthReason::NearlyOut { floor_mb: 250 })
    );
}

#[test]
fn nfr2_the_vm_grows_when_the_guest_stays_short_and_stalled_for_30_seconds() {
    use dsa_host_core::memory::{GrowthAction, GrowthReason, MemoryGrowth};
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);
    let mut growth = MemoryGrowth::new(1536, 29042);
    let strained = || pressure(BOOT_TOTAL_MB, 400, 6.0);
    let resized = |action: Option<GrowthAction>| matches!(action, Some(GrowthAction::Resize(_)));
    // Short with 6% stalled, as the guest reports it every 2 s while it is short.
    for s in (0..30).step_by(2) {
        assert!(!resized(growth.on_pressure(&strained(), at(s))), "{s} s");
    }
    // A report that finds it not short starts the count again.
    assert!(!resized(
        growth.on_pressure(&pressure(BOOT_TOTAL_MB, 700, 0.0), at(30))
    ));
    for s in (32..62).step_by(2) {
        assert!(!resized(growth.on_pressure(&strained(), at(s))), "{s} s");
    }
    // So does a report under 5% stalled.
    assert!(!resized(
        growth.on_pressure(&pressure(BOOT_TOTAL_MB, 400, 4.0), at(62))
    ));
    for s in (64..90).step_by(2) {
        assert!(!resized(growth.on_pressure(&strained(), at(s))), "{s} s");
    }
    // And a silence of more than 10 s, in which the guest said nothing of itself.
    for s in (102..132).step_by(2) {
        assert!(!resized(growth.on_pressure(&strained(), at(s))), "{s} s");
    }
    // 30 s on end short and stalled: it grows, by what it uses plus headroom (1074 + 768 MiB,
    // the least step 512 MiB).
    assert_eq!(
        growth.on_pressure(&strained(), at(132)),
        Some(GrowthAction::Resize(2048))
    );
    assert_eq!(
        growth.last_reason(),
        Some(GrowthReason::Sustained { secs: 30 })
    );
    growth.applied();
    // The next growth needs its own 30 s.
    let grown = || pressure(2048 - 62, 450, 6.0);
    for s in (138..162).step_by(2) {
        assert!(!resized(growth.on_pressure(&grown(), at(s))), "{s} s");
    }
    assert!(resized(growth.on_pressure(&grown(), at(168))));
}

#[test]
fn nfr2_the_vm_gives_memory_back_on_the_next_calm_report_but_not_below_its_base() {
    use dsa_host_core::memory::{GrowthAction, MemoryGrowth};
    let start = Instant::now();
    let mut growth = MemoryGrowth::new(3072, 16384);
    assert_eq!(
        growth.on_pressure(&pressure(2900, 100, 0.0), start),
        Some(GrowthAction::Resize(3840))
    );
    growth.applied();
    // Still settling right after the growth.
    let t = start + Duration::from_secs(2);
    assert_eq!(growth.on_pressure(&pressure(4400, 3000, 0.0), t), None);
    // The apps closed: the first calm report after the growth settled takes the memory
    // back, to what the guest uses plus headroom, here the base. No calm stretch to wait out.
    let t = start + Duration::from_secs(5);
    assert_eq!(
        growth.on_pressure(&pressure(4400, 3600, 0.0), t),
        Some(GrowthAction::Resize(3072))
    );
    let t = t + Duration::from_secs(5);
    assert_eq!(growth.on_pressure(&pressure(2900, 2000, 0.0), t), None);
}

#[test]
fn nfr2_growing_stops_when_added_memory_never_reaches_the_guest() {
    use dsa_host_core::memory::{GrowthAction, MemoryGrowth};
    let start = Instant::now();
    let mut growth = MemoryGrowth::new(3072, 16384);
    assert!(matches!(
        growth.on_pressure(&pressure(2900, 100, 0.0), start),
        Some(GrowthAction::Resize(_))
    ));
    growth.applied();
    let t = start + Duration::from_secs(31);
    assert!(matches!(
        growth.on_pressure(&pressure(2900, 100, 0.0), t),
        Some(GrowthAction::GiveUp(_))
    ));
    assert!(growth.stopped());
    assert_eq!(growth.on_pressure(&pressure(2900, 100, 0.0), t), None);
}

#[test]
fn nfr2_a_timed_out_shrink_is_retried_in_smaller_steps_until_the_vm_is_back_at_its_base() {
    use dsa_host_core::memory::{GrowthAction, MemoryGrowth};
    let start = Instant::now();
    let mut growth = MemoryGrowth::new(3072, 16384);
    assert_eq!(
        growth.on_pressure(&pressure(2900, 100, 0.0), start),
        Some(GrowthAction::Resize(3840))
    );
    growth.applied();
    // The apps closed: all 768 MiB is asked back at once, and Hyper-V times out.
    let t = start + Duration::from_secs(5);
    assert_eq!(
        growth.on_pressure(&pressure(4400, 3600, 0.0), t),
        Some(GrowthAction::Resize(3072))
    );
    growth.refused(t);
    assert_eq!(
        growth.current_mb(),
        3840,
        "the VM counts as still at its size"
    );
    assert!(!growth.stopped(), "a failure does not stop later resizes");
    assert_eq!(growth.retry_in(t), Some(Duration::from_secs(5)));
    // Nothing during the wait.
    let t = t + Duration::from_secs(2);
    assert_eq!(growth.on_pressure(&pressure(4400, 3600, 0.0), t), None);
    // Then half the step that failed (384 MiB, in whole 128 MiB blocks).
    let t = t + Duration::from_secs(3);
    assert_eq!(
        growth.on_pressure(&pressure(4100, 3300, 0.0), t),
        Some(GrowthAction::Resize(3456))
    );
    // It times out again: half again, after twice the wait.
    growth.refused(t);
    assert_eq!(growth.retry_in(t), Some(Duration::from_secs(10)));
    let t = t + Duration::from_secs(10);
    assert_eq!(
        growth.on_pressure(&pressure(4100, 3300, 0.0), t),
        Some(GrowthAction::Resize(3584))
    );
    growth.applied();
    // Each step that goes through lets the next double, down to the base.
    let t = t + Duration::from_secs(5);
    assert_eq!(
        growth.on_pressure(&pressure(3800, 3000, 0.0), t),
        Some(GrowthAction::Resize(3072))
    );
    growth.applied();
    assert_eq!(growth.current_mb(), 3072);
    // And it still grows when the guest runs short again.
    let t = t + Duration::from_secs(5);
    assert_eq!(
        growth.on_pressure(&pressure(2900, 100, 0.0), t),
        Some(GrowthAction::Resize(3840))
    );
}

#[test]
fn nfr2_a_refused_growth_is_retried_smaller_and_the_wait_never_passes_five_minutes() {
    use dsa_host_core::memory::{GrowthAction, MemoryGrowth};
    let start = Instant::now();
    let mut growth = MemoryGrowth::new(3072, 16384);
    let mut t = start;
    let mut asked = Vec::new();
    for _ in 0..12 {
        match growth.on_pressure(&pressure(2900, 100, 0.0), t) {
            Some(GrowthAction::Resize(mb)) => {
                asked.push(mb);
                growth.refused(t);
                assert_eq!(growth.current_mb(), 3072);
                let wait = growth.retry_in(t).expect("a wait after a failure");
                assert!(wait <= Duration::from_secs(300), "{wait:?}");
                t += wait;
            }
            other => panic!("expected another try, got {other:?}"),
        }
    }
    // Each try half the one before, down to the guest's 128 MiB blocks.
    assert_eq!(&asked[..5], &[3840, 3456, 3328, 3200, 3200]);
    assert!(asked[5..].iter().all(|&mb| mb == 3200), "{asked:?}");
    assert!(!growth.stopped());
}

#[test]
fn nfr2_the_vm_is_sized_to_the_host_less_what_the_host_keeps() {
    use dsa_host_core::memory::{automatic_vm_memory_mb, vm_memory_mb};
    // A tenth of a large host, at least 2 GiB of a small one.
    assert_eq!(automatic_vm_memory_mb(32768), 32768 - 3276);
    assert_eq!(automatic_vm_memory_mb(8192), 6144);
    // Never less than Android needs to boot.
    assert_eq!(automatic_vm_memory_mb(3072), 2048);
    // The user's limit wins, within what the host has.
    assert_eq!(vm_memory_mb(32768, 4096), 4096);
    assert_eq!(vm_memory_mb(8192, 65536), 8192);
    assert_eq!(vm_memory_mb(32768, 0), 32768 - 3276);
}

#[test]
fn nfr2_without_a_limit_the_vm_may_grow_to_half_the_host() {
    use dsa_host_core::memory::half_host_vm_memory_mb;
    // Half of any host, with no fixed ceiling.
    assert_eq!(half_host_vm_memory_mb(16384, 0), 8192);
    assert_eq!(half_host_vm_memory_mb(65536, 0), 32768);
    assert_eq!(half_host_vm_memory_mb(131072, 0), 65536);
    // Never less than Android needs to boot.
    assert_eq!(half_host_vm_memory_mb(2048, 0), 2048);
    // The user's limit wins, within what the host has.
    assert_eq!(half_host_vm_memory_mb(32768, 24576), 24576);
    assert_eq!(half_host_vm_memory_mb(8192, 65536), 8192);
}

#[test]
fn nfr1_a_give_back_logs_what_the_window_manager_still_holds() {
    let before = HeldMemory {
        working_set_kb: Some(119 * MIB),
        private_kb: Some(501 * MIB),
        gpu_local_kb: Some(300 * MIB),
        gpu_non_local_kb: None,
    };
    let after = HeldMemory {
        working_set_kb: Some(2 * MIB),
        private_kb: Some(420 * MIB),
        gpu_local_kb: Some(250 * MIB),
        gpu_non_local_kb: None,
    };
    assert_eq!(
        held_line(&before, &after),
        "working set 119 -> 2 MiB, private 501 -> 420 MiB, GPU memory 300 -> 250 MiB, \
         GPU-mapped system memory ? -> ? MiB"
    );
}
use dsa_host_core::session::{GuestLauncher, Session, SessionConfig, SessionState};
use dsa_host_core::tasks::{Task, TaskEvent};
use dsa_protocol::auth::BootSecret;
use dsa_protocol::control::{self, envelope::Body, Envelope, Role};
use dsa_protocol::handshake::{guest_connect, local_hello};
use dsa_transport::local;
use dsa_transport::memory;
use dsa_transport::{Connection, Connector};

const WAIT: Duration = Duration::from_secs(10);
const MIB: u64 = 1024;

#[derive(Clone, Default)]
struct Guest(Arc<dsa_host_core::host_api_conformance::Waited<Option<BootSecret>>>);

impl GuestLauncher for Guest {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        self.0.set(Some(secret.clone()));
        Ok(())
    }
    fn stop(&mut self, _timeout: Duration) -> Result<(), String> {
        self.0.set(None);
        Ok(())
    }
    fn vm_id(&self) -> Option<String> {
        Some("6a5f2a1e-0000-4000-8000-000000000001".into())
    }
}

/// The host side as a platform would measure it, recording what it was asked.
#[derive(Default)]
struct FakeHost {
    asked: Mutex<Vec<(String, Option<String>)>>,
}

impl HostMemory for FakeHost {
    fn processes(&self, user: &str, vm_id: Option<&str>) -> Vec<HostProcessMemory> {
        self.asked
            .lock()
            .unwrap()
            .push((user.to_string(), vm_id.map(str::to_string)));
        vec![
            host(HostRole::Vm, 4, 600),
            host(HostRole::WindowManager, 10, 120),
            host(HostRole::AppWindow, 11, 50),
            host(HostRole::AppWindow, 12, 50),
        ]
    }
}

fn host(role: HostRole, pid: u32, mib: u64) -> HostProcessMemory {
    HostProcessMemory {
        role,
        pid,
        working_set_kb: mib * MIB,
        private_kb: mib * MIB / 2,
        mapped_kb: 0,
        private_working_set_kb: None,
        section_kb: 0,
    }
}

fn report() -> control::GuestMemory {
    control::GuestMemory {
        mem_total_kb: 4096 * MIB,
        mem_free_kb: 2048 * MIB,
        mem_available_kb: 3000 * MIB,
        buffers_kb: 10 * MIB,
        cached_kb: 900 * MIB,
        anon_pages_kb: 700 * MIB,
        shmem_kb: 20 * MIB,
        slab_reclaimable_kb: 80 * MIB,
        swap_total_kb: 2048 * MIB,
        swap_free_kb: 1948 * MIB,
        zram_original_kb: 100 * MIB,
        zram_used_kb: 30 * MIB,
        total_pss_kb: 650 * MIB,
        swap_pss_kb: 300 * MIB,
        top_processes: vec![control::ProcessMemory {
            pid: 500,
            name: "system".into(),
            pss_kb: 180 * MIB,
            swap_pss_kb: MIB,
            ..Default::default()
        }],
        google_play_processes: 2,
        google_play_pss_kb: 135 * MIB,
        google_play_swap_pss_kb: 120 * MIB,
        slab_unreclaimable_kb: 60 * MIB,
        kernel_stack_kb: 10 * MIB,
        page_tables_kb: 20 * MIB,
        vmalloc_used_kb: 30 * MIB,
        percpu_kb: 2 * MIB,
        cma_total_kb: 0,
        hugetlb_kb: 0,
        mem_online_kb: 4200 * MIB,
        free_reported_kb: 2000 * MIB,
        reported_total_kb: 9000 * MIB,
        refaulted_total_kb: 300 * MIB,
        swap_cached_kb: 6 * MIB,
        memmap_kb: 75 * MIB,
        memmap_boot_kb: 64 * MIB,
    }
}

struct Setup {
    session: Arc<Session>,
    agent: Box<dyn Connection>,
    api: local::MemoryLocalConnector,
    host: Arc<FakeHost>,
    _service: RunningService,
}

fn setup() -> Setup {
    let guest = Guest::default();
    let (listener, mut control) = memory::pair();
    let session = Arc::new(Session::new(
        guest.clone(),
        Box::new(listener),
        ControlHandshake::new("dsa-host test", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    ));
    let (api_listener, api) = local::pair();
    let for_service = Arc::clone(&session);
    let host = Arc::new(FakeHost::default());
    let androids = Arc::new(PerUser::new(move |_: &str| {
        Ok(Arc::clone(&for_service) as Arc<dyn UserAndroid>)
    }));
    let service = HostApiService::new(androids, "test service")
        .with_host_memory(Arc::clone(&host) as Arc<dyn HostMemory>)
        .with_memory_wait(WAIT);
    let service = RunningService::start_service(Box::new(api_listener), service);
    session.start();
    let secret = guest
        .0
        .wait_for(WAIT, |secret| secret.clone())
        .expect("the guest was never started");
    let mut agent = control.connect(WAIT).expect("the agent connects");
    guest_connect(
        agent.as_mut(),
        &local_hello(Role::Guest, "dsa-guestd test"),
        &secret,
        WAIT,
    )
    .expect("the host accepts the agent");
    // The guest has finished booting and its agent has connected, as its daemon reports.
    agent
        .send(&dsa_protocol::encode(&dsa_protocol::control::Envelope {
            body: Some(dsa_protocol::control::envelope::Body::GuestBoot(
                dsa_protocol::control::GuestBoot {
                    boot_completed: true,
                    agent_connected: true,
                },
            )),
        }))
        .expect("the host takes the report");
    assert!(session.wait_for(SessionState::Active, WAIT));
    Setup {
        session,
        agent,
        api,
        host,
        _service: service,
    }
}

fn send(agent: &mut Box<dyn Connection>, body: Body) {
    agent
        .send(&dsa_protocol::encode(&Envelope { body: Some(body) }))
        .unwrap();
}

fn wait_for_report(session: &Session) -> GuestMemoryReport {
    wait_for_report_that(session, "the report never arrived", |_| true)
}

/// The guest's memory report once one that `wanted` takes has arrived, looking again at each
/// change the session says its memory report shows.
fn wait_for_report_that(
    session: &Session,
    what: &str,
    wanted: impl Fn(&GuestMemoryReport) -> bool,
) -> GuestMemoryReport {
    let changed = dsa_host_core::queue::Bell::new();
    session.ring_on_memory_change(&changed);
    let deadline = Instant::now() + WAIT;
    // Rung from before the first look, so a report after it is not missed.
    let mut seen = 0;
    let report = loop {
        if let Some(report) = session.guest_memory().filter(|report| wanted(report)) {
            break report;
        }
        assert!(Instant::now() < deadline, "{what}");
        changed.wait_until(&mut seen, Some(deadline));
    };
    // The session lets a closed bell go.
    changed.close();
    report
}

#[test]
fn nfr1_the_session_keeps_the_guests_last_memory_report_until_it_stops() {
    let mut setup = setup();
    assert_eq!(setup.session.guest_memory(), None);
    send(&mut setup.agent, Body::GuestMemory(report()));
    let kept = wait_for_report(&setup.session);
    assert_eq!(kept.memory, GuestMemory::from_control(report()));
    assert_eq!(kept.memory.top_processes[0].name, "system");

    setup.session.stop();
    assert!(setup.session.wait_for(SessionState::Stopped, WAIT));
    assert_eq!(setup.session.guest_memory(), None);
}

#[test]
fn nfr2_the_session_works_out_how_fast_memory_goes_back_from_two_reports() {
    let mut setup = setup();
    send(&mut setup.agent, Body::GuestMemory(report()));
    let first = wait_for_report(&setup.session);
    assert_eq!(
        first.memory.page_reporting.unwrap().reported_kb_per_minute,
        None
    );
    // A rate needs at least a second between the two reports.
    thread::sleep(Duration::from_millis(1100));
    let mut next = report();
    next.reported_total_kb += 60 * MIB;
    send(&mut setup.agent, Body::GuestMemory(next));
    let report = wait_for_report_that(
        &setup.session,
        "the second report never arrived",
        |report| {
            report
                .memory
                .page_reporting
                .as_ref()
                .is_some_and(|reporting| reporting.reported_kb_per_minute.is_some())
        },
    );
    let rate = report
        .memory
        .page_reporting
        .unwrap()
        .reported_kb_per_minute
        .unwrap();
    // 60 MiB in a bit over a second: at most 60 MiB a second, well above 0.
    assert!(rate > 0 && rate <= 3600 * MIB, "{rate}");
}

#[test]
fn nfr1_dsa_memory_asks_the_guest_and_shows_it_beside_the_host_processes() {
    let mut setup = setup();
    let api = &mut setup.api;
    let reader = thread::scope(|scope| {
        let reader = scope.spawn(|| {
            HostApiClient::connect(api, "test client", WAIT)
                .expect("connecting")
                .memory()
        });
        // The service asks the agent for a fresh report, which it answers. What else the
        // host tells a newly connected agent (whether app backups are on) comes on the same
        // channel, and is not what this test is about.
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "the service never asked for a report");
            let frame = setup.agent.recv(Some(left)).unwrap();
            let asked = dsa_protocol::decode(&frame).unwrap();
            if asked.body == Some(Body::RequestGuestMemory(control::RequestGuestMemory {})) {
                break;
            }
        }
        send(&mut setup.agent, Body::GuestMemory(report()));
        reader.join().unwrap()
    });
    let snapshot = reader.expect("the memory");
    let guest = snapshot.guest.as_ref().expect("the guest's report");
    assert_eq!(guest.memory, GuestMemory::from_control(report()));
    assert_eq!(snapshot.host.len(), 4);
    assert_eq!(snapshot.host_total_kb(), 820 * MIB);
    assert_eq!(
        setup.host.asked.lock().unwrap().as_slice(),
        [(
            "test".to_string(),
            Some("6a5f2a1e-0000-4000-8000-000000000001".to_string())
        )]
        .as_slice()
    );
}

fn snapshot() -> MemorySnapshot {
    MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: GuestMemory::from_control(report()),
            age: Duration::from_secs(42),
        }),
        host: vec![
            host(HostRole::Vm, 4, 600),
            host(HostRole::WindowManager, 10, 120),
            host(HostRole::Renderer, 13, 80),
            host(HostRole::AppWindow, 11, 50),
            host(HostRole::AppWindow, 12, 50),
        ],
    }
}

#[test]
fn nfr1_the_log_line_sums_the_host_and_says_where_the_guests_memory_goes() {
    assert_eq!(
        snapshot().summary_line(),
        "memory: host 900 MiB (vm 600, window manager 120, graphics renderer 80, 2 app windows \
         100, settings app 0, service 0); guest 2048/4096 MiB used, cache 910, apps 700, swap 100 (zram 30), processes 440 \
         MiB (350 resident, 90 compressed in zram), Google Play services 51 MiB (15 resident, 36 \
         compressed in zram), 42 s ago; free 2048 MiB, 2000 back on the host, 9000 reported since \
         boot"
    );
    let no_guest = MemorySnapshot {
        guest: None,
        host: vec![host(HostRole::Vm, 4, 600)],
    };
    assert_eq!(
        no_guest.summary_line(),
        "memory: host 600 MiB (vm 600, window manager 0, graphics renderer 0, 0 app windows 0, settings app 0, service 0); \
         guest has not reported"
    );
}

#[test]
fn nfr1_the_snapshot_crosses_the_local_api_unchanged() {
    let snapshot = snapshot();
    assert_eq!(snapshot_from_wire(snapshot_to_wire(&snapshot)), snapshot);
}

#[test]
fn nfr1_the_report_dsa_memory_prints_names_every_part() {
    let text = snapshot().to_string();
    for part in [
        "Host: 900 MiB in all",
        "vm",
        "window manager",
        "graphics renderer pid 13",
        "app window",
        "Android (42 s ago): 2048 of 4096 MiB in use",
        "page cache 900 MiB",
        "swap 100 of 2048 MiB used; zram holds 100 MiB in 30 MiB",
        "processes: 440 MiB (350 resident, 90 compressed in zram) in all (300 MiB swapped out \
         before compression)",
        "Google Play services: 51 MiB (15 resident, 36 compressed in zram) in 2 processes",
        "kernel and everything else 358 MiB",
        "unreclaimable slab 60, page tables 20, vmalloc 30 (kernel stacks 10 of it), per-CPU 2",
        "zram store 30, page structures of the mapped disks and of added memory 75, swap cache 6, \
         unaccounted (drivers, GPU and DMA buffers) 135 MiB",
        "reserved by the kernel at boot 104 MiB of 4200 MiB given (code, page structures, \
         swiotlb, pstore; the page structures made at boot 64 MiB)",
        "system",
    ] {
        assert!(text.contains(part), "{part:?} missing from:\n{text}");
    }
}

#[test]
fn nfr1_unaccounted_memory_leaves_out_what_the_kernel_names_elsewhere() {
    // 358 MiB besides the page cache, buffers, app memory and reclaimable slab.
    let guest = GuestMemory::from_control(report());
    assert_eq!(guest.other_kb(), 358 * MIB);
    // The guest kernel allocates thread stacks with vmalloc (VMAP_STACK), so VmallocUsed has
    // KernelStack in it already: taking both away took the stacks twice. The page structures
    // of the mapped disks and of added memory, and the swap cache, are named on lines of their
    // own: 358 - (60 slab + 20 page tables + 30 vmalloc + 2 per-CPU + 30 zram) - 75 - 6 = 135.
    assert_eq!(guest.unaccounted_kb(), 135 * MIB);

    // A guest that does not send the page structures or the swap cache (an older agent or a
    // kernel before 6.11): only the stacks are no longer taken twice.
    let mut older = report();
    older.swap_cached_kb = 0;
    older.memmap_kb = 0;
    older.memmap_boot_kb = 0;
    let older = GuestMemory::from_control(older);
    assert_eq!(older.unaccounted_kb(), 216 * MIB);
    let text = MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: older,
            age: Duration::from_secs(1),
        }),
        host: Vec::new(),
    }
    .to_string();
    assert!(text.contains("zram store 30, unaccounted"), "{text}");
    assert!(!text.contains("page structures made at boot"), "{text}");

    // A kernel whose stacks are not in vmalloc would show more stack than vmalloc: the
    // larger of the two is what both hold, never less than the stacks.
    let mut separate = report();
    separate.kernel_stack_kb = 40 * MIB;
    separate.vmalloc_used_kb = 30 * MIB;
    assert_eq!(
        GuestMemory::from_control(separate).unaccounted_kb(),
        125 * MIB
    );

    // The parts cross the local API and the JSON unchanged.
    let snapshot = snapshot();
    let back = snapshot_from_wire(snapshot_to_wire(&snapshot));
    let guest = &back.guest.as_ref().unwrap().memory;
    assert_eq!(guest.swap_cached_kb, 6 * MIB);
    assert_eq!(guest.kernel.memmap_kb, 75 * MIB);
    assert_eq!(guest.kernel.memmap_boot_kb, 64 * MIB);
    let json = dsa_host_core::memory::snapshot_json(&snapshot);
    assert_eq!(json["guest"]["swap_cached_kb"], 6 * MIB);
    assert_eq!(json["guest"]["kernel"]["memmap_kb"], 75 * MIB);
    assert_eq!(json["guest"]["kernel"]["memmap_boot_kb"], 64 * MIB);
    assert_eq!(json["guest"]["kernel"]["unaccounted_kb"], 135 * MIB);
}

#[test]
fn nfr2_dsa_memory_says_how_much_free_memory_is_back_on_the_host_and_how_fast_it_went() {
    let first = GuestMemory::from_control(report());
    let reporting = first.page_reporting.expect("the guest sent its counts");
    assert_eq!(reporting.free_reported_kb, 2000 * MIB);
    assert_eq!(
        reporting.reported_kb_per_minute, None,
        "no report before it"
    );
    // MemFree is 2048 MiB, 2000 of it back on the host.
    assert_eq!(first.free_not_reported_kb(), Some(48 * MIB));

    // Two minutes later 600 MiB more went back: 300 MiB a minute.
    let mut later = report();
    later.reported_total_kb += 600 * MIB;
    let later = GuestMemory::from_control(later).following(&first, Duration::from_secs(120));
    assert_eq!(
        later.page_reporting.unwrap().reported_kb_per_minute,
        Some(300 * MIB)
    );
    let text = MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: later.clone(),
            age: Duration::from_secs(1),
        }),
        host: Vec::new(),
    }
    .to_string();
    let line = "free page reporting: 2000 of 2048 MiB free is back on the host, 48 MiB not yet; \
                9600 MiB reported since boot (300 MiB a minute since the report before); 300 MiB \
                taken back in with a neighbour and reported again";
    assert!(text.contains(line), "{line:?} missing from:\n{text}");

    // A count lower than before's is a guest that restarted: no rate across the restart.
    let restarted = GuestMemory::from_control(report()).following(&later, Duration::from_secs(60));
    assert_eq!(
        restarted.page_reporting.unwrap().reported_kb_per_minute,
        None
    );

    // The rate crosses the local API.
    let snapshot = MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: later,
            age: Duration::from_secs(3),
        }),
        host: Vec::new(),
    };
    assert_eq!(snapshot_from_wire(snapshot_to_wire(&snapshot)), snapshot);
}

#[test]
fn nfr2_an_older_guest_without_reporting_counts_is_said_to_be_so() {
    let mut older = report();
    older.free_reported_kb = 0;
    older.reported_total_kb = 0;
    older.refaulted_total_kb = 0;
    let memory = GuestMemory::from_control(older);
    assert_eq!(memory.page_reporting, None);
    assert_eq!(memory.free_not_reported_kb(), None);
    let text = MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory,
            age: Duration::from_secs(1),
        }),
        host: Vec::new(),
    }
    .to_string();
    assert!(
        text.contains("free page reporting: Android does not say what it reported"),
        "{text}"
    );
}

#[test]
fn nfr2_swapped_out_memory_counts_at_the_size_zram_holds_it_in() {
    // The owner's PC, an hour after boot with Google Play and no window: Google Play services'
    // processes held 81 MiB of PSS, 74.6 MiB of it in zram, which compressed 3.14 to 1.
    let guest = GuestMemory {
        zram_original_kb: 314 * MIB,
        zram_used_kb: 100 * MIB,
        swap_total_kb: 2048 * MIB,
        swap_free_kb: 1734 * MIB,
        ..GuestMemory::default()
    };
    let gms = guest.share(81 * MIB, 74_600);
    assert_eq!(gms.resident_kb, 81 * MIB - 74_600);
    assert_eq!(gms.swapped_out_kb, 74_600);
    assert_eq!(gms.compressed_kb, Some(23_758));
    assert_eq!(gms.total_kb(), 8_344 + 23_758);
    // Never the swapped-out size itself: that is what made the guest look 2.7 times bigger.
    assert!(gms.total_kb() < 81 * MIB / 2);

    // zram never holds a page in more than its size, whatever its statistics say.
    let odd = GuestMemory {
        zram_original_kb: MIB,
        zram_used_kb: 2 * MIB,
        ..GuestMemory::default()
    };
    assert_eq!(odd.compressed_kb(512), Some(512));
    // Without the size zram stores, the swap in use from /proc/meminfo stands for it.
    let from_meminfo = GuestMemory {
        zram_used_kb: 100 * MIB,
        swap_total_kb: 2048 * MIB,
        swap_free_kb: 1748 * MIB,
        ..GuestMemory::default()
    };
    assert_eq!(from_meminfo.compressed_kb(300 * MIB), Some(100 * MIB));
}

#[test]
fn nfr2_a_guest_that_cannot_measure_zram_says_so_instead_of_counting_full_size() {
    let guest = GuestMemory {
        total_pss_kb: 200 * MIB,
        swap_pss_kb: 150 * MIB,
        ..GuestMemory::default()
    };
    let apps = guest.apps();
    assert_eq!(apps.resident_kb, 50 * MIB);
    assert_eq!(apps.compressed_kb, None);
    assert_eq!(apps.total_kb(), 50 * MIB);
    // Nothing swapped out needs no ratio.
    assert_eq!(guest.share(10 * MIB, 0).compressed_kb, Some(0));
    let snapshot = MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: guest,
            age: Duration::from_secs(1),
        }),
        host: Vec::new(),
    };
    let text = snapshot.to_string();
    assert!(
        text.contains("processes: 50 MiB (50 resident, ? compressed in zram)"),
        "{text}"
    );
    assert!(text.contains("Google Play services: not running"), "{text}");
}

#[test]
fn nfr2_a_swap_total_larger_than_the_pss_does_not_make_every_total_zero_resident() {
    // The owner's PC on v0.2.2: the agent summed each process's count of every page it had
    // swapped out, 781 MiB against 577 MiB of PSS, and `dsa memory` printed "0 resident" for
    // every total while the Play Store alone had 38 MiB resident.
    let process = |pid, name: &str, pss_kb, swap_pss_kb, google_play| ProcessMemory {
        pid,
        name: name.into(),
        pss_kb,
        swap_pss_kb,
        google_play,
        dax_pss_kb: 0,
    };
    let guest = GuestMemory {
        zram_original_kb: 432 * MIB,
        zram_used_kb: 146 * MIB,
        total_pss_kb: 577_420,
        swap_pss_kb: 781_252,
        top_processes: vec![
            process(5225, "com.android.vending", 169_087, 129_844, true),
            process(806, "system", 123_747, 96_488, false),
            process(3712, "com.google.android.gms", 109_468, 93_932, true),
            process(1347, "android.ext.services", 35_395, 61_008, false),
        ],
        google_play: Some(GooglePlayMemory {
            processes: 2,
            pss_kb: 278_555,
            swap_pss_kb: 322_556,
        }),
        ..GuestMemory::default()
    };
    let apps = guest.apps();
    assert_eq!(apps.swapped_out_kb, 129_844 + 96_488 + 93_932 + 35_395);
    assert_eq!(apps.resident_kb, 577_420 - apps.swapped_out_kb);
    assert!(apps.resident_kb > 0);
    let play = guest.google_play_share().unwrap();
    assert_eq!(play.swapped_out_kb, 129_844 + 93_932);
    assert_eq!(play.resident_kb, 278_555 - 129_844 - 93_932);
    // A consistent total is taken as the agent sends it.
    let consistent = GuestMemory {
        swap_pss_kb: 300_000,
        ..guest.clone()
    };
    assert_eq!(consistent.apps().swapped_out_kb, 300_000);
    let snapshot = MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: guest,
            age: Duration::from_secs(1),
        }),
        host: Vec::new(),
    };
    let text = snapshot.to_string();
    // The totals read as resident memory. One process can still be wholly swapped out: the
    // agent counted 61 MiB swapped of android.ext.services' 35 MiB, so its own row says
    // "0 resident", and rightly.
    for total in ["processes: ", "Google Play services: "] {
        let line = text
            .lines()
            .find(|line| line.trim_start().starts_with(total))
            .unwrap_or_else(|| panic!("no {total:?} line in {text}"));
        assert!(!line.contains("(0 resident"), "{text}");
    }
    assert!(text.contains("(38 resident, 43 compressed)"), "{text}");
}

#[test]
fn nfr2_google_play_services_has_a_line_of_its_own_that_crosses_the_local_api() {
    let snapshot = snapshot();
    let guest = &snapshot.guest.as_ref().unwrap().memory;
    let play = guest.google_play_share().unwrap();
    assert_eq!(play.resident_kb, 15 * MIB);
    assert_eq!(play.compressed_kb, Some(36 * MIB));
    let wire = snapshot_to_wire(&snapshot);
    let wired = wire.guest.as_ref().unwrap();
    assert_eq!(wired.google_play_processes, 2);
    assert_eq!(wired.google_play_pss_kb, 135 * MIB);
    assert_eq!(wired.google_play_swap_pss_kb, 120 * MIB);
    assert_eq!(wired.swap_pss_kb, 300 * MIB);
    assert_eq!(snapshot_from_wire(wire), snapshot);
    // A process of Google Play services among the largest is marked.
    let mut marked = report();
    marked.top_processes[0].google_play = true;
    let marked = MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: GuestMemory::from_control(marked),
            age: Duration::from_secs(1),
        }),
        host: Vec::new(),
    };
    assert!(marked.to_string().contains("system [Google Play services]"));
}

/// One user's running Android, as the service's log sees it.
struct OneUser(Arc<Session>);

impl UserAndroids for OneUser {
    fn android(&self, _user: &str) -> Result<Arc<dyn UserAndroid>, String> {
        Ok(Arc::clone(&self.0) as Arc<dyn UserAndroid>)
    }
    fn running(&self) -> Vec<(String, SessionState)> {
        vec![("S-1-5-21-7".to_string(), self.0.state())]
    }
    fn stop_all(&self, _timeout: Duration) -> Vec<(String, SessionState)> {
        Vec::new()
    }
}

#[test]
fn nfr1_the_service_logs_one_memory_line_for_each_running_android() {
    let mut setup = setup();
    send(&mut setup.agent, Body::GuestMemory(report()));
    wait_for_report(&setup.session);
    let host = FakeHost::default();
    let lines = summary_lines(&OneUser(Arc::clone(&setup.session)), &host);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with("S-1-5-21-7: memory: host 820 MiB (vm 600,"),
        "{}",
        lines[0]
    );
    assert!(
        lines[0].contains("guest 2048/4096 MiB used"),
        "{}",
        lines[0]
    );

    setup.session.stop();
    assert!(setup.session.wait_for(SessionState::Stopped, WAIT));
    assert!(summary_lines(&OneUser(Arc::clone(&setup.session)), &host).is_empty());
}

#[test]
fn nfr1_the_memory_log_ends_as_soon_as_the_service_stops() {
    let setup = setup();
    let stop = dsa_transport::Stop::new();
    stop.stop();
    // Already stopped: the loop returns at once instead of waiting for a report.
    dsa_host_core::memory::log_memory(
        &OneUser(Arc::clone(&setup.session)),
        &FakeHost::default(),
        "test",
        &stop,
        &dsa_host_core::queue::Bell::new(),
    );
    setup.session.stop();
    assert!(setup.session.wait_for(SessionState::Stopped, WAIT));
}

fn opened(task_id: i32) -> TaskEvent {
    TaskEvent::Updated(Task {
        task_id,
        ..Task::default()
    })
}

#[test]
fn nfr1_the_window_manager_gives_memory_back_once_every_window_is_minimized() {
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);
    let mut trim = IdleTrim::new(Duration::from_secs(30), start);
    trim.sync(&[opened(1)], at(0));
    assert!(!trim.due(at(100)));
    trim.windows_shown(false, at(100));
    assert!(!trim.due(at(110)));
    assert!(trim.due(at(130)));
    assert!(!trim.due(at(200)));
    // Shown again, then minimized again: a new idle stretch.
    trim.windows_shown(true, at(210));
    assert!(!trim.due(at(300)));
    trim.windows_shown(false, at(300));
    assert!(trim.due(at(330)));
}

#[test]
fn nfr1_a_shown_window_with_a_still_screen_gets_the_gpu_driver_trim_once_per_quiet_stretch() {
    use dsa_host_core::memory::QUIET_TRIM_DELAY;
    let start = Instant::now();
    let mut trim = IdleTrim::new(Duration::from_secs(30), start);
    // No window shown: the idle trim owns that case, not this one.
    assert!(!trim.quiet_due(QUIET_TRIM_DELAY));
    trim.sync(&[opened(1)], start);
    // Frames are arriving: nothing.
    assert!(!trim.quiet_due(Duration::from_secs(1)));
    // A still screen: once.
    assert!(trim.quiet_due(QUIET_TRIM_DELAY));
    assert!(!trim.quiet_due(QUIET_TRIM_DELAY * 2));
    // A frame starts a new quiet stretch.
    assert!(!trim.quiet_due(Duration::ZERO));
    assert!(trim.quiet_due(QUIET_TRIM_DELAY));
    // Minimized: not this trim's.
    trim.windows_shown(false, start);
    assert!(!trim.quiet_due(QUIET_TRIM_DELAY * 3));
}

#[test]
fn nfr1_a_window_that_opened_gets_one_give_back_once_its_start_has_settled() {
    use dsa_host_core::memory::SETTLED_TRIM_DELAY;
    let start = Instant::now();
    let mut trim = IdleTrim::new(Duration::from_secs(30), start);
    // No window: the idle give-back's case.
    assert!(!trim.settled_due(start + SETTLED_TRIM_DELAY));
    // FLO opens: nothing while its start runs (the splash, the first frames, the renderer
    // compiling its pipelines), then once.
    trim.task_event(Some(&opened(33)), start);
    let settled = start + SETTLED_TRIM_DELAY;
    assert!(!trim.settled_due(settled - Duration::from_secs(1)));
    assert!(trim.settled_due(settled));
    assert!(!trim.settled_due(settled + Duration::from_secs(60)));
    // Updates of the same window (its bounds, its title) start nothing new.
    trim.task_event(Some(&opened(33)), settled + Duration::from_secs(61));
    assert!(!trim.settled_due(settled + SETTLED_TRIM_DELAY * 4));
}

#[test]
fn nfr1_another_window_or_a_restore_settles_and_gives_back_again() {
    use dsa_host_core::memory::SETTLED_TRIM_DELAY;
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);
    let mut trim = IdleTrim::new(Duration::from_secs(30), start);
    trim.sync(&[opened(1)], at(0));
    assert!(trim.settled_due(at(0) + SETTLED_TRIM_DELAY));
    // A second app opens: its start settles, and the give-back comes again.
    trim.task_event(Some(&opened(2)), at(100));
    assert!(!trim.settled_due(at(101)));
    assert!(trim.settled_due(at(100) + SETTLED_TRIM_DELAY));
    // Minimized: not this give-back's; restored: the windows' memory comes back with their
    // frames, and settles again.
    trim.windows_shown(false, at(200));
    assert!(!trim.settled_due(at(200) + SETTLED_TRIM_DELAY));
    trim.windows_shown(true, at(300));
    assert!(!trim.settled_due(at(301)));
    assert!(trim.settled_due(at(300) + SETTLED_TRIM_DELAY));
    // A sync that brings a window not known before counts as one that opened.
    trim.sync(&[opened(1), opened(2), opened(3)], at(400));
    assert!(trim.settled_due(at(400) + SETTLED_TRIM_DELAY));
    // One that only confirms the windows there are does not.
    trim.sync(&[opened(1), opened(2), opened(3)], at(500));
    assert!(!trim.settled_due(at(500) + SETTLED_TRIM_DELAY));
    // The settle waits long enough for an app's start, short enough to be done well before
    // the three minutes a measurement takes.
    assert!(SETTLED_TRIM_DELAY >= Duration::from_secs(10));
    assert!(SETTLED_TRIM_DELAY <= Duration::from_secs(60));
}

#[test]
fn nfr2_the_window_manager_gives_memory_back_once_no_window_has_been_open_a_while() {
    let start = Instant::now();
    let delay = Duration::from_secs(30);
    let at = |s: u64| start + Duration::from_secs(s);
    let mut trim = IdleTrim::new(delay, start);
    // Idle from start-up: once, after the delay.
    assert!(!trim.due(at(10)));
    assert!(trim.due(at(30)));
    assert!(!trim.due(at(60)));

    trim.sync(&[opened(1), opened(2)], at(70));
    assert!(!trim.due(at(200)));
    trim.task_event(Some(&TaskEvent::Removed { task_id: 1 }), at(210));
    assert!(!trim.due(at(300)), "a window is still open");
    trim.task_event(Some(&TaskEvent::Removed { task_id: 2 }), at(310));
    assert!(!trim.due(at(320)));
    assert!(trim.due(at(340)));
    assert!(!trim.due(at(400)));

    // The service out of reach counts as no window.
    trim.task_event(Some(&opened(3)), at(410));
    trim.task_event(None, at(420));
    assert!(trim.due(at(450)));
}

/// The snapshot with the VM mapping its disks directly: 600 MiB resident, 450 of them pages
/// of the disk files.
fn mapped_snapshot() -> MemorySnapshot {
    let mut snapshot = snapshot();
    snapshot.host[0].mapped_kb = 450 * MIB;
    snapshot
}

#[test]
fn nfr1_the_log_line_tells_the_mapped_disk_pages_from_what_the_vm_holds() {
    let snapshot = mapped_snapshot();
    assert_eq!(snapshot.host_total_kb(), 900 * MIB);
    assert_eq!(snapshot.host_mapped_kb(), 450 * MIB);
    assert_eq!(snapshot.host_own_kb(), 450 * MIB);
    let line = snapshot.summary_line();
    assert!(
        line.starts_with(
            "memory: host 900 MiB (vm 600, window manager 120, graphics renderer 80, 2 app \
             windows 100, settings app 0, service 0); 450 MiB of the vm's are pages of the disk files it maps, which the \
             host drops without writing: 450 MiB without them; guest 2048/4096 MiB used"
        ),
        "{line}"
    );
}

#[test]
fn nfr1_dsa_memory_shows_the_mapped_disk_pages_apart_from_private_memory() {
    let text = mapped_snapshot().to_string();
    for part in [
        "Host: 900 MiB in all",
        "450 MiB without the 450 MiB of the disk files the VM maps",
        "600 MiB resident,      ? MiB private working set,    300 MiB committed, 450 MiB of it disk file pages",
    ] {
        assert!(text.contains(part), "{part:?} missing from:\n{text}");
    }
    // Without mapped disks the report is as before.
    let plain = snapshot().to_string();
    assert!(!plain.contains("disk files"), "{plain}");
}

#[test]
fn nfr1_the_mapped_disk_pages_cross_the_local_api() {
    let snapshot = mapped_snapshot();
    let wire = snapshot_to_wire(&snapshot);
    assert_eq!(wire.host[0].mapped_kb, 450 * MIB);
    assert_eq!(snapshot_from_wire(wire), snapshot);
    // A service that does not send them, and one whose counters disagreed for a moment.
    let mut wire = snapshot_to_wire(&snapshot);
    wire.host[0].mapped_kb = 0;
    assert_eq!(snapshot_from_wire(wire).host[0].mapped_kb, 0);
    let mut wire = snapshot_to_wire(&snapshot);
    wire.host[0].mapped_kb = 9000 * MIB;
    assert_eq!(snapshot_from_wire(wire).host[0].mapped_kb, 600 * MIB);
}

#[test]
fn nfr2_the_mapped_disk_pages_are_not_counted_as_free_memory_held() {
    // The guest holds 2152 MiB (as below); the VM's 2160 MiB resident plus 450 MiB of the disk
    // files it read are not memory it failed to return.
    let mut snapshot = mapped_snapshot();
    snapshot.host[0].working_set_kb = 2610 * MIB;
    assert_eq!(snapshot.vm_beyond_guest_kb(), Some(8 * MIB));
}

#[test]
fn nfr2_memory_the_kernel_reserved_at_boot_is_not_counted_as_free_memory_held() {
    // The guest uses 2048 MiB of its 4096 MiB total, and reserved 104 MiB of the 4200 MiB it
    // was given at boot: 2152 MiB the host cannot take back while the VM runs.
    let mut snapshot = snapshot();
    snapshot.host[0].working_set_kb = 2160 * MIB;
    assert_eq!(snapshot.vm_beyond_guest_kb(), Some(8 * MIB));
    // A VM that has returned every free page holds nothing beyond.
    snapshot.host[0].working_set_kb = 2152 * MIB;
    assert_eq!(snapshot.vm_beyond_guest_kb(), Some(0));
    // A guest that could not count what it was given still reports what it uses.
    let mut uncounted = report();
    uncounted.mem_online_kb = 0;
    snapshot.guest = Some(GuestMemoryReport {
        memory: GuestMemory::from_control(uncounted),
        age: Duration::ZERO,
    });
    assert_eq!(snapshot.vm_beyond_guest_kb(), Some(104 * MIB));
}

#[test]
fn nfr2_memory_given_is_the_vms_size_when_the_host_set_it_below_the_online_blocks() {
    // Hot-added and since ballooned back: the blocks stay online, the VM is smaller.
    // As on the owner's PC: grown to 3840 MiB, shrunk back to 2560 MiB, 2483 MiB in MemTotal.
    let mut grown = report();
    grown.mem_online_kb = 3840 * MIB;
    grown.mem_total_kb = 2483 * MIB;
    let memory = GuestMemory::from_control(grown);
    assert_eq!(memory.reserved_at_boot_kb(), Some(1357 * MIB));
    let given = memory.given(Some(2560));
    assert_eq!(given.kernel.mem_online_kb, 2560 * MIB);
    assert_eq!(given.reserved_at_boot_kb(), Some(77 * MIB));
    // Without a size from the host, or with more online than the VM was set to (memory
    // hot-added but not yet onlined), the guest's own count stands.
    assert_eq!(memory.given(None), memory);
    assert_eq!(memory.given(Some(8192)), memory);
}

#[test]
fn nfr3_the_idle_give_back_runs_on_an_event_and_not_again_without_one() {
    use dsa_host_core::memory::{IDLE_TRIM_DELAY, LET_GO_TRIM_DELAY};
    let start = Instant::now();
    let hours = |h: u64| start + Duration::from_secs(h * 3600);
    let mut trim = IdleTrim::new(IDLE_TRIM_DELAY, start);
    assert!(trim.due(start));
    // While Android dozes with no window shown, nothing makes it due again, however long the
    // stretch: the trim has no moment to wake for (once every five minutes, it gave back 13 MiB
    // of working set the next event faulted back in, and no commit).
    assert!(!trim.due(hours(1)));
    assert!(!trim.due(hours(24)));
    assert_eq!(trim.next_due(hours(24), Some(Duration::ZERO)), None);
    assert_eq!(trim.next_due(hours(24), None), None);

    // The host runs short of memory: one give-back, at the next look, and then none again.
    trim.memory_low();
    assert_eq!(trim.next_due(hours(25), None), Some(start));
    assert!(trim.due(hours(25)));
    assert!(!trim.due(hours(25)));
    assert_eq!(trim.next_due(hours(25), None), None);

    // Something large let go (a widget removed, a video decoder closed): what it freed goes
    // back once, a few seconds later.
    trim.let_go(hours(26));
    assert_eq!(
        trim.next_due(hours(26), None),
        Some(hours(26) + LET_GO_TRIM_DELAY)
    );
    assert!(trim.spare_due(hours(26) + LET_GO_TRIM_DELAY));
    assert!(!trim.spare_due(hours(27)));
    assert!(!trim.due(hours(27)));
    assert_eq!(trim.next_due(hours(27), None), None);

    // A window shown and closed starts a new idle stretch: its give-back comes at once.
    trim.sync(&[opened(1)], hours(28));
    assert!(!trim.due(hours(28)));
    trim.task_event(Some(&TaskEvent::Removed { task_id: 1 }), hours(29));
    assert!(trim.due(hours(29)));
    assert!(!trim.due(hours(30)));
}

#[test]
fn nfr2_shown_windows_give_back_spare_memory_when_the_host_runs_short() {
    use dsa_host_core::memory::IDLE_TRIM_DELAY;
    let start = Instant::now();
    let mut trim = IdleTrim::new(IDLE_TRIM_DELAY, start);
    trim.sync(&[opened(1)], start);
    assert!(!trim.spare_due(start));
    let low = start + Duration::from_secs(30);
    trim.memory_low();
    assert!(trim.next_due(low, None).is_some_and(|at| at <= low));
    assert!(trim.spare_due(low));
    assert!(!trim.spare_due(low + Duration::from_secs(1)));
}

#[test]
fn nfr2_the_window_manager_gives_memory_back_as_soon_as_no_window_is_open() {
    use dsa_host_core::memory::IDLE_TRIM_DELAY;
    let start = Instant::now();
    let mut trim = IdleTrim::new(IDLE_TRIM_DELAY, start);
    trim.sync(&[opened(1)], start);
    assert!(!trim.due(start));
    trim.task_event(Some(&TaskEvent::Removed { task_id: 1 }), start);
    // The trim's next check, a second later at most, gives it back.
    assert!(trim.due(start));
}

#[test]
fn nfr2_the_window_manager_gives_back_what_the_last_video_left_while_windows_stay_shown() {
    use dsa_host_core::memory::{IDLE_TRIM_DELAY, LET_GO_TRIM_DELAY};
    let start = Instant::now();
    let mut trim = IdleTrim::new(IDLE_TRIM_DELAY, start);
    trim.sync(&[opened(1), opened(2), opened(3)], start);
    // The windows animate (no quiet trim) while a video plays and then closes.
    assert!(!trim.spare_due(start));
    let closed = start + Duration::from_secs(60);
    trim.let_go(closed);
    assert!(!trim.spare_due(closed + LET_GO_TRIM_DELAY - Duration::from_secs(1)));
    assert!(trim.spare_due(closed + LET_GO_TRIM_DELAY));
    // Once only for each let-go.
    assert!(!trim.spare_due(closed + LET_GO_TRIM_DELAY + Duration::from_secs(1)));
    assert!(LET_GO_TRIM_DELAY <= Duration::from_secs(10));
}

#[test]
fn nfr3_shown_windows_give_back_on_an_event_and_never_because_time_passed() {
    use dsa_host_core::memory::{IDLE_TRIM_DELAY, LET_GO_TRIM_DELAY, SETTLED_TRIM_DELAY};
    let start = Instant::now();
    let hours = |h: u64| start + Duration::from_secs(h * 3600);
    let mut trim = IdleTrim::new(IDLE_TRIM_DELAY, start);
    assert!(trim.due(start));
    // Two windows open and keep drawing (no quiet trim); their start settles once.
    trim.sync(&[opened(1), opened(2)], start);
    assert!(!trim.spare_due(start));
    assert!(trim.settled_due(start + SETTLED_TRIM_DELAY));
    // Nothing lets go: no give-back, however long they stay shown, and no moment to wake for
    // (where the platform rings for a still screen). Once every five minutes, it woke the
    // window manager and gave back what the windows' next frames touched again.
    for h in [1, 2, 24] {
        assert!(!trim.spare_due(hours(h)), "hour {h}");
        assert!(!trim.due(hours(h)), "hour {h}");
    }
    assert_eq!(trim.next_due(hours(24), None), None);

    // A swapchain or a video decoder let go: one give-back, a few seconds later, then none.
    trim.let_go(hours(25));
    assert_eq!(
        trim.next_due(hours(25), None),
        Some(hours(25) + LET_GO_TRIM_DELAY)
    );
    assert!(!trim.spare_due(hours(25)));
    assert!(trim.spare_due(hours(25) + LET_GO_TRIM_DELAY));
    assert!(!trim.spare_due(hours(26)));
    assert_eq!(trim.next_due(hours(26), None), None);

    // The host runs short of memory: one give-back at the next look, then none.
    trim.memory_low();
    assert!(trim.spare_due(hours(27)));
    assert!(!trim.spare_due(hours(28)));

    // One of the windows closes while the other stays shown: what it held goes back once.
    trim.task_event(Some(&TaskEvent::Removed { task_id: 2 }), hours(29));
    assert_eq!(
        trim.next_due(hours(29), None),
        Some(hours(29) + LET_GO_TRIM_DELAY)
    );
    assert!(trim.spare_due(hours(29) + LET_GO_TRIM_DELAY));
    assert!(!trim.spare_due(hours(30)));
    assert_eq!(trim.next_due(hours(30), None), None);

    // A sync that no longer lists a window counts as its close.
    trim.sync(&[opened(1), opened(3)], hours(31));
    trim.sync(&[opened(1)], hours(32));
    assert!(trim.spare_due(hours(32) + LET_GO_TRIM_DELAY));
    assert!(!trim.spare_due(hours(33)));

    // The last window closes: the idle give-back takes it, once, with no second give-back.
    trim.task_event(Some(&TaskEvent::Removed { task_id: 1 }), hours(34));
    assert!(trim.due(hours(34)));
    assert!(!trim.spare_due(hours(34) + LET_GO_TRIM_DELAY));
    assert_eq!(trim.next_due(hours(35), None), None);
}

#[test]
fn nfr3_a_window_closed_while_every_window_is_minimized_gives_back_once() {
    use dsa_host_core::memory::{IDLE_TRIM_DELAY, LET_GO_TRIM_DELAY};
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);
    let mut trim = IdleTrim::new(IDLE_TRIM_DELAY, start);
    trim.sync(&[opened(1), opened(2)], at(0));
    trim.windows_shown(false, at(10));
    assert!(trim.due(at(10)));
    // The idle give-back ran already, so what the closed window held goes back on its own.
    trim.task_event(Some(&TaskEvent::Removed { task_id: 2 }), at(20));
    assert!(!trim.due(at(20)));
    assert!(trim.spare_due(at(20) + LET_GO_TRIM_DELAY));
    assert!(!trim.spare_due(at(60)));
    assert_eq!(trim.next_due(at(60), None), None);
}

#[test]
fn nfr2_with_no_window_shown_the_idle_give_back_takes_what_a_video_let_go() {
    use dsa_host_core::memory::{IDLE_TRIM_DELAY, LET_GO_TRIM_DELAY};
    let start = Instant::now();
    let mut trim = IdleTrim::new(IDLE_TRIM_DELAY, start);
    // Before the idle give-back has run, it takes it: no second give-back.
    trim.let_go(start);
    assert!(!trim.spare_due(start + LET_GO_TRIM_DELAY));
    assert!(trim.due(start + LET_GO_TRIM_DELAY));
    // After it ran, it does not come again by itself: the let-go gets its own.
    let later = start + Duration::from_secs(30);
    trim.let_go(later);
    assert!(trim.spare_due(later + LET_GO_TRIM_DELAY));
    assert!(!trim.spare_due(later + LET_GO_TRIM_DELAY * 2));
}

#[test]
fn nfr2_a_still_screen_gets_the_gpu_driver_trim_within_seconds() {
    use dsa_host_core::memory::QUIET_TRIM_DELAY;
    assert!(QUIET_TRIM_DELAY <= Duration::from_secs(5));
}

#[test]
fn nfr2_the_window_managers_committed_memory_is_broken_down_by_owner() {
    use dsa_host_core::memory::{committed_line, CommittedMemory};
    let committed = CommittedMemory {
        private_kb: Some(453 * MIB),
        walked_private_kb: 450 * MIB,
        process_heap_kb: 20 * MIB,
        other_heaps_kb: 30 * MIB,
        other_heaps: 4,
        gpu_mapped_kb: 100 * MIB,
        direct_kb: 300 * MIB,
        largest_private_kb: vec![64 * MIB, 3 * MIB / 2],
        own_live_kb: Some(12 * MIB),
        gpu_local_kb: Some(220 * MIB),
        gpu_non_local_kb: None,
        process_heap_use: None,
    };
    assert_eq!(
        committed_line(&committed),
        "committed memory by owner: private 453 MiB (450 found); default heap 20 (the window \
         manager's own allocations 12); 4 other heaps 30; GPU-mapped 100; allocated directly 300 \
         (largest allocations 64.0, 1.5 MiB); GPU memory 220 MiB, GPU-mapped system memory ? MiB"
    );
    let unknown = CommittedMemory::default();
    assert!(committed_line(&unknown).contains("(largest allocations none MiB)"));
}

#[test]
fn nfr1_the_default_heap_says_how_much_is_the_libraries_and_how_much_is_free() {
    use dsa_host_core::memory::{committed_line, heap_use_part, CommittedMemory, HeapUse};
    // The window manager on the owner's PC with FLO open: a default heap of 39 MiB of which
    // its own allocations were 8.
    let heap = HeapUse {
        busy_kb: 31 * MIB,
        free_kb: 8 * MIB,
    };
    let committed = CommittedMemory {
        private_kb: Some(49 * MIB),
        walked_private_kb: 35 * MIB,
        process_heap_kb: 39 * MIB,
        own_live_kb: Some(8 * MIB),
        process_heap_use: Some(heap),
        ..CommittedMemory::default()
    };
    assert!(
        committed_line(&committed).contains(
            "default heap 39 (the window manager's own allocations 8; handed out 31, of which 23 \
             to the libraries and drivers in the process; free but kept committed 8); "
        ),
        "{}",
        committed_line(&committed)
    );
    // Without its own count the rest is not guessed; without a walk nothing is added.
    assert!(heap_use_part(None, Some(&heap))
        .is_some_and(|part| part.contains("of which ? to the libraries")));
    assert_eq!(heap_use_part(Some(8 * MIB), None), None);
    // Its own allocations larger than what the walk found (they are counted at another moment)
    // never make a negative rest.
    assert!(heap_use_part(Some(40 * MIB), Some(&heap))
        .is_some_and(|part| part.contains("of which 0 to the libraries")));
}

#[test]
fn nfr1_the_gpu_counters_are_logged_beside_the_private_commit() {
    // Both diagnoses left open whether GPU-only allocations sit outside the private totals: on
    // an integrated GPU they are system memory either way. The line puts the GPU's own count of
    // each process beside its private commit, so one log answers it.
    use dsa_host_core::memory::{gpu_process_memory_line, GpuMemoryOf, GpuProcessMemory};
    let line = gpu_process_memory_line(&[
        GpuMemoryOf {
            name: "window manager",
            pid: 10,
            private_kb: Some(53 * MIB),
            gpu: Some(GpuProcessMemory {
                shared_kb: 45 * MIB,
                dedicated_kb: 0,
            }),
        },
        GpuMemoryOf {
            name: "graphics renderer",
            pid: 20,
            private_kb: Some(307 * MIB),
            gpu: Some(GpuProcessMemory {
                shared_kb: 112 * MIB,
                dedicated_kb: 3 * MIB,
            }),
        },
    ]);
    assert_eq!(
        line,
        "GPU memory beside the private commit (the GPU's own counters; private commit may leave \
         GPU-only memory out): window manager pid 10: private 53 MiB, GPU shared 45 MiB, GPU \
         dedicated 0 MiB; graphics renderer pid 20: private 307 MiB, GPU shared 112 MiB, GPU \
         dedicated 3 MiB"
    );
    // What could not be read shows as ?, and no process says so.
    let unknown = gpu_process_memory_line(&[GpuMemoryOf {
        name: "graphics renderer",
        pid: 20,
        private_kb: None,
        gpu: None,
    }]);
    assert!(
        unknown.ends_with(
            "graphics renderer pid 20: private ? MiB, GPU shared ? MiB, GPU dedicated ? MiB"
        ),
        "{unknown}"
    );
    assert!(gpu_process_memory_line(&[]).ends_with(": no process"));
}

#[test]
fn nfr1_the_renderers_gpu_memory_is_logged_by_whose_device_it_is_on() {
    use dsa_host_core::renderer::{renderer_owners_line, Allocations, RendererOwners};
    let at = |mib: u64, count: u32| Allocations {
        kb: mib * MIB,
        count,
    };
    let owners = RendererOwners {
        renderer: [at(300, 120), at(0, 0), at(159, 126)],
        guests: [at(104, 49), at(116, 56), at(0, 0)],
        guest_devices: 10,
        largest_guest_devices_kb: vec![60 * MIB, 40 * MIB, 20 * MIB, 0],
        ..Default::default()
    };
    assert_eq!(
        renderer_owners_line(&owners),
        "graphics renderer by owner: color buffers and window textures: GPU-only 300 MiB in \
         120, CPU-mapped 0 MiB in 0, imported 159 MiB in 126; 10 guest devices: GPU-only 104 \
         MiB in 49, CPU-mapped 116 MiB in 56, imported 0 MiB in 0 (the largest hold 60, 40, 20 \
         MiB)"
    );
    assert!(renderer_owners_line(&RendererOwners::default()).ends_with("(none holds any)"));
}

#[test]
fn nfr1_the_renderers_memory_beside_its_buffers_is_named_by_guest_process() {
    use dsa_host_core::renderer::{device_costs_line, parse_device_costs, DeviceCost};
    const MB: u64 = 1024 * 1024;
    // As the renderer lists it: FLO's device took 18 MiB of the driver's and its 40
    // pipelines 12 MiB more; SurfaceFlinger's start was not seen; a name with spaces is kept.
    let text = format!(
        "7\t3202\t1\t1\t{}\t40\t{}\t{}\tskplanet.musicmate\n\
         2\t507\t1\t0\t0\t12\t{}\t{}\t/system/bin/surfaceflinger\n\
         9\t0\t1\t1\t{}\t0\t-1048576\t0\t\n\
         not a line\n",
        18 * MB,
        12 * MB,
        9 * MB + MB / 10,
        3 * MB,
        7 * MB,
        2 * MB,
    );
    let costs = parse_device_costs(&text);
    assert_eq!(costs.len(), 3);
    assert_eq!(
        costs[0],
        DeviceCost {
            pid: 3202,
            name: "skplanet.musicmate".into(),
            devices: 1,
            start_growth: Some(18 * MB),
            pipelines: 40,
            pipeline_growth: 12 * MB as i64,
            allocated: 9 * MB + MB / 10,
        }
    );
    assert_eq!(costs[1].start_growth, None);
    assert_eq!(costs[2].pipeline_growth, -(MB as i64));
    let line = device_costs_line(&costs).expect("guest devices are named");
    assert!(
        line.starts_with(
            "what the guest processes' Vulkan devices cost beside their \
             allocations"
        ),
        "{line}"
    );
    // FLO costs the most and comes first; the total adds what each one grew, a give-back in
    // between counting as nothing.
    assert!(
        line.contains(
            ": 35.0 MiB in all; skplanet.musicmate (pid 3202): 1 device, +18.0 MiB to make it, \
             40 pipelines with +12.0 MiB, Vulkan allocations 9.1 MiB; "
        ),
        "{line}"
    );
    assert!(
        line.contains("/system/bin/surfaceflinger (pid 507): 1 device, +? MiB to make it"),
        "{line}"
    );
    assert!(
        line.contains(
            "an unnamed process: 1 device, +2.0 MiB to make it, 0 pipelines with -1.0 MiB"
        ),
        "{line}"
    );
    assert_eq!(device_costs_line(&[]), None);
}

#[test]
fn nfr1_the_renderers_give_back_says_what_it_gave() {
    use dsa_host_core::renderer::spare_given_back_line;
    const MB: u64 = 1024 * 1024;
    assert_eq!(
        spare_given_back_line(215 * MB, 190 * MB),
        "trimmed its command pool and compacted every heap; private memory \
         215.0 -> 190.0 MiB (25.0 MiB given back)"
    );
    // Grown meanwhile: nothing given back, never a negative.
    assert!(spare_given_back_line(100 * MB, 101 * MB).ends_with("(0.0 MiB given back)"));
    assert_eq!(
        spare_given_back_line(0, 0),
        "trimmed its command pool and compacted every heap"
    );
}

#[test]
fn nfr1_the_renderers_idle_memory_is_logged_by_owner() {
    use dsa_host_core::memory::FloorMemory;
    use dsa_host_core::renderer::{renderer_memory_line, RendererOwners};
    let floor = FloorMemory {
        private_kb: Some(84 * MIB),
        walked_private_kb: 70 * MIB,
        process_heap_kb: 30 * MIB,
        other_heaps: 3,
        gpu_mapped_kb: 20 * MIB,
        stacks_kb: 2 * MIB,
        stacks: 17,
        direct_kb: 18 * MIB,
        largest_private_kb: vec![16 * MIB, 5 * MIB / 2],
        module_data_kb: 14 * MIB,
        largest_modules: vec![
            ("igvk64.dll".into(), 11 * MIB),
            ("dsa-gfx.exe".into(), 3 * MIB / 2),
        ],
        process_heap_use: None,
    };
    let line = renderer_memory_line(None, &floor, 0, 0);
    assert_eq!(
        line,
        "graphics renderer committed memory by owner, idle, with no guest process and no task \
         window: private 84 MiB (70 found in private pages); default heap 30; 3 other heaps \
         among what was allocated directly; GPU-mapped 20; thread stacks 2 in 17; allocated \
         directly 18 (largest allocations 16.0, 2.5 MiB); module data 14 (igvk64.dll 11.0, \
         dsa-gfx.exe 1.5 MiB)"
    );
    // With guests or windows the same breakdown follows whose the GPU memory is.
    let busy = renderer_memory_line(Some(&RendererOwners::default()), &floor, 4, 1);
    assert!(busy.starts_with("graphics renderer by owner: "), "{busy}");
    assert!(
        busy.contains("; graphics renderer committed memory by owner, with 4 guest processes and 1 task windows: private 84 MiB"),
        "{busy}"
    );
    let unknown = renderer_memory_line(None, &FloorMemory::default(), 0, 0);
    assert!(unknown.contains("private ? MiB"), "{unknown}");
    assert!(unknown.contains("(largest allocations none MiB); module data 0 (none MiB)"));
    // The renderer's default heap walked: what gfxstream and the driver hold in it, and what it
    // keeps committed free.
    let walked = FloorMemory {
        process_heap_use: Some(dsa_host_core::memory::HeapUse {
            busy_kb: 20 * MIB,
            free_kb: 9 * MIB,
        }),
        ..floor
    };
    assert!(
        renderer_memory_line(None, &walked, 0, 0)
            .contains("default heap 30 (handed out 20, free but kept committed 9); 3 other heaps"),
        "{}",
        renderer_memory_line(None, &walked, 0, 0)
    );
}

#[test]
fn nfr5_the_renderers_memory_is_logged_under_its_own_process() {
    use dsa_host_core::memory::{HeldMemory, RendererMemory};
    use dsa_host_core::renderer::{renderer_line, RendererProcessMemory};
    let memory = RendererProcessMemory {
        process_id: 4242,
        held: HeldMemory {
            working_set_kb: Some(310 * MIB),
            private_kb: Some(290 * MIB),
            gpu_local_kb: None,
            gpu_non_local_kb: None,
        },
        counted: Some(RendererMemory {
            device_local_kb: 200 * MIB,
            device_local_count: 40,
            host_visible_kb: 96 * MIB,
            host_visible_count: 6,
            imported_kb: 0,
            imported_count: 0,
            largest_kb: 32 * MIB,
            guest_processes: 7,
        }),
    };
    assert_eq!(
        renderer_line(Some(&memory)),
        "graphics renderer (dsa-gfx, pid 4242): working set 310 MiB, private 290 MiB; GPU-only \
         200 MiB in 40, CPU-mapped 96 MiB in 6, imported 0 MiB in 0, largest 32 MiB, 7 guest \
         processes connected"
    );
    // The report the renderer sends carries all of it to the window manager.
    let carried = RendererProcessMemory::from_report(&memory.to_report(9));
    assert_eq!(carried, memory);
    // A renderer that cannot count says so rather than showing zeros, and one that does not
    // answer says that.
    let uncounted = RendererProcessMemory {
        counted: None,
        ..memory
    };
    assert!(renderer_line(Some(&uncounted)).contains("its GPU allocations: no count"));
    assert!(renderer_line(None).contains("not running or not answering"));
}

#[test]
fn nfr2_the_balloon_is_the_online_memory_beyond_the_vms_size() {
    let guest = GuestMemory {
        kernel: dsa_host_core::memory::KernelMemory {
            mem_online_kb: 4224 * MIB,
            ..Default::default()
        },
        ..GuestMemory::default()
    };
    let given = guest.given(Some(3584));
    assert_eq!(given.ballooned_kb, 640 * MIB);
    assert_eq!(given.kernel.mem_online_kb, 3584 * MIB);
    // No balloon when the VM is as big as the guest's blocks, or its size is unknown.
    assert_eq!(guest.given(Some(4224)).ballooned_kb, 0);
    assert_eq!(guest.given(None).ballooned_kb, 0);
}

#[test]
fn nfr1_the_vms_section_pages_are_counted_once_and_survive_the_local_api() {
    let mut vm = host(HostRole::Vm, 4, 2278);
    vm.mapped_kb = 115 * MIB;
    vm.section_kb = 200 * MIB;
    vm.private_working_set_kb = Some(1963 * MIB);
    let mut settings = host(HostRole::Settings, 40, 324);
    settings.private_working_set_kb = Some(250 * MIB);
    let snapshot = MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: GuestMemory {
                ballooned_kb: 640 * MIB,
                ..GuestMemory::default()
            },
            age: Duration::from_secs(3),
        }),
        host: vec![vm, settings, host(HostRole::Service, 2, 31)],
    };
    assert_eq!(snapshot.host_section_kb(), 200 * MIB);
    assert_eq!(snapshot.host_own_kb(), (2278 - 315 + 324 + 31) * MIB);
    assert_eq!(snapshot.host_private_working_set_kb(), Some(2213 * MIB));
    let back = snapshot_from_wire(snapshot_to_wire(&snapshot));
    assert_eq!(back, snapshot);
    let text = snapshot.to_string();
    assert!(text.contains("settings app"), "{text}");
    assert!(text.contains("service"), "{text}");
    assert!(
        text.contains("200 MiB of it graphics and video sections"),
        "{text}"
    );
    assert!(text.contains("2213 MiB private working sets"), "{text}");
    assert!(text.contains("balloon 640 MiB"), "{text}");
}

#[test]
fn nfr1_the_renderers_largest_guest_devices_are_named_and_their_imports_split() {
    use dsa_host_core::renderer::{renderer_owners_line, Allocations, GuestDevice, RendererOwners};
    let owners = RendererOwners {
        guest_devices: 2,
        largest_guest_devices_kb: vec![60 * MIB, 8 * MIB],
        largest_guest_devices: vec![
            GuestDevice {
                name: "com.google.android.youtube".to_string(),
                pid: 4321,
                kb: 60 * MIB,
                color_buffers: Allocations {
                    kb: 24 * MIB,
                    count: 6,
                },
                grants: Allocations {
                    kb: 30 * MIB,
                    count: 9,
                },
            },
            GuestDevice {
                kb: 8 * MIB,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let line = renderer_owners_line(&owners);
    assert!(
        line.ends_with(
            "(the largest: com.google.android.youtube (pid 4321) 60 MiB: color buffers 24 MiB \
             in 6, shared grants 30 MiB in 9; an unnamed process 8 MiB: color buffers 0 MiB in \
             0, shared grants 0 MiB in 0)"
        ),
        "{line}"
    );
}

#[test]
fn nfr2_memory_plan_matches_windows_sizing() {
    use dsa_host_core::memory::{growth_max_mb, memory_plan, start_mb, GrowthCeiling::*};
    const GIB: u64 = 1024;
    // The VM starts at 1.5 GiB whatever the limit, and grows to the computer less what it
    // keeps. A limit below the least a VM is given (2 GiB) is that least, so even then the VM
    // can grow by half a gibibyte past its start.
    for limit in [0, 1024, 1536, 2048, 4096, 8192] {
        assert_eq!(start_mb(limit), 1536, "limit {limit}");
    }
    let table: [(u32, u64, Option<u64>); 15] = [
        (0, 8 * GIB, Some(6144)),
        (0, 16 * GIB, Some(16 * GIB - 2048)),
        (0, 32 * GIB, Some(32 * GIB - 3276)),
        (1024, 8 * GIB, Some(2048)),
        (1024, 32 * GIB, Some(2048)),
        (2048, 16 * GIB, Some(2048)),
        (2048, 32 * GIB, Some(2048)),
        (4096, 8 * GIB, Some(4096)),
        (4096, 16 * GIB, Some(4096)),
        (4096, 32 * GIB, Some(4096)),
        (8192, 8 * GIB, Some(8192)),
        (8192, 16 * GIB, Some(8192)),
        (8192, 32 * GIB, Some(8192)),
        (0, 3 * GIB, Some(2048)),
        (16384, 8 * GIB, Some(8192)),
    ];
    for (limit, total, expected) in table {
        assert_eq!(
            growth_max_mb(limit, Some(total), HostLessReserve),
            expected,
            "limit {limit}, total {total}"
        );
        // A maximum that is not above the start is no growth.
        let plan = memory_plan(None, limit, Some(total), HostLessReserve);
        assert_eq!(plan.start_mb, 1536);
        assert_eq!(plan.max_mb, expected.filter(|max| *max > 1536));
        assert!(plan.max_mb.is_some(), "limit {limit}, total {total}");
    }
    // A fixed size in the configuration never grows, whatever the limit.
    let plan = memory_plan(Some(4096), 8192, Some(32 * GIB), HostLessReserve);
    assert_eq!((plan.start_mb, plan.max_mb), (4096, None));
}

#[test]
fn nfr2_half_host_ceiling_matches_macos_sizing() {
    use dsa_host_core::memory::{memory_plan, GrowthCeiling::HalfHost};
    let plan = |limit, total| {
        let plan = memory_plan(None, limit, Some(total), HalfHost);
        (plan.start_mb, plan.max_mb)
    };
    // No limit: the default start, growing to half the computer's memory.
    assert_eq!(plan(0, 16384), (1536, Some(8192)));
    assert_eq!(plan(0, 65536), (1536, Some(32768)));
    assert_eq!(plan(0, 8192), (1536, Some(4096)));
    // A limit is how far it grows, within what the computer has, even above half of it.
    assert_eq!(plan(6144, 32768), (1536, Some(6144)));
    assert_eq!(plan(24576, 32768), (1536, Some(24576)));
    assert_eq!(plan(2048, 32768), (1536, Some(2048)));
    let fixed = memory_plan(Some(4096), 0, Some(65536), HalfHost);
    assert_eq!((fixed.start_mb, fixed.max_mb), (4096, None));
}

#[test]
fn nfr2_unreadable_memory_keeps_the_start_size() {
    use dsa_host_core::memory::{growth_max_mb, memory_plan, GrowthCeiling::*};
    for ceiling in [HostLessReserve, HalfHost] {
        assert_eq!(growth_max_mb(0, None, ceiling), None);
        assert_eq!(growth_max_mb(8192, None, ceiling), None);
        let plan = memory_plan(None, 8192, None, ceiling);
        assert_eq!((plan.start_mb, plan.max_mb), (1536, None));
    }
}

#[test]
fn nfr2_the_sizing_line_names_the_user_the_start_the_limit_and_the_growth() {
    use dsa_host_core::memory::MemoryPlan;
    let grows = MemoryPlan {
        start_mb: 2048,
        max_mb: Some(6144),
    };
    assert_eq!(
        grows.describe("S-1-5-21", 0),
        "memory: S-1-5-21's Android starts with 2048 MiB and may grow to 6144 MiB (automatic)"
    );
    let stays = MemoryPlan {
        start_mb: 2048,
        max_mb: None,
    };
    assert_eq!(
        stays.describe("uid:1000", 2048),
        "memory: uid:1000's Android starts with 2048 MiB and may grow to its start \
         (their limit 2048 MiB)"
    );
}

#[test]
fn nfr2_failed_growth_keeps_the_start_size() {
    use dsa_host_core::memory::growth_failed_line;
    assert_eq!(
        growth_failed_line("the host refused", Some(2048)),
        "memory: the Android VM cannot grow on this computer (the host refused); it keeps the \
         2048 MiB it started with"
    );
    assert_eq!(
        growth_failed_line("the host refused", None),
        "memory: the Android VM cannot grow on this computer (the host refused); it keeps the \
         memory it started with"
    );
}

#[test]
fn nfr2_failed_growth_is_retried_next_boot() {
    use dsa_host_core::memory::{memory_plan, GrowthCeiling::HostLessReserve};
    // A failure is only logged: the next start is sized by the same plan as the one that failed.
    let before = memory_plan(None, 0, Some(16384), HostLessReserve);
    let _ = dsa_host_core::memory::growth_failed_line("the host refused", Some(2048));
    let after = memory_plan(None, 0, Some(16384), HostLessReserve);
    assert_eq!(before, after);
    assert!(after.max_mb.is_some());
}

#[test]
fn fr32_apps_see_the_start_size_of_a_vm_that_does_not_grow() {
    use dsa_host_core::memory::MemoryPlan;
    let fixed = MemoryPlan {
        start_mb: 4096,
        max_mb: None,
    };
    assert_eq!(fixed.grows_to_mb(), 4096);
    let growing = MemoryPlan {
        start_mb: 2048,
        max_mb: Some(14 * 1024),
    };
    assert_eq!(growing.grows_to_mb(), 14 * 1024);
}

#[test]
fn nfr1_each_process_line_says_how_much_of_it_is_the_system_disk_mapped_in_place() {
    // dev.40, one minute after Settings opened: system_server's 145 MiB held about 80 MiB of
    // code on the system disk, which the guest maps in place, so those pages are the host's
    // file cache and not the VM's memory.
    let mut control = report();
    control.top_processes = vec![
        control::ProcessMemory {
            pid: 655,
            name: "system".into(),
            pss_kb: 145 * MIB,
            dax_pss_kb: 80 * MIB,
            ..Default::default()
        },
        control::ProcessMemory {
            pid: 3433,
            name: "com.android.settings".into(),
            pss_kb: 50 * MIB,
            ..Default::default()
        },
    ];
    let snapshot = MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: GuestMemory::from_control(control),
            age: Duration::from_secs(1),
        }),
        host: Vec::new(),
    };
    let text = snapshot.to_string();
    let system = text
        .lines()
        .find(|line| line.contains("655    system"))
        .unwrap_or_else(|| panic!("no system line in {text}"));
    assert!(system.contains("80 of it system disk"), "{text}");
    let settings = text
        .lines()
        .find(|line| line.contains("com.android.settings"))
        .unwrap();
    assert!(!settings.contains("system disk"), "{text}");
    // Said once what "system disk" means.
    assert_eq!(
        text.matches("which are the host's file cache").count(),
        1,
        "{text}"
    );
    // It crosses the local API to `dsa memory` and goes into the JSON.
    let wire = snapshot_to_wire(&snapshot);
    assert_eq!(
        wire.guest.as_ref().unwrap().top_processes[0].dax_pss_kb,
        80 * MIB
    );
    assert_eq!(snapshot_from_wire(wire), snapshot);
    let json = snapshot_json(&snapshot);
    assert_eq!(
        json["guest"]["top_processes"][0]["dax_pss_kb"],
        serde_json::json!(80 * MIB)
    );
    // A guest that does not say has no such part.
    let without = MemorySnapshot {
        guest: Some(GuestMemoryReport {
            memory: GuestMemory::from_control(report()),
            age: Duration::from_secs(1),
        }),
        host: Vec::new(),
    }
    .to_string();
    assert!(!without.contains("system disk"), "{without}");
}

#[test]
fn nfr3_the_trim_knows_when_it_is_next_due_and_waits_for_nothing_else() {
    use dsa_host_core::memory::{LET_GO_TRIM_DELAY, QUIET_TRIM_DELAY, SETTLED_TRIM_DELAY};
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);
    let mut trim = IdleTrim::new(Duration::ZERO, start);
    // Idle from the start: due at once, and then not until something changes.
    assert_eq!(trim.next_due(start, Some(Duration::ZERO)), Some(start));
    assert!(trim.due(start));
    assert_eq!(trim.next_due(at(1), Some(Duration::ZERO)), None);

    // A window opens: nothing is due at once.
    trim.sync(&[opened(1)], at(10));
    assert!(!trim.spare_due(at(10)));
    // The earliest is a still screen, if no frame comes.
    assert_eq!(
        trim.next_due(at(10), Some(Duration::ZERO)),
        Some(at(10) + QUIET_TRIM_DELAY)
    );
    // Where an alarm rings once the screen has been still long enough, the still screen is
    // not a moment the trim wakes for: the settled trim is the earliest.
    assert_eq!(
        trim.next_due(at(10), None),
        Some(at(10) + SETTLED_TRIM_DELAY)
    );
    assert!(trim.quiet_due(QUIET_TRIM_DELAY));
    // The quiet stretch had its trim: only a frame starts the next, so no moment is known.
    assert!(trim.waits_for_a_frame());
    assert_eq!(
        trim.next_due(at(15), Some(QUIET_TRIM_DELAY)),
        Some(at(10) + SETTLED_TRIM_DELAY)
    );
    assert!(trim.settled_due(at(10) + SETTLED_TRIM_DELAY));
    // Settled and still: nothing is due until something changes, however long the window
    // stays shown.
    assert_eq!(trim.next_due(at(30), Some(Duration::from_secs(20))), None);

    // A video decoder let go: its memory goes a few seconds later.
    trim.let_go(at(40));
    assert_eq!(
        trim.next_due(at(40), Some(Duration::from_secs(30))),
        Some(at(40) + LET_GO_TRIM_DELAY)
    );
    assert!(trim.spare_due(at(40) + LET_GO_TRIM_DELAY));

    // A frame: a new quiet stretch, due when it has lasted.
    assert!(!trim.quiet_due(Duration::ZERO));
    assert!(!trim.waits_for_a_frame());
    assert_eq!(
        trim.next_due(at(46), Some(Duration::ZERO)),
        Some(at(46) + QUIET_TRIM_DELAY)
    );
}

#[test]
fn fr17_memory_page_total_is_the_sum_of_its_rows_without_the_settings_app() {
    let mut vm = host(HostRole::Vm, 4, 600);
    vm.mapped_kb = 200 * MIB;
    // Sections are counted by the renderer too, but the page's rows only take out the mapped
    // disk pages, so the page's total does the same.
    vm.section_kb = 50 * MIB;
    let snapshot = MemorySnapshot {
        guest: None,
        host: vec![
            vm,
            host(HostRole::WindowManager, 10, 28),
            host(HostRole::Renderer, 13, 28),
            host(HostRole::AppWindow, 11, 50),
            host(HostRole::Settings, 40, 209),
            host(HostRole::Service, 2, 31),
        ],
    };
    let rows: Vec<&HostProcessMemory> = snapshot
        .host
        .iter()
        .filter(|p| p.role.on_memory_page())
        .collect();
    assert!(rows.iter().all(|p| p.role != HostRole::Settings));
    assert!(rows.iter().any(|p| p.role == HostRole::Service));
    let rows_kb: u64 = rows.iter().map(|p| p.without_mapped_kb()).sum();
    assert_eq!(snapshot.memory_page_total_kb(), rows_kb);
    assert_eq!(rows_kb, (400 + 28 + 28 + 50 + 31) * MIB);
    // `dsa memory` itself still counts the whole of DSA, the settings app included.
    assert_eq!(
        snapshot.host_total_kb(),
        (600 + 28 + 28 + 50 + 209 + 31) * MIB
    );

    let json = snapshot_json(&snapshot);
    assert_eq!(json["memory_page_total_kb"], rows_kb);
    assert_eq!(json["host_total_kb"], snapshot.host_total_kb());
    let shown: u64 = json["host"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["on_memory_page"] == true)
        .map(|p| p["working_set_kb"].as_u64().unwrap() - p["mapped_kb"].as_u64().unwrap())
        .sum();
    assert_eq!(shown, rows_kb);
    assert_eq!(json["host"][4]["role"], "settings app");
    assert_eq!(json["host"][4]["on_memory_page"], false);
    assert_eq!(json["host"][5]["role"], "service");
    assert_eq!(json["host"][5]["on_memory_page"], true);
}

#[test]
fn fr17_every_host_role_is_placed_on_the_memory_page_or_left_out() {
    // The match names every role, so a new role fails to build here until the test says
    // where it goes on the page, and that has to agree with what the page does.
    fn placed(role: HostRole) -> bool {
        match role {
            HostRole::Vm => true,
            HostRole::WindowManager => true,
            HostRole::Renderer => true,
            HostRole::AppWindow => true,
            HostRole::Service => true,
            HostRole::Settings => false,
        }
    }
    for role in HostRole::ALL {
        assert_eq!(role.on_memory_page(), placed(role), "{}", role.name());
    }
    // Every role is in the list, once, in the order the processes are listed.
    let mut ranks: Vec<u8> = HostRole::ALL.iter().map(|r| r.rank()).collect();
    ranks.dedup();
    assert_eq!(ranks, (0..HostRole::ALL.len() as u8).collect::<Vec<_>>());
}

#[test]
fn nfr1_only_a_report_of_something_that_frees_memory_says_any_was_given_back() {
    use dsa_host_core::memory::GivenBack;
    use dsa_protocol::control::{GuestMemoryPressure, MemoryReportReason as Reason};
    let given = |reason: i32, given_back_kb: u64| {
        GivenBack::from_control(&GuestMemoryPressure {
            mem_total_kb: 2 * 1024 * 1024,
            mem_available_kb: 1024 * 1024,
            stall_centipercent: 0,
            reason,
            given_back_kb,
            stalled: false,
        })
    };
    for (reason, said) in [
        (Reason::Reclaim, "reclaim 9 MiB"),
        (Reason::AppExit, "ended apps 9 MiB"),
        (Reason::Pageout, "pageout 9 MiB"),
        (Reason::Writeback, "zram writeback 9 MiB"),
    ] {
        assert_eq!(given(reason as i32, 9 * 1024).to_string(), said);
        // It ran and freed nothing.
        assert!(given(reason as i32, 0).is_empty(), "{reason:?}");
    }
    // The rest free nothing, whatever they say, and so does a reason this host does not know.
    for reason in [
        Reason::Unspecified,
        Reason::Started,
        Reason::Stall,
        Reason::StallEnded,
    ] {
        assert!(given(reason as i32, 9 * 1024).is_empty(), "{reason:?}");
    }
    assert!(given(99, 9 * 1024).is_empty());

    let mut both = given(Reason::Pageout as i32, 700);
    both.add(given(Reason::Reclaim as i32, 634 * 1024));
    both.add(given(Reason::Pageout as i32, 200));
    assert_eq!(both.to_string(), "reclaim 634 MiB, pageout 900 KiB");
}
