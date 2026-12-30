//! `/data`'s partition after an update that did not start: what works on it before its mount leaves it
//! alone, so that vold can put back what `/data` was. On a disk in memory, and on Linux on an ext4 with a
//! journal, changed as dm-bow lets it change, with the real e2fsck.

use std::cell::Cell;
use std::io;
use std::sync::Mutex;

use dsa_guest_channeld::data_checkpoint::is_held;
use dsa_guest_channeld::data_template::run;
use dsa_guest_channeld::ext4_groups::{release_zeroed_tables, BlockDevice};

const BLOCK: usize = 4096;

/// A partition that is read alone: whoever writes to it fails the test.
struct Untouched(Vec<u8>);

impl BlockDevice for Untouched {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let at = offset as usize;
        buf.copy_from_slice(&self.0[at..at + buf.len()]);
        Ok(())
    }
    fn write_at(&mut self, offset: u64, _: &[u8]) -> io::Result<()> {
        panic!("written at {offset}")
    }
    fn discard(&mut self, offset: u64, _: u64) -> io::Result<()> {
        panic!("discarded at {offset}")
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What the boot's first step says of a partition: whether its journal may be replayed, and its lines.
fn looked_at(device: &mut Untouched) -> (bool, Vec<String>) {
    let replayed = Cell::new(false);
    let lines = Mutex::new(Vec::new());
    let ended = run(
        || -> io::Result<io::Empty> { panic!("the template is not for this partition") },
        || Ok(device),
        || {
            replayed.set(true);
            Ok(())
        },
        &|line| lines.lock().unwrap().push(line.to_string()),
    );
    assert_eq!(ended, 0);
    (replayed.get(), lines.into_inner().unwrap())
}

#[test]
fn fr51_a_partition_that_holds_what_data_was_is_left_to_vold() {
    // dm-bow's notes, and those of a vold that was stopped while it put blocks back: 0x00574f42 and
    // 0x00424f57, as the processor writes them.
    for magic in [0x0057_4f42u32, 0x0042_4f57] {
        let mut disk = vec![0u8; 16 * BLOCK];
        disk[..4].copy_from_slice(&magic.to_le_bytes());
        assert!(is_held(&disk));
        // A log's entries may be anything, a superblock's magic included.
        disk[1024 + 0x38..1024 + 0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
        let mut disk = Untouched(disk);
        let (replayed, lines) = looked_at(&mut disk);
        assert!(!replayed, "{magic:#x}");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("before an update"), "{}", lines[0]);
        let why = release_zeroed_tables(&mut disk).unwrap_err();
        assert!(why.contains("before an update"), "{why}");
    }
}

#[test]
fn fr51_a_partition_without_those_notes_has_its_journal_replayed() {
    // An ext4 that was not unmounted. It begins with a kibibyte that is not its own.
    let mut disk = vec![0u8; 16 * BLOCK];
    disk[1024 + 0x38..1024 + 0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
    assert!(!is_held(&disk));
    let (replayed, lines) = looked_at(&mut Untouched(disk));
    assert!(replayed);
    assert!(lines.is_empty(), "every boot comes here quietly: {lines:?}");
}

/// An update changes /data on dm-bow and does not start. The steps before the mount leave the partition as it
/// is, and with every block put back /data is what it was. e2fsck run on it as it is replays the update's journal
/// over a block of which nothing was kept, which is why. Skipped where the tools are not installed, but
/// not on CI.
#[cfg(target_os = "linux")]
#[test]
fn fr51_what_data_was_before_an_update_that_did_not_start_comes_back_whole() {
    use std::process::Command;

    const IMAGE: usize = 256 << 20;
    /// Blocks the update changed in place, enough for the notes to reach past the superblock's place.
    const CHANGED: usize = 64;

    let found = |tool: &str| Command::new(tool).arg("-V").output().is_ok();
    if !["mke2fs", "e2fsck", "debugfs"].into_iter().all(found) {
        assert!(
            std::env::var_os("CI").is_none(),
            "mke2fs, e2fsck or debugfs is not installed, and on CI this is not skipped"
        );
        eprintln!(
            "mke2fs, e2fsck or debugfs is not installed; the real file system is not checked"
        );
        return;
    }
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let at = |name: &str| dir.join(format!("data-checkpoint-{}-{name}", std::process::id()));
    let (image, kept, after, script) = (at("image"), at("kept"), at("after"), at("script"));
    let block = |disk: &[u8], number: usize| disk[number * BLOCK..(number + 1) * BLOCK].to_vec();
    let debugfs = |commands: String| {
        std::fs::write(&script, commands).unwrap();
        let ran = Command::new("debugfs")
            .args(["-w", "-f"])
            .args([&script, &image])
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&ran.stdout).into_owned(),
            String::from_utf8_lossy(&ran.stderr).into_owned(),
        )
    };

    // /data before the update: a file of CHANGED blocks and one more.
    std::fs::File::create(&image)
        .unwrap()
        .set_len(IMAGE as u64)
        .unwrap();
    let made = Command::new("mke2fs")
        .args(["-q", "-F", "-t", "ext4", "-b", "4096", "-I", "512"])
        .args(["-O", "metadata_csum,64bit"])
        .arg(&image)
        .status()
        .unwrap();
    assert!(made.success());
    std::fs::write(&kept, vec![b'b'; (CHANGED + 1) * BLOCK]).unwrap();
    std::fs::write(&after, vec![b'a'; BLOCK]).unwrap();
    let said = debugfs(format!("write {} file\nblocks file\n", kept.display()));
    let blocks: Vec<usize> = said
        .0
        .lines()
        .filter_map(|line| {
            line.split_whitespace()
                .map(|word| word.parse().ok())
                .collect::<Option<Vec<usize>>>()
        })
        .find(|numbers| numbers.len() == CHANGED + 1)
        .unwrap_or_else(|| panic!("no list of the file's blocks: {said:?}"));
    let journaled = blocks[CHANGED];
    let before = std::fs::read(&image).unwrap();
    assert_eq!(block(&before, journaled), vec![b'b'; BLOCK]);

    // The update: it writes the last block to the journal alone, and the others in place.
    let said = debugfs(format!(
        "journal_open\njournal_write -b {journaled} {}\njournal_close\n",
        after.display()
    ));
    let mut disk = std::fs::read(&image).unwrap();
    assert_ne!(disk[1024 + 0x60] & 4, 0, "no journal to replay: {said:?}");
    assert_eq!(block(&disk, journaled), vec![b'b'; BLOCK]);
    for number in &blocks[..CHANGED] {
        disk[number * BLOCK..(number + 1) * BLOCK].fill(b'a');
    }

    // dm-bow's part: each changed block as it was in a free one at the disk's end, the notes in the
    // first block, whose own contents are the first of those kept.
    let mut changed: Vec<usize> = (1..IMAGE / BLOCK)
        .filter(|&n| before[n * BLOCK..(n + 1) * BLOCK] != disk[n * BLOCK..(n + 1) * BLOCK])
        .collect();
    changed.insert(0, 0);
    assert!(changed.len() > CHANGED);
    let mut notes = vec![0u8; BLOCK];
    notes[..4].copy_from_slice(b"BOW\0");
    notes[4..6].copy_from_slice(&1u16.to_le_bytes());
    notes[8..10].copy_from_slice(&32u16.to_le_bytes());
    let first_kept = IMAGE / BLOCK - changed.len();
    for (i, &number) in changed.iter().enumerate() {
        let to = first_kept + i;
        assert!(
            before[to * BLOCK..(to + 1) * BLOCK].iter().all(|&b| b == 0),
            "block {to} is in use"
        );
        disk[to * BLOCK..(to + 1) * BLOCK].copy_from_slice(&block(&before, number));
        let entry = &mut notes[32 + 24 * i..32 + 24 * (i + 1)];
        entry[..8].copy_from_slice(&(number as u64 * 8).to_le_bytes());
        entry[8..16].copy_from_slice(&(to as u64 * 8).to_le_bytes());
        entry[16..20].copy_from_slice(&(BLOCK as u32).to_le_bytes());
    }
    disk[..BLOCK].copy_from_slice(&notes);

    // What replaying the journal first did: the update's block is there, and none of those kept is it.
    std::fs::write(&image, &disk).unwrap();
    let ran = Command::new("e2fsck")
        .args(["-y", "-E", "journal_only"])
        .arg(&image)
        .output()
        .unwrap();
    let harmed = std::fs::read(&image).unwrap();
    assert!(!changed.contains(&journaled));
    assert_eq!(
        block(&harmed, journaled),
        vec![b'a'; BLOCK],
        "this e2fsck leaves such a disk alone: {}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    eprintln!(
        "bytes of the notes e2fsck changed: {}",
        (0..BLOCK).filter(|&i| harmed[i] != notes[i]).count()
    );

    // The steps before the mount: none writes, and none lets init replay the journal.
    let mut disk = Untouched(disk);
    assert!(!looked_at(&mut disk).0);
    assert!(release_zeroed_tables(&mut disk).is_err());

    // As vold does then: the notes from the last to the first.
    let mut disk = disk.0;
    for (i, &number) in changed.iter().enumerate().rev() {
        let was = block(&disk, first_kept + i);
        disk[number * BLOCK..(number + 1) * BLOCK].copy_from_slice(&was);
    }
    assert!(
        disk[..first_kept * BLOCK] == before[..first_kept * BLOCK],
        "/data is not what it was"
    );
    std::fs::write(&image, &disk).unwrap();
    let checked = Command::new("e2fsck")
        .args(["-f", "-n"])
        .arg(&image)
        .output()
        .unwrap();
    assert!(
        checked.status.success(),
        "e2fsck found problems:\n{}{}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
    for file in [image, kept, after, script] {
        let _ = std::fs::remove_file(file);
    }
}
