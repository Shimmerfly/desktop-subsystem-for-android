//! Whether Android left `/data` clean when it stopped, for the log.
//!
//! The VM's end alone does not say: it ends as well when the guest's kernel dies while it shuts
//! down, when init cannot unmount `/data`, or when the host's own process for it is gone. What
//! says it is the file system on the disk, read after the VM has let go of it. Nothing depends
//! on what is found, and no stop waits for it; only a program that ends looks whether it is
//! being read ([`wait_until_logged`]), as it would end with the reading half done.

use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use super::free_space::{data_partition, DiskFile, FileBytes, Stream};
use super::{gpt, DATA_PARTITION};
use crate::vhdx::{RawDisk, ReadAt};

/// How Android left `/data`.
#[derive(Debug, PartialEq, Eq)]
pub enum Left {
    Clean,
    /// Why not.
    Unclean(&'static str),
}

/// How `/data` was left in a VHDX that the host holds open. A VHDX that was not closed is an
/// error: what it holds is not known until it is attached again.
pub fn in_file(file: &mut dyn DiskFile) -> Result<Left, String> {
    let mut bytes = FileBytes(file);
    let (mut disk, _, data) = data_partition(&mut bytes)?;
    on_disk(&mut disk, &data)
}

/// How `/data` was left in the raw disk image at `path`.
pub fn in_raw_image(path: &Path) -> Result<Left, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    in_image(file)
}

fn in_image(image: impl Read + Seek) -> Result<Left, String> {
    let mut disk = RawDisk::new(image).map_err(|e| e.to_string())?;
    let table = &mut Stream {
        source: &mut disk,
        at: 0,
    };
    let data = gpt::partitions(table)
        .map_err(|e| format!("the partition table could not be read: {e}"))?
        .into_iter()
        .find(|p| p.name == DATA_PARTITION)
        .ok_or("there is no userdata partition")?;
    on_disk(&mut disk, &data)
}

fn on_disk(disk: &mut dyn ReadAt, data: &gpt::Partition) -> Result<Left, String> {
    let mut read = |at: u64, buf: &mut [u8]| disk.read_exact_at(data.start + at, buf);
    Ok(match dsa_ext4::left_unclean(&mut read)? {
        None => Left::Clean,
        Some(why) => Left::Unclean(why),
    })
}

/// How long a program about to end waits for the disks to be read: no more than a disk that
/// does not answer is worth.
pub const END_WAIT: Duration = Duration::from_secs(5);

/// The log's line for how `/data` was left in the disk file `disk`.
pub fn line(disk: &Path, left: &Result<Left, String>) -> String {
    let disk = disk.display();
    match left {
        Ok(Left::Clean) => format!("disk: Android left /data clean in {disk}"),
        Ok(Left::Unclean(why)) => {
            format!("disk: Android did not leave /data clean in {disk}: {why}")
        }
        Err(why) => format!("disk: whether Android left /data clean in {disk} is not known: {why}"),
    }
}

/// How many disks are being read, and what is told when one is done.
static UNDER_WAY: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// A disk that is about to be read, until this is dropped.
pub struct Reading(());

impl Reading {
    pub fn begin() -> Reading {
        *UNDER_WAY.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Reading(())
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        *UNDER_WAY.0.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        UNDER_WAY.1.notify_all();
    }
}

/// Waits until every disk that is being read was, for at most `most`: for a program about to
/// end, after it has stopped every Android.
pub fn wait_until_logged(most: Duration) {
    let reading = UNDER_WAY.0.lock().unwrap_or_else(|e| e.into_inner());
    drop(
        UNDER_WAY
            .1
            .wait_timeout_while(reading, most, |reading| *reading > 0),
    );
}

/// Logs how `/data` was left in the raw disk image `disk`, which its VM has let go of.
pub fn log_raw_image(disk: PathBuf) {
    log(move || line(&disk, &in_raw_image(&disk)));
}

/// Logs the line that `read` gives, on a thread that ends with that.
pub fn log(read: impl FnOnce() -> String + Send + 'static) {
    let reading = Reading::begin();
    let spawned = std::thread::Builder::new()
        .name("dsa-data-left".into())
        .spawn(move || {
            let _reading = reading;
            eprintln!("{}", read());
        });
    if let Err(why) = spawned {
        eprintln!("disk: whether Android left /data clean is not known: {why}");
    }
}

#[cfg(test)]
mod tests {
    use super::super::free_space::test_image::{self, put16, put32, SB};
    use super::*;

    const ERRORS: &str = "the guest's kernel found errors in it";
    const JOURNAL: &str = "it was not unmounted, so its journal has to be replayed";

    fn raw(disk: &[u8]) -> Result<Left, String> {
        in_image(std::io::Cursor::new(disk))
    }

    #[test]
    fn fr2_the_log_says_whether_data_was_left_clean() {
        let clean = test_image::disk();
        assert_eq!(raw(&clean), Ok(Left::Clean));

        let mut mounted = clean.clone();
        let incompat = u32::from_le_bytes(clean[SB + 0x60..SB + 0x64].try_into().unwrap());
        put32(&mut mounted, SB + 0x60, incompat | 4);
        assert_eq!(raw(&mounted), Ok(Left::Unclean(JOURNAL)));

        let mut broken = clean.clone();
        put16(&mut broken, SB + 0x3A, 3);
        assert_eq!(raw(&broken), Ok(Left::Unclean(ERRORS)));

        let mut none = clean;
        put16(&mut none, SB + 0x38, 0);
        assert!(raw(&none).is_err());
    }

    #[test]
    fn fr2_a_vhdx_is_read_as_the_image_in_it() {
        struct Bytes(Vec<u8>);
        impl DiskFile for Bytes {
            fn len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_at(&mut self, at: u64, buf: &mut [u8]) -> std::io::Result<()> {
                let at = at as usize;
                let bytes = self.0.get(at..at + buf.len());
                buf.copy_from_slice(bytes.ok_or(std::io::ErrorKind::UnexpectedEof)?);
                Ok(())
            }
            fn allocated(&mut self, at: u64, len: u64) -> std::io::Result<Vec<(u64, u64)>> {
                Ok(vec![(at, len)])
            }
            fn pieces(&mut self) -> std::io::Result<u64> {
                Ok(1)
            }
            fn release(&mut self, _: &super::super::free_space::FreeRange) -> std::io::Result<()> {
                unreachable!("nothing is changed")
            }
        }
        let mut disk = test_image::disk();
        let left = in_file(&mut Bytes(test_image::vhdx(&disk)));
        assert_eq!(left, Ok(Left::Clean));
        put16(&mut disk, SB + 0x3A, 0);
        let left = in_file(&mut Bytes(test_image::vhdx(&disk)));
        assert_eq!(left, Ok(Left::Unclean("it was not unmounted")));
    }

    #[test]
    fn fr2_a_program_that_ends_waits_for_the_disks_being_read() {
        let (read, reading) = std::sync::mpsc::channel::<()>();
        log(move || {
            let _ = reading.recv();
            String::from("read")
        });
        let ending = std::thread::spawn(|| wait_until_logged(Duration::from_secs(60)));
        assert!(!ending.is_finished());
        drop(read);
        ending.join().unwrap();
        assert_eq!(*UNDER_WAY.0.lock().unwrap(), 0);
    }

    #[test]
    fn fr2_the_line_names_the_disk_and_the_reason() {
        let disk = Path::new("android.img");
        assert_eq!(
            line(disk, &Ok(Left::Clean)),
            "disk: Android left /data clean in android.img"
        );
        assert_eq!(
            line(disk, &Ok(Left::Unclean(JOURNAL))),
            format!("disk: Android did not leave /data clean in android.img: {JOURNAL}")
        );
        assert!(line(disk, &Err("no file".into())).ends_with("is not known: no file"));
    }
}
