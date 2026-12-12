//! When the daemon has zram write what stays cold to its backing device, and how much.

use std::time::Duration;

use dsa_guest_channeld::writeback::{
    day_of, describe_backing, has_backing_device, AgeChange, BackingStat, Day, Plan, Run,
    Writeback, WritebackPolicy, ZramStat,
};

const MIB_PAGES: u64 = 256;

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

/// zram keeping `used` MiB in memory.
fn zram(used: u64) -> ZramStat {
    ZramStat {
        orig_kb: used * 4 * 1024,
        mem_used_kb: used * 1024,
        huge_pages: 0,
    }
}

/// zram's backing device having had `read_mib` MiB read back from it since boot.
fn backing(read_mib: u64) -> BackingStat {
    BackingStat {
        stored_kb: 0,
        read_kb: read_mib * 1024,
        written_kb: 0,
    }
}

const TODAY: u64 = 20_400;

/// A policy that runs as soon as it may, for the budget tests.
fn eager() -> WritebackPolicy {
    WritebackPolicy {
        idle_after: Duration::ZERO,
        drain_gap: Duration::ZERO,
        gap: Duration::ZERO,
        ..WritebackPolicy::default()
    }
}

#[test]
fn nfr1_the_writeback_policy_keeps_the_idle_zram_store_small() {
    let policy = WritebackPolicy::default();
    // Four minutes with no app, pages unused for four minutes; every half minute while the
    // store is above 16 MiB, every ten minutes once it is down; 64 MiB a run.
    assert_eq!(policy.idle_after, secs(240));
    assert_eq!(policy.age, secs(240));
    assert_eq!(policy.max_age, secs(1800));
    assert_eq!(policy.drain_gap, secs(30));
    assert_eq!(policy.gap, secs(600));
    assert_eq!(policy.target_store_kb, 16 * 1024);
    assert_eq!(policy.run_pages, 64 * MIB_PAGES);
    // 2 GiB a boot, 4 GiB a day however often Android starts.
    assert_eq!(policy.boot_pages, 2048 * MIB_PAGES);
    assert_eq!(policy.daily_pages, 4096 * MIB_PAGES);
    assert_eq!(policy.min_store_kb, 8 * 1024);
    assert_eq!(policy.read_back_floor_kb, 4 * 1024);
}

#[test]
fn nfr1_zram_writes_back_only_after_no_app_has_been_in_use_for_a_while() {
    let policy = WritebackPolicy::default();
    let mut writeback = Writeback::new(policy, TODAY, None);
    let none = backing(0);
    // An app in use, starting or shown: never.
    assert_eq!(writeback.decide(secs(0), TODAY, 1, &zram(70), &none), None);
    // Idle from 100 s on: not before idle_after has passed.
    assert_eq!(
        writeback.decide(secs(100), TODAY, 0, &zram(70), &none),
        None
    );
    let first = secs(100) + policy.idle_after;
    assert_eq!(
        writeback.decide(first - secs(1), TODAY, 0, &zram(70), &none),
        None
    );
    assert_eq!(
        writeback.decide(first, TODAY, 0, &zram(70), &none),
        Some(Plan {
            pages: policy.run_pages,
            age: policy.age
        })
    );
    writeback.wrote(policy.run_pages, &none);
    // An app opening stops it, and starts the wait again.
    let later = first + policy.drain_gap;
    assert_eq!(writeback.decide(later, TODAY, 1, &zram(60), &none), None);
    assert_eq!(
        writeback.decide(later + secs(1), TODAY, 0, &zram(60), &none),
        None
    );
    assert!(writeback
        .decide(
            later + secs(1) + policy.idle_after,
            TODAY,
            0,
            &zram(60),
            &none
        )
        .is_some());
}

#[test]
fn nfr1_zram_writes_back_every_half_minute_until_its_store_is_down_to_the_target() {
    // The owner's PC, 1.0.1-dev.42, no app open: zram held 307 MiB in 69 MiB. Each 64 MiB
    // written (a quarter of it compressed) takes some 15 MiB off the store.
    let policy = WritebackPolicy::default();
    let mut writeback = Writeback::new(policy, TODAY, None);
    let none = backing(0);
    let mut store = 69u64;
    writeback.decide(secs(0), TODAY, 0, &zram(store), &none);
    let mut now = secs(0);
    let mut runs = Vec::new();
    while now <= secs(600) {
        if let Some(plan) = writeback.decide(now, TODAY, 0, &zram(store), &none) {
            runs.push(now.as_secs());
            let written = plan.pages.min(store.saturating_sub(12) * 4 * MIB_PAGES);
            writeback.wrote(written, &none);
            store -= written / MIB_PAGES / 4;
        }
        now += secs(30);
    }
    // From four minutes on, every half minute, until the store is at the target.
    assert_eq!(runs[..4], [240, 270, 300, 330]);
    assert!(store * 1024 <= policy.target_store_kb, "{store} MiB");
    assert!(
        *runs.last().unwrap() <= 360,
        "nothing more within the gap: {runs:?}"
    );
    // Then once a gap.
    let last = secs(*runs.last().unwrap());
    assert!(writeback
        .decide(last + policy.gap - secs(1), TODAY, 0, &zram(store), &none)
        .is_none());
    assert!(writeback
        .decide(last + policy.gap, TODAY, 0, &zram(store), &none)
        .is_some());
}

#[test]
fn nfr1_a_run_that_finds_little_to_write_makes_the_next_wait_longer() {
    // What is kept in zram (Play services, the agent) or still young cannot go: a store that
    // stays above the target is not scanned every half minute.
    let policy = WritebackPolicy::default();
    let mut writeback = Writeback::new(policy, TODAY, None);
    let none = backing(0);
    assert_eq!(writeback.wait(&zram(40)), policy.drain_gap);
    writeback.wrote(10, &none);
    assert_eq!(writeback.wait(&zram(40)), secs(60));
    writeback.wrote(0, &none);
    assert_eq!(writeback.wait(&zram(40)), secs(120));
    for _ in 0..10 {
        writeback.wrote(0, &none);
    }
    assert_eq!(writeback.wait(&zram(40)), policy.gap);
    // A run that writes a MiB or more starts again from half a minute.
    writeback.wrote(MIB_PAGES, &none);
    assert_eq!(writeback.wait(&zram(40)), policy.drain_gap);
    // At the target, a gap whatever the runs wrote.
    assert_eq!(writeback.wait(&zram(16)), policy.gap);
}

#[test]
fn nfr3_the_writeback_asks_for_no_look_while_only_an_event_can_change_its_decision() {
    let policy = WritebackPolicy::default();
    let none = backing(0);
    let day_left = secs(5000);
    let mut writeback = Writeback::new(policy, TODAY, None);
    // An app in use: only the tasks changing can let a run come.
    assert_eq!(writeback.decide(secs(0), TODAY, 1, &zram(70), &none), None);
    assert_eq!(writeback.next_due(secs(0), day_left), None);
    // Idle from 100 s: the moment idle_after has passed.
    assert_eq!(
        writeback.decide(secs(100), TODAY, 0, &zram(70), &none),
        None
    );
    assert_eq!(
        writeback.next_due(secs(100), day_left),
        Some(secs(100) + policy.idle_after)
    );
    // zram too small to be worth a run: only zram growing changes that.
    assert_eq!(writeback.decide(secs(200), TODAY, 0, &zram(4), &none), None);
    assert_eq!(writeback.next_due(secs(200), day_left), None);
    // The day's budget spent: the next day.
    let mut spent = Writeback::new(
        policy,
        TODAY,
        Some(Day {
            day: TODAY,
            pages: policy.daily_pages,
        }),
    );
    assert_eq!(spent.decide(secs(0), TODAY, 0, &zram(70), &none), None);
    assert_eq!(
        spent.decide(policy.idle_after, TODAY, 0, &zram(70), &none),
        None
    );
    assert_eq!(
        spent.next_due(policy.idle_after, day_left),
        Some(policy.idle_after + day_left)
    );
}

#[test]
fn nfr3_after_a_run_that_found_little_the_writeback_waits_until_something_can_have_gone_cold() {
    let policy = WritebackPolicy::default();
    let none = backing(0);
    let day_left = secs(80_000);
    let mut writeback = Writeback::new(policy, TODAY, None);
    writeback.note_io(secs(0), 1000);
    assert_eq!(writeback.decide(secs(0), TODAY, 0, &zram(40), &none), None);
    let first = policy.idle_after;
    writeback.note_io(first, 1000);
    assert!(writeback
        .decide(first, TODAY, 0, &zram(40), &none)
        .is_some());
    // It found less than a MiB; its own reads and writes are not a page going cold.
    writeback.wrote(10, &none);
    writeback.ran(&zram(40), Some(1200));
    // zram last moved at 0 s, a run's age before the run: everything that could go cold had,
    // and the run passed over it. Nothing wakes the writeback.
    assert_eq!(writeback.next_due(first, day_left), None);
    let quiet = first + secs(300);
    writeback.note_io(quiet, 1200);
    assert_eq!(writeback.decide(quiet, TODAY, 0, &zram(40), &none), None);
    assert_eq!(writeback.next_due(quiet, day_left), None);
    // zram stored or handed back a page: it may go cold a run's age later, and the run comes
    // then.
    let moved = first + secs(400);
    writeback.note_io(moved, 1300);
    assert_eq!(writeback.decide(moved, TODAY, 0, &zram(40), &none), None);
    let cold = moved + policy.age;
    assert_eq!(writeback.next_due(moved, day_left), Some(cold));
    writeback.note_io(cold, 1300);
    assert!(writeback.decide(cold, TODAY, 0, &zram(40), &none).is_some());
}

#[test]
fn nfr3_an_idle_hour_with_nothing_moving_in_zram_runs_the_writeback_once() {
    // As the hour below, but the daemon says what zram did: with nothing stored or handed back,
    // the first run finds what there is and no later run is asked for.
    let policy = WritebackPolicy::default();
    let mut writeback = Writeback::new(policy, TODAY, None);
    let none = backing(0);
    writeback.note_io(secs(0), 500);
    writeback.decide(secs(0), TODAY, 0, &zram(14), &none);
    let mut runs = 0;
    let mut looks = 0;
    let mut now = policy.idle_after;
    let end = policy.idle_after + secs(3600);
    while now < end {
        looks += 1;
        writeback.note_io(now, 500);
        if writeback.decide(now, TODAY, 0, &zram(14), &none).is_some() {
            runs += 1;
            writeback.wrote(0, &none);
            writeback.ran(&zram(14), Some(500));
        }
        match writeback.next_due(now, secs(80_000)) {
            Some(at) => now = at,
            None => break,
        }
    }
    assert_eq!(runs, 1);
    assert_eq!(looks, 1);
}

#[test]
fn nfr3_zram_io_is_read_from_its_block_statistics() {
    use dsa_guest_channeld::writeback::zram_io;
    assert_eq!(
        zram_io("    1520        0    12160       12     8770        0    70160       64        0       96       76        0        0        0        0        0        0\n"),
        Some(1520 + 8770)
    );
    assert_eq!(zram_io("1 2 3"), None);
    assert_eq!(zram_io(""), None);
}

#[test]
fn nfr1_an_idle_hour_writes_no_more_than_six_runs_once_the_store_is_down() {
    // Once the store is down, only what newly goes cold is written, at most a run every ten
    // minutes: 384 MiB an idle hour at the very most, and in practice the few MiB the
    // woken processes leave behind.
    let policy = WritebackPolicy::default();
    let mut writeback = Writeback::new(policy, TODAY, None);
    let none = backing(0);
    writeback.decide(secs(0), TODAY, 0, &zram(14), &none);
    let mut runs = 0;
    let mut pages = 0;
    let mut now = policy.idle_after;
    while now < policy.idle_after + secs(3600) {
        if let Some(plan) = writeback.decide(now, TODAY, 0, &zram(14), &none) {
            runs += 1;
            pages += plan.pages;
            writeback.wrote(plan.pages, &none);
        }
        now += secs(30);
    }
    assert_eq!(runs, 6);
    assert!(pages <= 6 * policy.run_pages);
}

#[test]
fn nfr2_pages_read_back_from_the_disk_make_the_writeback_wait_for_older_pages() {
    // A page read from the disk costs some 100 µs where zram costs 5: when what a run wrote
    // comes back, the next runs take only older pages.
    let policy = eager();
    let mut writeback = Writeback::new(policy, TODAY, None);
    let plan = writeback
        .decide(secs(0), TODAY, 0, &zram(70), &backing(0))
        .unwrap();
    assert_eq!(plan.age, secs(240));
    writeback.wrote(64 * MIB_PAGES, &backing(0));
    // A little back is normal, and below half of what was written.
    let plan = writeback
        .decide(secs(30), TODAY, 0, &zram(60), &backing(20))
        .unwrap();
    assert_eq!(plan.age, secs(240));
    assert_eq!(writeback.take_age_change(), None);
    writeback.wrote(64 * MIB_PAGES, &backing(20));
    // Half of it back: the age doubles.
    let plan = writeback
        .decide(secs(60), TODAY, 0, &zram(60), &backing(52))
        .unwrap();
    assert_eq!(plan.age, secs(480));
    let change = writeback.take_age_change().unwrap();
    assert_eq!(
        change,
        AgeChange {
            from: secs(240),
            to: secs(480),
            read_back_kb: 32 * 1024,
            written_kb: 64 * 1024
        }
    );
    assert!(change
        .line()
        .contains("the next runs write only pages unused for 480 s"));
    // Even with an app open: what an app's start reads back counts.
    writeback.wrote(64 * MIB_PAGES, &backing(52));
    assert_eq!(
        writeback.decide(secs(90), TODAY, 1, &zram(60), &backing(100)),
        None
    );
    assert_eq!(writeback.age(), secs(960));
    // Never beyond the most.
    for read in [200, 400, 800, 1600] {
        writeback.wrote(64 * MIB_PAGES, &backing(read - 100));
        writeback.decide(secs(100), TODAY, 1, &zram(60), &backing(read));
    }
    assert_eq!(writeback.age(), policy.max_age);
    // Less than the floor never raises it, however little was written.
    let mut small = Writeback::new(policy, TODAY, None);
    small.wrote(10, &backing(0));
    small.decide(secs(0), TODAY, 0, &zram(70), &backing(3));
    assert_eq!(small.age(), secs(240));
}

#[test]
fn nfr2_the_age_comes_back_down_when_nothing_is_read_back() {
    let policy = WritebackPolicy {
        idle_after: Duration::ZERO,
        ..WritebackPolicy::default()
    };
    let mut writeback = Writeback::new(policy, TODAY, None);
    writeback.decide(secs(0), TODAY, 0, &zram(70), &backing(0));
    writeback.wrote(64 * MIB_PAGES, &backing(0));
    writeback.decide(secs(30), TODAY, 0, &zram(60), &backing(40));
    assert_eq!(writeback.age(), secs(480));
    writeback.take_age_change();
    writeback.wrote(64 * MIB_PAGES, &backing(40));
    // A gap with nothing read back: a step down at the next run.
    let plan = writeback
        .decide(secs(30) + policy.gap, TODAY, 0, &zram(60), &backing(41))
        .unwrap();
    assert_eq!(plan.age, secs(240));
    let change = writeback.take_age_change().unwrap();
    assert_eq!(change.to, secs(240));
    assert!(change.line().contains("pages unused for 240 s again"));
}

#[test]
fn nfr1_zram_writes_back_no_more_than_the_boots_budget() {
    let policy = eager();
    let mut writeback = Writeback::new(policy, TODAY, None);
    let mut written = 0;
    let mut now = secs(0);
    while let Some(plan) = writeback.decide(now, TODAY, 0, &zram(150), &backing(0)) {
        assert!(plan.pages <= policy.run_pages);
        written += plan.pages;
        writeback.wrote(plan.pages, &backing(0));
        now += secs(1);
        assert!(written <= policy.boot_pages, "{written} pages");
    }
    assert_eq!(written, policy.boot_pages);
    assert_eq!(writeback.left_pages(), 0);
    assert_eq!(writeback.boot_left_pages(), 0);
    assert_eq!(
        writeback.day_left_pages(),
        policy.daily_pages - policy.boot_pages
    );
    // A new day does not give this boot more.
    assert_eq!(
        writeback.decide(now, TODAY + 1, 0, &zram(150), &backing(0)),
        None
    );
    // The last run of the boot gets only what is left.
    let mut nearly = Writeback::new(policy, TODAY, None).with_boot_written(policy.boot_pages - 10);
    assert_eq!(
        nearly
            .decide(now, TODAY, 0, &zram(150), &backing(0))
            .map(|plan| plan.pages),
        Some(10)
    );
}

#[test]
fn nfr1_each_boot_gets_its_own_zram_writeback_budget() {
    let policy = eager();
    let earlier = Day {
        day: TODAY,
        pages: 512 * MIB_PAGES,
    };
    let mut booted = Writeback::new(policy, TODAY, Day::parse(&earlier.to_property()));
    assert_eq!(booted.boot_left_pages(), policy.boot_pages);
    assert_eq!(booted.left_pages(), policy.boot_pages);
    assert_eq!(
        booted
            .decide(secs(0), TODAY, 0, &zram(150), &backing(0))
            .map(|plan| plan.pages),
        Some(policy.run_pages)
    );
    // What it writes counts against both.
    assert_eq!(
        booted.wrote(policy.run_pages, &backing(0)),
        Day {
            day: TODAY,
            pages: 512 * MIB_PAGES + policy.run_pages
        }
    );
    assert_eq!(
        booted.boot_left_pages(),
        policy.boot_pages - policy.run_pages
    );
    // A daemon started again within the boot counts what zram's backing device already took
    // (bd_stat), so the boot's budget is not given twice.
    let restarted =
        Writeback::new(policy, TODAY, Some(earlier)).with_boot_written(policy.boot_pages);
    assert_eq!(restarted.left_pages(), 0);
    // The day's cap still bounds what many boots write in one day.
    let mut many = Writeback::new(
        policy,
        TODAY,
        Some(Day {
            day: TODAY,
            pages: policy.daily_pages - 10,
        }),
    );
    assert_eq!(
        many.decide(secs(0), TODAY, 0, &zram(150), &backing(0))
            .map(|plan| plan.pages),
        Some(10)
    );
    let spent = Day {
        day: TODAY,
        pages: policy.daily_pages,
    };
    let mut spent = Writeback::new(policy, TODAY, Some(spent));
    assert_eq!(
        spent.decide(secs(0), TODAY, 0, &zram(150), &backing(0)),
        None
    );
    // The next day has its budget again, up to what is left of the boot's.
    assert_eq!(
        spent
            .decide(secs(1), TODAY + 1, 0, &zram(150), &backing(0))
            .map(|plan| plan.pages),
        Some(policy.run_pages)
    );
}

#[test]
fn nfr1_a_restart_of_android_keeps_the_days_budget_spent() {
    let policy = eager();
    let spent = Day {
        day: TODAY,
        pages: policy.daily_pages,
    };
    let mut restarted = Writeback::new(policy, TODAY, Day::parse(&spent.to_property()));
    assert_eq!(
        restarted.decide(secs(0), TODAY, 0, &zram(150), &backing(0)),
        None
    );
    let yesterday = Day {
        day: TODAY - 1,
        pages: policy.daily_pages,
    };
    let mut fresh = Writeback::new(policy, TODAY, Some(yesterday));
    assert_eq!(fresh.day_left_pages(), policy.daily_pages);
    assert!(fresh
        .decide(secs(0), TODAY, 0, &zram(150), &backing(0))
        .is_some());
    assert_eq!(
        fresh.wrote(100, &backing(0)),
        Day {
            day: TODAY,
            pages: 100
        }
    );
    assert_eq!(
        Day::parse("20400 100"),
        Some(Day {
            day: 20_400,
            pages: 100
        })
    );
    for bad in ["", "20400", "x 1", "1 2 3"] {
        assert_eq!(Day::parse(bad), None, "{bad:?}");
    }
    assert_eq!(day_of(86_400 * 3 + 5), 3);
}

#[test]
fn nfr1_a_nearly_empty_zram_is_not_written_back() {
    let policy = eager();
    let mut writeback = Writeback::new(policy, TODAY, None);
    let small = ZramStat {
        mem_used_kb: policy.min_store_kb - 1,
        ..zram(0)
    };
    assert_eq!(
        writeback.decide(secs(0), TODAY, 0, &small, &backing(0)),
        None
    );
    assert!(writeback
        .decide(secs(1), TODAY, 0, &zram(150), &backing(0))
        .is_some());
}

#[test]
fn nfr1_the_boot_can_shorten_the_writeback_times() {
    let policy = WritebackPolicy::with_times("30", "60");
    assert_eq!(policy.idle_after, secs(30));
    assert_eq!(policy.age, secs(60));
    // Unset or malformed keeps the defaults.
    assert_eq!(
        WritebackPolicy::with_times("", "soon"),
        WritebackPolicy::default()
    );
    // An age longer than the most raises the most with it.
    assert_eq!(WritebackPolicy::with_times("", "3600").max_age, secs(3600));
}

#[test]
fn nfr1_the_log_says_which_device_backs_zram_and_whether_it_is_cached() {
    let dm = describe_backing("/dev/block/dm-3\n");
    assert!(dm.starts_with("zram's backing device is /dev/block/dm-3, a dm-crypt mapping"));
    assert!(
        dm.contains("bypass the page cache as direct I/O does"),
        "{dm}"
    );
    let looped = describe_backing("/dev/block/loop7");
    assert!(looped.contains("cached a second time"), "{looped}");
    assert_eq!(
        describe_backing("none\n"),
        "zram has no backing device, so what stays cold in it stays in memory"
    );
}

#[test]
fn nfr1_zrams_statistics_are_read_for_what_a_run_wrote() {
    // mm_stat in bytes: orig compr used limit used_max same compacted huge huge_since.
    let mm =
        ZramStat::parse("503316480 160432128 167772160 0 180355072 1200 300 512 900\n").unwrap();
    assert_eq!(
        mm,
        ZramStat {
            orig_kb: 480 * 1024,
            mem_used_kb: 160 * 1024,
            huge_pages: 512
        }
    );
    assert_eq!(ZramStat::parse("1 2"), None);
    // bd_stat in 4 KiB units.
    let before = BackingStat::parse("0 0 0\n").unwrap();
    let after = BackingStat::parse("8000 10 8192\n").unwrap();
    assert_eq!(after.stored_kb, 32_000);
    assert_eq!(after.read_kb, 40);
    assert_eq!(after.written_kb, 32 * 1024);
    assert_eq!(BackingStat::parse("1 2"), None);
    assert_eq!(BackingStat::parse("a b c"), None);
    assert!(has_backing_device("/dev/block/dm-0\n"));
    assert!(!has_backing_device("none\n"));
    assert!(!has_backing_device(""));

    let run = Run {
        before: mm,
        after: ZramStat {
            mem_used_kb: 150 * 1024,
            orig_kb: 448 * 1024,
            huge_pages: 0,
        },
        backing_before: before,
        backing_after: after,
        took: Duration::from_millis(640),
        read_back_kb: 1200,
        age: secs(240),
        boot_left_pages: 2016 * MIB_PAGES,
        boot_pages: 2048 * MIB_PAGES,
        left_pages: 4064 * MIB_PAGES,
        daily_pages: 4096 * MIB_PAGES,
    };
    assert_eq!(run.written_pages(), 8192);
    // The store held 480 MiB in 160, so the 32 MiB written took a third of that.
    assert_eq!(run.given_back_kb(), 32 * 1024 / 3);
    // Pages swapped out meanwhile grew the store: what the run wrote still left it.
    let grown = Run {
        after: ZramStat {
            mem_used_kb: 300 * 1024,
            ..run.after
        },
        ..run
    };
    assert_eq!(grown.given_back_kb(), 32 * 1024 / 3);
    // A store that shrank for something else gave back no more than the run wrote.
    let little = Run {
        backing_after: BackingStat {
            written_kb: 8,
            ..after
        },
        ..run
    };
    assert_eq!(little.given_back_kb(), 2);
    // The memory checks read these numbers back from the guest's log, up to "on the disk".
    assert_eq!(
        run.line(),
        "zram writeback: wrote 32768 KiB of cold pages to the backing device in 640 ms; zram \
         store 163840 -> 153600 KiB (holding 491520 -> 458752 KiB, 512 -> 0 incompressible \
         pages), 32000 KiB on the disk, 1200 KiB read back from it since the last run; pages \
         unused for 240 s; 2016 of this boot's 2048 MiB and 4064 of today's 4096 MiB left"
    );
}
