//! Android's part of the local API's conformance suite: the fake Android, the service it is
//! served by, and the checks of the requests only Android answers.
//!
//! The shared suite ([`crate::host_api_conformance`]) checks what every guest has, with a fake
//! guest that has no part of its own. Here the fake guest gets Android's part
//! ([`FakeAndroidPart`]), the service gets Android's part of the local API ([`AndroidApi`](crate::android_api::AndroidApi)
//! through [`AndroidService`]), and [`android_api_conformance!`](crate::android_api_conformance)
//! runs the Android checks over a transport, beside the shared suite. Everything the shared
//! suite offers is here too, so a test of the Android host names one place.

use crate::android_settings::{AndroidOptionsOf, AndroidSettings};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_protocol::host_api::types::{self, envelope, ErrorCode, Role};
use dsa_protocol::host_api::{client_connect, decode, local_hello, send};
use dsa_transport::local::LocalListener;
use dsa_transport::{Connection, Connector};

use crate::adb_discovery::AutoConnectState;
use crate::addon_disk::{Addon, AddonDisk, Format};
use crate::android_api::{
    AddonDiskSource, AddonImagePart, AndroidClient, AndroidService, AndroidUser, InstallError,
    SETTINGS_WIRE,
};
use crate::apk::{self, InstallOutcome, InstallPart, InstallStatus, InstalledPackage};
use crate::arm_translation::{GuestArmTranslation, Package};
use crate::gapps::{self, GuestGapps};
use crate::host_api::{
    ClientError, HostApiService, UpdateProgram, UserAndroid, UserAndroids, UserGuest, UserGuests,
};
use crate::host_api_conformance::{connect, facts, WAIT};
use crate::session::SessionState;
use crate::settings::{MemorySettings, Settings, SettingsStore};
use crate::tasks::TaskRequestError;
use crate::terminal::{ShellLink, ShellSpec};
use crate::update::service::CheckTurns;
use dsa_protocol::control::{self, envelope::Body as Said};
use dsx_process::console::TerminalInput;
use dsx_process::shell_client::{ShellReply, ShellStream};

pub use crate::host_api_conformance::*;

/// What only the fake Android has: the calls of Android's own part ([`AndroidUser`]) it
/// remembers, and what it answers to them.
pub struct FakeAndroidPart {
    /// Each word on whether web links open in it, in order.
    pub links_in_android: Mutex<Vec<bool>>,
    /// Each word on developer mode (on, and the adb port), in order.
    pub developer_mode: Mutex<Vec<(bool, u16)>>,
    /// Set to refuse developer mode, as when the port is taken.
    pub refuse_developer_mode: Mutex<Option<String>>,
    /// Each word on adb auto-connect, in order.
    pub adb_auto_connect: Mutex<Vec<bool>>,
    /// Where it says auto-connect stands.
    pub adb_auto_connect_state: Mutex<AutoConnectState>,
    /// Packages it reports as installed beside [`KNOWN_PACKAGE`], with their versions and
    /// signers: Play services as microG or Google sign them.
    pub other_packages: Mutex<Vec<(String, InstalledPackage)>>,
    /// The APKs it installed or refused, by name, with their whole content, in order.
    pub installs: Mutex<Vec<(String, Vec<u8>)>>,
    /// The installs of several files it took, in order: the bundle's name, the parts, the ABI
    /// it was told, and the parts' bytes one after another.
    pub part_installs: Mutex<Vec<PartInstall>>,
    /// When each install began and ended, by name, in order: `+name` and `-name`.
    pub install_steps: Mutex<Vec<String>>,
    /// How long each install takes once its content is in.
    pub install_time: Mutex<Duration>,
    install_turn: Mutex<()>,
    /// The ARM translation image a DSA from before the add-on disk left on its disk, if any.
    pub arm_image: Mutex<Option<Vec<u8>>>,
    /// The Google apps' image a DSA from before the add-on disk left on its disk, if any.
    pub gapps_image: Mutex<Option<Vec<u8>>>,
    /// Whether it runs with the Google apps laid over.
    pub gapps_active: Mutex<bool>,
    /// Whether it runs with an ARM translator, so its ABI list holds arm64-v8a.
    pub translating: Mutex<bool>,
    /// The ABI each install was given, in order; `None` for one left to Android.
    pub install_abis: Mutex<Vec<Option<String>>>,
    /// Each "Run as ARM" change it was asked for: the package, on, and whether its data may go.
    pub run_as_arm: Mutex<Vec<(String, bool, bool)>>,
    /// The shells it opened, in order.
    pub shells_opened: Mutex<Vec<ShellSpec>>,
    /// What its shells were told, in order: `ShellClose` with `hang_up` for one whose connection
    /// ended before the shell did.
    pub shell_messages: Arc<Waited<Vec<Said>>>,
    /// The version `getprop ro.build.version.release` prints in it.
    pub release: Mutex<String>,
    /// What it was told last of the ports at the host's localhost.
    pub localhost_ports: Mutex<dsx_api::guest_ports::Choices>,
    /// Who forgets the choices of the apps it says are uninstalled.
    pub forget_localhost_ports: Mutex<Option<crate::localhost_ports::ForgetPorts>>,
}

impl Default for FakeAndroidPart {
    fn default() -> Self {
        FakeAndroidPart {
            links_in_android: Mutex::new(Vec::new()),
            developer_mode: Mutex::new(Vec::new()),
            refuse_developer_mode: Mutex::new(None),
            adb_auto_connect: Mutex::new(Vec::new()),
            adb_auto_connect_state: Mutex::new(AutoConnectState::Off),
            other_packages: Mutex::new(Vec::new()),
            installs: Mutex::new(Vec::new()),
            part_installs: Mutex::new(Vec::new()),
            install_steps: Mutex::new(Vec::new()),
            install_time: Mutex::new(Duration::ZERO),
            install_turn: Mutex::new(()),
            arm_image: Mutex::new(None),
            gapps_image: Mutex::new(None),
            gapps_active: Mutex::new(false),
            translating: Mutex::new(false),
            install_abis: Mutex::new(Vec::new()),
            run_as_arm: Mutex::new(Vec::new()),
            shells_opened: Mutex::new(Vec::new()),
            shell_messages: Arc::default(),
            release: Mutex::new("17".into()),
            localhost_ports: Mutex::default(),
            forget_localhost_ports: Mutex::new(None),
        }
    }
}

/// An Android that only remembers what it was asked: the fake guest with Android's part.
pub type FakeAndroid = FakeGuest<FakeAndroidPart>;

/// One [`FakeAndroid`] per user, except for the users it refuses.
pub type FakeAndroids = FakeGuests<FakeAndroidPart>;

/// One install of several files the fake Android took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartInstall {
    pub name: String,
    pub parts: Vec<InstallPart>,
    pub abi: Option<String>,
    pub content: Vec<u8>,
}

/// What the fake Android says of an APK: one whose content starts with [`BAD_APK`] is not an APK
/// it can read; any other is installed as [`INSTALLED_PACKAGE`].
pub const BAD_APK: &[u8] = b"not a zip";

/// The certificate [`KNOWN_PACKAGE`] is signed with in the fake Android: the one the APK
/// of `apk_info::fixture::notes_apk` is signed with.
pub const INSTALLED_SIGNER: &[u8] = b"\x30\x03\x02\x01\x07";

/// The package every APK the fake Android installs turns out to be.
pub const INSTALLED_PACKAGE: &str = "com.example.installed";

impl AndroidUser for FakeAndroid {
    /// A shell with a few commands: `false` ends with 1, `getprop` prints the version, and any
    /// other writes back what it is given, says so on standard error where it has no terminal,
    /// and ends with 0 at the end of its input.
    fn open_shell(&self, spec: &ShellSpec) -> Result<ShellLink, String> {
        self.running_or()?;
        self.shells_opened.lock().unwrap().push(spec.clone());
        let (host, mut guest) = dsa_transport::memory::connection_pair();
        let (messages, pty) = (Arc::clone(&self.shell_messages), spec.pty);
        let say = |guest: &mut dyn Connection, body| {
            let _ = guest.send(&dsa_protocol::encode(&control::Envelope {
                body: Some(body),
            }));
        };
        let output = |data, stderr| {
            Said::ShellOutput(control::ShellOutput {
                data,
                stderr,
                ..Default::default()
            })
        };
        let exited = |exit_code| {
            Said::ShellExited(control::ShellExited {
                exit_code,
                ..Default::default()
            })
        };
        let ends_with = match spec.command.first().map(String::as_str) {
            Some("false") => Some(1),
            Some("getprop") => {
                let release = format!("{}\n", self.release.lock().unwrap());
                say(&mut guest, output(release.into_bytes(), false));
                Some(0)
            }
            _ => None,
        };
        std::thread::spawn(move || {
            let mut ended = ends_with.is_some();
            if let Some(code) = ends_with {
                say(&mut guest, exited(code));
            }
            while let Ok(frame) = guest.recv(None) {
                let Some(told) = dsa_protocol::decode(&frame).unwrap().body else {
                    continue;
                };
                messages.change(|all| all.push(told.clone()));
                match told {
                    Said::ShellInput(input) => {
                        say(
                            &mut guest,
                            Said::ShellInputTaken(control::ShellInputTaken {
                                count: input.data.len() as u32,
                                ..Default::default()
                            }),
                        );
                        say(&mut guest, output(input.data, false));
                        if !pty {
                            say(&mut guest, output(b"read".to_vec(), true));
                        }
                    }
                    Said::ShellClose(_) => {
                        say(&mut guest, exited(0));
                        ended = true;
                    }
                    _ => {}
                }
            }
            if !ended {
                messages.change(|all| {
                    all.push(Said::ShellClose(control::ShellClose {
                        hang_up: true,
                        ..Default::default()
                    }))
                });
            }
        });
        Ok(ShellLink::new(0, Box::new(host)))
    }
    fn links_in_android(&self, on: bool) {
        self.links_in_android.lock().unwrap().push(on);
    }
    fn developer_mode(&self, on: bool, port: u16) -> Result<(), String> {
        if let Some(why) = self.refuse_developer_mode.lock().unwrap().clone() {
            return Err(why);
        }
        self.developer_mode.lock().unwrap().push((on, port));
        Ok(())
    }
    fn adb_auto_connect(&self, on: bool) {
        self.adb_auto_connect.lock().unwrap().push(on);
    }
    fn adb_auto_connect_state(&self) -> AutoConnectState {
        *self.adb_auto_connect_state.lock().unwrap()
    }
    fn read_addon_image(
        &self,
        addon: Addon,
        offset: u64,
        length: u32,
    ) -> Result<AddonImagePart, InstallError> {
        if self.state() != SessionState::Active {
            return Err(InstallError::NotRunning("Android is not running".into()));
        }
        let slot = match addon {
            Addon::Gapps => &self.gapps_image,
            Addon::ArmTranslation => &self.arm_image,
            Addon::Widevine => {
                return Err(InstallError::Refused(
                    "no DSA kept the Widevine module on Android's disk".into(),
                ))
            }
        };
        let image = slot.lock().unwrap();
        let Some(image) = image.as_ref() else {
            return Err(InstallError::Refused(format!(
                "{} is not here",
                addon.what()
            )));
        };
        let start = (offset as usize).min(image.len());
        let end = (start + length as usize).min(image.len());
        Ok(AddonImagePart {
            data: image[start..end].to_vec(),
            size: image.len() as u64,
        })
    }
    fn remove_arm_translation(&self) -> Result<GuestArmTranslation, InstallError> {
        *self.arm_image.lock().unwrap() = None;
        self.told();
        Ok(self.arm_translation().unwrap_or_default())
    }
    fn remove_gapps(&self) -> Result<GuestGapps, InstallError> {
        *self.gapps_image.lock().unwrap() = None;
        self.told();
        Ok(self.gapps().unwrap_or_default())
    }
    fn gapps(&self) -> Option<GuestGapps> {
        (self.state() == SessionState::Active).then(|| GuestGapps {
            installed: false,
            left_on_data: self.gapps_image.lock().unwrap().is_some(),
            active: *self.gapps_active.lock().unwrap(),
            sdk: 36,
            abi: "x86_64".into(),
            abilist: "x86_64,arm64-v8a".into(),
            device_id: String::new(),
        })
    }
    fn app_programs(&self) -> Option<std::sync::Arc<dyn crate::app_programs::AppPrograms>> {
        None
    }

    fn set_localhost_ports(&self, choices: dsx_api::guest_ports::Choices) {
        *self.localhost_ports.lock().unwrap() = choices;
    }
    fn forget_localhost_ports_by(&self, forget: crate::localhost_ports::ForgetPorts) {
        *self.forget_localhost_ports.lock().unwrap() = Some(forget);
    }
    fn running_boot(&self) -> Option<u64> {
        self.boot()
    }
    fn arm_translation(&self) -> Option<GuestArmTranslation> {
        let translating = *self.translating.lock().unwrap();
        (self.state() == SessionState::Active).then(|| GuestArmTranslation {
            installed: false,
            left_on_data: self.arm_image.lock().unwrap().is_some(),
            active: translating,
            abilist: if translating {
                "x86_64,arm64-v8a".into()
            } else {
                "x86_64".into()
            },
        })
    }
    fn install_parts(
        &self,
        name: &str,
        parts: &[InstallPart],
        abi: Option<&str>,
        content: &mut dyn std::io::Read,
    ) -> Result<InstallOutcome, InstallError> {
        let _turn = self.install_turn.lock().unwrap();
        if !matches!(
            self.state(),
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) {
            return Err(InstallError::NotRunning(format!(
                "Android is {}, not running",
                self.state()
            )));
        }
        let size: u64 = parts.iter().map(|part| part.size).sum();
        let mut bytes = vec![0u8; size as usize];
        content
            .read_exact(&mut bytes)
            .map_err(|e| InstallError::Refused(format!("the files did not arrive whole: {e}")))?;
        self.part_installs.lock().unwrap().push(PartInstall {
            name: name.to_string(),
            parts: parts.to_vec(),
            abi: abi.map(str::to_string),
            content: bytes,
        });
        Ok(InstallOutcome {
            status: InstallStatus::Installed,
            package_name: Some(INSTALLED_PACKAGE.into()),
            message: String::new(),
        })
    }
    fn install_apk_for(
        &self,
        name: &str,
        size: u64,
        abi: Option<&str>,
        content: &mut dyn std::io::Read,
    ) -> Result<InstallOutcome, InstallError> {
        self.install_abis
            .lock()
            .unwrap()
            .push(abi.map(str::to_string));
        self.install_apk(name, size, content)
    }
    fn set_run_as_arm(
        &self,
        package: &str,
        on: bool,
        erase_data: bool,
    ) -> Result<crate::native_abi::RunAsArmOutcome, TaskRequestError> {
        use crate::native_abi::{RunAsArmOutcome, RunAsArmStatus};
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        self.run_as_arm
            .lock()
            .unwrap()
            .push((package.to_string(), on, erase_data));
        let status = if package != KNOWN_PACKAGE {
            RunAsArmStatus::NotInstalled
        } else if on && !*self.translating.lock().unwrap() {
            RunAsArmStatus::TranslationOff
        } else if on && !erase_data {
            // The fake keeps no data across an ABI change, so it asks first.
            RunAsArmStatus::DataWouldBeErased
        } else {
            RunAsArmStatus::Done
        };
        Ok(RunAsArmOutcome {
            package_name: package.to_string(),
            on: on && status == RunAsArmStatus::Done,
            status,
            message: String::new(),
        })
    }
    fn install_apk(
        &self,
        name: &str,
        size: u64,
        content: &mut dyn std::io::Read,
    ) -> Result<InstallOutcome, InstallError> {
        // One at a time, as a session installs.
        let _turn = self.install_turn.lock().unwrap();
        if !matches!(
            self.state(),
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) {
            return Err(InstallError::NotRunning(format!(
                "Android is {}, not running",
                self.state()
            )));
        }
        self.install_steps.lock().unwrap().push(format!("+{name}"));
        let mut apk = vec![0u8; size as usize];
        let read = content.read_exact(&mut apk);
        thread::sleep(*self.install_time.lock().unwrap());
        self.install_steps.lock().unwrap().push(format!("-{name}"));
        read.map_err(|e| InstallError::Refused(format!("the APK did not arrive whole: {e}")))?;
        self.installs
            .lock()
            .unwrap()
            .push((name.to_string(), apk.clone()));
        Ok(if apk.starts_with(BAD_APK) {
            InstallOutcome {
                status: InstallStatus::InvalidApk,
                package_name: None,
                message: "INSTALL_PARSE_FAILED_NOT_APK: not a zip".into(),
            }
        } else {
            InstallOutcome {
                status: InstallStatus::Installed,
                package_name: Some(INSTALLED_PACKAGE.into()),
                message: String::new(),
            }
        })
    }
    fn package_state(&self, package: &str) -> Result<Option<InstalledPackage>, TaskRequestError> {
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        if let Some((_, other)) = self
            .other_packages
            .lock()
            .unwrap()
            .iter()
            .find(|(name, _)| name == package)
        {
            return Ok(Some(other.clone()));
        }
        use sha2::Digest;
        Ok((package == KNOWN_PACKAGE).then(|| InstalledPackage {
            version_code: INSTALLED_VERSION,
            version_name: "4.1".into(),
            signer_sha256: vec![sha2::Sha256::digest(INSTALLED_SIGNER).to_vec()],
        }))
    }
}

/// A service running on its own thread, stopped and joined on drop, with Android's part of the
/// local API ([`AndroidApi`](crate::android_api::AndroidApi)) and the fake Android's part plugged in.
pub struct RunningService {
    /// The shared suite's running service, which stops and joins it when dropped.
    _running: crate::host_api_conformance::RunningService,
}

impl RunningService {
    pub fn start(
        listener: Box<dyn LocalListener>,
        androids: Arc<dyn UserGuests<dyn UserAndroid>>,
    ) -> Self {
        Self::start_service(
            listener,
            HostApiService::new(androids, "test service").with_android_part::<FakeAndroid>(),
        )
    }

    /// A service that answers `dsa update` with `program`.
    pub fn start_updating(
        listener: Box<dyn LocalListener>,
        androids: Arc<dyn UserGuests<dyn UserAndroid>>,
        program: Arc<dyn UpdateProgram>,
    ) -> Self {
        let service = HostApiService::new(androids, "test service")
            .with_android_part::<FakeAndroid>()
            .with_program_updates(program);
        Self::start_service(listener, service)
    }

    /// Serves `service`, configured as the test needs.
    pub fn start_service(listener: Box<dyn LocalListener>, service: HostApiService) -> Self {
        RunningService {
            _running: crate::host_api_conformance::RunningService::start_service(listener, service),
        }
    }
}

/// An APK of a few local API pieces, so it crosses in more than one.
fn sample_apk() -> Vec<u8> {
    (0..apk::LOCAL_CHUNK_BYTES * 2 + 12_345)
        .map(|i| (i % 251) as u8)
        .collect()
}

fn shell_spec(command: &[&str], pty: bool) -> ShellSpec {
    ShellSpec {
        command: command.iter().map(|word| word.to_string()).collect(),
        rows: 24,
        cols: 80,
        pty,
    }
}

/// `dsa shell` end to end: the shell opens in the caller's Android (a stopped one is started
/// first), what is typed reaches it and its output comes back, a resize reaches the guest's
/// side, and closing the terminal hangs it up.
pub fn shell_carries_input_output_and_size(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut shell = ShellStream::new(
        connect(&mut *connector)
            .open_shell(&shell_spec(&[], true))
            .expect("opening a shell"),
    );
    let android = androids.of(&user).unwrap();
    assert_eq!(
        android.state(),
        SessionState::Active,
        "it was started for the shell"
    );
    assert_eq!(
        *android.shells_opened.lock().unwrap(),
        [shell_spec(&[], true)]
    );
    let input = shell.input().expect("a handle for the terminal's input");
    // Ctrl+C is a byte like any other: the guest's terminal makes it a signal.
    input.write(b"ls\r\x03").unwrap();
    assert_eq!(
        shell.reply().unwrap(),
        ShellReply::Output {
            data: b"ls\r\x03".to_vec(),
            stderr: false
        }
    );
    input.resize(50, 132).unwrap();
    let told = |wanted: Said| {
        android
            .shell_messages
            .wait_for(WAIT, |all| all.contains(&wanted).then_some(()))
            .unwrap_or_else(|| panic!("the guest's side never heard {wanted:?}"))
    };
    told(Said::ShellResize(control::ShellResize {
        rows: 50,
        cols: 132,
        ..Default::default()
    }));
    drop(input);
    drop(shell);
    told(Said::ShellClose(control::ShellClose {
        hang_up: true,
        ..Default::default()
    }));
}

/// A shell that is asked for in a folder does not open somewhere else without a word: the answer
/// says why, and Android is not started for it. An empty folder is none.
pub fn shell_in_a_folder_is_refused(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut ask = |folder: &str, folder_or_home| {
        let mut connection = connector.connect(WAIT).unwrap();
        client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
        let request = types::Request {
            id: 7,
            body: Some(types::request::Body::OpenShell(types::OpenShell {
                command: vec!["pwd".into()],
                folder: folder.into(),
                folder_or_home,
                ..types::OpenShell::default()
            })),
        };
        send(&mut *connection, envelope::Body::Request(request)).unwrap();
        match decode(&connection.recv(Some(WAIT)).expect("an answer")) {
            Ok(types::Envelope {
                body: Some(envelope::Body::Response(response)),
            }) => response.body,
            other => panic!("expected an answer, got {other:?}"),
        }
    };
    let opened = || {
        let android = androids.of(&user)?;
        let count = android.shells_opened.lock().unwrap().len();
        Some((android.state(), count))
    };
    for folder_or_home in [false, true] {
        let Some(types::response::Body::Error(error)) = ask("/sdcard", folder_or_home) else {
            panic!("the folder was passed over");
        };
        assert_eq!(error.code, ErrorCode::UnknownRequest as i32);
        assert!(error.detail.contains("/sdcard"), "{}", error.detail);
        let untouched = opened().is_none_or(|now| now == (SessionState::Stopped, 0));
        assert!(untouched, "{:?}", opened());
    }
    assert!(matches!(
        ask("", false),
        Some(types::response::Body::Done(_))
    ));
    assert_eq!(opened(), Some((SessionState::Active, 1)));
}

/// A command's exit code is the shell's own (`false` gives 1), and without a terminal its
/// standard error stays apart and the end of the input reaches it, as a pipeline needs.
pub fn shell_gives_the_exit_code(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut failing = ShellStream::new(
        connect(&mut *connector)
            .open_shell(&shell_spec(&["false"], false))
            .unwrap(),
    );
    assert_eq!(
        failing.reply().unwrap(),
        ShellReply::Exited {
            code: 1,
            error: None
        }
    );
    let mut cat = ShellStream::new(
        connect(&mut *connector)
            .open_shell(&shell_spec(&["cat"], false))
            .unwrap(),
    );
    let input = cat.input().unwrap();
    input.write(b"\x00\xff\r\n").unwrap();
    input.end().unwrap();
    assert_eq!(
        cat.reply().unwrap(),
        ShellReply::Output {
            data: b"\x00\xff\r\n".to_vec(),
            stderr: false
        }
    );
    assert_eq!(
        cat.reply().unwrap(),
        ShellReply::Output {
            data: b"read".to_vec(),
            stderr: true
        }
    );
    assert_eq!(
        cat.reply().unwrap(),
        ShellReply::Exited {
            code: 0,
            error: None
        }
    );
    // A shell that ended is not hung up as well.
    let android = androids.of(&user).unwrap();
    assert!(!android
        .shell_messages
        .lock()
        .iter()
        .any(|message| matches!(message, Said::ShellClose(close) if close.hang_up)));
}

pub fn apk_is_installed(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let content = sample_apk();
    let outcome = connect(&mut *connector)
        .install_apk("notes.apk", content.len() as u64, &mut &content[..])
        .expect("installing");
    assert_eq!(outcome.status, InstallStatus::Installed);
    assert_eq!(outcome.package_name.as_deref(), Some(INSTALLED_PACKAGE));
    let android = androids.of(&user).unwrap();
    let installs = android.installs.lock().unwrap();
    assert_eq!(installs.len(), 1);
    assert_eq!(installs[0].0, "notes.apk");
    assert!(installs[0].1 == content, "the APK arrived changed");
}

pub fn install_abi_follows_the_libraries(make: MakeLocal<'_>) {
    use crate::native_abi::NativeLibraries;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let content = sample_apk();
    let mut partial = NativeLibraries::new();
    partial.add("x86_64", "libmain.so");
    partial.add("arm64-v8a", "libmain.so");
    partial.add("arm64-v8a", "libunity.so");
    let mut whole = NativeLibraries::new();
    whole.add("x86_64", "libmain.so");
    whole.add("arm64-v8a", "libmain.so");
    let install = |connector: &mut dyn Connector, libraries: &NativeLibraries| {
        let outcome = connect(connector)
            .install_apk_with_libraries(
                "game.apk",
                content.len() as u64,
                libraries,
                &mut &content[..],
            )
            .expect("installing");
        assert_eq!(outcome.status, InstallStatus::Installed);
    };
    // Without a translator the partial x86_64 code is all there is.
    install(&mut *connector, &partial);
    let android = androids.of(&user).unwrap();
    *android.translating.lock().unwrap() = true;
    install(&mut *connector, &partial);
    install(&mut *connector, &whole);
    install(&mut *connector, &NativeLibraries::new());
    assert_eq!(
        *android.install_abis.lock().unwrap(),
        vec![
            Some("x86_64".to_string()),
            Some("arm64-v8a".to_string()),
            Some("x86_64".to_string()),
            None,
        ]
    );
}

pub fn arm64_only_install_needs_translation(make: MakeLocal<'_>) {
    use crate::native_abi::NativeLibraries;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let content = sample_apk();
    let mut arm = NativeLibraries::new();
    arm.add("arm64-v8a", "libmain.so");
    // Without a translator it is refused with the reason, before anything is sent: the reader
    // fails the test if it is read.
    let mut never = Unread;
    match connect(&mut *connector).install_apk_with_libraries(
        "game.apk",
        content.len() as u64,
        &arm,
        &mut never,
    ) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::InstallRefused, "{detail}");
            assert!(detail.contains("ARM translation is not on"), "{detail}");
            assert!(detail.contains("Turn it on under ARM apps"), "{detail}");
        }
        other => panic!("expected an arm64-only APK to be refused, got {other:?}"),
    }
    let android = androids.of(&user).unwrap();
    assert!(android.install_abis.lock().unwrap().is_empty());
    assert!(android.installs.lock().unwrap().is_empty());
    // With one it is installed as arm64-v8a.
    *android.translating.lock().unwrap() = true;
    let outcome = connect(&mut *connector)
        .install_apk_with_libraries("game.apk", content.len() as u64, &arm, &mut &content[..])
        .expect("installing");
    assert_eq!(outcome.status, InstallStatus::Installed);
    assert_eq!(
        *android.install_abis.lock().unwrap(),
        vec![Some("arm64-v8a".to_string())]
    );
}

pub fn run_as_arm_reaches_the_caller(make: MakeLocal<'_>) {
    use crate::native_abi::RunAsArmStatus;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let android = androids.of(&user).unwrap();
    let off = connect(&mut *connector)
        .set_run_as_arm(KNOWN_PACKAGE, true, false)
        .expect("an answer");
    assert_eq!(off.status, RunAsArmStatus::TranslationOff);
    *android.translating.lock().unwrap() = true;
    let asks = connect(&mut *connector)
        .set_run_as_arm(KNOWN_PACKAGE, true, false)
        .expect("an answer");
    assert_eq!(asks.status, RunAsArmStatus::DataWouldBeErased);
    assert!(!asks.on);
    let done = connect(&mut *connector)
        .set_run_as_arm(KNOWN_PACKAGE, true, true)
        .expect("an answer");
    assert_eq!(done.status, RunAsArmStatus::Done);
    assert!(done.on);
    let missing = connect(&mut *connector)
        .set_run_as_arm("com.example.missing", true, true)
        .expect("an answer");
    assert_eq!(missing.status, RunAsArmStatus::NotInstalled);
    assert_eq!(
        android.run_as_arm.lock().unwrap().last(),
        Some(&("com.example.missing".to_string(), true, true))
    );
    // A name that is no package never reaches Android.
    let before = android.run_as_arm.lock().unwrap().len();
    assert!(connect(&mut *connector)
        .set_run_as_arm("not a package", true, false)
        .is_err());
    assert_eq!(android.run_as_arm.lock().unwrap().len(), before);
}

pub fn split_app_is_installed(make: MakeLocal<'_>) {
    use crate::native_abi::NativeLibraries;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let base = sample_apk();
    let parts = vec![
        InstallPart {
            name: "base.apk".into(),
            size: base.len() as u64,
            obb: false,
        },
        InstallPart {
            name: "split_config.x86_64.apk".into(),
            size: 3,
            obb: false,
        },
        InstallPart {
            name: "main.42.com.example.notes.obb".into(),
            size: 5,
            obb: true,
        },
    ];
    let content = [&base[..], b"abi", b"games"].concat();
    let mut libraries = NativeLibraries::new();
    libraries.add("x86_64", "libnotes.so");
    let outcome = connect(&mut *connector)
        .install_parts("notes.xapk", &parts, &libraries, &mut &content[..])
        .expect("installing");
    assert!(outcome.installed(), "{outcome:?}");
    let android = androids.of(&user).unwrap();
    let installs = android.part_installs.lock().unwrap();
    assert_eq!(installs.len(), 1);
    assert_eq!(installs[0].name, "notes.xapk");
    assert_eq!(installs[0].parts, parts);
    assert_eq!(installs[0].abi.as_deref(), Some("x86_64"));
    assert!(installs[0].content == content, "the files arrived changed");
    assert!(android.installs.lock().unwrap().is_empty());
}

pub fn wrong_parts_are_refused_before_they_are_sent(make: MakeLocal<'_>) {
    use crate::native_abi::NativeLibraries;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let part = |name: &str, size: u64, obb: bool| InstallPart {
        name: name.into(),
        size,
        obb,
    };
    for parts in [
        vec![part("main.1.com.example.notes.obb", 3, true)],
        vec![part("base.apk", 3, false), part("base.apk", 3, false)],
        vec![part("base.txt", 3, false)],
    ] {
        let mut never = Unread;
        let none = NativeLibraries::new();
        match connect(&mut *connector).install_parts("notes.xapk", &parts, &none, &mut never) {
            Err(ClientError::Service { code, detail }) => {
                assert_eq!(code, ErrorCode::InstallRefused, "{detail}");
            }
            other => panic!("expected {parts:?} to be refused, got {other:?}"),
        }
    }
    // A client whose parts add up to another size than it announces is refused as well.
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    let request = types::Request {
        id: 8,
        body: Some(types::request::Body::InstallApk(types::InstallApk {
            name: "notes.xapk".into(),
            size: 10,
            native_libraries: Vec::new(),
            parts: vec![part("base.apk", 3, false).to_wire()],
        })),
    };
    send(&mut *connection, envelope::Body::Request(request)).unwrap();
    let response = match decode(&connection.recv(Some(WAIT)).expect("an answer")) {
        Ok(types::Envelope {
            body: Some(envelope::Body::Response(response)),
        }) => response,
        other => panic!("expected an answer, got {other:?}"),
    };
    assert_eq!(response.id, 8);
    match response.body {
        Some(types::response::Body::Error(error)) => {
            let detail = &error.detail;
            assert!(detail.contains("add up to 3 bytes"), "{detail}");
        }
        other => panic!("expected the install to be refused, got {other:?}"),
    }
    let android = androids.of(&user).unwrap();
    assert!(android.part_installs.lock().unwrap().is_empty());
}

pub fn refused_apk_has_its_reason(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids);
    connect(&mut *connector).start().unwrap();
    let mut content = BAD_APK.to_vec();
    content.extend_from_slice(&[0; 100]);
    let outcome = connect(&mut *connector)
        .install_apk("broken.apk", content.len() as u64, &mut &content[..])
        .expect("a refusal is an outcome");
    assert_eq!(outcome.status, InstallStatus::InvalidApk);
    assert!(
        outcome.message.contains("INSTALL_PARSE_FAILED_NOT_APK"),
        "{outcome:?}"
    );
    // The service goes on.
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Active
    );
}

pub fn wrong_file_is_refused_before_it_is_sent(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    for (name, size) in [
        ("notes.zip", 10),
        ("notes.apk", apk::MAX_APK_BYTES + 1),
        ("notes.apk", 0),
    ] {
        // Nothing may be read: the reader fails the test if it is.
        let mut never = Unread;
        match connect(&mut *connector).install_apk(name, size, &mut never) {
            Err(ClientError::Service { code, detail }) => {
                assert_eq!(code, ErrorCode::InstallRefused, "{detail}");
            }
            other => panic!("expected {name} of {size} bytes to be refused, got {other:?}"),
        }
    }
    assert!(androids
        .of(&user)
        .unwrap()
        .installs
        .lock()
        .unwrap()
        .is_empty());
}

/// An APK over 2 GiB, which `adb install` takes, passes the service's size check: it is not
/// refused for its size, so a stopped Android is what the install is answered with. Nothing is
/// read, so no 2 GiB of data is made.
pub fn an_apk_over_2_gib_is_not_refused_for_its_size(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let size = 2546 * 1024 * 1024;
    let mut never = Unread;
    match connect(&mut *connector).install_apk("game.apk", size, &mut never) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::NotRunning, "{detail}");
        }
        other => panic!("expected the size to pass and Android to be stopped, got {other:?}"),
    }
}

/// A reader that must never be read.
struct Unread;

impl std::io::Read for Unread {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        panic!("the APK was read although the service refused it");
    }
}

pub fn install_needs_a_running_android(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(FakeAndroids::default()));
    let content = sample_apk();
    match connect(&mut *connector).install_apk("notes.apk", content.len() as u64, &mut &content[..])
    {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::NotRunning),
        other => panic!("expected the install to need a running Android, got {other:?}"),
    }
}

pub fn installs_run_one_at_a_time(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let android = androids.of(&user).unwrap();
    *android.install_time.lock().unwrap() = Duration::from_millis(300);
    let first = connect(&mut *connector);
    let second = connect(&mut *connector);
    let one = thread::spawn(move || first.install_apk("one.apk", 3, &mut &b"one"[..]));
    let two = thread::spawn(move || second.install_apk("two.apk", 3, &mut &b"two"[..]));
    for install in [one, two] {
        let outcome = install.join().unwrap().expect("both are installed");
        assert_eq!(outcome.status, InstallStatus::Installed);
    }
    let steps = android.install_steps.lock().unwrap().clone();
    assert_eq!(steps.len(), 4, "{steps:?}");
    // Each install ends before the next begins, whichever came first.
    assert_eq!(steps[0][1..], steps[1][1..], "{steps:?}");
    assert!(
        steps[0].starts_with('+') && steps[1].starts_with('-'),
        "{steps:?}"
    );
    assert_eq!(steps[2][1..], steps[3][1..], "{steps:?}");
}

pub fn malformed_install_is_refused(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    let request = types::Request {
        id: 7,
        body: Some(types::request::Body::InstallApk(types::InstallApk {
            name: "notes.apk".into(),
            size: 1000,
            native_libraries: Vec::new(),
            parts: Vec::new(),
        })),
    };
    send(&mut *connection, envelope::Body::Request(request)).unwrap();
    let answer = |connection: &mut dyn dsa_transport::Connection| match decode(
        &connection.recv(Some(WAIT)).expect("an answer"),
    ) {
        Ok(types::Envelope {
            body: Some(envelope::Body::Response(response)),
        }) => response,
        other => panic!("expected an answer, got {other:?}"),
    };
    assert!(matches!(
        answer(&mut *connection).body,
        Some(types::response::Body::Done(_))
    ));
    // Half the APK, then something that is not a piece of it.
    send(
        &mut *connection,
        envelope::Body::ApkChunk(types::ApkChunk { data: vec![1; 500] }),
    )
    .unwrap();
    send(
        &mut *connection,
        envelope::Body::ClipboardText(types::ClipboardText {
            text: "not an APK".into(),
        }),
    )
    .unwrap();
    let response = answer(&mut *connection);
    assert_eq!(response.id, 7);
    match response.body {
        Some(types::response::Body::Error(error)) => {
            assert_eq!(
                error.code,
                ErrorCode::InstallRefused as i32,
                "{}",
                error.detail
            );
        }
        other => panic!("expected the install to be refused, got {other:?}"),
    }
    assert!(androids
        .of(&user)
        .unwrap()
        .installs
        .lock()
        .unwrap()
        .is_empty());
    // The service and the next install go on.
    let content = sample_apk();
    let outcome = connect(&mut *connector)
        .install_apk("notes.apk", content.len() as u64, &mut &content[..])
        .unwrap();
    assert!(outcome.installed());
}

pub fn developer_mode_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let fresh = client.settings(&SETTINGS_WIRE).unwrap().settings.android();
    assert!(!fresh.developer_mode, "off by default");
    assert_eq!(fresh.adb_port, 58526);
    let on = client
        .set_settings(
            &Settings::default().with_android(|android| android.developer_mode = true),
            &SETTINGS_WIRE,
        )
        .expect("turning developer mode on");
    assert!(on.settings.android().developer_mode);
    assert!(store.get(&user).unwrap().android().developer_mode);
    client
        .set_settings(
            &Settings::default().with_android(|android| {
                android.developer_mode = true;
                android.adb_port = 5037;
            }),
            &SETTINGS_WIRE,
        )
        .unwrap();
    client
        .set_settings(&Settings::default(), &SETTINGS_WIRE)
        .unwrap();
    assert_eq!(
        *androids.of(&user).unwrap().developer_mode.lock().unwrap(),
        vec![(true, 58526), (true, 5037), (false, 58526)]
    );
}

pub fn link_setting_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    assert!(
        !client
            .android_settings()
            .unwrap()
            .settings
            .android()
            .links_in_android,
        "links open on the host by default"
    );
    let changed = client
        .set_android_settings(
            &Settings::default().with_android(|android| android.links_in_android = true),
        )
        .expect("letting links open in Android");
    assert!(changed.settings.android().links_in_android);
    assert!(store.get(&user).unwrap().android().links_in_android);
    client.set_android_settings(&Settings::default()).unwrap();
    assert_eq!(
        *androids.of(&user).unwrap().links_in_android.lock().unwrap(),
        vec![true, false]
    );
}

pub fn whole_settings_answer_is_kept(make: MakeLocal<'_>) {
    use crate::app_windows::{FullScreenDefaults, FullScreenPlace};
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    // Every setting away from its default, Android's own among them.
    let chosen = Settings {
        render_gpu: "integrated".into(),
        freeze: true,
        memory_limit_mb: 6144,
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
            fullscreen: FullScreenPlace::Window,
            immersive: FullScreenPlace::Screen,
            top_edge_reveal: true,
        },
        vulkan_driver: "dozen".into(),
        ..Settings::default()
    }
    .with_android(|android| {
        android.links_in_android = true;
        android.developer_mode = true;
        android.adb_port = 5037;
        android.adb_auto_connect = false;
        android.arm_translation = false;
        android.cellular = false;
        android.root_elevation = true;
    });
    store.set(&user, &chosen).unwrap();
    let androids = Arc::new(FakeAndroids::default());
    let service = HostApiService::new(androids, "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store, facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    // The message as the service answered before Android's settings moved to Android's side,
    // field by field.
    let expected = types::Settings {
        render_gpu: "integrated".into(),
        freeze: true,
        program_updates: false,
        image_updates: false,
        program_updates_available: true,
        image_updates_available: false,
        version: "0.0.9".into(),
        log_dir: "C:\\ProgramData\\DSA\\logs".into(),
        links_in_android: true,
        clipboard: false,
        android_version: "16.0.0-15581820-7".into(),
        input_trace: true,
        resize_trace: true,
        memory_limit_mb: 6144,
        developer_mode: true,
        adb_port: 5037,
        adb_auto_connect: false,
        adb_auto_connect_state: "off".into(),
        arm_translation: false,
        cellular: false,
        stop_without_asking: true,
        file_sharing: false,
        shared_folders: vec!["Pictures".into()],
        network: None,
        prerelease_updates: true,
        update_channel_available: true,
        touch_gestures_off: false,
        touch_gestures_state: String::new(),
        touch_gestures_problem: String::new(),
        root_elevation: true,
        adb_shell_root: "ask".into(),
        root_approval: "admin".into(),
        root_approver_unrecorded: false,
        image_auto_restart: false,
        start_at_sign_in: false,
        host_certificates: false,
        imported_certificates: Vec::new(),
        shared_folder_states: Vec::new(),
        app_fullscreen: types::FullScreenPlace::Window.into(),
        app_immersive: types::FullScreenPlace::Screen.into(),
        vulkan_driver: "dozen".into(),
        graphics_state: String::new(),
        graphics_detail: String::new(),
        app_top_edge_reveal: true,
        install_policy: "open".into(),
        install_allowlist: Vec::new(),
        managed: Vec::new(),
        alternative_stores_allowed: true,
        google_play_allowed: true,
    };
    assert_eq!(client.settings_wire().unwrap(), expected);
    // A client that changes a setting every guest has sends Android's back as it read them,
    // and the answer is the same message with that one change.
    let mut read = client.settings(&SETTINGS_WIRE).unwrap().settings;
    assert_eq!(read, chosen);
    read.freeze = false;
    let changed = client.set_settings_wire(&read, &SETTINGS_WIRE).unwrap();
    assert_eq!(
        changed,
        types::Settings {
            freeze: false,
            ..expected
        }
    );
}

pub fn adb_auto_connect_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let fresh = client.android_settings().unwrap();
    assert!(fresh.settings.android().adb_auto_connect, "on by default");
    assert_eq!(fresh.adb_auto_connect_state, AutoConnectState::Off);
    *androids
        .of(&user)
        .unwrap()
        .adb_auto_connect_state
        .lock()
        .unwrap() = AutoConnectState::Attached;
    assert_eq!(
        client.android_settings().unwrap().adb_auto_connect_state,
        AutoConnectState::Attached
    );
    let off = client
        .set_android_settings(&Settings::default().with_android(|android| {
            android.developer_mode = true;
            android.adb_auto_connect = false;
        }))
        .expect("turning auto-connect off");
    assert!(!off.settings.android().adb_auto_connect);
    assert_eq!(off.adb_auto_connect_state, AutoConnectState::Attached);
    assert!(!store.get(&user).unwrap().android().adb_auto_connect);
    assert_eq!(
        *androids.of(&user).unwrap().adb_auto_connect.lock().unwrap(),
        vec![false]
    );
}

fn arm_package() -> Package {
    Package {
        name: "Translator".into(),
        version: "1.0".into(),
        library: "libtranslator.so".into(),
        abis: vec!["arm64-v8a".into()],
        license: "Apache-2.0".into(),
    }
}

/// Each user's add-on disk, a raw disk in `dir`, which is emptied first.
fn addon_disks(dir: std::path::PathBuf) -> AddonDiskSource {
    let _ = std::fs::remove_dir_all(&dir);
    Arc::new(move |user: &str| {
        let stem = crate::settings::user_file_stem(user)?;
        Ok(AddonDisk::new(
            dir.join(format!("{stem}-addons.img")),
            Format::Raw,
        ))
    })
}

/// A folder for the add-on disks of the test `name`, in the system's temporary folder.
fn addon_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "dsa-conformance-addons-{name}-{}",
        std::process::id()
    ))
}

/// An erofs image of about `size` bytes, as an add-on's image is.
fn erofs_image(size: usize) -> Vec<u8> {
    let mut tree = crate::erofs::Builder::new();
    let data: Vec<u8> = (0..size as u32).map(|i| (i % 251) as u8).collect();
    tree.file("system/lib64/libtranslator.so", 0o644, data)
        .unwrap();
    let mut image = Vec::new();
    tree.write(&mut image).unwrap();
    image
}

pub fn arm_translation_reaches_the_caller(make: MakeLocal<'_>) {
    use sha2::Digest;
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let disks = addon_disks(addon_dir("arm"));
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts())
        .with_addon_disks(disks.clone());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let none = client
        .arm_translation()
        .expect("asking where translation stands");
    assert_eq!(none.package, None);
    assert!(none.enabled, "on by default");
    assert!(!none.restart_needed);

    client.start().unwrap();
    let image = erofs_image(300_000);
    let installed = connect(&mut *connector)
        .install_arm_translation(
            &arm_package(),
            image.len() as u64,
            &sha2::Sha256::digest(&image),
            &mut image.as_slice(),
        )
        .expect("installing the package");
    assert_eq!(installed.package, Some(arm_package()));
    let guest = installed
        .guest
        .clone()
        .expect("the running Android answered");
    assert!(guest.installed, "on the add-on disk");
    assert!(!guest.active, "a package is used from the next start");
    assert!(installed.restart_needed);
    // The image is on the caller's add-on disk, and nothing goes to Android's own disk.
    let disk = disks(&user).unwrap();
    assert_eq!(disk.image(Addon::ArmTranslation), Some(image.clone()));
    let android = androids.of(&user).unwrap();
    assert!(android.arm_image.lock().unwrap().is_none());
    assert_eq!(store.arm_translation(&user).unwrap(), Some(arm_package()));

    let removed = client
        .remove_arm_translation()
        .expect("removing the package");
    assert_eq!(removed.package, None);
    assert!(!removed.restart_needed);
    assert!(!disk.holds(Addon::ArmTranslation));
    assert_eq!(store.arm_translation(&user).unwrap(), None);
}

fn widevine_package(apex: &[u8]) -> crate::widevine::WidevinePackage {
    crate::widevine::WidevinePackage {
        apex: format!("{}.apex", crate::widevine::MODULE),
        version: "BE2A.250530.026.F3 (API 36, r7)".into(),
        android_major: 16,
        abi: crate::widevine::guest_abi().into(),
        source: "https://dl.google.com/android/repository/sys-img/google_apis/x86_64-36_r07.zip"
            .into(),
        size: apex.len() as u64,
        sha256: crate::widevine::sha256_hex(apex),
        license: "android-sdk-license".into(),
    }
}

pub fn widevine_reaches_the_caller(make: MakeLocal<'_>) {
    use crate::widevine::fixture::apex;
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let disks = addon_disks(addon_dir("widevine"));
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts())
        .with_addon_disks(disks.clone());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let none = client.widevine().expect("asking where Widevine stands");
    assert_eq!(none.package, None);
    assert!(!none.on_disk && !none.restart_needed);

    // Android need not run.
    let module = apex(crate::widevine::MODULE, crate::widevine::guest_abi());
    let package = widevine_package(&module);
    let installed = connect(&mut *connector)
        .install_widevine(&package, &mut module.as_slice())
        .expect("installing Widevine");
    assert_eq!(installed.package, Some(package.clone()));
    assert!(installed.on_disk);
    assert!(!installed.running && !installed.restart_needed);
    // The APEX is on the caller's add-on disk, unchanged, as the one file of its image.
    let disk = disks(&user).unwrap();
    let image = disk
        .image(Addon::Widevine)
        .expect("the image is on the disk");
    let files = crate::erofs::read::files(&image);
    assert_eq!(files.len(), 1);
    assert_eq!(files[&package.apex], module);
    assert_eq!(store.widevine(&user).unwrap(), Some(package.clone()));
    let next = disk.prepare_for_boot();
    assert!(next.contains(&Addon::Widevine));
    assert!(crate::widevine::bootconfig_for(&*store, &user, &next)
        .starts_with(crate::widevine::BOOTCONFIG_ON));

    client.start().unwrap();
    let running = client.widevine().expect("asking again");
    assert!(running.running && running.active && !running.restart_needed);

    let removed = client.remove_widevine().expect("removing Widevine");
    assert_eq!(removed.package, None);
    assert!(!removed.on_disk);
    assert!(
        removed.active,
        "the running Android keeps what it started with"
    );
    assert!(removed.restart_needed);
    assert!(!disk.holds(Addon::Widevine));
    assert_eq!(store.widevine(&user).unwrap(), None);
    assert_eq!(
        crate::widevine::bootconfig_for(&*store, &user, &[]),
        crate::widevine::BOOTCONFIG_OFF
    );
}

pub fn unusable_widevine_is_refused(make: MakeLocal<'_>) {
    use crate::widevine::fixture::apex;
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let disks = addon_disks(addon_dir("widevine-refused"));
    let service = HostApiService::new(androids, "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts())
        .with_addon_disks(disks.clone());
    let _service = RunningService::start_service(listener, service);
    let abi = crate::widevine::guest_abi();
    let other_abi = if abi == "x86_64" {
        "arm64-v8a"
    } else {
        "x86_64"
    };
    let other_module = apex("com.android.other", abi);
    let foreign = apex(crate::widevine::MODULE, other_abi);
    let good = apex(crate::widevine::MODULE, abi);
    let cases: Vec<(crate::widevine::WidevinePackage, Vec<u8>)> = vec![
        // Described for another processor: refused before anything is sent.
        (
            crate::widevine::WidevinePackage {
                abi: other_abi.into(),
                ..widevine_package(&foreign)
            },
            foreign.clone(),
        ),
        // Described for this one, but built for another.
        (widevine_package(&foreign), foreign),
        // Another module.
        (widevine_package(&other_module), other_module),
        // Not what was described.
        (
            crate::widevine::WidevinePackage {
                sha256: "1".repeat(64),
                ..widevine_package(&good)
            },
            good,
        ),
    ];
    for (package, data) in cases {
        let refused = connect(&mut *connector).install_widevine(&package, &mut data.as_slice());
        assert!(
            matches!(
                refused,
                Err(ClientError::Service {
                    code: ErrorCode::InstallRefused,
                    ..
                })
            ),
            "{package:?}: {refused:?}"
        );
        assert_eq!(store.widevine(&user).unwrap(), None);
        assert!(!disks(&user).unwrap().holds(Addon::Widevine));
    }
}

fn default_arm_package() -> Package {
    Package {
        name: "Digitalis".into(),
        version: "17-abefbe2b1600".into(),
        library: "libberberis_arm64.so".into(),
        abis: vec!["arm64-v8a".into()],
        license: "Apache-2.0".into(),
    }
}

pub fn default_arm_translation_reaches_the_caller(make: MakeLocal<'_>) {
    use crate::arm_translation::Source;
    use sha2::Digest;
    let (listener, mut connector, _) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts())
        .with_default_arm_translation(Arc::new(|_: &str| Some(default_arm_package())))
        .with_addon_disks(addon_disks(addon_dir("default-arm")));
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let first = client
        .arm_translation()
        .expect("asking where translation stands");
    assert_eq!(first.package, None);
    assert_eq!(first.default, Some(default_arm_package()));
    let translator = first.translator.clone().expect("the default translates");
    assert_eq!(translator.source, Source::Default);
    assert_eq!(translator.package, default_arm_package());
    assert!(!first.restart_needed, "Android is not running");

    client.start().unwrap();
    let image = erofs_image(4096);
    let installed = connect(&mut *connector)
        .install_arm_translation(
            &arm_package(),
            image.len() as u64,
            &sha2::Sha256::digest(&image),
            &mut image.as_slice(),
        )
        .expect("installing the package");
    let translator = installed
        .translator
        .clone()
        .expect("the package translates");
    assert_eq!(translator.source, Source::User);
    assert_eq!(translator.package, arm_package());
    assert_eq!(
        installed.default,
        Some(default_arm_package()),
        "still offered"
    );
    assert!(installed.restart_needed);

    // Removing the package brings the default back.
    let removed = client
        .remove_arm_translation()
        .expect("removing the package");
    assert_eq!(removed.package, None);
    assert_eq!(
        removed.translator.map(|translator| translator.source),
        Some(Source::Default)
    );
    let off = client
        .set_android_settings(
            &Settings::default().with_android(|android| android.arm_translation = false),
        )
        .unwrap();
    assert!(!off.settings.android().arm_translation);
    let off = client.arm_translation().unwrap();
    assert_eq!(off.translator, None, "turned off");
    assert_eq!(off.default, Some(default_arm_package()));

    // An image without a default package (every arm64 image) offers none.
    let (listener, mut connector, _) = make();
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(Arc::new(MemorySettings::default()), facts())
        .with_default_arm_translation(Arc::new(|_: &str| None));
    let _arm64 = RunningService::start_service(listener, service);
    let none = connect(&mut *connector).arm_translation().unwrap();
    assert_eq!((none.default, none.translator), (None, None));
}

/// Serves LiteGapps' file host from memory: the feed of x86_64 builds for API level 36, and
/// `zip` as its one build. While the fourth field is set it answers nothing, as a computer with
/// no connection. The fifth rings after each URL asked for is recorded, and once a download
/// reaches the held one.
struct FakeLiteGapps(
    HashMap<String, Vec<u8>>,
    Arc<Mutex<Vec<String>>>,
    Arc<HeldDownload>,
    Arc<AtomicBool>,
    Arc<crate::queue::Bells>,
);

/// Holds downloads of the Android 17 build back while it is closed, as a slow connection does.
#[derive(Default)]
struct HeldDownload {
    /// Whether it is closed, and whether a download has reached it.
    state: Mutex<(bool, bool)>,
    changed: std::sync::Condvar,
}

impl HeldDownload {
    fn close(&self) {
        self.state.lock().unwrap().0 = true;
    }

    fn open(&self) {
        self.state.lock().unwrap().0 = false;
        self.changed.notify_all();
    }

    /// Whether a download is held back, or was.
    fn reached(&self) -> bool {
        self.state.lock().unwrap().1
    }

    /// Lets a download through once it is open, after saying on `reached` that one came.
    fn pass(&self, reached: &crate::queue::Bells) {
        let mut state = self.state.lock().unwrap();
        state.1 = true;
        reached.ring();
        while state.0 {
            state = self.changed.wait(state).unwrap();
        }
    }
}

const FAKE_PROJECT: &str = "https://litegapps.test/projects/litegapps";

impl FakeLiteGapps {
    /// The Android 16 build `zip`, listed with `md5`, and the sample Android 17 build, which
    /// Google Play services for Android 16 come from.
    fn new(zip: &[u8], md5: &str) -> FakeLiteGapps {
        let services = gapps::package::fixture::sample_for("x86_64", 37);
        FakeLiteGapps::with_services(zip, md5, &services)
    }

    /// The Android 16 build `zip`, listed with `md5`, and the Android 17 build `services`.
    fn with_services(zip: &[u8], md5: &str, services: &[u8]) -> FakeLiteGapps {
        let mut served = HashMap::new();
        for (sdk, android, data, digest) in [
            (36, "16.0", zip, md5.to_string()),
            (37, "17.0", services, md5_of(services)),
        ] {
            let path = format!(
                "/litegapps/x86_64/{sdk}/core/2026-10-01/\
                 LiteGapps-core-x86_64-{android}-20261001-official.zip"
            );
            let feed = gapps::listing::fixture::feed(&[gapps::listing::fixture::item(
                &path,
                data.len() as u64,
                &digest,
            )]);
            served.insert(
                format!("{FAKE_PROJECT}/rss?path=/litegapps/x86_64/{sdk}/core"),
                feed.into_bytes(),
            );
            served.insert(
                format!("{FAKE_PROJECT}/files{path}/download"),
                data.to_vec(),
            );
        }
        FakeLiteGapps(
            served,
            Arc::default(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
        )
    }

    /// Rings `bell` after each URL asked for is recorded in [`FakeLiteGapps::asked`], and once
    /// a download reaches the held one; this stays usable once the fake is handed over.
    fn ring_when_asked(&self, bell: &crate::queue::Bell) {
        self.4.add(bell.clone());
    }

    /// What holds downloads of the Android 17 build back while it is closed.
    fn services_download(&self) -> Arc<HeldDownload> {
        Arc::clone(&self.2)
    }

    /// What cuts the fake off while set, which stays usable once the fake is handed over.
    fn offline(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.3)
    }

    /// The URLs asked for so far, in order, which stays readable once the fake is handed over.
    fn asked(&self) -> Arc<Mutex<Vec<String>>> {
        Arc::clone(&self.1)
    }
}

/// Where the fake file host serves LiteGapps' Android 17 build, which Google Play services for
/// Android 16 come from.
const FAKE_SERVICES_DOWNLOAD: &str = "https://litegapps.test/projects/litegapps/files/litegapps/\
     x86_64/37/core/2026-10-01/LiteGapps-core-x86_64-17.0-20261001-official.zip/download";

/// How many times the Android 17 build was downloaded, of the URLs in `asked`.
fn services_downloads(asked: &Mutex<Vec<String>>) -> usize {
    asked
        .lock()
        .unwrap()
        .iter()
        .filter(|url| url.as_str() == FAKE_SERVICES_DOWNLOAD)
        .count()
}

/// Every file under `dir`, as paths from it, sorted.
fn files_under(dir: &std::path::Path) -> Vec<String> {
    fn walk(root: &std::path::Path, dir: &std::path::Path, found: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let parts: Vec<_> = path
                    .strip_prefix(root)
                    .unwrap()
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

impl crate::update::store::Fetch for FakeLiteGapps {
    fn fetch(&self, url: &str, out: &mut dyn std::io::Write) -> Result<u64, String> {
        self.1.lock().unwrap().push(url.to_string());
        self.4.ring();
        if self.3.load(Ordering::SeqCst) {
            return Err(format!("{url} cannot be reached: no connection"));
        }
        if url == FAKE_SERVICES_DOWNLOAD {
            self.2.pass(&self.4);
        }
        let body = self.0.get(url).ok_or_else(|| format!("404 for {url}"))?;
        out.write_all(body).map_err(|e| e.to_string())?;
        Ok(body.len() as u64)
    }
}

fn md5_of(data: &[u8]) -> String {
    let mut md5 = gapps::md5::Md5::new();
    md5.update(data);
    gapps::md5::hex(&md5.finish())
}

/// A service with settings in memory and Google Play served from `lite`, downloading into a
/// folder of its own in `scratch`, with each user's add-on disk in `disks`.
fn gapps_service(
    androids: Arc<FakeAndroids>,
    store: Arc<MemorySettings>,
    lite: FakeLiteGapps,
    name: &str,
    scratch: &std::path::Path,
    disks: AddonDiskSource,
) -> HostApiService {
    let work = scratch.join(format!(
        "dsa-conformance-gapps-{name}-{}",
        std::process::id()
    ));
    let source = gapps::Source::new(Arc::new(lite), work).with_project(FAKE_PROJECT);
    HostApiService::new(androids, "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store, facts())
        .with_gapps(source)
        .with_addon_disks(disks)
}

/// The add-on disks of the Google Play test `name`, in `scratch`.
fn gapps_disks(name: &str, scratch: &std::path::Path) -> AddonDiskSource {
    addon_disks(scratch.join(format!(
        "dsa-conformance-addons-{name}-{}",
        std::process::id()
    )))
}

pub fn gapps_reach_the_caller(make: MakeLocal<'_>, scratch: &std::path::Path) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let zip = gapps::package::fixture::sample();
    let lite = FakeLiteGapps::new(&zip, &md5_of(&zip));
    let asked = lite.asked();
    let work = scratch.join(format!(
        "dsa-conformance-gapps-reach-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&work);
    let disks = gapps_disks("reach", scratch);
    let service = gapps_service(
        androids.clone(),
        store.clone(),
        lite,
        "reach",
        scratch,
        disks.clone(),
    );
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let none = client.gapps().expect("asking where Google Play stands");
    assert_eq!(none.package, None);
    assert!(none.guest.is_none(), "Android is not running");
    assert!(!none.restart_needed);

    client.start().unwrap();
    // No host has to run Android in a VM with an ID.
    *androids.of(&user).unwrap().runtime_id.lock().unwrap() = None;
    let mut stages = Vec::new();
    let installed = connect(&mut *connector)
        .install_gapps(&mut |news| stages.push(news.stage))
        .expect("installing Google Play");
    for stage in [
        gapps::Stage::Listing,
        gapps::Stage::Downloading,
        gapps::Stage::DownloadingServices,
        gapps::Stage::Building,
    ] {
        assert!(stages.contains(&stage), "{stage:?} in {stages:?}");
    }
    let package = installed.package.clone().expect("the build is recorded");
    assert_eq!(package.version, "20261001");
    assert_eq!(package.android_version, "16.0");
    assert_eq!((package.arch.as_str(), package.sdk), ("x86_64", 36));
    assert_eq!(package.md5, md5_of(&zip));
    // On Android 16 Google Play services come from the Android 17 build, and both are told.
    let services = package.services.clone().expect("both sources are recorded");
    assert_eq!(
        (services.sdk, services.android_version.as_str()),
        (37, "17.0")
    );
    assert_eq!(
        services.md5,
        md5_of(&gapps::package::fixture::sample_for("x86_64", 37))
    );
    assert_eq!(services.services_version, "26.26.34");
    assert!(!installed.services_update_needed);
    // Both builds were downloaded once and deleted once the image was made: nothing of them is
    // kept.
    assert_eq!(services_downloads(&asked), 1);
    assert_eq!(files_under(&work), Vec::<String>::new());
    let guest = installed
        .guest
        .clone()
        .expect("the running Android answered");
    assert!(guest.installed, "on the add-on disk");
    assert!(
        !guest.active,
        "the Google apps are used from the next start"
    );
    assert!(installed.restart_needed);
    assert_eq!(store.gapps(&user).unwrap(), Some(package));
    // The image is on the caller's add-on disk, and nothing goes to Android's own disk.
    let android = androids.of(&user).unwrap();
    assert!(android.gapps_image.lock().unwrap().is_none());
    let disk = disks(&user).unwrap();
    let image = disk.image(Addon::Gapps).expect("on the add-on disk");
    let files = crate::erofs::read::files(&image);
    assert!(files.contains_key("product/priv-app/GmsCore/GmsCore.apk"));
    assert_eq!(
        files["product/priv-app/GmsCore/lib/x86_64/libgmscore.so"],
        b"gmscore for 37"
    );
    assert!(files
        .keys()
        .all(|path| path.starts_with("product/") || path.starts_with("system_ext/")));

    let status = client.gapps().unwrap();
    assert!(status.package.is_some());
    assert!(status.restart_needed);

    // An Android that has Google's apps laid over already goes on with the image it started with
    // until it starts again.
    *android.gapps_active.lock().unwrap() = true;
    assert!(client.gapps().unwrap().restart_needed);
    client.stop().unwrap();
    client.start().unwrap();
    assert!(!client.gapps().unwrap().restart_needed, "it started again");
    *android.gapps_active.lock().unwrap() = false;

    let removed = client.remove_gapps().expect("removing Google Play");
    assert_eq!(removed.package, None);
    assert!(!removed.restart_needed, "this boot never had them");
    assert!(!disk.holds(Addon::Gapps));
    assert_eq!(store.gapps(&user).unwrap(), None);
}

/// Waits up to ten seconds for `done`, looking again each time `changed` rings: the service's
/// word on making a Google apps image again ([`HostApiService::ring_on_gapps_rebuild`]), the
/// fake file host's on what it was asked, or the fake Android's on what it was told.
fn eventually(changed: &crate::queue::Bell, mut done: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(10);
    // A ring counted after the look makes the wait return at once, so nothing is missed.
    let mut seen = 0;
    while !done() {
        if Instant::now() >= until {
            return false;
        }
        changed.wait_until(&mut seen, Some(until));
    }
    true
}

/// Lets the held download go when the test ends, however it ends, so the thread making the
/// image is not left waiting.
struct OpenAtEnd(Arc<HeldDownload>);

impl Drop for OpenAtEnd {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// What 0.2.0 recorded for the sample build: no image format, since its image had none.
fn old_gapps_record(zip: &[u8]) -> gapps::GappsPackage {
    gapps::GappsPackage {
        variant: "core".into(),
        version: "20261001".into(),
        android_version: "16.0".into(),
        sdk: 36,
        arch: "x86_64".into(),
        file: "LiteGapps-core-x86_64-16.0-20261001-official.zip".into(),
        source: format!("{FAKE_PROJECT}/files/LiteGapps-core-x86_64-16.0-20261001-official.zip"),
        md5: md5_of(zip),
        image_format: 0,
        services: None,
        permissions: String::new(),
        updated_unix_ms: 0,
    }
}

pub fn old_gapps_images_are_never_laid_over(make: MakeLocal<'_>, scratch: &std::path::Path) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let zip = gapps::package::fixture::sample();
    let old = old_gapps_record(&zip);
    store.set_gapps(&user, Some(&old)).unwrap();
    let lite = FakeLiteGapps::new(&zip, &md5_of(&zip));
    let offline = lite.offline();
    let asked = lite.asked();
    let changed = crate::queue::Bell::new();
    lite.ring_when_asked(&changed);
    let work = scratch.join(format!("dsa-conformance-gapps-old-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    let disks = gapps_disks("old", scratch);
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts())
        .with_gapps(gapps::Source::new(Arc::new(lite), &work).with_project(FAKE_PROJECT))
        .with_gapps_retry(Duration::from_millis(200))
        .with_addon_disks(disks.clone());
    service.ring_on_gapps_rebuild(&changed);
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);

    // No boot lays the old image over. Nothing is kept to make it again from: the next boot
    // that reaches the desktop downloads the builds again, so nothing asks the user yet.
    let status = client.gapps().unwrap();
    assert_eq!(status.package.as_ref().map(|p| p.image_format), Some(0));
    assert!(!status.reinstall_needed);
    assert!(!status.restart_needed);
    assert_eq!(gapps::bootconfig_for(&*store, &user, &[]), "");

    // With no connection the builds cannot be downloaded: the status says so, the record stays,
    // and nothing is left in the work folder.
    offline.store(true, Ordering::SeqCst);
    client.start().unwrap();
    assert!(
        eventually(&changed, || client.gapps().unwrap().reinstall_needed),
        "the status did not say the image could not be made again"
    );
    let disk = disks(&user).unwrap();
    assert!(!disk.holds(Addon::Gapps));
    assert_eq!(store.gapps(&user).unwrap(), Some(old.clone()));
    assert_eq!(files_under(&work), Vec::<String>::new());

    // Once the connection is back, a later try downloads the builds again, makes the image and
    // puts it on the add-on disk, without the user doing anything, and the next boot lays it
    // over.
    let tried = asked.lock().unwrap().len();
    offline.store(false, Ordering::SeqCst);
    assert!(
        eventually(&changed, || disk.holds(Addon::Gapps)),
        "the image was not made again"
    );
    assert!(asked.lock().unwrap().len() > tried, "it was tried again");
    assert!(eventually(&changed, || store
        .gapps(&user)
        .unwrap()
        .is_some_and(|p| p.image_format == gapps::IMAGE_FORMAT)));
    // The record names the builds just downloaded.
    let recorded = store.gapps(&user).unwrap().unwrap();
    assert_eq!(recorded.md5, md5_of(&zip));
    assert!(
        recorded.source.starts_with(FAKE_PROJECT),
        "{}",
        recorded.source
    );
    assert_ne!(recorded.source, old.source);
    assert_eq!(recorded.services.as_ref().map(|s| s.sdk), Some(37));
    let image = disk.image(Addon::Gapps).unwrap();
    let files = crate::erofs::read::files(&image);
    for partition in ["product", "system_ext"] {
        let allowlist = format!("{partition}/etc/permissions/{}", gapps::privapp::FILE_NAME);
        assert!(files.contains_key(&allowlist), "{allowlist}");
    }
    assert!(
        eventually(&changed, || !client.gapps().unwrap().reinstall_needed),
        "the status still says the image could not be made"
    );
    let status = client.gapps().unwrap();
    assert!(status.restart_needed, "it is laid over from the next start");
    assert!(
        gapps::bootconfig_for(&*store, &user, &[Addon::Gapps]).starts_with(gapps::BOOTCONFIG_ON)
    );
    // Nothing of either build is kept once the image is made.
    assert!(
        eventually(&changed, || files_under(&work).is_empty()),
        "{:?}",
        files_under(&work)
    );
    let _ = std::fs::remove_dir_all(&work);
}

pub fn gapps_are_removed_while_android_cannot_start(
    make: MakeLocal<'_>,
    scratch: &std::path::Path,
) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let zip = gapps::package::fixture::sample();
    let installed = gapps::GappsPackage {
        image_format: gapps::IMAGE_FORMAT,
        ..old_gapps_record(&zip)
    };
    store.set_gapps(&user, Some(&installed)).unwrap();
    let lite = FakeLiteGapps::new(&zip, &md5_of(&zip));
    let disks = gapps_disks("stopped", scratch);
    let service = gapps_service(
        androids.clone(),
        store.clone(),
        lite,
        "stopped",
        scratch,
        disks.clone(),
    );
    let _service = RunningService::start_service(listener, service);
    // The image is on the add-on disk, and an older DSA's copy on the stopped Android's disk.
    let android = {
        let _ = androids.android(&user).unwrap();
        androids.of(&user).unwrap()
    };
    *android.gapps_image.lock().unwrap() = Some(b"an image".to_vec());
    let disk = disks(&user).unwrap();
    let image = erofs_image(4096);
    disk.install(
        Addon::Gapps,
        image.len() as u64,
        None,
        &mut image.as_slice(),
    )
    .unwrap();

    let mut client = connect(&mut *connector);
    let removed = client
        .remove_gapps()
        .expect("removing Google Play while Android is stopped");
    assert_eq!(removed.package, None);
    assert!(removed.guest.is_none(), "Android was not started for it");
    assert_eq!(android.state(), SessionState::Stopped);
    assert_eq!(store.gapps(&user).unwrap(), None);
    assert!(!disk.holds(Addon::Gapps));
    assert_eq!(
        gapps::bootconfig_for(&*store, &user, &[]),
        "",
        "the next start goes without Google's apps"
    );

    // The next boot that reaches the desktop takes the older DSA's copy off Android's disk.
    let changed = crate::queue::Bell::new();
    android.ring_when_told(&changed);
    client.start().unwrap();
    assert!(
        eventually(&changed, || android.gapps_image.lock().unwrap().is_none()),
        "the image stayed on the disk"
    );
}

pub fn refused_gapps_leave_nothing(make: MakeLocal<'_>, scratch: &std::path::Path) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let zip = gapps::package::fixture::sample();
    // The file host publishes another digest than the download has.
    let lite = FakeLiteGapps::new(&zip, "00000000000000000000000000000000");
    let disks = gapps_disks("refused", scratch);
    let service = gapps_service(
        androids.clone(),
        store.clone(),
        lite,
        "refused",
        scratch,
        disks.clone(),
    );
    let _service = RunningService::start_service(listener, service);
    connect(&mut *connector).start().unwrap();
    match connect(&mut *connector).install_gapps(&mut |_| {}) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::InstallRefused);
            assert!(detail.contains("MD5"), "{detail}");
        }
        other => panic!("expected the build to be refused, got {other:?}"),
    }
    assert_eq!(store.gapps(&user).unwrap(), None);
    assert!(disks(&user).unwrap().contents().is_empty());
}

/// What `code` of microG is in the running Android: both packages, signed by microG's own key.
fn microg_packages(code: i64) -> Vec<(String, InstalledPackage)> {
    let signer: Vec<u8> = (0..32)
        .map(|i| {
            let hex = &crate::alt_stores::MICROG_CERTIFICATE_SHA256[i * 2..i * 2 + 2];
            u8::from_str_radix(hex, 16).unwrap()
        })
        .collect();
    [
        crate::alt_stores::PLAY_SERVICES_PACKAGE,
        crate::alt_stores::PLAY_STORE_PACKAGE,
    ]
    .into_iter()
    .map(|package| {
        (
            package.to_string(),
            InstalledPackage {
                version_code: code,
                version_name: format!("0.3.{code}"),
                signer_sha256: vec![signer.clone()],
            },
        )
    })
    .collect()
}

/// A service whose file host has microG's release `release` beside LiteGapps' builds, with microG
/// signed by the tests' key.
fn microg_service(
    androids: Arc<FakeAndroids>,
    store: Arc<MemorySettings>,
    release: Vec<(String, Vec<u8>)>,
    name: &str,
    scratch: &std::path::Path,
    disks: AddonDiskSource,
) -> (HostApiService, Arc<Mutex<Vec<String>>>) {
    let zip = gapps::package::fixture::sample();
    let mut lite = FakeLiteGapps::new(&zip, &md5_of(&zip));
    lite.0.extend(release);
    let asked = lite.asked();
    let work = scratch.join(format!(
        "dsa-conformance-gapps-{name}-{}",
        std::process::id()
    ));
    let source = gapps::Source::new(Arc::new(lite), work)
        .with_project(FAKE_PROJECT)
        .with_microg(gapps::microg::fixture::store());
    let service = HostApiService::new(androids, "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store, facts())
        .with_gapps(source)
        .with_addon_disks(disks);
    (service, asked)
}

/// microG goes on the add-on disk as Google Play does, waits for a restart, excludes Google Play
/// from then on, and is removed with a restart; what an update left in Android's data goes at the
/// first start without the image, so that Google Play can follow.
pub fn microg_becomes_a_part_of_the_system(make: MakeLocal<'_>, scratch: &std::path::Path) {
    use crate::alt_stores::{microg_state, PlayPackages, State};
    use gapps::Kind;
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let disks = gapps_disks("microg-system", scratch);
    let (service, asked) = microg_service(
        androids.clone(),
        store.clone(),
        gapps::microg::fixture::release(19),
        "microg-system",
        scratch,
        disks.clone(),
    );
    let changed = crate::queue::Bell::new();
    service.ring_on_gapps_rebuild(&changed);
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    let android = androids.of(&user).unwrap();

    let installed = connect(&mut *connector)
        .install_gapps_kind(Kind::Microg, &mut |_| {})
        .expect("installing microG");
    let package = installed.package.clone().expect("microG is recorded");
    assert_eq!(
        (package.kind(), &*package.version),
        (Kind::Microg, "0.3.19")
    );
    let nothing = PlayPackages::default();
    assert_eq!(
        microg_state(&nothing, &installed.microg()),
        State::WaitsForRestart {
            version: "0.3.19".into()
        }
    );
    // Google Play's own item does not take it for Google Play.
    let google = installed.of(Kind::GooglePlay);
    assert_eq!(google.package, None);
    assert!(!google.restart_needed);
    let disk = disks(&user).unwrap();
    let files = crate::erofs::read::files(&disk.image(Addon::Gapps).unwrap());
    assert!(files.contains_key(gapps::microg::SERVICES_APK));
    assert!(gapps::bootconfig_for(&*store, &user, &[Addon::Gapps])
        .starts_with(gapps::BOOTCONFIG_MICROG));
    assert!(android.installs.lock().unwrap().is_empty(), "no user's app");

    // Google Play is refused while microG only waits, before anything is downloaded.
    let before = asked.lock().unwrap().len();
    match connect(&mut *connector).install_gapps(&mut |_| {}) {
        Err(ClientError::Service { detail, .. }) => {
            assert!(detail.contains("dsa stores remove microg"), "{detail}")
        }
        other => panic!("expected Google Play to be refused, got {other:?}"),
    }
    assert_eq!(asked.lock().unwrap().len(), before);
    // Removing Google Play leaves microG alone.
    client.remove_gapps().unwrap();
    assert!(store.gapps(&user).unwrap().is_some());

    // The next start has it.
    client.stop().unwrap();
    *android.gapps_active.lock().unwrap() = true;
    *android.other_packages.lock().unwrap() = microg_packages(19);
    client.start().unwrap();
    let running = client.gapps().unwrap();
    assert!(running.microg().active && !running.restart_needed);

    // Removed: until the restart it stays, and so does its claim on the names.
    let removed = client.remove_gapps_kind(Kind::Microg).unwrap();
    assert_eq!(removed.package, None);
    assert!(removed.microg().active && removed.microg().restart_needed);
    assert!(!disk.holds(Addon::Gapps));
    assert!(connect(&mut *connector).install_gapps(&mut |_| {}).is_err());

    // At the first start without the image, the update Android kept as a user's app goes.
    client.stop().unwrap();
    *android.gapps_active.lock().unwrap() = false;
    client.start().unwrap();
    assert!(
        eventually(&changed, || store.gapps_removed(&user).unwrap().is_none()),
        "what microG left was not uninstalled"
    );
    assert!(client.gapps().unwrap().package.is_none());
}

/// microG is refused beside Google Play that only waits for its restart.
pub fn microg_is_refused_beside_google_play(make: MakeLocal<'_>, scratch: &std::path::Path) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let (service, asked) = microg_service(
        androids,
        store.clone(),
        gapps::microg::fixture::release(19),
        "microg-beside",
        scratch,
        gapps_disks("microg-beside", scratch),
    );
    let _service = RunningService::start_service(listener, service);
    connect(&mut *connector).start().unwrap();
    // The computer's install policy counts for microG as for any APK the host installs, though no
    // installer of Android's sees it.
    use crate::install_policy::{AllowEntry, InstallPolicy, Mode};
    let policy = |allowlist| InstallPolicy {
        mode: Mode::Allowlist,
        allowlist,
    };
    store.set_install_policy(&policy(Vec::new())).unwrap();
    match connect(&mut *connector).install_gapps_kind(gapps::Kind::Microg, &mut |_| {}) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::NotAllowed);
            assert!(detail.contains("allowlist"), "{detail}");
        }
        other => panic!("expected the install policy to refuse microG, got {other:?}"),
    }
    assert!(asked.lock().unwrap().is_empty(), "nothing was downloaded");
    let microg = AllowEntry::parse(crate::alt_stores::MICROG_CERTIFICATE_SHA256).unwrap();
    store.set_install_policy(&policy(vec![microg])).unwrap();
    connect(&mut *connector)
        .install_gapps(&mut |_| {})
        .expect("installing Google Play");
    let before = asked.lock().unwrap().len();
    match connect(&mut *connector).install_gapps_kind(gapps::Kind::Microg, &mut |_| {}) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::InstallRefused);
            assert!(detail.contains("dsa gapps remove"), "{detail}");
        }
        other => panic!("expected microG to be refused, got {other:?}"),
    }
    assert_eq!(
        asked.lock().unwrap().len(),
        before,
        "nothing was downloaded"
    );
    let kept = store.gapps(&user).unwrap().unwrap();
    assert_eq!(kept.kind(), gapps::Kind::GooglePlay);
}

/// A newer microG is installed over the one in the running Android, without a restart, and the
/// image is made again only for a release that asks for other permissions. Here the user installs
/// microG again.
pub fn microg_is_updated_without_a_restart(make: MakeLocal<'_>, scratch: &std::path::Path) {
    microg_is_updated(make, scratch, false);
}

/// The same where nobody asks for it: the update checks have a turn, which is the one time the
/// release is looked at, and no start of Android looks by itself.
pub fn microg_updates_itself(make: MakeLocal<'_>, scratch: &std::path::Path) {
    microg_is_updated(make, scratch, true);
}

fn microg_is_updated(make: MakeLocal<'_>, scratch: &std::path::Path, by_itself: bool) {
    use gapps::microg::fixture;
    let mut more = fixture::SERVICES_PERMISSIONS.to_vec();
    more.push("android.permission.BACKUP");
    let is_release = |url: &&String| *url == crate::alt_stores::MICROG_RELEASES;
    for (name, release, remade) in [
        ("microg-newer", fixture::release(20), false),
        ("microg-asks-more", fixture::release_asking(20, &more), true),
    ] {
        let name = &format!("{name}{}", if by_itself { "-by-itself" } else { "" });
        let (listener, mut connector, user) = make();
        let store = Arc::new(MemorySettings::default());
        let androids = Arc::new(FakeAndroids::default());
        let disks = gapps_disks(name, scratch);
        // The user has 0.3.19, as an earlier install left it.
        let first = scratch.join(format!(
            "dsa-conformance-{name}-first-{}",
            std::process::id()
        ));
        let target = gapps::Target::for_guest(36, "x86_64").unwrap();
        let served = FakeLiteGapps(
            fixture::release(19).into_iter().collect(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
        );
        let source = gapps::Source::new(Arc::new(served), &first).with_microg(fixture::store());
        let downloaded = source
            .download_microg(&user, &target, &|| true, &mut |_| {})
            .unwrap();
        let prepared = source.rebuild_with(&user, downloaded).unwrap();
        let mut image = std::fs::File::open(&prepared.image).unwrap();
        disks(&user)
            .unwrap()
            .install(Addon::Gapps, prepared.size, None, &mut image)
            .unwrap();
        let first_updated = 1;
        let recorded = gapps::GappsPackage {
            updated_unix_ms: first_updated,
            ..prepared.package.clone()
        };
        store.set_gapps(&user, Some(&recorded)).unwrap();
        drop((image, prepared));

        let (service, asked) = microg_service(
            androids.clone(),
            store.clone(),
            release,
            name,
            scratch,
            disks.clone(),
        );
        let turns = Arc::new(CheckTurns::default());
        let service = service.with_update_turns(Arc::clone(&turns));
        let changed = crate::queue::Bell::new();
        service.ring_on_gapps_rebuild(&changed);
        let _service = RunningService::start_service(listener, service);
        let mut client = connect(&mut *connector);
        let android = {
            client.start().unwrap();
            client.stop().unwrap();
            androids.of(&user).unwrap()
        };
        *android.gapps_active.lock().unwrap() = true;
        *android.other_packages.lock().unwrap() = microg_packages(19);
        client.start().unwrap();
        if by_itself {
            turns.next();
        } else {
            connect(&mut *connector)
                .install_gapps_kind(gapps::Kind::Microg, &mut |_| {})
                .expect("installing microG again");
        }
        let names = || -> Vec<String> {
            android
                .installs
                .lock()
                .unwrap()
                .iter()
                .map(|(name, _)| name.clone())
                .collect()
        };
        assert!(
            eventually(&changed, || names().len() == 2),
            "{name}: {:?} of {:?}",
            names(),
            asked.lock().unwrap()
        );
        assert_eq!(
            names(),
            ["com.google.android.gms.apk", "com.android.vending.apk"]
        );
        // With the guest's own native code, whatever an ARM translator adds.
        assert!(android
            .install_abis
            .lock()
            .unwrap()
            .iter()
            .all(|abi| abi.as_deref() == Some("x86_64")));
        *android.other_packages.lock().unwrap() = microg_packages(20);
        assert!(
            eventually(&changed, || {
                // The settings say when that was, whoever asked for it.
                store.gapps(&user).unwrap().unwrap().updated_unix_ms > first_updated
                    && client.gapps().unwrap().restart_needed == remade
            }),
            "{name}"
        );
        let recorded = store.gapps(&user).unwrap().unwrap();
        assert_eq!(recorded.version, if remade { "0.3.20" } else { "0.3.19" });

        // Looked at to find it, and once more to download it where nobody had asked.
        let looks = || asked.lock().unwrap().iter().filter(is_release).count();
        let looked = if by_itself { 2 } else { 1 };
        assert_eq!(looks(), looked, "{name}: no start of Android looks");
        // Asked for again, there is nothing newer to install.
        connect(&mut *connector)
            .install_gapps_kind(gapps::Kind::Microg, &mut |_| {})
            .expect("installing microG again");
        assert_eq!(names().len(), 2);
        assert_eq!(looks(), looked + 1, "{name}");
    }
}

/// Google Play is refused while microG is installed, with the reason, before anything is
/// downloaded: microG takes the package names of Play services and the Play Store.
pub fn gapps_are_refused_beside_microg(make: MakeLocal<'_>, scratch: &std::path::Path) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let zip = gapps::package::fixture::sample();
    let lite = FakeLiteGapps::new(&zip, &md5_of(&zip));
    let asked = lite.asked();
    let disks = gapps_disks("microg", scratch);
    let service = gapps_service(
        androids.clone(),
        store.clone(),
        lite,
        "microg",
        scratch,
        disks.clone(),
    );
    let _service = RunningService::start_service(listener, service);
    connect(&mut *connector).start().unwrap();
    let microg = InstalledPackage {
        version_code: 252432036,
        version_name: "0.3.18.252432".into(),
        signer_sha256: vec![(0..32)
            .map(|i| {
                u8::from_str_radix(
                    &crate::alt_stores::MICROG_CERTIFICATE_SHA256[i * 2..i * 2 + 2],
                    16,
                )
                .unwrap()
            })
            .collect()],
    };
    androids
        .of(&user)
        .unwrap()
        .other_packages
        .lock()
        .unwrap()
        .push((crate::alt_stores::PLAY_SERVICES_PACKAGE.into(), microg));
    match connect(&mut *connector).install_gapps(&mut |_| {}) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::InstallRefused);
            assert!(detail.contains("microG is installed"), "{detail}");
        }
        other => panic!("expected Google Play to be refused beside microG, got {other:?}"),
    }
    assert!(asked.lock().unwrap().is_empty(), "nothing was downloaded");
    assert_eq!(store.gapps(&user).unwrap(), None);
    assert!(disks(&user).unwrap().contents().is_empty());
}

pub fn foreign_play_services_leave_nothing(make: MakeLocal<'_>, scratch: &std::path::Path) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let zip = gapps::package::fixture::sample();
    // The Android 17 build's Google Play services are signed with another certificate.
    let foreign = gapps::package::fixture::sample_signed(
        "x86_64",
        37,
        gapps::package::fixture::OTHER_CERTIFICATE,
        35,
    );
    let lite = FakeLiteGapps::with_services(&zip, &md5_of(&zip), &foreign);
    let disks = gapps_disks("foreign", scratch);
    let service = gapps_service(
        androids.clone(),
        store.clone(),
        lite,
        "foreign",
        scratch,
        disks.clone(),
    );
    let _service = RunningService::start_service(listener, service);
    connect(&mut *connector).start().unwrap();
    match connect(&mut *connector).install_gapps(&mut |_| {}) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::InstallRefused);
            assert!(
                detail.contains("not signed with the same certificate"),
                "{detail}"
            );
        }
        other => panic!("expected the build to be refused, got {other:?}"),
    }
    assert_eq!(store.gapps(&user).unwrap(), None);
    assert!(disks(&user).unwrap().contents().is_empty());
}

pub fn android16_install_from_before_is_mended(make: MakeLocal<'_>, scratch: &std::path::Path) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let zip = gapps::package::fixture::sample();
    // What the service recorded for an Android 16 install before Google Play services came
    // from the Android 17 build: the build's own Play services are in its image.
    let before = gapps::GappsPackage {
        image_format: gapps::IMAGE_FORMAT,
        ..old_gapps_record(&zip)
    };
    store.set_gapps(&user, Some(&before)).unwrap();
    let lite = FakeLiteGapps::new(&zip, &md5_of(&zip));
    let asked = lite.asked();
    let offline = lite.offline();
    let changed = crate::queue::Bell::new();
    lite.ring_when_asked(&changed);
    let work = scratch.join(format!("dsa-conformance-gapps-mend-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    // What an earlier DSA kept once the image was made (the Android 16 build, and in a
    // development build the Android 17 one too), and half a download a stopped run left.
    let stem = crate::settings::user_file_stem(&user).unwrap();
    let left = work.join(&stem);
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("gapps-package.zip"), &zip).unwrap();
    std::fs::write(left.join("gapps-services.zip"), b"kept before").unwrap();
    std::fs::write(left.join("gapps-services-rebuild.zip"), b"half a download").unwrap();
    let disks = gapps_disks("mend", scratch);
    let disk = disks(&user).unwrap();
    let old = erofs_image(4096);
    disk.install(Addon::Gapps, old.len() as u64, None, &mut old.as_slice())
        .unwrap();
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts())
        .with_gapps(gapps::Source::new(Arc::new(lite), &work).with_project(FAKE_PROJECT))
        .with_gapps_retry(Duration::from_millis(200))
        .with_addon_disks(disks.clone());
    service.ring_on_gapps_rebuild(&changed);
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);

    // The status says so, and the image is still laid over meanwhile.
    let status = client.gapps().unwrap();
    assert!(status.services_update_needed);
    assert!(!status.reinstall_needed);
    assert!(
        gapps::bootconfig_for(&*store, &user, &[Addon::Gapps]).starts_with(gapps::BOOTCONFIG_ON)
    );
    // The service removed what was kept and left as it started: nothing stays.
    assert_eq!(files_under(&work), Vec::<String>::new());

    // With no connection, the first boot that reaches the desktop cannot download the builds:
    // the image the user has stays in use, and nothing is left.
    offline.store(true, Ordering::SeqCst);
    client.start().unwrap();
    assert!(
        eventually(&changed, || asked.lock().unwrap().len() >= 2),
        "the boot did not try to make the image again"
    );
    assert_eq!(disk.image(Addon::Gapps), Some(old.clone()));
    assert_eq!(store.gapps(&user).unwrap(), Some(before.clone()));
    let status = client.gapps().unwrap();
    assert!(status.services_update_needed);
    assert!(!status.reinstall_needed, "the image still works");
    assert!(
        gapps::bootconfig_for(&*store, &user, &[Addon::Gapps]).starts_with(gapps::BOOTCONFIG_ON)
    );
    assert_eq!(files_under(&work), Vec::<String>::new());

    // Once the connection is back, a later try makes the image again, with Google Play
    // services from the Android 17 build, without the user removing anything.
    offline.store(false, Ordering::SeqCst);
    assert!(
        eventually(&changed, || store
            .gapps(&user)
            .unwrap()
            .is_some_and(|package| package.services.is_some())),
        "Google Play services were not taken from the Android 17 build"
    );
    let image = disk.image(Addon::Gapps).expect("on the add-on disk");
    let files = crate::erofs::read::files(&image);
    assert_eq!(
        files["product/priv-app/GmsCore/lib/x86_64/libgmscore.so"],
        b"gmscore for 37"
    );
    assert_eq!(
        files["product/priv-app/Phonesky/Phonesky.apk"], b"vending",
        "everything else from the Android 16 build"
    );
    // The record names both builds just downloaded.
    let recorded = store.gapps(&user).unwrap().unwrap();
    assert_eq!(recorded.md5, md5_of(&zip));
    assert_ne!(recorded.source, before.source);
    assert_eq!(recorded.services.as_ref().map(|s| s.sdk), Some(37));
    let status = client.gapps().unwrap();
    assert!(!status.services_update_needed);
    assert!(!status.reinstall_needed);
    // Both builds were downloaded for it, since none was kept, and are deleted once the image
    // is made: nothing stays.
    assert_eq!(services_downloads(&asked), 1);
    assert!(
        eventually(&changed, || files_under(&work).is_empty()),
        "{:?}",
        files_under(&work)
    );
    let _ = std::fs::remove_dir_all(&work);
}

/// Making an Android 16 install from before again downloads both builds away from every lock:
/// while the download of the Android 17 build is slow, the user can still remove Google Play at
/// once, and the image made from the old record is then not put back, nor anything of either
/// build kept.
pub fn android16_mending_holds_up_no_other_change(make: MakeLocal<'_>, scratch: &std::path::Path) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let zip = gapps::package::fixture::sample();
    let before = gapps::GappsPackage {
        image_format: gapps::IMAGE_FORMAT,
        ..old_gapps_record(&zip)
    };
    store.set_gapps(&user, Some(&before)).unwrap();
    let lite = FakeLiteGapps::new(&zip, &md5_of(&zip));
    let asked = lite.asked();
    let changed = crate::queue::Bell::new();
    lite.ring_when_asked(&changed);
    let held = lite.services_download();
    held.close();
    // However the test ends, the download is let go in the end.
    let _release = OpenAtEnd(Arc::clone(&held));
    let work = scratch.join(format!("dsa-conformance-gapps-held-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    let disks = gapps_disks("held", scratch);
    let disk = disks(&user).unwrap();
    let old = erofs_image(4096);
    disk.install(Addon::Gapps, old.len() as u64, None, &mut old.as_slice())
        .unwrap();
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts())
        .with_gapps(gapps::Source::new(Arc::new(lite), &work).with_project(FAKE_PROJECT))
        .with_addon_disks(disks.clone());
    service.ring_on_gapps_rebuild(&changed);
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    assert!(
        eventually(&changed, || held.reached()),
        "the boot did not start making the image again"
    );

    // The download is still under way, and the removal does not wait for it.
    let asked_at = Instant::now();
    let removed = client.remove_gapps().expect("removing Google Play");
    assert!(
        asked_at.elapsed() < Duration::from_secs(10),
        "the removal waited {:?} for the download",
        asked_at.elapsed()
    );
    assert_eq!(removed.package, None);
    assert!(!disk.holds(Addon::Gapps));

    // Once the download ends, the image is not made from the old record, and nothing of
    // either build stays.
    held.open();
    assert!(
        eventually(&changed, || files_under(&work).is_empty()),
        "{:?}",
        files_under(&work)
    );
    assert_eq!(services_downloads(&asked), 1);
    assert_eq!(store.gapps(&user).unwrap(), None);
    assert!(!disk.holds(Addon::Gapps));
    let _ = std::fs::remove_dir_all(&work);
}

/// The images a DSA from before the add-on disk left on a user's Android disk move onto their
/// add-on disk at the first boot that reaches the desktop, and their copies on Android's disk
/// go, so nothing of them stays in `/data`.
pub fn addon_images_left_on_android_move_to_the_addon_disk(
    make: MakeLocal<'_>,
    scratch: &std::path::Path,
) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let zip = gapps::package::fixture::sample();
    let recorded = gapps::GappsPackage {
        image_format: gapps::IMAGE_FORMAT,
        ..old_gapps_record(&zip)
    };
    store.set_gapps(&user, Some(&recorded)).unwrap();
    store
        .set_arm_translation(&user, Some(&arm_package()))
        .unwrap();
    let lite = FakeLiteGapps::new(&zip, &md5_of(&zip));
    let disks = gapps_disks("move", scratch);
    let service = gapps_service(
        androids.clone(),
        store.clone(),
        lite,
        "move",
        scratch,
        disks.clone(),
    );
    let _service = RunningService::start_service(listener, service);
    let android = {
        let _ = androids.android(&user).unwrap();
        androids.of(&user).unwrap()
    };
    let (google, translator) = (erofs_image(3 << 20), erofs_image(10_000));
    *android.gapps_image.lock().unwrap() = Some(google.clone());
    *android.arm_image.lock().unwrap() = Some(translator.clone());
    let disk = disks(&user).unwrap();
    // Until they are moved, a boot mounts them where the older DSA kept them.
    assert!(gapps::bootconfig_for(&*store, &user, &[])
        .ends_with("androidboot.dsa.gapps_image = \"data\"\n"));

    let changed = crate::queue::Bell::new();
    android.ring_when_told(&changed);
    connect(&mut *connector).start().unwrap();
    assert!(
        eventually(&changed, || android.gapps_image.lock().unwrap().is_none()
            && android.arm_image.lock().unwrap().is_none()),
        "the images stayed on Android's disk"
    );
    assert_eq!(disk.image(Addon::Gapps), Some(google));
    assert_eq!(disk.image(Addon::ArmTranslation), Some(translator));
    assert_eq!(store.gapps(&user).unwrap(), Some(recorded));
    assert_eq!(store.arm_translation(&user).unwrap(), Some(arm_package()));
    // The next start attaches the disk and mounts both from it.
    let attached = disk.prepare_for_boot();
    assert_eq!(attached, [Addon::Gapps, Addon::ArmTranslation]);
    assert!(gapps::bootconfig_for(&*store, &user, &attached)
        .ends_with("androidboot.dsa.gapps_image = \"disk\"\n"));
    let status = connect(&mut *connector).gapps().unwrap();
    assert!(status
        .guest
        .is_some_and(|guest| guest.installed && !guest.left_on_data));
    assert!(!status.reinstall_needed);
}

pub fn unusable_arm_translation_is_refused(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let disks = addon_disks(addon_dir("unusable-arm"));
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts())
        .with_addon_disks(disks.clone());
    let _service = RunningService::start_service(listener, service);
    connect(&mut *connector).start().unwrap();
    let image = erofs_image(64);
    let thirty_two = [0u8; 32];
    for package in [
        Package {
            abis: vec!["armeabi-v7a".into()],
            ..arm_package()
        },
        Package {
            library: "../libtranslator.so".into(),
            ..arm_package()
        },
    ] {
        match connect(&mut *connector).install_arm_translation(
            &package,
            image.len() as u64,
            &thirty_two,
            &mut image.as_slice(),
        ) {
            Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::InstallRefused),
            other => panic!("expected the package to be refused, got {other:?}"),
        }
    }
    // A transfer that does not arrive intact leaves nothing recorded.
    match connect(&mut *connector).install_arm_translation(
        &arm_package(),
        image.len() as u64,
        &thirty_two,
        &mut image.as_slice(),
    ) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::InstallRefused);
            assert!(detail.contains("SHA-256"), "{detail}");
        }
        other => panic!("expected the image to be refused, got {other:?}"),
    }
    assert_eq!(store.arm_translation(&user).unwrap(), None);
    assert!(disks(&user).unwrap().contents().is_empty());
}

pub fn developer_mode_port_refusal_is_reported(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(FakeAndroids::default());
    let service = HostApiService::new(androids.clone(), "test service")
        .with_android_part::<FakeAndroid>()
        .with_settings(store.clone(), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    // The caller's Android is made by the first request that needs it.
    client.android_settings().unwrap();
    client.set_android_settings(&Settings::default()).unwrap();
    *androids
        .of(&user)
        .unwrap()
        .refuse_developer_mode
        .lock()
        .unwrap() = Some("cannot listen for adb on 127.0.0.1:58526".into());
    match client.set_android_settings(
        &Settings::default().with_android(|android| android.developer_mode = true),
    ) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::InvalidSetting);
            assert!(detail.contains("127.0.0.1:58526"), "{detail}");
        }
        other => panic!("expected the service to report the port, got {other:?}"),
    }
}

/// Generates one `#[test]` per check of the requests only Android answers, named after the
/// requirement it defends, beside [`host_api_conformance!`](crate::host_api_conformance). It is
/// used from an integration test, whose `CARGO_TARGET_TMPDIR` holds the files a check writes.
///
/// ```text
/// dsa_host_core::android_api_conformance!(memory_local_pair());
/// ```
#[macro_export]
macro_rules! android_api_conformance {
    ($make:expr) => {
        #[test]
        fn fr46_a_shells_input_output_and_size_cross_and_closing_it_hangs_it_up() {
            $crate::android_api::conformance::shell_carries_input_output_and_size(&mut || $make);
        }
        #[test]
        fn fr46_a_shell_asked_for_in_a_folder_is_refused_before_it_opens() {
            $crate::android_api::conformance::shell_in_a_folder_is_refused(&mut || $make);
        }
        #[test]
        fn fr46_a_shell_command_gives_its_exit_code_and_its_errors_apart() {
            $crate::android_api::conformance::shell_gives_the_exit_code(&mut || $make);
        }
        #[test]
        fn fr11_an_apk_a_client_sends_is_installed_in_the_callers_android() {
            $crate::android_api::conformance::apk_is_installed(&mut || $make);
        }
        #[test]
        fn fr11_the_files_of_a_split_app_reach_the_callers_android_as_one_install() {
            $crate::android_api::conformance::split_app_is_installed(&mut || $make);
        }
        #[test]
        fn fr11_parts_that_do_not_add_up_or_that_android_cannot_take_are_refused() {
            $crate::android_api::conformance::wrong_parts_are_refused_before_they_are_sent(&mut || {
                $make
            });
        }
        #[test]
        fn fr11_an_apk_android_refuses_is_answered_with_the_reason() {
            $crate::android_api::conformance::refused_apk_has_its_reason(&mut || $make);
        }
        #[test]
        fn fr11_a_file_that_is_no_apk_or_too_large_is_refused_before_it_is_sent() {
            $crate::android_api::conformance::wrong_file_is_refused_before_it_is_sent(&mut || $make);
        }
        #[test]
        fn fr11_an_apk_over_2_gib_is_not_refused_for_its_size() {
            $crate::android_api::conformance::an_apk_over_2_gib_is_not_refused_for_its_size(&mut || {
                $make
            });
        }
        #[test]
        fn fr11_an_install_to_an_android_that_is_not_running_says_so() {
            $crate::android_api::conformance::install_needs_a_running_android(&mut || $make);
        }
        #[test]
        fn fr11_a_second_install_waits_for_the_first() {
            $crate::android_api::conformance::installs_run_one_at_a_time(&mut || $make);
        }
        #[test]
        fn fr25_an_apk_with_partial_x86_64_code_is_installed_as_arm64_only_while_translating() {
            $crate::android_api::conformance::install_abi_follows_the_libraries(&mut || $make);
        }
        #[test]
        fn fr25_an_apk_with_arm64_code_only_is_refused_with_its_reason_without_translation() {
            $crate::android_api::conformance::arm64_only_install_needs_translation(&mut || $make);
        }
        #[test]
        fn fr25_run_as_arm_reaches_the_callers_android_and_asks_before_erasing_data() {
            $crate::android_api::conformance::run_as_arm_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn nfr5_a_client_that_sends_something_else_during_an_install_is_refused() {
            $crate::android_api::conformance::malformed_install_is_refused(&mut || $make);
        }
        #[test]
        fn fr17_the_whole_settings_answer_keeps_every_field_with_android_s_own() {
            $crate::android_api::conformance::whole_settings_answer_is_kept(&mut || $make);
        }
        #[test]
        fn fr9_the_link_setting_reaches_the_callers_android() {
            $crate::android_api::conformance::link_setting_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr20_developer_mode_is_off_by_default_and_reaches_the_callers_android() {
            $crate::android_api::conformance::developer_mode_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr25_an_arm_translation_package_is_installed_reported_and_removed() {
            $crate::android_api::conformance::arm_translation_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr25_an_unusable_arm_translation_package_is_refused() {
            $crate::android_api::conformance::unusable_arm_translation_is_refused(&mut || $make);
        }
        #[test]
        fn fr25_the_images_default_translator_is_used_until_a_package_replaces_it() {
            $crate::android_api::conformance::default_arm_translation_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr37_widevine_is_installed_reported_and_removed() {
            $crate::android_api::conformance::widevine_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr37_a_module_that_is_not_widevines_or_not_for_this_android_is_refused() {
            $crate::android_api::conformance::unusable_widevine_is_refused(&mut || $make);
        }
        #[test]
        fn fr32_google_play_is_installed_reported_and_removed() {
            $crate::android_api::conformance::gapps_reach_the_caller(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr32_an_image_made_by_an_older_host_is_made_again_or_installed_again() {
            $crate::android_api::conformance::old_gapps_images_are_never_laid_over(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr32_addons_left_on_android_move_to_the_addon_disk() {
            $crate::android_api::conformance::addon_images_left_on_android_move_to_the_addon_disk(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr32_google_play_is_removed_while_android_is_stopped() {
            $crate::android_api::conformance::gapps_are_removed_while_android_cannot_start(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr32_a_build_that_is_refused_leaves_the_settings_as_they_were() {
            $crate::android_api::conformance::refused_gapps_leave_nothing(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr43_microg_and_google_play_exclude_each_other() {
            $crate::android_api::conformance::gapps_are_refused_beside_microg(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
            $crate::android_api::conformance::microg_is_refused_beside_google_play(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr43_microg_is_a_part_of_the_system_from_the_next_start() {
            $crate::android_api::conformance::microg_becomes_a_part_of_the_system(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr43_a_newer_microg_needs_no_restart() {
            $crate::android_api::conformance::microg_is_updated_without_a_restart(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr43_microg_updates_itself_in_the_turns_of_the_update_checks() {
            $crate::android_api::conformance::microg_updates_itself(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr32_android16_play_services_signed_by_someone_else_leave_the_settings_as_they_were() {
            $crate::android_api::conformance::foreign_play_services_leave_nothing(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr32_an_android16_install_from_before_gets_play_services_from_android17_at_the_next_start(
        ) {
            $crate::android_api::conformance::android16_install_from_before_is_mended(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr32_making_an_android16_image_again_holds_up_no_other_change() {
            $crate::android_api::conformance::android16_mending_holds_up_no_other_change(
                &mut || $make,
                ::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")),
            );
        }
        #[test]
        fn fr20_adb_auto_connect_is_on_by_default_reaches_the_callers_android_and_reports_its_state(
        ) {
            $crate::android_api::conformance::adb_auto_connect_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr20_a_developer_mode_port_that_cannot_open_is_reported() {
            $crate::android_api::conformance::developer_mode_port_refusal_is_reported(&mut || $make);
        }
    };
}
