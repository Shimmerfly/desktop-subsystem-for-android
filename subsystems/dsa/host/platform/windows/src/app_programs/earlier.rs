//! The apps' programs of releases before the service made them: copies of the window host in the
//! user's own folder (`<DSA folder>\apps\<package>\<App>.exe`), rewritten with the app's name and
//! icon, with a note beside each. Nothing makes them any more.
//!
//! The service takes each app's name and pictures from them ([`said_in`]), so an app has its own
//! program right after an update, before Android ran again. The window manager points the user's
//! shortcuts and pins at the new ones, and then removes the copies ([`remove_copies`]). The rest of
//! the app's folder stays: its shortcuts' icons and what its windows remember are the user's.

use std::fs;
use std::path::{Path, PathBuf};

use dsa_exe_resources::{mui, CAPTION_ICON_ID, RT_ICON, RT_RCDATA, SPLASH_ICON_ID};
use dsa_host_core::compositor::window_hosts::is_valid_package;
use dsx_files::safe_fs::read_plain_file;
use serde::Deserialize;

use super::Said;

/// The largest copy that is read: several times the window host's size.
const LARGEST: u64 = 64 << 20;

/// The note beside a copy, and the file that kept two from making it at once.
const NOTE_NAME: &str = "made.json";
const LOCK_NAME: &str = "made.lock";

/// What a copy's note says of the app.
#[derive(Deserialize)]
struct Made {
    label: String,
    /// The app's installed version as a launcher's list gave it. Only such a list named the app.
    #[serde(default)]
    updated: String,
}

fn copies_in(folder: &Path) -> Vec<PathBuf> {
    (fs::read_dir(folder).into_iter().flatten().flatten())
        .map(|entry| entry.path())
        .filter(|path| {
            (path.extension()).is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        })
        .collect()
}

/// The packages with a copy in `apps`.
pub fn packages_in(apps: &Path) -> Vec<String> {
    (fs::read_dir(apps).into_iter().flatten().flatten())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_valid_package(name) && !copies_in(&apps.join(name)).is_empty())
        .collect()
}

/// What the copy of `package` in `apps` shows. The caller reads with the user's rights, as the
/// files are the user's.
pub fn said_in(apps: &Path, package: &str) -> Option<Said> {
    let folder = apps.join(package);
    let read = |file: &Path| read_plain_file(file, LARGEST).ok().flatten();
    let made: Made = serde_json::from_slice(&read(&folder.join(NOTE_NAME))?).ok()?;
    let program = copies_in(&folder).iter().find_map(|copy| read(copy))?;
    let taken = |kind, id| {
        let found = mui::resource(&program, kind, id).ok().flatten();
        found.map(<[u8]>::to_vec)
    };
    let splash = taken(RT_RCDATA, SPLASH_ICON_ID);
    Some(Said {
        package: package.to_owned(),
        label: made.label,
        // One that was made without the app's icon has the window host's own there.
        icon: splash.is_some().then(|| taken(RT_ICON, 1)).flatten(),
        window: splash.map(|splash| {
            let caption = taken(RT_RCDATA, CAPTION_ICON_ID).unwrap_or_default();
            (splash, caption)
        }),
        listed: !made.updated.is_empty(),
        ..Said::default()
    })
}

/// Removes the copies of `package` from `apps`. One that runs stays until the next time.
pub fn remove_copies(apps: &Path, package: &str) {
    let folder = apps.join(package);
    let copies = copies_in(&folder);
    if copies.is_empty() {
        return;
    }
    let left = (copies.iter())
        .filter(|copy| fs::remove_file(copy).is_err())
        .count();
    if left == 0 {
        for file in [NOTE_NAME, LOCK_NAME] {
            let _ = fs::remove_file(folder.join(file));
        }
        // Only when nothing of the user's is in it.
        let _ = fs::remove_dir(&folder);
    }
}
