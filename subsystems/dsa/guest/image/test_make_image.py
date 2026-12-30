"""Regression tests for the guest image layout helpers."""

import base64
import gzip
import hashlib
import importlib.util
import inspect
import io
import json
import re
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
import zipfile
import xml.etree.ElementTree as ET
import zlib
from pathlib import Path
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("make_image", Path(__file__).with_name("make-image.py"))
make_image = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(make_image)
import android_resources  # noqa: E402  (beside make-image.py, which finds it there)


def disabled_angle_features(props):
    """The ANGLE features a build.prop turns off: its one override line, split at colons."""
    prefix = "debug.angle.feature_overrides_disabled="
    lines = [line[len(prefix):] for line in props.splitlines() if line.startswith(prefix)]
    return lines[0].split(":") if lines else []


def bluetooth_hal(arch):
    """A dsa-bluetooth for `arch` that links what the real one does: the platform's C libraries
    and its BoringSSL."""
    machine = {"x86_64": 62, "arm64": 183}[arch]
    return KeyMintImageTests._elf(machine, ["libbinder_ndk.so", "libcrypto.so", "liblog.so", "libc.so", "libdl.so"],
                                  b"dsa-bluetooth")


class ImageLayoutTests(unittest.TestCase):
    def test_nfr2_the_cached_process_limit_applies_where_android_17_reads_it(self):
        # Android 17 takes the limit from the device configuration, which the agent sets, and
        # else from config_customizedMaxCachedProcesses (1024), never from the global setting.
        self.assertEqual(make_image.FRAMEWORK_OVERLAY_INTEGERS["config_customizedMaxCachedProcesses"], 8)
        self.assertIn("integer/config_customizedMaxCachedProcesses", make_image.framework_overlaid())
        with tempfile.TemporaryDirectory() as tmp:
            make_image.framework_overlay_sources(Path(tmp))
            values = (Path(tmp) / "res/values/dsa.xml").read_text()
        self.assertIn('<integer name="config_customizedMaxCachedProcesses">8</integer>', values)
        agent = Path(__file__).parent.parent / "agent"
        source = (agent / "src/main/kotlin/io/github/thisisthepy/dsa/agent/platform/AndroidAppProcesses.kt").read_text()
        self.assertIn('NAMESPACE = "activity_manager"', source)
        self.assertIn("DeviceConfig.setProperty(NAMESPACE, MAX_CACHED", source)
        closed = (agent / "src/main/kotlin/io/github/thisisthepy/dsa/agent/memory/ClosedApps.kt").read_text()
        self.assertIn("const val MAX_CACHED_PROCESSES = 8", closed)

    def test_nfr2_channeld_keeps_only_the_capabilities_it_still_uses(self):
        # The pageout to zram was the daemon's only use of SYS_NICE; its reports of a VM's memory
        # were the only use of SYS_RESOURCE (the stall trigger), of DAC_OVERRIDE (the watches on
        # the apps' groups) and of the groups themselves. Neither init nor the policy gives them.
        here = Path(__file__).parent
        cil = (here / "sepolicy" / "channeld.cil").read_text()
        rules = re.sub(r";[^\n]*", "", cil)
        for gone in ["sys_nice", "sys_resource", "dac_override"]:
            self.assertNotRegex(rules, rf"\(allow dsa_channeld self \(capability \([^)]*\b{gone}\b")
        # Nor does it trim or read the disk itself: the kernel asks the host for /data's space.
        self.assertNotRegex(rules, r"\(allow dsa_channeld self \(capability \([^)]*\bsys_admin\b")
        self.assertNotIn("(allow dsa_channeld userdata_block_device", rules)
        self.assertNotIn("(allow dsa_channeld metadata_file", rules)
        self.assertNotIn("(allow dsa_channeld cgroup_v2", rules)
        self.assertNotIn("(allow dsa_channeld proc_pressure_mem", rules)
        rc = (here / "dsa-channeld.rc").read_text()
        service = rc[rc.index("service dsa_channeld"):rc.index("on property:sys.boot_completed=1")]
        self.assertIn("capabilities SYS_PTRACE\n", service)

    def test_nfr2_the_kernel_process_turns_the_base_device_zram_off_whenever_it_is_set(self):
        # init.cutf_cvm.rc runs swapon_all once the boot completes while
        # persist.sys.zram_enabled is 1. Android 16 loads the persistent properties after
        # zygote-start, so a setprop at a fixed stage is undone; the property's own trigger is not.
        rc = Path(__file__).with_name("dsa-memory.rc").read_text()
        commands = [line.strip() for line in rc.splitlines() if line.strip() and not line.lstrip().startswith("#")]
        trigger = commands.index(
            "on property:persist.sys.zram_enabled=1 && property:ro.boot.fstab_suffix=dsa_hosted")
        self.assertEqual(commands[trigger + 1], "setprop persist.sys.zram_enabled 0")
        self.assertNotIn("on zygote-start && property:ro.boot.fstab_suffix=dsa_hosted", commands)

    def test_nfr9_data_is_mounted_with_discard_at_its_whole_size(self):
        # The guest's discards reach the host's sparse disk file, which gives the space back,
        # and df shows /data's whole size, the host volume's, on Android 16 and 17 alike (one
        # mount table, one kernel).
        fstab = Path(__file__).with_name("fstab.dsa").read_text()
        data = next(line.split() for line in fstab.splitlines() if " /data " in line and not line.startswith("#"))
        metadata = next(line.split() for line in fstab.splitlines() if " /metadata " in line and not line.startswith("#"))
        self.assertIn("discard", data[3].split(","))
        self.assertIn("minixdf", data[3].split(","))
        self.assertIn("discard", metadata[3].split(","))
        # statfs counts every block in use on both, their own metadata too.
        self.assertIn("minixdf", metadata[3].split(","))
        # The boot's table keeps the same options, /data's on the ext4 under the kernel's /data.
        hosted = make_image.hosted_fstab(fstab)
        self.assertIn(self._lower(data), hosted)
        self.assertIn(" ".join(metadata), hosted)

    @staticmethod
    def _lower(data):
        """The entry of userdata's ext4 in the boot's table, for /data's fields in fstab.dsa."""
        return " ".join([data[0], make_image.HOSTED_DATA_LOWER, *data[2:]])

    # The fstab flag by which each release's fs_mgr sets /data's reserved blocks at each mount
    # (tune_reserved_size: tune2fs -r and -g reserved_disk, at most 2% of the file system), as
    # ParseFsMgrFlags in fs_mgr/libfstab/fstab.cpp spells it. A flag spelled otherwise is
    # skipped with only a warning, and /data keeps mke2fs's 1%.
    RESERVED_SIZE_BY_ANDROID = {"16": "reservedsize=", "17": "reservedsize="}

    def test_nfr9_data_reserves_a_fixed_128_mib(self):
        # The blocks only root and the reserved_disk group may take are 128 MiB, as on devices
        # built from AOSP's own configuration, not mke2fs's 1% (9.3 GiB of a 933 GiB volume),
        # which apps never saw as free. One mount table for Android 16 and 17.
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(self.RESERVED_SIZE_BY_ANDROID), sorted(str(m) for m in supported["supported_majors"]),
                         "say how every supported Android release's fs_mgr spells the reserved size")
        fstab = Path(__file__).with_name("fstab.dsa").read_text()
        data = next(line.split() for line in fstab.splitlines() if " /data " in line and not line.startswith("#"))
        self.assertIn(" ".join([data[0], make_image.HOSTED_DATA_LOWER, *data[2:]]), make_image.hosted_fstab(fstab))
        for android, flag in self.RESERVED_SIZE_BY_ANDROID.items():
            with self.subTest(android=android):
                self.assertIn(f"{flag}128M", data[4].split(","), f"Android {android}'s fs_mgr reserves 1% of /data")

    # The types the inode table work names, in each supported release's platform policy:
    # /data's partition is userdata_block_device, /dev/block and its links block_device.
    ITABLE_TYPES_BY_ANDROID = {
        "16": {"userdata_block_device", "block_device", "kmsg_device", "kmsg_debug_device", "fsck"},
        "17": {"userdata_block_device", "block_device", "kmsg_device", "kmsg_debug_device", "fsck"},
    }

    def test_nfr9_data_inode_tables_are_never_zeroed_and_older_ones_given_back(self):
        # /data's inode tables take about 3.1% of its size (512-byte inodes, one per 16 KiB). The kernel no longer zeroes
        # their unused part (noinit_itable), a helper gives back what an older disk zeroed before
        # /data is mounted. One mount table and one rc for Android 16 and 17.
        here = Path(__file__).parent
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(self.ITABLE_TYPES_BY_ANDROID), sorted(str(m) for m in supported["supported_majors"]),
                         "give every supported Android release its types here")
        fstab = Path(__file__).with_name("fstab.dsa").read_text()
        data = next(line.split() for line in fstab.splitlines() if " /data " in line and not line.startswith("#"))
        self.assertIn("noinit_itable", data[3].split(","))
        self.assertIn(" ".join([data[0], make_image.HOSTED_DATA_LOWER, *data[2:]]), make_image.hosted_fstab(fstab))
        rc = (here / "dsa-channeld.rc").read_text()
        helper = rc[rc.index("service dsa_data_template"):]
        helper = helper[:helper.index("\n\n")]
        self.assertIn("seclabel u:r:dsa_data_itable:s0", helper)
        self.assertIn("user root", helper)
        self.assertIn("oneshot", helper)
        # The program that looks at the partition's start does it, when /data was unmounted cleanly
        # (channeld's tests/data_checkpoint.rs). dsa-data-disk.rc keeps the order
        # (test_nfr4_data_s_disk_is_ready_before_data_is_mounted).
        self.assertNotRegex(rc, r"(?m)^\s+(exec|exec_start|start) .*(e2fsck|dsa_data_itable)")
        cil = (here / "sepolicy" / "channeld.cil").read_text()
        rules = [
            "(allow init dsa_data_itable (process (transition siginh rlimitinh)))",
            "(allow dsa_data_itable dsa_channeld_exec (file (entrypoint read getattr map execute open)))",
            "(allow dsa_data_itable userdata_block_device (blk_file (open read write getattr ioctl)))",
            "(allowx dsa_data_itable userdata_block_device (ioctl blk_file (0x1277 0x1272)))",
            "(allow fsck block_device (lnk_file (read getattr)))",
        ]
        for rule in rules:
            self.assertIn(rule, cil)
        policy = re.sub(r";[^\n]*", "", cil)
        # The daemon never opens a block device, and neither domain touches the raw type.
        self.assertNotIn("(allow dsa_channeld userdata_block_device", policy)
        self.assertFalse(re.search(r"\(allow dsa_(channeld|data_itable) block_device \(blk_file", policy))
        named = {"userdata_block_device", "block_device", "kmsg_device", "kmsg_debug_device", "fsck"}
        for android, types in self.ITABLE_TYPES_BY_ANDROID.items():
            with self.subTest(android=android):
                self.assertEqual(named - types, set(), f"Android {android} does not declare them")
        # The partition has its label, and a build that labels it keeps its own line.
        labelled = make_image.update_vendor_file_contexts("", channeld=True)
        self.assertIn(make_image.USERDATA_DEVICE_CONTEXT, labelled.splitlines())
        own = "/dev/block/by-name/userdata  u:object_r:userdata_block_device:s0"
        kept = make_image.update_vendor_file_contexts(own + "\n", channeld=True)
        self.assertEqual([line for line in kept.splitlines() if "by-name/userdata" in line], [own])
        source = (here.parent / "channeld" / "src" / "ext4_groups.rs").read_text()
        self.assertIn("pub const BLKDISCARD: u32 = 0x1277;", source)
        self.assertIn('pub const USERDATA: &str = "/dev/block/by-name/userdata";', source)
        main = (here.parent / "channeld" / "src" / "main.rs").read_text()
        self.assertIn("Device::open_unmounted(USERDATA)", main)

    # The types the /data template names, in each supported release's platform policy.
    TEMPLATE_TYPES_BY_ANDROID = {
        "16": {"vendor_file", "vendor_configs_file", "userdata_block_device"},
        "17": {"vendor_file", "vendor_configs_file", "userdata_block_device"},
    }

    def test_nfr9_the_data_template_matches_fs_mgr(self):
        # A new /data starts at 8 GiB: the image carries an ext4 made with the same tools and
        # arguments as fs_mgr's format_ext4 (fs_mgr_format.cpp, the same in Android 16 and 17):
        # "mke2fs -t ext4 -b 4096", "-I 512" because /data's entry has quota, no metadata_csum
        # because it lacks ext_meta_csum, the build's mke2fs.conf, then "e2fsdroid -e -a /data"
        # with the image's file contexts.
        cmds = make_image.data_template_commands("/ota", "/w/mke2fs.conf", "/w/fc", "/w/raw", "/w/img")
        (mke2fs, mke2fs_env), (e2fsdroid, _), (img2simg, _) = cmds
        mke2fs = [str(a) for a in mke2fs]
        self.assertEqual(mke2fs[0], "/ota/bin/mke2fs")
        self.assertEqual(mke2fs[1:7], ["-t", "ext4", "-b", "4096", "-I", "512"])
        self.assertEqual(mke2fs_env, {"MKE2FS_CONFIG": "/w/mke2fs.conf"})
        self.assertEqual(mke2fs[mke2fs.index("-J") + 1], "size=128")
        self.assertIn("lazy_itable_init=1", mke2fs[mke2fs.index("-E") + 1].split(","))
        self.assertNotIn("-O", mke2fs)
        self.assertEqual(mke2fs[-2:], ["/w/raw", str((8 << 30) // 4096)])
        self.assertEqual([str(a) for a in e2fsdroid],
                         ["/ota/bin/e2fsdroid", "-e", "-a", "/data", "-S", "/w/fc", "/w/raw"])
        self.assertEqual([str(a) for a in img2simg], ["/ota/bin/img2simg", "/w/raw", "/w/img"])
        fstab = Path(__file__).with_name("fstab.dsa").read_text()
        data = next(line.split() for line in fstab.splitlines() if " /data " in line and not line.startswith("#"))
        flags = data[4].split(",")
        self.assertIn("quota", flags, "-I 512 is fs_mgr's for an entry with quota")
        self.assertNotIn("ext_meta_csum", flags, "fs_mgr would add metadata_csum")
        self.assertEqual(make_image.DATA_TEMPLATE, "VENDOR/etc/dsa/userdata-8g.img")
        self.assertEqual(make_image.DATA_TEMPLATE_FS_CONFIG, "vendor/etc/dsa/userdata-8g.img 0 0 644 capabilities=0x0")
        self.assertEqual(make_image.DATA_TEMPLATE_MKE2FS_CONF, "SYSTEM/etc/mke2fs.conf")
        source = (Path(__file__).parent.parent / "channeld" / "src" / "data_template.rs").read_text()
        self.assertIn('pub const TEMPLATE: &str = "/vendor/etc/dsa/userdata-8g.img";', source)

    def test_nfr9_the_data_template_is_laid_before_data_is_mounted(self):
        # Before the journal replay, in a domain which may open the partition, read its size and the template. /data's ext4 holds only names and
        # attributes, so a wiped /data gets the template's 128 MiB journal, not one mke2fs sizes
        # after the volume.
        here = Path(__file__).parent
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(self.TEMPLATE_TYPES_BY_ANDROID), sorted(str(m) for m in supported["supported_majors"]),
                         "give every supported Android release its types here")
        rc = (here / "dsa-channeld.rc").read_text()
        # dsa-data-disk.rc has it end before the journal is looked at.
        self.assertNotRegex(rc, r"(?m)^\s+(exec_start|start) dsa_data_template")
        helper = rc[rc.index("service dsa_data_template"):]
        helper = helper[:helper.index("\n\n")]
        self.assertIn("/vendor/bin/dsa-channeld --data-template\n", helper)
        self.assertIn("seclabel u:r:dsa_data_itable:s0", helper)
        self.assertIn("user root", helper)
        cil = (here / "sepolicy" / "channeld.cil").read_text()
        for rule in [
            "(allowx dsa_data_itable userdata_block_device (ioctl blk_file (0x1277 0x1272)))",
            "(allow dsa_data_itable vendor_file (dir (search)))",
            "(allow dsa_data_itable vendor_configs_file (dir (search)))",
            "(allow dsa_data_itable vendor_configs_file (file (read open getattr)))",
        ]:
            self.assertIn(rule, cil)
        named = {"vendor_file", "vendor_configs_file", "userdata_block_device"}
        for android, types in self.TEMPLATE_TYPES_BY_ANDROID.items():
            with self.subTest(android=android):
                self.assertEqual(named - types, set(), f"Android {android} does not declare them")
        source = (here.parent / "channeld" / "src" / "ext4_groups.rs").read_text()
        self.assertIn("pub const BLKGETSIZE64: u32 = 0x8008_1272;", source)
        source = (here.parent / "channeld" / "src" / "data_template.rs").read_text()
        self.assertIn('pub const MODE: &str = "--data-template";', source)
        main = (here.parent / "channeld" / "src" / "main.rs").read_text()
        self.assertIn("Device::open_unmounted(USERDATA)", main)
        self.assertEqual(make_image.DATA_TEMPLATE_JOURNAL_MIB, 128)

    FILL_TYPES_BY_ANDROID = {
        "16": {"block_device", "userdata_block_device", "system_data_root_file", "vendor_data_file", "labeledfs",
               "tmpfs", "mnt_vendor_file"},
        "17": {"block_device", "userdata_block_device", "system_data_root_file", "vendor_data_file", "labeledfs",
               "tmpfs", "mnt_vendor_file"},
    }

    def test_nfr9_data_is_grown_to_its_partition_after_it_is_mounted(self):
        # A new /data is a template smaller than its partition, a user's disk grows with its volume,
        # and fs_mgr grows no file system. Once /data is mounted, a helper asks ext4 to grow
        # online to the partition's end. It is started, not waited for, in a domain of its own whose one capability is
        # the one the resize asks for.
        here = Path(__file__).parent
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(self.FILL_TYPES_BY_ANDROID), sorted(str(m) for m in supported["supported_majors"]),
                         "give every supported Android release its types here")
        rc = (here / "dsa-channeld.rc").read_text()
        self.assertIn("on post-fs-data\n    start dsa_data_fill\n", rc)
        helper = rc[rc.index("service dsa_data_fill"):]
        helper = [line.strip() for line in helper[:helper.index("\n\n")].splitlines()]
        for option in ["service dsa_data_fill /vendor/bin/dsa-channeld --data-fill",
                       "user root", "capabilities SYS_RESOURCE", "seclabel u:r:dsa_data_fill:s0", "oneshot",
                       "disabled"]:
            self.assertIn(option, helper)
        cil = (here / "sepolicy" / "data-fill.cil").read_text()
        self.assertIn('plat_patched += "\\n" + DATA_FILL_POLICY.read_text()', Path(make_image.__file__).read_text())
        for rule in [
            "(allow init dsa_data_fill (process (transition siginh rlimitinh)))",
            "(allow dsa_data_fill dsa_channeld_exec (file (entrypoint read getattr map execute open)))",
            "(allow dsa_data_fill userdata_block_device (blk_file (open read getattr ioctl)))",
            "(allowx dsa_data_fill userdata_block_device (ioctl blk_file (0x1272)))",
            "(allow dsa_data_fill vendor_data_file (dir (search open read getattr ioctl)))",
            "(allowx dsa_data_fill vendor_data_file (ioctl dir (0x6610)))",
            "(allow dsa_data_fill tmpfs (dir (search)))",
            "(allow dsa_data_fill mnt_vendor_file (dir (search)))",
            "(allow dsa_data_fill system_data_root_file (dir (search)))",
            "(allow dsa_data_fill labeledfs (filesystem (getattr)))",
            "(allow dsa_data_fill self (capability (sys_resource)))",
        ]:
            self.assertIn(rule, cil)
        # The helper writes nothing to /data and never opens the partition to write.
        for line in cil.splitlines():
            if line.startswith("(allow dsa_data_fill ") and "kmsg" not in line:
                self.assertNotIn(" write", line, line)
                self.assertNotIn("dac_", line, line)
        named = {"block_device", "userdata_block_device", "system_data_root_file", "vendor_data_file", "labeledfs",
                 "tmpfs", "mnt_vendor_file"}
        for android, types in self.FILL_TYPES_BY_ANDROID.items():
            with self.subTest(android=android):
                self.assertEqual(named - types, set(), f"Android {android} does not declare them")
        source = (here.parent / "channeld" / "src" / "data_fill.rs").read_text()
        self.assertIn('pub const MODE: &str = "--data-fill";', source)
        self.assertIn("pub const EXT4_IOC_RESIZE_FS: u32 = 0x4008_6610;", source)
        self.assertIn('pub const DATA_FOLDER: &str = "/data/vendor";', source)
        # Where the kernel is a program of the host, /data is hosted_data, whose statfs is the
        # host volume's: the helper reads and grows the ext4 under it, where fstab.dsa_hosted
        # mounts it (HOSTED_DATA_LOWER in make-image.py).
        self.assertIn('pub const HOSTED_DATA_FOLDER: &str = "/mnt/vendor/dsa-data/vendor";', source)
        main = (here.parent / "channeld" / "src" / "main.rs").read_text()
        self.assertIn("data_fill::run(&mut SystemData, &say_line)", main)
        # /data's entry keeps minixdf, so statfs gives every block of the file system.
        fstab = Path(__file__).with_name("fstab.dsa").read_text()
        data = next(line.split() for line in fstab.splitlines() if " /data " in line and not line.startswith("#"))
        self.assertIn("minixdf", data[3].split(","))
        self.assertIn(" ".join([data[0], make_image.HOSTED_DATA_LOWER, *data[2:]]), make_image.hosted_fstab(fstab))

    def test_fr32_a_root_helper_reads_the_android_id_google_play_services_keep(self):
        # Google Play services refuse their gservices provider to the agent and keep the ID in a
        # file of their app user. AOSP's domain.te has a neverallow that forbids dac_read_search
        # outside its own list of domains, and another for opening privapp_data_file. The image's
        # secilc compile runs with -N, so it does not enforce neverallow rules and this test is
        # DSA's own guard: the daemon and the helper's domain must not use the capability or open
        # that data, so the helper init runs as root is permissive instead, as the approved root
        # command's domain is, and gets the one capability the file needs from init.
        here = Path(__file__).parent
        rules = [line for sd in (here / "sepolicy").glob("*.cil")
                 for line in sd.read_text().splitlines() if not line.lstrip().startswith(";")]
        # Only these two domains are held to it. dsa_sharemount and dsa_widevine_reset carry
        # dac_read_search for folders they own, as shipped since Nov 5 and Nov 13.
        for line in rules:
            if re.match(r"\(allow\s+(dsa_channeld|dsa_google_id)\s", line):
                self.assertNotIn("dac_read_search", line, line)
                self.assertNotIn("privapp_data_file", line, line)
        policy = "\n".join(rules)
        self.assertIn("(typepermissive dsa_google_id)", policy)
        setters = re.findall(r"\(allow\s+(\S+)\s+dsa_google_id_prop\s+\(\s*property_service\s+\(([^)]*)\)", policy)
        self.assertEqual({who for who, perms in setters if "set" in perms.split()},
                         {"dsa_channeld", "dsa_google_id"})
        rc = (here / "dsa-channeld.rc").read_text()
        block = [line.strip() for line in rc[rc.index("service dsa_google_id"):].split("\n\n")[0].splitlines()]
        for option in ["service dsa_google_id /vendor/bin/dsa-channeld --google-device-id", "user root",
                       "capabilities DAC_READ_SEARCH", "seclabel u:r:dsa_google_id:s0", "oneshot", "disabled"]:
            self.assertIn(option, block)
        self.assertIn("on property:vendor.dsa.google_device_id=request\n    start dsa_google_id", rc)
        self.assertEqual(make_image.GOOGLE_DEVICE_ID_PROPERTY_CONTEXT,
                         "vendor.dsa.google_device_id u:object_r:dsa_google_id_prop:s0 exact string")
        self.assertIn(make_image.GOOGLE_DEVICE_ID_PROPERTY_CONTEXT,
                      make_image.update_vendor_property_contexts("").splitlines())
        # The daemon reads the answer, and nothing it may reach is anything of the services'.
        self.assertRegex(policy, r"\(allow\s+dsa_channeld\s+dsa_google_id_prop\s+\(\s*file\s+\(\s*read\b")

    def test_fr21_channeld_may_clear_the_pstore_records_the_host_collected(self):
        # init leaves /sys/fs/pstore read only to system; the daemon makes it writable to
        # itself and unlinks each collected record, which erases it from the pstore disk.
        cil = (Path(__file__).parent / "sepolicy" / "channeld.cil").read_text()
        self.assertRegex(cil, r"\(allow dsa_channeld pstorefs \(dir \([^)]*\bsetattr\b[^)]*\bremove_name\b")
        self.assertRegex(cil, r"\(allow dsa_channeld pstorefs \(file \([^)]*\bunlink\b")

    # The SELinux type and class of every kernel file dsa-channeld opens, as the guest's kernel
    # labels it, and the permission an open asks of it when that is not read (dir: search). A
    # path the daemon opens that is not listed here fails the test below, so a new read cannot
    # ship without its rule (the refused /proc/vmstat read went unnoticed).
    CHANNELD_KERNEL_PATHS = {
        "/proc/bootconfig": [("proc_bootconfig", "file")],
        "/sys/fs/pstore": [("pstorefs", "dir"), ("pstorefs", "file")],
        "/proc/meminfo": [("proc_meminfo", "file")],
        "/proc/vmstat": [("proc_vmstat", "file")],
        # The process listing, the owner of each process's entry (an app's or not), and each
        # app process's /proc/<pid>/cmdline.
        "/proc": [("proc", "dir"), ("appdomain", "dir"), ("appdomain", "dir", "getattr"), ("appdomain", "file")],
        "/proc/{}/cmdline": [("appdomain", "file")],
        # The loop devices' backing files and direct I/O flags, which the daemon logs once
        # Android has booted. The folder itself is plain sysfs (Android's genfscon is
        # "/devices/virtual/block/", with the slash); its entries are sysfs_devices_block, or
        # sysfs_loop for the loop devices.
        "/sys/devices/virtual/block": [
            ("sysfs", "dir"),
            ("sysfs", "dir", "read"),
            ("sysfs", "dir", "open"),
            ("sysfs_devices_block", "dir"),
            ("sysfs_devices_block", "dir", "read"),
            ("sysfs_loop", "dir"),
            ("sysfs_loop", "file"),
        ],
        # The kernel's su guard on securityfs, which only the elevation helper writes.
        "/sys/kernel/security/dsa_su/control": [
            ("securityfs", "dir"),
            ("dsa_su_control_file", "dir"),
            ("dsa_su_control_file", "file", "write"),
        ],
    }
    # Kernel files a source names for a domain that never opens them. su_relay.rs is the
    # daemon's, and its KernelGuard writes the su guard only where a test points it at a file
    # of its own: on the guest the daemon hands each config to the elevation helper
    # (HelperGuard), because the guard refuses the daemon, which runs as system.
    CHANNELD_KERNEL_NAMED_NOT_OPENED = {("su_relay.rs", "/sys/kernel/security/dsa_su/control")}
    # What a source's mode needs from a path where it is not what the daemon needs: the memory
    # report lists the processes through /proc with the permission every domain has on it.
    CHANNELD_SOURCE_PATHS = {
        "memory_report.rs": {
            "/proc": [("proc", "dir")],
            "/proc/slabinfo": [("proc_slabinfo", "file")],
            "/proc/vmallocinfo": [("proc_vmallocinfo", "file")],
            "/proc/allocinfo": [("proc_allocinfo", "file")],
            "/sys/fs/cgroup/cgroup.stat": [("cgroup_v2", "dir"), ("cgroup_v2", "file")],
            "/sys/module/dm_bufio/parameters/current_allocated_bytes": [
                ("sysfs", "dir"),
                ("sysfs", "file"),
            ],
            # Each slab cache's reclaim_account. A merged cache's entry is a link to its
            # group's directory, so the link is read too.
            "/sys/kernel/slab": [
                ("sysfs", "dir"),
                ("sysfs", "file"),
                ("sysfs", "lnk_file"),
            ],
            # Each persistent memory disk's read-only flag, through its link in /sys/block: plain
            # plain sysfs, or sysfs_devices_block where the vendor's file_contexts say so.
            "/sys/block": [
                ("sysfs", "dir"),
                ("sysfs", "lnk_file"),
                ("sysfs", "file"),
                ("sysfs_devices_block", "dir"),
                ("sysfs_devices_block", "file"),
            ],
        },
    }
    # The modes init runs the same binary in, each in a domain of its own.
    CHANNELD_SOURCE_DOMAINS = {
        "memory_report.rs": ("dsa_memory_report", "channeld.cil"),
        "share_mount.rs": ("dsa_sharemount", "files.cil"),
        # Android's whole file tree, served to the host (dsa-channeld --guest-files).
        "guest_files.rs": ("dsa_files", "files.cil"),
        # The elevation helper (dsa-channeld --su-relay) and the commands it starts.
        "su_helper.rs": ("dsa_su", "su.cil"),
        "su_process.rs": ("dsa_su", "su.cil"),
        # KeyMint's root key from the host (dsa-channeld --keymint-key).
        "keymint_key.rs": ("dsa_keymint_key", "channeld.cil"),
        # The Google device ID helper (dsa-channeld --google-device-id). Its domain is
        # permissive, because the platform's neverallow rules forbid any rule for the file it
        # reads, so the scans below leave its source out (see the FR-32 test on the policy).
        "google_id_reader.rs": ("dsa_google_id", "channeld.cil"),
        # The page cache walk (dsa-channeld --page-cache-files), which the memory report starts:
        # it opens every file, an app's private files too, which the platform's neverallow rules
        # forbid any rule for, so its domain is permissive and the scans leave it out too.
        "page_cache_files.rs": ("dsa_page_cache_files", "channeld.cil"),
        # /data's ext4 grown to its partition (dsa-channeld --data-fill).
        "data_fill.rs": ("dsa_data_fill", "data-fill.cil"),
    }
    CHANNELD_PERMISSIVE_DOMAINS = {"dsa_google_id", "dsa_page_cache_files"}
    # The policy files the image installs together with the daemon, so a rule for one of its
    # domains may live in any of them (the daemon's root elevation rules are in su.cil).
    CHANNELD_POLICY_FILES = ("channeld.cil", "files.cil", "su.cil", "memory.cil", "data-fill.cil")

    @classmethod
    def _daemon_policy(cls, here):
        """Every rule the image installs with the daemon, as one text."""
        return "\n".join((here / "sepolicy" / name).read_text() for name in cls.CHANNELD_POLICY_FILES)

    def test_nfr2_every_kernel_file_channeld_opens_has_an_allow_rule(self):
        here = Path(__file__).parent
        src = here.parent / "channeld" / "src"
        # A path has no space or brace: "/proc/meminfo: {e}" is a message that names one.
        literal = re.compile(r'"(/(?:proc|sys)(?:/[^"\s{}]*)?)"')
        found = 0
        for source in sorted(src.glob("*.rs")):
            domain, policy_file = self.CHANNELD_SOURCE_DOMAINS.get(
                source.name, ("dsa_channeld", "channeld.cil")
            )
            if domain in self.CHANNELD_PERMISSIVE_DOMAINS:
                continue
            policy = self._daemon_policy(here)
            for number, line in enumerate(source.read_text().splitlines(), 1):
                if line.strip().startswith("//"):
                    continue
                for path in literal.findall(line):
                    if path.startswith("/proc/self/"):
                        # A process's own /proc entries are every domain's to read.
                        continue
                    if (source.name, path) in self.CHANNELD_KERNEL_NAMED_NOT_OPENED:
                        continue
                    where = f"{source.name}:{number} opens {path}"
                    paths = {**self.CHANNELD_KERNEL_PATHS, **self.CHANNELD_SOURCE_PATHS.get(source.name, {})}
                    self.assertIn(
                        path,
                        paths,
                        f"{where}, which this test does not know: add its SELinux type here "
                        f"and an allow rule for {domain} to sepolicy/{policy_file}",
                    )
                    found += 1
                    for target, cls, *asked in paths[path]:
                        perm = asked[0] if asked else "search" if cls == "dir" else "read"
                        self.assertRegex(
                            policy,
                            rf"\(allow\s+{domain}\s+{target}\s+\(\s*{cls}\s+\([^)]*\b{perm}\b",
                            f"{where}, but sepolicy/{policy_file} does not let {domain} "
                            f"{perm} {target} ({cls})",
                        )
        self.assertGreaterEqual(found, 5, "the scan found none of the daemon's kernel reads")

    # Every folder on the way down to a place on /data the daemon uses, with the label the
    # Android 16 and 17 file_contexts give it. /data/media is media_userdir_file, not the
    # storage's own label; a policy without it refused every request to the file server.
    CHANNELD_DATA_PATHS = {
        "/data/media/0": ["system_data_root_file", "media_userdir_file", "media_rw_data_file"],
        "/data/vendor/dsa/arm-translation": ["system_data_root_file", "vendor_data_file"],
        "/data/vendor/dsa/gapps": ["system_data_root_file", "vendor_data_file"],
        # The package manager's list, where root elevation finds each named app's uid.
        "/data/system/packages.list": ["system_data_root_file", "system_data_file"],
        # The user's adb key as init put it in place, which the daemon reads back.
        "/data/misc/adb/dsa_adb_keys": ["system_data_root_file", "system_data_file", "adb_keys_file"],
        # The vendor's folder of /data's ext4, which the growth of /data reaches the ext4 through:
        # /data's own, or the ext4's under the kernel's hosted_data (fstab.dsa_hosted).
        "/data/vendor": ["system_data_root_file", "vendor_data_file"],
        "/mnt/vendor/dsa-data/vendor": ["tmpfs", "mnt_vendor_file", "system_data_root_file", "vendor_data_file"],
    }
    # Paths the daemon names but never opens, so no folder on their way needs a rule. The
    # Google apps mount point is only compared with the mount points /proc/self/mounts lists.
    # The root shell's HOME is /data: the daemon only puts it in the shell's environment.
    CHANNELD_NAMED_NOT_OPENED = {"/mnt/dsa-gapps", "/data"}

    # What each file system call in the file sharing jobs asks of the storage's label
    # (media_rw_data_file), as {class: permissions}. A call not listed here fails the test, so
    # a new operation cannot ship without its rule.
    STORAGE_CALLS = {
        # Android's whole tree, served to the host (dsx/files/guest_view.rs).
        "dsa_files": {
            "fs::metadata": {"dir": "search getattr", "file": "getattr", "lnk_file": "read"},
            "fs::symlink_metadata": {"dir": "getattr", "file": "getattr", "lnk_file": "getattr"},
            "fs::set_permissions": {"dir": "setattr", "file": "setattr"},
            ".is_dir": {},
            "fs::read_dir": {"dir": "search read open"},
            "File::open": {"file": "read open"},
            "OpenOptions::new": {"dir": "write add_name", "file": "create read write open append"},
            "DirBuilder::new": {"dir": "search create write add_name"},
            "fs::remove_dir": {"dir": "write remove_name rmdir"},
            "fs::remove_file": {"dir": "write remove_name", "file": "unlink", "lnk_file": "unlink"},
            "fs::rename": {
                "dir": "write add_name remove_name rename reparent",
                "file": "rename",
                "lnk_file": "rename",
            },
        },
        "dsa_sharemount": {
            ".is_dir": {"dir": "getattr"},
            # Looks at a mounted folder, to see whether it is still there on the host.
            "fs::metadata": {"dir": "getattr"},
            "fs::remove_dir": {"dir": "write remove_name rmdir"},
            "DirBuilder::new": {"dir": "search create write add_name"},
            "chown": {"dir": "setattr"},
            "libc::mount": {"dir": "mounton"},
            "fs::read_to_string": {},
            "File::from": {},
        },
    }

    @staticmethod
    def _production_lines(source):
        """The lines of a Rust source above its test module, without comments."""
        for number, line in enumerate(source.read_text().splitlines(), 1):
            if line.strip().startswith("#[cfg(test)]"):
                return
            if not line.strip().startswith("//"):
                yield number, line

    @staticmethod
    def _granted(policy, domain, target):
        """{class: set of permissions} the policy allows `domain` on `target`."""
        granted = {}
        rule = rf"\(allow\s+{domain}\s+{target}\s+\(\s*(\w+)\s+\(([^)]*)\)\s*\)\s*\)"
        for cls, perms in re.findall(rule, policy):
            granted.setdefault(cls, set()).update(perms.split())
        return granted

    def test_fr29_every_place_on_data_channeld_uses_can_be_reached(self):
        here = Path(__file__).parent
        literal = re.compile(r'"(/(?:data|storage|sdcard|mnt)(?:/[^"]*)?)"')
        found = 0
        for source in sorted((here.parent / "channeld" / "src").glob("*.rs")):
            domain, policy_file = self.CHANNELD_SOURCE_DOMAINS.get(
                source.name, ("dsa_channeld", "channeld.cil")
            )
            if domain in self.CHANNELD_PERMISSIVE_DOMAINS:
                continue
            policy = self._daemon_policy(here)
            for number, line in self._production_lines(source):
                for path in literal.findall(line):
                    if path in self.CHANNELD_NAMED_NOT_OPENED:
                        continue
                    where = f"{source.name}:{number} uses {path}"
                    known = [p for p in self.CHANNELD_DATA_PATHS if path.startswith(p)]
                    self.assertTrue(
                        known,
                        f"{where}, which this test does not know: add the label of every "
                        f"folder on its way here and allow {domain} to search them in "
                        f"sepolicy/{policy_file}",
                    )
                    found += 1
                    for target in self.CHANNELD_DATA_PATHS[known[0]]:
                        self.assertIn(
                            "search",
                            self._granted(policy, domain, target).get("dir", set()),
                            f"{where}, but sepolicy/{policy_file} does not let {domain} "
                            f"search {target} (dir) on the way",
                        )
        self.assertGreaterEqual(found, 2, "the scan found none of the daemon's places on /data")

    # Sources of a file sharing job outside the daemon's own: the guest's side of the host's view
    # of Android's files is in the shared core.
    STORAGE_SOURCES_ELSEWHERE = {
        "dsa_files": [Path(__file__).parents[4] / "dsx" / "files" / "guest_view.rs"],
    }

    def test_fr29_the_file_sharing_jobs_are_allowed_exactly_the_storage_calls_they_make(self):
        here = Path(__file__).parent
        policy = (here / "sepolicy" / "files.cil").read_text()
        call = re.compile(r"(\b(?:fs|File|DirBuilder|libc)::\w+|\bOpenOptions::new|\.is_dir|\.exists|\bchown)\(")
        for domain, calls in self.STORAGE_CALLS.items():
            needed = {}
            sources = [here.parent / "channeld" / "src" / s
                       for s, (d, _) in self.CHANNELD_SOURCE_DOMAINS.items() if d == domain]
            sources += self.STORAGE_SOURCES_ELSEWHERE.get(domain, [])
            for source in sources:
                name = source.name
                for number, line in self._production_lines(source):
                    if line.lstrip().startswith("use "):
                        continue
                    for used in call.findall(line):
                        if used.startswith("libc::") and used != "libc::mount":
                            # Sockets and unmounts, which other rules cover.
                            continue
                        self.assertIn(
                            used,
                            calls,
                            f"{name}:{number} calls {used}, which this test does not know: say "
                            f"what it asks of media_rw_data_file and allow it to {domain} in "
                            "sepolicy/files.cil",
                        )
                        for cls, perms in calls[used].items():
                            needed.setdefault(cls, set()).update(perms.split())
            granted = self._granted(policy, domain, "media_rw_data_file")
            granted.pop("filesystem", None)
            for cls in sorted(set(needed) | set(granted)):
                self.assertEqual(
                    granted.get(cls, set()),
                    needed.get(cls, set()),
                    f"sepolicy/files.cil gives {domain} on media_rw_data_file ({cls}) other "
                    "permissions than its calls need",
                )

    def test_fr1_selects_vendor_apexes_without_the_cuttlefish_launcher(self):
        cmdline = make_image.kernel_cmdline(f"blkdevparts={make_image.SYSTEM_DISK_GUID}:1@0(misc)")
        # Where the disks are, their table, the boot's verified state and the console are the
        # host's to say at each boot.
        self.assertEqual([w for w in cmdline.split() if w.startswith(make_image.HOST_GIVEN_WORDS)], [])
        self.assertNotIn("androidboot.boot_part_uuid", cmdline)
        self.assertIn(
            "androidboot.vendor.apex.com.android.hardware.gatekeeper=com.android.hardware.gatekeeper.nonsecure",
            cmdline,
        )
        self.assertIn(
            "androidboot.vendor.apex.com.android.hardware.keymint=com.android.hardware.keymint.rust_nonsecure",
            cmdline,
        )
        self.assertIn(
            "androidboot.vendor.apex.com.android.hardware.graphics.composer=com.android.hardware.graphics.composer.ranchu",
            cmdline,
        )
        self.assertIn(
            "androidboot.vendor.apex.com.google.emulated.camera.provider.hal=com.google.emulated.camera.provider.hal",
            cmdline,
        )

    def test_fr1_avb_footer_partitions_match_the_signed_aosp_layout(self):
        sizes = dict(make_image.SMALL_PARTITIONS)
        self.assertEqual(sizes["boot_a"], 64 << 20)
        self.assertEqual(sizes["init_boot_a"], 8 << 20)
        self.assertEqual(sizes["vendor_boot_a"], 64 << 20)

    def test_fr1_the_partition_names_cover_the_gpt_ranges(self):
        layout = {
            "misc": (1 << 20, 1 << 20),
            "vbmeta_a": (66 << 20, 1 << 20),
            "super": (100 << 20, 1536 << 20),
        }
        self.assertEqual(
            make_image.command_line_partitions(layout, {"misc": "811d3bbb-a7ff-437a-857f-f54af996b190"}),
            f"blkdevparts={make_image.SYSTEM_DISK_GUID}:1048576@1048576(misc:811d3bbb-a7ff-437a-857f-f54af996b190),"
            "1048576@69206016(vbmeta_a),1610612736@104857600(super)",
        )

    def test_fr1_the_system_disk_is_named_by_its_gpt_guid_not_its_probe_order(self):
        # The kernel finds the disks in an order that changes when the host
        # attaches another (the pstore disk), so sda is not always the system disk.
        cmdline = make_image.command_line_partitions({"super": (1 << 20, 1 << 30)})
        self.assertTrue(cmdline.startswith(f"blkdevparts={make_image.SYSTEM_DISK_GUID}:"))
        self.assertEqual(make_image.kernel_disk_names(cmdline), [])
        self.assertRegex(make_image.SYSTEM_DISK_GUID,
                         r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
        self.assertNotEqual(make_image.SYSTEM_DISK_GUID, make_image.SUPER_UUID)

    def test_fr1_the_system_disk_gpt_carries_the_guid_the_command_line_names(self):
        calls = []
        rows = [
            f"   {n}   {2048 * n}   {2048 * n + 2047}   1.0 MiB   8300  {name}"
            for n, (name, _) in enumerate(make_image.SYSTEM_SMALL_PARTITIONS + [("super", 0)], start=1)
        ]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            images = root / "images"
            images.mkdir()
            (images / "super.img").write_bytes(bytes(4096))

            def fake_run(*args, **kwargs):
                calls.append([str(a) for a in args])

            def fake_subprocess_run(cmd, *args, **kwargs):
                return subprocess.CompletedProcess(cmd, 0, stdout="\n".join(rows), stderr="")

            with patch.object(make_image, "run", side_effect=fake_run), \
                 patch.object(make_image, "make_raw_disk", side_effect=lambda path, size: path.write_bytes(b"")), \
                 patch.object(make_image, "materialize_backup_gpt"), \
                 patch.object(make_image, "verified_boot_partitions", return_value=[]), \
                 patch.object(make_image, "unsigned_vbmeta_problems", return_value=[]), \
                 patch.object(make_image.subprocess, "run", side_effect=fake_subprocess_run):
                cmdline = make_image.system_disk(images, root, root, root / "system.vhdx")
        sgdisk = next(c for c in calls if "--clear" in c)
        self.assertIn(f"--disk-guid={make_image.SYSTEM_DISK_GUID}", sgdisk)
        self.assertTrue(cmdline.startswith(f"blkdevparts={make_image.SYSTEM_DISK_GUID}:"))

    def test_fr1_kernel_disk_names_are_found_and_stable_identities_are_not(self):
        found = make_image.kernel_disk_names(
            "/dev/block/sda1 /x ext4 defaults wait root=/dev/sdb2 blkdevparts=sdc:1@0(misc) /dev/vda")
        self.assertEqual(found, ["/dev/block/sda1", "/dev/sdb2", "blkdevparts=sdc:", "/dev/vda"])
        self.assertEqual(make_image.kernel_disk_names(
            "/dev/block/by-name/userdata /dev/block/by-uuid/x /dev/block/zram0 /dev/block/dm-0 /sdcard "
            f"blkdevparts={make_image.SYSTEM_DISK_GUID}:1@0(misc)"), [])

    def test_fr1_no_mount_table_or_init_script_names_a_disk_by_probe_order(self):
        here = Path(SPEC.origin).parent
        for path in [here / "fstab.dsa", *sorted(here.glob("*.rc"))]:
            self.assertEqual(make_image.kernel_disk_names(path.read_text()), [], path.name)
        cmdline = make_image.kernel_cmdline(make_image.command_line_partitions({"super": (1 << 20, 1 << 30)}))
        self.assertEqual(make_image.kernel_disk_names(cmdline), [])

    def test_fr1_the_builds_own_mount_tables_lose_their_entries_that_name_a_disk_by_probe_order(self):
        table = ("system /system erofs ro wait,logical,first_stage_mount\n"
                 "/dev/block/vdc1 /sdcard vfat defaults voldmanaged=sdcard:auto\n"
                 "/dev/block/by-name/userdata /data f2fs noatime wait\n")
        edited = make_image.without_kernel_disk_entries(table)
        self.assertEqual(make_image.kernel_disk_names(edited), [])
        self.assertIn("/dev/block/by-name/userdata /data", edited)
        self.assertIn("system /system erofs", edited)

    def test_fr1_check_image_rejects_a_disk_named_by_probe_order(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (keys_dir / "test.x509.pem").write_text("-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n")
            manifest = {"files": {}, "kernel_cmdline": "console=ttyS0 blkdevparts=sda:1048576@1048576(misc)"}
            (img_dir / "image.json").write_text(json.dumps(manifest))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr("VENDOR/etc/fstab.dsa", "/dev/block/sdb3 /data ext4 defaults wait\n")
                archive.writestr("VENDOR/etc/init/disk.rc", "on fs\n    write /dev/block/sdc 0\n")
            proc = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("the kernel command line names a disk by its probe order (blkdevparts=sda:)", proc.stdout)
        self.assertIn("system disk by its GUID", proc.stdout)
        self.assertIn("VENDOR/etc/fstab.dsa names a disk by its probe order (/dev/block/sdb3)", proc.stdout)
        self.assertIn("VENDOR/etc/init/disk.rc names a disk by its probe order (/dev/block/sdc)", proc.stdout)

    def test_fr1_verified_hash_partition_needs_a_first_stage_entry(self):
        found = [("chain", "vbmeta_system"), ("chain", "boot"), ("chain", "init_boot"), ("hash", "vendor_boot")]
        fstab = """\\
/dev/block/by-name/boot /boot emmc defaults recoveryonly,slotselect,first_stage_mount,avb=boot
/dev/block/by-name/init_boot /init_boot emmc defaults recoveryonly,slotselect,first_stage_mount,avb=init_boot
"""
        self.assertEqual(make_image.unlisted_verified_boot_partitions(found, fstab), ["vbmeta_system", "vendor_boot"])

    def test_fr36_the_image_build_signs_every_chained_vbmeta_on_every_release(self):
        # A locked boot refuses a vbmeta no key signs. The top-level vbmeta and every one it
        # chains to are signed by DSA's AVB key for every release the image is made for, and no
        # mount table entry has first stage init check a logical partition's unsigned footer
        # vbmeta (avb_keys), which logged OK_NOT_SIGNED for /system and /system_dlkm.
        signed = "Minimum libavb version:   1.0\nAlgorithm:                SHA256_RSA4096\n"
        unsigned = "Minimum libavb version:   1.0\nAlgorithm:                NONE\n"
        found = [("chain", "boot"), ("chain", "init_boot"), ("chain", "vbmeta_system"),
                 ("chain", "vbmeta_system_dlkm"), ("chain", "vbmeta_vendor_dlkm"), ("hash", "vendor_boot")]
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertLessEqual({16, 17}, set(supported["supported_majors"]))
        fstab = Path(make_image.__file__).with_name("fstab.dsa").read_text()
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "target-files.zip"
            with zipfile.ZipFile(target, "w") as archive:
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr("META/apexkeys.txt", "")
            args = make_image.key_arguments(target, "keys")
        for major in supported["supported_majors"]:
            with self.subTest(android=major):
                self.assertEqual(make_image.unsigned_vbmeta_problems(found, lambda file: signed), [])
                for name in ["vbmeta"] + [n for kind, n in found if kind == "chain"]:
                    file = make_image.PARTITION_IMAGES[f"{name}_a"]
                    problems = make_image.unsigned_vbmeta_problems(
                        found, lambda f, file=file: unsigned if f == file else signed)
                    self.assertEqual(len(problems), 1, name)
                    self.assertIn(file, problems[0])
                    # The image build gives every one of them DSA's key.
                    self.assertTrue(f"--avb_{name}_key" in args or f"{name}=keys/avb.pem" in args, name)
                missing = make_image.unsigned_vbmeta_problems(
                    found, lambda f: None if f == "vbmeta_system_dlkm.img" else signed)
                self.assertTrue(any("vbmeta_system_dlkm" in p for p in missing), missing)
                self.assertEqual(make_image.standalone_vbmeta_entries(fstab), [])
                self.assertEqual(make_image.standalone_vbmeta_entries(
                    "system /system erofs ro wait,logical,avb=vbmeta_system,avb_keys=/avb\n"), ["/system"])
                # Each logical partition still names the vbmeta its hashtree is in.
                for line in fstab.splitlines():
                    fields = line.split()
                    if line.startswith("#") or len(fields) < 5 or "logical" not in fields[4].split(","):
                        continue
                    self.assertIn("avb", [f.split("=", 1)[0] for f in fields[4].split(",")], fields[1])

    def test_fr1_windows_backed_wsl_uses_a_sparse_raw_disk(self):
        self.assertTrue(make_image.is_wsl_windows_mount(("/", "mnt", "c", "dsa", "disk.raw")))
        self.assertFalse(make_image.is_wsl_windows_mount(("/", "home", "dsa", "disk.raw")))

    def test_fr1_windows_sparse_disk_materializes_the_backup_gpt(self):
        with patch.object(make_image, "use_windows_sparse_file", return_value=True), \
             patch.object(make_image, "windows_path", return_value=r"C:\\dsa\\disk.raw"), \
             patch.object(make_image, "run") as run:
            make_image.materialize_backup_gpt(Path("disk.raw"))
        self.assertEqual(run.call_args.args[:3], ("powershell.exe", "-NoProfile", "-Command"))
        self.assertIn("16896", run.call_args.args[3])

    def test_fr1_vendor_boot_is_signed_after_its_ramdisk_changes(self):
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "target-files.zip"
            with zipfile.ZipFile(target, "w") as archive:
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr("META/apexkeys.txt", "")
            args = make_image.key_arguments(target, "keys")
        self.assertIn("--avb_extra_custom_image_key", args)
        self.assertIn("vendor_boot=keys/avb.pem", args)

    def test_fr1_userdata_keeps_fbe_without_metadata_encryption(self):
        fstab = Path(__file__).with_name("fstab.dsa").read_text()
        userdata = next(line for line in fstab.splitlines() if " /data " in line and not line.startswith("#"))
        self.assertIn("fileencryption=aes-256-xts:aes-256-hctr2", userdata)
        self.assertNotIn("keydirectory=", userdata)

    def test_pr3_graphics_library_replaces_the_vendor_gfxstream_payload(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            replacement = root / "libOpenglSystemCommon.so"
            replacement.write_bytes(b"hyper-v-gfxstream")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("VENDOR/lib64/libOpenglSystemCommon.so", b"cuttlefish-gfxstream")
                archive.writestr("SYSTEM/build.prop", b"ro.debuggable=1\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified, graphics_library=replacement)
            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(
                    archive.read("VENDOR/lib64/libOpenglSystemCommon.so"),
                    b"hyper-v-gfxstream",
                )

    def test_pr3_graphics_library_must_have_a_vendor_gfxstream_payload_to_replace(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            replacement = root / "libOpenglSystemCommon.so"
            replacement.write_bytes(b"hyper-v-gfxstream")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/build.prop", b"ro.debuggable=1\n")
            with self.assertRaisesRegex(ValueError, "does not contain"):
                make_image.modify(source, root / "modified.zip", graphics_library=replacement)

    def test_pr3_the_graphics_policy_is_applied_and_the_platforms_neverallows_stay_whole(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            plat_cil = (
                "(typeattribute appdomain)\n"
                "(type surfaceflinger)\n"
                "(typeattribute hal_graphics_allocator_server)\n"
                "(typeattribute hal_graphics_composer_server)\n"
                "(type system_server)\n"
                "(type gpu_device)\n"
                "(neverallow appdomain self (vsock_socket (create connect bind listen accept)))\n"
            )
            mapping_cil = "(typeattributeset appdomain (untrusted_app))\n"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", plat_cil)
                archive.writestr("SYSTEM/etc/selinux/mapping/35.0.cil", mapping_cil)
                archive.writestr("VENDOR/etc/selinux/plat_sepolicy_vers.txt", "35.0\n")
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy_and_mapping.sha256", "old-hash\n")
                archive.writestr("VENDOR/etc/selinux/precompiled_sepolicy.plat_sepolicy_and_mapping.sha256", "old-hash\n")
                archive.writestr("VENDOR/etc/selinux/precompiled_sepolicy", b"old-precompiled-policy")
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=1\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                new_cil = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(allow system_server gpu_device (chr_file (open read write ioctl getattr map)))",
                              new_cil)
                # A domain this release does not declare gets no rule: its policy could not compile.
                self.assertNotIn("(allow gpuservice", new_cil)
                # Every connection to the host is a device's, so the platform's rules against
                # vsock stay as they are, and none of DSA's asks for it.
                self.assertEqual([line for line in new_cil.splitlines() if "vsock_socket" in line],
                                 ["(neverallow appdomain self (vsock_socket (create connect bind listen accept)))"])

                # Verify SHA-256 hash was updated
                expected_hash = make_image.compute_plat_sepolicy_sha256(
                    new_cil.encode(), mapping_cil.encode()
                )
                self.assertEqual(
                    archive.read("SYSTEM/etc/selinux/plat_sepolicy_and_mapping.sha256").decode(),
                    expected_hash,
                )
                self.assertEqual(
                    archive.read("VENDOR/etc/selinux/precompiled_sepolicy.plat_sepolicy_and_mapping.sha256").decode(),
                    expected_hash,
                )
                # When otatools is not supplied, precompiled_sepolicy is removed so the device compiles at boot
                self.assertNotIn("VENDOR/etc/selinux/precompiled_sepolicy", archive.namelist())

    def test_fr3_the_agent_reaches_the_control_channel_in_android_17s_per_sdk_app_domain(self):
        rules = make_image.CHANNELD_POLICY.read_text()
        android17 = "(type platform_app)\n(type platform_app_36)\n"
        patched = make_image.with_versioned_app_domains(rules, android17)
        self.assertIn("(allow platform_app_36 dsa_channel_service (service_manager (find)))", patched)
        self.assertIn("(allow platform_app dsa_channel_service (service_manager (find)))", patched)
        self.assertNotIn("platform_app_36_36", patched)
        # Android 16 has no such domain, so nothing is added that its policy cannot compile.
        self.assertEqual(make_image.with_versioned_app_domains(rules, "(type platform_app)\n"), rules)

    def test_pr3_the_graphics_allocator_can_open_the_drm_device(self):
        plat_cil = "(typeattribute hal_graphics_allocator_server)\n(type graphics_device)\n"
        patched = make_image.patch_plat_sepolicy(plat_cil, make_image.SEPOLICY_FRAGMENT.read_text())
        rule = next(
            (l for l in patched.splitlines() if l.startswith("(allow hal_graphics_allocator_server graphics_device (chr_file")),
            None,
        )
        self.assertIsNotNone(rule, "the allocator has no rule for the DRM device")
        for perm in ("open", "read", "write", "ioctl"):
            self.assertIn(perm, rule)

    def test_pr3_system_server_can_reach_the_host_renderer(self):
        # system_server draws the pointer location overlay and its dialogs with HWUI, through
        # ANGLE and the Vulkan driver. Without the renderer's device its RenderThread aborts with
        # EGL_NOT_INITIALIZED and the framework restarts in a loop.
        plat_cil = "(type system_server)\n(type gpu_device)\n"
        patched = make_image.patch_plat_sepolicy(plat_cil, make_image.SEPOLICY_FRAGMENT.read_text())
        self.assertIn("(allow system_server gpu_device (chr_file (open read write ioctl getattr map)))", patched)

    def test_pr3_gpuservice_can_reach_the_host_renderer_on_each_android_release(self):
        # `cmd gpu vkjson` loads the Vulkan driver in gpuservice to list the device's memory
        # types and heaps. Refused the renderer's device, the driver found no device and vkjson printed {}.
        # Android 16 and 17 both declare gpuservice in the platform policy.
        for release, plat_cil in (
            ("16", "(type gpuservice)\n(type gpu_device)\n(type system_server)\n"),
            ("17", "(type gpuservice)\n(type gpu_device)\n(type system_server)\n"
                   "(type platform_app_36)\n"),
        ):
            with self.subTest(android=release):
                patched = make_image.patch_plat_sepolicy(plat_cil, make_image.SEPOLICY_FRAGMENT.read_text())
                self.assertIn("(allow gpuservice gpu_device (chr_file (open read write ioctl getattr map)))",
                              patched)
                self.assertIn("(allow gpuservice gpu_device (dir (search)))", patched)
        # A policy without the domain gets no rule it cannot compile.
        patched = make_image.patch_plat_sepolicy("(type system_server)\n", make_image.SEPOLICY_FRAGMENT.read_text())
        self.assertNotIn("(allow gpuservice", patched)

    def test_pr3_check_image_rejects_a_gpuservice_without_the_renderers_device(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (keys_dir / "test.x509.pem").write_text("-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n")
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr(
                    "SYSTEM/etc/selinux/plat_sepolicy.cil",
                    "(allow system_server gpu_device (chr_file (open read write ioctl)))\n",
                )
            proc = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("does not allow gpuservice to use the renderer's device", proc.stdout)
            self.assertNotIn("does not allow system_server to use", proc.stdout)

    def test_nfr2_pr3_the_driver_may_scan_its_own_pagemap_and_nothing_else(self):
        # The Vulkan driver lists the pages an app wrote with PAGEMAP_SCAN on /proc/self/pagemap;
        # the platform allows only FIOCLEX and FIONCLEX on a domain's own /proc files.
        policy = make_image.GRAPHICS_MEMORY_POLICY.read_text()
        rules = [line for line in policy.splitlines() if line and not line.startswith(";")]
        self.assertEqual(rules, ["(allowx appdomain self (ioctl file (0x6610)))",
                                 "(allowx system_server self (ioctl file (0x6610)))"])
        # 0x6610 is _IOWR('f', 16, struct pm_scan_arg) as SELinux numbers an ioctl.
        self.assertEqual((ord("f") << 8) | 16, 0x6610)

    def test_nfr2_each_domain_may_stat_its_own_userfaultfd_only(self):
        plat = (
            '(typetransition untrusted_app_34 untrusted_app_34 anon_inode "[userfaultfd]" '
            "untrusted_app_34_userfaultfd)\n"
            '(typetransition system_server system_server anon_inode "[userfaultfd]" '
            "system_server_userfaultfd)\n"
            # Not a domain's own: no rule for it.
            '(typetransition zygote appdomain anon_inode "[userfaultfd]" zygote_userfaultfd)\n'
        )
        text = make_image.userfaultfd_getattr_rules(plat)
        self.assertIn("(allow untrusted_app_34 untrusted_app_34_userfaultfd (anon_inode (getattr)))", text)
        self.assertIn("(allow system_server system_server_userfaultfd (anon_inode (getattr)))", text)
        self.assertNotIn("zygote_userfaultfd", text)
        self.assertEqual(make_image.userfaultfd_getattr_rules("(type init)\n"), "")

    def test_nfr2_the_image_carries_the_dirty_tracking_policy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            plat_cil = (
                "(typeattribute appdomain)\n(type system_server)\n"
                '(typetransition untrusted_app untrusted_app anon_inode "[userfaultfd]" '
                "untrusted_app_userfaultfd)\n"
            )
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", plat_cil)
                archive.writestr("SYSTEM/etc/selinux/mapping/35.0.cil", "")
                archive.writestr("VENDOR/etc/selinux/plat_sepolicy_vers.txt", "35.0\n")
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy_and_mapping.sha256", "old-hash\n")
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=1\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                new_cil = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            self.assertIn("(allowx appdomain self (ioctl file (0x6610)))", new_cil)
            self.assertIn("(allowx system_server self (ioctl file (0x6610)))", new_cil)
            self.assertIn("(allow untrusted_app untrusted_app_userfaultfd (anon_inode (getattr)))",
                          new_cil)

    def test_pr3_check_image_rejects_a_system_server_without_the_renderers_device(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (keys_dir / "test.x509.pem").write_text("-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n")
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr(
                    "SYSTEM/etc/selinux/plat_sepolicy.cil",
                    "(allow gpuservice gpu_device (chr_file (open read write ioctl)))\n",
                )
            proc = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("does not allow system_server to use the renderer's device", proc.stdout)
            self.assertNotIn("does not allow gpuservice to use", proc.stdout)

    def test_pr3_vendor_init_may_check_the_drm_cards(self):
        # The cards are relabelled gpu_device; Cuttlefish's init script waits for card0 as
        # vendor_init, and a refused stat makes the wait time out after five seconds.
        patched = make_image.patch_plat_sepolicy("(type vendor_init)\n(type gpu_device)\n",
                                                 make_image.SEPOLICY_FRAGMENT.read_text())
        self.assertIn("(allow vendor_init gpu_device (chr_file (getattr)))", patched)

    def test_pr3_precompiled_sepolicy_is_recompiled_when_secilc_is_present(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            otatools = root / "otatools"
            bin_dir = otatools / "bin"
            bin_dir.mkdir(parents=True)
            secilc = bin_dir / "secilc"
            # Fake secilc executable script that writes a binary policy
            secilc.write_text("#!/bin/sh\nexit 0\n")
            secilc.chmod(0o755)

            source = root / "target-files.zip"
            plat_cil = "(typeattribute appdomain)\n"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", plat_cil)
                archive.writestr("SYSTEM/etc/selinux/mapping/35.0.cil", "")
                archive.writestr("VENDOR/etc/selinux/plat_sepolicy_vers.txt", "35.0\n")
                archive.writestr("VENDOR/etc/selinux/precompiled_sepolicy", b"old-policy")
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=1\n")

            modified = root / "modified.zip"
            with patch("subprocess.run") as mock_run:
                def fake_run(cmd, *a, **kw):
                    # Write dummy output to -o argument
                    out_idx = cmd.index("-o") + 1
                    Path(cmd[out_idx]).write_bytes(b"recompiled-sepolicy-binary")
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                mock_run.side_effect = fake_run
                make_image.modify(source, modified, otatools=otatools)

            with zipfile.ZipFile(modified) as archive:
                self.assertIn("VENDOR/etc/selinux/precompiled_sepolicy", archive.namelist())
                self.assertEqual(
                    archive.read("VENDOR/etc/selinux/precompiled_sepolicy"),
                    b"recompiled-sepolicy-binary",
                )

    def test_pr3_precompiled_sepolicy_is_compiled_from_the_files_init_would_use(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            secilc = root / "otatools/bin/secilc"
            secilc.parent.mkdir(parents=True)
            secilc.write_text("#!/bin/sh\nexit 0\n")
            secilc.chmod(0o755)

            # The partitions each carry a mapping file named after the same version, and the
            # build carries mapping and genfs files for versions this vendor does not use.
            cil = {
                "SYSTEM/etc/selinux/plat_sepolicy.cil": "plat",
                "SYSTEM/etc/selinux/mapping/202504.cil": "plat mapping",
                "SYSTEM/etc/selinux/mapping/202504.compat.cil": "plat compat",
                "SYSTEM/etc/selinux/mapping/202404.cil": "old plat mapping",
                "SYSTEM/etc/selinux/plat_sepolicy_genfs_202504.cil": "genfs 202504",
                "SYSTEM/etc/selinux/plat_sepolicy_genfs_202604.cil": "genfs 202604",
                "SYSTEM_EXT/etc/selinux/system_ext_sepolicy.cil": "system_ext",
                "SYSTEM_EXT/etc/selinux/mapping/202504.cil": "system_ext mapping",
                "PRODUCT/etc/selinux/product_sepolicy.cil": "product",
                "PRODUCT/etc/selinux/mapping/202504.cil": "product mapping",
                "VENDOR/etc/selinux/plat_pub_versioned.cil": "pub versioned",
                "VENDOR/etc/selinux/vendor_sepolicy.cil": "vendor",
                "ODM/etc/selinux/odm_sepolicy.cil": "odm",
            }
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                for name, text in cil.items():
                    archive.writestr(name, text)
                archive.writestr("VENDOR/etc/selinux/plat_sepolicy_vers.txt", "202504\n")
                archive.writestr("VENDOR/etc/selinux/genfs_labels_version.txt", "202504\n")
                archive.writestr("ODM/etc/selinux/precompiled_sepolicy", b"old-policy")

            compiled = []
            with patch("subprocess.run") as mock_run:
                def fake_run(cmd, *a, **kw):
                    out = cmd.index("-o")
                    inputs = [arg for arg in cmd[1:] if arg.endswith(".cil")]
                    compiled.extend(Path(arg).read_text() for arg in inputs)
                    Path(cmd[out + 1]).write_bytes(b"policy")
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                mock_run.side_effect = fake_run
                make_image.modify(source, root / "modified.zip", otatools=root / "otatools")

            self.assertTrue(compiled[0].startswith("plat"))
            self.assertEqual(
                compiled[1:],
                [
                    "plat mapping",
                    "plat compat",
                    "system_ext",
                    "system_ext mapping",
                    "product",
                    "product mapping",
                    "pub versioned",
                    "vendor",
                    "odm",
                    "genfs 202504",
                ],
            )


    def test_fr1_the_system_disk_holds_no_partition_android_writes(self):
        # The system disk is read only. misc (into which the boot control HAL writes the boot state,
        # and aborts when it cannot), metadata and userdata are on the user's disk, which the host
        # makes: the image carries no template of one.
        system_partitions = [name for name, _ in make_image.SYSTEM_SMALL_PARTITIONS]
        self.assertIn("vbmeta_a", system_partitions)
        self.assertIn("boot_a", system_partitions)
        for name in ("misc", "metadata", "userdata"):
            self.assertNotIn(name, system_partitions)
        boot = (Path(make_image.__file__).parents[2] / "host" / "core" / "src" / "hosted_boot.rs").read_text()
        for name in ("(misc)", "(metadata)", "(userdata)"):
            self.assertIn(name, boot)
        self.assertIn('files = ["system.vhdx", "initrd.img", app_list.LIST_NAME]',
                      Path(make_image.__file__).read_text())

    def test_pr3_kernel_cmdline_selects_guest_graphics_stack(self):
        cmdline = make_image.kernel_cmdline(f"blkdevparts={make_image.SYSTEM_DISK_GUID}:1@0(misc)")
        self.assertIn("androidboot.hardware.gltransport=hvsocket", cmdline)
        self.assertIn("androidboot.hardware.egl=angle", cmdline)
        self.assertIn("androidboot.hardware.vulkan=ranchu", cmdline)
        self.assertIn("androidboot.hardware.gralloc=minigbm", cmdline)
        self.assertIn("androidboot.cpuvulkan.version=0", cmdline)

    def test_fr1_android_shares_memory_through_memfd(self):
        # libcutils falls back to /dev/ashmem unless sys.use_memfd is true, and the guest
        # kernel has no ashmem driver.
        props = make_image.edit_props("ro.debuggable=1\n")
        self.assertIn("sys.use_memfd=true\n", props)

    def test_pr3_composer_starts_without_a_display_device(self):
        # Cuttlefish's composer otherwise looks for a virtio-gpu DRM card or a goldfish
        # display, finds neither, and surfaceflinger aborts.
        cmdline = make_image.kernel_cmdline(f"blkdevparts={make_image.SYSTEM_DISK_GUID}:1@0(misc)")
        self.assertIn("androidboot.hardware.hwcomposer.mode=noop", cmdline)
        self.assertIn("androidboot.hardware.hwcomposer.display_finder_mode=noop", cmdline)

    def test_fr1_hals_whose_devices_the_guest_lacks_are_not_in_the_image(self):
        # The oemlock, UWB, Bluetooth and Thread HALs need Cuttlefish's virtio consoles or
        # radios and abort in a loop; system_server waits for the declared oemlock HAL forever.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            removed = [
                "com.google.cf.oemlock", "com.android.hardware.uwb", "com.google.cf.bt",
                "com.android.hardware.threadnetwork", "com.google.cf.nfc", "com.google.cf.rild",
                "com.google.cf.light",
            ]
            with zipfile.ZipFile(source, "w") as archive:
                for apex in removed + ["com.android.hardware.boot"]:
                    archive.writestr(f"VENDOR/apex/{apex}.apex", b"apex")
                archive.writestr("META/apexkeys.txt", "".join(
                    f'name="{apex}.apex" public_key="k.avbpubkey" private_key="k.pem" container_certificate="c.x509.pem" container_private_key="c.pk8" partition="vendor"\n'
                    for apex in removed + ["com.android.hardware.boot"]
                ))

            modified = root / "modified.zip"
            make_image.modify(source, modified)

            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                keys = archive.read("META/apexkeys.txt").decode()
            for apex in removed:
                self.assertNotIn(f"VENDOR/apex/{apex}.apex", names)
                self.assertNotIn(f'name="{apex}.apex"', keys)
            self.assertIn("VENDOR/apex/com.android.hardware.boot.apex", names)
            self.assertIn('name="com.android.hardware.boot.apex"', keys)

    def test_nfr1_example_hals_for_hardware_a_pc_lacks_are_not_in_the_image(self):
        # Each ran as a process of its own from boot and answered nothing; the framework runs
        # without each of them. The HALs the guest uses stay.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            removed = [
                "com.android.hardware.authsecret", "com.android.hardware.rebootescrow",
                "com.android.hardware.cas", "com.android.hardware.contexthub",
                "com.android.hardware.input.processor", "com.google.cf.ir",
                "com.android.hardware.memtrack", "com.android.hardware.net.nlinterceptor",
                "com.android.hardware.tetheroffload", "com.android.hardware.neuralnetworks",
                "com.android.hardware.secure_element", "com.android.hardware.usb",
                "com.android.hardware.vibrator",
                # Their users ask whether a manifest declares one first, and none does then.
                "com.android.hardware.security.authgraph", "com.android.hardware.security.secretkeeper",
            ]
            # The Wi-Fi HAL stays here: this image has the published Wi-Fi service, which waits for it.
            kept = ["com.android.hardware.boot", "com.android.hardware.wifi", "com.android.hardware.thermal",
                    "com.android.hardware.drm.clearkey"]
            with zipfile.ZipFile(source, "w") as archive:
                for apex in removed + kept:
                    archive.writestr(f"VENDOR/apex/{apex}.apex", b"apex")
                archive.writestr("META/apexkeys.txt", "".join(
                    f'name="{apex}.apex" public_key="k.avbpubkey" private_key="k.pem" container_certificate="c.x509.pem" container_private_key="c.pk8" partition="vendor"\n'
                    for apex in removed + kept
                ))
                for name in make_image.REMOVED_VENDOR_FILES:
                    archive.writestr(name, b"file")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                xml = archive.read("VENDOR/etc/permissions/dsa-unavailable-features.xml").decode()
            for apex in removed:
                self.assertNotIn(f"VENDOR/apex/{apex}.apex", names)
            for apex in kept:
                self.assertIn(f"VENDOR/apex/{apex}.apex", names)
            for name in make_image.REMOVED_VENDOR_FILES:
                self.assertNotIn(name, names)
            # Without these, system_server does not start the services that would wait for the
            # removed HALs, and the consumer IR service does not refuse to start.
            for feature in ["android.hardware.biometrics.face", "android.hardware.fingerprint",
                            "android.hardware.consumerir", "android.hardware.context_hub"]:
                self.assertIn(f'<unavailable-feature name="{feature}" />', xml)

    # The two scripts of the published build that hold an example program's service, as Android 16
    # and 17 have them on both processors (their other sections shortened).
    EXAMPLES_RC = """on early-init
    start metrics_helper

on boot
    chmod 0770 /dev/cpuctl
    start socket_vsock_proxy
    setprop ro.hardware.audio.primary goldfish

on sys-boot-completed-set && property:persist.sys.zram_enabled=1
    swapon_all

service metrics_helper /vendor/bin/metrics_helper
    group system
    user root

service socket_vsock_proxy /vendor/bin/socket_vsock_proxy -server_type=vsock -server_vsock_port=6520 -client_type=tcp -client_tcp_host=0.0.0.0 -client_tcp_port=5555
    user root

service bugreport /system/bin/dumpstate -d -p -z
    class main
    user root
    disabled
    oneshot
    keycodes 30 48

# TODO: disable this service once cuttlefish implements system suspend
service suspend_blocker /vendor/bin/suspend_blocker
    class early_hal # Start together with system_suspend HAL
    group system
    user root

on early-init
    setprop ro.setupwizard.mode ${ro.boot.setupwizard_mode}
"""
    TOMBSTONE_RC = """service tombstone_transmit /product/bin/tombstone_transmit
    # Start tombstone_transmit after /data is mounted.
    class late_start
    group system
    user root
"""
    AUDIO_PROPS = "ro.audio.usb.period_us=1000\nro.audio.ihaladaptervendorextension_enabled=true\n"

    def published_examples(self, android):
        """The members of an Android release's published build that hold its example programs, and
        their neighbours that stay."""
        members = {name: b"file" for name in make_image.EXAMPLE_FILES[android]}
        members |= {f"VENDOR/apex/{apex}.apex": b"apex" for apex in make_image.EXAMPLE_APEXES}
        members |= {
            "VENDOR/etc/init/init.cutf_cvm.rc": (self.CUTTLEFISH_RC + "\n" + self.EXAMPLES_RC).encode(),
            "PRODUCT/etc/init/init.rc": self.TOMBSTONE_RC.encode(),
            "SYSTEM/bin/tombstoned": b"file",
            "SYSTEM_EXT/bin/rpmb_dev.system": b"file",
            "SYSTEM_EXT/etc/init/rpmb_dev.system.rc": b"service rpmb_dev /system_ext/bin/rpmb_dev.system\n",
            "SYSTEM_EXT/etc/build.prop": self.AUDIO_PROPS.encode(),
        }
        return members

    def test_nfr1_example_programs_nothing_uses_are_not_in_the_image_of_any_android_release(self):
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(make_image.EXAMPLE_FILES), sorted(supported["supported_majors"]),
                         "say which example programs every supported Android release has")
        for android in make_image.EXAMPLE_FILES:
            with self.subTest(android=android), tempfile.TemporaryDirectory() as tmp:
                members = self.published_examples(android)
                source, modified = Path(tmp) / "target-files.zip", Path(tmp) / "modified.zip"
                with zipfile.ZipFile(source, "w") as archive:
                    for name, data in members.items():
                        archive.writestr(name, data)
                    archive.writestr("META/filesystem_config.txt", "system/etc 0 0 755 capabilities=0x0\n")
                    archive.writestr("META/apexkeys.txt", "".join(
                        f'name="{apex}.apex" partition="vendor"\n' for apex in make_image.EXAMPLE_APEXES))
                make_image.modify(source, modified)
                with zipfile.ZipFile(modified) as archive:
                    names = archive.namelist()
                    self.assertEqual(make_image.example_service_problems(names, archive.read), [])
                    for name in make_image.EXAMPLE_FILES[android]:
                        self.assertNotIn(name, names)
                    for apex in make_image.EXAMPLE_APEXES:
                        self.assertNotIn(f"VENDOR/apex/{apex}.apex", names)
                        self.assertNotIn(apex, archive.read("META/apexkeys.txt").decode())
                    # Its only service went, so the script did.
                    self.assertNotIn("PRODUCT/etc/init/init.rc", names)
                    for name in ["SYSTEM/bin/tombstoned", "SYSTEM_EXT/bin/rpmb_dev.system",
                                 "SYSTEM_EXT/etc/init/rpmb_dev.system.rc"]:
                        self.assertIn(name, names)
                    # audioserver would wait for the parser that went while this is set.
                    props = archive.read("SYSTEM_EXT/etc/build.prop").decode()
                    self.assertNotIn("ihaladaptervendorextension", props)
                    self.assertIn("ro.audio.usb.period_us=1000\n", props)

    def test_nfr1_a_script_shared_with_an_example_program_loses_only_its_service(self):
        services = make_image.EXAMPLE_SERVICES["VENDOR/etc/init/init.cutf_cvm.rc"]
        expected = self.EXAMPLES_RC.replace("    start socket_vsock_proxy\n", "")
        start = expected.index("service socket_vsock_proxy")
        expected = expected[:start] + expected[expected.index("service bugreport"):]
        start = expected.index("# TODO: disable this service")
        expected = expected[:start] + expected[expected.index("on early-init\n    setprop ro.setupwizard"):]
        self.assertEqual(make_image.without_services(self.EXAMPLES_RC, services), expected)
        self.assertEqual(make_image.without_services(expected, services), expected)
        # A comment that belongs to the section after the service stays with it.
        self.assertEqual(make_image.without_services(
            "service a /a\n    user root\n# About b.\nservice b /b\n    onrestart restart a\n    user root\n", ["a"]),
            "# About b.\nservice b /b\n    user root\n")
        self.assertEqual(make_image.without_services(self.TOMBSTONE_RC, ["tombstone_transmit"]), "")

    def test_nfr1_an_example_program_a_release_should_have_and_lacks_stops_the_image(self):
        for android in make_image.EXAMPLE_FILES:
            members = self.published_examples(android)
            self.assertEqual(make_image.missing_example_parts(members, members.get, android), [])
            for name in [*make_image.EXAMPLE_FILES[android], *make_image.EXAMPLE_SERVICES,
                         *(f"VENDOR/apex/{apex}.apex" for apex in make_image.EXAMPLE_APEXES)]:
                with self.subTest(android=android, name=name):
                    fewer = {n: data for n, data in members.items() if n != name}
                    problems = make_image.missing_example_parts(fewer, fewer.get, android)
                    self.assertTrue(problems)
                    self.assertTrue(all(name in problem for problem in problems), problems)
        # Android 16 never had pmgd or the motion context HAL, which is no fault of its build.
        self.assertFalse([name for name in make_image.EXAMPLE_FILES[16] if "pmgd" in name or "motioncontext" in name])
        self.assertIn("SYSTEM/bin/pmgd", make_image.EXAMPLE_FILES[17])
        self.assertTrue(make_image.missing_example_parts([], None, 99))

    def test_nfr1_what_is_left_of_an_example_program_is_found_in_the_image(self):
        image = {
            make_image.STAY_AWAKE_RC: make_image.STAY_AWAKE_COMMAND.encode(),
        }

        def problems(change):
            files = {name: data for name, data in {**image, **change}.items() if data is not None}
            return make_image.example_service_problems(files, files.get)

        self.assertEqual(problems({}), [])
        for name in [*make_image.REMOVED_EXAMPLE_FILES,
                     *(f"VENDOR/apex/{apex}.capex" for apex in make_image.EXAMPLE_APEXES)]:
            self.assertEqual(len(problems({name: b""})), 1, name)
        self.assertEqual(len(problems({"VENDOR/etc/init/init.cutf_cvm.rc": self.EXAMPLES_RC.encode()})), 3)
        with unittest.mock.patch.object(make_image, "elf_needed", lambda data: data.decode().split()):
            found = problems({"VENDOR/bin/other": b"libc.so android.hardware.motioncontext-V1-ndk.so"})
        self.assertEqual(len(found), 1, found)
        self.assertIn("VENDOR/bin/other needs android.hardware.motioncontext-V1-ndk.so", found[0])

    def test_fr10_the_guest_is_kept_from_suspending_by_a_wake_lock_with_no_program(self):
        # suspend_blocker held it before. The kernel must have the file it is written to.
        rc = (Path(__file__).parent / "dsa-stay-awake.rc").read_text()
        commands = [line for line in rc.splitlines() if line.strip() and not line.startswith("#")]
        self.assertEqual(commands, ["on init", "    write /sys/power/wake_lock dsa_stay_awake"])
        self.assertTrue(make_image.STAY_AWAKE_RC.startswith("SYSTEM/"))
        self.assertIn("system/etc/init/dsa-stay-awake.rc 0 0 644 capabilities=0x0", make_image.TRACE_FS_CONFIG)
        kernel = Path(__file__).resolve().parents[4] / "dsa" / "kernel"
        self.assertIn("CONFIG_PM_WAKELOCKS=y", (kernel / "hosted.config").read_text().splitlines())
        for lost in [{}, {make_image.STAY_AWAKE_RC: b"on init\n"}]:
            found = make_image.example_service_problems(lost, lost.get)
            self.assertEqual(len(found), 1, found)
            self.assertIn("keeps the guest from suspending", found[0])

    def test_fr44_the_work_behind_an_app_has_less_of_the_processors_than_the_app(self):
        # Every group of Android's has all processors, so its share is what tells it from the others.
        rc = (Path(__file__).parent / "dsa-processors.rc").read_text()
        commands = [line for line in rc.splitlines() if line.strip() and not line.startswith("#")]
        self.assertEqual(commands[0], "on init")
        shares = dict(re.fullmatch(r"    write /dev/cpuctl/([a-z-]+)/cpu\.shares (\d+)", line).groups()
                      for line in commands[1:])
        self.assertEqual(shares, {"background": "52"})
        # The kernel takes 2 at the least, and the others have 1024. It goes on however busy the rest is.
        self.assertTrue(2 < int(shares["background"]) < 1024)
        self.assertEqual(make_image.PROCESSORS_RC, "SYSTEM/etc/init/dsa-processors.rc")
        self.assertIn("system/etc/init/dsa-processors.rc 0 0 644 capabilities=0x0", make_image.TRACE_FS_CONFIG)
        hosted = Path(__file__).resolve().parents[4] / "dsx" / "kernel" / "linux" / "arch" / "hosted" / "configs"
        self.assertIn("CONFIG_FAIR_GROUP_SCHED=y", (hosted / "hosted.config").read_text().splitlines())

    def test_fr5_audioserver_never_waits_for_a_parameter_parser_the_image_lacks(self):
        # It waits without end while the property is true, and no app has sound meanwhile.
        self.assertIn(make_image.AUDIO_EXTENSION_PROPERTY, make_image.DROPPED_PROPS)
        self.assertEqual(make_image.AUDIO_EXTENSION_PROPERTY, "ro.audio.ihaladaptervendorextension_enabled")
        for prop_file in make_image.PROP_FILES:
            image = {make_image.STAY_AWAKE_RC: make_image.STAY_AWAKE_COMMAND.encode(),
                     prop_file: self.AUDIO_PROPS.encode()}
            found = make_image.example_service_problems(image, image.get)
            self.assertEqual(len(found), 1, found)
            self.assertIn(prop_file, found[0])
            image[prop_file] = make_image.edit_props(self.AUDIO_PROPS).encode()
            self.assertEqual(make_image.example_service_problems(image, image.get), [])

    def test_nfr1_the_biometric_hals_go_with_their_init_scripts_manifests_and_features(self):
        for name in ["VENDOR/bin/hw/android.hardware.biometrics.fingerprint-service.default",
                     "VENDOR/etc/init/face-default.rc",
                     "VENDOR/etc/vintf/manifest/fingerprint-default.xml",
                     "VENDOR/etc/permissions/android.hardware.fingerprint.xml"]:
            self.assertTrue(make_image.removed(name), name)
        self.assertFalse(make_image.removed("VENDOR/etc/permissions/android.hardware.wifi.xml"))

    def test_fr1_bluetooth_is_not_advertised_without_a_controller(self):
        # With the feature declared, system_server starts the Bluetooth stack, which aborts
        # in a loop because no HCI HAL exists.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/etc/permissions 0 2000 755 capabilities=0x0\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                xml = archive.read("VENDOR/etc/permissions/dsa-unavailable-features.xml").decode()
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
            for feature in ["android.hardware.bluetooth", "android.hardware.bluetooth_le"]:
                self.assertIn(f'<unavailable-feature name="{feature}" />', xml)
            self.assertIn("vendor/etc/permissions/dsa-unavailable-features.xml 0 0 644 capabilities=0x0", fs_config)

    def test_nfr1_androids_advertising_apps_do_not_start(self):
        # Each boot started both, and each held about 10 MiB until the agent ended it.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/etc/permissions 0 2000 755 capabilities=0x0\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                config = ET.fromstring(archive.read("VENDOR/etc/permissions/dsa-unused-apps.xml"))
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
        # SystemConfig reads this of any partition, and the package manager applies it to the class names of
        # the app's manifest: the same in the module of Android 16 and of 17.
        off = {(app.get("package"), part.get("class")) for app in config.findall("component-override")
               for part in app.findall("component") if part.get("enabled") == "false"}
        self.assertEqual(off, {
            ("com.android.ondevicepersonalization.services", ".OnDevicePersonalizationBroadcastReceiver"),
            ("com.android.ondevicepersonalization.services", ".OnDevicePersonalizationManagingServiceImpl"),
            ("com.android.ondevicepersonalization.services", ".OnDevicePersonalizationDebugServiceImpl"),
            ("com.android.federatedcompute.services", ".FederatedComputeBroadcastReceiver"),
            ("com.android.federatedcompute.services", ".FederatedComputeManagingServiceImpl"),
        })
        self.assertIn("vendor/etc/permissions/dsa-unused-apps.xml 0 0 644 capabilities=0x0", fs_config)

    def test_fr17_the_pc_feature_is_in_the_pc_vendor_sku_only(self):
        # SystemConfig reads vendor/etc/permissions/sku_pc only when the boot sets
        # ro.boot.product.vendor.sku=pc, so the feature follows the user's device identity
        # without a file written at boot. The XML holds no native code, so one file serves
        # x86_64 and arm64 on every Android release.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/etc/permissions 0 2000 755 capabilities=0x0\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                xml = archive.read("VENDOR/etc/permissions/sku_pc/dsa-pc-feature.xml").decode()
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                withdrawn = archive.read("VENDOR/etc/permissions/dsa-unavailable-features.xml").decode()
            self.assertIn('<feature name="android.hardware.type.pc" />', xml)
            self.assertIn("VENDOR/etc/permissions/sku_pc/", names)
            self.assertNotIn("android.hardware.type.pc", withdrawn)
            self.assertIn("vendor/etc/permissions/sku_pc 0 2000 755 capabilities=0x0", fs_config)
            self.assertIn("vendor/etc/permissions/sku_pc/dsa-pc-feature.xml 0 0 644 capabilities=0x0", fs_config)

    def test_fr4_nfc_and_telephony_are_not_advertised_without_the_hardware(self):
        # Declared, the NFC service and the phone process start, fail to reach their HALs and
        # time out every few seconds; each ANR dumps the stacks of many processes and takes
        # the CPU that the apps need to draw.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/etc/permissions 0 2000 755 capabilities=0x0\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                xml = archive.read("VENDOR/etc/permissions/dsa-unavailable-features.xml").decode()
            for feature in ["android.hardware.nfc", "android.hardware.nfc.any", "android.hardware.nfc.hce",
                            "android.hardware.telephony", "android.hardware.telephony.radio.access",
                            "android.hardware.telephony.subscription", "android.hardware.telephony.data",
                            "android.hardware.telephony.calling", "android.hardware.telephony.messaging",
                            "android.hardware.telephony.gsm", "android.hardware.telephony.ims"]:
                self.assertIn(f'<unavailable-feature name="{feature}" />', xml)

    def test_fr1_system_server_does_not_wait_for_a_factory_reset_protection_partition(self):
        # With ro.frp.pst set, system_server starts PersistentDataBlockService, which needs
        # an frp partition the DSA disks do not have, and dies at boot phase 500. Empty,
        # neither it nor OemLockService (without an oemlock HAL) starts.
        props = make_image.edit_props("ro.frp.pst=/dev/block/by-name/frp\n")
        self.assertIn("ro.frp.pst=\n", props)
        self.assertNotIn("by-name/frp", props)

    def test_fr36_attested_keys_fall_back_to_the_keymint_batch_key(self):
        # Cuttlefish's product properties, on Android 16 and 17 alike, leave attestation keys to
        # remote key provisioning alone. Google's server gives keys only to devices registered at
        # the factory, so every key an app asked to have attested failed. Every build.prop the
        # image edits that init reads as itself says 0 instead, the product one (read last)
        # included, and the provisioning host is left as it came.
        product = ("ro.product.product.brand=generic\n"
                   "remote_provisioning.tee.rkp_only=1\n"
                   "remote_provisioning.hostname=preprod-remoteprovisioning.googleapis.com\n")
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertLessEqual({16, 17}, set(supported["supported_majors"]))
        for major in supported["supported_majors"]:
            for arch in ["x86_64", "arm64"]:
                with self.subTest(android=major, arch=arch):
                    raw ={name: b"ro.x=1\n" for name in make_image.PROP_FILES | make_image.IDENTITY_PROP_FILES}
                    raw[make_image.PRODUCT_PROP_FILE] = product.encode()
                    # A stray 1 in another partition's file goes too.
                    raw["VENDOR/build.prop"] = b"remote_provisioning.tee.rkp_only=1\n"
                    problems = make_image.key_attestation_problems(list(raw), raw.__getitem__)
                    self.assertTrue(any(make_image.PRODUCT_PROP_FILE in p and "rkp_only=1" in p
                                        for p in problems), problems)
                    self.assertTrue(any("VENDOR/build.prop" in p for p in problems), problems)

                    built = dict(raw)
                    for name in make_image.PROP_FILES:
                        built[name] = make_image.edit_props(
                            raw[name].decode(), vendor=name in make_image.VENDOR_PROP_FILES,
                            build_tag=f"dsa{major}{arch}", product=name == make_image.PRODUCT_PROP_FILE,
                            network=name == make_image.NETWORK_PROPS_FILE).encode()
                    lines = built[make_image.PRODUCT_PROP_FILE].decode().splitlines()
                    self.assertIn("remote_provisioning.tee.rkp_only=0", lines)
                    self.assertNotIn("remote_provisioning.tee.rkp_only=1", lines)
                    self.assertIn("remote_provisioning.hostname=preprod-remoteprovisioning.googleapis.com",
                                  lines)
                    for name in make_image.PROP_FILES:
                        self.assertNotIn(b"remote_provisioning.tee.rkp_only=1", built[name], name)
                    # vendor_init may not set it, so the vendor and odm files carry no line for it,
                    # not even the stray one; the others say 0.
                    for name in make_image.PROP_FILES - make_image.VENDOR_PROP_FILES:
                        self.assertIn("remote_provisioning.tee.rkp_only=0", built[name].decode().splitlines(),
                                      name)
                    for name in make_image.VENDOR_PROP_FILES:
                        self.assertNotIn(b"remote_provisioning.tee.rkp_only", built[name], name)
                        self.assertIn("remote_provisioning.tee.rkp_only", make_image.VENDOR_FORBIDDEN_PROPS)
                    self.assertEqual([], make_image.key_attestation_problems(list(built), built.__getitem__))
                    # Without a product build.prop nothing would set it.
                    del built[make_image.PRODUCT_PROP_FILE]
                    self.assertTrue(any("missing" in p for p in
                                        make_image.key_attestation_problems(list(built), built.__getitem__)))

    # The Wi-Fi init script as the pinned Android 16 and 17 builds ship it, comments trimmed.
    WIFI_RC = (
        "on post-fs-data\n"
        "   restorecon_recursive /data/misc/apexdata/com.android.wifi\n"
        "\n"
        "on property:sys.user.0.ce_available=true\n"
        "   restorecon_recursive /data/misc_ce/0/apexdata/com.android.wifi\n"
        "\n"
        "# Below are for kernel tracing related stuff.\n"
        "on fs\n"
        "   setprop sys.wifitracing.started 0\n"
        "\n"
        "on property:sys.boot_completed=1 && property:sys.wifitracing.started=0\n"
        "   # Create trace buffer, and set basic configuration.\n"
        "   mkdir /sys/kernel/tracing/instances/wifi 711\n"
        "   restorecon_recursive /sys/kernel/tracing/instances/wifi\n"
        "   write /sys/kernel/tracing/instances/wifi/tracing_on 0\n"
        "   write /sys/kernel/tracing/instances/wifi/buffer_size_kb 1\n"
        "   write /sys/kernel/tracing/instances/wifi/trace_options disable_on_free\n"
        "\n"
        "   write /sys/kernel/tracing/instances/wifi/events/cfg80211/rdev_connect/enable 1\n"
        "   write /sys/kernel/tracing/instances/wifi/events/net/filter name==${wifi.interface:-wlan0}\n"
        "   write /sys/kernel/tracing/instances/wifi/events/net/net_dev_queue/enable 1\n"
        "   write /sys/kernel/tracing/instances/wifi/events/net/netif_receive_skb/enable 1\n"
        "\n"
        "   chown system /sys/kernel/tracing/instances/wifi/tracing_on\n"
        "   chmod 600 /sys/kernel/tracing/instances/wifi/trace\n"
        "   setprop sys.wifitracing.started 1\n"
        "\n"
        "on property:sys.boot_completed=1 && property:wifi.interface=* && property:sys.wifitracing.started=1\n"
        "   # Override default value.\n"
        "   write /sys/kernel/tracing/instances/wifi/events/net/filter name==${wifi.interface}\n"
    )

    def test_fr3_boot_completed_sets_up_no_wifi_trace_instance(self):
        # Each write into tracefs took up to two seconds, and lmkd attaches its
        # memory event programs to tracepoints behind them when boot completes, past its
        # watchdog's two seconds; the watchdog then killed the app the user had just opened.
        rc = make_image.edit_wifi_rc(self.WIFI_RC)
        self.assertNotIn("sys.wifitracing.started=0", rc)
        self.assertNotIn("instances/wifi/buffer_size_kb", rc)
        self.assertNotIn("instances/wifi/events/net/net_dev_queue/enable", rc)
        self.assertNotIn("mkdir /sys/kernel/tracing", rc)
        # The rest of the script stays: Wi-Fi's data migration and its other triggers.
        self.assertIn("on post-fs-data\n   restorecon_recursive /data/misc/apexdata/com.android.wifi\n", rc)
        self.assertIn("on property:sys.user.0.ce_available=true\n", rc)
        self.assertIn("on fs\n   setprop sys.wifitracing.started 0\n", rc)
        self.assertIn("property:sys.wifitracing.started=1\n", rc)

    NETWORK_FILES = {
        "VENDOR/build.prop": b"ro.vendor.wifi_impl=mac80211_hwsim_virtio\nro.product.vendor.name=cf\n",
        "VENDOR/etc/init/hw/init.vendor.rc":
            b"on post-fs-data && property:ro.vendor.wifi_impl=virt_wifi\n    start setup_wifi\n",
    }

    @staticmethod
    def wifi_apex(service):
        # Cuttlefish's Wi-Fi APEX: setup_wifi and its init service are in the payload image.
        out = io.BytesIO()
        with zipfile.ZipFile(out, "w") as apex:
            apex.writestr("apex_payload.img", b"\0" * 64 + service + b"\0" * 64)
        return out.getvalue()

    def network_files(self):
        files = dict(self.NETWORK_FILES)
        files["VENDOR/apex/com.google.cf.wifi.apex"] = self.wifi_apex(
            b"service setup_wifi /apex/com.google.cf.wifi/bin/setup_wifi --interface=${ro.vendor.virtwifi.port}")
        files["VENDOR/build.prop"] = make_image.edit_props(
            files["VENDOR/build.prop"].decode(), vendor=True, network=True).encode()
        return files

    def test_fr28_the_vendor_props_make_eth0_android_wifi(self):
        props = make_image.edit_props(self.NETWORK_FILES["VENDOR/build.prop"].decode(),
                                      vendor=True, network=True)
        self.assertIn("ro.vendor.wifi_impl=virt_wifi\n", props)
        self.assertIn("ro.vendor.virtwifi.port=eth0\n", props)
        self.assertIn("ro.vendor.disable_rename_eth0=1\n", props)
        self.assertNotIn("mac80211_hwsim_virtio", props)
        # Other prop files do not take vendor properties.
        self.assertNotIn("ro.vendor.wifi_impl", make_image.edit_props("ro.x=1\n"))

    def test_fr28_the_kernel_cmdline_gives_setup_wifi_its_mac_prefix_and_no_static_address(self):
        cmdline = make_image.kernel_cmdline(f"blkdevparts={make_image.SYSTEM_DISK_GUID}:1@0(misc)")
        self.assertIn(f"androidboot.wifi_mac_prefix={make_image.WIFI_MAC_PREFIX}", cmdline.split())
        self.assertNotIn("auto_eth_guest_addr", cmdline)

    def test_fr28_the_image_checker_accepts_dhcp_wifi(self):
        files = self.network_files()
        cmdline = make_image.kernel_cmdline("blkdevparts=x:1@0(misc)")
        self.assertEqual([], make_image.network_problems(list(files), files.__getitem__, cmdline))

    def test_fr28_the_image_checker_finds_what_breaks_dhcp_and_dns(self):
        cmdline = make_image.kernel_cmdline("blkdevparts=x:1@0(misc)")
        # The Cuttlefish properties as they came: no virt_wifi.
        raw = dict(self.NETWORK_FILES)
        problems = make_image.network_problems(list(raw), raw.__getitem__, cmdline)
        self.assertTrue(any("ro.vendor.wifi_impl" in p for p in problems), problems)
        # A pinned DNS server and a static address.
        files = self.network_files()
        files["VENDOR/build.prop"] += b"net.dns1=8.8.8.8\n"
        problems = make_image.network_problems(
            list(files), files.__getitem__, cmdline + " androidboot.auto_eth_guest_addr=192.168.98.2")
        self.assertTrue(any("net.dns1" in p for p in problems), problems)
        self.assertTrue(any("static address" in p for p in problems), problems)
        # No setup_wifi, and no prefix for it.
        del files["VENDOR/apex/com.google.cf.wifi.apex"]
        problems = make_image.network_problems(list(files), files.__getitem__, "console=ttyS0")
        self.assertTrue(any("com.google.cf.wifi.apex is missing" in p for p in problems), problems)
        self.assertTrue(any("wifi_mac_prefix" in p for p in problems), problems)
        # An APEX without the setup_wifi service.
        files = self.network_files()
        files["VENDOR/apex/com.google.cf.wifi.apex"] = self.wifi_apex(b"service other /bin/other")
        problems = make_image.network_problems(list(files), files.__getitem__, cmdline)
        self.assertTrue(any("no setup_wifi service" in p for p in problems), problems)

    def test_fr3_an_unrecognised_wifi_rc_is_not_passed_through(self):
        # A new build that set the trace instance up some other way would bring the stall
        # back unnoticed, so the image is not made until this edit is looked at again.
        with self.assertRaisesRegex(ValueError, "wifi.rc"):
            make_image.edit_wifi_rc("on property:sys.boot_completed=1\n"
                                    "   mkdir /sys/kernel/tracing/instances/wifi 711\n")

    def test_fr3_modify_removes_the_wifi_trace_setup_from_the_system_image(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/init/wifi.rc", self.WIFI_RC)
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                rc = archive.read("SYSTEM/etc/init/wifi.rc").decode()
            self.assertNotIn("sys.wifitracing.started=0", rc)
            self.assertIn("on post-fs-data\n", rc)

    # The first two actions of Cuttlefish's init script, the same in Android 16 and 17.
    CUTTLEFISH_RC = (
        "on early-init\n"
        "    setprop ro.hw_timeout_multiplier ${ro.boot.hw_timeout_multiplier}\n"
        "\n"
        "    start metrics_helper\n"
        "    # start module load in the background\n"
        "    start vendor.dlkm_loader\n"
        "    # specially load zram as it is a \"leaf\" GKI module\n"
        "    exec u:r:modprobe:s0 -- /system/bin/modprobe -a -d /system/lib/modules zram.ko\n"
        "    # only load vkms after virtio_gpu has been loaded\n"
        "    wait /dev/dri/card0\n"
        "    exec u:r:vendor_modprobe:s0 -- /vendor/bin/modprobe -d /vendor/lib/modules vkms.ko "
        "create_default_dev=0\n"
        "\n"
        "on init\n"
        "    # ZRAM setup\n"
        "    write /sys/block/zram0/comp_algorithm lz4\n"
        "\n"
        "service vendor.dlkm_loader /vendor/bin/dlkm_loader\n"
        "    class main\n"
        "    disabled\n"
        "    oneshot\n"
    )

    def test_nfr4_init_waits_for_no_kernel_module_the_guests_kernel_takes_none_of(self):
        self.assertEqual(len(make_image.module_loads(self.CUTTLEFISH_RC)), 4)
        rc = make_image.edit_cuttlefish_rc(self.CUTTLEFISH_RC)
        self.assertEqual(make_image.module_loads(rc), [])
        self.assertNotIn("modprobe", rc)
        self.assertNotIn("wait /dev/dri/card0", rc)
        # Everything else of the script stays.
        for line in ["    setprop ro.hw_timeout_multiplier ${ro.boot.hw_timeout_multiplier}\n",
                     "    start metrics_helper\n",
                     "on init\n    # ZRAM setup\n    write /sys/block/zram0/comp_algorithm lz4\n",
                     "service vendor.dlkm_loader /vendor/bin/dlkm_loader\n"]:
            self.assertIn(line, rc)
        # A build that loads them another way is looked at before an image is made of it.
        with self.assertRaisesRegex(ValueError, "zram"):
            make_image.edit_cuttlefish_rc("on early-init\n    start vendor.dlkm_loader\n")
        # The modules the kernel's command line names are loaded by a script of their own.
        self.assertTrue(make_image.removed("SYSTEM/etc/init/kcmdlinemodprobe.rc"))
        # The kernel takes none: it is made from tinyconfig, which has no loadable modules, and
        # neither list of options turns them on.
        repository = Path(make_image.__file__).resolve().parents[4]
        core = repository / "dsx" / "kernel" / "linux"
        self.assertIn(" tinyconfig hosted.config", (core / "build.sh").read_text())
        for options in [core / "arch" / "hosted" / "configs" / "hosted.config",
                        repository / "dsa" / "kernel" / "hosted.config"]:
            self.assertNotIn("CONFIG_MODULES=y", options.read_text())

    def test_nfr4_modify_takes_the_module_loads_out_of_the_vendor_image(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr(make_image.CUTTLEFISH_RC, self.CUTTLEFISH_RC)
                archive.writestr("SYSTEM/etc/init/kcmdlinemodprobe.rc", "on early-init\n")
            modified = Path(tmp) / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(archive.read(make_image.CUTTLEFISH_RC).decode(),
                                 make_image.edit_cuttlefish_rc(self.CUTTLEFISH_RC))
                self.assertNotIn("SYSTEM/etc/init/kcmdlinemodprobe.rc", archive.namelist())

    def test_pr3_graphics_clients_can_open_the_drm_card_minigbm_uses(self):
        # Every process that maps a graphics buffer runs minigbm's mapper, which opens the
        # vkms card. Labelled graphics_device, as Cuttlefish labels its composer's cards,
        # apps and the boot animation are refused and cannot dequeue a single buffer.
        fc = make_image.update_vendor_file_contexts(
            "/dev/dri u:object_r:gpu_device:s0\n"
            "/dev/dri/card0  u:object_r:graphics_device:s0\n"
            "/dev/dri/card1  u:object_r:graphics_device:s0\n"
            "/dev/dri/renderD128  u:object_r:gpu_device:s0\n"
        )
        self.assertIn("/dev/dri/card0  u:object_r:gpu_device:s0", fc)
        self.assertIn("/dev/dri/card1  u:object_r:gpu_device:s0", fc)
        self.assertNotIn("graphics_device", fc)
        self.assertEqual(fc.count("/dev/dri/card1 "), 1)

    def test_pr3_edit_props_sets_graphics_properties(self):
        props = make_image.edit_props("ro.debuggable=1\n")
        self.assertIn("ro.hardware.egl=angle\n", props)
        self.assertIn("ro.hardware.vulkan=ranchu\n", props)
        self.assertIn("ro.hardware.gralloc=minigbm\n", props)
        self.assertIn("ro.cpuvulkan.version=0\n", props)

    def test_fr4_angle_keeps_static_and_read_back_buffers_out_of_coherent_memory(self):
        # The guest Vulkan driver reads coherent host-visible memory back each time an app's work
        # finishes; ANGLE's own switches keep the buffers it can place elsewhere out of it.
        for vendor in (False, True):
            props = make_image.edit_props("ro.debuggable=1\n", vendor=vendor)
            self.assertIn("preferDeviceLocalMemoryHostVisible", disabled_angle_features(props))
            self.assertIn(
                "debug.angle.feature_overrides_enabled="
                "preferCachedNoncoherentForDynamicStreamBufferUsage\n", props)
            # ANGLE splits each property's value at colons: one feature name each, no spaces.
            for line in props.splitlines():
                if line.startswith("debug.angle.feature_overrides_"):
                    self.assertNotIn(" ", line)

    def test_fr22_pr3_angle_offers_the_native_fence_sync_chrome_uses_for_its_tab_strip(self):
        # Chrome's own ANGLE calls eglCreateSyncKHR for a native fence whether or not the system's
        # offers it. With the feature off each call failed ("Failed to create android native fence
        # sync object") and Chrome presented the buffer of its tab strip with no fence for the
        # GPU's work, while the tab strip in the title bar was black. The guest driver makes the
        # sync files at /dev/dsa_sync, so nothing turns the feature off.
        for vendor in (False, True):
            props = make_image.edit_props("ro.debuggable=1\n", vendor=vendor)
            self.assertNotIn("supportsAndroidNativeFenceSync", props)
            self.assertEqual(disabled_angle_features(props), ["preferDeviceLocalMemoryHostVisible"])
            self.assertEqual(props.count("debug.angle.feature_overrides_disabled="), 1)

    def test_fr32_pr3_android_reports_opengles_3_2_to_app_stores(self):
        # v0.2.1 on a real PC: ro.opengles.version was empty and `pm list features` reported
        # reqGlEsVersion=0x0, so Google Play called YouTube incompatible and left YouTube and
        # Chrome out of its search. Cuttlefish's launcher passes the version at boot, and DSA
        # does not run it, so the vendor build.prop claims it and the boot passes the same one.
        self.assertEqual(make_image.OPENGLES_VERSION, 196610)
        for vendor in [False, True]:
            props = make_image.edit_props("ro.debuggable=1\nro.opengles.version=196608\n", vendor=vendor)
            self.assertIn("ro.opengles.version=196610\n", props)
            self.assertNotIn("ro.opengles.version=196608", props)
        self.assertIn("ro.opengles.version=196610\n",
                      make_image.edit_props("ro.debuggable=1\n", vendor=True, network=True))
        for hwcomposer in [False, True]:
            cmdline = make_image.kernel_cmdline("", hwcomposer=hwcomposer)
            self.assertIn("androidboot.opengles.version=196610", cmdline.split())

    def test_fr4_android_starts_at_the_main_monitors_density(self):
        # Image test run 42562909966: without ro.sf.lcd_density SurfaceFlinger fell back to
        # 213 dpi, the host then asked each task for 160, and that density change relaunched
        # every app right after it opened; hello-vulkan crashed in the relaunch. The density
        # is now the boot's: the image names 160 for both the hwcomposer and SurfaceFlinger,
        # and the host replaces both with its main monitor's.
        cmdline = make_image.kernel_cmdline(f"blkdevparts={make_image.SYSTEM_DISK_GUID}:1@0(misc)", hwcomposer=True)
        self.assertIn(f"androidboot.dsa.display_dpi={make_image.DISPLAY_DPI}", cmdline)
        self.assertIn(f"androidboot.lcd_density={make_image.DISPLAY_DPI}", cmdline)
        self.assertIn("androidboot.lcd_density=130", make_image.kernel_cmdline("", hwcomposer=False))
        # No build.prop sets it, the input's included: init reads them before any script, and
        # the first value would hold every boot at the image's density.
        for vendor in (False, True):
            props = make_image.edit_props("ro.debuggable=1\nro.sf.lcd_density=320\n", vendor=vendor)
            self.assertNotIn("ro.sf.lcd_density", props)

    def test_pr3_vulkan_loader_uses_the_vendor_driver_not_the_cuttlefish_apex(self):
        # With ro.vulkan.apex set, the loader takes Cuttlefish's driver from its APEX,
        # which reaches the host only through virtio-gpu or the goldfish pipe. The APEX's
        # own init script sets it "on init", so dropping it from build.prop is not enough:
        # build.prop, read first, claims the read-only property with no value.
        props = make_image.edit_props("ro.vulkan.apex=com.google.cf.vulkan\nro.debuggable=1\n")
        self.assertIn("ro.vulkan.apex=\n", props)
        self.assertNotIn("com.google.cf.vulkan", props)

    def test_pr3_modify_installs_vulkan_and_opengl_libraries_and_filesystem_config(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            gl_replacement = root / "libOpenglSystemCommon.so"
            gl_replacement.write_bytes(b"hyper-v-gl")
            vk_replacement = root / "vulkan.ranchu.so"
            vk_replacement.write_bytes(b"hyper-v-vk")

            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("VENDOR/lib64/libOpenglSystemCommon.so", b"cuttlefish-gl")
                archive.writestr("SYSTEM/build.prop", b"ro.debuggable=1\n")
                archive.writestr("VENDOR/build.prop", b"ro.hardware=cutf_cvm\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor(/.*)? u:object_r:vendor_file:s0\n")
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/etc/fstab.dsa 0 0 644 capabilities=0x0\n")

            modified = root / "modified.zip"
            make_image.modify(source, modified, graphics_library=gl_replacement, vulkan_driver=vk_replacement)

            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                self.assertIn("VENDOR/lib64/libOpenglSystemCommon.so", names)
                self.assertIn("VENDOR/lib64/hw/vulkan.ranchu.so", names)
                self.assertEqual(archive.read("VENDOR/lib64/libOpenglSystemCommon.so"), b"hyper-v-gl")
                self.assertEqual(archive.read("VENDOR/lib64/hw/vulkan.ranchu.so"), b"hyper-v-vk")

                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                self.assertIn("vendor/lib64/hw/vulkan.ranchu.so 0 0 644 capabilities=0x0", fs_config)
                self.assertIn("vendor/lib64/libOpenglSystemCommon.so 0 0 644 capabilities=0x0", fs_config)

                fc = archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode()
                self.assertIn("vulkan\\.ranchu\\.so", fc)
                self.assertIn("same_process_hal_file", fc)
                self.assertIn("libOpenglSystemCommon\\.so", fc)


    def test_fr21_android_log_stays_in_memory_and_the_console_quiets_after_boot(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            ueventd_text = "# seriallogging\n/dev/hvc2 0660 system logd\n"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("VENDOR/etc/ueventd.rc", ueventd_text)
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/etc/ueventd.rc 0 0 644 capabilities=0x0\n")
                archive.writestr("META/filesystem_config.txt", "system/etc 0 0 755 capabilities=0x0\n")

            modified = root / "modified.zip"
            make_image.modify(source, modified)

            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                # Nothing writes Android's log to the serial console or to a file.
                self.assertFalse(any("console-logcat" in name for name in names), names)
                for name in names:
                    if name.endswith(".rc"):
                        self.assertNotIn("/system/bin/logcat", archive.read(name).decode(), name)
                self.assertEqual(archive.read("VENDOR/etc/ueventd.rc").decode(),
                                 make_image.add_host_program_ueventd_rules(ueventd_text))
                console = archive.read("SYSTEM/etc/init/dsa-console.rc").decode()
                self.assertIn("on property:sys.boot_completed=1", console)
                self.assertIn("write /proc/sys/kernel/printk 1", console)
                fs_config = archive.read("META/filesystem_config.txt").decode()
                self.assertIn("system/etc/init/dsa-console.rc 0 0 644 capabilities=0x0", fs_config)
                self.assertIn("write /proc/sys/kernel/poweroff_cmd",
                              archive.read(make_image.POWER_OFF_RC).decode())
                self.assertIn("system/etc/init/dsa-power-off.rc 0 0 644 capabilities=0x0", fs_config)
                vendor_fs = archive.read("META/vendor_filesystem_config.txt").decode()
                self.assertNotIn("console-logcat", vendor_fs)
        # logd keeps the kernel's log, which `dsa logcat -b kernel` reads.
        self.assertIn("ro.logd.kernel=true", make_image.edit_props("").splitlines())

    def test_pr6_the_control_daemon_is_installed_in_its_own_domain(self):
        # The daemon reads the boot's secret from /proc/bootconfig, so it needs a domain
        # allowed to; no app domain gains that.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            daemon = root / "dsa-channeld"
            daemon.write_bytes(b"\x7fELF daemon")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n(typeattribute appdomain)\n")
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                archive.writestr("META/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")

            modified = root / "modified.zip"
            make_image.modify(source, modified, channeld=daemon)

            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(archive.read("VENDOR/bin/dsa-channeld"), b"\x7fELF daemon")
                rc = archive.read("VENDOR/etc/init/dsa-channeld.rc").decode()
                self.assertIn("priority -10", rc)
                self.assertIn("service dsa_channeld /vendor/bin/dsa-channeld", rc)
                self.assertIn("stdio_to_kmsg", rc)
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                self.assertIn("vendor/bin/dsa-channeld 0 2000 755 capabilities=0x0", fs_config)
                self.assertIn("vendor/etc/init/dsa-channeld.rc 0 0 644 capabilities=0x0", fs_config)
                for contexts in ["VENDOR/etc/selinux/vendor_file_contexts", "META/vendor_file_contexts"]:
                    self.assertIn(
                        "/vendor/bin/dsa-channeld u:object_r:dsa_channeld_exec:s0",
                        archive.read(contexts).decode(),
                    )
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(typetransition init dsa_channeld_exec process dsa_channeld)", policy)
                self.assertIn("(allow dsa_channeld proc_bootconfig (file (read open getattr)))", policy)
                # stdio_to_kmsg hands it /dev/kmsg_debug; denied, its messages are lost.
                self.assertIn("(allow dsa_channeld kmsg_debug_device (chr_file (write append getattr)))", policy)
                self.assertIn("(allow dsa_channeld dsa_host_control_device (chr_file", policy)
                self.assertNotRegex(policy, r"\(allow (appdomain|untrusted_app)\S* proc_bootconfig")

    def test_fr3_the_channel_service_is_declared_labelled_and_allowed(self):
        # The agent and the hwcomposer reach the daemon over binder. servicemanager refuses
        # a VINTF-stable service the vendor manifest does not declare, and checks every
        # registration and lookup against the label vendor_service_contexts gives it.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            daemon = root / "dsa-channeld"
            daemon.write_bytes(b"daemon")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr(
                    "VENDOR/etc/selinux/vendor_service_contexts",
                    "android.hardware.graphics.composer3.IComposer/default u:object_r:hal_graphics_composer_service:s0\n",
                )

            modified = root / "modified.zip"
            make_image.modify(source, modified, channeld=daemon)

            with zipfile.ZipFile(modified) as archive:
                manifest = archive.read("VENDOR/etc/vintf/manifest/dsa-channel.xml").decode()
                self.assertIn('<hal format="aidl">', manifest)
                self.assertIn("<name>io.github.thisisthepy.dsa.channel</name>", manifest)
                self.assertIn("<version>1</version>", manifest)
                self.assertIn("<fqname>IChannel/default</fqname>", manifest)
                contexts = archive.read("VENDOR/etc/selinux/vendor_service_contexts").decode().splitlines()
                self.assertIn(
                    "android.hardware.graphics.composer3.IComposer/default u:object_r:hal_graphics_composer_service:s0",
                    contexts,
                )
                self.assertIn(
                    "io.github.thisisthepy.dsa.channel.IChannel/default u:object_r:dsa_channel_service:s0",
                    contexts,
                )
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                self.assertIn("vendor/etc/vintf/manifest/dsa-channel.xml 0 0 644 capabilities=0x0", fs_config)
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(typeattributeset service_manager_type (dsa_channel_service))", policy)
                self.assertIn("(allow dsa_channeld dsa_channel_service (service_manager (add find)))", policy)
                self.assertIn("(allow dsa_channeld servicemanager (binder (call transfer)))", policy)
                for client in ["system_app", "platform_app", "hal_graphics_composer_server"]:
                    self.assertIn(f"(allow {client} dsa_channel_service (service_manager (find)))", policy)
                    self.assertIn(f"(allow {client} dsa_channeld (binder (call transfer)))", policy)
                    # The listener callbacks go the other way.
                    self.assertIn(f"(allow dsa_channeld {client} (binder (call transfer)))", policy)
                # servicemanager tells the hwcomposer each time the daemon's service is
                # registered, a call back the platform's policy does not allow the composer HAL.
                self.assertIn("(allow servicemanager hal_graphics_composer_server (binder (call transfer)))", policy)
                # Only the daemon registers the service. (The other add is Widevine's service,
                # declared because this vendor policy has none of its types.)
                self.assertEqual(re.findall(r"\(allow (\S+) dsa_channel_service \(service_manager \(add", policy),
                                 ["dsa_channeld"])
                # The agent's process carries MLS categories; without this the daemon cannot read
                # its name, refuses it as the sender, and every boot ends Stalled. Opening
                # /proc/<pid>/cmdline also checks getattr, and a refusal is logged on every call.
                for client in ["system_app", "platform_app"]:
                    self.assertIn(f"(allow dsa_channeld {client} (dir (search)))", policy)
                    self.assertIn(f"(allow dsa_channeld {client} (file (read open getattr)))", policy)
                self.assertIn("(typeattributeset mlstrustedsubject (dsa_channeld))", policy)

    # What each supported release's platform policy says about the hwcomposer's domain, read in
    # AOSP's system/sepolicy (private/hal_graphics_composer.te, private/servicemanager.te,
    # vendor/hal_graphics_composer_default.te, public/te_macros) and Cuttlefish's
    # shared/graphics/sepolicy and shared/sepolicy, at android16-release, android16-qpr2-release
    # and android17-release. Both declare the two types the rule names. Neither lets
    # servicemanager call the composer HAL back: no binder_use names it, servicemanager's own
    # rules give every domain only transfer, and the composer HAL has only
    # binder_call(hal_graphics_composer_server, servicemanager), its calls to servicemanager.
    COMPOSER_CALLBACK_BY_ANDROID = {
        "16": {"declares": {"servicemanager", "hal_graphics_composer_server"}, "platform_calls_back": False},
        "17": {"declares": {"servicemanager", "hal_graphics_composer_server"}, "platform_calls_back": False},
    }

    def test_fr3_servicemanager_may_tell_the_hwcomposer_the_daemon_is_registered(self):
        # The hwcomposer never looks for dsa-channeld: it asks servicemanager to tell it each time
        # the daemon's service is registered, and subscribes then. That notice is a binder call
        # from servicemanager into the hwcomposer, which SELinux refuses unless a rule allows it,
        # and then the hwcomposer never hears of the daemon and no task gets a window.
        here = Path(__file__).parent
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(self.COMPOSER_CALLBACK_BY_ANDROID), sorted(str(m) for m in supported["supported_majors"]),
                         "give every supported Android release its case here")
        policy = re.sub(r";[^\n]*", "", (here / "sepolicy" / "channeld.cil").read_text())
        callback = "(allow servicemanager hal_graphics_composer_server (binder (call transfer)))"
        for android, case in self.COMPOSER_CALLBACK_BY_ANDROID.items():
            with self.subTest(android=android):
                self.assertEqual({"servicemanager", "hal_graphics_composer_server"} - case["declares"], set(),
                                 f"Android {android} does not declare them")
                if not case["platform_calls_back"]:
                    self.assertIn(callback, policy, f"Android {android} refuses servicemanager's call back")
                # servicemanager reports the service only to a process that may find it.
                self.assertIn("(allow hal_graphics_composer_server dsa_channel_service (service_manager (find)))", policy)
                self.assertIn("(allow hal_graphics_composer_server dsa_channeld (binder (call transfer)))", policy)
        # The hwcomposer builds the shared client, and its link-time stand-in for libbinder_ndk
        # names the two platform calls that client makes, which the NDK's copy leaves out.
        cmake = (here.parent / "hwcomposer" / "CMakeLists.txt").read_text()
        self.assertIn("subsystems/dsa/guest/channel_link/channel_client.cpp", cmake)
        self.assertIn("subsystems/dsa/guest/channel_link/channel_link.cpp", cmake)
        client = (here.parent / "channel_link" / "channel_client.cpp").read_text()
        stub = (here.parent / "hwcomposer" / "binder_ndk_platform_stub.c").read_text()
        for call in ["AServiceManager_registerForServiceNotifications", "AServiceManager_NotificationRegistration_delete"]:
            self.assertIn(f"{call}(", client)
            self.assertIn(f"{call}(", stub)

    # What each supported release's platform policy lets servicemanager call back, among the
    # domains of the programs that build the shared channel client. Read in AOSP's system/sepolicy
    # at android16-release, android16-qpr2-release and android17-release (private/hal_power.te,
    # private/hal_health.te, private/hal_bluetooth.te, private/hal_gnss.te,
    # private/hal_graphics_composer.te, public/te_macros), and in the compiled policy AOSP keeps
    # for each release (prebuilts/api/202504 and 202604, *_plat_sepolicy.cil). The GNSS HAL has
    # binder_use(hal_gnss_server). The health and Bluetooth HALs have wakelock_use(hal_health_server)
    # and wakelock_use(hal_bluetooth), and wakelock_use calls binder_use, so the compiled policy
    # lets servicemanager call hal_health_server and hal_bluetooth, the attribute every Bluetooth
    # HAL server domain carries. The power and composer HALs have only
    # binder_call(hal_power_server, servicemanager) and binder_call(hal_graphics_composer_server,
    # servicemanager), their own calls to servicemanager, which give servicemanager transfer and
    # no call. The radio HAL has wakelock_use(hal_telephony_server) in both (private/hal_telephony.te).
    CHANNEL_CALLBACK_BY_ANDROID = {
        "16": {"platform_calls_back": {"hal_gnss_server", "hal_health_server", "hal_bluetooth_server",
                                       "hal_telephony_server"}},
        "17": {"platform_calls_back": {"hal_gnss_server", "hal_health_server", "hal_bluetooth_server",
                                       "hal_telephony_server"}},
    }

    def test_fr3_fr26_pr4_servicemanager_may_tell_every_channel_hal_the_daemon_is_registered(self):
        # Every program that builds the shared channel client subscribes only when servicemanager
        # calls it back with dsa-channeld's registration. Refused, the program never hears of the
        # daemon: on Development build 83 (Android 17) dsa-power logged "the control channel daemon
        # is not there" from boot on and the host never got a power hint. The power and health
        # HALs moved to the notice in 7c5eac4f2 (#1186) and the Bluetooth HAL in 44b561832 (#1290),
        # and none of their tests looked at the policy that lets the notice in.
        here = Path(__file__).parent
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(self.CHANNEL_CALLBACK_BY_ANDROID), sorted(str(m) for m in supported["supported_majors"]),
                         "give every supported Android release its case here")

        # Each program that builds the client, found from the CMake files, so a HAL moved to it
        # later fails here until it has an entry and a rule.
        builders = {}
        for cmake in sorted(here.parent.glob("*/CMakeLists.txt")):
            text = cmake.read_text()
            if "subsystems/dsa/guest/channel_link/channel_client.cpp" in text:
                for program in re.findall(r"add_executable\(\s*([\w-]+)", text):
                    builders[program] = cmake.parent.name
        entries = {program: (domain, policy_file) for program, domain, policy_file, _ in make_image.CHANNEL_CALLBACK_HALS}
        self.assertEqual(sorted(builders), sorted(entries),
                         "give every program that builds subsystems/dsa/guest/channel_link an entry in CHANNEL_CALLBACK_HALS")

        # The domain each program runs in, from the label make-image.py gives its binary. A
        # vendor policy's <hal>_default domain is one of <hal>_server; a domain DSA declares
        # itself (dsa_fingerprint) is one of the HAL server attributes its policy files give it.
        dsa_policy = re.sub(r";[^\n]*", "", "\n".join(
            path.read_text() for path in sorted((here / "sepolicy").glob("*.cil"))))
        def server_attribute(domain):
            if domain == "hal_radio_default":
                # vendor/hal_radio_default.te: hal_server_domain(hal_radio_default, hal_telephony).
                return "hal_telephony_server"
            if domain.endswith("_default"):
                return domain[:-len("_default")] + "_server"
            servers = [attribute for attribute, members in re.findall(
                           r"\(typeattributeset\s+(hal_\w+_server)\s+\(([^()]*)\)\s*\)", dsa_policy)
                       if domain in members.split()]
            return servers[0] if len(servers) == 1 else None
        labels = {}
        def collect(value):
            if isinstance(value, str):
                match = re.fullmatch(r"/vendor/bin/hw/(\S+) u:object_r:(\S+)_exec:s0", value)
                if match:
                    labels[match.group(1)] = server_attribute(match.group(2))
            elif isinstance(value, (list, tuple)):
                for item in value:
                    collect(item)
        for value in vars(make_image).values():
            collect(value)

        for program, (domain, policy_file) in entries.items():
            with self.subTest(program=program):
                self.assertEqual(labels.get(program), domain,
                                 f"{program} runs in another domain than its entry names")
                policy = re.sub(r";[^\n]*", "", (here / "sepolicy" / policy_file).read_text())
                callback = f"(allow servicemanager {domain} (binder (call transfer)))"
                # The image names every one, so none depends on how the platform's macros grant it.
                self.assertIn(callback, policy, f"{policy_file} does not let servicemanager call {program} back")
                # servicemanager reports the service only to a process that may find it.
                self.assertIn(f"(allow {domain} dsa_channel_service (service_manager (find)))", policy)
                self.assertIn(f"(allow {domain} dsa_channeld (binder (call transfer)))", policy)
                for android, case in self.CHANNEL_CALLBACK_BY_ANDROID.items():
                    if domain not in case["platform_calls_back"]:
                        self.assertIn(callback, policy, f"Android {android} refuses servicemanager's call back")

    def test_fr3_fr26_pr4_check_image_rejects_a_policy_that_refuses_the_registration_notice(self):
        # An image whose policy lets servicemanager call back the hwcomposer and nothing else.
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (keys_dir / "test.x509.pem").write_text("-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n")
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr(
                    "SYSTEM/etc/selinux/plat_sepolicy.cil",
                    "(allow servicemanager hal_graphics_composer_server (binder (call transfer)))\n"
                    "(allow hal_power_server servicemanager (binder (call transfer)))\n"
                    "(allow servicemanager hal_power_server (binder (transfer)))\n",
                )
            proc = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertNotIn("tell dsa-hwcomposer the daemon is registered", proc.stdout)
            for program in ["dsa-power", "dsa-radio", "dsa-bluetooth"]:
                self.assertIn(f"does not let servicemanager tell {program} the daemon is registered", proc.stdout)

    def test_fr3_the_channel_service_is_labelled_without_vendor_service_contexts(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            daemon = root / "dsa-channeld"
            daemon.write_bytes(b"daemon")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified, channeld=daemon)
            with zipfile.ZipFile(modified) as archive:
                # With Widevine's service, which the image always labels.
                self.assertEqual(
                    archive.read("VENDOR/etc/selinux/vendor_service_contexts").decode(),
                    "io.github.thisisthepy.dsa.channel.IChannel/default u:object_r:dsa_channel_service:s0\n"
                    f"{make_image.WIDEVINE_SERVICE_CONTEXT}\n",
                )

    def test_fr3_the_service_name_matches_the_aidl_package(self):
        aidl = Path(__file__).parents[1] / "aidl/io/github/thisisthepy/dsa/channel/IChannel.aidl"
        package = next(
            line.split()[1].rstrip(";") for line in aidl.read_text().splitlines() if line.startswith("package ")
        )
        self.assertEqual(make_image.CHANNEL_INSTANCE, f"{package}.IChannel/default")

    def test_pr6_the_daemon_label_reaches_the_file_contexts_the_images_are_built_from(self):
        # mkfs.erofs labels the vendor image from META/file_contexts.bin. Left as it was,
        # the daemon came out as vendor_file and init refused to start it.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            daemon = root / "dsa-channeld"
            daemon.write_bytes(b"daemon")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_file_contexts", "/system/bin/init u:object_r:init_exec:s0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                archive.writestr("META/file_contexts.bin", b"\x8a\xff\x7c\xf9 compiled")

            modified = root / "modified.zip"
            make_image.modify(source, modified, channeld=daemon)

            with zipfile.ZipFile(modified) as archive:
                lines = archive.read("META/file_contexts.bin").decode().splitlines()
            self.assertEqual(lines[0], "/system/bin/init u:object_r:init_exec:s0")
            self.assertIn("/vendor/bin/sh u:object_r:vendor_shell_exec:s0", lines)
            self.assertIn("/vendor/bin/dsa-channeld u:object_r:dsa_channeld_exec:s0", lines)

    def test_pr6_without_a_control_daemon_the_image_has_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                self.assertNotIn("VENDOR/bin/dsa-channeld", archive.namelist())
                self.assertNotIn("VENDOR/etc/init/dsa-channeld.rc", archive.namelist())
                self.assertNotIn("VENDOR/etc/vintf/manifest/dsa-channel.xml", archive.namelist())
                # vendor_service_contexts labels Widevine's service alone.
                self.assertEqual(archive.read("VENDOR/etc/selinux/vendor_service_contexts").decode(),
                                 make_image.WIDEVINE_SERVICE_CONTEXT + "\n")
                self.assertNotIn("dsa_channeld", archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode())

    def _target_files_with_system_ext(self, root):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr(
                "META/apkcerts.txt",
                'name="Settings.apk" certificate="build/make/target/product/security/platform.x509.pem" '
                'private_key="build/make/target/product/security/platform.pk8" partition="system_ext"\n',
            )
            archive.writestr("META/apexkeys.txt", "")
            archive.writestr(
                "META/system_ext_filesystem_config.txt",
                "system_ext/priv-app 0 0 755 capabilities=0x0\n",
            )
        return source

    def test_fr3_the_agent_is_installed_as_a_privileged_app(self):
        # The agent reads every app's tasks and starts and ends them, which only a privileged
        # app may; the framework refuses to boot if its privileged permissions are not listed.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._target_files_with_system_ext(root)
            agent = root / "agent.apk"
            agent.write_bytes(b"PK agent")

            modified = root / "modified.zip"
            make_image.modify(source, modified, agent=agent)

            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(archive.read("SYSTEM_EXT/priv-app/DsaAgent/DsaAgent.apk"), b"PK agent")
                permissions = archive.read("SYSTEM_EXT/etc/permissions/privapp-permissions-dsa-agent.xml").decode()
                self.assertIn('<privapp-permissions package="io.github.thisisthepy.dsa.agent">', permissions)
                fs_config = archive.read("META/system_ext_filesystem_config.txt").decode().splitlines()
                self.assertIn("system_ext/priv-app 0 0 755 capabilities=0x0", fs_config)
                self.assertIn("system_ext/priv-app/DsaAgent 0 0 755 capabilities=0x0", fs_config)
                self.assertIn("system_ext/priv-app/DsaAgent/DsaAgent.apk 0 0 644 capabilities=0x0", fs_config)
                self.assertIn(
                    "system_ext/etc/permissions/privapp-permissions-dsa-agent.xml 0 0 644 capabilities=0x0",
                    fs_config,
                )

    def test_fr36_the_agents_backup_transport_is_listed_for_the_backup_manager(self):
        # Android's backup manager uses a transport only when a sysconfig file lists it.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._target_files_with_system_ext(root)
            agent = root / "agent.apk"
            agent.write_bytes(b"PK agent")
            modified = root / "modified.zip"
            make_image.modify(source, modified, agent=agent)
            with zipfile.ZipFile(modified) as archive:
                listed = archive.read(make_image.AGENT_SYSCONFIG).decode()
                fs_config = archive.read("META/system_ext_filesystem_config.txt").decode().splitlines()
        self.assertIn('<backup-transport-whitelisted-service', listed)
        self.assertIn('service="io.github.thisisthepy.dsa.agent/'
                      'io.github.thisisthepy.dsa.agent.platform.HostBackupTransportService"', listed)
        self.assertIn("system_ext/etc/sysconfig/sysconfig-dsa-agent.xml 0 0 644 capabilities=0x0", fs_config)
        manifest = (make_image.REPO / "subsystems/dsa/guest/agent/src/main/AndroidManifest.xml").read_text()
        self.assertIn('android:name=".platform.HostBackupTransportService"', manifest)

    def test_fr11_the_agent_holds_the_storage_permissions_that_open_android_obb_to_it(self):
        # The agent puts the expansion files of an app the host installs in the app's folder
        # under Android/obb/, which Android opens to an installer only while it holds the
        # storage permissions. They are runtime permissions, so the image grants them.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._target_files_with_system_ext(root)
            agent = root / "agent.apk"
            agent.write_bytes(b"PK agent")
            modified = root / "modified.zip"
            make_image.modify(source, modified, agent=agent)
            with zipfile.ZipFile(modified) as archive:
                granted = archive.read(
                    "SYSTEM_EXT/etc/default-permissions/default-permissions-dsa-agent.xml"
                ).decode()
                fs_config = archive.read("META/system_ext_filesystem_config.txt").decode().splitlines()
        self.assertIn('<exception package="io.github.thisisthepy.dsa.agent">', granted)
        for permission in ["READ_EXTERNAL_STORAGE", "WRITE_EXTERNAL_STORAGE"]:
            self.assertIn(f'<permission name="android.permission.{permission}"', granted)
        self.assertIn("system_ext/etc/default-permissions 0 0 755 capabilities=0x0", fs_config)
        self.assertIn(
            "system_ext/etc/default-permissions/default-permissions-dsa-agent.xml 0 0 644 capabilities=0x0",
            fs_config,
        )
        manifest = (make_image.REPO / "subsystems/dsa/guest/agent/src/main/AndroidManifest.xml").read_text()
        self.assertIn('android.permission.WRITE_EXTERNAL_STORAGE', manifest)

    def test_fr10_the_agent_may_put_the_guest_into_doze_and_leaves_the_battery_to_the_health_hal(self):
        # The agent calls the deviceidle shell command over binder, handing system_server the
        # descriptors the command writes to. It never calls the battery service: the guest's
        # battery is the health HAL's, and the battery service stops following the HAL once
        # anything runs its `battery set` command. Until Development build 85 the agent ran it
        # on every power frame, so the guest's battery had two writers.
        sources = make_image.REPO / "subsystems/dsa/guest/agent/src/main"
        for source in sources.rglob("*.kt"):
            with self.subTest(source=source.name):
                self.assertNotRegex(source.read_text(), r'\b(?:serviceShell|shell)\(\s*"battery"')
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._target_files_with_system_ext(root)
            with zipfile.ZipFile(source, "a") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type platform_app)\n")
            agent = root / "agent.apk"
            agent.write_bytes(b"PK agent")
            modified = root / "modified.zip"
            make_image.modify(source, modified, agent=agent)
            with zipfile.ZipFile(modified) as archive:
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(allow platform_app deviceidle_service (service_manager (find)))", policy)
                self.assertNotIn("(allow platform_app battery_service (service_manager (find)))", policy)
                self.assertIn("(allow system_server platform_app (fd (use)))", policy)
                self.assertIn("(allow system_server platform_app (fifo_file (write getattr)))", policy)

    def test_fr5_surfaceflinger_may_write_its_layer_timings_into_the_agents_pipe(self):
        # The input trace reads each app layer's timings with SurfaceFlinger's dump, which
        # SurfaceFlinger writes into a pipe the agent hands it.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._target_files_with_system_ext(root)
            with zipfile.ZipFile(source, "a") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type platform_app)\n")
            agent = root / "agent.apk"
            agent.write_bytes(b"PK agent")
            modified = root / "modified.zip"
            make_image.modify(source, modified, agent=agent)
            with zipfile.ZipFile(modified) as archive:
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(allow platform_app surfaceflinger_service (service_manager (find)))", policy)
                self.assertIn("(allow surfaceflinger platform_app (fd (use)))", policy)
                self.assertIn("(allow surfaceflinger platform_app (fifo_file (write getattr)))", policy)

    def test_fr22_the_navigation_mode_is_gestural(self):
        # Three-button mode draws a contrast scrim behind any navigation bar inset an
        # edge-to-edge app has: the white bar that stayed under YouTube's Shorts player on the
        # owner's PC while tasks had one.
        self.assertEqual(make_image.FRAMEWORK_OVERLAY_INTEGERS["config_navBarInteractionMode"], 2)
        self.assertIn("integer/config_navBarInteractionMode", make_image.framework_overlaid())

    def test_fr22_an_overlay_keeps_a_narrower_value_equal_to_its_default(self):
        # The framework's own navigation_bar_height at sw900dp would win over an overlay
        # whose identical sw900dp value aapt2 had dropped as redundant.
        calls = []
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(make_image, "run", lambda *a: calls.append(a)):
            make_image.build_overlay("aapt2", "framework-res.apk", Path(tmp), Path(tmp) / "o.apk")
        link = [c for c in calls if "link" in c]
        self.assertTrue(link and "--no-resource-deduping" in link[0], calls)

    def test_nfr5_a_policy_secilc_refuses_stops_the_image(self):
        # init compiles the same CIL at boot and would fail the same way.
        failed = subprocess.CompletedProcess([], 254, "", "Failed to resolve allow statement")
        with tempfile.TemporaryDirectory() as tmp:
            tools = Path(tmp) / "otatools"
            (tools / "bin").mkdir(parents=True)
            secilc = tools / "bin/secilc"
            secilc.write_text("")
            secilc.chmod(0o755)
            with mock.patch.object(make_image.subprocess, "run", return_value=failed),                     mock.patch.object(make_image.os, "access", return_value=True),                     self.assertRaises(SystemExit) as stopped:
                make_image.recompile_precompiled_sepolicy(
                    tools, {"SYSTEM/etc/selinux/plat_sepolicy.cil": b"(type init)"}, "202404", "202404", work_dir=Path(tmp))
        self.assertIn("would not boot", str(stopped.exception))

    def test_fr22_the_agent_may_find_the_status_bar_service(self):
        # The agent registers as the status bar, so the window manager reports the system
        # bars' live appearance to it, which the host's caption buttons follow.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._target_files_with_system_ext(root)
            with zipfile.ZipFile(source, "a") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type platform_app)\n")
            agent = root / "agent.apk"
            agent.write_bytes(b"PK agent")
            modified = root / "modified.zip"
            make_image.modify(source, modified, agent=agent)
            with zipfile.ZipFile(modified) as archive:
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(allow platform_app statusbar_service (service_manager (find)))", policy)

    def test_fr3_the_agent_is_signed_with_the_platform_key(self):
        # A platform app may use the framework interfaces the agent needs. sign_target_files_apks
        # signs each app with the key apkcerts.txt names, and refuses an app it names none for.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._target_files_with_system_ext(root)
            agent = root / "agent.apk"
            agent.write_bytes(b"PK agent")
            modified = root / "modified.zip"
            make_image.modify(source, modified, agent=agent)

            with zipfile.ZipFile(modified) as archive:
                lines = archive.read("META/apkcerts.txt").decode().splitlines()
            entry = [line for line in lines if line.startswith('name="DsaAgent.apk"')]
            self.assertEqual(
                entry,
                ['name="DsaAgent.apk" certificate="build/make/target/product/security/platform.x509.pem" '
                 'private_key="build/make/target/product/security/platform.pk8" partition="system_ext"'],
            )
            self.assertEqual(len(lines), 2)
            # The platform certificate is one of the standard ones -d replaces with ours, so
            # no -k option sends the agent to another key.
            args = make_image.key_arguments(modified, "/keys")
            overrides = [args[i + 1] for i, arg in enumerate(args) if arg == "-k"]
            self.assertFalse(any(o.startswith("build/make/target/product/security/platform=") for o in overrides))

    def test_fr3_the_privileged_permission_list_names_every_permission_the_agent_requests(self):
        agent = make_image.REPO / "subsystems/dsa/guest/agent"
        manifest = (agent / "src/main/AndroidManifest.xml").read_text()
        listed = (agent / "privapp-permissions-dsa-agent.xml").read_text()
        requested = set(re.findall(r'<uses-permission android:name="([^"]+)"', manifest))
        granted = set(re.findall(r'<permission name="([^"]+)"', listed))
        # Runtime permissions are not privileged: the image grants them by default instead.
        defaults = (agent / "default-permissions-dsa-agent.xml").read_text()
        runtime = set(re.findall(r'<permission name="([^"]+)"', defaults))
        self.assertTrue(requested)
        self.assertEqual(requested - runtime, granted)
        self.assertFalse(runtime & granted)
        self.assertEqual(make_image.AGENT_PERMISSIONS_SOURCE.read_text(), listed)

    def test_fr45_the_agent_is_the_required_package_verifier_on_every_release(self):
        # The package manager finds its required verifiers once at boot: the system apps whose
        # receiver takes PACKAGE_NEEDS_VERIFICATION for the APK MIME type, and sends each one
        # the broadcast with PACKAGE_VERIFICATION_AGENT as the receiver permission (frameworks/
        # base at the commits the Android 16 and 17 images are built from, 45034f06 and
        # 94b4c163, VerifyingSession and PackageManagerService). An install the agent does not
        # answer in time is refused (framework patch 0018, checked below); the agent sets the
        # user restriction ensure_verify_apps while installs are restricted, so that adb's
        # installs are verified too. Each release's case: the names below are the ones that
        # release declares.
        names = {
            16: {"android.intent.action.PACKAGE_NEEDS_VERIFICATION",
                 "android.permission.PACKAGE_VERIFICATION_AGENT",
                 "android.permission.BIND_PACKAGE_VERIFIER", "android.permission.MANAGE_USERS",
                 "apk_tmp_file", "platform_app"},
            17: {"android.intent.action.PACKAGE_NEEDS_VERIFICATION",
                 "android.permission.PACKAGE_VERIFICATION_AGENT",
                 "android.permission.BIND_PACKAGE_VERIFIER", "android.permission.MANAGE_USERS",
                 "apk_tmp_file", "platform_app"},
        }
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        agent = make_image.REPO / "subsystems/dsa/guest/agent"
        manifest = (agent / "src/main/AndroidManifest.xml").read_text()
        listed = (agent / "privapp-permissions-dsa-agent.xml").read_text()
        policy = (Path(make_image.__file__).with_name("sepolicy") / "agent.cil").read_text()
        receiver = manifest[manifest.index('android:name=".platform.InstallVerificationReceiver"'):]
        receiver = receiver[:receiver.index("</receiver>")]
        for major in supported["supported_majors"]:
            with self.subTest(android=major):
                declared = names[major]
                self.assertIn('android:permission="android.permission.BIND_PACKAGE_VERIFIER"', receiver)
                self.assertIn('<action android:name="android.intent.action.PACKAGE_NEEDS_VERIFICATION" />', receiver)
                self.assertIn('<data android:mimeType="application/vnd.android.package-archive" />', receiver)
                for permission in ("android.permission.PACKAGE_VERIFICATION_AGENT",
                                   "android.permission.MANAGE_USERS"):
                    self.assertIn(permission, declared)
                    self.assertIn(f'<uses-permission android:name="{permission}" />', manifest)
                    self.assertIn(f'<permission name="{permission}" />', listed)
                self.assertIn("(allow platform_app apk_tmp_file (file (open read getattr map)))", policy)
                for rule in re.findall(r"^\(allow (\S+) (apk_\w+)", policy, re.M):
                    self.assertLessEqual(set(rule), declared)
        # Nothing in the image turns package verification off.
        image = Path(make_image.__file__).parent
        for path in image.rglob("*"):
            if path.is_file() and path.suffix in (".rc", ".prop", ".py", ".xml") and path.name != "test_make_image.py":
                text = path.read_text(errors="replace")
                for setting in ("package_verifier_enable", "verifier_verify_adb_installs"):
                    self.assertNotIn(setting, text, path)

    def test_fr45_the_image_with_google_play_keeps_within_the_required_verifier_limit(self):
        # The package manager finds its required verifiers once at boot (every system app with
        # a receiver for PACKAGE_NEEDS_VERIFICATION and the APK type) and stops system_server,
        # at every boot, when there are more than REQUIRED_VERIFIERS_MAX_COUNT
        # (PackageManagerService.getRequiredButNotReallyRequiredVerifiersLPr). With Google Play
        # the Play Store adds its own verifier beside the agent. Each required verifier gets the
        # broadcast with its own timeout; a refusal from any one ends the install at once, and
        # the install goes on only once every one has allowed it (PackageVerificationState), so
        # the agent's refusal ends it whatever Play answers, and Play can neither answer for the
        # agent nor extend the agent's timeout (verifyPendingInstall, extendTimeout take the
        # caller's uid). Each release's case: the limit read at the frameworks/base commits the
        # images are built from (16: 45034f06, 17: 94b4c163).
        limits = {16: 2, 17: 2}
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        agent = (make_image.REPO / "subsystems/dsa/guest/agent/src/main/AndroidManifest.xml").read_text()
        receivers = agent.count('<action android:name="android.intent.action.PACKAGE_NEEDS_VERIFICATION" />')
        # The host refuses to make a Google image that would pass the limit beside the agent.
        package = (make_image.REPO / "subsystems/dsa/host/core/src/gapps/package.rs").read_text()
        host_limit = int(re.search(r"pub const REQUIRED_VERIFIERS_MAX: usize = (\d+);", package).group(1))
        host_guest = int(re.search(r"pub const GUEST_REQUIRED_VERIFIERS: usize = (\d+);", package).group(1))
        self.assertEqual(receivers, 1)
        self.assertEqual(host_guest, receivers)
        play_store_verifiers = 1
        for major in supported["supported_majors"]:
            with self.subTest(android=major):
                self.assertEqual(host_limit, limits[major])
                self.assertLessEqual(receivers + play_store_verifiers, limits[major])
        # The agent's receiver takes the APK type, which the boot's search and every install's
        # broadcast both carry; without it the agent would not be a verifier at all.
        receiver = agent[agent.index('android:name=".platform.InstallVerificationReceiver"'):]
        receiver = receiver[:receiver.index("</receiver>")]
        self.assertIn('<data android:mimeType="application/vnd.android.package-archive" />', receiver)

    def test_fr45_the_agents_timeout_is_a_refusal_and_another_verifiers_keeps_the_platform_default(self):
        # Android gives all the required verifiers of an install one code at timeout
        # (VerifyingSession.verificationCodeAtTimeout). Framework patch 0018 chooses it for each
        # one: a refusal for the agent, known by its package name and the platform's
        # certificate, and for any other required verifier, such as Google Play's, Android's own
        # code, without the ensure_verify_apps the agent sets. The image takes the patched
        # package manager in the framework build's services.jar and signs the agent with the
        # platform key, the certificate the patch compares the agent's with. Each release's
        # case: the names the patch uses, read at the frameworks/base commits the images are
        # built from (16: 45034f06, 17: 94b4c163).
        declared = {
            16: {"VerifyingSession.verificationCodeAtTimeout",
                 "VerifyingSession.getDefaultVerificationResponse",
                 "Computer.getPackage(String)", "PackageManagerService.PLATFORM_PACKAGE_NAME",
                 "PackageManagerServiceUtils.compareSignatures(SigningDetails, SigningDetails)",
                 "UserManagerService.getUserRestrictionSource", "UserManager.ENSURE_VERIFY_APPS",
                 "UserManager.RESTRICTION_SOURCE_DEVICE_OWNER",
                 "UserManager.RESTRICTION_SOURCE_PROFILE_OWNER"},
            17: {"VerifyingSession.verificationCodeAtTimeout",
                 "VerifyingSession.getDefaultVerificationResponse",
                 "Computer.getPackage(String)", "PackageManagerService.PLATFORM_PACKAGE_NAME",
                 "PackageManagerServiceUtils.compareSignatures(SigningDetails, SigningDetails)",
                 "UserManagerService.getUserRestrictionSource", "UserManager.ENSURE_VERIFY_APPS",
                 "UserManager.RESTRICTION_SOURCE_DEVICE_OWNER",
                 "UserManager.RESTRICTION_SOURCE_PROFILE_OWNER"},
        }
        uses = {
            "VerifyingSession.verificationCodeAtTimeout": "verificationCodeAtTimeout",
            "VerifyingSession.getDefaultVerificationResponse": "getDefaultVerificationResponse",
            "Computer.getPackage(String)": "snapshot.getPackage(",
            "PackageManagerService.PLATFORM_PACKAGE_NAME": "PackageManagerService.PLATFORM_PACKAGE_NAME",
            "PackageManagerServiceUtils.compareSignatures(SigningDetails, SigningDetails)":
                "PackageManagerServiceUtils.compareSignatures(platform.getSigningDetails(),",
            "UserManagerService.getUserRestrictionSource": "mPm.mUserManager.getUserRestrictionSource(",
            "UserManager.ENSURE_VERIFY_APPS": "UserManager.ENSURE_VERIFY_APPS",
            "UserManager.RESTRICTION_SOURCE_DEVICE_OWNER": "UserManager.RESTRICTION_SOURCE_DEVICE_OWNER",
            "UserManager.RESTRICTION_SOURCE_PROFILE_OWNER": "UserManager.RESTRICTION_SOURCE_PROFILE_OWNER",
        }
        repo = make_image.REPO
        supported = json.loads((repo / "subsystems/dsa/android-versions.json").read_text())
        base = repo / "subsystems/dsa/guest/framework/patches/frameworks/base"
        manifest = (repo / "subsystems/dsa/guest/agent/src/main/AndroidManifest.xml").read_text()
        agent_package = re.search(r'package="([^"]+)"', manifest).group(1)
        # The agent is signed with the platform key, and the image takes services.jar from the
        # framework build, which applies every patch of its release.
        self.assertIn('certificate="build/make/target/product/security/platform.x509.pem"', make_image.AGENT_APKCERTS)
        self.assertEqual(make_image.SERVICES_JAR, "SYSTEM/framework/services.jar")
        self.assertIn('SERVICES_JAR: "system/framework/services.jar"',
                      (repo / "subsystems/dsa/guest/framework/framework_lock.py").read_text())
        for major in supported["supported_majors"]:
            with self.subTest(android=major):
                (timeout,) = (base / f"android{major}").glob("0018-*.patch")
                (signature,) = (base / f"android{major}").glob("0017-*.patch")
                text = timeout.read_text().replace("\r\n", "\n")
                added = "\n".join(line[1:] for line in text.splitlines()
                                  if line.startswith("+") and not line.startswith("+++"))
                # The agent's own code at timeout is a refusal...
                self.assertIn("dsaIsAgent(snapshot, requiredVerifierPackage)\n"
                              "                            ? PackageManager.VERIFICATION_REJECT : verificationCodeAtTimeout,",
                              added)
                # ...known by the name 0017 gives the agent and by the platform's certificate.
                self.assertIn(f'static final String DSA_AGENT_PACKAGE = "{agent_package}";', signature.read_text())
                self.assertIn("ComputerEngine.DSA_AGENT_PACKAGE.equals(packageName)", added)
                self.assertIn("agent.getSigningDetails()) == PackageManager.SIGNATURE_MATCH;", added)
                # Another verifier's is Android's, with only the agent's restriction left out.
                self.assertIn("} else if (dsaDefaultVerificationResponseOfOthers()\n"
                              "                == PackageManager.VERIFICATION_ALLOW) {", added)
                self.assertIn("-        } else if (getDefaultVerificationResponse() == PackageManager.VERIFICATION_ALLOW) {",
                              text)
                for name, written in uses.items():
                    self.assertIn(name, declared[major])
                    self.assertIn(written, text, name)
        # The agent keeps ensure_verify_apps for adb's installs and no longer turns every
        # verifier's timeout into a refusal through verifier_default_response.
        port = (repo / "subsystems/dsa/guest/agent/src/main/kotlin/io/github/thisisthepy/dsa/agent/platform/"
                "AndroidInstallVerifier.kt").read_text()
        self.assertIn("users.setUserRestriction(UserManager.ENSURE_VERIFY_APPS, restricted)", port)
        for source in (repo / "subsystems/dsa/guest").rglob("*.kt"):
            self.assertNotIn("verifier_default_response", source.read_text(errors="replace"), source)

    def test_fr5_the_mouse_wheel_stretches_framework_lists_and_the_host_draws_the_pointer(self):
        # Framework patch 0023 (framework.jar) gives ScrollView, HorizontalScrollView and
        # AbsListView the edge stretch under a mouse's wheel, and 0024 (services.jar) hides the
        # pointer of the guest's mouse, which the control daemon makes on uinput and the host's
        # mouse moves, and turns its scaling off. The image takes both jars from the framework
        # build, which applies every patch of its release. Each release's case: the names the
        # patches use, read at the frameworks/base commits the images are built from
        # (16: 45034f06, 17: 94b4c163).
        widget_names = {"ScrollView.canOverscroll", "HorizontalScrollView.canOverscroll",
                        "AbsListView.contentFits", "AbsListView.motionView"}
        input_names = {"InputManagerService.setPointerIconVisible(boolean, int)",
                       "InputManagerService.setMouseScalingEnabledInternal(boolean, int)",
                       "DisplayViewport.displayId"}
        declared = {16: widget_names | input_names, 17: widget_names | input_names}
        uses = {
            "ScrollView.canOverscroll": ("ScrollView.java", "boolean canOverscroll = (overscrollMode"),
            "HorizontalScrollView.canOverscroll": ("HorizontalScrollView.java",
                                                   "boolean canOverscroll = (overscrollMode"),
            "AbsListView.contentFits": ("AbsListView.java", "&& !contentFits()))) {"),
            "AbsListView.motionView": ("AbsListView.java", "} else if (motionView != null"),
            "InputManagerService.setPointerIconVisible(boolean, int)": (
                "InputManagerService.java", "setPointerIconVisible(false, displayId);"),
            "InputManagerService.setMouseScalingEnabledInternal(boolean, int)": (
                "InputManagerService.java", "setMouseScalingEnabledInternal(false, displayId);"),
            "DisplayViewport.displayId": ("InputManagerService.java", "dsaHostDrawsPointer(viewport.displayId);"),
        }
        repo = make_image.REPO
        supported = json.loads((repo / "subsystems/dsa/android-versions.json").read_text())
        base = repo / "subsystems/dsa/guest/framework/patches/frameworks/base"
        lock = (repo / "subsystems/dsa/guest/framework/framework_lock.py").read_text()
        # The image takes both jars from the framework build.
        self.assertEqual(make_image.SERVICES_JAR, "SYSTEM/framework/services.jar")
        self.assertIn('SERVICES_JAR: "system/framework/services.jar"', lock)
        self.assertIn('FRAMEWORK_JAR: "system/framework/framework.jar"', lock)
        self.assertIn('FRAMEWORK_JAR: ["core/java", "graphics/java", ', lock)
        self.assertIn('SERVICES_JAR: ["services"]', lock)
        for major in supported["supported_majors"]:
            with self.subTest(android=major):
                self.assertIn(major, declared)
                (stretch,) = (base / f"android{major}").glob("0023-*.patch")
                (pointer,) = (base / f"android{major}").glob("0024-*.patch")
                texts = {"stretch": stretch.read_text().replace("\r\n", "\n"),
                         "pointer": pointer.read_text().replace("\r\n", "\n")}
                for name, (file_name, written) in uses.items():
                    self.assertIn(name, declared[major])
                    text = texts["pointer" if file_name == "InputManagerService.java" else "stretch"]
                    self.assertIn(file_name, text)
                    self.assertIn(written, text, name)
                # The mouse's exclusion goes from each widget, and only it.
                removed = [line for line in texts["stretch"].splitlines()
                           if line.startswith("-") and not line.startswith("---")]
                self.assertEqual(len(removed), 5)
                self.assertEqual(sum("!event.isFromSource(InputDevice.SOURCE_MOUSE)" in line for line in removed), 3)
                # No patch of the release keeps an injected mouse's device any more.
                for patch in (base / f"android{major}").glob("*.patch"):
                    self.assertNotIn("dsaWheelPolicyFlags", patch.read_text(), patch.name)
                    self.assertNotIn("dsaCapturedMousePolicyFlags", patch.read_text(), patch.name)
        # The daemon may open uinput, as for the key map's touchscreen and the gamepads.
        policy = (repo / "subsystems/dsa/guest/image/sepolicy/channeld.cil").read_text()
        self.assertIn("(allow dsa_channeld uhid_device (chr_file (ioctl read write open getattr)))", policy)
        self.assertIn("group system readproc uhid", (repo / "subsystems/dsa/guest/image/dsa-channeld.rc").read_text())

    def test_fr3_an_agent_needs_a_system_ext_partition(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("META/apkcerts.txt", "")
            agent = root / "agent.apk"
            agent.write_bytes(b"PK agent")
            modified = root / "modified.zip"
            with self.assertRaises(ValueError):
                make_image.modify(source, modified, agent=agent)
            self.assertFalse(modified.exists())

    def test_fr3_without_an_agent_the_image_has_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._target_files_with_system_ext(root)
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                self.assertFalse(any("DsaAgent" in name for name in archive.namelist()))
                self.assertNotIn("DsaAgent", archive.read("META/apkcerts.txt").decode())

    def test_fr3_the_dsa_hwcomposer_replaces_the_cuttlefish_composer(self):
        # Cuttlefish's composer composes the whole display; DSA's sends the host each task's
        # frames. Both composer APEXes go, so nothing else serves the composer HAL.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            hwcomposer = root / "dsa-hwcomposer"
            hwcomposer.write_bytes(b"\x7fELF hwcomposer")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("VENDOR/apex/com.android.hardware.graphics.composer.ranchu.apex", b"apex")
                archive.writestr("VENDOR/apex/com.android.hardware.graphics.composer.drm_hwcomposer.apex", b"apex")
                archive.writestr("VENDOR/apex/com.android.hardware.gatekeeper.nonsecure.apex", b"apex")
                archive.writestr(
                    "META/apexkeys.txt",
                    'name="com.android.hardware.graphics.composer.ranchu.apex" public_key="a"\n'
                    'name="com.android.hardware.gatekeeper.nonsecure.apex" public_key="b"\n',
                )
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                archive.writestr("META/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")

            modified = root / "modified.zip"
            make_image.modify(source, modified, hwcomposer=hwcomposer)

            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                self.assertNotIn("VENDOR/apex/com.android.hardware.graphics.composer.ranchu.apex", names)
                self.assertNotIn("VENDOR/apex/com.android.hardware.graphics.composer.drm_hwcomposer.apex", names)
                self.assertIn("VENDOR/apex/com.android.hardware.gatekeeper.nonsecure.apex", names)
                apexkeys = archive.read("META/apexkeys.txt").decode()
                self.assertNotIn("graphics.composer", apexkeys)
                self.assertIn("gatekeeper", apexkeys)
                self.assertEqual(archive.read("VENDOR/bin/hw/dsa-hwcomposer"), b"\x7fELF hwcomposer")
                rc = archive.read("VENDOR/etc/init/dsa-hwcomposer.rc").decode()
                self.assertIn("service vendor.dsa-hwcomposer /vendor/bin/hw/dsa-hwcomposer", rc)
                self.assertIn("onrestart restart surfaceflinger", rc)
                manifest = archive.read("VENDOR/etc/vintf/manifest/dsa-hwcomposer.xml").decode()
                self.assertIn("<name>android.hardware.graphics.composer3</name>", manifest)
                self.assertIn("<version>4</version>", manifest)
                self.assertIn("<fqname>IComposer/default</fqname>", manifest)
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                self.assertIn("vendor/bin/hw/dsa-hwcomposer 0 2000 755 capabilities=0x0", fs_config)
                self.assertIn("vendor/etc/init/dsa-hwcomposer.rc 0 0 644 capabilities=0x0", fs_config)
                self.assertIn("vendor/etc/vintf/manifest/dsa-hwcomposer.xml 0 0 644 capabilities=0x0", fs_config)
                for contexts in ["VENDOR/etc/selinux/vendor_file_contexts", "META/vendor_file_contexts"]:
                    self.assertIn(
                        "/vendor/bin/hw/dsa-hwcomposer u:object_r:hal_graphics_composer_default_exec:s0",
                        archive.read(contexts).decode(),
                    )

    def test_pr4_dsa_power_and_health_hals_replace_cuttlefishs(self):
        # The host serves the guest's power hints and its battery; Cuttlefish's example power and
        # thermal HALs and its made-up battery go, so nothing else serves those HALs.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            hal = root / "power"
            hal.mkdir()
            (hal / "dsa-power").write_bytes(b"\x7fELF power")
            (hal / "dsa-fingerprint").write_bytes(b"\x7fELF fingerprint")
            channeld = root / "dsa-channeld"
            channeld.write_bytes(b"\x7fELF channeld")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("VENDOR/apex/com.android.hardware.power.apex", b"apex")
                archive.writestr("VENDOR/apex/com.google.cf.health.apex", b"apex")
                archive.writestr("VENDOR/apex/com.android.hardware.thermal.apex", b"apex")
                archive.writestr("VENDOR/apex/com.android.hardware.gatekeeper.nonsecure.apex", b"apex")
                archive.writestr(
                    "META/apexkeys.txt",
                    'name="com.android.hardware.power.apex" public_key="a"\n'
                    'name="com.google.cf.health.apex" public_key="b"\n'
                    'name="com.android.hardware.thermal.apex" public_key="d"\n'
                    'name="com.android.hardware.gatekeeper.nonsecure.apex" public_key="c"\n',
                )
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")

            modified = root / "modified.zip"
            make_image.modify(source, modified, channeld=channeld, power_hal=hal)

            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                self.assertNotIn("VENDOR/apex/com.android.hardware.power.apex", names)
                self.assertNotIn("VENDOR/apex/com.google.cf.health.apex", names)
                self.assertNotIn("VENDOR/apex/com.android.hardware.thermal.apex", names)
                self.assertIn("VENDOR/apex/com.android.hardware.gatekeeper.nonsecure.apex", names)
                apexkeys = archive.read("META/apexkeys.txt").decode()
                self.assertNotIn("hardware.power", apexkeys)
                self.assertNotIn("cf.health", apexkeys)
                self.assertNotIn("hardware.thermal", apexkeys)
                self.assertIn("gatekeeper", apexkeys)
                self.assertEqual(archive.read("VENDOR/bin/hw/dsa-power"), b"\x7fELF power")
                # One program serves all four (NFR-1).
                self.assertFalse([name for name in names if "dsa-health" in name or "dsa-gnss" in name])
                self.assertIn("service vendor.dsa-power /vendor/bin/hw/dsa-power",
                              archive.read("VENDOR/etc/init/dsa-power.rc").decode())
                fragment = archive.read("VENDOR/etc/vintf/manifest/dsa-power.xml").decode()
                hals = re.findall(r"<name>([^<]+)</name>\s*<version>([0-9]+)</version>\s*<fqname>([^<]+)</fqname>",
                                  fragment)
                self.assertEqual(hals, [("android.hardware.power", "5", "IPower/default"),
                                        ("android.hardware.health", "3", "IHealth/default"),
                                        ("android.hardware.thermal", "3", "IThermal/default"),
                                        ("android.hardware.gnss", "4", "IGnss/default")])
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                self.assertIn("vendor/bin/hw/dsa-power 0 2000 755 capabilities=0x0", fs_config)
                self.assertIn("vendor/etc/init/dsa-power.rc 0 0 644 capabilities=0x0", fs_config)
                self.assertIn("vendor/etc/vintf/manifest/dsa-power.xml 0 0 644 capabilities=0x0", fs_config)
                contexts = archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode()
                self.assertIn("/vendor/bin/hw/dsa-power u:object_r:hal_power_default_exec:s0", contexts)
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(allow hal_power_server dsa_channel_service (service_manager (find)))", policy)
                self.assertIn("(allow dsa_channeld hal_health_server (binder (call transfer)))", policy)
                # The program's one domain serves the other three HALs, and is not the one a GNSS chip is for.
                for attribute in ("hal_health", "hal_health_server", "hal_thermal", "hal_thermal_server",
                                  "hal_gnss", "hal_gnss_server", "bpfdomain"):
                    self.assertIn(f"(typeattributeset {attribute} (hal_power_default))", policy)
                # Both subscribe when servicemanager calls them back with the daemon's registration.
                self.assertIn("(allow servicemanager hal_power_server (binder (call transfer)))", policy)
                self.assertIn("(allow servicemanager hal_health_server (binder (call transfer)))", policy)

                # The fingerprint HAL comes with them: its finger is the host's owner check.
                self.assertEqual(archive.read("VENDOR/bin/hw/dsa-fingerprint"), b"\x7fELF fingerprint")
                self.assertIn("service vendor.dsa-fingerprint /vendor/bin/hw/dsa-fingerprint",
                              archive.read("VENDOR/etc/init/dsa-fingerprint.rc").decode())
                fingerprint = archive.read("VENDOR/etc/vintf/manifest/dsa-fingerprint.xml").decode()
                self.assertIn("<fqname>IFingerprint/default</fqname>", fingerprint)
                self.assertIn("<fqname>ISharedSecret/fingerprint</fqname>", fingerprint)
                self.assertIn('<feature name="android.hardware.fingerprint" />',
                              archive.read("VENDOR/etc/permissions/dsa-fingerprint.xml").decode())
                self.assertIn("/vendor/bin/hw/dsa-fingerprint u:object_r:dsa_fingerprint_exec:s0", contexts)
                self.assertIn("/data/vendor/dsa_fingerprint(/.*)? u:object_r:dsa_fingerprint_data_file:s0", contexts)
                self.assertIn(make_image.FINGERPRINT_SECRET_CONTEXT,
                              archive.read("VENDOR/etc/selinux/vendor_service_contexts").decode())
                self.assertIn("(allow dsa_fingerprint hal_sharedsecret_service (service_manager (add find)))", policy)
                self.assertIn("(allow keystore dsa_fingerprint (binder (call transfer)))", policy)
                # The platform policy declares no hal_sharedsecret attribute on Android 16 or 17.
                self.assertNotIn("hal_sharedsecret_server", policy)
                self.assertNotIn('<unavailable-feature name="android.hardware.fingerprint" />',
                                 archive.read("VENDOR/etc/permissions/dsa-unavailable-features.xml").decode())

    def test_fr36_without_the_fingerprint_hal_the_feature_stays_withdrawn(self):
        self.assertIn(b'<unavailable-feature name="android.hardware.fingerprint" />',
                      make_image.unavailable_features())
        self.assertNotIn(b'<unavailable-feature name="android.hardware.fingerprint" />',
                         make_image.unavailable_features(fingerprint=True))
        # Bluetooth's lines go only with its own HAL.
        self.assertIn(b'<unavailable-feature name="android.hardware.bluetooth" />',
                      make_image.unavailable_features(fingerprint=True))

    def test_pr4_the_power_hals_need_the_channel_daemon(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            with self.assertRaises(ValueError):
                make_image.modify(source, root / "modified.zip", power_hal=root)

    def test_fr26_dsa_gnss_hal_replaces_cuttlefishs(self):
        # The guest's location is the host's: Cuttlefish's GNSS HAL goes, as an APEX or as
        # plain files, so nothing else claims IGnss/default.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            hal = root / "power"
            hal.mkdir()
            (hal / "dsa-power").write_bytes(b"\x7fELF power")
            (hal / "dsa-fingerprint").write_bytes(b"\x7fELF fingerprint")
            channeld = root / "dsa-channeld"
            channeld.write_bytes(b"\x7fELF channeld")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("VENDOR/apex/com.google.cf.gnss.apex", b"apex")
                archive.writestr("VENDOR/bin/hw/android.hardware.gnss-service.example", b"\x7fELF example")
                archive.writestr("VENDOR/etc/init/android.hardware.gnss-service.example.rc", "service gnss\n")
                archive.writestr("VENDOR/etc/vintf/manifest/android.hardware.gnss-service.example.xml", "<manifest/>")
                archive.writestr("VENDOR/bin/hw/android.hardware.sensors-service.example", b"\x7fELF sensors")
                archive.writestr(
                    "META/apexkeys.txt",
                    'name="com.google.cf.gnss.apex" public_key="a"\n'
                    'name="com.android.hardware.gatekeeper.nonsecure.apex" public_key="c"\n',
                )
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")

            modified = root / "modified.zip"
            make_image.modify(source, modified, channeld=channeld, power_hal=hal)

            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                self.assertNotIn("VENDOR/apex/com.google.cf.gnss.apex", names)
                self.assertNotIn("VENDOR/bin/hw/android.hardware.gnss-service.example", names)
                self.assertNotIn("VENDOR/etc/init/android.hardware.gnss-service.example.rc", names)
                self.assertNotIn("VENDOR/etc/vintf/manifest/android.hardware.gnss-service.example.xml", names)
                self.assertIn("VENDOR/bin/hw/android.hardware.sensors-service.example", names)
                apexkeys = archive.read("META/apexkeys.txt").decode()
                self.assertNotIn("cf.gnss", apexkeys)
                self.assertIn("gatekeeper", apexkeys)
                manifest = archive.read("VENDOR/etc/vintf/manifest/dsa-power.xml").decode()
                self.assertRegex(manifest, r"<name>android.hardware.gnss</name>\s*<version>4</version>\s*"
                                           r"<fqname>IGnss/default</fqname>")
                # It serves the framework, reaches dsa-channeld and hears of its registration in the
                # one domain of dsa-power. (test_pr4_dsa_power_and_health_hals_replace_cuttlefishs)
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(typeattributeset hal_gnss_server (hal_power_default))", policy)

    def test_fr26_dsa_bluetooth_hal_is_installed_lazily_with_the_bluetooth_features(self):
        # Apps see the host's Bluetooth through DSA's HAL: it is installed in the place of
        # Cuttlefish's (com.google.cf.bt) on every supported Android and both architectures,
        # labelled for the platform's Bluetooth HAL domain, started only when the stack asks for
        # it, and the image declares the Bluetooth features again.
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        for major in supported["supported_majors"]:
            for arch in ["x86_64", "arm64"]:
                with self.subTest(android=major, arch=arch), tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    source = root / "target-files.zip"
                    bluetooth = root / "dsa-bluetooth"
                    hal = bluetooth_hal(arch)
                    bluetooth.write_bytes(hal)
                    channeld = root / "dsa-channeld"
                    channeld.write_bytes(b"\x7fELF channeld")
                    with zipfile.ZipFile(source, "w") as archive:
                        archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                        # The platform's BoringSSL, which the HAL links for LE pairing.
                        archive.writestr("VENDOR/lib64/libcrypto.so", b"libcrypto")
                        archive.writestr("VENDOR/apex/com.google.cf.bt.apex", b"apex")
                        archive.writestr("META/apexkeys.txt", 'name="com.google.cf.bt.apex" public_key="a"\n')
                        archive.writestr("META/vendor_filesystem_config.txt",
                                         "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                        archive.writestr("VENDOR/etc/selinux/vendor_file_contexts",
                                         "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                    modified = root / "modified.zip"
                    make_image.modify(source, modified, channeld=channeld, bluetooth_hal=bluetooth, arch=arch)
                    with zipfile.ZipFile(modified) as archive:
                        names = archive.namelist()
                        self.assertNotIn("VENDOR/apex/com.google.cf.bt.apex", names)
                        self.assertNotIn("cf.bt", archive.read("META/apexkeys.txt").decode())
                        self.assertEqual(archive.read("VENDOR/bin/hw/dsa-bluetooth"), hal)
                        rc = archive.read("VENDOR/etc/init/dsa-bluetooth.rc").decode()
                        # The keys it paired the stack with outlive the HAL's process, in a folder
                        # init makes for the bluetooth user and labels for the Bluetooth HAL alone.
                        self.assertIn("on post-fs-data\n    mkdir /data/vendor/dsa_bluetooth 0700 bluetooth bluetooth\n",
                                      rc)
                        self.assertIn("service vendor.dsa-bluetooth /vendor/bin/hw/dsa-bluetooth", rc)
                        self.assertIn("interface aidl android.hardware.bluetooth.IBluetoothHci/default", rc)
                        self.assertIn("    disabled\n", rc)
                        self.assertIn("    oneshot\n", rc)
                        manifest = archive.read("VENDOR/etc/vintf/manifest/dsa-bluetooth.xml").decode()
                        self.assertIn("<name>android.hardware.bluetooth</name>", manifest)
                        self.assertIn("<version>1</version>", manifest)
                        self.assertIn("<fqname>IBluetoothHci/default</fqname>", manifest)
                        fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                        self.assertIn("vendor/bin/hw/dsa-bluetooth 0 2000 755 capabilities=0x0", fs_config)
                        self.assertIn("vendor/etc/init/dsa-bluetooth.rc 0 0 644 capabilities=0x0", fs_config)
                        self.assertIn("vendor/etc/vintf/manifest/dsa-bluetooth.xml 0 0 644 capabilities=0x0",
                                      fs_config)
                        contexts = archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode()
                        self.assertIn("/vendor/bin/hw/dsa-bluetooth u:object_r:hal_bluetooth_default_exec:s0",
                                      contexts)
                        policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                        self.assertIn("(allow hal_bluetooth_server dsa_channel_service (service_manager (find)))",
                                      policy)
                        self.assertIn("(allow dsa_channeld hal_bluetooth_server (binder (call transfer)))", policy)
                        # It subscribes when servicemanager calls it back with the daemon's registration.
                        self.assertIn("(allow servicemanager hal_bluetooth_server (binder (call transfer)))",
                                      policy)
                        # A daemon that starts while the HAL runs looks it up, to wait for its word.
                        self.assertIn("(allow dsa_channeld hal_bluetooth_service (service_manager (find)))",
                                      policy)
                        self.assertIn("/data/vendor/dsa_bluetooth(/.*)? u:object_r:dsa_bluetooth_data_file:s0",
                                      contexts.splitlines())
                        self.assertIn("(typeattributeset data_file_type (dsa_bluetooth_data_file))", policy)
                        self.assertIn("(allow vendor_init dsa_bluetooth_data_file (dir (create", policy)
                        self.assertIn("(allow hal_bluetooth_server dsa_bluetooth_data_file (file (create read write "
                                      "open getattr setattr unlink rename)))", policy)
                        # No other domain is given the folder.
                        self.assertEqual(
                            {line.split()[1] for line in policy.splitlines()
                             if line.startswith("(allow ") and "dsa_bluetooth_data_file (" in line},
                            {"init", "vendor_init", "hal_bluetooth_server"})
                        features = archive.read("VENDOR/etc/permissions/dsa-unavailable-features.xml").decode()
                        for feature in make_image.BLUETOOTH_FEATURES:
                            self.assertNotIn(f'<unavailable-feature name="{feature}" />', features)
                        # The other withdrawn features stay withdrawn.
                        self.assertIn('<unavailable-feature name="android.hardware.nfc" />', features)

    def test_fr26_a_bluetooth_hal_needing_a_library_the_vendor_lacks_is_refused(self):
        # The HAL links the platform's BoringSSL for LE pairing. Every supported release's vendor
        # partition carries libcrypto.so; one that did not would leave Android a HAL the linker
        # stops, so the image is not made.
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        for major in supported["supported_majors"]:
            for arch in ["x86_64", "arm64"]:
                with self.subTest(android=major, arch=arch), tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    source = root / "target-files.zip"
                    with zipfile.ZipFile(source, "w") as archive:
                        archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                    bluetooth = root / "dsa-bluetooth"
                    bluetooth.write_bytes(bluetooth_hal(arch))
                    channeld = root / "dsa-channeld"
                    channeld.write_bytes(b"\x7fELF channeld")
                    with self.assertRaisesRegex(ValueError, "needs libcrypto.so"):
                        make_image.modify(source, root / "modified.zip", channeld=channeld,
                                          bluetooth_hal=bluetooth, arch=arch)
        self.assertEqual(make_image.bluetooth_library_problems(bluetooth_hal("x86_64"), ["VENDOR/lib64/libcrypto.so"]),
                         [])
        self.assertEqual(make_image.bluetooth_library_problems(b"not an ELF file", []),
                         ["the Bluetooth HAL is not an ELF file whose libraries can be read"])

    def test_fr26_the_bluetooth_hal_needs_the_channel_daemon(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            with self.assertRaises(ValueError):
                make_image.modify(source, root / "modified.zip", bluetooth_hal=root / "dsa-bluetooth")

    def test_fr26_the_bluetooth_hal_is_declared_once(self):
        # servicemanager refuses a VINTF-stable service no manifest declares; the HAL's fragment
        # declares what it registers.
        self.assertEqual(make_image.DSA_SERVED_INSTANCES["VENDOR/bin/hw/dsa-bluetooth"],
                         ("aidl", "android.hardware.bluetooth", "IBluetoothHci", "default"))
        self.assertIn("com.google.cf.bt", make_image.REMOVED_APEXES)

    def test_pr4_the_codec_hal_is_installed_with_its_decoders_and_policy(self):
        # The host decodes the guest's video on its GPU: the image carries the codec HAL, the
        # list of its decoders, its service's label, and keeps codec buffers out of pools.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            codec2 = root / "dsa-codec2"
            codec2.write_bytes(b"\x7fELF codec2")
            channeld = root / "dsa-channeld"
            channeld.write_bytes(b"\x7fELF channeld")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("VENDOR/build.prop", "ro.debuggable=1\n")
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_service_contexts", "")

            modified = root / "modified.zip"
            make_image.modify(source, modified, channeld=channeld, codec2=codec2)

            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(archive.read("VENDOR/bin/hw/dsa-codec2"), b"\x7fELF codec2")
                self.assertIn("service vendor.dsa-codec2 /vendor/bin/hw/dsa-codec2",
                              archive.read("VENDOR/etc/init/dsa-codec2.rc").decode())
                manifest = archive.read("VENDOR/etc/vintf/manifest/dsa-codec2.xml").decode()
                self.assertIn("<name>android.hardware.media.c2</name>", manifest)
                self.assertIn("<fqname>IComponentStore/default</fqname>", manifest)
                codecs = archive.read("VENDOR/etc/media_codecs_c2.xml").decode()
                for name in ["c2.dsa.avc.decoder", "c2.dsa.hevc.decoder", "c2.dsa.vp9.decoder", "c2.dsa.av1.decoder"]:
                    self.assertIn(f'name="{name}"', codecs)
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                self.assertIn("vendor/bin/hw/dsa-codec2 0 2000 755 capabilities=0x0", fs_config)
                self.assertIn("vendor/etc/media_codecs_c2.xml 0 0 644 capabilities=0x0", fs_config)
                self.assertIn("/vendor/bin/hw/dsa-codec2 u:object_r:mediacodec_exec:s0",
                              archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode())
                self.assertIn("android.hardware.media.c2.IComponentStore/default u:object_r:hal_codec2_service:s0",
                              archive.read("VENDOR/etc/selinux/vendor_service_contexts").decode())
                self.assertIn("(allow mediacodec dsa_host_video_device (chr_file",
                              archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode())
                self.assertIn("debug.stagefright.c2-poolmask=262144", archive.read("VENDOR/build.prop").decode())

    def test_fr26_the_sensors_hal_replaces_cuttlefishs_with_its_policy(self):
        # The guest reads the host's sensors: the image carries DSA's sensors HAL, labelled
        # in the sensors domain with leave to reach the host, and no other.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            sensors = root / "dsa-sensors"
            sensors.write_bytes(b"\x7fELF sensors")
            other = ('<manifest version="1.0" type="device"><hal format="aidl">'
                     "<name>android.hardware.sensors</name><fqname>ISensors/default</fqname>"
                     "</hal></manifest>")
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                archive.writestr("VENDOR/apex/com.android.hardware.sensors.apex", b"apex")
                archive.writestr("VENDOR/apex/com.google.cf.sensors.apex", b"apex")
                archive.writestr("VENDOR/etc/vintf/manifest/sensors-default.xml", other)
                archive.writestr("VENDOR/etc/vintf/manifest/other.xml", "<manifest/>")
                archive.writestr("META/apexkeys.txt",
                                 'name="com.google.cf.sensors.apex" public_key="k"\n'
                                 'name="com.android.adbd.apex" public_key="k"\n')

            modified = root / "modified.zip"
            make_image.modify(source, modified, sensors=sensors)

            with zipfile.ZipFile(modified) as archive:
                names = set(archive.namelist())
                self.assertEqual(archive.read("VENDOR/bin/hw/dsa-sensors"), b"\x7fELF sensors")
                self.assertIn("service vendor.dsa-sensors /vendor/bin/hw/dsa-sensors",
                              archive.read("VENDOR/etc/init/dsa-sensors.rc").decode())
                manifest = archive.read("VENDOR/etc/vintf/manifest/dsa-sensors.xml").decode()
                self.assertIn("<name>android.hardware.sensors</name>", manifest)
                self.assertIn("<version>2</version>", manifest)
                self.assertIn("<fqname>ISensors/default</fqname>", manifest)
                # Cuttlefish's sensors HAL goes, in an APEX or declared beside it.
                self.assertNotIn("VENDOR/apex/com.android.hardware.sensors.apex", names)
                self.assertNotIn("VENDOR/apex/com.google.cf.sensors.apex", names)
                self.assertNotIn("VENDOR/etc/vintf/manifest/sensors-default.xml", names)
                self.assertIn("VENDOR/etc/vintf/manifest/other.xml", names)
                apexkeys = archive.read("META/apexkeys.txt").decode()
                self.assertNotIn("com.google.cf.sensors", apexkeys)
                self.assertIn("com.android.adbd", apexkeys)
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                self.assertIn("vendor/bin/hw/dsa-sensors 0 2000 755 capabilities=0x0", fs_config)
                self.assertIn("vendor/etc/init/dsa-sensors.rc 0 0 644 capabilities=0x0", fs_config)
                self.assertIn("/vendor/bin/hw/dsa-sensors u:object_r:hal_sensors_default_exec:s0",
                              archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode())
                self.assertIn("(allow hal_sensors_server dsa_host_sensors_device (chr_file",
                              archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode())

    def test_fr26_the_sensors_hal_removes_a_plain_file_multihal(self):
        # Android 17's Cuttlefish installs its sensors multi-HAL as plain vendor files. Left
        # beside DSA's HAL, init starts it and it aborts every five seconds because its
        # sub-HAL finds no Cuttlefish sensors control socket.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            sensors = root / "dsa-sensors"
            sensors.write_bytes(b"\x7fELF sensors")
            multihal = [
                "VENDOR/bin/hw/android.hardware.sensors-service.multihal",
                "VENDOR/etc/init/android.hardware.sensors-service-multihal.rc",
                "VENDOR/etc/sensors/hals.conf",
                "VENDOR/lib64/hw/android.hardware.sensors@2.1-impl.cuttlefish.so",
            ]
            kept = [
                "VENDOR/lib64/android.hardware.sensors-V3-ndk.so",
                "VENDOR/lib64/android.hardware.sensors@2.1.so",
                "VENDOR/bin/hw/android.hardware.gnss-service.example",
            ]
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                for name in multihal + kept:
                    archive.writestr(name, b"x")

            modified = root / "modified.zip"
            make_image.modify(source, modified, sensors=sensors)

            with zipfile.ZipFile(modified) as archive:
                names = set(archive.namelist())
                for name in multihal:
                    self.assertNotIn(name, names)
                for name in kept:
                    self.assertIn(name, names)
                self.assertIn("VENDOR/bin/hw/dsa-sensors", names)
                self.assertIn("VENDOR/etc/init/dsa-sensors.rc", names)

    def test_fr26_check_image_rejects_a_second_sensors_service(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (keys_dir / "test.x509.pem").write_text("-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n")
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": "console=ttyS0"}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr("VENDOR/bin/hw/dsa-sensors", b"x")
                archive.writestr("VENDOR/etc/init/dsa-sensors.rc", "service vendor.dsa-sensors\n")
                archive.writestr("VENDOR/bin/hw/android.hardware.sensors-service.multihal", b"x")
                archive.writestr("VENDOR/etc/sensors/hals.conf", "x\n")
            proc = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("VENDOR/bin/hw/android.hardware.sensors-service.multihal is a second sensors HAL", proc.stdout)
        self.assertIn("VENDOR/etc/sensors/hals.conf lists sub-HALs", proc.stdout)
        self.assertNotIn("VENDOR/bin/hw/dsa-sensors is a second", proc.stdout)

    def test_fr26_without_the_sensors_hal_cuttlefishs_stays(self):
        self.assertNotIn("com.google.cf.sensors", make_image.removed_apexes())
        self.assertFalse(make_image.removed("VENDOR/apex/com.google.cf.sensors.apex"))
        self.assertTrue(make_image.removed("VENDOR/apex/com.google.cf.sensors.apex", sensors=True))

    def test_pr4_without_the_codec_hal_codec_buffers_stay_pooled(self):
        self.assertNotIn("debug.stagefright.c2-poolmask", make_image.edit_props("ro.debuggable=1\n"))

    def _audio_source(self, root):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n(typeattribute hal_audio_server)\n")
            archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
            archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
            archive.writestr("META/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
            archive.writestr(
                "VENDOR/etc/audio_policy_configuration.xml",
                '<audioPolicyConfiguration version="7.0" xmlns:xi="http://www.w3.org/2001/XInclude">\n'
                "    <modules>\n"
                "        <!-- Primary Audio HAL -->\n"
                '        <xi:include href="primary_audio_policy_configuration.xml"/>\n'
                '        <xi:include href="r_submix_audio_policy_configuration.xml"/>\n'
                "    </modules>\n"
                "</audioPolicyConfiguration>\n",
            )
        return source

    def test_pr4_the_dsa_audio_module_serves_the_primary_output(self):
        # The image's audio service makes a module for each one its policy file lists, and
        # makes the primary one (IModule/default) play nowhere. With dsa-audio, the
        # primary module leaves that file, so the service keeps the remote submix and
        # Bluetooth modules and dsa-audio alone registers IModule/default.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._audio_source(root)
            audio = root / "dsa-audio"
            audio.write_bytes(b"\x7fELF audio")
            modified = root / "modified.zip"
            make_image.modify(source, modified, audio=audio)

            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(archive.read("VENDOR/bin/hw/dsa-audio"), b"\x7fELF audio")
                rc = archive.read("VENDOR/etc/init/dsa-audio.rc").decode()
                self.assertIn("service vendor.dsa-audio /vendor/bin/hw/dsa-audio", rc)
                self.assertIn("user audioserver", rc)
                self.assertIn("onrestart restart audioserver", rc)
                policy = archive.read("VENDOR/etc/audio_policy_configuration.xml").decode()
                self.assertNotIn("primary_audio_policy_configuration.xml", policy)
                self.assertIn("r_submix_audio_policy_configuration.xml", policy)
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                self.assertIn("vendor/bin/hw/dsa-audio 0 2000 755 capabilities=0x0", fs_config)
                self.assertIn("vendor/etc/init/dsa-audio.rc 0 0 644 capabilities=0x0", fs_config)
                for contexts in ["VENDOR/etc/selinux/vendor_file_contexts", "META/vendor_file_contexts"]:
                    self.assertIn(
                        "/vendor/bin/hw/dsa-audio u:object_r:hal_audio_default_exec:s0",
                        archive.read(contexts).decode(),
                    )
                plat = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(allow hal_audio_server dsa_host_audio_device (chr_file", plat)

    def test_pr4_without_dsa_audio_the_image_keeps_its_primary_module(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._audio_source(root)
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                self.assertNotIn("VENDOR/bin/hw/dsa-audio", archive.namelist())
                policy = archive.read("VENDOR/etc/audio_policy_configuration.xml").decode()
                self.assertIn("primary_audio_policy_configuration.xml", policy)
                plat = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertNotIn("(allow hal_audio_server dsa_host_audio_device (chr_file", plat)

    def test_fr26_the_camera_hal_replaces_the_emulated_cameras(self):
        # The host's cameras are Android's: the image carries the camera provider HAL, its
        # label, its service's label, its policy and the camera features, and drops
        # Cuttlefish's emulated cameras.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            camera = root / "dsa-camera"
            camera.write_bytes(b"\x7fELF camera")
            emulated = "VENDOR/apex/com.google.emulated.camera.provider.hal.apex"
            variant = "VENDOR/apex/com.google.emulated.camera.provider.hal.fastscenecycle.apex"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr(variant, b"apex")
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_service_contexts", "")
                archive.writestr("META/apexkeys.txt",
                                 'name="com.google.emulated.camera.provider.hal.apex" public_key="k"\n')
                archive.writestr(emulated, b"apex")

            modified = root / "modified.zip"
            make_image.modify(source, modified, camera=camera)

            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                self.assertNotIn(emulated, names)
                # The other variant declares the same provider instance; left in, apexd
                # activates it and the vendor VINTF manifest fails.
                self.assertNotIn(variant, names)
                self.assertNotIn(b"emulated.camera", archive.read("META/apexkeys.txt"))
                self.assertEqual(archive.read("VENDOR/bin/hw/dsa-camera"), b"\x7fELF camera")
                self.assertIn("service vendor.dsa-camera /vendor/bin/hw/dsa-camera",
                              archive.read("VENDOR/etc/init/dsa-camera.rc").decode())
                manifest = archive.read("VENDOR/etc/vintf/manifest/dsa-camera.xml").decode()
                self.assertIn("<name>android.hardware.camera.provider</name>", manifest)
                self.assertIn("<fqname>ICameraProvider/internal/0</fqname>", manifest)
                features = archive.read("VENDOR/etc/permissions/dsa-camera-features.xml").decode()
                for feature in ["android.hardware.camera.any", "android.hardware.camera.front",
                                "android.hardware.camera.external"]:
                    self.assertIn(f'name="{feature}"', features)
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                self.assertIn("vendor/bin/hw/dsa-camera 0 2000 755 capabilities=0x0", fs_config)
                self.assertIn("vendor/etc/permissions/dsa-camera-features.xml 0 0 644 capabilities=0x0", fs_config)
                self.assertIn("/vendor/bin/hw/dsa-camera u:object_r:hal_camera_default_exec:s0",
                              archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode())
                self.assertIn(
                    "android.hardware.camera.provider.ICameraProvider/internal/0 u:object_r:hal_camera_service:s0",
                    archive.read("VENDOR/etc/selinux/vendor_service_contexts").decode())
                self.assertIn("(allow hal_camera_server dsa_host_camera_device (chr_file",
                              archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode())

    def test_fr26_without_the_camera_hal_the_emulated_cameras_stay(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            emulated = "VENDOR/apex/com.google.emulated.camera.provider.hal.apex"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr(emulated, b"apex")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                self.assertIn(emulated, archive.namelist())
                self.assertNotIn("VENDOR/bin/hw/dsa-camera", archive.namelist())

    def test_fr26_the_kernel_command_line_selects_no_emulated_camera_with_the_camera_hal(self):
        selection = "androidboot.vendor.apex.com.google.emulated.camera.provider.hal="
        self.assertIn(selection, make_image.kernel_cmdline("blkdevparts=sda:1@0(misc)"))
        self.assertNotIn(selection, make_image.kernel_cmdline("blkdevparts=sda:1@0(misc)", camera=True))
        self.assertNotIn(selection, make_image.kernel_cmdline("blkdevparts=sda:1@0(misc)", hwcomposer=True,
                                                              camera=True))

    @staticmethod
    def vendor_apex(module, payload=b""):
        """A vendor APEX of `module` whose payload holds `payload`, as apexd and libvintf see it."""
        name = module.encode()
        manifest = b"\x0a" + bytes([len(name)]) + name + b"\x10\x01"
        data = io.BytesIO()
        with zipfile.ZipFile(data, "w") as apex:
            apex.writestr("apex_manifest.pb", manifest)
            apex.writestr("apex_payload.img", b"\0" * 64 + payload + b"\0" * 64)
        return data.getvalue()

    CAMERA_FRAGMENT = (b'<manifest version="1.0" type="device"><hal format="aidl">'
                       b'<name>android.hardware.camera.provider</name><version>3</version>'
                       b'<fqname>ICameraProvider/internal/0</fqname></hal></manifest>')

    def test_fr26_every_variant_of_a_replaced_apex_module_goes(self):
        # Cuttlefish ships variants of one module under other file names. Removing the one a
        # DSA HAL replaces made apexd activate the next, whose HAL declaration collided with
        # DSA's and failed the vendor VINTF manifest, so no vendor HAL could register.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            camera = root / "dsa-camera"
            camera.write_bytes(b"\x7fELF camera")
            module = "com.google.emulated.camera.provider.hal"
            listed = f"VENDOR/apex/{module}.apex"
            # A variant no list names, as a later Cuttlefish build may add.
            variant = f"VENDOR/apex/{module}.legacy.apex"
            unrelated = "VENDOR/apex/com.android.hardware.boot.apex"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                archive.writestr("VENDOR/etc/selinux/vendor_service_contexts", "")
                archive.writestr("META/apexkeys.txt",
                                 f'name="{module}.apex" public_key="k"\n'
                                 f'name="{module}.legacy.apex" public_key="k"\n'
                                 'name="com.android.hardware.boot.apex" public_key="k"\n')
                archive.writestr(listed, self.vendor_apex(module, self.CAMERA_FRAGMENT))
                archive.writestr(variant, self.vendor_apex(module, self.CAMERA_FRAGMENT))
                archive.writestr(unrelated, self.vendor_apex("com.android.hardware.boot"))
            modified = root / "modified.zip"
            make_image.modify(source, modified, camera=camera)
            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                self.assertNotIn(listed, names)
                self.assertNotIn(variant, names)
                self.assertIn(unrelated, names)
                keys = archive.read("META/apexkeys.txt").decode()
                self.assertNotIn("emulated.camera", keys)
                self.assertIn("com.android.hardware.boot.apex", keys)

    def test_fr26_a_hal_instance_declared_twice_is_a_problem(self):
        # The first PC boot: DSA's camera fragment and the emulated cameras' fastscenecycle
        # APEX both declared ICameraProvider/internal/0.
        files = {
            "VENDOR/bin/hw/dsa-camera": b"\x7fELF",
            "VENDOR/etc/vintf/manifest/dsa-camera.xml": (make_image.CAMERA_DIR / "dsa-camera.xml").read_bytes(),
            "VENDOR/apex/com.google.emulated.camera.provider.hal.fastscenecycle.apex":
                self.vendor_apex("com.google.emulated.camera.provider.hal", self.CAMERA_FRAGMENT),
        }
        problems = make_image.vendor_vintf_problems(list(files), files.__getitem__, "console=ttyS0")
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("ICameraProvider/internal/0", problems[0])
        self.assertIn("fastscenecycle", problems[0])

    def test_fr26_only_the_selected_variant_of_an_apex_module_declares_its_hals(self):
        keymint = (b'<manifest version="1.0" type="device"><hal format="aidl">'
                   b'<name>android.hardware.security.keymint</name>'
                   b'<fqname>IKeyMintDevice/default</fqname></hal></manifest>')
        files = {
            "VENDOR/apex/com.android.hardware.keymint.rust_nonsecure.apex":
                self.vendor_apex("com.android.hardware.keymint", keymint),
            "VENDOR/apex/com.android.hardware.keymint.rust_cf_remote.apex":
                self.vendor_apex("com.android.hardware.keymint", keymint),
        }
        selected = "androidboot.vendor.apex.com.android.hardware.keymint=com.android.hardware.keymint.rust_nonsecure"
        self.assertEqual(make_image.vendor_vintf_problems(list(files), files.__getitem__, selected), [])
        # With nothing selected apexd may activate either, so the two count as declaring it twice.
        self.assertEqual(len(make_image.vendor_vintf_problems(list(files), files.__getitem__, "")), 1)

    def test_fr26_a_dsa_service_without_a_declaration_is_a_problem(self):
        # servicemanager refuses a service no manifest declares, and the HAL exits with status 1.
        # dsa-audio has no fragment of its own: the audio APEX declares the primary module.
        audio = (b'<manifest version="1.0" type="device"><hal format="aidl">'
                 b'<name>android.hardware.audio.core</name><version>3</version>'
                 b'<fqname>IModule/default</fqname><fqname>IModule/r_submix</fqname></hal></manifest>')
        files = {"VENDOR/bin/hw/dsa-audio": b"\x7fELF"}
        problems = make_image.vendor_vintf_problems(list(files), files.__getitem__, "")
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("IModule/default", problems[0])
        files["VENDOR/apex/com.android.hardware.audio.apex"] = self.vendor_apex("com.android.hardware.audio", audio)
        self.assertEqual(make_image.vendor_vintf_problems(list(files), files.__getitem__, ""), [])

    def test_fr26_every_dsa_hal_fragment_declares_the_version_its_service_is_built_from(self):
        # A fragment's version must be the frozen AIDL version build.sh generates the service
        # from, and the instance the service registers.
        guest = Path(__file__).parents[1]
        fragments = {
            "camera/dsa-camera.xml": "camera",
            "codec2/dsa-codec2.xml": "codec2",
            "hwcomposer/dsa-hwcomposer.xml": "hwcomposer",
            "power/dsa-power.xml": "power",
            "sensors/dsa-sensors.xml": "sensors",
        }
        for fragment, component in fragments.items():
            text = (guest / fragment).read_text()
            build = (guest / component / "build.sh").read_text()
            declared = re.findall(r"<name>([^<]+)</name>\s*<version>([0-9]+)</version>", text)
            self.assertTrue(declared, fragment)
            for package, version in declared:
                built = re.findall(r"aidl_api/" + re.escape(package) + r"/([0-9]+)", build)
                self.assertEqual(built, [version], f"{fragment} declares {package} {version}, build.sh uses {built}")
            binary = "VENDOR/bin/hw/" + Path(fragment).stem
            served = make_image.DSA_SERVED_INSTANCES[binary]
            self.assertIn(served, make_image.vintf_instances(text.encode()), fragment)

    def test_fr3_without_the_dsa_hwcomposer_the_cuttlefish_composer_stays(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("VENDOR/apex/com.android.hardware.graphics.composer.ranchu.apex", b"apex")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                self.assertIn("VENDOR/apex/com.android.hardware.graphics.composer.ranchu.apex", archive.namelist())
                self.assertNotIn("VENDOR/bin/hw/dsa-hwcomposer", archive.namelist())

    def test_fr3_the_kernel_command_line_sets_up_the_dsa_hwcomposer(self):
        cmdline = make_image.kernel_cmdline(f"blkdevparts={make_image.SYSTEM_DISK_GUID}:1@0(misc)", hwcomposer=True)
        # Cuttlefish's composer, and the settings it alone reads, are gone.
        self.assertNotIn("hwcomposer.mode=noop", cmdline)
        self.assertNotIn("display_finder_mode", cmdline)
        self.assertNotIn("androidboot.vendor.apex.com.android.hardware.graphics.composer=", cmdline)
        # The one freeform display every task window lives on.
        self.assertIn("androidboot.dsa.display_width=1920", cmdline)
        self.assertIn("androidboot.dsa.display_height=1080", cmdline)
        self.assertIn("androidboot.dsa.display_dpi=130", cmdline)
        self.assertIn(
            "androidboot.vendor.apex.com.android.hardware.gatekeeper=com.android.hardware.gatekeeper.nonsecure",
            cmdline,
        )

    def test_fr1_signing_finds_the_certificates_it_replaces(self):
        # sign_target_files_apks swaps AOSP's certificates for ours in mac_permissions.xml,
        # reading them at the paths META/apkcerts.txt names, relative to where it runs, and
        # silently skips any it cannot open. Then the platform apps get seinfo "default",
        # match nothing in seapp_contexts, and zygote aborts starting them.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            security = root / "otatools/build/target/product/security"
            security.mkdir(parents=True)
            (security / "platform.x509.pem").write_text("platform")
            (security / "platform.pk8").write_bytes(b"key")

            cwd = make_image.aosp_test_certificates(root / "otatools", root / "aosp")

            for prefix in ["build/make/target/product/security", "build/target/product/security"]:
                self.assertEqual((cwd / prefix / "platform.x509.pem").read_text(), "platform")

    def test_fr1_signing_finds_certificates_otatools_does_not_ship(self):
        # Bluetooth is signed with its own certificate, kept in packages/modules/Bluetooth
        # and not in otatools. mac_permissions.xml holds it for the bluetooth seinfo, so
        # it is written where apkcerts.txt names it.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            security = root / "otatools/build/target/product/security"
            security.mkdir(parents=True)
            (security / "platform.x509.pem").write_text("platform")
            bluetooth = b"aosp bluetooth certificate"
            target_files = root / "target-files.zip"
            with zipfile.ZipFile(target_files, "w") as archive:
                archive.writestr(
                    "META/apkcerts.txt",
                    'name="Bluetooth.apk" certificate="packages/modules/Bluetooth/android/app/certs/'
                    'com.android.bluetooth.x509.pem" private_key="packages/modules/Bluetooth/android/'
                    'app/certs/com.android.bluetooth.pk8"\n',
                )
                archive.writestr(
                    "SYSTEM/etc/selinux/plat_mac_permissions.xml",
                    f'<policy><signer signature="{bluetooth.hex()}"><seinfo value="bluetooth"/></signer></policy>',
                )

            cwd = make_image.aosp_test_certificates(root / "otatools", root / "aosp", target_files)

            pem = (cwd / "packages/modules/Bluetooth/android/app/certs/com.android.bluetooth.x509.pem").read_text()
            body = "".join(line for line in pem.splitlines() if "-----" not in line)
            self.assertEqual(base64.b64decode(body), bluetooth)
            self.assertIn("-----BEGIN CERTIFICATE-----", pem)

    def test_fr1_signing_fails_when_otatools_has_no_test_certificates(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "otatools").mkdir()
            with self.assertRaises(RuntimeError):
                make_image.aosp_test_certificates(root / "otatools", root / "aosp")

    def test_fr1_check_image_rejects_mac_permissions_with_the_old_platform_certificate(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            ours = base64.b64encode(b"our platform certificate").decode()
            (keys_dir / "platform.x509.pem").write_text(
                f"-----BEGIN CERTIFICATE-----\n{ours}\n-----END CERTIFICATE-----\n"
            )
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            aosp = b"aosp test platform certificate".hex()
            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr(
                    "SYSTEM/etc/selinux/plat_mac_permissions.xml",
                    f'<policy><signer signature="{aosp}"><seinfo value="platform"/></signer></policy>',
                )

            proc = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            )
            self.assertIn("plat_mac_permissions.xml does not name our platform certificate", proc.stdout)

    def test_pr3_check_image_verifies_graphics_stack(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (keys_dir / "test.x509.pem").write_text("-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n")

            manifest = {
                "files": {},
                "kernel_cmdline": "console=ttyS0 init=/init",
            }
            (img_dir / "image.json").write_text(json.dumps(manifest))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))

            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")

            proc = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("the kernel command line says console=ttyS0, which is the host's to give", proc.stdout)
            self.assertIn("system.vhdx is missing", proc.stdout)
            self.assertIn("vulkan.ranchu.so is missing", proc.stdout)
            self.assertIn("libOpenglSystemCommon.so is missing", proc.stdout)
            self.assertIn("androidboot.hardware.gltransport=hvsocket", proc.stdout)
            # Without the daemon nothing in the guest connects to the host's control channel.
            self.assertIn("VENDOR/bin/dsa-channeld is missing", proc.stdout)
            # Without the manifest and the label, the agent and the hwcomposer cannot reach it.
            self.assertIn("dsa-channel.xml is missing", proc.stdout)
            self.assertIn("vendor_service_contexts does not label", proc.stdout)
            # Without the agent the host never learns of a task, so no window opens.
            self.assertIn("SYSTEM_EXT/priv-app/DsaAgent/DsaAgent.apk is missing", proc.stdout)
            # Without it the guest never gets the host's battery and location.
            self.assertIn("VENDOR/bin/hw/dsa-power is missing", proc.stdout)

    def test_fr3_check_image_rejects_an_agent_not_signed_with_the_platform_key(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            for role in ["platform", "releasekey"]:
                body = base64.b64encode(f"our {role} certificate".encode()).decode()
                (keys_dir / f"{role}.x509.pem").write_text(
                    f"-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n"
                )
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr("SYSTEM_EXT/priv-app/DsaAgent/DsaAgent.apk", b"signing block: our releasekey certificate")
                archive.writestr("SYSTEM_EXT/etc/permissions/privapp-permissions-dsa-agent.xml", "<permissions/>")

            proc = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            )
            self.assertIn("DsaAgent.apk is not signed with our platform key", proc.stdout)
            self.assertNotIn("DsaAgent.apk is missing", proc.stdout)
            self.assertNotIn("privapp-permissions-dsa-agent.xml is missing", proc.stdout)
            # Without DSA's composer no task window ever gets a frame.
            self.assertIn("VENDOR/bin/hw/dsa-hwcomposer is missing", proc.stdout)
            # Without DSA's power and health HALs the host never hears the guest's power hints.
            self.assertIn("VENDOR/bin/hw/dsa-power is missing", proc.stdout)
            # Without the codec HAL every video decodes on the guest's processors.
            self.assertIn("VENDOR/bin/hw/dsa-codec2 is missing", proc.stdout)
            # Without the sensors HAL apps see none of the host's sensors.
            self.assertIn("VENDOR/bin/hw/dsa-sensors is missing", proc.stdout)
            # Without the camera HAL apps never see the host's cameras.
            self.assertIn("VENDOR/bin/hw/dsa-camera is missing", proc.stdout)
            self.assertIn("androidboot.dsa.display_width", proc.stdout)

    def test_fr3_check_image_rejects_the_wifi_trace_setup(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr("SYSTEM/etc/init/wifi.rc", self.WIFI_RC)

            proc = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("wifi.rc still sets up a kernel trace instance when boot completes", proc.stdout)

            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr("SYSTEM/etc/init/wifi.rc", make_image.edit_wifi_rc(self.WIFI_RC))
            proc = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            )
            self.assertNotIn("wifi.rc", proc.stdout)


class GuestMemoryTests(unittest.TestCase):
    """The image keeps the guest's memory small, so the host gets back what it does not use."""

    def _modify(self, root, channeld=False, extra=None, policy="(type init)\n"):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", policy)
            archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
            for name, data in (extra or {}).items():
                archive.writestr(name, data)
        daemon = None
        client = None
        if channeld:
            daemon = root / "dsa-channeld"
            daemon.write_bytes(b"daemon")
            client = root / "su"
            client.write_bytes(b"client")
        modified = root / "modified.zip"
        make_image.modify(source, modified, channeld=daemon, su_client=client)
        return zipfile.ZipFile(modified)

    # The rules on the memfd types the published Android 16 and 17 policies already carry.
    PLATFORM_MEMFD_RULES = (
        "(type init)\n"
        "(typeattributeset mlstrustedobject (ashmem_device system_server_tmpfs traced_tmpfs))\n"
        "(allow appdomain audioserver_tmpfs (file (read write getattr map)))\n"
        "(allow appdomain system_server_tmpfs (file (read write getattr map)))\n"
        "(allow hal_audio_server system_server_tmpfs (file (read getattr map)))\n"
        "(allow mediaextractor mediaserver_tmpfs (file (read write getattr map)))\n"
    )

    def test_pr4_the_platform_policy_alone_refuses_apps_the_audio_control_block(self):
        problems = make_image.memfd_sharing_problems(self.PLATFORM_MEMFD_RULES)
        self.assertTrue(any(p.startswith("audioserver_tmpfs is not mlstrustedobject") for p in problems), problems)
        self.assertIn("the SELinux policy does not let mediaserver getattr map read write the memfds labelled "
                      "mediaextractor_tmpfs, so the binder calls that carry them fail", problems)

    def test_pr4_the_image_lets_apps_and_the_media_services_share_their_memfds(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp), policy=self.PLATFORM_MEMFD_RULES) as archive:
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
        self.assertEqual(make_image.memfd_sharing_problems(policy), [])

    def test_fr26_the_sensors_hal_may_use_the_event_queue_system_server_hands_it(self):
        sensors = make_image.MEMFD_SHARING_SENSORS
        refused = make_image.memfd_sharing_problems(self.PLATFORM_MEMFD_RULES, sharing=sensors, to_apps=[])
        self.assertIn("the SELinux policy does not let hal_sensors_server getattr map read write the memfds "
                      "labelled system_server_tmpfs, so the binder calls that carry them fail", refused)
        policy = self.PLATFORM_MEMFD_RULES + make_image.SENSORS_POLICY.read_text()
        self.assertEqual(make_image.memfd_sharing_problems(policy, sharing=sensors, to_apps=[]), [])

    # What the Android 16 and 17 platform policies say of /sys/power/wake_lock: the type, which
    # AOSP's public file.te declares, and its label, from its genfs_contexts. Both releases
    # carry the same lines.
    WAKE_LOCK_POLICY_BY_ANDROID = {
        release: "(type init)\n(type sysfs_wake_lock)\n"
                 '(genfscon sysfs "/power/wake_lock" (u object_r sysfs_wake_lock ((s0) (s0))))\n'
        for release in ("16", "17")
    }

    def test_fr26_the_sensors_hal_may_hold_a_wake_lock_for_its_wake_up_sensors(self):
        # The proximity and hinge angle sensors are wake-up sensors: the HAL holds a wake lock
        # until the framework has handled their events, which needs the wakelock group,
        # CAP_BLOCK_SUSPEND and write access to /sys/power/wake_lock.
        rc = (Path(make_image.__file__).parents[1] / "sensors" / "dsa-sensors.rc").read_text()
        self.assertIn("    group system wakelock\n", rc)
        self.assertIn("    capabilities BLOCK_SUSPEND\n", rc)
        for release, platform in self.WAKE_LOCK_POLICY_BY_ANDROID.items():
            with self.subTest(android=release), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                source = root / "target-files.zip"
                sensors = root / "dsa-sensors"
                sensors.write_bytes(b"\x7fELF sensors")
                with zipfile.ZipFile(source, "w") as archive:
                    archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", platform)
                    archive.writestr("META/vendor_filesystem_config.txt",
                                     "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                    archive.writestr("VENDOR/etc/selinux/vendor_file_contexts",
                                     "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                modified = root / "modified.zip"
                make_image.modify(source, modified, sensors=sensors)
                with zipfile.ZipFile(modified) as archive:
                    policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(allow hal_sensors_server sysfs_wake_lock (file (open read write getattr)))", policy)
                self.assertIn("(allow hal_sensors_server self (capability2 (block_suspend)))", policy)
        # A policy without the type gets no rule that names it, so it still compiles at boot.
        self.assertEqual(make_image.sensors_wake_lock_policy("(type init)\n"), "")

    def test_fr4_the_boot_density_reaches_surfaceflinger_through_a_vendor_script(self):
        rc = (Path(make_image.__file__).with_name("dsa-display.rc")).read_text()
        self.assertIn("on early-init\n    setprop ro.sf.lcd_density ${ro.boot.lcd_density:-130}\n", rc)
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            self.assertEqual(archive.read("VENDOR/etc/init/dsa-display.rc").decode(), rc)
            self.assertIn(
                "vendor/etc/init/dsa-display.rc 0 0 644 capabilities=0x0",
                archive.read("META/vendor_filesystem_config.txt").decode(),
            )

    def test_nfr2_the_agent_may_read_what_free_page_reporting_gave_back(self):
        # The agent's memory report carries the kernel's counts; only it may read them, and
        # nothing may write them.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp), channeld=True) as archive:
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            for name in ["reported_kb", "reported_total_kb", "refaulted_total_kb"]:
                self.assertIn(
                    f'(genfscon sysfs "/module/page_reporting/parameters/{name}" '
                    '(u object_r dsa_sysfs_page_reporting_stats ((s0) (s0))))',
                    policy,
                )
            readers = re.findall(r"\(allow (\S+) dsa_sysfs_page_reporting_stats \(file \(([^)]*)\)\)\)", policy)
            self.assertEqual(sorted(readers), [("platform_app", "read open getattr"),
                                               ("system_app", "read open getattr")])

    # Android 16 and 17 label the per-CPU page list setting themselves (genfs_contexts).
    PLATFORM_PERCPU_LABEL = (
        "(type init)\n"
        '(genfscon proc "/sys/vm/percpu_pagelist_high_fraction" '
        "(u object_r proc_percpu_pagelist_high_fraction ((s0) (s0))))\n"
    )

    def test_nfr2_the_image_never_labels_a_path_android_already_labels(self):
        # A second genfscon for one path makes secilc refuse the policy, so init cannot boot.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp), policy=self.PLATFORM_PERCPU_LABEL) as archive:
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
        self.assertEqual(make_image.conflicting_genfscon(policy), [])
        self.assertEqual(policy.count('"/sys/vm/percpu_pagelist_high_fraction"'), 1)

    def test_nfr2_a_path_labelled_twice_is_found(self):
        twice = self.PLATFORM_PERCPU_LABEL + (
            '(genfscon proc "/sys/vm/percpu_pagelist_high_fraction" (u object_r dsa_proc_vm_tunable ((s0) (s0))))\n'
        )
        self.assertEqual(make_image.conflicting_genfscon(twice), [("proc", "/sys/vm/percpu_pagelist_high_fraction")])

    def test_nfr1_dentries_and_inodes_are_reclaimed_twice_as_readily(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            rc = archive.read("VENDOR/etc/init/dsa-memory.rc").decode()
            self.assertIn("write /proc/sys/vm/vfs_cache_pressure 200", rc)
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            self.assertIn(
                '(genfscon proc "/sys/vm/vfs_cache_pressure" (u object_r dsa_proc_vm_tunable',
                policy,
            )

    def test_nfr1_system_server_starts_no_service_for_a_radio_virt_wifi_does_not_have(self):
        # virt_wifi is a station on the host's network: no Wi-Fi Direct, Aware or round-trip
        # timing, and the Thread HAL is removed. Declared, system_server starts a service and
        # its threads for each.
        self.assertIn("com.android.hardware.threadnetwork", make_image.REMOVED_APEXES)
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            xml = archive.read("VENDOR/etc/permissions/dsa-unavailable-features.xml").decode()
        for feature in ["android.hardware.wifi.direct", "android.hardware.wifi.aware",
                        "android.hardware.wifi.rtt", "android.hardware.thread_network"]:
            self.assertIn(f'<unavailable-feature name="{feature}" />', xml)
        # Wi-Fi itself stays: apps see the host's network as a Wi-Fi network.
        self.assertNotIn('<unavailable-feature name="android.hardware.wifi" />', xml)

    def test_nfr1_a_boot_maps_the_logical_partitions_without_verity_and_swaps_nothing(self):
        # The kernel maps the system disk's files from the host's cache; erofs does so with
        # dax=always, which dm-verity cannot pass through, so those entries lose their verity flags
        # and nothing else changes. /data is the kernel's hosted_data over userdata's ext4
        # (test_fr51_...hosted_data below).
        fstab = (Path(make_image.__file__).with_name("fstab.dsa")).read_text()
        hosted = make_image.hosted_fstab(fstab)
        entries = [line.split() for line in hosted.splitlines() if line and not line.startswith("#")]
        normal = [line.split() for line in fstab.splitlines()
                  if line and not line.startswith("#") and line.split()[1] != "/data"]
        others = [e for e in entries if make_image.HOSTED_DATA_LOWER not in e[:2]]
        self.assertEqual(len(normal), len(others))
        logical = 0
        for before, after in zip(normal, others):
            self.assertEqual(before[:3], after[:3])
            if before[0] in make_image.DIRECT_MAPPED_VERIFIED:
                # odm keeps dm-verity, so first stage init still checks the verified boot data.
                self.assertEqual(before, after)
            elif "logical" in before[4].split(","):
                logical += 1
                self.assertEqual(after[3].split(","), before[3].split(",") + ["dax=always"], before[1])
                self.assertEqual([f for f in before[4].split(",") if f.split("=")[0] not in ("avb", "avb_keys")],
                                 after[4].split(","), before[1])
            else:
                # /metadata, misc and the verified boot data of the boot partitions.
                self.assertEqual(before, after)
        self.assertGreaterEqual(logical, 6)
        # The guest's memory is the host's, so there is no zram swap to keep a second, compressed
        # copy of it.
        self.assertEqual([e for e in entries if e[2] == "swap"], [])
        swapping = make_image.hosted_fstab(fstab + "/dev/block/zram0 none swap defaults zramsize=50%\n")
        self.assertNotIn("zram0", swapping)
        # Every image carries it in the partition and the first stage ramdisk, and no other table of
        # DSA's: fstab.dsa and fstab.dsa_dax were a VM's.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            names = set(archive.namelist())
            for directory in make_image.FSTAB_DIRS:
                self.assertEqual(archive.read(directory + "fstab.dsa_hosted").decode(), hosted)
            self.assertEqual({n.rsplit("/", 1)[-1] for n in names if "/fstab.dsa" in n}, {"fstab.dsa_hosted"})
            config = archive.read("META/vendor_filesystem_config.txt").decode()
            self.assertEqual([line for line in config.splitlines() if "fstab.dsa" in line],
                             ["vendor/etc/fstab.dsa_hosted 0 0 644 capabilities=0x0"])
            self.assertEqual(make_image.direct_mapped_problems(names, archive.read,
                                                               make_image.direct_mapped_entry()), [])
            # No table swaps: the guest has no zram.
            rc = archive.read("VENDOR/etc/init/dsa-memory.rc").decode()
        commands = [line.strip() for line in rc.splitlines() if line.strip() and not line.lstrip().startswith("#")]
        self.assertFalse([c for c in commands if "zram0" in c or c.startswith("swapon_all")], commands)
        self.assertEqual(make_image.direct_mapped_entry(),
                         {"verified_partitions": ["odm"], "hosted_fstab_suffix": "dsa_hosted"})

    @staticmethod
    def _tables(hosted):
        """An image's files with `hosted` as its mount table, in both places a boot reads it."""
        return {directory + "fstab.dsa_hosted": hosted.encode() for directory in make_image.FSTAB_DIRS}

    def _table_problems(self, files, entry=None):
        return make_image.direct_mapped_problems(set(files), files.__getitem__,
                                                 entry or make_image.direct_mapped_entry())

    def test_fr51_the_kernels_data_is_told_when_androids_checkpoint_is_committed(self):
        # After an update Android can go back to the /data of before (checkpoint=block): the kernel
        # keeps what the host's files were until vold says that the update stays. Only a boot whose
        # /data is hosted_data has it to tell, and the remount keeps /data's place and flags.
        fstab = (Path(make_image.__file__).with_name("fstab.dsa")).read_text()
        entries = [line.split() for line in make_image.hosted_fstab(fstab).splitlines()
                   if line and not line.startswith("#")]
        lower = next(e for e in entries if e[1] == make_image.HOSTED_DATA_LOWER)
        data = next(e for e in entries if e[1] == "/data")
        self.assertIn("checkpoint=block", lower[4].split(","))
        flags = [f for f in data[3].split(",") if f in ("nosuid", "nodev", "noatime")]
        self.assertEqual(sorted(flags), ["noatime", "nodev", "nosuid"])
        config = {"META/filesystem_config.txt": "system/bin/sh 0 2000 755 capabilities=0x0\n"}
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp), extra=config) as archive:
            rc = archive.read(make_image.DATA_RC).decode()
            self.assertIn("system/etc/init/dsa-data.rc 0 0 644 capabilities=0x0",
                          archive.read("META/filesystem_config.txt").decode())
        # vold's property is no vendor script's to act on.
        self.assertTrue(make_image.DATA_RC.startswith("SYSTEM/"))
        lines = [line.strip() for line in rc.splitlines() if line.strip() and not line.startswith("#")]
        self.assertEqual(len(lines), 2)
        self.assertEqual(lines[0], "on property:vold.checkpoint_committed=1 && "
                                   f"property:ro.boot.fstab_suffix={make_image.HOSTED_FSTAB_SUFFIX}")
        command = lines[1].split()
        self.assertEqual(command[:5], ["mount", "hosted_data", data[0], "/data", "remount"])
        self.assertEqual(sorted(command[5:-1]), sorted(flags))
        self.assertEqual(command[-1], "checkpoint=commit")

    def test_nfr1_a_mount_of_data_reads_nothing_about_groups_nobody_used(self):
        # A mount of an ext4 otherwise has the kernel read the bitmap of every group and keep three
        # pages of each. fs_mgr hands ext4 every option it has no name for, on Android 16 and 17
        # alike, so the mount table is the one place that says it. hosted_data has no such option.
        fstab = (Path(make_image.__file__).with_name("fstab.dsa")).read_text()
        option = "no_prefetch_block_bitmaps"
        for name, table, mounts in (
                ("the source's", fstab, "/data"),
                ("the kernel process's", make_image.hosted_fstab(fstab), make_image.HOSTED_DATA_LOWER)):
            with self.subTest(table=name):
                entries = [line.split() for line in table.splitlines() if line and not line.startswith("#")]
                self.assertEqual([e[1] for e in entries if option in e[3].split(",")], [mounts])

    def test_fr51_data_on_the_kernel_process_is_hosted_data_over_userdatas_ext4(self):
        # The kernel's /data keeps names and attributes in userdata's ext4 and what each file
        # holds in a host file of its own (the user's disk folder's contents), so a file's bytes
        # are on the host once. The ext4 mounts first, with every option and flag fstab.dsa gives
        # /data (checks, quotas, reserved room, checkpoint, file encryption, never inlinecrypt);
        # hosted_data mounts over it at /data and says how /data is encrypted.
        fstab = (Path(make_image.__file__).with_name("fstab.dsa")).read_text()
        entries = [line.split() for line in make_image.hosted_fstab(fstab).splitlines()
                   if line and not line.startswith("#")]
        normal = [line.split() for line in fstab.splitlines()
                  if line and not line.startswith("#") and line.split()[1] == "/data"]
        self.assertEqual(len(normal), 1)
        lower = [e for e in entries if e[1] == make_image.HOSTED_DATA_LOWER]
        data = [e for e in entries if e[1] == "/data"]
        self.assertEqual(lower, [[normal[0][0], "/mnt/vendor/dsa-data", "ext4"] + normal[0][3:]])
        self.assertNotIn("inlinecrypt", lower[0][3].split(","))
        self.assertIn("checkpoint=block", lower[0][4].split(","))
        self.assertEqual(len(data), 1)
        self.assertEqual(data[0][:3], ["/mnt/vendor/dsa-data", "/data", "hosted_data"])
        self.assertIn("contents=user/contents", data[0][3].split(","))
        self.assertEqual([f for f in data[0][4].split(",") if f.startswith("fileencryption=")],
                         [f for f in normal[0][4].split(",") if f.startswith("fileencryption=")])
        self.assertIn("latemount", data[0][4].split(","))
        # The ext4 is mounted before hosted_data looks for it.
        self.assertLess(entries.index(lower[0]), entries.index(data[0]))
        # The folder is the host's writable folder, the user's disk's.
        boot = (Path(make_image.__file__).parents[2] / "host" / "core" / "src" / "hosted_boot.rs").read_text()
        self.assertIn('pub const USER_FOLDER: &str = "user";', boot)
        # A /data mounted with inlinecrypt cannot be the ext4 under hosted_data.
        with self.assertRaises(ValueError):
            make_image.hosted_fstab(fstab.replace("nodev,noatime,nosuid,errors=panic",
                                                  "nodev,noatime,nosuid,inlinecrypt,errors=panic"))
        # Android's daily trim goes to the ext4s on the user's disk: by vold's rules, those that are
        # written, have a device, and are neither vold's to mount nor marked not to be trimmed.
        trimmed = [e[1] for e in entries
                   if e[2] == "ext4" and e[0].startswith("/") and "ro" not in e[3].split(",")
                   and not {"notrim"} & set(e[4].split(","))
                   and not any(f.startswith("voldmanaged=") for f in e[4].split(","))]
        self.assertEqual(trimmed, ["/metadata", "/mnt/vendor/dsa-data"])
        # Every image labels hosted_data as ext4 and lets init make the ext4's folder, in the
        # platform's policy, whose types every Android release declares.
        policy = make_image.HOSTED_DATA_POLICY.read_text()
        self.assertIn("(fsuse xattr hosted_data (u object_r labeledfs ((s0) (s0))))", policy)
        self.assertIn("(allow init mnt_vendor_file (dir (create search getattr setattr open read write add_name mounton)))",
                      policy)
        source = Path(make_image.__file__).read_text()
        self.assertIn('plat_patched += "\\n" + HOSTED_DATA_POLICY.read_text()', source)
        # check-image's guard: a table for the kernel whose /data is not hosted_data.
        hosted = make_image.hosted_fstab(fstab)
        self.assertEqual(self._table_problems(self._tables(hosted)), [])
        problems = self._table_problems(self._tables(hosted.replace("/data hosted_data", "/data ext4")))
        self.assertTrue(any("does not mount /data as hosted_data" in p for p in problems), problems)

    def test_nfr1_check_image_refuses_a_table_that_is_not_the_boots(self):
        hosted = make_image.hosted_fstab((Path(make_image.__file__).with_name("fstab.dsa")).read_text())
        for broken, says in [
            (hosted + "/dev/block/zram0 none swap defaults zramsize=50%\n", "swaps"),
            (hosted.replace("ro,dax=always", "ro", 1), "without dax=always"),
            (hosted.replace("dax=always wait,logical", "dax=always wait,avb,logical", 1), "sets up dm-verity"),
            # First stage init opens verified boot only for an entry it mounts with dm-verity; odm
            # keeps its own, so the vbmeta images and the boot images' hashes are checked, and
            # ro.boot.avb_version is set.
            (hosted.replace("odm /odm erofs ro wait,logical,first_stage_mount,slotselect,avb,nofail",
                            "odm /odm erofs ro wait,logical,first_stage_mount,slotselect,nofail"),
             "does not verify /odm"),
        ]:
            with self.subTest(says=says):
                self.assertNotEqual(broken, hosted)
                problems = self._table_problems(self._tables(broken))
                self.assertTrue(any("is not the table made from fstab.dsa" in p for p in problems), problems)
                self.assertTrue(any(says in p for p in problems), problems)
        files = self._tables(hosted)
        del files["VENDOR/etc/fstab.dsa_hosted"]
        self.assertEqual(self._table_problems(files),
                         ["VENDOR/etc/fstab.dsa_hosted is missing, so a boot finds no mount table"])

    def test_nfr1_check_image_refuses_the_mount_tables_of_a_vm(self):
        # DSA 1.0 to 1.2 booted with fstab.dsa or fstab.dsa_dax and read their name in image.json.
        hosted = make_image.hosted_fstab((Path(make_image.__file__).with_name("fstab.dsa")).read_text())
        for name in ("fstab.dsa", "fstab.dsa_dax"):
            files = {**self._tables(hosted), f"VENDOR/etc/{name}": b""}
            self.assertEqual(self._table_problems(files), [f"VENDOR/etc/{name} is a mount table no boot uses"])
        for entry in (None, {}, {**make_image.direct_mapped_entry(), "fstab_suffix": "dsa_dax"}):
            files = self._tables(hosted)
            self.assertEqual(len(make_image.direct_mapped_problems(set(files), files.__getitem__, entry)), 1)

    def test_nfr1_image_json_may_describe_the_hosts_copy_of_the_system_disk(self):
        files = self._tables(make_image.hosted_fstab((Path(make_image.__file__).with_name("fstab.dsa")).read_text()))
        entry = make_image.direct_mapped_entry()
        entry["system_disk"] = {"format": 1, "bytes": 2304 << 20, "sha256": "ab" * 32, "super_bytes": 2048 << 20}
        self.assertEqual(self._table_problems(files, entry), [])
        entry["system_disk"]["bytes"] += 4096
        self.assertEqual(len(make_image.direct_mapped_problems(set(files), files.__getitem__, entry)), 1)

    def test_nfr1_check_image_takes_the_system_disk_as_the_release_tool_writes_it(self):
        files = self._tables(make_image.hosted_fstab((Path(make_image.__file__).with_name("fstab.dsa")).read_text()))
        # What dsa-release writes is this structure, each field by its name.
        source = (Path(make_image.__file__).parents[2] / "host" / "core" / "src" / "direct_mapped_disk"
                  / "mod.rs").read_text(encoding="utf-8")
        body = source.split("pub struct SystemDisk {\n", 1)[1].split("\n}\n", 1)[0]
        fields = dict(re.findall(r"^    pub (\w+): (.+),$", body, re.MULTILINE))
        optional = {name for name, kind in fields.items() if kind.startswith("Option<")}
        self.assertEqual(set(make_image.SYSTEM_DISK_KEYS), set(fields) - optional)
        self.assertEqual(set(make_image.SYSTEM_DISK_OPTIONAL_KEYS), optional)
        disk = {name: "ab" * 32 if "String" in kind else 1 for name, kind in fields.items()}
        disk.update(bytes=2304 << 20, super_bytes=2048 << 20)

        def problems(changed):
            return self._table_problems(files, {**make_image.direct_mapped_entry(), "system_disk": changed})

        self.assertEqual(problems(disk), [])
        self.assertEqual(problems({k: v for k, v in disk.items() if k not in optional}), [])
        for wrong in ("ab", "zz" * 32, None, 1):
            self.assertEqual(len(problems({**disk, "pieces_sha256": wrong})), 1, wrong)
        self.assertEqual(len(problems({**disk, "another": 1})), 1)

    def test_nfr1_the_system_disk_is_a_whole_number_of_persistent_memory_sections(self):
        self.assertEqual(make_image.SYSTEM_DISK_ALIGNMENT, 2 << 20)
        source = Path(make_image.__file__).read_text()
        self.assertIn("system_disk_size = ((needed + SYSTEM_DISK_ALIGNMENT - 1) // SYSTEM_DISK_ALIGNMENT)",
                      source)

    def test_nfr1_lmkd_decides_from_memory_pressure_without_swap_settings(self):
        props = make_image.edit_props("ro.debuggable=1\n")
        for line in [
            "ro.lmk.use_psi=true",
            "ro.lmk.use_minfree_levels=false",
            "ro.lmk.thrashing_limit=30",
        ]:
            self.assertIn(line + "\n", props)
        self.assertNotIn("ro.lmk.swap_", props)

    def test_nfr2_vendor_init_may_tune_only_the_vfs_cache_pressure(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            self.assertIn("(allow vendor_init dsa_proc_vm_tunable (file (write open getattr)))", policy)
            # The reclaims, compaction and swap tuning of the VM are gone with it.
            for path in ("compact_memory", "swappiness", "compaction_proactiveness"):
                self.assertNotIn(f'(genfscon proc "/sys/vm/{path}"', policy)
            self.assertNotIn("(allow vendor_init proc_drop_caches", policy)
            # Nothing gains write access to plain proc.
            self.assertNotRegex(policy, r"\(allow \S+ proc \(file \([^)]*write")
            # The agent reads zram's statistics for its memory report.
            self.assertIn("(allow platform_app sysfs_zram (file (read open getattr)))", policy)
            # And the online memory blocks, which plain sysfs would keep from it.
            self.assertIn(
                '(genfscon sysfs "/devices/system/memory" (u object_r dsa_sysfs_memory', policy
            )
            for app in ("system_app", "platform_app"):
                self.assertIn(f"(allow {app} dsa_sysfs_memory (dir (search read open getattr)))", policy)
                self.assertIn(f"(allow {app} dsa_sysfs_memory (file (read open getattr)))", policy)

    def test_nfr1_the_agent_may_read_the_page_structures_the_kernel_made_after_boot(self):
        # nr_memmap_pages in /proc/vmstat: the page structures of the disks mapped in place and
        # of added memory, which `dsa memory` shows apart from the unaccounted rest.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            for app in ("system_app", "platform_app"):
                self.assertIn(f"(allow {app} proc_vmstat (file (read open getattr)))", policy)
            self.assertNotRegex(policy, r"\(allow \S+ proc_vmstat \(file \([^)]*write")

    def test_fr5_the_audio_hal_and_software_codecs_can_share_memory_through_memfds(self):
        # Refused, libcutils falls back to an ashmem device DSA's kernel does not have: audio
        # policy never starts, system_server retries ten times a second, and every click
        # decodes its sound effects again and fails, at the moment the app has to respond.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
        for domain in ["hal_audio_server", "mediaswcodec"]:
            # The test memfd libcutils sizes, and the ashmem ioctls it asks of it.
            self.assertIn(f"(allow {domain} tmpfs (file (ioctl read write getattr map)))", policy)
            self.assertIn(f"(allowx {domain} tmpfs (ioctl file ((range 0x7701 0x770b))))", policy)
        for domain, memfd in [("audioserver", "tmpfs"), ("system_server", "tmpfs"),
                              ("hal_audio_server", "audioserver_tmpfs"),
                              ("hal_audio_server", "system_server_tmpfs"),
                              ("mediaswcodec", "system_server_tmpfs")]:
            self.assertIn(f"(allow {domain} {memfd} (file (read write getattr map)))", policy)

    def test_nfr1_device_lock_is_not_advertised_so_its_controller_and_service_do_not_run(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            xml = archive.read("VENDOR/etc/permissions/dsa-unavailable-features.xml").decode()
        self.assertIn('<unavailable-feature name="android.software.device_lock" />', xml)

    def test_nfr1_aiseal_is_not_advertised_without_a_protected_vm(self):
        # SystemServer starts AiSealSystemService only on a device that declares the feature.
        # Its internal service runs in a protected VM the guest does not have, so the service
        # looked for it once a second for the guest's whole life and woke the idle guest.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            xml = archive.read("VENDOR/etc/permissions/dsa-unavailable-features.xml").decode()
        self.assertIn('<unavailable-feature name="android.software.aiseal" />', xml)

    def test_nfr1_cuttlefishs_host_monitoring_service_is_removed(self):
        self.assertIn("CuttlefishService", make_image.REMOVED_APPS)

    def test_fr5_uwb_is_not_advertised_without_its_hal(self):
        # Declared, system_server's threads wait for the HAL for as long as the guest runs,
        # and servicemanager tries to start it about twice a second.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            xml = archive.read("VENDOR/etc/permissions/dsa-unavailable-features.xml").decode()
        self.assertIn('<unavailable-feature name="android.hardware.uwb" />', xml)

    def test_fr5_the_logger_of_a_console_hyper_v_does_not_have_is_removed(self):
        # It exits as soon as it starts, init starts it again every five seconds, and each
        # exit runs flags_health_check too.
        self.assertTrue(make_image.removed("VENDOR/etc/init/seriallogging.rc"))

    def test_nfr1_the_ota_daemon_dsa_never_uses_is_removed(self):
        # The host updates Android by replacing the whole image (its image store and trial
        # boot), and the system disk is read only, so update_engine never has an update to
        # apply; it only held about 3.5 MiB for the guest's whole life.
        self.assertTrue(make_image.removed("SYSTEM/etc/init/update_engine.rc"))
        self.assertTrue(make_image.removed("SYSTEM/bin/update_engine"))
        # The verifier and the rest of the A/B plumbing stay: first stage init and the boot
        # control HAL still use the slot they describe.
        self.assertFalse(make_image.removed("SYSTEM/bin/update_verifier"))
        self.assertFalse(make_image.removed("SYSTEM/etc/init/update_verifier.rc"))

    def test_nfr1_the_program_that_hands_on_random_numbers_is_gone(self):
        # BoringSSL seeds itself from the kernel where it finds no such program. Both releases have
        # the same two files, and no other init script names the service.
        self.assertTrue(make_image.removed("SYSTEM/etc/init/prng_seeder.rc"))
        self.assertTrue(make_image.removed("SYSTEM/bin/prng_seeder"))
        # What it read is the host's, and so is what the kernel's own random numbers grow from.
        hosted = Path(__file__).parents[4] / "dsx/kernel/linux/arch/hosted"
        self.assertIn("return hosted_random(words, count);",
                      (hosted / "include/asm/archrandom.h").read_text(encoding="utf-8"))
        self.assertIn("hosted_random(words", (hosted / "kernel/hwrng.c").read_text(encoding="utf-8"))

    def test_nfr1_the_service_that_gathers_media_statistics_is_removed_and_nothing_waits_for_it(self):
        # Nothing in Android reads what it gathers.
        self.assertTrue(make_image.removed("SYSTEM/etc/init/mediametrics.rc"))
        self.assertTrue(make_image.removed("SYSTEM/bin/mediametrics"))
        # The media services that play and record stay.
        for name in ["SYSTEM/bin/mediaserver", "SYSTEM/bin/audioserver", "SYSTEM/etc/init/mediaserver.rc"]:
            self.assertFalse(make_image.removed(name), name)
        # The media libraries read this before they look for the service, and would otherwise wait
        # for it in every program that plays a sound.
        off = "persist.media.metrics.enabled=0"
        self.assertIn(off, make_image.edit_props("persist.media.metrics.enabled=1\n").splitlines())
        self.assertNotIn("media.metrics", make_image.edit_props("a=b\n", vendor=True))
        # Every program may read it, a vendor one too.
        self.assertIn("persist.media.metrics.enabled u:object_r:exported_config_prop:s0 exact bool",
                      make_image.update_vendor_property_contexts("").splitlines())

    def test_nfr1_no_diagnostics_ask_the_service_that_gathers_media_statistics(self):
        collector = (make_image.REPO / "subsystems/dsa/guest/agent/src/main/kotlin/io/github/thisisthepy/dsa/agent")
        sources = [path for path in collector.rglob("DiagnosticsCollector.kt")]
        self.assertEqual(len(sources), 1)
        self.assertNotIn("media.metrics", sources[0].read_text(encoding="utf-8"))

    def test_fr29_the_policy_of_the_file_sharing_jobs_goes_into_the_image_with_the_daemon(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp), channeld=True) as archive:
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            self.assertIn("(typeattributeset domain (dsa_sharemount))", policy)
            self.assertIn("(typeattributeset domain (dsa_files))", policy)

    def test_nfr1_the_shell_can_ask_root_for_the_kernel_memory_report_only_in_developer_mode(self):
        # The shell of a user build cannot read /proc/slabinfo or /proc/vmallocinfo; the report
        # runs as root in a domain that may only read, and only while adb is on.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp), channeld=True) as archive:
            rc = archive.read("VENDOR/etc/init/dsa-channeld.rc").decode().splitlines()
            service = rc.index("service dsa_memory_report /vendor/bin/dsa-channeld --memory-report")
            block = rc[service:rc.index("", service)]
            for line in ["    user root", "    group root readproc", "    seclabel u:r:dsa_memory_report:s0",
                         "    oneshot", "    disabled", "    stdio_to_kmsg"]:
                self.assertIn(line, block)
            trigger = rc.index("on property:debug.dsa.memory_report=1 && property:vendor.dsa.adb=1")
            self.assertEqual(rc[trigger + 1], "    start dsa_memory_report")
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            self.assertIn("(typeattributeset domain (dsa_memory_report))", policy)
            for kind in ["proc_slabinfo", "proc_vmallocinfo", "proc_meminfo", "proc_allocinfo"]:
                self.assertIn(f"(allow dsa_memory_report {kind} (file (read open getattr)))", policy)
            # It writes nothing but its log.
            writes = re.findall(r"\(allow dsa_memory_report (\S+) \((\S+) \([^)]*\b(?:write|append)\b", policy)
            self.assertEqual(sorted(writes), [("kmsg_debug_device", "chr_file"), ("kmsg_device", "chr_file")])

    def test_nfr1_the_memory_report_starts_the_page_cache_walk_in_its_own_permissive_domain(self):
        # The walk opens every file to ask what the page cache holds of it, an app's private
        # files too, which the platform's neverallow rules forbid any rule for. Only the report
        # starts it, from the daemon's own binary; it may write only to the report's pipe.
        cil = (Path(__file__).parent / "sepolicy" / "channeld.cil").read_text()
        rules = "\n".join(line for line in cil.splitlines() if not line.lstrip().startswith(";"))
        self.assertIn("(typepermissive dsa_page_cache_files)", rules)
        self.assertIn("(typetransition dsa_memory_report dsa_channeld_exec process dsa_page_cache_files)", rules)
        starters = re.findall(r"\(allow\s+(\S+)\s+dsa_page_cache_files\s+\(\s*process\s+\(([^)]*)\)", rules)
        self.assertEqual({who for who, perms in starters if "transition" in perms.split()}, {"dsa_memory_report"})
        allowed = re.findall(r"\(allow\s+dsa_page_cache_files\s+(\S+)\s+\((\S+)\s+\(([^)]*)\)", rules)
        self.assertEqual(sorted((target, cls) for target, cls, _ in allowed), [
            ("dsa_channeld_exec", "file"), ("dsa_memory_report", "fd"),
            ("dsa_memory_report", "fifo_file"), ("dsa_memory_report", "process")])
        for target, cls, perms in allowed:
            self.assertNotIn("privapp_data_file", target)
            if cls == "fifo_file":
                self.assertEqual(perms.split(), ["write", "getattr"])
        # The walk is this binary's mode, and the report names it.
        source = (Path(__file__).parent.parent / "channeld" / "src")
        self.assertIn('pub const MODE: &str = "--page-cache-files";', (source / "page_cache_files.rs").read_text())
        self.assertIn('pub const PROGRAM: &str = "/vendor/bin/dsa-channeld";',
                      (source / "page_cache_files.rs").read_text())

    def test_nfr1_the_host_diagnostics_get_the_kernel_memory_report_without_developer_mode(self):
        # `dsa memory snapshot` carries the report (slab, vmalloc by caller, threads, page tables,
        # what the processes read and wrote) whether or not developer mode is on: the daemon sets
        # a property only it and init may set, and init runs the same read-only root report.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp), channeld=True) as archive:
            rc = archive.read("VENDOR/etc/init/dsa-channeld.rc").decode().splitlines()
            trigger = rc.index("on property:vendor.dsa.memory.report=*")
            self.assertEqual(rc[trigger + 1], "    start dsa_memory_report")
            contexts = archive.read(make_image.VENDOR_PROPERTY_CONTEXTS).decode()
            self.assertIn("vendor.dsa.memory.report u:object_r:dsa_memory_prop:s0 exact int", contexts)
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            setters = re.findall(r"\(allow\s+(\S+)\s+dsa_memory_prop\s+\(\s*property_service\s+\(([^)]*)\)", policy)
            self.assertEqual({who for who, perms in setters if "set" in perms.split()},
                             {"dsa_channeld", "vendor_init"})
            # /proc/<pid>/io is its owner's alone: root reads it with two read-only capabilities.
            self.assertIn("(allow dsa_memory_report self (capability (dac_read_search sys_ptrace)))", policy)
            writes = re.findall(r"\(allow dsa_memory_report (\S+) \((\S+) \([^)]*\b(?:write|append)\b", policy)
            self.assertEqual(sorted(writes), [("kmsg_debug_device", "chr_file"), ("kmsg_device", "chr_file")])

    def test_nfr1_art_keeps_less_free_heap_without_lowering_what_an_app_may_use(self):
        props = make_image.edit_props(
            "dalvik.vm.heapmaxfree=32m\ndalvik.vm.heaptargetutilization=0.75\n"
            "dalvik.vm.heapgrowthlimit=192m\ndalvik.vm.heapsize=512m\n").splitlines()
        self.assertIn("dalvik.vm.heaptargetutilization=0.9", props)
        self.assertNotIn("dalvik.vm.heaptargetutilization=0.75", props)
        self.assertIn("dalvik.vm.heapminfree=256k", props)
        self.assertIn("dalvik.vm.heapmaxfree=2m", props)
        self.assertNotIn("dalvik.vm.heapmaxfree=32m", props)
        # What an app may use stays as the build sets it.
        self.assertIn("dalvik.vm.heapgrowthlimit=192m", props)
        self.assertIn("dalvik.vm.heapsize=512m", props)
        self.assertNotIn("ro.config.low_ram", "\n".join(props))
        # ART takes a utilization between 0.1 and 0.9, and the least free below the most.
        self.assertLessEqual(float(make_image.MEMORY_PROPS["dalvik.vm.heaptargetutilization"]), 0.9)
        size = {"k": 1, "m": 1024}
        least, most = (int(make_image.MEMORY_PROPS[f"dalvik.vm.heap{name}free"][:-1])
                       * size[make_image.MEMORY_PROPS[f"dalvik.vm.heap{name}free"][-1]] for name in ("min", "max"))
        self.assertLess(least, most)

    # /system/etc/cgroups.json of Android 16 and 17 (system/core/libprocessgroup/profiles), without the
    # controllers of cgroup v1.
    CGROUPS = {"Cgroups": [{"Controller": "cpu", "Path": "/dev/cpuctl", "Mode": "0755"}],
               "Cgroups2": {"Path": "/sys/fs/cgroup", "Mode": "0775", "UID": "system", "GID": "system",
                            "Controllers": [{"Controller": "freezer", "Path": "."},
                                            {"Controller": "memory", "Path": ".", "NeedsActivation": True,
                                             "MaxActivationDepth": 3, "Optional": True}]}}

    def test_nfr1_no_process_has_a_memory_group_of_its_own(self):
        system, vendor = make_image.CGROUPS_FILES
        with tempfile.TemporaryDirectory() as tmp, self._modify(
                Path(tmp), extra={system: json.dumps(self.CGROUPS)}) as archive:
            image = json.loads(archive.read(system).decode())
            self.assertNotIn(vendor, archive.namelist())
        expected = json.loads(json.dumps(self.CGROUPS))
        expected["Cgroups2"]["Controllers"][1]["MaxActivationDepth"] = 1
        # Everything else stays, the freezer and the groups themselves with it.
        self.assertEqual(image, expected)

    def test_nfr1_a_build_that_describes_the_memory_groups_elsewhere_is_refused(self):
        moved = json.loads(json.dumps(self.CGROUPS))
        del moved["Cgroups2"]["Controllers"][1]
        with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, "memory controller"):
            self._modify(Path(tmp), extra={make_image.CGROUPS_FILES[0]: json.dumps(moved)})

    def test_nfr1_zygote_does_not_preload_what_a_desktop_never_uses(self):
        listed = [
            "# Preloaded-classes filter file for phones.",
            "android.app.Activity",
            "android.view.View$1",
            "android.telephony.TelephonyManager",
            "android.telephony.TelephonyManager$5",
            "android.telephony.SmsManager",
            "android.telephony.ims.ImsMmTelManager",
            "android.provider.Telephony$Sms",
            "com.android.internal.telephony.ITelephony$Stub$Proxy",
            "com.android.internal.telephony.uicc.IccUtils",
            "com.android.ims.ImsManager",
            "android.car.Car",
            "android.media.tv.TvInputManager",
            "android.nfc.NfcAdapter",
            "android.bluetooth.BluetoothAdapter",
            "android.bluetooth.BluetoothAdapter$1",
            "android.bluetooth.BluetoothA2dp",
            "android.bluetooth.le.ScanSettings",
            "com.android.internal.widget.LockPatternUtils",
            "com.android.internal.widget.LockPatternView$Cell",
            "",
        ]
        kept = make_image.edit_preloaded_classes("\n".join(listed)).splitlines()
        # What apps share stays: the UI, and what apps' libraries reach in ordinary code.
        for name in ["# Preloaded-classes filter file for phones.", "android.app.Activity", "android.view.View$1",
                     "android.telephony.TelephonyManager", "android.telephony.TelephonyManager$5",
                     "com.android.internal.telephony.ITelephony$Stub$Proxy",
                     "android.bluetooth.BluetoothAdapter", "android.bluetooth.BluetoothAdapter$1"]:
            self.assertIn(name, kept)
        for name in ["android.telephony.SmsManager", "android.telephony.ims.ImsMmTelManager",
                     "android.provider.Telephony$Sms", "com.android.internal.telephony.uicc.IccUtils",
                     "com.android.ims.ImsManager", "android.car.Car", "android.media.tv.TvInputManager",
                     "android.nfc.NfcAdapter", "android.bluetooth.BluetoothA2dp", "android.bluetooth.le.ScanSettings",
                     "com.android.internal.widget.LockPatternUtils", "com.android.internal.widget.LockPatternView$Cell"]:
            self.assertNotIn(name, kept)
        # The build log says how many classes stay, which a device's list can be checked against.
        self.assertEqual(make_image.preload_count("# phones\n\nandroid.app.Activity\n  android.car.Car\n"), 2)
        self.assertLess(make_image.preload_count("\n".join(kept)), make_image.preload_count("\n".join(listed)))
        # The image's own list goes through the same filter; the GL driver's preload stays on.
        with tempfile.TemporaryDirectory() as tmp, self._modify(
                Path(tmp), extra={make_image.PRELOADED_CLASSES: "\n".join(listed)}) as archive:
            image = archive.read(make_image.PRELOADED_CLASSES).decode().splitlines()
        self.assertIn("android.app.Activity", image)
        self.assertNotIn("android.car.Car", image)
        self.assertNotIn("ro.zygote.disable_gl_preload", make_image.edit_props("ro.build.type=user\n"))

    def test_nfr1_the_secure_element_service_is_removed(self):
        self.assertTrue(make_image.removed("SYSTEM/app/SecureElement/SecureElement.apk"))

    def test_nfr2_the_daemons_properties_keep_the_existing_vendor_contexts(self):
        existing = "vendor.example u:object_r:vendor_default_prop:s0\n"
        with tempfile.TemporaryDirectory() as tmp, self._modify(
            Path(tmp), extra={"VENDOR/etc/selinux/vendor_property_contexts": existing}
        ) as archive:
            contexts = archive.read("VENDOR/etc/selinux/vendor_property_contexts").decode().splitlines()
            self.assertEqual(contexts[0], existing.strip())
            self.assertEqual(contexts.count(make_image.MEMORY_REPORT_PROPERTY_CONTEXT), 1)
        all_of_them = (
            make_image.MEMORY_REPORT_PROPERTY_CONTEXT + "\n"
            + make_image.BOOT_PROPERTY_CONTEXT + "\n"
            + make_image.ADB_PROPERTY_CONTEXT + "\n"
            + make_image.SHARES_PROPERTY_CONTEXT + "\n"
            + make_image.FILE_SERVER_PROPERTY_CONTEXT + "\n"
            + make_image.ROOT_ELEVATION_PROPERTY_CONTEXT + "\n"
            + make_image.DEVICE_PORTS_PROPERTY_CONTEXT + "\n"
            + make_image.GOOGLE_DEVICE_ID_PROPERTY_CONTEXT + "\n"
            + make_image.SHELL_PROPERTY_CONTEXT + "\n"
            + make_image.NETWORK_PROGRAMS_PROPERTY_CONTEXT + "\n"
            + make_image.DATA_JOURNAL_PROPERTY_CONTEXT + "\n"
            + "".join(context + "\n" for context in make_image.GAPPS_COMPILE_PROPERTY_CONTEXTS.values())
            + "".join(context + "\n" for context in make_image.APP_MEMORY_PROPERTY_CONTEXTS.values())
            + "".join(context + "\n" for context in make_image.ADB_KEY_PROPERTY_CONTEXTS.values())
            + "".join(context + "\n" for context in make_image.MEDIA_METRICS_PROPERTY_CONTEXTS.values())
        )
        self.assertEqual(make_image.update_vendor_property_contexts(all_of_them), all_of_them)

    def test_fr2_init_tells_the_daemon_when_android_has_finished_booting(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp), channeld=True) as archive:
            contexts = archive.read("VENDOR/etc/selinux/vendor_property_contexts").decode().splitlines()
            self.assertIn("vendor.dsa.boot_completed u:object_r:dsa_boot_prop:s0 exact bool", contexts)
            self.assertNotIn("setprop vendor.dsa.boot_completed",
                             archive.read("VENDOR/etc/init/dsa-channeld.rc").decode())
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            self.assertIn("(typeattributeset vendor_property_type (dsa_boot_prop))", policy)
            setters = re.findall(r"\(allow (\S+) dsa_boot_prop \(property_service \(set\)\)\)", policy)
            # init's own rule for every property is the platform policy's, and nobody else has one.
            self.assertEqual(setters, [])
            self.assertIn("(allow dsa_channeld dsa_boot_prop (file (read open getattr map)))", policy)

    # The first actions of each Android release's init.rc for a finished boot.
    BOOTED_16 = """\
on early-init
    start ueventd

# Once Android has booted.
on property:sys.boot_completed=1
    bootchart stop
    exec - root root -- /bin/rm -rf /data/per_boot
"""
    BOOTED_17 = BOOTED_16.replace("# Once", """\
on property:sys.boot_completed=1 && property:ro.config.batteryless=true
    write /proc/sys/vm/dirty_expire_centisecs 200

# Once""")

    def test_nfr4_the_host_hears_of_a_finished_boot_before_init_s_other_work_for_it(self):
        told = ("on property:sys.boot_completed=1", ["setprop vendor.dsa.boot_completed 1"])
        for android, rc in {"16": self.BOOTED_16, "17": self.BOOTED_17}.items():
            with self.subTest(android=android), tempfile.TemporaryDirectory() as tmp:
                before = make_image.rc_sections(rc)
                made = make_image.with_boot_told_first(rc)
                # Nothing else of init.rc changes, and a second pass changes nothing.
                self.assertEqual(make_image.rc_sections(made), [before[0], told, *before[1:]])
                self.assertEqual(make_image.with_boot_told_first(made), made)

                def problems(text, channeld=""):
                    files = {make_image.INIT_RC: text.encode(), make_image.CHANNELD_RC: channeld.encode()}
                    return make_image.boot_told_problems(list(files), files.__getitem__)

                self.assertEqual(problems(made), [])
                self.assertIn("first of all", problems(rc)[0])
                late = rc + "\non property:sys.boot_completed=1\n    setprop vendor.dsa.boot_completed 1\n"
                self.assertIn("first of all", problems(late)[0])
                self.assertIn("said before", problems(made, "    setprop vendor.dsa.boot_completed 1\n")[0])
        for daemon in (True, False):
            with self.subTest(daemon=daemon), tempfile.TemporaryDirectory() as tmp:
                extra = {make_image.INIT_RC: ArmTranslationImageTests.ANDROID_17_INIT_RC + self.BOOTED_17}
                with self._modify(Path(tmp), channeld=daemon, extra=extra) as archive:
                    names = archive.namelist()
                    sections = make_image.rc_sections(archive.read(make_image.INIT_RC).decode())
                    self.assertEqual(told in sections, daemon)
                    if daemon:
                        self.assertEqual(make_image.boot_told_problems(names, archive.read), [])

    def test_nfr1_apps_a_desktop_has_no_use_for_are_removed_and_the_ones_apps_need_are_kept(self):
        removed = ["Dialer", "Stk", "BasicDreams", "LiveWallpapersPicker", "QuickSearchBox",
                   "Calendar", "Gallery2", "Music"]
        kept = [
            "SYSTEM/app/webview/webview.apk",
            "SYSTEM/priv-app/ContactsProvider/ContactsProvider.apk",
            "SYSTEM/priv-app/CalendarProvider/CalendarProvider.apk",
            "SYSTEM/priv-app/DownloadProvider/DownloadProvider.apk",
            "SYSTEM/priv-app/MusicFX/MusicFX.apk",
            "SYSTEM/priv-app/PackageInstaller/PackageInstaller.apk",
            "SYSTEM/priv-app/DocumentsUI/DocumentsUI.apk",
            "SYSTEM/app/PrintSpooler/PrintSpooler.apk",
            "SYSTEM/priv-app/Settings/Settings.apk",
            "SYSTEM/priv-app/Telecom/Telecom.apk",
            "PRODUCT/app/DeskClock/DeskClock.apk",
        ]
        for app in removed:
            self.assertIn(app, make_image.REMOVED_APPS)
        extra = {f"PRODUCT/app/{app}/{app}.apk": b"apk" for app in removed}
        extra.update({name: b"apk" for name in kept})
        # Settings.apk is opened to edit its sound screen, and DocumentsUI.apk to edit its
        # list's room, so each has to be an APK.
        extra["SYSTEM/priv-app/Settings/Settings.apk"] = SettingsWithoutBluetoothTests.apk({})
        extra["SYSTEM/priv-app/DocumentsUI/DocumentsUI.apk"] = SettingsWithoutBluetoothTests.apk({})
        extra["META/apkcerts.txt"] = "".join(
            f'name="{Path(name).name}" certificate="c.x509.pem" private_key="c.pk8"\n'
            for name in list(extra) if name.endswith(".apk")
        )
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp), extra=extra) as archive:
            names = archive.namelist()
            certs = archive.read("META/apkcerts.txt").decode()
            for app in removed:
                self.assertNotIn(f"PRODUCT/app/{app}/{app}.apk", names)
                self.assertNotIn(f'name="{app}.apk"', certs)
            for name in kept:
                self.assertIn(name, names)
                self.assertIn(f'name="{Path(name).name}"', certs)
        for needed in ["webview", "ContactsProvider", "PackageInstaller", "PermissionController",
                       "DocumentsUI", "PrintSpooler", "Settings", "Provision", "Telecom",
                       "TelephonyProvider", "CarrierConfig", "DeskClock", "CalendarProvider",
                       "DownloadProvider", "MusicFX"]:
            self.assertNotIn(needed, make_image.REMOVED_APPS)

    def test_nfr1_the_phone_process_is_not_where_android_looks_for_apps(self):
        # com.android.phone is persistent, so it runs wherever its package exists, with the
        # telephony feature or without. The image has the package only where a boot with the
        # computer's SIM lays it over the system. Telecom and the telephony provider stay.
        for name in ["SYSTEM/priv-app/TeleService/TeleService.apk",
                     "SYSTEM/priv-app/TeleService/oat/x86_64/TeleService.odex"]:
            self.assertIsNotNone(make_image.cellular_app_member(name))
            self.assertFalse(make_image.PARTITION_APK.fullmatch(make_image.cellular_app_member(name)))
        self.assertIsNone(make_image.cellular_app_member("SYSTEM/priv-app/Telecom/Telecom.apk"))
        self.assertIsNone(make_image.cellular_app_member("SYSTEM/priv-app/TelephonyProvider/TelephonyProvider.apk"))
        self.assertFalse(make_image.removed("SYSTEM/priv-app/Telecom/Telecom.apk"))
        self.assertFalse(make_image.removed("SYSTEM/priv-app/TelephonyProvider/TelephonyProvider.apk"))
        features = (Path(__file__).parent / "unavailable-features.xml").read_text()
        self.assertIn('<unavailable-feature name="android.hardware.telephony" />', features)

    def test_nfr1_no_persistent_app_is_left_in_the_phone_process_without_its_permissions(self):
        # The opportunistic network service shares the phone's user ID and process and is
        # persistent, but the network permissions it uses come from TeleService's manifest.
        # Without TeleService it crash-looped at boot until the rescue party rebooted Android,
        # and with the one SIM of a computer it has nothing to choose.
        self.assertIn("ONS", make_image.REMOVED_APPS)
        self.assertTrue(make_image.removed("SYSTEM/priv-app/ONS/ONS.apk"))
        self.assertTrue(make_image.removed("SYSTEM/priv-app/ONS/oat/x86_64/ONS.odex"))
        self.assertFalse(make_image.removed("SYSTEM/priv-app/CarrierConfig/CarrierConfig.apk"))
        self.assertFalse(make_image.removed("SYSTEM/priv-app/TelephonyProvider/TelephonyProvider.apk"))

SETTINGS_NS = "http://schemas.android.com/apk/res-auto"
ANDROID_NS = "http://schemas.android.com/apk/res/android"
MEDIA_OUTPUT = "com.android.settings.sound.MediaOutputPreferenceController"
REMOTE_VOLUME = "com.android.settings.notification.RemoteVolumeGroupController"


def compiled_xml(root, utf8=True):
    """Compiles an element tree, (tag, [(namespace, name, value)], [children]), the way aapt2
    lays it out: a string pool, a namespace, then a start and an end chunk per element."""
    strings = []

    def index(text):
        if text not in strings:
            strings.append(text)
        return strings.index(text)

    def collect(node):
        tag, attributes, children = node
        index(tag)
        for namespace, name, value in attributes:
            index(namespace)
            index(name)
            index(value)
        for child in children:
            collect(child)

    index("settings")
    index(SETTINGS_NS)
    collect(root)

    data = b""
    offsets = []
    for text in strings:
        offsets.append(len(data))
        if utf8:
            encoded = text.encode("utf-8")
            data += bytes([len(text), len(encoded)]) + encoded + b"\0"
        else:
            data += struct.pack("<H", len(text)) + text.encode("utf-16-le") + b"\0\0"
    data += b"\0" * (-len(data) % 4)
    strings_start = 28 + 4 * len(strings)
    pool = struct.pack("<HHIIIIII", 0x0001, 28, strings_start + len(data), len(strings), 0,
                       0x100 if utf8 else 0, strings_start, 0)
    pool += b"".join(struct.pack("<I", offset) for offset in offsets) + data

    def node(chunk_type, body):
        return struct.pack("<HHIII", chunk_type, 16, 16 + len(body), 1, 0xFFFFFFFF) + body

    def element(item):
        tag, attributes, children = item
        body = struct.pack("<IIHHHHHH", 0xFFFFFFFF, index(tag), 20, 20, len(attributes), 0, 0, 0)
        for namespace, name, value in attributes:
            body += struct.pack("<IIIHBBI", index(namespace), index(name), index(value), 8, 0, 0x03,
                                index(value))
        end = node(0x0103, struct.pack("<II", 0xFFFFFFFF, index(tag)))
        return node(0x0102, body) + b"".join(element(child) for child in children) + end

    namespace = struct.pack("<II", index("settings"), index(SETTINGS_NS))
    tree = pool + node(0x0100, namespace) + element(root) + node(0x0101, namespace)
    return struct.pack("<HHI", 0x0003, 8, 8 + len(tree)) + tree


def elements(axml):
    """The (tag, key) of each element in compiled XML, in order."""
    strings = make_image.xml_strings(axml, 8)
    found = []
    offset = 8
    while offset < len(axml):
        chunk_type, header_size, size = struct.unpack_from("<HHI", axml, offset)
        if chunk_type == 0x0102:
            _, name, start, attribute_size, count = struct.unpack_from("<IIHHH", axml, offset + header_size)
            key = None
            for i in range(count):
                _, attribute, raw = struct.unpack_from(
                    "<III", axml, offset + header_size + start + i * attribute_size)
                if strings[attribute] == "key":
                    key = strings[raw]
            found.append((strings[name], key))
        offset += size
    return found


def preference(tag, key, controller=None, children=()):
    attributes = [(ANDROID_NS, "key", key)]
    if controller:
        attributes.append((SETTINGS_NS, "controller", controller))
    return (tag, attributes, list(children))


# The parts of Android 16's sound screen that matter here: the remote volume category, with
# a child to show the whole subtree goes, and the media output switcher among the sliders it
# shares a category with.
SOUND_SCREEN = preference("PreferenceScreen", "sound_settings", children=[
    preference("PreferenceCategory", "remote_media_group", REMOTE_VOLUME, children=[
        preference("Preference", "remote_session"),
    ]),
    preference("UntitledPreferenceCategory", "volume_controls_category", children=[
        preference("Preference", "media_output", MEDIA_OUTPUT),
        preference("VolumeSliderPreference", "media_volume",
                   "com.android.settings.sound.MediaVolumePreferenceController"),
    ]),
    preference("Preference", "alarm_ringtone"),
])


class SettingsWithoutBluetoothTests(unittest.TestCase):
    @staticmethod
    def apk(files):
        out = io.BytesIO()
        entries = [("AndroidManifest.xml", b"manifest", zipfile.ZIP_DEFLATED),
                   ("resources.arsc", b"table", zipfile.ZIP_STORED),
                   ("classes.dex", b"dex", zipfile.ZIP_DEFLATED)]
        entries += [(name, data, zipfile.ZIP_DEFLATED) for name, data in files.items()]
        with zipfile.ZipFile(out, "w") as archive:
            for name, data, compression in entries:
                # A fixed time, so the same files make the same bytes.
                info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
                info.compress_type = compression
                archive.writestr(info, data)
        return out.getvalue()

    def modified_settings(self, files):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM_EXT/priv-app/Settings/Settings.apk", self.apk(files))
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                return archive.read("SYSTEM_EXT/priv-app/Settings/Settings.apk")

    def test_fr1_the_sound_screen_opens_without_the_bluetooth_service(self):
        # Without Bluetooth, LocalMediaManager has no InfoMediaManager, and these two
        # controllers call it when the screen opens: Settings died with a
        # NullPointerException in MediaOutputPreferenceController.onStart.
        self.assertEqual(
            make_image.SETTINGS_CONTROLLERS_WITHOUT_BLUETOOTH["res/xml/sound_settings.xml"],
            [MEDIA_OUTPUT, REMOTE_VOLUME],
        )
        apk = self.modified_settings({"res/xml/sound_settings.xml": compiled_xml(SOUND_SCREEN)})
        with zipfile.ZipFile(io.BytesIO(apk)) as archive:
            screen = archive.read("res/xml/sound_settings.xml")
            infos = {info.filename: info for info in archive.infolist()}
            self.assertEqual(archive.read("classes.dex"), b"dex")
        self.assertEqual(elements(screen), [
            ("PreferenceScreen", "sound_settings"),
            ("UntitledPreferenceCategory", "volume_controls_category"),
            ("VolumeSliderPreference", "media_volume"),
            ("Preference", "alarm_ringtone"),
        ])
        self.assertEqual(struct.unpack_from("<I", screen, 4)[0], len(screen))
        # Signing aligns stored entries again, but only if they are still stored.
        self.assertEqual(infos["resources.arsc"].compress_type, zipfile.ZIP_STORED)
        self.assertEqual(infos["res/xml/sound_settings.xml"].compress_type, zipfile.ZIP_DEFLATED)

    def test_fr1_the_controllers_are_found_in_a_utf16_string_pool(self):
        edited, removed = make_image.remove_xml_elements(
            compiled_xml(SOUND_SCREEN, utf8=False), "controller", {MEDIA_OUTPUT, REMOTE_VOLUME})
        self.assertEqual(sorted(removed), sorted([MEDIA_OUTPUT, REMOTE_VOLUME]))
        self.assertNotIn(("Preference", "media_output"), elements(edited))
        self.assertNotIn(("Preference", "remote_session"), elements(edited))
        self.assertIn(("VolumeSliderPreference", "media_volume"), elements(edited))

    def test_fr1_a_settings_build_without_those_preferences_is_left_as_it_is(self):
        screen = preference("PreferenceScreen", "sound_settings", children=[
            preference("Preference", "alarm_ringtone"),
        ])
        files = {"res/xml/sound_settings.xml": compiled_xml(screen)}
        apk = self.apk(files)
        self.assertEqual(make_image.edit_settings_apk(apk, "Settings.apk"), apk)
        self.assertEqual(self.modified_settings({}), self.apk({}))

    def test_fr26_settings_keeps_its_bluetooth_screens_with_the_bluetooth_hal(self):
        # With DSA's Bluetooth HAL the Bluetooth service runs, so the controllers that crashed
        # Settings without it stay; without the HAL they still go.
        settings = self.apk({"res/xml/sound_settings.xml": compiled_xml(SOUND_SCREEN)})
        controllers = set(make_image.SETTINGS_CONTROLLERS_WITHOUT_BLUETOOTH["res/xml/sound_settings.xml"])
        for bluetooth, kept in [(True, True), (False, False)]:
            with self.subTest(bluetooth=bluetooth):
                edited = make_image.edit_settings_apk(settings, "Settings.apk", bluetooth=bluetooth)
                with zipfile.ZipFile(io.BytesIO(edited)) as apk:
                    xml = apk.read("res/xml/sound_settings.xml")
                _, left = make_image.remove_xml_elements(xml, "controller", controllers)
                self.assertEqual(bool(left), kept)

    def test_fr26_check_image_takes_settings_with_its_bluetooth_screens(self):
        # The images carry the Bluetooth HAL, so Settings' Bluetooth screens are no fault.
        check_script = Path(__file__).with_name("check-image.py")
        settings = self.apk({"res/xml/sound_settings.xml": compiled_xml(SOUND_SCREEN)})
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                archive.writestr("SYSTEM_EXT/priv-app/Settings/Settings.apk", settings)
            output = subprocess.run(
                [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                capture_output=True,
                text=True,
            ).stdout
        self.assertNotIn("crash Settings", output)
        self.assertNotIn(MEDIA_OUTPUT, output)

    def test_nfr1_check_image_rejects_an_image_that_starts_androids_advertising_apps(self):
        check_script = Path(__file__).with_name("check-image.py")
        config = (Path(__file__).parent / "unused-apps.xml").read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            outputs = []
            for text in [None, config]:
                with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                    archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                    archive.writestr("META/apkcerts.txt", "")
                    if text:
                        archive.writestr(make_image.UNUSED_APPS, text)
                outputs.append(subprocess.run(
                    [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                    capture_output=True,
                    text=True,
                ).stdout)
        for receiver in ["OnDevicePersonalizationBroadcastReceiver", "FederatedComputeBroadcastReceiver"]:
            self.assertIn(f"{receiver} is still on", outputs[0])
            self.assertNotIn(f"{receiver} is still on", outputs[1])

    def test_fr26_check_image_rejects_an_image_without_the_bluetooth_hal(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            outputs = []
            for rc in [None, "service vendor.dsa-bluetooth /vendor/bin/hw/dsa-bluetooth\n    class hal\n"]:
                with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                    archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                    archive.writestr("META/apkcerts.txt", "")
                    archive.writestr("VENDOR/etc/permissions/dsa-unavailable-features.xml",
                                     (Path(make_image.__file__).parent / "unavailable-features.xml").read_bytes())
                    if rc is not None:
                        archive.writestr("VENDOR/bin/hw/dsa-bluetooth", b"\x7fELF")
                        archive.writestr("VENDOR/etc/init/dsa-bluetooth.rc", rc)
                outputs.append(subprocess.run(
                    [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                    capture_output=True,
                    text=True,
                ).stdout)
        self.assertIn("VENDOR/bin/hw/dsa-bluetooth is missing from the image", outputs[0])
        self.assertIn("android.hardware.bluetooth is still withdrawn", outputs[0])
        # Started at boot, it would hold memory while no app uses Bluetooth.
        self.assertIn("would run while no app uses Bluetooth", outputs[1])

    def test_fr26_check_image_rejects_a_bluetooth_hal_without_its_bond_folder(self):
        # The HAL keeps what names the keys it paired the stack with in a folder of its own; an
        # image without the folder, its label or its rules would have it forget them whenever it
        # stops, and the stack would be paired again.
        check_script = Path(__file__).with_name("check-image.py")
        policy = (Path(make_image.__file__).parent / "sepolicy/bluetooth.cil").read_text()
        rc = (Path(make_image.__file__).parents[1] / "bluetooth/dsa-bluetooth.rc").read_text()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            outputs = []
            for whole in [False, True]:
                with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                    archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                    archive.writestr("META/apkcerts.txt", "")
                    archive.writestr("VENDOR/bin/hw/dsa-bluetooth", bluetooth_hal("x86_64"))
                    archive.writestr("VENDOR/etc/init/dsa-bluetooth.rc",
                                     rc if whole else rc.replace(make_image.BLUETOOTH_DATA_MKDIR + "\n", ""))
                    archive.writestr("VENDOR/etc/selinux/vendor_file_contexts",
                                     make_image.BLUETOOTH_DATA_CONTEXT + "\n" if whole else "")
                    archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", policy if whole else "(type init)\n")
                outputs.append(subprocess.run(
                    [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                    capture_output=True,
                    text=True,
                ).stdout)
        self.assertIn("dsa-bluetooth.rc does not make /data/vendor/dsa_bluetooth", outputs[0])
        self.assertIn("vendor_file_contexts lacks \"/data/vendor/dsa_bluetooth", outputs[0])
        self.assertIn("does not let the Bluetooth HAL keep its file", outputs[0])
        for problem in ["does not make /data/vendor/dsa_bluetooth", "lacks \"/data/vendor/dsa_bluetooth",
                        "does not let the Bluetooth HAL keep its file"]:
            self.assertNotIn(problem, outputs[1])

    def test_fr1_compiled_xml_that_is_not_xml_is_refused(self):
        with self.assertRaises(ValueError):
            make_image.remove_xml_elements(b"\x02\x00\x0c\x00" + b"\0" * 8, "controller", {MEDIA_OUTPUT})

    def test_fr1_the_connected_devices_screen_opens_without_the_bluetooth_adapter(self):
        # Settings died opening Connected devices: isAudioSharingSupported called
        # isLeAudioBroadcastSourceSupported on the null default adapter.
        self.assertEqual(make_image.SETTINGS_CODE_WITHOUT_BLUETOOTH[AUDIO_SHARING_SUPPORTED],
                         ("return false", None))
        dex = settings_dex()
        apk = self.modified_settings({"classes2.dex": dex})
        with zipfile.ZipFile(io.BytesIO(apk)) as archive:
            edited = archive.read("classes2.dex")
        code = dex_code(edited, AUDIO_SHARING_SUPPORTED)
        # const/4 v0, 0; return v0, then the call and its move-result as no-ops.
        self.assertEqual(code[:8], bytes.fromhex("12000f0000000000"))
        self.assertEqual(code[8:], dex_code(dex, AUDIO_SHARING_SUPPORTED)[8:])
        self.assert_dex_is_sealed(edited)
        self.assertEqual(make_image.edit_dex(edited, make_image.SETTINGS_CODE_WITHOUT_BLUETOOTH)[1], [])

    def test_fr1_the_accessibility_screen_opens_without_the_bluetooth_adapter(self):
        # The hearing aid controller cannot be made without Bluetooth, so the fragment's
        # use() returns null and onAttach called setFragmentManager on it.
        self.assertEqual(
            make_image.SETTINGS_CONTROLLERS_WITHOUT_BLUETOOTH["res/xml/accessibility_settings.xml"],
            [HEARING_AID],
        )
        self.assertEqual(make_image.SETTINGS_CODE_WITHOUT_BLUETOOTH[ACCESSIBILITY_ON_ATTACH],
                         ("skip call", SET_FRAGMENT_MANAGER))
        dex = settings_dex()
        apk = self.modified_settings({
            "classes3.dex": dex,
            "res/xml/accessibility_settings.xml": compiled_xml(ACCESSIBILITY_SCREEN),
        })
        with zipfile.ZipFile(io.BytesIO(apk)) as archive:
            edited = archive.read("classes3.dex")
            screen = archive.read("res/xml/accessibility_settings.xml")
        original = dex_code(dex, ACCESSIBILITY_ON_ATTACH)
        code = dex_code(edited, ACCESSIBILITY_ON_ATTACH)
        # Only the setFragmentManager call (three code units, from unit 13) is gone.
        self.assertEqual(code[:26], original[:26])
        self.assertEqual(code[26:32], bytes(6))
        self.assertEqual(code[32:], original[32:])
        self.assert_dex_is_sealed(edited)
        self.assertEqual(elements(screen), [
            ("PreferenceScreen", "accessibility_settings_screen"),
            ("PreferenceCategory", "audio_category"),
            ("Preference", "flash_notifications_preference_accessibility"),
        ])

    def test_fr1_the_connected_devices_screen_opens_without_saved_bluetooth_devices(self):
        # Settings died opening Connected devices: the previously connected devices list
        # asked the null default adapter isEnabled() in SavedBluetoothDeviceUpdater.forceUpdate,
        # from PreviouslyConnectedDevicePreferenceController.displayPreference. Its category goes,
        # and with it the controller, so the fragment's use() returns null and onAttach must not
        # call init on it.
        self.assertIn(
            PREVIOUSLY_CONNECTED,
            make_image.SETTINGS_CONTROLLERS_WITHOUT_BLUETOOTH["res/xml/connected_devices.xml"],
        )
        self.assertIn(("skip call", PREVIOUSLY_CONNECTED_INIT),
                      make_image.SETTINGS_CODE_WITHOUT_BLUETOOTH[CONNECTED_DEVICES_ON_ATTACH])
        dex = connected_devices_dex()
        apk = self.modified_settings({
            "classes2.dex": dex,
            "res/xml/connected_devices.xml": compiled_xml(CONNECTED_DEVICES_SCREEN),
        })
        with zipfile.ZipFile(io.BytesIO(apk)) as archive:
            edited = archive.read("classes2.dex")
            screen = archive.read("res/xml/connected_devices.xml")
        original = dex_code(dex, CONNECTED_DEVICES_ON_ATTACH)
        code = dex_code(edited, CONNECTED_DEVICES_ON_ATTACH)
        # Only the init call (three code units, from unit 11) is gone; use() and its cast stay.
        self.assertEqual(code[:22], original[:22])
        self.assertEqual(code[22:28], bytes(6))
        self.assertEqual(code[28:], original[28:])
        self.assert_dex_is_sealed(edited)
        self.assertEqual(make_image.edit_dex(edited, make_image.SETTINGS_CODE_WITHOUT_BLUETOOTH)[1], [])
        self.assertEqual(elements(screen), [
            ("PreferenceScreen", "connected_devices_screen"),
            ("PreferenceCategory", "connected_device_list"),
            ("UntitledPreferenceCategory", None),
            ("Preference", "connection_preferences"),
        ])

    def test_fr1_the_saved_and_hearing_devices_pages_open_without_bluetooth(self):
        # Search still opens both pages. The saved devices list calls the same forceUpdate on
        # the null adapter, and the available hearing devices list registers with the null
        # LocalBluetoothManager in onStart. Both go from their screens, and their fragments'
        # onAttach must not call init on the use() lookup that now returns null.
        for xml, controller, fragment, init in [
            ("res/xml/previously_connected_devices.xml", SAVED_DEVICES, SAVED_DEVICES_ON_ATTACH,
             SAVED_DEVICES_INIT),
            ("res/xml/accessibility_hearing_aids.xml", AVAILABLE_HEARING, HEARING_AIDS_ON_ATTACH,
             AVAILABLE_HEARING_INIT),
        ]:
            with self.subTest(xml=xml):
                self.assertIn(controller, make_image.SETTINGS_CONTROLLERS_WITHOUT_BLUETOOTH[xml])
                self.assertIn(("skip call", init), make_image.SETTINGS_CODE_WITHOUT_BLUETOOTH[fragment])
                dex = on_attach_dex(fragment, init)
                screen = preference("PreferenceScreen", "screen", children=[
                    preference("PreferenceCategory", "devices", controller),
                    preference("Preference", "stays"),
                ])
                apk = self.modified_settings({"classes.dex": dex, xml: compiled_xml(screen)})
                with zipfile.ZipFile(io.BytesIO(apk)) as archive:
                    edited = archive.read("classes.dex")
                    edited_screen = archive.read(xml)
                code = dex_code(edited, fragment)
                original = dex_code(dex, fragment)
                self.assertEqual(code[:22], original[:22])
                self.assertEqual(code[22:28], bytes(6))
                self.assertEqual(code[28:], original[28:])
                self.assert_dex_is_sealed(edited)
                self.assertEqual(elements(edited_screen),
                                 [("PreferenceScreen", "screen"), ("Preference", "stays")])

    def test_fr1_a_dex_edit_that_would_break_the_method_is_refused(self):
        dex = settings_dex()
        with self.assertRaises(ValueError):
            make_image.edit_dex(dex, {ACCESSIBILITY_ON_ATTACH: ("return false", None)})
        with self.assertRaises(ValueError):
            make_image.edit_dex(dex, {ACCESSIBILITY_ON_ATTACH: ("skip call", FRAGMENT_USE)})

    def test_fr26_settings_code_keeps_its_bluetooth_calls_with_the_bluetooth_hal(self):
        # The Bluetooth adapter is there, so the calls Settings made into it stay as they are.
        settings = self.apk({"classes2.dex": settings_dex()})
        edited = make_image.edit_settings_apk(settings, "Settings.apk", bluetooth=True)
        with zipfile.ZipFile(io.BytesIO(edited)) as apk:
            dex = apk.read("classes2.dex")
        _, left = make_image.edit_dex(dex, make_image.SETTINGS_CODE_WITHOUT_BLUETOOTH)
        self.assertIn(AUDIO_SHARING_SUPPORTED, left)
        self.assertIn(ACCESSIBILITY_ON_ATTACH, left)

    def assert_dex_is_sealed(self, dex):
        self.assertEqual(dex[12:32], hashlib.sha1(dex[32:]).digest())
        self.assertEqual(struct.unpack_from("<I", dex, 8)[0], zlib.adler32(dex[12:]))


HEARING_AID = "com.android.settings.accessibility.AccessibilityHearingAidPreferenceController"
AUDIO_SHARING_SUPPORTED = "Lcom/android/settingslib/bluetooth/BluetoothUtils;->isAudioSharingSupported"
ACCESSIBILITY_ON_ATTACH = "Lcom/android/settings/accessibility/AccessibilitySettings;->onAttach"
SET_FRAGMENT_MANAGER = ("Lcom/android/settings/accessibility/AccessibilityHearingAidPreferenceController;"
                        "->setFragmentManager")
FRAGMENT_USE = "Lcom/android/settings/dashboard/DashboardFragment;->use"

# The part of Android 16's accessibility screen that matters here: the hearing devices entry,
# beside a preference in its category that stays.
ACCESSIBILITY_SCREEN = preference("PreferenceScreen", "accessibility_settings_screen", children=[
    preference("PreferenceCategory", "audio_category", children=[
        preference("Preference", "flash_notifications_preference_accessibility",
                   "com.android.settings.accessibility.FlashNotificationsPreferenceController"),
        preference("Preference", "hearing_aid_preference", HEARING_AID),
    ]),
])


PREVIOUSLY_CONNECTED = "com.android.settings.connecteddevice.PreviouslyConnectedDevicePreferenceController"
PREVIOUSLY_CONNECTED_INIT = ("Lcom/android/settings/connecteddevice/PreviouslyConnectedDevicePreferenceController;"
                             "->init")
CONNECTED_DEVICES_ON_ATTACH = ("Lcom/android/settings/connecteddevice/ConnectedDeviceDashboardFragment;"
                               "->onAttach")

# The part of Android 16's connected devices screen that matters here: the previously
# connected devices category with its "see all" entry, between entries that stay.
CONNECTED_DEVICES_SCREEN = preference("PreferenceScreen", "connected_devices_screen", children=[
    preference("PreferenceCategory", "connected_device_list",
               "com.android.settings.connecteddevice.ConnectedDeviceGroupController"),
    preference("PreferenceCategory", "previously_connected_devices", PREVIOUSLY_CONNECTED, children=[
        preference("Preference", "previously_connected_devices_see_all"),
    ]),
    ("UntitledPreferenceCategory", [], [
        preference("Preference", "connection_preferences",
                   "com.android.settings.connecteddevice.AdvancedConnectedDeviceController"),
    ]),
])


def uleb128(value):
    out = b""
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out += bytes([byte | 0x80])
        else:
            return out + bytes([byte])


def dex_file(methods, code, fields=()):
    """A dex file with the methods [(class, name, shorty)] and fields [(class, name, type)] it
    refers to, and the code {method index: (registers, instructions)} of those it defines,
    laid out as d8 lays it out: the header, the id tables, then the data."""
    strings, types, protos = [], [], []

    def string(text):
        if text not in strings:
            strings.append(text)
        return strings.index(text)

    def type_(descriptor):
        string(descriptor)
        if descriptor not in types:
            types.append(descriptor)
        return types.index(descriptor)

    def proto(shorty):
        string(shorty)
        type_(shorty[0])
        if shorty not in protos:
            protos.append(shorty)
        return protos.index(shorty)

    method_ids = [(type_(cls), proto(shorty), string(name)) for cls, name, shorty in methods]
    field_ids = [(type_(cls), type_(kind), string(name)) for cls, name, kind in fields]
    classes = {}
    for index in sorted(code):
        classes.setdefault(method_ids[index][0], []).append(index)

    string_off = 0x70
    type_off = string_off + 4 * len(strings)
    proto_off = type_off + 4 * len(types)
    field_off = proto_off + 12 * len(protos)
    method_off = field_off + 8 * len(field_ids)
    class_off = method_off + 8 * len(method_ids)
    data_off = class_off + 32 * len(classes)

    data = b""
    string_data = []
    for text in strings:
        string_data.append(data_off + len(data))
        data += uleb128(len(text)) + text.encode() + b"\0"
    data += b"\0" * (-len(data) % 4)
    code_offs = {}
    for index, (registers, instructions) in sorted(code.items()):
        code_offs[index] = data_off + len(data)
        data += struct.pack("<HHHHII", registers, 0, 2, 0, 0, len(instructions) // 2) + instructions
        data += b"\0" * (-len(data) % 4)
    class_data = {}
    for cls, indices in classes.items():
        class_data[cls] = data_off + len(data)
        data += uleb128(0) + uleb128(0) + uleb128(len(indices)) + uleb128(0)
        previous = 0
        for index in indices:
            data += uleb128(index - previous) + uleb128(0x9) + uleb128(code_offs[index])
            previous = index

    tables = b"".join(struct.pack("<I", offset) for offset in string_data)
    tables += b"".join(struct.pack("<I", strings.index(t)) for t in types)
    tables += b"".join(struct.pack("<III", strings.index(s), types.index(s[0]), 0) for s in protos)
    tables += b"".join(struct.pack("<HHI", *ids) for ids in field_ids)
    tables += b"".join(struct.pack("<HHI", *ids) for ids in method_ids)
    tables += b"".join(struct.pack("<8I", cls, 1, 0xFFFFFFFF, 0, 0xFFFFFFFF, 0, class_data[cls], 0)
                       for cls in classes)
    size = data_off + len(data)
    header = struct.pack("<8sI20s20I", b"dex\n035\0", 0, bytes(20), size, 0x70, 0x12345678, 0, 0, 0,
                         len(strings), string_off, len(types), type_off, len(protos), proto_off,
                         len(field_ids), field_off, len(method_ids), method_off, len(classes), class_off,
                         len(data), data_off)
    dex = bytearray(header + tables + data)
    dex[12:32] = hashlib.sha1(bytes(dex[32:])).digest()
    dex[8:12] = struct.pack("<I", zlib.adler32(bytes(dex[12:])))
    return bytes(dex)


def settings_dex():
    """The two methods of Android 16's Settings.apk that dereference the missing adapter, as
    d8 compiled them, cut down to the instructions that matter."""
    methods = [
        ("Lcom/android/settingslib/bluetooth/BluetoothUtils;", "isAudioSharingSupported", "Z"),
        ("Landroid/bluetooth/BluetoothAdapter;", "getDefaultAdapter", "L"),
        ("Landroid/bluetooth/BluetoothAdapter;", "isLeAudioBroadcastSourceSupported", "I"),
        ("Lcom/android/settings/accessibility/AccessibilitySettings;", "onAttach", "VL"),
        ("Lcom/android/settings/dashboard/DashboardFragment;", "onAttach", "VL"),
        ("Lcom/android/settings/dashboard/DashboardFragment;", "use", "LL"),
        ("Landroidx/fragment/app/Fragment;", "getFragmentManager", "L"),
        ("Lcom/android/settings/accessibility/AccessibilityHearingAidPreferenceController;",
         "setFragmentManager", "VL"),
    ]
    audio_sharing_supported = bytes.fromhex(
        "71000100 0000"  # invoke-static {}, BluetoothAdapter.getDefaultAdapter
        "0c00"  # move-result-object v0
        "1201"  # const/4 v1, 0
        "6e100200 0000"  # invoke-virtual {v0}, isLeAudioBroadcastSourceSupported
        "0a02"  # move-result v2
        "0f02"  # return v2
    )
    on_attach = bytes.fromhex(
        "6f200400 1000"  # invoke-super {v0, v1}, DashboardFragment.onAttach
        "1c010000"  # const-class v1, AccessibilityHearingAidPreferenceController
        "6e200500 1000"  # invoke-virtual {v0, v1}, use
        "0c01"  # move-result-object v1
        "6e100600 0000"  # invoke-virtual {v0}, getFragmentManager
        "0c00"  # move-result-object v0
        "6e200700 0100"  # invoke-virtual {v1, v0}, setFragmentManager
        "0e00"  # return-void
    )
    return dex_file(methods, {0: (3, audio_sharing_supported), 3: (2, on_attach)})


SAVED_DEVICES = "com.android.settings.connecteddevice.SavedDeviceGroupController"
SAVED_DEVICES_INIT = "Lcom/android/settings/connecteddevice/SavedDeviceGroupController;->init"
SAVED_DEVICES_ON_ATTACH = ("Lcom/android/settings/connecteddevice/PreviouslyConnectedDeviceDashboardFragment;"
                           "->onAttach")
AVAILABLE_HEARING = "com.android.settings.accessibility.AvailableHearingDevicePreferenceController"
AVAILABLE_HEARING_INIT = ("Lcom/android/settings/accessibility/AvailableHearingDevicePreferenceController;"
                          "->init")
HEARING_AIDS_ON_ATTACH = "Lcom/android/settings/accessibility/AccessibilityHearingAidsFragment;->onAttach"


def on_attach_dex(fragment, init):
    """A fragment's onAttach in Android 16's Settings.apk as d8 compiled it, cut down to the
    use(Controller.class).init(this) call that reaches a controller."""
    cls, name = fragment.split("->")
    init_cls, init_name = init.split("->")
    methods = [
        (cls, name, "VL"),
        ("Lcom/android/settings/dashboard/DashboardFragment;", "onAttach", "VL"),
        ("Lcom/android/settings/dashboard/DashboardFragment;", "use", "LL"),
        (init_cls, init_name, "VL"),
    ]
    on_attach = bytes.fromhex(
        "6f200100 1000"  # invoke-super {v0, v1}, DashboardFragment.onAttach
        "1c010000"  # const-class v1, the controller
        "6e200200 1000"  # invoke-virtual {v0, v1}, use
        "0c01"  # move-result-object v1
        "1f010000"  # check-cast v1, the controller
        "6e200300 0100"  # invoke-virtual {v1, v0}, init
        "0e00"  # return-void
    )
    return dex_file(methods, {0: (2, on_attach)})


def connected_devices_dex():
    """ConnectedDeviceDashboardFragment.onAttach, cut down to the call that reaches the
    previously connected devices controller."""
    return on_attach_dex(CONNECTED_DEVICES_ON_ATTACH, PREVIOUSLY_CONNECTED_INIT)


def dex_code(dex, method):
    """The instructions of a method a dex file defines."""
    defined, _ = make_image.dex_methods(dex)
    (code_off, _), = defined[method]
    count = struct.unpack_from("<I", dex, code_off + 12)[0]
    return dex[code_off + 16:code_off + 16 + 2 * count]


EMERGENCY_GESTURE_SHOWN = "config_show_emergency_gesture_settings"
SCREEN_LOCK_SHOWN = "config_show_unlock_set_or_change"
EMERGENCY_UTILS = "Lcom/android/settingslib/emergencynumber/EmergencyNumberUtils;"
EMERGENCY_GESTURE_ENABLED = EMERGENCY_UTILS + "->getEmergencyGestureEnabled"
EMERGENCY_SOUND_ENABLED = EMERGENCY_UTILS + "->getEmergencyGestureSoundEnabled"
EMERGENCY_NUMBER_ON_START = ("Lcom/android/settings/emergency/EmergencyGestureNumberOverridePreferenceController;"
                             "->onStart")
BRIGHTNESS_CLICK = "Lcom/android/settings/display/BrightnessLevelPreferenceController;->handlePreferenceTreeClick"
BRIGHTNESS_PREFERENCE_CLICK = "Lcom/android/settings/display/BrightnessLevelPreference;->onPreferenceClick"
OLD_BRIGHTNESS_CLICK = "Lcom/android/settings/BrightnessPreference;->onClick"


def removed_apps_dex(android=17):
    """The methods of Settings.apk that call into EmergencyInfo and SystemUI, as the published
    builds compiled them (Android 16 starts the brightness dialog for a result, Android 17 as
    the system user), cut down to the instructions that matter."""
    methods = [
        (EMERGENCY_UTILS, "getEmergencyGestureEnabled", "Z"),
        (EMERGENCY_UTILS, "getEmergencyGestureSoundEnabled", "Z"),
        ("Landroid/content/Context;", "getContentResolver", "L"),
        ("Landroid/content/ContentResolver;", "call", "LLLLL"),
        ("Landroid/os/Bundle;", "getInt", "ILI"),
        ("Lcom/android/settings/emergency/EmergencyGestureNumberOverridePreferenceController;", "onStart", "V"),
        ("Landroid/content/ContentResolver;", "registerContentObserver", "VLZL"),
        ("Lcom/android/settings/display/BrightnessLevelPreferenceController;", "handlePreferenceTreeClick", "ZL"),
        ("Lcom/android/settings/display/BrightnessLevelPreference;", "onPreferenceClick", "ZL"),
        ("Lcom/android/settings/BrightnessPreference;", "onClick", "V"),
        ("Landroid/content/Context;", "startActivityAsUser", "VLLL"),
        ("Landroid/content/Context;", "startActivityForResult", "VLLIL"),
    ]
    enabled = bytes.fromhex(
        "6e100200 0300"  # invoke-virtual {v3}, Context.getContentResolver
        "0c00"  # move-result-object v0
        "6e520300 0321"  # invoke-virtual {v0, v1, v2, v3, v3}, ContentResolver.call
        "0c00"  # move-result-object v0
        "6e300400 1002"  # invoke-virtual {v0, v1, v2}, Bundle.getInt
        "0a00"  # move-result v0
        "0f00"  # return v0
    )
    on_start = bytes.fromhex(
        "6e100200 0100"  # invoke-virtual {v1}, Context.getContentResolver
        "0c00"  # move-result-object v0
        "6e400600 1032"  # invoke-virtual {v0, v1, v2, v3}, registerContentObserver
        "0e00"  # return-void
    )
    start = ("6e400a00 5420"  # invoke-virtual {v0, v5, v4, v2}, Context.startActivityAsUser
             if android >= 17 else
             "6e520b00 7610")  # invoke-virtual {v0, v1, v6, v7, v2}, Context.startActivityForResult
    click = bytes.fromhex(
        start
        + "1210"  # const/4 v0, 1
        "0f00"  # return v0
    )
    old_click = bytes.fromhex(
        "6e300a00 0201"  # invoke-virtual {v2, v0, v1}, Context.startActivityAsUser
        "0e00"  # return-void
    )
    return dex_file(methods, {0: (4, enabled), 1: (4, enabled), 5: (4, on_start), 7: (8, click), 8: (8, click),
                              9: (3, old_click)})


class SettingsWithoutRemovedAppsTests(unittest.TestCase):
    """Settings code that calls into an app the image leaves out, and ended Settings there."""

    def edited(self, android):
        apk = SettingsWithoutBluetoothTests.apk({"classes2.dex": removed_apps_dex(android)})
        edited = make_image.edit_settings_apk(apk, "Settings.apk")
        # A second pass finds nothing left to edit.
        self.assertEqual(make_image.edit_settings_apk(edited, "Settings.apk"), edited)
        with zipfile.ZipFile(io.BytesIO(edited)) as archive:
            return archive.read("classes2.dex")

    def test_fr1_the_safety_and_emergency_page_opens_without_the_emergency_information_app(self):
        # Settings ended each time the page opened: its emergency gesture entry asked the
        # provider com.android.emergency.gesture for its summary, and EmergencyInfo, which
        # has that provider, is not in the image ("Unknown authority").
        self.assertIn("EmergencyInfo", make_image.UNNEEDED_APPS)
        self.assertEqual(make_image.SETTINGS_OVERLAY_BOOLEANS, {EMERGENCY_GESTURE_SHOWN: False})
        self.assertEqual(make_image.settings_overlay_map()[f"bool/{EMERGENCY_GESTURE_SHOWN}"],
                         f"bool/{EMERGENCY_GESTURE_SHOWN}")
        self.assertIn(f"bool/{EMERGENCY_GESTURE_SHOWN}", make_image.overlaid_resources("DsaSettingsOverlay.apk"))
        with tempfile.TemporaryDirectory() as tmp:
            make_image.settings_overlay_sources(Path(tmp))
            # Settings' own value is in its default configuration, so the overlay's is too.
            values = ET.fromstring((Path(tmp) / "res/values/dsa_config.xml").read_text())
            overlay_map = ET.fromstring((Path(tmp) / f"res/xml/{make_image.SETTINGS_OVERLAY_MAP}.xml").read_text())
        self.assertEqual([(item.get("name"), item.text) for item in values.findall("bool")],
                         [(EMERGENCY_GESTURE_SHOWN, "false")])
        self.assertIn((f"bool/{EMERGENCY_GESTURE_SHOWN}", f"@bool/{EMERGENCY_GESTURE_SHOWN}"),
                      [(item.get("target"), item.get("value")) for item in overlay_map.findall("item")])

    def test_fr36_settings_says_the_pc_sign_in_is_the_screen_lock(self):
        # The entry stays shown, and its summary names the PC's sign-in for every kind of lock.
        self.assertNotIn(SCREEN_LOCK_SHOWN, make_image.SETTINGS_OVERLAY_BOOLEANS)
        self.assertEqual(len(make_image.SETTINGS_LOCK_SUMMARY_TEXT), 14)
        for name in make_image.SETTINGS_LOCK_SUMMARIES:
            self.assertEqual(make_image.settings_overlay_map()[f"string/{name}"], f"string/{name}")
        with tempfile.TemporaryDirectory() as tmp:
            make_image.settings_overlay_sources(Path(tmp))
            for folder, text in make_image.SETTINGS_LOCK_SUMMARY_TEXT.items():
                values = ET.fromstring((Path(tmp) / f"res/{folder}/dsa_lock.xml").read_text(encoding="utf-8"))
                self.assertEqual([(item.get("name"), item.text.replace("\\'", "'"))
                                  for item in values.findall("string")],
                                 [(name, text) for name in make_image.SETTINGS_LOCK_SUMMARIES])
        self.assertEqual(make_image.SETTINGS_LOCK_SUMMARY_TEXT["values"], "Uses your PC sign-in")
        # Clicking it opens neither the lock chooser nor the lock's settings, and it has no gear.
        utils = "Lcom/android/settings/security/ScreenLockPreferenceDetailsUtils;"
        self.assertEqual(make_image.SETTINGS_CODE[utils + "->openChooseLockGenericFragment"], ("return false", None))
        self.assertEqual(make_image.SETTINGS_CODE[utils + "->shouldShowGearMenu"], ("return false", None))
        self.assertEqual(make_image.SETTINGS_CODE[utils + "->openScreenLockSettings"],
                         [("skip call", "Landroid/content/Context;->startActivity")])

    def test_fr1_an_overlay_for_a_settings_without_the_emergency_switch_is_not_built(self):
        # A Settings build that names the switch otherwise would keep the entry, and the crash.
        table = table_of([name for name in make_image.overlaid_resources("DsaSettingsOverlay.apk")
                          if name != f"bool/{EMERGENCY_GESTURE_SHOWN}"])
        self.assertEqual(make_image.missing_overlaid(make_image.overlaid_resources("DsaSettingsOverlay.apk"), table),
                         [f"bool/{EMERGENCY_GESTURE_SHOWN}"])

    def test_fr1_the_emergency_gesture_reads_as_off_without_asking_the_missing_provider(self):
        for android in (16, 17):
            dex = self.edited(android)
            for method in (EMERGENCY_GESTURE_ENABLED, EMERGENCY_SOUND_ENABLED):
                # const/4 v0, 0; return v0, with the first call and its move-result as no-ops.
                self.assertEqual(dex_code(dex, method)[:8], bytes.fromhex("12000f0000000000"), (android, method))
            # The page's observer of the provider is not registered; the rest of onStart stays.
            self.assertEqual(dex_code(dex, EMERGENCY_NUMBER_ON_START),
                             bytes.fromhex("6e10020001000c000000000000000e00"), android)
            self.assertEqual(dex[12:32], hashlib.sha1(dex[32:]).digest())
            self.assertEqual(struct.unpack_from("<I", dex, 8)[0], zlib.adler32(dex[12:]))

    def test_fr1_a_click_on_brightness_level_starts_no_dialog_of_the_missing_systemui(self):
        # Display's Brightness level row started SystemUI's dialog by name without asking
        # whether anything answers: ActivityNotFoundException, and Settings ended.
        self.assertIn("SystemUI", make_image.SHELL_APPS)
        for android in (16, 17):
            dex = self.edited(android)
            for method in (BRIGHTNESS_CLICK, BRIGHTNESS_PREFERENCE_CLICK):
                # The start is no-ops; the click still counts as handled.
                self.assertEqual(dex_code(dex, method), bytes.fromhex("00000000000012100f00"), (android, method))
            self.assertEqual(dex_code(dex, OLD_BRIGHTNESS_CLICK), bytes.fromhex("0000000000000e00"), android)

    def test_fr1_check_image_rejects_settings_code_that_calls_into_a_removed_app(self):
        check_script = Path(__file__).with_name("check-image.py")
        settings = SettingsWithoutBluetoothTests.apk({"classes2.dex": removed_apps_dex()})
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            outputs = []
            for apk in [settings, make_image.edit_settings_apk(settings, "Settings.apk")]:
                with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                    archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                    archive.writestr("META/apkcerts.txt", "")
                    archive.writestr("SYSTEM_EXT/priv-app/Settings/Settings.apk", apk)
                outputs.append(subprocess.run(
                    [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                    capture_output=True,
                    text=True,
                ).stdout)
        self.assertIn("calls into an app the image leaves out", outputs[0])
        for method in (EMERGENCY_GESTURE_ENABLED, EMERGENCY_SOUND_ENABLED, EMERGENCY_NUMBER_ON_START,
                       BRIGHTNESS_CLICK, BRIGHTNESS_PREFERENCE_CLICK, OLD_BRIGHTNESS_CLICK):
            self.assertIn(method, outputs[0])
        self.assertNotIn("calls into an app the image leaves out", outputs[1])

    def test_fr1_the_display_page_shows_no_brightness_rows(self):
        # The host owns the monitor's brightness: Brightness level changed nothing a user could
        # see (and a click on it ended Settings), adaptive brightness sets that same level,
        # and HDR brightness needs an HDR display. Their category goes whole, so no
        # "Brightness" title is left over nothing.
        self.assertEqual(make_image.SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS,
                         {DISPLAY_XML: ["category_brightness"]})
        for utf8 in (True, False):
            apk = SettingsWithoutBluetoothTests.apk({DISPLAY_XML: compiled_xml(DISPLAY_SCREEN, utf8)})
            edited = make_image.edit_settings_apk(apk, "Settings.apk")
            # A second pass finds nothing left to edit.
            self.assertEqual(make_image.edit_settings_apk(edited, "Settings.apk"), edited)
            with zipfile.ZipFile(io.BytesIO(edited)) as archive:
                screen = archive.read(DISPLAY_XML)
            self.assertEqual(elements(screen), [
                ("PreferenceScreen", "display_settings_screen"),
                ("PreferenceCategory", "category_lock_display"),
                ("com.android.settingslib.RestrictedPreference", "screen_timeout"),
            ], utf8)
            self.assertEqual(struct.unpack_from("<I", screen, 4)[0], len(screen))
            self.assertEqual(make_image.settings_brightness_problems(edited), [])
            self.assertEqual(make_image.settings_brightness_problems(apk),
                             [f"{DISPLAY_XML}: category_brightness"])

    def test_fr1_the_display_page_keeps_brightness_edits_together_with_the_others(self):
        # The brightness rows go from the page, and the code behind them still starts no
        # SystemUI dialog, in the same pass as every other Settings edit.
        apk = SettingsWithoutBluetoothTests.apk({DISPLAY_XML: compiled_xml(DISPLAY_SCREEN),
                                                 "classes2.dex": removed_apps_dex(17),
                                                 "res/xml/sound_settings.xml": compiled_xml(SOUND_SCREEN)})
        edited = make_image.edit_settings_apk(apk, "Settings.apk")
        self.assertEqual(make_image.edit_settings_apk(edited, "Settings.apk"), edited)
        self.assertEqual(make_image.settings_brightness_problems(edited), [])
        self.assertEqual(make_image.apk_edits_left(edited, code=make_image.SETTINGS_CODE_WITHOUT_REMOVED_APPS,
                                                   controllers=make_image.SETTINGS_CONTROLLERS_WITHOUT_BLUETOOTH),
                         [])
        with zipfile.ZipFile(io.BytesIO(edited)) as archive:
            dex = archive.read("classes2.dex")
        self.assertEqual(dex_code(dex, BRIGHTNESS_CLICK), bytes.fromhex("00000000000012100f00"))

    def test_nfr1_the_screen_goes_off_without_a_picture_of_the_whole_display(self):
        # Android 16's and 17's name of it. The framework overlay is built from these.
        name = "config_displayColorFadeDisabled"
        self.assertIs(make_image.FRAMEWORK_OVERLAY_BOOLEANS[name], True)
        self.assertIn(f"bool/{name}", make_image.framework_overlaid())

    def test_fr1_the_framework_overlay_says_the_device_has_no_adaptive_brightness(self):
        # Cuttlefish's overlay says it has; off, Settings counts its adaptive brightness pages
        # unavailable and the framework never reads the light sensor to set a level.
        self.assertEqual(make_image.ADAPTIVE_BRIGHTNESS, "config_automatic_brightness_available")
        self.assertIs(make_image.FRAMEWORK_OVERLAY_BOOLEANS[make_image.ADAPTIVE_BRIGHTNESS], False)
        self.assertIn(f"bool/{make_image.ADAPTIVE_BRIGHTNESS}", make_image.framework_overlaid())
        with tempfile.TemporaryDirectory() as tmp:
            make_image.framework_overlay_sources(Path(tmp))
            values = (Path(tmp) / "res/values/dsa.xml").read_text()
        self.assertIn(f'<bool name="{make_image.ADAPTIVE_BRIGHTNESS}">false</bool>', values)
        self.assertEqual(make_image.adaptive_brightness_overlay_problems(framework_overlay_table()), [])

    def test_fr1_check_image_rejects_a_display_page_that_still_shows_brightness(self):
        check_script = Path(__file__).with_name("check-image.py")
        settings = SettingsWithoutBluetoothTests.apk({DISPLAY_XML: compiled_xml(DISPLAY_SCREEN)})
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            outputs = []
            for apk in [settings, make_image.edit_settings_apk(settings, "Settings.apk"),
                        SettingsWithoutBluetoothTests.apk({})]:
                with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                    archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                    archive.writestr("META/apkcerts.txt", "")
                    archive.writestr("SYSTEM_EXT/priv-app/Settings/Settings.apk", apk)
                outputs.append(subprocess.run(
                    [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                    capture_output=True,
                    text=True,
                ).stdout)
        message = "Display page still shows brightness rows"
        self.assertIn(message, outputs[0])
        self.assertIn(f"{DISPLAY_XML}: category_brightness", outputs[0])
        self.assertNotIn(message, outputs[1])
        # A Settings without the page lays it out some other way, which nothing checked.
        self.assertIn(message, outputs[2])
        self.assertIn(f"{DISPLAY_XML} is missing", outputs[2])


DISPLAY_XML = "res/xml/display_settings.xml"
# The parts of Display's page that matter here, as both builds compile it: the brightness
# category with its three rows (the level row's key is a string resource, so it has no literal
# key), and a category that stays.
DISPLAY_SCREEN = preference("PreferenceScreen", "display_settings_screen", children=[
    preference("PreferenceCategory", "category_brightness", children=[
        ("com.android.settingslib.RestrictedPreference", [(SETTINGS_NS, "userRestriction", "no_config_brightness")],
         []),
        ("com.android.settingslib.PrimarySwitchPreference",
         [(SETTINGS_NS, "controller", "com.android.settings.display.AutoBrightnessPreferenceController")], []),
        preference("com.android.settingslib.PrimarySwitchPreference", "hdr_preference",
                   "com.android.settings.display.HdrBrightnessPreferenceController"),
    ]),
    preference("PreferenceCategory", "category_lock_display", children=[
        preference("com.android.settingslib.RestrictedPreference", "screen_timeout",
                   "com.android.settings.display.ScreenTimeoutPreferenceController"),
    ]),
])


class TouchLatencyTests(unittest.TestCase):
    """What the image changes so a press shows sooner, and what it logs to measure the rest."""

    def _modify(self, root, extra=None, **kw):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
            archive.writestr("META/filesystem_config.txt", "system/bin/sh 0 2000 755 capabilities=0x0\n")
            archive.writestr("META/apkcerts.txt", 'name="Settings.apk" certificate="c.x509.pem" private_key="c.pk8"\n')
            archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
            for name, data in (extra or {}).items():
                archive.writestr(name, data)
        modified = root / "modified.zip"
        make_image.modify(source, modified, **kw)
        return zipfile.ZipFile(modified)

    def test_fr5_a_press_on_a_list_row_is_not_held_back_by_the_tap_timeout(self):
        # Settings' rows sit in a RecyclerView, so View.onTouchEvent posts setPressed after
        # config_tapTimeoutMillis (100 ms) instead of calling it on the press.
        self.assertEqual(
            make_image.FRAMEWORK_OVERLAY_INTEGERS,
            {"config_tapTimeoutMillis": 0, "config_customizedMaxCachedProcesses": 8,
             "config_navBarInteractionMode": make_image.NAVIGATION_MODE_GESTURAL,
             **make_image.PINNER_OVERLAY_INTEGERS},
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_image.framework_overlay_sources(root / "src")
            manifest = (root / "src/AndroidManifest.xml").read_text()
            values = (root / "src/res/values/dsa.xml").read_text()
            self.assertIn('android:targetPackage="android"', manifest)
            self.assertIn('android:isStatic="true"', manifest)
            self.assertIn('android:hasCode="false"', manifest)
            self.assertIn('android:targetSdkVersion="35"', manifest)
            self.assertIn('<integer name="config_tapTimeoutMillis">0</integer>', values)
            self.assertIn('<bool name="config_appCompatUserAppAspectRatioSettingsIsEnabled">true</bool>', values)

            overlay = root / "DsaFrameworkOverlay.apk"
            overlay.write_bytes(b"overlay")
            with self._modify(root, framework_overlay=overlay) as archive:
                self.assertEqual(archive.read("VENDOR/overlay/DsaFrameworkOverlay.apk"), b"overlay")
                certs = archive.read("META/apkcerts.txt").decode()
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                contexts = archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode()
            self.assertEqual(certs.count('name="DsaFrameworkOverlay.apk"'), 1)
            self.assertIn('partition="vendor"', certs)
            self.assertIn("vendor/overlay/DsaFrameworkOverlay.apk 0 0 644 capabilities=0x0", fs_config)
            self.assertIn(make_image.VENDOR_OVERLAY_CONTEXT, contexts)

    def test_fr22_the_system_menus_aspect_ratio_takes_effect(self):
        # Settings stores the user's choice either way; the window manager applies it only
        # while the framework's flag is on, and Android's default leaves it off.
        self.assertIs(
            make_image.FRAMEWORK_OVERLAY_BOOLEANS["config_appCompatUserAppAspectRatioSettingsIsEnabled"], True)

    def test_nfr4_the_boot_does_not_wait_for_a_wallpaper_the_image_cannot_draw(self):
        # The default wallpaper is SystemUI's, and SystemUI is removed: a window manager
        # that waits for a wallpaper at boot waits its whole 30 s boot timeout.
        self.assertIn("SystemUI", make_image.SHELL_APPS)
        self.assertIs(make_image.FRAMEWORK_OVERLAY_BOOLEANS["config_checkWallpaperAtBoot"], False)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_image.framework_overlay_sources(root / "src")
            values = (root / "src/res/values/dsa.xml").read_text()
        self.assertIn('<bool name="config_checkWallpaperAtBoot">false</bool>', values)
        self.assertIn("bool/config_checkWallpaperAtBoot", make_image.framework_overlaid())

    def test_nfr2_google_play_services_is_the_device_configurator(self):
        # WRITE_DEVICE_CONFIG is a "configurator" permission. With no configurator named, Play
        # services' platform configurator could never write the flags it syncs, and retried
        # about once a second after boot (its RETRY_UPDATE alarm).
        self.assertEqual(make_image.FRAMEWORK_OVERLAY_STRINGS["config_deviceConfiguratorPackageName"],
                         "com.google.android.gms")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_image.framework_overlay_sources(root / "src")
            values = ET.fromstring((root / "src/res/values/dsa.xml").read_text())
        strings = {item.get("name"): item.text for item in values.findall("string")}
        self.assertEqual(strings["config_deviceConfiguratorPackageName"], "com.google.android.gms")
        # The overlay is checked against the image's framework-res, so a renamed resource fails
        # the image check instead of leaving Play services without the permission again.
        self.assertIn("string/config_deviceConfiguratorPackageName", make_image.framework_overlaid())

    def test_fr36_the_agent_is_the_network_location_provider_and_without_play_the_geocode_provider(self):
        # With the overlay flags on, the location manager picks the provider of the highest
        # service version, which is Google Play's once it is installed.
        self.assertIs(make_image.FRAMEWORK_OVERLAY_BOOLEANS["config_enableNetworkLocationOverlay"], False)
        self.assertIs(make_image.FRAMEWORK_OVERLAY_BOOLEANS["config_enableGeocoderOverlay"], False)
        agent = "io.github.thisisthepy.dsa.agent"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_image.framework_overlay_sources(root / "src")
            values = (root / "src/res/values/dsa.xml").read_text()
        self.assertIn(
            f'<string name="config_networkLocationProviderPackageName" translatable="false">{agent}</string>', values)
        self.assertIn(
            f'<string name="config_geocoderProviderPackageName" translatable="false">{agent}</string>', values)
        self.assertIn('<bool name="config_enableGeocoderOverlay">false</bool>', values)
        self.assertIn("string/config_geocoderProviderPackageName", make_image.framework_overlaid())

    def test_fr26_bluetooth_is_off_on_a_fresh_data_partition(self):
        # SettingsProvider writes BLUETOOTH_ON from def_bluetooth_on the first time it runs, and
        # the Bluetooth service turns on at every boot while it is on (AOSP's default is on).
        overlay = make_image.system_overlay(make_image.SETTINGS_PROVIDER_OVERLAY_APK)
        self.assertEqual(overlay["target"], "com.android.providers.settings")
        self.assertEqual(overlay["target_apk"], "/priv-app/SettingsProvider/SettingsProvider.apk")
        # SettingsProvider declares no overlayable sets on Android 16 or 17.
        self.assertIsNone(overlay.get("overlayable"))
        self.assertIsNone(overlay.get("required_property"))
        self.assertIn(make_image.SETTINGS_PROVIDER_OVERLAY_APK, make_image.DESIGN_OVERLAYS)
        self.assertEqual(make_image.overlaid_resources(make_image.SETTINGS_PROVIDER_OVERLAY_APK),
                         ["bool/def_bluetooth_on", "bool/def_accelerometer_rotation"])
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_image.design_overlay_sources(root / "src", make_image.SETTINGS_PROVIDER_OVERLAY_APK)
            manifest = ET.fromstring((root / "src/AndroidManifest.xml").read_text())
            values = (root / "src/res/values/dsa.xml").read_text()
        element = manifest.find("overlay")
        self.assertEqual(element.get(NS + "targetPackage"), "com.android.providers.settings")
        self.assertEqual(element.get(NS + "isStatic"), "true")
        # Above Cuttlefish's own SettingsProvider overlay, whose priority is 1.
        self.assertGreater(int(element.get(NS + "priority")), 1)
        self.assertIn('<bool name="def_bluetooth_on">false</bool>', values)
        # Signed with the platform key, in /vendor/overlay, as the other overlays.
        self.assertIn('name="DsaSettingsProviderOverlay.apk"',
                      make_image.overlay_apkcerts(make_image.SETTINGS_PROVIDER_OVERLAY_APK))
        self.assertIn("vendor/overlay/DsaSettingsProviderOverlay.apk 0 0 644 capabilities=0x0",
                      make_image.overlay_fs_config(make_image.SETTINGS_PROVIDER_OVERLAY_APK))

    def test_fr36_network_location_and_geocoder_come_from_the_host_and_google_plays_geocoder_wins_with_play(self):
        # The Google apps overlay applies only on a boot with the Google apps image: the property
        # is the one the host's bootconfig sets and the image's own Google apps import reads.
        overlay = make_image.system_overlay(make_image.GAPPS_FRAMEWORK_OVERLAY_APK)
        self.assertEqual(overlay["target"], "android")
        self.assertEqual(overlay["required_property"], ("ro.boot.dsa.gapps", "on"))
        self.assertIn("${ro.boot.dsa.gapps:-off}", make_image.GAPPS_IMPORT)
        self.assertIn(make_image.GAPPS_FRAMEWORK_OVERLAY_APK, make_image.DESIGN_OVERLAYS)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_image.design_overlay_sources(root / "src", make_image.GAPPS_FRAMEWORK_OVERLAY_APK)
            manifest = ET.fromstring((root / "src/AndroidManifest.xml").read_text())
            values = (root / "src/res/values/dsa.xml").read_text()
        element = manifest.find("overlay")
        self.assertEqual(element.get(NS + "requiredSystemPropertyName"), "ro.boot.dsa.gapps")
        self.assertEqual(element.get(NS + "requiredSystemPropertyValue"), "on")
        self.assertEqual(element.get(NS + "isStatic"), "true")
        # Above the framework overlay, whose geocoder values it replaces.
        base = ET.fromstring(make_image.overlay_manifest(make_image.FRAMEWORK_OVERLAY_PACKAGE, "android"))
        self.assertGreater(int(element.get(NS + "priority")), int(base.find("overlay").get(NS + "priority")))
        self.assertIsNone(base.find("overlay").get(NS + "requiredSystemPropertyName"))
        # With Google Play the location manager binds Google's geocoder and no other, so DSA is
        # not the geocode provider.
        self.assertIn('<bool name="config_enableGeocoderOverlay">false</bool>', values)
        self.assertIn('<string name="config_geocoderProviderPackageName" translatable="false">'
                      'com.google.android.gms</string>', values)
        # The network location provider is not touched: the host's stays, with or without Play.
        self.assertNotIn("NetworkLocation", values)
        self.assertEqual(set(make_image.overlaid_resources(make_image.GAPPS_FRAMEWORK_OVERLAY_APK)),
                         {"bool/config_enableGeocoderOverlay", "string/config_geocoderProviderPackageName",
                          "bool/config_enableFusedLocationOverlay"})

    def test_fr43_microg_takes_no_part_of_the_location_from_the_host(self):
        # As a part of the system microG offers a network, a fused and a geocoder provider. With an
        # overlay flag on, the location manager takes the one of the highest version, which is
        # microG's; off, it takes the package the config names.
        for provider in ("NetworkLocation", "FusedLocation", "Geocoder"):
            self.assertIs(make_image.FRAMEWORK_OVERLAY_BOOLEANS[f"config_enable{provider}Overlay"], False)
        # Google Play's overlay, which gives Google's back, is not for a boot with microG.
        overlay = make_image.system_overlay(make_image.GAPPS_FRAMEWORK_OVERLAY_APK)
        self.assertEqual(overlay["required_property"], ("ro.boot.dsa.gapps", "on"))
        self.assertIs(make_image.GAPPS_FRAMEWORK_OVERLAY["bool/config_enableFusedLocationOverlay"], True)
        self.assertIn("bool/config_enableFusedLocationOverlay", make_image.framework_overlaid())

    def test_fr43_a_boot_with_microg_is_set_up_as_one_with_google_play(self):
        props = {}
        for name in ("on", "microg"):
            lines = (make_image.HERE / f"gapps-{name}.prop").read_text(encoding="utf-8").splitlines()
            props[name] = dict(line.split("=", 1) for line in lines if line and not line.startswith("#"))
        # Another fingerprint, so a change from one to the other is an upgrade; all else the same.
        key = "ro.oem.build.fingerprint"
        self.assertNotEqual(props["on"].pop(key), props["microg"].pop(key))
        self.assertEqual(props["on"], props["microg"])
        # The rc lays over whatever image the host names, and nothing in a boot it names none for.
        rc = (make_image.HERE / "dsa-gapps.rc").read_text(encoding="utf-8")
        triggers = [line for line in rc.splitlines() if line.startswith("on ") and "ro.boot.dsa.gapps=" in line]
        self.assertTrue(triggers)
        for trigger in triggers:
            self.assertIn("property:ro.boot.dsa.gapps=*", trigger)

    def test_fr5_an_existing_overlay_label_is_not_specified_twice(self):
        existing = "/(vendor|system/vendor)/overlay(/.*)? u:object_r:vendor_overlay_file:s0\n"
        contexts = make_image.update_vendor_file_contexts(existing)
        self.assertEqual(contexts.count("overlay(/.*)?"), 1)

    def test_fr5_the_overlay_is_built_against_the_images_own_framework(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(make_image, "run") as run:
            root = Path(tmp)
            apk = make_image.build_framework_overlay(Path("/sdk/aapt2"), root / "framework-res.apk", root)
            compile_call, link_call = (call.args for call in run.call_args_list)
            self.assertEqual(compile_call[:2], (Path("/sdk/aapt2"), "compile"))
            self.assertEqual(link_call[:2], (Path("/sdk/aapt2"), "link"))
            self.assertIn(root / "framework-res.apk", link_call)
            self.assertEqual(link_call[link_call.index("-o") + 1], apk)
            self.assertEqual(link_call[-1], compile_call[compile_call.index("-o") + 1])

    def test_fr5_settings_back_button_circle_is_centred_on_the_button_its_hover_is_drawn_around(self):
        # SettingsLib's icon puts a 40 dp circle 16 dp into a 56 dp drawable; the framework
        # centres the navigation button's hover layer and ripple on the 56 dp button.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_image.settings_overlay_sources(root / "src")
            manifest = (root / "src/AndroidManifest.xml").read_text()
            self.assertIn('android:targetPackage="com.android.settings"', manifest)
            self.assertIn('android:isStatic="true"', manifest)
            self.assertIn('android:hasCode="false"', manifest)
            # SettingsLib's icon is in drawable-v36; an overlay's value is used only where its
            # configuration matches at least as well as the one it replaces.
            for folder, theme in [("drawable-v36", "light"), ("drawable-night-v36", "dark")]:
                icon = ET.fromstring((root / "src/res" / folder / "settingslib_expressive_icon_back.xml").read_text())
                ns = "{http://schemas.android.com/apk/res/android}"
                circle, arrow = icon.findall("item")
                size = circle.find("shape/size")
                width = int(size.get(ns + "width").removesuffix("dp"))
                start = int(circle.get(ns + "start").removesuffix("dp"))
                end = int(circle.get(ns + "end").removesuffix("dp"))
                # The same 56 dp as the button, with the circle's centre on the button's centre.
                self.assertEqual(start + width + end, 56)
                self.assertEqual(start, end)
                self.assertEqual(arrow.get(ns + "start"), arrow.get(ns + "end"))
                self.assertEqual(arrow.get(ns + "gravity"), "center")
                self.assertIn(theme, circle.find("shape/solid").get(ns + "color"))
                self.assertIn(theme, arrow.find("vector").get(ns + "tint"))

            overlay = root / "DsaSettingsOverlay.apk"
            overlay.write_bytes(b"settings")
            with self._modify(root, settings_overlay=overlay) as archive:
                self.assertEqual(archive.read("VENDOR/overlay/DsaSettingsOverlay.apk"), b"settings")
                certs = archive.read("META/apkcerts.txt").decode()
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
            self.assertEqual(certs.count('name="DsaSettingsOverlay.apk"'), 1)
            self.assertIn("vendor/overlay/DsaSettingsOverlay.apk 0 0 644 capabilities=0x0", fs_config)
            self.assertEqual(fs_config.count("vendor/overlay 0 0 755"), 1)

    def test_fr22_the_settings_overlay_leaves_the_room_below_the_lists_to_settings_apk(self):
        # The room below the last row of Settings' lists is set in Settings.apk itself
        # (SETTINGS_LIST_END): the overlay replaces none of their layouts and adds no dimension.
        ns = "{http://schemas.android.com/apk/res/android}"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_image.settings_overlay_sources(root / "src")
            manifest = ET.fromstring((root / "src/AndroidManifest.xml").read_text())
            overlay = manifest.find("overlay")
            self.assertEqual(overlay.get(ns + "targetPackage"), "com.android.settings")
            resources_map = overlay.get(ns + "resourcesMap")
            self.assertTrue(resources_map.startswith("@xml/"))

            # androidx.preference's own list layout is not replaced by one of the overlay's.
            self.assertFalse((root / "src/res/layout/preference_recyclerview.xml").exists())
            values = ET.fromstring((root / "src/res/values/dsa.xml").read_text())
            self.assertNotIn("preferenceFragmentListStyle", [a.get("name") for a in values.findall("attr")])
            self.assertEqual(values.findall("dimen"), [])

            mapping = ET.fromstring((root / "src/res/xml" / (resources_map.removeprefix("@xml/") + ".xml")).read_text())
            items = {item.get("target"): item.get("value") for item in mapping.findall("item")}
            for target in ["layout/preference_recyclerview", "id/recycler_view",
                           "attr/preferenceFragmentListStyle", "dimen/dashboard_padding_bottom"]:
                self.assertNotIn(target, items)
            self.assertEqual(items.get("drawable/settingslib_expressive_icon_back"),
                             "@drawable/settingslib_expressive_icon_back")
        self.assertNotIn("dimen/dashboard_padding_bottom", make_image.settings_overlay_map())

    def test_fr5_the_settings_overlay_is_built_against_the_images_own_framework(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(make_image, "run") as run:
            root = Path(tmp)
            apk = make_image.build_settings_overlay(Path("/sdk/aapt2"), root / "framework-res.apk", root)
            compile_call, link_call = (call.args for call in run.call_args_list)
            self.assertEqual(compile_call[:2], (Path("/sdk/aapt2"), "compile"))
            self.assertIn(root / "framework-res.apk", link_call)
            self.assertEqual(link_call[link_call.index("-o") + 1], apk)

    def test_fr5_without_aapt2_the_image_has_no_overlay(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            self.assertNotIn("VENDOR/overlay/DsaFrameworkOverlay.apk", archive.namelist())
            self.assertNotIn("DsaFrameworkOverlay", archive.read("META/apkcerts.txt").decode())

    def test_fr5_aapt2_is_found_in_the_newest_build_tools(self):
        with tempfile.TemporaryDirectory() as tmp:
            sdk = Path(tmp)
            for version in ["34.0.0", "36.0.0", "9.0.0"]:
                (sdk / "build-tools" / version).mkdir(parents=True)
                (sdk / "build-tools" / version / "aapt2").write_text("")
            with patch.dict("os.environ", {"ANDROID_HOME": str(sdk)}, clear=True):
                self.assertEqual(make_image.find_aapt2(), sdk / "build-tools/36.0.0/aapt2")
            with patch.dict("os.environ", {}, clear=True):
                self.assertIsNone(make_image.find_aapt2())

    def test_fr5_the_input_trace_turns_on_main_thread_timing(self):
        rc = (Path(make_image.__file__).with_name("dsa-trace.rc")).read_text()
        self.assertIn("on property:ro.boot.hardware.dsa_input_trace=1\n    setprop log.looper.any.main.slow 16\n", rc)
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            self.assertEqual(archive.read("SYSTEM/etc/init/dsa-trace.rc").decode(), rc)
            self.assertIn("system/etc/init/dsa-trace.rc 0 0 644 capabilities=0x0",
                          archive.read("META/filesystem_config.txt").decode())

    def test_nfr4_the_record_of_a_start_runs_only_when_asked_for(self):
        rc = (Path(make_image.__file__).with_name("dsa-trace.rc")).read_text()
        sections = make_image.rc_sections(rc)
        service = next(line for line in rc.splitlines() if line.startswith("service dsa_boot_trace "))
        self.assertTrue(service.endswith("/" + make_image.BOOT_RECORD.lower().replace("system/", "", 1)), service)
        lines = dict(sections)[service]
        self.assertIn("disabled", lines)
        # Without this group /proc shows no process of another user.
        self.assertIn("readproc", next(line for line in lines if line.startswith("group ")).split())
        flag = "property:ro.boot.hardware.dsa_boot_trace=1"
        using = [head for head, lines in sections if head.startswith("on ")
                 and any("dsa_boot_trace" in line or "spent at" in line for line in lines)]
        self.assertTrue(using)
        for head in using:
            self.assertIn(flag, head)
        script = Path(make_image.__file__).with_name("boot-record.sh").read_text()
        for step in ("start", "preload_end", "system_run", "pms_start", "pms_ready", "ams_ready", "enable_screen"):
            self.assertIn(f" boot_progress_{step} ", script)
        # The kernel program names the same word, and finds the same mark.
        root = Path(make_image.__file__).resolve().parents[4]
        program = (root / "subsystems/dsa/host/kernel/src/bin/dsa-kernel.rs").read_text(encoding="utf-8")
        self.assertIn('"androidboot.hardware.dsa_boot_trace=1",', program)
        marks = (root / "dsx/process/spent_since.rs").read_text(encoding="utf-8")
        self.assertIn('const MARK: &str = "spent at ";', marks)
        self.assertIn("spent at ", script)
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            self.assertEqual(archive.read(make_image.BOOT_RECORD).decode().replace("\r\n", "\n"), script)
            self.assertIn("system/etc/dsa/boot-record.sh 0 0 644 capabilities=0x0",
                          archive.read("META/filesystem_config.txt").decode())

    def test_fr5_check_image_rejects_an_image_without_them(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            outputs = []
            for complete in [False, True]:
                with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                    props = "ro.debuggable=0\n"
                    archive.writestr("META/apkcerts.txt", "")
                    if complete:
                        archive.writestr("VENDOR/overlay/DsaFrameworkOverlay.apk", b"overlay")
                        archive.writestr("VENDOR/overlay/DsaSettingsOverlay.apk", b"overlay")
                        archive.writestr("SYSTEM/etc/init/dsa-trace.rc", b"rc")
                        archive.writestr("SYSTEM/etc/dsa/boot-record.sh", b"sh")
                        archive.writestr("SYSTEM/bin/awk", b"awk")
                    archive.writestr("SYSTEM/build.prop", props)
                outputs.append(subprocess.run(
                    [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                    capture_output=True, text=True,
                ).stdout)
        for missing in ["DsaFrameworkOverlay.apk is missing", "DsaSettingsOverlay.apk is missing",
                        "dsa-trace.rc is missing", "boot-record.sh is missing", "bin/awk is missing"]:
            self.assertIn(missing, outputs[0])
            self.assertNotIn(missing, outputs[1])

    def test_fr10_check_image_rejects_a_policy_that_leaves_wakeup_sources_unlabelled(self):
        # The suspend service reads each wakeup source's statistics; unlabelled, every read
        # is refused and logged, thousands of lines a boot.
        check_script = Path(__file__).with_name("check-image.py")
        labelled = (
            '(genfscon sysfs "/devices/virtual/wakeup" (u object_r sysfs_wakeup ((s0) (s0))))\n'
            '(genfscon sysfs "/class/wakeup" (u object_r sysfs_wakeup ((s0) (s0))))\n'
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            outputs = []
            for policy in ["", labelled]:
                with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                    archive.writestr("META/apkcerts.txt", "")
                    archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                    archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", policy)
                outputs.append(subprocess.run(
                    [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                    capture_output=True, text=True,
                ).stdout)
        for path in ["/devices/virtual/wakeup", "/class/wakeup"]:
            missing = f"does not label sysfs {path} sysfs_wakeup"
            self.assertIn(missing, outputs[0])
            self.assertNotIn(missing, outputs[1])


class BootLogTests(unittest.TestCase):
    """What a normal boot logs: no refused property, audit flood or stale package state."""

    SYSTEM_PROPS = (
        "ro.build.version.incremental=15581820\n"
        "ro.system.build.version.incremental=15581820\n"
        "ro.system.build.fingerprint=generic/aosp_cf/vsoc:16/BP4A/15581820:userdebug/test-keys\n"
        "ro.build.id=BP4A\n"
    )

    def test_fr14_a_new_image_changes_every_fingerprint(self):
        # PackageManager reparses the apps, compiles them again and grants new permissions
        # only when a partition's fingerprint changes.
        props = make_image.edit_props(self.SYSTEM_PROPS, build_tag="dsa0123456789ab").splitlines()
        self.assertIn("ro.build.version.incremental=15581820.dsa0123456789ab", props)
        self.assertIn("ro.system.build.version.incremental=15581820.dsa0123456789ab", props)
        self.assertIn("ro.system.build.fingerprint="
                      "DSA/dsa_x86_64/dsa_x86_64:16/BP4A/15581820.dsa0123456789ab:user/test-keys", props)
        self.assertIn("ro.build.id=BP4A", props)

    def test_fr14_vendor_fingerprint_carries_the_same_tag(self):
        vendor = ("ro.vendor.build.fingerprint=generic/aosp_cf/vsoc:16/BP4A/15581820:userdebug/test-keys\n"
                  "ro.vendor.build.version.incremental=15581820\n")
        props = make_image.edit_props(vendor, vendor=True, build_tag="dsaab").splitlines()
        self.assertIn("ro.vendor.build.fingerprint=DSA/dsa_x86_64/dsa_x86_64:16/BP4A/15581820.dsaab:user/test-keys", props)
        self.assertIn("ro.vendor.build.version.incremental=15581820.dsaab", props)

    def test_fr14_the_build_tag_follows_the_image_content(self):
        one = make_image.image_build_tag([b"agent 1", None])
        self.assertEqual(one, make_image.image_build_tag([b"agent 1", None]))
        self.assertNotEqual(one, make_image.image_build_tag([b"agent 2", None]))
        self.assertRegex(one, r"^dsa[0-9a-f]{12}$")

    def test_fr14_props_are_unchanged_without_a_build_tag(self):
        props = make_image.edit_props(self.SYSTEM_PROPS)
        self.assertIn("ro.build.version.incremental=15581820\n", props)

    def test_fr1_vendor_build_props_set_only_what_vendor_init_may(self):
        # init reads the vendor and odm build.prop as vendor_init, which may not set these;
        # each line was a denial on every boot.
        props = make_image.edit_props("ro.debuggable=1\nro.adb.secure=0\n", vendor=True)
        for key in ("ro.debuggable", "ro.secure", "ro.adb.secure", "ro.force.debuggable", "sys.use_memfd"):
            self.assertNotIn(f"{key}=", props)
        self.assertIn("ro.hardware.egl=angle\n", props)
        self.assertIn("ro.vulkan.apex=\n", props)
        self.assertIn("ro.lmk.use_psi=true\n", props)
        self.assertEqual(make_image.VENDOR_PROP_FILES, {"VENDOR/build.prop", "ODM/etc/build.prop"})

    def test_fr1_system_build_prop_keeps_the_user_build_settings(self):
        props = make_image.edit_props("ro.debuggable=1\n")
        self.assertIn("ro.debuggable=0\n", props)
        self.assertIn("sys.use_memfd=true\n", props)

    def test_fr1_kernel_does_not_audit_every_syscall(self):
        # audit=1 made the kernel audit each iptables change and BPF program load, with
        # syscall records, and overflow its queue for auditd before logd started.
        self.assertNotIn("audit=1", make_image.kernel_cmdline(f"blkdevparts={make_image.SYSTEM_DISK_GUID}:1@0(misc)").split())

    def test_fr36_the_image_leaves_the_hosts_words_to_the_host(self):
        # The host is the bootloader: it passes the verified state and the vbmeta digest in the
        # bootconfig, and gives the disks, their table and the console on the command line. The
        # same word in the image could only be the wrong one.
        host = Path(make_image.__file__).parents[2] / "host" / "core" / "src"
        verified = (host / "verified_boot" / "mod.rs").read_text()
        for word in ("androidboot.verifiedbootstate=", "androidboot.vbmeta.", "androidboot.veritymode="):
            self.assertIn(f'"{word}",', verified)
            self.assertIn(word, make_image.HOST_GIVEN_WORDS)
        for hwcomposer in (False, True):
            cmdline = make_image.kernel_cmdline(f"blkdevparts={make_image.SYSTEM_DISK_GUID}:1@0(misc)",
                                                hwcomposer=hwcomposer)
            self.assertEqual([w for w in cmdline.split() if w.startswith(make_image.HOST_GIVEN_WORDS)], [])
            self.assertIn("init=/init", cmdline.split())

    def test_fr36_image_json_is_signed_with_the_verified_boot_key_after_it_is_written(self):
        source = Path(make_image.__file__).read_text()
        written = source.index('(out / "image.json").write_text(')
        self.assertLess(written, source.index("    sign_manifest(out, keys)\n"))
        script = make_image.SIGN_IMAGE.read_text()
        self.assertIn('openssl dgst -sha256 -sign "$key" -out "$dir/image.json.sig" "$dir/image.json"', script)
        self.assertEqual(make_image.MANIFEST_SIGNATURE, "image.json.sig")

    def test_fr1_unused_devtmpfs_nodes_are_not_logged_as_denials(self):
        policy = make_image.KERNEL_POLICY.read_text()
        self.assertIn("(dontaudit kernel device (dir (write add_name create search)))", policy)
        # The nodes stay refused: nothing lets the kernel write devtmpfs.
        self.assertNotIn("(allow kernel device ", policy)
        source = Path(make_image.__file__).read_text()
        self.assertIn('plat_patched += "\\n" + KERNEL_POLICY.read_text()', source)

    # The platform's types these rules name, which zygote.te, webview_zygote.te and file.te declare
    # in the sepolicy of both android16-release and android17-release.
    APP_PROGRAM_TYPES = {"zygote", "webview_zygote", "securityfs", "fs_type"}

    def test_fr37_only_the_zygotes_say_which_app_a_process_is_of(self):
        policy = make_image.APP_PROGRAMS_POLICY.read_text()
        rules = "\n".join(line.split(";")[0] for line in policy.splitlines())
        allowed = re.findall(r"\(allow (\S+) (\S+) \((\S+) \(([^)]*)\)\)\)", rules)
        self.assertEqual({source for source, target, _, _ in allowed if target == "dsa_app_program_file"},
                         {"zygote", "webview_zygote"})
        # No more than to find the file and write it.
        for _, target, kind, permissions in allowed:
            expected = {"file": {"write", "open"}, "dir": {"search"}}[kind]
            self.assertEqual(set(permissions.split()), expected, target)
        named = {word for source, target, _, _ in allowed for word in (source, target)}
        named |= set(re.findall(r"\(typeattributeset (\S+)", rules))
        self.assertEqual(named - {"dsa_app_program_file"}, self.APP_PROGRAM_TYPES)
        self.assertEqual(make_image.app_program_policy_problems(policy), [])
        source = Path(make_image.__file__).read_text()
        self.assertIn('plat_patched += "\\n" + APP_PROGRAMS_POLICY.read_text()', source)

    def test_fr37_the_image_check_finds_who_else_could_name_a_process(self):
        policy = make_image.APP_PROGRAMS_POLICY.read_text()
        other = "\n(allow untrusted_app dsa_app_program_file (file (append open)))"
        self.assertEqual(make_image.app_program_policy_problems(policy + other), [
            "untrusted_app may say which app a process is of, which only the zygotes may"])
        lacking = policy.replace("(allow zygote dsa_app_program_file (file (write open)))", "")
        self.assertEqual(len(make_image.app_program_policy_problems(lacking)), 1)

    # The platform's types the kernel's connection to logd names, and what declares them in each
    # release's sepolicy (android16-release and android17-release): logd.te, file.te, kernel.te.
    LOG_READER_TYPES_BY_ANDROID = {
        "16": {"kernel", "logd", "logdr_socket"},
        "17": {"kernel", "logd", "logdr_socket"},
    }

    def test_fr21_the_kernel_may_connect_the_hosts_log_readers_to_logd(self):
        policy = make_image.KERNEL_POLICY.read_text()
        self.assertIn("(allow kernel logdr_socket (sock_file (write)))", policy)
        self.assertIn("(allow kernel logd (unix_stream_socket (connectto)))", policy)
        # Only what the connection needs: the kernel reads nothing else of logd's.
        allowed = [line for line in policy.splitlines() if line.startswith("(allow ")]
        self.assertEqual(len(allowed), 2)
        named = {"kernel", "logd", "logdr_socket"}
        for android, types in self.LOG_READER_TYPES_BY_ANDROID.items():
            self.assertLessEqual(named, types, f"Android {android}")

    # The platform's types the stop's rules name, and what declares them in each release's
    # sepolicy (android16-release and android17-release): toolbox.te, property.te, file.te.
    POWER_OFF_TYPES_BY_ANDROID = {
        "16": {"toolbox_exec", "powerctl_prop", "property_socket", "kernel", "init", "domain"},
        "17": {"toolbox_exec", "powerctl_prop", "property_socket", "kernel", "init", "domain"},
    }

    def test_fr2_a_power_off_the_host_asks_the_kernel_for_shuts_android_down(self):
        # The kernel runs /sbin/poweroff by default, which Android does not have, and then turns
        # the kernel off with /data mounted. Only init itself may write what it runs (the platform's
        # usermodehelper files), so the script is the system's, and what it runs changes domain,
        # as the kernel may run nothing in its own.
        here = Path(__file__).parent
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(self.POWER_OFF_TYPES_BY_ANDROID), sorted(str(m) for m in supported["supported_majors"]),
                         "give every supported Android release its types here")
        rc = (here / "dsa-power-off.rc").read_text()
        self.assertIn('on init\n    write /proc/sys/kernel/poweroff_cmd '
                      '"/system/bin/toolbox setprop sys.powerctl shutdown"\n', rc)
        self.assertTrue(make_image.POWER_OFF_RC.startswith("SYSTEM/"))
        self.assertIn("system/etc/init/dsa-power-off.rc 0 0 644 capabilities=0x0", make_image.TRACE_FS_CONFIG)
        rules = [line for line in make_image.POWER_OFF_POLICY.read_text().splitlines() if line.startswith("(")]
        for rule in [
            "(typetransition kernel toolbox_exec process dsa_power_off)",
            "(allow kernel dsa_power_off (process (transition siginh rlimitinh)))",
            "(allow dsa_power_off toolbox_exec (file (entrypoint read getattr map execute open)))",
            "(allow dsa_power_off property_socket (sock_file (write)))",
            "(allow dsa_power_off init (unix_stream_socket (connectto)))",
            "(allow dsa_power_off powerctl_prop (property_service (set)))",
        ]:
            self.assertIn(rule, rules)
        # It can set that one property, and the kernel runs nothing without changing domain.
        self.assertEqual([r for r in rules if "property_service" in r],
                         ["(allow dsa_power_off powerctl_prop (property_service (set)))"])
        self.assertFalse([r for r in rules if "execute_no_trans" in r])
        named = {word for rule in rules for word in re.findall(r"[a-z_]+", rule)}
        named &= {"toolbox_exec", "powerctl_prop", "property_socket", "kernel", "init", "domain"}
        for android, types in self.POWER_OFF_TYPES_BY_ANDROID.items():
            with self.subTest(android=android):
                self.assertEqual(named - types, set(), f"Android {android} does not declare them")
        source = Path(make_image.__file__).read_text()
        self.assertIn('plat_patched += "\\n" + POWER_OFF_POLICY.read_text()', source)

    def test_fr2_the_daemon_may_have_init_power_the_vm_off(self):
        here = Path(__file__).parent
        policy = (here / "sepolicy" / "channeld.cil").read_text()
        self.assertIn("(allow dsa_channeld powerctl_prop (property_service (set)))", policy)
        main = (here.parent / "channeld" / "src" / "main.rs").read_text()
        self.assertIn('set_property("sys.powerctl", "shutdown")', main)

    def test_fr2_the_shared_folders_are_taken_away_before_data_is_unmounted(self):
        # init unmounts what is on a disk; the folders' mounts are inside /data, and with one
        # of them there /data stays busy.
        here = Path(__file__).parent
        rc = (here / "dsa-channeld.rc").read_text()
        self.assertIn("on shutdown\n    exec_start dsa_shareunmount\n", rc)
        service = rc[rc.index("service dsa_shareunmount"):].split("\n\n")[0]
        for option in ["/vendor/bin/dsa-channeld --share-unmount", "user root",
                       "seclabel u:r:dsa_sharemount:s0", "oneshot", "disabled"]:
            self.assertIn(option, service)
        self.assertIn("(allow dsa_sharemount media_rw_data_file (filesystem (mount unmount)))",
                      (here / "sepolicy" / "files.cil").read_text())
        main = (here.parent / "channeld" / "src" / "main.rs").read_text()
        self.assertIn('Some("--share-unmount")', main)


class FilesystemConfigTests(unittest.TestCase):
    def test_fr42_a_file_in_a_folder_the_partition_lacks_gets_the_folder_in_its_filesystem_config(self):
        # The first 1.0.1 release run: Android 16's system has no etc/default-permissions, so the
        # default apps' permissions file had no line for its folder and mkfs.erofs stopped
        # ("failed to find system/etc/default-permissions in canned fs_config").
        android_16 = "system 0 0 755 capabilities=0x0\nsystem/etc 0 0 755 capabilities=0x0\n"
        rule = f"{make_image.fs_config_path(make_image.DEFAULT_APPS_PERMISSIONS)} 0 0 644 capabilities=0x0"
        lines = make_image.add_filesystem_config(android_16, [rule]).splitlines()
        self.assertIn("system/etc/default-permissions 0 0 755 capabilities=0x0", lines)
        self.assertIn(rule, lines)
        self.assertEqual(len(lines), 4, lines)
        # Folders the partition has keep their own lines, and nothing is added twice.
        android_17 = android_16 + "system/etc/default-permissions 0 0 750 capabilities=0x0\n"
        lines = make_image.add_filesystem_config(android_17, [rule, rule]).splitlines()
        self.assertIn("system/etc/default-permissions 0 0 750 capabilities=0x0", lines)
        self.assertNotIn("system/etc/default-permissions 0 0 755 capabilities=0x0", lines)
        self.assertEqual(lines.count(rule), 1)


class DeveloperModeTests(unittest.TestCase):
    def test_fr36_the_image_stays_a_user_build_whose_adbd_authenticates_every_client(self):
        # A user build's adbd follows ro.adb.secure=0 only on an unlocked boot, and the host
        # boots a verified image locked, so adbd checks each client's key.
        props = make_image.edit_props("ro.debuggable=1\nro.adb.secure=0\nro.build.type=userdebug\n").splitlines()
        self.assertIn("ro.debuggable=0", props)
        self.assertIn("ro.adb.secure=1", props)
        self.assertNotIn("ro.adb.secure=0", props)
        self.assertIn("ro.build.type=user", props)

    def test_fr36_the_users_adb_key_is_there_before_adbd_can_start_and_the_framework_never_rewrites_it(self):
        # A client that connects without the key stays unauthorized. So the key is written at
        # post-fs-data, before any service that could start adbd, on no condition but that the
        # host passed one.
        rc = (Path(__file__).with_name("dsa-adb.rc")).read_text()
        commands = [line for line in rc.splitlines() if line and not line.startswith("#")]
        self.assertEqual(commands[:6], ["on post-fs-data",
                                        "    rm /data/misc/adb/dsa_adb_keys",
                                        "on post-fs-data && property:ro.boot.dsa.adb_key=*",
                                        "    write /data/misc/adb/dsa_adb_keys ${ro.boot.dsa.adb_key}",
                                        "    chown system shell /data/misc/adb/dsa_adb_keys",
                                        "    chmod 0640 /data/misc/adb/dsa_adb_keys"])
        self.assertEqual(rc.count("${ro.boot.dsa.adb_key}"), 1)
        # The framework rewrites adb_keys from its own records and drops keys unused for a week.
        self.assertFalse([line for line in commands if line.split()[-1] == "/data/misc/adb/adb_keys"
                          or "/data/misc/adb/adb_keys " in line])
        # A system script: only init itself may write /data/misc/adb.
        self.assertTrue(make_image.ADB_RC.startswith("SYSTEM/etc/init/"))
        self.assertIn("system/etc/init/dsa-adb.rc 0 0 644 capabilities=0x0", make_image.TRACE_FS_CONFIG)
        adb = (Path(__file__).parent / "sepolicy/adb.cil").read_text()
        self.assertIn("(allow init adb_keys_file (dir (search write add_name remove_name)))", adb)
        self.assertIn("(allow init adb_keys_file (file (create open write setattr getattr unlink)))", adb)
        source = Path(make_image.__file__).read_text()
        self.assertIn('zout.writestr(ADB_RC, (HERE / "dsa-adb.rc").read_bytes())', source)
        self.assertIn("zout.writestr(link_entry(ADB_KEYS_LINK), ADB_KEYS_FILE)", source)

    def test_fr36_a_key_adb_made_after_the_start_is_put_in_place_by_init_which_then_says_so(self):
        rc = (Path(__file__).with_name("dsa-adb.rc")).read_text()
        self.assertIn("on property:vendor.dsa.adb_key=*\n"
                      "    copy /dev/dsa_adb/key /data/misc/adb/dsa_adb_keys\n"
                      "    chown system shell /data/misc/adb/dsa_adb_keys\n"
                      "    chmod 0640 /data/misc/adb/dsa_adb_keys\n"
                      "    setprop vendor.dsa.adb_key_in_place ${vendor.dsa.adb_key}\n", rc)
        self.assertIn(f"    mkdir {make_image.ADB_KEY_DIR} 0755 system system\n", rc)
        contexts = make_image.update_vendor_property_contexts("").splitlines()
        for name in ("vendor.dsa.adb_key", "vendor.dsa.adb_key_in_place"):
            self.assertIn(f"{name} u:object_r:dsa_adb_key_prop:s0 exact string", contexts)
        self.assertIn(make_image.ADB_KEY_CONTEXT,
                      make_image.update_vendor_file_contexts("", channeld=True).splitlines())
        # Only init writes adbd's file, and only the daemon what init copies there.
        policy = "\n".join(path.read_text() for path in (Path(__file__).parent / "sepolicy").glob("*.cil"))
        def who(kind, perm):
            rules = re.findall(rf"\(allow (\S+) {kind} \((?:file|property_service) \(([^)]*)\)", policy)
            return {name for name, perms in rules if perm in perms.split()}
        self.assertEqual(who("adb_keys_file", "write"), {"init"})
        self.assertEqual(who("dsa_adb_key_file", "write"), {"dsa_channeld"})
        self.assertEqual(who("dsa_adb_key_prop", "set"), {"dsa_channeld", "init"})
        # What each step asks: the daemon creates, truncates and chmods the key's file and reads
        # init's file back; init makes the folder, reads the key and writes its own file.
        asked = {
            ("dsa_channeld", "device"): {"dir": "search"},
            ("dsa_channeld", "dsa_adb_key_file"): {"dir": "search write add_name",
                                                   "file": "create open write setattr getattr"},
            ("dsa_channeld", "dsa_adb_key_prop"): {"property_service": "set", "file": "read open getattr map"},
            ("dsa_channeld", "adb_keys_file"): {"dir": "search", "file": "open read getattr"},
            ("init", "dsa_adb_key_file"): {"dir": "create search getattr setattr", "file": "open read getattr"},
            ("init", "dsa_adb_key_prop"): {"property_service": "set", "file": "read open getattr map"},
            ("init", "adb_keys_file"): {"dir": "search write add_name",
                                        "file": "create open write setattr getattr"},
        }
        for (domain, target), classes in asked.items():
            granted = ImageLayoutTests._granted(policy, domain, target)
            for cls, perms in classes.items():
                self.assertLessEqual(set(perms.split()), granted.get(cls, set()), (domain, target, cls))
        # An image without the daemon gets init's rules and the types, which its property
        # contexts name, and nothing that names the daemon.
        adb = (Path(__file__).parent / "sepolicy/adb.cil").read_text()
        self.assertNotIn("dsa_channeld", adb)
        for declared in ("dsa_adb_key_file", "dsa_adb_key_prop"):
            self.assertIn(f"(type {declared})", adb)
        self.assertNotIn("dsa_adb_key", make_image.update_vendor_file_contexts("", channeld=False))

    def test_fr36_adbd_is_led_to_the_users_key_by_a_link_in_the_root_folder(self):
        def problems(link, config):
            data = io.BytesIO()
            with zipfile.ZipFile(data, "w") as archive:
                archive.writestr(make_image.ADB_RC, Path(__file__).with_name("dsa-adb.rc").read_bytes())
                if link is not None:
                    archive.writestr(*link)
                archive.writestr(make_image.ROOT_FS_CONFIG, config)
            with zipfile.ZipFile(data) as archive:
                return make_image.adb_key_problems(set(archive.namelist()), archive.read, archive.getinfo)

        build = "init 0 0 644 capabilities=0x0\n"
        config = make_image.add_filesystem_config(build, make_image.ADB_KEYS_FS_CONFIG)
        self.assertEqual(config, build + "adb_keys 0 0 644 capabilities=0x0\n")
        link = make_image.link_entry(make_image.ADB_KEYS_LINK)
        self.assertEqual(problems((link, make_image.ADB_KEYS_FILE), config), [])
        self.assertEqual(len(problems((link, make_image.ADB_KEYS_FILE), build)), 1)
        self.assertEqual(len(problems(None, config)), 1)
        # A build's own keys, and a file in the link's place, are not the user's key.
        self.assertEqual(len(problems((link, "/product/etc/security/adb_keys"), config)), 1)
        self.assertEqual(len(problems((make_image.ADB_KEYS_LINK, make_image.ADB_KEYS_FILE), config)), 1)

    def test_fr30_the_first_process_starts_in_the_first_language_the_host_passes(self):
        rc = (Path(__file__).with_name("dsa-language.rc")).read_text()
        # After init.rc's own part of post-fs-data, which loads the kept properties, and before the
        # zygote reads the language; nothing is set when the host passes none.
        commands = [line for line in rc.splitlines() if line and not line.startswith("#")]
        self.assertEqual(commands, ["on post-fs-data && property:ro.boot.dsa.locale=*",
                                    "    setprop persist.sys.locale ${ro.boot.dsa.locale}"])
        self.assertEqual(make_image.LANGUAGE_RC, "SYSTEM/etc/init/dsa-language.rc")
        self.assertIn("system/etc/init/dsa-language.rc 0 0 644 capabilities=0x0", make_image.TRACE_FS_CONFIG)
        source = Path(make_image.__file__).read_text()
        self.assertIn('zout.writestr(LANGUAGE_RC, (HERE / "dsa-language.rc").read_bytes())', source)

    def test_fr20_adbd_listens_inside_android_only_and_the_usb_configuration_does_not_start_it(self):
        props = make_image.edit_props(
            "persist.adb.tcp.port=5555\nservice.adb.tcp.port=5555\npersist.sys.usb.config=adb\n"
            "traced.relay_producer_port=vsock://-1:2010\n"
        ).splitlines()
        self.assertIn("service.adb.listen_addrs=localabstract:dsa-adb", props)
        self.assertNotIn("traced.relay_producer_port=vsock://-1:2010", props)
        self.assertIn("persist.sys.usb.config=none", props)
        self.assertFalse([p for p in props if p.startswith(("persist.adb.tcp.port=", "service.adb.tcp.port="))])

    def test_fr20_developer_mode_starts_and_stops_adbd_through_a_property_only_the_daemon_sets(self):
        rc = (Path(__file__).with_name("dsa-channeld.rc")).read_text()
        self.assertIn("on property:vendor.dsa.adb=1\n    start adbd", rc)
        self.assertIn("on property:vendor.dsa.adb=0\n    stop adbd", rc)
        self.assertIn("on property:sys.usb.config=none && property:vendor.dsa.adb=1\n    start adbd", rc)
        contexts = make_image.update_vendor_property_contexts("")
        self.assertIn("vendor.dsa.adb u:object_r:dsa_adb_prop:s0 exact bool", contexts)
        channeld = (Path(__file__).parent / "sepolicy/channeld.cil").read_text()
        self.assertIn("(allow dsa_channeld dsa_adb_prop (property_service (set)))", channeld)
        adb = (Path(__file__).parent / "sepolicy/adb.cil").read_text()
        self.assertNotRegex(adb, r"\(allow (?!vendor_init)\S+ dsa_adb_prop \(property_service")

    def test_fr20_nothing_in_the_image_turns_adb_on_by_itself(self):
        # The published build's own script turns Android's adb setting on at each boot, and the
        # framework starts adbd for it.
        script = "SYSTEM_EXT/etc/init/set_adb.rc"
        program = "SYSTEM_EXT/bin/set_adb.sh"
        self.assertTrue(make_image.removed(script))
        self.assertTrue(make_image.removed(program))
        files = {
            script: b"on property:sys.boot_completed=1\n    start set_adb\n",
            program: b"settings put global adb_enabled 1\n",
            "SYSTEM/etc/init/other.rc": b"on boot\n    start other\n",
            "SYSTEM/framework/services.jar": b"adb_enabled",
        }
        self.assertEqual(len(make_image.adb_switch_problems(set(files), files.get)), 2)
        kept = {name for name in files if not make_image.removed(name)}
        self.assertEqual(make_image.adb_switch_problems(kept, files.get), [])
        for name in Path(__file__).parent.glob("*.rc"):
            self.assertNotIn("adb_enabled", name.read_text(), name)

    def test_fr20_adbd_listens_where_the_daemon_looks_and_only_the_daemon_is_let_in(self):
        self.assertEqual(make_image.ADB_LISTENS, "localabstract:dsa-adb")
        link = (Path(__file__).parent.parent / "channeld/src/adb_link.rs").read_text(encoding="utf-8")
        self.assertIn('ADBD_SOCKET: &[u8] = b"dsa-adb"', link)
        policy = "".join(path.read_text() for path in Path(__file__).parent.glob("sepolicy/*.cil"))
        self.assertEqual(re.findall(r"\(allow (\S+) adbd \(unix_stream_socket \(connectto\)\)\)", policy),
                         ["dsa_channeld"])

    def test_fr29_the_host_folders_are_mounted_through_a_property_only_the_daemon_sets(self):
        rc = (Path(__file__).with_name("dsa-channeld.rc")).read_text()
        # A folder is made inside user 0's storage, which a screen lock keeps encrypted after the
        # boot: the mounts are made when it opens, and never tried before.
        triggers = [block.splitlines()[0] for block in rc.split("\n\n") if "\n    start dsa_sharemount" in block]
        self.assertEqual(triggers, ["on property:vendor.dsa.shares=* && property:sys.boot_completed=1"
                                    " && property:sys.user.0.ce_available=true"])
        self.assertIn("service dsa_sharemount /vendor/bin/dsa-channeld --share-mount", rc)
        self.assertIn("seclabel u:r:dsa_sharemount:s0", rc)
        contexts = make_image.update_vendor_property_contexts("")
        self.assertIn("vendor.dsa.shares u:object_r:dsa_shares_prop:s0 exact string", contexts)
        self.assertNotIn("vendor.dsa.files", contexts)
        files = (Path(__file__).parent / "sepolicy/files.cil").read_text()
        setters = re.findall(r"\(allow (\S+) dsa_shares_prop \(property_service \(set\)\)\)", files)
        self.assertEqual(sorted(set(setters)), ["dsa_channeld"])
        # The host's folders carry the shared storage's label, so the media provider serves them.
        self.assertIn('(genfscon hosted "/" (u object_r media_rw_data_file ((s0) (s0))))', files)

    def test_fr29_guest_files_are_served_by_the_storages_owner_with_no_way_into_app_data(self):
        # Android's whole tree goes to the host through the kernel's device for the host's
        # program, from a service that runs as media_rw in a domain of its own, once Android has
        # booted. The guest's kernel decides what the host may do, so the domain has no rule for
        # apps' data and none that writes the system.
        rc = (Path(__file__).with_name("dsa-channeld.rc")).read_text()
        self.assertIn("on property:sys.boot_completed=1\n    start dsa_files", rc)
        service = rc[rc.index("service dsa_files"):]
        service = service[:service.index("\n\n")]
        self.assertIn("service dsa_files /vendor/bin/dsa-channeld --guest-files", service)
        self.assertIn("user media_rw", service)
        self.assertIn("seclabel u:r:dsa_files:s0", service)
        self.assertIn("oneshot", service)
        self.assertNotIn("WebDAV", rc)
        self.assertEqual(make_image.HOST_PROGRAM_DEVICES["files"],
                         ("dsa_host_files_device", "0600 media_rw media_rw"))
        files = (Path(__file__).parent / "sepolicy/files.cil").read_text()
        self.assertIn("(allow dsa_files dsa_host_files_device (chr_file (open read write ioctl getattr)))", files)
        rules = re.findall(r"\(allow dsa_files (\S+) \((\S+) \(([^)]*)\)\)\)", files)
        self.assertNotIn("app_data_file", [label for label, _, _ in rules])
        self.assertNotIn("dsa_files_prop", files)
        for label, kind, permissions in rules:
            if label in ("rootfs", "system_file", "system_data_root_file"):
                self.assertFalse({"write", "create", "add_name", "remove_name", "unlink", "setattr"}
                                 & set(permissions.split()), (label, kind, permissions))
        memory = (Path(__file__).parent / "sepolicy/memory.cil").read_text()
        self.assertIn("(typeattributeset dev_type (dsa_host_files_device))", memory)

    def test_nfr1_the_server_of_androids_files_starts_again_when_the_host_waits_for_it(self):
        rc = (Path(__file__).with_name("dsa-channeld.rc")).read_text()
        # restart, not start: one that is still ending would count as running, and end.
        self.assertIn("on property:vendor.dsa.file_server=*\n    restart dsa_files\n", rc)
        contexts = make_image.update_vendor_property_contexts("")
        self.assertIn("vendor.dsa.file_server u:object_r:dsa_file_server_prop:s0 exact uint", contexts)
        files = (Path(__file__).parent / "sepolicy/files.cil").read_text()
        self.assertEqual(re.findall(r"\(allow (\S+) dsa_file_server_prop \(property_service \(set\)\)\)", files),
                         ["dsa_channeld"])
        source = (Path(__file__).parent.parent / "channeld/src/guest_files.rs").read_text(encoding="utf-8")
        self.assertIn(f'PROPERTY: &str = "{make_image.FILE_SERVER_PROPERTY}"', source)

    def test_fr20_the_image_has_adbd_listen_inside_android_and_the_property_that_starts_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n(type adbd)\n")
                archive.writestr("SYSTEM/build.prop", "persist.adb.tcp.port=5555\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn("(type dsa_adb_prop)", policy)
                props = archive.read("SYSTEM/build.prop").decode()
                self.assertNotIn("persist.adb.tcp.port", props)
                self.assertIn("service.adb.listen_addrs=localabstract:dsa-adb", props)


class DeviceIdentityTests(unittest.TestCase):
    """The image reports DSA's device identity, and takes the one a user chose at boot."""

    CUTTLEFISH = (
        "ro.product.system.brand=Android\n"
        "ro.product.system.model=mainline\n"
        "ro.product.vendor.manufacturer=Google\n"
        "ro.product.vendor.model=Cuttlefish x86_64 phone 64-bit only\n"
        "ro.product.vendor.device=vsoc_x86_64_only\n"
        "ro.product.vendor.name=aosp_cf_x86_64_only_phone\n"
        "ro.product.board=cutf\n"
        "ro.product.first_api_level=36\n"
        "ro.build.product=vsoc_x86_64_only\n"
        "ro.build.flavor=aosp_cf_x86_64_only_phone-userdebug\n"
        "ro.build.description=aosp_cf_x86_64_only_phone-userdebug 16 BP4A 15581820 test-keys\n"
        "ro.build.display.id=aosp_cf_x86_64_only_phone-userdebug 16 BP4A 15581820\n"
        "ro.build.characteristics=default\n"
        "ro.build.fingerprint=generic/aosp_cf_x86_64_only_phone/vsoc_x86_64_only:16/BP4A/15581820:userdebug/test-keys\n"
    )

    def props(self, text):
        return dict(line.split("=", 1) for line in text.splitlines()
                    if "=" in line and not line.startswith(("#", "import ")))

    def test_fr17_every_identity_property_is_dsas(self):
        props = self.props(make_image.edit_props(self.CUTTLEFISH))
        self.assertEqual(props["ro.product.system.brand"], "DSA")
        self.assertEqual(props["ro.product.system.model"], "Desktop Subsystem for Android")
        self.assertEqual(props["ro.product.vendor.manufacturer"], "thisisthepy")
        self.assertEqual(props["ro.product.vendor.device"], "dsa_x86_64")
        self.assertEqual(props["ro.product.vendor.name"], "dsa_x86_64")
        self.assertEqual(props["ro.build.product"], "dsa_x86_64")
        self.assertEqual(props["ro.build.flavor"], "dsa_x86_64-user")
        self.assertEqual(props["ro.build.description"], "dsa_x86_64-user 16 BP4A 15581820 test-keys")
        self.assertEqual(props["ro.build.display.id"], "BP4A")
        self.assertEqual(props["ro.build.characteristics"], "tablet")
        self.assertEqual(props["ro.build.fingerprint"],
                         "DSA/dsa_x86_64/dsa_x86_64:16/BP4A/15581820:user/test-keys")
        # What is not identity stays.
        self.assertEqual(props["ro.product.board"], "cutf")
        self.assertEqual(props["ro.product.first_api_level"], "36")
        for value in props.values():
            for old in ("Cuttlefish", "vsoc_", "aosp_cf_", "userdebug"):
                self.assertNotIn(old, value)

    def test_fr17_dlkm_and_ramdisk_props_get_the_identity_and_the_tag(self):
        text = ("ro.product.bootimage.model=Cuttlefish x86_64 phone 64-bit only\n"
                "ro.bootimage.build.fingerprint=generic/aosp_cf/vsoc:16/BP4A/1:userdebug/test-keys\n")
        props = self.props(make_image.edit_identity(text, build_tag="dsaab"))
        self.assertEqual(props["ro.product.bootimage.model"], "Desktop Subsystem for Android")
        self.assertEqual(props["ro.bootimage.build.fingerprint"],
                         "DSA/dsa_x86_64/dsa_x86_64:16/BP4A/1.dsaab:user/test-keys")
        self.assertIn("VENDOR_DLKM/etc/build.prop", make_image.IDENTITY_PROP_FILES)
        self.assertIn("INIT_BOOT/RAMDISK/system/etc/ramdisk/build.prop", make_image.IDENTITY_PROP_FILES)
        self.assertIn("BOOT/RAMDISK/system/etc/ramdisk/build.prop", make_image.IDENTITY_PROP_FILES)

    def test_fr17_the_product_props_import_the_identity_the_boot_carries(self):
        text = make_image.edit_props("ro.product.product.brand=Android\n", product=True)
        lines = text.splitlines()
        imports = [line for line in lines if line.startswith("import ")]
        prop = "/second_stage_resources/system/etc/ramdisk/build.prop"
        for key in ["ro.product.*", "ro.build.characteristics", "ro.build.fingerprint",
                    "ro.system.build.fingerprint", "ro.vendor.build.fingerprint", "ro.soc.*"]:
            self.assertIn(f"import {prop} {key}", imports)
        # The imports come last, so they win over every value read before them.
        self.assertTrue(all(line.startswith(("import ", "#")) for line in lines[-len(imports):]))
        self.assertIn("ro.build.characteristics=tablet", lines)
        self.assertEqual(make_image.PRODUCT_PROP_FILE, "PRODUCT/etc/build.prop")
        self.assertIn(make_image.PRODUCT_PROP_FILE, make_image.PROP_FILES)
        self.assertNotIn("import ", make_image.edit_props("ro.product.system.brand=Android\n"))

    def test_fr17_image_json_names_the_build_the_host_composes_fingerprints_from(self):
        system = ("ro.build.version.release_or_codename=16\nro.build.id=BP4A\n"
                  "ro.build.version.incremental=15581820.dsaab\nro.build.tags=release-keys\n")
        self.assertEqual(make_image.image_identity(system),
                         {"release": "16", "id": "BP4A", "incremental": "15581820.dsaab",
                          "tags": "release-keys"})


BOOTCLASSPATH = ("/apex/com.android.art/javalib/core-oj.jar:/system/framework/framework.jar:"
                 "/apex/com.android.adservices/javalib/framework-adservices.jar:"
                 "/apex/com.android.wifi/javalib/framework-wifi.jar")
SETTINGS_CONTEXT = ("PCL[]{PCL[/system/framework/org.apache.http.legacy.jar*3144028450]#"
                    "PCL[/system_ext/framework/androidx.window.extensions.jar*1635530414]}")


def fake_odex(**keys):
    """An odex whose oat header holds the given key-value store, padded like the real ones."""
    store = b"".join(k.encode() + b"\0" + v.encode() + b"\0" + b"\0" * 7 for k, v in sorted(keys.items()))
    return b"\x7fELF" + b"\0" * 60 + b"oat\n275\0" + b"\0" * 64 + store


def fake_vdex(checksums):
    """A vdex with only its checksum section."""
    header = b"vdex027\0" + struct.pack("<I", 1)
    offset = len(header) + 12
    return header + struct.pack("<III", 0, offset, 4 * len(checksums)) + struct.pack(
        f"<{len(checksums)}I", *checksums)


WINDOW_LIBRARIES = [("androidx.window.extensions", False), ("androidx.window.sidecar", False)]


def app_manifest(libraries=(), target=37):
    """The compiled manifest of an app that targets the SDK `target` and asks for `libraries`,
    [(name, whether it cannot do without)]."""
    return compiled_xml(("manifest", [("", "package", "an.app")], [
        ("uses-sdk", [(ANDROID_NS, "targetSdkVersion", str(target))], []),
        ("application", [(ANDROID_NS, "name", ".App")], [
            ("uses-library", [(ANDROID_NS, "name", name)]
             + ([] if required else [(ANDROID_NS, "required", "false")]), [])
            for name, required in libraries]),
    ]))


def fake_apk(*dexes, libraries=(), target=37):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as z:
        for i, content in enumerate(dexes):
            z.writestr("classes.dex" if i == 0 else f"classes{i + 1}.dex", content)
        z.writestr("AndroidManifest.xml", app_manifest(libraries, target))
    return buffer.getvalue()


def library_files():
    """The shared libraries of the Android 17 image, as its partitions say and hold them."""
    def permissions(*libraries):
        return ("<permissions>" + "".join(f'<library name="{name}" file="{file}"{more} />'
                                          for name, file, more in libraries) + "</permissions>").encode()
    framework = "/system/framework/"
    jars = {"android.test.base": "", "android.test.mock": ' dependency="android.test.base"',
            "android.test.runner": ' dependency="android.test.base:android.test.mock"',
            "org.apache.http.legacy": "", "android.hidl.base-V1.0-java": "",
            "android.hidl.manager-V1.0-java": ' dependency="android.hidl.base-V1.0-java"'}
    window = ["androidx.window.extensions", "androidx.window.sidecar"]
    return {
        "SYSTEM/etc/permissions/platform.xml": permissions(
            *[(name, f"{framework}{name}.jar", more) for name, more in jars.items()],
            ("an.absent.library", f"{framework}an.absent.library.jar", ""),
            ("a.boot.library", f"{framework}a.boot.library.jar", ' on-bootclasspath-since="31"')),
        "SYSTEM/framework/a.boot.library.jar": b"jar",
        **{f"SYSTEM/framework/{name}.jar": b"jar" for name in jars},
        "SYSTEM_EXT/etc/permissions/androidx.window.xml": permissions(
            *[(name, f"/system_ext/framework/{name}.jar", "") for name in window]),
        **{f"SYSTEM_EXT/framework/{name}.jar": b"jar" for name in window},
        "SYSTEM/build.prop": b"ro.build.version.sdk=37\nro.build.version.known_codenames=Baklava\n",
    }


class SharedLibraryTests(unittest.TestCase):
    """The shared libraries an odex is compiled for are the ones PackageManager loads the app
    with, in its order: ART refuses the odex otherwise."""

    EXTENSIONS = "PCL[/system_ext/framework/androidx.window.extensions.jar]"
    SIDECAR = "PCL[/system_ext/framework/androidx.window.sidecar.jar]"
    TEST_BASE = "PCL[/system/framework/android.test.base.jar]"
    LEGACY = "PCL[/system/framework/org.apache.http.legacy.jar]"

    def context(self, libraries=(), target=37, apex_files=None):
        files = library_files()
        return make_image.Device(set(files), files.__getitem__, apex_files).context(app_manifest(libraries, target))

    def test_fr5_an_app_without_libraries_has_an_empty_context(self):
        self.assertEqual(self.context(), "PCL[]")

    def test_fr5_the_apps_whose_odex_a_boot_refused_get_the_context_it_expected(self):
        # What artd expected of DsaGallery, DsaMusic and DsaClock, compiled for PCL[], and of
        # AvatarPicker, which the published build compiled for the same libraries with
        # android.test.base last (artd's GetBestInfo lines of a first boot of Android 17).
        self.assertEqual(self.context(WINDOW_LIBRARIES), f"PCL[]{{{self.EXTENSIONS}#{self.SIDECAR}}}")
        self.assertEqual(self.context(WINDOW_LIBRARIES, target=29),
                         f"PCL[]{{{self.TEST_BASE}#{self.EXTENSIONS}#{self.SIDECAR}}}")

    def test_fr5_the_libraries_an_app_cannot_do_without_come_first(self):
        # As the same boot had it for two apps that list org.apache.http.legacy last, one of
        # which cannot do without it.
        self.assertEqual(self.context(WINDOW_LIBRARIES + [("org.apache.http.legacy", True)]),
                         f"PCL[]{{{self.LEGACY}#{self.EXTENSIONS}#{self.SIDECAR}}}")
        self.assertEqual(self.context(WINDOW_LIBRARIES + [("org.apache.http.legacy", False)]),
                         f"PCL[]{{{self.EXTENSIONS}#{self.SIDECAR}#{self.LEGACY}}}")

    def test_fr5_a_library_brings_the_ones_it_needs(self):
        mock = f"PCL[/system/framework/android.test.mock.jar]{{{self.TEST_BASE}}}"
        self.assertEqual(self.context([("android.test.runner", True)]),
                         f"PCL[]{{{self.TEST_BASE}#{mock}#PCL[/system/framework/android.test.runner.jar]"
                         f"{{{self.TEST_BASE}#{mock}}}}}")

    def test_fr5_a_library_the_device_lacks_is_left_out_or_keeps_the_app_out(self):
        self.assertEqual(self.context([("an.absent.library", False)]), "PCL[]")
        self.assertIsNone(self.context([("an.absent.library", True)]))

    def test_fr5_a_library_on_the_boot_class_path_is_not_loaded_again(self):
        self.assertEqual(self.context([("a.boot.library", True)]), "PCL[]")

    def test_fr5_an_apex_brings_libraries_of_its_own(self):
        jar = "/apex/com.android.x/javalib/x.jar"
        apex_files = {"/apex/com.android.x/etc/permissions/x.xml":
                      f'<permissions><library name="x" file="{jar}"/></permissions>'.encode()}
        self.assertEqual(self.context([("x", False)], apex_files=apex_files), "PCL[]")
        apex_files[jar] = None
        self.assertEqual(self.context([("x", False)], apex_files=apex_files), f"PCL[]{{PCL[{jar}]}}")

    def test_fr5_an_attribute_without_a_name_is_known_by_its_resource(self):
        # aapt2 can strip the names of a manifest's attributes; what is left is a resource map.
        axml = app_manifest([("org.apache.http.legacy", False)])
        strings = make_image.xml_strings(axml, 8)
        wanted = {"name": 0x01010003, "required": 0x0101028E, "targetSdkVersion": 0x01010270}
        resources = struct.pack(f"<{len(strings)}I", *[wanted.get(s, 0) for s in strings])
        (pool,) = struct.unpack_from("<I", axml, 12)
        chunk = struct.pack("<HHI", 0x0180, 8, 8 + len(resources)) + resources
        for name in wanted:
            axml = axml.replace(name.encode() + b"\0", b"?" * len(name) + b"\0")
        mapped = axml[:8 + pool] + chunk + axml[8 + pool:]
        mapped = mapped[:4] + struct.pack("<I", len(mapped)) + mapped[8:]
        files = library_files()
        self.assertEqual(make_image.Device(set(files), files.__getitem__).context(mapped),
                         f"PCL[]{{{self.LEGACY}}}")


class CompiledSystemAppTests(unittest.TestCase):
    """The system apps users open are compiled when the image is made, so their screens do
    not open interpreted (the first visible response to a click)."""

    def test_fr5_settings_and_the_apps_users_open_are_compiled(self):
        for apk in ["SYSTEM_EXT/priv-app/Settings/Settings.apk",
                    "SYSTEM/priv-app/DocumentsUI/DocumentsUI.apk",
                    "SYSTEM/priv-app/PackageInstaller/PackageInstaller.apk",
                    "PRODUCT/app/webview/webview.apk",
                    make_image.AGENT_APK]:
            self.assertIn(apk, make_image.COMPILED_APPS)

    def test_fr5_settings_is_compiled_with_speed_and_others_follow_their_profile(self):
        self.assertEqual(make_image.compiler_filter(make_image.SETTINGS_APP, True), "speed")
        self.assertEqual(make_image.compiler_filter(make_image.SETTINGS_APP, False), "speed")
        docs = "SYSTEM/priv-app/DocumentsUI/DocumentsUI.apk"
        self.assertEqual(make_image.compiler_filter(docs, True), "speed-profile")
        self.assertEqual(make_image.compiler_filter(docs, False), "speed")

    def test_fr5_oat_header_keys_are_read(self):
        keys = make_image.oat_key_values(fake_odex(**{
            "bootclasspath": BOOTCLASSPATH, "bootclasspath-checksums": "i;2/cb8fc4a6:i;2/f8c5165e",
            "classpath": SETTINGS_CONTEXT, "compiler-filter": "speed", "compilation-reason": "prebuilt"}))
        self.assertEqual(keys["compiler-filter"], "speed")
        self.assertEqual(keys["classpath"], SETTINGS_CONTEXT)
        self.assertEqual(keys["bootclasspath"], BOOTCLASSPATH)
        self.assertEqual(keys["bootclasspath-checksums"], "i;2/cb8fc4a6:i;2/f8c5165e")

    def test_fr5_vdex_checksums_match_the_apk_dex_crcs(self):
        apk = fake_apk(b"dex\n035\0first", b"dex\n035\0second", b"dex\n035\0third")
        crcs = [zlib.crc32(b"dex\n035\0first"), zlib.crc32(b"dex\n035\0second"), zlib.crc32(b"dex\n035\0third")]
        self.assertEqual(make_image.apk_dex_checksums(apk), crcs)
        self.assertEqual(make_image.vdex_checksums(fake_vdex(crcs)), crcs)

    def test_fr5_odex_sits_beside_the_apk_for_x86_64(self):
        self.assertEqual(make_image.oat_files(make_image.SETTINGS_APP), (
            "SYSTEM_EXT/priv-app/Settings/oat/x86_64/Settings.odex",
            "SYSTEM_EXT/priv-app/Settings/oat/x86_64/Settings.vdex"))
        self.assertEqual(make_image.device_path("PRODUCT/app/webview/webview.apk"),
                         "/product/app/webview/webview.apk")

    def test_fr5_compiled_files_are_in_the_partition_filesystem_config(self):
        config, rules = make_image.oat_filesystem_config("SYSTEM/priv-app/DocumentsUI/DocumentsUI.apk")
        self.assertEqual(config, "META/filesystem_config.txt")
        self.assertEqual(rules, [
            "system/priv-app/DocumentsUI/oat 0 0 755 capabilities=0x0",
            "system/priv-app/DocumentsUI/oat/x86_64 0 0 755 capabilities=0x0",
            "system/priv-app/DocumentsUI/oat/x86_64/DocumentsUI.odex 0 0 644 capabilities=0x0",
            "system/priv-app/DocumentsUI/oat/x86_64/DocumentsUI.vdex 0 0 644 capabilities=0x0",
        ])
        config, _ = make_image.oat_filesystem_config(make_image.SETTINGS_APP)
        self.assertEqual(config, "META/system_ext_filesystem_config.txt")

    def test_fr5_class_loader_context_opens_host_copies_and_stores_device_paths(self):
        host, stored = make_image.class_loader_contexts(SETTINGS_CONTEXT, Path("/w/root"))
        self.assertEqual(stored, "PCL[]{PCL[/system/framework/org.apache.http.legacy.jar]#"
                                 "PCL[/system_ext/framework/androidx.window.extensions.jar]}")
        self.assertEqual(host, "PCL[]{PCL[/w/root/system/framework/org.apache.http.legacy.jar]#"
                               "PCL[/w/root/system_ext/framework/androidx.window.extensions.jar]}")
        self.assertEqual(make_image.class_loader_contexts("PCL[]", Path("/w/root")), ("PCL[]", "PCL[]"))

    def test_fr5_boot_image_is_the_primary_image_and_its_extension(self):
        self.assertEqual(
            make_image.boot_image_locations(BOOTCLASSPATH, "i;2/cb8fc4a6:i;2/f8c5165e"),
            ["/system/framework/boot.art", "/system/framework/boot-framework-adservices.art"])
        with self.assertRaises(ValueError):
            make_image.boot_image_locations(BOOTCLASSPATH, "")

    def test_fr5_boot_class_path_apex_jars_come_from_their_apexes(self):
        names = {"SYSTEM/apex/com.android.art.capex", "SYSTEM/apex/com.android.adservices.apex",
                 "SYSTEM/apex/com.android.wifi.apex"}
        self.assertEqual(make_image.apex_jar_sources(BOOTCLASSPATH, names), {
            "com.android.art": "SYSTEM/apex/com.android.art.capex",
            "com.android.adservices": "SYSTEM/apex/com.android.adservices.apex",
            "com.android.wifi": "SYSTEM/apex/com.android.wifi.apex",
        })
        with self.assertRaises(ValueError):
            make_image.apex_jar_sources(BOOTCLASSPATH, names - {"SYSTEM/apex/com.android.wifi.apex"})

    def test_fr5_dex2oat_targets_the_guest_x86_64_boot_image_as_a_factory_build(self):
        contexts = make_image.class_loader_contexts(SETTINGS_CONTEXT, Path("/r"))
        cmd = make_image.dex2oat_command(
            "dex2oatd64", "/o/Settings.apk", "/system_ext/priv-app/Settings/Settings.apk",
            "/o/Settings.odex", Path("/r"), BOOTCLASSPATH,
            ["/system/framework/boot.art", "/system/framework/boot-framework-adservices.art"],
            contexts, "speed", extra=["--runtime-arg", "-Xgc:CMC"])
        self.assertIn("--instruction-set=x86_64", cmd)
        self.assertIn("--compiler-filter=speed", cmd)
        self.assertIn("--compilation-reason=prebuilt", cmd)
        self.assertIn("--dex-location=/system_ext/priv-app/Settings/Settings.apk", cmd)
        self.assertIn("--oat-location=/system_ext/priv-app/Settings/oat/x86_64/Settings.odex", cmd)
        self.assertIn("-Xbootclasspath-locations:" + BOOTCLASSPATH, cmd)
        self.assertIn("-Xbootclasspath:/r/apex/com.android.art/javalib/core-oj.jar:/r/system/framework/framework.jar:"
                      "/r/apex/com.android.adservices/javalib/framework-adservices.jar:"
                      "/r/apex/com.android.wifi/javalib/framework-wifi.jar", cmd)
        self.assertIn("--boot-image=/r/system/framework/boot.art:/r/system/framework/boot-framework-adservices.art", cmd)
        self.assertIn(f"--stored-class-loader-context={contexts[1]}", cmd)
        self.assertIn("-Xgc:CMC", cmd)
        # dex2oat's heap must fit in the low 4 GiB: -Xmx2g aborted on the CI runner.
        self.assertIn("-Xmx512m", cmd)
        self.assertFalse(any(a.startswith("--profile-file") for a in cmd))
        with_profile = make_image.dex2oat_command(
            "dex2oatd64", "/o/D.apk", "/system/priv-app/D/D.apk", "/o/D.odex", Path("/r"), BOOTCLASSPATH,
            ["/system/framework/boot.art"], ("PCL[]", "PCL[]"), "speed-profile", profile="/o/D.prof")
        self.assertIn("--profile-file=/o/D.prof", with_profile)

    LIBRARIES = [("org.apache.http.legacy", True), ("androidx.window.extensions", False)]

    def _image(self, apk, odex, vdex, framework_checksums="i;2/cb8fc4a6:i;2/f8c5165e"):
        buffer = io.BytesIO()
        odex_name, vdex_name = make_image.oat_files(make_image.SETTINGS_APP)
        with zipfile.ZipFile(buffer, "w") as z:
            z.writestr(make_image.SETTINGS_APP, apk)
            z.writestr(make_image.FRAMEWORK_ODEX, fake_odex(**{
                "bootclasspath": BOOTCLASSPATH, "bootclasspath-checksums": framework_checksums}))
            for name, data in library_files().items():
                z.writestr(name, data)
            if odex is not None:
                z.writestr(odex_name, odex)
            if vdex is not None:
                z.writestr(vdex_name, vdex)
        return zipfile.ZipFile(io.BytesIO(buffer.getvalue()))

    def _settings_odex(self, filter="speed", checksums="i;2/cb8fc4a6:i;2/f8c5165e", context=SETTINGS_CONTEXT):
        return fake_odex(**{"bootclasspath": BOOTCLASSPATH, "bootclasspath-checksums": checksums,
                            "classpath": context, "compiler-filter": filter,
                            "compilation-reason": "prebuilt"})

    def test_fr5_check_accepts_settings_compiled_for_its_own_dex(self):
        apk = fake_apk(b"dex\n035\0edited", b"dex\n035\0two", libraries=self.LIBRARIES)
        vdex = fake_vdex(make_image.apk_dex_checksums(apk))
        self.assertEqual(make_image.compiled_app_problems(self._image(apk, self._settings_odex(), vdex)), [])

    def test_fr5_check_rejects_settings_without_an_odex(self):
        apk = fake_apk(b"dex\n035\0edited", libraries=self.LIBRARIES)
        problems = make_image.compiled_app_problems(self._image(apk, None, None))
        self.assertTrue(any("not compiled" in p for p in problems), problems)

    def test_fr5_check_rejects_an_odex_made_for_the_unedited_dex(self):
        apk = fake_apk(b"dex\n035\0edited", libraries=self.LIBRARIES)
        vdex = fake_vdex([zlib.crc32(b"dex\n035\0original")])
        problems = make_image.compiled_app_problems(self._image(apk, self._settings_odex(), vdex))
        self.assertTrue(any("dex checksums" in p for p in problems), problems)

    def test_fr5_check_rejects_verify_another_boot_image_or_other_libraries(self):
        apk = fake_apk(b"dex\n035\0edited", libraries=self.LIBRARIES)
        vdex = fake_vdex(make_image.apk_dex_checksums(apk))
        for odex, words in [
            (self._settings_odex(filter="verify"), "not speed"),
            (self._settings_odex(filter="speed-profile"), "not speed"),
            (self._settings_odex(checksums="i;2/00000000:i;2/f8c5165e"), "boot image"),
            (self._settings_odex(context="PCL[]"), "shared libraries"),
        ]:
            problems = make_image.compiled_app_problems(self._image(apk, odex, vdex))
            self.assertTrue(any(words in p for p in problems), (words, problems))

    def test_fr14_a_remade_image_gets_a_revision_no_release_has(self):
        # The v0.1.9 image release rebuilt the images under 17.0.0-16373615-9 and replaced that
        # release's files: a host that had -9 saw no update, and its hashes changed under it.
        spec = {"version": "17.0.0-16373615-9", "build_id": "16373615", "revision": 9}
        arm = dict(spec, version="17.0.0-16373615-9-arm64")
        tags = ["android-17.0.0-16373615-9", "android-17.0.0-16373615-8",
                "android-17.0.0-16373615-12-arm64", "android-16.0.0-15581820-30", "v0.1.9"]
        self.assertEqual(make_image.next_revision(spec, tags), 10)
        self.assertEqual(make_image.next_revision(arm, tags), 13)
        # Nothing published yet: inputs.json's revision.
        self.assertEqual(make_image.next_revision(spec, []), 9)
        self.assertEqual(make_image.revised(spec, 10)["version"], "17.0.0-16373615-10")
        self.assertEqual(make_image.revised(spec, 10)["revision"], 10)
        self.assertEqual(make_image.revised(arm, 13)["version"], "17.0.0-16373615-13-arm64")
        with self.assertRaises(ValueError):
            make_image.revised(spec, 8)
        # The build number is the AOSP build times 100 plus the revision, so 100 is refused.
        with self.assertRaises(ValueError):
            make_image.revised(spec, 100)
        with self.assertRaises(ValueError):
            make_image.next_revision(spec, ["android-17.0.0-16373615-99"])

    def test_fr14_a_development_build_names_its_number_after_the_revision(self):
        spec = {"version": "17.0.0-16373615-9", "build_id": "16373615", "revision": 9}
        dev = make_image.as_development_build(make_image.revised(spec, 15), 42)
        self.assertEqual(dev["version"], "17.0.0-16373615-15-dev.42")
        # The build number the image gets is the revision's, unchanged.
        self.assertEqual(dev["revision"], 15)
        for bad in (0, -1, "7"):
            with self.assertRaises(ValueError):
                make_image.as_development_build(spec, bad)

    def test_fr15_the_image_revision_follows_the_channel(self):
        spec = {"version": "17.0.0-16373615-9", "build_id": "16373615", "revision": 9}
        arm = dict(spec, version="17.0.0-16373615-9-arm64")
        label = make_image.next_revision_label
        # After the stable -15: the stable -16, the pre-release -15.1, and a development
        # build of that pre-release.
        tags = ["android-17.0.0-16373615-14", "android-17.0.0-16373615-15", "v1.0.0",
                "android-16.0.0-15581820-15"]
        self.assertEqual(label(spec, tags, "stable"), "16")
        self.assertEqual(label(spec, tags, "prerelease"), "15.1")
        self.assertEqual(label(spec, tags, "development"), "15.1")
        # Pre-releases count up m on the newest n; the stable after them is the next n.
        tags += ["android-17.0.0-16373615-15.1", "android-17.0.0-16373615-15.2"]
        self.assertEqual(label(spec, tags, "prerelease"), "15.3")
        self.assertEqual(label(spec, tags, "stable"), "16")
        tags += ["android-17.0.0-16373615-16"]
        self.assertEqual(label(spec, tags, "prerelease"), "16.1")
        # Each architecture counts its own.
        self.assertEqual(label(arm, tags, "prerelease"), "9.1")
        self.assertEqual(label(arm, tags + ["android-17.0.0-16373615-15.4-arm64"], "stable"), "16")
        with self.assertRaises(ValueError):
            label(spec, tags, "beta")

        # The versions each revision names, and the build number, which carries n alone.
        pre = make_image.revised(spec, "15.1")
        self.assertEqual(pre["version"], "17.0.0-16373615-15.1")
        self.assertEqual(pre["revision"], 15)
        self.assertEqual(make_image.revised(arm, "15.2")["version"], "17.0.0-16373615-15.2-arm64")
        self.assertEqual(make_image.revised(spec, "16")["version"], "17.0.0-16373615-16")
        dev = make_image.as_development_build(pre, 12)
        self.assertEqual(dev["version"], "17.0.0-16373615-15.1-dev.12")
        self.assertEqual(dev["revision"], 15)
        arm_dev = make_image.as_development_build(make_image.revised(arm, "15.1"), 12)
        self.assertEqual(arm_dev["version"], "17.0.0-16373615-15.1-dev.12-arm64")
        for bad in ("15.0", "15.x", "", "1.2.3", True):
            with self.assertRaises(ValueError):
                make_image.revised(spec, bad)

        # The workflow asks for the revision of the run's image channel.
        workflow = (Path(make_image.__file__).resolve().parents[4] / ".github/workflows/release-image.yml").read_text()
        self.assertIn('--next-revision --channel "$IMAGE_CHANNEL"', workflow)

    def test_fr14_the_release_publishes_each_image_under_a_new_revision(self):
        workflow = (Path(make_image.__file__).resolve().parents[4] / ".github/workflows/release-image.yml").read_text()
        self.assertIn("make-image.py --major ${{ matrix.android }} --arch ${{ matrix.arch }} --next-revision", workflow)
        self.assertIn("--revision ${{ steps.revision.outputs.revision }}", workflow)
        self.assertNotIn('gh release upload "$tag"', workflow)

    def test_fr5_inputs_pin_the_build_dexpreopt_tools(self):
        inputs = json.loads((Path(make_image.__file__).parent / "inputs.json").read_text())
        for image in inputs["images"]:
            tools = image["files"]["dexpreopt_tools"]
            self.assertEqual(tools["name"], "dexpreopt_tools.zip")
            self.assertRegex(tools["sha256"], r"^[0-9a-f]{64}$")
        fetch = (Path(make_image.__file__).parent / "fetch.sh").read_text()
        self.assertIn(".files | keys[]", fetch)


ANDROID_ID = 0x010100D0
ANDROID_PADDING_TOP = 0x010100D7
ANDROID_PADDING_BOTTOM = 0x010100D9
ANDROID_VISIBILITY = 0x010100DC
ANDROID_CLIP_TO_PADDING = 0x010100EB
RECYCLER_VIEW = "androidx.recyclerview.widget.RecyclerView"
TYPE_REFERENCE, TYPE_DIMENSION, TYPE_INT_DEC, TYPE_BOOLEAN = 0x01, 0x05, 0x10, 0x12
TYPE_ATTRIBUTE = 0x02


def compiled_layout(root):
    """Compiles a layout, (tag, [(name, resource id, type, data)], [children]), the way aapt2
    lays one out: the framework attribute names first in the string pool, with their
    resource ids in the resource map, and each element's attributes in resource id order."""
    attributes = {}

    def collect(node):
        tag, attrs, children = node
        for name, resource_id, _, _ in attrs:
            attributes[resource_id] = name
        for child in children:
            collect(child)

    collect(root)
    strings = [attributes[i] for i in sorted(attributes)]

    def index(text):
        if text not in strings:
            strings.append(text)
        return strings.index(text)

    index("android")
    index(ANDROID_NS)
    data, offsets = b"", []

    def element(node):
        tag, attrs, children = node
        body = struct.pack("<IIHHHHHH", 0xFFFFFFFF, index(tag), 20, 20, len(attrs),
                           1 + [a[1] for a in sorted(attrs, key=lambda a: a[1])].index(ANDROID_ID)
                           if any(a[1] == ANDROID_ID for a in attrs) else 0, 0, 0)
        for name, resource_id, kind, value in sorted(attrs, key=lambda a: a[1]):
            body += struct.pack("<IIIHBBI", index(ANDROID_NS), index(name), 0xFFFFFFFF, 8, 0, kind, value)
        start = struct.pack("<HHIII", 0x0102, 16, 16 + len(body), 1, 0xFFFFFFFF) + body
        end_body = struct.pack("<II", 0xFFFFFFFF, index(tag))
        end = struct.pack("<HHIII", 0x0103, 16, 16 + len(end_body), 1, 0xFFFFFFFF) + end_body
        return start + b"".join(element(child) for child in children) + end

    elements_data = element(root)
    for text in strings:
        offsets.append(len(data))
        encoded = text.encode("utf-8")
        data += bytes([len(text), len(encoded)]) + encoded + b"\0"
    data += b"\0" * (-len(data) % 4)
    strings_start = 28 + 4 * len(strings)
    pool = struct.pack("<HHIIIIII", 0x0001, 28, strings_start + len(data), len(strings), 0, 0x100,
                       strings_start, 0)
    pool += b"".join(struct.pack("<I", offset) for offset in offsets) + data
    ids = [i for i in sorted(attributes)]
    resource_map = struct.pack("<HHI", 0x0180, 8, 8 + 4 * len(ids)) + struct.pack(f"<{len(ids)}I", *ids)
    namespace = struct.pack("<II", index("android"), index(ANDROID_NS))
    ns_start = struct.pack("<HHIII", 0x0100, 16, 24, 1, 0xFFFFFFFF) + namespace
    ns_end = struct.pack("<HHIII", 0x0101, 16, 24, 1, 0xFFFFFFFF) + namespace
    tree = pool + resource_map + ns_start + elements_data + ns_end
    return struct.pack("<HHI", 0x0003, 8, 8 + len(tree)) + tree


def layout_attributes(axml):
    """[(tag, id index, [(name, type, data)])] of each element in a compiled layout, in order."""
    strings = make_image.xml_strings(axml, 8)
    found = []
    offset = 8
    while offset < len(axml):
        chunk_type, header_size, size = struct.unpack_from("<HHI", axml, offset)
        if chunk_type == 0x0102:
            _, name, start, attribute_size, count, id_index = struct.unpack_from("<IIHHHH", axml, offset + header_size)
            attrs = []
            for i in range(count):
                _, attribute, _, _, _, kind, value = struct.unpack_from(
                    "<IIIHBBI", axml, offset + header_size + start + i * attribute_size)
                attrs.append((strings[attribute], kind, value))
            found.append((strings[name], id_index, attrs))
        offset += size
    return found


def dp(value):
    return value << 8 | 0x01


ALL_APPS_LAYOUT = ("androidx.constraintlayout.widget.ConstraintLayout", [], [
    (RECYCLER_VIEW, [("id", ANDROID_ID, TYPE_REFERENCE, 0x7F0A00DA),
                     ("visibility", ANDROID_VISIBILITY, TYPE_INT_DEC, 1),
                     ("clipToPadding", ANDROID_CLIP_TO_PADDING, TYPE_BOOLEAN, 0)], []),
    ("LinearLayout", [("id", ANDROID_ID, TYPE_REFERENCE, 0x7F0A07E9),
                      ("paddingTop", ANDROID_PADDING_TOP, TYPE_DIMENSION, dp(12)),
                      ("paddingBottom", ANDROID_PADDING_BOTTOM, TYPE_DIMENSION, dp(12))], []),
])
PREFERENCE_LIST_LAYOUT = (RECYCLER_VIEW, [("id", ANDROID_ID, TYPE_REFERENCE, 0x7F0A03AB),
                                          ("paddingTop", ANDROID_PADDING_TOP, TYPE_DIMENSION, dp(0)),
                                          ("paddingBottom", ANDROID_PADDING_BOTTOM, TYPE_DIMENSION, dp(0)),
                                          ("clipToPadding", ANDROID_CLIP_TO_PADDING, TYPE_BOOLEAN, 0)], [])

TOP_LEVEL_SETTINGS = "Lcom/android/settings/homepage/TopLevelSettings;"
FREEFORM_WINDOW = f"{TOP_LEVEL_SETTINGS}->isRunningInFreeformWindow"


def top_level_settings_dex():
    """Android 16's and Android 17's TopLevelSettings methods that set the home list's padding,
    as d8 compiled them in Settings.apk, cut down to the instructions that matter."""
    methods = [
        (TOP_LEVEL_SETTINGS, "onCreateRecyclerView", "LLLL"),
        ("Landroidx/preference/PreferenceFragmentCompat;", "onCreateRecyclerView", "LLLL"),
        ("Landroid/view/ViewGroup;", "setVerticalScrollBarEnabled", "VZ"),
        ("Landroid/view/ViewGroup;", "setPadding", "VIIII"),
        (TOP_LEVEL_SETTINGS, "isRunningInFreeformWindow", "ZL"),
        ("Landroid/view/View;", "getRootWindowInsets", "L"),
        ("Landroid/view/WindowInsets$Type;", "captionBar", "I"),
        ("Landroid/view/WindowInsets;", "isVisible", "ZI"),
    ]
    on_create_recycler_view = bytes.fromhex(
        "6f400100 1032"  # invoke-super {v0, v1, v2, v3}, PreferenceFragmentCompat.onCreateRecyclerView
        "0c01"  # move-result-object v1
        "1202"  # const/4 v2, 0
        "6e200200 2100"  # invoke-virtual {v1, v2}, setVerticalScrollBarEnabled
        "6e520300 0102"  # invoke-virtual {v1, v0, v2, v0, v2}, setPadding (0, 0, 0, 0 on Android 16)
        "1101"  # return-object v1
    )
    is_running_in_freeform_window = bytes.fromhex(
        "6e100500 0100"  # invoke-virtual {v1}, getRootWindowInsets
        "0c00"  # move-result-object v0
        "38000b00"  # if-eqz v0, :none
        "71000600 0000"  # invoke-static {}, captionBar
        "0a01"  # move-result v1
        "6e200700 1000"  # invoke-virtual {v0, v1}, isVisible
        "0a00"  # move-result v0
        "0f00"  # return v0
        "1200"  # :none const/4 v0, 0
        "0f00"  # return v0
    )
    return dex_file(methods, {0: (4, on_create_recycler_view), 4: (2, is_running_in_freeform_window)})




LIST_END = dp(16)
PREFERENCE_LIST = "res/layout/preference_recyclerview.xml"
ALL_APPS_LIST = "res/layout/manage_applications_apps.xml"
RUNNING_SERVICES_LIST = "res/layout/running_processes_view.xml"
TRUSTED_CREDENTIALS_LIST = "res/layout/trusted_credential_list_container.xml"
RUNNING_SERVICE_PAGE = "res/layout/running_service_details.xml"
ANDROID_LAYOUT_HEIGHT = 0x010100F5
NESTED_SCROLL_VIEW = "androidx.core.widget.NestedScrollView"
# Running services' and Trusted credentials' lists, cut down: a ListView that names neither
# its bottom padding nor whether it clips to it.
LIST_VIEW_LAYOUT = ("LinearLayout", [], [
    ("ListView", [("id", ANDROID_ID, TYPE_REFERENCE, 0x0102000A),
                  ("layout_height", ANDROID_LAYOUT_HEIGHT, TYPE_INT_DEC, 0xFFFFFFFF)], []),
    ("TextView", [("id", ANDROID_ID, TYPE_REFERENCE, 0x01020004)], []),
])
# A running service's page: a scroll view that does not clip to a padding it does not set.
SCROLL_PAGE_LAYOUT = (NESTED_SCROLL_VIEW, [("clipToPadding", ANDROID_CLIP_TO_PADDING, TYPE_BOOLEAN, 0)], [
    ("LinearLayout", [("id", ANDROID_ID, TYPE_REFERENCE, 0x7F0A0001)], []),
])

COMPOSE_PADDING = "Landroidx/compose/foundation/layout/PaddingValues;"
VERTICAL_PADDING = ("Lcom/android/settingslib/spa/framework/compose/VerticalPaddingValues;"
                    "->calculateBottomPadding-D9Ej5fM")
SEARCH_SCAFFOLD = "Lcom/android/settingslib/spa/widget/scaffold/SearchScaffoldKt;"


def compose_padding_dex(search_lambda="SearchScaffold$lambda$12"):
    """The code of SettingsLib's two Compose scaffolds that reads the padding below a page's
    content, as d8 compiled it in Settings.apk, cut down to the instructions that matter. The
    compiler names SearchScaffold's lambda as it likes (`search_lambda`)."""
    vertical, _ = VERTICAL_PADDING.split("->")
    methods = [
        (vertical, "calculateBottomPadding-D9Ej5fM", "F"),
        (COMPOSE_PADDING, "calculateBottomPadding-D9Ej5fM", "F"),
        (SEARCH_SCAFFOLD, search_lambda, "LL"),
        ("Landroidx/compose/ui/unit/Dp;", "box-impl", "LF"),
        (SEARCH_SCAFFOLD, "SearchScaffold", "V"),
        (COMPOSE_PADDING, "calculateTopPadding-D9Ej5fM", "F"),
    ]
    calculate_bottom_padding = bytes.fromhex(
        "54000000"  # iget-object v0, v0, paddingValues
        "721001000000"  # invoke-interface {v0}, PaddingValues.calculateBottomPadding
        "0a00"  # move-result v0
        "0f00"  # return v0
    )
    search_content = bytes.fromhex(
        "721005000300"  # invoke-interface {v3}, PaddingValues.calculateTopPadding
        "0a02"  # move-result v2
        "721001000300"  # invoke-interface {v3}, PaddingValues.calculateBottomPadding
        "0a03"  # move-result v3
        "711003000300"  # invoke-static {v3}, Dp.box-impl
        "0c03"  # move-result-object v3
        "1103"  # return-object v3
    )
    return dex_file(methods, {0: (1, calculate_bottom_padding), 2: (4, search_content), 4: (1, bytes.fromhex("0e00"))},
                    fields=[(vertical, "paddingValues", COMPOSE_PADDING)])


class ListBottomRoomTests(unittest.TestCase):
    """Every Settings page keeps the home page's 16 dp below its last row, inside what it
    scrolls: a task has no navigation bar inset, which is all a page opened from the home page
    takes that room from, so its last card sat on the window's bottom edge."""

    @staticmethod
    def apk(files):
        return SettingsWithoutBluetoothTests.apk(files)

    @staticmethod
    def layouts():
        return {
            PREFERENCE_LIST: compiled_layout(PREFERENCE_LIST_LAYOUT),
            ALL_APPS_LIST: compiled_layout(ALL_APPS_LAYOUT),
            RUNNING_SERVICES_LIST: compiled_layout(LIST_VIEW_LAYOUT),
            TRUSTED_CREDENTIALS_LIST: compiled_layout(LIST_VIEW_LAYOUT),
            RUNNING_SERVICE_PAGE: compiled_layout(SCROLL_PAGE_LAYOUT),
        }

    def edited(self, files):
        """The files of Settings.apk with `files` after make-image.py's edits."""
        settings = make_image.edit_settings_apk(self.apk(files), "Settings.apk")
        with zipfile.ZipFile(io.BytesIO(settings)) as archive:
            return {name: archive.read(name) for name in archive.namelist()}

    def modified(self, files):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                for name, data in files.items():
                    archive.writestr(name, data)
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                return {name: archive.read(name) for name in archive.namelist()}

    def test_fr22_the_room_below_a_settings_page_is_the_home_pages(self):
        # Android 17's dashboard_padding_bottom, which its home list keeps in a DSA window.
        self.assertEqual(make_image.SETTINGS_LIST_END_DP, 16)
        for edits in (*make_image.SETTINGS_LIST_END.values(), *make_image.PERMISSION_CONTROLLER_LIST_END.values()):
            self.assertIn(make_image.SETTINGS_LIST_END_DP, [value for _, _, value in edits])
        # Files keeps its own layout, and no other app is edited for this.
        self.assertFalse(hasattr(make_image, "DOCUMENTSUI_CODE"))
        self.assertEqual(make_image.EDITED_APPS, [make_image.SETTINGS_APP])

    def test_fr22_every_preference_page_keeps_the_room_below_its_last_row(self):
        # androidx.preference inflates preference_recyclerview for every preference page. It
        # says paddingBottom 0dp and clipToPadding false: the padding becomes the room, and
        # rows still scroll under it to the window's edge.
        files = self.edited({PREFERENCE_LIST: compiled_layout(PREFERENCE_LIST_LAYOUT)})
        (tag, _, attributes), = layout_attributes(files[PREFERENCE_LIST])
        self.assertEqual(tag, RECYCLER_VIEW)
        self.assertEqual(attributes, [("id", TYPE_REFERENCE, 0x7F0A03AB),
                                      ("paddingTop", TYPE_DIMENSION, dp(0)),
                                      ("paddingBottom", TYPE_DIMENSION, LIST_END),
                                      ("clipToPadding", TYPE_BOOLEAN, 0)])

    def test_fr22_the_app_list_keeps_the_room_below_its_last_row(self):
        # The list of the app lists that are not Compose pages names no bottom padding: it is
        # added between the attributes around it, and the view beside the list keeps its own.
        files = self.edited({ALL_APPS_LIST: compiled_layout(ALL_APPS_LAYOUT)})
        _, (tag, id_index, attributes), (_, _, beside) = layout_attributes(files[ALL_APPS_LIST])
        self.assertEqual((tag, id_index), (RECYCLER_VIEW, 1))
        self.assertEqual(attributes, [("id", TYPE_REFERENCE, 0x7F0A00DA),
                                      ("paddingBottom", TYPE_DIMENSION, LIST_END),
                                      ("visibility", TYPE_INT_DEC, 1),
                                      ("clipToPadding", TYPE_BOOLEAN, 0)])
        self.assertIn(("paddingBottom", TYPE_DIMENSION, dp(12)), beside)

    def test_fr22_a_list_view_page_keeps_the_room_and_scrolls_under_it(self):
        # Running services and Trusted credentials list their rows in a ListView, which clips
        # to its padding unless told not to, and their layouts name neither attribute: both
        # names join the file, and every other string still reads as it did.
        for layout in (RUNNING_SERVICES_LIST, TRUSTED_CREDENTIALS_LIST):
            files = self.edited({layout: compiled_layout(LIST_VIEW_LAYOUT)})
            self.assertEqual(layout_attributes(files[layout]), [
                ("LinearLayout", 0, []),
                ("ListView", 1, [("id", TYPE_REFERENCE, 0x0102000A),
                                 ("paddingBottom", TYPE_DIMENSION, LIST_END),
                                 ("clipToPadding", TYPE_BOOLEAN, 0),
                                 ("layout_height", TYPE_INT_DEC, 0xFFFFFFFF)]),
                ("TextView", 1, [("id", TYPE_REFERENCE, 0x01020004)]),
            ], layout)
            self.assertEqual(elements(files[layout]), elements(compiled_layout(LIST_VIEW_LAYOUT)), layout)

    def test_fr22_a_scroll_view_page_keeps_the_room_below_its_content(self):
        # A running service's page scrolls in a view that already does not clip to its padding.
        files = self.edited({RUNNING_SERVICE_PAGE: compiled_layout(SCROLL_PAGE_LAYOUT)})
        self.assertEqual(layout_attributes(files[RUNNING_SERVICE_PAGE]), [
            (NESTED_SCROLL_VIEW, 0, [("paddingBottom", TYPE_DIMENSION, LIST_END), ("clipToPadding", TYPE_BOOLEAN, 0)]),
            ("LinearLayout", 1, [("id", TYPE_REFERENCE, 0x7F0A0001)]),
        ])

    def test_fr22_an_attribute_name_joins_a_utf16_file_too(self):
        layout = compiled_layout(SCROLL_PAGE_LAYOUT)
        # The same file with its strings in UTF-16, as aapt2 writes them for some files.
        strings = make_image.xml_strings(layout, 8)
        _, header_size, size = struct.unpack_from("<HHI", layout, 8)
        data, starts = b"", []
        for text in strings:
            starts.append(len(data))
            data += struct.pack("<H", len(text)) + text.encode("utf-16-le") + b"\0\0"
        data += bytes(-len(data) % 4)
        start = 28 + 4 * len(strings)
        pool = struct.pack("<HHIIIIII", 0x0001, 28, start + len(data), len(strings), 0, 0, start, 0)
        pool += struct.pack(f"<{len(starts)}I", *starts) + data
        wide = layout[:8] + pool + layout[8 + size:]
        wide = wide[:4] + struct.pack("<I", len(wide)) + wide[8:]
        edited, changed = make_image.set_xml_dimensions(
            wide, [(NESTED_SCROLL_VIEW, ANDROID_PADDING_BOTTOM, 16)])
        self.assertEqual(changed, 1)
        self.assertEqual(layout_attributes(edited)[0],
                         (NESTED_SCROLL_VIEW, 0, [("paddingBottom", TYPE_DIMENSION, LIST_END),
                                                  ("clipToPadding", TYPE_BOOLEAN, 0)]))
        self.assertEqual(make_image.set_xml_dimensions(edited, [(NESTED_SCROLL_VIEW, ANDROID_PADDING_BOTTOM, 16)]),
                         (edited, 0))

    def test_fr22_an_attribute_with_no_known_name_is_refused(self):
        # Only the names in XML_ATTRIBUTE_NAMES can be added to a file that lacks them.
        layout = compiled_layout((RECYCLER_VIEW, [("id", ANDROID_ID, TYPE_REFERENCE, 1)], []))
        with self.assertRaises(ValueError):
            make_image.set_xml_dimensions(layout, [(RECYCLER_VIEW, ANDROID_PADDING_TOP, 16)])

    def test_fr22_compose_pages_take_the_room_where_they_read_the_bottom_inset(self):
        # SettingsLib's two scaffolds hand a Compose page the bottom of the window insets as the
        # padding below what it scrolls. A task has none, so each read becomes the room: 16.0f,
        # as const/high16 loads it, in the register the call's result went to. The compiler
        # names SearchScaffold's lambda differently in each build.
        for search_lambda in ("SearchScaffold$lambda$12", "$r8$lambda$kpTcNfJSPn7-cEC5uL5jZ4U5bFs"):
            dex = compose_padding_dex(search_lambda)
            edited = self.edited({"classes3.dex": dex})["classes3.dex"]
            self.assertEqual(dex_code(edited, VERTICAL_PADDING), bytes.fromhex(
                "54000000"  # iget-object v0, v0, paddingValues
                "15008041"  # const/high16 v0, 16.0f
                "00000000"  # nop, nop
                "0f00"  # return v0
            ))
            self.assertEqual(dex_code(edited, f"{SEARCH_SCAFFOLD}->{search_lambda}"), bytes.fromhex(
                "721005000300" "0a02"  # the top padding is read as before
                "15038041"  # const/high16 v3, 16.0f
                "00000000"  # nop, nop
                "711003000300" "0c03" "1103"
            ))
            self.assertEqual(dex_code(edited, f"{SEARCH_SCAFFOLD}->SearchScaffold"), bytes.fromhex("0e00"))
            # A second pass finds nothing left to change.
            self.assertEqual(make_image.edit_dex(edited, make_image.SETTINGS_CODE_LIST_END), (edited, []))

    def test_fr22_a_scaffold_that_does_not_keep_the_padding_it_reads_stops_the_image(self):
        vertical, name = VERTICAL_PADDING.split("->")
        dex = dex_file([(vertical, name, "F"), (COMPOSE_PADDING, name, "F")],
                       {0: (1, bytes.fromhex("721001000000" "1200" "0f00"))})
        with self.assertRaises(ValueError):
            make_image.edit_dex(dex, make_image.SETTINGS_CODE_LIST_END)
        with self.assertRaises(ValueError):
            make_image.edit_dex(compose_padding_dex(), {VERTICAL_PADDING: (
                "constant result", {"call": f"{COMPOSE_PADDING}->{name}", "float": 16.1})})

    def test_fr22_settings_home_list_on_android_16_keeps_the_room_its_layout_gives(self):
        # Android 16's home list calls setPadding(0, 0, 0, 0) over its layout, which is the
        # preference list's, and has no freeform padding: the call is skipped.
        dex = top_level_settings_dex()
        edited = self.edited({"classes2.dex": dex})["classes2.dex"]
        self.assertEqual(dex_code(edited, f"{TOP_LEVEL_SETTINGS}->onCreateRecyclerView"), bytes.fromhex(
            "6f4001001032" "0c01" "1202" "6e2002002100"
            "000000000000"  # setPadding, skipped
            "1101"
        ))

    def test_fr22_settings_home_list_on_android_17_keeps_its_own_freeform_padding(self):
        # Android 17 adds dashboard_padding_bottom (16 dp) below the home list in a window with
        # a caption bar, standing in for the navigation bar inset a desktop window lacks. A DSA
        # task has none either, so the method is left as Settings ships it and the last card
        # does not sit on the window's bottom edge.
        self.assertEqual(make_image.SETTINGS_FREEFORM_WINDOW, FREEFORM_WINDOW)
        dex = top_level_settings_dex()
        edited = self.edited({"classes2.dex": dex})["classes2.dex"]
        self.assertEqual(dex_code(edited, FREEFORM_WINDOW), dex_code(dex, FREEFORM_WINDOW))
        # The Settings overlay pads nothing.
        self.assertNotIn("dimen/dashboard_padding_bottom", make_image.settings_overlay_map())

    def test_fr22_permission_controller_lists_keep_the_same_room(self):
        # The permission pages Settings opens are PermissionController's, with the same list.
        controller = self.apk({PREFERENCE_LIST: compiled_layout(PREFERENCE_LIST_LAYOUT)})
        edited = make_image.edit_permission_controller_apk(controller, "PermissionController.apk")
        with zipfile.ZipFile(io.BytesIO(edited)) as archive:
            (_, _, attributes), = layout_attributes(archive.read(PREFERENCE_LIST))
        self.assertIn(("paddingBottom", TYPE_DIMENSION, LIST_END), attributes)
        self.assertNotEqual(make_image.apk_edits_left(controller, dimensions=make_image.permission_controller_edits()), [])
        self.assertEqual(make_image.apk_edits_left(edited, dimensions=make_image.permission_controller_edits()), [])
        self.assertIs(make_image.edit_permission_controller_apk(edited, "PermissionController.apk"), edited)

    def test_fr22_the_image_gives_settings_pages_the_room(self):
        files = self.modified({make_image.SETTINGS_APP: self.apk({
            **self.layouts(), "classes2.dex": top_level_settings_dex(), "classes3.dex": compose_padding_dex()})})
        settings = files[make_image.SETTINGS_APP]
        self.assertEqual(make_image.settings_list_end_problems(settings), [])
        # Edited once: a second pass leaves the app as it is.
        self.assertIs(make_image.edit_settings_apk(settings, "Settings.apk"), settings)

    def test_fr22_check_image_rejects_settings_without_the_room(self):
        whole = {**self.layouts(), "classes2.dex": top_level_settings_dex(), "classes3.dex": compose_padding_dex()}
        # Settings as it was built: every layout and each method is named.
        problems = make_image.settings_list_end_problems(self.apk(whole))
        for part in (*make_image.SETTINGS_LIST_END, VERTICAL_PADDING, f"{SEARCH_SCAFFOLD}->SearchScaffold$lambda$12",
                     f"{TOP_LEVEL_SETTINGS}->onCreateRecyclerView"):
            self.assertTrue(any(part in problem for problem in problems), part)
        # A Settings without one of the layouts, or without the Compose scaffolds, lays its
        # pages out some other way: that is not a Settings whose pages have the room.
        edited = {name: data for name, data in self.edited(whole).items() if name in whole}
        self.assertEqual(make_image.settings_list_end_problems(self.apk(edited)), [])
        for missing in (PREFERENCE_LIST, RUNNING_SERVICE_PAGE):
            problems = make_image.settings_list_end_problems(
                self.apk({name: data for name, data in edited.items() if name != missing}))
            self.assertEqual(problems, [f"{missing} is missing"])
        problems = make_image.settings_list_end_problems(
            self.apk({name: data for name, data in edited.items() if name != "classes3.dex"}))
        self.assertEqual(problems, [f"{VERTICAL_PADDING} is missing", f"{SEARCH_SCAFFOLD}->SearchScaffold is missing"])
        script = Path(__file__).with_name("check-image.py").read_text()
        self.assertIn("make_image.settings_list_end_problems(", script)

    @staticmethod
    def fake_apex_tools(calls):
        """deapexer, apexer and apex_compression_tool for an APEX whose payload image is a zip
        of its files. Each command is added to `calls`."""
        def run(*cmd, **kw):
            calls.append([str(c) for c in cmd])
            tool = Path(str(cmd[0])).name
            if tool == "deapexer":
                apex, out = Path(cmd[-2]), Path(cmd[-1])
                with zipfile.ZipFile(apex) as outer, zipfile.ZipFile(io.BytesIO(outer.read("apex_payload.img"))) as payload:
                    payload.extractall(out)
            elif tool == "apexer":
                folder, image = Path(cmd[-2]), Path(cmd[-1])
                with zipfile.ZipFile(image, "w") as payload:
                    for f in sorted(folder.rglob("*")):
                        if f.is_file():
                            payload.write(f, f.relative_to(folder).as_posix())
            elif tool == "apex_compression_tool":
                source, out = Path(cmd[cmd.index("--input") + 1]), Path(cmd[cmd.index("--output") + 1])
                with zipfile.ZipFile(out, "w") as capex:
                    capex.writestr("original_apex", source.read_bytes())
            else:
                raise AssertionError(f"unexpected tool {tool}")
        return run

    @staticmethod
    def permission_capex(controller):
        payload = io.BytesIO()
        with zipfile.ZipFile(payload, "w") as image:
            image.writestr("apex_manifest.pb", b"manifest")
            image.writestr("priv-app/PermissionController@BP4A/PermissionController.apk", controller)
            image.writestr("priv-app/SafetyCenterResources@BP4A/SafetyCenterResources.apk", b"resources")
        apex = io.BytesIO()
        with zipfile.ZipFile(apex, "w") as outer:
            outer.writestr("apex_manifest.pb", b"manifest")
            outer.writestr("apex_build_info.pb", b"build info")
            outer.writestr("apex_payload.img", payload.getvalue())
        capex = io.BytesIO()
        with zipfile.ZipFile(capex, "w") as outer:
            outer.writestr("original_apex", apex.getvalue())
        return capex.getvalue()

    @staticmethod
    def capex_payload(capex):
        with zipfile.ZipFile(io.BytesIO(capex)) as outer, zipfile.ZipFile(io.BytesIO(outer.read("original_apex"))) as apex:
            with zipfile.ZipFile(io.BytesIO(apex.read("apex_payload.img"))) as payload:
                return {n: payload.read(n) for n in payload.namelist()}, apex.read("apex_build_info.pb")

    def test_fr34_the_permission_apex_is_packed_again_with_the_edited_controller(self):
        controller = self.apk({PREFERENCE_LIST: compiled_layout(PREFERENCE_LIST_LAYOUT)})
        capex = self.permission_capex(controller)
        name = "SYSTEM/apex/com.android.permission.capex"
        self.assertIn(name, make_image.PERMISSION_APEXES)
        calls = []
        with tempfile.TemporaryDirectory() as tmp, patch.object(make_image, "run", self.fake_apex_tools(calls)):
            edited = make_image.edit_permission_apex(capex, name, Path(tmp) / "otatools", Path(tmp))
            files, build_info = self.capex_payload(edited)
            apexer, = [c for c in calls if Path(c[0]).name == "apexer"]
            self.assertIn("--payload_only", apexer)
            # The APEX's own manifest and build information (file contexts, filesystem,
            # ownership), as signing packs it.
            self.assertEqual(Path(apexer[apexer.index("--build_info") + 1]).name, "apex_build_info.pb")
            self.assertEqual(Path(apexer[apexer.index("--manifest") + 1]).name, "apex_manifest.pb")
            self.assertTrue(apexer[apexer.index("--key") + 1].endswith("testkey_rsa4096.pem"))
            self.assertTrue(any(Path(c[0]).name == "apex_compression_tool" for c in calls))
            # Signing finds the problems that remain in what it packed.
            signed = Path(tmp) / "signed.zip"
            for apex, found in [(edited, False), (capex, True)]:
                with zipfile.ZipFile(signed, "w") as z:
                    z.writestr(name, apex)
                problems = make_image.permission_controller_problems(signed, Path(tmp) / "otatools", Path(tmp), {})
                self.assertEqual(bool(problems), found, problems)
                if found:
                    self.assertIn("so its lists end on the window's bottom edge", problems[0])
        self.assertEqual(build_info, b"build info")
        # apexer writes the manifest into the payload itself.
        self.assertNotIn("apex_manifest.pb", files)
        self.assertEqual(files["priv-app/SafetyCenterResources@BP4A/SafetyCenterResources.apk"], b"resources")
        with zipfile.ZipFile(io.BytesIO(files["priv-app/PermissionController@BP4A/PermissionController.apk"])) as apk:
            found = layout_attributes(apk.read(PREFERENCE_LIST))
        self.assertIn(("paddingBottom", TYPE_DIMENSION, dp(make_image.SETTINGS_LIST_END_DP)), found[0][2])

    @staticmethod
    def bluetooth_apex(app):
        payload = io.BytesIO()
        with zipfile.ZipFile(payload, "w") as image:
            image.writestr("apex_manifest.pb", b"manifest")
            image.writestr("app/Bluetooth/Bluetooth.apk", app)
            image.writestr("lib64/libbluetooth_jni.so", b"stack")
        apex = io.BytesIO()
        with zipfile.ZipFile(apex, "w") as outer:
            outer.writestr("apex_manifest.pb", b"manifest")
            outer.writestr("apex_build_info.pb", b"build info")
            outer.writestr("apex_payload.img", payload.getvalue())
        return apex.getvalue()

    def test_fr26_an_app_can_advertise_and_serve_gatt_the_patched_bluetooth_app_goes_into_its_apex(self):
        app, = make_image.module_apps()
        self.assertEqual(app["name"], "bluetooth")
        self.assertTrue(make_image.in_apex(app))
        self.assertEqual(make_image.apex_members(app),
                         ["SYSTEM/apex/com.android.bt.apex", "SYSTEM/apex/com.android.bt.capex"])
        # Not a default app: it keeps the build's configuration and replaces nothing.
        self.assertNotIn(app, make_image.default_apps())
        self.assertEqual(app["replaces"], [])
        name = "SYSTEM/apex/com.android.bt.apex"
        patched = self.app_with({}, dex=b"patched")
        payloads = {app["image"]: (app, patched)}
        self.assertEqual(make_image.apex_app_for(name, payloads), (app, patched))
        self.assertIsNone(make_image.apex_app_for("SYSTEM/apex/com.android.permission.apex", payloads))
        calls = []
        with tempfile.TemporaryDirectory() as tmp, patch.object(make_image, "run", self.fake_apex_tools(calls)):
            edited = make_image.edit_apex_app(self.bluetooth_apex(self.app_with({})), name, app,
                                              Path(tmp) / "otatools", Path(tmp), patched)
        with zipfile.ZipFile(io.BytesIO(edited)) as outer,                 zipfile.ZipFile(io.BytesIO(outer.read("apex_payload.img"))) as payload:
            self.assertEqual(payload.read("app/Bluetooth/Bluetooth.apk"), patched)
            # The stack's native half is the published build's own.
            self.assertEqual(payload.read("lib64/libbluetooth_jni.so"), b"stack")
        self.assertTrue(any(Path(c[0]).name == "apexer" for c in calls))
        # Without otatools nothing can pack it again: it is left as it is.
        published = self.bluetooth_apex(b"published")
        with patch.object(make_image, "run") as run:
            self.assertEqual(make_image.edit_apex_app(published, name, app, None, Path("."), b"patched"), published)
        run.assert_not_called()

    @staticmethod
    def library(arch):
        """The start of a native library for a guest architecture."""
        return (b"\x7fELF\x02\x01\x01" + bytes(9) + b"\x03\x00"
                + make_image.ARCHES[arch]["elf_machine"].to_bytes(2, "little") + b"library of " + arch.encode())

    @staticmethod
    def app_with(libraries, dex=b"published"):
        """An APK with `dex` and the native libraries {path: bytes}."""
        out = io.BytesIO()
        with zipfile.ZipFile(out, "w") as apk:
            apk.writestr("classes.dex", dex)
            for path, data in libraries.items():
                apk.writestr(path, data)
        return out.getvalue()

    def test_fr27_an_arm64_image_gets_the_patched_bluetooth_app_with_arm64_libraries(self):
        app, = make_image.module_apps()
        name, library = "SYSTEM/apex/com.android.bt.apex", "libdatastore_shared_counter.so"
        # The Framework build makes the app once, in the x86_64 tree.
        built = self.app_with({f"lib/x86_64/{library}": self.library("x86_64")}, dex=b"patched")
        for arch, facts in make_image.ARCHES.items():
            published = self.app_with({f"lib/{facts['abi']}/{library}": self.library(arch)})
            with self.subTest(arch=arch), tempfile.TemporaryDirectory() as tmp, \
                    patch.object(make_image, "run", self.fake_apex_tools([])):
                tmp = Path(tmp)
                edited = make_image.edit_apex_app(self.bluetooth_apex(published), name, app,
                                                  tmp / "otatools", tmp, built)
                signed = tmp / "signed.zip"
                with zipfile.ZipFile(signed, "w") as z:
                    z.writestr(name, edited)
                self.assertEqual(make_image.processor_problems(signed, arch, tmp / "otatools", tmp, {}), [])
                _, payload = make_image.apex_payload(edited, name, tmp / "otatools", tmp / "look", {})
                with zipfile.ZipFile(payload / "app/Bluetooth/Bluetooth.apk") as apk:
                    self.assertEqual(sorted(apk.namelist()), ["classes.dex", f"lib/{facts['abi']}/{library}"])
                    self.assertEqual(apk.read("classes.dex"), b"patched")
                    self.assertEqual(apk.read(f"lib/{facts['abi']}/{library}"), self.library(arch))

    def test_fr27_an_app_library_the_published_app_lacks_stops_the_image(self):
        built = self.app_with({"lib/x86_64/libnew.so": self.library("x86_64")})
        for published in (self.app_with({}), self.app_with({"lib/arm64-v8a/libother.so": self.library("arm64")})):
            with self.assertRaisesRegex(ValueError, "libnew.so"):
                make_image.with_published_native_libraries(built, published, "Bluetooth.apk")

    def test_fr27_an_image_with_anything_for_another_processor_is_refused(self):
        wrong = {"x86_64": "arm64", "arm64": "x86_64"}
        for arch, other in wrong.items():
            abi, other_abi = make_image.ARCHES[arch]["abi"], make_image.ARCHES[other]["abi"]
            ours, theirs = self.library(arch), self.library(other)
            cases = {
                # The app of 1.1.1's arm64 image: libraries for the other processor alone.
                "SYSTEM/apex/com.android.bt.apex": self.bluetooth_apex(
                    self.app_with({f"lib/{other_abi}/libcounter.so": theirs})),
                "PRODUCT/app/Camera/Camera.apk": self.app_with({f"lib/{other_abi}/libcounter.so": theirs}),
                # In the right folder, but built for the other processor.
                "SYSTEM/app/Mislabelled/Mislabelled.apk": self.app_with({f"lib/{abi}/libcounter.so": theirs}),
                "VENDOR/bin/hw/dsa-power": theirs,
                "SYSTEM/lib64/libnative.so": theirs,
                # 32-bit ARM: no guest runs it.
                "VENDOR/lib/libold.so": b"\x7fELF\x01\x01\x01" + bytes(9) + b"\x03\x00\x28\x00",
            }
            fine = {
                "PRODUCT/app/Both/Both.apk": self.app_with({f"lib/{abi}/a.so": ours, f"lib/{other_abi}/a.so": theirs}),
                "PRODUCT/app/Dex/Dex.apk": self.app_with({}),
                "SYSTEM/bin/init": ours,
                "SYSTEM/etc/bpf/netd.o": ours[:18] + (247).to_bytes(2, "little"),
                "SYSTEM/etc/hosts": b"127.0.0.1 localhost",
            }
            with self.subTest(arch=arch), tempfile.TemporaryDirectory() as tmp, \
                    patch.object(make_image, "run", self.fake_apex_tools([])):
                tmp = Path(tmp)
                signed = tmp / "signed.zip"
                with zipfile.ZipFile(signed, "w") as z:
                    for path, data in {**cases, **fine}.items():
                        z.writestr(path, data)
                problems = make_image.processor_problems(signed, arch, tmp / "otatools", tmp, {})
                self.assertEqual(len(problems), len(cases), problems)
                for path in cases:
                    self.assertTrue(any(p.startswith(path) for p in problems), f"{path}: {problems}")

    def test_fr27_every_image_is_checked_for_its_processor_before_it_is_made(self):
        # The check runs in make-image.py itself, so a Development build, the Image test and a
        # release all stop on it, for each architecture.
        main = inspect.getsource(make_image.main)
        self.assertIn("processor_problems(signed, args.arch,", main)
        self.assertLess(main.index("processor_problems("), main.index("add_img_to_target_files"))

    PLAIN, COMPRESSED, INLINE = 0, 3, 2
    # Fields 2 (file_contexts), 3 (canned_fs_config), 5 (min_sdk_version) and 7 (no_hashtree) of
    # apex_build_info.pb.
    BUILD_INFO = b"\x12\x01c" + b"\x1a\x01f" + b"\x2a\x0237" + b"\x38\x01"
    EROFS_UNCOMPRESSED = b"\x52\x05erofs" + b"\x5a\x04none"

    @staticmethod
    def small_erofs(files):
        """An erofs with `files` ({name: how it is kept}) in its root, and the same in its folder
        "in": the root's names are beside its inode, the folder's in a block."""
        def names(entries):
            head, text = b"", b""
            for name, nid, kind in entries:
                head += struct.pack("<QHBB", nid, 12 * len(entries) + len(text), kind, 0)
                text += name.encode()
            return head + text

        def inode(layout, mode, size, first):
            return struct.pack("<HHHHIIIIHHI", layout << 1, 0, mode, 1, size, 0, first, 0, 0, 0, 0)

        # The root is number 0, the folder 20 and the files follow it.
        kept = [(name, 21 + i, 1) for i, name in enumerate(sorted(files))]
        root = names([(".", 0, 2), ("..", 0, 2)] + kept + [("in", 20, 2)])
        folder = names([(".", 20, 2), ("..", 0, 2)] + kept)
        meta = inode(2, stat.S_IFDIR | 0o755, len(root), 0) + root
        meta = meta.ljust(20 * 32, b"\0") + inode(0, stat.S_IFDIR | 0o755, len(folder), 2)
        for name in sorted(files):
            meta += inode(files[name], stat.S_IFREG | 0o644, 5, 3)
        head = bytearray(4096)
        struct.pack_into("<I", head, 1024, make_image.EROFS_MAGIC)
        head[1024 + 12] = 12
        struct.pack_into("<I", head, 1024 + 40, 1)
        return bytes(head) + meta.ljust(4096, b"\0") + folder.ljust(4096, b"\0") + b"files".ljust(4096, b"\0")

    @staticmethod
    def an_apex(build_info, payload, compressed=False):
        apex = io.BytesIO()
        with zipfile.ZipFile(apex, "w") as outer:
            outer.writestr("apex_manifest.pb", b"manifest")
            outer.writestr("apex_build_info.pb", build_info)
            outer.writestr("apex_payload.img", payload)
        if not compressed:
            return apex.getvalue()
        capex = io.BytesIO()
        with zipfile.ZipFile(capex, "w") as outer:
            outer.writestr("original_apex", apex.getvalue())
        return capex.getvalue()

    def apex_packer(self, packed_with, payload):
        """fake_apex_tools() for an APEX that apexer packs as `payload`; the build information of
        each is added to `packed_with`."""
        tools = self.fake_apex_tools([])

        def run(*cmd, **kw):
            tool = Path(str(cmd[0])).name
            if tool == "deapexer":
                (Path(cmd[-1]) / "bin").mkdir(parents=True)
                (Path(cmd[-1]) / "bin/crosvm").write_bytes(b"crosvm")
            elif tool == "apexer":
                packed_with.append(Path(cmd[cmd.index("--build_info") + 1]).read_bytes())
                Path(cmd[-1]).write_bytes(payload)
            else:
                tools(*cmd, **kw)
        return run

    def payload_problems_of(self, folder, files):
        signed = Path(folder) / "signed.zip"
        with zipfile.ZipFile(signed, "w") as z:
            for name, data in files.items():
                z.writestr(name, data)
        return make_image.payload_problems(signed)

    def test_nfr1_the_files_of_an_erofs_that_have_no_pages_of_the_host_are_found(self):
        files = {"code": self.PLAIN, "packed": self.COMPRESSED, "short": self.INLINE, "pieces": 4}
        self.assertEqual(make_image.erofs_files_without_host_pages(self.small_erofs(files)),
                         ["in/packed", "in/short", "packed", "short"])
        self.assertEqual(make_image.erofs_files_without_host_pages(self.small_erofs({"code": self.PLAIN})), [])

    def test_nfr1_an_erofs_that_is_mounted_through_a_loop_device_becomes_an_ext4(self):
        # Fields 10 (payload_fs_type) and 13 (erofs_pcluster_size).
        before = self.BUILD_INFO + b"\x52\x05erofs" + b"\x6a\x0532768"
        after = self.BUILD_INFO + b"\x6a\x0532768" + b"\x52\x04ext4"
        packed_with = []
        # Android 16 mounts no erofs from a file, and no Android an APEX that is compressed.
        for compressed, name, names in (
                (False, "SYSTEM/apex/com.android.virt.apex", set()),
                (True, "SYSTEM/apex/com.android.virt.capex", {make_image.APEXD_TRIES_MOUNT})):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp, \
                    patch.object(make_image, "run", self.apex_packer(packed_with, b"ext4")):
                otatools = Path(tmp) / "otatools"
                apex = self.an_apex(before, self.small_erofs({"code": self.PLAIN}), compressed)
                edited = make_image.with_host_paged_payload(apex, name, names, otatools, Path(tmp))
                self.assertEqual(packed_with.pop(), after)
                # A second look finds nothing left to do, and the image's own check nothing wrong.
                self.assertEqual(make_image.with_host_paged_payload(edited, name, names, otatools, Path(tmp)), edited)
                self.assertEqual(packed_with, [])
                others = dict.fromkeys(names, b"")
                self.assertEqual(self.payload_problems_of(tmp, {name: edited, **others}), [])
                self.assertEqual(len(self.payload_problems_of(tmp, {name: apex, **others})), 1)
                if compressed:
                    with zipfile.ZipFile(io.BytesIO(edited)) as outer:
                        edited = outer.read("original_apex")
                with zipfile.ZipFile(io.BytesIO(edited)) as outer:
                    # Signing packs the payload again by the build information in the APEX.
                    self.assertEqual(outer.read("apex_build_info.pb"), after)
                    self.assertEqual(outer.getinfo("apex_payload.img").compress_type, zipfile.ZIP_STORED)

    def test_xnfr5_an_apex_that_android_mounts_from_its_file_needs_no_loop_device(self):
        after = self.BUILD_INFO + self.EROFS_UNCOMPRESSED
        plain = self.small_erofs({"code": self.PLAIN})
        names = {make_image.APEXD_TRIES_MOUNT}
        packed_with = []
        for what, info, payload in (
                ("an ext4", self.BUILD_INFO, b"ext4"),
                ("an erofs that is compressed", self.BUILD_INFO + b"\x52\x05erofs" + b"\x6a\x0532768",
                 self.small_erofs({"code": self.COMPRESSED})),
                ("an erofs with bytes beside an inode", after, self.small_erofs({"code": self.INLINE}))):
            for name in ("SYSTEM/apex/com.android.virt.apex", "VENDOR/apex/com.android.hardware.audio.apex"):
                with self.subTest(what=what, name=name), tempfile.TemporaryDirectory() as tmp, \
                        patch.object(make_image, "run", self.apex_packer(packed_with, plain)):
                    otatools = Path(tmp) / "otatools"
                    apex = self.an_apex(info, payload)
                    edited = make_image.with_host_paged_payload(apex, name, names, otatools, Path(tmp))
                    self.assertEqual(packed_with, [after])
                    packed_with.clear()
                    self.assertEqual(
                        make_image.with_host_paged_payload(edited, name, names, otatools, Path(tmp)), edited)
                    self.assertEqual(packed_with, [])
                    others = dict.fromkeys(names, b"")
                    self.assertEqual(self.payload_problems_of(tmp, {name: edited, **others}), [])
                    self.assertEqual(len(self.payload_problems_of(tmp, {name: apex, **others})), 1)

    def test_xnfr5_an_apex_that_cannot_be_packed_again_stays_as_it_is(self):
        names = {make_image.APEXD_TRIES_MOUNT}
        keys = ('name="com.android.apex.cts.shim.apex" public_key="PRESIGNED" private_key="PRESIGNED"\n'
                'name="com.android.art.apex" public_key="a.avbpubkey" private_key="a.pem"\n')
        presigned = make_image.presigned_apexes(keys)
        self.assertEqual(presigned, {"com.android.apex.cts.shim.apex"})
        shim, art = "SYSTEM/apex/com.android.apex.cts.shim.apex", "SYSTEM/apex/com.android.art.apex"
        apex = self.an_apex(self.BUILD_INFO, b"ext4")
        with patch.object(make_image, "run") as run, tempfile.TemporaryDirectory() as tmp:
            otatools = Path("otatools")
            self.assertEqual(
                make_image.with_host_paged_payload(apex, shim, names, otatools, Path("."), presigned), apex)
            # One whose build information has neither labels nor owners.
            bare = self.an_apex(b"\x2a\x0237", b"ext4")
            self.assertEqual(make_image.with_host_paged_payload(bare, art, names, otatools, Path(".")), bare)
            # Android 16's image, and one that no otatools are there for.
            self.assertEqual(make_image.with_host_paged_payload(apex, art, set(), otatools, Path(".")), apex)
            self.assertEqual(make_image.with_host_paged_payload(apex, art, names, None, Path(".")), apex)
            files = {shim: apex, make_image.APEXD_TRIES_MOUNT: b"", make_image.APEX_KEYS: keys.encode()}
            self.assertEqual(self.payload_problems_of(tmp, files), [])
            self.assertEqual(len(self.payload_problems_of(tmp, {**files, art: apex})), 1)
        run.assert_not_called()
        main = inspect.getsource(make_image.main)
        self.assertIn("problems += payload_problems(signed)", main)
        self.assertLess(main.index("give_apexes_whole_pages(otatools)"), main.index("modify(target_files"))

    @unittest.skipIf(sys.platform == "win32", "the otatools run on Linux")
    def test_nfr1_only_the_payload_of_an_apex_is_made_with_whole_pages(self):
        with tempfile.TemporaryDirectory() as tmp:
            tool = Path(tmp) / "bin/mkfs.erofs"
            tool.parent.mkdir()
            tool.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\n', encoding="utf-8", newline="\n")
            tool.chmod(0o755)
            make_image.give_apexes_whole_pages(tmp)
            for image, added in (("/t/content dir/apex_payload.img", ["-Enoinline_data"]), ("/t/system.img", [])):
                given = ["-C", "4096", image, "/t/input"]
                out = subprocess.run([tool, *given], check=True, capture_output=True, text=True).stdout
                self.assertEqual(out.splitlines(), added + given)

    def test_fr34_without_otatools_the_permission_apex_is_left_as_it_is(self):
        capex = self.permission_capex(b"controller")
        with patch.object(make_image, "run") as run:
            self.assertEqual(make_image.edit_permission_apex(
                capex, "SYSTEM/apex/com.android.permission.capex", None, Path(".")), capex)
        run.assert_not_called()



def string_pool(strings):
    """A string pool of UTF-8 strings shorter than 128 bytes, as aapt2 writes one."""
    data, offsets = b"", []
    for text in strings:
        offsets.append(len(data))
        encoded = text.encode("utf-8")
        data += bytes([len(text), len(encoded)]) + encoded + b"\0"
    data += b"\0" * (-len(data) % 4)
    start = 28 + 4 * len(strings)
    header = struct.pack("<HHIIIIII", 0x0001, 28, start + len(data), len(strings), 0, 0x100, start, 0)
    return header + b"".join(struct.pack("<I", offset) for offset in offsets) + data


def resource_table(resources, layout="full", public=(), overlayable=None):
    """A compiled resource table of package 0x7f with `resources` ({type: [name]}), one spec
    chunk and one type chunk per type in the default configuration, with the resources
    `public` names ("type/name") public. `layout` is how aapt2 lays the entries out: "full"
    (32-bit offsets, with one empty entry), "compact" (16-bit offsets and compact entries,
    with one empty entry) or "sparse" (index and offset pairs). `overlayable` declares
    overlayable sets, {name: [(policy flags, ["type/name"])]}, after the types, as aapt2 does."""
    types = list(resources)
    keys = [name for names in resources.values() for name in names]
    type_pool, key_pool = string_pool(types), string_pool(keys)
    chunks = b""
    for type_id, type_name in enumerate(types, 1):
        spec = b"".join(struct.pack("<I", make_image.ARSC_SPEC_PUBLIC if f"{type_name}/{name}" in public else 0)
                        for name in resources[type_name])
        spec_body = struct.pack("<BBHI", type_id, 0, 0, len(resources[type_name])) + spec
        chunks += struct.pack("<HHI", make_image.ARSC_TYPE_SPEC, 16, 8 + len(spec_body)) + spec_body
        entries, offsets = b"", []
        for name in resources[type_name]:
            offsets.append(len(entries))
            if layout == "full":
                entries += struct.pack("<HHI", 8, 0, keys.index(name)) + struct.pack("<HBBI", 8, 0, 0x10, 0)
            else:
                entries += struct.pack("<HHI", keys.index(name), make_image.ARSC_ENTRY_COMPACT, 0)
        if layout == "sparse":
            flags = android_resources.ARSC_TYPE_SPARSE
            array = b"".join(struct.pack("<HH", i, offset // 4) for i, offset in enumerate(offsets))
            count = len(offsets)
        elif layout == "compact":
            flags = android_resources.ARSC_TYPE_OFFSET16
            array = b"".join(struct.pack("<H", offset // 4) for offset in offsets) + struct.pack("<H", 0xFFFF)
            count = len(offsets) + 1
        else:
            flags = 0
            array = b"".join(struct.pack("<I", offset) for offset in offsets) + struct.pack("<I", 0xFFFFFFFF)
            count = len(offsets) + 1
        array += b"\0" * (-len(array) % 4)
        config = struct.pack("<I", 64) + bytes(60)
        header_size = 8 + 12 + len(config)
        body = struct.pack("<BBHII", type_id, flags, 0, count, header_size + len(array)) + config + array + entries
        chunks += struct.pack("<HHI", 0x0201, header_size, 8 + len(body)) + body
    for set_name, policies in (overlayable or {}).items():
        inner = b""
        for flags, names in policies:
            refs = [(0x7F << 24) | ((types.index(n.split("/", 1)[0]) + 1) << 16)
                    | resources[n.split("/", 1)[0]].index(n.split("/", 1)[1]) for n in names]
            policy_body = struct.pack("<II", flags, len(refs)) + b"".join(struct.pack("<I", r) for r in refs)
            inner += struct.pack("<HHI", make_image.ARSC_OVERLAYABLE_POLICY, 16, 8 + len(policy_body)) + policy_body
        head = set_name.encode("utf-16-le").ljust(512, b"\0") + "".encode("utf-16-le").ljust(512, b"\0")
        chunks += struct.pack("<HHI", make_image.ARSC_OVERLAYABLE, 8 + len(head), 8 + len(head) + len(inner)) \
            + head + inner
    name = "com.example".encode("utf-16-le").ljust(256, b"\0")
    package_body = (struct.pack("<I", 0x7F) + name
                    + struct.pack("<IIIII", 288, len(types), 288 + len(type_pool), len(keys), 0)
                    + type_pool + key_pool + chunks)
    package = struct.pack("<HHI", 0x0200, 288, 8 + len(package_body)) + package_body
    globals_pool = string_pool(["res/x.xml"])
    return struct.pack("<HHII", 0x0002, 12, 12 + len(globals_pool) + len(package), 1) + globals_pool + package


def table_of(names, public=(), overlayable=None, layout="full"):
    """A resource table that defines exactly `names` ("type/name"), with those `public`
    names public and the overlayable sets `overlayable` (see resource_table)."""
    resources = {}
    for name in names:
        kind, entry = name.split("/", 1)
        resources.setdefault(kind, []).append(entry)
    return resource_table(resources, layout=layout, public=public, overlayable=overlayable)


# Every framework resource the system screen overlays name, as checked in the framework-res
# of the Android 16 (15581820) and Android 17 (16373615) images: public in both, or (named
# @*android:) there in both. A name the overlays start to use is checked the same way before
# it goes here; aapt2 refuses to link an overlay that names a private one as public, as
# colorSurface was.
FRAMEWORK_PUBLIC_CHECKED = {
    "attr/accessibilityHeading", "attr/animateLayoutChanges", "attr/autoMirrored", "attr/background",
    "attr/bottomLeftRadius", "attr/bottomRightRadius", "attr/buttonBarNegativeButtonStyle",
    "attr/buttonBarNeutralButtonStyle", "attr/buttonBarPositiveButtonStyle", "attr/buttonBarStyle",
    "attr/clickable", "attr/clipToOutline", "attr/clipToPadding", "attr/color", "attr/colorBackground",
    "attr/colorControlHighlight", "attr/elevation", "attr/ellipsize", "attr/end", "attr/fillColor",
    "attr/fillViewport", "attr/focusable", "attr/focusedByDefault", "attr/fontFamily", "attr/foreground",
    "attr/gravity", "attr/hasCode", "attr/height", "attr/id", "attr/importantForAccessibility",
    "attr/isStatic", "attr/keyboardNavigationCluster", "attr/layoutDirection", "attr/layout_height",
    "attr/layout_marginEnd", "attr/layout_marginStart", "attr/layout_marginTop", "attr/layout_weight",
    "attr/layout_width", "attr/listPreferredItemPaddingEnd", "attr/listPreferredItemPaddingStart",
    "attr/maxLines", "attr/maxWidth", "attr/minHeight", "attr/minSdkVersion", "attr/orientation",
    "attr/paddingBottom", "attr/paddingEnd", "attr/paddingStart", "attr/paddingTop", "attr/pathData",
    "attr/priority", "attr/radius", "attr/requiredSystemPropertyName", "attr/requiredSystemPropertyValue",
    "attr/resourcesMap", "attr/scrollIndicators", "attr/targetName",
    "attr/scrollbarAlwaysDrawVerticalTrack", "attr/selectableItemBackground", "attr/shape", "attr/src",
    "attr/start", "attr/strokeColor", "attr/strokeLineCap", "attr/strokeWidth", "attr/targetPackage",
    "attr/targetSdkVersion", "attr/text", "attr/textAppearance", "attr/textColor", "attr/textColorPrimary",
    "attr/textColorSecondary", "attr/textSize", "attr/textStyle", "attr/tint", "attr/topLeftRadius",
    "attr/topRightRadius", "attr/touchscreenBlocksFocus", "attr/viewportHeight", "attr/viewportWidth",
    "attr/visibility", "attr/width", "color/white", "id/button1", "id/button2", "id/button3", "id/message",
    "string/search_go", "style/TextAppearance.DeviceDefault.Headline",
}
FRAMEWORK_PRIVATE_CHECKED = {
    "color/system_on_surface_dark", "color/system_on_surface_light", "color/system_on_surface_variant_dark",
    "color/system_on_surface_variant_light", "color/system_surface_bright_dark",
    "color/system_surface_bright_light", "color/system_surface_container_highest_dark",
    "color/system_surface_container_highest_light", "dimen/toast_elevation", "dimen/toast_width",
    "drawable/toast_frame", "id/buttonPanel", "id/spacer", "string/global_action_settings",
    "style/TextAppearance.Material.DialogWindowTitle", "style/TextAppearance.Material.Widget.ActionBar.Title",
    "style/TextAppearance.Material.WindowTitle", "style/TextAppearance.Toast",
}


def overlay_framework_references(apk):
    """What the sources of the system screen overlay file `apk` name of the framework (see
    make_image.framework_references)."""
    with tempfile.TemporaryDirectory() as tmp:
        make_image.system_overlay_sources(Path(tmp), apk)
        return make_image.framework_references(tmp)


def linkable_framework_table(overlaid=()):
    """A framework-res table every system screen overlay links against: everything they name
    there, public, and `overlaid` ("type/name")."""
    named = {name for apk in make_image.SYSTEM_OVERLAY_FILES
             for name, _ in overlay_framework_references(apk).values()}
    return table_of(sorted(named | set(overlaid)), public=named)


def complex_dp(dp):
    """`dp` as a compiled dimension in dp, with 15 fraction bits, as aapt2 writes 35.4198dp."""
    return (round(dp * (1 << 15)) << 8) | (2 << 4) | make_image.ARSC_UNIT_DIP


def dimens_table(configs, booleans=None):
    """A compiled resource table of dimens in dp: one type chunk for each of `configs`, a list
    of (density, smallest width in dp, {name: dp}), each 0 where the configuration has none;
    and, after them, the booleans `booleans` ({name: value}) in the default configuration."""
    names = sorted({name for _, _, values in configs for name in values})
    bool_names = sorted(booleans or {})
    type_pool = string_pool(["dimen", "bool"] if bool_names else ["dimen"])
    key_pool = string_pool(names + bool_names)
    spec_body = struct.pack("<BBHI", 1, 0, 0, len(names)) + bytes(4 * len(names))
    chunks = struct.pack("<HHI", make_image.ARSC_TYPE_SPEC, 16, 8 + len(spec_body)) + spec_body
    for density, smallest_width, values in configs:
        entries, offsets = b"", []
        for i, name in enumerate(names):
            if name not in values:
                offsets.append(android_resources.ARSC_NO_ENTRY)
                continue
            offsets.append(len(entries))
            entries += struct.pack("<HHI", 8, 0, i) + struct.pack("<HBBI", 8, 0, 0x05, complex_dp(values[name]))
        array = b"".join(struct.pack("<I", offset) for offset in offsets)
        config = bytearray(struct.pack("<I", 64) + bytes(60))
        struct.pack_into("<H", config, make_image.ARSC_CONFIG_DENSITY, density)
        struct.pack_into("<H", config, make_image.ARSC_CONFIG_SMALLEST_WIDTH, smallest_width)
        header_size = 8 + 12 + len(config)
        body = struct.pack("<BBHII", 1, 0, 0, len(names), header_size + len(array)) + bytes(config) + array + entries
        chunks += struct.pack("<HHI", make_image.ARSC_TYPE, header_size, 8 + len(body)) + body
    if bool_names:
        spec_body = struct.pack("<BBHI", 2, 0, 0, len(bool_names)) + bytes(4 * len(bool_names))
        chunks += struct.pack("<HHI", make_image.ARSC_TYPE_SPEC, 16, 8 + len(spec_body)) + spec_body
        entries, offsets = b"", []
        for i, name in enumerate(bool_names):
            offsets.append(len(entries))
            entries += struct.pack("<HHI", 8, 0, len(names) + i) + struct.pack(
                "<HBBI", 8, 0, 0x12, 0xFFFFFFFF if booleans[name] else 0)
        array = b"".join(struct.pack("<I", offset) for offset in offsets)
        config = struct.pack("<I", 64) + bytes(60)
        header_size = 8 + 12 + len(config)
        body = struct.pack("<BBHII", 2, 0, 0, len(bool_names), header_size + len(array)) + config + array + entries
        chunks += struct.pack("<HHI", make_image.ARSC_TYPE, header_size, 8 + len(body)) + body
    name = "io.github.thisisthepy.dsa.overlay.framework".encode("utf-16-le").ljust(256, b"\0")
    package_body = (struct.pack("<I", 0x7F) + name
                    + struct.pack("<IIIII", 288, 2 if bool_names else 1, 288 + len(type_pool),
                                  len(names) + len(bool_names), 0)
                    + type_pool + key_pool + chunks)
    package = struct.pack("<HHI", 0x0200, 288, 8 + len(package_body)) + package_body
    globals_pool = string_pool(["x"])
    return struct.pack("<HHII", 0x0002, 12, 12 + len(globals_pool) + len(package), 1) + globals_pool + package


def status_bar_configs(heights, names=None):
    """The configurations of status bar heights: each of `names` (the status bar heights) in
    every density of `heights` ({density: dp}, 0 for the values without a density), and in the
    values without a density the highest of them unless `heights` gives one."""
    names = names or make_image.STATUS_BAR_DIMENS
    heights = dict(heights)
    heights.setdefault(0, max(heights.values()))
    return [(density, 0, {name: dp for name in names}) for density, dp in sorted(heights.items())]


def navigation_bar_configs(dp=0, smallest_widths=None):
    """The configurations of navigation bar heights: each of make_image.NAVIGATION_BAR_DIMENS
    at `dp` for each of `smallest_widths` (the framework's by default)."""
    widths = make_image.NAVIGATION_BAR_SMALLEST_WIDTHS if smallest_widths is None else smallest_widths
    return [(0, sw, {name: dp for name in make_image.NAVIGATION_BAR_DIMENS}) for sw in widths]


def status_bar_table(heights, names=None):
    """A compiled resource table of the status bar heights alone (see status_bar_configs)."""
    return dimens_table(status_bar_configs(heights, names))


def framework_overlay_table(heights=None, navigation=None, booleans=None):
    """The framework overlay's compiled dimens and booleans: the status bar heights (the title
    bar's by default), the navigation bar heights (0 at the framework's widths by default), and
    the booleans (make_image.FRAMEWORK_OVERLAY_BOOLEANS by default)."""
    heights = make_image.status_bar_heights() if heights is None else heights
    navigation = navigation_bar_configs() if navigation is None else navigation
    booleans = make_image.FRAMEWORK_OVERLAY_BOOLEANS if booleans is None else booleans
    return dimens_table(status_bar_configs(heights) + navigation, booleans)


def booleans_table(values):
    """A compiled resource table of the booleans `values` ({name: value}) in the default
    configuration, as aapt2 writes an overlay's."""
    names = sorted(values)
    type_pool, key_pool = string_pool(["bool"]), string_pool(names)
    spec_body = struct.pack("<BBHI", 1, 0, 0, len(names)) + bytes(4 * len(names))
    chunks = struct.pack("<HHI", make_image.ARSC_TYPE_SPEC, 16, 8 + len(spec_body)) + spec_body
    entries, offsets = b"", []
    for i, name in enumerate(names):
        offsets.append(len(entries))
        entries += struct.pack("<HHI", 8, 0, i) + struct.pack("<HBBI", 8, 0, 0x12, 0xFFFFFFFF if values[name] else 0)
    array = b"".join(struct.pack("<I", offset) for offset in offsets)
    config = struct.pack("<I", 64) + bytes(60)
    header_size = 8 + 12 + len(config)
    body = struct.pack("<BBHII", 1, 0, 0, len(names), header_size + len(array)) + config + array + entries
    chunks += struct.pack("<HHI", make_image.ARSC_TYPE, header_size, 8 + len(body)) + body
    name = make_image.SETTINGS_OVERLAY_PACKAGE.encode("utf-16-le").ljust(256, b"\0")
    package_body = (struct.pack("<I", 0x7F) + name
                    + struct.pack("<IIIII", 288, 1, 288 + len(type_pool), len(names), 0)
                    + type_pool + key_pool + chunks)
    package = struct.pack("<HHI", 0x0200, 288, 8 + len(package_body)) + package_body
    globals_pool = string_pool(["x"])
    return struct.pack("<HHII", 0x0002, 12, 12 + len(globals_pool) + len(package), 1) + globals_pool + package


def apk_with_table(table, files=None):
    """An APK holding the resource table `table` and `files`."""
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as archive:
        archive.writestr("resources.arsc", table)
        for name, data in (files or {}).items():
            archive.writestr(name, data)
    return out.getvalue()


APP_EXPANDED = 0x7F040249
APP_BAR = "com.google.android.material.appbar.AppBarLayout"
SETTINGS_TITLE_LAYOUT = "res/layout-v36/settingslib_expressive_collapsing_toolbar_content_layout.xml"
NS = "{http://schemas.android.com/apk/res/android}"
APP_NS = "{http://schemas.android.com/apk/res-auto}"


class SystemScreenDesignTests(unittest.TestCase):
    """The design of the screens Android draws itself: overlays built against each image's
    own framework-res and app, a large title that folds, rounded cards, bold titles, a blue
    accent in both themes, and rounded dialogs with their buttons side by side."""

    @staticmethod
    def sources(write):
        """The files an overlay's sources writer puts in a folder, by path."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root)
            return {path.relative_to(root).as_posix(): path.read_text()
                    for path in root.rglob("*") if path.is_file()}

    def every_overlay(self):
        return {
            "DsaFrameworkOverlay.apk": self.sources(make_image.framework_overlay_sources),
            "DsaSettingsOverlay.apk": self.sources(make_image.settings_overlay_sources),
            **{apk: self.sources(lambda root, apk=apk: make_image.design_overlay_sources(root, apk))
               for apk in make_image.DESIGN_OVERLAYS},
        }

    def test_fr34_a_resource_table_is_read_in_every_entry_layout_aapt2_writes(self):
        resources = {"dimen": ["settingslib_toolbar_layout_height", "settingslib_preference_corner_radius"],
                     "style": ["SettingsLibCollapsingToolbarTitle.Expanded"], "id": ["app_bar"]}
        wanted = {"dimen/settingslib_toolbar_layout_height", "dimen/settingslib_preference_corner_radius",
                  "style/SettingsLibCollapsingToolbarTitle.Expanded", "id/app_bar"}
        for layout in ("full", "compact", "sparse"):
            self.assertEqual(make_image.arsc_resource_names(resource_table(resources, layout)), wanted, layout)
        with self.assertRaises(ValueError):
            make_image.arsc_resource_names(b"\x03\x00\x08\x00\x08\x00\x00\x00")

    def test_fr34_a_resource_table_says_which_resources_are_public(self):
        # framework-res keeps its private attributes in a type of their own, so the public
        # ones keep their ids; a reference names them attr/ all the same.
        resources = {"attr": ["colorBackground"], "^attr-private": ["colorSurface"],
                     "color": ["white", "system_surface_bright_light"]}
        public = {"attr/colorBackground", "color/white"}
        wanted = {"attr/colorBackground": True, "attr/colorSurface": False, "color/white": True,
                  "color/system_surface_bright_light": False}
        for layout in ("full", "compact", "sparse"):
            self.assertEqual(make_image.arsc_resources(resource_table(resources, layout, public)), wanted, layout)

    def test_fr34_an_overlay_may_name_only_what_framework_res_has_and_shows_it(self):
        framework = table_of(
            ["attr/colorBackground", "attr/colorSurface", "attr/color", "attr/hiddenAttribute",
             "color/hidden", "color/white"],
            public={"attr/colorBackground", "attr/color", "color/white"})
        with tempfile.TemporaryDirectory() as tmp:
            res = Path(tmp) / "res/drawable"
            res.mkdir(parents=True)
            (res / "a.xml").write_text(
                f'<shape {make_image.ANDROID_XMLNS} android:hiddenAttribute="1">\n'
                '    <solid android:color="?android:attr/colorSurface" />\n'
                '    <stroke android:color="@android:color/hidden" />\n'
                '    <solid android:color="@*android:dimen/gone" />\n'
                '    <fine android:color="?android:attr/colorBackground" />\n'
                '    <fine android:color="@*android:color/hidden" />\n'
                '    <fine android:color="@android:color/white" />\n'
                '</shape>\n')
            (Path(tmp) / "res/values").mkdir()
            (Path(tmp) / "res/values/styles.xml").write_text(
                '<resources><style name="A"><item name="android:hiddenStyleItem">1</item></style></resources>\n')
            problems = make_image.framework_reference_problems(tmp, framework)
        self.assertEqual(len(problems), 5, problems)
        for text in ("android:hiddenAttribute", "?android:attr/colorSurface", "@android:color/hidden",
                     "@*android:dimen/gone", "android:hiddenStyleItem"):
            self.assertTrue(any(problem.startswith(text + " ") for problem in problems), (text, problems))

    def test_fr34_the_overlays_name_only_framework_resources_checked_in_android_16_and_17(self):
        # The image's build links each overlay against its framework-res and stops at the first
        # resource that is missing or private; this catches one before an image is made.
        for apk in make_image.SYSTEM_OVERLAY_FILES:
            for text, (name, needs_public) in overlay_framework_references(apk).items():
                checked = FRAMEWORK_PUBLIC_CHECKED | (set() if needs_public else FRAMEWORK_PRIVATE_CHECKED)
                self.assertIn(name, checked,
                              f"{apk} names {text}, which no one checked is "
                              f"{'public' if needs_public else 'there'} in the framework-res of "
                              "Android 16 and 17")

    def test_fr34_every_overlay_s_framework_references_are_checked_before_any_is_linked(self):
        tables = {apk: table_of(make_image.overlaid_resources(apk)) for apk in make_image.SYSTEM_OVERLAY_FILES}
        named = {name for apk in make_image.SYSTEM_OVERLAY_FILES
                 for name, _ in overlay_framework_references(apk).values()}
        overlaid = make_image.overlaid_resources("DsaFrameworkOverlay.apk")
        # The search bar's press highlight is gone and the primary text colour is private.
        tables["DsaFrameworkOverlay.apk"] = table_of(
            sorted((named | set(overlaid)) - {"attr/selectableItemBackground"}),
            public=named - {"attr/textColorPrimary"})
        with tempfile.TemporaryDirectory() as tmp, patch.object(make_image, "run") as run:
            with self.assertRaises(ValueError) as raised:
                make_image.build_system_overlays(Path("/sdk/aapt2"), Path(tmp) / "framework-res.apk",
                                                 Path(tmp), tables)
            run.assert_not_called()
        message = str(raised.exception)
        self.assertIn("DsaSettingsOverlay.apk: ?android:attr/selectableItemBackground names "
                      "attr/selectableItemBackground, which this image's framework-res does not have", message)
        self.assertIn("DsaPackageInstallerOverlay.apk: ?android:attr/textColorPrimary", message)
        self.assertIn("DsaSettingsOverlay.apk: ?android:attr/textColorPrimary", message)
        self.assertIn("keeps private", message)

    def test_fr34_every_target_package_has_an_overlay(self):
        targets = {overlay["target"] for overlay in make_image.SYSTEM_OVERLAYS}
        self.assertEqual(targets, {"android", "com.android.settings", "com.android.documentsui",
                                   "com.android.permissioncontroller", "com.android.packageinstaller",
                                   "com.android.intentresolver", "com.android.providers.settings"})
        for apk, files in self.every_overlay().items():
            overlay = make_image.system_overlay(apk)
            manifest = ET.fromstring(files["AndroidManifest.xml"])
            self.assertEqual(manifest.get("package"), overlay["package"])
            element = manifest.find("overlay")
            self.assertEqual(element.get(NS + "targetPackage"), overlay["target"])
            # Static: enabled at every boot, and no app or user can turn it off.
            self.assertEqual(element.get(NS + "isStatic"), "true")
            self.assertEqual(manifest.find("application").get(NS + "hasCode"), "false")
            if apk != "DsaFrameworkOverlay.apk":
                # Only a resource map makes the framework rewrite the overlay's references to
                # the app's ids and attributes into the app's own.
                resources_map = element.get(NS + "resourcesMap").removeprefix("@xml/")
                mapping = ET.fromstring(files[f"res/xml/{resources_map}.xml"])
                targets = {item.get("target") for item in mapping.findall("item")}
                self.assertEqual(targets, set(make_image.overlaid_resources(apk)), apk)

    def test_fr34_the_overlays_are_built_against_the_images_framework_res_and_each_app(self):
        tables = {apk: table_of(make_image.overlaid_resources(apk)) for apk in make_image.SYSTEM_OVERLAY_FILES}
        tables["DsaFrameworkOverlay.apk"] = linkable_framework_table(
            make_image.overlaid_resources("DsaFrameworkOverlay.apk"))
        with tempfile.TemporaryDirectory() as tmp, patch.object(make_image, "run") as run:
            root = Path(tmp)
            framework, settings, others = make_image.build_system_overlays(
                Path("/sdk/aapt2"), root / "framework-res.apk", root, tables)
            self.assertEqual(set(others), set(make_image.DESIGN_OVERLAYS))
            links = [call.args for call in run.call_args_list if call.args[1] == "link"]
            self.assertEqual(len(links), len(make_image.SYSTEM_OVERLAYS))
            for link in links:
                self.assertIn(root / "framework-res.apk", link)
                # The record goes in as an asset.
                self.assertIn("-A", link)
            for apk_path in [framework, settings, *others.values()]:
                apk = Path(apk_path).name
                record = json.loads((Path(apk_path).parent / make_image.SYSTEM_OVERLAY_RECORD).read_text())
                self.assertEqual(record["target"], make_image.system_overlay(apk)["target"])
                self.assertEqual(record["framework_res"],
                                 hashlib.sha256(tables["DsaFrameworkOverlay.apk"]).hexdigest())
                self.assertEqual(record["target_resources"], hashlib.sha256(tables[apk]).hexdigest())

    def test_fr34_an_overlay_written_for_another_build_of_its_app_stops_the_image(self):
        tables = {apk: table_of(make_image.overlaid_resources(apk)) for apk in make_image.SYSTEM_OVERLAY_FILES}
        tables["DsaFrameworkOverlay.apk"] = linkable_framework_table(
            overlaid=make_image.overlaid_resources("DsaFrameworkOverlay.apk"))
        tables["DsaSettingsOverlay.apk"] = table_of(
            [name for name in make_image.overlaid_resources("DsaSettingsOverlay.apk")
             if name != "style/SettingsLibTheme.CollapsingToolbar.Expressive"])
        with tempfile.TemporaryDirectory() as tmp, patch.object(make_image, "run"):
            with self.assertRaisesRegex(ValueError, "SettingsLibTheme.CollapsingToolbar.Expressive"):
                make_image.build_system_overlays(Path("/sdk/aapt2"), Path(tmp) / "framework-res.apk",
                                                 Path(tmp), tables)

    # The overlayable set each app the image overlays declares the overlaid resources in, as
    # aapt2 dump overlayable shows them in the Android 17 (16373615) image's DocumentsUI,
    # PermissionController and IntentResolver. framework-res, Settings and PackageInstaller
    # declare none.
    OVERLAYABLE_SETS = {
        "DsaDocumentsUiOverlay.apk": "DocumentsUICustomization",
        "DsaPermissionControllerOverlay.apk": "PermissionControllerStyles",
        "DsaIntentResolverOverlay.apk": "IntentResolver",
    }
    # product|system|vendor, DocumentsUI's policy.
    VENDOR_POLICY = 0x02 | 0x04 | 0x08

    def target_with_sets(self, apk, name=None, policy=None, leave_out=()):
        """A table of the app `apk` overlays that declares its overlayable set (`name`, or the
        app's own), with the overlaid resources in it but `leave_out`, under `policy`."""
        overlaid = make_image.overlaid_resources(apk)
        return table_of(overlaid + ["id/not_overlayable"], overlayable={
            name or self.OVERLAYABLE_SETS[apk]: [(self.VENDOR_POLICY if policy is None else policy,
                                                  [r for r in overlaid if r not in leave_out])],
            "Another": [(self.VENDOR_POLICY, ["id/not_overlayable"])]})

    def test_fr42_an_overlayable_set_is_read_from_a_resource_table(self):
        names = ["bool/force_material3", "color/primary", "dimen/grid_item_radius"]
        for layout in ("full", "compact", "sparse"):
            table = table_of(names, overlayable={"DocumentsUICustomization": [
                (0x0E, ["bool/force_material3", "color/primary"]), (0x10, ["dimen/grid_item_radius"])]},
                layout=layout)
            self.assertEqual(make_image.arsc_overlayables(table), {"DocumentsUICustomization": [
                (0x0E, {"bool/force_material3", "color/primary"}), (0x10, {"dimen/grid_item_radius"})]}, layout)
        self.assertEqual(make_image.arsc_overlayables(table_of(names)), {})

    def test_fr42_each_overlay_names_the_overlayable_set_of_the_app_it_overlays(self):
        # DocumentsUI, PermissionController and IntentResolver declare overlayable sets, so
        # idmap2 maps an overlay of theirs only when its manifest names the set: without it
        # Files kept its old look and none of the image's blue scheme (the overlay was listed
        # but never enabled, and force_material3 stayed false).
        named = {overlay["apk"]: overlay.get("overlayable") for overlay in make_image.SYSTEM_OVERLAYS}
        self.assertEqual({apk: name for apk, name in named.items() if name}, self.OVERLAYABLE_SETS)
        for apk, files in self.every_overlay().items():
            element = ET.fromstring(files["AndroidManifest.xml"]).find("overlay")
            self.assertEqual(element.get(NS + "targetName"), self.OVERLAYABLE_SETS.get(apk), apk)

    def test_fr42_an_overlay_idmap2_would_map_nothing_of_is_refused(self):
        for apk in self.OVERLAYABLE_SETS:
            overlay = make_image.system_overlay(apk)
            overlaid = make_image.overlaid_resources(apk)
            with self.subTest(apk=apk):
                self.assertEqual(make_image.overlayable_problems(overlay, overlaid, self.target_with_sets(apk)), [])
                unnamed = {**overlay, "overlayable": None}
                self.assertIn("names none", " ".join(
                    make_image.overlayable_problems(unnamed, overlaid, self.target_with_sets(apk))))
                self.assertIn("does not declare", " ".join(make_image.overlayable_problems(
                    overlay, overlaid, self.target_with_sets(apk, name="SomethingElse"))))
                self.assertIn(f"is not in {overlay['target']}'s overlayable set", " ".join(
                    make_image.overlayable_problems(overlay, overlaid,
                                                    self.target_with_sets(apk, leave_out=overlaid[:1]))))
                # Signature only: an overlay in /vendor/overlay is not signed with the app's key.
                self.assertIn("vendor partition's policy", " ".join(make_image.overlayable_problems(
                    overlay, overlaid, self.target_with_sets(apk, policy=0x10))))
        # An app that declares no set takes a preinstalled overlay whatever it names.
        overlay = make_image.system_overlay("DsaPackageInstallerOverlay.apk")
        overlaid = make_image.overlaid_resources("DsaPackageInstallerOverlay.apk")
        self.assertEqual(make_image.overlayable_problems(overlay, overlaid, table_of(overlaid)), [])

    def test_fr42_an_overlay_that_would_never_be_applied_stops_the_image(self):
        tables = {apk: table_of(make_image.overlaid_resources(apk)) for apk in make_image.SYSTEM_OVERLAY_FILES}
        tables["DsaFrameworkOverlay.apk"] = linkable_framework_table(
            overlaid=make_image.overlaid_resources("DsaFrameworkOverlay.apk"))
        for apk in self.OVERLAYABLE_SETS:
            tables[apk] = self.target_with_sets(apk)
        with tempfile.TemporaryDirectory() as tmp, patch.object(make_image, "run"):
            make_image.build_system_overlays(Path("/sdk/aapt2"), Path(tmp) / "framework-res.apk", Path(tmp), tables)
        overlays = [{**o, "overlayable": None} if o["apk"] == "DsaDocumentsUiOverlay.apk" else o
                    for o in make_image.SYSTEM_OVERLAYS]
        with tempfile.TemporaryDirectory() as tmp, patch.object(make_image, "run"), \
                patch.object(make_image, "SYSTEM_OVERLAYS", overlays):
            with self.assertRaisesRegex(ValueError, "DsaDocumentsUiOverlay.apk would never be applied"):
                make_image.build_system_overlays(Path("/sdk/aapt2"), Path(tmp) / "framework-res.apk",
                                                 Path(tmp), tables)

    def image(self, framework_table=b"", break_settings=False, without=None):
        """The names and files of a target_files with every overlay, built against
        `framework_table` (the image's own when empty), its framework-res, and its apps."""
        own = table_of(["dimen/config_dialogCornerRadius"])
        files = {make_image.FRAMEWORK_RES: apk_with_table(own)}
        for overlay in make_image.SYSTEM_OVERLAYS:
            app = table_of([f"id/{overlay['apk']}"])
            if overlay["target_apk"] and overlay["target"] != "android":
                files["SYSTEM" + overlay["target_apk"]] = apk_with_table(app)
            if break_settings and overlay["target"] == "com.android.settings":
                app = table_of(["id/another_build"])
            record = make_image.overlay_record(overlay["target"], framework_table or own,
                                               own if overlay["target"] == "android" else app)
            if overlay["apk"] != without:
                table = framework_overlay_table() if overlay["target"] == "android" \
                    else booleans_table(make_image.SETTINGS_OVERLAY_BOOLEANS) \
                    if overlay["target"] == "com.android.settings" else b"overlay"
                files[f"VENDOR/overlay/{overlay['apk']}"] = apk_with_table(
                    table, {make_image.SYSTEM_OVERLAY_RECORD: json.dumps(record)})
        return list(files), files.__getitem__

    def test_fr1_check_image_rejects_a_settings_overlay_that_still_shows_the_emergency_gesture(self):
        # Without the switch off, Settings' Safety & emergency page asks EmergencyInfo's
        # provider, which the image does not have, and Settings ends when the page opens.
        self.assertEqual(
            make_image.settings_overlay_problems(booleans_table(make_image.SETTINGS_OVERLAY_BOOLEANS)), [])
        names, read = self.image()
        files = {name: read(name) for name in names}
        path = make_image.SETTINGS_OVERLAY_APK
        with zipfile.ZipFile(io.BytesIO(files[path])) as apk:
            record = apk.read(make_image.SYSTEM_OVERLAY_RECORD)
        for table, wanted in [
            # Settings' own value.
            (booleans_table({EMERGENCY_GESTURE_SHOWN: True}), f"{EMERGENCY_GESTURE_SHOWN} is true, not false"),
            # An overlay made before the switch.
            (booleans_table({"config_other": False}), f"{EMERGENCY_GESTURE_SHOWN} has no value"),
            (b"overlay", "its resource table cannot be read"),
        ]:
            files[path] = apk_with_table(table, {make_image.SYSTEM_OVERLAY_RECORD: record})
            problems = make_image.system_overlay_problems(list(files), files.__getitem__)
            self.assertEqual(len(problems), 1, problems)
            self.assertIn("Settings ends when the page opens", problems[0])
            self.assertIn(wanted, problems[0])

    def test_fr1_check_image_rejects_a_framework_overlay_that_keeps_adaptive_brightness(self):
        # Adaptive brightness sets a level the guest's display passes to nothing on a PC.
        names, read = self.image()
        files = {name: read(name) for name in names}
        path = make_image.FRAMEWORK_OVERLAY_APK
        with zipfile.ZipFile(io.BytesIO(files[path])) as apk:
            record = apk.read(make_image.SYSTEM_OVERLAY_RECORD)
        adaptive = make_image.ADAPTIVE_BRIGHTNESS
        for booleans, wanted in [
            # Cuttlefish's own value.
            ({**make_image.FRAMEWORK_OVERLAY_BOOLEANS, adaptive: True}, f"{adaptive} is true, not false"),
            # An overlay made before the switch.
            ({name: value for name, value in make_image.FRAMEWORK_OVERLAY_BOOLEANS.items() if name != adaptive},
             f"{adaptive} has no value"),
        ]:
            files[path] = apk_with_table(framework_overlay_table(booleans=booleans),
                                         {make_image.SYSTEM_OVERLAY_RECORD: record})
            problems = make_image.system_overlay_problems(list(files), files.__getitem__)
            self.assertEqual(len(problems), 1, problems)
            self.assertIn("Settings offers adaptive brightness", problems[0])
            self.assertIn(wanted, problems[0])

    def test_fr34_check_image_accepts_overlays_built_against_its_framework_res_and_apps(self):
        self.assertEqual(make_image.system_overlay_problems(*self.image()), [])

    def test_fr34_check_image_rejects_an_image_missing_an_overlay(self):
        for apk in make_image.SYSTEM_OVERLAY_FILES:
            problems = make_image.system_overlay_problems(*self.image(without=apk))
            self.assertEqual(len(problems), 1, apk)
            self.assertIn(f"VENDOR/overlay/{apk} is missing", problems[0])

    def test_fr34_check_image_rejects_an_overlay_built_against_another_framework_res(self):
        problems = make_image.system_overlay_problems(*self.image(framework_table=table_of(["id/other"])))
        self.assertEqual(len(problems), len(make_image.SYSTEM_OVERLAYS))
        self.assertTrue(all("built against another framework-res" in problem for problem in problems))

    def test_fr34_check_image_rejects_an_overlay_built_for_another_build_of_its_app(self):
        problems = make_image.system_overlay_problems(*self.image(break_settings=True))
        self.assertEqual(len(problems), 1)
        self.assertIn("DsaSettingsOverlay.apk was built for another build of com.android.settings", problems[0])

    def test_fr22_check_image_rejects_a_framework_overlay_whose_status_bar_is_not_the_title_bar(self):
        names, read = self.image()
        files = {name: read(name) for name in names}
        path = make_image.FRAMEWORK_OVERLAY_APK
        with zipfile.ZipFile(io.BytesIO(files[path])) as apk:
            record = apk.read(make_image.SYSTEM_OVERLAY_RECORD)
        phone = {density: 24 for density in make_image.status_bar_heights()}
        files[path] = apk_with_table(status_bar_table(phone), {make_image.SYSTEM_OVERLAY_RECORD: record})
        problems = make_image.system_overlay_problems(list(files), files.__getitem__)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("does not line up with the window's title bar", problems[0])
        self.assertIn("status_bar_height is 24 (unit 1) at 262 dpi, not the title bar's 58 px there", problems[0])
        files[path] = apk_with_table(b"overlay", {make_image.SYSTEM_OVERLAY_RECORD: record})
        problems = make_image.system_overlay_problems(list(files), files.__getitem__)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("cannot be read", problems[0])

    def test_fr22_check_image_rejects_a_framework_overlay_whose_navigation_bar_is_not_0(self):
        names, read = self.image()
        files = {name: read(name) for name in names}
        path = make_image.FRAMEWORK_OVERLAY_APK
        with zipfile.ZipFile(io.BytesIO(files[path])) as apk:
            record = apk.read(make_image.SYSTEM_OVERLAY_RECORD)
        for navigation, wanted in [
            # Android's own values: 48 dp, and 56 dp from a smallest width of 900 dp.
            ([(0, 0, {name: 48 for name in make_image.NAVIGATION_BAR_DIMENS}),
              (0, 900, {name: 56 for name in make_image.NAVIGATION_BAR_DIMENS})],
             "navigation_bar_height is 56 (unit 1) at sw900dp, not 0 dp"),
            # A gesture navigation phone's 24 dp, which leaves an empty band in a window.
            (navigation_bar_configs(dp=24), "navigation_bar_height is 24 (unit 1) at any width, not 0 dp"),
            # 0 without a value for the guest display's width, where Android's 56 dp stands.
            (navigation_bar_configs(smallest_widths=[0]),
             "navigation_bar_frame_height has no value for a smallest width of 900 dp"),
        ]:
            files[path] = apk_with_table(framework_overlay_table(navigation=navigation),
                                         {make_image.SYSTEM_OVERLAY_RECORD: record})
            problems = make_image.system_overlay_problems(list(files), files.__getitem__)
            self.assertEqual(len(problems), 1, problems)
            self.assertIn("leaves an empty band along the window's bottom edge", problems[0])
            self.assertIn(wanted, problems[0])

    def test_fr34_check_image_rejects_an_overlay_that_does_not_say_what_it_was_built_against(self):
        names, read = self.image()
        files = {name: read(name) for name in names}
        files["VENDOR/overlay/DsaIntentResolverOverlay.apk"] = apk_with_table(b"overlay")
        problems = make_image.system_overlay_problems(list(files), files.__getitem__)
        self.assertEqual(len(problems), 1)
        self.assertIn("DsaIntentResolverOverlay.apk does not say which framework-res", problems[0])

    def test_fr34_check_image_runs_the_overlay_check(self):
        check_script = Path(__file__).with_name("check-image.py")
        outputs = []
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            for framework_table in (b"", table_of(["id/other"])):
                names, read = self.image(framework_table=framework_table)
                with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                    archive.writestr("META/apkcerts.txt", "")
                    archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                    for name in names:
                        archive.writestr(name, read(name))
                outputs.append(subprocess.run([sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                                              capture_output=True, text=True).stdout)
        self.assertNotIn("built against another framework-res", outputs[0])
        for apk in make_image.SYSTEM_OVERLAY_FILES:
            self.assertNotIn(f"{apk} is missing", outputs[0])
            self.assertIn(f"VENDOR/overlay/{apk} was built against another framework-res", outputs[1])

    def test_fr34_the_image_carries_every_overlay_with_the_platform_key(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            overlays = {}
            for apk in make_image.DESIGN_OVERLAYS:
                (root / apk).write_bytes(apk.encode())
                overlays[apk] = root / apk
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("META/apkcerts.txt", 'name="DsaPackageInstallerOverlay.apk" certificate="x"\n')
            make_image.modify(source, root / "modified.zip", overlays=overlays)
            with zipfile.ZipFile(root / "modified.zip") as archive:
                certs = archive.read("META/apkcerts.txt").decode()
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode()
                for apk in make_image.DESIGN_OVERLAYS:
                    self.assertEqual(archive.read(f"VENDOR/overlay/{apk}"), apk.encode())
                    self.assertEqual(certs.count(f'name="{apk}"'), 1)
                    self.assertIn(f'name="{apk}" certificate="build/make/target/product/security/platform.x509.pem"',
                                  certs)
                    self.assertIn(f"vendor/overlay/{apk} 0 0 644 capabilities=0x0", fs_config)
        self.assertEqual(fs_config.count("vendor/overlay 0 0 755"), 1)

    def test_fr34_settings_home_opens_with_a_large_title_in_a_tall_window_and_folded_below_600_dp(self):
        files = self.every_overlay()["DsaSettingsOverlay.apk"]
        tall = ET.fromstring(files["res/layout-h600dp/settings_homepage_container.xml"])
        short = ET.fromstring(files["res/layout/settings_homepage_container.xml"])
        self.assertEqual(make_image.DESIGN_TALL_WINDOW_DP, 600)

        def app_bar(layout):
            return layout.find("com.google.android.material.appbar.AppBarLayout")

        title = app_bar(tall)[0]
        self.assertEqual(title.tag, "TextView")
        self.assertEqual(title.get(NS + "text"), "@*android:string/global_action_settings")
        self.assertEqual(title.get(NS + "textStyle"), "bold")
        # It scrolls away with the list and leaves the search bar as the toolbar.
        self.assertEqual(title.get(APP_NS + "layout_scrollFlags"), "scroll|snap")
        self.assertGreaterEqual(int(title.get(NS + "layout_height").removesuffix("dp")), 150)
        self.assertEqual(app_bar(tall)[1].get(NS + "id"), "@+id/app_bar_container")
        # Below 600 dp the app bar holds the search bar alone: folded from the start.
        self.assertEqual([child.get(NS + "id") for child in app_bar(short)], ["@+id/app_bar_container"])
        # Every view the home page's code finds keeps Settings' id, in both layouts.
        for layout in (tall, short):
            ids = {element.get(NS + "id") for element in layout.iter()}
            for name in make_image.SETTINGS_HOME_IDS:
                self.assertIn(f"@+id/{name}", ids)
            self.assertEqual(layout.find("androidx.core.widget.NestedScrollView").get(APP_NS + "layout_behavior"),
                             "com.android.settings.widget.HomepageAppBarScrollingViewBehavior")

    def test_fr34_settings_pages_open_with_a_large_title_in_a_tall_window_and_folded_below_600_dp(self):
        files = self.every_overlay()["DsaSettingsOverlay.apk"]

        def theme(folder):
            style = ET.fromstring(files[f"res/{folder}/dsa_title.xml"]).find("style")
            items = {item.get("name"): item.text for item in style.findall("item")}
            return style.get("name"), style.get("parent"), items

        # The app bar's theme says whether it opens expanded: folded below 600 dp, expanded
        # from 600 dp up, over Material's theme as SettingsLib's own style is.
        self.assertEqual(theme("values-v36"),
                         ("DsaAppBarTheme", "@style/Theme.MaterialComponents.DayNight", {"expanded": "false"}))
        self.assertEqual(theme("values-h600dp-v36"),
                         ("DsaAppBarTheme", "@style/Theme.MaterialComponents.DayNight", {"expanded": "true"}))
        # Material's theme is named through a stand-in that never matches (watches only), so
        # the parent resolves to Settings' own.
        stand_in = ET.fromstring(files["res/values-watch/dsa_stand_ins.xml"]).find("style")
        self.assertEqual((stand_in.get("name"), stand_in.get("parent")), ("Theme.MaterialComponents.DayNight", ""))
        mapping = make_image.settings_overlay_map()
        self.assertEqual(mapping["style/SettingsLibTheme.CollapsingToolbar.Expressive"], "style/DsaAppBarTheme")
        self.assertEqual(mapping["style/Theme.MaterialComponents.DayNight"], "style/Theme.MaterialComponents.DayNight")
        self.assertEqual(mapping["attr/expanded"], "attr/expanded")
        # The app bar reads it from the theme, where SettingsLib's layout says false.
        layout = compiled_layout((APP_BAR, [("id", ANDROID_ID, TYPE_REFERENCE, 0x7F0A00CB),
                                            ("expanded", APP_EXPANDED, TYPE_BOOLEAN, 0)], []))
        apk = ListBottomRoomTests.apk({SETTINGS_TITLE_LAYOUT: layout})
        edited = make_image.edit_settings_apk(apk, "Settings.apk")
        with zipfile.ZipFile(io.BytesIO(edited)) as archive:
            found = layout_attributes(archive.read(SETTINGS_TITLE_LAYOUT))
        self.assertEqual(found[0][2], [("id", TYPE_REFERENCE, 0x7F0A00CB), ("expanded", TYPE_ATTRIBUTE, APP_EXPANDED)])
        self.assertEqual(make_image.apk_edits_left(edited, theme_attributes=make_image.SETTINGS_TITLE_EXPANDED), [])
        self.assertNotEqual(make_image.apk_edits_left(apk, theme_attributes=make_image.SETTINGS_TITLE_EXPANDED), [])
        # Both of SettingsLib's toolbar layouts, the one for AppCompat activities too.
        self.assertEqual(set(make_image.SETTINGS_TITLE_EXPANDED), {
            SETTINGS_TITLE_LAYOUT, "res/layout-v36/settingslib_expressive_support_toolbar_layout.xml"})

    def test_fr34_nothing_overrides_the_cards_and_titles_the_patched_source_owns(self):
        # The patched SettingsLib draws the cards, their colour, radius and spacing, and the
        # titles; the Settings overlay and the compiled edits leave all of them alone.
        self.assertEqual(make_image.system_screen_override_problems(), [])
        files = self.every_overlay()["DsaSettingsOverlay.apk"]
        for name in ("settingslib_round_background", "settingslib_round_background_top",
                     "settingslib_round_background_center", "settingslib_round_background_bottom"):
            for folder in ("drawable-v36", "drawable-night-v36"):
                self.assertNotIn(f"res/{folder}/{name}.xml", files)
        self.assertNotIn("res/values-v36/dsa_design.xml", files)
        overlaid = set(make_image.settings_overlay_map())
        for owned in make_image.SOURCE_OWNED_SETTINGSLIB:
            self.assertNotIn(owned, overlaid)
        # What the source does not cover stays: the home page's large title, the back button,
        # the large title's expanded state by window height.
        self.assertIn(f"layout/{make_image.SETTINGS_HOME_LAYOUT}", overlaid)
        self.assertIn(f"style/{make_image.SETTINGS_TITLE_THEME}", overlaid)
        # PermissionController's compiled edits are the list end alone.
        self.assertEqual(make_image.permission_controller_edits(), make_image.PERMISSION_CONTROLLER_LIST_END)

    def test_fr34_the_override_check_names_an_overlay_that_puts_a_card_back(self):
        original = make_image.settings_overlay_map

        def with_card():
            return {**original(), "drawable/settingslib_round_background_top": "drawable/settingslib_round_background_top",
                    "dimen/settingslib_preference_corner_radius": "dimen/settingslib_preference_corner_radius"}

        with patch.object(make_image, "settings_overlay_map", with_card):
            problems = make_image.system_screen_override_problems()
        self.assertTrue(any("drawable/settingslib_round_background_top" in p for p in problems), problems)
        self.assertTrue(any("dimen/settingslib_preference_corner_radius" in p for p in problems), problems)
        edits = {**make_image.PERMISSION_CONTROLLER_LIST_END, "res/drawable-v36/settingslib_round_background.xml": []}
        with patch.object(make_image, "permission_controller_edits", lambda: edits):
            problems = make_image.system_screen_override_problems()
        self.assertTrue(any("settingslib_round_background.xml is edited" in p for p in problems), problems)

    def test_fr34_the_accent_is_blue_in_the_light_and_the_dark_theme(self):
        colors = make_image.DESIGN_COLORS

        def rgb(name):
            value = colors[name].lstrip("#")
            return [int(value[i:i + 2], 16) for i in (0, 2, 4)]

        for theme in ("light", "dark"):
            for role in ("primary", "primary_container", "inverse_primary", "surface_tint"):
                red, green, blue = rgb(f"system_{role}_{theme}")
                self.assertGreater(blue, red, role)
                self.assertGreater(blue, green, role)
            for tone in range(200, 900, 100):
                red, green, blue = rgb(f"system_accent1_{tone}_{theme}")
                self.assertGreater(blue, max(red, green), tone)
        # Every colour role the design sets for one theme it sets for the other.
        for name in colors:
            if name.endswith("_light"):
                self.assertIn(name.removesuffix("_light") + "_dark", colors)
        files = self.every_overlay()["DsaFrameworkOverlay.apk"]
        values = ET.fromstring(files["res/values/dsa_design.xml"])
        self.assertEqual({c.get("name"): c.text for c in values.findall("color")}, colors)

    @staticmethod
    def luminance(color):
        value = color.lstrip("#")
        r, g, b = (make_image._linear(int(value[i:i + 2], 16)) for i in (0, 2, 4))
        return 0.2126 * r + 0.7152 * g + 0.0722 * b

    def contrast(self, one, other):
        light, dark = sorted((self.luminance(one), self.luminance(other)), reverse=True)
        return (light + 0.05) / (dark + 0.05)

    def test_fr34_every_palette_runs_from_white_to_black_in_order(self):
        colors = make_image.DESIGN_COLORS
        for palette in make_image.DESIGN_PALETTES:
            for theme in ("light", "dark"):
                shades = [colors[f"system_{palette}_{shade}_{theme}"] for shade in make_image.DESIGN_SHADE_TONES]
                self.assertEqual((shades[0], shades[-1]), ("#FFFFFF", "#000000"), palette)
                lights = [self.luminance(shade) for shade in shades]
                self.assertEqual(lights, sorted(lights, reverse=True), (palette, theme, shades))
                self.assertEqual(len(set(shades)), len(shades), (palette, theme))

    def test_fr34_text_on_every_colour_role_is_readable(self):
        colors = make_image.DESIGN_COLORS
        pairs = [(role, f"on_{role}") for role in
                 ("primary", "primary_container", "secondary", "secondary_container", "tertiary",
                  "tertiary_container", "surface", "background", "surface_variant")]
        pairs += [(f"surface_container{level}", "on_surface")
                  for level in ("_lowest", "_low", "", "_high", "_highest")]
        pairs += [("surface_bright", "on_surface"), ("surface_dim", "on_surface"),
                  ("surface", "on_surface_variant"), ("inverse_surface", "inverse_on_surface")]
        for theme in ("light", "dark"):
            for back, text in pairs:
                with self.subTest(theme=theme, role=back):
                    self.assertGreaterEqual(
                        self.contrast(colors[f"system_{back}_{theme}"], colors[f"system_{text}_{theme}"]), 4.5)
        for role in ("primary", "secondary", "tertiary"):
            self.assertGreaterEqual(self.contrast(colors[f"system_{role}_fixed"],
                                                  colors[f"system_on_{role}_fixed"]), 4.5, role)

    def test_fr34_every_colour_role_comes_from_the_blue(self):
        colors = make_image.DESIGN_COLORS
        # No role keeps the framework's own grey violet value.
        for theme, roles in make_image.DESIGN_ROLE_TONES.items():
            for role in roles:
                self.assertIn(f"system_{role}_{theme}", colors)
        for role in make_image.DESIGN_FIXED_ROLE_TONES:
            self.assertIn(f"system_{role}", colors)
        _, _, blue = make_image.color_lch(make_image.DESIGN_SEED)

        def turn(color):
            return (make_image.color_lch(color)[2] - blue + 180) % 360 - 180

        # The secondary roles are the blue itself, the tertiary turns towards cyan, not violet.
        for theme in ("light", "dark"):
            for role in ("secondary", "secondary_container", "on_secondary_container"):
                self.assertLess(abs(turn(colors[f"system_{role}_{theme}"])), 8, (role, theme))
            for role in ("tertiary", "tertiary_container"):
                self.assertLess(turn(colors[f"system_{role}_{theme}"]), -30, (role, theme))
        # A tone is the same lightness in every palette, so a role's contrast does not depend
        # on its hue.
        for shade in (100, 500, 900):
            lights = [self.luminance(colors[f"system_{palette}_{shade}_light"])
                      for palette in make_image.DESIGN_PALETTES if palette != "accent1"]
            self.assertLess(max(lights) - min(lights), 0.03, shade)

    def test_fr34_titles_are_bold(self):
        overlays = self.every_overlay()
        framework = ET.fromstring(overlays["DsaFrameworkOverlay.apk"]["res/values/dsa_design.xml"])
        styles = {s.get("name"): s for s in framework.findall("style")}
        self.assertEqual(set(styles), set(make_image.DESIGN_FRAMEWORK_TITLES))
        # Settings' titles are the patched SettingsLib's own, which apps/' tests check; its
        # overlay sets none.
        self.assertNotIn("res/values-v36/dsa_design.xml", overlays["DsaSettingsOverlay.apk"])
        installer = ET.fromstring(overlays["DsaPackageInstallerOverlay.apk"]["res/values/dsa.xml"])
        permission = [ET.fromstring(overlays["DsaPermissionControllerOverlay.apk"][f"res/{folder}/dsa.xml"])
                      for folder in ("values-v36", "values-night-v36")]
        every = [*styles.values(), *installer.findall("style"),
                 *(style for values in permission for style in values.findall("style"))]
        self.assertGreaterEqual(len(every), 7)
        for style in every:
            items = {item.get("name"): item.text for item in style.findall("item")}
            self.assertEqual(items["android:textStyle"], "bold", style.get("name"))
            self.assertEqual(items["android:fontFamily"], "sans-serif", style.get("name"))
        # Each framework title keeps its own parent's other items.
        for name, parent in make_image.DESIGN_FRAMEWORK_TITLES.items():
            self.assertEqual(styles[name].get("parent"), f"@*android:style/{parent}")

    def test_fr34_dialogs_have_rounded_corners_and_their_buttons_side_by_side(self):
        files = self.every_overlay()["DsaFrameworkOverlay.apk"]
        values = ET.fromstring(files["res/values/dsa_design.xml"])
        dimens = {d.get("name"): d.text for d in values.findall("dimen")}
        self.assertEqual(dimens["config_dialogCornerRadius"], "26dp")
        self.assertEqual(dimens["config_bottomDialogCornerRadius"], "26dp")
        panel = ET.fromstring(files["res/layout/alert_dialog_button_bar_material.xml"])
        self.assertEqual(panel.get(NS + "id"), "@*android:id/buttonPanel")
        bar = panel.find("com.android.internal.widget.ButtonBarLayout")
        self.assertEqual(bar.get(NS + "orientation"), "horizontal")
        buttons = bar.findall("Button")
        # The framework's own ids, which AlertController finds the buttons by, each sharing the row.
        self.assertEqual([b.get(NS + "id") for b in buttons],
                         ["@android:id/button3", "@android:id/button2", "@android:id/button1"])
        self.assertTrue(all(b.get(NS + "layout_weight") == "1" for b in buttons))
        self.assertEqual(bar.find("Space").get(NS + "id"), "@*android:id/spacer")
        toast = ET.fromstring(files["res/layout/transient_notification.xml"])
        self.assertEqual(toast.get(NS + "background"), "@*android:drawable/toast_frame")
        frame = ET.fromstring(files["res/drawable/toast_frame.xml"])
        self.assertEqual(frame.find("corners").get(NS + "radius"), "26dp")

    def test_fr34_the_overlays_use_no_samsung_name_or_artwork(self):
        for apk, files in self.every_overlay().items():
            for path, text in files.items():
                for word in ("one ui", "oneui", "samsung", "sec-roboto", "samsungone"):
                    self.assertNotIn(word, text.lower(), f"{apk}:{path}")
        # The font is the image's own sans-serif (Roboto), and the only drawings are DSA's.
        self.assertEqual(make_image.DESIGN_FONT, "sans-serif")


PUBLISHED_KEYCHAIN = "SYSTEM/app/KeyChain/KeyChain.apk"


class PublishedOdexTests(unittest.TestCase):
    """The apps the published build shipped compiled keep a valid odex in the image."""

    def published(self, apk, filter="speed", checksums="i;2/cb8fc4a6:i;2/f8c5165e", art=False, vdex_for=None):
        files = {
            apk: fake_apk(b"dex\n035\0keychain"),
            make_image.FRAMEWORK_ODEX: fake_odex(**{"bootclasspath": BOOTCLASSPATH,
                                                     "bootclasspath-checksums": "i;2/cb8fc4a6:i;2/f8c5165e"}),
        }
        odex, vdex = make_image.oat_files(apk)
        files[odex] = fake_odex(**{"bootclasspath": BOOTCLASSPATH, "bootclasspath-checksums": checksums,
                                    "classpath": "PCL[]", "compiler-filter": filter})
        files[vdex] = fake_vdex(make_image.apk_dex_checksums(vdex_for or files[apk]))
        if art:
            files[odex[:-len(".odex")] + ".art"] = b"art"
        return files

    @staticmethod
    def archive(files):
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w") as z:
            for name, data in files.items():
                z.writestr(name, data)
        return zipfile.ZipFile(io.BytesIO(buffer.getvalue()))

    def test_fr5_the_published_builds_own_odex_files_are_recorded(self):
        files = self.published(PUBLISHED_KEYCHAIN, art=True)
        # What is in the other slot's partition is not kept, nor is a removed app.
        files["SYSTEM_OTHER/system/app/Stk/oat/x86_64/Stk.odex"] = fake_odex(**{"compiler-filter": "verify"})
        files["SYSTEM/app/Stk/Stk.apk"] = fake_apk(b"dex\n035\0stk")
        removed = "VENDOR/priv-app/CuttlefishService/CuttlefishService.apk"
        files[removed] = fake_apk(b"dex\n035\0cf")
        files["VENDOR/priv-app/CuttlefishService/oat/x86_64/CuttlefishService.odex"] = fake_odex(
            **{"compiler-filter": "verify"})
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                # A removed app first, as the published build has them among the rest: the
                # members after it lie elsewhere in the new archive than in the published one,
                # so a member read from the published archive after it is copied is read at
                # its new place, which is no member's start there.
                archive.writestr("SYSTEM/app/Music/Music.apk", b"removed" * 64)
                for name, data in files.items():
                    archive.writestr(name, data)
            make_image.modify(source, root / "modified.zip")
            with zipfile.ZipFile(root / "modified.zip") as archive:
                record = json.loads(archive.read(make_image.PREBUILT_OAT_RECORD))
                self.assertEqual(make_image.prebuilt_oat_problems(archive), [])
        self.assertEqual(record, {PUBLISHED_KEYCHAIN: {
            "files": ["SYSTEM/app/KeyChain/oat/x86_64/KeyChain.odex", "SYSTEM/app/KeyChain/oat/x86_64/KeyChain.vdex",
                      "SYSTEM/app/KeyChain/oat/x86_64/KeyChain.art"],
            "filter": "speed", "classpath": "PCL[]"}})

    def record(self, files, art=False):
        record = make_image.prebuilt_oat(files, lambda n: files[n])
        files[make_image.PREBUILT_OAT_RECORD] = json.dumps(record).encode()
        return files

    def test_fr5_an_app_whose_dex_changed_is_compiled_again_as_the_published_build_compiled_it(self):
        unchanged = self.record(self.published(PUBLISHED_KEYCHAIN))
        self.assertEqual(make_image.compile_jobs(unchanged, lambda n: unchanged[n]), [])
        edited = self.record(self.published(PUBLISHED_KEYCHAIN, art=True))
        edited[PUBLISHED_KEYCHAIN] = fake_apk(b"dex\n035\0edited")
        self.assertEqual(make_image.compile_jobs(edited, lambda n: edited[n]),
                         [(PUBLISHED_KEYCHAIN, "speed", "PCL[]", True)])
        cmd = make_image.dex2oat_command(
            "dex2oatd64", "/o/KeyChain.apk", "/system/app/KeyChain/KeyChain.apk", "/o/KeyChain.odex", Path("/r"),
            BOOTCLASSPATH, ["/system/framework/boot.art"], ("PCL[]", "PCL[]"), "speed", app_image="/o/KeyChain.art")
        self.assertIn("--app-image-file=/o/KeyChain.art", cmd)
        self.assertIn("--compiler-filter=speed", cmd)
        # So is one whose odex names other libraries than Android loads the app with.
        other = self.record(self.published(PUBLISHED_KEYCHAIN))
        other.update(library_files())
        other[PUBLISHED_KEYCHAIN] = fake_apk(b"dex\n035\0keychain", libraries=WINDOW_LIBRARIES)
        self.assertEqual(make_image.compile_jobs(other, other.__getitem__), [
            (PUBLISHED_KEYCHAIN, "speed", f"PCL[]{{{SharedLibraryTests.EXTENSIONS}#{SharedLibraryTests.SIDECAR}}}",
             False)])
        # The apps users open come first, with their own filters.
        settings = {make_image.SETTINGS_APP: fake_apk(b"dex\n035\0settings")}
        self.assertEqual(make_image.compile_jobs(settings, lambda n: settings[n]),
                         [(make_image.SETTINGS_APP, None, make_image.DEFAULT_CLASS_LOADER_CONTEXT, False)])

    def test_nfr4_the_other_slots_partition_stays_empty_and_nothing_asks_for_its_files(self):
        files = self.published(PUBLISHED_KEYCHAIN)
        files["SYSTEM_OTHER/system/app/HTMLViewer/oat/x86_64/HTMLViewer.odex"] = b"odex"
        files["SYSTEM_OTHER/system-other-odex-marker"] = b""
        files["IMAGES/system_other.img"] = b"image"
        files["VENDOR/build.prop"] = b"ro.cp_system_other_odex=1\nro.vendor.kept=1\n"
        self.assertTrue(any("other slot" in p for p in make_image.first_boot_problems(self.archive(files))))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with zipfile.ZipFile(root / "target-files.zip", "w") as archive:
                for name, data in files.items():
                    archive.writestr(name, data)
            make_image.modify(root / "target-files.zip", root / "modified.zip")
            with zipfile.ZipFile(root / "modified.zip") as archive:
                names = archive.namelist()
                props = archive.read("VENDOR/build.prop").decode()
        self.assertEqual([n for n in names if "system_other" in n.lower()], [])
        self.assertIn("ro.vendor.kept=1", props)
        self.assertNotIn("ro.cp_system_other_odex", props)

    def test_nfr4_every_app_without_an_odex_is_verified_when_the_image_is_made(self):
        viewer, provision = "SYSTEM/app/HTMLViewer/HTMLViewer.apk", "SYSTEM_EXT/priv-app/Provision/Provision.apk"
        files = self.record(self.published(PUBLISHED_KEYCHAIN))
        files.update(library_files())
        files[viewer] = fake_apk(b"dex\n035\0viewer")
        files[provision] = fake_apk(b"dex\n035\0provision", libraries=WINDOW_LIBRARIES)
        # An overlay and an APK of resources hold no code.
        files["VENDOR/overlay/An.apk"] = files["PRODUCT/app/Resources/Resources.apk"] = package_apk("an.overlay")
        context = f"PCL[]{{{SharedLibraryTests.EXTENSIONS}#{SharedLibraryTests.SIDECAR}}}"
        self.assertEqual(make_image.compile_jobs(files, files.__getitem__),
                         [(viewer, "verify", "PCL[]", False), (provision, "verify", context, False)])
        problems = make_image.first_boot_problems(self.archive(files))
        self.assertEqual(len(problems), 2, problems)
        self.assertTrue(all("a first boot does not compile it" in p for p in problems), problems)

        for apk, classpath in ((viewer, "PCL[]"), (provision, context.replace(".jar", ".jar*12345"))):
            odex, vdex = make_image.oat_files(apk)
            files[odex] = fake_odex(**{"classpath": classpath, "compiler-filter": "verify"})
            files[vdex] = fake_vdex(make_image.apk_dex_checksums(files[apk]))
        self.assertEqual(make_image.first_boot_problems(self.archive(files)), [])

        # An odex ART would refuse is as good as none.
        odex, vdex = make_image.oat_files(provision)
        wrong = dict(files)
        wrong[odex] = fake_odex(**{"classpath": "PCL[]", "compiler-filter": "verify"})
        self.assertTrue(any("shared libraries" in p for p in make_image.first_boot_problems(self.archive(wrong))))
        wrong = dict(files)
        wrong[vdex] = fake_vdex([1])
        self.assertTrue(any("dex checksums" in p for p in make_image.first_boot_problems(self.archive(wrong))))

    def test_nfr4_the_apps_of_an_apex_are_compiled_where_art_looks_for_them(self):
        location = ("/apex/com.android.tethering/priv-app/TetheringNext@CP2A.260605.016/"
                    "TetheringNext.apk")
        odex, vdex = make_image.apex_app_oat_files(location)
        self.assertEqual(odex, "SYSTEM/framework/oat/x86_64/apex@com.android.tethering@priv-app@TetheringNext@"
                               "CP2A.260605.016@TetheringNext.apk@classes.odex")
        self.assertEqual(vdex, odex[:-len("odex")] + "vdex")
        apk = fake_apk(b"dex\n035\0tethering", libraries=WINDOW_LIBRARIES)
        context = f"PCL[]{{{SharedLibraryTests.EXTENSIONS}#{SharedLibraryTests.SIDECAR}}}"
        files = self.record(self.published(PUBLISHED_KEYCHAIN))
        files.update(library_files())
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for path, data in {location: apk, "/apex/com.android.tethering/app/Resources/Resources.apk":
                               package_apk("no.code")}.items():
                (root / path[1:]).parent.mkdir(parents=True, exist_ok=True)
                (root / path[1:]).write_bytes(data)
            apps = make_image.apex_apps(root, make_image.Device(set(files), files.__getitem__))
        self.assertEqual(apps, {location: {"dex": make_image.apk_dex_checksums(apk), "context": context}})

        # The image says what its APEXes hold, and each app of theirs has an odex Android takes.
        member = "SYSTEM/apex/com.android.tethering.apex"
        files[member] = _apk({"apex_manifest.pb": b"\x0a\x15com.android.tethering"})
        problems = make_image.first_boot_problems(self.archive(files))
        self.assertTrue(any("does not speak of the image's APEXes" in p for p in problems), problems)
        files[make_image.APEX_RECORD] = json.dumps(
            {"modules": {"com.android.tethering": member}, "libraries": {}, "apps": apps}).encode()
        problems = make_image.first_boot_problems(self.archive(files))
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("a first boot does not compile it", problems[0])
        files[vdex] = fake_vdex(apps[location]["dex"])
        files[odex] = fake_odex(**{"classpath": "PCL[]", "compiler-filter": "verify"})
        self.assertTrue(any("shared libraries" in p for p in make_image.first_boot_problems(self.archive(files))))
        files[odex] = fake_odex(**{"classpath": context, "compiler-filter": "verify"})
        self.assertEqual(make_image.first_boot_problems(self.archive(files)), [])

    def test_nfr4_the_apps_of_the_apexes_are_verified_against_the_guests_boot_images(self):
        location = "/apex/com.android.x/app/X/X.apk"
        commands = []

        def fake_run(*command, env=None):
            commands.append([str(part) for part in command])
            odex = Path(next(part for part in commands[-1] if part.startswith("--oat-file="))[len("--oat-file="):])
            odex.write_bytes(fake_odex(**{"bootclasspath-checksums": "i;2/1:i;2/2"}))
            odex.with_suffix(".vdex").write_bytes(b"vdex")

        compiled, sizes, rules = {}, {}, {}
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(make_image, "run", fake_run):
            make_image.compile_apex_apps({location: {"dex": [1], "context": "PCL[]"}}, Path("/r"), Path(tmp), "dex2oat",
                                         [], {}, BOOTCLASSPATH, ["/system/framework/boot.art"], "i;2/1:i;2/2",
                                         compiled, sizes, rules)
        members = make_image.apex_app_oat_files(location)
        self.assertEqual(sorted(compiled), sorted(members))
        self.assertEqual(rules, {"META/filesystem_config.txt": [
            f"system/framework/oat/x86_64/apex@com.android.x@app@X@X.apk@classes.{kind} 0 0 644 capabilities=0x0"
            for kind in ("odex", "vdex")]})
        for part in ("--compiler-filter=verify", f"--dex-location={location}", "--class-loader-context=PCL[]",
                     "--boot-image=/r/system/framework/boot.art",
                     "--oat-location=/system/framework/oat/x86_64/apex@com.android.x@app@X@X.apk@classes.odex"):
            self.assertIn(part, commands[0])

    def test_nfr4_an_app_of_every_partition_has_a_filesystem_configuration_for_its_odex(self):
        for partition in make_image.PARTITION_DIRS:
            config, rules = make_image.oat_filesystem_config(f"{partition}/app/A/A.apk")
            self.assertTrue(config.startswith("META/"), config)
            self.assertIn(f"{make_image.PARTITION_DIRS[partition]}/app/A/oat/x86_64/A.odex 0 0 644 "
                          "capabilities=0x0", rules)

    def test_fr5_the_apps_whose_dex_is_edited_are_compiled_after_the_edits(self):
        # Their published odex was made for the unedited dex; dex2oat verifies the edited
        # methods as it compiles them.
        for apk in make_image.EDITED_APPS:
            self.assertIn(apk, make_image.COMPILED_APPS)
        self.assertIn(make_image.SETTINGS_APP, make_image.EDITED_APPS)
        # Files is still compiled, as an app users open, but its dex is no longer edited.
        self.assertIn("SYSTEM/priv-app/DocumentsUI/DocumentsUI.apk", make_image.COMPILED_APPS)
        self.assertNotIn("SYSTEM/priv-app/DocumentsUI/DocumentsUI.apk", make_image.EDITED_APPS)

    def test_fr5_check_rejects_a_published_odex_that_is_gone_or_no_longer_matches(self):
        good = self.record(self.published(PUBLISHED_KEYCHAIN))
        self.assertEqual(make_image.prebuilt_oat_problems(self.archive(good)), [])
        odex, vdex = make_image.oat_files(PUBLISHED_KEYCHAIN)
        for change, words in [
            (lambda f: f.pop(odex), "lost"),
            (lambda f: f.pop(PUBLISHED_KEYCHAIN), "is gone"),
            (lambda f: f.update({vdex: fake_vdex([1])}), "dex checksums"),
            (lambda f: f.update({odex: fake_odex(**{"compiler-filter": "verify", "bootclasspath-checksums":
                                                    "i;2/cb8fc4a6:i;2/f8c5165e"})}), "published build compiled it"),
            (lambda f: f.update({odex: fake_odex(**{"compiler-filter": "speed", "bootclasspath-checksums":
                                                    "i;2/00000000:i;2/f8c5165e"})}), "boot image"),
            (lambda f: f.pop(make_image.PREBUILT_OAT_RECORD), "is missing"),
        ]:
            files = dict(good)
            change(files)
            problems = make_image.prebuilt_oat_problems(self.archive(files))
            self.assertTrue(any(words in p for p in problems), (words, problems))


def fake_elf(machine):
    """The header of a little-endian 64-bit ELF file for `machine`."""
    return b"\x7fELF" + bytes([2, 1, 1]) + bytes(9) + (3).to_bytes(2, "little") + machine.to_bytes(2, "little") + bytes(44)


class Arm64GuestTests(unittest.TestCase):
    """An arm64 guest image for ARM64 Windows hosts: 64-bit only."""

    def tearDown(self):
        make_image.use_arch(make_image.DEFAULT_ARCH)

    def inputs(self):
        return json.loads((Path(make_image.__file__).parent / "inputs.json").read_text())["images"]

    def test_fr27_inputs_pin_an_arm64_only_build_for_every_android_release(self):
        images = self.inputs()
        majors = {i["android_major"] for i in images}
        for major in majors:
            spec = make_image.image_spec(images, major, "arm64")
            self.assertEqual(spec["arch"], "arm64")
            # 64-bit only: the target carries no 32-bit ARM code.
            self.assertEqual(spec["target"], "aosp_cf_arm64_only_phone-userdebug")
            self.assertTrue(spec["files"]["target_files"]["name"].startswith("aosp_cf_arm64_only_phone-target_files-"))
            for f in spec["files"].values():
                self.assertRegex(f["sha256"], r"^[0-9a-f]{64}$")
                self.assertGreater(f["size"], 0)
            x86 = make_image.image_spec(images, major, "x86_64")
            # The two images are published side by side, so their versions differ.
            self.assertNotEqual(spec["version"], x86["version"])
            self.assertTrue(spec["version"].endswith("-arm64"))

    def test_fr27_every_input_names_its_architecture_once_per_release(self):
        seen = [(i["android_major"], i["arch"]) for i in self.inputs()]
        self.assertEqual(len(seen), len(set(seen)))
        self.assertEqual({a for _, a in seen}, {"x86_64", "arm64"})

    def test_fr27_an_input_without_an_architecture_is_x86_64(self):
        images = [{"android_major": 17, "version": "old"}]
        self.assertEqual(make_image.image_spec(images, 17)["version"], "old")
        with self.assertRaises(ValueError):
            make_image.image_spec(images, 17, "arm64")

    def test_fr27_apps_are_compiled_for_the_arm64_boot_image(self):
        make_image.use_arch("arm64")
        self.assertEqual(make_image.FRAMEWORK_ODEX, "SYSTEM/framework/oat/arm64/services.odex")
        odex, vdex = make_image.oat_files("SYSTEM/priv-app/Settings/Settings.apk")
        self.assertIn("/oat/arm64/", odex)
        self.assertIn("/oat/arm64/", vdex)
        cmd = make_image.dex2oat_command("dex2oat", "a.apk", "/system/app/A/A.apk", "A.odex", "/r",
                                         "/a.jar", ["/b.art"], ("PCL[]", "PCL[]"), "speed")
        self.assertIn("--instruction-set=arm64", cmd)
        self.assertIn("--instruction-set-variant=generic", cmd)
        self.assertNotIn("--instruction-set=x86_64", cmd)

    def test_fr17_an_arm64_image_names_its_device_dsa_arm64(self):
        make_image.use_arch("arm64")
        props = make_image.edit_identity(
            "ro.product.vendor.device=vsoc_arm64_only\n"
            "ro.product.name=aosp_cf_arm64_only_phone\n"
            "ro.build.fingerprint=generic/aosp_cf/vsoc:16/BP4A/15581820:userdebug/test-keys\n")
        self.assertIn("ro.product.vendor.device=dsa_arm64", props)
        self.assertIn("ro.product.name=dsa_arm64", props)
        self.assertIn("ro.build.fingerprint=DSA/dsa_arm64/dsa_arm64:16/BP4A/15581820:user/test-keys", props)
        make_image.use_arch("x86_64")
        self.assertEqual(make_image.IDENTITY["device"], "dsa_x86_64")

    def test_fr27_x86_64_stays_the_default(self):
        self.assertEqual(make_image.DEFAULT_ARCH, "x86_64")
        self.assertEqual(make_image.FRAMEWORK_ODEX, "SYSTEM/framework/oat/x86_64/services.odex")
        with self.assertRaises(ValueError):
            make_image.use_arch("arm")

    def test_fr27_elf_machine_tells_aarch64_from_x86_64(self):
        self.assertEqual(make_image.elf_machine(fake_elf(183)), make_image.ARCHES["arm64"]["elf_machine"])
        self.assertEqual(make_image.elf_machine(fake_elf(62)), make_image.ARCHES["x86_64"]["elf_machine"])
        self.assertIsNone(make_image.elf_machine(b"not an elf file at all"))

    def test_fr27_fetch_takes_the_architecture_and_keeps_each_apart(self):
        fetch = (Path(make_image.__file__).parent / "fetch.sh").read_text()
        self.assertIn('arch="${2:-x86_64}"', fetch)
        self.assertIn("$build-$arch", fetch)
        self.assertIn('(.arch // "x86_64") == $a', fetch)

    def check(self, arch, target, kernel, binaries):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (keys_dir / "test.x509.pem").write_text("-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n")
            files = {}
            if kernel is not None:
                name, data = kernel, b"a kernel"
                (img_dir / name).write_bytes(data)
                files[name] = {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
            manifest = {"arch": arch, "source": {"target": target}, "files": files,
                        "kernel_cmdline": "console=ttyS0 init=/init"}
            (img_dir / "image.json").write_text(json.dumps(manifest))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                archive.writestr("META/apkcerts.txt", "")
                for name, data in binaries.items():
                    archive.writestr(name, data)
            proc = subprocess.run([sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                                  capture_output=True, text=True)
            self.assertNotEqual(proc.returncode, 0)
            return proc.stdout

    def test_fr27_check_image_rejects_x86_64_binaries_in_an_arm64_image(self):
        out = self.check("arm64", "aosp_cf_arm64_only_phone-userdebug", None,
                         {"VENDOR/bin/dsa-channeld": fake_elf(62), "VENDOR/bin/hw/dsa-hwcomposer": fake_elf(183)})
        self.assertIn("VENDOR/bin/dsa-channeld is built for ELF machine 62, not arm64", out)
        self.assertNotIn("dsa-hwcomposer is built for ELF machine", out)
        self.assertNotIn("carries a kernel", out)

    def test_fr2_check_image_rejects_an_image_that_carries_a_kernel(self):
        for arch, target, kernel in [("arm64", "aosp_cf_arm64_only_phone-userdebug", "Image"),
                                     ("x86_64", "aosp_cf_x86_64_only_phone-userdebug", "bzImage")]:
            out = self.check(arch, target, kernel, {})
            self.assertIn(f"the image carries a kernel ({kernel})", out)

    def test_fr27_check_image_rejects_an_arm64_image_with_32_bit_arm(self):
        out = self.check("arm64", "aosp_cf_arm64_phone-userdebug", None, {})
        self.assertIn("not a 64-bit only one", out)

    def test_fr27_check_image_takes_an_image_without_an_architecture_as_x86_64(self):
        out = self.check(None, "aosp_cf_x86_64_only_phone-userdebug", None,
                         {"VENDOR/bin/dsa-channeld": fake_elf(183)})
        self.assertIn("VENDOR/bin/dsa-channeld is built for ELF machine 183, not x86_64", out)

    def test_fr27_every_dsa_guest_binary_builds_for_arm64(self):
        guest = Path(make_image.__file__).resolve().parents[1]
        for script in ["hwcomposer/build.sh", "codec2/build.sh", "power/build.sh"]:
            text = (guest / script).read_text()
            self.assertIn('guest_arch="${DSA_GUEST_ARCH:-x86_64}"', text, script)
            self.assertIn("arm64) android_abi=arm64-v8a", text, script)
            self.assertIn('-DANDROID_ABI="$android_abi"', text, script)
            self.assertNotIn("-DANDROID_ABI=x86_64", text, script)
        channeld = (guest / "channeld/build-android.sh").read_text()
        self.assertIn("arm64) target=aarch64-linux-android; machine='AArch64'", channeld)
        self.assertIn('grep -Fq "$machine"', channeld)
        self.assertNotIn("CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER", channeld)

    def test_fr27_ci_makes_and_checks_arm64_images_beside_x86_64(self):
        workflows = Path(make_image.__file__).resolve().parents[4] / ".github/workflows"
        for name in ["test-image.yml", "release-image.yml"]:
            text = (workflows / name).read_text()
            self.assertIn("arch: [x86_64, arm64]", text, name)
            self.assertIn("DSA_GUEST_ARCH: ${{ matrix.arch }}", text, name)
            self.assertIn("--arch ${{ matrix.arch }}", text, name)
            self.assertIn("fetch.sh ${{ matrix.android }} ${{ matrix.arch }}", text, name)
        release = (workflows / "release-image.yml").read_text()
        self.assertIn("hosted-images-arm64.json", release)
        # The kernel comes with each package: the release builds one for arm64, and one for a Mac,
        # and the installer and the packages for arm64 take that one and carry it.
        jobs = {}
        for line in release[release.index("\njobs:\n"):].splitlines():
            if named := re.fullmatch(r"  ([a-z0-9-]+):", line):
                body = jobs.setdefault(named[1], [])
            elif jobs and not line.lstrip().startswith("#"):
                body.append(line.strip())
        kernels = [line for line in jobs["hosted-kernel"] if line.startswith("- { name:")]
        self.assertTrue(any("{ name: arm64, arch: arm64," in line for line in kernels), kernels)
        self.assertTrue(any("{ name: arm64-macos, arch: arm64, host: macos," in line for line in kernels), kernels)
        self.assertIn("name: hosted-kernel-${{ matrix.name }}", jobs["hosted-kernel"])
        for job, artifact, carried in [
                ("installer-arm64", "hosted-kernel-arm64", "-Kernel $env:KERNEL -GfxstreamBackend $env:GFXSTREAM_LIB_DIR"),
                ("macos-package", "hosted-kernel-arm64-macos", "kernel: .scratch/hosted-kernel/vmlinux"),
                ("linux-packages", "hosted-kernel-${{ matrix.image_arch }}",
                 "hosted-kernel: .scratch/hosted-kernel/vmlinux")]:
            self.assertIn(f"name: {artifact}", jobs[job], job)
            self.assertIn(carried, jobs[job], job)
        self.assertTrue(any('"image_arch":"arm64"' in line for line in jobs["channel"]), "no Linux package for arm64")


class CellularImageTests(unittest.TestCase):
    """Telephony is there in a boot the host gives the computer's SIM, and nothing of it in another."""

    # Where the published Android 16 and 17 builds have the apps: both release branches' Android.bp
    # make TeleService and MmsService privileged apps of the system partition, and the messaging app
    # and its libraries the product partition's.
    @staticmethod
    def build(isa):
        return {
            "SYSTEM/etc/selinux/plat_sepolicy.cil": b"(type init)\n",
            "META/vendor_filesystem_config.txt": b"vendor/bin/sh 0 2000 755 capabilities=0x0\n",
            "META/filesystem_config.txt": b"system/bin/sh 0 2000 755 capabilities=0x0\n",
            "META/apkcerts.txt": "".join(
                f'name="{app}.apk" certificate="c.x509.pem" private_key="c.pk8"\n'
                for app in ["TeleService", "MmsService", "messaging", "Telecom", "ONS"]).encode(),
            "PRODUCT/etc/build.prop": b"ro.product.product.name=dsa\n",
            "SYSTEM/priv-app/TeleService/TeleService.apk": b"phone",
            f"SYSTEM/priv-app/TeleService/oat/{isa}/TeleService.odex": fake_odex(**{"compiler-filter": "speed-profile"}),
            f"SYSTEM/priv-app/TeleService/oat/{isa}/TeleService.vdex": fake_vdex([1]),
            "SYSTEM/priv-app/MmsService/MmsService.apk": b"mms",
            "SYSTEM/priv-app/ONS/ONS.apk": b"ons",
            "SYSTEM/priv-app/Telecom/Telecom.apk": b"telecom",
            "PRODUCT/app/messaging/messaging.apk": b"messages",
            "PRODUCT/lib64/libframesequence.so": b"frames",
            "PRODUCT/lib64/libgiftranscode.so": b"gif",
        }

    def make(self, root, arch=None, isa="x86_64", without=()):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            for name, data in self.build(isa).items():
                if name not in without:
                    archive.writestr(name, data)
        modified = root / "modified.zip"
        with patch.object(make_image, "COMPILED_ISA", isa):
            make_image.modify(source, modified, arch=arch)
        with zipfile.ZipFile(modified) as archive:
            return {name: archive.read(name) for name in archive.namelist()}

    def problems(self, files, isa="x86_64"):
        with patch.object(make_image, "COMPILED_ISA", isa):
            return make_image.cellular_problems(set(files), files.__getitem__)

    def test_fr62_without_a_sim_nothing_of_telephony_is_there(self):
        for arch, isa in [("x86_64", "x86_64"), ("arm64", "arm64")]:
            with self.subTest(arch=arch), tempfile.TemporaryDirectory() as tmp:
                files = self.make(Path(tmp), arch, isa)
                self.assertEqual(self.problems(files, isa), [])
                # No place the package manager looks in has one of them.
                for name in files:
                    self.assertFalse(re.match(r"\w+/(?:priv-)?app/(TeleService|MmsService|messaging)/", name), name)
                folder = "SYSTEM/etc/dsa/cellular"
                self.assertEqual(files[f"{folder}/priv-app/TeleService/TeleService.apk"], b"phone")
                self.assertEqual(files[f"{folder}/priv-app/MmsService/MmsService.apk"], b"mms")
                self.assertEqual(files[f"{folder}/app/messaging/messaging.apk"], b"messages")
                # Its libraries are where the package manager says a system app's are.
                self.assertEqual(files[f"{folder}/app/messaging/lib/{isa}/libframesequence.so"], b"frames")
                self.assertNotIn("PRODUCT/lib64/libframesequence.so", files)
                # Code compiled for another place is left out.
                self.assertFalse([name for name in files if name.startswith(folder) and "/oat/" in name])
                # Each is signed like any other app, and has its file modes.
                certs = files["META/apkcerts.txt"].decode()
                modes = files["META/filesystem_config.txt"].decode()
                for app in ["TeleService", "MmsService", "messaging"]:
                    self.assertIn(f'name="{app}.apk"', certs)
                    self.assertRegex(modes, rf"(?m)^system/etc/dsa/cellular/(priv-)?app/{app} 0 0 755 ")
                    self.assertRegex(modes, rf"(?m)^system/etc/dsa/cellular/(priv-)?app/{app}/{app}\.apk 0 0 644 ")
                self.assertNotIn('name="ONS.apk"', certs)
                self.assertIn("SYSTEM/priv-app/Telecom/Telecom.apk", files)

    def test_fr62_only_the_hosts_word_lays_telephony_over_the_system(self):
        rc = (make_image.HERE / "dsa-cellular.rc").read_text()
        self.assertEqual(make_image.rc_sections(rc), [(
            "on post-fs-data && property:ro.boot.dsa.cellular=on",
            make_image.CELLULAR_MOUNTS + ["enable vendor.dsa-radio"])])
        # Neither where the Google apps of a user are laid nor a partition's root.
        for mount in make_image.CELLULAR_MOUNTS[:2]:
            self.assertRegex(mount, r"^mount overlay overlay /system/(priv-)?app ")
        policy = make_image.CELLULAR_POLICY.read_text()
        self.assertIn("(allow init vendor_configs_file (file (mounton)))", policy)

    # What each release says of the names the radio HAL's files use, read in AOSP at
    # android16-release and android17-release: the vendor policy's radio HAL domain and its label
    # (system/sepolicy/vendor/hal_radio_default.te), and the versions of the radio's interfaces the
    # framework's compatibility matrix takes (hardware/interfaces/compatibility_matrices).
    RADIO_BY_ANDROID = {
        "16": {"domain": "hal_radio_default", "versions": (3, 4)},
        "17": {"domain": "hal_radio_default", "versions": (3, 4)},
    }

    def with_radio_hal(self, root, arch, isa):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            for name, data in self.build(isa).items():
                archive.writestr(name, data)
            archive.writestr("VENDOR/etc/selinux/vendor_file_contexts",
                             "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
        for program in ("dsa-radio", "dsa-channeld"):
            (root / program).write_bytes(b"\x7fELF " + program.encode())
        modified = root / "modified.zip"
        with patch.object(make_image, "COMPILED_ISA", isa):
            make_image.modify(source, modified, arch=arch, channeld=root / "dsa-channeld",
                              radio_hal=root / "dsa-radio")
        with zipfile.ZipFile(modified) as archive:
            return {name: archive.read(name) for name in archive.namelist()}

    def test_fr62_the_radio_hal_runs_in_a_boot_with_a_sim_alone(self):
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(self.RADIO_BY_ANDROID), sorted(str(m) for m in supported["supported_majors"]),
                         "give every supported Android release its case here")
        for arch, isa in [("x86_64", "x86_64"), ("arm64", "arm64")]:
            with self.subTest(arch=arch), tempfile.TemporaryDirectory() as tmp:
                files = self.with_radio_hal(Path(tmp), arch, isa)
                self.assertEqual(make_image.radio_problems(set(files), files.__getitem__), [])
                self.assertEqual(self.problems(files, isa), [])
                self.assertEqual(files["VENDOR/bin/hw/dsa-radio"], b"\x7fELF dsa-radio")
                modes = files["META/vendor_filesystem_config.txt"].decode()
                self.assertIn("vendor/bin/hw/dsa-radio 0 2000 755 capabilities=0x0", modes)
                self.assertIn("vendor/etc/init/dsa-radio.rc 0 0 644 capabilities=0x0", modes)
                self.assertIn("vendor/etc/vintf/manifest/dsa-radio.xml 0 0 644 capabilities=0x0", modes)
                contexts = files["VENDOR/etc/selinux/vendor_file_contexts"].decode()
                for case in self.RADIO_BY_ANDROID.values():
                    self.assertIn(f"/vendor/bin/hw/dsa-radio u:object_r:{case['domain']}_exec:s0", contexts)
                self.assertIn("(allow hal_telephony_server dsa_channeld (binder (call transfer)))",
                              files["SYSTEM/etc/selinux/plat_sepolicy.cil"].decode())
                # Started with the other HALs by every boot, it would hold memory with no SIM.
                always = {**files, "VENDOR/etc/init/dsa-radio.rc":
                          files["VENDOR/etc/init/dsa-radio.rc"].replace(b"    disabled\n", b"")}
                self.assertTrue(any("without a SIM" in p
                                    for p in make_image.radio_problems(set(always), always.__getitem__)))

    def test_fr62_the_radio_hal_declares_what_it_serves(self):
        folder = make_image.RADIO_DIR
        manifest = (folder / "dsa-radio.xml").read_text()
        self.assertEqual(sorted(make_image.vintf_instances(manifest.encode())), sorted(make_image.RADIO_INSTANCES))
        build = (folder / "build.sh").read_text()
        versions = {int(v) for v in re.findall(r"<version>([0-9]+)</version>", manifest)}
        built = {int(v) for v in re.findall(r"android\.hardware\.\$package/([0-9]+)", build)}
        self.assertEqual(versions, built)
        for android, case in self.RADIO_BY_ANDROID.items():
            for version in versions:
                self.assertIn(version, case["versions"], f"Android {android} takes no version {version}")
        packages = re.search(r"packages=\(([^)]*)\)", build).group(1).split()
        served = (folder / "src/main.cpp").read_text()
        for _, package, interface, instance in make_image.RADIO_INSTANCES:
            self.assertIn(package.removeprefix("android.hardware."), packages)
            part = package.removeprefix("android.hardware.radio.")
            self.assertIn(f'"{part}.{interface}/{instance}"', served)

    def test_fr62_the_radio_hal_needs_the_channel_daemon(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            with self.assertRaises(ValueError):
                make_image.modify(source, Path(tmp) / "modified.zip", radio_hal=Path(tmp) / "dsa-radio")

    def test_fr62_a_boot_with_a_sim_has_messages_and_neither_calls_nor_data(self):
        for bluetooth in (False, True):
            text = make_image.cellular_features(bluetooth).decode()
            declared = {f.get("name") for f in ET.fromstring(text).iter("feature")}
            withdrawn = {f.get("name") for f in ET.fromstring(text).iter("unavailable-feature")}
            self.assertEqual(declared, {
                "android.hardware.telephony", "android.hardware.telephony.radio.access",
                "android.hardware.telephony.subscription", "android.hardware.telephony.gsm",
                "android.hardware.telephony.messaging"})
            self.assertLessEqual({f"android.hardware.telephony.{part}" for part in
                                  ("calling", "data", "ims", "euicc", "cdma")}, withdrawn)
            # Everything else is withdrawn as in any other boot.
            usual = ET.fromstring(make_image.unavailable_features(bluetooth).decode())
            self.assertEqual({f.get("name") for f in usual.iter("unavailable-feature")}, withdrawn | declared)
        overlay = make_image.system_overlay(make_image.CELLULAR_FRAMEWORK_OVERLAY_APK)
        self.assertEqual(overlay["required_property"], ("ro.boot.dsa.cellular", "on"))
        with tempfile.TemporaryDirectory() as tmp:
            make_image.design_overlay_sources(Path(tmp) / "src", make_image.CELLULAR_FRAMEWORK_OVERLAY_APK)
            values = (Path(tmp) / "src/res/values/dsa.xml").read_text()
        self.assertIn('<bool name="config_voice_capable">false</bool>', values)
        self.assertIn('<bool name="config_mobile_data_capable">false</bool>', values)

    def test_fr62_a_change_of_the_sim_or_of_the_google_apps_is_an_upgrade(self):
        gapps = [line for line in (make_image.HERE / "gapps-on.prop").read_text().splitlines()
                 if line.startswith("ro.oem.build.fingerprint=")]
        said = {}
        for name, text in make_image.cellular_prop_files().items():
            said[name.rsplit("/", 1)[1]] = [line for line in text.decode().splitlines() if not line.startswith("#")]
        self.assertEqual(said["cellular-off-gapps-off.prop"], [])
        self.assertEqual(said["cellular-off-gapps-on.prop"], [])
        self.assertEqual(said["cellular-off-gapps-microg.prop"], [])
        prints = [(), tuple(gapps), *(tuple(said[f"cellular-on-gapps-{kind}.prop"]) for kind in ("off", "on", "microg"))]
        self.assertEqual(len(set(prints)), 5, prints)
        with tempfile.TemporaryDirectory() as tmp:
            lines = self.make(Path(tmp))["PRODUCT/etc/build.prop"].decode().splitlines()
        # After the Google apps', whose fingerprint it replaces, and before ARM translation's.
        self.assertEqual(lines[-3:], [make_image.GAPPS_IMPORT, make_image.CELLULAR_IMPORT,
                                      make_image.ARM_TRANSLATION_IMPORT])

    def test_fr62_an_image_that_shows_telephony_without_a_sim_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            files = self.make(Path(tmp))
        with_phone = {**files, "SYSTEM/priv-app/TeleService/TeleService.apk": b"phone"}
        self.assertTrue(any("there without a SIM too" in p for p in self.problems(with_phone)))
        always = {**files, make_image.CELLULAR_RC: files[make_image.CELLULAR_RC].replace(
            b" && property:ro.boot.dsa.cellular=on", b"")}
        self.assertTrue(any("in a boot without a SIM" in p for p in self.problems(always)))
        declared = {**files, make_image.UNAVAILABLE_FEATURES: files[make_image.CELLULAR_FEATURES_FILE]}
        self.assertTrue(any(make_image.UNAVAILABLE_FEATURES in p for p in self.problems(declared)))
        with tempfile.TemporaryDirectory() as tmp:
            lacking = self.make(Path(tmp), without=["SYSTEM/priv-app/MmsService/MmsService.apk"])
        self.assertTrue(any("has no MmsService" in p for p in self.problems(lacking)))


class ArmTranslationImageTests(unittest.TestCase):
    """The image's half of ARM app translation: nothing is on unless the host says a package is."""

    def _modify(self, root, arm_translation=None):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
            archive.writestr("META/filesystem_config.txt", "system/bin/sh 0 2000 755 capabilities=0x0\n")
            archive.writestr("PRODUCT/etc/build.prop", "ro.product.product.name=dsa\nro.dalvik.vm.native.bridge=0\n")
            archive.writestr(make_image.INIT_RC, self.ANDROID_17_INIT_RC)
        modified = root / "modified.zip"
        make_image.modify(source, modified, arm_translation=arm_translation)
        return zipfile.ZipFile(modified)

    @staticmethod
    def _sections(rc):
        """Each action of an init script: its trigger line and its command lines."""
        sections = []
        for line in rc.splitlines():
            if line.startswith("on "):
                sections.append((line, []))
            elif line.strip() and not line.lstrip().startswith("#") and sections:
                sections[-1][1].append(line.strip())
        return sections

    @staticmethod
    def _allowed(policy):
        """The (source, target, class, permission) quadruples the policy's allow rules grant."""
        granted = set()
        for source, target, kind, perms in re.findall(
                r"\(allow\s+(\S+)\s+(\S+)\s+\((\S+)\s+\(([^()]*)\)\)\)", policy):
            granted.update((source, target, kind, perm) for perm in perms.split())
        return granted

    @staticmethod
    def _attributes(policy):
        """The types each typeattributeset of the policy puts in an attribute."""
        members = {}
        for attribute, types in re.findall(r"\(typeattributeset\s+(\S+)\s+\(([^()]*)\)\)", policy):
            members.setdefault(attribute, set()).update(types.split())
        return members

    @staticmethod
    def _erofs_mounts(rc):
        """Each erofs mount of an init script: its mount point, the type its fscontext= gives the
        superblock (None without one), and the type its context= gives the files."""
        mounts = []
        for line in rc.splitlines():
            line = line.strip()
            if not line.startswith("mount erofs "):
                continue
            point = line.split()[3]
            fs = re.search(r"\bfscontext=u:object_r:([a-z0-9_]+):s0", line)
            files = re.search(r"(?<![a-z])context=u:object_r:([a-z0-9_]+):s0", line)
            mounts.append((point, fs.group(1) if fs else None, files.group(1) if files else None))
        return mounts

    # The two files of 0.1.9 and PR #487 (context= alone, so the superblock carried the files'
    # type), which mounted the translator on develop d69b9ff2 and then rebooted Android at
    # 6.4 s: "avc: denied { getattr } for comm="netbpfload" name="/" dev="loop76"
    # scontext=u:r:bpfloader:s0 tcontext=u:object_r:system_lib_file:s0 tclass=filesystem".
    OLD_TRANSLATION_RC = ("on post-fs-data && property:ro.boot.dsa.arm_translation=default\n"
                          "    mount erofs loop@/system/etc/dsa/arm-translation/default.img /mnt/dsa-arm-translation "
                          "ro nodev nosuid context=u:object_r:system_lib_file:s0\n")
    OLD_TRANSLATION_POLICY = ("(allow init labeledfs (filesystem (relabelfrom)))\n"
                              "(allow init system_lib_file (filesystem (mount relabelfrom relabelto)))\n"
                              "(allow system_lib_file system_lib_file (filesystem (associate)))\n"
                              "(allow init system_lib_file (filesystem (getattr)))\n")

    def _context_mount_problems(self, rc_name, policy, rc=None):
        """What stops each erofs mount of the init script `rc_name` from mounting, or the
        overlays laid over it from being read. The mount gives the superblock a filesystem type
        of its own (fscontext=) and the files a file type (context=), and the kernel checks: for
        the superblock, relabelfrom erofs's own type (labeledfs) and relabelto the new one; for
        the files, the root first, relabelfrom the superblock's type and the files' type's
        associate on it; then the mount itself against the superblock's type. A rule missing
        from that chain fails the mount with "Permission denied" at boot. And statfs on an
        overlay is checked against the superblock of its top lower layer, so the superblock's
        type must be an fs_type, which every domain may getattr, and a contextmount_type, the
        only fs_types the platform lets anything relabel to."""
        if rc is None:
            rc = (Path(make_image.__file__).with_name(rc_name)).read_text()
        mounts = self._erofs_mounts(rc)
        self.assertTrue(mounts, rc_name)
        granted = self._allowed(policy)
        attributes = self._attributes(policy)
        problems = []
        for point, fs, files in mounts:
            if files is None:
                problems.append(f"{point}: no context=, so the files keep no system type")
                continue
            if fs is None:
                problems.append(f"{point}: no fscontext=, so the superblock carries {files}, a file type, and "
                                "every domain but init is refused statfs through the overlays")
                continue
            for attribute in ("fs_type", "contextmount_type"):
                if fs not in attributes.get(attribute, set()):
                    problems.append(f"{point}: {fs} is not a {attribute}")
            for rule in [("init", "labeledfs", "filesystem", "relabelfrom"),
                         ("init", fs, "filesystem", "relabelto"),
                         ("init", fs, "filesystem", "relabelfrom"),
                         (files, fs, "filesystem", "associate"),
                         ("init", fs, "filesystem", "mount")]:
                if rule not in granted:
                    problems.append(f"{point}: no (allow {rule[0]} {rule[1]} ({rule[2]} ({rule[3]})))")
        return problems

    def test_fr25_init_may_mount_the_translation_images_labelled_as_system_libraries(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
        self.assertEqual(self._context_mount_problems("dsa-arm-translation.rc", policy), [])
        for point, fs, files in self._erofs_mounts(
                (Path(make_image.__file__).with_name("dsa-arm-translation.rc")).read_text()):
            self.assertEqual((fs, files), ("dsa_arm_translation_fs", "system_lib_file"), point)
        # What 0.1.9 had, which the kernel refused at every boot ("avc: denied { relabelfrom }
        # ... tcontext=u:object_r:system_lib_file:s0 tclass=filesystem").
        old = ("(allow init labeledfs (filesystem (mount relabelfrom)))\n"
               "(allow init system_lib_file (filesystem (relabelto associate)))\n"
               "(allow system_lib_file labeledfs (filesystem (associate)))\n")
        self.assertNotEqual(self._context_mount_problems("dsa-arm-translation.rc", old), [])

    def test_fr25_the_translation_image_does_not_reboot_android_once_laid_over(self):
        # develop d69b9ff2 mounted the image and laid it over, and every domain that statfs'd
        # /system/bin was then refused (bpfloader first, whose failure reboots Android).
        problems = self._context_mount_problems("dsa-arm-translation.rc", self.OLD_TRANSLATION_POLICY,
                                                rc=self.OLD_TRANSLATION_RC)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("no fscontext=", problems[0])

    def test_fr32_init_may_mount_the_google_apps_image_labelled_as_system_files(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
        self.assertEqual(self._context_mount_problems("dsa-gapps.rc", policy), [])
        for point, fs, files in self._erofs_mounts((Path(make_image.__file__).with_name("dsa-gapps.rc")).read_text()):
            self.assertEqual((fs, files), ("dsa_gapps_fs", "system_file"), point)
        old = ("(allow init labeledfs (filesystem (mount relabelfrom)))\n"
               "(allow init system_file (filesystem (relabelto associate)))\n"
               "(allow system_file labeledfs (filesystem (associate)))\n")
        self.assertNotEqual(self._context_mount_problems("dsa-gapps.rc", old), [])

    # The flags init's mount command knows (system/core/init/builtins.cpp, mount_flags[], and
    # "wait"). Init passes the kernel only the last argument that is none of these, as the
    # mount's data, and drops every other one without a word.
    INIT_MOUNT_FLAGS = {"noatime", "noexec", "nosuid", "nodev", "nodiratime", "ro", "rw", "remount",
                        "bind", "rec", "unbindable", "private", "slave", "shared", "nosymfollow",
                        "defaults", "wait"}

    @classmethod
    def _dropped_mount_options(cls, rc):
        """The options of each mount command in an init script that init drops: every argument
        after the mount point that is not a flag init knows, except the last one."""
        dropped = []
        for line in rc.splitlines():
            words = line.split()
            if not words or words[0] != "mount":
                continue
            options = [word for word in words[4:-1] if word not in cls.INIT_MOUNT_FLAGS]
            if options:
                dropped.append((words[3], options))
        return dropped

    def test_fr25_fr32_init_hands_every_mount_option_to_the_kernel(self):
        for name in ["dsa-arm-translation.rc", "dsa-gapps.rc", "dsa-addons.rc", "dsa-widevine-early.rc"]:
            rc = (Path(make_image.__file__).with_name(name)).read_text()
            self.assertEqual(self._dropped_mount_options(rc), [], name)
        # develop 406c30d7 named fscontext= and context= as two arguments. Init dropped
        # fscontext=, so the kernel relabelled the superblock to the files' type and refused it
        # at every boot: "avc: denied { relabelto } for comm="init" scontext=u:r:init:s0
        # tcontext=u:object_r:system_lib_file:s0 tclass=filesystem", then "mount() failed:
        # Permission denied".
        old = ("    mount erofs loop@/system/etc/dsa/arm-translation/default.img /mnt/dsa-arm-translation "
               "ro nodev nosuid fscontext=u:object_r:dsa_arm_translation_fs:s0 "
               "context=u:object_r:system_lib_file:s0\n")
        self.assertEqual(self._dropped_mount_options(old),
                         [("/mnt/dsa-arm-translation", ["fscontext=u:object_r:dsa_arm_translation_fs:s0"])])

    def test_fr25_fr32_the_mount_rules_stay_clear_of_the_platforms_neverallows(self):
        # The platform's policy (Android 16 and 17) forbids relabelto on any fs_type that is not
        # a contextmount_type, filesystem associate from an fs_type to a file type, associate
        # with proc, and any domain creating, writing or relabelling a file or folder of a
        # contextmount_type. A rule that broke one would stop the policy compiling at boot.
        fs_types = {"labeledfs", "tmpfs", "rootfs", "proc", "binfmt_miscfs"}
        for name in ("arm-translation.cil", "gapps.cil", "addons.cil", "widevine.cil"):
            text = (Path(make_image.__file__).parent / "sepolicy" / name).read_text()
            attributes = self._attributes(text)
            declared = attributes.get("fs_type", set())
            contextmount = attributes.get("contextmount_type", set())
            for source, target, kind, perm in self._allowed(text):
                if kind != "filesystem":
                    self.assertNotIn(target, contextmount, f"{name}: {source} {perm} {kind} on {target}")
                    continue
                if perm == "relabelto" and target in fs_types | declared:
                    self.assertIn(target, contextmount, f"{name}: relabelto {target}")
                if perm == "associate":
                    self.assertNotIn(source, fs_types | declared, f"{name}: {source} associate {target}")
                    self.assertNotEqual(target, "proc", name)

    def test_fr25_fr32_every_domain_may_statfs_the_folders_the_images_are_laid_over(self):
        # statfs on an overlay is checked against the superblock of its top lower layer, so
        # every domain that statfs's /system/bin, /product or /system_ext needs filesystem
        # getattr on the image's superblock type. The platform gives every domain that on
        # every fs_type ("allow domain fs_type:filesystem getattr" in Android 16 and 17), so
        # the type is an fs_type and no rule here grants filesystem getattr on a file type,
        # which every such domain would otherwise need.
        for name, rc_name in (("arm-translation.cil", "dsa-arm-translation.rc"), ("gapps.cil", "dsa-gapps.rc")):
            text = (Path(make_image.__file__).parent / "sepolicy" / name).read_text()
            declared = self._attributes(text).get("fs_type", set())
            for point, fs, files in self._erofs_mounts((Path(make_image.__file__).with_name(rc_name)).read_text()):
                self.assertIn(fs, declared, f"{rc_name}: {point}")
            for source, target, kind, perm in self._allowed(text):
                if kind == "filesystem" and perm == "getattr":
                    self.assertIn(target, declared | {"labeledfs"}, f"{name}: {source} getattr {target}")

    def test_fr25_fr32_the_overlays_let_init_start_services_from_the_folders_they_cover(self):
        # On a nosuid mount the kernel refuses a domain change on exec (develop d69b9ff2:
        # "avc: denied { nosuid_transition } for comm="init" ... tcontext=u:r:vdc:s0", and vold
        # failed). /product and /system_ext are not nosuid, so neither are the overlays laid
        # over their folders. The translation script lays no overlay at all.
        rc = (Path(make_image.__file__).with_name("dsa-gapps.rc")).read_text()
        overlays = [line.strip() for line in rc.splitlines() if line.strip().startswith("mount overlay ")]
        self.assertTrue(overlays)
        for line in overlays:
            self.assertNotIn("nosuid", line.split(), line)
        rc = (Path(make_image.__file__).with_name("dsa-arm-translation.rc")).read_text()
        self.assertEqual([line for line in rc.splitlines() if line.strip().startswith("mount overlay ")], [])

    # What develop 3b9b304c laid over, which rebooted Android 5.6 s into the boot: an overlay
    # over /system/bin runs bpfloader through overlayfs, which looks it up with init's
    # credentials ("avc: denied { getattr } for comm="uprobestatsbpfl" name="bpfloader"
    # scontext=u:r:init:s0 tcontext=u:object_r:bpfloader_platform_exec:s0", "overlayfs: failed
    # to get metacopy (-13)", "execve('/system/bin/bpfloader'): 13[Permission denied]").
    OLD_LAID_OVER_RC = (
        "on post-fs-data && property:ro.boot.dsa.arm_translation=default\n"
        "    mount overlay overlay /system/lib64 ro nodev lowerdir=/mnt/dsa-arm-translation/system/lib64:/system/lib64\n"
        "    mount overlay overlay /system/bin ro nodev lowerdir=/mnt/dsa-arm-translation/system/bin:/system/bin\n"
        "    mount overlay overlay /system/etc ro nodev lowerdir=/mnt/dsa-arm-translation/system/etc:/system/etc\n")
    OLD_GAPPS_RC = (
        "on post-fs-data && property:ro.boot.dsa.gapps=on\n"
        "    mount overlay overlay /product ro nodev lowerdir=/mnt/dsa-gapps/product:/product\n"
        "    mount overlay overlay /system_ext ro nodev lowerdir=/mnt/dsa-gapps/system_ext:/system_ext\n")

    def test_fr25_fr32_nothing_is_laid_over_the_folders_of_the_systems_programs(self):
        for rc_name in ("dsa-arm-translation.rc", "dsa-gapps.rc"):
            rc = (Path(make_image.__file__).with_name(rc_name)).read_text()
            self.assertEqual(make_image.program_folder_problems(rc_name, rc), [], rc_name)
            for kind, point in make_image.mounts_onto(rc):
                self.assertNotIn(point, make_image.PROGRAM_FOLDERS, f"{rc_name}: {kind} onto {point}")
        old = make_image.program_folder_problems("dsa-arm-translation.rc", self.OLD_LAID_OVER_RC)
        self.assertEqual(len(old), 3, old)
        self.assertTrue(any("/system/bin" in problem for problem in old))
        old = make_image.program_folder_problems("dsa-gapps.rc", self.OLD_GAPPS_RC)
        self.assertEqual(len(old), 2, old)
        # An overlay of the translator over a folder of its own is still not how it is reached.
        sideways = "    mount overlay overlay /system/lib64/arm64 ro lowerdir=/a:/system/lib64/arm64\n"
        self.assertEqual(len(make_image.program_folder_problems("dsa-arm-translation.rc", sideways)), 1)

    def _modify_for(self, root, arch, extra=()):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            archive.writestr("META/filesystem_config.txt", "system/bin/sh 0 2000 755 capabilities=0x0\n")
            archive.writestr("META/system_ext_filesystem_config.txt", "system_ext 0 0 755 capabilities=0x0\n")
            archive.writestr("META/product_filesystem_config.txt", "product 0 0 755 capabilities=0x0\n")
            archive.writestr("PRODUCT/etc/build.prop", "ro.product.product.name=dsa\n")
            archive.writestr("PRODUCT/app/Camera/Camera.apk", "apk")
            archive.writestr("SYSTEM_EXT/priv-app/", "")
            for name in extra:
                archive.writestr(name, "x")
        modified = root / f"modified-{arch}.zip"
        make_image.modify(source, modified, arch=arch)
        return zipfile.ZipFile(modified)

    def test_fr25_an_x86_64_image_carries_empty_places_for_the_package_and_an_arm64_image_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self._modify_for(root, "x86_64") as archive:
                names = archive.namelist()
                for folder in make_image.ARM_TRANSLATION_FOLDERS:
                    info = archive.getinfo(folder + "/")
                    self.assertTrue(stat.S_ISDIR(info.external_attr >> 16), folder)
                    self.assertFalse([n for n in names if n.startswith(folder + "/") and n != folder + "/"],
                                     f"{folder} stays empty, so the package hides nothing")
                self.assertEqual(archive.read("SYSTEM/etc/ld.config.arm64.txt"), b"")
                self.assertEqual(archive.read("SYSTEM/lib64/libberberis_exec_region.so"), b"")
                for name, target in make_image.ARM_TRANSLATION_LINKS.items():
                    self.assertTrue(stat.S_ISLNK(archive.getinfo(name).external_attr >> 16), name)
                    self.assertEqual(archive.read(name).decode(), target)
                    if name.startswith("SYSTEM/etc/"):
                        self.assertTrue(target.startswith("/mnt/dsa-arm-translation/system/etc/"), target)
                    else:
                        # An older package's rule names /system/bin/<runner>; the link leads
                        # there from beside it, to where the package's system/bin is bound.
                        self.assertEqual(target, "dsa-arm-translation/" + name.rsplit("/", 1)[1])
                system = archive.read("META/filesystem_config.txt").decode()
                system_ext = archive.read("META/system_ext_filesystem_config.txt").decode()
                for rule in make_image.ARM_TRANSLATION_REACH_FS_CONFIG["META/filesystem_config.txt"]:
                    self.assertIn(rule, system)
                self.assertIn("system_ext/lib64 0 0 755 capabilities=0x0", system_ext)
                manifest = {"arch": "x86_64"}
                self.assertEqual(make_image.check_arm_translation_reach(
                    manifest, names, archive.read, archive.getinfo), [])
                # An arm64 image with these would have its own linker read the empty file.
                self.assertTrue(make_image.check_arm_translation_reach(
                    {"arch": "arm64"}, names, archive.read, archive.getinfo))
            with self._modify_for(root, "arm64") as archive:
                names = archive.namelist()
                for name in make_image.arm_translation_reach_names():
                    self.assertNotIn(name, names)
                self.assertNotIn("system/lib64/arm64 ", archive.read("META/filesystem_config.txt").decode())
                self.assertEqual(make_image.check_arm_translation_reach(
                    {"arch": "arm64"}, names, archive.read, archive.getinfo), [])
                problems = make_image.check_arm_translation_reach(
                    {"arch": "x86_64"}, names, archive.read, archive.getinfo)
                self.assertEqual(len(problems), len(make_image.arm_translation_reach_names()), problems)

    def test_fr25_a_build_with_files_where_the_package_goes_is_refused(self):
        for name in ["SYSTEM_EXT/lib64/libfoo.so", "SYSTEM/lib64/arm64/libc.so", "SYSTEM/bin/arm64/linker64",
                     "SYSTEM/etc/ld.config.arm64.txt", "SYSTEM/etc/berberis/cpuinfo.arm64.txt",
                     "SYSTEM/lib64/libberberis_exec_region.so"]:
            with tempfile.TemporaryDirectory() as tmp, self.assertRaises(ValueError, msg=name) as caught:
                self._modify_for(Path(tmp), "x86_64", extra=[name]).close()
            self.assertIn(name.split("/")[0], str(caught.exception))
        # An arm64 build is not bound into, so its own files there stay.
        with tempfile.TemporaryDirectory() as tmp:
            self._modify_for(Path(tmp), "arm64", extra=["SYSTEM/lib64/arm64/libc.so"]).close()

    def test_fr25_the_exec_region_library_is_bound_where_berberis_opens_it(self):
        # Berberis opens its exec region library by this absolute path (runtime_primitives/
        # exec_region_elf_backed.cc, kExecRegionLibraryPath), not by name. While the package's
        # system/lib64 was bound onto /system_ext/lib64 alone, the path held nothing and every
        # ARM app aborted as it started: "exec_region_elf_backed.cc:48: CHECK failed: 0 != 0".
        opened = "/system/lib64/libberberis_exec_region.so"
        self.assertEqual("/" + make_image.ARM_TRANSLATION_EXEC_REGION.lower(), opened)
        self.assertIn(make_image.ARM_TRANSLATION_EXEC_REGION, make_image.ARM_TRANSLATION_BOUND_FILES)
        self.assertIn(make_image.ARM_TRANSLATION_EXEC_REGION, make_image.arm_translation_reach_names())
        rc = (Path(make_image.__file__).with_name("dsa-arm-translation.rc")).read_text()
        sections = dict(self._sections(rc))
        bind = f"mount none /mnt/dsa-arm-translation{opened} {opened} bind"
        for value in ["on", "default"]:
            section = sections[f"on post-fs-data && property:ro.boot.dsa.arm_translation={value}"]
            self.assertIn(bind, section, value)
            # Bound before the binfmt_misc rules let any ARM64 program start.
            self.assertLess(section.index(bind), section.index(
                "mount binfmt_misc binfmt_misc /proc/sys/fs/binfmt_misc nodev noexec nosuid"), value)
        # A bind, not a link: the linker checks the path it really opened against the system
        # namespace, and a link's would be under /mnt.
        self.assertNotIn(make_image.ARM_TRANSLATION_EXEC_REGION, make_image.ARM_TRANSLATION_LINKS)
        with tempfile.TemporaryDirectory() as tmp, self._modify_for(Path(tmp), "x86_64") as archive:
            info = archive.getinfo(make_image.ARM_TRANSLATION_EXEC_REGION)
            self.assertFalse(stat.S_ISLNK(info.external_attr >> 16))
            self.assertEqual(archive.read(make_image.ARM_TRANSLATION_EXEC_REGION), b"")
            self.assertIn("system/lib64/libberberis_exec_region.so 0 0 644 capabilities=0x0",
                          archive.read("META/filesystem_config.txt").decode())
            files = {name: archive.read(name) for name in archive.namelist()}
            infos = {name: archive.getinfo(name) for name in archive.namelist()}

        def check(files):
            return make_image.check_arm_translation_reach({"arch": "x86_64"}, list(files), files.__getitem__,
                                                         infos.get)

        self.assertEqual(check(files), [])
        gone = {n: d for n, d in files.items() if n != make_image.ARM_TRANSLATION_EXEC_REGION}
        self.assertTrue(any("every ARM app aborts" in problem for problem in check(gone)), check(gone))
        filled = dict(files, **{make_image.ARM_TRANSLATION_EXEC_REGION: b"\x7fELF"})
        self.assertTrue(any("not empty" in problem for problem in check(filled)), check(filled))

    def test_fr25_check_image_finds_a_place_of_the_package_missing_or_filled(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify_for(Path(tmp), "x86_64") as archive:
            files = {name: archive.read(name) for name in archive.namelist()}
            infos = {name: archive.getinfo(name) for name in archive.namelist()}

        def check(files):
            return make_image.check_arm_translation_reach({"arch": "x86_64"}, list(files), files.__getitem__,
                                                         infos.get)

        self.assertEqual(check(files), [])
        for name in make_image.arm_translation_reach_names():
            gone = {n: d for n, d in files.items() if n != name}
            self.assertTrue(check(gone), name)
        filled = dict(files, **{"SYSTEM_EXT/lib64/libfoo.so": b"x"})
        self.assertTrue(any("hides" in problem for problem in check(filled)))
        config = dict(files, **{"SYSTEM/etc/ld.config.arm64.txt": b"[system]\n"})
        self.assertTrue(any("not empty" in problem for problem in check(config)))
        elsewhere = dict(files, **{"SYSTEM/etc/berberis": b"/system/etc/other"})
        self.assertTrue(any("does not lead" in problem for problem in check(elsewhere)))

    def test_fr32_the_folders_the_google_apps_are_laid_over_are_in_every_image(self):
        rc = (Path(make_image.__file__).with_name("dsa-gapps.rc")).read_text()
        overlaid = [point for kind, point in make_image.mounts_onto(rc) if kind == "overlay"]
        self.assertEqual(sorted(overlaid), sorted("/" + folder.lower() for folder in make_image.gapps_folders()))
        with tempfile.TemporaryDirectory() as tmp:
            for arch in ("x86_64", "arm64"):
                with self._modify_for(Path(tmp), arch) as archive:
                    names = archive.namelist()
                    self.assertEqual(make_image.gapps_folder_problems(names), [], arch)
                    # The build's own folders keep their entries; only the missing ones are added.
                    self.assertNotIn("PRODUCT/app/", names)
                    self.assertEqual(names.count("SYSTEM_EXT/priv-app/"), 1)
                    self.assertTrue(stat.S_ISDIR(archive.getinfo("PRODUCT/framework/").external_attr >> 16))
                    product = archive.read("META/product_filesystem_config.txt").decode()
                    self.assertIn("product/etc/default-permissions 0 0 755 capabilities=0x0", product)
                    self.assertNotIn("product/app ", product)
                    system_ext = archive.read("META/system_ext_filesystem_config.txt").decode()
                    self.assertIn("system_ext/etc/preferred-apps 0 0 755 capabilities=0x0", system_ext)
        self.assertEqual(len(make_image.gapps_folder_problems([])), len(make_image.gapps_folders()))

    def test_fr25_the_product_props_import_the_bridge_only_when_the_host_turns_it_on(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            product = archive.read("PRODUCT/etc/build.prop").decode().splitlines()
            self.assertEqual(
                product[-1],
                "import /system/etc/dsa/arm-translation-${ro.boot.dsa.arm_translation:-off}.prop",
            )
            self.assertEqual(product.count(product[-1]), 1)
            on = archive.read("SYSTEM/etc/dsa/arm-translation-on.prop").decode().splitlines()
            for prop in [
                "ro.dalvik.vm.native.bridge=libdsa_native_bridge.so",
                "ro.dalvik.vm.isa.arm64=x86_64",
                "ro.enable.native.bridge.exec=1",
                "ro.product.cpu.abilist=x86_64,arm64-v8a",
                "ro.product.cpu.abilist64=x86_64,arm64-v8a",
            ]:
                self.assertIn(prop, on)
            self.assertFalse(any("armeabi" in line for line in on), "the guest has no 32-bit zygote")
            off = archive.read("SYSTEM/etc/dsa/arm-translation-off.prop").decode().splitlines()
            self.assertEqual([line for line in off if line and not line.startswith("#")], [])
            config = archive.read("META/filesystem_config.txt").decode()
            for rule in make_image.ARM_TRANSLATION_FS_CONFIG:
                self.assertIn(rule, config)

    def test_fr25_x86_64_stays_first_in_every_abi_list_when_translation_is_on(self):
        # The package manager and the stores take the first ABI an app has code for, so an app
        # with x86_64 code runs without the translator only while x86_64 comes first.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            on = archive.read("SYSTEM/etc/dsa/arm-translation-on.prop").decode().splitlines()
            lists = {}
            for line in on:
                name, _, value = line.partition("=")
                if not line.startswith("#") and ".cpu.abilist" in name:
                    lists[name] = value.split(",")
            for name in [
                "ro.product.cpu.abilist",
                "ro.product.cpu.abilist64",
                "ro.product.product.cpu.abilist",
                "ro.product.product.cpu.abilist64",
            ]:
                self.assertIn(name, lists)
            for name, abis in lists.items():
                self.assertEqual(abis, ["x86_64", "arm64-v8a"], name)

    def test_fr25_the_package_is_mounted_over_system_only_when_the_host_turns_it_on(self):
        rc = (Path(make_image.__file__).with_name("dsa-arm-translation.rc")).read_text()
        sections = self._sections(rc)
        triggers = [trigger for trigger, _ in sections]
        on = "on post-fs-data && property:ro.boot.dsa.arm_translation=on"
        # Where the image is: a user's package on the add-on disk, or, for one boot after an
        # update, where an older DSA kept it in /data; the image's own default package.
        images = {
            f"{on} && property:ro.boot.dsa.arm_translation_image=disk": "/mnt/dsa-addons/arm-translation.img",
            f"{on} && property:ro.boot.dsa.arm_translation_image=data":
                "/data/vendor/dsa/arm-translation/system.img",
            "on post-fs-data && property:ro.boot.dsa.arm_translation=default":
                "/system/etc/dsa/arm-translation/default.img",
        }
        # In the host's direct-mapped mode, the image's own partition on the persistent memory
        # the add-on disk is then, mapped with DAX rather than read into the guest's cache.
        mapped = f"{on} && property:ro.boot.dsa.arm_translation_image=dax"
        images[mapped] = "/dev/block/by-name/dsa_arm_translation"
        for trigger, image in images.items():
            commands = dict(sections)[trigger]
            option = "dax=always" if trigger == mapped else "directio"
            mount = (f"mount erofs {image} /mnt/dsa-arm-translation ro nodev nosuid "
                     f"{option},fscontext=u:object_r:dsa_arm_translation_fs:s0,"
                     "context=u:object_r:system_lib_file:s0")
            self.assertIn(mount, commands, trigger)
            self.assertEqual([c for c in commands if c.startswith("mount erofs ")], [mount], trigger)
        # A user's package is mounted, from wherever it is, before its parts are bound: init
        # runs the actions of one trigger in the order of the file.
        for trigger in images:
            if trigger.startswith(on + " "):
                self.assertLess(triggers.index(trigger), triggers.index(on), trigger)
        binders = {
            on: dict(sections)[on],
            "default": dict(sections)["on post-fs-data && property:ro.boot.dsa.arm_translation=default"],
        }
        for value, section in binders.items():
            # Each part of the package is bound onto the empty place the image carries for it,
            # once the image is mounted, and nothing else is mounted from it.
            binds = []
            for folder, inside in make_image.ARM_TRANSLATION_FOLDERS.items():
                binds.append(f"mount none /mnt/dsa-arm-translation/{inside} /{folder.lower()} bind")
            for name in make_image.ARM_TRANSLATION_BOUND_FILES:
                binds.append(f"mount none /mnt/dsa-arm-translation/{name.lower()} /{name.lower()} bind")
            erofs = [i for i, c in enumerate(section) if c.startswith("mount erofs ")]
            for bind in binds:
                self.assertIn(bind, section, value)
                if erofs:
                    self.assertGreater(section.index(bind), erofs[0], bind)
            self.assertEqual(sorted(c for c in section if c.startswith("mount none ")), sorted(binds))
            # Nothing else in Android mounts binfmt_misc, so the handlers are registered only
            # once it is mounted here.
            mount = section.index("mount binfmt_misc binfmt_misc /proc/sys/fs/binfmt_misc nodev noexec nosuid")
            for rule in ["arm64_exe", "arm64_dyn"]:
                register = section.index(f"copy /mnt/dsa-arm-translation/system/etc/binfmt_misc/{rule} "
                                         "/proc/sys/fs/binfmt_misc/register")
                self.assertGreater(register, mount)
        # Every mount waits for the host's word, and nothing makes a folder in /data for a
        # package any more: the host keeps it on the add-on disk.
        for trigger, commands in sections:
            if trigger not in set(images) | {on}:
                self.assertFalse([c for c in commands if c.startswith("mount ")], trigger)
            self.assertFalse([c for c in commands if c.startswith("mkdir /data")], trigger)
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            self.assertEqual(archive.read("SYSTEM/etc/init/dsa-arm-translation.rc").decode(), rc)
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            # The places the package is bound onto: /system_ext/lib64 and /system/lib64/arm64
            # (system libraries), /system/bin/arm64 and /system/bin/dsa-arm-translation (system
            # files), and /system/etc/ld.config.arm64.txt (the linker's configuration).
            self.assertIn("(allow init system_lib_file (dir (mounton)))", policy)
            self.assertIn("(allow init system_file (dir (mounton)))", policy)
            self.assertIn("(allow init system_linker_config_file (file (mounton)))", policy)
            self.assertIn("(allow init system_lib_file (file (mounton)))", policy)
            self.assertIn("(typeattributeset fs_type (dsa_arm_translation_fs))", policy)
            self.assertIn("(typeattributeset contextmount_type (dsa_arm_translation_fs))", policy)
            # No domain is given filesystem getattr on a file type: the superblock is not one.
            self.assertNotIn("(allow init system_lib_file (filesystem (getattr)))", policy)
            self.assertIn("(allow init proc (dir (mounton)))", policy)
            self.assertIn("(allow init binfmt_miscfs (filesystem (mount)))", policy)
            self.assertIn("(allow init binfmt_miscfs (file (write open getattr)))", policy)

    def test_fr25_an_image_made_with_a_default_package_carries_it_in_its_system_partition(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            package = DefaultArmTranslationTests._package(root)
            with self._modify(root, arm_translation=package) as archive:
                self.assertEqual(archive.read("SYSTEM/etc/dsa/arm-translation/default.img"),
                                 (package / "system.img").read_bytes())
                # The default package is laid over the system as a user's is.
                self.assertEqual(archive.read("SYSTEM/etc/dsa/arm-translation-default.prop"),
                                 archive.read("SYSTEM/etc/dsa/arm-translation-on.prop"))
                config = archive.read("META/filesystem_config.txt").decode()
                for rule in make_image.ARM_TRANSLATION_DEFAULT_FS_CONFIG:
                    self.assertIn(rule, config)
            # Without one, a boot told to use the default has no properties to import, so it
            # stays x86_64 only.
            (root / "modified.zip").unlink()
            with self._modify(root) as archive:
                names = archive.namelist()
                self.assertNotIn("SYSTEM/etc/dsa/arm-translation/default.img", names)
                self.assertNotIn("SYSTEM/etc/dsa/arm-translation-default.prop", names)
                config = archive.read("META/filesystem_config.txt").decode()
                for rule in make_image.ARM_TRANSLATION_DEFAULT_FS_CONFIG:
                    self.assertNotIn(rule, config)

    def test_fr25_check_image_wants_the_default_package_in_the_system_partition_of_an_x86_64_image_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            package = DefaultArmTranslationTests._package(root)
            out = root / "image"
            out.mkdir()
            entry = make_image.default_arm_translation(package, "x86_64", out)
            self.assertEqual(entry["system_image"], "/system/etc/dsa/arm-translation/default.img")
            on = (Path(make_image.__file__).with_name("arm-translation-on.prop")).read_bytes()
            good = {
                "SYSTEM/etc/dsa/arm-translation/default.img": (package / "system.img").read_bytes(),
                "SYSTEM/etc/dsa/arm-translation-default.prop": on,
            }

            def check(manifest, files):
                return make_image.check_builtin_arm_translation(manifest, list(files), files.__getitem__)

            x86 = {"arch": "x86_64", "arm_translation": entry}
            self.assertEqual(check(x86, good), [])
            self.assertTrue(check(x86, {}), "described but not carried")
            changed = dict(good, **{"SYSTEM/etc/dsa/arm-translation/default.img": b"other"})
            self.assertTrue(check(x86, changed), "not the described package")
            other_props = dict(good, **{"SYSTEM/etc/dsa/arm-translation-default.prop": b"ro.x=1\n"})
            self.assertTrue(check(x86, other_props))
            self.assertEqual(check({"arch": "x86_64"}, {}), [])
            self.assertTrue(check({"arch": "x86_64"}, good), "carried but not described")
            # An arm64 image runs ARM apps itself: no default package, described or carried.
            self.assertEqual(check({"arch": "arm64"}, {}), [])
            self.assertTrue(check({"arch": "arm64"}, good))
            for name, data in good.items():
                self.assertTrue(check({"arch": "arm64"}, {name: data}), name)

    def test_fr25_check_image_rejects_an_image_that_turns_a_bridge_on_by_itself(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            on_trigger = "on post-fs-data && property:ro.boot.dsa.arm_translation=on\n"
            default_trigger = "on post-fs-data && property:ro.boot.dsa.arm_translation=default\n"
            outputs = []
            # Three images: one without the translation files, one whose rc only mounts an
            # installed package and never the default translator, and a complete one.
            for rc in [None, on_trigger, on_trigger + default_trigger]:
                complete = rc is not None
                with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                    archive.writestr("META/apkcerts.txt", "")
                    bridge = "0" if complete else "libhoudini.so"
                    archive.writestr("SYSTEM/build.prop", f"ro.debuggable=0\nro.dalvik.vm.native.bridge={bridge}\n")
                    if complete:
                        archive.writestr("SYSTEM/etc/init/dsa-arm-translation.rc", rc)
                        archive.writestr("SYSTEM/etc/dsa/arm-translation-on.prop", "")
                        archive.writestr("SYSTEM/etc/dsa/arm-translation-off.prop", "")
                        archive.writestr("PRODUCT/etc/build.prop", make_image.add_arm_translation_import(""))
                    else:
                        archive.writestr("PRODUCT/etc/build.prop", "ro.product.product.name=dsa\n")
                outputs.append(subprocess.run(
                    [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                    capture_output=True, text=True,
                ).stdout)
        missing, without_default, whole = outputs
        for problem in ["dsa-arm-translation.rc is missing", "does not end with the ARM translation import",
                        "sets ro.dalvik.vm.native.bridge=libhoudini.so"]:
            self.assertIn(problem, missing)
            self.assertNotIn(problem, without_default)
            self.assertNotIn(problem, whole)
        # Checked only once the rc is there: a missing rc is reported as missing above.
        laid_over = "never lays the image's default ARM translation package"
        self.assertIn(laid_over, without_default)
        self.assertNotIn(laid_over, whole)

    def test_fr32_the_product_props_import_the_google_play_properties_before_the_arm_ones(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            product = archive.read("PRODUCT/etc/build.prop").decode().splitlines()
            # The SIM's fingerprint replaces the Google apps' in a boot with both, so its import is
            # read after theirs.
            imports = [
                "import /system/etc/dsa/gapps-${ro.boot.dsa.gapps:-off}.prop",
                "import /system/etc/dsa/cellular-${ro.boot.dsa.cellular:-off}-gapps-${ro.boot.dsa.gapps:-off}.prop",
                "import /system/etc/dsa/arm-translation-${ro.boot.dsa.arm_translation:-off}.prop",
            ]
            self.assertEqual(product[-3:], imports)
            for line in imports:
                self.assertEqual(product.count(line), 1)
            # An image made from one that has them keeps the order, and each once.
            again = make_image.add_arm_translation_import(make_image.add_cellular_import(
                make_image.add_gapps_import("\n".join(product) + "\n"))).splitlines()
            self.assertEqual(again, product)
            on = archive.read("SYSTEM/etc/dsa/gapps-on.prop").decode().splitlines()
            props = [line for line in on if line and not line.startswith("#")]
            self.assertEqual([line.split("=", 1)[0] for line in props],
                             ["ro.oem.build.fingerprint", "ro.control_privapp_permissions",
                              # The user's Google apps are not of the image's build, which has a
                              # first boot ask nothing about its own apps.
                              "pm.dexopt.first-boot"])
            off = archive.read("SYSTEM/etc/dsa/gapps-off.prop").decode().splitlines()
            self.assertEqual([line for line in off if line and not line.startswith("#")], [])
            config = archive.read("META/filesystem_config.txt").decode()
            for rule in make_image.GAPPS_FS_CONFIG:
                self.assertIn(rule, config)

    def test_fr32_a_boot_with_the_google_apps_logs_a_missing_privileged_permission(self):
        # LiteGapps' lists for Android 17 left out ACCESS_COMPANION_INFO, and with the allowlist
        # enforced system_server stopped at systemReady every ten seconds: Android never started.
        on = (Path(make_image.__file__).with_name("gapps-on.prop")).read_text().splitlines()
        self.assertIn(make_image.GAPPS_PRIVAPP_LOG, on)
        self.assertEqual(make_image.GAPPS_PRIVAPP_LOG, "ro.control_privapp_permissions=log")
        off = (Path(make_image.__file__).with_name("gapps-off.prop")).read_text()
        self.assertNotIn("ro.control_privapp_permissions", off)
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            self.assertIn(make_image.GAPPS_PRIVAPP_LOG,
                          archive.read("SYSTEM/etc/dsa/gapps-on.prop").decode().splitlines())
            # Nothing the product properties read after the import sets it back.
            product = archive.read("PRODUCT/etc/build.prop").decode().splitlines()
            after = product[product.index(make_image.GAPPS_IMPORT) + 1:]
            self.assertFalse([line for line in after if "control_privapp_permissions" in line])

    def test_fr32_the_google_apps_are_laid_over_only_when_the_host_says_they_are_installed(self):
        rc = (Path(make_image.__file__).with_name("dsa-gapps.rc")).read_text()
        sections = self._sections(rc)
        triggers = [trigger for trigger, _ in sections]
        on = "on post-fs-data && property:ro.boot.dsa.gapps=*"
        # Where the image is: on the add-on disk, or, for one boot after an update, where an
        # older DSA kept it in /data.
        images = {
            f"{on} && property:ro.boot.dsa.gapps_image=disk": "/mnt/dsa-addons/gapps.img",
            f"{on} && property:ro.boot.dsa.gapps_image=data": "/data/vendor/dsa/gapps/system.img",
            # In the host's direct-mapped mode, the image's own partition on the persistent
            # memory the add-on disk is then, mapped with DAX rather than cached by the guest.
            f"{on} && property:ro.boot.dsa.gapps_image=dax": "/dev/block/by-name/dsa_gapps",
        }
        for trigger, image in images.items():
            commands = dict(sections)[trigger]
            option = "dax=always" if trigger.endswith("=dax") else "directio"
            mount = (f"mount erofs {image} /mnt/dsa-gapps ro nodev nosuid "
                     f"{option},fscontext=u:object_r:dsa_gapps_fs:s0,context=u:object_r:system_file:s0")
            self.assertEqual([c for c in commands if c.startswith("mount ")], [mount], trigger)
            # Mounted before it is laid over: init runs one trigger's actions in file order.
            self.assertLess(triggers.index(trigger), triggers.index(on), trigger)
        # Every action of that trigger, in order: the overlays, and anything else done then.
        section = [command for trigger, commands in sections if trigger == on for command in commands]
        for folder in make_image.gapps_folders():
            point = "/" + folder.lower()
            self.assertIn(
                f"mount overlay overlay {point} ro nodev "
                f"lowerdir=/mnt/dsa-gapps{point}:{point}",
                section,
            )
        self.assertEqual(len([c for c in section if c.startswith("mount ")]), len(make_image.gapps_folders()))
        for partition in ["product", "system_ext"]:
            self.assertNotIn(f"mount overlay overlay /{partition} ro nodev lowerdir=/mnt/dsa-gapps/{partition}:/{partition}",
                             section)
        # Every mount waits for the host's word, and nothing makes a folder in /data for the
        # image any more: the host keeps it on the add-on disk.
        for trigger, commands in sections:
            if trigger not in set(images) | {on}:
                self.assertFalse([c for c in commands if c.startswith("mount ")], trigger)
            self.assertFalse([c for c in commands if c.startswith("mkdir /data")], trigger)
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            self.assertEqual(archive.read("SYSTEM/etc/init/dsa-gapps.rc").decode(), rc)
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            self.assertIn("(typeattributeset fs_type (dsa_gapps_fs))", policy)
            self.assertIn("(typeattributeset contextmount_type (dsa_gapps_fs))", policy)
            self.assertIn("(allow init dsa_gapps_fs (filesystem (mount relabelfrom relabelto)))", policy)
            self.assertIn("(allow system_file dsa_gapps_fs (filesystem (associate)))", policy)
            # No domain is given filesystem getattr on a file type: the superblock is not one.
            self.assertNotIn("(allow init system_file (filesystem (getattr)))", policy)

    # The early-init of Android 17's init.rc (system/core/rootdir/init.rc, CE2A.260420), cut to
    # the lines around apexd-bootstrap.
    ANDROID_17_INIT_RC = """\
import /init.environ.rc

# Cgroups are mounted right before early-init using list from /etc/cgroups.json
on early-init
    # Mount bootstrap linker configuration as current
    mount none /linkerconfig/bootstrap /linkerconfig bind rec

    start ueventd

    # Run the init_dev_config service to configure the device.
    exec_start init_dev_config

    # Fix permissions before apexd reads /metadata
    restorecon /metadata

    # Run apexd-bootstrap so that APEXes that provide critical libraries
    # become available. Note that this is executed as exec_start to ensure that
    # the libraries are available to the processes started after this statement.
    exec_start apexd-bootstrap
    perform_apex_config

    # These must already exist by the time boringssl_self_test32 / boringssl_self_test64 run.
    mkdir /dev/boringssl 0755 root root

on early-init && property:ro.boot.bootchart.enabled=""
    rmdir /dev/bootchart

on init
    sysclktz 0

on post-fs-data
    exec_start apexd

on late-init
    trigger late-fs

    # Now we can mount /data.
    trigger post-fs-data

    # Should be before netd, but after apex, properties and logging is available.
    trigger load-bpf-programs

    # Now we can start zygote.
    trigger zygote-start

    trigger early-boot
    trigger boot
"""

    # The lines of Android 17's init.rc around the programs it waits for, and the ones Android 16
    # has in their place.
    WAITED_17 = """\
service boringssl_self_test64 /system/bin/boringssl_self_test64
    reboot_on_failure reboot,boringssl-self-check-failed
    user nobody

on post-fs
    exec - system system -- /system/bin/vdc checkpoint markBootAttempt
    mount rootfs rootfs / remount bind ro nodev

on late-fs
    class_start early_hal

on late-fs
    setprop bootreceiver.enable ${bootreceiver.enable:-1}

on post-fs-data
    exec - system system -- /system/bin/vdc checkpoint prepareCheckpoint
    exec - system system -- /system/bin/vdc keymaster earlyBootEnded
    load_persist_props
    restart apexd
    exec - virtualizationservice system -- /bin/rm -rf /data/misc/virtualizationservice
    mkdir /data/misc/virtualizationservice 0771 system system
    start casefolding_remover
    wait_for_prop ro.casefolding.adjusted 1
    mount tmpfs tmpfs /data_mirror nodev noexec nosuid mode=0700,uid=0,gid=1000
    wait_for_prop apexd.status activated
    wait_for_prop keystore.module_hash.sent true
    perform_apex_config
    start system_aconfigd_socket_service
    exec_start mainline_aconfigd_init
    start mainline_aconfigd_socket_service
    mkdir /data/misc/bootanim 0755 system system
    exec_start derive_sdk
    init_user0
    restorecon --recursive --skip-ce /data
    exec_start derive_classpath
    load_exports /data/system/environ/classpath
    exec_start art_boot
    start odsign
    wait_for_prop odsign.key.done 1
    setprop keystore.boot_level 1000000000
    exec_start apexd-snapshotde
    setprop persist.sys.fuse true
"""
    WAITED_16 = WAITED_17.replace(
        "    start casefolding_remover\n    wait_for_prop ro.casefolding.adjusted 1\n",
        "    exec - media_rw media_rw -- /system/bin/chattr +F /data/media\n").replace(
        "    start system_aconfigd_socket_service\n",
        "    exec_start system_aconfigd_mainline_init\n    start system_aconfigd_socket_service\n")

    def test_nfr4_the_initrd_holds_no_recovery(self):
        vendor = {
            "system/bin/recovery": b"recovery", "system/lib64/libc.so": b"libc", "sepolicy": b"policy",
            "res/images/font.png": b"png", "prop.default": b"ro.a=b\n",
            "lib/modules/modules.load": b"", "avb/q-gsi.avbpubkey": b"key",
            make_image.FIRST_STAGE_FSTAB: b"/dev/block/by-name/super",
        }
        generic = {"init": b"init", "system/bin/snapuserd_ramdisk": b"snapuserd",
                   "system/etc/ramdisk/build.prop": b"ro.c=d\n"}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with zipfile.ZipFile(root / "signed.zip", "w") as archive:
                for folder, files in {"VENDOR_BOOT": vendor, "INIT_BOOT": generic}.items():
                    # Folders are entries of their own, which first stage init mounts onto.
                    archive.writestr(make_image.directory_entry(f"{folder}/RAMDISK/second_stage_resources/"), b"")
                    for name, data in files.items():
                        archive.writestr(f"{folder}/RAMDISK/{name}", data)
                    archive.writestr(f"META/{folder.lower()}_filesystem_config.txt", "init 0 0 750 capabilities=0x0\n")
            packed = []

            def mkbootfs(command, **_):
                tree = Path(command[-1])
                packed.append({path.relative_to(tree).as_posix() for path in tree.rglob("*")})
                return mock.Mock(stdout=b"cpio%d" % len(packed))

            with mock.patch.object(make_image.subprocess, "run", side_effect=mkbootfs):
                make_image.ramdisk(root / "signed.zip", root, root / "work", root / "initrd.img")
            self.assertEqual(gzip.decompress((root / "initrd.img").read_bytes()), b"cpio1cpio2")

        def files_of(names, all_files):
            return names & set(all_files)

        self.assertEqual(files_of(packed[0], vendor),
                         {"lib/modules/modules.load", "avb/q-gsi.avbpubkey", make_image.FIRST_STAGE_FSTAB})
        self.assertEqual(files_of(packed[1], generic), set(generic))
        for names in packed:
            self.assertIn("second_stage_resources", names)

        entries = packed[0] | packed[1]
        cmdline = f"console=hvc0 {make_image.NORMAL_BOOT} loop.max_part=7"
        self.assertEqual(make_image.ramdisk_problems(entries, cmdline), [])
        self.assertIn("none runs", make_image.ramdisk_problems(entries | {"system/bin/recovery"}, cmdline)[0])
        self.assertIn("no recovery to start instead", make_image.ramdisk_problems(entries, "console=hvc0")[0])
        for needed in ("init", make_image.FIRST_STAGE_FSTAB):
            self.assertIn(f"has no {needed}", make_image.ramdisk_problems(entries - {needed}, cmdline)[0])

    def test_nfr4_init_waits_for_a_program_only_where_its_work_is_needed(self):
        for android, rc in {"17": self.WAITED_17, "16": self.WAITED_16}.items():
            with self.subTest(android=android):
                sections = make_image.rc_sections(make_image.with_work_beside(rc))
                self.assertEqual(sections[1], ("on post-fs", [
                    "setprop init.svc.dsa_mark_boot_attempt stopped", "start dsa_mark_boot_attempt",
                    "mount rootfs rootfs / remount bind ro nodev"]))
                # /data mounts in a vendor script's late-fs, which runs after init.rc's own.
                self.assertEqual(sections[2], ("on late-fs", [
                    "wait_for_prop init.svc.dsa_mark_boot_attempt stopped", "class_start early_hal"]))
                early = ["setprop init.svc.dsa_early_boot_ended stopped", "start dsa_early_boot_ended",
                         "load_persist_props", "restart apexd",
                         "exec_background - virtualizationservice system -- /bin/rm -rf "
                         "/data/misc/virtualizationservice",
                         "mkdir /data/misc/virtualizationservice 0771 system system"]
                fold = {"17": ["start casefolding_remover"],
                        "16": ["exec - media_rw media_rw -- /system/bin/chattr +F /data/media"]}
                flags = {"17": [], "16": ["exec_start system_aconfigd_mainline_init"]}
                folded = {"17": ["wait_for_prop ro.casefolding.adjusted 1"], "16": []}
                self.assertEqual(sections[4][1], [
                    "exec - system system -- /system/bin/vdc checkpoint prepareCheckpoint", *early, *fold[android],
                    "mount tmpfs tmpfs /data_mirror nodev noexec nosuid mode=0700,uid=0,gid=1000",
                    # No code of an updatable APEX runs before the keystore knows.
                    "wait_for_prop init.svc.dsa_early_boot_ended stopped",
                    "wait_for_prop apexd.status activated", "wait_for_prop keystore.module_hash.sent true",
                    "perform_apex_config", *flags[android], "start system_aconfigd_socket_service",
                    "setprop init.svc.mainline_aconfigd_init stopped", "start mainline_aconfigd_init",
                    "mkdir /data/misc/bootanim 0755 system system",
                    "setprop init.svc.derive_sdk stopped", "start derive_sdk",
                    "restorecon_recursive /data/system/environ", "restorecon_recursive /data/misc/odsign",
                    "restorecon_recursive /data/misc/odrefresh",
                    "restorecon_recursive /data/misc/apexdata/com.android.art",
                    # Neither reads a flag or a module's SDK version, so they are made beside both.
                    "setprop init.svc.art_boot stopped", "start art_boot",
                    "setprop init.svc.derive_classpath stopped", "start derive_classpath",
                    "wait_for_prop init.svc.mainline_aconfigd_init stopped", "start mainline_aconfigd_socket_service",
                    "wait_for_prop init.svc.derive_sdk stopped",
                    "wait_for_prop init.svc.derive_classpath stopped", "load_exports /data/system/environ/classpath",
                    "wait_for_prop init.svc.art_boot stopped", "start odsign",
                    # vold's work on user 0's storage goes on beside odsign.
                    *folded[android], "init_user0", "restorecon --recursive --skip-ce /data",
                    "setprop init.svc.apexd-snapshotde stopped", "start apexd-snapshotde",
                    "wait_for_prop init.svc.apexd-snapshotde stopped", "setprop persist.sys.fuse true"])
                self.assertEqual(sections[5:], [
                    # No zygote starts before odsign is done with its key and nobody can use it any more.
                    ("on dsa-before-zygote", ["wait_for_prop odsign.key.done 1",
                                              "setprop keystore.boot_level 1000000000"]),
                    ("service dsa_mark_boot_attempt /system/bin/vdc checkpoint markBootAttempt",
                     ["user system", "group system", "oneshot", "disabled"]),
                    ("service dsa_early_boot_ended /system/bin/vdc keymaster earlyBootEnded",
                     ["user system", "group system", "oneshot", "disabled"])])
                made = make_image.with_self_tests_beside(make_image.with_work_beside(rc)).encode()
                self.assertEqual(make_image.work_beside_problems([make_image.INIT_RC], lambda _: made), [])
                self.assertEqual(len(make_image.work_beside_problems([make_image.INIT_RC], lambda _: rc.encode())),
                                 len(make_image.WORK_BESIDE) + 3)
                unlocked = made.replace(b"    setprop keystore.boot_level 1000000000\n", b"")
                self.assertEqual(make_image.work_beside_problems([make_image.INIT_RC], lambda _: unlocked),
                                 ["init.rc does not wait for odsign to be done with its key, and lock it, before "
                                  "the zygote starts"])
        for needed in ["start odsign", "init_user0", "exec_start derive_classpath", "wait_for_prop odsign.key.done 1"]:
            with self.assertRaises(ValueError):
                make_image.with_work_beside(self.WAITED_17.replace(f"    {needed}\n", ""))

    def test_nfr4_data_s_disk_is_ready_before_data_is_mounted(self):
        # init runs a trigger's actions in the order of the scripts: init.rc, the others of /system/etc/init by
        # name, then the vendor's, which mounts /data. One script for every Android release and processor.
        folder = Path(make_image.__file__).parent
        channeld = (folder / "dsa-channeld.rc").read_text()
        disk = (folder / "dsa-data-disk.rc").read_text()
        cuttlefish = ("on fs\n    mount_all /vendor/etc/fstab.${ro.hardware} --early\n"
                      "on late-fs\n    mount_all /vendor/etc/fstab.${ro.hardware} --late\n")
        files = {make_image.DATA_DISK_RC: disk, make_image.CHANNELD_RC: channeld,
                 "VENDOR/etc/init/init.cutf_cvm.rc": cuttlefish}

        def problems(**changed):
            now = dict(files, **changed)
            return make_image.data_disk_problems(list(now), lambda name: now[name].encode())

        self.assertEqual(problems(), [])
        journal = dict(make_image.rc_sections(disk))[make_image.DATA_DISK_SERVICES[make_image.DATA_DISK_RC][0]]
        # As the exec that init waited for before: root, in the platform's fsck domain, once.
        self.assertEqual(journal, ["user root", "group root", "seclabel u:r:fsck:s0", "oneshot", "disabled"])

        # What init does, in its order: no program runs beside another one of these, and none beside the mount.
        order = [command for _, commands in make_image.DATA_DISK_SCRIPT for command in commands]
        running = None
        for command in order:
            words = command.split()
            if words[0] == "start":
                self.assertIsNone(running, command)
                running = words[1]
            elif words[0] == "wait_for_prop":
                self.assertEqual(words[1:], [f"init.svc.{running}", "stopped"])
                running = None
        self.assertIsNone(running, "/data would be mounted beside it")
        self.assertEqual([trigger for trigger, _ in make_image.DATA_DISK_SCRIPT],
                         ["on init", "on fs", f"on post-fs && property:{make_image.DATA_JOURNAL_PROPERTY}=1",
                          "on late-fs"])

        def one(name, old, new):
            self.assertIn(old, files[name])
            found = problems(**{name: files[name].replace(old, new)})
            self.assertTrue(found, (old, new))
            return found[0]

        wait = "    wait_for_prop init.svc.dsa_data_journal stopped\n"
        self.assertIn("in its order", one(make_image.DATA_DISK_RC, wait, ""))
        # Before init, ueventd may not have made the partition's node.
        self.assertIn("in its order", one(make_image.DATA_DISK_RC, "on init\n", "on early-init\n"))
        self.assertIn("in its order", one(make_image.DATA_DISK_RC, "on late-fs\n", "on post-fs-data\n"))
        self.assertIn("in its order", one(make_image.DATA_DISK_RC,
                                          "    setprop init.svc.dsa_data_journal stopped\n", ""))
        self.assertIn("lacks", one(make_image.DATA_DISK_RC, "-E journal_only", "-E discard"))
        # What /data was before an update is put back by vold first, and a clean /data has nothing to replay: the
        # journal waits for the word of who looked, which is there before init reads post-fs's condition.
        self.assertIn("in its order", one(make_image.DATA_DISK_RC,
                                          "on post-fs && property:vendor.dsa.data_journal=1\n", "on post-fs\n"))
        self.assertIn("in its order", one(make_image.DATA_DISK_RC,
                                          "    wait_for_prop init.svc.dsa_data_template stopped\n", ""))
        self.assertIn("lacks", one(make_image.CHANNELD_RC, "--data-template\n", "--data\n"))
        vendor = "VENDOR/etc/init/init.cutf_cvm.rc"
        self.assertIn("mounts /data at \"on post-fs\"", one(vendor, "on late-fs", "on post-fs"))
        self.assertIn("runs dsa_data_journal", one(vendor, "on fs\n", "on fs\n    exec_start dsa_data_journal\n"))
        # A script of the system's comes before the wait, or may.
        system = {"SYSTEM/etc/init/a.rc": "on late-fs\n    mount_all /vendor/etc/fstab --late\n"}
        self.assertEqual(len(problems(**system)), 1)
        # Android 17's own, which mounts the other system partition.
        other = ("on property:sys.cppreopt=requested && property:ro.postinstall.fstab.prefix=/system\n"
                 "    mount_all /system/etc/fstab.postinstall\n    exec_start cppreopts\n"
                 "    umount_all /system/etc/fstab.postinstall\n")
        self.assertEqual(problems(**{"SYSTEM/etc/init/cppreopts.rc": other}), [])
        without = {name: text for name, text in files.items() if name != make_image.DATA_DISK_RC}
        self.assertIn("is missing", make_image.data_disk_problems(
            list(without), lambda name: without[name].encode())[0])

    def test_nfr5_the_boot_goes_on_whatever_becomes_of_the_programs_on_data_s_disk(self):
        # As init does it: a trigger's condition is read when init comes to the trigger, a service that has started
        # is "running" and then "stopped" however it ends, and nothing is said of one that cannot be started.
        script = (Path(__file__).parent / "dsa-data-disk.rc").read_text()
        asked = f"property:{make_image.DATA_JOURNAL_PROPERTY}=1"

        def boot(script, template, journal, asks):
            """The services that ran, or the wait that holds the boot for ever. `template` and `journal` say what
            becomes of each: "cannot start", "dies" or "ends"; `asks` whether the template's sets the property."""
            properties, ran = {}, []
            for trigger, commands in make_image.rc_sections(script):
                if not trigger.startswith("on "):
                    continue
                if any(properties.get(part.removeprefix("property:").split("=")[0]) != part.split("=")[1]
                       for part in trigger.split() if part.startswith("property:")):
                    continue
                for command in commands:
                    name, *words = command.split()
                    if name == "setprop":
                        properties[words[0]] = words[1]
                    elif name == "wait_for_prop":
                        if properties.get(words[0]) != words[1]:
                            return command
                    else:
                        self.assertEqual(name, "start", command)
                        becomes = {"dsa_data_template": template, "dsa_data_journal": journal}[words[0]]
                        if becomes == "cannot start":
                            continue
                        ran.append(words[0])
                        properties[f"init.svc.{words[0]}"] = "stopped"
                        if words[0] == "dsa_data_template" and becomes == "ends" and asks:
                            properties[make_image.DATA_JOURNAL_PROPERTY] = "1"
            return ran

        self.assertIn(asked, script)
        # Nothing to replay, or a partition that vold has to put back first: the property is not set.
        self.assertEqual(boot(script, "ends", "ends", False), ["dsa_data_template"])
        # A journal to replay, by a program that ends well, one that dies, and one init cannot start.
        for journal in ["ends", "dies"]:
            self.assertEqual(boot(script, "ends", journal, True), ["dsa_data_template", "dsa_data_journal"])
        self.assertEqual(boot(script, "ends", "cannot start", True), ["dsa_data_template"])
        # Who looks at the partition is not there, or dies: nobody asked for the journal.
        self.assertEqual(boot(script, "dies", "ends", True), ["dsa_data_template"])
        self.assertEqual(boot(script, "cannot start", "ends", True), [])
        # Without what the script says itself, each of them would hold the boot.
        for service, case in [("dsa_data_template", ("cannot start", "ends", True)),
                              ("dsa_data_journal", ("ends", "cannot start", True)),
                              ("dsa_data_journal", ("ends", "ends", False))]:
            unsaid = script.replace(f"    setprop init.svc.{service} stopped\n", "")
            self.assertEqual(boot(unsaid, *case), f"wait_for_prop init.svc.{service} stopped")

    def test_fr51_only_who_looked_at_the_partition_has_its_journal_replayed(self):
        here = Path(__file__).parent
        self.assertIn(make_image.DATA_JOURNAL_PROPERTY_CONTEXT,
                      make_image.update_vendor_property_contexts("").splitlines())
        rules = [line for sd in (here / "sepolicy").glob("*.cil")
                 for line in sd.read_text().splitlines() if not line.lstrip().startswith(";")]
        setters = re.findall(r"\(allow\s+(\S+)\s+dsa_data_journal_prop\s+\(\s*property_service\s+\(([^)]*)\)",
                             "\n".join(rules))
        self.assertEqual(setters, [("dsa_data_itable", "set")])
        # The program and the script mean the same property.
        source = (here.parent / "channeld/src/data_checkpoint.rs").read_text()
        self.assertIn(f'JOURNAL_PROPERTY: &str = "{make_image.DATA_JOURNAL_PROPERTY}"', source)
        # No other script starts it or sets the property.
        for script in here.glob("*.rc"):
            if script.name == "dsa-data-disk.rc":
                continue
            for _, commands in make_image.rc_sections(script.read_text()):
                for command in commands:
                    self.assertNotIn(command, ["start dsa_data_journal", "exec_start dsa_data_journal"], script.name)
                    self.assertFalse(command.startswith(f"setprop {make_image.DATA_JOURNAL_PROPERTY}"), script.name)

    # The part of aconfigd.rc that each Android release runs at post-fs, and Android 17 at early-init too.
    FLAGS_16 = """\
service system_aconfigd_platform_init /system/bin/aconfigd-system platform-init
    class core
    oneshot
    disabled

on post-fs
    mkdir /metadata/aconfig/boot 0775 root system
    exec_start system_aconfigd_platform_init
"""
    FLAGS_17 = FLAGS_16 + """
on early-init
    mkdir /metadata/aconfig/boot 0775 root system
    exec_start early_system_aconfigd_platform_init
"""

    def test_nfr4_the_systems_flags_are_there_before_the_keystore_starts(self):
        for android, flags_rc, init_rc in [("16", self.FLAGS_16, self.WAITED_16), ("17", self.FLAGS_17, self.WAITED_17)]:
            with self.subTest(android=android):
                self.assertTrue(make_image.flags_go_beside(flags_rc))
                flags = make_image.with_flags_beside(flags_rc)
                self.assertEqual(make_image.with_flags_beside(flags), flags)
                sections = make_image.rc_sections(flags)
                self.assertEqual(dict(sections)["on post-fs"], [
                    "mkdir /metadata/aconfig/boot 0775 root system",
                    "setprop init.svc.system_aconfigd_platform_init stopped", "start system_aconfigd_platform_init"])
                # What Android 17 runs at early-init has a test of its own.
                self.assertEqual("on early-init" in dict(sections), android == "17")
                self.assertEqual([s for s in sections if s[0] != "on post-fs"],
                                 [s for s in make_image.rc_sections(flags_rc) if s[0] != "on post-fs"])
                init = make_image.with_work_beside(init_rc, True)
                late = next(commands for trigger, commands in make_image.rc_sections(init) if trigger == "on late-fs")
                self.assertEqual(sorted(late[:2]), ["wait_for_prop init.svc.dsa_mark_boot_attempt stopped",
                                                    "wait_for_prop init.svc.system_aconfigd_platform_init stopped"])
                self.assertEqual(late[2], "class_start early_hal")

                def problems(init, flags):
                    files = {make_image.INIT_RC: init.encode(), make_image.FLAGS_RC: flags.encode()}
                    return make_image.work_beside_problems(list(files), files.__getitem__)

                self_tests = make_image.with_self_tests_beside(init)
                self.assertEqual(problems(self_tests, flags), [])
                never = make_image.with_self_tests_beside(make_image.with_work_beside(init_rc))
                self.assertIn("without waiting for system_aconfigd_platform_init", problems(never, flags)[0])
                self.assertIn("in place", problems(self_tests, flags_rc)[0])
                self.assertIn("which nothing starts", problems(self_tests, "on boot\n    start x\n")[0])
                unsaid = flags.replace("    setprop init.svc.system_aconfigd_platform_init stopped\n", "")
                self.assertIn("for ever", problems(self_tests, unsaid)[0])
        # A release whose script does it otherwise is left as it is, and init.rc waits for nothing.
        other = "on post-fs\n    exec_start something_else\n"
        self.assertFalse(make_image.flags_go_beside(other))
        self.assertFalse(make_image.flags_go_beside(""))
        self.assertEqual(make_image.with_flags_beside(other), other)

    def test_nfr4_the_early_flags_are_there_before_the_first_service_starts(self):
        first = "\non init\n    chmod 0660 /sys/power/state\n    start logd\n    start lmkd\n"
        init = make_image.with_self_tests_beside(make_image.with_work_beside(self.WAITED_17 + first, True))
        self.assertTrue(make_image.early_flags_go_beside(self.FLAGS_17, init))
        flags = make_image.with_flags_beside(self.FLAGS_17, True)
        self.assertEqual(make_image.with_flags_beside(flags, True), flags)
        self.assertEqual(dict(make_image.rc_sections(flags))["on early-init"], [
            "mkdir /metadata/aconfig/boot 0775 root system",
            "setprop init.svc.early_system_aconfigd_platform_init stopped",
            "start early_system_aconfigd_platform_init"])
        waited = make_image.with_early_flags_waited(init)
        self.assertEqual(make_image.with_early_flags_waited(waited), waited)
        self.assertEqual(dict(make_image.rc_sections(waited))["on init"], [
            "chmod 0660 /sys/power/state", "wait_for_prop init.svc.early_system_aconfigd_platform_init stopped",
            "start logd", "start lmkd"])

        def problems(init, flags):
            files = {make_image.INIT_RC: init.encode(), make_image.FLAGS_RC: flags.encode()}
            return make_image.work_beside_problems(list(files), files.__getitem__)

        self.assertEqual(problems(waited, flags), [])
        self.assertIn("without waiting", problems(init, flags)[0])
        self.assertIn("in place", problems(init, make_image.with_flags_beside(self.FLAGS_17))[0])
        self.assertIn("for ever", problems(waited, make_image.with_flags_beside(self.FLAGS_16))[0])
        unsaid = flags.replace("    setprop init.svc.early_system_aconfigd_platform_init stopped\n", "")
        self.assertIn("for ever", problems(waited, unsaid)[0])
        # Android 16 runs none that early, and an init.rc that does not say where its first service starts is waited
        # with as before.
        self.assertFalse(make_image.early_flags_go_beside(self.FLAGS_16, init))
        self.assertFalse(make_image.early_flags_go_beside(self.FLAGS_17, self.WAITED_17))
        with self.assertRaises(ValueError):
            make_image.with_early_flags_waited(self.WAITED_17)

    # system/core's rootdir/init.zygote64.rc, the same in Android 16 and 17.
    ZYGOTE64_RC = """\
service zygote /system/bin/app_process64 -Xzygote /system/bin --zygote --start-system-server --socket-name=zygote
    class main
    priority -20
    user root
    group root readproc reserved_disk
    socket zygote stream 660 root system
    socket usap_pool_primary stream 660 root system
    onrestart exec_background - system system -- /system/bin/vdc volume abort_fuse
    onrestart write /sys/power/state on
    # NOTE: If the wakelock name here is changed, then also
    # update it in SystemSuspend.cpp
    onrestart write /sys/power/wake_lock zygote_kwl
    onrestart restart audioserver
    onrestart restart cameraserver
    onrestart restart media
    onrestart restart --only-if-running media.tuner
    onrestart restart netd
    onrestart restart wificond
    task_profiles ProcessCapacityHigh MaxPerformance
    critical window=${zygote.critical_window.minute:-off} target=zygote-fatal
"""

    def test_nfr4_the_command_line_chooses_the_script_of_the_zygotes(self):
        init_rc = make_image.ZYGOTE_IMPORT + "\nimport /system/etc/init/hw/init.usb.rc\n"
        chosen = make_image.with_zygotes_chosen(init_rc)
        # Without the switch it is the published build's own script.
        self.assertEqual(chosen, "import /system/etc/init/hw/init.${ro.boot.hardware.dsa_zygotes:-zygote64}.rc\n"
                                 "import /system/etc/init/hw/init.usb.rc\n")
        self.assertEqual(make_image.TWO_ZYGOTES_RC, "SYSTEM/etc/init/hw/init.dsa_zygotes.rc")
        with self.assertRaisesRegex(ValueError, "zygote's script"):
            make_image.with_zygotes_chosen("on boot\n")

    def test_nfr4_two_zygotes_share_the_work_of_the_one(self):
        one = dict(make_image.rc_sections(self.ZYGOTE64_RC))
        two = dict(make_image.rc_sections(make_image.two_zygotes_rc(self.ZYGOTE64_RC)))
        program = "/system/bin/app_process64 -Xzygote /system/bin --zygote"
        system = f"service zygote {program} --start-system-server --socket-name=zygote_secondary --enable-lazy-preload"
        apps = f"service zygote_secondary {program} --socket-name=zygote"
        self.assertEqual(list(two), [system, apps])
        # All of the one's own lines stay with the one that starts system_server, but its sockets.
        lines, = one.values()
        self.assertEqual([line for line in lines if line not in two[system]],
                         ["socket zygote stream 660 root system", "socket usap_pool_primary stream 660 root system"])
        self.assertEqual([line for line in two[system] if line not in lines],
                         ["socket zygote_secondary stream 660 root system",
                          "socket usap_pool_secondary stream 660 root system",
                          "onrestart restart zygote_secondary"])
        # An app asked for while its zygote still preloads waits: init listens before the zygote does.
        self.assertIn("socket zygote stream+listen 660 root system", two[apps])
        self.assertIn("socket usap_pool_primary stream 660 root system", two[apps])
        for line in ("class main", "priority -20", "user root", "group root readproc reserved_disk"):
            self.assertIn(line, two[apps])
            self.assertIn(line, lines)
        with self.assertRaisesRegex(ValueError, "not the known one"):
            make_image.two_zygotes_rc(self.ZYGOTE64_RC.replace(" --start-system-server", ""))

    def test_nfr4_an_image_is_made_whose_flags_script_comes_before_init_rc_or_after(self):
        # A member that was copied into the new archive cannot be read from the old one any more, and what
        # init.rc waits for depends on the other script. The whole way from one archive to the other, therefore.
        for android, flags_rc, waited in [("16", self.FLAGS_16, self.WAITED_16), ("17", self.FLAGS_17, self.WAITED_17)]:
            first = "\non init\n    start logd\n"
            scripts = {make_image.FLAGS_RC: flags_rc, make_image.INIT_RC: waited + self.ANDROID_17_INIT_RC + first}
            for names in (list(scripts), list(reversed(scripts))):
                with self.subTest(android=android, first=names[0]), tempfile.TemporaryDirectory() as tmp:
                    source, modified = Path(tmp) / "target-files.zip", Path(tmp) / "modified.zip"
                    daemon = Path(tmp) / "dsa-channeld"
                    daemon.write_bytes(b"\x7fELF daemon")
                    with zipfile.ZipFile(source, "w") as archive:
                        archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                        archive.writestr("META/vendor_filesystem_config.txt",
                                         "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                        archive.writestr("META/filesystem_config.txt",
                                         "system/bin/sh 0 2000 755 capabilities=0x0\n")
                        for name in names:
                            archive.writestr(name, scripts[name])
                    make_image.modify(source, modified, channeld=daemon)
                    with zipfile.ZipFile(modified) as archive:
                        self.assertEqual(archive.read(make_image.FLAGS_RC).decode(),
                                         make_image.with_flags_beside(flags_rc, android == "17"))
                        sections = make_image.rc_sections(archive.read(make_image.INIT_RC).decode())
                        late = next(commands for trigger, commands in sections if trigger == "on late-fs")
                        self.assertIn("wait_for_prop init.svc.system_aconfigd_platform_init stopped",
                                      late[:late.index("class_start early_hal")])
                        self.assertEqual("wait_for_prop init.svc.early_system_aconfigd_platform_init stopped" in
                                         [command for _, commands in sections for command in commands],
                                         android == "17")
                        self.assertEqual(archive.read(make_image.DATA_DISK_RC),
                                         Path(make_image.__file__).with_name("dsa-data-disk.rc").read_bytes())
                        self.assertIn("system/etc/init/dsa-data-disk.rc 0 0 644 capabilities=0x0",
                                      archive.read(make_image.SYSTEM_FS_CONFIG).decode().splitlines())

    def test_nfr4_init_runs_no_program_that_only_turns_off_a_demonstration_apex(self):
        # As the base device's is: libbase's words around the one property and its value.
        demo = b"\x7fELF\0libbase.so\0ro.boot.vendor.apex.com.google.cf.disabled\0none\0"
        own = demo + b"ro.boot.vendor.apex.com.android.hardware.gnss\0"
        self.assertTrue(make_image.only_turns_off_the_demo_apex(demo))
        self.assertFalse(make_image.only_turns_off_the_demo_apex(own))
        self.assertFalse(make_image.only_turns_off_the_demo_apex(b"\x7fELF"))

        def early_init(program):
            with tempfile.TemporaryDirectory() as tmp:
                source, modified = Path(tmp) / "target-files.zip", Path(tmp) / "modified.zip"
                with zipfile.ZipFile(source, "w") as archive:
                    archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                    archive.writestr(make_image.INIT_RC, self.WAITED_17 + self.ANDROID_17_INIT_RC)
                    if program is not None:
                        archive.writestr(make_image.DEVICE_CONFIG, program)
                make_image.modify(source, modified)
                with zipfile.ZipFile(modified) as archive:
                    sections = make_image.rc_sections(archive.read(make_image.INIT_RC).decode())
            return [line for trigger, lines in sections if trigger == "on early-init" for line in lines]

        without, kept = early_init(demo), early_init(own)
        self.assertNotIn(make_image.DEVICE_CONFIG_RUN, without)
        # Nothing else goes with it, and a program that says more runs where it did.
        self.assertEqual([line for line in kept if line != make_image.DEVICE_CONFIG_RUN], without)
        self.assertLess(kept.index(make_image.DEVICE_CONFIG_RUN), kept.index("exec_start apexd-bootstrap"))
        self.assertIn(make_image.DEVICE_CONFIG_RUN, early_init(None))

        def problems(program, init_rc):
            files = {make_image.INIT_RC: init_rc.encode(), make_image.DEVICE_CONFIG: program}
            return [p for p in make_image.work_beside_problems(set(files), files.__getitem__)
                    if make_image.DEVICE_CONFIG in p]

        self.assertEqual(len(problems(demo, self.ANDROID_17_INIT_RC)), 1)
        self.assertEqual(problems(own, self.ANDROID_17_INIT_RC), [])
        self.assertEqual(problems(demo, make_image.without_demo_config(self.ANDROID_17_INIT_RC)), [])
        # The kernel command line turns the APEX off in its place.
        for with_ours in (False, True):
            words = make_image.kernel_cmdline("blkdevparts=x:1@0(misc)", hwcomposer=with_ours, camera=with_ours,
                                              keymint=with_ours).split()
            self.assertEqual(words.count("androidboot.vendor.apex.com.google.cf.disabled=none"), 1)

    def test_nfr5_no_code_of_a_module_runs_before_keymint_has_the_modules_hashes(self):
        # Android says why in init.rc: a module's code could interfere in the measurement of the modules.
        self.assertIn("wait_for_prop keystore.module_hash.sent true", make_image.MODULE_HASH)
        for android, rc in {"17": self.WAITED_17, "16": self.WAITED_16}.items():
            with self.subTest(android=android):
                made = make_image.with_work_beside(rc)
                late = next(commands for trigger, commands in make_image.rc_sections(made)
                            if trigger == "on post-fs-data")
                self.assertEqual(make_image.module_code_problems(late), [])
                moved = [command for command in late if command != make_image.MODULE_HASH]
                self.assertIn("mainline_aconfigd_init", make_image.module_code_problems(moved)[0])
                moved.insert(moved.index("start odsign"), make_image.MODULE_HASH)
                self.assertIn("mainline_aconfigd_init", make_image.module_code_problems(moved)[0])
        self.assertEqual(make_image.module_code_problems(["start odsign"]), [])

    def test_nfr4_boringssls_self_tests_hold_nothing_up_and_still_restart_a_failing_device(self):
        vendor = ("on early-init && property:ro.product.cpu.abilist64=*\n"
                  "    exec_start boringssl_self_test64_vendor\n"
                  "service boringssl_self_test64_vendor /vendor/bin/boringssl_self_test64\n"
                  "    reboot_on_failure reboot,boringssl-self-check-failed\n")
        self.assertEqual(make_image.rc_sections(make_image.with_self_tests_beside(vendor)), [
            ("on early-init && property:ro.product.cpu.abilist64=*", ["start boringssl_self_test64_vendor"]),
            # Without oneshot init would start it again for ever: exec_start used to add it.
            ("service boringssl_self_test64_vendor /vendor/bin/boringssl_self_test64",
             ["oneshot", "reboot_on_failure reboot,boringssl-self-check-failed"])])
        for name in ["SYSTEM/etc/init/hw/init.boringssl.zygote64.rc",
                     "VENDOR/etc/boringssl_self_test.zygote64.rc", "VENDOR/etc/init/boringssl_self_test.rc"]:
            self.assertTrue(make_image.SELF_TEST_RC.match(name), name)

    def test_nfr4_the_zygote_starts_beside_the_networks_programs(self):
        android_16 = self.ANDROID_17_INIT_RC.replace(
            "    trigger load-bpf-programs\n", "    trigger load-bpf-programs\n    trigger bpf-progs-loaded\n")
        loads = {"17": ["trigger load-bpf-programs"],
                 "16": ["trigger load-bpf-programs", "trigger bpf-progs-loaded"]}
        for android, init_rc in {"17": self.ANDROID_17_INIT_RC, "16": android_16}.items():
            with self.subTest(android=android):
                before = make_image.rc_sections(init_rc)
                sections = make_image.rc_sections(make_image.with_zygote_first(init_rc, True))
                late = next(commands for trigger, commands in sections if trigger == "on late-init")
                self.assertEqual(late, ["trigger late-fs", "trigger post-fs-data", "trigger dsa-before-zygote",
                                        "trigger zygote-start", *loads[android], "trigger dsa-network-programs",
                                        "trigger early-boot", "trigger boot"])
                # Everything else is as it was, and the two sections that say how far it is follow.
                same = [s for s in sections[:len(before)] if s[0] != "on late-init"]
                self.assertEqual(same, [s for s in before if s[0] != "on late-init"])
                self.assertEqual(sections[len(before):], [
                    ("on early-init", ["setprop vendor.dsa.network_programs loading"]),
                    ("on dsa-network-programs", ["setprop vendor.dsa.network_programs loaded"])])
                # A libandroid_runtime without the wait: the programs come first, as Android has it.
                late = dict(make_image.rc_sections(make_image.with_zygote_first(init_rc, False)))["on late-init"]
                self.assertEqual(late, ["trigger late-fs", "trigger post-fs-data", *loads[android],
                                        "trigger dsa-before-zygote", "trigger zygote-start",
                                        "trigger early-boot", "trigger boot"])
                once = make_image.with_zygote_first(init_rc, True)
                self.assertEqual(make_image.with_zygote_first(once, True), once)
        self.assertTrue(make_image.waits_for_network_programs(b"\0vendor.dsa.network_programs\0loading\0"))
        self.assertFalse(make_image.waits_for_network_programs(b"\0loading\0"))
        self.assertFalse(make_image.waits_for_network_programs(None))
        with self.assertRaises(ValueError):
            make_image.with_zygote_first("on late-init\n    trigger boot\n", True)

    def test_nfr5_no_zygote_starts_before_the_networks_programs_without_the_wait(self):
        policy = make_image.NETWORK_PROGRAMS_POLICY.read_bytes()
        files = {
            make_image.INIT_RC: make_image.with_zygote_first(self.ANDROID_17_INIT_RC, True).encode(),
            "SYSTEM/lib64/libandroid_runtime.so": b"\0vendor.dsa.network_programs\0",
            "SYSTEM/etc/selinux/plat_sepolicy.cil": policy,
            make_image.VENDOR_PROPERTY_CONTEXTS: make_image.update_vendor_property_contexts("").encode(),
        }
        problems = lambda changed: make_image.zygote_first_problems(list(changed), changed.__getitem__)  # noqa: E731
        self.assertEqual(problems(files), [])
        for name, data in [("SYSTEM/lib64/libandroid_runtime.so", b"published"),
                           ("SYSTEM/etc/selinux/plat_sepolicy.cil", b"(type a)"),
                           (make_image.VENDOR_PROPERTY_CONTEXTS, b"\n"),
                           (make_image.INIT_RC, files[make_image.INIT_RC].replace(
                               b"    trigger dsa-network-programs\n", b"")),
                           (make_image.INIT_RC, files[make_image.INIT_RC].replace(
                               b"    setprop vendor.dsa.network_programs loaded\n", b""))]:
            self.assertEqual(len(problems(dict(files, **{name: data}))), 1, (name, problems(dict(files, **{name: data}))))
        # The published build's order needs none of it.
        self.assertEqual(problems({make_image.INIT_RC: self.ANDROID_17_INIT_RC.encode()}), [])

    def test_fr37_widevine_is_laid_over_vendor_apex_only_when_the_host_says_it_is_installed(self):
        rc = make_image.WIDEVINE_EARLY_RC.read_text()
        sections = self._sections(rc)
        triggers = [trigger for trigger, _ in sections]
        on = make_image.WIDEVINE_TRIGGER
        images = {
            f"{on} && property:ro.boot.dsa.widevine_image=disk": "/mnt/vendor/dsa-widevine-disk/widevine.img",
            # In the host's direct-mapped mode, the image's own partition on persistent memory.
            f"{on} && property:ro.boot.dsa.widevine_image=dax": "/dev/block/by-name/dsa_widevine",
        }
        self.assertEqual({f"{on} && property:ro.boot.dsa.widevine_image={kind}": image
                          for kind, image in make_image.WIDEVINE_IMAGES.items()}, images)
        for trigger, image in images.items():
            commands = dict(sections)[trigger]
            option = "dax=always" if trigger.endswith("=dax") else "directio"
            mount = (f"mount erofs {image} /mnt/vendor/dsa-widevine ro nodev nosuid noexec "
                     f"{option},fscontext=u:object_r:dsa_widevine_fs:s0,"
                     "context=u:object_r:vendor_apex_file:s0")
            self.assertEqual([c for c in commands if c.startswith("mount erofs ")][-1], mount, trigger)
            # ueventd has only just started: the partition is waited for before it is mounted.
            partition = commands[0].split()[1]
            self.assertTrue(commands[0].startswith("wait /dev/block/by-name/"), trigger)
            self.assertIn(partition, [c.split()[2] for c in commands if c.startswith("mount erofs ")], trigger)
            # Mounted before it is laid over: init runs one trigger's actions in file order.
            self.assertLess(triggers.index(trigger), triggers.index(on), trigger)
        # The add-on disk is mounted for it at a point of its own, read only and labelled as
        # dsa-addons.rc labels it, so that script's own mount at post-fs shares the superblock.
        disk = dict(sections)[f"{on} && property:ro.boot.dsa.widevine_image=disk"]
        self.assertIn(make_image.ADDONS_MOUNT.replace("/mnt/dsa-addons", "/mnt/vendor/dsa-widevine-disk"), disk)
        # Laid over /vendor/apex at early-init, with the vendor's own beneath it.
        # The kernel mounts no erofs from a file in an overlay, so apexd is told first to use loop devices.
        self.assertEqual(dict(sections)[on], [make_image.WIDEVINE_THROUGH_LOOPS, make_image.WIDEVINE_OVERLAY])
        self.assertTrue(on.startswith("on early-init "), on)
        # Every action waits for the host's word; nothing else mounts.
        for trigger, commands in sections:
            self.assertIn("widevine=on", trigger)
        self.assertEqual(self._dropped_mount_options(rc), [])
        # dsa-widevine.rc mounts nothing: by post-fs apexd no longer activates what appears in
        # /vendor/apex. A boot after removal removes the certificates.
        late = self._sections((Path(make_image.__file__).with_name("dsa-widevine.rc")).read_text())
        self.assertFalse([c for _, commands in late for c in commands if c.startswith("mount ")])
        # The host says "off" at every boot without the module, so the removal runs beside the
        # rest of the start; the folder is there again, labelled, before class hal.
        script = make_image.rc_sections((Path(make_image.__file__).with_name("dsa-widevine.rc")).read_text())
        self.assertEqual(dict(script)[make_image.WIDEVINE_OFF_TRIGGER], make_image.WIDEVINE_RESET_START)
        self.assertEqual(dict(script)[make_image.WIDEVINE_RESET], make_image.WIDEVINE_RESET_OPTIONS)
        self.assertEqual(dict(script)["on early-boot && property:ro.boot.dsa.widevine=off"],
                         ["wait_for_prop init.svc.dsa_widevine_reset stopped",
                          "mkdir /data/vendor/mediadrm 0770 media mediadrm",
                          "restorecon_recursive /data/vendor/mediadrm"])
        self.assertFalse([c for _, commands in script for c in commands if c.startswith("exec")])

    def test_fr37_vold_leaves_widevines_mounts_alone_when_it_starts(self):
        # Image test run 47263986256 (develop 1ffe2179d, Android 17, x86_64): with the module at
        # /mnt/dsa-widevine, vold's sweep of /mnt as it started was refused four times, 5 to 10
        # seconds apart: "avc: denied { unmount } for comm="vold"
        # scontext=u:r:vold:s0 tcontext=u:object_r:dsa_widevine_fs:s0 tclass=filesystem".
        # vold starts at early-fs and force-unmounts every mount under /mnt but those under
        # /mnt/vendor, /mnt/product, /mnt/installer and /mnt/androidwritable.
        spliced = make_image.with_widevine_early(self.ANDROID_17_INIT_RC)
        early = [(t, c) for t, c in self._sections(spliced) if t.startswith("on early-init")]
        self.assertEqual(make_image.early_mounts_vold_unmounts(early), [])
        points = [c.split()[3] for _, commands in early for c in commands if c.startswith("mount erofs ")]
        self.assertEqual(sorted(set(points)), [make_image.WIDEVINE_POINT, make_image.WIDEVINE_DISK_POINT])
        for point in points:
            self.assertTrue(point.startswith("/mnt/vendor/"), point)
        # The folder vold keeps is made before anything is made in it.
        for trigger, commands in early:
            made = [c.split()[1] for c in commands if c.startswith("mkdir ")]
            if any(m.startswith("/mnt/vendor/") for m in made):
                self.assertEqual(made[0], "/mnt/vendor", trigger)
        # What run 47263986256 booted is found, and so is the disk mounted beside it.
        old = spliced.replace("/mnt/vendor/dsa-widevine", "/mnt/dsa-widevine")
        old_early = [(t, c) for t, c in self._sections(old) if t.startswith("on early-init")]
        found = make_image.early_mounts_vold_unmounts(old_early)
        self.assertTrue(any(" /mnt/dsa-widevine is mounted" in p for p in found), found)
        self.assertTrue(any(" /mnt/dsa-widevine-disk is mounted" in p for p in found), found)
        widevine_rc = (Path(make_image.__file__).with_name("dsa-widevine.rc")).read_bytes()
        files = {make_image.WIDEVINE_RC: widevine_rc, make_image.INIT_RC: old.encode()}
        self.assertTrue(any("vold force-unmounts" in p
                            for p in make_image.widevine_problems(list(files), files.__getitem__)))
        # init may make the folders under /mnt/vendor and mount on them.
        policy = (Path(make_image.__file__).with_name("sepolicy") / "widevine.cil").read_text()
        granted = self._allowed(policy)
        for permission in ("create", "add_name", "write", "search", "mounton"):
            self.assertIn(("init", "mnt_vendor_file", "dir", permission), granted)

    def test_fr37_widevine_is_laid_over_vendor_apex_before_apexd_bootstrap_activates_the_apexes(self):
        # On the owner's PC (0.2.4-dev.15, image dev.14, Android 17) dsa-widevine.rc laid the
        # module over /vendor/apex at post-fs. apexd-bootstrap had activated "62 packages" at
        # early-init; apexd at post-fs-data found the module ("Found pre-installed APEX
        # /vendor/apex/com.google.android.widevine.apex") but only restored the mounts it found,
        # so the module was never in /apex/apex-info-list.xml and dumpsys -l listed only
        # android.hardware.drm.IDrmFactory/clearkey.
        spliced = make_image.with_widevine_early(self.ANDROID_17_INIT_RC)
        sections = self._sections(spliced)
        early = [(t, c) for t, c in sections if t.startswith("on early-init")]
        commands = [c for _, cs in early for c in cs]
        # In the order init runs them: ueventd first, then the module, then apexd-bootstrap.
        overlay = commands.index(make_image.WIDEVINE_OVERLAY)
        self.assertLess(commands.index("start ueventd"), overlay)
        self.assertLess(commands.index("restorecon /metadata"), overlay)
        self.assertLess(overlay, commands.index(make_image.APEXD_BOOTSTRAP))
        self.assertLess(commands.index(make_image.APEXD_BOOTSTRAP), commands.index("perform_apex_config"))
        # The split keeps every line of the original, in its order, and adds only the fragment.
        fragment = make_image.WIDEVINE_EARLY_RC.read_text()
        original = [line for line in self.ANDROID_17_INIT_RC.splitlines() if line.strip()]
        kept = [line for line in spliced.splitlines() if line.strip() and line not in fragment.splitlines()]
        self.assertEqual([line for line in kept if line != "on early-init"],
                         [line for line in original if line != "on early-init"])
        self.assertEqual(kept.count("on early-init"), 2)
        # The comment on apexd-bootstrap stays with it.
        lines = spliced.splitlines()
        at = lines.index("    " + make_image.APEXD_BOOTSTRAP)
        self.assertEqual(lines[at - 4], "on early-init")
        # Splicing twice changes nothing.
        self.assertEqual(make_image.with_widevine_early(spliced), spliced)
        # An init.rc without apexd-bootstrap in its early-init is refused rather than shipped
        # without Widevine.
        with self.assertRaises(ValueError):
            make_image.with_widevine_early(self.ANDROID_17_INIT_RC.replace("exec_start apexd-bootstrap", ""))
        with self.assertRaises(ValueError):
            make_image.with_widevine_early("on post-fs-data\n    exec_start apexd-bootstrap\n")
        # The checker finds the module before apexd-bootstrap only in the spliced file.
        widevine_rc = (Path(make_image.__file__).with_name("dsa-widevine.rc")).read_bytes()
        files = {make_image.WIDEVINE_RC: widevine_rc, make_image.INIT_RC: spliced.encode()}
        self.assertEqual(make_image.widevine_problems(list(files), files.__getitem__), [])
        before = dict(files, **{make_image.INIT_RC: self.ANDROID_17_INIT_RC.encode()})
        self.assertTrue(any("before apexd-bootstrap" in p
                            for p in make_image.widevine_problems(list(before), before.__getitem__)))
        from_files = dict(files, **{make_image.INIT_RC: spliced.replace(
            f"    {make_image.WIDEVINE_THROUGH_LOOPS}\n", "").encode()})
        self.assertTrue(any("use loop devices" in p
                            for p in make_image.widevine_problems(list(from_files), from_files.__getitem__)))
        # What dev.14 had: the fragment's actions at post-fs, after apexd-bootstrap.
        old = self.ANDROID_17_INIT_RC + "\n" + fragment.replace("on early-init", "on post-fs")
        late = dict(files, **{make_image.INIT_RC: old.encode()})
        self.assertTrue(make_image.widevine_problems(list(late), late.__getitem__))
        after = self.ANDROID_17_INIT_RC.replace("    perform_apex_config\n", "    perform_apex_config\n" + "\n".join(
            "    " + c for c in [make_image.WIDEVINE_OVERLAY]) + "\n")
        after = dict(files, **{make_image.INIT_RC: after.encode()})
        self.assertTrue(make_image.widevine_problems(list(after), after.__getitem__))
        mounting = dict(files, **{make_image.WIDEVINE_RC: widevine_rc + (
            "\non post-fs && property:ro.boot.dsa.widevine=on\n    " + make_image.WIDEVINE_OVERLAY + "\n").encode()})
        self.assertTrue(any("after apexd-bootstrap" in p
                            for p in make_image.widevine_problems(list(mounting), mounting.__getitem__)))

    def test_fr37_the_image_splices_widevine_into_init_rc(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            init_rc = archive.read(make_image.INIT_RC).decode()
        self.assertEqual(init_rc, make_image.with_zygote_first(make_image.with_work_beside(
            make_image.with_self_tests_beside(make_image.with_widevine_early(self.ANDROID_17_INIT_RC))), False))
        self.assertIn(make_image.WIDEVINE_OVERLAY, init_rc)

    def test_fr37_the_image_carries_widevines_policy_ahead_of_any_install(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            self.assertEqual(archive.read(make_image.WIDEVINE_RC).decode(),
                             (Path(make_image.__file__).with_name("dsa-widevine.rc")).read_text())
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            config = archive.read("META/filesystem_config.txt").decode()
            services = archive.read(make_image.VENDOR_SERVICE_CONTEXTS).decode()
            contexts = archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode()
            files = {name: archive.read(name) for name in archive.namelist()}
        self.assertEqual(self._context_mount_problems("dsa-widevine-early.rc", policy), [])
        for point, fs, files_type in self._erofs_mounts(make_image.WIDEVINE_EARLY_RC.read_text()):
            if point == "/mnt/vendor/dsa-widevine-disk":
                # The add-on disk, labelled as dsa-addons.rc labels it.
                self.assertEqual((fs, files_type), ("dsa_addons_fs", "system_file"), point)
            else:
                self.assertEqual((fs, files_type), ("dsa_widevine_fs", "vendor_apex_file"), point)
        for rule in make_image.WIDEVINE_FS_CONFIG:
            self.assertIn(rule, config)
        # This build's vendor policy has no Widevine types, so the image declares them, and labels
        # the service and the certificate folder.
        for name in make_image.WIDEVINE_HAL_TYPES:
            self.assertIn(f"(type {name})", policy)
        self.assertIn(make_image.WIDEVINE_SERVICE_CONTEXT, services.splitlines())
        self.assertIn("/data/vendor/mediadrm(/.*)?  u:object_r:mediadrm_vendor_data_file:s0",
                      contexts.splitlines())
        self.assertIn("(allow init dsa_widevine_fs (filesystem (mount relabelfrom relabelto)))", policy)
        self.assertIn("(allow init vendor_apex_file (dir (mounton search read open getattr)))", policy)
        self.assertEqual(make_image.widevine_problems(list(files), files.__getitem__), [])
        # An image without the script, whose init.rc lays nothing over /vendor/apex, or whose
        # vendor_service_contexts does not label the service, is refused.
        gone = {n: d for n, d in files.items() if n != make_image.WIDEVINE_RC}
        self.assertIn("is missing", make_image.widevine_problems(list(gone), gone.__getitem__)[0])
        unspliced = dict(files, **{make_image.INIT_RC: self.ANDROID_17_INIT_RC.encode()})
        self.assertTrue(make_image.widevine_problems(list(unspliced), unspliced.__getitem__))
        no_init = {n: d for n, d in files.items() if n != make_image.INIT_RC}
        self.assertTrue(make_image.widevine_problems(list(no_init), no_init.__getitem__))
        unlabelled = dict(files, **{make_image.VENDOR_SERVICE_CONTEXTS: b""})
        self.assertTrue(any("vendor_service_contexts" in p
                            for p in make_image.widevine_problems(list(unlabelled), unlabelled.__getitem__)))

    def test_fr37_a_vendor_policy_with_widevines_types_keeps_its_own(self):
        cuttlefish = "(type hal_drm_widevine)\n(type hal_drm_widevine_exec)\n(type mediadrm_vendor_data_file)\n"
        self.assertFalse(make_image.needs_widevine_hal_policy(cuttlefish))
        self.assertTrue(make_image.needs_widevine_hal_policy("(type hal_drm_widevine)\n"))
        self.assertTrue(make_image.needs_widevine_hal_policy(None))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("VENDOR/etc/selinux/vendor_sepolicy.cil", cuttlefish)
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("META/filesystem_config.txt", "system/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("PRODUCT/etc/build.prop", "ro.product.product.name=dsa\n")
                archive.writestr(make_image.INIT_RC, self.ANDROID_17_INIT_RC)
                # A vendor that labels other services but not Widevine's, as Cuttlefish's may.
                archive.writestr(make_image.VENDOR_SERVICE_CONTEXTS,
                                 "android.hardware.drm.IDrmFactory/clearkey u:object_r:hal_drm_service:s0\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                files = {name: archive.read(name) for name in archive.namelist()}
        # Declared once, in the vendor's policy: a second declaration would not compile.
        for name in make_image.WIDEVINE_HAL_TYPES:
            self.assertNotIn(f"(type {name})", policy)
        self.assertIn("(type dsa_widevine_fs)", policy)
        # The service is labelled all the same, once: servicemanager refuses a name it cannot
        # label, so the HAL would never register.
        services = files[make_image.VENDOR_SERVICE_CONTEXTS].decode().splitlines()
        self.assertEqual(services.count(make_image.WIDEVINE_SERVICE_CONTEXT), 1)
        self.assertIn("android.hardware.drm.IDrmFactory/clearkey u:object_r:hal_drm_service:s0", services)
        config = files["META/vendor_filesystem_config.txt"].decode()
        self.assertIn("vendor/etc/selinux/vendor_service_contexts 0 0 644 capabilities=0x0", config)
        self.assertEqual(make_image.widevine_problems(list(files), files.__getitem__), [])
        twice = dict(files, **{"SYSTEM/etc/selinux/plat_sepolicy.cil": (policy + cuttlefish).encode()})
        self.assertTrue(any("declared twice" in p for p in
                            make_image.widevine_problems(list(twice), twice.__getitem__)))

    def test_fr32_the_addon_disk_is_mounted_read_only_before_the_images_on_it(self):
        rc = (Path(make_image.__file__).with_name("dsa-addons.rc")).read_text()
        sections = self._sections(rc)
        self.assertEqual([trigger for trigger, _ in sections], [make_image.ADDONS_TRIGGER])
        commands = sections[0][1]
        self.assertEqual([c for c in commands if c.startswith("mount ")], [make_image.ADDONS_MOUNT])
        self.assertIn("mkdir /mnt/dsa-addons 0755 root root", commands)
        self.assertLess(commands.index("mkdir /mnt/dsa-addons 0755 root root"),
                        commands.index(make_image.ADDONS_MOUNT))
        # Read only, nothing on it runs or is a device, and labelled as system files, which init
        # reads as it mounts each image from its file.
        words = make_image.ADDONS_MOUNT.split()
        for flag in ["ro", "nodev", "nosuid", "noexec"]:
            self.assertIn(flag, words)
        self.assertEqual(self._dropped_mount_options(rc), [])
        self.assertEqual(self._erofs_mounts(rc), [("/mnt/dsa-addons", "dsa_addons_fs", "system_file")])
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            self.assertEqual(archive.read(make_image.ADDONS_RC).decode(), rc)
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            config = archive.read("META/filesystem_config.txt").decode()
            files = {name: archive.read(name) for name in archive.namelist()}
        self.assertEqual(self._context_mount_problems("dsa-addons.rc", policy), [])
        for rule in make_image.ADDONS_FS_CONFIG:
            self.assertIn(rule, config)
        self.assertEqual(make_image.addon_disk_problems(list(files), files.__getitem__), [])
        # An image without the script, one that mounts the disk without waiting for the host, or
        # whose Google apps still come only from /data, is refused.
        gone = {n: d for n, d in files.items() if n != make_image.ADDONS_RC}
        self.assertIn("is missing", make_image.addon_disk_problems(list(gone), gone.__getitem__)[0])
        early = dict(files, **{make_image.ADDONS_RC: ("on early-init\n    " + make_image.ADDONS_MOUNT + "\n").encode()})
        self.assertEqual(len(make_image.addon_disk_problems(list(early), early.__getitem__)), 1)
        writable = dict(files, **{make_image.ADDONS_RC: rc.replace(" ro nodev", " rw nodev").encode()})
        self.assertEqual(len(make_image.addon_disk_problems(list(writable), writable.__getitem__)), 1)
        old_gapps = files[make_image.GAPPS_RC].decode().replace("/mnt/dsa-addons/gapps.img", "/data/x.img")
        old = dict(files, **{make_image.GAPPS_RC: old_gapps.encode()})
        problems = make_image.addon_disk_problems(list(old), old.__getitem__)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("dsa-gapps.rc never mounts /mnt/dsa-addons/gapps.img", problems[0])

    def test_fr32_x86_64_stays_the_first_abi_when_arm_translation_is_on(self):
        on = (Path(make_image.__file__).with_name("arm-translation-on.prop")).read_text().splitlines()
        abilists = [line.split("=", 1)[1] for line in on if ".cpu.abilist" in line.split("=", 1)[0]]
        self.assertTrue(abilists)
        for abilist in abilists:
            self.assertEqual(abilist.split(",")[0], "x86_64", abilist)

    def test_fr32_check_image_rejects_an_image_that_lays_the_google_apps_over_by_itself(self):
        check_script = Path(__file__).with_name("check-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_dir = root / "image"
            img_dir.mkdir()
            keys_dir = root / "keys"
            keys_dir.mkdir()
            (img_dir / "image.json").write_text(json.dumps({"files": {}, "kernel_cmdline": ""}))
            (img_dir / "initrd.img").write_bytes(gzip.compress(b""))
            gapps_rc = (Path(make_image.__file__).with_name("dsa-gapps.rc")).read_text()
            outputs = []
            for case in ["missing", "always", "arm-first", "good"]:
                with zipfile.ZipFile(img_dir / "signed-target_files.zip", "w") as archive:
                    archive.writestr("META/apkcerts.txt", "")
                    archive.writestr("SYSTEM/build.prop", "ro.debuggable=0\n")
                    abilist = "arm64-v8a,x86_64" if case == "arm-first" else "x86_64,arm64-v8a"
                    archive.writestr("SYSTEM/etc/dsa/arm-translation-on.prop",
                                     f"ro.product.cpu.abilist={abilist}\n")
                    if case == "missing":
                        archive.writestr("PRODUCT/etc/build.prop", "ro.product.product.name=dsa\n")
                    else:
                        rc = gapps_rc if case != "always" else "on post-fs-data\n    mount overlay overlay /product ro\n"
                        archive.writestr("SYSTEM/etc/init/dsa-gapps.rc", rc)
                        # The "always" image also has 0.2.0's "on" file, which enforced the
                        # allowlist.
                        on = ("ro.oem.build.fingerprint=x\n" if case == "always"
                              else (Path(make_image.__file__).with_name("gapps-on.prop")).read_text())
                        archive.writestr("SYSTEM/etc/dsa/gapps-on.prop", on)
                        archive.writestr("SYSTEM/etc/dsa/gapps-microg.prop", on)
                        archive.writestr("SYSTEM/etc/dsa/gapps-off.prop", "# nothing\n")
                        archive.writestr("PRODUCT/etc/build.prop",
                                         make_image.add_arm_translation_import(make_image.add_gapps_import("")))
                outputs.append(subprocess.run(
                    [sys.executable, str(check_script), str(img_dir), str(keys_dir)],
                    capture_output=True, text=True,
                ).stdout)
        missing, always, arm_first, good = outputs
        for problem in ["dsa-gapps.rc is missing", "does not import the Google Play properties"]:
            self.assertIn(problem, missing)
            self.assertNotIn(problem, good)
        self.assertIn("without waiting for the host", always)
        self.assertNotIn("without waiting for the host", good)
        self.assertIn("stops Android at every boot", always)
        self.assertNotIn("stops Android at every boot", good)
        self.assertIn("x86_64 is not the ABI apps are installed for first", arm_first)
        self.assertNotIn("x86_64 is not the ABI apps are installed for first", good)


# What `cmd package art dump` prints for an updated Google Play services (Android 17), with the
# filter and reason of its base APK left to fill in.
ART_DUMP = """[{package}]
  path: /data/app/~~tRmniAnGjxf1d7FhqhzuvQ==/{package}-JblIlLyjElnBue39spDegw==/base.apk
    x86_64: [status={status}] [reason={reason}] [primary-abi]
      [location is /data/app/~~tRmniAnGjxf1d7FhqhzuvQ==/{package}-JblIlLyjElnBue39spDegw==/oat/x86_64/base.odex]
    used by other apps: [com.google.android.youtube (isa=x86_64)]
  path: /data/app/~~tRmniAnGjxf1d7FhqhzuvQ==/{package}-JblIlLyjElnBue39spDegw==/split_AdsDynamite_installtime.apk
    x86_64: [status=verify] [reason=vdex-dm] [primary-abi]
      [location is primary.vdex mapped directly in memory]
"""


class GoogleAppsCompileTests(unittest.TestCase):
    """Google Play services and the Play Store compiled again without an app image, which each
    of their processes loaded into memory of its own: 25-30 MiB each for
    com.google.android.gms and com.google.android.gms.unstable on a PC."""

    RC = Path(__file__).with_name("dsa-gapps.rc")
    SCRIPT = Path(__file__).with_name("gapps-compile.sh")

    @staticmethod
    def _sections(rc):
        """Each action and service of an init script: its first line and its command lines."""
        sections = []
        for line in rc.splitlines():
            if line.startswith(("on ", "service ")):
                sections.append((line, []))
            elif line.strip() and not line.lstrip().startswith("#") and sections:
                sections[-1][1].append(line.strip())
        return sections

    def test_nfr2_init_runs_the_compile_as_the_shell_with_the_app_image_format_cleared(self):
        sections = dict(self._sections(self.RC.read_text()))
        service = sections["service dsa_gapps_compile /system/bin/sh /system/etc/dsa/gapps-compile.sh"]
        self.assertIn("user shell", service)
        self.assertIn("seclabel u:r:shell:s0", service)
        self.assertIn("oneshot", service)
        self.assertIn("disabled", service)
        clear_and_start = ['setprop dalvik.vm.appimageformat ""', "start dsa_gapps_compile"]
        # At each boot with the Google apps, and whenever the agent asks.
        self.assertEqual(sections["on property:sys.boot_completed=1 && property:ro.boot.dsa.gapps=*"],
                         clear_and_start)
        self.assertEqual(sections[f"on property:{make_image.GAPPS_COMPILE_PROPERTY}=* && property:ro.boot.dsa.gapps=*"],
                         clear_and_start)
        # The build's format is kept before the first compile and put back after every one, with
        # the image's own format should the keeping have failed.
        self.assertIn(f"setprop {make_image.GAPPS_IMAGE_FORMAT_PROPERTY} ${{dalvik.vm.appimageformat}}",
                      [command for line, commands in self._sections(self.RC.read_text())
                       if line == "on post-fs-data && property:ro.boot.dsa.gapps=*" for command in commands])
        self.assertEqual(sections["on property:init.svc.dsa_gapps_compile=stopped"],
                         [f"setprop dalvik.vm.appimageformat ${{{make_image.GAPPS_IMAGE_FORMAT_PROPERTY}:-lz4}}"])

    def test_nfr2_the_image_carries_the_script_its_properties_and_its_policy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("META/filesystem_config.txt", "system/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("PRODUCT/etc/build.prop", "ro.product.product.name=dsa\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(archive.read(make_image.GAPPS_COMPILE_SCRIPT), self.SCRIPT.read_bytes())
                config = archive.read("META/filesystem_config.txt").decode()
                contexts = archive.read(make_image.VENDOR_PROPERTY_CONTEXTS).decode().splitlines()
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
        self.assertIn("system/etc/dsa/gapps-compile.sh 0 0 644 capabilities=0x0", config)
        self.assertIn("vendor.dsa.gapps.compile u:object_r:dsa_gapps_compile_prop:s0 exact string", contexts)
        self.assertIn("vendor.dsa.gapps.appimageformat u:object_r:dsa_gapps_compile_prop:s0 exact string", contexts)
        # The agent asks; nothing else but init sets the property, and the script reads it.
        setters = set(re.findall(r"\(allow (\S+) dsa_gapps_compile_prop \(property_service \(set\)\)\)", policy))
        self.assertEqual(setters, {"platform_app"})
        self.assertIn("(allow shell dsa_gapps_compile_prop (file (read open getattr map)))", policy)

    def _run_script(self, packages, request_changes=0):
        """Runs gapps-compile.sh with a fake `cmd`, `getprop` and `log`. `packages` maps each
        package to its base APK's (filter, reason), or None when it is not installed. Returns
        the compile commands it ran and what it logged."""
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        root = Path(folder.name)
        bin_dir = root / "bin"
        bin_dir.mkdir()
        state = root / "state"
        state.mkdir()
        for package, status in packages.items():
            if status is not None:
                (state / package).write_text(ART_DUMP.format(package=package, status=status[0], reason=status[1]))
        (state / "request").write_text("1")
        (state / "changes").write_text(str(request_changes))
        dump = ART_DUMP.replace("{status}", "speed-profile").replace("{reason}", "cmdline")
        (state / "compiled-dump").write_text(dump)
        scripts = {
            # The package manager: ART's dump of a package, and a compile, which ART records with
            # the reason "cmdline".
            "cmd": f"""#!/bin/sh
s={state}
if [ "$1 $2 $3" = "package art dump" ]; then cat "$s/$4" 2>/dev/null; exit 0; fi
if [ "$1 $2" = "package compile" ]; then
    echo "$*" >> "$s/compiles"
    for last; do :; done
    sed "s/{{package}}/$last/g" "$s/compiled-dump" > "$s/$last"
    exit 0
fi
exit 1
""",
            # The request property, which changes `changes` times while the script runs.
            "getprop": f"""#!/bin/sh
s={state}
n=$(cat "$s/request")
c=$(cat "$s/changes")
if [ "$c" -gt 0 ] && [ -f "$s/compiles" ]; then echo $((n + 1)) > "$s/request"; echo $((c - 1)) > "$s/changes"; fi
cat "$s/request"
""",
            "log": f"""#!/bin/sh
echo "$*" >> {state}/log
""",
        }
        for name, text in scripts.items():
            (bin_dir / name).write_text(text)
            (bin_dir / name).chmod(0o755)
        env = {"PATH": f"{bin_dir}:/usr/bin:/bin"}
        subprocess.run(["sh", str(self.SCRIPT)], env=env, check=True, timeout=30)
        compiles = (state / "compiles").read_text().splitlines() if (state / "compiles").exists() else []
        log = (state / "log").read_text() if (state / "log").exists() else ""
        return compiles, log

    @unittest.skipUnless(sys.platform.startswith("linux"), "runs the script with a POSIX sh")
    def test_nfr2_a_package_compiled_with_an_app_image_is_compiled_again_and_only_once(self):
        compiles, log = self._run_script({
            "com.google.android.gms": ("speed-profile", "install-dm"),
            "com.android.vending": ("speed-profile", "bg-dexopt"),
        })
        self.assertEqual(compiles, [
            "package compile -m speed-profile -p PRIORITY_BACKGROUND -f com.google.android.gms",
            "package compile -m speed-profile -p PRIORITY_BACKGROUND -f com.android.vending",
        ])
        self.assertIn("compiled com.google.android.gms without an app image: speed-profile cmdline", log)
        self.assertIn("checked com.google.android.gms com.android.vending", log)

    @unittest.skipUnless(sys.platform.startswith("linux"), "runs the script with a POSIX sh")
    def test_nfr1_a_package_an_earlier_version_compiled_with_speed_goes_back_without_an_app_image(self):
        compiles, _ = self._run_script({"com.android.vending": ("speed", "cmdline")})
        self.assertEqual(compiles, ["package compile -m speed-profile -p PRIORITY_BACKGROUND -f com.android.vending"])

    @unittest.skipUnless(sys.platform.startswith("linux"), "runs the script with a POSIX sh")
    def test_nfr2_a_package_without_an_app_image_is_left_alone(self):
        # Its own earlier compile, a compile without a profile, and Google Play not installed.
        for packages in [
            {"com.google.android.gms": ("speed-profile", "cmdline")},
            {"com.google.android.gms": ("verify", "boot-after-ota"), "com.android.vending": ("verify", "install")},
            {"com.google.android.gms": None, "com.android.vending": None},
        ]:
            compiles, log = self._run_script(packages)
            self.assertEqual(compiles, [], packages)
            self.assertIn("checked", log)

    @unittest.skipUnless(sys.platform.startswith("linux"), "runs the script with a POSIX sh")
    def test_nfr2_a_request_that_comes_while_the_script_runs_is_not_lost(self):
        # The agent asks again while the first compile runs: the script looks once more, and
        # finds both packages already compiled by it.
        compiles, log = self._run_script({"com.google.android.gms": ("speed-profile", "install")},
                                         request_changes=1)
        self.assertEqual(len(compiles), 1)
        self.assertEqual(log.count("checked"), 1)


class AppMemoryTests(unittest.TestCase):
    """The way back for the apps an earlier version compiled with speed, which init runs as the
    shell (dsa-app-memory.rc)."""

    RC = Path(__file__).with_name("dsa-app-memory.rc")
    COMPILE = Path(__file__).with_name("app-compile.sh")

    def test_nfr1_init_runs_the_way_back_from_speed_as_the_shell_when_the_agent_asks(self):
        sections = dict(GoogleAppsCompileTests._sections(self.RC.read_text()))
        commands = sections["service dsa_app_compile /system/bin/sh /system/etc/dsa/app-compile.sh"]
        # The compile takes nothing from the user's work.
        for line in ["user shell", "seclabel u:r:shell:s0", "priority 19", "ioprio idle 7", "oneshot", "disabled"]:
            self.assertIn(line, commands)
        self.assertEqual(sections["on property:vendor.dsa.app.compile=*"], ["start dsa_app_compile"])

    def test_nfr1_nothing_in_the_image_compiles_an_app_with_speed_at_run_time(self):
        # Android's own way stands: the install's and the background job's speed-profile.
        here = Path(__file__).parent
        for source in sorted([*here.glob("*.rc"), *here.glob("*.sh")]):
            self.assertIsNone(re.search(r"compile\b.*-m\s*(speed|everything)(\s|$)", source.read_text()), source.name)

    def test_nfr1_the_image_carries_the_scripts_their_properties_and_their_policy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
                archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                archive.writestr("META/filesystem_config.txt", "system/bin/sh 0 2000 755 capabilities=0x0\n")
            modified = root / "modified.zip"
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(archive.read(make_image.APP_MEMORY_RC), self.RC.read_bytes())
                self.assertEqual(archive.read(make_image.APP_COMPILE_SCRIPT), self.COMPILE.read_bytes())
                config = archive.read("META/filesystem_config.txt").decode()
                contexts = archive.read(make_image.VENDOR_PROPERTY_CONTEXTS).decode().splitlines()
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
        for line in make_image.APP_MEMORY_FS_CONFIG:
            self.assertIn(line, config)
        for name in make_image.APP_MEMORY_PROPERTIES:
            self.assertIn(f"{name} u:object_r:dsa_app_memory_prop:s0 exact string", contexts)
        # The agent asks; no other domain but the script's sets it.
        setters = set(re.findall(r"\(allow (\S+) dsa_app_memory_prop \(property_service \(set\)\)\)", policy))
        self.assertEqual(setters, {"platform_app", "shell"})
        self.assertIn("(allow platform_app dsa_app_memory_prop (file (read open getattr map)))", policy)

    def _run(self, script, request, tools):
        """Runs `script` with the request property set to `request`, fake `getprop`, `setprop`
        and `log`, and `tools` (name to shell text, with {s} the state folder). Returns the
        state folder, which holds every property as prop.<name>, the log and the calls."""
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        root = Path(folder.name)
        bin_dir = root / "bin"
        bin_dir.mkdir()
        state = root / "state"
        state.mkdir()
        (state / "prop.vendor.dsa.app.compile").write_text(request)
        scripts = {
            "getprop": f'#!/bin/sh\ncat "{state}/prop.$1" 2>/dev/null\n',
            "setprop": f'#!/bin/sh\nprintf %s "$2" > "{state}/prop.$1"\n',
            "log": f'#!/bin/sh\necho "$*" >> "{state}/log"\n',
            **{tool: text.replace("{s}", str(state)) for tool, text in tools.items()},
        }
        for tool, text in scripts.items():
            (bin_dir / tool).write_text(text)
            (bin_dir / tool).chmod(0o755)
        subprocess.run(["sh", str(script)], env={"PATH": f"{bin_dir}:/usr/bin:/bin"}, check=True, timeout=30)
        return state

    @staticmethod
    def _package_manager(status, after=("speed-profile", "cmdline"), then=None):
        """The package manager, whose ART dump gives `status` (filter, reason) or nothing, and
        `after` once the package was compiled; and the activity manager, whose broadcast is the
        agent's turn: it asks for `then` at the first one."""
        def dump(status):
            return "" if status is None else ART_DUMP.format(
                package="com.spotify.music", status=status[0], reason=status[1])
        following = (f'[ -f "$s/told" ] || printf %s {then} > "$s/prop.vendor.dsa.app.compile"; touch "$s/told"'
                     if then else ":")
        return {"cmd": f"""#!/bin/sh
s={{s}}
if [ "$1 $2 $3" = "package art dump" ]; then
    if [ -f "$s/compiled-$4" ]; then
        cat <<'EOF'
{dump(after)}EOF
    else
        cat <<'EOF'
{dump(status)}EOF
    fi
    exit 0
fi
echo "$*" >> "$s/calls"
if [ "$1 $2" = "package compile" ]; then for last; do :; done; touch "$s/compiled-$last"; exit 0; fi
if [ "$1 $2" = "activity broadcast" ]; then {following}; exit 0; fi
exit 1
"""}

    @staticmethod
    def _answer(package, result):
        return ("activity broadcast --user 0 -a io.github.thisisthepy.dsa.agent.SPEED_UNDO_ANSWER "
                f"-p io.github.thisisthepy.dsa.agent --es package {package} --es result {result}")

    @unittest.skipUnless(sys.platform.startswith("linux"), "runs the script with a POSIX sh")
    def test_nfr1_only_an_app_compiled_with_speed_from_a_shell_goes_back_to_speed_profile(self):
        package = "com.spotify.music"
        compile_call = f"package compile -m speed-profile -p PRIORITY_BACKGROUND -f {package}"
        for status, after, compiles, result in [
            (("speed", "cmdline"), ("speed-profile", "cmdline"), True, "lowered"),
            # No profile: what the install would have given, which ART raises later.
            (("speed", "cmdline"), ("verify", "cmdline"), True, "lowered"),
            # The compile failed, and the code is still speed's.
            (("speed", "cmdline"), ("speed", "cmdline"), True, "failed"),
            # Compiled otherwise since, by an update, the image or the background job.
            (("speed", "prebuilt"), None, False, "kept"),
            (("speed-profile", "install-dm"), None, False, "kept"),
            (("speed-profile", "cmdline"), None, False, "kept"),
            (("verify", "vdex"), None, False, "kept"),
            # The package manager knows no such package.
            (None, None, False, "failed"),
        ]:
            state = self._run(self.COMPILE, package, self._package_manager(status, after))
            self.assertEqual((state / "calls").read_text().splitlines(),
                             ([compile_call] if compiles else []) + [self._answer(package, result)], (status, after))
        state = self._run(self.COMPILE, "com.x;reboot", self._package_manager(("speed", "cmdline")))
        self.assertEqual((state / "calls").read_text().splitlines(), [self._answer("com.x;reboot", "failed")])

    @unittest.skipUnless(sys.platform.startswith("linux"), "runs the script with a POSIX sh")
    def test_nfr1_the_app_the_agent_asks_for_at_an_answer_goes_back_in_the_same_run(self):
        state = self._run(self.COMPILE, "com.spotify.music",
                          self._package_manager(("speed", "cmdline"), then="org.example.notes"))
        self.assertEqual((state / "calls").read_text().splitlines(), [
            "package compile -m speed-profile -p PRIORITY_BACKGROUND -f com.spotify.music",
            self._answer("com.spotify.music", "lowered"),
            "package compile -m speed-profile -p PRIORITY_BACKGROUND -f org.example.notes",
            self._answer("org.example.notes", "lowered"),
        ])


class DefaultArmTranslationTests(unittest.TestCase):
    """The default translator an x86_64 image's release carries (the Translator build's
    Digitalis package), and that an arm64 image never carries one."""

    @staticmethod
    def _package(root, **changes):
        package = Path(root) / "package"
        package.mkdir(exist_ok=True)
        description = {"name": "Digitalis", "version": "17-abefbe2b1600", "library": "libberberis_arm64.so",
                       "abis": ["arm64-v8a"], "license": "Apache-2.0", **changes}
        (package / "arm-translation.json").write_text(json.dumps(description))
        image = bytearray(4096)
        image[1024:1028] = (0xE0F5E1E2).to_bytes(4, "little")
        (package / "system.img").write_bytes(bytes(image))
        return package

    def test_fr25_the_x86_64_release_carries_the_default_package_that_image_json_describes(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "image"
            out.mkdir()
            entry = make_image.default_arm_translation(self._package(tmp), "x86_64", out)
            self.assertEqual(entry["file"], "arm-translation.zip")
            self.assertEqual((entry["name"], entry["version"], entry["abis"], entry["license"]),
                             ("Digitalis", "17-abefbe2b1600", ["arm64-v8a"], "Apache-2.0"))
            with zipfile.ZipFile(out / "arm-translation.zip") as z:
                self.assertEqual(sorted(z.namelist()), ["arm-translation.json", "system.img"])
            self.assertEqual(entry["system_image"], "/system/etc/dsa/arm-translation/default.img")
            self.assertEqual(entry["system_image_sha256"],
                             hashlib.sha256((Path(tmp) / "package/system.img").read_bytes()).hexdigest())
            manifest = {"arch": "x86_64", "files": {}, "arm_translation": entry}
            self.assertEqual(make_image.check_default_arm_translation(manifest, out), [])
            # The host uses only a default package image.json says is in the system partition.
            elsewhere = dict(entry, system_image="/data/default.img")
            self.assertTrue(make_image.check_default_arm_translation(
                {"arch": "x86_64", "files": {}, "arm_translation": elsewhere}, out))
            # The zip is what install takes, so a changed one is caught before it is published.
            with zipfile.ZipFile(out / "arm-translation.zip", "a") as z:
                z.writestr("extra", "x")
            self.assertTrue(make_image.check_default_arm_translation(manifest, out))

    def test_fr25_an_arm64_image_never_takes_or_carries_a_translator(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "image"
            out.mkdir()
            with self.assertRaises(SystemExit):
                make_image.default_arm_translation(self._package(tmp), "arm64", out)
            self.assertFalse((out / "arm-translation.zip").exists())
            self.assertEqual(make_image.check_default_arm_translation({"arch": "arm64", "files": {}}, out), [])
            entry = {"file": "arm-translation.zip", "name": "Digitalis"}
            self.assertTrue(make_image.check_default_arm_translation(
                {"arch": "arm64", "files": {}, "arm_translation": entry}, out))
            (out / "arm-translation.zip").write_bytes(b"PK")
            self.assertTrue(make_image.check_default_arm_translation({"arch": "arm64", "files": {}}, out))

    def test_fr25_make_image_refuses_a_translator_for_an_arm64_image_before_making_it(self):
        script = Path(__file__).with_name("make-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            result = subprocess.run(
                [sys.executable, str(script), "--major", "17", "--arch", "arm64", "--keys", tmp,
                 "--inputs", tmp, "--out", tmp, "--arm-translation", str(self._package(tmp))],
                capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("takes no ARM translation package", result.stderr)
            self.assertFalse(any(Path(tmp).glob("17.*")), "nothing is made for the arm64 image")

    def test_fr5_an_image_without_the_patched_framework_is_made_only_when_asked_for(self):
        # An image made without --framework once booted with the published one, and the clicks in
        # its windows landed beside the pointer.
        script = Path(__file__).with_name("make-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            keys, inputs, out = (Path(tmp) / name for name in ("keys", "inputs", "out"))

            def make(*args):
                return subprocess.run(
                    [sys.executable, str(script), "--major", "17", "--arch", "x86_64", "--keys", str(keys),
                     "--inputs", str(inputs), "--out", str(out), *args], capture_output=True, text=True)

            result = make()
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("--framework is required", result.stderr)
            self.assertFalse(out.exists(), "nothing is made without the framework")
            result = make("--framework", tmp, "--published-framework")
            self.assertIn("exclude each other", result.stderr)
            self.assertFalse(out.exists())
            # Asked for, it goes on, here as far as the build's files, which are not there.
            result = make("--published-framework")
            self.assertNotIn("--framework is required", result.stderr)
            self.assertIn("FileNotFoundError", result.stderr)

    def test_fr25_an_image_takes_only_the_translator_this_checkout_s_lock_and_patches_make(self):
        # The image test once booted the newest release's translator, built before a fix to the
        # translator's SHA-512 instructions, and its ARM probe kept reporting that fault after
        # the patch had landed. The package version names the lock and the patches, so a
        # package built from other sources is refused before the image is made.
        lock = make_image.digitalis_lock.load()
        for major in (16, 17):
            with self.subTest(android=major), tempfile.TemporaryDirectory() as tmp:
                entry = make_image.digitalis_lock.version_entry(lock, f"android{major}")
                expected = make_image.digitalis_lock.translator_version(entry)
                unpatched = make_image.digitalis_lock.translator_version(entry, Path(tmp) / "no-patches")
                out = Path(tmp) / "image"
                out.mkdir()
                made = make_image.default_arm_translation(self._package(tmp, version=expected), "x86_64",
                                                          out, major)
                self.assertEqual(made["version"], expected)
                if make_image.digitalis_lock.patch_files(f"android{major}"):
                    self.assertNotEqual(unpatched, expected)
                    with self.assertRaises(SystemExit) as raised:
                        make_image.default_arm_translation(self._package(tmp, version=unpatched),
                                                           "x86_64", out, major)
                    self.assertIn(f"arm-translation-android{major}-{expected}", str(raised.exception))
                other = "16" if major == 17 else "17"
                self.assertTrue(make_image.arm_translation_version_problems(
                    {"name": "Digitalis", "version": expected}, other))
                # A patch that changes changes the version the image takes.
                patches = Path(tmp) / "patches"
                for project_path, patch in make_image.digitalis_lock.patch_files(f"android{major}"):
                    target = patches / project_path / f"android{major}" / patch.name
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_bytes(patch.read_bytes())
                extra = patches / "frameworks/libs/binary_translation" / f"android{major}" / "9999-x.patch"
                extra.parent.mkdir(parents=True, exist_ok=True)
                extra.write_text("Subject: x\n")
                self.assertTrue(make_image.arm_translation_version_problems(
                    {"name": "Digitalis", "version": expected}, major, patches=patches))

    def test_fr25_make_image_refuses_a_translator_from_other_sources_before_making_it(self):
        script = Path(__file__).with_name("make-image.py")
        with tempfile.TemporaryDirectory() as tmp:
            result = subprocess.run(
                [sys.executable, str(script), "--major", "17", "--arch", "x86_64", "--keys", tmp,
                 "--inputs", tmp, "--out", tmp, "--arm-translation",
                 str(self._package(tmp, version="17-0000000000000"))],
                capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("translator lock and patches make", result.stderr)
            self.assertFalse(any(Path(tmp).glob("17.*")), "nothing is made with that translator")

    def test_fr25_a_default_package_the_host_would_refuse_is_not_released(self):
        for changes in [{"abis": ["arm64-v8a", "armeabi-v7a"]}, {"library": "../libx.so"}, {"name": ""},
                        {"version": " 17"}]:
            with tempfile.TemporaryDirectory() as tmp:
                out = Path(tmp) / "image"
                out.mkdir()
                with self.assertRaises(SystemExit, msg=str(changes)):
                    make_image.default_arm_translation(self._package(tmp, **changes), "x86_64", out)
        with tempfile.TemporaryDirectory() as tmp:
            package = self._package(tmp)
            (package / "system.img").write_bytes(bytes(4096))
            out = Path(tmp) / "image"
            out.mkdir()
            with self.assertRaises(SystemExit):
                make_image.default_arm_translation(package, "x86_64", out)


class FrameworkImageTests(unittest.TestCase):
    """The patched SurfaceFlinger, libhwui and libEGL from the Framework build, which recover
    from a GPU device loss, in place of the published build's own."""

    @staticmethod
    def _elf(machine, body):
        header = bytearray(64)
        header[:4] = b"\x7fELF"
        header[4] = 2
        header[5] = 1
        header[18:20] = machine.to_bytes(2, "little")
        return bytes(header) + body

    def _framework(self, root, build_id="16373615", arch="x86_64", machine=62):
        folder = root / "framework"
        files = {}
        for name in make_image.FRAMEWORK_FILES:
            data = self._elf(machine, b"patched " + name.encode())
            (folder / name).parent.mkdir(parents=True, exist_ok=True)
            (folder / name).write_bytes(data)
            files[name] = {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
        (folder / "framework.json").write_text(json.dumps({
            "android": "android17", "android_major": 17, "build_id": build_id, "release": "cp2a",
            "arch": arch, "version": "17-0123456789ab", "files": files}))
        return folder

    def _source(self, root, names=None):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type surfaceflinger)\n")
            archive.writestr("SYSTEM/build.prop", "ro.debuggable=1\n")
            for name in make_image.FRAMEWORK_FILES if names is None else names:
                archive.writestr(name, self._elf(62, b"published " + name.encode()))
        return source

    def test_nfr5_the_framework_replaces_surfaceflinger_libhwui_and_libegl(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payloads, description = make_image.checked_framework(self._framework(root), "16373615", 17, "x86_64")
            self.assertEqual(sorted(payloads), sorted(["SYSTEM/bin/surfaceflinger", "SYSTEM/lib64/libhwui.so",
                                                       "SYSTEM/lib64/libEGL.so", "SYSTEM/bin/servicemanager",
                                                       "SYSTEM/lib64/libcamera2ndk.so",
                                                       "SYSTEM/lib64/libandroid_runtime.so",
                                                       "SYSTEM/lib64/libfs_mgr.so",
                                                       "SYSTEM/lib64/libinputflinger.so"]))
            modified = root / "modified.zip"
            make_image.modify(self._source(root), modified, framework=payloads)
            with zipfile.ZipFile(modified) as archive:
                for name, data in payloads.items():
                    self.assertEqual(archive.read(name), data)
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertIn(make_image.GPU_RESET_RULE, policy)
                for rule in make_image.ON_CALL_RULES:
                    self.assertIn(rule, policy)
            entry = make_image.framework_entry(description)
            self.assertEqual(entry["build_id"], "16373615")
            self.assertEqual(entry["files"], {n: hashlib.sha256(d).hexdigest() for n, d in payloads.items()})

    def test_nfr5_without_the_framework_the_image_keeps_the_builds_files_and_policy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            modified = root / "modified.zip"
            make_image.modify(self._source(root), modified)
            with zipfile.ZipFile(modified) as archive:
                self.assertIn(b"published", archive.read("SYSTEM/lib64/libhwui.so"))
                policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                self.assertNotIn(make_image.GPU_RESET_RULE, policy)
                for rule in make_image.ON_CALL_RULES:
                    self.assertNotIn(rule, policy)

    def test_nfr5_the_framework_must_replace_files_the_build_has(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payloads, _ = make_image.checked_framework(self._framework(root), "16373615", 17, "x86_64")
            source = self._source(root, names=["SYSTEM/bin/surfaceflinger"])
            with self.assertRaisesRegex(ValueError, "SYSTEM/bin/servicemanager, SYSTEM/lib64/"
                                                    "libEGL.so, SYSTEM/lib64/libandroid_runtime.so, "
                                                    "SYSTEM/lib64/libcamera2ndk.so, SYSTEM/lib64/libfs_mgr.so, "
                                                    "SYSTEM/lib64/libhwui.so, SYSTEM/lib64/libinputflinger.so, "
                                                    "which the patched"):
                make_image.modify(source, root / "modified.zip", framework=payloads)

    def test_nfr5_a_framework_built_for_another_build_or_architecture_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaisesRegex(SystemExit, "image is made from build 16373615"):
                make_image.checked_framework(self._framework(root, build_id="1"), "16373615", 17, "x86_64")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaisesRegex(SystemExit, "built for arm64, not x86_64"):
                make_image.checked_framework(self._framework(root, arch="arm64", machine=183),
                                             "16373615", 17, "x86_64")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            folder = self._framework(root)
            (folder / "SYSTEM/lib64/libhwui.so").write_bytes(self._elf(62, b"something else"))
            with self.assertRaisesRegex(SystemExit, "libhwui.so is not the file framework.json describes"):
                make_image.checked_framework(folder, "16373615", 17, "x86_64")

    def test_nfr5_check_image_finds_the_framework_build_files_in_the_image(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payloads, description = make_image.checked_framework(self._framework(root), "16373615", 17, "x86_64")
            modified = root / "modified.zip"
            make_image.modify(self._source(root), modified, framework=payloads)
            manifest = {"arch": "x86_64", "source": {"build_id": "16373615"},
                        "framework": make_image.framework_entry(description)}
            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(make_image.check_framework(manifest, archive.namelist(), archive.read), [])
            # The build's own files, or a policy without the rule, are found.
            with zipfile.ZipFile(self._source(root)) as archive:
                problems = make_image.check_framework(manifest, archive.namelist(), archive.read)
            self.assertEqual(len([p for p in problems if "servicemanager cannot end and start" in p]),
                             len(make_image.ON_CALL_RULES))
            self.assertEqual(len([p for p in problems if "not the framework build's file" in p]),
                             len(make_image.FRAMEWORK_FILES))
            self.assertTrue(any("never hear of a GPU reset" in p for p in problems), problems)
            # An image without a framework has nothing to check.
            self.assertEqual(make_image.check_framework({"arch": "x86_64"}, [], None), [])

    def _pointer_place(self, daemon, library):
        files = {"VENDOR/bin/dsa-channeld": b"\x7fELF" + daemon, make_image.INPUT_LIBRARY: b"\x7fELF" + library}
        return make_image.pointer_place_problems(list(files), files.__getitem__)

    def test_fr5_an_image_with_both_halves_of_the_mouse_passes(self):
        self.assertEqual(self._pointer_place(make_image.PLACE_MARK_DAEMON, make_image.PLACE_MARK_LIBRARY), [])

    def test_fr5_an_old_input_library_beside_the_new_daemon_is_refused(self):
        problems = self._pointer_place(make_image.PLACE_MARK_DAEMON, b"published")
        self.assertEqual(len(problems), 1)
        self.assertIn("the pointer never moves", problems[0])

    def test_fr5_an_old_daemon_beside_the_new_input_library_is_refused(self):
        problems = self._pointer_place(b"old", make_image.PLACE_MARK_LIBRARY)
        self.assertEqual(len(problems), 1)
        self.assertIn("dsa-channeld's mouse says no place", problems[0])

    def test_fr5_an_image_with_neither_half_or_without_a_file_is_refused(self):
        self.assertEqual(len(self._pointer_place(b"old", b"published")), 1)
        self.assertEqual(len(make_image.pointer_place_problems([], None)), 2)

    def test_fr5_the_marks_are_the_texts_the_two_sources_have(self):
        repo = Path(make_image.__file__).resolve().parents[4]
        daemon = (repo / "subsystems/dsa/guest/channeld/src/guest_mouse.rs").read_text(encoding="utf-8")
        self.assertIn(make_image.PLACE_MARK_DAEMON.decode(), daemon)
        patches = list((repo / "subsystems/dsa/guest/framework/patches/frameworks/native").glob(
            "android*/*-put-the-guests-mouse-pointer-where-it-says.patch"))
        self.assertEqual(len(patches), 2)
        for patch in patches:
            self.assertIn(make_image.PLACE_MARK_LIBRARY.decode(), patch.read_text(encoding="utf-8"))
        check = Path(make_image.__file__).with_name("check-image.py").read_text(encoding="utf-8")
        self.assertIn("make_image.pointer_place_problems(names, z.read)", check)


class ServicesJarImageTests(unittest.TestCase):
    """services.jar from the Framework build, built from source with the window manager that
    gives a dialog no caption bar inset, in place of the published build's dex edited one."""

    DEX = b"dex\n035\0" + bytes(range(256)) * 4

    def _jar(self, dex=DEX, compression=zipfile.ZIP_DEFLATED):
        data = io.BytesIO()
        with zipfile.ZipFile(data, "w") as jar:
            jar.writestr(zipfile.ZipInfo("META-INF/MANIFEST.MF"), b"Manifest-Version: 1.0\n")
            info = zipfile.ZipInfo("classes.dex")
            info.compress_type = compression
            jar.writestr(info, dex)
        return data.getvalue()

    def _framework(self, root, build_id="16373615", arch="x86_64", machine=62, jar=None, framework_jar=None,
                   names=None):
        folder = FrameworkImageTests()._framework(root, build_id, arch, machine)
        description = json.loads((folder / "framework.json").read_text())
        payloads = {make_image.SERVICES_JAR: self._jar() if jar is None else jar,
                    make_image.FRAMEWORK_JAR: self._jar(hidden_api_dex()) if framework_jar is None else framework_jar,
                    make_image.WIFI_JAR: self._jar(b"dex\n035\0" + b"follows the host's Wi-Fi")}
        for name in make_image.FRAMEWORK_JAVA_FILES if names is None else names:
            data = payloads[name]
            (folder / name).parent.mkdir(parents=True, exist_ok=True)
            (folder / name).write_bytes(data)
            description["files"][name] = {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
        (folder / "framework.json").write_text(json.dumps(description))
        return folder

    def _source(self, root, names=None):
        source = FrameworkImageTests()._source(root, names)
        with zipfile.ZipFile(source, "a") as archive:
            archive.writestr(make_image.SERVICES_JAR, self._jar(b"dex\n035\0published"))
            archive.writestr(make_image.FRAMEWORK_JAR, self._jar(hidden_api_dex(b"published")))
            archive.writestr("SYSTEM/apex/com.android.wifi.apex", self._wifi_apex())
        return source

    def _wifi_apex(self, files=None):
        payload = io.BytesIO()
        with zipfile.ZipFile(payload, "w") as image:
            for name, data in (files or {
                "apex_manifest.pb": b"manifest",
                "javalib/framework-wifi.jar": b"the boot jar",
                "javalib/service-wifi.jar": self._jar(b"dex\n035\0published"),
                "javalib/service-wifi.jar.prof": b"a profile of the published jar",
            }).items():
                image.writestr(name, data)
        apex = io.BytesIO()
        with zipfile.ZipFile(apex, "w") as outer:
            outer.writestr("apex_manifest.pb", b"manifest")
            outer.writestr("apex_build_info.pb", b"build info")
            outer.writestr("apex_payload.img", payload.getvalue())
        return apex.getvalue()

    def test_fr28_the_wifi_apex_carries_the_service_that_follows_the_hosts_wifi(self):
        jar = make_image.image_services_jar(self._jar(b"dex\n035\0ours"))
        for name in ("SYSTEM/apex/com.android.wifi.apex", "SYSTEM/apex/com.android.wifi.capex"):
            self.assertEqual(make_image.framework_apex_jars(name, {make_image.WIFI_JAR: jar}),
                             {"javalib/service-wifi.jar": (make_image.WIFI_JAR, jar)})
        name = "SYSTEM/apex/com.android.wifi.apex"
        self.assertEqual(make_image.framework_apex_jars(name, None), {})
        self.assertEqual(make_image.framework_apex_jars(name, {}), {})
        self.assertEqual(make_image.framework_apex_jars("SYSTEM/apex/com.android.permission.apex",
                                                        {make_image.WIFI_JAR: jar}), {})
        tools = ListBottomRoomTests.fake_apex_tools([])
        with tempfile.TemporaryDirectory() as tmp, patch.object(make_image, "run", tools):
            tmp = Path(tmp)
            edited = make_image.edit_apex_jars(self._wifi_apex(), name, {"javalib/service-wifi.jar": jar},
                                               tmp / "otatools", tmp)
            _, payload = make_image.apex_payload(edited, name, tmp / "otatools", tmp / "look", {})
            self.assertEqual((payload / "javalib/service-wifi.jar").read_bytes(), jar)
            # The rest of the module is the published build's, but for a profile of the old dex.
            self.assertEqual((payload / "javalib/framework-wifi.jar").read_bytes(), b"the boot jar")
            self.assertFalse((payload / "javalib/service-wifi.jar.prof").exists())
            with self.assertRaisesRegex(ValueError, "has no javalib/service-wifi.jar to replace"):
                make_image.edit_apex_jars(self._wifi_apex({"apex_manifest.pb": b"m"}), name,
                                          {"javalib/service-wifi.jar": jar}, tmp / "otatools", tmp)
            # What was signed and compiled carries the jar image.json names, and an odex of it.
            entry = {"files": {make_image.WIFI_JAR: hashlib.sha256(jar).hexdigest()}}
            vdex = f"SYSTEM/framework/oat/{make_image.COMPILED_ISA}/apex@com.android.wifi@javalib@service-wifi.jar@classes.vdex"
            made_for = fake_vdex(make_image.apk_dex_checksums(jar))
            for apex, compiled, found in [
                (edited, made_for, None),
                (self._wifi_apex(), made_for, "WifiManager does not know the host's Wi-Fi"),
                (edited, fake_vdex([1]), "ART throws its odex away"),
            ]:
                signed = tmp / "signed.zip"
                with zipfile.ZipFile(signed, "w") as z:
                    z.writestr(name, apex)
                    z.writestr(vdex, compiled)
                problems = make_image.framework_apex_jar_problems(signed, entry, tmp / "otatools", tmp, {})
                self.assertEqual(len(problems), 0 if found is None else 1, problems)
                if found is not None:
                    self.assertIn(found, problems[0])
            with zipfile.ZipFile(signed, "w") as z:
                z.writestr("SYSTEM/build.prop", b"")
            problems = make_image.framework_apex_jar_problems(signed, entry, tmp / "otatools", tmp, {})
            self.assertIn("no com.android.wifi APEX is in the image", problems[0])

    def test_fr28_an_image_whose_build_lacks_the_wifi_apex_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payloads, _ = make_image.checked_framework(self._framework(root), "16373615", 17, "x86_64")
            source = FrameworkImageTests()._source(root)
            with zipfile.ZipFile(source, "a") as archive:
                archive.writestr(make_image.SERVICES_JAR, self._jar(b"dex\n035\0published"))
                archive.writestr(make_image.FRAMEWORK_JAR, self._jar(hidden_api_dex(b"published")))
            with self.assertRaisesRegex(ValueError, "does not contain .*service-wifi.jar"):
                make_image.modify(source, root / "modified.zip", framework=payloads)

    def test_nfr1_wificond_goes_with_the_radio_and_stays_with_the_published_wifi(self):
        for name in ("SYSTEM/bin/wificond", "SYSTEM/etc/init/wificond.rc"):
            self.assertTrue(make_image.removed(name, host_wifi=True), name)
            # The published Wi-Fi service sets a radio's interfaces up with it.
            self.assertFalse(make_image.removed(name), name)
        # Only those two: the image has another script with a like name.
        self.assertFalse(make_image.removed("SYSTEM/etc/init/wifi.rc", host_wifi=True))

    def test_nfr1_the_wifi_hal_goes_when_wifi_follows_the_hosts_and_its_declaration_stays(self):
        hal = "VENDOR/apex/com.android.hardware.wifi.apex"
        config = "META/vendor_filesystem_config.txt"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self._source(root)
            with zipfile.ZipFile(source, "a") as archive:
                archive.writestr(hal, b"apex")
                archive.writestr("VENDOR/etc/permissions/android.hardware.wifi.xml", b"<permissions/>")
                archive.writestr(config, "vendor/etc/permissions 0 2000 755 capabilities=0x0\n")
            payloads, _ = make_image.checked_framework(self._framework(root), "16373615", 17, "x86_64")
            modified = root / "modified.zip"
            make_image.modify(source, modified, framework=payloads)
            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                self.assertNotIn(hal, names)
                # Apps still find a device with Wi-Fi, and Wi-Fi still finds a HAL declared.
                self.assertIn("VENDOR/etc/permissions/android.hardware.wifi.xml", names)
                self.assertIn(make_image.WIFI_HAL_INSTANCE,
                              make_image.vintf_instances(archive.read(make_image.WIFI_HAL_MANIFEST)))
                self.assertIn(make_image.WIFI_HAL_MANIFEST_FS_CONFIG, archive.read(config).decode().splitlines())
            # The published Wi-Fi service waits for the HAL as it starts, so an image with it
            # keeps the HAL, and with it the APEX's own declaration. The published services.jar is
            # edited, which needs a real one.
            source = FrameworkImageTests()._source(root)
            with zipfile.ZipFile(source, "a") as archive:
                archive.writestr(hal, b"apex")
                archive.writestr("SYSTEM/apex/com.android.wifi.apex", self._wifi_apex())
            make_image.modify(source, modified)
            with zipfile.ZipFile(modified) as archive:
                self.assertIn(hal, archive.namelist())
                self.assertNotIn(make_image.WIFI_HAL_MANIFEST, archive.namelist())

    def test_nfr1_a_wifi_manifest_that_declares_no_hal_is_a_problem(self):
        name = make_image.WIFI_HAL_MANIFEST
        files = {name: (make_image.HERE / "dsa-wifi.xml").read_bytes()}
        self.assertEqual(make_image.vendor_vintf_problems(list(files), files.__getitem__, ""), [])
        files[name] = b'<manifest version="1.0" type="device"></manifest>'
        self.assertEqual(len(make_image.vendor_vintf_problems(list(files), files.__getitem__, "")), 1)

    def test_fr22_a_dialog_gets_no_caption_inset_from_the_framework_services_jar(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payloads, description = make_image.checked_framework(self._framework(root), "16373615", 17, "x86_64")
            self.assertIn(make_image.SERVICES_JAR, payloads)
            jar = payloads[make_image.SERVICES_JAR]
            # Its dex is the build's, stored and aligned as the published build stores it, so
            # system_server maps it from the file.
            with zipfile.ZipFile(io.BytesIO(jar)) as z:
                self.assertEqual(z.read("classes.dex"), self.DEX)
                self.assertEqual(z.getinfo("classes.dex").compress_type, zipfile.ZIP_STORED)
            self.assertEqual(make_image.zip_misaligned(jar), [])
            modified = root / "modified.zip"
            make_image.modify(self._source(root), modified, framework=payloads)
            with zipfile.ZipFile(modified) as archive:
                # The build's jar, not the published one, and not dex edited.
                self.assertEqual(archive.read(make_image.SERVICES_JAR), jar)
                manifest = {"arch": "x86_64", "source": {"build_id": "16373615"},
                            "framework": make_image.framework_entry(description, payloads)}
                self.assertEqual(manifest["framework"]["files"][make_image.SERVICES_JAR],
                                 hashlib.sha256(jar).hexdigest())
                self.assertEqual(make_image.check_framework(manifest, archive.namelist(), archive.read), [])
            # An image that kept the published jar is found.
            with zipfile.ZipFile(self._source(root)) as archive:
                problems = make_image.check_framework(manifest, archive.namelist(), archive.read)
            self.assertTrue(any("services.jar is not the framework build's file" in p
                                and "drawn below the place that takes its taps" in p for p in problems), problems)

    def test_fr22_a_framework_without_services_jar_leaves_the_published_one_to_the_dex_edits(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payloads, description = make_image.checked_framework(
                FrameworkImageTests()._framework(root), "16373615", 17, "x86_64")
            self.assertNotIn(make_image.SERVICES_JAR, payloads)
            self.assertNotIn(make_image.SERVICES_JAR, make_image.framework_entry(description, payloads)["files"])
            self.assertNotIn(make_image.SERVICES_JAR, make_image.framework_names(description["files"]))

    def test_fr22_a_framework_services_jar_without_dex_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaisesRegex(SystemExit, "services.jar is not a jar with dex code"):
                make_image.checked_framework(self._framework(root, jar=b"not a jar"), "16373615", 17, "x86_64")

    def test_fr22_the_framework_services_jar_is_compiled_like_an_edited_one(self):
        self.assertIn(make_image.SERVICES_JAR, make_image.EDITED_JARS)
        self.assertEqual(make_image.FRAMEWORK_JAVA_FILES, [make_image.SERVICES_JAR, make_image.FRAMEWORK_JAR,
                                                           make_image.WIFI_JAR])

    def test_fr4_the_image_takes_framework_jar_with_services_jar(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payloads, description = make_image.checked_framework(self._framework(root), "16373615", 17, "x86_64")
            jar = payloads[make_image.FRAMEWORK_JAR]
            # Stored and aligned, as the published build stores a boot jar's dex.
            with zipfile.ZipFile(io.BytesIO(jar)) as z:
                self.assertEqual(z.getinfo("classes.dex").compress_type, zipfile.ZIP_STORED)
            self.assertEqual(make_image.zip_misaligned(jar), [])
            modified = root / "modified.zip"
            make_image.modify(self._source(root), modified, framework=payloads)
            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(archive.read(make_image.FRAMEWORK_JAR), jar)
                manifest = {"arch": "x86_64", "source": {"build_id": "16373615"},
                            "framework": make_image.framework_entry(description, payloads)}
                self.assertEqual(manifest["framework"]["files"][make_image.FRAMEWORK_JAR],
                                 hashlib.sha256(jar).hexdigest())
                self.assertEqual(make_image.check_framework(manifest, archive.namelist(), archive.read), [])
            with zipfile.ZipFile(self._source(root)) as archive:
                problems = make_image.check_framework(manifest, archive.namelist(), archive.read)
            self.assertTrue(any("framework.jar is not the framework build's file" in p
                                and "forced system scaling" in p for p in problems), problems)

    def test_fr4_services_jar_without_framework_jar_is_refused(self):
        # services.jar's window manager calls framework.jar's new code: one without the other
        # would stop system_server.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaisesRegex(SystemExit, "the framework has"):
                make_image.checked_framework(self._framework(root, names=[make_image.SERVICES_JAR]),
                                             "16373615", 17, "x86_64")

    def test_fr4_a_framework_jar_without_hidden_api_flags_is_refused(self):
        # A boot jar's dex carries the hidden API flags the build encodes; without them apps could
        # reach every hidden API.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaisesRegex(SystemExit, "framework.jar carries no hidden API flags"):
                make_image.checked_framework(self._framework(root, framework_jar=self._jar()),
                                             "16373615", 17, "x86_64")
        self.assertTrue(make_image.jar_has_hidden_api_flags(self._jar(hidden_api_dex())))
        self.assertFalse(make_image.jar_has_hidden_api_flags(self._jar()))
        self.assertFalse(make_image.jar_has_hidden_api_flags(b"not a jar"))


def hidden_api_dex(body=b""):
    """A dex file whose map list, right after its header, names a hidden API class data section."""
    header = bytearray(b"dex\n035\0" + bytes(0x70 - 8))
    struct.pack_into("<I", header, 0x34, 0x70)
    items = [(0x0000, 1, 0), (make_image.DEX_HIDDEN_API_CLASS_DATA, 1, 0x70)]
    map_list = struct.pack("<I", len(items)) + b"".join(struct.pack("<HHII", kind, 0, size, offset)
                                                        for kind, size, offset in items)
    return bytes(header) + map_list + body


def fake_art(components, begin, checksum, boot_begin=0, boot_components=0, boot_checksum=0,
             reservation=0, boot_size=0):
    """A boot image (.art) header with the fields art_header reads."""
    fields = [reservation, components, begin, 0x1000, checksum, 0, 0, 0, 0, 0, boot_begin, boot_size,
              boot_components, boot_checksum]
    return b"art\n118\0" + struct.pack("<14I", *fields) + bytes(64)


def fake_dex_jar(*dexes):
    """A jar holding the given classes*.dex files. (A later fake_apk of this module makes APKs
    that name a package and hold no dex.)"""
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as z:
        for i, content in enumerate(dexes):
            z.writestr("classes.dex" if i == 0 else f"classes{i + 1}.dex", content)
    return buffer.getvalue()


class BootImageTests(unittest.TestCase):
    """framework.jar from the Framework build is on the boot class path: the image compiles the
    boot images again for it, and every odex compiled against them."""

    ISA = "x86_64"
    BCP = ("/apex/com.android.art/javalib/core-oj.jar:/system/framework/framework.jar:"
           "/system/framework/ext.jar:/apex/com.android.adservices/javalib/framework-adservices.jar:"
           "/apex/com.android.wifi/javalib/framework-wifi.jar")

    PRIMARY = 0x1613B7A8
    EXTENSION = 0xC4F09353

    def _files(self, framework_dex=b"dex\n035\0framework"):
        folder = f"SYSTEM/framework/{self.ISA}"
        framework_jar = fake_dex_jar(framework_dex)
        published = fake_dex_jar(b"dex\n035\0framework")
        ext = fake_dex_jar(b"dex\n035\0ext")
        return {
            # The primary image: core-oj, framework and ext, as a multi-image.
            f"{folder}/boot.art": fake_art(3, 0x70000000, self.PRIMARY, reservation=0x2000000),
            f"{folder}/boot-framework.art": fake_art(0, 0, 0),
            f"{folder}/boot-ext.art": fake_art(0, 0, 0),
            f"{folder}/boot.oat": fake_odex(**{"compiler-filter": "speed-profile"}),
            f"{folder}/boot-framework.oat": fake_odex(),
            f"{folder}/boot-ext.oat": fake_odex(),
            "SYSTEM/framework/boot.vdex": fake_vdex([1]),
            "SYSTEM/framework/boot-framework.vdex": fake_vdex(make_image.apk_dex_checksums(published)),
            "SYSTEM/framework/boot-ext.vdex": fake_vdex(make_image.apk_dex_checksums(ext)),
            # The mainline extension of the build: one image of its two jars (--single-image).
            f"{folder}/boot-framework-adservices.art": fake_art(
                2, 0x72460000, self.EXTENSION, 0x70000000, 3, self.PRIMARY, reservation=0x100000,
                boot_size=0x2000000),
            f"{folder}/boot-framework-adservices.oat": fake_odex(**{"compiler-filter": "verify"}),
            "SYSTEM/framework/boot-framework-adservices.vdex": fake_vdex([2, 3]),
            "SYSTEM/framework/framework.jar": framework_jar,
            "SYSTEM/framework/ext.jar": ext,
            make_image.FRAMEWORK_ODEX: fake_odex(**{
                "bootclasspath": self.BCP, "bootclasspath-checksums": "i;3/1613b7a8:i;2/c4f09353"}),
        }

    def _read(self, files):
        return lambda name: files[name]

    def test_fr4_a_changed_framework_jar_makes_the_boot_image_stale(self):
        files = self._files()
        self.assertEqual(make_image.stale_boot_jars(set(files), self._read(files), self.BCP), [])
        files = self._files(framework_dex=b"dex\n035\0rebuilt")
        self.assertEqual(make_image.stale_boot_jars(set(files), self._read(files), self.BCP),
                         ["/system/framework/framework.jar"])
        # An image without a boot image has nothing to compile again.
        self.assertEqual(make_image.stale_boot_jars(set(), self._read({}), self.BCP), [])

    def test_fr4_compiling_drops_the_partition_images_signing_built(self):
        # sign_target_files_apks builds IMAGES/system.img before anything is compiled, and
        # add_img_to_target_files -a keeps an image that is there: the guest got the published
        # boot image beside the new framework.jar, and a PairIP app crashed at its start.
        folder = f"SYSTEM/framework/{self.ISA}"
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w") as z:
            z.writestr("IMAGES/system.img", b"published boot image inside")
            z.writestr("IMAGES/vbmeta.img", b"hashes of that image")
            z.writestr(f"{folder}/boot.art", b"published")
            z.writestr("SYSTEM/app/A/oat/x86_64/A.art", b"app image")
            z.writestr("META/filesystem_config.txt", "system/app/A 0 0 755\n")
            z.writestr("SYSTEM/framework/framework.jar", b"rebuilt jar")
        out = Path(tempfile.mkdtemp()) / "compiled.zip"
        with zipfile.ZipFile(io.BytesIO(buffer.getvalue())) as z:
            make_image.write_compiled_target_files(
                z, out, {f"{folder}/boot.art": b"compiled"}, {"SYSTEM/app/A/oat/x86_64/A.art"},
                {"META/filesystem_config.txt": ["system/app/A/oat 0 0 755"]})
        with zipfile.ZipFile(out) as z:
            self.assertEqual(sorted(z.namelist()), sorted([
                "META/filesystem_config.txt", "SYSTEM/framework/framework.jar", f"{folder}/boot.art"]))
            self.assertEqual(z.read(f"{folder}/boot.art"), b"compiled")
            self.assertIn(b"system/app/A/oat 0 0 755", z.read("META/filesystem_config.txt"))

    def test_fr4_a_partition_image_with_another_boot_image_is_found(self):
        files = self._files(framework_dex=b"dex\n035\0rebuilt")
        files["SYSTEM/framework/oat/x86_64/telecom.odex"] = fake_odex()
        names = set(files)
        # The image as built from these contents.
        self.assertEqual(make_image.partition_image_problems(
            "SYSTEM", names, self._read(files), names, self._read(files), self.BCP), [])
        # The image signing built: the published boot image and odex beside the new jar.
        image = dict(files)
        image[f"SYSTEM/framework/{self.ISA}/boot-framework.oat"] = b"published oat"
        del image["SYSTEM/framework/oat/x86_64/telecom.odex"]
        image["SYSTEM/framework/oat/x86_64/telecom.art"] = b"published app image"
        problems = make_image.partition_image_problems(
            "SYSTEM", names, self._read(files), set(image), self._read(image), self.BCP)
        self.assertEqual(len(problems), 3, problems)
        for expected in (f"IMAGES/system.img holds another /system/framework/{self.ISA}/boot-framework.oat",
                         "IMAGES/system.img has no /system/framework/oat/x86_64/telecom.odex",
                         "IMAGES/system.img still has /system/framework/oat/x86_64/telecom.art"):
            self.assertTrue(any(problem.startswith(expected) for problem in problems), (expected, problems))
        # A boot class path jar of the system partition is compared too, other files are not.
        image = dict(files)
        image["SYSTEM/framework/framework.jar"] = fake_dex_jar(b"dex\n035\0framework")
        image["SYSTEM/etc/hosts"] = b"other"
        problems = make_image.partition_image_problems(
            "SYSTEM", names, self._read(files), set(image), self._read(image), self.BCP)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("/system/framework/framework.jar", problems[0])

    def test_fr4_the_system_image_is_read_from_its_system_folder(self):
        root = Path(tempfile.mkdtemp())
        (root / "system" / "framework" / self.ISA).mkdir(parents=True)
        (root / "system" / "build.prop").write_text("ro.build.id=x\n")
        (root / "system" / "framework" / self.ISA / "boot.art").write_bytes(b"art")
        (root / "init").write_bytes(b"root file system")
        try:
            (root / "system" / "framework" / self.ISA / "boot.vdex").symlink_to("../boot.vdex")
        except OSError:
            pass
        members = make_image.image_tree_members(root, "SYSTEM")
        self.assertEqual(sorted(members), ["SYSTEM/build.prop", f"SYSTEM/framework/{self.ISA}/boot.art"])
        product = Path(tempfile.mkdtemp())
        (product / "app").mkdir()
        (product / "app" / "A.odex").write_bytes(b"odex")
        self.assertEqual(sorted(make_image.image_tree_members(product, "PRODUCT")), ["PRODUCT/app/A.odex"])

    def test_fr4_the_boot_images_are_the_primary_then_each_extension(self):
        files = self._files()
        chunks = make_image.boot_image_chunks(set(files), self._read(files), self.BCP)
        self.assertEqual([member for member, _ in chunks],
                         [f"SYSTEM/framework/{self.ISA}/boot.art",
                          f"SYSTEM/framework/{self.ISA}/boot-framework-adservices.art"])
        self.assertEqual([header["start"] for _, header in chunks], [0, 3])
        self.assertEqual(make_image.boot_image_checksums(set(files), self._read(files), self.BCP),
                         "i;3/1613b7a8:i;2/c4f09353")
        self.assertEqual(make_image.boot_image_locations_of(chunks),
                         ["/system/framework/boot.art", "/system/framework/boot-framework-adservices.art"])
        jars = self.BCP.split(":")
        self.assertEqual(make_image.boot_image_component_stems(set(files), chunks[0][1], jars),
                         ["boot", "boot-framework", "boot-ext"])
        # The extension was compiled as a single image: one file for both its jars.
        self.assertEqual(make_image.boot_image_component_stems(set(files), chunks[1][1], jars),
                         ["boot-framework-adservices"])
        self.assertEqual(make_image.boot_image_chain_problems(set(files), self._read(files), self.BCP), [])
        self.assertEqual(make_image.boot_image_vdex(0, "/apex/com.android.art/javalib/core-oj.jar"),
                         "SYSTEM/framework/boot.vdex")
        self.assertEqual(make_image.boot_image_vdex(1, "/system/framework/framework.jar"),
                         "SYSTEM/framework/boot-framework.vdex")

    def test_fr4_the_boot_image_is_compiled_as_the_build_compiles_it(self):
        root = Path("/r")
        primary = make_image.boot_image_command(
            "dex2oat", root, Path("/o/boot"),
            ["/apex/com.android.art/javalib/core-oj.jar", "/system/framework/framework.jar"], 0x70000000,
            "speed-profile", profiles=[Path("/p/boot-image.prof")], dirty=Path("/p/dirty"),
            preloaded=Path("/p/preloaded"), extra=["--runtime-arg", "-Xgc:CMC"])
        for flag in ("--base=0x70000000", "--compiler-filter=speed-profile", "--profile-file=/p/boot-image.prof",
                     "--dirty-image-objects=/p/dirty", "--preloaded-classes=/p/preloaded",
                     "--dex-file=/r/system/framework/framework.jar", "--dex-location=/system/framework/framework.jar",
                     "--oat-location=/system/framework/x86_64/boot.oat", "--image=/o/boot/boot.art",
                     "--image-format=lz4hc", "--abort-on-hard-verifier-error", "--force-determinism", "--strip",
                     "--instruction-set=x86_64", "-Xgc:CMC"):
            self.assertIn(flag, [str(part) for part in primary], flag)
        self.assertNotIn("--single-image", primary)
        self.assertFalse(any(str(part).startswith("--boot-image=") for part in primary))
        # The build's boot image heap: -Xmx1024m made the debug dex2oat reserve a 2 GiB
        # mark-compact from-space in the low 4 GiB, which the CI runner did not have.
        heap = [str(part) for part in primary[1:6]]
        self.assertEqual(heap, ["--avoid-storing-invocation", "--runtime-arg", "-Xms64m",
                                "--runtime-arg", "-Xmx64m"])
        self.assertEqual([part for part in map(str, primary) if part.startswith("-Xmx")], ["-Xmx64m"])
        extension = make_image.boot_image_command(
            "dex2oat", root, Path("/o/ext"),
            ["/apex/com.android.adservices/javalib/framework-adservices.jar"], 0x72460000, "verify",
            base_images=["/system/framework/boot.art"],
            deps=["/apex/com.android.art/javalib/core-oj.jar",
                  "/apex/com.android.adservices/javalib/framework-adservices.jar"],
            single_image=True)
        parts = [str(part) for part in extension]
        self.assertIn("--boot-image=/r/system/framework/boot.art", parts)
        self.assertIn("-Xbootclasspath-locations:/apex/com.android.art/javalib/core-oj.jar:"
                      "/apex/com.android.adservices/javalib/framework-adservices.jar", parts)
        self.assertIn("--single-image", parts)
        self.assertIn("--compiler-filter=verify", parts)
        self.assertFalse(any(part.startswith("--base=") for part in parts))
        # Like the build, an extension is named boot.art too: dex2oat names its files after its
        # first jar, boot-framework-adservices.art, where ART looks for it. Named after its own
        # image, it came out as boot-framework-adservices-framework-adservices.art.
        for flag in ("--image=/o/ext/boot.art", "--oat-file=/o/ext/boot.oat",
                     "--oat-location=/system/framework/x86_64/boot.oat", "--oat-symbols=/o/ext/symbols/boot.oat"):
            self.assertIn(flag, [part.replace("\\", "/") for part in parts], flag)
        self.assertFalse(any("framework-adservices.art" in part or "framework-adservices.oat" in part
                             for part in parts), parts)
        # The vdex goes beside the images' folder, which links to it, or where the build put it.
        self.assertEqual(make_image.boot_image_member(Path("/o/boot/boot-framework.vdex")),
                         "SYSTEM/framework/boot-framework.vdex")
        self.assertEqual(make_image.boot_image_member(
            Path("/o/ext/boot-framework-adservices.vdex"),
            {"SYSTEM/framework/x86_64/boot-framework-adservices.vdex"}),
            "SYSTEM/framework/x86_64/boot-framework-adservices.vdex")
        self.assertEqual(make_image.boot_image_member(Path("/o/boot/boot-framework.oat")),
                         "SYSTEM/framework/x86_64/boot-framework.oat")

    def test_fr4_every_framework_jar_is_compiled_again_against_the_new_boot_images(self):
        files = self._files()
        context = "PCL[/system/framework/services.jar]"
        files.update({
            "SYSTEM/framework/oat/x86_64/am.odex": fake_odex(**{"compiler-filter": "speed", "classpath": "PCL[]"}),
            "SYSTEM/framework/am.jar": fake_apk(b"dex\n035\0am"),
            "SYSTEM/framework/oat/x86_64/apex@com.android.wifi@javalib@service-wifi.jar@classes.odex":
                fake_odex(**{"compiler-filter": "speed-profile", "classpath": context}),
            "SYSTEM/framework/oat/x86_64/apex@com.android.wifi@javalib@service-wifi.jar@classes.art": b"art",
            "SYSTEM/apex/com.android.wifi.capex": b"capex",
        })
        jobs = make_image.boot_image_jar_jobs(set(files), self._read(files))
        by_location = {job["location"]: job for job in jobs}
        self.assertEqual(by_location["/system/framework/am.jar"]["jar"], "SYSTEM/framework/am.jar")
        wifi = by_location["/apex/com.android.wifi/javalib/service-wifi.jar"]
        self.assertIsNone(wifi["jar"])
        self.assertEqual(wifi["filter"], "speed-profile")
        self.assertEqual(wifi["classpath"], context)
        self.assertTrue(wifi["app_image"])
        # services.jar is compiled with the apps (PREBUILT_OAT_RECORD), not here.
        self.assertNotIn("/system/framework/services.jar", by_location)
        self.assertEqual(make_image.system_server_apexes(set(files)),
                         {"com.android.wifi": "SYSTEM/apex/com.android.wifi.capex"})

    def test_fr4_every_app_the_published_build_compiled_is_compiled_again(self):
        apk = "SYSTEM/app/BasicDreams/BasicDreams.apk"
        data = fake_apk(b"dex\n035\0calendar")
        files = {
            apk: data,
            "SYSTEM/app/BasicDreams/oat/x86_64/BasicDreams.vdex": fake_vdex(make_image.apk_dex_checksums(data)),
            make_image.PREBUILT_OAT_RECORD: json.dumps({apk: {
                "files": ["SYSTEM/app/BasicDreams/oat/x86_64/BasicDreams.odex", "SYSTEM/app/BasicDreams/oat/x86_64/BasicDreams.vdex"],
                "filter": "speed-profile", "classpath": "PCL[]"}}).encode(),
        }
        # Its dex did not change, so it is left alone, unless the boot images were compiled again.
        self.assertEqual(make_image.compile_jobs(set(files), self._read(files)), [])
        self.assertEqual(make_image.compile_jobs(set(files), self._read(files), boot_image_rebuilt=True),
                         [(apk, "speed-profile", "PCL[]", False)])

    def test_fr4_an_odex_compiled_against_the_old_boot_images_is_found(self):
        files = self._files()
        files[f"SYSTEM/app/Calendar/oat/{self.ISA}/Calendar.odex"] = fake_odex(**{
            "bootclasspath-checksums": "i;3/1613b7a8:i;2/c4f09353"})
        self.assertEqual(make_image.boot_image_problems(zip_of(files)), [])
        files[f"SYSTEM/app/Calendar/oat/{self.ISA}/Calendar.odex"] = fake_odex(**{
            "bootclasspath-checksums": "i;3/00000001:i;2/c4f09353"})
        problems = make_image.boot_image_problems(zip_of(files))
        self.assertTrue(any("Calendar.odex was compiled against boot images" in p for p in problems), problems)
        # A changed framework.jar left with the old boot image, and an extension of another image.
        files = self._files(framework_dex=b"dex\n035\0rebuilt")
        files[f"SYSTEM/framework/{self.ISA}/boot-framework-adservices.art"] = fake_art(
            2, 0x72460000, self.EXTENSION, 0x70000000, 3, 0x0BADBEEF, reservation=0x100000,
            boot_size=0x2000000)
        problems = make_image.boot_image_problems(zip_of(files))
        self.assertTrue(any("framework.jar is not the dex the boot image was compiled from" in p for p in problems),
                        problems)
        self.assertTrue(any("extends another boot image" in p for p in problems), problems)

    def _rebuilt(self):
        """The image the Development build on develop c7c985d1 made: the primary image compiled
        again (checksum c47daff9), the extension compiled again under the name of its own image
        (boot-framework-adservices-framework-adservices.art, against the new primary image), and
        the published extension left where ART looks for it, extending the old primary image."""
        files = self._files(framework_dex=b"dex\n035\0rebuilt")
        folder = f"SYSTEM/framework/{self.ISA}"
        rebuilt = fake_dex_jar(b"dex\n035\0rebuilt")
        files[f"{folder}/boot.art"] = fake_art(3, 0x70000000, 0xC47DAFF9, reservation=0x2000000)
        files["SYSTEM/framework/boot-framework.vdex"] = fake_vdex(make_image.apk_dex_checksums(rebuilt))
        files[f"{folder}/boot-framework-adservices-framework-adservices.art"] = fake_art(
            2, 0x72460000, 0x2710D6FA, 0x70000000, 3, 0xC47DAFF9, reservation=0x100000, boot_size=0x2000000)
        files[f"{folder}/boot-framework-adservices-framework-adservices.oat"] = fake_odex()
        files["SYSTEM/framework/boot-framework-adservices-framework-adservices.vdex"] = fake_vdex([2, 3])
        return files

    def test_fr4_an_extension_under_another_name_than_art_loads_is_found(self):
        files = self._rebuilt()
        read = self._read(files)
        # ART loads the extension by its first jar's name: the misnamed one is not a boot image.
        chunks = make_image.boot_image_chunks(set(files), read, self.BCP)
        self.assertEqual([member for member, _ in chunks],
                         [f"SYSTEM/framework/{self.ISA}/boot.art",
                          f"SYSTEM/framework/{self.ISA}/boot-framework-adservices.art"])
        self.assertEqual(make_image.boot_image_checksums(set(files), read, self.BCP), "i;3/c47daff9:i;2/c4f09353")
        problems = make_image.boot_image_chain_problems(set(files), read, self.BCP)
        self.assertTrue(any("boot-framework-adservices.art extends another boot image" in p for p in problems),
                        problems)
        self.assertTrue(any("boot-framework-adservices-framework-adservices.art is a boot image file of no "
                            "boot image" in p for p in problems), problems)
        self.assertTrue(any("boot-framework-adservices-framework-adservices.vdex is a boot image file" in p
                            for p in problems), problems)
        self.assertEqual(make_image.boot_image_leftovers(set(files), read, self.BCP), [
            "SYSTEM/framework/boot-framework-adservices-framework-adservices.vdex",
            f"SYSTEM/framework/{self.ISA}/boot-framework-adservices-framework-adservices.art",
            f"SYSTEM/framework/{self.ISA}/boot-framework-adservices-framework-adservices.oat"])
        # An odex compiled against the primary image alone (dex2oat could not load the extension
        # and only logged it) does not name the guest's images.
        files[f"SYSTEM/app/Calendar/oat/{self.ISA}/Calendar.odex"] = fake_odex(**{
            "bootclasspath-checksums": "i;3/c47daff9:d/1234"})
        problems = make_image.boot_image_problems(zip_of(files))
        self.assertTrue(any("Calendar.odex was compiled against boot images i;3/c47daff9, but the guest's are "
                            "i;3/c47daff9:i;2/c4f09353" in p for p in problems), problems)
        with self.assertRaisesRegex(ValueError, "could not load all of them"):
            make_image.check_compiled_against(files[f"SYSTEM/app/Calendar/oat/{self.ISA}/Calendar.odex"],
                                              "i;3/c47daff9:i;2/2710d6fa", "/system/app/Calendar/Calendar.apk")
        make_image.check_compiled_against(fake_odex(**{"bootclasspath-checksums": "i;3/c47daff9:i;2/2710d6fa"}),
                                          "i;3/c47daff9:i;2/2710d6fa", "/system/app/Calendar/Calendar.apk")

    def test_fr4_an_extension_must_name_the_images_before_it_as_art_counts_them(self):
        folder = f"SYSTEM/framework/{self.ISA}"
        cases = {
            # Its count ends inside the primary image.
            "ends inside": fake_art(2, 0x72460000, self.EXTENSION, 0x70000000, 2, self.PRIMARY,
                                    reservation=0x100000, boot_size=0x2000000),
            # The images before it reserve another size.
            "another size": fake_art(2, 0x72460000, self.EXTENSION, 0x70000000, 3, self.PRIMARY,
                                     reservation=0x100000, boot_size=0x1000),
            # It holds more jars than the boot class path has left.
            "too many jars": fake_art(5, 0x72460000, self.EXTENSION, 0x70000000, 3, self.PRIMARY,
                                      reservation=0x100000, boot_size=0x2000000),
        }
        for case, header in cases.items():
            files = self._files()
            files[f"{folder}/boot-framework-adservices.art"] = header
            problems = make_image.boot_image_chain_problems(set(files), self._read(files), self.BCP)
            expected = "the boot class path has 2" if case == "too many jars" else "extends another boot image"
            self.assertTrue(any(expected in p for p in problems), (case, problems))
        # A file of an image missing.
        files = self._files()
        del files[f"{folder}/boot-ext.oat"]
        problems = make_image.boot_image_chain_problems(set(files), self._read(files), self.BCP)
        self.assertTrue(any(f"{folder}/boot-ext.oat is missing" in p for p in problems), problems)

    def test_fr4_an_app_image_of_the_old_boot_images_is_found(self):
        files = self._files()
        image = f"SYSTEM/app/Calendar/oat/{self.ISA}/Calendar.art"
        files[f"SYSTEM/app/Calendar/oat/{self.ISA}/Calendar.odex"] = fake_odex(**{
            "bootclasspath-checksums": "i;3/1613b7a8:i;2/c4f09353"})
        files[image] = fake_art(1, 0x73000000, 0x1234, 0x70000000, 5, self.PRIMARY ^ self.EXTENSION,
                                boot_size=0x2100000)
        self.assertEqual(make_image.boot_image_problems(zip_of(files)), [])
        files[image] = fake_art(1, 0x73000000, 0x1234, 0x70000000, 5, 0xCB8FC4A6 ^ self.EXTENSION,
                                boot_size=0x2100000)
        problems = make_image.boot_image_problems(zip_of(files))
        self.assertTrue(any("Calendar.art was made against other boot images" in p for p in problems), problems)

    def test_fr4_boot_images_of_other_instruction_sets_are_dropped(self):
        names = set(self._files()) | {"SYSTEM/framework/x86/boot.art", "SYSTEM/framework/x86/boot.oat",
                                      "SYSTEM/framework/x86/boot-framework.vdex", "SYSTEM/framework/x86/other.txt"}
        self.assertEqual(make_image.other_isa_boot_images(names),
                         ["SYSTEM/framework/x86/boot-framework.vdex", "SYSTEM/framework/x86/boot.art",
                          "SYSTEM/framework/x86/boot.oat"])

    def test_fr4_a_changed_jar_in_an_extension_compiled_as_one_image_is_found(self):
        # An extension of system jars compiled as a single image: its vdex holds both jars' dex.
        bcp = ("/apex/com.android.art/javalib/core-oj.jar:/system/framework/framework.jar:"
               "/system/framework/a.jar:/system/framework/b.jar")
        folder = f"SYSTEM/framework/{self.ISA}"
        framework = fake_dex_jar(b"dex\n035\0framework")
        a, b = fake_dex_jar(b"dex\n035\0a"), fake_dex_jar(b"dex\n035\0b")
        files = {
            f"{folder}/boot.art": fake_art(2, 0x70000000, self.PRIMARY),
            f"{folder}/boot-framework.art": fake_art(0, 0, 0),
            "SYSTEM/framework/boot-framework.vdex": fake_vdex(make_image.apk_dex_checksums(framework)),
            "SYSTEM/framework/framework.jar": framework,
            f"{folder}/boot-a.art": fake_art(2, 0x72460000, self.EXTENSION, 0x70000000, 2, self.PRIMARY),
            "SYSTEM/framework/boot-a.vdex": fake_vdex(make_image.apk_dex_checksums(a) +
                                                      make_image.apk_dex_checksums(b)),
            "SYSTEM/framework/a.jar": a,
            "SYSTEM/framework/b.jar": b,
        }
        self.assertEqual(make_image.stale_boot_jars(set(files), self._read(files), bcp), [])
        files["SYSTEM/framework/b.jar"] = fake_dex_jar(b"dex\n035\0b2")
        self.assertEqual(make_image.stale_boot_jars(set(files), self._read(files), bcp),
                         ["/system/framework/a.jar", "/system/framework/b.jar"])

    def test_fr4_the_boot_image_profile_is_carried_over_to_the_changed_jar(self):
        jars = ["/apex/com.android.art/javalib/core-oj.jar", "/system/framework/framework.jar"]
        dump, create = make_image.boot_profile_commands(
            "profman", "/p/boot-image.prof", jars, Path("/r"),
            {"/system/framework/framework.jar": "/old/framework.jar"}, "/t/list.txt", "/t/boot-image.prof")
        dump = [str(part).replace("\\", "/") for part in dump]
        create = [str(part).replace("\\", "/") for part in create]
        # The list is read with the jars the profile was made for: the published framework.jar.
        self.assertIn("--dump-classes-and-methods", dump)
        self.assertIn("--profile-file=/p/boot-image.prof", dump)
        self.assertIn("--apk=/old/framework.jar", dump)
        self.assertIn("--apk=/r/apex/com.android.art/javalib/core-oj.jar", dump)
        # The new profile is made, as the build makes it, for the jars the image has.
        for flag in ("--output-profile-type=boot", "--create-profile-from=/t/list.txt",
                     "--apk=/r/system/framework/framework.jar", "--dex-location=/system/framework/framework.jar",
                     "--reference-profile-file=/t/boot-image.prof"):
            self.assertIn(flag, create, flag)
        self.assertNotIn("--apk=/old/framework.jar", create)

    def test_fr4_a_compiled_app_keeps_the_app_image_the_published_build_gave_it(self):
        apk = "PRODUCT/app/webview/webview.apk"
        self.assertIn(apk, make_image.COMPILED_APPS)
        files = {
            apk: fake_apk(b"dex\n035\0webview"),
            make_image.PREBUILT_OAT_RECORD: json.dumps({apk: {
                "files": [f"PRODUCT/app/webview/oat/{self.ISA}/webview.odex",
                          f"PRODUCT/app/webview/oat/{self.ISA}/webview.vdex",
                          f"PRODUCT/app/webview/oat/{self.ISA}/webview.art"],
                "filter": "speed-profile", "classpath": "PCL[]"}}).encode(),
        }
        jobs = {job[0]: job for job in make_image.compile_jobs(set(files), self._read(files), boot_image_rebuilt=True)}
        self.assertTrue(jobs[apk][3])


def zip_of(files):
    """An open zip of `files` (member name to bytes)."""
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as z:
        for name, data in files.items():
            z.writestr(name, data)
    return zipfile.ZipFile(io.BytesIO(buffer.getvalue()))


class KeyMintImageTests(unittest.TestCase):
    """DSA's KeyMint from the Framework build, whose root key of key blobs comes from the host, in
    place of the KeyMint APEX, whose root key is a fixed all-zero key."""

    MODULE = "com.android.hardware.keymint"
    APEX = "VENDOR/apex/com.android.hardware.keymint.rust_nonsecure.apex"
    FRAGMENTS = {
        "VENDOR/etc/vintf/manifest/android.hardware.security.keymint-service.xml":
            b'<manifest version="1.0" type="device">\n'
            b'    <hal format="aidl">\n        <name>android.hardware.security.keymint</name>\n'
            b'        <version>4</version>\n        <fqname>IKeyMintDevice/default</fqname>\n    </hal>\n'
            b'    <hal format="aidl">\n        <name>android.hardware.security.keymint</name>\n'
            b'        <version>3</version>\n        <fqname>IRemotelyProvisionedComponent/default</fqname>\n'
            b'    </hal>\n</manifest>\n',
        "VENDOR/etc/vintf/manifest/android.hardware.security.secureclock-service.xml":
            b'<manifest version="1.0" type="device">\n    <hal format="aidl">\n'
            b'        <name>android.hardware.security.secureclock</name>\n'
            b'        <fqname>ISecureClock/default</fqname>\n    </hal>\n</manifest>\n',
        "VENDOR/etc/vintf/manifest/android.hardware.security.sharedsecret-service.xml":
            b'<manifest version="1.0" type="device">\n    <hal format="aidl">\n'
            b'        <name>android.hardware.security.sharedsecret</name>\n'
            b'        <fqname>ISharedSecret/default</fqname>\n    </hal>\n</manifest>\n',
        "VENDOR/etc/permissions/android.hardware.hardware_keystore.xml":
            b'<permissions>\n  <feature name="android.hardware.hardware_keystore" version="400" />\n'
            b'</permissions>\n',
    }
    # What the nonsecure service links once its Rust crates are linked in.
    NEEDED = ["libbinder_ndk.so", "libcrypto.so", "libssl.so", "libcutils.so", "liblog.so", "libc++.so",
              "libc.so", "libm.so", "libdl.so"]
    VENDOR_LIBRARIES = ["VENDOR/lib64/libcrypto.so", "VENDOR/lib64/libcutils.so", "VENDOR/lib64/libbase.so",
                        "VENDOR/lib64/libc++.so"]

    @staticmethod
    def _elf(machine, needed=(), body=b""):
        """A 64-bit ELF file whose dynamic section needs `needed`."""
        strtab = b"\0"
        offsets = []
        for library in needed:
            offsets.append(len(strtab))
            strtab += library.encode() + b"\0"
        dynamic = b"".join(struct.pack("<qQ", 1, offset) for offset in offsets) + struct.pack("<qQ", 0, 0)
        strtab_at = 64 + len(body)
        dynamic_at = strtab_at + len(strtab)
        sections_at = dynamic_at + len(dynamic)
        header = bytearray(64)
        header[:4] = b"\x7fELF"
        header[4] = 2
        header[5] = 1
        header[18:20] = machine.to_bytes(2, "little")
        header[0x28:0x30] = sections_at.to_bytes(8, "little")
        header[0x3A:0x3C] = (64).to_bytes(2, "little")
        header[0x3C:0x3E] = (3).to_bytes(2, "little")

        def section(kind, offset, size, link):
            return struct.pack("<IIQQQQIIQQ", 0, kind, 0, 0, offset, size, link, 0, 0, 0)

        sections = section(0, 0, 0, 0) + section(3, strtab_at, len(strtab), 0) + section(6, dynamic_at, len(dynamic), 1)
        return bytes(header) + body + strtab + dynamic + sections

    @staticmethod
    def _vendor_apex(module, payload=b""):
        name = module.encode()
        data = io.BytesIO()
        with zipfile.ZipFile(data, "w") as apex:
            apex.writestr("apex_manifest.pb", b"\x0a" + bytes([len(name)]) + name + b"\x10\x01")
            apex.writestr("apex_payload.img", b"\0" * 64 + payload + b"\0" * 64)
        return data.getvalue()

    def _framework(self, root, machine=62, needed=None):
        folder = root / "framework"
        contents = {name: self._elf(machine, body=b"patched " + name.encode()) for name in make_image.FRAMEWORK_FILES}
        contents[make_image.KEYMINT_BINARY] = self._elf(machine, self.NEEDED if needed is None else needed,
                                                        b"dsa-keymint")
        contents["VENDOR/lib64/libssl.so"] = self._elf(machine, ["libcrypto.so", "libc.so"], b"libssl")
        contents.update(self.FRAGMENTS)
        files = {}
        for name, data in contents.items():
            (folder / name).parent.mkdir(parents=True, exist_ok=True)
            (folder / name).write_bytes(data)
            files[name] = {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
        (folder / "framework.json").write_text(json.dumps({
            "android": "android16", "android_major": 16, "build_id": "15581820", "release": "bp4a",
            "arch": "x86_64", "version": "16-0123456789ab", "files": files}))
        return folder

    def _source(self, root):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type surfaceflinger)\n")
            archive.writestr("SYSTEM/build.prop", "ro.debuggable=1\n")
            archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/hw 0 2000 751 capabilities=0x0\n")
            archive.writestr("VENDOR/etc/selinux/vendor_file_contexts",
                             "/(vendor|system/vendor)/bin/hw/android\\.hardware\\.security\\.keymint-service"
                             "   u:object_r:hal_keymint_default_exec:s0\n")
            for name in make_image.FRAMEWORK_FILES:
                archive.writestr(name, self._elf(62, body=b"published " + name.encode()))
            for name in self.VENDOR_LIBRARIES:
                archive.writestr(name, self._elf(62))
            archive.writestr(self.APEX, self._vendor_apex(
                self.MODULE, self.FRAGMENTS["VENDOR/etc/vintf/manifest/android.hardware.security.keymint-service.xml"]))
        return source

    def _image(self, root):
        payloads, description = make_image.checked_framework(self._framework(root), "15581820", 16, "x86_64")
        modified = root / "modified.zip"
        make_image.modify(self._source(root), modified, framework=payloads)
        manifest = {"arch": "x86_64", "source": {"build_id": "15581820"},
                    "kernel_cmdline": make_image.kernel_cmdline("blkdevparts=x:1@0(misc)", keymint=True),
                    "framework": make_image.framework_entry(description)}
        return payloads, modified, manifest

    def test_fr36_the_keymint_is_installed_as_vendor_files_in_the_apexs_domain(self):
        with tempfile.TemporaryDirectory() as tmp:
            payloads, modified, _ = self._image(Path(tmp))
            self.assertEqual(sorted(payloads), sorted(make_image.FRAMEWORK_FILES + make_image.KEYMINT_FILES))
            with zipfile.ZipFile(modified) as archive:
                for name in make_image.KEYMINT_FILES:
                    self.assertEqual(archive.read(name), payloads[name], name)
                rc = archive.read(make_image.KEYMINT_RC).decode()
                contexts = archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode().splitlines()
                fs_config = archive.read("META/vendor_filesystem_config.txt").decode().splitlines()
            # The APEX's service, started as it was, from the vendor partition; the user nobody
            # alone may read the host's key.
            self.assertIn("service vendor.keymint-default /vendor/bin/hw/dsa-keymint\n", rc)
            for line in ("class early_hal", "user nobody", "group nobody"):
                self.assertIn(f"    {line}\n", rc)
            # The label the APEX gave its binary, so init starts it in hal_keymint_default.
            self.assertIn("/vendor/bin/hw/dsa-keymint u:object_r:hal_keymint_default_exec:s0", contexts)
            self.assertIn("vendor/bin/hw/dsa-keymint 0 2000 755 capabilities=0x0", fs_config)
            self.assertIn("vendor/lib64/libssl.so 0 0 644 capabilities=0x0", fs_config)
            self.assertIn("vendor/etc/init/dsa-keymint.rc 0 0 644 capabilities=0x0", fs_config)
            for name in self.FRAGMENTS:
                self.assertIn("vendor/" + name.split("/", 1)[1] + " 0 0 644 capabilities=0x0", fs_config)

    def test_fr36_no_keymint_apex_is_selected_beside_the_keymint(self):
        selected = "androidboot.vendor.apex.com.android.hardware.keymint=com.android.hardware.keymint.rust_nonsecure"
        cmdline = make_image.kernel_cmdline("blkdevparts=x:1@0(misc)", keymint=True).split()
        self.assertIn("androidboot.vendor.apex.com.android.hardware.keymint=none", cmdline)
        self.assertNotIn(selected, cmdline)
        # The other selections stay.
        self.assertIn("androidboot.vendor.apex.com.android.hardware.gatekeeper=com.android.hardware.gatekeeper.nonsecure",
                      cmdline)
        # An image without the KeyMint keeps the APEX.
        self.assertIn(selected, make_image.kernel_cmdline("blkdevparts=x:1@0(misc)").split())

    def test_fr36_one_keymint_declares_each_instance(self):
        with tempfile.TemporaryDirectory() as tmp:
            _, modified, manifest = self._image(Path(tmp))
            with zipfile.ZipFile(modified) as archive:
                names = archive.namelist()
                self.assertIn(self.APEX, names)
                self.assertEqual(make_image.vendor_vintf_problems(names, archive.read, manifest["kernel_cmdline"]), [])
                # Were the APEX still selected, it would declare the KeyMint a second time.
                apex = make_image.kernel_cmdline("blkdevparts=x:1@0(misc)")
                problems = make_image.vendor_vintf_problems(names, archive.read, apex)
            self.assertTrue(any("IKeyMintDevice/default" in p for p in problems), problems)

    def test_fr36_check_image_finds_the_keymint_in_the_image(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _, modified, manifest = self._image(root)
            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(make_image.check_framework(manifest, archive.namelist(), archive.read), [])
                # The APEX selected again on the command line.
                selected = dict(manifest, kernel_cmdline=make_image.kernel_cmdline("blkdevparts=x:1@0(misc)"))
                problems = make_image.check_framework(selected, archive.namelist(), archive.read)
                self.assertTrue(any("keymint=none" in p for p in problems), problems)
                self.assertTrue(any(self.APEX in p and "active" in p for p in problems), problems)
            # An image without DSA's KeyMint, as the build made it.
            with zipfile.ZipFile(self._source(root)) as archive:
                problems = make_image.check_framework(manifest, archive.namelist(), archive.read)
            for name in make_image.KEYMINT_FILES + [make_image.KEYMINT_RC]:
                self.assertTrue(any(name in p for p in problems), name)
            self.assertTrue(any("hal_keymint_default_exec" in p for p in problems), problems)

    def test_fr36_check_image_finds_another_keymint_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            _, modified, manifest = self._image(Path(tmp))
            changed = Path(tmp) / "changed.zip"
            with zipfile.ZipFile(modified) as source, zipfile.ZipFile(changed, "w") as out:
                for info in source.infolist():
                    data = source.read(info.filename)
                    if info.filename == make_image.KEYMINT_BINARY:
                        data = self._elf(62, self.NEEDED, b"the APEX's binary")
                    out.writestr(info, data)
            with zipfile.ZipFile(changed) as archive:
                problems = make_image.check_framework(manifest, archive.namelist(), archive.read)
            self.assertTrue(any(make_image.KEYMINT_BINARY in p and "not the framework build's" in p
                                for p in problems), problems)

    def test_fr36_a_keymint_needing_a_library_the_vendor_lacks_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            framework = self._framework(root, needed=self.NEEDED + ["libkeymint_extra.so"])
            payloads, _ = make_image.checked_framework(framework, "15581820", 16, "x86_64")
            with self.assertRaisesRegex(ValueError, "needs libkeymint_extra.so"):
                make_image.modify(self._source(root), root / "modified.zip", framework=payloads)
        self.assertEqual(make_image.elf_needed(self._elf(62, ["liba.so", "libb.so"])), ["liba.so", "libb.so"])
        self.assertIsNone(make_image.elf_needed(b"not an ELF file"))

    def test_fr36_a_framework_with_part_of_the_keymint_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            folder = self._framework(root)
            description = json.loads((folder / "framework.json").read_text())
            del description["files"]["VENDOR/lib64/libssl.so"]
            (folder / "framework.json").write_text(json.dumps(description))
            with self.assertRaisesRegex(SystemExit, "VENDOR/lib64/libssl.so"):
                make_image.checked_framework(folder, "15581820", 16, "x86_64")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaisesRegex(SystemExit, "dsa-keymint is built for ELF machine 183"):
                make_image.checked_framework(self._framework(root, machine=183), "15581820", 16, "x86_64")

    def test_fr36_the_keymint_fragments_declare_every_instance_it_registers(self):
        # kmr_hal's ALL_HALS: the service registers these four, and servicemanager refuses an
        # undeclared one.
        declared = set()
        for data in self.FRAGMENTS.values():
            declared |= make_image.vintf_instances(data)
        self.assertEqual(sorted(declared), sorted(make_image.KEYMINT_INSTANCES))
        self.assertEqual(make_image.DSA_SERVED_INSTANCES[make_image.KEYMINT_BINARY],
                         ("aidl", "android.hardware.security.keymint", "IKeyMintDevice", "default"))


class RootElevationImageTests(unittest.TestCase):
    """The guest image's side of root elevation: the su client's label, the elevation helper's
    domain and sockets, and the su guard that hides su from every app the host did not allow."""

    HERE = Path(__file__).parent
    POLICY = (Path(__file__).parent / "sepolicy" / "su.cil").read_text()
    RELAY = (Path(__file__).parents[1] / "channeld" / "src" / "su_relay.rs").read_text()

    def _modify(self, root, channeld=True, plat_file_contexts="/system/bin/sh u:object_r:shell_exec:s0\n"):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            archive.writestr("SYSTEM/etc/selinux/plat_file_contexts", plat_file_contexts)
            archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
            archive.writestr("META/file_contexts.bin", b"\x8a\xff\x7c\xf9 compiled")
            archive.writestr("META/filesystem_config.txt", "system/bin/sh 0 0 755 capabilities=0x0\n")
            archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
        daemon = None
        client = None
        if channeld:
            daemon = root / "dsa-channeld"
            daemon.write_bytes(b"daemon")
            client = root / "su"
            client.write_bytes(b"client")
        modified = root / "modified.zip"
        make_image.modify(source, modified, channeld=daemon, su_client=client)
        return zipfile.ZipFile(modified)

    def _rules(self, text):
        """(kind, source, target, class, permissions) of every allow, dontaudit and
        typetransition rule in `text`, comments aside."""
        rules = []
        for line in text.splitlines():
            line = line.strip()
            m = re.match(r"\((allow|dontaudit)\s+(\S+)\s+(\S+)\s+\((\S+)\s+\(([^)]*)\)\)\)$", line)
            if m:
                rules.append((m.group(1), m.group(2), m.group(3), m.group(4), set(m.group(5).split())))
            m = re.match(r"\(typetransition\s+(\S+)\s+(\S+)\s+(\S+)\s+(\S+)\)$", line)
            if m:
                rules.append(("typetransition", m.group(1), m.group(2), m.group(3), {m.group(4)}))
        return rules

    def _relay_paths(self):
        """The su paths the daemon's su relay tells the kernel's su guard to watch."""
        listed = re.search(r"pub const SU_PATHS: \[&str; \d+\] = \[([^\]]*)\]", self.RELAY)
        self.assertIsNotNone(listed, "su_relay.rs no longer lists SU_PATHS")
        return re.findall(r'"(/[^"]+)"', listed.group(1))

    def test_fr35_the_image_carries_root_elevations_policy_with_the_daemon(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            names = archive.namelist()
            self.assertEqual(make_image.root_elevation_problems(names, archive.read), [])
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            for domain in ["dsa_su", "dsa_su_root"]:
                self.assertIn(f"(typeattributeset domain ({domain}))", policy)
            plat_contexts = archive.read("SYSTEM/etc/selinux/plat_file_contexts").decode().splitlines()
            self.assertIn("/system/bin/sh u:object_r:shell_exec:s0", plat_contexts)
            self.assertIn("/system/bin/su u:object_r:dsa_su_exec:s0", plat_contexts)
            # The system image is labelled from file_contexts.bin, not from plat_file_contexts.
            self.assertIn("/system/bin/su u:object_r:dsa_su_exec:s0",
                          archive.read("META/file_contexts.bin").decode().splitlines())
            self.assertIn("vendor.dsa.root_elevation u:object_r:dsa_root_elevation_prop:s0 exact bool",
                          archive.read("VENDOR/etc/selinux/vendor_property_contexts").decode().splitlines())

    def test_fr35_without_the_daemon_the_image_has_no_root_elevation(self):
        # The su client's type is declared with the daemon's policy; a label naming it in an
        # image without that policy would fail to load.
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp), channeld=False) as archive:
            policy = archive.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
            self.assertNotIn("dsa_su", policy)
            self.assertNotIn("dsa_su_exec", archive.read("SYSTEM/etc/selinux/plat_file_contexts").decode())

    def test_fr35_the_su_clients_label_replaces_one_the_build_already_has(self):
        # Two specifications for one path conflict, so the build's own line goes.
        text = make_image.update_plat_file_contexts(
            "/system/bin/sh u:object_r:shell_exec:s0\n/system/bin/su u:object_r:su_exec:s0\n")
        self.assertEqual(text.splitlines(), ["/system/bin/sh u:object_r:shell_exec:s0",
                                             "/system/bin/su u:object_r:dsa_su_exec:s0"])
        # AOSP's own su keeps its label, which apps may not run.
        kept = make_image.update_plat_file_contexts("/system/xbin/su u:object_r:su_exec:s0\n")
        self.assertIn("/system/xbin/su u:object_r:su_exec:s0", kept.splitlines())

    def test_fr35_the_su_client_is_where_the_su_guard_watches(self):
        # The guard hides only the inodes the relay names; a client anywhere else would be
        # visible to every app.
        self.assertIn(make_image.SU_CLIENT_PATH, self._relay_paths())

    def test_fr35_the_image_installs_the_unprivileged_su_client(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "source.zip"
            with zipfile.ZipFile(source, "w") as archive:
                archive.writestr("SYSTEM/bin/su", b"old su")
                archive.writestr("SYSTEM/xbin/su", b"aosp setuid su")
                archive.writestr(
                    "META/filesystem_config.txt",
                    "system/bin/su 0 0 6755 capabilities=0x0\n"
                    "system/xbin 0 2000 750 capabilities=0x0\n"
                    "system/xbin/su 0 2000 4750 capabilities=0x0\n",
                )
            daemon = root / "dsa-channeld"
            client = root / "su"
            daemon.write_bytes(b"daemon")
            client.write_bytes(b"unprivileged client")
            modified = root / "modified.zip"
            make_image.modify(source, modified, channeld=daemon, su_client=client)
            with zipfile.ZipFile(modified) as archive:
                self.assertEqual(archive.read("SYSTEM/bin/su"), b"unprivileged client")
                self.assertEqual(archive.namelist().count("SYSTEM/bin/su"), 1)
                self.assertNotIn("SYSTEM/xbin/su", archive.namelist())
                config = archive.read("META/filesystem_config.txt").decode().splitlines()
                self.assertIn("system/bin/su 0 0 755 capabilities=0x0", config)
                self.assertNotIn("system/bin/su 0 0 6755 capabilities=0x0", config)
                self.assertIn("system/xbin 0 2000 755 capabilities=0x0", config)
                self.assertNotIn("system/xbin 0 2000 750 capabilities=0x0", config)
                self.assertNotIn("system/xbin/su 0 2000 4750 capabilities=0x0", config)

    def test_fr35_an_app_not_allowed_sees_no_su_from_boot(self):
        # The guard does nothing until something writes it, and the helper runs only while root
        # elevation is on. init hides every su the image can have on its own, before zygote
        # starts. A system script runs the writes as init, not vendor_init.
        rc = (self.HERE / "dsa-su-guard.rc").read_text()
        start = rc.index("on post-fs-data\n")
        block = rc[start:rc.index("\n\n", start)].splitlines()
        system_paths = [path for path in self._relay_paths() if path.startswith("/system/")]
        self.assertTrue(system_paths)
        writes = [line.strip() for line in block[1:]]
        for path in system_paths:
            self.assertIn(f'write /sys/kernel/security/dsa_su/control "path {path}"', writes)
        # Enabled last: with no uid allowed, every task gets ENOENT for the watched paths.
        self.assertEqual(writes[-1], "write /sys/kernel/security/dsa_su/control enable")
        self.assertNotIn("allow", " ".join(writes))
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            self.assertEqual(archive.read("SYSTEM/etc/init/dsa-su-guard.rc").decode(), rc)
            self.assertNotIn("/sys/kernel/security/dsa_su/control",
                             archive.read(make_image.CHANNELD_RC).decode())
            files = {name: archive.read(name) for name in archive.namelist()}
            self.assertIn("system/etc/init/dsa-su-guard.rc 0 0 644 capabilities=0x0",
                          files[make_image.SYSTEM_FS_CONFIG].decode().splitlines())
            del files[make_image.SU_GUARD_RC]
            self.assertTrue(any("su is not hidden at boot" in problem for problem in
                                make_image.root_elevation_problems(list(files), files.__getitem__)))

    def test_fr35_the_helper_runs_only_while_root_elevation_is_on(self):
        rc = (self.HERE / "dsa-channeld.rc").read_text()
        start = rc.index(make_image.SU_HELPER_SERVICE)
        service = rc[start:rc.index("\n\n", start)].splitlines()
        options = [line.strip() for line in service[1:]]
        self.assertIn("user root", options)
        self.assertIn("seclabel u:r:dsa_su:s0", options)
        self.assertIn("disabled", options)
        # The sockets carry the helper's own context (init's default), which apps and the daemon
        # may connect to; their files take the labels vendor_file_contexts gives their paths.
        self.assertIn("socket dsa_su stream 0666 root root", options)
        self.assertIn("socket dsa_su_relay seqpacket 0660 root system", options)
        contexts = make_image.update_vendor_file_contexts("", channeld=True).splitlines()
        self.assertIn("/dev/socket/dsa_su u:object_r:dsa_su_socket:s0", contexts)
        self.assertIn("/dev/socket/dsa_su_relay u:object_r:dsa_su_relay_socket:s0", contexts)
        self.assertNotIn("dsa_su", make_image.update_vendor_file_contexts("", channeld=False))
        self.assertEqual(Path(make_image.SU_SOCKET).name, "dsa_su")
        self.assertEqual(Path(make_image.SU_RELAY_SOCKET).name, "dsa_su_relay")
        self.assertIn("on property:vendor.dsa.root_elevation=1\n    start dsa_su", rc)
        self.assertIn("on property:vendor.dsa.root_elevation=0\n    stop dsa_su", rc)
        # Nothing else starts it.
        self.assertEqual(rc.count("start dsa_su\n"), 1)

    def test_fr35_apps_reach_the_helper_only_through_its_socket(self):
        apps = {"appdomain", "untrusted_app_all", "untrusted_app", "platform_app", "priv_app", "system_app"}
        granted = {(target, cls, frozenset(perms)) for kind, source, target, cls, perms in self._rules(self.POLICY)
                   if kind == "allow" and source in apps}
        self.assertEqual(granted, {
            # Running the su client, in the app's own domain.
            ("dsa_su_exec", "file", frozenset({"read", "open", "getattr", "map", "execute", "execute_no_trans"})),
            # Its socket, and the helper behind it.
            ("dsa_su_socket", "sock_file", frozenset({"write"})),
            ("dsa_su", "unix_stream_socket", frozenset({"connectto"})),
        })
        # No app changes domain by running su: it gains nothing by itself.
        for kind, source, target, cls, perms in self._rules(self.POLICY):
            if kind == "typetransition":
                self.assertNotIn(source, apps)

    def test_fr35_adb_shell_asks_for_root_like_an_app(self):
        # adb shell gets exactly what an app gets: the su client, its socket and the helper.
        granted = {(target, cls, frozenset(perms)) for kind, source, target, cls, perms in self._rules(self.POLICY)
                   if kind == "allow" and source == "shell"}
        self.assertEqual(granted, {
            ("dsa_su_exec", "file", frozenset({"read", "open", "getattr", "map", "execute", "execute_no_trans"})),
            ("dsa_su_socket", "sock_file", frozenset({"write"})),
            ("dsa_su", "unix_stream_socket", frozenset({"connectto"})),
        })
        for kind, source, target, cls, perms in self._rules(self.POLICY):
            if kind == "typetransition":
                self.assertNotEqual(source, "shell")

    def test_fr35_only_the_helper_enters_the_root_domain(self):
        rules = self._rules(self.POLICY)
        entries = {source for kind, source, target, cls, perms in rules
                   if (kind == "typetransition" and perms == {"dsa_su_root"})
                   or (kind == "allow" and target == "dsa_su_root" and cls == "process"
                       and perms & {"transition", "dyntransition"})}
        self.assertEqual(entries, {"dsa_su"})
        # Only through a shell, which runs the approved command.
        self.assertIn(("typetransition", "dsa_su", "shell_exec", "process", {"dsa_su_root"}), rules)
        self.assertIn("(typepermissive dsa_su_root)", self.POLICY)
        # The helper itself stays enforcing.
        self.assertNotIn("(typepermissive dsa_su)", self.POLICY)

    def test_fr35_services_take_the_pipes_and_callbacks_of_an_approved_root_command(self):
        # Issue #387: `su -c dumpsys SurfaceFlinger` failed with FAILED_TRANSACTION, since
        # SurfaceFlinger (enforcing) was refused the pipe dumpsys made in dsa_su_root
        # ("surfaceflinger dsa_su_root fd use" denied).
        rules = self._rules(self.POLICY)
        self.assertIn(("allow", "domain", "dsa_su_root", "fd", {"use"}), rules)
        self.assertIn(("allow", "domain", "dsa_su_root", "fifo_file", {"write", "getattr"}), rules)
        # `cmd` passes callbacks the service calls back on; init, as in AOSP, is left out.
        self.assertIn(("allow", "dsa_su_root_callers", "dsa_su_root", "binder", {"call", "transfer"}), rules)
        self.assertIn("(typeattributeset dsa_su_root_callers (and (domain) (not (init))))", self.POLICY)
        # None of it lets another domain into the root domain or act on its processes.
        for kind, source, target, cls, perms in rules:
            if kind == "allow" and target == "dsa_su_root" and source != "dsa_su":
                self.assertNotEqual(cls, "process", (source, perms))

    def test_fr35_only_init_and_the_helper_write_the_su_guard(self):
        writers = {source for kind, source, target, cls, perms in self._rules(self.POLICY)
                   if kind == "allow" and target == "dsa_su_control_file" and cls == "file"
                   and perms & {"write", "append"}}
        self.assertEqual(writers, {"init", "dsa_su"})
        self.assertIn('(genfscon securityfs "/dsa_su" (u object_r dsa_su_control_file ((s0) (s0))))', self.POLICY)

    def test_fr35_only_the_daemon_reaches_the_helpers_link_to_the_host(self):
        rules = self._rules(self.POLICY)
        relay = {source for kind, source, target, cls, perms in rules
                 if kind == "allow" and target == "dsa_su_relay_socket"}
        # The helper touches its own socket's file, to say that it listens.
        self.assertEqual(relay, {"dsa_channeld", "dsa_su"})
        connects = {source for kind, source, target, cls, perms in rules
                    if kind == "allow" and target == "dsa_su" and cls == "unix_stream_socket"
                    and "connectto" in perms and source not in {"untrusted_app_all", "shell"}}
        self.assertEqual(connects, {"dsa_channeld"})
        setters = {source for kind, source, target, cls, perms in rules
                   if kind == "allow" and target == "dsa_root_elevation_prop" and cls == "property_service"}
        self.assertEqual(setters, {"dsa_channeld"})

    def test_fr35_the_helper_holds_no_part_of_the_control_channel(self):
        # The host's decision reaches the helper only through the daemon: the helper may not
        # read the boot's secret or open the host's device itself.
        for kind, source, target, cls, perms in self._rules(self.POLICY):
            if kind == "allow" and source == "dsa_su":
                self.assertNotEqual(target, "dsa_host_control_device")
                self.assertNotEqual(target, "proc_bootconfig")
                self.assertNotIn("dsa_channel_service", target)

    def test_fr35_check_image_finds_what_root_elevation_lacks(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            files = {name: archive.read(name) for name in archive.namelist()}
        policy = files["SYSTEM/etc/selinux/plat_sepolicy.cil"].decode()
        # A rule gone, another domain let into the root domain, another writer of the guard.
        files["SYSTEM/etc/selinux/plat_sepolicy.cil"] = (
            policy.replace("(allow untrusted_app_all dsa_su (unix_stream_socket (connectto)))\n", "")
            + "(typetransition untrusted_app shell_exec process dsa_su_root)\n"
            + "(allow dsa_channeld dsa_su_control_file (file (write open)))\n"
            + "(allow system_server dsa_root_elevation_prop (property_service (set)))\n"
        ).encode()
        files["META/file_contexts.bin"] = b"/system/bin/sh u:object_r:shell_exec:s0\n"
        del files["SYSTEM/bin/su"]
        files["SYSTEM/xbin/su"] = b"aosp su"
        files[make_image.SYSTEM_FS_CONFIG] = (
            b"system/xbin 0 2000 750 capabilities=0x0\n"
            b"system/xbin/su 0 2000 4750 capabilities=0x0\n"
        )
        rc = files[make_image.CHANNELD_RC].decode()
        files[make_image.CHANNELD_RC] = "\n".join(
            line for line in rc.splitlines() if line != "    seclabel u:r:dsa_su:s0"
        ).encode()
        problems = make_image.root_elevation_problems(list(files), files.__getitem__)
        expected = [
            "SYSTEM/bin/su is missing",
            "SYSTEM/xbin/su is in the image",
            "apps cannot connect to the elevation helper",
            "untrusted_app may enter dsa_su_root",
            "dsa_channeld may write the su guard",
            "system_server may start the elevation helper",
            "META/file_contexts.bin does not label /system/bin/su dsa_su_exec",
            'lacks "seclabel u:r:dsa_su:s0"',
            "does not make system/xbin mode 755",
            "still lists system/xbin/su",
        ]
        for text in expected:
            self.assertTrue(any(text in p for p in problems), (text, problems))
        self.assertEqual(len(problems), len(expected), problems)

    def test_fr35_the_policy_has_only_rules_the_tests_can_read(self):
        # Every statement is one the checks above parse, so none slips past them.
        for line in self.POLICY.splitlines():
            line = line.strip()
            if not line or line.startswith(";"):
                continue
            self.assertTrue(
                re.match(r"\((type|roletype|typeattribute|typeattributeset|typepermissive|genfscon)\s", line)
                or self._rules(line),
                line,
            )


class TerminalImageTests(unittest.TestCase):
    """The guest image's side of the host's terminal: the shell host init starts while the host
    has a shell open, and the policy it runs under."""

    HERE = Path(__file__).parent
    POLICY = (Path(__file__).parent / "sepolicy" / "terminal.cil").read_text()

    @staticmethod
    def _allowed(policy, source, target, kind):
        """What the policy's allow rules let `source` do with `target` as a `kind`."""
        rules = re.findall(rf"\(allow\s+{source}\s+{target}\s+\({kind}\s+\(([^()]*)\)\)\)", policy)
        return {word for rule in rules for word in rule.split()}

    def test_fr46_the_shell_host_is_the_shell_user_from_its_start(self):
        rc = (self.HERE / "dsa-channeld.rc").read_text()
        start = rc.index("service dsa_shell ")
        service = [line.strip() for line in rc[start:rc.index("\n\n", start)].splitlines()]
        # Through /system/bin/sh, the one program init may enter the shell domain by.
        self.assertEqual(service[0],
                         'service dsa_shell /system/bin/sh -c "exec /vendor/bin/dsa-channeld --shell-host"')
        self.assertIn("user shell", service)
        self.assertIn("seclabel u:r:shell:s0", service)
        self.assertIn("disabled", service)
        self.assertIn(f"on property:{make_image.SHELL_PROPERTY}=1\n    start dsa_shell\n", rc)
        self.assertIn(f"on property:{make_image.SHELL_PROPERTY}=0\n    stop dsa_shell\n", rc)
        self.assertEqual(rc.count("start dsa_shell\n"), 1)

    def test_fr46_the_shell_stays_in_androids_own_enforcing_domain(self):
        rules = [line for line in self.POLICY.splitlines() if line and not line.startswith(";")]
        self.assertFalse([line for line in rules if "typepermissive" in line or "typetransition" in line])
        self.assertEqual(re.findall(r"\(type\s+(\S+)\)", "\n".join(rules)),
                         ["dsa_shell_prop", "dsa_shell_socket"])

    # What each release's own sources say of what the shell host rests on, read at the commits
    # framework-lock.json pins: the names of the groups (system/core's
    # android_filesystem_config.h), the policy's types and attributes (system/sepolicy's public
    # folder), and the one program init enters the shell domain by (private/init.te's
    # domain_trans(init, shell_exec, shell)). None of it differs between the processors.
    PLATFORM_BY_ANDROID = {
        release: {
            "groups": {"shell", "adb", "log", "input", "inet", "net_bt", "net_bt_admin", "sdcard_r",
                       "sdcard_rw", "net_bw_stats", "readproc", "uhid", "ext_data_rw", "ext_obb_rw",
                       "readtracefs"},
            # adb shell's groups, from the adb daemon's main.cpp.
            "adb_shell": ["adb", "log", "input", "inet", "net_bt", "net_bt_admin", "sdcard_r", "sdcard_rw",
                          "net_bw_stats", "readproc", "uhid", "ext_data_rw", "ext_obb_rw", "readtracefs"],
            "policy": {"shell", "vendor_init", "property_type", "vendor_property_type", "file_type"},
            "shell_entry": "/system/bin/sh",
        }
        for release in ("16", "17")
    }

    def test_fr46_the_shell_host_fits_every_android_release_and_processor(self):
        # init refuses a service that names a group the release does not have, and a rule naming
        # a type it does not declare stops its whole policy compiling.
        supported = json.loads((self.HERE.parents[1] / "android-versions.json").read_text())
        self.assertEqual(sorted(self.PLATFORM_BY_ANDROID),
                         sorted(str(m) for m in supported["supported_majors"]),
                         "give every supported Android release its names here")
        rc = (self.HERE / "dsa-channeld.rc").read_text()
        start = rc.index("service dsa_shell ")
        service = [line.split() for line in rc[start:rc.index("\n\n", start)].splitlines()]
        groups = next(words[1:] for words in service if words[0] == "group")
        rules = "\n".join(line for line in self.POLICY.splitlines() if not line.startswith(";"))
        own = "\n".join(path.read_text() for path in (self.HERE / "sepolicy").glob("*.cil"))
        declared = set(re.findall(r"\(type\s+(\S+)\)", own))
        named = {name for rule in re.findall(r"\(allow\s+(\S+)\s+(\S+)", rules) for name in rule}
        named |= set(re.findall(r"\(typeattributeset\s+(\S+)", rules))
        for release, platform in self.PLATFORM_BY_ANDROID.items():
            for arch in make_image.ARCHES:
                with self.subTest(android=release, arch=arch):
                    self.assertLessEqual(set(groups), platform["groups"])
                    self.assertEqual(groups, ["shell"] + platform["adb_shell"])
                    self.assertLessEqual(named - declared, platform["policy"])
                    self.assertEqual(service[0][2], platform["shell_entry"])
                    # The service and its policy name no processor: both images carry the same.
                    for name in make_image.ARCHES:
                        self.assertNotIn(name, " ".join(sum(service, [])) + rules)

    def test_fr46_every_release_and_processors_image_carries_the_shell_host(self):
        for release in self.PLATFORM_BY_ANDROID:
            for arch in make_image.ARCHES:
                with self.subTest(android=release, arch=arch), tempfile.TemporaryDirectory() as tmp:
                    source = Path(tmp) / "target-files.zip"
                    with zipfile.ZipFile(source, "w") as archive:
                        archive.writestr("SYSTEM/build.prop", f"ro.build.version.release={release}\n")
                        archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil",
                                         "(type init)\n(type shell)\n(type vendor_init)\n")
                        archive.writestr("SYSTEM/etc/selinux/plat_file_contexts",
                                         "/system/bin/sh u:object_r:shell_exec:s0\n")
                        archive.writestr("VENDOR/etc/selinux/vendor_file_contexts",
                                         "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
                        archive.writestr("META/file_contexts.bin", b"\x8a\xff\x7c\xf9 compiled")
                        archive.writestr("META/filesystem_config.txt", "system/bin/sh 0 0 755 capabilities=0x0\n")
                        archive.writestr("META/vendor_filesystem_config.txt",
                                         "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
                    daemon = Path(tmp) / "dsa-channeld"
                    daemon.write_bytes(b"\x7fELF\x02\x01" + bytes(12)
                                       + struct.pack("<H", make_image.ARCHES[arch]["elf_machine"]) + bytes(44))
                    modified = Path(tmp) / "modified.zip"
                    make_image.modify(source, modified, channeld=daemon, arch=arch)
                    with zipfile.ZipFile(modified) as image:
                        policy = image.read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
                        scripts = "".join(image.read(name).decode() for name in image.namelist()
                                          if name.endswith("dsa-channeld.rc"))
                        self.assertEqual(image.read("VENDOR/bin/dsa-channeld"), daemon.read_bytes())
                        contexts = image.read("VENDOR/etc/selinux/vendor_file_contexts")
                    self.assertIn("service dsa_shell /system/bin/sh ", scripts)
                    self.assertEqual(policy.count("(type dsa_shell_prop)"), 1)
                    self.assertIn("accept", self._allowed(policy, "dsa_channeld", "shell",
                                                          "unix_stream_socket"))
                    self.assertIn(b"/dev/socket/dsa_shell u:object_r:dsa_shell_socket:s0", contexts.splitlines())

    def test_fr46_the_shell_is_handed_its_connection_and_opens_none(self):
        # What the platform's neverallows of both releases keep to a few domains is to connect a
        # vsock socket, not to use one that was handed over.
        for kind in ("unix_stream_socket", "vsock_socket"):
            allowed = self._allowed(self.POLICY, "shell", "dsa_channeld", kind)
            self.assertLessEqual({"read", "write", "shutdown"}, allowed, kind)
            self.assertFalse({"create", "connect", "accept", "bind"} & allowed, kind)
        self.assertIn("use", self._allowed(self.POLICY, "shell", "dsa_channeld", "fd"))
        self.assertNotIn("(allow shell dsa_host", self.POLICY)
        self.assertEqual(make_image.HOST_PROGRAM_DEVICES["shell"],
                         ("dsa_host_control_device", "0600 system system"))

    def test_fr46_neither_side_connects_to_a_socket_of_the_others_domain(self):
        # system/sepolicy's private/domain.te of Android 16 (android-16.0.0_r2) and 17
        # (android-17.0.0_r1) refuses both ways (neverallow_establish_socket_comms between
        # coredomain, which shell is, and every domain that is not, as the daemon's), and lets
        # a domain use a socket that is connected already.
        for source, target in (("shell", "dsa_channeld"), ("dsa_channeld", "shell")):
            for kind in ("unix_stream_socket", "vsock_socket"):
                allowed = self._allowed(self.POLICY, source, target, kind)
                self.assertFalse({"connectto", "connect", "sendto"} & allowed, (source, kind))
        # The shell host connects within its own domain, which every domain may: the socket init
        # makes for the daemon has that label. Its file is no type of the platform's.
        rc = (self.HERE / "dsa-channeld.rc").read_text()
        start = rc.index("service dsa_channeld ")
        daemon = [line.strip() for line in rc[start:rc.index("\n\n", start)].splitlines()]
        self.assertIn("socket dsa_shell stream 0660 root shell u:r:shell:s0", daemon)
        self.assertEqual(self._allowed(self.POLICY, "shell", "dsa_shell_socket", "sock_file"), {"write"})
        self.assertEqual(re.findall(r"\(typeattributeset\s+(\S+)\s+\(dsa_shell_socket\)\)", self.POLICY),
                         ["file_type"])
        contexts = make_image.update_vendor_file_contexts("", channeld=True).splitlines()
        self.assertIn("/dev/socket/dsa_shell u:object_r:dsa_shell_socket:s0", contexts)
        source = (self.HERE.parent / "channeld" / "src" / "shell_host.rs").read_text()
        self.assertIn(f'pub const SOCKET: &str = "{make_image.SHELL_SOCKET}";', source)

    def test_fr46_only_the_daemon_starts_the_shell_host(self):
        setters = re.findall(r"\(allow\s+(\S+)\s+dsa_shell_prop\s+\(property_service", self.POLICY)
        self.assertEqual(setters, ["dsa_channeld"])
        self.assertIn(make_image.SHELL_PROPERTY_CONTEXT,
                      make_image.update_vendor_property_contexts("").splitlines())


class KeyMintKeyImageTests(unittest.TestCase):
    """The guest image's side of KeyMint's root key from the host: the daemon's mode that
    fetches it once each boot, the tmpfs folder it goes to, and the policy that lets only
    KeyMint read it."""

    HERE = Path(__file__).parent
    POLICY = (Path(__file__).parent / "sepolicy" / "channeld.cil").read_text()

    def _modify(self, root):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            archive.writestr("SYSTEM/etc/selinux/plat_file_contexts", "/system/bin/sh u:object_r:shell_exec:s0\n")
            archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
            archive.writestr("META/file_contexts.bin", b"\x8a\xff\x7c\xf9 compiled")
            archive.writestr("META/filesystem_config.txt", "system/bin/sh 0 0 755 capabilities=0x0\n")
            archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
        daemon = root / "dsa-channeld"
        daemon.write_bytes(b"daemon")
        client = root / "su"
        client.write_bytes(b"client")
        modified = root / "modified.zip"
        make_image.modify(source, modified, channeld=daemon, su_client=client)
        return zipfile.ZipFile(modified)

    def _block(self, text, first_line):
        start = text.index(first_line)
        end = text.find("\n\n", start)
        return [line.strip() for line in text[start:end if end >= 0 else len(text)].splitlines()]

    def test_fr36_keymint_root_key_is_fetched_once_before_keymint_starts(self):
        rc = (self.HERE / "dsa-channeld.rc").read_text()
        service = self._block(rc, make_image.KEYMINT_KEY_SERVICE)
        # The system group: /proc/bootconfig, where the boot's secret is, is 0440, and nobody
        # without the group cannot read the secret.
        for option in ["user nobody", "group nobody system", "seclabel u:r:dsa_keymint_key:s0", "oneshot", "disabled"]:
            self.assertIn(option, service)
        script = (self.HERE / "dsa-keymint-key.rc").read_text()
        # On init: before late-fs, where init starts KeyMint with class early_hal. First stage
        # init leaves /proc/bootconfig root's alone and init.rc gives it to the system group only
        # on boot, so the script gives it to the group before it starts the helper.
        block = self._block(script, "on init\n")
        self.assertEqual(block[1:], ["mkdir /dev/dsa_keymint 0700 nobody nobody",
                                     "chown root system /proc/bootconfig", "start dsa_keymint_key"])
        self.assertNotIn("/data", script + "\n".join(service))
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            names = archive.namelist()
            self.assertEqual(make_image.keymint_key_problems(names, archive.read), [])
            self.assertEqual(archive.read(make_image.KEYMINT_KEY_RC).decode(), script)
            self.assertIn("system/etc/init/dsa-keymint-key.rc 0 0 644 capabilities=0x0",
                          archive.read(make_image.SYSTEM_FS_CONFIG).decode().splitlines())
            self.assertIn(make_image.KEYMINT_KEY_CONTEXT,
                          archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode().splitlines())

    def test_fr36_only_keymint_reads_its_root_key(self):
        readers = re.findall(r"\(allow\s+(\S+)\s+dsa_keymint_key_file\s+\(\s*file\s+\(([^)]*)\)", self.POLICY)
        self.assertTrue(readers)
        self.assertEqual({who for who, perms in readers if "read" in perms.split()}, {"hal_keymint_server"})
        writers = {who for who, perms in readers if {"write", "create"} & set(perms.split())}
        self.assertEqual(writers, {"dsa_keymint_key"})
        # The daemon proper, which talks to every client in the guest, never holds the key.
        self.assertNotRegex(self.POLICY, r"\(allow\s+dsa_channeld\s+dsa_keymint_key_file")
        self.assertNotIn("dsa_keymint", make_image.update_vendor_file_contexts("", channeld=False))
        self.assertIn(make_image.KEYMINT_KEY_CONTEXT,
                      make_image.update_vendor_file_contexts("", channeld=True).splitlines())

    def test_fr36_check_image_names_what_the_root_key_lacks(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            files = {name: archive.read(name) for name in archive.namelist()}
        del files[make_image.KEYMINT_KEY_RC]
        rc = files[make_image.CHANNELD_RC].decode()
        files[make_image.CHANNELD_RC] = "\n".join(
            line for line in rc.splitlines()
            if line not in ("    seclabel u:r:dsa_keymint_key:s0", "    group nobody system")).encode()
        files["SYSTEM/etc/selinux/plat_sepolicy.cil"] += (
            b"\n(allow untrusted_app dsa_keymint_key_file (file (read open)))\n")
        files["VENDOR/etc/selinux/vendor_file_contexts"] = b"/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n"
        problems = make_image.keymint_key_problems(list(files), files.__getitem__)
        expected = [
            'lacks "seclabel u:r:dsa_keymint_key:s0"',
            'lacks "group nobody system"',
            "dsa-keymint-key.rc is missing",
            "vendor_file_contexts lacks",
            "lets untrusted_app read KeyMint's root key",
        ]
        for text in expected:
            self.assertTrue(any(text in p for p in problems), (text, problems))
        self.assertEqual(len(problems), len(expected), problems)

    def test_fr36_check_image_needs_bootconfig_given_to_system_before_the_helper(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            files = {name: archive.read(name) for name in archive.namelist()}
        script = files[make_image.KEYMINT_KEY_RC].decode().splitlines()
        chown = make_image.KEYMINT_BOOTCONFIG_CHOWN
        without = [line for line in script if line != chown]
        late = without + [chown]
        for lines in (without, late):
            files[make_image.KEYMINT_KEY_RC] = "\n".join(lines).encode()
            problems = make_image.keymint_key_problems(list(files), files.__getitem__)
            self.assertEqual(len(problems), 1, problems)
            self.assertIn("chown root system /proc/bootconfig", problems[0])


class DaemonPropertyTests(unittest.TestCase):
    """What the daemon's init script starts on, and the property others wait on."""

    HERE = Path(__file__).parent
    POLICY = (Path(__file__).parent / "sepolicy" / "channeld.cil").read_text()

    def _modify(self, root):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            archive.writestr("SYSTEM/etc/selinux/plat_file_contexts", "/system/bin/sh u:object_r:shell_exec:s0\n")
            archive.writestr("VENDOR/etc/selinux/vendor_file_contexts", "/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n")
            archive.writestr("META/file_contexts.bin", b"\x8a\xff\x7c\xf9 compiled")
            archive.writestr("META/filesystem_config.txt", "system/bin/sh 0 0 755 capabilities=0x0\n")
            archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
        daemon = root / "dsa-channeld"
        daemon.write_bytes(b"daemon")
        client = root / "su"
        client.write_bytes(b"client")
        modified = root / "modified.zip"
        make_image.modify(source, modified, channeld=daemon, su_client=client)
        return zipfile.ZipFile(modified)

    def _block(self, text, first_line):
        start = text.index(first_line)
        end = text.find("\n\n", start)
        return [line.strip() for line in text[start:end if end >= 0 else len(text)].splitlines()]

    def test_nfr2_the_daemons_script_triggers_on_no_services_state(self):
        # vendor_init may not read a service's state, and init drops an action that triggers
        # on one ("unexported property trigger found: init.svc.netd"), so it never runs.
        for line in (self.HERE / "dsa-channeld.rc").read_text().splitlines():
            if line.startswith("on "):
                self.assertNotIn("property:init.svc.", line)

    def test_fr26_the_hals_wait_on_the_daemons_count_of_the_hosts_device_ports(self):
        # The same names on every supported release: the HAL attributes and mediacodec are
        # AOSP's public policy on Android 16 and 17 alike, and the property is the image's own.
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        for android in supported["supported_majors"]:
            with self.subTest(android=android):
                self.assertIn(make_image.DEVICE_PORTS_PROPERTY_CONTEXT,
                              make_image.update_vendor_property_contexts("").splitlines())
                self.assertEqual(make_image.DEVICE_PORTS_PROPERTY, "vendor.dsa.device_ports")
                self.assertIn("(typeattributeset vendor_property_type (dsa_device_ports_prop))", self.POLICY)
                setters = re.findall(
                    r"\(allow\s+(\S+)\s+dsa_device_ports_prop\s+\(\s*property_service\s+\(([^)]*)\)",
                    self.POLICY)
                self.assertEqual({who for who, perms in setters if "set" in perms.split()}, {"dsa_channeld"})
                for reader in ("dsa_channeld", "hal_audio_server", "hal_camera_server", "hal_sensors_server",
                               "mediacodec"):
                    self.assertIn(f"(allow {reader} dsa_device_ports_prop (file (read open getattr map)))",
                                  self.POLICY)

    def test_nfr2_check_image_names_a_trigger_that_init_drops(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            files = {name: archive.read(name) for name in archive.namelist()}
        self.assertEqual(make_image.vendor_trigger_problems(list(files), files.__getitem__), [])
        files[make_image.CHANNELD_RC] += b"\n\non property:sys.boot_completed=1 && property:init.svc.netd=running\n"
        problems = make_image.vendor_trigger_problems(list(files), files.__getitem__)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("unexported property trigger", problems[0])


class GooglePlayDensityTests(unittest.TestCase):
    """Google Play sees a phone's density, so it delivers an app's pictures at a phone's size."""

    HERE = Path(__file__).parent

    def test_fr32_the_framework_shows_google_play_a_phones_density(self):
        # Play delivers the density splits that match the density the Play Store reads from
        # the default display's metrics. The patch shows the Play Store and Play services, and
        # them only, a display of at least 480 dpi through getDisplayInfo, so Play delivers
        # xxhdpi splits; the display, the window manager and every other app keep its density.
        framework = self.HERE.parent / "framework"
        framework_lock = make_image.framework_lock
        added = re.compile(r"^\+(?!\+\+)(.*)$", re.MULTILINE)
        for android in ("android16", "android17"):
            path = framework / "patches" / "frameworks" / "base" / android / "0006-show-google-play-a-phones-density.patch"
            patch = path.read_text()
            # Only the services build applies a Java patch, and it builds services.jar, which
            # holds DisplayManagerService.
            self.assertEqual(framework_lock.patch_paths(path),
                             ["services/core/java/com/android/server/display/DisplayManagerService.java"])
            self.assertTrue(framework_lock.java_only(path))
            code = "\n".join(added.findall(patch))
            self.assertIn('{"com.android.vending", "com.google.android.gms"}', code)
            self.assertIn("DSA_PLAY_DENSITY = android.util.DisplayMetrics.DENSITY_XXHIGH;", code)
            # The binder call apps reach is the one that changes, with the caller's uid.
            self.assertIn("return dsaShowPlayAPhoneDensity(getDisplayInfoInternal(displayId, callingUid),", code)
            self.assertRegex(patch, r"\n-\s+return getDisplayInfoInternal\(displayId, callingUid\);\n")
            # A display already as dense is reported as it is, and so is every caller that is
            # not an app.
            self.assertIn("info.logicalDensityDpi >= DSA_PLAY_DENSITY", code)
            self.assertIn("UserHandle.getAppId(callingUid) < FIRST_APPLICATION_UID", code)
            # The display's own info is copied, never changed in place: the logical display and
            # the cache hand the same object to every caller.
            self.assertIn("shown.copyFrom(info);", code)
            self.assertIn("shown.logicalDensityDpi = DSA_PLAY_DENSITY;", code)
            self.assertNotRegex(code, r"\binfo\.logicalDensityDpi\s*=[^=]")
            # Only the density changes, not the size in pixels or the physical dpi.
            self.assertEqual(re.findall(r"shown\.(\w+)\s*=[^=]", code), ["logicalDensityDpi"])
            self.assertIn("packages.getPackageUid(packageName, 0L, UserHandle.USER_SYSTEM)", code)


class HostCertificatesImageTests(KeyMintKeyImageTests):
    """The guest image's side of the root certificates a user or administrator added to the
    host: the tmpfs copies of Android's certificate folders bound over the originals before the
    zygote starts, the setup that copies them, and the policy that lets only the daemon write
    there and every domain read."""

    CACERTS_POLICY = (Path(__file__).parent / "sepolicy" / "cacerts.cil").read_text()

    # The key's tests run once, in the class they belong to.
    test_fr36_keymint_root_key_is_fetched_once_before_keymint_starts = None
    test_fr36_only_keymint_reads_its_root_key = None
    test_fr36_check_image_names_what_the_root_key_lacks = None

    def test_fr28_the_host_certificates_folders_are_bound_before_the_zygote_starts(self):
        rc = (self.HERE / "dsa-channeld.rc").read_text()
        service = self._block(rc, make_image.CACERTS_SERVICE)
        for option in ["user system", "group system", "oneshot", "disabled"]:
            self.assertIn(option, service)
        script = (self.HERE / "dsa-cacerts.rc").read_text()
        # init goes on while the certificates are copied, and waits for the copy, which ends in
        # "stopped" whatever came of it, before either bind, so the binds find whole folders.
        late = self._block(script, "on dsa-before-zygote\n")
        self.assertEqual(late, [line.strip() for line in make_image.CACERTS_SCRIPT])
        self.assertNotIn("exec_start", script)
        # A post-fs-data of its own would run after all of init.rc's.
        self.assertNotIn("\non post-fs-data", script)
        self.assertEqual(late[1], "wait_for_prop init.svc.dsa_cacerts_setup stopped")
        self.assertTrue(all(line.startswith("mount none ") for line in late[2:]), late)
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            names = archive.namelist()
            self.assertEqual(make_image.cacerts_problems(names, archive.read), [])
            self.assertEqual(archive.read(make_image.CACERTS_RC).decode(), script)
            self.assertIn("system/etc/init/dsa-cacerts.rc 0 0 644 capabilities=0x0",
                          archive.read(make_image.SYSTEM_FS_CONFIG).decode().splitlines())
            self.assertIn(make_image.CACERTS_CONTEXT,
                          archive.read("VENDOR/etc/selinux/vendor_file_contexts").decode().splitlines())

    # What late-init does from /data on, in Android 16 and in Android 17.
    LATE_INIT_BY_ANDROID = {
        "16": "on late-init\n    trigger late-fs\n    trigger post-fs-data\n    trigger load-bpf-programs\n"
              "    trigger bpf-progs-loaded\n    trigger zygote-start\n    trigger boot\n",
        "17": "on late-init\n    trigger late-fs\n    trigger post-fs-data\n    trigger load-bpf-programs\n"
              "    trigger zygote-start\n    trigger boot\n",
    }

    def test_fr28_the_binds_come_before_the_zygote_in_every_android_release(self):
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(self.LATE_INIT_BY_ANDROID), sorted(str(m) for m in supported["supported_majors"]))
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            files = {name: archive.read(name) for name in archive.namelist()}
        for android, late_init in self.LATE_INIT_BY_ANDROID.items():
            with self.subTest(android=android):
                late_init += "\non post-fs-data\n    wait_for_prop apexd.status activated\n    perform_apex_config\n"
                late_init = make_image.with_cacerts_early(late_init)
                files[make_image.INIT_RC] = make_image.with_zygote_first(late_init, True).encode()
                self.assertEqual(make_image.cacerts_problems(list(files), files.__getitem__), [])
                files[make_image.INIT_RC] = late_init.encode()
                self.assertTrue(any("in that order" in p for p in
                                    make_image.cacerts_problems(list(files), files.__getitem__)))

    def test_nfr4_the_certificates_are_copied_as_soon_as_the_apexes_are_there(self):
        for android, rc in {"17": ArmTranslationImageTests.WAITED_17, "16": ArmTranslationImageTests.WAITED_16}.items():
            with self.subTest(android=android):
                beside = make_image.with_work_beside(rc)
                made = make_image.with_cacerts_early(beside)
                before = dict(make_image.rc_sections(beside))["on post-fs-data"]
                after = dict(make_image.rc_sections(made))["on post-fs-data"]
                at = after.index("perform_apex_config") + 1
                self.assertEqual(after[at:at + 3], make_image.CACERTS_START)
                # Nothing else changes, and a second pass changes nothing.
                self.assertEqual(after[:at] + after[at + 3:], before)
                self.assertEqual(make_image.with_cacerts_early(made), made)
                # Before the two longest pieces of work that the zygote waits for as well.
                self.assertLess(at, after.index("start odsign"))
                self.assertLess(at, after.index("init_user0"))

                def problems(text):
                    files = {make_image.INIT_RC: text.encode(),
                             make_image.CACERTS_RC: (self.HERE / "dsa-cacerts.rc").read_bytes()}
                    found = make_image.cacerts_problems(list(files), files.__getitem__)
                    return [p for p in found if "copy of Android's certificates" in p or "for ever" in p
                            or "before the APEX" in p]

                self.assertEqual(problems(made), [])
                self.assertIn("does not start the copy", problems(beside)[0])
                self.assertIn("for ever", problems(beside)[1])
                start = "".join(f"    {command}\n" for command in make_image.CACERTS_START)
                early = made.replace(start, "").replace("    perform_apex_config\n", start + "    perform_apex_config\n")
                self.assertIn("before the APEX", problems(early)[0])
        # Only post-fs-data has the APEXes in place for good.
        other = "on early-init\n    perform_apex_config\n\non post-fs-data\n    exec_start apexd\n"
        self.assertEqual(make_image.with_cacerts_early(other), other)
        self.assertIn("does not start the copy", problems(other)[0])

    def test_nfr5_a_service_init_cannot_start_holds_no_boot(self):
        # init says "running" and "stopped" of a service it started and nothing of one it could
        # not, so each wait for a service of ours follows a "stopped" the script said itself.
        folder = Path(make_image.__file__).parent
        waits = 0
        for script in sorted(folder.glob("*.rc")):
            sections = make_image.rc_sections(script.read_text())
            if script.name == "dsa-cacerts.rc":
                # init.rc starts this one, and says "stopped" before it.
                sections.insert(0, ("on post-fs-data", make_image.CACERTS_START))
            waits += sum(c.startswith("wait_for_prop init.svc.dsa_") for _, commands in sections for c in commands)
            self.assertEqual(make_image.endless_waits(script.name, sections), [])
        self.assertEqual(waits, 5)
        for text in ["on a\n    start dsa_x\non b\n    wait_for_prop init.svc.dsa_x stopped\n",
                     "on a\n    start dsa_x\n    setprop init.svc.dsa_x stopped\n"
                     "on b\n    wait_for_prop init.svc.dsa_x stopped\n"]:
            problems = make_image.endless_waits("x.rc", make_image.rc_sections(text))
            self.assertEqual(len(problems), 1, problems)
            self.assertIn("for ever", problems[0])

    def test_fr28_apps_read_the_certificate_folder_android_chooses(self):
        # The bind under /apex reaches the zygote's mount namespace, so apps read the copy there
        # as Android chooses, and no VM is told to read the folder under /system instead.
        self.assertIn("    mount none /dev/dsa_cacerts/conscrypt /apex/com.android.conscrypt/cacerts bind",
                      make_image.CACERTS_SCRIPT)
        for vendor in (False, True):
            props = make_image.edit_props("ro.build.type=user\n", vendor=vendor)
            self.assertNotIn("system.certs.enabled", props)

    def test_fr28_only_the_daemon_writes_androids_system_certificates(self):
        rules = re.findall(r"\(allow\s+(\S+)\s+dsa_cacerts_file\s+\(\s*file\s+\(([^)]*)\)", self.CACERTS_POLICY)
        writers = {who for who, perms in rules if {"write", "create", "append", "unlink"} & set(perms.split())}
        self.assertEqual(writers, {"dsa_channeld"})
        readers = {who for who, perms in rules if "read" in perms.split()}
        self.assertIn("domain", readers, "every process that checks a certificate reads them")
        for rule in make_image.CACERTS_RULES:
            self.assertIn(rule, self.CACERTS_POLICY)
        self.assertNotIn("dsa_cacerts", make_image.update_vendor_file_contexts("", channeld=False))
        self.assertIn(make_image.CACERTS_CONTEXT,
                      make_image.update_vendor_file_contexts("", channeld=True).splitlines())

    def test_fr28_check_image_names_what_the_host_certificates_lack(self):
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            files = {name: archive.read(name) for name in archive.namelist()}
        del files[make_image.CACERTS_RC]
        files["SYSTEM/etc/selinux/plat_sepolicy.cil"] += (
            b"\n(allow untrusted_app dsa_cacerts_file (file (write open)))\n")
        files["VENDOR/etc/selinux/vendor_file_contexts"] = b"/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n"
        problems = make_image.cacerts_problems(list(files), files.__getitem__)
        expected = [
            "dsa-cacerts.rc is missing",
            "vendor_file_contexts lacks",
            "lets untrusted_app write Android's system certificates",
        ]
        for text in expected:
            self.assertTrue(any(text in p for p in problems), (text, problems))
        self.assertEqual(len(problems), len(expected), problems)


class OldVendorTests(unittest.TestCase):
    """The libraries for a /vendor of an older Android, which the image leaves out."""

    def test_nfr4_the_libraries_for_an_older_vendor_are_left_out(self):
        for version in (31, 34):
            for end in ("apex", "capex"):
                self.assertTrue(make_image.removed(f"SYSTEM_EXT/apex/com.android.vndk.v{version}.{end}"))
        for kept in ("SYSTEM/apex/com.android.runtime.apex", "SYSTEM_EXT/apex/com.android.compos.apex",
                     "SYSTEM_EXT/apex/com.android.vndk.current.apex", "SYSTEM_EXT/lib64/libvndksupport.so"):
            self.assertFalse(make_image.removed(kept), kept)
        key = 'name="com.android.vndk.v31.apex" public_key="PRESIGNED" private_key="PRESIGNED"'
        self.assertTrue(make_image.OLD_VENDOR_APEX_KEY.search(key))
        self.assertIsNone(make_image.OLD_VENDOR_APEX_KEY.search(key.replace("vndk.v31", "runtime")))

    def test_nfr4_check_image_refuses_a_partition_that_needs_them(self):
        def problems(**files):
            files = {name: data.encode() for name, data in files.items()}
            return make_image.old_vendor_problems(list(files), files.__getitem__)

        self.assertEqual(problems(**{"VENDOR/build.prop": "ro.vendor.api_level=202504\n",
                                     "PRODUCT/etc/build.prop": "ro.product.vndk.version=current\n"}), [])
        self.assertIn("still in the image", problems(**{"SYSTEM_EXT/apex/com.android.vndk.v33.apex": ""})[0])
        for prop in ("ro.vndk.version", "ro.product.vndk.version"):
            self.assertIn("VNDK 34", problems(**{"VENDOR/build.prop": f"a=b\n{prop}=34\n"})[0])


class PackageParserTests(unittest.TestCase):
    """The hash by which Android keeps what it parsed of the installed apps over an update."""

    FILES = {
        **{name: name.encode() for name in make_image.PACKAGE_PARSER_FILES},
        "VENDOR/etc/permissions/a.xml": b"a feature",
        "PRODUCT/etc/sysconfig/b.xml": b"b",
        "SYSTEM/etc/aconfig_flags.pb": b"flags",
        "SYSTEM/app/A/A.apk": b"an app",
        "SYSTEM/build.prop": b"ro.build.version.incremental=1\n",
        make_image.SYSTEM_FS_CONFIG: b"system/etc/dsa/package-parser 0 0 644 capabilities=0x0\n",
    }

    def _image(self, **changed):
        files = {**self.FILES, **changed}
        data = io.BytesIO()
        with zipfile.ZipFile(data, "w") as z:
            for name, content in files.items():
                z.writestr(name, content)
        return zipfile.ZipFile(data)

    def _hash(self, **changed):
        z = self._image(**changed)
        return make_image.package_parser_hash(z.infolist(), z.read)

    def test_nfr4_the_hash_is_the_same_until_something_the_parser_depends_on_changes(self):
        first = self._hash()
        self.assertRegex(first, "^[0-9a-f]{64}$")
        # Another app, another build tag: what every update has.
        self.assertEqual(self._hash(**{"SYSTEM/app/A/A.apk": b"another", "SYSTEM/build.prop": b"x"}), first)
        for name in [*make_image.PACKAGE_PARSER_FILES, "VENDOR/etc/permissions/a.xml",
                     "PRODUCT/etc/sysconfig/b.xml", "SYSTEM/etc/aconfig_flags.pb"]:
            self.assertNotEqual(self._hash(**{name: b"changed"}), first, name)
        self.assertNotEqual(self._hash(**{"ODM/etc/permissions/new.xml": b"new"}), first)

    def test_nfr4_check_image_refuses_another_parser_s_hash(self):
        good = (self._hash() + "\n").encode()
        name = make_image.PACKAGE_PARSER
        self.assertEqual(make_image.package_parser_problems(self._image(**{name: good})), [])
        self.assertIn("missing", make_image.package_parser_problems(self._image())[0])
        changed = {name: good, "SYSTEM/framework/services.jar": b"another"}
        self.assertIn("not of this image's parser", make_image.package_parser_problems(self._image(**changed))[0])
        unowned = {name: good, make_image.SYSTEM_FS_CONFIG: b""}
        self.assertIn("owner and mode", make_image.package_parser_problems(self._image(**unowned))[0])

    def test_nfr4_the_framework_reads_the_hash_where_the_image_has_it(self):
        base = Path(make_image.__file__).parents[1] / "framework/patches/frameworks/base"
        for android in ("android16", "android17"):
            patch, = (base / android).glob("0062-*.patch")
            self.assertIn(f'new File("{make_image.device_path(make_image.PACKAGE_PARSER)}")', patch.read_text())


class AppHashesImageTests(KeyMintKeyImageTests):
    """The guest image's side of the hashes of its own apps, which Android's network watchlist
    service takes from its cache instead of reading every app: the table made of the image's own
    files, and the script that never leaves an older cache in place."""

    # The key's tests run once, in the class they belong to.
    test_fr36_keymint_root_key_is_fetched_once_before_keymint_starts = None
    test_fr36_only_keymint_reads_its_root_key = None
    test_fr36_check_image_names_what_the_root_key_lacks = None

    BLUETOOTH = "SYSTEM/apex/com.android.bt.apex"
    BLUETOOTH_APP = "apex/com.android.bt/app/Bluetooth@X/Bluetooth.apk"

    def _files(self, app=b"an app", apex=b"\x0a\x0ecom.android.bt", bluetooth=b"bluetooth"):
        """The files of an image as modify() leaves them, with apps in its partitions and an APEX,
        and with what compile_apps adds: the table and the record of the APEXes."""
        with tempfile.TemporaryDirectory() as tmp, self._modify(Path(tmp)) as archive:
            files = {name: archive.read(name) for name in archive.namelist()}
        files.update({
            "SYSTEM/framework/framework-res.apk": b"resources",
            "PRODUCT/app/webview/webview.apk": app,
            "SYSTEM_EXT/priv-app/B/B.apk": b"b",
            "VENDOR/overlay/C.apk": b"c",
            self.BLUETOOTH: _apk({"apex_manifest.pb": apex}),
        })
        modules = {"com.android.bt": self.BLUETOOTH}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / self.BLUETOOTH_APP
            path.parent.mkdir(parents=True)
            path.write_bytes(bluetooth)
            table, hashed = make_image.image_apk_hashes(self._zip(files), Path(tmp), modules)
        files[make_image.APK_HASHES] = table.encode()
        files[make_image.APEX_RECORD] = json.dumps({"modules": modules, "hashed": hashed}).encode()
        files[make_image.SYSTEM_FS_CONFIG] += b"\nsystem/etc/dsa/apk-hashes 0 0 644 capabilities=0x0\n"
        return files

    @staticmethod
    def _zip(files):
        data = io.BytesIO()
        with zipfile.ZipFile(data, "w") as z:
            for name, content in files.items():
                z.writestr(name, content)
        return zipfile.ZipFile(data)

    def _table(self, files):
        return make_image.parse_apk_hash_table(files[make_image.APK_HASHES].decode())

    def test_nfr2_the_table_has_the_hash_of_every_app_of_the_image(self):
        table = self._table(self._files())
        expected = {
            "/system/framework/framework-res.apk": b"resources",
            "/product/app/webview/webview.apk": b"an app",
            "/system_ext/priv-app/B/B.apk": b"b",
            "/vendor/overlay/C.apk": b"c",
            "/" + self.BLUETOOTH_APP: b"bluetooth",
        }
        for path, data in expected.items():
            self.assertEqual(table[path], (hashlib.sha256(data).hexdigest(), len(data)), path)

    def test_nfr2_another_image_has_another_table(self):
        # The same size, so only the content tells them apart.
        first, second = self._table(self._files(app=b"an app")), self._table(self._files(app=b"an APP"))
        webview = "/product/app/webview/webview.apk"
        self.assertNotEqual(first[webview], second[webview])
        self.assertEqual({p: r for p, r in first.items() if p != webview},
                         {p: r for p, r in second.items() if p != webview})

    def test_nfr2_check_image_refuses_a_table_of_another_image(self):
        files = self._files()
        self.assertEqual(make_image.watchlist_problems(self._zip(files)), [])
        other = self._files(app=b"an APP")
        problems = make_image.watchlist_problems(self._zip({**other, make_image.APK_HASHES: files[make_image.APK_HASHES]}))
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("another hash for /product/app/webview/webview.apk", problems[0])
        # An APEX is not unpacked again: it has to be the very one the table was made from.
        problems = make_image.watchlist_problems(self._zip(
            {**files, self.BLUETOOTH: _apk({"apex_manifest.pb": b"\x0a\x0ecom.android.bt", "x": b"1"})}))
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("made from another com.android.bt", problems[0])
        # An app put into the image, or taken out of it, after the table was made.
        problems = make_image.watchlist_problems(self._zip({**files, "PRODUCT/app/N/N.apk": b"n"}))
        self.assertTrue(any("does not speak of /product/app/N/N.apk" in p for p in problems), problems)
        gone = {name: data for name, data in files.items() if name != "VENDOR/overlay/C.apk"}
        problems = make_image.watchlist_problems(self._zip(gone))
        self.assertTrue(any("speaks of /vendor/overlay/C.apk" in p for p in problems), problems)

    def test_nfr2_the_built_partition_holds_the_files_the_table_is_of(self):
        table = {"/product/app/A/A.apk": (hashlib.sha256(b"a").hexdigest(), 1)}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "A.apk"
            path.write_bytes(b"a")
            built = {"PRODUCT/app/A/A.apk": path}
            self.assertEqual(make_image.built_apk_problems("PRODUCT", table, built), [])
            self.assertEqual(make_image.built_apk_problems("VENDOR", table, {}), [])
            self.assertEqual(len(make_image.built_apk_problems("PRODUCT", table, {})), 1)
            path.write_bytes(b"b")
            problems = make_image.built_apk_problems("PRODUCT", table, built)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("would report a wrong one", problems[0])

    def test_nfr2_a_module_with_two_apexes_is_left_to_android(self):
        manifest = _apk({"apex_manifest.pb": b"\x0a\x0ecom.android.bt"})
        names = {self.BLUETOOTH: manifest, "VENDOR/apex/com.android.bt.other.apex": manifest}
        self.assertEqual(make_image.repeated_modules(names, names.__getitem__), {"com.android.bt"})

    def test_nfr2_no_cache_of_another_image_stays_in_place(self):
        script = (self.HERE / "dsa-watchlist.rc").read_text()
        early = self._block(script, "on post-fs-data\n")
        late = self._block(script, "on load-bpf-programs\n")
        self.assertEqual(early + late, [line.strip() for line in make_image.WATCHLIST_SCRIPT])
        # What an older image left goes before anything else is done, whatever becomes of the rest.
        self.assertEqual(early[1], "rm /data/system/file_hash_cache")
        self.assertIn("mkdir /dev/dsa_apk_hashes 0700 system system", early)
        self.assertGreater(make_image.WATCHLIST_RC, make_image.GAPPS_RC)
        self.assertGreater(make_image.WATCHLIST_RC, make_image.CELLULAR_RC)
        service = self._block((self.HERE / "dsa-channeld.rc").read_text(), make_image.APK_HASHES_SERVICE)
        for option in ["user system", "group system", "oneshot", "disabled"]:
            self.assertIn(option, service)
        source = (self.HERE.parent / "channeld" / "src" / "apk_hashes.rs").read_text()
        for line in ['pub const MODE: &str = "--apk-hashes";', 'pub const TABLE: &str = "/system/etc/dsa/apk-hashes";',
                     'pub const FOLDER: &str = "/dev/dsa_apk_hashes";', 'pub const CACHE: &str = "file_hash_cache";',
                     ".mode(0o600)"]:
            self.assertIn(line, source)
        self.assertIs(make_image.FRAMEWORK_OVERLAY_BOOLEANS["config_watchlistUseFileHashesCache"], True)

    def test_nfr2_the_cache_is_ready_before_system_server_in_every_android_release_and_processor(self):
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        late_inits = HostCertificatesImageTests.LATE_INIT_BY_ANDROID
        self.assertEqual(sorted(late_inits), sorted(str(m) for m in supported["supported_majors"]))
        files = self._files()
        for android, late_init in late_inits.items():
            for arch in sorted(make_image.ARCHES):
                with self.subTest(android=android, arch=arch):
                    make_image.use_arch(arch)
                    self.addCleanup(make_image.use_arch, make_image.DEFAULT_ARCH)
                    # The zygote starts first, and system_server waits for the last of these.
                    ordered = make_image.with_zygote_first(late_init, True)
                    late = dict(make_image.rc_sections(ordered))["on late-init"]
                    steps = ["trigger zygote-start", "trigger load-bpf-programs", "trigger dsa-network-programs"]
                    self.assertEqual([command for command in late if command in steps], steps)
                    # A framework whose system_server does not wait has the programs before its zygote.
                    plain = make_image.with_zygote_first(late_init, False)
                    for text in (ordered, plain):
                        self.assertEqual(make_image.watchlist_problems(
                            self._zip({**files, make_image.INIT_RC: text.encode()})), [])
                    # The programs after the zygote, with nothing that system_server waits for.
                    unsaid = ordered.replace("    trigger dsa-network-programs\n", "")
                    problems = make_image.watchlist_problems(
                        self._zip({**files, make_image.INIT_RC: unsaid.encode()}))
                    self.assertEqual(len(problems), 1, problems)
                    self.assertIn("before system_server runs", problems[0])

    def test_nfr2_only_the_daemon_and_system_server_write_the_hashes(self):
        files = self._files()
        self.assertIn(make_image.APK_HASHES_CONTEXT,
                      files["VENDOR/etc/selinux/vendor_file_contexts"].decode().splitlines())
        self.assertIn("system/etc/init/dsa-watchlist.rc 0 0 644 capabilities=0x0",
                      files[make_image.SYSTEM_FS_CONFIG].decode().splitlines())
        policy = (self.HERE / "sepolicy" / "apk-hashes.cil").read_text()
        for rule in ["(allow init dsa_apk_hashes_file (dir (create search getattr setattr open read write add_name relabelto)))",
                     "(allow dsa_channeld dsa_apk_hashes_file (file (create read write open getattr rename unlink)))",
                     "(allow system_server dsa_apk_hashes_file (file (create read write open getattr map)))",
                     "(allow dsa_channeld apex_info_file (file (read open getattr)))"]:
            self.assertIn(rule, policy)
        files["SYSTEM/etc/selinux/plat_sepolicy.cil"] += (
            b"\n(allow untrusted_app dsa_apk_hashes_file (file (write open)))\n")
        problems = make_image.watchlist_problems(self._zip(files))
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("untrusted_app", problems[0])

    def test_nfr2_check_image_names_what_the_app_hashes_lack(self):
        files = self._files()
        del files[make_image.WATCHLIST_RC], files[make_image.APK_HASHES]
        files["VENDOR/etc/selinux/vendor_file_contexts"] = b"/vendor/bin/sh u:object_r:vendor_shell_exec:s0\n"
        problems = make_image.watchlist_problems(self._zip(files))
        for text in ["dsa-watchlist.rc is missing", "vendor_file_contexts lacks", "apk-hashes is missing"]:
            self.assertTrue(any(text in p for p in problems), (text, problems))
        self.assertEqual(len(problems), 3, problems)


INSETS_POLICY = "Lcom/android/server/wm/InsetsPolicy;->enforceInsetsPolicyForTarget"
CAPTION_BAR = "Landroid/view/WindowInsets$Type;->captionBar"
SYSTEM_BARS = "Landroid/view/WindowInsets$Type;->systemBars"
IS_FLOATING = "Landroid/app/WindowConfiguration;->isFloating"


def services_dex(caption_test_before=False, floating=True):
    """InsetsPolicy.enforceInsetsPolicyForTarget of services.jar as d8 compiles Android 17's,
    cut down to the calls that matter: the windowing mode, isFloating, then the types a
    floating window keeps (captionBar(), and ime()). With `caption_test_before`, it first tests
    a source's type against captionBar(), as a later Android does for non-fullscreen windows."""
    methods = [
        ("Lcom/android/server/wm/InsetsPolicy;", "enforceInsetsPolicyForTarget", "LLL"),
        ("Landroid/view/WindowInsets$Type;", "captionBar", "I"),
        ("Landroid/view/WindowInsets$Type;", "systemBars", "I"),
        ("Lcom/android/server/wm/ConfigurationContainer;", "getWindowingMode", "I"),
        ("Landroid/app/WindowConfiguration;", "isFloating", "ZI"),
        ("Landroid/view/WindowInsets$Type;", "ime", "I"),
        # Called elsewhere in the dex, as in services.jar.
        ("Landroid/view/WindowInsets$Type;", "all", "I"),
    ]
    code = ""
    if caption_test_before:
        code += "71000100 0000" "0a00"  # invoke-static {}, captionBar; move-result v0
    code += "71000200 0000" "0a00"  # invoke-static {}, systemBars (the provided insets' types)
    code += "6e100300 0300" "0a00"  # invoke-virtual {v3}, getWindowingMode; move-result v0
    if floating:
        code += "71100400 0000" "0a01"  # invoke-static {v0}, isFloating; move-result v1
    code += "38010900"  # if-eqz v1, :keep
    code += "71000100 0000" "0a00"  # invoke-static {}, captionBar; move-result v0
    code += "71000500 0000" "0a01"  # invoke-static {}, ime; move-result v1
    code += "0f00"  # :keep return v0
    return dex_file(methods, {0: (4, bytes.fromhex(code))})


def dex_calls(dex, method):
    """The methods `method` calls, in order."""
    defined, refs = make_image.dex_methods(dex)
    (code_off, _), = defined[method]
    return [refs[struct.unpack_from("<H", dex, at + 2)[0]]
            for at, op in make_image.dex_instructions(dex, code_off) if op in make_image.DEX_INVOKES]


def jar_of(dex, misaligned=True):
    """A jar with `dex` stored as classes.dex, as the build stores a system server jar's dex,
    after a stored member whose length leaves the dex unaligned when `misaligned`."""
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as jar:
        jar.writestr("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n" + (b"x" if misaligned else b""))
        jar.writestr("classes.dex", dex)
        jar.writestr("com/android/server/x.xml", b"<x/>" * 50, compress_type=zipfile.ZIP_DEFLATED)
    return out.getvalue()


class CaptionIsStatusBarTests(unittest.TestCase):
    """The host window's title bar is Android's status bar: an app that pads by its status bar
    inset, or by the framework's status bar height, keeps its content below the title bar."""

    def test_fr22_a_freeform_window_receives_its_status_bar_inset(self):
        # Android keeps only the caption bar (and the IME) of a floating window's insets, so
        # the status bar source the agent gives a task never reached its app, and an app that
        # pads by its status bar inset drew its toolbar under the title bar. systemBars() is
        # enough: a task has no source along its bottom edge, so nothing wider (all(), for a
        # tappable element) is kept.
        self.assertEqual(dex_calls(services_dex(), INSETS_POLICY)[-2:], [CAPTION_BAR, "Landroid/view/WindowInsets$Type;->ime"])
        self.assertEqual(make_image.SERVICES_INSETS_CODE[INSETS_POLICY][1]["new"], SYSTEM_BARS)
        edited, changed = make_image.edit_dex(services_dex(), make_image.SERVICES_CODE)
        self.assertEqual(changed, [INSETS_POLICY])
        calls = dex_calls(edited, INSETS_POLICY)
        self.assertEqual(calls[calls.index(IS_FLOATING) + 1:],
                         [SYSTEM_BARS, "Landroid/view/WindowInsets$Type;->ime"])
        self.assertNotIn(CAPTION_BAR, calls)
        # The test of the types a window provides itself, before isFloating, is untouched.
        self.assertEqual(calls[0], SYSTEM_BARS)
        # Only the method the instruction names changes: the file is as long, the code as long.
        self.assertEqual(len(edited), len(services_dex()))
        self.assertEqual(len(dex_code(edited, INSETS_POLICY)), len(dex_code(services_dex(), INSETS_POLICY)))
        # Applied again, it changes nothing.
        self.assertEqual(make_image.edit_dex(edited, make_image.SERVICES_CODE)[1], [])

    def test_fr22_only_the_types_a_floating_window_keeps_change(self):
        # A later Android tests a source's type against captionBar() before isFloating: that
        # test stays as it is.
        edited, changed = make_image.edit_dex(services_dex(caption_test_before=True), make_image.SERVICES_CODE)
        self.assertEqual(changed, [INSETS_POLICY])
        calls = dex_calls(edited, INSETS_POLICY)
        self.assertEqual(calls[0], CAPTION_BAR)
        self.assertEqual(calls[calls.index(IS_FLOATING) + 1], SYSTEM_BARS)

    def test_fr22_an_insets_policy_built_from_other_sources_stops_the_image(self):
        with self.assertRaisesRegex(ValueError, "built from other sources"):
            make_image.edit_dex(services_dex(floating=False), make_image.SERVICES_CODE)

    def test_fr22_the_edited_services_jar_keeps_its_dex_stored_and_aligned(self):
        jar = jar_of(services_dex())
        self.assertEqual(make_image.zip_misaligned(jar), ["classes.dex"])
        self.assertTrue(make_image.apk_edits_left(jar, code=make_image.SERVICES_CODE))
        edited = make_image.edit_services_jar(jar, make_image.SERVICES_JAR)
        self.assertEqual(make_image.zip_misaligned(edited), [])
        self.assertEqual(make_image.apk_edits_left(edited, code=make_image.SERVICES_CODE), [])
        with zipfile.ZipFile(io.BytesIO(jar)) as before, zipfile.ZipFile(io.BytesIO(edited)) as after:
            self.assertEqual([i.filename for i in before.infolist()], [i.filename for i in after.infolist()])
            self.assertEqual([i.compress_type for i in before.infolist()], [i.compress_type for i in after.infolist()])
            self.assertEqual(after.read("com/android/server/x.xml"), before.read("com/android/server/x.xml"))
        # A jar that has the edit is left as it is.
        self.assertIs(make_image.edit_services_jar(edited, make_image.SERVICES_JAR), edited)

    def test_fr22_the_image_edits_services_jar_and_compiles_it_again(self):
        jar = jar_of(services_dex())
        odex, vdex = make_image.oat_files(make_image.SERVICES_JAR)
        self.assertEqual(odex, make_image.FRAMEWORK_ODEX)
        context = "PCL[/system/framework/com.android.location.provider.jar*1880069816]"
        published = {
            make_image.SERVICES_JAR: jar,
            odex: fake_odex(**{"bootclasspath": BOOTCLASSPATH, "bootclasspath-checksums": "i;2/cb8fc4a6:i;2/f8c5165e",
                               "classpath": context, "compiler-filter": "speed-profile"}),
            vdex: fake_vdex(make_image.apk_dex_checksums(jar)),
            odex[:-len(".odex")] + ".art": b"art",
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                for name, data in published.items():
                    archive.writestr(name, data)
            make_image.modify(source, root / "modified.zip")
            with zipfile.ZipFile(root / "modified.zip") as archive:
                files = {name: archive.read(name) for name in archive.namelist()}
        edited = files[make_image.SERVICES_JAR]
        self.assertEqual(make_image.apk_edits_left(edited, code=make_image.SERVICES_CODE), [])
        self.assertEqual(make_image.zip_misaligned(edited), [])
        record = json.loads(files[make_image.PREBUILT_OAT_RECORD])
        self.assertEqual(record[make_image.SERVICES_JAR]["filter"], "speed-profile")
        self.assertEqual(record[make_image.SERVICES_JAR]["classpath"], context)
        # Its published odex was made for the unedited dex, so it is compiled again with the
        # published build's filter, class loader context and app image.
        self.assertEqual(make_image.compile_jobs(files, files.__getitem__),
                         [(make_image.SERVICES_JAR, "speed-profile", context, True)])
        self.assertIn(make_image.SERVICES_JAR, make_image.EDITED_JARS)
        # Until it is, the image check says so.
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w") as archive:
            for name, data in files.items():
                archive.writestr(name, data)
        with zipfile.ZipFile(io.BytesIO(buffer.getvalue())) as archive:
            self.assertTrue(any("dex checksums" in p for p in make_image.prebuilt_oat_problems(archive)))

    def test_fr22_services_jar_is_compiled_with_the_published_builds_own_profile(self):
        lock = json.loads((Path(make_image.__file__).parent.parent / "framework/framework-lock.json").read_text())
        commits = {v["build_id"]: next(p["commit"] for p in v["projects"] if p["path"] == "frameworks/base")
                   for v in lock["versions"]}
        inputs = json.loads((Path(make_image.__file__).parent / "inputs.json").read_text())["images"]
        for image in inputs:
            base = f"https://android.googlesource.com/platform/frameworks/base/+/{commits[image['build_id']]}/services/"
            for key, file in [("services_profile", "art-profile"), ("services_profile_extra", "art-profile-extra")]:
                entry = image["files"][key]
                self.assertEqual(entry["url"], base + file + "?format=TEXT", image["version"])
                self.assertEqual(entry["encoding"], "base64")
                self.assertRegex(entry["sha256"], r"^[0-9a-f]{64}$")
                self.assertGreater(entry["size"], 0)
        fetch = (Path(make_image.__file__).parent / "fetch.sh").read_text()
        self.assertIn(".url // empty", fetch)
        self.assertIn('base64 -d "$file.download"', fetch)
        with tempfile.TemporaryDirectory() as tmp:
            spec = make_image.image_spec(inputs, 17)
            with self.assertRaisesRegex(ValueError, "fetch.sh"):
                make_image.services_profiles(spec, Path(tmp))
            for key in ("services_profile", "services_profile_extra"):
                (Path(tmp) / spec["files"][key]["name"]).write_text(key)
            self.assertEqual(make_image.services_profiles(spec, Path(tmp)), {make_image.SERVICES_JAR: [
                Path(tmp) / "services-art-profile", Path(tmp) / "services-art-profile-extra"]})

    def test_fr22_the_status_bar_height_is_the_title_bars_at_each_density(self):
        # Android draws at 131 x the monitor's scale, as the host's density rule says.
        self.assertEqual([make_image.status_bar_density(d) for d in (96, 120, 144, 168, 192, 240)],
                         [130, 164, 196, 228, 262, 328])
        heights = make_image.status_bar_heights()
        self.assertEqual(len(heights), len(make_image.STATUS_BAR_TITLE_HEIGHTS))
        for dpi, px in make_image.STATUS_BAR_TITLE_HEIGHTS.items():
            density = make_image.status_bar_density(dpi)
            # As getDimensionPixelSize rounds the dimension the overlay writes.
            dp = float(f"{heights[density]:.4f}")
            self.assertEqual(int(dp * density / 160 + 0.5), px, dpi)
            self.assertTrue(34 < dp < 39, (dpi, dp))
        # A 200% monitor: a 58 px title bar, the statusBars inset the owner's PC showed.
        self.assertEqual(make_image.STATUS_BAR_TITLE_HEIGHTS[192], 58)
        files = make_image.status_bar_overlay_files()
        self.assertIn('<dimen name="status_bar_height">35.4198dp</dimen>', files["res/values-262dpi/dsa_status_bar.xml"])
        self.assertIn(f'<dimen name="status_bar_height_default">{max(heights.values()):.4f}dp</dimen>',
                      files["res/values/dsa_status_bar.xml"])
        for name in make_image.STATUS_BAR_DIMENS:
            self.assertIn(f"dimen/{name}", make_image.framework_overlaid())
            for path, text in files.items():
                self.assertIn(f'<dimen name="{name}">', text, path)

    def test_fr22_check_image_rejects_a_status_bar_height_that_is_not_the_title_bars(self):
        self.assertEqual(make_image.status_bar_overlay_problems(status_bar_table(make_image.status_bar_heights())), [])
        problems = make_image.status_bar_overlay_problems(status_bar_table({0: 24}))
        self.assertTrue(any("status_bar_height has no value for 262 dpi" in p for p in problems), problems)
        self.assertTrue(any("not the title bar's" in p for p in problems), problems)
        phone = {density: 24 for density in make_image.status_bar_heights()}
        problems = make_image.status_bar_overlay_problems(status_bar_table(phone))
        self.assertIn("status_bar_height is 24 (unit 1) at 262 dpi, not the title bar's 58 px there", problems)

    def test_fr22_a_windowed_task_gets_no_bottom_inset(self):
        # The framework's navigation bar heights are 0, as the task's navigation bar inset is,
        # so an app that pads by them leaves no band along the window's bottom edge either.
        # Android's own are 48 dp, and 56 dp from a smallest width of 900 dp, which the guest's
        # display has; a gesture navigation phone's 24 dp left an empty band in a window.
        self.assertEqual(make_image.NAVIGATION_BAR_HEIGHT_DP, 0)
        self.assertIn("navigation_bar_height", make_image.NAVIGATION_BAR_DIMENS)
        self.assertIn("navigation_bar_frame_height", make_image.NAVIGATION_BAR_DIMENS)
        files = make_image.navigation_bar_overlay_files()
        self.assertEqual(set(files), {"res/values/dsa_navigation_bar.xml", "res/values-sw900dp/dsa_navigation_bar.xml"})
        for name in make_image.NAVIGATION_BAR_DIMENS:
            self.assertIn(f"dimen/{name}", make_image.framework_overlaid())
            for path, text in files.items():
                self.assertIn(f'<dimen name="{name}">0dp</dimen>', text, path)
        status = make_image.status_bar_overlay_files()
        for name in make_image.NAVIGATION_BAR_DIMENS:
            self.assertFalse(any(name in text for text in status.values()), name)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_image.framework_overlay_sources(root / "src")
            for path, text in files.items():
                self.assertEqual((root / "src" / path).read_text(), text)
        self.assertEqual(make_image.navigation_bar_overlay_problems(framework_overlay_table()), [])

    def test_fr22_check_image_rejects_navigation_bar_heights_that_are_not_0(self):
        self.assertEqual(make_image.navigation_bar_overlay_problems(dimens_table(navigation_bar_configs())), [])
        problems = make_image.navigation_bar_overlay_problems(dimens_table(navigation_bar_configs(dp=24)))
        self.assertIn("navigation_bar_height is 24 (unit 1) at any width, not 0 dp", problems)
        problems = make_image.navigation_bar_overlay_problems(dimens_table(navigation_bar_configs(dp=48)))
        self.assertIn("navigation_bar_height is 48 (unit 1) at any width, not 0 dp", problems)
        problems = make_image.navigation_bar_overlay_problems(dimens_table(navigation_bar_configs(smallest_widths=[900])))
        self.assertIn("navigation_bar_height has no value for any width", problems)
        problems = make_image.navigation_bar_overlay_problems(status_bar_table(make_image.status_bar_heights()))
        self.assertIn("navigation_bar_frame_height has no value for a smallest width of 900 dp", problems)

    def test_fr22_the_navigation_bar_background_is_transparent(self):
        # An app that does not draw behind the navigation bar gets Android's background for it
        # there: black where its theme names no colour, and a scrim over a transparent one. A
        # task has no navigation bar inset, and should one reach an app anyway, neither is
        # drawn, as AOSP's gesture navigation overlay sets them: no strip along the bottom.
        self.assertIs(make_image.FRAMEWORK_OVERLAY_BOOLEANS["config_navBarDefaultTransparent"], True)
        self.assertIs(make_image.FRAMEWORK_OVERLAY_BOOLEANS["config_navBarNeedsScrim"], False)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_image.framework_overlay_sources(root / "src")
            values = (root / "src/res/values/dsa.xml").read_text()
        self.assertIn('<bool name="config_navBarDefaultTransparent">true</bool>', values)
        self.assertIn('<bool name="config_navBarNeedsScrim">false</bool>', values)
        for name in ("config_navBarDefaultTransparent", "config_navBarNeedsScrim"):
            self.assertIn(f"bool/{name}", make_image.framework_overlaid())

    def test_fr22_check_image_checks_services_jar(self):
        script = (Path(make_image.__file__).parent / "check-image.py").read_text()
        self.assertIn("apk_edits_left(services, code=make_image.SERVICES_INSETS_CODE)", script)
        self.assertIn("zip_misaligned(services)", script)


ABI_HELPER = "Lcom/android/server/pm/PackageAbiHelperImpl;"
NATIVE_64_BIT_ABIS = f"{ABI_HELPER}->getNativelySupported64BitAbis"
BUILD_64_BIT_ABIS = "Landroid/os/Build;->SUPPORTED_64_BIT_ABIS"


def abi_helper_dex(cached=True):
    """PackageAbiHelperImpl.getNativelySupported64BitAbis of services.jar as d8 compiles Android
    16's and 17's (the same in both): the cached list, or Build.SUPPORTED_64_BIT_ABIS without
    the ABIs a native bridge translates, cached. Without `cached`, a build that does not cache
    it, which the edit is not written for."""
    methods = [
        (ABI_HELPER, "getNativelySupported64BitAbis", "L"),
        (ABI_HELPER, "getNativelySupportedAbis", "LL"),
    ]
    fields = [
        (ABI_HELPER, "sNativelySupported64BitAbis", "[Ljava/lang/String;"),
        ("Landroid/os/Build;", "SUPPORTED_64_BIT_ABIS", "[Ljava/lang/String;"),
    ]
    code = ""
    if cached:
        code += "62000000"  # sget-object v0, sNativelySupported64BitAbis
        code += "38000300"  # if-eqz v0, :derive
        code += "1100"  # return-object v0
    code += "62000100"  # :derive sget-object v0, Build.SUPPORTED_64_BIT_ABIS
    code += "71100100 0000"  # invoke-static {v0}, getNativelySupportedAbis
    code += "0c00"  # move-result-object v0
    if cached:
        code += "69000000"  # sput-object v0, sNativelySupported64BitAbis
    code += "1100"  # return-object v0
    return dex_file(methods, {0: (1, bytes.fromhex(code))}, fields)


def translation_props(state):
    """The properties arm-translation-<state>.prop sets."""
    text = (Path(make_image.__file__).parent / f"arm-translation-{state}.prop").read_text()
    return dict(line.split("=", 1) for line in text.splitlines() if line and not line.startswith("#"))


def guest_64_bit_abis(state):
    """Build.SUPPORTED_64_BIT_ABIS of the guest with ARM translation `state` ("on" or "off"):
    ro.product.cpu.abilist64, or the image's own x86_64 where that file sets none."""
    return translation_props(state).get("ro.product.cpu.abilist64", "x86_64").split(",")


def natively_supported(abis, props):
    """What PackageAbiHelperImpl.getNativelySupportedAbis leaves of `abis`: each ABI no native
    bridge translates, that is whose instruction set has no ro.dalvik.vm.isa.<isa>."""
    isa = {"arm64-v8a": "arm64", "x86_64": "x86_64", "armeabi-v7a": "arm", "x86": "x86"}
    return [abi for abi in abis if not props.get(f"ro.dalvik.vm.isa.{isa[abi]}")]


class PackageRefused(Exception):
    pass


def multi_arch_abi(libraries, supported_64, supported_32=()):
    """The ABI PackageAbiHelperImpl.derivePackageAbi installs a multiArch app for when it
    targets Android 15 or later and comes without an ABI override, from the ABIs its native
    libraries are for (`libraries`) and the lists getNativelySupported64BitAbis and
    getNativelySupported32BitAbis return, or PackageRefused when Android refuses it. Of each
    list, NativeLibraryHelper.findSupportedAbi takes the first ABI the app has a library for."""
    def find(supported):
        if not supported or not libraries:
            return None
        found = next((abi for abi in supported if abi in libraries), None)
        if found is None:
            raise PackageRefused("INSTALL_FAILED_MULTI_ARCH_NOT_MATCH_ALL_NATIVE_ABIS")
        return found
    abi32 = find(list(supported_32))
    abi64 = find(list(supported_64))
    return abi64 or abi32


class MultiArchAbiTests(unittest.TestCase):
    """The package manager takes every 64-bit ABI the guest lists for a multiArch app, so an app
    with arm64-v8a code only installs while ARM translation is on."""

    def edited(self):
        edited, changed = make_image.edit_dex(abi_helper_dex(), make_image.SERVICES_CODE)
        self.assertEqual(changed, [NATIVE_64_BIT_ABIS])
        return edited

    def test_fr25_the_package_manager_takes_every_64_bit_abi_the_guest_lists(self):
        edited = self.edited()
        code = dex_code(edited, NATIVE_64_BIT_ABIS)
        _, _, fields = make_image.dex_ids(edited)
        # sget-object v0, Build.SUPPORTED_64_BIT_ABIS; return-object v0; the rest no-ops.
        self.assertEqual(code[:6], struct.pack("<HHH", 0x0062, fields.index(BUILD_64_BIT_ABIS), 0x0011))
        self.assertEqual(code[6:], bytes(len(code) - 6))
        # The method keeps its size and the file its length; applied again, nothing changes.
        self.assertEqual(len(code), len(dex_code(abi_helper_dex(), NATIVE_64_BIT_ABIS)))
        self.assertEqual(len(edited), len(abi_helper_dex()))
        self.assertEqual(make_image.edit_dex(edited, make_image.SERVICES_CODE)[1], [])
        self.assertIn(NATIVE_64_BIT_ABIS, make_image.SERVICES_ABI_CODE)

    def test_fr25_a_package_manager_built_from_other_sources_stops_the_image(self):
        with self.assertRaisesRegex(ValueError, "built from other sources"):
            make_image.edit_dex(abi_helper_dex(cached=False), make_image.SERVICES_CODE)

    def test_fr25_the_edited_services_jar_has_both_edits_and_stays_aligned(self):
        jar = jar_of(abi_helper_dex())
        self.assertEqual(make_image.apk_edits_left(jar, code=make_image.SERVICES_ABI_CODE),
                         [f"classes.dex: {NATIVE_64_BIT_ABIS}"])
        edited = make_image.edit_services_jar(jar, make_image.SERVICES_JAR)
        self.assertEqual(make_image.apk_edits_left(edited, code=make_image.SERVICES_CODE), [])
        self.assertEqual(make_image.zip_misaligned(edited), [])

    def test_fr25_check_image_checks_the_package_managers_abis(self):
        script = (Path(make_image.__file__).parent / "check-image.py").read_text()
        self.assertIn("apk_edits_left(services, code=make_image.SERVICES_ABI_CODE)", script)
        self.assertEqual(make_image.SERVICES_CODE,
                         {**make_image.SERVICES_INSETS_CODE, **make_image.SERVICES_ABI_CODE,
                          **make_image.SERVICES_WEBVIEW_ZYGOTE_CODE})

    def test_fr25_the_guest_lists_x86_64_first_and_no_32_bit_abi(self):
        self.assertEqual(guest_64_bit_abis("on"), ["x86_64", "arm64-v8a"])
        self.assertEqual(guest_64_bit_abis("off"), ["x86_64"])
        for state in ("on", "off"):
            self.assertNotIn("ro.product.cpu.abilist32", translation_props(state))
            self.assertFalse(any(abi in ("x86", "armeabi-v7a", "armeabi")
                                 for abi in translation_props(state).get("ro.product.cpu.abilist", "").split(",")))

    def test_fr25_an_app_with_x86_64_and_arm64_code_is_installed_as_x86_64(self):
        self.edited()
        for state in ("on", "off"):
            self.assertEqual(multi_arch_abi({"x86_64", "arm64-v8a"}, guest_64_bit_abis(state)), "x86_64")
            self.assertEqual(multi_arch_abi({"x86_64"}, guest_64_bit_abis(state)), "x86_64")

    def test_fr25_an_app_with_arm64_code_only_is_installed_as_arm64_while_translation_is_on(self):
        self.edited()
        self.assertEqual(multi_arch_abi({"arm64-v8a"}, guest_64_bit_abis("on")), "arm64-v8a")
        # Before the edit the package manager left the translated ABI out, and refused it.
        props = translation_props("on")
        self.assertEqual(natively_supported(guest_64_bit_abis("on"), props), ["x86_64"])
        with self.assertRaises(PackageRefused):
            multi_arch_abi({"arm64-v8a"}, natively_supported(guest_64_bit_abis("on"), props))

    def test_fr25_an_app_with_arm64_code_only_is_refused_while_translation_is_off(self):
        self.edited()
        with self.assertRaises(PackageRefused):
            multi_arch_abi({"arm64-v8a"}, guest_64_bit_abis("off"))

    def test_fr25_an_app_with_32_bit_code_only_is_still_refused(self):
        self.edited()
        for state in ("on", "off"):
            for libraries in ({"armeabi-v7a"}, {"x86"}, {"x86", "armeabi-v7a"}):
                with self.assertRaises(PackageRefused, msg=(state, libraries)):
                    multi_arch_abi(libraries, guest_64_bit_abis(state))

    def test_fr25_an_app_without_native_code_installs_without_an_abi(self):
        self.assertIsNone(multi_arch_abi(set(), guest_64_bit_abis("on")))


SYSTEM_IMPL_ENSURE_ZYGOTE = "Lcom/android/server/webkit/SystemImpl;->ensureZygoteStarted"
START_ZYGOTE_WHEN_READY = "Lcom/android/server/webkit/WebViewUpdateServiceImpl2;->startZygoteWhenReady"


def webview_service_dex(inlined=False):
    """WebView's update service in services.jar as d8 compiles Android 16's and 17's, cut down
    to the calls that start the WebView zygote: startZygoteWhenReady waits for the RELRO files,
    then asks the system interface to start the zygote, whose ensureZygoteStarted only calls
    WebViewZygote.getProcess. With `inlined`, R8 has put that call into startZygoteWhenReady."""
    methods = [
        ("Lcom/android/server/webkit/SystemImpl;", "ensureZygoteStarted", "V"),
        ("Landroid/webkit/WebViewZygote;", "getProcess", "L"),
        ("Lcom/android/server/webkit/WebViewUpdateServiceImpl2;", "startZygoteWhenReady", "V"),
        ("Lcom/android/server/webkit/WebViewUpdateServiceImpl2;", "waitForAndGetProvider", "L"),
        ("Lcom/android/server/webkit/SystemInterface;", "ensureZygoteStarted", "V"),
    ]
    ensure = bytes.fromhex("71000100 0000" "0e00")  # invoke-static {}, getProcess; return-void
    when_ready = (
        "70100300 0100"  # invoke-direct {v1}, waitForAndGetProvider
        "0c00"  # move-result-object v0 (the provider, unused)
        + ("71000100 0000" if inlined else "72100400 0000")  # getProcess, or the interface's call
        + "0e00"  # return-void
    )
    return dex_file(methods, {0: (1, ensure), 2: (2, bytes.fromhex(when_ready))})


def manifest(*components):
    """A compiled manifest with these components inside its application: (tag, name,
    [actions]), each action in an intent filter of its own component."""
    return compiled_xml(("manifest", [(ANDROID_NS, "package", "com.example")], [
        ("application", [], [
            (tag, [(ANDROID_NS, "name", name)],
             [("intent-filter", [], [("action", [(ANDROID_NS, "name", action)], [])
                                     for action in actions])] if actions else [])
            for tag, name, actions in components
        ]),
    ]))


def manifest_components(axml):
    """The (tag, name) of each element with a name in a compiled manifest, in order."""
    strings = make_image.xml_strings(axml, 8)
    found = []
    offset = 8
    while offset < len(axml):
        chunk_type, header_size, size = struct.unpack_from("<HHI", axml, offset)
        if chunk_type == make_image.XML_START_ELEMENT:
            tag, attributes = make_image._xml_element(axml, offset, header_size, strings)
            if "name" in attributes and tag != "action":
                found.append((tag, attributes["name"]))
        offset += size
    return found


BOOT = "android.intent.action.BOOT_COMPLETED"
DYNSYSTEM_APK = "SYSTEM/priv-app/DynamicSystemInstallationService/DynamicSystemInstallationService.apk"
DIAGNOSTICS_APK = "SYSTEM/priv-app/DeviceDiagnostics/DeviceDiagnostics.apk"
# The components of Android 17's two apps that matter here, from their manifests.
DYNSYSTEM_MANIFEST = manifest(
    ("service", ".DynamicSystemInstallationService", []),
    ("activity", ".VerificationActivity", ["android.os.image.action.START_INSTALL"]),
    ("receiver", ".BootCompletedReceiver", [BOOT]),
)
DIAGNOSTICS_MANIFEST = manifest(
    ("provider", "com.android.devicediagnostics.GetStatusContentProvider", []),
    ("activity", "com.android.devicediagnostics.MainActivity", ["android.intent.action.MAIN"]),
    ("receiver", "com.android.devicediagnostics.BootCompleteReceiver", [BOOT]),
)


def _apk(files):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as archive:
        for name, data in files.items():
            info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, data)
    return out.getvalue()


class SlimSystemServerTests(unittest.TestCase):
    """What system_server and the boot hold that a desktop guest never uses."""

    def test_nfr1_nothing_is_locked_in_memory_by_the_pinner_service(self):
        # PinnerService locked up to 60 MiB of the home app's APK (the agent's) and 20 MiB of
        # WebView's, each with its compiled code on top, which no reclaim could take back.
        self.assertEqual(make_image.PINNER_OVERLAY_INTEGERS, {
            "config_pinnerHomePinBytes": 0,
            "config_pinnerWebviewPinBytes": 0,
            "config_pinnerMaxPinnedMemoryPercentage": 0,
        })
        for name, value in make_image.PINNER_OVERLAY_INTEGERS.items():
            self.assertEqual(make_image.FRAMEWORK_OVERLAY_INTEGERS[name], value)
            self.assertIn(f"integer/{name}", make_image.framework_overlaid())
        with tempfile.TemporaryDirectory() as tmp:
            make_image.framework_overlay_sources(Path(tmp))
            values = (Path(tmp) / "res/values/dsa.xml").read_text()
        for name in make_image.PINNER_OVERLAY_INTEGERS:
            self.assertIn(f'<integer name="{name}">0</integer>', values)
        # The agent stays the home app; only its pages are no longer locked.
        agent = (Path(__file__).parent.parent / "agent/src/main/AndroidManifest.xml").read_text()
        self.assertIn("android.intent.category.HOME", agent)

    def test_nfr4_no_boot_animation_is_drawn_on_a_screen_no_window_shows(self):
        for vendor in (False, True):
            props = make_image.edit_props("debug.sf.nobootanimation=0\n", vendor=vendor).splitlines()
            self.assertEqual([p for p in props if p.startswith("debug.sf.nobootanimation=")],
                             ["debug.sf.nobootanimation=1"])

    def test_nfr1_foreground_heaps_keep_less_free_space_without_lowering_their_limits(self):
        # ART multiplies a foreground heap's free space by this plus one: 3 by default, 2 here.
        for vendor in (False, True):
            props = make_image.edit_props(
                "dalvik.vm.foreground-heap-growth-multiplier=2.0\ndalvik.vm.heapgrowthlimit=192m\n",
                vendor=vendor).splitlines()
            self.assertIn("dalvik.vm.foreground-heap-growth-multiplier=1.0", props)
            self.assertNotIn("dalvik.vm.foreground-heap-growth-multiplier=2.0", props)
            self.assertIn("dalvik.vm.heapgrowthlimit=192m", props)
            self.assertIn("dalvik.vm.heapmaxfree=2m", props)
        # ART refuses a multiplier outside 0.1 to 5.
        self.assertTrue(0.1 <= float(make_image.MEMORY_PROPS["dalvik.vm.foreground-heap-growth-multiplier"]) <= 5)

    def test_nfr4_a_first_boot_asks_nothing_about_the_apps_the_image_compiled(self):
        for given in ("pm.dexopt.first-boot=verify\n", "pm.dexopt.boot-after-ota=verify\n"):
            props = make_image.edit_props(given + "pm.dexopt.boot-after-mainline-update=verify\n").splitlines()
            self.assertEqual([p for p in props if p.startswith("pm.dexopt.first-boot=")],
                             ["pm.dexopt.first-boot=skip"])
        # After an update of the image or a module, /data holds code made for the one before.
        self.assertIn("pm.dexopt.boot-after-ota=verify", props)
        self.assertIn("pm.dexopt.boot-after-mainline-update=verify", props)
        # vendor_init may not set it.
        self.assertNotIn("pm.dexopt.first-boot",
                         make_image.edit_props("pm.dexopt.first-boot=verify\n", vendor=True))
        # The user's Google apps are not of the build that checked every app's odex.
        gapps = (make_image.HERE / "gapps-on.prop").read_text(encoding="utf-8").splitlines()
        self.assertIn("pm.dexopt.first-boot=verify", gapps)

    def test_nfr4_the_image_build_fails_when_an_app_has_no_odex_art_takes(self):
        # Nothing compiles an app at the first boot, so the build is what has to notice.
        source = inspect.getsource(make_image.compile_apps)
        check = source[source.rindex("problems = ("):]
        for name in ("compiled_app_problems", "prebuilt_oat_problems", "boot_image_problems", "first_boot_problems"):
            self.assertIn(f"{name}(z)", check)
        self.assertRegex(check, r"(?s)if problems:\s+(raise|sys\.exit)")

    def test_nfr1_system_server_starts_no_isolated_compilation_service_without_kvm(self):
        props = make_image.edit_props("ro.config.isolated_compilation_enabled=true\n").splitlines()
        self.assertIn("ro.config.isolated_compilation_enabled=false", props)
        self.assertNotIn("ro.config.isolated_compilation_enabled=true", props)
        # The system and product files carry it. The vendor file leaves it out: the system
        # build.prop is read first, and a read-only property keeps its first value.
        vendor = make_image.edit_props("ro.config.isolated_compilation_enabled=true\n", vendor=True)
        self.assertNotIn("isolated_compilation_enabled", vendor)

    def test_nfr1_the_system_server_does_not_time_its_own_messages(self):
        name = "debug.sys.looper_stats_enabled"
        self.assertIn(f"{name}=false", make_image.edit_props("").splitlines())
        self.assertNotIn(name, make_image.edit_props("", vendor=True))

    def test_nfr1_storaged_wakes_once_an_hour(self):
        name = "ro.storaged.event.interval"
        seconds = int(make_image.SERVICE_PROPS[name])
        # Its hourly work runs at the wakes that fall on a full hour.
        self.assertEqual(3600 % seconds, 0)
        self.assertIn(f"{name}=3600", make_image.edit_props(f"{name}=60\n").splitlines())
        # Only the platform's own files may set it: the vendor's are read later.
        self.assertNotIn(name, make_image.edit_props(f"{name}=60\n", vendor=True))

    def test_nfr1_the_webview_zygote_starts_with_the_first_renderer_not_at_boot(self):
        dex = webview_service_dex()
        self.assertEqual(make_image.dex_callers(dex, make_image.WEBVIEW_ZYGOTE_START), [SYSTEM_IMPL_ENSURE_ZYGOTE])
        edited, changed = make_image.edit_dex(dex, make_image.SERVICES_CODE)
        self.assertEqual(changed, [SYSTEM_IMPL_ENSURE_ZYGOTE])
        self.assertEqual(make_image.dex_callers(edited, make_image.WEBVIEW_ZYGOTE_START), [])
        self.assertEqual(dex_calls(edited, SYSTEM_IMPL_ENSURE_ZYGOTE), [])
        # The method keeps its size and returns; the caller still waits for the RELRO files.
        self.assertEqual(dex_code(edited, SYSTEM_IMPL_ENSURE_ZYGOTE), bytes(6) + bytes.fromhex("0e00"))
        self.assertIn("Lcom/android/server/webkit/WebViewUpdateServiceImpl2;->waitForAndGetProvider",
                      dex_calls(edited, START_ZYGOTE_WHEN_READY))
        self.assertEqual(len(edited), len(dex))
        self.assertEqual(make_image.edit_dex(edited, make_image.SERVICES_CODE)[1], [])

    def test_nfr1_the_webview_zygote_call_is_skipped_where_r8_inlined_it(self):
        dex = webview_service_dex(inlined=True)
        self.assertEqual(make_image.dex_callers(dex, make_image.WEBVIEW_ZYGOTE_START),
                         [SYSTEM_IMPL_ENSURE_ZYGOTE, START_ZYGOTE_WHEN_READY])
        edited, changed = make_image.edit_dex(dex, make_image.SERVICES_CODE)
        self.assertEqual(sorted(changed), [SYSTEM_IMPL_ENSURE_ZYGOTE, START_ZYGOTE_WHEN_READY])
        self.assertEqual(make_image.dex_callers(edited, make_image.WEBVIEW_ZYGOTE_START), [])

    def test_nfr1_the_edited_services_jar_starts_no_webview_zygote_and_stays_aligned(self):
        jar = jar_of(webview_service_dex())
        self.assertEqual(make_image.jar_callers(jar, make_image.WEBVIEW_ZYGOTE_START), [SYSTEM_IMPL_ENSURE_ZYGOTE])
        edited = make_image.edit_services_jar(jar, make_image.SERVICES_JAR)
        self.assertEqual(make_image.jar_callers(edited, make_image.WEBVIEW_ZYGOTE_START), [])
        self.assertEqual(make_image.apk_edits_left(edited, code=make_image.SERVICES_CODE), [])
        self.assertEqual(make_image.zip_misaligned(edited), [])
        script = (Path(make_image.__file__).parent / "check-image.py").read_text()
        self.assertIn("jar_callers(services, make_image.WEBVIEW_ZYGOTE_START)", script)
        # WebView itself stays: its feature, its package and its update service.
        features = (Path(__file__).parent / "unavailable-features.xml").read_text()
        self.assertNotIn("android.software.webview", features)
        self.assertNotIn("webview", [app.lower() for app in make_image.REMOVED_APPS])

    def test_nfr1_a_receiver_that_only_starts_an_app_at_boot_is_removed(self):
        edited, removed = make_image.remove_boot_receivers(DYNSYSTEM_MANIFEST)
        self.assertEqual(removed, [".BootCompletedReceiver"])
        self.assertEqual(manifest_components(edited), [
            ("service", ".DynamicSystemInstallationService"),
            ("activity", ".VerificationActivity"),
        ])
        self.assertEqual(struct.unpack_from("<I", edited, 4)[0], len(edited))
        # Applied again, nothing changes.
        self.assertEqual(make_image.remove_boot_receivers(edited), (edited, []))

    def test_nfr1_a_receiver_that_answers_more_than_the_boot_stays(self):
        both = manifest(("receiver", ".Alerts", [BOOT, "android.provider.Telephony.SMS_CB_RECEIVED"]),
                        ("receiver", ".Locale", ["android.intent.action.LOCALE_CHANGED"]))
        edited, removed = make_image.remove_boot_receivers(both)
        self.assertEqual(removed, [])
        self.assertEqual(manifest_components(edited), [("receiver", ".Alerts"), ("receiver", ".Locale")])
        with self.assertRaises(ValueError):
            make_image.remove_boot_receivers(b"\x02\x00\x0c\x00" + b"\0" * 8)

    def test_nfr1_the_dsu_installer_and_trade_in_diagnostics_no_longer_start_at_every_boot(self):
        self.assertEqual(make_image.BOOT_RECEIVER_FREE_APKS,
                         ["/DynamicSystemInstallationService.apk", "/DeviceDiagnostics.apk", "/Traceur.apk"])
        published = {DYNSYSTEM_APK: _apk({"AndroidManifest.xml": DYNSYSTEM_MANIFEST, "classes.dex": b"dex"}),
                     DIAGNOSTICS_APK: _apk({"AndroidManifest.xml": DIAGNOSTICS_MANIFEST, "classes.dex": b"dex"})}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "target-files.zip"
            with zipfile.ZipFile(source, "w") as archive:
                for name, data in published.items():
                    archive.writestr(name, data)
            make_image.modify(source, root / "modified.zip")
            with zipfile.ZipFile(root / "modified.zip") as archive:
                files = {name: archive.read(name) for name in archive.namelist()}
        for name, before in published.items():
            # The apps stay in the image, with their code; only the boot receiver goes.
            self.assertIn(name, files)
            self.assertTrue(make_image.boot_receivers_left(before))
            self.assertEqual(make_image.boot_receivers_left(files[name]), [])
            with zipfile.ZipFile(io.BytesIO(files[name])) as apk:
                self.assertEqual(apk.read("classes.dex"), b"dex")
                components = manifest_components(apk.read("AndroidManifest.xml"))
            self.assertFalse(any(tag == "receiver" for tag, _ in components))
            self.assertTrue(any(tag == "activity" for tag, _ in components))
        for app in ("DynamicSystemInstallationService", "DeviceDiagnostics"):
            self.assertNotIn(app, make_image.REMOVED_APPS)

    def test_nfr1_system_tracing_and_the_android_easter_egg_stay_without_starting_at_boot(self):
        # A phone has both: System Tracing in developer options, and the logo that opens when
        # the Android version in About is tapped. Neither runs until it is opened.
        for app in ("Traceur", "EasterEgg"):
            self.assertNotIn(app, make_image.REMOVED_APPS)
        self.assertIn("/Traceur.apk", make_image.BOOT_RECEIVER_FREE_APKS)

    def test_nfr1_check_image_refuses_an_image_without_system_tracing_or_the_easter_egg(self):
        self.assertEqual(make_image.SETTINGS_ONLY_APKS,
                         ["SYSTEM/app/Traceur/Traceur.apk", "SYSTEM/app/EasterEgg/EasterEgg.apk"])
        for name in make_image.SETTINGS_ONLY_APKS:
            # Neither is taken out by any removal rule of the image.
            self.assertFalse(make_image.replaced_by_default_apps(name))
            self.assertFalse(any(f"/{app}/" in name for app in make_image.REMOVED_APPS))
        script = (Path(make_image.__file__).parent / "check-image.py").read_text()
        self.assertIn("make_image.SETTINGS_ONLY_APKS", script)

    def test_nfr1_check_image_refuses_an_app_that_still_starts_at_boot(self):
        script = (Path(make_image.__file__).parent / "check-image.py").read_text()
        self.assertIn("make_image.boot_receivers_left(z.read(name))", script)
        self.assertIn("make_image.BOOT_RECEIVER_FREE_APKS", script)


class GraphicsMemoryDeviceTests(unittest.TestCase):
    """The kernel's graphics memory device, which every process that draws with the GPU opens."""

    RC = (Path(make_image.__file__).parent / "dsa-memory.rc").read_text()

    def test_pr7_every_gpu_user_opens_the_graphics_memory_device(self):
        # Labelled as the GPU is: whoever may draw with the GPU maps its own memory there.
        self.assertEqual(make_image.GRAPHICS_MEMORY_DEVICE_CONTEXT,
                         "/dev/dsa_graphics_memory u:object_r:gpu_device:s0")
        self.assertIn(make_image.GRAPHICS_MEMORY_DEVICE_CONTEXT,
                      make_image.update_vendor_file_contexts("").splitlines())
        self.assertIn("    chmod 0666 /dev/dsa_graphics_memory\n", self.RC.replace("\r\n", "\n"))

    def test_pr7_nothing_names_memory_by_its_address_to_the_kernel(self):
        # Each program's memory is that of its own connection: the image has no device, property or
        # kernel parameter for memory the host names by an address.
        sepolicy = "".join(path.read_text() for path in
                           sorted((Path(make_image.__file__).parent / "sepolicy").glob("*.cil")))
        contexts = make_image.update_vendor_file_contexts("") + make_image.update_vendor_property_contexts("")
        for name in ("video_pictures", "print_documents", "dsa_shared_memory", "vendor.dsa.graphics_memory"):
            for text in (self.RC, sepolicy, contexts):
                self.assertNotIn(name, text)


class HostProgramDeviceTests(unittest.TestCase):
    """The devices the kernel has for the host's programs, where it is one of them itself. Every type
    and domain the rules name is in Android 16's and 17's policy alike, or DSA's own."""

    SEPOLICY = Path(__file__).parent / "sepolicy"
    GUEST = Path(__file__).parent.parent

    def test_fr52_each_service_opens_the_device_of_its_own_program_only(self):
        policy = "".join(path.read_text() for path in sorted(self.SEPOLICY.glob("*.cil")))
        openers = re.findall(r"\(allow\s+(\S+)\s+(dsa_host_\w+_device)\s+\(\s*chr_file", policy)
        self.assertEqual(sorted(openers), [
            ("dsa_channeld", "dsa_host_control_device"),
            ("dsa_files", "dsa_host_files_device"),
            ("dsa_keymint_key", "dsa_host_keymint_device"),
            ("hal_audio_server", "dsa_host_audio_device"),
            ("hal_camera_server", "dsa_host_camera_device"),
            ("hal_sensors_server", "dsa_host_sensors_device"),
            ("mediacodec", "dsa_host_video_device"),
            ("platform_app", "dsa_host_print_device"),
        ])
        for label in {label for _, label in openers}:
            self.assertIn(f"(typeattributeset dev_type ({label}))", self.SEPOLICY.joinpath("memory.cil").read_text())

    def test_fr52_an_app_reaches_the_renderer_and_no_other_program_of_the_host(self):
        contexts = make_image.update_vendor_file_contexts("").splitlines()
        rules = make_image.add_host_program_ueventd_rules("/dev/host-audio 0666 root root\n").splitlines()
        self.assertEqual(len(rules), len(make_image.HOST_PROGRAM_DEVICES))
        for name in make_image.HOST_PROGRAM_DEVICES:
            [context] = [line for line in contexts if line.split()[0] == f"/dev/host-{name}"]
            [rule] = [line for line in rules if line.split()[0] == f"/dev/host-{name}"]
            drawing = name in ("graphics", "graphics-process")
            self.assertEqual(context.endswith("u:object_r:gpu_device:s0"), drawing, name)
            # The agent runs as an app's user of its own: the print node is open to every user,
            # and the policy keeps it to the agent's domain alone.
            self.assertEqual(rule.split()[1], "0666" if drawing or name == "print" else "0600", name)

    def test_fr26_pr7_only_the_agent_reaches_the_print_documents_link(self):
        policy = (self.SEPOLICY / "memory.cil").read_text()
        openers = re.findall(r"\(allow\s+(\S+)\s+dsa_host_print_device\s+\(\s*chr_file", policy)
        self.assertEqual(openers, ["platform_app"])
        self.assertIn("(typeattributeset mlstrustedobject (dsa_host_print_device))", policy)
        # The agent maps each part's connection.
        self.assertIn("(allow platform_app self (unix_stream_socket (map)))", policy)
        self.assertEqual(make_image.HOST_PROGRAM_DEVICES["print"], ("dsa_host_print_device", "0666 system system"))

    def test_pr1_every_program_the_guest_asks_for_has_a_device(self):
        asked = set()
        for path in [*self.GUEST.glob("*/src/*.cpp"), self.GUEST / "channeld/src/main.rs",
                     self.GUEST / "channeld/src/guest_files.rs"]:
            text = path.read_text(encoding="utf-8")
            asked |= set(re.findall(r'connectToHost\("([^"]+)"', text))
            asked |= set(re.findall(r'HostStream>\([^,]+, "([^"]+)"', text))
            asked |= set(re.findall(r'HostConnector\("([^"]+)"\)', text))
            asked |= set(re.findall(r'host_link::link\("([^"]+)"\)', text))
        # The agent opens the print documents' link itself.
        for path in self.GUEST.glob("agent/src/main/kotlin/**/*.kt"):
            asked |= set(re.findall(r'"/dev/host-([a-z-]+)"', path.read_text(encoding="utf-8")))
        self.assertEqual(asked, set(make_image.HOST_PROGRAM_DEVICES))


class AppGraphicsMemoryAccessTests(unittest.TestCase):
    """check-image.py refuses an image whose app processes cannot reach the kernel's write
    protection of their Vulkan copies or the graphics memory the host shares."""

    HERE = Path(make_image.__file__).parent
    POLICY = ((HERE / "sepolicy/memory.cil").read_text() + "\n" +
              (HERE / "sepolicy/graphics-memory.cil").read_text())
    FILE_CONTEXTS = make_image.update_vendor_file_contexts("")
    DRIVER = (b"\0host-visible memory\0" + make_image.VULKAN_DRIVER_PAGEMAP_TEXT + b"\0" +
              make_image.VULKAN_DRIVER_GRAPHICS_DEVICE_TEXT + b", errno 19)\0" +
              make_image.VULKAN_DRIVER_SYNC_DEVICE_TEXT + b" (%s): a fence cannot be exported\0")

    def problems(self, policy=None, file_contexts=None, driver=DRIVER):
        return make_image.graphics_memory_access_problems(
            self.POLICY if policy is None else policy,
            self.FILE_CONTEXTS if file_contexts is None else file_contexts,
            driver)

    def test_nfr2_pr3_pr7_an_image_with_every_piece_passes(self):
        self.assertEqual(self.problems(), [])
        # An image without the driver is refused elsewhere; this check does not double it.
        self.assertEqual(self.problems(driver=None), [])

    def test_nfr2_pr3_an_image_without_pagemap_scan_for_apps_is_refused(self):
        for rule in ["(allowx appdomain self (ioctl file (0x6610)))",
                     "(allowx system_server self (ioctl file (0x6610)))"]:
            problems = self.problems(policy=self.POLICY.replace(rule, ""))
            self.assertEqual(len(problems), 1, rule)
            self.assertIn("PAGEMAP_SCAN", problems[0])

    def test_nfr2_an_image_whose_driver_cannot_open_pagemap_in_an_app_is_refused(self):
        driver = self.DRIVER.replace(make_image.VULKAN_DRIVER_PAGEMAP_TEXT, b"")
        problems = self.problems(driver=driver)
        self.assertEqual(len(problems), 1)
        self.assertIn("not dumpable", problems[0])
        # The text the driver carries is the header's.
        header = (self.HERE.parents[3] / "dsx/hal/graphics/include/dsx_dirty_pages.h").read_text(encoding="utf-8")
        self.assertIn('"' + make_image.VULKAN_DRIVER_PAGEMAP_TEXT.decode() + '"', header)

    def test_pr7_an_image_whose_apps_cannot_open_the_graphics_memory_is_refused(self):
        self.assertIn("graphics_memory", self.problems(
            file_contexts=self.FILE_CONTEXTS.replace(make_image.GRAPHICS_MEMORY_DEVICE_CONTEXT, ""))[0])
        problems = self.problems(driver=self.DRIVER.replace(make_image.VULKAN_DRIVER_GRAPHICS_DEVICE_TEXT, b""))
        self.assertEqual(len(problems), 1)
        header = (self.HERE.parents[3] / "dsx/hal/graphics/include/dsx_graphics_memory_device.h").read_text(
            encoding="utf-8")
        self.assertIn('"' + make_image.VULKAN_DRIVER_GRAPHICS_DEVICE_TEXT.decode() + ", errno", header)

    def test_pr3_an_image_whose_apps_cannot_open_the_sync_device_is_refused(self):
        problems = self.problems(file_contexts=self.FILE_CONTEXTS.replace(make_image.SYNC_DEVICE_CONTEXT, ""))
        self.assertEqual(len(problems), 1)
        self.assertIn("/dev/dsa_sync", problems[0])

    def test_fr22_pr3_an_image_whose_driver_exports_no_sync_file_is_refused(self):
        # ANGLE offers native fences on every image, so the driver must be able to make them.
        problems = self.problems(driver=self.DRIVER.replace(make_image.VULKAN_DRIVER_SYNC_DEVICE_TEXT, b""))
        self.assertEqual(len(problems), 1)
        self.assertIn("/dev/dsa_sync", problems[0])
        patch, = (self.HERE.parents[3] / "patches/mesa/guest").glob("0022-export-a-fence-*.patch")
        self.assertIn('"' + make_image.VULKAN_DRIVER_SYNC_DEVICE_TEXT.decode() + " (%s)",
                      patch.read_text(encoding="utf-8"))


class SyncDeviceImageTests(unittest.TestCase):
    """DSA's sync device, where each process's Vulkan driver makes the sync files of the fences it
    exports. Every domain that draws with the GPU opens it, on every supported release."""

    HERE = Path(make_image.__file__).parent
    MEMORY = (HERE / "sepolicy/memory.cil").read_text()
    RC = (HERE / "dsa-memory.rc").read_text()

    def test_pr3_every_gpu_user_opens_the_sync_device_on_every_release(self):
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertEqual(sorted(supported["supported_majors"]), [16, 17])
        for android in supported["supported_majors"]:
            with self.subTest(android=android):
                # gpu_device: the platform policy of 16 and 17 opens it to untrusted, isolated,
                # platform and privileged apps, system_server, SurfaceFlinger and the composer,
                # and lets untrusted apps open no device type of DSA's own.
                self.assertEqual(make_image.SYNC_DEVICE_CONTEXT, "/dev/dsa_sync u:object_r:gpu_device:s0")
                for codec2 in (False, True):
                    contexts = make_image.update_vendor_file_contexts("", codec2=codec2).splitlines()
                    self.assertEqual(contexts.count(make_image.SYNC_DEVICE_CONTEXT), 1)
                # Every user may open the node ueventd made root's; init may change its mode.
                early_boot = self.RC.replace("\r\n", "\n").split("on early-boot\n", 1)[1].split("\n\n", 1)[0]
                self.assertIn("    chmod 0666 /dev/dsa_sync", early_boot)
                self.assertIn("(allow vendor_init gpu_device (chr_file (getattr setattr)))", self.MEMORY)
                self.assertNotIn("dsa_sync_device", self.MEMORY)

    def test_pr3_the_kernel_makes_the_node_the_image_labels(self):
        source = (Path(make_image.__file__).parents[4] / "dsx/kernel/linux/arch/hosted/kernel/fence.c").read_text()
        self.assertIn('"dsa_sync"', source)


def package_apk(package):
    """An APK whose compiled manifest names `package`."""
    data = io.BytesIO()
    with zipfile.ZipFile(data, "w") as z:
        z.writestr("AndroidManifest.xml", compiled_xml(("manifest", [("", "package", package)], [])))
    return data.getvalue()


class DefaultAppsTests(unittest.TestCase):
    ANDROID = "android17"

    def setUp(self):
        self.apps = make_image.default_apps()
        self.files = {app["image"]: package_apk(app["package"]) for app in self.apps}
        self.records = [{**make_image.default_app_provenance(app, self.ANDROID), "image": app["image"]}
                        for app in self.apps]

    def problems(self, files=None, records="same"):
        files = self.files if files is None else files
        return make_image.default_apps_problems(
            set(files), files.__getitem__, self.records if records == "same" else records, self.ANDROID)

    def test_fr42_the_default_apps_are_in_the_image_with_aosp_package_names(self):
        self.assertEqual({app["name"]: app["package"] for app in self.apps}, {
            "deskclock": "com.android.deskclock",
            "gallery": "com.android.gallery3d",
            "camera": "com.android.camera2",
            "music": "com.android.music",
            "calculator": "com.android.calculator2",
            "recorder": "com.android.soundrecorder",
            "documentsui": "com.android.documentsui",
        })
        self.assertEqual(self.problems(), [])
        for app in self.apps:
            self.assertEqual(make_image.apk_manifest_package(self.files[app["image"]]), app["package"])

        # An app missing, or under its upstream package name, is refused.
        missing = {k: v for k, v in self.files.items() if "DsaClock" not in k}
        self.assertTrue(any("no Clock app" in p for p in self.problems(missing)))
        renamed = dict(self.files)
        renamed["SYSTEM/app/DsaCamera/DsaCamera.apk"] = package_apk("org.lineageos.aperture")
        self.assertTrue(any("org.lineageos.aperture, not com.android.camera2" in p for p in self.problems(renamed)))

        # An app built without apps/' patches, or with no record at all, is refused.
        stale = [dict(r) for r in self.records]
        stale[0]["patches"] = {"0001-follow-the-dsa-design.patch": "0" * 64}
        self.assertTrue(any("other patches" in p for p in self.problems(records=stale)))
        self.assertTrue(any("does not say what" in p for p in self.problems(records=None)))

        # The AOSP apps they replace, and Calendar, are not left beside them.
        left = dict(self.files)
        left["PRODUCT/app/DeskClock/DeskClock.apk"] = package_apk("com.android.deskclock")
        left["SYSTEM/app/Calendar/Calendar.apk"] = package_apk("com.android.calendar")
        problems = self.problems(left)
        self.assertTrue(any("DeskClock/DeskClock.apk is still in the image" in p for p in problems))
        self.assertTrue(any("Calendar/Calendar.apk is still in the image" in p for p in problems))

    def test_fr42_the_image_takes_the_aosp_apps_out_and_compiles_the_default_ones(self):
        for name in ("PRODUCT/app/DeskClock/DeskClock.apk", "SYSTEM/app/Camera2/Camera2.apk",
                     "PRODUCT/app/Calculator/Calculator.apk",
                     "SYSTEM/priv-app/DocumentsUI/oat/x86_64/DocumentsUI.odex"):
            self.assertTrue(make_image.replaced_by_default_apps(name), name)
        for app in self.apps:
            self.assertFalse(make_image.replaced_by_default_apps(app["image"]), app["image"])
            self.assertFalse(make_image.removed(app["image"]), app["image"])
            self.assertIn(app["image"], make_image.COMPILED_APPS)
        # Calendar stays out of every image, default apps or not.
        self.assertIn("Calendar", make_image.UNNEEDED_APPS)

    def test_fr42_the_default_apps_are_signed_and_configured(self):
        by_name = {app["name"]: app for app in self.apps}
        self.assertIn('certificate="build/make/target/product/security/platform.x509.pem"',
                      make_image.default_app_apkcerts(by_name["documentsui"]))
        self.assertEqual(
            make_image.default_app_apkcerts(by_name["camera"]),
            'name="DsaCamera.apk" certificate="build/make/target/product/security/testkey.x509.pem" '
            'private_key="build/make/target/product/security/testkey.pk8" partition="system"')
        sysconfig = make_image.default_apps_sysconfig(self.apps)
        ET.fromstring(sysconfig)
        for app in self.apps:
            self.assertIn(f'<initial-package-state package="{app["package"]}" stopped="false" />', sysconfig)
        self.assertIn('<allow-in-power-save package="com.android.deskclock" />', sysconfig)
        permissions = make_image.default_apps_permissions(self.apps)
        ET.fromstring(permissions)
        self.assertIn('<exception package="com.android.deskclock">', permissions)
        self.assertIn('<permission name="android.permission.POST_NOTIFICATIONS" fixed="false" />', permissions)
        fs_config = make_image.default_apps_fs_config([by_name["camera"]])
        self.assertIn("system/app/DsaCamera 0 0 755 capabilities=0x0", fs_config)
        self.assertIn("system/app/DsaCamera/DsaCamera.apk 0 0 644 capabilities=0x0", fs_config)

    def test_fr42_default_apps_fs_config_keeps_the_case_mkfs_erofs_looks_up(self):
        # mkfs.erofs refused the image with "failed to find system/app/DsaCalculator in
        # canned fs_config" when these lines were lower cased: it matches paths with their case.
        for app in make_image.default_apps():
            fs_config = make_image.default_apps_fs_config([app])
            partition, rest = app["image"].split("/", 1)
            self.assertIn(f"{partition.lower()}/{rest} 0 0 644 capabilities=0x0", fs_config)
            self.assertIn(f"{partition.lower()}/{rest.rsplit('/', 1)[0]} 0 0 755 capabilities=0x0", fs_config)
        self.assertEqual(make_image.fs_config_path("SYSTEM/app/DsaCalculator"), "system/app/DsaCalculator")
        self.assertIn("system/etc/sysconfig/dsa-default-apps.xml 0 0 644 capabilities=0x0", fs_config)

    def test_fr42_make_image_refuses_default_apps_built_from_other_patches(self):
        apps_script = make_image._apps_script()
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp) / "default-apps"
            every = make_image.image_apps()
            for app in every:
                apk = Path(tmp) / f"{app['name']}.apk"
                apk.write_bytes(package_apk(app["package"]))
                apps_script.write_record(app, apk, folder, self.ANDROID)
            payloads, records = make_image.load_default_apps(folder, self.ANDROID)
            self.assertEqual(set(payloads), {app["image"] for app in every})
            self.assertEqual([r["name"] for r in records], [app["name"] for app in every])
            self.assertEqual(self.problems(records=records), [])

            record = folder / "music.json"
            written = json.loads(record.read_text())
            written["commit"] = "0" * 40
            record.write_text(json.dumps(written))
            with self.assertRaisesRegex(ValueError, "music was built from another commit"):
                make_image.load_default_apps(folder, self.ANDROID)
            record.unlink()
            with self.assertRaisesRegex(ValueError, "no Music app"):
                make_image.load_default_apps(folder, self.ANDROID)


class SystemScreensTests(unittest.TestCase):
    ANDROID = "android17"

    def setUp(self):
        self.apps = make_image.system_screen_apps()
        self.files = {app["image"]: package_apk(app["package"]) for app in self.apps if not make_image.in_apex(app)}
        self.files["SYSTEM/apex/com.android.permission.apex"] = b"apex"
        # The module apps are checked the same way: the Bluetooth app is in the Bluetooth APEX.
        self.files["SYSTEM/apex/com.android.bt.capex"] = b"apex"
        self.records = [{**make_image.default_app_provenance(app, self.ANDROID), "image": app["image"]}
                        for app in self.apps + make_image.module_apps()]

    def problems(self, files=None, records="same"):
        files = self.files if files is None else files
        return make_image.system_screens_problems(
            set(files), files.__getitem__, self.records if records == "same" else records, self.ANDROID)

    def test_fr34_each_system_screen_is_built_from_dsa_apps_in_the_published_apps_place(self):
        self.assertEqual({app["name"]: app["image"] for app in self.apps}, {
            "settings": "SYSTEM_EXT/priv-app/Settings/Settings.apk",
            "permissioncontroller": make_image.PERMISSION_CONTROLLER_IMAGE,
            "packageinstaller": "SYSTEM/priv-app/PackageInstaller/PackageInstaller.apk",
            "intentresolver": "SYSTEM/priv-app/IntentResolver/IntentResolver.apk",
        })
        self.assertEqual(self.problems(), [])
        for app in self.apps:
            # In place of the published app: nothing of it is taken out, and it is not a default app.
            self.assertEqual(app["replaces"], [])
            self.assertNotIn(app, make_image.default_apps())
        # Its compiled code is not taken out with a replaced app's: the image compiles it again
        # for the new APK's dex, as the published build compiled it.
        self.assertFalse(make_image.replaced_by_default_apps("SYSTEM_EXT/priv-app/Settings/oat/x86_64/Settings.odex"))

    def test_fr34_the_image_check_refuses_a_published_system_screen(self):
        # No record: the image may carry the published AOSP app.
        self.assertTrue(any("Settings screens were built from" in p or "does not say what the Settings" in p
                            for p in self.problems(records=None)))
        stale = [dict(r) for r in self.records]
        stale[0]["patches"] = {"0001-follow-the-dsa-design.patch": "0" * 64}
        self.assertTrue(any("other patches" in p for p in self.problems(records=stale)))
        # SettingsLib's patches are part of what Settings and PermissionController are built from.
        settings = next(r for r in self.records if r["name"] == "settings")
        self.assertIn("settingslib", settings["libraries"])
        changed = [dict(r) for r in self.records]
        for record in changed:
            if record["name"] == "settings":
                record["libraries"] = {"settingslib": {**record["libraries"]["settingslib"], "commit": "0" * 40}}
        self.assertTrue(any("Settings screens were built from another source" in p
                            for p in self.problems(records=changed)))
        missing = {k: v for k, v in self.files.items() if "IntentResolver" not in k}
        self.assertTrue(any("no Share sheet screens" in p for p in self.problems(missing)))
        renamed = dict(self.files)
        renamed["SYSTEM/priv-app/PackageInstaller/PackageInstaller.apk"] = package_apk("com.example")
        self.assertTrue(any("is com.example, not com.android.packageinstaller" in p for p in self.problems(renamed)))
        no_apex = {k: v for k, v in self.files.items() if "apex" not in k}
        self.assertTrue(any("no permission APEX" in p for p in self.problems(no_apex)))

    def test_fr26_the_image_check_refuses_the_published_bluetooth_app(self):
        # The published app hands the controller no GATT database: the image needs DSA's.
        records = [r for r in self.records if r["name"] != "bluetooth"]
        self.assertTrue(any("does not say what the Bluetooth app was built from" in p
                            for p in self.problems(records=records)))
        stale = [dict(r) for r in self.records]
        for record in stale:
            if record["name"] == "bluetooth":
                record["patches"] = {"android17/0001-hand-the-gatt-servers-database-to-the-controller.patch": "0" * 64}
        self.assertTrue(any("the Bluetooth app was built from another source" in p for p in self.problems(records=stale)))
        no_apex = {k: v for k, v in self.files.items() if "com.android.bt" not in k}
        self.assertTrue(any("no Bluetooth APEX, so it has no Bluetooth app" in p for p in self.problems(no_apex)))

    def test_fr34_system_screens_are_signed_on_their_own_partition_and_keep_their_configuration(self):
        by_name = {app["name"]: app for app in self.apps}
        self.assertEqual(
            make_image.default_app_apkcerts(by_name["settings"]),
            'name="Settings.apk" certificate="build/make/target/product/security/platform.x509.pem" '
            'private_key="build/make/target/product/security/platform.pk8" partition="system_ext"')
        self.assertIn('partition="system"', make_image.default_app_apkcerts(by_name["intentresolver"]))
        self.assertTrue(make_image.in_apex(by_name["permissioncontroller"]))
        self.assertFalse(make_image.in_apex(by_name["settings"]))
        # The default apps' sysconfig is not theirs.
        names = {app["name"] for app in make_image.default_apps()}
        self.assertFalse(names & set(by_name))


class DisplayRotationTests(unittest.TestCase):
    """The guest's display never turns by itself: the host turns each task's window with its
    desktop, and an app on a convertible turned upside down would otherwise be turned twice."""

    # A display settings file a build may bring, naming its display by unique id.
    BUILD_SETTINGS = (b"<?xml version='1.0' encoding='utf-8' standalone='yes' ?>\n"
                           b"<display-settings>\n"
                           b'    <display name="local:4619827259835644672" fixedToUserRotation="1" />\n'
                           b"</display-settings>\n")

    def _modify(self, root, extra=None):
        source = root / "target-files.zip"
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("SYSTEM/etc/selinux/plat_sepolicy.cil", "(type init)\n")
            archive.writestr("META/vendor_filesystem_config.txt", "vendor/bin/sh 0 2000 755 capabilities=0x0\n")
            for name, data in (extra or {}).items():
                archive.writestr(name, data)
        modified = root / "modified.zip"
        make_image.modify(source, modified)
        return zipfile.ZipFile(modified)

    @staticmethod
    def overlays():
        """The framework and SettingsProvider overlays as make_image builds them."""
        settings = {name.split("/", 1)[1]: value for name, value in make_image.SETTINGS_PROVIDER_DEFAULTS.items()}
        return {
            make_image.FRAMEWORK_OVERLAY_APK: apk_with_table(framework_overlay_table()),
            f"VENDOR/overlay/{make_image.SETTINGS_PROVIDER_OVERLAY_APK}": apk_with_table(booleans_table(settings)),
        }

    def test_fr26_the_guest_display_never_rotates_on_its_own(self):
        # Every release DSA ships gets the same files: the overlays are built against each
        # release's own framework-res and SettingsProvider, and the image is not made when one
        # of them lacks a resource the overlay replaces (missing_overlaid), so a release that
        # dropped config_supportAutoRotation or def_accelerometer_rotation fails its build.
        supported = json.loads((Path(make_image.__file__).parents[2] / "android-versions.json").read_text())
        self.assertLessEqual({16, 17}, set(supported["supported_majors"]))
        for major in supported["supported_majors"]:
            with self.subTest(android=major), tempfile.TemporaryDirectory() as tmp:
                # A file the build brings, under either partition, does not survive.
                extra = {make_image.DISPLAY_SETTINGS: self.BUILD_SETTINGS,
                         "PRODUCT/etc/display_settings.xml": self.BUILD_SETTINGS}
                with self._modify(Path(tmp), extra) as archive:
                    names = archive.namelist()
                    files = {name: archive.read(name) for name in names}
                files.update(self.overlays())
                self.assertEqual(make_image.display_rotation_problems(list(files), files.__getitem__), [])
                self.assertEqual(names.count(make_image.DISPLAY_SETTINGS), 1)
                self.assertNotIn("PRODUCT/etc/display_settings.xml", names)
                self.assertIn("vendor/etc/display_settings.xml 0 0 644 capabilities=0x0",
                              files["META/vendor_filesystem_config.txt"].decode())

                # The window manager's base settings fix the display, named by its port, to the
                # user rotation, which is 0: no app request and no sensor turns it.
                root = ET.fromstring(files[make_image.DISPLAY_SETTINGS])
                self.assertEqual(root.tag, "display-settings")
                self.assertEqual(root.find("config").get("identifier"), "1")
                display = root.find("display")
                self.assertEqual(display.get("name"), "port:0")
                self.assertEqual(display.get("fixedToUserRotation"), "2")
                self.assertEqual(display.get("userRotation"), "0")

        # The framework does not support auto-rotation, and a fresh data partition starts with
        # it off.
        self.assertIs(make_image.FRAMEWORK_OVERLAY_BOOLEANS["config_supportAutoRotation"], False)
        self.assertIn("bool/config_supportAutoRotation", make_image.framework_overlaid())
        self.assertIs(make_image.SETTINGS_PROVIDER_DEFAULTS["bool/def_accelerometer_rotation"], False)
        with tempfile.TemporaryDirectory() as tmp:
            make_image.framework_overlay_sources(Path(tmp) / "framework")
            make_image.design_overlay_sources(Path(tmp) / "settings", make_image.SETTINGS_PROVIDER_OVERLAY_APK)
            framework = (Path(tmp) / "framework/res/values/dsa.xml").read_text()
            settings = (Path(tmp) / "settings/res/values/dsa.xml").read_text()
        self.assertIn('<bool name="config_supportAutoRotation">false</bool>', framework)
        self.assertIn('<bool name="def_accelerometer_rotation">false</bool>', settings)

    def test_fr26_check_image_rejects_an_image_whose_display_can_turn(self):
        good = {make_image.DISPLAY_SETTINGS: make_image.display_settings_xml().encode(), **self.overlays()}
        self.assertEqual(make_image.display_rotation_problems(list(good), good.__getitem__), [])
        framework = make_image.FRAMEWORK_OVERLAY_APK
        settings = f"VENDOR/overlay/{make_image.SETTINGS_PROVIDER_OVERLAY_APK}"
        auto = make_image.AUTO_ROTATION
        for change, wanted in [
            # Cuttlefish's framework: auto-rotation supported.
            ({framework: apk_with_table(framework_overlay_table(
                booleans={**make_image.FRAMEWORK_OVERLAY_BOOLEANS, auto: True}))},
             f"{auto} is true, not false"),
            # An overlay made before the switch.
            ({framework: apk_with_table(framework_overlay_table(
                booleans={k: v for k, v in make_image.FRAMEWORK_OVERLAY_BOOLEANS.items() if k != auto}))},
             f"{auto} has no value"),
            # Cuttlefish's SettingsProvider default.
            ({settings: apk_with_table(booleans_table({"def_bluetooth_on": False, "def_accelerometer_rotation": True}))},
             "def_accelerometer_rotation is true, not false"),
            ({settings: b"not an apk"}, "its resource table cannot be read"),
            ({framework: None}, f"{framework} is missing"),
            ({make_image.DISPLAY_SETTINGS: None}, "display_settings.xml is missing"),
            ({"PRODUCT/etc/display_settings.xml": self.BUILD_SETTINGS},
             "the window manager reads it instead"),
            ({make_image.DISPLAY_SETTINGS: self.BUILD_SETTINGS}, "does not name displays by port"),
            ({make_image.DISPLAY_SETTINGS: make_image.display_settings_xml().replace(
                'fixedToUserRotation="2"', 'fixedToUserRotation="1"').encode()},
             "does not fix port:0 to the user rotation"),
            ({make_image.DISPLAY_SETTINGS: make_image.display_settings_xml().replace("port:0", "port:1").encode()},
             "has no entry for port:0"),
            ({make_image.DISPLAY_SETTINGS: b"<display-settings>"}, "cannot be read"),
        ]:
            with self.subTest(wanted=wanted):
                files = {**good, **change}
                files = {name: data for name, data in files.items() if data is not None}
                problems = make_image.display_rotation_problems(list(files), files.__getitem__)
                self.assertEqual(len(problems), 1, problems)
                self.assertIn(wanted, problems[0])

    def test_fr26_check_image_checks_the_display_rotation(self):
        check_script = Path(__file__).with_name("check-image.py").read_text()
        self.assertIn("make_image.display_rotation_problems(names, z.read)", check_script)

    def test_fr26_the_guest_display_is_named_by_the_legacy_primary_port(self):
        # SurfaceFlinger names a display by its EDID's port when the hwcomposer gives
        # identification data, and by the legacy primary port, 0, when it gives none. The
        # display settings name port:0, so they hold only while DSA's hwcomposer gives none.
        source = (Path(make_image.__file__).parents[1] / "hwcomposer/src/composer_client.cpp").read_text()
        start = source.index("ComposerClient::getDisplayIdentificationData(")
        body = source[start:source.index("\n}\n", start)]
        self.assertIn("EX_UNSUPPORTED", body)


if __name__ == "__main__":
    unittest.main()
