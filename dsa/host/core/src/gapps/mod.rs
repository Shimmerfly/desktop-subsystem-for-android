//! Google Play for a user who asks for it: LiteGapps' Core build of Google's apps, which the
//! service downloads, turns into a system image and hands to the user's Android.
//!
//! DSA ships no Google app. On the user's request the service reads the list of builds
//! LiteGapps publishes on its file host for the Android version and architecture the running
//! Android reports ([`listing`]), downloads the newest and checks it against the MD5 digest the
//! host publishes, then makes an erofs image of the build's apps, permission lists, system
//! configuration and framework files ([`package`]). Every path in the build is checked first:
//! one that leaves the build (`..`, an absolute path) refuses the whole build, and so does a
//! build for another architecture or Android version. The image goes on the user's add-on disk
//! ([`crate::addon_disk`], `gapps.img`), which the host attaches to their VM read only, and the
//! build's description goes with the user's settings. While one is recorded, each boot's
//! bootconfig carries [`BOOTCONFIG_ON`] and says where the image is, and the guest then lays
//! each folder of the image over the same folder of its `/product` and `/system_ext` before its
//! package manager starts, never a partition's root, whose services would then fail to start.
//! Every change applies from the next start of Android, because the package manager reads the
//! system apps and their permissions once.
//!
//! A DSA from before the add-on disk sent the image to the user's Android disk
//! (`/data/vendor/dsa/gapps/system.img`). The first start after the update mounts it from there
//! once more, and the host moves it onto the add-on disk and has the guest delete it
//! ([`Upkeep::MoveImage`]), so nothing of it stays in `/data`.
//!
//! On Android 16 the build's own Google Play services do not work: they find none of their
//! modules on a released Android 16 and stop answering every few seconds, so the Play Store's
//! sign-in does nothing. There the service also downloads LiteGapps' newest Core build of the
//! next Android version for the same processor ([`services_sdk`]) and takes Google Play services
//! from it, and everything else from the build for the guest ([`package::build_image_with_services`]).
//! That build is deleted as soon as the image is made, whether or not that succeeds
//! ([`ServicesDownload`]): DSA keeps on the disk only what it uses. Whenever the image is made
//! again it is downloaded again. An install recorded before this
//! ([`GappsPackage::services_update_needed`]) is made again the same way at the next start of
//! Android when its package is kept, or when the user installs Google Play again.
//!
//! ```text
//! image root
//!   product/{app,priv-app,framework}/...             over the same folders of /product
//!   product/etc/{permissions,sysconfig,default-permissions,preferred-apps}/...
//!   system_ext/...                                   the same folders, over /system_ext
//! ```

pub mod listing;
pub mod md5;
pub mod package;
pub mod privapp;
pub mod tar;
pub mod xz;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::settings::{user_file_stem, SettingsStore};
use crate::update::store::Fetch;

/// The bootconfig line that lays the Google apps over the system for one boot.
pub const BOOTCONFIG_ON: &str = "androidboot.dsa.gapps = \"on\"\n";
/// The bootconfig key that says where the image is for one boot
/// ([`crate::addon_disk::image_bootconfig`]).
pub const IMAGE_KEY: &str = "gapps_image";
/// The format of the Google apps image this host makes, recorded with the package
/// ([`GappsPackage::image_format`]). A record without one (0) is of an image an older host
/// made: 0.1.9's, which its guest never laid over, and 0.2.0's, which lacks the folders the
/// guest now lays over (an overlay of a folder the image lacks fails) and the privileged
/// permission allowlist ([`privapp`]), without which Android stops at every boot when Google's
/// apps ask for a privileged permission LiteGapps' lists leave out. Such an image is never laid
/// over the system: it is made again from the kept package, or the user installs it again.
///
/// 2: every folder the guest lays over, and an allowlist in each partition.
pub const IMAGE_FORMAT: u32 = 2;
/// The name of the kept package, in the user's folder of the package folder.
const KEPT_PACKAGE: &str = "gapps-package.zip";
/// Where a development build of this host kept the build Google Play services were taken from,
/// beside the kept package. Nothing keeps it now, and a copy found there goes.
const SERVICES_KEPT_BEFORE: &str = "gapps-services.zip";
/// The build Google Play services are taken from, while an install downloads it.
const SERVICES_DOWNLOAD: &str = "gapps-services-download.zip";
/// The build Google Play services are taken from, while making an image again downloads it.
const SERVICES_REBUILD_DOWNLOAD: &str = "gapps-services-rebuild.zip";
/// What an install or making an image again puts in a user's work folder for a while: the
/// downloads, the image, and what the image is made from (see [`package`]). A service that
/// stopped in the middle of one leaves them, and the next one removes them.
const WORK_FILES: [&str; 5] = [
    "gapps-download.zip",
    SERVICES_DOWNLOAD,
    SERVICES_REBUILD_DOWNLOAD,
    "gapps-system.img",
    "gapps-system.scan.apk",
];
/// The folder Google Play services wait in, taken out of their build, until they go into the
/// image.
const WORK_DIRS: [&str; 1] = ["gapps-system.services"];

/// The API level of the build Google Play services are taken from for a guest at API level
/// `sdk`, when that guest's own build's do not work there: LiteGapps' Android 16 build carries
/// Google Play services 25.08.34, which find none of their modules on a released Android 16,
/// while its Android 17 build's run there. `None` when the guest's own build's are used.
pub fn services_sdk(sdk: u32) -> Option<u32> {
    (sdk == 36).then_some(37)
}
/// LiteGapps' name for the build DSA installs: Google Play services, the Play Store, the
/// services framework, and the account sync adapters.
pub const VARIANT: &str = "core";
/// The API levels of the Android versions DSA runs, which LiteGapps builds for.
pub const SDKS: [u32; 2] = [36, 37];
/// Google's terms, which Google's apps follow.
pub const TERMS_URL: &str = "https://policies.google.com/terms";
/// Google's page where a user registers a device Google has not certified, as DSA's Android
/// is, so that Google's apps let them sign in.
pub const REGISTRATION_URL: &str = "https://www.google.com/android/uncertified/";

/// The build of Google's apps a user installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GappsPackage {
    /// LiteGapps' name for the build: [`VARIANT`].
    pub variant: String,
    /// The build's date, yyyymmdd.
    pub version: String,
    /// The Android version the build is for, as LiteGapps names it ("16.0").
    pub android_version: String,
    /// The Android API level the build is for.
    pub sdk: u32,
    /// The architecture the build is for, as LiteGapps names it ([`Target::arch`]).
    pub arch: String,
    /// The file downloaded.
    pub file: String,
    /// Where it came from.
    pub source: String,
    /// The MD5 digest the file host published for it.
    pub md5: String,
    /// The format of the image made from it: [`IMAGE_FORMAT`] for an image this host made, 0
    /// for one a host from before formats were recorded made.
    #[serde(default)]
    pub image_format: u32,
    /// The build Google Play services were taken from, when they are not the build's own
    /// ([`services_sdk`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<ServicesPackage>,
}

/// The LiteGapps Core build of another Android version that the installed Google apps take
/// Google Play services from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServicesPackage {
    /// The build's date, yyyymmdd.
    pub version: String,
    /// The Android version the build is for, as LiteGapps names it ("17.0").
    pub android_version: String,
    /// The Android API level the build is for.
    pub sdk: u32,
    /// The file downloaded.
    pub file: String,
    /// Where it came from.
    pub source: String,
    /// The MD5 digest the file host published for it.
    pub md5: String,
    /// Google Play services' own version, as their manifest names it ("26.26.34"); empty when
    /// it names none.
    #[serde(default)]
    pub services_version: String,
}

impl ServicesPackage {
    fn from_download(package: GappsPackage, services_version: Option<String>) -> ServicesPackage {
        ServicesPackage {
            version: package.version,
            android_version: package.android_version,
            sdk: package.sdk,
            file: package.file,
            source: package.source,
            md5: package.md5,
            services_version: services_version.unwrap_or_default(),
        }
    }
}

impl GappsPackage {
    /// Whether the image made from it is of an older format than this host makes, so that no
    /// boot lays it over the system.
    pub fn outdated(&self) -> bool {
        self.image_format < IMAGE_FORMAT
    }

    /// Whether its image holds the build's own Google Play services on an Android where they do
    /// not work ([`services_sdk`]), as an install from before DSA took them from another build
    /// does. The image is still laid over, but Google Play does not work until it is made again.
    pub fn services_update_needed(&self) -> bool {
        services_sdk(self.sdk).is_some() && self.services.is_none()
    }
}

/// What a build must be for: the Android the user runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    /// LiteGapps' name for the architecture: `x86_64` or `arm64`.
    pub arch: &'static str,
    pub sdk: u32,
}

impl Target {
    /// The build a guest with API level `sdk` and primary ABI `abi` needs, or why there is none.
    pub fn for_guest(sdk: u32, abi: &str) -> Result<Target, String> {
        let arch = match abi {
            "x86_64" => "x86_64",
            "arm64-v8a" => "arm64",
            "" => return Err("Android did not say which processor it runs on".into()),
            other => {
                return Err(format!(
                    "Android runs on {other}, which DSA installs Google Play for only on \
                     x86_64 and arm64-v8a"
                ))
            }
        };
        if !SDKS.contains(&sdk) {
            return Err(format!(
                "Android here has API level {sdk}; DSA installs Google Play for API levels {} \
                 and {}",
                SDKS[0], SDKS[1]
            ));
        }
        Ok(Target { arch, sdk })
    }
}

/// What a boot's bootconfig carries for the Google apps: [`BOOTCONFIG_ON`] while a build is
/// installed whose image is of the format this host makes, with where the image is: on the
/// add-on disk the boot attaches when `on_disk`, else where an older DSA kept it in `/data`.
/// Nothing otherwise.
pub fn bootconfig(installed: Option<&GappsPackage>, on_disk: bool) -> String {
    if installed.is_some_and(|package| !package.outdated()) {
        format!(
            "{BOOTCONFIG_ON}{}",
            crate::addon_disk::image_bootconfig(IMAGE_KEY, on_disk)
        )
    } else {
        String::new()
    }
}

/// The bootconfig for `user`'s next boot, from what their settings record and whether the
/// add-on disk the boot attaches holds the image (`attached`). A record that cannot be read is
/// logged and counts as none, so Android still starts; so does the record of an image an older
/// host made, which is made again once Android runs, or installed again by the user.
pub fn bootconfig_for(
    store: &dyn SettingsStore,
    user: &str,
    attached: &[crate::addon_disk::Addon],
) -> String {
    let package = store.gapps(user).unwrap_or_else(|why| {
        eprintln!("gapps: {why}; starting {user}'s Android without Google's apps");
        None
    });
    if let Some(package) = package.as_ref().filter(|package| package.outdated()) {
        eprintln!(
            "gapps: {user}'s Google apps image (LiteGapps {} {}) was made by an older DSA, in \
             format {} where this one makes {IMAGE_FORMAT}; starting Android without Google's \
             apps",
            package.variant, package.version, package.image_format
        );
    }
    let on_disk = attached.contains(&crate::addon_disk::Addon::Gapps);
    if package.as_ref().is_some_and(|package| !package.outdated()) && !on_disk {
        eprintln!(
            "gapps: {user}'s Google apps image is not on their add-on disk; Android mounts the \
             copy an older DSA kept in /data once more, and the service moves it to the disk"
        );
    }
    bootconfig(package.as_ref(), on_disk)
}

/// Where the Google apps stand in the running guest, as it says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuestGapps {
    /// The image is on the user's add-on disk, for the next start of Android. The host fills
    /// this in from the disk; the guest does not know it.
    pub installed: bool,
    /// An image a DSA from before the add-on disk sent is still on the user's Android disk.
    pub left_on_data: bool,
    /// This boot runs with the image laid over the system.
    pub active: bool,
    /// The guest's API level.
    pub sdk: u32,
    /// The guest's primary ABI.
    pub abi: String,
    /// The ABIs the guest installs apps for, in the order it prefers them.
    pub abilist: String,
    /// The Google Services Framework Android ID, in decimal; empty until there is one.
    pub device_id: String,
}

/// Whether what the user has installed differs from what the running guest booted with, so
/// that it applies only once Android starts again. An image of an older format is never laid
/// over, so a restart does nothing for it.
pub fn restart_needed(installed: Option<&GappsPackage>, guest: Option<&GuestGapps>) -> bool {
    let usable = installed.is_some_and(|package| !package.outdated());
    guest.is_some_and(|guest| guest.active != usable)
}

/// Whether the user must install Google Play again: their package's image is of an older format,
/// or is neither on the add-on disk (`on_disk`) nor, as far as the running guest says, left in
/// its `/data`, and its download was not kept (`kept`), so it cannot be made again.
pub fn reinstall_needed(
    installed: Option<&GappsPackage>,
    on_disk: bool,
    guest: Option<&GuestGapps>,
    kept: bool,
) -> bool {
    let Some(package) = installed else {
        return false;
    };
    let lost = !on_disk && guest.is_some_and(|guest| !guest.left_on_data);
    (package.outdated() || lost) && !kept
}

/// What a boot of a user's Android that reached its desktop needs done for the Google apps,
/// from what their settings record and what the guest says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Upkeep {
    /// Nothing.
    Nothing,
    /// An image an older DSA sent is still on the Android disk, and is of no more use: the user
    /// removed Google Play, or the image is on the add-on disk already. It goes now.
    RemoveImage,
    /// An image an older DSA sent is on the Android disk and not yet on the add-on disk: it is
    /// moved there and then removed from the Android disk.
    MoveImage,
    /// The image is of an older format, or is lost, and the package is kept: it is made again
    /// and put on the add-on disk, and any copy on the Android disk goes.
    Rebuild,
    /// The image is of an older format, or is lost, and the package is not kept: the user
    /// installs Google Play again, as their status says. Any copy on the Android disk, of no
    /// use, goes.
    Reinstall,
    /// The image is on the add-on disk, but holds the build's own Google Play services on an
    /// Android where they do not work ([`GappsPackage::services_update_needed`]), and the
    /// package is kept: the image is made again from it with Google Play services from the
    /// build of the next Android version, which is downloaded. Any copy on the Android disk
    /// goes once it is made.
    ReplaceServices,
}

/// What `user`'s running Android needs, from what their settings record (`installed`), what
/// the guest says, whether the add-on disk holds the image (`on_disk`) and whether the package
/// is kept: see [`Upkeep`].
pub fn upkeep(
    installed: Option<&GappsPackage>,
    guest: &GuestGapps,
    on_disk: bool,
    kept: bool,
) -> Upkeep {
    let Some(package) = installed else {
        return if guest.left_on_data {
            Upkeep::RemoveImage
        } else {
            Upkeep::Nothing
        };
    };
    if !package.outdated() && on_disk {
        if package.services_update_needed() && kept {
            return Upkeep::ReplaceServices;
        }
        return if guest.left_on_data {
            Upkeep::RemoveImage
        } else {
            Upkeep::Nothing
        };
    }
    if !package.outdated() && guest.left_on_data {
        return Upkeep::MoveImage;
    }
    if kept {
        Upkeep::Rebuild
    } else {
        Upkeep::Reinstall
    }
}

/// What an install is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Reading LiteGapps' list of builds.
    Listing,
    /// Downloading the build.
    Downloading,
    /// Downloading the build of the next Android version that Google Play services are taken
    /// from ([`services_sdk`]).
    DownloadingServices,
    /// Checking the build and making its image.
    Building,
    /// Putting the image on the add-on disk.
    Sending,
}

/// News of an install: what it is doing, and how far it has got (`done` of `total` bytes;
/// both 0 when there is nothing to count).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub stage: Stage,
    pub done: u64,
    pub total: u64,
}

/// How often news of bytes is given: every this many bytes, and at the end.
const NEWS_STEP: u64 = 4 << 20;

/// Where the service gets Google Play from, and where it makes it ready.
pub struct Source {
    fetch: Arc<dyn Fetch + Send + Sync>,
    /// LiteGapps' project on its file host ([`listing::PROJECT`]).
    project: String,
    /// The folder downloads and images are made in, a folder of each user's in it; the service
    /// owns it, and nothing stays there once an install ends.
    work_dir: PathBuf,
    /// The folder each user's installed package is kept in, a folder of each user's in it, so
    /// that a later DSA can make its image again in a new format without downloading it. It
    /// must outlast the service, unlike a temporary folder. The build Google Play services are
    /// taken from is never kept there.
    package_dir: PathBuf,
    /// Held for the length of one install, so two do not share the folder or the bandwidth.
    turn: Mutex<()>,
}

/// A build downloaded, checked and made into an image for a user's Android. The image is
/// removed when this is dropped, and so is the download unless it was kept ([`Source::keep`]).
/// The build Google Play services were taken from is gone already.
pub struct Prepared {
    pub package: GappsPackage,
    pub image: PathBuf,
    pub size: u64,
    pub sha256: Vec<u8>,
    pub built: package::Built,
    /// The downloaded package, until it is kept; `None` for an image made from the kept one.
    download: Option<PathBuf>,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.image);
        if let Some(download) = &self.download {
            let _ = std::fs::remove_file(download);
        }
    }
}

/// The build Google Play services are taken from ([`services_sdk`]), downloaded for one image.
/// The file is deleted when this is dropped, which is as soon as the image is made or refused,
/// so no copy of it stays: making the image again downloads it again.
pub struct ServicesDownload {
    path: PathBuf,
    /// What the file host says of it.
    package: GappsPackage,
}

impl Drop for ServicesDownload {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => eprintln!(
                "gapps: deleted LiteGapps' {} now that Google Play services were taken from it; \
                 making the image again downloads it again",
                self.package.file
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!(
                "gapps: {} cannot be deleted ({e}); the service removes it when it starts again",
                self.path.display()
            ),
        }
    }
}

/// Why an image could not be made again from a kept package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebuildError {
    pub why: String,
    /// The kept package itself cannot be used (it is gone, changed or damaged), so the user
    /// must install Google Play again. Otherwise something passing failed, such as a download,
    /// and a later try may succeed.
    pub kept_unusable: bool,
}

impl std::fmt::Display for RebuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

/// Moves `download` to `kept`, copying when it cannot be moved. On a failure nothing is kept.
fn keep_file(download: &Path, kept: &Path) -> Result<(), String> {
    let result = (|| {
        if let Some(dir) = kept.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("{} cannot be made: {e}", dir.display()))?;
        }
        if std::fs::rename(download, kept).is_err() {
            std::fs::copy(download, kept)
                .map_err(|e| format!("{} cannot be written: {e}", kept.display()))?;
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(download);
    if result.is_err() {
        let _ = std::fs::remove_file(kept);
    }
    result
}

impl Source {
    /// Downloads through `fetch` from LiteGapps' project, and makes builds ready in `work_dir`,
    /// where the installed packages are kept too unless [`with_package_dir`](Self::with_package_dir)
    /// names another folder.
    pub fn new(fetch: Arc<dyn Fetch + Send + Sync>, work_dir: impl Into<PathBuf>) -> Source {
        let work_dir = work_dir.into();
        Source {
            fetch,
            project: listing::PROJECT.to_string(),
            package_dir: work_dir.clone(),
            work_dir,
            turn: Mutex::new(()),
        }
    }

    /// Reads the builds from `project` instead, a mirror with the same layout.
    pub fn with_project(mut self, project: &str) -> Source {
        self.project = project.trim_end_matches('/').to_string();
        self
    }

    /// Keeps each user's installed package in `dir`, for a work folder that does not last.
    pub fn with_package_dir(mut self, dir: impl Into<PathBuf>) -> Source {
        self.package_dir = dir.into();
        self
    }

    /// Where `user`'s installed package is kept.
    pub fn kept_package(&self, user: &str) -> Result<PathBuf, String> {
        Ok(self
            .package_dir
            .join(user_file_stem(user)?)
            .join(KEPT_PACKAGE))
    }

    /// Where a development build of this host kept the build Google Play services were taken
    /// from for `user`.
    fn services_kept_before(&self, user: &str) -> Result<PathBuf, String> {
        Ok(self
            .package_dir
            .join(user_file_stem(user)?)
            .join(SERVICES_KEPT_BEFORE))
    }

    /// `user`'s folder in the work folder, made if need be.
    fn user_work_dir(&self, user: &str) -> Result<PathBuf, String> {
        let dir = self.work_dir.join(user_file_stem(user)?);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("{} cannot be made: {e}", dir.display()))?;
        Ok(dir)
    }

    /// Removes what an install or making an image again left in each user's folder when a
    /// service stopped in the middle of it: downloads (among them the build Google Play services
    /// are taken from), images, and what images are made from. Also removes a copy of the build
    /// Google Play services were taken from that a development build of this host kept beside a
    /// kept package. Called as the service starts, while nothing uses the work folder.
    pub fn remove_leftovers(&self) {
        let roots: [(&Path, &[&str], &[&str]); 2] = [
            (&self.work_dir, &WORK_FILES, &WORK_DIRS),
            (&self.package_dir, &[SERVICES_KEPT_BEFORE], &[]),
        ];
        for (root, files, dirs) in roots {
            let Ok(users) = std::fs::read_dir(root) else {
                continue;
            };
            for user in users.flatten() {
                let dir = user.path();
                if !dir.is_dir() {
                    continue;
                }
                for name in files {
                    let path = dir.join(name);
                    if path.is_file() && std::fs::remove_file(&path).is_ok() {
                        eprintln!("gapps: removed {}, left by an earlier run", path.display());
                    }
                }
                for name in dirs {
                    let path = dir.join(name);
                    if path.is_dir() && std::fs::remove_dir_all(&path).is_ok() {
                        eprintln!("gapps: removed {}, left by an earlier run", path.display());
                    }
                }
            }
        }
    }

    /// Whether `user`'s installed package is kept, so its image can be made again.
    pub fn is_kept(&self, user: &str) -> bool {
        self.kept_package(user).is_ok_and(|path| path.is_file())
    }

    /// Keeps the package `prepared` was made from as `user`'s, in place of any kept before, once
    /// its image is on their Android. Only the package for their Android is kept: the build
    /// Google Play services were taken from was deleted once the image was made, and a copy an
    /// earlier build of this host kept goes now.
    pub fn keep(&self, user: &str, prepared: &mut Prepared) -> Result<(), String> {
        let _ = std::fs::remove_file(self.services_kept_before(user)?);
        let Some(download) = prepared.download.take() else {
            return Ok(());
        };
        keep_file(&download, &self.kept_package(user)?)
    }

    /// Removes `user`'s kept package, as removing Google Play does.
    pub fn forget(&self, user: &str) {
        for kept in [self.kept_package(user), self.services_kept_before(user)]
            .into_iter()
            .flatten()
        {
            match std::fs::remove_file(&kept) {
                Ok(()) => eprintln!("gapps: removed {} kept for {user}", kept.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("gapps: {} cannot be removed: {e}", kept.display()),
            }
        }
    }

    /// Checks that the package kept for `user` is still the one recorded as `package`: its MD5
    /// digest must be the one recorded with it. Returns where it is and what it is for.
    fn kept_for(
        &self,
        user: &str,
        package: &GappsPackage,
    ) -> Result<(PathBuf, Target), RebuildError> {
        let unusable = |why: String| RebuildError {
            why,
            kept_unusable: true,
        };
        let kept = self.kept_package(user).map_err(passing)?;
        if !kept.is_file() {
            return Err(unusable(format!(
                "the package {} is no longer kept, so install Google Play again",
                package.file
            )));
        }
        let digest = file_md5(&kept).map_err(passing)?;
        if !digest.eq_ignore_ascii_case(&package.md5) {
            return Err(unusable(format!(
                "the kept package {} has MD5 {digest}, not the {} it was downloaded with",
                kept.display(),
                package.md5
            )));
        }
        let target = Target::for_guest(
            package.sdk,
            match package.arch.as_str() {
                "arm64" => "arm64-v8a",
                other => other,
            },
        )
        .map_err(unusable)?;
        Ok((kept, target))
    }

    /// Makes the image of `user`'s installed `package` again, from the package kept for them,
    /// in the format this host makes: [`download_services_for`](Self::download_services_for)
    /// and then [`rebuild_with`](Self::rebuild_with).
    pub fn rebuild(&self, user: &str, package: &GappsPackage) -> Result<Prepared, RebuildError> {
        let services = self.download_services_for(user, package, &mut |_| {})?;
        self.rebuild_with(user, package, services)
    }

    /// Downloads what making the image of `user`'s installed `package` again needs besides the
    /// kept package: where Google Play services come from another build ([`services_sdk`]), the
    /// newest such build, since none is kept. `None` when nothing is needed. The kept package
    /// is checked first, so nothing is downloaded for one that cannot be used. This holds no
    /// lock, so other installs and rebuilds go on meanwhile.
    pub fn download_services_for(
        &self,
        user: &str,
        package: &GappsPackage,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Option<ServicesDownload>, RebuildError> {
        let (_, target) = self.kept_for(user, package)?;
        let Some(sdk) = services_sdk(target.sdk) else {
            return Ok(None);
        };
        let dir = self.user_work_dir(user).map_err(passing)?;
        self.download_services(&dir, &target, sdk, SERVICES_REBUILD_DOWNLOAD, progress)
            .map(Some)
            .map_err(passing)
    }

    /// Makes the image of `user`'s installed `package` again from the package kept for them,
    /// in the format this host makes, with Google Play services from `services` where they
    /// come from another build ([`download_services_for`](Self::download_services_for)). The
    /// kept file must still be the one downloaded. `services` is deleted once the image is
    /// made or refused.
    pub fn rebuild_with(
        &self,
        user: &str,
        package: &GappsPackage,
        services: Option<ServicesDownload>,
    ) -> Result<Prepared, RebuildError> {
        let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        let (kept, target) = self.kept_for(user, package)?;
        let dir = self.user_work_dir(user).map_err(passing)?;
        let image = dir.join("gapps-system.img");
        let mut package = package.clone();
        let services = match (services_sdk(target.sdk), services) {
            (None, _) => None,
            (Some(_), Some(services)) => Some(services),
            (Some(sdk), None) => {
                return Err(passing(format!(
                    "Google Play services are taken from LiteGapps' build for API level {sdk}, \
                     which was not downloaded"
                )))
            }
        };
        let from_sdk = services_sdk(target.sdk);
        let built = package::build_image_with_services(
            &kept,
            services
                .as_ref()
                .zip(from_sdk)
                .map(|(services, sdk)| (services.path.as_path(), sdk)),
            &target,
            &image,
        );
        // The build Google Play services were taken from goes now, made or not.
        let services = services.map(|services| services.package.clone());
        let built = match built {
            Ok(built) => built,
            // The kept package was made into an image before, so a refusal now comes from the
            // build Google Play services are taken from; the kept one stays.
            Err(why) => {
                return Err(RebuildError {
                    why,
                    kept_unusable: services.is_none(),
                })
            }
        };
        package.services = services.map(|downloaded| {
            ServicesPackage::from_download(downloaded, built.services_version.clone())
        });
        package.image_format = IMAGE_FORMAT;
        measure(package, image, built, None).map_err(passing)
    }

    /// Finds the newest build for `target`'s architecture at API level `sdk`, which Google Play
    /// services are taken from, and downloads it into `dir` as `name`, telling `progress` how
    /// many bytes have arrived of how many. A download that breaks off leaves nothing.
    fn download_services(
        &self,
        dir: &Path,
        target: &Target,
        sdk: u32,
        name: &str,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<ServicesDownload, String> {
        let from = Target {
            arch: target.arch,
            sdk,
        };
        let build = listing::newest(&*self.fetch, &self.project, &from).map_err(|why| {
            format!(
                "{why}; Google Play services are taken from that build, since the ones in the \
                 build for API level {} do not work on this Android",
                target.sdk
            )
        })?;
        let total = build.size;
        let zip = dir.join(name);
        eprintln!(
            "gapps: downloading LiteGapps' {} ({} MB) to take Google Play services from; it is \
             deleted once the image is made",
            build.file,
            total.div_ceil(1 << 20)
        );
        let mut told = 0u64;
        progress(Progress {
            stage: Stage::DownloadingServices,
            done: 0,
            total,
        });
        let package = listing::download(
            &*self.fetch,
            &self.project,
            &from,
            &build,
            &zip,
            &mut |done| {
                if done >= told + NEWS_STEP || done == total {
                    told = done;
                    progress(Progress {
                        stage: Stage::DownloadingServices,
                        done,
                        total,
                    });
                }
            },
        )?;
        Ok(ServicesDownload { path: zip, package })
    }

    /// Finds the newest build for `target`, downloads and checks it, and makes its image for
    /// `user`, telling `progress` how it goes. The download is removed once the image is made.
    pub fn prepare(
        &self,
        user: &str,
        target: &Target,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Prepared, String> {
        let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        let dir = self.user_work_dir(user)?;
        progress(Progress {
            stage: Stage::Listing,
            done: 0,
            total: 0,
        });
        let build = listing::newest(&*self.fetch, &self.project, target)?;
        let total = build.size;
        let zip = dir.join("gapps-download.zip");
        let mut told = 0u64;
        progress(Progress {
            stage: Stage::Downloading,
            done: 0,
            total,
        });
        let package = listing::download(
            &*self.fetch,
            &self.project,
            target,
            &build,
            &zip,
            &mut |done| {
                if done >= told + NEWS_STEP || done == total {
                    told = done;
                    progress(Progress {
                        stage: Stage::Downloading,
                        done,
                        total,
                    });
                }
            },
        )?;
        let services = match services_sdk(target.sdk) {
            None => None,
            Some(sdk) => {
                progress(Progress {
                    stage: Stage::Listing,
                    done: 0,
                    total: 0,
                });
                match self.download_services(&dir, target, sdk, SERVICES_DOWNLOAD, progress) {
                    Ok(services) => Some((services, sdk)),
                    Err(why) => {
                        let _ = std::fs::remove_file(&zip);
                        return Err(why);
                    }
                }
            }
        };
        progress(Progress {
            stage: Stage::Building,
            done: 0,
            total: 0,
        });
        let image = dir.join("gapps-system.img");
        let built = package::build_image_with_services(
            &zip,
            services
                .as_ref()
                .map(|(services, sdk)| (services.path.as_path(), *sdk)),
            target,
            &image,
        );
        // The build Google Play services were taken from goes now, made or not.
        let services = services.map(|(services, _)| services.package.clone());
        let built = match built {
            Ok(built) => built,
            Err(why) => {
                let _ = std::fs::remove_file(&zip);
                return Err(why);
            }
        };
        let mut package = package;
        package.image_format = IMAGE_FORMAT;
        package.services = services.map(|downloaded| {
            ServicesPackage::from_download(downloaded, built.services_version.clone())
        });
        if let Some(services) = &package.services {
            eprintln!(
                "gapps: Google Play services {} come from LiteGapps {} {} for Android {}, since \
                 the ones in the build for Android {} do not work there; everything else comes \
                 from that build",
                if services.services_version.is_empty() {
                    "(no version)"
                } else {
                    services.services_version.as_str()
                },
                package.variant,
                services.version,
                services.android_version,
                package.android_version
            );
        }
        if let Some(unread) = built.unread.first() {
            eprintln!(
                "gapps: {unread} and {} more privileged apps of LiteGapps {} {} have no manifest \
                 DSA could read",
                built.unread.len() - 1,
                package.variant,
                package.version
            );
        }
        measure(package, image, built, Some(zip))
    }
}

/// A [`RebuildError`] for something passing, such as a download, after which a later try may
/// succeed.
fn passing(why: String) -> RebuildError {
    RebuildError {
        why,
        kept_unusable: false,
    }
}

/// The size and SHA-256 digest of the image just made, which `Prepared` then holds. On a failure
/// the image and the download are removed.
fn measure(
    package: GappsPackage,
    image: PathBuf,
    built: package::Built,
    download: Option<PathBuf>,
) -> Result<Prepared, String> {
    let measured = std::fs::metadata(&image)
        .map_err(|e| format!("{} cannot be read: {e}", image.display()))
        .and_then(|metadata| {
            crate::arm_translation::file_sha256(&image).map(|sha| (metadata.len(), sha))
        });
    match measured {
        Ok((size, sha256)) => Ok(Prepared {
            package,
            image,
            size,
            sha256,
            built,
            download,
        }),
        Err(why) => {
            let _ = std::fs::remove_file(&image);
            if let Some(download) = download {
                let _ = std::fs::remove_file(download);
            }
            Err(why)
        }
    }
}

/// The MD5 digest of the file at `path`, in lower-case hexadecimal.
fn file_md5(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("{} cannot be read: {e}", path.display()))?;
    let mut digest = md5::Md5::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("{} cannot be read: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(md5::hex(&digest.finish()))
}

/// A reader that says how many bytes have been read, every [`NEWS_STEP`] bytes and at the end.
pub struct Reporting<'a> {
    inner: &'a mut dyn Read,
    done: u64,
    told: u64,
    report: &'a mut dyn FnMut(u64),
}

impl<'a> Reporting<'a> {
    pub fn new(inner: &'a mut dyn Read, report: &'a mut dyn FnMut(u64)) -> Reporting<'a> {
        Reporting {
            inner,
            done: 0,
            told: 0,
            report,
        }
    }
}

impl Read for Reporting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.done += read as u64;
        if self.done >= self.told + NEWS_STEP || (read == 0 && self.done > self.told) {
            self.told = self.done;
            (self.report)(self.done);
        }
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package() -> GappsPackage {
        GappsPackage {
            variant: "core".into(),
            version: "20261001".into(),
            android_version: "16.0".into(),
            sdk: 36,
            arch: "x86_64".into(),
            file: "LiteGapps-core-x86_64-16.0-20261001-official.zip".into(),
            source: "https://example.com/LiteGapps-core-x86_64-16.0-20261001-official.zip".into(),
            md5: "ea9945a6d63849fa9e51782edfe613a4".into(),
            image_format: IMAGE_FORMAT,
            services: Some(services()),
        }
    }

    fn services() -> ServicesPackage {
        ServicesPackage {
            version: "20261001".into(),
            android_version: "17.0".into(),
            sdk: 37,
            file: "LiteGapps-core-x86_64-17.0-20261001-official.zip".into(),
            source: "https://example.com/LiteGapps-core-x86_64-17.0-20261001-official.zip".into(),
            md5: "0ba555455f04e4a667ebac137fbe4c02".into(),
            services_version: "26.26.34".into(),
        }
    }

    /// An Android 16 install from before Google Play services came from the Android 17 build.
    fn before_services() -> GappsPackage {
        GappsPackage {
            services: None,
            ..package()
        }
    }

    #[test]
    fn fr32_android16_takes_play_services_from_android17_and_android17_from_itself() {
        assert_eq!(services_sdk(36), Some(37));
        assert_eq!(services_sdk(37), None);
        assert!(before_services().services_update_needed());
        assert!(!package().services_update_needed());
        let android17 = GappsPackage {
            sdk: 37,
            android_version: "17.0".into(),
            services: None,
            ..package()
        };
        assert!(!android17.services_update_needed());
        // A record from before this field reads as one without it.
        let recorded = r#"{"variant":"core","version":"20261001","android_version":"16.0",
            "sdk":36,"arch":"x86_64","file":"LiteGapps-core-x86_64-16.0-20261001-official.zip",
            "source":"https://example.com/x.zip","md5":"ea9945a6d63849fa9e51782edfe613a4",
            "image_format":2}"#;
        let old: GappsPackage = serde_json::from_str(recorded).unwrap();
        assert_eq!(old, before_services());
        let written = serde_json::to_string(&package()).unwrap();
        assert_eq!(
            serde_json::from_str::<GappsPackage>(&written).unwrap(),
            package()
        );
    }

    #[test]
    fn fr32_an_android16_install_from_before_is_made_again_with_play_services_from_android17() {
        let none = GuestGapps::default();
        let left = GuestGapps {
            left_on_data: true,
            ..GuestGapps::default()
        };
        // Kept: made again at the start of Android, whether or not a copy is left in /data.
        assert_eq!(
            upkeep(Some(&before_services()), &none, true, true),
            Upkeep::ReplaceServices
        );
        assert_eq!(
            upkeep(Some(&before_services()), &left, true, true),
            Upkeep::ReplaceServices
        );
        // Not kept: the image still works as before, and the status asks for an install.
        assert_eq!(
            upkeep(Some(&before_services()), &none, true, false),
            Upkeep::Nothing
        );
        // An install that already has them needs nothing.
        assert_eq!(upkeep(Some(&package()), &none, true, true), Upkeep::Nothing);
        // An image still in /data is moved first; an image of an older format is made again,
        // which takes Google Play services from the Android 17 build too.
        assert_eq!(
            upkeep(Some(&before_services()), &left, false, true),
            Upkeep::MoveImage
        );
        let old = GappsPackage {
            image_format: 0,
            ..before_services()
        };
        assert_eq!(upkeep(Some(&old), &none, true, true), Upkeep::Rebuild);
    }

    #[test]
    fn fr32_the_bootconfig_lays_the_google_apps_over_only_while_they_are_installed() {
        assert_eq!(bootconfig(None, true), "");
        assert_eq!(
            bootconfig(Some(&package()), true),
            "androidboot.dsa.gapps = \"on\"\nandroidboot.dsa.gapps_image = \"disk\"\n"
        );
        // Until the host has moved it, the image is where an older DSA kept it.
        assert_eq!(
            bootconfig(Some(&package()), false),
            "androidboot.dsa.gapps = \"on\"\nandroidboot.dsa.gapps_image = \"data\"\n"
        );
    }

    #[test]
    fn fr32_a_build_is_chosen_for_the_guests_architecture_and_android_version() {
        assert_eq!(
            Target::for_guest(36, "x86_64"),
            Ok(Target {
                arch: "x86_64",
                sdk: 36
            })
        );
        assert_eq!(
            Target::for_guest(37, "arm64-v8a"),
            Ok(Target {
                arch: "arm64",
                sdk: 37
            })
        );
        assert!(Target::for_guest(35, "x86_64").is_err());
        assert!(Target::for_guest(36, "armeabi-v7a").is_err());
        assert!(Target::for_guest(36, "").is_err());
    }

    #[test]
    fn fr32_a_restart_is_needed_when_the_guest_booted_otherwise() {
        let installed = package();
        let active = GuestGapps {
            installed: true,
            active: true,
            ..GuestGapps::default()
        };
        let inactive = GuestGapps::default();
        assert!(!restart_needed(Some(&installed), None), "nothing known");
        assert!(
            restart_needed(Some(&installed), Some(&inactive)),
            "installed"
        );
        assert!(!restart_needed(Some(&installed), Some(&active)));
        assert!(restart_needed(None, Some(&active)), "removed");
        assert!(!restart_needed(None, Some(&inactive)));
        // An image an older host made is never laid over, so a restart would change nothing.
        let old = GappsPackage {
            image_format: 0,
            ..package()
        };
        assert!(!restart_needed(Some(&old), Some(&inactive)));
    }

    #[test]
    fn fr32_an_image_made_by_an_older_host_is_never_laid_over() {
        // What 0.2.0 recorded: no format, since its image had none.
        let recorded = r#"{"variant":"core","version":"20261001","android_version":"17.0",
            "sdk":37,"arch":"x86_64","file":"LiteGapps-core-x86_64-17.0-20261001-official.zip",
            "source":"https://example.com/x.zip","md5":"ea9945a6d63849fa9e51782edfe613a4"}"#;
        let old: GappsPackage = serde_json::from_str(recorded).unwrap();
        assert_eq!(old.image_format, 0);
        assert!(old.outdated());
        assert_eq!(bootconfig(Some(&old), true), "");
        assert!(!package().outdated());
        let store = crate::settings::MemorySettings::default();
        let disk = [crate::addon_disk::Addon::Gapps];
        store.set_gapps("uid:1000", Some(&old)).unwrap();
        assert_eq!(bootconfig_for(&store, "uid:1000", &disk), "");
        store.set_gapps("uid:1000", Some(&package())).unwrap();
        assert!(bootconfig_for(&store, "uid:1000", &disk).starts_with(BOOTCONFIG_ON));
        // The user is told to install it again only when it cannot be made again.
        assert!(reinstall_needed(Some(&old), true, None, false));
        assert!(!reinstall_needed(Some(&old), true, None, true));
        assert!(!reinstall_needed(Some(&package()), true, None, false));
        assert!(!reinstall_needed(None, false, None, false));
    }

    #[test]
    fn fr32_a_boot_that_reaches_the_desktop_mends_the_google_apps() {
        let old = GappsPackage {
            image_format: 0,
            ..package()
        };
        let left = GuestGapps {
            left_on_data: true,
            ..GuestGapps::default()
        };
        let none = GuestGapps::default();
        assert_eq!(upkeep(None, &left, false, false), Upkeep::RemoveImage);
        assert_eq!(upkeep(None, &none, false, true), Upkeep::Nothing);
        assert_eq!(upkeep(Some(&old), &left, false, true), Upkeep::Rebuild);
        assert_eq!(upkeep(Some(&old), &left, false, false), Upkeep::Reinstall);
        // The add-on disk has the image: nothing stays in /data.
        assert_eq!(
            upkeep(Some(&package()), &left, true, false),
            Upkeep::RemoveImage
        );
        assert_eq!(
            upkeep(Some(&package()), &none, true, false),
            Upkeep::Nothing
        );
    }

    #[test]
    fn fr32_an_image_an_older_dsa_kept_in_data_moves_to_the_addon_disk() {
        let left = GuestGapps {
            left_on_data: true,
            ..GuestGapps::default()
        };
        let none = GuestGapps::default();
        assert_eq!(
            upkeep(Some(&package()), &left, false, false),
            Upkeep::MoveImage
        );
        assert_eq!(
            upkeep(Some(&package()), &left, false, true),
            Upkeep::MoveImage
        );
        // Neither on the disk nor in /data: made again from the kept package, or installed
        // again by the user.
        assert_eq!(
            upkeep(Some(&package()), &none, false, true),
            Upkeep::Rebuild
        );
        assert_eq!(
            upkeep(Some(&package()), &none, false, false),
            Upkeep::Reinstall
        );
        assert!(reinstall_needed(
            Some(&package()),
            false,
            Some(&none),
            false
        ));
        assert!(!reinstall_needed(
            Some(&package()),
            false,
            Some(&left),
            false
        ));
        assert!(
            !reinstall_needed(Some(&package()), false, None, false),
            "Android not asked"
        );
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsa-gapps-mod-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn md5_of(data: &[u8]) -> String {
        let mut digest = md5::Md5::new();
        digest.update(data);
        md5::hex(&digest.finish())
    }

    /// Every file under `dir`, as paths from it with `/` between their parts, sorted.
    fn files_under(dir: &Path) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(root, &path, found);
                } else {
                    let relative = path.strip_prefix(root).unwrap();
                    let parts: Vec<_> = relative
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy().into_owned())
                        .collect();
                    found.push(parts.join("/"));
                }
            }
        }
        let mut found = Vec::new();
        walk(dir, dir, &mut found);
        found.sort();
        found
    }

    /// Serves fixed bodies by URL, as LiteGapps' file host would, and counts what it serves.
    #[derive(Default)]
    struct Served {
        bodies: Mutex<std::collections::HashMap<String, Vec<u8>>>,
        /// How many times each URL was asked for.
        asked: Mutex<std::collections::HashMap<String, usize>>,
        /// URLs whose body breaks off halfway, as a lost connection does.
        broken: Mutex<std::collections::HashSet<String>>,
    }

    impl Served {
        /// How many times `url` was asked for.
        fn asked(&self, url: &str) -> usize {
            self.asked.lock().unwrap().get(url).copied().unwrap_or(0)
        }
    }

    impl Fetch for Served {
        fn fetch(&self, url: &str, out: &mut dyn std::io::Write) -> Result<u64, String> {
            *self
                .asked
                .lock()
                .unwrap()
                .entry(url.to_string())
                .or_insert(0) += 1;
            let body = self
                .bodies
                .lock()
                .unwrap()
                .get(url)
                .cloned()
                .ok_or_else(|| format!("404 for {url}"))?;
            if self.broken.lock().unwrap().contains(url) {
                out.write_all(&body[..body.len() / 2])
                    .map_err(|e| e.to_string())?;
                return Err("the connection was reset".to_string());
            }
            out.write_all(&body).map_err(|e| e.to_string())?;
            Ok(body.len() as u64)
        }
    }

    const PROJECT: &str = "https://example.com/litegapps";

    /// A file host with the Core build for `arch` at `sdk`, `zip`. Returns where it is
    /// downloaded from.
    fn serve(served: &Served, arch: &'static str, sdk: u32, zip: &[u8]) -> String {
        let target = Target { arch, sdk };
        let android = if sdk == 37 { "17.0" } else { "16.0" };
        let path = format!(
            "/litegapps/{arch}/{sdk}/core/2026-10-01/LiteGapps-core-{arch}-{android}-20261001-official.zip"
        );
        let feed = listing::fixture::feed(&[listing::fixture::item(
            &path,
            zip.len() as u64,
            &md5_of(zip),
        )]);
        let build = listing::builds(&feed, &target).remove(0);
        let url = listing::download_url(PROJECT, &target, &build);
        let mut map = served.bodies.lock().unwrap();
        map.insert(listing::listing_url(PROJECT, &target), feed.into_bytes());
        map.insert(url.clone(), zip.to_vec());
        url
    }

    /// A source downloading from `served` into `dir`'s `work` folder and keeping packages in its
    /// `kept` folder.
    fn source_in(served: &Arc<Served>, dir: &Path) -> Source {
        Source::new(served.clone(), dir.join("work"))
            .with_project(PROJECT)
            .with_package_dir(dir.join("kept"))
    }

    /// The kept package of `user` in `dir`, as [`files_under`] names it.
    fn kept_only(user: &str) -> Vec<String> {
        vec![format!(
            "kept/{}/{KEPT_PACKAGE}",
            user_file_stem(user).unwrap()
        )]
    }

    #[test]
    fn fr32_an_old_image_is_made_again_from_the_kept_package() {
        let dir = scratch("rebuild");
        let served = Arc::new(Served::default());
        let zip = package::fixture::sample();
        let services_zip = package::fixture::sample_for("x86_64", 37);
        serve(&served, "x86_64", 36, &zip);
        let services_url = serve(&served, "x86_64", 37, &services_zip);
        let source = source_in(&served, &dir);
        let user = "uid:1000";
        let old = GappsPackage {
            image_format: 0,
            md5: md5_of(&zip),
            services: Some(ServicesPackage {
                md5: md5_of(&services_zip),
                ..services()
            }),
            ..package()
        };
        assert!(!source.is_kept(user));
        let why = source.rebuild(user, &old).err().unwrap();
        assert!(why.kept_unusable);
        assert!(why.why.contains("install Google Play again"), "{why}");
        assert_eq!(
            served.asked(&services_url),
            0,
            "nothing is downloaded for a package that is not kept"
        );

        let kept = source.kept_package(user).unwrap();
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, &zip).unwrap();
        assert!(source.is_kept(user));
        let rebuilt = source.rebuild(user, &old).unwrap();
        assert_eq!(rebuilt.package.image_format, IMAGE_FORMAT);
        assert_eq!(rebuilt.package.md5, old.md5);
        // Google Play services from the Android 17 build, downloaded for this image.
        assert_eq!(served.asked(&services_url), 1);
        let recorded = rebuilt.package.services.clone().expect("recorded");
        assert_eq!(recorded.source, services_url);
        assert_eq!(
            (recorded.sdk, recorded.md5, recorded.services_version),
            (37, md5_of(&services_zip), "26.26.34".to_string())
        );
        assert_eq!(rebuilt.built.services_version.as_deref(), Some("26.26.34"));
        let image = std::fs::read(&rebuilt.image).unwrap();
        let files = crate::erofs::read::files(&image);
        assert!(files.contains_key("product/etc/permissions/dsa-gapps-privapp-permissions.xml"));
        assert_eq!(
            files["product/priv-app/GmsCore/lib/x86_64/libgmscore.so"],
            b"gmscore for 37"
        );
        // That build went as soon as the image was made: only the image and the kept package
        // are on the disk.
        let mut on_disk = kept_only(user);
        on_disk.push(format!(
            "work/{}/gapps-system.img",
            user_file_stem(user).unwrap()
        ));
        on_disk.sort();
        assert_eq!(files_under(&dir), on_disk);
        let made = rebuilt.image.clone();
        drop(rebuilt);
        assert!(!made.exists(), "the image goes once it is sent");
        assert_eq!(files_under(&dir), kept_only(user), "the kept package stays");

        // A kept file that is not the one downloaded is not used, and nothing is downloaded
        // for it.
        std::fs::write(&kept, b"another file").unwrap();
        let why = source.rebuild(user, &old).err().unwrap();
        assert!(why.why.contains("MD5"), "{why}");
        assert!(why.kept_unusable);
        assert_eq!(served.asked(&services_url), 1);

        source.forget(user);
        assert!(!source.is_kept(user));
        assert_eq!(files_under(&dir), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr32_android16_install_downloads_both_builds_and_records_both_sources() {
        let dir = scratch("both");
        let served = Arc::new(Served::default());
        let zip = package::fixture::sample_for("x86_64", 36);
        let services_zip = package::fixture::sample_for("x86_64", 37);
        serve(&served, "x86_64", 36, &zip);
        let services_url = serve(&served, "x86_64", 37, &services_zip);
        let source = source_in(&served, &dir);
        let user = "uid:1000";
        let stem = user_file_stem(user).unwrap();
        let target = Target::for_guest(36, "x86_64").unwrap();
        let mut stages = Vec::new();
        let mut prepared = source
            .prepare(user, &target, &mut |news| {
                if stages.last() != Some(&news.stage) {
                    stages.push(news.stage);
                }
            })
            .unwrap();
        assert_eq!(
            stages,
            [
                Stage::Listing,
                Stage::Downloading,
                Stage::Listing,
                Stage::DownloadingServices,
                Stage::Building
            ]
        );
        assert_eq!(prepared.package.sdk, 36);
        assert_eq!(prepared.package.md5, md5_of(&zip));
        let recorded = prepared.package.services.clone().expect("both sources");
        assert_eq!(recorded.sdk, 37);
        assert_eq!(recorded.android_version, "17.0");
        assert_eq!(recorded.md5, md5_of(&services_zip));
        assert_eq!(recorded.services_version, "26.26.34");
        assert!(recorded.file.contains("17.0"), "{}", recorded.file);
        assert!(!prepared.package.services_update_needed());
        let files = crate::erofs::read::files(&std::fs::read(&prepared.image).unwrap());
        assert_eq!(
            files["product/priv-app/GmsCore/lib/x86_64/libgmscore.so"],
            b"gmscore for 37"
        );
        assert_eq!(served.asked(&services_url), 1);
        // The Android 17 build is gone as soon as the image is made, before the image is even
        // sent: only the Android 16 build and the image wait in the work folder.
        assert_eq!(
            files_under(&dir),
            [
                format!("work/{stem}/gapps-download.zip"),
                format!("work/{stem}/gapps-system.img")
            ]
        );
        source.keep(user, &mut prepared).unwrap();
        drop(prepared);
        // Only the Android 16 build is kept.
        assert_eq!(files_under(&dir), kept_only(user));
        assert_eq!(
            std::fs::read(source.kept_package(user).unwrap()).unwrap(),
            zip
        );

        // Making the image again downloads the Android 17 build again, each time, and deletes
        // it again.
        let installed = GappsPackage {
            md5: md5_of(&zip),
            ..package()
        };
        let before = GappsPackage {
            services: None,
            ..installed.clone()
        };
        for (record, asked) in [(&before, 2), (&installed, 3)] {
            let mut rebuilt = source.rebuild(user, record).unwrap();
            assert_eq!(served.asked(&services_url), asked);
            assert_eq!(
                rebuilt.package.services.as_ref().map(|s| s.md5.clone()),
                Some(md5_of(&services_zip))
            );
            assert_eq!(
                files_under(&dir.join("work")),
                [format!("{stem}/gapps-system.img")]
            );
            source.keep(user, &mut rebuilt).unwrap();
            drop(rebuilt);
            assert_eq!(files_under(&dir), kept_only(user));
        }

        // A download that fails leaves the kept build kept, and nothing else: a later start
        // tries again.
        served.bodies.lock().unwrap().clear();
        let why = source.rebuild(user, &before).err().unwrap();
        assert!(!why.kept_unusable, "{why}");
        assert!(source.is_kept(user));
        assert_eq!(files_under(&dir), kept_only(user));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr32_a_broken_off_download_of_the_api37_package_leaves_nothing() {
        let dir = scratch("broken");
        let served = Arc::new(Served::default());
        let zip = package::fixture::sample_for("x86_64", 36);
        let services_zip = package::fixture::sample_for("x86_64", 37);
        serve(&served, "x86_64", 36, &zip);
        let services_url = serve(&served, "x86_64", 37, &services_zip);
        served.broken.lock().unwrap().insert(services_url.clone());
        let source = source_in(&served, &dir);
        let user = "uid:1000";
        let target = Target::for_guest(36, "x86_64").unwrap();
        // An install: neither build, nor half of one, stays.
        let why = source.prepare(user, &target, &mut |_| {}).err().unwrap();
        assert!(why.contains("reset"), "{why}");
        assert_eq!(served.asked(&services_url), 1);
        assert!(!source.is_kept(user));
        assert_eq!(files_under(&dir), Vec::<String>::new());

        // Making the image again: only the kept build stays.
        let kept = source.kept_package(user).unwrap();
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, &zip).unwrap();
        let installed = GappsPackage {
            md5: md5_of(&zip),
            ..package()
        };
        let why = source.rebuild(user, &installed).err().unwrap();
        assert!(!why.kept_unusable, "{why}");
        assert_eq!(served.asked(&services_url), 2);
        assert_eq!(files_under(&dir), kept_only(user));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr32_what_a_stopped_install_left_goes_when_the_service_starts() {
        let user = "uid:1000";
        let stem = user_file_stem(user).unwrap();
        // The Windows layout, with packages kept apart from the work folder, and the Linux and
        // macOS one, with both in one folder.
        for apart in [true, false] {
            let dir = scratch(if apart { "left-apart" } else { "left-together" });
            let served = Arc::new(Served::default());
            let source = if apart {
                source_in(&served, &dir)
            } else {
                Source::new(served.clone(), dir.join("kept"))
            };
            let work = dir.join(if apart { "work" } else { "kept" }).join(&stem);
            let kept = source.kept_package(user).unwrap();
            for file in [
                work.join("gapps-download.zip"),
                work.join(SERVICES_DOWNLOAD),
                work.join(SERVICES_REBUILD_DOWNLOAD),
                work.join("gapps-system.img"),
                work.join("gapps-system.scan.apk"),
                work.join("gapps-system.services").join("0.part"),
                kept.with_file_name(SERVICES_KEPT_BEFORE),
                kept.clone(),
            ] {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, b"left").unwrap();
            }
            source.remove_leftovers();
            assert_eq!(files_under(&dir), kept_only(user), "apart: {apart}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn fr32_android16_install_is_refused_when_play_services_are_signed_by_someone_else() {
        let dir = scratch("refused");
        let served = Arc::new(Served::default());
        let zip = package::fixture::sample_for("x86_64", 36);
        let services_zip =
            package::fixture::sample_signed("x86_64", 37, package::fixture::OTHER_CERTIFICATE, 35);
        serve(&served, "x86_64", 36, &zip);
        serve(&served, "x86_64", 37, &services_zip);
        let source = source_in(&served, &dir);
        let user = "uid:1000";
        let target = Target::for_guest(36, "x86_64").unwrap();
        let why = source.prepare(user, &target, &mut |_| {}).err().unwrap();
        assert!(
            why.contains("not signed with the same certificate"),
            "{why}"
        );
        // Nothing is kept, and nothing of either build is left anywhere.
        assert!(!source.is_kept(user));
        assert_eq!(files_under(&dir), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
