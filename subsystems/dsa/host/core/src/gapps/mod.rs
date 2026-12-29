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
//! An install recorded before this ([`GappsPackage::services_update_needed`]) is made again the
//! same way at the next start of Android, or when the user installs Google Play again.
//!
//! No build is kept, on any Android version or host: DSA keeps on the disk only what it uses.
//! Every build is deleted as soon as its image is made, whether or not that succeeds
//! ([`Download`]), and a download that breaks off leaves nothing. Whenever the image must be
//! made again (a new image format, a lost image, an install from before that needs other
//! Google Play services), the service downloads the newest builds for the guest's API level and
//! architecture again and records them ([`Source::download_again`]). While it cannot download
//! them, the image the user has stays in use.
//!
//! microG, the open source stand-in, takes the same place on the same disk ([`microg`]): a user has
//! one of the two at most, and which one is what [`GappsPackage::variant`] says ([`Kind`]).
//!
//! ```text
//! image root
//!   product/{app,priv-app,framework}/...             over the same folders of /product
//!   product/etc/{permissions,sysconfig,default-permissions,preferred-apps}/...
//!   system_ext/...                                   the same folders, over /system_ext
//! ```

pub mod listing;
pub mod md5;
pub mod microg;
pub mod package;
pub mod privapp;
pub mod tar;
pub mod xz;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::alt_stores::{PlayPackages, Store, StoreId};
use crate::android_settings::AndroidSettings;
use crate::settings::{user_file_stem, SettingsStore};
use crate::update::store::Fetch;
use crate::wanted_fetch::WhileWanted;

/// The bootconfig line that lays the Google apps over the system for one boot.
pub const BOOTCONFIG_ON: &str = "androidboot.dsa.gapps = \"on\"\n";
/// The same line for an image of microG. The guest lays any image over the same way, and only
/// what is Google's own (its geocoder, its fused location) waits for `on`.
pub const BOOTCONFIG_MICROG: &str = "androidboot.dsa.gapps = \"microg\"\n";
/// The bootconfig key that says where the image is for one boot
/// ([`crate::addon_disk::image_bootconfig`]).
pub const IMAGE_KEY: &str = "gapps_image";
/// The format of the Google apps image this host makes, recorded with the package
/// ([`GappsPackage::image_format`]). A record without one (0) is of an image an older host
/// made: 0.1.9's, which its guest never laid over, and 0.2.0's, which lacks the folders the
/// guest now lays over (an overlay of a folder the image lacks fails) and the privileged
/// permission allowlist ([`privapp`]), without which Android stops at every boot when Google's
/// apps ask for a privileged permission LiteGapps' lists leave out. Such an image is never laid
/// over the system: it is made again from builds downloaded again, or the user installs it
/// again.
///
/// 2: every folder the guest lays over, and an allowlist in each partition.
pub const IMAGE_FORMAT: u32 = 2;
/// What a DSA from before kept in each user's folder once their image was made: the build for
/// their Android, and in a development build, the build Google Play services were taken from.
/// Nothing keeps them now, and a copy found there goes.
const KEPT_BEFORE: [&str; 2] = ["gapps-package.zip", "gapps-services.zip"];
/// The build for the guest, while an install downloads it.
const DOWNLOAD: &str = "gapps-download.zip";
/// The build Google Play services are taken from, while an install downloads it.
const SERVICES_DOWNLOAD: &str = "gapps-services-download.zip";
/// The build for the guest, while making an image again downloads it.
const REBUILD_DOWNLOAD: &str = "gapps-rebuild-download.zip";
/// The build Google Play services are taken from, while making an image again downloads it.
const SERVICES_REBUILD_DOWNLOAD: &str = "gapps-services-rebuild.zip";
/// The image, from when it is made until it is on the add-on disk.
const IMAGE: &str = "gapps-system.img";
/// What an install or making an image again puts in a user's work folder for a while: the
/// downloads, the image, and what the image is made from (see [`package`]). A service that
/// stopped in the middle of one leaves them, and the next one removes them.
const WORK_FILES: [&str; 6] = [
    DOWNLOAD,
    SERVICES_DOWNLOAD,
    REBUILD_DOWNLOAD,
    SERVICES_REBUILD_DOWNLOAD,
    IMAGE,
    "gapps-system.scan.apk",
];
/// The folder Google Play services wait in, taken out of their build, until they go into the
/// image, and the ones microG's release is downloaded into.
const WORK_DIRS: [&str; 3] = ["gapps-system.services", INSTALL.microg, REBUILD.microg];

/// Which stand-in for Google Play services an image holds. Both take the same package names, so a
/// user has one image, of one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    /// Google Play, from LiteGapps' builds.
    #[default]
    GooglePlay,
    /// microG, from its own release.
    Microg,
}

impl Kind {
    /// Its name, for the log and the command line.
    pub fn name(self) -> &'static str {
        match self {
            Kind::GooglePlay => "Google Play",
            Kind::Microg => "microG",
        }
    }

    /// Whether what a user's Android has of the two packages is this one's.
    fn in_android(self, play: &PlayPackages) -> bool {
        match self {
            Kind::GooglePlay => play.other_than_microg(),
            Kind::Microg => play.microg(),
        }
    }
}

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
    /// For microG, a digest of the permissions its two apps ask for, which the image's list
    /// names: a newer release that asks for others needs the image made again. Empty otherwise.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub permissions: String,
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
    /// What it is a build of.
    pub fn kind(&self) -> Kind {
        if self.variant == microg::VARIANT {
            Kind::Microg
        } else {
            Kind::GooglePlay
        }
    }

    /// Whether the image made from it is of an older format than this host makes, so that no
    /// boot lays it over the system.
    pub fn outdated(&self) -> bool {
        self.image_format < IMAGE_FORMAT
    }

    /// Whether its image holds the build's own Google Play services on an Android where they do
    /// not work ([`services_sdk`]), as an install from before DSA took them from another build
    /// does. The image is still laid over, but Google Play does not work until it is made again.
    pub fn services_update_needed(&self) -> bool {
        self.kind() == Kind::GooglePlay
            && services_sdk(self.sdk).is_some()
            && self.services.is_none()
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

/// What a boot's bootconfig carries for the Google apps: [`BOOTCONFIG_ON`] (or
/// [`BOOTCONFIG_MICROG`]) while a build is
/// installed whose image is of the format this host makes, with where the image is: on the
/// add-on disk the boot attaches when `on_disk`, else where an older DSA kept it in `/data`.
/// Nothing otherwise.
pub fn bootconfig(installed: Option<&GappsPackage>, on_disk: bool) -> String {
    let Some(package) = installed.filter(|package| !package.outdated()) else {
        return String::new();
    };
    let which = match package.kind() {
        Kind::GooglePlay => BOOTCONFIG_ON,
        Kind::Microg => BOOTCONFIG_MICROG,
    };
    format!(
        "{which}{}",
        crate::addon_disk::image_bootconfig(IMAGE_KEY, on_disk)
    )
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

/// The packages an earlier image of `removed` left in a user's Android as their own apps, given
/// what it has of the two (`play`). An update over an app of the system lives in the user's data,
/// and Android keeps it as an app of the user's when the system no longer has the app. So both are
/// uninstalled at the first boot without the image; until then they would stand in the way of the
/// other one, which takes the same names.
pub fn left_behind(removed: Kind, play: &PlayPackages) -> Vec<&'static str> {
    [
        (crate::alt_stores::PLAY_SERVICES_PACKAGE, &play.services),
        (crate::alt_stores::PLAY_STORE_PACKAGE, &play.store),
    ]
    .into_iter()
    .filter(|(_, installed)| {
        installed.as_ref().is_some_and(|package| {
            crate::alt_stores::microg_signed(package) == (removed == Kind::Microg)
        })
    })
    .map(|(package, _)| package)
    .collect()
}

/// What the image laid over the running Android holds, from what it has of the two packages
/// (`play`). An Android that could not say is taken to run what is installed.
pub fn active_kind(installed: Option<&GappsPackage>, play: Option<&PlayPackages>) -> Kind {
    match play {
        Some(play) if Kind::Microg.in_android(play) => Kind::Microg,
        Some(play) if Kind::GooglePlay.in_android(play) => Kind::GooglePlay,
        _ => installed.map(GappsPackage::kind).unwrap_or_default(),
    }
}

/// Whether the user's Google apps wait for the image to be made again and it could not be
/// (`not_made`): their package's image is of an older format, or is neither on the add-on disk
/// (`on_disk`) nor, as far as the running guest says, left in its `/data`, so Android starts
/// without Google's apps. `not_made` holds when the service tried and could not download the
/// builds again or make the image of them (it tries again later), or cannot make it at all.
/// Installing Google Play makes it at once.
pub fn reinstall_needed(
    installed: Option<&GappsPackage>,
    on_disk: bool,
    guest: Option<&GuestGapps>,
    not_made: bool,
) -> bool {
    let Some(package) = installed else {
        return false;
    };
    let lost = !on_disk && guest.is_some_and(|guest| !guest.left_on_data);
    (package.outdated() || lost) && not_made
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
    /// The image is of an older format, or is lost: the newest builds for the guest are
    /// downloaded again, the image is made of them and put on the add-on disk, and any copy on
    /// the Android disk goes.
    Rebuild,
    /// The image is of an older format, or is lost, and the service cannot make it again (it
    /// cannot download, or the guest runs an Android no build is for): the user installs
    /// Google Play again, as their status says. Any copy on the Android disk, of no use, goes.
    Reinstall,
    /// The image is on the add-on disk, but holds the build's own Google Play services on an
    /// Android where they do not work ([`GappsPackage::services_update_needed`]): the newest
    /// builds for the guest and of the next Android version are downloaded again, and the image
    /// is made of them with Google Play services from the latter. Until then the image stays
    /// in use. Any copy on the Android disk goes once it is made.
    ReplaceServices,
}

/// What `user`'s running Android needs, from what their settings record (`installed`), what
/// the guest says, whether the add-on disk holds the image (`on_disk`) and whether the service
/// can make the image again (`can_rebuild`: it downloads builds, and the guest runs an Android
/// a build is for): see [`Upkeep`].
pub fn upkeep(
    installed: Option<&GappsPackage>,
    guest: &GuestGapps,
    on_disk: bool,
    can_rebuild: bool,
) -> Upkeep {
    let Some(package) = installed else {
        return if guest.left_on_data {
            Upkeep::RemoveImage
        } else {
            Upkeep::Nothing
        };
    };
    if !package.outdated() && on_disk {
        if package.services_update_needed() && can_rebuild {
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
    if can_rebuild {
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
    /// owns it, and nothing stays there once an install or a rebuild ends.
    work_dir: PathBuf,
    /// The folder where a DSA from before kept each user's downloaded builds, a folder of each
    /// user's in it ([`KEPT_BEFORE`]). Nothing is kept there now, and what is found there goes
    /// as the service starts ([`Source::remove_leftovers`]).
    old_package_dir: PathBuf,
    /// microG, with its release and the certificate it is signed with.
    microg: Store,
    /// See [`MICROG_UPDATES_AT_START`].
    microg_updates_at_start: bool,
    /// Held while an install runs and while an image is made, so two do not share the folder.
    turn: Mutex<()>,
}

/// A build downloaded, checked and made into an image for a user's Android. The builds it was
/// made from are gone already, and the image is removed when this is dropped.
pub struct Prepared {
    pub package: GappsPackage,
    pub image: PathBuf,
    pub size: u64,
    pub sha256: Vec<u8>,
    pub built: package::Built,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.image);
    }
}

/// One build, downloaded for one image. The file is deleted when this is dropped, which is as
/// soon as the image is made or refused, so no copy of it stays: making the image again
/// downloads it again.
pub struct Download {
    path: PathBuf,
    /// What the file host says of it.
    package: GappsPackage,
}

impl Drop for Download {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => eprintln!(
                "gapps: deleted LiteGapps' {} now that the image is made or refused; making the \
                 image again downloads it again",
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

/// What making one image needs downloaded: the newest build for the guest, and where Google
/// Play services come from another build ([`services_sdk`]), the newest of that one too. Both
/// files are deleted when this is dropped.
pub struct Downloaded {
    target: Target,
    files: Files,
}

enum Files {
    LiteGapps {
        build: Download,
        /// The build Google Play services are taken from, with its API level.
        services: Option<(Box<Download>, u32)>,
    },
    Microg(microg::Release),
}

impl Downloaded {
    /// The build for the guest, as the file host describes it.
    pub fn package(&self) -> &GappsPackage {
        match &self.files {
            Files::LiteGapps { build, .. } => &build.package,
            Files::Microg(release) => &release.package,
        }
    }

    /// The build Google Play services are taken from, as the file host describes it.
    pub fn services(&self) -> Option<&GappsPackage> {
        match &self.files {
            Files::LiteGapps { services, .. } => {
                services.as_ref().map(|(services, _)| &services.package)
            }
            Files::Microg(_) => None,
        }
    }

    /// microG's APKs, when that is what was downloaded.
    pub fn microg(&self) -> Option<&microg::Release> {
        match &self.files {
            Files::Microg(release) => Some(release),
            Files::LiteGapps { .. } => None,
        }
    }
}

/// Why an image could not be made again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebuildError {
    /// A build could not be downloaded: there is no connection, the file host failed, or its
    /// list has no build for this Android. Nothing changed, and a later try may succeed.
    Download(String),
    /// The builds were downloaded, but no image could be made of them. They are deleted
    /// already.
    Build(String),
}

impl std::fmt::Display for RebuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RebuildError::Download(why) | RebuildError::Build(why) => f.write_str(why),
        }
    }
}

/// The names the builds are downloaded under in a user's work folder.
struct Names {
    build: &'static str,
    services: &'static str,
    /// The folder microG's release goes into.
    microg: &'static str,
}

/// An install's downloads.
const INSTALL: Names = Names {
    build: DOWNLOAD,
    services: SERVICES_DOWNLOAD,
    microg: "microg-download",
};
/// The downloads for making an image again, which run without the install's lock and so never
/// share an install's names.
const REBUILD: Names = Names {
    build: REBUILD_DOWNLOAD,
    services: SERVICES_REBUILD_DOWNLOAD,
    microg: "microg-rebuild-download",
};

/// Whether each start of Android that has microG in its system looks for a newer microG and installs
/// it. Off: a newer one comes when the user installs microG again. This is the one place that
/// decides it.
const MICROG_UPDATES_AT_START: bool = false;

impl Source {
    /// Downloads through `fetch` from LiteGapps' project, and makes builds ready in `work_dir`.
    pub fn new(fetch: Arc<dyn Fetch + Send + Sync>, work_dir: impl Into<PathBuf>) -> Source {
        let work_dir = work_dir.into();
        Source {
            fetch,
            project: listing::PROJECT.to_string(),
            old_package_dir: work_dir.clone(),
            work_dir,
            microg: StoreId::MicroG.store(),
            microg_updates_at_start: MICROG_UPDATES_AT_START,
            turn: Mutex::new(()),
        }
    }

    /// Reads the builds from `project` instead, a mirror with the same layout.
    pub fn with_project(mut self, project: &str) -> Source {
        self.project = project.trim_end_matches('/').to_string();
        self
    }

    /// Takes microG as `store` describes it, whose certificate is a test's.
    #[cfg(any(test, feature = "conformance"))]
    pub fn with_microg(mut self, store: Store) -> Source {
        self.microg = store;
        self
    }

    /// Looks for a newer microG at each start of Android, whatever DSA does by itself.
    #[cfg(any(test, feature = "conformance"))]
    pub fn with_microg_updates_at_start(mut self) -> Source {
        self.microg_updates_at_start = true;
        self
    }

    /// Whether each start of Android looks for a newer microG.
    pub fn microg_updates_at_start(&self) -> bool {
        self.microg_updates_at_start
    }

    /// Whether microG's newest release holds something newer than what Android has (`play`).
    pub fn microg_is_newer(&self, play: &PlayPackages) -> Result<bool, String> {
        microg::is_newer(&self.microg, &*self.fetch, play)
    }

    /// Names `dir` as where a DSA from before kept each user's downloaded builds, when that is
    /// not the work folder, so that what it kept there goes as the service starts.
    pub fn with_old_package_dir(mut self, dir: impl Into<PathBuf>) -> Source {
        self.old_package_dir = dir.into();
        self
    }

    /// `user`'s folder in the work folder, made if need be.
    fn user_work_dir(&self, user: &str) -> Result<PathBuf, String> {
        let dir = self.work_dir.join(user_file_stem(user)?);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("{} cannot be made: {e}", dir.display()))?;
        Ok(dir)
    }

    /// Removes every build and image left in each user's folder: what an install or making an
    /// image again left when a service stopped in the middle of it, and the builds a DSA from
    /// before kept after it made their image. A user's folder that is then empty goes too.
    /// Called as the service starts, while nothing uses those folders.
    pub fn remove_leftovers(&self) {
        let mut roots = vec![&self.work_dir];
        if self.old_package_dir != self.work_dir {
            roots.push(&self.old_package_dir);
        }
        for root in roots {
            let Ok(users) = std::fs::read_dir(root) else {
                continue;
            };
            for user in users.flatten() {
                let dir = user.path();
                if !dir.is_dir() {
                    continue;
                }
                for name in WORK_FILES.iter().chain(KEPT_BEFORE.iter()) {
                    let path = dir.join(name);
                    if path.is_file() && std::fs::remove_file(&path).is_ok() {
                        eprintln!(
                            "gapps: removed {}, which an earlier run left; nothing is kept once \
                             an image is made",
                            path.display()
                        );
                    }
                }
                for name in WORK_DIRS {
                    let path = dir.join(name);
                    if path.is_dir() && std::fs::remove_dir_all(&path).is_ok() {
                        eprintln!("gapps: removed {}, left by an earlier run", path.display());
                    }
                }
                // Only an empty folder can be removed, so nothing else of the user's goes.
                let _ = std::fs::remove_dir(&dir);
            }
        }
    }

    /// Finds the newest build for `from` and downloads it into `dir` as `name`, telling
    /// `progress` how many bytes have arrived of how many, as `stage`. A download that breaks
    /// off leaves nothing.
    fn download_build(
        &self,
        fetch: &dyn Fetch,
        dir: &Path,
        from: &Target,
        name: &str,
        stage: Stage,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Download, String> {
        let build = listing::newest(fetch, &self.project, from)?;
        let total = build.size;
        let zip = dir.join(name);
        eprintln!(
            "gapps: downloading LiteGapps' {} ({} MB){}; it is deleted once the image is made",
            build.file,
            total.div_ceil(1 << 20),
            if stage == Stage::DownloadingServices {
                " to take Google Play services from"
            } else {
                ""
            }
        );
        let mut told = 0u64;
        progress(Progress {
            stage,
            done: 0,
            total,
        });
        let package = listing::download(fetch, &self.project, from, &build, &zip, &mut |done| {
            if done >= told + NEWS_STEP || done == total {
                told = done;
                progress(Progress { stage, done, total });
            }
        })?;
        Ok(Download { path: zip, package })
    }

    /// Downloads the newest build of `kind` for `target` into `user`'s work folder under `names`,
    /// and where Google Play services come from another build ([`services_sdk`]), the newest of that
    /// one too. When either fails, nothing of either stays.
    fn download_all(
        &self,
        fetch: &dyn Fetch,
        user: &str,
        kind: Kind,
        target: &Target,
        names: &Names,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Downloaded, String> {
        let dir = self.user_work_dir(user)?;
        if kind == Kind::Microg {
            let into = dir.join(names.microg);
            let release = microg::download(&self.microg, fetch, target, &into, progress)?;
            return Ok(Downloaded {
                target: *target,
                files: Files::Microg(release),
            });
        }
        progress(Progress {
            stage: Stage::Listing,
            done: 0,
            total: 0,
        });
        let build = self.download_build(
            fetch,
            &dir,
            target,
            names.build,
            Stage::Downloading,
            progress,
        )?;
        let services = match services_sdk(target.sdk) {
            None => None,
            Some(sdk) => {
                progress(Progress {
                    stage: Stage::Listing,
                    done: 0,
                    total: 0,
                });
                let from = Target {
                    arch: target.arch,
                    sdk,
                };
                // On a failure `build` is dropped here, which deletes it.
                let services = self
                    .download_build(
                        fetch,
                        &dir,
                        &from,
                        names.services,
                        Stage::DownloadingServices,
                        progress,
                    )
                    .map_err(|why| {
                        format!(
                            "{why}; Google Play services are taken from that build, since the \
                             ones in the build for API level {} do not work on this Android",
                            target.sdk
                        )
                    })?;
                Some((Box::new(services), sdk))
            }
        };
        Ok(Downloaded {
            target: *target,
            files: Files::LiteGapps { build, services },
        })
    }

    /// Makes the image of `downloaded` in `user`'s work folder, and deletes the builds as soon
    /// as it is made or refused. The caller holds [`turn`](Self::turn).
    fn build(
        &self,
        user: &str,
        downloaded: Downloaded,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Prepared, String> {
        let dir = self.user_work_dir(user)?;
        progress(Progress {
            stage: Stage::Building,
            done: 0,
            total: 0,
        });
        let image = dir.join(IMAGE);
        let built = match &downloaded.files {
            Files::LiteGapps { build, services } => package::build_image_with_services(
                &build.path,
                services
                    .as_ref()
                    .map(|(services, sdk)| (services.path.as_path(), *sdk)),
                &downloaded.target,
                &image,
            ),
            Files::Microg(release) => microg::build_image(release, &downloaded.target, &image),
        };
        let mut package = downloaded.package().clone();
        let services = downloaded.services().cloned();
        // Both builds go now, made or not: nothing of them is kept.
        drop(downloaded);
        let built = match built {
            Ok(built) => built,
            Err(why) => {
                let _ = std::fs::remove_file(&image);
                return Err(why);
            }
        };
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
        measure(package, image, built)
    }

    /// Finds the newest build for `target`, downloads and checks it, and makes its image for
    /// `user`, telling `progress` how it goes. The downloads are deleted once the image is
    /// made or refused.
    pub fn prepare(
        &self,
        user: &str,
        target: &Target,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Prepared, String> {
        self.prepare_while(user, Kind::GooglePlay, target, &|| true, progress)
    }

    /// [`prepare`](Self::prepare) for either `kind`, while `wanted` says yes: once whoever asked is
    /// gone, the download ends and no image is made.
    pub fn prepare_while(
        &self,
        user: &str,
        kind: Kind,
        target: &Target,
        wanted: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Prepared, String> {
        let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        let downloaded = self.download_while(user, kind, target, wanted, progress)?;
        self.build(user, downloaded, progress)
    }

    /// Downloads microG's newest release for `target` for an install and checks it. The caller
    /// installs it over the microG the running Android has, or makes the image of it
    /// ([`rebuild_with`](Self::rebuild_with)), or both. The download ends once `wanted` says no.
    pub fn download_microg(
        &self,
        user: &str,
        target: &Target,
        wanted: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Downloaded, String> {
        self.download_while(user, Kind::Microg, target, wanted, progress)
    }

    /// Downloads what an install of `kind` needs, while `wanted` says yes.
    fn download_while(
        &self,
        user: &str,
        kind: Kind,
        target: &Target,
        wanted: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Downloaded, String> {
        let fetch = WhileWanted {
            inner: &*self.fetch,
            wanted,
        };
        let downloaded = self.download_all(&fetch, user, kind, target, &INSTALL, progress)?;
        if !wanted() {
            return Err(format!("nobody waits for {} any more", kind.name()));
        }
        Ok(downloaded)
    }

    /// Downloads again what making `user`'s image again needs, since nothing is kept once an
    /// image is made: the newest build of `kind` for `target` (the guest's API level and architecture),
    /// and where Google Play services come from another build, the newest of that one. This
    /// holds no lock, so installs and other rebuilds go on meanwhile; then
    /// [`rebuild_with`](Self::rebuild_with) makes the image.
    pub fn download_again(
        &self,
        user: &str,
        kind: Kind,
        target: &Target,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Downloaded, String> {
        self.download_all(&*self.fetch, user, kind, target, &REBUILD, progress)
    }

    /// Makes `user`'s image again from `downloaded` ([`download_again`](Self::download_again)),
    /// in the format this host makes. The record it returns names the builds just downloaded,
    /// which may be newer than the ones the image was first made from. They are deleted once the
    /// image is made or refused.
    pub fn rebuild_with(&self, user: &str, downloaded: Downloaded) -> Result<Prepared, String> {
        let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        self.build(user, downloaded, &mut |_| {})
    }

    /// [`download_again`](Self::download_again) and then [`rebuild_with`](Self::rebuild_with).
    pub fn rebuild(&self, user: &str, target: &Target) -> Result<Prepared, RebuildError> {
        let downloaded = self
            .download_again(user, Kind::GooglePlay, target, &mut |_| {})
            .map_err(RebuildError::Download)?;
        self.rebuild_with(user, downloaded)
            .map_err(RebuildError::Build)
    }
}

/// The size and SHA-256 digest of the image just made, which `Prepared` then holds. On a failure
/// the image is removed.
fn measure(
    package: GappsPackage,
    image: PathBuf,
    built: package::Built,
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
        }),
        Err(why) => {
            let _ = std::fs::remove_file(&image);
            Err(why)
        }
    }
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
            permissions: String::new(),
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
            "source":"https://example.com/LiteGapps-core-x86_64-16.0-20261001-official.zip",
            "md5":"ea9945a6d63849fa9e51782edfe613a4","image_format":2}"#;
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
        // Made again from builds downloaded again at the start of Android, whether or not a
        // copy is left in /data.
        assert_eq!(
            upkeep(Some(&before_services()), &none, true, true),
            Upkeep::ReplaceServices
        );
        assert_eq!(
            upkeep(Some(&before_services()), &left, true, true),
            Upkeep::ReplaceServices
        );
        // When the service cannot make it again, the image still works as before, and the
        // status asks for an install.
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
        // The user is told to install it again only when the service could not make it again.
        assert!(reinstall_needed(Some(&old), true, None, true));
        assert!(!reinstall_needed(Some(&old), true, None, false));
        assert!(!reinstall_needed(Some(&package()), true, None, true));
        assert!(!reinstall_needed(None, false, None, true));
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
        // Neither on the disk nor in /data: made again from builds downloaded again, or
        // installed again by the user when the service cannot.
        assert_eq!(
            upkeep(Some(&package()), &none, false, true),
            Upkeep::Rebuild
        );
        assert_eq!(
            upkeep(Some(&package()), &none, false, false),
            Upkeep::Reinstall
        );
        assert!(reinstall_needed(Some(&package()), false, Some(&none), true));
        assert!(
            !reinstall_needed(Some(&package()), false, Some(&none), false),
            "being made again"
        );
        assert!(!reinstall_needed(
            Some(&package()),
            false,
            Some(&left),
            true
        ));
        assert!(
            !reinstall_needed(Some(&package()), false, None, true),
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

    /// A file host with the Core build for `arch` at `sdk`, `zip`, dated 2026-10-01. Returns
    /// where it is downloaded from.
    fn serve(served: &Served, arch: &'static str, sdk: u32, zip: &[u8]) -> String {
        serve_dated(served, arch, sdk, zip, "2026-10-01")
    }

    /// A file host whose newest Core build for `arch` at `sdk` is `zip`, dated `date`
    /// (yyyy-mm-dd), in place of any it listed before. Returns where it is downloaded from.
    fn serve_dated(
        served: &Served,
        arch: &'static str,
        sdk: u32,
        zip: &[u8],
        date: &str,
    ) -> String {
        let target = Target { arch, sdk };
        let android = if sdk == 37 { "17.0" } else { "16.0" };
        let day = date.replace('-', "");
        let path = format!(
            "/litegapps/{arch}/{sdk}/core/{date}/LiteGapps-core-{arch}-{android}-{day}-official.zip"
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

    /// A source downloading from `served` into `dir`'s `work` folder, with `dir`'s `kept`
    /// folder where a DSA from before kept packages.
    fn source_in(served: &Arc<Served>, dir: &Path) -> Source {
        Source::new(served.clone(), dir.join("work"))
            .with_project(PROJECT)
            .with_old_package_dir(dir.join("kept"))
    }

    /// The image waiting in `user`'s work folder, as [`files_under`] names it from `dir`.
    fn image_only(user: &str) -> Vec<String> {
        vec![format!("work/{}/{IMAGE}", user_file_stem(user).unwrap())]
    }

    const X86_36: Target = Target {
        arch: "x86_64",
        sdk: 36,
    };

    #[test]
    fn fr32_nothing_is_kept_after_an_install_on_any_android() {
        for sdk in SDKS {
            let dir = scratch(&format!("install-{sdk}"));
            let served = Arc::new(Served::default());
            let zip = package::fixture::sample_for("x86_64", sdk);
            // Android 16 also takes the Android 17 build, for Google Play services. On Android
            // 17 that build is the guest's own, at the same address.
            let services_url = (sdk == 36).then(|| {
                let services_zip = package::fixture::sample_for("x86_64", 37);
                serve(&served, "x86_64", 37, &services_zip)
            });
            let url = serve(&served, "x86_64", sdk, &zip);
            let source = source_in(&served, &dir);
            let user = "uid:1000";
            let target = Target::for_guest(sdk, "x86_64").unwrap();
            let prepared = source.prepare(user, &target, &mut |_| {}).unwrap();
            assert_eq!(prepared.package.sdk, sdk);
            // Each build was downloaded once and is gone as soon as the image is made, before
            // the image is even sent: only the image waits in the work folder. On Android 17
            // the build is not downloaded a second time for Google Play services.
            assert_eq!(served.asked(&url), 1, "API level {sdk}");
            if let Some(services_url) = services_url {
                assert_eq!(
                    served.asked(&services_url),
                    1,
                    "the Android 17 build is downloaded for Android 16"
                );
            }
            assert_eq!(files_under(&dir), image_only(user), "API level {sdk}");
            drop(prepared);
            assert_eq!(files_under(&dir), Vec::<String>::new(), "API level {sdk}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn fr32_making_the_image_again_downloads_the_newest_builds_and_records_them() {
        let dir = scratch("rebuild");
        let served = Arc::new(Served::default());
        let zip = package::fixture::sample();
        let services_zip = package::fixture::sample_for("x86_64", 37);
        serve(&served, "x86_64", 36, &zip);
        serve(&served, "x86_64", 37, &services_zip);
        let source = source_in(&served, &dir);
        let user = "uid:1000";
        // The install's image goes with the `Prepared` that holds it, at the end of this
        // statement: shadowing it with its package would keep it alive to the end of the test.
        let installed = source
            .prepare(user, &X86_36, &mut |_| {})
            .unwrap()
            .package
            .clone();
        assert_eq!(files_under(&dir), Vec::<String>::new());

        // LiteGapps has published newer builds since: making the image again (a new format, a
        // lost image, an install from before) downloads those, with nothing kept to use.
        let newer =
            package::fixture::sample_signed("x86_64", 36, package::fixture::GOOGLE_CERTIFICATE, 30);
        let newer_services =
            package::fixture::sample_signed("x86_64", 37, package::fixture::GOOGLE_CERTIFICATE, 34);
        let newer_url = serve_dated(&served, "x86_64", 36, &newer, "2026-11-01");
        let newer_services_url = serve_dated(&served, "x86_64", 37, &newer_services, "2026-11-01");
        let rebuilt = source.rebuild(user, &X86_36).unwrap();
        assert_eq!(served.asked(&newer_url), 1);
        assert_eq!(served.asked(&newer_services_url), 1);
        // The record names the builds just downloaded.
        let recorded = &rebuilt.package;
        assert_eq!(recorded.image_format, IMAGE_FORMAT);
        assert_eq!(
            (recorded.version.as_str(), recorded.source.as_str()),
            ("20261101", newer_url.as_str())
        );
        assert_eq!(recorded.md5, md5_of(&newer));
        assert_ne!(recorded.md5, installed.md5);
        let services = recorded
            .services
            .clone()
            .expect("both sources are recorded");
        assert_eq!(
            (services.version.as_str(), services.source.as_str()),
            ("20261101", newer_services_url.as_str())
        );
        assert_eq!(services.md5, md5_of(&newer_services));
        assert_eq!(services.services_version, "26.26.34");
        let image = std::fs::read(&rebuilt.image).unwrap();
        let files = crate::erofs::read::files(&image);
        assert!(files.contains_key("product/etc/permissions/dsa-gapps-privapp-permissions.xml"));
        assert_eq!(
            files["product/priv-app/GmsCore/lib/x86_64/libgmscore.so"],
            b"gmscore for 37"
        );
        // Both builds went as soon as the image was made.
        assert_eq!(files_under(&dir), image_only(user));
        drop(rebuilt);
        assert_eq!(files_under(&dir), Vec::<String>::new());

        // Each time again.
        let again = source.rebuild(user, &X86_36).unwrap();
        assert_eq!(served.asked(&newer_url), 2);
        assert_eq!(served.asked(&newer_services_url), 2);
        drop(again);
        assert_eq!(files_under(&dir), Vec::<String>::new());

        // On Android 17 only the build for it is downloaded, and no second source recorded. It
        // is a newer one again, at an address not asked for before, so the count is its own.
        let android17 = package::fixture::sample_for("x86_64", 37);
        let url17 = serve_dated(&served, "x86_64", 37, &android17, "2026-12-01");
        let target17 = Target::for_guest(37, "x86_64").unwrap();
        let rebuilt = source.rebuild(user, &target17).unwrap();
        assert_eq!(served.asked(&url17), 1);
        assert_eq!(rebuilt.package.services, None);
        drop(rebuilt);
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
        let mut stages = Vec::new();
        let prepared = source
            .prepare(user, &X86_36, &mut |news| {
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
        // Neither build waits for the image to be sent.
        assert_eq!(files_under(&dir), image_only(user));
        drop(prepared);
        assert_eq!(files_under(&dir), Vec::<String>::new());

        // A download that fails while making the image again leaves nothing, and says it was
        // the download, so a later try may succeed.
        served.bodies.lock().unwrap().clear();
        match source.rebuild(user, &X86_36) {
            Err(RebuildError::Download(why)) => assert!(why.contains("404"), "{why}"),
            other => panic!("expected a failed download, got {:?}", other.err()),
        }
        assert_eq!(files_under(&dir), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr32_a_broken_off_download_of_the_api37_package_leaves_nothing() {
        let dir = scratch("broken");
        let served = Arc::new(Served::default());
        let zip = package::fixture::sample_for("x86_64", 36);
        let services_zip = package::fixture::sample_for("x86_64", 37);
        let url = serve(&served, "x86_64", 36, &zip);
        let services_url = serve(&served, "x86_64", 37, &services_zip);
        served.broken.lock().unwrap().insert(services_url.clone());
        let source = source_in(&served, &dir);
        let user = "uid:1000";
        // An install: neither build, nor half of one, stays.
        let why = source.prepare(user, &X86_36, &mut |_| {}).err().unwrap();
        assert!(why.contains("reset"), "{why}");
        assert_eq!(served.asked(&services_url), 1);
        assert_eq!(files_under(&dir), Vec::<String>::new());

        // Making the image again: the same.
        match source.rebuild(user, &X86_36) {
            Err(RebuildError::Download(why)) => assert!(why.contains("reset"), "{why}"),
            other => panic!("expected a failed download, got {:?}", other.err()),
        }
        assert_eq!(served.asked(&services_url), 2);
        assert_eq!(files_under(&dir), Vec::<String>::new());

        // And when the build for Android 16 itself breaks off.
        served.broken.lock().unwrap().insert(url.clone());
        assert!(source.rebuild(user, &X86_36).is_err());
        assert_eq!(served.asked(&services_url), 2, "not reached");
        assert_eq!(files_under(&dir), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr32_what_a_stopped_install_or_an_earlier_dsa_left_goes_when_the_service_starts() {
        let user = "uid:1000";
        let stem = user_file_stem(user).unwrap();
        // The Windows layout, where a DSA from before kept packages apart from the work folder,
        // and the Linux and macOS one, with both in one folder.
        for apart in [true, false] {
            let dir = scratch(if apart { "left-apart" } else { "left-together" });
            let served = Arc::new(Served::default());
            let source = if apart {
                source_in(&served, &dir)
            } else {
                Source::new(served.clone(), dir.join("kept"))
            };
            let work = dir.join(if apart { "work" } else { "kept" }).join(&stem);
            let kept = dir.join("kept").join(&stem);
            let mut left: Vec<PathBuf> = WORK_FILES.iter().map(|name| work.join(name)).collect();
            left.push(work.join("gapps-system.services").join("0.part"));
            // What a DSA from before kept once the image was made: the Android 16 build, and in
            // a development build, the Android 17 one too.
            left.extend(KEPT_BEFORE.iter().map(|name| kept.join(name)));
            for file in &left {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, b"left").unwrap();
            }
            source.remove_leftovers();
            assert_eq!(files_under(&dir), Vec::<String>::new(), "apart: {apart}");
            assert!(!work.exists() && !kept.exists(), "apart: {apart}");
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
        let services_url = serve(&served, "x86_64", 37, &services_zip);
        let source = source_in(&served, &dir);
        let user = "uid:1000";
        let why = source.prepare(user, &X86_36, &mut |_| {}).err().unwrap();
        assert!(
            why.contains("not signed with the same certificate"),
            "{why}"
        );
        // Nothing of either build is left anywhere.
        assert_eq!(files_under(&dir), Vec::<String>::new());

        // Making the image again is refused the same way after both downloads, which are gone.
        match source.rebuild(user, &X86_36) {
            Err(RebuildError::Build(why)) => {
                assert!(
                    why.contains("not signed with the same certificate"),
                    "{why}"
                )
            }
            other => panic!("expected a refused build, got {:?}", other.err()),
        }
        assert_eq!(served.asked(&services_url), 2);
        assert_eq!(files_under(&dir), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn microg() -> GappsPackage {
        GappsPackage {
            variant: microg::VARIANT.into(),
            services: None,
            permissions: "asked".into(),
            ..package()
        }
    }

    fn play(services: &str) -> PlayPackages {
        let package = |hex: &str| crate::apk::InstalledPackage {
            version_code: 1,
            version_name: "1".into(),
            signer_sha256: vec![(0..32)
                .map(|at| u8::from_str_radix(&hex[at * 2..at * 2 + 2], 16).unwrap())
                .collect()],
        };
        PlayPackages {
            services: Some(package(services)),
            store: None,
        }
    }

    /// One who stopped an install of either gets nothing of it, and nothing stays of the download.
    #[test]
    fn fr17_an_install_nobody_waits_for_ends_and_leaves_nothing() {
        struct Nothing;
        impl Fetch for Nothing {
            fn fetch(&self, url: &str, _out: &mut dyn std::io::Write) -> Result<u64, String> {
                panic!("{url} was asked for")
            }
        }
        let dir = std::env::temp_dir().join(format!("dsa-gapps-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let source = Source::new(Arc::new(Nothing), &dir);
        for kind in [Kind::GooglePlay, Kind::Microg] {
            let why = source
                .prepare_while("S-1-5-21-1", kind, &X86_36, &|| false, &mut |_| {})
                .err()
                .unwrap();
            assert!(why.contains("stopped"), "{why}");
        }
        assert!(source
            .download_microg("S-1-5-21-1", &X86_36, &|| false, &mut |_| {})
            .is_err());
        assert_eq!(files_under(&dir), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr43_a_boot_with_microg_says_so_and_never_takes_it_for_google_play() {
        assert_eq!(
            bootconfig(Some(&microg()), true),
            "androidboot.dsa.gapps = \"microg\"\nandroidboot.dsa.gapps_image = \"disk\"\n"
        );
        assert!(bootconfig(Some(&package()), true).starts_with(BOOTCONFIG_ON));
        // Nothing of Google Play's own upkeep applies to it, on Android 16 either.
        assert!(!GappsPackage {
            sdk: 36,
            ..microg()
        }
        .services_update_needed());
        assert_eq!(
            (microg().kind(), package().kind()),
            (Kind::Microg, Kind::GooglePlay)
        );
    }

    #[test]
    fn fr43_the_running_image_is_told_by_who_signed_play_services() {
        use crate::alt_stores::{GOOGLE_CERTIFICATE_SHA256, MICROG_CERTIFICATE_SHA256};
        let (google, micro) = (
            play(GOOGLE_CERTIFICATE_SHA256),
            play(MICROG_CERTIFICATE_SHA256),
        );
        // What waits for the next start does not say what runs now.
        assert_eq!(
            active_kind(Some(&microg()), Some(&google)),
            Kind::GooglePlay
        );
        assert_eq!(active_kind(Some(&package()), Some(&micro)), Kind::Microg);
        assert_eq!(active_kind(Some(&microg()), None), Kind::Microg);
        // Only the removed one's packages are what it left.
        assert_eq!(
            left_behind(Kind::Microg, &micro),
            ["com.google.android.gms"]
        );
        assert_eq!(
            left_behind(Kind::GooglePlay, &google),
            ["com.google.android.gms"]
        );
        assert!(left_behind(Kind::Microg, &google).is_empty());
        assert!(left_behind(Kind::GooglePlay, &micro).is_empty());
    }
}
