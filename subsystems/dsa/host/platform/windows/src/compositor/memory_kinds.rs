//! What kinds of allocations this process's private memory is in, finer than [`super::committed`]: for the
//! graphics renderer, most of whose memory the GPU's driver takes and names nowhere.
//!
//! It is for measuring: the renderer writes a line of it only when [`WANTED`] is set in its environment. A
//! line walks the address space and the default heap block by block, whose lock other threads wait for
//! meanwhile, so the frames and the starts of apps it falls into are not to be timed.
//!
//! What a line can tell apart is who takes memory in which way, since each owner takes its own sizes: the
//! default heap's blocks by size, the parts and the large blocks of every heap, pages mapped for the GPU,
//! stacks, and what is taken straight from the system. It also says what came and went since the line
//! before, so a step (an app's first frame, its window's end) shows what it cost.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Memory::{
    GetProcessHeap, GetProcessHeaps, HeapLock, HeapUnlock, HeapWalk, VirtualQuery,
    MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_MAPPED, MEM_PRIVATE, PAGE_GUARD, PAGE_NOCACHE,
    PAGE_READWRITE, PAGE_WRITECOMBINE, PROCESS_HEAP_ENTRY,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The variable of the environment that has the lines written.
pub const WANTED: &str = "DSX_GFX_MEMORY_KINDS";

/// How many sizes a line names of each kind, those that hold the most.
const SIZES: usize = 8;
/// A heap takes a block from about this size on straight from the system.
const LARGE_BLOCK: u32 = 0x7F000;
/// How many parts and large blocks of the default heap are remembered at most: none is added while the
/// heap is walked, as that would allocate from it.
const PARTS: usize = 16 * 1024;
/// `PROCESS_HEAP_REGION` and `PROCESS_HEAP_ENTRY_BUSY`.
const REGION: u16 = 1;
const BUSY: u16 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Kind {
    DefaultHeap,
    OtherHeaps,
    WriteCombined,
    Uncached,
    Direct,
    Stacks,
    /// Views of sections: no private memory, but the GPU's driver and gfxstream map through them.
    Views,
    WriteCombinedViews,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::DefaultHeap => "the default heap's parts and large blocks",
            Kind::OtherHeaps => "other heaps' parts",
            Kind::WriteCombined => "write-combined",
            Kind::Uncached => "uncached",
            Kind::Direct => "straight from the system",
            Kind::Stacks => "stacks",
            Kind::Views => "views (not private)",
            Kind::WriteCombinedViews => "write-combined views (not private)",
        }
    }
}

/// The committed bytes of each allocation, by its first address.
type Allocations = HashMap<usize, (Kind, u64)>;

/// The default heap's blocks in use by size: how many and their bytes, for each power of two.
type Blocks = [(u64, u64); 33];

/// The allocations of the line before.
static BEFORE: Mutex<Option<Allocations>> = Mutex::new(None);

/// Whether the environment asks for the lines.
pub fn wanted() -> bool {
    std::env::var_os(WANTED).is_some()
}

/// The line for now, `when` being what just happened.
pub fn line(when: &str) -> String {
    let (blocks, parts) = default_heap();
    let now = allocations(&parts);
    let mut before = BEFORE.lock().unwrap_or_else(|held| held.into_inner());
    let text = text(when, &now, before.as_ref(), &blocks);
    *before = Some(now);
    text
}

/// The blocks of the default heap by size, and the addresses its parts and large blocks begin at.
fn default_heap() -> (Blocks, Vec<usize>) {
    let mut blocks = [(0, 0); 33];
    let mut parts = Vec::with_capacity(PARTS);
    // SAFETY: the process's own heap, locked while its entries are walked; nothing here allocates or frees
    // until it is unlocked.
    unsafe {
        let heap = GetProcessHeap();
        if HeapLock(heap) == 0 {
            return (blocks, parts);
        }
        let mut entry: PROCESS_HEAP_ENTRY = std::mem::zeroed();
        while HeapWalk(heap, &mut entry) != 0 {
            let busy = entry.wFlags & BUSY != 0;
            if busy {
                let class = &mut blocks[(u32::BITS - entry.cbData.leading_zeros()) as usize];
                class.0 += 1;
                class.1 += u64::from(entry.cbData);
            }
            let part = entry.wFlags & REGION != 0 || (busy && entry.cbData >= LARGE_BLOCK);
            if part && parts.len() < PARTS {
                parts.push(entry.lpData as usize);
            }
        }
        HeapUnlock(heap);
    }
    (blocks, parts)
}

/// What the system says of the pages at `address`.
fn query(address: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    // SAFETY: a query of this process's own addresses into a local of the size given.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        let size = size_of::<MEMORY_BASIC_INFORMATION>();
        let got = VirtualQuery(address as *const _, &mut info, size);
        (got != 0 && info.RegionSize != 0).then_some(info)
    }
}

/// Whether a part of a heap begins at `base`: it says so of itself, with a mark at 16 bytes. Only the heaps
/// that have a list of parts do, which on ARM64 a process has not unless a library made one.
fn is_heap_part(base: usize) -> bool {
    let mut start = [0u32; 5];
    let mut read = 0;
    // SAFETY: the system reads this process's memory into a local of the size given, and refuses pages that
    // went meanwhile.
    let done = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            base as *const _,
            start.as_mut_ptr().cast(),
            size_of_val(&start),
            &mut read,
        )
    };
    done != 0 && read == size_of_val(&start) && start[4] == 0xFFEE_FFEE
}

/// Every allocation of this process that has committed pages, but for its modules. `default_parts` are
/// addresses in the default heap's.
fn allocations(default_parts: &[usize]) -> Allocations {
    let base = |address: usize| query(address).map(|info| info.AllocationBase as usize);
    let default: HashSet<usize> = (default_parts.iter())
        .filter_map(|&part| base(part))
        .collect();
    // SAFETY: a buffer of the size given; heaps beyond it are left out.
    let others: HashSet<usize> = unsafe {
        let mut all: Vec<HANDLE> = vec![std::ptr::null_mut(); 256];
        let got = GetProcessHeaps(all.len() as u32, all.as_mut_ptr()) as usize;
        all.truncate(got.min(all.len()));
        all.into_iter()
            .filter_map(|heap| base(heap as usize))
            .collect()
    };
    let mut found = Allocations::new();
    let mut address = 0;
    while let Some(info) = query(address) {
        let first = info.AllocationBase as usize;
        if info.State == MEM_COMMIT && (info.Type == MEM_PRIVATE || info.Type == MEM_MAPPED) {
            let private = info.Type == MEM_PRIVATE;
            let of_page = if !private {
                match info.Protect & PAGE_WRITECOMBINE {
                    0 => Kind::Views,
                    _ => Kind::WriteCombinedViews,
                }
            } else if info.Protect & PAGE_GUARD != 0 {
                Kind::Stacks
            } else if info.Protect & PAGE_WRITECOMBINE != 0 {
                Kind::WriteCombined
            } else if info.Protect & PAGE_NOCACHE != 0 {
                Kind::Uncached
            } else {
                Kind::Direct
            };
            let entry = found.entry(first).or_insert_with(|| {
                let starts = private && info.Protect == PAGE_READWRITE;
                let kind = if default.contains(&first) {
                    Kind::DefaultHeap
                } else if others.contains(&first)
                    || (starts && info.BaseAddress as usize == first && is_heap_part(first))
                {
                    Kind::OtherHeaps
                } else {
                    of_page
                };
                (kind, 0)
            });
            // An allocation is what its first page that is not plain says.
            if entry.0 == Kind::Direct {
                entry.0 = of_page;
            }
            entry.1 += info.RegionSize as u64;
        }
        match (info.BaseAddress as usize).checked_add(info.RegionSize) {
            Some(next) if next > address => address = next,
            _ => break,
        }
    }
    found
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1 << 20)
}

/// A size as one reads it: in KiB below 1 MiB.
fn size(bytes: u64) -> String {
    if bytes < 1 << 20 {
        format!("{} KiB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MiB", mib(bytes))
    }
}

fn text(when: &str, now: &Allocations, before: Option<&Allocations>, blocks: &Blocks) -> String {
    let mut kinds: BTreeMap<Kind, (u64, u64, u64, HashMap<u64, u64>)> = BTreeMap::new();
    for (base, &(kind, bytes)) in now {
        let of = kinds.entry(kind).or_default();
        of.0 += bytes;
        *of.3.entry(bytes).or_default() += 1;
        // An allocation that grew counts with what it grew by.
        let had = before.and_then(|before| before.get(base));
        of.1 += bytes.saturating_sub(had.map_or(0, |had| had.1));
    }
    for (base, &(kind, bytes)) in before.into_iter().flatten() {
        let has = now.get(base).map_or(0, |has| has.1);
        kinds.entry(kind).or_default().2 += bytes.saturating_sub(has);
    }
    let mut line = format!("memory kinds, {when}:");
    for (kind, (bytes, came, went, sizes)) in &kinds {
        let mut sizes: Vec<(u64, u64)> = sizes.iter().map(|(&size, &n)| (size, n)).collect();
        sizes.sort_unstable_by_key(|&(size, n)| std::cmp::Reverse((size * n, size)));
        let named: Vec<String> = (sizes.iter().take(SIZES))
            .map(|&(bytes, n)| format!("{n} of {}", size(bytes)))
            .collect();
        let since = before.map_or(String::new(), |_| {
            format!(", +{:.1} -{:.1} since", mib(*came), mib(*went))
        });
        line += &format!(
            " {} {:.1} MiB{since} ({});",
            kind.name(),
            mib(*bytes),
            named.join(", ")
        );
    }
    let mut classes: Vec<(usize, (u64, u64))> = blocks
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, (count, _))| *count > 0)
        .collect();
    classes.sort_unstable_by_key(|&(_, (_, bytes))| std::cmp::Reverse(bytes));
    let named: Vec<String> = (classes.iter().take(SIZES))
        .map(|&(class, (count, bytes))| {
            format!("below {} {:.1} in {count}", below(class), mib(bytes))
        })
        .collect();
    let all: u64 = blocks.iter().map(|class| class.1).sum();
    line += &format!(
        " the default heap's blocks {:.1} MiB ({})",
        mib(all),
        named.join(", ")
    );
    line
}

/// The size that every block of `class` is below.
fn below(class: usize) -> String {
    match 1u64 << class {
        bytes if bytes < 1024 => format!("{bytes} bytes"),
        bytes => size(bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn nfr1_a_line_says_what_came_and_went_since_the_one_before() {
        let before = Allocations::from([
            (1, (Kind::Direct, 2 * MIB)),
            (2, (Kind::WriteCombined, MIB)),
        ]);
        let now = Allocations::from([
            (1, (Kind::Direct, 3 * MIB)),
            (3, (Kind::Direct, 64 << 10)),
            (4, (Kind::Direct, 64 << 10)),
        ]);
        let mut blocks = [(0, 0); 33];
        blocks[12] = (2, 6000);
        let line = text("a window closed", &now, Some(&before), &blocks);
        assert_eq!(
            line,
            "memory kinds, a window closed: write-combined 0.0 MiB, +0.0 -1.0 since (); straight from the \
             system 3.1 MiB, +1.1 -0.0 since (1 of 3.0 MiB, 2 of 64 KiB); the default heap's blocks 0.0 MiB \
             (below 4 KiB 0.0 in 2)"
        );
        assert!(!text("started", &now, None, &blocks).contains("since"));
    }

    #[test]
    fn nfr1_the_walk_finds_what_this_process_took_by_its_kind() {
        use windows_sys::Win32::System::Memory::{
            VirtualAlloc, VirtualFree, MEM_RELEASE, MEM_RESERVE,
        };
        let block = vec![1u8; 5 << 20];
        // SAFETY: two allocations of this test's own, given back below.
        let [plain, combined] = [0, PAGE_WRITECOMBINE].map(|way| unsafe {
            VirtualAlloc(
                std::ptr::null(),
                3 << 20,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE | way,
            )
        });
        let (blocks, parts) = default_heap();
        let found = allocations(&parts);
        assert_eq!(found[&(plain as usize)], (Kind::Direct, 3 * MIB));
        assert_eq!(found[&(combined as usize)], (Kind::WriteCombined, 3 * MIB));
        assert!(blocks[23].1 >= 5 * MIB, "{blocks:?}");
        let of_block = query(block.as_ptr() as usize).expect("the block's pages");
        // On ARM64 the heap does not say where it has its large blocks.
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            found[&(of_block.AllocationBase as usize)].0,
            Kind::DefaultHeap
        );
        assert!(found.contains_key(&(of_block.AllocationBase as usize)));
        assert!(found.values().any(|one| one.0 == Kind::Stacks));
        // SAFETY: each was given by VirtualAlloc above, and goes once.
        let freed = [plain, combined].map(|taken| unsafe { VirtualFree(taken, 0, MEM_RELEASE) });
        assert!(freed.iter().all(|&done| done != 0));
    }
}
