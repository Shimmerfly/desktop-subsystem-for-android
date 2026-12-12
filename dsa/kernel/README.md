# kernel

The kernel of the Android VM. DSA builds and ships it, so users never build or replace a
kernel, and the user's WSL kernel is not touched.

| File | What it is |
|---|---|
| `wsl-kernel.tag` | The WSL kernel tag the source comes from |
| `android.config` | The options merged on top of that tag's `Microsoft/config-wsl` (x86_64) or `Microsoft/config-wsl-arm64` (arm64) |
| `android-arm64.config` | The options the arm64 kernel adds after `android.config` |
| `virtio.config` | The virtio drivers the macOS host's VM needs, merged after those for both architectures |
| `dxg.config` | Hyper-V's paravirtualized GPU driver (dxgkrnl, `/dev/dxg`), merged last for both architectures. It is idle unless the host gives the VM a GPU (experimental, off by default) |
| `android-debug.config` | Memory debugging (`CONFIG_DEBUG_VM`, `CONFIG_KFENCE`, `CONFIG_PAGE_OWNER`, `CONFIG_DEBUG_LIST`), merged only by `build.sh --debug`, never into the shipped kernel |
| `android-memory-profile.config` | Memory allocation profiling (`CONFIG_MEM_ALLOC_PROFILING`, `/proc/allocinfo`), merged only by `build.sh --memory-profile`, never into the shipped kernel |
| `patches/` | Small patches applied to the pinned source before configuration, the same for both architectures |
| `apply-patches.sh` | Leaves a checkout of the tag with the whole patch series applied, however often it runs; the patches stack (several change `mm/page_reporting.c`), so it checks the series as a whole, not one patch at a time |
| `build.sh` | Fetches the source into `.scratch/`, merges the configuration, checks it and builds `bzImage` (x86_64) or `Image` (arm64) |

## Architectures

The kernel is built for two hosts:

- **x86_64**, a `bzImage` the host boots directly (`LinuxKernelDirect`).
- **arm64**, for ARM64 Windows PCs, an `Image` with its EFI stub. Hyper-V on ARM64 has no
  direct Linux boot, so its UEFI firmware starts the stub, which loads the initrd named on
  its command line, as WSL does on the same hosts. The machine is described by ACPI, and the
  console is a PL011 UART (`ttyAMA0`). `android-arm64.config` names what that boot, VMBus
  and free page reporting need, so the build fails if a WSL tag ever drops one.

The same two kernels boot on macOS. Apple's Virtualization framework loads the kernel
itself: the uncompressed arm64 `Image` on Apple silicon, the `bzImage` on Intel Macs. Its
devices are virtio devices on PCI (block, network, console `hvc0`, sockets, balloon,
entropy), which `virtio.config` builds in. Only one guest-to-host socket transport may
register, so `patches/vsock-hyperv-first.patch` links Hyper-V's first: it registers only
when VMBus is there and otherwise leaves the place to virtio's.

The patches touch only architecture-neutral code (VMBus's ACPI probe, which Hyper-V uses on
both architectures, the command-line partition parser, cgroup v1, wakeup sources, shmem,
free page reporting, ext4, the persistent memory drivers), so the same set applies to both builds.

One patch is arm64 code, and it applies to the x86_64 source too because it only adds a check in
a file that build does not compile. `patches/hyperv-init-needs-hyperv.patch` makes the arm64
Hyper-V initcall return at once when the early detection found no Hyper-V. The WSL kernel moved
that detection into `setup_arch` and left the initcall without the check, so on any other
hypervisor it went on to Hyper-V hypercalls. On Apple's Virtualization framework the guest then
stopped before it printed anything.

The host's direct-mapped mode (off by default) attaches the read-only disks as persistent
memory: Hyper-V's virtual persistent memory, which the kernel finds through ACPI's NFIT, or
virtio-pmem under KVM. erofs then maps their files with DAX instead of caching them.
`patches/pmem-dax.patch` gives Hyper-V's raw persistent memory page structs, which DAX needs
(virtio-pmem has them already), and puts each persistent memory bus below a platform device of
its own (`nfit`, `virtio-pmem`): Android makes `/dev/block/by-name` links only for disks below
a boot device, and the host names those two in such a boot. It also makes every persistent
memory region read only (`ND_REGION_READONLY`), so its disk refuses writes, as the read-only
SCSI disk does outside the mode: each one is a disk image the host maps read only.

Hyper-V gives every persistent memory device of a VM one size, the controller's, which the host
sets to fit the largest image. The add-on disk (about 370 MiB) then sat in a region as large as
the system disk (about 2.4 GiB), and the guest kept page structs, 64 bytes for each 4 KiB, for
the whole region: 32 MiB of memory it never gets back, for space no file is in.
`patches/pmem-disk-image-size.patch` has the pmem driver map, on a read-only region, only the
disk image the region holds: the GPT at its start says where the image ends (its backup header
is the last sector), and the mapping is rounded up to the 2 MiB the kernel maps persistent
memory in. A region without a valid GPT is mapped whole, as before. The console log says which
it did, per namespace: `maps 370 MiB of its 2422 MiB region: the disk image its GPT describes`.
The system disk fills its region, so its page structs (about 38 MiB for 2.4 GiB) stay: fsdax
in this kernel needs a page struct for every page it may map, and builds compound pages in
them as it maps, so they can neither be left out nor shared. Keeping them on the device instead
(a pfn info block, `map=dev`) would have the kernel write them into the image, which the host
maps read only and every VM shares.

Memory the guest frees goes back to the host at once. Upstream free page reporting waits two
seconds before each pass, and again after each pass that used up its budget, so a large
free reached the host slice by slice over many seconds; `patches/page-reporting-no-delay.patch`
makes the delay a parameter (`page_reporting.delay_ms`), 0 by default, so every pass starts at
once. The host sets a short delay on the command line (1 s): memory a video frees and allocates
again many times a second then stays with the guest instead of going to the host and being
faulted back in, while memory that stays free still goes back within seconds. The host chooses the smallest piece reported
(`page_reporting.page_reporting_order` on the command line): 4 KiB where it backs memory in
4 KiB pages, so a freed page need not wait for compaction to gather a whole block. A host
that faults memory in larger pieces (Hyper-V's 64 KiB fault clusters, a Linux host's huge
pages) takes reported neighbours back in with a page the guest touches again, and the guest
never offers those a second time. `patches/page-reporting-rereport.patch` adds
`page_reporting.rereport`: writing 1 empties the per-CPU free lists and reports every free
page again. The guest's idle reclaim writes it after it has compacted memory.

The Hyper-V network adapter's driver (`hv_netvsc`) keeps a receive buffer the host copies
incoming packets into, for as long as the adapter exists. Upstream sizes it at 16 MiB, for a
server's adapter; `patches/hv-netvsc-desktop-buffers.patch` makes it 4 MiB, about 2400 packets
of 1500 bytes in flight, or 32 ms of a 1 Gbps download. The send buffer keeps upstream's 1 MiB.
The command line can give a new adapter another size (`hv_netvsc.recv_buffer_kb=16384` for
upstream's), so throughput can be compared without another kernel, and the boot log says what
the adapter holds, such as `receive buffer 4096 KiB (2427 sections of 1728 bytes), send buffer
1020 KiB (170 sections of 6144 bytes), ring 516 KiB each way for each channel` (the host
decides the receive sections; the number of channels is the count of `rx-*` queues in
`/sys/class/net/<adapter>/queues`).

zram writes pages that stay cold for long to a backing file on the guest's data disk
(`CONFIG_ZRAM_WRITEBACK`), chosen by the time each page was last used
(`CONFIG_ZRAM_TRACK_ENTRY_ACTIME`). Upstream clears that time when it compresses a page again,
so every page zstd had compressed again looked unused since boot;
`patches/zram-recompress-keeps-access-time.patch` keeps it.

The host decodes the guest's video on its own GPU and writes each decoded picture into memory it
shares with the VM (on Windows an HCS shared memory region), so a 4K picture of about 11 MiB no
longer crosses the video port's socket. `patches/dsa-shared-memory.patch` adds the driver
(`CONFIG_DSA_SHARED_MEMORY`): once init writes where the region is to
`/sys/module/dsa_shared_memory/parameters/video_pictures` (the host says it on the control
channel, after the VM has started), the codec HAL maps it, read only and without struct pages,
through `/dev/dsa_video_pictures`. The driver takes only a range outside the guest's RAM that holds
the region's header, and only once a boot. The same patch adds `drivers/misc/dsa_graphics_memory.c`
for the graphics memory the host shares (a grants table the guest only reads, and the memory apps'
Vulkan drivers map their host-visible memory from): once init writes where both are to
`/sys/module/dsa_graphics_memory/parameters/graphics_memory`, each process may map, through
`/dev/dsa_graphics_memory`, only the grants whose keys the host's renderer gave it, and the driver
takes every mapping of a grant away before it tells the renderer the grant is free.
The patch also adds `drivers/misc/dsa_print_documents.c` for the memory the host shares for the
PDFs apps print: once init writes where it is to
`/sys/module/dsa_print_documents/parameters/print_documents`, the agent alone (SELinux) maps it,
for reading and writing and without struct pages, through `/dev/dsa_print_documents`, and reads
each app's PDF into the slot the host named. `drivers/misc/dsa_shared_regions.c`
(`CONFIG_DSA_SHARED_REGIONS`) binds the virtio device a macOS 27 host gives the guest instead,
reads where its shared memory region is, and hands it to the same driver.

gralloc's buffers are dumb buffers of the vkms card: shmem objects that a CPU writes through a
mapping which inserts the pages by PFN, so the writes never mark a page dirty. minigbm unmaps a
buffer at every unlock, and once no mapping holds an object upstream puts its pages clean, which
reclaim treats as holes of the file: it drops them instead of swapping them out, and the next
mapping reads zeros. A video picture the codec HAL had written showed green bands when the working
set trim's `memory.reclaim` ran before the hwcomposer copied it up.
`patches/drm-shmem-mapped-pages-put-dirty.patch` marks the pages of an object that a mapping or a
vmap has reached dirty when they are put, so reclaim moves them to zram with their data.

Android mounts each APEX package as a read-only ext4 image, about 75 of them with Google Play.
Upstream ext4 gives every mount a workqueue for converting unwritten extents, and with it a
rescuer thread (`ext4-rsv-conversion`) that stays for the life of the mount, though a read-only
mount of a read-only device never writes. `patches/ext4-rsv-conversion-read-only.patch` makes
the workqueue only for a mount that can write, or when a mount is remounted read-write.

`/data` could be as large as the host volume (disks made before 1.1.1 grew to it), and its inode
tables take about 3.1% of it (512-byte inodes, one for every 16 KiB). Android mounts it with `noinit_itable`, so the kernel never zeroes the part of a table that holds no
used inode, and the host's sparse disk file holds only what ext4 wrote. Upstream, an online
resize under that option zeroes every new group's whole table at once instead.
`patches/ext4-resize-itable-uninit.patch` leaves the new tables uninitialized, as mke2fs's lazy
init does; ext4 and e2fsck never read past a group's count of inodes ever used.

Android's size and free space on `/data` follow the host volume's, while the file system
itself is only as large as what the guest wrote and a margin. `patches/ext4-host-space.patch`
gives each ext4 mount five more files in `/sys/fs/ext4/<device>/`, all 0 (upstream's behaviour)
until written:
- `host_volume_bytes`: the size statfs shows, the host volume's;
- `use_limit_bytes`: the most the file system may have in use, its own metadata included,
  which is what the guest used when it last reported plus the room the host volume still has.
  statfs shows what it leaves as free, and no allocation passes it, root's and the reserved
  blocks' included, so a full host volume ends a write with `ENOSPC` instead of a disk error.
  Apps stop the reserved blocks short of it, where statfs shows nothing available;
- `used_bytes` and `fs_free_bytes`: the file system's own use and free space, exact, which the
  guest reports to the host since statfs shows the host's. The limit is reckoned from
  `used_bytes`, and statfs and every allocation count the use the same way, under one sequence
  lock with a resize's changes, so none of them ever sees a half-done resize;
- `uncounted_bytes`: the metadata of the groups the file system grew by since it was mounted,
  which `used_bytes` leaves out (see below). The guest adds it back where it tells the host how
  much of the file system its disk file holds.

A host program that keeps a file open while it grows is reported late by Windows, so the guest
also asks the host each time its own writes have taken a step of the free space it was last
given. `patches/ext4-free-watch.patch` gives each ext4 mount a `free_watch` file in
`/sys/fs/ext4/<device>/`: a byte count written there is notified once (poll `POLLPRI`) by the
first allocation that leaves fewer free bytes, and then cleared. Until then nothing wakes, and
each allocation costs one atomic read. Once `use_limit_bytes` is set, the free bytes it compares
are what the limit leaves.

`/data` starts at 8 GiB and grows online, by itself, up to its partition, as long as the host's
room lets it hold more; it never shrinks. `patches/ext4-on-demand-grow.patch` adds
`grow_below_bytes` and `grow_step_bytes` (0: never grows). Two events grow it by a step, rounded
to whole groups, and no timer: an allocation that leaves fewer than `grow_below_bytes` free (or
fewer free inodes than a group has) queues a work item, ahead of the writes; and an allocation
that failed grows it where ext4 retries it (`ext4_should_retry_alloc`), before the caller gets
`ENOSPC`, so any request within what statfs shows free succeeds, however large or fast. That
retry point is reached without a journal handle, which the resize takes for itself; a growth
already running is waited for. A growth keeps the reserved blocks at fstab's fixed 128 MiB,
where upstream's resize adds the same share of each new group. statfs counts the groups the
partition still has room for as free, up to the host's room. A group's own metadata is about 3.1%
of it, inode tables that nothing writes until they hold inodes, so `used_bytes` leaves out what a
growth adds, and neither what Android sees free nor what it can write changes as the file system
grows. At the next mount nothing has grown and that metadata counts as used, as does every
limit, which the guest reckons anew from `used_bytes`. The debug kernel (`android-debug.config`) proves the lock order
of these paths with lockdep.

## Why the WSL kernel

The WSL kernel is already tuned for this kind of VM: it carries the Hyper-V drivers
(VMBus, storage, networking, sockets, the balloon driver with free page reporting) and
the configuration Microsoft maintains for a lightweight Linux VM on Windows. Android's
needs come on top as one fragment, so following a new WSL tag is a one-line change.

The source is configured from Microsoft's baseline. A small checked-in patch extends the
command-line partition parser so Hyper-V can provide Android the partition UUID and name
metadata its virtual SCSI uevents omit. The same patch lets `blkdevparts=` name a disk by
the GUID in its GPT header as well as by its kernel name: Hyper-V names disks `sda`, `sdb`
in probe order, which changes when the host attaches another disk.

## What the fragment adds

- **Binder and binderfs, built in.** Built in, binder uses the kernel's internal symbols
  directly and creates `/dev/binder`, `/dev/hwbinder` and `/dev/vndbinder` for Android's
  early services. An out-of-tree module on the stock WSL kernel cannot: the driver needs
  about a dozen kernel symbols that the WSL kernel does not export to modules.
- **The su guard, built in.** `patches/dsa-su-guard-lsm.patch` adds a small security module,
  `security/dsa_su`, so the image's su binary exists only for the Android uids the host has
  allowed. For any other task a lookup, stat, access, open or exec of a watched su inode
  returns `ENOENT`. The host's control daemon drives it through
  `/sys/kernel/security/dsa_su/control`: it names the su inode to watch, the uids that may
  see it, and whether they may (enabled) or nobody may (disabled). The daemon has it hide su
  from every app when it starts, so a guest with root elevation off has no su for any app.
  One write is one change, and a watched path the image does not have is skipped. The module
  is listed in `CONFIG_LSM`, before `selinux`, or it would never initialise. Built in,
  because the image ships no kernel modules.
- **What Android's userspace expects:** wake locks, dma-buf heaps for graphics buffers,
  utilisation clamps, uinput and evdev, file-based encryption and fs-verity, erofs and f2fs,
  dm-crypt, quotas, and the eBPF and netfilter pieces netd uses.
- **Everything built in.** The VM boots one image with no modules, so options
  `config-wsl` builds as modules, and their dependencies, are set to `y`.
- **The memory the guest may grow to, for apps.** Apps decide by the device's memory: a game
  refuses to start under its requirement, and Google Play gives a device under 8 GB a Chrome
  whose browser is 32-bit, which this 64-bit only guest cannot run. The VM starts small and
  grows, so its size is not what an app may use. `patches/dsa-host-memory.patch` adds
  `fs/proc/dsa_host_memory.c`: every app process (app ID 10000 or more, for every Android
  user) sees `total_kb`, the memory the VM may grow to, as `MemTotal` in `/proc/meminfo` and
  as the total of `sysinfo()`, and what the VM may still grow is added to its free and
  available memory. The apps in `/sys/module/dsa_host_memory/parameters/uids` (the Play Store
  and Play services) see `store_total_kb`, the computer's physical memory, as their total. The
  host passes both in the bootconfig (`kernel.dsa_host_memory.*`); init writes the uids the
  guest's control daemon names. System processes, and the apps in `real_uids` (DSA's agent,
  which reports the guest's memory to the host), see the VM's real memory, so lmkd and
  Android's own memory management are unchanged.
- **Bootconfig**, which carries each boot's control channel secret from the host. The
  guest reads it from `/proc/bootconfig`, which apps cannot read.
- **Its own release name** (`-dsa`), so it is never mistaken for the WSL kernel.
- **pstore on a disk (pstore/blk)**, so the kernel's last messages, an oops's report and
  Android's last log lines (pmsg) are kept on a small disk and shown in `/sys/fs/pstore` at
  the next boot. `dsa logs collect` carries what is there, and the guest then clears it.
- **A kernel sized for the VM.** The kernel's own memory stays resident for the VM's whole
  life, so the fragment leaves out what config-wsl carries for a WSL distribution on any
  machine: room for 512 processors and 1024 NUMA nodes (`CONFIG_NR_CPUS=64`, no NUMA; the VM
  has 4 processors by default and one node), unmerged slab caches and per-CPU partial slab
  lists, the function tracer's per-function records, the virtual terminals and the
  framebuffer layer (with which vkms also kept an fbdev buffer nobody draws), debugfs's files
  (`CONFIG_DEBUG_FS_ALLOW_NONE`: the kernel makes none, and a user build reads none; the debug
  kernel turns them back on for `page_owner`), and, on arm64, KVM. It also leaves out built-in features Android's userspace never asks for: System V IPC
  and POSIX message queues (bionic has neither), `/dev/mem`, hibernation, kexec, IMA,
  AppArmor (SELinux is the one major security module), nftables (netd uses the legacy
  iptables tables), VXLAN, AF_XDP, the SCSI CD-ROM and generic SCSI drivers, and hugetlbfs
  (ART uses transparent huge pages, which stay). Tracepoints, BTF, kallsyms and
  `/proc/slabinfo` stay, because atrace, perfetto, netd and the memory measurement use them.
  `android.config` says why each one goes.

## The pstore disk

A panic ends the VM: HCS runs it with `StopOnReset`, and `panic=-1` restarts the guest at
once, so the next start is a new VM with empty memory. A log kept in RAM (ramoops) would be
gone by then, so the kernel keeps it on a disk instead.

The host attaches `pstore.vhd`, beside the user's Android disk, as the last disk of the VM
(`dsa/host/core/src/disk/pstore.rs`). It is a fixed VHD of 4 MiB, so it never
grows, with one GPT partition whose UUID is fixed. The host names that partition on the kernel
command line:

```
pstore_blk.blkdev=PARTUUID=5f8b3c2e-9a41-4d6e-b07c-1e2d3f4a5b6c pstore_blk.best_effort=y
pstore_blk.kmsg_size=64 pstore_blk.console_size=256 pstore_blk.pmsg_size=256
```

- **Found by UUID:** the guest names its disks in the order they finish probing, so the
  partition UUID finds the disk whatever its name.
- **Waiting for the disk:** pstore/blk looks its disk up at `late_initcall`, and Hyper-V's
  storage and SCSI disk drivers probe asynchronously, so the disk may not exist yet.
  `patches/pstore-blk-wait-for-disk.patch` waits for the probes started so far first, as
  mounting the root file system does.
- **How it is split:** the console and pmsg take 256 KiB each, and the rest of the partition
  (about 2.5 MiB) holds oops records of 64 KiB, the oldest replaced first.
- **What it costs:** no guest memory is reserved, unlike ramoops' region.

What a panic leaves, and what it does not: pstore/blk writes through the normal block path,
which cannot run once the kernel has panicked (Hyper-V's storage driver has no panic write).
The console and pmsg zones are written as they fill, and from atomic context about half a
second later, so they hold the log up to just before the panic. An oops the kernel survives is
written whole. The panic's own report is not; it reaches the host on the serial console, which
the host keeps in the console log and `dsa logs collect` carries (`host/android-console.log`).

Once the host has the records, the guest unlinks them from `/sys/fs/pstore`, which erases them
from the disk, so the next collection does not carry them again.
ashmem is not enabled and does not exist in this kernel; Android uses memfd.

Two options of Android's own kernel are not in the upstream source: `DM_DEFAULT_KEY`
(metadata encryption) and `INCREMENTAL_FS` (streaming app installs). The guest image is
configured not to need them.

The pstore disk works the same on arm64: it is found by its partition UUID, so no memory
region has to be reserved on either architecture.

## Building

```
dsa/kernel/build.sh --config-only               # merge and check, about a minute
dsa/kernel/build.sh                             # also build bzImage, tens of minutes
dsa/kernel/build.sh --arch arm64 [--config-only] # the same for arm64 (Image)
dsa/kernel/build.sh [--arch arm64] --debug       # with android-debug.config, for chasing memory bugs
dsa/kernel/build.sh [--arch arm64] --memory-profile # with android-memory-profile.config, /proc/allocinfo
```

`--memory-profile` merges `android-memory-profile.config`: memory allocation profiling, on
from boot. `/proc/allocinfo` then lists every page and slab allocation by the source line that
made it, which is how the kernel memory `/proc/meminfo` names no line for (drivers, DMA, page
structs) can be told apart. `dsa-channeld --memory-report` writes its largest sites to the
kernel log as `allocinfo` lines. The profiling takes about 1% of the guest's memory itself,
so compare what each site holds, not the totals.

`--debug` merges `android-debug.config` last, and `--extra-config FILE` (or
`DSA_KERNEL_EXTRA_CONFIG`) any other fragment. Such a kernel builds and lands in directories of
its own (`build-<arch>-extra`, `out-extra`), so it never replaces the shipped kernel. It is
slower and larger, and only for reproducing a memory bug.

The check fails when any line of `android.config` did not survive the merge, which is how
Kconfig reports a missing dependency: by silently dropping the option. It also fails if
ashmem is enabled or memfd is not.

An arm64 kernel builds natively on an arm64 machine and is cross-compiled with
`aarch64-linux-gnu-` anywhere else. Each architecture builds out of tree in its own
directory under `.scratch/kernel/<tag>/`, so both come from one checkout.

CI runs the full build for both architectures in "Kernel test"
(`.github/workflows/test-kernel.yml`, the arm64 one on a native arm64 runner) when these
files change, by hand, and weekly. The weekly run warns when a newer WSL kernel tag
exists. To try one, run the workflow with its `tag` input, then update `wsl-kernel.tag`.

CI builds a kernel once per input. A kernel built from the same files here, the same
merged configuration and the same build tools is kept as an Actions cache, and the next
run that needs it, a "Kernel test" or an "Image release", takes it from there
(`.github/actions/guest-kernel`). The configuration is still merged and checked on every
run, and the source checked out, so the release bundles the source of exactly the kernel
it ships.
