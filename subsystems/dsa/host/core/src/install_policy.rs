//! Which installs Android lets through: the install policy and the rule that decides each
//! install by it.
//!
//! The policy is one of three modes and an allowlist:
//!
//! - `open` (the default): every install goes through, as on any Android.
//! - `no-sideload`: an install a store app made (Google Play, or one of the alternative stores
//!   DSA installs) goes through, and so does an APK signed by a certificate on the allowlist.
//!   Everything else is refused: an APK a browser or a file app opened, DSA's own install
//!   window, drag and drop and `dsa install`, and adb.
//! - `allowlist`: only an APK signed by a certificate on the allowlist goes through, whoever
//!   installs it, a store app included. Updates of installed apps follow the same rule.
//!
//! The guest's agent is Android's required package verifier, so every install, by any path,
//! waits for its answer. It asks the host, and the host answers with [`decide`]. DSA's install
//! window asks [`decide`] too before it sends an APK, so an install that would be refused is
//! not started. The rule lives here once for every host.

use crate::android_settings::AndroidSettings;
use crate::apk_info::signing::{certificate_hex_is, normalise_certificate_sha256};

/// The install policy's words in each interface language. They are this module's own, built on
/// the shared [`crate::ui_language::UiLanguage`], so the shared word tables know nothing of the
/// install policy.
#[path = "ui_text/install_policy.rs"]
pub mod ui_text;

/// The agent's package: an install it makes is one the host sent (the install window, drag
/// and drop, `dsa install`, and the stores and apps DSA installs itself).
pub const AGENT_PACKAGE: &str = "io.github.thisisthepy.dsa.agent";

/// Google Play's package. Its installs count as a store's only while it is a system app, as
/// DSA's Google Play installer makes it: a user app cannot take a system app's package name, so
/// no other app can pass for it.
pub const GOOGLE_PLAY_PACKAGE: &str = "com.android.vending";

/// The installer packages adb installs have: the shell, or none when `pm` ran as root.
const ADB_INSTALLERS: [&str; 2] = ["com.android.shell", ""];

/// How far installs are restricted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, PartialOrd, Ord, Hash)]
pub enum Mode {
    /// Every install goes through.
    #[default]
    Open,
    /// Store installs, and APKs signed by an allowlisted certificate.
    NoSideload,
    /// Only APKs signed by an allowlisted certificate.
    Allowlist,
}

/// Every mode, from the least restricted to the most.
pub const MODES: [Mode; 3] = [Mode::Open, Mode::NoSideload, Mode::Allowlist];

impl Mode {
    /// The name the settings, the command line and the organization's policy use.
    pub fn code(self) -> &'static str {
        match self {
            Mode::Open => "open",
            Mode::NoSideload => "no-sideload",
            Mode::Allowlist => "allowlist",
        }
    }

    /// The mode `text` names, ignoring case and the spaces around it.
    pub fn from_code(text: &str) -> Option<Mode> {
        let lower = text.trim().to_ascii_lowercase();
        MODES.into_iter().find(|mode| mode.code() == lower)
    }

    /// As [`Mode::from_code`], with the reason when `text` names no mode.
    pub fn parse(text: &str) -> Result<Mode, String> {
        Mode::from_code(text).ok_or_else(|| {
            format!(
                "the install policy is open, no-sideload or allowlist, not {:?}",
                text.trim()
            )
        })
    }

    /// Whether any install is refused in this mode.
    pub fn restricted(self) -> bool {
        self != Mode::Open
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

/// One allowlist entry: a signing certificate, by its SHA-256, and optionally the one package
/// it is allowed for. Without a package, every app that certificate signs is allowed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AllowEntry {
    /// 64 lower-case hex digits.
    pub sha256: String,
    /// The package, or `None` for every package of the certificate.
    pub package: Option<String>,
}

impl AllowEntry {
    /// An entry as people write it: the certificate's SHA-256 (in any form apksigner and
    /// keytool print it), then optionally a space and the package. `package:sha256` and
    /// `sha256 package` both read, so an entry copied from either order works.
    pub fn parse(text: &str) -> Result<AllowEntry, String> {
        let text = text.trim();
        let (first, rest) = match text.split_once(char::is_whitespace) {
            Some((first, rest)) => (first, rest.trim()),
            None => (text, ""),
        };
        if rest.is_empty() {
            // One word: a certificate, or `package=sha256`.
            if let Some((package, sha)) = first.split_once('=') {
                return AllowEntry::of(sha, Some(package));
            }
            return AllowEntry::of(first, None);
        }
        // Two words: whichever is the certificate.
        match normalise_certificate_sha256(first) {
            Ok(_) => AllowEntry::of(first, Some(rest)),
            Err(_) => AllowEntry::of(rest, Some(first)),
        }
    }

    fn of(sha256: &str, package: Option<&str>) -> Result<AllowEntry, String> {
        let sha256 = normalise_certificate_sha256(sha256)?;
        let package = match package.map(str::trim).filter(|p| !p.is_empty()) {
            Some(package) if crate::apk::valid_package_name(package) => Some(package.to_string()),
            Some(package) => {
                return Err(format!(
                    "{package:?} is not an Android package name, such as com.example.notes"
                ))
            }
            None => None,
        };
        Ok(AllowEntry { sha256, package })
    }

    /// Whether this entry allows `package` signed by the certificate `signer` (hex).
    pub fn allows(&self, package: &str, signer: &str) -> bool {
        certificate_hex_is(signer, &self.sha256)
            && self.package.as_deref().is_none_or(|only| only == package)
    }
}

impl std::fmt::Display for AllowEntry {
    /// The certificate, then the package after a space when there is one: what
    /// [`AllowEntry::parse`] reads back.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.package {
            Some(package) => write!(f, "{} {package}", self.sha256),
            None => f.write_str(&self.sha256),
        }
    }
}

/// Reads a list of allowlist entries, one per item, dropping the same entry given twice and
/// keeping them in order. The first item that does not read refuses the whole list, with why.
pub fn parse_allowlist<S: AsRef<str>>(items: &[S]) -> Result<Vec<AllowEntry>, String> {
    let mut entries: Vec<AllowEntry> = Vec::new();
    for item in items {
        if item.as_ref().trim().is_empty() {
            continue;
        }
        let entry = AllowEntry::parse(item.as_ref())?;
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    entries.sort();
    Ok(entries)
}

/// The install policy: the mode and the allowlist.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallPolicy {
    pub mode: Mode,
    pub allowlist: Vec<AllowEntry>,
}

impl InstallPolicy {
    /// The allowlist as text, one entry per item.
    pub fn allowlist_text(&self) -> Vec<String> {
        self.allowlist.iter().map(ToString::to_string).collect()
    }

    /// Whether moving from `self` to `wanted` loosens the policy: a less restricted mode, or an
    /// allowlist entry `self` does not have. Loosening needs the host administrator's approval;
    /// tightening (a more restricted mode, or fewer entries) does not, being the safer side.
    pub fn loosened_by(&self, wanted: &InstallPolicy) -> Vec<String> {
        let mut loosened = Vec::new();
        if wanted.mode < self.mode {
            loosened.push(format!(
                "the install policy from {} to {}",
                self.mode, wanted.mode
            ));
        }
        for entry in &wanted.allowlist {
            if !self.allowlist.contains(entry) {
                loosened.push(format!("the allowlist entry {entry}"));
            }
        }
        loosened
    }

    /// Whether an APK of `package` signed by any of `signers` (hex) is on the allowlist.
    pub fn allowlisted(&self, package: &str, signers: &[String]) -> bool {
        signers.iter().any(|signer| {
            self.allowlist
                .iter()
                .any(|entry| entry.allows(package, signer))
        })
    }
}

/// Who made an install, as the guest's package manager names it, with what the host needs to
/// tell a store from an app that took a store's package name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallerFacts {
    /// The installing package (Android's initiating installer); empty when Android names none.
    pub package: String,
    /// Whether that package is a system app.
    pub system: bool,
    /// The SHA-256 of its signing certificates, as hex.
    pub signers: Vec<String>,
}

/// Who made an install, by kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installer {
    /// A store app, by name: Google Play (a system app), or an alternative store signed by the
    /// certificate DSA records for it.
    Store(&'static str),
    /// DSA's host: the install window, drag and drop, `dsa install`, and what DSA installs.
    Host,
    /// adb.
    Adb,
    /// Any other app: a browser, a file app, an app updating itself. The package is kept.
    App(String),
}

impl Installer {
    /// The kind of installer `facts` describe.
    pub fn of(facts: &InstallerFacts) -> Installer {
        let package = facts.package.trim();
        if ADB_INSTALLERS.contains(&package) {
            return Installer::Adb;
        }
        if package == AGENT_PACKAGE {
            return Installer::Host;
        }
        // microG Companion is a system app under the Play Store's name too, and its certificate
        // tells it: it is one of the alternative stores below.
        let microg = facts
            .signers
            .iter()
            .any(|signer| certificate_hex_is(signer, crate::alt_stores::MICROG_CERTIFICATE_SHA256));
        if package == GOOGLE_PLAY_PACKAGE && facts.system && !microg {
            return Installer::Store("Google Play");
        }
        for id in crate::alt_stores::ALL {
            let store = id.store();
            if store.packages().any(|name| name == package)
                && facts
                    .signers
                    .iter()
                    .any(|signer| certificate_hex_is(signer, store.certificate_sha256))
            {
                return Installer::Store(store.name);
            }
        }
        Installer::App(package.to_string())
    }

    /// The installer in words, for the log and a refusal's reason.
    pub fn describe(&self) -> String {
        match self {
            Installer::Store(name) => format!("the store {name}"),
            Installer::Host => "DSA (the install window, drag and drop or dsa install)".into(),
            Installer::Adb => "adb".into(),
            Installer::App(package) => format!("the app {package}"),
        }
    }
}

/// One install Android asks about.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallRequest {
    /// The package being installed or updated.
    pub package: String,
    /// The app's name, when the APK gives one; empty otherwise.
    pub label: String,
    /// The SHA-256 of the APK's signing certificates, as hex.
    pub signers: Vec<String>,
    pub installer: InstallerFacts,
}

impl InstallRequest {
    /// The app's name for people: its label, or its package when it has none.
    pub fn name(&self) -> &str {
        match self.label.trim() {
            "" => &self.package,
            label => label,
        }
    }

    /// The signing certificates in words, for the log.
    pub fn signers_text(&self) -> String {
        if self.signers.is_empty() {
            "no signer".to_string()
        } else {
            self.signers
                .iter()
                .map(|signer| normalise_certificate_sha256(signer).unwrap_or(signer.clone()))
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

/// What the organization's policy locks apart from the install mode, which [`decide`] needs to
/// refuse an install that would go around the lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Locks {
    /// Whether the alternative stores and microG may be installed. True unless the
    /// organization's policy turns them off.
    pub alternative_stores: bool,
}

impl Default for Locks {
    fn default() -> Locks {
        Locks {
            alternative_stores: true,
        }
    }
}

/// Whether `policy` and `locks` may refuse any install: a restricted mode, or a lock. The guest
/// then refuses an install it cannot ask the host about, and Android refuses one its verifier
/// did not answer in time, so nothing goes through for being slow.
pub fn refuses_any(policy: &InstallPolicy, locks: Locks) -> bool {
    policy.mode.restricted() || !locks.alternative_stores
}

/// How [`decide`] answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// Refused, with the reason in words a person can act on.
    Refused(String),
}

impl Verdict {
    pub fn allowed(&self) -> bool {
        matches!(self, Verdict::Allowed)
    }
}

/// Whether the install `request` may go through under `policy` and `locks`.
pub fn decide(policy: &InstallPolicy, locks: Locks, request: &InstallRequest) -> Verdict {
    let installer = Installer::of(&request.installer);
    if !locks.alternative_stores {
        use crate::alt_stores::StoreId;
        let store = crate::alt_stores::ALL
            .into_iter()
            .map(|id| id.store())
            .find(|store| store.packages().any(|package| package == request.package));
        // microG takes the package names of Google Play services and the Play Store, which
        // Google Play updates itself under; those updates are Google Play's, not microG.
        let play_update = installer == Installer::Store("Google Play")
            && store.map(|store| store.id) == Some(StoreId::MicroG);
        if let Some(store) = store.filter(|_| !play_update) {
            return Verdict::Refused(format!(
                "the organization's policy does not allow alternative stores or microG, so {} \
                 ({}) is not installed",
                store.name, request.package
            ));
        }
    }
    if policy.mode == Mode::Open {
        return Verdict::Allowed;
    }
    if policy.allowlisted(&request.package, &request.signers) {
        return Verdict::Allowed;
    }
    if policy.mode == Mode::NoSideload && matches!(installer, Installer::Store(_)) {
        return Verdict::Allowed;
    }
    let admits = match policy.mode {
        Mode::NoSideload => {
            "only installs from a store app and APKs signed by a certificate on the allowlist"
        }
        _ => "only APKs signed by a certificate on the allowlist",
    };
    Verdict::Refused(format!(
        "the install policy ({}) admits {admits}; {} ({}) came from {} signed by {}",
        policy.mode,
        request.name(),
        request.package,
        installer.describe(),
        request.signers_text()
    ))
}

/// The line the DSA log keeps for one install decision: the app, its signers, who installed
/// it, the mode, and the answer.
pub fn log_line(policy: &InstallPolicy, request: &InstallRequest, verdict: &Verdict) -> String {
    let installer = Installer::of(&request.installer);
    let installer_text = match &installer {
        Installer::App(_) | Installer::Store(_) => format!(
            "{} ({})",
            installer.describe(),
            request.installer.package.trim()
        ),
        other => other.describe(),
    };
    format!(
        "install policy: {} {} ({}), signed by {}, installed by {}, mode {}{}",
        match verdict {
            Verdict::Allowed => "allowed",
            Verdict::Refused(_) => "refused",
        },
        request.name(),
        request.package,
        request.signers_text(),
        installer_text,
        policy.mode,
        match verdict {
            Verdict::Allowed => String::new(),
            Verdict::Refused(why) => format!(": {why}"),
        }
    )
}

/// The install `facts` the host's own install window, drag and drop and `dsa install` make:
/// the agent installs what they send.
pub fn host_installer() -> InstallerFacts {
    InstallerFacts {
        package: AGENT_PACKAGE.to_string(),
        system: true,
        signers: Vec::new(),
    }
}

/// Whether an APK the host is about to send may be installed: the same rule the guest's
/// verifier applies to it, checked before anything is sent so a refused install is not
/// started. `signers` are the APK's certificate digests (raw SHA-256).
pub fn check_host_install(
    policy: &InstallPolicy,
    locks: Locks,
    package: &str,
    label: &str,
    signers: &[Vec<u8>],
) -> Verdict {
    decide(
        policy,
        locks,
        &InstallRequest {
            package: package.to_string(),
            label: label.to_string(),
            signers: signers.iter().map(|d| crate::hex::encode(d)).collect(),
            installer: host_installer(),
        },
    )
}

/// Whether the install policy lets the host install `file` (an APK, or a bundle by its base
/// APK): the rule the guest's verifier applies to it, checked before anything is sent so a
/// refused install is not started. A file whose package or signer cannot be read is left to
/// the guest's verifier, which decides it from what Android reads. The file is read from its
/// start again afterwards.
pub fn check_install_file(
    file: &mut crate::apk_bundle::InstallFile,
    policy: &InstallPolicy,
    locks: Locks,
) -> Verdict {
    use std::io::{Seek, SeekFrom};
    let info = match file {
        crate::apk_bundle::InstallFile::Apk(apk) => {
            let size = apk.size;
            let read = crate::apk_info::ApkInfo::read_from(&mut apk.file, size);
            if let Err(why) = apk.file.seek(SeekFrom::Start(0)) {
                return Verdict::Refused(format!("the APK could not be read again: {why}"));
            }
            match read {
                Ok(info) => info,
                Err(_) => return Verdict::Allowed,
            }
        }
        crate::apk_bundle::InstallFile::Bundle(bundle) => bundle.base.clone(),
    };
    let signers: Vec<Vec<u8>> = info.signer.iter().map(|signer| signer.sha256()).collect();
    check_host_install(
        policy,
        locks,
        &info.package,
        info.label.as_deref().unwrap_or_default(),
        &signers,
    )
}

/// Has `android` decide each install by the install policy and the locks `store` holds now.
/// A policy that cannot be read is logged and the Android keeps the one it had.
pub fn apply(
    android: &dyn crate::android_api::AndroidUser,
    store: &dyn crate::settings::SettingsStore,
) {
    match store.install_policy() {
        Ok(policy) => android.set_install_policy(policy, store.locks().install_locks()),
        Err(why) => eprintln!("install policy: {why}; Android keeps the policy it had"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP_CERT: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const OTHER_CERT: &str = "2222222222222222222222222222222222222222222222222222222222222222";

    fn store_facts(id: crate::alt_stores::StoreId) -> InstallerFacts {
        let store = id.store();
        InstallerFacts {
            package: store.package.into(),
            system: false,
            signers: vec![store.certificate_sha256.into()],
        }
    }

    fn play() -> InstallerFacts {
        InstallerFacts {
            package: GOOGLE_PLAY_PACKAGE.into(),
            system: true,
            signers: vec![OTHER_CERT.into()],
        }
    }

    fn browser() -> InstallerFacts {
        InstallerFacts {
            package: "org.mozilla.firefox".into(),
            system: false,
            signers: vec![OTHER_CERT.into()],
        }
    }

    fn adb() -> InstallerFacts {
        InstallerFacts {
            package: "com.android.shell".into(),
            system: true,
            signers: vec![],
        }
    }

    fn request(installer: InstallerFacts, signer: &str) -> InstallRequest {
        InstallRequest {
            package: "com.example.notes".into(),
            label: "Notes".into(),
            signers: vec![signer.into()],
            installer,
        }
    }

    fn policy(mode: Mode, allowlist: &[&str]) -> InstallPolicy {
        InstallPolicy {
            mode,
            allowlist: parse_allowlist(allowlist).unwrap(),
        }
    }

    #[test]
    fn fr45_each_install_policy_admits_only_its_sources() {
        use crate::alt_stores::StoreId;
        let sources = [
            ("Play", play()),
            ("alternative store", store_facts(StoreId::FDroid)),
            ("browser", browser()),
            ("host", host_installer()),
            ("adb", adb()),
        ];
        let locks = Locks::default();
        // open: everything, signed by anyone.
        let open = policy(Mode::Open, &[]);
        for (name, source) in &sources {
            assert!(
                decide(&open, locks, &request(source.clone(), OTHER_CERT)).allowed(),
                "open refused an install from {name}"
            );
        }
        // no-sideload: the stores, and allowlisted signers from anywhere.
        let no_sideload = policy(Mode::NoSideload, &[APP_CERT]);
        for (name, source) in &sources {
            let store = matches!(*name, "Play" | "alternative store");
            assert_eq!(
                decide(&no_sideload, locks, &request(source.clone(), OTHER_CERT)).allowed(),
                store,
                "no-sideload and an unlisted signer from {name}"
            );
            assert!(
                decide(&no_sideload, locks, &request(source.clone(), APP_CERT)).allowed(),
                "no-sideload refused an allowlisted signer from {name}"
            );
        }
        // With no store, only the allowlist is left.
        let no_list = policy(Mode::NoSideload, &[]);
        assert!(!decide(&no_list, locks, &request(browser(), APP_CERT)).allowed());
        // allowlist: only allowlisted signers, from a store too.
        let only_listed = policy(Mode::Allowlist, &[APP_CERT]);
        for (name, source) in &sources {
            assert!(
                !decide(&only_listed, locks, &request(source.clone(), OTHER_CERT)).allowed(),
                "allowlist let an unlisted signer in from {name}"
            );
            assert!(
                decide(&only_listed, locks, &request(source.clone(), APP_CERT)).allowed(),
                "allowlist refused a listed signer from {name}"
            );
        }
        // An entry with a package allows that package alone.
        let one_package = policy(Mode::Allowlist, &[&format!("{APP_CERT} com.example.notes")]);
        assert!(decide(&one_package, locks, &request(browser(), APP_CERT)).allowed());
        let mut other_app = request(browser(), APP_CERT);
        other_app.package = "com.example.other".into();
        assert!(!decide(&one_package, locks, &other_app).allowed());
    }

    #[test]
    fn fr45_a_store_package_counts_as_a_store_only_when_it_is_the_store() {
        use crate::alt_stores::StoreId;
        let no_sideload = policy(Mode::NoSideload, &[]);
        // An app that took F-Droid's package name but not its certificate is not a store.
        let mut fake = store_facts(StoreId::FDroid);
        fake.signers = vec![OTHER_CERT.into()];
        assert!(!decide(&no_sideload, Locks::default(), &request(fake, OTHER_CERT)).allowed());
        // Google Play counts only as a system app.
        let mut user_play = play();
        user_play.system = false;
        assert!(!decide(
            &no_sideload,
            Locks::default(),
            &request(user_play, OTHER_CERT)
        )
        .allowed());
    }

    #[test]
    fn fr45_the_alternative_stores_lock_refuses_the_stores_and_microg() {
        let locked = Locks {
            alternative_stores: false,
        };
        let open = policy(Mode::Open, &[]);
        let mut fdroid = request(host_installer(), OTHER_CERT);
        fdroid.package = "org.fdroid.fdroid".into();
        assert!(!decide(&open, locked, &fdroid).allowed());
        let mut microg = request(browser(), OTHER_CERT);
        microg.package = "com.google.android.gms".into();
        assert!(!decide(&open, locked, &microg).allowed());
        // Google Play keeps updating Google Play services.
        let mut update = request(play(), OTHER_CERT);
        update.package = "com.google.android.gms".into();
        assert!(decide(&open, locked, &update).allowed());
        assert!(decide(&open, Locks::default(), &fdroid).allowed());

        // Every package of microG's entry among the stores, its companion included, by DSA's
        // own store install too, and the refusal names microG.
        use crate::alt_stores::StoreId;
        let microg_store = StoreId::MicroG.store();
        let packages: Vec<&str> = microg_store.packages().collect();
        assert!(packages.contains(&GOOGLE_PLAY_PACKAGE), "{packages:?}");
        for package in microg_store.packages() {
            for installer in [host_installer(), browser(), store_facts(StoreId::FDroid)] {
                let mut install = request(installer, microg_store.certificate_sha256);
                install.package = package.into();
                match decide(&open, locked, &install) {
                    Verdict::Refused(why) => assert!(why.contains("microG"), "{why}"),
                    Verdict::Allowed => panic!("the lock let {package} in"),
                }
                assert!(decide(&open, Locks::default(), &install).allowed());
            }
            // Google Play updating itself under the same names is Google Play's own update.
            let mut update = request(play(), OTHER_CERT);
            update.package = package.into();
            assert!(decide(&open, locked, &update).allowed(), "{package}");
        }
    }

    #[test]
    fn fr45_microg_counts_as_an_alternative_store_only_with_its_certificate() {
        use crate::alt_stores::StoreId;
        let microg_store = StoreId::MicroG.store();
        for package in microg_store.packages() {
            let facts = InstallerFacts {
                package: package.into(),
                system: false,
                signers: vec![microg_store.certificate_sha256.into()],
            };
            assert_eq!(Installer::of(&facts), Installer::Store("microG"));
            // As a part of the system too: never taken for Google Play, whose updates the lock on
            // the alternative stores lets through.
            let system = InstallerFacts {
                system: true,
                ..facts.clone()
            };
            assert_eq!(Installer::of(&system), Installer::Store("microG"));
            let other = InstallerFacts {
                signers: vec![OTHER_CERT.into()],
                ..facts
            };
            assert_eq!(Installer::of(&other), Installer::App(package.into()));
        }
    }

    #[test]
    fn fr45_loosening_the_policy_needs_admin_approval() {
        let open = policy(Mode::Open, &[]);
        let no_sideload = policy(Mode::NoSideload, &[]);
        let allowlist = policy(Mode::Allowlist, &[APP_CERT]);
        // Tightening: nothing to approve.
        assert!(open.loosened_by(&no_sideload).is_empty());
        assert!(no_sideload
            .loosened_by(&policy(Mode::Allowlist, &[]))
            .is_empty());
        assert!(allowlist
            .loosened_by(&policy(Mode::Allowlist, &[]))
            .is_empty());
        // Loosening: a freer mode, or a new entry.
        assert_eq!(
            allowlist
                .loosened_by(&policy(Mode::Open, &[APP_CERT]))
                .len(),
            1
        );
        assert_eq!(
            no_sideload
                .loosened_by(&policy(Mode::NoSideload, &[APP_CERT]))
                .len(),
            1
        );
        assert_eq!(
            open.loosened_by(&policy(Mode::Open, &[OTHER_CERT])).len(),
            1
        );
    }

    #[test]
    fn fr45_allowlist_entries_read_in_the_forms_people_copy_them_in() {
        let colons = crate::apk_info::signing::fingerprint(&crate::hex::decode(APP_CERT).unwrap());
        assert_eq!(AllowEntry::parse(&colons).unwrap().sha256, APP_CERT);
        let with_package = AllowEntry::parse(&format!("{APP_CERT} com.example.notes")).unwrap();
        assert_eq!(with_package.package.as_deref(), Some("com.example.notes"));
        assert_eq!(
            AllowEntry::parse(&format!("com.example.notes {APP_CERT}")).unwrap(),
            with_package
        );
        assert_eq!(
            AllowEntry::parse(&format!("com.example.notes={APP_CERT}")).unwrap(),
            with_package
        );
        assert_eq!(
            AllowEntry::parse(&with_package.to_string()).unwrap(),
            with_package
        );
        assert!(AllowEntry::parse("nonsense").is_err());
        assert!(AllowEntry::parse(&format!("{APP_CERT} not/a/package")).is_err());
        assert_eq!(Mode::parse("No-Sideload").unwrap(), Mode::NoSideload);
        assert!(Mode::parse("closed").is_err());
    }

    #[test]
    fn fr45_the_log_names_the_app_signature_installer_and_mode() {
        let p = policy(Mode::NoSideload, &[]);
        let r = request(browser(), OTHER_CERT);
        let verdict = decide(&p, Locks::default(), &r);
        let line = log_line(&p, &r, &verdict);
        for part in [
            "refused",
            "Notes",
            "com.example.notes",
            OTHER_CERT,
            "org.mozilla.firefox",
            "no-sideload",
        ] {
            assert!(line.contains(part), "{line} lacks {part}");
        }
    }
}
