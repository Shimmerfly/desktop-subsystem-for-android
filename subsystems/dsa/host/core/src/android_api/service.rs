//! The Android part of the local API's service: the requests only Android answers (APK
//! installs, ARM translation, Google Play, Widevine, root elevation and approval, the install
//! policy, package queries), what it adds to the settings, and the upkeep of each boot's
//! add-ons. The service hands it what it does not answer itself ([`GuestApi`]).

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_protocol::host_api::types::{
    self, envelope::Body, request, response, Envelope, ErrorCode, Request, Response,
};
use dsa_protocol::host_api::{decode, send};
use dsa_transport::local::Peer;
use dsa_transport::{Connection, Stop};

use crate::adb_discovery::AutoConnectState;
use crate::addon_disk::{Addon, AddonDisk};
use crate::alt_stores::{self, PlayPackages};
use crate::android_settings::{AndroidMachineOptions, AndroidOptionsOf, AndroidSettings};
use crate::apk::{self, InstallPart, InstalledPackage};
use crate::arm_translation::{self, GuestArmTranslation, Package};
use crate::data_reset::{UserDataReset, RESET_STOP_WAIT};
use crate::device_identity::{ComputerSource, DeviceIdentityStore};
use crate::gapps::{self, GappsPackage, GuestGapps, Kind};
use crate::host_api::{
    error, installed_of, not_a_package, now_stamp, on_off, GuestApi, GuestSettingsWire,
    HostApiService, HostLogs, ImageBuildSource, LogReaders, PolicyFollower, UserAndroid,
};
use crate::memory::HostMemory;

use crate::host_api::MEMORY_WAIT;
use crate::native_abi::{self, NativeLibraries};
use crate::session::SessionState;
use crate::settings::{MachineSettings, Settings, SettingsStore};
use crate::tasks::TaskRequestError;
use crate::update::service::CheckTurns;
use crate::widevine::{self, WidevineStatus};

use super::wire::{
    gapps_progress_to_wire, kind_from_wire, package_from_wire, widevine_package_from_wire,
    widevine_to_wire, ArmTranslationStatus, GappsStatus,
};
use super::{AndroidParts, AndroidUser, InstallError, LeftImage};

/// The Android part of the local API's service, which the service hands the requests only
/// Android answers ([`HostApiService::with_guest`]). The builders of [`AndroidService`] set it
/// up.
pub struct AndroidApi {
    /// Finds the Android part of each user's guest.
    pub(super) android_parts: AndroidParts,
    /// Says whether the computer's authorization service keeps no record of the approving
    /// administrator at its default settings; reported with the settings.
    root_approver_unrecorded: Option<ApproverRecordSource>,
    /// Where Google Play is downloaded from, and where it is made ready.
    gapps: Option<Arc<gapps::Source>>,
    /// Where each user's add-on disk is.
    addon_disks: Option<AddonDiskSource>,
    /// Held while one change to a user's add-ons is made (an install, a removal, or what a boot
    /// needs done for them), so a boot's upkeep never takes an image another change just put on
    /// the add-on disk for one it must remove.
    addon_change: AddonChanges,
    /// The boot of each user's Android that ran when their Google apps image was last replaced (an
    /// install, or a boot's upkeep making it again), so the status says that Android must start
    /// again before the new image applies, even when it has Google's apps laid over already.
    gapps_replaced: Mutex<HashMap<String, u64>>,
    /// The users whose Google apps image this service tried to make again at a boot
    /// ([`gapps::Upkeep::Rebuild`], [`gapps::Upkeep::ReplaceServices`]) and could not, and how
    /// that went: their status then says so, and a refused one is not tried again (downloading
    /// the builds again at every boot) until the service starts again. An install or a removal
    /// clears it.
    gapps_rebuild_failed: Mutex<HashMap<String, GappsRebuildFailed>>,
    /// How long a user's image waits before the builds are downloaded again when they could
    /// not be ([`GAPPS_RETRY`]).
    gapps_retry: Duration,
    /// The users whose Google apps image is being made again on a thread of its own
    /// ([`start_gapps_work`](Self::start_gapps_work)), so a later boot does not start a
    /// second one.
    gapps_rebuilding: Mutex<HashSet<String>>,
    /// Rung once a try at making a user's Google apps image again is recorded (a download
    /// that failed) and once the thread making it ends, for whoever asked
    /// ([`AndroidService::ring_on_gapps_rebuild`]); nobody does in a real run.
    gapps_rebuild_told: crate::queue::Bells,
    /// The turns of the update checks, in which microG is looked for too. Without them, as where a
    /// configuration updates nothing, a newer one comes when the user installs microG again.
    update_turns: Option<Arc<CheckTurns>>,
    /// The last look for a newer microG, by user.
    microg_looks: Mutex<HashMap<String, MicrogLook>>,
    /// The default ARM translation package of the image each user's Android starts from.
    default_arm_translation: Option<DefaultArmTranslationSource>,
    /// Measures the host processes of each user's Android for `dsa memory`.
    pub(super) host_memory: Option<Arc<dyn HostMemory>>,
    /// How long `dsa memory` waits for the fresh report it asks Android for.
    pub(super) memory_wait: Duration,
    /// The host's logs that go in a user's diagnostics, by user.
    pub(super) host_logs: Option<HostLogs>,
    /// Gives a caller logd's reader connection of its Android, where its kernel is a program of
    /// this host. Without it every Android's log comes through the service.
    pub(super) log_readers: Option<LogReaders>,
    /// Where each user's device identity is kept, and what the image's build says.
    pub(super) identities: Option<(Arc<dyn DeviceIdentityStore>, ImageBuildSource)>,
    /// Reads what the computer says it is, for the identity's defaults; without it they are
    /// DSA's own.
    pub(super) computer: Option<ComputerSource>,
    /// What puts a fresh data disk in place of a user's, for a data reset.
    pub(super) data_reset: Option<Arc<dyn UserDataReset>>,
    /// How long a data reset waits for the user's Android to stop.
    pub(super) data_reset_wait: Duration,
    /// Which Android version runs, and choosing another.
    pub(super) versions: Option<Arc<dyn crate::update::versions::AndroidVersions>>,
    /// The controllers each user's window manager sees, for the Games page.
    pub(super) gamepad_hub: crate::gamepads::GamepadHub,
    /// The connections that watch each user's key maps.
    pub(super) key_map_watchers: super::games::Watchers,
    /// The presses of `dsa key` that wait for the window manager's answer, and whether a
    /// window manager of each user watches the tasks.
    pub(super) key_presses: super::games::KeyPresses,
    /// The connections that watch each user's controllers for the Games page.
    pub(super) gamepad_watchers: super::games::Watchers,
}

/// A look for a newer microG than a user's Android has.
struct MicrogLook {
    /// The turn of the update checks it was for.
    turn: u64,
    /// The boot it was made in.
    boot: Option<u64>,
    /// The release could not be read or downloaded: the user's next boot looks again, without
    /// waiting for the next turn.
    failed: bool,
}

/// Lets one change to a user's add-ons be made at a time, and tells whoever waits for the next
/// one's end.
#[derive(Default)]
struct AddonChanges {
    made: Mutex<()>,
    /// Rung at each change's end, and when the service goes.
    ended: crate::queue::Bells,
}

impl AddonChanges {
    /// Waits for the change under way, if any, and begins one.
    fn begin(&self) -> AddonChange<'_> {
        AddonChange {
            held: Some(self.made.lock().unwrap_or_else(|e| e.into_inner())),
            ended: &self.ended,
        }
    }

    /// Begins a boot's upkeep, unless a change is under way: its end rings the bells. An upkeep
    /// rings none, since only the thread that runs it waits for them.
    fn begin_upkeep(&self) -> Option<std::sync::MutexGuard<'_, ()>> {
        match self.made.try_lock() {
            Ok(held) => Some(held),
            Err(std::sync::TryLockError::Poisoned(held)) => Some(held.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }
}

impl Drop for AddonChanges {
    fn drop(&mut self) {
        self.ended.ring();
    }
}

/// A change to a user's add-ons under way, until it is dropped.
struct AddonChange<'a> {
    held: Option<std::sync::MutexGuard<'a, ()>>,
    ended: &'a crate::queue::Bells,
}

impl Drop for AddonChange<'_> {
    fn drop(&mut self) {
        // Let go first: whoever hears of the end begins the next.
        self.held.take();
        self.ended.ring();
    }
}

impl Default for AndroidApi {
    fn default() -> AndroidApi {
        AndroidApi {
            android_parts: AndroidParts::default(),
            root_approver_unrecorded: None,
            gapps: None,
            addon_disks: None,
            addon_change: AddonChanges::default(),
            gapps_replaced: Mutex::new(HashMap::new()),
            gapps_rebuild_failed: Mutex::new(HashMap::new()),
            gapps_retry: GAPPS_RETRY,
            gapps_rebuilding: Mutex::new(HashSet::new()),
            gapps_rebuild_told: Default::default(),
            update_turns: None,
            microg_looks: Mutex::new(HashMap::new()),
            default_arm_translation: None,
            host_memory: None,
            memory_wait: MEMORY_WAIT,
            host_logs: None,
            log_readers: None,
            identities: None,
            computer: None,
            data_reset: None,
            data_reset_wait: RESET_STOP_WAIT,
            versions: None,
            gamepad_hub: crate::gamepads::GamepadHub::default(),
            key_map_watchers: super::games::Watchers::default(),
            key_presses: super::games::KeyPresses::default(),
            gamepad_watchers: super::games::Watchers::default(),
        }
    }
}

/// A local API service with Android's part plugged in: what each platform serves.
pub fn service(
    androids: Arc<dyn crate::host_api::UserGuests<dyn UserAndroid>>,
    build: &str,
) -> HostApiService {
    HostApiService::new(androids, build).with_guest(AndroidApi::default())
}

/// Sets up the Android part of a service while it is built. Each builder plugs the part in
/// when the service has none yet.
pub trait AndroidService {
    /// Also finds the Android part of a guest whose [`UserGuest::guest_part`] is a `T`, as a
    /// test's fake Android is.
    ///
    /// [`UserGuest::guest_part`]: crate::host_api::UserGuest::guest_part
    fn with_android_part<T: AndroidUser + 'static>(self) -> HostApiService;

    /// Reports the default ARM translation package of the image each user's Android starts
    /// from, as `source` gives it, which their Android uses while they have installed none.
    fn with_default_arm_translation(self, source: DefaultArmTranslationSource) -> HostApiService;

    /// Installs Google Play for users who ask, downloading it through `source`.
    fn with_gapps(self, source: gapps::Source) -> HostApiService;

    /// Looks for a newer microG in the `turns` of the update checks, for each user whose Android has
    /// microG as a part of its system.
    fn with_update_turns(self, turns: Arc<CheckTurns>) -> HostApiService;

    /// Waits `wait`, not [`GAPPS_RETRY`], before downloading again the builds a user's Google
    /// apps image is made again from, when they could not be downloaded.
    fn with_gapps_retry(self, wait: Duration) -> HostApiService;

    /// Rings `bell` once a try at making a user's Google apps image again could not download
    /// the builds and says so, and once the thread making it ends, with the image, the record
    /// and the downloads as it left them. What waits for that sleeps until then.
    fn ring_on_gapps_rebuild(&self, bell: &crate::queue::Bell);

    /// Keeps each user's add-ons (the Google apps, an ARM translation package) on the add-on
    /// disk `source` names, which the platform attaches to their VM read only.
    fn with_addon_disks(self, source: AddonDiskSource) -> HostApiService;

    /// Reports with the settings whether the computer's authorization service keeps no
    /// record of the approving administrator, as `source` says.
    fn with_approver_record(self, source: ApproverRecordSource) -> HostApiService;

    /// Lets users see the Android version and choose another through `versions`.
    fn with_android_versions(
        self,
        versions: Arc<dyn crate::update::versions::AndroidVersions>,
    ) -> HostApiService;

    /// Resets a user's Android data with `reset`, which puts a fresh data disk in place of
    /// theirs once their Android has stopped.
    fn with_data_reset(self, reset: Arc<dyn UserDataReset>) -> HostApiService;

    /// Waits at most `wait` for a user's Android to stop before a data reset gives up.
    fn with_data_reset_wait(self, wait: Duration) -> HostApiService;

    /// Keeps each user's device identity in `store`; `build` says what the image's own build
    /// is, for the values the user did not choose.
    fn with_device_identities(
        self,
        store: Arc<dyn DeviceIdentityStore>,
        build: ImageBuildSource,
    ) -> HostApiService;

    /// Takes the defaults of the device identity from what `computer` reads: the computer's
    /// manufacturer, brand, model, model name, name and chip.
    fn with_computer_identity(self, computer: ComputerSource) -> HostApiService;

    /// Puts the host log files `host_logs` names for a user in that user's diagnostics.
    fn with_host_logs(self, host_logs: HostLogs) -> HostApiService;

    /// Gives a caller logd's reader connection of its Android through `log_readers`, so the
    /// caller reads the log from logd itself.
    fn with_log_readers(self, log_readers: LogReaders) -> HostApiService;

    /// Measures the host processes of each user's Android with `host_memory`, for
    /// `dsa memory`.
    fn with_host_memory(self, host_memory: Arc<dyn HostMemory>) -> HostApiService;

    /// Waits at most `wait` for the fresh memory report `dsa memory` asks Android for.
    fn with_memory_wait(self, wait: Duration) -> HostApiService;
}

/// `service` with its Android part set up by `set`, plugged in first when it has none.
fn with_android(mut service: HostApiService, set: impl FnOnce(&mut AndroidApi)) -> HostApiService {
    if service.guest::<AndroidApi>().is_none() {
        service = service.with_guest(AndroidApi::default());
    }
    if let Some(android) = service.guest_mut::<AndroidApi>() {
        set(android);
    }
    service
}

impl AndroidService for HostApiService {
    fn with_android_part<T: AndroidUser + 'static>(self) -> HostApiService {
        with_android(self, |android| {
            android.android_parts = std::mem::take(&mut android.android_parts).with::<T>()
        })
    }

    fn with_default_arm_translation(self, source: DefaultArmTranslationSource) -> HostApiService {
        with_android(self, |android| {
            android.default_arm_translation = Some(source)
        })
    }

    fn with_gapps(self, source: gapps::Source) -> HostApiService {
        with_android(self, |android| android.gapps = Some(Arc::new(source)))
    }

    fn with_update_turns(self, turns: Arc<CheckTurns>) -> HostApiService {
        with_android(self, |android| android.update_turns = Some(turns))
    }

    fn with_gapps_retry(self, wait: Duration) -> HostApiService {
        with_android(self, |android| android.gapps_retry = wait)
    }

    fn ring_on_gapps_rebuild(&self, bell: &crate::queue::Bell) {
        if let Some(android) = self.guest::<AndroidApi>() {
            android.gapps_rebuild_told.add(bell.clone());
        }
    }

    fn with_addon_disks(self, source: AddonDiskSource) -> HostApiService {
        with_android(self, |android| android.addon_disks = Some(source))
    }

    fn with_approver_record(self, source: ApproverRecordSource) -> HostApiService {
        with_android(self, |android| {
            android.root_approver_unrecorded = Some(source)
        })
    }

    fn with_android_versions(
        self,
        versions: Arc<dyn crate::update::versions::AndroidVersions>,
    ) -> HostApiService {
        with_android(self, |android| android.versions = Some(versions))
    }

    fn with_data_reset(self, reset: Arc<dyn UserDataReset>) -> HostApiService {
        with_android(self, |android| android.data_reset = Some(reset))
    }

    fn with_data_reset_wait(self, wait: Duration) -> HostApiService {
        with_android(self, |android| android.data_reset_wait = wait)
    }

    fn with_device_identities(
        self,
        store: Arc<dyn DeviceIdentityStore>,
        build: ImageBuildSource,
    ) -> HostApiService {
        with_android(self, |android| android.identities = Some((store, build)))
    }

    fn with_computer_identity(self, computer: ComputerSource) -> HostApiService {
        with_android(self, |android| android.computer = Some(computer))
    }

    fn with_host_logs(self, host_logs: HostLogs) -> HostApiService {
        with_android(self, |android| android.host_logs = Some(host_logs))
    }

    fn with_log_readers(self, log_readers: LogReaders) -> HostApiService {
        with_android(self, |android| android.log_readers = Some(log_readers))
    }

    fn with_host_memory(self, host_memory: Arc<dyn HostMemory>) -> HostApiService {
        with_android(self, |android| android.host_memory = Some(host_memory))
    }

    fn with_memory_wait(self, wait: Duration) -> HostApiService {
        with_android(self, |android| android.memory_wait = wait)
    }
}

impl GuestApi<dyn UserAndroid> for AndroidApi {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn serve(&self, service: &Arc<HostApiService>, stop: &Stop) {
        // Nothing uses the Google Play folders yet: what a stopped run left there goes, and so do
        // the packages a DSA from before kept.
        if let Some(source) = &self.gapps {
            source.remove_leftovers();
        }
        if (self.gapps.is_some() || self.addon_disks.is_some())
            && service.settings_store().is_some()
        {
            let (service, stop) = (Arc::downgrade(service), stop.clone());
            if let Err(error) = thread::Builder::new()
                .name("dsa-addon-upkeep".into())
                .spawn(move || addon_upkeep_loop(service, stop))
            {
                eprintln!("add-ons: cannot look after the add-ons of each boot: {error}");
            }
        }
    }

    fn serve_request(
        &self,
        service: &HostApiService,
        connection: Box<dyn Connection>,
        peer: &Peer,
        request: Request,
    ) -> Option<(Box<dyn Connection>, Response)> {
        let id = request.id;
        let body = match request.body {
            Some(request::Body::InstallApk(install)) => {
                self.install_apk(service, connection, peer, id, install);
                return None;
            }
            Some(request::Body::InstallArmTranslation(install)) => {
                self.install_arm_translation(service, connection, peer, id, install);
                return None;
            }
            Some(request::Body::InstallGapps(install)) => {
                let kind = kind_from_wire(install.kind);
                self.install_gapps(service, connection, peer, id, kind);
                return None;
            }
            Some(request::Body::InstallWidevine(install)) => {
                self.install_widevine(service, connection, peer, id, install);
                return None;
            }
            Some(request::Body::SetRunAsArm(set)) => self.set_run_as_arm(service, peer, set),
            Some(request::Body::SetAppRoot(set)) => self.set_app_root(service, peer, set),
            Some(request::Body::SetGuestPort(set)) => self.set_guest_port(service, peer, set),
            Some(request::Body::OpenAppProgram(open)) if open.for_window => {
                return self.open_window(service, connection, peer, id, &open.package_name);
            }
            Some(request::Body::JoinApp(join)) => self.join_app(service, peer, &join),
            Some(request::Body::OpenAppProgram(open)) => {
                self.with_programs(service, peer, |programs| {
                    let made = programs.window_program(&open.package_name);
                    let (program, why) = match made {
                        Ok(program) => (program, String::new()),
                        Err(why) => (Default::default(), why),
                    };
                    response::Body::OpenedAppProgram(types::OpenedAppProgram {
                        program: program.program,
                        icon: program.icon,
                        why,
                        ..Default::default()
                    })
                })
            }
            Some(request::Body::AppShortcutsFollowed(followed)) => {
                self.with_programs(service, peer, |programs| {
                    match programs.shortcuts_followed(&followed.package_name) {
                        Ok(()) => response::Body::Done(types::Done {}),
                        Err(why) => error(ErrorCode::Unavailable, why),
                    }
                })
            }
            Some(request::Body::SetRootApproval(set)) => self.set_root_approval(service, peer, set),
            Some(request::Body::SetInstallPolicy(set)) => {
                self.set_install_policy(service, peer, set)
            }
            Some(request::Body::GetArmTranslation(_)) => self.get_arm_translation(service, peer),
            Some(request::Body::RemoveArmTranslation(_)) => {
                self.remove_arm_translation(service, peer)
            }
            Some(request::Body::GetFirstSetup(_)) => match service.settings_store() {
                Some((store, _)) => response::Body::FirstSetup(types::FirstSetup {
                    due: crate::first_setup::due(&**store, &peer.user),
                }),
                None => HostApiService::no_settings(),
            },
            Some(request::Body::FinishFirstSetup(_)) => match service.settings_store() {
                Some((store, _)) => match crate::first_setup::seen(&**store, &peer.user) {
                    Ok(()) => response::Body::Done(types::Done {}),
                    Err(why) => error(ErrorCode::Unavailable, why),
                },
                None => HostApiService::no_settings(),
            },
            Some(request::Body::GetGapps(_)) => self.get_gapps(service, peer),
            Some(request::Body::RemoveGapps(remove)) => {
                self.remove_gapps(service, peer, kind_from_wire(remove.kind))
            }
            Some(request::Body::GetWidevine(_)) => self.get_widevine(service, peer),
            Some(request::Body::RemoveWidevine(_)) => self.remove_widevine(service, peer),
            Some(request::Body::GetPackage(get)) => {
                self.package_state(service, peer, &get.package_name)
            }
            body => return self.serve_host_request(service, connection, peer, id, body),
        };
        Some((
            connection,
            Response {
                id,
                body: Some(body),
            },
        ))
    }

    fn valid_app_name(&self, name: &str) -> bool {
        apk::valid_package_name(name)
    }

    fn window_manager_watching(&self, user: &str, watching: bool) {
        if watching {
            self.key_presses.join(user);
        } else {
            self.key_presses.leave(user);
        }
    }

    // What GetAndroidVersions would answer `peer` now; `None` where this service keeps no
    // images or cannot read them.
    fn versions_now(
        &self,
        service: &HostApiService,
        peer: &Peer,
    ) -> Option<types::AndroidVersions> {
        match self.android_versions(service, peer, None) {
            response::Body::AndroidVersions(versions) => Some(versions),
            _ => None,
        }
    }

    fn fill_apps(
        &self,
        service: &HostApiService,
        user: &str,
        installed: &mut types::InstalledApps,
    ) {
        self.fill_app_root(service, user, installed);
    }

    fn settings_wire(&self) -> &dyn GuestSettingsWire {
        &super::SETTINGS_WIRE
    }

    fn settings_said(&self, settings: &Settings) -> Vec<(&'static str, String)> {
        let android = settings.android();
        vec![
            (
                "clipboard",
                format!("links in Android {}", on_off(android.links_in_android)),
            ),
            (
                "resize_trace",
                format!(
                    "developer mode {} (adb port {}, auto-connect {})",
                    on_off(android.developer_mode),
                    android.adb_port,
                    on_off(android.adb_auto_connect)
                ),
            ),
        ]
    }

    fn settings_into(
        &self,
        service: &HostApiService,
        user: &str,
        settings: &Settings,
        store: &dyn SettingsStore,
        wire: &mut types::Settings,
    ) {
        wire.adb_auto_connect_state = self.adb_auto_connect_now(service, user);
        wire.adb_shell_root = self.adb_shell_root_now(service, user, settings);
        wire.root_approval = store
            .root_approval(user)
            .unwrap_or_default()
            .code()
            .to_string();
        wire.root_approver_unrecorded = self.approver_unrecorded_now();
        self.install_policy_now(service, store, wire);
    }

    fn watched_settings(&self, service: &HostApiService, user: &str) -> String {
        // Where adb auto-connect stands is part of the settings the caller reads.
        self.adb_auto_connect_now(service, user)
    }

    fn apply_settings(
        &self,
        _service: &HostApiService,
        user: &str,
        android: &dyn UserAndroid,
        store: &dyn SettingsStore,
        settings: &Settings,
    ) -> Result<(), String> {
        let part = self.android_parts.of(android);
        let options = settings.android();
        part.links_in_android(options.links_in_android);
        part.adb_auto_connect(options.adb_auto_connect);
        part.cellular(options.cellular);
        crate::root_elevation::apply(part, store, user);
        if let Err(why) = part.developer_mode(options.developer_mode, options.adb_port) {
            // Kept as chosen, so it applies when the port is free again (the next start of the
            // service), but the caller learns why adb cannot connect now.
            eprintln!("local API: developer mode for {user}: {why}");
            return Err(why);
        }
        Ok(())
    }

    fn machine_settings_changed(
        &self,
        service: &HostApiService,
        user: &str,
        store: &dyn SettingsStore,
        before: &MachineSettings,
        settings: &Settings,
    ) {
        let root_elevation = settings.android().root_elevation;
        if root_elevation != before.root_elevation() {
            // The switch is the computer's, so every user's Android follows it. The feature is
            // set up at boot (the kernel hook and the guest relay), so turning it on applies
            // from the next start of Android; turning it off hides su from every app of a
            // running Android at once.
            let mut users = service.guests().existing();
            if !users.iter().any(|(each, _)| each == user) {
                if let Ok(android) = service.guests().guest(user) {
                    users.push((user.to_string(), android));
                }
            }
            for (each, android) in &users {
                crate::root_elevation::apply(self.android_parts.of(android.as_ref()), store, each);
            }
            eprintln!(
                "local API: {} turned root elevation {} ({})",
                user,
                on_off(root_elevation),
                if root_elevation {
                    "it applies from the next start of Android"
                } else {
                    "su is hidden from every app of a running Android now"
                }
            );
        }
    }

    fn policy_follower(&self) -> Option<PolicyFollower<dyn UserAndroid>> {
        let parts = self.android_parts.clone();
        Some(Box::new(move |user, android, store| {
            apply_managed(parts.of(android), store, user)
        }))
    }
}

impl AndroidApi {
    /// The install policy, the settings the organization manages and the locks, into `wire`.
    fn install_policy_now(
        &self,
        service: &HostApiService,
        store: &dyn SettingsStore,
        wire: &mut types::Settings,
    ) {
        let policy = store.install_policy().unwrap_or_else(|why| {
            eprintln!("local API: {why}");
            Default::default()
        });
        wire.install_policy = policy.mode.code().to_string();
        wire.install_allowlist = policy.allowlist_text();
        wire.managed = service
            .org_policy_now()
            .managed()
            .into_iter()
            .map(str::to_string)
            .collect();
        let locks = store.locks();
        wire.alternative_stores_allowed = locks.alternative_stores_allowed();
        wire.google_play_allowed = locks.google_play_allowed();
    }

    /// Whether the approving administrator goes unrecorded, as the platform last found it.
    fn approver_unrecorded_now(&self) -> bool {
        self.root_approver_unrecorded
            .as_ref()
            .is_some_and(|source| source())
    }

    fn set_run_as_arm(
        &self,
        service: &HostApiService,
        peer: &Peer,
        set: types::SetRunAsArm,
    ) -> response::Body {
        if !apk::valid_package_name(&set.package_name) {
            return not_a_package(&set.package_name);
        }
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match self.android_parts.of(&*android).set_run_as_arm(
            &set.package_name,
            set.on,
            set.erase_data,
        ) {
            Ok(outcome) => response::Body::RunAsArmResult(outcome.to_wire()),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Answers with the program of a window that opens now and the process it is to be a child of,
    /// which stays there until the caller said which process it started ([`Self::join_app`]) or
    /// went away.
    fn open_window(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        package: &str,
    ) -> Option<(Box<dyn Connection>, Response)> {
        let mut kept = None;
        let body = self.with_programs(service, peer, |programs| {
            response::Body::OpenedAppProgram(match programs.window_opens(package) {
                Ok(opening) => {
                    kept = Some(opening.kept);
                    types::OpenedAppProgram {
                        program: opening.program.program,
                        icon: opening.program.icon,
                        parent: opening.parent.into(),
                        why: opening.why,
                    }
                }
                Err(why) => types::OpenedAppProgram {
                    why,
                    ..Default::default()
                },
            })
        });
        let answer = |id, body| Response {
            id,
            body: Some(body),
        };
        if kept.is_none() {
            return Some((connection, answer(id, body)));
        }
        send(&mut *connection, Body::Response(answer(id, body))).ok()?;
        let Ok(Envelope {
            body: Some(Body::Request(next)),
        }) = decode(&connection.recv(None).ok()?)
        else {
            connection.close();
            return None;
        };
        let body = match &next.body {
            Some(request::Body::JoinApp(join)) => self.join_app(service, peer, join),
            _ => error(
                ErrorCode::UnknownRequest,
                "a window opens on this connection: say first which process it is of".into(),
            ),
        };
        Some((connection, answer(next.id, body)))
    }

    /// Answers whether the app's processes are shown with the caller's window.
    fn join_app(
        &self,
        service: &HostApiService,
        peer: &Peer,
        join: &types::JoinApp,
    ) -> response::Body {
        self.with_programs(service, peer, |programs| {
            match programs.window_runs(&join.package_name, join.process_id) {
                Ok(together) => response::Body::JoinedApp(types::JoinedApp { together }),
                Err(why) => error(ErrorCode::Unavailable, why),
            }
        })
    }

    /// Has `answer` answer with who makes the programs of the caller's apps.
    fn with_programs(
        &self,
        service: &HostApiService,
        peer: &Peer,
        answer: impl FnOnce(&dyn crate::app_programs::AppPrograms) -> response::Body,
    ) -> response::Body {
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match self.android_parts.of(android.as_ref()).app_programs() {
            Some(programs) => answer(&*programs),
            None => error(
                ErrorCode::Unavailable,
                "apps have no programs of their own here".into(),
            ),
        }
    }

    /// Opens or closes one port of an app at the host's localhost, from now on. The settings
    /// report it with the network, whose watchers hear of it.
    fn set_guest_port(
        &self,
        service: &HostApiService,
        peer: &Peer,
        set: types::SetGuestPort,
    ) -> response::Body {
        let Some((store, _facts)) = service.settings_store() else {
            return HostApiService::no_settings();
        };
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let listed = android.network().map(|it| it.ports).unwrap_or_default();
        match crate::localhost_ports::change(
            self.android_parts.of(android.as_ref()),
            store.as_ref(),
            &peer.user,
            &listed,
            &set,
        ) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err((code, why)) => error(code, why),
        }
    }

    /// The packages that share `package`'s Android user ID in `user`'s Android, `package`
    /// first, as the guest last listed its installed apps. Just `package` for an app with a
    /// user ID of its own, or when the list is not known.
    fn shared_user_group(
        &self,
        service: &HostApiService,
        user: &str,
        package: &str,
    ) -> Vec<String> {
        let installed = service
            .guests()
            .guest(user)
            .ok()
            .and_then(|android| android.watch_tasks())
            .and_then(|watch| installed_of(watch.current))
            .unwrap_or_default();
        crate::root_elevation::shared_user_group(&installed, package)
    }

    /// Sets how far one app may elevate to root. The feature must be on. Moving an app to
    /// "remember" needs an administrator: a caller who is not one gets the administrator
    /// prompt in their own session. A change clears that app's grace, and the running Android
    /// is sent the new config at once. Apps that share an Android user ID are one group, so
    /// the level is set for every app of the group.
    fn set_app_root(
        &self,
        service: &HostApiService,
        peer: &Peer,
        set: types::SetAppRoot,
    ) -> response::Body {
        use crate::root_elevation::Level;
        if !apk::valid_package_name(&set.package_name) {
            return not_a_package(&set.package_name);
        }
        let Some((store, _facts)) = service.settings_store() else {
            return HostApiService::no_settings();
        };
        let app_root = |status: types::AppRootStatus, level: &str, message: &str| {
            response::Body::AppRootResult(types::AppRootResult {
                package_name: set.package_name.clone(),
                status: status.into(),
                level: level.to_string(),
                message: message.to_string(),
            })
        };
        let Some(level) = Level::from_code(&set.level) else {
            return app_root(
                types::AppRootStatus::InvalidLevel,
                "off",
                "the level must be off, ask or remember",
            );
        };
        if !store.machine().root_elevation() {
            return app_root(
                types::AppRootStatus::FeatureOff,
                "off",
                "root elevation is off for this computer; turn it on first",
            );
        }
        let group = self.shared_user_group(service, &peer.user, &set.package_name);
        let current = crate::root_elevation::group_level(
            &store.root_apps(&peer.user).unwrap_or_default(),
            &group,
        )
        .code()
        .to_string();
        if level.change_needs_admin() && !peer.administrator && current != level.code() {
            // The caller is not an administrator, so one is asked in the caller's own session,
            // through the prompt the app's su calls use. Running the command elevated would
            // not do: it would connect as another account and set that account's level.
            let approved = service.guests().guest(&peer.user).and_then(|android| {
                self.android_parts
                    .of(&*android)
                    .approve_keep_root(&set.package_name)
            });
            if let Err(why) = approved {
                eprintln!(
                    "local API: {} was not allowed to let {} keep root: {why}",
                    peer.user, set.package_name
                );
                return app_root(
                    types::AppRootStatus::NotPermitted,
                    &current,
                    &format!(
                        "letting an app keep root without asking needs the approval of one \
                         of the computer's administrators, and it was not given: {why}"
                    ),
                );
            }
        }
        let stored = group
            .iter()
            .try_for_each(|member| store.set_root_app(&peer.user, member, level.code()));
        match stored {
            Ok(()) => {
                // The running Android follows the new level at once: the guest's su guard
                // shows su to the app, or hides it, from this message on.
                if let Ok(android) = service.guests().guest(&peer.user) {
                    crate::root_elevation::apply(
                        self.android_parts.of(android.as_ref()),
                        store.as_ref(),
                        &peer.user,
                    );
                }
                eprintln!(
                    "local API: {} set the root level of {} to {}",
                    peer.user,
                    group.join(", "),
                    level.code()
                );
                app_root(types::AppRootStatus::Success, level.code(), "")
            }
            Err(why) => app_root(types::AppRootStatus::Other, "off", &why),
        }
    }

    /// Sets how one account's root requests are approved. Switching to `owner` takes one
    /// administrator approval: an administrator caller gives it by asking, and a caller that is
    /// not one is asked for it in its own session. Switching to `admin` needs none. Only an
    /// administrator may name another account. The switch is logged with the account, who
    /// asked and who approved.
    fn set_root_approval(
        &self,
        service: &HostApiService,
        peer: &Peer,
        set: types::SetRootApproval,
    ) -> response::Body {
        use crate::root_approval::ApprovalMode;
        let Some((store, _facts)) = service.settings_store() else {
            return HostApiService::no_settings();
        };
        let Some(mode) = ApprovalMode::from_code(&set.mode) else {
            return error(
                ErrorCode::InvalidSetting,
                format!(
                    "the root approval mode is admin or owner, not {:?}",
                    set.mode
                ),
            );
        };
        let account = match set.account.trim() {
            "" => peer.user.clone(),
            named => named.to_string(),
        };
        if account != peer.user && !peer.administrator {
            return error(
                ErrorCode::NotAllowed,
                format!(
                    "only an administrator may set the root approval of another account ({account}); \
                     run the command as an administrator"
                ),
            );
        }
        if let Some(why) =
            crate::android_policy::root_approval_refusal(&service.org_policy_now(), mode)
        {
            return error(ErrorCode::NotAllowed, why);
        }
        let current = store.root_approval(&account).unwrap_or_default();
        let approved_by = match mode {
            ApprovalMode::Owner if current != ApprovalMode::Owner => {
                if peer.administrator {
                    Some(format!("{}, an administrator, by asking", peer.user))
                } else {
                    let approved = service
                        .guests()
                        .guest(&peer.user)
                        .and_then(|android| self.android_parts.of(&*android).approve_owner_mode());
                    match approved {
                        Ok(approver) => Some(approver),
                        Err(why) => {
                            eprintln!(
                                "root: {} {account}: switching to owner-only approval was not \
                                 allowed: {why}",
                                now_stamp()
                            );
                            return error(
                                ErrorCode::NotAllowed,
                                format!(
                                    "switching to owner-only approval of root requests needs \
                                     one approval of the computer's administrators, and it was \
                                     not given: {why}"
                                ),
                            );
                        }
                    }
                }
            }
            _ => None,
        };
        if let Err(why) = store.set_root_approval(&account, mode) {
            return error(ErrorCode::Unavailable, why);
        }
        if current != mode {
            service.settings_saved();
            eprintln!(
                "root: {} {account}: root approval switched from {} to {} by {}{}",
                now_stamp(),
                current.code(),
                mode.code(),
                peer.user,
                match &approved_by {
                    Some(approver) => format!(", approved by {approver}"),
                    None => " (switching back needs no approval)".to_string(),
                }
            );
        }
        response::Body::Done(types::Done {})
    }

    /// Sets the computer's install policy. Tightening goes through at once; loosening (a freer
    /// mode, or an allowlist entry it does not have) takes one approval of the computer's
    /// administrators: an administrator caller gives it by asking, and a caller that is not
    /// one is asked for it in its own session, through the prompt root elevation uses. A part
    /// the organization's policy decides is refused. Every running Android follows the new
    /// policy at once, and the change is logged with who asked and who approved.
    fn set_install_policy(
        &self,
        service: &HostApiService,
        peer: &Peer,
        set: types::SetInstallPolicy,
    ) -> response::Body {
        use crate::install_policy::{parse_allowlist, InstallPolicy, Mode};
        let Some((store, _facts)) = service.settings_store() else {
            return HostApiService::no_settings();
        };
        let wanted = match (Mode::parse(&set.mode), parse_allowlist(&set.allowlist)) {
            (Ok(mode), Ok(allowlist)) => InstallPolicy { mode, allowlist },
            (Err(why), _) | (_, Err(why)) => return error(ErrorCode::InvalidSetting, why),
        };
        if let Some(why) =
            crate::android_policy::install_policy_refusal(&service.org_policy_now(), &wanted)
        {
            return error(ErrorCode::NotAllowed, why);
        }
        let current = match store.install_policy() {
            Ok(current) => current,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        if current == wanted {
            return response::Body::Done(types::Done {});
        }
        let loosened = current.loosened_by(&wanted);
        let approved_by = if loosened.is_empty() {
            None
        } else if peer.administrator {
            Some(format!("{}, an administrator, by asking", peer.user))
        } else {
            let what = loosened.join(", ");
            let approved = service.guests().guest(&peer.user).and_then(|android| {
                self.android_parts
                    .of(&*android)
                    .approve_install_policy(&what)
            });
            match approved {
                Ok(approver) => Some(approver),
                Err(why) => {
                    eprintln!(
                        "install policy: {} {}: loosening ({what}) was not allowed: {why}",
                        now_stamp(),
                        peer.user
                    );
                    return error(
                        ErrorCode::NotAllowed,
                        format!(
                            "loosening the app install policy needs one approval of the \
                             computer's administrators, and it was not given: {why}"
                        ),
                    );
                }
            }
        };
        if let Err(why) = store.set_install_policy(&wanted) {
            return error(ErrorCode::Unavailable, why);
        }
        service.settings_saved();
        let mut users = service.guests().existing();
        if !users.iter().any(|(user, _)| *user == peer.user) {
            if let Ok(android) = service.guests().guest(&peer.user) {
                users.push((peer.user.clone(), android));
            }
        }
        for (_, android) in &users {
            crate::install_policy::apply(self.android_parts.of(android.as_ref()), store.as_ref());
        }
        eprintln!(
            "install policy: {} {}: changed from {} ({} allowlist entries) to {} ({} entries){}",
            now_stamp(),
            peer.user,
            current.mode,
            current.allowlist.len(),
            wanted.mode,
            wanted.allowlist.len(),
            match &approved_by {
                Some(approver) => format!(", loosening approved by {approver}"),
                None => " (tightening needs no approval)".to_string(),
            }
        );
        response::Body::Done(types::Done {})
    }

    /// The adb shell item's level for `user`, as the Settings message reports it: empty while
    /// developer mode is off, "unavailable" while root elevation is off for the computer, and
    /// otherwise its level (ask unless the user set another).
    fn adb_shell_root_now(
        &self,
        service: &HostApiService,
        user: &str,
        settings: &Settings,
    ) -> String {
        let Some((store, _facts)) = service.settings_store() else {
            return String::new();
        };
        if !settings.android().developer_mode {
            return String::new();
        }
        if !store.machine().root_elevation() {
            return "unavailable".to_string();
        }
        let Ok(saved) = store.root_apps(user) else {
            return String::new();
        };
        crate::root_elevation::adb_shell_level(&saved)
            .code()
            .to_string()
    }

    /// Fills each listed app's `root` with its level: "unavailable" when the feature is off
    /// for the computer, otherwise the level ("off", "ask" or "remember") of the app, or of
    /// its group when it shares an Android user ID with other apps.
    fn fill_app_root(
        &self,
        service: &HostApiService,
        user: &str,
        installed: &mut types::InstalledApps,
    ) {
        let Some((store, _facts)) = service.settings_store() else {
            return;
        };
        if !store.machine().root_elevation() {
            for app in &mut installed.apps {
                app.root = "unavailable".to_string();
            }
            return;
        }
        let levels = store.root_apps(user).unwrap_or_default();
        let groups: Vec<Vec<String>> = installed
            .apps
            .iter()
            .map(|app| {
                if app.shared_user_id.is_empty() {
                    return vec![app.package_name.clone()];
                }
                installed
                    .apps
                    .iter()
                    .filter(|other| other.shared_user_id == app.shared_user_id)
                    .map(|other| other.package_name.clone())
                    .collect()
            })
            .collect();
        for (app, group) in installed.apps.iter_mut().zip(groups) {
            app.root = crate::root_elevation::group_level(&levels, &group)
                .code()
                .to_string();
        }
    }

    fn package_state(
        &self,
        service: &HostApiService,
        peer: &Peer,
        package: &str,
    ) -> response::Body {
        if !apk::valid_package_name(package) {
            return error(
                ErrorCode::UnknownRequest,
                format!(
                    "{:?} is not a package name, such as com.example.notes",
                    package.chars().take(80).collect::<String>()
                ),
            );
        }
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match self.android_parts.of(&*android).package_state(package) {
            Ok(installed) => {
                response::Body::PackageState(InstalledPackage::to_wire(installed.as_ref()))
            }
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Answers an InstallApk request: refuses an APK that is too large or not named as one,
    /// else streams the ApkChunk frames that follow to the caller's Android and answers again
    /// with how the install ended. The connection ends with the install.
    fn install_apk(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        install: types::InstallApk,
    ) {
        let answer = |connection: &mut dyn Connection, body: response::Body| {
            let _ = send(
                connection,
                Body::Response(Response {
                    id,
                    body: Some(body),
                }),
            );
        };
        let parts: Vec<InstallPart> = install
            .parts
            .iter()
            .cloned()
            .map(InstallPart::from_wire)
            .collect();
        let checked = if parts.is_empty() {
            apk::check_name(&install.name).and_then(|()| apk::check_size(install.size))
        } else {
            apk::check_parts(&install.name, &parts).and_then(|total| {
                if total == install.size {
                    Ok(())
                } else {
                    Err(format!(
                        "the files of {:?} add up to {total} bytes, not the {} announced",
                        install.name, install.size
                    ))
                }
            })
        };
        let android = match (checked, service.guests().guest(&peer.user)) {
            (Err(why), _) => {
                eprintln!("install: refused an APK from {}: {why}", peer.user);
                answer(&mut *connection, error(ErrorCode::InstallRefused, why));
                connection.close();
                return;
            }
            (_, Err(why)) => {
                answer(&mut *connection, error(ErrorCode::Unavailable, why));
                connection.close();
                return;
            }
            (Ok(()), Ok(android)) => android,
        };
        let state = android.state();
        if !matches!(
            state,
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) {
            answer(
                &mut *connection,
                error(
                    ErrorCode::NotRunning,
                    format!("Android is {state}; start it and install the APK again"),
                ),
            );
            connection.close();
            return;
        }
        // x86_64 first: arm64-v8a only when the APK's x86_64 libraries leave out some of its
        // arm64 ones and the running Android translates ARM code. Android is asked only then.
        // An APK with arm64-v8a code only is refused while it does not, with that reason.
        let libraries = NativeLibraries::from_wire(&install.native_libraries);
        let abi = match native_abi::install_abi(&libraries, || {
            self.android_parts
                .of(&*android)
                .arm_translation()
                .filter(|guest| !guest.abilist.is_empty())
                .map(|guest| native_abi::translates_arm64(&guest.abilist))
        }) {
            Ok(abi) => abi,
            Err(why) => {
                eprintln!(
                    "install: refused {} from {}: {why}",
                    install.name, peer.user
                );
                answer(
                    &mut *connection,
                    error(ErrorCode::InstallRefused, why.to_string()),
                );
                connection.close();
                return;
            }
        };
        answer(&mut *connection, response::Body::Done(types::Done {}));
        eprintln!(
            "install: {} asked to install {} ({} bytes){}",
            peer.user,
            install.name,
            install.size,
            abi.map(|abi| format!(" as {abi}")).unwrap_or_default()
        );
        let mut content = ApkChunks {
            connection: &mut *connection,
            user: &peer.user,
            left: install.size,
            piece: Vec::new(),
            at: 0,
        };
        let installed = if parts.is_empty() {
            self.android_parts.of(&*android).install_apk_for(
                &install.name,
                install.size,
                abi,
                &mut content,
            )
        } else {
            self.android_parts
                .of(&*android)
                .install_parts(&install.name, &parts, abi, &mut content)
        };
        let body = match installed {
            Ok(outcome) => response::Body::InstallResult(outcome.to_wire()),
            Err(InstallError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(InstallError::Refused(why)) => error(ErrorCode::InstallRefused, why),
        };
        answer(&mut *connection, body);
        connection.close();
    }

    /// The caller's add-on disk, or why there is none.
    fn addon_disk(&self, user: &str) -> Result<AddonDisk, String> {
        match &self.addon_disks {
            Some(source) => source(user),
            None => Err("this service keeps no add-on disk; update DSA".into()),
        }
    }

    /// Whether `user`'s add-on disk holds `addon`'s image for Android's next start.
    fn on_addon_disk(&self, user: &str, addon: Addon) -> bool {
        self.addon_disk(user).is_ok_and(|disk| disk.holds(addon))
    }

    /// Where ARM translation stands for `peer`: the package they installed, the image's
    /// default one, their setting, the translator those choose, and what their running Android
    /// says, with whether their add-on disk holds the package.
    fn arm_translation_status(
        &self,
        service: &HostApiService,
        peer: &Peer,
        store: &dyn SettingsStore,
        guest: Option<GuestArmTranslation>,
    ) -> Result<ArmTranslationStatus, String> {
        let package = store.arm_translation(&peer.user)?;
        let enabled = store.get(&peer.user)?.android().arm_translation;
        let default = self
            .default_arm_translation
            .as_ref()
            .and_then(|source| source(&peer.user));
        let translator = arm_translation::choose(package.as_ref(), default.as_ref(), enabled);
        let guest = guest
            .or_else(|| {
                service
                    .guests()
                    .guest(&peer.user)
                    .ok()
                    .and_then(|android| self.android_parts.of(&*android).arm_translation())
            })
            .map(|guest| GuestArmTranslation {
                installed: self.on_addon_disk(&peer.user, Addon::ArmTranslation),
                ..guest
            });
        // A record that cannot be read only takes away telling one translator from another.
        let booted = store
            .arm_translation_boot(&peer.user)
            .unwrap_or_else(|why| {
                eprintln!("arm translation: {why}");
                None
            });
        Ok(ArmTranslationStatus {
            restart_needed: arm_translation::restart_needed(
                translator.as_ref(),
                booted.as_ref(),
                guest.as_ref(),
            ),
            package,
            default,
            translator,
            enabled,
            guest,
        })
    }

    fn get_arm_translation(&self, service: &HostApiService, peer: &Peer) -> response::Body {
        let Some((store, _)) = service.settings_store() else {
            return HostApiService::no_settings();
        };
        match self.arm_translation_status(service, peer, &**store, None) {
            Ok(status) => response::Body::ArmTranslation(status.to_wire()),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Removes the caller's ARM translation package: from their add-on disk and their settings,
    /// so no later boot uses it, and from their Android's disk when a DSA from before the
    /// add-on disk left it there and Android runs.
    fn remove_arm_translation(&self, service: &HostApiService, peer: &Peer) -> response::Body {
        let Some((store, _)) = service.settings_store() else {
            return HostApiService::no_settings();
        };
        let _change = self.addon_change.begin();
        if let Ok(disk) = self.addon_disk(&peer.user) {
            if let Err(why) = disk.remove(Addon::ArmTranslation) {
                return error(ErrorCode::Unavailable, why);
            }
        }
        if let Err(why) = store.set_arm_translation(&peer.user, None) {
            return error(ErrorCode::Unavailable, why);
        }
        eprintln!("arm translation: {} removed their package", peer.user);
        let guest = self.remove_left_image(service, &peer.user, Addon::ArmTranslation);
        let guest = guest.and_then(|()| {
            service
                .guests()
                .guest(&peer.user)
                .ok()
                .and_then(|android| self.android_parts.of(&*android).arm_translation())
        });
        match self.arm_translation_status(service, peer, &**store, guest) {
            Ok(status) => response::Body::ArmTranslation(status.to_wire()),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Has `user`'s running Android delete the image of `addon` that a DSA from before the
    /// add-on disk left on its disk, if it has one. `None` when Android is not running or did
    /// not answer; the image then goes at a later boot that reaches the desktop.
    fn remove_left_image(&self, service: &HostApiService, user: &str, addon: Addon) -> Option<()> {
        let android = service.guests().guest(user).ok()?;
        if !matches!(
            android.state(),
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) {
            return None;
        }
        let removed = match addon {
            Addon::Gapps => self.android_parts.of(&*android).remove_gapps().map(|_| ()),
            Addon::ArmTranslation => self
                .android_parts
                .of(&*android)
                .remove_arm_translation()
                .map(|_| ()),
            // No DSA ever kept the Widevine module in /data.
            Addon::Widevine => return None,
        };
        match removed {
            Ok(()) => Some(()),
            Err(InstallError::NotRunning(why) | InstallError::Refused(why)) => {
                eprintln!(
                    "add-ons: {user}'s Android did not delete {} from its disk now ({why}); it \
                     goes at a later start",
                    addon.what()
                );
                None
            }
        }
    }

    /// The Android major version the caller runs, or 0 when this service does not know it.
    fn guest_android_major(&self) -> u32 {
        self.versions
            .as_ref()
            .and_then(|versions| versions.report().ok())
            .map(|report| report.android_major)
            .unwrap_or(0)
    }

    /// Where Widevine stands for `peer`: the module they installed, whether their add-on disk
    /// holds it for the next start, and whether their running Android was started with it.
    fn widevine_status(
        &self,
        service: &HostApiService,
        peer: &Peer,
        store: &dyn SettingsStore,
    ) -> Result<WidevineStatus, String> {
        let package = store.widevine(&peer.user)?;
        let disk = self.addon_disk(&peer.user).ok();
        let on_disk = disk
            .as_ref()
            .is_some_and(|disk| disk.holds(Addon::Widevine));
        let running = service
            .guests()
            .guest(&peer.user)
            .ok()
            .is_some_and(|android| {
                matches!(
                    android.state(),
                    SessionState::Active | SessionState::Dozing | SessionState::Frozen
                )
            });
        let attached = disk
            .as_ref()
            .is_some_and(|disk| disk.attached().contains(&Addon::Widevine));
        Ok(WidevineStatus::new(package, on_disk, running, attached))
    }

    fn widevine_answer(
        &self,
        service: &HostApiService,
        peer: &Peer,
        store: &dyn SettingsStore,
    ) -> response::Body {
        match self.widevine_status(service, peer, store) {
            Ok(status) => response::Body::Widevine(widevine_to_wire(&status)),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    fn get_widevine(&self, service: &HostApiService, peer: &Peer) -> response::Body {
        let Some((store, _)) = service.settings_store() else {
            return HostApiService::no_settings();
        };
        self.widevine_answer(service, peer, &**store)
    }

    /// Removes the caller's Widevine module: from their add-on disk and their settings, so
    /// Android's next start goes without it and removes the device certificates it kept.
    fn remove_widevine(&self, service: &HostApiService, peer: &Peer) -> response::Body {
        let Some((store, _)) = service.settings_store() else {
            return HostApiService::no_settings();
        };
        let _change = self.addon_change.begin();
        if let Ok(disk) = self.addon_disk(&peer.user) {
            if let Err(why) = disk.remove(Addon::Widevine) {
                return error(ErrorCode::Unavailable, why);
            }
        }
        if let Err(why) = store.set_widevine(&peer.user, None) {
            return error(ErrorCode::Unavailable, why);
        }
        eprintln!("widevine: {} removed Widevine", peer.user);
        self.widevine_answer(service, peer, &**store)
    }

    /// Answers an InstallWidevine request: refuses a module whose description does not fit the
    /// caller's Android, else takes the APEX the client sends after Done, checks it is
    /// Widevine's as described, and puts it, unchanged, on the caller's add-on disk. Once it is
    /// there the module is recorded with the caller's settings, and the service answers again
    /// with where Widevine stands. The connection ends with the install. Android need not run:
    /// the module is used from its next start.
    fn install_widevine(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        install: types::InstallWidevine,
    ) {
        let answer = |connection: &mut dyn Connection, body: response::Body| {
            let _ = send(
                connection,
                Body::Response(Response {
                    id,
                    body: Some(body),
                }),
            );
        };
        let refuse = |mut connection: Box<dyn Connection>, body: response::Body| {
            answer(&mut *connection, body);
            connection.close();
        };
        let Some((store, _)) = service.settings_store() else {
            return refuse(connection, HostApiService::no_settings());
        };
        let major = self.guest_android_major();
        let package = install
            .package
            .map(widevine_package_from_wire)
            .ok_or_else(|| "the request does not describe the module".to_string())
            .and_then(|package| {
                package
                    .check(major, widevine::guest_abi())
                    .map(|()| package)
            });
        let package = match package {
            Ok(package) => package,
            Err(why) => {
                eprintln!("widevine: refused a module from {}: {why}", peer.user);
                return refuse(connection, error(ErrorCode::InstallRefused, why));
            }
        };
        let disk = match self.addon_disk(&peer.user) {
            Ok(disk) => disk,
            Err(why) => return refuse(connection, error(ErrorCode::Unavailable, why)),
        };
        answer(&mut *connection, response::Body::Done(types::Done {}));
        eprintln!(
            "widevine: {} is installing Widevine from {} ({} bytes)",
            peer.user, package.version, package.size
        );
        let mut content = ApkChunks {
            connection: &mut *connection,
            user: &peer.user,
            left: package.size,
            piece: Vec::new(),
            at: 0,
        };
        let mut apex = Vec::with_capacity(package.size as usize);
        let received = content
            .read_to_end(&mut apex)
            .map_err(|e| format!("the module did not arrive whole: {e}"))
            .and_then(|_| widevine::check_apex(&apex, &package))
            .and_then(|()| widevine::image(apex, &package));
        let image = match received {
            Ok(image) => image,
            Err(why) => {
                eprintln!("widevine: refused the module from {}: {why}", peer.user);
                answer(&mut *connection, error(ErrorCode::InstallRefused, why));
                return connection.close();
            }
        };
        let _change = self.addon_change.begin();
        let digest = <sha2::Sha256 as sha2::Digest>::digest(&image);
        let installed = disk.install(
            Addon::Widevine,
            image.len() as u64,
            Some(digest.as_slice()),
            &mut &image[..],
        );
        let body = match installed {
            Ok(()) => match store.set_widevine(&peer.user, Some(&package)) {
                Ok(()) => self.widevine_answer(service, peer, &**store),
                Err(why) => error(ErrorCode::Unavailable, why),
            },
            Err(why) => error(ErrorCode::InstallRefused, why),
        };
        answer(&mut *connection, body);
        connection.close();
    }

    /// Answers an InstallArmTranslation request: refuses a package whose description is not
    /// usable, else puts the image the client sends after Done on the caller's add-on disk, and
    /// once it is there records the package with the caller's settings and answers again with
    /// where translation stands. The connection ends with the install. Android need not run:
    /// the package is used from its next start.
    fn install_arm_translation(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        install: types::InstallArmTranslation,
    ) {
        let answer = |connection: &mut dyn Connection, body: response::Body| {
            let _ = send(
                connection,
                Body::Response(Response {
                    id,
                    body: Some(body),
                }),
            );
        };
        let refuse = |mut connection: Box<dyn Connection>, body: response::Body| {
            answer(&mut *connection, body);
            connection.close();
        };
        let Some((store, _)) = service.settings_store() else {
            return refuse(connection, HostApiService::no_settings());
        };
        let package = install
            .package
            .map(package_from_wire)
            .ok_or_else(|| "the request does not describe the package".to_string())
            .and_then(|package| package.check().map(|()| package))
            .and_then(|package| {
                if install.size == 0 || install.size > arm_translation::MAX_IMAGE_BYTES {
                    Err(format!(
                        "the package's image is {} bytes; it must have from 1 byte to {} MiB",
                        install.size,
                        arm_translation::MAX_IMAGE_BYTES >> 20
                    ))
                } else if install.sha256.len() != 32 {
                    Err("the request does not carry the image's SHA-256".to_string())
                } else {
                    Ok(package)
                }
            });
        let package = match package {
            Ok(package) => package,
            Err(why) => {
                eprintln!(
                    "arm translation: refused a package from {}: {why}",
                    peer.user
                );
                return refuse(connection, error(ErrorCode::InstallRefused, why));
            }
        };
        let disk = match self.addon_disk(&peer.user) {
            Ok(disk) => disk,
            Err(why) => return refuse(connection, error(ErrorCode::Unavailable, why)),
        };
        answer(&mut *connection, response::Body::Done(types::Done {}));
        eprintln!(
            "arm translation: {} is installing {} {} ({} bytes)",
            peer.user, package.name, package.version, install.size
        );
        let mut content = ApkChunks {
            connection: &mut *connection,
            user: &peer.user,
            left: install.size,
            piece: Vec::new(),
            at: 0,
        };
        let _change = self.addon_change.begin();
        let installed = disk.install(
            Addon::ArmTranslation,
            install.size,
            Some(install.sha256.as_slice()),
            &mut content,
        );
        let body = match installed {
            Ok(()) => match store.set_arm_translation(&peer.user, Some(&package)) {
                Ok(()) => {
                    // A copy an older DSA left on the Android disk is of no more use.
                    let _ = self.remove_left_image(service, &peer.user, Addon::ArmTranslation);
                    match self.arm_translation_status(service, peer, &**store, None) {
                        Ok(status) => response::Body::ArmTranslation(status.to_wire()),
                        Err(why) => error(ErrorCode::Unavailable, why),
                    }
                }
                Err(why) => error(ErrorCode::Unavailable, why),
            },
            Err(why) => error(ErrorCode::InstallRefused, why),
        };
        answer(&mut *connection, body);
        connection.close();
    }

    /// Where Google Play stands for `peer`: the build they installed, and what their running
    /// Android says, with whether their add-on disk holds the image.
    fn gapps_status(
        &self,
        service: &HostApiService,
        peer: &Peer,
        store: &dyn SettingsStore,
        guest: Option<GuestGapps>,
    ) -> Result<GappsStatus, String> {
        let package = store.gapps(&peer.user)?;
        let on_disk = self.on_addon_disk(&peer.user, Addon::Gapps);
        let guest = guest
            .or_else(|| {
                service
                    .guests()
                    .guest(&peer.user)
                    .ok()
                    .and_then(|android| self.android_parts.of(&*android).gapps())
            })
            .map(|guest| GuestGapps {
                installed: on_disk,
                ..guest
            });
        // Which of Google Play and microG runs: what waits for the next start does not say it.
        let active = guest.as_ref().filter(|guest| guest.active).map(|_| {
            let play = service
                .guests()
                .guest(&peer.user)
                .ok()
                .and_then(|android| play_packages(self.android_parts.of(&*android)).ok());
            gapps::active_kind(package.as_ref(), play.as_ref())
        });
        let changed = active
            .zip(package.as_ref())
            .is_some_and(|(active, package)| active != package.kind());
        // Whether the image cannot be made again now: this service cannot download, or tried
        // and could not (it tries again later).
        let not_made = self.gapps.is_none()
            || self
                .gapps_rebuild_failed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&peer.user);
        // An image replaced while this boot runs applies only once it starts again, even when
        // this boot has Google's apps laid over already.
        let replaced = guest.is_some()
            && self.gapps_replaced_in_this_boot(service, &peer.user)
            && package.as_ref().is_some_and(|package| !package.outdated());
        Ok(GappsStatus {
            restart_needed: gapps::restart_needed(package.as_ref(), guest.as_ref())
                || replaced
                || changed,
            reinstall_needed: gapps::reinstall_needed(
                package.as_ref(),
                on_disk,
                guest.as_ref(),
                not_made,
            ),
            services_update_needed: package
                .as_ref()
                .is_some_and(GappsPackage::services_update_needed),
            package,
            active,
            guest,
        })
    }

    /// The boot of `user`'s Android that runs now, if one does.
    fn running_boot(&self, service: &HostApiService, user: &str) -> Option<u64> {
        service
            .guests()
            .guest(user)
            .ok()
            .and_then(|android| self.android_parts.of(&*android).running_boot())
    }

    /// Takes note that `user`'s Google apps image was just replaced, while the boot of their
    /// Android that runs now (if any) goes on with the one it started with.
    fn note_gapps_replaced(&self, service: &HostApiService, user: &str) {
        let mut replaced = self
            .gapps_replaced
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match self.running_boot(service, user) {
            Some(boot) => {
                replaced.insert(user.to_string(), boot);
            }
            None => {
                replaced.remove(user);
            }
        }
    }

    /// Whether `user`'s Google apps image was replaced while the boot of their Android that
    /// runs now was running.
    fn gapps_replaced_in_this_boot(&self, service: &HostApiService, user: &str) -> bool {
        let replaced = self
            .gapps_replaced
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        replaced
            .get(user)
            .is_some_and(|boot| self.running_boot(service, user) == Some(*boot))
    }

    /// Does what `user`'s Android, which has just reached its desktop, needs done for its
    /// add-ons: [`gapps_upkeep`](Self::gapps_upkeep) and
    /// [`arm_translation_upkeep`](Self::arm_translation_upkeep). `false` when it is to be tried
    /// again.
    fn addon_upkeep(&self, service: &Arc<HostApiService>, user: &str) -> bool {
        let gapps = self.gapps_upkeep(service, user);
        let translation = self.arm_translation_upkeep(service, user);
        gapps && translation
    }

    /// Does what `user`'s Android, which has just reached its desktop, needs done for the Google
    /// apps ([`gapps::upkeep`]): moves an image a DSA from before the add-on disk left on the
    /// Android disk onto the add-on disk, removes an image of no more use from the Android disk,
    /// and starts making an image that is of an older format, lost, or holds Google Play services
    /// that do not work again, from the newest builds downloaded again, on a thread of its own
    /// ([`start_gapps_work`](Self::start_gapps_work)). `false` when it is to be tried
    /// again: another change is being made, or the guest has not said yet where its Google apps
    /// stand.
    fn gapps_upkeep(&self, service: &Arc<HostApiService>, user: &str) -> bool {
        let Some((store, _)) = service.settings_store() else {
            return true;
        };
        let Some(_change) = self.addon_change.begin_upkeep() else {
            return false;
        };
        let Ok(android) = service.guests().guest(user) else {
            return true;
        };
        if android.state() != SessionState::Active {
            return false;
        }
        let Some(guest) = self.android_parts.of(&*android).gapps() else {
            return false;
        };
        let installed = match store.gapps(user) {
            Ok(installed) => installed,
            Err(why) => {
                eprintln!("gapps: {user}'s Google apps are not known ({why})");
                return true;
            }
        };
        if !self.remove_left_packages(&*android, user, &**store, &guest) {
            return false;
        }
        let disk = self.addon_disk(user);
        let on_disk = disk.as_ref().is_ok_and(|disk| disk.holds(Addon::Gapps));
        // Nothing is kept once an image is made: making it again downloads the newest builds
        // for the Android the guest runs.
        let target = gapps::Target::for_guest(guest.sdk, &guest.abi);
        let can_rebuild = self.gapps.is_some() && target.is_ok();
        let remove_left = || {
            if guest.left_on_data {
                remove_gapps_left_on_data(user, self.android_parts.of(&*android));
            }
        };
        let rebuild = || {
            let refused = self
                .gapps_rebuild_failed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(user)
                == Some(&GappsRebuildFailed::Refused);
            if refused {
                eprintln!(
                    "gapps: {user}'s Google apps image could not be made of the builds downloaded \
                     at an earlier boot; the image they have stays as it is, and DSA downloads \
                     them again once the service starts again, or at once when they install \
                     Google Play again"
                );
            } else if let (Some(package), Ok(target), Ok(_)) = (&installed, &target, &disk) {
                self.start_gapps_work(service, user, package.clone(), *target, false);
            }
        };
        match gapps::upkeep(installed.as_ref(), &guest, on_disk, can_rebuild) {
            gapps::Upkeep::Nothing => {}
            gapps::Upkeep::RemoveImage => remove_left(),
            gapps::Upkeep::MoveImage => match &disk {
                Ok(disk) => {
                    if self.move_left_image(
                        user,
                        Addon::Gapps,
                        disk,
                        self.android_parts.of(&*android),
                    ) {
                        remove_left();
                    }
                }
                Err(why) => eprintln!("gapps: {user}'s Google apps image stays in /data: {why}"),
            },
            gapps::Upkeep::Rebuild | gapps::Upkeep::ReplaceServices => rebuild(),
            gapps::Upkeep::Reinstall => {
                let why = match &target {
                    Err(why) => why.clone(),
                    Ok(_) => "this service cannot download Google Play".to_string(),
                };
                eprintln!(
                    "gapps: {user}'s Google apps image is of an older format or lost and cannot \
                     be made again ({why}); Android runs without Google's apps until they \
                     install Google Play again"
                );
                remove_left();
            }
        }
        true
    }

    /// Uninstalls what a removed Google Play or microG left in `user`'s Android as their own apps
    /// ([`gapps::left_behind`]), at the first boot without its image. `false` when Android could not
    /// say what it has, and it is to be tried again.
    fn remove_left_packages(
        &self,
        android: &dyn UserAndroid,
        user: &str,
        store: &dyn SettingsStore,
        guest: &GuestGapps,
    ) -> bool {
        let Ok(Some(removed)) = store.gapps_removed(user) else {
            return true;
        };
        if guest.active {
            // Still laid over, until Android starts again.
            return true;
        }
        let Ok(play) = play_packages(self.android_parts.of(android)) else {
            return false;
        };
        for package in gapps::left_behind(removed, &play) {
            match android.uninstall_app(package) {
                Ok(outcome) if outcome.status == crate::apps::UninstallStatus::NotInstalled => {}
                Ok(outcome) if outcome.uninstalled() => eprintln!(
                    "gapps: uninstalled {package} from {user}'s Android, an update {} left there \
                     when it was removed",
                    removed.name()
                ),
                Ok(outcome) => {
                    eprintln!(
                        "gapps: {package}, which {} left in {user}'s Android, stays until the \
                         next start: {:?} {}",
                        removed.name(),
                        outcome.status,
                        outcome.message
                    );
                    return true;
                }
                Err(why) => {
                    eprintln!("gapps: {package} is still in {user}'s Android: {why:?}");
                    return false;
                }
            }
        }
        if let Err(why) = store.set_gapps_removed(user, None) {
            eprintln!("gapps: {user}'s removed Google apps are still recorded: {why}");
        }
        self.gapps_rebuild_told.ring();
        true
    }

    /// Does what `user`'s Android, which has just reached its desktop, needs done for their
    /// ARM translation package ([`arm_translation::upkeep`]): moves an image a DSA from before
    /// the add-on disk left on the Android disk onto the add-on disk, removes an image of no
    /// more use from the Android disk, and forgets a package whose image is gone, so Android
    /// uses the default translator again. `false` when it is to be tried again.
    fn arm_translation_upkeep(&self, service: &HostApiService, user: &str) -> bool {
        let Some((store, _)) = service.settings_store() else {
            return true;
        };
        let Ok(disk) = self.addon_disk(user) else {
            return true;
        };
        let Some(_change) = self.addon_change.begin_upkeep() else {
            return false;
        };
        let Ok(android) = service.guests().guest(user) else {
            return true;
        };
        if android.state() != SessionState::Active {
            return false;
        }
        let Some(guest) = self.android_parts.of(&*android).arm_translation() else {
            return false;
        };
        let installed = match store.arm_translation(user) {
            Ok(installed) => installed,
            Err(why) => {
                eprintln!("arm translation: {user}'s package is not known ({why})");
                return true;
            }
        };
        let remove_left = || match self.android_parts.of(&*android).remove_arm_translation() {
            Ok(_) => eprintln!(
                "arm translation: deleted the package image an older DSA left on {user}'s \
                 Android disk"
            ),
            Err(InstallError::NotRunning(why) | InstallError::Refused(why)) => eprintln!(
                "arm translation: {user}'s Android did not delete the package image an older DSA \
                 left on its disk ({why}); it goes at a later start"
            ),
        };
        let on_disk = disk.holds(Addon::ArmTranslation);
        match arm_translation::upkeep(installed.as_ref(), &guest, on_disk) {
            arm_translation::Upkeep::Nothing => {}
            arm_translation::Upkeep::RemoveImage => remove_left(),
            arm_translation::Upkeep::MoveImage => {
                if self.move_left_image(
                    user,
                    Addon::ArmTranslation,
                    &disk,
                    self.android_parts.of(&*android),
                ) {
                    remove_left();
                }
            }
            arm_translation::Upkeep::Forget => {
                eprintln!(
                    "arm translation: {user}'s package is neither on their add-on disk nor on \
                     their Android disk; Android uses the default translator from its next start \
                     until they install the package again"
                );
                if let Err(why) = store.set_arm_translation(user, None) {
                    eprintln!("arm translation: {user}'s package is still recorded: {why}");
                }
            }
        }
        true
    }

    /// Moves `addon`'s image that a DSA from before the add-on disk left on `user`'s Android
    /// disk onto their add-on disk `disk`, for Android's next start. Says whether it is there.
    fn move_left_image(
        &self,
        user: &str,
        addon: Addon,
        disk: &AddonDisk,
        android: &dyn AndroidUser,
    ) -> bool {
        let moved = LeftImage::open(android, addon)
            .and_then(|(mut image, size)| disk.install(addon, size, None, &mut image));
        match moved {
            Ok(()) => {
                eprintln!(
                    "add-ons: moved {} from {user}'s Android disk onto their add-on disk",
                    addon.what()
                );
                true
            }
            Err(why) => {
                eprintln!(
                    "add-ons: {} stays on {user}'s Android disk, which starts with it from there \
                     again: {why}",
                    addon.what()
                );
                false
            }
        }
    }

    /// Looks for a newer microG than `user`'s Android has, when the update checks have had a turn
    /// since the last look, or the last look failed in another boot than `boot`. Only the deciding
    /// is done here; reading the release and downloading it is a thread's own
    /// ([`start_gapps_work`](Self::start_gapps_work)), so no boot waits for a network.
    fn microg_upkeep(&self, service: &Arc<HostApiService>, user: &str, boot: Option<u64>) {
        let turn = self.update_turns.as_ref().map_or(0, |turns| turns.now());
        let mut looks = self.microg_looks.lock().unwrap_or_else(|e| e.into_inner());
        let looked = looks
            .get(user)
            .is_some_and(|look| look.turn == turn && (!look.failed || look.boot == boot));
        if turn == 0 || looked || self.gapps.is_none() {
            return;
        }
        let (Some((store, _)), Ok(android)) =
            (service.settings_store(), service.guests().guest(user))
        else {
            return;
        };
        let Some(guest) = self.android_parts.of(&*android).gapps() else {
            return;
        };
        let look = MicrogLook {
            turn,
            boot,
            failed: false,
        };
        looks.insert(user.to_string(), look);
        drop(looks);
        // The settings name no microG that the organization's policy forbids. One whose image is
        // made again gets the newest release with it.
        let package = store.gapps(user).ok().flatten();
        let target = gapps::Target::for_guest(guest.sdk, &guest.abi);
        if let (Some(package), Ok(target), true) = (package, target, guest.active) {
            if package.kind() == Kind::Microg && !package.outdated() {
                self.start_gapps_work(service, user, package, target, true);
            }
        }
    }

    /// Starts making `user`'s Google apps image again for their installed `package` on a thread
    /// of its own ([`rebuild_gapps_apart`]), from the newest builds for `target` downloaded
    /// again. That takes minutes, so it never runs on the thread that looks after every user's
    /// add-ons, and it holds no lock while it downloads: other users' upkeep, installs and
    /// removals go on meanwhile. How it ends is noted for the status and later boots
    /// ([`gapps_rebuild_failed`](Self::gapps_rebuild_failed)). With `update`, the image is good, and
    /// the thread looks for a newer microG instead ([`update_microg_apart`]).
    fn start_gapps_work(
        &self,
        service: &Arc<HostApiService>,
        user: &str,
        package: GappsPackage,
        target: gapps::Target,
        update: bool,
    ) {
        let started = self
            .gapps_rebuilding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(user.to_string());
        if !started {
            eprintln!("gapps: {user}'s Google apps image is being made again already");
            return;
        }
        let service = Arc::downgrade(service);
        let who = user.to_string();
        let spawned = thread::Builder::new()
            .name("dsa-gapps-rebuild".into())
            .spawn(move || {
                let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if update {
                        update_microg_apart(&service, &who, &package, target)
                    } else {
                        rebuild_gapps_apart(&service, &who, &package, target)
                    }
                }))
                .unwrap_or_else(|_| {
                    eprintln!("gapps: making {who}'s Google apps image again failed unexpectedly");
                    GappsRebuildEnd::Refused
                });
                if let Some(service) = service.upgrade() {
                    let Some(android) = service.guest::<AndroidApi>() else {
                        return;
                    };
                    let mut failed = android
                        .gapps_rebuild_failed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    match end {
                        // It made no image, so it says nothing of one that could not be made.
                        GappsRebuildEnd::Left if update => {}
                        GappsRebuildEnd::Made | GappsRebuildEnd::Left => {
                            failed.remove(&who);
                        }
                        GappsRebuildEnd::Refused => {
                            failed.insert(who.clone(), GappsRebuildFailed::Refused);
                        }
                    }
                    drop(failed);
                    android
                        .gapps_rebuilding
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&who);
                    android.gapps_rebuild_told.ring();
                }
            });
        if let Err(error) = spawned {
            eprintln!("gapps: {user}'s Google apps image cannot be made again now: {error}");
            self.gapps_rebuilding
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(user);
        }
    }

    /// Makes `user`'s Google apps image again of `downloaded`, the newest builds downloaded
    /// again, and puts it on their add-on disk, from which Android lays it over its system from
    /// its next start; the record then names those builds. The builds are deleted once the image
    /// is made or refused, so nothing of them is kept. On a failure the image the user has
    /// stays as it is. Says whether the image is on the disk. Called with
    /// [`addon_change`](Self::addon_change) held.
    fn rebuild_gapps(
        &self,
        service: &HostApiService,
        user: &str,
        store: &dyn SettingsStore,
        source: &gapps::Source,
        disk: &AddonDisk,
        downloaded: gapps::Downloaded,
    ) -> bool {
        let prepared = match source.rebuild_with(user, downloaded) {
            Ok(prepared) => prepared,
            Err(why) => {
                eprintln!(
                    "gapps: {user}'s Google apps image cannot be made of the builds downloaded \
                     again ({why}); they are deleted, the image they have stays as it is, and \
                     DSA tries again once the service starts again, or at once when they install \
                     Google Play again"
                );
                return false;
            }
        };
        let put = std::fs::File::open(&prepared.image)
            .map_err(|e| format!("the Google apps image cannot be read: {e}"))
            .and_then(|mut image| {
                disk.install(
                    Addon::Gapps,
                    prepared.size,
                    Some(prepared.sha256.as_slice()),
                    &mut image,
                )
            });
        match put.and_then(|()| store.set_gapps(user, Some(&prepared.package))) {
            Ok(()) => {
                self.note_gapps_replaced(service, user);
                let package = &prepared.package;
                let services = match &package.services {
                    Some(services) => format!(
                        ", Google Play services {} from LiteGapps {} {} for Android {}",
                        services.services_version,
                        package.variant,
                        services.version,
                        services.android_version
                    ),
                    None => String::new(),
                };
                if package.kind() == Kind::Microg {
                    eprintln!(
                        "gapps: {user}'s image is made of microG {} ({} permissions allowlisted); \
                         what was downloaded is deleted, and Android lays it over from its next \
                         start",
                        package.version, prepared.built.allowlisted
                    );
                    return true;
                }
                eprintln!(
                    "gapps: {user}'s Google apps image is made again from LiteGapps {} {} for \
                     Android {}, downloaded again ({} privileged permissions allowlisted\
                     {services}); the builds are deleted, and Android lays it over from its next \
                     start",
                    package.variant,
                    package.version,
                    package.android_version,
                    prepared.built.allowlisted
                );
                true
            }
            Err(why) => {
                eprintln!(
                    "gapps: {user}'s Google apps image is not on their add-on disk ({why}); the \
                     builds are deleted, and DSA tries again once the service starts again"
                );
                false
            }
        }
    }

    fn get_gapps(&self, service: &HostApiService, peer: &Peer) -> response::Body {
        let Some((store, _)) = service.settings_store() else {
            return HostApiService::no_settings();
        };
        match self.gapps_status(service, peer, &**store, None) {
            Ok(status) => response::Body::Gapps(status.to_wire()),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Removes the caller's Google apps, or microG (`kind`; the other one stays as it is): from their settings and their add-on disk, so no later
    /// boot lays them over the system, then, when a DSA from before the add-on disk left the
    /// image on their Android's disk, from there too while Android runs and answers. An Android
    /// that is stopped, still starting, or cannot finish starting (as one whose Google apps stop
    /// it at every boot) loses that copy at its next boot that reaches the desktop
    /// ([`gapps::Upkeep::RemoveImage`]).
    fn remove_gapps(&self, service: &HostApiService, peer: &Peer, kind: Kind) -> response::Body {
        let Some((store, _)) = service.settings_store() else {
            return HostApiService::no_settings();
        };
        let _change = self.addon_change.begin();
        // Which one it is counts, also while the organization's policy hides it.
        let recorded = match store.gapps_recorded(&peer.user) {
            Ok(recorded) => recorded.map(|package| package.kind()),
            // A record that does not read is what a removal mends.
            Err(_) => Some(kind),
        };
        if recorded.is_some_and(|recorded| recorded != kind) {
            return self.get_gapps(service, peer);
        }
        if recorded.is_some() {
            if let Err(why) = store.set_gapps_removed(&peer.user, Some(kind)) {
                return error(ErrorCode::Unavailable, why);
            }
        }
        if let Err(why) = store.set_gapps(&peer.user, None) {
            return error(ErrorCode::Unavailable, why);
        }
        self.gapps_rebuild_failed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&peer.user);
        if let Ok(disk) = self.addon_disk(&peer.user) {
            if let Err(why) = disk.remove(Addon::Gapps) {
                return error(ErrorCode::Unavailable, why);
            }
        }
        eprintln!("gapps: {} removed {}", peer.user, kind.name());
        if let Ok(android) = service.guests().guest(&peer.user) {
            let state = android.state();
            if !matches!(
                state,
                SessionState::Active
                    | SessionState::Dozing
                    | SessionState::Frozen
                    | SessionState::Stopped
            ) {
                eprintln!(
                    "gapps: {}'s Android is {state}; its next start goes without {}",
                    peer.user,
                    kind.name()
                );
            }
        }
        let guest = self
            .remove_left_image(service, &peer.user, Addon::Gapps)
            .and_then(|()| {
                service
                    .guests()
                    .guest(&peer.user)
                    .ok()
                    .and_then(|android| self.android_parts.of(&*android).gapps())
            });
        match self.gapps_status(service, peer, &**store, guest) {
            Ok(status) => response::Body::Gapps(status.to_wire()),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Answers an InstallGapps request for Google Play or microG (`kind`), by the same steps: finds the build for the Android the caller runs,
    /// downloads and checks it, makes its image and puts that on the caller's add-on disk,
    /// answering with GappsProgress on the way. Once the disk has the image the build is
    /// recorded with the caller's settings, and the last answer says where Google Play stands.
    /// A build that is refused leaves the settings as they were. The connection ends with the
    /// install. Where the running Android has microG as a part of its system, a newer release is
    /// installed over it at once, and the image is made again only when that release asks for other
    /// permissions.
    fn install_gapps(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        kind: Kind,
    ) {
        // Whether the caller is still there: one who closed the connection stopped the install.
        let waits = std::cell::Cell::new(true);
        let answer = |connection: &mut dyn Connection, body: response::Body| {
            let sent = send(
                connection,
                Body::Response(Response {
                    id,
                    body: Some(body),
                }),
            );
            waits.set(waits.get() && sent.is_ok());
        };
        let refuse = |mut connection: Box<dyn Connection>, body: response::Body| {
            answer(&mut *connection, body);
            connection.close();
        };
        let Some((store, _)) = service.settings_store() else {
            return refuse(connection, HostApiService::no_settings());
        };
        // The organization's policy is checked first, as every host orders it
        // (`alt_stores::google_play_install_blocked`); the rival is checked once Android runs.
        let block = match kind {
            Kind::GooglePlay => (!store.locks().google_play_allowed())
                .then_some(alt_stores::Block::OrganizationGooglePlay),
            Kind::Microg => (!store.locks().alternative_stores_allowed())
                .then_some(alt_stores::Block::OrganizationStores),
        };
        if let Some(block) = block {
            return refuse(connection, error(ErrorCode::NotAllowed, block.reason()));
        }
        // No installer of Android's sees an app that goes into the system, so the computer's
        // install policy is asked here, as Android asks it of every other install.
        if kind == Kind::Microg {
            if let Err(why) = microg_admitted(&**store) {
                eprintln!("gapps: refused microG for {}: {why}", peer.user);
                return refuse(connection, error(ErrorCode::NotAllowed, why));
            }
        }
        let Some(source) = &self.gapps else {
            let why = format!("this service cannot download {}; update DSA", kind.name());
            return refuse(connection, error(ErrorCode::Unavailable, why));
        };
        let disk = match self.addon_disk(&peer.user) {
            Ok(disk) => disk,
            Err(why) => return refuse(connection, error(ErrorCode::Unavailable, why)),
        };
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return refuse(connection, error(ErrorCode::Unavailable, why)),
        };
        let state = android.state();
        if !matches!(
            state,
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) {
            let why = format!(
                "Android is {state}; start it and install {} again",
                kind.name()
            );
            return refuse(connection, error(ErrorCode::NotRunning, why));
        }
        // microG takes Google Play's package names, so neither is installed beside the other.
        // The agent sees each package's own signature, which tells microG from Google's apps.
        let play = match play_packages(self.android_parts.of(&*android)) {
            Ok(play) => play,
            Err(TaskRequestError::NotRunning(why)) => {
                return refuse(connection, error(ErrorCode::NotRunning, why))
            }
            Err(TaskRequestError::Failed(why)) => {
                return refuse(connection, error(ErrorCode::Unavailable, why))
            }
        };
        // Checked with the change begun, so that the other one is not being installed meanwhile.
        let _change = self.addon_change.begin();
        let installed = match store.gapps(&peer.user) {
            Ok(installed) => installed,
            Err(why) => return refuse(connection, error(ErrorCode::Unavailable, why)),
        };
        let chosen = installed.as_ref().map(GappsPackage::kind);
        let block = match kind {
            Kind::GooglePlay => {
                alt_stores::google_play_install_blocked(true, chosen == Some(Kind::Microg), &play)
            }
            Kind::Microg => alt_stores::store_install_blocked(
                alt_stores::StoreId::MicroG,
                true,
                chosen == Some(Kind::GooglePlay),
                &play,
            ),
        };
        if let Some(block) = block {
            let why = block.reason();
            eprintln!("gapps: refused {} for {}: {why}", kind.name(), peer.user);
            return refuse(connection, error(ErrorCode::InstallRefused, why));
        }
        let Some(guest) = self.android_parts.of(&*android).gapps() else {
            let why = "Android did not say which version it runs; try again once it has \
                       finished starting"
                .to_string();
            return refuse(connection, error(ErrorCode::NotRunning, why));
        };
        let target = match gapps::Target::for_guest(guest.sdk, &guest.abi) {
            Ok(target) => target,
            Err(why) => return refuse(connection, error(ErrorCode::InstallRefused, why)),
        };
        eprintln!(
            "gapps: {} is installing {} for {} Android at API level {}",
            peer.user,
            kind.name(),
            target.arch,
            target.sdk
        );
        let wanted = || waits.get();
        let mut tell = |progress| {
            answer(
                &mut *connection,
                response::Body::GappsProgress(gapps_progress_to_wire(progress)),
            )
        };
        let prepared = match kind {
            Kind::GooglePlay => source
                .prepare_while(&peer.user, kind, &target, &wanted, &mut tell)
                .map(Some),
            Kind::Microg => source
                .download_microg(&peer.user, &target, &wanted, &mut tell)
                .and_then(|downloaded| {
                    let recorded = installed
                        .as_ref()
                        .filter(|package| guest.active && play.microg() && !package.outdated());
                    if let Some(recorded) = recorded {
                        let android = self.android_parts.of(&*android);
                        if install_microg_over(android, &peer.user, &downloaded, &play, &guest.abi)?
                        {
                            note_microg_updated(&**store, &peer.user, recorded);
                        }
                        if downloaded.package().permissions == recorded.permissions
                            && disk.holds(Addon::Gapps)
                        {
                            return Ok(None);
                        }
                    }
                    source.rebuild_with(&peer.user, downloaded).map(Some)
                }),
        };
        let prepared = match prepared {
            Ok(Some(prepared)) => prepared,
            Ok(None) => {
                // Up to date in the running Android; the image stays as it is.
                let body = match self.gapps_status(service, peer, &**store, None) {
                    Ok(status) => response::Body::Gapps(status.to_wire()),
                    Err(why) => error(ErrorCode::Unavailable, why),
                };
                return refuse(connection, body);
            }
            Err(why) => {
                eprintln!("gapps: refused the build for {}: {why}", peer.user);
                return refuse(connection, error(ErrorCode::InstallRefused, why));
            }
        };
        let mut image = match std::fs::File::open(&prepared.image) {
            Ok(image) => image,
            Err(e) => {
                let why = format!("the Google apps image cannot be read: {e}");
                return refuse(connection, error(ErrorCode::Unavailable, why));
            }
        };
        let size = prepared.size;
        let mut report = |done: u64| {
            let news = gapps::Progress {
                stage: gapps::Stage::Sending,
                done,
                total: size,
            };
            answer(
                &mut *connection,
                response::Body::GappsProgress(gapps_progress_to_wire(news)),
            )
        };
        let installed = disk.install(
            Addon::Gapps,
            size,
            Some(prepared.sha256.as_slice()),
            &mut gapps::Reporting::new(&mut image, &mut report),
        );
        let body = match installed {
            Ok(()) => match store.set_gapps(&peer.user, Some(&prepared.package)) {
                Ok(()) => {
                    self.note_gapps_replaced(service, &peer.user);
                    self.gapps_rebuild_failed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&peer.user);
                    // What an earlier one of the same kind left is what this one updates.
                    if store.gapps_removed(&peer.user) == Ok(Some(kind)) {
                        if let Err(why) = store.set_gapps_removed(&peer.user, None) {
                            eprintln!("gapps: {}'s removal is still recorded: {why}", peer.user);
                        }
                    }
                    let package = &prepared.package;
                    let (files, allowlisted) = (prepared.built.files, prepared.built.allowlisted);
                    let services = match &package.services {
                        Some(services) => format!(
                            ", with Google Play services {} from LiteGapps {} {} for Android {}",
                            services.services_version,
                            package.variant,
                            services.version,
                            services.android_version
                        ),
                        None => String::new(),
                    };
                    eprintln!(
                        "gapps: {} installed {} {} {} for Android {}{services} ({files} files, \
                         {allowlisted} permissions allowlisted beside the build's own lists); \
                         what was downloaded is deleted",
                        peer.user,
                        kind.name(),
                        package.variant,
                        package.version,
                        package.android_version
                    );
                    // A copy an older DSA left on the Android disk is of no more use.
                    if guest.left_on_data {
                        let _ = self.remove_left_image(service, &peer.user, Addon::Gapps);
                    }
                    match self.gapps_status(service, peer, &**store, None) {
                        Ok(status) => response::Body::Gapps(status.to_wire()),
                        Err(why) => error(ErrorCode::Unavailable, why),
                    }
                }
                Err(why) => error(ErrorCode::Unavailable, why),
            },
            Err(why) => error(ErrorCode::InstallRefused, why),
        };
        drop(prepared);
        answer(&mut *connection, body);
        connection.close();
    }

    /// Where adb auto-connect stands for the caller's Android, or off when it has none.
    fn adb_auto_connect_now(&self, service: &HostApiService, user: &str) -> String {
        service
            .guests()
            .guest(user)
            .map_or(AutoConnectState::Off, |android| {
                self.android_parts.of(&*android).adb_auto_connect_state()
            })
            .as_str()
            .to_string()
    }
}

/// What `android` has of the packages Google Play and microG both take, with the certificates
/// each is really signed with.
fn play_packages(android: &dyn AndroidUser) -> Result<PlayPackages, TaskRequestError> {
    Ok(PlayPackages {
        services: android.package_state(alt_stores::PLAY_SERVICES_PACKAGE)?,
        store: android.package_state(alt_stores::PLAY_STORE_PACKAGE)?,
    })
}

/// Whether the computer's install policy lets the host install both of microG's apps, which are
/// signed by the certificate recorded for it.
fn microg_admitted(store: &dyn SettingsStore) -> Result<(), String> {
    let (policy, locks) = (store.install_policy()?, store.locks().install_locks());
    let microg = alt_stores::StoreId::MicroG.store();
    let signers = [microg.certificate_sha256.to_string()];
    for package in microg.packages() {
        let request = crate::install_policy::InstallRequest {
            package: package.to_string(),
            label: microg.name.to_string(),
            signers: signers.to_vec(),
            installer: crate::install_policy::host_installer(),
        };
        if let crate::install_policy::Verdict::Refused(why) =
            crate::install_policy::decide(&policy, locks, &request)
        {
            return Err(why);
        }
    }
    Ok(())
}

/// Installs `downloaded`, microG's newest release, over the microG `android` has as a part of its
/// system (`play`), where it is newer. That is an update like any app's: Android checks the
/// certificate against the installed one's and the computer's install policy decides it, the data
/// stays, and no restart is needed. `abi` is the guest's own. Says whether anything was newer.
fn install_microg_over(
    android: &dyn AndroidUser,
    user: &str,
    downloaded: &gapps::Downloaded,
    play: &PlayPackages,
    abi: &str,
) -> Result<bool, String> {
    let mut updated = false;
    let apks = downloaded.microg().map_or(&[][..], |release| &release.apks);
    for apk in apks {
        if !gapps::microg::newer_than(play, &apk.package, apk.version_code) {
            continue;
        }
        let name = format!("{}.apk", apk.package);
        let unread = |e: io::Error| format!("{name} cannot be read: {e}");
        let mut file = std::fs::File::open(&apk.path).map_err(unread)?;
        let size = file.metadata().map_err(unread)?.len();
        let outcome = android
            .install_apk_for(&name, size, Some(abi), &mut file)
            .map_err(|(InstallError::NotRunning(why) | InstallError::Refused(why))| why)?;
        if !outcome.installed() {
            return Err(format!(
                "Android did not install the newer {}: {:?} {}",
                apk.package, outcome.status, outcome.message
            ));
        }
        eprintln!(
            "gapps: installed {} {} over the one in {user}'s Android; no restart is needed",
            apk.package, apk.version_code
        );
        updated = true;
    }
    Ok(updated)
}

/// Records that `user`'s microG, installed as `package`, was updated in the running Android now.
fn note_microg_updated(store: &dyn SettingsStore, user: &str, package: &GappsPackage) {
    let package = GappsPackage {
        updated_unix_ms: crate::backup::now_ms(),
        ..package.clone()
    };
    if let Err(why) = store.set_gapps(user, Some(&package)) {
        eprintln!("gapps: when {user}'s microG was updated is not recorded: {why}");
    }
}

/// How many times one boot's upkeep is tried while the guest has not said where its add-ons
/// stand, before that boot goes without it.
const ADDON_UPKEEP_TRIES: u32 = 30;

/// Deletes the Google apps image a DSA from before the add-on disk left on `user`'s Android
/// disk, `android`, which is of no more use.
fn remove_gapps_left_on_data(user: &str, android: &dyn AndroidUser) {
    match android.remove_gapps() {
        Ok(_) => eprintln!(
            "gapps: deleted the Google apps image an older DSA left on {user}'s Android disk"
        ),
        Err(InstallError::NotRunning(why) | InstallError::Refused(why)) => eprintln!(
            "gapps: {user}'s Android did not delete the Google apps image an older DSA left on \
             its disk ({why}); it goes at a later start"
        ),
    }
}

/// How long the service waits before it tries again to download the builds a user's Google apps
/// image is made again from, when it could not (no connection, the file host failed).
const GAPPS_RETRY: Duration = Duration::from_secs(15 * 60);

/// How making a user's Google apps image again went, the last time it did not succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GappsRebuildFailed {
    /// The builds could not be downloaded. The image the user has stays in use, and the thread
    /// making it again tries again after [`GAPPS_RETRY`].
    Retrying,
    /// The builds were downloaded, but no image could be made of them or put on the add-on
    /// disk. Since each try downloads the builds again, the service does not try again until it
    /// starts again, or the user installs Google Play.
    Refused,
}

/// How a thread making a user's Google apps image again ended.
enum GappsRebuildEnd {
    /// The image is on the add-on disk.
    Made,
    /// Nothing is left to do: the user installed or removed Google Play meanwhile, or the
    /// service is gone.
    Left,
    /// See [`GappsRebuildFailed::Refused`].
    Refused,
}

/// Makes `user`'s Google apps image again for their installed `package`, on a thread of its
/// own ([`AndroidApi::start_gapps_work`]). Nothing is kept once an image is made, so
/// first, without holding the service or any lock, it downloads the newest builds for `target`
/// (the guest's API level and architecture) again. Then, holding the lock on add-on changes, it
/// makes the image of them, unless the user changed or removed Google Play meanwhile, and the
/// builds are deleted. When the download fails, the image the user has stays in use, and it
/// tries again after the service's retry wait, for as long as the record stays the same.
fn rebuild_gapps_apart(
    service: &std::sync::Weak<HostApiService>,
    user: &str,
    package: &GappsPackage,
    target: gapps::Target,
) -> GappsRebuildEnd {
    if package.kind() == Kind::Microg {
        eprintln!(
            "gapps: {user}'s image of microG {} is of an older format or lost; DSA keeps no \
             download, so it downloads microG's newest release again to make it again",
            package.version
        );
    } else if package.outdated() || !package.services_update_needed() {
        eprintln!(
            "gapps: {user}'s Google apps image (LiteGapps {} {}) is of an older format or lost; \
             DSA keeps no build, so it downloads LiteGapps' newest builds for {} Android at API \
             level {} again to make it again",
            package.variant, package.version, target.arch, target.sdk
        );
    } else {
        eprintln!(
            "gapps: {user}'s Google apps image (LiteGapps {} {} for Android {}) holds Google Play \
             services that do not work on that Android; DSA keeps no build, so it downloads \
             LiteGapps' newest builds for {} Android at API level {} and the next Android \
             version again, to make it again with Google Play services from the latter",
            package.variant, package.version, package.android_version, target.arch, target.sdk
        );
    }
    loop {
        let Some((source, retry)) = service.upgrade().and_then(|service| {
            let android = service.guest::<AndroidApi>()?;
            Some((android.gapps.clone()?, android.gapps_retry))
        }) else {
            return GappsRebuildEnd::Left;
        };
        // This logs what it downloads, and that it is deleted once the image is made.
        let downloaded = source.download_again(user, package.kind(), &target, &mut |_| {});
        let Some(running) = service.upgrade() else {
            return GappsRebuildEnd::Left;
        };
        let Some(android) = running.guest::<AndroidApi>() else {
            return GappsRebuildEnd::Left;
        };
        let downloaded = match downloaded {
            Ok(downloaded) => downloaded,
            Err(why) => {
                eprintln!(
                    "gapps: the builds to make {user}'s Google apps image again could not be \
                     downloaded ({why}); the image they have stays in use, and DSA tries again \
                     in {} minutes",
                    retry.as_secs().div_ceil(60)
                );
                android
                    .gapps_rebuild_failed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(user.to_string(), GappsRebuildFailed::Retrying);
                android.gapps_rebuild_told.ring();
                drop(running);
                if !wait_to_retry_gapps(service, user, package, retry) {
                    return GappsRebuildEnd::Left;
                }
                continue;
            }
        };
        let Some((store, _)) = running.settings_store() else {
            return GappsRebuildEnd::Left;
        };
        let _change = android.addon_change.begin();
        match store.gapps(user) {
            Ok(now) if now.as_ref() == Some(package) => {}
            Ok(_) => {
                eprintln!(
                    "gapps: {user} installed or removed Google Play while their image was being \
                     made again; it is left as they made it"
                );
                return GappsRebuildEnd::Left;
            }
            Err(why) => {
                eprintln!("gapps: {user}'s Google apps are not known ({why})");
                return GappsRebuildEnd::Refused;
            }
        }
        let disk = match android.addon_disk(user) {
            Ok(disk) => disk,
            Err(why) => {
                eprintln!("gapps: {user}'s Google apps image cannot be made again now: {why}");
                return GappsRebuildEnd::Refused;
            }
        };
        if !android.rebuild_gapps(&running, user, &**store, &source, &disk, downloaded) {
            return GappsRebuildEnd::Refused;
        }
        // A copy an older DSA left on the Android disk is of no more use.
        if let Ok(guest) = running.guests().guest(user) {
            let part = android.android_parts.of(&*guest);
            if part.gapps().is_some_and(|guest| guest.left_on_data) {
                remove_gapps_left_on_data(user, part);
            }
        }
        return GappsRebuildEnd::Made;
    }
}

/// Looks for a newer microG than `user`'s Android has, on a thread of its own, in each turn of the
/// update checks ([`AndroidApi::microg_upkeep`]). It reads the description of microG's newest
/// release alone, and downloads the release only when it is newer.
/// That is installed over the one in Android, and the image is made of it when it asks for
/// permissions the image's list does not name, which it then has from the next start. Without a
/// connection nothing is done until the next start of Android or the next turn, and the log alone
/// says so: what the user has goes on working. Where the organization's policy or the computer's
/// install policy forbids microG, nothing is asked for.
fn update_microg_apart(
    service: &std::sync::Weak<HostApiService>,
    user: &str,
    package: &GappsPackage,
    target: gapps::Target,
) -> GappsRebuildEnd {
    /// The service, its Android part and `user`'s running guest, for one step.
    fn running(
        service: &std::sync::Weak<HostApiService>,
        user: &str,
    ) -> Option<(Arc<HostApiService>, Arc<dyn UserAndroid>)> {
        let service = service.upgrade()?;
        let guest = service.guests().guest(user).ok()?;
        Some((service, guest))
    }
    let looked = running(service, user).and_then(|(service, guest)| {
        let android = service.guest::<AndroidApi>()?;
        let (store, _) = service.settings_store()?;
        if let Err(why) = microg_admitted(&**store) {
            eprintln!("gapps: no newer microG is looked for, for {user}: {why}");
            return None;
        }
        let play = play_packages(android.android_parts.of(&*guest)).ok()?;
        Some((android.gapps.clone()?, play))
    });
    let Some((source, play)) = looked.filter(|(_, play)| play.microg()) else {
        return GappsRebuildEnd::Left;
    };
    let downloaded = source.microg_is_newer(&play).and_then(|newer| {
        newer
            .then(|| source.download_again(user, Kind::Microg, &target, &mut |_| {}))
            .transpose()
    });
    let downloaded = match downloaded {
        Ok(Some(downloaded)) => downloaded,
        Ok(None) => return GappsRebuildEnd::Left,
        Err(why) => {
            eprintln!(
                "gapps: a newer microG for {user}'s Android could not be looked for ({why}); the \
                 one it has stays, and DSA looks again at its next start"
            );
            if let Some(service) = service.upgrade() {
                if let Some(android) = service.guest::<AndroidApi>() {
                    let mut looks = android
                        .microg_looks
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(look) = looks.get_mut(user) {
                        look.failed = true;
                    }
                }
            }
            return GappsRebuildEnd::Left;
        }
    };
    let Some((service, guest)) = running(service, user) else {
        return GappsRebuildEnd::Left;
    };
    let (Some(android), Some((store, _))) =
        (service.guest::<AndroidApi>(), service.settings_store())
    else {
        return GappsRebuildEnd::Left;
    };
    let _change = android.addon_change.begin();
    // The user may have removed it, or installed it again, meanwhile.
    if store.gapps(user).ok().flatten().as_ref() != Some(package) {
        return GappsRebuildEnd::Left;
    }
    let part = android.android_parts.of(&*guest);
    let (Ok(play), Some(facts)) = (play_packages(part), part.gapps()) else {
        return GappsRebuildEnd::Left;
    };
    if !facts.active || !play.microg() {
        return GappsRebuildEnd::Left;
    }
    match install_microg_over(part, user, &downloaded, &play, &facts.abi) {
        Ok(true) => note_microg_updated(&**store, user, package),
        Ok(false) => return GappsRebuildEnd::Left,
        Err(why) => {
            eprintln!("gapps: the newer microG is not in {user}'s Android: {why}");
            return GappsRebuildEnd::Left;
        }
    }
    if downloaded.package().permissions == package.permissions {
        return GappsRebuildEnd::Left;
    }
    match android.addon_disk(user) {
        Ok(disk) if android.rebuild_gapps(&service, user, &**store, &source, &disk, downloaded) => {
            GappsRebuildEnd::Made
        }
        // The image Android has goes on working: the new version only goes without the new
        // permissions.
        _ => GappsRebuildEnd::Left,
    }
}

/// Waits `wait` before the next try at downloading the builds for `user`'s image, looking at each
/// change to an add-on whether there is still something to try for. `false` when there is not: the service is
/// gone, or the user installed or removed Google Play meanwhile, so their record is no longer
/// `package`.
fn wait_to_retry_gapps(
    service: &std::sync::Weak<HostApiService>,
    user: &str,
    package: &GappsPackage,
    wait: Duration,
) -> bool {
    let until = Instant::now() + wait;
    let ended = crate::queue::Bell::new();
    // Let go of at the next ring once this wait is over.
    let _over = CloseOnDrop(ended.closer());
    match service.upgrade() {
        Some(running) => match running.guest::<AndroidApi>() {
            Some(android) => android.addon_change.ended.add(ended.clone()),
            None => return false,
        },
        None => return false,
    }
    let mut seen = 0;
    loop {
        let Some(running) = service.upgrade() else {
            return false;
        };
        let same = running.settings_store().is_some_and(|(store, _)| {
            store
                .gapps(user)
                .is_ok_and(|now| now.as_ref() == Some(package))
        });
        drop(running);
        if !same {
            return false;
        }
        if Instant::now() >= until {
            return true;
        }
        ended.wait_until(&mut seen, Some(until));
    }
}

/// Closes what it names when it is dropped.
struct CloseOnDrop(dsa_transport::Closer);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Runs each boot's upkeep of the add-ons ([`AndroidApi::addon_upkeep`]) once that boot
/// reaches its desktop, until `stop` is set or the service is gone. Boots are told apart by their
/// number, so one that follows another before this looks again gets its own upkeep. It sleeps until
/// a user's Android is made, changes its state or says late where its add-ons stand, a change to an
/// add-on ends, or the update checks have a turn, in which a newer microG is looked for too.
fn addon_upkeep_loop(service: std::sync::Weak<HostApiService>, stop: Stop) {
    // Each user's boot this has looked after, how many times, and whether that is done.
    let mut boots: HashMap<String, (Option<u64>, u32, bool)> = HashMap::new();
    let changed = crate::queue::Bell::new();
    let _stopping = stop.close_on_stop(changed.closer());
    match service.upgrade() {
        Some(running) => {
            running.guests().ring_on_change(&changed);
            if let Some(android) = running.guest::<AndroidApi>() {
                android.addon_change.ended.add(changed.clone());
                if let Some(turns) = &android.update_turns {
                    turns.ring_on_turn(&changed);
                }
            }
        }
        None => return,
    }
    let mut seen = 0;
    while !stop.is_stopped() {
        let Some(running) = service.upgrade() else {
            return;
        };
        let Some(android) = running.guest::<AndroidApi>() else {
            return;
        };
        let users = running.guests().running();
        let up = |user: &str| {
            users.iter().any(|(u, state)| {
                u == user
                    && matches!(
                        state,
                        SessionState::Active | SessionState::Dozing | SessionState::Frozen
                    )
            })
        };
        boots.retain(|user, _| up(user));
        for (user, state) in &users {
            if *state != SessionState::Active {
                continue;
            }
            // Read before the upkeep: when Android starts again meanwhile, that boot is another.
            let boot = android.running_boot(&running, user);
            let (_, tried, done) = boots
                .entry(user.clone())
                .and_modify(|seen| {
                    if seen.0 != boot {
                        *seen = (boot, 0, false);
                    }
                })
                .or_insert((boot, 0, false));
            if !*done {
                let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    android.addon_upkeep(&running, user)
                }));
                *tried += 1;
                *done = caught.unwrap_or(true) || *tried >= ADDON_UPKEEP_TRIES;
            }
            if *done {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    android.microg_upkeep(&running, user, boot)
                }));
            }
        }
        drop(running);
        if !changed.wait(&mut seen) {
            return;
        }
    }
}

/// Says where a user's add-on disk is, by user, or why they have none.
pub type AddonDiskSource = Arc<dyn Fn(&str) -> Result<AddonDisk, String> + Send + Sync>;

/// Says which default ARM translation package the image a user's Android starts from carries,
/// by user: `None` for an image that has none, as every arm64 image.
pub type DefaultArmTranslationSource = Arc<dyn Fn(&str) -> Option<Package> + Send + Sync>;

/// Says whether the computer's authorization service, at its default settings, keeps no record
/// of which administrator approved a root request (polkit after 126 on Linux). The platform
/// keeps the answer up to date from the system's own events; this only reads it.
pub type ApproverRecordSource = Arc<dyn Fn() -> bool + Send + Sync>;

/// Has `android` (the Android of `user`) follow what the organization's policy and the
/// settings in `store` decide now: the install policy, root elevation, and developer mode with
/// adb. Called for every running Android when the organization's policy changes.
fn apply_managed(android: &dyn AndroidUser, store: &dyn SettingsStore, user: &str) {
    crate::install_policy::apply(android, store);
    crate::root_elevation::apply(android, store, user);
    match store.get(user) {
        Ok(settings) => {
            if let Err(why) = android.developer_mode(
                settings.android().developer_mode,
                settings.android().adb_port,
            ) {
                eprintln!("organization policy: developer mode for {user}: {why}");
            }
        }
        Err(why) => eprintln!("organization policy: the settings of {user}: {why}"),
    }
}

/// The content of an APK a client sends, read from its ApkChunk frames as the install needs it.
/// Anything else the client sends, a frame that cannot be read, more bytes than announced, or a
/// gap longer than [`APK_CHUNK_WAIT`] ends the content with an error, and the install with it.
struct ApkChunks<'a> {
    connection: &'a mut dyn Connection,
    user: &'a str,
    /// The bytes announced that have not arrived yet.
    left: u64,
    piece: Vec<u8>,
    /// How much of `piece` has been read.
    at: usize,
}

impl Read for ApkChunks<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.at == self.piece.len() {
            if self.left == 0 {
                return Ok(0);
            }
            let frame = self
                .connection
                .recv(Some(APK_CHUNK_WAIT))
                .map_err(|error| {
                    eprintln!(
                        "install: the APK from {} did not arrive whole ({error})",
                        self.user
                    );
                    io::Error::other(error.to_string())
                })?;
            match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::ApkChunk(chunk)),
                }) if chunk.data.len() as u64 <= self.left => {
                    self.left -= chunk.data.len() as u64;
                    self.piece = chunk.data;
                    self.at = 0;
                }
                Ok(Envelope {
                    body: Some(Body::ApkChunk(_)),
                }) => {
                    eprintln!(
                        "install: a client of {} sent more of its APK than it announced",
                        self.user
                    );
                    return Err(io::Error::other("more bytes arrived than were announced"));
                }
                Ok(_) | Err(_) => {
                    eprintln!(
                        "install: a client of {} sent something other than a piece of its APK; \
                         dropping the install",
                        self.user
                    );
                    return Err(io::Error::other(
                        "something other than a piece of the APK arrived",
                    ));
                }
            }
        }
        let length = buf.len().min(self.piece.len() - self.at);
        buf[..length].copy_from_slice(&self.piece[self.at..self.at + length]);
        self.at += length;
        Ok(length)
    }
}

/// How long the service waits for the next piece of an APK a client sends. A client reads the
/// file as it sends it, so a gap this long means it is stuck or gone.
const APK_CHUNK_WAIT: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::{Bell, Bells};
    use std::sync::mpsc::{channel, RecvTimeoutError, Sender};

    /// Tells each look at which Android runs, and keeps the bell of who follows them.
    struct NoneRun {
        looked: Mutex<Sender<()>>,
        changed: Arc<Bells>,
    }

    impl crate::host_api::UserGuests<dyn UserAndroid> for NoneRun {
        fn guest(&self, _: &str) -> Result<Arc<dyn UserAndroid>, String> {
            Err("no Android here".into())
        }
        fn running(&self) -> Vec<(String, SessionState)> {
            let _ = self.looked.lock().unwrap().send(());
            Vec::new()
        }
        fn stop_all(&self, _: Duration) -> Vec<(String, SessionState)> {
            Vec::new()
        }
        fn ring_on_change(&self, bell: &Bell) {
            self.changed.add(bell.clone());
        }
    }

    #[test]
    fn nfr3_the_add_ons_upkeep_looks_only_when_an_android_or_an_add_on_changed() {
        let long = Duration::from_secs(10);
        let (tell, looks) = channel();
        let changed = Arc::new(Bells::default());
        let guests = NoneRun {
            looked: Mutex::new(tell),
            changed: Arc::clone(&changed),
        };
        let service = Arc::new(
            HostApiService::new(Arc::new(guests), "test service")
                .with_gapps_retry(Duration::from_secs(1)),
        );
        let stop = Stop::new();
        let upkeep = {
            let (service, stop) = (Arc::downgrade(&service), stop.clone());
            thread::spawn(move || addon_upkeep_loop(service, stop))
        };
        looks.recv_timeout(long).expect("it looks as it begins");
        assert_eq!(
            looks.recv_timeout(Duration::from_secs(3)),
            Err(RecvTimeoutError::Timeout),
            "nothing changed, and it looked again"
        );
        changed.ring();
        looks.recv_timeout(long).expect("an Android changed");
        let android = service.guest::<AndroidApi>().expect("the Android part");
        drop(android.addon_change.begin());
        looks
            .recv_timeout(long)
            .expect("a change to an add-on ended");
        stop.stop();
        upkeep.join().unwrap();
    }
}
