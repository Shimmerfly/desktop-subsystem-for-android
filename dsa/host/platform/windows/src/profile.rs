//! Where a user's local application data lives, found from their SID.
//!
//! The service runs as SYSTEM, so it cannot ask for "my" `%LOCALAPPDATA%`; it looks up the
//! caller's. Windows records each profile's folder under `ProfileList` in the machine's
//! registry. A user who moved their local application data has the new place in their own
//! registry hive, which is loaded while they are signed in, as they are when they ask for
//! Android. Without that entry the folder is the profile's `AppData\Local`, which is where
//! WSL keeps each user's distribution disks too.

use std::io;
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_LOCAL_MACHINE, HKEY_USERS, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ,
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Reads a string value; `None` when the key or value is absent.
fn read_string(root: HKEY, key: &str, value: &str, expand: bool) -> Result<Option<String>, String> {
    let (key_w, value_w) = (wide(key), wide(value));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | if expand { 0 } else { RRF_NOEXPAND };
    let mut size = 0u32;
    // SAFETY: NUL-terminated names; a null buffer asks for the size only.
    let code = unsafe {
        RegGetValueW(
            root,
            key_w.as_ptr(),
            value_w.as_ptr(),
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if code != ERROR_SUCCESS {
        return Err(format!(
            "reading {key}\\{value}: {}",
            io::Error::from_raw_os_error(code as i32)
        ));
    }
    let mut buffer = vec![0u16; size as usize / 2 + 1];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the buffer holds `size` bytes.
    let code = unsafe {
        RegGetValueW(
            root,
            key_w.as_ptr(),
            value_w.as_ptr(),
            flags,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(format!(
            "reading {key}\\{value}: {}",
            io::Error::from_raw_os_error(code as i32)
        ));
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Ok(Some(String::from_utf16_lossy(&buffer[..len])))
}

/// The local application data folder of the user with SID `sid`.
pub fn local_app_data(sid: &str) -> Result<PathBuf, String> {
    let profile = read_string(
        HKEY_LOCAL_MACHINE,
        &format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}"),
        "ProfileImagePath",
        true,
    )?
    .ok_or_else(|| format!("Windows has no profile folder for {sid}; sign in once first"))?;
    let moved = read_string(
        HKEY_USERS,
        &format!(r"{sid}\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders"),
        "Local AppData",
        false,
    )
    .unwrap_or(None);
    Ok(resolve(&profile, moved.as_deref()))
}

/// The profile folder (home folder, `C:\Users\<name>`) of the user with SID `sid`.
pub fn profile_folder(sid: &str) -> Result<PathBuf, String> {
    read_string(
        HKEY_LOCAL_MACHINE,
        &format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}"),
        "ProfileImagePath",
        true,
    )?
    .map(PathBuf::from)
    .ok_or_else(|| format!("Windows has no profile folder for {sid}; sign in once first"))
}

/// Where the adb of the user with SID `sid` keeps its public key: the folder their own
/// `ANDROID_USER_HOME` names (read from their registry hive, which is loaded while they are
/// signed in), then `.android` in their profile folder. Their `%USERPROFILE%` in it is theirs, not
/// the service's.
pub fn adb_key_files(sid: &str) -> Vec<PathBuf> {
    let Ok(home) = profile_folder(sid) else {
        return Vec::new();
    };
    let named = read_string(
        HKEY_USERS,
        &format!(r"{sid}\Environment"),
        "ANDROID_USER_HOME",
        false,
    )
    .ok()
    .flatten()
    .map(|text| text.replace("%USERPROFILE%", &home.to_string_lossy()))
    .map(PathBuf::from)
    .filter(|path| path.is_absolute());
    dsa_host_core::adb_keys::key_files(&home, named.as_deref())
}

/// The profile folder of every user Windows has one for.
pub fn profile_folders() -> Vec<PathBuf> {
    profiles().into_iter().map(|(_, folder)| folder).collect()
}

/// The SID and profile folder of every user Windows has one for.
pub fn profiles() -> Vec<(String, PathBuf)> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, KEY_READ,
    };
    const LIST: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";
    let list = wide(LIST);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: a NUL-terminated name; the key is closed below.
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, list.as_ptr(), 0, KEY_READ, &mut key) }
        != ERROR_SUCCESS
    {
        return Vec::new();
    }
    let mut sids = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut length = name.len() as u32;
        // SAFETY: a buffer of the length given; the key opened above.
        let code = unsafe {
            RegEnumKeyExW(
                key,
                index,
                name.as_mut_ptr(),
                &mut length,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if code != ERROR_SUCCESS {
            break;
        }
        sids.push(String::from_utf16_lossy(&name[..length as usize]));
    }
    // SAFETY: the key opened above, closed once.
    unsafe { RegCloseKey(key) };
    sids.into_iter()
        .filter_map(|sid| {
            read_string(
                HKEY_LOCAL_MACHINE,
                &format!(r"{LIST}\{sid}"),
                "ProfileImagePath",
                true,
            )
            .ok()
            .flatten()
            .map(|folder| (sid, PathBuf::from(folder)))
        })
        .collect()
}

/// The folder from the profile folder and the user's own "Local AppData" setting, which
/// names the profile as `%USERPROFILE%`. A setting that names other variables cannot be
/// expanded for another user, so the default place is used for it.
fn resolve(profile: &str, moved: Option<&str>) -> PathBuf {
    if let Some(moved) = moved {
        let marker = "%USERPROFILE%";
        let expanded = match moved.get(..marker.len()) {
            Some(head) if head.eq_ignore_ascii_case(marker) => {
                format!("{profile}{}", &moved[marker.len()..])
            }
            _ => moved.to_string(),
        };
        if !expanded.contains('%') && !expanded.is_empty() {
            return PathBuf::from(expanded);
        }
    }
    crate::paths::default_local_app_data(std::path::Path::new(profile))
}

#[cfg(test)]
mod tests {
    use super::resolve;
    use std::path::PathBuf;

    #[test]
    fn pr5_a_moved_local_app_data_is_followed_and_an_unexpandable_one_is_not() {
        let profile = r"C:\Users\alice";
        assert_eq!(
            resolve(profile, None),
            PathBuf::from(r"C:\Users\alice\AppData\Local")
        );
        assert_eq!(
            resolve(profile, Some(r"%USERPROFILE%\AppData\Local")),
            PathBuf::from(r"C:\Users\alice\AppData\Local")
        );
        assert_eq!(
            resolve(profile, Some(r"D:\Profiles\alice\Local")),
            PathBuf::from(r"D:\Profiles\alice\Local")
        );
        assert_eq!(
            resolve(profile, Some(r"%HOMESHARE%\Local")),
            PathBuf::from(r"C:\Users\alice\AppData\Local")
        );
    }
}
