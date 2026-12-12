//! The user's disk file opened so that nobody else can change it: the file calls behind
//! `dsa_host_core::disk::free_space`.
//!
//! Opening it fails while anything else has the file open, such as a VM or an attached disk,
//! and nothing else can open it until this is dropped. So what was read is what is there.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use dsa_host_core::disk::free_space::{DiskFile, FreeRange};

use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SHARING_VIOLATION, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_SPARSE_FILE, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

/// `FSCTL_QUERY_ALLOCATED_RANGES`: which parts of a range of a file take space.
const FSCTL_QUERY_ALLOCATED_RANGES: u32 = 0x0009_40CF;
/// `FSCTL_GET_RETRIEVAL_POINTER_COUNT`: how many pieces a file is in, its holes among them.
const FSCTL_GET_RETRIEVAL_POINTER_COUNT: u32 = 0x0009_042B;
/// `FSCTL_SET_ZERO_DATA`: a range of a file reads as zeros, and of a sparse file is a hole.
const FSCTL_SET_ZERO_DATA: u32 = 0x0009_80C8;

/// What an unbuffered read's offset, length and memory are multiples of: at least the sector
/// of every disk Windows uses.
const ALIGN: usize = 4096;
const BUFFER: usize = 1 << 20;

/// `FILE_ALLOCATED_RANGE_BUFFER`, and `FILE_ZERO_DATA_INFORMATION`, whose second number is the
/// end rather than the length.
type Range = [i64; 2];

/// What tells the file at `path` from another that takes its name: one word.
pub fn identity(path: &Path) -> Result<String, String> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| format!("opening {}: {e}", path.display()))?;
    // SAFETY: plain data the call fills.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle and a structure the call fills.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) } == 0 {
        return Err(format!(
            "reading {}: {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }
    Ok(format!(
        "{:08x}-{:08x}{:08x}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}

/// The stream of the disk file that says its free space was given back. A stream goes with
/// its file: wherever Windows copies, moves or renames that on NTFS.
const RELEASED_STREAM: &str = ":dsa.released";

fn released_stream(path: &Path) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(RELEASED_STREAM);
    name.into()
}

/// Marks the disk file at `path`, in the file itself, as one whose free space was given back.
/// The mark is on the disk when this returns. The file may be held by a [`LockedDisk`], whose
/// hold is of its contents.
pub fn mark_released(path: &Path) -> Result<(), String> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(released_stream(path))
        .and_then(|mut mark| {
            mark.write_all(b"1")?;
            mark.sync_all()
        })
        .map_err(|e| format!("marking {}: {e}", path.display()))
}

/// Whether [`mark_released`] marked the disk file at `path`, or the one it is a copy of.
pub fn is_marked_released(path: &Path) -> Result<bool, String> {
    let mark = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(released_stream(path));
    match mark {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("reading the mark of {}: {e}", path.display())),
    }
}

/// The user's disk file, which nobody else can write until this is dropped, and with
/// [`LockedDisk::open_to_change`] cannot even open.
pub struct LockedDisk {
    file: File,
    len: u64,
    buffer: Vec<u8>,
    /// Where `buffer` is aligned.
    start: usize,
}

impl LockedDisk {
    /// Opens `path` to read it. Other programs may read it too.
    pub fn open_to_read(path: &Path) -> Result<LockedDisk, String> {
        LockedDisk::open(path, false)
    }

    /// Opens the sparse file `path` to make holes in it.
    pub fn open_to_change(path: &Path) -> Result<LockedDisk, String> {
        let disk = LockedDisk::open(path, true)?;
        let attributes = disk
            .file
            .metadata()
            .map_err(|e| format!("reading {}: {e}", path.display()))?
            .file_attributes();
        if attributes & FILE_ATTRIBUTE_SPARSE_FILE == 0 {
            // A range of zeros would be written with zeros, not given back.
            return Err(format!("{} is not a sparse file", path.display()));
        }
        Ok(disk)
    }

    fn open(path: &Path, write: bool) -> Result<LockedDisk, String> {
        // Unbuffered: what is read is read once, and would only push other programs' files out
        // of Windows' cache.
        let file = OpenOptions::new()
            .read(true)
            .write(write)
            .share_mode(if write { 0 } else { FILE_SHARE_READ })
            .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|e| match e.raw_os_error() {
                Some(code) if code == ERROR_SHARING_VIOLATION as i32 => format!(
                    "{} is in use: Android is running from it, or another program has it open",
                    path.display()
                ),
                _ => format!("{} could not be opened: {e}", path.display()),
            })?;
        let metadata = file
            .metadata()
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(format!("{} is not a plain file", path.display()));
        }
        let buffer = vec![0u8; BUFFER + ALIGN];
        let start = buffer.as_ptr().align_offset(ALIGN);
        Ok(LockedDisk {
            file,
            len: metadata.len(),
            buffer,
            start,
        })
    }

    /// Puts the holes made on the disk.
    pub fn flush(&self) -> io::Result<()> {
        self.file.sync_all()
    }

    /// `DeviceIoControl` with `code`: whether it filled all, and how many bytes it returned.
    fn control(&self, code: u32, input: &Range, output: &mut [Range]) -> io::Result<(bool, u32)> {
        let mut returned = 0u32;
        let out = if output.is_empty() {
            std::ptr::null_mut()
        } else {
            output.as_mut_ptr().cast()
        };
        // SAFETY: an open file handle, an input of 16 bytes, and an output buffer of the size
        // given or none; synchronous, so both outlive the call.
        let ok = unsafe {
            DeviceIoControl(
                self.file.as_raw_handle() as HANDLE,
                code,
                input.as_ptr().cast(),
                std::mem::size_of::<Range>() as u32,
                out,
                std::mem::size_of_val(output) as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            return Ok((true, returned));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_MORE_DATA as i32) {
            return Ok((false, returned));
        }
        Err(error)
    }
}

impl DiskFile for LockedDisk {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        if at
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        let mut done = 0;
        while done < buf.len() {
            let from = at + done as u64;
            let skip = (from % ALIGN as u64) as usize;
            let wanted = (skip + buf.len() - done)
                .next_multiple_of(ALIGN)
                .min(BUFFER);
            let aligned = &mut self.buffer[self.start..self.start + wanted];
            // Only the read that reaches the file's end is short.
            let read = self.file.seek_read(aligned, from - skip as u64)?;
            let got = read.saturating_sub(skip).min(buf.len() - done);
            if got == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            buf[done..done + got].copy_from_slice(&aligned[skip..skip + got]);
            done += got;
        }
        Ok(())
    }

    fn allocated(&mut self, at: u64, len: u64) -> io::Result<Vec<(u64, u64)>> {
        let mut found = Vec::new();
        let end = at + len;
        let mut from = at;
        while from < end {
            let mut ranges = [[0i64; 2]; 64];
            let asked = [from as i64, (end - from) as i64];
            let (all, returned) =
                self.control(FSCTL_QUERY_ALLOCATED_RANGES, &asked, &mut ranges)?;
            let ranges = &ranges[..returned as usize / std::mem::size_of::<Range>()];
            found.extend(ranges.iter().map(|r| (r[0] as u64, r[1] as u64)));
            match ranges.last() {
                // There is more: it goes on after the last one, always further.
                Some(last) if !all && (last[0] + last[1]) as u64 > from => {
                    from = (last[0] + last[1]) as u64;
                }
                _ => break,
            }
        }
        Ok(found)
    }

    fn pieces(&mut self) -> io::Result<u64> {
        // From the file's start on. The answer is 4 bytes, the number.
        let mut count = [[0i64; 2]];
        let (all, returned) =
            self.control(FSCTL_GET_RETRIEVAL_POINTER_COUNT, &[0, 0], &mut count)?;
        if !all || returned != 4 {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        Ok((count[0][0] & 0xFFFF_FFFF) as u64)
    }

    fn release(&mut self, range: &FreeRange) -> io::Result<()> {
        let zero = [range.at() as i64, range.end() as i64];
        self.control(FSCTL_SET_ZERO_DATA, &zero, &mut [])
            .map(|_| ())
    }
}
