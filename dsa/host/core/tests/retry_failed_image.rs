//! An Android image that failed its trial is tried again exactly when the service says it will
//! be: once a new version of DSA starts, once its version is chosen again, or, in its place, a
//! newer build of it. It is tried again however it arrived (downloaded from the image list,
//! installed from a folder with `dsa android install-image`, or brought by the installer), so
//! its files stay on this computer until then: a computer whose channel does not offer it (a
//! development build installed from a folder) could not get it again.
//!
//! On the owner's computer, development image 80 went on trial and its first boot ended because
//! Hyper-V's VM worker died. The service went back to image 79 and said image 80 would be tried
//! again once a new version of DSA was available; DSA 1.1.1-dev.81 was installed, and image 80
//! was never tried again.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dsa_host_core::update::local::{install_from_folder, LIST};
use dsa_host_core::update::manifest::{self, FileEntry, ImageEntry, Manifest, FORMAT};
use dsa_host_core::update::policy::InstalledImage;
use dsa_host_core::update::service::{
    check, open_updates, standing_notice, CheckNow, StoreVersions, UpdateNotices, Updates,
    UpdatesConfig,
};
use dsa_host_core::update::store::{Fetch, ImageStore};
use dsa_host_core::update::trial::{self, Boot, Outcome};
use dsa_host_core::update::versions::{AndroidVersions, Channel};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

/// The DSA build that saw the image fail, and the one installed after it.
const BUILD_A: &str = "dsa-hostd 1.1.1-dev.80";
const BUILD_B: &str = "dsa-hostd 1.1.1-dev.81";
const IMAGE_BUILD: u64 = 1637361516;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn key() -> SigningKey {
    SigningKey::from_bytes(&[11; 32])
}

fn trusted() -> Vec<ed25519_dalek::VerifyingKey> {
    vec![manifest::parse_key(&hex(key().verifying_key().as_bytes())).unwrap()]
}

fn dev(n: u32) -> String {
    format!("17.0.0-16373615-16.1-dev.{n}")
}

fn dev_image(n: u32) -> InstalledImage {
    InstalledImage {
        version: dev(n),
        android_major: 17,
        build: IMAGE_BUILD,
    }
}

fn fresh_dir(what: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "retry-failed-{what}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The files of development image `n` as a release lays them out: its disk, and the
/// `image.json` that describes it.
fn image_files(n: u32) -> Vec<(String, Vec<u8>)> {
    let disk = format!("vhdxfile of {}", dev(n)).into_bytes();
    let described = serde_json::json!({
        "version": dev(n),
        "android_major": 17,
        "build": IMAGE_BUILD,
        "files": {"disk.vhdx": {"size": disk.len()}},
    });
    vec![
        ("image.json".into(), described.to_string().into_bytes()),
        ("disk.vhdx".into(), disk),
    ]
}

/// Image `n` in the store at `root`, as the installer puts it there.
fn put_image(root: &Path, n: u32) {
    let dir = root.join("images").join(dev(n));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, bytes) in image_files(n) {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
}

fn entry(n: u32) -> ImageEntry {
    ImageEntry {
        version: dev(n),
        android_major: 17,
        build: IMAGE_BUILD,
        files: image_files(n)
            .iter()
            .map(|(name, bytes)| FileEntry {
                name: name.clone(),
                url: format!("mem://images/{}/{name}", dev(n)),
                size: bytes.len() as u64,
                sha256: hex(&Sha256::digest(bytes)),
            })
            .collect(),
    }
}

/// A release list offering images `images`, and its signature.
fn signed_list(images: &[u32]) -> (Vec<u8>, String) {
    let list = serde_json::to_vec(&Manifest {
        format: FORMAT,
        supported_majors: vec![16, 17],
        images: images.iter().map(|n| entry(*n)).collect(),
    })
    .unwrap();
    let signature = hex(&key().sign(&list).to_bytes());
    (list, signature)
}

struct MemoryFetch(HashMap<String, Vec<u8>>);

impl Fetch for MemoryFetch {
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
        let bytes = self.0.get(url).ok_or_else(|| format!("{url}: HTTP 404"))?;
        out.write_all(bytes).map_err(|e| e.to_string())?;
        Ok(bytes.len() as u64)
    }
}

/// The image list's server, offering images `images`.
fn server(images: &[u32]) -> MemoryFetch {
    let mut files = HashMap::new();
    for n in images {
        for (name, bytes) in image_files(*n) {
            files.insert(format!("mem://images/{}/{name}", dev(*n)), bytes);
        }
    }
    let (list, signature) = signed_list(images);
    files.insert("mem://list.json".into(), list);
    files.insert("mem://list.json.sig".into(), signature.into_bytes());
    MemoryFetch(files)
}

/// A folder as a development build leaves it for `dsa android install-image`: image `n`'s
/// files and the signed release list naming them.
fn install_folder(n: u32) -> PathBuf {
    let dir = fresh_dir("folder");
    for (name, bytes) in image_files(n) {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    let (list, signature) = signed_list(&[n]);
    std::fs::write(dir.join(LIST), list).unwrap();
    std::fs::write(dir.join(format!("{LIST}.sig")), signature).unwrap();
    dir
}

/// Opens the store at `root` as the service of DSA build `build` does when it starts, with the
/// installer's image `first` and the image its package brought, `bundled`.
fn service_starts(
    root: &Path,
    first: &InstalledImage,
    bundled: Option<&InstalledImage>,
    build: &str,
) -> Updates {
    open_updates(
        UpdatesConfig {
            images_dir: Some(root),
            first_image: Some(first),
            installed_images_dir: None,
            bundled_image: bundled,
            boot_timeout_secs: None,
            preset_dir: None,
        },
        build,
    )
    .unwrap()
    .unwrap()
}

/// A store whose current image is development image `n`, which has started under this DSA, so
/// a trial can go back to it.
fn store_on(root: &Path, n: u32) -> Updates {
    put_image(root, n);
    let updates = service_starts(root, &dev_image(n), None, BUILD_A);
    updates
        .store
        .record_schema(&dev(n), dsa_protocol::SCHEMA_HASH_HEX)
        .unwrap();
    updates
}

/// A guest in which Android does not finish booting from `failing`, and starts from any other.
struct Guest {
    failing: Option<String>,
}

impl Boot for Guest {
    fn boot(&mut self, image: &InstalledImage, _: &Path, _: Duration) -> Result<(), String> {
        if self.failing.as_deref() == Some(image.version.as_str()) {
            return Err("it did not finish booting within 300 seconds".into());
        }
        Ok(())
    }
    fn halt(&mut self) {}
}

/// Boots the image on trial, development image `n`, which Android does not finish starting
/// from: the trial goes back to `back`.
fn fails_its_trial(store: &ImageStore, n: u32, back: u32) {
    let mut guest = Guest {
        failing: Some(dev(n)),
    };
    match trial::start(store, &mut guest, Duration::from_secs(1)).unwrap() {
        Outcome::RolledBack { failed, image, .. } => {
            assert_eq!(failed.version, dev(n));
            assert_eq!(image.version, dev(back));
        }
        other => panic!("{other:?}"),
    }
}

/// Boots the image on trial, which starts and is kept.
fn passes_its_trial(store: &ImageStore) {
    let outcome = trial::start(store, &mut Guest { failing: None }, Duration::from_secs(1));
    assert!(
        matches!(
            outcome,
            Ok(Outcome::Booted {
                confirmed: true,
                ..
            })
        ),
        "{outcome:?}"
    );
}

/// What the user is told while image 80, which failed, waits to be tried again from this
/// computer, and Android `back` is in use.
fn waits_to_be_tried_again(back: u32) -> String {
    format!(
        "Android {} did not start (it did not finish booting within 300 seconds), so Android {} \
         is in use again. Android {} is not tried again until a new version of DSA starts or \
         Android 17 is chosen again in the settings app (dsa android use 17); it is kept on this \
         computer until then, and a newer build of it is tried in its place once one arrives",
        dev(80),
        dev(back),
        dev(80)
    )
}

/// What the store records after image 80 failed and went back to image `back`: the failure,
/// the files kept, and the user told exactly what tries it again.
fn failed_and_kept(root: &Path, store: &ImageStore, back: u32) {
    let state = store.state().unwrap();
    assert_eq!(state.current, dev_image(back));
    assert!(!state.on_trial);
    assert_eq!(state.failed, [dev(80)]);
    assert!(
        root.join("images")
            .join(dev(80))
            .join("disk.vhdx")
            .is_file(),
        "its files stay, for the retry"
    );
    assert_eq!(standing_notice(store), Some(waits_to_be_tried_again(back)));
}

/// What the service of the same build, and then of a new build, does at its start with image
/// 80, which failed under the first: the same build leaves it, the new one puts it on trial.
/// Each says so from its start, as `dsa status` and the settings app show it.
fn the_next_build_tries_it_again(root: &Path, bundled: Option<&InstalledImage>) {
    let same = service_starts(root, &dev_image(79), bundled, BUILD_A);
    let state = same.store.state().unwrap();
    assert_eq!(
        state.current,
        dev_image(79),
        "the same build does not try it"
    );
    assert!(!state.on_trial);
    assert_eq!(same.notices.get(), Some(waits_to_be_tried_again(79)));

    let next = service_starts(root, &dev_image(79), bundled, BUILD_B);
    let state = next.store.state().unwrap();
    assert_eq!(state.current, dev_image(80), "the new build tries it again");
    assert!(state.on_trial);
    assert_eq!(state.previous, Some(dev_image(79)));
    assert!(state.failed.is_empty());
    assert_eq!(
        next.notices.get(),
        Some(format!(
            "Android {} is on trial: it is kept once Android has finished starting from it, \
             and undone if it does not start",
            dev(80)
        ))
    );
    // This time it starts, and is kept.
    passes_its_trial(&next.store);
    assert_eq!(next.store.state().unwrap().current, dev_image(80));
    assert_eq!(standing_notice(&next.store), None);
}

#[test]
fn fr14_an_image_installed_from_a_folder_that_failed_under_one_build_is_on_trial_again_under_the_next(
) {
    let root = fresh_dir("store");
    let updates = store_on(&root, 79);
    install_from_folder(&updates.store, &install_folder(80), &trusted(), &mut |_| {}).unwrap();
    fails_its_trial(&updates.store, 80, 79);
    failed_and_kept(&root, &updates.store, 79);
    the_next_build_tries_it_again(&root, None);
}

#[test]
fn fr14_a_downloaded_image_that_failed_under_one_build_is_on_trial_again_under_the_next() {
    let root = fresh_dir("store");
    let updates = store_on(&root, 79);
    check(
        &updates.store,
        &server(&[80]),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    assert_eq!(updates.store.state().unwrap().current, dev_image(80));
    fails_its_trial(&updates.store, 80, 79);
    failed_and_kept(&root, &updates.store, 79);
    the_next_build_tries_it_again(&root, None);
}

#[test]
fn fr14_the_installers_image_that_failed_under_one_build_is_on_trial_again_under_the_next() {
    let root = fresh_dir("store");
    store_on(&root, 79);
    // The installer of build A brought image 80 into the store.
    put_image(&root, 80);
    let bundled = dev_image(80);
    let updates = service_starts(&root, &dev_image(79), Some(&bundled), BUILD_A);
    assert_eq!(updates.store.state().unwrap().current, bundled);
    fails_its_trial(&updates.store, 80, 79);
    failed_and_kept(&root, &updates.store, 79);
    the_next_build_tries_it_again(&root, Some(&bundled));
}

#[test]
fn fr14_choosing_the_version_again_puts_a_kept_failed_image_on_trial_at_once() {
    let root = fresh_dir("store");
    let updates = store_on(&root, 79);
    install_from_folder(&updates.store, &install_folder(80), &trusted(), &mut |_| {}).unwrap();
    fails_its_trial(&updates.store, 80, 79);
    let versions = StoreVersions {
        store: Arc::clone(&updates.store),
        notices: Arc::new(UpdateNotices::default()),
        check_now: Arc::new(CheckNow::default()),
        shared_by_users: false,
    };
    // The settings app's Check now: the version already followed, chosen again.
    let report = versions.choose(Channel::Latest, false).unwrap();
    assert_eq!(report.version, dev(80));
    assert!(report.on_trial);
    assert_eq!(
        report.notice.as_deref(),
        Some(
            format!(
                "Android {} did not start on this computer before and is tried again: it is \
                 still on this computer, so it boots the next time Android starts (going back \
                 if it fails again)",
                dev(80)
            )
            .as_str()
        )
    );
    let state = updates.store.state().unwrap();
    assert_eq!(state.previous, Some(dev_image(79)));
    assert!(state.failed.is_empty());
}

#[test]
fn fr14_a_newer_build_of_a_failed_image_is_tried_in_its_place_and_the_failed_one_removed() {
    let root = fresh_dir("store");
    let updates = store_on(&root, 79);
    let store = &updates.store;
    install_from_folder(store, &install_folder(80), &trusted(), &mut |_| {}).unwrap();
    fails_its_trial(store, 80, 79);
    // The same build takes a newer build of it at once.
    install_from_folder(store, &install_folder(81), &trusted(), &mut |_| {}).unwrap();
    let state = store.state().unwrap();
    assert_eq!(state.current, dev_image(81));
    assert!(state.on_trial);
    passes_its_trial(store);
    // Image 80 is given up for good: a newer build of it runs.
    assert!(!root.join("images").join(dev(80)).exists());
    assert!(
        root.join("images").join(dev(79)).exists(),
        "kept as previous"
    );
    assert_eq!(standing_notice(store), None);
    // A new build has nothing to try again.
    let next = service_starts(&root, &dev_image(79), None, BUILD_B);
    assert_eq!(next.store.state().unwrap().current, dev_image(81));
    assert!(!next.store.state().unwrap().on_trial);
}

#[test]
fn fr14_a_kept_image_waits_for_the_image_on_trial_and_goes_on_trial_at_the_next_start() {
    let root = fresh_dir("store");
    let updates = store_on(&root, 78);
    install_from_folder(&updates.store, &install_folder(80), &trusted(), &mut |_| {}).unwrap();
    fails_its_trial(&updates.store, 80, 78);
    // Build B's installer brings image 79, which goes on trial first.
    put_image(&root, 79);
    let bundled = dev_image(79);
    let next = service_starts(&root, &dev_image(78), Some(&bundled), BUILD_B);
    let state = next.store.state().unwrap();
    assert_eq!(state.current, bundled);
    assert!(state.on_trial);
    assert!(state.failed.is_empty());
    // Nothing goes on trial over an image on trial.
    assert_eq!(next.store.retry_kept_image().unwrap(), None);
    passes_its_trial(&next.store);
    assert!(
        root.join("images").join(dev(80)).exists(),
        "kept while it waits to be tried again"
    );
    // What the next start of Android asks first.
    assert_eq!(next.store.retry_kept_image().unwrap(), Some(dev_image(80)));
    let state = next.store.state().unwrap();
    assert_eq!(state.current, dev_image(80));
    assert!(state.on_trial);
    assert_eq!(state.previous, Some(dev_image(79)));
}
