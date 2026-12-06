//! What the user's disk file takes on its volume, which the compaction after a stop is decided
//! by: a sparse file's allocated ranges, not its length. Checked on a real NTFS file.

use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;

use dsa_host_windows::disk_return::{file_bytes, held_bytes, make_sparse};

const MIB: u64 = 1 << 20;

#[test]
fn nfr9_the_compaction_is_decided_by_what_a_sparse_file_holds_not_its_length() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("disk-return-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("android.vhdx");
    std::fs::write(&file, []).unwrap();
    if make_sparse(&file).is_err() {
        // A volume without sparse files (FAT): the decision then goes by the length, which is
        // what such a file holds.
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    {
        let mut open = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
        // 1 MiB written at 256 MiB: the range before it is a hole that takes nothing.
        open.seek(SeekFrom::Start(256 * MIB)).unwrap();
        open.write_all(&vec![0x5a; MIB as usize]).unwrap();
    }
    assert_eq!(file_bytes(&file).unwrap(), 257 * MIB);
    let held = held_bytes(&file).unwrap();
    assert!(held >= MIB, "{held}");
    assert!(
        held < 16 * MIB,
        "a sparse file holds {held} bytes for 1 MiB written"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
