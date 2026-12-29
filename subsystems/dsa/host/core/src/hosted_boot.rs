//! What Android boots with when its kernel is a program of the host: the disks it is given and
//! the kernel command line that names them.
//!
//! The kernel reads its disks as files of the host, through the host's file cache, and maps
//! the files of a read-only disk from there (DAX): the host's cache is the only copy of
//! Android's system files, and no memory is set aside for them. Every host boots the same way:
//! - the system disk is the host's uncompressed copy of the image's
//!   ([`crate::direct_mapped_disk`]), checked against the hash `image.json` gives. Its
//!   read-only partitions mount with `dax=always` from the image's mount table for that copy
//!   (`"direct_mapped"` in `image.json`);
//! - the user's add-on disk ([`crate::addon_disk`]), while it holds an add-on, is a read-only
//!   disk of its own ([`with_addon_disk`]). It is a file with a partition table, which the
//!   kernel reads, and each image is mounted from its partition with `dax=always`, as the
//!   system's are;
//! - the user's disk ([`DATA_FILE`]) holds `misc`, `metadata` and `userdata` one after the
//!   other ([`data_partitions`]). The kernel encrypts it with the data disk's key
//!   ([`crate::data_disk`]). It is a sparse file: only what Android writes takes room on the
//!   host's disk, and what it deletes is given back (`discard`);
//! - `/data` is the kernel's `hosted_data` over the ext4 in `userdata`: the ext4 keeps the names,
//!   owners, labels and lengths of the files, and what each regular file holds is a file of its
//!   own in [`CONTENTS_FOLDER`], beside the disk, encrypted as Android encrypts it. The image's
//!   mount table for this boot names that folder (`contents=user/contents`), so a file's bytes
//!   are on the host once, and the disk holds none of them;
//! - the kernel names the partitions from the command line (`blkdevparts=`), by the names its
//!   disks have, and Android's first stage finds them below the platform device
//!   [`PLATFORM_DEVICE`].
//!
//! The kernel reaches the files through the folders the host lets it into: [`IMAGE_FOLDER`]
//! (read only) holds the system disk, [`USER_FOLDER`] (the user's, writable) the user's disk,
//! and [`ADDONS_FOLDER`] (read only) the add-on disk, for a start that has one.
//! What a host supplies is where those folders are and how it makes a sparse file.

use crate::direct_mapped::{
    with_super_size, ImageSupport, BOOT_DEVICES_KEY, FSTAB_SUFFIX_KEY, PARTITIONS_KEY,
};

/// The platform device the kernel puts its disks below, which Android's first stage makes
/// `/dev/block/by-name` links for.
pub const PLATFORM_DEVICE: &str = "hosted";
/// The kernel's name of the read-only system disk.
pub const SYSTEM_DISK: &str = "system";
/// The folder name the kernel reads the system disk from.
pub const IMAGE_FOLDER: &str = "image";
/// The folder name the kernel reads and writes the user's disk in.
pub const USER_FOLDER: &str = "user";
/// The kernel's name of the read-only disk of the add-ons the user installed.
pub const ADDONS_DISK: &str = "addons";
/// The folder name the kernel reads the add-on disk from.
pub const ADDONS_FOLDER: &str = "addons";
/// The user's disk, in [`USER_FOLDER`].
pub const DATA_FILE: &str = "data.img";
/// The file beside [`DATA_FILE`] with the room the kernel sets aside there. While the volume is
/// full it holds parts of that disk, so the two always go together.
pub const DATA_SPARE_FILE: &str = "data.img.spare";
/// The name the kernel gives the user's host folder `folder` (one of
/// [`crate::file_share::FOLDERS`]), which the guest mounts as one of the host's folders.
pub fn shared_folder(folder: &str) -> String {
    format!("share-{folder}")
}

/// The folder beside [`DATA_FILE`] that holds what `/data`'s regular files hold. The image's
/// mount table for a boot on the kernel names it as `contents=<USER_FOLDER>/<CONTENTS_FOLDER>`.
pub const CONTENTS_FOLDER: &str = "contents";
/// The size of the `misc` partition, which the bootloader messages are kept in.
pub const MISC_BYTES: u64 = 1 << 20;
/// The size of the `metadata` partition: the encryption keys' metadata and the checkpoints.
pub const METADATA_BYTES: u64 = 64 << 20;
/// The smallest `userdata` partition a user's disk is made with.
pub const MIN_USERDATA_BYTES: u64 = 1 << 30;
/// The record of the image version beside a disk.
pub const VERSION_EXTENSION: &str = "image-version";

/// The record of the image version the Android data on `disk` is from.
pub fn version_file(disk: &std::path::Path) -> std::path::PathBuf {
    disk.with_extension(VERSION_EXTENSION)
}

/// Words of a serial console, which an image made while the VM still ran carries. The kernel's own
/// console is its process's output, which the host reads.
const SERIAL_CONSOLE_WORDS: [&str; 3] = ["console=", "8250.nr_uarts=", "earlycon"];

/// The kernel keeps no account of how long each cgroup waited for processors, memory and disks, as
/// Android's own kernels do not (the command line built into them says so). Android makes a cgroup
/// for each app and each process, and an account takes 1 KiB and 128 bytes more for each processor.
/// What Android reads is the whole system's (`/proc/pressure`), which stays.
const NO_CGROUP_PRESSURE: &str = "cgroup_disable=pressure";

/// What Android's kernel holds from its start for good, made as small as Android needs it rather
/// than as large as this computer's memory and processors would have it. A word of the image's
/// own comes after these and counts instead.
///
/// - `slab_min_objects=1`: each slab is the smallest that wastes at most a sixteenth of itself.
///   Left to itself the kernel wants room for 24 objects in each on 22 processors, so objects
///   of more than 170 bytes get slabs of two pages, and one object in use keeps both.
/// - `loop.hw_queue_depth=32`: a loop device takes the memory of all the requests it can have
///   under way when it is made, used or not, and Android makes one for each of its APEXes. 32
///   requests take 16 KiB of each, the kernel's own 128 take 64.
/// - `nf_conntrack.hashsize=16384`: the tables the kernel finds a connection in, one for its
///   netfilter and one for its NAT, 128 KiB each. For a computer of more than 4 GiB they are
///   2 MiB each. Each connection is in the first twice, so up to 8192 are found with one look or
///   two. How many may be there goes by the size that is given here, and is 131072, twice as many
///   as a computer of 2 GiB has room for.
/// - `cgroup.memory=nokmem`: the kernel does not count its own memory to the cgroup of the program
///   it is for. Android limits and reads the memory of programs, which is counted as before, and
///   phones are started with this word too. The count takes 8 bytes beside each object, a list of
///   names and one of inodes for each cgroup and file system, and time for each object that is made.
/// - `hosted_let_go=names`: each time the screen goes off with no window left, the kernel drops
///   the names and inodes of files that nobody holds and nothing used since the last time, and
///   the blocks of its disks that say where files are.
/// - `hosted_at_hand=`: the programs that carry the guest's sound, the audio service and its HAL. The host
///   puts away the memory of system programs at rest, and these would be late for an alarm or a call.
const MEMORY_WORDS: [&str; 6] = [
    "slab_min_objects=1",
    "loop.hw_queue_depth=32",
    "nf_conntrack.hashsize=16384",
    "cgroup.memory=nokmem",
    "hosted_let_go=names",
    "hosted_at_hand=audioserver,dsa-audio",
];

/// The partitions of the user's disk of `bytes` bytes, as the command line's partition list
/// gives them (`data:<size>@<offset>(<name>),...`).
pub fn data_partitions(bytes: u64) -> Result<String, String> {
    let first = MISC_BYTES + METADATA_BYTES;
    if bytes < first + MIN_USERDATA_BYTES {
        return Err(format!(
            "the disk Android's data is on has {bytes} bytes, fewer than the {} it needs",
            first + MIN_USERDATA_BYTES
        ));
    }
    let disk = crate::data_disk::DATA_DISK;
    Ok(format!(
        "{disk}:{MISC_BYTES}@0(misc),{METADATA_BYTES}@{MISC_BYTES}(metadata),{}@{first}(userdata)",
        bytes - first
    ))
}

/// The image's partition list for its system disk (`<disk>:<partitions>`), with the disk given
/// the kernel's name for it and each partition its name alone: the image's list names the disk by its
/// GUID and a partition by its name and GUID, which the kernel does not read.
fn system_partitions(list: &str, super_bytes: u64) -> Result<String, String> {
    let disk = list
        .split(';')
        .next()
        .filter(|disk| !disk.is_empty())
        .ok_or("the image's command line lists no partitions of its system disk")?;
    let (_, parts) = disk
        .split_once(':')
        .ok_or_else(|| format!("the image's partition list {disk} names no partitions"))?;
    let parts: Vec<String> = parts
        .split(',')
        .map(|part| match part.split_once('(') {
            Some((place, label)) => {
                let name = label.trim_end_matches(')').split(':').next().unwrap_or("");
                format!("{place}({name})")
            }
            None => part.to_string(),
        })
        .collect();
    Ok(with_super_size(
        &format!("{SYSTEM_DISK}:{}", parts.join(",")),
        super_bytes,
    ))
}

/// The kernel command line for a boot of the image whose own command line is `image_cmdline`
/// and which describes its copy as `support`: `system_file` is the copy's name in
/// [`IMAGE_FOLDER`], and the user's disk is `data_bytes` long.
///
/// The disks come first, then the image's words, with its serial console left out, its boot
/// devices made [`PLATFORM_DEVICE`], its mount table the copy's and its partition list the
/// kernel's. Android keeps the first value the command line gives for each of those, so each
/// is replaced where it is rather than given again.
pub fn kernel_cmdline(
    image_cmdline: &str,
    support: &ImageSupport,
    system_file: &str,
    data_bytes: u64,
) -> Result<String, String> {
    let data = crate::data_disk::DATA_DISK;
    let mut words = vec![
        format!("hosted_disk={SYSTEM_DISK}={IMAGE_FOLDER}/{system_file}"),
        format!("hosted_disk_writable={data}={USER_FOLDER}/{DATA_FILE}"),
        // Its size below is the volume's at this start; the kernel follows the volume from there.
        format!("hosted_disk_grows={data}"),
    ];
    words.push(NO_CGROUP_PRESSURE.to_string());
    words.extend(MEMORY_WORDS.map(String::from));
    let devices = format!("{BOOT_DEVICES_KEY}=");
    let suffix = format!("{FSTAB_SUFFIX_KEY}=");
    let partitions = format!("{PARTITIONS_KEY}=");
    let (mut has_devices, mut has_suffix, mut has_partitions) = (false, false, false);
    for word in image_cmdline.split_whitespace() {
        if SERIAL_CONSOLE_WORDS
            .iter()
            .any(|serial| word.starts_with(serial))
        {
            continue;
        }
        if word.starts_with(&devices) {
            has_devices = true;
            words.push(format!("{devices}{PLATFORM_DEVICE}"));
        } else if word.starts_with(&suffix) {
            has_suffix = true;
            words.push(format!("{suffix}{}", support.hosted_fstab_suffix));
        } else if let Some(list) = word.strip_prefix(&partitions) {
            if has_partitions {
                continue;
            }
            has_partitions = true;
            words.push(format!(
                "{partitions}{};{}",
                system_partitions(list, support.system_disk.super_bytes)?,
                data_partitions(data_bytes)?
            ));
        } else {
            words.push(word.to_string());
        }
    }
    if !has_partitions {
        return Err("the image's command line lists no partitions of its system disk".into());
    }
    if !has_devices {
        words.push(format!("{devices}{PLATFORM_DEVICE}"));
    }
    if !has_suffix {
        words.push(format!("{suffix}{}", support.hosted_fstab_suffix));
    }
    Ok(words.join(" "))
}

/// `cmdline` ([`kernel_cmdline`]) for a boot that also has the user's add-on disk, the file
/// `addons_file` in [`ADDONS_FOLDER`]. The disk names its own partitions, so the partition list
/// does not.
pub fn with_addon_disk(cmdline: &str, addons_file: &str) -> String {
    format!("hosted_disk={ADDONS_DISK}={ADDONS_FOLDER}/{addons_file} {cmdline}")
}

/// Makes the folder of `/data`'s file contents in the user's disk folder `folder`, which the
/// kernel's `/data` needs before it mounts. `fresh` is a disk made just now: a folder left from
/// an earlier disk holds nothing of it, so it starts empty.
pub fn prepare_contents(folder: &std::path::Path, fresh: bool) -> Result<(), String> {
    let contents = folder.join(CONTENTS_FOLDER);
    if fresh {
        match std::fs::remove_dir_all(&contents) {
            Err(why) if why.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("emptying {}: {why}", contents.display()))
            }
            _ => {}
        }
    }
    std::fs::create_dir_all(&contents)
        .map_err(|why| format!("creating {}: {why}", contents.display()))
}

/// The names in the user's disk folder of what holds their Android data: the disk, the files
/// beside it that describe it, and the folder of what `/data`'s files hold, with whatever a start
/// or a reset that ended midway left of them.
pub fn names_of_user_data() -> Vec<std::ffi::OsString> {
    let disk = std::path::Path::new(DATA_FILE);
    let of_the_disk = [
        version_file(disk),
        crate::unverified_boot::unverified_boot_record(disk),
    ];
    let before_reset = [disk.to_path_buf(), version_file(disk)].map(|file| {
        let mut name = file.into_os_string();
        name.push(".before-reset");
        name
    });
    [
        DATA_FILE.to_string(),
        DATA_SPARE_FILE.to_string(),
        format!("{DATA_FILE}.new"),
        CONTENTS_FOLDER.to_string(),
        format!("{CONTENTS_FOLDER}.new"),
    ]
    .into_iter()
    .map(std::ffi::OsString::from)
    .chain(of_the_disk.map(std::path::PathBuf::into_os_string))
    .chain(before_reset)
    .collect()
}

/// Erases the user's Android data in the user's disk folder `folder`: the disk, the files beside
/// it that describe it, and the contents of `/data`'s files, with whatever a start that ended
/// midway left of them. The next start makes a new disk, as for a new user.
pub fn erase_user_disk(folder: &std::path::Path) -> Result<(), String> {
    let disk = folder.join(DATA_FILE);
    let files = [
        disk.clone(),
        folder.join(DATA_SPARE_FILE),
        folder.join(format!("{DATA_FILE}.new")),
        version_file(&disk),
        crate::unverified_boot::unverified_boot_record(&disk),
    ];
    for file in &files {
        match std::fs::remove_file(file) {
            Err(why) if why.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("removing {}: {why}", file.display()))
            }
            _ => {}
        }
    }
    for name in [
        CONTENTS_FOLDER.to_string(),
        format!("{CONTENTS_FOLDER}.new"),
    ] {
        let contents = folder.join(name);
        match std::fs::remove_dir_all(&contents) {
            Err(why) if why.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("removing {}: {why}", contents.display()))
            }
            _ => {}
        }
    }
    Ok(())
}

/// The size a new user's disk is made with: `size_gb` GiB, or the least it can be.
pub fn new_data_bytes(size_gb: u32) -> u64 {
    (u64::from(size_gb) << 30).max(MISC_BYTES + METADATA_BYTES + MIN_USERDATA_BYTES)
}

/// The size the user's disk is given, for a volume of `volume_bytes` that holds it: as large as
/// the volume (in whole MiB), or [`new_data_bytes`] when that is larger.
///
/// `/data` says the volume's size and free space are its own (`hosted_data` reports the host's
/// folder), while ext4 keeps the room of every file on this disk. A disk smaller than the
/// volume would refuse writes that the free space says fit; one as large as the volume never
/// does, and costs nothing for its size, since the disk is a sparse file that holds only the
/// ext4's metadata. A volume that grew while Android did not run is seen at the next start
/// ([`grown_data_bytes`]); one that grows while it runs, by the kernel (`hosted_disk_grows=`).
pub fn data_disk_bytes(size_gb: u32, volume_bytes: u64) -> u64 {
    new_data_bytes(size_gb).max(volume_bytes & !((1 << 20) - 1))
}

/// The size a disk of `now` bytes is grown to at a start, for a volume of `volume_bytes`:
/// `None` when it is as large as the volume already. Only the volume grows a disk: the size
/// setting is a new disk's least size, and a disk that is there keeps the size it was made
/// with whatever the setting says now. A disk never shrinks: its ext4 may use every block of it.
pub fn grown_data_bytes(now: u64, volume_bytes: u64) -> Option<u64> {
    let wanted = volume_bytes & !((1 << 20) - 1);
    (wanted > now).then_some(wanted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direct_mapped_disk::SystemDisk;

    fn support() -> ImageSupport {
        ImageSupport {
            system_disk: SystemDisk {
                format: 1,
                bytes: 2304 << 20,
                sha256: "ab".repeat(32),
                super_bytes: 2048 << 20,
                pieces_sha256: None,
            },
            verified_partitions: vec!["odm".into()],
            hosted_fstab_suffix: "dsa_hosted".into(),
        }
    }

    const IMAGE: &str = "console=ttyS0 printk.devkmsg=on panic=-1 8250.nr_uarts=1 init=/init \
        blkdevparts=d5a0d15c-5157-4e6d-8d5a-0000000005d5:1048576@1048576(vbmeta_a:1b2c),\
        8589934592@205520896(super:6b1ad5ad-0d5a-4dd3-9a6b-5a0a1d5a5a17) \
        androidboot.boot_devices=vmbus androidboot.fstab_suffix=dsa androidboot.slot_suffix=_a";

    #[test]
    fn fr51_a_hosted_boot_reads_the_hosts_copy_of_the_system_disk_and_the_users_disk() {
        let line = kernel_cmdline(IMAGE, &support(), "17.0.1.img", 64 << 30).unwrap();
        let words: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(words[0], "hosted_disk=system=image/17.0.1.img");
        assert_eq!(words[1], "hosted_disk_writable=data=user/data.img");
        assert_eq!(words[2], "hosted_disk_grows=data");
        assert!(crate::data_disk::names_data_disk(&line));
        assert!(words.contains(&"androidboot.boot_devices=hosted"), "{line}");
        assert!(
            words.contains(&"androidboot.fstab_suffix=dsa_hosted"),
            "{line}"
        );
        assert!(words.contains(&"androidboot.slot_suffix=_a"), "{line}");
        assert!(words.contains(&"init=/init"), "{line}");
        let first = MISC_BYTES + METADATA_BYTES;
        let partitions = format!(
            "blkdevparts=system:1048576@1048576(vbmeta_a),{}@205520896(super);\
             data:1048576@0(misc),67108864@1048576(metadata),{}@{first}(userdata)",
            2048u64 << 20,
            (64u64 << 30) - first
        );
        assert!(words.contains(&partitions.as_str()), "{line}");
    }

    #[test]
    fn nfr1_a_hosted_boot_mounts_with_the_table_that_has_no_swap() {
        // The guest's memory is the host's: the image's table for this boot has no zram.
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert_eq!(line.matches("androidboot.fstab_suffix=").count(), 1);
        assert!(
            line.contains(" androidboot.fstab_suffix=dsa_hosted "),
            "{line}"
        );
    }

    /// The value the kernel ends up with for `name`, which is the last one of the line.
    fn value_of(line: &str, name: &str) -> Option<String> {
        line.split_whitespace()
            .filter_map(|word| word.strip_prefix(name)?.strip_prefix('='))
            .next_back()
            .map(String::from)
    }

    #[test]
    fn nfr1_a_hosted_boot_takes_the_smallest_slabs() {
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert_eq!(value_of(&line, "slab_min_objects").as_deref(), Some("1"));
        // What the image says itself counts.
        let own = format!("{IMAGE} slab_min_objects=4");
        let line = kernel_cmdline(&own, &support(), "s.img", 8 << 30).unwrap();
        assert_eq!(value_of(&line, "slab_min_objects").as_deref(), Some("4"));
    }

    #[test]
    fn nfr1_a_hosted_boots_loop_devices_keep_few_requests() {
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert_eq!(
            value_of(&line, "loop.hw_queue_depth").as_deref(),
            Some("32")
        );
    }

    #[test]
    fn nfr1_a_hosted_boots_connection_tables_are_not_as_long_as_the_hosts_memory() {
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert_eq!(
            value_of(&line, "nf_conntrack.hashsize").as_deref(),
            Some("16384")
        );
    }

    #[test]
    fn nfr1_a_hosted_boot_keeps_no_account_of_the_kernels_memory_by_cgroup() {
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert_eq!(value_of(&line, "cgroup.memory").as_deref(), Some("nokmem"));
        // The memory of programs is still counted and limited.
        assert!(!line
            .split_whitespace()
            .any(|word| word == "cgroup_disable=memory"));
    }

    #[test]
    fn nfr1_a_hosted_boot_keeps_no_names_of_files_nobody_looks_at() {
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert_eq!(value_of(&line, "hosted_let_go").as_deref(), Some("names"));
    }

    #[test]
    fn nfr1_a_hosted_boot_has_the_programs_of_the_sound_stay_at_hand() {
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert_eq!(
            value_of(&line, "hosted_at_hand").as_deref(),
            Some("audioserver,dsa-audio")
        );
    }

    #[test]
    fn nfr1_a_hosted_boot_keeps_no_account_of_each_cgroups_waiting() {
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert!(
            line.split_whitespace()
                .any(|word| word == "cgroup_disable=pressure"),
            "{line}"
        );
        // Android's low memory killer reads the whole system's, which another word turns off.
        assert!(!line.contains("psi=0"), "{line}");
    }

    #[test]
    fn fr51_a_hosted_boot_leaves_out_a_serial_console() {
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert!(!line.contains("console="), "{line}");
        assert!(!line.contains("8250."), "{line}");
        assert!(line.contains("printk.devkmsg=on panic=-1"), "{line}");
    }

    #[test]
    fn fr51_a_hosted_boot_names_its_boot_device_and_table_when_the_image_does_not() {
        let line =
            kernel_cmdline("blkdevparts=x:4096@0(misc)", &support(), "s.img", 8 << 30).unwrap();
        assert!(
            line.ends_with("androidboot.boot_devices=hosted androidboot.fstab_suffix=dsa_hosted")
        );
        assert!(
            line.contains("blkdevparts=system:4096@0(misc);data:"),
            "{line}"
        );
    }

    #[test]
    fn fr51_an_image_without_partitions_or_a_disk_too_small_is_refused() {
        assert!(kernel_cmdline("init=/init", &support(), "s.img", 8 << 30).is_err());
        assert!(kernel_cmdline(IMAGE, &support(), "s.img", 64 << 20).is_err());
        assert!(data_partitions(new_data_bytes(0)).is_ok());
        assert_eq!(new_data_bytes(64), 64 << 30);
    }

    /// A folder of its own for one test, empty.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dsa-hosted-boot-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fr51_the_contents_folder_is_there_and_empty_for_a_new_disk() {
        let dir = scratch("contents");
        let contents = dir.join(CONTENTS_FOLDER);
        prepare_contents(&dir, false).unwrap();
        assert!(contents.is_dir());
        std::fs::create_dir_all(contents.join("0")).unwrap();
        std::fs::write(contents.join("0").join("c"), b"a file's bytes").unwrap();
        // The disk is the same: what its files hold stays.
        prepare_contents(&dir, false).unwrap();
        assert!(contents.join("0").join("c").exists());
        // A new disk: nothing of an earlier one's files stays.
        prepare_contents(&dir, true).unwrap();
        assert!(contents.is_dir());
        assert_eq!(std::fs::read_dir(&contents).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fr31_erasing_the_users_disk_takes_what_its_files_hold_with_it() {
        let dir = scratch("erase");
        let disk = dir.join(DATA_FILE);
        for file in [
            disk.clone(),
            dir.join(DATA_SPARE_FILE),
            dir.join(format!("{DATA_FILE}.new")),
            version_file(&disk),
            crate::unverified_boot::unverified_boot_record(&disk),
        ] {
            std::fs::write(file, b"x").unwrap();
        }
        for name in [
            CONTENTS_FOLDER.to_string(),
            format!("{CONTENTS_FOLDER}.new"),
        ] {
            std::fs::create_dir_all(dir.join(&name).join("0")).unwrap();
            std::fs::write(dir.join(&name).join("0").join("c"), b"x").unwrap();
        }
        std::fs::write(dir.join("kept"), b"not Android's data").unwrap();
        erase_user_disk(&dir).unwrap();
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["kept"]);
        // Again, with nothing there: nothing to do.
        erase_user_disk(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nfr9_the_users_disk_is_as_large_as_its_volume() {
        let volume = (931 << 30) + 12345;
        assert_eq!(data_disk_bytes(64, volume), 931 << 30);
        // A volume smaller than the least disk, or than the size set, leaves those.
        assert_eq!(data_disk_bytes(0, 1 << 20), new_data_bytes(0));
        assert_eq!(data_disk_bytes(2048, 931 << 30), 2048 << 30);
        // A disk grows with its volume and never shrinks.
        assert_eq!(grown_data_bytes(64 << 30, 931 << 30), Some(931 << 30));
        assert_eq!(grown_data_bytes(931 << 30, 931 << 30), None);
        assert_eq!(grown_data_bytes(931 << 30, 500 << 30), None);
        // The size setting never grows a disk that is there.
        assert_eq!(grown_data_bytes(2 << 30, 0), None);
    }
}
