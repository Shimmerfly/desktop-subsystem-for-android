//! The user's Android disk on Windows, kept as large as its volume and as small as what Android
//! uses: the Windows calls behind the host core's rules (`dsa_host_core::disk::space`).
//!
//! What gives the host its disk back, and when:
//! - **While Android runs.** On Windows builds whose HCS knows `AlwaysAllowSparseFiles` (Windows
//!   11 and Server 2022 builds from 22000), the disk file is made an NTFS sparse file before each
//!   boot ([`make_sparse`]), as WSL does for its sparse disks. Every host-side open of the disk
//!   then passes `OPEN_VIRTUAL_DISK_FLAG_SUPPORT_SPARSE_FILES_ANY_FS` ([`user_disk_open_flags`]),
//!   without which virtdisk refuses a sparse file. The guest mounts `/data` with
//!   `discard`, so each block it frees is unmapped on the virtual disk. Hyper-V gives back only
//!   what covers a whole block of the VHDX, which is 16 MiB in the user's disk.
//! - **After Android stops.** On a thread of its own, once the VM has let go of the disk, and
//!   only what the host core says can give something back (`space::after_stop`):
//!   - the file is compacted ([`compact`], `CompactVirtualDisk`), which drops the blocks that
//!     are unmapped or zero throughout, moves the rest to the front and cuts the file's end
//!     off. The next start waits for it. Never again after the next was done once: it would
//!     write the holes full;
//!   - the parts of the disk Android does not use, less than a block at a time, are made holes
//!     of ([`release_free_space`]). The next start does not wait for it: it tells it to stop
//!     ([`Compactions::wait`]), and the next stop goes on.
//!
//! Before each boot the disk is grown to its volume's size ([`resize`], `ResizeVirtualDisk`),
//! which writes nothing, and its partition table is fitted to the new size by the host core.

use std::collections::HashMap;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};

use dsa_host_core::disk::left_clean;
use dsa_host_core::disk::space::{self, GuestSpace, HostVolume, Released, Returned};
use dsa_host_core::disk::{
    fit_data_disk, fitted_file, fitted_sizes, free_space, returned_file, version_file,
};

use windows_sys::Win32::Foundation::{CloseHandle, SetLastError, ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    GetCompressedFileSizeW, GetDiskFreeSpaceExW, INVALID_FILE_SIZE,
};
use windows_sys::Win32::Storage::Vhd::{
    CompactVirtualDisk, GetVirtualDiskInformation, OpenVirtualDisk, ResizeVirtualDisk,
    COMPACT_VIRTUAL_DISK_FLAG_NONE, COMPACT_VIRTUAL_DISK_PARAMETERS,
    COMPACT_VIRTUAL_DISK_VERSION_1, GET_VIRTUAL_DISK_INFO, GET_VIRTUAL_DISK_INFO_SIZE,
    OPEN_VIRTUAL_DISK_FLAG, OPEN_VIRTUAL_DISK_FLAG_SUPPORT_SPARSE_FILES_ANY_FS,
    OPEN_VIRTUAL_DISK_PARAMETERS, OPEN_VIRTUAL_DISK_VERSION_1, OPEN_VIRTUAL_DISK_VERSION_2,
    RESIZE_VIRTUAL_DISK_FLAG_NONE, RESIZE_VIRTUAL_DISK_PARAMETERS, RESIZE_VIRTUAL_DISK_VERSION_1,
    VIRTUAL_DISK_ACCESS_GET_INFO, VIRTUAL_DISK_ACCESS_MASK, VIRTUAL_DISK_ACCESS_METAOPS,
    VIRTUAL_DISK_ACCESS_NONE, VIRTUAL_STORAGE_TYPE,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::locked_disk::{self, LockedDisk};
use crate::user_disk::VhdxBackend;

/// `FSCTL_SET_SPARSE`: marks a file sparse (no input buffer means "sparse").
const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

fn win32(code: u32, what: &str) -> Result<(), String> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "{what}: {}",
            io::Error::from_raw_os_error(code as i32)
        ))
    }
}

/// A handle the watch thread owns and closes.
struct Owned(HANDLE);

// SAFETY: a kernel handle may be used and closed from any thread; only one thread holds it.
unsafe impl Send for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a handle this owns, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// Watches the volume that holds the user's disk while Android runs, and calls the session's
/// `changed` when the OS says a file on it was made, removed or changed size and the volume's
/// free space has moved by a step since the last call (`space::volume_moved`). Windows has no
/// notification of a volume's free space itself; a change to its files is what moves it, and
/// `ReadDirectoryChangesW` over the whole volume reports each one. The thread waits on that
/// notification and on its stop event, and wakes for nothing else: while nothing on the volume
/// changes, nothing runs, whatever Android does. Dropping the watch stops the thread.
///
/// What it costs: the thread wakes for file changes anywhere on the volume (a build on the same
/// drive wakes it often). Each wake takes a whole buffer of records, however many changes it
/// holds, and costs one `GetDiskFreeSpaceExW`; the records are not read. The session wakes only
/// when the free space moved by a step since it last did. Only the changes that move free
/// space are asked for: a file made or removed, and a size change; a folder made or removed
/// moves nothing by itself (removing a full one reports each file in it).
///
/// No narrower event gives the fact. Windows has no notification of a volume's free space.
/// Device and volume notifications (`RegisterDeviceNotification`, `GUID_IO_VOLUME_*`) report
/// mounts, locks and dismounts. The change journal (`FSCTL_READ_USN_JOURNAL` with
/// `BytesToWaitFor`) batches by bytes of records, not of data, so one large file can stay unseen,
/// and it is per volume and wakes for the same changes. WMI's `Win32_LogicalDisk` events are
/// polled by WMI (`WITHIN`), and the low disk space warnings fire only at fixed thresholds. A
/// host program that keeps a file open while it grows is reported only when NTFS updates its
/// entry (when it closes); the guest covers that by asking itself each time Android's own
/// writes take a step of the free space the host last gave it.
pub struct VolumeWatch {
    stop: Owned,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl VolumeWatch {
    /// Starts watching the volume that holds `file`. When it returns, the watch has read the
    /// volume's free space and the OS records every change to the volume's files for it, so a
    /// change made after it returns is measured against the free space at the start.
    pub fn start(file: &Path, changed: space::VolumeChanged) -> Result<VolumeWatch, String> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, GetVolumePathNameW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
            FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        };
        use windows_sys::Win32::System::Threading::CreateEventW;
        let path = wide(file);
        let mut root = vec![0u16; 1024];
        // SAFETY: a NUL-terminated path and a buffer of the length given.
        if unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
            return Err(format!(
                "finding the volume that holds {}: {}",
                file.display(),
                io::Error::last_os_error()
            ));
        }
        let end = root.iter().position(|&c| c == 0).unwrap_or(root.len());
        let root_name = String::from_utf16_lossy(&root[..end]);
        root.truncate(end);
        root.push(0);
        // SAFETY: a NUL-terminated path; the handle is checked below.
        let directory = unsafe {
            CreateFileW(
                root.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if directory == INVALID_HANDLE_VALUE {
            return Err(format!(
                "opening {root_name} to watch it: {}",
                io::Error::last_os_error()
            ));
        }
        let directory = Owned(directory);
        // Manual reset: the stop stays signalled once set.
        // SAFETY: no name and no security attributes.
        let stop = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if stop.is_null() {
            return Err(format!("a stop event: {}", io::Error::last_os_error()));
        }
        let stop = Owned(stop);
        // SAFETY: auto reset, unnamed.
        let done = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if done.is_null() {
            return Err(format!(
                "a notification event: {}",
                io::Error::last_os_error()
            ));
        }
        let done = Owned(done);
        let stop_raw = Owned(duplicate(stop.0)?);
        let file = file.to_path_buf();
        let (ready, started) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("dsa-volume-watch".into())
            .spawn(move || watch(directory, done, stop_raw, &file, &root_name, changed, ready))
            .map_err(|e| format!("starting the volume watch: {e}"))?;
        // The thread says when the OS records the volume's changes for it and it has read the
        // free space they are measured from, so a change made once this returns is never missed.
        match started.recv() {
            Ok(Ok(())) => Ok(VolumeWatch {
                stop,
                thread: Some(thread),
            }),
            Ok(Err(why)) => {
                let _ = thread.join();
                Err(why)
            }
            Err(_) => {
                let _ = thread.join();
                Err("the volume watch ended before it started".into())
            }
        }
    }
}

impl Drop for VolumeWatch {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Threading::SetEvent;
        // SAFETY: an event this owns.
        unsafe { SetEvent(self.stop.0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A second handle to `handle`, for the watch thread to own.
fn duplicate(handle: HANDLE) -> Result<HANDLE, String> {
    use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut copy: HANDLE = std::ptr::null_mut();
    // SAFETY: this process's own handle, duplicated within it.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle,
            GetCurrentProcess(),
            &mut copy,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(format!(
            "duplicating a handle: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(copy)
}

/// The watch thread: one `ReadDirectoryChangesW` at a time over the whole volume, waited for
/// together with the stop event. It answers `ready` once the first one is issued (from then on
/// the OS records every change for the directory handle, also between calls) and the free space
/// is read, or with why the volume cannot be watched.
fn watch(
    directory: Owned,
    done: Owned,
    stop: Owned,
    file: &Path,
    root: &str,
    changed: space::VolumeChanged,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) {
    use windows_sys::Win32::Foundation::{ERROR_NOTIFY_ENUM_DIR, WAIT_OBJECT_0};
    use windows_sys::Win32::Storage::FileSystem::{
        ReadDirectoryChangesW, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_SIZE,
    };
    use windows_sys::Win32::System::Threading::{WaitForMultipleObjects, INFINITE};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    // What the records say is not read, only that there were some: a small buffer, which
    // overflows into "something changed" (zero bytes) rather than growing.
    let mut buffer = vec![0u32; 1024];
    let mut ready = Some(ready);
    let mut last = 0;
    loop {
        // SAFETY: OVERLAPPED is plain data; zero is its initial state.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = done.0;
        // SAFETY: an open directory, a buffer and an OVERLAPPED that outlive the operation,
        // which is waited for, or cancelled and waited for, before either is touched again.
        let issued = unsafe {
            ReadDirectoryChangesW(
                directory.0,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 4) as u32,
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE,
                std::ptr::null_mut(),
                &mut overlapped,
                None,
            )
        };
        if issued == 0 {
            let error = io::Error::last_os_error();
            match ready.take() {
                Some(ready) => {
                    let _ = ready.send(Err(format!("watching the volume {root}: {error}")));
                }
                None => eprintln!(
                    "disk: the volume {root} cannot be watched, so Android's free space follows \
                     it only when Android starts or reports: {error}"
                ),
            }
            return;
        }
        // The first read is issued: a change from now on is recorded, so the free space it is
        // measured from is read now, after the issue, and the start is told.
        if let Some(ready) = ready.take() {
            last = volume(file).map(|v| v.free_bytes).unwrap_or(0);
            let _ = ready.send(Ok(()));
        }
        let events = [done.0, stop.0];
        // SAFETY: two valid events.
        let woke = unsafe { WaitForMultipleObjects(2, events.as_ptr(), 0, INFINITE) };
        let mut returned = 0u32;
        if woke != WAIT_OBJECT_0 {
            // Stopped (or the wait failed): the operation is cancelled and waited for, so the
            // buffer and the OVERLAPPED are free.
            // SAFETY: as above.
            unsafe {
                CancelIoEx(directory.0, &overlapped);
                GetOverlappedResult(directory.0, &overlapped, &mut returned, 1);
            }
            return;
        }
        // SAFETY: the operation has completed.
        if unsafe { GetOverlappedResult(directory.0, &overlapped, &mut returned, 0) } == 0 {
            let error = io::Error::last_os_error();
            // Too many changes for the buffer: still a change.
            if error.raw_os_error() != Some(ERROR_NOTIFY_ENUM_DIR as i32) {
                eprintln!("disk: the watch of the volume {root} ended: {error}");
                return;
            }
        }
        let Ok(now) = volume(file).map(|v| v.free_bytes) else {
            continue;
        };
        if space::volume_moved(last, now) {
            last = now;
            changed();
        }
    }
}

/// The size and free space of the volume that holds `file`.
pub fn volume(file: &Path) -> Result<HostVolume, String> {
    let folder = file.parent().unwrap_or(file);
    let path = wide(folder);
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: a NUL-terminated path and three out pointers to u64.
    let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, &mut total, &mut free) };
    if ok == 0 {
        return Err(format!(
            "reading the free space of the volume that holds {}: {}",
            file.display(),
            io::Error::last_os_error()
        ));
    }
    // What the service may still write there: below a quota, less than the volume's free space.
    Ok(HostVolume {
        total_bytes: total,
        free_bytes: available.min(free),
    })
}

/// Makes `file` an NTFS sparse file, so the ranges the VHDX driver unmaps for the guest's
/// discards leave the volume. Space the file already holds stays until the guest discards it or
/// the file is compacted. Only where [`sparse_disk_files_supported_here`]: an older build's HCS
/// and virtdisk refuse a sparse file, and clearing the flag again would allocate every hole.
pub fn make_sparse(file: &Path) -> Result<(), String> {
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(file)
        .map_err(|e| format!("opening {} to make it sparse: {e}", file.display()))?;
    let mut returned = 0u32;
    // SAFETY: an open file handle; no input buffer (which means sparse) and no output buffer.
    let ok = unsafe {
        DeviceIoControl(
            handle.as_raw_handle() as HANDLE,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(format!(
            "making {} a sparse file: {}",
            file.display(),
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

// The flag the build test hands out is the one virtdisk.h defines.
const _: () = assert!(
    crate::vm::OPEN_VIRTUAL_DISK_FLAG_SUPPORT_SPARSE_FILES_ANY_FS
        == OPEN_VIRTUAL_DISK_FLAG_SUPPORT_SPARSE_FILES_ANY_FS
);

/// This Windows build's number, read once: it does not change while the service runs.
fn this_build() -> Option<u32> {
    static BUILD: OnceLock<Option<u32>> = OnceLock::new();
    *BUILD.get_or_init(|| crate::android_vm::windows_build().map(|(build, _)| build))
}

/// Whether the user's disk file may be made sparse on this Windows build: only where both HCS
/// and the host's own virtual disk calls open a sparse file (see
/// [`crate::vm::sparse_disk_files_supported`]).
pub fn sparse_disk_files_supported_here() -> bool {
    crate::vm::sparse_disk_files_supported(this_build())
}

/// The flags every host-side `OpenVirtualDisk` of a user's disk passes on this Windows build,
/// so a disk made sparse is still opened: to read its size, grow it, compact it, and attach it
/// to update its Android, fit its partitions or reset its data.
pub fn user_disk_open_flags() -> OPEN_VIRTUAL_DISK_FLAG {
    crate::vm::user_disk_open_flags(this_build())
}

/// A virtual disk opened through `virtdisk.dll`, closed on drop.
struct OpenDisk(HANDLE);

impl Drop for OpenDisk {
    fn drop(&mut self) {
        // SAFETY: a handle OpenVirtualDisk returned, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// Opens the virtual disk `path` (VHD or VHDX, by its extension) with `access`, with the
/// version 1 parameters, or with version 2 ones (which take no access mask) when `version_2`.
fn open_disk(
    path: &Path,
    access: VIRTUAL_DISK_ACCESS_MASK,
    version_2: bool,
) -> Result<OpenDisk, String> {
    // Zeroed: the device and vendor are found from the file.
    let storage = VIRTUAL_STORAGE_TYPE::default();
    let mut parameters = OPEN_VIRTUAL_DISK_PARAMETERS::default();
    if version_2 {
        parameters.Version = OPEN_VIRTUAL_DISK_VERSION_2;
    } else {
        parameters.Version = OPEN_VIRTUAL_DISK_VERSION_1;
        parameters.Anonymous.Version1.RWDepth = 1;
    }
    let path_wide = wide(path);
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: valid parameters and out pointer; the handle is closed on drop.
    let code = unsafe {
        OpenVirtualDisk(
            &storage,
            path_wide.as_ptr(),
            access,
            user_disk_open_flags(),
            &parameters,
            &mut handle,
        )
    };
    win32(
        code,
        &format!("opening the virtual disk {}", path.display()),
    )?;
    Ok(OpenDisk(handle))
}

/// The virtual disk's size: what the guest sees, not what the file takes.
pub fn virtual_size(path: &Path) -> Result<u64, String> {
    let disk = open_disk(path, VIRTUAL_DISK_ACCESS_GET_INFO, false)?;
    let mut info = GET_VIRTUAL_DISK_INFO {
        Version: GET_VIRTUAL_DISK_INFO_SIZE,
        ..Default::default()
    };
    let mut size = std::mem::size_of::<GET_VIRTUAL_DISK_INFO>() as u32;
    // SAFETY: an open disk and a buffer of `size` bytes.
    let code =
        unsafe { GetVirtualDiskInformation(disk.0, &mut size, &mut info, std::ptr::null_mut()) };
    win32(code, &format!("reading the size of {}", path.display()))?;
    // SAFETY: the version asked for is the size, so the union holds it.
    Ok(unsafe { info.Anonymous.Size.VirtualSize })
}

/// Grows the virtual disk `path`, which no VM may have attached, to `bytes`. A dynamic disk
/// writes nothing for it: the new space is unallocated until the guest writes there.
pub fn resize(path: &Path, bytes: u64) -> Result<(), String> {
    let disk = open_disk(path, VIRTUAL_DISK_ACCESS_NONE, true)?;
    let mut parameters = RESIZE_VIRTUAL_DISK_PARAMETERS {
        Version: RESIZE_VIRTUAL_DISK_VERSION_1,
        ..Default::default()
    };
    parameters.Anonymous.Version1.NewSize = bytes;
    // SAFETY: an open disk and valid parameters; synchronous (no overlapped).
    let code = unsafe {
        ResizeVirtualDisk(
            disk.0,
            RESIZE_VIRTUAL_DISK_FLAG_NONE,
            &parameters,
            std::ptr::null(),
        )
    };
    win32(
        code,
        &format!(
            "growing the virtual disk {} to {bytes} bytes",
            path.display()
        ),
    )
}

/// Compacts the virtual disk `path`, which no VM may have attached: the blocks the guest
/// unmapped or left zero are given back, and the file is cut to what is left.
pub fn compact(path: &Path) -> Result<(), String> {
    let disk = open_disk(path, VIRTUAL_DISK_ACCESS_METAOPS, false)?;
    let parameters = COMPACT_VIRTUAL_DISK_PARAMETERS {
        Version: COMPACT_VIRTUAL_DISK_VERSION_1,
        ..Default::default()
    };
    // SAFETY: an open disk and valid parameters; synchronous (no overlapped).
    let code = unsafe {
        CompactVirtualDisk(
            disk.0,
            COMPACT_VIRTUAL_DISK_FLAG_NONE,
            &parameters,
            std::ptr::null(),
        )
    };
    win32(code, &format!("compacting {}", path.display()))
}

/// The length of `file`, which compaction cuts. NTFS never holds more than this for it; a
/// sparse file holds less, the ranges the guest discarded left out.
pub fn file_bytes(file: &Path) -> Result<u64, String> {
    std::fs::metadata(file)
        .map(|m| m.len())
        .map_err(|e| format!("reading the size of {}: {e}", file.display()))
}

/// What `file` takes on its volume (`GetCompressedFileSizeW`): its length for a plain file,
/// and only its allocated ranges for a sparse one. This is the space a compaction can give
/// back; a sparse file's length counts ranges that take nothing.
pub fn held_bytes(file: &Path) -> Result<u64, String> {
    let path = wide(file);
    let mut high = 0u32;
    // SAFETY: SetLastError only sets this thread's error code; then a NUL-terminated path and
    // an out pointer for the high half. The code is cleared first so a stale one is not taken
    // for this call's.
    let low = unsafe {
        SetLastError(0);
        GetCompressedFileSizeW(path.as_ptr(), &mut high)
    };
    if low == INVALID_FILE_SIZE {
        let error = io::Error::last_os_error();
        // The low half may be all ones; only an error code says it failed.
        if error.raw_os_error().unwrap_or(0) != 0 {
            return Err(format!(
                "reading what {} takes on its volume: {error}",
                file.display()
            ));
        }
    }
    Ok((u64::from(high) << 32) | u64::from(low))
}

/// Gets the user's disk `disk` ready for a boot, before the VM opens it: sparse where the host
/// attaches sparse disk files (`sparse`), grown to its volume, and its partition table fitted
/// to its size. Waits for a compaction of the disk that is still running.
pub fn prepare_data_disk(disk: &Path, sparse: bool) -> Result<(), String> {
    Compactions::global().wait(disk);
    if sparse {
        make_sparse(disk)?;
    }
    let volume = volume(disk)?;
    let size = virtual_size(disk)?;
    let fitted = fitted_sizes(disk);
    let plan = space::plan_data_disk(size, fitted.map(|(d, _)| d), volume.total_bytes);
    let mut size = size;
    if let Some(to) = plan.grow_to {
        resize(disk, to)?;
        eprintln!(
            "disk: {} grew from {} to {} MiB, the size of its volume, so /data can grow \
             as far as the volume; it takes no more of the volume than before",
            disk.display(),
            size >> 20,
            to >> 20
        );
        size = to;
    }
    if plan.fit_partitions {
        let partition = fit_data_disk(&VhdxBackend, disk, size)?;
        eprintln!(
            "disk: /data's partition on {} is {} MiB",
            disk.display(),
            partition >> 20
        );
    }
    Ok(())
}

/// What is remembered of earlier stops for the disk file `disk`, and the identity it is
/// remembered for.
fn returned(disk: &Path) -> Result<(Returned, String), String> {
    let identity = locked_disk::identity(disk)?;
    let returned = crate::safe_fs::read_plain_file(&returned_file(disk), RETURNED_MOST)?
        .map(|text| Returned::parse(&String::from_utf8_lossy(&text), &identity))
        .unwrap_or_default();
    Ok((returned, identity))
}

/// Whether the free space of the disk file `disk` was ever given back, by the file itself: what
/// is remembered beside it is lost with that file, and is not for a copy brought back. An error
/// says why that cannot be told.
fn released_before(disk: &Path) -> Result<bool, String> {
    Ok(locked_disk::is_marked_released(disk)?
        || free_space::looks_released(&mut LockedDisk::open_to_read(disk)?)?)
}

/// More than [`Returned::text`] ever is.
const RETURNED_MOST: u64 = 256;

/// Remembers `returned` for the disk file `disk`.
fn remember(disk: &Path, returned: &Returned, identity: &str) -> Result<(), String> {
    crate::safe_fs::write_plain_file(&returned_file(disk), returned.text(identity).as_bytes())
        .map_err(|e| format!("{e}; the next stop does the same again"))
}

/// Gives back the space in the file `disk`, which no VM has attached, that nothing in it uses
/// (see `dsa_host_core::disk::free_space`), until `stop` is set. The file is opened so that
/// nobody else can open it until this returns; while anything has it open, nothing is done.
/// `begin` is called before the first hole is made, and none is when it fails.
pub fn release_free_space(
    disk: &Path,
    stop: &AtomicBool,
    begin: &mut dyn FnMut() -> Result<(), String>,
) -> Result<free_space::Run, String> {
    if stop.load(Ordering::Acquire) {
        return Err("the disk is wanted for something else".into());
    }
    let mut file = LockedDisk::open_to_change(disk)?;
    let run = free_space::release(&mut file, stop, &mut || {
        locked_disk::mark_released(disk)?;
        begin()
    });
    // The holes are on the disk before the run is remembered as finished.
    file.flush()
        .map_err(|e| format!("writing the disk file's holes: {e}"))?;
    run
}

/// What a run over the file's free space came to, for the log.
fn run_line(run: &free_space::Run) -> String {
    let mib = |bytes: u64| bytes >> 20;
    format!(
        "{} MiB of the file are free, of which it held {} MiB{}; it was in {} pieces on its \
         volume and is in {}",
        mib(run.free_bytes),
        mib(run.held_bytes),
        match (run.finished, run.in_pieces) {
            (true, _) => "",
            (_, true) => " as far as this got; the file is in too many pieces to go on",
            _ => " as far as this got; stopped for Android, the next stop goes on",
        },
        run.pieces.0,
        run.pieces.1
    )
}

/// What [`check_disk`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskCheck {
    /// Looks, and changes nothing.
    Look,
    /// Gives back the file's free space ([`release_free_space`]).
    Release,
    /// Compacts the file ([`compact`]) and then gives back its free space, as the first stop
    /// does. For a copy of a disk nothing was given back of yet: a user's own is refused.
    Compact,
}

/// What [`check_disk`] says of its digests, which is not that the proof of what is free holds.
const DIGESTS_MEAN: &str = "the digests leave out what the proof calls free. Equal ones say \
                            that nothing else was changed, not that the proof is right: if it \
                            calls something free that Android uses, they are equal all the \
                            same. To check the proof, write /data of a copy to a file before \
                            and after with --export, and compare those with e2fsprogs";

/// Looks at the disk file `disk`, which nothing may have open, such as a running Android, and
/// hands `say` what it would take after [`release_free_space`], and digests of everything in
/// use: in the file, and on the disk in it. Then does what `check` says and takes the digests
/// again, over the same parts: ones that differ are an error, as is free space that is not
/// what it was. Equal ones do not prove the proof: they leave out what it calls free, so what
/// it got wrong is left out too ([`export_disk`] is for that). A release is remembered as a
/// stop remembers it, and the file is held from the first digest to the last. A compaction moves the file's bytes, so across one only the
/// disk's are compared, and Windows opens the file for it, so others may then too.
pub fn check_disk(disk: &Path, check: DiskCheck, say: &mut dyn FnMut(&str)) -> Result<(), String> {
    let absolute = std::path::absolute(disk).map_err(|e| format!("{}: {e}", disk.display()))?;
    let disk = absolute.as_path();
    let _guard = match check {
        DiskCheck::Look => Vec::new(),
        DiskCheck::Release => {
            let folder = disk
                .parent()
                .ok_or_else(|| format!("{} has no folder", disk.display()))?;
            crate::safe_fs::guard_files(folder, &[disk, &returned_file(disk)])?
        }
        DiskCheck::Compact => {
            refuse_a_users_disk(disk)?;
            if returned(disk)?.0.released != Released::Never || released_before(disk)? {
                return Err(format!(
                    "free space of {} was given back before, so it is not compacted: that would \
                     undo it. Name a copy made before that",
                    disk.display()
                ));
            }
            Vec::new()
        }
    };
    let mut file = if check == DiskCheck::Look {
        LockedDisk::open_to_read(disk)?
    } else {
        LockedDisk::open_to_change(disk)?
    };
    say(
        "Android cannot start from this disk until this ends. Ctrl+C ends it at any time, and \
         what Android has on the disk stays either way.",
    );
    let held = held_bytes(disk)?;
    say(&format!(
        "{} is {} MiB long and takes {} MiB of its volume",
        disk.display(),
        file_bytes(disk)? >> 20,
        held >> 20
    ));
    let free = free_of(&mut file)?;
    let measured = free_space::measure(&mut file, &AtomicBool::new(false))?;
    say(&run_line(&measured));
    say(&format!(
        "expected after giving that back: {} MiB",
        held.saturating_sub(measured.held_bytes) >> 20
    ));
    let before = digests(&mut file, &free, say)?;
    say(DIGESTS_MEAN);
    let mut held = held;
    let before = match check {
        DiskCheck::Look => return Ok(()),
        DiskCheck::Release => before,
        DiskCheck::Compact => {
            drop(file);
            let started = std::time::Instant::now();
            compact(disk)?;
            say(&format!(
                "compacted in {:.1} s: it is {} MiB long",
                started.elapsed().as_secs_f64(),
                file_bytes(disk)? >> 20
            ));
            held = takes_now(disk, held, say)?;
            // Where things are in the file changed, and what is on the disk did not.
            file = LockedDisk::open_to_change(disk)?;
            let free = free_of(&mut file)?;
            let after = digests(&mut file, &free, say)?;
            if after.contents != before.contents {
                return Err("what is on the disk changed".into());
            }
            after
        }
    };
    let free = free_of(&mut file)?;
    let (known, identity) = returned(disk)?;
    let mut begin = || {
        locked_disk::mark_released(disk)?;
        remember(disk, &known.begun(), &identity)
    };
    let run = release_and_compare(&mut file, &free, &before, &mut begin, say)?;
    drop(file);
    let now = takes_now(disk, held, say)?;
    let known = if run.held_bytes > 0 {
        known.begun()
    } else {
        known
    };
    remember(
        disk,
        &known.after(now, None, run.finished, false),
        &identity,
    )
}

/// Writes `/data`'s partition on the disk in the file `disk`, a copy of a user's that nothing
/// has open, to the new file `to`, as it is: a sparse file of the partition's length, for
/// another program to read. `disk` is only read.
///
/// A user's own disk is refused, as is a file beside one: what this writes is as large as what
/// the disk holds. A file begun and not finished is removed.
pub fn export_disk(disk: &Path, to: &Path, say: &mut dyn FnMut(&str)) -> Result<(), String> {
    let absolute =
        |path: &Path| std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()));
    let (disk, to) = (absolute(disk)?, absolute(to)?);
    refuse_a_users_disk(&disk)?;
    let beside = to.with_file_name("android.vhdx");
    if is_a_users_disk(&beside) {
        return Err(format!(
            "{} is in the folder of a user's Android; name another",
            to.display()
        ));
    }
    let mut file = LockedDisk::open_to_read(&disk)?;
    let out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&to)
        .map_err(|e| format!("making {}: {e}", to.display()))?;
    let exported = make_sparse(&to).and_then(|()| {
        use std::os::windows::fs::FileExt;
        let mut write = |at: u64, bytes: &[u8]| {
            let mut done = 0;
            while done < bytes.len() {
                match out.seek_write(&bytes[done..], at + done as u64)? {
                    0 => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                    n => done += n,
                }
            }
            Ok(())
        };
        let len = free_space::export_data(&mut file, &mut write)?;
        out.set_len(len)
            .and_then(|()| out.sync_all())
            .map_err(|e| format!("writing {}: {e}", to.display()))?;
        Ok(len)
    });
    drop(out);
    match exported {
        Ok(len) => {
            say(&format!(
                "{} is /data's partition of {}, {} MiB long, and takes {} MiB of its volume",
                to.display(),
                disk.display(),
                len >> 20,
                held_bytes(&to)? >> 20
            ));
            Ok(())
        }
        Err(why) => {
            // Made here, and no use to anybody.
            let _ = std::fs::remove_file(&to);
            Err(why)
        }
    }
}

/// What `file` does not use.
fn free_of(file: &mut LockedDisk) -> Result<free_space::FreeSpace, String> {
    free_space::FreeSpace::find(file, &AtomicBool::new(false))?
        .ok_or_else(|| "looking for its free space was stopped".into())
}

/// The digests [`check_disk`] compares.
#[derive(PartialEq, Eq)]
struct Digests {
    /// Of what is in use in the file.
    file: String,
    /// Of what is in use on the disk in it, wherever the file has it.
    contents: String,
}

fn digests(
    file: &mut LockedDisk,
    free: &free_space::FreeSpace,
    say: &mut dyn FnMut(&str),
) -> Result<Digests, String> {
    let hex = |digest: [u8; 32]| dsa_host_core::hex::encode(&digest);
    let digests = Digests {
        file: hex(free_space::in_use_digest(file, free)?),
        contents: hex(free_space::contents_digest(file, free)?),
    };
    say(&format!("in use in the file: {}", digests.file));
    say(&format!("in use on the disk: {}", digests.contents));
    Ok(digests)
}

/// Gives back the free space of `file`, and checks that what is in use, whose digests were
/// `before`, reads as it did, and that what is free is still `free`.
fn release_and_compare(
    file: &mut LockedDisk,
    free: &free_space::FreeSpace,
    before: &Digests,
    begin: &mut dyn FnMut() -> Result<(), String>,
    say: &mut dyn FnMut(&str),
) -> Result<free_space::Run, String> {
    let run = free_space::release(file, &AtomicBool::new(false), begin)?;
    file.flush()
        .map_err(|e| format!("writing the disk file's holes: {e}"))?;
    say(&format!("given back: {}", run_line(&run)));
    if digests(file, free, say)? != *before {
        return Err("what is in use on the disk changed".into());
    }
    if free_of(file)? != *free {
        return Err("what is free on the disk changed".into());
    }
    Ok(run)
}

/// Says and returns what `disk` takes of its volume, which was `held`.
fn takes_now(disk: &Path, held: u64, say: &mut dyn FnMut(&str)) -> Result<u64, String> {
    let now = held_bytes(disk)?;
    say(&format!(
        "it takes {} MiB of its volume (was {} MiB)",
        now >> 20,
        held >> 20
    ));
    Ok(now)
}

/// Whether `disk` is, by its name or what is beside it, one a user's Android starts from: it
/// has that file's name in its folder, or the records a start keeps beside it.
fn is_a_users_disk(disk: &Path) -> bool {
    let in_its_place = disk.file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("android.vhdx")
            && disk
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|folder| folder.eq_ignore_ascii_case("DSA"))
    });
    let records = [version_file(disk), fitted_file(disk)];
    in_its_place || records.iter().any(|record| record.exists())
}

/// Refuses `disk` when it is one a user's Android starts from, rather than a copy
/// ([`is_a_users_disk`]), or is the same file by another name.
fn refuse_a_users_disk(disk: &Path) -> Result<(), String> {
    crate::safe_fs::check_plain_file(disk)?;
    if is_a_users_disk(disk) {
        return Err(format!(
            "{} is the disk of a user's Android. This takes only a copy of one: copy the .vhdx \
             file alone to another folder, as a sparse file (robocopy /sparse:y), and name that",
            disk.display()
        ));
    }
    Ok(())
}

/// The disks whose space is being given back after a stop, which a start waits for: nothing
/// can open a disk meanwhile.
pub struct Compactions {
    list: Mutex<Works>,
    done: Condvar,
}

#[derive(Default)]
struct Works {
    busy: HashMap<PathBuf, Arc<Work>>,
    /// Nothing more is begun.
    closed: bool,
}

/// What is under way for one disk.
struct Work {
    /// Set to end what need not finish.
    stop: AtomicBool,
    /// A compaction is under way, which cannot be told to.
    compacting: AtomicBool,
}

/// One disk taken to give its space back, until this is dropped, however that comes about: a
/// start waits for it.
struct Taken {
    compactions: Arc<Compactions>,
    disk: PathBuf,
    work: Arc<Work>,
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.compactions.works().busy.remove(&self.disk);
        self.compactions.done.notify_all();
    }
}

impl Taken {
    /// Does `work` on a thread of its own, and logs what it says went wrong.
    fn spawn(
        self,
        work: impl FnOnce(&Work) -> Result<(), String> + Send + 'static,
    ) -> io::Result<()> {
        std::thread::Builder::new()
            .name("dsa-disk-compact".into())
            .spawn(move || {
                // Unwinding drops what `work` had open; the disk is let go of after that.
                let taken = self;
                let done = catch_unwind(AssertUnwindSafe(|| work(&taken.work)));
                let why = match done {
                    Ok(Ok(())) => return,
                    Ok(Err(why)) => why,
                    Err(_) => "giving its space back stopped at a fault in DSA".into(),
                };
                eprintln!("disk: {}: {why}", taken.disk.display());
            })
            .map(|_| ())
    }
}

impl Compactions {
    /// The service's one list.
    pub fn global() -> Arc<Compactions> {
        static ONE: OnceLock<Arc<Compactions>> = OnceLock::new();
        Arc::clone(ONE.get_or_init(|| Arc::new(Compactions::new())))
    }

    fn new() -> Compactions {
        Compactions {
            list: Mutex::new(Works::default()),
            done: Condvar::new(),
        }
    }

    fn works(&self) -> MutexGuard<'_, Works> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until `disk` is the caller's: until a compaction of it has finished. What need
    /// not finish is told to stop, and soon does.
    pub fn wait(&self, disk: &Path) {
        let mut works = self.works();
        while let Some(work) = works.busy.get(disk) {
            work.stop.store(true, Ordering::Release);
            works = self.done.wait(works).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Begins nothing more, and waits until what need not finish has stopped. A compaction
    /// goes on until the process ends, which Windows lets end one at any point.
    pub fn close(&self) {
        let mut works = self.works();
        works.closed = true;
        loop {
            let mut stopping = false;
            for work in works.busy.values() {
                work.stop.store(true, Ordering::Release);
                stopping |= !work.compacting.load(Ordering::Acquire);
            }
            if !stopping {
                return;
            }
            works = self.done.wait(works).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Whether a compaction may begin in `work`: not once it was told to stop. A start waits
    /// for it from then on.
    fn may_compact(&self, work: &Work) -> bool {
        let _works = self.works();
        let may = !work.stop.load(Ordering::Acquire);
        work.compacting.store(may, Ordering::Release);
        may
    }

    /// Takes `disk`. An error says why not.
    fn begin(self: &Arc<Self>, disk: &Path) -> Result<Taken, &'static str> {
        let mut works = self.works();
        if works.closed {
            return Err("DSA is stopping, so the next stop of Android gives its space back");
        }
        if works.busy.contains_key(disk) {
            return Err("its space is already being given back; this stop leaves it to that");
        }
        let work = Arc::new(Work {
            stop: AtomicBool::new(false),
            compacting: AtomicBool::new(false),
        });
        works.busy.insert(disk.to_path_buf(), Arc::clone(&work));
        Ok(Taken {
            compactions: Arc::clone(self),
            disk: disk.to_path_buf(),
            work,
        })
    }

    /// Gives back the space of `disk`, which the VM has let go of, on a thread of its own when
    /// the host core says something can be given back for a guest that last reported `guest`
    /// (see `dsa_host_core::disk::space::after_stop`), by what the file holds on its volume and
    /// what earlier stops came to. `root` is the user's own folder the disk is in, when it is
    /// in one: its folders are held meanwhile. What was decided, and why something was not done
    /// or failed, go to the log, and before that, from the same thread, whether Android left
    /// `/data` clean.
    pub fn after_stop(
        self: &Arc<Self>,
        disk: &Path,
        root: Option<&Path>,
        guest: Option<GuestSpace>,
    ) {
        let sizes = crate::service::guard_android_disk(root, disk).and_then(|_guard| {
            let (returned, identity) = returned(disk)?;
            Ok((held_bytes(disk)?, returned, identity))
        });
        let (held, returned, identity) = match sizes {
            Ok(sizes) => sizes,
            Err(why) => {
                eprintln!("disk: {why}; {} keeps its size", disk.display());
                return;
            }
        };
        let plan = space::after_stop(held, guest.as_ref(), &returned);
        if !plan.release && !plan.compact.compact {
            eprintln!(
                "disk: {} is left as it is after the stop: {}",
                disk.display(),
                plan.compact.why
            );
            let now = returned.after(held, guest.as_ref(), false, false);
            if now != returned {
                let remembered = crate::service::guard_android_disk(root, disk)
                    .and_then(|_guard| remember(disk, &now, &identity));
                if let Err(why) = remembered {
                    eprintln!("disk: {}: {why}", disk.display());
                }
            }
        }
        let taken = match self.begin(disk) {
            Ok(taken) => taken,
            Err(why) => {
                eprintln!("disk: {}: {why}", disk.display());
                // No start comes to wait for the disk any more.
                if self.works().closed {
                    let (disk, root) = (disk.to_path_buf(), root.map(Path::to_path_buf));
                    left_clean::log(move || data_left(&disk, root.as_deref()));
                }
                return;
            }
        };
        let reading = left_clean::Reading::begin();
        let root = root.map(Path::to_path_buf);
        let owned = disk.to_path_buf();
        let compactions = Arc::clone(self);
        let spawned = taken.spawn(move |work| {
            eprintln!("{}", data_left(&owned, root.as_deref()));
            drop(reading);
            if !plan.release && !plan.compact.compact {
                return Ok(());
            }
            give_back(
                &compactions,
                &owned,
                root.as_deref(),
                &plan,
                guest.as_ref(),
                returned,
                &identity,
                work,
            )
        });
        if let Err(why) = spawned {
            eprintln!(
                "disk: {} keeps its size: no thread could be started ({why})",
                disk.display()
            );
        }
    }
}

/// The log's line for whether Android left `/data` clean in `disk`, which its VM has let go of.
fn data_left(disk: &Path, root: Option<&Path>) -> String {
    let left = crate::service::guard_android_disk(root, disk)
        .and_then(|_guard| left_clean::in_file(&mut LockedDisk::open_to_read(disk)?));
    left_clean::line(disk, &left)
}

/// Does what `plan` says for `disk` and remembers what it came to: a compaction, which the plan
/// has only for a file never released into, and then its free space given back, unless `work`
/// is told to stop. Before the first hole is made the file is remembered as one with holes, so
/// that it is never compacted after that, whatever comes between.
#[allow(clippy::too_many_arguments)]
fn give_back(
    compactions: &Compactions,
    disk: &Path,
    root: Option<&Path>,
    plan: &space::AfterStop,
    guest: Option<&GuestSpace>,
    returned: Returned,
    identity: &str,
    work: &Work,
) -> Result<(), String> {
    let _guard = crate::service::guard_android_disk(root, disk)?;
    let sizes = || Ok::<_, String>((file_bytes(disk)?, held_bytes(disk)?));
    let log = |what: &str, started: std::time::Instant, (length, held): (u64, u64)| {
        sizes().map(|(length_after, held_after)| {
            eprintln!(
                "disk: {what} {} in {:.1} s: it holds {} MiB of the volume (was {} MiB) and is \
                 {} MiB long (was {} MiB)",
                disk.display(),
                started.elapsed().as_secs_f64(),
                held_after >> 20,
                held >> 20,
                length_after >> 20,
                length >> 20
            );
        })
    };
    let mut known = returned;
    let mut may_compact = plan.compact.compact;
    if may_compact {
        // The plan goes by what is remembered, which may have been lost.
        match released_before(disk) {
            Ok(false) => {}
            Ok(true) => {
                known = known.begun();
                may_compact = false;
            }
            Err(why) => {
                may_compact = false;
                eprintln!("disk: {} is not compacted: {why}", disk.display());
            }
        }
    }
    let mut begin = || {
        known = known.begun();
        remember(disk, &known, identity)
    };
    let mut release = || -> Result<bool, String> {
        let before = sizes()?;
        let started = std::time::Instant::now();
        match release_free_space(disk, &work.stop, &mut begin) {
            Ok(run) => {
                eprintln!("disk: {}: {}", disk.display(), run_line(&run));
                if run.held_bytes > 0 {
                    log("gave back the free space of", started, before)?;
                }
                Ok(run.finished)
            }
            Err(why) => {
                eprintln!(
                    "disk: the free space of {} is not given back: {why}",
                    disk.display()
                );
                Ok(false)
            }
        }
    };
    let mut compacted = false;
    if may_compact && compactions.may_compact(work) {
        eprintln!(
            "disk: compacting {} after the stop: {}",
            disk.display(),
            plan.compact.why
        );
        let before = sizes()?;
        let started = std::time::Instant::now();
        match compact(disk) {
            Ok(()) => {
                compacted = true;
                log("compacted", started, before)?;
            }
            Err(why) => eprintln!(
                "disk: {} was not compacted: {why}; it keeps its size until the next stop",
                disk.display()
            ),
        }
        work.compacting.store(false, Ordering::Release);
    }
    let released = plan.release && release()?;
    let (_, held) = sizes()?;
    remember(
        disk,
        &known.after(held, guest, released, compacted),
        identity,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn until(flag: &AtomicBool) {
        while !flag.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }

    #[test]
    fn nfr9_a_start_tells_what_it_does_not_wait_for_to_stop() {
        let compactions = Arc::new(Compactions::new());
        let disk = Path::new("android.vhdx");
        let taken = compactions.begin(disk).unwrap();
        assert!(compactions.begin(disk).is_err());
        let start = std::thread::spawn({
            let compactions = Arc::clone(&compactions);
            move || compactions.wait(Path::new("android.vhdx"))
        });
        until(&taken.work.stop);
        assert!(!start.is_finished());
        // Nor does one it would have to wait for begin now.
        assert!(!compactions.may_compact(&taken.work));
        drop(taken);
        start.join().unwrap();
        // The next stop begins with a flag of its own.
        let next = compactions.begin(disk).unwrap();
        assert!(!next.work.stop.load(Ordering::Acquire));
    }

    #[test]
    fn nfr9_a_fault_while_space_is_given_back_does_not_keep_android_from_starting() {
        let compactions = Arc::new(Compactions::new());
        let disk = Path::new("android.vhdx");
        let taken = compactions.begin(disk).unwrap();
        taken.spawn(|_| panic!("a fault")).unwrap();
        compactions.wait(disk);
        assert!(compactions.begin(disk).is_ok());
    }

    #[test]
    fn nfr9_a_stopping_service_begins_nothing_and_waits_for_no_compaction() {
        let compactions = Arc::new(Compactions::new());
        // A compaction goes on; what need not finish stops.
        let compacting = compactions.begin(Path::new("one.vhdx")).unwrap();
        assert!(compactions.may_compact(&compacting.work));
        let releasing = compactions.begin(Path::new("two.vhdx")).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        releasing
            .spawn({
                let stopped = Arc::clone(&stopped);
                move |work| {
                    until(&work.stop);
                    stopped.store(true, Ordering::Release);
                    Ok(())
                }
            })
            .unwrap();
        compactions.close();
        assert!(stopped.load(Ordering::Acquire));
        // Nor does the compaction go on to the free space, or another begin.
        assert!(compacting.work.stop.load(Ordering::Acquire));
        assert!(!compactions.may_compact(&compacting.work));
        drop(compacting);
        assert!(compactions.begin(Path::new("one.vhdx")).is_err());
    }

    /// The order of a start: the configuration opens the user's disk, so it is asked for only
    /// once what the last stop began has let go of it.
    #[test]
    fn nfr9_a_start_right_after_a_stop_finds_the_disk_free() {
        use crate::android_vm::AndroidVmLauncher;
        use crate::user_disk::VhdxBackend;
        use dsa_host_core::disk::DiskBackend;
        use dsa_host_core::session::GuestLauncher;
        use dsa_protocol::auth::BootSecret;
        use std::os::windows::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("dsa-start-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let disk = dir.join("android.vhdx");
        std::fs::write(&disk, b"vhdxfile").unwrap();
        // Has the file to itself until told to stop, as a release does.
        let hold = || {
            let (began, holds) = std::sync::mpsc::channel();
            let file = disk.clone();
            let taken = Compactions::global().begin(&disk).unwrap();
            taken
                .spawn(move |work| {
                    let alone = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .share_mode(0)
                        .open(file)
                        .map_err(|e| e.to_string())?;
                    began.send(()).unwrap();
                    until(&work.stop);
                    drop(alone);
                    Ok(())
                })
                .unwrap();
            holds.recv().unwrap();
            assert!(std::fs::File::open(&disk).is_err());
        };
        // The disk core's own look at it waits.
        hold();
        assert!(VhdxBackend.has_partitions(&disk).unwrap());
        // A start, and a second one after a stop, as a restart makes.
        let opened = disk.clone();
        let mut launcher = AndroidVmLauncher::with_source(
            "dsa-test-start-after-stop",
            disk.clone(),
            Box::new(move || match std::fs::File::open(&opened) {
                Ok(_) => Err("the disk was free".into()),
                Err(why) => Err(why.to_string()),
            }),
        );
        for _ in 0..2 {
            hold();
            let why = launcher
                .start(&BootSecret::from_bytes([7; 32]))
                .unwrap_err();
            assert_eq!(why, "the disk was free");
            launcher.stop(std::time::Duration::ZERO).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
