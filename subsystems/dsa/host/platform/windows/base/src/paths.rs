//! Where DSA keeps its files on Windows. Every path the host makes at run time comes from here.
//!
//! There are two roots and nothing else:
//!
//! ```text
//! %ProgramData%\DSA                  the machine's (SYSTEM and Administrators write)
//!   dsa-hostd.json                   the service's configuration, from the installer
//!   images\                          the Android image store
//!   updates\                         downloaded setup files and the update state
//!   settings\                        machine.json, users\<SID>.json, widget placements
//!   logs\                            dsa-hostd.log, android-<SID>.log (the guest console)
//!   tmp\                             files that cannot be avoided, such as each boot's initrd
//!   direct-mapped\                   the direct-mapped mode's uncompressed system disks, one
//!                                    per image (only SYSTEM writes there)
//!   users\<SID>\                     the disks the service makes for each user, which only
//!                                    SYSTEM and Administrators write and the user may read:
//!     addons\addons.vhd              the user's add-ons (Google Play, an ARM translator), a
//!                                    fixed disk Android reads only, in a folder of its own,
//!                                    which the kernel's process is let into; addons.vhd.next
//!                                    is the one the next start puts in its place, and
//!                                    addons.vhd.sha256 holds its images' digests
//!     pstore.vhd                     the guest kernel's last log, a fixed 4 MiB disk
//!     zram-backing.vhd               what the guest's zram writes back, a dynamic disk made
//!                                    new at each start and removed at each stop, encrypted by
//!                                    the guest with a key that lasts one boot
//!
//! %LOCALAPPDATA%\DSA                 each user's (the user, SYSTEM and Administrators)
//!   android.vhdx                     the user's Android disk, which uninstalling keeps
//!   android.image-version            the image version that disk holds, kept with it
//!   android.fitted-size              the size its partition table was grown to, kept with it
//!   android.returned-size            what giving its space back after a stop came to
//!   apps\<package>\                  each app's own window program
//!   notifications\                   the icons notifications show
//!   logs\                            dsa-wm.log, dsa-app-window.log
//!   compositor.json                  the render GPU chosen before the settings app existed
//!   monitors.txt                     the user's monitors, for sizing the guest display
//!   monitor-refresh.txt              their fastest monitor's refresh rate, for the guest's
//!   monitor-density.txt              their main monitor's DPI, for the density Android starts at
//!   start-menu.json                 the Start menu shortcuts the window manager made
//!   keys\                            the sealed backup and KeyMint root keys, which uninstalling keeps
//!   tmp\                             files that cannot be avoided, in user processes
//! ```
//!
//! The machine root is the folder the installer chose for data (the configuration file's
//! folder), `%ProgramData%\DSA` unless the user chose another.
//!
//! Temporary files are avoided; data goes through memory or pipes where it can. When one cannot
//! be avoided it goes in its root's `tmp` folder under a name no other process uses
//! ([`unique_name`]), and the writer removes it. The service clears what earlier runs left in
//! the machine's `tmp` when it starts ([`clear_tmp`]).
//!
//! Some files used to be elsewhere; [`migrate`] moves them, and never removes or replaces a
//! user's Android disk. The add-on disk and the pstore disk were kept in the user's own folder
//! until the service, which writes them as SYSTEM, moved them into the machine's folder, where
//! the user cannot change what the service writes; [`UserRoot::old_addon_disk`] and
//! [`UserRoot::old_pstore_disk`] are where they were.

use std::path::{Path, PathBuf};

use dsa_host_core::host_paths::HostPaths;

/// The folder below each root that is DSA's.
pub const DSA: &str = "DSA";

/// The machine's `tmp` folder ([`MachineRoot::tmp`]): SYSTEM and Administrators alone, inherited
/// by what it holds. Each start of a kernel is let into its own folder there, and nothing else.
pub const MACHINE_TMP_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// `base` with `parts` added, written as text with the separator `base` uses, so a Windows path
/// stays one on every platform the tests run on and a test's own folder stays usable.
fn join(base: &Path, parts: &[&str]) -> PathBuf {
    let mut text = base
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_string();
    let separator = if text.contains('\\') {
        '\\'
    } else {
        std::path::MAIN_SEPARATOR
    };
    for part in parts {
        text.push(separator);
        text.push_str(part);
    }
    PathBuf::from(text)
}

/// The machine's DSA folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineRoot(PathBuf);

impl MachineRoot {
    /// The machine root at `dir`, the folder the installer chose for data.
    pub fn at(dir: impl Into<PathBuf>) -> MachineRoot {
        MachineRoot(dir.into())
    }

    /// `%ProgramData%\DSA`, for when no configuration file says where the data folder is.
    pub fn default_location() -> MachineRoot {
        let program_data = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        MachineRoot(join(&program_data, &[DSA]))
    }

    /// The data folder the installer recorded in the registry
    /// (`HKLM\SOFTWARE\thisisthepy\DSA`, `DataFolder`), or [`MachineRoot::default_location`]
    /// when it recorded none.
    #[cfg(windows)]
    pub fn installed() -> MachineRoot {
        use windows_sys::Win32::System::Registry::{
            RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
        };
        let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let key = wide(r"SOFTWARE\thisisthepy\DSA");
        let value = wide("DataFolder");
        let mut buffer = vec![0u16; 1024];
        let mut size = (buffer.len() * 2) as u32;
        // SAFETY: NUL-terminated names and a buffer of the size given.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != 0 {
            return MachineRoot::default_location();
        }
        let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
        let text = String::from_utf16_lossy(&buffer[..end]);
        let text = text.trim().trim_end_matches(['\\', '/']);
        if text.is_empty() {
            MachineRoot::default_location()
        } else {
            MachineRoot(PathBuf::from(text))
        }
    }

    /// The machine root of a configuration file: the folder it is in.
    pub fn of_config_file(config: &Path) -> MachineRoot {
        let text = config.to_string_lossy();
        match text.rfind(['\\', '/']) {
            Some(end) => MachineRoot(PathBuf::from(&text[..end])),
            None => MachineRoot::default_location(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.0
    }
    pub fn config_file(&self) -> PathBuf {
        join(&self.0, &["dsa-hostd.json"])
    }
    pub fn images(&self) -> PathBuf {
        join(&self.0, &["images"])
    }
    pub fn updates(&self) -> PathBuf {
        join(&self.0, &["updates"])
    }
    pub fn settings(&self) -> PathBuf {
        join(&self.0, &["settings"])
    }
    pub fn logs(&self) -> PathBuf {
        join(&self.0, &["logs"])
    }
    pub fn service_log(&self) -> PathBuf {
        join(&self.0, &["logs", "dsa-hostd.log"])
    }
    pub fn tmp(&self) -> PathBuf {
        join(&self.0, &["tmp"])
    }
    /// The record of the graphics memory device having ended Hyper-V's VM worker, which releases
    /// that ran Android in a VM kept. The service removes it as it starts.
    pub fn graphics_device_crash(&self) -> PathBuf {
        join(&self.0, &["graphics-device-crash.json"])
    }
    /// Where the direct-mapped mode of releases that ran Android in a VM kept its uncompressed
    /// copies of the system disk. The service removes it as it starts, and uninstalling too.
    pub fn direct_mapped(&self) -> PathBuf {
        join(&self.0, &["direct-mapped"])
    }
    /// Where the uncompressed copies of the system disk are kept that Android reads when its
    /// kernel is a program of this host, which runs as the user.
    pub fn kernel_disks(&self) -> PathBuf {
        join(&self.0, &["kernel-disks"])
    }
    /// Where a DSA from before kept each user's downloaded Google apps packages. Nothing is
    /// kept there now, and the service removes what it finds there as it starts.
    pub fn gapps(&self) -> PathBuf {
        join(&self.0, &["gapps"])
    }
    /// Where each user's disk was kept before it moved into their profile:
    /// `users\<SID>\data.vhdx`.
    pub fn old_user_disk(&self, sid: &str) -> PathBuf {
        join(&self.0, &["users", sid, "data.vhdx"])
    }
    /// The folder of every user's folder below ([`user_dir`](Self::user_dir)).
    pub fn users(&self) -> PathBuf {
        join(&self.0, &["users"])
    }
    /// The folder of the disks the service makes for the user with SID `sid`:
    /// `users\<SID>`, which only SYSTEM and Administrators write.
    pub fn user_dir(&self, sid: &str) -> PathBuf {
        join(&self.0, &["users", sid])
    }
    /// Where what stays of each boot of the user's Android is kept: how it ended, the last lines of
    /// its log and the dumps of programs that ended wrongly.
    pub fn user_crash_dir(&self, sid: &str) -> PathBuf {
        join(&self.0, &["users", sid, "crash"])
    }
    /// The user's add-on disk, in a folder that holds nothing else, which the kernel's process
    /// is let into.
    pub fn user_addon_disk(&self, sid: &str) -> PathBuf {
        join(&self.0, &["users", sid, "addons", "addons.vhd"])
    }
    /// The disk the guest kernel of the user's Android kept its last log on in releases that ran
    /// it in a VM. The service removes it as it starts.
    pub fn user_pstore_disk(&self, sid: &str) -> PathBuf {
        join(&self.0, &["users", sid, "pstore.vhd"])
    }
    /// The disk the guest's zram of the user's Android wrote its coldest pages to in releases
    /// that ran it in a VM. The service removes it as it starts.
    pub fn user_zram_disk(&self, sid: &str) -> PathBuf {
        join(&self.0, &["users", sid, "zram-backing.vhd"])
    }
    /// The empty files that turned traces on before they were settings.
    pub fn old_trace_markers(&self) -> [PathBuf; 2] {
        [
            join(&self.0, &["input-trace"]),
            join(&self.0, &["resize-trace"]),
        ]
    }
}

/// One user's DSA folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRoot(PathBuf);

impl UserRoot {
    /// The user root below a user's local application data folder.
    pub fn in_local_app_data(local_app_data: &Path) -> UserRoot {
        UserRoot(join(local_app_data, &[DSA]))
    }

    /// The user root that is the folder `dir` itself, as the folder of a user's disk is.
    pub fn from_dir(dir: &Path) -> UserRoot {
        UserRoot(dir.to_path_buf())
    }

    /// The user root of a profile folder (`C:\Users\<name>`), for an account whose local
    /// application data was not moved.
    pub fn in_profile(profile: &Path) -> UserRoot {
        UserRoot::in_local_app_data(&default_local_app_data(profile))
    }

    /// The user root of the user this process runs as, at the location the installer recorded
    /// ([`UserDataLocation`]): by default `%LOCALAPPDATA%\DSA`. `None` when it cannot be found.
    pub fn current() -> Option<UserRoot> {
        match UserDataLocation::recorded() {
            Ok(location) if location != UserDataLocation::default() => {
                return UserRoot::current_at(&location).ok();
            }
            _ => {}
        }
        let local = own_folder_of("LOCALAPPDATA").ok()?;
        Some(UserRoot::in_local_app_data(&local))
    }

    /// The user root of the user this process runs as at `location`.
    pub fn current_at(location: &UserDataLocation) -> Result<UserRoot, String> {
        let sid = match location {
            UserDataLocation::Shared(_) | UserDataLocation::PerSid(_) => current_sid()?,
            UserDataLocation::PerUser { .. } => String::new(),
        };
        location.root_with(&sid, &own_folder_of)
    }

    pub fn dir(&self) -> &Path {
        &self.0
    }
    pub fn android_disk(&self) -> PathBuf {
        join(&self.0, &["android.vhdx"])
    }
    /// Where releases before the machine's `users\<SID>` folder kept the pstore disk; the
    /// service moves it from here, and uninstalling removes one that is left.
    pub fn old_pstore_disk(&self) -> PathBuf {
        pstore_disk_beside(&self.android_disk())
    }
    /// Where releases before the machine's `users\<SID>` folder kept the add-on disk, with
    /// `.next` after it for the pending one; the service moves them from here once.
    pub fn old_addon_disk(&self) -> PathBuf {
        addon_disk_beside(&self.android_disk())
    }
    /// The image version the Android disk holds, kept beside it and with it.
    pub fn android_disk_version(&self) -> PathBuf {
        join(&self.0, &["android.image-version"])
    }
    pub fn apps(&self) -> PathBuf {
        join(&self.0, &["apps"])
    }
    pub fn notifications(&self) -> PathBuf {
        join(&self.0, &["notifications"])
    }
    pub fn logs(&self) -> PathBuf {
        join(&self.0, &["logs"])
    }
    pub fn window_manager_log(&self) -> PathBuf {
        join(&self.0, &["logs", "dsa-wm.log"])
    }
    pub fn app_window_log(&self) -> PathBuf {
        join(&self.0, &["logs", "dsa-app-window.log"])
    }
    /// The graphics renderer's latest list of its color buffers.
    pub fn renderer_color_buffers(&self) -> PathBuf {
        join(&self.0, &["logs", "renderer-color-buffers.txt"])
    }
    pub fn compositor_settings(&self) -> PathBuf {
        join(&self.0, &["compositor.json"])
    }
    pub fn monitors(&self) -> PathBuf {
        join(&self.0, &["monitors.txt"])
    }
    pub fn monitor_refresh(&self) -> PathBuf {
        join(&self.0, &["monitor-refresh.txt"])
    }
    pub fn monitor_density(&self) -> PathBuf {
        join(&self.0, &["monitor-density.txt"])
    }
    pub fn start_menu_note(&self) -> PathBuf {
        join(&self.0, &["start-menu.json"])
    }
    /// The note of the desktop shortcuts the window manager and `dsa` made for the apps.
    pub fn desktop_shortcuts_note(&self) -> PathBuf {
        join(&self.0, &["desktop-shortcuts.json"])
    }
    /// The note of the jump lists the window manager committed for the apps.
    pub fn jump_lists_note(&self) -> PathBuf {
        join(&self.0, &["jump-lists.json"])
    }
    pub fn tmp(&self) -> PathBuf {
        join(&self.0, &["tmp"])
    }
    /// Where the window manager keeps the document it is printing, for as long as it prints.
    pub fn print_spool(&self) -> PathBuf {
        join(&self.0, &["tmp", "print"])
    }
    /// Where the window manager copies the files apps in Android share with the PC, for the
    /// app the user shares them with to read.
    pub fn share_spool(&self) -> PathBuf {
        join(&self.0, &["tmp", "share"])
    }
    /// The empty files that turned traces on before they were settings.
    pub fn old_trace_markers(&self) -> [PathBuf; 2] {
        [
            join(&self.0, &["input-trace"]),
            join(&self.0, &["resize-trace"]),
        ]
    }

    /// Where the user's backup key and KeyMint root key are kept, each sealed in a file.
    pub fn keys(&self) -> PathBuf {
        join(&self.0, &["keys"])
    }

    /// Whether uninstalling keeps the entry named `name` in this root: the user's data, which is
    /// the folder of the kernel's disk (`kernel-disk`, its `data.img` and the image version
    /// recorded with it) and the disk of a version that ran Android in a VM with what is recorded
    /// beside it, and the sealed keys, without which Android's keys on those disks and the backup
    /// folder could not be read again.
    pub fn kept_on_uninstall(name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        name == "kernel-disk"
            || name == "android.vhdx"
            || name == "android.image-version"
            || name == "android.fitted-size"
            || name == "android.returned-size"
            || name == "keys"
    }
}

/// The registry value (in `HKLM\SOFTWARE\thisisthepy\DSA`) where the installer records where
/// each user's DSA folder is.
pub const USER_DATA_FOLDER_VALUE: &str = "UserDataFolder";

/// Where each user's DSA folder is when the installer recorded nothing.
pub const DEFAULT_USER_DATA_FOLDER: &str = r"%LOCALAPPDATA%\DSA";

/// The variables a per-user location may start with. Each names a folder of the user's own.
pub const USER_FOLDER_VARIABLES: [&str; 3] = ["LOCALAPPDATA", "APPDATA", "USERPROFILE"];

/// Where each user's DSA folder is, as the installer recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserDataLocation {
    /// A folder below one of the user's own folders: the variable (one of
    /// [`USER_FOLDER_VARIABLES`], in upper case) and the rest of the path after it, which may
    /// be empty. Each user's is that variable's value for them, with the rest added.
    PerUser { variable: String, rest: String },
    /// A folder all users share. Each user's folder is `users\<SID>` in it.
    Shared(PathBuf),
    /// A folder whose folders are the users' own, one named after each user's SID: recorded as
    /// the folder followed by `\%USERSID%`. Portable mode keeps each account's folder so.
    PerSid(PathBuf),
}

impl Default for UserDataLocation {
    fn default() -> Self {
        UserDataLocation::parse(DEFAULT_USER_DATA_FOLDER).expect("the default location parses")
    }
}

impl UserDataLocation {
    /// Reads a recorded location. Empty text is the default. A location that starts with
    /// `%` must name one of [`USER_FOLDER_VARIABLES`]; any other must be a full path (a drive
    /// and a folder, or a network share), and no other `%` may appear.
    pub fn parse(text: &str) -> Result<UserDataLocation, String> {
        let text = text.trim().trim_matches('"').trim();
        let text = text.trim_end_matches(['\\', '/']);
        if text.is_empty() {
            return Ok(UserDataLocation::default());
        }
        if let Some(after) = text.strip_prefix('%') {
            let end = after
                .find('%')
                .ok_or_else(|| format!("{text:?} opens a variable it does not close"))?;
            let variable = after[..end].to_ascii_uppercase();
            if !USER_FOLDER_VARIABLES.contains(&variable.as_str()) {
                return Err(format!(
                    "{text:?} starts with %{variable}%, which is not one of the user's own folders \
                     (%LOCALAPPDATA%, %APPDATA%, %USERPROFILE%)"
                ));
            }
            let rest = after[end + 1..].trim_start_matches(['\\', '/']).to_string();
            if rest.contains('%') {
                return Err(format!("{text:?} names a second variable"));
            }
            return Ok(UserDataLocation::PerUser { variable, rest });
        }
        if let Some(base) = strip_suffix_ignore_case(text, SID_FOLDER_SUFFIX) {
            let base = base.trim_end_matches(['\\', '/']);
            if base.contains('%') {
                return Err(format!("{text:?} names a second variable"));
            }
            check_full_path(base)?;
            return Ok(UserDataLocation::PerSid(PathBuf::from(base)));
        }
        if text.contains('%') {
            return Err(format!("{text:?} names a variable after its start"));
        }
        check_full_path(text)?;
        Ok(UserDataLocation::Shared(PathBuf::from(text)))
    }

    /// The location as it is recorded.
    pub fn text(&self) -> String {
        match self {
            UserDataLocation::PerUser { variable, rest } if rest.is_empty() => {
                format!("%{variable}%")
            }
            UserDataLocation::PerUser { variable, rest } => format!("%{variable}%\\{rest}"),
            UserDataLocation::Shared(dir) => dir.to_string_lossy().into_owned(),
            UserDataLocation::PerSid(dir) => {
                format!("{}{SID_FOLDER_SUFFIX}", dir.to_string_lossy())
            }
        }
    }

    /// The text to record for the folder `picked`, chosen by the user who installs, whose own
    /// folders are `own` (variable and value). A folder inside one of them is recorded as that
    /// variable followed by the rest, the most specific folder first, so every user gets their
    /// own; any other folder as it is.
    pub fn for_picked_folder(picked: &str, own: &[(&str, &Path)]) -> String {
        let picked = picked.trim().trim_end_matches(['\\', '/']);
        let lower = picked.to_lowercase();
        let mut best: Option<(usize, String)> = None;
        for (variable, value) in own {
            let value = value.to_string_lossy();
            let value = value.trim_end_matches(['\\', '/']);
            if value.is_empty() {
                continue;
            }
            let prefix = value.to_lowercase();
            let inside = lower == prefix
                || (lower.starts_with(&prefix)
                    && matches!(lower.as_bytes().get(prefix.len()), Some(b'\\' | b'/')));
            if inside && best.as_ref().is_none_or(|(len, _)| prefix.len() > *len) {
                let rest = picked[value.len()..].trim_start_matches(['\\', '/']);
                let text = if rest.is_empty() {
                    format!("%{}%", variable.to_ascii_uppercase())
                } else {
                    format!("%{}%\\{rest}", variable.to_ascii_uppercase())
                };
                best = Some((prefix.len(), text));
            }
        }
        best.map(|(_, text)| text)
            .unwrap_or_else(|| picked.to_string())
    }

    /// The folder that holds every user's folder (`users`) of a shared location.
    pub fn users_dir(&self) -> Option<PathBuf> {
        match self {
            UserDataLocation::Shared(dir) => Some(join(dir, &["users"])),
            UserDataLocation::PerSid(dir) => Some(dir.clone()),
            UserDataLocation::PerUser { .. } => None,
        }
    }

    /// The root of the user with SID `sid`, finding the value of each of their own folders'
    /// variables with `variable`.
    pub fn root_with(
        &self,
        sid: &str,
        variable: &dyn Fn(&str) -> Result<PathBuf, String>,
    ) -> Result<UserRoot, String> {
        match self {
            UserDataLocation::PerUser {
                variable: name,
                rest,
            } => {
                let base = variable(name)?;
                if rest.is_empty() {
                    Ok(UserRoot(base))
                } else {
                    let parts: Vec<&str> =
                        rest.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
                    Ok(UserRoot(join(&base, &parts)))
                }
            }
            UserDataLocation::Shared(dir) => {
                if !is_sid(sid) {
                    return Err(format!("{sid:?} is not a Windows SID, so it has no folder"));
                }
                Ok(UserRoot(join(dir, &["users", sid])))
            }
            UserDataLocation::PerSid(dir) => {
                if !is_sid(sid) {
                    return Err(format!("{sid:?} is not a Windows SID, so it has no folder"));
                }
                Ok(UserRoot(join(dir, &[sid])))
            }
        }
    }

    /// The location the installer recorded in the registry, or the default when it recorded
    /// none. A recorded value that cannot be read is reported and the default used.
    #[cfg(windows)]
    pub fn recorded() -> Result<UserDataLocation, String> {
        match read_dsa_value(USER_DATA_FOLDER_VALUE) {
            Some(text) => UserDataLocation::parse(&text),
            None => Ok(UserDataLocation::default()),
        }
    }

    /// The location the installer recorded: on other platforms, the default.
    #[cfg(not(windows))]
    pub fn recorded() -> Result<UserDataLocation, String> {
        Ok(UserDataLocation::default())
    }
}

/// The SID of the user this process runs as.
#[cfg(windows)]
pub fn current_sid() -> Result<String, String> {
    crate::pipe::current_user_sid().map_err(|e| format!("reading this user's SID: {e}"))
}

#[cfg(not(windows))]
pub fn current_sid() -> Result<String, String> {
    Err("a user's SID can only be read on Windows".into())
}

/// The registry value (beside [`USER_DATA_FOLDER_VALUE`]) naming the folder the apps'
/// shortcuts go in instead of the Start menu. Only a portable installation records it.
pub const APP_SHORTCUTS_FOLDER_VALUE: &str = "AppShortcutsFolder";
/// The registry value naming the Android image store when it is not the data folder's
/// `images`. Only a portable installation records it.
pub const IMAGES_FOLDER_VALUE: &str = "ImagesFolder";
/// The registry value naming the portable folder this installation points into.
pub const PORTABLE_FOLDER_VALUE: &str = "PortableFolder";

/// A folder the installer recorded under `name`, as a full path, or `None`.
#[cfg(windows)]
fn recorded_folder(name: &str) -> Option<PathBuf> {
    let text = read_dsa_value(name)?;
    let text = text.trim().trim_end_matches(['\\', '/']);
    check_full_path(text).ok()?;
    Some(PathBuf::from(text))
}

#[cfg(not(windows))]
fn recorded_folder(_name: &str) -> Option<PathBuf> {
    None
}

/// Where the apps' shortcuts go in portable mode, in place of the Start menu, the desktop and
/// Windows' list of installed apps; `None` for every other installation.
pub fn app_shortcuts_folder() -> Option<PathBuf> {
    recorded_folder(APP_SHORTCUTS_FOLDER_VALUE)
}

/// The program folder the installer recorded; `None` where DSA is not installed.
pub fn install_folder() -> Option<PathBuf> {
    recorded_folder("InstallFolder")
}

/// The Android image store the installer recorded, when it is not the data folder's `images`.
pub fn images_folder() -> Option<PathBuf> {
    recorded_folder(IMAGES_FOLDER_VALUE)
}

/// The portable folder this installation points into, if any.
pub fn portable_folder() -> Option<PathBuf> {
    recorded_folder(PORTABLE_FOLDER_VALUE)
}

/// What ends a location whose folders are named after the users' SIDs.
pub const SID_FOLDER_SUFFIX: &str = r"\%USERSID%";

fn strip_suffix_ignore_case<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let at = text.len().checked_sub(suffix.len())?;
    (text.is_char_boundary(at) && text[at..].eq_ignore_ascii_case(suffix)).then(|| &text[..at])
}

/// Refuses what is not a full path to a folder: a drive and a folder, or a network share.
fn check_full_path(text: &str) -> Result<(), String> {
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let share = text.starts_with(r"\\") && text.len() > 2;
    if !drive && !share {
        return Err(format!("{text:?} is not a full path"));
    }
    if drive && bytes.len() == 3 {
        return Err(format!("{text:?} is a drive, not a folder"));
    }
    Ok(())
}

/// Whether `text` reads as a SID (`S-1-` and then numbers separated by `-`), so it can be a
/// folder name without leaving the folder it is in.
pub fn is_sid(text: &str) -> bool {
    text.strip_prefix("S-1-").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// A string value of `HKLM\SOFTWARE\thisisthepy\DSA`, unexpanded, or `None`.
#[cfg(windows)]
pub fn read_dsa_value(name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };
    let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(r"SOFTWARE\thisisthepy\DSA");
    let value = wide(name);
    let mut buffer = vec![0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: NUL-terminated names and a buffer of the size given.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..end]);
    (!text.trim().is_empty()).then_some(text)
}

/// Records `value` as `name` under the key the installer writes.
#[cfg(windows)]
pub fn write_dsa_value(name: &str, value: &str) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_LOCAL_MACHINE, REG_SZ};
    let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(r"SOFTWARE\thisisthepy\DSA");
    let value_name = wide(name);
    let data = wide(value);
    // SAFETY: NUL-terminated names, and string data of the byte length given.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value_name.as_ptr(),
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    };
    if status != 0 {
        return Err(format!(
            "the installation's {name} cannot be recorded: {}",
            std::io::Error::from_raw_os_error(status as i32)
        ));
    }
    Ok(())
}

/// Removes the value `name` from the key the installer writes, and the key with it when nothing
/// is left there: an uninstall removes its own values first, and Windows Installer keeps a key
/// that still holds one. A value that is not there is no error.
#[cfg(windows)]
pub fn remove_dsa_value(name: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, HKEY_LOCAL_MACHINE};
    use windows_sys::Win32::UI::Shell::SHDeleteEmptyKeyW;
    let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(r"SOFTWARE\thisisthepy\DSA");
    let value = wide(name);
    // SAFETY: NUL-terminated names.
    match unsafe { RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), value.as_ptr()) } {
        0 | ERROR_FILE_NOT_FOUND => {}
        status => {
            return Err(format!(
                "the installation's {name} cannot be removed: {}",
                std::io::Error::from_raw_os_error(status as i32)
            ))
        }
    }
    for key in [key, wide(r"SOFTWARE\thisisthepy")] {
        // SAFETY: a NUL-terminated name. The call leaves a key that holds a value or another key.
        unsafe { SHDeleteEmptyKeyW(HKEY_LOCAL_MACHINE, key.as_ptr()) };
    }
    Ok(())
}

/// The root of the user with SID `sid`, as the service finds it: the recorded location, with
/// the user's own folders read from their profile.
#[cfg(windows)]
pub fn user_root_of(sid: &str) -> Result<UserRoot, String> {
    UserDataLocation::recorded()?.root_with(sid, &|variable| user_folder_of(sid, variable))
}

/// The value of one of [`USER_FOLDER_VARIABLES`] for the user with SID `sid`.
#[cfg(windows)]
pub fn user_folder_of(sid: &str, variable: &str) -> Result<PathBuf, String> {
    dsx_base::user_folders::folder_of(sid, user_folder_named(variable)?)
}

/// The value of one of [`USER_FOLDER_VARIABLES`] for the user this process runs as, whatever its
/// environment says: that is of whoever started it.
#[cfg(windows)]
pub fn own_folder_of(variable: &str) -> Result<PathBuf, String> {
    dsx_base::user_folders::own_folder(user_folder_named(variable)?)
}

/// This process's user's folder: on other platforms only the environment has one.
#[cfg(not(windows))]
pub fn own_folder_of(variable: &str) -> Result<PathBuf, String> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .ok_or_else(|| format!("%{variable}% is not set"))
}

#[cfg(windows)]
fn user_folder_named(variable: &str) -> Result<dsx_base::user_folders::UserFolder, String> {
    use dsx_base::user_folders::UserFolder;
    match variable {
        "LOCALAPPDATA" => Ok(UserFolder::LocalAppData),
        "APPDATA" => Ok(UserFolder::RoamingAppData),
        "USERPROFILE" => Ok(UserFolder::Profile),
        other => Err(format!("%{other}% is not one of the user's own folders")),
    }
}

/// The root of the user with SID `sid`: on other platforms, there are no profiles to read.
#[cfg(not(windows))]
pub fn user_root_of(sid: &str) -> Result<UserRoot, String> {
    Err(format!(
        "{sid}'s profile can only be found on Windows; set data_dir or data_disk"
    ))
}

/// The pstore disk of the VM whose Android disk is `android_disk`: `pstore.vhd` in the same
/// folder. A VM whose disk is in a folder only the service writes (a configured `data_dir`)
/// keeps its pstore disk beside it; one whose disk is in the user's profile keeps it in the
/// machine's `users\<SID>` folder ([`MachineRoot::user_pstore_disk`]).
pub fn pstore_disk_beside(android_disk: &Path) -> PathBuf {
    // By the text, so a Windows path splits the same on every platform the tests run on.
    let text = android_disk.to_string_lossy();
    match text.rfind(['\\', '/']) {
        Some(end) => join(Path::new(&text[..end]), &["pstore.vhd"]),
        None => PathBuf::from("pstore.vhd"),
    }
}

/// The zram backing disk of the VM whose Android disk is `android_disk`: `zram-backing.vhd`
/// in the same folder, as [`pstore_disk_beside`] places the pstore disk. The service deletes
/// and writes it at every start, so it is kept only where the service alone writes.
pub fn zram_disk_beside(android_disk: &Path) -> PathBuf {
    let text = android_disk.to_string_lossy();
    match text.rfind(['\\', '/']) {
        Some(end) => join(Path::new(&text[..end]), &["zram-backing.vhd"]),
        None => PathBuf::from("zram-backing.vhd"),
    }
}

/// The add-on disk of the user whose Android disk is `android_disk`, which the service keeps:
/// `addons\addons.vhd` in the same folder, in a folder that holds nothing else, as
/// [`MachineRoot::user_addon_disk`] has it.
pub fn addon_disk_near(android_disk: &Path) -> PathBuf {
    let text = android_disk.to_string_lossy();
    match text.rfind(['\\', '/']) {
        Some(end) => join(Path::new(&text[..end]), &["addons", "addons.vhd"]),
        None => join(Path::new("addons"), &["addons.vhd"]),
    }
}

/// The add-on disk of the VM whose Android disk is `android_disk`: `addons.vhd` in the same
/// folder, as [`pstore_disk_beside`] places the pstore disk.
pub fn addon_disk_beside(android_disk: &Path) -> PathBuf {
    let text = android_disk.to_string_lossy();
    match text.rfind(['\\', '/']) {
        Some(end) => join(Path::new(&text[..end]), &["addons.vhd"]),
        None => PathBuf::from("addons.vhd"),
    }
}

/// The one place outside the DSA folders where files are made at run time: the user's Start
/// menu `Programs` folder, for each app's shortcut. `%APPDATA%\Microsoft\Windows\Start
/// Menu\Programs` for this process's user.
pub fn start_menu_programs() -> Option<PathBuf> {
    own_folder_of("APPDATA")
        .ok()
        .map(|dir| join(&dir, &["Microsoft", "Windows", "Start Menu", "Programs"]))
}

/// The folders where Windows keeps the copies of shortcuts it makes when the user pins an app
/// to the taskbar: `%APPDATA%\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar`,
/// and `ImplicitAppShortcuts` beside it. Nothing is made there; a copy of an app's shortcut is
/// only pointed at the app's program when it runs one of the app's older names.
pub fn taskbar_pins() -> Vec<PathBuf> {
    if app_shortcuts_folder().is_some() {
        return Vec::new();
    }
    let Ok(dir) = own_folder_of("APPDATA") else {
        return Vec::new();
    };
    let pinned = join(
        &dir,
        &[
            "Microsoft",
            "Internet Explorer",
            "Quick Launch",
            "User Pinned",
        ],
    );
    vec![
        join(&pinned, &["TaskBar"]),
        join(&pinned, &["ImplicitAppShortcuts"]),
    ]
}

/// The key in a user's registry where Windows' list of installed apps (Settings > Apps >
/// Installed apps) finds the apps installed for that user. The window manager puts one key
/// under it for each Android app; nothing else of DSA goes there.
pub const INSTALLED_APPS_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall";

/// The registry hive of the profile at `profile` (`<profile>\NTUSER.DAT`), which the
/// uninstaller loads to remove DSA's keys of a user who is not signed in.
pub fn user_hive_in_profile(profile: &Path) -> PathBuf {
    join(profile, &["NTUSER.DAT"])
}

/// The local application data folder of the profile at `profile`, where Windows puts it unless
/// the user moved it: `<profile>\AppData\Local`.
pub fn default_local_app_data(profile: &Path) -> PathBuf {
    join(profile, &["AppData", "Local"])
}

/// The Start menu `Programs` folder of the profile at `profile`, as the uninstaller finds it.
pub fn start_menu_programs_in_profile(profile: &Path) -> PathBuf {
    join(
        profile,
        &[
            "AppData",
            "Roaming",
            "Microsoft",
            "Windows",
            "Start Menu",
            "Programs",
        ],
    )
}

pub use dsa_host_core::host_paths::unique_name;

/// Removes everything in the `tmp` folder `dir` that earlier runs left: all but this process's
/// own files ([`unique_name`] puts its ID in their names). Returns what could not be removed,
/// with why, to log.
pub fn clear_tmp(dir: &Path) -> Vec<String> {
    let own = format!("-{}-", std::process::id());
    let mut problems = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return problems,
        Err(error) => return vec![format!("reading {}: {error}", dir.display())],
    };
    for entry in entries.filter_map(Result::ok) {
        if entry.file_name().to_string_lossy().contains(&own) {
            continue;
        }
        let path = entry.path();
        let removed = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(error) = removed {
            problems.push(format!("removing {}: {error}", path.display()));
        }
    }
    problems
}

/// What moving one file from an old location did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Moved {
    /// There was nothing at the old location.
    Nothing,
    /// The file is at its new location now.
    Moved,
    /// The file stays at the old location, for the reason given.
    Left(String),
}

/// Moves the file at `old` to `new`, where it belongs now. It never replaces anything: when
/// `new` exists the old file stays, and so it does when the move fails (a different volume, a
/// file in use). Nothing is copied and then removed, so a failure cannot lose either file.
pub fn migrate(old: &Path, new: &Path) -> Moved {
    if !old.exists() {
        return Moved::Nothing;
    }
    if new.exists() {
        return Moved::Left(format!(
            "{} stays where it is: {} already exists",
            old.display(),
            new.display()
        ));
    }
    if let Some(parent) = new.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            return Moved::Left(format!(
                "{} stays where it is: creating {}: {error}",
                old.display(),
                parent.display()
            ));
        }
    }
    match std::fs::rename(old, new) {
        Ok(()) => Moved::Moved,
        Err(error) => Moved::Left(format!(
            "{} stays where it is: moving it to {}: {error}",
            old.display(),
            new.display()
        )),
    }
}

/// Moves a user's Android disk from where the first releases kept it
/// (`<machine root>\users\<SID>\data.vhdx`) into their own root as `android.vhdx`, with the
/// image version recorded beside it. A disk already in the user's root is never replaced: the
/// old one then stays where it is, and so it does when the move fails. Returns what to log.
pub fn migrate_user_disk(machine: &MachineRoot, user: &UserRoot, sid: &str) -> Vec<String> {
    let old = machine.old_user_disk(sid);
    let mut notes = Vec::new();
    match migrate(&old, &user.android_disk()) {
        Moved::Nothing => return notes,
        Moved::Left(why) => {
            notes.push(why);
            return notes;
        }
        Moved::Moved => notes.push(format!(
            "moved {sid}'s Android disk from {} to {}",
            old.display(),
            user.android_disk().display()
        )),
    }
    if let Moved::Left(why) = migrate(
        &old.with_extension("image-version"),
        &user.android_disk_version(),
    ) {
        notes.push(why);
    }
    // The user's old folder, when nothing else is left in it.
    if let Some(folder) = old.parent() {
        let _ = std::fs::remove_dir(folder);
    }
    notes
}

/// The trace switches the empty files of earlier releases (`input-trace`, `resize-trace` in
/// either root) turn on, and the files that are there. The settings take them over; the files
/// go once the settings are saved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OldTraceMarkers {
    pub input_trace: bool,
    pub resize_trace: bool,
    pub found: Vec<PathBuf>,
}

/// Looks for the trace switch files among `markers`.
pub fn old_trace_markers(markers: &[PathBuf]) -> OldTraceMarkers {
    let mut old = OldTraceMarkers::default();
    for marker in markers.iter().filter(|marker| marker.is_file()) {
        let name = marker
            .to_string_lossy()
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match name.as_str() {
            "input-trace" => old.input_trace = true,
            "resize-trace" => old.resize_trace = true,
            _ => continue,
        }
        old.found.push(marker.clone());
    }
    old
}

/// Where Windows put each boot's initrd before it was kept in the machine's `tmp` folder: the
/// temporary folder of the account the service runs as.
pub fn old_boot_initrd(vm_name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{vm_name}.initrd"))
}

/// Finds the user root of a user from their SID.
pub type FindUserRoot = Box<dyn Fn(&str) -> Result<UserRoot, String> + Send + Sync>;

/// The Windows [`HostPaths`]: the machine root and each user's root as above.
pub struct WindowsHostPaths {
    machine: MachineRoot,
    find_user: FindUserRoot,
}

impl WindowsHostPaths {
    /// The paths below `machine`, finding each user's root with `find_user`.
    pub fn new(machine: MachineRoot, find_user: FindUserRoot) -> WindowsHostPaths {
        WindowsHostPaths { machine, find_user }
    }

    /// The paths below `machine`, finding each user's root from their profile in the
    /// registry.
    pub fn with_profiles(machine: MachineRoot) -> WindowsHostPaths {
        WindowsHostPaths::new(machine, Box::new(user_root_of))
    }

    pub fn machine(&self) -> &MachineRoot {
        &self.machine
    }

    /// The root of the user with SID `sid`.
    pub fn user_root(&self, sid: &str) -> Result<UserRoot, String> {
        (self.find_user)(sid)
    }
}

impl HostPaths for WindowsHostPaths {
    fn machine_data(&self) -> PathBuf {
        self.machine.dir().to_path_buf()
    }
    fn images(&self) -> PathBuf {
        images_folder().unwrap_or_else(|| self.machine.images())
    }
    fn updates(&self) -> PathBuf {
        self.machine.updates()
    }
    fn settings(&self) -> PathBuf {
        self.machine.settings()
    }
    fn machine_logs(&self) -> PathBuf {
        self.machine.logs()
    }
    fn machine_tmp(&self) -> PathBuf {
        self.machine.tmp()
    }
    fn user_data(&self, user: &str) -> Result<PathBuf, String> {
        Ok(self.user_root(user)?.dir().to_path_buf())
    }
    fn apps(&self, user: &str) -> Result<PathBuf, String> {
        Ok(self.user_root(user)?.apps())
    }
    fn user_logs(&self, user: &str) -> Result<PathBuf, String> {
        Ok(self.user_root(user)?.logs())
    }
    fn user_tmp(&self, user: &str) -> Result<PathBuf, String> {
        Ok(self.user_root(user)?.tmp())
    }
}
