//! Android images side by side on disk.
//!
//! ```text
//! <root>/state.json           which image is current, which came before, which failed
//! <root>/images/<version>/    one folder per image, holding its files
//! <root>/images/.staging-*/   a download in progress
//! ```
//!
//! A new image is downloaded into a staging folder and every file checked against its
//! size and SHA-256 before the folder takes the image's name. Only then does the state
//! name it current, on trial, with the image before it kept as previous. The state file is
//! replaced atomically (written beside, then renamed), so a crash leaves either the old
//! state or the new one.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use dsx_api::update::download::{download_checked, DownloadFailure, Expected};
use serde::{Deserialize, Serialize};

use super::manifest::{is_plain_name, ImageEntry, Manifest};
use super::policy::{check_for, InstalledImage};
use super::versions::{self, Channel, ChooseError, VersionReport};
use super::UpdateError;
use crate::direct_mapped_disk::MissingRoom;

pub use dsx_api::update::download::{Fetch, FileFetch};

/// The file beside `state.json` that records which control protocol each image's Android
/// talked to a host with ([`ImageStore::record_schema`]).
pub const SCHEMAS_FILE: &str = "schemas.json";

/// What the store records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub current: InstalledImage,
    /// The image before `current`, kept until `current` has booted.
    #[serde(default)]
    pub previous: Option<InstalledImage>,
    /// Set while `current` has not yet booted here.
    #[serde(default)]
    pub on_trial: bool,
    /// Versions that failed to boot here and are not tried again by the same build.
    #[serde(default)]
    pub failed: Vec<String>,
    /// Why each version in `failed` did not start, when that was recorded: the first line of
    /// the trial's reason. Left out of the file while empty, so a store without failures reads
    /// the same to a build from before it was kept.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub failed_reasons: BTreeMap<String, String>,
    /// The DSA build that saw them fail. A failure can be the host's fault rather than the
    /// image's, so a new build of the host tries those images again.
    #[serde(default)]
    pub failed_build: Option<String>,
    /// Which images this computer takes: the newest major, or one the user chose.
    #[serde(default)]
    pub channel: Channel,
    /// Set once the user agreed to erase their data to move to an older major; cleared when
    /// that image is staged.
    #[serde(default)]
    pub older_allowed: bool,
    /// The supported majors the last release list named. Empty until one was read; then this
    /// build's own list stands in.
    #[serde(default)]
    pub supported_majors: Vec<u32>,
    /// The Android major an installer fixed this computer to, once it was applied: a preset
    /// installer (such as `a16`) names one, and the service applies it only once, so a later
    /// choice of the user stands. While the channel is still that major, it is fixed: it takes
    /// updates within that major and never moves to a newer one on its own.
    #[serde(default)]
    pub preset_major: Option<u32>,
    /// Set once Android did not finish starting from the image on trial while there was no
    /// image this host could go back to ([`ImageStore::fail_trial`]). The image stays current,
    /// since nothing else here can run, but a newer image may now replace it. Left out of the
    /// file while unset, so the state reads the same to a build from before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial_failed: Option<FailedTrial>,
}

/// A trial that ended with Android not starting and no image to go back to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailedTrial {
    /// The image on trial that did not start.
    pub version: String,
    /// Why it did not start: the first line of the trial's reason.
    pub reason: String,
}

impl State {
    /// Why the image on trial did not start, once its trial failed with no image to go back
    /// to. `None` while it is not on trial, or has not failed yet (it is still booting, or
    /// nobody has started Android from it since it was put in place).
    pub fn failed_trial(&self) -> Option<&str> {
        self.trial_failed
            .as_ref()
            .filter(|failed| self.on_trial && failed.version == self.current.version)
            .map(|failed| failed.reason.as_str())
    }

    /// Whether a new image has to wait for the image on trial: it may still start, and a trial
    /// that would succeed is not thrown away. One that has failed does not hold anything.
    pub fn trial_holds_updates(&self) -> bool {
        self.on_trial && self.failed_trial().is_none()
    }

    /// Records that `version` failed to start here, for `reason` (its first line) when one is
    /// known, as seen by the DSA build `build`.
    fn record_failure(&mut self, version: &str, reason: Option<&str>, build: Option<String>) {
        if !self.failed.iter().any(|failed| failed == version) {
            self.failed.push(version.to_string());
        }
        match reason.and_then(first_line) {
            Some(line) => {
                self.failed_reasons
                    .insert(version.to_string(), line.to_string());
            }
            None => {
                self.failed_reasons.remove(version);
            }
        }
        self.failed_build = build;
    }
    /// The major this computer is fixed to: the installer's preset, while the channel is still
    /// on it.
    pub fn pinned_major(&self) -> Option<u32> {
        self.preset_major
            .filter(|major| self.channel == Channel::Major(*major))
    }

    /// Forgets the failures of the images of Android `major`, so they are downloaded and tried
    /// again. Returns the versions forgotten.
    fn forget_failures_of(&mut self, major: u32) -> Vec<String> {
        let (forgotten, kept): (Vec<String>, Vec<String>) = std::mem::take(&mut self.failed)
            .into_iter()
            .partition(|version| versions::major_of_version(version) == Some(major));
        self.failed = kept;
        let failed = &self.failed;
        self.failed_reasons
            .retain(|version, _| failed.contains(version));
        if self.failed.is_empty() {
            self.failed_build = None;
        }
        forgotten
    }
}

/// The first line of `text` that is not blank, trimmed.
fn first_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

/// The news for a computer fixed to Android `major` once that major lost support.
pub(crate) fn pinned_unsupported(major: u32) -> String {
    format!(
        "Android {major} is no longer supported and this installation is fixed to it, so it \
         gets no more Android updates; choose a newer Android in the settings app to move up, \
         keeping apps and their data"
    )
}

/// The major `state`'s channel leads to: the fixed major while it is fixed, even once it lost
/// support, else [`versions::target_major`].
fn target_of(state: &State, supported: &[u32]) -> Option<u32> {
    state
        .pinned_major()
        .or_else(|| versions::target_major(state.channel, supported))
}

/// The supported majors `state` records, or this build's own while it records none.
fn supported_of(state: &State) -> Vec<u32> {
    if state.supported_majors.is_empty() {
        versions::supported_majors()
    } else {
        state.supported_majors.clone()
    }
}

/// The image the folder `dir` holds, as its `image.json` names it, when that names the folder's
/// own version (`name`).
fn described_image(dir: &Path, name: &str) -> Option<InstalledImage> {
    let text = fs::read(dir.join("image.json")).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&text).ok()?;
    let image = InstalledImage {
        version: value["version"].as_str()?.to_string(),
        android_major: u32::try_from(value["android_major"].as_u64()?).ok()?,
        build: value["build"].as_u64()?,
    };
    (image.version == name).then_some(image)
}

/// What [`ImageStore::recover`] found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery {
    /// The current image has its files.
    Usable,
    /// The current image was broken, and `current` replaced it.
    Moved {
        broken: InstalledImage,
        current: InstalledImage,
    },
    /// The current image is one DSA 1.0 to 1.2 ran in a VM, and there is no other here yet.
    ForAVm { image: InstalledImage },
    /// The current image is broken and no other image is usable or named.
    NothingBetter { broken: InstalledImage },
}

/// Every VHDX file starts with this signature.
const VHDX_SIGNATURE: &[u8] = b"vhdxfile";

fn is_vhdx(path: &Path) -> bool {
    let mut head = [0u8; 8];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut head))
        .is_ok_and(|()| head == VHDX_SIGNATURE)
}

/// The guest architecture this host runs, as an image's `image.json` names it in `arch`:
/// `x86_64` on an x86_64 host, `arm64` on an ARM64 host. Android's code runs on
/// the host's processor, so the two are the same.
pub fn guest_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    }
}

/// Whether an image's `image.json`, `manifest`, says the image was made for a VM, as those of DSA
/// 1.0 to 1.2 were: it holds the VM's own kernel, and names no mount table for a start on the
/// kernel process.
fn made_for_a_vm(manifest: &serde_json::Value) -> bool {
    manifest["files"]
        .as_object()
        .is_some_and(|files| files.contains_key("bzImage") || files.contains_key("Image"))
        && manifest["direct_mapped"]
            .get("hosted_fstab_suffix")
            .is_none()
}

/// Whether the image folder `dir` holds an image of DSA 1.0 to 1.2, which ran Android in a VM.
/// This DSA cannot start one.
pub fn image_is_for_a_vm(dir: &Path) -> bool {
    fs::read(dir.join("image.json"))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .is_some_and(|manifest| made_for_a_vm(&manifest))
}

/// Whether the image folder `dir` holds files Android can boot from. An image with an
/// `image.json` has every file it names, at the size it names, and its disks are VHDX files (a
/// system disk of which the host keeps only the uncompressed one is there with that,
/// [`crate::direct_mapped_disk::is_elsewhere`]);
/// when it names its `arch`, that is the host's ([`guest_arch`]). An image from before
/// images named their architecture is taken as it is: each architecture reads its own
/// image list, so it only ever downloaded images of its own architecture.
/// An older image without an `image.json` has at least one disk, and every disk in it is a
/// VHDX file. An image made for a VM ([`image_is_for_a_vm`]) is not one this DSA boots.
pub fn image_is_usable(dir: &Path) -> bool {
    let is_disk = |name: &str| name.to_ascii_lowercase().ends_with(".vhdx");
    match fs::read(dir.join("image.json")) {
        Ok(text) => {
            let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&text) else {
                return false;
            };
            let Some(files) = manifest["files"].as_object() else {
                return false;
            };
            if made_for_a_vm(&manifest) {
                return false;
            }
            if manifest
                .get("arch")
                .is_some_and(|arch| arch.as_str() != Some(guest_arch()))
            {
                return false;
            }
            !files.is_empty()
                && files.iter().all(|(name, entry)| {
                    let path = dir.join(name);
                    let Ok(meta) = fs::metadata(&path) else {
                        return is_plain_name(name)
                            && crate::direct_mapped_disk::is_elsewhere(dir, name);
                    };
                    is_plain_name(name)
                        && meta.is_file()
                        && entry["size"].as_u64().is_none_or(|size| size == meta.len())
                        && (!is_disk(name) || is_vhdx(&path))
                })
        }
        Err(_) => {
            let Ok(entries) = fs::read_dir(dir) else {
                return false;
            };
            let disks: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| is_disk(&path.file_name().unwrap_or_default().to_string_lossy()))
                .collect();
            !disks.is_empty() && disks.iter().all(|disk| is_vhdx(disk))
        }
    }
}

pub struct ImageStore {
    root: PathBuf,
    /// The DSA build using the store, recorded with each failure.
    build: Option<String>,
    /// A folder of images an installer put outside the store (`<installed>/<version>/`),
    /// which the store reads but never writes ([`ImageStore::reading_installed_images`]).
    installed: Option<PathBuf>,
    /// The version of the image the package installed last brought with this DSA
    /// ([`ImageStore::knowing_package_image`]).
    package_image: Option<String>,
    /// Who follows the Android version ([`ImageStore::follow_installed_android`]).
    follower: Mutex<Option<VersionFollower>>,
    /// Rung each time the store's state was written ([`ImageStore::ring_on_change`]).
    changed: Arc<crate::queue::Bells>,
    /// Hears what other programs write there ([`ImageStore::hearing_other_programs`]).
    others: Option<dsx_files::folder_watch::FolderWatch>,
    /// What a downloaded image needs done before it is the current one
    /// ([`ImageStore::before_current`]).
    before_current: OnceLock<BeforeCurrent>,
    /// The current image that was given up because its files were damaged, and why
    /// ([`ImageStore::lose`]).
    lost: Mutex<Option<(String, String)>>,
    /// What knows which images have the copy a start needs ([`ImageStore::start_with`]).
    copies: Mutex<Option<Weak<dyn StartCopies>>>,
}

/// Knows which images have the copy of their system disk that a start boots, and makes them.
pub trait StartCopies: Send + Sync {
    /// Whether the copy of the image `version` in `dir` is made.
    fn is_there(&self, version: &str, dir: &Path) -> bool;
    /// The room the copy of `version` lacked when it was last to be made, if that is why it is
    /// not there.
    fn missing_room(&self, version: &str) -> Option<MissingRoom>;
    /// Makes the current image's copy, `version`'s, in the background when it could not be made
    /// before.
    fn try_again(&self, version: &str);
}

/// The image a start of Android boots ([`ImageStore::start_image`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartImage {
    pub image: InstalledImage,
    /// The current image, when that is not the one booted: a new one that waits for its copy.
    pub waiting: Option<InstalledImage>,
}

/// Told the major version of a store's Android, or that it has none.
type VersionFollower = Box<dyn Fn(Option<u32>) + Send + Sync>;

/// Readies a downloaded image, by its version and folder, before it is the current one.
pub type BeforeCurrent = Box<dyn Fn(&str, &Path) + Send + Sync>;

fn store_error(what: &str, path: &Path, error: impl std::fmt::Display) -> UpdateError {
    UpdateError::Store(format!("{what} {}: {error}", path.display()))
}

/// The supported majors `state` names, or this build's own.
fn supported_by(state: &State) -> Vec<u32> {
    if state.supported_majors.is_empty() {
        versions::supported_majors()
    } else {
        state.supported_majors.clone()
    }
}

/// The major version of the installed Android, the current image's. An installation without an
/// image records major 0, which is none.
fn installed_major(state: &State) -> Option<u32> {
    Some(state.current.android_major).filter(|major| *major != 0)
}

impl ImageStore {
    /// Opens a store whose first image is already in `images/<version>/`, as the installer
    /// leaves it. Creates the state when there is none.
    pub fn open(root: &Path, installed: &InstalledImage) -> Result<ImageStore, UpdateError> {
        Self::open_with(root, installed, None)
    }

    /// [`open`](Self::open) for the DSA build `build`. Images that failed under another
    /// build, or under one that did not record itself, may be tried again.
    pub fn open_as(
        root: &Path,
        installed: &InstalledImage,
        build: &str,
    ) -> Result<ImageStore, UpdateError> {
        let store = Self::open_with(root, installed, Some(build.to_string()))?;
        let mut state = store.state()?;
        if !state.failed.is_empty() && state.failed_build.as_deref() != Some(build) {
            state.failed.clear();
            state.failed_reasons.clear();
            state.failed_build = None;
            store.write_state(&state)?;
        }
        Ok(store)
    }

    fn open_with(
        root: &Path,
        installed: &InstalledImage,
        build: Option<String>,
    ) -> Result<ImageStore, UpdateError> {
        let store = ImageStore {
            root: root.to_path_buf(),
            build,
            installed: None,
            package_image: None,
            follower: Mutex::new(None),
            changed: Arc::default(),
            others: None,
            before_current: OnceLock::new(),
            lost: Mutex::default(),
            copies: Mutex::new(None),
        };
        if !store.state_path().exists() {
            if !is_plain_name(&installed.version) {
                return Err(UpdateError::Store(format!(
                    "{:?} is not a plain image name",
                    installed.version
                )));
            }
            store.write_state(&State {
                current: installed.clone(),
                previous: None,
                on_trial: false,
                failed: Vec::new(),
                failed_reasons: BTreeMap::new(),
                failed_build: None,
                channel: Channel::Latest,
                older_allowed: false,
                supported_majors: Vec::new(),
                preset_major: None,
                trial_failed: None,
            })?;
        }
        store.state()?;
        Ok(store)
    }

    fn state_path(&self) -> PathBuf {
        self.root.join("state.json")
    }

    /// Reads images also from `dir`, a folder of image folders (`<dir>/<version>/`) that an
    /// installer put where this store may not write: on a host whose store is each user's
    /// own, the installer's first image stays in the computer's folder, which only an
    /// administrator may change, and every user boots it from there. The store never writes,
    /// moves or removes anything in `dir`; the images it downloads go into its own folder,
    /// which comes first when both hold the same version.
    pub fn reading_installed_images(mut self, dir: &Path) -> ImageStore {
        self.installed = Some(dir.to_path_buf());
        self
    }

    /// Knows `image` as the one the package installed last brought with this DSA: the package
    /// carries this DSA and that image together, built from the same protocol definition, so
    /// this DSA can talk to its Android although it has not started here yet. A trial may then
    /// go back to it ([`way_back_problem`](Self::way_back_problem)), which matters most on a
    /// fresh installation whose first downloaded image does not start before Android ever
    /// started from the installer's. What this computer saw stands above it: an image whose
    /// Android talked here with another protocol is still not gone back to.
    pub fn knowing_package_image(mut self, image: &InstalledImage) -> ImageStore {
        self.package_image = Some(image.version.clone());
        self
    }

    /// The folder of the image named `version`: the store's own, else the installer's
    /// ([`reading_installed_images`](Self::reading_installed_images)) when only that one
    /// holds it.
    pub fn image_dir(&self, version: &str) -> PathBuf {
        let own = self.own_image_dir(version);
        if let Some(installed) = &self.installed {
            let theirs = installed.join(version);
            if !own.is_dir() && theirs.is_dir() {
                return theirs;
            }
        }
        own
    }

    /// The store's own folder for the image named `version`, the only place it writes or
    /// removes an image.
    fn own_image_dir(&self, version: &str) -> PathBuf {
        self.root.join("images").join(version)
    }

    /// Whether `dir` is the folder of an image in the store's own folder, where it may write and
    /// remove.
    pub fn is_own_folder(&self, dir: &Path) -> bool {
        dir.parent()
            .is_some_and(|images| images == self.root.join("images"))
    }

    /// Gives up the files of the image named `version`, which are damaged: they are removed. When
    /// it is the current image, the state still names it, so the next check downloads the same
    /// image again if nothing newer is offered, whatever the settings say of updates, as for a
    /// computer without an image. `why` is what the user is told until then.
    pub fn lose(&self, version: &str, why: &str) {
        if self
            .state()
            .is_ok_and(|state| state.current.version == version)
        {
            *self.lost.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((version.to_string(), why.to_string()));
        }
        self.remove_image(version);
    }

    /// Why the current image has no files here, when they were given up as damaged
    /// ([`lose`](Self::lose)) and it was not downloaded again yet.
    pub fn lost_because(&self) -> Option<String> {
        let current = self.state().ok()?.current.version;
        let lost = self.lost.lock().unwrap_or_else(|e| e.into_inner());
        lost.as_ref()
            .filter(|(version, _)| *version == current && !self.has_image(version))
            .map(|(_, why)| why.clone())
    }

    /// Whether `image` is the current image, whose files are not here (any more).
    pub fn is_current_without_files(&self, state: &State, image: &ImageEntry) -> bool {
        image.version == state.current.version
            && image.android_major == state.current.android_major
            && !self.image_dir(&image.version).is_dir()
    }

    /// Removes the store's own folder of the image named `version`, and rings the bells of
    /// [`ring_on_change`](Self::ring_on_change): what else is kept for the image goes too.
    fn remove_image(&self, version: &str) {
        // A guest that still runs from it may hold its files; whatever stays is removed once an
        // image is kept.
        let _ = fs::remove_dir_all(self.own_image_dir(version));
        self.changed.ring();
    }

    /// Whether the image named `version` is here for a start to boot. An installer that bundles no
    /// image records a first image by name only, and nothing can boot from that; nor does this DSA
    /// boot an image an earlier one ran in a VM ([`image_is_for_a_vm`]).
    pub fn has_image(&self, version: &str) -> bool {
        let dir = self.image_dir(version);
        dir.is_dir() && !image_is_for_a_vm(&dir)
    }

    /// The current image, when it is one DSA 1.0 to 1.2 ran in a VM: this DSA was installed over
    /// that one, and has no image of its own yet. It stays current, with its files, until an image
    /// this DSA can start takes its place, so going back to the DSA before still finds it.
    pub fn image_for_a_vm(&self) -> Option<InstalledImage> {
        let current = self.state().ok()?.current;
        image_is_for_a_vm(&self.image_dir(&current.version)).then_some(current)
    }

    /// What a new image has to be newer than: the current image, or, while that one is not here for
    /// a start to boot ([`has_image`](Self::has_image)), only its Android major. Its revision then
    /// says nothing: an image of DSA 1.2 can carry a higher one than the newest image for this DSA.
    /// The major still counts, since the user's data was written by it and Android cannot read data
    /// of a newer major.
    pub(super) fn to_be_newer_than(&self, state: &State) -> InstalledImage {
        if self.has_image(&state.current.version) {
            return state.current.clone();
        }
        InstalledImage {
            build: 0,
            ..state.current.clone()
        }
    }

    /// Whether a new image has to wait for the current one's trial
    /// ([`State::trial_holds_updates`]). The trial of an image that no start boots here never ends,
    /// so it holds nothing.
    pub(super) fn trial_holds_updates(&self, state: &State) -> bool {
        state.trial_holds_updates() && self.has_image(&state.current.version)
    }

    fn schemas_path(&self) -> PathBuf {
        self.root.join(SCHEMAS_FILE)
    }

    /// The control protocol schema hash each image's Android talked to a host here with, by
    /// version ([`record_schema`](Self::record_schema)). A file of its own beside the state,
    /// so that a build from before it still reads the state.
    pub fn schemas(&self) -> BTreeMap<String, String> {
        fs::read(self.schemas_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Records that Android from `version` finished starting and talked to a host built from
    /// the control protocol whose schema hash is `schema` (hexadecimal): that host can go back
    /// to it. Only the current and the previous image are kept, as their files are. Writes
    /// nothing when that is already recorded.
    pub fn record_schema(&self, version: &str, schema: &str) -> Result<(), UpdateError> {
        let state = self.state()?;
        let mut schemas = self.schemas();
        let before = schemas.clone();
        schemas.insert(version.to_string(), schema.to_string());
        schemas.retain(|kept, _| {
            kept == version
                || *kept == state.current.version
                || state.previous.as_ref().is_some_and(|p| p.version == *kept)
        });
        if schemas == before {
            return Ok(());
        }
        let path = self.schemas_path();
        let temporary = self.root.join(format!("{SCHEMAS_FILE}.new"));
        let text = serde_json::to_vec_pretty(&schemas).expect("a map of strings serialises");
        fs::write(&temporary, text).map_err(|e| store_error("writing", &temporary, e))?;
        fs::rename(&temporary, &path).map_err(|e| store_error("replacing", &path, e))
    }

    /// Why going back from the current image to the one before it would leave Android unable
    /// to start under a host built from the control protocol whose schema hash is `schema`, or
    /// `None` when it would not, or when the previous image is only a name without files (the
    /// first image since an installation without a bundled one, which the rollback gives up
    /// for a download). An image goes back only to one whose Android has talked to such a
    /// host here, or, when its Android has not started here yet, to the image the package
    /// brought with this DSA ([`knowing_package_image`](Self::knowing_package_image)): one
    /// built from another protocol definition would be refused at every start, and the user
    /// would be left with no Android at all. With no previous image at all there is nothing to
    /// go back to either.
    pub fn way_back_problem(&self, schema: &str) -> Result<Option<String>, UpdateError> {
        let state = self.state()?;
        let Some(previous) = state.previous else {
            return Ok(Some(format!(
                "no Android image from before {} is kept on this computer to go back to",
                state.current.version
            )));
        };
        if previous.is_none() || !self.has_image(&previous.version) {
            return Ok(None);
        }
        let short = |hash: &str| hash.chars().take(12).collect::<String>();
        Ok(match self.schemas().get(&previous.version) {
            Some(talked) if talked.eq_ignore_ascii_case(schema) => None,
            Some(talked) => Some(format!(
                "Android {} was built from another protocol definition than this DSA (schema \
                 hash {}, this DSA {}), so this DSA could not talk to it",
                previous.version,
                short(talked),
                short(schema)
            )),
            None if self.package_image.as_deref() == Some(previous.version.as_str()) => None,
            None => Some(format!(
                "Android {} has not started under this DSA's protocol definition (schema hash \
                 {}), so this DSA cannot tell that it could talk to it",
                previous.version,
                short(schema)
            )),
        })
    }

    /// The version of the image the next start boots, or `None` while no image is installed:
    /// the current image is only a name (`none`, from an installer without an image), whose
    /// files are not here.
    pub fn installed_version(&self) -> Option<String> {
        self.start_image()
            .ok()
            .map(|start| start.image.version)
            .filter(|version| self.has_image(version))
    }

    /// Asks `copies` from now on which images have the copy a start needs. Returns the bells that
    /// it rings when that changed. Without this every image counts as having it.
    pub fn start_with(&self, copies: Weak<dyn StartCopies>) -> Arc<crate::queue::Bells> {
        *self.copies.lock().unwrap_or_else(|e| e.into_inner()) = Some(copies);
        Arc::clone(&self.changed)
    }

    fn copies(&self) -> Option<Arc<dyn StartCopies>> {
        let copies = self.copies.lock().unwrap_or_else(|e| e.into_inner());
        copies.as_ref()?.upgrade()
    }

    /// Whether the image `version` has the copy a start needs.
    pub fn has_copy(&self, version: &str) -> bool {
        self.copies()
            .is_none_or(|copies| copies.is_there(version, &self.image_dir(version)))
    }

    /// The image before the current one, while the current one is on trial and this DSA can start
    /// Android from the one before: it is here, and talks to this DSA.
    pub fn image_before(&self, state: &State) -> Result<Option<InstalledImage>, UpdateError> {
        let before = state.previous.as_ref().filter(|before| {
            state.on_trial
                && before.version != state.current.version
                && self.has_image(&before.version)
        });
        let Some(before) = before else {
            return Ok(None);
        };
        let problem = self.way_back_problem(dsa_protocol::SCHEMA_HASH_HEX)?;
        Ok(problem.is_none().then(|| before.clone()))
    }

    /// The image a start boots now: the current one, or, while a new one on trial has no copy to
    /// start from yet, the one before it, whose copy is there. With no such image it is the
    /// current one, whose copy the start then makes, or says why it cannot.
    pub fn start_image(&self) -> Result<StartImage, UpdateError> {
        let state = self.state()?;
        let before = if self.has_copy(&state.current.version) {
            None
        } else {
            (self.image_before(&state)?).filter(|before| self.has_copy(&before.version))
        };
        Ok(match before {
            Some(image) => StartImage {
                image,
                waiting: Some(state.current),
            },
            None => StartImage {
                image: state.current,
                waiting: None,
            },
        })
    }

    /// [`start_image`](Self::start_image) for a start that was already decided to boot `version`:
    /// that image, while it is one of the two a start may boot. A copy made in between does not
    /// change what a start boots.
    pub fn start_image_as(&self, version: &str) -> Result<StartImage, UpdateError> {
        let state = self.state()?;
        if state.current.version == version {
            return Ok(StartImage {
                image: state.current,
                waiting: None,
            });
        }
        match self.image_before(&state)? {
            Some(image) if image.version == version => Ok(StartImage {
                image,
                waiting: Some(state.current),
            }),
            _ => self.start_image(),
        }
    }

    /// The room the copy of `version` lacks, when that is what keeps Android from starting from
    /// it.
    pub fn missing_room(&self, version: &str) -> Option<MissingRoom> {
        self.copies()?.missing_room(version)
    }

    /// Has the copy of `version`, the current image, made in the background if it is not there,
    /// also when it could not be made before.
    pub fn make_copy_again(&self, version: &str) {
        if let Some(copies) = self.copies() {
            copies.try_again(version);
        }
    }

    pub fn state(&self) -> Result<State, UpdateError> {
        let path = self.state_path();
        let text = fs::read(&path).map_err(|e| store_error("reading", &path, e))?;
        serde_json::from_slice(&text).map_err(|e| store_error("reading", &path, e))
    }

    fn write_state(&self, state: &State) -> Result<(), UpdateError> {
        let follower = self.follower.lock().unwrap_or_else(|e| e.into_inner());
        // The state on disk, which another process may have written since this one last did.
        let before = follower
            .as_ref()
            .and_then(|_| self.state().ok())
            .map(|state| installed_major(&state));
        let path = self.state_path();
        let text = serde_json::to_vec_pretty(state).expect("the state serialises");
        // On the disk before the files of an image it no longer names go.
        dsx_files::file_write::replace_on_disk(&path, &text, "json.new")
            .map_err(|e| store_error("replacing", &path, e))?;
        if let Some(tell) = &*follower {
            let major = installed_major(state);
            if before != Some(major) {
                tell(major);
            }
        }
        self.changed.ring();
        Ok(())
    }

    /// Tells `tell` the major version of the installed Android (the current image's) now, and
    /// again each time this store's state changes it: another version's image put in place, or
    /// the one before it taken back. It is called where the state is written, so nothing looks
    /// for a change. `tell` does not use the store.
    pub fn follow_installed_android(
        &self,
        tell: impl Fn(Option<u32>) + Send + Sync + 'static,
    ) -> Result<(), UpdateError> {
        tell(installed_major(&self.state()?));
        *self.follower.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(tell));
        Ok(())
    }

    /// Rings the bells of [`ring_on_change`](Self::ring_on_change) also when another program
    /// changed the store, as `dsa android install-image` does while the service runs. Without
    /// it only what this store writes itself is heard.
    pub fn hearing_other_programs(mut self) -> ImageStore {
        let changed = Arc::clone(&self.changed);
        match dsx_files::folder_watch::FolderWatch::new(vec![self.root.clone()], move || {
            changed.ring()
        }) {
            Ok(watch) => self.others = Some(watch),
            Err(why) => eprintln!(
                "update: an image installed by hand is noticed at the next start of Android: {why}"
            ),
        }
        self
    }

    /// Rings `bell` each time what the store holds, or which image is current, changed.
    pub fn ring_on_change(&self, bell: &crate::queue::Bell) {
        self.changed.add(bell.clone());
    }

    /// Has `ready` called for each image this store downloads, once its files are checked and in
    /// place and before it is the current one, so the start that applies it finds everything made.
    /// What it cannot do the start does. The first caller's stays.
    pub fn before_current(&self, ready: BeforeCurrent) {
        let _ = self.before_current.set(ready);
    }

    /// Downloads `image`, checks every file, and makes it current on trial. Refuses an
    /// image the rules do not allow, with the rule's reason.
    pub fn stage(
        &self,
        image: &ImageEntry,
        manifest: &Manifest,
        fetch: &dyn Fetch,
    ) -> Result<(), UpdateError> {
        self.stage_reporting(image, manifest, fetch, &mut |_| {})
    }

    /// Why a new image cannot be put in place now: the image on trial may still start, and is
    /// waited for. `None` when nothing is on trial, or when the image on trial failed to start
    /// with no image to go back to ([`State::failed_trial`]), which a newer image replaces.
    pub fn trial_in_the_way(&self) -> Result<Option<String>, UpdateError> {
        let state = self.state()?;
        Ok(self.trial_holds_updates(&state).then(|| {
            format!(
                "{} is still on trial: it is kept once Android has finished starting from it",
                state.current.version
            )
        }))
    }

    /// [`stage`](Self::stage), telling `progress` how many bytes of the image's files have
    /// been downloaded so far, after every write.
    ///
    /// An image on trial that failed to start with no image to go back to is replaced: it is
    /// recorded as failed, and the image before it stays as previous, since that is the last
    /// one that started here. Its files are removed unless it is still the image this computer
    /// would try again, newer than the one that replaces it. An image on trial that has not
    /// failed keeps the new one waiting.
    pub fn stage_reporting(
        &self,
        image: &ImageEntry,
        manifest: &Manifest,
        fetch: &dyn Fetch,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), UpdateError> {
        let mut state = self.state()?;
        if let Some(why) = self.trial_in_the_way()? {
            return Err(UpdateError::Refused(why));
        }
        let failed_trial = state.failed_trial().map(str::to_string);
        let again = self.is_current_without_files(&state, image);
        if !again {
            check_for(
                &self.to_be_newer_than(&state),
                image,
                manifest,
                &state.failed,
                state.older_allowed,
            )
            .map_err(UpdateError::Refused)?;
        }
        let staging = self
            .root
            .join("images")
            .join(format!(".staging-{}", image.version));
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(&staging).map_err(|e| store_error("creating", &staging, e))?;
        let mut before = 0;
        let result = image.files.iter().try_for_each(|file| {
            download(file, &staging, fetch, &mut |written| {
                progress(before + written)
            })?;
            before += file.size;
            Ok(())
        });
        if let Err(error) = result {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
        let target = self.own_image_dir(&image.version);
        let _ = fs::remove_dir_all(&target);
        fs::rename(&staging, &target).map_err(|e| store_error("placing", &target, e))?;
        if let Some(ready) = self.before_current.get() {
            ready(&image.version, &target);
        }
        if again {
            // The image it was before, whose trial goes on or was passed already.
            self.changed.ring();
            return Ok(());
        }
        let replaced = std::mem::replace(&mut state.current, InstalledImage::of(image));
        let given_up = match failed_trial {
            Some(reason) => {
                state.record_failure(&replaced.version, Some(&reason), self.build.clone());
                Some(replaced)
            }
            None => {
                state.previous = Some(replaced);
                None
            }
        };
        state.on_trial = true;
        state.trial_failed = None;
        state.older_allowed = false;
        self.write_state(&state)?;
        if let Some(given_up) = given_up {
            self.remove_unless_kept(&state, &given_up.version);
        }
        Ok(())
    }

    /// Records that Android did not finish starting from the image on trial, for `reason`,
    /// while there was no image this host could go back to. The image stays current and on
    /// trial, since nothing else here can run, so the next start tries it again; but it no
    /// longer keeps a newer image waiting ([`State::trial_holds_updates`]). Writes nothing
    /// when no image is on trial.
    pub fn fail_trial(&self, reason: &str) -> Result<(), UpdateError> {
        let mut state = self.state()?;
        if !state.on_trial {
            return Ok(());
        }
        let failed = FailedTrial {
            version: state.current.version.clone(),
            reason: first_line(reason).unwrap_or("it did not start").to_string(),
        };
        if state.trial_failed.as_ref() == Some(&failed) {
            return Ok(());
        }
        state.trial_failed = Some(failed);
        self.write_state(&state)
    }

    /// The supported majors: those the last release list named, or this build's own.
    pub fn supported_majors(&self) -> Result<Vec<u32>, UpdateError> {
        Ok(supported_by(&self.state()?))
    }

    /// Records the supported majors a verified release list names. A chosen major that is not
    /// among them any more moves up to the one [`versions::target_major`] names; the news for
    /// the user is returned.
    pub fn follow_supported(&self, supported: &[u32]) -> Result<Option<String>, UpdateError> {
        let mut state = self.state()?;
        let mut sorted = supported.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let mut notice = None;
        let mut moved = false;
        if let Some(chosen) = match state.channel {
            Channel::Major(chosen) if !sorted.contains(&chosen) => Some(chosen),
            _ => None,
        } {
            if state.pinned_major() == Some(chosen) {
                notice = Some(pinned_unsupported(chosen));
            } else if let Some(next) = versions::target_major(state.channel, &sorted) {
                state.channel = Channel::Major(next);
                moved = true;
                notice = Some(format!(
                    "Android {chosen} is no longer supported, so this computer moves up to \
                     Android {next}; apps and their data are kept"
                ));
            }
        }
        if sorted != state.supported_majors || moved {
            state.supported_majors = sorted;
            self.write_state(&state)?;
        }
        Ok(notice)
    }

    /// Fixes this computer to Android `major`, as a preset installer asks: the channel moves to
    /// that major, once. The same preset named again changes nothing, so a version the user
    /// chose later stands. A major older than the running one is not taken, since moving down
    /// erases user data, and neither is one that is not supported; the text returned says so.
    pub fn apply_preset(&self, major: u32) -> Result<Option<String>, UpdateError> {
        let mut state = self.state()?;
        if state.preset_major == Some(major) {
            return Ok(None);
        }
        let supported = self.supported_majors()?;
        state.preset_major = Some(major);
        let notice = if !supported.contains(&major) {
            Some(format!(
                "this installer is for Android {major}, which this version of DSA does not \
                 support, so the Android version is left as it was"
            ))
        } else if major < state.current.android_major {
            Some(format!(
                "this installer is for Android {major}, but Android {} already runs here and \
                 moving down would erase every user's Android data, so Android {} is kept; \
                 choose Android {major} in the settings app to move with its data erased",
                state.current.android_major, state.current.android_major
            ))
        } else {
            state.channel = Channel::Major(major);
            state.older_allowed = false;
            None
        };
        self.write_state(&state)?;
        Ok(notice)
    }

    /// Chooses which images this computer takes. A channel that leads to an older major than
    /// the current image is taken only with `erase_data`, since Android cannot read data a
    /// newer major wrote.
    ///
    /// A choice is the user asking for that version, so the images of the major it leads to
    /// that failed to start here are forgotten and booted on trial again, rolling back as
    /// before when they fail: one still on this computer is put on trial at once
    /// ([`retry_kept_image`](Self::retry_kept_image)), and the next check downloads any other.
    /// Only a choice does this; the periodic check keeps skipping them. Choosing the version
    /// already followed (the settings app's Check now) counts as asking again.
    pub fn choose(&self, channel: Channel, erase_data: bool) -> Result<(), ChooseError> {
        self.choose_retrying(channel, erase_data).map(|_| ())
    }

    /// [`choose`](Self::choose), returning the versions that failed here before and are now
    /// tried again.
    pub fn choose_retrying(
        &self,
        channel: Channel,
        erase_data: bool,
    ) -> Result<Vec<String>, ChooseError> {
        let store = |e: UpdateError| ChooseError::Store(e.to_string());
        let supported = self.supported_majors().map_err(store)?;
        let list = supported
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        if let Channel::Major(major) = channel {
            if !supported.contains(&major) {
                return Err(ChooseError::Unsupported(format!(
                    "Android {major} is not a supported version (supported: {list})"
                )));
            }
        }
        let mut state = self.state().map_err(store)?;
        let target = versions::target_major(channel, &supported)
            .ok_or_else(|| ChooseError::Unsupported("no Android version is supported".into()))?;
        let older = target < state.current.android_major;
        if older && !erase_data {
            return Err(ChooseError::DataWouldBeLost(format!(
                "Android {target} is older than the installed Android {}, and Android cannot \
                 read data a newer version wrote. Moving to it erases the Android data of every \
                 user of this computer: the apps they installed, their accounts and every \
                 app's data. Agree to that to move (dsa android use {target} --erase-data)",
                state.current.android_major
            )));
        }
        state.channel = channel;
        state.older_allowed = older;
        let retried = state.forget_failures_of(target);
        self.write_state(&state).map_err(store)?;
        self.retry_kept_image().map_err(store)?;
        Ok(retried)
    }

    /// The Android version as a user sees it, reading the build ID and security patch from
    /// the current image's `image.json`.
    pub fn report(&self, notice: Option<String>) -> Result<VersionReport, UpdateError> {
        let state = self.state()?;
        let supported = self.supported_majors()?;
        let details = fs::read(self.image_dir(&state.current.version).join("image.json"))
            .ok()
            .and_then(|text| serde_json::from_slice::<serde_json::Value>(&text).ok());
        let source = |key: &str| {
            details
                .as_ref()
                .and_then(|d| d["source"][key].as_str().map(str::to_string))
                .filter(|v| !v.is_empty())
        };
        Ok(VersionReport {
            build_id: source("build_id"),
            security_patch: source("security_patch"),
            target_major: target_of(&state, &supported).unwrap_or(state.current.android_major),
            version: state.current.version,
            android_major: state.current.android_major,
            build: state.current.build,
            channel: state.channel,
            supported_majors: supported,
            on_trial: state.on_trial,
            notice,
            // The store is every user's; which of them waits to restart is told by each
            // user's Android.
            restart_pending: None,
        })
    }

    /// Whether the chosen channel leads to another major than the current image: a switch
    /// the user asked for, which the update service runs even with image updates off.
    pub fn switch_pending(&self) -> bool {
        let (Ok(state), Ok(supported)) = (self.state(), self.supported_majors()) else {
            return false;
        };
        target_of(&state, &supported).is_some_and(|target| target != state.current.android_major)
    }

    /// Records that the current image booted: it stays, and images other than it, the
    /// previous one and one newer kept to be tried again are removed.
    pub fn confirm(&self) -> Result<(), UpdateError> {
        let mut state = self.state()?;
        if !state.on_trial {
            return Ok(());
        }
        state.on_trial = false;
        state.trial_failed = None;
        self.write_state(&state)?;
        self.remove_others(&state);
        Ok(())
    }

    /// Records that Android finished booting from `version`, however that boot was started:
    /// when `version` is the current image and on trial, it is kept as [`confirm`] keeps it.
    /// Returns whether this kept it. A boot of any other image says nothing about the current
    /// one, so it changes nothing.
    ///
    /// [`confirm`]: Self::confirm
    pub fn confirm_booted(&self, version: &str) -> Result<bool, UpdateError> {
        let state = self.state()?;
        if !state.on_trial || state.current.version != version {
            return Ok(false);
        }
        self.confirm()?;
        Ok(true)
    }

    /// Goes back to the previous image after the current one failed to boot. The failed
    /// version is remembered, so the same build does not try it again. Its files stay while it
    /// is the image this computer would try again ([`retry_kept_image`](Self::retry_kept_image)):
    /// a new build of DSA, or choosing its version again, puts it back on trial without a
    /// download, which a computer whose channel does not offer it (an image installed from a
    /// folder) could not get again. Otherwise they are removed. Returns the image now current.
    pub fn roll_back(&self) -> Result<InstalledImage, UpdateError> {
        self.give_up(None)
    }

    /// Forgets the failures whose recorded reason says the host, not the image, kept the image
    /// from starting ([`crate::start_failure::host_side_reason`]), so they are downloaded and
    /// tried again. A host's service calls this when it starts on a computer that can run Android
    /// again: an older build, or one that could not tell the sides apart, blamed those images
    /// for the computer's fault, and the user would otherwise be left with no image to start.
    /// One of them still on this computer is put back on trial at once
    /// ([`retry_kept_image`](Self::retry_kept_image)). Returns the versions forgotten.
    pub fn forget_host_failures(&self) -> Result<Vec<String>, UpdateError> {
        let mut state = self.state()?;
        let host_side: Vec<String> = state
            .failed
            .iter()
            .filter(|version| {
                state
                    .failed_reasons
                    .get(*version)
                    .is_some_and(|reason| crate::start_failure::host_side_reason(reason))
            })
            .cloned()
            .collect();
        if host_side.is_empty() {
            return Ok(host_side);
        }
        state.failed.retain(|version| !host_side.contains(version));
        let failed = &state.failed;
        state
            .failed_reasons
            .retain(|version, _| failed.contains(version));
        if state.failed.is_empty() {
            state.failed_build = None;
        }
        self.write_state(&state)?;
        self.retry_kept_image()?;
        Ok(host_side)
    }

    /// [`roll_back`](Self::roll_back), keeping `reason` (its first line) as why the image
    /// failed, so the user can still be told once later news has replaced the trial's.
    pub fn roll_back_because(&self, reason: &str) -> Result<InstalledImage, UpdateError> {
        self.give_up(Some(reason))
    }

    fn give_up(&self, reason: Option<&str>) -> Result<InstalledImage, UpdateError> {
        let mut state = self.state()?;
        let previous = state.previous.take().ok_or_else(|| {
            UpdateError::Store(format!(
                "{} failed and there is no previous image to go back to",
                state.current.version
            ))
        })?;
        let failed = std::mem::replace(&mut state.current, previous);
        state.record_failure(&failed.version, reason, self.build.clone());
        state.on_trial = false;
        state.trial_failed = None;
        self.write_state(&state)?;
        self.remove_unless_kept(&state, &failed.version);
        self.remove_replaced(&state);
        Ok(state.current)
    }

    /// Whether the image named `version`, which failed here, still has its files, so that what
    /// tries it again ([`retry_kept_image`](Self::retry_kept_image)) needs no download.
    pub fn keeps_failed_image(&self, version: &str) -> bool {
        self.state().is_ok_and(|state| {
            state.failed.iter().any(|failed| failed == version)
                && self.kept_for_retry(&state, version)
        })
    }

    /// Puts the image kept on this computer back on trial, when nothing holds it back any more:
    /// the newest image here of the major the channel leads to, newer than the current one,
    /// whole, and not recorded as failed by this build ([`State::failed`]). That is an image
    /// that failed its trial and whose failure was forgotten since: a new build of DSA opened
    /// the store ([`open_as`](Self::open_as)) and its service started, the user chose its
    /// version again
    /// ([`choose_retrying`](Self::choose_retrying)), or the host that kept it from starting can
    /// run Android again ([`forget_host_failures`](Self::forget_host_failures)). It boots on trial
    /// as a new image does, at the next start of Android, or at once where the service
    /// restarts an Android that shows no app window, and goes back again if it fails again.
    ///
    /// Nothing changes while an image is on trial: that trial is decided first, and the next
    /// start of Android asks again. Returns the image put on trial.
    pub fn retry_kept_image(&self) -> Result<Option<InstalledImage>, UpdateError> {
        let mut state = self.state()?;
        if state.on_trial {
            return Ok(None);
        }
        let Some(image) = self
            .retry_candidate(&state)
            .filter(|image| !state.failed.contains(&image.version))
        else {
            return Ok(None);
        };
        let before = std::mem::replace(&mut state.current, image.clone());
        state.previous = Some(before);
        state.on_trial = true;
        state.trial_failed = None;
        self.write_state(&state)?;
        Ok(Some(image))
    }

    /// Makes the image an installer just put in the store current, when it is newer than the
    /// current one and has all its files. An upgrade bundles a newer image beside the ones
    /// already here, and nothing else would ever boot it. It boots on trial like a
    /// downloaded image: the image before it stays as previous (or, when the current image
    /// is itself still on trial, the previous one stays), and one that fails is not adopted
    /// again by the same build. Returns whether it was adopted.
    ///
    /// The image on trial that failed to start with no image to go back to
    /// ([`State::failed_trial`]) is replaced by the installer's image even when that one is
    /// older, as long as it is not of a lower major: it comes with this DSA, so this DSA can
    /// talk to it, and installing DSA again is then a way out. The failed image is recorded as
    /// failed, and the previous image stays, as the last one that started here. An image of DSA 1.0
    /// to 1.2 ([`image_for_a_vm`](Self::image_for_a_vm)) is replaced the same way, whatever its
    /// revision, since this DSA cannot start it; its files stay until the new image has booted. The
    /// failed image's files are removed unless it is newer than the installer's image, which keeps it
    /// to be tried again by the next build ([`retry_kept_image`](Self::retry_kept_image)).
    pub fn adopt_bundled(&self, bundled: &InstalledImage) -> Result<bool, UpdateError> {
        let mut state = self.state()?;
        let failed_trial = state.failed_trial().map(str::to_string);
        let newer = bundled.order() > self.to_be_newer_than(&state).order();
        let instead_of_failed =
            failed_trial.is_some() && bundled.android_major >= state.current.android_major;
        if !(newer || instead_of_failed)
            || bundled.version == state.current.version
            || !is_plain_name(&bundled.version)
            || state.failed.contains(&bundled.version)
            || !image_is_usable(&self.image_dir(&bundled.version))
        {
            return Ok(false);
        }
        let before = std::mem::replace(&mut state.current, bundled.clone());
        if let Some(reason) = failed_trial {
            state.record_failure(&before.version, Some(&reason), self.build.clone());
            if state
                .previous
                .as_ref()
                .is_some_and(|previous| previous.version == bundled.version)
            {
                state.previous = None;
            }
            state.on_trial = true;
            state.trial_failed = None;
            self.write_state(&state)?;
            self.remove_unless_kept(&state, &before.version);
            return Ok(true);
        }
        // Only an image that still has its files can be gone back to: removing the older
        // package can take the image it installed with it.
        let usable = |image: &InstalledImage| {
            is_plain_name(&image.version) && image_is_usable(&self.image_dir(&image.version))
        };
        if !state.on_trial || !state.previous.as_ref().is_some_and(usable) {
            state.previous = Some(before).filter(usable);
        }
        state.on_trial = true;
        self.write_state(&state)?;
        Ok(true)
    }

    /// Makes sure the current image is one that can boot. When the state names an image whose
    /// files are missing or broken (a test package's stand-in, a folder emptied by hand), it
    /// moves to a usable image instead: the previous one, another complete image in the store
    /// (the newest), or the image the installer put there. With none of those usable, it goes
    /// back to the installer's image by name, so that an installation without an image
    /// downloads its first one rather than waiting on files that will never boot.
    ///
    /// An image of DSA 1.0 to 1.2 ([`image_for_a_vm`](Self::image_for_a_vm)) is whole, but no start
    /// here boots it. Another image takes its place only when it is not of an older major, which
    /// could not read the user's data; with none, it stays current until the service has downloaded
    /// one.
    pub fn recover(&self, installed: &InstalledImage) -> Result<Recovery, UpdateError> {
        let mut state = self.state()?;
        if image_is_usable(&self.image_dir(&state.current.version)) {
            return Ok(Recovery::Usable);
        }
        let broken = state.current.clone();
        let for_a_vm = image_is_for_a_vm(&self.image_dir(&broken.version));
        let oldest_major = if for_a_vm && !state.older_allowed {
            broken.android_major
        } else {
            0
        };
        let mut candidates: Vec<InstalledImage> = state.previous.iter().cloned().collect();
        let mut others = self.complete_images();
        others.sort_by_key(|image| std::cmp::Reverse(image.order()));
        candidates.extend(others);
        candidates.push(installed.clone());
        // An image that failed here is not made current without a trial: it is kept only to be
        // tried again ([`retry_kept_image`](Self::retry_kept_image)).
        let usable = candidates.into_iter().find(|image| {
            image.version != broken.version
                && image.android_major >= oldest_major
                && !state.failed.contains(&image.version)
                && is_plain_name(&image.version)
                && image_is_usable(&self.image_dir(&image.version))
        });
        let next = match usable {
            Some(image) => image,
            None if for_a_vm => return Ok(Recovery::ForAVm { image: broken }),
            None if broken.version != installed.version && is_plain_name(&installed.version) => {
                installed.clone()
            }
            None => return Ok(Recovery::NothingBetter { broken }),
        };
        state.current = next.clone();
        state.previous = None;
        state.on_trial = false;
        self.write_state(&state)?;
        Ok(Recovery::Moved {
            broken,
            current: next,
        })
    }

    /// The images in the store, and in the installer's folder when it has one, that carry an
    /// `image.json` naming them.
    fn complete_images(&self) -> Vec<InstalledImage> {
        let mut images: Vec<InstalledImage> = Vec::new();
        let folders = std::iter::once(self.root.join("images")).chain(self.installed.clone());
        for folder in folders {
            for image in Self::complete_images_in(&folder) {
                if !images.iter().any(|known| known.version == image.version) {
                    images.push(image);
                }
            }
        }
        images
    }

    fn complete_images_in(folder: &Path) -> Vec<InstalledImage> {
        let Ok(entries) = fs::read_dir(folder) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                described_image(&entry.path(), &name)
            })
            .collect()
    }

    /// The image this computer tries next without downloading anything: the newest image on
    /// this computer, whole and described by its `image.json`, that is of the major `state`'s
    /// channel leads to and newer than the current image. Such an image is one that failed
    /// here, kept until it is tried again ([`retry_kept_image`](Self::retry_kept_image)), or
    /// one whose failure has been forgotten since. An image of another major, or one that is
    /// not newer, would never be moved to, so none is kept for that.
    fn retry_candidate(&self, state: &State) -> Option<InstalledImage> {
        let target = target_of(state, &supported_of(state))?;
        let current = self.to_be_newer_than(state).order();
        self.complete_images()
            .into_iter()
            .filter(|image| {
                image.android_major == target
                    && image.order() > current
                    && image.version != state.current.version
                    && is_plain_name(&image.version)
                    && image_is_usable(&self.image_dir(&image.version))
            })
            .max_by_key(InstalledImage::order)
    }

    /// Whether the image named `version` keeps its files after it failed or was replaced: it
    /// is the image this computer tries again ([`retry_candidate`](Self::retry_candidate)).
    fn kept_for_retry(&self, state: &State, version: &str) -> bool {
        self.retry_candidate(state)
            .is_some_and(|image| image.version == version)
    }

    /// Removes the store's own folder of the image named `version`, unless it is kept to be
    /// tried again ([`kept_for_retry`](Self::kept_for_retry)), or is the current or previous
    /// image.
    fn remove_unless_kept(&self, state: &State, version: &str) {
        let in_use = version == state.current.version
            || state
                .previous
                .as_ref()
                .is_some_and(|p| p.version == version);
        if !in_use && !self.kept_for_retry(state, version) {
            self.remove_image(version);
        }
    }

    /// Removes the store's own folders of images newer than the current one that a newer image
    /// replaced as the one to try again ([`retry_candidate`](Self::retry_candidate)): a newer
    /// build of them arrived, so they are given up for good.
    fn remove_replaced(&self, state: &State) {
        let Some(kept) = self.retry_candidate(state) else {
            return;
        };
        let current = self.to_be_newer_than(state).order();
        for image in Self::complete_images_in(&self.root.join("images")) {
            if image.version != kept.version
                && image.android_major == kept.android_major
                && image.order() > current
                && state
                    .previous
                    .as_ref()
                    .is_none_or(|p| p.version != image.version)
            {
                self.remove_image(&image.version);
            }
        }
    }

    /// Removes the images other than the current one, the previous one and the one kept to be
    /// tried again ([`retry_candidate`](Self::retry_candidate)). A previous image that DSA 1.0 to
    /// 1.2 ran in a VM goes too: nothing here goes back to it.
    fn remove_others(&self, state: &State) {
        let Ok(entries) = fs::read_dir(self.root.join("images")) else {
            return;
        };
        let kept = self.retry_candidate(state);
        let keep: Vec<&str> = std::iter::once(state.current.version.as_str())
            .chain(
                state
                    .previous
                    .as_ref()
                    .map(|p| p.version.as_str())
                    .filter(|version| !image_is_for_a_vm(&self.image_dir(version))),
            )
            .chain(kept.as_ref().map(|image| image.version.as_str()))
            .collect();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !keep.contains(&name.as_str()) && !name.starts_with(".staging-") {
                self.remove_image(&name);
            }
        }
    }
}

fn download(
    file: &super::manifest::FileEntry,
    folder: &Path,
    fetch: &dyn Fetch,
    progress: &mut dyn FnMut(u64),
) -> Result<(), UpdateError> {
    let expected = Expected {
        name: &file.name,
        url: &file.url,
        size: file.size,
        sha256: &file.sha256,
        list: "release list",
    };
    download_checked(&expected, &folder.join(&file.name), fetch, progress).map_err(|failure| {
        match failure {
            DownloadFailure::Download(why) => UpdateError::Download(why),
            DownloadFailure::Store(why) => UpdateError::Store(why),
        }
    })
}

/// Reads all of a `Read`, for small files such as the release list.
pub fn read_all(mut reader: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(bytes)
}
