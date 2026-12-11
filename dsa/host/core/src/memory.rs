//! How much memory a user's Android takes: inside the guest, as the guest's agent reports
//! it over the control channel, and on the host, the processes that run it (the VM's
//! memory process, the window manager and each app window), as the platform measures them.
//!
//! The guest's report says where its memory goes (page cache, app memory, compressed swap,
//! the largest processes); the host's numbers say what that costs the host. Together they
//! show whether memory the guest is not using went back to the host.
//!
//! A process's proportional set size (PSS) counts what it has swapped out to zram at the size
//! the pages had before compression. zram holds them in about a third of that, so a PSS taken
//! as it is shows an idle guest two or three times bigger than it costs. Every process figure
//! here is what it costs: what is resident, plus its share of zram at the compression ratio
//! zram measures ([`MemoryShare`]). Google Play services, which the user chose to install, is
//! counted on a line of its own, so its cost is not taken for DSA's.

use std::collections::BTreeSet;
use std::fmt;
use std::time::{Duration, Instant};

use dsa_protocol::control;
use dsa_protocol::host_api::types;
use dsa_transport::Stop;

use crate::host_api::UserAndroids;
use crate::image_files::GuestArch;
use crate::session::SessionState;
use crate::tasks::TaskEvent;

/// The least time between two lines that sum up a stretch of the guest's memory (the
/// direct-mapped disk's pages, the idle VM's trims), as the guest's reports used to come. The
/// service's line for each Android's memory comes with each report instead ([`log_memory`]).
pub const LOG_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The moments the service logs each running Android's memory at ([`log_memory`]): each report
/// of the guest's memory, which the guest sends when its memory has changed (an app closed and
/// was reclaimed, Doze began) and when asked.
pub const LOG_MOMENTS: &[crate::power::MemoryMoment] =
    &[crate::power::MemoryMoment::GuestMemoryReport];

/// One guest process's share of the guest's memory, in KiB, as the guest counts it:
/// `swap_pss_kb` is the part of `pss_kb` swapped out to zram, at its size before compression.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcessMemory {
    pub pid: i32,
    pub name: String,
    pub pss_kb: u64,
    pub swap_pss_kb: u64,
    /// It belongs to Google Play services (the Google apps the user installed).
    pub google_play: bool,
    /// The part of `pss_kb` that is files on a disk the guest maps in place (the system disk):
    /// the host's file cache, not memory the VM holds. 0 when the guest could not say.
    pub dax_pss_kb: u64,
}

impl ProcessMemory {
    /// Its swapped-out part, never more than its PSS, which it is part of.
    pub fn swapped_out_kb(&self) -> u64 {
        self.swap_pss_kb.min(self.pss_kb)
    }
}

/// Every process of Google Play services together, as the guest counts them, in KiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GooglePlayMemory {
    pub processes: u32,
    pub pss_kb: u64,
    pub swap_pss_kb: u64,
}

/// What some of the guest's processes cost the guest's memory, in KiB: their pages resident
/// in RAM, and their share of what zram holds compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryShare {
    pub resident_kb: u64,
    /// `None` when they have pages in zram but the guest could not say how well zram
    /// compresses (its statistics were unreadable), so their compressed size is not known.
    pub compressed_kb: Option<u64>,
    /// What they have in zram at the size before compression, as their PSS counts it.
    pub swapped_out_kb: u64,
}

impl MemoryShare {
    /// What they cost: resident plus compressed, the compressed part left out when unknown.
    pub fn total_kb(&self) -> u64 {
        self.resident_kb + self.compressed_kb.unwrap_or(0)
    }
}

/// How the guest uses its memory, in KiB, as its agent last reported it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuestMemory {
    pub mem_total_kb: u64,
    pub mem_free_kb: u64,
    pub mem_available_kb: u64,
    pub buffers_kb: u64,
    pub cached_kb: u64,
    pub anon_pages_kb: u64,
    pub shmem_kb: u64,
    pub slab_reclaimable_kb: u64,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
    /// The swap cache (SwapCached): pages read back from zram that zram still holds. Cached
    /// leaves them out; those a process maps are in `anon_pages_kb` too, the rest in no other
    /// field. 0 from a guest that does not send it.
    pub swap_cached_kb: u64,
    pub zram_original_kb: u64,
    pub zram_used_kb: u64,
    pub total_pss_kb: u64,
    /// The part of `total_pss_kb` swapped out to zram, at its size before compression.
    pub swap_pss_kb: u64,
    /// Largest first.
    pub top_processes: Vec<ProcessMemory>,
    /// What the kernel itself holds.
    pub kernel: KernelMemory,
    /// Google Play services' processes; `None` when none runs (or the Google apps are not
    /// installed).
    pub google_play: Option<GooglePlayMemory>,
    /// How free page reporting is doing; `None` when the guest could not read it.
    pub page_reporting: Option<PageReporting>,
    /// Memory hot-added while the guest ran that the host has taken back since (the balloon):
    /// the guest's online memory blocks beyond the VM's size, set by [`GuestMemory::given`].
    /// The guest still counts those blocks as its own, but the VM holds none of it.
    pub ballooned_kb: u64,
}

/// Free page reporting, in KiB, as the guest's kernel counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PageReporting {
    /// The free memory marked reported now: the host has taken it back.
    pub free_reported_kb: u64,
    /// The memory reported to the host since boot.
    pub reported_total_kb: u64,
    /// Reported free memory the host took back in since boot with a neighbour in its fault
    /// cluster, which the guest then reported again.
    pub refaulted_total_kb: u64,
    /// How fast memory went back between the report before and this one, in KiB a minute:
    /// the growth of `reported_total_kb` over the time between them. `None` for the first
    /// report, or when the guest restarted between the two.
    pub reported_kb_per_minute: Option<u64>,
}

impl PageReporting {
    /// The report's counters, `None` when the guest sent none (all 0).
    fn from_counts(
        free_reported_kb: u64,
        reported_total_kb: u64,
        refaulted_total_kb: u64,
    ) -> Option<PageReporting> {
        (reported_total_kb > 0).then_some(PageReporting {
            free_reported_kb,
            reported_total_kb,
            refaulted_total_kb,
            reported_kb_per_minute: None,
        })
    }
}

/// What the guest's kernel itself holds, in KiB, from /proc/meminfo, and the memory it was
/// given. 0 for what the guest could not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KernelMemory {
    pub slab_unreclaimable_kb: u64,
    /// The threads' kernel stacks. The guest's kernel allocates them with vmalloc
    /// (`CONFIG_VMAP_STACK`, on in the x86_64 and arm64 configurations it is built from), so
    /// `vmalloc_used_kb` has them in it already.
    pub kernel_stack_kb: u64,
    pub page_tables_kb: u64,
    pub vmalloc_used_kb: u64,
    pub percpu_kb: u64,
    pub cma_total_kb: u64,
    pub hugetlb_kb: u64,
    /// The memory the kernel was given: its online memory blocks, or the VM's size when the
    /// host set it smaller ([`GuestMemory::given`]).
    pub mem_online_kb: u64,
    /// The page structures the kernel made after boot (`nr_memmap_pages`): those of the
    /// persistent memory the guest maps directly (its disks read in place) and of memory
    /// hot-added while it ran. They come out of MemTotal and no /proc/meminfo field names
    /// them. 0 when the guest does not say.
    pub memmap_kb: u64,
    /// The page structures the kernel made at boot (`nr_memmap_boot_pages`), part of what it
    /// reserved before MemTotal. 0 when the guest does not say.
    pub memmap_boot_kb: u64,
}

/// The guest's last report and how old it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestMemoryReport {
    pub memory: GuestMemory,
    pub age: Duration,
}

/// What a host process does for the user's Android.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostRole {
    /// The VM's memory: on Windows, its vmmem process.
    Vm,
    WindowManager,
    /// The graphics renderer process (`dsa-gfx`), which holds the guest's GPU resources.
    Renderer,
    AppWindow,
    /// The settings app (`DsaSettings.exe` on Windows), while it is open.
    Settings,
    /// The service that runs the VM (`dsa-hostd`), shared by every user of the machine.
    Service,
}

impl HostRole {
    pub fn name(self) -> &'static str {
        match self {
            HostRole::Vm => "vm",
            HostRole::WindowManager => "window manager",
            HostRole::Renderer => "graphics renderer",
            HostRole::AppWindow => "app window",
            HostRole::Settings => "settings app",
            HostRole::Service => "service",
        }
    }

    /// Every role, in the order [`rank`](Self::rank) gives.
    pub const ALL: [HostRole; 6] = [
        HostRole::Vm,
        HostRole::WindowManager,
        HostRole::Renderer,
        HostRole::AppWindow,
        HostRole::Settings,
        HostRole::Service,
    ];

    /// The role [`name`](Self::name) gives, or `None` for a name no role has.
    pub fn from_name(name: &str) -> Option<HostRole> {
        HostRole::ALL.into_iter().find(|role| role.name() == name)
    }

    /// Whether the settings apps' Memory page shows the role's processes, each as a row of
    /// its own, and counts them in the page's total. The page leaves out the settings app that
    /// shows it: the page reports the memory DSA holds, not what looking at it costs.
    ///
    /// The match names every role, so a new role does not build until it is placed here, and
    /// no process lands in the page's total without a row.
    pub fn on_memory_page(self) -> bool {
        match self {
            HostRole::Vm
            | HostRole::WindowManager
            | HostRole::Renderer
            | HostRole::AppWindow
            | HostRole::Service => true,
            HostRole::Settings => false,
        }
    }

    /// Where the role's processes go in a list: the VM, the window manager, the renderer,
    /// the app windows, the settings app, then the service.
    pub fn rank(self) -> u8 {
        match self {
            HostRole::Vm => 0,
            HostRole::WindowManager => 1,
            HostRole::Renderer => 2,
            HostRole::AppWindow => 3,
            HostRole::Settings => 4,
            HostRole::Service => 5,
        }
    }
}

/// One host process's memory, in KiB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProcessMemory {
    pub role: HostRole,
    pub pid: u32,
    /// Resident in RAM now, `mapped_kb` included.
    pub working_set_kb: u64,
    /// Committed to it alone.
    pub private_kb: u64,
    /// Of `working_set_kb`, the VM's pages of the read-only disk files it maps directly (the
    /// host's direct-mapped mode). They are clean pages of those files, shared with the
    /// host's file cache: the host drops them without writing anything and reads them again
    /// when the guest next touches them, so they are not memory the VM holds for itself.
    /// 0 for every other process, and for a VM that maps no disk.
    pub mapped_kb: u64,
    /// Of `working_set_kb`, the pages no other process shares: what Task Manager's "Memory"
    /// column shows. `None` where the platform does not count it.
    pub private_working_set_kb: Option<u64>,
    /// Of `working_set_kb`, the VM's pages of the graphics and video sections it shares with
    /// the renderer and the window manager. Those processes have the same pages in their
    /// working sets, so counting them here too would count them twice. 0 for every other
    /// process.
    pub section_kb: u64,
}

impl HostProcessMemory {
    /// Its working set without `mapped_kb`: what the settings apps' Memory page shows on the
    /// process's row.
    pub fn without_mapped_kb(&self) -> u64 {
        self.working_set_kb.saturating_sub(self.mapped_kb)
    }

    /// What the process holds for itself: its working set without `mapped_kb` and without
    /// `section_kb`, which another process of the same Android counts.
    pub fn own_kb(&self) -> u64 {
        self.working_set_kb
            .saturating_sub(self.mapped_kb)
            .saturating_sub(self.section_kb)
    }
}

/// Everything known about a user's Android's memory at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemorySnapshot {
    pub guest: Option<GuestMemoryReport>,
    /// In the order: the VM, the window manager, the graphics renderer, the app windows, the
    /// settings app, the service.
    pub host: Vec<HostProcessMemory>,
}

/// Measures the host processes that run a user's Android. The platform supplies it.
pub trait HostMemory: Send + Sync {
    /// The processes of `user`'s Android, whose VM has the runtime ID `vm_id` while it runs.
    fn processes(&self, user: &str, vm_id: Option<&str>) -> Vec<HostProcessMemory>;
}

impl GuestMemory {
    /// The memory in use in the guest, free memory aside.
    pub fn used_kb(&self) -> u64 {
        self.mem_total_kb.saturating_sub(self.mem_free_kb)
    }

    /// The rest of the memory in use: kernel stacks, page tables, unreclaimable slab, zram's
    /// own store, and buffers pinned by drivers.
    pub fn other_kb(&self) -> u64 {
        self.used_kb().saturating_sub(
            self.cached_kb + self.buffers_kb + self.anon_pages_kb + self.slab_reclaimable_kb,
        )
    }

    /// The swap in use.
    pub fn swap_used_kb(&self) -> u64 {
        self.swap_total_kb.saturating_sub(self.swap_free_kb)
    }

    /// How zram compresses, as `(memory it uses, size of what it stores)` in KiB: from zram's
    /// own statistics (mm_stat), or, without the size it stores, the swap in use from
    /// /proc/meminfo. `None` when either is unknown.
    pub fn zram_ratio(&self) -> Option<(u64, u64)> {
        let stored = if self.zram_original_kb > 0 {
            self.zram_original_kb
        } else {
            self.swap_used_kb()
        };
        (stored > 0 && self.zram_used_kb > 0).then_some((self.zram_used_kb, stored))
    }

    /// What `swapped_out_kb` of pages swapped out (at their size before compression) take in
    /// zram, at the ratio zram measures; `None` when that ratio is unknown. zram never stores
    /// a page in more than its own size, so the share is never more than `swapped_out_kb`.
    pub fn compressed_kb(&self, swapped_out_kb: u64) -> Option<u64> {
        if swapped_out_kb == 0 {
            return Some(0);
        }
        let (used, stored) = self.zram_ratio()?;
        let share = (u128::from(swapped_out_kb) * u128::from(used) + u128::from(stored) / 2)
            / u128::from(stored);
        Some(u64::try_from(share).unwrap_or(u64::MAX).min(swapped_out_kb))
    }

    /// What processes with this PSS, `swap_pss_kb` of it swapped out, cost.
    pub fn share(&self, pss_kb: u64, swap_pss_kb: u64) -> MemoryShare {
        let swapped_out_kb = swap_pss_kb.min(pss_kb);
        MemoryShare {
            resident_kb: pss_kb - swapped_out_kb,
            compressed_kb: self.compressed_kb(swapped_out_kb),
            swapped_out_kb,
        }
    }

    /// What the processes the report counts (the apps and the system server) cost together.
    /// A report from an agent that does not send the total swapped out counts the largest
    /// processes' instead, which is less than all.
    ///
    /// The agent of DSA 0.2.2 and before sent each process's count of every page it had swapped out,
    /// shared pages whole, instead of its swapped-out PSS. That count was larger than the PSS
    /// for most processes, so a total of it exceeded the total PSS, and every total read
    /// "0 resident". Such a total is not used: the largest processes' parts, each no more
    /// than its PSS, stand for it.
    pub fn apps(&self) -> MemoryShare {
        let swapped_out = if self.swap_pss_kb > 0 && self.swap_pss_kb <= self.total_pss_kb {
            self.swap_pss_kb
        } else {
            self.top_processes
                .iter()
                .map(ProcessMemory::swapped_out_kb)
                .sum()
        };
        self.share(self.total_pss_kb, swapped_out)
    }

    /// What Google Play services costs, `None` when none of its processes runs. A swapped-out
    /// total larger than its PSS is replaced as in [`GuestMemory::apps`], by its processes
    /// among the largest.
    pub fn google_play_share(&self) -> Option<MemoryShare> {
        self.google_play.map(|play| {
            let swapped_out = if play.swap_pss_kb <= play.pss_kb {
                play.swap_pss_kb
            } else {
                self.top_processes
                    .iter()
                    .filter(|p| p.google_play)
                    .map(ProcessMemory::swapped_out_kb)
                    .sum()
            };
            self.share(play.pss_kb, swapped_out)
        })
    }

    /// What one of the largest processes costs.
    pub fn process_share(&self, process: &ProcessMemory) -> MemoryShare {
        self.share(process.pss_kb, process.swap_pss_kb)
    }

    pub fn from_control(memory: control::GuestMemory) -> GuestMemory {
        let google_play = (memory.google_play_processes > 0).then_some(GooglePlayMemory {
            processes: memory.google_play_processes,
            pss_kb: memory.google_play_pss_kb,
            swap_pss_kb: memory.google_play_swap_pss_kb,
        });
        GuestMemory {
            ballooned_kb: 0,
            google_play,
            page_reporting: PageReporting::from_counts(
                memory.free_reported_kb,
                memory.reported_total_kb,
                memory.refaulted_total_kb,
            ),
            swap_pss_kb: memory.swap_pss_kb,
            mem_total_kb: memory.mem_total_kb,
            mem_free_kb: memory.mem_free_kb,
            mem_available_kb: memory.mem_available_kb,
            buffers_kb: memory.buffers_kb,
            cached_kb: memory.cached_kb,
            anon_pages_kb: memory.anon_pages_kb,
            shmem_kb: memory.shmem_kb,
            slab_reclaimable_kb: memory.slab_reclaimable_kb,
            swap_total_kb: memory.swap_total_kb,
            swap_free_kb: memory.swap_free_kb,
            swap_cached_kb: memory.swap_cached_kb,
            zram_original_kb: memory.zram_original_kb,
            zram_used_kb: memory.zram_used_kb,
            total_pss_kb: memory.total_pss_kb,
            top_processes: memory
                .top_processes
                .into_iter()
                .map(|p| ProcessMemory {
                    pid: p.pid,
                    name: p.name,
                    pss_kb: p.pss_kb,
                    swap_pss_kb: p.swap_pss_kb,
                    google_play: p.google_play,
                    dax_pss_kb: p.dax_pss_kb,
                })
                .collect(),
            kernel: KernelMemory {
                slab_unreclaimable_kb: memory.slab_unreclaimable_kb,
                kernel_stack_kb: memory.kernel_stack_kb,
                page_tables_kb: memory.page_tables_kb,
                vmalloc_used_kb: memory.vmalloc_used_kb,
                percpu_kb: memory.percpu_kb,
                cma_total_kb: memory.cma_total_kb,
                hugetlb_kb: memory.hugetlb_kb,
                mem_online_kb: memory.mem_online_kb,
                memmap_kb: memory.memmap_kb,
                memmap_boot_kb: memory.memmap_boot_kb,
            },
        }
    }

    /// What vmalloc and the kernel stacks hold together. The stacks are vmalloc'd
    /// ([`KernelMemory::kernel_stack_kb`]), so this is VmallocUsed; a kernel built without
    /// that would show more stack than vmalloc, and then the stacks are the least it is.
    pub fn vmalloc_and_stacks_kb(&self) -> u64 {
        self.kernel.vmalloc_used_kb.max(self.kernel.kernel_stack_kb)
    }

    /// What of [`other_kb`](Self::other_kb) no counter names: memory drivers took for
    /// themselves, such as GPU and DMA buffers. The page structures of the mapped disks and of
    /// added memory, and the swap cache, are named apart ([`KernelMemory::memmap_kb`],
    /// [`GuestMemory::swap_cached_kb`]). Swap cache pages a process maps are in AnonPages as
    /// well, so with many of them this reads low by that part, never below 0.
    pub fn unaccounted_kb(&self) -> u64 {
        let k = &self.kernel;
        self.other_kb().saturating_sub(
            k.slab_unreclaimable_kb
                + k.page_tables_kb
                + self.vmalloc_and_stacks_kb()
                + k.percpu_kb
                + k.hugetlb_kb
                + self.zram_used_kb
                + k.memmap_kb
                + self.swap_cached_kb,
        )
    }

    /// This report with the memory the guest was given taken as the VM's size, `vm_mb` MiB,
    /// when the host knows it and it is less than the guest's online memory blocks. Memory
    /// hot-added while the guest ran stays online after the host has ballooned it back, so
    /// the blocks alone count it as given, and [`GuestMemory::reserved_at_boot_kb`] would take
    /// all of it for the kernel's own.
    pub fn given(&self, vm_mb: Option<u64>) -> GuestMemory {
        let mut memory = self.clone();
        if let Some(vm_kb) = vm_mb.map(|mb| mb * 1024) {
            if memory.kernel.mem_online_kb > vm_kb {
                memory.ballooned_kb = memory.kernel.mem_online_kb - vm_kb;
                memory.kernel.mem_online_kb = vm_kb;
            }
        }
        memory
    }

    /// This report with how fast memory went back to the host since `before`, a report the
    /// guest sent `elapsed` earlier ([`PageReporting::reported_kb_per_minute`]). A count lower
    /// than before's means the guest restarted in between, and gives no rate. A report less
    /// than a second after the one before says nothing about a rate, so it keeps that one's.
    pub fn following(mut self, before: &GuestMemory, elapsed: Duration) -> GuestMemory {
        if let (Some(now), Some(then)) = (self.page_reporting.as_mut(), before.page_reporting) {
            let secs = elapsed.as_secs();
            now.reported_kb_per_minute =
                match now.reported_total_kb.checked_sub(then.reported_total_kb) {
                    None => None,
                    Some(_) if secs == 0 => then.reported_kb_per_minute,
                    Some(reported) => Some(reported * 60 / secs),
                };
        }
        self
    }

    /// Free memory the VM still holds as the guest sees it, in KiB: what is free less what the
    /// host has taken back: free blocks below the reporting order and pages freed since the
    /// last reporting pass (the per-CPU lists' free pages are outside MemFree, so not here).
    /// Reported pages the host took back in without the guest knowing do not show here;
    /// [`MemorySnapshot::vm_beyond_guest_kb`] shows them. `None` without the guest's counts.
    pub fn free_not_reported_kb(&self) -> Option<u64> {
        self.page_reporting
            .map(|r| self.mem_free_kb.saturating_sub(r.free_reported_kb))
    }

    /// What the kernel reserved at boot, before MemTotal: its code and data, the page
    /// structures, swiotlb, pstore. `None` when the guest could not count its memory.
    pub fn reserved_at_boot_kb(&self) -> Option<u64> {
        (self.kernel.mem_online_kb > 0)
            .then(|| self.kernel.mem_online_kb.saturating_sub(self.mem_total_kb))
    }
}

impl MemorySnapshot {
    /// The host's memory for the user's Android: every process's working set together.
    pub fn host_total_kb(&self) -> u64 {
        self.host.iter().map(|p| p.working_set_kb).sum()
    }

    /// What the settings apps' Memory page shows as its total: the processes it shows as rows
    /// ([`HostRole::on_memory_page`]), each as its row shows it
    /// ([`HostProcessMemory::without_mapped_kb`]). Unlike [`host_total_kb`](Self::host_total_kb)
    /// it leaves out the settings app.
    pub fn memory_page_total_kb(&self) -> u64 {
        self.host
            .iter()
            .filter(|p| p.role.on_memory_page())
            .map(HostProcessMemory::without_mapped_kb)
            .sum()
    }

    /// Of [`host_total_kb`](Self::host_total_kb), the VM's pages of the disk files it maps
    /// directly ([`HostProcessMemory::mapped_kb`]).
    pub fn host_mapped_kb(&self) -> u64 {
        self.host.iter().map(|p| p.mapped_kb).sum()
    }

    /// What the user's Android holds on the host for itself: every process's working set
    /// without the mapped disk pages, which the host can drop at no cost, and without the
    /// VM's section pages, which the renderer and the window manager count already.
    pub fn host_own_kb(&self) -> u64 {
        self.host.iter().map(HostProcessMemory::own_kb).sum()
    }

    /// Of [`host_total_kb`](Self::host_total_kb), the VM's pages of the graphics and video
    /// sections ([`HostProcessMemory::section_kb`]).
    pub fn host_section_kb(&self) -> u64 {
        self.host.iter().map(|p| p.section_kb).sum()
    }

    /// Every process's private working set together: the sum of Task Manager's "Memory"
    /// column. `None` when the platform counts none of them.
    pub fn host_private_working_set_kb(&self) -> Option<u64> {
        self.host
            .iter()
            .filter_map(|p| p.private_working_set_kb)
            .reduce(|a, b| a + b)
    }

    fn role_total_kb(&self, role: HostRole) -> (u64, usize) {
        self.host
            .iter()
            .filter(|p| p.role == role)
            .fold((0, 0), |(kb, n), p| (kb + p.working_set_kb, n + 1))
    }

    /// How much more the VM holds on the host than the guest says it uses, in KiB: free guest
    /// memory the host has not got back. `None` until the guest has reported or without a VM.
    ///
    /// What the kernel reserved at boot (its code, the page structures, swiotlb) is outside
    /// MemTotal, so it is not in the guest's use either, but it is in use for as long as the
    /// VM runs and the host can never take it back. It counts as used here; counting it as
    /// free memory not returned would show a gap that no reclaim can close.
    ///
    /// The VM's mapped disk pages are left out: the guest's memory does not hold them, and
    /// counting them would show the disk files the guest read as memory it did not return.
    pub fn vm_beyond_guest_kb(&self) -> Option<u64> {
        let guest = &self.guest.as_ref()?.memory;
        let (vm, count) = self.role_total_kb(HostRole::Vm);
        let vm = vm.saturating_sub(self.vm_mapped_kb());
        // The sections are shared regions outside the guest's RAM, so the guest's use does not
        // hold them either.
        let vm = vm.saturating_sub(self.host_section_kb());
        let held = guest.used_kb() + guest.reserved_at_boot_kb().unwrap_or(0);
        (count > 0).then(|| vm.saturating_sub(held))
    }

    fn vm_mapped_kb(&self) -> u64 {
        self.host
            .iter()
            .filter(|p| p.role == HostRole::Vm)
            .map(|p| p.mapped_kb)
            .sum()
    }

    /// One line for the service's log: the host's total and its parts, then what the guest
    /// last said about its memory.
    pub fn summary_line(&self) -> String {
        let (vm, _) = self.role_total_kb(HostRole::Vm);
        let (wm, _) = self.role_total_kb(HostRole::WindowManager);
        let (renderer, _) = self.role_total_kb(HostRole::Renderer);
        let (apps, app_count) = self.role_total_kb(HostRole::AppWindow);
        let (settings, _) = self.role_total_kb(HostRole::Settings);
        let (service, _) = self.role_total_kb(HostRole::Service);
        let mut line = format!(
            "memory: host {} MiB (vm {}, window manager {}, graphics renderer {}, {app_count} \
             app windows {}, settings app {}, service {})",
            mib(self.host_total_kb()),
            mib(vm),
            mib(wm),
            mib(renderer),
            mib(apps),
            mib(settings),
            mib(service)
        );
        if let Some(private) = self.host_private_working_set_kb() {
            line.push_str(&format!(", private working sets {} MiB", mib(private)));
        }
        let sections = self.host_section_kb();
        if sections > 0 {
            line.push_str(&format!(
                "; {} MiB of the vm's are graphics and video section pages the renderer and the \
                 window manager count too",
                mib(sections)
            ));
        }
        let mapped = self.host_mapped_kb();
        if mapped > 0 {
            line.push_str(&format!(
                "; {} MiB of the vm's are pages of the disk files it maps, which the host drops \
                 without writing: {} MiB without them",
                mib(mapped),
                mib(self.host_own_kb())
            ));
        }
        match &self.guest {
            None => line.push_str("; guest has not reported"),
            Some(report) => {
                let g = &report.memory;
                let apps = g.apps();
                let play = g
                    .google_play_share()
                    .map_or("none".to_string(), |play| share_mib(&play));
                line.push_str(&format!(
                    "; guest {}/{} MiB used, cache {}, apps {}, swap {} (zram {}), processes {}, \
                     Google Play services {}, {} s ago",
                    mib(g.used_kb()),
                    mib(g.mem_total_kb),
                    mib(g.cached_kb + g.buffers_kb),
                    mib(g.anon_pages_kb),
                    mib(g.swap_used_kb()),
                    mib(g.zram_used_kb),
                    share_mib(&apps),
                    play,
                    report.age.as_secs()
                ));
                if let Some(r) = g.page_reporting {
                    line.push_str(&format!(
                        "; free {} MiB, {} back on the host, {} reported since boot",
                        mib(g.mem_free_kb),
                        mib(r.free_reported_kb),
                        mib(r.reported_total_kb)
                    ));
                }
            }
        }
        line
    }
}

/// What `dsa memory` says of free page reporting: how much of the guest's free memory the host
/// has back, how much it has not, how much went back since boot and how fast lately, and how
/// much the host took back in with a neighbour and was reported again.
pub fn page_reporting_line(g: &GuestMemory) -> String {
    let (Some(r), Some(not_reported)) = (g.page_reporting, g.free_not_reported_kb()) else {
        return "free page reporting: Android does not say what it reported (an older kernel \
                or image)"
            .to_string();
    };
    let rate = r
        .reported_kb_per_minute
        .map_or("no rate until the next report".to_string(), |kb| {
            format!("{} MiB a minute since the report before", mib(kb))
        });
    format!(
        "free page reporting: {} of {} MiB free is back on the host, {} MiB not yet; {} MiB \
         reported since boot ({rate}); {} MiB taken back in with a neighbour and reported again",
        mib(r.free_reported_kb),
        mib(g.mem_free_kb),
        mib(not_reported),
        mib(r.reported_total_kb),
        mib(r.refaulted_total_kb),
    )
}

/// KiB to whole MiB, rounded to nearest.
pub(crate) fn mib(kb: u64) -> u64 {
    (kb + 512) / 1024
}

/// A share in MiB as the log and `dsa memory` write it: what it costs, then its resident and
/// compressed parts, `?` for a compressed size zram could not measure.
fn share_mib(share: &MemoryShare) -> String {
    format!(
        "{} MiB ({} resident, {} compressed in zram)",
        mib(share.total_kb()),
        mib(share.resident_kb),
        share
            .compressed_kb
            .map_or("?".to_string(), |kb| mib(kb).to_string())
    )
}

impl fmt::Display for MemorySnapshot {
    /// The report `dsa memory` prints: the summary, then the host processes and the guest's
    /// details.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Host: {} MiB in all", mib(self.host_total_kb()))?;
        if let Some(private) = self.host_private_working_set_kb() {
            writeln!(
                f,
                "  {} MiB private working sets (what Task Manager's Memory column adds up to)",
                mib(private)
            )?;
        }
        let sections = self.host_section_kb();
        if sections > 0 {
            writeln!(
                f,
                "  {} MiB without the VM's {} MiB of graphics and video sections, which the \
                 graphics renderer and the window manager count too",
                mib(self.host_total_kb().saturating_sub(sections)),
                mib(sections)
            )?;
        }
        let mapped = self.host_mapped_kb();
        if mapped > 0 {
            writeln!(
                f,
                "  {} MiB without the {} MiB of the disk files the VM maps (clean pages shared \
                 with the host's file cache, which it drops without writing and reads again \
                 when Android touches them)",
                mib(self.host_own_kb()),
                mib(mapped)
            )?;
        }
        if self.host.is_empty() {
            writeln!(f, "  no process of this Android is running")?;
        }
        for p in &self.host {
            write!(
                f,
                "  {:<17} pid {:<6} {:>6} MiB resident, {:>6} MiB private working set, {:>6} MiB \
                 committed",
                p.role.name(),
                p.pid,
                mib(p.working_set_kb),
                p.private_working_set_kb
                    .map_or("?".to_string(), |kb| mib(kb).to_string()),
                mib(p.private_kb)
            )?;
            if p.mapped_kb > 0 {
                write!(f, ", {} MiB of it disk file pages", mib(p.mapped_kb))?;
            }
            if p.section_kb > 0 {
                write!(
                    f,
                    ", {} MiB of it graphics and video sections",
                    mib(p.section_kb)
                )?;
            }
            writeln!(f)?;
        }
        let Some(report) = &self.guest else {
            return writeln!(
                f,
                "Android: no report yet (it sends one a minute after it starts)"
            );
        };
        let g = &report.memory;
        writeln!(
            f,
            "Android ({} s ago): {} of {} MiB in use, {} MiB available",
            report.age.as_secs(),
            mib(g.used_kb()),
            mib(g.mem_total_kb),
            mib(g.mem_available_kb)
        )?;
        writeln!(
            f,
            "  page cache {} MiB (shared memory {}), buffers {}, reclaimable kernel caches {}",
            mib(g.cached_kb),
            mib(g.shmem_kb),
            mib(g.buffers_kb),
            mib(g.slab_reclaimable_kb)
        )?;
        writeln!(f, "  app memory (anonymous) {} MiB", mib(g.anon_pages_kb))?;
        writeln!(f, "  kernel and everything else {} MiB", mib(g.other_kb()))?;
        let k = &g.kernel;
        // The stacks are vmalloc'd, so they are shown as part of vmalloc, not beside it.
        let mut named = String::new();
        if k.memmap_kb > 0 {
            named.push_str(&format!(
                "page structures of the mapped disks and of added memory {}, ",
                mib(k.memmap_kb)
            ));
        }
        if g.swap_cached_kb > 0 {
            named.push_str(&format!("swap cache {}, ", mib(g.swap_cached_kb)));
        }
        writeln!(
            f,
            "    unreclaimable slab {}, page tables {}, vmalloc {} (kernel stacks {} of it), \
             per-CPU {}, huge pages {}, zram store {}, {named}unaccounted (drivers, GPU and DMA \
             buffers) {} MiB",
            mib(k.slab_unreclaimable_kb),
            mib(k.page_tables_kb),
            mib(g.vmalloc_and_stacks_kb()),
            mib(k.kernel_stack_kb),
            mib(k.percpu_kb),
            mib(k.hugetlb_kb),
            mib(g.zram_used_kb),
            mib(g.unaccounted_kb())
        )?;
        if let Some(reserved) = g.reserved_at_boot_kb() {
            let boot_memmap = if k.memmap_boot_kb > 0 {
                format!(
                    "; the page structures made at boot {} MiB",
                    mib(k.memmap_boot_kb)
                )
            } else {
                String::new()
            };
            writeln!(
                f,
                "  reserved by the kernel at boot {} MiB of {} MiB given (code, page structures, \
                 swiotlb, pstore{boot_memmap}); contiguous area (CMA) {} MiB",
                mib(reserved),
                mib(k.mem_online_kb),
                mib(k.cma_total_kb)
            )?;
        }
        if g.ballooned_kb > 0 {
            writeln!(
                f,
                "  balloon {} MiB (memory added while Android ran that the host has taken back)",
                mib(g.ballooned_kb)
            )?;
        }
        if let Some(beyond) = self.vm_beyond_guest_kb() {
            writeln!(
                f,
                "  the VM holds {} MiB beyond what Android uses (free memory not yet returned)",
                mib(beyond)
            )?;
        }
        writeln!(f, "  {}", page_reporting_line(g))?;
        writeln!(
            f,
            "  swap {} of {} MiB used; zram holds {} MiB in {} MiB",
            mib(g.swap_used_kb()),
            mib(g.swap_total_kb),
            mib(g.zram_original_kb),
            mib(g.zram_used_kb)
        )?;
        let apps = g.apps();
        writeln!(
            f,
            "  processes: {} in all ({} MiB swapped out before compression)",
            share_mib(&apps),
            mib(apps.swapped_out_kb)
        )?;
        match g.google_play_share() {
            Some(play) => writeln!(
                f,
                "  Google Play services: {} in {} processes ({} MiB swapped out before \
                 compression)",
                share_mib(&play),
                g.google_play.map_or(0, |p| p.processes),
                mib(play.swapped_out_kb)
            )?,
            None => writeln!(f, "  Google Play services: not running")?,
        }
        if g.top_processes.iter().any(|p| p.dax_pss_kb > 0) {
            writeln!(
                f,
                "    (\"system disk\": files of the disk Android maps in place, which are the host's \
                 file cache, not memory the VM holds)"
            )?;
        }
        for p in &g.top_processes {
            let share = g.process_share(p);
            // Pages mapped in place are never swapped out, so they are all resident.
            let dax_kb = p.dax_pss_kb.min(share.resident_kb);
            writeln!(
                f,
                "    {:>6} MiB  {:<6} {}{} ({} resident{}, {} compressed)",
                mib(share.total_kb()),
                p.pid,
                p.name,
                if p.google_play {
                    " [Google Play services]"
                } else {
                    ""
                },
                mib(share.resident_kb),
                if dax_kb > 0 {
                    format!(", {} of it system disk", mib(dax_kb))
                } else {
                    String::new()
                },
                share
                    .compressed_kb
                    .map_or("?".to_string(), |kb| mib(kb).to_string())
            )?;
        }
        Ok(())
    }
}

/// The snapshot as one JSON object, as `dsa memory --json` prints it and the memory snapshot
/// archive carries it. Sizes in KiB.
pub fn snapshot_json(memory: &MemorySnapshot) -> serde_json::Value {
    use serde_json::json;

    fn share(share: &MemoryShare) -> serde_json::Value {
        json!({
            "resident_kb": share.resident_kb,
            "compressed_kb": share.compressed_kb,
            "swapped_out_kb": share.swapped_out_kb,
            "total_kb": share.total_kb(),
        })
    }
    let guest = memory.guest.as_ref().map(|report| {
        let guest = &report.memory;
        let google_play = guest
            .google_play
            .zip(guest.google_play_share())
            .map(|(play, cost)| {
                let mut value = share(&cost);
                value["processes"] = json!(play.processes);
                value["pss_kb"] = json!(play.pss_kb);
                value["swap_pss_kb"] = json!(play.swap_pss_kb);
                value
            });
        json!({
            "mem_total_kb": guest.mem_total_kb,
            "mem_free_kb": guest.mem_free_kb,
            "mem_available_kb": guest.mem_available_kb,
            "buffers_kb": guest.buffers_kb,
            "cached_kb": guest.cached_kb,
            "anon_pages_kb": guest.anon_pages_kb,
            "shmem_kb": guest.shmem_kb,
            "slab_reclaimable_kb": guest.slab_reclaimable_kb,
            "swap_total_kb": guest.swap_total_kb,
            "swap_free_kb": guest.swap_free_kb,
            "swap_cached_kb": guest.swap_cached_kb,
            "zram_original_kb": guest.zram_original_kb,
            "zram_used_kb": guest.zram_used_kb,
            "total_pss_kb": guest.total_pss_kb,
            "swap_pss_kb": guest.swap_pss_kb,
            "apps": share(&guest.apps()),
            "google_play": google_play,
            "kernel": {
                "slab_unreclaimable_kb": guest.kernel.slab_unreclaimable_kb,
                "kernel_stack_kb": guest.kernel.kernel_stack_kb,
                "page_tables_kb": guest.kernel.page_tables_kb,
                "vmalloc_used_kb": guest.kernel.vmalloc_used_kb,
                "percpu_kb": guest.kernel.percpu_kb,
                "cma_total_kb": guest.kernel.cma_total_kb,
                "hugetlb_kb": guest.kernel.hugetlb_kb,
                "mem_online_kb": guest.kernel.mem_online_kb,
                "memmap_kb": guest.kernel.memmap_kb,
                "memmap_boot_kb": guest.kernel.memmap_boot_kb,
                "unaccounted_kb": guest.unaccounted_kb(),
                "reserved_at_boot_kb": guest.reserved_at_boot_kb(),
            },
            "page_reporting": guest.page_reporting.map(|r| json!({
                "free_reported_kb": r.free_reported_kb,
                "free_not_reported_kb": guest.free_not_reported_kb(),
                "reported_total_kb": r.reported_total_kb,
                "reported_kb_per_minute": r.reported_kb_per_minute,
                "refaulted_total_kb": r.refaulted_total_kb,
            })),
            "ballooned_kb": guest.ballooned_kb,
            "age_seconds": report.age.as_secs(),
            "top_processes": guest.top_processes.iter().map(|p| {
                let cost = guest.process_share(p);
                json!({
                    "pid": p.pid,
                    "name": p.name,
                    "pss_kb": p.pss_kb,
                    "swap_pss_kb": p.swap_pss_kb,
                    "google_play": p.google_play,
                    "dax_pss_kb": p.dax_pss_kb,
                    "resident_kb": cost.resident_kb,
                    "compressed_kb": cost.compressed_kb,
                })
            }).collect::<Vec<_>>(),
        })
    });
    json!({
        "guest": guest,
        "host": memory.host.iter().map(|p| json!({
            "role": p.role.name(),
            "pid": p.pid,
            "working_set_kb": p.working_set_kb,
            "private_kb": p.private_kb,
            "mapped_kb": p.mapped_kb,
            "private_working_set_kb": p.private_working_set_kb,
            "section_kb": p.section_kb,
            "on_memory_page": p.role.on_memory_page(),
        })).collect::<Vec<_>>(),
        "host_total_kb": memory.host_total_kb(),
        "memory_page_total_kb": memory.memory_page_total_kb(),
        "host_private_working_set_kb": memory.host_private_working_set_kb(),
        "host_section_kb": memory.host_section_kb(),
        "host_mapped_kb": memory.host_mapped_kb(),
        "host_own_kb": memory.host_own_kb(),
        "vm_beyond_guest_kb": memory.vm_beyond_guest_kb(),
    })
}

/// The snapshot as the local API carries it.
pub fn snapshot_to_wire(snapshot: &MemorySnapshot) -> types::Memory {
    types::Memory {
        guest: snapshot.guest.as_ref().map(|report| {
            let g = &report.memory;
            types::GuestMemory {
                mem_total_kb: g.mem_total_kb,
                mem_free_kb: g.mem_free_kb,
                mem_available_kb: g.mem_available_kb,
                buffers_kb: g.buffers_kb,
                cached_kb: g.cached_kb,
                anon_pages_kb: g.anon_pages_kb,
                shmem_kb: g.shmem_kb,
                slab_reclaimable_kb: g.slab_reclaimable_kb,
                swap_total_kb: g.swap_total_kb,
                swap_free_kb: g.swap_free_kb,
                zram_original_kb: g.zram_original_kb,
                zram_used_kb: g.zram_used_kb,
                total_pss_kb: g.total_pss_kb,
                top_processes: g
                    .top_processes
                    .iter()
                    .map(|p| types::GuestProcessMemory {
                        pid: p.pid,
                        name: p.name.clone(),
                        pss_kb: p.pss_kb,
                        swap_pss_kb: p.swap_pss_kb,
                        google_play: p.google_play,
                        dax_pss_kb: p.dax_pss_kb,
                    })
                    .collect(),
                swap_pss_kb: g.swap_pss_kb,
                google_play_processes: g.google_play.map_or(0, |p| p.processes),
                google_play_pss_kb: g.google_play.map_or(0, |p| p.pss_kb),
                google_play_swap_pss_kb: g.google_play.map_or(0, |p| p.swap_pss_kb),
                age_seconds: report.age.as_secs(),
                slab_unreclaimable_kb: g.kernel.slab_unreclaimable_kb,
                kernel_stack_kb: g.kernel.kernel_stack_kb,
                page_tables_kb: g.kernel.page_tables_kb,
                vmalloc_used_kb: g.kernel.vmalloc_used_kb,
                percpu_kb: g.kernel.percpu_kb,
                cma_total_kb: g.kernel.cma_total_kb,
                hugetlb_kb: g.kernel.hugetlb_kb,
                mem_online_kb: g.kernel.mem_online_kb,
                free_reported_kb: g.page_reporting.map_or(0, |r| r.free_reported_kb),
                reported_total_kb: g.page_reporting.map_or(0, |r| r.reported_total_kb),
                refaulted_total_kb: g.page_reporting.map_or(0, |r| r.refaulted_total_kb),
                reported_kb_per_minute: g
                    .page_reporting
                    .and_then(|r| r.reported_kb_per_minute)
                    .unwrap_or(0),
                reported_rate_known: g
                    .page_reporting
                    .is_some_and(|r| r.reported_kb_per_minute.is_some()),
                ballooned_kb: g.ballooned_kb,
                swap_cached_kb: g.swap_cached_kb,
                memmap_kb: g.kernel.memmap_kb,
                memmap_boot_kb: g.kernel.memmap_boot_kb,
            }
        }),
        host: snapshot
            .host
            .iter()
            .map(|p| types::HostProcessMemory {
                role: p.role.name().into(),
                pid: p.pid,
                working_set_kb: p.working_set_kb,
                private_kb: p.private_kb,
                mapped_kb: p.mapped_kb,
                private_working_set_kb: p.private_working_set_kb.unwrap_or(0),
                private_working_set_known: p.private_working_set_kb.is_some(),
                section_kb: p.section_kb,
            })
            .collect(),
    }
}

/// The snapshot the local API carried. A host process of a role this build does not know
/// is left out.
pub fn snapshot_from_wire(memory: types::Memory) -> MemorySnapshot {
    MemorySnapshot {
        guest: memory.guest.map(|g| GuestMemoryReport {
            age: Duration::from_secs(g.age_seconds),
            memory: GuestMemory {
                mem_total_kb: g.mem_total_kb,
                mem_free_kb: g.mem_free_kb,
                mem_available_kb: g.mem_available_kb,
                buffers_kb: g.buffers_kb,
                cached_kb: g.cached_kb,
                anon_pages_kb: g.anon_pages_kb,
                shmem_kb: g.shmem_kb,
                slab_reclaimable_kb: g.slab_reclaimable_kb,
                swap_total_kb: g.swap_total_kb,
                swap_free_kb: g.swap_free_kb,
                swap_cached_kb: g.swap_cached_kb,
                zram_original_kb: g.zram_original_kb,
                zram_used_kb: g.zram_used_kb,
                total_pss_kb: g.total_pss_kb,
                top_processes: g
                    .top_processes
                    .into_iter()
                    .map(|p| ProcessMemory {
                        pid: p.pid,
                        name: p.name,
                        pss_kb: p.pss_kb,
                        swap_pss_kb: p.swap_pss_kb,
                        google_play: p.google_play,
                        dax_pss_kb: p.dax_pss_kb,
                    })
                    .collect(),
                swap_pss_kb: g.swap_pss_kb,
                google_play: (g.google_play_processes > 0).then_some(GooglePlayMemory {
                    processes: g.google_play_processes,
                    pss_kb: g.google_play_pss_kb,
                    swap_pss_kb: g.google_play_swap_pss_kb,
                }),
                page_reporting: PageReporting::from_counts(
                    g.free_reported_kb,
                    g.reported_total_kb,
                    g.refaulted_total_kb,
                )
                .map(|r| PageReporting {
                    reported_kb_per_minute: g
                        .reported_rate_known
                        .then_some(g.reported_kb_per_minute),
                    ..r
                }),
                ballooned_kb: g.ballooned_kb,
                kernel: KernelMemory {
                    slab_unreclaimable_kb: g.slab_unreclaimable_kb,
                    kernel_stack_kb: g.kernel_stack_kb,
                    page_tables_kb: g.page_tables_kb,
                    vmalloc_used_kb: g.vmalloc_used_kb,
                    percpu_kb: g.percpu_kb,
                    cma_total_kb: g.cma_total_kb,
                    hugetlb_kb: g.hugetlb_kb,
                    mem_online_kb: g.mem_online_kb,
                    memmap_kb: g.memmap_kb,
                    memmap_boot_kb: g.memmap_boot_kb,
                },
            },
        }),
        host: memory
            .host
            .into_iter()
            .filter_map(|p| {
                Some(HostProcessMemory {
                    role: HostRole::from_name(&p.role)?,
                    pid: p.pid,
                    working_set_kb: p.working_set_kb,
                    private_kb: p.private_kb,
                    // A service from before the field sends 0, as for a VM that maps nothing.
                    mapped_kb: p.mapped_kb.min(p.working_set_kb),
                    private_working_set_kb: p
                        .private_working_set_known
                        .then_some(p.private_working_set_kb.min(p.working_set_kb)),
                    section_kb: p
                        .section_kb
                        .min(p.working_set_kb.saturating_sub(p.mapped_kb)),
                })
            })
            .collect(),
    }
}

/// One line for each running Android of `androids`, for the service's log: the user, then
/// the summary of its memory on the host and in the guest. The guest is not asked for a new
/// report; it sends one by itself when its memory changed.
pub fn summary_lines(androids: &dyn UserAndroids, host: &dyn HostMemory) -> Vec<String> {
    androids
        .running()
        .into_iter()
        .filter(|(_, state)| *state != SessionState::Stopped)
        .filter_map(|(user, _)| {
            let android = androids.android(&user).ok()?;
            let vm_id = android.vm_id();
            let snapshot = MemorySnapshot {
                guest: android.guest_memory(),
                host: host.processes(&user, vm_id.as_deref()),
            };
            Some(format!("{user}: {}", snapshot.summary_line()))
        })
        .collect()
}

/// Logs the memory of every running user's Android each time `moments` rings, until `stop` is
/// set: on the host, the VM and window processes, and in the guest, what it last reported
/// ([`summary_lines`]). The service rings it at [`LOG_MOMENTS`]
/// ([`crate::power::PowerHub::ring_on_memory_moments`]). Each line is written to the service's
/// log (standard error) after `build`. It runs on a thread of its own and sleeps between lines
/// until the bell rings or the stop comes, which ends it at once; with nothing reported it
/// never wakes.
pub fn log_memory(
    androids: &dyn UserAndroids,
    host: &dyn HostMemory,
    build: &str,
    stop: &Stop,
    moments: &crate::queue::Bell,
) {
    let _closing = stop.close_on_stop(moments.closer());
    let mut seen = 0;
    while moments.wait(&mut seen) {
        for line in summary_lines(androids, host) {
            eprintln!("{build}: {line}");
        }
    }
}

/// Kernel command line settings that keep what the guest kernel of `arch` sets aside at boot
/// small, the same on every host. Each is memory the guest never gets back while it runs.
/// - The bounce buffer (swiotlb) for devices that cannot reach all of memory, which the kernel
///   makes whenever memory may reach past 4 GiB (a hot-add range makes that true), 64 MiB by
///   default. No device of the VMs bounces: VMBus on Hyper-V and virtio under crosvm and
///   Apple's Virtualization framework reach all of memory. An x86_64 guest makes none
///   (`swiotlb=noforce`, 4 MiB less than before). An arm64 guest keeps 4 MiB
///   (`swiotlb=2048`, 2048 slabs of 2 KiB): its kernel lets small allocations skip the
///   128-byte cache line alignment only while a bounce buffer exists, so without one every
///   kmalloc would round up to 128 bytes, which costs more slab than the buffer.
/// - `kfence.sample_interval=0`: no KFENCE pool (2 MiB and its metadata) when the kernel has
///   KFENCE; nobody reads its reports in a user's VM.
/// - `dhash_entries`, `ihash_entries`, `thash_entries`, `uhash_entries`: the dentry, inode,
///   TCP and UDP hash tables sized for a desktop guest's few files and connections, not
///   scaled to its memory (about 8 MiB for 3 GiB, down to under 1 MiB).
/// - `slab_min_objects=1`: each slab cache gets the smallest slab that wastes at most a
///   sixteenth of itself, instead of one big enough for 16 objects (on 4 processors). A slab
///   is freed only when every object in it is, so caches of large objects kept many partly
///   used 32 KiB slabs: with no app open, task_struct and kmalloc-4k held 4.5 MiB beyond their
///   objects in 8-object slabs. In one-page slabs of one object they hold none.
/// - `loop.hw_queue_depth=32`: each loop device allocates its whole request pool when it is
///   made, used or not, and apexd keeps 64 of them. 32 requests instead of 128 take a 16 KiB
///   block instead of 64 KiB per device, about 3 MiB less in all.
pub fn guest_boot_memory_cmdline(arch: GuestArch) -> String {
    let swiotlb = match arch {
        GuestArch::X86_64 => "swiotlb=noforce",
        GuestArch::Arm64 => "swiotlb=2048",
    };
    format!("{swiotlb} {GUEST_BOOT_MEMORY_WORDS}")
}

/// The settings of [`guest_boot_memory_cmdline`] that are the same for every architecture.
const GUEST_BOOT_MEMORY_WORDS: &str = "kfence.sample_interval=0 \
     dhash_entries=65536 ihash_entries=32768 thash_entries=16384 uhash_entries=1024 \
     slab_min_objects=1 loop.hw_queue_depth=32";

/// The kernel command line word that has the guest compact its memory after each reclaim
/// and in the background (the image's `dsa-memory.rc` and `dsa-channeld.rc` read it as
/// `ro.boot.dsa.memory_compaction`).
pub const GUEST_COMPACTION_CMDLINE: &str = "androidboot.dsa.memory_compaction=on";

/// The command line words for free page reporting at `order` (a page order: 0 is every
/// 4 KiB page) on a host that faults guest memory in clusters of `fault_cluster_order`
/// (0 for a host that backs each page by itself).
///
/// Compaction is asked for only when the order is above 0. Free page reporting hands back
/// only whole free blocks of its order, so at 2 MiB (9) or 128 KiB (5) compaction is what
/// gathers scattered free pages into blocks the host can take. At order 0 every free page is
/// reported as it is, and compaction only moves memory: each page it copies lands in a free
/// page the host had taken back, which the host backs again before the page it left is
/// reported, so after each app closed the VM's memory rose for the length of a pass of the
/// whole guest before it fell.
///
/// With a fault cluster above 0 (Hyper-V's 64 KiB with small backing pages), the guest's
/// kernel takes the reported mark off the free pages that share a cluster with a reported
/// page it hands out, so they are reported again (`page_reporting.fault_cluster_order`, a
/// parameter of DSA's kernel). Without it the host backs them again with their neighbour and
/// the guest never offers them a second time.
///
/// Every pass waits [`PAGE_REPORTING_DELAY_MS`] (`page_reporting.delay_ms`, a parameter of
/// DSA's kernel) after the free that asked for it.
pub fn page_reporting_cmdline(order: u8, fault_cluster_order: u8) -> String {
    let mut words = format!("page_reporting.page_reporting_order={order}");
    if fault_cluster_order > 0 {
        words.push_str(&format!(
            " page_reporting.fault_cluster_order={fault_cluster_order}"
        ));
    }
    if order > 0 {
        words.push(' ');
        words.push_str(GUEST_COMPACTION_CMDLINE);
    }
    words.push_str(&format!(
        " page_reporting.delay_ms={PAGE_REPORTING_DELAY_MS}"
    ));
    words
}

/// How long the guest's free page reporting waits before each pass, in milliseconds.
///
/// With no wait, memory the guest frees and allocates again many times a second was reported
/// every time, taken back by the host and faulted in again: a 4K video frees and allocates its
/// pictures (11 MiB each, 30 a second, about 330 MiB a second) and on the owner's PC the guest
/// reported 20 GiB a minute while one played and 6 GiB a minute after, 197 GB since boot taken
/// back in again with a neighbour. A pass reports only what is free when it runs, so with one a
/// second at most, a picture freed and allocated again between two passes is never reported,
/// and what a pass can catch is bounded by what is free at that moment (a few pictures): some
/// 2 GiB a minute at the most for the same video, a tenth.
///
/// What stays free still goes back: each pass takes a sixteenth of each order's free blocks
/// (the kernel's budget), so a large free (an app closing, the idle reclaim's report of every
/// free page) reaches the host in about 16 passes, 16 s, where it took well under a second
/// without the wait and 32 s with upstream's two seconds. That is within the minute after an
/// app closes in which the VM's memory must fall.
pub const PAGE_REPORTING_DELAY_MS: u32 = 1000;

/// The least memory the host's own system keeps when the VM is sized to the host, in MiB.
pub const HOST_RESERVE_MIN_MB: u64 = 2048;

/// The least memory a VM is given, in MiB: Android does not boot in much less.
pub const VM_MEMORY_MIN_MB: u64 = 2048;

/// The memory the VM may grow to on a host with `host_total_mb` of RAM, in MiB, when the user
/// set no limit: all of it but what the host's own system keeps, a tenth of it and at least
/// [`HOST_RESERVE_MIN_MB`]. The VM holds only what the guest uses (deferred commit, free page
/// reporting), so a large maximum costs nothing while the guest does not use it.
pub fn automatic_vm_memory_mb(host_total_mb: u64) -> u64 {
    let reserve = HOST_RESERVE_MIN_MB.max(host_total_mb / 10);
    host_total_mb.saturating_sub(reserve).max(VM_MEMORY_MIN_MB)
}

/// The VM's memory, in MiB: the user's limit when they set one (`limit_mb` above 0), never
/// more than the host has, else [`automatic_vm_memory_mb`].
pub fn vm_memory_mb(host_total_mb: u64, limit_mb: u32) -> u64 {
    if limit_mb > 0 {
        u64::from(limit_mb)
            .min(host_total_mb.max(VM_MEMORY_MIN_MB))
            .max(VM_MEMORY_MIN_MB)
    } else {
        automatic_vm_memory_mb(host_total_mb)
    }
}

/// How far the VM may grow on a host with `host_total_mb` of RAM, in MiB, for a host whose
/// default is half its memory: the user's limit when they set one (`limit_mb` above 0), never
/// more than the host has, else half the host's memory, with no fixed ceiling. Either way the
/// VM starts small and holds only what [`MemoryGrowth`] gives it, so a large maximum costs
/// the host nothing until the guest needs it.
pub fn half_host_vm_memory_mb(host_total_mb: u64, limit_mb: u32) -> u64 {
    if limit_mb > 0 {
        vm_memory_mb(host_total_mb, limit_mb)
    } else {
        (host_total_mb / 2).max(VM_MEMORY_MIN_MB)
    }
}

/// How far a VM may grow, for a user without a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrowthCeiling {
    /// The computer's memory less what the host keeps ([`automatic_vm_memory_mb`]).
    HostLessReserve,
    /// Half the computer's memory ([`half_host_vm_memory_mb`]), for a host whose memory the
    /// GPU shares.
    HalfHost,
}

/// The memory a VM starts with and may grow to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryPlan {
    /// The size the VM starts with, in MiB.
    pub start_mb: u32,
    /// How far it may grow, in MiB; `None` when it keeps its start size.
    pub max_mb: Option<u64>,
}

/// The memory a VM starts with for a user whose limit is `limit_mb` (0 for automatic):
/// [`DEFAULT_MEMORY_MB`](crate::host_config::DEFAULT_MEMORY_MB), or the user's limit when it
/// is smaller. A limit is never taken below [`VM_MEMORY_MIN_MB`], which is above the default
/// start, so every VM starts at the default and a limit says only how far it grows.
///
/// The VM starts small because the guest kernel keeps its page records for all the memory
/// it has resident, about 1.6% of it, used or not: a VM made at the computer's size from the
/// start would cost some 460 MiB on a 32 GiB computer while idle. It grows from there while
/// the guest needs more (see [`growth_max_mb`]).
pub fn start_mb(limit_mb: u32) -> u32 {
    let default = crate::host_config::DEFAULT_MEMORY_MB;
    match limit_mb {
        0 => default,
        limit => limit.max(VM_MEMORY_MIN_MB as u32).min(default),
    }
}

/// How far a VM may grow while it runs, in MiB, for a user whose limit is `limit_mb` on a
/// computer with `total_mb` of memory: their limit, never more than the computer has, or with
/// no limit what `ceiling` says. `None` when the computer's memory cannot be read.
pub fn growth_max_mb(limit_mb: u32, total_mb: Option<u64>, ceiling: GrowthCeiling) -> Option<u64> {
    total_mb.map(|total_mb| match ceiling {
        GrowthCeiling::HostLessReserve => vm_memory_mb(total_mb, limit_mb),
        GrowthCeiling::HalfHost => half_host_vm_memory_mb(total_mb, limit_mb),
    })
}

/// How a user's VM is sized at one start: the configuration's `fixed_mb` when it names one,
/// which never grows; else a small start that grows as [`growth_max_mb`] says. A maximum that
/// is not above the start is no growth.
pub fn memory_plan(
    fixed_mb: Option<u32>,
    limit_mb: u32,
    total_mb: Option<u64>,
    ceiling: GrowthCeiling,
) -> MemoryPlan {
    if let Some(fixed) = fixed_mb {
        return MemoryPlan {
            start_mb: fixed,
            max_mb: None,
        };
    }
    let start_mb = start_mb(limit_mb);
    let max_mb =
        growth_max_mb(limit_mb, total_mb, ceiling).filter(|max| *max > u64::from(start_mb));
    MemoryPlan { start_mb, max_mb }
}

impl MemoryPlan {
    /// The most the VM may grow to, in MiB: its maximum, or its start size when it does not
    /// grow. Apps are shown this as the device's memory.
    pub fn grows_to_mb(&self) -> u64 {
        self.max_mb.unwrap_or(u64::from(self.start_mb))
    }

    /// The line the host logs when it sizes a VM for `user`, whose limit is `limit_mb`.
    pub fn describe(&self, user: &str, limit_mb: u32) -> String {
        format!(
            "memory: {user}'s Android starts with {} MiB and may grow to {} ({})",
            self.start_mb,
            self.max_mb
                .map_or("its start".to_string(), |mb| format!("{mb} MiB")),
            if limit_mb > 0 {
                format!("their limit {limit_mb} MiB")
            } else {
                "automatic".to_string()
            }
        )
    }
}

/// What the host logs when growing a VM's memory did not work, for the reason `why`, with the
/// size the VM started at when that is known. The VM keeps that size for the rest of its run.
/// The next start tries to grow again: the reason may be gone by then (a host short of memory
/// for a while), and a start that never grew would stay short of memory until the service
/// restarted.
pub fn growth_failed_line(why: &str, start_mb: Option<u64>) -> String {
    let kept = match start_mb {
        Some(mb) => format!("the {mb} MiB it started with"),
        None => "the memory it started with".to_string(),
    };
    format!("memory: the Android VM cannot grow on this computer ({why}); it keeps {kept}")
}

/// How much the guest has and how hard it works to find memory, as its control daemon reports
/// it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuestPressure {
    pub mem_total_kb: u64,
    pub mem_available_kb: u64,
    /// The share of the last 10 seconds some task waited for memory, in percent (PSI `some
    /// avg10`).
    pub stall_percent: f64,
}

impl GuestPressure {
    pub fn from_control(p: &control::GuestMemoryPressure) -> GuestPressure {
        GuestPressure {
            mem_total_kb: p.mem_total_kb,
            mem_available_kb: p.mem_available_kb,
            stall_percent: f64::from(p.stall_centipercent) / 100.0,
        }
    }

    fn used_mb(&self) -> u64 {
        self.mem_total_kb.saturating_sub(self.mem_available_kb) / 1024
    }
}

/// What the guest says it gave back, in KiB, by what gave it: the things its control daemon does
/// or sees that free its memory. Memory the host took out of its own RAM, and what the guest
/// read back of it, is the guest's throughout and never counts here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GivenBack {
    /// Its own reclaims and trims.
    pub reclaim_kb: u64,
    /// An app's processes that ended.
    pub app_exit_kb: u64,
    /// Apps woken in the background, paged back out to zram.
    pub pageout_kb: u64,
    /// zram's cold pages, written to its backing disk.
    pub writeback_kb: u64,
}

impl GivenBack {
    /// What one memory report says was given back: nothing for a report sent for another reason
    /// (a stall, its end, the daemon starting), whatever its numbers, and for one this host does not know.
    pub fn from_control(p: &control::GuestMemoryPressure) -> GivenBack {
        use control::MemoryReportReason as Reason;
        let mut given = GivenBack::default();
        match Reason::try_from(p.reason) {
            Ok(Reason::Reclaim) => given.reclaim_kb = p.given_back_kb,
            Ok(Reason::AppExit) => given.app_exit_kb = p.given_back_kb,
            Ok(Reason::Pageout) => given.pageout_kb = p.given_back_kb,
            Ok(Reason::Writeback) => given.writeback_kb = p.given_back_kb,
            _ => {}
        }
        given
    }

    /// Whether nothing was given back.
    pub fn is_empty(&self) -> bool {
        *self == GivenBack::default()
    }

    /// Adds what another report says was given back.
    pub fn add(&mut self, other: GivenBack) {
        for (kb, more) in [
            (&mut self.reclaim_kb, other.reclaim_kb),
            (&mut self.app_exit_kb, other.app_exit_kb),
            (&mut self.pageout_kb, other.pageout_kb),
            (&mut self.writeback_kb, other.writeback_kb),
        ] {
            *kb = kb.saturating_add(more);
        }
    }
}

/// By what, and how much: `reclaim 634 MiB, pageout 7 MiB`.
impl std::fmt::Display for GivenBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut separator = "";
        for (what, kb) in [
            ("reclaim", self.reclaim_kb),
            ("ended apps", self.app_exit_kb),
            ("pageout", self.pageout_kb),
            ("zram writeback", self.writeback_kb),
        ] {
            if kb == 0 {
                continue;
            }
            if kb < 1024 {
                write!(f, "{separator}{what} {kb} KiB")?;
            } else {
                write!(f, "{separator}{what} {} MiB", mib(kb))?;
            }
            separator = ", ";
        }
        Ok(())
    }
}

/// What [`MemoryGrowth`] asks the platform to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrowthAction {
    /// Set the VM's memory to this many MiB: more is hot-added, less is ballooned out.
    Resize(u64),
    /// The memory added last did not reach the guest: stop growing, for the reason given.
    GiveUp(String),
    /// The guest is short but its tasks do not wait on memory, so the VM keeps its size. Only
    /// to be logged: the line says why, with the guest's numbers. Given at the start of a short
    /// stretch (not twice within a minute) and every five minutes while it lasts.
    Wait(String),
}

/// Why [`MemoryGrowth`] grew the VM, for the line the host logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrowthReason {
    /// The guest's tasks waited on memory for 10% of the last 10 seconds or more.
    Stalled,
    /// The guest had less than `floor_mb` available: it is nearly out.
    NearlyOut { floor_mb: u64 },
    /// The guest was short, with its tasks waiting on memory 5% of the time or more, on every
    /// report for `secs` seconds.
    Sustained { secs: u64 },
}

impl std::fmt::Display for GrowthReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GrowthReason::Stalled => write!(
                f,
                "its tasks waited on memory {GROW_STALL_PERCENT:.0}% of the time or more"
            ),
            GrowthReason::NearlyOut { floor_mb } => {
                write!(
                    f,
                    "it is nearly out of memory, under {floor_mb} MiB available"
                )
            }
            GrowthReason::Sustained { secs } => write!(
                f,
                "it stayed short with its tasks waiting on memory {STRAIN_STALL_PERCENT:.0}% of \
                 the time or more for {secs} s"
            ),
        }
    }
}

/// Grows the VM's memory when the guest runs short and gives it back when the guest no longer
/// needs it, between a small base and a large maximum.
///
/// A VM made at its maximum size from the start costs the host the kernel's page records for
/// all of it, used or not, about 1.6% of the maximum. Starting at the base and adding memory
/// while running costs that only for memory actually added, and the guest still has no fixed
/// ceiling below the maximum.
///
/// - Grow only for a need that reclaim and zram do not absorb. Memory added once costs the
///   guest its page records (16 MiB a GiB) for as long as it runs, even after it has been
///   ballooned back to the host: Hyper-V has no hot-remove, and the balloon takes single pages,
///   not whole blocks the guest could take offline. So the VM grows when the guest's tasks
///   stall on memory for 10% of the time, when it is nearly out (available under a sixteenth
///   of its total, at least 128 MiB), or when it stays short (available under a fifth of its
///   total, at least 512 MiB) with its tasks stalled 5% of the time or more on every report for
///   30 seconds. Short without stalls is not a need: the kernel takes page cache and moves cold
///   app memory to zram, and its tasks do not wait for it. Android's boot is that: the
///   framework raises the kernel's free memory watermarks for its display (192 MiB for a
///   4096x4096 one, twice over for the high watermark the available count leaves out), which
///   alone took about 390 MiB off the available memory of a 1.5 GiB guest at second 30 with
///   nothing stalled, and the VM grew 1536 MiB in its first 45 seconds for an Android that used
///   under 500 MiB ten minutes later.
/// - A growth goes to what the guest uses plus [`headroom_mb`], the same size a shrink would
///   leave, and by at least 512 MiB, up to the maximum, at most every 5 seconds: a step of
///   half the current size took a guest with 2560 MiB and 500 MiB available to 3840 MiB, where
///   3072 MiB was enough.
/// - Shrink on the first report that finds the guest not short, once 5 seconds have passed
///   since the last change: to what it uses plus [`headroom_mb`], never below the base. Memory
///   the guest no longer needs goes back at once; the headroom, and growing and shrinking to
///   the same size, keep it from swinging.
/// - If memory added does not show in the guest's total within 30 seconds, give up growing:
///   the platform or the guest cannot hot-add.
/// - A resize the platform refuses or that times out ([`MemoryGrowth::refused`]) leaves the VM
///   at the size before it and is tried again, in steps half the size of the one that failed
///   (down to 128 MiB), after a wait that doubles with each failure in a row (5 seconds up to
///   5 minutes). A failure never stops later resizes: taking 1.5 GiB back in one request timed
///   out in Hyper-V while the guest still held the pages, and the VM then kept the memory for
///   the rest of the session. Each resize that goes through ([`MemoryGrowth::applied`]) ends
///   the wait and lets the steps double back toward their full size.
#[derive(Debug, Clone)]
pub struct MemoryGrowth {
    base_mb: u64,
    max_mb: u64,
    current_mb: u64,
    last_change: Option<Instant>,
    /// The guest total before the last growth, and when it was asked for.
    awaiting: Option<(u64, Instant)>,
    stopped: bool,
    /// The size before the last resize asked for, while the platform has not answered it.
    previous_mb: Option<u64>,
    /// The most one growth or one shrink may change, after a resize of that kind failed.
    grow_limit_mb: Option<u64>,
    shrink_limit_mb: Option<u64>,
    /// Where a shrink that goes back in steps is headed.
    shrink_goal_mb: Option<u64>,
    /// Resizes that failed in a row, and when the next may be tried.
    failures: u32,
    retry_at: Option<Instant>,
    /// Since when every report has found the guest short with its tasks stalled
    /// [`STRAIN_STALL_PERCENT`] or more, and when the last report came.
    strained_since: Option<Instant>,
    last_report: Option<Instant>,
    /// Why the last growth was asked for.
    last_reason: Option<GrowthReason>,
    /// Whether the last report found the guest short, and when a [`GrowthAction::Wait`] was
    /// last given.
    holding: bool,
    told_wait: Option<Instant>,
}

/// Memory is added and removed in steps of this, in MiB, the guest's memory block size.
const GROWTH_GRANULE_MB: u64 = 128;
/// The least one growth adds, in MiB: a guest short of memory gets at least this much more.
const GROW_STEP_MIN_MB: u64 = 512;
/// Tasks stalled on memory this share of the last 10 s or more grow the VM at once.
const GROW_STALL_PERCENT: f64 = 10.0;
/// The stall at which the guest's own daemon counts itself under pressure; held this long
/// ([`STRAIN_SUSTAIN`]) while the guest is short, it grows the VM.
const STRAIN_STALL_PERCENT: f64 = 5.0;
const STRAIN_SUSTAIN: Duration = Duration::from_secs(30);
/// A short guest reports every 2 s; a longer silence starts the count of [`STRAIN_SUSTAIN`]
/// again, since nothing is known of the time between.
const STRAIN_REPORT_GAP: Duration = Duration::from_secs(10);
/// Available memory under a sixteenth of the guest's total, and at least this, is nearly out.
const NEARLY_OUT_MIN_MB: u64 = 128;
/// A [`GrowthAction::Wait`] is given at most once a minute at the start of a short stretch,
/// and again every five minutes while the stretch lasts.
const WAIT_TELL_STRETCH: Duration = Duration::from_secs(60);
const WAIT_TELL_REPEAT: Duration = Duration::from_secs(5 * 60);
const GROW_COOLDOWN: Duration = Duration::from_secs(5);
const SHRINK_COOLDOWN: Duration = Duration::from_secs(5);
const HOT_ADD_DEADLINE: Duration = Duration::from_secs(30);
/// The wait before the first retry of a failed resize; it doubles with each failure in a row.
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_MOST: Duration = Duration::from_secs(5 * 60);

/// The memory the VM keeps beyond what the guest uses, in MiB, when it grows or shrinks: a
/// third of the use, at least 768 MiB, which is more than the 512 MiB below which the guest
/// counts as short, so a VM just resized is not short at once. Half the use and at least
/// 1 GiB, as before, kept a guest that started at 2 GiB and used 1.1 GiB at 2.2 GiB, and one
/// that used 1.6 GiB at 2.7 GiB, after the need had passed.
pub fn headroom_mb(used_mb: u64) -> u64 {
    (used_mb / 3).max(768)
}

fn round_up_mb(mb: u64) -> u64 {
    mb.div_ceil(GROWTH_GRANULE_MB) * GROWTH_GRANULE_MB
}

impl MemoryGrowth {
    /// A VM that starts at `base_mb` and may grow to `max_mb`.
    pub fn new(base_mb: u64, max_mb: u64) -> MemoryGrowth {
        MemoryGrowth {
            base_mb,
            max_mb: max_mb.max(base_mb),
            current_mb: base_mb,
            last_change: None,
            awaiting: None,
            stopped: false,
            previous_mb: None,
            grow_limit_mb: None,
            shrink_limit_mb: None,
            shrink_goal_mb: None,
            failures: 0,
            retry_at: None,
            strained_since: None,
            last_report: None,
            last_reason: None,
            holding: false,
            told_wait: None,
        }
    }

    /// Why the last growth asked for was asked for; `None` before any.
    pub fn last_reason(&self) -> Option<GrowthReason> {
        self.last_reason
    }

    /// The size the VM was last set to, in MiB.
    pub fn current_mb(&self) -> u64 {
        self.current_mb
    }

    /// Whether growing was given up.
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Takes in a pressure report and says what to do now, if anything.
    pub fn on_pressure(&mut self, p: &GuestPressure, now: Instant) -> Option<GrowthAction> {
        if self.stopped {
            return None;
        }
        // One resize at a time: the platform has not answered the last one yet.
        if self.in_flight() {
            return None;
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return None;
        }
        let total_mb = p.mem_total_kb / 1024;
        if let Some((before_mb, asked)) = self.awaiting {
            if total_mb > before_mb {
                self.awaiting = None;
            } else if now.saturating_duration_since(asked) >= HOT_ADD_DEADLINE {
                self.stopped = true;
                self.current_mb = self.current_mb.min(before_mb.max(self.base_mb));
                return Some(GrowthAction::GiveUp(format!(
                    "the guest's memory stayed at {total_mb} MiB {} s after more was added",
                    HOT_ADD_DEADLINE.as_secs()
                )));
            } else {
                return None;
            }
        }
        let available_mb = p.mem_available_kb / 1024;
        let short = available_mb < (total_mb / 5).max(512);
        let stalled = p.stall_percent >= GROW_STALL_PERCENT;
        let nearly_out_mb = (total_mb / 16).max(NEARLY_OUT_MIN_MB);
        // Short and stalling on every report, without a silence between them: how long for.
        let silent = self
            .last_report
            .is_some_and(|at| now.saturating_duration_since(at) > STRAIN_REPORT_GAP);
        self.last_report = Some(now);
        if short && p.stall_percent >= STRAIN_STALL_PERCENT {
            if silent || self.strained_since.is_none() {
                self.strained_since = Some(now);
            }
        } else {
            self.strained_since = None;
        }
        let strained_for = self
            .strained_since
            .map(|since| now.saturating_duration_since(since));
        let reason = if stalled {
            Some(GrowthReason::Stalled)
        } else if available_mb < nearly_out_mb {
            Some(GrowthReason::NearlyOut {
                floor_mb: nearly_out_mb,
            })
        } else if strained_for.is_some_and(|d| d >= STRAIN_SUSTAIN) {
            Some(GrowthReason::Sustained {
                secs: STRAIN_SUSTAIN.as_secs(),
            })
        } else {
            None
        };
        let since_change = |cooldown| {
            self.last_change
                .is_none_or(|at| now.saturating_duration_since(at) >= cooldown)
        };
        if let Some(reason) = reason {
            self.holding = true;
            if self.current_mb >= self.max_mb || !since_change(GROW_COOLDOWN) {
                return None;
            }
            let used_mb = p.used_mb();
            let wanted =
                round_up_mb(used_mb + headroom_mb(used_mb)).max(self.current_mb + GROW_STEP_MIN_MB);
            let mut step = wanted - self.current_mb;
            if let Some(limit) = self.grow_limit_mb {
                step = step.min(limit);
            }
            let target = round_up_mb(self.current_mb + step).min(self.max_mb);
            self.awaiting = Some((total_mb, now));
            self.shrink_goal_mb = None;
            // The next growth for a sustained need waits out its own stretch.
            self.strained_since = None;
            self.last_reason = Some(reason);
            return Some(self.resize(target, now));
        }
        if short {
            // Reclaim and zram take it: the VM keeps its size, and the log says so once for
            // the stretch and every five minutes while it lasts.
            let new_stretch = !self.holding;
            self.holding = true;
            if self.current_mb >= self.max_mb {
                return None;
            }
            let since_told = self.told_wait.map(|at| now.saturating_duration_since(at));
            let tell = match since_told {
                None => true,
                Some(d) if new_stretch => d >= WAIT_TELL_STRETCH,
                Some(d) => d >= WAIT_TELL_REPEAT,
            };
            if !tell {
                return None;
            }
            self.told_wait = Some(now);
            return Some(GrowthAction::Wait(format!(
                "memory: Android is short of memory ({available_mb} MiB available of \
                 {total_mb} MiB, {:.1}% stalled) but its tasks hardly wait on it: reclaim and \
                 zram take it, and the VM stays at {} MiB until they stall \
                 {GROW_STALL_PERCENT:.0}% of the time, or {STRAIN_STALL_PERCENT:.0}% for \
                 {} s, or under {nearly_out_mb} MiB is available",
                p.stall_percent,
                self.current_mb,
                STRAIN_SUSTAIN.as_secs()
            )));
        }
        self.holding = false;
        if self.current_mb <= self.base_mb
            || p.stall_percent >= 1.0
            || !since_change(SHRINK_COOLDOWN)
        {
            return None;
        }
        let used_mb = p.used_mb();
        let want = round_up_mb(used_mb + headroom_mb(used_mb)).max(self.base_mb);
        // Not worth a balloon for less than half a gibibyte, unless it is the rest of a shrink
        // that goes back in steps.
        let resuming = self.shrink_goal_mb.is_some();
        if want >= self.current_mb || (!resuming && want + 512 > self.current_mb) {
            self.shrink_goal_mb = None;
            return None;
        }
        // After a shrink failed, the memory goes back in smaller steps.
        let target = match self.shrink_limit_mb {
            Some(limit) => want.max(self.current_mb.saturating_sub(limit)),
            None => want,
        };
        self.shrink_goal_mb = (target > want).then_some(want);
        Some(self.resize(target, now))
    }

    fn resize(&mut self, mb: u64, now: Instant) -> GrowthAction {
        self.previous_mb = Some(self.current_mb);
        self.current_mb = mb;
        self.last_change = Some(now);
        GrowthAction::Resize(mb)
    }

    /// The platform set the VM to the size the last [`GrowthAction::Resize`] asked for. Later
    /// resizes need not wait, and a step that was cut down after a failure doubles again.
    pub fn applied(&mut self) {
        self.previous_mb = None;
        self.failures = 0;
        self.retry_at = None;
        let double = |limit: Option<u64>| limit.and_then(|mb| mb.checked_mul(2));
        self.grow_limit_mb = double(self.grow_limit_mb);
        self.shrink_limit_mb = double(self.shrink_limit_mb);
    }

    /// The platform refused the last resize, or it did not finish in time, at `now`. The VM
    /// counts as still at the size before it. The next resize of that kind is at most half as
    /// large, down to 128 MiB, and nothing is asked for until the retry wait has passed.
    pub fn refused(&mut self, now: Instant) {
        let Some(previous_mb) = self.previous_mb.take() else {
            return;
        };
        let failed_mb = self.current_mb.abs_diff(previous_mb);
        let half = round_up_mb((failed_mb / 2).max(GROWTH_GRANULE_MB));
        if self.current_mb > previous_mb {
            self.grow_limit_mb = Some(half);
            self.awaiting = None;
        } else {
            self.shrink_limit_mb = Some(half);
            // The rest still goes back, in the smaller steps.
            self.shrink_goal_mb = Some(self.current_mb);
        }
        self.current_mb = previous_mb;
        self.failures = self.failures.saturating_add(1);
        let wait = RETRY_FIRST
            .saturating_mul(1 << self.failures.saturating_sub(1).min(16))
            .min(RETRY_MOST);
        self.retry_at = Some(now + wait);
    }

    /// Whether the last [`GrowthAction::Resize`] has not been answered yet
    /// ([`MemoryGrowth::applied`] or [`MemoryGrowth::refused`]). No other resize is asked for
    /// meanwhile.
    pub fn in_flight(&self) -> bool {
        self.previous_mb.is_some()
    }

    /// How long until a resize may be tried again after a failure, if one is being waited out.
    pub fn retry_in(&self, now: Instant) -> Option<Duration> {
        self.retry_at
            .map(|at| at.saturating_duration_since(now))
            .filter(|wait| !wait.is_zero())
    }
}

/// What a host process holds, in KiB, as far as the platform can tell; `None` where it
/// cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeldMemory {
    /// Resident in RAM.
    pub working_set_kb: Option<u64>,
    /// Committed to the process alone, resident or not.
    pub private_kb: Option<u64>,
    /// The GPU's own memory the process uses.
    pub gpu_local_kb: Option<u64>,
    /// System memory the GPU maps for the process.
    pub gpu_non_local_kb: Option<u64>,
}

/// The log line a give-back writes: what the process held before it and holds after, in
/// MiB, with `?` for what could not be read.
pub fn held_line(before: &HeldMemory, after: &HeldMemory) -> String {
    let show = |kb: Option<u64>| kb.map_or("?".to_string(), |kb| mib(kb).to_string());
    let part = |b: Option<u64>, a: Option<u64>| format!("{} -> {} MiB", show(b), show(a));
    format!(
        "working set {}, private {}, GPU memory {}, GPU-mapped system memory {}",
        part(before.working_set_kb, after.working_set_kb),
        part(before.private_kb, after.private_kb),
        part(before.gpu_local_kb, after.gpu_local_kb),
        part(before.gpu_non_local_kb, after.gpu_non_local_kb),
    )
}

/// What the graphics renderer holds, as it counts it: its live GPU allocations by kind, in
/// KiB, and how many guest processes are connected to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RendererMemory {
    /// Memory only the GPU sees: the guest's images and buffers, and the color buffers
    /// behind every gralloc buffer.
    pub device_local_kb: u64,
    pub device_local_count: u32,
    /// Memory the host's CPU maps: what the guest's host-visible memory is copied into.
    pub host_visible_kb: u64,
    pub host_visible_count: u32,
    /// Memory imported from another graphics API: the task windows' textures.
    pub imported_kb: u64,
    pub imported_count: u32,
    pub largest_kb: u64,
    /// Guest processes with an open connection to the renderer. Each keeps its own
    /// allocations until it exits.
    pub guest_processes: i32,
}

/// Where a host process's committed (private) memory goes, by owner, in KiB, as far as the
/// platform can tell; `None` where it cannot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommittedMemory {
    /// All committed private memory, from the platform's counters.
    pub private_kb: Option<u64>,
    /// Committed private pages found by walking the address space.
    pub walked_private_kb: u64,
    /// Of those: the process's default heap, which the process's own allocations use.
    pub process_heap_kb: u64,
    /// Of those: every other heap (drivers' and libraries' own), and how many there are.
    pub other_heaps_kb: u64,
    pub other_heaps: u32,
    /// Of those: write-combined or uncached pages, which only GPU drivers map.
    pub gpu_mapped_kb: u64,
    /// Of those: the rest, allocated straight from the system (drivers, thread stacks).
    pub direct_kb: u64,
    /// The largest private allocations of any owner (heap segments included), largest first:
    /// a driver's pool shows up here by its size.
    pub largest_private_kb: Vec<u64>,
    /// What the process's own allocator has handed out and not freed.
    pub own_live_kb: Option<u64>,
    pub gpu_local_kb: Option<u64>,
    pub gpu_non_local_kb: Option<u64>,
    /// What the default heap has handed out and what it keeps free but committed, where the
    /// platform says.
    pub process_heap_use: Option<HeapUse>,
}

/// What one heap holds, in KiB: what it has handed out (to the process's own allocator and to
/// every library that allocates from the same heap) and the free memory it keeps committed for
/// the next allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeapUse {
    pub busy_kb: u64,
    pub free_kb: u64,
}

/// The part of a log line that says whose a default heap's memory is: the process's own
/// allocations (`own_kb`, when its allocator counts them), the rest of what is handed out
/// (the system libraries and drivers loaded in the process, which allocate from the same
/// heap), and the free memory kept committed. `None` when the heap's use is not known.
pub fn heap_use_part(own_kb: Option<u64>, heap: Option<&HeapUse>) -> Option<String> {
    let heap = heap?;
    let others = own_kb.map_or("?".to_string(), |own| {
        mib(heap.busy_kb.saturating_sub(own)).to_string()
    });
    Some(format!(
        "handed out {}, of which {} to the libraries and drivers in the process; free but kept \
         committed {}",
        mib(heap.busy_kb),
        others,
        mib(heap.free_kb)
    ))
}

/// A host process's committed memory split finer than [`CommittedMemory`], for a process whose
/// memory at rest nobody has broken down yet (the graphics renderer's), in KiB: what its thread
/// stacks hold, and what the modules it loaded (the graphics driver above all) keep in the
/// writable parts of their images, which the commit counts as the process's own.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FloorMemory {
    /// All committed private memory, from the platform's counters.
    pub private_kb: Option<u64>,
    /// Committed private pages found by walking the address space.
    pub walked_private_kb: u64,
    /// Of those: the default heap, where the process's own allocations and most libraries' go.
    pub process_heap_kb: u64,
    /// How many other heaps there are (their pages are among what was allocated directly).
    pub other_heaps: u32,
    /// Of those: write-combined or uncached pages, which only GPU drivers map.
    pub gpu_mapped_kb: u64,
    /// Of those: thread stacks, and how many threads have one.
    pub stacks_kb: u64,
    pub stacks: u32,
    /// Of those: the rest, allocated straight from the system.
    pub direct_kb: u64,
    /// The largest private allocations that are not stacks, largest first.
    pub largest_private_kb: Vec<u64>,
    /// Committed writable pages of loaded modules' images (their data, and the copy-on-write
    /// pages the system charges as the process's), and the modules that hold the most, by file
    /// name, largest first.
    pub module_data_kb: u64,
    pub largest_modules: Vec<(String, u64)>,
    /// What the default heap has handed out and keeps free but committed, where the platform
    /// says.
    pub process_heap_use: Option<HeapUse>,
}

/// The part of a log line that breaks `f` down by owner, in MiB.
pub fn floor_line(f: &FloorMemory) -> String {
    let walked = f.process_heap_use.as_ref().map_or(String::new(), |heap| {
        format!(
            " (handed out {}, free but kept committed {})",
            mib(heap.busy_kb),
            mib(heap.free_kb)
        )
    });
    let tenths = |kb: u64| format!("{:.1}", kb as f64 / 1024.0);
    let largest: Vec<String> = f.largest_private_kb.iter().map(|kb| tenths(*kb)).collect();
    let modules: Vec<String> = f
        .largest_modules
        .iter()
        .map(|(name, kb)| format!("{name} {}", tenths(*kb)))
        .collect();
    format!(
        "private {} MiB ({} found in private pages); default heap {}{walked}; {} other heaps \
         among what was allocated directly; GPU-mapped {}; thread stacks {} in {}; allocated \
         directly {} (largest allocations {} MiB); module data {} ({} MiB)",
        f.private_kb
            .map_or("?".to_string(), |kb| mib(kb).to_string()),
        mib(f.walked_private_kb),
        mib(f.process_heap_kb),
        f.other_heaps,
        mib(f.gpu_mapped_kb),
        mib(f.stacks_kb),
        f.stacks,
        mib(f.direct_kb),
        if largest.is_empty() {
            "none".to_string()
        } else {
            largest.join(", ")
        },
        mib(f.module_data_kb),
        if modules.is_empty() {
            "none".to_string()
        } else {
            modules.join(", ")
        },
    )
}

/// The log line that breaks a host process's committed memory down by owner, in MiB.
pub fn committed_line(c: &CommittedMemory) -> String {
    let show = |kb: Option<u64>| kb.map_or("?".to_string(), |kb| mib(kb).to_string());
    let largest: Vec<String> = c
        .largest_private_kb
        .iter()
        .map(|kb| format!("{:.1}", *kb as f64 / 1024.0))
        .collect();
    let walked = heap_use_part(c.own_live_kb, c.process_heap_use.as_ref())
        .map_or(String::new(), |part| format!("; {part}"));
    let mut line = format!(
        "committed memory by owner: private {} MiB ({} found); default heap {} (the window \
         manager's own allocations {}{walked}); {} other heaps {}; GPU-mapped {}; allocated \
         directly {} (largest allocations {} MiB)",
        show(c.private_kb),
        mib(c.walked_private_kb),
        mib(c.process_heap_kb),
        show(c.own_live_kb),
        c.other_heaps,
        mib(c.other_heaps_kb),
        mib(c.gpu_mapped_kb),
        mib(c.direct_kb),
        if largest.is_empty() {
            "none".to_string()
        } else {
            largest.join(", ")
        },
    );
    line.push_str(&format!(
        "; GPU memory {} MiB, GPU-mapped system memory {} MiB",
        show(c.gpu_local_kb),
        show(c.gpu_non_local_kb)
    ));
    line
}

/// What the GPU's own counters say one process uses, in KiB: on Windows the `GPU Process
/// Memory` performance counters, which count every allocation the process's GPU devices
/// made, whatever the graphics API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GpuProcessMemory {
    /// System memory the GPU uses for the process (Windows: `Shared Usage`).
    pub shared_kb: u64,
    /// The GPU's own memory the process uses (Windows: `Dedicated Usage`). An integrated GPU
    /// has little or none of its own, and its allocations are shared system memory.
    pub dedicated_kb: u64,
}

/// One process for [`gpu_process_memory_line`]: what it is, its private commit, and what the
/// GPU's counters say it uses; `None` for what could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuMemoryOf<'a> {
    pub name: &'a str,
    pub pid: u32,
    pub private_kb: Option<u64>,
    pub gpu: Option<GpuProcessMemory>,
}

/// The log line that puts the GPU's own count of each process beside its private commit, in
/// MiB. A GPU allocation the driver keeps outside the process's address space is in the GPU
/// counters and not in the private commit; on an integrated GPU it is system memory all the
/// same, so a shared usage much larger than what the process maps write-combined says how
/// much of the host's memory the private totals leave out.
pub fn gpu_process_memory_line(processes: &[GpuMemoryOf]) -> String {
    let show = |kb: Option<u64>| kb.map_or("?".to_string(), |kb| mib(kb).to_string());
    let parts: Vec<String> = processes
        .iter()
        .map(|p| {
            format!(
                "{} pid {}: private {} MiB, GPU shared {} MiB, GPU dedicated {} MiB",
                p.name,
                p.pid,
                show(p.private_kb),
                show(p.gpu.map(|g| g.shared_kb)),
                show(p.gpu.map(|g| g.dedicated_kb)),
            )
        })
        .collect();
    format!(
        "GPU memory beside the private commit (the GPU's own counters; private commit may leave \
         GPU-only memory out): {}",
        if parts.is_empty() {
            "no process".to_string()
        } else {
            parts.join("; ")
        }
    )
}

/// How long the window manager waits after the last task window closed before it gives back
/// the memory it is not using: not at all. Memory no window uses goes back on the trim's next
/// look, which the close of the last window wakes; pages touched again come back from the standby
/// list on their own.
pub const IDLE_TRIM_DELAY: Duration = Duration::ZERO;

/// Decides when a host process that serves task windows (the window manager) should give
/// back the memory it is not using: once each time no task window is shown any more, and
/// again only when something makes more memory free to give or wanted back: the process let go
/// of something ([`let_go`](Self::let_go): a task window closed, a window's swapchain or frame
/// texture went or shrank, a video decoder closed, a widget gone), or the host runs short of
/// memory ([`memory_low`](Self::memory_low)). With windows shown the same holds: besides the
/// one-time give-backs of a window's start ([`settled_due`](Self::settled_due)) and of a still
/// screen ([`quiet_due`](Self::quiet_due)), memory goes back only on those events.
///
/// While windows are open its memory is in use (the renderer, each task's frames); once the
/// last one closes, most of it is not, but the system takes it back only under pressure, so
/// the process shows it as its own until then. Giving it back when idle is what makes the
/// host's memory for an idle Android small. It is not given back again on a timer, with
/// windows shown or not: memory becomes free to give back only when something lets it go, and
/// each of those says so. A timer would wake the process while nothing changed and give back
/// pages the next event faults back in (on the owner's PC each five-minute round gave back
/// 13 MiB of working set and no commit), and a host short of memory says so
/// ([`memory_low`](Self::memory_low)).
#[derive(Debug, Clone)]
pub struct IdleTrim {
    delay: Duration,
    open: BTreeSet<i32>,
    /// No open window is shown: they are all minimized, and the guest dozes.
    all_hidden: bool,
    idle_since: Option<Instant>,
    trimmed: bool,
    /// The host said it runs short of memory, and no give-back has answered it yet.
    low: bool,
    /// The current quiet stretch (windows shown, no new frame) has had its trim.
    quiet_trimmed: bool,
    /// When the process last let go of something (a task window, a swapchain, a video
    /// decoder), not yet followed by a give-back.
    let_go_at: Option<Instant>,
    /// When a window last opened or the windows were last shown again, and whether that start
    /// has had its give-back ([`settled_due`](Self::settled_due)).
    shown_since: Option<Instant>,
    settled_trimmed: bool,
}

/// How long after a window opened (or the windows were shown again) the window manager and the
/// renderer give back what its start touched and no longer uses.
///
/// A window's start touches far more than its frames need afterwards: the splash and its
/// swapchain, the first frames' buffers made and remade, the renderer's new Vulkan device for
/// the app and the pipelines its driver compiles, the window manager's Direct3D device made
/// again. Before, those pages stayed in both processes' working sets for as long as the window
/// was shown (FLO: 55 MiB in the window manager and 88 MiB in the renderer, against 13 and 21
/// with no window). Twenty seconds is past an app's start on the owner's PC (FLO's first frame
/// came at 2 s, its slow frames ended by 5 s) and well before anyone measures a window.
pub const SETTLED_TRIM_DELAY: Duration = Duration::from_secs(20);

/// How long shown windows must go without a new frame before the window manager gives back the
/// GPU driver's spare memory. An app that shows a still screen draws nothing; one that is
/// animating never reaches it, so nothing it renders waits for memory the driver let go.
pub const QUIET_TRIM_DELAY: Duration = Duration::from_secs(5);

/// How long after the process let go of something large (the last video decoder closed) it
/// gives back the free memory that left behind. A few seconds, so a video that ends and the
/// next one that opens at once (autoplay, a change of quality) do not trim between them;
/// short enough that the memory is back before anyone looks.
pub const LET_GO_TRIM_DELAY: Duration = Duration::from_secs(5);

impl IdleTrim {
    /// Starts idle, as at start-up, when no window is open yet.
    pub fn new(delay: Duration, now: Instant) -> IdleTrim {
        IdleTrim {
            delay,
            open: BTreeSet::new(),
            all_hidden: false,
            idle_since: Some(now),
            trimmed: false,
            low: false,
            quiet_trimmed: false,
            let_go_at: None,
            shown_since: None,
            settled_trimmed: false,
        }
    }

    /// A window opened, or the windows were shown again: its start runs from `now`.
    fn window_came(&mut self, now: Instant) {
        self.shown_since = Some(now);
        self.settled_trimmed = false;
    }

    /// Whether to give back what the start of the windows shown left behind, now: once,
    /// [`SETTLED_TRIM_DELAY`] after a window opened or the windows were shown again, while they
    /// are shown. The working set goes too: what the windows touch on every frame comes back
    /// on the next one, from the standby list, and what only their start touched stays out.
    pub fn settled_due(&mut self, now: Instant) -> bool {
        let shown = !self.open.is_empty() && !self.all_hidden;
        if !shown || self.settled_trimmed {
            return false;
        }
        let due = self
            .shown_since
            .is_some_and(|since| now.saturating_duration_since(since) >= SETTLED_TRIM_DELAY);
        if due {
            self.settled_trimmed = true;
        }
        due
    }

    /// Takes in that the process let go of something: a task window's swapchains or frame
    /// texture (the window closed or was minimized, or they were made again smaller), a video
    /// decoder, or a widget's window and its images once the widget was removed. Their memory
    /// goes back to the heaps and the GPU driver, which keep it committed for the next
    /// allocation, so it stays the process's until a give-back ([`spare_due`](Self::spare_due))
    /// returns it, [`LET_GO_TRIM_DELAY`] after the last of a burst of them.
    pub fn let_go(&mut self, now: Instant) {
        self.let_go_at = Some(now);
    }

    /// Takes in that the host runs short of memory (on Windows, its low-memory resource
    /// notification): what the process touched since its last give-back goes back at the next
    /// look, with windows shown or not.
    pub fn memory_low(&mut self) {
        self.low = true;
    }

    /// Whether to give back the heaps' free memory and the GPU driver's spare memory now
    /// while windows may be shown (the working set stays, so shown windows lose nothing):
    /// [`LET_GO_TRIM_DELAY`] after the process let go of something, and when the host runs
    /// short of memory. Never because time passed: windows that keep drawing free nothing a
    /// give-back could return until something lets go, which says so. With no window shown the
    /// idle give-back ([`due`](Self::due)) covers the low memory, and the let-go when it has
    /// not run yet.
    pub fn spare_due(&mut self, now: Instant) -> bool {
        let shown = !self.open.is_empty() && !self.all_hidden;
        let let_go = self
            .let_go_at
            .is_some_and(|at| now.saturating_duration_since(at) >= LET_GO_TRIM_DELAY);
        if !shown {
            if !let_go {
                return false;
            }
            self.let_go_at = None;
            // Once the idle give-back has run it does not run again by itself, so the memory
            // let go since goes back now; before it has run, it takes it.
            return self.trimmed;
        }
        if let_go || self.low {
            self.let_go_at = None;
            self.low = false;
            return true;
        }
        false
    }

    /// Takes in a change to the guest's tasks. `None` says the tasks are unknown (the service
    /// cannot be reached), which counts as none.
    pub fn task_event(&mut self, event: Option<&TaskEvent>, now: Instant) {
        let mut closed = false;
        match event {
            Some(TaskEvent::Updated(task)) => {
                if self.open.insert(task.task_id) {
                    self.window_came(now);
                }
            }
            Some(TaskEvent::Removed { task_id }) => {
                closed = self.open.remove(task_id);
            }
            Some(_) => {}
            None => {
                closed = !self.open.is_empty();
                self.open.clear();
            }
        }
        self.settle(now);
        if closed {
            self.window_closed(now);
        }
    }

    /// Replaces what it knows with the tasks there are now.
    pub fn sync(&mut self, events: &[TaskEvent], now: Instant) {
        let before = std::mem::take(&mut self.open);
        for event in events {
            if let TaskEvent::Updated(task) = event {
                self.open.insert(task.task_id);
            }
        }
        if self.open.iter().any(|task| !before.contains(task)) {
            self.window_came(now);
        }
        let closed = before.iter().any(|task| !self.open.contains(task));
        self.settle(now);
        if closed {
            self.window_closed(now);
        }
    }

    /// A task window closed: what it held (its frames, its swapchains) is let go of. When that
    /// started an idle stretch whose give-back has not run, that give-back takes it; otherwise
    /// (other windows still shown, or every window already hidden and given back) it is a
    /// let-go of its own.
    fn window_closed(&mut self, now: Instant) {
        let idle_give_back_pending = self.idle_since.is_some() && !self.trimmed;
        if !idle_give_back_pending {
            self.let_go(now);
        }
    }

    /// Takes in whether any window is shown. With every window minimized there is no frame to
    /// show, so the memory behind them is as idle as if they had closed.
    pub fn windows_shown(&mut self, shown: bool, now: Instant) {
        if shown && self.all_hidden {
            self.window_came(now);
        }
        self.all_hidden = !shown;
        self.settle(now);
    }

    fn settle(&mut self, now: Instant) {
        if !self.open.is_empty() && !self.all_hidden {
            self.idle_since = None;
            self.trimmed = false;
        } else if self.idle_since.is_none() {
            self.idle_since = Some(now);
        }
    }

    /// Whether windows are shown but have shown no new frame for `quiet_for`, at least
    /// [`QUIET_TRIM_DELAY`]: the GPU driver's spare memory and the working set can go back
    /// then, since a still window touches nothing until its next frame, which brings back what
    /// it needs from the standby list. True once per quiet stretch; a frame starts a new one.
    pub fn quiet_due(&mut self, quiet_for: Duration) -> bool {
        let shown = !self.open.is_empty() && !self.all_hidden;
        if !shown || quiet_for < QUIET_TRIM_DELAY {
            self.quiet_trimmed = false;
            return false;
        }
        let due = !self.quiet_trimmed;
        self.quiet_trimmed = true;
        due
    }

    /// Whether to give memory back now while no window is shown: once the idle stretch is
    /// `delay` old, and again only when the host says it runs short of memory
    /// ([`memory_low`](Self::memory_low)). Nothing else makes it due again until a window has
    /// been shown and gone.
    pub fn due(&mut self, now: Instant) -> bool {
        let idle = self
            .idle_since
            .is_some_and(|since| now.saturating_duration_since(since) >= self.delay);
        let due = idle && (!self.trimmed || self.low);
        if due {
            self.trimmed = true;
            self.low = false;
        }
        due
    }

    /// The earliest moment one of [`due`](Self::due), [`settled_due`](Self::settled_due),
    /// [`spare_due`](Self::spare_due) or [`quiet_due`](Self::quiet_due) can next say true, when
    /// the last frame came `quiet_for` before `now` and no frame comes meanwhile. With
    /// `quiet_for` `None`, the platform rings the trim itself once no frame has come for
    /// [`QUIET_TRIM_DELAY`] (an alarm armed once when the frames start,
    /// [`crate::still_frames`]), so the still screen is left out and frames that keep coming
    /// wake nothing. The trim sleeps
    /// until then, or until something it follows changes. `None` when none of them can come
    /// without a change (a task, the windows shown, a let-go, the host short of memory, or a
    /// frame after a quiet trim, [`waits_for_a_frame`](Self::waits_for_a_frame)): with no
    /// window shown and the idle give-back done, that is always the case, and with windows
    /// shown once their start has settled and the platform rings for a still screen.
    pub fn next_due(&self, now: Instant, quiet_for: Option<Duration>) -> Option<Instant> {
        let shown = !self.open.is_empty() && !self.all_hidden;
        let mut next: Option<Instant> = None;
        let mut take = |at: Instant| next = Some(next.map_or(at, |n| n.min(at)));
        if let Some(at) = self.let_go_at {
            take(at + LET_GO_TRIM_DELAY);
        }
        if shown {
            if !self.settled_trimmed {
                if let Some(since) = self.shown_since {
                    take(since + SETTLED_TRIM_DELAY);
                }
            }
            if self.low {
                take(now);
            }
            if let Some(quiet_for) = quiet_for.filter(|_| !self.quiet_trimmed) {
                take(now + QUIET_TRIM_DELAY.saturating_sub(quiet_for));
            }
        } else if let Some(since) = self.idle_since {
            if !self.trimmed || self.low {
                take(since + self.delay);
            }
        }
        next
    }

    /// Whether the quiet trim of the windows shown has been taken and only a new frame starts
    /// the next quiet stretch: the trim asks to be woken by that frame, since no moment is
    /// known for it.
    pub fn waits_for_a_frame(&self) -> bool {
        !self.open.is_empty() && !self.all_hidden && self.quiet_trimmed
    }
}

#[cfg(test)]
mod tests {
    //! The service's memory log once woke every second to look at its stop flag, so the
    //! service's stop waited up to a second for it, and the thread woke 300 times between two
    //! lines.

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread;

    use super::*;
    use crate::host_api::UserAndroid;

    /// No Android runs; each look at which run is counted.
    #[derive(Default)]
    struct NoneRun {
        looks: AtomicUsize,
    }

    impl UserAndroids for NoneRun {
        fn android(&self, _: &str) -> Result<Arc<dyn UserAndroid>, String> {
            Err("no Android here".into())
        }
        fn running(&self) -> Vec<(String, SessionState)> {
            self.looks.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        }
        fn stop_all(&self, _: Duration) -> Vec<(String, SessionState)> {
            Vec::new()
        }
    }

    struct NoProcesses;

    impl HostMemory for NoProcesses {
        fn processes(&self, _: &str, _: Option<&str>) -> Vec<HostProcessMemory> {
            Vec::new()
        }
    }

    #[test]
    fn nfr3_the_memory_log_writes_a_line_at_each_report_and_never_without_one() {
        let androids = Arc::new(NoneRun::default());
        let stop = Stop::new();
        let moments = crate::queue::Bell::new();
        let (done, ended) = mpsc::channel();
        let (logged, stopping, rung) = (Arc::clone(&androids), stop.clone(), moments.clone());
        thread::spawn(move || {
            log_memory(&*logged, &NoProcesses, "test", &stopping, &rung);
            let _ = done.send(());
        });

        // Nothing reported: the thread sleeps and looks at nothing.
        assert!(ended.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(androids.looks.load(Ordering::SeqCst), 0);
        assert_eq!(
            moments.wakeups(),
            0,
            "the memory log woke with nothing rung"
        );
        // Each report: one look.
        for report in 1..=3 {
            moments.ring();
            let deadline = Instant::now() + Duration::from_secs(10);
            while androids.looks.load(Ordering::SeqCst) < report && Instant::now() < deadline {
                thread::yield_now();
            }
            assert_eq!(androids.looks.load(Ordering::SeqCst), report);
        }
        assert!(ended.recv_timeout(Duration::from_millis(100)).is_err());
        assert_eq!(androids.looks.load(Ordering::SeqCst), 3);
        let stopped = Instant::now();
        stop.stop();
        ended
            .recv_timeout(Duration::from_secs(10))
            .expect("the memory log ends on the stop");
        assert!(
            stopped.elapsed() < Duration::from_millis(500),
            "the memory log took {:?} to see the stop",
            stopped.elapsed()
        );
        assert_eq!(
            androids.looks.load(Ordering::SeqCst),
            3,
            "the memory log looked without a report"
        );
        assert_eq!(
            moments.wakeups(),
            0,
            "the memory log woke with nothing rung"
        );
    }

    #[test]
    fn nfr3_the_hub_rings_the_memory_log_at_each_guest_report_and_no_other_moment() {
        use crate::power::{MemoryMoment, PowerHub};
        let hub = PowerHub::new();
        let bell = crate::queue::Bell::new();
        hub.ring_on_memory_moments(LOG_MOMENTS, bell.clone());
        let mut seen = 0;
        for moment in [
            MemoryMoment::WindowOpened,
            MemoryMoment::WindowClosed,
            MemoryMoment::GuestGrew,
            MemoryMoment::GuestShrank,
            MemoryMoment::DozeEntered,
            MemoryMoment::DozeLeft,
            MemoryMoment::VmStarted,
            MemoryMoment::VmStopped,
            MemoryMoment::HostWoke,
        ] {
            hub.memory_moment(moment);
        }
        assert!(
            bell.wait_until(&mut seen, Some(Instant::now())) && seen == 0,
            "a moment other than a report rang the memory log"
        );
        hub.memory_moment(MemoryMoment::GuestMemoryReport);
        assert!(bell.wait_until(&mut seen, Some(Instant::now())));
        assert_eq!(seen, 1);
        // A closed bell is let go.
        bell.close();
        hub.memory_moment(MemoryMoment::GuestMemoryReport);
    }
}
