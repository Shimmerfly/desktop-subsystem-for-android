//! Who has a container let into a folder, or has the container at all.
//!
//! The host keeps one list for each folder, and one profile for each container, however many programs
//! had something written there. Two kernels of one user run in one container, and the one that ends
//! first must take nothing from the other. So each program holds an object of a name that is made of the
//! container and the folder, for as long as it needs them. The host drops it with the program, however
//! that ends, and whoever finds nobody else's takes back what was given.
//!
//! All of it happens in the turn for changing folders ([`super::Turn`]): nobody comes to use a folder
//! between the look and the change.

use super::{wide, Turn};
use dsx_base::number::number;
use dsx_base::user::OwnedHandle;
use std::collections::BTreeMap;
use std::io::{Error, Result};
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::{Mutex, MutexGuard, PoisonError};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::CreateEventW;

/// What one [`super::Container`] uses. The container itself is the empty path.
#[derive(Default)]
pub(super) struct Uses(Mutex<BTreeMap<PathBuf, OwnedHandle>>);

/// The object that says that `what` of the container `sid` is used, and whether another has it too.
fn object(sid: &str, what: &Path) -> Result<(OwnedHandle, bool)> {
    let what = format!("{sid}|{}", what.display()).to_lowercase();
    let name = format!("Local\\dsx.used-{:016x}", number(what.as_bytes()));
    let name = wide(name.as_ref());
    // SAFETY: the name ends with a zero, and no attributes are given.
    let made = unsafe { CreateEventW(null(), 1, 0, name.as_ptr()) };
    // SAFETY: takes nothing. It is of the call above.
    let is_there = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if made.is_null() {
        return Err(Error::last_os_error());
    }
    Ok((OwnedHandle(made), is_there))
}

/// A folder as every program names it.
fn named(folder: &Path) -> PathBuf {
    folder.canonicalize().unwrap_or_else(|_| folder.to_owned())
}

impl Uses {
    fn all(&self) -> MutexGuard<'_, BTreeMap<PathBuf, OwnedHandle>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin(&self, sid: &str, what: PathBuf) -> Result<()> {
        let _turn = Turn::take()?;
        let (object, _) = object(sid, &what)?;
        self.all().entry(what).or_insert(object);
        Ok(())
    }

    /// Ends the use of `what`, and calls `last` when nobody else uses it.
    fn end(&self, sid: &str, what: &Path, last: impl FnOnce() -> Result<()>) -> Result<()> {
        let _turn = Turn::take()?;
        drop(self.all().remove(what));
        let (_object, is_used) = object(sid, what)?;
        if is_used {
            Ok(())
        } else {
            last()
        }
    }

    pub(super) fn begin_folder(&self, sid: &str, folder: &Path) -> Result<()> {
        self.begin(sid, named(folder))
    }

    pub(super) fn end_folder(
        &self,
        sid: &str,
        folder: &Path,
        last: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.end(sid, &named(folder), last)
    }

    /// The folder is not used any more, and stays as it is.
    pub(super) fn forget_folder(&self, folder: &Path) {
        self.all().remove(&named(folder));
    }

    pub(super) fn begin_container(&self, sid: &str) -> Result<()> {
        self.begin(sid, PathBuf::new())
    }

    pub(super) fn end_container(&self, sid: &str, last: impl FnOnce() -> Result<()>) -> Result<()> {
        self.end(sid, Path::new(""), last)
    }
}
