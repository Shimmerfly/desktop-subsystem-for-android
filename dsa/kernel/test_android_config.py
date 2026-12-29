"""Tests of what Android adds to the core's kernel (hosted.config) and of the parts of the core's
architecture Android rests on."""

import re
import unittest
from pathlib import Path


HOSTED_CONFIG = Path(__file__).with_name("hosted.config")
HOSTED_ARCH = Path(__file__).resolve().parents[2] / "dsx" / "kernel" / "linux" / "arch" / "hosted"
CORE_CONFIG = HOSTED_ARCH / "configs" / "hosted.config"
IMAGE = Path(__file__).resolve().parents[2] / "subsystems" / "dsa" / "guest" / "image"


def fragment_lines(path):
    return [line for line in path.read_text().splitlines()
            if re.match(r"^CONFIG_[A-Z0-9_]+=", line) or re.match(r"^# CONFIG_[A-Z0-9_]+ is not set$", line)]


def shipped():
    """The options the kernel is built with over tinyconfig: the core's, and Android's on top, where
    a later line about an option takes the place of an earlier one."""
    options = {}
    for path in (CORE_CONFIG, HOSTED_CONFIG):
        for line in fragment_lines(path):
            options[re.search(r"CONFIG_[A-Z0-9_]+", line).group()] = line
    return list(options.values())


def linux_version():
    """The Linux release the pinned source is, by its branch's name (android17-6.18-...)."""
    major, minor = re.search(r"\bandroid\d+-(\d+)\.(\d+)-", (HOSTED_ARCH.parents[1] / "revision").read_text()).groups()
    return int(major), int(minor)


class AndroidKernelConfigTests(unittest.TestCase):
    def test_fr28_the_kernel_that_is_a_host_process_makes_no_network_device_by_itself(self):
        options = fragment_lines(HOSTED_CONFIG)
        # An app's VPN is the one thing that needs a device, and makes it when it is turned on.
        self.assertIn("CONFIG_TUN=y", options)
        for device in ["DUMMY", "IFB", "VETH", "NET_IPVTI", "IPV6_VTI", "IPV6_SIT", "NET_IPIP", "IPV6_TUNNEL",
                       "VIRT_WIFI", "VIRTIO_NET", "HYPERV_NET"]:
            self.assertNotIn(f"CONFIG_{device}=y", options)

    def test_nfr4_the_kernel_that_is_a_host_process_says_when_each_message_was_made(self):
        # A logcat of a start has init's first steps only from the kernel's messages, which the
        # log daemon reads after them: without their own time all of them carry one.
        self.assertIn("CONFIG_PRINTK_TIME=y", fragment_lines(HOSTED_CONFIG))

    def test_nfr1_the_kernel_that_is_a_host_process_keeps_no_second_copy_of_memory_in_zram(self):
        # Its memory is the host's, which the host compresses and pages out; the image's mount
        # table for this kernel has no swap either (fstab.dsa_hosted). A page of shared memory is
        # never taken away and brought back either, so a picture a program's processor wrote into a
        # buffer of the graphics devices stays, whether the page was marked as written or not.
        options = fragment_lines(HOSTED_CONFIG)
        for option in ["SWAP", "ZRAM", "ZSMALLOC", "ZSWAP"]:
            self.assertNotIn(f"CONFIG_{option}=y", options)

    def test_fr14_the_kernel_that_is_a_host_process_keeps_data_as_it_was_until_an_update_boots(self):
        # /data's entry says checkpoint=block: fs_mgr lays dm-bow over the partition while an
        # update is on trial, and leaves /data unmounted when the target is missing.
        options = fragment_lines(HOSTED_CONFIG)
        for option in ["CONFIG_BLK_DEV_DM=y", "CONFIG_DM_BOW=y"]:
            self.assertIn(option, options)

    def test_nfr5_the_kernel_that_is_a_host_process_has_no_option_of_the_kernels_made_to_be_tested(self):
        # Such an option adds files that a program can write to, or work as the kernel starts. The
        # test kernels name them in options of their own.
        linux = HOSTED_ARCH.parents[1]
        for path in [HOSTED_CONFIG, linux / "macos" / "macos.config", *sorted((HOSTED_ARCH / "configs").iterdir())]:
            found = [line for line in fragment_lines(path) if re.match(r"^CONFIG_HOSTED_TEST_\w+=", line)]
            self.assertEqual(found, [], path.name)
        # None comes on by itself, or with an option of a kernel that ships. One of them may bring another.
        options = re.split(r"^config ", (HOSTED_ARCH / "Kconfig").read_text(), flags=re.M)[1:]
        tests = [option for option in options if option.startswith("HOSTED_TEST_")]
        self.assertTrue(any(option.startswith("HOSTED_TEST_DATA_CALLS\n") for option in tests))
        for option in tests:
            self.assertNotRegex(option, r"(?m)^\s+(default|def_bool)\b", option.split("\n")[0])
        for option in options:
            if option in tests:
                continue
            self.assertNotRegex(option, r"(?m)^\s+(select|imply) HOSTED_TEST_", option.split("\n")[0])

    def test_fr35_the_kernel_that_is_a_host_process_checks_the_verified_partitions(self):
        # odm keeps dm-verity in the table this kernel boots with, so first stage init checks the
        # verified boot data the host passed (vbmeta and its chain) and sets up its hashtree.
        options = fragment_lines(HOSTED_CONFIG)
        for option in ["CONFIG_BLK_DEV_DM=y", "CONFIG_DM_VERITY=y", "CONFIG_DM_VERITY_FEC=y",
                       "CONFIG_CRYPTO_SHA256=y"]:
            self.assertIn(option, options)

    def test_fr54_the_kernel_that_is_a_host_process_has_the_cpusets_android_mounts(self):
        # cgroups.json mounts cpuset in the old form at /dev/cpuset; the groups list the
        # kernel's processors, each a thread of the host that runs on the host's processors.
        options = fragment_lines(HOSTED_CONFIG)
        self.assertIn("CONFIG_CPUSETS_V1=y", options)

    def test_pr3_the_kernel_that_is_a_host_process_has_the_fences_the_vulkan_driver_signals(self):
        # Without the device a fence cannot be exported, and SurfaceFlinger waits for the GPU.
        options = fragment_lines(HOSTED_CONFIG)
        self.assertIn("CONFIG_SYNC_FILE=y", options)
        self.assertIn("CONFIG_HOSTED_FENCE=y", options)

    def test_fr32_the_kernel_that_is_a_host_process_finds_the_partitions_of_its_disks(self):
        # The system's and the user's disk have theirs on the command line. The disk of the
        # add-ons the user installed has a GPT: Android finds dsa_addons and each image by name.
        options = fragment_lines(HOSTED_CONFIG)
        for option in ["CONFIG_CMDLINE_PARTITION=y", "CONFIG_EFI_PARTITION=y"]:
            self.assertIn(option, options)

    def test_fr34_the_kernel_that_is_a_host_process_hides_su_from_who_may_not_ask(self):
        # The guard is built in, and starts: a security module CONFIG_LSM does not name never
        # does. It answers before SELinux, so a hidden su is a missing file, not a denial.
        options = fragment_lines(HOSTED_CONFIG)
        self.assertIn("CONFIG_HOSTED_SU_GUARD=y", options)
        self.assertIn("CONFIG_SECURITYFS=y", options)
        modules = next(line for line in options if line.startswith("CONFIG_LSM="))
        self.assertEqual(modules, 'CONFIG_LSM="dsa_su,selinux"')

    def test_fr34_the_hosted_kernels_su_guard_answers_every_way_to_find_su(self):
        guard = (HOSTED_ARCH / "security" / "su_guard.c").read_text()
        for hook in ["inode_permission", "inode_getattr", "file_open", "bprm_creds_for_exec"]:
            self.assertIn(f"LSM_HOOK_INIT({hook}, ", guard)
        self.assertIn("answer = -ENOENT;", guard)
        # Off, or with nobody allowed, it is hidden from all.
        self.assertIn("if (!state->enabled)\n\t\treturn false;", guard)
        # What the image's init script and the control daemon write, and where.
        self.assertIn('securityfs_create_dir("dsa_su", NULL)', guard)
        self.assertIn('securityfs_create_file("control", 0200,', guard)
        for command in ["path", "allow", "enable", "disable", "reset"]:
            self.assertIn(f'!strcmp(command, "{command}")', guard)
        # Its folder is part of the build, and it has a place in each hook's table: the kernel
        # stops as it starts on a module it does not count.
        self.assertIn(" security/", (HOSTED_ARCH / "Kbuild").read_text())
        self.assertIn("obj-$(CONFIG_HOSTED_SU_GUARD) += su_guard.o",
                      (HOSTED_ARCH / "security" / "Makefile").read_text())
        count = (HOSTED_ARCH / "include" / "linux" / "lsm_count.h").read_text()
        self.assertIn("#include_next <linux/lsm_count.h>", count)
        self.assertIn("#define CAPABILITIES_ENABLED 1, 1,", count)

    def test_fr10_the_hosted_kernel_rests_androids_programs_when_the_host_asks(self):
        # The host's order comes as an interrupt, and the kernel's own freezer of control groups
        # carries it out, for each group at the top.
        irq = (HOSTED_ARCH / "kernel" / "irq.c").read_text()
        self.assertIn("HOSTED_IRQ_FREEZE", irq)
        self.assertIn("hosted_freeze_interrupt();", irq)
        self.assertIn("obj-$(CONFIG_CGROUPS) += freeze.o",
                      (HOSTED_ARCH / "kernel" / "Makefile").read_text())
        freezer = (HOSTED_ARCH / "kernel" / "freeze.c").read_text()
        self.assertIn("cgroup_freeze(child->cgroup, freeze);", freezer)

    def test_fr44_the_hosted_kernel_tells_the_host_what_each_process_is_to_the_user(self):
        # Android writes oom_score_adj whenever a process's state changes, and the kernel hears of
        # each write: nothing looks at the processes in between.
        self.assertIn("CONFIG_HOSTED_PROCESS_STATES=y", fragment_lines(HOSTED_CONFIG))
        self.assertIn("obj-$(CONFIG_HOSTED_PROCESS_STATES) += state.o",
                      (HOSTED_ARCH / "mm" / "Makefile").read_text())
        state = (HOSTED_ARCH / "mm" / "state.c").read_text()
        self.assertIn("register_trace_oom_score_adj_update(score_changed, NULL)", state)
        # Android's ProcessList: PERCEPTIBLE_APP_ADJ and CACHED_APP_MIN_ADJ.
        self.assertIn("#define NOTICED_MOST\t200", state)
        self.assertIn("#define CACHED_LEAST\t900", state)

    def test_nfr10_the_hosted_kernel_tells_the_host_of_a_process_one_in_front_waits_for(self):
        # binder says when a call begins and when it is over, however it ends: no list of
        # processes, and nothing that looks at them.
        makefile = (HOSTED_ARCH / "mm" / "Makefile").read_text()
        self.assertIn("obj-$(CONFIG_HOSTED_PROCESS_STATES) += calls.o", makefile)
        calls = (HOSTED_ARCH / "mm" / "calls.c").read_text()
        self.assertIn("register_trace_binder_transaction(call_begins, NULL)", calls)
        self.assertIn("register_trace_binder_txn_latency_free(call_ends, NULL)", calls)
        # A call that nobody waits for raises nobody.
        self.assertIn("call->flags & TF_ONE_WAY", calls)
        self.assertIn("atomic_read(&mm->context.callers)", (HOSTED_ARCH / "mm" / "state.c").read_text())
        # A call to a process that is in front by itself, as nearly all are, only reads.
        begins = calls[calls.index("static void call_begins"):]
        self.assertLess(begins.index("hosted_in_front(READ_ONCE(called->context.own))"),
                        begins.index("kmalloc("))

    def test_fr1_memfds_of_the_hosted_kernel_answer_the_ashmem_ioctls_too(self):
        # The kernel that runs as a host process has no ashmem driver either: without this,
        # Android 16's system_server stops with "Failed to create ashmem".
        self.assertIn("CONFIG_HOSTED_MEMFD_ASHMEM=y", fragment_lines(HOSTED_CONFIG))
        arch = Path(__file__).resolve().parents[2] / "dsx/kernel/linux/arch/hosted"
        self.assertIn("config HOSTED_MEMFD_ASHMEM", (arch / "Kconfig").read_text())
        self.assertIn("#define sys_ioctl hosted_sys_ioctl", (arch / "kernel/syscall_table.c").read_text())
        source = (arch / "kernel/memfd_ashmem.c").read_text()
        self.assertIn("case ASHMEM_GET_SIZE:", source)
        self.assertIn("security_file_ioctl(", source)

    def test_fr1_shared_memory_is_a_memfd_and_there_is_no_ashmem(self):
        options = shipped()
        self.assertIn("CONFIG_MEMFD_CREATE=y", options)
        self.assertNotIn("CONFIG_ASHMEM=y", options)

    def test_nfr1_anonymous_mappings_can_be_named_for_the_memory_measurement(self):
        # The guest Vulkan driver names its copies of host-visible memory; without this option
        # the name is refused and the copies stay in "Unknown" in dumpsys meminfo.
        self.assertIn("CONFIG_ANON_VMA_NAME=y", shipped())

    def test_pr6_the_kernel_reads_the_bootconfig_that_carries_the_boot_secret(self):
        # Without it the kernel ignores the bootconfig the host appends to the initrd, the
        # guest's control daemon finds no secret, and the session never becomes active.
        self.assertIn("CONFIG_BOOT_CONFIG=y", shipped())

    def test_fr1_netd_firewall_and_traffic_rules_are_built_in(self):
        # The image ships no kernel modules, and netd exits when it cannot create the
        # iptables filter and mangle tables; init then restarts zygote with it.
        options = shipped()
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
            self.assertIn(option, options)

    def test_fr25_an_arm_translation_package_can_be_mounted_and_run(self):
        # init mounts the package's erofs image from its file, binds it into /system, and
        # registers its translator for ARM64 executables in binfmt_misc. The Google apps
        # image is laid over with overlayfs.
        options = shipped()
        for option in ["CONFIG_EROFS_FS=y", "CONFIG_EROFS_FS_BACKED_BY_FILE=y", "CONFIG_OVERLAY_FS=y",
                       "CONFIG_BINFMT_MISC=y"]:
            self.assertIn(option, options)

    def test_nfr2_fr25_fr32_the_images_are_mounted_from_their_files_without_a_loop_device(self):
        # A loop device kept every page read from the Google apps or the translation image
        # twice: once in erofs's page cache and once in the image file's own. erofs mounts an
        # image file itself from Linux 6.12, and its directio option, which the scripts give,
        # is in the same release.
        options = shipped()
        self.assertIn("CONFIG_EROFS_FS=y", options)
        self.assertIn("CONFIG_EROFS_FS_BACKED_BY_FILE=y", options)
        self.assertGreaterEqual(linux_version(), (6, 12))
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
            mounts = [line.split() for line in (IMAGE / name).read_text().splitlines()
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
        disk = [line.split() for line in (IMAGE / "dsa-addons.rc").read_text().splitlines()
                if line.strip().startswith("mount erofs ")]
        self.assertEqual([words[2] for words in disk], ["/dev/block/by-name/dsa_addons"])
        # The loop driver stays for apexd.
        self.assertIn("CONFIG_BLK_DEV_LOOP=y", options)

    def test_fr1_binder_device_nodes_are_created_for_android_init(self):
        options = shipped()
        self.assertIn('CONFIG_ANDROID_BINDER_DEVICES="binder,hwbinder,vndbinder"', options)

    def test_fr1_fbe_file_name_encryption_supports_aes_hctr2(self):
        options = shipped()
        self.assertIn("CONFIG_CRYPTO_HCTR2=y", options)

    def test_fr1_dm_verity_can_check_blake2b_hash_trees_in_first_stage(self):
        # The image's system_ext hash tree uses blake2b-256; first stage init sets up its
        # verity device before any module can load, so the hash must be built in.
        options = shipped()
        self.assertIn("CONFIG_CRYPTO_BLAKE2B=y", options)

    def test_pr3_minigbm_has_a_drm_device_it_can_allocate_from(self):
        # The image's minigbm has no vgem backend; without a virtio-gpu it allocates
        # dumb buffers from a vkms card node, which must exist before the allocator starts.
        options = shipped()
        self.assertIn("CONFIG_DRM_VKMS=y", options)

    def test_fr5_real_time_display_and_input_threads_preempt_the_kernel(self):
        # Without it a woken vsync thread would wait for kernel code to reach a voluntary
        # reschedule.
        options = shipped()
        self.assertIn("CONFIG_PREEMPT=y", options)

    def test_nfr2_pr3_the_graphics_driver_can_ask_which_pages_an_app_wrote(self):
        # The guest Vulkan driver finds what an app wrote into its copies of host-visible
        # memory with userfaultfd's asynchronous write protection and PAGEMAP_SCAN. Without
        # them it hashes all of the app's mapped memory at every submit.
        options = shipped()
        self.assertIn("CONFIG_USERFAULTFD=y", options)
        self.assertIn("CONFIG_PROC_PAGE_MONITOR=y", options)
        # The architecture says it can protect a page from being written, which turns on the
        # markers that protect the pages not yet touched too.
        self.assertIn("select HAVE_ARCH_USERFAULTFD_WP if USERFAULTFD", (HOSTED_ARCH / "Kconfig").read_text())
        # PAGEMAP_SCAN came with Linux 6.7.
        self.assertGreaterEqual(linux_version(), (6, 7))

    def test_fr21_the_kernel_keeps_its_last_log_for_the_next_boot(self):
        # Android's last log lines and the console's outlive the kernel's process: the host keeps
        # them, and the next boot shows them in /sys/fs/pstore.
        options = shipped()
        for option in ["CONFIG_PSTORE=y", "CONFIG_PSTORE_PMSG=y", "CONFIG_HOSTED_LAST_LINES=y"]:
            self.assertIn(option, options)

    def test_fr10_androids_power_service_can_hold_a_wake_lock(self):
        self.assertIn("CONFIG_PM_WAKELOCKS=y", shipped())

    def test_fr10_every_wakeup_source_is_where_android_labels_them(self):
        # Android's power service reads the statistics of every wakeup source, and the platform's
        # policy labels /sys/devices/virtual/wakeup alone. A source that belongs to a device is
        # below that device instead, and each read of it is refused and logged. The devices that
        # have one are clocks and batteries, which this kernel has none of, and none is ours.
        options = shipped()
        for option in ["RTC_CLASS", "POWER_SUPPLY"]:
            self.assertIn(f"# CONFIG_{option} is not set", options)
        for source in sorted(HOSTED_ARCH.rglob("*.c")):
            self.assertNotRegex(source.read_text(encoding="utf-8"),
                                r"\b(device_init_wakeup|device_set_wakeup_\w+|wakeup_source_register)\(",
                                source.name)

    def test_fr5_system_server_may_move_apps_between_scheduling_cgroups(self):
        # The controllers the image's cgroups.json mounts. Android's own kernel source lets
        # CAP_SYS_NICE move a task between the groups of the old form, as system_server does.
        options = shipped()
        for option in ["CONFIG_CGROUPS=y", "CONFIG_CGROUP_SCHED=y", "CONFIG_FAIR_GROUP_SCHED=y",
                       "CONFIG_CPUSETS=y", "CONFIG_BLK_CGROUP=y", "CONFIG_CGROUP_FREEZER=y", "CONFIG_MEMCG=y"]:
            self.assertIn(option, options)

    def test_nfr1_built_in_parts_the_guest_never_uses_are_left_out(self):
        # The kernel's code and data stay in memory as long as Android runs. The build starts from
        # tinyconfig, which has none of these, and Android's userspace asks for none.
        options = shipped()
        for option in ["XFS_FS", "SQUASHFS", "ISO9660_FS", "UDF_FS", "EXT2_FS", "BLK_DEV_NVME", "BLK_DEV_RAM",
                       "KSM", "KALLSYMS_ALL", "SYSVIPC", "POSIX_MQUEUE", "DEVMEM", "HIBERNATION", "KEXEC_FILE",
                       "IMA", "SECURITY_APPARMOR", "NF_TABLES", "VXLAN", "XDP_SOCKETS", "BLK_DEV_SR",
                       "CHR_DEV_SG", "HUGETLBFS", "FUNCTION_TRACER", "VT", "FB", "KVM"]:
            self.assertNotIn(f"CONFIG_{option}=y", options)

    def test_nfr1_no_file_of_debugfs_is_kept_for_nobody(self):
        # Each user of debugfs makes its files as it starts, and each keeps an inode and a name in
        # memory for as long as Android runs. The build fails if an option brings it back
        # (build.sh, check_kept). Android's tracing reads tracefs, which needs none of it.
        options = shipped()
        self.assertIn("# CONFIG_DEBUG_FS is not set", options)
        self.assertIn("CONFIG_FTRACE=y", options)

    def test_nfr1_nfr5_the_shipped_kernel_has_none_of_the_checks_of_a_debugging_one(self):
        # Each costs memory or time all the while, for whoever looks for a fault in the kernel.
        options = shipped()
        for option in ["KASAN", "KFENCE", "DEBUG_VM", "PAGE_OWNER", "DEBUG_LIST", "PROVE_LOCKING", "LOCKDEP",
                       "MEM_ALLOC_PROFILING", "SLUB_DEBUG_ON", "DEBUG_PAGEALLOC_ENABLE_DEFAULT"]:
            self.assertNotIn(f"CONFIG_{option}=y", options)

    def test_nfr4_who_opens_a_file_waits_for_nobody_that_opens_one_beside_it(self):
        # tinyconfig cannot turn this off nor on: the architecture says it, as x86's and ARM64's do.
        self.assertRegex((HOSTED_ARCH / "Kconfig").read_text(encoding="utf-8"),
                         r"(?m)^\tselect ARCH_USE_CMPXCHG_LOCKREF$")

    def test_nfr4_what_the_smallest_kernel_has_is_nothing_that_nobody_decided(self):
        # build.sh fails where the configuration it made is not what was decided, and where a choice of
        # tinyconfig's is named nowhere. A file of options may say otherwise by name, so Android's says
        # nothing that differs.
        build = (HOSTED_ARCH.parents[1] / "build.sh").read_text(encoding="utf-8")
        self.assertIn('check_kept "$here/arch/hosted/configs/decided.config" "$named"', build)
        self.assertIn('"$src"/kernel/configs/tiny*.config', build)
        decided = {re.search(r"CONFIG_[A-Z0-9_]+", line).group(): line
                   for line in fragment_lines(HOSTED_ARCH / "configs" / "decided.config")}
        for path in (CORE_CONFIG, HOSTED_CONFIG):
            for line in fragment_lines(path):
                option = re.search(r"CONFIG_[A-Z0-9_]+", line).group()
                self.assertEqual(line, decided.get(option, line), path)

    def test_nfr4_the_kernel_is_compiled_for_speed(self):
        self.assertIn("CONFIG_CC_OPTIMIZE_FOR_PERFORMANCE=y", shipped())

    def test_nfr4_no_processor_waits_for_another_to_make_an_object_of_the_kernels(self):
        # tinyconfig, which the options go over, has the slab allocator for the smallest computers:
        # each object takes the one lock of its kind. What the processors keep instead has a bound,
        # and goes when nobody looks (mm/let_go.c, tested in a running kernel by mm/slabs_test.c).
        self.assertIn("# CONFIG_SLUB_TINY is not set", shipped())
        self.assertIn("# CONFIG_SLUB_CPU_PARTIAL is not set", shipped())
        self.assertIn('"slab_max_order=1 "', (HOSTED_ARCH / "kernel" / "setup.c").read_text(encoding="utf-8"))

    def test_nfr1_the_kernel_keeps_nothing_for_nodes_of_memory_it_does_not_have(self):
        # Its memory is one range of the host's addresses. An architecture that could have more
        # nodes would keep lists for each of them in every slab cache.
        self.assertNotRegex((HOSTED_ARCH / "Kconfig").read_text(), r"(?m)^\s*(config|select) \w*NUMA\b")

    def test_nfr1_a_disk_the_guest_may_not_write_is_read_only_to_the_kernel_and_to_the_host(self):
        # The system's disk and the add-ons' are files the user's other programs may hold too. A
        # write fails in the guest, and the host's file is not even opened to be written.
        disk = (HOSTED_ARCH / "fs" / "disk.c").read_text(encoding="utf-8").replace("\r\n", "\n")
        self.assertIn("writable ? HOSTED_READ | HOSTED_WRITE | HOSTED_DIRECT : HOSTED_READ,", disk)
        self.assertLess(disk.index("set_disk_ro(gendisk, !writable);"), disk.index("device_add_disk("))
        self.assertIn('__setup("hosted_disk_writable=", writable_ask);', disk)

    def test_fr27_the_kernel_uses_4k_pages_on_every_processor(self):
        # Android's programs and apps for arm64 are built for them as those for x86_64 are. No
        # other size is offered, so none can be chosen.
        sizes = re.findall(r"(?m)^\s*select (HAVE_PAGE_SIZE_\w+)(.*)$", (HOSTED_ARCH / "Kconfig").read_text())
        self.assertEqual(sizes, [("HAVE_PAGE_SIZE_4KB", "")])

    def test_fr27_a_build_fails_when_the_kernel_did_not_keep_an_option(self):
        # An option whose needs are not met is dropped without a word. build.sh looks for each line
        # of a fragment in the configuration it made, after each fragment it adds.
        build = (HOSTED_ARCH.parents[1] / "build.sh").read_text().replace("\r\n", "\n")
        check = build[build.index("check_kept() {"):build.index("\n}\n", build.index("check_kept() {"))]
        self.assertIn('grep -qxF "$option" "$out/.config" && continue', check)
        self.assertIn("|| exit 1", check)
        self.assertIn('own="$here/$DSX_KERNEL_HOST/$DSX_KERNEL_HOST.config"', build)
        for fragment in ["$here/arch/hosted/configs/hosted.config", "$own", "$DSX_KERNEL_CONFIG"]:
            self.assertIn(f'check_kept "{fragment}"', build)

    def test_pr7_the_kernel_says_a_grant_is_held_before_it_reads_its_key_again(self):
        # The renderer takes a grant back by its key and then reads the release slot. The kernel
        # writes the slot and then reads the key, with a full barrier between them, so one of the
        # two sees the other however they meet. Which program gets what is tested in a running
        # kernel (net/graphics_memory_test.c); no test can have the two meet at will.
        memory = (HOSTED_ARCH / "net" / "graphics_memory.c").read_text().replace("\r\n", "\n")

        def body(start, end):
            return memory[memory.index(start):memory.index(end)]

        def in_order(text, *parts):
            at = 0
            for part in parts:
                self.assertIn(part, text[at:])
                at = text.index(part, at) + len(part)

        in_order(body("static long gfx_bind(", "static long gfx_release_grant("),
                 "| DSA_SLOT_BOUND);", "smp_mb();", "gfx_load(entry + DSA_GRANT_KEY_AT) != grant.key")
        # A program's pages go before the renderer hears that it may have them back.
        in_order(body("static void gfx_let_go(", "static u64 gfx_find("),
                 "unmap_mapping_range(", "| DSA_SLOT_RELEASED);", "smp_mb();",
                 "gfx_load(entry + DSA_GRANT_KEY_AT)", "schedule_work(&gfx_note_work);")
        # A child has none of its parent's memory, and nothing looks again after a time.
        self.assertIn("VM_DONTCOPY", body("static int gfx_mmap(", "static int gfx_open("))
        for absent in ["msleep", "schedule_delayed_work", "mod_timer", "wait_event_timeout"]:
            self.assertNotIn(absent, memory)
        # What the kernel says to the renderer is what the renderer listens for.
        header = (HOSTED_ARCH.parents[3] / "hal" / "graphics" / "include" / "dsx_graphics_memory.h").read_text()
        for said, heard in [("DSA_GFX_NOTE_HELLO\t101", "kReleaseNotesHello = 101;"),
                            ("DSA_GFX_NOTE_RELEASED\t0x31525344", "kReleasedNote = 0x31525344;")]:
            self.assertIn(said, memory)
            self.assertIn(heard, header)


if __name__ == "__main__":
    unittest.main()
