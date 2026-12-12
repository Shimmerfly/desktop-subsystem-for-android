//! Images for tests of verified boot, made here and laid out as avbtool lays them out: a disk
//! with `vbmeta_a`, `boot_a` and `vendor_boot_a`, the top-level vbmeta chaining to boot (whose
//! vbmeta is in its footer) and holding vendor_boot's hash, and an image folder whose
//! `image.json` is signed.
//!
//! The keys are made in the test, so nothing secret is checked in and nothing is downloaded.
//! Each is a 4096-bit modulus that is a product of Mersenne primes (multi-prime RSA): plainly
//! not a key anyone keeps, and its private exponent follows from the primes without a prime
//! search.
//!
//! Only the crate's own tests and the tests of crates that turn on the `test-images` feature
//! build this module; no host ships it.

use std::path::Path;
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use super::{avb, rsa, TrustedKey, SIGNATURE_FILE};
use crate::direct_mapped_disk::SystemDisk;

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
pub struct TestKey {
    /// The RSA modulus, big-endian.
    pub modulus: Vec<u8>,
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

    /// The PKCS #1 v1.5 signature of the SHA-256 `digest`.
    pub fn sign(&self, digest: &[u8]) -> Vec<u8> {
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

    /// The key as an AVB public key blob.
    pub fn blob(&self) -> Vec<u8> {
        avb::public_key_blob(&self.modulus).unwrap()
    }

    /// The key as a host trusts it.
    pub fn trusted(&self) -> TrustedKey {
        TrustedKey::from_modulus(&self.modulus).unwrap()
    }
}

/// The key the test images are signed with.
pub fn key_a() -> &'static TestKey {
    static KEY: OnceLock<TestKey> = OnceLock::new();
    KEY.get_or_init(|| TestKey::of_mersenne_primes(&[3217, 607, 127, 107, 31, 7]))
}

/// Another key, which is not DSA's in any test.
pub fn key_b() -> &'static TestKey {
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

/// A hash descriptor of `image`, the partition `partition` holds, with `salt`.
pub fn hash_descriptor(partition: &str, image: &[u8], salt: &[u8]) -> Vec<u8> {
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

/// A chain descriptor to `partition`, whose vbmeta `key` signs.
pub fn chain_descriptor(partition: &str, key: &[u8]) -> Vec<u8> {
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
pub fn vbmeta(key: &TestKey, descriptors: &[u8], flags: u32) -> Vec<u8> {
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

/// An AVB footer: the partition's image is `original` bytes, its vbmeta `size` bytes at
/// `offset`.
pub fn footer(original: u64, offset: u64, size: u64) -> Vec<u8> {
    let mut out = b"AVBf".to_vec();
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&original.to_be_bytes());
    out.extend_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(&size.to_be_bytes());
    out.resize(avb::FOOTER_SIZE, 0);
    out
}

pub const SECTOR: usize = 512;
pub const PART: usize = 64 * 1024;
pub const FIRST: usize = 34 * SECTOR;
pub const PARTITIONS: [&str; 3] = ["vbmeta_a", "boot_a", "vendor_boot_a"];

/// Where the partition `name` starts on the test disk.
pub fn start_of(name: &str) -> usize {
    start_in(&PARTITIONS, name)
}

/// Where the partition `name` starts on a disk of the partitions `names`, in that order.
pub fn start_in(names: &[&str], name: &str) -> usize {
    FIRST + names.iter().position(|p| *p == name).unwrap() * PART
}

/// A raw disk with a GUID partition table and the three partitions' contents, then 64 KiB that
/// no partition holds.
pub fn disk(contents: [&[u8]; 3]) -> Vec<u8> {
    disk_of(&PARTITIONS, &contents)
}

/// A raw disk with a GUID partition table and the partitions `names` holding `contents`, then
/// 64 KiB that no partition holds.
pub fn disk_of(names: &[&str], contents: &[&[u8]]) -> Vec<u8> {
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
pub struct Fixture {
    pub disk: Vec<u8>,
    pub manifest: Vec<u8>,
    pub signature: Vec<u8>,
    pub kernel: Vec<u8>,
    pub initrd: Vec<u8>,
    /// The vbmeta digest the guest must be told: SHA-256 of vbmeta then boot's vbmeta.
    pub digest: Vec<u8>,
    pub vbmeta_size: usize,
    /// Where the top-level vbmeta's own bytes are on the disk.
    pub vbmeta_range: std::ops::Range<usize>,
}

impl Fixture {
    /// Writes the image into the folder `dir`, its system disk as `system_disk`, beside the
    /// kernel `bzImage`, the initrd `initrd.img`, `image.json` and its signature.
    pub fn write_into(&self, dir: &Path, system_disk: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(system_disk), &self.disk).unwrap();
        std::fs::write(dir.join("image.json"), &self.manifest).unwrap();
        std::fs::write(dir.join(SIGNATURE_FILE), &self.signature).unwrap();
        std::fs::write(dir.join("bzImage"), &self.kernel).unwrap();
        std::fs::write(dir.join("initrd.img"), &self.initrd).unwrap();
    }
}

/// The contents of the boot partition.
pub fn boot_contents() -> Vec<u8> {
    (0..4096u32).map(|i| (i * 7 + 3) as u8).collect()
}

/// The contents of the vendor_boot partition.
pub fn vendor_boot_contents() -> Vec<u8> {
    (0..4096u32).map(|i| (i * 13 + 1) as u8).collect()
}

/// The disk of an image whose top-level vbmeta is signed by `top_key`; boot's by key A.
pub fn signed_disk(top_key: &TestKey) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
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

/// The SHA-256 of `data`, in hexadecimal.
pub fn hex_sha256(data: &[u8]) -> String {
    crate::hex::encode(&Sha256::digest(data))
}

/// What the image build records of the host's copy of `disk`, the direct-mapped mode's disk.
pub fn mapped_description(disk: &[u8]) -> SystemDisk {
    SystemDisk {
        format: crate::direct_mapped_disk::FORMAT,
        bytes: disk.len() as u64,
        sha256: hex_sha256(disk),
        super_bytes: PART as u64,
    }
}

/// The image of version `17.0.0-1`, signed by key A, made once.
pub fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| fixture_for("17.0.0-1"))
}

/// An image whose `image.json` names `version`, signed by key A. Its direct-mapped copy is the
/// same bytes as its system disk ([`mapped_description`]).
pub fn fixture_for(version: &str) -> Fixture {
    let (disk, top, boot_vbmeta) = signed_disk(key_a());
    let kernel = b"a kernel".repeat(100);
    let initrd = b"an initrd".repeat(100);
    let manifest = serde_json::json!({
        "version": version,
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
}
