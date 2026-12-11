//! When the daemon asks init to drop the guest's caches so free page reporting can hand the
//! memory back to the host.

use std::time::Duration;

use dsa_guest_channeld::reclaim::{
    MemInfo, Reason, ReclaimCounters, ReclaimPolicy, ReclaimReading, Reclaimer, RECLAIM_PROPERTY,
};
use dsa_guest_channeld::router::{Peer, Router};
use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{
    Envelope, HostMemory, ScreenState, TaskRemoved, TaskUpdated, TasksShown,
};

const MIB: u64 = 1024;

/// A guest of 4 GiB with `free` MiB free and `cached` MiB of page cache.
fn memory(free: u64, cached: u64) -> MemInfo {
    MemInfo {
        mem_total_kb: 4096 * MIB,
        mem_free_kb: free * MIB,
        cached_kb: cached * MIB,
        ..MemInfo::default()
    }
}

/// The policy the trim's behaviour is tested with: the defaults, with the page cache sizes these
/// tests were written for (a 256 MiB floor with tasks in use and without, 192 MiB for a shown
/// task, 64 for a minimized one). The default sizes have tests of their own.
fn sized() -> ReclaimPolicy {
    ReclaimPolicy {
        keep_cache_kb: 256 * MIB,
        idle_keep_cache_kb: 256 * MIB,
        task_cache_kb: 192 * MIB,
        minimized_task_cache_kb: 64 * MIB,
        ..ReclaimPolicy::default()
    }
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

#[test]
fn nfr2_meminfo_is_read_in_kib_and_shared_memory_is_not_droppable() {
    let info = MemInfo::parse(
        "MemTotal:        4015356 kB\nMemFree:          812444 kB\nBuffers:           10240 kB\n\
         Cached:          1503112 kB\nShmem:             20480 kB\nSReclaimable:      80000 kB\n\
         AnonPages:        700000 kB\n\
         HugePages_Total:       0\nnonsense\n",
    );
    assert_eq!(info.mem_total_kb, 4015356);
    assert_eq!(info.mem_free_kb, 812444);
    assert_eq!(info.droppable_kb(), 1503112 - 20480 + 10240 + 80000);
    assert_eq!(info.used_kb(), 4015356 - 812444);
    assert_eq!(info.anon_pages_kb, 700000);
    assert_eq!(info.reclaimable_kb(), info.droppable_kb() + 700000);
}

/// An idle guest whose cache is gone, holding `anon` MiB of anonymous memory.
fn anon_only(anon: u64) -> MemInfo {
    MemInfo {
        anon_pages_kb: anon * MIB,
        ..memory(3000, 0)
    }
}

#[test]
fn nfr1_minimized_tasks_do_not_hold_the_idle_reclaim_back() {
    let (to_host, _host) = dsa_guest_channeld::to_host::channel();
    let router = Router::new(to_host, |_| Err("no agent here".to_string()));
    router
        .from_guest(
            Peer(10),
            frame(Body::TaskUpdated(TaskUpdated {
                task_id: 1,
                package_name: "org.example.app".to_string(),
                ..Default::default()
            })),
        )
        .unwrap();
    assert_eq!(router.tasks_in_use(), 1);
    router.from_host(&frame(Body::ScreenState(ScreenState { on: false })));
    assert_eq!(router.tasks_in_use(), 0);
    assert_eq!(router.task_count(), 1);
    router.from_host(&frame(Body::ScreenState(ScreenState { on: true })));
    assert_eq!(router.tasks_in_use(), 1);
    // A host that connects again takes the screen to be on, and says so if it is not.
    router.from_host(&frame(Body::ScreenState(ScreenState { on: false })));
    router.host_connected();
    assert_eq!(router.tasks_in_use(), 1);
}

#[test]
fn nfr2_init_is_asked_through_a_vendor_property() {
    // Only vendor properties may be given a type in the image's vendor policy.
    assert!(RECLAIM_PROPERTY.starts_with("vendor."));
}

fn frame(body: Body) -> Vec<u8> {
    dsa_protocol::encode(&Envelope { body: Some(body) })
}

#[test]
fn nfr2_the_router_counts_the_open_tasks_the_reclaim_waits_for() {
    let (to_host, _host) = dsa_guest_channeld::to_host::channel();
    let router = Router::new(to_host, |_| Err("no agent here".to_string()));
    let agent = Peer(10);
    assert_eq!(router.task_count(), 0);
    for task_id in [1, 2] {
        router
            .from_guest(
                agent,
                frame(Body::TaskUpdated(TaskUpdated {
                    task_id,
                    package_name: format!("org.example.app{task_id}"),
                    ..Default::default()
                })),
            )
            .unwrap();
    }
    assert_eq!(router.task_count(), 2);
    router
        .from_guest(agent, frame(Body::TaskRemoved(TaskRemoved { task_id: 1 })))
        .unwrap();
    assert_eq!(router.task_count(), 1);
}

#[test]
fn nfr2_memory_pressure_is_read_from_the_some_line_and_unreadable_counts_as_busy() {
    use dsa_guest_channeld::reclaim::memory_pressure;
    let calm = "some avg10=0.50 avg60=0.20 avg300=0.10 total=1234\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
    let busy = "some avg10=7.25 avg60=1.00 avg300=0.10 total=1234\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
    assert!(!memory_pressure(calm, 5.0));
    assert!(memory_pressure(busy, 5.0));
    assert!(memory_pressure("", 5.0));
}

#[test]
fn nfr2_a_host_short_of_memory_gets_it_back_with_tasks_open_and_again_while_short() {
    let mut reclaimer = Reclaimer::new(sized());
    let cache = memory(2000, 600);
    // Tasks are open and cache is not most of memory: nothing is due on the guest's account.
    assert_eq!(reclaimer.decide_under(secs(0), 2, &cache, true), None);
    reclaimer.host_short(true);
    assert_eq!(
        reclaimer.decide_under(secs(30), 2, &cache, true),
        Some(Reason::HostShort)
    );
    // Not again at once, and not while nothing has come back: dropping the caches again
    // would only drop the open apps' working set, which they read straight back.
    assert_eq!(reclaimer.decide_under(secs(60), 2, &cache, true), None);
    assert_eq!(reclaimer.decide_under(secs(90), 2, &cache, true), None);
    assert_eq!(reclaimer.decide_under(secs(150), 2, &cache, true), None);
    // Once 64 MiB or more has come back since, again.
    let grown = memory(2000, 700);
    assert_eq!(
        reclaimer.decide_under(secs(180), 2, &grown, true),
        Some(Reason::HostShort)
    );
    // Once the host is no longer short, the guest keeps what it has.
    reclaimer.host_short(false);
    assert_eq!(reclaimer.decide_under(secs(300), 2, &grown, true), None);
    // A new shortage gets its reclaim at once.
    reclaimer.host_short(true);
    assert_eq!(
        reclaimer.decide_under(secs(360), 2, &grown, true),
        Some(Reason::HostShort)
    );
}

#[test]
fn nfr1_a_host_short_of_memory_waits_longer_while_the_idle_guest_reads_its_files_straight_back() {
    // The owner's PC, 1.1.1-dev.82, no app open, the host short of memory: a HostShort reclaim
    // every 61 s. Each dropped the page cache to 63-212 MiB, and within half a minute the
    // processes still running (system_server, Play services, the agent) had read their own
    // files back (framework.jar, services.jar, Play services' APK and odex), some 300 MiB, so
    // the next minute found it grown back and dropped it again: about 390 MiB read from the
    // disks in 52 s, where an idle guest left alone read 10 MiB in 61 s.
    let policy = ReclaimPolicy::default();
    assert_eq!(policy.host_short_gap, secs(60));
    let mut reclaimer = Reclaimer::new(policy);
    // The last app closed: its full reclaim starts the idle stretch.
    assert_eq!(
        reclaimer.app_closed(secs(0), 0, &memory(1800, 500)),
        Some(Reason::AppClosed)
    );
    reclaimer.host_short(true);
    let mut host_short = Vec::new();
    let mut idle = Vec::new();
    let mut last = 0;
    for t in (5..3600).step_by(5) {
        // Back near 300 MiB of page cache within 30 s of each full reclaim.
        let cached = if t - last >= 30 { 300 } else { 80 };
        match reclaimer.decide_under(secs(t), 0, &memory(2000, cached), false) {
            Some(Reason::HostShort) => {
                host_short.push(t);
                last = t;
            }
            Some(Reason::Idle) => {
                idle.push(t);
                last = t;
            }
            _ => {}
        }
    }
    // A minute after the closed app's reclaim, then twice as long each time the memory was back
    // before the wait ended, up to 24 minutes, as the idle reclaim's own repeats do: 9 full
    // reclaims in the hour, where the rule before ran 59, one a minute.
    assert_eq!(host_short, [60, 120, 240, 660, 1500, 3180]);
    assert_eq!(idle, [420, 1020, 2220]);
    assert_eq!(reclaimer.host_short_regrown_after(), Some(secs(30)));
    assert_eq!(reclaimer.host_short_wait(), secs(24 * 60));

    // A reclaim whose saving outlasts the wait keeps the wait at a minute, and so does a new
    // shortage. (Under pressure, so no working set trim runs between them.)
    let mut lasting = Reclaimer::new(policy);
    lasting.host_short(true);
    assert_eq!(
        lasting.decide_under(secs(0), 2, &memory(2000, 600), true),
        Some(Reason::HostShort)
    );
    for t in (5..120).step_by(5) {
        assert_eq!(
            lasting.decide_under(secs(t), 2, &memory(2000, 600), true),
            None,
            "{t} s"
        );
    }
    assert_eq!(
        lasting.decide_under(secs(120), 2, &memory(2000, 700), true),
        Some(Reason::HostShort)
    );
    assert_eq!(lasting.host_short_regrown_after(), Some(secs(120)));
    assert_eq!(lasting.host_short_wait(), secs(60));
    reclaimer.host_short(false);
    assert_eq!(reclaimer.host_short_wait(), secs(60));
}

#[test]
fn nfr1_what_the_apps_read_back_right_after_a_full_reclaim_does_not_raise_the_target() {
    // The owner's PC, v0.2.3: each cache drop for a host short of memory was followed by some
    // 400 MiB read back within seconds, which raised the target toward 1 GiB.
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.refaults(0);
    reclaimer.host_short(true);
    assert_eq!(
        reclaimer.decide_under(secs(30), 2, &memory(2000, 600), true),
        Some(Reason::HostShort)
    );
    for look in 1..=6 {
        reclaimer.refaults(look * 66 * MIB);
    }
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    // After half a minute, what comes back counts again.
    reclaimer.refaults(6 * 66 * MIB + 40 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 320 * MIB);
}

/// A policy that lets one task keep up to 1 GiB of page cache, as before the allowance for each
/// task was lowered, for the tests of how a working set learnt high comes back down.
fn wide() -> ReclaimPolicy {
    ReclaimPolicy {
        keep_cache_max_kb: 1024 * MIB,
        task_cache_kb: 768 * MIB,
        ..sized()
    }
}

#[test]
fn nfr1_a_working_set_learnt_high_comes_down_by_half_with_each_trim_nobody_reads_back() {
    let mut reclaimer = Reclaimer::new(wide());
    reclaimer.refaults(0);
    // A trim of 1000 MiB came straight back: the working set was 1 GiB, the most it may be.
    assert_eq!(
        reclaimer.decide_under(secs(60), 1, &memory(1000, 1256), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 1000);
    reclaimer.refaults(800 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 1024 * MIB);
    // The need passes: each trim no one reads back halves the way down to 256 MiB, at least
    // 64 MiB a step. A fixed 64 MiB a step would read 1024, 1024, 960, 896, 832, 768.
    let mut targets = Vec::new();
    let mut t = 60;
    for _ in 0..6 {
        for _ in 0..20 {
            reclaimer.refaults(800 * MIB);
        }
        let target = reclaimer.working_set_target_kb() / MIB;
        targets.push(target);
        t += 10;
        assert_eq!(
            reclaimer.decide_under(secs(t), 1, &memory(1000, target + 100), false),
            Some(Reason::Gradual)
        );
    }
    assert_eq!(targets, [1024, 1024, 640, 448, 352, 288]);
}

#[test]
fn nfr2_boot_time_refaults_do_not_raise_the_working_set_target() {
    use dsa_guest_channeld::reclaim::BOOT_SETTLE_LOOKS;
    // The owner's PC, 0.2.4-dev.9, no app open: the trims during and right after the boot were
    // read straight back (boot reads, compiling, Play services starting), the target rose to
    // 780 MiB within 20 s, and some 650 MiB of page cache stayed for good.
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.booted(false);
    reclaimer.refaults(0);
    assert!(!reclaimer.learns_working_set());
    assert_eq!(
        reclaimer.decide_under(secs(42), 0, &memory(2400, 946), false),
        Some(Reason::Idle)
    );
    let mut refaults = 0;
    for _ in 0..6 {
        refaults += 80 * MIB;
        reclaimer.refaults(refaults);
    }
    assert_eq!(
        reclaimer.decide_under(secs(72), 0, &memory(2400, 774), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 518);
    // All of it comes back, and more: the boot reading its files.
    for _ in 0..4 {
        refaults += 130 * MIB;
        reclaimer.refaults(refaults);
    }
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    // Booted, and still busy for minutes after: not the apps' working set either.
    reclaimer.booted(true);
    for _ in 0..BOOT_SETTLE_LOOKS {
        refaults += 60 * MIB;
        reclaimer.refaults(refaults);
        reclaimer.booted(true);
    }
    assert!(!reclaimer.learns_working_set());
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    // The cache those reads left goes back down to the floor.
    assert_eq!(
        reclaimer.decide_under(secs(300), 0, &memory(2400, 780), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 780 - 256);
    // The first quiet look ends the settling, and nothing the boot read is remembered.
    reclaimer.refaults(refaults);
    assert!(reclaimer.learns_working_set());
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
}

#[test]
fn nfr2_boot_settling_ends_after_five_minutes_however_busy_the_guest_stays() {
    use dsa_guest_channeld::reclaim::BOOT_SETTLE_MAX_LOOKS;
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.booted(false);
    reclaimer.refaults(0);
    reclaimer.booted(true);
    let mut refaults = 0;
    for _ in 0..BOOT_SETTLE_MAX_LOOKS - 1 {
        refaults += 60 * MIB;
        reclaimer.refaults(refaults);
    }
    assert!(!reclaimer.learns_working_set());
    refaults += 60 * MIB;
    reclaimer.refaults(refaults);
    assert!(reclaimer.learns_working_set());
}

/// A reclaimer past the boot whose one open app's trim of 500 MiB came back 400 MiB, followed
/// by one quiet look: its working set floor and target are 656 MiB.
fn learnt_high() -> Reclaimer {
    let mut reclaimer = Reclaimer::new(wide());
    reclaimer.refaults(0);
    assert_eq!(
        reclaimer.decide_under(secs(60), 1, &memory(1000, 756), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 500);
    reclaimer.refaults(400 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), (656 + 64) * MIB);
    reclaimer.refaults(400 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 656 * MIB);
    reclaimer
}

#[test]
fn nfr2_the_working_set_target_decays_while_nothing_is_read_back() {
    use dsa_guest_channeld::reclaim::WORKING_SET_DECAY_LOOKS;
    let mut reclaimer = learnt_high();
    // The cache stays just under the floor plus a trim's worth, so no trim runs to step the
    // floor down: before, it stayed at 656 MiB for good.
    let cache = memory(1000, 700);
    // The fixture's last look was the first quiet one.
    for _ in 0..WORKING_SET_DECAY_LOOKS - 2 {
        reclaimer.refaults(400 * MIB);
    }
    assert_eq!(reclaimer.working_set_target_kb(), 656 * MIB);
    assert_eq!(reclaimer.decide_under(secs(200), 1, &cache, false), None);
    // A quiet stretch halves the way back to 256 MiB, and the target follows.
    reclaimer.refaults(400 * MIB);
    for _ in 0..3 {
        reclaimer.refaults(400 * MIB);
    }
    assert_eq!(reclaimer.working_set_target_kb(), 456 * MIB);
    assert_eq!(
        reclaimer.decide_under(secs(220), 1, &cache, false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 700 - 456);
}

#[test]
fn nfr2_with_no_task_in_use_the_page_cache_trims_to_the_floor() {
    let mut reclaimer = learnt_high();
    // The last task closes: what was learnt for it goes at once.
    assert_eq!(
        reclaimer.decide_under(secs(100), 0, &memory(2000, 900), false),
        Some(Reason::Idle)
    );
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    // The system's background work keeps reading files back, long after the full reclaim.
    let mut refaults = 400 * MIB;
    for _ in 0..20 {
        refaults += 40 * MIB;
        reclaimer.refaults(refaults);
    }
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    // It neither raises the target nor holds the trim back.
    assert_eq!(
        reclaimer.decide_under(secs(200), 0, &memory(3000, 700), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 700 - 256);
    // What that trim took comes back. The target stays at the floor (no idle guest keeps more
    // than this policy's 256 MiB), but the next trim waits a minute rather than taking the same
    // files again on the next look.
    refaults += 300 * MIB;
    reclaimer.refaults(refaults);
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    assert_eq!(reclaimer.trim_backoff(), secs(60));
    assert_eq!(
        reclaimer.decide_under(secs(205), 0, &memory(3000, 600), false),
        None
    );
    assert_eq!(
        reclaimer.decide_under(secs(260), 0, &memory(3000, 600), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 600 - 256);
}

#[test]
fn nfr2_steady_use_refaults_still_raise_the_target_after_the_boot() {
    use dsa_guest_channeld::reclaim::BOOT_SETTLE_LOOKS;
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.booted(false);
    reclaimer.refaults(0);
    reclaimer.booted(true);
    for _ in 0..BOOT_SETTLE_LOOKS {
        reclaimer.refaults(0);
    }
    assert!(reclaimer.learns_working_set());
    // An app in use: a trim of 100 MiB, and 40 MiB of it read back on the next look.
    assert_eq!(
        reclaimer.decide_under(secs(200), 1, &memory(2600, 356), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 100);
    reclaimer.refaults(40 * MIB);
    // The floor is what the trim left plus what came back, and the look's refaults add a step.
    assert_eq!(reclaimer.working_set_target_kb(), (256 + 40 + 64) * MIB);
    assert_eq!(
        reclaimer.decide_under(secs(205), 1, &memory(2600, 400), false),
        None
    );
}

#[test]
fn nfr2_the_router_remembers_whether_the_host_is_short_of_memory() {
    let (to_host, _host) = dsa_guest_channeld::to_host::channel();
    let router = Router::new(to_host, |_| Err("no agent here".to_string()));
    assert!(!router.host_memory_low());
    router.from_host(&frame(Body::HostMemory(HostMemory { low: true })));
    assert!(router.host_memory_low());
    router.from_host(&frame(Body::HostMemory(HostMemory { low: false })));
    assert!(!router.host_memory_low());
    // A host that connects again says so again if it still is.
    router.from_host(&frame(Body::HostMemory(HostMemory { low: true })));
    router.host_connected();
    assert!(!router.host_memory_low());
}

#[test]
fn nfr1_a_trim_waits_until_the_open_tasks_have_settled() {
    let mut reclaimer = Reclaimer::new(sized());
    let cache = memory(2600, 600);
    assert_eq!(
        reclaimer.decide_under(secs(0), 0, &memory(3500, 100), false),
        None
    );
    // An app opens: it is reading its files, so nothing is trimmed yet.
    assert_eq!(reclaimer.decide_under(secs(10), 1, &cache, false), None);
    assert_eq!(reclaimer.decide_under(secs(30), 1, &cache, false), None);
    assert_eq!(
        reclaimer.decide_under(secs(40), 1, &cache, false),
        Some(Reason::Gradual)
    );
}

#[test]
fn nfr1_file_refaults_raise_the_working_set_target_and_hold_the_trim() {
    let mut reclaimer = Reclaimer::new(sized());
    let cache = memory(2600, 600);
    reclaimer.refaults(0);
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    // 40 MiB of evicted cache came back: an app still uses it.
    reclaimer.refaults(40 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 320 * MIB);
    assert_eq!(reclaimer.decide_under(secs(0), 1, &cache, false), None);
    // Quiet again: the target falls back and the trim resumes.
    reclaimer.refaults(41 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    assert_eq!(
        reclaimer.decide_under(secs(30), 1, &cache, false),
        Some(Reason::Gradual)
    );
}

#[test]
fn nfr1_the_log_says_what_each_reclaim_step_returned() {
    use dsa_guest_channeld::reclaim::reclaim_outcome_line;
    let parsed = MemInfo::parse(
        "MemFree: 100 kB\nSUnreclaim:  106496 kB\nSwapTotal: 1009664 kB\nSwapFree: 450560 kB\n",
    );
    assert_eq!(parsed.slab_unreclaimable_kb, 104 * MIB);
    assert_eq!(parsed.swap_total_kb - parsed.swap_free_kb, 546 * MIB);
    // Five minutes after a 4K video ended: 451 MiB of page cache, 104 MiB of unreclaimable
    // slab, 546 MiB swapped out in 119 MiB of zram.
    let before = ReclaimReading {
        memory: MemInfo {
            mem_free_kb: 300 * MIB,
            cached_kb: 451 * MIB,
            slab_reclaimable_kb: 60 * MIB,
            ..parsed
        },
        zram: Some((536 * MIB, 119 * MIB)),
        reported_kb: Some(200 * MIB),
        counters: None,
    };
    let after = ReclaimReading {
        memory: MemInfo {
            mem_free_kb: 790 * MIB,
            cached_kb: 20 * MIB,
            slab_reclaimable_kb: 18 * MIB,
            slab_unreclaimable_kb: 100 * MIB,
            ..parsed
        },
        zram: Some((536 * MIB, 101 * MIB)),
        reported_kb: Some(780 * MIB),
        counters: None,
    };
    // The total is unknown in this reading; with it, and no counts of the kernel's, what came
    // free is what is used less.
    let sized = |reading: ReclaimReading, total_mib: u64| ReclaimReading {
        memory: MemInfo {
            mem_total_kb: total_mib * MIB,
            ..reading.memory
        },
        ..reading
    };
    let (b, a) = (sized(before, 2048), sized(after, 2048));
    assert_eq!(b.given_back_kb(&a), 490 * MIB);
    // The host added 400 MiB to the VM meanwhile, which is free and which the guest did not give
    // back; and a guest that took more than the reclaim freed gave nothing back.
    assert_eq!(b.given_back_kb(&sized(after, 2448)), 90 * MIB);
    assert_eq!(a.given_back_kb(&b), 0);
    let line = reclaim_outcome_line("the reclaim (AppClosed)", &before, &after, secs(1));
    assert_eq!(
        line,
        "the reclaim (AppClosed) returned in 1000 ms: free 300 -> 790 MiB; page cache 451 -> 20 \
         MiB; reclaimable kernel caches 60 -> 18 MiB; unreclaimable kernel caches 104 -> 100 MiB; \
         app memory 0 -> 0 MiB; swapped 546 -> 546 MiB; zram 536 MiB in 119 -> 536 MiB in 101; \
         taken back by the host 200 -> 780 MiB"
    );
    // What cannot be read is left out rather than shown as zero.
    let unread = ReclaimReading {
        zram: None,
        reported_kb: None,
        ..after
    };
    let line = reclaim_outcome_line("the working set trim", &before, &unread, secs(0));
    assert!(!line.contains("zram"), "{line}");
    assert!(!line.contains("taken back"), "{line}");
}

/// `/proc/vmstat` and zram's `mm_stat` with these counts, in pages but for `pgpgin`.
fn counted(
    [anon, file, kswapd, direct, pgpgin, pswpin, drops, compacted]: [u64; 8],
) -> ReclaimCounters {
    let vmstat = format!(
        "pgpgin {pgpgin}\npgpgout 7\npswpin {pswpin}\npswpout 9\npgsteal_kswapd {kswapd}\n\
         pgsteal_direct {direct}\npgsteal_khugepaged 0\npgsteal_proactive 0\n\
         pgscan_anon 999999\npgsteal_anon {anon}\npgsteal_file {file}\n\
         drop_pagecache {drops}\ndrop_slab {drops}\n"
    );
    let mm_stat = format!("4096 1024 8192 0 9000 3 {compacted} 5 6\n");
    ReclaimCounters::parse(&vmstat, &mm_stat, 4)
}

#[test]
fn nfr1_what_a_reclaim_freed_is_counted_whatever_processes_took_meanwhile() {
    let pages = |mib: u64| mib * 256;
    let before = ReclaimReading {
        memory: MemInfo {
            mem_total_kb: 2048 * MIB,
            mem_free_kb: 300 * MIB,
            cached_kb: 400 * MIB,
            slab_reclaimable_kb: 60 * MIB,
            ..MemInfo::default()
        },
        counters: Some(counted([1000, 2000, 1500, 100, 50_000, 10, 4, 70])),
        ..ReclaimReading::default()
    };
    let at = |memory: MemInfo, grown: [u64; 8]| {
        let mut now = [1000, 2000, 1500, 100, 50_000, 10, 4, 70];
        for (count, more) in now.iter_mut().zip(grown) {
            *count += more;
        }
        ReclaimReading {
            memory,
            counters: Some(counted(now)),
            ..ReclaimReading::default()
        }
    };

    // `memory.reclaim` took 40 MiB of app memory and 30 MiB of page cache, and the kernel 8 MiB
    // of its own accord. Processes took 200 MiB meanwhile, so more is used than before.
    let taken = MemInfo {
        mem_free_kb: 170 * MIB,
        ..before.memory
    };
    let after = at(
        taken,
        [pages(45), pages(33), pages(6), pages(2), 0, 0, 0, 0],
    );
    assert_eq!(before.given_back_kb(&after), 70 * MIB);

    // The caches were dropped too: 400 MiB of page cache came down to 20, with 10 MiB read
    // back in meanwhile (and 5 MiB swapped in, which the page cache does not hold), of which
    // the kernel's own count already has 33; the kernel's caches shrank by 42 MiB, and zram's
    // compaction freed 3 MiB.
    let dropped = MemInfo {
        cached_kb: 20 * MIB,
        slab_reclaimable_kb: 18 * MIB,
        ..taken
    };
    let read_kb = (10 + 5) * MIB;
    let after = at(
        dropped,
        [
            pages(45),
            pages(33),
            pages(6),
            pages(2),
            read_kb,
            pages(5),
            1,
            pages(3),
        ],
    );
    assert_eq!(
        before.given_back_kb(&after),
        (70 + (400 + 10 - 20 - 33) + 42 + 3) * MIB
    );

    // Reading more than the cache held cannot make a drop free more than there was.
    let after = at(dropped, [0, 0, 0, 0, 900 * MIB, 0, 1, 0]);
    assert_eq!(before.given_back_kb(&after), (400 + 42) * MIB);

    // What the kernel reclaims of itself, and cache that went another way, is no reclaim's.
    let after = at(
        dropped,
        [pages(5), pages(3), pages(6), pages(2), 0, 0, 0, 0],
    );
    assert_eq!(before.given_back_kb(&after), 0);
}

#[test]
fn nfr1_a_streaming_app_holds_the_trim_back_for_half_a_minute_at_most() {
    // Two windows shown while a video streams: what it wrote to its cache comes back on every
    // look, so the refaults never stop. The page cache stood at 849 MiB, past the 640 MiB two
    // shown windows may keep.
    let mut reclaimer = Reclaimer::new(sized());
    let cache = memory(1500, 900);
    reclaimer.refaults(0);
    let mut refaults = 0;
    let mut look = |reclaimer: &mut Reclaimer, at: u64| {
        refaults += 40 * MIB;
        reclaimer.refaults(refaults);
        reclaimer.decide_under(secs(at), 2, &cache, false)
    };
    for at in 0..6 {
        assert_eq!(look(&mut reclaimer, at * 5), None, "look {at}");
    }
    // The seventh look trims anyway, down to the target the refaults raised, which never goes
    // past what two shown windows may keep.
    assert_eq!(look(&mut reclaimer, 30), Some(Reason::Gradual));
    assert_eq!(reclaimer.working_set_target_kb(), 640 * MIB);
    assert_eq!(reclaimer.trim_mib(), 900 - 640);
    // And the hold starts again from nothing.
    assert_eq!(look(&mut reclaimer, 35), None);
}

#[test]
fn nfr1_quiet_refaults_let_the_target_fall_back_but_never_below_its_floor() {
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.refaults(0);
    for step in 1..=20 {
        reclaimer.refaults(step * 20 * MIB);
    }
    assert_eq!(reclaimer.working_set_target_kb(), 768 * MIB);
    for _ in 0..30 {
        reclaimer.refaults(400 * MIB);
    }
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
}

#[test]
fn nfr1_a_trim_whose_cache_comes_back_slowly_is_not_taken_again() {
    // The owner's PC on v0.2.2, only the Play Store shown: each trim took about 100 MiB, it came
    // back at 8 MiB a look (under the limit of one look), and the next trim took it again every
    // 10 to 30 s.
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.refaults(0);
    assert_eq!(
        reclaimer.decide_under(secs(60), 1, &memory(2600, 356), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 100);
    // A look's worth of it comes back: not yet a quarter.
    reclaimer.refaults(8 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    // Three looks: 24 MiB, still under a quarter of 100.
    reclaimer.refaults(16 * MIB);
    reclaimer.refaults(24 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    // The fourth brings back 32 MiB: the trim took cache in use, so the working set is what it
    // left plus what came back, and the cache refilled to it is not trimmed again.
    reclaimer.refaults(32 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), (256 + 32) * MIB);
    assert_eq!(
        reclaimer.decide_under(secs(80), 1, &memory(2600, 340), false),
        None
    );
    // Quiet looks do not take the target below what was learnt.
    for look in 1..=10 {
        reclaimer.refaults((32 + look) * MIB / 2 + 16 * MIB);
    }
    assert_eq!(reclaimer.working_set_target_kb(), (256 + 32) * MIB);
    // Files read once go back above it, in one trim.
    assert_eq!(
        reclaimer.decide_under(secs(140), 1, &memory(2600, 288 + 90), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 90);
    // That trim is not read back: the next one may try below what was learnt, one step lower.
    reclaimer.refaults(40 * MIB);
    reclaimer.refaults(40 * MIB);
    assert_eq!(
        reclaimer.decide_under(secs(200), 1, &memory(2600, 288 + 70), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.working_set_target_kb(), (256 + 32) * MIB);
    reclaimer.refaults(40 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    // An app closing forgets what was learnt for it.
    reclaimer.refaults(40 * MIB);
    assert_eq!(
        reclaimer.decide_under(secs(260), 0, &memory(3000, 300), false),
        Some(Reason::Idle)
    );
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
}

#[test]
fn nfr1_vmstat_file_refaults_are_read_in_kib() {
    use dsa_guest_channeld::reclaim::file_refaults_kb;
    let vmstat = "nr_free_pages 1000\nworkingset_refault_anon 7\nworkingset_refault_file 2560\n";
    assert_eq!(file_refaults_kb(vmstat, 4), Some(10240));
    assert_eq!(file_refaults_kb("nr_free_pages 1\n", 4), None);
}

#[test]
fn nfr2_an_idle_guest_returns_its_memory_on_the_first_look_once_per_idle_stretch() {
    let mut reclaimer = Reclaimer::new(sized());
    let mostly_free = memory(3000, 400);
    // No waiting: the first look with no task open reclaims.
    assert_eq!(
        reclaimer.decide(secs(0), 0, &mostly_free),
        Some(Reason::Idle)
    );
    // Once per idle stretch, and the cache is no longer most of what is in use.
    assert_eq!(reclaimer.decide(secs(5), 0, &memory(3500, 200)), None);
}

#[test]
fn nfr2_opening_a_task_starts_a_new_idle_stretch() {
    let mut reclaimer = Reclaimer::new(sized());
    let small_cache = memory(2000, 300);
    assert_eq!(
        reclaimer.decide(secs(0), 0, &small_cache),
        Some(Reason::Idle)
    );
    assert_eq!(reclaimer.decide(secs(5), 2, &small_cache), None);
    // The last task closed: idle again, on the very next look.
    assert_eq!(
        reclaimer.decide(secs(10), 0, &small_cache),
        Some(Reason::Idle)
    );
}

#[test]
fn nfr2_with_tasks_open_caches_are_dropped_only_when_they_are_most_of_memory() {
    let mut reclaimer = Reclaimer::new(sized());
    // 1096 MiB in use, 300 MiB of it cache: not most of it, and under the working set
    // target plus the least trim.
    assert_eq!(reclaimer.decide(secs(0), 1, &memory(3000, 300)), None);
    // 2096 MiB in use, 1500 MiB of it cache.
    assert_eq!(
        reclaimer.decide(secs(5), 1, &memory(2000, 1500)),
        Some(Reason::MostlyCache)
    );
    // After the drop the cache is small: nothing more to do.
    assert_eq!(reclaimer.decide(secs(10), 1, &memory(3500, 280)), None);
}

#[test]
fn nfr2_a_little_cache_is_not_worth_dropping() {
    let mut reclaimer = Reclaimer::new(sized());
    let tiny = memory(4000, 64);
    assert_eq!(reclaimer.decide(secs(0), 0, &tiny), None);
    assert_eq!(reclaimer.decide(secs(120), 0, &tiny), None);
}

#[test]
fn nfr1_anonymous_memory_alone_is_worth_an_idle_reclaim_but_not_a_busy_one() {
    let mut reclaimer = Reclaimer::new(sized());
    assert_eq!(
        reclaimer.decide(secs(0), 0, &anon_only(700)),
        Some(Reason::Idle)
    );
    let mut reclaimer = Reclaimer::new(sized());
    assert_eq!(reclaimer.decide(secs(0), 1, &anon_only(700)), None);
}

#[test]
fn nfr2_an_idle_guest_reclaims_again_once_memory_has_grown_back_and_three_minutes_have_passed() {
    let mut reclaimer = Reclaimer::new(sized());
    assert_eq!(
        reclaimer.decide(secs(0), 0, &anon_only(900)),
        Some(Reason::Idle)
    );
    // What the reclaim left is the floor.
    assert_eq!(reclaimer.decide(secs(5), 0, &anon_only(300)), None);
    // It stayed small.
    assert_eq!(reclaimer.decide(secs(10), 0, &anon_only(350)), None);
    // Grown back, but only seconds after the last reclaim: reclaiming again now would only make
    // the processes still running read their pages straight back.
    assert_eq!(reclaimer.decide(secs(15), 0, &anon_only(500)), None);
    assert_eq!(reclaimer.decide(secs(175), 0, &anon_only(500)), None);
    // Three minutes after the last: again, which is also how a reclaim made during boot gets
    // its second go.
    assert_eq!(
        reclaimer.decide(secs(180), 0, &anon_only(500)),
        Some(Reason::Idle)
    );
}

#[test]
fn nfr1_the_idle_reclaim_repeats_after_the_last_app_closes_once_memory_grows_back() {
    // The owner's PC, 1.0.1-dev.37: FLO, the last app, closed. The first look after the close's
    // reclaim found Play Store, the permission controller and contacts starting, 671 MiB
    // reclaimable, and took that as the idle floor. Background work then grew the guest from
    // 270 to 340 MiB reclaimable, and no idle reclaim ran again for the 16 minutes until the
    // snapshot: it waited for 671 + 64 MiB.
    let mut reclaimer = Reclaimer::new(ReclaimPolicy::default());
    let with = |free: u64, cached: u64, anon: u64| MemInfo {
        anon_pages_kb: anon * MIB,
        ..memory(free, cached)
    };
    // FLO in use, with less page cache than the floor plus a trim's worth: nothing is trimmed.
    assert_eq!(
        reclaimer.decide_under(secs(0), 1, &with(2000, 100, 300), false),
        None
    );
    assert_eq!(
        reclaimer.app_closed(secs(100), 0, &with(2000, 451, 280)),
        Some(Reason::AppClosed)
    );
    // Right after the close: processes starting behind it read their files.
    assert_eq!(
        reclaimer.decide_under(secs(105), 0, &with(2600, 443, 228), false),
        Some(Reason::Gradual)
    );
    // They have finished and been trimmed: this is how small the idle guest is.
    assert_eq!(
        reclaimer.decide_under(secs(110), 0, &with(3000, 100, 120), false),
        None
    );
    assert_eq!(
        reclaimer.decide_under(secs(115), 0, &with(3000, 110, 130), false),
        None
    );
    // Memory grows back by more than 64 MiB over that low: the idle reclaim runs again.
    assert_eq!(
        reclaimer.decide_under(secs(400), 0, &with(3000, 120, 170), false),
        Some(Reason::Idle)
    );
    assert_eq!(reclaimer.idle_floor_kb(), Some(220 * MIB));
    // The log says it repeated, and from what.
    assert_eq!(reclaimer.idle_grew_from_kb(), Some(220 * MIB));
    // The first idle reclaim of a stretch is no repeat.
    let mut first = Reclaimer::new(ReclaimPolicy::default());
    assert_eq!(
        first.decide_under(secs(0), 0, &with(3000, 400, 300), false),
        Some(Reason::Idle)
    );
    assert_eq!(first.idle_grew_from_kb(), None);
}

#[test]
fn nfr2_open_tasks_get_cold_cache_trimmed_on_every_look_it_is_found() {
    use dsa_guest_channeld::reclaim::TRIM_PROPERTY;
    assert!(TRIM_PROPERTY.starts_with("vendor."));
    let mut reclaimer = Reclaimer::new(sized());
    // 1.4 GiB used, 600 MiB of it cache: mostly not cache, but 344 MiB above what is kept.
    let busy = memory(2600, 600);
    assert_eq!(
        reclaimer.decide_under(secs(30), 2, &busy, false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 344);
    // Cache that came back is trimmed on the next look, with no gap to wait out.
    assert_eq!(
        reclaimer.decide_under(secs(35), 2, &busy, false),
        Some(Reason::Gradual)
    );
}

#[test]
fn nfr2_the_trim_leaves_the_cache_apps_use_and_waits_out_pressure() {
    let mut reclaimer = Reclaimer::new(sized());
    // 300 MiB of cache is under what the trim keeps plus its least slice.
    assert_eq!(
        reclaimer.decide_under(secs(30), 2, &memory(2600, 300), false),
        None
    );
    // Under memory pressure nothing is trimmed, however much cache there is.
    assert_eq!(
        reclaimer.decide_under(secs(35), 2, &memory(1500, 900), true),
        None
    );
}

#[test]
fn nfr2_cache_beyond_the_working_set_goes_back_whole_on_the_next_look() {
    use dsa_guest_channeld::reclaim::TRIM_SIZE_PROPERTY;
    assert!(TRIM_SIZE_PROPERTY.starts_with("vendor."));
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.host_short(false);
    // One app open, 1100 MiB of page cache, the host not short: all 844 MiB above the
    // working set target go back in one trim, not in slices over minutes.
    assert_eq!(
        reclaimer.decide_under(secs(0), 1, &memory(1200, 1100), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 1100 - 256);
    // Just above the target: only the excess, in whole MiB.
    assert_eq!(
        reclaimer.decide_under(secs(5), 1, &memory(3000, 256 + 80), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 80);
    // At the target: nothing.
    assert_eq!(
        reclaimer.decide_under(secs(10), 1, &memory(3000, 300), false),
        None
    );
}

#[test]
fn nfr2_closing_an_app_returns_the_cache_above_the_working_set_on_the_next_look() {
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.refaults(0);
    // Two apps open and settled; their files once came back, so the target grew.
    reclaimer.refaults(40 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 320 * MIB);
    assert_eq!(
        reclaimer.decide_under(secs(60), 2, &memory(3000, 300), false),
        None
    );
    // One closes, leaving 900 MiB of cache: the next look trims everything above the floor
    // at once: no settling delay, no stepping the target down look by look, and the closed
    // app's refaults no longer hold the trim back.
    assert_eq!(
        reclaimer.decide_under(secs(65), 1, &memory(2000, 900), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
    assert_eq!(reclaimer.trim_mib(), 900 - 256);
}

#[test]
fn nfr2_an_idle_guest_keeps_its_cache_at_the_working_set_between_full_reclaims() {
    let mut reclaimer = Reclaimer::new(sized());
    assert_eq!(
        reclaimer.decide_under(secs(0), 0, &memory(3000, 400), false),
        Some(Reason::Idle)
    );
    // Background work reads files again: the next look trims them.
    assert_eq!(
        reclaimer.decide_under(secs(5), 0, &memory(3000, 360), false),
        Some(Reason::Gradual)
    );
}

#[test]
fn nfr3_the_memory_threads_sleep_until_a_task_or_memory_event_and_each_wakes_them_once() {
    use dsa_guest_channeld::router::MemoryFollow;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let (to_host, _host) = dsa_guest_channeld::to_host::channel();
    let router = Router::new(to_host, |_| Ok(()));
    let rung = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&rung);
    router.on_memory_change(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let short = Some(Duration::from_millis(20));
    // No event: every wait runs out with nothing changed, and nothing is rung.
    let seen = router.memory_changes();
    for follow in [MemoryFollow::Tasks, MemoryFollow::Memory, MemoryFollow::All] {
        assert_eq!(router.wait_for_memory_change(seen, follow, short), seen);
    }
    assert_eq!(rung.load(Ordering::SeqCst), 0);

    // An app's process or a stall: the reclaim and the writeback wake, once; a thread that
    // follows the tasks alone sleeps on.
    router.memory_changed();
    let after_memory = router.wait_for_memory_change(seen, MemoryFollow::Memory, None);
    assert_eq!(after_memory.memory, seen.memory + 1);
    assert_eq!(
        router.wait_for_memory_change(seen, MemoryFollow::Tasks, short),
        after_memory
    );
    assert_eq!(rung.load(Ordering::SeqCst), 1);

    // The reclaim's own work wakes the writeback, not the reclaim.
    router.reclaimed();
    let after_reclaim = router.wait_for_memory_change(after_memory, MemoryFollow::All, None);
    assert_eq!(after_reclaim.reclaims, after_memory.reclaims + 1);
    assert_eq!(
        router.wait_for_memory_change(after_memory, MemoryFollow::Memory, short),
        after_reclaim
    );
    assert_eq!(rung.load(Ordering::SeqCst), 1);

    // A task opening wakes every one of them, once; the same task updated again is no change.
    let task = frame(Body::TaskUpdated(TaskUpdated {
        task_id: 1,
        package_name: "org.example.app".to_string(),
        ..Default::default()
    }));
    router.from_guest(Peer(10), task.clone()).unwrap();
    let opened = router.wait_for_memory_change(after_reclaim, MemoryFollow::Tasks, None);
    assert_eq!(opened.tasks, after_reclaim.tasks + 1);
    assert_eq!(rung.load(Ordering::SeqCst), 2);
    router.from_guest(Peer(10), task).unwrap();
    assert_eq!(
        router.wait_for_memory_change(opened, MemoryFollow::All, short),
        opened
    );
    assert_eq!(rung.load(Ordering::SeqCst), 2);

    // The screen going off changes the tasks in use; saying it again does not.
    router.from_host(&frame(Body::ScreenState(ScreenState { on: false })));
    let off = router.wait_for_memory_change(opened, MemoryFollow::Tasks, None);
    assert_eq!(off.tasks, opened.tasks + 1);
    router.from_host(&frame(Body::ScreenState(ScreenState { on: false })));
    assert_eq!(
        router.wait_for_memory_change(off, MemoryFollow::All, short),
        off
    );

    // The task ending: once more.
    router
        .from_guest(
            Peer(10),
            frame(Body::TaskRemoved(TaskRemoved { task_id: 1 })),
        )
        .unwrap();
    let removed = router.wait_for_memory_change(off, MemoryFollow::Tasks, None);
    assert_eq!(removed.tasks, off.tasks + 1);
    assert_eq!(rung.load(Ordering::SeqCst), 4);
}

#[test]
fn nfr3_the_reclaim_looks_only_on_an_event_or_a_decision_falling_due_and_paced() {
    use dsa_guest_channeld::reclaim::{next_look, CHECK_INTERVAL};
    // Looks during activity stay a few seconds apart, as on the clock before.
    assert!(CHECK_INTERVAL <= Duration::from_secs(5));
    // Nothing happened and nothing waits for time: no look at all, however long.
    assert_eq!(next_look(secs(100), Some(secs(10)), false, None), None);
    // An event: a look now, or a CHECK_INTERVAL after the last, whichever is later.
    assert_eq!(
        next_look(secs(100), Some(secs(10)), true, None),
        Some(secs(100))
    );
    assert_eq!(
        next_look(secs(12), Some(secs(10)), true, None),
        Some(secs(15))
    );
    // The first look comes at once.
    assert_eq!(next_look(secs(3), None, true, None), Some(secs(3)));
    // A decision due: a look then, paced the same way.
    assert_eq!(
        next_look(secs(12), Some(secs(10)), false, Some(secs(200))),
        Some(secs(200))
    );
    assert_eq!(
        next_look(secs(12), Some(secs(10)), false, Some(secs(11))),
        Some(secs(15))
    );
}

/// How a reclaimer decides over `until` with memory standing still between its reclaims:
/// `before` until the first decision, `after` from then on, `tasks` in use and shown, and no
/// cache read back. `paced` looks only when the reclaimer's next_due says (no event happens);
/// otherwise it looks every CHECK_INTERVAL, as the daemon did on its clock. Returns the
/// decisions, how many looks were made, and whether the reclaimer asked for no further look.
fn decisions_over(
    paced: bool,
    tasks: usize,
    before: MemInfo,
    after: MemInfo,
    until: u64,
) -> (Vec<(Duration, Reason)>, usize, bool) {
    use dsa_guest_channeld::reclaim::{next_look, CHECK_INTERVAL};
    let mut reclaimer = Reclaimer::new(sized());
    if paced {
        reclaimer = reclaimer.paced_by_events();
    }
    let mut now = Duration::ZERO;
    let mut decisions = Vec::new();
    let mut looks = 0;
    while now <= secs(until) {
        looks += 1;
        reclaimer.booted(true);
        reclaimer.tasks_seen(now, tasks, tasks);
        reclaimer.refaults(0);
        let memory = if decisions.is_empty() { before } else { after };
        if let Some(reason) = reclaimer.decide_under(now, tasks, &memory, false) {
            decisions.push((now, reason));
        }
        let next = if paced {
            next_look(now, Some(now), false, reclaimer.next_due())
        } else {
            Some(now + CHECK_INTERVAL)
        };
        match next {
            Some(at) => now = at,
            None => return (decisions, looks, true),
        }
    }
    (decisions, looks, false)
}

#[test]
fn nfr3_looking_only_when_a_decision_falls_due_decides_as_looking_on_the_clock_did() {
    // An idle guest with cache (the idle reclaim), one app in use with cache above its working
    // set (the trim), and one whose cache is mostly what it holds (the reclaim of mostly cache):
    // the same decisions at the same moments, with a handful of looks where the clock made
    // 721 in the hour, and then none at all.
    for (tasks, before, after) in [
        (0, memory(2000, 600), memory(3000, 100)),
        (1, memory(2000, 700), memory(2600, 100)),
        (1, memory(300, 3000), memory(3000, 100)),
    ] {
        let (clocked, clock_looks, _) = decisions_over(false, tasks, before, after, 3600);
        let (paced, paced_looks, rests) = decisions_over(true, tasks, before, after, 3600);
        assert!(
            !clocked.is_empty(),
            "{tasks} tasks: the clock decided nothing"
        );
        assert_eq!(
            clocked.iter().map(|(_, r)| *r).collect::<Vec<_>>(),
            paced.iter().map(|(_, r)| *r).collect::<Vec<_>>(),
            "{tasks} tasks"
        );
        for ((on_clock, _), (when_due, _)) in clocked.iter().zip(&paced) {
            // The clock looked up to a CHECK_INTERVAL after the moment; the paced look comes
            // at the moment itself.
            assert!(
                when_due <= on_clock && *on_clock < *when_due + secs(5),
                "{tasks} tasks: due at {when_due:?}, on the clock at {on_clock:?}"
            );
        }
        assert_eq!(clock_looks, 721);
        assert!(paced_looks <= 12, "{tasks} tasks: {paced_looks} looks");
        assert!(rests, "{tasks} tasks: the reclaimer kept asking for looks");
    }
}

/// [`learnt_high`] with the daemon's clock: the refaults taken in at 55 s, the trim at 60 s,
/// what came back at 65 s and nothing more at 70 s. Its working set target is 656 MiB.
fn learnt_high_at(paced: bool) -> Reclaimer {
    let mut reclaimer = Reclaimer::new(wide());
    if paced {
        reclaimer = reclaimer.paced_by_events();
    }
    let mut look = |t: u64, refaults: u64| {
        reclaimer.tasks_seen(secs(t), 1, 1);
        reclaimer.refaults(refaults * MIB);
    };
    look(55, 0);
    assert_eq!(
        reclaimer.decide_under(secs(60), 1, &memory(1000, 756), false),
        Some(Reason::Gradual)
    );
    let mut look = |t: u64, refaults: u64| {
        reclaimer.tasks_seen(secs(t), 1, 1);
        reclaimer.refaults(refaults * MIB);
    };
    look(65, 400);
    look(70, 400);
    assert_eq!(reclaimer.working_set_target_kb(), 656 * MIB);
    reclaimer
}

#[test]
fn nfr3_quiet_looks_the_daemon_did_not_make_lower_the_working_set_target_as_on_the_clock() {
    // The cache stays just under the target plus a trim's worth. On the clock, the 24th quiet
    // look steps the floor down and the trim follows at once; paced by events, the reclaimer
    // asks for that one look and counts the quiet looks it stands for.
    let cache = memory(1000, 700);
    let mut clocked = learnt_high_at(false);
    let mut trimmed_at = None;
    for t in (75..=600).step_by(5) {
        clocked.tasks_seen(secs(t), 1, 1);
        clocked.refaults(400 * MIB);
        if clocked.decide_under(secs(t), 1, &cache, false) == Some(Reason::Gradual) {
            trimmed_at = Some(secs(t));
            break;
        }
    }
    let trimmed_at = trimmed_at.expect("the clock trimmed once the target fell");
    let clock_trim = clocked.trim_mib();

    let mut paced = learnt_high_at(true);
    assert_eq!(paced.decide_under(secs(70), 1, &cache, false), None);
    assert_eq!(paced.next_due(), Some(trimmed_at));
    paced.tasks_seen(trimmed_at, 1, 1);
    paced.refaults(400 * MIB);
    assert_eq!(
        paced.decide_under(trimmed_at, 1, &cache, false),
        Some(Reason::Gradual)
    );
    assert_eq!(paced.trim_mib(), clock_trim);
}

#[test]
fn nfr2_a_close_returns_the_closed_apps_memory_at_once_even_while_another_app_opens() {
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.decide_under(secs(0), 1, &memory(3000, 200), false);
    // A second app opens at 10 s, and the first closes 5 s later, well inside the 30 s the
    // new app's files are protected for.
    reclaimer.decide_under(secs(10), 2, &memory(2500, 500), false);
    // The close does not wait out that grace: the closed app's cache above the floor goes
    // back now, as page cache only, so the new app's own memory stays resident.
    assert_eq!(
        reclaimer.app_closed(secs(15), 1, &memory(2400, 900)),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 900 - 256);
}

#[test]
fn nfr2_a_close_with_nothing_opening_reclaims_everything_the_app_left_at_once() {
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.decide_under(secs(0), 2, &memory(2000, 600), false);
    assert_eq!(
        reclaimer.app_closed(secs(60), 1, &memory(2600, 600)),
        Some(Reason::AppClosed)
    );
    // The last app closing too: at once, and it counts as the idle reclaim.
    assert_eq!(
        reclaimer.app_closed(secs(61), 0, &memory(3000, 400)),
        Some(Reason::AppClosed)
    );
    assert_eq!(
        reclaimer.decide_under(secs(65), 0, &memory(3500, 200), false),
        None
    );
}

#[test]
fn nfr2_the_close_reclaim_starts_when_the_apps_processes_have_exited() {
    use dsa_guest_channeld::reclaim::{package_running, EXIT_WAIT_LIMIT};
    let running = vec![
        "system_server\0".to_string(),
        "org.example.notes\0".to_string(),
        "org.example.notes:sync\0".to_string(),
    ];
    assert!(package_running(&running, "org.example.notes"));
    let gone = vec![
        "system_server\0".to_string(),
        "org.example.notes2\0".to_string(),
        String::new(),
    ];
    assert!(!package_running(&gone, "org.example.notes"));
    // A process the agent keeps running does not hold the reclaim back for long.
    assert!(EXIT_WAIT_LIMIT <= Duration::from_secs(2));
}

#[test]
fn nfr2_the_router_names_each_app_whose_last_task_ended() {
    let (to_host, _host) = dsa_guest_channeld::to_host::channel();
    let router = Router::new(to_host, |_| Err("no agent here".to_string()));
    let agent = Peer(10);
    for (task_id, package) in [
        (1, "org.example.a"),
        (2, "org.example.a"),
        (3, "org.example.b"),
    ] {
        router
            .from_guest(
                agent,
                frame(Body::TaskUpdated(TaskUpdated {
                    task_id,
                    package_name: package.to_string(),
                    ..Default::default()
                })),
            )
            .unwrap();
    }
    for task_id in [1, 3] {
        router
            .from_guest(agent, frame(Body::TaskRemoved(TaskRemoved { task_id })))
            .unwrap();
    }
    // org.example.a still has a task.
    assert_eq!(router.take_closed_packages(), ["org.example.b"]);
    assert!(router.take_closed_packages().is_empty());
}

#[test]
fn nfr2_a_kernel_file_the_reclaimer_cannot_read_is_reported_once() {
    use dsa_guest_channeld::reclaim::ReadFailures;
    use std::io::{Error, ErrorKind};
    fn denied() -> std::io::Result<String> {
        Err(Error::from(ErrorKind::PermissionDenied))
    }
    let mut failures = ReadFailures::default();
    let first = failures
        .note("/proc/vmstat", &denied(), "the trim cannot see refaults")
        .expect("the first failure is reported");
    assert!(first.contains("/proc/vmstat"), "{first}");
    assert!(first.contains("SELinux"), "{first}");
    for _ in 0..10 {
        assert_eq!(failures.note("/proc/vmstat", &denied(), "x"), None);
    }
    // Another file is a report of its own.
    assert!(failures
        .note("/proc/pressure/memory", &denied(), "x")
        .is_some());
    // Read once, then failing again, it is reported again.
    assert_eq!(failures.note("/proc/vmstat", &Ok(String::new()), "x"), None);
    assert!(failures.note("/proc/vmstat", &denied(), "x").is_some());
}

#[test]
fn nfr2_an_idle_reclaim_moves_half_the_anonymous_memory_to_zram_not_a_fixed_gigabyte() {
    use dsa_guest_channeld::reclaim::{reclaim_step_mib, RECLAIM_STEP_PROPERTY};
    assert!(RECLAIM_STEP_PROPERTY.starts_with("vendor."));
    // 640 MiB of app memory: four steps of 80 MiB, 320 MiB in all, the coldest first, so the
    // pages of the processes still running stay resident and are not swapped straight back.
    let memory = MemInfo {
        anon_pages_kb: 640 * MIB,
        ..MemInfo::default()
    };
    assert_eq!(reclaim_step_mib(&memory), 80);
    // A guest with almost none still gets a step init can write.
    assert_eq!(reclaim_step_mib(&MemInfo::default()), 1);
}

/// The owner's PC: three apps open, the host short, 686 MiB of page cache and 458 MiB of app
/// memory.
fn three_apps_open() -> MemInfo {
    MemInfo {
        mem_total_kb: 1971 * MIB,
        mem_free_kb: 376 * MIB,
        cached_kb: 686 * MIB,
        shmem_kb: 13 * MIB,
        anon_pages_kb: 458 * MIB,
        ..MemInfo::default()
    }
}

#[test]
fn nfr2_a_host_short_of_memory_with_apps_open_gets_the_page_cache_before_any_app_memory() {
    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.host_short(true);
    let memory = three_apps_open();
    let reason = reclaimer.decide_under(secs(60), 3, &memory, false);
    assert_eq!(reason, Some(Reason::HostShort));
    // 673 MiB of cache above a 256 MiB working set: the cache goes, and no app memory.
    assert_eq!(
        reclaimer.anonymous_step_mib(Reason::HostShort, 3, &memory),
        0
    );
    // Once the cache is down to the apps' working set, the shortage takes app memory too.
    let at_working_set = MemInfo {
        cached_kb: 280 * MIB,
        ..three_apps_open()
    };
    assert_eq!(
        reclaimer.anonymous_step_mib(Reason::HostShort, 3, &at_working_set),
        458 / 8
    );
}

#[test]
fn nfr2_with_apps_open_a_full_reclaim_takes_page_cache_only() {
    let reclaimer = Reclaimer::new(sized());
    let memory = three_apps_open();
    // An app closing while others stay, and cache filling memory: their memory is in use.
    assert_eq!(
        reclaimer.anonymous_step_mib(Reason::AppClosed, 2, &memory),
        0
    );
    assert_eq!(
        reclaimer.anonymous_step_mib(Reason::MostlyCache, 2, &memory),
        0
    );
    assert_eq!(reclaimer.anonymous_step_mib(Reason::Gradual, 2, &memory), 0);
}

#[test]
fn nfr2_with_no_app_open_the_reclaim_moves_half_the_app_memory_to_zram_after_the_cache() {
    let reclaimer = Reclaimer::new(sized());
    let memory = three_apps_open();
    for reason in [
        Reason::Idle,
        Reason::AppClosed,
        Reason::MostlyCache,
        Reason::HostShort,
    ] {
        assert_eq!(
            reclaimer.anonymous_step_mib(reason, 0, &memory),
            458 / 8,
            "{reason:?}"
        );
    }
}

/// One look of the daemon at `t` seconds: the tasks in use and how many are shown, the refault
/// count in MiB, then the decision.
fn look(
    reclaimer: &mut Reclaimer,
    t: u64,
    in_use: usize,
    shown: usize,
    refaults_mib: u64,
    memory: &MemInfo,
) -> Option<Reason> {
    reclaimer.tasks_seen(secs(t), in_use, shown);
    reclaimer.refaults(refaults_mib * MIB);
    reclaimer.decide_under(secs(t), in_use, memory, false)
}

/// A guest whose Play Store window opened at 5 s and read 80 MiB of evicted files back on every
/// look of its first minute, leaving 842 MiB of page cache; at 65 s, its launch over, the first
/// look trims all of that above the floor. Returns the refault count, in MiB.
fn launched(reclaimer: &mut Reclaimer) -> u64 {
    assert_eq!(look(reclaimer, 0, 0, 0, 0, &memory(3000, 100)), None);
    let launch = memory(1800, 842);
    let mut refaults = 0;
    for t in (5..=60).step_by(5) {
        refaults += 80;
        // Its reads hold the trim back, so it does not read its files twice.
        assert_eq!(look(reclaimer, t, 1, 1, refaults, &launch), None, "{t} s");
        assert!(reclaimer.launching(), "{t} s");
        assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB, "{t} s");
    }
    assert_eq!(
        look(reclaimer, 65, 1, 1, refaults, &launch),
        Some(Reason::Gradual)
    );
    assert!(!reclaimer.launching());
    assert_eq!(reclaimer.trim_mib(), 842 - 256);
    refaults
}

#[test]
fn nfr2_launch_refaults_do_not_raise_the_working_set_target() {
    // The owner's PC, 0.2.4-dev.11: 30 s after the Play Store opened, its launch reads had
    // raised the target to some 800 MiB, and 842 MiB of page cache stayed.
    let mut reclaimer = Reclaimer::new(sized());
    launched(&mut reclaimer);
    assert_eq!(reclaimer.working_set_target_kb(), 256 * MIB);
}

#[test]
fn nfr2_steady_refaults_after_the_launch_still_raise_the_target_within_the_cap() {
    let mut reclaimer = Reclaimer::new(sized());
    let mut refaults = launched(&mut reclaimer);
    let in_use = memory(2400, 300);
    // In steady use the app reads 50 MiB of what the trim took back on each look.
    refaults += 50;
    assert_eq!(look(&mut reclaimer, 70, 1, 1, refaults, &in_use), None);
    assert_eq!(reclaimer.working_set_target_kb(), 320 * MIB);
    for t in [75, 80, 85] {
        refaults += 50;
        assert_eq!(look(&mut reclaimer, t, 1, 1, refaults, &in_use), None);
    }
    // One shown task keeps at most 192 MiB above the floor.
    assert_eq!(reclaimer.working_set_target_kb(), (256 + 192) * MIB);
}

/// The working set target, in MiB, after `looks` looks that each read 20 MiB back, with
/// `in_use` tasks (at least one) of which `shown` are shown.
fn target_after_refaults(in_use: usize, shown: usize, looks: u64) -> u64 {
    target_after_refaults_with(sized(), in_use, shown, looks)
}

/// The same under `policy`.
fn target_after_refaults_with(
    policy: ReclaimPolicy,
    in_use: usize,
    shown: usize,
    looks: u64,
) -> u64 {
    let mut reclaimer = Reclaimer::new(policy);
    reclaimer.tasks_seen(secs(0), in_use, shown);
    // Less page cache than any floor plus a trim's worth, so nothing is trimmed.
    assert_eq!(
        reclaimer.decide_under(secs(0), in_use, &memory(3000, 100), false),
        None
    );
    for step in 0..=looks {
        reclaimer.tasks_seen(secs(5 * step), in_use, shown);
        reclaimer.refaults(step * 20 * MIB);
    }
    reclaimer.working_set_target_kb() / MIB
}

#[test]
fn nfr2_each_task_in_use_may_keep_a_little_page_cache_up_to_a_cap() {
    // The floor, 192 MiB for each shown task, and 768 MiB however many are open.
    assert_eq!(target_after_refaults(1, 1, 20), 256 + 192);
    assert_eq!(target_after_refaults(2, 2, 20), 256 + 2 * 192);
    assert_eq!(target_after_refaults(3, 3, 20), 768);
    assert_eq!(target_after_refaults(5, 5, 20), 768);
}

#[test]
fn nfr2_a_minimized_task_counts_less_than_a_shown_one() {
    // A minimized task may keep 64 MiB above the floor, a shown one 192.
    assert_eq!(target_after_refaults(1, 0, 20), 256 + 64);
    assert_eq!(target_after_refaults(2, 1, 20), 256 + 192 + 64);

    let mut reclaimer = Reclaimer::new(sized());
    reclaimer.tasks_seen(secs(0), 1, 1);
    assert_eq!(
        reclaimer.decide_under(secs(0), 1, &memory(3000, 200), false),
        None
    );
    for step in 0..=10 {
        reclaimer.tasks_seen(secs(5 * step), 1, 1);
        reclaimer.refaults(step * 20 * MIB);
    }
    assert_eq!(reclaimer.working_set_target_kb(), 448 * MIB);
    // Its window is minimized: the cache it may keep comes down at once, and what is above it
    // goes back on the same look, before the host lets the guest doze.
    reclaimer.tasks_seen(secs(55), 1, 0);
    assert_eq!(reclaimer.working_set_target_kb(), 320 * MIB);
    reclaimer.refaults(208 * MIB);
    assert_eq!(
        reclaimer.decide_under(secs(55), 1, &memory(2600, 448), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 448 - 320);
    // Shown again, it is not a launch: what it reads back of that trim raises the floor and the
    // target again, up to a shown task's allowance.
    reclaimer.tasks_seen(secs(60), 1, 1);
    assert!(!reclaimer.launching());
    reclaimer.refaults(248 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), (320 + 40 + 64) * MIB);
}

#[test]
fn nfr2_the_router_counts_the_shown_tasks() {
    let (to_host, _host) = dsa_guest_channeld::to_host::channel();
    let router = Router::new(to_host, |_| Err("no agent here".to_string()));
    for task_id in [1, 2] {
        router
            .from_guest(
                Peer(10),
                frame(Body::TaskUpdated(TaskUpdated {
                    task_id,
                    package_name: format!("org.example.app{task_id}"),
                    ..Default::default()
                })),
            )
            .unwrap();
    }
    // Until the host says which windows it shows, every task in use counts as shown.
    assert_eq!(router.tasks_shown(), 2);
    // The host minimized task 1's window; a task it names that has ended does not count.
    router.from_host(&frame(Body::TasksShown(TasksShown {
        task_ids: vec![2, 9],
    })));
    assert_eq!(router.tasks_shown(), 1);
    assert_eq!(router.tasks_in_use(), 2);
    router.from_host(&frame(Body::ScreenState(ScreenState { on: false })));
    assert_eq!(router.tasks_shown(), 0);
    // A host that connects again says again which windows it shows.
    router.host_connected();
    assert_eq!(router.tasks_shown(), 2);
}

#[test]
fn nfr1_one_shown_app_keeps_at_most_160_mib_of_page_cache_unless_its_trims_are_read_back() {
    // The owner's PC, 1.0.1-dev.42, FLO open: the trim left a 160 MiB floor and the page cache
    // stood at 272 MiB, while every file page the processes mapped came to 92 MiB. A 64 MiB
    // floor, as with no app open, 96 MiB for each shown task and 32 for each minimized one: what
    // an app reads back look by look keeps at most 160 MiB for one shown app.
    let policy = ReclaimPolicy::default();
    assert_eq!(policy.keep_cache_kb, 64 * MIB);
    assert_eq!(policy.keep_cache_kb, policy.idle_keep_cache_kb);
    assert_eq!(policy.task_cache_kb, 96 * MIB);
    assert_eq!(policy.minimized_task_cache_kb, 32 * MIB);
    assert_eq!(target_after_refaults_with(policy, 1, 1, 20), 64 + 96);
    assert_eq!(target_after_refaults_with(policy, 1, 0, 20), 64 + 32);
    assert_eq!(target_after_refaults_with(policy, 2, 2, 20), 64 + 2 * 96);
    assert_eq!(target_after_refaults_with(policy, 2, 1, 20), 64 + 96 + 32);
    // The cap still holds: eight shown tasks reach it, more add nothing.
    assert_eq!(target_after_refaults_with(policy, 7, 7, 40), 64 + 7 * 96);
    assert_eq!(target_after_refaults_with(policy, 8, 8, 40), 768);
    assert_eq!(target_after_refaults_with(policy, 9, 9, 40), 768);
}

#[test]
fn nfr1_with_no_task_in_use_the_page_cache_floor_is_64_mib() {
    // The owner's PC, 1.0.1-dev.37, no app open: the trim kept 160 to 224 MiB of page cache
    // between idle reclaims, a floor set from a memory audit of 1.0.1-dev.7, before the system
    // partitions were mapped straight from the host. With no app there is no working set to keep
    // it for; with an app the floor is the same, and what it reads back raises the target.
    let policy = ReclaimPolicy::default();
    assert_eq!(policy.idle_keep_cache_kb, 64 * MIB);
    assert_eq!(policy.keep_cache_kb, 64 * MIB);
    let with = |cached: u64, anon: u64| MemInfo {
        anon_pages_kb: anon * MIB,
        ..memory(3000, cached)
    };
    let mut reclaimer = Reclaimer::new(policy);
    assert_eq!(
        reclaimer.decide_under(secs(0), 0, &with(400, 300), false),
        Some(Reason::Idle)
    );
    assert_eq!(reclaimer.working_set_target_kb(), 64 * MIB);
    // Under the floor and a trim's worth above it: kept.
    assert_eq!(
        reclaimer.decide_under(secs(5), 0, &with(100, 200), false),
        None
    );
    // Background work reads files back: the trim takes the cache back down to 64 MiB.
    assert_eq!(
        reclaimer.decide_under(secs(10), 0, &with(200, 140), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 200 - 64);
    // An app opens: its working set starts from the floor, and the trim waits for it to settle.
    reclaimer.tasks_seen(secs(20), 1, 1);
    assert_eq!(
        reclaimer.decide_under(secs(20), 1, &with(200, 300), false),
        None
    );
    assert_eq!(reclaimer.working_set_target_kb(), 64 * MIB);
    assert_eq!(
        reclaimer.decide_under(secs(60), 1, &with(250, 300), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 250 - 64);
}

#[test]
fn nfr1_with_one_app_shown_a_trim_brings_the_cache_down_to_160_mib() {
    let mut reclaimer = Reclaimer::new(ReclaimPolicy::default());
    reclaimer.tasks_seen(secs(0), 1, 1);
    assert_eq!(
        reclaimer.decide_under(secs(0), 1, &memory(3000, 100), false),
        None
    );
    for step in 0..=10 {
        reclaimer.tasks_seen(secs(5 * step), 1, 1);
        reclaimer.refaults(step * 20 * MIB);
    }
    assert_eq!(reclaimer.working_set_target_kb(), 160 * MIB);
    // Settled, reading back only a little (8 MiB in the look, the app's background reading,
    // which neither raises the target nor lets it fall): the cache above the allowance goes back
    // at once. A look that reads nothing back would let the target fall a step below it first.
    reclaimer.tasks_seen(secs(120), 1, 1);
    reclaimer.refaults(208 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 160 * MIB);
    assert_eq!(
        reclaimer.decide_under(secs(120), 1, &memory(2600, 448), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 448 - 160);
}

#[test]
fn nfr1_trim_keeps_the_shown_apps_anonymous_memory() {
    use dsa_guest_channeld::reclaim::{
        HIDDEN_TRIM_SWAPPINESS, SHOWN_TRIM_SWAPPINESS, TRIM_SWAPPINESS_PROPERTY,
    };
    assert!(TRIM_SWAPPINESS_PROPERTY.starts_with("vendor."));
    // The owner's PC, YouTube and FLO shown, YouTube playing: one trim at swappiness 30 took the
    // apps' memory from 315 to 133 MiB, and it was back at 315 within 20 s. While a window is
    // shown the trim takes page cache only; with none shown, a little cold anonymous memory too.
    assert_eq!(SHOWN_TRIM_SWAPPINESS, 0);
    assert_eq!(HIDDEN_TRIM_SWAPPINESS, 30);
    let mut reclaimer = Reclaimer::new(ReclaimPolicy::default());
    assert_eq!(reclaimer.trim_swappiness(), HIDDEN_TRIM_SWAPPINESS);
    let cache = memory(1400, 800);
    for (t, shown) in [(0, 2), (5, 1)] {
        assert_eq!(
            look(&mut reclaimer, t, 2, shown, 0, &cache),
            Some(Reason::Gradual)
        );
        assert_eq!(
            reclaimer.trim_swappiness(),
            SHOWN_TRIM_SWAPPINESS,
            "{shown} shown"
        );
    }
    // Both minimized: no app on screen reads its memory back at once.
    assert_eq!(
        look(&mut reclaimer, 10, 2, 0, 0, &cache),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_swappiness(), HIDDEN_TRIM_SWAPPINESS);
    // Until the host says which windows it shows, every task in use counts as shown.
    let mut untold = Reclaimer::new(ReclaimPolicy::default());
    assert_eq!(
        untold.decide_under(secs(0), 1, &cache, false),
        Some(Reason::Gradual)
    );
    assert_eq!(untold.trim_swappiness(), SHOWN_TRIM_SWAPPINESS);
    // An app closing while another opens trims page cache only, for the opening app's sake.
    let mut opening = Reclaimer::new(ReclaimPolicy::default());
    opening.tasks_seen(secs(0), 1, 1);
    opening.decide_under(secs(0), 1, &memory(3000, 200), false);
    opening.tasks_seen(secs(10), 2, 2);
    opening.decide_under(secs(10), 2, &memory(2500, 200), false);
    opening.tasks_seen(secs(15), 1, 1);
    assert_eq!(
        opening.app_closed(secs(15), 1, &memory(2400, 900)),
        Some(Reason::Gradual)
    );
    assert_eq!(opening.trim_swappiness(), SHOWN_TRIM_SWAPPINESS);
}

/// The owner's PC with YouTube and FLO shown, under the default policy: the target has risen to
/// what two shown windows may keep (256 MiB), and a trim at 20 s takes the 544 MiB above it.
/// Every look after reads back 8 MiB, too little to raise the target or to let it fall. Returns
/// the refault count, in MiB.
fn two_windows_trimmed(reclaimer: &mut Reclaimer) -> u64 {
    assert_eq!(look(reclaimer, 0, 2, 2, 0, &memory(2000, 100)), None);
    for (t, refaults) in [(5, 20), (10, 40), (15, 60)] {
        look(reclaimer, t, 2, 2, refaults, &memory(2000, 100));
    }
    assert_eq!(reclaimer.working_set_target_kb(), (64 + 2 * 96) * MIB);
    assert_eq!(
        look(reclaimer, 20, 2, 2, 68, &memory(1400, 800)),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 800 - 256);
    68
}

#[test]
fn nfr1_trim_backs_off_while_trimmed_cache_refaults() {
    // The owner's PC: a trim every 19 s, each taking some 450 MiB that was read straight back,
    // so the cache went from 600 to 1050 MiB down to 190 to 430 and back above 600 within 20 s.
    let mut reclaimer = Reclaimer::new(ReclaimPolicy::default());
    let mut refaults = two_windows_trimmed(&mut reclaimer);
    assert_eq!(reclaimer.trim_backoff(), Duration::ZERO);
    // 300 MiB of it comes back on the next look: the two apps use it. The target rises to what
    // the trim left plus what came back, past the allowance of two windows, and stays there.
    refaults += 300;
    assert_eq!(
        look(&mut reclaimer, 25, 2, 2, refaults, &memory(1600, 500)),
        None
    );
    assert_eq!(reclaimer.working_set_target_kb(), (256 + 300) * MIB);
    assert_eq!(reclaimer.trim_backoff(), secs(60));
    // The cache fills up again, but the next trim waits a minute after the last one, and the
    // target does not fall back while the apps keep reading.
    let full = memory(1400, 800);
    for t in (30..80).step_by(5) {
        refaults += 8;
        assert_eq!(
            look(&mut reclaimer, t, 2, 2, refaults, &full),
            None,
            "{t} s"
        );
        assert_eq!(reclaimer.working_set_target_kb(), 556 * MIB, "{t} s");
    }
    refaults += 8;
    assert_eq!(
        look(&mut reclaimer, 80, 2, 2, refaults, &full),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 800 - 556);
    // That one comes back too: the target rises to the most any working set keeps, and the
    // wait doubles.
    refaults += 244;
    assert_eq!(
        look(&mut reclaimer, 85, 2, 2, refaults, &memory(1400, 700)),
        None
    );
    assert_eq!(reclaimer.working_set_target_kb(), 768 * MIB);
    assert_eq!(reclaimer.trim_backoff(), secs(120));
    let fuller = memory(1300, 900);
    for t in (90..200).step_by(5) {
        refaults += 8;
        assert_eq!(
            look(&mut reclaimer, t, 2, 2, refaults, &fuller),
            None,
            "{t} s"
        );
    }
    refaults += 8;
    assert_eq!(
        look(&mut reclaimer, 200, 2, 2, refaults, &fuller),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 900 - 768);
    // However often trims come back, the wait stops at ten minutes.
    let mut last = 200;
    for _ in 0..8 {
        refaults += 200;
        reclaimer.refaults(refaults * MIB);
        let t = last + reclaimer.trim_backoff().as_secs();
        refaults += 8;
        assert_eq!(
            look(&mut reclaimer, t, 2, 2, refaults, &fuller),
            Some(Reason::Gradual),
            "{t} s"
        );
        last = t;
    }
    assert_eq!(reclaimer.trim_backoff(), secs(600));
}

#[test]
fn nfr1_trim_waits_for_one_shown_app_to_start_and_backs_off_while_its_cache_comes_back() {
    // The owner's PC, direct-mapped boot, only Settings open: a trim every 10 s in its first
    // minute (365 -> 173 MiB, then 75 MiB more), the app's memory going to zram each time, and
    // free page reporting at 1489 MiB a minute. And 1.0.1-dev.42, FLO: a trim of 276 MiB 41 s
    // after it opened, read back within 10 s.
    let mut reclaimer = Reclaimer::new(ReclaimPolicy::default());
    assert_eq!(look(&mut reclaimer, 0, 0, 0, 0, &memory(3000, 100)), None);
    let opened = memory(2600, 365);
    // No trim while it launches, though it has settled for 30 s.
    for t in (5..65).step_by(5) {
        assert_eq!(look(&mut reclaimer, t, 1, 1, 0, &opened), None, "{t} s");
        assert!(reclaimer.launching(), "{t} s");
    }
    // The first look after the launch takes what it read once.
    assert_eq!(
        look(&mut reclaimer, 65, 1, 1, 0, &opened),
        Some(Reason::Gradual)
    );
    assert!(!reclaimer.launching());
    assert_eq!(reclaimer.trim_mib(), 365 - 64);
    assert_eq!(reclaimer.trim_swappiness(), 0);
    // It reads back a quarter of that: the target rises with what came back, and the next trim
    // waits a minute rather than taking the same files again.
    let mut refaults = 80;
    assert_eq!(
        look(&mut reclaimer, 70, 1, 1, refaults, &memory(2700, 211)),
        None
    );
    assert_eq!(reclaimer.working_set_target_kb(), 160 * MIB);
    assert_eq!(reclaimer.trim_backoff(), secs(60));
    let refilled = memory(2600, 300);
    for t in (75..125).step_by(5) {
        refaults += 8;
        assert_eq!(
            look(&mut reclaimer, t, 1, 1, refaults, &refilled),
            None,
            "{t} s"
        );
    }
    refaults += 8;
    assert_eq!(
        look(&mut reclaimer, 125, 1, 1, refaults, &refilled),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 300 - 160);
}

#[test]
fn nfr1_a_launch_past_the_ceiling_is_trimmed_anyway() {
    // However long the launch, the page cache does not pile up past the ceiling for it.
    let policy = ReclaimPolicy::default();
    let mut reclaimer = Reclaimer::new(policy);
    assert_eq!(look(&mut reclaimer, 0, 0, 0, 0, &memory(3000, 100)), None);
    let ceiling = policy.backoff_ceiling_kb / MIB;
    for t in (5..35).step_by(5) {
        look(&mut reclaimer, t, 1, 1, 0, &memory(1000, ceiling - 1));
    }
    assert!(reclaimer.launching());
    assert_eq!(
        look(&mut reclaimer, 35, 1, 1, 0, &memory(1000, ceiling - 1)),
        None
    );
    assert_eq!(
        look(&mut reclaimer, 40, 1, 1, 0, &memory(1000, ceiling)),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), ceiling - 64);
}

#[test]
fn nfr1_a_backed_off_trim_still_takes_cache_nobody_reads_back() {
    let mut reclaimer = Reclaimer::new(ReclaimPolicy::default());
    let mut refaults = two_windows_trimmed(&mut reclaimer);
    refaults += 300;
    look(&mut reclaimer, 25, 2, 2, refaults, &memory(1600, 500));
    assert_eq!(reclaimer.trim_backoff(), secs(60));
    // A minute later the cache is back at 800 MiB, this time with files read once.
    let full = memory(1400, 800);
    assert_eq!(
        look(&mut reclaimer, 80, 2, 2, refaults, &full),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 800 - 556);
    for t in (85..140).step_by(5) {
        look(&mut reclaimer, t, 2, 2, refaults, &memory(1400, 700));
    }
    // The next trim finds that nothing of the last came back: the wait ends, and the target
    // starts back down, so cold cache goes back on every look again.
    assert_eq!(
        look(&mut reclaimer, 140, 2, 2, refaults, &full),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_backoff(), Duration::ZERO);
    assert_eq!(
        look(&mut reclaimer, 145, 2, 2, refaults, &full),
        Some(Reason::Gradual)
    );
    assert!(reclaimer.working_set_target_kb() < 556 * MIB);
    // A window minimized: what its reads proved is no longer kept for it.
    let mut minimized = Reclaimer::new(ReclaimPolicy::default());
    let refaults = two_windows_trimmed(&mut minimized) + 300;
    look(&mut minimized, 25, 2, 2, refaults, &memory(1600, 500));
    assert_eq!(minimized.working_set_target_kb(), 556 * MIB);
    minimized.tasks_seen(secs(30), 2, 1);
    assert_eq!(minimized.working_set_target_kb(), (64 + 96 + 32) * MIB);
    assert_eq!(minimized.trim_backoff(), Duration::ZERO);
}

#[test]
fn nfr1_a_backed_off_trim_does_not_let_the_cache_grow_without_bound() {
    let policy = ReclaimPolicy::default();
    let mut reclaimer = Reclaimer::new(policy);
    let mut refaults = two_windows_trimmed(&mut reclaimer);
    refaults += 300;
    look(&mut reclaimer, 25, 2, 2, refaults, &memory(1600, 500));
    assert_eq!(reclaimer.trim_backoff(), secs(60));
    // Inside the wait the cache passes the ceiling: the trim runs anyway, down to the target.
    let ceiling = policy.backoff_ceiling_kb / MIB;
    assert_eq!(ceiling, 1024);
    refaults += 8;
    assert_eq!(
        look(
            &mut reclaimer,
            30,
            2,
            2,
            refaults,
            &memory(1000, ceiling - 1)
        ),
        None
    );
    refaults += 8;
    assert_eq!(
        look(
            &mut reclaimer,
            35,
            2,
            2,
            refaults,
            &memory(1000, ceiling + 76)
        ),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), ceiling + 76 - 556);
    // All of it comes back: still no more than the most any working set keeps.
    refaults += 448;
    look(&mut reclaimer, 40, 2, 2, refaults, &memory(1000, 600));
    assert_eq!(reclaimer.working_set_target_kb(), policy.keep_cache_max_kb);
    assert!(policy.backoff_ceiling_kb >= policy.keep_cache_max_kb + policy.min_trim_kb);
}

#[test]
fn nfr1_the_trim_log_says_what_was_read_back_since_the_last_trim() {
    use dsa_guest_channeld::reclaim::{trim_counters_line, VmCounters};
    let first = VmCounters::parse(
        "workingset_refault_anon 9\nworkingset_refault_file 25600\npgpgin 409600\n\
         pgpgout 7\npswpin 256\npswpout 2560\n",
        4,
    );
    assert_eq!(first.refault_file_kb, 100 * MIB);
    assert_eq!(first.read_kb, 400 * MIB);
    assert_eq!(first.swap_in_kb, MIB);
    assert_eq!(first.swap_out_kb, 10 * MIB);
    let second = VmCounters::parse(
        "workingset_refault_file 140800\npgpgin 1024000\npswpin 1280\npswpout 48640\n",
        4,
    );
    let line = trim_counters_line(Some(&first), &second);
    assert!(line.starts_with("since the last trim:"), "{line}");
    assert!(
        line.contains("450 MiB of evicted page cache read back"),
        "{line}"
    );
    assert!(line.contains("600 MiB read from block devices"), "{line}");
    assert!(line.contains("4 MiB swapped in"), "{line}");
    assert!(line.contains("180 MiB swapped out"), "{line}");
    // The first trim counts from the boot.
    let line = trim_counters_line(None, &first);
    assert!(line.starts_with("since the boot:"), "{line}");
    assert!(
        line.contains("100 MiB of evicted page cache read back"),
        "{line}"
    );
    // A line the kernel lacks counts as nothing.
    assert_eq!(
        VmCounters::parse("nr_free_pages 1\n", 4),
        VmCounters::default()
    );
}

#[test]
fn nfr2_with_no_app_open_a_trim_whose_cache_comes_back_backs_off_from_the_first_trim() {
    // The owner's PC, 1.0.1-dev.39, no app open: from 38 s to 123 s after the boot a trim ran on
    // every look ("wait between trims 0 s", working set target 64 MiB), and each time 56 to 594
    // MiB of what it took was read back before the next one: some 2.2 GB in 90 s, while the
    // page cache stayed where it was. With no task in use the trim never waited, and Android
    // had not settled after its boot, so nothing it read back counted. Here the guest reads 70
    // MiB of what each trim took back on the look after it and fills the cache back to 214 MiB.
    let policy = ReclaimPolicy::default();
    let mut reclaimer = Reclaimer::new(policy);
    reclaimer.booted(false);
    reclaimer.refaults(0);
    let guest = MemInfo {
        anon_pages_kb: 120 * MIB,
        ..memory(1500, 214)
    };
    let mut trims = Vec::new();
    let mut refaults = 0;
    let mut trimmed_last_look = false;
    let mut highest_target = 0;
    for t in (32..632).step_by(5) {
        if trimmed_last_look {
            refaults += 70;
        }
        reclaimer.booted(true);
        reclaimer.tasks_seen(secs(t), 0, 0);
        reclaimer.refaults(refaults * MIB);
        let reason = reclaimer.decide_under(secs(t), 0, &guest, false);
        if t == 32 {
            assert_eq!(reason, Some(Reason::Idle));
        }
        trimmed_last_look = reason == Some(Reason::Gradual);
        if trimmed_last_look {
            trims.push(t);
        }
        if t == 42 {
            // The first trim came back on the look after it: the next waits a minute, though
            // Android is still settling after its boot and no app is open.
            assert_eq!(reclaimer.trim_backoff(), secs(60));
        }
        highest_target = highest_target.max(reclaimer.working_set_target_kb());
    }
    assert_eq!(trims.first(), Some(&37));
    // A trim every look would be 120 in these ten minutes.
    assert!(trims.len() <= 6, "{trims:?}");
    for pair in trims.windows(2) {
        assert!(pair[1] - pair[0] >= 60, "{trims:?}");
    }
    // Once Android has settled, what comes back raises the floor with no app open too, but never
    // past what an idle guest may keep.
    assert!(
        highest_target > policy.idle_keep_cache_kb,
        "{highest_target}"
    );
    assert!(
        highest_target <= policy.idle_keep_cache_max_kb,
        "{highest_target}"
    );
}

#[test]
fn nfr2_an_idle_guest_keeps_at_most_160_mib_of_page_cache_for_what_it_reads_back() {
    // With no app the floor is 64 MiB; what trims read back may raise it to 160 MiB, what one
    // shown app may keep, and no further: a guest with no app does not keep more cache than one
    // with an app.
    let policy = ReclaimPolicy::default();
    assert_eq!(policy.idle_keep_cache_kb, 64 * MIB);
    assert_eq!(policy.idle_keep_cache_max_kb, 160 * MIB);
    assert_eq!(
        policy.idle_keep_cache_max_kb,
        policy.keep_cache_kb + policy.task_cache_kb
    );
    let mut reclaimer = Reclaimer::new(policy);
    reclaimer.refaults(0);
    let guest = |cached: u64| MemInfo {
        anon_pages_kb: 100 * MIB,
        ..memory(3000, cached)
    };
    assert_eq!(
        reclaimer.decide_under(secs(0), 0, &guest(400), false),
        Some(Reason::Idle)
    );
    // Past the full reclaim's own settling: the cache grows back with files read once.
    for t in (5..40).step_by(5) {
        reclaimer.refaults(0);
        reclaimer.decide_under(secs(t), 0, &guest(100), false);
    }
    assert_eq!(
        reclaimer.decide_under(secs(40), 0, &guest(400), false),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 400 - 64);
    // 300 MiB of it comes back: the floor rises to the most an idle guest keeps.
    reclaimer.refaults(300 * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), 160 * MIB);
    assert_eq!(reclaimer.trim_backoff(), secs(60));
    // An app opens: its floor and allowance as before, nothing of the idle guest's carried over.
    reclaimer.tasks_seen(secs(45), 1, 1);
    reclaimer.refaults(300 * MIB);
    reclaimer.decide_under(secs(45), 1, &guest(200), false);
    assert_eq!(reclaimer.working_set_target_kb(), 160 * MIB);
}

#[test]
fn nfr2_the_idle_reclaim_repeats_at_most_every_three_minutes_and_waits_longer_while_memory_comes_straight_back(
) {
    // The owner's PC, 1.0.1-dev.39, no app open: ten idle reclaims in ten minutes, the last six
    // 10 to 90 s apart. Each left some 80 MiB reclaimable, and 40 s later it was back near
    // 195 MiB: the processes still running read their pages back from zram and their files
    // from the disk, so what each reclaim returned did not last.
    let policy = ReclaimPolicy::default();
    assert_eq!(policy.idle_repeat, secs(180));
    assert_eq!(policy.idle_repeat_max, secs(24 * 60));
    let mut reclaimer = Reclaimer::new(policy);
    let mut idle = Vec::new();
    let mut last: Option<u64> = None;
    for t in (0..3600).step_by(5) {
        let grown_back = last.is_none_or(|last| t - last >= 40);
        let memory = anon_only(if grown_back { 195 } else { 80 });
        if reclaimer.decide_under(secs(t), 0, &memory, false) == Some(Reason::Idle) {
            idle.push(t);
            last = Some(t);
        }
    }
    // Three minutes after the first, then twice as long each time the memory was back before the
    // wait ended, up to 24 minutes: 5 in the hour, where the dev.39 rule ran 90.
    assert_eq!(idle, [0, 180, 540, 1260, 2700]);
    assert_eq!(reclaimer.idle_regrown_after(), Some(secs(40)));
    assert_eq!(reclaimer.idle_repeat_wait(), secs(24 * 60));

    // A reclaim whose saving outlasts the wait keeps the wait at three minutes.
    let mut lasting = Reclaimer::new(policy);
    assert_eq!(
        lasting.decide_under(secs(0), 0, &anon_only(195), false),
        Some(Reason::Idle)
    );
    for t in (5..300).step_by(5) {
        assert_eq!(
            lasting.decide_under(secs(t), 0, &anon_only(80), false),
            None,
            "{t} s"
        );
    }
    assert_eq!(
        lasting.decide_under(secs(300), 0, &anon_only(195), false),
        Some(Reason::Idle)
    );
    assert_eq!(lasting.idle_regrown_after(), Some(secs(300)));
    assert_eq!(lasting.idle_repeat_wait(), secs(180));
    // An app opening starts a new idle stretch, and its wait starts at three minutes again.
    assert_eq!(
        lasting.decide_under(secs(305), 1, &anon_only(80), false),
        None
    );
    assert_eq!(lasting.idle_repeat_wait(), secs(180));
}

#[test]
fn nfr1_a_trim_read_back_within_a_minute_raises_the_target_by_all_that_came_back() {
    // The owner's PC, 1.0.1-dev.42, FLO open: a trim's cache came back over several looks, and
    // the target held what the first quarter showed, so the next trim took the rest again.
    // Here one shown app reads back 40 MiB of a 236 MiB trim on each look for 25 s.
    let policy = ReclaimPolicy::default();
    assert_eq!(policy.readback_window, secs(60));
    let mut reclaimer = Reclaimer::new(policy);
    assert_eq!(look(&mut reclaimer, 0, 1, 1, 0, &memory(3000, 100)), None);
    assert_eq!(
        look(&mut reclaimer, 5, 1, 1, 0, &memory(2600, 300)),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_mib(), 300 - 64);
    let mut refaults = 0;
    for t in [10, 15] {
        refaults += 40;
        look(&mut reclaimer, t, 1, 1, refaults, &memory(2600, 150));
        assert_eq!(reclaimer.take_read_back_learnt(), None, "{t} s");
    }
    // A quarter is back: the next trim waits, and the target holds the allowance of one app.
    assert_eq!(reclaimer.trim_backoff(), secs(60));
    assert_eq!(reclaimer.working_set_target_kb(), 160 * MIB);
    // Half is back: the target is what the trim left plus all that came back, past the
    // allowance, and it follows what keeps coming back within the minute.
    refaults += 40;
    look(&mut reclaimer, 20, 1, 1, refaults, &memory(2600, 190));
    let learnt = reclaimer.take_read_back_learnt().expect("learnt at 20 s");
    assert_eq!(learnt.took_kb, 236 * MIB);
    assert_eq!(learnt.back_kb, 120 * MIB);
    assert_eq!(learnt.need_kb, (64 + 120) * MIB);
    assert_eq!(reclaimer.working_set_target_kb(), (64 + 120) * MIB);
    for t in [25, 30] {
        refaults += 40;
        look(&mut reclaimer, t, 1, 1, refaults, &memory(2600, 250));
    }
    assert_eq!(reclaimer.working_set_target_kb(), (64 + 200) * MIB);
    assert_eq!(
        reclaimer.take_read_back_learnt().map(|l| l.back_kb),
        Some(200 * MIB)
    );
    // A look past the minute does not count toward that trim.
    for t in (35..70).step_by(5) {
        look(&mut reclaimer, t, 1, 1, refaults, &memory(2600, 264));
    }
    refaults += 40;
    look(&mut reclaimer, 70, 1, 1, refaults, &memory(2600, 300));
    assert_eq!(reclaimer.take_read_back_learnt(), None);
    assert_eq!(reclaimer.working_set_target_kb(), (64 + 200) * MIB);
    // Once the wait is over, the cache refilled with what came back is not trimmed again.
    assert_eq!(
        look(&mut reclaimer, 75, 1, 1, refaults, &memory(2600, 300)),
        None
    );
}

#[test]
fn nfr1_a_trim_that_would_mostly_be_read_back_waits() {
    // One shown app reads back 10 MiB of evicted page cache on every look: too little for a
    // look to raise the target, but 120 MiB a minute. A trim of 136 MiB would mostly come back.
    let mut reclaimer = Reclaimer::new(ReclaimPolicy::default());
    assert_eq!(look(&mut reclaimer, 0, 1, 1, 0, &memory(3000, 100)), None);
    let mut refaults = 0;
    for t in (5..65).step_by(5) {
        refaults += 10;
        assert_eq!(
            look(&mut reclaimer, t, 1, 1, refaults, &memory(3000, 100)),
            None
        );
        assert_eq!(reclaimer.trim_skipped(), None, "{t} s");
    }
    assert_eq!(reclaimer.working_set_target_kb(), 64 * MIB);
    refaults += 10;
    assert_eq!(
        look(&mut reclaimer, 65, 1, 1, refaults, &memory(2600, 200)),
        None
    );
    let skipped = reclaimer.trim_skipped().expect("the trim waited");
    assert_eq!(skipped.read_back_kb, 120 * MIB);
    assert_eq!(skipped.would_take_kb, 136 * MIB);
    assert_eq!(skipped.target_kb, 64 * MIB);
    // Cache past twice what came back in the last minute is mostly cache nobody reads: it goes.
    refaults += 10;
    assert_eq!(
        look(&mut reclaimer, 70, 1, 1, refaults, &memory(2600, 400)),
        Some(Reason::Gradual)
    );
    assert_eq!(reclaimer.trim_skipped(), None);
    assert_eq!(reclaimer.trim_mib(), 400 - 64);
}

#[test]
fn nfr3_the_disk_stall_trigger_wakes_the_reclaim_at_most_once_in_the_longest_window() {
    use dsa_guest_channeld::reclaim::IO_TRIGGER;
    // "some <threshold us> <window us>": the first wait on a disk in a quiet guest wakes the
    // reclaim at once, and a guest that keeps reading wakes it once a window. The kernel takes
    // windows up to 10 s (WINDOW_MAX_US in kernel/sched/psi.c), and from a process without
    // CAP_SYS_RESOURCE only multiples of 2 s; 10 s is both, so a busy guest wakes it half as
    // often as the 5 s pace of the looks, and the counts kept in looks follow the time between
    // them (nfr3_quiet_looks_the_daemon_did_not_make_lower_the_working_set_target_as_on_the_clock).
    let parts: Vec<&str> = IO_TRIGGER.split(' ').collect();
    assert_eq!(parts.len(), 3, "{IO_TRIGGER}");
    assert_eq!(parts[0], "some");
    assert_eq!(parts[1], "1", "the least stall the kernel takes");
    let window: u64 = parts[2].parse().unwrap();
    assert_eq!(window, 10_000_000, "the longest window the kernel takes");
    assert_eq!(
        window % 2_000_000,
        0,
        "a window an unprivileged trigger may use"
    );
}
