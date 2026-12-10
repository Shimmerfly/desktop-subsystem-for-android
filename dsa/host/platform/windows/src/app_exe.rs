//! Each app's own window program: a copy of the app window host carrying the app's name and
//! icon.
//!
//! Task Manager and the taskbar group windows by program, and take the name and icon from
//! the program file. So each Android app gets its own copy of `dsa-app-window.exe`, at
//! `%LOCALAPPDATA%\DSA\apps\<package>\<Label>.exe`, named after the app, whose version
//! information names the app and whose icon is the app's launcher icon. Settings then shows
//! as `Settings.exe` and Settings, with its own icon and its own entry, apart from every other
//! app. Each package has its own folder, so two apps of the same name never share a file.
//!
//! A copy is made again when the installed window host changes (DSA was updated) or the app's
//! name or icon does. A note beside it (`made.json`) records what it was made from. A copy
//! that is running cannot be replaced; it stays as it is until the app's windows close, and is
//! made again then.
//!
//! An update of DSA must not wait for Android to describe the apps again: the first app the
//! user opens after it, while Android is stopped, would run the previous window program. So
//! when the window manager starts (the installer starts it right after it replaced the window
//! host, and sign-in starts it before any shortcut can be used), every copy made from another
//! window host is made again from the installed one ([`refresh_all`]), with the name its note
//! records and the icons the copy itself holds (the guest's drawings, which the copy keeps as
//! its splash and title bar icons). Its path and name stay, so its shortcuts, pins and
//! AppUserModelID keep working. A copy that runs is left for its windows to close or the next
//! start. A copy the user starts before that (a shortcut clicked while the window manager is
//! still starting) hands over to the installed window host, which waits a moment for the copy
//! to end, makes it again, and runs it in its place ([`hand_over_if_outdated`]).
//!
//! The file's name follows the app's: Task Manager's Details tab shows programs by file name,
//! so a renamed app gets a program of its new name. Every shortcut to the app runs the program
//! by its path, so the rename is one step: the program of the new name is made, every
//! shortcut DSA made to the app (its Start menu shortcut, its desktop shortcuts and app
//! shortcuts) and every taskbar pin carrying the app's AppUserModelID is pointed at it, and
//! only then is the program of the old name removed. Nothing is left pointing at a file that
//! is gone. A program of the old name that still runs (an open window of the app) cannot be
//! removed; it stays until its windows close, while every shortcut runs the new one already.
//!
//! The app's name comes from the list of installed apps, which names an app as a launcher
//! does (by its launcher activity, which may differ from the application's own label, as the
//! Play Store's does). The description given before a window opens never renames a program the
//! list has described.
//!
//! The guest describes an app in two ways: before its window opens ([`ensure`]), with the
//! icon drawn large for the splash and the title bar's icon beside it, and in the list of
//! installed apps ([`ensure_installed`]), with the launcher icon at 256 pixels and the app's
//! version. The two drawings of one icon never have the same bytes, so a program made from the
//! first is kept while the list describes the same app at the same version; otherwise every
//! window and every list would make the program again in turn, and the copy in use would stay
//! as it was. An icon the guest could not draw never takes the place of one it drew.
//!
//! Explorer keeps the icon of a program by its file and index, so a program made again with
//! another icon under the same name would go on showing the old one in the Start menu and on
//! the taskbar, which take it from the app's shortcut. Explorer is told the file changed and to
//! read icons again. A window's own icon, which Alt+Tab shows, is read from the program when it
//! starts.

use dsa_host_core::hex::encode as hex;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use dsa_exe_resources::{
    dib_icon, icon_group, icon_image_side, names, png_icon, version_info, IconImage,
    VersionStrings, CAPTION_ICON_ID, ICON_GROUP_ID, LANG_EN_US, MAX_ICON_IMAGE_SIDE, RT_GROUP_ICON,
    RT_ICON, RT_RCDATA, RT_VERSION, SPLASH_ICON_ID, VERSION_ID,
};
use dsa_host_core::compositor::window_hosts::{is_valid_package, keeps_caption_icon};
use dsa_host_core::tasks::AppInfo;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{
    BeginUpdateResourceW, EndUpdateResourceW, FindResourceExW, LoadLibraryExW, LoadResource,
    LockResource, SizeofResource, UpdateResourceW, LOAD_LIBRARY_AS_DATAFILE,
};

use crate::start_menu::MenuEntry;

/// The installed app window host, beside the window manager.
pub const TEMPLATE_NAME: &str = "dsa-app-window.exe";

/// The most icon images a program is looked through for.
const MAX_ICON_IMAGES: u16 = 64;

/// The note in each app's folder that records what its program was made from.
pub const NOTE_NAME: &str = "made.json";

/// The file in each app's folder that whoever makes its program locks while it does.
pub const LOCK_NAME: &str = "made.lock";

/// The app's folder, held by one maker of its program at a time: from reading the note to
/// writing it again, so two makers never write the same files at once and the note always
/// describes the program beside it. The window manager makes an app's program when its window
/// opens and when the list of installed apps changes (an app just installed and opened at
/// once has both), on two threads; an outdated program the user starts is made again by the
/// installed window host in a process of its own; the service makes one for a prompt. A lock
/// on a file in the folder holds across all of them, and Windows lets it go when the process
/// that took it ends, however it ends.
struct FolderLock(fs::File);

impl FolderLock {
    /// Waits until no other maker holds the app's folder `folder`, which must exist, and holds
    /// it until dropped. The wait ends when the holder lets go; nothing is polled.
    fn take(folder: &Path) -> Result<FolderLock, String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{LockFileEx, LOCKFILE_EXCLUSIVE_LOCK};
        use windows_sys::Win32::System::IO::OVERLAPPED;
        let path = folder.join(LOCK_NAME);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| format!("could not open {}: {e}", path.display()))?;
        // SAFETY: plain data, zero is its documented initial state; the range starts at 0.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        // SAFETY: a file handle opened above for synchronous I/O, so the call returns once the
        // lock is held; one byte from the start, which may lie past the end of the file.
        let locked = unsafe {
            LockFileEx(
                file.as_raw_handle() as _,
                LOCKFILE_EXCLUSIVE_LOCK,
                0,
                1,
                0,
                &mut overlapped,
            )
        } != 0;
        if !locked {
            return Err(format!(
                "could not lock {}: {}",
                path.display(),
                io::Error::last_os_error()
            ));
        }
        Ok(FolderLock(file))
    }
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
        use windows_sys::Win32::System::IO::OVERLAPPED;
        // SAFETY: as in `take`.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        // SAFETY: the handle that holds the byte locked in `take`; closing the file after this
        // would let it go too.
        unsafe { UnlockFileEx(self.0.as_raw_handle() as _, 0, 1, 0, &mut overlapped) };
    }
}

/// Where the program at `program` is written before it takes the program's place:
/// `<name>.<process>.exe.new` beside it. The name is this process's own, so a copy another
/// process left behind, or that something still holds open (a virus scanner reading it),
/// never stands in the way of this one.
fn fresh_copy(program: &Path) -> PathBuf {
    let mut name = program
        .file_stem()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(format!(".{}.exe.new", std::process::id()));
    program.with_file_name(name)
}

/// The longest file name an app's program gets, in characters, before `.exe`. Paths in the
/// user's profile stay well under the classic 260-character limit with it.
const MAX_NAME: usize = 64;

/// The file name, without `.exe`, of the program named `label`: the label with what Windows
/// does not allow in a file name taken out. `package` stands in when nothing usable is left.
pub fn program_name(package: &str, label: &str) -> String {
    const DEVICES: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    let cleaned: String = label
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"/\\|?*".contains(*c))
        .collect();
    let mut name: String = cleaned.trim().chars().take(MAX_NAME).collect();
    // Windows drops trailing dots and spaces from a file name.
    name.truncate(name.trim_end_matches(['.', ' ']).len());
    let name = name.trim_start().to_string();
    if name.is_empty() {
        return package.to_string();
    }
    // A name whose part before the first dot is a device's (`CON`, `COM1`) opens the device.
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_uppercase();
    let numbered = stem.chars().count() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem
            .chars()
            .nth(3)
            .is_some_and(|c| c.is_ascii_digit() || "\u{b9}\u{b2}\u{b3}".contains(c));
    if DEVICES.contains(&stem.as_str()) || numbered {
        return format!("{name}_");
    }
    name
}

/// Where the program of `package` named `label` is, in its own folder in `apps_dir`: named
/// after `label`. When there is no program of that name but there is one of the name its note
/// records (the list of installed apps named the app otherwise, as the Play Store's launcher
/// label differs from its application label), that one.
pub fn program_path(apps_dir: &Path, package: &str, label: &str) -> PathBuf {
    let folder = apps_dir.join(package);
    let named = folder.join(format!("{}.exe", program_name(package, label)));
    if named.is_file() {
        return named;
    }
    read_note(&folder)
        .map(|made| folder.join(format!("{}.exe", program_name(package, &made.label))))
        .filter(|recorded| recorded.is_file())
        .unwrap_or(named)
}

/// What the note in the app's folder `folder` says its program was made from.
fn read_note(folder: &Path) -> Option<Made> {
    let text = fs::read_to_string(folder.join(NOTE_NAME)).ok()?;
    serde_json::from_str::<Made>(&text).ok()
}

/// The app's name as the program at `program` was last made with, from the note beside it.
/// `None` when there is no note.
pub fn program_label(program: &Path) -> Option<String> {
    read_note(program.parent()?)
        .map(|made| made.label)
        .filter(|label| !label.trim().is_empty())
}

/// Whether two paths name the same file, as Windows compares names: without regard to case.
fn same_file(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// The other programs in the folder of `keep`, the app's program: the ones of the app's older
/// names, which a shortcut may still run.
fn older_programs(keep: &Path) -> Vec<PathBuf> {
    let Some(entries) = keep.parent().and_then(|dir| fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            !same_file(path, keep)
                && path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        })
        .collect()
}

/// Removes what is left of the app's older programs: the ones under another name in its
/// folder, unfinished copies, and the program and note of the earlier layout, where every
/// app's program was `<package>.exe` directly in `apps_dir`. A program that still runs
/// cannot be removed; it is tried again the next time. Called with the app's folder held
/// ([`FolderLock`]), so no copy another maker is still writing is among the unfinished ones.
fn remove_old(apps_dir: &Path, package: &str, keep: &Path) {
    let _ = fs::remove_file(apps_dir.join(format!("{package}.exe")));
    let _ = fs::remove_file(apps_dir.join(format!("{package}.exe.new")));
    let _ = fs::remove_file(apps_dir.join(format!("{package}.json")));
    let Some(dir) = keep.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !same_file(&path, keep) && (name.ends_with(".exe") || name.ends_with(".exe.new")) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Points every shortcut to the app at its program `entry.program`, wherever DSA's shortcuts
/// and the taskbar's pins of the app are. Returns what went wrong, one sentence each.
pub type Follow<'a> = &'a dyn Fn(&MenuEntry) -> Vec<String>;

/// Leaves `program`, named `label`, as the only program of `package`: when programs of the
/// app's older names are beside it, every shortcut to the app is first pointed at `program`
/// (`follow`), and only then are they removed, with what is left of the earlier layout.
/// Returns why something is left, so it is tried again: a shortcut that could not be pointed
/// at the new program (the old one stays, so the shortcut still runs something), or an old
/// program that still runs.
fn settle(
    apps_dir: &Path,
    package: &str,
    program: &Path,
    label: &str,
    follow: Follow<'_>,
) -> Option<String> {
    if !older_programs(program).is_empty() {
        let problems = follow(&MenuEntry {
            package: package.to_string(),
            label: label.to_string(),
            program: program.to_path_buf(),
        });
        if !problems.is_empty() {
            return Some(format!(
                "{package}'s program of its old name stays until every shortcut to it runs {}: {}",
                program.display(),
                problems.join("; ")
            ));
        }
    }
    remove_old(apps_dir, package, program);
    let left = older_programs(program);
    if left.is_empty() {
        return None;
    }
    let names: Vec<String> = left.iter().map(|path| path.display().to_string()).collect();
    Some(format!(
        "{package}'s program of its old name ({}) is in use, so it is removed once its \
         windows close; every shortcut runs {} already",
        names.join(", "),
        program.display()
    ))
}

/// Where each app's window program goes: `%LOCALAPPDATA%\DSA\apps`.
pub fn default_apps_dir() -> Option<PathBuf> {
    crate::paths::UserRoot::current().map(|root| root.apps())
}

/// The installed app window host: beside this program.
pub fn default_template() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(|dir| dir.join(TEMPLATE_NAME))
}

/// What a copy was made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Made {
    /// The installed window host's size and modification time.
    template: String,
    label: String,
    /// SHA-256 of the icon, in hexadecimal; empty for none.
    icon: String,
    /// SHA-256 of the title bar's icon (an adaptive icon's foreground), in hexadecimal; empty
    /// for none. A note written before it was recorded reads as none.
    #[serde(default)]
    caption_icon: String,
    /// What the program was made from: [`FROM_WINDOW`] or [`FROM_INSTALLED`]. A note written
    /// before it was recorded reads as neither.
    #[serde(default)]
    source: String,
    /// The installed version (`<version code>-<last update time>`) of the app the program was
    /// last held against, from the list of installed apps; empty while none was.
    #[serde(default)]
    updated: String,
}

/// A program made from the description the guest gives before the app's window opens.
const FROM_WINDOW: &str = "window";

/// A program made from the guest's list of installed apps.
const FROM_INSTALLED: &str = "installed";

/// The installed version of `app` as a note records it; empty when the guest gave none.
fn installed_version(app: &AppInfo) -> String {
    if app.version_code == 0 && app.last_update_time_ms == 0 {
        return String::new();
    }
    format!("{}-{}", app.version_code, app.last_update_time_ms)
}

/// What becomes of a program when it is asked for again.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    /// The program stays as it is, and its note says this.
    Keep(Made),
    /// The program is made again, and its note says this.
    Make(Made),
}

/// Whether the program made as `current` has the name the list of installed apps gave the app,
/// which the window's description never changes.
fn named_by_the_list(current: &Made) -> bool {
    current.source == FROM_INSTALLED || !current.updated.is_empty()
}

/// What becomes of the program made as `current` (`None` when there is none) when it is asked
/// for as `wanted`.
fn plan(current: Option<&Made>, mut wanted: Made) -> Plan {
    let from_window = wanted.source == FROM_WINDOW;
    let Some(current) = current else {
        return Plan::Make(wanted);
    };
    if from_window {
        // The window's description says nothing of the installed version, so the version the
        // program was last held against stays.
        wanted.updated = current.updated.clone();
        // The list's name wins: it is the name a launcher shows, and the one the Start menu
        // shortcut has. The window's description names the app by its application label,
        // which may differ, and would rename the program at every window and every list.
        if named_by_the_list(current) {
            wanted.label = current.label.clone();
        }
    }
    // The same icon without the title bar's: the title bar's icon known for it stays.
    if keeps_caption_icon(
        wanted.icon.as_bytes(),
        wanted.caption_icon.as_bytes(),
        current.icon.as_bytes(),
        current.caption_icon.as_bytes(),
    ) {
        wanted.caption_icon = current.caption_icon.clone();
    }
    // Whether the program's icons stay, whatever else it is made again for (another window
    // host, another name): a program made again keeps them, carried over from the program.
    let same_icons = current.icon == wanted.icon && current.caption_icon == wanted.caption_icon;
    // An icon the guest could not draw this time never takes the place of one it drew.
    let undrawn = wanted.icon.is_empty() && !current.icon.is_empty();
    // The list draws the same icon smaller and without the title bar's icon. A program made
    // from the window's description of the app at the version listed, or before any version
    // was, already shows it.
    let listed_smaller = !from_window
        && current.source == FROM_WINDOW
        && !current.icon.is_empty()
        && (current.updated.is_empty() || current.updated == wanted.updated);
    let icons_stay = same_icons || undrawn || listed_smaller;
    let same_program = current.template == wanted.template && current.label == wanted.label;
    if !icons_stay {
        return Plan::Make(wanted);
    }
    let kept = Made {
        template: wanted.template,
        label: wanted.label,
        updated: wanted.updated,
        ..current.clone()
    };
    if same_program {
        Plan::Keep(kept)
    } else {
        Plan::Make(kept)
    }
}

/// What the installed window host at `template` is, as a note records it: its size and its
/// modification time. A copy whose note records another was made from another window host.
pub fn template_stamp(template: &Path) -> io::Result<String> {
    let meta = fs::metadata(template)?;
    let modified = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok(format!("{}-{modified}", meta.len()))
}

/// The name a copy carries: the app's own, else its package.
fn label_of(package: &str, app: Option<&AppInfo>) -> String {
    app.map(|app| app.label.trim())
        .filter(|label| !label.is_empty())
        .unwrap_or(package)
        .to_string()
}

/// Makes sure `apps_dir` holds the window program of `package`, made from `template` with the
/// app's name and icon (as the guest describes the app before its window opens) and named
/// after the app, and returns its path. An existing copy that is up to date is used as it is;
/// an outdated one of the same name that is running is used too, and the reason is returned
/// with it. When the app was renamed, every shortcut to it in the user's Start menu, on their
/// desktop and on their taskbar is pointed at the program of the new name before the old one
/// is removed.
pub fn ensure(
    template: &Path,
    apps_dir: &Path,
    package: &str,
    app: Option<&AppInfo>,
) -> Result<(PathBuf, Option<String>), String> {
    ensure_following(
        template,
        apps_dir,
        package,
        app,
        &crate::start_menu::follow_for_user,
    )
}

/// [`ensure`], with the shortcuts to a renamed app pointed at its new program by `follow`.
pub fn ensure_following(
    template: &Path,
    apps_dir: &Path,
    package: &str,
    app: Option<&AppInfo>,
    follow: Follow<'_>,
) -> Result<(PathBuf, Option<String>), String> {
    make(template, apps_dir, package, app, FROM_WINDOW, follow)
        .map(|ensured| (ensured.program, ensured.left))
}

/// [`ensure`] for an app as the guest's list of installed apps describes it, for its Start
/// menu shortcut. A program made from the window's description of the same app at the same
/// version is kept: it shows the same icon, drawn larger, with the title bar's icon beside it.
pub fn ensure_installed(
    template: &Path,
    apps_dir: &Path,
    app: &AppInfo,
) -> Result<(PathBuf, Option<String>), String> {
    ensure_installed_following(template, apps_dir, app, &crate::start_menu::follow_for_user)
}

/// [`ensure_installed`], with the shortcuts to a renamed app pointed at its new program by
/// `follow`.
pub fn ensure_installed_following(
    template: &Path,
    apps_dir: &Path,
    app: &AppInfo,
    follow: Follow<'_>,
) -> Result<(PathBuf, Option<String>), String> {
    make(
        template,
        apps_dir,
        &app.package_name,
        Some(app),
        FROM_INSTALLED,
        follow,
    )
    .map(|ensured| (ensured.program, ensured.left))
}

/// What [`make`] left in place.
struct Ensured {
    /// The app's program.
    program: PathBuf,
    /// Why something is left to do, in a sentence.
    left: Option<String>,
    /// Whether the program shows the icons it was asked for (or richer ones of the same icon):
    /// false when it runs, or its file is held, and could not be made again with them.
    shows_app_icon: bool,
}

/// The icon that goes into a program whose note records `recorded`: the description's
/// `wanted` (whose digest is `wanted_digest`) when it is that one, else the one recorded,
/// carried over from the app's earlier program `earlier` (its resource `id`), which holds the
/// guest's drawing. `None` when the note records none, or the earlier program does not hold it.
fn icon_for<'a>(
    wanted: Option<&'a [u8]>,
    wanted_digest: &str,
    recorded: &str,
    earlier: Option<&Path>,
    id: u16,
) -> Option<std::borrow::Cow<'a, [u8]>> {
    if recorded.is_empty() {
        return None;
    }
    if recorded == wanted_digest {
        return wanted.map(std::borrow::Cow::Borrowed);
    }
    earlier
        .and_then(|program| carried_icon(program, id, recorded).ok().flatten())
        .map(std::borrow::Cow::Owned)
}

fn make(
    template: &Path,
    apps_dir: &Path,
    package: &str,
    app: Option<&AppInfo>,
    source: &str,
    follow: Follow<'_>,
) -> Result<Ensured, String> {
    if !is_valid_package(package) {
        return Err(format!("{package:?} is not an Android package name"));
    }
    let folder = apps_dir.join(package);
    fs::create_dir_all(&folder)
        .map_err(|e| format!("could not create {}: {e}", folder.display()))?;
    // Whatever else makes this app's program now (the list of installed apps while its window
    // opens, or the installed window host after an update) finishes first, and what it made
    // is read from its note.
    let _held = FolderLock::take(&folder)?;
    let note = folder.join(NOTE_NAME);
    let current = read_note(&folder);
    // The window's description never renames a program the list named, so the program it
    // asks for is the one of the list's name.
    let label = match current.as_ref() {
        Some(current) if source == FROM_WINDOW && named_by_the_list(current) => {
            current.label.clone()
        }
        _ => label_of(package, app),
    };
    let target = folder.join(format!("{}.exe", program_name(package, &label)));
    let icon = app
        .map(|app| app.icon_png.as_slice())
        .filter(|png| png_icon(png).is_some());
    // The title bar's icon goes in only beside the app's own: it never stands alone.
    let caption_icon = app
        .map(|app| app.caption_icon_png.as_slice())
        .filter(|png| icon.is_some() && crate::compositor::widgets::png::size(png).is_some());
    let made = Made {
        template: template_stamp(template)
            .map_err(|e| format!("the app window host {}: {e}", template.display()))?,
        label,
        icon: icon
            .map(|png| hex(&Sha256::digest(png)))
            .unwrap_or_default(),
        caption_icon: caption_icon
            .map(|png| hex(&Sha256::digest(png)))
            .unwrap_or_default(),
        source: source.to_string(),
        updated: match (app, current.as_ref()) {
            (Some(app), _) if source == FROM_INSTALLED => installed_version(app),
            // The window's description says nothing of the installed version, so a program it
            // makes again keeps the one the list gave, and with it the list's name.
            (_, Some(current)) => current.updated.clone(),
            _ => String::new(),
        },
    };
    let existed = target.exists();
    // The program the note describes, under the name it records, which a rename changes. Its
    // icons are carried over when it is made again with them.
    let earlier = current
        .as_ref()
        .map(|current| folder.join(format!("{}.exe", program_name(package, &current.label))))
        .filter(|program| program.is_file());
    let (wanted_icon, wanted_caption_icon) = (made.icon.clone(), made.caption_icon.clone());
    let mut made = match plan(current.as_ref().filter(|_| earlier.is_some()), made) {
        Plan::Keep(kept) => {
            if current.as_ref() != Some(&kept) {
                let _ = fs::write(&note, serde_json::to_string(&kept).unwrap_or_default());
            }
            let left = settle(apps_dir, package, &target, &kept.label, follow);
            return Ok(Ensured {
                program: target,
                left,
                shows_app_icon: true,
            });
        }
        Plan::Make(made) => made,
    };
    let earlier = earlier.as_deref();
    let mut carried = icon_for(icon, &wanted_icon, &made.icon, earlier, SPLASH_ICON_ID);
    let mut carried_caption = icon_for(
        caption_icon,
        &wanted_caption_icon,
        &made.caption_icon,
        earlier,
        CAPTION_ICON_ID,
    );
    if carried.is_none() && !made.icon.is_empty() {
        // The earlier program holds no drawing its note records: the description's icons go
        // in, as when there was no earlier program.
        made.icon = wanted_icon;
        made.caption_icon = wanted_caption_icon;
        carried = icon.map(std::borrow::Cow::Borrowed);
        carried_caption = caption_icon.map(std::borrow::Cow::Borrowed);
    } else if carried_caption.is_none() && !made.caption_icon.is_empty() {
        made.caption_icon = wanted_caption_icon;
        carried_caption = caption_icon.map(std::borrow::Cow::Borrowed);
    }
    let (icon, caption_icon) = (carried.as_deref(), carried_caption.as_deref());
    let fresh = fresh_copy(&target);
    fs::copy(template, &fresh).map_err(|e| {
        format!(
            "could not copy {} to {}: {e}",
            template.display(),
            fresh.display()
        )
    })?;
    if let Err(why) = write_resources(&fresh, package, &made.label, icon, caption_icon) {
        let _ = fs::remove_file(&fresh);
        return Err(why);
    }
    match fs::rename(&fresh, &target) {
        Ok(()) => {
            let text = serde_json::to_string(&made).unwrap_or_default();
            let _ = fs::write(&note, text);
            if existed && current.is_none_or(|current| current.icon != made.icon) {
                tell_explorer_the_icon_changed(&target);
            }
            // The program of the new name is in place: the shortcuts follow it, then the
            // program of the old name goes.
            let left = settle(apps_dir, package, &target, &made.label, follow);
            Ok(Ensured {
                program: target,
                left,
                shows_app_icon: true,
            })
        }
        Err(e) if target.exists() => {
            let _ = fs::remove_file(&fresh);
            Ok(Ensured {
                program: target,
                left: Some(format!(
                    "{package}'s window program is in use, so it keeps its old name and icon \
                     until its windows close ({e})"
                )),
                shows_app_icon: false,
            })
        }
        Err(e) => {
            let _ = fs::remove_file(&fresh);
            Err(format!(
                "could not put {package}'s window program in place: {e}"
            ))
        }
    }
}

/// Tells Explorer that the program at `path` was made again with another icon, so the Start
/// menu and the taskbar read it again rather than show the one Explorer keeps for the file's
/// name and index.
fn tell_explorer_the_icon_changed(path: &Path) {
    use windows_sys::Win32::UI::Shell::{
        SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNE_UPDATEITEM, SHCNF_IDLIST, SHCNF_PATHW,
    };
    let path = wide(&path.to_string_lossy());
    // SAFETY: a NUL-terminated path that outlives the call, and an event with no items.
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEITEM as i32,
            SHCNF_PATHW,
            path.as_ptr().cast(),
            std::ptr::null(),
        );
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// How many icon images the program at `path` has, numbered from 1.
fn icon_images(path: &Path) -> u16 {
    let path_w = wide(&path.to_string_lossy());
    // SAFETY: loaded as data only, never run; freed below.
    let module = unsafe {
        LoadLibraryExW(
            path_w.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_AS_DATAFILE,
        )
    };
    if module.is_null() {
        return 0;
    }
    let mut count = 0;
    while count < MAX_ICON_IMAGES {
        // SAFETY: integer resource IDs, in a module loaded above.
        let found = unsafe {
            FindResourceExW(
                module,
                RT_ICON as usize as *const u16,
                (count + 1) as usize as *const u16,
                0,
            )
        };
        if found.is_null() {
            break;
        }
        count += 1;
    }
    // SAFETY: the module loaded above.
    unsafe { FreeLibrary(module) };
    count
}

/// The program's icon image from the app's icon `png`. A PNG an icon image holds (256 pixels
/// or less) goes in as it is. A larger one, which the guest draws so the splash is never
/// scaled up, is scaled down to 256 pixels and goes in as a bitmap, because Windows reads a
/// PNG icon image only up to 256 pixels; when it cannot be scaled, it goes in as it is.
fn icon_image(png: &[u8]) -> Option<IconImage> {
    let image = png_icon(png)?;
    let (width, height) = crate::compositor::widgets::png::size(png)?;
    if width <= MAX_ICON_IMAGE_SIDE && height <= MAX_ICON_IMAGE_SIDE {
        return Some(image);
    }
    let side = icon_image_side(width.max(height));
    let scaled = crate::compositor::widgets::png::with_com(|| {
        let decoder = crate::compositor::widgets::png::Decoder::new().ok()?;
        decoder.decode_straight(png, side, side).ok()
    });
    scaled
        .and_then(|pixels| dib_icon(&pixels, side))
        .or(Some(image))
}

/// Rewrites the version information and icon of the program at `path`, and puts the title
/// bar's icon (`caption_icon`, an adaptive icon's foreground layer) beside it when the app has
/// one. The taskbar and the Start menu show the program's icon, plate and all; only the
/// window's title bar shows the foreground.
fn write_resources(
    path: &Path,
    package: &str,
    label: &str,
    icon: Option<&[u8]>,
    caption_icon: Option<&[u8]>,
) -> Result<(), String> {
    let version = crate::VERSION.to_string();
    let strings = VersionStrings {
        description: label.to_string(),
        product: names::PRODUCT.to_string(),
        company: names::COMPANY.to_string(),
        internal_name: package.to_string(),
        version,
    };
    let images = icon_images(path);
    let path_w = wide(&path.to_string_lossy());
    // SAFETY: a NUL-terminated path; the handle is ended below on every path.
    let update = unsafe { BeginUpdateResourceW(path_w.as_ptr(), 0) };
    if update.is_null() {
        return Err(format!(
            "could not open {} to name it: {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }
    let put = |kind: u16, id: u16, language: u16, data: Option<&[u8]>| -> bool {
        let (pointer, length) = match data {
            Some(data) => (data.as_ptr() as *const std::ffi::c_void, data.len() as u32),
            None => (std::ptr::null(), 0),
        };
        // SAFETY: the type and name are integer resource IDs; the data outlives the call.
        unsafe {
            UpdateResourceW(
                update,
                kind as usize as *const u16,
                id as usize as *const u16,
                language,
                pointer,
                length,
            ) != 0
        }
    };
    let mut ok = put(
        RT_VERSION,
        VERSION_ID,
        LANG_EN_US,
        Some(&version_info(&strings, LANG_EN_US)),
    );
    // The installed window host has only an English name, which this replaces; the app's
    // own name already comes in the language Android shows.
    if let Some(image) = icon.and_then(icon_image) {
        ok &= put(RT_ICON, 1, 0, Some(&image.data));
        // Only the app's image stays, so no size of the window host's own icon shows.
        for id in 2..=images {
            ok &= put(RT_ICON, id, 0, None);
        }
        ok &= put(
            RT_GROUP_ICON,
            ICON_GROUP_ID,
            0,
            Some(&icon_group(&[image], 1)),
        );
    }
    // The icon as the guest drew it, which the window's splash is drawn from at the size it
    // has on the window's monitor.
    if let Some(png) = icon {
        ok &= put(RT_RCDATA, SPLASH_ICON_ID, 0, Some(png));
    }
    if let Some(png) = caption_icon {
        ok &= put(RT_RCDATA, CAPTION_ICON_ID, 0, Some(png));
    }
    let error = io::Error::last_os_error();
    // SAFETY: ends the update begun above; discards it when something failed.
    let written = unsafe { EndUpdateResourceW(update, if ok { 0 } else { 1 }) } != 0;
    if !ok {
        return Err(format!(
            "could not write {package}'s name and icon into {}: {error}",
            path.display()
        ));
    }
    if !written {
        return Err(format!(
            "could not save {package}'s name and icon into {}: {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// The bytes of the language-neutral resource `id` of type `kind` in the program at `path`,
/// read as data; `None` when it has none.
fn resource_bytes(path: &Path, kind: u16, id: u16) -> Option<Vec<u8>> {
    let path_w = wide(&path.to_string_lossy());
    // SAFETY: loaded as data only, never run; freed below.
    let module = unsafe {
        LoadLibraryExW(
            path_w.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_AS_DATAFILE,
        )
    };
    if module.is_null() {
        return None;
    }
    // SAFETY: integer resource IDs, in a module loaded above.
    let found = unsafe {
        FindResourceExW(
            module,
            kind as usize as *const u16,
            id as usize as *const u16,
            0,
        )
    };
    let bytes = if found.is_null() {
        None
    } else {
        // SAFETY: a resource found above in the module, which stays loaded while it is copied.
        unsafe {
            let loaded = LoadResource(module, found);
            let size = SizeofResource(module, found) as usize;
            let data = LockResource(loaded) as *const u8;
            (!data.is_null() && size > 0).then(|| std::slice::from_raw_parts(data, size).to_vec())
        }
    };
    // SAFETY: the module loaded above.
    unsafe { FreeLibrary(module) };
    bytes
}

/// The icon the note recorded as `recorded` (its SHA-256), from the program's own resource
/// `id`, where the program keeps the guest's drawing it was made from. `Ok(None)` when the
/// note records none; an error when the program does not hold the one recorded.
fn carried_icon(program: &Path, id: u16, recorded: &str) -> Result<Option<Vec<u8>>, ()> {
    if recorded.is_empty() {
        return Ok(None);
    }
    match resource_bytes(program, RT_RCDATA, id) {
        Some(png) if hex(&Sha256::digest(&png)) == recorded => Ok(Some(png)),
        _ => Err(()),
    }
}

/// What became of an app's program that was looked at against the installed window host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refresh {
    /// It was made from the installed window host already.
    Current,
    /// It was made again from the installed window host, with its name and icons.
    Remade,
    /// It was made from another window host and runs, so it cannot be replaced; it is made
    /// again when its windows close or at the next start. Why, in a sentence.
    Running(String),
}

/// Makes the program at `program`, an app's copy of an earlier window host, again from the
/// installed one at `template`, without the guest: the name comes from its note, and the
/// icons (the launcher icon and the title bar's) from the copy itself, which holds the
/// guest's drawings as its splash and title bar icons. The note keeps everything it said but
/// the window host. The path stays, so the app's shortcuts, pins and AppUserModelID keep
/// working. Nothing happens to a program made from the installed window host already.
///
/// An error when it is not an app's program, or holds no icon its note records: making it
/// from the window host would lose the icon, so it is left for the guest's description.
pub fn refresh(template: &Path, program: &Path) -> Result<Refresh, String> {
    let folder = program
        .parent()
        .ok_or_else(|| format!("{} is in no app's folder", program.display()))?;
    let package = folder
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| is_valid_package(name))
        .ok_or_else(|| format!("{} is not in an Android app's folder", program.display()))?
        .to_string();
    // The window manager may be making the same program for a window that opens now. A
    // folder that is not there has no note, which is said below.
    let _held = if folder.is_dir() {
        Some(FolderLock::take(folder)?)
    } else {
        None
    };
    let current = read_note(folder).ok_or_else(|| {
        format!("{package}'s window program has no note of what it was made from")
    })?;
    let stamp = template_stamp(template)
        .map_err(|e| format!("the app window host {}: {e}", template.display()))?;
    if current.template == stamp {
        return Ok(Refresh::Current);
    }
    let named = folder.join(format!("{}.exe", program_name(&package, &current.label)));
    if !same_file(program, &named) {
        return Err(format!(
            "{} is not the program its note names ({}); it is left for the guest's \
             description of {package}",
            program.display(),
            named.display()
        ));
    }
    if !program.is_file() {
        return Err(format!(
            "{package}'s window program {} is missing",
            program.display()
        ));
    }
    let lost = |which: &str| {
        format!(
            "{package}'s window program holds no {which} to carry over, so it is made again \
             once Android describes the app"
        )
    };
    let icon = carried_icon(program, SPLASH_ICON_ID, &current.icon).map_err(|()| lost("icon"))?;
    let caption_icon = carried_icon(program, CAPTION_ICON_ID, &current.caption_icon)
        .map_err(|()| lost("title bar icon"))?;
    let fresh = fresh_copy(program);
    fs::copy(template, &fresh).map_err(|e| {
        format!(
            "could not copy {} to {}: {e}",
            template.display(),
            fresh.display()
        )
    })?;
    if let Err(why) = write_resources(
        &fresh,
        &package,
        &current.label,
        icon.as_deref(),
        caption_icon.as_deref(),
    ) {
        let _ = fs::remove_file(&fresh);
        return Err(why);
    }
    match fs::rename(&fresh, program) {
        Ok(()) => {
            let made = Made {
                template: stamp,
                ..current
            };
            let _ = fs::write(
                folder.join(NOTE_NAME),
                serde_json::to_string(&made).unwrap_or_default(),
            );
            Ok(Refresh::Remade)
        }
        Err(e) if program.exists() => {
            let _ = fs::remove_file(&fresh);
            Ok(Refresh::Running(format!(
                "{package}'s window program is in use ({e})"
            )))
        }
        Err(e) => {
            let _ = fs::remove_file(&fresh);
            Err(format!(
                "could not put {package}'s window program in place: {e}"
            ))
        }
    }
}

/// What [`refresh_all`] did with each app's program.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshReport {
    /// How many programs were made from the installed window host already.
    pub current: usize,
    /// The packages whose program was made again.
    pub remade: Vec<String>,
    /// The packages whose program runs, so it waits for its windows to close.
    pub running: Vec<String>,
    /// The packages whose program could not be made again, with why.
    pub failed: Vec<(String, String)>,
}

impl RefreshReport {
    /// The one line the window manager logs at its start.
    pub fn summary(&self) -> String {
        let mut line = format!(
            "app window programs at start: {} made again from the installed window host, {} \
             current, {} kept because they run",
            self.remade.len(),
            self.current,
            self.running.len()
        );
        if !self.running.is_empty() {
            line.push_str(&format!(
                " ({}; made again when their windows close or at the next start)",
                self.running.join(", ")
            ));
        }
        line.push_str(&format!(", {} failed", self.failed.len()));
        if !self.failed.is_empty() {
            let reasons: Vec<String> = self
                .failed
                .iter()
                .map(|(package, why)| format!("{package}: {why}"))
                .collect();
            line.push_str(&format!(" ({})", reasons.join("; ")));
        }
        line
    }
}

/// Makes every app's program in `apps_dir` that was made from another window host again from
/// the installed one at `template` ([`refresh`]), without waiting for Android to describe the
/// apps. The window manager does this when it starts, which the installer does right after it
/// replaced the window host, so the first app opened after an update runs the new program.
/// An error only when the installed window host cannot be read.
pub fn refresh_all(template: &Path, apps_dir: &Path) -> Result<RefreshReport, String> {
    template_stamp(template)
        .map_err(|e| format!("the app window host {}: {e}", template.display()))?;
    let mut report = RefreshReport::default();
    let Ok(entries) = fs::read_dir(apps_dir) else {
        return Ok(report);
    };
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();
    for folder in folders {
        let Some(package) = folder
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| is_valid_package(name))
            .map(str::to_string)
        else {
            continue;
        };
        let Some(note) = read_note(&folder) else {
            continue;
        };
        let program = folder.join(format!("{}.exe", program_name(&package, &note.label)));
        if !program.is_file() {
            continue;
        }
        match refresh(template, &program) {
            Ok(Refresh::Current) => report.current += 1,
            Ok(Refresh::Remade) => report.remade.push(package),
            Ok(Refresh::Running(_)) => report.running.push(package),
            Err(why) => report.failed.push((package, why)),
        }
    }
    Ok(report)
}

/// The argument that has the installed window host make an app's program again and run it in
/// place of the copy that handed over: `--refresh-app-program <pid> <program> <arguments>`.
pub const REFRESH_ARGUMENT: &str = "--refresh-app-program";

/// The argument an app's program is run with once it was handed over, so it never hands over
/// again.
pub const REFRESHED_ARGUMENT: &str = "--refreshed";

/// The longest a launch of an outdated program waits for it to be made again.
pub const HAND_OVER_WAIT: Duration = Duration::from_secs(2);

/// The most handles one Windows wait takes (`MAXIMUM_WAIT_OBJECTS`).
const MAX_WAIT_OBJECTS: usize = 64;

/// The installed window host, beside the installed window manager, for the app's program at
/// `program`; `None` when DSA is not installed.
pub fn installed_template(program: &Path) -> Option<PathBuf> {
    crate::app_window::launch::window_manager_path(Some(program))
        .and_then(|window_manager| window_manager.parent().map(|dir| dir.join(TEMPLATE_NAME)))
        .filter(|path| path.is_file())
}

/// Whether the app's program at `program` was made from another window host than the one at
/// `template`. False when it is not an app's program (it has no note) or is the window host.
pub fn is_outdated(template: &Path, program: &Path) -> bool {
    if same_file(template, program) {
        return false;
    }
    let Some(note) = program.parent().and_then(read_note) else {
        return false;
    };
    template_stamp(template).is_ok_and(|stamp| stamp != note.template)
}

/// Waits for `wait_for_parent` (the copy that handed over ending), then makes the program at
/// `program` again from `template` ([`refresh`]).
///
/// The copy that handed over has let go of its program once it has ended: Windows signals a
/// process only after it has unmapped its image and closed its handles. A program still held
/// after that is held by another copy that runs it (another window of the app), whose end is
/// what lets it go, so that end is waited for, until `deadline`, and the program is tried
/// again. A program held by anything else (a process that only has it open) gives no notice
/// when it is let go, so it is left as it is at once, as is one still held at `deadline`:
/// [`Refresh::Running`]. It is made again when its windows close or at the next start.
pub fn refresh_waiting(
    template: &Path,
    program: &Path,
    deadline: Instant,
    wait_for_parent: impl FnOnce(),
) -> Result<Refresh, String> {
    wait_for_parent();
    loop {
        match refresh(template, program) {
            Ok(Refresh::Running(why)) => {
                if !wait_for_a_running_copy_to_end(&running_copies(program), deadline) {
                    return Ok(Refresh::Running(why));
                }
            }
            other => return other,
        }
    }
}

/// The processes other than this one that run the program at `program` now, each opened only
/// to be waited on. A process that has ended already, though something still holds its
/// handle, is not one: waiting on it would end at once, and it holds no file.
fn running_copies(program: &Path) -> Vec<crate::pipe::OwnedHandle> {
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };
    let (Some(name), Ok(program)) = (program.file_name(), fs::canonicalize(program)) else {
        return Vec::new();
    };
    let name = name.to_string_lossy();
    // SAFETY: a snapshot of the processes, closed by OwnedHandle.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let snapshot = crate::pipe::OwnedHandle(snapshot);
    // SAFETY: PROCESSENTRY32W is plain data; dwSize says which version it is.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut copies = Vec::new();
    // SAFETY: a valid snapshot and an entry whose size is set.
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while more {
        let exe_len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let exe = String::from_utf16_lossy(&entry.szExeFile[..exe_len]);
        if entry.th32ProcessID != std::process::id() && exe.eq_ignore_ascii_case(&name) {
            // SAFETY: opened to read its image's name and to wait on it, closed by OwnedHandle.
            let process = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    entry.th32ProcessID,
                )
            };
            if !process.is_null() {
                let process = crate::pipe::OwnedHandle(process);
                let mut image = vec![0u16; 32 * 1024];
                let mut len = image.len() as u32;
                // SAFETY: a buffer of `len` characters and a handle with query access.
                let named = unsafe {
                    QueryFullProcessImageNameW(
                        process.0,
                        PROCESS_NAME_WIN32,
                        image.as_mut_ptr(),
                        &mut len,
                    )
                } != 0;
                // SAFETY: a handle with synchronize access; a zero wait only reads its state.
                let runs = unsafe { WaitForSingleObject(process.0, 0) } == WAIT_TIMEOUT;
                let image = PathBuf::from(String::from_utf16_lossy(&image[..len as usize]));
                if named && runs && fs::canonicalize(&image).is_ok_and(|image| image == program) {
                    copies.push(process);
                }
            }
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    copies
}

/// Waits until one of `copies` ends, or `deadline`. True when one ended, so what it held is
/// free now; false when there is none, or `deadline` came first. Only the first
/// [`MAX_WAIT_OBJECTS`] are waited on: more copies of one program than that never run.
fn wait_for_a_running_copy_to_end(copies: &[crate::pipe::OwnedHandle], deadline: Instant) -> bool {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::WaitForMultipleObjects;
    let handles: Vec<HANDLE> = copies
        .iter()
        .take(MAX_WAIT_OBJECTS)
        .map(|copy| copy.0)
        .collect();
    if handles.is_empty() {
        return false;
    }
    let woke = crate::stop_event::wait_until_deadline(Some(deadline), |millis| {
        // SAFETY: valid process handles that outlive the wait.
        unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, millis) }
    });
    // WAIT_OBJECT_0 (0) plus the index of the one that ended; a timeout or a failure is past
    // the list.
    (woke as usize) < handles.len()
}

/// Lets the program this process runs next take the foreground, as the user's click gave this
/// one the right to.
fn allow_foreground() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
    // SAFETY: no pointers; it fails harmlessly when this process may not give the right.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

/// In an app's program the user started (from a shortcut, a pin or Windows search) with
/// `args`: when it was made from another window host than the installed one, which happens
/// only when it was started before the window manager made it again after an update, runs
/// the installed window host to make it again and run it in its place ([`run_hand_over`]).
/// `Some(Ok)` when it handed over, so this process ends at once and shows nothing; `None`
/// when it is up to date or was handed over already; `Some(Err)` when the window host could
/// not be run, and this one goes on as it is.
pub fn hand_over_if_outdated(program: &Path, args: &[String]) -> Option<Result<(), String>> {
    if args.iter().any(|arg| arg == REFRESHED_ARGUMENT) {
        return None;
    }
    let template = installed_template(program)?;
    if !is_outdated(&template, program) {
        return None;
    }
    allow_foreground();
    let spawned = std::process::Command::new(&template)
        .arg(REFRESH_ARGUMENT)
        .arg(std::process::id().to_string())
        .arg(program)
        .args(args)
        .spawn();
    Some(
        spawned
            .map(drop)
            .map_err(|e| format!("could not run {}: {e}", template.display())),
    )
}

/// Waits until the process `pid` ends, or `deadline`.
fn wait_for_exit(pid: u32, deadline: Instant) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };
    // SAFETY: a handle that may only be waited on, closed below.
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        return;
    }
    crate::stop_event::wait_until_deadline(Some(deadline), |millis| {
        // SAFETY: the handle opened above, closed below.
        unsafe { WaitForSingleObject(process, millis) }
    });
    // SAFETY: the handle opened above.
    unsafe { CloseHandle(process) };
}

/// In the installed window host at `template`, when `args` are [`REFRESH_ARGUMENT`]'s: waits
/// for the copy that handed over to end, makes it again ([`refresh_waiting`], at most
/// [`HAND_OVER_WAIT`]), and runs it with the arguments it was started with. It runs even when
/// it could not be made again, so the user's click always opens the app. Returns the exit
/// code; `None` when `args` ask for something else.
pub fn run_hand_over(args: &[String], template: &Path, note: &dyn Fn(&str)) -> Option<u8> {
    if args.first().map(String::as_str) != Some(REFRESH_ARGUMENT) {
        return None;
    }
    let (Some(pid), Some(program)) = (
        args.get(1).and_then(|pid| pid.parse::<u32>().ok()),
        args.get(2).map(PathBuf::from),
    ) else {
        note(&format!(
            "{REFRESH_ARGUMENT} needs the process and the program to make again"
        ));
        return Some(2);
    };
    // Only an app's program in the user's own apps folder is made again and run, and only by
    // the installed window host, never by another app's program.
    let in_apps = |path: &Path| {
        path.parent()
            .and_then(Path::parent)
            .zip(default_apps_dir())
            .is_some_and(|(dir, apps)| same_file(dir, &apps))
    };
    if in_apps(template) {
        note(&format!(
            "{REFRESH_ARGUMENT} is for the installed window host, not {}",
            template.display()
        ));
        return Some(2);
    }
    if !in_apps(&program) {
        note(&format!(
            "{} is not an app's window program; it is not run",
            program.display()
        ));
        return Some(2);
    }
    let rest = &args[3.min(args.len())..];
    let deadline = Instant::now() + HAND_OVER_WAIT;
    match refresh_waiting(template, &program, deadline, || {
        wait_for_exit(pid, deadline)
    }) {
        Ok(Refresh::Remade) => note(&format!(
            "{} was made from an earlier window host; made again before it runs",
            program.display()
        )),
        Ok(Refresh::Current) => {}
        Ok(Refresh::Running(why)) => note(&format!(
            "{} runs as it is, from an earlier window host: {why}",
            program.display()
        )),
        Err(why) => note(&format!(
            "{} runs as it is, from an earlier window host: {why}",
            program.display()
        )),
    }
    allow_foreground();
    match std::process::Command::new(&program)
        .args(rest)
        .arg(REFRESHED_ARGUMENT)
        .spawn()
    {
        Ok(_) => Some(0),
        Err(e) => {
            note(&format!("could not run {}: {e}", program.display()));
            Some(1)
        }
    }
}

/// Starts each app's window program: makes the app's copy of the window host when it is
/// missing or outdated, then runs it.
pub struct ProgramLauncher {
    pub template: PathBuf,
    pub apps_dir: PathBuf,
    pub logger: Option<std::sync::Arc<crate::compositor::log::CompositorLogger>>,
    /// The apps whose program's connection ended while its process, which holds its file,
    /// still ran, with the name and icon it is made again with once the process has ended.
    waiting: std::collections::BTreeMap<String, AppInfo>,
}

impl ProgramLauncher {
    pub fn new(
        template: PathBuf,
        apps_dir: PathBuf,
        logger: Option<std::sync::Arc<crate::compositor::log::CompositorLogger>>,
    ) -> ProgramLauncher {
        ProgramLauncher {
            template,
            apps_dir,
            logger,
            waiting: std::collections::BTreeMap::new(),
        }
    }

    /// Makes the program of `app` again if it is outdated. True when nothing is left to do:
    /// it is up to date, or it cannot be made at all.
    fn remake(&self, app: &AppInfo) -> bool {
        match ensure(&self.template, &self.apps_dir, &app.package_name, Some(app)) {
            Ok((_, None)) => true,
            Ok((_, Some(_))) => false,
            Err(why) => {
                crate::compositor::log::note(self.logger.as_deref(), &why);
                true
            }
        }
    }
}

impl crate::compositor::hosts::HostLauncher for ProgramLauncher {
    fn start(&mut self, package: &str, app: Option<&AppInfo>) -> Result<(), String> {
        self.start_showing(package, app).map(drop)
    }

    fn start_showing(
        &mut self,
        package: &str,
        app: Option<&AppInfo>,
    ) -> Result<crate::compositor::hosts::ProgramIcon, String> {
        use crate::compositor::hosts::ProgramIcon;
        self.waiting.remove(package);
        let ensured = make(
            &self.template,
            &self.apps_dir,
            package,
            app,
            FROM_WINDOW,
            &crate::start_menu::follow_for_user,
        )?;
        if let Some(note) = &ensured.left {
            crate::compositor::log::note(self.logger.as_deref(), note);
        }
        spawn(&ensured.program, package)?;
        Ok(if ensured.shows_app_icon {
            ProgramIcon::AsGiven
        } else {
            ProgramIcon::Older
        })
    }

    fn ended(&mut self, package: &str, app: Option<&AppInfo>) {
        let Some(app) = app.filter(|app| app.package_name == package) else {
            return;
        };
        if !self.remake(app) {
            self.waiting.insert(package.to_string(), app.clone());
        }
    }

    fn exited(&mut self, package: &str) {
        // Once: its process no longer holds the file. A file something else still holds is
        // made again when the app's window program next starts, which makes it first.
        if let Some(app) = self.waiting.remove(package) {
            self.remake(&app);
        }
    }
}

/// Runs `program` as the window host of `package` the window manager started.
fn spawn(program: &Path, package: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{CreateProcessW, PROCESS_INFORMATION};
    let application = wide(&program.to_string_lossy());
    // The package is named too, though the program's folder names it, so the window host
    // never has to tell it from the file's place.
    let mut command_line = wide(&format!(
        "\"{}\" {} {} {package}",
        program.display(),
        crate::app_window::STARTED_BY_WINDOW_MANAGER,
        crate::app_window::PACKAGE_ARGUMENT
    ));
    // Started by the window manager, not by the user, so the pointer does not turn busy while
    // it starts: the task's window shows once it is ready.
    let startup = crate::background_process::startup_info();
    // SAFETY: a plain structure, zero is its documented initial state.
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: NUL-terminated strings; the command line buffer is writable, as the call needs.
    let created = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process,
        )
    };
    if created == 0 {
        return Err(format!(
            "could not run {}: {}",
            program.display(),
            io::Error::last_os_error()
        ));
    }
    // The window host connects by itself; nothing waits on the process.
    // SAFETY: handles CreateProcessW returned, closed once.
    unsafe {
        CloseHandle(process.hProcess);
        CloseHandle(process.hThread);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(source: &str, icon: &str, caption_icon: &str, updated: &str) -> Made {
        Made {
            template: "template".into(),
            label: "Google Play Store".into(),
            icon: icon.into(),
            caption_icon: caption_icon.into(),
            source: source.into(),
            updated: updated.into(),
        }
    }

    #[test]
    fn fr7_the_installed_list_keeps_the_program_its_window_made_at_the_same_version() {
        // The window's description draws the icon at 512 pixels with the title bar's icon;
        // the list draws it at 256 without. They are the same icon, so the program stays.
        let window = made(FROM_WINDOW, "large", "caption", "85073430-1");
        let listed = made(FROM_INSTALLED, "small", "", "85073430-1");
        assert_eq!(plan(Some(&window), listed), Plan::Keep(window.clone()));
        // A program the window made before any list was seen takes the list's version.
        let unversioned = made(FROM_WINDOW, "large", "caption", "");
        assert_eq!(
            plan(
                Some(&unversioned),
                made(FROM_INSTALLED, "small", "", "85073430-1")
            ),
            Plan::Keep(made(FROM_WINDOW, "large", "caption", "85073430-1"))
        );
    }

    #[test]
    fn fr7_an_updated_app_gets_its_new_icon_from_the_installed_list() {
        // Play updates itself: a new version is listed, whose icon may be new.
        let window = made(FROM_WINDOW, "large", "caption", "85073430-1");
        let listed = made(FROM_INSTALLED, "new", "", "86000000-2");
        assert_eq!(plan(Some(&window), listed.clone()), Plan::Make(listed));
    }

    #[test]
    fn fr7_opening_a_window_makes_the_program_from_the_windows_icon() {
        // The window's description is the richer one, and keeps the version already held.
        let listed = made(FROM_INSTALLED, "small", "", "85073430-1");
        let window = made(FROM_WINDOW, "large", "caption", "");
        assert_eq!(
            plan(Some(&listed), window),
            Plan::Make(made(FROM_WINDOW, "large", "caption", "85073430-1"))
        );
        // Once made, the list at that version and the next window leave it as it is.
        let current = made(FROM_WINDOW, "large", "caption", "85073430-1");
        assert_eq!(
            plan(
                Some(&current),
                made(FROM_INSTALLED, "small", "", "85073430-1")
            ),
            Plan::Keep(current.clone())
        );
        assert_eq!(
            plan(Some(&current), made(FROM_WINDOW, "large", "caption", "")),
            Plan::Keep(current.clone())
        );
    }

    #[test]
    fn fr7_an_icon_the_guest_could_not_draw_never_replaces_one_it_drew() {
        // A system app read before its icon could be drawn comes with none.
        let current = made(FROM_INSTALLED, "icon", "", "1-1");
        assert_eq!(
            plan(Some(&current), made(FROM_WINDOW, "", "", "")),
            Plan::Keep(current.clone())
        );
        assert_eq!(
            plan(Some(&current), made(FROM_INSTALLED, "", "", "1-1")),
            Plan::Keep(current.clone())
        );
    }

    #[test]
    fn fr7_a_program_made_without_an_icon_takes_it_once_it_is_known() {
        // Started before the guest could draw the app's icon, the program carries none; the
        // next description that has one makes it again, from the list or from a window.
        let bare = made(FROM_WINDOW, "", "", "");
        let listed = made(FROM_INSTALLED, "icon", "", "1-1");
        assert_eq!(plan(Some(&bare), listed.clone()), Plan::Make(listed));
        let window = made(FROM_WINDOW, "large", "caption", "");
        assert_eq!(plan(Some(&bare), window.clone()), Plan::Make(window));
    }

    #[test]
    fn fr7_a_renamed_app_or_an_upgraded_dsa_always_makes_the_program_again() {
        let current = made(FROM_WINDOW, "large", "caption", "1-1");
        let renamed = Made {
            label: "Play Store".into(),
            ..made(FROM_INSTALLED, "small", "", "1-1")
        };
        // Made again under the new name, with the icons the window drew for this version.
        assert_eq!(
            plan(Some(&current), renamed),
            Plan::Make(Made {
                label: "Play Store".into(),
                ..current.clone()
            })
        );
        let upgraded = Made {
            template: "newer".into(),
            ..made(FROM_WINDOW, "large", "caption", "")
        };
        assert!(matches!(plan(Some(&current), upgraded), Plan::Make(_)));
    }

    #[test]
    fn fr22_a_window_host_update_followed_by_the_installed_list_keeps_the_caption_icon() {
        // The window made the program with the title bar's icon; DSA was updated, and the list
        // of installed apps, which carries no title bar's icon, comes before anything else.
        let window = made(FROM_WINDOW, "large", "caption", "1-1");
        let listed = Made {
            template: "newer".into(),
            ..made(FROM_INSTALLED, "small", "", "1-1")
        };
        assert_eq!(
            plan(Some(&window), listed),
            Plan::Make(Made {
                template: "newer".into(),
                ..window.clone()
            })
        );
    }

    #[test]
    fn fr22_the_same_icon_without_its_caption_icon_keeps_the_one_known() {
        // A description of the same icon without the title bar's icon, for any reason.
        let current = made(FROM_WINDOW, "large", "caption", "1-1");
        assert_eq!(
            plan(Some(&current), made(FROM_WINDOW, "large", "", "")),
            Plan::Keep(current.clone())
        );
        let upgraded = Made {
            template: "newer".into(),
            ..made(FROM_WINDOW, "large", "", "")
        };
        assert_eq!(
            plan(Some(&current), upgraded),
            Plan::Make(Made {
                template: "newer".into(),
                ..current.clone()
            })
        );
        let listed = made(FROM_INSTALLED, "icon", "caption", "1-1");
        assert_eq!(
            plan(Some(&listed), made(FROM_INSTALLED, "icon", "", "1-1")),
            Plan::Keep(listed.clone())
        );
    }

    #[test]
    fn fr22_a_changed_app_icon_replaces_both_icons() {
        let window = made(FROM_WINDOW, "large", "caption", "1-1");
        // From the list, at a new version, with a new window host: the list's icon alone.
        let listed = Made {
            template: "newer".into(),
            ..made(FROM_INSTALLED, "new", "", "2-2")
        };
        assert_eq!(plan(Some(&window), listed.clone()), Plan::Make(listed));
        // From the window: its new icon and its new title bar's icon, or none.
        let drawn = made(FROM_WINDOW, "other", "", "");
        assert_eq!(
            plan(Some(&window), drawn),
            Plan::Make(made(FROM_WINDOW, "other", "", "1-1"))
        );
    }

    #[test]
    fn fr7_a_windows_name_never_renames_a_program_the_list_named() {
        // The list names the Play Store by its launcher activity ("Play Store"); its window's
        // description by its application label ("Google Play Store").
        let listed = Made {
            label: "Play Store".into(),
            ..made(FROM_INSTALLED, "small", "", "1-1")
        };
        let window = made(FROM_WINDOW, "small", "", "");
        assert_eq!(plan(Some(&listed), window), Plan::Keep(listed.clone()));
        // A new icon from the window still comes in, under the list's name.
        let drawn = made(FROM_WINDOW, "large", "caption", "");
        assert_eq!(
            plan(Some(&listed), drawn),
            Plan::Make(Made {
                label: "Play Store".into(),
                ..made(FROM_WINDOW, "large", "caption", "1-1")
            })
        );
        // Before any list described the app, the window's name is the only one there is.
        let unlisted = made(FROM_WINDOW, "large", "caption", "");
        let renamed = Made {
            label: "Clock".into(),
            ..unlisted.clone()
        };
        assert_eq!(plan(Some(&unlisted), renamed.clone()), Plan::Make(renamed));
    }

    #[test]
    fn fr7_a_note_from_before_the_source_was_recorded_is_made_again_once() {
        // An earlier release did not say what made the program; its note reads as neither.
        let old: Made = serde_json::from_str(
            r#"{"template":"template","label":"Google Play Store","icon":"small"}"#,
        )
        .unwrap();
        assert_eq!(old.source, "");
        // The same drawing stays, and records the version.
        assert_eq!(
            plan(Some(&old), made(FROM_INSTALLED, "small", "", "1-1")),
            Plan::Keep(Made {
                updated: "1-1".into(),
                ..old.clone()
            })
        );
        let window = made(FROM_WINDOW, "large", "caption", "");
        assert_eq!(plan(Some(&old), window.clone()), Plan::Make(window));
    }

    #[test]
    fn fr7_the_start_refresh_says_in_one_line_what_it_did() {
        let report = RefreshReport {
            current: 30,
            remade: vec!["com.example.clock".into(), "com.example.notes".into()],
            running: vec!["com.example.chat".into()],
            failed: vec![("com.example.maps".into(), "no icon to carry over".into())],
        };
        let line = report.summary();
        assert!(!line.contains('\n'));
        assert_eq!(
            line,
            "app window programs at start: 2 made again from the installed window host, 30 \
             current, 1 kept because they run (com.example.chat; made again when their \
             windows close or at the next start), 1 failed (com.example.maps: no icon to \
             carry over)"
        );
        assert_eq!(
            RefreshReport::default().summary(),
            "app window programs at start: 0 made again from the installed window host, 0 \
             current, 0 kept because they run, 0 failed"
        );
    }

    /// Not a check of its own: the copy of this test program that the test below runs, as
    /// another window of an app runs the app's program. It runs until its input closes.
    #[test]
    #[ignore = "run by nfr3_a_held_program_waits_for_the_end_of_the_copy_that_runs_it"]
    fn nfr3_a_copy_that_runs_until_its_input_closes() {
        let _ = io::Read::read_to_end(&mut io::stdin(), &mut Vec::new());
    }

    #[test]
    fn nfr3_a_held_program_waits_for_the_end_of_the_copy_that_runs_it() {
        use windows_sys::Win32::System::Threading::GetProcessId;
        let program = std::env::current_exe().unwrap();
        let mut copy = std::process::Command::new(&program)
            .args([
                "app_exe::tests::nfr3_a_copy_that_runs_until_its_input_closes",
                "--exact",
                "--ignored",
                "--test-threads=1",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let ids = |copies: &[crate::pipe::OwnedHandle]| -> Vec<u32> {
            // SAFETY: valid process handles.
            copies
                .iter()
                .map(|c| unsafe { GetProcessId(c.0) })
                .collect()
        };

        // The copy is found; this process, which runs the same program, is not one.
        let copies = running_copies(&program);
        assert!(ids(&copies).contains(&copy.id()), "{:?}", ids(&copies));
        assert!(!ids(&copies).contains(&std::process::id()));

        // While it runs, the wait lasts until its deadline and no longer.
        let started = Instant::now();
        let bound = Duration::from_millis(200);
        assert!(!wait_for_a_running_copy_to_end(&copies, started + bound));
        assert!(started.elapsed() >= bound);

        // Its end is what wakes the wait, long before the deadline.
        drop(copy.stdin.take());
        let started = Instant::now();
        let far = Duration::from_secs(60);
        assert!(wait_for_a_running_copy_to_end(&copies, started + far));
        assert!(started.elapsed() < far);
        copy.wait().unwrap();

        // Once it has ended it is not a running copy, though its handle is still open here.
        assert!(!ids(&running_copies(&program)).contains(&copy.id()));
        // With none, nothing is waited for.
        let started = Instant::now();
        assert!(!wait_for_a_running_copy_to_end(&[], started + far));
        assert!(started.elapsed() < far);
    }

    #[test]
    fn fr7_the_installed_version_is_the_version_code_and_update_time() {
        let app = AppInfo {
            version_code: 85073430,
            last_update_time_ms: 1_700_000_000_000,
            ..Default::default()
        };
        assert_eq!(installed_version(&app), "85073430-1700000000000");
        assert_eq!(installed_version(&AppInfo::default()), "");
    }
}
