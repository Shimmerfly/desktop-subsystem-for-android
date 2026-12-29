//! The service's update store and its check loop, one turn at a time.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dsa_host_core::host_config::UpdateSettings;
use dsa_host_core::settings::{FileSettings, SettingsStore};
use dsa_host_core::update::manifest::{FileEntry, ImageEntry, Manifest, FORMAT};
use dsa_host_core::update::policy::InstalledImage;
use dsa_host_core::update::service::{
    open_updates, open_updates_or_disable, Download, DownloadAnnouncer, UpdateCheck, UpdateChecker,
    UpdateNotices, Updates, UpdatesConfig, FIRST_CHECK_DELAY, FIRST_IMAGE_RETRY,
};
use dsa_host_core::update::store::{Fetch, ImageStore};
use dsa_host_core::update::versions::{AndroidVersions, Channel};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "update-checks-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn image(version: &str, major: u32, build: u64) -> InstalledImage {
    InstalledImage {
        version: version.into(),
        android_major: major,
        build,
    }
}

/// A complete older-style image in `images/<version>` of the store at `root`.
fn put_image(root: &std::path::Path, version: &str) {
    let dir = root.join("images").join(version);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("system.vhdx"), b"vhdxfile and more").unwrap();
}

fn config<'a>(
    root: &'a std::path::Path,
    first: &'a InstalledImage,
    bundled: Option<&'a InstalledImage>,
) -> UpdatesConfig<'a> {
    UpdatesConfig {
        images_dir: Some(root),
        first_image: Some(first),
        installed_images_dir: None,
        bundled_image: bundled,
        boot_timeout_secs: None,
        preset_dir: None,
    }
}

#[test]
fn fr14_no_store_in_the_configuration_is_no_updates() {
    let none = UpdatesConfig {
        images_dir: None,
        first_image: None,
        installed_images_dir: None,
        bundled_image: None,
        boot_timeout_secs: None,
        preset_dir: None,
    };
    assert!(open_updates(none, "t").unwrap().is_none());
}

#[test]
fn fr1_opening_the_store_applies_the_installers_preset_once() {
    let root = scratch("preset");
    let first = image("16.0.1", 16, 1);
    put_image(&root, "16.0.1");
    let preset = scratch("preset-dir");
    std::fs::write(
        preset.join("installer-preset.json"),
        r#"{"android_major": 16}"#,
    )
    .unwrap();
    let mut with = config(&root, &first, None);
    with.preset_dir = Some(&preset);
    let updates = open_updates(with, "t").unwrap().unwrap();
    let state = updates.store.state().unwrap();
    assert_eq!(state.preset_major, Some(16));
    assert_eq!(state.pinned_major(), Some(16));
}

#[test]
fn fr14_the_boot_timeout_defaults_to_five_minutes() {
    let root = scratch("timeout");
    let first = image("16.0.1", 16, 1);
    put_image(&root, "16.0.1");
    let updates = open_updates(config(&root, &first, None), "t")
        .unwrap()
        .unwrap();
    assert_eq!(updates.boot_timeout, Duration::from_secs(300));
    let mut with = config(&root, &first, None);
    with.boot_timeout_secs = Some(30);
    let updates = open_updates(with, "t").unwrap().unwrap();
    assert_eq!(updates.boot_timeout, Duration::from_secs(30));
}

#[test]
fn fr14_bundled_newer_image_becomes_current_on_trial() {
    let root = scratch("bundled");
    let old = image("16.0.1", 16, 1);
    let new = image("16.0.2", 16, 2);
    put_image(&root, "16.0.1");
    // The store has been used with the old image.
    open_updates(config(&root, &old, None), "t").unwrap();
    put_image(&root, "16.0.2");
    let updates = open_updates(config(&root, &old, Some(&new)), "t")
        .unwrap()
        .unwrap();
    let state = updates.store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(state.on_trial);
    assert_eq!(state.previous.unwrap().version, "16.0.1");
    // The next start keeps it.
    let updates = open_updates(config(&root, &old, Some(&new)), "t")
        .unwrap()
        .unwrap();
    assert_eq!(updates.store.state().unwrap().current.version, "16.0.2");
}

#[test]
fn fr14_broken_current_image_moves_to_a_usable_one() {
    let root = scratch("broken");
    let first = image("16.0.1", 16, 1);
    let state = r#"{"current": {"version": "16.0.9", "android_major": 16, "build": 9}}"#;
    std::fs::write(root.join("state.json"), state).unwrap();
    // 16.0.9 has no files; 16.0.1, the installer's image, has.
    put_image(&root, "16.0.1");
    let updates = open_updates(config(&root, &first, None), "t")
        .unwrap()
        .unwrap();
    assert_eq!(updates.store.state().unwrap().current.version, "16.0.1");
}

#[test]
fn fr14_no_bundled_image_is_not_reported_broken() {
    // An installation that bundled no image names its first image only; it opens, and the
    // first check downloads one.
    let root = scratch("none");
    let none = image("none", 0, 0);
    let updates = open_updates(config(&root, &none, None), "t")
        .unwrap()
        .unwrap();
    assert!(!updates.store.has_image("none"));
}

#[test]
fn fr14_a_users_store_boots_the_installers_image_in_place_and_downloads_into_its_own_folder() {
    // The installer's image is in the computer's folder, which the user's agent may not
    // write; each user's store is in their own folder.
    let computer = scratch("computer");
    put_image(&computer, "16.0.1");
    let installed = computer.join("images");
    let first = image("16.0.1", 16, 1);
    let alice = scratch("alice");
    let mut with = config(&alice, &first, Some(&first));
    with.installed_images_dir = Some(&installed);
    let updates = open_updates(with, "t").unwrap().unwrap();
    let store = &updates.store;
    assert_eq!(store.state().unwrap().current, first);
    assert_eq!(store.image_dir("16.0.1"), installed.join("16.0.1"));
    assert_eq!(store.installed_version().as_deref(), Some("16.0.1"));
    assert!(alice.join("state.json").is_file());
    assert!(!computer.join("state.json").exists());

    // A newer image goes into the user's own folder.
    let contents = b"image 16.0.2".to_vec();
    let entry = ImageEntry {
        version: "16.0.2".into(),
        android_major: 16,
        build: 2,
        files: vec![FileEntry {
            name: "system.vhdx".into(),
            url: "mem://images/16.0.2/system.vhdx".into(),
            size: contents.len() as u64,
            sha256: hex(&Sha256::digest(&contents)),
        }],
    };
    let list = Manifest {
        format: FORMAT,
        supported_majors: vec![16],
        images: vec![entry.clone()],
    };
    let mut files = HashMap::new();
    files.insert(
        "mem://images/16.0.2/system.vhdx".to_string(),
        contents.clone(),
    );
    let server = Counting {
        calls: AtomicUsize::new(0),
        files,
    };
    store.stage(&entry, &list, &server).unwrap();
    assert_eq!(
        store.image_dir("16.0.2"),
        alice.join("images").join("16.0.2")
    );
    assert_eq!(
        std::fs::read(alice.join("images/16.0.2/system.vhdx")).unwrap(),
        contents
    );
    assert!(!installed.join("16.0.2").exists());

    // Going back to the installer's image leaves its files where they are.
    assert_eq!(store.roll_back().unwrap(), first);
    assert!(installed.join("16.0.1/system.vhdx").is_file());
    assert_eq!(store.installed_version().as_deref(), Some("16.0.1"));

    // A second user of the computer boots the same image, with a store of their own.
    let bob = scratch("bob");
    let mut with = config(&bob, &first, Some(&first));
    with.installed_images_dir = Some(&installed);
    let theirs = open_updates(with, "t").unwrap().unwrap();
    assert_eq!(theirs.store.installed_version().as_deref(), Some("16.0.1"));
    assert_eq!(theirs.store.image_dir("16.0.1"), installed.join("16.0.1"));
}

#[test]
fn fr14_a_store_that_cannot_be_opened_turns_updates_off_and_says_why() {
    let root = scratch("unopenable");
    let first = image("16.0.1", 16, 1);
    // The state names an image that is not a plain name, which the store refuses.
    std::fs::write(root.join("state.json"), "not json").unwrap();
    let disabled = match open_updates_or_disable(config(&root, &first, None), "t") {
        Err(disabled) => disabled,
        Ok(_) => panic!("a store with a broken state opened"),
    };
    assert!(!disabled.reason.is_empty());
    let why = disabled.report().unwrap_err();
    assert!(
        why.starts_with("image updates are off: ") && why.contains(&disabled.reason),
        "{why}"
    );
    assert!(disabled.choose(Channel::Latest, false).is_err());
    assert!(!disabled.needs_administrator());
}

struct Counting {
    calls: AtomicUsize,
    files: HashMap<String, Vec<u8>>,
}

impl Counting {
    fn nothing() -> Counting {
        Counting {
            calls: AtomicUsize::new(0),
            files: HashMap::new(),
        }
    }
}

impl Fetch for Counting {
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let bytes = self
            .files
            .get(url)
            .ok_or_else(|| format!("{url}: HTTP 404"))?;
        out.write_all(bytes).map_err(|e| e.to_string())?;
        Ok(bytes.len() as u64)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn signer() -> SigningKey {
    SigningKey::from_bytes(&[3; 32])
}

fn settings() -> UpdateSettings {
    UpdateSettings {
        list_url: "mem://list.json".into(),
        trusted_keys: vec![hex(signer().verifying_key().as_bytes())],
        check_interval_hours: 24,
        boot_timeout_secs: 300,
        program_list_url: None,
        prerelease_program_list_url: None,
        channel: None,
        program: true,
        program_dir: None,
    }
}

/// A server whose signed list offers 16.0.2.
fn server_of_a_newer_image() -> Counting {
    let contents = b"image 16.0.2".to_vec();
    let url = "mem://images/16.0.2/system.vhdx".to_string();
    let entry = ImageEntry {
        version: "16.0.2".into(),
        android_major: 16,
        build: 2,
        files: vec![FileEntry {
            name: "system.vhdx".into(),
            url: url.clone(),
            size: contents.len() as u64,
            sha256: hex(&Sha256::digest(&contents)),
        }],
    };
    let list = serde_json::to_vec(&Manifest {
        format: FORMAT,
        supported_majors: vec![16],
        images: vec![entry],
    })
    .unwrap();
    let mut files = HashMap::new();
    files.insert(url, contents);
    files.insert(
        "mem://list.json.sig".into(),
        hex(&signer().sign(&list).to_bytes()).into_bytes(),
    );
    files.insert("mem://list.json".into(), list);
    Counting {
        calls: AtomicUsize::new(0),
        files,
    }
}

struct Rig {
    checker: UpdateChecker,
    updates: Updates,
    settings: Arc<FileSettings>,
    base: Instant,
}

/// A checker over a store that has its first image (`with_image`) or has none yet.
fn rig(with_image: bool) -> Rig {
    let root = scratch("rig");
    let first = if with_image {
        put_image(&root, "16.0.1");
        image("16.0.1", 16, 1)
    } else {
        image("none", 0, 0)
    };
    let updates = open_updates(config(&root, &first, None), "t")
        .unwrap()
        .unwrap();
    let settings = Arc::new(FileSettings::new(
        scratch("rig-settings"),
        &dsa_host_core::android_settings::LAYOUT,
    ));
    let base = Instant::now();
    let checker = UpdateChecker::new(
        UpdateCheck {
            settings: settings_for_test(),
            updates: updates.clone(),
            store: Arc::clone(&settings) as Arc<dyn SettingsStore>,
            build: "t".into(),
        },
        base,
    )
    .unwrap();
    Rig {
        checker,
        updates,
        settings,
        base,
    }
}

fn settings_for_test() -> UpdateSettings {
    settings()
}

#[test]
fn fr14_first_image_is_checked_at_once() {
    let mut rig = rig(false);
    assert_eq!(rig.checker.next_check(), rig.base);
    let fetch = Counting::nothing();
    assert!(rig.checker.tick(rig.base, &fetch));
    assert_eq!(fetch.calls.load(Ordering::Relaxed), 1);
}

#[test]
fn fr14_an_image_in_place_is_checked_after_a_minute() {
    let mut rig = rig(true);
    assert_eq!(rig.checker.next_check(), rig.base + FIRST_CHECK_DELAY);
    let fetch = Counting::nothing();
    assert!(!rig.checker.tick(rig.base + Duration::from_secs(1), &fetch));
    assert_eq!(fetch.calls.load(Ordering::Relaxed), 0);
}

#[test]
fn fr14_nfr3_turned_off_updates_are_checked_once_turned_on_and_not_on_a_clock() {
    let mut rig = rig(true);
    // The image is of the one major the release list supports, so no switch of Android version
    // is waiting; only then is the list left unread (the built-in majors are newer than the
    // test image).
    rig.updates.store.follow_supported(&[16]).unwrap();
    let mut machine = rig.settings.machine();
    machine.image_updates = false;
    rig.settings.set_machine(machine.clone()).unwrap();
    let fetch = Counting::nothing();
    let due = rig.base + FIRST_CHECK_DELAY;
    assert!(rig.checker.tick(due, &fetch));
    assert_eq!(
        fetch.calls.load(Ordering::Relaxed),
        0,
        "the list is not read"
    );
    // Nothing looks at the settings again by itself: whoever waits is told of a change.
    assert!(rig.checker.next_check() >= due + Duration::from_secs(3600));
    assert!(!rig.checker.tick(due + Duration::from_secs(1), &fetch));
    let changed = dsa_host_core::queue::Bell::new();
    rig.checker.ring_on_change(&changed);
    let (told, tell) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = told.send(changed.wait(&mut 0));
    });
    // Turned on again, the list is read at once.
    machine.image_updates = true;
    rig.settings.set_machine(machine).unwrap();
    assert_eq!(tell.recv_timeout(Duration::from_secs(10)), Ok(true));
    assert!(rig.checker.tick(due + Duration::from_secs(2), &fetch));
    assert!(fetch.calls.load(Ordering::Relaxed) > 0);
}

/// `dsa android install-image` writes the store from a program of its own while the service runs.
#[test]
fn fr14_nfr3_an_image_another_program_installs_is_heard() {
    let root = scratch("another-program");
    put_image(&root, "16.0.1");
    let first = image("16.0.1", 16, 1);
    let updates = open_updates(config(&root, &first, None), "t")
        .unwrap()
        .unwrap();
    let changed = dsa_host_core::queue::Bell::new();
    updates.store.ring_on_change(&changed);
    let other = ImageStore::open(&root, &first).unwrap();
    let mut seen = 0;
    for build in [2, 3] {
        // What was written before has been told once nothing more comes.
        loop {
            let before = seen;
            changed.wait_until(&mut seen, Some(Instant::now() + Duration::from_millis(500)));
            if seen == before {
                break;
            }
        }
        let version = format!("16.0.{build}");
        put_image(&root, &version);
        assert!(other.adopt_bundled(&image(&version, 16, build)).unwrap());
        let before = seen;
        changed.wait_until(&mut seen, Some(Instant::now() + Duration::from_secs(20)));
        assert_ne!(seen, before, "{version} was not heard");
    }
}

/// microG is looked for in the turns of these checks, so they go on with a check and not with one
/// that the settings turned off.
#[test]
fn fr43_what_android_gets_beside_its_image_has_the_same_turns_and_the_same_switch() {
    let mut rig = rig(true);
    rig.updates.store.follow_supported(&[16]).unwrap();
    let fetch = Counting::nothing();
    let turn = |rig: &Rig| rig.updates.turns.now();
    assert_eq!(turn(&rig), 0);
    assert!(!rig.checker.tick(rig.base, &fetch), "the first is not due");
    assert_eq!(turn(&rig), 0);
    let first = rig.base + FIRST_CHECK_DELAY;
    assert!(rig.checker.tick(first, &fetch));
    assert_eq!(turn(&rig), 1, "also when the image list could not be read");
    let mut machine = rig.settings.machine();
    machine.image_updates = false;
    rig.settings.set_machine(machine.clone()).unwrap();
    let second = rig.checker.next_check();
    assert!(rig.checker.tick(second, &fetch));
    assert_eq!(turn(&rig), 1, "turned off");
    machine.image_updates = true;
    rig.settings.set_machine(machine).unwrap();
    assert!(rig.checker.tick(second, &fetch));
    assert_eq!(
        turn(&rig),
        2,
        "the one that was due comes once it is turned on"
    );
}

#[test]
fn fr14_download_progress_is_announced_once_per_percent() {
    let notices = UpdateNotices::default();
    let entry = ImageEntry {
        version: "16.0.2".into(),
        android_major: 16,
        build: 2,
        files: vec![],
    };
    let mut announcer = DownloadAnnouncer::default();
    let at = |done| Download {
        image: &entry,
        done,
        total: 1000,
    };
    announcer.announce(&at(0), "t", &notices);
    assert!(notices.get().unwrap().contains("0%"));
    notices.set("changed by someone else");
    // The same whole percent does not rewrite the notice.
    announcer.announce(&at(5), "t", &notices);
    assert_eq!(notices.get().as_deref(), Some("changed by someone else"));
    announcer.announce(&at(10), "t", &notices);
    assert!(notices.get().unwrap().contains("1%"));
}

#[test]
fn fr14_first_image_failure_tells_when_it_retries() {
    let mut rig = rig(false);
    let fetch = Counting::nothing();
    assert!(rig.checker.tick(rig.base, &fetch));
    let notice = rig.updates.notices.get().unwrap();
    assert!(
        notice.contains("could not be downloaded yet") && notice.contains("in 5 minutes"),
        "{notice}"
    );
    assert!(rig.checker.next_check() >= rig.base + FIRST_IMAGE_RETRY);
}

#[test]
fn fr46_the_profile_follows_the_version_of_the_installed_image() {
    let root = scratch("profile-version");
    let first = image("16.0.1", 16, 1);
    put_image(&root, "16.0.1");
    let updates = open_updates(config(&root, &first, None), "t")
        .unwrap()
        .unwrap();
    let store = &updates.store;
    let told = Arc::new(Mutex::new(Vec::new()));
    let tell = Arc::clone(&told);
    store
        .follow_installed_android(move |major| tell.lock().unwrap().push(major))
        .unwrap();
    let take = || std::mem::take(&mut *told.lock().unwrap());
    assert_eq!(take(), [Some(16)], "told at once");
    // What a release list offers is not what is installed.
    store.follow_supported(&[16, 17]).unwrap();
    assert!(take().is_empty());
    put_image(&root, "17.0.2");
    assert!(store.adopt_bundled(&image("17.0.2", 17, 2)).unwrap());
    assert_eq!(take(), [Some(17)]);
}

#[test]
fn fr14_a_new_image_is_announced_and_the_host_told() {
    let mut rig = rig(true);
    let fetch = server_of_a_newer_image();
    let changed = dsa_host_core::queue::Bell::new();
    rig.updates.store.ring_on_change(&changed);
    assert!(rig.checker.tick(rig.base + FIRST_CHECK_DELAY, &fetch));
    let mut rung = 0;
    changed.wait_until(&mut rung, Some(Instant::now()));
    assert_ne!(rung, 0, "who follows the store was not told");
    assert!(rig
        .updates
        .notices
        .get()
        .unwrap()
        .contains("16.0.2 is downloaded"));
    assert_eq!(rig.updates.store.state().unwrap().current.version, "16.0.2");
}

#[test]
fn fr14_a_user_choosing_a_version_is_checked_for_at_once() {
    let mut rig = rig(true);
    rig.updates.check_now.request();
    let fetch = Counting::nothing();
    assert!(rig.checker.tick(rig.base + Duration::from_secs(1), &fetch));
    assert!(fetch.calls.load(Ordering::Relaxed) > 0);
}

#[test]
fn fr14_a_failed_trial_with_no_way_back_is_checked_even_with_updates_off() {
    use dsa_host_core::update::store::FailedTrial;
    // The image on trial did not start and there is no image to go back to: no Android starts
    // here, as with no image at all, so only a newer image gets the user out.
    let mut rig = rig(true);
    rig.updates.store.follow_supported(&[16]).unwrap();
    let mut state = rig.updates.store.state().unwrap();
    state.on_trial = true;
    state.trial_failed = Some(FailedTrial {
        version: "16.0.1".into(),
        reason: "the agent did not connect".into(),
    });
    let root = rig
        .updates
        .store
        .image_dir("x")
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap()
        .to_path_buf();
    std::fs::write(root.join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();
    let mut machine = rig.settings.machine();
    machine.image_updates = false;
    rig.settings.set_machine(machine).unwrap();

    let fetch = server_of_a_newer_image();
    assert!(rig.checker.tick(rig.base + FIRST_CHECK_DELAY, &fetch));
    assert!(
        fetch.calls.load(Ordering::Relaxed) > 0,
        "the list is read although updates are off"
    );
    let state = rig.updates.store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(state.on_trial);
    assert_eq!(state.failed, ["16.0.1"]);
}

/// A whole image as DSA 1.0 to 1.2 published them: it holds the VM's kernel (`Image` on ARM64).
fn put_vm_image(root: &std::path::Path, image: &InstalledImage, kernel: &str) {
    let dir = root.join("images").join(&image.version);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("system.vhdx"), b"vhdxfile and more").unwrap();
    std::fs::write(dir.join(kernel), b"a kernel").unwrap();
    let manifest = serde_json::json!({
        "version": image.version,
        "android_major": image.android_major,
        "build": image.build,
        "files": {"system.vhdx": {"size": 17}, kernel: {"size": 8}},
        "direct_mapped": {"fstab_suffix": "dsa_dax"},
    });
    std::fs::write(dir.join("image.json"), manifest.to_string()).unwrap();
}

/// A store as DSA 1.2 left it, its image `image` current and `on_trial` or not.
fn store_of_dsa_1(name: &str, image: &InstalledImage, on_trial: bool) -> PathBuf {
    let root = scratch(name);
    put_vm_image(&root, image, "bzImage");
    let state = serde_json::json!({
        "current": image,
        "previous": null,
        "on_trial": on_trial,
        "channel": "latest",
        "supported_majors": [16, 17],
    });
    std::fs::write(root.join("state.json"), state.to_string()).unwrap();
    root
}

/// A server whose signed list offers `offered`, each an image of one file.
fn server_offering(offered: &[&InstalledImage]) -> Counting {
    let mut files = HashMap::new();
    let images = offered
        .iter()
        .map(|image| {
            let contents = format!("image {}", image.version).into_bytes();
            let url = format!("mem://images/{}/system.vhdx", image.version);
            files.insert(url.clone(), contents.clone());
            ImageEntry {
                version: image.version.clone(),
                android_major: image.android_major,
                build: image.build,
                files: vec![FileEntry {
                    name: "system.vhdx".into(),
                    url,
                    size: contents.len() as u64,
                    sha256: hex(&Sha256::digest(&contents)),
                }],
            }
        })
        .collect();
    let list = serde_json::to_vec(&Manifest {
        format: FORMAT,
        supported_majors: vec![16, 17],
        images,
    })
    .unwrap();
    files.insert(
        "mem://list.json.sig".into(),
        hex(&signer().sign(&list).to_bytes()).into_bytes(),
    );
    files.insert("mem://list.json".into(), list);
    Counting {
        calls: AtomicUsize::new(0),
        files,
    }
}

/// The checker of a service over the store at `root`, with image updates turned off by the user.
fn checker_with_updates_off(updates: &Updates, base: Instant) -> UpdateChecker {
    let settings = Arc::new(FileSettings::new(
        scratch("vm-settings"),
        &dsa_host_core::android_settings::LAYOUT,
    ));
    let mut machine = settings.machine();
    machine.image_updates = false;
    settings.set_machine(machine).unwrap();
    UpdateChecker::new(
        UpdateCheck {
            settings: settings_for_test(),
            updates: updates.clone(),
            store: settings as Arc<dyn SettingsStore>,
            build: "t".into(),
        },
        base,
    )
    .unwrap()
}

#[test]
fn fr14_an_image_dsa_1_ran_in_a_vm_is_replaced_by_the_newest_one_for_this_dsa() {
    use dsa_host_core::update::store::image_is_usable;
    let none = image("none", 0, 0);
    // The last image of DSA 1.2 has a higher revision than the newest one for this DSA.
    let old = image("17.0.0-16373615-30.2", 17, 1637361530);
    let new = image("17.0.0-16373615-25", 17, 1637361525);
    for on_trial in [false, true] {
        let root = store_of_dsa_1("from-dsa-1", &old, on_trial);
        let updates = open_updates(config(&root, &none, None), "t")
            .unwrap()
            .unwrap();
        let store = &updates.store;
        let old_dir = root.join("images").join(&old.version);
        assert!(!image_is_usable(&old_dir));
        assert!(!store.has_image(&old.version));
        assert_eq!(store.installed_version(), None);
        // The user is told from the start, before anything is downloaded.
        let notice = updates.notices.get().unwrap();
        assert!(
            notice.contains(&old.version) && notice.contains("cannot start it"),
            "{notice}"
        );
        // Without an image to start, the list is read at once, also with image updates off.
        let base = Instant::now();
        let mut checker = checker_with_updates_off(&updates, base);
        assert_eq!(checker.next_check(), base);
        assert!(checker.tick(base, &server_offering(&[&new])));
        let state = store.state().unwrap();
        assert_eq!(state.current, new);
        assert!(state.on_trial);
        // The old files go once the new image has booted, and not before.
        assert!(old_dir.is_dir());
        store.confirm().unwrap();
        assert!(!old_dir.exists());
    }
}

#[test]
fn fr14_an_image_dsa_1_ran_in_a_vm_is_never_replaced_by_one_of_an_older_major() {
    // Android 16 cannot read the data Android 17 wrote, and a start of it would erase that data.
    let none = image("none", 0, 0);
    let old = image("17.0.0-16373615-30", 17, 1637361530);
    let older_major = image("16.0.0-14159265-40", 16, 1415926540);
    let root = store_of_dsa_1("older-major", &old, false);
    put_image(&root, "16.0.0-14159265-40");
    let updates = open_updates(config(&root, &none, Some(&older_major)), "t")
        .unwrap()
        .unwrap();
    assert_eq!(updates.store.state().unwrap().current, old);
    let base = Instant::now();
    let mut checker = checker_with_updates_off(&updates, base);
    assert!(checker.tick(base, &server_offering(&[&older_major])));
    assert_eq!(updates.store.state().unwrap().current, old);
    // It goes on asking every few minutes.
    assert!(checker.next_check() <= Instant::now() + FIRST_IMAGE_RETRY);
}

#[test]
fn fr14_the_packages_image_replaces_one_dsa_1_ran_in_a_vm_whatever_its_revision() {
    let old = image("17.0.0-16373615-30", 17, 1637361530);
    let bundled = image("17.0.0-16373615-25", 17, 1637361525);
    let root = store_of_dsa_1("bundled-over-dsa-1", &old, false);
    put_image(&root, "17.0.0-16373615-25");
    let updates = open_updates(config(&root, &old, Some(&bundled)), "t")
        .unwrap()
        .unwrap();
    let state = updates.store.state().unwrap();
    assert_eq!(state.current, bundled);
    assert!(state.on_trial);
    assert_eq!(
        state.previous, None,
        "nothing here goes back to a VM's image"
    );
}

#[test]
fn fr14_a_failed_first_image_after_dsa_1_leaves_the_data_to_no_older_major() {
    let none = image("none", 0, 0);
    let old = image("17.0.0-16373615-30", 17, 1637361530);
    let new = image("17.0.0-16373615-25", 17, 1637361525);
    let newer = image("17.0.0-16373615-26", 17, 1637361526);
    let older_major = image("16.0.0-14159265-40", 16, 1415926540);
    let root = store_of_dsa_1("failed-after-dsa-1", &old, false);
    let updates = open_updates(config(&root, &none, None), "t")
        .unwrap()
        .unwrap();
    let store = &updates.store;
    let mut checker = checker_with_updates_off(&updates, Instant::now());
    assert!(checker.tick(Instant::now(), &server_offering(&[&new])));
    // The trial fails, and there is nothing to go back to that starts.
    assert_eq!(
        store
            .way_back_problem(dsa_protocol::SCHEMA_HASH_HEX)
            .unwrap(),
        None
    );
    store.roll_back_because("the kernel stopped").unwrap();
    assert_eq!(store.state().unwrap().current, old);
    assert_eq!(store.installed_version(), None);
    // The next check takes a newer build of the same major, and never the older major.
    let later = Instant::now() + FIRST_IMAGE_RETRY;
    assert!(checker.tick(later, &server_offering(&[&new, &older_major])));
    assert_eq!(store.state().unwrap().current, old);
    let later = later + FIRST_IMAGE_RETRY * 2;
    assert!(checker.tick(later, &server_offering(&[&new, &older_major, &newer])));
    assert_eq!(store.state().unwrap().current, newer);
}
