//! zram's backing device in the guest: the host's disk for it, encrypted for the boot, and the
//! pages each writeback keeps in zram.

use std::time::Duration;

use dsa_guest_channeld::zram_backing::{
    crypt_params, crypt_sectors, disk_reads, dm, gone, is_kept, no_partition, partition_of, runs,
    swap_entry, swap_type, swappable_ranges, DiskReads, KeptProcess, Partition, RunReport, Step,
    EAGAIN, EIO, ENOSPC, KEY_BYTES, MAPPING_NAME, PARTITION_NAME,
};

#[test]
fn nfr1_the_guest_finds_the_hosts_disk_for_zram_by_its_partitions_name() {
    let uevent = "MAJOR=8\nMINOR=65\nDEVNAME=sde1\nDEVTYPE=partition\nDISKSEQ=9\nPARTN=1\n\
                  PARTNAME=dsa_zram_backing\n";
    assert_eq!(
        partition_of("sde1", uevent, "2097152\n"),
        Some(Partition {
            block: "sde1".into(),
            major: 8,
            minor: 65,
            sectors: 2_097_152
        })
    );
    // The same host's disk name as the host core writes it.
    assert_eq!(PARTITION_NAME, "dsa_zram_backing");
    // Another partition, or the whole disk, is not it.
    let other = uevent.replace("PARTNAME=dsa_zram_backing", "PARTNAME=userdata");
    assert_eq!(partition_of("sde1", &other, "2097152"), None);
    let disk = uevent.replace("DEVTYPE=partition", "DEVTYPE=disk");
    assert_eq!(partition_of("sde", &disk, "2101248"), None);
    assert_eq!(partition_of("sde1", uevent, "not a size"), None);
}

#[test]
fn nfr1_zrams_backing_device_is_encrypted_with_a_key_for_the_boot() {
    // AES-XTS as Android encrypts file contents, a 512-bit key, 4 KiB sectors (one tweak a
    // page), and no work queue between a page read back and the process that waits for it.
    let key: Vec<u8> = (0..KEY_BYTES as u8).collect();
    let params = crypt_params(&key, 8, 65);
    let fields: Vec<&str> = params.split(' ').collect();
    assert_eq!(fields[0], "aes-xts-plain64");
    assert_eq!(fields[1].len(), 128);
    assert!(fields[1].starts_with("000102030405"));
    assert_eq!(fields[2..5], ["0", "8:65", "0"]);
    assert_eq!(
        fields[5..],
        [
            "3",
            "no_read_workqueue",
            "no_write_workqueue",
            "sector_size:4096"
        ]
    );
    // The mapping covers whole 4 KiB sectors of the partition.
    assert_eq!(crypt_sectors(2_097_152), 2_097_152);
    assert_eq!(crypt_sectors(2_097_157), 2_097_152);
    assert_eq!(MAPPING_NAME, "dsa-zram-backing");
}

#[test]
fn nfr1_the_device_mapper_calls_follow_the_kernels_layout() {
    // _IOWR(0xfd, nr, struct dm_ioctl), the struct 312 bytes.
    assert_eq!(dm::DEV_CREATE, 0xC138_FD03);
    assert_eq!(dm::DEV_REMOVE, 0xC138_FD04);
    assert_eq!(dm::DEV_SUSPEND, 0xC138_FD06);
    assert_eq!(dm::TABLE_LOAD, 0xC138_FD09);
    let create = dm::header(MAPPING_NAME, dm::HEADER_BYTES, 0, 0);
    assert_eq!(create.len(), 312);
    let u32_at = |b: &[u8], at: usize| u32::from_ne_bytes(b[at..at + 4].try_into().unwrap());
    assert_eq!([u32_at(&create, 0), u32_at(&create, 4)], [4, 0]);
    assert_eq!(u32_at(&create, 12), 312, "data_size");
    assert_eq!(u32_at(&create, 16), 312, "data_start");
    assert_eq!(
        &create[48..48 + MAPPING_NAME.len()],
        MAPPING_NAME.as_bytes()
    );
    assert_eq!(create[48 + MAPPING_NAME.len()], 0);

    let params = b"aes-xts-plain64 00 0 8:65 0";
    let table = dm::table_load(MAPPING_NAME, 2_097_152, "crypt", params);
    // The header, one target spec of 40 bytes, the parameters with a NUL, padded to 8.
    let padded = (params.len() + 1).div_ceil(8) * 8;
    assert_eq!(table.len(), 312 + 40 + padded);
    assert_eq!(u32_at(&table, 12) as usize, table.len());
    assert_eq!(u32_at(&table, 20), 1, "one target");
    assert_eq!(u32_at(&table, 28), dm::SECURE_DATA_FLAG, "the key is wiped");
    let spec = &table[312..];
    assert_eq!(u64::from_ne_bytes(spec[0..8].try_into().unwrap()), 0);
    assert_eq!(
        u64::from_ne_bytes(spec[8..16].try_into().unwrap()),
        2_097_152
    );
    assert_eq!(u32_at(spec, 20) as usize, 40 + padded);
    assert_eq!(&spec[24..29], b"crypt");
    assert_eq!(&spec[40..40 + params.len()], params);
    assert_eq!(spec[40 + params.len()], 0);
    assert_eq!(table.len() % 8, 0);

    // The device the kernel answers, encoded as huge_encode_dev does.
    let mut reply = dm::header(MAPPING_NAME, dm::HEADER_BYTES, 0, 0);
    let (major, minor) = (253u64, 0x123u64);
    let dev = (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12);
    reply[40..48].copy_from_slice(&dev.to_ne_bytes());
    assert_eq!(dm::dev_of(&reply), Some((253, 0x123)));
}

#[test]
fn nfr2_push_notifications_keep_their_pages_in_zram() {
    // Google Play services receive pushes (the owner's PC: "GCM: Message from" in
    // com.google.android.gms itself): a page of theirs read back from the disk costs some 100 µs
    // where zram costs 5.
    assert_eq!(
        is_kept(b"com.google.android.gms.persistent\0"),
        Some("com.google.android.gms")
    );
    assert_eq!(
        is_kept(b"com.google.android.gms\0"),
        Some("com.google.android.gms")
    );
    assert_eq!(
        is_kept(b"com.google.android.gms:snet\0"),
        Some("com.google.android.gms")
    );
    // Everything else goes when it is cold: system_server, the Play Store, the media provider,
    // and DSA's agent, whose pages in use stay warm because it runs every half minute.
    for name in [
        &b"system_server\0"[..],
        b"io.github.thisisthepy.dsa.agent\0",
        b"com.android.vending\0",
        b"com.google.android.gmsx\0",
        b"com.android.providers.media.module\0",
        b"",
    ] {
        assert_eq!(is_kept(name), None, "{}", String::from_utf8_lossy(name));
    }
}

#[test]
fn nfr2_the_kept_pages_are_found_in_the_ranges_that_can_be_swapped() {
    let maps = "\
12c00000-52c00000 rw-p 00000000 00:00 0                                  [anon:dalvik-main space (region space)]
5b2000000-5b2100000 rw-p 00000000 00:00 0
70000000-70400000 r--p 00000000 fe:00 1234                               /system/framework/boot.art
70400000-70500000 rw-p 00400000 fe:00 1234                               /system/framework/boot.art
7a000000-7a100000 rw-s 00000000 00:01 77                                 /memfd:jit-cache (deleted)
7b000000-7b001000 r-xp 00000000 fe:00 99                                 /system/lib64/libc.so
7ffe0000-7fff0000 rw-p 00000000 00:00 0                                  [stack]
";
    assert_eq!(
        swappable_ranges(maps),
        [
            (0x12c0_0000, 0x52c0_0000),
            (0x5_b200_0000, 0x5_b210_0000),
            (0x7040_0000, 0x7050_0000),
            (0x7ffe_0000, 0x7fff_0000),
        ]
    );
    // pagemap: bit 63 present, bit 62 swapped, bits 0-4 the type, 5-54 the offset.
    let swapped = |kind: u64, offset: u64| (1u64 << 62) | (offset << 5) | kind;
    assert_eq!(swap_entry(swapped(0, 4096)), Some((0, 4096)));
    assert_eq!(swap_entry(swapped(1, 7)), Some((1, 7)));
    assert_eq!(swap_entry(1 << 63 | 1234), None, "a resident page");
    assert_eq!(swap_entry(0), None, "a page never touched");
    // zram0 is the first swap area of a boot, type 0; zram1 comes after it.
    let swaps = "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n\
                 /dev/block/zram0                        partition\t1016828\t\t326656\t\t-2\n\
                 /dev/block/zram1                        partition\t262140\t\t0\t\t-3\n";
    assert_eq!(swap_type(swaps, "/dev/block/zram0"), Some(0));
    assert_eq!(swap_type(swaps, "/dev/block/zram1"), Some(1));
    assert_eq!(swap_type(swaps, "/dev/block/zram2"), None);
    // The slots are read in runs, so a few reads touch them all.
    assert_eq!(
        runs(vec![9, 3, 4, 5, 5, 20, 6, 21], 64),
        [(3, 4), (9, 1), (20, 2)]
    );
    assert_eq!(runs((0..130).collect(), 64), [(0, 64), (64, 64), (128, 2)]);
}

#[test]
fn nfr2_the_backing_devices_read_time_is_measured() {
    let stats = "   8      64 sde 120 0 960 18 4 0 32 1 0 20 19 0 0 0 0 0 0\n\
                 253       0 dm-0 4000 0 32000 520 16384 0 131072 2100 0 900 2620 0 0 0 0 0 0\n";
    let reads = disk_reads(stats, "dm-0").unwrap();
    assert_eq!(
        reads,
        DiskReads {
            reads: 4000,
            ms: 520
        }
    );
    assert_eq!(reads.average_us(), Some(130));
    assert_eq!(disk_reads(stats, "dm-1"), None);
    assert_eq!(DiskReads { reads: 0, ms: 0 }.average_us(), None);
}

#[test]
fn nfr1_a_writeback_run_tells_a_spent_budget_from_a_failure() {
    // zram answers EIO both when the budget runs out and when the disk refuses a page; the
    // budget left tells which.
    assert_eq!(Step::of(Ok(()), 100), Step::Done);
    assert_eq!(Step::of(Err(EIO), 0), Step::BudgetSpent);
    assert_eq!(Step::of(Err(EIO), 10), Step::Failed(EIO));
    assert_eq!(Step::of(Err(ENOSPC), 10), Step::DiskFull);
    assert_eq!(Step::of(Err(EAGAIN), 10), Step::Busy);

    let report = RunReport {
        age_secs: 240,
        budget_pages: 16384,
        kept: vec![
            KeptProcess {
                name: "com.google.android.gms.persistent".into(),
                pid: 1211,
                pages: 3000,
            },
            KeptProcess {
                name: "com.google.android.gms.unstable".into(),
                pid: 1460,
                pages: 1200,
            },
        ],
        kept_failure: None,
        huge: Step::Done,
        idle: Some(Step::BudgetSpent),
        written_pages: 16384,
        store_before_kb: 70_656,
        store_after_kb: 54_272,
        reads: Some(DiskReads {
            reads: 4000,
            ms: 520,
        }),
        took: Duration::from_millis(1840),
        undone: Vec::new(),
    };
    assert_eq!(
        report.line(),
        "zram writeback run: marked pages unused for 240 s idle, kept 16800 KiB of Google \
         Play services' swapped pages in zram (com.google.android.gms.persistent 12000 KiB, \
         com.google.android.gms.unstable 4800 KiB), wrote 65536 KiB of a budget of 65536 \
         KiB in 1840 ms (incompressible pages: all written; the rest: the budget ran out); zram \
         store 70656 -> 54272 KiB; the backing device has served 4000 reads since boot, 130 µs \
         each on average"
    );
    // A run that cannot keep them writes nothing, and says why.
    let refused = RunReport {
        kept: Vec::new(),
        kept_failure: Some("/dev/block/zram0: Permission denied".into()),
        huge: Step::NotTried,
        idle: None,
        written_pages: 0,
        reads: None,
        ..report
    };
    let line = refused.line();
    assert!(
        line.contains("kept nothing in zram (/dev/block/zram0: Permission denied)"),
        "{line}"
    );
    assert!(line.contains("incompressible pages: not tried; the rest: not tried"));
    assert!(line.ends_with("the backing device has served no read since boot"));
}

#[test]
fn nfr1_a_writeback_run_names_the_file_and_the_error_of_each_failure() {
    // A refused write says which of zram's files refused it and why, so a denial on the guest
    // is found from the log line alone.
    let report = RunReport {
        age_secs: 240,
        budget_pages: 16384,
        kept: Vec::new(),
        kept_failure: None,
        huge: Step::BudgetRefused(13),
        idle: None,
        written_pages: 0,
        store_before_kb: 70_656,
        store_after_kb: 70_656,
        reads: None,
        took: Duration::from_millis(3),
        undone: vec![
            "writing 1 to /sys/devices/virtual/block/zram0/compact: Permission denied (os error 13)"
                .into(),
        ],
    };
    let line = report.line();
    assert!(
        line.contains("/sys/devices/virtual/block/zram0/writeback_limit refused the budget"),
        "{line}"
    );
    assert!(line.contains("(os error 13)"), "{line}");
    assert!(
        line.ends_with(
            "; not done: writing 1 to /sys/devices/virtual/block/zram0/compact: Permission denied \
             (os error 13)"
        ),
        "{line}"
    );
    // A writeback zram failed for another reason than the budget or a full disk.
    let failed = RunReport {
        huge: Step::Done,
        idle: Some(Step::Failed(EIO)),
        undone: Vec::new(),
        ..report
    };
    let line = failed.line();
    assert!(
        line.contains("the rest: writing /sys/devices/virtual/block/zram0/writeback failed"),
        "{line}"
    );
    assert!(line.contains("(os error 5)"), "{line}");
    assert!(!line.contains("not done"), "{line}");
}

#[test]
fn nfr1_a_setup_that_cannot_read_a_block_device_says_which_and_why() {
    // The partition is looked for among every block device; one whose files could not be read
    // may be it, so the failure names those files and the errors.
    let none = no_partition(&[]);
    assert_eq!(
        none,
        "no block device in /sys/class/block is a partition named dsa_zram_backing: the host \
         attached no disk for it"
    );
    let refused = no_partition(&[
        "reading /sys/class/block/sdb1/uevent: Permission denied (os error 13)".into(),
    ]);
    assert!(refused.contains("dsa_zram_backing"), "{refused}");
    assert!(
        refused.contains("reading /sys/class/block/sdb1/uevent: Permission denied (os error 13)"),
        "{refused}"
    );
    // A process that ended between the listing and the read is gone, not refused.
    assert!(gone(&std::io::Error::from(std::io::ErrorKind::NotFound)));
    assert!(gone(&std::io::Error::from_raw_os_error(3)), "ESRCH");
    assert!(!gone(&std::io::Error::from_raw_os_error(13)), "EACCES");
}
