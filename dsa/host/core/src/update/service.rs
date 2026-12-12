//! Updates as the service runs them: the periodic check, and a user's Android that boots a
//! new image on trial.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ed25519_dalek::VerifyingKey;

use super::alerts::{AlertKind, Subject, UpdateAlert, UpdateAlerts};
use super::manifest::{self, ImageEntry};
use super::policy::{decide_for, decide_on_channel, Decision, InstalledImage};
use super::program::ReleaseChannel;
use super::restart::ImageRestart;
use super::store::{Fetch, ImageStore, Recovery};
use super::trial::{self, Boot, Outcome};
use super::versions::{
    prerelease_image_list_url, AndroidVersions, Channel, ChooseError, VersionReport,
};
use super::UpdateError;
use crate::accessibility::{AccessibilityWatch, ActionRequest};
use crate::apk::{InstallOutcome, InstallPart, InstalledPackage};
use crate::apps::UninstallOutcome;
use crate::background::{BackgroundApp, BackgroundWatch, MediaSession};
use crate::host_api::InstallError;
use crate::host_api::UserAndroid;
use crate::host_config::UpdateSettings;
use crate::ime::ImeEvent;
use crate::input::PointerEvent;
use crate::keys::KeyEvent;
use crate::memory::GuestMemoryReport;
use crate::print::{PrintEvent, PrintOutcome};
use crate::session::BackgroundRequest;
use crate::session::{BootProblem, Session, SessionState, StopReason};
use crate::settings::SettingsStore;
use crate::tasks::{AppSettingsPage, TaskRequest, TaskRequestError, TaskWatch};
use crate::widgets::{WidgetError, WidgetGallery, WidgetPreview, WidgetProvider, WidgetSize};

/// The latest news about the image, shared by every user's Android: in words for `dsa status`
/// and the settings app, and as the alerts each user's desktop shows.
#[derive(Default)]
pub struct UpdateNotices {
    text: Mutex<Option<String>>,
    alerts: UpdateAlerts,
    /// Rung after a notice is set and after a trial boot is over
    /// ([`UpdateNotices::ring_on_change`]).
    changed: crate::queue::Bells,
}

impl UpdateNotices {
    pub fn set(&self, notice: impl Into<String>) {
        *self.text.lock().unwrap_or_else(|e| e.into_inner()) = Some(notice.into());
        self.changed.ring();
    }

    /// Rings `bell` after each notice is set and after each trial boot of a new image is over
    /// (whatever it decided), for tests that wait for the trial's word.
    pub fn ring_on_change(&self, bell: &crate::queue::Bell) {
        self.changed.add(bell.clone());
    }
    pub fn get(&self) -> Option<String> {
        self.text.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Raises `alert` for every user's desktop, once for its version.
    pub fn raise(&self, alert: UpdateAlert) -> bool {
        self.alerts.raise(alert)
    }

    /// The alerts raised, and which each user was told.
    pub fn alerts(&self) -> &UpdateAlerts {
        &self.alerts
    }
}

/// A request for the update service to check for images now rather than at its next turn,
/// set when the user chooses another Android version.
#[derive(Default)]
pub struct CheckNow(AtomicBool);

impl CheckNow {
    pub fn request(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    /// Whether a check was asked for since the last call.
    pub fn take(&self) -> bool {
        self.0.swap(false, Ordering::SeqCst)
    }
}

/// The Android version of a service that keeps its images in `store`.
pub struct StoreVersions {
    pub store: Arc<ImageStore>,
    pub notices: Arc<UpdateNotices>,
    pub check_now: Arc<CheckNow>,
    /// Whether every user of the computer boots from `store`, so that only an administrator
    /// may choose for them all. A store a user keeps for themselves is theirs to choose.
    pub shared_by_users: bool,
}

impl AndroidVersions for StoreVersions {
    fn needs_administrator(&self) -> bool {
        self.shared_by_users
    }

    fn report(&self) -> Result<VersionReport, String> {
        self.store
            .report(self.notices.get())
            .map_err(|e| e.to_string())
    }

    fn choose(&self, channel: Channel, erase_data: bool) -> Result<VersionReport, ChooseError> {
        let before = self.store.state().ok().map(|state| state.current.version);
        let retried = self.store.choose_retrying(channel, erase_data)?;
        // An image still on this computer went back on trial at once.
        let on_trial_again = self
            .store
            .state()
            .ok()
            .filter(|state| state.on_trial && before.as_ref() != Some(&state.current.version))
            .map(|state| state.current.version);
        if let Some(version) = on_trial_again {
            self.notices.set(format!(
                "Android {version} did not start on this computer before and is tried again: it \
                 is still on this computer, so it boots the next time Android starts (going back \
                 if it fails again)"
            ));
        } else if !retried.is_empty() {
            self.notices.set(format!(
                "Android {} did not start on this computer before and is tried again: the \
                 service downloads it now, and it boots the next time Android starts (going \
                 back if it fails again)",
                retried.join(", ")
            ));
        } else if self.store.switch_pending() {
            let report = self.report().map_err(ChooseError::Store)?;
            let notice = format!(
                "Android {} is chosen; the service downloads it now and it is used the next \
                 time Android starts",
                report.target_major
            );
            self.notices.set(notice);
        }
        self.check_now.request();
        self.report().map_err(ChooseError::Store)
    }
}

/// Reads the release list at `list_url` (signature at `list_url` + `.sig`), and downloads
/// the image to move to, if there is one. Returns the news for the user.
pub fn check(
    store: &ImageStore,
    fetch: &dyn Fetch,
    list_url: &str,
    keys: &[VerifyingKey],
) -> Result<Option<String>, UpdateError> {
    check_reporting(store, fetch, list_url, keys, &mut |_| {})
}

/// How far the download of an image has got.
#[derive(Debug, Clone, Copy)]
pub struct Download<'a> {
    pub image: &'a ImageEntry,
    /// Bytes of the image's files downloaded so far.
    pub done: u64,
    /// Bytes of all its files, as the release list gives them.
    pub total: u64,
}

impl Download<'_> {
    /// The download in words, for `dsa status`.
    pub fn notice(&self) -> String {
        let percent = (self.done as u128 * 100)
            .checked_div(self.total as u128)
            .unwrap_or(100);
        format!(
            "downloading Android {}: {percent}% ({} of {} GB)",
            self.image.version,
            gigabytes(self.done),
            gigabytes(self.total)
        )
    }
}

/// Gigabytes with at most two decimals and no trailing zeros: 1.8, 0.45, 0.
fn gigabytes(bytes: u64) -> String {
    let text = format!("{:.2}", bytes as f64 / 1e9);
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// [`check`], calling `downloading` once before the download of a new image starts
/// (`done` is 0) and again as it goes. A download takes minutes, and the user can be told
/// what is happening meanwhile.
pub fn check_reporting(
    store: &ImageStore,
    fetch: &dyn Fetch,
    list_url: &str,
    keys: &[VerifyingKey],
    downloading: &mut dyn FnMut(&Download),
) -> Result<Option<String>, UpdateError> {
    let (list, signature) = fetch_list(fetch, list_url)?;
    apply_list(store, fetch, &list, &signature, keys, None, downloading)
}

/// [`check_reporting`] for a computer on the release channel `release`, as the service's
/// periodic check runs it. `list_url` is the stable image list (`images.json`). On the
/// pre-release channel the pre-release list beside it (`images-prerelease.json`) is read
/// instead, which names the stable images too; while it cannot be fetched (no pre-release
/// image was published yet) the stable list is read. Whatever list is read, only the images
/// the channel takes are chosen ([`decide_on_channel`]), so a computer on the stable channel
/// never moves to a pre-release or development image.
pub fn check_on_channel(
    store: &ImageStore,
    fetch: &dyn Fetch,
    list_url: &str,
    keys: &[VerifyingKey],
    release: ReleaseChannel,
    downloading: &mut dyn FnMut(&Download),
) -> Result<Option<String>, UpdateError> {
    let prerelease = match release {
        ReleaseChannel::Prerelease => prerelease_image_list_url(list_url),
        ReleaseChannel::Stable => None,
    };
    let (list, signature) = match prerelease {
        Some(url) => fetch_list(fetch, &url).or_else(|_| fetch_list(fetch, list_url))?,
        None => fetch_list(fetch, list_url)?,
    };
    apply_list(
        store,
        fetch,
        &list,
        &signature,
        keys,
        Some(release),
        downloading,
    )
}

/// The release list at `list_url` and its signature at `list_url` + `.sig`.
fn fetch_list(fetch: &dyn Fetch, list_url: &str) -> Result<(Vec<u8>, String), UpdateError> {
    let mut list = Vec::new();
    fetch
        .fetch(list_url, &mut list)
        .map_err(|e| UpdateError::Download(format!("the release list: {e}")))?;
    let mut signature = Vec::new();
    fetch
        .fetch(&format!("{list_url}.sig"), &mut signature)
        .map_err(|e| UpdateError::BadSignature(format!("fetching the signature: {e}")))?;
    Ok((list, String::from_utf8_lossy(&signature).into_owned()))
}

/// Checks the signature of `list`, and downloads the image to move to, if there is one:
/// among the images `release` takes, or among all of them without a channel.
fn apply_list(
    store: &ImageStore,
    fetch: &dyn Fetch,
    list: &[u8],
    signature: &str,
    keys: &[VerifyingKey],
    release: Option<ReleaseChannel>,
    downloading: &mut dyn FnMut(&Download),
) -> Result<Option<String>, UpdateError> {
    let manifest = manifest::verify(list, signature, keys)?;
    let moved_up = store.follow_supported(&manifest.supported_majors)?;
    let state = store.state()?;
    // An image on trial that may still start is waited for; one that failed with no image to
    // go back to is replaced by a newer one, which is the way out of it.
    if state.trial_holds_updates() {
        return Ok(moved_up);
    }
    if let Some(pinned) = state.pinned_major() {
        if !manifest.supported_majors.contains(&pinned) {
            return Ok(Some(super::store::pinned_unsupported(pinned)));
        }
    }
    let decision = match release {
        Some(release) => decide_on_channel(
            &state.current,
            &manifest,
            &state.failed,
            state.channel,
            state.older_allowed,
            release,
        ),
        None => decide_for(
            &state.current,
            &manifest,
            &state.failed,
            state.channel,
            state.older_allowed,
        ),
    };
    match decision {
        Decision::UpToDate => Ok(moved_up),
        Decision::Unsupported(why) => Ok(Some(why)),
        Decision::FailedHere(images) => Ok(Some(failed_here_notice(
            &state.current,
            &images,
            &state.failed_reasons,
            &manifest.supported_majors,
        ))),
        Decision::Apply(image) => {
            let total = image.files.iter().map(|file| file.size).sum();
            downloading(&Download {
                image: &image,
                done: 0,
                total,
            });
            store.stage_reporting(&image, &manifest, fetch, &mut |done| {
                downloading(&Download {
                    image: &image,
                    done,
                    total,
                })
            })?;
            Ok(Some(format!(
                "Android {} is downloaded and will be used the next time Android starts",
                image.version
            )))
        }
    }
}

/// How to collect the logs to report a failure with, as the user types it.
const COLLECT_LOGS: &str = "dsa logs collect -o dsa-logs.zip";

/// The news when nothing can be installed because every image that would replace `installed`
/// (no longer supported, or no image at all) failed to start on this computer: which images,
/// why each did as far as `reasons` recorded it, how to try again, and how to report it.
fn failed_here_notice(
    installed: &InstalledImage,
    failed: &[ImageEntry],
    reasons: &BTreeMap<String, String>,
    supported: &[u32],
) -> String {
    let mut words = vec![if installed.is_none() {
        "No Android image is installed, because the images available for this computer failed \
         to start on it."
            .to_string()
    } else {
        format!(
            "Android {} ({}) is no longer supported (supported: Android {}), and the images to \
             move to failed to start on this computer.",
            installed.android_major,
            installed.version,
            supported
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    }];
    for image in failed {
        words.push(match reasons.get(&image.version) {
            Some(why) => format!(
                "Android {} did not start: {}.",
                image.version,
                why.trim_end_matches('.')
            ),
            None => format!("Android {} did not start.", image.version),
        });
    }
    let major = failed.first().map_or_else(
        || "latest".to_string(),
        |image| image.android_major.to_string(),
    );
    words.push(format!(
        "The service does not download them again by itself. To try again, choose a version \
         under Updates in the settings app (or press Check now there), or run `dsa android use \
         {major}`. If it fails again, collect the logs with `{COLLECT_LOGS}` and attach the \
         file to your report."
    ));
    words.join(" ")
}

/// [`check_on_channel`], and raises on `notices` the alert that an image is downloaded and
/// waits for the next start, when the check put one in place. The service's periodic check
/// runs this with the computer's release channel, so every user's desktop is told before the
/// update is applied.
pub fn check_alerting(
    store: &ImageStore,
    fetch: &dyn Fetch,
    list_url: &str,
    keys: &[VerifyingKey],
    release: ReleaseChannel,
    notices: &UpdateNotices,
    downloading: &mut dyn FnMut(&Download),
) -> Result<Option<String>, UpdateError> {
    let before = store.state().ok().map(|state| state.current.version);
    let news = check_on_channel(store, fetch, list_url, keys, release, downloading)?;
    if let Ok(after) = store.state() {
        if after.on_trial && before.as_ref() != Some(&after.current.version) {
            notices.raise(UpdateAlert::new(
                Subject::Android,
                AlertKind::Ready,
                after.current.version,
            ));
        }
    }
    Ok(news)
}

/// At a service's start: tries the images again that failed here only because of the host
/// ([`ImageStore::forget_host_failures`]), when `host_can_run_vms` says that cause is gone.
/// While the computer still cannot run a VM they stay where they are: a start fails for the
/// computer's sake either way, and is not blamed on any image. Returns the line for the
/// service's log, when there is news.
pub fn retry_host_failures(store: &ImageStore, host_can_run_vms: bool) -> Option<String> {
    if !host_can_run_vms {
        return None;
    }
    match store.forget_host_failures() {
        Ok(forgotten) if forgotten.is_empty() => None,
        Ok(forgotten) => {
            let on_trial = store
                .state()
                .ok()
                .filter(|state| state.on_trial && forgotten.contains(&state.current.version))
                .map(|state| state.current.version);
            Some(match on_trial {
                Some(version) => format!(
                    "Android {} failed here only because of this computer, which can run Android \
                     now; Android {version} is still on this computer and is on trial again: it \
                     boots the next time Android starts",
                    forgotten.join(", ")
                ),
                None => format!(
                    "Android {} failed here only because of this computer, which can run Android \
                     now; the service downloads and tries them again",
                    forgotten.join(", ")
                ),
            })
        }
        Err(error) => Some(format!(
            "the images that failed here because of this computer are not tried again: {error}"
        )),
    }
}

/// When the image check runs next. A check scheduled while an image was in place stands,
/// unless none is left now (the first image failed its first boot): then waiting for the
/// regular interval would leave the user with no Android for that long, so it runs now if
/// it was due later than `retry`.
pub fn next_image_check(
    scheduled: Instant,
    now: Instant,
    has_image: bool,
    retry: Duration,
) -> Instant {
    if !has_image && scheduled > now + retry {
        now
    } else {
        scheduled
    }
}

/// Boots a session as [`trial::start`] needs it. The session's launcher reads the current
/// image from the store itself, so the image folder passed in is not used here.
pub struct SessionBoot {
    session: Arc<Session>,
    /// Why the last boot stopped, when it stopped rather than stalled or ran out of time.
    stopped: Option<StopReason>,
}

impl SessionBoot {
    pub fn new(session: Arc<Session>) -> SessionBoot {
        SessionBoot {
            session,
            stopped: None,
        }
    }
}

impl Boot for SessionBoot {
    /// A disk made under other signing keys stops the agent whichever image runs on it, and a
    /// start the host refused never ran the image at all. Only this boot's own stop counts:
    /// the session keeps the reason of an earlier stop until the next one, and a boot that ran
    /// the guest and then stalled or ran out of time is the image's even when the start before
    /// it was refused by the host.
    fn image_to_blame(&self) -> bool {
        if matches!(
            self.session.problem(),
            Some(BootProblem::DiskFromOtherKeys { .. })
        ) {
            return false;
        }
        match &self.stopped {
            // The boot stalled or ran out of time while the guest ran.
            None => true,
            Some(reason) => guest_failed(reason),
        }
    }

    fn boot(
        &mut self,
        _image: &InstalledImage,
        _image_dir: &std::path::Path,
        timeout: Duration,
    ) -> Result<(), String> {
        self.stopped = None;
        let session = Arc::clone(&self.session);
        let events = session.events();
        session.start();
        let mut deadline = Instant::now() + timeout;
        loop {
            // A session already stalled for the image's sake fails the boot now, even when the
            // problem changed after the Stalled event (a missing prerequisite that came back,
            // then an agent that never connects): the event is not sent again for it.
            if session.state() == SessionState::Stalled {
                match session.problem() {
                    Some(BootProblem::Prerequisite(_)) | None => {}
                    Some(problem) => return Err(problem.to_string()),
                }
            }
            // What the guest cannot run without being missing says nothing about the image, so
            // the time on trial starts again once it is there.
            if matches!(session.problem(), Some(BootProblem::Prerequisite(_))) {
                deadline = Instant::now() + timeout;
            }
            let left = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(1));
            match events.recv_timeout(left) {
                Ok(event) if event.state == SessionState::Active => return Ok(()),
                Ok(event) if event.state == SessionState::Stalled => match session.problem() {
                    // Not the image's fault; the same when it moved on again in between.
                    Some(BootProblem::Prerequisite(_)) | None => {}
                    Some(problem) => return Err(problem.to_string()),
                },
                Ok(event) if event.state == SessionState::Stopped => {
                    self.stopped = event.reason.clone();
                    return Err(event
                        .reason
                        .map(|reason| reason.to_string())
                        .unwrap_or_else(|| "it stopped while starting".into()));
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "it did not finish booting within {} seconds",
                        timeout.as_secs()
                    ))
                }
            }
        }
    }

    fn halt(&mut self) {
        // A stop that failed leaves the session in Stopping, where a start is ignored; asking
        // again retries it, so the previous image is not kept from booting by it.
        for _ in 0..2 {
            self.session.stop();
            if self
                .session
                .wait_for(SessionState::Stopped, Duration::from_secs(120))
            {
                return;
            }
        }
    }
}

/// Whether a boot that stopped for `reason` failed in the guest: Android ran and did not
/// finish starting, or the host's verified boot refused the image. Everything else (the host
/// could not run Android, a stop someone asked for, a host that could not listen or stop)
/// says nothing about the image.
fn guest_failed(reason: &StopReason) -> bool {
    match reason {
        StopReason::GuestExited { .. }
        | StopReason::GuestCrashed { .. }
        | StopReason::AgentDidNotConnect { .. }
        | StopReason::HandshakeRejected(_)
        | StopReason::GuestFromOtherRelease(_)
        | StopReason::ChannelLost(_) => true,
        // Only the guest's side of a refused start: the session reports a start the host
        // could not make as HostFailed.
        StopReason::GuestFailedToStart(_) => true,
        StopReason::Requested
        | StopReason::HostFailed { .. }
        | StopReason::ListenerFailed(_)
        | StopReason::StopFailed(_)
        | StopReason::PrerequisiteLost(_) => false,
    }
}

/// A user's rollback while it runs. The guest belongs to it until the previous image has
/// booted or failed to: a stop asked for meanwhile (`dsa stop`, a restart from the tray) is
/// remembered and made once the rollback is over. Stopping in the middle used to cancel the
/// previous image's boot, which left the user with no Android and a rollback reported as
/// failed although nothing was wrong with the previous image.
#[derive(Default)]
pub struct Rollback(Mutex<RollbackState>, crate::queue::Bells);

#[derive(Default)]
struct RollbackState {
    running: bool,
    stop_asked: bool,
}

impl Rollback {
    fn lock(&self) -> std::sync::MutexGuard<'_, RollbackState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a rollback runs now.
    pub fn running(&self) -> bool {
        self.lock().running
    }

    fn begin(&self) {
        *self.lock() = RollbackState {
            running: true,
            stop_asked: false,
        };
        self.1.ring();
    }

    /// Ends the rollback. Returns whether a stop was asked for while it ran.
    fn end(&self) -> bool {
        let mut state = self.lock();
        state.running = false;
        let asked = std::mem::take(&mut state.stop_asked);
        drop(state);
        self.1.ring();
        asked
    }

    /// Rings `bell` each time a rollback begins or ends.
    pub fn ring_on(&self, bell: &crate::queue::Bell) {
        self.1.add(bell.clone());
    }

    /// Remembers a stop while a rollback runs. Returns whether it was put off.
    fn put_off_stop(&self) -> bool {
        let mut state = self.lock();
        if state.running {
            state.stop_asked = true;
        }
        state.running
    }
}

/// [`SessionBoot`] for a trial, with the user's rollback to hold stops off while it runs.
struct TrialBoot {
    session: SessionBoot,
    rollback: Arc<Rollback>,
}

impl Boot for TrialBoot {
    fn boot(
        &mut self,
        image: &InstalledImage,
        image_dir: &std::path::Path,
        timeout: Duration,
    ) -> Result<(), String> {
        self.session.boot(image, image_dir, timeout)
    }
    fn halt(&mut self) {
        self.session.halt()
    }
    fn image_to_blame(&self) -> bool {
        self.session.image_to_blame()
    }
    fn rolling_back(&mut self, on: bool) {
        if on {
            self.rollback.begin();
        } else if self.rollback.end() {
            self.session.session.stop();
        }
    }
}

/// The alert for every user's desktop of how a trial ended: the new image is in use, or it
/// did not start and was undone. A trial that is still undecided, or that is waiting for its
/// confirmation, tells nothing yet.
fn alert_of(outcome: &Outcome) -> Option<UpdateAlert> {
    match outcome {
        Outcome::Booted {
            image,
            confirmed: true,
        } => Some(UpdateAlert::new(
            Subject::Android,
            AlertKind::Applied,
            image.version.clone(),
        )),
        Outcome::Booted { .. } | Outcome::Undecided { .. } => None,
        Outcome::RolledBack {
            failed,
            reason,
            image,
        }
        | Outcome::RolledBackNotReady {
            failed,
            reason,
            image,
            ..
        } => Some(UpdateAlert::failed(
            Subject::Android,
            failed.version.clone(),
            format!(
                "it did not start ({reason}), so Android {} is in use again",
                image.version
            ),
        )),
        Outcome::GaveUp { failed, reason } => Some(UpdateAlert::failed(
            Subject::Android,
            failed.version.clone(),
            format!("it did not start ({reason}), and no other image is installed"),
        )),
        Outcome::KeptNoWayBack {
            image,
            reason,
            no_way_back,
        } => Some(UpdateAlert::failed(
            Subject::Android,
            image.version.clone(),
            format!(
                "it did not start ({reason}), and it stays in use because the Android before \
                 it cannot be gone back to: {no_way_back}. {WAY_OUT}"
            ),
        )),
    }
}

/// What gets a computer out of an image on trial that does not start and cannot be gone back
/// from: any image that replaces it.
const WAY_OUT: &str = "A newer Android image replaces it: the service downloads one as soon as \
     it is published, and `dsa android install-image <folder>` installs one from a folder. \
     Installing DSA again also puts back the Android image its installer brings, which this \
     DSA can talk to";

/// The news that `image`, new on trial, booted and is kept: the first image since an
/// installation without a bundled one is installed, any later one is an update.
fn kept_notice(image: &InstalledImage, first: bool) -> String {
    if first {
        format!("Android {} is installed", image.version)
    } else {
        format!("Android was updated to {}", image.version)
    }
}

/// What tries an image that failed its trial again, in words for the user: exactly what the
/// store does ([`ImageStore::retry_kept_image`]). An image kept on this computer goes back on
/// trial once a new version of DSA starts, or once its version is chosen again; a newer build
/// of it is tried in its place as soon as one arrives. One whose files were removed comes back
/// only by being installed again.
fn not_retried(store: &ImageStore, failed: &InstalledImage) -> String {
    let (version, major) = (&failed.version, failed.android_major);
    if store.keeps_failed_image(version) {
        format!(
            "Android {version} is not tried again until a new version of DSA starts or Android \
             {major} is chosen again in the settings app (dsa android use {major}); it is kept on \
             this computer until then, and a newer build of it is tried in its place once one \
             arrives"
        )
    } else {
        format!(
            "Android {version} is not tried again until it or a newer build of it is installed \
             again: its files are removed, and the service downloads it again only while the \
             image list offers it, after a new version of DSA starts or Android {major} is chosen \
             again in the settings app (dsa android use {major})"
        )
    }
}

/// The news of an image whose trial failed and that went back to `current`, or to no image
/// when `current` has none here: why it did not start, and what tries it again.
fn failed_trial_notice(
    store: &ImageStore,
    failed: &InstalledImage,
    reason: &str,
    current: &InstalledImage,
) -> String {
    let retry = not_retried(store, failed);
    if store.has_image(&current.version) {
        format!(
            "Android {} did not start ({reason}), so Android {} is in use again. {retry}",
            failed.version, current.version
        )
    } else if store.keeps_failed_image(&failed.version) {
        format!(
            "Android {} did not start ({reason}); no other image is installed. The service \
             downloads another image if there is one. To try this one again, choose Android {} \
             in the settings app (dsa android use {}); the next version of DSA also tries it \
             again",
            failed.version, failed.android_major, failed.android_major
        )
    } else {
        format!(
            "Android {} did not start ({reason}); no other image is installed. The service \
             downloads another image if there is one. {retry}",
            failed.version
        )
    }
}

/// The news about the image that holds while nothing newer was said since the service started,
/// read from the store so that it outlasts a restart of the service: which image is on trial,
/// or which image failed its trial here, why, and what tries it again. `None` when nothing
/// is on trial and no failed image waits to be tried again.
pub fn standing_notice(store: &ImageStore) -> Option<String> {
    let state = store.state().ok()?;
    if state.on_trial && store.has_image(&state.current.version) {
        return Some(match state.failed_trial() {
            Some(reason) => format!(
                "Android {} is on trial and did not start ({reason}); the next start of Android \
                 tries it again, and a newer image replaces it once one arrives",
                state.current.version
            ),
            None => format!(
                "Android {} is on trial: it is kept once Android has finished starting from it, \
                 and undone if it does not start",
                state.current.version
            ),
        });
    }
    // The failure recorded last that a kept image waits on.
    let failed = state
        .failed
        .iter()
        .rev()
        .find(|version| store.keeps_failed_image(version))?;
    let image = InstalledImage {
        version: failed.clone(),
        android_major: super::versions::major_of_version(failed)?,
        build: 0,
    };
    let reason = state
        .failed_reasons
        .get(failed)
        .map(|why| why.trim_end_matches('.').to_string())
        .unwrap_or_else(|| "its trial failed".into());
    Some(failed_trial_notice(store, &image, &reason, &state.current))
}

const ROLLING_BACK: &str = "the new Android image did not start, so the service is going back \
     to the previous one; Android starts with it in a moment";

const NO_IMAGE_YET: &str = "no Android image is installed yet; the service downloads one after \
     installation, and `dsa status` says when it is ready. Start Android again then";

impl UpdatingAndroid {
    /// Whether the current image is only a name, with no files to boot from.
    fn no_image_yet(&self) -> bool {
        self.store
            .state()
            .map(|state| !self.store.has_image(&state.current.version))
            .unwrap_or(false)
    }

    /// Whether the current image is the first one since an installation without a bundled
    /// image: there is no image before it to go back to.
    fn first_image(&self, state: &super::store::State) -> bool {
        state
            .previous
            .as_ref()
            .is_none_or(|previous| !self.store.has_image(&previous.version))
    }
}

/// A user's Android in a service that updates its image. A start while a new image is on
/// trial boots it on trial, and goes back to the previous image when it fails.
pub struct UpdatingAndroid {
    pub session: Arc<Session>,
    pub store: Arc<ImageStore>,
    pub notices: Arc<UpdateNotices>,
    pub boot_timeout: Duration,
    /// Set while a trial runs, so two users' starts do not run two trials at once.
    pub trial_running: Arc<AtomicBool>,
    /// This user's rollback, while one runs.
    pub rollback: Arc<Rollback>,
    /// The image this user's running Android booted from, and its restart into one downloaded
    /// since ([`follow_waiting_image`]).
    pub image_restart: Arc<ImageRestart>,
    /// The update check's request to run now ([`Updates::check_now`]): asked for once an image
    /// on trial failed with no image to go back to, since only a newer image gets the user out
    /// of it.
    pub check_now: Arc<CheckNow>,
}

/// How often a user's Android looks whether a downloaded image waits for it.
pub const WAITING_IMAGE_CHECK: Duration = Duration::from_secs(1);

/// Restarts `android` into each image downloaded while it runs, and keeps a new image once
/// Android has finished booting from it, from a thread of its own that looks every `every`
/// ([`UpdatingAndroid::apply_waiting_image`]), until `android` is dropped.
///
/// A second thread follows each boot as it begins, so that the image it runs is known
/// whatever started it: the session reads the current image when it launches the guest, and
/// reading it here a second later could see an image installed in between.
pub fn follow_waiting_image(android: &Arc<UpdatingAndroid>, every: Duration) {
    let events = android.session.events();
    let watched = Arc::downgrade(android);
    let spawned = thread::Builder::new()
        .name("dsa-image-boots".into())
        .spawn(move || loop {
            match events.recv_timeout(every) {
                Ok(event) => {
                    let Some(android) = watched.upgrade() else {
                        return;
                    };
                    android.follow_boot(event.state);
                }
                Err(RecvTimeoutError::Timeout) => {
                    if watched.strong_count() == 0 {
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        });
    if let Err(why) = spawned {
        eprintln!(
            "update: which image each boot runs is read about once a second, since nothing \
             can follow the boots as they begin: {why}"
        );
    }
    let watched = Arc::downgrade(android);
    let spawned = thread::Builder::new()
        .name("dsa-image-restart".into())
        .spawn(move || loop {
            thread::sleep(every);
            let Some(android) = watched.upgrade() else {
                return;
            };
            android.apply_waiting_image();
        });
    if let Err(why) = spawned {
        eprintln!(
            "update: a downloaded Android image waits for the next start, since nothing can \
             follow it: {why}"
        );
    }
}

impl UpdatingAndroid {
    /// Whether Android runs with its agent: what a restart into a new image applies to.
    fn running(state: SessionState) -> bool {
        matches!(
            state,
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        )
    }

    /// Whether a new image is being booted on trial, or given up for the previous one, now.
    fn trying_image(&self) -> bool {
        self.trial_running.load(Ordering::SeqCst) || self.rollback.running()
    }

    /// Follows which image the running Android booted from: forgotten once it has stopped,
    /// and, for a start that did not say, the current one.
    fn follow_booted(&self) {
        match self.session.state() {
            SessionState::Stopped => self.image_restart.set_booted(None),
            SessionState::Stopping => {}
            _ => {
                if let Ok(state) = self.store.state() {
                    self.image_restart.learn_booted(&state.current.version);
                }
            }
        }
    }

    /// Follows a change of the session as it happens: a guest that stopped runs no image, and
    /// a guest launched after that runs the image current at its launch. A stalled guest
    /// that starts again (`Stalled` to `Starting`) is the same boot, so it keeps its image.
    fn follow_boot(&self, state: SessionState) {
        match state {
            SessionState::Stopped => self.image_restart.set_booted(None),
            SessionState::Starting => {
                if let Ok(store) = self.store.state() {
                    self.image_restart.learn_booted(&store.current.version);
                }
            }
            _ => {}
        }
    }

    /// Keeps the image on trial once Android has finished booting from it, whatever started
    /// that boot: a trial that ended undecided and a guest that got ready later, a start made
    /// while Android was not stopped, or a guest the session launched by itself. Only a
    /// trial, which goes back to the previous image when the new one fails, runs on its own
    /// and is left to decide.
    fn confirm_completed_boot(&self) {
        // Ready means the guest finished booting and its agent connected.
        if !Self::running(self.session.state()) {
            return;
        }
        let Some(booted) = self.image_restart.booted() else {
            return;
        };
        // Its agent passed the handshake, so this host can go back to it later.
        if let Err(error) = self
            .store
            .record_schema(&booted, dsa_protocol::SCHEMA_HASH_HEX)
        {
            eprintln!(
                "update: Android {booted} started, but that it talks to this DSA is not \
                 recorded: {error}"
            );
        }
        let Ok(state) = self.store.state() else {
            return;
        };
        if !state.on_trial || state.current.version != booted {
            return;
        }
        let first = self.first_image(&state);
        match self.store.confirm_booted(&booted) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                return eprintln!(
                    "update: Android finished starting from {booted}, but keeping it failed, \
                     so it stays on trial: {error}"
                )
            }
        }
        eprintln!("update: Android finished starting from {booted}, which is kept");
        let outcome = Outcome::Booted {
            image: state.current.clone(),
            confirmed: true,
        };
        if let Some(alert) = alert_of(&outcome) {
            self.notices.raise(alert);
        }
        self.notices.set(kept_notice(&state.current, first));
    }

    /// The image the running Android waits to restart into: the current one, when it booted
    /// from another. A guest stalled on an image that has been given up since (an image on
    /// trial that failed and that a newer image replaced) waits for it too: it cannot finish
    /// starting, so restarting it loses nothing.
    fn waiting_image(&self) -> Option<String> {
        let session = self.session.state();
        let stalled = session == SessionState::Stalled;
        if !Self::running(session) && !stalled {
            return None;
        }
        let state = self.store.state().ok()?;
        let current = state.current.version;
        if !self.store.has_image(&current) {
            return None;
        }
        let booted = self.image_restart.booted()?;
        if booted == current || (stalled && !state.failed.contains(&booted)) {
            return None;
        }
        Some(current)
    }

    /// Applies the image downloaded since this Android started, if one waits: restarts into it
    /// at once when the user asked to, or when the auto-restart setting is on and no app window
    /// is open (Android dozes, or is frozen); with windows open, asks the user. With the
    /// setting off, the image waits for the next start. Before that, a new image Android has
    /// finished booting from is kept, however that boot was started. [`follow_waiting_image`]
    /// calls this.
    pub fn apply_waiting_image(&self) {
        if self.image_restart.restarting() || self.trying_image() {
            return;
        }
        self.follow_booted();
        self.confirm_completed_boot();
        let waiting = self.waiting_image();
        self.image_restart.waiting(waiting.as_deref());
        let Some(version) = waiting else {
            return;
        };
        if self.image_restart.take_restart_now(&version) {
            return self.restart_into(&version);
        }
        if !self.image_restart.auto() {
            return;
        }
        match self.session.state() {
            // A stalled guest shows no app window: it is stuck on an image given up since.
            SessionState::Dozing | SessionState::Frozen | SessionState::Stalled => {
                self.restart_into(&version)
            }
            // Asked once for each image; the question then stands until it is answered.
            SessionState::Active if self.image_restart.ask(&version) => eprintln!(
                "update: Android {version} waits for this user's app windows to close, or for \
                 the user to restart Android now"
            ),
            _ => {}
        }
    }

    /// Stops this Android and starts it again from `version`, the current image: on trial
    /// when it is new, so a failure goes back to the previous image.
    fn restart_into(&self, version: &str) {
        if !self.image_restart.begin() {
            return;
        }
        let on_trial = self.store.state().is_ok_and(|state| state.on_trial);
        eprintln!("update: restarting Android into Android {version}");
        // A stop that failed leaves the session in Stopping, where a start is ignored; asking
        // again retries it.
        for _ in 0..2 {
            self.session.stop();
            if self
                .session
                .wait_for(SessionState::Stopped, Duration::from_secs(120))
            {
                break;
            }
        }
        if self.session.state() != SessionState::Stopped {
            eprintln!(
                "update: Android did not stop, so Android {version} waits for its next start"
            );
            return self.image_restart.end();
        }
        self.image_restart.set_booted(None);
        self.start();
        // A new image's trial tells the user how it went; one that passed its trial on
        // another user's Android is told here.
        if !on_trial
            && self
                .session
                .wait_for(SessionState::Active, self.boot_timeout)
        {
            self.image_restart.applied(version);
            self.notices
                .set(format!("Android was updated to {version}"));
        }
        self.image_restart.end();
    }
}

impl UserAndroid for UpdatingAndroid {
    /// While a rollback runs, Android is starting: the failed image's stall and the stop
    /// between the two boots are steps of that start, not where it ended.
    fn state(&self) -> SessionState {
        let state = self.session.state();
        match state {
            SessionState::Stalled | SessionState::Stopping | SessionState::Stopped
                if self.rollback.running() =>
            {
                SessionState::Starting
            }
            _ => state,
        }
    }
    fn last_reason(&self) -> Option<String> {
        if self.no_image_yet() {
            // A computer whose virtualization is off cannot run any image: that is what the
            // user has to fix first, while the image downloads.
            let own = self.session.last_reason().map(|reason| reason.to_string());
            if let Some(own) = own.filter(|reason| crate::start_failure::virtualization_off(reason))
            {
                return Some(own);
            }
            return Some(NO_IMAGE_YET.into());
        }
        if let Some(StopReason::GuestFromOtherRelease(why)) = self.session.last_reason() {
            // The boot that still ran the image from before an update cannot talk to the
            // updated host. Once a newer image is in place, that was a step of the update,
            // not a fault to act on.
            let refused = self.image_restart.last_booted();
            let current = self.store.state().ok().map(|state| state.current.version);
            if let (Some(refused), Some(current)) = (refused, current) {
                if refused != current {
                    return Some(format!(
                        "during the update, Android {refused} from before it could not talk to \
                         this DSA, which is expected; this is resolved, and Android starts \
                         from {current} next\ndetails: {why}"
                    ));
                }
            }
        }
        UserAndroid::last_reason(&*self.session)
    }
    fn problem(&self) -> Option<String> {
        if self.rollback.running() {
            return Some(ROLLING_BACK.into());
        }
        UserAndroid::problem(&*self.session)
    }
    fn stop(&self) {
        if !self.rollback.put_off_stop() {
            self.session.stop()
        }
    }
    fn update_notice(&self) -> Option<String> {
        if let Some(version) = self.image_restart.asked() {
            return Some(format!(
                "Android {version} is downloaded; restart Android to use it now (dsa android \
                 restart), or it is used once every Android app window is closed"
            ));
        }
        self.notices.get()
    }
    fn untold_update_alerts(&self, user: &str) -> Vec<UpdateAlert> {
        let mut alerts = self.notices.alerts().untold(user);
        // A running Android that restarts by itself does not use a downloaded image at its
        // next start, as that news says: it restarts into it, or asks first.
        let up = self.session.state() != SessionState::Stopped
            || self.image_restart.restarting()
            || self.rollback.running();
        if self.image_restart.auto() && up {
            alerts.retain(|alert| {
                !(alert.subject == Subject::Android && alert.kind == AlertKind::Ready)
            });
        }
        for alert in self.image_restart.untold() {
            if !alerts.iter().any(|known| known.key() == alert.key()) {
                alerts.push(alert);
            }
        }
        alerts
    }
    fn update_alert_told(&self, user: &str, alert: &UpdateAlert) {
        self.notices.alerts().told(user, alert);
        self.image_restart.told(alert);
    }
    /// What `untold_update_alerts` reads: the alerts raised, the restart's question and news,
    /// a rollback, and whether Android runs.
    fn ring_on_update_alerts(&self, bell: &crate::queue::Bell) {
        self.notices.alerts().ring_on(bell);
        self.image_restart.ring_on(bell);
        self.rollback.ring_on(bell);
        self.session.ring_on_change(bell);
    }
    fn image_auto_restart(&self, on: bool) {
        self.image_restart.set_auto(on)
    }
    fn restart_pending(&self) -> Option<String> {
        if self.trying_image() || self.image_restart.restarting() {
            return None;
        }
        self.follow_booted();
        self.waiting_image()
    }
    fn restart_for_update(&self) -> Result<Option<String>, String> {
        if self.trying_image() || self.image_restart.restarting() {
            return Err(
                "a new Android image is starting for its first time now; try again once it \
                 has started"
                    .into(),
            );
        }
        self.follow_booted();
        let Some(version) = self.waiting_image() else {
            return Ok(None);
        };
        // The follower restarts it within a moment, so two restarts never run at once.
        self.image_restart.ask_restart_now(&version);
        Ok(Some(version))
    }
    fn program_update(&self) -> Option<crate::host_api::ProgramProgress> {
        UserAndroid::program_update(&*self.session)
    }
    fn vm_id(&self) -> Option<String> {
        UserAndroid::vm_id(&*self.session)
    }
    /// What `state` and `last_reason` read besides the session: a rollback, which shows as a
    /// start, and the images (an image put in place raises an alert, and so does the boot
    /// that tried it, which also records it with the restart).
    fn ring_on_status_change(&self, bell: &crate::queue::Bell) {
        self.session.ring_on_change(bell);
        self.rollback.ring_on(bell);
        self.image_restart.ring_on(bell);
        self.notices.alerts().ring_on(bell);
    }
    fn watch_tasks(&self) -> Option<TaskWatch> {
        UserAndroid::watch_tasks(&*self.session)
    }
    fn window_manager_watching(&self, watching: bool) {
        UserAndroid::window_manager_watching(&*self.session, watching)
    }
    fn watch_guest_idle(&self) -> Option<crate::session::GuestIdleWatch> {
        UserAndroid::watch_guest_idle(&*self.session)
    }
    fn watch_log(&self, filter: crate::guest_log::LogFilter) -> Option<crate::guest_log::LogWatch> {
        UserAndroid::watch_log(&*self.session, filter)
    }
    fn log_problem(&self) -> Option<String> {
        UserAndroid::log_problem(&*self.session)
    }
    fn dump_log(
        &self,
        filter: crate::guest_log::LogFilter,
    ) -> Result<std::sync::mpsc::Receiver<crate::guest_log::LogDumpEvent>, TaskRequestError> {
        UserAndroid::dump_log(&*self.session, filter)
    }
    fn recent_log(&self) -> Vec<crate::guest_log::LogEntry> {
        UserAndroid::recent_log(&*self.session)
    }
    fn collect_diagnostics(
        &self,
    ) -> Result<std::sync::mpsc::Receiver<crate::guest_log::DiagnosticsEvent>, TaskRequestError>
    {
        UserAndroid::collect_diagnostics(&*self.session)
    }
    fn request(&self, request: TaskRequest) -> Result<(), TaskRequestError> {
        UserAndroid::request(&*self.session, request)
    }
    fn freeze(&self) -> Result<(), TaskRequestError> {
        UserAndroid::freeze(&*self.session)
    }
    fn freeze_when_idle(&self, on: bool) {
        UserAndroid::freeze_when_idle(&*self.session, on)
    }
    fn graphics_memory(
        &self,
    ) -> Option<std::sync::Arc<dyn crate::graphics_memory::GraphicsMemoryHost>> {
        UserAndroid::graphics_memory(&*self.session)
    }
    fn graphics_memory_unavailable(&self) -> Option<String> {
        UserAndroid::graphics_memory_unavailable(&*self.session)
    }
    fn fixed_graphics_memory(&self) -> Option<crate::graphics_memory::DataWindow> {
        UserAndroid::fixed_graphics_memory(&*self.session)
    }
    fn links_in_android(&self, on: bool) {
        UserAndroid::links_in_android(&*self.session, on)
    }
    fn read_addon_image(
        &self,
        addon: crate::addon_disk::Addon,
        offset: u64,
        length: u32,
    ) -> Result<crate::host_api::AddonImagePart, crate::host_api::InstallError> {
        UserAndroid::read_addon_image(&*self.session, addon, offset, length)
    }
    fn remove_arm_translation(
        &self,
    ) -> Result<crate::arm_translation::GuestArmTranslation, crate::host_api::InstallError> {
        UserAndroid::remove_arm_translation(&*self.session)
    }
    fn arm_translation(&self) -> Option<crate::arm_translation::GuestArmTranslation> {
        UserAndroid::arm_translation(&*self.session)
    }
    fn remove_gapps(&self) -> Result<crate::gapps::GuestGapps, crate::host_api::InstallError> {
        UserAndroid::remove_gapps(&*self.session)
    }
    fn gapps(&self) -> Option<crate::gapps::GuestGapps> {
        UserAndroid::gapps(&*self.session)
    }
    fn developer_mode(&self, on: bool, port: u16) -> Result<(), String> {
        UserAndroid::developer_mode(&*self.session, on, port)
    }
    fn adb_auto_connect(&self, on: bool) {
        UserAndroid::adb_auto_connect(&*self.session, on)
    }
    fn adb_auto_connect_state(&self) -> crate::adb_discovery::AutoConnectState {
        UserAndroid::adb_auto_connect_state(&*self.session)
    }
    fn dns_answered_by_host(&self) -> Option<bool> {
        UserAndroid::dns_answered_by_host(&*self.session)
    }
    fn watch_links(&self) -> Option<crate::queue::Receiver<String>> {
        UserAndroid::watch_links(&*self.session)
    }
    fn open_file(&self, file: &crate::files::FileTransfer) -> Result<(), TaskRequestError> {
        UserAndroid::open_file(&*self.session, file)
    }
    fn share_folders(&self, on: bool, folders: Vec<String>) {
        UserAndroid::share_folders(&*self.session, on, folders)
    }
    fn trust_host_certificates(&self, on: bool) {
        UserAndroid::trust_host_certificates(&*self.session, on)
    }
    fn host_certificates(&self) -> Vec<crate::host_certificates::ImportedCertificate> {
        UserAndroid::host_certificates(&*self.session)
    }
    fn set_root_elevation_config(&self, on: bool, apps: Vec<crate::root_elevation::AppLevel>) {
        UserAndroid::set_root_elevation_config(&*self.session, on, apps)
    }
    fn approve_keep_root(&self, package: &str) -> Result<(), String> {
        UserAndroid::approve_keep_root(&*self.session, package)
    }
    fn approve_owner_mode(&self) -> Result<String, String> {
        UserAndroid::approve_owner_mode(&*self.session)
    }
    fn approve_install_policy(&self, what: &str) -> Result<String, String> {
        UserAndroid::approve_install_policy(&*self.session, what)
    }
    fn set_install_policy(
        &self,
        policy: crate::install_policy::InstallPolicy,
        locks: crate::install_policy::Locks,
    ) {
        UserAndroid::set_install_policy(&*self.session, policy, locks)
    }
    fn android_files(&self) -> Result<String, String> {
        UserAndroid::android_files(&*self.session)
    }
    fn android_files_with_token(&self, token: &str) -> Result<String, String> {
        UserAndroid::android_files_with_token(&*self.session, token)
    }
    fn guest_memory(&self) -> Option<GuestMemoryReport> {
        UserAndroid::guest_memory(&*self.session)
    }
    fn request_guest_memory(&self) -> Result<(), TaskRequestError> {
        UserAndroid::request_guest_memory(&*self.session)
    }
    fn pointer(&self, event: &PointerEvent) -> Result<(), TaskRequestError> {
        UserAndroid::pointer(&*self.session, event)
    }
    fn key(&self, event: &KeyEvent) -> Result<(), TaskRequestError> {
        UserAndroid::key(&*self.session, event)
    }
    fn ime(&self, event: &ImeEvent) -> Result<(), TaskRequestError> {
        UserAndroid::ime(&*self.session, event)
    }
    fn captured(&self, event: &crate::input::CaptureInput) -> Result<(), TaskRequestError> {
        UserAndroid::captured(&*self.session, event)
    }
    fn share_clipboard(&self, on: bool) {
        UserAndroid::share_clipboard(&*self.session, on)
    }
    fn host_clipboard(&self, text: String) {
        UserAndroid::host_clipboard(&*self.session, text)
    }
    fn watch_clipboard(&self) -> Option<crate::queue::Receiver<String>> {
        UserAndroid::watch_clipboard(&*self.session)
    }
    fn host_clipboard_image(&self, png: Vec<u8>) {
        UserAndroid::host_clipboard_image(&*self.session, png)
    }
    fn watch_clips(&self) -> Option<crate::queue::Receiver<crate::clipboard::Clip>> {
        UserAndroid::watch_clips(&*self.session)
    }
    fn watch_notifications(
        &self,
    ) -> Option<crate::queue::Receiver<crate::notifications::NotificationEvent>> {
        UserAndroid::watch_notifications(&*self.session)
    }
    fn watch_location(&self) -> Option<crate::queue::Receiver<crate::location::Wanted>> {
        UserAndroid::watch_location(&*self.session)
    }
    fn host_location(&self, event: crate::location::LocationEvent) {
        UserAndroid::host_location(&*self.session, event)
    }
    fn set_system_settings(&self, settings: crate::system_settings::SystemSettings) {
        UserAndroid::set_system_settings(&*self.session, settings)
    }
    fn gamepad(&self, event: crate::gamepads::GamepadEvent) {
        UserAndroid::gamepad(&*self.session, event)
    }
    fn watch_gamepad_rumble(
        &self,
    ) -> Option<crate::queue::Receiver<crate::gamepads::GamepadRumble>> {
        UserAndroid::watch_gamepad_rumble(&*self.session)
    }
    fn notification_action(
        &self,
        action: crate::notifications::NotificationAction,
    ) -> Result<(), TaskRequestError> {
        UserAndroid::notification_action(&*self.session, action)
    }

    fn start_because(&self, reason: &str) {
        eprintln!("start of Android asked by: {reason}");
        self.start();
    }

    fn start(&self) {
        // An image kept on this computer whose failure was forgotten while another image was on
        // trial goes on trial now, that trial being over.
        if self.session.state() == SessionState::Stopped && !self.trying_image() {
            match self.store.retry_kept_image() {
                Ok(Some(image)) => {
                    eprintln!(
                        "update: Android {} is kept on this computer and on trial again; this \
                         start boots it",
                        image.version
                    );
                    if let Some(notice) = standing_notice(&self.store) {
                        self.notices.set(notice);
                    }
                }
                Ok(None) => {}
                Err(error) => eprintln!("update: trying a kept Android image again: {error}"),
            }
        }
        if self.no_image_yet() {
            return;
        }
        let state = self.store.state().ok();
        let on_trial = state.as_ref().is_some_and(|s| s.on_trial);
        // The first image since an installation without a bundled one has nothing before it.
        let first = state.as_ref().is_some_and(|s| self.first_image(s));
        // A stopped Android boots the current image, which it runs from now on.
        if self.session.state() == SessionState::Stopped {
            self.image_restart
                .set_booted(state.as_ref().map(|s| s.current.version.clone()));
        }
        if self.session.state() != SessionState::Stopped
            || !on_trial
            || self.trial_running.swap(true, Ordering::SeqCst)
        {
            return UserAndroid::start(&*self.session);
        }
        let events = self.session.events();
        let session = Arc::clone(&self.session);
        let store = Arc::clone(&self.store);
        let notices = Arc::clone(&self.notices);
        let running = Arc::clone(&self.trial_running);
        let timeout = self.boot_timeout;
        let rollback = Arc::clone(&self.rollback);
        let image_restart = Arc::clone(&self.image_restart);
        let check_now = Arc::clone(&self.check_now);
        thread::spawn(move || {
            // Rings the notices' bells once the trial is over, after `running` says so.
            struct Over(Arc<UpdateNotices>);
            impl Drop for Over {
                fn drop(&mut self) {
                    self.0.changed.ring();
                }
            }
            let _over = Over(Arc::clone(&notices));
            let mut guest = TrialBoot {
                session: SessionBoot::new(session),
                rollback,
            };
            let outcome = trial::start(&store, &mut guest, timeout);
            // What runs once the trial is over: the new image, the previous one, or nothing.
            match &outcome {
                Ok(
                    Outcome::Booted { image, .. }
                    | Outcome::RolledBack { image, .. }
                    | Outcome::RolledBackNotReady { image, .. },
                ) => image_restart.set_booted(Some(image.version.clone())),
                Ok(Outcome::GaveUp { .. }) => image_restart.set_booted(None),
                Ok(Outcome::Undecided { .. } | Outcome::KeptNoWayBack { .. }) | Err(_) => {}
            }
            if let Some(alert) = outcome.as_ref().ok().and_then(alert_of) {
                notices.raise(alert);
            }
            notices.set(match outcome {
                Ok(Outcome::Booted {
                    image,
                    confirmed: true,
                }) => kept_notice(&image, first),
                Ok(Outcome::Booted { .. }) => return running.store(false, Ordering::SeqCst),
                Ok(Outcome::RolledBack {
                    failed,
                    reason,
                    image,
                }) => failed_trial_notice(&store, &failed, &reason, &image),
                Ok(Outcome::RolledBackNotReady {
                    failed,
                    reason,
                    image,
                    why,
                }) => format!(
                    "Android {} did not start ({reason}), so Android {} is in use again, but \
                     it has not finished starting yet ({why}). Start Android again (dsa \
                     start) to boot Android {}. {}",
                    failed.version,
                    image.version,
                    image.version,
                    not_retried(&store, &failed)
                ),
                Ok(Outcome::GaveUp { failed, reason }) => {
                    let none = store.state().map(|state| state.current);
                    match none {
                        Ok(current) => failed_trial_notice(&store, &failed, &reason, &current),
                        Err(error) => format!(
                            "Android {} did not start ({reason}); no other image is \
                             installed ({error})",
                            failed.version
                        ),
                    }
                }
                Ok(Outcome::Undecided { image, reason }) => format!(
                    "Android {} is kept on trial and is not to blame: {reason}",
                    image.version
                ),
                Ok(Outcome::KeptNoWayBack {
                    image,
                    reason,
                    no_way_back,
                }) => {
                    let notice = format!(
                        "Android {} did not start ({reason}), and is recorded as failed. It \
                         stays in use, and the next start tries it again, because the Android \
                         before it cannot be gone back to: {no_way_back}. {WAY_OUT}.",
                        image.version
                    );
                    eprintln!("update: {notice}");
                    // A newer image is what gets the user out: look for one now rather than
                    // at the next scheduled check.
                    check_now.request();
                    notice
                }
                Err(error) => error.to_string(),
            });
            running.store(false, Ordering::SeqCst);
        });
        // Answer once the session has moved on, as a plain start does.
        let _ = events.recv_timeout(Duration::from_secs(5));
    }
    fn watch_print_jobs(&self) -> Option<crate::queue::Receiver<PrintEvent>> {
        UserAndroid::watch_print_jobs(&*self.session)
    }
    fn print_result(&self, job_id: u32, outcome: &PrintOutcome) -> Result<(), TaskRequestError> {
        UserAndroid::print_result(&*self.session, job_id, outcome)
    }
    fn lay_out_print_job(
        &self,
        job_id: u32,
        layout_id: u32,
        layout: &crate::print::PrintLayout,
    ) -> Result<(), TaskRequestError> {
        UserAndroid::lay_out_print_job(&*self.session, job_id, layout_id, layout)
    }
    fn release_print_document(&self, job_id: u32, layout_id: u32) {
        UserAndroid::release_print_document(&*self.session, job_id, layout_id)
    }
    fn window_keys(&self, keys: &crate::keys::WindowKeys) -> Result<bool, TaskRequestError> {
        UserAndroid::window_keys(&*self.session, keys)
    }
    fn ring_on_memory_change(&self, bell: &crate::queue::Bell) {
        UserAndroid::ring_on_memory_change(&*self.session, bell)
    }
    fn device_port_listening(&self, port: u32) {
        UserAndroid::device_port_listening(&*self.session, port)
    }
    fn backup(&self) -> Option<std::sync::Arc<crate::backup::BackupService>> {
        UserAndroid::backup(&*self.session)
    }
    fn backup_now(&self) -> Result<dsa_protocol::control::BackupRunResult, TaskRequestError> {
        UserAndroid::backup_now(&*self.session)
    }
    fn restore_backup(&self) -> Result<crate::session::RestoreOutcome, TaskRequestError> {
        UserAndroid::restore_backup(&*self.session)
    }
    fn watch_passkeys(&self) -> Option<crate::queue::Receiver<crate::passkeys::PasskeyEvent>> {
        UserAndroid::watch_passkeys(&*self.session)
    }
    fn passkey_result(
        &self,
        id: u64,
        result: crate::passkeys::CeremonyResult,
    ) -> Result<(), TaskRequestError> {
        UserAndroid::passkey_result(&*self.session, id, result)
    }
    fn watch_geocoding(&self) -> Option<crate::queue::Receiver<crate::geocode::GeocodeQuery>> {
        UserAndroid::watch_geocoding(&*self.session)
    }
    fn geocode_result(
        &self,
        query_id: u32,
        outcome: &crate::geocode::GeocodeOutcome,
    ) -> Result<(), TaskRequestError> {
        UserAndroid::geocode_result(&*self.session, query_id, outcome)
    }
    fn watch_shares(&self) -> Option<crate::queue::Receiver<crate::share::ShareRequest>> {
        UserAndroid::watch_shares(&*self.session)
    }
    fn share_result(
        &self,
        share_id: u32,
        outcome: &crate::share::ShareOutcome,
    ) -> Result<(), TaskRequestError> {
        UserAndroid::share_result(&*self.session, share_id, outcome)
    }
    fn set_backup(
        &self,
        on: bool,
        delete_backups: bool,
    ) -> Result<crate::backup::BackupReport, TaskRequestError> {
        UserAndroid::set_backup(&*self.session, on, delete_backups)
    }
    fn keymint_key_state(&self) -> Option<crate::session::KeyMintKeyState> {
        UserAndroid::keymint_key_state(&*self.session)
    }
    fn forget_keymint_root_key(&self) {
        UserAndroid::forget_keymint_root_key(&*self.session)
    }
    fn serve_language(&self) -> Option<crate::language::relay::Served> {
        UserAndroid::serve_language(&*self.session)
    }
    fn language_answer(
        &self,
        server: u64,
        envelope: dsa_protocol::control::Envelope,
    ) -> Result<(), String> {
        UserAndroid::language_answer(&*self.session, server, envelope)
    }
    fn language_server_gone(&self, server: u64) {
        UserAndroid::language_server_gone(&*self.session, server)
    }
    fn serve_bluetooth(&self) -> Option<crate::bluetooth::relay::Served> {
        UserAndroid::serve_bluetooth(&*self.session)
    }
    fn bluetooth_answer(
        &self,
        server: u64,
        envelope: dsa_protocol::control::Envelope,
    ) -> Result<(), String> {
        UserAndroid::bluetooth_answer(&*self.session, server, envelope)
    }
    fn bluetooth_server_gone(&self, server: u64) {
        UserAndroid::bluetooth_server_gone(&*self.session, server)
    }
    fn watch_background(&self) -> Option<BackgroundWatch> {
        UserAndroid::watch_background(&*self.session)
    }
    fn watch_app_audio(&self) -> Option<crate::app_audio::AppAudioWatch> {
        UserAndroid::watch_app_audio(&*self.session)
    }
    fn set_app_volume(
        &self,
        change: &crate::app_audio::VolumeChange,
    ) -> Result<(), TaskRequestError> {
        UserAndroid::set_app_volume(&*self.session, change)
    }
    fn background_apps(&self) -> (Vec<BackgroundApp>, Vec<MediaSession>) {
        UserAndroid::background_apps(&*self.session)
    }
    fn background_action(&self, request: BackgroundRequest) -> Result<(), TaskRequestError> {
        UserAndroid::background_action(&*self.session, request)
    }
    fn watch_widgets(&self) -> Option<crate::session::WidgetWatch> {
        UserAndroid::watch_widgets(&*self.session)
    }
    fn widgets(&self) -> Vec<(i32, WidgetProvider)> {
        UserAndroid::widgets(&*self.session)
    }
    fn announce_widgets(&self, ids: &[i32]) {
        UserAndroid::announce_widgets(&*self.session, ids)
    }
    fn widget_providers(&self) -> Result<Vec<WidgetProvider>, WidgetError> {
        UserAndroid::widget_providers(&*self.session)
    }
    fn widget_gallery(&self, lazy_previews: bool) -> Result<WidgetGallery, WidgetError> {
        UserAndroid::widget_gallery(&*self.session, lazy_previews)
    }
    fn widget_previews(&self, providers: &[String]) -> Result<Vec<WidgetPreview>, WidgetError> {
        UserAndroid::widget_previews(&*self.session, providers)
    }
    fn add_widget(&self, provider: &str) -> Result<i32, WidgetError> {
        UserAndroid::add_widget(&*self.session, provider)
    }
    fn remove_widget(&self, widget_id: i32) -> Result<(), TaskRequestError> {
        UserAndroid::remove_widget(&*self.session, widget_id)
    }
    fn reconfigure_widget(&self, widget_id: i32) -> Result<(), WidgetError> {
        UserAndroid::reconfigure_widget(&*self.session, widget_id)
    }
    fn resize_widget(&self, widget_id: i32, size: WidgetSize) -> Result<(), TaskRequestError> {
        UserAndroid::resize_widget(&*self.session, widget_id, size)
    }
    fn widget_pointer(
        &self,
        pointer: dsa_protocol::control::WidgetPointer,
    ) -> Result<(), TaskRequestError> {
        UserAndroid::widget_pointer(&*self.session, pointer)
    }
    fn install_apk(
        &self,
        name: &str,
        size: u64,
        content: &mut dyn std::io::Read,
    ) -> Result<InstallOutcome, InstallError> {
        UserAndroid::install_apk(&*self.session, name, size, content)
    }
    fn install_apk_for(
        &self,
        name: &str,
        size: u64,
        abi: Option<&str>,
        content: &mut dyn std::io::Read,
    ) -> Result<InstallOutcome, InstallError> {
        UserAndroid::install_apk_for(&*self.session, name, size, abi, content)
    }
    fn install_parts(
        &self,
        name: &str,
        parts: &[InstallPart],
        abi: Option<&str>,
        content: &mut dyn std::io::Read,
    ) -> Result<InstallOutcome, InstallError> {
        UserAndroid::install_parts(&*self.session, name, parts, abi, content)
    }
    fn set_run_as_arm(
        &self,
        package: &str,
        on: bool,
        erase_data: bool,
    ) -> Result<crate::native_abi::RunAsArmOutcome, TaskRequestError> {
        UserAndroid::set_run_as_arm(&*self.session, package, on, erase_data)
    }
    fn package_state(&self, package: &str) -> Result<Option<InstalledPackage>, TaskRequestError> {
        UserAndroid::package_state(&*self.session, package)
    }
    fn refresh_apps(&self) -> Result<(), TaskRequestError> {
        UserAndroid::refresh_apps(&*self.session)
    }
    fn drag_out(
        &self,
        out: crate::drag::DragOut,
    ) -> Result<Option<crate::drag::DragOffer>, TaskRequestError> {
        UserAndroid::drag_out(&*self.session, out)
    }
    fn read_drag(
        &self,
        read: crate::drag::DragRead,
    ) -> Result<crate::drag::DragChunk, TaskRequestError> {
        UserAndroid::read_drag(&*self.session, read)
    }
    fn end_drag(&self, drag_id: u32, dropped: bool) -> Result<(), TaskRequestError> {
        UserAndroid::end_drag(&*self.session, drag_id, dropped)
    }
    fn open_app_settings(&self, package: Option<&str>) -> Result<(), TaskRequestError> {
        UserAndroid::open_app_settings(&*self.session, package)
    }
    fn open_app_settings_page(
        &self,
        package: Option<&str>,
        page: AppSettingsPage,
    ) -> Result<(), TaskRequestError> {
        UserAndroid::open_app_settings_page(&*self.session, package, page)
    }
    fn uninstall_app(&self, package: &str) -> Result<UninstallOutcome, TaskRequestError> {
        UserAndroid::uninstall_app(&*self.session, package)
    }
    fn watch_accessibility(&self, task_id: i32) -> Option<AccessibilityWatch> {
        UserAndroid::watch_accessibility(&*self.session, task_id)
    }
    fn accessibility_action(
        &self,
        task_id: i32,
        action: &ActionRequest,
    ) -> Result<(), TaskRequestError> {
        UserAndroid::accessibility_action(&*self.session, task_id, action)
    }
    fn watch_widget_accessibility(&self, widget_id: i32) -> Option<AccessibilityWatch> {
        UserAndroid::watch_widget_accessibility(&*self.session, widget_id)
    }
    fn widget_accessibility_action(
        &self,
        widget_id: i32,
        action: &ActionRequest,
    ) -> Result<(), TaskRequestError> {
        UserAndroid::widget_accessibility_action(&*self.session, widget_id, action)
    }
}

/// What the service shares between users when it updates the image.
#[derive(Clone)]
pub struct Updates {
    pub store: Arc<ImageStore>,
    pub notices: Arc<UpdateNotices>,
    pub boot_timeout: Duration,
    pub trial_running: Arc<AtomicBool>,
    /// Set when a user chose another Android version, so the image is checked for at once.
    pub check_now: Arc<CheckNow>,
}

/// What a host's configuration says about the update store.
#[derive(Clone, Copy)]
pub struct UpdatesConfig<'a> {
    /// The store's folder. Without it, or without `first_image`, there is no store.
    pub images_dir: Option<&'a Path>,
    /// The image the installer put in the store, or in `installed_images_dir`.
    pub first_image: Option<&'a InstalledImage>,
    /// A folder of image folders (`<folder>/<version>/`) the installer put outside the store,
    /// which the store reads in place and never writes: on a host whose store is each user's
    /// own, the installer's image stays in the computer's folder. `None` when the installer
    /// puts its image in the store itself.
    pub installed_images_dir: Option<&'a Path>,
    /// The image the package installed last bundled, which may be newer than the one the
    /// store has recorded. `None` for a host whose package bundles none.
    pub bundled_image: Option<&'a InstalledImage>,
    /// How long a new image may take to finish its first boot; 300 when `None`.
    pub boot_timeout_secs: Option<u64>,
    /// The folder where a preset installer (such as `a16`) leaves its preset file, which fixes
    /// the computer to one Android major once. `None`, or a folder without the file, for a
    /// default installation.
    pub preset_dir: Option<&'a Path>,
}

/// Why image updates are off although the configuration asked for them: the store could not
/// be opened. The service keeps running and boots the image it has; this tells the user why
/// no image is updated, where the Android version is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatesDisabled {
    pub reason: String,
}

impl UpdatesDisabled {
    fn text(&self) -> String {
        format!("image updates are off: {}", self.reason)
    }
}

impl AndroidVersions for UpdatesDisabled {
    fn needs_administrator(&self) -> bool {
        false
    }

    fn report(&self) -> Result<VersionReport, String> {
        Err(self.text())
    }

    fn choose(&self, _: Channel, _: bool) -> Result<VersionReport, ChooseError> {
        Err(ChooseError::Store(self.text()))
    }
}

/// Opens the update store when the configuration names one.
/// An image that the package installed last bundled, newer than the store's current one,
/// becomes current on trial first: the configuration kept from an earlier installation still
/// names that installation's image, and nothing else would boot the new one.
pub fn open_updates(config: UpdatesConfig<'_>, build: &str) -> Result<Option<Updates>, String> {
    let (Some(root), Some(configured)) = (config.images_dir, config.first_image) else {
        return Ok(None);
    };
    let first = config.bundled_image.unwrap_or(configured);
    let mut store = ImageStore::open_as(root, first, build).map_err(|e| e.to_string())?;
    if let Some(installed) = config.installed_images_dir {
        store = store.reading_installed_images(installed);
    }
    if let Some(bundled) = config.bundled_image {
        // The package's image came with this DSA, so a failed trial can go back to it even
        // before Android ever started from it: a fresh installation whose first update does
        // not start. The configured first image is not known so: an upgrade keeps the
        // configuration of the first installation, whose image came with an older DSA.
        store = store.knowing_package_image(bundled);
        let before = store.state().map(|state| state.current.version).ok();
        match store.adopt_bundled(bundled) {
            Ok(true) => eprintln!(
                "{build}: this installation brought the image {}; booting it in place of {} \
                 (which is kept until the new one has booted)",
                bundled.version,
                before.as_deref().unwrap_or("the previous image")
            ),
            Ok(false) => {}
            Err(why) => eprintln!(
                "{build}: switching to the bundled image {}: {why}",
                bundled.version
            ),
        }
    }
    if let Some(line) = config
        .preset_dir
        .and_then(|dir| crate::host_config::InstallerPreset::apply_from(dir, &store))
    {
        eprintln!("{build}: {line}");
    }
    // An image that failed its trial under another build of DSA, kept on this computer, is
    // tried again by this one, as the user was told.
    let before = store.state().map(|state| state.current.version).ok();
    match store.retry_kept_image() {
        Ok(Some(image)) => eprintln!(
            "{build}: Android {} is kept on this computer and newer than {}; it is on trial \
             again and boots the next time Android starts",
            image.version,
            before.as_deref().unwrap_or("the image in use")
        ),
        Ok(None) => {}
        Err(why) => eprintln!("{build}: trying a kept Android image again: {why}"),
    }
    // An installation can find a state that names an image it cannot boot, such as a test
    // package's stand-in, and Android would then never start.
    match store.recover(first) {
        Ok(Recovery::Usable) => {}
        Ok(Recovery::Moved { broken, current }) => eprintln!(
            "{build}: the image {} has missing or broken files; using {} instead",
            broken.version, current.version
        ),
        Ok(Recovery::NothingBetter { broken }) => {
            // An installation that bundled no image has none yet, which is not broken.
            if store.has_image(&broken.version) {
                eprintln!(
                    "{build}: the image {} has missing or broken files and no other image \
                     is installed",
                    broken.version
                );
            }
        }
        Err(why) => eprintln!("{build}: checking the current image: {why}"),
    }
    // What the store says about the image outlasts the service: which image is on trial, or
    // which failed and what tries it again, is told from the start, until news replaces it.
    let notices = UpdateNotices::default();
    if let Some(notice) = standing_notice(&store) {
        eprintln!("{build}: {notice}");
        notices.set(notice);
    }
    Ok(Some(Updates {
        store: Arc::new(store),
        notices: Arc::new(notices),
        boot_timeout: Duration::from_secs(config.boot_timeout_secs.unwrap_or(300)),
        trial_running: Arc::new(AtomicBool::new(false)),
        check_now: Arc::new(CheckNow::default()),
    }))
}

/// [`open_updates`] for a service that keeps running without updates when the store cannot
/// be opened: the reason is logged and handed back, for the host to show where the Android
/// version is (`HostApiService::with_android_versions`).
pub fn open_updates_or_disable(
    config: UpdatesConfig<'_>,
    build: &str,
) -> Result<Option<Updates>, UpdatesDisabled> {
    open_updates(config, build).map_err(|reason| {
        eprintln!("{build}: image updates disabled: {reason}");
        UpdatesDisabled { reason }
    })
}

/// How soon the service tries again while it has no image to boot.
pub const FIRST_IMAGE_RETRY: Duration = Duration::from_secs(300);

/// How soon an update check that the settings turned off looks at them again.
pub const SETTINGS_RECHECK: Duration = Duration::from_secs(60);

/// How long after the service starts the first check runs, when there is an image to boot.
pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);

/// What the update checks need.
pub struct UpdateCheck {
    pub settings: UpdateSettings,
    pub updates: Updates,
    pub store: Arc<dyn SettingsStore>,
    pub build: String,
    /// Called after a new image was downloaded and checked, such as to make the image's
    /// direct-mapped system disk before the next start of Android needs it.
    pub on_new_image: Option<Box<dyn Fn() + Send>>,
}

/// Tells the user how a download goes: the notice changes with every whole percent, and the
/// log gets the start only.
#[derive(Default)]
pub struct DownloadAnnouncer {
    shown: Option<u128>,
}

impl DownloadAnnouncer {
    pub fn announce(&mut self, download: &Download, build: &str, notices: &UpdateNotices) {
        let percent = (download.done as u128 * 100)
            .checked_div(download.total as u128)
            .unwrap_or(100);
        if self.shown == Some(percent) {
            return;
        }
        self.shown = Some(percent);
        let notice = download.notice();
        if download.done == 0 {
            eprintln!("{build}: {notice}");
        }
        notices.set(notice);
    }
}

/// The schedule of the update checks, one turn at a time.
pub struct UpdateChecker {
    check: UpdateCheck,
    keys: Vec<VerifyingKey>,
    interval: Duration,
    next: Instant,
}

impl UpdateChecker {
    /// Starts the schedule at `now`: a check at once while there is no image to boot, else
    /// after [`FIRST_CHECK_DELAY`], then every `check_interval_hours`.
    pub fn new(check: UpdateCheck, now: Instant) -> Result<UpdateChecker, String> {
        let keys = check.settings.keys().map_err(|e| e.to_string())?;
        let interval = Duration::from_secs(check.settings.check_interval_hours.max(1) * 3600);
        let mut checker = UpdateChecker {
            check,
            keys,
            interval,
            next: now,
        };
        if !checker.no_image() {
            checker.next = now + FIRST_CHECK_DELAY;
        }
        Ok(checker)
    }

    /// When the next check is due.
    pub fn next_check(&self) -> Instant {
        self.next
    }

    fn no_image(&self) -> bool {
        let store = &self.check.updates.store;
        store
            .state()
            .map(|state| !store.has_image(&state.current.version))
            .unwrap_or(false)
    }

    /// Does what is due at `now`. Returns false when nothing was, so the caller waits a
    /// moment before asking again.
    pub fn tick(&mut self, now: Instant, fetch: &dyn Fetch) -> bool {
        let updates = &self.check.updates;
        let build = &self.check.build;
        self.next = next_image_check(self.next, now, !self.no_image(), FIRST_IMAGE_RETRY);
        // A user who chose another Android version waits for it now, not at the next turn.
        if updates.check_now.take() {
            self.next = now;
        }
        if now < self.next {
            return false;
        }
        let waiting_for_first = self.no_image();
        // An image on trial that failed with no image to go back to leaves no Android that
        // starts either: only a newer image gets the user out.
        let trial_failed = updates
            .store
            .state()
            .is_ok_and(|state| state.failed_trial().is_some());
        // Turned off in the settings, the list is not read, except for the first image,
        // without which no Android can start. A minute later it looks again, so turning
        // updates back on takes effect soon.
        if !waiting_for_first
            && !trial_failed
            && !updates.store.switch_pending()
            && !self.check.store.machine().image_updates
        {
            self.next = now + SETTINGS_RECHECK;
            return true;
        }
        let mut announcer = DownloadAnnouncer::default();
        let mut announce =
            |download: &Download| announcer.announce(download, build, &updates.notices);
        // The computer's release channel picks the image list (on the pre-release channel
        // the pre-release list beside the stable one) and the images it may take: a computer
        // on the stable channel never moves to a pre-release image.
        match check_alerting(
            &updates.store,
            fetch,
            &self.check.settings.list_url,
            &self.keys,
            self.check.store.machine().release_channel(),
            &updates.notices,
            &mut announce,
        ) {
            Ok(Some(notice)) => {
                eprintln!("{build}: {notice}");
                updates.notices.set(notice);
                if let Some(made) = &self.check.on_new_image {
                    made();
                }
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("{build}: checking for updates: {error}");
                if waiting_for_first {
                    updates.notices.set(format!(
                        "the Android image could not be downloaded yet ({error}); the service \
                         tries again in {} minutes",
                        FIRST_IMAGE_RETRY.as_secs() / 60
                    ));
                }
            }
        }
        // A download takes minutes: the next check counts from its end.
        let after = now.max(Instant::now());
        self.next = after
            + if self.no_image() {
                FIRST_IMAGE_RETRY
            } else {
                self.interval
            };
        true
    }
}

/// Checks the release list a minute after the service starts and then every
/// `check_interval_hours`, until `stop` is set. Without an image to boot (an installation
/// that bundled none), it checks at once and again every few minutes until one is in place,
/// and tells the user what it is downloading.
pub fn run_update_checks(check: UpdateCheck, fetch: &dyn Fetch, stop: Arc<AtomicBool>) {
    let build = check.build.clone();
    let mut checker = match UpdateChecker::new(check, Instant::now()) {
        Ok(checker) => checker,
        Err(error) => return eprintln!("{build}: not checking for updates: {error}"),
    };
    while !stop.load(Ordering::Relaxed) {
        if !checker.tick(Instant::now(), fetch) {
            thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod trial_blame_tests {
    use super::*;

    #[test]
    fn fr14_only_the_guests_own_failure_blames_an_image_on_trial() {
        let diagnostics = None;
        for reason in [
            StopReason::GuestExited {
                why: "the guest ended while booting".into(),
                diagnostics: diagnostics.clone(),
            },
            StopReason::GuestCrashed {
                why: "kernel panic".into(),
                diagnostics: diagnostics.clone(),
            },
            StopReason::AgentDidNotConnect {
                waited: Duration::from_secs(120),
                diagnostics: diagnostics.clone(),
            },
            StopReason::GuestFromOtherRelease("another schema".into()),
            StopReason::GuestFailedToStart(crate::verified_boot::not_verified("x")),
        ] {
            assert!(guest_failed(&reason), "{reason}");
        }
        for reason in [
            StopReason::HostFailed {
                why: "the user's disk could not be attached".into(),
                diagnostics: diagnostics.clone(),
            },
            StopReason::Requested,
            StopReason::ListenerFailed("the port is taken".into()),
            StopReason::StopFailed("the VM did not stop".into()),
            StopReason::PrerequisiteLost("the network service went away".into()),
        ] {
            assert!(!guest_failed(&reason), "{reason}");
        }
    }
}
