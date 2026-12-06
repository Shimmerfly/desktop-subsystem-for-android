//! The macOS configuration file, read through the rules every host shares.

use std::path::Path;
use std::time::Duration;

use dsa_host_core::host_config::HostConfigFile;
use dsa_host_macos::host_config::MacHostConfig;

const STORE: &str = r#"{
  "images_dir": "/Library/Application Support/DSA",
  "first_image": { "version": "16.0.0-1", "android_major": 16, "build": 1 },
  "update": { "list_url": "https://example.invalid/images.json", "trusted_keys": [],
              "boot_timeout_secs": 90 }
}"#;

/// The configuration the installer package writes (build-app.sh fills it in).
const PACKAGE_CONFIG: &str = include_str!("../packaging/installer/dsa-hostd.json.in");

#[test]
fn fr10_the_file_gets_the_shared_defaults() {
    let config = MacHostConfig::parse(STORE).unwrap();
    assert_eq!(config.control_port, 5000);
    assert_eq!(config.log_port, 5001);
    let session = config.session_config();
    assert_eq!(session.connect_timeout, Duration::from_secs(120));
    assert_eq!(session.stop_timeout, Duration::from_secs(30));
    assert_eq!(session.doze_delay, Duration::from_secs(30));
    assert_eq!(session.freeze_after, None);
}

#[test]
fn fr14_the_update_store_is_the_users_and_the_installers_image_is_read_in_place() {
    let config = MacHostConfig::parse(STORE).unwrap();
    let alice = config.user(Path::new("/Users/alice"));
    let store = config.updates_config_for(&alice);
    // The agent runs as the user: it downloads into the user's folder, never into the
    // computer's, which only an administrator may write.
    assert_eq!(
        store.images_dir,
        Some(Path::new("/Users/alice/Library/Application Support/DSA"))
    );
    assert_eq!(
        store.installed_images_dir,
        Some(Path::new("/Library/Application Support/DSA/images"))
    );
    assert_eq!(store.first_image.map(|i| i.build), Some(1));
    // A newer package's image is taken up over what the user's store booted.
    assert_eq!(store.bundled_image.map(|i| i.build), Some(1));
    assert_eq!(store.boot_timeout_secs, Some(90));
    assert!(config.image_updates_available());
    // A second user of the Mac has a store of their own and reads the same installed image.
    let bob = config.user(Path::new("/Users/bob"));
    let theirs = config.updates_config_for(&bob);
    assert_eq!(
        theirs.images_dir,
        Some(Path::new("/Users/bob/Library/Application Support/DSA"))
    );
    assert_eq!(theirs.installed_images_dir, store.installed_images_dir);
}

#[test]
fn fr14_a_folder_booted_as_it_is_has_no_store() {
    let config = MacHostConfig::parse(r#"{"image_dir": "/tmp/image"}"#).unwrap();
    let alice = config.user(Path::new("/Users/alice"));
    let store = config.updates_config_for(&alice);
    assert_eq!(store.images_dir, None);
    assert_eq!(store.installed_images_dir, None);
    assert!(!config.image_updates_available());
}

#[test]
fn fr1_the_packages_configuration_names_its_image_and_takes_updates() {
    let text = PACKAGE_CONFIG
        .replace("@IMAGE_VERSION@", "17.0.0-16373615-15")
        .replace("@ANDROID_MAJOR@", "17")
        .replace("@BUILD@", "1637361515")
        .replace(
            "@IMAGE_LIST_URL@",
            "https://github.com/thisisthepy/desktop-subsystem-for-android/releases/download/images/images-arm64.json",
        )
        .replace(
            "@TRUSTED_KEY@",
            // The public key of RFC 8032's first test vector.
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        )
        .replace("@CHANNEL@", "prerelease");
    assert!(!text.contains('@'), "a placeholder is left: {text}");
    let config = MacHostConfig::parse(&text).unwrap();
    let first = config.first_image.as_ref().unwrap();
    assert_eq!(first.version, "17.0.0-16373615-15");
    assert_eq!(first.android_major, 17);
    assert_eq!(
        config.images_dir.as_deref(),
        Some(Path::new("/Library/Application Support/DSA"))
    );
    let update = config.update.as_ref().unwrap();
    assert!(update.list_url.ends_with("/images-arm64.json"));
    assert_eq!(update.keys().unwrap().len(), 1);
    assert!(config.image_updates_available());
    let alice = config.user(Path::new("/Users/alice"));
    let store = config.updates_config_for(&alice);
    assert_eq!(
        store.images_dir,
        Some(Path::new("/Users/alice/Library/Application Support/DSA"))
    );
}
