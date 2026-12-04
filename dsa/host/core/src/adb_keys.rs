//! Developer mode's adb authentication: the host gives the guest the user's adb public key, so
//! adb connects without the approval prompt a phone shows.
//!
//! Android's adbd on a user build, booted verified and locked, asks every adb client to sign a
//! token, and accepts a client whose key is in `/data/misc/adb/adb_keys`. An unknown key needs
//! the user's approval in a dialog the guest cannot show: it has no SystemUI. So at each boot
//! the host reads the key the user's adb signs with (`adbkey.pub` beside `adbkey`, in the
//! user's `.android` folder), and passes it in the boot's bootconfig ([`BOOTCONFIG_KEY`]).
//! init writes it into `adb_keys` whenever developer mode turns adbd on (`dsa-adb.rc`).
//!
//! The key is public: what adb proves is that it holds the private half, which never leaves the
//! user's folder. A user without a key yet (adb makes one the first time it runs) has none to
//! give; the key adb makes then is given from the next start of Android. Developer mode off
//! still stops adbd.

use std::path::{Path, PathBuf};

/// The bootconfig key the user's adb public key goes under. init reads it as
/// `ro.boot.dsa.adb_key`.
pub const BOOTCONFIG_KEY: &str = "androidboot.dsa.adb_key";

/// The file adb keeps its public key in, in its folder.
pub const PUBLIC_KEY_FILE: &str = "adbkey.pub";

/// The size of an adb public key once its base64 is decoded: a 2048-bit RSA key in Android's
/// own encoding (`ANDROID_PUBKEY_ENCODED_SIZE`).
const ENCODED_SIZE: usize = 524;

/// The adb public key in `text`, the contents of an `adbkey.pub`: its base64, without the
/// `user@host` after it. `None` when it is not one.
pub fn public_key(text: &str) -> Option<String> {
    let key = text.split_whitespace().next()?;
    let base64 = key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=');
    (base64 && key.len() == ENCODED_SIZE.div_ceil(3) * 4).then(|| key.to_string())
}

/// Where adb keeps its key for a user whose home folder is `home`: `.android` in it, after the
/// folder `ANDROID_USER_HOME` names when the user set one.
pub fn key_files(home: &Path, android_user_home: Option<&Path>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(folder) = android_user_home {
        files.push(folder.join(PUBLIC_KEY_FILE));
    }
    files.push(home.join(".android").join(PUBLIC_KEY_FILE));
    files
}

/// The bootconfig line that gives the guest the key in the first of `files` that holds one;
/// nothing when none does.
pub fn bootconfig(files: &[PathBuf]) -> String {
    files
        .iter()
        .find_map(|file| {
            std::fs::read_to_string(file)
                .ok()
                .as_deref()
                .and_then(public_key)
        })
        .map(|key| format!("{BOOTCONFIG_KEY} = \"{key}\"\n"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> String {
        "QAAAA".to_string() + &"x".repeat(ENCODED_SIZE.div_ceil(3) * 4 - 5)
    }

    #[test]
    fn fr36_the_users_adb_key_goes_to_the_guest_without_its_user_and_host() {
        let text = format!("{} someone@computer\n", key());
        assert_eq!(public_key(&text), Some(key()));
        assert_eq!(public_key("not a key"), None);
        assert_eq!(public_key(&format!("{}\"", &key()[1..])), None);
        let dir = std::env::temp_dir().join(format!("dsa-adb-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".android")).unwrap();
        std::fs::write(dir.join(".android").join(PUBLIC_KEY_FILE), &text).unwrap();
        let files = key_files(&dir, Some(&dir.join("unset")));
        assert_eq!(
            bootconfig(&files),
            format!("androidboot.dsa.adb_key = \"{}\"\n", key())
        );
        assert_eq!(bootconfig(&[dir.join("none")]), "");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
