//! RSA signature checks for verified boot: PKCS #1 v1.5 signatures with SHA-256 or SHA-512,
//! the scheme AVB signs vbmeta images with and the image build signs `image.json` with.
//!
//! Only the public operation is here: raising a signature to the public exponent 65537 modulo
//! the key's modulus, in Montgomery form as libavb does it (`avb_rsa.c`), on 32-bit limbs.
//! Everything it reads is public (the key, the signature, the signed bytes), so nothing needs
//! to run in constant time. The workspace has no RSA crate, and this is all verified boot
//! needs of one: a few dozen lines that follow libavb, not a general big number library.

/// AVB's public exponent, the only one it supports.
pub const PUBLIC_EXPONENT: [u8; 3] = [0x01, 0x00, 0x01];

/// The DER prefix of a SHA-256 `DigestInfo` (RFC 8017, 9.2 note 1).
pub const SHA256_DIGEST_INFO: [u8; 19] = [
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05,
    0x00, 0x04, 0x20,
];

/// The DER prefix of a SHA-512 `DigestInfo`.
pub const SHA512_DIGEST_INFO: [u8; 19] = [
    0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05,
    0x00, 0x04, 0x40,
];

/// Big-endian bytes as little-endian 32-bit limbs, `limbs` of them (the bytes must fit).
pub(crate) fn limbs_from_be(bytes: &[u8], limbs: usize) -> Vec<u32> {
    let mut out = vec![0u32; limbs];
    for (i, byte) in bytes.iter().rev().enumerate() {
        out[i / 4] |= u32::from(*byte) << (8 * (i % 4));
    }
    out
}

/// Little-endian limbs as `len` big-endian bytes; the higher bytes are dropped.
pub(crate) fn limbs_to_be(limbs: &[u32], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for i in 0..len {
        let limb = limbs.get(i / 4).copied().unwrap_or(0);
        out[len - 1 - i] = (limb >> (8 * (i % 4))) as u8;
    }
    out
}

/// Big-endian bytes without their leading zeros.
pub(crate) fn trim_be(bytes: &[u8]) -> &[u8] {
    let first = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len());
    &bytes[first..]
}

/// Whether `a >= b`, both of the same length.
fn at_least(a: &[u32], b: &[u32]) -> bool {
    for (x, y) in a.iter().rev().zip(b.iter().rev()) {
        if x != y {
            return x > y;
        }
    }
    true
}

/// `a -= b`, both of the same length, `a >= b`.
fn subtract(a: &mut [u32], b: &[u32]) {
    let mut borrow = 0i64;
    for (x, y) in a.iter_mut().zip(b) {
        let d = i64::from(*x) - i64::from(*y) - borrow;
        *x = d as u32;
        borrow = i64::from(d < 0);
    }
}

/// An odd modulus ready for Montgomery multiplication.
pub(crate) struct Modulus {
    n: Vec<u32>,
    /// `-n^-1 mod 2^32`, AVB's `n0inv`.
    n0inv: u32,
    /// `R^2 mod n` with `R = 2^(32 * limbs)`, AVB's `rr` when the key's size is a whole number
    /// of limbs.
    rr: Vec<u32>,
}

impl Modulus {
    /// The modulus whose big-endian bytes are `n`. `None` for an even or tiny one.
    pub(crate) fn new(n: &[u8]) -> Option<Modulus> {
        let n = trim_be(n);
        if n.len() < 2 || n[n.len() - 1] & 1 == 0 {
            return None;
        }
        let k = n.len().div_ceil(4);
        let n = limbs_from_be(n, k);
        // Newton's iteration doubles the correct low bits each step: 1, 2, 4, 8, 16, 32.
        let mut inverse = 1u32;
        for _ in 0..5 {
            inverse = inverse.wrapping_mul(2u32.wrapping_sub(n[0].wrapping_mul(inverse)));
        }
        let n0inv = inverse.wrapping_neg();
        // R^2 mod n by doubling 1 modulo n, 2 * 32 * k times.
        let mut rr = vec![0u32; k];
        rr[0] = 1;
        for _ in 0..64 * k {
            let mut carry = 0u32;
            for limb in rr.iter_mut() {
                let next = *limb >> 31;
                *limb = (*limb << 1) | carry;
                carry = next;
            }
            if carry == 1 || at_least(&rr, &n) {
                subtract(&mut rr, &n);
            }
        }
        Some(Modulus { n, n0inv, rr })
    }

    /// How many limbs a number modulo this has.
    pub(crate) fn limbs(&self) -> usize {
        self.n.len()
    }

    /// AVB's `n0inv`.
    pub(crate) fn n0inv(&self) -> u32 {
        self.n0inv
    }

    /// AVB's `rr` as big-endian bytes of `len`.
    pub(crate) fn rr_be(&self, len: usize) -> Vec<u8> {
        limbs_to_be(&self.rr, len)
    }

    /// `a * b / R mod n` (CIOS), for `a, b < n`.
    fn multiply(&self, a: &[u32], b: &[u32]) -> Vec<u32> {
        let k = self.n.len();
        let mut t = vec![0u32; k + 2];
        for &bi in b.iter().take(k) {
            let mut carry = 0u64;
            for j in 0..k {
                let s = u64::from(t[j]) + u64::from(a[j]) * u64::from(bi) + carry;
                t[j] = s as u32;
                carry = s >> 32;
            }
            let s = u64::from(t[k]) + carry;
            t[k] = s as u32;
            t[k + 1] = (s >> 32) as u32;
            let m = t[0].wrapping_mul(self.n0inv);
            let s = u64::from(t[0]) + u64::from(m) * u64::from(self.n[0]);
            let mut carry = s >> 32;
            for j in 1..k {
                let s = u64::from(t[j]) + u64::from(m) * u64::from(self.n[j]) + carry;
                t[j - 1] = s as u32;
                carry = s >> 32;
            }
            let s = u64::from(t[k]) + carry;
            t[k - 1] = s as u32;
            t[k] = t[k + 1].wrapping_add((s >> 32) as u32);
            t[k + 1] = 0;
        }
        let high = t[k];
        let mut out = t[..k].to_vec();
        if high != 0 || at_least(&out, &self.n) {
            subtract(&mut out, &self.n);
        }
        out
    }

    /// `base ^ exponent mod n`, with `base < n` in limbs and the exponent in big-endian bytes.
    pub(crate) fn pow(&self, base: &[u32], exponent: &[u8]) -> Vec<u32> {
        let k = self.n.len();
        let mut one = vec![0u32; k];
        one[0] = 1;
        let base = self.multiply(base, &self.rr);
        let mut acc = self.multiply(&one, &self.rr);
        for byte in exponent {
            for bit in (0..8).rev() {
                acc = self.multiply(&acc, &acc);
                if (byte >> bit) & 1 == 1 {
                    acc = self.multiply(&acc, &base);
                }
            }
        }
        self.multiply(&acc, &one)
    }

    /// Whether `value` (limbs) is below the modulus.
    pub(crate) fn above(&self, value: &[u32]) -> bool {
        !at_least(value, &self.n)
    }
}

/// The PKCS #1 v1.5 encoding of `digest` for a key of `len` bytes: `00 01 FF.. 00`, the
/// `DigestInfo` prefix and the digest. `None` when the key is too small for it.
pub(crate) fn pkcs1_encoding(len: usize, prefix: &[u8], digest: &[u8]) -> Option<Vec<u8>> {
    let tail = prefix.len() + digest.len();
    if len < tail + 11 {
        return None;
    }
    let mut out = vec![0xffu8; len];
    out[0] = 0;
    out[1] = 1;
    out[len - tail - 1] = 0;
    out[len - tail..len - digest.len()].copy_from_slice(prefix);
    out[len - digest.len()..].copy_from_slice(digest);
    Some(out)
}

/// Whether `signature` is the PKCS #1 v1.5 signature of `digest` (with its `DigestInfo`
/// `prefix`) by the RSA key whose modulus is `modulus`, with exponent 65537. The signature has
/// exactly the modulus's length, as AVB requires.
pub fn verify(modulus: &[u8], signature: &[u8], prefix: &[u8], digest: &[u8]) -> bool {
    let modulus_bytes = trim_be(modulus);
    let Some(key) = Modulus::new(modulus_bytes) else {
        return false;
    };
    let len = modulus_bytes.len();
    if signature.len() != len {
        return false;
    }
    let s = limbs_from_be(signature, key.limbs());
    if !key.above(&s) {
        return false;
    }
    let Some(expected) = pkcs1_encoding(len, prefix, digest) else {
        return false;
    };
    limbs_to_be(&key.pow(&s, &PUBLIC_EXPONENT), len) == expected
}
