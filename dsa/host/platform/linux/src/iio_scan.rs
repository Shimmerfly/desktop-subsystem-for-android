//! An IIO sensor's buffered samples: how a scan element is stored, and where each one sits in
//! a sample, as the kernel lays them out. Plain rules on the files under
//! `/sys/bus/iio/devices`, which anyone may read, tested on every host; the service sets a
//! buffer up ([`crate::sensor_buffers`]) and the user's lender reads it
//! (`devices::iio_buffer`).

use std::fs;
use std::path::{Path, PathBuf};

/// How one scan element is stored in a sample, as its `_type` file says
/// (`[be|le]:[f|s|u]bits/storagebits[Xrepeat]>>shift`, printed by `iio_show_fixed_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanType {
    pub big_endian: bool,
    pub signed: bool,
    pub float: bool,
    /// The bits that carry the value.
    pub bits: u32,
    /// The bytes one value takes in the sample.
    pub storage_bytes: usize,
    /// How many values the element holds (four for a quaternion).
    pub repeat: usize,
    pub shift: u32,
}

impl ScanType {
    /// The bytes the whole element takes, every repeated value counted.
    pub fn length(&self) -> usize {
        self.storage_bytes * self.repeat
    }
}

/// Parses a scan element's `_type`; nothing for a form this module cannot read.
pub fn parse_scan_type(text: &str) -> Option<ScanType> {
    let text = text.trim();
    let (endian, rest) = text.split_once(':')?;
    let big_endian = match endian {
        "be" => true,
        "le" => false,
        _ => return None,
    };
    let mut chars = rest.chars();
    let (signed, float) = match chars.next()? {
        's' => (true, false),
        'u' => (false, false),
        'f' => (true, true),
        _ => return None,
    };
    let rest = chars.as_str();
    let (sizes, shift) = match rest.split_once(">>") {
        Some((sizes, shift)) => (sizes, shift.parse().ok()?),
        None => (rest, 0),
    };
    let (bits, storage) = sizes.split_once('/')?;
    let (storage, repeat) = match storage.split_once('X') {
        Some((storage, repeat)) => (storage, repeat.parse().ok()?),
        None => (storage, 1),
    };
    let bits: u32 = bits.parse().ok()?;
    let storage_bits: usize = storage.parse().ok()?;
    if storage_bits == 0
        || storage_bits % 8 != 0
        || storage_bits > 64
        || bits == 0
        || bits as usize > storage_bits
        || repeat == 0
        || (float && bits != 32 && bits != 64)
    {
        return None;
    }
    Some(ScanType {
        big_endian,
        signed,
        float,
        bits,
        storage_bytes: storage_bits / 8,
        repeat,
        shift,
    })
}

/// One enabled scan element: its name (without `_en`), its position (`_index`) and type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanElement {
    pub name: String,
    pub index: u32,
    pub kind: ScanType,
}

/// Where each enabled element sits in a sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    fields: Vec<(String, usize, ScanType)>,
    /// The bytes of one sample.
    pub sample_bytes: usize,
}

/// The layout of the samples the buffer gives with `elements` enabled, as the kernel's
/// `iio_compute_scan_bytes` lays them out: in index order, each element aligned to its own
/// length (every repeated value counted), and the sample to the longest element.
pub fn layout(mut elements: Vec<ScanElement>) -> Layout {
    elements.sort_by_key(|e| e.index);
    let mut at: usize = 0;
    let mut largest: usize = 1;
    let mut fields = Vec::with_capacity(elements.len());
    for element in elements {
        let length = element.kind.length();
        at = at.next_multiple_of(length);
        fields.push((element.name, at, element.kind));
        at += length;
        largest = largest.max(length);
    }
    Layout {
        fields,
        sample_bytes: at.next_multiple_of(largest),
    }
}

/// One stored value, as its type says, before the channel's offset and scale.
fn decode(bytes: &[u8], kind: &ScanType) -> f64 {
    let mut word = [0u8; 8];
    let n = kind.storage_bytes;
    if kind.big_endian {
        word[8 - n..].copy_from_slice(&bytes[..n]);
    } else {
        word[..n].copy_from_slice(&bytes[..n]);
    }
    let raw = if kind.big_endian {
        u64::from_be_bytes(word)
    } else {
        u64::from_le_bytes(word)
    };
    if kind.float {
        return if kind.bits == 32 {
            f64::from(f32::from_bits((raw >> kind.shift) as u32))
        } else {
            f64::from_bits(raw >> kind.shift)
        };
    }
    let value = raw >> kind.shift;
    let mask = if kind.bits == 64 {
        u64::MAX
    } else {
        (1u64 << kind.bits) - 1
    };
    let value = value & mask;
    if kind.signed && kind.bits < 64 && value & (1u64 << (kind.bits - 1)) != 0 {
        (value | !mask) as i64 as f64
    } else if kind.signed {
        value as i64 as f64
    } else {
        value as f64
    }
}

impl Layout {
    /// The raw values of the element `name` in `sample`: one, or one per repeat.
    pub fn values(&self, sample: &[u8], name: &str) -> Option<Vec<f64>> {
        let (_, at, kind) = self.fields.iter().find(|(n, _, _)| n == name)?;
        let end = at + kind.length();
        if sample.len() < end {
            return None;
        }
        Some(
            (0..kind.repeat)
                .map(|i| decode(&sample[at + i * kind.storage_bytes..], kind))
                .collect(),
        )
    }
}

/// The folder of a device's scan elements: `scan_elements` (the first buffer's, kept for old
/// programs) or `buffer0`. Nothing for a device without a buffer.
pub fn scan_dir(device: &Path) -> Option<PathBuf> {
    ["scan_elements", "buffer0"]
        .iter()
        .map(|name| device.join(name))
        .find(|dir| dir.is_dir())
}

/// Whether the device can buffer the scan element `name`.
pub fn has_scan_element(device: &Path, name: &str) -> bool {
    scan_dir(device).is_some_and(|dir| dir.join(format!("{name}_en")).exists())
}

/// The scan elements `names` of the device, with their positions and types, as anyone may
/// read them. Nothing when one is missing or unreadable.
pub fn scan_elements(device: &Path, names: &[&str]) -> Option<Vec<ScanElement>> {
    let dir = scan_dir(device)?;
    names
        .iter()
        .map(|name| {
            let index = fs::read_to_string(dir.join(format!("{name}_index")))
                .ok()?
                .trim()
                .parse()
                .ok()?;
            let kind =
                parse_scan_type(&fs::read_to_string(dir.join(format!("{name}_type"))).ok()?)?;
            Some(ScanElement {
                name: (*name).to_string(),
                index,
                kind,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(name: &str, index: u32, kind: &str) -> ScanElement {
        ScanElement {
            name: name.into(),
            index,
            kind: parse_scan_type(kind).unwrap(),
        }
    }

    #[test]
    fn fr26_scan_types_read_as_the_kernel_prints_them() {
        assert_eq!(
            parse_scan_type("le:s12/16>>4\n"),
            Some(ScanType {
                big_endian: false,
                signed: true,
                float: false,
                bits: 12,
                storage_bytes: 2,
                repeat: 1,
                shift: 4,
            })
        );
        let quaternion = parse_scan_type("le:s16/32X4>>0").unwrap();
        assert_eq!(quaternion.repeat, 4);
        assert_eq!(quaternion.length(), 16);
        assert!(parse_scan_type("be:u32/32>>0").unwrap().big_endian);
        assert!(parse_scan_type("le:f32/32>>0").unwrap().float);
        // Malformed or impossible types are not guessed at.
        assert_eq!(parse_scan_type("xx:s16/16>>0"), None);
        assert_eq!(parse_scan_type("le:s17/16>>0"), None);
        assert_eq!(parse_scan_type("le:s12/12>>0"), None);
        assert_eq!(parse_scan_type("le:s16/32X0>>0"), None);
    }

    #[test]
    fn fr26_samples_are_laid_out_as_the_kernel_lays_them_out() {
        // The kernel's own example: u16, u32, u32, u64 at 0, 4, 8 and 16.
        let all = layout(vec![
            element("c3", 3, "le:u64/64>>0"),
            element("c0", 0, "le:u16/16>>0"),
            element("c1", 1, "le:u32/32>>0"),
            element("c2", 2, "le:u32/32>>0"),
        ]);
        let at = |l: &Layout, name: &str| l.fields.iter().find(|f| f.0 == name).unwrap().1;
        assert_eq!(
            [
                at(&all, "c0"),
                at(&all, "c1"),
                at(&all, "c2"),
                at(&all, "c3")
            ],
            [0, 4, 8, 16]
        );
        assert_eq!(all.sample_bytes, 24);
        // Channels 0 and 3 only: the u64 at 8.
        let two = layout(vec![
            element("c0", 0, "le:u16/16>>0"),
            element("c3", 3, "le:u64/64>>0"),
        ]);
        assert_eq!(at(&two, "c3"), 8);
        assert_eq!(two.sample_bytes, 16);
        // A repeated element aligns to its whole length.
        let quaternion = layout(vec![
            element("in_accel_x", 0, "le:s16/16>>0"),
            element("in_rot_quaternion", 1, "le:s16/32X4>>0"),
        ]);
        assert_eq!(at(&quaternion, "in_rot_quaternion"), 16);
        assert_eq!(quaternion.sample_bytes, 32);
    }

    #[test]
    fn fr26_stored_values_decode_with_their_sign_shift_and_order() {
        let l = layout(vec![
            element("a", 0, "le:s12/16>>4"),
            element("b", 1, "be:u16/16>>0"),
            element("q", 2, "le:s16/32X4>>0"),
        ]);
        let mut sample = vec![0u8; l.sample_bytes];
        // -3 in 12 bits, shifted left 4: 0xFFD0.
        sample[0..2].copy_from_slice(&0xFFD0u16.to_le_bytes());
        sample[2..4].copy_from_slice(&0x1234u16.to_be_bytes());
        // The quaternion takes 16 bytes, so it is aligned to 16: twelve bytes of padding
        // follow a and b.
        let q = l.fields.iter().find(|f| f.0 == "q").unwrap().1;
        assert_eq!(q, 16);
        for (i, v) in [1i32, -2, 3, -4].iter().enumerate() {
            sample[q + i * 4..q + 4 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        assert_eq!(l.values(&sample, "a"), Some(vec![-3.0]));
        assert_eq!(l.values(&sample, "b"), Some(vec![f64::from(0x1234u16)]));
        assert_eq!(l.values(&sample, "q"), Some(vec![1.0, -2.0, 3.0, -4.0]));
        assert_eq!(l.values(&sample, "missing"), None);
        assert_eq!(l.values(&sample[..3], "b"), None);
    }
}
