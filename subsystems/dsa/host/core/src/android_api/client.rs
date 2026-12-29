//! The client side of the Android part of the local API: installing APKs, ARM translation,
//! Google Play and Widevine, the root and install policies, and the settings with Android's
//! own part.

use std::io::Read;
use std::time::Duration;

use dsa_protocol::host_api::types::{self, envelope::Body, request, response, ErrorCode};
use dsa_transport::TransportError;

use crate::apk::{self, InstallOutcome, InstallPart, InstalledPackage};
use crate::arm_translation::Package;
use crate::gapps;
use crate::host_api::{ClientError, HostApiClient, PACKAGE_QUERY_WAIT};
use crate::native_abi::{self, NativeLibraries, RunAsArmOutcome};
use crate::settings::Settings;
use crate::widevine::{WidevinePackage, WidevineStatus};

use super::wire::{
    gapps_progress_from_wire, kind_to_wire, package_to_wire, settings_from_wire,
    widevine_from_wire, widevine_package_to_wire, ArmTranslationStatus, GappsStatus,
    SettingsReport,
};

/// How long a client waits for the service to say how an install ended: one install waits for
/// another, and the guest may take minutes to verify and compile a large app.
const INSTALL_ANSWER_WAIT: Duration = Duration::from_secs(30 * 60);

/// How long a client waits for the service to say where the Google apps stand: the service
/// asks the running Android, and its agent for the device's Android ID.
const GAPPS_ANSWER_WAIT: Duration = Duration::from_secs(30);

/// What a client asks of the Android part of the local API.
pub trait AndroidClient {
    /// The settings of the caller's DSA, with what the Android part adds to them.
    fn android_settings(&mut self) -> Result<SettingsReport, ClientError>;

    /// Replaces the settings of the caller's DSA, and returns them as the service now keeps
    /// them, with what the Android part adds to them.
    fn set_android_settings(&mut self, settings: &Settings) -> Result<SettingsReport, ClientError>;

    /// Where ARM translation stands for the caller.
    fn arm_translation(&mut self) -> Result<ArmTranslationStatus, ClientError>;

    /// Removes the caller's ARM translation package; Android goes without it from its next
    /// start.
    fn remove_arm_translation(&mut self) -> Result<ArmTranslationStatus, ClientError>;

    /// Installs the ARM translation package `package` for the caller: its system image,
    /// `size` bytes read from `content` whose SHA-256 is `sha256`, goes on the caller's add-on
    /// disk, from which Android uses it from its next start. The connection ends with the install, so
    /// the client is used up.
    fn install_arm_translation(
        self,
        package: &Package,
        size: u64,
        sha256: &[u8],
        content: &mut dyn Read,
    ) -> Result<ArmTranslationStatus, ClientError>;

    /// Where Google Play, or microG in its place, stands for the caller; [`GappsStatus::of`] says
    /// it of one of them.
    fn gapps(&mut self) -> Result<GappsStatus, ClientError>;

    /// Where Widevine stands for the caller.
    fn widevine(&mut self) -> Result<WidevineStatus, ClientError>;

    /// Removes the caller's Widevine module; Android goes without it from its next start.
    fn remove_widevine(&mut self) -> Result<WidevineStatus, ClientError>;

    /// Installs the Widevine module `package` for the caller: its APEX, `package.size` bytes
    /// read from `content`, goes on the caller's add-on disk, from which Android uses it from
    /// its next start. The connection ends with the install, so the client is used up.
    fn install_widevine(
        self,
        package: &WidevinePackage,
        content: &mut dyn Read,
    ) -> Result<WidevineStatus, ClientError>;

    /// Removes the caller's Google Play or microG (`kind`); Android goes without it from its next
    /// start. A caller who has the other one keeps it.
    fn remove_gapps_kind(&mut self, kind: gapps::Kind) -> Result<GappsStatus, ClientError>;

    /// [`remove_gapps_kind`](Self::remove_gapps_kind) for Google Play.
    fn remove_gapps(&mut self) -> Result<GappsStatus, ClientError> {
        self.remove_gapps_kind(gapps::Kind::GooglePlay)
    }

    /// Installs Google Play or microG (`kind`) for the caller: the service downloads the build for
    /// the caller's Android and puts its image on the caller's add-on disk, which Android uses from
    /// its next start. A newer microG over the one the running Android has in its system needs no
    /// restart. `progress` hears what the service is doing on the way. The connection ends with the
    /// install, so the client is used up.
    fn install_gapps_kind(
        self,
        kind: gapps::Kind,
        progress: &mut dyn FnMut(gapps::Progress),
    ) -> Result<GappsStatus, ClientError>
    where
        Self: Sized,
    {
        self.install_gapps_while(kind, &mut |news| {
            progress(news);
            true
        })
    }

    /// [`install_gapps_kind`](Self::install_gapps_kind) for Google Play.
    fn install_gapps(
        self,
        progress: &mut dyn FnMut(gapps::Progress),
    ) -> Result<GappsStatus, ClientError>
    where
        Self: Sized,
    {
        self.install_gapps_kind(gapps::Kind::GooglePlay, progress)
    }

    /// [`Self::install_gapps_kind`] for as long as `progress` answers that it is still wanted.
    /// After that the connection closes, which ends the download in the service, and Android gets
    /// nothing of it.
    fn install_gapps_while(
        self,
        kind: gapps::Kind,
        progress: &mut dyn FnMut(gapps::Progress) -> bool,
    ) -> Result<GappsStatus, ClientError>;

    /// Whether the first setup ([`crate::first_setup`]) is to be shown to the caller now.
    fn first_setup_due(&mut self) -> Result<bool, ClientError>;

    /// Says that the caller finished the first setup or put it off, so it does not come again.
    fn finish_first_setup(&mut self) -> Result<(), ClientError>;

    /// Installs the app `package` of the caller's Android again with its native code for
    /// arm64-v8a (`on`) or x86_64, keeping its data unless `erase_data`, and says how it went.
    fn set_run_as_arm(
        &mut self,
        package: &str,
        on: bool,
        erase_data: bool,
    ) -> Result<RunAsArmOutcome, ClientError>;

    /// Sets how far one app may elevate to root: "off", "ask" or "remember".
    /// Returns the level as it stands now and a message. Moving an app to "remember" needs
    /// the caller to be an administrator, as turning the whole feature on does. A caller who is
    /// not one waits for an administrator to answer the host's prompt, which may stay open for
    /// minutes while a screen reader reads it out, so the answer is awaited at least as long
    /// as su would wait for it.
    fn set_app_root(
        &mut self,
        package: &str,
        level: &str,
    ) -> Result<types::AppRootResult, ClientError>;

    /// The program an app's window runs from. An empty one: it has none of its own, and `why` says
    /// why.
    fn open_app_program(&mut self, package: &str) -> Result<types::OpenedAppProgram, ClientError>;

    /// [`Self::open_app_program`] for a window that opens now, with the process it is to be a child
    /// of. That one stays until [`Self::join_app`] on this same connection, or its end.
    fn open_app_window(&mut self, package: &str) -> Result<types::OpenedAppProgram, ClientError>;

    /// Says that the process `process` of this user's is the one of `package`'s windows. Returns
    /// whether the app's other processes are shown with it.
    fn join_app(&mut self, package: &str, process: u32) -> Result<bool, ClientError>;

    /// Says that every shortcut of the user's to `package` runs the program of its present name.
    fn app_shortcuts_followed(&mut self, package: &str) -> Result<(), ClientError>;

    /// Opens or closes a port of an app at the host's localhost, as `set` says.
    fn set_guest_port(&mut self, set: types::SetGuestPort) -> Result<(), ClientError>;

    /// Sets the computer's install policy: `mode` and the whole `allowlist`. Loosening it waits
    /// for one administrator approval when the caller is not an administrator, so the answer is
    /// awaited as long as su would wait. The error says why it was refused.
    fn set_install_policy(
        &mut self,
        policy: &crate::install_policy::InstallPolicy,
    ) -> Result<(), ClientError>;

    /// Sets how `account`'s root requests are approved: "admin" or "owner"; the caller's own
    /// when `account` is empty. Switching to "owner" waits for one administrator approval when
    /// the caller is not an administrator, so the answer is awaited as long as su would wait.
    fn set_root_approval(&mut self, mode: &str, account: &str) -> Result<(), ClientError>;

    /// Installs the APK called `name`, of `size` bytes read from `content`, in the caller's
    /// Android, and returns how the install ended: a refusal by Android is an outcome, not an
    /// error. An error means the APK did not get there. The connection ends with the install,
    /// so the client is used up.
    fn install_apk(
        self,
        name: &str,
        size: u64,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, ClientError>;

    /// Installs an APK as [`install_apk`](Self::install_apk) does, saying which native
    /// libraries it holds ([`crate::apk::ApkFile::native_libraries`]), from which the service
    /// chooses the ABI it is installed for.
    fn install_apk_with_libraries(
        self,
        name: &str,
        size: u64,
        libraries: &NativeLibraries,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, ClientError>;

    /// Installs an app made of several files in the caller's Android: `parts` names them, and
    /// their bytes are read from `content` one after another, in that order. `name` is the
    /// bundle they come from, and `libraries` the native libraries of its APKs among the
    /// parts, together. Otherwise as [`install_apk`](Self::install_apk).
    fn install_parts(
        self,
        name: &str,
        parts: &[InstallPart],
        libraries: &NativeLibraries,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, ClientError>;

    /// What the caller's Android has installed of `package`, if anything. Android must be
    /// running.
    fn package_state(&mut self, package: &str) -> Result<Option<InstalledPackage>, ClientError>;
}

impl AndroidClient for HostApiClient {
    fn android_settings(&mut self) -> Result<SettingsReport, ClientError> {
        self.settings_wire().map(settings_from_wire)
    }

    fn set_android_settings(&mut self, settings: &Settings) -> Result<SettingsReport, ClientError> {
        self.set_settings_wire(settings, &super::SETTINGS_WIRE)
            .map(settings_from_wire)
    }

    fn arm_translation(&mut self) -> Result<ArmTranslationStatus, ClientError> {
        let body = request::Body::GetArmTranslation(types::GetArmTranslation {});
        match self.exchange(body, self.timeout())? {
            response::Body::ArmTranslation(status) => Ok(ArmTranslationStatus::from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where ARM translation stands".into(),
            )),
        }
    }

    fn remove_arm_translation(&mut self) -> Result<ArmTranslationStatus, ClientError> {
        let body = request::Body::RemoveArmTranslation(types::RemoveArmTranslation {});
        match self.exchange(body, INSTALL_ANSWER_WAIT)? {
            response::Body::ArmTranslation(status) => Ok(ArmTranslationStatus::from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where ARM translation stands".into(),
            )),
        }
    }

    fn install_arm_translation(
        mut self,
        package: &Package,
        size: u64,
        sha256: &[u8],
        content: &mut dyn Read,
    ) -> Result<ArmTranslationStatus, ClientError> {
        let id = self.next_id();
        let body = request::Body::InstallArmTranslation(types::InstallArmTranslation {
            package: Some(package_to_wire(package)),
            size,
            sha256: sha256.to_vec(),
        });
        match self.exchange(body, self.timeout())? {
            response::Body::Done(_) => {}
            _ => {
                return Err(ClientError::Malformed(
                    "expected the answer that the package is taken".into(),
                ))
            }
        }
        let mut left = size;
        let mut piece = vec![0u8; apk::LOCAL_CHUNK_BYTES];
        while left > 0 {
            let length = left.min(piece.len() as u64) as usize;
            if let Err(error) = content.read_exact(&mut piece[..length]) {
                self.close();
                return Err(ClientError::Service {
                    code: ErrorCode::InstallRefused,
                    detail: format!("the package's image could not be read: {error}"),
                });
            }
            // A service that has answered already closes the connection; its answer is still
            // there to read.
            let chunk = Body::ApkChunk(types::ApkChunk {
                data: piece[..length].to_vec(),
            });
            if self.send_frame(chunk).is_err() {
                break;
            }
            left -= length as u64;
        }
        match self.answer(id, INSTALL_ANSWER_WAIT)? {
            response::Body::ArmTranslation(status) => Ok(ArmTranslationStatus::from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where ARM translation stands".into(),
            )),
        }
    }

    fn gapps(&mut self) -> Result<GappsStatus, ClientError> {
        let body = request::Body::GetGapps(types::GetGapps {});
        match self.exchange(body, GAPPS_ANSWER_WAIT)? {
            response::Body::Gapps(status) => Ok(GappsStatus::from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where Google Play stands".into(),
            )),
        }
    }

    fn widevine(&mut self) -> Result<WidevineStatus, ClientError> {
        let body = request::Body::GetWidevine(types::GetWidevine {});
        match self.exchange(body, self.timeout())? {
            response::Body::Widevine(status) => Ok(widevine_from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where Widevine stands".into(),
            )),
        }
    }

    fn remove_widevine(&mut self) -> Result<WidevineStatus, ClientError> {
        let body = request::Body::RemoveWidevine(types::RemoveWidevine {});
        match self.exchange(body, INSTALL_ANSWER_WAIT)? {
            response::Body::Widevine(status) => Ok(widevine_from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where Widevine stands".into(),
            )),
        }
    }

    fn install_widevine(
        mut self,
        package: &WidevinePackage,
        content: &mut dyn Read,
    ) -> Result<WidevineStatus, ClientError> {
        let id = self.next_id();
        let body = request::Body::InstallWidevine(types::InstallWidevine {
            package: Some(widevine_package_to_wire(package)),
        });
        match self.exchange(body, self.timeout())? {
            response::Body::Done(_) => {}
            _ => {
                return Err(ClientError::Malformed(
                    "expected the answer that the module is taken".into(),
                ))
            }
        }
        let mut left = package.size;
        let mut piece = vec![0u8; apk::LOCAL_CHUNK_BYTES];
        while left > 0 {
            let length = left.min(piece.len() as u64) as usize;
            if let Err(error) = content.read_exact(&mut piece[..length]) {
                self.close();
                return Err(ClientError::Service {
                    code: ErrorCode::InstallRefused,
                    detail: format!("the module could not be read: {error}"),
                });
            }
            let chunk = Body::ApkChunk(types::ApkChunk {
                data: piece[..length].to_vec(),
            });
            if self.send_frame(chunk).is_err() {
                break;
            }
            left -= length as u64;
        }
        match self.answer(id, INSTALL_ANSWER_WAIT)? {
            response::Body::Widevine(status) => Ok(widevine_from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where Widevine stands".into(),
            )),
        }
    }

    fn remove_gapps_kind(&mut self, kind: gapps::Kind) -> Result<GappsStatus, ClientError> {
        let body = request::Body::RemoveGapps(types::RemoveGapps {
            kind: kind_to_wire(kind) as i32,
        });
        match self.exchange(body, INSTALL_ANSWER_WAIT)? {
            response::Body::Gapps(status) => Ok(GappsStatus::from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where Google Play stands".into(),
            )),
        }
    }

    fn first_setup_due(&mut self) -> Result<bool, ClientError> {
        let wait = self.timeout();
        match self.exchange(request::Body::GetFirstSetup(types::GetFirstSetup {}), wait)? {
            response::Body::FirstSetup(first) => Ok(first.due),
            _ => Err(ClientError::Malformed(
                "expected whether the first setup is due".into(),
            )),
        }
    }

    fn finish_first_setup(&mut self) -> Result<(), ClientError> {
        let wait = self.timeout();
        let body = request::Body::FinishFirstSetup(types::FinishFirstSetup {});
        match self.exchange(body, wait)? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the first setup to be recorded as seen".into(),
            )),
        }
    }

    fn install_gapps_while(
        mut self,
        kind: gapps::Kind,
        progress: &mut dyn FnMut(gapps::Progress) -> bool,
    ) -> Result<GappsStatus, ClientError> {
        let id = self.send_request(request::Body::InstallGapps(types::InstallGapps {
            kind: kind_to_wire(kind) as i32,
        }))?;
        loop {
            match self.answer(id, INSTALL_ANSWER_WAIT)? {
                response::Body::GappsProgress(news) => {
                    if let Some(news) = gapps_progress_from_wire(&news) {
                        if !progress(news) {
                            self.close();
                            return Err(ClientError::Transport(TransportError::Closed));
                        }
                    }
                }
                response::Body::Gapps(status) => return Ok(GappsStatus::from_wire(status)),
                _ => {
                    return Err(ClientError::Malformed(
                        "expected news of the install or where Google Play stands".into(),
                    ))
                }
            }
        }
    }

    fn set_run_as_arm(
        &mut self,
        package: &str,
        on: bool,
        erase_data: bool,
    ) -> Result<RunAsArmOutcome, ClientError> {
        match self.exchange(
            request::Body::SetRunAsArm(types::SetRunAsArm {
                package_name: package.to_string(),
                on,
                erase_data,
            }),
            self.timeout()
                .max(native_abi::REINSTALL_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::RunAsArmResult(result) => Ok(RunAsArmOutcome::from_wire(result)),
            _ => Err(ClientError::Malformed(
                "expected how installing the app again went".into(),
            )),
        }
    }

    fn set_app_root(
        &mut self,
        package: &str,
        level: &str,
    ) -> Result<types::AppRootResult, ClientError> {
        match self.exchange(
            request::Body::SetAppRoot(types::SetAppRoot {
                package_name: package.to_string(),
                level: level.to_string(),
            }),
            self.timeout().max(crate::root_elevation::ANSWER_TIMEOUT),
        )? {
            response::Body::AppRootResult(result) => Ok(result),
            _ => Err(ClientError::Malformed(
                "expected how setting the app's root level went".into(),
            )),
        }
    }

    fn open_app_program(&mut self, package: &str) -> Result<types::OpenedAppProgram, ClientError> {
        open_app_program(self, package, false)
    }

    fn open_app_window(&mut self, package: &str) -> Result<types::OpenedAppProgram, ClientError> {
        open_app_program(self, package, true)
    }

    fn join_app(&mut self, package: &str, process: u32) -> Result<bool, ClientError> {
        let join = types::JoinApp {
            package_name: package.to_owned(),
            process_id: process,
        };
        match self.exchange(request::Body::JoinApp(join), self.timeout())? {
            response::Body::JoinedApp(joined) => Ok(joined.together),
            _ => Err(ClientError::Malformed(
                "expected whether the app's processes are shown with it".into(),
            )),
        }
    }

    fn app_shortcuts_followed(&mut self, package: &str) -> Result<(), ClientError> {
        let followed = types::AppShortcutsFollowed {
            package_name: package.to_owned(),
        };
        match self.exchange(
            request::Body::AppShortcutsFollowed(followed),
            self.timeout(),
        )? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the earlier programs to be gone".into(),
            )),
        }
    }

    fn set_guest_port(&mut self, set: types::SetGuestPort) -> Result<(), ClientError> {
        match self.exchange(request::Body::SetGuestPort(set), self.timeout())? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the port to be opened or closed".into(),
            )),
        }
    }

    fn set_install_policy(
        &mut self,
        policy: &crate::install_policy::InstallPolicy,
    ) -> Result<(), ClientError> {
        match self.exchange(
            request::Body::SetInstallPolicy(types::SetInstallPolicy {
                mode: policy.mode.code().to_string(),
                allowlist: policy.allowlist_text(),
            }),
            self.timeout().max(crate::root_elevation::ANSWER_TIMEOUT),
        )? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the install policy to be set".into(),
            )),
        }
    }

    fn set_root_approval(&mut self, mode: &str, account: &str) -> Result<(), ClientError> {
        match self.exchange(
            request::Body::SetRootApproval(types::SetRootApproval {
                mode: mode.to_string(),
                account: account.to_string(),
            }),
            self.timeout().max(crate::root_elevation::ANSWER_TIMEOUT),
        )? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the root approval mode to be set".into(),
            )),
        }
    }

    fn install_apk(
        self,
        name: &str,
        size: u64,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, ClientError> {
        self.install_apk_with_libraries(name, size, &NativeLibraries::new(), content)
    }

    fn install_apk_with_libraries(
        self,
        name: &str,
        size: u64,
        libraries: &NativeLibraries,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, ClientError> {
        install(self, name, size, libraries, &[], content)
    }

    fn install_parts(
        self,
        name: &str,
        parts: &[InstallPart],
        libraries: &NativeLibraries,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, ClientError> {
        let size = parts.iter().map(|part| part.size).sum();
        install(self, name, size, libraries, parts, content)
    }

    fn package_state(&mut self, package: &str) -> Result<Option<InstalledPackage>, ClientError> {
        match self.exchange(
            request::Body::GetPackage(types::GetPackage {
                package_name: package.to_string(),
            }),
            self.timeout()
                .max(PACKAGE_QUERY_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::PackageState(state) => Ok(InstalledPackage::from_wire(state)),
            _ => Err(ClientError::Malformed(
                "expected what Android has of the package".into(),
            )),
        }
    }
}

fn open_app_program(
    client: &mut HostApiClient,
    package: &str,
    for_window: bool,
) -> Result<types::OpenedAppProgram, ClientError> {
    let open = types::OpenAppProgram {
        package_name: package.to_owned(),
        for_window,
    };
    let timeout = client.timeout();
    match client.exchange(request::Body::OpenAppProgram(open), timeout)? {
        response::Body::OpenedAppProgram(opened) => Ok(opened),
        _ => Err(ClientError::Malformed("expected the app's program".into())),
    }
}

fn install(
    mut client: HostApiClient,
    name: &str,
    size: u64,
    libraries: &NativeLibraries,
    parts: &[InstallPart],
    content: &mut dyn Read,
) -> Result<InstallOutcome, ClientError> {
    let id = client.next_id();
    match client.exchange(
        request::Body::InstallApk(types::InstallApk {
            name: name.to_string(),
            size,
            native_libraries: libraries.to_wire(),
            parts: parts.iter().map(InstallPart::to_wire).collect(),
        }),
        client.timeout(),
    )? {
        response::Body::Done(_) => {}
        _ => {
            return Err(ClientError::Malformed(
                "expected the answer that the APK is taken".into(),
            ))
        }
    }
    let mut left = size;
    let mut piece = vec![0u8; apk::LOCAL_CHUNK_BYTES];
    let mut failed = None;
    while left > 0 {
        let length = left.min(piece.len() as u64) as usize;
        if let Err(error) = content.read_exact(&mut piece[..length]) {
            failed = Some(error);
            break;
        }
        // A service that has answered already (Android refused the APK before the end)
        // closes the connection; its answer is still there to read.
        if client
            .send_frame(Body::ApkChunk(types::ApkChunk {
                data: piece[..length].to_vec(),
            }))
            .is_err()
        {
            break;
        }
        left -= length as u64;
    }
    if let Some(error) = failed {
        client.close();
        return Err(ClientError::Service {
            code: ErrorCode::InstallRefused,
            detail: format!("the APK could not be read: {error}"),
        });
    }
    match client.answer(id, INSTALL_ANSWER_WAIT)? {
        response::Body::InstallResult(result) => Ok(InstallOutcome::from_wire(result)),
        _ => Err(ClientError::Malformed(
            "expected how the install ended".into(),
        )),
    }
}
