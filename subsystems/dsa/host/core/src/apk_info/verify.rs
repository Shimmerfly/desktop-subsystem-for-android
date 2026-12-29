//! Checking an APK's signature on the host, for one that goes into a system image.
//!
//! Android checks the signature of every APK it installs, but takes the apps of its system
//! partitions as they are: it reads their certificate and does not look whether the signature
//! is good. An APK the host puts among them is therefore checked here, as Android's installer
//! would: the signature of the signed data by the key of the signer's certificate, and the digest
//! in the signed data over the whole file (APK Signature Scheme v2 and v3).
//!
//! RSA with PKCS #1 v1.5 padding and SHA-256 is what `apksigner` signs with for an RSA key of up to
//! 3072 bits, and it is what is read here; an APK signed in any other way is refused with the
//! reason, never taken unchecked. Only public values are worked on, so nothing here has to hide
//! how long it takes.

use std::io::{Read, Seek};

use sha2::{Digest, Sha256};

use super::signing::{der, signing_block, signing_block_pairs, Seq, V2, V3, V31};
use super::zip::Archive;

/// RSASSA-PKCS1-v1_5 with SHA2-256, the content's digests of SHA2-256 over pieces of 1 MiB.
pub(super) const RSA_PKCS1_SHA256: u32 = 0x0103;
/// The size of the pieces the content's digest is made of.
const PIECE: u64 = 1 << 20;
/// The DER of a DigestInfo of SHA-256 up to the digest itself.
const SHA256_INFO: [u8; 19] = [
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05,
    0x00, 0x04, 0x20,
];
/// The object identifier of an RSA key.
const RSA_KEY: [u8; 9] = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];

/// Checks the signature of the APK `reader` holds and returns the certificate it is signed
/// with. The reason says what is wrong: it is not signed, is signed in a way not read here, has more
/// than one signer, or was changed after it was signed.
pub fn verify<R: Read + Seek>(reader: R) -> Result<Vec<u8>, String> {
    let mut archive = Archive::open(reader)?;
    let (block, start) =
        signing_block(&mut archive).ok_or("it has no APK signing block, so it is not signed")?;
    let pairs = signing_block_pairs(&block).ok_or("its signing block is damaged")?;
    let (value, v3) = [(V31, true), (V3, true), (V2, false)]
        .into_iter()
        .find_map(|(id, v3)| {
            pairs
                .iter()
                .find(|(pair, _)| *pair == id)
                .map(|(_, value)| (*value, v3))
        })
        .ok_or("it is not signed with APK Signature Scheme v2 or v3")?;
    let signed = Signed::read(value, v3).ok_or("its signature is damaged")??;
    let (modulus, exponent) =
        rsa_key(signed.certificate).ok_or("its certificate holds no RSA key")?;
    if !signature_is_good(modulus, exponent, signed.signature, signed.data) {
        return Err("its signature is not one of its certificate's key".into());
    }
    if content_digest(&mut archive, start)? != signed.digest {
        return Err("it was changed after it was signed".into());
    }
    Ok(signed.certificate.to_vec())
}

/// What one signer signed, and the signature.
struct Signed<'a> {
    data: &'a [u8],
    digest: &'a [u8],
    certificate: &'a [u8],
    signature: &'a [u8],
}

impl<'a> Signed<'a> {
    /// The one signer of a v2 or v3 scheme value. `None` when the value is cut short.
    fn read(value: &'a [u8], v3: bool) -> Option<Result<Signed<'a>, String>> {
        let mut signers = Seq(Seq(value).next()?);
        let mut signer = Seq(signers.next()?);
        if !signers.0.is_empty() {
            return Some(Err("it has more than one signer".into()));
        }
        let data = signer.next()?;
        if v3 {
            // The lowest and highest Android version the signer is for.
            signer.u32()?;
            signer.u32()?;
        }
        let signature = by_algorithm(signer.next()?);
        let mut parts = Seq(data);
        let digest = by_algorithm(parts.next()?);
        let certificate = Seq(parts.next()?).next()?;
        let (Some(signature), Some(digest)) = (signature, digest) else {
            return Some(Err(
                "it is not signed with RSA and SHA-256, the only signature read here".into(),
            ));
        };
        Some(Ok(Signed {
            data,
            digest,
            certificate,
            signature,
        }))
    }
}

/// The entry for [`RSA_PKCS1_SHA256`] in a list of algorithms, each with its bytes.
fn by_algorithm(list: &[u8]) -> Option<&[u8]> {
    let mut list = Seq(list);
    while let Some(entry) = list.next() {
        let mut entry = Seq(entry);
        if entry.u32() == Some(RSA_PKCS1_SHA256) {
            return entry.next();
        }
    }
    None
}

/// The digest the signed data holds: of every piece of the file's entries, its central directory
/// and its end record, in which the central directory is taken to start where the signing
/// block, which starts at `block_start`, does.
fn content_digest<R: Read + Seek>(
    archive: &mut Archive<R>,
    block_start: u64,
) -> Result<Vec<u8>, String> {
    let (directory, end) = (archive.central_directory_offset, archive.end_record_offset);
    let mut pieces = Vec::new();
    let mut count = 0u32;
    let mut add = |piece: &[u8]| {
        let mut digest = Sha256::new();
        digest.update([0xa5]);
        digest.update((piece.len() as u32).to_le_bytes());
        digest.update(piece);
        pieces.extend_from_slice(&digest.finalize());
        count += 1;
    };
    for (mut at, until) in [(0, block_start), (directory, end)] {
        while at < until {
            let length = PIECE.min(until - at);
            add(&archive.read_raw(at, length as usize)?);
            at += length;
        }
    }
    let mut record = archive.read_raw(end, (archive.length - end) as usize)?;
    let start = u32::try_from(block_start).map_err(|_| "it is larger than 4 GiB")?;
    record
        .get_mut(16..20)
        .ok_or("its end record is cut short")?
        .copy_from_slice(&start.to_le_bytes());
    for piece in record.chunks(PIECE as usize) {
        add(piece);
    }
    let mut digest = Sha256::new();
    digest.update([0x5a]);
    digest.update(count.to_le_bytes());
    digest.update(&pieces);
    Ok(digest.finalize().to_vec())
}

/// The modulus and the exponent of the RSA key in the X.509 `certificate`.
fn rsa_key(certificate: &[u8]) -> Option<(&[u8], &[u8])> {
    let sequence = |data| der(data).filter(|(tag, ..)| *tag == 0x30);
    let (_, certificate, _, _) = sequence(certificate)?;
    let (_, mut fields, _, _) = sequence(certificate)?;
    if let (0xa0, _, _, rest) = der(fields)? {
        // The version, which a certificate of version 1 leaves out.
        fields = rest;
    }
    // The serial number, the signature's algorithm, the issuer, the validity and the subject.
    for _ in 0..5 {
        fields = der(fields)?.3;
    }
    let (_, key, _, _) = sequence(fields)?;
    let (_, algorithm, _, rest) = sequence(key)?;
    if !matches!(der(algorithm)?, (0x06, id, _, _) if id == RSA_KEY) {
        return None;
    }
    let (0x03, bits, _, _) = der(rest)? else {
        return None;
    };
    let (_, numbers, _, _) = sequence(bits.strip_prefix(&[0])?)?;
    let (0x02, modulus, _, rest) = der(numbers)? else {
        return None;
    };
    let (0x02, exponent, _, _) = der(rest)? else {
        return None;
    };
    Some((without_zeros(modulus), without_zeros(exponent)))
}

fn without_zeros(number: &[u8]) -> &[u8] {
    let at = number.iter().position(|byte| *byte != 0);
    &number[at.unwrap_or(number.len())..]
}

/// Whether `signature` is one of `data` by the RSA key `modulus` and `exponent`.
fn signature_is_good(modulus: &[u8], exponent: &[u8], signature: &[u8], data: &[u8]) -> bool {
    // The padding needs 62 bytes; an odd modulus is every RSA key's, and the exponents in use
    // are of a few bytes.
    let usable = (128..=1024).contains(&modulus.len())
        && modulus.last().is_some_and(|byte| byte & 1 == 1)
        && (1..=4).contains(&exponent.len());
    if !usable || signature.len() != modulus.len() {
        return false;
    }
    let Some(message) = power(signature, exponent, modulus) else {
        return false;
    };
    message == padded(&Sha256::digest(data), modulus.len())
}

/// The message an RSA signature of the SHA-256 digest `digest` holds, `length` bytes long.
pub(super) fn padded(digest: &[u8], length: usize) -> Vec<u8> {
    let mut message = vec![0x00, 0x01];
    message.resize(length - SHA256_INFO.len() - digest.len() - 1, 0xff);
    message.push(0x00);
    message.extend_from_slice(&SHA256_INFO);
    message.extend_from_slice(digest);
    message
}

/// `base` to the power `exponent`, modulo the odd `modulus`, all big-endian, as long as `modulus`.
/// `None` when `base` is not below `modulus`.
pub(super) fn power(base: &[u8], exponent: &[u8], modulus: &[u8]) -> Option<Vec<u8>> {
    let length = modulus.len();
    let modulus = limbs(modulus);
    let mut base = limbs(base);
    base.resize(modulus.len().max(base.len()), 0);
    if base.len() != modulus.len() || !below(&base, &modulus) {
        return None;
    }
    // Each number is kept times r, two to the power of the modulus's bits (Montgomery's form), where
    // a product needs no division. One doubled that many times twice is r squared.
    let mut one = vec![0u32; modulus.len()];
    one[0] = 1;
    let mut r_squared = one.clone();
    for _ in 0..64 * modulus.len() {
        let same = r_squared.clone();
        add(&mut r_squared, &same, &modulus);
    }
    let base = times(&base, &r_squared, &modulus);
    let mut result = times(&one, &r_squared, &modulus);
    for byte in exponent {
        for bit in (0..8).rev() {
            result = times(&result, &result, &modulus);
            if byte >> bit & 1 == 1 {
                result = times(&result, &base, &modulus);
            }
        }
    }
    let result = times(&result, &one, &modulus);
    let mut out: Vec<u8> = result.iter().flat_map(|limb| limb.to_le_bytes()).collect();
    out.truncate(length);
    out.reverse();
    Some(out)
}

/// A big-endian number as 32-bit limbs, the lowest first.
fn limbs(number: &[u8]) -> Vec<u32> {
    number
        .rchunks(4)
        .map(|chunk| {
            chunk
                .iter()
                .fold(0, |limb, byte| limb << 8 | u32::from(*byte))
        })
        .collect()
}

/// Whether `a` is below `b`, both of the same length.
fn below(a: &[u32], b: &[u32]) -> bool {
    a.iter().rev().lt(b.iter().rev())
}

/// `a` times `b` divided by r, modulo the odd `modulus`, both below it (Montgomery's product): for
/// each limb of `a`, its product with `b` is added, and then the multiple of `modulus` that clears
/// the lowest limb, which is dropped.
fn times(a: &[u32], b: &[u32], modulus: &[u32]) -> Vec<u32> {
    let count = modulus.len();
    // What the lowest limb times it is minus one; each round doubles the bits that are right.
    let inverse = (0..5).fold(1u32, |inverse, _| {
        inverse.wrapping_mul(2u32.wrapping_sub(modulus[0].wrapping_mul(inverse)))
    });
    let clears = inverse.wrapping_neg();
    let mut sum = vec![0u32; count + 1];
    for limb in a {
        let mut carry = 0u64;
        for (place, factor) in sum.iter_mut().zip(b) {
            carry += u64::from(*place) + u64::from(*limb) * u64::from(*factor);
            *place = carry as u32;
            carry >>= 32;
        }
        let top = u64::from(sum[count]) + carry;
        let multiple = u64::from(sum[0].wrapping_mul(clears));
        let mut carry = (u64::from(sum[0]) + multiple * u64::from(modulus[0])) >> 32;
        for at in 1..count {
            carry += u64::from(sum[at]) + multiple * u64::from(modulus[at]);
            sum[at - 1] = carry as u32;
            carry >>= 32;
        }
        let top = top + carry;
        sum[count - 1] = top as u32;
        sum[count] = (top >> 32) as u32;
    }
    let over = sum.pop().is_some_and(|top| top != 0);
    if over || !below(&sum, modulus) {
        subtract(&mut sum, modulus);
    }
    sum
}

/// Adds `b` to `sum` modulo `modulus`, both below it.
fn add(sum: &mut [u32], b: &[u32], modulus: &[u32]) {
    let mut carry = 0u64;
    for (limb, more) in sum.iter_mut().zip(b) {
        carry += u64::from(*limb) + u64::from(*more);
        *limb = carry as u32;
        carry >>= 32;
    }
    if carry != 0 || !below(sum, modulus) {
        subtract(sum, modulus);
    }
}

/// Takes `modulus` from `sum`, which holds one more of it than it should; what is borrowed past the
/// highest limb is the carry that did not fit.
fn subtract(sum: &mut [u32], modulus: &[u32]) {
    let mut borrow = 0i64;
    for (limb, less) in sum.iter_mut().zip(modulus) {
        borrow += i64::from(*limb) - i64::from(*less);
        *limb = borrow as u32;
        borrow >>= 32;
    }
}

#[cfg(any(test, feature = "conformance"))]
pub mod fixture {
    //! APKs with a good signature, by a key that signs nothing but these tests' files.

    use super::{padded, power, Digest, Sha256, RSA_PKCS1_SHA256, V2};
    use crate::apk_info::fixture::{archive, signing_block};
    use crate::apk_info::zip::Archive;
    use std::io::Cursor;

    /// The test key's certificate ("DSA test release"), DER in hex.
    const CERTIFICATE: &[&str] = &[
        "308202013082016aa003020102020101300d06092a864886f70d01010b0500301b31193017060355",
        "040a0c1044534120746573742072656c656173653020170d3236313232393136313431305a180f32",
        "313236313230353136313431305a301b31193017060355040a0c1044534120746573742072656c65",
        "61736530819f300d06092a864886f70d010101050003818d0030818902818100b346b5ba6a37524f",
        "d78b945d6e526f10025c9b63a21e4f9d72f21717f6b7bc4ea77601f8bbc0edbcbc3e6366c8eee0ee",
        "3cd622732df47f206c1fa385dba175de1df4d37081a8f3eee29dbd8e28d50cfdd63fd0c8d3de3486",
        "c83b7d5a3a94e33a5ca58a71132447a0fd8eff70a87b6b06e5aac8b4fa07a07602915d7cc50c7855",
        "0203010001a3533051301d0603551d0e04160414f33f3b4754323daae8279c5a31233aac5e17c588",
        "301f0603551d23041830168014f33f3b4754323daae8279c5a31233aac5e17c588300f0603551d13",
        "0101ff040530030101ff300d06092a864886f70d01010b0500038181000d7e3a22cf4ce7a65eac47",
        "6e1843d47536d48c35bed36c0878900a1d4735f45682db331ea55a43e1cf59f04419dc003f53d1e2",
        "f8e72f90970954acfdcbd9f7f38b71305bd637bdaa8c306b1746016719c26553f5393959355e234a",
        "0edfbfe9f430f3c1255cebe2e2d25b4393926b6019edb2a6a173addb1959fffe245080bedc",
    ];
    const MODULUS: &[&str] = &[
        "b346b5ba6a37524fd78b945d6e526f10025c9b63a21e4f9d72f21717f6b7bc4ea77601f8bbc0edbc",
        "bc3e6366c8eee0ee3cd622732df47f206c1fa385dba175de1df4d37081a8f3eee29dbd8e28d50cfd",
        "d63fd0c8d3de3486c83b7d5a3a94e33a5ca58a71132447a0fd8eff70a87b6b06e5aac8b4fa07a076",
        "02915d7cc50c7855",
    ];
    const EXPONENT: &[&str] = &[
        "82e56f0cd43ede57b38e935e808da9cfeb99884f7ff057bb235145b1568fa2eb5ef417ce6ff016e5",
        "4620db5d11faf0baa22acb6e83b0501df1344ca610cddc0b7fc46d1653d0337a8efb83d93a573a42",
        "5f777b1b82ebe895d7ba996da6304d7c71e5c10c9a599feb9a8389949c55b3cd1b06e9a23e97bf5a",
        "62289b4c1dd6bac1",
    ];

    fn bytes(hex: &[&str]) -> Vec<u8> {
        let hex = hex.concat();
        (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect()
    }

    /// The certificate [`signed`] signs with.
    pub fn certificate() -> Vec<u8> {
        bytes(CERTIFICATE)
    }

    /// The archive of `entries` signed with the test key, as `apksigner` signs one with scheme v2.
    pub fn signed(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let list = |items: &[Vec<u8>]| -> Vec<u8> {
            items
                .iter()
                .flat_map(|item| [&(item.len() as u32).to_le_bytes()[..], &item[..]].concat())
                .collect()
        };
        let of = |algorithm: u32, data: &[u8]| {
            [
                &algorithm.to_le_bytes()[..],
                &(data.len() as u32).to_le_bytes(),
                data,
            ]
            .concat()
        };
        let mut unsigned = Archive::open(Cursor::new(archive(entries, b""))).unwrap();
        let start = unsigned.central_directory_offset;
        let digest = super::content_digest(&mut unsigned, start).unwrap();
        let data = list(&[
            list(&[of(RSA_PKCS1_SHA256, &digest)]),
            list(&[certificate()]),
            Vec::new(),
        ]);
        let modulus = bytes(MODULUS);
        let message = padded(&Sha256::digest(&data), modulus.len());
        let signature = power(&message, &bytes(EXPONENT), &modulus).unwrap();
        let signer = list(&[data, list(&[of(RSA_PKCS1_SHA256, &signature)]), Vec::new()]);
        let value = list(&[list(&[signer])]);
        archive(entries, &signing_block(&[(V2, &value[..])]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn fr43_an_apk_signed_with_its_certificates_key_is_good() {
        let apk = fixture::signed(&[("AndroidManifest.xml", b"manifest"), ("a.so", b"code")]);
        assert_eq!(verify(Cursor::new(apk)).unwrap(), fixture::certificate());
    }

    #[test]
    fn fr43_an_apk_changed_after_it_was_signed_is_refused() {
        let apk = fixture::signed(&[("AndroidManifest.xml", b"manifest"), ("a.so", b"code")]);
        let at = |what: &[u8]| {
            apk.windows(what.len())
                .position(|window| window == what)
                .unwrap()
        };
        // An entry's content, its name in the central directory, and the signature's own bytes.
        for (place, why) in [
            (at(b"code"), "changed after it was signed"),
            (apk.len() - 24, "changed after it was signed"),
            (at(&fixture::certificate()) + 200, "certificate"),
        ] {
            let mut changed = apk.clone();
            changed[place] ^= 1;
            let error = verify(Cursor::new(changed)).unwrap_err();
            assert!(error.contains(why), "{place}: {error}");
        }
    }

    #[test]
    fn fr43_a_certificate_alone_does_not_make_a_signature() {
        use crate::apk_info::fixture::{archive, signing_block, v2_value};
        let value = v2_value(&fixture::certificate());
        let block = signing_block(&[(V2, &value[..])]);
        let apk = archive(&[("AndroidManifest.xml", b"m")], &block);
        assert!(verify(Cursor::new(apk)).is_err());
        let unsigned = archive(&[("AndroidManifest.xml", b"m")], b"");
        assert!(verify(Cursor::new(unsigned))
            .unwrap_err()
            .contains("not signed"));
    }
}
