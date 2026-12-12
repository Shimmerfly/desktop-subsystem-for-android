//! The Linux service's configuration file, `/etc/dsa/dsa-hostd.json` by default.
//!
//! ```json
//! {
//!   "images_dir": "/var/lib/dsa",
//!   "first_image": { "version": "16.0.0-1", "android_major": 16, "build": 1234500 },
//!   "update": { "list_url": "https://.../releases.json", "trusted_keys": ["..."] }
//! }
//! ```
//!
//! Every key has a default except where Android's image is: either `image_dir`, one image
//! folder booted as it is, or `images_dir` and `first_image`, the update store the package
//! fills and image updates replace. The package writes the second kind
//! (`packaging/dsa-hostd.json.in`): its image in `/var/lib/dsa/images/<version>`, the store the
//! service writes, and the signed image list of its architecture in `update`. The defaults, the
//! ports and the timeouts are the same as on every host.

use std::path::{Path, PathBuf};

use dsa_host_core::host_config::{
    default_connect_timeout_secs, default_control_port, default_data_disk_size_gb,
    default_doze_delay_secs, default_log_port, default_processors, default_ready_timeout_secs,
    default_stop_timeout_secs, default_true, HostConfigFile, UpdateSettings,
};
use dsa_host_core::root_approval::FolderApprover;
use dsa_host_core::update::policy::InstalledImage;
use serde::Deserialize;

/// Where the configuration file is, unless `dsa-hostd` is told otherwise.
pub const DEFAULT_CONFIG: &str = "/etc/dsa/dsa-hostd.json";
/// Where the local API is served, which is where `dsa` looks.
pub const DEFAULT_SOCKET: &str = "/run/dsa/host.sock";
/// The machine's DSA folder.
pub const DEFAULT_MACHINE_DIR: &str = "/var/lib/dsa";

fn default_socket() -> PathBuf {
    DEFAULT_SOCKET.into()
}
fn default_machine_dir() -> PathBuf {
    DEFAULT_MACHINE_DIR.into()
}
/// Free page reporting of every free 4 KiB page: memory the guest frees goes back to the host
/// at once, without waiting for compaction to gather it into 2 MiB blocks. crosvm returns each
/// reported range to the host as it comes.
fn default_page_reporting_order() -> u8 {
    0
}

/// A path that may be written as an empty string, which means none, so a package can fill in
/// only what it has.
fn optional_path<'de, D>(deserializer: D) -> Result<Option<PathBuf>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let path: Option<PathBuf> = Option::deserialize(deserializer)?;
    Ok(path.filter(|p| !p.as_os_str().is_empty()))
}

/// The service's settings, as written in the configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    /// The name each user's VM starts with, followed by their user ID.
    #[serde(default = "dsa_host_core::host_config::default_vm_name")]
    pub vm_name: String,
    /// One image folder, booted as it is, without updates.
    #[serde(default, deserialize_with = "optional_path")]
    pub image_dir: Option<PathBuf>,
    /// A disk of the image in `image_dir`; without `image_dir`, its folder is the image folder.
    #[serde(default, deserialize_with = "optional_path")]
    pub system_image: Option<PathBuf>,
    /// The update store: `<images_dir>/images/<version>/`. It is used with `first_image`.
    #[serde(default, deserialize_with = "optional_path")]
    pub images_dir: Option<PathBuf>,
    /// The image the package put in `images_dir`.
    #[serde(default)]
    pub first_image: Option<InstalledImage>,
    #[serde(default)]
    pub update: Option<UpdateSettings>,
    /// The kernel for an image that carries none of its own.
    #[serde(default, deserialize_with = "optional_path")]
    pub kernel: Option<PathBuf>,
    /// More kernel command line, after the image's.
    #[serde(default)]
    pub kernel_cmdline: String,
    /// The crosvm program; by default the one DSA's package installs beside the service.
    #[serde(default, deserialize_with = "optional_path")]
    pub crosvm: Option<PathBuf>,
    /// Whether crosvm runs each of the VM's devices in its sandbox (minijail).
    #[serde(default = "default_true")]
    pub sandbox: bool,
    /// The VM's starting memory in MiB, whatever the user's limit, for tests and development.
    #[serde(default)]
    pub memory_mb: Option<u32>,
    /// Whether the VM may grow while it runs (virtio-mem plugs memory in). Off, it keeps its
    /// starting size.
    #[serde(default = "default_true")]
    pub grow_memory: bool,
    /// The size in MiB of the memory the VM shares for the PDFs apps print (64 when absent, 0 for
    /// none): a file in `/dev/shm` the agent writes each document into and the print dialog
    /// reads it from, instead of the document crossing the control channel in pieces. Its pages
    /// take memory only while a document is printed.
    #[serde(default)]
    pub print_shared_memory_mb: Option<u64>,
    #[serde(default = "default_processors")]
    pub processors: u32,
    #[serde(default = "default_page_reporting_order")]
    pub page_reporting_order: u8,
    /// Whether the VM has a network adapter.
    #[serde(default = "default_true")]
    pub network: bool,
    #[serde(default = "default_data_disk_size_gb")]
    pub data_disk_size_gb: u32,
    #[serde(default = "default_control_port")]
    pub control_port: u32,
    #[serde(default = "default_log_port")]
    pub log_port: u32,
    #[serde(default = "default_connect_timeout_secs")]
    pub connect_timeout_secs: u64,
    #[serde(default = "default_stop_timeout_secs")]
    pub stop_timeout_secs: u64,
    #[serde(default = "default_ready_timeout_secs")]
    pub ready_timeout_secs: u64,
    #[serde(default = "default_doze_delay_secs")]
    pub doze_delay_secs: u64,
    /// How long Android stays in Doze before it is frozen, for a user who turned freezing on.
    #[serde(default)]
    pub freeze_after_minutes: Option<u64>,
    /// The direct-mapped mode: each boot attaches the image's system disk and the user's
    /// add-on disk as virtio-pmem instead of virtio-blk, so the guest maps the read-only
    /// partitions' files from the host's page cache rather than keeping a cache of its own
    /// (`dsa_host_core::direct_mapped`). Off until its saving is measured; only for images
    /// that carry the mode's mount table.
    #[serde(default)]
    pub direct_mapped_images: bool,
    /// Where the local API is served.
    #[serde(default = "default_socket")]
    pub socket: PathBuf,
    /// The machine's DSA folder: settings, logs, and the update store unless `images_dir`
    /// says otherwise.
    #[serde(default = "default_machine_dir")]
    pub machine_dir: PathBuf,
    /// The program that shows the user's Android windows, with its arguments, started in the
    /// user's graphical session when their Android starts and again if it ends. Without it
    /// the service starts none.
    #[serde(default)]
    pub window_manager: Option<Vec<String>>,
    /// For the image's boot checks only: a folder that answers the root elevation prompts in
    /// place of the administrator's polkit prompt ([`FolderApprover`]). Whoever can write it
    /// approves root for every app, so the service takes it only when it is a folder of the
    /// service's own user that no one else may write. A package never sets it.
    #[serde(default, deserialize_with = "optional_path")]
    pub test_root_approver: Option<PathBuf>,
    /// For the image's boot checks only: the host volume's size and room this service hands
    /// each boot's `/data` ([`TestDataSpace`]), so the checks can see the guest's kernel show
    /// them, hold `/data` to the room and grow it. The Linux host does not follow its volume
    /// yet, so without it Android formats `/data` at its partition's size and shows its own
    /// size and free space. A package never sets it.
    #[serde(default)]
    pub test_data_space: Option<TestDataSpace>,
    /// For the image's boot checks only: the file that is the user's Android disk in place of
    /// the one in their data folder, so a check starts on a new one and leaves theirs alone.
    /// A package never sets it.
    #[serde(default, deserialize_with = "optional_path")]
    pub test_data_disk: Option<PathBuf>,
    /// Where Google Play's builds are read from: a mirror laid out as LiteGapps' project on
    /// SourceForge is, given as an `https:` address, a `file:` address or a folder. Without
    /// it, LiteGapps' own project.
    #[serde(default)]
    pub gapps_project: Option<String>,
}

/// What a boot check hands the guest for `/data` (`test_data_space`), as the Windows host hands
/// it from its volume: bytes, each as `dsa_host_core::disk::space::DiskRoom` has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct TestDataSpace {
    pub volume_bytes: u64,
    pub room_bytes: u64,
    pub grow_below_bytes: u64,
    pub grow_step_bytes: u64,
}

impl TestDataSpace {
    /// The bootconfig line that carries it.
    pub fn bootconfig(&self) -> String {
        dsa_host_core::disk::space::data_space_line(&dsa_host_core::disk::space::DiskRoom {
            volume_bytes: self.volume_bytes,
            room_bytes: self.room_bytes,
            grow_below_bytes: self.grow_below_bytes,
            grow_step_bytes: self.grow_step_bytes,
        })
    }
}

/// Whether `dir` is a folder of the service's own user that no one else may write, as a
/// test approver's folder must be.
#[cfg(unix)]
fn test_approver_folder_is_private(dir: &Path) -> Result<PathBuf, ConfigError> {
    use std::os::unix::fs::MetadataExt as _;
    let resolved = std::fs::canonicalize(dir).map_err(|e| {
        ConfigError(format!(
            "test_root_approver names {}, which cannot be read: {e}",
            dir.display()
        ))
    })?;
    let meta = std::fs::metadata(&resolved).map_err(|e| ConfigError(e.to_string()))?;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.uid() != me || meta.mode() & 0o022 != 0 {
        return Err(ConfigError(format!(
            "test_root_approver names {}, which is not a folder of this service's user that \
             no one else may write; whoever can write it approves root for every app",
            dir.display()
        )));
    }
    // A private directory can still be replaced when someone else controls a parent.
    // Sticky directories such as /tmp are safe when their owner is root or this user.
    for parent in resolved.ancestors().skip(1) {
        let meta = std::fs::metadata(parent).map_err(|e| ConfigError(e.to_string()))?;
        if !meta.is_dir()
            || (meta.uid() != 0 && meta.uid() != me)
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Err(ConfigError(format!(
                "test_root_approver has an unsafe parent {}; another user could replace it",
                parent.display()
            )));
        }
    }
    Ok(resolved)
}

#[cfg(not(unix))]
fn test_approver_folder_is_private(dir: &Path) -> Result<PathBuf, ConfigError> {
    Err(ConfigError(format!(
        "test_root_approver names {}, and test approvers are only taken on Linux",
        dir.display()
    )))
}

/// Why a configuration file cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl HostConfig {
    pub fn parse(json: &str) -> Result<HostConfig, ConfigError> {
        let mut config: HostConfig =
            serde_json::from_str(json).map_err(|e| ConfigError(e.to_string()))?;
        if config.image_dir.is_none() {
            config.image_dir = config
                .system_image
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf);
        }
        if config.first_image.is_some() && config.images_dir.is_none() {
            return Err(ConfigError(
                "first_image names the image in the update store, which needs images_dir".into(),
            ));
        }
        if config.first_image.is_none() && config.image_dir.is_none() {
            return Err(ConfigError(
                "the configuration names no Android image: give images_dir with first_image, \
                 or image_dir"
                    .into(),
            ));
        }
        if config.update.is_some() && config.first_image.is_none() {
            return Err(ConfigError(
                "update needs images_dir and first_image, where new images go".into(),
            ));
        }
        if config
            .test_data_disk
            .as_deref()
            .is_some_and(|p| !p.is_absolute())
        {
            return Err(ConfigError(
                "test_data_disk must be an absolute path".into(),
            ));
        }
        if !config.socket.is_absolute() || !config.machine_dir.is_absolute() {
            return Err(ConfigError(
                "socket and machine_dir must be absolute paths".into(),
            ));
        }
        Ok(config)
    }

    pub fn load(path: &Path) -> Result<HostConfig, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ConfigError(format!("reading {}: {e}", path.display())))?;
        HostConfig::parse(&text).map_err(|e| ConfigError(format!("{}: {e}", path.display())))
    }

    pub fn settings_dir(&self) -> PathBuf {
        self.machine_dir.join("settings")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.machine_dir.join("logs")
    }

    /// The approver the configuration names for tests in place of the administrator's
    /// prompt, if any: `Ok(None)` when it names none, and an error when the folder it names
    /// is not one only the service's user may write, so a configuration that would let
    /// someone else approve root is refused rather than used.
    pub fn test_root_approver(&self) -> Result<Option<FolderApprover>, ConfigError> {
        let Some(dir) = &self.test_root_approver else {
            return Ok(None);
        };
        let resolved = test_approver_folder_is_private(dir)?;
        Ok(Some(FolderApprover::new(&resolved)))
    }
}

impl HostConfigFile for HostConfig {
    fn images_dir(&self) -> Option<&Path> {
        self.images_dir.as_deref()
    }
    fn first_image(&self) -> Option<&InstalledImage> {
        self.first_image.as_ref()
    }
    /// The package writes the configuration with every version (an edited one is kept, and the
    /// store then finds the package's image among its complete ones), so its first image is the
    /// image the package installed last: a newer one than the store boots is taken up.
    fn bundled_image(&self) -> Option<&InstalledImage> {
        self.first_image.as_ref()
    }
    fn update(&self) -> Option<&UpdateSettings> {
        self.update.as_ref()
    }
    fn connect_timeout_secs(&self) -> u64 {
        self.connect_timeout_secs
    }
    fn ready_timeout_secs(&self) -> u64 {
        self.ready_timeout_secs
    }
    fn stop_timeout_secs(&self) -> u64 {
        self.stop_timeout_secs
    }
    fn doze_delay_secs(&self) -> u64 {
        self.doze_delay_secs
    }
    fn freeze_after_minutes(&self) -> Option<u64> {
        self.freeze_after_minutes
    }
}

// Linux paths: "/a" is not absolute on Windows, where the workspace is also tested.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn fr14_an_update_store_configuration_is_read_with_the_defaults() {
        let config = HostConfig::parse(
            r#"{
                "images_dir": "/var/lib/dsa",
                "first_image": { "version": "16.0.0-1", "android_major": 16, "build": 1 }
            }"#,
        )
        .unwrap();
        assert_eq!(config.socket, PathBuf::from("/run/dsa/host.sock"));
        assert_eq!(config.control_port, 5000);
        assert_eq!(config.log_port, 5001);
        assert!(config.grow_memory && config.network && config.sandbox);
        // Freed memory goes back in pieces as small as a page, so none waits in the guest.
        assert_eq!(config.page_reporting_order, 0);
        assert_eq!(
            config.settings_dir(),
            PathBuf::from("/var/lib/dsa/settings")
        );
        assert_eq!(
            config.session_config().stop_timeout,
            Duration::from_secs(45)
        );
    }

    #[test]
    fn fr15_the_update_store_is_the_files_own_and_its_first_image_is_the_packages() {
        let config = HostConfig::parse(
            r#"{
                "images_dir": "/var/lib/dsa",
                "first_image": { "version": "16.0.0-1", "android_major": 16, "build": 1 },
                "update": { "list_url": "https://example.invalid/images.json",
                            "trusted_keys": [], "boot_timeout_secs": 90 }
            }"#,
        )
        .unwrap();
        let store = dsa_host_core::host_config::updates_config(&config);
        assert_eq!(store.images_dir, Some(Path::new("/var/lib/dsa")));
        assert_eq!(store.first_image.map(|i| i.build), Some(1));
        assert_eq!(store.bundled_image.map(|i| i.build), Some(1));
        assert_eq!(store.boot_timeout_secs, Some(90));
        assert!(config.image_updates_available());
    }

    #[test]
    fn nfr1_the_direct_mapped_mode_is_a_host_setting_that_is_off_by_default() {
        assert!(
            !HostConfig::parse(r#"{ "image_dir": "/a" }"#)
                .unwrap()
                .direct_mapped_images
        );
        assert!(
            HostConfig::parse(r#"{ "image_dir": "/a", "direct_mapped_images": true }"#)
                .unwrap()
                .direct_mapped_images
        );
    }

    #[test]
    fn fr14_a_configuration_without_an_image_is_refused() {
        assert!(HostConfig::parse("{}").is_err());
        assert!(HostConfig::parse(r#"{ "image_dir": "", "system_image": "" }"#).is_err());
        assert!(HostConfig::parse(
            r#"{ "first_image": { "version": "1", "android_major": 16, "build": 1 } }"#
        )
        .is_err());
        assert!(HostConfig::parse(r#"{ "image_dir": "/a", "colour": 1 }"#).is_err());
        assert!(HostConfig::parse(r#"{ "image_dir": "/a" }"#).is_ok());
    }

    /// The configuration the Linux package writes (build-packages.sh fills it in).
    const PACKAGE_CONFIG: &str = include_str!("../packaging/dsa-hostd.json.in");

    fn package_config(version: &str, major: &str, build: &str) -> HostConfig {
        let text = PACKAGE_CONFIG
            .replace("@KERNEL_NAME@", "bzImage")
            .replace("@IMAGE_VERSION@", version)
            .replace("@ANDROID_MAJOR@", major)
            .replace("@BUILD@", build)
            .replace(
                "@IMAGE_LIST_URL@",
                "https://github.com/thisisthepy/desktop-subsystem-for-android/releases/download/images/images.json",
            )
            // The public key of RFC 8032's first test vector.
            .replace(
                "@TRUSTED_KEY@",
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            )
            .replace("@CHANNEL@", "prerelease");
        assert!(!text.contains('@'), "a placeholder is left: {text}");
        HostConfig::parse(&text).unwrap()
    }

    #[test]
    fn fr14_the_packages_configuration_boots_its_image_from_the_store_and_updates_it() {
        let config = package_config("17.0.0-16373615-15", "17", "1637361515");
        // The packaged image is the store's first image: it sits in the store the service
        // writes, and newer images from the list go into the same store.
        assert_eq!(config.image_dir, None);
        assert_eq!(config.images_dir, Some(PathBuf::from(DEFAULT_MACHINE_DIR)));
        let first = config.first_image.as_ref().unwrap();
        assert_eq!(first.version, "17.0.0-16373615-15");
        assert_eq!(first.android_major, 17);
        let update = config.update.as_ref().unwrap();
        assert!(update.list_url.ends_with("/images.json"));
        assert_eq!(update.keys().unwrap().len(), 1);
        assert!(config.image_updates_available());
        let store = dsa_host_core::host_config::updates_config(&config);
        assert_eq!(store.images_dir, Some(Path::new("/var/lib/dsa")));
        // A later package's newer image is taken up over what the store boots.
        assert_eq!(store.bundled_image.map(|i| i.build), Some(1637361515));
        assert_eq!(
            config.kernel,
            Some(PathBuf::from("/usr/lib/dsa/vm/bzImage"))
        );
        assert_eq!(config.vm_name, "dsa-android");
        assert!(config.gapps_project.is_none());
    }

    #[test]
    fn fr2_the_packages_configuration_gives_a_stop_the_time_every_host_gives_it() {
        let config = package_config("17.0.0-16373615-15", "17", "1637361515");
        assert_eq!(config.stop_timeout_secs, default_stop_timeout_secs());
    }

    #[test]
    fn fr14_a_package_without_an_image_downloads_its_first_one() {
        let config = package_config("none", "0", "0");
        assert_eq!(config.first_image.as_ref().unwrap().version, "none");
        assert!(config.image_updates_available());
    }

    #[test]
    fn fr32_google_play_can_be_read_from_a_mirror() {
        let config =
            HostConfig::parse(r#"{ "image_dir": "/a", "gapps_project": "file:///srv/litegapps" }"#)
                .unwrap();
        assert_eq!(
            config.gapps_project.as_deref(),
            Some("file:///srv/litegapps")
        );
    }

    #[test]
    fn nfr9_a_boot_check_can_hand_data_its_host_space() {
        // Without it the Linux host hands /data nothing, as a package has it.
        let none = HostConfig::parse(r#"{ "image_dir": "/a" }"#).unwrap();
        assert!(none.test_data_space.is_none());
        let config = HostConfig::parse(
            r#"{ "image_dir": "/a", "test_data_space": { "volume_bytes": 1099511627776,
                 "room_bytes": 21474836480, "grow_below_bytes": 4294967296,
                 "grow_step_bytes": 8589934592 } }"#,
        )
        .unwrap();
        assert_eq!(
            config.test_data_space.unwrap().bootconfig(),
            "androidboot.dsa.data_space = \"1099511627776 21474836480 4294967296 8589934592\"\n"
        );
    }

    #[test]
    fn nfr9_a_boot_check_can_give_android_a_disk_of_its_own() {
        // Without it the user's own disk, as a package has it.
        let none = HostConfig::parse(r#"{ "image_dir": "/a" }"#).unwrap();
        assert_eq!(none.test_data_disk, None);
        let config =
            HostConfig::parse(r#"{ "image_dir": "/a", "test_data_disk": "/var/tmp/data.img" }"#)
                .unwrap();
        assert_eq!(
            config.test_data_disk.as_deref(),
            Some(Path::new("/var/tmp/data.img"))
        );
    }

    #[test]
    fn fr35_a_test_approver_is_taken_only_from_a_folder_no_one_else_may_write() {
        use std::os::unix::fs::PermissionsExt as _;
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let dir = manifest
            .ancestors()
            .nth(4)
            .unwrap()
            .join(".scratch")
            .join(format!("dsa-test-approver-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let json = |approver: &Path| {
            serde_json::json!({ "image_dir": "/var/lib/dsa/image", "test_root_approver": approver })
                .to_string()
        };
        // None named: the administrator's prompt.
        let none = HostConfig::parse(r#"{ "image_dir": "/var/lib/dsa/image" }"#).unwrap();
        assert!(none.test_root_approver().unwrap().is_none());

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let private = HostConfig::parse(&json(&dir)).unwrap();
        assert_eq!(private.test_root_approver().unwrap().unwrap().dir(), dir);

        // A folder others may write would let them approve root.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let open = HostConfig::parse(&json(&dir)).unwrap();
        assert!(open.test_root_approver().is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let child = dir.join("private");
        std::fs::create_dir(&child).unwrap();
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let replaceable = HostConfig::parse(&json(&child)).unwrap();
        assert!(replaceable.test_root_approver().is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
