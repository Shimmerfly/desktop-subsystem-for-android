//! Which files the page cache holds, file by file: the walk's choice of mounts, its records,
//! who each file's cache is for, and the report lines (the memory report's page cache walk).

use std::collections::HashMap;

use dsa_guest_channeld::loop_devices::LoopDevice;
use dsa_guest_channeld::memory_report::{report, Sources};
use dsa_guest_channeld::page_cache_files::{
    encode, owner, parse, report_lines, walk_mounts, FileCache, LoopCache, Walk, WalkStats, MODE,
    PROGRAM,
};

#[test]
fn nfr1_the_walk_visits_each_page_cache_file_system_once_and_not_the_disks_mapped_in_place() {
    // The system disk is mapped in place (its pages are the host's), FUSE serves /data/media
    // again, tmpfs is shared memory: none is walked. /data is walked once, from its root, not
    // again through its bind mounts; an APEX from its shorter mount point.
    let mountinfo = "\
20 1 253:0 / /system ro,relatime shared:1 - erofs /dev/block/dm-0 ro,dax=always\n\
30 20 253:5 / /data rw,nosuid,nodev,noatime shared:2 - ext4 /dev/block/dm-5 rw,seclabel\n\
31 20 253:5 /media /mnt/pass_through/0/emulated rw shared:2 - ext4 /dev/block/dm-5 rw,seclabel\n\
40 20 7:8 / /apex/com.android.art@1 ro,nodev,noatime - ext4 /dev/block/loop8 ro,seclabel\n\
41 20 7:8 / /apex/com.android.art ro,nodev,noatime - ext4 /dev/block/loop8 ro,seclabel\n\
50 20 0:44 / /storage/emulated rw - fuse /dev/fuse rw\n\
51 20 0:20 / /dev rw - tmpfs tmpfs rw\n\
60 20 259:2 / /mnt/dsa-addons ro - erofs /dev/block/pmem1p1 ro\n\
70 20 254:3 /media /mnt/runtime/a rw - ext4 /dev/block/vdb rw\n\
71 20 254:3 /media/0 /mnt/runtime/b rw - ext4 /dev/block/vdb rw\n\
72 20 254:3 /other /mnt/runtime/c rw - ext4 /dev/block/vdb rw\n";
    let points: Vec<String> = walk_mounts(mountinfo)
        .into_iter()
        .map(|m| m.mount_point)
        .collect();
    assert_eq!(
        points,
        [
            "/apex/com.android.art",
            "/data",
            "/mnt/dsa-addons",
            "/mnt/runtime/a",
            "/mnt/runtime/c"
        ]
    );
    // The report starts the walk as this binary's own mode.
    assert_eq!(MODE, "--page-cache-files");
    assert_eq!(PROGRAM, "/vendor/bin/dsa-channeld");
}

#[test]
fn nfr1_the_walks_records_come_back_whole() {
    let walk = Walk {
        files: vec![
            FileCache {
                path: "/data/data/skplanet.musicmate/cache/a song.exo".into(),
                mount_point: "/data".into(),
                cached_kib: 90000,
                dirty_kib: 512,
                evicted_kib: Some(30000),
            },
            FileCache {
                path: "/data/app/x\ty".into(),
                mount_point: "/data".into(),
                cached_kib: 4,
                dirty_kib: 0,
                evicted_kib: None,
            },
        ],
        loops: vec![LoopCache {
            device: LoopDevice {
                name: "loop63".into(),
                backing_file: "/data/per_boot/zram_swap".into(),
                deleted: true,
                offset: 0,
                direct_io: Some(true),
            },
            backing_cached_kib: None,
        }],
        stats: WalkStats {
            files: 5000,
            not_read: 12,
            millis: 840,
            cut_short: true,
            mincore: false,
        },
        missing: vec!["/proc/self/mountinfo could not be read: denied".into()],
    };
    let back = parse(&encode(&walk));
    // A tab in a file name, which would split the record, becomes `?`.
    let mut expected = walk.clone();
    expected.files[1].path = "/data/app/x?y".into();
    assert_eq!(back, expected);
    // A line that does not parse is left out.
    assert!(parse("file\tlots\t0\t-\t/data\t/x\nnonsense\n")
        .files
        .is_empty());
}

#[test]
fn nfr1_the_page_cache_owner_is_the_package_apex_or_part_of_the_system() {
    let cases = [
        (
            "/data/app/~~KoMd==/com.android.vending-M1o-qdJ5Vs0k2lzRR4mjvw==/base.apk",
            "package com.android.vending",
        ),
        ("/data/app/com.example-1/base.apk", "package com.example"),
        (
            "/data/data/skplanet.musicmate/cache/exo/1.v3.exo",
            "package skplanet.musicmate",
        ),
        (
            "/data/user/0/com.google.android.gms/databases/x.db",
            "package com.google.android.gms",
        ),
        (
            "/data/user_de/0/com.google.android.gms/app_chimera/current_config.fb",
            "package com.google.android.gms",
        ),
        (
            "/data/media/0/Android/data/skplanet.musicmate/files/song",
            "package skplanet.musicmate",
        ),
        ("/data/media/0/Music/a.mp3", "shared storage"),
        (
            "/data/misc/profiles/cur/0/com.android.vending/primary.prof",
            "package com.android.vending",
        ),
        (
            "/data/misc/profiles/ref/com.android.vending/primary.prof",
            "package com.android.vending",
        ),
        (
            "/apex/com.android.art/lib64/libart.so",
            "apex com.android.art",
        ),
        (
            "/apex/com.android.art@1/lib64/libart.so",
            "apex com.android.art",
        ),
        (
            "/data/apex/decompressed/com.android.art@1.decompressed.apex",
            "apex images",
        ),
        ("/data/per_boot/zram_swap", "zram backing file"),
        ("/data/system/dropbox/system_server_wtf@1.txt", "logs"),
        ("/data/misc/logd/logcat", "logs"),
        ("/data/tombstones/tombstone_00", "logs"),
        ("/data/system/packages.xml", "system_server"),
        ("/data/system_ce/0/recent_tasks/1_task.xml", "system_server"),
        ("/data/misc/wifi/WifiConfigStore.xml", "misc wifi"),
        ("/data/vendor/dsa/gapps/system.img", "dsa"),
        (
            "/data/dalvik-cache/x86_64/system@framework@boot.art",
            "dalvik-cache",
        ),
        ("/metadata/vold/key", "other /metadata"),
    ];
    for (path, expected) in cases {
        assert_eq!(owner(path), expected, "{path}");
    }
}

/// FLO's files and two others, as a walk would find them with FLO open.
fn flo_walk() -> Walk {
    let file = |path: &str, mount: &str, cached: u64, evicted: Option<u64>| FileCache {
        path: path.into(),
        mount_point: mount.into(),
        cached_kib: cached,
        dirty_kib: 0,
        evicted_kib: evicted,
    };
    Walk {
        files: vec![
            file(
                "/data/app/~~a==/skplanet.musicmate-b==/base.apk",
                "/data",
                13000,
                Some(2000),
            ),
            file(
                "/data/data/skplanet.musicmate/cache/exo/song.exo",
                "/data",
                90000,
                Some(30000),
            ),
            file(
                "/data/data/skplanet.musicmate/databases/flo.db",
                "/data",
                4000,
                Some(0),
            ),
            file(
                "/apex/com.android.art/lib64/libart.so",
                "/apex/com.android.art",
                10000,
                Some(0),
            ),
            file(
                "/data/user_de/0/com.google.android.gms/app_chimera/x.apk",
                "/data",
                20000,
                None,
            ),
        ],
        stats: WalkStats {
            files: 5000,
            not_read: 12,
            millis: 840,
            cut_short: false,
            mincore: false,
        },
        ..Walk::default()
    }
}

#[test]
fn nfr1_the_report_groups_the_unmapped_page_cache_by_mount_and_owner() {
    // The owner's PC, 1.0.1-dev.42, FLO open: 254 MiB of page cache no process mapped, which
    // the report could not name. Each file's unmapped part is what it holds less what the
    // processes map of it.
    let mapped: HashMap<String, u64> = [
        (
            "/data/app/~~a==/skplanet.musicmate-b==/base.apk".to_string(),
            12000,
        ),
        ("/apex/com.android.art/lib64/libart.so".to_string(), 9553),
    ]
    .into_iter()
    .collect();
    let lines = report_lines(&flo_walk(), &mapped, Some(260205), "");
    let expected = [
        "page-cache-walk 5 137000 115447 32000 5000 12 840",
        // What no file the walk opened holds: compressed caches, deleted files, block devices.
        "page-cache-not-walked 144758",
        "page-cache-group 107000 95000 32000 3 /data package skplanet.musicmate",
        "page-cache-group 20000 20000 0 1 /data package com.google.android.gms",
        "page-cache-group 10000 447 0 1 /apex/com.android.art apex com.android.art",
        "page-cache-unmapped-file 90000 90000 30000 /data/data/skplanet.musicmate/cache/exo/song.exo",
        "page-cache-unmapped-file 20000 20000 0 /data/user_de/0/com.google.android.gms/app_chimera/x.apk",
        "page-cache-unmapped-file 4000 4000 0 /data/data/skplanet.musicmate/databases/flo.db",
        "page-cache-unmapped-file 1000 13000 2000 /data/app/~~a==/skplanet.musicmate-b==/base.apk",
        "page-cache-unmapped-file 447 10000 0 /apex/com.android.art/lib64/libart.so",
        // What the kernel evicted lately: reading it again counts as read back.
        "page-cache-evicted-file 30000 90000 /data/data/skplanet.musicmate/cache/exo/song.exo",
        "page-cache-evicted-file 2000 13000 /data/app/~~a==/skplanet.musicmate-b==/base.apk",
    ];
    assert_eq!(lines, expected);
    // A walk cut short, or one that could not tell what was evicted, says so.
    let mut short = flo_walk();
    short.stats.cut_short = true;
    short.stats.mincore = true;
    let lines = report_lines(&short, &mapped, None, "");
    assert_eq!(
        lines[0],
        "page-cache-walk 5 137000 115447 32000 5000 12 840 cut-short mincore"
    );
    assert!(!lines.iter().any(|l| l.starts_with("page-cache-not-walked")));
}

#[test]
fn nfr1_a_loop_device_reading_its_backing_file_through_the_page_cache_shows_the_second_copy() {
    let mut walk = Walk {
        files: vec![
            FileCache {
                path: "/apex/com.android.art/lib64/libart.so".into(),
                mount_point: "/apex/com.android.art".into(),
                cached_kib: 10000,
                dirty_kib: 0,
                evicted_kib: Some(0),
            },
            FileCache {
                path: "/mnt/old-gapps/product/app/x.apk".into(),
                mount_point: "/mnt/old-gapps".into(),
                cached_kib: 40000,
                dirty_kib: 0,
                evicted_kib: Some(0),
            },
        ],
        ..Walk::default()
    };
    let device = |name: &str, backing: &str, dio: bool, deleted: bool| LoopDevice {
        name: name.into(),
        backing_file: backing.into(),
        deleted,
        offset: 0,
        direct_io: Some(dio),
    };
    walk.loops = vec![
        // An APEX image on the disk mapped in place, read with direct I/O: no second copy.
        LoopCache {
            device: device("loop8", "/system/apex/com.android.art.apex", true, false),
            backing_cached_kib: Some(0),
        },
        // An image read through the page cache: its bytes are held twice.
        LoopCache {
            device: device("loop20", "/data/vendor/dsa/old/gapps.img", false, false),
            backing_cached_kib: Some(150000),
        },
        // zram's backing file, deleted once the boot completed: nothing can open it.
        LoopCache {
            device: device("loop63", "/data/per_boot/zram_swap", true, true),
            backing_cached_kib: None,
        },
    ];
    let mountinfo = "\
40 20 7:8 / /apex/com.android.art@1 ro - ext4 /dev/block/loop8 ro\n\
41 20 7:8 / /apex/com.android.art ro - ext4 /dev/block/loop8 ro\n\
42 20 7:20 / /mnt/old-gapps ro - erofs /dev/block/loop20 ro\n";
    let lines = report_lines(&walk, &HashMap::new(), None, mountinfo);
    let loops: Vec<&String> = lines.iter().filter(|l| l.starts_with("loop")).collect();
    assert_eq!(
        loops,
        [
            "loop loop8 dio=on 0 10000 /apex/com.android.art /system/apex/com.android.art.apex",
            "loop loop20 dio=off 150000 40000 /mnt/old-gapps /data/vendor/dsa/old/gapps.img",
            "loop loop63 dio=on unknown 0 - /data/per_boot/zram_swap (deleted)",
            "loop-backing-cached 150000 2",
        ]
    );
}

#[test]
fn nfr1_the_memory_report_carries_the_page_cache_walk_or_says_why_not() {
    let records = encode(&flo_walk());
    let lines = report(&Sources {
        meminfo: Some("Cached:  300000 kB\nShmem:  1000 kB\n".into()),
        page_cache_walk: Some(Ok(records)),
        ..Sources::default()
    });
    let walk = lines
        .iter()
        .position(|l| l.starts_with("page-cache-walk "))
        .expect("the walk's lines");
    assert_eq!(lines.last().map(String::as_str), Some("end"));
    assert!(walk < lines.len() - 1);
    // No process's smaps here, so all the page cache beyond shared memory is unmapped.
    assert!(lines.contains(&"page-cache-not-walked 162000".to_string()));
    let failed = report(&Sources {
        page_cache_walk: Some(Err("could not be started: denied".into())),
        ..Sources::default()
    });
    assert!(failed.contains(&"missing page-cache-walk could not be started: denied".to_string()));
    // Every line is one record of the kernel log.
    assert!(lines.iter().all(|l| !l.contains('\n') && l.len() < 900));
}
