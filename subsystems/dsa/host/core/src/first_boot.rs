//! Whether Android has ever opened the data in a user's disk, in one small file beside the
//! disk ([`REPORT_FILE`]).
//!
//! Data that Android has not opened yet may turn out not to open, and until it has, nobody can
//! say that it is good: whoever put it there may still hold what it was made from. So the
//! session writes down how the first starts with it go:
//!
//! ```json
//! {"format": 1, "attempts": 1, "outcome": "opened", "detail": "",
//!  "file_system": "9d1f0c6e5a7b2384", "addons": ["gapps.img"]}
//! ```
//!
//! - `attempts` counts the starts begun with the data. It is on the disk before each of them,
//!   so a start that takes the host down with it has been counted.
//! - `outcome` is `opened` once Android has booted, its user's storage is unlocked and the
//!   agent has read the files of the apps on it, and `failed` once a start showed that Android
//!   cannot use the data, which `detail` says in words. Until one of them is known it is absent.
//! - `file_system` is the ID of the file system Android has the data on (`f_fsid` of `/data`,
//!   sixteen hexadecimal digits). A file system that was made anew in place of one that did not
//!   mount has another ID, so nobody takes an empty one for the data that was there.
//!
//! - `addons` names the add-ons ([`Addon::file_name`]) Android had in every start with the data
//!   so far. It is on the disk before Android runs, and an add-on whose image Android did not
//!   mount is taken out. Android forgets the apps of an add-on, with their data, at the first
//!   start without it, so one that comes back later does not come back here. Absent until a
//!   start came as far as Android.
//!
//! A start that someone stopped before it could tell is no attempt and is taken back. A start
//! the host could not make (its hypervisor is off) says nothing about the data either; it stays
//! counted, without an outcome. Once the data was opened the file never changes again, and
//! nothing asks about it.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::addon_disk::Addon;
use crate::session::StopReason;

/// The file's name, in the folder of the user's disk.
pub const REPORT_FILE: &str = "first-boot.json";

const FORMAT: u32 = 1;

/// How the first starts with a user's data went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Android opened the data and read its apps' files.
    Opened,
    /// Android cannot use the data.
    Failed,
}

/// What the file holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub format: u32,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(default)]
    pub detail: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_system: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addons: Option<Vec<String>>,
}

impl Report {
    fn none() -> Report {
        Report {
            format: FORMAT,
            attempts: 0,
            outcome: None,
            detail: String::new(),
            file_system: String::new(),
            addons: None,
        }
    }
}

struct Now {
    report: Report,
    /// The start under way is counted and has no outcome yet.
    trying: bool,
}

/// Follows a user's starts until Android has opened their data.
pub struct FirstBoot {
    path: PathBuf,
    now: Mutex<Now>,
}

impl FirstBoot {
    /// For the disk in `folder`. A file that is not there or cannot be read says nothing yet.
    pub fn new(folder: &Path) -> FirstBoot {
        let path = folder.join(REPORT_FILE);
        let report = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Report>(&bytes).ok())
            .filter(|report| report.format == FORMAT)
            .unwrap_or_else(Report::none);
        FirstBoot {
            path,
            now: Mutex::new(Now {
                report,
                trying: false,
            }),
        }
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A start begins. It is counted on the disk before this returns.
    pub fn begin(&self) {
        let mut now = self.now();
        if now.report.outcome == Some(Outcome::Opened) {
            return;
        }
        now.report = Report {
            attempts: now.report.attempts.saturating_add(1),
            addons: now.report.addons.take(),
            ..Report::none()
        };
        now.trying = true;
        self.write(&now.report);
    }

    /// Android is about to run with `addons` and no others. It is on the disk before this returns.
    pub fn starts_with(&self, addons: &[Addon]) {
        let mut now = self.now();
        if !now.trying {
            return;
        }
        let given = addons.iter().map(|addon| addon.file_name());
        now.report.addons = Some(match now.report.addons.take() {
            None => given.map(str::to_owned).collect(),
            Some(before) => given
                .filter(|name| before.iter().any(|had| had == name))
                .map(str::to_owned)
                .collect(),
        });
        self.write(&now.report);
    }

    /// Android runs without `addon`, whatever it was given.
    pub fn runs_without(&self, addon: Addon) {
        let mut now = self.now();
        if !now.trying {
            return;
        }
        let Some(addons) = &mut now.report.addons else {
            return;
        };
        let had = addons.len();
        addons.retain(|name| name != addon.file_name());
        if addons.len() != had {
            eprintln!("data: Android did not take {}", addon.what());
            self.write(&now.report);
        }
    }

    /// Whether the start under way has still to show that Android can use the data.
    pub fn asks(&self) -> bool {
        self.now().trying
    }

    /// Android's agent read the files of `apps` apps on the file system `file_system`, or could
    /// not, for `problem`.
    pub fn checked(&self, file_system: u64, apps: u32, problem: &str) {
        let mut now = self.now();
        if !now.trying {
            return;
        }
        now.trying = false;
        now.report.file_system = format!("{file_system:016x}");
        if problem.is_empty() {
            eprintln!("data: Android opened its data and read the files of {apps} apps");
            now.report.outcome = Some(Outcome::Opened);
        } else {
            eprintln!("data: Android cannot use its data: {problem}");
            now.report.outcome = Some(Outcome::Failed);
            now.report.detail = problem.to_string();
        }
        self.write(&now.report);
    }

    /// The start under way ended, for `reason`, before the data was opened.
    pub fn stopped(&self, reason: Option<&StopReason>) {
        let mut now = self.now();
        if !std::mem::take(&mut now.trying) {
            return;
        }
        match reason {
            // Nobody waited for the answer.
            None | Some(StopReason::Requested) => {
                now.report.attempts = now.report.attempts.saturating_sub(1);
            }
            // The guest ran and could not come up.
            Some(
                why @ (StopReason::GuestFailedToStart(_)
                | StopReason::AgentDidNotConnect { .. }
                | StopReason::GuestExited { .. }
                | StopReason::GuestCrashed { .. }),
            ) => {
                now.report.outcome = Some(Outcome::Failed);
                now.report.detail = why.to_string();
            }
            // Something of the host's: the data is no better or worse known.
            Some(why) => now.report.detail = why.to_string(),
        }
        self.write(&now.report);
    }

    /// Puts `report` in place of the file at once: a reader, and a computer that loses power,
    /// has the one before or this one, whole.
    fn write(&self, report: &Report) {
        let new = self.path.with_extension("json.new");
        let written = (|| -> std::io::Result<()> {
            if let Some(folder) = self.path.parent() {
                fs::create_dir_all(folder)?;
            }
            match fs::remove_file(&new) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            // Made anew, so a link someone left in its place is not written through.
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&new)?;
            file.write_all(&serde_json::to_vec(report)?)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&new, &self.path)
        })();
        if let Err(why) = written {
            eprintln!(
                "data: how the first start went could not be written to {}: {why}",
                self.path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let folder =
                std::env::temp_dir().join(format!("dsa-first-boot-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            Folder(folder)
        }

        fn first(&self) -> FirstBoot {
            FirstBoot::new(&self.0)
        }

        fn json(&self) -> serde_json::Value {
            serde_json::from_slice(&fs::read(self.0.join(REPORT_FILE)).unwrap()).unwrap()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn died() -> StopReason {
        StopReason::GuestExited {
            why: "init could not mount /data".into(),
            diagnostics: None,
        }
    }

    #[test]
    fn fr56_a_start_is_counted_before_it_runs_and_opened_only_after_the_files_were_read() {
        let folder = Folder::new("opened");
        let first = folder.first();
        assert!(!first.asks());
        first.begin();
        assert_eq!(
            folder.json(),
            serde_json::json!({"format": 1, "attempts": 1, "detail": ""})
        );
        assert!(first.asks());
        first.checked(0x9d1f_0c6e_5a7b_2384, 12, "");
        assert_eq!(
            folder.json(),
            serde_json::json!({"format": 1, "attempts": 1, "outcome": "opened", "detail": "",
                "file_system": "9d1f0c6e5a7b2384"})
        );
        assert!(!first.asks());
        // From then on nothing changes it, in this service or the next.
        for first in [first, folder.first()] {
            first.begin();
            assert!(!first.asks());
            first.stopped(Some(&died()));
            assert_eq!(folder.json()["outcome"], "opened");
            assert_eq!(folder.json()["attempts"], 1);
        }
        assert!(!folder.0.join("first-boot.json.new").exists());
    }

    #[test]
    fn fr56_starts_that_end_without_a_word_are_counted() {
        let folder = Folder::new("silent");
        for attempt in 1..=3 {
            // The service that began the last one is gone.
            folder.first().begin();
            assert_eq!(folder.json()["attempts"], attempt);
            assert!(folder.json().get("outcome").is_none());
        }
    }

    #[test]
    fn fr56_a_start_that_was_stopped_is_no_attempt() {
        let folder = Folder::new("stopped");
        let first = folder.first();
        for reason in [None, Some(StopReason::Requested)] {
            first.begin();
            first.stopped(reason.as_ref());
            assert_eq!(folder.json()["attempts"], 0);
            assert!(folder.json().get("outcome").is_none());
        }
    }

    #[test]
    fn fr56_a_guest_that_cannot_come_up_with_the_data_has_failed() {
        let folder = Folder::new("failed");
        let first = folder.first();
        first.begin();
        first.stopped(Some(&died()));
        let json = folder.json();
        assert_eq!(json["outcome"], "failed");
        assert!(json["detail"].as_str().unwrap().contains("mount /data"));
        // The user may try again, and that start is judged by itself.
        first.begin();
        let json = folder.json();
        assert_eq!(
            (json["attempts"].as_u64(), json.get("outcome")),
            (Some(2), None)
        );
    }

    #[test]
    fn fr56_an_add_on_missing_from_one_start_is_missing_from_the_report() {
        let folder = Folder::new("addons");
        let first = folder.first();
        first.starts_with(&[Addon::Gapps]);
        assert!(!folder.0.join(REPORT_FILE).exists(), "no start is made");
        first.begin();
        assert!(folder.json().get("addons").is_none());
        first.starts_with(&[Addon::Gapps, Addon::Widevine]);
        assert_eq!(
            folder.json()["addons"],
            serde_json::json!(["gapps.img", "widevine.img"])
        );
        // Android may have scanned its apps by the time the start is stopped.
        first.stopped(None);
        let first = folder.first();
        first.begin();
        first.starts_with(&[Addon::Gapps]);
        first.stopped(Some(&died()));
        first.begin();
        first.starts_with(&Addon::ALL);
        first.runs_without(Addon::ArmTranslation);
        first.checked(7, 3, "");
        assert_eq!(folder.json()["outcome"], "opened");
        assert_eq!(folder.json()["addons"], serde_json::json!(["gapps.img"]));
        // The next start says nothing of this one.
        first.begin();
        first.starts_with(&[]);
        assert_eq!(folder.json()["addons"], serde_json::json!(["gapps.img"]));
    }

    #[test]
    fn fr56_an_image_android_did_not_mount_is_not_reported() {
        let folder = Folder::new("not-mounted");
        let first = folder.first();
        first.begin();
        first.starts_with(&[Addon::Gapps]);
        first.runs_without(Addon::Gapps);
        first.checked(7, 3, "");
        assert_eq!(folder.json()["addons"], serde_json::json!([]));
    }

    #[test]
    fn fr56_files_that_cannot_be_read_are_a_failure() {
        let folder = Folder::new("unreadable");
        let first = folder.first();
        first.begin();
        first.checked(7, 0, "com.example.notes: Input/output error");
        assert_eq!(folder.json()["outcome"], "failed");
        assert_eq!(
            folder.json()["detail"],
            "com.example.notes: Input/output error"
        );
        assert_eq!(folder.json()["file_system"], "0000000000000007");
    }

    #[test]
    fn fr56_a_host_that_cannot_start_a_guest_says_nothing_of_the_data() {
        let folder = Folder::new("host");
        let first = folder.first();
        first.begin();
        first.stopped(Some(&StopReason::HostFailed {
            why: "the hypervisor is off".into(),
            diagnostics: None,
        }));
        let json = folder.json();
        assert_eq!(json["attempts"], 1);
        assert!(json.get("outcome").is_none());
        assert!(json["detail"].as_str().unwrap().contains("hypervisor"));
    }
}
