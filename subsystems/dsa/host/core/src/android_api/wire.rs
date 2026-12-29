//! What the Android part of the local API reports, and how it goes over the wire: where ARM
//! translation, Google Play and Widevine stand, and the settings with Android's own part.

use dsa_protocol::host_api::types;

use crate::adb_discovery::AutoConnectState;
use crate::android_settings::{normalise_adb_port, AndroidOptions};
use crate::arm_translation::{GuestArmTranslation, Package, Source, Translator};
use crate::gapps::{self, GappsPackage, GuestGapps};
use crate::graphics_state::GraphicsState;
use crate::host_api::{GuestSettingsWire, NetworkStatus, ServiceFacts, ServiceSettings};
use crate::settings::{GuestSettings, Settings};
use crate::touch_gestures::TouchGesturesState;
use crate::widevine::{WidevinePackage, WidevineStatus};

/// Where ARM translation stands for a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmTranslationStatus {
    /// The package the user installed (their own or Google's), if any.
    pub package: Option<Package>,
    /// The default package of the image the user's Android starts from; only an x86_64 image
    /// has one.
    pub default: Option<Package>,
    /// The translator the user's Android uses with these settings, from its next start.
    pub translator: Option<Translator>,
    /// The user's `arm-translation` setting.
    pub enabled: bool,
    /// What the user's running Android says; `None` when it is not running.
    pub guest: Option<GuestArmTranslation>,
    /// What is installed and switched on applies only once Android starts again.
    pub restart_needed: bool,
}

impl ArmTranslationStatus {
    pub(crate) fn to_wire(&self) -> types::ArmTranslation {
        let guest = self.guest.clone().unwrap_or_default();
        types::ArmTranslation {
            package: self.package.as_ref().map(package_to_wire),
            enabled: self.enabled,
            guest_known: self.guest.is_some(),
            guest_installed: guest.installed,
            guest_left_on_data: guest.left_on_data,
            guest_active: guest.active,
            abilist: guest.abilist,
            restart_needed: self.restart_needed,
            default_package: self.default.as_ref().map(package_to_wire),
            translator: self
                .translator
                .as_ref()
                .map(|translator| translator.source.as_str())
                .unwrap_or_default()
                .to_string(),
        }
    }

    pub(crate) fn from_wire(status: types::ArmTranslation) -> ArmTranslationStatus {
        let package = status.package.map(package_from_wire);
        let default = status.default_package.map(package_from_wire);
        let translator = Source::parse(&status.translator).and_then(|source| {
            let described = match source {
                Source::Default => default.clone(),
                Source::User | Source::Google => package.clone(),
            };
            described.map(|package| Translator { source, package })
        });
        ArmTranslationStatus {
            package,
            default,
            translator,
            enabled: status.enabled,
            guest: status.guest_known.then_some(GuestArmTranslation {
                installed: status.guest_installed,
                left_on_data: status.guest_left_on_data,
                active: status.guest_active,
                abilist: status.abilist,
            }),
            restart_needed: status.restart_needed,
        }
    }
}

/// Where Google Play, or microG in its place, stands for a user. [`GappsStatus::of`] says where one
/// of the two does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GappsStatus {
    /// The build the user installed, if any.
    pub package: Option<GappsPackage>,
    /// What the user's running Android says; `None` when it is not running.
    pub guest: Option<GuestGapps>,
    /// What the image laid over the running Android holds, while one is.
    pub active: Option<gapps::Kind>,
    /// What is installed applies only once Android starts again.
    pub restart_needed: bool,
    /// The installed package's image was made by an older DSA or is lost, so Android starts
    /// without Google's apps, and the service could not make it again: it could not download
    /// the builds again (it tries again later) or make the image of them. Installing Google
    /// Play does it at once.
    pub reinstall_needed: bool,
    /// The installed package's image holds its own Google Play services on an Android where
    /// they do not work ([`GappsPackage::services_update_needed`]): Google sign-in fails until
    /// it is made again.
    pub services_update_needed: bool,
}

impl GappsStatus {
    /// Where `kind` alone stands: the other one, chosen or running, is none of its own.
    pub fn of(&self, kind: gapps::Kind) -> GappsStatus {
        let package = self
            .package
            .clone()
            .filter(|package| package.kind() == kind);
        let active = self.active.filter(|active| *active == kind);
        let chosen = package.is_some();
        GappsStatus {
            guest: self.guest.clone().map(|guest| GuestGapps {
                installed: guest.installed && chosen,
                active: guest.active && active.is_some(),
                ..guest
            }),
            restart_needed: self.restart_needed && (chosen || active.is_some()),
            reinstall_needed: self.reinstall_needed && chosen,
            services_update_needed: self.services_update_needed && chosen,
            package,
            active,
        }
    }

    /// Where microG stands as a part of the system.
    pub fn microg(&self) -> crate::alt_stores::MicrogSystem {
        let status = self.of(gapps::Kind::Microg);
        let updated_unix_ms = status
            .package
            .as_ref()
            .map_or(0, |package| package.updated_unix_ms);
        crate::alt_stores::MicrogSystem {
            chosen: status.package.map(|package| package.version),
            active: status.active.is_some(),
            restart_needed: status.restart_needed,
            updated_unix_ms,
        }
    }

    pub(crate) fn to_wire(&self) -> types::Gapps {
        let guest = self.guest.clone().unwrap_or_default();
        types::Gapps {
            package: self.package.as_ref().map(|package| types::GappsPackage {
                variant: package.variant.clone(),
                version: package.version.clone(),
                android_version: package.android_version.clone(),
                sdk: package.sdk,
                arch: package.arch.clone(),
                file: package.file.clone(),
                source: package.source.clone(),
                md5: package.md5.clone(),
                image_format: package.image_format,
                services: package
                    .services
                    .as_ref()
                    .map(|services| types::GappsServices {
                        version: services.version.clone(),
                        android_version: services.android_version.clone(),
                        sdk: services.sdk,
                        file: services.file.clone(),
                        source: services.source.clone(),
                        md5: services.md5.clone(),
                        services_version: services.services_version.clone(),
                    }),
                updated_unix_ms: package.updated_unix_ms,
            }),
            services_update_needed: self.services_update_needed,
            reinstall_needed: self.reinstall_needed,
            guest_known: self.guest.is_some(),
            guest_installed: guest.installed,
            guest_left_on_data: guest.left_on_data,
            guest_active: guest.active,
            sdk: guest.sdk,
            abi: guest.abi,
            abilist: guest.abilist,
            device_id: guest.device_id,
            restart_needed: self.restart_needed,
            active_kind: self
                .active
                .map_or(types::GappsKind::Unspecified, kind_to_wire)
                as i32,
        }
    }

    pub(crate) fn from_wire(status: types::Gapps) -> GappsStatus {
        GappsStatus {
            active: status
                .guest_active
                .then(|| kind_from_wire(status.active_kind)),
            package: status.package.map(|package| GappsPackage {
                variant: package.variant,
                version: package.version,
                android_version: package.android_version,
                sdk: package.sdk,
                arch: package.arch,
                file: package.file,
                source: package.source,
                md5: package.md5,
                image_format: package.image_format,
                services: package.services.map(|services| gapps::ServicesPackage {
                    version: services.version,
                    android_version: services.android_version,
                    sdk: services.sdk,
                    file: services.file,
                    source: services.source,
                    md5: services.md5,
                    services_version: services.services_version,
                }),
                // The service's own, which no client needs.
                permissions: String::new(),
                updated_unix_ms: package.updated_unix_ms,
            }),
            guest: status.guest_known.then_some(GuestGapps {
                installed: status.guest_installed,
                left_on_data: status.guest_left_on_data,
                active: status.guest_active,
                sdk: status.sdk,
                abi: status.abi,
                abilist: status.abilist,
                device_id: status.device_id,
            }),
            restart_needed: status.restart_needed,
            reinstall_needed: status.reinstall_needed,
            services_update_needed: status.services_update_needed,
        }
    }
}

pub(crate) fn kind_to_wire(kind: gapps::Kind) -> types::GappsKind {
    match kind {
        gapps::Kind::GooglePlay => types::GappsKind::GooglePlay,
        gapps::Kind::Microg => types::GappsKind::Microg,
    }
}

/// What a request or an answer names; Google Play when it names none.
pub(crate) fn kind_from_wire(kind: i32) -> gapps::Kind {
    match types::GappsKind::try_from(kind) {
        Ok(types::GappsKind::Microg) => gapps::Kind::Microg,
        _ => gapps::Kind::GooglePlay,
    }
}

pub(crate) fn gapps_progress_to_wire(progress: gapps::Progress) -> types::GappsProgress {
    let stage = match progress.stage {
        gapps::Stage::Listing => types::GappsStage::Listing,
        gapps::Stage::Downloading => types::GappsStage::Downloading,
        gapps::Stage::Building => types::GappsStage::Building,
        gapps::Stage::Sending => types::GappsStage::Sending,
        gapps::Stage::DownloadingServices => types::GappsStage::DownloadingServices,
    };
    types::GappsProgress {
        stage: stage as i32,
        done: progress.done,
        total: progress.total,
    }
}

pub(crate) fn gapps_progress_from_wire(progress: &types::GappsProgress) -> Option<gapps::Progress> {
    let stage = match types::GappsStage::try_from(progress.stage).ok()? {
        types::GappsStage::Listing => gapps::Stage::Listing,
        types::GappsStage::Downloading => gapps::Stage::Downloading,
        types::GappsStage::Building => gapps::Stage::Building,
        types::GappsStage::Sending => gapps::Stage::Sending,
        types::GappsStage::DownloadingServices => gapps::Stage::DownloadingServices,
        types::GappsStage::Unspecified => return None,
    };
    Some(gapps::Progress {
        stage,
        done: progress.done,
        total: progress.total,
    })
}

pub(crate) fn widevine_package_to_wire(package: &WidevinePackage) -> types::WidevinePackage {
    types::WidevinePackage {
        apex: package.apex.clone(),
        version: package.version.clone(),
        android_major: package.android_major,
        abi: package.abi.clone(),
        source: package.source.clone(),
        size: package.size,
        sha256: (0..package.sha256.len() / 2)
            .filter_map(|i| u8::from_str_radix(package.sha256.get(i * 2..i * 2 + 2)?, 16).ok())
            .collect(),
        license: package.license.clone(),
    }
}

pub(crate) fn widevine_package_from_wire(package: types::WidevinePackage) -> WidevinePackage {
    WidevinePackage {
        apex: package.apex,
        version: package.version,
        android_major: package.android_major,
        abi: package.abi,
        source: package.source,
        size: package.size,
        sha256: package.sha256.iter().map(|b| format!("{b:02x}")).collect(),
        license: package.license,
    }
}

pub(crate) fn widevine_to_wire(status: &WidevineStatus) -> types::Widevine {
    types::Widevine {
        package: status.package.as_ref().map(widevine_package_to_wire),
        on_disk: status.on_disk,
        running: status.running,
        active: status.active,
        restart_needed: status.restart_needed,
    }
}

pub(crate) fn widevine_from_wire(status: types::Widevine) -> WidevineStatus {
    WidevineStatus {
        package: status.package.map(widevine_package_from_wire),
        on_disk: status.on_disk,
        running: status.running,
        active: status.active,
        restart_needed: status.restart_needed,
    }
}

pub(crate) fn package_to_wire(package: &Package) -> types::ArmTranslationPackage {
    types::ArmTranslationPackage {
        name: package.name.clone(),
        version: package.version.clone(),
        library: package.library.clone(),
        abis: package.abis.clone(),
        license: package.license.clone(),
    }
}

pub(crate) fn package_from_wire(package: types::ArmTranslationPackage) -> Package {
    Package {
        name: package.name,
        version: package.version,
        library: package.library,
        abis: package.abis,
        license: package.license,
    }
}

/// The settings as the service reported them, with what it says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsReport {
    pub settings: Settings,
    pub facts: ServiceFacts,
    /// The caller's network as it stands now; `None` from a service that does not report it.
    pub network: Option<NetworkStatus>,
    /// Where adb auto-connect stands for the caller's Android. Off from a service that does
    /// not report it.
    pub adb_auto_connect_state: AutoConnectState,
    /// Whether the caller's window manager can turn the host's touch gestures off, as it last
    /// told the service. Unknown until it has, and from a service that does not report it.
    pub touch_gestures: TouchGesturesState,
    /// What the caller's graphics renderer runs on, as their window manager last told the
    /// service. Unknown until it has, and from a service that does not report it.
    pub graphics: GraphicsState,
    /// How far `adb shell` may elevate to root: "off", "ask" or "remember" while developer
    /// mode is on, "unavailable" while root elevation is off, and empty while developer mode is
    /// off (adb is closed) or from a service that does not report it.
    pub adb_shell_root: String,
    /// How the caller's root requests are approved: "admin" or "owner". Empty from a service
    /// that does not report it.
    pub root_approval: String,
    /// Whether the computer's authorization service, at its default settings, keeps no record
    /// of which administrator approved a root request, so a client says so and how to turn the
    /// record on (`root_approval::ui_text::approver_unrecorded_notice`). Only a Linux service
    /// sets it.
    pub root_approver_unrecorded: bool,
    /// The root certificates added to the computer that the caller's Android is given while
    /// `settings.host_certificates` is on. Empty from a service that does not report them.
    pub imported_certificates: Vec<crate::host_certificates::ImportedCertificate>,
    /// What became of each folder in `settings.shared_folders`, on a host that asks the user for
    /// each. Empty on the others.
    pub folder_states: crate::held_folders::FolderStates,
    /// The install policy, and what the organization's policy manages.
    pub install: InstallPolicyReport,
}

/// The install policy as the service reports it with the settings, and what the
/// organization's policy manages on the computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPolicyReport {
    pub policy: crate::install_policy::InstallPolicy,
    /// The settings the organization's policy decides, by the names `dsa settings set` takes.
    pub managed: Vec<String>,
    /// Whether the alternative stores and microG may be installed.
    pub alternative_stores_allowed: bool,
    /// Whether Google Play may be installed and used.
    pub google_play_allowed: bool,
}

impl Default for InstallPolicyReport {
    /// What a service older than the install policy means: open, nothing managed, nothing
    /// locked.
    fn default() -> InstallPolicyReport {
        InstallPolicyReport {
            policy: Default::default(),
            managed: Vec::new(),
            alternative_stores_allowed: true,
            google_play_allowed: true,
        }
    }
}

impl InstallPolicyReport {
    /// Whether the organization's policy decides the setting `name`.
    pub fn is_managed(&self, name: &str) -> bool {
        self.managed.iter().any(|managed| managed == name)
    }

    /// The locks the install rule applies, as the service reported them.
    pub fn locks(&self) -> crate::install_policy::Locks {
        crate::install_policy::Locks {
            alternative_stores: self.alternative_stores_allowed,
        }
    }
}

/// The install policy a Settings message carries. An empty mode is a service older than the
/// install policy, which installs everything and locks nothing; a value that does not read is
/// shown as it is closest to (an unknown mode as the most restricted, entries that do not read
/// left out), since the service decides installs, not the client.
pub(crate) fn install_policy_from_wire(
    mode: &str,
    allowlist: &[String],
    managed: Vec<String>,
    alternative_stores_allowed: bool,
    google_play_allowed: bool,
) -> InstallPolicyReport {
    use crate::install_policy::{AllowEntry, InstallPolicy, Mode};
    if mode.trim().is_empty() {
        return InstallPolicyReport::default();
    }
    InstallPolicyReport {
        policy: InstallPolicy {
            mode: Mode::from_code(mode).unwrap_or(Mode::Allowlist),
            allowlist: allowlist
                .iter()
                .filter_map(|entry| AllowEntry::parse(entry).ok())
                .collect(),
        },
        managed,
        alternative_stores_allowed,
        google_play_allowed,
    }
}

/// The settings in a service's answer, with what the Android part adds to them.
pub(crate) fn settings_from_wire(mut settings: types::Settings) -> SettingsReport {
    let adb_auto_connect_state = AutoConnectState::parse(&settings.adb_auto_connect_state);
    let adb_shell_root = std::mem::take(&mut settings.adb_shell_root);
    let root_approval = std::mem::take(&mut settings.root_approval);
    let root_approver_unrecorded = settings.root_approver_unrecorded;
    let install = install_policy_from_wire(
        &settings.install_policy,
        &settings.install_allowlist,
        settings.managed.clone(),
        settings.alternative_stores_allowed,
        settings.google_play_allowed,
    );
    let ServiceSettings {
        settings,
        facts,
        network,
        touch_gestures,
        graphics,
        imported_certificates,
        folder_states,
    } = ServiceSettings::from_wire(settings, &SETTINGS_WIRE);
    SettingsReport {
        settings,
        facts,
        network,
        adb_auto_connect_state,
        touch_gestures,
        graphics,
        adb_shell_root,
        root_approval,
        root_approver_unrecorded,
        imported_certificates,
        folder_states,
        install,
    }
}

/// How Android's own settings travel in the local API's settings message: the link, developer
/// mode, adb, ARM translation and root elevation fields.
pub struct AndroidSettingsWire;

/// Android's own settings in the local API's settings message, for its part of the service and
/// for every client of a service with Android.
pub static SETTINGS_WIRE: AndroidSettingsWire = AndroidSettingsWire;

impl GuestSettingsWire for AndroidSettingsWire {
    fn read(&self, wire: &types::Settings) -> GuestSettings {
        let mut guest = GuestSettings::default();
        AndroidOptions {
            links_in_android: wire.links_in_android,
            developer_mode: wire.developer_mode,
            // 0 means the default port, and so does one that is not a port at all.
            adb_port: normalise_adb_port(u16::try_from(wire.adb_port).unwrap_or(0)),
            adb_auto_connect: wire.adb_auto_connect,
            arm_translation: wire.arm_translation,
            cellular: wire.cellular,
            root_elevation: wire.root_elevation,
        }
        .put_guest(&mut guest);
        guest
    }

    fn refusal(&self, wire: &types::Settings) -> Option<String> {
        u16::try_from(wire.adb_port).err().map(|_| {
            format!(
                "the adb port {} is not a TCP port; use one from 1 to 65535",
                wire.adb_port
            )
        })
    }

    fn write(&self, settings: &GuestSettings, wire: &mut types::Settings) {
        let android = AndroidOptions::of_guest(settings);
        wire.links_in_android = android.links_in_android;
        wire.root_elevation = android.root_elevation;
        wire.developer_mode = android.developer_mode;
        wire.adb_port = android.adb_port.into();
        wire.adb_auto_connect = android.adb_auto_connect;
        wire.arm_translation = android.arm_translation;
        wire.cellular = android.cellular;
    }
}
