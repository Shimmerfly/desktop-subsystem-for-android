//! Verified boot against images made here ([`super::test_image`]): a disk with `vbmeta_a`,
//! `boot_a` and `vendor_boot_a`, the top-level vbmeta chaining to boot and holding
//! vendor_boot's hash, and an image folder whose `image.json` is signed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::test_image::*;
use super::*;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "dsa-verified-boot-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `fixture`'s image into a new folder and returns it.
fn write(name: &str, fixture: &Fixture) -> PathBuf {
    let dir = scratch(name);
    std::fs::write(dir.join("system.img"), &fixture.disk).unwrap();
    std::fs::write(dir.join("image.json"), &fixture.manifest).unwrap();
    std::fs::write(dir.join(SIGNATURE_FILE), &fixture.signature).unwrap();
    std::fs::write(dir.join("bzImage"), &fixture.kernel).unwrap();
    std::fs::write(dir.join("initrd.img"), &fixture.initrd).unwrap();
    dir
}

fn boot(dir: &Path) -> BootImage<'_> {
    // The paths outlive the call through the leaked strings; a test's few are fine to keep.
    let leak = |p: PathBuf| -> &'static Path { Box::leak(p.into_boxed_path()) };
    BootImage {
        image_dir: dir,
        kernel: leak(dir.join("bzImage")),
        initrd: Some(leak(dir.join("initrd.img"))),
        system_disk: leak(dir.join("system.img")),
        mapped_copy: None,
    }
}

fn verifier(key: &TestKey) -> Verifier {
    Verifier::new(Ok(key.trusted()), None)
}

fn refused(dir: &Path, image: &BootImage<'_>, what: &str) -> String {
    let why = verifier(key_a())
        .verify(image)
        .expect_err(&format!("{what} must be refused"));
    assert!(
        is_not_verified(&why),
        "{what}: the reason says verified boot refused it: {why}"
    );
    let _ = std::fs::remove_dir_all(dir);
    why
}

#[test]
fn fr36_host_verifies_the_boot_and_reports_a_locked_device() {
    let good = fixture();

    // A correctly signed image boots green and locked, with the digest of its vbmeta images.
    let dir = write("good", good);
    let verified = verifier(key_a()).verify(&boot(&dir)).unwrap();
    assert_eq!(verified.state, BootState::Verified);
    let facts = verified.vbmeta.clone().unwrap();
    assert_eq!(facts.digest, good.digest);
    assert_eq!(facts.size, good.vbmeta_size);
    assert_eq!(facts.hash_alg, "sha256");
    let lines = verified.bootconfig();
    for line in [
        "androidboot.verifiedbootstate = \"green\"".to_string(),
        "androidboot.vbmeta.device_state = \"locked\"".to_string(),
        "androidboot.vbmeta.hash_alg = \"sha256\"".to_string(),
        format!("androidboot.vbmeta.size = \"{}\"", good.vbmeta_size),
        format!(
            "androidboot.vbmeta.digest = \"{}\"",
            crate::hex::encode(&good.digest)
        ),
        format!(
            "androidboot.vbmeta.public_key_digest = \"{}\"",
            hex_sha256(&key_a().blob())
        ),
        "androidboot.vbmeta.avb_version = \"1.0\"".to_string(),
    ] {
        assert!(lines.lines().any(|l| l == line), "{line} in:\n{lines}");
    }
    let _ = std::fs::remove_dir_all(&dir);

    // boot with one byte changed: its hash no longer matches its vbmeta's.
    let mut changed = good.clone();
    changed.disk[start_of("boot_a") + 100] ^= 1;
    let dir = write("boot", &changed);
    let why = refused(&dir, &boot(&dir), "a changed boot");
    assert!(why.contains("boot does not have the hash"), "{why}");

    // vendor_boot with one byte changed: the top-level vbmeta's hash of it.
    let mut changed = good.clone();
    changed.disk[start_of("vendor_boot_a") + 7] ^= 0x80;
    let dir = write("vendor-boot", &changed);
    let why = refused(&dir, &boot(&dir), "a changed vendor_boot");
    assert!(why.contains("vendor_boot does not have the hash"), "{why}");

    // vbmeta with one byte changed (in its descriptors): its own hash no longer matches.
    let mut changed = good.clone();
    let at = start_of("vbmeta_a") + good.vbmeta_range.end - 40;
    changed.disk[at] ^= 1;
    let dir = write("vbmeta", &changed);
    let why = refused(&dir, &boot(&dir), "a changed vbmeta");
    assert!(why.contains("vbmeta"), "{why}");

    // A vbmeta signed by another key, carrying that key: the signature holds, the key is not
    // DSA's.
    let mut other = good.clone();
    other.disk = signed_disk(key_b()).0;
    let dir = write("other-key", &other);
    let why = refused(&dir, &boot(&dir), "a vbmeta signed by another key");
    assert!(why.contains("not DSA's"), "{why}");

    // image.json with one byte changed: its signature fails, so the kernel and initrd it
    // records are not taken.
    let mut changed = good.clone();
    let at = changed.manifest.len() / 2;
    changed.manifest[at] ^= 0x20;
    let dir = write("manifest", &changed);
    let why = refused(&dir, &boot(&dir), "a changed image.json");
    assert!(why.contains("image.json is not signed"), "{why}");

    // A kernel that is not the one image.json records.
    let mut changed = good.clone();
    changed.kernel[3] ^= 1;
    let dir = write("kernel", &changed);
    let why = refused(&dir, &boot(&dir), "a changed kernel");
    assert!(why.contains("kernel bzImage does not have"), "{why}");

    // The direct-mapped mode: the copy as recorded boots green; with one byte changed (where no
    // partition is, so only its hash can tell) it is refused.
    let dir = write("mapped", good);
    let described = mapped_description(&good.disk);
    let copy = dir.join("system.img");
    let mut image = boot(&dir);
    image.mapped_copy = Some(MappedCopy {
        path: &copy,
        disk: &described,
    });
    let verified = verifier(key_a()).verify(&image).unwrap();
    assert_eq!(verified.state, BootState::Verified);
    let mut disk = good.disk.clone();
    let last = disk.len() - 10;
    disk[last] ^= 1;
    std::fs::write(&copy, &disk).unwrap();
    let why = verifier(key_a())
        .verify(&image)
        .expect_err("a changed direct-mapped system disk must be refused");
    assert!(is_not_verified(&why), "{why}");
    assert!(
        why.contains("direct-mapped system disk does not have"),
        "{why}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fr36_a_host_without_dsa_key_and_an_unsigned_image_boot_unlocked() {
    let good = fixture();
    let dir = write("no-key", good);
    // A host built without DSA's key: orange and unlocked, with the digest still given.
    let unverified = Verifier::new(Err("no key".into()), None)
        .verify(&boot(&dir))
        .unwrap();
    assert_eq!(unverified.state, BootState::Unverified);
    assert_eq!(unverified.vbmeta.as_ref().unwrap().digest, good.digest);
    let lines = unverified.bootconfig();
    assert!(lines.contains("androidboot.verifiedbootstate = \"orange\""));
    assert!(lines.contains("androidboot.vbmeta.device_state = \"unlocked\""));
    assert!(!lines.contains("veritymode"));

    // An image from before image.json was signed: its vbmeta is still checked against DSA's
    // key, and the boot is unlocked, as nothing vouches for its kernel and initrd.
    std::fs::remove_file(dir.join(SIGNATURE_FILE)).unwrap();
    let unverified = verifier(key_a()).verify(&boot(&dir)).unwrap();
    assert_eq!(unverified.state, BootState::Unverified);
    let why = verifier(key_b())
        .verify(&boot(&dir))
        .expect_err("another key's host refuses the vbmeta");
    assert!(why.contains("not DSA's"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fr36_the_top_level_vbmeta_is_read_from_the_slot_the_guest_boots() {
    // The guest boots slot a and reads its top-level vbmeta from vbmeta_a, so the host reads
    // that one too. A partition named plain vbmeta beside it is not what the guest checks:
    // here it holds a vbmeta signed by another key, which must neither refuse the boot nor
    // give the guest a digest its own check does not match.
    let good = fixture();
    let part = |name: &str| &good.disk[start_of(name)..start_of(name) + PART];
    let other_top = signed_disk(key_b()).1;
    let names = ["vbmeta_a", "boot_a", "vendor_boot_a", "vbmeta"];
    let mut slotted = good.clone();
    slotted.disk = disk_of(
        &names,
        &[
            part("vbmeta_a"),
            part("boot_a"),
            part("vendor_boot_a"),
            &other_top,
        ],
    );
    let dir = write("slot", &slotted);
    let verified = verifier(key_a())
        .verify(&boot(&dir))
        .expect("the image in slot a is DSA's");
    assert_eq!(verified.state, BootState::Verified);
    assert_eq!(verified.vbmeta.unwrap().digest, good.digest);

    // A host built without DSA's key gives the same digest, so the guest is told it: this is
    // the boot the image tests run.
    let unverified = Verifier::new(Err("no key".into()), None)
        .verify(&boot(&dir))
        .unwrap();
    assert_eq!(unverified.state, BootState::Unverified);
    let facts = unverified
        .vbmeta
        .as_ref()
        .expect("the vbmeta images of slot a are read without a key");
    assert_eq!(facts.digest, good.digest);
    let digest = format!(
        "androidboot.vbmeta.digest = \"{}\"",
        crate::hex::encode(&good.digest)
    );
    assert!(
        unverified.bootconfig().lines().any(|l| l == digest),
        "{digest} in:\n{}",
        unverified.bootconfig()
    );
    let _ = std::fs::remove_dir_all(&dir);

    // A disk whose vbmeta images cannot be read still boots unlocked without a key, and the
    // account says why no digest is given.
    let mut unreadable = good.clone();
    let names = ["boot_a", "vendor_boot_a"];
    unreadable.disk = disk_of(&names, &[part("boot_a"), part("vendor_boot_a")]);
    let dir = write("no-vbmeta", &unreadable);
    let unverified = Verifier::new(Err("no key".into()), None)
        .verify(&boot(&dir))
        .unwrap();
    assert_eq!(unverified.state, BootState::Unverified);
    assert!(unverified.vbmeta.is_none());
    let why = unverified.describe();
    assert!(
        why.contains("no vbmeta digest is given") && why.contains("no vbmeta partition"),
        "{why}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fr36_the_host_owns_the_verified_boot_words_of_the_command_line() {
    assert_eq!(
        strip_cmdline(
            "console=ttyS0 androidboot.verifiedbootstate=orange androidboot.hardware=cutf_cvm \
             androidboot.vbmeta.device_state=unlocked androidboot.veritymode=enforcing init=/init"
        ),
        "console=ttyS0 androidboot.hardware=cutf_cvm init=/init"
    );
    assert!(is_not_verified(&format!(
        "the guest did not start: {}",
        not_verified("x")
    )));
    assert!(!is_not_verified("the guest did not start: x"));
}

#[test]
fn fr36_a_trusted_key_is_read_from_openssl_modulus_text() {
    let key = key_a();
    let text = format!(
        "Modulus={}\n",
        crate::hex::encode(&key.modulus).to_uppercase()
    );
    assert_eq!(TrustedKey::from_modulus_text(&text).unwrap(), key.trusted());
    assert!(key.trusted().is_blob(&key.blob()));
    assert!(!key.trusted().is_blob(&key_b().blob()));
    assert!(TrustedKey::from_modulus_text("Modulus=abc").is_err());
}

#[test]
fn fr36_keys_made_before_signing_are_upgraded_in_the_first_verified_boot() {
    // The owner's data, made while the images were not yet signed: those boots were orange and
    // unlocked because of the image alone, and the first green boot of the same data lets
    // KeyMint open and wrap again the key blobs bound to that boot.
    let good = fixture();
    let dir = write("keys-before-signing", good);
    let data = dir.join("userdata.vhdx");
    let record = unverified_boot_record(&data);
    let quiet = |_: &str| {};

    std::fs::remove_file(dir.join(SIGNATURE_FILE)).unwrap();
    let before = verifier(key_a()).verify(&boot(&dir)).unwrap();
    assert_eq!(before.state, BootState::Unverified);
    assert!(before.before_signing);
    let lines = before.bootconfig_for_data(&data, &quiet);
    assert!(!lines.contains(UNLOCKED_BOOT_KEYS_BOOTCONFIG), "{lines}");
    assert!(
        !record.exists(),
        "an image made before signing marks nothing"
    );

    std::fs::write(dir.join(SIGNATURE_FILE), &good.signature).unwrap();
    let green = verifier(key_a()).verify(&boot(&dir)).unwrap();
    assert_eq!(green.state, BootState::Verified);
    assert!(!green.before_signing);
    let lines = green.bootconfig_for_data(&data, &quiet);
    assert!(lines.contains("androidboot.verifiedbootstate = \"green\""));
    assert!(
        lines.contains(&format!("{UNLOCKED_BOOT_KEYS_BOOTCONFIG} = \"upgrade\"\n")),
        "{lines}"
    );
    // Every later green boot keeps it: Keystore upgrades an app's key only when the app uses
    // it, which may be long after the first green boot.
    assert!(green
        .bootconfig_for_data(&data, &quiet)
        .contains(UNLOCKED_BOOT_KEYS_BOOTCONFIG));
    // The line is never part of a boot without the user's data in view.
    assert!(!green.bootconfig().contains(UNLOCKED_BOOT_KEYS_BOOTCONFIG));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fr36_keys_of_a_truly_unverified_boot_never_reach_a_verified_one() {
    // A host without DSA's key boots any image orange and unlocked. Keys made then are made by
    // software nothing vouched for, so once that data has booted so, no verified boot of it
    // lets KeyMint upgrade keys of an unverified boot again. A verified boot itself never gets
    // the line in an unverified state: KeyMint only reads it when the boot is green and locked,
    // so a key made under green stays bound to green.
    let good = fixture();
    let dir = write("truly-unverified", good);
    let data = dir.join("userdata.vhdx");
    let record = unverified_boot_record(&data);
    let quiet = |_: &str| {};

    let orange = Verifier::new(Err("no key".into()), None)
        .verify(&boot(&dir))
        .unwrap();
    assert_eq!(orange.state, BootState::Unverified);
    assert!(!orange.before_signing);
    let lines = orange.bootconfig_for_data(&data, &quiet);
    assert!(!lines.contains(UNLOCKED_BOOT_KEYS_BOOTCONFIG), "{lines}");
    assert!(
        record.exists(),
        "the unverified boot is recorded with the data"
    );

    let green = verifier(key_a()).verify(&boot(&dir)).unwrap();
    assert_eq!(green.state, BootState::Verified);
    let lines = green.bootconfig_for_data(&data, &quiet);
    assert!(!lines.contains(UNLOCKED_BOOT_KEYS_BOOTCONFIG), "{lines}");

    // An image made before signing does not take the record back.
    std::fs::remove_file(dir.join(SIGNATURE_FILE)).unwrap();
    let before = verifier(key_a()).verify(&boot(&dir)).unwrap();
    assert!(before.before_signing);
    before.bootconfig_for_data(&data, &quiet);
    assert!(record.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fr14_an_image_the_host_cannot_read_is_not_refused_as_unverified() {
    // A disk the host could not open (sharing, a sparse file its virtual disk calls refuse)
    // says nothing about the image: the start is a problem with the computer, and an image on
    // trial is not given up for it. A file that reads but is wrong is still refused.
    let good = fixture();
    let dir = write("unreadable", good);
    let held = HeldFromHost::new(&dir.join("system.img"));
    let why = verifier(key_a())
        .verify(&boot(&dir))
        .expect_err("an image whose disk cannot be read does not boot");
    assert!(is_not_checked(&why), "{why}");
    assert!(!is_not_verified(&why), "{why}");
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Keeps the host from opening a file while it lives, for a cause the host can fix: on Windows
/// another program holds it open without sharing, elsewhere it has lost its read permission.
struct HeldFromHost {
    #[cfg(unix)]
    path: PathBuf,
    #[cfg(windows)]
    _held: std::fs::File,
}

impl HeldFromHost {
    fn new(path: &Path) -> HeldFromHost {
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(path)
                .unwrap()
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        assert!(
            std::fs::File::open(path).is_err(),
            "the test cannot keep {} from the host (a test run as root reads every file)",
            path.display()
        );
        HeldFromHost {
            #[cfg(unix)]
            path: path.to_path_buf(),
            #[cfg(windows)]
            _held: held,
        }
    }
}

impl Drop for HeldFromHost {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o644));
        }
    }
}

#[test]
fn fr14_an_image_file_that_is_missing_or_not_what_it_should_be_is_the_images_failure() {
    // A release build checks the image before it boots. A file the image brings that is not
    // there, or whose contents are not what the boot needs, is not a problem with the computer:
    // no host boots that image, so an update on trial is rolled back for it.
    let good = fixture();
    let images_failure = |dir: &Path, image: &BootImage<'_>, what: &str| {
        let why = verifier(key_a())
            .verify(image)
            .expect_err(&format!("{what} does not boot"));
        assert!(
            crate::start_failure::is_image_problem(&why),
            "{what}: {why}"
        );
        assert!(!is_not_checked(&why), "{what}: {why}");
        let _ = std::fs::remove_dir_all(dir);
        why
    };

    // A system disk that is not a disk: its partition table is past its end.
    let dir = write("not-a-disk", good);
    std::fs::write(dir.join("system.img"), b"image 16.0.2").unwrap();
    let why = images_failure(&dir, &boot(&dir), "a system disk that is not a disk");
    assert!(why.contains("past the end"), "{why}");

    // A system disk cut short, after its partition table.
    let dir = write("cut-short", good);
    std::fs::write(dir.join("system.img"), &good.disk[..good.disk.len() / 2]).unwrap();
    images_failure(&dir, &boot(&dir), "a system disk cut short");

    // A VHDX whose header is not one.
    let dir = write("bad-vhdx", good);
    let mut header = b"vhdxfile".to_vec();
    header.resize(4096, 0);
    std::fs::write(dir.join("system.img"), &header).unwrap();
    images_failure(&dir, &boot(&dir), "a VHDX without its headers");

    // Files of the image's folder that are not there.
    for name in ["system.img", "bzImage", "initrd.img", "image.json"] {
        let dir = write("missing", good);
        std::fs::remove_file(dir.join(name)).unwrap();
        let why = images_failure(&dir, &boot(&dir), &format!("an image without {name}"));
        assert!(why.contains(name), "{why}");
    }
}

#[test]
fn fr14_a_disk_of_the_hosts_that_is_missing_or_held_is_the_hosts_failure() {
    // The disk the VM attaches is not always the image's: an image of one disk boots the
    // user's disk, which the host made. That one missing is for the host to make again, and a
    // disk of the image's that another program holds is for the host to free. Neither says
    // anything about the image.
    let good = fixture();
    let dir = write("hosts-disk", good);
    let users = scratch("users-disk");
    let user_disk = users.join("userdata.vhdx");
    let mut image = boot(&dir);
    image.system_disk = user_disk.as_path();
    let why = verifier(key_a())
        .verify(&image)
        .expect_err("a missing disk does not boot");
    assert!(is_not_checked(&why), "{why}");
    assert!(!crate::start_failure::is_image_problem(&why), "{why}");

    for name in ["system.img", "bzImage", "image.json"] {
        let held = HeldFromHost::new(&dir.join(name));
        let why = verifier(key_a())
            .verify(&boot(&dir))
            .expect_err(&format!("an image whose {name} is held does not boot"));
        assert!(is_not_checked(&why), "{name}: {why}");
        assert!(
            !crate::start_failure::is_image_problem(&why),
            "{name}: {why}"
        );
        drop(held);
    }
    // Once the host can read them, the same image boots.
    let verified = verifier(key_a()).verify(&boot(&dir)).unwrap();
    assert_eq!(verified.state, BootState::Verified);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&users);
}

/// Asserts that `why`, a start's error, is the host's, not the image's.
fn hosts_failure(why: &str, what: &str) {
    assert!(is_not_checked(why), "{what}: {why}");
    assert!(!is_not_verified(why), "{what}: {why}");
    assert!(
        !crate::start_failure::is_image_problem(why),
        "{what}: {why}"
    );
}

#[test]
fn fr14_a_broken_copy_the_host_made_of_a_sound_image_is_made_again_and_the_boot_goes_on() {
    // The direct-mapped copy of the system disk is a file the host made from the image, in a
    // folder of its own. Cut short by a crash or a full disk, or changed since it was checked,
    // it says nothing about the image: the host checks the image's own disk, makes the copy
    // again from it, and the same start goes on.
    let good = fixture();
    let dir = write("remade", good);
    let host = scratch("remade-copy");
    let copy = host.join("17.0.0-1.img");
    let described = mapped_description(&good.disk);
    let mut image = boot(&dir);
    image.mapped_copy = Some(MappedCopy {
        path: &copy,
        disk: &described,
    });
    let checker = verifier(key_a());
    let remakes = AtomicUsize::new(0);
    let remake = || -> Result<(), String> {
        remakes.fetch_add(1, Ordering::SeqCst);
        std::fs::write(&copy, &good.disk).map_err(|e| e.to_string())
    };
    let half = good.disk[..good.disk.len() / 2].to_vec();
    let mut changed = good.disk.clone();
    let last = changed.len() - 10;
    changed[last] ^= 1;
    for (what, broken) in [
        ("cut short", half.clone()),
        ("cut short before its partition table", b"a copy".to_vec()),
        ("changed where no partition is", changed),
    ] {
        std::fs::write(&copy, &broken).unwrap();
        remakes.store(0, Ordering::SeqCst);
        let checked = checker
            .verify_remaking(&image, &remake)
            .unwrap_or_else(|why| panic!("a copy {what} is made again and boots: {why}"));
        let CheckedBoot::AsGiven(verified) = checked else {
            panic!("a copy {what} made again is the one that boots: {checked:?}");
        };
        assert_eq!(verified.state, BootState::Verified, "{what}");
        assert_eq!(remakes.load(Ordering::SeqCst), 1, "{what}: made again once");
        assert_eq!(std::fs::read(&copy).unwrap(), good.disk, "{what}");
    }

    // A check that cannot make the copy again still does not blame the image for it.
    std::fs::write(&copy, &half).unwrap();
    let why = checker
        .verify(&image)
        .expect_err("a broken copy is not booted");
    hosts_failure(&why, "a broken copy, not made again");

    // A copy that cannot be made again, or still does not pass once it was, is the host's
    // problem, made only once in a start. The image's own disk has just passed, so the same
    // start goes on from it, without the copy, verified as that disk is.
    let full = || -> Result<(), String> {
        remakes.fetch_add(1, Ordering::SeqCst);
        Err("there is not enough space on the disk".into())
    };
    let still_short = || -> Result<(), String> {
        remakes.fetch_add(1, Ordering::SeqCst);
        std::fs::write(&copy, &half).map_err(|e| e.to_string())
    };
    let own = checker
        .verify(&boot(&dir))
        .expect("the image's own disk passes");
    type Remake<'a> = &'a dyn Fn() -> Result<(), String>;
    let cases: [(&str, Remake, &str); 2] = [
        (
            "a copy that cannot be made again",
            &full,
            "not enough space",
        ),
        (
            "a copy still broken once made again",
            &still_short,
            "still does not pass",
        ),
    ];
    for (what, remake, said) in cases {
        std::fs::write(&copy, &half).unwrap();
        remakes.store(0, Ordering::SeqCst);
        let checked = checker
            .verify_remaking(&image, remake)
            .unwrap_or_else(|why| panic!("{what}: the start goes on, not {why}"));
        let CheckedBoot::OwnDisk {
            verified,
            copy_problem,
        } = checked
        else {
            panic!("{what} is not attached: {checked:?}");
        };
        assert_eq!(verified, own, "{what}: as the image's own disk boots");
        assert_eq!(verified.state, BootState::Verified, "{what}");
        assert!(copy_problem.contains(said), "{what}: {copy_problem}");
        assert!(
            copy_problem.contains("the image's own disk"),
            "{what}: {copy_problem}"
        );
        // A problem of the host's, not the account of a start that did not happen.
        assert!(!is_not_checked(&copy_problem), "{what}: {copy_problem}");
        assert!(!is_not_verified(&copy_problem), "{what}: {copy_problem}");
        assert!(
            !crate::start_failure::is_image_problem(&copy_problem),
            "{what}: {copy_problem}"
        );
        assert_eq!(remakes.load(Ordering::SeqCst), 1, "{what}: no second try");
    }
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&host);
}

#[test]
fn fr14_a_broken_copy_of_an_image_whose_own_disk_is_broken_still_blames_the_image() {
    // When the image's own disk does not pass either, the image is to blame, as without the
    // copy, and nothing is made from it.
    let good = fixture();
    let described = mapped_description(&good.disk);
    let remakes = AtomicUsize::new(0);
    let remake = || -> Result<(), String> {
        remakes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };

    // vendor_boot changed on the image's own disk: verified boot refuses the image.
    let mut changed = good.clone();
    changed.disk[start_of("vendor_boot_a") + 7] ^= 0x80;
    let dir = write("own-changed", &changed);
    let host = scratch("own-changed-copy");
    let copy = host.join("17.0.0-1.img");
    std::fs::write(&copy, &good.disk[..good.disk.len() / 2]).unwrap();
    let mut image = boot(&dir);
    image.mapped_copy = Some(MappedCopy {
        path: &copy,
        disk: &described,
    });
    let why = verifier(key_a())
        .verify_remaking(&image, &remake)
        .expect_err("an image whose own disk is changed does not boot");
    assert!(is_not_verified(&why), "{why}");
    assert!(why.contains("vendor_boot does not have the hash"), "{why}");
    assert_eq!(remakes.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&dir);

    // The image's own disk cut short: a file the image brings that its boot cannot use.
    let dir = write("own-cut-short", good);
    std::fs::write(dir.join("system.img"), &good.disk[..good.disk.len() / 2]).unwrap();
    let mut image = boot(&dir);
    image.mapped_copy = Some(MappedCopy {
        path: &copy,
        disk: &described,
    });
    let why = verifier(key_a())
        .verify_remaking(&image, &remake)
        .expect_err("an image whose own disk is cut short does not boot");
    assert!(crate::start_failure::is_image_problem(&why), "{why}");
    assert!(!is_not_checked(&why), "{why}");
    assert_eq!(remakes.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&host);
}

#[test]
fn fr14_a_users_disk_that_cannot_be_read_as_a_disk_is_the_hosts_and_never_made_again() {
    // An image of one disk boots the user's disk, which holds the user's data. One that is not
    // a disk, or is cut short, says nothing about the image, and the host never makes it again
    // or replaces it: the start is the host's failure, and says whose disk it is.
    let good = fixture();
    let dir = write("users-disk-image", good);
    let users = scratch("users-disk-contents");
    let user_disk = users.join("userdata.vhdx");
    let mut image = boot(&dir);
    image.system_disk = user_disk.as_path();
    let remakes = AtomicUsize::new(0);
    let remake = || -> Result<(), String> {
        remakes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    for (what, contents) in [
        ("not a disk", b"the user's data".to_vec()),
        ("cut short", good.disk[..good.disk.len() / 2].to_vec()),
    ] {
        std::fs::write(&user_disk, &contents).unwrap();
        let why = verifier(key_a())
            .verify_remaking(&image, &remake)
            .expect_err("a user's disk that cannot be read does not boot");
        hosts_failure(&why, what);
        assert!(why.contains("this user's Android data"), "{what}: {why}");
        assert_eq!(remakes.load(Ordering::SeqCst), 0, "{what}");
        assert_eq!(std::fs::read(&user_disk).unwrap(), contents, "{what}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&users);
}
