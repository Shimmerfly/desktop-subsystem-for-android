//! The structures of Android Verified Boot 2.0 the host reads, laid out as libavb and avbtool
//! write them (`avb_vbmeta_image.h`, `avb_descriptor.h`, `avb_footer.h`): every number
//! big-endian.
//!
//! A vbmeta image is a 256-byte header, an authentication block (the hash of the header and the
//! auxiliary block, and its signature) and an auxiliary block (the public key, its metadata and
//! the descriptors). A partition whose vbmeta is not at its start (boot, init_boot) ends with a
//! 64-byte footer that says where the vbmeta is.

use sha2::{Digest, Sha256, Sha512};

use super::rsa;

/// The size of a vbmeta header.
pub const HEADER_SIZE: usize = 256;
/// The size of a footer.
pub const FOOTER_SIZE: usize = 64;
/// The most a vbmeta image may take, as libavb reads it (`VBMETA_MAX_SIZE`).
pub const VBMETA_MAX_SIZE: usize = 64 * 1024;
/// The vbmeta format's major version libavb reads.
pub const VERSION_MAJOR: u32 = 1;
/// The highest minor version of the format this reader knows (libavb 1.3).
pub const VERSION_MINOR: u32 = 3;

/// The top-level vbmeta's flag that turns dm-verity off.
pub const FLAG_HASHTREE_DISABLED: u32 = 1;
/// The top-level vbmeta's flag that turns verification off.
pub const FLAG_VERIFICATION_DISABLED: u32 = 2;

/// A descriptor flag: the partition's name takes no slot suffix.
pub const DESCRIPTOR_DO_NOT_USE_AB: u32 = 1;

/// How a vbmeta image is signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    None,
    Sha256Rsa(usize),
    Sha512Rsa(usize),
}

impl Algorithm {
    fn from_type(value: u32) -> Option<Algorithm> {
        Some(match value {
            0 => Algorithm::None,
            1 => Algorithm::Sha256Rsa(2048),
            2 => Algorithm::Sha256Rsa(4096),
            3 => Algorithm::Sha256Rsa(8192),
            4 => Algorithm::Sha512Rsa(2048),
            5 => Algorithm::Sha512Rsa(4096),
            6 => Algorithm::Sha512Rsa(8192),
            _ => return None,
        })
    }

    /// The type number avbtool writes for it.
    pub fn type_number(self) -> u32 {
        match self {
            Algorithm::None => 0,
            Algorithm::Sha256Rsa(2048) => 1,
            Algorithm::Sha256Rsa(4096) => 2,
            Algorithm::Sha256Rsa(_) => 3,
            Algorithm::Sha512Rsa(2048) => 4,
            Algorithm::Sha512Rsa(4096) => 5,
            Algorithm::Sha512Rsa(_) => 6,
        }
    }

    /// The name of its hash, as `androidboot.vbmeta.hash_alg` gives it.
    pub fn hash_name(self) -> &'static str {
        match self {
            Algorithm::Sha512Rsa(_) => "sha512",
            _ => "sha256",
        }
    }

    /// Its hash of `data`.
    pub fn hash(self, parts: &[&[u8]]) -> Vec<u8> {
        match self {
            Algorithm::Sha512Rsa(_) => {
                let mut hash = Sha512::new();
                for part in parts {
                    hash.update(part);
                }
                hash.finalize().to_vec()
            }
            _ => {
                let mut hash = Sha256::new();
                for part in parts {
                    hash.update(part);
                }
                hash.finalize().to_vec()
            }
        }
    }

    fn digest_info(self) -> &'static [u8] {
        match self {
            Algorithm::Sha512Rsa(_) => &rsa::SHA512_DIGEST_INFO,
            _ => &rsa::SHA256_DIGEST_INFO,
        }
    }

    fn key_bits(self) -> usize {
        match self {
            Algorithm::None => 0,
            Algorithm::Sha256Rsa(bits) | Algorithm::Sha512Rsa(bits) => bits,
        }
    }
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(data[at..at + 4].try_into().expect("four bytes"))
}

fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(data[at..at + 8].try_into().expect("eight bytes"))
}

/// `[offset, offset + size)` of a block of `len` bytes, when it lies within it.
fn range(offset: u64, size: u64, len: usize) -> Option<std::ops::Range<usize>> {
    let end = offset.checked_add(size)?;
    (end <= len as u64).then_some(offset as usize..end as usize)
}

/// An AVB public key, as a vbmeta image or a chain descriptor carries it: the key's size in
/// bits, `n0inv`, the modulus and `rr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKeyBlob<'a> {
    pub bits: usize,
    pub modulus: &'a [u8],
}

impl<'a> PublicKeyBlob<'a> {
    pub fn parse(blob: &'a [u8]) -> Result<PublicKeyBlob<'a>, String> {
        if blob.len() < 8 {
            return Err("its public key is too short to be one".into());
        }
        let bits = u32_at(blob, 0) as usize;
        let len = bits / 8;
        if bits == 0 || bits % 32 != 0 || blob.len() != 8 + 2 * len {
            return Err(format!(
                "its public key is not an AVB key ({} bytes for a {bits}-bit key)",
                blob.len()
            ));
        }
        Ok(PublicKeyBlob {
            bits,
            modulus: &blob[8..8 + len],
        })
    }
}

/// The AVB public key blob of the RSA key whose modulus is `modulus` (big-endian), as avbtool's
/// `extract_public_key` writes it.
pub fn public_key_blob(modulus: &[u8]) -> Option<Vec<u8>> {
    let modulus = rsa::trim_be(modulus);
    let key = rsa::Modulus::new(modulus)?;
    let len = key.limbs() * 4;
    let mut out = Vec::with_capacity(8 + 2 * len);
    out.extend_from_slice(&((len * 8) as u32).to_be_bytes());
    out.extend_from_slice(&key.n0inv().to_be_bytes());
    out.extend_from_slice(&vec![0u8; len - modulus.len()]);
    out.extend_from_slice(modulus);
    out.extend_from_slice(&key.rr_be(len));
    Some(out)
}

/// A vbmeta image whose header and blocks were checked to lie within it, and whose signature
/// was checked against the key it carries.
#[derive(Debug, Clone)]
pub struct Vbmeta {
    /// The image itself: the header and both blocks, nothing after them.
    pub bytes: Vec<u8>,
    pub algorithm: Algorithm,
    pub required_minor: u32,
    pub flags: u32,
    pub(crate) public_key: std::ops::Range<usize>,
    descriptors: std::ops::Range<usize>,
}

impl Vbmeta {
    /// Reads the vbmeta image at the start of `data` and checks its signature against the
    /// public key it carries, as `avb_vbmeta_image_verify` does. Whose key that is, is for the
    /// caller to decide.
    pub fn parse(data: &[u8]) -> Result<Vbmeta, String> {
        if data.len() < HEADER_SIZE || &data[0..4] != b"AVB0" {
            return Err("it has no vbmeta header".into());
        }
        let major = u32_at(data, 4);
        let minor = u32_at(data, 8);
        if major != VERSION_MAJOR || minor > VERSION_MINOR {
            return Err(format!(
                "it needs AVB {major}.{minor}, and the host reads {VERSION_MAJOR}.{VERSION_MINOR}"
            ));
        }
        let auth_size = u64_at(data, 12);
        let aux_size = u64_at(data, 20);
        if auth_size % 64 != 0 || aux_size % 64 != 0 {
            return Err("its blocks are not a whole number of 64 bytes".into());
        }
        let total = (HEADER_SIZE as u64)
            .checked_add(auth_size)
            .and_then(|t| t.checked_add(aux_size))
            .filter(|t| *t <= data.len() as u64)
            .ok_or("its blocks run past its end")? as usize;
        let algorithm = Algorithm::from_type(u32_at(data, 28))
            .ok_or_else(|| format!("its algorithm {} is unknown", u32_at(data, 28)))?;
        let auth = HEADER_SIZE..HEADER_SIZE + auth_size as usize;
        let aux = auth.end..total;
        let within = |offset_at: usize, size_at: usize, block: &std::ops::Range<usize>| {
            range(u64_at(data, offset_at), u64_at(data, size_at), block.len())
                .map(|r| block.start + r.start..block.start + r.end)
                .ok_or("a part of it lies outside its block")
        };
        let hash = within(32, 40, &auth)?;
        let signature = within(48, 56, &auth)?;
        let public_key = within(64, 72, &aux)?;
        within(80, 88, &aux)?;
        let descriptors = within(96, 104, &aux)?;
        if algorithm == Algorithm::None {
            return Err("it is not signed".into());
        }
        let computed = algorithm.hash(&[&data[..HEADER_SIZE], &data[aux.clone()]]);
        if data[hash] != computed[..] {
            return Err("its hash does not match its contents".into());
        }
        let key = PublicKeyBlob::parse(&data[public_key.clone()])?;
        if key.bits != algorithm.key_bits() {
            return Err(format!(
                "its {}-bit key does not fit its algorithm",
                key.bits
            ));
        }
        if !rsa::verify(
            key.modulus,
            &data[signature],
            algorithm.digest_info(),
            &computed,
        ) {
            return Err("its signature does not verify".into());
        }
        Ok(Vbmeta {
            bytes: data[..total].to_vec(),
            algorithm,
            required_minor: minor,
            flags: u32_at(data, 120),
            public_key,
            descriptors,
        })
    }

    /// The public key blob it carries and was signed with.
    pub fn public_key(&self) -> &[u8] {
        &self.bytes[self.public_key.clone()]
    }

    /// Its descriptors, in order.
    pub fn descriptors(&self) -> Result<Vec<Descriptor>, String> {
        let data = &self.bytes[self.descriptors.clone()];
        let mut found = Vec::new();
        let mut at = 0usize;
        while at < data.len() {
            if data.len() - at < 16 {
                return Err("a descriptor is cut short".into());
            }
            let tag = u64_at(data, at);
            let following = u64_at(data, at + 8);
            if following % 8 != 0 {
                return Err("a descriptor is not a whole number of 8 bytes".into());
            }
            let body = range((at + 16) as u64, following, data.len())
                .ok_or("a descriptor runs past the descriptors")?;
            found.push(Descriptor::parse(tag, &data[body.clone()])?);
            at = body.end;
        }
        Ok(found)
    }
}

/// What a vbmeta image says of another partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Descriptor {
    /// The hash of a whole partition's image.
    Hash {
        partition: String,
        image_size: u64,
        hash_algorithm: String,
        salt: Vec<u8>,
        digest: Vec<u8>,
        flags: u32,
    },
    /// A partition with a vbmeta image of its own, signed by `public_key`.
    Chain {
        partition: String,
        public_key: Vec<u8>,
        flags: u32,
    },
    /// A hashtree (dm-verity), a property or a kernel command line: the guest's to apply.
    Other(u64),
}

impl Descriptor {
    fn parse(tag: u64, body: &[u8]) -> Result<Descriptor, String> {
        let text = |bytes: &[u8]| {
            std::str::from_utf8(bytes)
                .map(str::to_string)
                .map_err(|_| "a descriptor's partition name is not text".to_string())
        };
        match tag {
            2 => {
                // image_size, hash_algorithm[32], partition_name_len, salt_len, digest_len,
                // flags, reserved[60].
                const FIXED: usize = 8 + 32 + 16 + 60;
                if body.len() < FIXED {
                    return Err("a hash descriptor is cut short".into());
                }
                let image_size = u64_at(body, 0);
                let algorithm = &body[8..40];
                let name_len = u32_at(body, 40) as usize;
                let salt_len = u32_at(body, 44) as usize;
                let digest_len = u32_at(body, 48) as usize;
                let flags = u32_at(body, 52);
                let end = FIXED
                    .checked_add(name_len)
                    .and_then(|e| e.checked_add(salt_len))
                    .and_then(|e| e.checked_add(digest_len))
                    .filter(|e| *e <= body.len())
                    .ok_or("a hash descriptor runs past its end")?;
                let name = FIXED..FIXED + name_len;
                let salt = name.end..name.end + salt_len;
                let digest = salt.end..end;
                let algorithm_end = algorithm.iter().position(|b| *b == 0).unwrap_or(32);
                Ok(Descriptor::Hash {
                    partition: text(&body[name])?,
                    image_size,
                    hash_algorithm: text(&algorithm[..algorithm_end])?,
                    salt: body[salt].to_vec(),
                    digest: body[digest].to_vec(),
                    flags,
                })
            }
            4 => {
                // rollback_index_location, partition_name_len, public_key_len, flags,
                // reserved[60].
                const FIXED: usize = 16 + 60;
                if body.len() < FIXED {
                    return Err("a chain descriptor is cut short".into());
                }
                let name_len = u32_at(body, 4) as usize;
                let key_len = u32_at(body, 8) as usize;
                let flags = u32_at(body, 12);
                let end = FIXED
                    .checked_add(name_len)
                    .and_then(|e| e.checked_add(key_len))
                    .filter(|e| *e <= body.len())
                    .ok_or("a chain descriptor runs past its end")?;
                let name = FIXED..FIXED + name_len;
                Ok(Descriptor::Chain {
                    partition: text(&body[name.clone()])?,
                    public_key: body[name.end..end].to_vec(),
                    flags,
                })
            }
            other => Ok(Descriptor::Other(other)),
        }
    }
}

/// Where a partition's vbmeta image is, from the footer at the end of `tail` (the last
/// [`FOOTER_SIZE`] bytes of the partition): `(offset, size)`, or `None` when it has none.
pub fn footer(tail: &[u8]) -> Option<(u64, u64)> {
    if tail.len() != FOOTER_SIZE || &tail[0..4] != b"AVBf" || u32_at(tail, 4) != 1 {
        return None;
    }
    Some((u64_at(tail, 20), u64_at(tail, 28)))
}
