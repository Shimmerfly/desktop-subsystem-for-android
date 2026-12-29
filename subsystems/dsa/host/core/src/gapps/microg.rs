//! microG as a part of the system, on the same add-on disk Google Play's image uses.
//!
//! As a user's app, microG may not wake an app that Android has put to sleep, nor hold any other
//! permission of the platform's own. So the user's choice puts it where Google Play services
//! would be: its two APKs, unchanged, go into the image as privileged apps of `/product`, with the
//! lists Android reads for such apps, and the guest lays the image over its system by the
//! same mounts from its next start.
//!
//! ```text
//! product/priv-app/GmsCore/GmsCore.apk             microG Services
//! product/priv-app/GmsCore/lib/<arch>/*.so         its native code for this processor
//! product/priv-app/MicrogCompanion/...apk          microG Companion
//! product/etc/permissions/dsa-gapps-privapp-permissions.xml
//!                                                  every permission the two ask for
//! product/etc/default-permissions/dsa-microg.xml   what they are granted without a question
//! product/etc/sysconfig/dsa-microg.xml             no battery optimisation, not stopped at first
//! ```
//!
//! Android takes the APKs of its system partitions without checking their signature, so the host
//! checks it here, whole, and not only the certificate's fingerprint. The native code is taken out
//! of the APK because Android unpacks no library of a system app, and microG's are compressed.
//! DSA ships nothing of microG: it is downloaded from microG's own release, and what was
//! downloaded is deleted once the image is made.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::package::{self, add_from_disk, overlaid_folders, Built, Permissions};
use super::{GappsPackage, Progress, Stage, Target, IMAGE_FORMAT};
use crate::alt_stores::{
    self, ApkSource, PlayPackages, Store, PLAY_SERVICES_PACKAGE, PLAY_STORE_PACKAGE,
};
use crate::apk_info::zip::Archive;
use crate::apk_info::{signing, verify, ApkInfo};
use crate::erofs::Stream;
use crate::update::store::Fetch;

/// What [`GappsPackage::variant`] says of microG.
pub const VARIANT: &str = "microg";
/// Where microG Services' folder is in the image.
const SERVICES_DIR: &str = "product/priv-app/GmsCore";
/// Where microG Services is in the image.
pub const SERVICES_APK: &str = "product/priv-app/GmsCore/GmsCore.apk";
/// Where microG Companion is in the image.
pub const COMPANION_APK: &str = "product/priv-app/MicrogCompanion/MicrogCompanion.apk";
/// The system configuration the image carries for microG.
pub const SYSCONFIG: &str = "product/etc/sysconfig/dsa-microg.xml";
/// The runtime permissions the image has Android grant microG.
pub const DEFAULT_PERMISSIONS: &str = "product/etc/default-permissions/dsa-microg.xml";
/// The largest native library taken out of an APK.
const MAX_LIBRARY: usize = 256 << 20;

/// The runtime permissions microG has from the start, each only where its manifest asks for it:
/// what push, the accounts and the location other apps ask it for need before the user opens
/// microG. It asks for the rest (contacts, camera, SMS, storage) itself when it is used.
const GRANTED: [&str; 5] = [
    "android.permission.POST_NOTIFICATIONS",
    "android.permission.GET_ACCOUNTS",
    "android.permission.ACCESS_COARSE_LOCATION",
    "android.permission.ACCESS_FINE_LOCATION",
    "android.permission.ACCESS_BACKGROUND_LOCATION",
];

/// One of microG's APKs, downloaded and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Apk {
    pub package: String,
    pub path: PathBuf,
    pub version_code: i64,
    /// The permissions it asks for.
    permissions: Vec<String>,
    /// The processors its native code is for; empty when it has none.
    abis: Vec<String>,
}

/// microG's newest release, downloaded and checked for one Android. The files are deleted
/// when this is dropped.
pub struct Release {
    dir: PathBuf,
    /// microG Services, then microG Companion.
    pub apks: Vec<Apk>,
    /// What is recorded of it once its image is on the add-on disk.
    pub package: GappsPackage,
}

impl Drop for Release {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The version code microG's release names a file with: `<package>-<version code>.apk`.
fn version_code_of(source: &ApkSource) -> Option<i64> {
    source
        .url
        .rsplit('/')
        .next()?
        .strip_prefix(source.package)?
        .strip_prefix('-')?
        .strip_suffix(".apk")?
        .parse()
        .ok()
}

/// Whether microG's newest release holds something newer than what Android has (`play`). Only the
/// release's description is read, not its files.
pub fn is_newer(store: &Store, fetch: &dyn Fetch, play: &PlayPackages) -> Result<bool, String> {
    Ok(alt_stores::apk_urls(store, fetch)?
        .iter()
        .any(|source| newer_than(play, source.package, version_code_of(source).unwrap_or(0))))
}

/// Whether `code` is newer than the version of `package` Android has.
pub fn newer_than(play: &PlayPackages, package: &str, code: i64) -> bool {
    let installed = match package {
        PLAY_SERVICES_PACKAGE => play.services.as_ref(),
        PLAY_STORE_PACKAGE => play.store.as_ref(),
        _ => None,
    };
    installed.is_none_or(|installed| code > installed.version_code)
}

/// Downloads microG's newest release for `target` into `dir`, a folder of its own that goes with
/// what is returned, and checks each APK: its package and certificate as any store's, its
/// whole signature, and whether it runs on `target`. Nothing stays when one is refused.
pub fn download(
    store: &Store,
    fetch: &dyn Fetch,
    target: &Target,
    dir: &Path,
    progress: &mut dyn FnMut(Progress),
) -> Result<Release, String> {
    let at = |stage| Progress {
        stage,
        done: 0,
        total: 0,
    };
    let result = (|| {
        progress(at(Stage::Listing));
        let sources = alt_stores::apk_urls(store, fetch)?;
        progress(at(Stage::Downloading));
        let paths = alt_stores::download_from(store, &sources, fetch, dir)?;
        let mut apks = Vec::new();
        let mut version = String::new();
        for path in paths {
            let (apk, name) = checked(store, target, &path)?;
            if apk.package == store.package {
                version = name;
            }
            apks.push(apk);
        }
        let file = |source: &ApkSource| source.url.rsplit('/').next().map(str::to_string);
        let package = GappsPackage {
            variant: VARIANT.to_string(),
            version,
            android_version: format!("{}.0", target.sdk - 20),
            sdk: target.sdk,
            arch: target.arch.to_string(),
            file: sources
                .iter()
                .filter_map(file)
                .collect::<Vec<_>>()
                .join(", "),
            source: sources
                .first()
                .and_then(|source| source.url.rsplit_once('/'))
                .map(|(release, _)| release.to_string())
                .unwrap_or_default(),
            md5: String::new(),
            image_format: IMAGE_FORMAT,
            services: None,
            permissions: permissions_of(&apks),
            updated_unix_ms: crate::backup::now_ms(),
        };
        Ok(Release {
            dir: dir.to_path_buf(),
            apks,
            package,
        })
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(dir);
    }
    result
}

/// Reads the APK at `path` and checks what the download did not: its signature over the whole
/// file, and that it runs on `target`. Returns it with its version's name.
fn checked(store: &Store, target: &Target, path: &Path) -> Result<(Apk, String), String> {
    let info = ApkInfo::read(path)?;
    let refused = |why: String| format!("{} of {} {why}", info.package, store.name);
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let certificate = verify::verify(BufReader::new(file))
        .map_err(|why| refused(format!("was not taken: {why}")))?;
    if !signing::certificate_is(&Sha256::digest(&certificate), store.certificate_sha256) {
        return Err(refused(
            "was not taken: it is signed by someone else".into(),
        ));
    }
    if info.min_sdk > target.sdk {
        return Err(refused(format!(
            "needs API level {}, and Android here has {}",
            info.min_sdk, target.sdk
        )));
    }
    let abi = abi_of(target);
    if !info.abis.is_empty() && !info.abis.iter().any(|has| has == abi) {
        return Err(refused(format!(
            "has native code for {} only, not for this processor ({abi})",
            info.abis.join(", ")
        )));
    }
    Ok((
        Apk {
            version_code: info.version_code,
            permissions: info.permissions.iter().map(|p| p.name.clone()).collect(),
            abis: info.abis.clone(),
            package: info.package.clone(),
            path: path.to_path_buf(),
        },
        info.version_name.clone().unwrap_or_default(),
    ))
}

/// The ABI of `target`'s processor, as an APK names the folder of its native code.
fn abi_of(target: &Target) -> &'static str {
    match target.arch {
        "arm64" => crate::native_abi::ARM64,
        _ => crate::native_abi::X86_64,
    }
}

/// A digest of every permission `apks` ask for. The image's list names those of the release it
/// was made from, so a later release that asks for others needs the image made again.
fn permissions_of(apks: &[Apk]) -> String {
    let asked: BTreeSet<String> = apks
        .iter()
        .flat_map(|apk| {
            apk.permissions
                .iter()
                .map(|permission| format!("{} {permission}\n", apk.package))
        })
        .collect();
    let mut digest = Sha256::new();
    for line in &asked {
        digest.update(line.as_bytes());
    }
    crate::hex::encode(&digest.finalize())
}

/// Makes the image of `release` for `target` at `image`. An APK whose manifest cannot be read
/// refuses it: the image's list could then miss a permission, and Android stops at every
/// boot at a privileged permission no list names.
pub fn build_image(release: &Release, target: &Target, image: &Path) -> Result<Built, String> {
    let result = write_image(release, target, image);
    if result.is_err() {
        let _ = std::fs::remove_file(image);
    }
    result
}

fn write_image(release: &Release, target: &Target, image: &Path) -> Result<Built, String> {
    let out =
        File::create(image).map_err(|e| format!("{} cannot be written: {e}", image.display()))?;
    let mut builder = Stream::new(BufWriter::new(out))?;
    for folder in overlaid_folders() {
        builder.add_dir(&folder)?;
    }
    let mut permissions = Permissions::default();
    let mut files = 0;
    for apk in &release.apks {
        let place = if apk.package == PLAY_SERVICES_PACKAGE {
            SERVICES_APK
        } else {
            COMPANION_APK
        };
        add_from_disk(&mut builder, place, &apk.path)?;
        let open = || {
            File::open(&apk.path)
                .map(BufReader::new)
                .map_err(|e| format!("{} cannot be read: {e}", apk.path.display()))
        };
        permissions.read_apk(place, open()?);
        files += 1;
        if apk.abis.is_empty() {
            continue;
        }
        let from = format!("lib/{}/", abi_of(target));
        let folder = place.rsplit_once('/').map_or(SERVICES_DIR, |(dir, _)| dir);
        let mut archive = Archive::open(open()?)?;
        for entry in archive.entries.clone() {
            let Some(name) = entry
                .name
                .strip_prefix(&from)
                .filter(|name| name.ends_with(".so") && !name.contains('/'))
            else {
                continue;
            };
            let library = archive.read(&entry, MAX_LIBRARY)?;
            builder.add_file(&format!("{folder}/lib/{}/{name}", target.arch), &library)?;
            files += 1;
        }
    }
    if let Some(unread) = permissions.unread().first() {
        return Err(format!(
            "the permissions {unread} asks for could not be read, and Android would not start \
             with one that is not listed; no image was made"
        ));
    }
    builder.add_file(SYSCONFIG, sysconfig().as_bytes())?;
    builder.add_file(
        DEFAULT_PERMISSIONS,
        default_permissions(&release.apks).as_bytes(),
    )?;
    permissions.check_verifiers()?;
    let allowlisted = permissions.write(&mut builder)?;
    let mut out = builder.finish()?;
    out.flush()
        .map_err(|e| format!("{} cannot be written: {e}", image.display()))?;
    Ok(Built {
        // The two lists above, and the permission list of each partition.
        files: files + 2 + package::PARTITIONS.len(),
        left_out: 0,
        allowlisted,
        unread: Vec::new(),
        services_version: None,
    })
}

/// The system configuration for microG. Google's own for Play services exempts them from battery
/// and data saving the same way: they hold the push connection of every app. Android keeps a system
/// app with a launcher icon stopped until it is first opened, and a stopped app hears no boot, so
/// without the last two no push would arrive before the user opens microG.
fn sysconfig() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <!-- Made by DSA when it made this image of microG. -->\n\
         <config>\n    \
         <allow-in-power-save package=\"{PLAY_SERVICES_PACKAGE}\" />\n    \
         <allow-in-data-usage-save package=\"{PLAY_SERVICES_PACKAGE}\" />\n    \
         <allow-unthrottled-location package=\"{PLAY_SERVICES_PACKAGE}\" />\n    \
         <initial-package-state package=\"{PLAY_SERVICES_PACKAGE}\" stopped=\"false\" />\n    \
         <initial-package-state package=\"{PLAY_STORE_PACKAGE}\" stopped=\"false\" />\n\
         </config>\n"
    )
}

/// The list of the [`GRANTED`] permissions each of `apks` asks for. None is fixed, so the user
/// can take each back.
fn default_permissions(apks: &[Apk]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <!-- Made by DSA when it made this image of microG. -->\n\
         <exceptions>\n",
    );
    for apk in apks {
        out.push_str(&format!("    <exception package=\"{}\">\n", apk.package));
        for permission in GRANTED {
            if apk.permissions.iter().any(|asked| asked == permission) {
                out.push_str(&format!(
                    "        <permission name=\"{permission}\" fixed=\"false\" />\n"
                ));
            }
        }
        out.push_str("    </exception>\n");
    }
    out.push_str("</exceptions>\n");
    out
}

#[cfg(any(test, feature = "conformance"))]
pub mod fixture {
    //! microG's release for the tests: its two APKs with small files, signed by the test key.

    use super::*;
    use crate::alt_stores::{StoreId, MICROG_DOWNLOADS, MICROG_RELEASES};
    use crate::apk_info::axml::TYPE_INT_DEC;
    use crate::apk_info::fixture::{document, Attr, El};
    use crate::apk_info::{attr, verify::fixture};

    /// What microG Services 0.3.19 asks for, of the kinds that matter here: privileged on Android
    /// 16 and 17, granted at first use, and one no platform declares.
    pub const SERVICES_PERMISSIONS: [&str; 24] = [
        "android.permission.INTERNET",
        "android.permission.POST_NOTIFICATIONS",
        "android.permission.GET_ACCOUNTS",
        "android.permission.READ_CONTACTS",
        "android.permission.ACCESS_COARSE_LOCATION",
        "android.permission.ACCESS_FINE_LOCATION",
        "android.permission.ACCESS_BACKGROUND_LOCATION",
        "android.permission.CHANGE_DEVICE_IDLE_TEMP_WHITELIST",
        "android.permission.DUMP",
        "android.permission.INSTALL_LOCATION_PROVIDER",
        "android.permission.INTERACT_ACROSS_USERS",
        "android.permission.LOCATION_HARDWARE",
        "android.permission.MANAGE_USB",
        "android.permission.MODIFY_PHONE_STATE",
        "android.permission.NETWORK_SCAN",
        "android.permission.PROVIDE_DEFAULT_ENABLED_CREDENTIAL_SERVICE",
        "android.permission.PROVIDE_REMOTE_CREDENTIALS",
        "android.permission.START_ACTIVITIES_FROM_BACKGROUND",
        "android.permission.UPDATE_APP_OPS_STATS",
        "android.permission.UPDATE_DEVICE_STATS",
        "android.permission.WATCH_APPOPS",
        "android.permission.INTERACT_ACROSS_PROFILES",
        "android.permission.SYSTEM_ALERT_WINDOW",
        "android.permission.FAKE_PACKAGE_SIGNATURE",
    ];
    /// What microG Companion 0.3.19 asks for, of the same kinds.
    pub const COMPANION_PERMISSIONS: [&str; 6] = [
        "android.permission.POST_NOTIFICATIONS",
        "android.permission.INSTALL_PACKAGES",
        "android.permission.DELETE_PACKAGES",
        "android.permission.INTERACT_ACROSS_USERS",
        "android.permission.QUERY_ALL_PACKAGES",
        "android.permission.FAKE_PACKAGE_SIGNATURE",
    ];

    /// microG as a store whose certificate is the test key's.
    pub fn store() -> Store {
        let digest = crate::hex::encode(&Sha256::digest(fixture::certificate()));
        Store {
            certificate_sha256: Box::leak(digest.into_boxed_str()),
            ..StoreId::MicroG.store()
        }
    }

    /// An APK of `package` at version `code`, running from API level `min_sdk`, asking for
    /// `permissions`, with a native library for each of `abis`, signed with the test key.
    pub fn apk(
        package: &str,
        code: u32,
        min_sdk: u32,
        permissions: &[&str],
        abis: &[&str],
    ) -> Vec<u8> {
        let name = format!("0.3.{code}");
        let number = |name: &'static str, id, value| Attr::Typed(name, id, TYPE_INT_DEC, value);
        let mut elements = vec![
            El(
                "manifest",
                vec![
                    Attr::Str("package", 0, package),
                    number("versionCode", attr::VERSION_CODE, code),
                    Attr::Str("versionName", attr::VERSION_NAME, &name),
                ],
                false,
            ),
            El(
                "uses-sdk",
                vec![number("minSdkVersion", attr::MIN_SDK_VERSION, min_sdk)],
                true,
            ),
        ];
        for permission in permissions {
            elements.push(El(
                "uses-permission",
                vec![Attr::Str("name", attr::NAME, permission)],
                true,
            ));
        }
        let manifest = document(&elements);
        let libraries: Vec<(String, Vec<u8>)> = abis
            .iter()
            .map(|abi| {
                (
                    format!("lib/{abi}/libconscrypt_gmscore_jni.so"),
                    format!("code for {abi}").into_bytes(),
                )
            })
            .collect();
        let mut entries = vec![("AndroidManifest.xml", &manifest[..])];
        entries.extend(
            libraries
                .iter()
                .map(|(name, data)| (name.as_str(), &data[..])),
        );
        fixture::signed(&entries)
    }

    /// The release at version `code`, as microG publishes one: what each address serves.
    pub fn release(code: u32) -> Vec<(String, Vec<u8>)> {
        release_asking(code, &SERVICES_PERMISSIONS)
    }

    /// As [`release`], with microG Services asking for `permissions`.
    pub fn release_asking(code: u32, permissions: &[&str]) -> Vec<(String, Vec<u8>)> {
        release_of(vec![
            (
                PLAY_SERVICES_PACKAGE,
                code,
                apk(
                    PLAY_SERVICES_PACKAGE,
                    code,
                    19,
                    permissions,
                    &["arm64-v8a", "armeabi-v7a", "x86", "x86_64"],
                ),
            ),
            (
                PLAY_STORE_PACKAGE,
                code,
                apk(PLAY_STORE_PACKAGE, code, 19, &COMPANION_PERMISSIONS, &[]),
            ),
        ])
    }

    /// The release that holds `apks`, each a package, a version code and the file.
    pub fn release_of(apks: Vec<(&str, u32, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
        let mut assets = Vec::new();
        let mut served = Vec::new();
        for (package, code, apk) in apks {
            let name = format!("{package}-{code}.apk");
            let url = format!("{MICROG_DOWNLOADS}v0.3.{code}/{name}");
            assets.push(serde_json::json!({ "name": name, "browser_download_url": url }));
            served.push((url, apk));
        }
        let described = serde_json::json!({ "assets": assets }).to_string();
        served.push((MICROG_RELEASES.to_string(), described.into_bytes()));
        served
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apk::InstalledPackage;
    use crate::gapps::privapp;
    use std::collections::{BTreeMap, HashMap};

    struct Served(HashMap<String, Vec<u8>>);
    impl Fetch for Served {
        fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
            let body = self.0.get(url).ok_or_else(|| format!("404 for {url}"))?;
            out.write_all(body).map_err(|e| e.to_string())?;
            Ok(body.len() as u64)
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsa-microg-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fetch_release(
        name: &str,
        served: Vec<(String, Vec<u8>)>,
        target: &Target,
    ) -> Result<(Release, PathBuf), String> {
        let dir = scratch(name);
        let served = Served(served.into_iter().collect());
        let work = dir.join("release");
        download(&fixture::store(), &served, target, &work, &mut |_| {})
            .map(|release| (release, dir.clone()))
            .inspect_err(|_| assert!(!work.exists(), "a refused release leaves nothing"))
    }

    #[test]
    fn fr43_microg_is_a_privileged_app_on_each_android_and_processor() {
        for sdk in crate::gapps::SDKS {
            for (abi, arch, other) in [
                ("x86_64", "x86_64", "arm64"),
                ("arm64-v8a", "arm64", "x86_64"),
            ] {
                let target = Target::for_guest(sdk, abi).unwrap();
                let (release, dir) =
                    fetch_release(&format!("{sdk}-{arch}"), fixture::release(19), &target).unwrap();
                assert_eq!(release.package.variant, VARIANT);
                assert_eq!(release.package.version, "0.3.19");
                assert_eq!((release.package.sdk, &*release.package.arch), (sdk, arch));
                let image = dir.join("image");
                let built = build_image(&release, &target, &image).unwrap();
                let files = crate::erofs::read::files(&std::fs::read(&image).unwrap());
                assert_eq!(built.files, files.len());
                // The APKs as they were downloaded, so that their signature stays good.
                for (apk, place) in release.apks.iter().zip([SERVICES_APK, COMPANION_APK]) {
                    assert_eq!(files[place], std::fs::read(&apk.path).unwrap());
                }
                // Native code for this processor alone.
                assert_eq!(
                    files[&format!("{SERVICES_DIR}/lib/{arch}/libconscrypt_gmscore_jni.so")],
                    format!("code for {abi}").into_bytes()
                );
                assert!(!files
                    .keys()
                    .any(|path| path.contains(&format!("lib/{other}/"))));

                // Every permission either asks for is on the list of the partition they are in.
                let list = &files[&format!("product/etc/permissions/{}", privapp::FILE_NAME)];
                let mut granted = BTreeMap::new();
                privapp::read_list(std::str::from_utf8(list).unwrap(), &mut granted);
                for (package, asked) in [
                    (PLAY_SERVICES_PACKAGE, &fixture::SERVICES_PERMISSIONS[..]),
                    (PLAY_STORE_PACKAGE, &fixture::COMPANION_PERMISSIONS[..]),
                ] {
                    for permission in asked {
                        assert!(
                            granted[package].granted.contains(*permission),
                            "{permission}"
                        );
                    }
                }
                drop(release);
                assert!(!dir.join("release").exists(), "the downloads are deleted");
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    #[test]
    fn fr43_microg_is_awake_from_the_first_start_and_has_what_push_needs() {
        let target = Target::for_guest(37, "x86_64").unwrap();
        let (release, dir) = fetch_release("config", fixture::release(19), &target).unwrap();
        let image = dir.join("image");
        build_image(&release, &target, &image).unwrap();
        let files = crate::erofs::read::files(&std::fs::read(&image).unwrap());
        let config = std::str::from_utf8(&files[SYSCONFIG]).unwrap();
        for line in [
            "<allow-in-power-save package=\"com.google.android.gms\" />",
            "<allow-in-data-usage-save package=\"com.google.android.gms\" />",
            "<initial-package-state package=\"com.google.android.gms\" stopped=\"false\" />",
        ] {
            assert!(config.contains(line), "{line} in {config}");
        }
        let grants = std::str::from_utf8(&files[DEFAULT_PERMISSIONS]).unwrap();
        let (services, companion) = grants
            .split_once("<exception package=\"com.android.vending\">")
            .unwrap();
        for permission in GRANTED {
            assert!(services.contains(permission), "{permission}");
        }
        // Only what an app asks for, and nothing it can ask the user for when it is used.
        assert!(companion.contains("POST_NOTIFICATIONS"));
        assert!(!companion.contains("LOCATION"));
        assert!(!grants.contains("READ_CONTACTS") && !grants.contains("fixed=\"true\""));
        drop(release);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr43_a_microg_release_that_is_not_good_leaves_nothing() {
        let target = Target::for_guest(36, "x86_64").unwrap();
        let services = |code, min_sdk, abis: &[&str]| {
            fixture::apk(PLAY_SERVICES_PACKAGE, code, min_sdk, &[], abis)
        };
        let companion = || {
            (
                PLAY_STORE_PACKAGE,
                19,
                fixture::apk(PLAY_STORE_PACKAGE, 19, 19, &[], &[]),
            )
        };
        let mut changed = services(19, 19, &["x86_64"]);
        let at = changed
            .windows(8)
            .position(|window| window == b"code for")
            .unwrap();
        changed[at] ^= 1;
        for (name, apk, why) in [
            ("changed", changed, "changed after it was signed"),
            ("newer", services(19, 38, &["x86_64"]), "needs API level 38"),
            (
                "arm",
                services(19, 19, &["arm64-v8a"]),
                "not for this processor",
            ),
        ] {
            let served = fixture::release_of(vec![(PLAY_SERVICES_PACKAGE, 19, apk), companion()]);
            let error = fetch_release(name, served, &target).err().unwrap();
            assert!(error.contains(why), "{name}: {error}");
            let _ = std::fs::remove_dir_all(scratch(name));
        }
    }

    #[test]
    fn fr43_a_newer_microg_is_told_from_the_releases_file_names() {
        let served = Served(fixture::release(19).into_iter().collect());
        let has = |services, store| {
            let package = |code| InstalledPackage {
                version_code: code,
                version_name: String::new(),
                signer_sha256: Vec::new(),
            };
            PlayPackages {
                services: Some(package(services)),
                store: Some(package(store)),
            }
        };
        let newer = |play| is_newer(&fixture::store(), &served, &play).unwrap();
        assert!(newer(has(18, 19)));
        assert!(newer(has(19, 18)));
        assert!(!newer(has(19, 19)));
        assert!(!newer(has(20, 20)), "never an older one");
    }

    #[test]
    fn fr43_a_release_that_asks_for_other_permissions_is_told_apart() {
        let target = Target::for_guest(37, "x86_64").unwrap();
        let asked = |name: &str, served| {
            let (release, dir) = fetch_release(name, served, &target).unwrap();
            let asked = release.package.permissions.clone();
            drop(release);
            let _ = std::fs::remove_dir_all(dir);
            asked
        };
        let first = asked("asks-1", fixture::release(19));
        assert_eq!(first, asked("asks-2", fixture::release(20)));
        let more = fixture::release_asking(20, &["android.permission.BACKUP"]);
        assert_ne!(first, asked("asks-3", more));
    }
}
