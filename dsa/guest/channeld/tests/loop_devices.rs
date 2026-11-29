//! Which file backs each loop device and whether the kernel reads it with direct I/O, as the
//! daemon logs it once Android has booted.

use dsa_guest_channeld::loop_devices::{
    encrypted_direct_io, mount_of, parse, summary_line, unescape, LoopDevice,
};

#[test]
fn nfr1_loop_devices_are_read_with_their_backing_file_and_direct_io_flag() {
    // zram's backing file is deleted once the boot completes and stays open in the device.
    let zram = parse(
        "loop63",
        "/data/per_boot/zram_swap (deleted)\n",
        Some("0\n"),
        Some("1\n"),
    )
    .unwrap();
    assert_eq!(
        zram,
        LoopDevice {
            name: "loop63".into(),
            backing_file: "/data/per_boot/zram_swap".into(),
            deleted: true,
            offset: 0,
            direct_io: Some(true),
        }
    );
    let apex = parse(
        "loop8",
        "/system/apex/com.android.art.apex\n",
        Some("4096\n"),
        Some("?"),
    )
    .unwrap();
    assert_eq!(apex.offset, 4096);
    assert_eq!(apex.direct_io, None);
    assert!(!apex.deleted);
    // A device with no backing file is not in use.
    assert_eq!(parse("loop3", "\n", None, None), None);
}

/// Four loop devices as Android 17 sets them up on the direct-mapped disk: APEX images on the
/// system disk, and zram's backing file on /data.
fn devices() -> Vec<LoopDevice> {
    let device = |name: &str, backing: &str, dio: bool, deleted: bool| LoopDevice {
        name: name.into(),
        backing_file: backing.into(),
        deleted,
        offset: 0,
        direct_io: Some(dio),
    };
    vec![
        device("loop1", "/system/apex/com.android.art.apex", true, false),
        device("loop2", "/system/apex/com.android.i18n.apex", true, false),
        device(
            "loop9",
            "/system/apex/com.android.tethering.apex",
            false,
            false,
        ),
        device("loop63", "/data/per_boot/zram_swap", true, true),
    ]
}

#[test]
fn nfr1_the_boot_log_says_which_loop_devices_read_their_backing_file_with_direct_io() {
    // fs_mgr asks for direct I/O on zram's backing file, but ext4 serves direct I/O to an
    // encrypted file through the page cache unless /data is mounted with inlinecrypt, and the
    // guest's is not: every page zram writes there is cached as well.
    let mountinfo = "\
20 1 253:0 / /system ro - erofs /dev/block/dm-0 ro,dax=always\n\
30 1 253:5 / /data rw,nosuid - ext4 /dev/block/dm-5 rw,seclabel\n";
    assert_eq!(
        summary_line(&devices(), mountinfo),
        "loop devices: 4 in use; /data/per_boot: 1 with direct I/O, 1 of them deleted while in \
         use (on /data, ext4 without inlinecrypt: an encrypted backing file there is read and \
         written through the page cache whatever the flag says); /system/apex: 2 with direct \
         I/O, 1 without (loop9)"
    );
    // With inline encryption the flag is what happens.
    let inline = mountinfo.replace("rw,seclabel", "rw,seclabel,inlinecrypt");
    assert!(!summary_line(&devices(), &inline).contains("whatever the flag says"));
    assert_eq!(summary_line(&[], mountinfo), "loop devices: none in use");
}

#[test]
fn nfr1_a_backing_file_is_placed_on_its_mount_by_the_longest_mount_point() {
    let mountinfo = "\
1 0 253:0 / / ro - erofs /dev/block/dm-0 ro\n\
30 1 253:5 / /data rw - ext4 /dev/block/dm-5 rw,seclabel\n\
31 30 253:6 / /data/media rw - f2fs /dev/block/dm-6 rw\n\
32 1 0:9 / /my\\040disk rw - vfat /dev/block/sdb1 rw\n";
    assert_eq!(
        mount_of(mountinfo, "/data/per_boot").map(|(p, t, _)| (p, t)),
        Some(("/data".to_string(), "ext4"))
    );
    assert_eq!(
        mount_of(mountinfo, "/data/media/0").map(|(p, t, _)| (p, t)),
        Some(("/data/media".to_string(), "f2fs"))
    );
    // A folder whose name only starts like a mount point is not on it.
    assert_eq!(
        mount_of(mountinfo, "/database").map(|(p, _, _)| p),
        Some("/".to_string())
    );
    assert_eq!(
        mount_of(mountinfo, "/my disk/x").map(|(p, _, _)| p),
        Some("/my disk".to_string())
    );
    assert_eq!(unescape("/my\\040disk\\134x"), "/my disk\\x");
    assert!(!encrypted_direct_io("ext4", "rw,seclabel"));
    assert!(encrypted_direct_io("ext4", "rw,inlinecrypt"));
    assert!(!encrypted_direct_io("f2fs", "rw"));
    assert!(encrypted_direct_io("erofs", "ro"));
}
