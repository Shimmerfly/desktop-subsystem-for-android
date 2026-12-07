//! Image updates: the signed release list, the rules, staging and the trial boot.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use dsa_host_core::update::manifest::{self, FileEntry, ImageEntry, Manifest};
use dsa_host_core::update::policy::{check, decide, Decision, InstalledImage};
use dsa_host_core::update::store::{Fetch, ImageStore};
use dsa_host_core::update::trial::{self, Boot, Outcome};
use dsa_host_core::update::UpdateError;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn project_key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

fn sign(key: &SigningKey, bytes: &[u8]) -> String {
    hex(&key.sign(bytes).to_bytes())
}

fn trusted() -> Vec<ed25519_dalek::VerifyingKey> {
    vec![manifest::parse_key(&hex(project_key().verifying_key().as_bytes())).unwrap()]
}

fn image(version: &str, major: u32, build: u64, contents: &[u8]) -> ImageEntry {
    ImageEntry {
        version: version.into(),
        android_major: major,
        build,
        files: vec![FileEntry {
            name: "system.vhdx".into(),
            url: format!("mem://{version}/system.vhdx"),
            size: contents.len() as u64,
            sha256: hex(&Sha256::digest(contents)),
        }],
    }
}

fn list(supported: &[u32], images: Vec<ImageEntry>) -> Manifest {
    Manifest {
        format: manifest::FORMAT,
        supported_majors: supported.to_vec(),
        images,
    }
}

fn installed(version: &str, major: u32, build: u64) -> InstalledImage {
    InstalledImage {
        version: version.into(),
        android_major: major,
        build,
    }
}

/// Serves fixed bytes per URL.
struct MemoryFetch(HashMap<String, Vec<u8>>);

impl Fetch for MemoryFetch {
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
        let bytes = self.0.get(url).ok_or_else(|| format!("{url} not found"))?;
        out.write_all(bytes).map_err(|e| e.to_string())?;
        Ok(bytes.len() as u64)
    }
}

fn serving(pairs: &[(&str, &[u8])]) -> MemoryFetch {
    MemoryFetch(
        pairs
            .iter()
            .map(|(version, bytes)| (format!("mem://{version}/system.vhdx"), bytes.to_vec()))
            .collect(),
    )
}

fn fresh_store(first: &InstalledImage) -> (ImageStore, PathBuf) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "update-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("images").join(&first.version);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("system.vhdx"), b"first image").unwrap();
    let store = ImageStore::open(&root, first).unwrap();
    // The installed image has started under this host before, so a trial can go back to it.
    store
        .record_schema(&first.version, dsa_protocol::SCHEMA_HASH_HEX)
        .unwrap();
    (store, root)
}

#[test]
fn fr14_an_unsigned_or_wrongly_signed_list_is_refused() {
    let bytes = serde_json::to_vec(&list(&[16], vec![])).unwrap();
    let other = SigningKey::from_bytes(&[9; 32]);
    for signature in [String::new(), "00".repeat(64), sign(&other, &bytes)] {
        let error = manifest::verify(&bytes, &signature, &trusted()).unwrap_err();
        assert!(matches!(error, UpdateError::BadSignature(_)), "{error}");
    }
    let mut tampered = bytes.clone();
    let signature = sign(&project_key(), &bytes);
    tampered[2] ^= 1;
    assert!(matches!(
        manifest::verify(&tampered, &signature, &trusted()),
        Err(UpdateError::BadSignature(_))
    ));
    assert!(manifest::verify(&bytes, &signature, &trusted()).is_ok());
    assert!(matches!(
        manifest::verify(&bytes, &signature, &[]),
        Err(UpdateError::BadSignature(_))
    ));
}

#[test]
fn fr14_a_list_of_an_unknown_format_or_with_unsafe_names_is_refused() {
    let mut newer = list(&[16], vec![]);
    newer.format = 2;
    let mut escaping = list(&[16], vec![image("16.0.1", 16, 2, b"x")]);
    escaping.images[0].files[0].name = "../../evil".into();
    let mut bad_version = list(&[16], vec![image("16.0.1", 16, 2, b"x")]);
    bad_version.images[0].version = "..".into();
    for manifest in [newer, escaping, bad_version] {
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let result = manifest::verify(&bytes, &sign(&project_key(), &bytes), &trusted());
        assert!(
            matches!(result, Err(UpdateError::BadManifest(_))),
            "{result:?}"
        );
    }
}

#[test]
fn fr14_an_image_of_an_unsupported_version_is_not_applied_and_says_why() {
    let offered = image("14.0.9", 14, 9, b"x");
    let manifest = list(&[15, 16], vec![offered.clone()]);
    let why = check(&installed("14.0.1", 14, 1), &offered, &manifest, &[]).unwrap_err();
    assert!(why.contains("not a supported version"), "{why}");
}

#[test]
fn fr14_a_lower_major_version_is_never_applied() {
    let offered = image("15.0.9", 15, 99, b"x");
    let manifest = list(&[15, 16], vec![offered.clone()]);
    let current = installed("16.0.1", 16, 1);
    let why = check(&current, &offered, &manifest, &[]).unwrap_err();
    assert!(why.contains("older major version"), "{why}");
    assert_eq!(decide(&current, &manifest, &[]), Decision::UpToDate);
}

#[test]
fn fr14_the_newest_supported_image_is_chosen_including_the_next_major() {
    let manifest = list(
        &[15, 16],
        vec![
            image("15.0.2", 15, 2, b"a"),
            image("16.0.1", 16, 1, b"b"),
            image("16.0.3", 16, 3, b"c"),
        ],
    );
    match decide(&installed("15.0.1", 15, 1), &manifest, &[]) {
        Decision::Apply(image) => assert_eq!(image.version, "16.0.3"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        decide(&installed("16.0.3", 16, 3), &manifest, &[]),
        Decision::UpToDate
    );
}

#[test]
fn fr14_a_user_on_a_version_that_lost_support_moves_to_a_supported_one() {
    let manifest = list(&[15, 16], vec![image("15.0.4", 15, 4, b"a")]);
    match decide(&installed("14.0.7", 14, 7), &manifest, &[]) {
        Decision::Apply(image) => assert_eq!(image.version, "15.0.4"),
        other => panic!("{other:?}"),
    }
    match decide(&installed("14.0.7", 14, 7), &list(&[15, 16], vec![]), &[]) {
        Decision::Unsupported(why) => assert!(why.contains("no longer supported"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn fr14_a_download_that_does_not_match_its_hash_is_not_applied() {
    let first = installed("16.0.1", 16, 1);
    let (store, root) = fresh_store(&first);
    let offered = image("16.0.2", 16, 2, b"the real image");
    let manifest = list(&[16], vec![offered.clone()]);
    let error = store
        .stage(
            &offered,
            &manifest,
            &serving(&[("16.0.2", b"a tampered one")]),
        )
        .unwrap_err();
    assert!(matches!(error, UpdateError::Download(_)), "{error}");
    assert_eq!(store.state().unwrap().current, first);
    assert!(!root.join("images/16.0.2").exists());
}

#[test]
fn fr14_a_staged_image_is_current_on_trial_with_the_previous_kept() {
    let first = installed("16.0.1", 16, 1);
    let (store, root) = fresh_store(&first);
    let offered = image("16.0.2", 16, 2, b"second image");
    let manifest = list(&[16], vec![offered.clone()]);
    store
        .stage(
            &offered,
            &manifest,
            &serving(&[("16.0.2", b"second image")]),
        )
        .unwrap();
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert_eq!(state.previous, Some(first));
    assert!(state.on_trial);
    assert_eq!(
        std::fs::read(root.join("images/16.0.2/system.vhdx")).unwrap(),
        b"second image"
    );
    assert!(root.join("images/16.0.1/system.vhdx").exists());
    // The state is on disk, not only in memory.
    let reopened = ImageStore::open(&root, &installed("ignored", 1, 1)).unwrap();
    assert_eq!(reopened.state().unwrap(), state);
}

/// A guest that boots every image except the ones named.
struct FakeGuest {
    broken: Vec<String>,
    booted: Vec<(String, PathBuf)>,
    halts: u32,
}

impl Boot for FakeGuest {
    fn boot(&mut self, image: &InstalledImage, dir: &Path, _: Duration) -> Result<(), String> {
        if self.broken.contains(&image.version) {
            return Err("the agent did not connect within 120 s".into());
        }
        self.booted.push((image.version.clone(), dir.to_path_buf()));
        Ok(())
    }
    fn halt(&mut self) {
        self.halts += 1;
    }
}

fn staged_store() -> (ImageStore, PathBuf, Manifest) {
    let (store, root) = fresh_store(&installed("16.0.1", 16, 1));
    let offered = image("16.0.2", 16, 2, b"second image");
    let manifest = list(&[16], vec![offered.clone()]);
    store
        .stage(
            &offered,
            &manifest,
            &serving(&[("16.0.2", b"second image")]),
        )
        .unwrap();
    (store, root, manifest)
}

#[test]
fn fr14_an_image_that_does_not_boot_in_time_is_rolled_back_and_the_previous_started() {
    let (store, root, manifest) = staged_store();
    let mut guest = FakeGuest {
        broken: vec!["16.0.2".into()],
        booted: vec![],
        halts: 0,
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    match outcome {
        Outcome::RolledBack {
            failed,
            reason,
            image,
        } => {
            assert_eq!(failed.version, "16.0.2");
            assert!(reason.contains("did not connect"), "{reason}");
            assert_eq!(image.version, "16.0.1");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(guest.halts, 1, "the failed guest is stopped first");
    assert_eq!(
        guest.booted,
        vec![("16.0.1".into(), root.join("images").join("16.0.1"))]
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert!(!state.on_trial);
    assert!(!root.join("images/16.0.2").exists());

    // The failed image is not offered again.
    let current = state.current.clone();
    assert_eq!(
        decide(&current, &manifest, &state.failed),
        Decision::UpToDate
    );
}

#[test]
fn fr14_an_image_that_boots_is_kept_and_older_images_removed() {
    let (store, root, manifest) = staged_store();
    let mut guest = FakeGuest {
        broken: vec![],
        booted: vec![],
        halts: 0,
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::Booted {
                confirmed: true,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(!store.state().unwrap().on_trial);

    // A third image: once it boots, the first is removed and the second kept as previous.
    let third = image("16.0.3", 16, 3, b"third image");
    let mut manifest = manifest;
    manifest.images.push(third.clone());
    store
        .stage(&third, &manifest, &serving(&[("16.0.3", b"third image")]))
        .unwrap();
    trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert!(!root.join("images/16.0.1").exists());
    assert!(root.join("images/16.0.2").exists());
    assert!(root.join("images/16.0.3").exists());
}

#[test]
fn fr14_a_finished_boot_keeps_the_image_on_trial_only_when_it_booted_that_image() {
    let (store, root, _) = staged_store();
    // A boot of the previous image says nothing about the new one.
    assert!(!store.confirm_booted("16.0.1").unwrap());
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(state.on_trial);
    assert!(root.join("images/16.0.1").exists());

    // A boot of the image on trial keeps it, once.
    assert!(store.confirm_booted("16.0.2").unwrap());
    let state = store.state().unwrap();
    assert!(!state.on_trial);
    assert_eq!(state.previous.map(|p| p.version).as_deref(), Some("16.0.1"));
    assert!(!store.confirm_booted("16.0.2").unwrap(), "kept already");
    assert!(!store.state().unwrap().on_trial);
}

#[test]
fn fr14_nothing_new_is_staged_while_an_image_is_on_trial() {
    let (store, _, mut manifest) = staged_store();
    let third = image("16.0.3", 16, 3, b"third");
    manifest.images.push(third.clone());
    let error = store
        .stage(&third, &manifest, &serving(&[("16.0.3", b"third")]))
        .unwrap_err();
    assert!(matches!(error, UpdateError::Refused(_)), "{error}");
}

#[test]
fn fr14_an_image_that_failed_under_another_dsa_build_is_tried_again() {
    // A failure recorded before builds were recorded (0.1.0) is not held against the image.
    let (store, root, manifest) = staged_store();
    let mut guest = FakeGuest {
        broken: vec!["16.0.2".into()],
        booted: vec![],
        halts: 0,
    };
    trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert_eq!(store.state().unwrap().failed, ["16.0.2"]);
    let first = installed("ignored", 1, 1);
    let store = ImageStore::open_as(&root, &first, "dsa-hostd 0.1.1").unwrap();
    let state = store.state().unwrap();
    assert!(state.failed.is_empty(), "{state:?}");
    assert_eq!(
        decide(&state.current, &manifest, &state.failed),
        Decision::Apply(manifest.images[0].clone())
    );

    // The same build remembers its own failure; the next build tries the image again.
    store
        .stage(
            &manifest.images[0],
            &manifest,
            &serving(&[("16.0.2", b"second image")]),
        )
        .unwrap();
    trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    let same = ImageStore::open_as(&root, &first, "dsa-hostd 0.1.1").unwrap();
    assert_eq!(same.state().unwrap().failed, ["16.0.2"]);
    let next = ImageStore::open_as(&root, &first, "dsa-hostd 0.1.2").unwrap();
    assert!(next.state().unwrap().failed.is_empty());
}

#[test]
fn fr14_a_failed_image_keeps_why_it_failed_until_it_is_tried_again() {
    let (store, root, _) = staged_store();
    let mut guest = FakeGuest {
        broken: vec!["16.0.2".into()],
        booted: vec![],
        halts: 0,
    };
    trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    let state = store.state().unwrap();
    assert_eq!(state.failed, ["16.0.2"]);
    assert_eq!(
        state.failed_reasons.get("16.0.2").map(String::as_str),
        Some("the agent did not connect within 120 s")
    );

    // Only the first line is kept: the lines after it are the console's tail, which the log
    // has in full.
    let (store, _, _) = staged_store();
    store
        .roll_back_because("the guest ended while booting\nconsole: line 1\nconsole: line 2")
        .unwrap();
    let state = store.state().unwrap();
    assert_eq!(
        state.failed_reasons.get("16.0.2").map(String::as_str),
        Some("the guest ended while booting")
    );

    // A new build tries the image again, and forgets why it failed with the failure.
    let first = installed("ignored", 1, 1);
    let next = ImageStore::open_as(&root, &first, "dsa-hostd 0.1.2").unwrap();
    let state = next.state().unwrap();
    assert!(
        state.failed.is_empty() && state.failed_reasons.is_empty(),
        "{state:?}"
    );
}

/// An image folder made the way make-image.py lays one out, with a real VHDX signature when
/// `real` is set and a stand-in's text otherwise.
fn put_image(root: &Path, version: &str, major: u32, build: u64, real: bool) {
    let dir = root.join("images").join(version);
    std::fs::create_dir_all(&dir).unwrap();
    let disk: &[u8] = if real {
        b"vhdxfile and the rest of a disk"
    } else {
        b"a disk"
    };
    std::fs::write(dir.join("disk.vhdx"), disk).unwrap();
    std::fs::write(dir.join("initrd.img"), b"a ramdisk").unwrap();
    let manifest = serde_json::json!({
        "version": version,
        "android_major": major,
        "build": build,
        "files": {
            "disk.vhdx": {"size": disk.len()},
            "initrd.img": {"size": 9},
        },
    });
    std::fs::write(dir.join("image.json"), manifest.to_string()).unwrap();
}

#[test]
fn fr14_an_image_whose_disk_is_not_a_disk_is_not_usable() {
    use dsa_host_core::update::store::image_is_usable;
    let first = installed("16.0.1", 16, 1);
    let (_store, root) = fresh_store(&first);
    put_image(&root, "16.0.2", 16, 2, true);
    put_image(&root, "17.0.0-1", 17, 1, false);
    assert!(image_is_usable(&root.join("images").join("16.0.2")));
    assert!(!image_is_usable(&root.join("images").join("17.0.0-1")));
    assert!(!image_is_usable(&root.join("images").join("missing")));
    // A file shorter than image.json says is a broken copy.
    std::fs::write(
        root.join("images").join("16.0.2").join("initrd.img"),
        b"short",
    )
    .unwrap();
    assert!(!image_is_usable(&root.join("images").join("16.0.2")));
}

#[test]
fn fr27_an_image_of_another_architecture_is_not_usable() {
    use dsa_host_core::update::store::{guest_arch, image_is_usable};
    let first = installed("16.0.1", 16, 1);
    let (_store, root) = fresh_store(&first);
    put_image(&root, "17.0.0-1", 17, 1, true);
    put_image(&root, "17.0.0-2", 17, 2, true);
    let set_arch = |version: &str, arch: &str| {
        let path = root.join("images").join(version).join("image.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        manifest["arch"] = serde_json::json!(arch);
        std::fs::write(&path, manifest.to_string()).unwrap();
    };
    let other = if guest_arch() == "arm64" {
        "x86_64"
    } else {
        "arm64"
    };
    set_arch("17.0.0-1", guest_arch());
    set_arch("17.0.0-2", other);
    assert!(image_is_usable(&root.join("images").join("17.0.0-1")));
    assert!(
        !image_is_usable(&root.join("images").join("17.0.0-2")),
        "an {other} image on an {} host",
        guest_arch()
    );
    let expected = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    };
    assert_eq!(guest_arch(), expected);
}

#[test]
fn fr14_a_current_image_that_cannot_boot_falls_back_to_a_usable_one() {
    use dsa_host_core::update::store::Recovery;
    let first = installed("none", 0, 0);
    let (store, root) = fresh_store(&first);
    put_image(&root, "16.0.2", 16, 2, true);
    put_image(&root, "16.0.3", 16, 3, true);
    put_image(&root, "17.0.0-1", 17, 1, false);
    let mut state = store.state().unwrap();
    state.current = installed("17.0.0-1", 17, 1);
    std::fs::write(root.join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();

    let recovery = store.recover(&first).unwrap();
    assert_eq!(
        recovery,
        Recovery::Moved {
            broken: installed("17.0.0-1", 17, 1),
            current: installed("16.0.3", 16, 3),
        }
    );
    assert_eq!(store.state().unwrap().current, installed("16.0.3", 16, 3));
    assert_eq!(store.recover(&first).unwrap(), Recovery::Usable);
}

#[test]
fn fr14_with_no_usable_image_the_installed_image_is_current_again() {
    use dsa_host_core::update::store::Recovery;
    // The real package bundles no image: the service then downloads its first one.
    let first = installed("none", 0, 0);
    let (store, root) = fresh_store(&first);
    put_image(&root, "17.0.0-1", 17, 1, false);
    let mut state = store.state().unwrap();
    state.current = installed("17.0.0-1", 17, 1);
    state.on_trial = true;
    std::fs::write(root.join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();

    let recovery = store.recover(&first).unwrap();
    assert_eq!(
        recovery,
        Recovery::Moved {
            broken: installed("17.0.0-1", 17, 1),
            current: first.clone(),
        }
    );
    let state = store.state().unwrap();
    assert_eq!(state.current, first);
    assert!(!state.on_trial);
    // Nothing better than the installed image itself: it stays as it is.
    assert_eq!(
        store.recover(&first).unwrap(),
        Recovery::NothingBetter { broken: first }
    );
}

#[test]
fn fr15_an_upgrade_that_bundles_a_newer_image_boots_it_on_trial() {
    // An older installation's state names its own image; the newer installer put a newer
    // one beside it.
    let old = installed("17.0.0-1", 17, 1);
    let (store, root) = fresh_store(&old);
    put_image(&root, "17.0.0-1", 17, 1, true);
    put_image(&root, "17.0.0-5", 17, 5, true);
    let bundled = installed("17.0.0-5", 17, 5);

    assert!(store.adopt_bundled(&bundled).unwrap());
    let state = store.state().unwrap();
    assert_eq!(state.current, bundled);
    assert_eq!(state.previous, Some(old.clone()));
    assert!(state.on_trial, "the bundled image has not booted here yet");
    // Adopted once: starting again changes nothing.
    assert!(!store.adopt_bundled(&bundled).unwrap());

    // A bundled image that does not boot goes back to the one before it and is not adopted
    // again by the same build, even with its files put back.
    assert_eq!(store.roll_back().unwrap(), old);
    put_image(&root, "17.0.0-5", 17, 5, true);
    assert!(!store.adopt_bundled(&bundled).unwrap());
    assert_eq!(store.state().unwrap().current, old);
}

#[test]
fn fr15_a_bundled_image_that_is_older_or_incomplete_is_not_adopted() {
    let current = installed("17.0.0-7", 17, 7);
    let (store, root) = fresh_store(&current);
    put_image(&root, "17.0.0-7", 17, 7, true);
    put_image(&root, "17.0.0-5", 17, 5, true);
    put_image(&root, "17.0.0-9", 17, 9, false);
    // Older than what the updates already brought.
    assert!(!store.adopt_bundled(&installed("17.0.0-5", 17, 5)).unwrap());
    // Newer, but its files are not complete.
    assert!(!store.adopt_bundled(&installed("17.0.0-9", 17, 9)).unwrap());
    // No image at all (a package that bundles none).
    assert!(!store.adopt_bundled(&installed("none", 0, 0)).unwrap());
    let state = store.state().unwrap();
    assert_eq!(state.current, current);
    assert!(!state.on_trial);
}

#[test]
fn fr15_an_old_image_the_upgrade_removed_is_not_kept_as_previous() {
    // Removing the older package took the image it installed with it.
    let old = installed("17.0.0-1", 17, 1);
    let (store, root) = fresh_store(&old);
    std::fs::remove_dir_all(root.join("images").join("17.0.0-1")).unwrap();
    put_image(&root, "17.0.0-5", 17, 5, true);
    assert!(store.adopt_bundled(&installed("17.0.0-5", 17, 5)).unwrap());
    let state = store.state().unwrap();
    assert_eq!(state.current, installed("17.0.0-5", 17, 5));
    assert_eq!(state.previous, None);
}

#[test]
fn fr15_a_bundled_image_replaces_an_update_still_on_trial_keeping_the_good_one() {
    let good = installed("17.0.0-1", 17, 1);
    let (store, root) = fresh_store(&good);
    put_image(&root, "17.0.0-1", 17, 1, true);
    put_image(&root, "17.0.0-2", 17, 2, true);
    put_image(&root, "17.0.0-5", 17, 5, true);
    let mut state = store.state().unwrap();
    state.current = installed("17.0.0-2", 17, 2);
    state.previous = Some(good.clone());
    state.on_trial = true;
    std::fs::write(root.join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();

    assert!(store.adopt_bundled(&installed("17.0.0-5", 17, 5)).unwrap());
    let state = store.state().unwrap();
    assert_eq!(state.current, installed("17.0.0-5", 17, 5));
    assert_eq!(
        state.previous,
        Some(good),
        "the last image known to boot stays"
    );
    assert!(state.on_trial);
}

/// A guest that records every step the trial takes, in order, and boots only the images
/// named in `boots`.
struct RecordingGuest {
    boots: Vec<String>,
    steps: Vec<String>,
}

impl Boot for RecordingGuest {
    fn boot(&mut self, image: &InstalledImage, _: &Path, _: Duration) -> Result<(), String> {
        self.steps.push(format!("boot {}", image.version));
        if self.boots.contains(&image.version) {
            Ok(())
        } else {
            Err(format!("{} stalled", image.version))
        }
    }
    fn halt(&mut self) {
        self.steps.push("halt".into());
    }
    fn rolling_back(&mut self, on: bool) {
        self.steps.push(format!("rolling back {on}"));
    }
}

#[test]
fn fr14_the_rollback_holds_the_guest_from_halting_the_failed_image_to_booting_the_previous() {
    let (store, _, _) = staged_store();
    let mut guest = RecordingGuest {
        boots: vec!["16.0.1".into()],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert!(matches!(outcome, Outcome::RolledBack { .. }), "{outcome:?}");
    assert_eq!(
        guest.steps,
        [
            "boot 16.0.2",
            "rolling back true",
            "halt",
            "boot 16.0.1",
            "rolling back false"
        ]
    );
}

#[test]
fn fr14_a_previous_image_that_does_not_finish_booting_stays_current_and_the_failed_one_marked() {
    let (store, root, manifest) = staged_store();
    let mut guest = RecordingGuest {
        boots: vec![],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    match outcome {
        Outcome::RolledBackNotReady {
            failed,
            reason,
            image,
            why,
        } => {
            assert_eq!(failed.version, "16.0.2");
            assert_eq!(reason, "16.0.2 stalled");
            assert_eq!(image.version, "16.0.1");
            assert_eq!(why, "16.0.1 stalled");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        guest.steps.last().map(String::as_str),
        Some("rolling back false")
    );
    // The previous image stays current, out of trial, so the next start boots it plainly.
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert!(!state.on_trial);
    assert_eq!(state.failed, ["16.0.2"]);
    assert!(root.join("images/16.0.1").exists());
    let mut next = RecordingGuest {
        boots: vec!["16.0.1".into()],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut next, Duration::from_secs(120)).unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::Booted {
                confirmed: false,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(next.steps, ["boot 16.0.1"]);
    assert_eq!(
        decide(&state.current, &manifest, &state.failed),
        Decision::UpToDate
    );
}

#[test]
fn fr14_a_failed_image_is_skipped_until_a_newer_build_of_it_is_offered() {
    let (store, _, mut manifest) = staged_store();
    let mut guest = RecordingGuest {
        boots: vec!["16.0.1".into()],
        steps: vec![],
    };
    trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    let state = store.state().unwrap();
    assert_eq!(
        decide(&state.current, &manifest, &state.failed),
        Decision::UpToDate,
        "the failed build is not offered again"
    );
    let newer = image("16.0.3", 16, 3, b"third image");
    manifest.images.push(newer.clone());
    assert_eq!(
        decide(&state.current, &manifest, &state.failed),
        Decision::Apply(newer)
    );
}

#[test]
fn fr14_the_service_never_goes_back_to_an_image_whose_schema_hash_differs_from_the_hosts() {
    // The previous image's Android was built from another protocol definition: this host
    // would refuse it at every start, so going back to it would leave no Android at all. The
    // new image stays, on trial, and the trial says why it did not start and why it stays.
    let (store, root, _) = staged_store();
    let other = "3cdd273163c3".to_string() + &"0".repeat(52);
    store.record_schema("16.0.1", &other).unwrap();
    let mut guest = RecordingGuest {
        boots: vec!["16.0.1".into()],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    match &outcome {
        Outcome::KeptNoWayBack {
            image,
            reason,
            no_way_back,
        } => {
            assert_eq!(image.version, "16.0.2");
            assert_eq!(reason, "16.0.2 stalled");
            assert!(no_way_back.contains("16.0.1"), "{no_way_back}");
            assert!(no_way_back.contains("3cdd273163c3"), "{no_way_back}");
            assert!(
                no_way_back.contains(&dsa_protocol::SCHEMA_HASH_HEX[..12]),
                "{no_way_back}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        guest.steps,
        ["boot 16.0.2"],
        "the previous image is not booted"
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(
        state.on_trial,
        "the new image is tried again at the next start"
    );
    assert!(state.failed.is_empty(), "nor marked as failed");
    assert!(
        root.join("images/16.0.2").exists(),
        "and its files are kept"
    );

    // An image never seen talking to this host's protocol is not gone back to either: an
    // image from before an update of the host is the usual case, and was the owner's.
    let (store, _, _) = staged_store();
    std::fs::remove_file(root_of(&store).join(dsa_host_core::update::store::SCHEMAS_FILE)).unwrap();
    let mut guest = RecordingGuest {
        boots: vec!["16.0.1".into()],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert!(
        matches!(&outcome, Outcome::KeptNoWayBack { no_way_back, .. } if no_way_back.contains("has not started")),
        "{outcome:?}"
    );

    // One that talked to this host's protocol is gone back to, and recorded again.
    let (store, _, _) = staged_store();
    let mut guest = RecordingGuest {
        boots: vec!["16.0.1".into()],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert!(matches!(outcome, Outcome::RolledBack { .. }), "{outcome:?}");
    assert_eq!(
        store.schemas().get("16.0.1").map(String::as_str),
        Some(dsa_protocol::SCHEMA_HASH_HEX)
    );
}

/// A fresh installation of a package that brought `first` (as `bundled`, the package's own
/// image, or only as the configuration's first image when `bundled` is false), opened as the
/// service opens it, with `16.0.2` downloaded and on trial before Android ever started from
/// `first`. `talked` records a protocol `first`'s Android talked to a host here with.
fn first_update_over(
    first: &InstalledImage,
    bundled: bool,
    talked: Option<&str>,
) -> std::sync::Arc<ImageStore> {
    use dsa_host_core::update::service::{open_updates, UpdatesConfig};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "first-update-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("images").join(&first.version);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("system.vhdx"), b"first image").unwrap();
    let store = open_updates(
        UpdatesConfig {
            images_dir: Some(&root),
            first_image: Some(first),
            installed_images_dir: None,
            bundled_image: bundled.then_some(first),
            boot_timeout_secs: None,
            preset_dir: None,
        },
        "test build",
    )
    .unwrap()
    .expect("the configuration names an image store")
    .store;
    if let Some(schema) = talked {
        store.record_schema(&first.version, schema).unwrap();
    }
    let offered = image("16.0.2", 16, 2, b"second image");
    store
        .stage(
            &offered,
            &list(&[16], vec![offered.clone()]),
            &serving(&[("16.0.2", b"second image")]),
        )
        .unwrap();
    store
}

#[test]
fn fr14_a_first_update_that_does_not_start_goes_back_to_the_installers_image() {
    // A fresh installation downloaded its first update before anyone started Android, and that
    // update does not start. The installer brought its image with this DSA, built from the same
    // protocol definition, so the trial goes back to it rather than leaving the user with an
    // image that never starts.
    let first = installed("16.0.1", 16, 1);
    let store = first_update_over(&first, true, None);
    assert!(store.schemas().is_empty(), "16.0.1 has not started here");
    let mut guest = RecordingGuest {
        boots: vec!["16.0.1".into()],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert!(
        matches!(&outcome, Outcome::RolledBack { failed, image, .. }
            if failed.version == "16.0.2" && image.version == "16.0.1"),
        "{outcome:?}"
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert_eq!(state.failed, ["16.0.2"]);
    assert!(!state.on_trial);
    assert_eq!(
        store.schemas().get("16.0.1").map(String::as_str),
        Some(dsa_protocol::SCHEMA_HASH_HEX),
        "and its start under this DSA is recorded"
    );

    // The configuration's first image alone is not known to fit: an upgrade keeps the
    // configuration of the first installation, whose image came with an older DSA.
    let store = first_update_over(&first, false, None);
    let mut guest = RecordingGuest {
        boots: vec!["16.0.1".into()],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert!(
        matches!(&outcome, Outcome::KeptNoWayBack { no_way_back, .. } if no_way_back.contains("has not started")),
        "{outcome:?}"
    );
    assert_eq!(guest.steps, ["boot 16.0.2"]);

    // What this computer saw stands above what the package says: an image whose Android
    // talked here with another protocol definition is not gone back to.
    let other = "3cdd273163c3".to_string() + &"0".repeat(52);
    let store = first_update_over(&first, true, Some(&other));
    let mut guest = RecordingGuest {
        boots: vec!["16.0.1".into()],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert!(
        matches!(&outcome, Outcome::KeptNoWayBack { no_way_back, .. } if no_way_back.contains("3cdd273163c3")),
        "{outcome:?}"
    );
    assert_eq!(guest.steps, ["boot 16.0.2"]);
}

#[test]
fn fr14_a_host_side_start_failure_does_not_end_a_trial() {
    // The host could not run Android (its disk, hypervisor or memory): only the guest's own
    // boot decides a trial, so the image stays on trial and nothing is gone back to.
    struct HostFails;
    impl Boot for HostFails {
        fn boot(&mut self, _: &InstalledImage, _: &Path, _: Duration) -> Result<(), String> {
            Err("the user's disk could not be attached".into())
        }
        fn halt(&mut self) {
            panic!("a guest that never ran is not halted for a rollback");
        }
        fn image_to_blame(&self) -> bool {
            false
        }
    }
    let (store, root, _) = staged_store();
    let outcome = trial::start(&store, &mut HostFails, Duration::from_secs(120)).unwrap();
    assert!(
        matches!(&outcome, Outcome::Undecided { image, .. } if image.version == "16.0.2"),
        "{outcome:?}"
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(state.on_trial);
    assert!(state.failed.is_empty());
    assert!(root.join("images/16.0.2").exists());
}

fn root_of(store: &ImageStore) -> PathBuf {
    store
        .image_dir("x")
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf()
}

/// A store as the owner's computer had it: Android `older` started there, but never under
/// this DSA's protocol definition, and `newer` was put on trial over it.
fn trial_over_an_image_this_host_never_talked_to(
    older: &InstalledImage,
    newer: &ImageEntry,
) -> (ImageStore, PathBuf) {
    let (store, root) = fresh_store(older);
    std::fs::remove_file(root.join(dsa_host_core::update::store::SCHEMAS_FILE)).unwrap();
    let manifest = list(&[17], vec![newer.clone()]);
    let contents = format!("image {}", newer.version).into_bytes();
    store
        .stage(
            newer,
            &manifest,
            &serving(&[(newer.version.as_str(), contents.as_slice())]),
        )
        .unwrap();
    (store, root)
}

fn dev(n: u32) -> String {
    format!("17.0.0-16373615-16.1-dev.{n}")
}

fn dev_image(n: u32) -> ImageEntry {
    image(
        &dev(n),
        17,
        1637361516,
        format!("image {}", dev(n)).as_bytes(),
    )
}

fn dev_installed(n: u32) -> InstalledImage {
    installed(&dev(n), 17, 1637361516)
}

#[test]
fn fr14_a_trial_image_that_cannot_boot_and_cannot_go_back_is_marked_failed() {
    // The owner's state: dev.73 on trial over dev.64, which never started under this DSA's
    // protocol definition, and dev.73 never finished booting.
    let (store, root) =
        trial_over_an_image_this_host_never_talked_to(&dev_installed(64), &dev_image(73));
    let mut guest = RecordingGuest {
        boots: vec![],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    match &outcome {
        Outcome::KeptNoWayBack {
            image, no_way_back, ..
        } => {
            assert_eq!(image.version, dev(73));
            assert!(no_way_back.contains(&dev(64)), "{no_way_back}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        guest.steps,
        [format!("boot {}", dev(73))],
        "dev.64 is not booted"
    );
    // Recorded as failed, with its reason, and the record is on disk.
    let reopened = ImageStore::open(&root, &installed("ignored", 1, 1)).unwrap();
    let state = reopened.state().unwrap();
    assert_eq!(state.current.version, dev(73));
    assert_eq!(state.previous, Some(dev_installed(64)));
    let expected = format!("{} stalled", dev(73));
    assert_eq!(state.failed_trial(), Some(expected.as_str()));
    // It no longer keeps a newer image waiting.
    assert!(!state.trial_holds_updates());
    assert_eq!(store.trial_in_the_way().unwrap(), None);

    // With no image before it at all, the same: today's code ended the trial in an error and
    // recorded nothing.
    let (store, root) = fresh_store(&installed("17.0.0-1", 17, 1));
    put_image(&root, "17.0.0-5", 17, 5, true);
    assert!(store.adopt_bundled(&installed("17.0.0-5", 17, 5)).unwrap());
    assert_eq!(
        store.state().unwrap().previous,
        None,
        "17.0.0-1 cannot boot"
    );
    let mut guest = RecordingGuest {
        boots: vec![],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert!(
        matches!(&outcome, Outcome::KeptNoWayBack { no_way_back, .. } if no_way_back.contains("no Android image from before")),
        "{outcome:?}"
    );
    assert_eq!(
        store.state().unwrap().failed_trial(),
        Some("17.0.0-5 stalled")
    );
}

#[test]
fn fr14_previous_stays_the_last_image_that_booted() {
    let (store, root) =
        trial_over_an_image_this_host_never_talked_to(&dev_installed(64), &dev_image(73));
    let mut broken = RecordingGuest {
        boots: vec![],
        steps: vec![],
    };
    trial::start(&store, &mut broken, Duration::from_secs(120)).unwrap();

    // dev.74 replaces the failed dev.73, and does not start either.
    for (failed, next) in [(73, 74), (74, 75)] {
        let offered = dev_image(next);
        let contents = format!("image {}", dev(next)).into_bytes();
        store
            .stage(
                &offered,
                &list(&[17], vec![offered.clone()]),
                &serving(&[(dev(next).as_str(), contents.as_slice())]),
            )
            .unwrap();
        let state = store.state().unwrap();
        assert_eq!(state.current.version, dev(next));
        assert!(state.on_trial);
        assert_eq!(
            state.previous,
            Some(dev_installed(64)),
            "never the failed trial image"
        );
        assert!(state.failed.contains(&dev(failed)));
        assert!(!root.join("images").join(dev(failed)).exists());
        if next == 74 {
            trial::start(&store, &mut broken, Duration::from_secs(120)).unwrap();
        }
    }
    // dev.75 starts: it is kept, and dev.64 is still the image before it.
    let mut good = RecordingGuest {
        boots: vec![dev(75)],
        steps: vec![],
    };
    let outcome = trial::start(&store, &mut good, Duration::from_secs(120)).unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::Booted {
                confirmed: true,
                ..
            }
        ),
        "{outcome:?}"
    );
    let state = store.state().unwrap();
    assert!(!state.on_trial);
    assert_eq!(state.failed_trial(), None);
    assert_eq!(state.previous, Some(dev_installed(64)));
}

#[test]
fn fr14_the_installers_image_replaces_a_failed_trial_image_with_no_way_back() {
    // Installing DSA again is a way out: its image comes with this DSA, which can talk to it,
    // even when it is older than the image that failed.
    let (store, root) =
        trial_over_an_image_this_host_never_talked_to(&dev_installed(64), &dev_image(73));
    put_image(&root, "17.0.0-16373615-15", 17, 1637361515, true);
    let bundled = installed("17.0.0-16373615-15", 17, 1637361515);
    // Not while dev.73 may still start.
    assert!(!store.adopt_bundled(&bundled).unwrap());
    let mut guest = RecordingGuest {
        boots: vec![],
        steps: vec![],
    };
    trial::start(&store, &mut guest, Duration::from_secs(120)).unwrap();
    assert!(store.adopt_bundled(&bundled).unwrap());
    let state = store.state().unwrap();
    assert_eq!(state.current, bundled);
    assert!(state.on_trial);
    assert_eq!(state.previous, Some(dev_installed(64)));
    assert!(state.failed.contains(&dev(73)));
    assert_eq!(
        state.failed_reasons.get(&dev(73)).map(String::as_str),
        Some(format!("{} stalled", dev(73)).as_str())
    );
    assert!(!root.join("images").join(dev(73)).exists());
}
