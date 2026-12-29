//! The parts of the host's configuration file that are the same on every host: the update
//! settings, the default values, the rules that decide whether a file is usable, and the
//! placeholders an installer fills in.
//!
//! The file itself, with the keys only one host has (its VM's sockets, its pipe, how it finds
//! a user's profile), is read by each platform crate, which takes its defaults and its rules
//! from here so every host reads the same file the same way.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};

use crate::session::SessionConfig;
use crate::settings::{
    keep_first_channel_logged, service_settings, FileSettings, PreviousRenderGpu, SettingsStore,
};
use crate::update::manifest;
use crate::update::policy::InstalledImage;
use crate::update::program::ReleaseChannel;
use crate::update::service::UpdatesConfig;
use crate::update::store::ImageStore;

pub fn default_vm_name() -> String {
    "dsa-android".into()
}
pub fn default_processors() -> u32 {
    4
}
pub fn default_control_port() -> u32 {
    5000
}
pub fn default_log_port() -> u32 {
    5001
}
pub fn default_connect_timeout_secs() -> u64 {
    120
}
pub fn default_stop_timeout_secs() -> u64 {
    crate::session::DEFAULT_STOP_TIMEOUT.as_secs()
}
pub fn default_data_disk_size_gb() -> u32 {
    64
}
pub fn default_ready_timeout_secs() -> u64 {
    crate::session::DEFAULT_READY_TIMEOUT.as_secs()
}
pub fn default_doze_delay_secs() -> u64 {
    crate::session::DEFAULT_DOZE_DELAY.as_secs()
}
pub fn default_check_interval_hours() -> u64 {
    24
}
pub fn default_boot_timeout_secs() -> u64 {
    300
}
pub fn default_true() -> bool {
    true
}

/// Where new images are published and who may sign them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSettings {
    /// The signed image list of the stable channel (`hosted-images.json`, or
    /// `hosted-images-arm64.json` on an ARM64 host), which names stable images only. Its
    /// signature is at the same URL plus `.sig`. A computer on the pre-release channel reads the
    /// pre-release list published beside it (`hosted-images-prerelease.json`,
    /// `hosted-images-prerelease-arm64.json`) instead, and this one while that cannot be fetched.
    /// The name DSA 1.0 to 1.2 gave its list is read as the one for this DSA
    /// ([`hosted_image_list_url`](crate::update::versions::hosted_image_list_url)).
    pub list_url: String,
    /// Public keys, 32 bytes in hexadecimal, any of which may sign the list.
    pub trusted_keys: Vec<String>,
    #[serde(default = "default_check_interval_hours")]
    pub check_interval_hours: u64,
    /// How long a new image may take to finish its first boot before it is undone.
    #[serde(default = "default_boot_timeout_secs")]
    pub boot_timeout_secs: u64,
    /// The signed program list of the stable channel, for updating DSA itself. Its signature
    /// is at the same URL plus `.sig`, and the same keys may sign it. Without it (and without
    /// `prerelease_program_list_url`) DSA is not updated.
    #[serde(default)]
    pub program_list_url: Option<String>,
    /// The signed program list of the pre-release channel, which a computer that takes
    /// pre-releases reads beside the stable one. A configuration written before the channels
    /// existed has none, and its `program_list_url` is then the only list.
    #[serde(default)]
    pub prerelease_program_list_url: Option<String>,
    /// The channel the installer was published on: `stable` or `prerelease`. A computer
    /// whose settings record no channel yet starts on it. Without it the version decides:
    /// below 1.0 every release is a pre-release.
    #[serde(default)]
    pub channel: Option<ReleaseChannel>,
    /// False turns updating DSA itself off; the program list is then never fetched.
    #[serde(default = "default_true")]
    pub program: bool,
    /// The service's own folder for downloaded setup files.
    #[serde(default)]
    pub program_dir: Option<PathBuf>,
}

impl UpdateSettings {
    pub fn keys(&self) -> Result<Vec<VerifyingKey>, HostConfigError> {
        self.trusted_keys
            .iter()
            .map(|key| manifest::parse_key(key).map_err(|e| HostConfigError(e.to_string())))
            .collect()
    }

    /// The channel of the installer that put version `running` here: the one the
    /// configuration names, else the one the version was published on.
    pub fn installer_channel(&self, running: &str) -> ReleaseChannel {
        self.channel
            .unwrap_or_else(|| ReleaseChannel::of_version(running))
    }

    /// Whether this configuration names any program list.
    pub fn has_program_list(&self) -> bool {
        self.program_list_url.is_some() || self.prerelease_program_list_url.is_some()
    }
}

/// Why a configuration file could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostConfigError(pub String);

impl fmt::Display for HostConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the host configuration is not usable: {}", self.0)
    }
}

impl std::error::Error for HostConfigError {}

/// Checks the keys that decide where the Android image comes from and how it is updated: an
/// image or an update store, the first image in that store, and a folder for setup files
/// when DSA updates itself.
pub fn check_image_sources(
    system_image: Option<&Path>,
    images_dir: Option<&Path>,
    first_image: Option<&InstalledImage>,
    update: Option<&UpdateSettings>,
) -> Result<(), HostConfigError> {
    match (system_image, images_dir, first_image) {
        (None, None, _) => {
            return Err(HostConfigError(
                "name either system_image or images_dir (with updates)".into(),
            ))
        }
        (_, Some(_), None) => {
            return Err(HostConfigError(
                "images_dir needs first_image, the image the installer put there".into(),
            ))
        }
        _ => {}
    }
    if let Some(update) = update {
        if images_dir.is_none() {
            return Err(HostConfigError("update needs images_dir".into()));
        }
        update.keys()?;
        if update.has_program_list() && update.program_dir.is_none() {
            return Err(HostConfigError(
                "program_list_url needs program_dir, the folder setup files are \
                 downloaded to"
                    .into(),
            ));
        }
    }
    Ok(())
}

/// The file in which every installation records what its package carries. The configuration
/// itself is kept across upgrades, since a user may have edited it, so it goes on naming the first
/// installation's image, update lists and programs; this file is replaced by every installation.
pub const INSTALLED_PACKAGE_FILE: &str = "installed-package.json";

/// What [`INSTALLED_PACKAGE_FILE`] says about the package installed last.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledPackage {
    /// The image the package put in the image store (`"none"` when it bundled none).
    pub first_image: InstalledImage,
    /// Whether the package was built only to test the installer.
    #[serde(default)]
    pub test_package: bool,
    /// The release lists the package was built to use.
    #[serde(default)]
    pub update: Option<UpdateSettings>,
    /// The kernel process the package installed: a configuration an older installation wrote
    /// runs Android on it from now on ([`InstalledKernel::replace_vm`]).
    #[serde(default)]
    pub kernel_process: Option<InstalledKernel>,
}

impl InstalledPackage {
    pub fn parse(json: &str) -> Result<InstalledPackage, HostConfigError> {
        serde_json::from_str(json).map_err(|e| HostConfigError(e.to_string()))
    }
}

/// The kernel process a package installs: Android's kernel as a program of the host.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledKernel {
    /// The kernel's program, `dsa-kernel`, with the program of Android's processes,
    /// `dsa-process`, beside it.
    pub program: PathBuf,
    /// The kernel it runs, which is this host's own build, never the image's.
    pub kernel: PathBuf,
}

impl InstalledKernel {
    /// Puts this, the installed package's, in place of the VM of a configuration an older
    /// installation wrote: `ours` is the kernel process that configuration names, if any, and
    /// `vm_kernel` the kernel of its VM, for the line to log. A kernel process the user named stays.
    /// Returns what it changed or found.
    pub fn replace_vm(
        &self,
        ours: &mut Option<InstalledKernel>,
        vm_kernel: Option<&Path>,
    ) -> Option<String> {
        match ours {
            None => {
                let with = vm_kernel
                    .map(|kernel| format!(" with the kernel {kernel:?}"))
                    .unwrap_or_default();
                *ours = Some(self.clone());
                Some(format!(
                    "the configuration runs Android in a VM{with}; running it on the installed \
                     kernel process {:?} with the kernel {:?} instead",
                    self.program, self.kernel
                ))
            }
            Some(ours) if ours != self => Some(format!(
                "the configuration names the kernel process {:?} with the kernel {:?}, not the \
                 installed {:?} with {:?}; keeping the configuration's",
                ours.program, ours.kernel, self.program, self.kernel
            )),
            Some(_) => None,
        }
    }
}

/// Why Android cannot start under a configuration without a kernel process.
pub const NO_KERNEL_PROCESS: &str = "the configuration names no kernel process \
     (kernel_process), so Android cannot start: install DSA again, which writes it";

/// The keys of a configuration for Android in a VM that every host had, and that Android on the
/// kernel process does not use: the VM's memory and processors (the kernel takes the computer's as
/// Android uses them), its ports, how it had the read-only disks, and the memory it shared for the
/// documents apps print. A host has keys of its own beside them.
pub const VM_KEYS: [&str; 7] = [
    "memory_mb",
    "processors",
    "page_reporting_order",
    "control_port",
    "log_port",
    "direct_mapped_images",
    "print_shared_memory_mb",
];

/// Takes the keys of Android in a VM, [`VM_KEYS`] and the host's own `more`, out of a configuration
/// file's contents, so that a file an earlier release or its user wrote still starts the service,
/// which refuses keys it does not know. Returns a line for the service's log for each one there was.
pub fn leave_out_vm_keys(contents: &mut serde_json::Value, more: &[&str]) -> Vec<String> {
    let Some(contents) = contents.as_object_mut() else {
        return Vec::new();
    };
    VM_KEYS
        .iter()
        .chain(more)
        .filter(|key| contents.remove(**key).is_some())
        .map(|key| {
            format!(
                "the configuration's {key} is for Android in a VM; Android runs on the kernel \
                 process, which does not use it"
            )
        })
        .collect()
}

/// Replaces `{data}` and `{program}` in the configuration file's text with the folders the
/// installer put the data and the program in. The user chooses both while installing, so
/// the file cannot name them when it is built.
pub fn expand_locations(text: &str, data: &Path, program: &Path) -> String {
    let json = |path: &Path| {
        let path = path.to_string_lossy();
        serde_json::to_string(path.trim_end_matches(['\\', '/']))
            .expect("a string serialises")
            .trim_matches('"')
            .to_string()
    };
    text.replace("{data}", &json(data))
        .replace("{program}", &json(program))
}

/// The file a preset installer leaves beside the program (in the app bundle's resources on
/// macOS) to fix the computer to one Android major. A default installer leaves none.
pub const PRESET_FILE: &str = "installer-preset.json";

/// What a preset installer (such as `a16`) carries: the Android major it installs and keeps.
/// The installer is the same build as the default one; only this differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallerPreset {
    pub android_major: u32,
}

impl InstallerPreset {
    pub fn parse(json: &str) -> Result<InstallerPreset, HostConfigError> {
        let preset: InstallerPreset =
            serde_json::from_str(json).map_err(|e| HostConfigError(e.to_string()))?;
        if preset.android_major == 0 {
            return Err(HostConfigError(
                "an installer preset names Android major 0, which is no version".into(),
            ));
        }
        Ok(preset)
    }

    /// Reads [`PRESET_FILE`] in `dir`: `Ok(None)` when there is none (a default
    /// installation).
    pub fn read_in(dir: &Path) -> Result<Option<InstallerPreset>, HostConfigError> {
        let path = dir.join(PRESET_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => InstallerPreset::parse(&text)
                .map(Some)
                .map_err(|e| HostConfigError(format!("{}: {}", path.display(), e.0))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(HostConfigError(format!("reading {}: {e}", path.display()))),
        }
    }

    /// Reads the preset in `dir`, if there is one, and applies it to `store`: the line to
    /// log, or `None` for a default installation.
    pub fn apply_from(dir: &Path, store: &ImageStore) -> Option<String> {
        match InstallerPreset::read_in(dir) {
            Ok(Some(preset)) => preset.apply(store),
            Ok(None) => None,
            Err(why) => Some(why.to_string()),
        }
    }

    /// Fixes `store` to this preset's major ([`ImageStore::apply_preset`]), once. Returns the
    /// line to log: what was done, or why the version was left as it was.
    pub fn apply(&self, store: &ImageStore) -> Option<String> {
        match store.apply_preset(self.android_major) {
            Ok(None) => store
                .state()
                .ok()
                .filter(|state| state.pinned_major() == Some(self.android_major))
                .map(|_| {
                    format!(
                        "this installation is fixed to Android {}",
                        self.android_major
                    )
                }),
            Ok(Some(why)) => Some(why),
            Err(why) => Some(format!(
                "fixing this installation to Android {}: {why}",
                self.android_major
            )),
        }
    }
}

/// What every host's configuration file says in the same words: where the image store is,
/// how the session is timed and where updates come from. Each platform's file has these keys
/// beside its own (the VM's sockets, its pipe, how it finds a user's profile), reads them into
/// its own struct, which keeps its unknown-key check, and hands the shared ones over here, so
/// the rules built on them (the session's timings, the update store, the settings store) are
/// written once.
pub trait HostConfigFile {
    /// The update store's folder.
    fn images_dir(&self) -> Option<&Path>;
    /// The image the installer put in the store.
    fn first_image(&self) -> Option<&InstalledImage>;
    /// The image the package installed last bundled, for a host whose package bundles one.
    fn bundled_image(&self) -> Option<&InstalledImage> {
        None
    }
    /// The folder of image folders the installer put outside the update store, which the
    /// store reads in place ([`UpdatesConfig::installed_images_dir`]); `None` for a host whose
    /// installer puts its image in the store.
    fn installed_images_dir(&self) -> Option<&Path> {
        None
    }
    /// Where new images and program updates come from.
    fn update(&self) -> Option<&UpdateSettings>;
    fn connect_timeout_secs(&self) -> u64;
    fn ready_timeout_secs(&self) -> u64;
    fn stop_timeout_secs(&self) -> u64;
    fn doze_delay_secs(&self) -> u64;
    fn freeze_after_minutes(&self) -> Option<u64>;

    /// The session's timings.
    fn session_config(&self) -> SessionConfig {
        SessionConfig {
            connect_timeout: Duration::from_secs(self.connect_timeout_secs()),
            ready_timeout: Duration::from_secs(self.ready_timeout_secs()),
            stop_timeout: Duration::from_secs(self.stop_timeout_secs()),
            doze_delay: Duration::from_secs(self.doze_delay_secs()),
            freeze_after: self
                .freeze_after_minutes()
                .map(|minutes| Duration::from_secs(minutes.saturating_mul(60))),
            ..SessionConfig::default()
        }
    }

    /// The channel of the installer that put version `running` here: the configured one, else
    /// the one the version was published on.
    fn installer_channel(&self, running: &str) -> ReleaseChannel {
        self.update().map_or_else(
            || ReleaseChannel::of_version(running),
            |update| update.installer_channel(running),
        )
    }

    /// Whether this installation downloads new Android images at all.
    fn image_updates_available(&self) -> bool {
        self.update().is_some() && self.images_dir().is_some()
    }
}

/// What the configuration says about the update store.
pub fn updates_config(config: &dyn HostConfigFile) -> UpdatesConfig<'_> {
    UpdatesConfig {
        images_dir: config.images_dir(),
        first_image: config.first_image(),
        installed_images_dir: config.installed_images_dir(),
        bundled_image: config.bundled_image(),
        boot_timeout_secs: config.update().map(|u| u.boot_timeout_secs),
        preset_dir: None,
    }
}

/// The settings in the service's own folder `dir`, as a store.
pub fn settings_store(
    dir: PathBuf,
    first_channel: Option<ReleaseChannel>,
    previous_render_gpu: Option<PreviousRenderGpu>,
) -> Arc<dyn SettingsStore> {
    Arc::new(service_settings(
        dir,
        &crate::android_settings::LAYOUT,
        first_channel,
        previous_render_gpu,
    ))
}

/// The settings in `dir`, with the release channel recorded first when the settings record none
/// yet (`first_channel`, the installer's), so that every later upgrade keeps it, and the
/// service's log saying which channel it is.
pub fn service_file_settings(
    dir: PathBuf,
    first_channel: ReleaseChannel,
    previous_render_gpu: Option<PreviousRenderGpu>,
    build: &str,
) -> FileSettings {
    let files = service_settings(
        dir.clone(),
        &crate::android_settings::LAYOUT,
        Some(first_channel),
        previous_render_gpu,
    );
    // Before anything else is written into the folder: a new installation is told by its being
    // empty.
    if let Err(why) = crate::first_setup::record_installation(&files, &dir) {
        eprintln!("{build}: recording whether this installation is new failed: {why}");
    }
    keep_first_channel_logged(&files, build);
    files
}

/// [`service_file_settings`] as a store.
pub fn service_settings_store(
    dir: PathBuf,
    first_channel: ReleaseChannel,
    previous_render_gpu: Option<PreviousRenderGpu>,
    build: &str,
) -> Arc<dyn SettingsStore> {
    Arc::new(service_file_settings(
        dir,
        first_channel,
        previous_render_gpu,
        build,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kernel(at: &str) -> InstalledKernel {
        InstalledKernel {
            program: Path::new(at).join("dsa-kernel"),
            kernel: Path::new(at).join("vmlinux"),
        }
    }

    #[test]
    fn fr15_a_configuration_from_the_vm_runs_on_the_installed_kernel_process() {
        let installed = kernel("installed");
        let mut ours = None;
        let note = installed.replace_vm(&mut ours, Some(Path::new("vm/bzImage")));
        assert!(note.unwrap().contains("bzImage"));
        assert_eq!(ours.as_ref(), Some(&installed));
        // Read again, the configuration is as installed and there is nothing to say.
        assert_eq!(installed.replace_vm(&mut ours, None), None);
        assert_eq!(ours, Some(installed));
    }

    #[test]
    fn fr15_the_keys_of_android_in_a_vm_are_left_out_with_a_line_for_each() {
        let mut contents = serde_json::json!({
            "image_dir": "/a", "memory_mb": 4096, "crosvm": "/c", "colour": 1
        });
        let notes = leave_out_vm_keys(&mut contents, &["crosvm", "sandbox"]);
        // What no host ever had stays, for the reader to refuse.
        assert_eq!(
            contents,
            serde_json::json!({ "image_dir": "/a", "colour": 1 })
        );
        assert_eq!(notes.len(), 2, "{notes:?}");
        for (note, key) in notes.iter().zip(["memory_mb", "crosvm"]) {
            assert!(note.contains(&format!("'s {key} is for")), "{note}");
        }
        assert!(leave_out_vm_keys(&mut contents, &["crosvm"]).is_empty());
    }

    #[test]
    fn fr15_a_kernel_process_the_user_named_stays() {
        let mut ours = Some(kernel("own"));
        let note = kernel("installed").replace_vm(&mut ours, None).unwrap();
        assert!(note.contains("keeping"), "{note}");
        assert_eq!(ours, Some(kernel("own")));
    }
}
