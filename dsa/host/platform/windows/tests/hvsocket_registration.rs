//! DSA registers nothing under `GuestCommunicationServices`, and removes what earlier versions
//! registered there, and nothing else.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use dsa_host_windows::guid::Guid;
use dsa_host_windows::hvsocket_registration::{
    remove_earlier_registrations_under, remove_registration_under, RegistryHive, Removal,
    EARLIER_REGISTERED_PORTS, GUEST_COMMUNICATION_SERVICES_KEY,
};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_ALL_ACCESS, KEY_READ, REG_OPTION_NON_VOLATILE, REG_SZ,
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A stand-in for `GuestCommunicationServices` in this user's own hive, unique to the test.
fn test_base(name: &str) -> String {
    format!(
        r"Software\DesktopSubsystemForAndroid\TestHvSocketRegistration_{}_{name}",
        std::process::id()
    )
}

/// Makes the key `base\guid`, with an `ElementName` when one is given, as a registration does.
fn make_key(base: &str, guid: Guid, element_name: Option<&str>) {
    let path = wide(&format!("{base}\\{guid}"));
    let mut key: HKEY = null_mut();
    // SAFETY: creating a key in the current user's hive with valid strings and outputs.
    let code = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_ALL_ACCESS,
            std::ptr::null(),
            &mut key,
            null_mut(),
        )
    };
    assert_eq!(code, ERROR_SUCCESS, "creating {base}\\{guid}");
    if let Some(name) = element_name {
        let value = wide(name);
        let value_name = wide("ElementName");
        // SAFETY: writing a NUL-terminated string to the key just created.
        let code = unsafe {
            RegSetValueExW(
                key,
                value_name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        };
        assert_eq!(code, ERROR_SUCCESS);
    }
    // SAFETY: the key just created.
    unsafe { RegCloseKey(key) };
}

fn key_exists(base: &str, guid: Guid) -> bool {
    let path = wide(&format!("{base}\\{guid}"));
    let mut key: HKEY = null_mut();
    // SAFETY: opening a key for reading with a valid name and output pointer.
    let code = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_READ, &mut key) };
    if code == ERROR_SUCCESS {
        // SAFETY: the key just opened.
        unsafe { RegCloseKey(key) };
        true
    } else {
        false
    }
}

fn remove_base(base: &str) {
    let path = wide(base);
    // SAFETY: deleting the test's own tree in the current user's hive.
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, path.as_ptr()) };
}

#[test]
fn fr19_the_upgrade_removes_every_registration_an_earlier_dsa_made() {
    let base = test_base("ours");
    // What the installer and the service of earlier versions wrote.
    let names = [
        "Desktop Subsystem for Android Graphics Command Stream",
        "Desktop Subsystem for Android Graphics Process Pipe",
        "Desktop Subsystem for Android Audio",
        "Desktop Subsystem for Android Video Decoding",
        "Desktop Subsystem for Android Camera",
        "Desktop Subsystem for Android Sensors",
        "Desktop Subsystem for Android KeyMint Root Key",
        "Desktop Subsystem for Android DNS",
    ];
    for (port, name) in EARLIER_REGISTERED_PORTS.iter().zip(names) {
        make_key(&base, Guid::vsock_service(*port), Some(name));
    }
    let (done, failed) = remove_earlier_registrations_under(RegistryHive::CurrentUser, &base);
    assert!(failed.is_empty(), "{failed:?}");
    for port in EARLIER_REGISTERED_PORTS {
        let guid = Guid::vsock_service(port);
        assert!(
            done.contains(&Removal::Removed(guid)),
            "port {port}: {done:?}"
        );
        assert!(!key_exists(&base, guid), "port {port} is still registered");
    }
    remove_base(&base);
}

#[test]
fn fr19_the_upgrade_leaves_other_programs_keys() {
    let base = test_base("theirs");
    // Another program registered one of the same vsock ports under its own name, one with no
    // name, and a service ID DSA never used.
    let same_port = Guid::vsock_service(5566);
    let unnamed = Guid::vsock_service(5604);
    let other_port = Guid::vsock_service(5700);
    make_key(&base, same_port, Some("Another Program's Graphics"));
    make_key(&base, unnamed, None);
    make_key(
        &base,
        other_port,
        Some("Desktop Subsystem for Android Something New"),
    );
    let (done, failed) = remove_earlier_registrations_under(RegistryHive::CurrentUser, &base);
    assert!(failed.is_empty(), "{failed:?}");
    assert!(done.contains(&Removal::NotOurs(
        same_port,
        Some("Another Program's Graphics".into())
    )));
    assert!(done.contains(&Removal::NotOurs(unnamed, None)));
    assert!(key_exists(&base, same_port));
    assert!(key_exists(&base, unnamed));
    assert!(
        key_exists(&base, other_port),
        "a service ID DSA never used was removed"
    );
    remove_base(&base);
}

#[test]
fn fr19_removing_again_or_with_nothing_there_succeeds() {
    let base = test_base("again");
    let guid = Guid::vsock_service(5568);
    make_key(&base, guid, Some("Desktop Subsystem for Android Audio"));
    assert_eq!(
        remove_registration_under(RegistryHive::CurrentUser, &base, guid),
        Ok(Removal::Removed(guid))
    );
    assert_eq!(
        remove_registration_under(RegistryHive::CurrentUser, &base, guid),
        Ok(Removal::Absent(guid))
    );
    // The whole key missing, as on a computer that never had DSA.
    let (done, failed) =
        remove_earlier_registrations_under(RegistryHive::CurrentUser, &test_base("none"));
    assert!(failed.is_empty(), "{failed:?}");
    assert!(done.iter().all(|r| matches!(r, Removal::Absent(_))));
    remove_base(&base);
}

/// Every file under `dir` with one of `extensions`.
fn files(dir: &Path, extensions: &[&str], found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().unwrap().to_string_lossy();
            if name != "target" && name != "bin" && name != "obj" && !name.starts_with('.') {
                files(&path, extensions, found);
            }
        } else if path
            .extension()
            .is_some_and(|e| extensions.iter().any(|x| e == *x))
        {
            found.push(path);
        }
    }
}

#[test]
fn fr19_no_code_path_writes_under_guest_communication_services() {
    let host = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut sources = Vec::new();
    files(&host, &["rs", "cs", "wxs", "ps1", "cpp", "h"], &mut sources);
    assert!(sources.len() > 100, "found only {} sources", sources.len());
    let leaf = GUEST_COMMUNICATION_SERVICES_KEY
        .rsplit('\\')
        .next()
        .unwrap();
    let writes = [
        "RegCreateKey",
        "RegSetValue",
        "RegSetKeySecurity",
        "New-Item",
        "Set-ItemProperty",
        "New-ItemProperty",
        "<RegistryKey",
        "<RegistryValue",
        "CreateSubKey",
        "SetValue",
    ];
    let this_test = Path::new(file!()).file_name().unwrap();
    for path in sources {
        if path.file_name() == Some(this_test) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if !text.contains(leaf) {
            continue;
        }
        for write in writes {
            assert!(
                !text.contains(write),
                "{} names {leaf} and writes the registry ({write})",
                path.display()
            );
        }
    }
}

#[test]
fn fr19_the_installer_has_no_guest_communication_services_component() {
    let wxs = Path::new(env!("CARGO_MANIFEST_DIR")).join("installer/dsa.wxs");
    let text = std::fs::read_to_string(&wxs).unwrap();
    assert!(
        !text.contains("GuestCommunicationServices"),
        "the installer still names GuestCommunicationServices"
    );
    // It removes what earlier versions registered, from the package's own dsa-hostd.
    assert!(text.contains("remove-hvsocket-registrations"));
}
