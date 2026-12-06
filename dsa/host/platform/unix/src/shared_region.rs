//! Memory a Unix host shares with its Android VM and its window manager, as a file of memory
//! every one of them maps: the region the PDFs apps print go through
//! (`dsa_host_core::print_region`).
//!
//! On Linux it is a file in `/dev/shm` (tmpfs, so its pages are memory and never written to
//! disk), which crosvm maps into the VM's physical address space (`--file-backed-mapping`), the
//! service maps to lend slots of it, and the window manager maps to read the documents. On macOS
//! it is a POSIX shared memory object (`shm_open`), which the service maps and hands the
//! Virtualization framework, and the device lender maps to read the documents.
//!
//! The service makes it new at each boot, owned by the user the VM belongs to and readable and
//! writable by that user alone, and writes its header. A reader opens it by its place, checks it
//! belongs to the user it runs as, and maps it all.
//!
//! Giving pages back: on Linux the file's pages in a range are punched out
//! (`FALLOC_FL_PUNCH_HOLE`), which frees them for every mapping at once, the VM's too; a page
//! touched again is a new zero page. macOS has no hole punching for shared memory objects; the
//! pages are marked reusable (`MADV_FREE_REUSABLE`), which lets the system take them back.

use std::io;
use std::path::PathBuf;

/// Where a region lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegionPlace {
    /// A file in a memory file system (Linux: `/dev/shm`).
    File(PathBuf),
    /// A POSIX shared memory object, by its name (macOS).
    Posix(String),
}

impl RegionPlace {
    /// The print documents' region of the user `uid`.
    pub fn print_documents(uid: u32) -> RegionPlace {
        if cfg!(target_os = "macos") {
            // A shared memory object's name is at most 31 bytes on macOS.
            RegionPlace::Posix(format!("/dsa-print-{uid}"))
        } else {
            RegionPlace::File(PathBuf::from(format!("/dev/shm/dsa-print-documents-{uid}")))
        }
    }
}

#[cfg(unix)]
pub use system::SharedFileRegion;

#[cfg(unix)]
mod system {
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    use dsa_host_core::video_slots::SharedRegion;

    use super::RegionPlace;

    /// A region mapped in this process, whole.
    pub struct SharedFileRegion {
        fd: OwnedFd,
        base: *mut u8,
        len: usize,
        place: RegionPlace,
        /// The service made it: it goes when the service lets it go.
        owned: bool,
    }

    // SAFETY: the mapping is plain shared memory; who writes which bytes is the slots' business
    // (`dsa_host_core::print_region`), and the descriptor may be used from any thread.
    unsafe impl Send for SharedFileRegion {}
    // SAFETY: as above.
    unsafe impl Sync for SharedFileRegion {}

    fn c_name(text: &str) -> io::Result<CString> {
        CString::new(text)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a NUL in a name"))
    }

    fn check(result: libc::c_int) -> io::Result<()> {
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Opens `place`, making it new when `create` is set (any region left there by an earlier
    /// boot goes first).
    fn open_place(place: &RegionPlace, create: bool) -> io::Result<OwnedFd> {
        let flags = libc::O_RDWR
            | libc::O_CLOEXEC
            | if create {
                libc::O_CREAT | libc::O_EXCL
            } else {
                0
            };
        let fd = match place {
            RegionPlace::File(path) => {
                let name = c_name(&path.to_string_lossy())?;
                if create {
                    // A file, a link or anything else left at the place goes: the service makes
                    // the region anew, and opens nothing it did not make.
                    // SAFETY: a NUL-terminated path.
                    unsafe { libc::unlink(name.as_ptr()) };
                }
                // SAFETY: a NUL-terminated path; O_NOFOLLOW refuses a link put there.
                unsafe {
                    libc::open(
                        name.as_ptr(),
                        flags | libc::O_NOFOLLOW,
                        0o600 as libc::c_uint,
                    )
                }
            }
            RegionPlace::Posix(name) => {
                let name = c_name(name)?;
                if create {
                    // SAFETY: a NUL-terminated name.
                    unsafe { libc::shm_unlink(name.as_ptr()) };
                }
                // SAFETY: a NUL-terminated name.
                unsafe { libc::shm_open(name.as_ptr(), flags, 0o600 as libc::c_uint) }
            }
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor was just opened, and nothing else owns it.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn map(fd: &OwnedFd, len: usize) -> io::Result<*mut u8> {
        // SAFETY: a shared mapping of the whole object, which is `len` bytes long.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(base.cast())
    }

    impl SharedFileRegion {
        /// Makes the region at `place`, `len` bytes, owned by `uid` and open to that user alone,
        /// writes its header with `write` and a new id, and maps it. Its pages take memory only
        /// once written.
        pub fn create(
            place: &RegionPlace,
            uid: u32,
            len: u64,
            write: fn(&mut [u8], u64, u64) -> bool,
        ) -> io::Result<SharedFileRegion> {
            let fd = open_place(place, true)?;
            // SAFETY: a descriptor this process owns; the group is left as it is.
            check(unsafe { libc::fchown(fd.as_raw_fd(), uid, u32::MAX) })?;
            // SAFETY: as above.
            check(unsafe { libc::fchmod(fd.as_raw_fd(), 0o600) })?;
            // SAFETY: as above; the object grows to `len` bytes of holes.
            check(unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) })?;
            let len = len as usize;
            let base = map(&fd, len)?;
            let region = SharedFileRegion {
                fd,
                base,
                len,
                place: place.clone(),
                owned: true,
            };
            // SAFETY: the first bytes of the mapping, which nothing else reads yet.
            let header = unsafe { std::slice::from_raw_parts_mut(base, 24.min(len)) };
            write(
                header,
                dsa_host_core::video_slots::new_region_id(),
                len as u64,
            );
            Ok(region)
        }

        /// Maps the region the service made at `place`, when it belongs to the user this process
        /// runs as.
        pub fn open(place: &RegionPlace) -> io::Result<SharedFileRegion> {
            let fd = open_place(place, false)?;
            // SAFETY: a plain structure, for which all zeros is valid; filled by fstat.
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: a descriptor this process owns.
            check(unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) })?;
            // SAFETY: no arguments.
            let me = unsafe { libc::geteuid() };
            if stat.st_uid != me {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the shared memory belongs to another user",
                ));
            }
            let len = stat.st_size as usize;
            let base = map(&fd, len)?;
            Ok(SharedFileRegion {
                fd,
                base,
                len,
                place: place.clone(),
                owned: false,
            })
        }

        /// Where the region is.
        pub fn place(&self) -> &RegionPlace {
            &self.place
        }

        /// The descriptor, for a process that maps it too (crosvm, as `/proc/self/fd/N`).
        pub fn fd(&self) -> &OwnedFd {
            &self.fd
        }
    }

    impl SharedRegion for SharedFileRegion {
        fn as_ptr(&self) -> *mut u8 {
            self.base
        }

        fn len(&self) -> usize {
            self.len
        }

        /// Gives the pages back: on Linux they are punched out of the file, for every mapping at
        /// once; on macOS they are marked reusable.
        fn discard(&self, offset: usize, len: usize) {
            let end = offset.saturating_add(len).min(self.len);
            if offset >= end {
                return;
            }
            #[cfg(target_os = "linux")]
            {
                // SAFETY: a range of the file this process owns a descriptor of.
                let punched = unsafe {
                    libc::fallocate(
                        self.fd.as_raw_fd(),
                        libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                        offset as libc::off_t,
                        (end - offset) as libc::off_t,
                    )
                };
                if punched < 0 {
                    eprintln!(
                        "print: the shared memory's pages were not given back: {}",
                        io::Error::last_os_error()
                    );
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                // SAFETY: a range of this mapping, which nothing reads now.
                let freed = unsafe {
                    libc::madvise(
                        self.base.add(offset).cast(),
                        end - offset,
                        libc::MADV_FREE_REUSABLE,
                    )
                };
                if freed < 0 {
                    eprintln!(
                        "print: the shared memory's pages were not given back: {}",
                        io::Error::last_os_error()
                    );
                }
            }
        }
    }

    impl Drop for SharedFileRegion {
        fn drop(&mut self) {
            // SAFETY: the mapping made in `create` or `open`, unmapped once.
            unsafe { libc::munmap(self.base.cast(), self.len) };
            if !self.owned {
                return;
            }
            // The service's region goes with the boot; a reader's mapping keeps its pages until
            // it lets them go.
            match &self.place {
                RegionPlace::File(path) => {
                    let _ = std::fs::remove_file(path);
                }
                RegionPlace::Posix(name) => {
                    if let Ok(name) = c_name(name) {
                        // SAFETY: a NUL-terminated name.
                        unsafe { libc::shm_unlink(name.as_ptr()) };
                    }
                }
            }
        }
    }
}

/// Says whether a region of `len` bytes can be made: the size the core takes.
pub fn region_len(mb: Option<u64>) -> Option<u64> {
    let len = match mb {
        Some(0) => return None,
        Some(mb) => mb.checked_mul(1024 * 1024)?,
        None => dsa_host_core::print_region::DEFAULT_REGION_BYTES,
    };
    if len < dsa_host_core::print_region::MIN_REGION_BYTES {
        return None;
    }
    // Whole 2 MiB, the unit a hypervisor maps such memory in.
    Some(len.div_ceil(2 << 20) * (2 << 20))
}

/// An error that says a region could not be made, for the log.
pub fn not_made(why: &io::Error) -> String {
    format!("printed documents go through the control channel this boot: the memory shared for them could not be made ({why})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr26_the_print_documents_region_has_one_place_per_user() {
        let place = RegionPlace::print_documents(1000);
        if cfg!(target_os = "macos") {
            assert_eq!(place, RegionPlace::Posix("/dsa-print-1000".into()));
        } else {
            assert_eq!(
                place,
                RegionPlace::File(PathBuf::from("/dev/shm/dsa-print-documents-1000"))
            );
        }
        assert_ne!(place, RegionPlace::print_documents(1001));
    }

    #[test]
    fn fr26_the_region_is_whole_2_mib_and_off_at_0() {
        assert_eq!(region_len(None), Some(64 << 20));
        assert_eq!(region_len(Some(0)), None);
        assert_eq!(region_len(Some(33)), Some(34 << 20));
        assert_eq!(region_len(Some(1)), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nfr3_the_service_and_a_reader_see_the_same_pages() {
        use dsa_host_core::video_slots::SharedRegion;
        let dir = std::env::temp_dir().join(format!("dsa-region-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let place = RegionPlace::File(dir.join("print"));
        // SAFETY: no arguments.
        let uid = unsafe { libc::geteuid() };
        let made = SharedFileRegion::create(
            &place,
            uid,
            8 << 20,
            dsa_host_core::print_region::write_header,
        )
        .expect("made");
        let read = SharedFileRegion::open(&place).expect("opened");
        assert_eq!(
            dsa_host_core::print_region::region_id(&made).unwrap(),
            dsa_host_core::print_region::region_id(&read).unwrap()
        );
        // A write in one view is in the other: one copy of the bytes.
        // SAFETY: inside both mappings.
        unsafe { *made.as_ptr().add(70_000) = 42 };
        assert_eq!(unsafe { *read.as_ptr().add(70_000) }, 42);
        made.discard(65_536, 65_536);
        assert_eq!(
            unsafe { *read.as_ptr().add(70_000) },
            0,
            "punched out for every view"
        );
        drop(read);
        drop(made);
        assert!(
            !dir.join("print").exists(),
            "the service's region goes with it"
        );
        let _ = std::fs::remove_dir(&dir);
    }
}
