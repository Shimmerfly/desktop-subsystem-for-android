//! The parts of the settings only Android has, beside the shared ones ([`crate::settings`]),
//! and how they follow an organization's policy ([`crate::android_policy`]).
//!
//! The small ones are keys in the shared settings files, each at the place it always had
//! ([`LAYOUT`], [`keys`]): links in Android, developer mode with its adb port and automatic
//! connection, and ARM translation in each user's file, and root elevation in the machine's.
//! [`AndroidOptions`] reads and changes them on the settings a client sees.
//!
//! The larger ones are sections of their own. The shared store keeps a section as text and
//! knows nothing of what it holds. The sections, in the service's folder:
//!
//! ```text
//! <dir>/install-policy.json  {"mode": "no-sideload", "allowlist": ["<sha256> <package>"]},
//!                             the computer's install policy, while it is not open
//! <dir>/users/<user>.arm-translation.json
//!                             the ARM translation package the user installed, if any
//! <dir>/users/<user>.arm-translation-boot.json
//!                             the translator the user's latest boot of Android was told to use
//! <dir>/users/<user>.gapps.json
//!                             the build of Google's apps, or of microG, the user installed, if
//!                             any
//! <dir>/users/<user>.gapps-removed.json
//!                             which of the two the user removed, until its packages are gone
//! <dir>/users/<user>.widevine.json
//!                             the Widevine module the user installed, if any
//! <dir>/users/<user>.root-apps.json
//!                             the root elevation level of each of the user's apps that has one
//! <dir>/users/<user>.root-approval.json
//!                             how the user's root requests are approved, while it is not the
//!                             default, and the owner check's key
//! <dir>/users/<user>.cellular.json
//!                             whether the computer had a SIM, and which of the modem's messages
//!                             the user's Android has, as hashes
//! <dir>/users/<user>.localhost-ports.json
//!                             the ports of the user's apps opened at the host's localhost
//! ```
//!
//! [`AndroidSettings`] reads and keeps them on any store, so every reader (the sessions, the
//! boot, the local API) goes through the same rules.

use dsx_api::guest_ports::{Choice, Choices, Port};
use serde::{Deserialize, Serialize};

use crate::android_policy::{names, settings_names, AndroidPolicy, Locked};
use crate::arm_translation::{Package, Translator};
use crate::gapps::{GappsPackage, Kind};
use crate::install_policy::{parse_allowlist, InstallPolicy, Mode};
use crate::org_policy::managed_refusal;
use crate::root_approval::ApprovalMode;
use crate::settings::{
    section_text, Decided, GuestKey, GuestLayout, GuestSettings, GuestValue, GuestValues,
    MachineSettings, Section, Sections, Settings, SettingsStore, Stored,
};
use crate::widevine::WidevinePackage;

/// The names of Android's sections.
pub mod sections {
    /// The computer's install policy; the machine's.
    pub const INSTALL_POLICY: &str = "install-policy";
    pub const ARM_TRANSLATION: &str = "arm-translation";
    pub const ARM_TRANSLATION_BOOT: &str = "arm-translation-boot";
    pub const GAPPS: &str = "gapps";
    /// Which of Google Play and microG was removed, until its packages are gone from Android.
    pub const GAPPS_REMOVED: &str = "gapps-removed";
    pub const WIDEVINE: &str = "widevine";
    pub const ROOT_APPS: &str = "root-apps";
    pub const ROOT_APPROVAL: &str = "root-approval";
    pub const LOCALHOST_PORTS: &str = "localhost-ports";
    pub const CELLULAR: &str = "cellular";
}

/// Whether the organization's policy (`locks`) allows what `kind` is a build of.
fn gapps_allowed(locks: &Locked, kind: Kind) -> bool {
    match kind {
        Kind::GooglePlay => locks.google_play_allowed(),
        Kind::Microg => locks.alternative_stores_allowed(),
    }
}

/// The loopback port adb connects to in developer mode unless the user picks another: the one
/// Windows Subsystem for Android used, which adb users and tools already know.
pub const DEFAULT_ADB_PORT: u16 = 58526;

/// The adb port as kept: 0, which a client sends for "the default", becomes
/// [`DEFAULT_ADB_PORT`].
pub fn normalise_adb_port(port: u16) -> u16 {
    if port == 0 {
        DEFAULT_ADB_PORT
    } else {
        port
    }
}

fn keep_adb_port(value: GuestValue) -> GuestValue {
    match value {
        GuestValue::U16(port) => GuestValue::U16(normalise_adb_port(port)),
        other => other,
    }
}

/// Android's own keys in the shared settings files, each at the place it always had.
pub mod keys {
    use super::{keep_adb_port, DEFAULT_ADB_PORT};
    use crate::settings::{GuestKey, GuestValue};

    /// Whether the web links apps in the user's Android open go to apps in it rather than to
    /// the host's default browser. Off by default.
    pub const LINKS_IN_ANDROID: GuestKey = GuestKey {
        name: "links_in_android",
        after: "freeze",
        default: GuestValue::Bool(false),
        keep: GuestKey::as_given,
    };
    /// Whether adb reaches the user's Android through the host's loopback address. Off by
    /// default.
    pub const DEVELOPER_MODE: GuestKey = GuestKey {
        name: "developer_mode",
        after: "clipboard",
        default: GuestValue::Bool(false),
        keep: GuestKey::as_given,
    };
    /// The port on `127.0.0.1` adb connects to in developer mode. [`DEFAULT_ADB_PORT`] by
    /// default, and for 0.
    pub const ADB_PORT: GuestKey = GuestKey {
        name: "adb_port",
        after: "clipboard",
        default: GuestValue::U16(DEFAULT_ADB_PORT),
        keep: keep_adb_port,
    };
    /// Whether, while developer mode is on, the service attaches the port to the user's adb
    /// server by itself, so adb lists it without `adb connect`. On by default.
    pub const ADB_AUTO_CONNECT: GuestKey = GuestKey {
        name: "adb_auto_connect",
        after: "clipboard",
        default: GuestValue::Bool(true),
        keep: GuestKey::as_given,
    };
    /// Whether the user's Android uses an installed ARM translation package, from its next
    /// start. On by default; it does nothing while no package is installed.
    pub const ARM_TRANSLATION: GuestKey = GuestKey {
        name: "arm_translation",
        after: "clipboard",
        default: GuestValue::Bool(true),
        keep: GuestKey::as_given,
    };
    /// Whether the user's Android uses the SIM in the computer for text messages, from its next
    /// start; turned off, it stops at once. On by default; it does nothing on a computer
    /// without a SIM.
    pub const CELLULAR: GuestKey = GuestKey {
        name: "cellular",
        after: "clipboard",
        default: GuestValue::Bool(true),
        keep: GuestKey::as_given,
    };
    /// Whether apps may elevate to root through the host's administrator approval. The
    /// machine's, shared by every user; off unless an administrator turns it on. It takes
    /// effect from the next start of Android.
    pub const ROOT_ELEVATION: GuestKey = GuestKey {
        name: "root_elevation",
        after: "resize_trace",
        default: GuestValue::Bool(false),
        keep: GuestKey::as_given,
    };
}

/// Android's own keys in the shared settings files, in the order they are written. The
/// service's store is made with it.
pub static LAYOUT: GuestLayout = GuestLayout {
    user: &[
        keys::LINKS_IN_ANDROID,
        keys::DEVELOPER_MODE,
        keys::ADB_PORT,
        keys::ADB_AUTO_CONNECT,
        keys::ARM_TRANSLATION,
        keys::CELLULAR,
    ],
    machine: &[keys::ROOT_ELEVATION],
    subsystem: crate::IDENTITY.short,
};

fn guest_flag(values: &GuestValues, key: &GuestKey) -> bool {
    match (values.get(key), key.default) {
        (GuestValue::Bool(on), _) => on,
        (_, GuestValue::Bool(on)) => on,
        _ => false,
    }
}

fn guest_number(values: &GuestValues, key: &GuestKey) -> u16 {
    match (values.get(key), key.default) {
        (GuestValue::U16(number), _) => number,
        (_, GuestValue::U16(number)) => number,
        _ => 0,
    }
}

/// Android's own settings among the shared ones, as a client sees them: the user's, and
/// whether root elevation is on for the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidOptions {
    /// [`keys::LINKS_IN_ANDROID`].
    pub links_in_android: bool,
    /// [`keys::DEVELOPER_MODE`].
    pub developer_mode: bool,
    /// [`keys::ADB_PORT`].
    pub adb_port: u16,
    /// [`keys::ADB_AUTO_CONNECT`].
    pub adb_auto_connect: bool,
    /// [`keys::ARM_TRANSLATION`].
    pub arm_translation: bool,
    /// [`keys::CELLULAR`].
    pub cellular: bool,
    /// [`keys::ROOT_ELEVATION`]; the machine's.
    pub root_elevation: bool,
}

impl Default for AndroidOptions {
    fn default() -> AndroidOptions {
        AndroidOptions::of_guest(&GuestSettings::default())
    }
}

impl AndroidOptions {
    /// Android's settings in `settings`.
    pub fn of(settings: &Settings) -> AndroidOptions {
        AndroidOptions::of_guest(&settings.guest)
    }

    /// Android's settings among the guest's own `guest`.
    pub fn of_guest(guest: &GuestSettings) -> AndroidOptions {
        let user = &guest.user;
        AndroidOptions {
            links_in_android: guest_flag(user, &keys::LINKS_IN_ANDROID),
            developer_mode: guest_flag(user, &keys::DEVELOPER_MODE),
            adb_port: guest_number(user, &keys::ADB_PORT),
            adb_auto_connect: guest_flag(user, &keys::ADB_AUTO_CONNECT),
            arm_translation: guest_flag(user, &keys::ARM_TRANSLATION),
            cellular: guest_flag(user, &keys::CELLULAR),
            root_elevation: guest_flag(&guest.machine, &keys::ROOT_ELEVATION),
        }
    }

    /// Puts these into `settings`, as the keys keep them (a port of 0 as the default port).
    pub fn put(self, settings: &mut Settings) {
        self.put_guest(&mut settings.guest);
    }

    /// Puts these among the guest's own settings `guest`, as [`AndroidOptions::put`] does.
    pub fn put_guest(self, guest: &mut GuestSettings) {
        let user = &mut guest.user;
        user.set(
            &keys::LINKS_IN_ANDROID,
            GuestValue::Bool(self.links_in_android),
        );
        user.set(&keys::DEVELOPER_MODE, GuestValue::Bool(self.developer_mode));
        user.set(&keys::ADB_PORT, GuestValue::U16(self.adb_port));
        user.set(
            &keys::ADB_AUTO_CONNECT,
            GuestValue::Bool(self.adb_auto_connect),
        );
        user.set(
            &keys::ARM_TRANSLATION,
            GuestValue::Bool(self.arm_translation),
        );
        user.set(&keys::CELLULAR, GuestValue::Bool(self.cellular));
        guest
            .machine
            .set(&keys::ROOT_ELEVATION, GuestValue::Bool(self.root_elevation));
    }
}

/// Android's settings read and changed on the settings a client sees.
pub trait AndroidOptionsOf: Sized {
    /// Android's settings in these.
    fn android(&self) -> AndroidOptions;
    /// Replaces Android's settings in these.
    fn set_android(&mut self, options: AndroidOptions);
    /// These with Android's settings changed by `change`.
    fn with_android(mut self, change: impl FnOnce(&mut AndroidOptions)) -> Self {
        let mut options = self.android();
        change(&mut options);
        self.set_android(options);
        self
    }
}

impl AndroidOptionsOf for Settings {
    fn android(&self) -> AndroidOptions {
        AndroidOptions::of(self)
    }

    fn set_android(&mut self, options: AndroidOptions) {
        options.put(self);
    }
}

/// Android's settings of the machine.
pub trait AndroidMachineOptions {
    /// Whether apps may elevate to root ([`keys::ROOT_ELEVATION`]).
    fn root_elevation(&self) -> bool;
    /// Turns root elevation on or off.
    fn set_root_elevation(&mut self, on: bool);
    /// These with root elevation on or off.
    fn with_root_elevation(mut self, on: bool) -> Self
    where
        Self: Sized,
    {
        self.set_root_elevation(on);
        self
    }
}

impl AndroidMachineOptions for MachineSettings {
    fn root_elevation(&self) -> bool {
        guest_flag(&self.guest, &keys::ROOT_ELEVATION)
    }

    fn set_root_elevation(&mut self, on: bool) {
        self.guest.set(&keys::ROOT_ELEVATION, GuestValue::Bool(on));
    }
}

/// One app's stored root elevation level: the package and its level ("off", "ask" or
/// "remember"). Kept per user in the `root-apps` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootApp {
    pub package: String,
    pub level: String,
}

/// An account's stored root approval state, kept per user in the `root-approval` section while
/// it is not the default: the approval mode, and the public key of the account's owner check
/// once it has one.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct RootApprovalFile {
    mode: String,
    /// The owner check's public key, as hex; empty until the account's first owner check.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    owner_key: String,
}

impl RootApprovalFile {
    fn of(stored: Option<Stored>) -> Result<RootApprovalFile, String> {
        stored
            .map(|stored| stored.parse())
            .transpose()
            .map(Option::unwrap_or_default)
    }

    /// Whether the file says nothing beyond the defaults, so it need not be kept.
    fn is_default(&self) -> bool {
        self.owner_key.is_empty()
            && ApprovalMode::from_code(&self.mode).is_none_or(|mode| mode == ApprovalMode::Admin)
    }

    /// The section's text, or none when the state is all defaults.
    fn kept(&self) -> Option<String> {
        (!self.is_default()).then(|| section_text(self))
    }
}

/// The computer's install policy as its section keeps it, while it is not the default (open,
/// with no allowlist).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct InstallPolicyFile {
    mode: String,
    #[serde(default)]
    allowlist: Vec<String>,
}

impl InstallPolicyFile {
    fn of(policy: &InstallPolicy) -> InstallPolicyFile {
        InstallPolicyFile {
            mode: policy.mode.code().to_string(),
            allowlist: policy.allowlist_text(),
        }
    }

    fn policy(&self) -> Result<InstallPolicy, String> {
        Ok(InstallPolicy {
            mode: Mode::parse(&self.mode)?,
            allowlist: parse_allowlist(&self.allowlist)?,
        })
    }
}

/// Sets `package`'s level among `apps`. The adb shell item is kept only while it differs from
/// its default (ask). An app's level is kept even when it is off: apps that share an Android
/// user ID are one group, and one of them set to off keeps the whole group off, which an app
/// merely left at the default does not.
fn update_root_apps(apps: &mut Vec<RootApp>, package: &str, level: &str) {
    apps.retain(|app| app.package != package);
    if !crate::root_elevation::is_adb_shell(package)
        || level != crate::root_elevation::default_level(package).code()
    {
        apps.push(RootApp {
            package: package.to_string(),
            level: level.to_string(),
        });
    }
    apps.sort_by(|a, b| a.package.cmp(&b.package));
}

/// Has `change` change what `user` chose for the ports of their apps, in one step.
fn change_localhost_ports(
    store: &(impl SettingsStore + ?Sized),
    user: &str,
    change: &mut dyn FnMut(&mut Choices),
) -> Result<(), String> {
    store.change_section(
        Section::User(user, sections::LOCALHOST_PORTS),
        &mut |stored| {
            let mut choices: Choices = match stored {
                Some(stored) => stored.parse()?,
                None => Choices::default(),
            };
            change(&mut choices);
            Ok((!choices.is_empty()).then(|| section_text(&choices)))
        },
    )
}

fn flag(store: &(impl SettingsStore + ?Sized), name: &str) -> Option<bool> {
    match store.decided(name) {
        Some(Decided::Flag(on)) => Some(on),
        _ => None,
    }
}

fn text(store: &(impl SettingsStore + ?Sized), name: &str) -> Option<String> {
    match store.decided(name) {
        Some(Decided::Text(text)) => Some(text),
        _ => None,
    }
}

/// The install policy as the store keeps it, before the organization's policy.
fn stored_install_policy(store: &(impl SettingsStore + ?Sized)) -> Result<InstallPolicy, String> {
    match store.section(Section::Machine(sections::INSTALL_POLICY))? {
        None => Ok(InstallPolicy::default()),
        Some(stored) => stored
            .parse::<InstallPolicyFile>()?
            .policy()
            .map_err(|why| {
                format!(
                    "the install policy in {} is not usable: {why}",
                    stored.place
                )
            }),
    }
}

/// What the organization's policy decides of the install policy, through `store`.
fn install_policy_decided(store: &(impl SettingsStore + ?Sized)) -> AndroidPolicy {
    AndroidPolicy {
        install_policy: text(store, names::INSTALL_POLICY).and_then(|code| Mode::from_code(&code)),
        install_allowlist: match store.decided(names::INSTALL_ALLOWLIST) {
            Some(Decided::List(list)) => parse_allowlist(&list).ok(),
            _ => None,
        },
        ..AndroidPolicy::default()
    }
}

/// What the organization's policy decides of root approval, through `store`.
fn root_approval_decided(store: &(impl SettingsStore + ?Sized)) -> AndroidPolicy {
    AndroidPolicy {
        root_approval: text(store, names::ROOT_APPROVAL)
            .and_then(|code| ApprovalMode::from_code(&code)),
        ..AndroidPolicy::default()
    }
}

/// Android's parts of the settings, on any store. What an organization's policy decides
/// ([`SettingsStore::decided`]) wins over them, as it wins over the shared settings.
pub trait AndroidSettings: SettingsStore {
    /// The ARM translation package `user` has installed, if any.
    fn arm_translation(&self, user: &str) -> Result<Option<Package>, String> {
        self.read_section(Section::User(user, sections::ARM_TRANSLATION))
    }

    /// Records the ARM translation package `user` has installed, or that there is none.
    fn set_arm_translation(&self, user: &str, package: Option<&Package>) -> Result<(), String> {
        self.write_section(Section::User(user, sections::ARM_TRANSLATION), package)
    }

    /// The ARM translator `user`'s latest boot of Android was told to use, if any.
    fn arm_translation_boot(&self, user: &str) -> Result<Option<Translator>, String> {
        self.read_section(Section::User(user, sections::ARM_TRANSLATION_BOOT))
    }

    /// Records the ARM translator a boot of `user`'s Android is told to use, or that it is told
    /// to use none.
    fn set_arm_translation_boot(
        &self,
        user: &str,
        translator: Option<&Translator>,
    ) -> Result<(), String> {
        self.write_section(
            Section::User(user, sections::ARM_TRANSLATION_BOOT),
            translator,
        )
    }

    /// The build of Google's apps, or of microG, `user` has installed, if any. None while the
    /// organization's policy does not allow it (Google Play, or the alternative stores and microG):
    /// the next start of Android does not mount it. What the user installed is kept for when the
    /// policy allows it again.
    fn gapps(&self, user: &str) -> Result<Option<GappsPackage>, String> {
        let locks = self.locks();
        let package = self.gapps_recorded(user)?;
        Ok(package.filter(|package| gapps_allowed(&locks, package.kind())))
    }

    /// The build `user` has installed, also while the organization's policy does not allow it.
    fn gapps_recorded(&self, user: &str) -> Result<Option<GappsPackage>, String> {
        self.read_section(Section::User(user, sections::GAPPS))
    }

    /// Records the build of Google's apps, or of microG, `user` has installed, or that there is
    /// none.
    fn set_gapps(&self, user: &str, package: Option<&GappsPackage>) -> Result<(), String> {
        if let Some(kind) = package.map(GappsPackage::kind) {
            if !gapps_allowed(&self.locks(), kind) {
                let name = match kind {
                    Kind::GooglePlay => settings_names::GOOGLE_PLAY,
                    Kind::Microg => settings_names::ALTERNATIVE_STORES,
                };
                return Err(managed_refusal(name, "not allowed"));
            }
        }
        self.write_section(Section::User(user, sections::GAPPS), package)
    }

    /// Which of Google Play and microG `user` removed whose packages may still be in their
    /// Android's data ([`crate::gapps::left_behind`]).
    fn gapps_removed(&self, user: &str) -> Result<Option<Kind>, String> {
        let name: Option<String> =
            self.read_section(Section::User(user, sections::GAPPS_REMOVED))?;
        Ok(name.map(|name| {
            if name == crate::gapps::microg::VARIANT {
                Kind::Microg
            } else {
                Kind::GooglePlay
            }
        }))
    }

    /// Records what `user` removed, or that nothing of it is left.
    fn set_gapps_removed(&self, user: &str, kind: Option<Kind>) -> Result<(), String> {
        let name = kind.map(|kind| match kind {
            Kind::GooglePlay => "google_play",
            Kind::Microg => crate::gapps::microg::VARIANT,
        });
        self.write_section(Section::User(user, sections::GAPPS_REMOVED), name)
    }

    /// The Widevine module `user` has installed, if any.
    fn widevine(&self, user: &str) -> Result<Option<WidevinePackage>, String> {
        self.read_section(Section::User(user, sections::WIDEVINE))
    }

    /// Records the Widevine module `user` has installed, or that there is none.
    fn set_widevine(&self, user: &str, package: Option<&WidevinePackage>) -> Result<(), String> {
        self.write_section(Section::User(user, sections::WIDEVINE), package)
    }

    /// The root elevation level of each of `user`'s apps that has one other than off, by
    /// package name. Apps the user has not set are off and are not listed.
    fn root_apps(&self, user: &str) -> Result<Vec<RootApp>, String> {
        self.read_section(Section::User(user, sections::ROOT_APPS))
            .map(Option::unwrap_or_default)
    }

    /// Records the root elevation level of one of `user`'s apps. The package's default level
    /// (off for an app, ask for adb shell) forgets it.
    fn set_root_app(&self, user: &str, package: &str, level: &str) -> Result<(), String> {
        self.change_section(Section::User(user, sections::ROOT_APPS), &mut |stored| {
            let mut apps: Vec<RootApp> = match stored {
                Some(stored) => stored.parse()?,
                None => Vec::new(),
            };
            update_root_apps(&mut apps, package, level);
            Ok((!apps.is_empty()).then(|| section_text(&apps)))
        })
    }

    /// What `user` chose for the ports of their apps at the host's localhost.
    fn localhost_ports(&self, user: &str) -> Result<Choices, String> {
        self.read_section(Section::User(user, sections::LOCALHOST_PORTS))
            .map(Option::unwrap_or_default)
    }

    /// Records what `user` chose for the port `port` of the app `package`.
    fn set_localhost_port(
        &self,
        user: &str,
        package: &str,
        port: Port,
        choice: Choice,
    ) -> Result<(), String> {
        change_localhost_ports(self, user, &mut |choices| {
            choices.set(
                package,
                port,
                choice,
                crate::localhost_ports::OPEN_BY_DEFAULT,
            );
        })
    }

    /// Forgets what `user` chose for the ports of `packages`.
    fn forget_localhost_ports(&self, user: &str, packages: &[String]) -> Result<(), String> {
        change_localhost_ports(self, user, &mut |choices| {
            for package in packages {
                choices.forget(package);
            }
        })
    }

    /// How `user`'s root requests are approved: `admin` unless the account switched, or the
    /// organization's policy decides it for every account.
    fn root_approval(&self, user: &str) -> Result<ApprovalMode, String> {
        if let Some(mode) = root_approval_decided(self).root_approval {
            return Ok(mode);
        }
        match self.section(Section::User(user, sections::ROOT_APPROVAL))? {
            None => Ok(ApprovalMode::Admin),
            Some(stored) => {
                let file: RootApprovalFile = stored.parse()?;
                ApprovalMode::from_code(&file.mode).ok_or_else(|| {
                    format!(
                        "{} names the root approval mode {:?}, which is neither admin nor owner",
                        stored.place, file.mode
                    )
                })
            }
        }
    }

    /// Records how `user`'s root requests are approved. `admin`, the default, forgets it. A
    /// mode other than the one the organization's policy decides is refused with why; the one
    /// it decides leaves the account's own choice as it was.
    fn set_root_approval(&self, user: &str, mode: ApprovalMode) -> Result<(), String> {
        let decided = root_approval_decided(self);
        if let Some(why) = decided.root_approval_refusal(mode) {
            return Err(why);
        }
        if decided.root_approval.is_some() {
            // Decided by the policy: the account's own choice stays as it was.
            return Ok(());
        }
        self.change_section(
            Section::User(user, sections::ROOT_APPROVAL),
            &mut |stored| {
                let mut file = RootApprovalFile::of(stored)?;
                file.mode = mode.code().to_string();
                Ok(file.kept())
            },
        )
    }

    /// The public key of `user`'s owner check (the account's own key, which only its owner can
    /// have sign), as it was registered at the account's first owner check; `None` before
    /// that.
    fn root_owner_key(&self, user: &str) -> Result<Option<Vec<u8>>, String> {
        let Some(stored) = self.section(Section::User(user, sections::ROOT_APPROVAL))? else {
            return Ok(None);
        };
        let file: RootApprovalFile = stored.parse()?;
        if file.owner_key.is_empty() {
            return Ok(None);
        }
        crate::hex::decode(&file.owner_key)
            .map(Some)
            .ok_or_else(|| format!("{} holds an owner check key that is not hex", stored.place))
    }

    /// Registers the public key of `user`'s owner check, or forgets it with `None`.
    fn set_root_owner_key(&self, user: &str, key: Option<&[u8]>) -> Result<(), String> {
        self.change_section(
            Section::User(user, sections::ROOT_APPROVAL),
            &mut |stored| {
                let mut file = RootApprovalFile::of(stored)?;
                if file.mode.is_empty() {
                    file.mode = ApprovalMode::Admin.code().to_string();
                }
                file.owner_key = key.map(crate::hex::encode).unwrap_or_default();
                Ok(file.kept())
            },
        )
    }

    /// The computer's install policy: which installs Android lets through. Open, with an empty
    /// allowlist, unless someone changed it; what the organization's policy decides of it wins.
    fn install_policy(&self) -> Result<InstallPolicy, String> {
        let mut stored = stored_install_policy(self)?;
        let decided = install_policy_decided(self);
        if let Some(mode) = decided.install_policy {
            stored.mode = mode;
        }
        if let Some(list) = decided.install_allowlist {
            stored.allowlist = list;
        }
        Ok(stored)
    }

    /// Replaces the computer's install policy. Whether the caller may is the service's
    /// question, not the store's. A part the organization's policy decides otherwise is
    /// refused with why, and the computer's own choice of a part it decides stays as it was.
    fn set_install_policy(&self, wanted: &InstallPolicy) -> Result<(), String> {
        let decided = install_policy_decided(self);
        if let Some(why) = decided.install_policy_refusal(wanted) {
            return Err(why);
        }
        let mut kept = wanted.clone();
        let stored = stored_install_policy(self)?;
        if decided.install_policy.is_some() {
            kept.mode = stored.mode;
        }
        if decided.install_allowlist.is_some() {
            kept.allowlist = stored.allowlist;
        }
        let file = (kept != InstallPolicy::default()).then(|| InstallPolicyFile::of(&kept));
        self.write_section(Section::Machine(sections::INSTALL_POLICY), file.as_ref())
    }

    /// What the organization's policy locks for every user of the computer (the alternative
    /// stores and microG, and Google Play). Nothing is locked unless an organization policy
    /// says so.
    fn locks(&self) -> Locked {
        Locked {
            alternative_stores: flag(self, names::ALTERNATIVE_STORES),
            google_play: flag(self, names::GOOGLE_PLAY),
        }
    }
}

impl<S: SettingsStore + ?Sized> AndroidSettings for S {}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::app_windows::FullScreenDefaults;
    use crate::settings::{user_from_text, FileSettings, GuestSettings, MemorySettings, Settings};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsa-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn fr45_the_install_policy_is_open_until_changed_and_is_kept() {
        let dir = scratch("install-policy");
        let store = FileSettings::new(&dir, &LAYOUT);
        assert_eq!(store.install_policy().unwrap(), InstallPolicy::default());
        let chosen = InstallPolicy {
            mode: Mode::NoSideload,
            allowlist: parse_allowlist(&[
                "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99 com.example.notes",
            ])
            .unwrap(),
        };
        store.set_install_policy(&chosen).unwrap();
        assert_eq!(
            FileSettings::new(&dir, &LAYOUT).install_policy().unwrap(),
            chosen
        );
        store.set_install_policy(&InstallPolicy::default()).unwrap();
        assert!(!dir.join("install-policy.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr25_arm_translation_is_on_by_default_and_its_package_is_kept_per_user() {
        let dir = scratch("arm-translation");
        let store = FileSettings::new(&dir, &LAYOUT);
        assert!(store.get("uid:1000").unwrap().android().arm_translation);
        assert_eq!(store.arm_translation("uid:1000").unwrap(), None);
        let package = Package {
            name: "Translator".into(),
            version: "1".into(),
            library: "libtranslator.so".into(),
            abis: vec!["arm64-v8a".into()],
            license: "Apache-2.0".into(),
        };
        store
            .set_arm_translation("uid:1000", Some(&package))
            .unwrap();
        let again = FileSettings::new(&dir, &LAYOUT);
        assert_eq!(again.arm_translation("uid:1000").unwrap(), Some(package));
        assert_eq!(again.arm_translation("uid:1001").unwrap(), None);
        again.set_arm_translation("uid:1000", None).unwrap();
        assert_eq!(again.arm_translation("uid:1000").unwrap(), None);
        // Removing what is not there is not an error.
        again.set_arm_translation("uid:1000", None).unwrap();
        let off = again
            .set(
                "uid:1000",
                &Settings::default().with_android(|android| android.arm_translation = false),
            )
            .unwrap();
        assert!(!off.android().arm_translation);
        assert!(
            !FileSettings::new(&dir, &LAYOUT)
                .get("uid:1000")
                .unwrap()
                .android()
                .arm_translation
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr25_the_translator_a_boot_was_told_to_use_is_kept_per_user() {
        use crate::arm_translation::Source;
        let dir = scratch("arm-translation-boot");
        let store = FileSettings::new(&dir, &LAYOUT);
        assert_eq!(store.arm_translation_boot("uid:1000").unwrap(), None);
        let booted = Translator {
            source: Source::Default,
            package: Package {
                name: "Digitalis".into(),
                version: "17-abefbe2b1600".into(),
                library: "libberberis_arm64.so".into(),
                abis: vec!["arm64-v8a".into()],
                license: "Apache-2.0".into(),
            },
        };
        store
            .set_arm_translation_boot("uid:1000", Some(&booted))
            .unwrap();
        let again = FileSettings::new(&dir, &LAYOUT);
        assert_eq!(
            again.arm_translation_boot("uid:1000").unwrap(),
            Some(booted.clone())
        );
        assert_eq!(again.arm_translation_boot("uid:1001").unwrap(), None);
        again.set_arm_translation_boot("uid:1000", None).unwrap();
        assert_eq!(again.arm_translation_boot("uid:1000").unwrap(), None);
        again.set_arm_translation_boot("uid:1000", None).unwrap();
        let memory = MemorySettings::default();
        memory
            .set_arm_translation_boot("uid:1000", Some(&booted))
            .unwrap();
        assert_eq!(
            memory.arm_translation_boot("uid:1000").unwrap(),
            Some(booted)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr32_the_google_apps_a_user_installed_are_kept_per_user() {
        let dir = scratch("gapps");
        let store = FileSettings::new(&dir, &LAYOUT);
        assert_eq!(store.gapps("uid:1000").unwrap(), None);
        let package = GappsPackage {
            variant: "core".into(),
            version: "20261001".into(),
            android_version: "16.0".into(),
            sdk: 36,
            arch: "x86_64".into(),
            file: "LiteGapps-core-x86_64-16.0-20261001-official.zip".into(),
            source: "https://example.com/build.zip".into(),
            md5: "ea9945a6d63849fa9e51782edfe613a4".into(),
            image_format: crate::gapps::IMAGE_FORMAT,
            permissions: String::new(),
            updated_unix_ms: 0,
            services: Some(crate::gapps::ServicesPackage {
                version: "20261001".into(),
                android_version: "17.0".into(),
                sdk: 37,
                file: "LiteGapps-core-x86_64-17.0-20261001-official.zip".into(),
                source: "https://example.com/services.zip".into(),
                md5: "0ba555455f04e4a667ebac137fbe4c02".into(),
                services_version: "26.26.34".into(),
            }),
        };
        store.set_gapps("uid:1000", Some(&package)).unwrap();
        let again = FileSettings::new(&dir, &LAYOUT);
        assert_eq!(again.gapps("uid:1000").unwrap(), Some(package));
        assert_eq!(again.gapps("uid:1001").unwrap(), None);
        again.set_gapps("uid:1000", None).unwrap();
        assert_eq!(again.gapps("uid:1000").unwrap(), None);
        // What was removed is remembered until its packages are gone.
        for kind in [Kind::GooglePlay, Kind::Microg] {
            again.set_gapps_removed("uid:1000", Some(kind)).unwrap();
            assert_eq!(again.gapps_removed("uid:1000").unwrap(), Some(kind));
        }
        again.set_gapps_removed("uid:1000", None).unwrap();
        assert_eq!(again.gapps_removed("uid:1000").unwrap(), None);
        // Removing what is not there is not an error.
        again.set_gapps("uid:1000", None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr37_the_widevine_module_a_user_installed_is_kept_per_user() {
        let dir = scratch("widevine");
        let store = FileSettings::new(&dir, &LAYOUT);
        assert_eq!(store.widevine("uid:1000").unwrap(), None);
        let package = WidevinePackage {
            apex: "com.google.android.widevine.apex".into(),
            version: "BE2A.250530.026.F3 (API 36, r7)".into(),
            android_major: 16,
            abi: "x86_64".into(),
            source: "https://dl.google.com/android/repository/sys-img/google_apis/x.zip".into(),
            size: 4096,
            sha256: "0".repeat(64),
            license: "android-sdk-license".into(),
        };
        store.set_widevine("uid:1000", Some(&package)).unwrap();
        let again = FileSettings::new(&dir, &LAYOUT);
        assert_eq!(again.widevine("uid:1000").unwrap(), Some(package));
        assert_eq!(again.widevine("uid:1001").unwrap(), None);
        again.set_widevine("uid:1000", None).unwrap();
        assert_eq!(again.widevine("uid:1000").unwrap(), None);
        again.set_widevine("uid:1000", None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr35_root_levels_and_the_approval_mode_are_kept_per_user_and_forgotten_at_the_default() {
        let dir = scratch("root-sections");
        let store = FileSettings::new(&dir, &LAYOUT);
        let user = "uid:1000";
        store
            .set_root_app(user, "com.example.su", "remember")
            .unwrap();
        assert_eq!(
            FileSettings::new(&dir, &LAYOUT).root_apps(user).unwrap(),
            [RootApp {
                package: "com.example.su".into(),
                level: "remember".into(),
            }]
        );
        assert!(dir.join("users").join("uid_1000.root-apps.json").exists());
        assert_eq!(store.root_approval(user).unwrap(), ApprovalMode::Admin);
        store.set_root_approval(user, ApprovalMode::Owner).unwrap();
        store.set_root_owner_key(user, Some(&[1, 2, 3])).unwrap();
        let again = FileSettings::new(&dir, &LAYOUT);
        assert_eq!(again.root_approval(user).unwrap(), ApprovalMode::Owner);
        assert_eq!(again.root_owner_key(user).unwrap(), Some(vec![1, 2, 3]));
        // Back to the defaults: nothing is kept.
        again.set_root_owner_key(user, None).unwrap();
        again.set_root_approval(user, ApprovalMode::Admin).unwrap();
        assert!(!dir
            .join("users")
            .join("uid_1000.root-approval.json")
            .exists());
        // The same rules in memory.
        let memory = MemorySettings::default();
        memory.set_root_owner_key(user, Some(&[4])).unwrap();
        assert_eq!(memory.root_approval(user).unwrap(), ApprovalMode::Admin);
        assert_eq!(memory.root_owner_key(user).unwrap(), Some(vec![4]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr9_links_open_on_the_host_by_default_and_the_choice_is_kept() {
        let dir = scratch("links");
        let store = FileSettings::new(&dir, &LAYOUT);
        assert!(!store.get("uid:1000").unwrap().android().links_in_android);
        // A file saved before the setting existed keeps links on the host.
        std::fs::create_dir_all(dir.join("users")).unwrap();
        std::fs::write(
            dir.join("users").join("uid_1001.json"),
            r#"{"render_gpu": "display", "freeze": true}"#,
        )
        .unwrap();
        assert!(!store.get("uid:1001").unwrap().android().links_in_android);
        store
            .set(
                "uid:1000",
                &Settings::default().with_android(|android| android.links_in_android = true),
            )
            .unwrap();
        let again = FileSettings::new(&dir, &LAYOUT);
        assert!(again.get("uid:1000").unwrap().android().links_in_android);
        assert!(!again.get("uid:1001").unwrap().android().links_in_android);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr20_developer_mode_is_off_by_default_on_port_58526_and_kept_per_user() {
        let dir = scratch("developer-mode");
        let store = FileSettings::new(&dir, &LAYOUT);
        let fresh = store.get("uid:1000").unwrap().android();
        assert!(!fresh.developer_mode);
        assert_eq!(fresh.adb_port, 58526);
        let saved = store
            .set(
                "uid:1000",
                &Settings::default().with_android(|android| {
                    android.developer_mode = true;
                    android.adb_port = 0;
                }),
            )
            .unwrap()
            .android();
        assert!(saved.developer_mode);
        assert_eq!(saved.adb_port, 58526, "0 means the default port");
        store
            .set(
                "uid:1000",
                &Settings::default().with_android(|android| {
                    android.developer_mode = true;
                    android.adb_port = 5037;
                }),
            )
            .unwrap();
        let again = FileSettings::new(&dir, &LAYOUT);
        assert!(again.get("uid:1000").unwrap().android().developer_mode);
        assert_eq!(again.get("uid:1000").unwrap().android().adb_port, 5037);
        assert!(
            !again.get("uid:1001").unwrap().android().developer_mode,
            "the user's own"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr20_adb_auto_connect_is_on_by_default_and_kept_per_user() {
        let dir = scratch("adb-auto-connect");
        let store = FileSettings::new(&dir, &LAYOUT);
        assert!(store.get("uid:1000").unwrap().android().adb_auto_connect);
        let saved = store
            .set(
                "uid:1000",
                &Settings::default().with_android(|android| android.adb_auto_connect = false),
            )
            .unwrap();
        assert!(!saved.android().adb_auto_connect);
        let again = FileSettings::new(&dir, &LAYOUT);
        assert!(!again.get("uid:1000").unwrap().android().adb_auto_connect);
        assert!(
            again.get("uid:1001").unwrap().android().adb_auto_connect,
            "the user's own"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr20_a_settings_file_from_before_auto_connect_reads_it_as_on() {
        let kept =
            user_from_text(r#"{"developer_mode": true, "adb_port": 58526}"#, &LAYOUT).unwrap();
        let mut settings = Settings::default();
        settings.guest.user = kept.guest;
        assert!(settings.android().developer_mode);
        assert!(settings.android().adb_auto_connect);
    }

    /// A user's file and the machine's as the release before Android's keys moved out of the
    /// shared settings wrote them: `serde_json::to_string_pretty` of its `UserSettings` and
    /// `MachineSettings`, whose fields were declared in this order. Written out by hand from
    /// those declarations, not from the code under test.
    const USER_FILE_BEFORE: &str = r#"{
  "render_gpu": "discrete",
  "freeze": true,
  "links_in_android": true,
  "memory_limit_mb": 4096,
  "clipboard": false,
  "developer_mode": true,
  "adb_port": 5037,
  "adb_auto_connect": false,
  "arm_translation": false,
  "stop_without_asking": true,
  "file_sharing": false,
  "shared_folders": [
    "Pictures"
  ],
  "touch_gestures_off": false,
  "image_auto_restart": false,
  "start_at_sign_in": false,
  "host_certificates": false,
  "app_full_screen": {
    "fullscreen": "screen",
    "immersive": "window",
    "top_edge_reveal": true
  },
  "vulkan_driver": "dozen"
}"#;
    const MACHINE_FILE_BEFORE: &str = r#"{
  "program_updates": false,
  "prerelease_updates": true,
  "image_updates": false,
  "input_trace": true,
  "resize_trace": true,
  "root_elevation": true
}"#;
    /// The same with every value at its default, as a user who saved without changing
    /// anything has it.
    const DEFAULT_MACHINE_FILE_BEFORE: &str = r#"{
  "program_updates": true,
  "prerelease_updates": false,
  "image_updates": true,
  "input_trace": false,
  "resize_trace": false,
  "root_elevation": false
}"#;

    /// [`USER_FILE_BEFORE`] with the keys added since, at their defaults, as it is written now.
    fn user_file_now() -> String {
        let last = "  \"arm_translation\": false,\n";
        assert_eq!(USER_FILE_BEFORE.matches(last).count(), 1);
        USER_FILE_BEFORE.replace(last, &format!("{last}  \"cellular\": true,\n"))
    }

    /// The settings [`USER_FILE_BEFORE`] and [`MACHINE_FILE_BEFORE`] hold.
    fn settings_before() -> Settings {
        Settings {
            render_gpu: "discrete".into(),
            freeze: true,
            memory_limit_mb: 4096,
            clipboard: false,
            stop_without_asking: true,
            program_updates: false,
            prerelease_updates: true,
            image_updates: false,
            input_trace: true,
            resize_trace: true,
            file_sharing: false,
            shared_folders: vec!["Pictures".into()],
            touch_gestures_off: false,
            image_auto_restart: false,
            start_at_sign_in: false,
            host_certificates: false,
            app_full_screen: FullScreenDefaults {
                top_edge_reveal: true,
                ..FullScreenDefaults::default()
            },
            vulkan_driver: "dozen".into(),
            guest: GuestSettings::default(),
        }
        .with_android(|android| {
            *android = AndroidOptions {
                links_in_android: true,
                developer_mode: true,
                adb_port: 5037,
                adb_auto_connect: false,
                arm_translation: false,
                cellular: true,
                root_elevation: true,
            }
        })
    }

    #[test]
    fn fr17_the_settings_files_keep_every_byte_with_android_keys_from_the_guest() {
        let dir = scratch("bytes");
        let store = FileSettings::new(&dir, &LAYOUT);
        store.set("uid:1000", &settings_before()).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("users").join("uid_1000.json")).unwrap(),
            user_file_now()
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("machine.json")).unwrap(),
            MACHINE_FILE_BEFORE
        );
        // A machine change alone writes the machine's file the same way.
        let mut machine = store.machine();
        machine.set_root_elevation(false);
        machine.program_updates = true;
        machine.prerelease_updates = false;
        machine.image_updates = true;
        machine.input_trace = false;
        machine.resize_trace = false;
        store.set_machine(machine).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("machine.json")).unwrap(),
            DEFAULT_MACHINE_FILE_BEFORE
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr17_files_the_earlier_release_wrote_read_as_they_were() {
        let dir = scratch("bytes-read");
        std::fs::create_dir_all(dir.join("users")).unwrap();
        std::fs::write(dir.join("users").join("uid_1000.json"), USER_FILE_BEFORE).unwrap();
        std::fs::write(dir.join("machine.json"), MACHINE_FILE_BEFORE).unwrap();
        let store = FileSettings::new(&dir, &LAYOUT);
        assert_eq!(store.get("uid:1000").unwrap(), settings_before());
        assert!(store.machine().root_elevation());
        // Saving what was read writes the same bytes back, with the keys added since.
        store.set("uid:1000", &settings_before()).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("users").join("uid_1000.json")).unwrap(),
            user_file_now()
        );
        // An adb port of 0 reads as the default port, as before.
        std::fs::write(
            dir.join("users").join("uid_1001.json"),
            r#"{"developer_mode": true, "adb_port": 0}"#,
        )
        .unwrap();
        assert_eq!(store.get("uid:1001").unwrap().android().adb_port, 58526);
        // A value of the wrong kind is refused as the field refused it.
        std::fs::write(
            dir.join("users").join("uid_1002.json"),
            r#"{"adb_port": "5037"}"#,
        )
        .unwrap();
        let why = store.get("uid:1002").unwrap_err();
        assert!(
            why.contains("invalid type: string \"5037\", expected u16 at line 1"),
            "{why}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr62_the_sim_is_used_unless_the_user_turned_it_off() {
        let store = FileSettings::new(scratch("cellular"), &LAYOUT);
        assert!(store.get("uid:1000").unwrap().android().cellular);
        let off = Settings::default().with_android(|android| android.cellular = false);
        store.set("uid:1000", &off).unwrap();
        assert!(!store.get("uid:1000").unwrap().android().cellular);
        assert!(store.get("uid:1001").unwrap().android().cellular);
    }

    #[test]
    fn fr17_the_memory_store_keeps_android_values_too() {
        let store = MemorySettings::default();
        store.set("uid:1000", &settings_before()).unwrap();
        assert_eq!(store.get("uid:1000").unwrap(), settings_before());
        assert!(
            store.get("uid:1001").unwrap().android().root_elevation,
            "root elevation is the machine's"
        );
        assert!(!store.get("uid:1001").unwrap().android().developer_mode);
    }
}
