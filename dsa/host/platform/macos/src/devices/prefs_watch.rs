//! Hears a write to chosen preference files of the user's, through a kqueue vnode filter on
//! each file.
//!
//! macOS has no public notice for a change of the accessibility text size: AppKit and
//! Foundation post none, and the setting is not one of the accessibility display options
//! `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification` reports. What does change is
//! the preference file the setting is kept in, which `cfprefsd` writes when the user moves
//! the slider. kqueue's `EVFILT_VNODE` filter reports writes to a file and its replacement
//! (kqueue(2)): `cfprefsd` writes a new file and renames it over the old one, which the old
//! file's watch reports as `NOTE_DELETE` or `NOTE_RENAME`, so the new file is opened and
//! watched in its place.
//!
//! A file that does not exist yet (a domain the user never changed) is waited for through a
//! watch on the folder, which reports the entry appearing as `NOTE_WRITE`. The folder is only
//! watched while one of the files is missing, so the writes of every other domain do not wake
//! anything once all of them exist.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// The preference files in `home` whose writes may change the text size: the accessibility
/// domain, where the Accessibility settings keep their values, and the global domain, which
/// `NSFont`'s text styles read.
pub fn text_size_preference_files(home: &Path) -> Vec<PathBuf> {
    let folder = home.join("Library/Preferences");
    vec![
        folder.join("com.apple.universalaccess.plist"),
        folder.join(".GlobalPreferences.plist"),
    ]
}

struct File {
    path: PathBuf,
    /// Open for events while the file exists.
    fd: Option<OwnedFd>,
}

/// A kqueue that turns readable when one of the files is written, replaced or made.
pub struct PrefsWatch {
    queue: OwnedFd,
    folder_path: PathBuf,
    /// Open for events while one of the files is missing.
    folder: Option<OwnedFd>,
    files: Vec<File>,
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path with a NUL"))
}

/// Opens `path` for events only, which needs no right to read it.
fn open_for_events(path: &Path) -> io::Result<OwnedFd> {
    let path = c_path(path)?;
    // SAFETY: a NUL-terminated path and plain flags.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor just opened and owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// What a file's watch reports: any write to it, and its being replaced or removed.
const FILE_NOTES: u32 = libc::NOTE_WRITE
    | libc::NOTE_EXTEND
    | libc::NOTE_ATTRIB
    | libc::NOTE_DELETE
    | libc::NOTE_RENAME
    | libc::NOTE_REVOKE;

/// The notes after which the descriptor no longer names the file at the path.
const GONE_NOTES: u32 = libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE;

impl PrefsWatch {
    /// Watches `files`, which must all be in one folder.
    pub fn new(files: Vec<PathBuf>) -> io::Result<PrefsWatch> {
        let folder_path = files
            .first()
            .and_then(|f| f.parent())
            .map(Path::to_path_buf)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file to watch"))?;
        // SAFETY: no arguments.
        let queue = unsafe { libc::kqueue() };
        if queue < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a descriptor just made and owned by nobody else.
        let queue = unsafe { OwnedFd::from_raw_fd(queue) };
        let mut watch = PrefsWatch {
            queue,
            folder_path,
            folder: None,
            files: files
                .into_iter()
                .map(|path| File { path, fd: None })
                .collect(),
        };
        watch.arm()?;
        Ok(watch)
    }

    /// The queue, readable when [`PrefsWatch::take`] has something to report.
    pub fn fd(&self) -> RawFd {
        self.queue.as_raw_fd()
    }

    fn add(&self, fd: RawFd, notes: u32) -> io::Result<()> {
        // SAFETY: zeroed is a valid kevent; the fields that matter are set below.
        let mut change: libc::kevent = unsafe { std::mem::zeroed() };
        change.ident = fd as libc::uintptr_t;
        change.filter = libc::EVFILT_VNODE;
        change.flags = libc::EV_ADD | libc::EV_CLEAR;
        change.fflags = notes;
        // SAFETY: one change in, no events out.
        let added = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if added < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Opens and watches every file that exists and is not watched yet, and watches the folder
    /// while one is missing. Says whether a file was newly opened.
    fn arm(&mut self) -> io::Result<bool> {
        let mut opened = false;
        for at in 0..self.files.len() {
            if self.files[at].fd.is_some() {
                continue;
            }
            if let Ok(fd) = open_for_events(&self.files[at].path) {
                self.add(fd.as_raw_fd(), FILE_NOTES)?;
                self.files[at].fd = Some(fd);
                opened = true;
            }
        }
        let missing = self.files.iter().any(|f| f.fd.is_none());
        if missing && self.folder.is_none() {
            let folder = open_for_events(&self.folder_path)?;
            self.add(folder.as_raw_fd(), libc::NOTE_WRITE)?;
            self.folder = Some(folder);
            // A file made between its open failing and this watch is caught on this pass.
            return Ok(self.arm()? || opened);
        }
        if !missing {
            // Closing the descriptor removes its watch.
            self.folder = None;
        }
        Ok(opened)
    }

    /// Takes every event waiting, without blocking, watches what it has to anew, and says
    /// whether one of the files was written, replaced or made.
    pub fn take(&mut self) -> bool {
        let mut changed = false;
        loop {
            // SAFETY: a zeroed kevent is a valid value to be written over.
            let mut event: libc::kevent = unsafe { std::mem::zeroed() };
            let none = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: an empty change list and one event out, with a zero time-out.
            let got = unsafe {
                libc::kevent(
                    self.queue.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    &mut event,
                    1,
                    &none,
                )
            };
            if got <= 0 {
                break;
            }
            let ident = event.ident as RawFd;
            if let Some(file) = self
                .files
                .iter_mut()
                .find(|f| f.fd.as_ref().is_some_and(|fd| fd.as_raw_fd() == ident))
            {
                changed = true;
                if event.fflags & GONE_NOTES != 0 {
                    file.fd = None;
                }
            }
            // A folder event only matters if it made a missing file, which the arm below
            // finds.
        }
        match self.arm() {
            Ok(opened) => changed || opened,
            Err(_) => changed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("dsa-prefs-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Writes `path` the way `cfprefsd` does: a new file renamed over the old one.
    fn replace(path: &Path, text: &str) {
        let new = path.with_extension("new");
        std::fs::write(&new, text).unwrap();
        std::fs::rename(&new, path).unwrap();
    }

    #[test]
    fn nfr3_the_text_size_is_heard_from_the_accessibility_and_global_preference_files() {
        let files = text_size_preference_files(Path::new("/Users/someone"));
        assert_eq!(
            files,
            vec![
                PathBuf::from("/Users/someone/Library/Preferences/com.apple.universalaccess.plist"),
                PathBuf::from("/Users/someone/Library/Preferences/.GlobalPreferences.plist"),
            ]
        );
    }

    #[test]
    fn nfr3_a_preference_file_replaced_is_heard_each_time_and_nothing_else_is() {
        let folder = folder("replaced");
        let watched = folder.join("com.apple.universalaccess.plist");
        std::fs::write(&watched, "one").unwrap();
        let mut watch = PrefsWatch::new(vec![watched.clone()]).unwrap();
        assert!(!watch.take(), "nothing happened yet");

        replace(&watched, "two");
        assert!(watch.take(), "the first replacement");
        replace(&watched, "three");
        assert!(watch.take(), "the replacement of the file watched anew");

        // Another domain's file in the same folder: the folder is not watched while the file
        // exists, so this wakes nothing.
        replace(&folder.join("com.example.other.plist"), "other");
        assert!(!watch.take());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn nfr3_a_preference_file_made_later_is_heard_and_then_watched() {
        let folder = folder("made");
        let watched = folder.join("com.apple.universalaccess.plist");
        let mut watch = PrefsWatch::new(vec![watched.clone()]).unwrap();
        assert!(!watch.take());

        // Another file appearing while the watched one is missing is not a change.
        std::fs::write(folder.join("com.example.other.plist"), "other").unwrap();
        assert!(!watch.take());

        replace(&watched, "made");
        assert!(watch.take(), "the file appearing");
        std::fs::write(&watched, "written in place").unwrap();
        assert!(watch.take(), "a write to the file now watched");
        let _ = std::fs::remove_dir_all(&folder);
    }
}
