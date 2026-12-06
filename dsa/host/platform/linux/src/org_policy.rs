//! The organization's policy for DSA as a Linux computer keeps it: JSON files in
//! [`POLICY_DIR`], which only root can write.
//!
//! Each file holds one JSON object of policy names and values, such as
//! `{"InstallPolicy": "no-sideload", "DeveloperMode": 0}`. The files are read in name order,
//! so a later file wins for a name both set; configuration management can drop in a file of
//! its own beside others. A file, or the folder, that someone other than root owns or can
//! write is left out and the log says so: the policy must not be something a user can write.
//!
//! What each value means is core's ([`dsa_host_core::org_policy`]); this reads the files and
//! hears of a change through inotify on the folder (or on the nearest folder above it while it
//! does not exist yet), so a changed policy takes effect without a restart and nothing reads it
//! on a timer. The watch sleeps in the kernel until something there changes.

use std::path::Path;

use dsa_host_core::org_policy::{OrgPolicy, PolicyValue};

/// Where the organization's policy files are.
pub const POLICY_DIR: &str = "/etc/dsa/policy.d";

/// The folders watched while [`POLICY_DIR`] does not exist, deepest first.
const PARENTS: [&str; 2] = ["/etc/dsa", "/etc"];

/// Whether a file or folder with this owner and mode may hold the organization's policy: owned
/// by root and writable by no one else. `Err` says why not.
pub fn root_only(uid: u32, mode: u32) -> Result<(), String> {
    if uid != 0 {
        return Err(format!("it is owned by uid {uid}, not root"));
    }
    if mode & 0o022 != 0 {
        return Err(format!(
            "its group or other users can write it (mode {:o})",
            mode & 0o7777
        ));
    }
    Ok(())
}

/// The policy values of `files` (name and content), in name order, a later file winning for a
/// name both set. A file that does not read is left out, with why in `problems`.
pub fn values_of(
    mut files: Vec<(String, String)>,
    problems: &mut Vec<String>,
) -> Vec<(String, PolicyValue)> {
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut values = Vec::new();
    for (name, text) in files {
        match OrgPolicy::values_from_json(&text) {
            Ok(found) => values.extend(found),
            Err(why) => problems.push(format!("{name} is left out because {why}")),
        }
    }
    values
}

/// Whether `name` is a policy file: a `.json` file that is not hidden.
pub fn is_policy_file(name: &str) -> bool {
    name.ends_with(".json") && !name.starts_with('.')
}

/// The policy files of the folder.
pub struct PolicyFiles;

impl PolicyFiles {
    fn read_dir(dir: &Path) -> Result<Vec<(String, PolicyValue)>, String> {
        use std::os::unix::fs::MetadataExt;
        let folder = match std::fs::metadata(dir) {
            Ok(folder) => folder,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{} cannot be read: {e}", dir.display())),
        };
        if let Err(why) = root_only(folder.uid(), folder.mode()) {
            eprintln!(
                "organization policy: {} is not used, because {why}",
                dir.display()
            );
            return Ok(Vec::new());
        }
        let entries =
            std::fs::read_dir(dir).map_err(|e| format!("{} cannot be read: {e}", dir.display()))?;
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_policy_file(&name) {
                continue;
            }
            let path = entry.path();
            // The file itself, not a link to a file someone else can write.
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() => meta,
                _ => continue,
            };
            if let Err(why) = root_only(meta.uid(), meta.mode()) {
                eprintln!(
                    "organization policy: {} is not used, because {why}",
                    path.display()
                );
                continue;
            }
            match std::fs::read_to_string(&path) {
                Ok(text) => files.push((name, text)),
                Err(e) => eprintln!(
                    "organization policy: {} cannot be read: {e}",
                    path.display()
                ),
            }
        }
        let mut problems = Vec::new();
        let values = values_of(files, &mut problems);
        for problem in problems {
            eprintln!("organization policy: {problem}");
        }
        Ok(values)
    }
}

impl dsa_host_core::org_policy::PolicySource for PolicyFiles {
    fn read(&self) -> Result<Vec<(String, PolicyValue)>, String> {
        PolicyFiles::read_dir(Path::new(POLICY_DIR))
    }

    fn follow(&self, changed: Box<dyn Fn() + Send + Sync>) -> Result<(), String> {
        std::thread::Builder::new()
            .name("dsa-org-policy".into())
            .stack_size(256 * 1024)
            .spawn(move || watch(changed.as_ref()))
            .map(|_| ())
            .map_err(|e| format!("the policy folder cannot be followed: {e}"))
    }
}

/// The deepest of [`POLICY_DIR`] and its parents that exists now.
fn deepest_existing() -> &'static str {
    std::iter::once(POLICY_DIR)
        .chain(PARENTS)
        .find(|dir| Path::new(dir).is_dir())
        .unwrap_or("/")
}

/// Waits in the kernel for a change in [`POLICY_DIR`], or for it to be made while it does not
/// exist, and calls `changed` each time.
fn watch(changed: &(dyn Fn() + Send + Sync)) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: a new blocking inotify descriptor, which this thread keeps for its life.
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if fd < 0 {
        eprintln!(
            "organization policy: changes cannot be followed: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    let mut buffer = [0u8; 4096];
    loop {
        let target = deepest_existing();
        let in_folder = target == POLICY_DIR;
        let mask = if in_folder {
            libc::IN_CREATE
                | libc::IN_DELETE
                | libc::IN_MOVED_TO
                | libc::IN_MOVED_FROM
                | libc::IN_CLOSE_WRITE
                | libc::IN_ATTRIB
                | libc::IN_DELETE_SELF
                | libc::IN_MOVE_SELF
        } else {
            libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF
        };
        let Ok(path) = CString::new(Path::new(target).as_os_str().as_bytes()) else {
            break;
        };
        // SAFETY: an open inotify descriptor and a NUL-terminated path.
        let wd = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) };
        if wd < 0 {
            eprintln!(
                "organization policy: {target} cannot be followed: {}",
                std::io::Error::last_os_error()
            );
            break;
        }
        // The folder may have appeared, or gone, while the watch was being set up.
        changed();
        'events: loop {
            // SAFETY: an open descriptor and a buffer of its length; the read sleeps until an
            // event arrives.
            let read_len = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
            if read_len < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                // SAFETY: the descriptor opened above, closed once.
                unsafe { libc::close(fd) };
                return;
            }
            let gone = events(&buffer[..read_len as usize])
                .into_iter()
                .any(|(mask, _)| {
                    mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED) != 0
                });
            if in_folder {
                // One read of the folder for every event this wake brought.
                changed();
                if gone {
                    break 'events;
                }
            } else if gone || deepest_existing() != target {
                // A folder nearer the policy appeared, or this one went: watch anew.
                break 'events;
            }
        }
        // SAFETY: a watch added above; removing one the kernel dropped already fails harmlessly.
        unsafe { libc::inotify_rm_watch(fd, wd) };
    }
    // SAFETY: the descriptor opened above, closed once.
    unsafe { libc::close(fd) };
}

/// The mask and the name of each inotify event in `bytes`.
fn events(bytes: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let header = std::mem::size_of::<libc::inotify_event>();
    let mut found = Vec::new();
    let mut at = 0;
    while at + header <= bytes.len() {
        // SAFETY: a whole event header lies at `at`, read unaligned.
        let event: libc::inotify_event =
            unsafe { std::ptr::read_unaligned(bytes[at..].as_ptr().cast()) };
        let start = at + header;
        let end = (start + event.len as usize).min(bytes.len());
        let name: Vec<u8> = bytes[start..end]
            .iter()
            .copied()
            .take_while(|byte| *byte != 0)
            .collect();
        found.push((event.mask, name));
        at = end;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr45_only_root_may_write_the_policy() {
        assert!(root_only(0, 0o100644).is_ok());
        assert!(root_only(0, 0o040755).is_ok());
        assert!(root_only(1000, 0o100644).is_err());
        assert!(root_only(0, 0o100664).is_err());
        assert!(root_only(0, 0o100646).is_err());
    }

    #[test]
    fn fr45_policy_files_are_read_in_name_order_and_a_later_one_wins() {
        let mut problems = Vec::new();
        let values = values_of(
            vec![
                (
                    "20-site.json".into(),
                    r#"{"InstallPolicy": "allowlist"}"#.into(),
                ),
                (
                    "10-base.json".into(),
                    r#"{"InstallPolicy": "no-sideload", "DeveloperMode": 0}"#.into(),
                ),
                ("30-broken.json".into(), "not json".into()),
            ],
            &mut problems,
        );
        let policy = OrgPolicy::from_values(&values);
        assert_eq!(
            policy.install_policy,
            Some(dsa_host_core::install_policy::Mode::Allowlist)
        );
        assert_eq!(policy.developer_mode, Some(false));
        assert_eq!(problems.len(), 1);
        assert!(is_policy_file("10-base.json"));
        assert!(!is_policy_file(".hidden.json"));
        assert!(!is_policy_file("notes.txt"));
    }
}
