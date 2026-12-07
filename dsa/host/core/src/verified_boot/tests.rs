//! Verified boot against images made here, laid out as avbtool lays them out: a disk with
//! `vbmeta_a`, `boot_a` and `vendor_boot_a`, the top-level vbmeta chaining to boot (whose vbmeta
//! is in its footer) and holding vendor_boot's hash, and an image folder whose `image.json` is
//! signed.
//!
//! The keys are made in the test, so nothing secret is checked in and nothing is downloaded.
//! Each is a 4096-bit modulus that is a product of Mersenne primes (multi-prime RSA): plainly
//! not a key anyone keeps, and its private exponent follows from the primes without a prime
//! search.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use super::*;

const E: u64 = 65537;

/// Little-endian limbs without leading zero limbs.
fn trim(mut v: Vec<u32>) -> Vec<u32> {
    while v.len() > 1 && v.last() == Some(&0) {
        v.pop();
    }
    v
}

/// 2^p - 1.
fn mersenne(p: u32) -> Vec<u32> {
    let mut v = vec![u32::MAX; (p / 32) as usize];
    if p % 32 != 0 {
        v.push((1u32 << (p % 32)) - 1);
    }
    v
}

fn mul(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = vec![0u32; a.len() + b.len() + 1];
    for (i, &x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let t = u64::from(out[i + j]) + u64::from(x) * u64::from(y) + carry;
            out[i + j] = t as u32;
            carry = t >> 32;
        }
        let mut k = i + b.len();
        while carry != 0 {
            let t = u64::from(out[k]) + carry;
            out[k] = t as u32;
            carry = t >> 32;
            k += 1;
        }
    }
    trim(out)
}

fn mul_add_small(a: &[u32], m: u64, add: u64) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + 2);
    let mut carry = add as u128;
    for &x in a {
        let t = u128::from(x) * u128::from(m) + carry;
        out.push(t as u32);
        carry = t >> 32;
    }
    while carry != 0 {
        out.push(carry as u32);
        carry >>= 32;
    }
    trim(out)
}

fn div_small(a: &[u32], d: u64) -> (Vec<u32>, u64) {
    let mut out = vec![0u32; a.len()];
    let mut rem = 0u64;
    for i in (0..a.len()).rev() {
        let cur = (rem << 32) | u64::from(a[i]);
        out[i] = (cur / d) as u32;
        rem = cur % d;
    }
    (trim(out), rem)
}

fn pow_small(mut base: u64, mut exp: u64, m: u64) -> u64 {
    let mut acc = 1u64;
    base %= m;
    while exp > 0 {
        if exp & 1 == 1 {
            acc = acc * base % m;
        }
        base = base * base % m;
        exp >>= 1;
    }
    acc
}

fn be(v: &[u32]) -> Vec<u8> {
    rsa::trim_be(&rsa::limbs_to_be(v, v.len() * 4)).to_vec()
}

/// A test signing key.
struct TestKey {
    modulus: Vec<u8>,
    d: Vec<u8>,
}

impl TestKey {
    /// The key whose modulus is the product of the Mersenne primes 2^p - 1 for each of
    /// `exponents` (which add up to 4096, so the modulus has 4096 bits). Each p - 1 is not a
    /// multiple of 32, so 65537 (2 has order 32 modulo it) is prime to each prime less one.
    fn of_mersenne_primes(exponents: &[u32]) -> TestKey {
        assert_eq!(exponents.iter().sum::<u32>(), 4096);
        let mut n = vec![1u32];
        let mut phi = vec![1u32];
        for &p in exponents {
            let prime = mersenne(p);
            let mut less_one = prime.clone();
            less_one[0] -= 1;
            n = mul(&n, &prime);
            phi = mul(&phi, &trim(less_one));
        }
        // d = (1 + k * phi) / e with k * phi = -1 mod e.
        let (_, phi_mod_e) = div_small(&phi, E);
        let inverse = pow_small(phi_mod_e, E - 2, E);
        let k = (E - inverse) % E;
        let (d, rem) = div_small(&mul_add_small(&phi, k, 1), E);
        assert_eq!(rem, 0, "the private exponent divides out");
        let modulus = be(&n);
        assert_eq!(modulus.len(), 512, "a 4096-bit modulus");
        TestKey { modulus, d: be(&d) }
    }

    fn sign(&self, digest: &[u8]) -> Vec<u8> {
        let em = rsa::pkcs1_encoding(512, &rsa::SHA256_DIGEST_INFO, digest).unwrap();
        let key = rsa::Modulus::new(&self.modulus).unwrap();
        let m = rsa::limbs_from_be(&em, key.limbs());
        let signature = rsa::limbs_to_be(&key.pow(&m, &self.d), 512);
        assert!(
            rsa::verify(&self.modulus, &signature, &rsa::SHA256_DIGEST_INFO, digest),
            "a test key's signature verifies"
        );
        signature
    }

    fn blob(&self) -> Vec<u8> {
        avb::public_key_blob(&self.modulus).unwrap()
    }

    fn trusted(&self) -> TrustedKey {
        TrustedKey::from_modulus(&self.modulus).unwrap()
    }
}

fn key_a() -> &'static TestKey {
    static KEY: OnceLock<TestKey> = OnceLock::new();
    KEY.get_or_init(|| TestKey::of_mersenne_primes(&[3217, 607, 127, 107, 31, 7]))
}

fn key_b() -> &'static TestKey {
    static KEY: OnceLock<TestKey> = OnceLock::new();
    KEY.get_or_init(|| TestKey::of_mersenne_primes(&[2281, 1279, 521, 13, 2]))
}

fn pad(v: &mut Vec<u8>, to: usize) {
    while v.len() % to != 0 {
        v.push(0);
    }
}

fn descriptor(tag: u64, mut body: Vec<u8>) -> Vec<u8> {
    pad(&mut body, 8);
    let mut out = Vec::new();
    out.extend_from_slice(&tag.to_be_bytes());
    out.extend_from_slice(&(body.len() as u64).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

fn hash_descriptor(partition: &str, image: &[u8], salt: &[u8]) -> Vec<u8> {
    let digest = Sha256::new()
        .chain_update(salt)
        .chain_update(image)
        .finalize();
    let mut body = Vec::new();
    body.extend_from_slice(&(image.len() as u64).to_be_bytes());
    let mut algorithm = [0u8; 32];
    algorithm[..6].copy_from_slice(b"sha256");
    body.extend_from_slice(&algorithm);
    body.extend_from_slice(&(partition.len() as u32).to_be_bytes());
    body.extend_from_slice(&(salt.len() as u32).to_be_bytes());
    body.extend_from_slice(&(digest.len() as u32).to_be_bytes());
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&[0u8; 60]);
    body.extend_from_slice(partition.as_bytes());
    body.extend_from_slice(salt);
    body.extend_from_slice(&digest);
    descriptor(2, body)
}

fn chain_descriptor(partition: &str, key: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&(partition.len() as u32).to_be_bytes());
    body.extend_from_slice(&(key.len() as u32).to_be_bytes());
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&[0u8; 60]);
    body.extend_from_slice(partition.as_bytes());
    body.extend_from_slice(key);
    descriptor(4, body)
}

/// A vbmeta image as avbtool's `make_vbmeta_image` writes it: SHA256_RSA4096, the descriptors
/// then the public key in the auxiliary block.
fn vbmeta(key: &TestKey, descriptors: &[u8], flags: u32) -> Vec<u8> {
    let blob = key.blob();
    let mut aux = descriptors.to_vec();
    let key_offset = aux.len();
    aux.extend_from_slice(&blob);
    pad(&mut aux, 64);
    let auth_size = (32 + 512usize).div_ceil(64) * 64;
    let mut header = vec![0u8; avb::HEADER_SIZE];
    let mut put32 = |at: usize, v: u32| header[at..at + 4].copy_from_slice(&v.to_be_bytes());
    put32(4, 1);
    put32(8, 0);
    put32(28, avb::Algorithm::Sha256Rsa(4096).type_number());
    put32(120, flags);
    let mut put64 = |at: usize, v: u64| header[at..at + 8].copy_from_slice(&v.to_be_bytes());
    put64(12, auth_size as u64);
    put64(20, aux.len() as u64);
    put64(32, 0);
    put64(40, 32);
    put64(48, 32);
    put64(56, 512);
    put64(64, key_offset as u64);
    put64(72, blob.len() as u64);
    put64(80, (key_offset + blob.len()) as u64);
    put64(88, 0);
    put64(96, 0);
    put64(104, descriptors.len() as u64);
    header[0..4].copy_from_slice(b"AVB0");
    header[128..141].copy_from_slice(b"avbtool 1.3.0");
    let hash = Sha256::new()
        .chain_update(&header)
        .chain_update(&aux)
        .finalize();
    let mut auth = hash.to_vec();
    auth.extend_from_slice(&key.sign(&hash));
    auth.resize(auth_size, 0);
    [header, auth, aux].concat()
}

fn footer(original: u64, offset: u64, size: u64) -> Vec<u8> {
    let mut out = b"AVBf".to_vec();
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&original.to_be_bytes());
    out.extend_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(&size.to_be_bytes());
    out.resize(avb::FOOTER_SIZE, 0);
    out
}

const SECTOR: usize = 512;
const PART: usize = 64 * 1024;
const FIRST: usize = 34 * SECTOR;
const PARTITIONS: [&str; 3] = ["vbmeta_a", "boot_a", "vendor_boot_a"];

/// Where the partition `name` starts on the test disk.
fn start_of(name: &str) -> usize {
    start_in(&PARTITIONS, name)
}

/// Where the partition `name` starts on a disk of the partitions `names`, in that order.
fn start_in(names: &[&str], name: &str) -> usize {
    FIRST + names.iter().position(|p| *p == name).unwrap() * PART
}

/// A raw disk with a GUID partition table and the three partitions' contents, then 64 KiB that
/// no partition holds.
fn disk(contents: [&[u8]; 3]) -> Vec<u8> {
    disk_of(&PARTITIONS, &contents)
}

/// A raw disk with a GUID partition table and the partitions `names` holding `contents`, then
/// 64 KiB that no partition holds.
fn disk_of(names: &[&str], contents: &[&[u8]]) -> Vec<u8> {
    let mut disk = vec![0u8; FIRST + (names.len() + 1) * PART];
    disk[SECTOR..SECTOR + 8].copy_from_slice(b"EFI PART");
    disk[SECTOR + 72..SECTOR + 80].copy_from_slice(&2u64.to_le_bytes());
    disk[SECTOR + 80..SECTOR + 84].copy_from_slice(&(names.len() as u32 + 1).to_le_bytes());
    disk[SECTOR + 84..SECTOR + 88].copy_from_slice(&128u32.to_le_bytes());
    for (i, name) in names.iter().enumerate() {
        let start = start_in(names, name);
        let entry = 2 * SECTOR + i * 128;
        disk[entry..entry + 16].copy_from_slice(&[0x11; 16]);
        let first = (start / SECTOR) as u64;
        let last = first + (PART / SECTOR) as u64 - 1;
        disk[entry + 32..entry + 40].copy_from_slice(&first.to_le_bytes());
        disk[entry + 40..entry + 48].copy_from_slice(&last.to_le_bytes());
        for (j, unit) in name.encode_utf16().enumerate() {
            disk[entry + 56 + 2 * j..entry + 58 + 2 * j].copy_from_slice(&unit.to_le_bytes());
        }
        disk[start..start + contents[i].len()].copy_from_slice(contents[i]);
    }
    disk
}

/// An image whose files a test writes and changes.
#[derive(Clone)]
struct Fixture {
    disk: Vec<u8>,
    manifest: Vec<u8>,
    signature: Vec<u8>,
    kernel: Vec<u8>,
    initrd: Vec<u8>,
    /// The vbmeta digest the guest must be told: SHA-256 of vbmeta then boot's vbmeta.
    digest: Vec<u8>,
    vbmeta_size: usize,
    /// Where the top-level vbmeta's own bytes are on the disk.
    vbmeta_range: std::ops::Range<usize>,
}

fn boot_contents() -> Vec<u8> {
    (0..4096u32).map(|i| (i * 7 + 3) as u8).collect()
}

fn vendor_boot_contents() -> Vec<u8> {
    (0..4096u32).map(|i| (i * 13 + 1) as u8).collect()
}

/// The disk of an image whose top-level vbmeta is signed by `top_key`; boot's by key A.
fn signed_disk(top_key: &TestKey) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let boot = boot_contents();
    let boot_vbmeta = vbmeta(key_a(), &hash_descriptor("boot", &boot, b"boot salt"), 0);
    let mut boot_part = vec![0u8; PART];
    boot_part[..boot.len()].copy_from_slice(&boot);
    boot_part[4096..4096 + boot_vbmeta.len()].copy_from_slice(&boot_vbmeta);
    boot_part[PART - avb::FOOTER_SIZE..].copy_from_slice(&footer(
        4096,
        4096,
        boot_vbmeta.len() as u64,
    ));
    let vendor_boot = vendor_boot_contents();
    let descriptors = [
        chain_descriptor("boot", &key_a().blob()),
        hash_descriptor("vendor_boot", &vendor_boot, b"vendor salt"),
    ]
    .concat();
    let top = vbmeta(top_key, &descriptors, 0);
    let disk = disk([&top, &boot_part, &vendor_boot]);
    (disk, top, boot_vbmeta)
}

fn hex_sha256(data: &[u8]) -> String {
    crate::hex::encode(&Sha256::digest(data))
}

/// What the image build records of the host's copy of `disk`, the direct-mapped mode's disk.
fn mapped_description(disk: &[u8]) -> SystemDisk {
    SystemDisk {
        format: crate::direct_mapped_disk::FORMAT,
        bytes: disk.len() as u64,
        sha256: hex_sha256(disk),
        super_bytes: PART as u64,
    }
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let (disk, top, boot_vbmeta) = signed_disk(key_a());
        let kernel = b"a kernel".repeat(100);
        let initrd = b"an initrd".repeat(100);
        let manifest = serde_json::json!({
            "version": "17.0.0-1",
            "kernel_cmdline": "init=/init androidboot.slot_suffix=_a",
            "files": {
                "bzImage": {"size": kernel.len(), "sha256": hex_sha256(&kernel)},
                "initrd.img": {"size": initrd.len(), "sha256": hex_sha256(&initrd)},
            },
            "direct_mapped": {
                "fstab_suffix": "dsa_dax",
                "system_disk": mapped_description(&disk),
            },
        });
        let manifest = serde_json::to_vec_pretty(&manifest).unwrap();
        let signature = key_a().sign(&Sha256::digest(&manifest));
        let digest = Sha256::new()
            .chain_update(&top)
            .chain_update(&boot_vbmeta)
            .finalize()
            .to_vec();
        Fixture {
            vbmeta_size: top.len() + boot_vbmeta.len(),
            vbmeta_range: 0..top.len(),
            disk,
            manifest,
            signature,
            kernel,
            initrd,
            digest,
        }
    })
}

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
