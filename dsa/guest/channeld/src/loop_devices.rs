//! The guest's loop devices: which file backs each, and whether the kernel reads that file with
//! direct I/O.
//!
//! A file system mounted from a loop device keeps its files' pages in the page cache. When the
//! loop device reads its backing file without direct I/O, the backing file's pages are cached
//! too, so every page is held twice. apexd opens each APEX image with `O_DIRECT`, which turns
//! the loop device's direct I/O on, and fs_mgr asks for it on zram's backing file. The flag is
//! not the whole story: a file system that cannot do direct I/O to a file serves the loop
//! device's direct reads and writes through the page cache all the same. ext4 does that for an
//! encrypted file unless it is mounted with `inlinecrypt`, and the guest's `/data` is encrypted
//! and is not, so zram's backing file there (`/data/per_boot/zram_swap`) is cached whatever its
//! flag says.
//!
//! The daemon logs what it finds once Android has booted ([`summary_line`]); the memory report's
//! page cache walk lists each device with what its backing file holds in the page cache.

/// Where the kernel lists the block devices it made itself, loop devices among them.
pub const SYSFS: &str = "/sys/devices/virtual/block";

/// One loop device in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopDevice {
    /// `loop7`.
    pub name: String,
    /// The backing file's path, without the kernel's ` (deleted)`.
    pub backing_file: String,
    /// The backing file was deleted while the device kept it open: nothing can open it by path.
    pub deleted: bool,
    /// Where in the backing file the device starts, in bytes.
    pub offset: u64,
    /// The kernel's direct I/O flag (`loop/dio`); `None` when it could not be read.
    pub direct_io: Option<bool>,
}

/// The loop device `name` from its sysfs files' contents (`loop/backing_file`, `loop/offset`,
/// `loop/dio`). `None` for a device with no backing file, which is not in use.
pub fn parse(
    name: &str,
    backing_file: &str,
    offset: Option<&str>,
    dio: Option<&str>,
) -> Option<LoopDevice> {
    let backing = backing_file.trim_end_matches('\n');
    if backing.is_empty() {
        return None;
    }
    let (path, deleted) = match backing.strip_suffix(" (deleted)") {
        Some(path) => (path, true),
        None => (backing, false),
    };
    Some(LoopDevice {
        name: name.to_string(),
        backing_file: path.to_string(),
        deleted,
        offset: offset.and_then(|o| o.trim().parse().ok()).unwrap_or(0),
        direct_io: dio.and_then(|d| match d.trim() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        }),
    })
}

/// The mount that holds `path` in `mountinfo`: its mount point, file system type and super
/// options, by the longest mount point that is `path` or a folder above it.
pub fn mount_of<'a>(mountinfo: &'a str, path: &str) -> Option<(String, &'a str, &'a str)> {
    let mut best: Option<(String, &str, &str)> = None;
    for line in mountinfo.lines() {
        let Some((head, tail)) = line.split_once(" - ") else {
            continue;
        };
        let Some(point) = head.split_whitespace().nth(4) else {
            continue;
        };
        let point = unescape(point);
        let mut tail = tail.split_whitespace();
        let (Some(fstype), _, Some(options)) = (tail.next(), tail.next(), tail.next()) else {
            continue;
        };
        let inside = point == "/"
            || path == point
            || path
                .strip_prefix(point.as_str())
                .is_some_and(|rest| rest.starts_with('/'));
        if inside && best.as_ref().is_none_or(|(b, _, _)| point.len() >= b.len()) {
            best = Some((point, fstype, options));
        }
    }
    best
}

/// A mountinfo field as the kernel escapes it (`\040` for a space, `\011`, `\012`, `\134`).
pub fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        // A backslash and three octal digits.
        if bytes[i] == b'\\' && i + 4 <= bytes.len() {
            let code = &bytes[i + 1..i + 4];
            if code.iter().all(|b| (b'0'..=b'7').contains(b)) {
                let value = code.iter().fold(0u32, |v, b| v * 8 + u32::from(b - b'0'));
                if let Ok(value) = u8::try_from(value) {
                    out.push(value);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether a file system mounted with `fstype` and `super_options` gives direct I/O to an
/// encrypted file: ext4 and f2fs do only with `inlinecrypt`, where the block layer decrypts.
pub fn encrypted_direct_io(fstype: &str, super_options: &str) -> bool {
    !matches!(fstype, "ext4" | "f2fs") || super_options.split(',').any(|o| o == "inlinecrypt")
}

/// The line the daemon logs once Android has booted: how many loop devices are in use, then for
/// each folder their backing files are in, how many have direct I/O and which do not, and for a
/// folder on a file system that serves direct I/O to an encrypted file through the page cache,
/// that it does.
pub fn summary_line(devices: &[LoopDevice], mountinfo: &str) -> String {
    if devices.is_empty() {
        return "loop devices: none in use".to_string();
    }
    let mut folders: Vec<(String, Vec<&LoopDevice>)> = Vec::new();
    for device in devices {
        let folder = device
            .backing_file
            .rsplit_once('/')
            .map_or(
                "/",
                |(folder, _)| if folder.is_empty() { "/" } else { folder },
            )
            .to_string();
        match folders.iter_mut().find(|(f, _)| *f == folder) {
            Some((_, list)) => list.push(device),
            None => folders.push((folder, vec![device])),
        }
    }
    folders.sort_by(|a, b| a.0.cmp(&b.0));
    let parts: Vec<String> = folders
        .iter()
        .map(|(folder, list)| {
            let on = list.iter().filter(|d| d.direct_io == Some(true)).count();
            let off: Vec<&str> = list
                .iter()
                .filter(|d| d.direct_io != Some(true))
                .map(|d| d.name.as_str())
                .collect();
            let deleted = list.iter().filter(|d| d.deleted).count();
            let mut part = format!("{folder}: {on} with direct I/O");
            if !off.is_empty() {
                part.push_str(&format!(", {} without ({})", off.len(), off.join(" ")));
            }
            if deleted > 0 {
                part.push_str(&format!(", {deleted} of them deleted while in use"));
            }
            if let Some((point, fstype, options)) = mount_of(mountinfo, folder) {
                if on > 0 && !encrypted_direct_io(fstype, options) {
                    part.push_str(&format!(
                        " (on {point}, {fstype} without inlinecrypt: an encrypted backing file \
                         there is read and written through the page cache whatever the flag says)"
                    ));
                }
            }
            part
        })
        .collect();
    format!(
        "loop devices: {} in use; {}",
        devices.len(),
        parts.join("; ")
    )
}

/// The loop devices in use, from [`SYSFS`].
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn read() -> Vec<LoopDevice> {
    let Ok(entries) = std::fs::read_dir(SYSFS) else {
        return Vec::new();
    };
    let mut devices: Vec<LoopDevice> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("loop") {
                return None;
            }
            let dir = entry.path().join("loop");
            let backing = std::fs::read_to_string(dir.join("backing_file")).ok()?;
            let offset = std::fs::read_to_string(dir.join("offset")).ok();
            let dio = std::fs::read_to_string(dir.join("dio")).ok();
            parse(&name, &backing, offset.as_deref(), dio.as_deref())
        })
        .collect();
    devices.sort_by_key(|d| {
        d.name
            .trim_start_matches("loop")
            .parse::<u32>()
            .unwrap_or(u32::MAX)
    });
    devices
}
