//! The organization's policy for DSA as Group Policy keeps it: the values under
//! `HKLM\Software\Policies\Desktop Subsystem for Android`, which DSA's administrative templates
//! (`installer\policy\dsa.admx` and its ADML files) write.
//!
//! What each value means is core's ([`dsa_host_core::org_policy`]); this reads the values as
//! the registry keeps them and hears of a change through Windows' own notification
//! (`RegNotifyChangeKeyValue` on `HKLM\Software\Policies`, waited for in the thread pool), so a
//! policy applied by Group Policy, or written by hand, takes effect without a restart and
//! nothing reads it on a timer. The key itself may not exist until a policy is set and may be
//! removed with the last one, so its parent is the one followed.

use dsa_host_core::org_policy::PolicyValue;

/// Where Group Policy writes DSA's policy, under `HKEY_LOCAL_MACHINE`.
pub const POLICY_KEY: &str = r"Software\Policies\Desktop Subsystem for Android";

/// The subkey the allowlist's list element writes its entries to, one value each.
pub const ALLOWLIST_SUBKEY: &str = "InstallAllowlist";

/// The key followed for changes: the parent of [`POLICY_KEY`], which always exists.
pub const FOLLOWED_KEY: &str = r"Software\Policies";

/// The values of one registry key as the policy reads them: text (`REG_SZ`,
/// `REG_EXPAND_SZ`), numbers (`REG_DWORD`, `REG_QWORD`) and lists (`REG_MULTI_SZ`). Values of
/// other types are left out.
pub fn value_of(kind: u32, data: &[u8]) -> Option<PolicyValue> {
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;
    const REG_DWORD: u32 = 4;
    const REG_MULTI_SZ: u32 = 7;
    const REG_QWORD: u32 = 11;
    let wide = || -> Vec<u16> {
        data.chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect()
    };
    match kind {
        REG_SZ | REG_EXPAND_SZ => {
            let units = wide();
            let end = units
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(units.len());
            Some(PolicyValue::Text(String::from_utf16_lossy(&units[..end])))
        }
        REG_DWORD if data.len() >= 4 => Some(PolicyValue::Number(u64::from(u32::from_le_bytes([
            data[0], data[1], data[2], data[3],
        ])))),
        REG_QWORD if data.len() >= 8 => {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&data[..8]);
            Some(PolicyValue::Number(u64::from_le_bytes(bytes)))
        }
        REG_MULTI_SZ => Some(PolicyValue::List(
            wide()
                .split(|unit| *unit == 0)
                .filter(|item| !item.is_empty())
                .map(String::from_utf16_lossy)
                .collect(),
        )),
        _ => None,
    }
}

#[cfg(windows)]
pub use system::GroupPolicy;

#[cfg(windows)]
mod system {
    use std::sync::Arc;

    use dsa_host_core::org_policy::{names, PolicySource, PolicyValue};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW, HKEY, HKEY_LOCAL_MACHINE,
        KEY_READ, KEY_WOW64_64KEY,
    };

    use super::{value_of, ALLOWLIST_SUBKEY, FOLLOWED_KEY, POLICY_KEY};

    const ERROR_FILE_NOT_FOUND: u32 = 2;

    /// DSA's policy in the registry, as Group Policy writes it.
    pub struct GroupPolicy;

    /// An open registry key, closed when dropped.
    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: a key this opened.
            unsafe { RegCloseKey(self.0) };
        }
    }

    /// Opens `path` under `HKEY_LOCAL_MACHINE` to read, in the 64-bit view. `Ok(None)` when it
    /// is not there.
    fn open(path: &str) -> Result<Option<Key>, String> {
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: a null-terminated path and a key handle to fill.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                wide.as_ptr(),
                0,
                KEY_READ | KEY_WOW64_64KEY,
                &mut key,
            )
        };
        match status {
            0 => Ok(Some(Key(key))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            code => Err(format!(
                "HKLM\\{path} cannot be read: {}",
                std::io::Error::from_raw_os_error(code as i32)
            )),
        }
    }

    /// Every value of `key`: its name and what it holds.
    fn values(key: &Key) -> Result<Vec<(String, PolicyValue)>, String> {
        let mut count = 0u32;
        let mut longest_name = 0u32;
        let mut longest_data = 0u32;
        // SAFETY: an open key, and counters to fill; the rest are not asked for.
        let status = unsafe {
            RegQueryInfoKeyW(
                key.0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut count,
                &mut longest_name,
                &mut longest_data,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return Err(format!(
                "the policy key cannot be read: {}",
                std::io::Error::from_raw_os_error(status as i32)
            ));
        }
        let mut found = Vec::new();
        let mut name = vec![0u16; longest_name as usize + 1];
        let mut data = vec![0u8; longest_data as usize + 2];
        for index in 0..count {
            let mut name_len = name.len() as u32;
            let mut data_len = data.len() as u32;
            let mut kind = 0u32;
            // SAFETY: buffers as large as the key's longest name and data, with their lengths.
            let status = unsafe {
                RegEnumValueW(
                    key.0,
                    index,
                    name.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null(),
                    &mut kind,
                    data.as_mut_ptr(),
                    &mut data_len,
                )
            };
            if status != 0 {
                // A value written while this read is read again at the change it makes.
                continue;
            }
            let value_name = String::from_utf16_lossy(&name[..name_len as usize]);
            if let Some(value) = value_of(kind, &data[..data_len as usize]) {
                found.push((value_name, value));
            }
        }
        Ok(found)
    }

    impl PolicySource for GroupPolicy {
        fn read(&self) -> Result<Vec<(String, PolicyValue)>, String> {
            let Some(key) = open(POLICY_KEY)? else {
                return Ok(Vec::new());
            };
            let mut found = values(&key)?;
            // The allowlist's list element writes each entry as a value of its own subkey.
            if let Some(list) = open(&format!("{POLICY_KEY}\\{ALLOWLIST_SUBKEY}"))? {
                let entries = values(&list)?
                    .into_iter()
                    .filter_map(|(_, value)| match value {
                        PolicyValue::Text(text) => Some(vec![text]),
                        PolicyValue::List(items) => Some(items),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                found.retain(|(name, _)| !name.eq_ignore_ascii_case(names::INSTALL_ALLOWLIST));
                found.push((
                    names::INSTALL_ALLOWLIST.to_string(),
                    PolicyValue::List(entries),
                ));
            }
            Ok(found)
        }

        fn follow(&self, changed: Box<dyn Fn() + Send + Sync>) -> Result<(), String> {
            let changed: Arc<dyn Fn() + Send + Sync> = Arc::from(changed);
            let followed =
                crate::capability_access::follow(HKEY_LOCAL_MACHINE, FOLLOWED_KEY, &changed)
                    .ok_or_else(|| {
                        format!(
                            "HKLM\\{FOLLOWED_KEY} cannot be followed: {}",
                            std::io::Error::last_os_error()
                        )
                    })?;
            // Followed for as long as the service runs.
            std::mem::forget(followed);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn fr45_registry_values_read_as_the_policy_takes_them() {
        assert_eq!(
            value_of(1, &wide("no-sideload\0")),
            Some(PolicyValue::Text("no-sideload".into()))
        );
        assert_eq!(
            value_of(4, &1u32.to_le_bytes()),
            Some(PolicyValue::Number(1))
        );
        assert_eq!(
            value_of(7, &wide("a b\0c\0\0")),
            Some(PolicyValue::List(vec!["a b".into(), "c".into()]))
        );
        assert_eq!(value_of(3, b"binary"), None);
        assert_eq!(
            POLICY_KEY,
            r"Software\Policies\Desktop Subsystem for Android"
        );
    }
}
