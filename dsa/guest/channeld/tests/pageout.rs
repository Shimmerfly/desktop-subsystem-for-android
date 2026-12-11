//! When the daemon pages an app that no window shows back out to zram after something woke it.

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::time::Duration;

use dsa_guest_channeld::pageout::{
    anonymous_ranges, cpu_ticks, eligible, has_window, is_exiting, is_google_play, skip_reason,
    state, watch, Pageout, PageoutPolicy, ProcessSample, Recheck, Status, Wake, Wakes, PAGEOUT_GAP,
    QUIET_AFTER_WAKE,
};
use dsa_guest_channeld::router::{Peer, Router};
use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{Envelope, TaskRemoved, TaskUpdated};

const MIB: u64 = 1024;

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn gms(cpu_ticks: u64, rss_anon_mib: u64) -> ProcessSample {
    ProcessSample {
        pid: 700,
        name: "com.google.android.gms".into(),
        uid: 10_123,
        oom_score_adj: 500,
        cpu_ticks,
        rss_anon_kb: rss_anon_mib * MIB,
        exiting: false,
    }
}

fn no_windows() -> BTreeSet<String> {
    BTreeSet::new()
}

#[test]
fn nfr2_a_woken_google_play_services_is_paged_out_once_it_goes_quiet() {
    let mut pageout = Pageout::new(PageoutPolicy::default());
    // First seen: whatever it did before counts as a wake, but it has to be quiet first.
    assert!(pageout
        .look(secs(0), &[gms(100, 30)], &no_windows())
        .is_empty());
    assert!(pageout
        .look(secs(4), &[gms(100, 30)], &no_windows())
        .is_empty());
    let due = pageout.look(secs(6), &[gms(100, 30)], &no_windows());
    assert_eq!(due.len(), 1);
    assert!(due[0].google_play);
    assert_eq!(due[0].grown_kb, 30 * MIB);
    pageout.paged(700, 8 * MIB);
    // Quiet and paged out: nothing more until it wakes.
    assert!(pageout
        .look(secs(60), &[gms(100, 8)], &no_windows())
        .is_empty());

    // A wake (a dumpsys, a sync) reads 40 MiB back; it is paged out a quiet stretch later,
    // not at the next global reclaim.
    assert!(pageout
        .look(secs(62), &[gms(180, 48)], &no_windows())
        .is_empty());
    assert!(pageout
        .look(secs(64), &[gms(185, 48)], &no_windows())
        .is_empty());
    let due = pageout.look(secs(70), &[gms(185, 48)], &no_windows());
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].grown_kb, 40 * MIB);
}

#[test]
fn nfr2_a_pageout_is_rate_limited_per_process_and_per_look() {
    let policy = PageoutPolicy::default();
    let mut pageout = Pageout::new(policy);
    let other = |pid: i32, rss: u64| ProcessSample {
        pid,
        name: format!("org.example.app{pid}"),
        uid: 10_200 + pid as u32,
        oom_score_adj: 900,
        cpu_ticks: 1,
        rss_anon_kb: rss * MIB,
        exiting: false,
    };
    let all = [gms(1, 30), other(800, 50), other(801, 10)];
    pageout.look(secs(0), &all, &no_windows());
    // One process per look, the most grown first.
    let first = pageout.look(secs(6), &all, &no_windows());
    assert_eq!(first.iter().map(|t| t.pid).collect::<Vec<_>>(), [800]);
    let second = pageout.look(secs(8), &all, &no_windows());
    assert_eq!(second.iter().map(|t| t.pid).collect::<Vec<_>>(), [700]);
    let third = pageout.look(secs(10), &all, &no_windows());
    assert_eq!(third.iter().map(|t| t.pid).collect::<Vec<_>>(), [801]);
    pageout.paged(800, 0);

    // It wakes again at once: the next pageout waits for min_interval after the last.
    let mut busy = [gms(1, 30), other(800, 1), other(801, 10)];
    busy[1].cpu_ticks = 2;
    busy[1].rss_anon_kb = 40 * MIB;
    pageout.look(secs(12), &busy, &no_windows());
    assert!(pageout.look(secs(20), &busy, &no_windows()).is_empty());
    let due = pageout.look(secs(6) + policy.min_interval, &busy, &no_windows());
    assert_eq!(due.iter().map(|t| t.pid).collect::<Vec<_>>(), [800]);
    // A wake that brought back less than min_growth_kb is left alone.
    let mut small = busy;
    small[1].cpu_ticks = 3;
    small[1].rss_anon_kb = 40 * MIB + 1024;
    pageout.paged(800, 40 * MIB);
    pageout.look(secs(100), &small, &no_windows());
    assert!(pageout.look(secs(200), &small, &no_windows()).is_empty());
}

#[test]
fn nfr2_the_foreground_app_and_a_process_with_a_window_are_never_paged_out() {
    let windows: BTreeSet<String> = ["org.example.notes".to_string()].into();
    let app = |name: &str, adj: i32| ProcessSample {
        pid: 900,
        name: name.into(),
        uid: 10_300,
        oom_score_adj: adj,
        cpu_ticks: 0,
        rss_anon_kb: 100 * MIB,
        exiting: false,
    };
    // A window's package, in its main process and its others.
    assert!(!eligible(&app("org.example.notes", 900), &windows));
    assert!(!eligible(&app("org.example.notes:sync", 900), &windows));
    assert!(!eligible(&app("org.example.notes.remote", 900), &windows));
    assert!(eligible(&app("org.example.notesextra", 900), &windows));
    // The foreground app and what the user sees.
    assert!(!eligible(&app("org.example.player", 0), &windows));
    assert!(!eligible(&app("org.example.player", 100), &windows));
    assert!(!eligible(&app("org.example.player", 199), &windows));
    // Perceptible or lower.
    assert!(eligible(&app("org.example.player", 200), &windows));
    assert!(eligible(&app("org.example.player", 999), &windows));
    // Google Play services from visible up, as the system binds it without anything to show.
    assert!(eligible(
        &app("com.google.android.gms.persistent", 100),
        &windows
    ));
    assert!(!eligible(
        &app("com.google.android.gms.persistent", 0),
        &windows
    ));
    assert!(!eligible(
        &app("com.google.android.gms.persistent", -800),
        &windows
    ));
    // The system's own processes are not apps.
    let mut system = app("system_server", 900);
    system.uid = 1000;
    assert!(!eligible(&system, &windows));
    let mut second_user = app("org.example.player", 900);
    second_user.uid = 1_010_300;
    assert!(eligible(&second_user, &windows));

    let mut pageout = Pageout::new(PageoutPolicy::default());
    let shown = [app("org.example.notes", 900)];
    pageout.look(secs(0), &shown, &windows);
    assert!(pageout.look(secs(60), &shown, &windows).is_empty());
    // Its window closed: now it may go.
    assert_eq!(pageout.look(secs(62), &shown, &no_windows()).len(), 1);
}

#[test]
fn nfr1_the_pageouts_due_together_are_one_batch() {
    let mut pageout = Pageout::new(PageoutPolicy::default());
    let other = ProcessSample {
        pid: 800,
        name: "org.example.notes".into(),
        ..gms(1, 20)
    };
    let all = [gms(1, 30), other];
    pageout.look(secs(0), &all, &no_windows());
    // Both fall due at once and go out one a look: the batch is over with the last of them.
    assert_eq!(pageout.look(secs(6), &all, &no_windows()).len(), 1);
    assert!(!pageout.batch_over(secs(6)));
    assert_eq!(pageout.look(secs(8), &all, &no_windows()).len(), 1);
    assert!(pageout.batch_over(secs(8)));
}

#[test]
fn nfr2_google_play_services_is_known_by_its_process_names() {
    for name in [
        "com.google.android.gms",
        "com.google.android.gms.unstable",
        "com.google.android.gms:snet",
        "com.android.vending",
        "com.android.vending:background",
        "com.google.process.gapps",
    ] {
        assert!(is_google_play(name), "{name}");
    }
    for name in [
        "com.android.settings",
        "org.example.app",
        "com.android.vendingx",
    ] {
        assert!(!is_google_play(name), "{name}");
    }
    let windows: BTreeSet<String> = ["com.google.android.gms".to_string()].into();
    assert!(has_window("com.google.android.gms.ui", &windows));
}

#[test]
fn nfr1_resident_services_are_paged_out_after_they_wake_like_google_play_services() {
    use dsa_guest_channeld::pageout::{is_resident_service, NETWORK_STACK_UID};
    // The owner's PC, 1.0.1-dev.37, idle: android.ext.services (bound by the system at
    // oom_score_adj 100), the media provider (a persistent service, -700) and the network stack
    // (persistent, uid 1073, -800) held 10, 12 and 11 MiB resident, and none was ever paged out.
    let service = |pid: i32, name: &str, uid: u32, adj: i32, cpu: u64, rss: u64| ProcessSample {
        pid,
        name: name.into(),
        uid,
        oom_score_adj: adj,
        cpu_ticks: cpu,
        rss_anon_kb: rss * MIB,
        exiting: false,
    };
    let ext = |cpu, rss| service(1132, "android.ext.services", 10_103, 100, cpu, rss);
    let media = |cpu, rss| {
        service(
            1160,
            "com.android.providers.media.module",
            10_092,
            -700,
            cpu,
            rss,
        )
    };
    let network = |cpu, rss| {
        service(
            955,
            "com.android.networkstack.process",
            NETWORK_STACK_UID,
            -800,
            cpu,
            rss,
        )
    };
    assert_eq!(NETWORK_STACK_UID, 1073);
    for name in [
        "android.ext.services",
        "com.google.android.ext.services",
        "com.android.providers.media.module",
        "com.google.android.providers.media.module",
        "com.android.providers.media.module:transcode",
        "com.android.networkstack.process",
    ] {
        assert!(is_resident_service(name), "{name}");
    }
    for name in [
        "system_server",
        "com.android.systemui",
        "android.ext.servicesx",
        "com.android.networkstack.tethering",
    ] {
        assert!(!is_resident_service(name), "{name}");
    }
    // Whatever their oom_score_adj, and the network stack under its system uid.
    for sample in [ext(1, 10), media(1, 12), network(1, 11)] {
        assert!(eligible(&sample, &no_windows()), "{}", sample.name);
    }
    // Still never one that is exiting, nor the system's other processes.
    assert!(!eligible(
        &ProcessSample {
            exiting: true,
            ..media(1, 12)
        },
        &no_windows()
    ));
    assert!(!eligible(
        &service(639, "system_server", 1000, -900, 1, 180),
        &no_windows()
    ));

    // Woken, quiet for the grace period, paged out; one a look, the most grown first.
    let policy = PageoutPolicy::default();
    let mut pageout = Pageout::new(policy);
    let all = [ext(1, 10), media(1, 12), network(1, 11)];
    pageout.look(secs(0), &all, &no_windows());
    let due = pageout.look(secs(6), &all, &no_windows());
    assert_eq!(due.iter().map(|t| t.pid).collect::<Vec<_>>(), [1160]);
    pageout.paged(1160, 3 * MIB);
    // Read again right before the pageout: its importance does not hold it back.
    let quiet = Recheck {
        oom_score_adj: -700,
        cpu_ticks: 1,
        exiting: false,
    };
    assert_eq!(skip_reason(&due[0], &quiet), None);
    // The next look reads the media provider as the pageout left it, 3 MiB, with no CPU used
    // since; its pre-pageout 12 MiB would read as all 9 MiB come back.
    let after = [ext(1, 10), media(1, 3), network(1, 11)];
    assert_eq!(
        pageout
            .look(secs(8), &after, &no_windows())
            .iter()
            .map(|t| t.pid)
            .collect::<Vec<_>>(),
        [955]
    );
    // The system calls on them for the apps in use (storage, text selection, the network), so
    // a woken one waits longer than Play services before it is paged out again.
    assert!(policy.resident_min_interval >= policy.min_interval);
    assert_eq!(policy.resident_min_interval, secs(300));
    // The wake reads back part of what the pageout took (7 of 9 MiB), so the wait stays at five
    // minutes; one that reads it all back waits longer (see the test of Play services below).
    let woke = [ext(1, 10), media(2, 10), network(1, 11)];
    pageout.look(secs(20), &woke, &no_windows());
    assert_eq!(pageout.interval(1160), Some(policy.resident_min_interval));
    let between = pageout.look(secs(60), &woke, &no_windows());
    assert!(between.iter().all(|t| t.pid != 1160), "{between:?}");
    let later = pageout.look(secs(6) + policy.resident_min_interval, &woke, &no_windows());
    assert!(later.iter().any(|t| t.pid == 1160), "{later:?}");

    // If the policy refuses one, the resident services are left alone from then on, and Play
    // services are still paged out.
    let mut refused = Pageout::new(policy);
    refused.stop_resident_services();
    let mixed = [media(1, 12), gms(1, 30)];
    refused.look(secs(0), &mixed, &no_windows());
    let due = refused.look(secs(6), &mixed, &no_windows());
    assert_eq!(due.iter().map(|t| t.pid).collect::<Vec<_>>(), [700]);
    assert!(refused.look(secs(8), &mixed, &no_windows()).is_empty());
}

#[test]
fn nfr2_a_process_id_used_again_starts_over() {
    let mut pageout = Pageout::new(PageoutPolicy::default());
    pageout.look(secs(0), &[gms(1, 30)], &no_windows());
    assert_eq!(pageout.look(secs(6), &[gms(1, 30)], &no_windows()).len(), 1);
    pageout.paged(700, 0);
    let mut reused = gms(1, 30);
    reused.name = "org.example.other".into();
    reused.oom_score_adj = 900;
    assert!(pageout
        .look(secs(8), &[reused.clone()], &no_windows())
        .is_empty());
    // New to the daemon: it is quiet from here, then paged out, with no wait for the old one.
    assert_eq!(pageout.look(secs(14), &[reused], &no_windows()).len(), 1);
}

#[test]
fn nfr2_proc_files_are_read_for_cpu_time_memory_and_anonymous_ranges() {
    let stat = "700 (com.google.android.gms (x) y) S 500 500 0 0 -1 1077952832 1000 0 0 0 \
                123 45 0 0 20 0 80 0 900 0\n";
    assert_eq!(cpu_ticks(stat), Some(168));
    assert_eq!(cpu_ticks("garbage"), None);

    let status = Status::parse(
        "Name:\tgms\nUid:\t10123\t10123\t10123\t10123\nRssAnon:\t   30720 kB\nVmSwap:\t   76800 kB\n",
    );
    assert_eq!(
        status,
        Status {
            uid: 10123,
            rss_anon_kb: 30720,
            swap_kb: 76800,
            has_mm: false,
        }
    );

    let maps = "\
12c00000-32c00000 rw-p 00000000 00:00 0                                  [anon:dalvik-main space (region space)]
5600000000-5600001000 r--p 00000000 fe:00 1234                           /system/bin/app_process64
5600001000-5600002000 rw-p 00001000 fe:00 1234                           /system/bin/app_process64
7000000000-7000100000 rw-p 00000000 00:00 0                              [heap]
7000100000-7000200000 ---p 00000000 00:00 0
7000200000-7000300000 rw-p 00000000 00:00 0
7000300000-7000400000 rw-s 00000000 00:01 77                             /memfd:jit-cache (deleted)
7ffc000000-7ffc100000 rw-p 00000000 00:00 0                              [stack]
";
    assert_eq!(
        anonymous_ranges(maps),
        [
            (0x12c0_0000, 0x2000_0000),
            (0x70_0000_0000, 0x10_0000),
            (0x70_0020_0000, 0x10_0000),
        ]
    );
}

fn frame(body: Body) -> Vec<u8> {
    dsa_protocol::encode(&Envelope { body: Some(body) })
}

#[test]
fn nfr2_the_router_says_which_packages_have_a_window() {
    let (to_host, _host) = dsa_guest_channeld::to_host::channel();
    let router = Router::new(to_host, |_| Err("no agent here".to_string()));
    router
        .from_guest(
            Peer(10),
            frame(Body::TaskUpdated(TaskUpdated {
                task_id: 1,
                package_name: "org.example.notes".to_string(),
                ..Default::default()
            })),
        )
        .unwrap();
    assert_eq!(
        router.task_packages(),
        ["org.example.notes".to_string()].into()
    );
    router
        .from_guest(
            Peer(10),
            frame(Body::TaskRemoved(TaskRemoved { task_id: 1 })),
        )
        .unwrap();
    assert!(router.task_packages().is_empty());
}

#[test]
fn nfr2_an_exiting_process_is_never_paged_out() {
    // A zombie, or a process whose address space is gone, is being torn down by the kernel:
    // paging it out raced with that, and the kernel reported a bad rss-counter.
    let mut pageout = Pageout::new(PageoutPolicy::default());
    let exiting = ProcessSample {
        exiting: true,
        ..gms(100, 30)
    };
    assert!(!eligible(&exiting, &no_windows()));
    assert!(pageout
        .look(secs(0), std::slice::from_ref(&exiting), &no_windows())
        .is_empty());
    assert!(pageout.look(secs(30), &[exiting], &no_windows()).is_empty());

    // Read from /proc: state Z or X, or no VmSize line.
    let zombie = "700 (com.google.android.gms) Z 500 500 0 0 -1 0 0 0 0 0 1 1 0 0 20 0 1 0 9 0\n";
    let dead = "700 (com.google.android.gms) X 500 500 0 0 -1 0 0 0 0 0 1 1 0 0 20 0 1 0 9 0\n";
    let sleeping = "700 (com.google.android.gms) S 500 500 0 0 -1 0 0 0 0 0 1 1 0 0 20 0 1 0 9 0\n";
    let alive = Status::parse("Uid:\t10123\nVmSize:\t 1000 kB\nRssAnon:\t 30720 kB\n");
    let no_mm = Status::parse("Uid:\t10123\n");
    assert_eq!(state(zombie), Some('Z'));
    assert!(is_exiting(zombie, &alive));
    assert!(is_exiting(dead, &alive));
    assert!(is_exiting(sleeping, &no_mm));
    assert!(!is_exiting(sleeping, &alive));
    assert!(alive.has_mm);
}

#[test]
fn nfr2_a_process_that_used_the_cpu_within_the_grace_period_is_not_paged_out() {
    let mut pageout = Pageout::new(PageoutPolicy::default());
    assert_eq!(PageoutPolicy::default().quiet, QUIET_AFTER_WAKE);
    assert!(pageout
        .look(secs(0), &[gms(100, 30)], &no_windows())
        .is_empty());
    // It runs again just before the grace period ends: the wait starts over.
    let woke_at = QUIET_AFTER_WAKE - secs(1);
    assert!(pageout
        .look(woke_at, &[gms(110, 30)], &no_windows())
        .is_empty());
    assert!(pageout
        .look(QUIET_AFTER_WAKE, &[gms(110, 30)], &no_windows())
        .is_empty());
    let due = pageout.look(woke_at + QUIET_AFTER_WAKE, &[gms(110, 30)], &no_windows());
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].cpu_ticks, 110);

    // Read again right before the pageout: a process that woke since the look, began to exit,
    // or came forward is left alone.
    let target = &due[0];
    let quiet = Recheck {
        oom_score_adj: 500,
        cpu_ticks: 110,
        exiting: false,
    };
    assert_eq!(skip_reason(target, &quiet), None);
    assert!(skip_reason(
        target,
        &Recheck {
            cpu_ticks: 111,
            ..quiet
        }
    )
    .unwrap()
    .contains("used the CPU"));
    assert!(skip_reason(
        target,
        &Recheck {
            exiting: true,
            ..quiet
        }
    )
    .unwrap()
    .contains("exiting"));
    assert!(skip_reason(
        target,
        &Recheck {
            oom_score_adj: 0,
            ..quiet
        }
    )
    .unwrap()
    .contains("more important"));
}

#[test]
fn nfr2_a_process_that_reads_back_all_a_pageout_took_is_paged_out_less_often() {
    // The owner's PC, 1.0.1-dev.39, no app open: Google Play services (pid 1137) was paged out
    // after six of its wakes in ten minutes, each time "resident anonymous 9 -> 6 MiB, swapped
    // out 98 -> 101 MiB": the same 3 MiB, read back from zram at its next wake. Here it wakes
    // every 30 s and reads all of it back each time.
    let policy = PageoutPolicy::default();
    assert_eq!(policy.max_interval, secs(16 * 60));
    let mut pageout = Pageout::new(policy);
    let mut cpu = 0;
    let mut rss = 9;
    let mut paged_at = Vec::new();
    for t in (0..3600).step_by(2) {
        if t > 0 && t % 30 == 0 {
            cpu += 1;
            rss = 9;
        }
        let due = pageout.look(secs(t), &[gms(cpu, rss)], &no_windows());
        if !due.is_empty() {
            paged_at.push(t);
            rss = 6;
            pageout.paged(700, rss * MIB);
        }
    }
    // Every wake would be 120 in the hour. The wait doubles each time all of it comes back, up
    // to 16 minutes.
    assert_eq!(paged_at, [6, 66, 186, 426, 906, 1866, 2826]);

    // A wake that reads back only part of it keeps the half-minute wait.
    let mut partly = Pageout::new(policy);
    partly.look(secs(0), &[gms(0, 9)], &no_windows());
    assert_eq!(partly.look(secs(6), &[gms(0, 9)], &no_windows()).len(), 1);
    partly.paged(700, 6 * MIB);
    partly.look(secs(30), &[gms(1, 8)], &no_windows());
    assert_eq!(partly.look(secs(36), &[gms(1, 8)], &no_windows()).len(), 1);
}

/// The kernel's cgroup events, faked: each wait records its timeout and takes the next answer;
/// `true` is a wake (a process started, exited or thawed, or the timeout passed), and an empty
/// script ends the watch.
struct FakeWakes {
    script: std::collections::VecDeque<bool>,
    waited: Vec<Option<Duration>>,
}

impl Wakes for FakeWakes {
    fn wait(&mut self, timeout: Option<Duration>) -> Option<Wake> {
        self.waited.push(timeout);
        self.script
            .pop_front()
            .unwrap_or(false)
            .then_some(Wake::Any)
    }
}

#[test]
fn nfr3_once_every_woken_process_is_decided_the_daemon_reads_nothing_until_an_event() {
    // /proc faked: what each look reads, and how many looks read it.
    let proc_reads = std::cell::RefCell::new(Vec::new());
    let looks = [
        (secs(0), gms(100, 30)),
        (secs(6), gms(100, 30)),
        // An event: Google Play services started a process of its own and ran.
        (secs(600), gms(180, 48)),
        (secs(606), gms(180, 48)),
    ];
    let mut next = looks.iter();
    let mut pageout = Pageout::new(PageoutPolicy::default());
    let mut wakes = FakeWakes {
        script: [true, true, true].into_iter().collect(),
        waited: Vec::new(),
    };
    let mut paged = Vec::new();
    watch(&mut wakes, |_| {
        let Some((now, sample)) = next.next() else {
            return ControlFlow::Break(());
        };
        proc_reads.borrow_mut().push(*now);
        for target in pageout.look(*now, std::slice::from_ref(sample), &no_windows()) {
            paged.push((*now, target.grown_kb));
            pageout.paged(target.pid, 8 * MIB);
        }
        ControlFlow::Continue(pageout.next_look(*now))
    });
    // First look: it counts as woken, so the next look is when it has been quiet long enough.
    // Second look: paged out, nothing is due, and the wait has no limit: no read until the
    // kernel says something happened. Third look (the event): it woke, so a look once it has
    // been quiet again, then nothing again.
    assert_eq!(
        wakes.waited,
        vec![Some(QUIET_AFTER_WAKE), None, Some(QUIET_AFTER_WAKE), None]
    );
    assert_eq!(
        *proc_reads.borrow(),
        vec![secs(0), secs(6), secs(600), secs(606)]
    );
    assert_eq!(paged, vec![(secs(6), 30 * MIB), (secs(606), 40 * MIB)]);
}

#[test]
fn nfr2_a_process_paged_out_recently_is_looked_at_again_when_its_wait_ends() {
    let mut pageout = Pageout::new(PageoutPolicy::default());
    pageout.look(secs(0), &[gms(100, 30)], &no_windows());
    let due = pageout.look(secs(6), &[gms(100, 30)], &no_windows());
    assert_eq!(due.len(), 1);
    pageout.paged(700, 8 * MIB);
    assert_eq!(pageout.next_look(secs(6)), None);
    // It woke 10 s later (seen at a look an event caused); quiet at 16 s, but its wait
    // between pageouts (30 s) only ends at 36 s: the next look is then, not every two seconds.
    assert!(pageout
        .look(secs(10), &[gms(150, 15)], &no_windows())
        .is_empty());
    assert_eq!(pageout.next_look(secs(10)), Some(secs(26)));
    let due = pageout.look(secs(36), &[gms(150, 15)], &no_windows());
    assert_eq!(due.len(), 1);
}

#[test]
fn nfr3_a_process_that_cannot_be_paged_out_sets_no_deadline() {
    let mut pageout = Pageout::new(PageoutPolicy::default());
    let mut foreground = gms(100, 30);
    foreground.oom_score_adj = 0;
    pageout.look(secs(0), &[foreground], &no_windows());
    // Woken but the foreground app: only an event (it goes to the background) can change that.
    assert_eq!(pageout.next_look(secs(0)), None);
}

#[test]
fn nfr2_two_processes_due_together_are_paged_out_one_per_gap() {
    let mut other = gms(100, 20);
    other.pid = 701;
    other.name = "com.google.android.gms.persistent".into();
    let mut pageout = Pageout::new(PageoutPolicy::default());
    pageout.look(secs(0), &[gms(100, 30), other.clone()], &no_windows());
    let due = pageout.look(secs(6), &[gms(100, 30), other.clone()], &no_windows());
    assert_eq!(due.len(), 1);
    // The other was due too: it is looked at again after the gap, not at once.
    assert_eq!(pageout.next_look(secs(6)), Some(PAGEOUT_GAP));
}

// The CPU stall triggers on the app process groups, faked: the cgroup folders are names, each
// trigger is a value that records when it is closed, and the kernel is a script of what happens
// between two waits, checked against the trigger as the kernel checks it (a trigger fires when
// the group's stall within the window reaches its threshold).

use dsa_guest_channeld::app_cgroups::{ArmTrigger, RunTriggers, Seen, RUN_TRIGGER};
use std::cell::RefCell;
use std::rc::Rc;

const GMS_GROUP: &str = "/sys/fs/cgroup/uid_10123/pid_700";

/// The stall threshold and the window of a trigger as written, in microseconds.
fn trigger_parts(trigger: &str) -> (&str, u64, u64) {
    let parts: Vec<&str> = trigger.split(' ').collect();
    assert_eq!(parts.len(), 3, "{trigger}");
    (
        parts[0],
        parts[1].parse().unwrap(),
        parts[2].parse().unwrap(),
    )
}

/// A trigger armed on a fake `cpu.pressure`: what was written, and the closes it is counted in.
struct FakeTrigger {
    group: String,
    threshold_us: u64,
    closed: Rc<RefCell<Vec<String>>>,
}

impl Drop for FakeTrigger {
    fn drop(&mut self) {
        self.closed.borrow_mut().push(self.group.clone());
    }
}

/// Arms fake triggers on the groups that exist.
struct FakeArm {
    groups: Rc<RefCell<BTreeSet<String>>>,
    closed: Rc<RefCell<Vec<String>>>,
    /// The error a group's `cpu.pressure` gives instead, as the kernel would.
    refused: Option<std::io::ErrorKind>,
}

impl ArmTrigger for FakeArm {
    type Trigger = FakeTrigger;

    fn arm(&mut self, group: &str) -> std::io::Result<FakeTrigger> {
        if let Some(kind) = self.refused {
            return Err(std::io::Error::from(kind));
        }
        if !self.groups.borrow().contains(group) {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        }
        let (kind, threshold_us, _) = trigger_parts(RUN_TRIGGER);
        assert_eq!(kind, "some");
        Ok(FakeTrigger {
            group: group.to_string(),
            threshold_us,
            closed: Rc::clone(&self.closed),
        })
    }
}

/// What happens between two waits.
enum Step {
    /// The wait's time passes and nothing happens.
    Elapse(Duration),
    /// At this time the group's tasks waited this many microseconds in all for a CPU (0: the
    /// process stayed idle).
    Stall(Duration, &'static str, u64),
    /// At this time the group is removed: its process exited.
    Removed(Duration, &'static str),
}

/// The kernel, faked: the cgroup events and the triggers on the groups, in one wait.
struct FakeKernel {
    triggers: RunTriggers<FakeArm>,
    groups: Rc<RefCell<BTreeSet<String>>>,
    script: std::collections::VecDeque<Step>,
    now: Rc<RefCell<Duration>>,
    waited: Vec<Option<Duration>>,
}

impl FakeKernel {
    fn new(groups: &[&str], script: Vec<Step>) -> (FakeKernel, Rc<RefCell<Vec<String>>>) {
        let closed = Rc::new(RefCell::new(Vec::new()));
        let existing = Rc::new(RefCell::new(
            groups
                .iter()
                .map(|g| g.to_string())
                .collect::<BTreeSet<_>>(),
        ));
        let mut triggers = RunTriggers::new(FakeArm {
            groups: Rc::clone(&existing),
            closed: Rc::clone(&closed),
            refused: None,
        });
        for group in groups {
            let pid = group.rsplit("pid_").next().unwrap().parse().unwrap();
            triggers.appeared(group, pid).unwrap();
        }
        let kernel = FakeKernel {
            triggers,
            groups: existing,
            script: script.into(),
            now: Rc::new(RefCell::new(Duration::ZERO)),
            waited: Vec::new(),
        };
        (kernel, closed)
    }
}

impl Wakes for FakeKernel {
    fn wait(&mut self, timeout: Option<Duration>) -> Option<Wake> {
        self.waited.push(timeout);
        loop {
            match self.script.pop_front()? {
                Step::Elapse(at) => {
                    assert!(timeout.is_some(), "the wait had no limit, so no time is up");
                    *self.now.borrow_mut() = at;
                    return Some(Wake::Due);
                }
                Step::Stall(at, group, stall_us) => {
                    *self.now.borrow_mut() = at;
                    let fired: Vec<(String, Seen)> = self
                        .triggers
                        .armed()
                        .filter(|(armed, trigger)| {
                            *armed == group && stall_us >= trigger.threshold_us
                        })
                        .map(|(armed, _)| (armed.to_string(), Seen::Fired))
                        .collect();
                    let ran = self.triggers.seen(&fired);
                    if !ran.is_empty() {
                        return Some(Wake::Ran(ran));
                    }
                    // No trigger fired: the wait goes on.
                }
                Step::Removed(at, group) => {
                    *self.now.borrow_mut() = at;
                    self.groups.borrow_mut().remove(group);
                    // inotify says the group's folder is gone.
                    self.triggers.gone(group);
                    return Some(Wake::Any);
                }
            }
        }
    }
}

/// Google Play services' persistent process as `/proc` gives it: asleep until 600 s, then it
/// ran where it was (no start, exit, freeze or thaw) and read pages back.
fn gms_at(now: Duration) -> ProcessSample {
    if now < secs(600) {
        gms(100, 30)
    } else {
        gms(180, 48)
    }
}

/// What each read took in: every process, or only the ones that ran.
#[derive(Debug, PartialEq, Eq)]
enum Read {
    All(Duration),
    Ran(Duration, Vec<i32>),
}

/// Runs the watch over `kernel` with `/proc` faked by [`gms_at`], as the daemon's thread does,
/// and says what it read and what it paged out.
fn run(kernel: &mut FakeKernel) -> (Vec<Read>, Vec<(Duration, u64)>) {
    let now = Rc::clone(&kernel.now);
    let mut pageout = Pageout::new(PageoutPolicy::default());
    let mut reads = Vec::new();
    let mut paged = Vec::new();
    watch(kernel, |wake| {
        let now = *now.borrow();
        match wake {
            Wake::Ran(pids) => {
                reads.push(Read::Ran(now, pids.clone()));
                let ran: Vec<ProcessSample> = [gms_at(now)]
                    .into_iter()
                    .filter(|s| pids.contains(&s.pid))
                    .collect();
                pageout.ran(now, &ran, &no_windows());
            }
            Wake::Any | Wake::Due => {
                reads.push(Read::All(now));
                for target in pageout.look(now, &[gms_at(now)], &no_windows()) {
                    paged.push((now, target.grown_kb));
                    pageout.paged(target.pid, 8 * MIB);
                }
            }
        }
        ControlFlow::Continue(pageout.next_look(now))
    });
    (reads, paged)
}

#[test]
fn nfr2_an_unfrozen_process_that_runs_in_place_is_heard_and_paged_out_after_the_quiet_period() {
    let (mut kernel, closed) = FakeKernel::new(
        &[GMS_GROUP],
        vec![
            Step::Elapse(secs(6)),
            // At 600 s a binder call runs it where it is: its threads waited 1 microsecond in
            // all for a CPU, the least a run can, and nothing else happened.
            Step::Stall(secs(600), GMS_GROUP, 1),
            Step::Elapse(secs(606)),
        ],
    );
    let (reads, paged) = run(&mut kernel);
    // Paged out once quiet at 6 s; then nothing is due and the wait has no limit. The trigger
    // alone wakes the watch at 600 s, which reads that one process: its CPU time moved, so its
    // quiet period starts, and the look it falls due at pages out what the run read back.
    assert_eq!(
        reads,
        vec![
            Read::All(secs(0)),
            Read::All(secs(6)),
            Read::Ran(secs(600), vec![700]),
            Read::All(secs(606)),
        ]
    );
    assert_eq!(
        kernel.waited,
        vec![Some(QUIET_AFTER_WAKE), None, Some(QUIET_AFTER_WAKE), None]
    );
    assert_eq!(paged, vec![(secs(6), 30 * MIB), (secs(606), 40 * MIB)]);
    assert!(closed.borrow().is_empty(), "its group is still there");
}

#[test]
fn nfr3_an_idle_process_fires_no_trigger_and_the_daemon_reads_nothing() {
    // The trigger: CPU stall of the group, a threshold the kernel takes (above 0, within the
    // window) and a window a process without CAP_SYS_RESOURCE may use (a multiple of 2 s, at
    // most 10 s), so no real-time kernel thread is started for it.
    let (kind, threshold_us, window_us) = trigger_parts(RUN_TRIGGER);
    assert_eq!(kind, "some");
    assert!(threshold_us >= 1 && threshold_us <= window_us);
    assert_eq!(window_us % 2_000_000, 0);
    assert!(window_us <= 10_000_000);
    // An idle process has no task that can run, so its group's stall does not grow: window
    // after window, its trigger stays silent.
    let idle = (1..=300)
        .map(|n| Step::Stall(secs(6 + 2 * n), GMS_GROUP, 0))
        .collect();
    let (mut kernel, _closed) = FakeKernel::new(&[GMS_GROUP], {
        let mut script = vec![Step::Elapse(secs(6))];
        script.extend::<Vec<Step>>(idle);
        script
    });
    let (reads, paged) = run(&mut kernel);
    // After the pageout at 6 s, ten idle minutes: no read at all, and one wait without a limit.
    assert_eq!(reads, vec![Read::All(secs(0)), Read::All(secs(6))]);
    assert_eq!(kernel.waited, vec![Some(QUIET_AFTER_WAKE), None]);
    assert_eq!(paged, vec![(secs(6), 30 * MIB)]);
}

#[test]
fn nfr3_a_process_group_that_goes_away_closes_its_trigger() {
    let other = "/sys/fs/cgroup/uid_10123/pid_701";
    let (mut kernel, closed) = FakeKernel::new(
        &[GMS_GROUP, other],
        vec![Step::Elapse(secs(6)), Step::Removed(secs(20), other)],
    );
    run(&mut kernel);
    // The process of pid 701 exited and its group was removed: its trigger is closed, and only
    // its own.
    assert_eq!(*closed.borrow(), vec![other.to_string()]);
    assert!(kernel.triggers.is_armed(GMS_GROUP));
    assert!(!kernel.triggers.is_armed(other));

    // A group the kernel says is gone on the trigger itself (POLLERR: the file was removed
    // before inotify told of it) is closed too, and counts as no run.
    assert!(kernel
        .triggers
        .seen(&[(GMS_GROUP.to_string(), Seen::Gone)])
        .is_empty());
    assert_eq!(
        *closed.borrow(),
        vec![other.to_string(), GMS_GROUP.to_string()]
    );
    // A trigger closed is not heard from again.
    assert!(kernel
        .triggers
        .seen(&[(GMS_GROUP.to_string(), Seen::Fired)])
        .is_empty());
    drop(kernel);
    assert_eq!(closed.borrow().len(), 2, "nothing is left to close");
}

#[test]
fn nfr3_a_group_gone_before_its_trigger_is_armed_is_no_failure_and_a_refusal_is_said() {
    let closed = Rc::new(RefCell::new(Vec::new()));
    let groups = Rc::new(RefCell::new(BTreeSet::new()));
    let mut triggers = RunTriggers::new(FakeArm {
        groups: Rc::clone(&groups),
        closed: Rc::clone(&closed),
        refused: None,
    });
    // The process came and went before the trigger could be armed.
    assert_eq!(triggers.appeared(GMS_GROUP, 700), Ok(()));
    assert!(!triggers.is_armed(GMS_GROUP));
    // The kernel or the policy refuses the write: said, so the daemon falls back and logs why.
    let mut refused = RunTriggers::new(FakeArm {
        groups,
        closed,
        refused: Some(std::io::ErrorKind::PermissionDenied),
    });
    let why = refused.appeared(GMS_GROUP, 700).unwrap_err();
    assert!(why.contains("cpu.pressure"), "{why}");
}

#[test]
fn nfr1_what_a_pageout_took_is_said_whatever_the_process_took_meanwhile() {
    let before = Status {
        rss_anon_kb: 60 * 1024,
        swap_kb: 10 * 1024,
        ..Status::default()
    };
    let after = |rss_anon_kb, swap_kb| Status {
        rss_anon_kb,
        swap_kb,
        ..before
    };
    // 45 MiB went to swap, and the process took 50 for itself.
    assert_eq!(before.paged_out_kb(&after(65 * 1024, 55 * 1024)), 45 * 1024);
    assert_eq!(before.paged_out_kb(&after(15 * 1024, 55 * 1024)), 45 * 1024);
    // It read some of it back.
    assert_eq!(before.paged_out_kb(&after(15 * 1024, 40 * 1024)), 45 * 1024);
    assert_eq!(before.paged_out_kb(&before), 0);
}
