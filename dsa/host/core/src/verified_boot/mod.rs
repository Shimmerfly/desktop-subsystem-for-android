//! Verified boot on the host: the host does what a phone's bootloader does before it starts
//! Android.
//!
//! The guest has no bootloader; the host hands the VM a kernel and an initrd itself. So before
//! every boot the host checks the image it is about to boot, with DSA's AVB public key, which
//! is built into the host and never read from an image:
//!
//! - the top-level vbmeta on the system disk the VM attaches is signed by that key, and turns
//!   neither verification nor dm-verity off;
//! - every partition it chains to (boot, init_boot, vbmeta_system and the rest) has a vbmeta
//!   signed by the key the chain names;
//! - every partition a hash descriptor covers (boot, init_boot, vendor_boot) has that hash;
//! - `image.json` is signed by the same key (`image.json.sig`, made by the image build), and
//!   the kernel and initrd the host hands the VM, and in the direct-mapped mode the host's
//!   uncompressed copy of the system disk, have the SHA-256 it records.
//!
//! The logical partitions (system, vendor and the rest) are not hashed here: the guest mounts
//! them with dm-verity against the hashtree descriptors of the vbmeta images checked here.
//!
//! When everything holds, the boot is `green` and `locked`, and the host passes the guest the
//! vbmeta digest first-stage init compares the vbmeta images it reads against
//! ([`VerifiedBoot::bootconfig`]). When anything fails, the host does not boot the image and
//! says why ([`NOT_VERIFIED_PREFIX`]). Two cases boot `orange` and `unlocked` instead, as an
//! unlocked phone does, and say so: a build of the host without DSA's key (a developer's own
//! build), which cannot tell DSA's images from any other, and an image made before images were
//! signed, whose kernel and initrd nothing vouches for. Neither is reported as verified.
//!
//! Only what the image brings can count against the image. The direct-mapped copy of the
//! system disk is a file the host made: when it does not pass, the host checks the image's own
//! disk, and makes the copy again from it and checks once more when that passes
//! ([`Verifier::verify_remaking`]). A copy that cannot be made sound again does not stop the
//! start: it goes on from the image's own disk, which has just passed, outside the
//! direct-mapped mode ([`CheckedBoot::OwnDisk`]). A user's disk, which an image of one disk boots, holds the
//! user's data: one that cannot be read is the host's to report, and is never made again.
//!
//! Hashing costs time, so it is paid once: each hash is kept with the identity of the file it
//! was made from (its path, size and modification time) in a cache file of the host's
//! ([`Verifier::new`]), and made again only when that changes. A boot whose files did not
//! change reads the vbmeta images (a few KiB), checks their signatures and `image.json`'s, and
//! looks at the files' metadata.

pub mod avb;
pub mod rsa;

#[cfg(any(test, feature = "test-images"))]
pub mod test_image;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use sha2::{Digest, Sha256};

use crate::direct_mapped_disk::SystemDisk;
use crate::vhdx::ReadAt;
use avb::{Descriptor, Vbmeta};

/// What the account of a boot that failed verification starts with. The session reports it as
/// a failure of the image, not of the computer.
pub const NOT_VERIFIED_PREFIX: &str =
    "Android's image did not pass verified boot, so it was not started: ";

/// The account of a boot that failed verification for `why`.
pub fn not_verified(why: &str) -> String {
    format!("{NOT_VERIFIED_PREFIX}{why}")
}

/// Whether `reason` (a start's error, or a status's last reason) is a failed verification.
pub fn is_not_verified(reason: &str) -> bool {
    reason
        .lines()
        .next()
        .is_some_and(|first| first.contains(NOT_VERIFIED_PREFIX))
}

/// What the account of a boot starts with when the host could not read the image's files to
/// check them, for a reason the host can fix (access denied, a file another program holds) or
/// a file of the host's own that is not there. Nothing of the image was checked or run, so the
/// session reports it as a problem with the computer, not with the image, and an image on
/// trial is not given up for it.
///
/// A file the image brings that is not there, or one whose contents are not what the boot
/// needs (a system disk that is not a disk), is the image's instead: its account is
/// [`crate::start_failure::image_read_error`]'s, which the session counts against the image.
/// The error's kind decides which ([`crate::start_failure::read_error_side`]).
pub const NOT_CHECKED_PREFIX: &str =
    "the host could not read Android's image to check it, so it was not started: ";

/// The account of a boot whose image could not be read to be checked, for `why`.
pub fn not_checked(why: &str) -> String {
    format!("{NOT_CHECKED_PREFIX}{why}")
}

/// Whether `reason` (a start's error, or a status's last reason) is a check that could not
/// read the image.
pub fn is_not_checked(reason: &str) -> bool {
    reason
        .lines()
        .next()
        .is_some_and(|first| first.contains(NOT_CHECKED_PREFIX))
}

/// Why a check did not let the boot go ahead.
#[derive(Debug)]
enum Failure {
    /// What was read is not what DSA's key vouches for.
    NotVerified(String),
    /// The file `path` could not be read: `why` says what was being read, `error` what went
    /// wrong. Whether the image or the host is to blame is decided from `error` and from
    /// whether the image brings the file, where the image's folder is known ([`Verifier::verify`]).
    Unread {
        why: String,
        error: io::Error,
        path: PathBuf,
    },
}

impl Failure {
    fn why(&self) -> &str {
        match self {
            Failure::NotVerified(why) | Failure::Unread { why, .. } => why,
        }
    }

    /// Whether this failure of a boot that attaches the direct-mapped copy `copy` may be the
    /// copy's: anything read did not pass (the vbmeta images and partitions are read from the
    /// copy), or the copy itself is not there or not what it should be. A copy the host may not
    /// open now (access denied, held by another program) is not: making it again does not
    /// mend that.
    fn may_be_the_copys(&self, copy: &Path) -> bool {
        match self {
            Failure::NotVerified(_) => true,
            Failure::Unread { error, path, .. } => {
                path == copy && crate::start_failure::is_content_error(error)
            }
        }
    }
}

impl From<String> for Failure {
    fn from(why: String) -> Failure {
        Failure::NotVerified(why)
    }
}

impl From<&str> for Failure {
    fn from(why: &str) -> Failure {
        Failure::NotVerified(why.to_string())
    }
}

/// The failure of reading `path`, which `why` describes, with `error`.
fn unread(path: &Path, why: String, error: io::Error) -> Failure {
    Failure::Unread {
        why,
        error,
        path: path.to_path_buf(),
    }
}

/// The file beside `image.json` that holds its signature: PKCS #1 v1.5 with SHA-256, by the
/// AVB key that signs the image's vbmeta images.
pub const SIGNATURE_FILE: &str = "image.json.sig";

/// The kernel command line's verified boot words, which the host gives in the boot's
/// bootconfig instead ([`strip_cmdline`]).
const HOST_WORDS: [&str; 3] = [
    "androidboot.verifiedbootstate=",
    "androidboot.vbmeta.",
    "androidboot.veritymode=",
];

/// `cmdline` without the verified boot words an image may carry (images made before the host
/// verified the boot said `orange` and `unlocked` there). Android keeps the first value it reads
/// for each, and reads the command line before the bootconfig, so they would win over the
/// host's.
pub fn strip_cmdline(cmdline: &str) -> String {
    cmdline
        .split_whitespace()
        .filter(|word| !HOST_WORDS.iter().any(|prefix| word.starts_with(prefix)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// DSA's AVB public key, the one key the host trusts an image from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey {
    /// The RSA modulus, big-endian, without leading zeros. The exponent is AVB's, 65537.
    modulus: Vec<u8>,
}

impl TrustedKey {
    /// The key whose modulus `text` gives in hexadecimal, as `openssl rsa -noout -modulus`
    /// prints it (`Modulus=` before it is allowed, white space is ignored).
    pub fn from_modulus_text(text: &str) -> Result<TrustedKey, String> {
        let text = text.trim();
        let text = text.strip_prefix("Modulus=").unwrap_or(text);
        let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let padded = if digits.len() % 2 == 1 {
            format!("0{digits}")
        } else {
            digits
        };
        let modulus = crate::hex::decode(&padded)
            .ok_or("the verified boot key is not a modulus in hexadecimal")?;
        TrustedKey::from_modulus(&modulus)
    }

    /// The key whose modulus is `modulus`, big-endian.
    pub fn from_modulus(modulus: &[u8]) -> Result<TrustedKey, String> {
        let modulus = rsa::trim_be(modulus).to_vec();
        if modulus.len() < 256 || rsa::Modulus::new(&modulus).is_none() {
            return Err("the verified boot key is not an RSA modulus of 2048 bits or more".into());
        }
        Ok(TrustedKey { modulus })
    }

    /// The key an AVB public key blob holds.
    pub fn from_blob(blob: &[u8]) -> Result<TrustedKey, String> {
        TrustedKey::from_modulus(avb::PublicKeyBlob::parse(blob)?.modulus)
    }

    /// Whether the AVB public key blob `blob` is this key.
    pub fn is_blob(&self, blob: &[u8]) -> bool {
        avb::PublicKeyBlob::parse(blob).is_ok_and(|key| rsa::trim_be(key.modulus) == self.modulus)
    }

    /// The key's SHA-256, of its AVB public key blob, in hexadecimal: how logs name it.
    pub fn fingerprint(&self) -> String {
        avb::public_key_blob(&self.modulus)
            .map(|blob| crate::hex::encode(&Sha256::digest(&blob)))
            .unwrap_or_default()
    }

    /// Whether `signature` is this key's signature of `data` (PKCS #1 v1.5, SHA-256).
    pub fn signed(&self, data: &[u8], signature: &[u8]) -> bool {
        rsa::verify(
            &self.modulus,
            signature,
            &rsa::SHA256_DIGEST_INFO,
            &Sha256::digest(data),
        )
    }
}

/// The text of DSA's AVB public key as this build of the host was given it: the
/// `DSA_AVB_PUBLIC_KEY` environment variable while it was compiled, which the release build
/// sets from the project's key. `None` for a build without it.
pub const BUILT_IN_KEY: Option<&str> = option_env!("DSA_AVB_PUBLIC_KEY");

/// DSA's AVB public key built into this host, or why there is none.
pub fn built_in_key() -> Result<TrustedKey, String> {
    match BUILT_IN_KEY.filter(|text| !text.trim().is_empty()) {
        Some(text) => TrustedKey::from_modulus_text(text),
        None => Err("this build of DSA was made without DSA's verified boot key".into()),
    }
}

/// How the boot is reported to the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootState {
    /// Verified with DSA's key, on a device whose key the user cannot change: `green`,
    /// `locked`.
    Verified,
    /// Not verified: `orange`, `unlocked`.
    Unverified,
}

/// What the guest is told of its vbmeta images, as a bootloader tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VbmetaFacts {
    /// `sha256` or `sha512`, the top-level vbmeta's hash.
    pub hash_alg: &'static str,
    /// The size of all vbmeta images together.
    pub size: usize,
    /// Their hash, in the order libavb reads them: the top-level one, then each it chains to.
    pub digest: Vec<u8>,
    /// The SHA-256 of the top-level vbmeta's public key blob.
    pub public_key_digest: Vec<u8>,
    /// The AVB version the images need, at least 1.0.
    pub avb_version: String,
}

/// The outcome of a check that let the boot go ahead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBoot {
    pub state: BootState,
    /// What the vbmeta images say; `None` when they could not be read (an unverified boot).
    pub vbmeta: Option<VbmetaFacts>,
    /// Why the boot is not verified, for an unverified one.
    pub unverified_because: Option<String>,
    /// Whether the boot is unverified only because the image was made before images carried a
    /// signed `image.json`: its vbmeta images are DSA's and passed, but nothing vouches for its
    /// kernel and initrd.
    pub before_signing: bool,
}

impl VerifiedBoot {
    /// The bootconfig lines that tell the guest how it was booted: the state and, when the
    /// vbmeta images were read, their digest, which first-stage init checks the images it reads
    /// against, and KeyMint puts in its attestations.
    pub fn bootconfig(&self) -> String {
        let (state, device) = match self.state {
            BootState::Verified => ("green", "locked"),
            BootState::Unverified => ("orange", "unlocked"),
        };
        let mut lines = vec![
            ("androidboot.verifiedbootstate", state.to_string()),
            ("androidboot.vbmeta.device_state", device.to_string()),
        ];
        if let Some(vbmeta) = &self.vbmeta {
            lines.push(("androidboot.vbmeta.avb_version", vbmeta.avb_version.clone()));
            lines.push(("androidboot.vbmeta.hash_alg", vbmeta.hash_alg.to_string()));
            lines.push(("androidboot.vbmeta.size", vbmeta.size.to_string()));
            lines.push((
                "androidboot.vbmeta.digest",
                crate::hex::encode(&vbmeta.digest),
            ));
            lines.push((
                "androidboot.vbmeta.public_key_digest",
                crate::hex::encode(&vbmeta.public_key_digest),
            ));
        }
        if self.state == BootState::Verified {
            lines.push(("androidboot.veritymode", "enforcing".to_string()));
        }
        lines
            .into_iter()
            .map(|(key, value)| format!("{key} = \"{value}\"\n"))
            .collect()
    }

    /// [`VerifiedBoot::bootconfig`] for a boot of the user data on the disk `data_disk`, with
    /// the line that lets KeyMint keep the keys that data was made with
    /// ([`UNLOCKED_BOOT_KEYS_BOOTCONFIG`]) when this boot may, and the record of this boot
    /// ([`unverified_boot_record`]) kept up to date. Lines for the log go to `say`.
    pub fn bootconfig_for_data(&self, data_disk: &Path, say: &dyn Fn(&str)) -> String {
        let mut text = self.bootconfig();
        match unlocked_boot_keys(self, &unverified_boot_record(data_disk)) {
            Ok(true) => {
                say(
                    "verified boot: KeyMint may upgrade the keys this data was made with while \
                     the images were not yet signed",
                );
                text.push_str(&format!("{UNLOCKED_BOOT_KEYS_BOOTCONFIG} = \"upgrade\"\n"));
            }
            Ok(false) => {}
            Err(why) => say(&format!("verified boot: {why}")),
        }
        text
    }

    /// One line for the log.
    pub fn describe(&self) -> String {
        let digest = self
            .vbmeta
            .as_ref()
            .map(|v| format!(", vbmeta digest {}", crate::hex::encode(&v.digest)))
            .unwrap_or_default();
        match (&self.state, &self.unverified_because) {
            (BootState::Verified, _) => {
                format!("verified boot: the image is DSA's, booting green and locked{digest}")
            }
            (BootState::Unverified, why) => format!(
                "verified boot: booting orange and unlocked, as an unlocked device does, because {}{digest}",
                why.as_deref().unwrap_or("the image could not be verified")
            ),
        }
    }
}

/// The bootconfig key that tells the guest's KeyMint it may open, in this verified boot, the key
/// blobs made while the images were not yet signed, and wrap them again for this boot.
///
/// KeyMint binds every key blob to the boot's root of trust: the verified boot key, whether the
/// device is locked, and the verified boot state. Images made before images carried a signed
/// `image.json` booted `orange` and `unlocked`, which KeyMint reports with an all-zero key, so
/// the first `green` and `locked` boot of that data finds every blob bound to another root of
/// trust, and Android cannot unlock its storage. With this line (value `upgrade`), and only in a
/// verified boot, KeyMint also tries that one other root of trust, and answers
/// KEY_REQUIRES_UPGRADE for a blob it opens so, so Keystore and vold wrap it again for this boot.
///
/// The host gives the line only for data that was never booted unverified for any other reason
/// ([`unverified_boot_record`]): keys made by an image nothing vouched for then stay out of a
/// verified boot's reach, as on a locked phone.
pub const UNLOCKED_BOOT_KEYS_BOOTCONFIG: &str = "androidboot.dsa.keymint.unlocked_boot_keys";

/// The file beside a user's data disk that records that the data was booted unverified for a
/// reason other than an image made before signing. Once it is there, KeyMint is never again
/// told it may upgrade keys made in an unverified boot for that data.
pub fn unverified_boot_record(data_disk: &Path) -> PathBuf {
    let mut name = data_disk
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".unverified-boot");
    data_disk.with_file_name(name)
}

/// Whether the boot `verified` may let KeyMint upgrade the keys made in an unverified boot of the
/// data `record` belongs to ([`unverified_boot_record`]). An unverified boot for any reason but an
/// image made before signing writes the record, and says no; a verified boot says yes unless the
/// record is there. `Err` when the record cannot be read or written, which counts as no.
pub fn unlocked_boot_keys(verified: &VerifiedBoot, record: &Path) -> Result<bool, String> {
    match verified.state {
        BootState::Verified => match std::fs::metadata(record) {
            Ok(_) => Ok(false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(format!(
                "cannot tell whether this data was booted unverified ({}: {e}), so KeyMint \
                 upgrades no key made in an unverified boot",
                record.display()
            )),
        },
        BootState::Unverified if verified.before_signing => Ok(false),
        BootState::Unverified => {
            let why = verified
                .unverified_because
                .as_deref()
                .unwrap_or("the image could not be verified");
            if record.exists() {
                return Ok(false);
            }
            std::fs::write(record, format!("{why}\n")).map_err(|e| {
                format!(
                    "cannot record that this data was booted unverified ({}: {e})",
                    record.display()
                )
            })?;
            Ok(false)
        }
    }
}

/// The host's uncompressed copy of the system disk a direct-mapped boot attaches, and what the
/// boot takes it to be.
#[derive(Debug, Clone, Copy)]
pub struct MappedCopy<'a> {
    pub path: &'a Path,
    pub disk: &'a SystemDisk,
}

/// The files of one boot, as the host hands them to the VM.
#[derive(Debug, Clone, Copy)]
pub struct BootImage<'a> {
    /// The image's folder, with `image.json` and its signature.
    pub image_dir: &'a Path,
    pub kernel: &'a Path,
    pub initrd: Option<&'a Path>,
    /// The system disk the VM attaches: the image's, or a converted copy of it.
    pub system_disk: &'a Path,
    /// In the direct-mapped mode, the copy attached instead of `system_disk`.
    pub mapped_copy: Option<MappedCopy<'a>>,
}

/// What [`Verifier::verify_remaking`] lets boot. An enum, so a start cannot miss that the copy
/// it meant to attach is not to be attached: the direct-mapped mode mounts the copy without
/// dm-verity, so a copy that did not pass must never reach the guest.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckedBoot {
    /// The boot attaches the disks it was checked with: the direct-mapped copy, when it had
    /// one.
    AsGiven(VerifiedBoot),
    /// The direct-mapped copy does not pass and could not be made again (or still does not pass
    /// once it was), while the image's own disk passes. This boot attaches the image's own disk,
    /// outside the direct-mapped mode, and goes ahead as `verified` says. `copy_problem` is the
    /// host's problem with the copy, for the log and the status: it does not stop the start.
    OwnDisk {
        verified: VerifiedBoot,
        copy_problem: String,
    },
}

impl CheckedBoot {
    /// How the boot is reported, whichever disk it attaches.
    pub fn verified(&self) -> &VerifiedBoot {
        match self {
            CheckedBoot::AsGiven(verified) | CheckedBoot::OwnDisk { verified, .. } => verified,
        }
    }
}

/// Hashes kept with the identity of the file each was made from.
struct HashCache {
    path: Option<PathBuf>,
    loaded: bool,
    entries: HashMap<String, String>,
    used: HashSet<String>,
}

impl HashCache {
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        if let Some(path) = &self.path {
            if let Ok(bytes) = std::fs::read(path) {
                if let Ok(map) = serde_json::from_slice::<HashMap<String, String>>(&bytes) {
                    self.entries = map;
                }
            }
        }
    }

    /// The hash kept under `key`, or `make`'s, kept for next time.
    fn get_or(
        &mut self,
        key: String,
        make: impl FnOnce() -> Result<String, Failure>,
    ) -> Result<String, Failure> {
        self.load();
        self.used.insert(key.clone());
        if let Some(hash) = self.entries.get(&key) {
            return Ok(hash.clone());
        }
        let hash = make()?;
        self.entries.insert(key, hash.clone());
        Ok(hash)
    }

    /// Drops every hash made from the file `path`, which was made again: a copy rewritten with
    /// the same size could keep a modification time the file system cannot tell apart.
    fn forget(&mut self, path: &Path) {
        let prefix = format!("{}|", path.display());
        self.entries.retain(|key, _| !key.starts_with(&prefix));
        self.used.retain(|key| !key.starts_with(&prefix));
    }

    /// Keeps the hashes the last check used, and only those, so the file does not grow.
    fn save(&mut self) {
        let used = std::mem::take(&mut self.used);
        self.entries.retain(|key, _| used.contains(key));
        let Some(path) = &self.path else { return };
        if let Some(folder) = path.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        let temporary = path.with_extension("json.new");
        let text = serde_json::to_vec_pretty(&self.entries).expect("a map of strings serialises");
        if std::fs::write(&temporary, text).is_ok() {
            let _ = std::fs::rename(&temporary, path);
        }
    }
}

/// A file's identity, as far as the cache knows it: its path, size and modification time.
fn identity(path: &Path) -> Result<String, Failure> {
    let meta = std::fs::metadata(path)
        .map_err(|e| unread(path, format!("cannot read {}: {e}", path.display()), e))?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Ok(format!("{}|{}|{modified}", path.display(), meta.len()))
}

/// The SHA-256 of the first `len` bytes of `path` (all of it with `None`), in hexadecimal.
fn hash_file(path: &Path, len: Option<u64>) -> Result<String, Failure> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| unread(path, format!("cannot open {}: {e}", path.display()), e))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 4 << 20];
    let mut left = len;
    loop {
        let want = left.map_or(buffer.len(), |l| l.min(buffer.len() as u64) as usize);
        if want == 0 {
            break;
        }
        let read = file
            .read(&mut buffer[..want])
            .map_err(|e| unread(path, format!("cannot read {}: {e}", path.display()), e))?;
        if read == 0 {
            if left.is_some() {
                return Err(format!("{} is shorter than its image says", path.display()).into());
            }
            break;
        }
        hash.update(&buffer[..read]);
        left = left.map(|l| l - read as u64);
    }
    Ok(crate::hex::encode(&hash.finalize()))
}

/// Reads a disk through [`ReadAt`] as a stream, for the partition table reader.
struct Stream<'a> {
    disk: &'a mut dyn ReadAt,
    at: u64,
}

impl Read for Stream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.disk.len();
        let take = (len.saturating_sub(self.at)).min(buf.len() as u64) as usize;
        self.disk.read_exact_at(self.at, &mut buf[..take])?;
        self.at += take as u64;
        Ok(take)
    }
}

impl Seek for Stream<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let to = match pos {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(delta) => self.disk.len().checked_add_signed(delta),
            SeekFrom::Current(delta) => self.at.checked_add_signed(delta),
        };
        self.at = to.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad seek"))?;
        Ok(self.at)
    }
}

/// The system disk the VM attaches, read by partition name.
struct Disk {
    path: PathBuf,
    identity: String,
    reader: Box<dyn ReadAt + Send>,
    partitions: Vec<crate::disk::gpt::Partition>,
}

impl Disk {
    fn open(path: &Path) -> Result<Disk, Failure> {
        let identity = identity(path)?;
        let mut reader = crate::vhdx::open_disk(path).map_err(|e| {
            unread(
                path,
                format!("cannot open the system disk {}: {e}", path.display()),
                e,
            )
        })?;
        let partitions = crate::disk::gpt::partitions(&mut Stream {
            disk: reader.as_mut(),
            at: 0,
        })
        .map_err(|e| {
            unread(
                path,
                format!("cannot read the system disk's partitions: {e}"),
                e,
            )
        })?;
        Ok(Disk {
            path: path.to_path_buf(),
            identity,
            reader,
            partitions,
        })
    }

    /// The partition `name` takes on this disk: with the slot suffix the guest boots (`_a`)
    /// unless `no_slot`, else as it is.
    fn partition(&self, name: &str, no_slot: bool) -> Result<crate::disk::gpt::Partition, String> {
        let slotted = format!("{name}_a");
        let names: Vec<&str> = if no_slot {
            vec![name]
        } else {
            vec![slotted.as_str(), name]
        };
        names
            .iter()
            .find_map(|n| self.partitions.iter().find(|p| p.name == *n))
            .cloned()
            .ok_or_else(|| format!("the system disk has no {name} partition"))
    }

    fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>, Failure> {
        let mut buf = vec![0u8; len];
        self.reader.read_exact_at(offset, &mut buf).map_err(|e| {
            let why = format!("cannot read the system disk {}: {e}", self.path.display());
            unread(&self.path, why, e)
        })?;
        Ok(buf)
    }

    /// The vbmeta image of the partition `name`: at its start for the top-level vbmeta, else
    /// where its footer says, or at its start when it has none, as libavb finds it.
    fn vbmeta(&mut self, name: &str, top_level: bool, no_slot: bool) -> Result<Vbmeta, Failure> {
        let part = self.partition(name, no_slot)?;
        let (offset, size) = if top_level || part.len < avb::FOOTER_SIZE as u64 {
            (0, (avb::VBMETA_MAX_SIZE as u64).min(part.len))
        } else {
            let tail = self.read(
                part.start + part.len - avb::FOOTER_SIZE as u64,
                avb::FOOTER_SIZE,
            )?;
            match avb::footer(&tail) {
                Some((offset, size)) => {
                    if offset.checked_add(size).is_none_or(|end| end > part.len)
                        || size > avb::VBMETA_MAX_SIZE as u64
                    {
                        return Err(format!("{name}'s footer points outside it").into());
                    }
                    (offset, size)
                }
                None => (0, (avb::VBMETA_MAX_SIZE as u64).min(part.len)),
            }
        };
        let data = self.read(part.start + offset, size as usize)?;
        Ok(Vbmeta::parse(&data).map_err(|why| format!("{name}'s vbmeta: {why}"))?)
    }

    /// The hash `algorithm` of `salt` and the first `size` bytes of the partition `name`, kept
    /// in `cache` with the disk's identity.
    fn partition_hash(
        &mut self,
        name: &str,
        no_slot: bool,
        size: u64,
        algorithm: &str,
        salt: &[u8],
        cache: &mut HashCache,
    ) -> Result<String, Failure> {
        let part = self.partition(name, no_slot)?;
        if size > part.len {
            return Err(
                format!("{name}'s image is {size} bytes, more than its partition holds").into(),
            );
        }
        let key = format!(
            "{}#{}@{}+{size}/{algorithm}/{}",
            self.identity,
            part.name,
            part.start,
            crate::hex::encode(salt)
        );
        cache.get_or(key, || {
            let sha512 = match algorithm {
                "sha256" => false,
                "sha512" => true,
                other => {
                    return Err(
                        format!("{name} is hashed with {other}, which AVB does not use").into(),
                    )
                }
            };
            let mut sha256 = Sha256::new();
            let mut sha512_hash = sha2::Sha512::new();
            if sha512 {
                sha512_hash.update(salt);
            } else {
                sha256.update(salt);
            }
            let mut at = 0u64;
            while at < size {
                let take = (size - at).min(4 << 20) as usize;
                let chunk = self.read(part.start + at, take)?;
                if sha512 {
                    sha512_hash.update(&chunk);
                } else {
                    sha256.update(&chunk);
                }
                at += take as u64;
            }
            Ok(if sha512 {
                crate::hex::encode(&sha512_hash.finalize())
            } else {
                crate::hex::encode(&sha256.finalize())
            })
        })
    }
}

/// What the vbmeta images of a disk say, once checked.
struct Chain {
    top: Vbmeta,
    facts: VbmetaFacts,
}

/// Reads the vbmeta images of `disk` and checks each one's signature, the keys of the chain and,
/// with `hashes`, the hash of every partition a hash descriptor covers.
fn read_chain(disk: &mut Disk, hashes: Option<&mut HashCache>) -> Result<Chain, Failure> {
    // libavb reads the top-level vbmeta with the suffix of the slot it boots, and so does the
    // guest's first-stage init (its fstab marks vbmeta `slotselect`): on DSA's disks that is
    // `vbmeta_a`. Only a chain descriptor can name a partition that takes no suffix.
    let top = disk.vbmeta("vbmeta", true, false)?;
    let mut images = vec![top.clone()];
    let mut checks: Vec<Descriptor> = Vec::new();
    for descriptor in top.descriptors().map_err(|why| format!("vbmeta: {why}"))? {
        match descriptor {
            Descriptor::Chain {
                partition,
                public_key,
                flags,
            } => {
                let chained = disk.vbmeta(
                    &partition,
                    false,
                    flags & avb::DESCRIPTOR_DO_NOT_USE_AB != 0,
                )?;
                if chained.public_key() != public_key.as_slice() {
                    return Err(format!(
                        "{partition}'s vbmeta is signed by another key than the one vbmeta names for it"
                    )
                    .into());
                }
                for inner in chained
                    .descriptors()
                    .map_err(|why| format!("{partition}'s vbmeta: {why}"))?
                {
                    match inner {
                        Descriptor::Chain { .. } => {
                            return Err(format!(
                                "{partition}'s vbmeta chains further, which AVB does not allow"
                            )
                            .into())
                        }
                        hash @ Descriptor::Hash { .. } => checks.push(hash),
                        Descriptor::Other(_) => {}
                    }
                }
                images.push(chained);
            }
            hash @ Descriptor::Hash { .. } => checks.push(hash),
            Descriptor::Other(_) => {}
        }
    }
    if let Some(cache) = hashes {
        for check in checks {
            let Descriptor::Hash {
                partition,
                image_size,
                hash_algorithm,
                salt,
                digest,
                flags,
            } = check
            else {
                continue;
            };
            let actual = disk.partition_hash(
                &partition,
                flags & avb::DESCRIPTOR_DO_NOT_USE_AB != 0,
                image_size,
                &hash_algorithm,
                &salt,
                cache,
            )?;
            if actual != crate::hex::encode(&digest) {
                return Err(
                    format!("{partition} does not have the hash its vbmeta records").into(),
                );
            }
        }
    }
    let parts: Vec<&[u8]> = images.iter().map(|image| image.bytes.as_slice()).collect();
    let required = images
        .iter()
        .map(|image| image.required_minor)
        .max()
        .unwrap_or(0);
    let facts = VbmetaFacts {
        hash_alg: top.algorithm.hash_name(),
        size: parts.iter().map(|part| part.len()).sum(),
        digest: top.algorithm.hash(&parts),
        public_key_digest: Sha256::digest(top.public_key()).to_vec(),
        avb_version: format!("{}.{required}", avb::VERSION_MAJOR),
    };
    Ok(Chain { top, facts })
}

/// Checks every boot against DSA's AVB public key ([`TrustedKey`]).
pub struct Verifier {
    key: Result<TrustedKey, String>,
    cache: Mutex<HashCache>,
}

impl Verifier {
    /// A verifier that trusts `key` (or, with an error, no key: every boot is then unverified,
    /// for that reason) and keeps its hashes in the file `cache` (in memory only with `None`).
    /// The cache file must be in a folder only the host can write.
    pub fn new(key: Result<TrustedKey, String>, cache: Option<PathBuf>) -> Verifier {
        Verifier {
            key,
            cache: Mutex::new(HashCache {
                path: cache,
                loaded: false,
                entries: HashMap::new(),
                used: HashSet::new(),
            }),
        }
    }

    /// A verifier that trusts the key built into this host ([`built_in_key`]).
    pub fn built_in(cache: Option<PathBuf>) -> Verifier {
        Verifier::new(built_in_key(), cache)
    }

    /// A line for the log about the key this verifier trusts.
    pub fn describe_key(&self) -> String {
        match &self.key {
            Ok(key) => format!(
                "verified boot: DSA's AVB key (SHA-256 {}) checks every boot",
                key.fingerprint()
            ),
            Err(why) => format!("verified boot: {why}, so every boot is reported unverified"),
        }
    }

    /// Checks `image` before it boots. `Ok` says how the boot is reported; `Err` is the account
    /// of a boot that must not happen: [`not_verified`] when the image is not what DSA's key
    /// vouches for; for a file that could not be read, the image's account
    /// ([`crate::start_failure::image_read_error`]) when the image brings it and it is not
    /// there or its contents are not what the boot needs, else [`not_checked`], the host's.
    ///
    /// A direct-mapped copy of the system disk that the host made, outside the image's folder,
    /// and that does not pass is the host's when the image's own disk passes, and
    /// [`not_checked`]: this call has no way to make it again ([`Verifier::verify_remaking`]
    /// has).
    pub fn verify(&self, image: &BootImage<'_>) -> Result<VerifiedBoot, String> {
        match self.verify_with(image, None)? {
            CheckedBoot::AsGiven(verified) => Ok(verified),
            // Only a check that can make the copy again boots without it; this one cannot.
            CheckedBoot::OwnDisk { copy_problem, .. } => Err(not_checked(&copy_problem)),
        }
    }

    /// [`Verifier::verify`], for a boot whose direct-mapped copy of the system disk the host
    /// can make again with `remake`.
    ///
    /// The copy is a file the host made, so one that does not pass (cut short by a crash or a
    /// full disk, changed since it was checked) says nothing about the image until the image's
    /// own disk is checked. When that does not pass either, the image is to blame, with the
    /// account of its own check, and the copy is not made again. When it passes, `remake` makes
    /// the copy again from the image, and the boot is checked once more, as part of the same
    /// start: the user's Android starts without anything for them to do. A copy that still does
    /// not pass, or cannot be made, is the host's problem, not the image's and not the start's:
    /// the same start goes on from the image's own disk, which has just passed
    /// ([`CheckedBoot::OwnDisk`]), and the image is kept.
    pub fn verify_remaking(
        &self,
        image: &BootImage<'_>,
        remake: &dyn Fn() -> Result<(), String>,
    ) -> Result<CheckedBoot, String> {
        self.verify_with(image, Some(remake))
    }

    fn verify_with(
        &self,
        image: &BootImage<'_>,
        remake: Option<&dyn Fn() -> Result<(), String>>,
    ) -> Result<CheckedBoot, String> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let result = self.decide(image, remake, &mut cache);
        if result.is_ok() {
            cache.save();
        } else {
            cache.used.clear();
        }
        result
    }

    /// Checks `image`, and when its direct-mapped copy is what fails, checks the image's own
    /// disk and makes the copy again once ([`Verifier::verify_remaking`]).
    fn decide(
        &self,
        image: &BootImage<'_>,
        remake: Option<&dyn Fn() -> Result<(), String>>,
        cache: &mut HashCache,
    ) -> Result<CheckedBoot, String> {
        let failure = match self.check(image, cache) {
            Ok(verified) => return Ok(CheckedBoot::AsGiven(verified)),
            Err(failure) => failure,
        };
        let copy = match image.mapped_copy {
            Some(copy)
                if !in_image(image.image_dir, copy.path) && failure.may_be_the_copys(copy.path) =>
            {
                copy
            }
            _ => return Err(account(image, failure)),
        };
        // The copy is the host's: whether the image it is made from passes decides whose the
        // failure is.
        let own = BootImage {
            mapped_copy: None,
            ..*image
        };
        let own_verified = match self.check(&own, cache) {
            Ok(verified) => verified,
            Err(own_failure) => return Err(account(&own, own_failure)),
        };
        let hosts = |what: &str, why: &str| {
            format!(
                "the host's copy of the system disk for the direct-mapped mode, {}, {what}, \
                 while the image's own disk passes: {why}",
                copy.path.display()
            )
        };
        let Some(remake) = remake else {
            return Err(not_checked(&hosts(
                "does not pass and this start cannot make it again",
                failure.why(),
            )));
        };
        // The image's own disk has just passed, so a copy the host cannot make sound again
        // does not stop this start: it goes on from that disk, outside the direct-mapped mode.
        let own_disk = |problem: String| CheckedBoot::OwnDisk {
            verified: own_verified.clone(),
            copy_problem: format!(
                "{problem}; Android starts from the image's own disk, outside the \
                 direct-mapped mode"
            ),
        };
        if let Err(why) = remake() {
            // The copy is not this boot's: its hashes are not kept.
            cache.forget(copy.path);
            return Ok(own_disk(hosts(
                "does not pass and could not be made again from the image",
                &format!("{}; making it again: {why}", failure.why()),
            )));
        }
        // What was kept of the copy before it was made again is not what it holds now.
        cache.forget(copy.path);
        match self.check(image, cache) {
            Ok(verified) => Ok(CheckedBoot::AsGiven(verified)),
            Err(again) => {
                // The copy that still fails is not this boot's: its hashes are not kept.
                cache.forget(copy.path);
                Ok(own_disk(hosts(
                    "still does not pass after it was made again from the image",
                    again.why(),
                )))
            }
        }
    }

    fn check(&self, image: &BootImage<'_>, cache: &mut HashCache) -> Result<VerifiedBoot, Failure> {
        let attached = image
            .mapped_copy
            .map_or(image.system_disk, |copy| copy.path);
        let key = match &self.key {
            Ok(key) => key,
            Err(why) => {
                // Nothing to check against: the vbmeta digest is still given when it can be
                // read, so the guest's own check of its vbmeta images passes. When it cannot,
                // the boot still goes ahead unlocked, and its account says why no digest is
                // given instead of leaving it out silently.
                let (vbmeta, because) =
                    match Disk::open(attached).and_then(|mut disk| read_chain(&mut disk, None)) {
                        Ok(chain) => (Some(chain.facts), why.clone()),
                        Err(unread) => (
                            None,
                            format!("{why}, and no vbmeta digest is given: {}", unread.why()),
                        ),
                    };
                return Ok(VerifiedBoot {
                    state: BootState::Unverified,
                    vbmeta,
                    unverified_because: Some(because),
                    before_signing: false,
                });
            }
        };
        let mut disk = Disk::open(attached)?;
        let chain = read_chain(&mut disk, Some(&mut *cache))?;
        if !key.is_blob(chain.top.public_key()) {
            let other = crate::hex::encode(&chain.facts.public_key_digest);
            return Err(format!(
                "its vbmeta is signed by a key that is not DSA's (key SHA-256 {other})"
            )
            .into());
        }
        if chain.top.flags & (avb::FLAG_HASHTREE_DISABLED | avb::FLAG_VERIFICATION_DISABLED) != 0 {
            return Err("its vbmeta turns verification off, which a locked device refuses".into());
        }
        let manifest_path = image.image_dir.join("image.json");
        let manifest_bytes = std::fs::read(&manifest_path).map_err(|e| {
            let why = format!("cannot read {}: {e}", manifest_path.display());
            unread(&manifest_path, why, e)
        })?;
        let signature_path = image.image_dir.join(SIGNATURE_FILE);
        let signature = match std::fs::read(&signature_path) {
            Ok(signature) => signature,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(VerifiedBoot {
                    state: BootState::Unverified,
                    vbmeta: Some(chain.facts),
                    unverified_because: Some(
                        "the image was made before images carried a signed image.json, so \
                         nothing vouches for its kernel and initrd"
                            .into(),
                    ),
                    before_signing: true,
                });
            }
            Err(e) => {
                let why = format!("cannot read {}: {e}", signature_path.display());
                return Err(unread(&signature_path, why, e));
            }
        };
        if !key.signed(&manifest_bytes, &signature) {
            return Err("its image.json is not signed by DSA's key".into());
        }
        let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| format!("its image.json is not valid: {e}"))?;
        let recorded = |name: &str| -> Option<String> {
            manifest["files"][name]["sha256"]
                .as_str()
                .map(str::to_ascii_lowercase)
        };
        let mut check_file = |what: &str, path: &Path| -> Result<(), Failure> {
            if !in_image(image.image_dir, path) {
                // A file of the host's own installation, not of the image.
                return Ok(());
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let expected = recorded(&name)
                .ok_or_else(|| format!("its {what} {name} is not one image.json records"))?;
            let key = format!("{}#file", identity(path)?);
            let actual = cache.get_or(key, || hash_file(path, None))?;
            if actual != expected {
                return Err(format!(
                    "its {what} {name} does not have the SHA-256 image.json records"
                )
                .into());
            }
            Ok(())
        };
        check_file("kernel", image.kernel)?;
        if let Some(initrd) = image.initrd {
            check_file("initrd", initrd)?;
        }
        if let Some(copy) = image.mapped_copy {
            let signed: Option<SystemDisk> =
                serde_json::from_value(manifest["direct_mapped"]["system_disk"].clone()).ok();
            if signed.as_ref() != Some(copy.disk) {
                return Err(
                    "the direct-mapped system disk it boots is not the one image.json records"
                        .into(),
                );
            }
            let key = format!("{}#first{}", identity(copy.path)?, copy.disk.bytes);
            let actual = cache.get_or(key, || hash_file(copy.path, Some(copy.disk.bytes)))?;
            if !actual.eq_ignore_ascii_case(&copy.disk.sha256) {
                return Err(
                    "the direct-mapped system disk does not have the SHA-256 image.json records"
                        .into(),
                );
            }
        }
        Ok(VerifiedBoot {
            state: BootState::Verified,
            vbmeta: Some(chain.facts),
            unverified_because: None,
            before_signing: false,
        })
    }
}

/// The account of a boot that `failure` keeps from happening: [`not_verified`] when the image
/// is not what DSA's key vouches for; for a file that could not be read, the image's account
/// when the image brings it and it is not there or not what the boot needs
/// ([`crate::start_failure::image_read_error`]), else the host's, [`not_checked`].
///
/// A system disk outside the image's folder is the disk of an image of one disk: the user's
/// own, made by the host and holding the user's data. One that cannot be read says nothing
/// about the image, and the host never makes it again or replaces it, so its account is the
/// host's and says whose disk it is.
fn account(image: &BootImage<'_>, failure: Failure) -> String {
    match failure {
        Failure::NotVerified(why) => not_verified(&why),
        Failure::Unread { why, error, path } => {
            let image_brings = in_image(image.image_dir, &path);
            if let Some(account) =
                crate::start_failure::image_read_error(&why, &error, image_brings)
            {
                return account;
            }
            if !image_brings && path == image.system_disk {
                return not_checked(&format!(
                    "{why}; it is the disk that holds this user's Android data, which the host \
                     never makes again or replaces"
                ));
            }
            not_checked(&why)
        }
    }
}

/// Whether the file `path` is one the image brings: in the image's folder `image_dir`.
fn in_image(image_dir: &Path, path: &Path) -> bool {
    path.parent()
        .is_some_and(|folder| same_folder(folder, image_dir))
}

/// Whether two folders are the same, comparing their canonical paths when both resolve.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}
