//! Alternative app stores a user may install (ONE store, Aurora Store, F-Droid and the others of
//! [`ALL`]), and microG, the open source stand-in for Google Play services.
//!
//! DSA ships no app store and no Play services. On the user's request the command line (and the
//! settings apps, through it) downloads the store's APKs from the project's own official
//! address, which always serves its newest release, checks that each APK is one of the store's
//! packages and is signed by the certificate recorded here, and installs them like any other
//! app. The package installer in Android then checks the signature itself. A store is removed
//! like any other app.
//!
//! microG is no store but what apps and stores stand on, and it goes where Google Play goes: into the
//! system, from the next start of Android ([`crate::gapps::microg`]). It takes the package names of
//! Google Play services and the Play Store, so it cannot be
//! installed beside Google Play, nor Google Play beside it ([`Exclusion`]). Apps accept microG
//! only when Android reports Google's signature for it, and the guest's framework shows that
//! signature in place of microG's own for a package signed by [`MICROG_CERTIFICATE_SHA256`]
//! alone, and for no other package.
//!
//! The rules live here once, so every host and every settings app follows the same list,
//! sources and checks.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::apk::InstalledPackage;
use crate::apk_info::ApkInfo;
use crate::tasks::AppInfo;
use crate::update::store::Fetch;

/// The User-Agent ONE store's download address asks for: it serves its APK to a phone's
/// browser only.
pub const MOBILE_USER_AGENT: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) \
     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Mobile Safari/537.36";

/// The address Aurora's official site lists its files at.
pub const AURORA_LISTING: &str = "https://auroraoss.com/api/files";
/// Where the paths in Aurora's listing are served from.
pub const AURORA_SITE: &str = "https://auroraoss.com";
/// The folder of Aurora's plain releases in its listing. The `huawei` and `preload` folders
/// below it hold variants made for other uses.
pub const AURORA_RELEASES: &str = "/downloads/AuroraStore/Release/";

/// The address of microG's newest release on GitHub, where microG publishes its official
/// releases of microG Services and microG Companion, as GitHub's API describes it.
pub const MICROG_RELEASES: &str = "https://api.github.com/repos/microg/GmsCore/releases/latest";
/// Where the files of microG's releases are served from; an asset elsewhere is refused.
pub const MICROG_DOWNLOADS: &str = "https://github.com/microg/GmsCore/releases/download/";

/// Where GitHub's API describes the newest release of a project, as `<owner>/<repository>` goes
/// between these two.
pub const GITHUB_API: &str = "https://api.github.com/repos/";
pub const GITHUB_NEWEST: &str = "/releases/latest";
/// Where GitHub serves the files of a project's releases, before `<owner>/<repository>`.
pub const GITHUB_SITE: &str = "https://github.com/";

/// The SHA-256 of the certificate microG signs its official releases with ("NOGAPPS Project"),
/// lower-case hex. It is the fingerprint microG publishes for its F-Droid repository
/// (`https://microg.org/fdroid/repo?fingerprint=9BD06727...`), whose key signs its releases.
/// The guest's framework patch records the same value: only a package signed by this
/// certificate may present Google's signature.
pub const MICROG_CERTIFICATE_SHA256: &str =
    "9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165";
/// The SHA-256 of Google's certificate, the one Google Play services is signed with and the
/// only signature microG may present in place of its own.
pub const GOOGLE_CERTIFICATE_SHA256: &str =
    "f0fd6c5b410f25cb25c3b53346c8972fae30f8ee7411df910480ad6b2d60db83";
/// How microG asks Android to present another signature: it requests this permission and
/// names the certificate in its `fake-signature` meta-data.
pub const FAKE_SIGNATURE_PERMISSION: &str = "android.permission.FAKE_PACKAGE_SIGNATURE";
pub const FAKE_SIGNATURE_META_DATA: &str = "fake-signature";

/// Google Play services' package, which microG Services takes.
pub const PLAY_SERVICES_PACKAGE: &str = "com.google.android.gms";
/// The Play Store's package, which microG Companion takes.
pub const PLAY_STORE_PACKAGE: &str = "com.android.vending";

/// One of the stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StoreId {
    OneStore,
    Aurora,
    FDroid,
    Epic,
    AppGallery,
    TapTap,
    QooApp,
    ApkPure,
    DroidIfy,
    NeoStore,
    Obtainium,
    Accrescent,
    MicroG,
}

/// Every one of them, in the order the settings apps show them: what apps are built on first,
/// then the stores.
pub const ALL: [StoreId; 13] = [
    StoreId::MicroG,
    StoreId::OneStore,
    StoreId::Aurora,
    StoreId::FDroid,
    StoreId::Epic,
    StoreId::AppGallery,
    StoreId::TapTap,
    StoreId::QooApp,
    StoreId::ApkPure,
    StoreId::DroidIfy,
    StoreId::NeoStore,
    StoreId::Obtainium,
    StoreId::Accrescent,
];

/// What one of them is to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Not a store: it stands in for the Google services apps are built on, as Google Play
    /// services do, and is shown apart from the stores.
    Foundation,
    /// A place to get apps from.
    Store,
}

impl Role {
    /// The code the command line's JSON gives for it, which the settings apps group by.
    pub fn code(self) -> &'static str {
        match self {
            Role::Foundation => "foundation",
            Role::Store => "store",
        }
    }
}

/// How a store's newest APK is found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The address serves the newest APK itself (after redirects), asked for with
    /// `user_agent` when it is set.
    Direct {
        url: &'static str,
        user_agent: Option<&'static str>,
    },
    /// Aurora's listing names the releases; the newest plain one is downloaded.
    AuroraListing,
    /// microG's newest release on GitHub ([`MICROG_RELEASES`]) names its files; each package's
    /// plain APK is downloaded.
    MicrogRelease,
    /// The newest release of the project's own repository on GitHub names its files; the one
    /// `file` describes is downloaded.
    GithubRelease {
        /// `<owner>/<repository>`.
        repository: &'static str,
        file: ReleaseFile,
    },
}

/// The name of the one file of a release that is a store's APK for this computer's Android.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseFile {
    /// It is called the same in every release.
    Named(&'static str),
    /// The release's version stands between these two.
    Versioned {
        before: &'static str,
        after: &'static str,
    },
    /// One file for each ABI, whose name stands between these two.
    ForAbi {
        before: &'static str,
        after: &'static str,
    },
}

impl ReleaseFile {
    /// Whether `name` is the file for an Android of `abi`.
    pub fn is(self, name: &str, abi: &str) -> bool {
        let between = |before: &str, after: &str| {
            name.strip_prefix(before)
                .and_then(|rest| rest.strip_suffix(after))
                .map(str::to_string)
        };
        match self {
            ReleaseFile::Named(only) => name == only,
            ReleaseFile::Versioned { before, after } => {
                between(before, after).is_some_and(|version| version_of(&version).is_some())
            }
            ReleaseFile::ForAbi { before, after } => {
                between(before, after).is_some_and(|its| its == abi)
            }
        }
    }
}

/// What DSA knows of a store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Store {
    pub id: StoreId,
    pub role: Role,
    /// The store's name, a trademark of its owner, written plainly.
    pub name: &'static str,
    /// Its Android package: the one the settings apps open, and the first installed.
    pub package: &'static str,
    /// The packages installed with it, after it, from the same release and signed by the same
    /// certificate: microG Companion beside microG Services. Empty for the app stores.
    pub companions: &'static [&'static str],
    /// The SHA-256 of the certificate its APKs are signed with, lower-case hex.
    pub certificate_sha256: &'static str,
    /// The project's own page.
    pub homepage: &'static str,
    /// Whether its own code is for ARM processors only, so on an x86_64 computer it needs the
    /// ARM translator like any other such app.
    pub arm_only: bool,
    pub source: Source,
}

impl StoreId {
    /// The name the command line takes, such as `onestore`, `aurora` or `microg`.
    pub fn code(self) -> &'static str {
        match self {
            StoreId::OneStore => "onestore",
            StoreId::Aurora => "aurora",
            StoreId::FDroid => "fdroid",
            StoreId::Epic => "epic",
            StoreId::AppGallery => "appgallery",
            StoreId::TapTap => "taptap",
            StoreId::QooApp => "qooapp",
            StoreId::ApkPure => "apkpure",
            StoreId::DroidIfy => "droidify",
            StoreId::NeoStore => "neostore",
            StoreId::Obtainium => "obtainium",
            StoreId::Accrescent => "accrescent",
            StoreId::MicroG => "microg",
        }
    }

    /// The store the command line names, ignoring case.
    pub fn parse(name: &str) -> Result<StoreId, String> {
        let lower = name.to_ascii_lowercase();
        ALL.into_iter()
            .find(|id| id.code() == lower)
            .ok_or_else(|| {
                format!(
                    "{name:?} is not a store DSA installs; it installs {}",
                    StoreId::codes(", ")
                )
            })
    }

    /// Every store's name on the command line, with `between` between them.
    pub fn codes(between: &str) -> String {
        ALL.map(StoreId::code).join(between)
    }

    /// What DSA knows of the store.
    pub fn store(self) -> Store {
        match self {
            StoreId::OneStore => Store {
                id: self,
                role: Role::Store,
                name: "ONE store",
                package: "com.skt.skaf.A000Z00040",
                companions: &[],
                // "SKT Signed System Level3", SK Telecom's signing certificate.
                certificate_sha256:
                    "77e88a40cb954b2b409bd54199106918b599c116cd51d31a2c7eb7743f56e33a",
                homepage: "https://m.onestore.co.kr/",
                arm_only: false,
                source: Source::Direct {
                    url: "https://m.onestore.co.kr/ko-kr/binary/download.omp?type=V01",
                    user_agent: Some(MOBILE_USER_AGENT),
                },
            },
            StoreId::Aurora => Store {
                id: self,
                role: Role::Store,
                name: "Aurora Store",
                package: "com.aurora.store",
                companions: &[],
                // The fingerprint Aurora's official site publishes for its releases.
                certificate_sha256:
                    "4c626157ad02bda3401a7263555f68a79663fc3e13a4d4369a12570941aa280f",
                homepage: "https://auroraoss.com/",
                arm_only: false,
                source: Source::AuroraListing,
            },
            StoreId::FDroid => Store {
                id: self,
                role: Role::Store,
                name: "F-Droid",
                package: "org.fdroid.fdroid",
                companions: &[],
                // The fingerprint F-Droid publishes for its client's official releases.
                certificate_sha256:
                    "43238d512c1e5eb2d6569f4a3afbf5523418b82e0a3ed1552770abb9a9c9ccab",
                homepage: "https://f-droid.org/",
                arm_only: false,
                source: Source::Direct {
                    url: "https://f-droid.org/F-Droid.apk",
                    user_agent: None,
                },
            },
            // The address Epic's own launcher service gives the newest Android store at.
            StoreId::Epic => Store {
                id: self,
                role: Role::Store,
                name: "Epic Games Store",
                package: "com.epicgames.portal",
                companions: &[],
                certificate_sha256:
                    "67699a6b3d315dee51536a67b4f1c6e7e2175f984b096bc2976e512d22940871",
                homepage: "https://store.epicgames.com/mobile/android",
                arm_only: false,
                source: Source::Direct {
                    url: "https://launcher-public-service-prod06.ol.epicgames.com/launcher/api/installer/download/EpicGamesStore.apk",
                    user_agent: None,
                },
            },
            // The address Huawei's own page of AppGallery installs it from.
            StoreId::AppGallery => Store {
                id: self,
                role: Role::Store,
                name: "AppGallery",
                package: "com.huawei.appmarket",
                companions: &[],
                certificate_sha256:
                    "a9436644e0bd71ff512c63839f8ac27114399f36956958688555dfcc63257ede",
                homepage: "https://consumer.huawei.com/en/mobileservices/appgallery/",
                arm_only: true,
                source: Source::Direct {
                    url: "https://appgallery.cloud.huawei.com/appdl/C27162",
                    user_agent: None,
                },
            },
            // TapTap's edition for everywhere but mainland China, from its download page.
            StoreId::TapTap => Store {
                id: self,
                role: Role::Store,
                name: "TapTap",
                package: "com.taptap.global",
                companions: &[],
                certificate_sha256:
                    "4fd67062300d3d9d6c384f7e4e512df4a9a32d165fcb3526428c8e9e3d4e44b7",
                homepage: "https://www.taptap.io/",
                arm_only: true,
                source: Source::Direct {
                    url: "https://d.tap.io/latest",
                    user_agent: None,
                },
            },
            StoreId::QooApp => Store {
                id: self,
                role: Role::Store,
                name: "QooApp",
                package: "com.qooapp.qoohelper",
                companions: &[],
                certificate_sha256:
                    "6104b4aaaa4f76107af2ea7581cd3254c8efd17499b56192d2db04132befc06a",
                homepage: "https://www.qoo-app.com/",
                arm_only: true,
                source: Source::Direct {
                    url: "https://d.qoo-apk.com/QooApp.apk",
                    user_agent: None,
                },
            },
            // Its site refuses curl's own name, but serves DSA under its name.
            StoreId::ApkPure => Store {
                id: self,
                role: Role::Store,
                name: "APKPure",
                package: "com.apkpure.aegon",
                companions: &[],
                certificate_sha256:
                    "22311a95d67057b82318e23b3efd7cc878e190b8dcd55ac2e7bb745343957474",
                homepage: "https://apkpure.com/apkpure-app.html",
                arm_only: true,
                source: Source::Direct {
                    url: "https://d.apkpure.com/b/APK/com.apkpure.aegon?version=latest",
                    user_agent: None,
                },
            },
            StoreId::DroidIfy => Store {
                id: self,
                role: Role::Store,
                name: "Droid-ify",
                package: "com.looker.droidify",
                companions: &[],
                // The developer's own certificate, whose fingerprint the project publishes. F-Droid
                // signs the build in its repository with another one.
                certificate_sha256:
                    "ed8859c55af311162658b94af982b9f091dcd27628d4de3486d1217ebf3c9935",
                homepage: "https://github.com/Droid-ify/client",
                arm_only: false,
                source: Source::GithubRelease {
                    repository: "Droid-ify/client",
                    file: ReleaseFile::Named("app-release.apk"),
                },
            },
            StoreId::NeoStore => Store {
                id: self,
                role: Role::Store,
                name: "Neo Store",
                package: "com.machiav3lli.fdroid",
                companions: &[],
                // The developer's own certificate, read from the releases on GitHub. F-Droid
                // signs the build in its repository with another one.
                certificate_sha256:
                    "c5860146138b7799bb9d0617c398c1e5241550f558252a3f97b2a51f15263ef7",
                homepage: "https://github.com/NeoApplications/Neo-Store",
                arm_only: false,
                source: Source::GithubRelease {
                    repository: "NeoApplications/Neo-Store",
                    file: ReleaseFile::Versioned {
                        before: "Neo_Store_",
                        after: "_release.apk",
                    },
                },
            },
            StoreId::Obtainium => Store {
                id: self,
                role: Role::Store,
                name: "Obtainium",
                package: "dev.imranr.obtainium",
                companions: &[],
                // The fingerprint the project publishes.
                certificate_sha256:
                    "b353601f6a1d5fd6603ae2f50be80cf301367b86b6ab8b1f66243da96cd57362",
                homepage: "https://obtainium.imranr.dev/",
                arm_only: false,
                source: Source::GithubRelease {
                    repository: "ImranR98/Obtainium",
                    file: ReleaseFile::ForAbi {
                        before: "app-",
                        after: "-release.apk",
                    },
                },
            },
            StoreId::Accrescent => Store {
                id: self,
                role: Role::Store,
                name: "Accrescent",
                package: "app.accrescent.client",
                companions: &[],
                // The fingerprint the project publishes.
                certificate_sha256:
                    "067a40c4193aad51ac87f9ddfdebb15e24a1850babfa4821c28c5c25c3fdc071",
                homepage: "https://accrescent.app/",
                arm_only: false,
                source: Source::GithubRelease {
                    repository: "accrescent/accrescent",
                    file: ReleaseFile::Versioned {
                        before: "accrescent-",
                        after: ".apk",
                    },
                },
            },
            StoreId::MicroG => Store {
                id: self,
                role: Role::Foundation,
                name: "microG",
                // microG Services, then microG Companion: microG's own instructions install
                // them in this order.
                package: PLAY_SERVICES_PACKAGE,
                companions: &[PLAY_STORE_PACKAGE],
                certificate_sha256: MICROG_CERTIFICATE_SHA256,
                homepage: "https://microg.org/",
                arm_only: false,
                source: Source::MicrogRelease,
            },
        }
    }
}

impl Store {
    /// Its packages in the order they are installed: [`Store::package`], then the companions.
    pub fn packages(&self) -> impl Iterator<Item = &'static str> {
        std::iter::once(self.package).chain(self.companions.iter().copied())
    }
}

/// A version such as `4.8.4` as numbers, so 4.10 sorts after 4.9; None when a part is not a
/// number.
fn version_of(text: &str) -> Option<Vec<u64>> {
    text.split('.').map(|part| part.parse().ok()).collect()
}

/// The path of the newest plain release in Aurora's listing (JSON, folders with `contents`
/// and files with `path`): a file directly in [`AURORA_RELEASES`] named
/// `AuroraStore-<version>.apk`, never one of the variant folders below it.
pub fn newest_aurora_release(listing: &[u8]) -> Result<String, String> {
    let json: serde_json::Value = serde_json::from_slice(listing)
        .map_err(|e| format!("Aurora's list of releases is not readable: {e}"))?;
    let mut paths = Vec::new();
    collect_paths(&json, &mut paths);
    paths
        .into_iter()
        .filter_map(|path| {
            let name = path.strip_prefix(AURORA_RELEASES)?;
            let version = name.strip_prefix("AuroraStore-")?.strip_suffix(".apk")?;
            if name.contains('/') {
                return None;
            }
            Some((version_of(version)?, path.clone()))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, path)| path)
        .ok_or_else(|| "Aurora's list of releases names no Aurora Store release".to_string())
}

/// The address of `package`'s plain APK in microG's release (GitHub's JSON of a release, whose
/// `assets` each have a `name` and a `browser_download_url`): the asset named
/// `<package>-<version code>.apk`, the newest code if there are several. The Huawei builds
/// (`-hw.apk`), the development preview (`org.microg.gms-...-user.apk`) and the signatures
/// beside them (`.asc`) are never chosen, and an asset served from anywhere but microG's own
/// releases ([`MICROG_DOWNLOADS`]) is refused.
pub fn microg_release_asset(release: &[u8], package: &str) -> Result<String, String> {
    let json: serde_json::Value = serde_json::from_slice(release)
        .map_err(|e| format!("microG's release description is not readable: {e}"))?;
    let assets = json
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "microG's release description lists no files".to_string())?;
    let prefix = format!("{package}-");
    assets
        .iter()
        .filter_map(|asset| {
            let name = asset.get("name")?.as_str()?;
            let url = asset.get("browser_download_url")?.as_str()?;
            let code = name.strip_prefix(&prefix)?.strip_suffix(".apk")?;
            if code.is_empty() || !code.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some((code.parse::<u64>().ok()?, url.to_string()))
        })
        .max_by_key(|(code, _)| *code)
        .map(|(_, url)| url)
        .ok_or_else(|| format!("microG's newest release has no APK of {package}"))
        .and_then(|url| {
            if url.starts_with(MICROG_DOWNLOADS) {
                Ok(url)
            } else {
                Err(format!(
                    "microG's release names {url} for {package}, which is not one of microG's \
                     own release files, so it was not downloaded"
                ))
            }
        })
}

/// The address of `store`'s APK in the newest release of `repository` (GitHub's JSON of a
/// release): the one file `file` describes for an Android of `abi`. A file served from anywhere
/// but the project's own releases is refused.
pub fn github_release_asset(
    store: &Store,
    repository: &str,
    file: ReleaseFile,
    abi: &str,
    release: &[u8],
) -> Result<String, String> {
    let name = store.name;
    let json: serde_json::Value = serde_json::from_slice(release)
        .map_err(|e| format!("{name}'s release description is not readable: {e}"))?;
    let assets = json
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("{name}'s release description lists no files"))?;
    let url = assets
        .iter()
        .find(|asset| {
            asset
                .get("name")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|its| file.is(its, abi))
        })
        .and_then(|asset| asset.get("browser_download_url")?.as_str())
        .ok_or_else(|| format!("{name}'s newest release has no APK for {abi}"))?;
    if !url.starts_with(&format!("{GITHUB_SITE}{repository}/releases/download/")) {
        return Err(format!(
            "{name}'s release names {url}, which is not one of the project's own release files, \
             so it was not downloaded"
        ));
    }
    Ok(url.to_string())
}

fn collect_paths(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::String(path)) = map.get("path") {
                out.push(path.clone());
            }
            for child in map.values() {
                collect_paths(child, out);
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(|item| collect_paths(item, out)),
        _ => {}
    }
}

/// Whether `apk` is `store`'s package, signed by the certificate recorded for it. The reason
/// says what differs, so a user can tell a changed source from a broken download.
pub fn check(store: &Store, apk: &ApkInfo) -> Result<(), String> {
    check_package(store, store.package, apk)
}

/// Whether `apk` is `package`, one of `store`'s packages, signed by the certificate recorded
/// for the store.
pub fn check_package(store: &Store, package: &str, apk: &ApkInfo) -> Result<(), String> {
    if apk.package != package {
        return Err(format!(
            "the file downloaded for {} is the package {}, not {package}, so it was not \
             installed",
            store.name, apk.package
        ));
    }
    let signer = apk.signer.as_ref().ok_or_else(|| {
        format!(
            "the file downloaded for {} is not signed, so it was not installed",
            store.name
        )
    })?;
    let digest = signer.sha256();
    if !crate::apk_info::signing::certificate_is(&digest, store.certificate_sha256) {
        let got = crate::hex::encode(&digest);
        return Err(format!(
            "the file downloaded for {} is signed by a certificate with SHA-256 {got}, not by \
             {}'s ({}), so it was not installed",
            store.name, store.name, store.certificate_sha256
        ));
    }
    Ok(())
}

/// Where one of a store's APKs is downloaded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApkSource {
    /// The package the APK must be.
    pub package: &'static str,
    pub url: String,
    /// The User-Agent to ask with, when the server needs one.
    pub user_agent: Option<&'static str>,
}

/// The address of `store`'s newest APK, and the User-Agent to ask with.
pub fn apk_url(store: &Store, fetch: &dyn Fetch) -> Result<(String, Option<&'static str>), String> {
    let first = apk_urls(store, fetch)?
        .into_iter()
        .next()
        .ok_or_else(|| format!("{} names no APK", store.name))?;
    Ok((first.url, first.user_agent))
}

/// The address of each of `store`'s newest APKs, in [`Store::packages`]' order, with its
/// package and the User-Agent to ask with. microG's release is read once for all of them.
pub fn apk_urls(store: &Store, fetch: &dyn Fetch) -> Result<Vec<ApkSource>, String> {
    match store.source {
        Source::Direct { url, user_agent } => Ok(vec![ApkSource {
            package: store.package,
            url: url.to_string(),
            user_agent,
        }]),
        Source::AuroraListing => {
            let mut listing = Vec::new();
            fetch
                .fetch(AURORA_LISTING, &mut listing)
                .map_err(|e| format!("Aurora's list of releases did not download: {e}"))?;
            let path = newest_aurora_release(&listing)?;
            Ok(vec![ApkSource {
                package: store.package,
                url: format!("{AURORA_SITE}{path}"),
                user_agent: None,
            }])
        }
        Source::GithubRelease { repository, file } => {
            let mut release = Vec::new();
            fetch
                .fetch(
                    &format!("{GITHUB_API}{repository}{GITHUB_NEWEST}"),
                    &mut release,
                )
                .map_err(|e| {
                    format!("{}'s release description did not download: {e}", store.name)
                })?;
            let abi = crate::widevine::guest_abi();
            Ok(vec![ApkSource {
                package: store.package,
                url: github_release_asset(store, repository, file, abi, &release)?,
                user_agent: None,
            }])
        }
        Source::MicrogRelease => {
            let mut release = Vec::new();
            fetch
                .fetch(MICROG_RELEASES, &mut release)
                .map_err(|e| format!("microG's release description did not download: {e}"))?;
            store
                .packages()
                .map(|package| {
                    Ok(ApkSource {
                        package,
                        url: microg_release_asset(&release, package)?,
                        user_agent: None,
                    })
                })
                .collect()
        }
    }
}

/// Downloads `store`'s newest APKs into `dir` and checks each, returning them in the order they
/// are to be installed. Every file is removed when one is not the store's, so nothing unchecked
/// is left behind and nothing is installed in part.
pub fn download(store: &Store, fetch: &dyn Fetch, dir: &Path) -> Result<Vec<PathBuf>, String> {
    download_from(store, &apk_urls(store, fetch)?, fetch, dir)
}

/// As [`download`], from the addresses [`apk_urls`] gave.
pub fn download_from(
    store: &Store,
    urls: &[ApkSource],
    fetch: &dyn Fetch,
    dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut paths = Vec::new();
    let result = urls.iter().try_for_each(|source| {
        let package = source.package;
        let path = if store.companions.is_empty() {
            dir.join(format!("{}.apk", store.id.code()))
        } else {
            dir.join(format!("{package}.apk"))
        };
        paths.push(path.clone());
        let mut file = fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        fetch
            .fetch_as(&source.url, source.user_agent, &mut file)
            .map_err(|e| format!("{} did not download: {e}", store.name))?;
        file.flush()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        drop(file);
        let info = ApkInfo::read(&path)
            .map_err(|e| format!("the file downloaded for {} is not an APK: {e}", store.name))?;
        check_package(store, package, &info)
    });
    match result {
        Ok(()) => Ok(paths),
        Err(e) => {
            for path in &paths {
                let _ = fs::remove_file(path);
            }
            Err(e)
        }
    }
}

/// Whether a package signed by the certificate with SHA-256 `signer` may present the
/// certificate with SHA-256 `presented` in place of its own. Only microG's official release
/// may, and only Google's certificate; every other package keeps its own signature. The
/// guest's framework applies this rule to every package Android reports.
pub fn may_present_signature(signer: &str, presented: &str) -> bool {
    signer.eq_ignore_ascii_case(MICROG_CERTIFICATE_SHA256)
        && presented.eq_ignore_ascii_case(GOOGLE_CERTIFICATE_SHA256)
}

/// Which of Google Play and microG stands in the other's way. They take the same package
/// names (Play services and the Play Store), so one cannot be installed while the other is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exclusion {
    /// Google Play is installed, so microG cannot be.
    GooglePlayInstalled,
    /// microG is installed, so Google Play cannot be.
    MicrogInstalled,
}

impl Exclusion {
    /// The code the command line's JSON gives for it, which the settings apps show in the
    /// user's language: `google_play` or `microg`.
    pub fn code(self) -> &'static str {
        match self {
            Exclusion::GooglePlayInstalled => "google_play",
            Exclusion::MicrogInstalled => "microg",
        }
    }

    /// Why the install is refused, in English, for the command line and the log.
    pub fn reason(self) -> &'static str {
        match self {
            Exclusion::GooglePlayInstalled => {
                "Google Play is installed, or leaves Android at its next start, and microG takes \
                 the same package names as Google Play services and the Play Store, so microG was \
                 not installed. To change to microG, remove Google Play (dsa gapps remove) and \
                 start Android again: that deletes the Google accounts on this Android and the \
                 data of Google Play services and the Play Store, while your apps stay. Then \
                 install microG"
            }
            Exclusion::MicrogInstalled => {
                "microG is installed, or leaves Android at its next start, and Google Play takes \
                 the same package names as microG, so Google Play was not installed. To change to \
                 Google Play, remove microG (dsa stores remove microg) and start Android again: \
                 that deletes the accounts signed in through microG and its data and settings, \
                 while your apps stay. Then install Google Play"
            }
        }
    }
}

/// What the user's Android has of the two packages Google Play and microG both take, as the
/// guest's agent reports them: their versions and the certificates they are really signed
/// with. The guest's framework shows the agent every package's own signature, never the one
/// microG presents to apps, so this tells microG from Google's apps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlayPackages {
    /// Play services' package ([`PLAY_SERVICES_PACKAGE`]), if installed.
    pub services: Option<InstalledPackage>,
    /// The Play Store's package ([`PLAY_STORE_PACKAGE`]), if installed.
    pub store: Option<InstalledPackage>,
}

impl PlayPackages {
    fn each(&self) -> impl Iterator<Item = &InstalledPackage> {
        self.services.iter().chain(self.store.iter())
    }

    /// Whether either package is microG's: signed by microG's certificate alone.
    pub fn microg(&self) -> bool {
        self.each().any(microg_signed)
    }

    /// Whether either package is someone else's than microG: Google's Play services or Play
    /// Store, part of the system while Google Play is installed (and until Android starts
    /// again after it is removed).
    pub fn other_than_microg(&self) -> bool {
        self.each().any(|package| !microg_signed(package))
    }

    /// microG's version, from microG Services or else microG Companion, when microG is
    /// installed.
    pub fn microg_version(&self) -> Option<&str> {
        self.each()
            .find(|package| microg_signed(package))
            .map(|package| package.version_name.as_str())
    }
}

/// Whether `package` is signed by microG's certificate and no other.
pub fn microg_signed(package: &InstalledPackage) -> bool {
    match package.signer_sha256.as_slice() {
        [only] => crate::apk_info::signing::certificate_is(only, MICROG_CERTIFICATE_SHA256),
        _ => false,
    }
}

/// What stands in the way of installing microG, if anything: Google Play installed by the user
/// (`google_play_installed`, also while it waits for Android to start again), or Play
/// services or the Play Store of anyone but microG in the user's Android.
pub fn microg_blocked(google_play_installed: bool, play: &PlayPackages) -> Option<Exclusion> {
    (google_play_installed || play.other_than_microg()).then_some(Exclusion::GooglePlayInstalled)
}

/// What stands in the way of installing Google Play, if anything: microG chosen by the user
/// (`microg_chosen`, also while it waits for Android to start again), or in the user's Android, as
/// their own app or until Android starts again after it was removed.
pub fn google_play_blocked(microg_chosen: bool, play: &PlayPackages) -> Option<Exclusion> {
    (microg_chosen || play.microg()).then_some(Exclusion::MicrogInstalled)
}

/// What stands in the way of installing `store`, if anything. Only microG has a rival.
pub fn blocked(
    store: StoreId,
    google_play_installed: bool,
    play: &PlayPackages,
) -> Option<Exclusion> {
    match store {
        StoreId::MicroG => microg_blocked(google_play_installed, play),
        _ => None,
    }
}

/// What stands in the way of an install DSA makes of a store, microG or Google Play. Every host
/// checks in one order: the organization's policy first, because it holds whatever the user's
/// Android has and needs no running Android to tell, then the rival that takes the same package
/// names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    /// The organization's policy does not allow the alternative stores and microG.
    OrganizationStores,
    /// The organization's policy does not allow DSA's Google Play installer.
    OrganizationGooglePlay,
    /// Google Play and microG stand in each other's way.
    Exclusion(Exclusion),
}

impl Block {
    /// The code the command line's JSON gives for it, which the settings apps show in the
    /// user's language: `organization`, `google_play` or `microg`.
    pub fn code(self) -> &'static str {
        match self {
            Block::OrganizationStores | Block::OrganizationGooglePlay => "organization",
            Block::Exclusion(exclusion) => exclusion.code(),
        }
    }

    /// Why the install is refused, in English, for the command line and the log.
    pub fn reason(self) -> String {
        match self {
            Block::OrganizationStores => crate::org_policy::managed_refusal(
                crate::android_policy::settings_names::ALTERNATIVE_STORES,
                "not allowed",
            ),
            Block::OrganizationGooglePlay => crate::org_policy::managed_refusal(
                crate::android_policy::settings_names::GOOGLE_PLAY,
                "not allowed",
            ),
            Block::Exclusion(exclusion) => exclusion.reason().to_string(),
        }
    }
}

/// What stands in the way of DSA installing `store`, in [`Block`]'s order: the organization's
/// policy (`stores_allowed` false), then for microG Google Play.
pub fn store_install_blocked(
    store: StoreId,
    stores_allowed: bool,
    google_play_installed: bool,
    play: &PlayPackages,
) -> Option<Block> {
    if !stores_allowed {
        return Some(Block::OrganizationStores);
    }
    blocked(store, google_play_installed, play).map(Block::Exclusion)
}

/// What stands in the way of DSA installing Google Play, in [`Block`]'s order: the
/// organization's policy (`google_play_allowed` false), then microG.
pub fn google_play_install_blocked(
    google_play_allowed: bool,
    microg_chosen: bool,
    play: &PlayPackages,
) -> Option<Block> {
    if !google_play_allowed {
        return Some(Block::OrganizationGooglePlay);
    }
    google_play_blocked(microg_chosen, play).map(Block::Exclusion)
}

/// Where one store stands for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    NotInstalled,
    /// Installed, with the version Android reports (empty when it does not say).
    Installed {
        version: String,
    },
    /// microG alone: an app of the user's, as a DSA from before installed it. It goes on as it is,
    /// without what only a part of the system may do; installing it makes it one, with its data.
    UserApp {
        version: String,
    },
    /// microG alone: chosen, and a part of the system from the next start of Android.
    WaitsForRestart {
        version: String,
    },
    /// microG alone: removed, and gone from the next start of Android.
    LeavesAtRestart,
}

/// Where microG stands as a part of the system, as the service says it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MicrogSystem {
    /// The version whose image is on the add-on disk, for Android's next start; `None` when the
    /// user has not chosen microG.
    pub chosen: Option<String>,
    /// The running Android has it as a part of its system.
    pub active: bool,
    /// The running Android starts with something else next time.
    pub restart_needed: bool,
    /// When it was last installed or updated, in milliseconds since the Unix epoch; 0 when that was
    /// not recorded.
    pub updated_unix_ms: i64,
}

/// Where microG stands, from the service's word (`system`) and what Android has of its two packages
/// (`play`), which is newer than the image's version once an update was installed over it.
pub fn microg_state(play: &PlayPackages, system: &MicrogSystem) -> State {
    let version = play.microg_version().map(str::to_string);
    match (&system.chosen, version) {
        (Some(_), Some(version)) if system.active && !system.restart_needed => {
            State::Installed { version }
        }
        (Some(chosen), version) if system.restart_needed => State::WaitsForRestart {
            version: version
                .filter(|_| system.active)
                .unwrap_or_else(|| chosen.clone()),
        },
        // Android is not running, or has not said.
        (Some(chosen), version) => State::Installed {
            version: version.unwrap_or_else(|| chosen.clone()),
        },
        (None, _) if system.active => State::LeavesAtRestart,
        (None, Some(version)) => State::UserApp { version },
        (None, None) => State::NotInstalled,
    }
}

/// Each store's state, in [`ALL`]'s order: the app stores from the apps installed in the
/// user's Android, microG from [`microg_state`], since Google's own Play services take the same
/// name and microG Services need not show in a launcher.
pub fn states(
    installed: &[AppInfo],
    play: &PlayPackages,
    microg: &MicrogSystem,
) -> Vec<(Store, State)> {
    ALL.into_iter()
        .map(|id| {
            let store = id.store();
            let state = if id == StoreId::MicroG {
                microg_state(play, microg)
            } else {
                installed
                    .iter()
                    .find(|app| app.package_name == store.package)
                    .map_or(State::NotInstalled, |app| State::Installed {
                        version: app.version_name.clone(),
                    })
            };
            (store, state)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apk_info::signing::{Scheme, Signer};
    use sha2::{Digest, Sha256};
    use std::cell::RefCell;

    fn apk(package: &str, certificate: &[u8]) -> ApkInfo {
        ApkInfo {
            package: package.into(),
            label: None,
            version_code: 1,
            version_name: None,
            min_sdk: 21,
            target_sdk: 36,
            permissions: Vec::new(),
            icon: None,
            signer: Some(Signer {
                scheme: Scheme::V2,
                certificate: certificate.to_vec(),
                past_signers: Vec::new(),
            }),
            abis: Vec::new(),
            size: 1,
        }
    }

    #[test]
    fn fr43_each_store_has_its_official_source_package_and_certificate() {
        let one = StoreId::parse("onestore").unwrap().store();
        assert_eq!(one.package, "com.skt.skaf.A000Z00040");
        assert_eq!(
            one.source,
            Source::Direct {
                url: "https://m.onestore.co.kr/ko-kr/binary/download.omp?type=V01",
                user_agent: Some(MOBILE_USER_AGENT),
            }
        );
        assert!(MOBILE_USER_AGENT.contains("Mobile"));
        let aurora = StoreId::parse("Aurora").unwrap().store();
        assert_eq!(aurora.package, "com.aurora.store");
        assert_eq!(aurora.source, Source::AuroraListing);
        let fdroid = StoreId::parse("fdroid").unwrap().store();
        assert_eq!(fdroid.package, "org.fdroid.fdroid");
        assert_eq!(
            fdroid.source,
            Source::Direct {
                url: "https://f-droid.org/F-Droid.apk",
                user_agent: None
            }
        );
        for id in ALL {
            let store = id.store();
            assert_eq!(store.certificate_sha256.len(), 64, "{}", store.name);
            assert!(store
                .certificate_sha256
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            assert_eq!(StoreId::parse(id.code()).unwrap(), id);
        }
        assert!(StoreId::parse("playstore").is_err());
    }

    #[test]
    fn fr43_the_newest_plain_aurora_release_is_chosen() {
        let listing = br#"{"name":"downloads","contents":[{"name":"AuroraStore","path":"/downloads/AuroraStore","contents":[
            {"name":"Release","path":"/downloads/AuroraStore/Release","isDirectory":true,"contents":[
              {"name":"AuroraStore-4.8.4.apk","path":"/downloads/AuroraStore/Release/AuroraStore-4.8.4.apk"},
              {"name":"AuroraStore-4.10.0.apk","path":"/downloads/AuroraStore/Release/AuroraStore-4.10.0.apk"},
              {"name":"AuroraStore-4.9.1.apk","path":"/downloads/AuroraStore/Release/AuroraStore-4.9.1.apk"},
              {"name":"huawei","path":"/downloads/AuroraStore/Release/huawei","contents":[
                {"name":"AuroraStore-hw-9.0.0.apk","path":"/downloads/AuroraStore/Release/huawei/AuroraStore-hw-9.0.0.apk"},
                {"name":"AuroraStore-9.0.0.apk","path":"/downloads/AuroraStore/Release/huawei/AuroraStore-9.0.0.apk"}]},
              {"name":"preload","path":"/downloads/AuroraStore/Release/preload","contents":[
                {"name":"AuroraStore-preload-9.0.0.apk","path":"/downloads/AuroraStore/Release/preload/AuroraStore-preload-9.0.0.apk"}]}]},
            {"name":"Nightly","path":"/downloads/AuroraStore/Nightly/AuroraStore-99.0.apk"}]}]}"#;
        assert_eq!(
            newest_aurora_release(listing).unwrap(),
            "/downloads/AuroraStore/Release/AuroraStore-4.10.0.apk"
        );
        assert!(newest_aurora_release(br#"{"contents":[]}"#).is_err());
        assert!(newest_aurora_release(b"not json").is_err());

        struct Served(RefCell<Vec<String>>);
        impl Fetch for Served {
            fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
                self.0.borrow_mut().push(url.to_string());
                let body = br#"[{"path":"/downloads/AuroraStore/Release/AuroraStore-4.8.4.apk"}]"#;
                out.write_all(body).map_err(|e| e.to_string())?;
                Ok(body.len() as u64)
            }
        }
        let served = Served(RefCell::new(Vec::new()));
        let (url, agent) = apk_url(&StoreId::Aurora.store(), &served).unwrap();
        assert_eq!(
            url,
            "https://auroraoss.com/downloads/AuroraStore/Release/AuroraStore-4.8.4.apk"
        );
        assert_eq!(agent, None);
        assert_eq!(served.0.borrow().as_slice(), [AURORA_LISTING]);
    }

    #[test]
    fn fr43_microg_is_a_foundation_shown_before_the_stores() {
        assert_eq!(ALL[0], StoreId::MicroG);
        assert_eq!(ALL[0].store().role, Role::Foundation);
        assert_eq!(Role::Foundation.code(), "foundation");
        for id in &ALL[1..] {
            assert_eq!(id.store().role, Role::Store, "{}", id.code());
        }
        assert_eq!(Role::Store.code(), "store");
    }

    /// Every store with where it comes from, its package and its certificate, each written a
    /// second time here, so a slip in the table above does not pass.
    #[test]
    fn fr43_every_added_store_has_its_publisher_package_and_certificate() {
        let direct = |url| Source::Direct {
            url,
            user_agent: None,
        };
        let expected = [
            (
                "epic",
                "com.epicgames.portal",
                false,
                "67699a6b3d315dee51536a67b4f1c6e7e2175f984b096bc2976e512d22940871",
            ),
            (
                "appgallery",
                "com.huawei.appmarket",
                true,
                "a9436644e0bd71ff512c63839f8ac27114399f36956958688555dfcc63257ede",
            ),
            (
                "taptap",
                "com.taptap.global",
                true,
                "4fd67062300d3d9d6c384f7e4e512df4a9a32d165fcb3526428c8e9e3d4e44b7",
            ),
            (
                "qooapp",
                "com.qooapp.qoohelper",
                true,
                "6104b4aaaa4f76107af2ea7581cd3254c8efd17499b56192d2db04132befc06a",
            ),
            (
                "apkpure",
                "com.apkpure.aegon",
                true,
                "22311a95d67057b82318e23b3efd7cc878e190b8dcd55ac2e7bb745343957474",
            ),
            (
                "droidify",
                "com.looker.droidify",
                false,
                "ed8859c55af311162658b94af982b9f091dcd27628d4de3486d1217ebf3c9935",
            ),
            (
                "neostore",
                "com.machiav3lli.fdroid",
                false,
                "c5860146138b7799bb9d0617c398c1e5241550f558252a3f97b2a51f15263ef7",
            ),
            (
                "obtainium",
                "dev.imranr.obtainium",
                false,
                "b353601f6a1d5fd6603ae2f50be80cf301367b86b6ab8b1f66243da96cd57362",
            ),
            (
                "accrescent",
                "app.accrescent.client",
                false,
                "067a40c4193aad51ac87f9ddfdebb15e24a1850babfa4821c28c5c25c3fdc071",
            ),
        ];
        for (code, package, arm_only, certificate) in expected {
            let store = StoreId::parse(code).unwrap().store();
            assert_eq!(store.package, package);
            assert_eq!(store.arm_only, arm_only, "{code}");
            assert_eq!(store.certificate_sha256, certificate, "{code}");
            assert!(store.homepage.starts_with("https://"), "{code}");
        }
        assert_eq!(
            StoreId::AppGallery.store().source,
            direct("https://appgallery.cloud.huawei.com/appdl/C27162")
        );
        assert_eq!(
            StoreId::TapTap.store().source,
            direct("https://d.tap.io/latest")
        );
        assert_eq!(
            StoreId::QooApp.store().source,
            direct("https://d.qoo-apk.com/QooApp.apk")
        );
        assert_eq!(
            StoreId::ApkPure.store().source,
            direct("https://d.apkpure.com/b/APK/com.apkpure.aegon?version=latest")
        );
        // No two stores share a package, and none is found by a fixed version.
        let mut packages: Vec<_> = ALL.iter().map(|id| id.store().package).collect();
        packages.sort_unstable();
        packages.dedup();
        assert_eq!(packages.len(), ALL.len());
        for id in ALL {
            match id.store().source {
                Source::Direct { url, .. } => assert!(url.starts_with("https://"), "{url}"),
                Source::GithubRelease { repository, .. } => {
                    assert_eq!(repository.split('/').count(), 2, "{repository}")
                }
                Source::AuroraListing | Source::MicrogRelease => {}
            }
        }
    }

    #[test]
    fn fr43_a_store_on_github_is_taken_from_its_newest_release() {
        let release = |repository: &str, names: &[&str]| {
            let assets: Vec<_> = names
                .iter()
                .map(|name| {
                    serde_json::json!({
                        "name": name,
                        "browser_download_url":
                            format!("https://github.com/{repository}/releases/download/v1/{name}"),
                    })
                })
                .collect();
            serde_json::to_vec(&serde_json::json!({ "assets": assets })).unwrap()
        };
        let chosen = |id: StoreId, names: &[&str], abi: &str| {
            let store = id.store();
            let Source::GithubRelease { repository, file } = store.source else {
                panic!("{} is not on GitHub", store.name)
            };
            github_release_asset(&store, repository, file, abi, &release(repository, names))
                .map(|url| url.rsplit('/').next().unwrap().to_string())
        };
        let obtainium = [
            "app-arm64-v8a-fdroid-release.apk",
            "app-arm64-v8a-release.apk",
            "app-release.apk",
            "app-x86_64-fdroid-release.apk",
            "app-x86_64-release.apk.sha256",
            "app-x86_64-release.apk",
        ];
        assert_eq!(
            chosen(StoreId::Obtainium, &obtainium, "x86_64").unwrap(),
            "app-x86_64-release.apk"
        );
        assert_eq!(
            chosen(StoreId::Obtainium, &obtainium, "arm64-v8a").unwrap(),
            "app-arm64-v8a-release.apk"
        );
        for abi in ["x86_64", "arm64-v8a"] {
            assert_eq!(
                chosen(StoreId::DroidIfy, &["app-release.apk"], abi).unwrap(),
                "app-release.apk"
            );
            assert_eq!(
                chosen(
                    StoreId::NeoStore,
                    &["notes.apk", "Neo_Store_1.3.3_release.apk"],
                    abi
                )
                .unwrap(),
                "Neo_Store_1.3.3_release.apk"
            );
            assert_eq!(
                chosen(
                    StoreId::Accrescent,
                    &["accrescent-debug.apk", "accrescent-0.30.0.apk"],
                    abi
                )
                .unwrap(),
                "accrescent-0.30.0.apk"
            );
            assert!(chosen(StoreId::Accrescent, &["accrescent-debug.apk"], abi).is_err());
        }

        // A file from anywhere but the project's own releases is refused.
        let store = StoreId::DroidIfy.store();
        let Source::GithubRelease { repository, file } = store.source else {
            unreachable!()
        };
        let elsewhere = release("someone/else", &["app-release.apk"]);
        let error =
            github_release_asset(&store, repository, file, "x86_64", &elsewhere).unwrap_err();
        assert!(error.contains("not one of the project's own"), "{error}");
        assert!(github_release_asset(&store, repository, file, "x86_64", b"no json").is_err());

        // The release is read from the project's own address.
        struct Served(RefCell<Vec<String>>, Vec<u8>);
        impl Fetch for Served {
            fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
                self.0.borrow_mut().push(url.to_string());
                out.write_all(&self.1).map_err(|e| e.to_string())?;
                Ok(self.1.len() as u64)
            }
        }
        let served = Served(
            RefCell::new(Vec::new()),
            release(repository, &["app-release.apk"]),
        );
        apk_urls(&store, &served).unwrap();
        assert_eq!(
            served.0.borrow().as_slice(),
            ["https://api.github.com/repos/Droid-ify/client/releases/latest"]
        );
    }

    #[test]
    fn fr43_an_apk_from_another_signer_is_refused() {
        let store = StoreId::FDroid.store();
        let error = check(&store, &apk("org.fdroid.fdroid", b"someone else")).unwrap_err();
        assert!(error.contains("not installed"), "{error}");
        assert!(error.contains(store.certificate_sha256), "{error}");
        let mut unsigned = apk("org.fdroid.fdroid", b"x");
        unsigned.signer = None;
        assert!(check(&store, &unsigned).is_err());
    }

    #[test]
    fn fr43_an_apk_of_another_package_is_refused() {
        let store = StoreId::Aurora.store();
        let error = check(&store, &apk("com.example.fake", b"x")).unwrap_err();
        assert!(error.contains("com.example.fake"), "{error}");
    }

    #[test]
    fn fr43_a_refused_download_leaves_no_file() {
        struct Junk;
        impl Fetch for Junk {
            fn fetch(&self, _url: &str, out: &mut dyn Write) -> Result<u64, String> {
                out.write_all(b"not an apk").map_err(|e| e.to_string())?;
                Ok(10)
            }
        }
        let dir = std::env::temp_dir().join(format!("dsa-fr43-{}", std::process::id()));
        let error = download(&StoreId::FDroid.store(), &Junk, &dir).unwrap_err();
        assert!(error.contains("not an APK"), "{error}");
        assert!(!dir.join("fdroid.apk").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr43_the_installed_state_comes_from_the_installed_apps() {
        let app = AppInfo {
            package_name: "org.fdroid.fdroid".into(),
            version_name: "1.23.1".into(),
            ..AppInfo::default()
        };
        let states = states(&[app], &PlayPackages::default(), &MicrogSystem::default());
        assert_eq!(
            states.iter().map(|(s, _)| s.id).collect::<Vec<_>>(),
            ALL.to_vec()
        );
        for (store, state) in states {
            let expected = match store.id {
                StoreId::FDroid => State::Installed {
                    version: "1.23.1".into(),
                },
                _ => State::NotInstalled,
            };
            assert_eq!(state, expected, "{}", store.name);
        }
    }

    /// The certificate microG's releases are signed with ("NOGAPPS Project"), DER in hex, as
    /// LineageOS records it to let microG alone present Google's signature.
    const MICROG_CERTIFICATE_HEX: &[&str] = &[
        "308202ed308201d5a003020102020426ffa009300d06092a864886f70d01010b05003027310b300906035504",
        "061302444531183016060355040a130f4e4f47415050532050726f6a656374301e170d313231303036313230",
        "3533325a170d3337303933303132303533325a3027310b300906035504061302444531183016060355040a13",
        "0f4e4f47415050532050726f6a65637430820122300d06092a864886f70d01010105000382010f003082010a",
        "02820101009a8d2a5336b0eaaad89ce447828c7753b157459b79e3215dc962ca48f58c2cd7650df67d2dd7bd",
        "a0880c682791f32b35c504e43e77b43c3e4e541f86e35a8293a54fb46e6b16af54d3a4eda458f1a7c8bc1b74",
        "79861ca7043337180e40079d9cdccb7e051ada9b6c88c9ec635541e2ebf0842521c3024c826f6fd6db6fd117",
        "c74e859d5af4db04448965ab5469b71ce719939a06ef30580f50febf96c474a7d265bb63f86a822ff7b643de",
        "6b76e966a18553c2858416cf3309dd24278374bdd82b4404ef6f7f122cec93859351fc6e5ea947e3ceb9d673",
        "74fe970e593e5cd05c905e1d24f5a5484f4aadef766e498adf64f7cf04bddd602ae8137b6eea40722d020301",
        "0001a321301f301d0603551d0e04160414110b7aa9ebc840b20399f69a431f4dba6ac42a64300d06092a8648",
        "86f70d01010b0500038201010007c32ad893349cf86952fb5a49cfdc9b13f5e3c800aece77b2e7e0e9c83e34",
        "052f140f357ec7e6f4b432dc1ed542218a14835acd2df2deea7efd3fd5e8f1c34e1fb39ec6a427c6e6f4178b",
        "609b369040ac1f8844b789f3694dc640de06e44b247afed11637173f36f5886170fafd74954049858c609630",
        "8fc93c1bc4dd5685fa7a1f982a422f2a3b36baa8c9500474cf2af91c39cbec1bc898d10194d368aa5e91f113",
        "7ec115087c31962d8f76cd120d28c249cf76f4c70f5baa08c70a7234ce4123be080cee789477401965cfe537",
        "b924ef36747e8caca62dfefdd1a6288dcb1c4fd2aaa6131a7ad254e9742022cfd597d2ca5c660ce9e41ff537",
        "e5a4041e37",
    ];

    fn microg_certificate() -> Vec<u8> {
        let hex: String = MICROG_CERTIFICATE_HEX.concat();
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    /// microG's newest release as GitHub's API describes it, with every kind of file microG
    /// publishes beside the two it recommends.
    const MICROG_RELEASE: &[u8] = br#"{"tag_name":"v0.3.18.252432","prerelease":false,"assets":[
        {"name":"com.android.vending-84022636-hw.apk","browser_download_url":"https://github.com/microg/GmsCore/releases/download/v0.3.18.252432/com.android.vending-84022636-hw.apk"},
        {"name":"com.android.vending-84022636.apk.asc","browser_download_url":"https://github.com/microg/GmsCore/releases/download/v0.3.18.252432/com.android.vending-84022636.apk.asc"},
        {"name":"com.android.vending-84022636.apk","browser_download_url":"https://github.com/microg/GmsCore/releases/download/v0.3.18.252432/com.android.vending-84022636.apk"},
        {"name":"com.google.android.gms-252432036-hw.apk","browser_download_url":"https://github.com/microg/GmsCore/releases/download/v0.3.18.252432/com.google.android.gms-252432036-hw.apk"},
        {"name":"com.google.android.gms-252432036.apk","browser_download_url":"https://github.com/microg/GmsCore/releases/download/v0.3.18.252432/com.google.android.gms-252432036.apk"},
        {"name":"com.google.android.gms-252432036.apk.asc","browser_download_url":"https://github.com/microg/GmsCore/releases/download/v0.3.18.252432/com.google.android.gms-252432036.apk.asc"},
        {"name":"org.microg.gms-252432036-user.apk","browser_download_url":"https://github.com/microg/GmsCore/releases/download/v0.3.18.252432/org.microg.gms-252432036-user.apk"}]}"#;

    #[test]
    fn fr43_microg_has_its_official_source_and_certificate() {
        let microg = StoreId::parse("microG").unwrap().store();
        assert_eq!(microg.id, StoreId::MicroG);
        assert_eq!(microg.name, "microG");
        assert_eq!(microg.source, Source::MicrogRelease);
        // microG Services, then microG Companion, the order microG installs them in.
        assert_eq!(
            microg.packages().collect::<Vec<_>>(),
            ["com.google.android.gms", "com.android.vending"]
        );
        assert_eq!(
            microg.certificate_sha256,
            "9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165"
        );
        // The recorded value is the SHA-256 of microG's real certificate, not a placeholder.
        let certificate = microg_certificate();
        assert_eq!(
            crate::hex::encode(&Sha256::digest(&certificate)),
            microg.certificate_sha256
        );

        // The plain APK of each package, never the Huawei build, the preview or a signature.
        assert_eq!(
            microg_release_asset(MICROG_RELEASE, PLAY_SERVICES_PACKAGE).unwrap(),
            "https://github.com/microg/GmsCore/releases/download/v0.3.18.252432/com.google.android.gms-252432036.apk"
        );
        assert_eq!(
            microg_release_asset(MICROG_RELEASE, PLAY_STORE_PACKAGE).unwrap(),
            "https://github.com/microg/GmsCore/releases/download/v0.3.18.252432/com.android.vending-84022636.apk"
        );
        assert!(microg_release_asset(br#"{"assets":[]}"#, PLAY_SERVICES_PACKAGE).is_err());
        assert!(microg_release_asset(b"not json", PLAY_SERVICES_PACKAGE).is_err());
        // A file served from anywhere but microG's own releases is refused.
        let elsewhere = br#"{"assets":[{"name":"com.google.android.gms-1.apk","browser_download_url":"https://example.com/com.google.android.gms-1.apk"}]}"#;
        let error = microg_release_asset(elsewhere, PLAY_SERVICES_PACKAGE).unwrap_err();
        assert!(
            error.contains("not one of microG's own release files"),
            "{error}"
        );

        // The release is read once, from microG's own address, for both packages.
        struct Served(RefCell<Vec<String>>);
        impl Fetch for Served {
            fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
                self.0.borrow_mut().push(url.to_string());
                out.write_all(MICROG_RELEASE).map_err(|e| e.to_string())?;
                Ok(MICROG_RELEASE.len() as u64)
            }
        }
        let served = Served(RefCell::new(Vec::new()));
        let urls = apk_urls(&microg, &served).unwrap();
        assert_eq!(served.0.borrow().as_slice(), [MICROG_RELEASES]);
        assert_eq!(
            urls.iter().map(|source| source.package).collect::<Vec<_>>(),
            ["com.google.android.gms", "com.android.vending"]
        );
        assert!(urls
            .iter()
            .all(|source| source.url.starts_with(MICROG_DOWNLOADS) && source.user_agent.is_none()));

        // Both packages signed by microG are taken; any other signer or package is refused.
        for package in microg.packages() {
            assert_eq!(
                check_package(&microg, package, &apk(package, &certificate)),
                Ok(())
            );
            let error = check_package(
                &microg,
                package,
                &apk(package, b"Google's or anyone else's"),
            )
            .unwrap_err();
            assert!(error.contains(MICROG_CERTIFICATE_SHA256), "{error}");
            assert!(error.contains("not installed"), "{error}");
        }
        assert!(check_package(
            &microg,
            PLAY_STORE_PACKAGE,
            &apk(PLAY_SERVICES_PACKAGE, &certificate)
        )
        .is_err());
        let mut unsigned = apk(PLAY_SERVICES_PACKAGE, &certificate);
        unsigned.signer = None;
        assert!(check(&microg, &unsigned).is_err());
    }

    #[test]
    fn fr43_a_refused_microg_download_leaves_no_file() {
        // The release names both APKs; the first is not microG's, so neither stays.
        struct Wrong;
        impl Fetch for Wrong {
            fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
                let body: &[u8] = if url == MICROG_RELEASES {
                    MICROG_RELEASE
                } else {
                    b"not an apk"
                };
                out.write_all(body).map_err(|e| e.to_string())?;
                Ok(body.len() as u64)
            }
        }
        let dir = std::env::temp_dir().join(format!("dsa-fr43-microg-{}", std::process::id()));
        let error = download(&StoreId::MicroG.store(), &Wrong, &dir).unwrap_err();
        assert!(error.contains("not an APK"), "{error}");
        assert!(!dir.join("com.google.android.gms.apk").exists());
        assert!(!dir.join("com.android.vending.apk").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The Android releases DSA ships an image of, from subsystems/dsa/android-versions.json.
    fn supported_androids() -> Vec<u64> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let versions: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("android-versions.json")).unwrap()).unwrap();
        versions["supported_majors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|major| major.as_u64().unwrap())
            .collect()
    }

    #[test]
    fn fr43_only_microg_may_spoof_a_signature() {
        // The rule: microG's certificate may present Google's, and nothing else may present
        // anything.
        assert!(may_present_signature(
            MICROG_CERTIFICATE_SHA256,
            GOOGLE_CERTIFICATE_SHA256
        ));
        assert!(may_present_signature(
            &MICROG_CERTIFICATE_SHA256.to_ascii_uppercase(),
            &GOOGLE_CERTIFICATE_SHA256.to_ascii_uppercase()
        ));
        let other = crate::hex::encode(&Sha256::digest(b"some other app's certificate"));
        assert!(!may_present_signature(&other, GOOGLE_CERTIFICATE_SHA256));
        assert!(!may_present_signature(
            GOOGLE_CERTIFICATE_SHA256,
            GOOGLE_CERTIFICATE_SHA256
        ));
        assert!(!may_present_signature(MICROG_CERTIFICATE_SHA256, &other));
        assert!(!may_present_signature("", ""));

        // The guest's framework applies the same rule, with the same recorded values, in the
        // image of every Android release DSA ships.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let androids = supported_androids();
        assert!(
            androids.contains(&16) && androids.contains(&17),
            "{androids:?}"
        );
        for major in androids {
            let folder = root.join(format!(
                "guest/framework/patches/frameworks/base/android{major}"
            ));
            let patch = fs::read_dir(&folder)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .ends_with("-let-only-microg-present-googles-signature.patch")
                })
                .unwrap_or_else(|| panic!("Android {major} has no signature patch"));
            let text = fs::read_to_string(&patch).unwrap().replace("\r\n", "\n");
            let added: String = text
                .lines()
                .filter(|line| line.starts_with('+') && !line.starts_with("+++"))
                .map(|line| &line[1..])
                .collect::<Vec<_>>()
                .join("\n");
            for (recorded, what) in [
                (MICROG_CERTIFICATE_SHA256, "microG's certificate"),
                (GOOGLE_CERTIFICATE_SHA256, "Google's certificate"),
                (FAKE_SIGNATURE_PERMISSION, "the permission microG requests"),
                (FAKE_SIGNATURE_META_DATA, "the meta-data microG names it in"),
            ] {
                assert!(
                    added.contains(&format!("\"{recorded}\"")),
                    "Android {major}: the patch does not record {what} ({recorded})"
                );
            }
        }
    }

    #[test]
    fn fr43_microg_and_google_play_exclude_each_other() {
        let signed = |certificate: &[u8]| InstalledPackage {
            version_code: 252432036,
            version_name: "0.3.18.252432".into(),
            signer_sha256: vec![Sha256::digest(certificate).to_vec()],
        };
        let microg = signed(&microg_certificate());
        // Google's Play services, as Android reports them to the agent: Google's certificate.
        let google = InstalledPackage {
            signer_sha256: vec![(0..32)
                .map(|i| {
                    u8::from_str_radix(&GOOGLE_CERTIFICATE_SHA256[i * 2..i * 2 + 2], 16).unwrap()
                })
                .collect()],
            ..signed(b"")
        };
        assert!(microg_signed(&microg));
        assert!(!microg_signed(&google));
        // A package that also carries another signer is not microG's release.
        let mut both = microg.clone();
        both.signer_sha256.push(google.signer_sha256[0].clone());
        assert!(!microg_signed(&both));

        // Neither installed: both may be.
        let nothing = PlayPackages::default();
        assert_eq!(microg_blocked(false, &nothing), None);
        assert_eq!(google_play_blocked(false, &nothing), None);
        assert_eq!(blocked(StoreId::MicroG, false, &nothing), None);

        // Google Play installed (or chosen and waiting for Android to start again): microG is
        // refused, with the reason.
        assert_eq!(
            microg_blocked(true, &nothing),
            Some(Exclusion::GooglePlayInstalled)
        );
        // Google Play removed, but its Play services still in the running system.
        let play = PlayPackages {
            services: Some(google.clone()),
            store: Some(google.clone()),
        };
        assert_eq!(
            microg_blocked(false, &play),
            Some(Exclusion::GooglePlayInstalled)
        );
        // Google's Play services are not microG, and do not block Google Play.
        assert!(!play.microg());
        assert_eq!(google_play_blocked(false, &play), None);
        assert_eq!(
            states(&[], &play, &MicrogSystem::default())[0].1,
            State::NotInstalled
        );

        // microG installed, either package: Google Play is refused, with the reason, and
        // microG shows as installed.
        for installed in [
            PlayPackages {
                services: Some(microg.clone()),
                store: Some(microg.clone()),
            },
            PlayPackages {
                services: None,
                store: Some(microg.clone()),
            },
        ] {
            assert_eq!(
                google_play_blocked(false, &installed),
                Some(Exclusion::MicrogInstalled)
            );
            assert_eq!(microg_blocked(false, &installed), None);
            assert_eq!(
                states(&[], &installed, &MicrogSystem::default())[0].1,
                State::UserApp {
                    version: "0.3.18.252432".into()
                }
            );
        }

        // The other stores have no rival.
        for id in ALL.into_iter().filter(|id| *id != StoreId::MicroG) {
            assert_eq!(blocked(id, true, &play), None);
        }

        // Each reason names the other and how to remove it; the codes are what the settings
        // apps read.
        let play = Exclusion::GooglePlayInstalled;
        assert!(play.reason().contains("Google Play is installed"));
        assert!(play.reason().contains("dsa gapps remove"));
        assert_eq!(play.code(), "google_play");
        let micro = Exclusion::MicrogInstalled;
        assert!(micro.reason().contains("microG is installed"));
        assert!(micro.reason().contains("dsa stores remove microg"));
        // Both say what changing deletes before it is done.
        for reason in [play.reason(), micro.reason()] {
            assert!(reason.contains("deletes the") && reason.contains("accounts"));
        }
        assert_eq!(micro.code(), "microg");
    }

    #[test]
    fn fr45_the_organization_lock_comes_before_the_microg_exclusion() {
        let signed = |certificate: &[u8]| InstalledPackage {
            version_code: 1,
            version_name: "1".into(),
            signer_sha256: vec![Sha256::digest(certificate).to_vec()],
        };
        let nothing = PlayPackages::default();
        let microg = PlayPackages {
            services: Some(signed(&microg_certificate())),
            store: None,
        };
        let google = PlayPackages {
            services: Some(signed(b"Google's certificate stands in here")),
            store: None,
        };

        // Nothing in the way: every store and Google Play may be installed.
        for id in ALL {
            assert_eq!(store_install_blocked(id, true, false, &nothing), None);
        }
        assert_eq!(google_play_install_blocked(true, false, &nothing), None);

        // The lock covers every store and microG, whatever the user's Android has, and it is
        // named first even where Google Play also stands in microG's way.
        for id in ALL {
            assert_eq!(
                store_install_blocked(id, false, false, &nothing),
                Some(Block::OrganizationStores)
            );
            assert_eq!(
                store_install_blocked(id, false, true, &google),
                Some(Block::OrganizationStores)
            );
        }
        // The Google Play lock comes before microG standing in Google Play's way.
        assert_eq!(
            google_play_install_blocked(false, false, &microg),
            Some(Block::OrganizationGooglePlay)
        );

        // Without the lock, the exclusion answers as before.
        assert_eq!(
            store_install_blocked(StoreId::MicroG, true, true, &nothing),
            Some(Block::Exclusion(Exclusion::GooglePlayInstalled))
        );
        assert_eq!(
            google_play_install_blocked(true, false, &microg),
            Some(Block::Exclusion(Exclusion::MicrogInstalled))
        );

        // The codes the settings apps read, and reasons that say who decides.
        assert_eq!(Block::OrganizationStores.code(), "organization");
        assert_eq!(Block::OrganizationGooglePlay.code(), "organization");
        assert!(Block::OrganizationStores
            .reason()
            .contains("managed by your organization"));
        assert!(Block::OrganizationStores
            .reason()
            .contains("alternative-stores"));
        assert!(Block::OrganizationGooglePlay
            .reason()
            .contains("google-play"));
        assert_eq!(
            Block::Exclusion(Exclusion::MicrogInstalled).reason(),
            Exclusion::MicrogInstalled.reason()
        );
    }

    #[test]
    fn fr43_microg_waits_for_a_restart_as_google_play_does() {
        let microg = PlayPackages {
            services: Some(InstalledPackage {
                version_code: 2,
                version_name: "0.3.20".into(),
                signer_sha256: vec![Sha256::digest(microg_certificate()).to_vec()],
            }),
            store: None,
        };
        let nothing = PlayPackages::default();
        let system = |chosen: bool, active, restart_needed| MicrogSystem {
            chosen: chosen.then(|| "0.3.19".to_string()),
            active,
            restart_needed,
            updated_unix_ms: 0,
        };
        let version = |version: &str| version.to_string();
        // Chosen, and waiting; then a part of the system, whose update Android tells.
        assert_eq!(
            microg_state(&nothing, &system(true, false, true)),
            State::WaitsForRestart {
                version: version("0.3.19")
            }
        );
        assert_eq!(
            microg_state(&microg, &system(true, true, false)),
            State::Installed {
                version: version("0.3.20")
            }
        );
        // Android is stopped.
        assert_eq!(
            microg_state(&nothing, &system(true, false, false)),
            State::Installed {
                version: version("0.3.19")
            }
        );
        // Removed, until Android starts again.
        assert_eq!(
            microg_state(&microg, &system(false, true, true)),
            State::LeavesAtRestart
        );
        // A user's app from before, as it was and once it is chosen for the system.
        assert_eq!(
            microg_state(&microg, &system(false, false, false)),
            State::UserApp {
                version: version("0.3.20")
            }
        );
        assert_eq!(
            microg_state(&microg, &system(true, false, true)),
            State::WaitsForRestart {
                version: version("0.3.19")
            }
        );
        assert_eq!(
            microg_state(&nothing, &system(false, false, false)),
            State::NotInstalled
        );
        // Google Play is refused while microG only waits, before Android has anything of it.
        assert_eq!(
            google_play_blocked(true, &nothing),
            Some(Exclusion::MicrogInstalled)
        );
    }
}
