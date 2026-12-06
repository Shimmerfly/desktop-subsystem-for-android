//! Removes the Hyper-V socket service registrations earlier DSA versions left in the machine's
//! registry.
//!
//! Versions up to 1.0 registered their vsock ports under
//! `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices`:
//! the installer five of them, and the service eight at every start, with rights for every
//! interactive and authenticated user of the computer. DSA no longer registers anything there.
//! Who may listen on each port is written into each VM's own HCS document instead, for that
//! VM's user alone (`crate::vm::AndroidVmConfig::hv_socket_config`).
//!
//! The installer runs [`remove_earlier_registrations`] on every install, upgrade, repair and
//! uninstall. It deletes a key only when both its name is one of the service IDs DSA used and
//! its `ElementName` is one DSA wrote, so another program that registered the same vsock
//! port is left alone. A key already gone is not an error, so running it again changes nothing.

use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RRF_RT_REG_SZ,
};

use crate::guid::Guid;

/// The Windows registry hive to operate on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryHive {
    LocalMachine,
    CurrentUser,
}

impl RegistryHive {
    fn hkey(self) -> HKEY {
        match self {
            RegistryHive::LocalMachine => HKEY_LOCAL_MACHINE,
            RegistryHive::CurrentUser => HKEY_CURRENT_USER,
        }
    }
}

/// The key earlier versions registered their service IDs under.
pub const GUEST_COMMUNICATION_SERVICES_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices";

/// The vsock ports whose service IDs earlier versions registered: the graphics command stream
/// and process pipe, audio, video decoding, camera, sensors, the KeyMint root key and DNS.
pub const EARLIER_REGISTERED_PORTS: [u32; 8] = [5566, 5567, 5568, 5569, 5572, 5580, 5604, 5605];

/// How every `ElementName` earlier versions wrote begins
/// ("Desktop Subsystem for Android Graphics Command Stream", "... Audio", and so on).
pub const ELEMENT_NAME_PREFIX: &str = "Desktop Subsystem for Android";

/// What removing one registration did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// DSA's key was there and is gone now.
    Removed(Guid),
    /// There was no key.
    Absent(Guid),
    /// A key with that service ID belongs to another program: its `ElementName` is not DSA's.
    /// It stays.
    NotOurs(Guid, Option<String>),
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Whether the key `key` (under `root`) exists, and its `ElementName` when it has one that
/// fits in 255 characters. `Ok(None)` when there is no such key.
fn element_name(root: RegistryHive, key: &str) -> io::Result<Option<Option<String>>> {
    let key_wide = wide(key);
    let mut handle: HKEY = null_mut();
    // SAFETY: opening a key for reading with a valid name and output pointer.
    let code = unsafe {
        RegOpenKeyExW(
            root.hkey(),
            key_wide.as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut handle,
        )
    };
    match code {
        ERROR_SUCCESS => {}
        ERROR_FILE_NOT_FOUND => return Ok(None),
        other => return Err(io::Error::from_raw_os_error(other as i32)),
    }
    let value_wide = wide("ElementName");
    let mut buffer = vec![0u16; 256];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the key just opened, a valid value name and a buffer of `size` bytes.
    let code = unsafe {
        RegGetValueW(
            handle,
            std::ptr::null(),
            value_wide.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    // SAFETY: the handle just opened, closed once.
    unsafe { RegCloseKey(handle) };
    match code {
        ERROR_SUCCESS => {
            let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
            Ok(Some(Some(String::from_utf16_lossy(&buffer[..len]))))
        }
        // No ElementName, another type, or a name longer than any DSA wrote: not DSA's.
        _ => Ok(Some(None)),
    }
}

/// Removes the registration of `guid` under `base_path` in `root` when it is DSA's.
pub fn remove_registration_under(
    root: RegistryHive,
    base_path: &str,
    guid: Guid,
) -> Result<Removal, String> {
    let key = format!("{base_path}\\{guid}");
    let name = element_name(root, &key).map_err(|e| format!("reading {key}: {e}"))?;
    match name {
        None => Ok(Removal::Absent(guid)),
        Some(Some(name)) if name.starts_with(ELEMENT_NAME_PREFIX) => {
            let key_wide = wide(&key);
            // SAFETY: deleting a subkey by a valid NUL-terminated name. DSA's keys have no
            // subkeys, which RegDeleteKeyExW requires.
            let code =
                unsafe { RegDeleteKeyExW(root.hkey(), key_wide.as_ptr(), KEY_WOW64_64KEY, 0) };
            match code {
                ERROR_SUCCESS => Ok(Removal::Removed(guid)),
                ERROR_FILE_NOT_FOUND => Ok(Removal::Absent(guid)),
                other => Err(format!(
                    "removing {key}: {}",
                    io::Error::from_raw_os_error(other as i32)
                )),
            }
        }
        Some(other) => Ok(Removal::NotOurs(guid, other)),
    }
}

/// Removes every registration earlier versions made under `base_path` in `root`, and only
/// those. Returns what happened to each service ID, and a line for each that could not be
/// read or removed; it goes on with the others either way.
pub fn remove_earlier_registrations_under(
    root: RegistryHive,
    base_path: &str,
) -> (Vec<Removal>, Vec<String>) {
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for port in EARLIER_REGISTERED_PORTS {
        match remove_registration_under(root, base_path, Guid::vsock_service(port)) {
            Ok(removal) => done.push(removal),
            Err(why) => failed.push(why),
        }
    }
    (done, failed)
}

/// [`remove_earlier_registrations_under`] in the machine's registry, where earlier versions
/// registered. The installer runs it as SYSTEM.
pub fn remove_earlier_registrations() -> (Vec<Removal>, Vec<String>) {
    remove_earlier_registrations_under(RegistryHive::LocalMachine, GUEST_COMMUNICATION_SERVICES_KEY)
}
