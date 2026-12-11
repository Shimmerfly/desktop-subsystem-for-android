//! When the guest hands its idle memory back to the host.
//!
//! The host gets memory back only when the guest's kernel frees it: free page reporting then
//! tells Hyper-V which pages it may take. A guest that has been running a while holds most of
//! its memory as page cache (file contents it read once), which the kernel frees only when
//! something needs the memory, and inside the guest nothing does. So while no app task is
//! open, or when most of what the guest holds is cache, the daemon asks init to drop the
//! clean caches and compact memory (`/proc/sys/vm/drop_caches`, `/proc/sys/vm/compact_memory`),
//! which frees whole 2 MiB blocks that page reporting can return.
//!
//! Page cache is only part of it. A guest with memory to spare is never short, so the kernel
//! never swaps on its own and the anonymous memory of idle processes stays resident, however
//! much zram is free. So the idle reclaim also asks the kernel to move cold anonymous pages to
//! zram (cgroup `memory.reclaim`), where they take about a third of their size.
//!
//! Memory the guest no longer uses goes back at once, not over minutes: the first look after
//! the last task closes reclaims. While idle the reclaim runs again once memory has grown back,
//! from the least the idle guest was found at since the last reclaim, but no sooner than
//! [`ReclaimPolicy::idle_repeat`] after it, and twice as long each time memory was back before
//! that wait ended ([`Reclaimer::idle_repeat_wait`]): memory back within seconds is the
//! processes still running reading their pages again, and a reclaim then returns nothing that
//! lasts. The page cache that grows back meanwhile goes to the trim. Dropping caches costs
//! reading those files again later, so the full drop with tasks open waits for cache to
//! dominate, at most every few minutes.
//! When the host says it is short of memory, the guest gives back what it can at once, as a
//! phone's low memory killer would: the agent ends the cached app processes first, and the
//! daemon's next look reclaims whatever that and the caches freed, whether tasks are open or
//! not, and again while the host stays short each time memory has grown back since, no sooner
//! than [`ReclaimPolicy::host_short_gap`] after the last reclaim and twice as long each time
//! memory was back before that wait ended ([`Reclaimer::host_short_wait`]), for the same reason
//! as the idle repeats.
//!
//! Between those, and whether or not the host is short, the guest keeps only its working set:
//! all the page cache beyond a target goes back in one trim of the coldest pages, on the next
//! look that finds it, while the guest is not under memory pressure. Only an app that has just
//! opened holds the trim back for a while, because it is still reading its files, and that
//! protects only its own memory: an app that closes has what it left returned the moment its
//! processes exit ([`Reclaimer::app_closed`]), whatever else is opening. The target follows the
//! guest's own signal, the evicted file pages it reads back (`workingset_refault_file`): cache
//! that returns soon after a trim was in use, so the target rises; while none returns, it falls
//! back to its floor, and the floor itself halves its way back down after each quiet stretch.
//! What Android reads back while it boots and settles is the boot's own work, not an app's
//! working set, so it is not counted ([`Reclaimer::booted`]). Nor is what an app reads back in
//! the first minute after its task appears ([`ReclaimPolicy::launch_settle`]): its APK, its
//! compiled code and the Google Play services files it starts with are read once, not over and
//! over. With no task in use there is no app to keep cache for, so the target stays near its
//! floor: only trims the system reads back raise it, up to
//! [`ReclaimPolicy::idle_keep_cache_max_kb`]. Each task whose window is shown may raise it by a
//! little, and a minimized one by less ([`Reclaimer::tasks_seen`]).
//!
//! A trim whose cache comes straight back was taken from the apps' working set, and trimming it
//! again only makes them read it again: on the owner's PC, with YouTube and FLO shown, a trim
//! every 19 s took some 450 MiB that was read back within 20 s, about 24 MiB/s, while the
//! average page cache stayed where it was. So such a trim sets the target to what it left plus
//! what came back, past the shown tasks' allowance if need be (never past
//! [`ReclaimPolicy::keep_cache_max_kb`]), and the next trim waits longer, doubling each time
//! ([`ReclaimPolicy::refault_backoff_min`]). The wait holds from the first trim, with no app
//! open as with apps, and while Android boots and settles: with no app open on the owner's PC
//! (1.0.1-dev.39) a trim ran on every look in the 90 s after the boot, and 2.2 GB of what they
//! took was read back. The first trim nobody reads back ends the wait and starts the target
//! back down, and cache past [`ReclaimPolicy::backoff_ceiling_kb`] is trimmed whatever the
//! wait. While a window is shown the trim takes page cache only
//! ([`Reclaimer::trim_swappiness`]).
//!
//! What a trim takes and the apps read again within a minute is their working set, however
//! slowly it comes back: every look in the minute after a trim that reads back
//! [`ReclaimPolicy::refault_limit_kb`] or more counts, and once half of the trim has come back
//! the target rises to what it left plus what came back
//! ([`ReclaimPolicy::readback_window`]). A trim whose cache would mostly be read back does not
//! run: while the evicted page cache read back in the last minute (since the last trim, if that
//! was later) is half or more of what a due trim would take, and the target may still rise for
//! the tasks in use, the trim waits
//! ([`Reclaimer::trim_skipped`]). Nor does a trim run while an app launches: what it reads then
//! is in use, and on the owner's PC (1.0.1-dev.42) a trim of 276 MiB 41 s after FLO opened was
//! being read back within 10 s.
//!
//! This module is the decision alone, so it runs and is tested on any platform; the daemon
//! applies it on Android by setting [`RECLAIM_PROPERTY`], which the image's init script acts on.

use std::collections::VecDeque;
use std::time::Duration;

/// The property init watches: set to `1`, init drops the caches, compacts memory and sets it
/// back to `0`.
pub const RECLAIM_PROPERTY: &str = "vendor.dsa.memory.reclaim";

/// The property init watches for the working set trim: set to `1`, init asks the kernel to
/// reclaim [`TRIM_SIZE_PROPERTY`] MiB of the coldest pages, mostly page cache (cgroup
/// `memory.reclaim`), and
/// sets it back to `0`.
pub const TRIM_PROPERTY: &str = "vendor.dsa.memory.trim";

/// How much the next working set trim takes, in MiB. The daemon sets it before [`TRIM_PROPERTY`].
pub const TRIM_SIZE_PROPERTY: &str = "vendor.dsa.memory.trim_size";

/// The `swappiness` the next working set trim passes to `memory.reclaim`. The daemon sets it
/// before [`TRIM_PROPERTY`], to [`Reclaimer::trim_swappiness`].
pub const TRIM_SWAPPINESS_PROPERTY: &str = "vendor.dsa.memory.trim_swappiness";

/// The trim's `swappiness` while a task's window is shown: page cache only.
///
/// The trim writes the root cgroup's `memory.reclaim`. The image sets neither
/// `ro.config.low_ram` nor `ro.config.per_app_memcg`, and libprocessgroup gives apps memory
/// cgroups of their own only when per-app memcg is on, so there is no shown app's cgroup to
/// leave out of the trim or to trim at another `swappiness`; nor can a reclaim of the root
/// leave out one of its children. The root's reclaim takes from every process alike, and at
/// 30 it took the shown app's own heap: on the owner's PC one trim moved the apps' memory from
/// 315 to 133 MiB into zram while YouTube played, and it was back at 315 within 20 s.
pub const SHOWN_TRIM_SWAPPINESS: u32 = 0;

/// The trim's `swappiness` while no window is shown: mostly page cache, and the coldest
/// anonymous memory (a background service's heap) into zram, rather than more of the files.
pub const HIDDEN_TRIM_SWAPPINESS: u32 = 30;

/// The property init reads for the size of each of the idle reclaim's four steps that move
/// cold anonymous pages to zram, in MiB. The daemon sets it before [`RECLAIM_PROPERTY`].
pub const RECLAIM_STEP_PROPERTY: &str = "vendor.dsa.memory.reclaim_step";

/// The size of each of the idle reclaim's four zram steps, in MiB: together, half of the
/// guest's anonymous memory, the coldest first. A fixed gigabyte took more than the guest
/// had, so the hot pages of the processes still running (the system server, the display)
/// went to zram too and came straight back, each time as a compressed copy and then a
/// decompressed one, both in pages the host had already been given back. The host's commit
/// for the VM then rose for seconds after the windows closed instead of falling.
pub fn reclaim_step_mib(memory: &MemInfo) -> u64 {
    (memory.anon_pages_kb / 2 / 4 / 1024).max(1)
}

/// The least time between two looks at the guest's memory.
///
/// The daemon does not look on a clock. It looks when something happened that can move the
/// guest's memory or the decision ([`next_look`]): an app's last window closed (at once), a task
/// opened or ended, a window was shown or hidden, the screen or the host's memory changed, an
/// app's process started, exited, froze, thawed or ran, a task waited on the disk (the page
/// cache grows only by what is read or written), the kernel reported a memory stall, or a
/// reclaim ran. Memory in use grows only when something runs, and each of those says so. A
/// decision that waits only for time to pass (an app that has just opened, the wait after a
/// trim that came back, the wait between two idle reclaims) asks for a look when that time is
/// up ([`Reclaimer::next_due`]). While nothing happens and nothing is due, the daemon does not
/// wake: in Doze with no window it reads nothing.
///
/// Events that come faster than this are taken together, one look every `CHECK_INTERVAL`
/// while they keep coming, so the counts kept in looks ([`BOOT_SETTLE_LOOKS`],
/// [`WORKING_SET_DECAY_LOOKS`], [`REFAULT_SETTLE_LOOKS`],
/// [`ReclaimPolicy::refault_hold_looks`]) still count this many seconds of a busy guest. A quiet
/// guest neither learns nor forgets its working set: nothing it does reads or grows its cache.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// When the daemon looks at the guest's memory next, at `now` (any monotonic clock): at once for
/// an `event` (something that can move memory happened since the last look), but no sooner than
/// [`CHECK_INTERVAL`] after `last_look`; otherwise when the decision asks for it (`due`, from
/// [`Reclaimer::next_due`]), on the same pacing. `None` while nothing happened and nothing is
/// due: the daemon then sleeps until the next event, without a limit.
pub fn next_look(
    now: Duration,
    last_look: Option<Duration>,
    event: bool,
    due: Option<Duration>,
) -> Option<Duration> {
    let paced = |at: Duration| last_look.map_or(at, |last| at.max(last + CHECK_INTERVAL));
    if event {
        Some(paced(now))
    } else {
        due.map(paced)
    }
}

/// The longest the reclaim after an app closes waits for that app's processes to exit. The
/// agent ends them as the window closes, so they are normally gone within milliseconds; one
/// it keeps running (a widget, a foreground service) does not hold the reclaim back longer.
pub const EXIT_WAIT_LIMIT: Duration = Duration::from_secs(2);

/// Whether one of `cmdlines` (the contents of `/proc/<pid>/cmdline`) is a process of
/// `package`: Android names an app's processes after its package, and its other processes
/// `<package>:<name>`.
pub fn package_running(cmdlines: &[String], package: &str) -> bool {
    cmdlines.iter().any(|line| {
        let name = line.split('\0').next().unwrap_or("");
        name == package
            || name
                .strip_prefix(package)
                .is_some_and(|rest| rest.starts_with(':'))
    })
}

/// The fields of `/proc/meminfo` the decision uses, in KiB.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemInfo {
    pub mem_total_kb: u64,
    pub mem_free_kb: u64,
    pub buffers_kb: u64,
    pub cached_kb: u64,
    pub shmem_kb: u64,
    pub slab_reclaimable_kb: u64,
    pub anon_pages_kb: u64,
    /// The kernel's slab it cannot drop, for the log of what a reclaim returned.
    pub slab_unreclaimable_kb: u64,
    /// Swap (zram) in all and free, for the same.
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
}

impl MemInfo {
    /// Reads `/proc/meminfo`'s `Name: value kB` lines. A line it does not know or cannot
    /// read is skipped.
    pub fn parse(text: &str) -> MemInfo {
        let mut info = MemInfo::default();
        for line in text.lines() {
            let Some((name, rest)) = line.split_once(':') else {
                continue;
            };
            let Some(Ok(value)) = rest.split_whitespace().next().map(str::parse::<u64>) else {
                continue;
            };
            match name.trim() {
                "MemTotal" => info.mem_total_kb = value,
                "MemFree" => info.mem_free_kb = value,
                "Buffers" => info.buffers_kb = value,
                "Cached" => info.cached_kb = value,
                "Shmem" => info.shmem_kb = value,
                "SReclaimable" => info.slab_reclaimable_kb = value,
                "AnonPages" => info.anon_pages_kb = value,
                "SUnreclaim" => info.slab_unreclaimable_kb = value,
                "SwapTotal" => info.swap_total_kb = value,
                "SwapFree" => info.swap_free_kb = value,
                _ => {}
            }
        }
        info
    }

    /// The memory in use that dropping caches can free: the page cache without shared
    /// memory (which lives in it but cannot be dropped), buffers, and reclaimable slab.
    pub fn droppable_kb(&self) -> u64 {
        self.cached_kb
            .saturating_sub(self.shmem_kb)
            .saturating_add(self.buffers_kb)
            .saturating_add(self.slab_reclaimable_kb)
    }

    /// What an idle reclaim can act on: the droppable memory, and anonymous memory it can
    /// swap to zram.
    pub fn reclaimable_kb(&self) -> u64 {
        self.droppable_kb().saturating_add(self.anon_pages_kb)
    }

    /// The memory in use, free memory aside.
    pub fn used_kb(&self) -> u64 {
        self.mem_total_kb.saturating_sub(self.mem_free_kb)
    }
}

/// What the guest's memory looked like around a reclaim: `/proc/meminfo`, zram's `mm_stat`
/// (what it holds and what that takes) and the free memory the host has taken back
/// (`page_reporting.reported_kb`), when they can be read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReclaimReading {
    pub memory: MemInfo,
    /// zram's data before compression and the memory it takes, in KiB.
    pub zram: Option<(u64, u64)>,
    pub reported_kb: Option<u64>,
    /// What the kernel counted so far, when it can be read.
    pub counters: Option<ReclaimCounters>,
}

/// What the kernel counted since it started of the memory it took back, in KiB (the drops aside).
/// These only grow, so what a reclaim freed is their growth, whatever other processes took
/// meanwhile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReclaimCounters {
    /// Every page reclaimed, app memory at its size before compression (`pgsteal_anon` and
    /// `pgsteal_file`).
    pub reclaimed_kb: u64,
    /// The file pages among them (`pgsteal_file`).
    pub reclaimed_file_kb: u64,
    /// Those the kernel reclaimed of itself, on its own thread or for a process that needed
    /// pages (`pgsteal_kswapd`, `pgsteal_direct`, `pgsteal_khugepaged`). The rest is what was
    /// asked of it through a group's `memory.reclaim`.
    pub reclaimed_unasked_kb: u64,
    /// How many times the caches were dropped (`drop_pagecache`). The kernel does not count the
    /// pages a drop frees.
    pub drops: u64,
    /// What was read from block devices other than to swap in (`pgpgin` less `pswpin`): what
    /// the page cache can have taken in.
    pub read_kb: u64,
    /// The pages zram freed as it compacted its store (the seventh number of `mm_stat`).
    pub zram_compacted_kb: u64,
}

impl ReclaimCounters {
    /// Reads them from `/proc/vmstat`, with pages of `page_kb` KiB, and zram's `mm_stat`. A
    /// number that is not there reads as 0.
    pub fn parse(vmstat: &str, mm_stat: &str, page_kb: u64) -> ReclaimCounters {
        let count = |name: &str| {
            vmstat
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(0)
        };
        let pages = |name: &str| count(name).saturating_mul(page_kb);
        let file_kb = pages("pgsteal_file");
        ReclaimCounters {
            reclaimed_kb: pages("pgsteal_anon").saturating_add(file_kb),
            reclaimed_file_kb: file_kb,
            reclaimed_unasked_kb: ["pgsteal_kswapd", "pgsteal_direct", "pgsteal_khugepaged"]
                .into_iter()
                .map(pages)
                .fold(0, u64::saturating_add),
            drops: count("drop_pagecache"),
            read_kb: count("pgpgin").saturating_sub(pages("pswpin")),
            zram_compacted_kb: mm_stat
                .split_whitespace()
                .nth(6)
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0)
                .saturating_mul(page_kb),
        }
    }
}

impl ReclaimReading {
    /// How much of the guest's memory the reclaim between `self` and `after` freed, in KiB. What
    /// processes took meanwhile hides none of it. It is the sum of:
    ///
    /// - what was reclaimed through `memory.reclaim`, app memory and page cache, from the
    ///   kernel's count. What the kernel reclaims of itself meanwhile is left out.
    /// - what dropping the caches freed of the page cache, when it ran: what the cache lost, with
    ///   what was read into it meanwhile added back and what was reclaimed from it, by anyone,
    ///   taken off. A read that does not go through the cache is added back too, so this is
    ///   held to the cache there was.
    /// - what it freed of the kernel's caches, for which the kernel has no count: what they
    ///   shrank by.
    /// - what zram's compaction freed, from zram's count. A recompressed page whose old copy had
    ///   a block of the store to itself freed that at once and is not counted.
    ///
    /// Where the counts cannot be read, it is what the guest uses less of.
    pub fn given_back_kb(&self, after: &ReclaimReading) -> u64 {
        let (Some(b), Some(a)) = (self.counters, after.counters) else {
            return self.memory.used_kb().saturating_sub(after.memory.used_kb());
        };
        let grew = |count: fn(&ReclaimCounters) -> u64| count(&a).saturating_sub(count(&b));
        let asked_kb = grew(|c| c.reclaimed_kb).saturating_sub(grew(|c| c.reclaimed_unasked_kb));
        let dropped_kb = if grew(|c| c.drops) == 0 {
            0
        } else {
            let cache_kb = |m: &MemInfo| m.cached_kb.saturating_sub(m.shmem_kb) + m.buffers_kb;
            let before_kb = cache_kb(&self.memory);
            let cache_kb = before_kb
                .saturating_add(grew(|c| c.read_kb))
                .saturating_sub(cache_kb(&after.memory))
                .saturating_sub(grew(|c| c.reclaimed_file_kb))
                .min(before_kb);
            let slab_kb = self
                .memory
                .slab_reclaimable_kb
                .saturating_sub(after.memory.slab_reclaimable_kb);
            cache_kb.saturating_add(slab_kb)
        };
        asked_kb
            .saturating_add(dropped_kb)
            .saturating_add(grew(|c| c.zram_compacted_kb))
    }
}

/// How long the daemon waits for init to finish a reclaim before it says what it returned.
/// init runs each step in turn and sets the property back to `0` when done; a reclaim takes
/// well under a second, a large one a few.
pub const OUTCOME_WAIT_LIMIT: Duration = Duration::from_secs(15);

/// The log line for what a reclaim (`what`) returned, step by step, from the readings before
/// and after it, `took` apart. Each step shows in its own number: dropping the caches in the
/// page cache and the reclaimable kernel caches, moving app memory to zram in the app memory
/// and the swap in use, zram's compression and compaction in what zram takes, and the report
/// of every free page in what the host has back. The kernel's unreclaimable slab is shown too,
/// though no step can drop it: it is the kernel's own objects in use, and what is left of it
/// after a heavy session says how much the kernel itself kept.
pub fn reclaim_outcome_line(
    what: &str,
    before: &ReclaimReading,
    after: &ReclaimReading,
    took: Duration,
) -> String {
    fn mib(kb: u64) -> u64 {
        kb / 1024
    }
    fn change(before: u64, after: u64) -> String {
        format!("{} -> {} MiB", mib(before), mib(after))
    }
    let (b, a) = (&before.memory, &after.memory);
    let page_cache = |m: &MemInfo| m.cached_kb.saturating_sub(m.shmem_kb) + m.buffers_kb;
    let swapped = |m: &MemInfo| m.swap_total_kb.saturating_sub(m.swap_free_kb);
    let mut line = format!(
        "{what} returned in {} ms: free {}; page cache {}; reclaimable kernel caches {}; \
         unreclaimable kernel caches {}; app memory {}; swapped {}",
        took.as_millis(),
        change(b.mem_free_kb, a.mem_free_kb),
        change(page_cache(b), page_cache(a)),
        change(b.slab_reclaimable_kb, a.slab_reclaimable_kb),
        change(b.slab_unreclaimable_kb, a.slab_unreclaimable_kb),
        change(b.anon_pages_kb, a.anon_pages_kb),
        change(swapped(b), swapped(a)),
    );
    if let (Some((b_orig, b_used)), Some((a_orig, a_used))) = (before.zram, after.zram) {
        line.push_str(&format!(
            "; zram {} MiB in {} -> {} MiB in {}",
            mib(b_orig),
            mib(b_used),
            mib(a_orig),
            mib(a_used)
        ));
    }
    if let (Some(b_reported), Some(a_reported)) = (before.reported_kb, after.reported_kb) {
        line.push_str(&format!(
            "; taken back by the host {}",
            change(b_reported, a_reported)
        ));
    }
    line
}

/// Whether `/proc/pressure/memory` shows the guest short of memory: tasks stalled on it for
/// `threshold` percent or more of the last 10 seconds (the `some` line's `avg10`). Text that
/// cannot be read counts as pressure, so the trim stays out of the way when unsure.
pub fn memory_pressure(text: &str, threshold: f64) -> bool {
    let avg10 = text
        .lines()
        .find_map(|line| line.strip_prefix("some "))
        .and_then(|rest| {
            rest.split_whitespace()
                .find_map(|f| f.strip_prefix("avg10="))
        })
        .and_then(|v| v.parse::<f64>().ok());
    avg10.is_none_or(|v| v >= threshold)
}

/// How much page cache the kernel has read back soon after evicting it, in KiB: the
/// `workingset_refault_file` count of `/proc/vmstat` (in pages of `page_kb` KiB). It only
/// grows; the reclaimer looks at how much it grew between two looks. `None` when the line is
/// missing.
pub fn file_refaults_kb(vmstat: &str, page_kb: u64) -> Option<u64> {
    vmstat.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("workingset_refault_file") {
            return None;
        }
        fields
            .next()?
            .parse::<u64>()
            .ok()
            .map(|pages| pages.saturating_mul(page_kb))
    })
}

/// The counters of `/proc/vmstat` that say what the guest read and swapped, in KiB: evicted
/// page cache read back (`workingset_refault_file`), everything read from block devices, zram
/// included (`pgpgin`, which the kernel already gives in KiB), and pages swapped in and out
/// (`pswpin`, `pswpout`). A line the kernel lacks reads as 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VmCounters {
    pub refault_file_kb: u64,
    pub read_kb: u64,
    pub swap_in_kb: u64,
    pub swap_out_kb: u64,
}

impl VmCounters {
    /// Reads them from `/proc/vmstat`, with pages of `page_kb` KiB.
    pub fn parse(vmstat: &str, page_kb: u64) -> VmCounters {
        let mut counters = VmCounters::default();
        for line in vmstat.lines() {
            let mut fields = line.split_whitespace();
            let (Some(name), Some(Ok(value))) =
                (fields.next(), fields.next().map(str::parse::<u64>))
            else {
                continue;
            };
            match name {
                "workingset_refault_file" => {
                    counters.refault_file_kb = value.saturating_mul(page_kb)
                }
                "pgpgin" => counters.read_kb = value,
                "pswpin" => counters.swap_in_kb = value.saturating_mul(page_kb),
                "pswpout" => counters.swap_out_kb = value.saturating_mul(page_kb),
                _ => {}
            }
        }
        counters
    }
}

/// What the guest read back and swapped between the trim before (`previous`, `None` for the
/// first since the boot) and this one (`now`), for the trim's log line: the next measurement
/// then shows how much of each trim comes back and whether it went to zram.
pub fn trim_counters_line(previous: Option<&VmCounters>, now: &VmCounters) -> String {
    let base = previous.copied().unwrap_or_default();
    let mib = |now: u64, before: u64| now.saturating_sub(before) / 1024;
    format!(
        "{}: {} MiB of evicted page cache read back, {} MiB read from block devices, \
         {} MiB swapped in, {} MiB swapped out",
        if previous.is_some() {
            "since the last trim"
        } else {
            "since the boot"
        },
        mib(now.refault_file_kb, base.refault_file_kb),
        mib(now.read_kb, base.read_kb),
        mib(now.swap_in_kb, base.swap_in_kb),
        mib(now.swap_out_kb, base.swap_out_kb),
    )
}

/// Why the daemon asks for a reclaim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// No app task is open.
    Idle,
    /// Most of the memory in use is cache the guest can drop.
    MostlyCache,
    /// Cold cache has piled up past the guest's working set: all of it
    /// ([`Reclaimer::trim_mib`]) goes back to the host at once. It runs whether or not the
    /// host is short of memory, so the guest keeps only what it uses.
    Gradual,
    /// The host is short of memory.
    HostShort,
    /// An app's last window closed: what it held goes back now, whatever else is opening.
    AppClosed,
}

/// The decision's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReclaimPolicy {
    /// How long the guest must have no app task before its idle reclaim. None by default:
    /// the first look after the last task closes reclaims.
    pub idle_after: Duration,
    /// The least time between two reclaims.
    pub min_gap: Duration,
    /// The share of the memory in use, in percent, that droppable cache must reach for a
    /// reclaim while tasks are open.
    pub cache_percent: u64,
    /// The least droppable cache worth a reclaim, in KiB: below it the cost of reading the
    /// files again outweighs what the host gets back. While idle, anonymous memory counts too.
    pub min_droppable_kb: u64,
    /// The least time between two idle reclaims in one idle stretch, the first time: the
    /// stretch's first reclaim never waits, a repeat waits this long after the reclaim before it.
    ///
    /// Three minutes: on the owner's PC (1.0.1-dev.39), with no app open and no wait, the idle
    /// reclaim ran ten times in ten minutes, the later ones 10 to 90 s apart. Each left some 80
    /// MiB reclaimable and found it back near 200 MiB 40 s later, as the processes still running
    /// read their pages back from zram and their files from the disk, so what each returned to
    /// the host lasted seconds and cost a read of all of it.
    pub idle_repeat: Duration,
    /// The longest the wait between two idle reclaims grows to. Each repeat that finds memory
    /// grown back before its wait ended (its saving did not outlast the wait) doubles the wait
    /// for the next; one that does not sets it back to `idle_repeat`. The page cache that grows
    /// back meanwhile still goes to the trim.
    pub idle_repeat_max: Duration,
    /// How much reclaimable memory must have come back since the last idle reclaim for
    /// another, in KiB. A guest that stays small is left alone.
    pub idle_growth_kb: u64,
    /// The least time between two working set trims.
    pub trim_gap: Duration,
    /// The least page cache the working set trim leaves alone while a task is in use, in KiB:
    /// warm files of the open apps. It is where the working set target starts and the lowest it
    /// goes while tasks are in use; what the apps read back of a trim raises the target from
    /// there.
    ///
    /// 64 MiB, as with no task in use. The 160 MiB this was came from a memory audit of
    /// 1.0.1-dev.7, when the framework's files, system_server's and SurfaceFlinger's were page
    /// cache too. The system partitions are now mapped straight from the host, and on the
    /// owner's PC (1.0.1-dev.42) with FLO, the Play Store and Play services running, every file
    /// page their processes mapped came to 92 MiB, APEX libraries included. A floor above what
    /// the apps map kept cache nobody read: the trim left 160 MiB and the page cache stood at
    /// 272 MiB with one app open.
    pub keep_cache_kb: u64,
    /// The same while no task is in use, in KiB: the target then starts at it and falls back to
    /// it, and only trims read back raise it ([`ReclaimPolicy::idle_keep_cache_max_kb`]).
    ///
    /// 64 MiB: on the owner's PC (1.0.1-dev.37), with no app open, a floor of 160 MiB kept the
    /// page cache between 160 and 224 MiB between idle reclaims, while an idle reclaim leaves 25
    /// to 53 MiB, the files the running processes map. The 160 MiB was set before the system
    /// partitions were mapped straight from the host, when the framework's own files were page
    /// cache too. With no app there is no working set to keep: what the trim takes is mostly
    /// what background work read once.
    pub idle_keep_cache_kb: u64,
    /// The most the working set target rises to while no task is in use, in KiB, when trims
    /// are read back. 160 MiB, what one shown app may keep without trims read back (the floor
    /// and one shown task's allowance): a guest with no app keeps no more page cache than one
    /// with an app.
    ///
    /// On the owner's PC (1.0.1-dev.39), with no app open, the target held at the 64 MiB floor
    /// and trims every 5 to 20 s took files the system read straight back (56 to 594 MiB before
    /// the next trim, 2.2 GB in the 90 s after the boot), while the page cache sat near 100 MiB
    /// anyway. What a trim with no app open finds read back now raises the target as it does for
    /// an app, up to this.
    pub idle_keep_cache_max_kb: u64,
    /// The most the working set target rises to, in KiB, however often evicted files are read
    /// back and however many tasks are in use. 768 MiB, about what eight shown tasks may keep
    /// ([`ReclaimPolicy::task_cache_kb`]): beyond that, an app's files are cheaper to read
    /// again than to keep from the host.
    pub keep_cache_max_kb: u64,
    /// The least cache above the working set target worth a trim, in KiB.
    pub min_trim_kb: u64,
    /// The most one trim takes, in KiB. Unbounded by default: an excess that went back in
    /// slices would sit in the guest for several looks.
    pub max_trim_kb: u64,
    /// How long after an app opens the trims and cache drops wait: an app that has just
    /// started is reading its files, and trimming them then would make it read them twice.
    /// An app closing does not wait: what it read is no longer anyone's.
    pub settle_after: Duration,
    /// How much evicted page cache read back between two looks, in KiB, says the cache trimmed
    /// was in use: the target rises by `min_trim_kb` and that look trims nothing. A quarter of
    /// it or less lets the target fall back by `min_trim_kb`.
    pub refault_limit_kb: u64,
    /// The least time between two reclaims while the host is short of memory, the first time.
    /// The second also waits for [`ReclaimPolicy::idle_growth_kb`] to come back since the first.
    /// Each repeat that finds memory grown back before its wait ended (its saving did not
    /// outlast the wait) doubles the wait for the next, up to
    /// [`ReclaimPolicy::idle_repeat_max`]; one that does not, and the host no longer being
    /// short, set it back to this.
    ///
    /// On the owner's PC (1.1.1-dev.82), with no app open and the host short, a reclaim ran
    /// every 61 s: each dropped the page cache to 63-212 MiB, and within half a minute the
    /// processes still running read their own files back (framework.jar, services.jar, Play
    /// services' APK and odex), some 300 MiB, so the next minute found it grown back. The guest
    /// read about 390 MiB from its disks in 52 s, against 10 MiB in 61 s when left alone, and
    /// what each reclaim returned to the host lasted seconds.
    pub host_short_gap: Duration,
    /// How much the working set target may rise above `keep_cache_kb` for each task in use
    /// whose window is shown, in KiB, up to `keep_cache_max_kb`. With no task in use the target
    /// stays at `idle_keep_cache_kb`: what is read back then is the system's background work, and
    /// keeping cache for it is what left some 650 MiB of page cache in an idle guest on the
    /// owner's PC.
    ///
    /// 192 MiB is about three times what an app in steady use was measured to read back: on the
    /// owner's PC (v0.2.2), with only the Play Store shown, a trim of about 100 MiB came back 60 %
    /// within 20 s, so the Play Store's steady working set sat some 60 MiB above the floor. The
    /// 768 MiB this was before let launch-time reads keep 800 MiB of page cache for one window
    /// (0.2.4-dev.11), where 0.2.4-dev.3 had worked with 414 MiB.
    ///
    /// 96 MiB is about one and a half times that 60 MiB. With one app shown the cache now stays
    /// at 256 MiB, where it stayed at 448 MiB before. What an app reads back look by look raises
    /// the target up to the allowance and no further; only a trim whose cache comes back takes
    /// it past, to what that trim left plus what came back, up to `keep_cache_max_kb`. Held at
    /// the allowance, two windows (352 MiB) had some 450 MiB trimmed and read back every 19 s.
    pub task_cache_kb: u64,
    /// The same for a task in use whose window is minimized, in KiB. It draws nothing and reads
    /// little, so it keeps a third of a shown task's allowance (32 MiB); when it is shown again, what it
    /// reads back raises the target again.
    pub minimized_task_cache_kb: u64,
    /// How long after a task appears the refaults are not counted toward the working set. A
    /// starting app reads its APK, its compiled code (odex, vdex) and Google Play services'
    /// files, nearly all of it once: on the owner's PC (0.2.4-dev.11) those reads raised the
    /// target to 800 MiB with only the Play Store shown, and the cache was kept. The trim waits
    /// for the launch to end, unless the cache passes [`ReclaimPolicy::backoff_ceiling_kb`], so
    /// the starting app is not made to read its files twice: on the owner's PC (1.0.1-dev.42) a
    /// trim of 276 MiB 41 s after FLO opened was being read back within 10 s. What the launch
    /// read once goes with the first trim after it.
    pub launch_settle: Duration,
    /// How many looks in a row the refaults may hold a due trim back while tasks are in use.
    /// After that the trim runs anyway, down to the target, which the refaults have raised by
    /// then. An app that streams (a video, music) reads back what it wrote to its cache on
    /// every look, so the refaults never stopped and the trim never ran: on the owner's PC
    /// (0.2.4-dev) the page cache stood at 849 MiB with two windows shown, whose allowance is
    /// 640 MiB, while a 4K video played. Six looks is half a minute, longer than any app that
    /// only opened a file reads it back.
    pub refault_hold_looks: u32,
    /// How long the next working set trim waits after one whose cache came back (a quarter of
    /// it or more, while tasks are in use), the first time. Each further trim that comes back
    /// doubles it, up to [`ReclaimPolicy::refault_backoff_max`]; the first one that does not, a
    /// window minimized and an app closing end it. Trimming again on the next look took the
    /// same files every 19 s on the owner's PC.
    pub refault_backoff_min: Duration,
    /// The longest that wait grows to: cache a trim would take still goes back within it.
    pub refault_backoff_max: Duration,
    /// The page cache, in KiB, past which the trim runs whatever the wait, down to the target,
    /// so cache never piles up while the trim backs off. 1 GiB is above the most a working set
    /// keeps (`keep_cache_max_kb`) by more than a trim's worth.
    pub backoff_ceiling_kb: u64,
    /// How long after a trim what of it the apps read back counts as their working set, and how
    /// far back a due trim looks for page cache read back before it runs. A minute: on the
    /// owner's PC (1.0.1-dev.42) a quarter of a 276 MiB trim taken while FLO started was read
    /// back within 10 s, and the trim then waited a minute and took the same files again.
    pub readback_window: Duration,
}

impl Default for ReclaimPolicy {
    fn default() -> Self {
        ReclaimPolicy {
            idle_after: Duration::ZERO,
            min_gap: Duration::from_secs(10 * 60),
            cache_percent: 50,
            min_droppable_kb: 128 * 1024,
            idle_repeat: Duration::from_secs(3 * 60),
            idle_repeat_max: Duration::from_secs(24 * 60),
            idle_growth_kb: 64 * 1024,
            trim_gap: Duration::ZERO,
            keep_cache_kb: 64 * 1024,
            idle_keep_cache_kb: 64 * 1024,
            idle_keep_cache_max_kb: 160 * 1024,
            keep_cache_max_kb: 768 * 1024,
            min_trim_kb: 64 * 1024,
            max_trim_kb: u64::MAX,
            settle_after: Duration::from_secs(30),
            refault_limit_kb: 16 * 1024,
            host_short_gap: Duration::from_secs(60),
            task_cache_kb: 96 * 1024,
            minimized_task_cache_kb: 32 * 1024,
            launch_settle: Duration::from_secs(60),
            refault_hold_looks: 6,
            refault_backoff_min: Duration::from_secs(60),
            refault_backoff_max: Duration::from_secs(10 * 60),
            backoff_ceiling_kb: 1024 * 1024,
            readback_window: Duration::from_secs(60),
        }
    }
}

/// Decides, each time it is asked, whether the guest should drop its caches now.
#[derive(Debug, Clone)]
pub struct Reclaimer {
    policy: ReclaimPolicy,
    /// When the guest last had no task after having one (or since start).
    idle_since: Option<Duration>,
    /// Whether the current idle stretch has had its reclaim.
    idle_reclaimed: bool,
    last_reclaim: Option<Duration>,
    last_trim: Option<Duration>,
    /// Whether the next look at memory is the first since a reclaim, which sets `idle_floor_kb`.
    measure_floor: bool,
    /// What was left reclaimable just after the last reclaim, in KiB, and while no task is in
    /// use, the least any look has found since (see [`Reclaimer::idle_floor_kb`]).
    idle_floor_kb: Option<u64>,
    /// The floor the last [`Reason::Idle`] counted growth from, when it was a repeat in its idle
    /// stretch rather than the stretch's first.
    idle_grew_from_kb: Option<u64>,
    /// How long the next repeat of the idle reclaim waits after the last reclaim
    /// ([`ReclaimPolicy::idle_repeat`]).
    idle_wait: Duration,
    /// How long after the last reclaim a look first found memory grown back by
    /// [`ReclaimPolicy::idle_growth_kb`] while no task is in use; `None` while none has.
    regrown_since_reclaim: Option<Duration>,
    /// The same as it was at the last repeat of the idle reclaim, for the log.
    last_idle_regrown_after: Option<Duration>,
    /// The host said it is short of memory.
    host_short: bool,
    /// The page cache the apps are taken to need, in KiB: the working set trim leaves this much.
    /// It follows the refaults (see [`Reclaimer::refaults`]).
    target_kb: u64,
    /// The refault count at the last look, in KiB.
    last_refaults_kb: Option<u64>,
    /// Evicted cache came back since the last look: this look trims nothing.
    refaulting: bool,
    /// The number of open tasks at the last look, and when it last changed.
    last_tasks: Option<usize>,
    tasks_changed: Option<Duration>,
    /// What the last working set trim asks for, in KiB.
    trim_kb: u64,
    /// The least the target falls to now, in KiB: `keep_cache_kb`, raised when what a trim
    /// took came back (see [`Reclaimer::refaults`]), and back to `keep_cache_kb` when an app
    /// closes.
    floor_kb: u64,
    /// The last trim not yet judged: the refault count when it ran, what it took and the
    /// target it left, in KiB.
    trim_mark: Option<TrimMark>,
    /// Looks left in which refaults say nothing about the working set: a full reclaim dropped
    /// every cache, and what the running apps read back right after is their own working set
    /// coming back, not cache a trim took by mistake.
    refault_settle: u32,
    /// A reclaim for the host's shortage ran in this stretch of it: the next waits for memory
    /// to come back first ([`ReclaimPolicy::idle_growth_kb`]).
    host_short_reclaimed: bool,
    /// How long the next repeat of the reclaim for the host's shortage waits after the last
    /// reclaim ([`ReclaimPolicy::host_short_gap`]).
    host_short_wait: Duration,
    /// How long after the last reclaim a look first found memory grown back by
    /// [`ReclaimPolicy::idle_growth_kb`], with tasks in use or none; `None` while none has.
    host_short_regrown: Option<Duration>,
    /// The same as it was at the last repeat of the reclaim for the host's shortage, for the log.
    last_host_short_regrown_after: Option<Duration>,
    /// Whether Android is still booting or settling after it, when refaults are not counted.
    boot: Boot,
    /// Looks in a row in which little evicted cache came back, toward the next step down of the
    /// floor ([`WORKING_SET_DECAY_LOOKS`]).
    quiet_looks: u32,
    /// The tasks in use at the last [`Reclaimer::tasks_seen`], and how many of them had their
    /// window shown. `None` until the daemon says: every task in use then counts as shown.
    seen_tasks: Option<usize>,
    shown_tasks: Option<usize>,
    /// Until when the refaults are an app's launch, not its working set.
    launch_until: Option<Duration>,
    /// Whether the last [`Reclaimer::tasks_seen`] fell inside that launch.
    launching: bool,
    /// Looks in a row in which refaults held a due trim back
    /// ([`ReclaimPolicy::refault_hold_looks`]).
    held_looks: u32,
    /// The page cache, in KiB, that trims read back have shown the tasks in use need: what such
    /// a trim left plus what came back. The target may rise to it past the tasks' allowance.
    proven_kb: u64,
    /// How long the next trim waits after the last, while trims keep coming back
    /// ([`ReclaimPolicy::refault_backoff_min`]). Zero when they do not.
    backoff: Duration,
    /// The last trim not yet found read back, for the wait: the refault count when it ran and
    /// what it took, in KiB. Unlike `trim_mark` it is judged during a launch and while Android
    /// settles after its boot too, with tasks in use or none. What comes back then does not
    /// raise the target, since it is read once, but trimming it again on the next look makes it
    /// read a third time: on the owner's PC Settings alone, still starting, was trimmed every
    /// 10 s, and with no app open, in the 90 s after the boot, a trim ran on every look and
    /// 2.2 GB of what they took was read back.
    backoff_mark: Option<(u64, u64)>,
    /// The latest time any call has given, for what [`Reclaimer::refaults`] counts within a
    /// minute.
    now: Duration,
    /// The last trim while its minute lasts ([`ReclaimPolicy::readback_window`]): what of it is
    /// read back then is the apps' working set.
    window_mark: Option<WindowMark>,
    /// The refault count at past looks, oldest first, back to the last one a minute or more
    /// ago: what was read back in the last minute.
    refault_history: VecDeque<(Duration, u64)>,
    /// Why the last [`Reclaimer::decide_under`] did not trim when a trim was otherwise due.
    skipped: Option<TrimSkip>,
    /// The last time a trim's read-back within its minute raised the target, for the log.
    read_back_learnt: Option<ReadBackLearnt>,
    /// When a decision the last look did not take falls due with nothing else happening
    /// ([`Reclaimer::next_due`]).
    due: Option<Duration>,
    /// The daemon looks only on events and when [`Reclaimer::next_due`] says
    /// ([`Reclaimer::paced_by_events`]): a look then stands for every [`CHECK_INTERVAL`] since
    /// the last, as many looks as the daemon would have made on a clock.
    paced: bool,
    /// When the last refault count was taken in, for how many looks the next one stands for.
    last_refaults_at: Option<Duration>,
}

/// A trim during its minute ([`ReclaimPolicy::readback_window`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowMark {
    at: Duration,
    refaults_kb: u64,
    took_kb: u64,
    left_kb: u64,
    /// What of it the looks that read back [`ReclaimPolicy::refault_limit_kb`] or more brought
    /// back, at most `took_kb`.
    back_kb: u64,
}

/// A due trim that did not run because the cache it would take was mostly being read back
/// ([`Reclaimer::trim_skipped`]), in KiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrimSkip {
    /// The evicted page cache read back in the last [`ReclaimPolicy::readback_window`].
    pub read_back_kb: u64,
    /// What the trim would have taken.
    pub would_take_kb: u64,
    /// The working set target it would have trimmed to.
    pub target_kb: u64,
}

/// Most of a trim was read back within its minute, and the target rose for it, in KiB: what
/// the trim took, what of it came back, and what the apps were found to need (what it left plus
/// what came back, at most [`ReclaimPolicy::keep_cache_max_kb`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadBackLearnt {
    pub took_kb: u64,
    pub back_kb: u64,
    pub need_kb: u64,
}

/// Where Android is in its boot, as the working set sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Boot {
    /// Not finished: refaults are not counted.
    Booting,
    /// Finished, this many looks ago: still not counted, until the reads that follow a boot
    /// have quietened ([`BOOT_SETTLE_LOOKS`], [`BOOT_SETTLE_MAX_LOOKS`]).
    Settling(u32),
    /// Refaults say what the apps re-read.
    Settled,
}

/// How many looks after Android has finished booting its refaults are still not counted (two
/// minutes at [`CHECK_INTERVAL`]), and after that until a look in which little comes back.
/// Right after a boot, Play services start, apps are compiled, and the image's files move into
/// place, and nearly every file read is one a trim had just dropped. On the owner's PC
/// (0.2.4-dev.9) those reads raised the working set target to 780 MiB within 20 s of the first
/// trim, and some 650 MiB of page cache then stayed in a guest with no app open.
pub const BOOT_SETTLE_LOOKS: u32 = 24;

/// The most looks after a boot refaults go uncounted (five minutes at [`CHECK_INTERVAL`]),
/// however busy the guest stays.
pub const BOOT_SETTLE_MAX_LOOKS: u32 = 60;

/// How many quiet looks in a row (two minutes at [`CHECK_INTERVAL`]) halve the way from what
/// the working set floor was raised to back to `keep_cache_kb`. Without it the floor stepped
/// down only at the next trim, and the next trim needed more cache than the floor: cache that
/// stayed just under it was kept for good, for apps that were no longer reading it.
pub const WORKING_SET_DECAY_LOOKS: u32 = 24;

/// How many looks after a full reclaim the refaults are not counted (half a minute at
/// [`CHECK_INTERVAL`]). On the owner's PC each cache drop for a host short of memory was
/// followed by some 400 MiB read back within seconds; counted, it raised the working set target
/// 64 MiB a look toward 1 GiB, and the trim then left 500 to 600 MiB of cache in place.
pub const REFAULT_SETTLE_LOOKS: u32 = 6;

/// A working set trim, as the next looks judge it by what of it comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrimMark {
    refaults_kb: u64,
    took_kb: u64,
    left_kb: u64,
}

impl Reclaimer {
    pub fn new(policy: ReclaimPolicy) -> Reclaimer {
        Reclaimer {
            policy,
            idle_since: None,
            idle_reclaimed: false,
            last_reclaim: None,
            last_trim: None,
            measure_floor: false,
            idle_floor_kb: None,
            idle_grew_from_kb: None,
            idle_wait: policy.idle_repeat,
            regrown_since_reclaim: None,
            last_idle_regrown_after: None,
            host_short: false,
            target_kb: policy.keep_cache_kb,
            last_refaults_kb: None,
            refaulting: false,
            last_tasks: None,
            tasks_changed: None,
            trim_kb: 0,
            floor_kb: policy.keep_cache_kb,
            trim_mark: None,
            refault_settle: 0,
            host_short_reclaimed: false,
            host_short_wait: policy.host_short_gap,
            host_short_regrown: None,
            last_host_short_regrown_after: None,
            boot: Boot::Settled,
            quiet_looks: 0,
            seen_tasks: None,
            shown_tasks: None,
            launch_until: None,
            launching: false,
            held_looks: 0,
            proven_kb: 0,
            backoff: Duration::ZERO,
            backoff_mark: None,
            now: Duration::ZERO,
            window_mark: None,
            refault_history: VecDeque::new(),
            skipped: None,
            read_back_learnt: None,
            due: None,
            paced: false,
            last_refaults_at: None,
        }
    }

    /// The same reclaimer for a daemon that looks only on events and when
    /// [`Reclaimer::next_due`] says, not every [`CHECK_INTERVAL`]. What the policy counts in
    /// looks (Android settling after its boot, the refaults ignored after a full reclaim, the
    /// quiet looks that let the working set target fall) then counts every [`CHECK_INTERVAL`]
    /// since the last look, so it takes the same time as on a clock; and [`Reclaimer::next_due`]
    /// also names the moment the target has fallen far enough for a trim, or the boot has
    /// settled.
    pub fn paced_by_events(mut self) -> Reclaimer {
        self.paced = true;
        self
    }

    /// How many looks on a clock the refault count taken in at `self.now` stands for: one,
    /// unless the daemon is paced by events, and then one for every [`CHECK_INTERVAL`] since
    /// the last count.
    fn looks_since_last_count(&self) -> u32 {
        if !self.paced {
            return 1;
        }
        let Some(last) = self.last_refaults_at else {
            return 1;
        };
        let looks = self.now.saturating_sub(last).as_nanos() / CHECK_INTERVAL.as_nanos();
        looks.clamp(1, u32::MAX as u128) as u32
    }

    /// One quiet look's fall of the working set: [`WORKING_SET_DECAY_LOOKS`] in a row step the
    /// floor down and end the trim's wait, and each lowers the target toward the floor.
    fn quiet_look(&mut self) {
        self.quiet_looks += 1;
        if self.quiet_looks >= WORKING_SET_DECAY_LOOKS {
            // A stretch with nothing read back: whatever raised the floor is over, and so is
            // the trim's wait.
            self.quiet_looks = 0;
            self.step_floor_down();
            self.backoff = Duration::ZERO;
            self.backoff_mark = None;
        }
        self.target_kb = self
            .target_kb
            .saturating_sub(self.policy.min_trim_kb)
            .max(self.floor_kb);
    }

    /// For a daemon paced by events: how many quiet looks from the last count bring the target
    /// low enough that `droppable_kb` of cache is worth a trim, or end the trim's wait after a
    /// trim that came back; `None` when no number of quiet looks would.
    fn quiet_looks_until_trim(&self, droppable_kb: u64) -> Option<u32> {
        let mut ahead = self.clone();
        let wait_holds = ahead.backoff > self.policy.trim_gap;
        // Every step of the floor takes WORKING_SET_DECAY_LOOKS; the floor halves its way down
        // at each, so a few dozen steps reach the least it keeps from any height.
        for looks in 1..=WORKING_SET_DECAY_LOOKS * 64 {
            let before = (ahead.target_kb, ahead.floor_kb, ahead.backoff);
            ahead.quiet_look();
            if let Some(tasks) = ahead.last_tasks {
                ahead.cap_to_tasks(tasks);
            }
            if droppable_kb >= ahead.target_kb + self.policy.min_trim_kb
                && (droppable_kb < self.target_kb + self.policy.min_trim_kb
                    || (wait_holds && ahead.backoff.is_zero()))
            {
                return Some(looks);
            }
            if ahead.quiet_looks == 0 && (ahead.target_kb, ahead.floor_kb, ahead.backoff) == before
            {
                // A whole step changed nothing: nothing will.
                return None;
            }
        }
        None
    }

    /// When the next look must come although nothing happens meanwhile, as the last decision
    /// ([`Reclaimer::decide_under`], [`Reclaimer::app_closed`]) left it: the moment a decision
    /// it held back only for time falls due, or one look after a full reclaim, which measures
    /// what it left. `None` when no decision waits for time: the next look then waits for an
    /// event, however long.
    ///
    /// What it waits for: the idle reclaim once the guest has been idle for
    /// [`ReclaimPolicy::idle_after`]; a repeat of it, or of the reclaim for the host's shortage,
    /// once memory has grown back and its wait is over; a reclaim of mostly cache once the
    /// tasks have settled and [`ReclaimPolicy::min_gap`] has passed; and a trim of cache above
    /// the working set once the tasks have settled, the wait after a trim that came back is
    /// over and the app that is launching has started. A trim held back by what a look saw
    /// (memory pressure, cache being read back) asks for the next look a [`CHECK_INTERVAL`]
    /// on, since only the next look can tell whether that has stopped; a trim held back by
    /// cache read back in the last [`ReclaimPolicy::readback_window`] asks for the look at
    /// which that read-back has left the window.
    pub fn next_due(&self) -> Option<Duration> {
        self.due
    }

    /// The moment the trim that [`Reclaimer::trim_skipped`] held back is no longer held: the
    /// refault count at some look is close enough to the count now that what was read back
    /// since is less than half of `would_take_kb`, and that look has left the
    /// [`ReclaimPolicy::readback_window`]. Without new refaults (which come with reads, and so
    /// with events) the read-back only falls as the window moves on.
    fn skip_ends_at(&self, now: Duration, would_take_kb: u64) -> Duration {
        let total = self.last_refaults_kb.unwrap_or(0);
        let window = self.policy.readback_window;
        self.refault_history
            .iter()
            .find(|(_, kb)| total.saturating_sub(*kb).saturating_mul(2) < would_take_kb)
            .map_or(now + window, |(at, _)| *at + window)
    }

    /// Takes in, on every look and before [`Reclaimer::refaults`], the tasks in use (as the
    /// decision is given them) and how many of them have their window shown on the host; the
    /// rest are minimized.
    ///
    /// A task that appears starts a launch of [`ReclaimPolicy::launch_settle`]: its reads then
    /// hold the trim back but do not raise the working set target, and a trim judged across it
    /// is not judged at all, since what came back is the new app's first reads. A daemon that
    /// starts with tasks already open sees no launch.
    ///
    /// A shown task may raise the target by [`ReclaimPolicy::task_cache_kb`], a minimized one by
    /// [`ReclaimPolicy::minimized_task_cache_kb`]; when a window is minimized, the target and its
    /// floor come down to that at once, and what trims read back had proven for the shown
    /// windows is forgotten.
    pub fn tasks_seen(&mut self, now: Duration, in_use: usize, shown: usize) {
        self.now = self.now.max(now);
        if self.seen_tasks.is_some_and(|last| in_use > last) {
            self.launch_until = Some(now.saturating_add(self.policy.launch_settle));
            self.trim_mark = None;
            self.window_mark = None;
            self.quiet_looks = 0;
        }
        let shown = shown.min(in_use);
        if self.shown_tasks.is_some_and(|last| shown < last) {
            self.proven_kb = 0;
            self.backoff = Duration::ZERO;
            self.backoff_mark = None;
            self.window_mark = None;
        }
        self.seen_tasks = Some(in_use);
        self.shown_tasks = Some(shown);
        self.launching = self.launch_until.is_some_and(|until| now < until);
        if let Some(tasks) = self.last_tasks {
            self.cap_to_tasks(tasks);
        }
    }

    /// Whether the refaults now are an app's launch ([`Reclaimer::tasks_seen`]).
    pub fn launching(&self) -> bool {
        self.launching
    }

    /// Takes in whether Android has finished booting (`sys.boot_completed`), on every look. A
    /// reclaimer is made as if the boot were long over, which is what a daemon started again
    /// later sees; one told `false` counts no refaults until the boot has finished and the
    /// reads after it have settled ([`BOOT_SETTLE_LOOKS`]).
    pub fn booted(&mut self, done: bool) {
        match (self.boot, done) {
            (_, false) => self.boot = Boot::Booting,
            (Boot::Booting, true) => self.boot = Boot::Settling(0),
            _ => {}
        }
    }

    /// Whether refaults now count toward the working set: Android has booted and settled.
    pub fn learns_working_set(&self) -> bool {
        self.boot == Boot::Settled
    }

    /// The apps the working set was learnt for changed: it starts again from `keep_cache_kb`.
    fn forget_working_set(&mut self) {
        self.target_kb = self.policy.keep_cache_kb;
        self.floor_kb = self.policy.keep_cache_kb;
        self.trim_mark = None;
        self.refaulting = false;
        self.quiet_looks = 0;
        self.proven_kb = 0;
        self.backoff = Duration::ZERO;
        self.backoff_mark = None;
        self.window_mark = None;
        self.refault_history.clear();
    }

    /// The evicted page cache read back in the [`ReclaimPolicy::readback_window`] up to `now`,
    /// or since the last trim or the end of the last launch if either was later, in KiB: the
    /// refault count now less the one at the last look at or before that time, or at the oldest
    /// look kept when none is that old. Since the last trim, because what came back before it
    /// has already raised the target, and what comes back of the last trim says best what the
    /// next would bring back; since the launch, because what an app reads as it starts it reads
    /// once ([`ReclaimPolicy::launch_settle`]).
    fn read_back_recently_kb(&self, now: Duration) -> u64 {
        let Some(total) = self.last_refaults_kb else {
            return 0;
        };
        let launch_end = self
            .launch_until
            .filter(|until| *until <= now)
            .unwrap_or(Duration::ZERO);
        let since = now
            .saturating_sub(self.policy.readback_window)
            .max(self.last_trim.unwrap_or(Duration::ZERO))
            .max(launch_end);
        let base = self
            .refault_history
            .iter()
            .rev()
            .find(|(at, _)| *at <= since)
            .or_else(|| self.refault_history.front())
            .map_or(total, |(_, kb)| *kb);
        total.saturating_sub(base)
    }

    /// The most the target may rise to now with `tasks` tasks in use (see
    /// [`Reclaimer::cap_to_tasks`]).
    fn cap_kb(&self, tasks: usize) -> u64 {
        let p = self.policy;
        if tasks == 0 {
            self.proven_kb
                .min(p.idle_keep_cache_max_kb)
                .max(self.keep_kb(tasks))
        } else {
            let shown = self.shown_tasks.map_or(tasks, |shown| shown.min(tasks));
            let minimized = tasks - shown;
            p.keep_cache_kb
                .saturating_add(p.task_cache_kb.saturating_mul(shown as u64))
                .saturating_add(p.minimized_task_cache_kb.saturating_mul(minimized as u64))
                .max(self.proven_kb)
                .min(p.keep_cache_max_kb)
                .max(p.keep_cache_kb)
        }
    }

    /// Whether the trim's wait after a trim that came back is over at `now`, or the cache has
    /// passed [`ReclaimPolicy::backoff_ceiling_kb`].
    fn backoff_over(&self, now: Duration, memory: &MemInfo) -> bool {
        memory.droppable_kb() >= self.policy.backoff_ceiling_kb
            || self
                .last_trim
                .is_none_or(|last| now.saturating_sub(last) >= self.backoff)
    }

    /// The trim before came back: the next waits longer.
    fn back_off(&mut self) {
        let p = self.policy;
        self.backoff = if self.backoff.is_zero() {
            p.refault_backoff_min
        } else {
            self.backoff.saturating_mul(2)
        }
        .min(p.refault_backoff_max);
    }

    /// The least page cache the trim leaves with `tasks` tasks in use:
    /// [`ReclaimPolicy::keep_cache_kb`] with any, [`ReclaimPolicy::idle_keep_cache_kb`] with
    /// none.
    fn keep_kb(&self, tasks: usize) -> u64 {
        if tasks == 0 {
            self.policy.idle_keep_cache_kb
        } else {
            self.policy.keep_cache_kb
        }
    }

    /// Holds the target and its floor to what `tasks` tasks in use may keep: `keep_cache_kb`,
    /// [`ReclaimPolicy::task_cache_kb`] for each shown and
    /// [`ReclaimPolicy::minimized_task_cache_kb`] for each minimized, or what trims read back
    /// proved they need if that is more; with none in use, `idle_keep_cache_kb`, or what trims
    /// read back proved the idle guest needs, up to [`ReclaimPolicy::idle_keep_cache_max_kb`].
    /// Neither goes below the floor for that many tasks, so the first task after an idle
    /// stretch has `keep_cache_kb` again.
    fn cap_to_tasks(&mut self, tasks: usize) {
        let keep = self.keep_kb(tasks);
        let cap = self.cap_kb(tasks);
        self.floor_kb = self.floor_kb.min(cap).max(keep);
        self.target_kb = self.target_kb.min(cap).max(keep);
    }

    /// Steps the floor down toward the least page cache the trim leaves for the tasks in use
    /// ([`Reclaimer::keep_kb`]): half the way, at least `min_trim_kb`. What trims had proven
    /// steps down with it.
    fn step_floor_down(&mut self) {
        let keep = self
            .last_tasks
            .map_or(self.policy.keep_cache_kb, |tasks| self.keep_kb(tasks));
        let step = (self.floor_kb.saturating_sub(keep) / 2).max(self.policy.min_trim_kb);
        self.floor_kb = self.floor_kb.saturating_sub(step).max(keep);
        self.proven_kb = self.proven_kb.min(self.floor_kb);
    }

    /// Notes a working set trim of `took_kb` that leaves the target: the looks after it judge
    /// it by what of it is read back. The trim before it, if no look found a quarter of it
    /// back, took cache no app used, so the floor steps down toward `keep_cache_kb`: half the
    /// way, at least `min_trim_kb`. A fixed 64 MiB a step took a floor learnt at 1 GiB more than
    /// ten trims to come back down while the apps that needed it were long gone. A trim while
    /// Android boots is not judged: what comes back then is the boot reading its files. Nor is
    /// one while an app launches, for the same reason.
    ///
    /// For the wait, every trim is judged, with tasks in use or none, during a launch and the
    /// boot's settling too (`backoff_mark`); the trim before it, if it never came back, ends the
    /// wait.
    fn mark_trim(&mut self, took_kb: u64) {
        self.quiet_looks = 0;
        if self.backoff_mark.take().is_some() {
            self.backoff = Duration::ZERO;
        }
        self.backoff_mark = self.last_refaults_kb.map(|refaults| (refaults, took_kb));
        self.window_mark = None;
        if self.trim_mark.take().is_some() {
            self.step_floor_down();
        }
        if self.boot != Boot::Settled || self.launching {
            return;
        }
        if let Some(refaults_kb) = self.last_refaults_kb {
            self.trim_mark = Some(TrimMark {
                refaults_kb,
                took_kb,
                left_kb: self.target_kb,
            });
            self.window_mark = Some(WindowMark {
                at: self.now,
                refaults_kb,
                took_kb,
                left_kb: self.target_kb,
                back_kb: 0,
            });
        }
    }

    /// Counts what the look that read back `grown` brought back of the trim in its minute
    /// ([`ReclaimPolicy::readback_window`]): a look that reads back
    /// [`ReclaimPolicy::refault_limit_kb`] or more counts whole, a quieter one not at all (a
    /// few MiB a look is the apps' background reading, which the target does not follow). Once
    /// half of the trim has come back, it took the working set: the floor, what the tasks in
    /// use are proven to need, and the target rise to what it left plus what came back. The
    /// quarter rule in [`Reclaimer::refaults`] judges the trim once, the moment a quarter is
    /// back; what keeps coming back after that, within the minute, raises the target further,
    /// so the next trim does not take it again. Returns whether it raised anything. `per_look`
    /// is what each look on a clock would have read back of `grown`, which the limit is for.
    fn count_read_back(&mut self, grown: u64, per_look: u64) -> bool {
        let p = self.policy;
        let Some(mut mark) = self.window_mark else {
            return false;
        };
        if self.now.saturating_sub(mark.at) > p.readback_window {
            self.window_mark = None;
            return false;
        }
        if per_look < p.refault_limit_kb || mark.took_kb == 0 {
            return false;
        }
        mark.back_kb = mark.back_kb.saturating_add(grown).min(mark.took_kb);
        self.window_mark = Some(mark);
        if mark.back_kb.saturating_mul(2) < mark.took_kb {
            return false;
        }
        let most = if self.last_tasks.unwrap_or(0) > 0 {
            p.keep_cache_max_kb
        } else {
            p.idle_keep_cache_max_kb.max(p.idle_keep_cache_kb)
        };
        let need = mark.left_kb.saturating_add(mark.back_kb).min(most);
        self.floor_kb = self.floor_kb.max(need);
        self.proven_kb = self.proven_kb.max(need);
        self.target_kb = self.target_kb.max(self.floor_kb);
        self.read_back_learnt = Some(ReadBackLearnt {
            took_kb: mark.took_kb,
            back_kb: mark.back_kb,
            need_kb: need,
        });
        true
    }

    /// Keeps the refault count of this look, and of the looks before it back to the last one a
    /// [`ReclaimPolicy::readback_window`] or more ago, for [`Reclaimer::read_back_recently_kb`].
    fn remember_refaults(&mut self, total_kb: u64) {
        let now = self.now;
        self.refault_history.push_back((now, total_kb));
        let since = now.saturating_sub(self.policy.readback_window);
        while self
            .refault_history
            .get(1)
            .is_some_and(|(at, _)| *at <= since)
        {
            self.refault_history.pop_front();
        }
        // Looks without a clock in between (a daemon's first, or tests') keep one entry a time.
        while self.refault_history.len() > 64 {
            self.refault_history.pop_front();
        }
    }

    /// Takes in the guest's file refault count ([`file_refaults_kb`]), for the decision that
    /// follows. Cache read back soon after a trim was cache an app still uses, so the working
    /// set target rises and the trim holds off; while little comes back, the target falls back
    /// toward its floor, so cache no app uses any more goes back to the host.
    ///
    /// A look at a time sees only a few seconds of refaults, and an app that reads its files
    /// back slowly never reached the limit of one look: on the owner's PC, with only the Play
    /// Store shown, a trim of about 100 MiB came back at 8 MiB a look, 60 % of it within
    /// 20 s, and the next trim took it again, every 10 to 30 s for as long as the window was
    /// shown (16 MiB read back every 10 s). So each trim is also judged by what of it came
    /// back since it ran: once a quarter of it has, it took part of the working set, and the
    /// floor rises to what it left plus what came back. The floor steps down again only after
    /// a trim none of the looks found a quarter of back, or after [`WORKING_SET_DECAY_LOOKS`]
    /// quiet looks in a row.
    ///
    /// While Android boots and settles ([`Reclaimer::booted`]) and while an app launches
    /// ([`Reclaimer::tasks_seen`]) nothing is counted, and the target never rises above what the
    /// tasks in use may keep ([`ReclaimPolicy::task_cache_kb`]).
    pub fn refaults(&mut self, total_kb: u64) {
        let grown = self
            .last_refaults_kb
            .map(|last| total_kb.saturating_sub(last));
        // Paced by events, this count may stand for many looks on a clock: what was read back
        // is spread over them, and each counts toward what the policy counts in looks.
        let looks = self.looks_since_last_count();
        self.last_refaults_at = Some(self.now);
        let per_look = grown.map(|grown| grown / u64::from(looks));
        self.last_refaults_kb = Some(total_kb);
        self.remember_refaults(total_kb);
        let p = self.policy;
        // Whether the last trim came back is judged on every look, launch and boot or not:
        // trimming it again soon only makes the apps read it again.
        if let Some((at_kb, took_kb)) = self.backoff_mark {
            let back = total_kb.saturating_sub(at_kb);
            if took_kb > 0 && back.saturating_mul(4) >= took_kb {
                self.backoff_mark = None;
                self.back_off();
            }
        }
        match self.boot {
            Boot::Booting => return,
            Boot::Settling(settled_looks) => {
                let looks = settled_looks.saturating_add(looks);
                let quiet = per_look.is_some_and(|g| g.saturating_mul(4) <= p.refault_limit_kb);
                if (looks >= BOOT_SETTLE_LOOKS && quiet) || looks >= BOOT_SETTLE_MAX_LOOKS {
                    // From here refaults are the apps' own; what the boot taught is dropped,
                    // and the settling covered any full reclaim's own wait. The trim's wait is
                    // kept: it says trims are being read back, which the boot ending does not
                    // change, and the next trim nobody reads back ends it.
                    self.boot = Boot::Settled;
                    let (backoff, backoff_mark) = (self.backoff, self.backoff_mark);
                    self.forget_working_set();
                    self.backoff = backoff;
                    self.backoff_mark = backoff_mark;
                    self.refault_settle = 0;
                } else {
                    self.boot = Boot::Settling(looks);
                }
                return;
            }
            Boot::Settled => {}
        }
        if self.refault_settle > 0 {
            self.refault_settle = self.refault_settle.saturating_sub(looks);
            return;
        }
        let (Some(grown), Some(per_look)) = (grown, per_look) else {
            return;
        };
        if self.launching {
            // An app starting reads its files once: hold the trim while it does, so it does
            // not read them twice, but keep nothing for it.
            self.refaulting = per_look >= p.refault_limit_kb;
            return;
        }
        let mut learnt = false;
        if let Some(mark) = self.trim_mark {
            let back = total_kb.saturating_sub(mark.refaults_kb);
            if mark.took_kb > 0 && back.saturating_mul(4) >= mark.took_kb {
                self.trim_mark = None;
                self.floor_kb = self
                    .floor_kb
                    .max(mark.left_kb.saturating_add(back))
                    .min(p.keep_cache_max_kb);
                // The tasks in use read back what it took: they need it, allowance or not. With
                // none in use the system's own background work read it back, and an idle guest
                // keeps at most `idle_keep_cache_max_kb` for that.
                let most = if self.last_tasks.unwrap_or(0) > 0 {
                    p.keep_cache_max_kb
                } else {
                    p.idle_keep_cache_max_kb.max(p.idle_keep_cache_kb)
                };
                self.proven_kb = self
                    .proven_kb
                    .max(mark.left_kb.saturating_add(back))
                    .min(most);
                self.target_kb = self.target_kb.max(self.floor_kb);
                learnt = true;
            }
        }
        learnt |= self.count_read_back(grown, per_look);
        let quiet = !learnt && per_look.saturating_mul(4) <= p.refault_limit_kb;
        if !quiet {
            self.quiet_looks = 0;
        }
        if per_look >= p.refault_limit_kb {
            self.refaulting = true;
            self.target_kb = (self.target_kb + p.min_trim_kb).min(p.keep_cache_max_kb);
        } else {
            self.refaulting = learnt;
            if quiet {
                for _ in 0..looks {
                    let before = (self.target_kb, self.floor_kb, self.backoff);
                    self.quiet_look();
                    if self.quiet_looks == 0
                        && (self.target_kb, self.floor_kb, self.backoff) == before
                    {
                        // A whole step of the floor changed nothing: no later look will.
                        break;
                    }
                }
            }
        }
        if let Some(tasks) = self.last_tasks {
            self.cap_to_tasks(tasks);
        }
    }

    /// The page cache the working set trim leaves now, in KiB.
    pub fn working_set_target_kb(&self) -> u64 {
        self.target_kb
    }

    /// The reclaimable memory the next idle reclaim counts growth from, in KiB: what the look
    /// after the last reclaim found, or, while no task is in use, the least any look has found
    /// since. The idle reclaim runs again once the guest holds
    /// [`ReclaimPolicy::idle_growth_kb`] more than this. `None` before the first reclaim.
    pub fn idle_floor_kb(&self) -> Option<u64> {
        self.idle_floor_kb
    }

    /// For the log: the floor the last [`Reason::Idle`] counted growth from, in KiB, when it
    /// repeated an idle stretch's reclaim because memory grew back; `None` for the first of a
    /// stretch.
    pub fn idle_grew_from_kb(&self) -> Option<u64> {
        self.idle_grew_from_kb
    }

    /// For the log: how long after the reclaim before it the last repeat of [`Reason::Idle`]
    /// first found memory grown back. `None` before the first repeat of an idle stretch.
    pub fn idle_regrown_after(&self) -> Option<Duration> {
        self.last_idle_regrown_after
    }

    /// How long the next repeat of the idle reclaim waits after the last reclaim: from
    /// [`ReclaimPolicy::idle_repeat`], doubling up to [`ReclaimPolicy::idle_repeat_max`] while
    /// memory keeps coming back before the wait ends.
    pub fn idle_repeat_wait(&self) -> Duration {
        self.idle_wait
    }

    /// How much the last [`Reason::Gradual`] asks for, in whole MiB.
    pub fn trim_mib(&self) -> u64 {
        self.trim_kb / 1024
    }

    /// The `swappiness` for the working set trim now ([`TRIM_SWAPPINESS_PROPERTY`]):
    /// [`SHOWN_TRIM_SWAPPINESS`] while a task in use has its window shown (every task in use
    /// counts as shown until the daemon says), [`HIDDEN_TRIM_SWAPPINESS`] otherwise.
    ///
    /// Taking cold anonymous memory as well as files was meant to spare the open app's own
    /// files. Here the trim itself spares them: what of a trim comes back raises the target and
    /// makes the next trim wait, so the files the shown app reads are not trimmed again. The
    /// heap of an app that no window shows still goes to zram, through the agent's compaction
    /// of hidden apps and through this trim once no window is shown.
    pub fn trim_swappiness(&self) -> u32 {
        let in_use = self.seen_tasks.or(self.last_tasks).unwrap_or(0);
        let shown = self.shown_tasks.map_or(in_use, |shown| shown.min(in_use));
        if shown > 0 {
            SHOWN_TRIM_SWAPPINESS
        } else {
            HIDDEN_TRIM_SWAPPINESS
        }
    }

    /// How long the next working set trim waits after the last one, because trims came back
    /// ([`ReclaimPolicy::refault_backoff_min`]). Zero while they do not.
    pub fn trim_backoff(&self) -> Duration {
        self.backoff
    }

    /// Why the last [`Reclaimer::decide_under`] let a due trim wait: the evicted page cache read
    /// back in the last [`ReclaimPolicy::readback_window`] was half or more of what the trim
    /// would take, and the target could still rise for the tasks in use. `None` when it trimmed,
    /// or when no trim was due, or when something else held it (pressure, the trim's wait, an
    /// app launching, a look's refaults).
    pub fn trim_skipped(&self) -> Option<TrimSkip> {
        self.skipped
    }

    /// The last time most of a trim came back within its minute and raised the target, once:
    /// the next call returns `None` until it happens again.
    pub fn take_read_back_learnt(&mut self) -> Option<ReadBackLearnt> {
        self.read_back_learnt.take()
    }

    /// The size of each of a full reclaim's four zram steps for `reason`, with `tasks` tasks
    /// open, in MiB: 0 when the reclaim is to take page cache only.
    ///
    /// Clean page cache goes before anonymous memory is compressed. A full reclaim drops the
    /// clean cache first; it moves anonymous memory to zram only when that is what is left:
    ///
    /// - With no task open (the idle reclaim, the last app closing), half of it, as
    ///   [`reclaim_step_mib`] says: no app is in use, and zram keeps it in a third of its size.
    /// - With tasks open, the anonymous memory is the open apps' and the system's, which they
    ///   read straight back from zram. An app closing or cache filling memory takes the cache
    ///   only. A host short of memory gets the cache first too, and the anonymous memory only
    ///   once the cache is down to the apps' working set. On the owner's PC, with three apps
    ///   open and the host short, each reclaim moved half the anonymous memory to zram and left
    ///   the cache: 552 MiB of the apps' memory sat swapped out beside 686 MiB of page cache.
    pub fn anonymous_step_mib(&self, reason: Reason, tasks: usize, memory: &MemInfo) -> u64 {
        let anonymous = match reason {
            Reason::Gradual => false,
            Reason::Idle => true,
            Reason::AppClosed | Reason::MostlyCache => tasks == 0,
            Reason::HostShort => {
                tasks == 0 || memory.droppable_kb() < self.target_kb + self.policy.min_trim_kb
            }
        };
        if anonymous {
            reclaim_step_mib(memory)
        } else {
            0
        }
    }

    /// What to do the moment an app's last window has closed and its processes have exited,
    /// with `tasks` tasks still open. It never waits. An app that opened a moment ago keeps
    /// its own working set: the trim then takes page cache only, above the floor, so the new
    /// app's memory stays resident. Otherwise everything the closed app left goes back in a
    /// full reclaim ([`Reason::AppClosed`]). `None` only when there is nothing to take.
    pub fn app_closed(&mut self, now: Duration, tasks: usize, memory: &MemInfo) -> Option<Reason> {
        self.now = self.now.max(now);
        self.skipped = None;
        // Nothing waits for time after a trim for the app that is opening: what it reads next
        // comes with events. A full reclaim is measured once more by the look after it.
        self.due = None;
        // The closed app's cache is not the working set any more, and the refaults it caused
        // say nothing about the apps left.
        self.forget_working_set();
        self.last_tasks = Some(tasks);
        self.cap_to_tasks(tasks);
        let opening = tasks > 0
            && self
                .tasks_changed
                .is_some_and(|at| now.saturating_sub(at) < self.policy.settle_after);
        if opening {
            let excess = memory.droppable_kb().saturating_sub(self.target_kb);
            self.trim_kb = excess.min(self.policy.max_trim_kb) / 1024 * 1024;
            if self.trim_kb == 0 {
                return None;
            }
            self.last_trim = Some(now);
            self.mark_trim(self.trim_kb);
            return Some(Reason::Gradual);
        }
        if tasks == 0 {
            self.idle_since.get_or_insert(now);
            self.idle_reclaimed = true;
        }
        self.last_reclaim = Some(now);
        self.regrown_since_reclaim = None;
        self.host_short_regrown = None;
        self.last_trim = Some(now);
        self.measure_floor = true;
        self.refault_settle = REFAULT_SETTLE_LOOKS;
        self.due = Some(now + CHECK_INTERVAL);
        Some(Reason::AppClosed)
    }

    /// Takes in whether the host is short of memory, for the decisions that follow. A host no
    /// longer short sets the wait between its reclaims back to [`ReclaimPolicy::host_short_gap`].
    pub fn host_short(&mut self, short: bool) {
        if !short {
            self.host_short_reclaimed = false;
            self.host_short_wait = self.policy.host_short_gap;
            self.last_host_short_regrown_after = None;
        }
        self.host_short = short;
    }

    /// How long the next repeat of the reclaim for the host's shortage waits after the last
    /// reclaim: from [`ReclaimPolicy::host_short_gap`], doubling up to
    /// [`ReclaimPolicy::idle_repeat_max`] while memory keeps coming back before the wait ends.
    pub fn host_short_wait(&self) -> Duration {
        self.host_short_wait
    }

    /// For the log: how long after the reclaim before it the last repeat of
    /// [`Reason::HostShort`] first found memory grown back. `None` before the first repeat of a
    /// shortage.
    pub fn host_short_regrown_after(&self) -> Option<Duration> {
        self.last_host_short_regrown_after
    }

    /// Whether to reclaim at `now` (any monotonic clock), with `tasks` app tasks open and
    /// memory as `memory` says. A `Some` counts as done: the next one waits for its turn.
    pub fn decide(&mut self, now: Duration, tasks: usize, memory: &MemInfo) -> Option<Reason> {
        self.decide_under(now, tasks, memory, false)
    }

    /// Like [`Reclaimer::decide`], told whether the guest is under memory pressure. Under
    /// pressure the working set trim waits, so it never competes with an app for memory.
    pub fn decide_under(
        &mut self,
        now: Duration,
        tasks: usize,
        memory: &MemInfo,
        pressure: bool,
    ) -> Option<Reason> {
        self.now = self.now.max(now);
        self.skipped = None;
        self.due = None;
        if tasks > 0 {
            self.idle_since = None;
            self.idle_reclaimed = false;
            // The next idle stretch starts its repeats from the shortest wait.
            self.idle_wait = self.policy.idle_repeat;
        } else if self.idle_since.is_none() {
            self.idle_since = Some(now);
        }
        match self.last_tasks {
            Some(last) if tasks > last => self.tasks_changed = Some(now),
            Some(last) if tasks < last => {
                // An app closed: the cache it used is not the working set any more, and the
                // refaults it caused say nothing about the apps left.
                self.forget_working_set();
            }
            _ => {}
        }
        self.last_tasks = Some(tasks);
        // With no task in use the target is the floor, raised only by trims read back: no app
        // is reading its files.
        self.cap_to_tasks(tasks);
        let settled = self
            .tasks_changed
            .is_none_or(|at| now.saturating_sub(at) >= self.policy.settle_after);
        if self.measure_floor {
            self.measure_floor = false;
            self.idle_floor_kb = Some(memory.reclaimable_kb());
        } else if tasks == 0 && self.idle_reclaimed {
            // The look right after a reclaim may catch the guest busy: after the last app
            // closes, the processes that start behind it read their files for a few seconds.
            // Measured there, the floor stood above anything the idle guest grew back to, and
            // the idle reclaim never ran again in that stretch. So the floor follows the least
            // the idle guest is found at, and growth counts from there.
            self.idle_floor_kb =
                Some(self.idle_floor_kb.map_or(memory.reclaimable_kb(), |floor| {
                    floor.min(memory.reclaimable_kb())
                }));
        }
        let worth_it = memory.droppable_kb() >= self.policy.min_droppable_kb;
        let idle_worth_it = memory.reclaimable_kb() >= self.policy.min_droppable_kb;
        let gap_passed = self
            .last_reclaim
            .is_none_or(|last| now.saturating_sub(last) >= self.policy.min_gap);
        let idle_due = !self.idle_reclaimed
            && self
                .idle_since
                .is_some_and(|since| now.saturating_sub(since) >= self.policy.idle_after);
        // Background work during a long idle stretch, and a boot still under way at the first
        // reclaim, bring memory back that nothing would otherwise return. But memory found grown
        // back within seconds of a reclaim is the processes still running reading their pages
        // straight back: reclaiming it again returns nothing that lasts. So a repeat waits
        // `idle_wait` after the last reclaim, longer each time memory was back before that.
        let since_reclaim = self.last_reclaim.map(|last| now.saturating_sub(last));
        let grown_back = tasks == 0
            && self.idle_reclaimed
            && self.idle_since.is_some()
            && self
                .idle_floor_kb
                .is_some_and(|floor| memory.reclaimable_kb() >= floor + self.policy.idle_growth_kb);
        if grown_back && self.regrown_since_reclaim.is_none() {
            self.regrown_since_reclaim = since_reclaim;
        }
        let idle_grew = grown_back && since_reclaim.is_some_and(|since| since >= self.idle_wait);
        let mostly_cache = memory.droppable_kb().saturating_mul(100)
            >= memory.used_kb().saturating_mul(self.policy.cache_percent);
        // Going idle is the moment the guest stops needing its cache, so the gap does not hold
        // the idle reclaim back.
        // While the host stays short, the reclaim runs again only once memory has come back
        // since the last one. Dropping the caches again when nothing grew only drops the open
        // apps' working set, which they read straight back: on the owner's PC a drop every
        // minute found 580 to 870 MiB droppable each time, refilled within seconds.
        let regrown = self
            .idle_floor_kb
            .is_some_and(|floor| memory.reclaimable_kb() >= floor + self.policy.idle_growth_kb);
        if regrown && self.host_short_regrown.is_none() {
            self.host_short_regrown = since_reclaim;
        }
        // Growing back is not enough either: what the running processes read again within
        // seconds of a drop (their own code and the framework's files, their pages in zram) is
        // their working set, and dropping it again returns nothing that lasts. So, as with the
        // idle reclaim's repeats, a repeat waits `host_short_wait` after the last reclaim,
        // longer each time memory was back before that.
        let host_short_grew = !self.host_short_reclaimed || regrown;
        let host_short_wait = if self.host_short_reclaimed {
            self.host_short_wait
        } else {
            self.policy.host_short_gap
        };
        let host_short_due = self.host_short
            && idle_worth_it
            && host_short_grew
            && since_reclaim.is_none_or(|since| since >= host_short_wait);
        let trim_due = settled
            && (tasks > 0 || self.idle_reclaimed)
            && !pressure
            && self
                .last_trim
                .is_none_or(|last| now.saturating_sub(last) >= self.policy.trim_gap)
            // With no task in use too: what the system reads back straight after a trim is
            // read from the disk again, and the trim gives the host nothing that lasts.
            && self.backoff_over(now, memory)
            // An app launching reads its files now: trimming them makes it read them again.
            // The first trim after the launch takes what it read once.
            && (!self.launching || memory.droppable_kb() >= self.policy.backoff_ceiling_kb)
            && memory.droppable_kb() >= self.target_kb + self.policy.min_trim_kb;
        // Refaults hold the trim back for an app's sake, for a few looks at most; with none in
        // use there is no app's working set to protect, and only the trim's wait holds it.
        let held = trim_due
            && self.refaulting
            && tasks > 0
            && self.held_looks < self.policy.refault_hold_looks;
        if held {
            self.held_looks += 1;
        } else if !(trim_due && self.refaulting && tasks > 0) {
            self.held_looks = 0;
        }
        // A trim whose cache is mostly what the apps read back in the last minute would only
        // make them read it again: it waits while the target may still rise for the tasks in
        // use. At the cap the apps' files are cheaper to read again than to keep, and past the
        // ceiling the cache goes whatever comes back.
        let skip = if trim_due
            && !held
            && tasks > 0
            && self.boot == Boot::Settled
            && memory.droppable_kb() < self.policy.backoff_ceiling_kb
            && self.target_kb < self.cap_kb(tasks)
        {
            let would_take_kb = memory.droppable_kb().saturating_sub(self.target_kb);
            let read_back_kb = self.read_back_recently_kb(now);
            (read_back_kb.saturating_mul(2) >= would_take_kb).then_some(TrimSkip {
                read_back_kb,
                would_take_kb,
                target_kb: self.target_kb,
            })
        } else {
            None
        };
        self.skipped = skip;
        let reason = if (idle_due || idle_grew) && idle_worth_it {
            self.idle_reclaimed = true;
            self.idle_grew_from_kb = if idle_due { None } else { self.idle_floor_kb };
            if idle_due {
                self.last_idle_regrown_after = None;
            } else {
                // A repeat: if memory was back before the wait ended, what the last reclaim
                // returned did not outlast the wait, and the next waits twice as long.
                let regrown = self.regrown_since_reclaim;
                self.last_idle_regrown_after = regrown;
                self.idle_wait = if regrown.is_some_and(|after| after < self.idle_wait) {
                    self.idle_wait
                        .saturating_mul(2)
                        .min(self.policy.idle_repeat_max)
                        .max(self.policy.idle_repeat)
                } else {
                    self.policy.idle_repeat
                };
            }
            Some(Reason::Idle)
        } else if host_short_due {
            if self.host_short_reclaimed {
                // A repeat: if memory was back before the wait ended, what the last reclaim
                // returned did not outlast the wait, and the next waits twice as long.
                let regrown = self.host_short_regrown;
                self.last_host_short_regrown_after = regrown;
                self.host_short_wait = if regrown.is_some_and(|after| after < self.host_short_wait)
                {
                    self.host_short_wait
                        .saturating_mul(2)
                        .min(self.policy.idle_repeat_max)
                        .max(self.policy.host_short_gap)
                } else {
                    self.policy.host_short_gap
                };
            } else {
                self.host_short_wait = self.policy.host_short_gap;
                self.last_host_short_regrown_after = None;
            }
            self.host_short_reclaimed = true;
            Some(Reason::HostShort)
        } else if settled && gap_passed && worth_it && mostly_cache {
            Some(Reason::MostlyCache)
        } else if trim_due && !held && skip.is_none() {
            self.held_looks = 0;
            // Whether or not tasks are open or the host is short: cache beyond the working
            // set is the host's. Idle stretches get their full reclaim above; between those,
            // and with apps open, the trim keeps the cache at the target.
            self.last_trim = Some(now);
            let excess = memory.droppable_kb() - self.target_kb;
            // Whole MiB, as init's script writes it.
            self.trim_kb = excess.min(self.policy.max_trim_kb) / 1024 * 1024;
            self.mark_trim(self.trim_kb);
            // What the trim takes and what comes back of it are read with the events that
            // read it back; nothing waits for time.
            return Some(Reason::Gradual);
        } else {
            None
        };
        if reason.is_none() {
            // Nothing ran: say when a decision held back only by time falls due, so the daemon
            // looks then even if nothing happens meanwhile, and not at all otherwise.
            let p = self.policy;
            let mut due: Option<Duration> = None;
            // A decision due now that did not run is held by something a look sees: the next
            // look comes a CHECK_INTERVAL on, never sooner.
            let mut due_at = |when: Duration| {
                let when = when.max(now + CHECK_INTERVAL);
                due = Some(due.map_or(when, |d| d.min(when)));
            };
            if !self.idle_reclaimed && idle_worth_it {
                if let Some(since) = self.idle_since {
                    due_at(since + p.idle_after);
                }
            }
            if let Some(last) = self.last_reclaim {
                if grown_back && idle_worth_it && !idle_grew {
                    due_at(last + self.idle_wait);
                }
                if self.host_short && idle_worth_it && host_short_grew {
                    due_at(last + host_short_wait);
                }
            }
            let settle_end = self.tasks_changed.map(|changed| changed + p.settle_after);
            if worth_it && mostly_cache {
                let gap_end = self.last_reclaim.map(|last| last + p.min_gap);
                due_at(settle_end.into_iter().chain(gap_end).max().unwrap_or(now));
            }
            let trim_wanted = (tasks > 0 || self.idle_reclaimed)
                && memory.droppable_kb() >= self.target_kb + p.min_trim_kb;
            if trim_wanted {
                let below_ceiling = memory.droppable_kb() < p.backoff_ceiling_kb;
                // What holds the trim only until a moment: the tasks settling, the wait after a
                // trim that came back, the launch of an app.
                let timed = [
                    settle_end.filter(|end| *end > now),
                    self.last_trim
                        .map(|last| last + p.trim_gap.max(self.backoff))
                        .filter(|end| *end > now && below_ceiling),
                    self.launch_until
                        .filter(|end| *end > now && self.launching && below_ceiling),
                ]
                .into_iter()
                .flatten()
                .max();
                match (timed, skip) {
                    (Some(end), _) => due_at(end),
                    (None, Some(skip)) => due_at(self.skip_ends_at(now, skip.would_take_kb)),
                    // Pressure or a look's refaults: only the next look can tell.
                    (None, None) => due_at(now),
                }
            }
            if self.paced && (tasks > 0 || self.idle_reclaimed) {
                // What falls with quiet looks: the target, step by step, and the boot's
                // settling, which starts the target again from the least it keeps. A look at
                // the moment either lets the cache be trimmed counts every quiet look since.
                let counted = self.last_refaults_at.unwrap_or(now);
                if let Some(looks) = self.quiet_looks_until_trim(memory.droppable_kb()) {
                    due_at(counted + CHECK_INTERVAL * looks);
                }
                if let Boot::Settling(looks) = self.boot {
                    if memory.droppable_kb() >= p.keep_cache_kb + p.min_trim_kb {
                        due_at(counted + CHECK_INTERVAL * BOOT_SETTLE_LOOKS.saturating_sub(looks));
                    }
                }
            }
            self.due = due;
        }
        if reason.is_some() {
            // One look after a full reclaim measures what it left (the floor the next idle
            // reclaim counts growth from).
            self.due = Some(now + CHECK_INTERVAL);
            self.last_reclaim = Some(now);
            self.regrown_since_reclaim = None;
            self.host_short_regrown = None;
            // A full reclaim also counts as the latest trim: no second one right behind it.
            self.last_trim = Some(now);
            self.measure_floor = true;
            // It dropped every cache, so what is read back now says nothing about the trim
            // before it, nor about the working set until the apps have read theirs back.
            self.trim_mark = None;
            self.backoff_mark = None;
            self.window_mark = None;
            self.refault_history.clear();
            self.skipped = None;
            self.refault_settle = REFAULT_SETTLE_LOOKS;
        }
        reason
    }
}

/// The kernel files the reclaimer reads on every check, and which of them could not be read
/// last time. A file that cannot be read (SELinux refuses it, or the kernel lacks it) is
/// reported once, loudly, with what the reclaimer loses without it, and again only after it
/// has been read in between. Reporting it on every check would bury the log; never reporting
/// it would leave idle memory in the guest with no word of why.
#[derive(Debug, Default)]
pub struct ReadFailures {
    failing: std::collections::BTreeSet<String>,
}

impl ReadFailures {
    /// The line to log for this read of `path`, if any: `Some` the first time it fails (at the
    /// start, or after it was read), `None` while it keeps failing and when it succeeds.
    /// `loses` says what the reclaimer cannot do without the file.
    pub fn note<T>(
        &mut self,
        path: &str,
        result: &std::io::Result<T>,
        loses: &str,
    ) -> Option<String> {
        match result {
            Ok(_) => {
                self.failing.remove(path);
                None
            }
            Err(error) => {
                if !self.failing.insert(path.to_string()) {
                    return None;
                }
                let cause = if error.kind() == std::io::ErrorKind::PermissionDenied {
                    "the SELinux policy does not let dsa-channeld read it (look for an avc \
                     denial in the kernel log)"
                        .to_string()
                } else {
                    error.to_string()
                };
                Some(format!(
                    "WARNING: cannot read {path}: {cause}. Until it can, {loses}. This is \
                     reported once."
                ))
            }
        }
    }
}

/// The trigger the reclaim arms on `/proc/pressure/io`: wake it when tasks have waited on the
/// disk at all (1 microsecond, the least the kernel takes), at most once in 10 seconds.
///
/// The page cache grows only by what is read from or written to a disk, and a read the cache
/// does not hold makes the reader wait for the disk, which the kernel counts as an I/O stall.
/// So whenever the cache a trim would take grows, and whenever evicted cache is read back (the
/// refaults the working set follows), this fires, the system's own processes included (a
/// compile, the package manager), which the app process events do not cover. While nothing
/// reads, nothing waits on a disk and it never fires. The first wait after a quiet spell fires
/// at once; after that the kernel signals the trigger at most once a window, so a guest that
/// reads all the time wakes the reclaim once every 10 seconds. That is the longest window the
/// kernel takes (`WINDOW_MAX_US` in `kernel/sched/psi.c`), and a multiple of the 2 seconds it
/// asks of a process without `CAP_SYS_RESOURCE` (Linux 6.5 and later; the guest's kernel is
/// 6.18). A shorter one buys nothing the reclaim needs: the counts it keeps in looks follow the
/// time between looks ([`Reclaimer::paced_by_events`]), and a decision that waits on time asks
/// for its own look ([`Reclaimer::next_due`]).
pub const IO_TRIGGER: &str = "some 1 10000000";

/// Where the kernel's I/O stall information is.
pub const PSI_IO: &str = "/proc/pressure/io";

/// The reclaim's wakes on Linux and Android: an eventfd the router writes at each change of the
/// tasks and each memory event ([`crate::router::Router::on_memory_change`]), and the I/O stall
/// trigger ([`IO_TRIGGER`]).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::{IO_TRIGGER, PSI_IO};
    use crate::router::Router;

    /// Opens `path` and arms `trigger` on it, as lmkd arms its triggers.
    pub fn arm_trigger(path: &str, trigger: &str) -> std::io::Result<OwnedFd> {
        let c_path = std::ffi::CString::new(path).expect("no NUL in the path");
        // SAFETY: open takes a valid C string and flags and returns a descriptor or -1.
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the descriptor was just opened and is owned here alone.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let text = format!("{trigger}\0");
        // SAFETY: the buffer is valid for its length; the kernel copies it.
        let written = unsafe { libc::write(fd.as_raw_fd(), text.as_ptr().cast(), text.len()) };
        if written < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(fd)
    }

    /// The descriptors the reclaim sleeps on between looks.
    pub struct MemoryWakes {
        changes: Arc<OwnedFd>,
        io: Option<OwnedFd>,
        notes: Vec<String>,
    }

    impl MemoryWakes {
        /// Makes the eventfd, has `router` write it at each change from now on, and arms the
        /// I/O stall trigger. Without the eventfd nothing can wake the reclaim, so that alone is
        /// an error; without the trigger the reclaim still wakes for the router's events, and
        /// [`MemoryWakes::take_notes`] says what it misses.
        pub fn open(router: &Router) -> std::io::Result<MemoryWakes> {
            // SAFETY: eventfd takes an initial count and flags and returns a descriptor or -1.
            let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: the descriptor was just made and is owned here alone.
            let changes = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
            let rung = Arc::clone(&changes);
            router.on_memory_change(move || {
                let one: u64 = 1;
                // SAFETY: writes 8 bytes from a valid u64 to an eventfd this closure keeps open.
                // A full counter (it cannot be) would only mean a wake is already pending.
                unsafe {
                    libc::write(
                        rung.as_raw_fd(),
                        (&one as *const u64).cast(),
                        std::mem::size_of::<u64>(),
                    )
                };
            });
            let mut notes = Vec::new();
            let io = match arm_trigger(PSI_IO, IO_TRIGGER) {
                Ok(fd) => {
                    notes.push(format!(
                        "the reclaim looks only when something happens: the router's events, \
                         the apps' processes, and the kernel's word that a task waited on a disk \
                         ({IO_TRIGGER} on {PSI_IO})"
                    ));
                    Some(fd)
                }
                Err(error) => {
                    notes.push(format!(
                        "WARNING: cannot arm a stall trigger on {PSI_IO} ({error}): the reclaim \
                         still looks when tasks change and apps' processes run, but cache the \
                         system's own processes read waits for the next of those"
                    ));
                    None
                }
            };
            Ok(MemoryWakes { changes, io, notes })
        }

        /// What to log about the wakes, once.
        pub fn take_notes(&mut self) -> Vec<String> {
            std::mem::take(&mut self.notes)
        }

        /// Sleeps until an event or `timeout` (`None`: no limit). True for an event, false when
        /// the time ran out.
        pub fn wait(&mut self, timeout: Option<Duration>) -> bool {
            let deadline = timeout.map(|t| Instant::now() + t);
            loop {
                let mut fds = [
                    libc::pollfd {
                        fd: self.changes.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: self.io.as_ref().map_or(-1, |io| io.as_raw_fd()),
                        events: libc::POLLPRI,
                        revents: 0,
                    },
                ];
                // Rounded up, so the wait never ends before the time it was given.
                let millis = deadline.map_or(-1, |at| {
                    at.saturating_duration_since(Instant::now())
                        .as_micros()
                        .div_ceil(1000)
                        .min(i32::MAX as u128) as i32
                });
                // SAFETY: the array lives through the call and its length is passed with it. A
                // negative descriptor is skipped by the kernel.
                let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
                if n < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    // A poll that fails (out of kernel memory) cannot wait for anything: sleep
                    // the reclaim's pace and count it as an event, so the reclaim neither spins
                    // nor stops.
                    self.notes.push(format!(
                        "the reclaim's wait failed ({error}); it looks again shortly"
                    ));
                    std::thread::sleep(super::CHECK_INTERVAL);
                    return true;
                }
                if n == 0 {
                    return false;
                }
                if fds[0].revents & libc::POLLIN != 0 {
                    let mut count: u64 = 0;
                    // SAFETY: reads 8 bytes into a valid u64; the eventfd is non-blocking.
                    unsafe {
                        libc::read(
                            self.changes.as_raw_fd(),
                            (&mut count as *mut u64).cast(),
                            std::mem::size_of::<u64>(),
                        )
                    };
                }
                if fds[1].revents & libc::POLLERR != 0 {
                    // The kernel took the trigger away: the router's events still come.
                    self.io = None;
                    self.notes.push(format!(
                        "WARNING: the kernel took the stall trigger on {PSI_IO} away: cache the \
                         system's own processes read waits for the next task or app event"
                    ));
                }
                return true;
            }
        }
    }
}
