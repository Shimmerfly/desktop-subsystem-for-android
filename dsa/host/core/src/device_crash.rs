//! A device that ended the process running the VM, left out of every start until a new build of
//! DSA is installed.
//!
//! When the process that runs the VM (on Windows, Hyper-V's VM worker) ends by itself while the
//! VM has a device the host emulates, the next start with that device would most likely end the
//! same way, and Android would not run at all. So the platform records the device here, and the
//! starts after go without it, taking the way the device's work went before it. A new build may
//! carry the fix, so the record holds only for the build that wrote it, and the first start of a
//! new build tries the device again. A device that works is never left out: only an end of that
//! process while the device was there writes a record.
//!
//! The record is a small file the platform names. Only a start reads it, and only such an end
//! writes it.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// What is recorded of a device that ended the process running the VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCrash {
    /// The DSA build it happened under: the record holds for that build alone.
    pub build: String,
    /// What the device is, as the log and the status name it.
    pub device: String,
    /// What the platform said about the end.
    pub why: String,
}

impl DeviceCrash {
    /// Keeps the record at `path`, in place of any before it.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        std::fs::write(path, text)
    }

    /// The record at `path` while it holds for `build`. One from another build no longer holds
    /// (a new build tries the device again), so it is removed; one that cannot be read holds
    /// nothing either.
    pub fn holding(path: &Path, build: &str) -> Option<DeviceCrash> {
        let text = std::fs::read_to_string(path).ok()?;
        match serde_json::from_str::<DeviceCrash>(&text) {
            Ok(record) if record.build == build => Some(record),
            _ => {
                let _ = std::fs::remove_file(path);
                None
            }
        }
    }

    /// What the log and the status say while the device is left out.
    pub fn notice(&self) -> String {
        format!(
            "{} is left out of every start of Android until a new build of DSA is installed, \
             since the VM's host process ended while it was there under DSA {} ({})",
            self.device, self.build, self.why
        )
    }
}
