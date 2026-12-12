"""Regression tests for the Android-specific guest kernel configuration."""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path


CONFIG = Path(__file__).with_name("android.config")
ARM64_CONFIG = Path(__file__).with_name("android-arm64.config")
VIRTIO_CONFIG = Path(__file__).with_name("virtio.config")
DXG_CONFIG = Path(__file__).with_name("dxg.config")
DEBUG_CONFIG = Path(__file__).with_name("android-debug.config")
PROFILE_CONFIG = Path(__file__).with_name("android-memory-profile.config")
PATCHES = Path(__file__).with_name("patches")
BUILD = Path(__file__).with_name("build.sh")
APPLY = Path(__file__).with_name("apply-patches.sh")


def fragment_lines(path):
    return [line for line in path.read_text().splitlines()
            if re.match(r"^CONFIG_[A-Z0-9_]+=", line) or re.match(r"^# CONFIG_[A-Z0-9_]+ is not set$", line)]


class AndroidKernelConfigTests(unittest.TestCase):
    def test_nfr5_the_debug_fragment_has_the_memory_checks_and_only_an_opt_in_merges_it(self):
        debug = fragment_lines(DEBUG_CONFIG)
        for option in ["CONFIG_DEBUG_VM=y", "CONFIG_KFENCE=y", "CONFIG_PAGE_OWNER=y", "CONFIG_DEBUG_LIST=y",
                       "CONFIG_KASAN=y", "CONFIG_KASAN_GENERIC=y", "CONFIG_KASAN_VMALLOC=y"]:
            self.assertIn(option, debug)
        # The shipped kernel's fragments carry none of it.
        for shipped in [CONFIG, ARM64_CONFIG, VIRTIO_CONFIG, DXG_CONFIG]:
            for option in debug:
                self.assertNotIn(option, fragment_lines(shipped), shipped.name)
        # build.sh merges it only for --debug, into a build and an output of their own.
        build = BUILD.read_text()
        self.assertIn('--debug) extra+=("$kernel_dir/android-debug.config")', build)
        self.assertNotRegex(build, r'fragments=\([^)]*android-debug\.config')
        self.assertIn('build="$build-extra"', build)
        self.assertIn('default_out="$default_out-extra"', build)

    def test_fr1_ashmem_is_off_and_memfd_is_on(self):
        config = CONFIG.read_text()
        self.assertNotIn("CONFIG_ASHMEM", config)
        self.assertIn("CONFIG_MEMFD_CREATE=y", config)

    def test_fr1_memfds_answer_the_ashmem_ioctls_android_checks_for(self):
        # libcutils uses memfd only when a memfd answers ASHMEM_GET_SIZE; otherwise it
        # opens /dev/ashmem, which this kernel does not have, and system_server dies.
        config = CONFIG.read_text()
        self.assertIn("CONFIG_MEMFD_ASHMEM_SHIM=y", config)
        patch = (PATCHES / "memfd-ashmem-shim.patch").read_text()
        self.assertIn("mm/memfd-ashmem-shim.c", patch)
        self.assertIn("case ASHMEM_GET_SIZE:", patch)
        self.assertIn(".unlocked_ioctl\t= shmem_file_ioctl,", patch)
        self.assertIn("config MEMFD_ASHMEM_SHIM", patch)

    def test_fr1_the_arm64_hyper_v_initcall_returns_where_there_is_no_hyper_v(self):
        # The WSL kernel moved Hyper-V detection to hyperv_early_init() and left hyperv_init()
        # without the check, so on Apple's Virtualization framework the arm64 guest went on to
        # Hyper-V hypercalls and stopped before it printed anything.
        patch = (PATCHES / "hyperv-init-needs-hyperv.patch").read_text()
        self.assertIn("+++ b/arch/arm64/hyperv/mshyperv.c", patch)
        self.assertIn("+\tif (!hyperv_initialized)\n+\t\treturn 0;", patch)
        hunk = re.search(r"^@@ -\d+,(\d+) \+\d+,(\d+) @@.*\n((?:[ +-].*\n?)*)", patch, re.MULTILINE)
        old, new, body = int(hunk.group(1)), int(hunk.group(2)), hunk.group(3).splitlines()
        self.assertEqual(sum(1 for line in body if line[:1] in " -"), old)
        self.assertEqual(sum(1 for line in body if line[:1] in " +"), new)

    def test_fr28_both_families_can_redirect_dns_queries_to_the_guests_stub(self):
        # dsa-channeld --dns-redirect fills a nat OUTPUT chain for IPv4 and IPv6 that sends
        # port 53 to the daemon's stub, which hands each query to the host's resolver.
        config = CONFIG.read_text()
        for option in ["CONFIG_IP_NF_NAT=y", "CONFIG_IP6_NF_NAT=y", "CONFIG_NETFILTER_XT_TARGET_REDIRECT=y"]:
            self.assertIn(option, config)

    def test_fr32_apps_see_the_memory_the_guest_may_grow_to_in_meminfo_and_sysinfo(self):
        # Apps read the device's memory from /proc/meminfo and sysinfo() and refuse to run on a
        # VM that has not grown yet. Every app process sees the memory the guest may grow to,
        # the app store the computer's, and system processes the VM's own.
        self.assertIn("CONFIG_DSA_HOST_MEMORY=y", CONFIG.read_text())
        patch = (PATCHES / "dsa-host-memory.patch").read_text()
        self.assertIn("+++ b/fs/proc/dsa_host_memory.c", patch)
        # Both read paths take it: MemTotal in /proc/meminfo and sysinfo()'s totalram.
        for path in ("fs/proc/meminfo.c", "kernel/sys.c"):
            hunk = patch[patch.index(f"+++ b/{path}"):]
            hunk = hunk[:hunk.find("diff --git", 1)] if "diff --git" in hunk[1:] else hunk
            self.assertRegex(hunk, r"\n\+\t(dsa_headroom = )?dsa_host_memory_adjust\(", path)
        # MemAvailable gains what the guest may still grow, as free memory does.
        self.assertIn("+\tavailable = si_mem_available() + dsa_headroom;", patch)
        self.assertIn("+\tinfo->freeram += headroom;", patch)
        # Keyed on the calling process's own uid, never on anything a binder peer says.
        self.assertIn("from_kuid(&init_user_ns, current_uid())", patch)
        self.assertNotIn("drivers/android/binder.c", patch)

    def test_fr32_only_app_uids_see_the_grown_size(self):
        # App IDs from 10000 are installed apps; root, system_server, lmkd and the other system
        # uids keep the VM's real size, so memory management in the guest is unchanged.
        patch = (PATCHES / "dsa-host-memory.patch").read_text()
        self.assertIn("+#define DSA_ANDROID_FIRST_APPLICATION_UID 10000", patch)
        self.assertIn("+\tif (app < DSA_ANDROID_FIRST_APPLICATION_UID || "
                      "dsa_app_listed(&dsa_real_uids, app))\n+\t\treturn 0;", patch)
        # The total only grows, never shrinks below what the VM has.
        self.assertIn("+\tif (pages > own) {", patch)
        self.assertIn("+\t\tif (pages > shown)\n+\t\t\tshown = pages;", patch)

    def test_fr32_the_parameters_are_the_ones_the_host_and_init_write(self):
        # Parameters the bootconfig's kernel.dsa_host_memory.* reach, and the lists init writes.
        patch = (PATCHES / "dsa-host-memory.patch").read_text()
        self.assertIn('+#define MODULE_PARAM_PREFIX "dsa_host_memory."', patch)
        self.assertIn("+module_param_named(total_kb, dsa_total_kb, ulong, 0444);", patch)
        self.assertIn("+module_param_named(store_total_kb, dsa_store_total_kb, ulong, 0444);", patch)
        self.assertIn("+module_param_cb(uids, &dsa_uids_ops, &dsa_store_uids, 0644);", patch)
        self.assertIn("+module_param_cb(real_uids, &dsa_uids_ops, &dsa_real_uids, 0644);", patch)

    def test_pr7_the_codec_hal_maps_the_hosts_picture_memory_read_only(self):
        # The host writes decoded pictures into memory it shares with the VM; the driver maps
        # that range alone, for reading, once init has written where it is.
        self.assertIn("CONFIG_DSA_SHARED_MEMORY=y", CONFIG.read_text())
        patch = (PATCHES / "dsa-shared-memory.patch").read_text()
        self.assertIn("+++ b/drivers/misc/dsa_shared_memory.c", patch)
        self.assertIn("+config DSA_SHARED_MEMORY", patch)
        self.assertIn("+obj-$(CONFIG_DSA_SHARED_MEMORY)\t+= dsa_shared_memory.o", patch)
        self.assertIn("+module_param_cb(video_pictures, &dsa_video_pictures_ops, NULL, 0644);", patch)
        self.assertIn('+\t.name = "dsa_video_pictures",', patch)
        # Never the guest's RAM, never writable, and no struct pages for it.
        self.assertIn("IORESOURCE_SYSTEM_RAM", patch)
        self.assertIn("+\tif (vma->vm_flags & VM_WRITE)\n+\t\treturn -EPERM;", patch)
        self.assertIn("VM_PFNMAP", patch)
        # The header both sides write and read, and the ioctl the codec HAL asks the size with.
        self.assertIn('+#define DSA_HEADER_MAGIC "DSAVPIC1"', patch)
        self.assertIn("+#define DSA_SHARED_MEMORY_SIZE _IOR('D', 0x50, __u64)", patch)

    def test_pr7_each_app_maps_only_the_graphics_memory_it_has_the_key_of(self):
        # The renderer hands out the graphics window in grants; the driver lets a file map a
        # grant only once it has shown the grant's key, and one file at a time.
        patch = (PATCHES / "dsa-shared-memory.patch").read_text()
        self.assertIn("+++ b/drivers/misc/dsa_graphics_memory.c", patch)
        self.assertIn("+obj-$(CONFIG_DSA_SHARED_MEMORY)\t+= dsa_graphics_memory.o", patch)
        self.assertIn("+module_param_cb(graphics_memory, &dsa_graphics_memory_ops, NULL, 0644);", patch)
        self.assertIn('+\t.name = "dsa_graphics_memory",', patch)
        # The layout dsa/graphics/include/dsa_graphics_memory.h gives the renderer.
        header = (Path(__file__).parent.parent / "graphics" / "include" / "dsa_graphics_memory.h").read_text()
        self.assertIn("kGrantsMagic[8] = {'D', 'S', 'A', 'G', 'R', 'N', 'T', '3'}", header)
        self.assertIn('+#define DSA_GRANTS_MAGIC "DSAGRNT3"', patch)
        for name, value in [("kGraphicsGranule", "64 * 1024"), ("kGrantsHeaderBytes", "64"),
                            ("kGrantEntryBytes", "64"), ("kReleaseSlotEntryBytes", "8"),
                            ("kUnitSlots", "8192"), ("kGrantsRegionIdAt", "8"),
                            ("kGrantsDataLengthAt", "16"), ("kGrantsGranuleAt", "24"),
                            ("kGrantsSlotsAt", "56"),
                            ("kGrantKeyAt", "0"), ("kGrantOffsetAt", "8"), ("kGrantLengthAt", "16"),
                            ("kGrantSeqAt", "24"), ("kSlotBound", "1"), ("kSlotReleased", "2")]:
            self.assertIn(f"inline constexpr uint64_t {name} = {value};", header)
        for line in ["+#define DSA_GRAPHICS_GRANULE 0x10000ULL", "+#define DSA_GRANTS_HEADER_BYTES 64",
                     "+#define DSA_GRANT_ENTRY_BYTES 64", "+#define DSA_RELEASE_SLOT_ENTRY_BYTES 8",
                     "+#define DSA_UNIT_SLOTS 8192ULL", "+#define DSA_GRANTS_REGION_ID_AT 8",
                     "+#define DSA_GRANTS_DATA_LENGTH_AT 16", "+#define DSA_GRANTS_GRANULE_AT 24",
                     "+#define DSA_GRANTS_SLOTS_AT 56",
                     "+#define DSA_GRANT_KEY_AT 0", "+#define DSA_GRANT_OFFSET_AT 8",
                     "+#define DSA_GRANT_LENGTH_AT 16", "+#define DSA_GRANT_SEQ_AT 24",
                     "+#define DSA_SLOT_BOUND 1", "+#define DSA_SLOT_RELEASED 2"]:
            self.assertIn(line, patch)
        # Entry n and its release slot lie at (n + 1) of their sizes, in the same unit, on both
        # sides.
        self.assertIn("return (slot + 1) * kGrantEntryBytes;", header)
        self.assertIn("return (slot + 1) * kReleaseSlotEntryBytes;", header)
        self.assertIn("+\treturn dsa_gfx_table_units[(slot + 1) / DSA_UNIT_SLOTS] +", patch)
        self.assertIn("+\treturn (u64 *)(dsa_gfx_slot_units[(slot + 1) / DSA_UNIT_SLOTS] +", patch)
        body = patch[patch.index("+++ b/drivers/misc/dsa_graphics_memory.c"):
                     patch.index("+++ b/drivers/misc/dsa_print_documents.c")]
        # Bind finds the entry by its key, checks its offset and length, says "bound", fences,
        # and reads the key again: the renderer's revoke mirrors it.
        bind = body[body.index("+static long dsa_gfx_bind("):body.index("+static long dsa_gfx_release_grant(")]
        self.assertIn("slot = dsa_gfx_find(grant.key);", bind)
        self.assertIn("dsa_gfx_load(entry + DSA_GRANT_OFFSET_AT) != grant.offset", bind)
        bound = bind.index("| DSA_SLOT_BOUND);")
        self.assertLess(bound, bind.index("+\tsmp_mb();", bound))
        self.assertLess(bind.index("+\tsmp_mb();", bound),
                        bind.index("dsa_gfx_load(entry + DSA_GRANT_KEY_AT) != grant.key", bound))
        # One file holds a grant at a time.
        self.assertIn("xa_load(&dsa_gfx_bound, slot)", bind)
        # Letting go takes every mapping away before the slot says "released".
        let_go = body[body.index("+static void dsa_gfx_let_go("):body.index("+static u64 dsa_gfx_find(")]
        self.assertLess(let_go.index("unmap_mapping_range("), let_go.index("DSA_SLOT_RELEASED"))
        # Pages come in on a fault that checks the binding, never mapped ahead of it, and a
        # child does not inherit them.
        self.assertIn("+\t\tret = vmf_insert_pfn(", body)
        self.assertNotIn("remap_pfn_range", body)
        self.assertIn("VM_DONTCOPY", body)
        self.assertIn("+\tif (!(vma->vm_flags & VM_SHARED))", body)
        # Never the guest's RAM; the release slots of fixed regions are never granted.
        self.assertIn("IORESOURCE_SYSTEM_RAM", body)
        self.assertIn("grant.offset < dsa_gfx_ack_bytes", body)
        for ioctl in ["_IOR('D', 0x51, struct dsa_graphics_memory_info)",
                      "_IOW('D', 0x52, struct dsa_graphics_memory_grant)", "_IOW('D', 0x53, __u64)"]:
            self.assertIn(ioctl, body)

    def test_pr7_the_graphics_memory_device_names_the_memory_when_it_arrives(self):
        # On Windows the host gives the memory as a PCI device on Hyper-V's virtual PCI bus:
        # the driver binds to its exact ids and takes its three bars, with no word from init.
        patch = (PATCHES / "dsa-shared-memory.patch").read_text()
        body = patch[patch.index("+++ b/drivers/misc/dsa_graphics_memory.c"):
                     patch.index("+++ b/drivers/misc/dsa_print_documents.c")]
        for line in ["+#define DSA_GFX_PCI_VENDOR 0x1af4", "+#define DSA_GFX_PCI_DEVICE 0x10fd",
                     "+#define DSA_GFX_PCI_SUBVENDOR 0x1af4", "+#define DSA_GFX_PCI_SUBDEVICE 0x4447",
                     "+#define DSA_GFX_BAR_GRANTS 0", "+#define DSA_GFX_BAR_SLOTS 2",
                     "+#define DSA_GFX_BAR_DATA 4"]:
            self.assertIn(line, body)
        self.assertIn("PCI_DEVICE_SUB(DSA_GFX_PCI_VENDOR, DSA_GFX_PCI_DEVICE, DSA_GFX_PCI_SUBVENDOR,", body)
        self.assertIn("+\terr = pci_register_driver(&dsa_gfx_pci_driver);", body)
        probe = body[body.index("+static int dsa_gfx_probe("):body.index("+static const struct pci_device_id dsa_gfx_pci_ids[]")]
        self.assertIn("dsa_gfx_take(grants, grants_length, slots, slots_length, data, data_length, 0);", probe)
        # The window may be as large as the host's memory: it is never mapped whole, only each
        # bound grant, for as long as it is bound. The table is mapped a unit at a time.
        take = body[body.index("+static int dsa_gfx_take("):body.index("+static int dsa_gfx_take_regions(")]
        self.assertIn("err = dsa_gfx_map_unit(0);", take)
        self.assertNotIn("memremap(grants,", take)
        bind = body[body.index("+static long dsa_gfx_bind("):body.index("+static long dsa_gfx_release_grant(")]
        self.assertIn("binding->mapped = memremap(dsa_gfx_data_base + grant.offset, grant.length,", bind)
        let_go = body[body.index("+static void dsa_gfx_let_go("):body.index("+static u64 dsa_gfx_find(")]
        self.assertLess(let_go.index("unmap_mapping_range("), let_go.index("memunmap(binding->mapped);"))
        # Nothing polls for the device or the memory.
        for absent in ("msleep", "schedule_delayed_work", "mod_timer", "wait_event_timeout"):
            self.assertNotIn(absent, body)
        # Hyper-V's virtual PCI bus on both architectures (android.config is in both builds).
        for name in ("CONFIG_PCI=y", "CONFIG_PCI_HYPERV=y", "CONFIG_PCI_HYPERV_INTERFACE=y"):
            self.assertIn(name, CONFIG.read_text())
        build = (Path(__file__).parent / "build.sh").read_text()
        self.assertEqual(build.count('"$kernel_dir/android.config"'), 2)

    def test_pr7_the_driver_reads_the_grants_table_as_far_as_it_has_grown(self):
        # The table grows and shrinks by units with use: a bind reads entries only as far as
        # the header counts, maps a unit when the search reaches it, and unmaps the units past
        # the count, so the guest's mappings and bookkeeping follow use too.
        patch = (PATCHES / "dsa-shared-memory.patch").read_text()
        body = patch[patch.index("+++ b/drivers/misc/dsa_graphics_memory.c"):
                     patch.index("+++ b/drivers/misc/dsa_print_documents.c")]
        find = body[body.index("+static u64 dsa_gfx_find("):body.index("+static long dsa_gfx_bind(")]
        self.assertIn("dsa_gfx_load(dsa_gfx_grants + DSA_GRANTS_SLOTS_AT)", find)
        self.assertIn("dsa_gfx_units_max * DSA_UNIT_SLOTS - 1", find)
        self.assertIn("dsa_gfx_unmap_units_past(count);", find)
        self.assertIn("dsa_gfx_map_unit((slot + 1) / DSA_UNIT_SLOTS)", find)
        # The bound entries are kept by entry, not in a bitmap as large as the table may grow.
        self.assertIn("+static DEFINE_XARRAY(dsa_gfx_bound);", body)
        self.assertNotIn("bitmap_zalloc", body)
        # The unit size is the renderer's.
        header = (Path(__file__).parent.parent / "graphics" / "include" / "dsa_graphics_memory.h").read_text()
        self.assertIn("inline constexpr uint64_t kUnitSlots = 8192;", header)
        self.assertIn("+#define DSA_UNIT_TABLE_BYTES (DSA_UNIT_SLOTS * DSA_GRANT_ENTRY_BYTES)", body)
        self.assertIn("+#define DSA_UNIT_SLOT_BYTES (DSA_UNIT_SLOTS * DSA_RELEASE_SLOT_ENTRY_BYTES)", body)

    def test_nfr3_the_driver_tells_the_renderer_when_it_lets_go_of_a_revoked_grant(self):
        # A grant the renderer revoked while an app still held it comes back once the release
        # slot says so, and the regions carry no event: the renderer's trim looked every second
        # while any was held. The driver now says so on the renderer's process pipe port.
        patch = (PATCHES / "dsa-shared-memory.patch").read_text()
        body = patch[patch.index("+++ b/drivers/misc/dsa_graphics_memory.c"):
                     patch.index("+++ b/drivers/misc/dsa_print_documents.c")]
        header = (Path(__file__).parent.parent / "graphics" / "include" / "dsa_graphics_memory.h").read_text()
        # The words the renderer reads, and the port it serves processes on.
        self.assertIn("+#define DSA_GFX_NOTE_HELLO 101", body)
        self.assertIn("inline constexpr int32_t kReleaseNotesHello = 101;", header)
        self.assertIn('+#define DSA_GFX_NOTE_RELEASED 0x31525344 /* "DSR1" */', body)
        self.assertIn("inline constexpr uint32_t kReleasedNote = 0x31525344;", header)
        self.assertIn("+#define DSA_GFX_NOTE_PORT 5567", body)
        self.assertIn("+\t\t.svm_cid = VMADDR_CID_HOST,", body)
        # Letting go writes "released", fences, then reads the key, and only a revoked grant
        # (key zero) is told, from a work item, so letting go never waits on a socket.
        let_go = body[body.index("+static void dsa_gfx_let_go("):body.index("+static u64 dsa_gfx_find(")]
        released = let_go.index("| DSA_SLOT_RELEASED);")
        fence = let_go.index("+\tsmp_mb();", released)
        key = let_go.index("if (!dsa_gfx_load(dsa_gfx_entry(binding->slot) + DSA_GRANT_KEY_AT))", fence)
        self.assertLess(key, let_go.index("schedule_work(&dsa_gfx_note_work);", key))
        self.assertNotIn("kernel_sendmsg", let_go)
        # One short connection for each note: hello, the note, closed. None is kept open, which
        # would hold a renderer thread for as long as Android runs, and nothing retries on a timer.
        note = body[body.index("+static void dsa_gfx_note(struct work_struct *work)"):
                    body.index("+static DECLARE_WORK(dsa_gfx_note_work, dsa_gfx_note);")]
        self.assertLess(note.index("DSA_GFX_NOTE_HELLO"), note.index("DSA_GFX_NOTE_RELEASED"))
        self.assertLess(note.index("DSA_GFX_NOTE_RELEASED"), note.index("sock_release(sock);"))
        self.assertIn("sock_create_kern(&init_net, AF_VSOCK, SOCK_STREAM, 0, &sock)", note)
        self.assertIn(".msg_flags = MSG_NOSIGNAL", body)
        for absent in ("msleep", "schedule_delayed_work", "mod_timer", "static struct socket *"):
            self.assertNotIn(absent, body)
        # The vsock transports are built in on both architectures.
        for config in (CONFIG, CONFIG.with_name("android-arm64.config")):
            self.assertIn("CONFIG_VSOCKETS=y", config.read_text())

    def test_fr26_the_agent_maps_the_memory_the_host_shares_for_print_documents(self):
        # The agent reads an app's PDF straight into the slot the host named, and the host reads
        # it there: the driver maps the region for reading and writing, page by page on a fault,
        # never the guest's RAM, and a child does not inherit the mapping.
        self.assertIn("CONFIG_DSA_SHARED_REGIONS=y", CONFIG.read_text())
        patch = (PATCHES / "dsa-shared-memory.patch").read_text()
        self.assertIn("+obj-$(CONFIG_DSA_SHARED_MEMORY)\t+= dsa_print_documents.o", patch)
        self.assertIn("+obj-$(CONFIG_DSA_SHARED_REGIONS)\t+= dsa_shared_regions.o", patch)
        self.assertIn("+config DSA_SHARED_REGIONS", patch)
        body = patch[patch.index("+++ b/drivers/misc/dsa_print_documents.c"):
                     patch.index("+++ b/drivers/misc/dsa_shared_regions.c")]
        self.assertIn("+module_param_cb(print_documents, &dsa_print_ops, NULL, 0644);", body)
        self.assertIn('+\t.name = "dsa_print_documents",', body)
        self.assertIn('+#define DSA_PRINT_MAGIC "DSAPDOC1"', body)
        self.assertIn("IORESOURCE_SYSTEM_RAM", body)
        self.assertIn("+\treturn vmf_insert_pfn(", body)
        self.assertNotIn("remap_pfn_range", body)
        self.assertIn("VM_DONTCOPY", body)
        self.assertIn("+\tif (!(vma->vm_flags & VM_SHARED))", body)
        # The file says the region's length as its size, so the agent maps it as a file.
        self.assertIn("+\ti_size_write(inode, length);", body)
        regions = patch[patch.index("+++ b/drivers/misc/dsa_shared_regions.c"):]
        self.assertIn("+#define VIRTIO_ID_DSA_SHARED_REGIONS 63", regions)
        self.assertIn("virtio_get_shm_region(vdev, &region, DSA_REGION_PRINT_DOCUMENTS)", regions)
        self.assertIn("dsa_print_documents_attach(region.addr, region.len)", regions)

    def test_pr7_the_shared_memory_patch_hunks_count_their_lines(self):
        patch = (PATCHES / "dsa-shared-memory.patch").read_text()
        for header, body in re.findall(r"^(@@ -\d+(?:,\d+)? \+\d+(?:,\d+)? @@.*)\n((?:[ +-].*\n?)*)",
                                       patch, re.MULTILINE):
            old, new = re.match(r"@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@", header).groups()
            lines = [line for line in body.splitlines() if not line.startswith(("---", "+++"))]
            lines = lines[:next((i for i, l in enumerate(lines) if l.startswith("diff --git")), len(lines))]
            self.assertEqual(sum(1 for l in lines if l[:1] in " -"), int(old or 1), header)
            self.assertEqual(sum(1 for l in lines if l[:1] in " +"), int(new or 1), header)

    def test_fr32_the_host_memory_patch_hunks_count_their_lines(self):
        header = re.compile(r"^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@")
        old_left = new_left = 0
        current = None
        for line in (PATCHES / "dsa-host-memory.patch").read_text().splitlines():
            match = header.match(line)
            if match:
                self.assertEqual((old_left, new_left), (0, 0), current)
                current = line
                old_left = int(match.group(1) or 1)
                new_left = int(match.group(2) or 1)
                continue
            if old_left == 0 and new_left == 0:
                continue
            if line.startswith("+"):
                new_left -= 1
            elif line.startswith("-"):
                old_left -= 1
            else:
                old_left -= 1
                new_left -= 1
        self.assertEqual((old_left, new_left), (0, 0), current)

    def test_fr35_the_su_guard_is_built_in_and_hides_su_by_inode(self):
        # su exists only for the uids the host allows; the guard returns -ENOENT for any
        # other task, so an app that may not ask never finds su (INTENT D28).
        config = CONFIG.read_text()
        self.assertIn("CONFIG_DSA_SU_GUARD=y", config)
        self.assertIn("CONFIG_SECURITYFS=y", config)
        patch = (PATCHES / "dsa-su-guard-lsm.patch").read_text()
        self.assertIn("security/dsa_su/dsa_su.c", patch)
        self.assertIn("return -ENOENT;", patch)
        self.assertIn("LSM_HOOK_INIT(inode_permission", patch)
        self.assertIn("LSM_HOOK_INIT(bprm_creds_for_exec", patch)
        self.assertIn("securityfs_create_dir(\"dsa_su\"", patch)

    def test_fr35_the_su_guard_is_in_the_lsm_list_before_selinux(self):
        # A security module CONFIG_LSM does not name never initialises, and the guard must
        # answer before SELinux so a hidden su is a missing file, not a denial.
        match = re.search(r'^CONFIG_LSM="([^"]*)"$', CONFIG.read_text(), re.MULTILINE)
        self.assertIsNotNone(match, "android.config sets CONFIG_LSM")
        modules = match.group(1).split(",")
        self.assertIn("dsa_su", modules)
        self.assertIn("selinux", modules)
        self.assertLess(modules.index("dsa_su"), modules.index("selinux"))

    def test_fr35_a_disabled_guard_hides_su_from_every_uid(self):
        # With root elevation off, su is a missing file for every app; the guard switched
        # off never shows a watched su to all.
        patch = (PATCHES / "dsa-su-guard-lsm.patch").read_text()
        self.assertIn("+\tif (watched && dsa_su_state.enabled) {", patch)
        self.assertIn("+\tif (!watched || allowed)", patch)

    def test_fr35_a_missing_su_path_does_not_stop_the_rest_of_a_write(self):
        # The image keeps su at one of the watched paths; a path that does not exist is
        # skipped, and a write applies as a whole or not at all.
        patch = (PATCHES / "dsa-su-guard-lsm.patch").read_text()
        self.assertIn("+\tif (err == -ENOENT || err == -ENOTDIR)\n+\t\treturn 0;", patch)
        self.assertIn("+\t*next = dsa_su_state;", patch)
        self.assertIn("+\t\tdsa_su_state = *next;", patch)

    def test_fr35_the_su_guard_builds_against_the_pinned_kernel_and_has_an_lsm_slot(self):
        # The pinned tree declares securityfs in <linux/security.h> and has no
        # <linux/securityfs.h>. It sizes the LSM id list and every hook's static call slots
        # by the modules lsm_count.h knows, and panics at boot on a module it does not count.
        patch = (PATCHES / "dsa-su-guard-lsm.patch").read_text()
        self.assertNotIn("linux/securityfs.h", patch)
        self.assertIn("+#include <linux/security.h>", patch)
        self.assertIn("+++ b/include/linux/lsm_count.h", patch)
        self.assertIn("+#if IS_ENABLED(CONFIG_DSA_SU_GUARD)\n+#define DSA_SU_ENABLED 1,", patch)
        self.assertIn("+\t\tDSA_SU_ENABLED)", patch)

    def test_fr35_the_su_guard_patch_hunks_count_their_lines(self):
        # git apply refuses a hunk whose header miscounts its lines.
        header = re.compile(r"^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@")
        old_left = new_left = 0
        current = None
        for line in (PATCHES / "dsa-su-guard-lsm.patch").read_text().splitlines():
            match = header.match(line)
            if match:
                self.assertEqual((old_left, new_left), (0, 0), current)
                current = line
                old_left = int(match.group(1) or 1)
                new_left = int(match.group(2) or 1)
                continue
            if old_left == 0 and new_left == 0:
                continue
            if line.startswith("+"):
                new_left -= 1
            elif line.startswith("-"):
                old_left -= 1
            else:
                old_left -= 1
                new_left -= 1
        self.assertEqual((old_left, new_left), (0, 0), current)

    def test_nfr1_built_in_parts_the_guest_never_uses_are_left_out(self):
        # The kernel image stays resident for the VM's life. config-wsl builds these in for a
        # WSL distribution; the guest's disks, file systems and initramfs need none of them.
        lines = fragment_lines(CONFIG)
        for option in ["XFS_FS", "SQUASHFS", "ISO9660_FS", "UDF_FS", "EXT2_FS", "BLK_DEV_NVME",
                       "BLK_DEV_RAM", "KSM", "KALLSYMS_ALL"]:
            self.assertIn(f"# CONFIG_{option} is not set", lines)
        # What Android's storage does use stays built in.
        for option in ["CONFIG_EROFS_FS=y", "CONFIG_F2FS_FS=y"]:
            self.assertIn(option, lines)

    def test_nfr1_kernel_features_android_never_asks_for_are_left_out(self):
        # Built in by config-wsl on both architectures, resident for the VM's life, and never
        # used: bionic has no System V IPC or message queues, the guest never hibernates or
        # kexecs, loads no IMA policy, starts SELinux and not AppArmor, filters with legacy
        # iptables, has no VXLAN, AF_XDP, CD-ROM or SCSI generic users, and maps no hugetlbfs.
        lines = fragment_lines(CONFIG)
        for option in ["SYSVIPC", "POSIX_MQUEUE", "DEVMEM", "HIBERNATION", "KEXEC_FILE", "IMA",
                       "SECURITY_APPARMOR", "NF_TABLES", "VXLAN", "XDP_SOCKETS", "BLK_DEV_SR",
                       "CHR_DEV_SG", "HUGETLBFS"]:
            self.assertIn(f"# CONFIG_{option} is not set", lines)
        # What Android does use from the same areas stays: wake locks need suspend (not
        # hibernation), netd needs the legacy tables, and SELinux stays first among the LSMs.
        for option in ["CONFIG_PM_WAKELOCKS=y", "CONFIG_IP_NF_IPTABLES_LEGACY=y",
                       "CONFIG_IP6_NF_IPTABLES_LEGACY=y", "CONFIG_IP_NF_NAT=y",
                       "CONFIG_NETFILTER_XT_TARGET_REDIRECT=y"]:
            self.assertIn(option, lines)
        self.assertNotIn("# CONFIG_SUSPEND is not set", lines)
        self.assertNotIn("# CONFIG_TRANSPARENT_HUGEPAGE is not set", lines)
        # Every option named here is one both architectures have, so the merged configuration
        # of each keeps the line; the debug fragment decides none of them.
        debug = DEBUG_CONFIG.read_text()
        for option in ["SYSVIPC", "HIBERNATION", "KEXEC_FILE", "HUGETLBFS", "NF_TABLES"]:
            self.assertNotIn(f"CONFIG_{option}", debug)

    def test_nfr1_the_kernel_is_sized_for_a_small_vm_not_any_machine(self):
        # Processor and node counts bound static cpumasks and per-node arrays in every slab
        # cache; config-wsl's 512 CPUs and 1024 nodes cost memory a 4-processor VM never uses.
        lines = fragment_lines(CONFIG)
        self.assertIn("CONFIG_NR_CPUS=64", lines)
        self.assertIn("# CONFIG_NUMA is not set", lines)
        # Slab: merged caches and no per-CPU partial lists hold fewer partly used slabs.
        self.assertIn("CONFIG_SLAB_MERGE_DEFAULT=y", lines)
        self.assertIn("# CONFIG_SLUB_CPU_PARTIAL is not set", lines)
        # The function tracer's records, the VTs and the framebuffer layer (vkms's fbdev
        # buffer) are resident and unused.
        for option in ["FUNCTION_TRACER", "VT", "FB"]:
            self.assertIn(f"# CONFIG_{option} is not set", lines)
        self.assertIn("# CONFIG_KVM is not set", fragment_lines(ARM64_CONFIG))
        # What Android's tracing, netd and gralloc use stays.
        self.assertNotIn("# CONFIG_FTRACE is not set", lines)
        self.assertNotIn("# CONFIG_DEBUG_INFO_BTF is not set", lines)
        for option in ["CONFIG_DRM=y", "CONFIG_DRM_VKMS=y", "CONFIG_ANDROID_BINDER_IPC=y",
                       "CONFIG_MEMFD_CREATE=y", "CONFIG_SLUB_DEBUG=y"]:
            self.assertIn(option, lines)
        # The host gives the VM 4 processors unless the user sets more; NR_CPUS covers that.
        core = (Path(__file__).parents[1] / "host" / "core" / "src" / "host_config.rs").read_text()
        default = re.search(r"fn default_processors\(\) -> u32 \{\s*(\d+)", core)
        self.assertIsNotNone(default)
        self.assertLessEqual(int(default.group(1)), 64)

    def test_nfr1_debugfs_creates_no_files_in_the_shipped_kernel(self):
        # dev.39 with no app open held 2961 debugfs inodes (1904 KiB of debugfs_inode_cache,
        # kernel-memory-report.txt) and a dentry for each, pinned for the VM's life: blk-mq's
        # files for each of the 64 loop devices, binder's file for each process, and more. A
        # user build mounts debugfs only while it boots (init-debug.rc) and reads nothing from
        # it. With no access, debugfs_create_*() makes nothing and the file system is not
        # registered; "disallow mount" would still make every file.
        lines = fragment_lines(CONFIG)
        self.assertIn("CONFIG_DEBUG_FS_ALLOW_NONE=y", lines)
        self.assertIn("# CONFIG_DEBUG_FS_ALLOW_ALL is not set", lines)
        self.assertNotIn("# CONFIG_DEBUG_FS is not set", lines)
        for shipped in [ARM64_CONFIG, VIRTIO_CONFIG, DXG_CONFIG]:
            self.assertNotIn("DEBUG_FS_ALLOW", shipped.read_text(), shipped.name)
        # Android's tracing reads tracefs at /sys/kernel/tracing, which does not need debugfs.
        self.assertNotIn("# CONFIG_FTRACE is not set", lines)
        # The debug kernel reads /sys/kernel/debug/page_owner, so it turns debugfs back on.
        debug = fragment_lines(DEBUG_CONFIG)
        self.assertIn("CONFIG_DEBUG_FS_ALLOW_ALL=y", debug)
        self.assertIn("# CONFIG_DEBUG_FS_ALLOW_NONE is not set", debug)

    def test_nfr1_allocation_profiling_is_opt_in_and_the_report_can_read_it(self):
        profile = fragment_lines(PROFILE_CONFIG)
        self.assertIn("CONFIG_MEM_ALLOC_PROFILING=y", profile)
        for shipped in [CONFIG, ARM64_CONFIG, VIRTIO_CONFIG, DXG_CONFIG]:
            self.assertNotIn("MEM_ALLOC_PROFILING", shipped.read_text(), shipped.name)
        build = BUILD.read_text()
        self.assertIn('--memory-profile) extra+=("$kernel_dir/android-memory-profile.config")', build)
        self.assertNotRegex(build, r'fragments=\([^)]*android-memory-profile\.config')
        image = Path(__file__).parents[1] / "guest"
        self.assertIn('"/proc/allocinfo"', (image / "channeld" / "src" / "memory_report.rs").read_text())
        self.assertIn("(allow dsa_memory_report proc_allocinfo (file (read open getattr)))",
                      (image / "image" / "sepolicy" / "channeld.cil").read_text())

    def test_nfr1_zram_has_zstd_as_a_second_compressor_for_cold_pages(self):
        # The idle reclaim compresses what stays in zram again with zstd; without
        # multi-compression the kernel refuses the second compressor and keeps LZ4 alone.
        config = CONFIG.read_text()
        for option in ["CONFIG_ZRAM_BACKEND_LZ4=y", "CONFIG_ZRAM_BACKEND_ZSTD=y",
                       "CONFIG_ZRAM_DEF_COMP_LZ4=y", "CONFIG_ZRAM_MULTI_COMP=y"]:
            self.assertIn(option, config)

    def test_nfr1_reclaim_ages_pages_with_the_multi_generational_lru(self):
        # The guest's gradual trim reclaims a bounded amount of the coldest cache; without
        # MGLRU it cannot tell cold cache from the visible app's working set as well.
        config = CONFIG.read_text()
        self.assertIn("CONFIG_LRU_GEN=y", config)
        self.assertIn("CONFIG_LRU_GEN_ENABLED=y", config)

    def test_nfr1_the_slab_caches_can_be_read_one_by_one(self):
        # Without SLUB's debugging support there is no /proc/slabinfo, and the guest's
        # unreclaimable slab is one sum the memory measurement cannot break down. The support
        # stays idle: nothing turns its checks on.
        lines = fragment_lines(CONFIG)
        self.assertIn("CONFIG_SLUB_DEBUG=y", lines)
        self.assertIn("# CONFIG_SLUB_DEBUG_ON is not set", lines)

    def test_nfr1_anonymous_mappings_can_be_named_for_the_memory_measurement(self):
        # The guest Vulkan driver names its copies of host-visible memory; without this option
        # the name is refused and the copies stay in "Unknown" in dumpsys meminfo.
        self.assertIn("CONFIG_ANON_VMA_NAME=y", fragment_lines(CONFIG))

    def test_nfr1_a_read_only_ext4_mount_keeps_no_conversion_thread(self):
        # Android mounts every APEX package as a read-only ext4 image (about 75 with Google
        # Play), and each mount kept a rescuer thread for a conversion workqueue it can never
        # use. The patch makes the workqueue only for a mount that can write, or when one is
        # remounted read-write, and guards every other use of it.
        patch = (PATCHES / "ext4-rsv-conversion-read-only.patch").read_text()
        self.assertIn("+++ b/fs/ext4/super.c", patch)
        self.assertIn("+++ b/fs/ext4/page-io.c", patch)
        self.assertIn("+\tif (!sb_rdonly(sb) || !bdev_read_only(sb->s_bdev)) {", patch)
        self.assertIn("+static int ext4_alloc_rsv_conversion_wq(struct super_block *sb)", patch)
        # Remounting read-write makes it before the file system may write.
        self.assertIn("+\t\t\tif (!sbi->rsv_conversion_wq) {", patch)
        # Unmounting, syncing and a write's completion each cope with a mount without one.
        self.assertIn("+\tif (sbi->rsv_conversion_wq)\n+\t\tdestroy_workqueue(sbi->rsv_conversion_wq);", patch)
        self.assertIn("+\tif (sbi->rsv_conversion_wq)\n+\t\tflush_workqueue(sbi->rsv_conversion_wq);", patch)
        self.assertIn("+\tif (WARN_ON_ONCE(!wq))\n+\t\twq = system_unbound_wq;", patch)

    def test_nfr9_an_online_resize_leaves_new_inode_tables_unzeroed(self):
        # /data grows online to the host volume. Under noinit_itable (fstab.dsa) the upstream
        # resize zeroed every new group's whole inode table at once, which the host's sparse disk
        # file then held in full: about 3.1% of the growth (512-byte inodes, one per 16 KiB). The patch leaves the new tables
        # uninitialized, as mke2fs's lazy init does, without the zeroed mark.
        patch = (PATCHES / "ext4-resize-itable-uninit.patch").read_text()
        self.assertIn("+++ b/fs/ext4/resize.c", patch)
        self.assertIn("-			if (!test_opt(sb, INIT_INODE_TABLE))", patch)
        self.assertIn("-				flex_gd->bg_flags[i] |= EXT4_BG_INODE_ZEROED;", patch)
        # A file system without group checksums has no uninitialized tables; it keeps zeroing.
        self.assertIn(" 			flex_gd->bg_flags[i] = EXT4_BG_INODE_ZEROED;", patch)
        self.assertNotIn("+			flex_gd->bg_flags[i] |= EXT4_BG_INODE_ZEROED", patch)

    def test_nfr9_ext4_notifies_once_when_free_space_falls_below_the_watch(self):
        # The guest asks the host before its own writes use up a step of the free space the
        # host last gave it. The event is ext4's: the first allocation that leaves fewer free
        # clusters than /sys/fs/ext4/<device>/free_watch notifies it once and clears it.
        patch = (PATCHES / "ext4-free-watch.patch").read_text()
        for name in ("fs/ext4/ext4.h", "fs/ext4/balloc.c", "fs/ext4/sysfs.c"):
            self.assertIn(f"+++ b/{name}", patch)
        # Checked where every allocation claims its clusters, delayed or not.
        self.assertIn(" \t\tpercpu_counter_add(&sbi->s_dirtyclusters_counter, nclusters);\n"
                      "+\t\text4_free_watch_check(sbi);\n", patch)
        # Free as statfs counts it, notified once, from a context that may hold a spinlock.
        self.assertIn("+\tif (percpu_counter_read_positive(&sbi->s_freeclusters_counter) -", patch)
        self.assertIn("+\tif (atomic64_cmpxchg(&sbi->s_free_watch, watch, 0) == watch &&", patch)
        self.assertIn("+\t\tkernfs_notify(sbi->s_free_watch_kn);", patch)
        self.assertIn("+EXT4_ATTR_FUNC(free_watch, 0600);", patch)
        self.assertIn("+\tATTR_LIST(free_watch),", patch)
        self.assertIn('+\tsbi->s_free_watch_kn = sysfs_get_dirent(sbi->s_kobj.sd, "free_watch");', patch)
        self.assertIn("+\t\tsysfs_put(sbi->s_free_watch_kn);", patch)

    def test_nfr9_ext4_shows_the_host_volume_and_stops_at_the_hosts_room(self):
        # /data's statfs shows the host volume's size and what the host's room leaves free, and
        # no allocation takes the file system past that room, root's and the reserved blocks'
        # included, so a full host volume ends a write with ENOSPC rather than a disk error.
        # Every value is a sysfs file of the mount, 0 until written, and 0 is upstream's ext4.
        patch = (PATCHES / "ext4-host-space.patch").read_text().replace("\r\n", "\n")
        for name in ("fs/ext4/ext4.h", "fs/ext4/balloc.c", "fs/ext4/mballoc.c", "fs/ext4/resize.c",
                     "fs/ext4/super.c", "fs/ext4/sysfs.c"):
            self.assertIn(f"+++ b/{name}", patch)
        for attribute, mode in (("host_volume_bytes", "0600"), ("use_limit_bytes", "0600"),
                                ("used_bytes", "0444"), ("fs_free_bytes", "0444"),
                                ("uncounted_bytes", "0444")):
            self.assertIn(f"+EXT4_ATTR_FUNC({attribute}, {mode});", patch)
            self.assertIn(f"+\tATTR_LIST({attribute}),", patch)
        # In use is every cluster less the free ones no write claimed, the metadata's too, but
        # for what a growth's groups take (s_uncounted). A claim, statfs and the sysfs files
        # read it through one function, so they cannot disagree.
        self.assertIn("+\t\tcounted = (s64)EXT4_B2C(sbi, ext4_blocks_count(sbi->s_es)) -\n"
                      "+\t\t\t  READ_ONCE(sbi->s_uncounted);\n"
                      "+\t} while (read_seqretry(&sbi->s_space_lock, seq));\n"
                      "+\treturn counted - *free + *dirty;", patch)
        self.assertEqual(patch.count("ext4_in_use_clusters(sbi, &"), 5)
        # A resize raises the block count and the free clusters in one write of s_space_lock:
        # between the two, the new blocks would look used, and the host's room gone.
        resize = patch[patch.index("+++ b/fs/ext4/resize.c"):patch.index("+++ b/fs/ext4/super.c")]
        begin = resize.index("+\twrite_seqlock(&sbi->s_space_lock);\n"
                             " \text4_blocks_count_set(es, ext4_blocks_count(es) + blocks_count);")
        end = resize.index(" \tpercpu_counter_add(&sbi->s_freeinodes_counter,\n"
                           " \t\t\t   EXT4_INODES_PER_GROUP(sb) * flex_gd->count);\n"
                           "+\twrite_sequnlock(&sbi->s_space_lock);")
        self.assertLess(begin, end)
        # The end of a last group that was not whole is uncounted until its blocks are free,
        # which takes reads of the disk and may fail.
        self.assertIn("+\tEXT4_SB(sb)->s_uncounted += EXT4_NUM_B2C(EXT4_SB(sb), add);", resize)
        self.assertIn(" \tpercpu_counter_add(&sbi->s_freeclusters_counter,\n \t\t\t   changed);\n"
                      "+\tsbi->s_uncounted -= changed;\n"
                      "+\twrite_sequnlock(&sbi->s_space_lock);", patch)
        # The limit is checked in ext4_has_free_clusters, every allocation's one gate: what it
        # leaves is the free space upstream's checks see after it, so apps stop where statfs
        # shows nothing available, the reserved blocks stay for root and reserved_disk, and
        # they cannot pass it either. Only metadata a write in flight must have
        # (EXT4_MB_USE_RESERVED) may use the reserved pool past it.
        gate = patch[patch.index("static int ext4_has_free_clusters"):]
        limit_check = gate.index(
            "+\t\tfree_clusters = min_t(s64, free_clusters,\n"
            "+\t\t\t\t      limit + dirty_clusters - in_use);")
        self.assertLess(limit_check, gate.index("Check whether we have space after accounting"))
        self.assertIn("+\t\tif (flags & EXT4_MB_USE_RESERVED)\n+\t\t\tlimit += resv_clusters;", gate)
        # statfs: free is what the limit leaves, as far as the file system has it or can grow
        # to it; the size is the host volume's; the reserved blocks come off what is available.
        self.assertIn("+\tif (!limit)\n+\t\treturn;", patch)
        self.assertIn("+\troom = min(free + groups * group_blocks, limit > used ? limit - used : 0);", patch)
        self.assertIn("+\tbuf->f_bavail = room > reserved ? room - reserved : 0;", patch)
        self.assertIn("+\tbuf->f_blocks = max(volume ? volume : ext4_blocks_count(es), used + room);", patch)
        self.assertIn("+\text4_statfs_host(sb, buf, resv_blocks);", patch)
        # The growth patch fills in the groups the file system can still grow by.
        self.assertIn("+\tu64 free, used, room, reserved, groups = 0, group_blocks = 0;", patch)
        # The free space watch follows the room once a limit is set, and a new limit checks it.
        self.assertIn("+\tif (atomic64_read(&sbi->s_use_limit))\n+\t\tfree = ext4_host_room_clusters(sbi);", patch)
        self.assertIn("+\t/* A new limit moves the free space the watch looks at. */\n"
                      "+\text4_free_watch_check(sbi);", patch)

    def test_nfr9_ext4_grows_on_demand_before_an_allocation_fails(self):
        # /data starts small and the kernel grows it online, by itself, up to its partition,
        # while the host's room lets it hold more: ahead of the writes when fewer than
        # grow_below_bytes are free (a work item), and where a failed allocation is retried,
        # before ENOSPC, so whatever statfs showed free can be written however large the request.
        patch = (PATCHES / "ext4-on-demand-grow.patch").read_text().replace("\r\n", "\n")
        for name in ("fs/ext4/ext4.h", "fs/ext4/balloc.c", "fs/ext4/ioctl.c", "fs/ext4/resize.c",
                     "fs/ext4/super.c", "fs/ext4/sysfs.c"):
            self.assertIn(f"+++ b/{name}", patch)
        for attribute in ("grow_below_bytes", "grow_step_bytes"):
            self.assertIn(f"+EXT4_ATTR_FUNC({attribute}, 0600);", patch)
            self.assertIn(f"+\tATTR_LIST({attribute}),", patch)
        # The retry point grows it only without a journal handle (resize starts its own).
        self.assertIn("+\tif (!ext4_journal_current_handle() && ext4_grow_on_demand(sb, true) > 0)\n"
                      "+\t\treturn 1;", patch)
        # Each successful claim checks whether a step is due; the work is queued once.
        self.assertIn(" \t\text4_free_watch_check(sbi);\n+\t\text4_grow_check(sbi);", patch)
        self.assertIn("+\tif (!test_and_set_bit(EXT4_GROW_QUEUED, &sbi->s_grow_flags))\n"
                      "+\t\tqueue_work(system_unbound_wq, &sbi->s_grow_work);", patch)
        # The work never waits on a frozen file system, and unmount cancels it.
        self.assertIn("+\tif (!(sb->s_flags & SB_ACTIVE) || !sb_start_write_trylock(sb))", patch)
        self.assertIn("+\tcancel_work_sync(&sbi->s_grow_work);", patch)
        # The resize lock: the growth runs without the caller's CAP_SYS_RESOURCE, a growth
        # waiting for another resize wakes when it ends, and the resize is flushed to the
        # journal as EXT4_IOC_RESIZE_FS does.
        self.assertIn("+int __ext4_resize_begin(struct super_block *sb)", patch)
        self.assertEqual(patch.count("+\twake_up_bit("), 2)
        self.assertIn("+\t\tif (wait_on_bit(&sbi->s_ext4_flags, EXT4_FLAGS_RESIZING,\n"
                      "+\t\t\t\tTASK_KILLABLE))", patch)
        self.assertIn("+\t\terr2 = jbd2_journal_flush(sbi->s_journal, 0);", patch)
        # Whole groups, at most to the end of the partition, never shrinking.
        self.assertIn("+\ttarget = first + (target - first) / EXT4_BLOCKS_PER_GROUP(sb) *", patch)
        self.assertIn("+\tif (target <= blocks) {", patch)
        # A growth keeps the reserved blocks at fstab's fixed size instead of a share of it.
        self.assertIn("+\tif (!READ_ONCE(sbi->s_grow_keeps_reserved)) {\n"
                      "+\t\text4_r_blocks_count_set(es, ext4_r_blocks_count(es) +", patch)
        # What a growth takes for its own metadata, 256 MiB for each 8 GiB, is not in use as
        # the host's room counts it: statfs showed it free. The limit itself is the host's
        # alone to set, or a growth and a new limit would race.
        self.assertIn("+\t\tsbi->s_uncounted += EXT4_NUM_B2C(sbi, blocks_count - free_blocks);", patch)
        self.assertNotRegex(patch, r"atomic64_(add|sub|set)\w*\([^;]*s_use_limit")
        # A failed growth is not tried at every allocation; a new value tries it again.
        self.assertIn("+\t\tset_bit(EXT4_GROW_FAILED, &sbi->s_grow_flags);", patch)
        self.assertIn("+\tclear_bit(EXT4_GROW_FAILED, &sbi->s_grow_flags);", patch)
        # statfs counts the groups it can still grow by as free, up to the host's room.
        self.assertIn("+\tgroups = ext4_growable_groups(sb, &group_blocks);", patch)
        # The kernel log says each growth, which the boot checks read.
        self.assertIn('+\text4_msg(sb, KERN_INFO, "grew on demand from %llu to %llu blocks",', patch)

    def test_nfr9_the_growth_patch_applies_after_the_host_space_patch(self):
        # The patches stack in name order (apply-patches.sh): the growth patch changes lines
        # the host space patch adds, and the free space watch comes before both.
        names = sorted(p.name for p in PATCHES.glob("ext4-*.patch"))
        self.assertLess(names.index("ext4-free-watch.patch"), names.index("ext4-host-space.patch"))
        self.assertLess(names.index("ext4-host-space.patch"), names.index("ext4-on-demand-grow.patch"))

    def test_nfr9_the_debug_kernel_proves_the_growths_lock_order(self):
        # The debug kernel (Kernel test's debug input) runs the growth under lockdep once.
        self.assertIn("CONFIG_PROVE_LOCKING=y", fragment_lines(DEBUG_CONFIG))
        for shipped in [CONFIG, ARM64_CONFIG, VIRTIO_CONFIG, DXG_CONFIG]:
            self.assertNotIn("CONFIG_PROVE_LOCKING=y", fragment_lines(shipped), shipped.name)

    def test_nfr1_the_ext4_patch_hunks_count_their_lines(self):
        # git apply refuses a hunk whose header miscounts its lines.
        header = re.compile(r"^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@")
        old_left = new_left = 0
        current = None
        lines = []
        for name in ("ext4-rsv-conversion-read-only.patch", "ext4-resize-itable-uninit.patch",
                     "ext4-free-watch.patch", "ext4-host-space.patch",
                     "ext4-on-demand-grow.patch"):
            lines += (PATCHES / name).read_text().splitlines()
        for line in lines:
            match = header.match(line)
            if match:
                self.assertEqual((old_left, new_left), (0, 0), current)
                current = line
                old_left = int(match.group(1) or 1)
                new_left = int(match.group(2) or 1)
                continue
            if old_left == 0 and new_left == 0:
                continue
            if line.startswith("+"):
                new_left -= 1
            elif line.startswith("-"):
                old_left -= 1
            else:
                old_left -= 1
                new_left -= 1
        self.assertEqual((old_left, new_left), (0, 0), current)

    def test_pr6_the_kernel_reads_the_bootconfig_that_carries_the_boot_secret(self):
        # Without it the kernel ignores the bootconfig the host appends to the initrd, the
        # guest's control daemon finds no secret, and the session never becomes active.
        self.assertIn("CONFIG_BOOT_CONFIG=y", CONFIG.read_text())

    def test_fr1_netd_firewall_and_traffic_rules_are_built_in(self):
        # The image ships no kernel modules, and netd exits when it cannot create the
        # iptables filter and mangle tables; init then restarts zygote with it.
        config = CONFIG.read_text()
        for option in [
            "CONFIG_IP_NF_FILTER=y",
            "CONFIG_IP_NF_MANGLE=y",
            "CONFIG_IP_NF_NAT=y",
            "CONFIG_IP6_NF_FILTER=y",
            "CONFIG_IP6_NF_MANGLE=y",
            "CONFIG_NETFILTER_XT_MATCH_CONNMARK=y",
            "CONFIG_NETFILTER_XT_TARGET_MARK=y",
            "CONFIG_NETFILTER_XT_TARGET_IDLETIMER=y",
            "CONFIG_NET_SCH_INGRESS=y",
            "CONFIG_XFRM_USER=y",
        ]:
            self.assertIn(option, config)

    def test_fr25_an_arm_translation_package_can_be_mounted_and_run(self):
        # init mounts the package's erofs image from its file, binds it into /system, and
        # registers its translator for ARM64 executables in binfmt_misc. The Google apps
        # image is laid over with overlayfs.
        config = CONFIG.read_text()
        for option in ["CONFIG_EROFS_FS=y", "CONFIG_EROFS_FS_BACKED_BY_FILE=y", "CONFIG_OVERLAY_FS=y",
                       "CONFIG_BINFMT_MISC=y"]:
            self.assertIn(option, config)

    def test_nfr2_fr25_fr32_the_images_are_mounted_from_their_files_without_a_loop_device(self):
        # A loop device kept every page read from the Google apps or the translation image
        # twice: once in erofs's page cache and once in the image file's own. erofs mounts an
        # image file itself from Linux 6.12, and its directio option, which the scripts give,
        # is in the same release.
        lines = fragment_lines(CONFIG)
        self.assertIn("CONFIG_EROFS_FS=y", lines)
        self.assertIn("CONFIG_EROFS_FS_BACKED_BY_FILE=y", lines)
        tag = Path(__file__).with_name("wsl-kernel.tag").read_text().strip()
        version = re.search(r"(\d+)\.(\d+)", tag)
        self.assertIsNotNone(version, tag)
        self.assertGreaterEqual((int(version.group(1)), int(version.group(2))), (6, 12), tag)
        image = Path(__file__).parent.parent / "guest" / "image"
        # Each image is a file on the user's add-on disk (and, for one boot after an update, the
        # copy an older DSA kept in /data), or the default translator in /system.
        images = {
            "dsa-gapps.rc": ["/mnt/dsa-addons/gapps.img", "/data/vendor/dsa/gapps/system.img"],
            "dsa-arm-translation.rc": ["/mnt/dsa-addons/arm-translation.img",
                                       "/data/vendor/dsa/arm-translation/system.img",
                                       "/system/etc/dsa/arm-translation/default.img"],
            # Widevine mounts the add-on disk itself, at a point of its own, before apexd-bootstrap.
            "dsa-widevine-early.rc": ["/mnt/vendor/dsa-widevine-disk/widevine.img"],
        }
        # In the host's direct-mapped mode each add-on image is mounted from its own partition on
        # the persistent memory the add-on disk is then, with DAX, so it is not read into a cache.
        partitions = {"dsa-gapps.rc": "/dev/block/by-name/dsa_gapps",
                      "dsa-arm-translation.rc": "/dev/block/by-name/dsa_arm_translation",
                      "dsa-widevine-early.rc": "/dev/block/by-name/dsa_widevine"}
        for name, files in images.items():
            mounts = [line.split() for line in (image / name).read_text().splitlines()
                      if line.strip().startswith("mount erofs ")
                      and line.split()[2] != "/dev/block/by-name/dsa_addons"]
            mapped = [words for words in mounts if words[2] == partitions[name]]
            self.assertEqual(len(mapped), 1, name)
            self.assertIn("dax=always", mapped[0][-1].split(","), name)
            mounts = [words for words in mounts if words not in mapped]
            self.assertEqual(sorted(words[2] for words in mounts), sorted(files), name)
            for words in mounts:
                self.assertNotIn("loop@", " ".join(words), name)
                # The kernel gets only the last argument that is not one of init's flags, so
                # directio shares it with the SELinux contexts.
                self.assertIn("directio", words[-1].split(","), name)
        # The add-on disk itself is an erofs partition the kernel mounts from its block device.
        disk = [line.split() for line in (image / "dsa-addons.rc").read_text().splitlines()
                if line.strip().startswith("mount erofs ")]
        self.assertEqual([words[2] for words in disk], ["/dev/block/by-name/dsa_addons"])
        # The loop driver stays for apexd.
        self.assertIn("CONFIG_BLK_DEV_LOOP=y", lines)

    def test_nfr1_the_system_images_can_be_mapped_from_persistent_memory_with_dax(self):
        # With the direct-mapped system setting the host attaches the read-only disks as
        # persistent memory (Hyper-V's through ACPI NFIT, virtio-pmem under KVM), and erofs maps
        # their files with dax=always instead of caching them in the guest.
        lines = fragment_lines(CONFIG)
        for option in ["CONFIG_ACPI_NFIT=y", "CONFIG_LIBNVDIMM=y", "CONFIG_BLK_DEV_PMEM=y",
                       "CONFIG_VIRTIO_PMEM=y", "CONFIG_ZONE_DEVICE=y", "CONFIG_DAX=y",
                       "CONFIG_FS_DAX=y", "CONFIG_EROFS_FS=y"]:
            self.assertIn(option, lines)
        # dm-linear carries DAX for the logical partitions; dm-verity cannot, so the image's
        # direct-mapped table verifies nothing itself (the host checks the disk instead).
        patch = (PATCHES / "pmem-dax.patch").read_text()
        self.assertIn("drivers/acpi/nfit/core.c", patch)
        # A raw namespace on Hyper-V gets page structs, which DAX needs, without a pfn info
        # block the read-only device could not hold.
        self.assertIn("+\t\tset_bit(ND_REGION_PAGEMAP, &ndr_desc->flags);", patch)
        # The NVDIMM bus sits below the platform device "nfit", which the image names as a boot
        # device, so first stage init makes by-name links for the persistent memory disk.
        self.assertIn('platform_device_register_simple("nfit", PLATFORM_DEVID_NONE,', patch)
        self.assertIn("nvdimm_bus_register(acpi_nfit_bus_parent(dev),", patch)
        self.assertIn("+#include <linux/platform_device.h>", patch)
        # virtio-pmem's bus moves below the platform device "virtio-pmem" the same way: the VMM
        # picks a pmem device's PCI slot itself, so the slot cannot be named as a boot device.
        self.assertIn("drivers/nvdimm/virtio_pmem.c", patch)
        self.assertIn('platform_device_register_simple("virtio-pmem",', patch)
        self.assertIn("nvdimm_bus_register(virtio_pmem_bus_parent(vdev),", patch)

    def test_nfr1_persistent_memory_disks_are_read_only_in_the_guest(self):
        # Every persistent memory device in the guest is a disk image the host maps read only,
        # so its region is read only and the pmem driver marks its disk read only: a write
        # fails in the guest rather than reaching the host's mapping, as on the read-only SCSI
        # disk outside the direct-mapped mode.
        patch = (PATCHES / "pmem-dax.patch").read_text().replace("\r\n", "\n")
        self.assertIn("+\tND_REGION_READONLY = 5,", patch)
        self.assertIn("+\tif (test_bit(ND_REGION_READONLY, &ndr_desc->flags))\n+\t\tro = 1;", patch)
        self.assertIn("+\t\tset_bit(ND_REGION_READONLY, &ndr_desc->flags);", patch)
        self.assertIn("+\tset_bit(ND_REGION_READONLY, &ndr_desc.flags);", patch)

    def test_nfr1_the_pmem_patch_hunks_count_their_lines(self):
        text = (PATCHES / "pmem-dax.patch").read_text().replace("\r\n", "\n")
        hunks = re.split(r"(?m)^(@@ -\d+,(\d+) \+\d+,(\d+) @@.*)$", text)
        self.assertGreater(len(hunks), 1)
        for at in range(1, len(hunks), 4):
            old, new = int(hunks[at + 1]), int(hunks[at + 2])
            body = [line for line in hunks[at + 3].strip("\n").split("\n")
                    if not line.startswith(("diff --git ", "--- a/", "+++ b/"))]
            self.assertEqual(sum(1 for line in body if line[:1] in (" ", "-")), old, hunks[at])
            self.assertEqual(sum(1 for line in body if line[:1] in (" ", "+")), new, hunks[at])

    def test_nfr1_a_persistent_memory_region_maps_only_the_disk_image_it_holds(self):
        # Hyper-V sizes every persistent memory device of a VM like the largest one, so the
        # 370 MiB add-on disk sat in a 2422 MiB region and the guest kept page structs for all
        # of it (32 MiB for nothing). On a read-only region the pmem driver maps only the disk
        # image the region's GPT describes, and says in the boot log what it mapped.
        patch = (PATCHES / "pmem-disk-image-size.patch").read_text().replace("\r\n", "\n")
        self.assertIn("drivers/nvdimm/pmem.c", patch)
        self.assertIn("+static u64 pmem_disk_image_bytes(struct nd_namespace_common *ndns,", patch)
        self.assertIn("+\t\t     test_bit(ND_REGION_READONLY, &nd_region->flags);", patch)
        self.assertIn("-\t\tpmem->pgmap.range.end = res->end;\n"
                      "+\t\tpmem->pgmap.range.end = res->start + pmem->size - 1;", patch)
        # The size comes only from a GPT header whose checksum holds and whose disk ends inside
        # the region; the mapping can only shrink, and stays a whole number of sections.
        self.assertIn("+\tif ((crc32_le(~0U, sector, header_size) ^ ~0U) != crc)", patch)
        self.assertIn("+\tif (alternate < 2 || alternate >= namespace_bytes / SECTOR_SIZE)", patch)
        self.assertIn("+\t\tu64 mapped = min_t(u64, ALIGN(image_bytes, memremap_compat_align()),", patch)
        self.assertIn("+\tselect CRC32", patch)
        # What the PC check reads from the console log.
        self.assertIn('"maps %llu MiB of its %llu MiB region: the disk image its GPT describes\\n"', patch)
        self.assertIn('"maps all %llu MiB of its region: no GPT tells the disk image\'s size\\n"', patch)
        # It reads the read-only flag pmem-dax.patch adds, so it applies after it.
        names = sorted(p.name for p in PATCHES.glob("*.patch"))
        self.assertLess(names.index("pmem-dax.patch"), names.index("pmem-disk-image-size.patch"))
        self.assert_hunks_count_their_lines("pmem-disk-image-size.patch")

    def assert_hunks_count_their_lines(self, name):
        text = (PATCHES / name).read_text().replace("\r\n", "\n")
        hunks = re.split(r"(?m)^(@@ -\d+,(\d+) \+\d+,(\d+) @@.*)$", text)
        self.assertGreater(len(hunks), 1, name)
        for at in range(1, len(hunks), 4):
            old, new = int(hunks[at + 1]), int(hunks[at + 2])
            body = [line for line in hunks[at + 3].strip("\n").split("\n")
                    if not line.startswith(("diff --git ", "--- a/", "+++ b/"))]
            self.assertEqual(sum(1 for line in body if line[:1] in (" ", "-")), old,
                             f"{name}: {hunks[at]}")
            self.assertEqual(sum(1 for line in body if line[:1] in (" ", "+")), new,
                             f"{name}: {hunks[at]}")

    def test_nfr1_the_network_adapter_keeps_a_desktop_sized_receive_buffer(self):
        # hv_netvsc's receive buffer is guest memory (vmalloc) for as long as the adapter
        # exists. Upstream's 16 MiB is a server's; a desktop VM behind the host's NAT keeps 4.
        patch = (PATCHES / "hv-netvsc-desktop-buffers.patch").read_text().replace("\r\n", "\n")
        self.assertIn("-#define NETVSC_RECEIVE_BUFFER_DEFAULT\t\t(1024 * 1024 * 16)\n", patch)
        self.assertIn("+#define NETVSC_RECEIVE_BUFFER_DEFAULT\t\t(1024 * 1024 * 4)\n", patch)
        # The command line can give a new adapter another size (hv_netvsc.recv_buffer_kb), so
        # throughput can be compared without another kernel; it stays within the host's limits.
        self.assertIn("+module_param(recv_buffer_kb, uint, 0444);", patch)
        self.assertIn("+\t\tdev_info->recv_sections = netvsc_default_rx_sections();", patch)
        self.assertIn("+\treturn clamp_t(u64, sections, NETVSC_MIN_RX_SECTIONS,", patch)
        # The boot log says what the adapter holds, for the measurement.
        self.assertIn('+\tnetdev_info(ndev, "receive buffer %u KiB (%u sections of %u bytes), '
                      'send buffer %u KiB (%u sections of %u bytes), ring %u KiB each way for '
                      'each channel\\n",', patch)
        # The send buffer keeps upstream's 1 MiB: the patch does not touch it.
        self.assertNotIn("NETVSC_SEND_BUFFER_DEFAULT\t\t(1024 * 1024 *", patch)
        self.assertIn("CONFIG_HYPERV_NET=y", fragment_lines(CONFIG))
        self.assert_hunks_count_their_lines("hv-netvsc-desktop-buffers.patch")

    def test_fr1_binder_device_nodes_are_created_for_android_init(self):
        config = CONFIG.read_text()
        self.assertIn('CONFIG_ANDROID_BINDER_DEVICES="binder,hwbinder,vndbinder"', config)

    def test_fr1_fbe_file_name_encryption_supports_aes_hctr2(self):
        config = CONFIG.read_text()
        self.assertIn("CONFIG_CRYPTO_HCTR2=y", config)

    def test_fr1_dm_verity_can_check_blake2b_hash_trees_in_first_stage(self):
        # The image's system_ext hash tree uses blake2b-256; first stage init sets up its
        # verity device before any module can load, so the hash must be built in.
        config = CONFIG.read_text()
        self.assertIn("CONFIG_CRYPTO_BLAKE2B=y", config)

    def test_fr1_dm_verity_is_built_in_because_first_stage_loads_no_modules(self):
        # WSL's arm64 configuration builds dm-verity as a module (its x86_64 one builds it in).
        # The guest ships no modules, so without these lines first stage init stops with
        # "verity: unknown target type" and reboots.
        config = CONFIG.read_text().splitlines()
        self.assertIn("CONFIG_DM_VERITY=y", config)
        self.assertIn("CONFIG_DM_BUFIO=y", config)

    def test_pr3_hyper_v_socket_transport_is_built_into_the_guest_kernel(self):
        config = CONFIG.read_text()
        self.assertIn("CONFIG_VSOCKETS=y", config)
        self.assertIn("CONFIG_HYPERV_VSOCKETS=y", config)

    def test_fr29_host_folders_can_be_mounted_with_9p_over_a_socket(self):
        config = CONFIG.read_text()
        self.assertIn("CONFIG_NET_9P=y", config)
        # trans=fd: the guest's daemon hands the kernel a Hyper-V socket to speak 9P on.
        self.assertIn("CONFIG_NET_9P_FD=y", config)
        self.assertIn("CONFIG_9P_FS=y", config)

    def test_fr28_the_synthetic_network_adapter_and_virt_wifi_are_built_in(self):
        # The host attaches a Hyper-V synthetic adapter; hv_netvsc drives it, and virt_wifi
        # shows it to Android as Wi-Fi. Both architectures need them, and the arm64 fragment
        # names hv_netvsc as well.
        config = CONFIG.read_text().splitlines()
        for option in ["CONFIG_HYPERV_NET=y", "CONFIG_WIRELESS=y", "CONFIG_CFG80211=y",
                       "CONFIG_WLAN=y", "CONFIG_VIRT_WIFI=y"]:
            self.assertIn(option, config)
        self.assertIn("CONFIG_HYPERV_NET=y", ARM64_CONFIG.read_text().splitlines())

    def test_nfr2_pr3_the_graphics_driver_can_ask_which_pages_an_app_wrote(self):
        # The guest Vulkan driver finds what an app wrote into its copies of host-visible
        # memory with userfaultfd's asynchronous write protection and PAGEMAP_SCAN. Without
        # them it hashes all of the app's mapped memory at every submit.
        lines = fragment_lines(CONFIG)
        for option in ["CONFIG_USERFAULTFD=y", "CONFIG_HAVE_ARCH_USERFAULTFD_WP=y",
                       "CONFIG_PTE_MARKER_UFFD_WP=y", "CONFIG_PROC_PAGE_MONITOR=y"]:
            self.assertIn(option, lines)
        # Soft-dirty bits exist on x86_64 only; a line for them in the common fragment would
        # fail the arm64 build's check that every line took effect.
        self.assertNotIn("CONFIG_MEM_SOFT_DIRTY=y", lines)
        self.assertNotIn("CONFIG_MEM_SOFT_DIRTY=y", fragment_lines(ARM64_CONFIG))
        # PAGEMAP_SCAN came with Linux 6.7, and the kernel is newer.
        tag = Path(__file__).with_name("wsl-kernel.tag").read_text().strip()
        version = re.search(r"(\d+)\.(\d+)", tag)
        self.assertGreaterEqual((int(version.group(1)), int(version.group(2))), (6, 7), tag)

    def test_pr3_vgem_is_built_into_the_guest_kernel(self):
        config = CONFIG.read_text()
        self.assertIn("CONFIG_DRM=y", config)
        self.assertIn("CONFIG_DRM_VGEM=y", config)

    def test_pr3_minigbm_has_a_drm_device_it_can_allocate_from(self):
        # The image's minigbm has no vgem backend; on a VM without virtio-gpu it allocates
        # dumb buffers from a vkms card node, which must exist before the allocator starts.
        config = CONFIG.read_text()
        self.assertIn("CONFIG_DRM_VKMS=y", config)

    def test_fr5_real_time_display_and_input_threads_preempt_the_kernel(self):
        # config-wsl has PREEMPT_NONE; a woken vsync thread would wait for kernel code to
        # reach a voluntary reschedule.
        config = CONFIG.read_text()
        self.assertIn("# CONFIG_PREEMPT_NONE is not set", config)
        self.assertIn("CONFIG_PREEMPT=y", config)

    def test_nfr2_free_guest_pages_are_reported_to_hyper_v(self):
        # The host gets the guest's freed memory back only through the balloon driver's free
        # page reporting, in the blocks compaction makes.
        config = CONFIG.read_text()
        for option in ["CONFIG_HYPERV_BALLOON=y", "CONFIG_PAGE_REPORTING=y", "CONFIG_COMPACTION=y"]:
            self.assertIn(option, config)

    def test_nfr2_freed_pages_are_reported_to_the_host_without_a_delay(self):
        # Upstream waits two seconds before each reporting pass and again after each pass that
        # used up its budget, so a large free reached the host over many seconds. The patch
        # makes every pass start at once, for Hyper-V's and virtio's balloon alike.
        for path in [CONFIG, VIRTIO_CONFIG]:
            self.assertIn("CONFIG_PAGE_REPORTING=y", path.read_text())
        patch = (PATCHES / "page-reporting-no-delay.patch").read_text()
        self.assertIn("+++ b/mm/page_reporting.c", patch)
        self.assertIn("-#define PAGE_REPORTING_DELAY	(2 * HZ)", patch)
        self.assertIn("+#define PAGE_REPORTING_DELAY	msecs_to_jiffies(page_reporting_delay_ms)", patch)
        # 0 unless the command line says otherwise.
        self.assertIn("+static unsigned int page_reporting_delay_ms __read_mostly;", patch)

    def test_nfr1_the_host_can_set_a_short_reporting_delay_against_churn(self):
        # A video frees and allocates its pictures many times a second; reported at once,
        # each was taken back by the host and faulted in again. The delay is a parameter the
        # host sets on the command line (page_reporting.delay_ms), writable at run time.
        patch = (PATCHES / "page-reporting-no-delay.patch").read_text()
        self.assertIn("+module_param_named(delay_ms, page_reporting_delay_ms, uint, 0644);", patch)
        # The patch that follows names the same line as its context, so the series applies.
        stats = (PATCHES / "page-reporting-stats.patch").read_text()
        self.assertIn(" #define PAGE_REPORTING_DELAY	msecs_to_jiffies(page_reporting_delay_ms)", stats)

    def test_nfr2_every_free_page_can_be_reported_to_the_host_again(self):
        # A host that faults guest memory in clusters takes reported free neighbours back in
        # with a page the guest touches again; the guest marks them reported and never offers
        # them again. The parameter empties the per-CPU lists, forgets the marks and starts a
        # pass. It applies after the patch that removes the reporting delay.
        patch = (PATCHES / "page-reporting-rereport.patch").read_text()
        self.assertIn("+++ b/mm/page_reporting.c", patch)
        self.assertIn("+module_param_cb(rereport, &page_reporting_rereport_ops, NULL, 0200);", patch)
        self.assertIn("+\t\tdrain_all_pages(NULL);", patch)
        self.assertIn("+\t\t\t\t__ClearPageReported(page);", patch)
        self.assertIn("+\t\t__page_reporting_request(prdev);", patch)
        names = sorted(p.name for p in PATCHES.glob("*.patch"))
        self.assertLess(names.index("page-reporting-no-delay.patch"),
                        names.index("page-reporting-rereport.patch"))

    def test_nfr2_the_guest_says_how_much_free_memory_the_host_has_back(self):
        # Read-only parameters for the agent's memory report: the free memory marked reported
        # now (counted from the free lists when read) and the memory reported since boot. A
        # write is refused rather than reaching a missing set operation.
        patch = (PATCHES / "page-reporting-stats.patch").read_text()
        self.assertIn("+++ b/mm/page_reporting.c", patch)
        self.assertIn("+module_param_cb(reported_kb, &page_reporting_reported_ops, NULL, 0444);", patch)
        self.assertIn("+module_param_cb(reported_total_kb, &page_reporting_reported_total_ops, NULL, 0444);",
                      patch)
        self.assertIn("+\t\tatomic_long_add(1UL << order, &page_reporting_reported_pages);", patch)
        self.assertIn("+\treturn -EPERM;", patch)
        names = sorted(p.name for p in PATCHES.glob("*.patch"))
        self.assertLess(names.index("page-reporting-rereport.patch"),
                        names.index("page-reporting-stats.patch"))

    def test_nfr2_free_pages_the_host_backs_again_with_a_neighbour_are_reported_again(self):
        # Hyper-V faults guest memory in 64 KiB clusters. When the allocator hands out a reported
        # block smaller than the cluster the host names (page_reporting.fault_cluster_order), the
        # free blocks in the rest of the cluster lose their reported mark and the next pass
        # reports them again. Off (0) unless the host sets it.
        patch = (PATCHES / "page-reporting-taken-clusters.patch").read_text()
        for path in ["mm/page_alloc.c", "mm/page_reporting.c", "mm/page_reporting.h"]:
            self.assertIn(f"+++ b/{path}", patch)
        self.assertIn("+\tbool reported = page_reported(page);", patch)
        self.assertIn("+\tif (reported)\n+\t\tpage_reporting_taken(zone, page, high);", patch)
        self.assertIn("+\tif (order < page_reporting_fault_cluster_order)", patch)
        self.assertIn("+unsigned int page_reporting_fault_cluster_order __read_mostly;", patch)
        self.assertIn("+module_param_cb(fault_cluster_order, &page_reporting_fault_cluster_ops,", patch)
        self.assertIn("+\t\t\t__ClearPageReported(p);", patch)
        self.assertIn("+module_param_cb(refaulted_total_kb, &page_reporting_refaulted_total_ops, NULL, 0444);",
                      patch)
        names = sorted(p.name for p in PATCHES.glob("*.patch"))
        self.assertLess(names.index("page-reporting-stats.patch"),
                        names.index("page-reporting-taken-clusters.patch"))

    def test_nfr1_cold_zram_pages_can_be_written_to_a_backing_file_by_age(self):
        # Writeback by age needs the access time; compressing a page again with zstd must not
        # reset it, or every recompressed page would look unused since boot.
        config = CONFIG.read_text()
        for option in ["CONFIG_ZRAM_WRITEBACK=y", "CONFIG_ZRAM_TRACK_ENTRY_ACTIME=y",
                       "CONFIG_ZRAM_MULTI_COMP=y", "CONFIG_BLK_DEV_LOOP=y"]:
            self.assertIn(option, config)
        patch = (PATCHES / "zram-recompress-keeps-access-time.patch").read_text()
        self.assertIn("+++ b/drivers/block/zram/zram_drv.c", patch)
        self.assertIn("+\tac_time = zram->table[index].ac_time;", patch)
        self.assertIn("+\tzram->table[index].ac_time = ac_time;", patch)
        keep = patch.index("+\tac_time = zram->table[index].ac_time;")
        restore = patch.index("+\tzram->table[index].ac_time = ac_time;")
        free = patch.index(" \tzram_free_page(zram, index);")
        self.assertLess(keep, free)
        self.assertLess(free, restore)

    def test_nfr1_the_guest_can_swap_to_zram(self):
        config = CONFIG.read_text()
        for option in [
            "CONFIG_SWAP=y",
            "CONFIG_ZSMALLOC=y",
            "CONFIG_ZRAM=y",
            "CONFIG_ZRAM_BACKEND_LZ4=y",
            "CONFIG_ZRAM_DEF_COMP_LZ4=y",
            "CONFIG_PSI=y",
            "CONFIG_MEMCG=y",
        ]:
            self.assertIn(option, config)

    def test_fr21_the_kernel_keeps_its_last_log_in_pstore_on_a_disk(self):
        # A panic ends the VM, so a RAM backend keeps nothing; pstore/blk writes to the small
        # disk the host attaches, found by its GPT partition UUID.
        config = CONFIG.read_text()
        for option in [
            "CONFIG_PSTORE=y",
            "CONFIG_PSTORE_CONSOLE=y",
            "CONFIG_PSTORE_PMSG=y",
            "CONFIG_PSTORE_BLK=y",
            "CONFIG_EFI_PARTITION=y",
            "# CONFIG_PSTORE_RAM is not set",
        ]:
            self.assertIn(option, config)
        self.assertNotIn("CONFIG_PSTORE_RAM=y", config)

    def test_fr21_pstore_blk_waits_for_its_disk(self):
        # Hyper-V disks probe asynchronously; without the wait pstore/blk looks for its disk
        # before it exists and never registers.
        patch = (PATCHES / "pstore-blk-wait-for-disk.patch").read_text()
        self.assertIn("fs/pstore/blk.c", patch)
        self.assertIn("+\twait_for_device_probe();", patch)
    def test_fr1_vmbus_root_device_is_platform_device_patch(self):
        patch = (PATCHES / "vmbus-platform-device.patch").read_text()
        self.assertIn("drivers/hv/vmbus_drv.c", patch)
        self.assertIn("vmbus_root_device = &pdev->dev;", patch)
        self.assertIn('device_rename(&pdev->dev, "vmbus")', patch)
        self.assertIn("device_move(&pdev->dev, &platform_bus, DPM_ORDER_NONE)", patch)

    def test_fr1_command_line_partitions_find_the_disk_by_its_gpt_guid(self):
        # Hyper-V names disks sda, sdb, ... in probe order, which changes when the host
        # attaches another disk. The image names the system disk by the GUID in its GPT.
        patch = (PATCHES / "cmdline-partition-uuid.patch").read_text()
        self.assertIn("block/partitions/cmdline.c", patch)
        self.assertIn("+\tchar name[UUID_STRING_LEN + 1];", patch)
        self.assertIn('+\tif (!memcmp(header, "EFI PART", 8))', patch)
        self.assertIn('"%pUl", header + 56', patch)
        self.assertIn("+\t\t\tparts = cmdline_parts_find(bdev_parts, guid);", patch)
        self.assertIn("queue_logical_block_size(state->disk->queue) >> 9", patch)

    def test_fr10_wakeup_sources_live_where_android_labels_them(self):
        # Android's suspend service reads every wakeup source's statistics. The platform
        # policy labels /sys/devices/virtual/wakeup, but a device's own wakeup source sits
        # below that device, whose Hyper-V path no fixed label can name; the service was
        # refused each read and logged it thousands of times.
        self.assertIn("CONFIG_PM_WAKELOCKS=y", CONFIG.read_text())
        patch = (PATCHES / "wakeup-sources-virtual.patch").read_text()
        self.assertIn("drivers/base/power/wakeup_stats.c", patch)
        self.assertIn("-\tdev->parent = parent;", patch)
        self.assertIn("+\tdev->parent = NULL;", patch)

    def test_fr5_system_server_may_move_apps_between_scheduling_cgroups(self):
        # The cpu, cpuset and blkio controllers are cgroup v1 hierarchies, where only root
        # or the task's own user may move a task. Android's kernels also let CAP_SYS_NICE
        # move it; without that system_server cannot put a foreground app in its groups,
        # and libprocessgroup logs "Failed to add task into cgroup" for each attempt.
        config = CONFIG.read_text()
        for option in ["CONFIG_CGROUPS=y", "CONFIG_CGROUP_SCHED=y", "CONFIG_FAIR_GROUP_SCHED=y",
                       "CONFIG_UCLAMP_TASK_GROUP=y", "CONFIG_CPUSETS=y", "CONFIG_BLK_CGROUP=y",
                       "CONFIG_CGROUP_FREEZER=y", "CONFIG_MEMCG=y"]:
            self.assertIn(option, config)
        patch = (PATCHES / "cgroup-v1-sys-nice.patch").read_text()
        self.assertIn("kernel/cgroup/cgroup-v1.c", patch)
        self.assertIn("+\t    !file_ns_capable(of->file, tcred->user_ns, CAP_SYS_NICE))", patch)

    def test_fr27_the_arm64_kernel_keeps_what_hyper_v_on_arm64_boots_and_returns_memory_with(self):
        # Hyper-V on ARM64 boots the kernel's EFI stub from UEFI and describes the machine
        # with ACPI; the console is a PL011 UART. VMBus, its storage, network, sockets and
        # integration services, and the balloon driver's free page reporting are what the
        # guest reaches the host and hands memory back through.
        config = ARM64_CONFIG.read_text()
        for option in [
            "CONFIG_EFI=y",
            "CONFIG_EFI_STUB=y",
            "CONFIG_ACPI=y",
            "CONFIG_SERIAL_AMBA_PL011=y",
            "CONFIG_SERIAL_AMBA_PL011_CONSOLE=y",
            "CONFIG_HYPERV=y",
            "CONFIG_HYPERV_VMBUS=y",
            "CONFIG_HYPERV_TIMER=y",
            "CONFIG_HYPERV_UTILS=y",
            "CONFIG_HYPERV_STORAGE=y",
            "CONFIG_HYPERV_NET=y",
            "CONFIG_HYPERV_BALLOON=y",
            "CONFIG_PAGE_REPORTING=y",
            "CONFIG_VSOCKETS=y",
            "CONFIG_HYPERV_VSOCKETS=y",
        ]:
            self.assertIn(option, config)

    def test_fr2_the_kernel_boots_under_kvm_with_virtio_devices(self):
        # The Linux host runs the same kernel under crosvm: its disks, network adapter, vsock,
        # balloon and console are virtio, and the host stops the guest with SysRq on the
        # virtio console (hvc0). Without them the guest finds no disk and never reaches the host.
        config = VIRTIO_CONFIG.read_text()
        for option in [
            "CONFIG_VIRTIO_PCI=y",
            "CONFIG_VIRTIO_BLK=y",
            "CONFIG_VIRTIO_NET=y",
            "CONFIG_VIRTIO_VSOCKETS=y",
            "CONFIG_VIRTIO_BALLOON=y",
            "CONFIG_VIRTIO_CONSOLE=y",
            "CONFIG_HVC_DRIVER=y",
            "CONFIG_MAGIC_SYSRQ=y",
        ]:
            self.assertIn(option, config)
        self.assertIn("CONFIG_PCI_HOST_GENERIC=y", ARM64_CONFIG.read_text())

    def test_nfr2_hotplugged_memory_holds_its_own_page_structs(self):
        # The Linux host boots the VM small and plugs memory in with virtio-mem. Without
        # hot-plug and hot-remove the guest never sees the memory or cannot give it back;
        # without memmap_on_memory the page structs of plugged memory come out of the small
        # boot memory; without auto-online plugged memory stays offline and unused.
        lines = fragment_lines(VIRTIO_CONFIG)
        for option in [
            "CONFIG_MEMORY_HOTPLUG=y",
            "CONFIG_MEMORY_HOTREMOVE=y",
            "CONFIG_MHP_MEMMAP_ON_MEMORY=y",
            "CONFIG_MHP_DEFAULT_ONLINE_TYPE_ONLINE_AUTO=y",
            "CONFIG_VIRTIO_MEM=y",
        ]:
            self.assertIn(option, lines)

    def test_fr27_the_arm64_kernel_uses_4k_pages(self):
        # The host's free page reporting order counts 4 KiB pages (5 is 128 KiB), and
        # Android's arm64 userspace and apps are built for 4 KiB pages.
        self.assertIn("CONFIG_ARM64_4K_PAGES=y", ARM64_CONFIG.read_text())

    def test_fr27_the_build_makes_an_arm64_image_from_the_wsl_arm64_configuration(self):
        script = BUILD.read_text()
        self.assertIn("Microsoft/config-wsl-arm64", script)
        self.assertIn("android-arm64.config", script)
        self.assertIn("arch/arm64/boot/Image", script)
        self.assertIn("aarch64-linux-gnu-", script)
        # The x86_64 build stays as it was.
        self.assertIn("Microsoft/config-wsl\"", script)
        self.assertIn("arch/x86/boot/bzImage", script)

    def test_fr27_the_arm64_fragment_does_not_repeat_or_contradict_the_common_one(self):
        common = {line.split("=")[0].removeprefix("# ").split(" ")[0] for line in fragment_lines(CONFIG)}
        for line in fragment_lines(ARM64_CONFIG):
            name = line.split("=")[0].removeprefix("# ").split(" ")[0]
            if name in common:
                # Allowed only when it says the same thing.
                self.assertIn(line, CONFIG.read_text().splitlines(), name)

    def test_fr2_the_kernel_drives_the_virtio_devices_of_the_macos_vm(self):
        # Apple's Virtualization framework gives the VM virtio devices on PCI: the disks,
        # the network adapter, the console, the sockets, the balloon and entropy. The VM
        # loads no modules, so each driver is built in, for both architectures.
        config = VIRTIO_CONFIG.read_text().splitlines()
        for option in ["CONFIG_VIRTIO_PCI=y", "CONFIG_VIRTIO_BLK=y", "CONFIG_VIRTIO_NET=y",
                       "CONFIG_VIRTIO_CONSOLE=y", "CONFIG_VIRTIO_VSOCKETS=y",
                       "CONFIG_VIRTIO_BALLOON=y", "CONFIG_HW_RANDOM_VIRTIO=y"]:
            self.assertIn(option, config)
        script = BUILD.read_text()
        self.assertEqual(script.count('"$kernel_dir/virtio.config"'), 2)

    def test_fr2_the_arm64_kernel_finds_the_devices_of_an_apple_silicon_vm(self):
        # The framework describes an arm64 VM with a device tree and a generic ECAM PCI
        # bridge, and keeps the time in a PL031 clock.
        config = ARM64_CONFIG.read_text().splitlines()
        for option in ["CONFIG_OF=y", "CONFIG_PCI_HOST_GENERIC=y", "CONFIG_RTC_DRV_PL031=y"]:
            self.assertIn(option, config)

    def test_pr1_hyper_v_sockets_register_before_virtio_sockets(self):
        # Only one guest-to-host transport registers; built in, they register in link order.
        # Hyper-V's steps aside without VMBus, so it must come first for one kernel to reach
        # the host on Hyper-V and on Apple's framework.
        patch = (PATCHES / "vsock-hyperv-first.patch").read_text().splitlines()
        added = [line for line in patch if line.startswith("+obj-")]
        removed = [line for line in patch if line.startswith("-obj-")]
        self.assertEqual(added, ["+obj-$(CONFIG_HYPERV_VSOCKETS) += hv_sock.o"])
        self.assertEqual(removed, ["-obj-$(CONFIG_HYPERV_VSOCKETS) += hv_sock.o"])
        body = [line[1:] for line in patch if line[:1] in (" ", "+") and "obj-" in line]
        self.assertLess(body.index("obj-$(CONFIG_HYPERV_VSOCKETS) += hv_sock.o"),
                        body.index("obj-$(CONFIG_VIRTIO_VSOCKETS) += vmw_vsock_virtio_transport.o"))

    def test_fr1_a_stacked_patch_series_applies_again_to_the_tree_it_patched(self):
        # CI runs build.sh twice in one job (configure, then build). The page_reporting
        # patches stack on mm/page_reporting.c, so once a later one rewrites the lines an
        # earlier one left, the earlier one no longer reverses alone, and a check made one
        # patch at a time tried to apply it again and failed.
        self.assertIn('"$kernel_dir/apply-patches.sh" --reset "$src"', BUILD.read_text())
        self.assertNotIn("apply --reverse --check", BUILD.read_text())
        scratch = Path(__file__).resolve().parents[2] / ".scratch"
        scratch.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch, prefix="kernel-patch-test.") as work:
            work = Path(work)
            src, patches = work / "src", work / "patches"
            src.mkdir()
            patches.mkdir()
            env = dict(os.environ, GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@t",
                       GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@t")

            def git(*args, check=True):
                return subprocess.run(["git", "-C", str(src), *args], env=env, check=check,
                                      capture_output=True, text=True)

            lines = [f"line {i}\n" for i in range(12)]
            source = src / "page_reporting.c"
            source.write_text("".join(lines))
            git("init", "-q")
            git("add", ".")
            git("commit", "-q", "-m", "tag")
            lines[5] = "line 5, first patch\n"
            source.write_text("".join(lines))
            (patches / "a-first.patch").write_text(git("diff").stdout)
            git("add", ".")
            lines[6] = "line 6, second patch\n"
            source.write_text("".join(lines))
            (src / "added.c").write_text("added\n")
            git("add", "-N", "added.c")
            (patches / "b-second.patch").write_text(git("diff").stdout)
            git("reset", "-q", "--hard")
            (src / "added.c").unlink(missing_ok=True)
            patched = "".join(lines)

            def apply(*flags):
                return subprocess.run(["bash", str(APPLY), *flags, str(src)], check=False,
                                      capture_output=True, text=True,
                                      env=dict(env, DSA_KERNEL_PATCHES=str(patches)))

            for _ in range(2):
                result = apply("--reset")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(source.read_text(), patched)
                self.assertEqual((src / "added.c").read_text(), "added\n")
            # The second run wrote nothing, and the first patch alone no longer reverses.
            self.assertIn("0 written", result.stderr)
            self.assertNotEqual(git("apply", "--reverse", "--check",
                                    str(patches / "a-first.patch"), check=False).returncode, 0)

            # A file the series does not explain is kept unless the caller owns the tree.
            source.write_text("edited\n")
            result = apply()
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("page_reporting.c has changes the patches do not make", result.stderr)
            self.assertEqual(source.read_text(), "edited\n")
            result = apply("--reset")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(source.read_text(), patched)

    def test_pr3_the_paravirtualized_gpu_driver_is_built_in_for_both_architectures(self):
        # The dxg graphics path needs /dev/dxg in the guest. The VM loads no modules, so the
        # WSL tree's dxgkrnl is built in, with the VMBus, dma-buf, sync file and virtual PCI
        # pieces it uses, and the fragment is merged for both kernels.
        config = DXG_CONFIG.read_text().splitlines()
        for option in ["CONFIG_DXGKRNL=y", "CONFIG_HYPERV=y", "CONFIG_HYPERV_VMBUS=y",
                       "CONFIG_DMA_SHARED_BUFFER=y", "CONFIG_SYNC_FILE=y", "CONFIG_PCI_HYPERV=y"]:
            self.assertIn(option, config)
        script = BUILD.read_text()
        self.assertEqual(script.count('"$kernel_dir/dxg.config"'), 2)
        self.assertNotIn("CONFIG_DXGKRNL", CONFIG.read_text())
        self.assertNotIn("CONFIG_DXGKRNL", ARM64_CONFIG.read_text())

    def test_pr3_the_dxg_fragment_does_not_contradict_the_other_fragments(self):
        others = "\n".join(path.read_text() for path in (CONFIG, ARM64_CONFIG, VIRTIO_CONFIG))
        for line in fragment_lines(DXG_CONFIG):
            name = line.split("=")[0].removeprefix("# ").split(" ")[0]
            for other in others.splitlines():
                if re.match(rf"^(# )?{name}[= ]", other):
                    self.assertEqual(other, line, name)

    def test_pr4_a_cpu_written_gralloc_buffer_keeps_its_data_through_a_memory_reclaim(self):
        # gralloc's buffers are vkms dumb buffers, shmem GEM objects a CPU writes through a
        # PFN mapping, which never marks a page dirty. minigbm unmaps a buffer at every unlock,
        # so between the video decoder's write and the hwcomposer's copy up no mapping holds
        # the pages, and upstream puts them clean: the working set trim's memory.reclaim then
        # dropped them as holes, and the hwcomposer read zeros (green) where the picture was.
        self.assertIn("CONFIG_DRM_VKMS=y", CONFIG.read_text())
        patch = (PATCHES / "drm-shmem-mapped-pages-put-dirty.patch").read_text()
        self.assertIn("+++ b/drivers/gpu/drm/drm_gem_shmem_helper.c", patch)
        mmap = patch[patch.index("drm_gem_shmem_mmap(struct drm_gem_shmem_object"):]
        # Set under the reservation lock: the flags are bitfields beside map_wc and others.
        locked = mmap[:mmap.index(" \tdma_resv_unlock(shmem->base.resv);")]
        self.assertIn(" \tret = drm_gem_shmem_get_pages_locked(shmem);", locked)
        self.assertIn("+\t\tshmem->pages_mark_dirty_on_put = true;", locked)
        self.assertIn("+\t\tshmem->pages_mark_accessed_on_put = true;", locked)
        # The kernel's own mapping (vmap) writes the pages without dirtying them too.
        vmap = patch[patch.index("drm_gem_shmem_vmap_locked(struct drm_gem_shmem_object"):
                     patch.index("drm_gem_shmem_mmap(struct drm_gem_shmem_object")]
        self.assertIn("+\t\tshmem->pages_mark_dirty_on_put = true;", vmap)
        # The patch only adds lines: the put itself is upstream's, which honours the flags.
        self.assertFalse([line for line in patch.splitlines()
                          if line.startswith("-") and not line.startswith("---")])

    def test_fr27_no_patch_touches_x86_only_code(self):
        # The same patches apply to both architectures' builds.
        for patch in PATCHES.glob("*.patch"):
            for line in patch.read_text().splitlines():
                if line.startswith(("--- a/", "+++ b/")):
                    self.assertNotIn("arch/x86", line, patch.name)

    def test_fr27_a_merged_configuration_kept_every_fragment_line(self):
        # build.sh --config-only leaves the merged .config; CI points this at each one.
        merged = os.environ.get("DSA_KERNEL_MERGED_CONFIG")
        if not merged:
            self.skipTest("DSA_KERNEL_MERGED_CONFIG names no merged configuration")
        lines = Path(merged).read_text().splitlines()
        # The architecture comes from the merged file's own header ("# Linux/arm64 ..."), so
        # a run that forgets to name it cannot check an arm64 configuration against the
        # x86_64 fragments, or skip the arm64 fragment.
        built = next((line[len("# Linux/"):].split()[0] for line in lines
                      if line.startswith("# Linux/")), None)
        # The header names the kernel's ARCH as make was given it: "x86" or "x86_64" for
        # the x86_64 kernel, "arm64" for arm64. Map it to this repository's names.
        known = {"x86": "x86_64", "x86_64": "x86_64", "arm64": "arm64"}
        self.assertIn(built, known, f"{merged} names no known architecture")
        arch = known[built]
        named = os.environ.get("DSA_KERNEL_ARCH")
        if named:
            self.assertEqual(arch, named, f"{merged} is a {built} configuration, not {named}")
        fragments = ([CONFIG] + ([ARM64_CONFIG] if arch == "arm64" else [])
                     + [VIRTIO_CONFIG, DXG_CONFIG])
        # A kernel built with extra fragments (build.sh --debug, DSA_KERNEL_EXTRA_CONFIG) keeps
        # their lines too, and an option an extra fragment sets is theirs to decide.
        extras = [Path(path) for path in os.environ.get("DSA_KERNEL_EXTRA_CONFIG", "").split()]
        extra_names = {re.split(r"[= ]", line.removeprefix("# "))[0]
                       for extra in extras for line in fragment_lines(extra)}
        kept = set(lines)
        for fragment in fragments + extras:
            for line in fragment_lines(fragment):
                name = re.split(r"[= ]", line.removeprefix("# "))[0]
                if fragment not in extras and name in extra_names:
                    continue
                # The line alone, not the whole merged file, so a CI log shows what is missing.
                # In a kernel with extra fragments an option the base turns off may vanish
                # from the menu altogether; it is still off as long as nothing turns it on.
                if (extras and fragment not in extras and line.endswith(" is not set")
                        and not any(other.startswith(f"{name}=") for other in kept)):
                    continue
                if line not in kept:
                    self.fail(f"{line!r} from {fragment.name} is not in the merged {arch} "
                              f"configuration {merged}")
        self.assertFalse(any(line.startswith("CONFIG_ASHMEM=") for line in lines))
        if arch == "arm64":
            self.assertIn("CONFIG_ARM64=y", lines)
        else:
            self.assertIn("CONFIG_X86_64=y", lines)


if __name__ == "__main__":
    unittest.main()
