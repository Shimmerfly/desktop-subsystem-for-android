//! When what stays cold in zram goes on to zram's backing device, and how much.
//!
//! zram keeps idle processes' memory compressed, at about a quarter of its size, but that
//! quarter is still the host's memory: with no app open on the owner's PC (1.0.1-dev.42) it was
//! 69 to 72 MiB holding 288 to 307 MiB of Play services', system_server's, the agent's and the
//! media provider's pages. zram can write such pages to a backing device (writeback), after
//! which they cost the host disk space instead of memory, and a page read back is read from the
//! disk once and leaves it.
//!
//! The backing device is a disk of the guest's own that the host attaches, behind a dm-crypt
//! mapping with a key made for each boot ([`crate::zram_backing`]). zram writes and reads it
//! with block requests of its own, which never pass through the page cache, so what it writes
//! leaves the VM's memory entirely. (Its backing file on `/data` was cached a second time, as
//! the file's pages, and saved about half of what it wrote.)
//!
//! So the writeback takes what is idle, soon, and keeps the idle store small:
//!
//! - only while no app is in use, and only after none has been for [`WritebackPolicy::idle_after`]
//!   (four minutes): a task that is starting or shown stops it;
//! - only pages no one has read or written for the run's age, which zram tells by the time it
//!   keeps for each page. The age starts at [`WritebackPolicy::age`] (four minutes) and doubles,
//!   up to [`WritebackPolicy::max_age`], each time what was written comes back from the disk
//!   faster than half of it ([`WritebackPolicy::read_back_floor_kb`] at least): a page read from
//!   the disk costs some 100 µs where one read from zram costs 5, and an app that starts reads
//!   such pages one at a time. It halves again once a run sees nothing come back;
//! - every [`WritebackPolicy::drain_gap`] (half a minute) while zram's store is above
//!   [`WritebackPolicy::target_store_kb`], then at most every [`WritebackPolicy::gap`] (ten
//!   minutes) for what has newly gone cold. A run that finds less than a MiB to write doubles
//!   the wait before the next, up to the gap, so a store that cannot get smaller (the pages kept
//!   in zram, below) is not scanned every half minute. After such a run, the next waits until
//!   something may have gone cold since: a page zram stored or handed back
//!   ([`Writeback::note_io`]) is old enough the run's age after it, and a zram nothing touched
//!   holds nothing a run has not already passed over;
//! - at most [`WritebackPolicy::run_pages`] a run, at most [`WritebackPolicy::boot_pages`] a
//!   boot, counted by zram itself (its backing device's writes, `bd_stat`), so a daemon started
//!   again keeps the count, and at most [`WritebackPolicy::daily_pages`] a day across boots,
//!   counted in a persistent property ([`Day`]), a bound on the disk's wear however often
//!   Android starts. zram itself stops at the budget the run is given (`writeback_limit`), so a
//!   run never writes more than it was allowed, whatever the daemon believes it wrote.
//!
//! Google Play services, which receive push notifications, keep their swapped pages in zram
//! whatever their age: the helper that runs the writeback marks them used first
//! ([`crate::zram_backing::is_kept`]).
//!
//! This module is the decision and the parsing of zram's statistics, so it runs and is tested on
//! any platform; the daemon applies it on Android by setting [`WRITEBACK_PROPERTY`], which has
//! init start the helper (`dsa-channeld --zram-writeback`).

use std::time::Duration;

/// The property that starts a run: set to `1`, init starts the writeback helper, which gives
/// zram the run's budget ([`WRITEBACK_PAGES_PROPERTY`]), marks the pages unused for the run's
/// age ([`WRITEBACK_RUN_AGE_PROPERTY`]) idle, keeps Google Play services' pages out, writes
/// the incompressible ones and then the rest, takes the budget away and sets this back to `0`.
pub const WRITEBACK_PROPERTY: &str = "vendor.dsa.memory.writeback";

/// How many 4 KiB pages the next run may write. The daemon sets it before
/// [`WRITEBACK_PROPERTY`].
pub const WRITEBACK_PAGES_PROPERTY: &str = "vendor.dsa.memory.writeback_pages";

/// How long a page must have gone unused to be written by the next run, in seconds. The daemon
/// sets it before [`WRITEBACK_PROPERTY`].
pub const WRITEBACK_RUN_AGE_PROPERTY: &str = "vendor.dsa.memory.writeback_run_age";

/// How long no app must be in use before a writeback, in seconds. init sets it at boot, from the
/// boot's `androidboot.dsa.zram_writeback_after` or its default.
pub const WRITEBACK_AFTER_PROPERTY: &str = "vendor.dsa.memory.writeback_after";

/// The shortest time a page must have gone unused before it is written, in seconds. init sets it
/// at boot, from the boot's `androidboot.dsa.zram_writeback_age` or its default.
pub const WRITEBACK_AGE_PROPERTY: &str = "vendor.dsa.memory.writeback_age";

/// What the writeback wrote on which day ([`Day`]), kept across restarts of Android.
pub const WRITEBACK_DAY_PROPERTY: &str = "persist.vendor.dsa.memory.writeback_day";

/// zram's folder in sysfs.
pub const ZRAM: &str = "/sys/devices/virtual/block/zram0";

/// How long the daemon waits for the helper to finish a run before it stops waiting.
pub const RUN_WAIT_LIMIT: Duration = Duration::from_secs(120);

/// The unit zram counts its writeback budget and its backing device's statistics in.
pub const PAGE_KB: u64 = 4;

const MIB_PAGES: u64 = 1024 / PAGE_KB;

/// The decision's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WritebackPolicy {
    /// How long no app must have been in use before a run. Four minutes by default: the app
    /// closed has been reclaimed (its processes ended, its pages swapped), and a user who comes
    /// back within that finds everything where it was.
    pub idle_after: Duration,
    /// The shortest time a page must have gone unused to be written. Four minutes by default:
    /// what an app's close swapped out is old enough by the first run, and what any process
    /// touches more often than that stays in zram.
    pub age: Duration,
    /// The longest the age grows to when written pages come back. Half an hour.
    pub max_age: Duration,
    /// The least time between two runs while zram's store is above its target. Half a minute.
    pub drain_gap: Duration,
    /// The least time between two runs once the store is at its target. Ten minutes.
    pub gap: Duration,
    /// The idle store the writeback works down to, in KiB: 16 MiB, so the store an idle guest
    /// keeps stays under 20 MiB with the pages kept in zram among it.
    pub target_store_kb: u64,
    /// The most one run writes, in 4 KiB pages: 64 MiB. zram writes one page at a time and waits
    /// for each (about 100 µs to a virtual disk), so a run takes the helper about two seconds.
    pub run_pages: u64,
    /// The most written in one boot, in 4 KiB pages: 2 GiB.
    pub boot_pages: u64,
    /// The most written in a day across boots, in 4 KiB pages: 4 GiB, some 1.4 TiB a year at
    /// the very most, a small share of what a consumer SSD is rated to write (600 TB for 1 TB).
    pub daily_pages: u64,
    /// The least zram must keep in memory for a run to be worth it, in KiB: below it, the
    /// scan of zram's pages and the disk's wake-up cost more than they save.
    pub min_store_kb: u64,
    /// Pages read back from the disk below this never raise the age, in KiB: 4 MiB.
    pub read_back_floor_kb: u64,
}

impl Default for WritebackPolicy {
    fn default() -> Self {
        WritebackPolicy {
            idle_after: Duration::from_secs(4 * 60),
            age: Duration::from_secs(4 * 60),
            max_age: Duration::from_secs(30 * 60),
            drain_gap: Duration::from_secs(30),
            gap: Duration::from_secs(10 * 60),
            target_store_kb: 16 * 1024,
            run_pages: 64 * MIB_PAGES,
            boot_pages: 2048 * MIB_PAGES,
            daily_pages: 4096 * MIB_PAGES,
            min_store_kb: 8 * 1024,
            read_back_floor_kb: 4 * 1024,
        }
    }
}

impl WritebackPolicy {
    /// The default policy with the times init set at boot ([`WRITEBACK_AFTER_PROPERTY`] and
    /// [`WRITEBACK_AGE_PROPERTY`], in seconds). A value that is empty or not a number keeps the
    /// default.
    pub fn with_times(after: &str, age: &str) -> WritebackPolicy {
        let mut policy = WritebackPolicy::default();
        if let Ok(secs) = after.trim().parse::<u64>() {
            policy.idle_after = Duration::from_secs(secs);
        }
        if let Ok(secs) = age.trim().parse::<u64>() {
            policy.age = Duration::from_secs(secs);
            policy.max_age = policy.max_age.max(policy.age);
        }
        policy
    }
}

/// What the writeback wrote on one day, in 4 KiB pages. The day is the number of whole days
/// since 1970 by the guest's clock, which follows the host's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Day {
    pub day: u64,
    pub pages: u64,
}

impl Day {
    /// Reads `<day> <pages>`, as [`Day::to_property`] writes it. `None` when it is anything else.
    pub fn parse(text: &str) -> Option<Day> {
        let mut fields = text.split_whitespace();
        let day = fields.next()?.parse().ok()?;
        let pages = fields.next()?.parse().ok()?;
        fields.next().is_none().then_some(Day { day, pages })
    }

    /// The value of [`WRITEBACK_DAY_PROPERTY`].
    pub fn to_property(self) -> String {
        format!("{} {}", self.day, self.pages)
    }
}

/// The day `unix_secs` (seconds since 1970) falls on.
pub fn day_of(unix_secs: u64) -> u64 {
    unix_secs / 86_400
}

/// The fields of zram's `mm_stat` the writeback reports, in KiB.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ZramStat {
    /// What zram holds, before compression.
    pub orig_kb: u64,
    /// What zram's pages take in memory (`mem_used_total`).
    pub mem_used_kb: u64,
    /// How many of its pages are stored uncompressed (`huge_pages`).
    pub huge_pages: u64,
}

impl ZramStat {
    /// Reads `mm_stat`: `orig_data_size compr_data_size mem_used_total mem_limit mem_used_max
    /// same_pages pages_compacted huge_pages ...`, sizes in bytes. `None` when it has fewer
    /// than three numbers.
    pub fn parse(text: &str) -> Option<ZramStat> {
        let fields: Vec<u64> = text
            .split_whitespace()
            .map_while(|f| f.parse().ok())
            .collect();
        if fields.len() < 3 {
            return None;
        }
        Some(ZramStat {
            orig_kb: fields[0] / 1024,
            mem_used_kb: fields[2] / 1024,
            huge_pages: fields.get(7).copied().unwrap_or(0),
        })
    }
}

/// zram's `bd_stat`, in KiB: what is on the backing device now, and what was read from it and
/// written to it since boot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackingStat {
    pub stored_kb: u64,
    pub read_kb: u64,
    pub written_kb: u64,
}

impl BackingStat {
    /// Reads `bd_stat`: `bd_count bd_reads bd_writes`, in 4 KiB units. `None` when it is not
    /// three numbers.
    pub fn parse(text: &str) -> Option<BackingStat> {
        let fields: Vec<u64> = text
            .split_whitespace()
            .map(|f| f.parse().ok())
            .collect::<Option<_>>()?;
        match fields[..] {
            [stored, read, written] => Some(BackingStat {
                stored_kb: stored * PAGE_KB,
                read_kb: read * PAGE_KB,
                written_kb: written * PAGE_KB,
            }),
            _ => None,
        }
    }
}

/// Whether zram's `backing_dev` names a device: zram says `none` when it has none.
pub fn has_backing_device(backing_dev: &str) -> bool {
    let name = backing_dev.trim();
    !name.is_empty() && name != "none"
}

/// What the boot's log says of zram's backing device, from `backing_dev`: which device, and
/// whether what zram writes there is kept a second time in the guest's page cache.
pub fn describe_backing(backing_dev: &str) -> String {
    let name = backing_dev.trim();
    if !has_backing_device(name) {
        return "zram has no backing device, so what stays cold in it stays in memory".to_string();
    }
    let device = name.rsplit('/').next().unwrap_or(name);
    if device.starts_with("loop") {
        format!(
            "zram's backing device is {name}, a loop device over a file: a file on an encrypted \
             file system without inline encryption is read and written through the page cache, \
             so what zram writes there is cached a second time"
        )
    } else {
        let kind = if device.starts_with("dm-") {
            "a dm-crypt mapping over a disk of its own"
        } else {
            "a disk of its own"
        };
        format!(
            "zram's backing device is {name}, {kind}: zram reads and writes it with block \
             requests of its own, which bypass the page cache as direct I/O does, so nothing it \
             writes back stays in the guest's memory"
        )
    }
}

/// One run, as the daemon logs it: the line the memory checks read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub before: ZramStat,
    pub after: ZramStat,
    pub backing_before: BackingStat,
    pub backing_after: BackingStat,
    pub took: Duration,
    /// What was read back from the backing device between the last run and this one, in KiB.
    pub read_back_kb: u64,
    /// The age the run was given.
    pub age: Duration,
    /// What is left of the boot's budget after the run, and the budget, in 4 KiB pages.
    pub boot_left_pages: u64,
    pub boot_pages: u64,
    /// What is left of the day's budget after the run, and the budget, in 4 KiB pages.
    pub left_pages: u64,
    pub daily_pages: u64,
}

impl Run {
    /// What the run wrote, in 4 KiB pages.
    pub fn written_pages(&self) -> u64 {
        self.backing_after
            .written_kb
            .saturating_sub(self.backing_before.written_kb)
            / PAGE_KB
    }

    /// How much memory the run gave back, in KiB: what the pages it wrote took in zram's store,
    /// at the store's mean compression. How the store's size changed would not say it: pages
    /// swapped out meanwhile grow it, and processes that end or read theirs back shrink it.
    pub fn given_back_kb(&self) -> u64 {
        let written_kb = self.written_pages() * PAGE_KB;
        if self.before.orig_kb == 0 {
            return 0;
        }
        (written_kb.saturating_mul(self.before.mem_used_kb) / self.before.orig_kb).min(written_kb)
    }

    /// The log line: `zram writeback: wrote N KiB ...`.
    pub fn line(&self) -> String {
        format!(
            "zram writeback: wrote {} KiB of cold pages to the backing device in {} ms; zram \
             store {} -> {} KiB (holding {} -> {} KiB, {} -> {} incompressible pages), {} KiB on \
             the disk, {} KiB read back from it since the last run; pages unused for {} s; {} of \
             this boot's {} MiB and {} of today's {} MiB left",
            self.written_pages() * PAGE_KB,
            self.took.as_millis(),
            self.before.mem_used_kb,
            self.after.mem_used_kb,
            self.before.orig_kb,
            self.after.orig_kb,
            self.before.huge_pages,
            self.after.huge_pages,
            self.backing_after.stored_kb,
            self.read_back_kb,
            self.age.as_secs(),
            self.boot_left_pages / MIB_PAGES,
            self.boot_pages / MIB_PAGES,
            self.left_pages / MIB_PAGES,
            self.daily_pages / MIB_PAGES,
        )
    }
}

/// One run the daemon asks for: how many 4 KiB pages it may write, and how long a page must
/// have gone unused to be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub pages: u64,
    pub age: Duration,
}

/// The age changed, and why: what came back from the disk since the last run, against what
/// that run wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgeChange {
    pub from: Duration,
    pub to: Duration,
    pub read_back_kb: u64,
    pub written_kb: u64,
}

impl AgeChange {
    /// The log line.
    pub fn line(&self) -> String {
        if self.to > self.from {
            format!(
                "zram writeback: {} KiB came back from the backing device since the last run, \
                 which wrote {} KiB: the next runs write only pages unused for {} s (was {} s)",
                self.read_back_kb,
                self.written_kb,
                self.to.as_secs(),
                self.from.as_secs()
            )
        } else {
            format!(
                "zram writeback: only {} KiB came back from the backing device since the last \
                 run: the next runs write pages unused for {} s again (was {} s)",
                self.read_back_kb,
                self.to.as_secs(),
                self.from.as_secs()
            )
        }
    }
}

/// The reads and writes zram's block device has completed since boot: the first and fifth
/// numbers of its `stat` (the block layer's counters, which zram keeps for every page it
/// stores or hands back). `None` when it is not a block device's statistics.
pub fn zram_io(stat: &str) -> Option<u64> {
    let fields: Vec<u64> = stat
        .split_whitespace()
        .map_while(|f| f.parse().ok())
        .collect();
    if fields.len() < 5 {
        return None;
    }
    Some(fields[0].saturating_add(fields[4]))
}

/// When the writeback next has something to decide, with nothing else happening.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Due {
    /// Only an event can change the decision: an app in use, zram below the size worth a run,
    /// the boot's budget spent, or nothing that can go cold.
    Event,
    /// At this time.
    At(Duration),
    /// Once the day changes, which gives a new day's budget.
    Tomorrow,
}

/// Decides, each time it is asked, whether a writeback runs now and how much it may write.
#[derive(Debug, Clone)]
pub struct Writeback {
    policy: WritebackPolicy,
    /// Since when no app has been in use.
    idle_since: Option<Duration>,
    last_run: Option<Duration>,
    today: Day,
    /// What this boot has written, in 4 KiB pages.
    boot_written: u64,
    /// The age the next run is given.
    age: Duration,
    /// What the last run wrote, in 4 KiB pages.
    last_written: u64,
    /// The backing device's reads (KiB) when the last run ended, or when the age last rose.
    read_mark: Option<u64>,
    /// The backing device's reads (KiB) when the last run ended.
    run_mark: Option<u64>,
    /// How many runs in a row wrote less than a MiB.
    quiet_runs: u32,
    age_change: Option<AgeChange>,
    /// zram's reads and writes at the last look ([`Writeback::note_io`]), and the last time
    /// they had moved. `None` until the daemon tells: then nothing holds a run back after a
    /// quiet one but the wait.
    io_mark: Option<u64>,
    active_at: Option<Duration>,
    /// When the last decision changes with nothing happening.
    due: Due,
}

impl Writeback {
    /// Starts on `today`, with what `stored` (the persistent property) says was written: kept
    /// when it is today's, forgotten when it is another day's. The boot has written nothing yet
    /// unless [`Writeback::with_boot_written`] says otherwise.
    pub fn new(policy: WritebackPolicy, today: u64, stored: Option<Day>) -> Writeback {
        let today = match stored {
            Some(day) if day.day == today => day,
            _ => Day {
                day: today,
                pages: 0,
            },
        };
        Writeback {
            policy,
            idle_since: None,
            last_run: None,
            today,
            boot_written: 0,
            age: policy.age,
            last_written: 0,
            read_mark: None,
            run_mark: None,
            quiet_runs: 0,
            age_change: None,
            io_mark: None,
            active_at: None,
            due: Due::Event,
        }
    }

    /// Notes zram's reads and writes at `now` ([`zram_io`]): a change since the last note
    /// means zram stored a page or handed one back, which may go cold the run's age later.
    /// The first note counts as a change, since what happened before it is unknown.
    pub fn note_io(&mut self, now: Duration, io: u64) {
        if self.io_mark != Some(io) {
            self.active_at = Some(now);
        }
        self.io_mark = Some(io);
    }

    /// Takes zram's reads and writes after a run as the mark the next look compares with: the
    /// run's own reads and writes are not a page going cold. Then works out when the next run
    /// may come with zram as `zram` says after it.
    pub fn ran(&mut self, zram: &ZramStat, io: Option<u64>) {
        if io.is_some() {
            self.io_mark = io;
        }
        let Some(last) = self.last_run else {
            return;
        };
        self.due = match self.cold_from(last) {
            Some(cold) => Due::At((last + self.wait(zram)).max(cold)),
            None => Due::Event,
        };
    }

    /// After a run at `last` that found little to write, the earliest time something may have
    /// gone cold since: the run's age after zram last moved, if that is later than the run.
    /// `None` when nothing can: zram has not moved since before the run's age. Without notes,
    /// or after a run that wrote, `last` itself: only the wait holds the next run back.
    fn cold_from(&self, last: Duration) -> Option<Duration> {
        if self.quiet_runs == 0 {
            return Some(last);
        }
        let Some(active) = self.active_at else {
            return Some(last);
        };
        let cold = active + self.age;
        (cold > last).then_some(cold)
    }

    /// When the decision next changes if nothing happens, `now` being the daemon's clock and
    /// `until_tomorrow` how long the day has left by the wall clock. `None` when only an event
    /// can change it (an app in use or closed, zram growing, or memory moving): the daemon then
    /// waits on those with no limit.
    pub fn next_due(&self, now: Duration, until_tomorrow: Duration) -> Option<Duration> {
        match self.due {
            Due::Event => None,
            Due::At(at) => Some(at),
            Due::Tomorrow => Some(now + until_tomorrow),
        }
    }

    /// The same, with `pages` (4 KiB) already written this boot: what zram's backing device has
    /// taken since the boot (`bd_stat`'s writes), which outlives a restart of the daemon.
    pub fn with_boot_written(mut self, pages: u64) -> Writeback {
        self.boot_written = pages;
        self
    }

    pub fn policy(&self) -> WritebackPolicy {
        self.policy
    }

    /// The age the next run is given.
    pub fn age(&self) -> Duration {
        self.age
    }

    /// What the next runs may still write, in 4 KiB pages: the less of what is left of the
    /// boot's budget and of the day's.
    pub fn left_pages(&self) -> u64 {
        self.boot_left_pages().min(self.day_left_pages())
    }

    /// What is left of this boot's budget, in 4 KiB pages.
    pub fn boot_left_pages(&self) -> u64 {
        self.policy.boot_pages.saturating_sub(self.boot_written)
    }

    /// What is left of today's budget, in 4 KiB pages.
    pub fn day_left_pages(&self) -> u64 {
        self.policy.daily_pages.saturating_sub(self.today.pages)
    }

    /// The age's last change, once.
    pub fn take_age_change(&mut self) -> Option<AgeChange> {
        self.age_change.take()
    }

    /// How long after the last run the next may start, with zram as `zram` says.
    pub fn wait(&self, zram: &ZramStat) -> Duration {
        let p = self.policy;
        if zram.mem_used_kb <= p.target_store_kb {
            return p.gap;
        }
        let doubled = p.drain_gap.saturating_mul(1u32 << self.quiet_runs.min(16));
        doubled.min(p.gap)
    }

    /// Raises the age when what the last run wrote is coming back from the disk: `backing` is
    /// zram's backing device now. Returns whether it counted a read back.
    fn note_read_back(&mut self, backing: &BackingStat) -> bool {
        let Some(mark) = self.read_mark else {
            return false;
        };
        let back = backing.read_kb.saturating_sub(mark);
        let written_kb = self.last_written * PAGE_KB;
        let p = self.policy;
        if back < p.read_back_floor_kb.max(written_kb / 2) {
            return false;
        }
        if self.age < p.max_age {
            let to = self.age.saturating_mul(2).min(p.max_age);
            self.age_change = Some(AgeChange {
                from: self.age,
                to,
                read_back_kb: back,
                written_kb,
            });
            self.age = to;
        }
        // What came back has been counted; the next rise needs as much again.
        self.read_mark = Some(backing.read_kb);
        true
    }

    /// Whether to write back at `now` (any monotonic clock), on day `day`, with `tasks` app
    /// tasks in use, zram as `zram` says and its backing device as `backing` says. `Some` is the
    /// run's budget and age, and counts as a run: the next one waits for [`Writeback::wait`].
    pub fn decide(
        &mut self,
        now: Duration,
        day: u64,
        tasks: usize,
        zram: &ZramStat,
        backing: &BackingStat,
    ) -> Option<Plan> {
        let read_back = self.note_read_back(backing);
        if tasks > 0 {
            self.idle_since = None;
            self.due = Due::Event;
            return None;
        }
        let since = *self.idle_since.get_or_insert(now);
        if day != self.today.day {
            self.today = Day { day, pages: 0 };
        }
        let p = self.policy;
        let idle_end = since + p.idle_after;
        let wait = self.wait(zram);
        // The time holds: idle long enough, the wait after the last run, and after a run that
        // found little, something gone cold since.
        let ready_at = match self.last_run {
            None => Some(idle_end),
            Some(last) => self
                .cold_from(last)
                .map(|cold| idle_end.max(last + wait).max(cold)),
        };
        let budget = p.run_pages.min(self.left_pages());
        let blocked = if zram.mem_used_kb < p.min_store_kb || self.boot_left_pages() == 0 {
            Some(Due::Event)
        } else if budget == 0 {
            Some(Due::Tomorrow)
        } else {
            match ready_at {
                None => Some(Due::Event),
                Some(at) if at > now => Some(Due::At(at)),
                Some(_) => None,
            }
        };
        if let Some(due) = blocked {
            self.due = due;
            return None;
        }
        self.due = Due::Event;
        // Nothing came back since the last run, a gap or more ago: older pages were not needed
        // after all, so the age comes down a step.
        let back_since_run = self
            .run_mark
            .map(|mark| backing.read_kb.saturating_sub(mark));
        let quiet_since_last = !read_back
            && back_since_run.is_some_and(|back| back < p.read_back_floor_kb)
            && self
                .last_run
                .is_some_and(|last| now.saturating_sub(last) >= p.gap);
        if quiet_since_last && self.age > p.age {
            let to = (self.age / 2).max(p.age);
            self.age_change = Some(AgeChange {
                from: self.age,
                to,
                read_back_kb: back_since_run.unwrap_or(0),
                written_kb: self.last_written * PAGE_KB,
            });
            self.age = to;
        }
        self.last_run = Some(now);
        Some(Plan {
            pages: budget,
            age: self.age,
        })
    }

    /// Counts `pages` written by the run against the boot and the day, notes `backing` (zram's
    /// backing device after the run) to tell what of it comes back, and returns the day to keep
    /// in [`WRITEBACK_DAY_PROPERTY`].
    pub fn wrote(&mut self, pages: u64, backing: &BackingStat) -> Day {
        self.boot_written = self.boot_written.saturating_add(pages);
        self.today.pages = self.today.pages.saturating_add(pages);
        self.last_written = pages;
        self.read_mark = Some(backing.read_kb);
        self.run_mark = Some(backing.read_kb);
        if pages < MIB_PAGES {
            self.quiet_runs = self.quiet_runs.saturating_add(1);
        } else {
            self.quiet_runs = 0;
        }
        self.today
    }
}
