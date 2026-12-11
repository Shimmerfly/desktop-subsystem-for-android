//! The local API: the service that answers the apps in users' sessions, and the client
//! those apps use.
//!
//! The service takes each caller's user from the transport (the operating system reports
//! it) and acts on that user's Android only. Nothing a client sends can name another user.
//! A connection that breaks the rules is closed; the service and its other connections go
//! on.
//!
//! A client that asks to watch the tasks of its Android ([`HostApiClient::watch_tasks`])
//! gets the tasks there are now, and then the connection carries every change to them, as
//! the compositor needs to keep one window per task.
//!
//! A client that streams input ([`HostApiClient::stream_input`]) sends pointer events on its
//! connection from then on, and the service passes each to the caller's Android as it
//! arrives, without answering, so a pointer that moves fast is never held back.
//!
//! A client that carries the clipboard ([`HostApiClient::watch_clipboard`]) sends the text the
//! user copies on the host, and receives the text the caller's Android copies, on the same
//! connection, unanswered in both directions.
//!
//! A client that installs an APK ([`HostApiClient::install_apk`]) streams its content in pieces
//! after the first answer, and the service streams it on to the caller's Android as it comes,
//! then answers again with how the install ended.
//! A client that watches links ([`HostApiClient::watch_links`]) receives each web link the
//! caller's Android opens, for the host's browser. A client that sends a file
//! ([`HostApiClient::open_file`]) sends its content in pieces after the first answer, and the
//! service answers again once Android has the file.
//!
//! A client that watches notifications ([`HostApiClient::watch_notifications`]) receives the
//! notifications of the caller's Android as they are posted, changed and removed. What the user
//! does with one on the host goes back with [`HostApiClient::act_on_notification`], on any
//! connection.
//!
//! A client that watches print jobs ([`HostApiClient::watch_print_jobs`]) hears each print job
//! an app in the caller's Android starts, each job to one watcher only, and opens its print
//! dialog for it. It asks for the app's document with [`HostApiClient::lay_out_print_job`], on
//! any connection, and the documents come on the watch. It says what became of each job with
//! [`HostApiClient::report_print_job`], on any connection, and the service passes that to the
//! caller's Android.
//!
//! A client that watches widgets ([`HostApiClient::watch_widgets`]) receives the widgets placed
//! on the caller's desktop, each with where its window goes, then every frame and change. The
//! service remembers where each window is ([`HostApiClient::place_widget`]) in a
//! [`WidgetPlacements`] store, and forgets it when the widget is removed.
//!
//! A client that watches a task's accessibility tree ([`HostApiClient::watch_accessibility`])
//! receives the tree and its changes, and sends actions on its nodes, on the same connection.
//! The caller's Android reads the task's tree only while such a connection is open.

use crate::queue::{Bell, Receiver};
use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read};
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_protocol::host_api::types::{
    self, envelope::Body, request, response, Envelope, ErrorCode, Request, Response, Role,
};
use dsa_protocol::host_api::{
    client_connect, decode, encode, local_hello, send, service_accept, HandshakeError,
};
use dsa_transport::local::{LocalListener, Peer};
use dsa_transport::{Closer, Connection, Connector, FrameSender, Stop, TransportError};

/// How setting an app's root level went, as [`HostApiClient::set_app_root`] reports it.
pub use dsa_protocol::host_api::types::AppRootStatus;

use crate::accessibility::{
    service_focus_trace_line, AccessibilityTarget, AccessibilityWatch, ActionRequest, ActionResult,
    Announcement, FocusTrace, GuestAccessibility, TreeUpdate,
};
use crate::adb_discovery::AutoConnectState;
use crate::addon_disk::{Addon, AddonDisk};
use crate::alt_stores::{self, PlayPackages};
use crate::apk::{self, InstallOutcome, InstallPart, InstalledPackage};
use crate::app_audio::{self as app_audio, AppAudioStream, AppAudioWatch, VolumeChange};
use crate::app_windows::{
    self, AppWindowSettings, AppWindows, FullScreenDefaults, FullScreenPlace,
};
use crate::apps::{self, UninstallOutcome};
use crate::arm_translation::{self, GuestArmTranslation, Package, Source, Translator};
use crate::background::{
    self, BackgroundApp, BackgroundCommand, BackgroundEvent, BackgroundWatch, MediaCommand,
    MediaSession, Playback,
};
use crate::clipboard::Clip;
use crate::data_reset::{UserDataReset, RESET_STOP_WAIT};
use crate::device_identity::{
    ComputerSource, DeviceIdentity, DeviceIdentityStore, IdentityReport, ImageBuild,
};
use crate::diagnostics::HostFile;
use crate::drag::{self, DragChunk, DragItem, DragOffer, DragOut, DragRead};
use crate::files::{self, FileAction, FileTransfer};
use crate::gamepads::{GamepadEvent, GamepadInfo, GamepadRumble, GamepadState};
use crate::gapps::{self, GappsPackage, GuestGapps};
use crate::geocode::{self, GeocodeOutcome, GeocodeQuery};
use crate::graphics_state::GraphicsState;
use crate::guest_log::{DiagnosticsEvent, LogDumpEvent, LogEntry, LogFilter, LogWatch};
use crate::ime::{ImeCursor, ImeEditor, ImeEvent};
use crate::input::{CaptureInput, InputEvent, PointerEvent, StreamPointers};
use crate::keys::{KeyEvent, WindowKeys};
use crate::location::{Fix, LocationEvent, Wanted};
use crate::memory::{
    snapshot_from_wire, snapshot_to_wire, GuestMemoryReport, HostMemory, MemorySnapshot,
};
use crate::native_abi::{self, NativeLibraries, RunAsArmOutcome};
use crate::notifications::{
    self, Notification, NotificationAction, NotificationButton, NotificationEvent,
};
use crate::print::{
    self, Duplex, PageRange, PrintDocument, PrintEvent, PrintLayout, PrintOutcome, PrintPdf,
    PrintRequest,
};
use crate::resize_trace::{self, detail_requested, ResizeTrace, DETAIL_ENV};
use crate::session::{BackgroundRequest, GuestIdleWatch, Session, SessionError, SessionState};
use crate::settings::{Settings, SettingsStore};
use crate::share::{ShareOutcome, ShareRequest};
use crate::system_settings::SystemSettings;
use crate::tasks::{
    AppInfo, AppSettingsPage, AppShortcut, Bounds, FullScreenRequest, OverlayWindow,
    PinShortcutRequest, StatusBarAppearance, Task, TaskEvent, TaskOrientation, TaskRequest,
    TaskRequestError, TaskWatch,
};
use crate::touch_gestures::TouchGesturesState;
use crate::update::alerts::{self as update_alerts, UpdateAlert};
use crate::widevine::{self, WidevinePackage, WidevineStatus};
use crate::widget_stacks;
use crate::widgets::{
    self, AppIcon, MemoryWidgetPlacements, Placement, PreviewSource, Widget, WidgetError,
    WidgetEvent, WidgetFrame, WidgetGallery, WidgetPlacements, WidgetPreview, WidgetProvider,
    WidgetSize,
};
use dsa_protocol::control;

use crate::backup::{BackupReport, BackupService};
use crate::passkeys::{CeremonyResult, PasskeyEvent};
use crate::session::{KeyMintKeyState, RestoreOutcome};

mod games;
mod host_services;
pub use games::{GamepadList, GamepadListStream, GamepadSender, KeyMapStream};
pub use host_services::{BackupOutcome, PasskeyCeremonyWatch};

/// How long the service waits for Android to say whether a package is installed.
const PACKAGE_QUERY_WAIT: Duration = Duration::from_secs(10);

/// How long the service waits for Android to say what is dragged out of a window. The user
/// holds the button meanwhile, so it is short: a drag that does not start soon is no drag.
const DRAG_OUT_WAIT: Duration = Duration::from_secs(3);

/// How long the service waits for one piece of a dragged file. The app's content provider
/// may have to fetch or decode it, so it gets longer than a question.
const DRAG_READ_WAIT: Duration = Duration::from_secs(30);

/// How long the service waits for Android to list its widgets.
const WIDGET_LIST_WAIT: Duration = Duration::from_secs(20);

/// How long the service waits for Android to draw the previews asked for at once: up to
/// [`widgets::MAX_PREVIEWS_ASKED`] layouts, each drawn in a fraction of a second.
const WIDGET_PREVIEW_WAIT: Duration = Duration::from_secs(30);

/// How long the service waits for Android to place a widget, which includes the user
/// setting it up when its app asks them to.
pub const WIDGET_ADD_WAIT: Duration = Duration::from_secs(600);

/// One user's Android, as the service drives it.
pub trait UserAndroid: Send + Sync {
    fn state(&self) -> SessionState;
    /// Why it last stopped, in words a person can act on.
    fn last_reason(&self) -> Option<String>;
    /// What keeps it from being ready, and what to do, while something does.
    fn problem(&self) -> Option<String> {
        None
    }
    fn start(&self);
    /// As [`UserAndroid::start`], and `reason` says who asked, for the log.
    fn start_because(&self, reason: &str) {
        let _ = reason;
        self.start();
    }
    fn stop(&self);
    /// News about the Android image for the user, if there is any.
    fn update_notice(&self) -> Option<String> {
        None
    }
    /// Where an update of DSA itself stands, when this service updates DSA.
    fn program_update(&self) -> Option<ProgramProgress> {
        None
    }
    /// The update alerts `user`'s desktop has not shown yet: for the Android image and for
    /// DSA, the latest news about each. The watch of `user`'s notifications carries them.
    fn untold_update_alerts(&self, user: &str) -> Vec<UpdateAlert> {
        let _ = user;
        Vec::new()
    }
    /// `user`'s desktop was given `alert` to show, so it is not given it again.
    fn update_alert_told(&self, user: &str, alert: &UpdateAlert) {
        let _ = (user, alert);
    }
    /// Rings `bell` whenever what [`UserAndroid::untold_update_alerts`] says may have changed:
    /// an alert was raised, or what decides which are told changed. The watch of the user's
    /// notifications waits on it instead of asking every so often. Nothing rings it for an
    /// Android that raises no alerts.
    fn ring_on_update_alerts(&self, bell: &Bell) {
        let _ = bell;
    }
    /// Lets this Android restart by itself into an Android image downloaded while it runs
    /// (`on`), or leaves the image for its next start, as the user's image auto-restart
    /// setting says.
    fn image_auto_restart(&self, on: bool) {
        let _ = on;
    }
    /// The Android image this running Android waits to restart into, if one does.
    fn restart_pending(&self) -> Option<String> {
        None
    }
    /// Restarts this Android now into the image that waits for it, and returns that image;
    /// `None` when none waits, and nothing restarts. The restart happens on its own after the
    /// answer. An error says why it cannot.
    fn restart_for_update(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// The runtime ID of the VM (such as a GUID on Windows), if running.
    fn vm_id(&self) -> Option<String> {
        None
    }
    /// Rings `bell` whenever what [`UserAndroid::state`], [`UserAndroid::last_reason`] or
    /// [`UserAndroid::vm_id`] says may have changed. The watch of the status waits on it
    /// instead of asking every so often. Nothing rings it for an Android whose state never
    /// changes.
    fn ring_on_status_change(&self, bell: &Bell) {
        let _ = bell;
    }
    /// The app tasks of this Android now, and every change to them from now on. `None` when
    /// this Android does not report its tasks.
    fn watch_tasks(&self) -> Option<TaskWatch> {
        None
    }
    /// A window manager of this Android's user began (`true`) or stopped (`false`) watching
    /// the tasks. An Android that keeps the window manager running looks at it again then.
    fn window_manager_watching(&self, watching: bool) {
        let _ = watching;
    }
    /// Whether this Android's device is in deep idle (Doze) now, and from now on each change of
    /// that and each report of its memory: what the idle VM trim waits on. `None` when this
    /// Android does not tell.
    fn watch_guest_idle(&self) -> Option<GuestIdleWatch> {
        None
    }
    /// Asks this Android to close a task or to launch an app.
    fn request(&self, request: TaskRequest) -> Result<(), TaskRequestError> {
        let _ = request;
        Err(TaskRequestError::Failed(
            "this Android does not take requests about its tasks".into(),
        ))
    }
    /// Passes pointer input in a task's window to this Android. Required, with key and text
    /// input, so a wrapper around another Android cannot silently drop input by not
    /// forwarding it.
    fn pointer(&self, event: &PointerEvent) -> Result<(), TaskRequestError>;
    /// Passes a key pressed or released in a task's window to this Android.
    fn key(&self, event: &KeyEvent) -> Result<(), TaskRequestError>;
    /// Passes text composed or committed in a task's window to this Android.
    fn ime(&self, event: &ImeEvent) -> Result<(), TaskRequestError>;
    /// Passes the mouse of a task that holds pointer capture, or the end of the capture, to
    /// this Android.
    fn captured(&self, event: &CaptureInput) -> Result<(), TaskRequestError>;
    /// Hands keys `dsa key` presses (or releases) to the window of their task, which runs them
    /// through its app's key map as the keyboard's keys: through the watches of the tasks, as
    /// the window manager watches them. False when this Android has no such task, so the keys
    /// went nowhere. An Android that cannot says so.
    fn window_keys(&self, keys: &WindowKeys) -> Result<bool, TaskRequestError> {
        let _ = keys;
        Err(TaskRequestError::Failed(
            "this Android cannot press keys in its windows".into(),
        ))
    }
    /// The last report of how this Android uses its memory, if it has sent one since it
    /// started.
    fn guest_memory(&self) -> Option<GuestMemoryReport> {
        None
    }
    /// Asks this Android for a memory report now.
    fn request_guest_memory(&self) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed(
            "this Android does not report its memory".into(),
        ))
    }
    /// Rings `bell` whenever what the memory report says of this Android may have changed:
    /// a new report of the guest's memory, the VM's memory growing or given back, a change of
    /// state (Doze among them), an app window opening or closing. The watch of the memory, and
    /// a request that waits for a new report, wait on it instead of asking every so often. An
    /// Android that tells nothing more rings it where its state changes.
    fn ring_on_memory_change(&self, bell: &Bell) {
        self.ring_on_status_change(bell);
    }
    /// Lets this Android be frozen once it has been in Doze a while (`on`), or never, as the
    /// user's freeze setting says.
    fn freeze_when_idle(&self, on: bool) {
        let _ = on;
    }
    /// Freezes this Android until a task window is shown again.
    fn freeze(&self) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed(
            "this Android cannot be frozen".into(),
        ))
    }
    /// Shares the user's clipboard with this Android (`on`) or stops, as the user's clipboard
    /// setting says.
    fn share_clipboard(&self, on: bool);
    /// The user's host clipboard got `text`, for this Android to take while it is shared.
    fn host_clipboard(&self, text: String);
    /// The text this Android copies from now on, while the clipboard is shared. `None` when
    /// this Android does not share its clipboard at all.
    fn watch_clipboard(&self) -> Option<Receiver<String>>;
    /// The user's host clipboard got an image, as PNG, for this Android to take while the
    /// clipboard is shared. An Android that shares only text drops it.
    fn host_clipboard_image(&self, png: Vec<u8>) {
        let _ = png;
    }
    /// The text and the images this Android copies from now on, while the clipboard is
    /// shared. `None` when this Android shares only text, or nothing; its text then comes from
    /// [`UserAndroid::watch_clipboard`].
    fn watch_clips(&self) -> Option<Receiver<crate::clipboard::Clip>> {
        None
    }
    /// Lets the web links apps in this Android open go to apps in it (`on`), or to the host,
    /// as the user's setting says.
    fn links_in_android(&self, on: bool) {
        let _ = on;
    }
    /// The host has just started listening on this Android's device port `port`, so a HAL in
    /// it that could not reach the port tries again.
    fn device_port_listening(&self, port: u32) {
        let _ = port;
    }
    /// The graphics memory window of this Android's running VM, through which its renderer
    /// backs and drops the pieces it grants: `None` by default, and while the VM runs without
    /// one.
    fn graphics_memory(&self) -> Option<Arc<dyn crate::graphics_memory::GraphicsMemoryHost>> {
        None
    }
    /// Why this Android's running VM has no graphics memory window although one was
    /// configured: what refused it this boot. `None` by default, while the window is there,
    /// while the VM is not running, and when the settings turn it off.
    fn graphics_memory_unavailable(&self) -> Option<String> {
        None
    }
    /// The data window this Android's running VM's graphics memory was configured with, when it
    /// goes through fixed regions instead of a window: `None` by default, while the VM has a
    /// window, while it has neither, and while it is not running.
    fn fixed_graphics_memory(&self) -> Option<crate::graphics_memory::DataWindow> {
        None
    }
    /// The http and https links this Android opens from now on, while they go to the host.
    /// `None` when this Android does not send its links.
    fn watch_links(&self) -> Option<Receiver<String>> {
        None
    }
    /// Turns developer mode on (adb reaches this Android through `127.0.0.1:port`) or off,
    /// as the user's setting says. An error says why the port could not be opened.
    fn developer_mode(&self, on: bool, port: u16) -> Result<(), String> {
        if on {
            Err(format!(
                "this Android has no adb bridge, so 127.0.0.1:{port} stays closed"
            ))
        } else {
            Ok(())
        }
    }
    /// Turns the user's adb auto-connect setting on or off: whether, while developer mode is
    /// on, the port is attached to the user's adb server by itself.
    fn adb_auto_connect(&self, on: bool) {
        let _ = on;
    }
    /// Where auto-connect stands for this Android.
    fn adb_auto_connect_state(&self) -> AutoConnectState {
        AutoConnectState::Off
    }
    /// Whether this host's resolver answers this Android's DNS queries now: `Some(false)` when
    /// Android runs but asks its network's DNS servers itself, `None` when it cannot be said
    /// (Android is not running, or this host does not answer DNS queries at all).
    fn dns_answered_by_host(&self) -> Option<bool> {
        None
    }
    /// Sends a file to this Android, which asks the user which app opens or takes it.
    fn open_file(&self, file: &FileTransfer) -> Result<(), TaskRequestError> {
        let _ = file;
        Err(TaskRequestError::Failed(
            "this Android does not take files".into(),
        ))
    }
    /// Shows the user's host folders named in `folders` in this Android's shared storage
    /// while `on`, as the user's file sharing setting says.
    fn share_folders(&self, on: bool, folders: Vec<String>) {
        let _ = (on, folders);
    }
    /// Lets this Android trust the root certificates a user or an administrator added to the
    /// computer (`on`), or takes them away, as the user's setting says.
    fn trust_host_certificates(&self, on: bool) {
        let _ = on;
    }
    /// The root certificates added to the computer that this Android is given while the user's
    /// setting is on. Empty when this Android reads no trust store.
    fn host_certificates(&self) -> Vec<crate::host_certificates::ImportedCertificate> {
        Vec::new()
    }
    /// Sets the user's root elevation settings: the computer's switch and the apps with a
    /// level other than off. The running Android is told at once (see
    /// [`Session::set_root_elevation_config`]).
    fn set_root_elevation_config(&self, on: bool, apps: Vec<crate::root_elevation::AppLevel>) {
        let _ = (on, apps);
    }
    /// Asks the computer's administrator, in this user's session and through the prompt su
    /// calls use, to let `package` keep root without asking each time. `Err` says why not.
    fn approve_keep_root(&self, package: &str) -> Result<(), String> {
        let _ = package;
        Err("this computer cannot ask its administrator for root approval".into())
    }
    /// Asks the computer's administrator once, in this user's session and through the prompt
    /// su calls use, to let this user's root requests ask only the account's owner. `Ok` names
    /// who approved; `Err` says why not.
    fn approve_owner_mode(&self) -> Result<String, String> {
        Err("this computer cannot ask its administrator for root approval".into())
    }
    /// Asks the computer's administrator once, in this user's session and through the prompt
    /// su calls use, to loosen the computer's app install policy as `what` says. `Ok` names
    /// who approved; `Err` says why not.
    fn approve_install_policy(&self, what: &str) -> Result<String, String> {
        let _ = what;
        Err("this computer cannot ask its administrator for approval".into())
    }
    /// Has this Android decide each install by `policy` and `locks`: the guest's verifier asks
    /// the host about every install, and the host answers by them from now on.
    fn set_install_policy(
        &self,
        policy: crate::install_policy::InstallPolicy,
        locks: crate::install_policy::Locks,
    ) {
        let _ = (policy, locks);
    }
    /// The address (a WebDAV URL on the loopback address) the host's file manager opens this
    /// Android's shared storage at. It starts this Android when it is stopped.
    fn android_files(&self) -> Result<String, String> {
        Err("this Android does not show its files on the host".into())
    }
    /// As [`UserAndroid::android_files`], with the shared storage served under `token`, the
    /// first segment of every path, instead of one the session makes up. The files door uses
    /// the user's own key here, so the address it keeps does not change between sessions.
    fn android_files_with_token(&self, token: &str) -> Result<String, String> {
        let _ = token;
        Err("this Android does not show its files on the host".into())
    }
    /// The notifications of this Android from now on. `None` when it does not report them.
    fn watch_notifications(&self) -> Option<Receiver<NotificationEvent>> {
        None
    }
    /// The print jobs this Android's apps start from now on, and their documents. `None` when
    /// it does not print on the host.
    fn watch_print_jobs(&self) -> Option<Receiver<PrintEvent>> {
        None
    }
    /// Asks the app that prints one of this Android's print jobs for its document laid out as
    /// `layout`.
    fn lay_out_print_job(
        &self,
        job_id: u32,
        layout_id: u32,
        layout: &PrintLayout,
    ) -> Result<(), TaskRequestError> {
        let _ = (job_id, layout_id, layout);
        Err(TaskRequestError::Failed(
            "this Android does not print on the host".into(),
        ))
    }
    /// Tells this Android what became of one of its print jobs.
    fn print_result(&self, job_id: u32, outcome: &PrintOutcome) -> Result<(), TaskRequestError> {
        let _ = (job_id, outcome);
        Err(TaskRequestError::Failed(
            "this Android does not print on the host".into(),
        ))
    }
    /// The client reads a document of one of this Android's print jobs no more, where it lies in
    /// the memory Android shares for print documents: that memory may carry the next document.
    fn release_print_document(&self, job_id: u32, layout_id: u32) {
        let _ = (job_id, layout_id);
    }
    /// The address lookups of this Android's apps from now on. `None` when the host does not
    /// answer them.
    fn watch_geocoding(&self) -> Option<Receiver<GeocodeQuery>> {
        None
    }
    /// Tells this Android what one of its lookups found.
    fn geocode_result(
        &self,
        query_id: u32,
        outcome: &GeocodeOutcome,
    ) -> Result<(), TaskRequestError> {
        let _ = (query_id, outcome);
        Err(TaskRequestError::Failed(
            "this Android does not look addresses up on the host".into(),
        ))
    }
    /// What this Android's apps share with the host from now on. `None` when it does not
    /// share with the host.
    fn watch_shares(&self) -> Option<Receiver<ShareRequest>> {
        None
    }
    /// Tells this Android what became of one of its shares.
    fn share_result(&self, share_id: u32, outcome: &ShareOutcome) -> Result<(), TaskRequestError> {
        let _ = (share_id, outcome);
        Err(TaskRequestError::Failed(
            "this Android does not share with the host".into(),
        ))
    }
    /// Whether this Android wants the host's location, from what it wants now on. `None`
    /// when it takes no location from the host.
    fn watch_location(&self) -> Option<Receiver<Wanted>> {
        None
    }
    /// The user's app data backup the host keeps, if this Android has one. It answers while
    /// Android is stopped too.
    fn backup(&self) -> Option<Arc<BackupService>> {
        None
    }
    /// Has this Android back up every app now, and waits until it has.
    fn backup_now(&self) -> Result<control::BackupRunResult, TaskRequestError> {
        Err(TaskRequestError::Failed(
            "this Android keeps no backups on the host".into(),
        ))
    }
    /// Installs the apps of the backup this Android does not have, then restores every app's
    /// data from the backup.
    fn restore_backup(&self) -> Result<RestoreOutcome, TaskRequestError> {
        Err(TaskRequestError::Failed(
            "this Android keeps no backups on the host".into(),
        ))
    }
    /// Turns this Android's backup on or off, telling Android at once; off with
    /// `delete_backups`, removes the backups made so far and their key.
    fn set_backup(&self, on: bool, delete_backups: bool) -> Result<BackupReport, TaskRequestError> {
        let _ = (on, delete_backups);
        Err(TaskRequestError::Failed(
            "this Android keeps no backups on the host".into(),
        ))
    }
    /// How this Android's KeyMint root key is protected on the host. `None` when its KeyMint
    /// takes no root key from the host.
    fn keymint_key_state(&self) -> Option<KeyMintKeyState> {
        None
    }
    /// This Android's data was reset: its KeyMint root key goes, and the next start makes a
    /// new one.
    fn forget_keymint_root_key(&self) {}
    /// The passkey ceremonies of this Android from now on. `None` when it uses no passkeys of
    /// the host.
    fn watch_passkeys(&self) -> Option<Receiver<PasskeyEvent>> {
        None
    }
    /// Tells this Android what became of a passkey ceremony.
    fn passkey_result(&self, id: u64, result: CeremonyResult) -> Result<(), TaskRequestError> {
        let _ = (id, result);
        Err(TaskRequestError::Failed(
            "this Android uses no passkeys of the host".into(),
        ))
    }
    /// What the host's location service reported, for this Android while it wants a location.
    fn host_location(&self, event: LocationEvent) {
        let _ = event;
    }
    /// Serves this Android's speech and spelling from now on. `None` when it takes none from
    /// the host.
    fn serve_language(&self) -> Option<crate::language::relay::Served> {
        None
    }
    /// An answer of client `server`'s for this Android's speech and spelling.
    fn language_answer(&self, server: u64, envelope: control::Envelope) -> Result<(), String> {
        let _ = (server, envelope);
        Err("this Android takes no speech or spelling from the host".into())
    }
    /// Client `server` no longer serves this Android's speech and spelling.
    fn language_server_gone(&self, server: u64) {
        let _ = server;
    }
    /// Serves this Android's Bluetooth from now on. `None` when it takes none from the host.
    fn serve_bluetooth(&self) -> Option<crate::bluetooth::relay::Served> {
        None
    }
    /// A message of client `server`'s for this Android's Bluetooth.
    fn bluetooth_answer(&self, server: u64, envelope: control::Envelope) -> Result<(), String> {
        let _ = (server, envelope);
        Err("this Android takes no Bluetooth from the host".into())
    }
    /// Client `server` no longer serves this Android's Bluetooth.
    fn bluetooth_server_gone(&self, server: u64) {
        let _ = server;
    }
    /// The user's host system settings, which this Android follows: its time zone, languages,
    /// regional format, theme and accent color.
    fn set_system_settings(&self, settings: SystemSettings) {
        let _ = settings;
    }
    /// A change to the user's game controllers, which this Android shows its apps as gamepads.
    fn gamepad(&self, event: GamepadEvent) {
        let _ = event;
    }
    /// The rumble effects apps in this Android play on the user's controllers, from now on.
    /// `None` when this Android takes no controllers.
    fn watch_gamepad_rumble(&self) -> Option<Receiver<GamepadRumble>> {
        None
    }
    /// The apps that run in the background in this Android and every change to them.
    /// `None` when it does not report them.
    fn watch_background(&self) -> Option<BackgroundWatch> {
        None
    }
    /// The apps that run in the background in this Android now, and its media sessions.
    fn background_apps(&self) -> (Vec<BackgroundApp>, Vec<MediaSession>) {
        (Vec::new(), Vec::new())
    }
    /// Passes what the user did with an app that runs in the background to this Android.
    fn background_action(&self, request: BackgroundRequest) -> Result<(), TaskRequestError> {
        let _ = request;
        Err(TaskRequestError::Failed(
            "this Android does not report the apps that run in the background".into(),
        ))
    }
    /// Which app each output of this Android's sound plays and its volume, now and every list
    /// after it. `None` when it says nothing of its outputs.
    fn watch_app_audio(&self) -> Option<AppAudioWatch> {
        None
    }
    /// Gives this Android the volume the user set for one of its apps on the host.
    fn set_app_volume(&self, change: &VolumeChange) -> Result<(), TaskRequestError> {
        let _ = change;
        Err(TaskRequestError::Failed(
            "this Android takes no app volumes from the host".into(),
        ))
    }
    /// The widgets this Android hosts now and every change to them. `None` when it hosts none.
    fn watch_widgets(&self) -> Option<crate::session::WidgetWatch> {
        None
    }
    /// The widgets this Android hosts now, in ID order.
    fn widgets(&self) -> Vec<(i32, WidgetProvider)> {
        Vec::new()
    }
    /// Tells every watch of the widgets that the widgets `ids` are placed anew, as when Android
    /// describes them again, so each reads their placements again: a change to a widget stack
    /// moves widgets no window reported.
    fn announce_widgets(&self, ids: &[i32]) {
        let _ = ids;
    }
    /// The widgets the apps in this Android offer.
    fn widget_providers(&self) -> Result<Vec<WidgetProvider>, WidgetError> {
        Err(WidgetError::Refused(
            "this Android does not host widgets".into(),
        ))
    }
    /// The widgets the apps in this Android offer, and with `lazy_previews` without their
    /// previews and with each app's icon once instead. One that keeps no icons apart from
    /// its widgets gives its widgets as [`widget_providers`](Self::widget_providers) does.
    fn widget_gallery(&self, lazy_previews: bool) -> Result<WidgetGallery, WidgetError> {
        let _ = lazy_previews;
        self.widget_providers().map(|providers| WidgetGallery {
            providers,
            app_icons: Vec::new(),
        })
    }
    /// The previews of the widgets `providers` names, in that order, each once.
    fn widget_previews(&self, providers: &[String]) -> Result<Vec<WidgetPreview>, WidgetError> {
        let _ = providers;
        Err(WidgetError::Refused(
            "this Android does not draw widget previews".into(),
        ))
    }
    /// Places a new widget of `provider` and returns its ID.
    fn add_widget(&self, provider: &str) -> Result<i32, WidgetError> {
        let _ = provider;
        Err(WidgetError::Refused(
            "this Android does not host widgets".into(),
        ))
    }
    /// Removes a widget.
    fn remove_widget(&self, widget_id: i32) -> Result<(), TaskRequestError> {
        let _ = widget_id;
        Err(TaskRequestError::Failed(
            "this Android does not host widgets".into(),
        ))
    }
    /// Opens a placed widget's setup again and waits for the user to finish it (Ok) or leave
    /// it (Refused, with the reason).
    fn reconfigure_widget(&self, widget_id: i32) -> Result<(), WidgetError> {
        let _ = widget_id;
        Err(WidgetError::Refused(
            "this Android does not host widgets".into(),
        ))
    }
    /// Tells this Android the size of a widget's window.
    fn resize_widget(&self, widget_id: i32, size: WidgetSize) -> Result<(), TaskRequestError> {
        let _ = (widget_id, size);
        Err(TaskRequestError::Failed(
            "this Android does not host widgets".into(),
        ))
    }
    /// Passes pointer input in a widget's window to this Android.
    fn widget_pointer(&self, pointer: control::WidgetPointer) -> Result<(), TaskRequestError> {
        let _ = pointer;
        Err(TaskRequestError::Failed(
            "this Android does not host widgets".into(),
        ))
    }
    /// Passes what the user did with a notification on the host to this Android.
    fn notification_action(&self, action: NotificationAction) -> Result<(), TaskRequestError> {
        let _ = action;
        Err(TaskRequestError::Failed(
            "this Android does not show its notifications on the host".into(),
        ))
    }
    /// Installs the APK called `name`, of `size` bytes read from `content`, in this Android,
    /// and returns how the install ended. One install runs at a time; a second waits.
    fn install_apk(
        &self,
        name: &str,
        size: u64,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        let _ = (name, size, content);
        Err(InstallError::Refused(
            "this Android does not install APKs".into(),
        ))
    }
    /// Installs an APK as [`install_apk`](UserAndroid::install_apk) does, with its native code
    /// for `abi` (`x86_64` or `arm64-v8a`); `None` leaves the choice to Android. An Android
    /// that cannot be told an ABI installs the APK as Android chooses.
    fn install_apk_for(
        &self,
        name: &str,
        size: u64,
        abi: Option<&str>,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        let _ = abi;
        self.install_apk(name, size, content)
    }
    /// Installs an app made of several files, `parts`, whose bytes are read from `content` one
    /// after another, in this Android, with its native code for `abi` as in
    /// [`install_apk_for`](UserAndroid::install_apk_for), and returns how the install ended:
    /// the APKs go into one install session, and the expansion files into the app's folder
    /// under `Android/obb/`. `name` is the bundle the parts come from. One install runs at a
    /// time; a second waits.
    fn install_parts(
        &self,
        name: &str,
        parts: &[InstallPart],
        abi: Option<&str>,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        let _ = (name, parts, abi, content);
        Err(InstallError::Refused(
            "this Android does not install apps made of several APKs".into(),
        ))
    }
    /// Installs the app `package` again from the APKs it has in this Android, with its native
    /// code for arm64-v8a (`on`) or x86_64, keeping its data; with `erase_data`, also when
    /// that erases its data. Says how it went.
    fn set_run_as_arm(
        &self,
        package: &str,
        on: bool,
        erase_data: bool,
    ) -> Result<RunAsArmOutcome, TaskRequestError> {
        let _ = (package, on, erase_data);
        Err(TaskRequestError::Failed(
            "this Android cannot install its apps again".into(),
        ))
    }
    /// Reads up to `length` bytes from `offset` of `addon`'s image that a DSA from before the
    /// add-on disk left on this Android's disk, which the service moves onto the add-on disk.
    fn read_addon_image(
        &self,
        addon: Addon,
        offset: u64,
        length: u32,
    ) -> Result<AddonImagePart, InstallError> {
        let _ = (addon, offset, length);
        Err(InstallError::Refused(
            "this Android keeps no add-on image on its disk".into(),
        ))
    }
    /// Removes the ARM translation package's image a DSA from before the add-on disk left on
    /// this Android's disk.
    fn remove_arm_translation(&self) -> Result<GuestArmTranslation, InstallError> {
        Err(InstallError::Refused(
            "this Android cannot take an ARM translation package".into(),
        ))
    }
    /// Where ARM translation stands in this Android while it runs; `None` when it is not
    /// running or does not say.
    fn arm_translation(&self) -> Option<GuestArmTranslation> {
        None
    }
    /// Removes the Google apps' image a DSA from before the add-on disk left on this Android's
    /// disk.
    fn remove_gapps(&self) -> Result<GuestGapps, InstallError> {
        Err(InstallError::Refused(
            "this Android cannot take Google's apps".into(),
        ))
    }
    /// Where the Google apps stand in this Android while it runs, with the Android version
    /// and processor it reports; `None` when it is not running or does not say.
    fn gapps(&self) -> Option<GuestGapps> {
        None
    }
    /// What this Android has installed of `package`, if anything: its version and signing
    /// certificates.
    fn package_state(&self, package: &str) -> Result<Option<InstalledPackage>, TaskRequestError> {
        let _ = package;
        Err(TaskRequestError::Failed(
            "this Android cannot say which apps it has installed".into(),
        ))
    }
    /// Asks this Android to read its installed apps again, sizes included, and waits for the
    /// fresh list, which the watch of its tasks then carries.
    fn refresh_apps(&self) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed(
            "this Android cannot list its apps again".into(),
        ))
    }
    /// The pointer left a task's window with a button held (`out`): what an app is dragging
    /// out of it, which Android hands over, or `None` when nothing is being dragged.
    fn drag_out(&self, out: DragOut) -> Result<Option<DragOffer>, TaskRequestError> {
        let _ = out;
        Ok(None)
    }
    /// Part of a file of a drag this Android handed over.
    fn read_drag(&self, read: DragRead) -> Result<DragChunk, TaskRequestError> {
        let _ = read;
        Err(TaskRequestError::Failed(
            "this Android cannot send dragged files".into(),
        ))
    }
    /// Ends a drag this Android handed over, dropped or cancelled.
    fn end_drag(&self, drag_id: u32, dropped: bool) -> Result<(), TaskRequestError> {
        let _ = (drag_id, dropped);
        Ok(())
    }
    /// Opens Android's own settings of `package` in a window of its own, or the list of every
    /// app when it is `None`.
    fn open_app_settings(&self, package: Option<&str>) -> Result<(), TaskRequestError> {
        let _ = package;
        Err(TaskRequestError::Failed(
            "this Android cannot open its app settings".into(),
        ))
    }
    /// Opens one of Android's settings pages of `package` (`page`), or the list of every app
    /// when it is `None`. An Android that only has the app's info page opens that one.
    fn open_app_settings_page(
        &self,
        package: Option<&str>,
        page: AppSettingsPage,
    ) -> Result<(), TaskRequestError> {
        match page {
            AppSettingsPage::Details => self.open_app_settings(package),
            AppSettingsPage::AspectRatio | AppSettingsPage::OpenByDefault => {
                Err(TaskRequestError::Failed(
                    "this Android cannot open that settings page of an app".into(),
                ))
            }
        }
    }
    /// Uninstalls the user app `package` and says how it went.
    fn uninstall_app(&self, package: &str) -> Result<UninstallOutcome, TaskRequestError> {
        let _ = package;
        Err(TaskRequestError::Failed(
            "this Android cannot uninstall apps".into(),
        ))
    }
    /// Watches a task's accessibility tree; Android reads it while any watch of the task
    /// lasts. `None` when this Android does not export its accessibility tree.
    fn watch_accessibility(&self, task_id: i32) -> Option<AccessibilityWatch> {
        let _ = task_id;
        None
    }
    /// Asks this Android to do an action on a node of a task; the answer arrives on the
    /// task's watches.
    fn accessibility_action(
        &self,
        task_id: i32,
        action: &ActionRequest,
    ) -> Result<(), TaskRequestError> {
        let _ = (task_id, action);
        Err(TaskRequestError::Failed(
            "this Android does not export its accessibility tree".into(),
        ))
    }
    /// Watches the accessibility tree of the desktop widget `widget_id`; Android reads the
    /// widget's nodes while any watch of it lasts. `None` when this Android does not export
    /// its widgets' trees.
    fn watch_widget_accessibility(&self, widget_id: i32) -> Option<AccessibilityWatch> {
        let _ = widget_id;
        None
    }
    /// Asks this Android to do an action on a node of a desktop widget; the answer arrives on
    /// the widget's watches.
    fn widget_accessibility_action(
        &self,
        widget_id: i32,
        action: &ActionRequest,
    ) -> Result<(), TaskRequestError> {
        let _ = (widget_id, action);
        Err(TaskRequestError::Failed(
            "this Android does not export its widgets' accessibility trees".into(),
        ))
    }
    /// Reads this Android's log: the records the host holds that pass `filter`, then each new
    /// one. This Android reads its log only while a watch lasts. `None` when it cannot send
    /// its log.
    fn watch_log(&self, filter: LogFilter) -> Option<LogWatch> {
        let _ = filter;
        None
    }
    /// Why this Android's log is not coming, when it is known: Android was stopped because
    /// its image speaks another protocol than this host. A reader of the log is told, since
    /// otherwise it waits for records that cannot come.
    fn log_problem(&self) -> Option<String> {
        None
    }
    /// Asks this Android for everything its log holds now that passes `filter`.
    fn dump_log(
        &self,
        filter: LogFilter,
    ) -> Result<std::sync::mpsc::Receiver<LogDumpEvent>, TaskRequestError> {
        let _ = filter;
        Err(TaskRequestError::Failed(
            "this Android cannot send its log".into(),
        ))
    }
    /// The records of this Android's log the host holds now, oldest first.
    fn recent_log(&self) -> Vec<LogEntry> {
        Vec::new()
    }
    /// Asks this Android for its diagnostics.
    fn collect_diagnostics(
        &self,
    ) -> Result<std::sync::mpsc::Receiver<DiagnosticsEvent>, TaskRequestError> {
        Err(TaskRequestError::Failed(
            "this Android cannot gather its diagnostics".into(),
        ))
    }
}

/// Why an APK did not reach Android.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// The Android is not running.
    NotRunning(String),
    /// The APK was not taken, or did not arrive whole; the detail says why.
    Refused(String),
}

/// Why an ARM translation package's image did not reach the session's Android, as the local
/// API reports it.
fn arm_install_error(error: SessionError) -> InstallError {
    match error {
        SessionError::NotActive(state) => {
            InstallError::NotRunning(format!("Android is {state}; start it and try again"))
        }
        SessionError::InstallRefused(why) => InstallError::Refused(why),
        other => InstallError::Refused(format!("Android could not be reached: {other}")),
    }
}

/// A part of an add-on image a DSA from before the add-on disk left on an Android's disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddonImagePart {
    pub data: Vec<u8>,
    /// The size of the whole image.
    pub size: u64,
}

/// How much of an image left on an Android's disk is asked for at a time.
const LEFT_IMAGE_PART: u32 = 1 << 20;

/// An add-on image left on an Android's disk, read part by part as the add-on disk takes it.
struct LeftImage<'a> {
    android: &'a dyn UserAndroid,
    addon: Addon,
    /// Where the next part starts.
    at: u64,
    piece: Vec<u8>,
    /// How much of `piece` has been read.
    used: usize,
}

impl<'a> LeftImage<'a> {
    /// Asks for the first part, which says how large the image is.
    fn open(android: &'a dyn UserAndroid, addon: Addon) -> Result<(LeftImage<'a>, u64), String> {
        let first = android
            .read_addon_image(addon, 0, LEFT_IMAGE_PART)
            .map_err(|(InstallError::NotRunning(why) | InstallError::Refused(why))| why)?;
        let size = first.size;
        let at = first.data.len() as u64;
        Ok((
            LeftImage {
                android,
                addon,
                at,
                piece: first.data,
                used: 0,
            },
            size,
        ))
    }
}

impl Read for LeftImage<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.used == self.piece.len() {
            let part = self
                .android
                .read_addon_image(self.addon, self.at, LEFT_IMAGE_PART)
                .map_err(
                    |(InstallError::NotRunning(why) | InstallError::Refused(why))| {
                        io::Error::other(why)
                    },
                )?;
            self.at += part.data.len() as u64;
            self.piece = part.data;
            self.used = 0;
        }
        let length = buf.len().min(self.piece.len() - self.used);
        buf[..length].copy_from_slice(&self.piece[self.used..self.used + length]);
        self.used += length;
        Ok(length)
    }
}

impl UserAndroid for Session {
    fn state(&self) -> SessionState {
        Session::state(self)
    }
    fn last_reason(&self) -> Option<String> {
        Session::last_reason(self).map(|reason| reason.to_string())
    }
    /// What keeps the guest from being ready; while nothing does, what the last start left out
    /// (a device that ended the VM's host process), so the status says Android runs without it.
    fn problem(&self) -> Option<String> {
        Session::problem(self)
            .map(|problem| problem.to_string())
            .or_else(|| Session::left_out(self))
    }
    /// On a stopped session, returns once it has moved on, so that what the caller reads
    /// next is the start's progress or its failure, never the state from before it.
    fn start(&self) {
        // Named through the trait: `self.start_because` would pick Session's own method,
        // which only sends the request and returns before the session has moved on.
        UserAndroid::start_because(self, "a start request");
    }
    fn start_because(&self, reason: &str) {
        if Session::state(self) != SessionState::Stopped {
            return Session::start_because(self, reason);
        }
        let events = self.events();
        Session::start_because(self, reason);
        let _ = events.recv_timeout(Duration::from_secs(5));
    }
    fn stop(&self) {
        Session::stop(self)
    }
    fn vm_id(&self) -> Option<String> {
        Session::vm_id(self)
    }
    fn ring_on_status_change(&self, bell: &Bell) {
        Session::ring_on_change(self, bell)
    }
    fn watch_tasks(&self) -> Option<TaskWatch> {
        Some(Session::watch_tasks(self))
    }
    fn window_manager_watching(&self, watching: bool) {
        Session::window_manager_watching(self, watching)
    }
    fn watch_guest_idle(&self) -> Option<GuestIdleWatch> {
        Some(Session::watch_guest_idle(self))
    }
    fn watch_log(&self, filter: LogFilter) -> Option<LogWatch> {
        Some(Session::watch_log(self, filter))
    }
    fn log_problem(&self) -> Option<String> {
        Session::log_problem(self)
    }
    fn dump_log(
        &self,
        filter: LogFilter,
    ) -> Result<std::sync::mpsc::Receiver<LogDumpEvent>, TaskRequestError> {
        Session::dump_log(self, filter).map_err(request_error)
    }
    fn recent_log(&self) -> Vec<LogEntry> {
        Session::recent_log(self)
    }
    fn collect_diagnostics(
        &self,
    ) -> Result<std::sync::mpsc::Receiver<DiagnosticsEvent>, TaskRequestError> {
        Session::collect_diagnostics(self).map_err(request_error)
    }
    fn request(&self, request: TaskRequest) -> Result<(), TaskRequestError> {
        Session::request(self, request).map_err(request_error)
    }
    fn pointer(&self, event: &PointerEvent) -> Result<(), TaskRequestError> {
        Session::pointer(self, event).map_err(request_error)
    }
    fn key(&self, event: &KeyEvent) -> Result<(), TaskRequestError> {
        Session::key(self, event).map_err(request_error)
    }
    fn ime(&self, event: &ImeEvent) -> Result<(), TaskRequestError> {
        Session::ime(self, event).map_err(request_error)
    }
    fn captured(&self, event: &CaptureInput) -> Result<(), TaskRequestError> {
        Session::captured(self, event).map_err(request_error)
    }
    fn window_keys(&self, keys: &WindowKeys) -> Result<bool, TaskRequestError> {
        Ok(Session::window_keys(self, keys))
    }
    fn freeze(&self) -> Result<(), TaskRequestError> {
        Session::freeze(self).map_err(request_error)
    }
    fn freeze_when_idle(&self, on: bool) {
        Session::freeze_when_idle(self, on)
    }
    fn guest_memory(&self) -> Option<GuestMemoryReport> {
        Session::guest_memory(self)
    }
    fn request_guest_memory(&self) -> Result<(), TaskRequestError> {
        Session::request_guest_memory(self).map_err(request_error)
    }
    fn ring_on_memory_change(&self, bell: &Bell) {
        Session::ring_on_memory_change(self, bell)
    }
    fn share_clipboard(&self, on: bool) {
        Session::share_clipboard(self, on)
    }
    fn host_clipboard(&self, text: String) {
        Session::host_clipboard(self, text)
    }
    fn watch_clipboard(&self) -> Option<Receiver<String>> {
        Some(Session::watch_clipboard(self))
    }
    fn host_clipboard_image(&self, png: Vec<u8>) {
        Session::host_clipboard_image(self, png)
    }
    fn watch_clips(&self) -> Option<Receiver<crate::clipboard::Clip>> {
        Some(Session::watch_clips(self))
    }
    fn watch_location(&self) -> Option<Receiver<Wanted>> {
        Some(Session::watch_location(self))
    }
    fn watch_geocoding(&self) -> Option<Receiver<GeocodeQuery>> {
        Some(Session::watch_geocoding(self))
    }
    fn geocode_result(
        &self,
        query_id: u32,
        outcome: &GeocodeOutcome,
    ) -> Result<(), TaskRequestError> {
        Session::geocode_result(self, query_id, outcome).map_err(request_error)
    }
    fn watch_shares(&self) -> Option<Receiver<ShareRequest>> {
        Some(Session::watch_shares(self))
    }
    fn share_result(&self, share_id: u32, outcome: &ShareOutcome) -> Result<(), TaskRequestError> {
        Session::share_result(self, share_id, outcome).map_err(request_error)
    }
    fn host_location(&self, event: LocationEvent) {
        Session::host_location(self, event)
    }
    fn serve_language(&self) -> Option<crate::language::relay::Served> {
        Some(Session::serve_language(self))
    }
    fn language_answer(&self, server: u64, envelope: control::Envelope) -> Result<(), String> {
        Session::language_answer(self, server, envelope)
    }
    fn language_server_gone(&self, server: u64) {
        Session::language_server_gone(self, server)
    }
    fn serve_bluetooth(&self) -> Option<crate::bluetooth::relay::Served> {
        Some(Session::serve_bluetooth(self))
    }
    fn bluetooth_answer(&self, server: u64, envelope: control::Envelope) -> Result<(), String> {
        Session::bluetooth_answer(self, server, envelope)
    }
    fn bluetooth_server_gone(&self, server: u64) {
        Session::bluetooth_server_gone(self, server)
    }
    fn set_system_settings(&self, settings: SystemSettings) {
        Session::set_system_settings(self, settings)
    }
    fn gamepad(&self, event: GamepadEvent) {
        Session::gamepad(self, event)
    }
    fn watch_gamepad_rumble(&self) -> Option<Receiver<GamepadRumble>> {
        Some(Session::watch_gamepad_rumble(self))
    }
    fn links_in_android(&self, on: bool) {
        Session::links_in_android(self, on)
    }
    fn device_port_listening(&self, port: u32) {
        Session::device_port_listening(self, port)
    }
    fn graphics_memory(&self) -> Option<Arc<dyn crate::graphics_memory::GraphicsMemoryHost>> {
        Session::graphics_memory(self)
    }
    fn graphics_memory_unavailable(&self) -> Option<String> {
        Session::graphics_memory_unavailable(self)
    }
    fn fixed_graphics_memory(&self) -> Option<crate::graphics_memory::DataWindow> {
        Session::fixed_graphics_memory(self)
    }
    fn developer_mode(&self, on: bool, port: u16) -> Result<(), String> {
        Session::developer_mode(self, on, port)
    }
    fn adb_auto_connect(&self, on: bool) {
        Session::adb_auto_connect(self, on)
    }
    fn adb_auto_connect_state(&self) -> AutoConnectState {
        Session::adb_auto_connect_state(self)
    }
    fn dns_answered_by_host(&self) -> Option<bool> {
        Session::dns_answered_by_host(self)
    }
    fn watch_links(&self) -> Option<Receiver<String>> {
        Some(Session::watch_links(self))
    }
    fn open_file(&self, file: &FileTransfer) -> Result<(), TaskRequestError> {
        Session::open_file(self, file).map_err(request_error)
    }
    fn share_folders(&self, on: bool, folders: Vec<String>) {
        Session::share_folders(self, on, folders)
    }
    fn trust_host_certificates(&self, on: bool) {
        Session::trust_host_certificates(self, on)
    }
    fn host_certificates(&self) -> Vec<crate::host_certificates::ImportedCertificate> {
        Session::host_certificates(self)
    }
    fn set_root_elevation_config(&self, on: bool, apps: Vec<crate::root_elevation::AppLevel>) {
        Session::set_root_elevation_config(self, on, apps)
    }
    fn approve_keep_root(&self, package: &str) -> Result<(), String> {
        Session::approve_keep_root(self, package)
    }
    fn approve_owner_mode(&self) -> Result<String, String> {
        Session::approve_owner_mode(self)
    }
    fn approve_install_policy(&self, what: &str) -> Result<String, String> {
        Session::approve_install_policy(self, what)
    }
    fn set_install_policy(
        &self,
        policy: crate::install_policy::InstallPolicy,
        locks: crate::install_policy::Locks,
    ) {
        Session::set_install_policy(self, policy, locks)
    }
    fn android_files(&self) -> Result<String, String> {
        Session::android_files(self)
    }
    fn android_files_with_token(&self, token: &str) -> Result<String, String> {
        Session::android_files_with_token(self, token)
    }
    fn watch_notifications(&self) -> Option<Receiver<NotificationEvent>> {
        Some(Session::watch_notifications(self))
    }
    fn notification_action(&self, action: NotificationAction) -> Result<(), TaskRequestError> {
        Session::notification_action(self, action).map_err(request_error)
    }
    fn watch_print_jobs(&self) -> Option<Receiver<PrintEvent>> {
        Some(Session::watch_print_jobs(self))
    }
    fn lay_out_print_job(
        &self,
        job_id: u32,
        layout_id: u32,
        layout: &PrintLayout,
    ) -> Result<(), TaskRequestError> {
        Session::lay_out_print_job(self, job_id, layout_id, layout).map_err(request_error)
    }
    fn print_result(&self, job_id: u32, outcome: &PrintOutcome) -> Result<(), TaskRequestError> {
        Session::print_result(self, job_id, outcome).map_err(request_error)
    }
    fn release_print_document(&self, job_id: u32, layout_id: u32) {
        Session::release_print_document(self, job_id, layout_id)
    }
    fn backup(&self) -> Option<Arc<BackupService>> {
        Session::backup(self)
    }
    fn backup_now(&self) -> Result<control::BackupRunResult, TaskRequestError> {
        Session::backup_now(self).map_err(request_error)
    }
    fn restore_backup(&self) -> Result<RestoreOutcome, TaskRequestError> {
        Session::restore_backup(self).map_err(request_error)
    }
    fn set_backup(&self, on: bool, delete_backups: bool) -> Result<BackupReport, TaskRequestError> {
        Session::set_backup(self, on, delete_backups).map_err(request_error)
    }
    fn keymint_key_state(&self) -> Option<KeyMintKeyState> {
        Session::keymint_key_state(self)
    }
    fn forget_keymint_root_key(&self) {
        Session::forget_keymint_root_key(self)
    }
    fn watch_passkeys(&self) -> Option<Receiver<PasskeyEvent>> {
        Session::watch_passkeys(self)
    }
    fn passkey_result(&self, id: u64, result: CeremonyResult) -> Result<(), TaskRequestError> {
        Session::passkey_result(self, id, result).map_err(TaskRequestError::Failed)
    }
    fn watch_widgets(&self) -> Option<crate::session::WidgetWatch> {
        Some(Session::watch_widgets(self))
    }
    fn watch_background(&self) -> Option<BackgroundWatch> {
        Some(Session::watch_background(self))
    }
    fn watch_app_audio(&self) -> Option<AppAudioWatch> {
        Some(Session::watch_app_audio(self))
    }
    fn set_app_volume(&self, change: &VolumeChange) -> Result<(), TaskRequestError> {
        Session::set_app_volume(self, change);
        Ok(())
    }
    fn background_apps(&self) -> (Vec<BackgroundApp>, Vec<MediaSession>) {
        Session::background_apps(self)
    }
    fn background_action(&self, request: BackgroundRequest) -> Result<(), TaskRequestError> {
        Session::background_action(self, request).map_err(request_error)
    }
    fn widgets(&self) -> Vec<(i32, WidgetProvider)> {
        Session::widgets(self)
    }
    fn announce_widgets(&self, ids: &[i32]) {
        Session::announce_widgets(self, ids)
    }
    fn widget_providers(&self) -> Result<Vec<WidgetProvider>, WidgetError> {
        Session::widget_providers(self, WIDGET_LIST_WAIT).map_err(widget_error)
    }
    fn widget_gallery(&self, lazy_previews: bool) -> Result<WidgetGallery, WidgetError> {
        Session::widget_gallery(self, lazy_previews, WIDGET_LIST_WAIT).map_err(widget_error)
    }
    fn widget_previews(&self, providers: &[String]) -> Result<Vec<WidgetPreview>, WidgetError> {
        Session::widget_previews(self, providers, WIDGET_PREVIEW_WAIT).map_err(widget_error)
    }
    fn add_widget(&self, provider: &str) -> Result<i32, WidgetError> {
        Session::add_widget(self, provider, WIDGET_ADD_WAIT).map_err(widget_error)
    }
    fn remove_widget(&self, widget_id: i32) -> Result<(), TaskRequestError> {
        Session::remove_widget(self, widget_id).map_err(request_error)
    }
    fn reconfigure_widget(&self, widget_id: i32) -> Result<(), WidgetError> {
        Session::reconfigure_widget(self, widget_id, WIDGET_ADD_WAIT).map_err(widget_error)
    }
    fn resize_widget(&self, widget_id: i32, size: WidgetSize) -> Result<(), TaskRequestError> {
        Session::resize_widget(self, widget_id, size).map_err(request_error)
    }
    fn widget_pointer(&self, pointer: control::WidgetPointer) -> Result<(), TaskRequestError> {
        Session::widget_pointer(self, pointer).map_err(request_error)
    }
    fn install_apk(
        &self,
        name: &str,
        size: u64,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        UserAndroid::install_apk_for(self, name, size, None, content)
    }
    fn install_apk_for(
        &self,
        name: &str,
        size: u64,
        abi: Option<&str>,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        Session::install_apk_for(self, name, size, abi, content).map_err(install_error)
    }
    fn install_parts(
        &self,
        name: &str,
        parts: &[InstallPart],
        abi: Option<&str>,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        Session::install_parts(self, name, parts, abi, content).map_err(install_error)
    }
    fn set_run_as_arm(
        &self,
        package: &str,
        on: bool,
        erase_data: bool,
    ) -> Result<RunAsArmOutcome, TaskRequestError> {
        Session::set_run_as_arm(self, package, on, erase_data, native_abi::REINSTALL_WAIT)
            .map_err(request_error)
    }
    fn package_state(&self, package: &str) -> Result<Option<InstalledPackage>, TaskRequestError> {
        Session::package_state(self, package, PACKAGE_QUERY_WAIT).map_err(request_error)
    }
    fn drag_out(&self, out: DragOut) -> Result<Option<DragOffer>, TaskRequestError> {
        Session::drag_out(self, out, DRAG_OUT_WAIT).map_err(request_error)
    }
    fn read_drag(&self, read: DragRead) -> Result<DragChunk, TaskRequestError> {
        Session::read_drag(self, read, DRAG_READ_WAIT).map_err(request_error)
    }
    fn end_drag(&self, drag_id: u32, dropped: bool) -> Result<(), TaskRequestError> {
        Session::end_drag(self, drag_id, dropped).map_err(request_error)
    }
    fn read_addon_image(
        &self,
        addon: Addon,
        offset: u64,
        length: u32,
    ) -> Result<AddonImagePart, InstallError> {
        let image = match addon {
            Addon::Gapps => control::AddonImage::Gapps,
            Addon::ArmTranslation => control::AddonImage::ArmTranslation,
            Addon::Widevine => {
                return Err(InstallError::Refused(
                    "no DSA kept the Widevine module on Android's disk".into(),
                ))
            }
        };
        Session::read_addon_image(self, image, offset, length)
            .map(|part| AddonImagePart {
                data: part.data,
                size: part.size,
            })
            .map_err(arm_install_error)
    }
    fn remove_arm_translation(&self) -> Result<GuestArmTranslation, InstallError> {
        Session::remove_arm_translation(self).map_err(arm_install_error)
    }
    fn arm_translation(&self) -> Option<GuestArmTranslation> {
        Session::arm_translation(self).ok()
    }
    fn remove_gapps(&self) -> Result<GuestGapps, InstallError> {
        Session::remove_gapps(self).map_err(arm_install_error)
    }
    fn gapps(&self) -> Option<GuestGapps> {
        Session::gapps(self).ok()
    }
    fn refresh_apps(&self) -> Result<(), TaskRequestError> {
        Session::refresh_apps(self, apps::REFRESH_WAIT).map_err(request_error)
    }
    fn open_app_settings(&self, package: Option<&str>) -> Result<(), TaskRequestError> {
        Session::open_app_settings(self, package).map_err(request_error)
    }
    fn open_app_settings_page(
        &self,
        package: Option<&str>,
        page: AppSettingsPage,
    ) -> Result<(), TaskRequestError> {
        Session::open_app_settings_page(self, package, page).map_err(request_error)
    }
    fn uninstall_app(&self, package: &str) -> Result<UninstallOutcome, TaskRequestError> {
        Session::uninstall_app(self, package, apps::UNINSTALL_WAIT).map_err(request_error)
    }
    fn watch_accessibility(&self, task_id: i32) -> Option<AccessibilityWatch> {
        Some(Session::watch_accessibility(self, task_id))
    }
    fn accessibility_action(
        &self,
        task_id: i32,
        action: &ActionRequest,
    ) -> Result<(), TaskRequestError> {
        Session::accessibility_action(self, task_id, action).map_err(request_error)
    }
    fn watch_widget_accessibility(&self, widget_id: i32) -> Option<AccessibilityWatch> {
        Some(Session::watch_widget_accessibility(self, widget_id))
    }
    fn widget_accessibility_action(
        &self,
        widget_id: i32,
        action: &ActionRequest,
    ) -> Result<(), TaskRequestError> {
        Session::widget_accessibility_action(self, widget_id, action).map_err(request_error)
    }
}

fn widget_error(error: SessionError) -> WidgetError {
    match error {
        SessionError::WidgetRefused(why) => WidgetError::Refused(why),
        other => match request_error(other) {
            TaskRequestError::NotRunning(why) => WidgetError::NotRunning(why),
            TaskRequestError::Failed(why) => WidgetError::Refused(why),
        },
    }
}

/// What an install that did not end with Android's answer tells a client.
fn install_error(error: SessionError) -> InstallError {
    match error {
        SessionError::NotActive(state) => InstallError::NotRunning(format!(
            "Android is {state}; start it and install the app again"
        )),
        SessionError::InstallRefused(why) => InstallError::Refused(why),
        other => InstallError::Refused(format!("the app did not reach Android: {other}")),
    }
}

fn request_error(error: SessionError) -> TaskRequestError {
    match error {
        SessionError::NotActive(state @ (SessionState::Starting | SessionState::Stalled)) => {
            TaskRequestError::NotRunning(format!(
                "Android is {state}, not ready yet; `dsa status` says how far it has got"
            ))
        }
        SessionError::NotActive(state) => TaskRequestError::NotRunning(format!(
            "Android is {state}, not running; start it first (dsa start)"
        )),
        other => TaskRequestError::Failed(other.to_string()),
    }
}

/// Finds or creates the Android of a user.
pub trait UserAndroids: Send + Sync {
    /// The Android of `user` (an identity as the transport reports it), created on first
    /// use. An error says why this user cannot have one.
    fn android(&self, user: &str) -> Result<Arc<dyn UserAndroid>, String>;
    /// The users whose Android is not stopped, with its state.
    fn running(&self) -> Vec<(String, SessionState)>;
    /// Stops every user's Android and waits at most `timeout` for all of them. Returns the
    /// users whose Android had not stopped by then, with its state.
    fn stop_all(&self, timeout: Duration) -> Vec<(String, SessionState)>;
    /// Every user's Android made so far, running or not, for a change to a setting of the
    /// computer's that each of them follows.
    fn existing(&self) -> Vec<(String, Arc<dyn UserAndroid>)> {
        Vec::new()
    }
    /// Rings `bell` whenever any user's Android changes its state or VM
    /// ([`UserAndroid::ring_on_status_change`]), and when a user's Android is made, so the
    /// service's own work that follows every Android sleeps until then.
    fn ring_on_change(&self, bell: &Bell) {
        let _ = bell;
    }
}

/// The answer to a request to update DSA itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramUpdate {
    /// The version setup is installing; `None` when there is nothing newer.
    pub installing: Option<String>,
    /// What happens next, in words for the user.
    pub detail: String,
}

/// How far an update of DSA itself has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProgramPhase {
    /// The new version's setup file is being downloaded.
    Downloading,
    /// Every user's Android is being stopped so setup can run.
    StoppingAndroid,
    /// Setup is installing the new version; it stops the service and starts the new one.
    Installing,
    /// Setup has installed the new version and the service is restarting into it.
    Restarting,
    /// The service is the version an update has just installed.
    Applied,
    /// The update failed and the version before it is still installed.
    Failed,
}

impl ProgramPhase {
    /// The phase's name as `dsa status --json` writes it, such as `stopping_android`.
    pub fn as_str(self) -> &'static str {
        match self {
            ProgramPhase::Downloading => "downloading",
            ProgramPhase::StoppingAndroid => "stopping_android",
            ProgramPhase::Installing => "installing",
            ProgramPhase::Restarting => "restarting",
            ProgramPhase::Applied => "applied",
            ProgramPhase::Failed => "failed",
        }
    }

    /// Whether the update is still under way, so the user should leave DSA alone.
    pub fn in_progress(self) -> bool {
        !matches!(self, ProgramPhase::Applied | ProgramPhase::Failed)
    }

    fn to_wire(self) -> types::ProgramUpdatePhase {
        match self {
            ProgramPhase::Downloading => types::ProgramUpdatePhase::Downloading,
            ProgramPhase::StoppingAndroid => types::ProgramUpdatePhase::StoppingAndroid,
            ProgramPhase::Installing => types::ProgramUpdatePhase::Installing,
            ProgramPhase::Restarting => types::ProgramUpdatePhase::Restarting,
            ProgramPhase::Applied => types::ProgramUpdatePhase::Applied,
            ProgramPhase::Failed => types::ProgramUpdatePhase::Failed,
        }
    }

    fn from_wire(phase: i32) -> Option<ProgramPhase> {
        Some(match types::ProgramUpdatePhase::try_from(phase).ok()? {
            types::ProgramUpdatePhase::Downloading => ProgramPhase::Downloading,
            types::ProgramUpdatePhase::StoppingAndroid => ProgramPhase::StoppingAndroid,
            types::ProgramUpdatePhase::Installing => ProgramPhase::Installing,
            types::ProgramUpdatePhase::Restarting => ProgramPhase::Restarting,
            types::ProgramUpdatePhase::Applied => ProgramPhase::Applied,
            types::ProgramUpdatePhase::Failed => ProgramPhase::Failed,
            types::ProgramUpdatePhase::Unspecified => return None,
        })
    }
}

/// Where an update of DSA itself stands.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProgramProgress {
    pub phase: ProgramPhase,
    /// The version being installed, or the one installed or that failed.
    pub version: String,
}

impl ProgramProgress {
    pub fn new(phase: ProgramPhase, version: impl Into<String>) -> ProgramProgress {
        ProgramProgress {
            phase,
            version: version.into(),
        }
    }

    fn to_wire(&self) -> types::ProgramUpdateProgress {
        types::ProgramUpdateProgress {
            phase: self.phase.to_wire() as i32,
            version: self.version.clone(),
        }
    }

    fn from_wire(progress: &types::ProgramUpdateProgress) -> Option<ProgramProgress> {
        Some(ProgramProgress {
            phase: ProgramPhase::from_wire(progress.phase)?,
            version: progress.version.clone(),
        })
    }
}

impl fmt::Display for ProgramProgress {
    /// What the update is doing, in words for the user.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let version = &self.version;
        match self.phase {
            ProgramPhase::Downloading => write!(f, "downloading DSA {version}"),
            ProgramPhase::StoppingAndroid => write!(
                f,
                "stopping Android to install DSA {version}; do not close DSA or start Android \
                 apps until the update is done"
            ),
            ProgramPhase::Installing => write!(
                f,
                "installing DSA {version}; do not close DSA or start Android apps until the \
                 update is done"
            ),
            ProgramPhase::Restarting => write!(
                f,
                "DSA is restarting to finish the update to {version}; do not close DSA or \
                 start Android apps until it is done"
            ),
            ProgramPhase::Applied => write!(f, "updated to DSA {version}"),
            ProgramPhase::Failed => write!(f, "updating to DSA {version} failed"),
        }
    }
}

/// Updates DSA itself when a user asks (`dsa update`).
pub trait UpdateProgram: Send + Sync {
    /// Installs the newest version now. An error says why it cannot.
    fn update_now(&self) -> Result<ProgramUpdate, String>;
}

/// One Android per user, each created by `create` the first time its user asks.
pub struct PerUser<F> {
    create: F,
    androids: Mutex<HashMap<String, Arc<dyn UserAndroid>>>,
    /// The bells of [`UserAndroids::ring_on_change`], given to each Android as it is made.
    followers: Mutex<Vec<Bell>>,
}

impl<F> PerUser<F>
where
    F: Fn(&str) -> Result<Arc<dyn UserAndroid>, String> + Send + Sync,
{
    pub fn new(create: F) -> PerUser<F> {
        PerUser {
            create,
            androids: Mutex::new(HashMap::new()),
            followers: Mutex::new(Vec::new()),
        }
    }
}

/// The users of `androids` whose Android is not stopped, with its state.
pub fn running_of<'a>(
    androids: impl IntoIterator<Item = (&'a String, &'a Arc<dyn UserAndroid>)>,
) -> Vec<(String, SessionState)> {
    androids
        .into_iter()
        .map(|(user, android)| (user.clone(), android.state()))
        .filter(|(_, state)| *state != SessionState::Stopped)
        .collect()
}

/// Stops every Android of `androids` and waits at most `timeout` for all of them. Returns
/// the users whose Android had not stopped by then, with its state.
pub fn stop_every(
    androids: Vec<(String, Arc<dyn UserAndroid>)>,
    timeout: Duration,
) -> Vec<(String, SessionState)> {
    // A computer that sleeps meanwhile takes none of the time.
    let deadline = crate::awake::now() + timeout;
    let watched: Vec<&dyn UserAndroid> = androids.iter().map(|(_, a)| a.as_ref()).collect();
    let mut running = Vec::new();
    let mut asked = false;
    loop {
        let left = deadline.saturating_sub(crate::awake::now());
        let stopped = wait_for_status(
            &watched,
            Instant::now() + left,
            || {
                if !std::mem::replace(&mut asked, true) {
                    for (_, android) in &androids {
                        android.stop();
                    }
                }
            },
            || {
                running = running_of(androids.iter().map(|(user, android)| (user, android)));
                running.is_empty()
            },
        );
        if stopped || crate::awake::now() >= deadline {
            return running;
        }
    }
}

/// Does `act`, then sleeps until `done` holds or `deadline` passes, and says whether `done`
/// held. `done` is asked first and again each time one of `androids` says its status may have
/// changed ([`UserAndroid::ring_on_status_change`]), so nothing looks on a timer. The bell is
/// given to each Android before `act`, so a change `act` causes is never missed.
pub fn wait_for_status(
    androids: &[&dyn UserAndroid],
    deadline: Instant,
    act: impl FnOnce(),
    mut done: impl FnMut() -> bool,
) -> bool {
    let changed = Bell::new();
    for android in androids {
        android.ring_on_status_change(&changed);
    }
    act();
    let mut seen = 0;
    let held = loop {
        if done() {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        if !changed.wait_until(&mut seen, Some(deadline)) {
            break done();
        }
    };
    // A closed bell is let go by whatever rings it at its next change.
    changed.closer().close();
    held
}

impl<F> PerUser<F> {
    fn snapshot(&self) -> Vec<(String, Arc<dyn UserAndroid>)> {
        self.androids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(user, android)| (user.clone(), Arc::clone(android)))
            .collect()
    }
}

impl<F> UserAndroids for PerUser<F>
where
    F: Fn(&str) -> Result<Arc<dyn UserAndroid>, String> + Send + Sync,
{
    fn android(&self, user: &str) -> Result<Arc<dyn UserAndroid>, String> {
        let mut androids = self.androids.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(android) = androids.get(user) {
            return Ok(Arc::clone(android));
        }
        let android = (self.create)(user)?;
        androids.insert(user.to_string(), Arc::clone(&android));
        drop(androids);
        for bell in self
            .followers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            android.ring_on_status_change(bell);
            bell.ring();
        }
        Ok(android)
    }
    fn running(&self) -> Vec<(String, SessionState)> {
        let androids = self.snapshot();
        running_of(androids.iter().map(|(user, android)| (user, android)))
    }
    fn stop_all(&self, timeout: Duration) -> Vec<(String, SessionState)> {
        stop_every(self.snapshot(), timeout)
    }
    fn existing(&self) -> Vec<(String, Arc<dyn UserAndroid>)> {
        self.snapshot()
    }
    fn ring_on_change(&self, bell: &Bell) {
        // Kept first, so an Android made meanwhile gets it either way.
        self.followers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(bell.clone());
        for (_, android) in self.snapshot() {
            android.ring_on_status_change(bell);
        }
    }
}

fn to_wire(state: SessionState) -> types::SessionState {
    match state {
        SessionState::Stopped => types::SessionState::Stopped,
        SessionState::Starting => types::SessionState::Starting,
        SessionState::Active => types::SessionState::Active,
        SessionState::Dozing => types::SessionState::Dozing,
        SessionState::Frozen => types::SessionState::Frozen,
        SessionState::Stopping => types::SessionState::Stopping,
        SessionState::Stalled => types::SessionState::Stalled,
    }
}

fn task_to_wire(task: Task) -> types::Task {
    let fullscreen = task.asks_for_full_screen();
    let fullscreen_request = match task.fullscreen_request {
        FullScreenRequest::None => types::FullScreenRequest::None,
        FullScreenRequest::Explicit => types::FullScreenRequest::Explicit,
        FullScreenRequest::BarsHidden => types::FullScreenRequest::BarsHidden,
    } as i32;
    types::Task {
        task_id: task.task_id,
        bounds: Some(types::Rect {
            left: task.bounds.left,
            top: task.bounds.top,
            right: task.bounds.right,
            bottom: task.bounds.bottom,
        }),
        package_name: task.package_name,
        label: task.label,
        focused: task.focused,
        density_dpi: task.density_dpi,
        max_width: task.max_width,
        max_height: task.max_height,
        min_width: task.min_width,
        min_height: task.min_height,
        status_bar_appearance: match task.status_bar {
            StatusBarAppearance::Unspecified => types::StatusBarAppearance::Unspecified,
            StatusBarAppearance::Light => types::StatusBarAppearance::Light,
            StatusBarAppearance::Dark => types::StatusBarAppearance::Dark,
        } as i32,
        status_bar_color: task.status_bar_color,
        orientation: match task.orientation {
            TaskOrientation::Unspecified => types::TaskOrientation::Unspecified,
            TaskOrientation::Portrait => types::TaskOrientation::Portrait,
            TaskOrientation::Landscape => types::TaskOrientation::Landscape,
        } as i32,
        fullscreen,
        fullscreen_request,
        picture_in_picture: task.picture_in_picture,
        transparent_caption: task.transparent_caption,
        caption_interactive: task
            .caption_interactive
            .iter()
            .map(|rect| types::Rect {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            })
            .collect(),
        can_go_back: task.can_go_back,
        handles_density_change: task.handles_density_change,
        forced_density_available: task.forced_density_available,
        overlay: task.overlay.map(|overlay| types::OverlayWindow {
            window_type: overlay.window_type,
            focusable: overlay.focusable,
            touchable: overlay.touchable,
            density_dpi: overlay.density_dpi,
        }),
        below_title_bar: task.below_title_bar,
        title_bar_contract_forced: task.title_bar_contract_forced,
    }
}

fn task_from_wire(task: types::Task) -> Task {
    let status_bar = match task.status_bar_appearance() {
        types::StatusBarAppearance::Unspecified => StatusBarAppearance::Unspecified,
        types::StatusBarAppearance::Light => StatusBarAppearance::Light,
        types::StatusBarAppearance::Dark => StatusBarAppearance::Dark,
    };
    let orientation = match task.orientation() {
        types::TaskOrientation::Unspecified => TaskOrientation::Unspecified,
        types::TaskOrientation::Portrait => TaskOrientation::Portrait,
        types::TaskOrientation::Landscape => TaskOrientation::Landscape,
    };
    let bounds = task.bounds.unwrap_or_default();
    let fullscreen_request = match task.fullscreen_request() {
        types::FullScreenRequest::Explicit => FullScreenRequest::Explicit,
        types::FullScreenRequest::BarsHidden => FullScreenRequest::BarsHidden,
        types::FullScreenRequest::None => FullScreenRequest::None,
    };
    Task {
        task_id: task.task_id,
        bounds: Bounds {
            left: bounds.left,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.bottom,
        },
        package_name: task.package_name,
        label: task.label,
        focused: task.focused,
        density_dpi: task.density_dpi,
        max_width: task.max_width,
        max_height: task.max_height,
        min_width: task.min_width,
        min_height: task.min_height,
        status_bar,
        status_bar_color: task.status_bar_color,
        orientation,
        fullscreen_request,
        picture_in_picture: task.picture_in_picture,
        transparent_caption: task.transparent_caption,
        caption_interactive: task
            .caption_interactive
            .iter()
            .map(|rect| Bounds {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            })
            .collect(),
        can_go_back: task.can_go_back,
        handles_density_change: task.handles_density_change,
        forced_density_available: task.forced_density_available,
        overlay: task.overlay.map(|overlay| OverlayWindow {
            window_type: overlay.window_type,
            focusable: overlay.focusable,
            touchable: overlay.touchable,
            density_dpi: overlay.density_dpi,
        }),
        below_title_bar: task.below_title_bar,
        title_bar_contract_forced: task.title_bar_contract_forced,
    }
}

/// The controller change a local API message carries; `None` when it carries none.
fn gamepad_from_wire(event: types::GamepadEvent) -> Option<GamepadEvent> {
    use types::gamepad_event::Event;
    let clamp = |value: i32| value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let trigger = |value: u32| value.min(255) as u8;
    let id = |value: u32| value.min(u32::from(u16::MAX)) as u16;
    Some(match event.event? {
        Event::Connected(pad) => GamepadEvent::Connected(GamepadInfo {
            pad_id: pad.pad_id,
            name: pad.name,
            vendor_id: id(pad.vendor_id),
            product_id: id(pad.product_id),
            rumble: pad.rumble,
        }),
        Event::Disconnected(pad) => GamepadEvent::Disconnected { pad_id: pad.pad_id },
        Event::State(state) => GamepadEvent::State(GamepadState {
            pad_id: state.pad_id,
            buttons: state.buttons & crate::gamepads::buttons::ALL,
            left_x: clamp(state.left_x),
            left_y: clamp(state.left_y),
            right_x: clamp(state.right_x),
            right_y: clamp(state.right_y),
            left_trigger: trigger(state.left_trigger),
            right_trigger: trigger(state.right_trigger),
        }),
        // The list for the Games page, which the connection takes apart.
        Event::Inventory(_) => return None,
    })
}

/// The local API message that carries a controller change.
fn gamepad_to_wire(event: &GamepadEvent) -> types::GamepadEvent {
    use types::gamepad_event::Event;
    let event = match event {
        GamepadEvent::Connected(info) => Event::Connected(types::GamepadConnected {
            pad_id: info.pad_id,
            name: info.name.clone(),
            vendor_id: u32::from(info.vendor_id),
            product_id: u32::from(info.product_id),
            rumble: info.rumble,
        }),
        GamepadEvent::Disconnected { pad_id } => {
            Event::Disconnected(types::GamepadDisconnected { pad_id: *pad_id })
        }
        GamepadEvent::State(state) => Event::State(types::GamepadState {
            pad_id: state.pad_id,
            buttons: state.buttons,
            left_x: i32::from(state.left_x),
            left_y: i32::from(state.left_y),
            right_x: i32::from(state.right_x),
            right_y: i32::from(state.right_y),
            left_trigger: u32::from(state.left_trigger),
            right_trigger: u32::from(state.right_trigger),
        }),
    };
    types::GamepadEvent { event: Some(event) }
}

fn app_to_wire(app: AppInfo) -> types::AppInfo {
    types::AppInfo {
        package_name: app.package_name,
        label: app.label,
        icon_png: app.icon_png,
        version_name: app.version_name,
        version_code: app.version_code,
        first_install_time_ms: app.first_install_time_ms,
        last_update_time_ms: app.last_update_time_ms,
        system_app: app.system_app,
        app_bytes: app.app_bytes,
        data_bytes: app.data_bytes,
        cache_bytes: app.cache_bytes,
        native_libraries: app.native_libraries.to_wire(),
        primary_abi: app.primary_abi,
        caption_icon_png: app.caption_icon_png,
        multiple_windows: app.multiple_windows,
        root: app.root,
        shortcuts: app.shortcuts.into_iter().map(shortcut_to_wire).collect(),
        shared_user_id: app.shared_user_id,
        game: app.game,
    }
}

fn shortcut_to_wire(shortcut: AppShortcut) -> types::AppShortcut {
    types::AppShortcut {
        id: shortcut.id,
        short_label: shortcut.short_label,
        long_label: shortcut.long_label,
        icon_png: shortcut.icon_png,
        rank: shortcut.rank,
        manifest: shortcut.manifest,
        dynamic: shortcut.dynamic,
        pinned: shortcut.pinned,
    }
}

fn shortcut_from_wire(shortcut: types::AppShortcut) -> AppShortcut {
    AppShortcut {
        id: shortcut.id,
        short_label: shortcut.short_label,
        long_label: shortcut.long_label,
        icon_png: shortcut.icon_png,
        rank: shortcut.rank,
        manifest: shortcut.manifest,
        dynamic: shortcut.dynamic,
        pinned: shortcut.pinned,
    }
}

fn pin_request_to_wire(request: PinShortcutRequest) -> types::PinShortcutRequest {
    types::PinShortcutRequest {
        request_id: request.request_id,
        package_name: request.package_name,
        app_label: request.app_label,
        shortcut: Some(shortcut_to_wire(request.shortcut)),
    }
}

fn pin_request_from_wire(request: types::PinShortcutRequest) -> Option<PinShortcutRequest> {
    Some(PinShortcutRequest {
        request_id: request.request_id,
        package_name: request.package_name,
        app_label: request.app_label,
        shortcut: shortcut_from_wire(request.shortcut?),
    })
}

fn app_from_wire(app: types::AppInfo) -> AppInfo {
    AppInfo {
        package_name: app.package_name,
        label: app.label,
        icon_png: app.icon_png,
        version_name: app.version_name,
        version_code: app.version_code,
        first_install_time_ms: app.first_install_time_ms,
        last_update_time_ms: app.last_update_time_ms,
        system_app: app.system_app,
        app_bytes: app.app_bytes,
        data_bytes: app.data_bytes,
        cache_bytes: app.cache_bytes,
        primary_abi: app.primary_abi,
        native_libraries: NativeLibraries::from_wire(&app.native_libraries),
        caption_icon_png: app.caption_icon_png,
        multiple_windows: app.multiple_windows,
        root: app.root,
        shortcuts: app.shortcuts.into_iter().map(shortcut_from_wire).collect(),
        shared_user_id: app.shared_user_id,
        game: app.game,
    }
}

fn event_to_wire(event: TaskEvent) -> types::TaskEvent {
    use types::task_event::Body as Event;
    let body = match event {
        TaskEvent::Updated(task) => Event::Updated(task_to_wire(task)),
        TaskEvent::Removed { task_id } => Event::Removed(types::TaskRemoved { task_id }),
        TaskEvent::Frames {
            task_id,
            display_id,
        } => Event::Frames(types::TaskFrames {
            task_id,
            display_id,
        }),
        TaskEvent::App(app) => Event::App(app_to_wire(app)),
        TaskEvent::Installed(apps) => Event::Installed(installed_to_wire(Some(apps))),
        TaskEvent::ImeCursor { task_id, cursor } => Event::ImeCursor(types::ImeCursor {
            task_id,
            cursor: Some(types::Rect {
                left: cursor.left,
                top: cursor.top,
                right: cursor.right,
                bottom: cursor.bottom,
            }),
        }),
        TaskEvent::ImeEditor { task_id, editor } => Event::ImeEditor(editor.to_wire(task_id)),
        TaskEvent::PinShortcut(request) => Event::PinShortcut(pin_request_to_wire(request)),
        TaskEvent::PointerCapture { task_id, captured } => {
            Event::PointerCapture(types::PointerCapture { task_id, captured })
        }
        TaskEvent::WindowKeys(keys) => Event::WindowKeys(types::WindowKeys {
            task_id: keys.task_id,
            key_codes: keys.key_codes,
            down: keys.down,
            press_id: keys.press_id,
        }),
        TaskEvent::Launched { package_name } => {
            Event::AppLaunched(types::AppLaunched { package_name })
        }
    };
    types::TaskEvent { body: Some(body) }
}

fn event_from_wire(event: types::TaskEvent) -> Option<TaskEvent> {
    use types::task_event::Body as Event;
    Some(match event.body? {
        Event::Updated(task) => TaskEvent::Updated(task_from_wire(task)),
        Event::Removed(removed) => TaskEvent::Removed {
            task_id: removed.task_id,
        },
        Event::Frames(frames) => TaskEvent::Frames {
            task_id: frames.task_id,
            display_id: frames.display_id,
        },
        Event::App(app) => TaskEvent::App(app_from_wire(app)),
        Event::Installed(installed) => TaskEvent::Installed(installed_from_wire(installed)?),
        Event::ImeCursor(cursor) => {
            let rect = cursor.cursor.unwrap_or_default();
            TaskEvent::ImeCursor {
                task_id: cursor.task_id,
                cursor: ImeCursor {
                    left: rect.left,
                    top: rect.top,
                    right: rect.right,
                    bottom: rect.bottom,
                },
            }
        }
        // A description that makes no sense is dropped; the next one replaces it.
        Event::ImeEditor(editor) => {
            let (task_id, editor) = ImeEditor::from_wire(&editor).ok()?;
            TaskEvent::ImeEditor { task_id, editor }
        }
        Event::PinShortcut(request) => TaskEvent::PinShortcut(pin_request_from_wire(request)?),
        Event::PointerCapture(capture) => TaskEvent::PointerCapture {
            task_id: capture.task_id,
            captured: capture.captured,
        },
        Event::WindowKeys(keys) => TaskEvent::WindowKeys(WindowKeys {
            task_id: keys.task_id,
            key_codes: keys.key_codes,
            down: keys.down,
            press_id: keys.press_id,
        }),
        Event::AppLaunched(launched) => TaskEvent::Launched {
            package_name: launched.package_name,
        },
    })
}

/// The tasks of `events`, as a list of tasks, a list of their displays and a list of their
/// apps.
fn tasks_to_wire(events: Vec<TaskEvent>) -> types::Tasks {
    let mut tasks = types::Tasks::default();
    for event in events {
        match event {
            TaskEvent::Updated(task) => tasks.tasks.push(task_to_wire(task)),
            TaskEvent::Frames {
                task_id,
                display_id,
            } => tasks.frames.push(types::TaskFrames {
                task_id,
                display_id,
            }),
            TaskEvent::App(app) => tasks.apps.push(app_to_wire(app)),
            TaskEvent::Installed(apps) => tasks.installed = Some(installed_to_wire(Some(apps))),
            TaskEvent::Removed { .. }
            | TaskEvent::ImeCursor { .. }
            | TaskEvent::ImeEditor { .. }
            | TaskEvent::PinShortcut(_)
            | TaskEvent::PointerCapture { .. }
            | TaskEvent::WindowKeys(_)
            | TaskEvent::Launched { .. } => {}
        }
    }
    tasks
}

/// The installed apps on the wire; `None` when the Android has not said which it has.
fn installed_to_wire(apps: Option<Vec<AppInfo>>) -> types::InstalledApps {
    types::InstalledApps {
        known: apps.is_some(),
        apps: apps
            .unwrap_or_default()
            .into_iter()
            .map(app_to_wire)
            .collect(),
    }
}

fn installed_from_wire(installed: types::InstalledApps) -> Option<Vec<AppInfo>> {
    installed
        .known
        .then(|| installed.apps.into_iter().map(app_from_wire).collect())
}

/// What `android` has of the packages Google Play and microG both take, with the certificates
/// each is really signed with.
fn play_packages(android: &dyn UserAndroid) -> Result<PlayPackages, TaskRequestError> {
    Ok(PlayPackages {
        services: android.package_state(alt_stores::PLAY_SERVICES_PACKAGE)?,
        store: android.package_state(alt_stores::PLAY_STORE_PACKAGE)?,
    })
}

/// The installed apps among `events`, if the Android has said which it has.
fn installed_of(events: Vec<TaskEvent>) -> Option<Vec<AppInfo>> {
    events.into_iter().find_map(|event| match event {
        TaskEvent::Installed(apps) => Some(apps),
        _ => None,
    })
}

fn tasks_from_wire(tasks: types::Tasks) -> TaskList {
    TaskList {
        installed: tasks.installed.and_then(installed_from_wire),
        tasks: tasks.tasks.into_iter().map(task_from_wire).collect(),
        frames: tasks
            .frames
            .into_iter()
            .map(|frames| (frames.task_id, frames.display_id))
            .collect(),
        apps: tasks.apps.into_iter().map(app_from_wire).collect(),
    }
}

/// The sending half of a stream to a client, shared by the thread that sends what the host
/// has for the client and the thread that answers what the client sends, so their frames
/// never interleave.
#[derive(Clone)]
pub(crate) struct Outbox(Arc<Mutex<Box<dyn FrameSender>>>);

impl Outbox {
    /// Sends `body`. False once the client cannot be reached.
    pub(crate) fn send(&self, body: Body) -> bool {
        self.frame(&encode(&Envelope { body: Some(body) }))
    }

    fn frame(&self, frame: &[u8]) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(frame)
            .is_ok()
    }
}

/// Carries a stream with a client both ways until either side ends it.
///
/// `outbound` runs on a thread of its own, once at the start and again each time `bell` rings
/// (every queue it reads rings it, [`crate::queue::Receiver::ring`]): it sends what the host
/// has for the client, and returns false once the stream is over on the host's side, which
/// closes the connection. This thread waits for the client's frames with no time limit and
/// hands each to `inbound`, which returns false to end the stream; the client going away ends
/// it too, and closes the bell, which ends the other thread. Neither thread wakes for anything
/// else. `what` says what the stream does, for the log.
pub(crate) fn carry_stream(
    mut connection: Box<dyn Connection>,
    peer: &Peer,
    what: &str,
    bell: Bell,
    outbound: impl FnMut(&Outbox) -> bool + Send,
    mut inbound: impl FnMut(Vec<u8>, &Outbox) -> bool,
) {
    let split = match (connection.try_clone_sender(), connection.closer()) {
        (Some(sender), Ok(closer)) => Some((sender, closer)),
        _ => None,
    };
    let Some((sender, closer)) = split else {
        eprintln!(
            "local API: the connection of a client of {} that {what} cannot send while it \
             receives; closing it",
            peer.user
        );
        connection.close();
        return;
    };
    let outbox = Outbox(Arc::new(Mutex::new(sender)));
    thread::scope(|scope| {
        let ringing = bell.clone();
        let sending = outbox.clone();
        let mut outbound = outbound;
        let spawned = thread::Builder::new()
            .name("dsa-host-api-out".into())
            .spawn_scoped(scope, move || {
                let mut seen = 0;
                while outbound(&sending) {
                    if !ringing.wait(&mut seen) {
                        return;
                    }
                }
                closer.close();
            });
        if let Err(why) = spawned {
            eprintln!(
                "local API: could not start the thread that sends to a client of {} that {what} \
                 ({why}); closing its connection",
                peer.user
            );
            return;
        }
        loop {
            match connection.recv(None) {
                Ok(frame) => {
                    if !inbound(frame, &outbox) {
                        break;
                    }
                }
                Err(TransportError::Timeout) => {}
                Err(_) => break,
            }
        }
        bell.close();
    });
    connection.close();
}

/// What `outbound` of a stream that only passes on a queue does with it: hands each item to
/// `send` until the queue is empty (true: wait for more) or ends (false: the stream is over).
/// `send` returns false when the client cannot be reached.
pub(crate) fn pass_on<T>(queue: &Receiver<T>, mut send: impl FnMut(T) -> bool) -> bool {
    loop {
        match queue.try_recv() {
            Ok(item) => {
                if !send(item) {
                    return false;
                }
            }
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

/// The time a stream's `next` waits that has no limit: it returns only with what comes, when
/// the stream ends, or when its closer is used.
pub const UNTIL_CLOSED: Duration = Duration::MAX;

/// The time limit a client's read passes to the transport: none for [`UNTIL_CLOSED`].
pub(crate) fn wait_limit(timeout: Duration) -> Option<Duration> {
    (timeout != UNTIL_CLOSED).then_some(timeout)
}

/// The sending half of a stream from the service, from its `sender`: one thread sends on it
/// while another waits in the stream's `next`.
pub struct StreamSender(Box<dyn FrameSender>);

impl StreamSender {
    /// Sends `body` on the stream.
    pub fn send(&mut self, body: Body) -> Result<(), ClientError> {
        self.0
            .send(&encode(&Envelope { body: Some(body) }))
            .map_err(ClientError::Transport)
    }

    /// Says that the host's clipboard got `clip`, as [`ClipboardStream::send`] and
    /// [`ClipboardStream::send_image`] do.
    pub fn send_clip(&mut self, clip: &Clip) -> Result<(), ClientError> {
        match clip {
            Clip::Text(text) => self.send(Body::ClipboardText(types::ClipboardText {
                text: text.clone(),
            })),
            Clip::Image(png) => {
                crate::clipboard::check_image(png).map_err(ClientError::Malformed)?;
                self.send(Body::ClipboardImage(types::ClipboardImage {
                    png: png.to_vec(),
                }))
            }
        }
    }

    /// Sends the host's speech and spelling answer, as [`LanguageServiceStream::send`] does.
    pub fn send_language(&mut self, answer: &control::Envelope) -> Result<(), ClientError> {
        self.send(Body::LanguageServiceFrame(types::LanguageServiceFrame {
            control: dsa_protocol::encode(answer),
        }))
    }

    /// Sends a Bluetooth message of the host, as [`BluetoothServiceStream::send`] does.
    pub fn send_bluetooth(&mut self, message: &control::Envelope) -> Result<(), ClientError> {
        self.send(Body::BluetoothServiceFrame(types::BluetoothServiceFrame {
            control: dsa_protocol::encode(message),
        }))
    }
}

/// Gives the client streams the two handles a follower needs to wait in `next` with no time
/// limit: one that ends the wait from another thread, and one that sends meanwhile.
macro_rules! stream_handles {
    ($($stream:ty),*) => {
        $(impl $stream {
            /// Ends this stream from another thread: a `next` waiting now returns an error at
            /// once, and so does every later one.
            pub fn closer(&self) -> Result<Closer, ClientError> {
                self.connection.closer().map_err(ClientError::Transport)
            }

            /// A handle that sends on this stream from another thread while this one waits in
            /// `next`. An error for a transport that cannot share a connection.
            pub fn sender(&self) -> Result<StreamSender, ClientError> {
                self.connection
                    .try_clone_sender()
                    .map(StreamSender)
                    .ok_or_else(|| {
                        ClientError::Transport(TransportError::Unsupported(
                            "this connection cannot send while another thread receives".into(),
                        ))
                    })
            }
        })*
    };
}

stream_handles!(
    TaskStream,
    NotificationStream,
    ClipboardStream,
    LanguageServiceStream,
    BluetoothServiceStream,
    LocationStream,
    GeocodeStream,
    ShareStream,
    PrintStream,
    LinkStream,
    WidgetStream,
    StatusStream,
    MemoryStream,
    PasskeyCeremonyWatch,
    BackgroundStream,
    crate::app_audio::AppAudioStream
);

/// What `inbound` of a stream the client sends nothing on does with a frame: one that cannot
/// be read is dropped, anything else closes the connection.
fn nothing_expected(frame: &[u8], peer: &Peer, what: &str) -> bool {
    match decode(frame) {
        Ok(_) => {
            eprintln!(
                "local API: a client of {} sent something on a connection that {what}; closing \
                 its connection",
                peer.user
            );
            false
        }
        Err(error) => {
            eprintln!(
                "local API: a client of {} sent an unreadable frame on a connection that {what} \
                 ({error}); dropping it",
                peer.user
            );
            true
        }
    }
}

/// Carries the speech and spelling of `android` between it and the client on `connection`,
/// until either goes away.
fn carry_language(
    connection: Box<dyn Connection>,
    peer: &Peer,
    android: &dyn UserAndroid,
    served: &crate::language::relay::Served,
) {
    let bell = Bell::new();
    served.requests.ring(&bell);
    carry_stream(
        connection,
        peer,
        "serves speech and spelling",
        bell,
        |out| {
            pass_on(&served.requests, |request| {
                out.send(Body::LanguageServiceFrame(types::LanguageServiceFrame {
                    control: dsa_protocol::encode(&request),
                }))
            })
        },
        |frame, _| {
            let carried = match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::LanguageServiceFrame(frame)),
                }) => dsa_protocol::decode(&frame.control).map_err(|e| e.to_string()),
                Ok(_) => {
                    eprintln!(
                        "local API: a client of {} sent something other than speech or spelling \
                         on a connection that serves them; closing its connection",
                        peer.user
                    );
                    return false;
                }
                Err(error) => Err(error.to_string()),
            };
            match carried {
                Ok(envelope) => {
                    if let Err(why) = android.language_answer(served.id, envelope) {
                        eprintln!(
                            "local API: a client of {} sent what Android did not ask for \
                             ({why}); closing its connection",
                            peer.user
                        );
                        return false;
                    }
                }
                Err(why) => eprintln!(
                    "local API: a client of {} sent an unreadable frame on a connection that \
                     serves speech and spelling ({why}); dropping it",
                    peer.user
                ),
            }
            true
        },
    );
}

/// Carries the Bluetooth of `android` between it and the client on `connection`, until either
/// goes away.
fn carry_bluetooth(
    connection: Box<dyn Connection>,
    peer: &Peer,
    android: &dyn UserAndroid,
    served: &crate::bluetooth::relay::Served,
) {
    let bell = Bell::new();
    served.requests.ring(&bell);
    carry_stream(
        connection,
        peer,
        "serves Bluetooth",
        bell,
        |out| {
            pass_on(&served.requests, |request| {
                out.send(Body::BluetoothServiceFrame(types::BluetoothServiceFrame {
                    control: dsa_protocol::encode(&request),
                }))
            })
        },
        |frame, _| {
            let carried = match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::BluetoothServiceFrame(frame)),
                }) => dsa_protocol::decode(&frame.control).map_err(|e| e.to_string()),
                Ok(_) => {
                    eprintln!(
                        "local API: a client of {} sent something other than Bluetooth on a \
                         connection that serves it; closing its connection",
                        peer.user
                    );
                    return false;
                }
                Err(error) => Err(error.to_string()),
            };
            match carried {
                Ok(envelope) => {
                    if let Err(why) = android.bluetooth_answer(served.id, envelope) {
                        eprintln!(
                            "local API: a client of {} sent a Bluetooth message the host never \
                             sends ({why}); closing its connection",
                            peer.user
                        );
                        return false;
                    }
                }
                Err(why) => eprintln!(
                    "local API: a client of {} sent an unreadable frame on a connection that \
                     serves Bluetooth ({why}); dropping it",
                    peer.user
                ),
            }
            true
        },
    );
}

/// How long the service waits for the next piece of an APK a client sends. A client reads the
/// file as it sends it, so a gap this long means it is stuck or gone.
const APK_CHUNK_WAIT: Duration = Duration::from_secs(30);

/// How long a client waits for the service to say how an install ended: one install waits for
/// another, and the guest may take minutes to verify and compile a large app.
const INSTALL_ANSWER_WAIT: Duration = Duration::from_secs(30 * 60);

/// How long a client waits for the service to say where the Google apps stand: the service
/// asks the running Android, and its agent for the device's Android ID.
const GAPPS_ANSWER_WAIT: Duration = Duration::from_secs(30);

/// How long the service waits for the next piece of a file a client sends. A client reads
/// the file before it starts, so a gap this long means it is stuck or gone.
const FILE_CHUNK_WAIT: Duration = Duration::from_secs(30);

/// How long a client waits for the service to say Android has a file: sending 64 MiB into
/// the guest takes seconds, and each chunk may wait half a minute for the agent.
const FILE_ANSWER_WAIT: Duration = Duration::from_secs(5 * 60);

/// What a watch's client receives for one message from the guest.
fn client_body(update: GuestAccessibility) -> Body {
    match update {
        GuestAccessibility::Tree(tree) => Body::AccessibilityTree(tree.to_host_api()),
        GuestAccessibility::ActionResult(result) => {
            Body::AccessibilityActionResult(result.to_host_api())
        }
        GuestAccessibility::Announcement(announcement) => {
            Body::AccessibilityAnnouncement(announcement.to_host_api())
        }
    }
}

/// Logs when a tree the service passes on moves the focus, with the time it passed.
/// The line starts with the caller's user, so the user's diagnostics archive keeps it.
fn trace_focus(
    trace: &mut FocusTrace,
    update: &GuestAccessibility,
    target: AccessibilityTarget,
    user: &str,
) {
    if let GuestAccessibility::Tree(tree) = update {
        if let Some(line) = trace.moved(tree, target, "the host service sent it on") {
            eprintln!("{}", service_focus_trace_line(user, &line));
        }
    }
}

fn from_wire(state: i32) -> Option<SessionState> {
    match types::SessionState::try_from(state).ok()? {
        types::SessionState::Unspecified => None,
        types::SessionState::Stopped => Some(SessionState::Stopped),
        types::SessionState::Starting => Some(SessionState::Starting),
        types::SessionState::Active => Some(SessionState::Active),
        types::SessionState::Dozing => Some(SessionState::Dozing),
        types::SessionState::Frozen => Some(SessionState::Frozen),
        types::SessionState::Stopping => Some(SessionState::Stopping),
        types::SessionState::Stalled => Some(SessionState::Stalled),
    }
}

/// What the service tells a client about itself with the settings, which no client changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceFacts {
    /// The version of DSA the service runs.
    pub version: String,
    /// The folder the service writes its log to, if it keeps one.
    pub log_dir: Option<String>,
    /// Whether this installation can update DSA itself.
    pub program_updates_available: bool,
    /// Whether this installation follows a release channel: it updates DSA itself, or the
    /// package repository entries its package registered follow the channel.
    pub update_channel_available: bool,
    /// Whether this installation can download new Android images.
    pub image_updates_available: bool,
    /// The version of the Android image the next start boots, if the service knows it.
    pub android_version: Option<String>,
}

/// Says which Android image the next start boots. An image update changes it while the
/// service runs, so the service asks each time a client reads the settings.
pub type AndroidVersionSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Says whether the computer's authorization service, at its default settings, keeps no record
/// of which administrator approved a root request (polkit after 126 on Linux). The platform
/// keeps the answer up to date from the system's own events; this only reads it.
pub type ApproverRecordSource = Arc<dyn Fn() -> bool + Send + Sync>;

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
    /// record on (`ui_text::root_approval::approver_unrecorded_notice`). Only a Linux service
    /// sets it.
    pub root_approver_unrecorded: bool,
    /// The root certificates added to the computer that the caller's Android is given while
    /// `settings.host_certificates` is on. Empty from a service that does not report them.
    pub imported_certificates: Vec<crate::host_certificates::ImportedCertificate>,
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

/// How a user's Android reaches the network.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkStatus {
    /// `nat`, `advanced` or `off`.
    pub mode: String,
    /// The guest's addresses, IPv4 and IPv6.
    pub addresses: Vec<String>,
    pub dns_servers: Vec<String>,
    pub gateway: String,
    /// Why the network is not what the settings ask for, if it is not.
    pub problem: Option<String>,
    /// Who answers the guest's DNS queries: [`NetworkStatus::DNS_HOST`],
    /// [`NetworkStatus::DNS_NETWORK`], or empty when nobody can say yet.
    pub dns_resolver: String,
}

impl NetworkStatus {
    /// Behind the NAT network the service makes for the VM.
    pub const NAT: &'static str = "nat";
    /// On the host's LAN as a device of its own.
    pub const ADVANCED: &'static str = "advanced";
    /// No network, because Android is not running.
    pub const OFF: &'static str = "off";
    /// The host's resolver answers the guest's names, so the host's hosts file, VPN and DNS
    /// filters apply to Android's apps.
    pub const DNS_HOST: &'static str = "host";
    /// The host's resolver does not answer, so Android asks `dns_servers` itself.
    pub const DNS_NETWORK: &'static str = "network";

    pub fn off() -> NetworkStatus {
        NetworkStatus {
            mode: NetworkStatus::OFF.into(),
            ..NetworkStatus::default()
        }
    }

    fn to_wire(&self) -> types::NetworkStatus {
        types::NetworkStatus {
            mode: self.mode.clone(),
            addresses: self.addresses.clone(),
            dns_servers: self.dns_servers.clone(),
            gateway: self.gateway.clone(),
            problem: self.problem.clone().unwrap_or_default(),
            dns_resolver: self.dns_resolver.clone(),
        }
    }

    fn from_wire(status: types::NetworkStatus) -> NetworkStatus {
        NetworkStatus {
            mode: status.mode,
            addresses: status.addresses,
            dns_servers: status.dns_servers,
            gateway: status.gateway,
            problem: Some(status.problem).filter(|p| !p.is_empty()),
            dns_resolver: status.dns_resolver,
        }
    }
}

/// Says how a user's Android reaches the network now, given the user's settings: `None` while
/// it has no network (it is not running). The platform asks its network service.
pub type NetworkSource = Arc<dyn Fn(&str, &Settings) -> Option<NetworkStatus> + Send + Sync>;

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
    fn to_wire(&self) -> types::ArmTranslation {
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

    fn from_wire(status: types::ArmTranslation) -> ArmTranslationStatus {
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

/// Where Google Play stands for a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GappsStatus {
    /// The build the user installed, if any.
    pub package: Option<GappsPackage>,
    /// What the user's running Android says; `None` when it is not running.
    pub guest: Option<GuestGapps>,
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
    fn to_wire(&self) -> types::Gapps {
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
        }
    }

    fn from_wire(status: types::Gapps) -> GappsStatus {
        GappsStatus {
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

/// How often the service looks for a user's Android that has just reached its desktop, for the
/// add-ons' upkeep of that boot.
const ADDON_UPKEEP_POLL: Duration = Duration::from_secs(2);
/// How many times one boot's upkeep is tried while the guest has not said where its add-ons
/// stand, before that boot goes without it.
const ADDON_UPKEEP_TRIES: u32 = 30;

/// Deletes the Google apps image a DSA from before the add-on disk left on `user`'s Android
/// disk, `android`, which is of no more use.
fn remove_gapps_left_on_data(user: &str, android: &dyn UserAndroid) {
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
/// own ([`HostApiService::start_gapps_rebuild`]). Nothing is kept once an image is made, so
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
    if package.outdated() || !package.services_update_needed() {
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
        let Some((source, retry)) = service
            .upgrade()
            .and_then(|service| Some((service.gapps.clone()?, service.gapps_retry)))
        else {
            return GappsRebuildEnd::Left;
        };
        // This logs what it downloads, and that it is deleted once the image is made.
        let downloaded = source.download_again(user, &target, &mut |_| {});
        let Some(running) = service.upgrade() else {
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
                running
                    .gapps_rebuild_failed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(user.to_string(), GappsRebuildFailed::Retrying);
                running.gapps_rebuild_told.ring();
                drop(running);
                if !wait_to_retry_gapps(service, user, package, retry) {
                    return GappsRebuildEnd::Left;
                }
                continue;
            }
        };
        let Some((store, _)) = &running.settings else {
            return GappsRebuildEnd::Left;
        };
        let _change = running
            .addon_change
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
        let disk = match running.addon_disk(user) {
            Ok(disk) => disk,
            Err(why) => {
                eprintln!("gapps: {user}'s Google apps image cannot be made again now: {why}");
                return GappsRebuildEnd::Refused;
            }
        };
        if !running.rebuild_gapps(user, &**store, &source, &disk, downloaded) {
            return GappsRebuildEnd::Refused;
        }
        // A copy an older DSA left on the Android disk is of no more use.
        if let Ok(android) = running.androids.android(user) {
            if android.gapps().is_some_and(|guest| guest.left_on_data) {
                remove_gapps_left_on_data(user, &*android);
            }
        }
        return GappsRebuildEnd::Made;
    }
}

/// Waits `wait` before the next try at downloading the builds for `user`'s image, looking now and
/// then whether there is still something to try for. `false` when there is not: the service is
/// gone, or the user installed or removed Google Play meanwhile, so their record is no longer
/// `package`.
fn wait_to_retry_gapps(
    service: &std::sync::Weak<HostApiService>,
    user: &str,
    package: &GappsPackage,
    wait: Duration,
) -> bool {
    let until = Instant::now() + wait;
    loop {
        let Some(running) = service.upgrade() else {
            return false;
        };
        let same = running.settings.as_ref().is_some_and(|(store, _)| {
            store
                .gapps(user)
                .is_ok_and(|now| now.as_ref() == Some(package))
        });
        drop(running);
        if !same {
            return false;
        }
        let now = Instant::now();
        if now >= until {
            return true;
        }
        thread::sleep((until - now).min(Duration::from_secs(5)));
    }
}

/// Runs each boot's upkeep of the add-ons ([`HostApiService::addon_upkeep`]) once that boot
/// reaches its desktop, until `stop` is set or the service is gone. A user's boot counts as new
/// again once their Android leaves the running states.
fn addon_upkeep_loop(service: std::sync::Weak<HostApiService>, stop: Stop) {
    let mut done: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut tries: HashMap<String, u32> = HashMap::new();
    while !stop.is_stopped() {
        let Some(running) = service.upgrade() else {
            return;
        };
        let users = running.androids.running();
        let up = |user: &str| {
            users.iter().any(|(u, state)| {
                u == user
                    && matches!(
                        state,
                        SessionState::Active | SessionState::Dozing | SessionState::Frozen
                    )
            })
        };
        done.retain(|user| up(user));
        tries.retain(|user, _| up(user));
        for (user, state) in &users {
            if *state != SessionState::Active || done.contains(user) {
                continue;
            }
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                running.addon_upkeep(user)
            }));
            let tried = tries.entry(user.clone()).or_insert(0);
            *tried += 1;
            if caught.unwrap_or(true) || *tried >= ADDON_UPKEEP_TRIES {
                done.insert(user.clone());
            }
        }
        drop(running);
        if stop.wait_timeout(ADDON_UPKEEP_POLL) {
            return;
        }
    }
}

fn gapps_progress_to_wire(progress: gapps::Progress) -> types::GappsProgress {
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

fn gapps_progress_from_wire(progress: &types::GappsProgress) -> Option<gapps::Progress> {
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

fn widevine_package_to_wire(package: &WidevinePackage) -> types::WidevinePackage {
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

fn widevine_package_from_wire(package: types::WidevinePackage) -> WidevinePackage {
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

fn widevine_to_wire(status: &WidevineStatus) -> types::Widevine {
    types::Widevine {
        package: status.package.as_ref().map(widevine_package_to_wire),
        on_disk: status.on_disk,
        running: status.running,
        active: status.active,
        restart_needed: status.restart_needed,
    }
}

fn widevine_from_wire(status: types::Widevine) -> WidevineStatus {
    WidevineStatus {
        package: status.package.map(widevine_package_from_wire),
        on_disk: status.on_disk,
        running: status.running,
        active: status.active,
        restart_needed: status.restart_needed,
    }
}

fn package_to_wire(package: &Package) -> types::ArmTranslationPackage {
    types::ArmTranslationPackage {
        name: package.name.clone(),
        version: package.version.clone(),
        library: package.library.clone(),
        abis: package.abis.clone(),
        license: package.license.clone(),
    }
}

fn package_from_wire(package: types::ArmTranslationPackage) -> Package {
    Package {
        name: package.name,
        version: package.version,
        library: package.library,
        abis: package.abis,
        license: package.license,
    }
}
/// How long the service waits for the fresh memory report it asks Android for.
const MEMORY_WAIT: Duration = Duration::from_secs(3);

/// The service end of the local API.
pub struct HostApiService {
    androids: Arc<dyn UserAndroids>,
    program: Option<Arc<dyn UpdateProgram>>,
    settings: Option<(Arc<dyn SettingsStore>, ServiceFacts)>,
    /// The organization's policy the settings follow, for the settings it decides.
    org_policy: Option<Arc<crate::org_policy::OrganizationPolicy>>,
    android_version: Option<AndroidVersionSource>,
    /// Says whether the computer's authorization service keeps no record of the approving
    /// administrator at its default settings; reported with the settings.
    root_approver_unrecorded: Option<ApproverRecordSource>,
    /// Reports each user's network with the settings.
    network: Option<NetworkSource>,
    hello: types::Hello,
    handshake_timeout: Duration,
    /// Logs when each resize was handed to Android, and how long that took.
    resize_trace: Mutex<ResizeTrace>,
    /// Measures the host processes of each user's Android for `dsa memory`.
    host_memory: Option<Arc<dyn HostMemory>>,
    /// How long `dsa memory` waits for the fresh report it asks Android for.
    memory_wait: Duration,
    /// Where each user's widget windows are.
    placements: Arc<dyn WidgetPlacements>,
    /// The host's logs that go in a user's diagnostics, by user.
    host_logs: Option<HostLogs>,
    /// Where each user's device identity is kept, and what the image's build says.
    identities: Option<(Arc<dyn DeviceIdentityStore>, ImageBuildSource)>,
    /// Reads what the computer says it is, for the identity's defaults; without it they are
    /// DSA's own.
    computer: Option<ComputerSource>,
    /// What puts a fresh data disk in place of a user's, for a data reset.
    data_reset: Option<Arc<dyn UserDataReset>>,
    /// How long a data reset waits for the user's Android to stop.
    data_reset_wait: Duration,
    /// Which Android version runs, and choosing another.
    versions: Option<Arc<dyn crate::update::versions::AndroidVersions>>,
    /// Where Google Play is downloaded from, and where it is made ready.
    gapps: Option<Arc<gapps::Source>>,
    /// Where each user's add-on disk is.
    addon_disks: Option<AddonDiskSource>,
    /// Held while one change to a user's add-ons is made (an install, a removal, or what a boot
    /// needs done for them), so a boot's upkeep never takes an image another change just put on
    /// the add-on disk for one it must remove.
    addon_change: Mutex<()>,
    /// The VM of each user's Android that was running when their Google apps image was last
    /// replaced (an install, or a boot's upkeep making it again), so the status says that VM must
    /// start again before the new image applies, even when it has Google's apps laid over
    /// already.
    gapps_replaced: Mutex<HashMap<String, String>>,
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
    /// ([`start_gapps_rebuild`](Self::start_gapps_rebuild)), so a later boot does not start a
    /// second one.
    gapps_rebuilding: Mutex<std::collections::HashSet<String>>,
    /// Rung once a try at making a user's Google apps image again is recorded (a download
    /// that failed) and once the thread making it ends, for whoever asked
    /// ([`ring_on_gapps_rebuild`](Self::ring_on_gapps_rebuild)); nobody does in a real run.
    gapps_rebuild_told: crate::queue::Bells,
    /// The default ARM translation package of the image each user's Android starts from.
    default_arm_translation: Option<DefaultArmTranslationSource>,
    /// What each user's window manager last said about the host's touch gestures, by user.
    touch_gestures: Mutex<HashMap<String, TouchGesturesState>>,
    /// What each user's window manager last said its graphics renderer runs on, by user.
    graphics: Mutex<HashMap<String, GraphicsState>>,
    /// The controllers each user's window manager sees, for the Games page.
    gamepad_hub: crate::gamepads::GamepadHub,
    /// The connections that watch each user's key maps.
    key_map_watchers: games::Watchers,
    /// The presses of `dsa key` that wait for the window manager's answer, and whether a
    /// window manager of each user watches the tasks.
    key_presses: games::KeyPresses,
    /// The connections that watch each user's controllers for the Games page.
    gamepad_watchers: games::Watchers,
    /// Each save of settings, which the watches of the status pass on.
    settings_saves: Arc<SettingsSaves>,
}

/// The saves of settings through this service, for the watches of the status: how many there
/// have been, and the bells of the watches waiting for the next. Every save rings every watch,
/// since the machine's settings belong to every user; a watch only says that settings were
/// saved, and its client reads its own again.
#[derive(Default)]
struct SettingsSaves {
    count: std::sync::atomic::AtomicU64,
    bells: crate::queue::Bells,
}

impl SettingsSaves {
    fn saved(&self) {
        self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.bells.ring();
    }

    fn count(&self) -> u64 {
        self.count.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Says what the build of the image a user's Android starts from is, by user.
pub type ImageBuildSource = Arc<dyn Fn(&str) -> Option<ImageBuild> + Send + Sync>;

/// Says where a user's add-on disk is, by user, or why they have none.
pub type AddonDiskSource = Arc<dyn Fn(&str) -> Result<AddonDisk, String> + Send + Sync>;

/// Says which default ARM translation package the image a user's Android starts from carries,
/// by user: `None` for an image that has none, as every arm64 image.
pub type DefaultArmTranslationSource = Arc<dyn Fn(&str) -> Option<Package> + Send + Sync>;

/// Names the host's log files that go in a user's diagnostics archive: the service's own and
/// those of the processes in that user's session, never another user's.
pub type HostLogs = Arc<dyn Fn(&str) -> Vec<HostFile> + Send + Sync>;

impl HostApiService {
    pub fn new(androids: Arc<dyn UserAndroids>, build: &str) -> HostApiService {
        HostApiService {
            androids,
            program: None,
            settings: None,
            org_policy: None,
            android_version: None,
            root_approver_unrecorded: None,
            network: None,
            hello: local_hello(Role::Service, build),
            handshake_timeout: Duration::from_secs(5),
            resize_trace: Mutex::new(ResizeTrace::new(
                detail_requested(std::env::var(DETAIL_ENV).ok().as_deref(), false),
                Instant::now(),
            )),
            host_memory: None,
            memory_wait: MEMORY_WAIT,
            placements: Arc::new(MemoryWidgetPlacements::default()),
            host_logs: None,
            identities: None,
            computer: None,
            data_reset: None,
            data_reset_wait: RESET_STOP_WAIT,
            versions: None,
            gapps: None,
            addon_disks: None,
            addon_change: Mutex::new(()),
            gapps_replaced: Mutex::new(HashMap::new()),
            gapps_rebuild_failed: Mutex::new(HashMap::new()),
            gapps_retry: GAPPS_RETRY,
            gapps_rebuilding: Mutex::new(std::collections::HashSet::new()),
            gapps_rebuild_told: Default::default(),
            default_arm_translation: None,
            touch_gestures: Mutex::new(HashMap::new()),
            graphics: Mutex::new(HashMap::new()),
            gamepad_hub: crate::gamepads::GamepadHub::default(),
            key_map_watchers: games::Watchers::default(),
            key_presses: games::KeyPresses::default(),
            gamepad_watchers: games::Watchers::default(),
            settings_saves: Arc::new(SettingsSaves::default()),
        }
    }

    /// Reports the default ARM translation package of the image each user's Android starts
    /// from, as `source` gives it, which their Android uses while they have installed none.
    pub fn with_default_arm_translation(
        mut self,
        source: DefaultArmTranslationSource,
    ) -> HostApiService {
        self.default_arm_translation = Some(source);
        self
    }

    /// Installs Google Play for users who ask, downloading it through `source`.
    pub fn with_gapps(mut self, source: gapps::Source) -> HostApiService {
        self.gapps = Some(Arc::new(source));
        self
    }

    /// Waits `wait`, not [`GAPPS_RETRY`], before downloading again the builds a user's Google
    /// apps image is made again from, when they could not be downloaded.
    pub fn with_gapps_retry(mut self, wait: Duration) -> HostApiService {
        self.gapps_retry = wait;
        self
    }

    /// Rings `bell` once a try at making a user's Google apps image again could not download
    /// the builds and says so, and once the thread making it ends, with the image, the record
    /// and the downloads as it left them. What waits for that sleeps until then.
    pub fn ring_on_gapps_rebuild(&self, bell: &crate::queue::Bell) {
        self.gapps_rebuild_told.add(bell.clone());
    }

    /// Keeps each user's add-ons (the Google apps, an ARM translation package) on the add-on
    /// disk `source` names, which the platform attaches to their VM read only.
    pub fn with_addon_disks(mut self, source: AddonDiskSource) -> HostApiService {
        self.addon_disks = Some(source);
        self
    }

    /// Lets users see the Android version and choose another through `versions`.
    pub fn with_android_versions(
        mut self,
        versions: Arc<dyn crate::update::versions::AndroidVersions>,
    ) -> HostApiService {
        self.versions = Some(versions);
        self
    }

    /// Resets a user's Android data with `reset`, which puts a fresh data disk in place of
    /// theirs once their Android has stopped.
    pub fn with_data_reset(mut self, reset: Arc<dyn UserDataReset>) -> HostApiService {
        self.data_reset = Some(reset);
        self
    }

    /// Waits at most `wait` for a user's Android to stop before a data reset gives up.
    pub fn with_data_reset_wait(mut self, wait: Duration) -> HostApiService {
        self.data_reset_wait = wait;
        self
    }

    /// Keeps each user's device identity in `store`; `build` says what the image's own build
    /// is, for the values the user did not choose.
    pub fn with_device_identities(
        mut self,
        store: Arc<dyn DeviceIdentityStore>,
        build: ImageBuildSource,
    ) -> HostApiService {
        self.identities = Some((store, build));
        self
    }

    /// Takes the defaults of the device identity from what `computer` reads: the computer's
    /// manufacturer, brand, model, model name, name and chip.
    pub fn with_computer_identity(mut self, computer: ComputerSource) -> HostApiService {
        self.computer = Some(computer);
        self
    }

    /// Puts the host log files `host_logs` names for a user in that user's diagnostics.
    pub fn with_host_logs(mut self, host_logs: HostLogs) -> HostApiService {
        self.host_logs = Some(host_logs);
        self
    }

    /// Keeps where each user's widget windows are in `placements`, which outlives the
    /// service; without it they are kept in memory.
    pub fn with_widget_placements(
        mut self,
        placements: Arc<dyn WidgetPlacements>,
    ) -> HostApiService {
        self.placements = placements;
        self
    }

    /// Measures the host processes of each user's Android with `host_memory`, for
    /// `dsa memory`.
    pub fn with_host_memory(mut self, host_memory: Arc<dyn HostMemory>) -> HostApiService {
        self.host_memory = Some(host_memory);
        self
    }

    /// Waits at most `wait` for the fresh memory report `dsa memory` asks Android for.
    pub fn with_memory_wait(mut self, wait: Duration) -> HostApiService {
        self.memory_wait = wait;
        self
    }

    /// Turns on the per-stage resize trace lines, as when the file that asks for them is
    /// present.
    pub fn with_resize_trace_detail(self, detailed: bool) -> HostApiService {
        if detailed {
            *self.resize_trace.lock().unwrap_or_else(|e| e.into_inner()) =
                ResizeTrace::new(true, Instant::now());
        }
        self
    }

    /// The service that answers `dsa update` with `program`.
    pub fn with_program_updates(mut self, program: Arc<dyn UpdateProgram>) -> HostApiService {
        self.program = Some(program);
        self
    }

    /// The service that keeps the settings in `store` and reports `facts` with them.
    pub fn with_settings(
        mut self,
        store: Arc<dyn SettingsStore>,
        facts: ServiceFacts,
    ) -> HostApiService {
        // The resize trace setting turns on the service's per-stage lines too.
        let detailed = store.machine().resize_trace;
        self.settings = Some((store, facts));
        self.with_resize_trace_detail(detailed)
    }

    /// Reports the Android image version `source` gives with the settings, in place of the
    /// one in the facts.
    pub fn with_android_version(mut self, source: AndroidVersionSource) -> HostApiService {
        self.android_version = Some(source);
        self
    }

    /// Follows the organization's `policy`: the settings report the settings it decides as
    /// managed, the service refuses to change them, and each change of the policy reaches every
    /// running Android at once (the install policy, root elevation and developer mode), without
    /// a restart. The settings store given to [`Self::with_settings`] must be a
    /// [`crate::org_policy::ManagedSettings`] over the same policy, so what it decides wins
    /// everywhere the settings are read.
    pub fn with_organization_policy(
        mut self,
        policy: Arc<crate::org_policy::OrganizationPolicy>,
    ) -> HostApiService {
        if let Some((store, _)) = &self.settings {
            let store = Arc::clone(store);
            let androids = Arc::clone(&self.androids);
            let saves = Arc::clone(&self.settings_saves);
            policy.on_change(Box::new(move |_, _| {
                for (user, android) in androids.existing() {
                    apply_managed(android.as_ref(), store.as_ref(), &user);
                }
                // What the settings report changed, so every watch of the status says so and
                // the settings apps show the new locks without asking on a timer.
                saves.saved();
            }));
        }
        self.org_policy = Some(policy);
        self
    }

    /// The organization's policy as it stands; none when the service follows none.
    fn org_policy_now(&self) -> crate::org_policy::OrgPolicy {
        self.org_policy
            .as_ref()
            .map(|policy| policy.current())
            .unwrap_or_default()
    }

    /// The install policy, the settings the organization manages and the locks, into `wire`.
    fn install_policy_now(&self, store: &dyn SettingsStore, wire: &mut types::Settings) {
        let policy = store.install_policy().unwrap_or_else(|why| {
            eprintln!("local API: {why}");
            Default::default()
        });
        wire.install_policy = policy.mode.code().to_string();
        wire.install_allowlist = policy.allowlist_text();
        wire.managed = self
            .org_policy_now()
            .managed()
            .into_iter()
            .map(str::to_string)
            .collect();
        let locks = store.locks();
        wire.alternative_stores_allowed = locks.alternative_stores_allowed();
        wire.google_play_allowed = locks.google_play_allowed();
    }

    /// Reports with the settings whether the computer's authorization service keeps no
    /// record of the approving administrator, as `source` says.
    pub fn with_approver_record(mut self, source: ApproverRecordSource) -> HostApiService {
        self.root_approver_unrecorded = Some(source);
        self
    }

    /// Whether the approving administrator goes unrecorded, as the platform last found it.
    fn approver_unrecorded_now(&self) -> bool {
        self.root_approver_unrecorded
            .as_ref()
            .is_some_and(|source| source())
    }

    /// Reports each user's network, as `source` gives it, with the settings.
    pub fn with_network(mut self, source: NetworkSource) -> HostApiService {
        self.network = Some(source);
        self
    }

    /// The facts as they stand now.
    fn facts_now(&self, facts: &ServiceFacts) -> ServiceFacts {
        let mut facts = facts.clone();
        if let Some(source) = &self.android_version {
            facts.android_version = source().filter(|version| !version.is_empty());
        }
        facts
    }

    /// Accepts connections until `stop` is set, serving each on its own thread. The accept
    /// waits with no time limit and the stop ends it at once; so does a listener that reports
    /// itself closed, and either ends with `Ok`.
    ///
    /// Any other failed accept is the listener's own (a client that left or could not be
    /// identified never reaches here): it could not take the next connection at all, most
    /// likely because the process ran out of handles or descriptors. The connection that came
    /// waits in the listener, so trying again at once fails again. The loop instead sleeps
    /// until one of the connections it serves ends and gives back what it held, then tries
    /// again ([`crate::accept_wait`]). With none open, nothing it serves can give anything
    /// back: it returns the error, and the service ends with that failure.
    pub fn serve(
        self: Arc<Self>,
        mut listener: Box<dyn LocalListener>,
        stop: Stop,
    ) -> Result<(), TransportError> {
        // Nothing uses the Google Play folders yet: what a stopped run left there goes, and so do
        // the packages a DSA from before kept.
        if let Some(source) = &self.gapps {
            source.remove_leftovers();
        }
        if (self.gapps.is_some() || self.addon_disks.is_some()) && self.settings.is_some() {
            let (service, stop) = (Arc::downgrade(&self), stop.clone());
            if let Err(error) = thread::Builder::new()
                .name("dsa-addon-upkeep".into())
                .spawn(move || addon_upkeep_loop(service, stop))
            {
                eprintln!("add-ons: cannot look after the add-ons of each boot: {error}");
            }
        }
        let _closing = stop.close_on_stop(listener.closer());
        let held = crate::accept_wait::Held::new();
        let _waking = stop.close_on_stop(held.closer());
        while !stop.is_stopped() {
            let mark = held.mark();
            match listener.accept(None) {
                Ok((connection, peer)) => {
                    let service = Arc::clone(&self);
                    // Counted until the connection is dropped, for a listener that fails
                    // until one ends.
                    let hold = held.hold();
                    // The stop ends the connection's waits too, so a stream it carries ends at
                    // once rather than with its client.
                    let closing = connection
                        .closer()
                        .ok()
                        .map(|closer| stop.close_on_stop(closer));
                    let spawned =
                        thread::Builder::new()
                            .name("dsa-host-api".into())
                            .spawn(move || {
                                let _hold = hold;
                                let _closing = closing;
                                let _ =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        service.serve_connection(connection, peer);
                                    }));
                            });
                    if let Err(error) = spawned {
                        eprintln!("local API: could not start a connection thread: {error}");
                    }
                }
                Err(_) if stop.is_stopped() => break,
                Err(TransportError::Closed) => {
                    eprintln!(
                        "local API: the listener has ended, so no connection is taken any more"
                    );
                    break;
                }
                Err(error) => {
                    use crate::accept_wait::Release;
                    eprintln!("local API: accepting a connection failed: {error}");
                    match held.wait_for_release(mark) {
                        Release::Released => {}
                        Release::Ended => break,
                        Release::NothingHeld => {
                            eprintln!(
                                "local API: no connection is open whose end could give back what \
                                 the listener lacks, so the service stops with the failure"
                            );
                            return Err(error);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Serves one client until it disconnects or breaks the protocol.
    pub fn serve_connection(&self, mut connection: Box<dyn Connection>, peer: Peer) {
        let client = match service_accept(&mut *connection, &self.hello, self.handshake_timeout) {
            Ok(hello) => hello.build,
            Err(error) => {
                eprintln!("local API: refused a client of {}: {error}", peer.user);
                return;
            }
        };
        loop {
            let frame = match connection.recv(None) {
                Ok(frame) => frame,
                Err(_) => return,
            };
            let request = match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::Request(request)),
                }) => request,
                Ok(_) => {
                    eprintln!(
                        "local API: a client of {} sent something other than a request; \
                         closing its connection",
                        peer.user
                    );
                    connection.close();
                    return;
                }
                Err(error) => {
                    eprintln!(
                        "local API: a client of {} sent an unreadable frame ({error}); \
                         closing its connection",
                        peer.user
                    );
                    connection.close();
                    return;
                }
            };
            if let Some(request::Body::WatchTasks(watch)) = &request.body {
                let window_manager = watch.window_manager;
                return self.watch_tasks(connection, &peer, request.id, window_manager);
            }
            if let Some(request::Body::WatchLog(watch)) = &request.body {
                let android = self.androids.android(&peer.user);
                return crate::guest_log_api::serve_watch_log(
                    connection, &peer, android, request.id, watch,
                );
            }
            if let Some(request::Body::CollectDiagnostics(_)) = request.body {
                let android = self.androids.android(&peer.user);
                // Taken first, so the memory files and the guest's part are one moment's.
                let memory = android
                    .as_ref()
                    .ok()
                    .map(|android| self.memory_of(&peer.user, &**android));
                let host_files = self
                    .host_logs
                    .as_ref()
                    .map(|files| files(&peer.user))
                    .unwrap_or_default();
                return crate::guest_log_api::serve_collect_diagnostics(
                    connection,
                    android,
                    request.id,
                    &host_files,
                    &self.hello.build,
                    memory,
                );
            }
            if let Some(request::Body::PressKeys(press)) = &request.body {
                return self.serve_press_keys(connection, &peer, request.id, press.clone());
            }
            if let Some(request::Body::StreamInput(_)) = request.body {
                return self.stream_input(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchClipboard(_)) = request.body {
                return self.watch_clipboard(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchGamepads(_)) = request.body {
                return self.watch_gamepads(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchKeyMaps(_)) = request.body {
                return self.watch_key_maps(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchGamepadList(_)) = request.body {
                return self.watch_gamepad_list(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchNotifications(_)) = request.body {
                return self.watch_notifications(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchStatus(_)) = request.body {
                return self.watch_status(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchMemory(_)) = request.body {
                return self.watch_memory(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchPrintJobs(_)) = request.body {
                return self.watch_print_jobs(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchPasskeys(_)) = request.body {
                return self.watch_passkeys(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchLocation(_)) = request.body {
                return self.watch_location(connection, &peer, request.id);
            }
            if let Some(request::Body::ServeLanguageServices(_)) = request.body {
                return self.serve_language(connection, &peer, request.id);
            }
            if let Some(request::Body::ServeBluetooth(_)) = request.body {
                return self.serve_bluetooth(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchGeocoding(_)) = request.body {
                return self.watch_geocoding(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchShares(_)) = request.body {
                return self.watch_shares(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchWidgets(_)) = request.body {
                return self.watch_widgets(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchBackgroundApps(_)) = request.body {
                return self.watch_background(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchAppAudio(_)) = request.body {
                return self.watch_app_audio(connection, &peer, request.id);
            }
            if let Some(request::Body::InstallApk(install)) = &request.body {
                return self.install_apk(connection, &peer, request.id, install.clone());
            }
            if let Some(request::Body::InstallArmTranslation(install)) = &request.body {
                return self.install_arm_translation(
                    connection,
                    &peer,
                    request.id,
                    install.clone(),
                );
            }
            if let Some(request::Body::InstallGapps(_)) = &request.body {
                return self.install_gapps(connection, &peer, request.id);
            }
            if let Some(request::Body::InstallWidevine(install)) = &request.body {
                return self.install_widevine(connection, &peer, request.id, install.clone());
            }
            if let Some(request::Body::WatchLinks(_)) = request.body {
                return self.watch_links(connection, &peer, request.id);
            }
            if let Some(request::Body::WatchAccessibility(watch)) = &request.body {
                let target = AccessibilityTarget::of(watch.task_id, watch.widget_id);
                return self.watch_accessibility(connection, &peer, request.id, target);
            }
            if let Some(request::Body::OpenFile(open)) = &request.body {
                return self.open_file(connection, &peer, request.id, open.clone());
            }
            let response = self.answer(&peer, &client, request);
            if send(&mut *connection, Body::Response(response)).is_err() {
                return;
            }
        }
    }

    /// Answers a WatchTasks request with the tasks there are now, then sends every change
    /// until the client goes away.
    fn watch_tasks(
        &self,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        window_manager: bool,
    ) {
        let watch = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_tasks() {
                Some(watch) => Ok((watch, android)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android does not report its tasks".into(),
                )),
            },
        };
        let (watch, android) = match watch {
            Ok(watch) => watch,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        // The list of tasks carries no pointer capture: a task that holds one is told right
        // after it, as the event that says so, before any change.
        let captures: Vec<TaskEvent> = watch
            .current
            .iter()
            .filter(|event| matches!(event, TaskEvent::PointerCapture { .. }))
            .cloned()
            .collect();
        // The window manager answers the keys of `dsa key`; while none watches, a press is
        // refused at once. It counts from before its answer, so a press made once it has the
        // answer finds it.
        if window_manager {
            self.key_presses.join(&peer.user);
            // The Android that keeps a window manager running hears that it is up, and below
            // that it went away, rather than asking about it on the clock.
            android.window_manager_watching(true);
        }
        let answer = Response {
            id,
            body: Some(response::Body::Tasks(tasks_to_wire(watch.current))),
        };
        let mut told = send(&mut *connection, Body::Response(answer)).is_ok();
        for capture in captures {
            told = told && send(&mut *connection, Body::TaskEvent(event_to_wire(capture))).is_ok();
        }
        if !told {
            if window_manager {
                self.key_presses.leave(&peer.user);
                android.window_manager_watching(false);
            }
            return;
        }
        let bell = Bell::new();
        watch.events.ring(&bell);
        let events = watch.events;
        carry_stream(
            connection,
            peer,
            "watches tasks",
            bell,
            |out| {
                pass_on(&events, |event| {
                    // Only a window manager shows windows to press keys in, or to open for
                    // an app that was opened.
                    if matches!(event, TaskEvent::WindowKeys(_) | TaskEvent::Launched { .. })
                        && !window_manager
                    {
                        return true;
                    }
                    out.send(Body::TaskEvent(event_to_wire(event)))
                })
            },
            |_, _| {
                eprintln!(
                    "local API: a client of {} sent a frame on a connection that watches tasks; \
                     closing its connection",
                    peer.user
                );
                false
            },
        );
        // A press that waits for this window manager's answer gets none now.
        if window_manager {
            self.key_presses.leave(&peer.user);
            android.window_manager_watching(false);
        }
    }

    /// Answers a StreamInput request, then passes every pointer, key and text event the client sends to
    /// its Android until the client goes away. Input to an Android that is not running is
    /// dropped: the window that sends it can do nothing better with it.
    /// Answers a WatchAccessibility request, then sends the task's tree and the answers to the
    /// client's actions as they come from the caller's Android, and passes each action the
    /// client sends to it, until the client goes away. Closing the connection ends the watch,
    /// so Android stops reading the task's tree once no client watches it. A client may also
    /// say whether a screen reader listens (AccessibilityListening); one that sends anything
    /// else is disconnected. A desktop widget's tree (`target` a widget) is watched the same
    /// way.
    fn watch_accessibility(
        &self,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        target: AccessibilityTarget,
    ) {
        let watch = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => {
                let watch = match target {
                    AccessibilityTarget::Task(task_id) => android.watch_accessibility(task_id),
                    AccessibilityTarget::Widget(widget_id) => {
                        android.watch_widget_accessibility(widget_id)
                    }
                };
                match watch {
                    Some(watch) => Ok((android, watch)),
                    None => Err(error(
                        ErrorCode::Unavailable,
                        "this Android does not export its accessibility tree".into(),
                    )),
                }
            }
        };
        let (android, mut watch) = match watch {
            Ok(watch) => watch,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        // Android's trees go to the client as they come, on the stream's sending thread, while
        // this one waits for the client's actions: a focus move then reaches the screen reader
        // with no wait at all.
        let user = peer.user.clone();
        let updates = std::mem::replace(&mut watch.updates, crate::queue::channel().1);
        let bell = Bell::new();
        updates.ring(&bell);
        let mut trace = FocusTrace::new();
        carry_stream(
            connection,
            peer,
            "watches an accessibility tree",
            bell,
            |out| {
                pass_on(&updates, |update| {
                    trace_focus(&mut trace, &update, target, &user);
                    out.send(client_body(update))
                })
            },
            |frame, out| {
                let action = match decode(&frame) {
                    Ok(Envelope {
                        body: Some(Body::AccessibilityAction(action)),
                    }) => ActionRequest::from_host_api(action),
                    Ok(Envelope {
                        body: Some(Body::AccessibilityListening(listening)),
                    }) => {
                        watch.set_listening(listening.listening);
                        return true;
                    }
                    _ => Err("something other than an action arrived".to_string()),
                };
                let action = match action {
                    Ok(action) => action,
                    Err(why) => {
                        eprintln!(
                            "local API: a client of {} broke the accessibility watch of \
                             {target} ({why}); closing its connection",
                            peer.user
                        );
                        return false;
                    }
                };
                let request_id = action.request_id;
                let sent = match target {
                    AccessibilityTarget::Task(task_id) => {
                        android.accessibility_action(task_id, &action)
                    }
                    AccessibilityTarget::Widget(widget_id) => {
                        android.widget_accessibility_action(widget_id, &action)
                    }
                };
                let Err(error) = sent else {
                    return true;
                };
                let why = match error {
                    TaskRequestError::NotRunning(why) | TaskRequestError::Failed(why) => why,
                };
                let result = ActionResult {
                    request_id,
                    outcome: Err(why),
                };
                // The answer goes through the same sender as the trees, so the two never write
                // to the connection at once.
                out.send(Body::AccessibilityActionResult(result.to_host_api()))
            },
        );
    }

    /// Answers a WatchLinks request, then sends each web link the caller's Android opens until
    /// the client goes away. A client that sends anything on this connection is disconnected.
    fn watch_links(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watch = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => android.watch_links().ok_or_else(|| {
                error(
                    ErrorCode::Unavailable,
                    "this Android does not send its links".into(),
                )
            }),
        };
        let links = match watch {
            Ok(links) => links,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        links.ring(&bell);
        carry_stream(
            connection,
            peer,
            "carries links",
            bell,
            |out| {
                pass_on(&links, |url| {
                    out.send(Body::OpenLink(types::OpenLink { url }))
                })
            },
            |_, _| {
                eprintln!(
                    "local API: a client of {} sent a frame on a connection that carries links; \
                     closing its connection",
                    peer.user
                );
                false
            },
        );
    }

    /// Answers an OpenFile request: refuses a file that is too large or badly named, else
    /// takes its content in FileChunk frames, sends it to the caller's Android and answers
    /// again with the outcome. The connection ends with the transfer.
    fn open_file(
        &self,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        open: types::OpenFile,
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
        let action = match types::FileAction::try_from(open.action) {
            Ok(types::FileAction::View) => FileAction::View,
            Ok(types::FileAction::Send) => FileAction::Send,
            _ => {
                answer(
                    &mut *connection,
                    error(
                        ErrorCode::FileRefused,
                        "the request says neither to open nor to share the file".into(),
                    ),
                );
                connection.close();
                return;
            }
        };
        let checked = files::check_name(&open.name).and_then(|()| files::check_size(open.size));
        let android = match (checked, self.androids.android(&peer.user)) {
            (Err(why), _) => {
                eprintln!("files: refused a file from {}: {why}", peer.user);
                answer(&mut *connection, error(ErrorCode::FileRefused, why));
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
        answer(&mut *connection, response::Body::Done(types::Done {}));
        let mut content = Vec::with_capacity(open.size as usize);
        while (content.len() as u64) < open.size {
            let refuse = |why: String| error(ErrorCode::FileRefused, why);
            let frame = match connection.recv(Some(FILE_CHUNK_WAIT)) {
                Ok(frame) => frame,
                Err(error) => {
                    eprintln!(
                        "files: the file from {} did not arrive whole ({error}); dropping it",
                        peer.user
                    );
                    answer(
                        &mut *connection,
                        refuse(format!("the file did not arrive whole: {error}")),
                    );
                    connection.close();
                    return;
                }
            };
            match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::FileChunk(chunk)),
                }) if content.len() as u64 + chunk.data.len() as u64 <= open.size => {
                    content.extend_from_slice(&chunk.data);
                }
                Ok(Envelope {
                    body: Some(Body::FileChunk(_)),
                }) => {
                    eprintln!(
                        "files: a client of {} sent more than the {} bytes it announced; \
                         dropping the file",
                        peer.user, open.size
                    );
                    answer(
                        &mut *connection,
                        refuse(format!(
                            "more than the {} bytes announced arrived",
                            open.size
                        )),
                    );
                    connection.close();
                    return;
                }
                Ok(_) | Err(_) => {
                    eprintln!(
                        "files: a client of {} sent something other than a piece of its file; \
                         dropping the file and closing its connection",
                        peer.user
                    );
                    answer(
                        &mut *connection,
                        refuse("something other than a piece of the file arrived".into()),
                    );
                    connection.close();
                    return;
                }
            }
        }
        let file = FileTransfer {
            name: open.name,
            content,
            action,
            package: open.package,
        };
        eprintln!(
            "files: {} asked to {} {} ({} bytes) in Android",
            peer.user,
            file.action,
            file.name,
            file.content.len()
        );
        let body = match android.open_file(&file) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => {
                eprintln!("files: {} was not opened in Android: {why}", file.name);
                error(ErrorCode::FileRefused, why)
            }
        };
        answer(&mut *connection, body);
        connection.close();
    }

    fn stream_input(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(error(ErrorCode::Unavailable, why)),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        // Said once per run of failures, not once per event.
        let mut failing = false;
        // What this stream has left down, which Android drops when the stream ends.
        let mut pointers = StreamPointers::default();
        while let Ok(frame) = connection.recv(None) {
            let event = match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::PointerEvent(event)),
                }) => PointerEvent::from_wire(&event)
                    .map(InputEvent::Pointer)
                    .map_err(|why| format!("dropped a pointer event: {why}")),
                Ok(Envelope {
                    body: Some(Body::KeyEvent(event)),
                }) => KeyEvent::from_wire(&event)
                    .map(InputEvent::Key)
                    .map_err(|why| format!("dropped a key event: {why}")),
                Ok(Envelope {
                    body: Some(Body::ImeComposition(composition)),
                }) => ImeEvent::from_wire_composition(&composition)
                    .map(InputEvent::Ime)
                    .map_err(|why| format!("dropped a composition: {why}")),
                Ok(Envelope {
                    body: Some(Body::ImeCommit(commit)),
                }) => ImeEvent::from_wire_commit(&commit)
                    .map(InputEvent::Ime)
                    .map_err(|why| format!("dropped committed text: {why}")),
                Ok(Envelope {
                    body: Some(Body::ImeDeleteSurrounding(delete)),
                }) => ImeEvent::from_wire_delete(&delete)
                    .map(InputEvent::Ime)
                    .map_err(|why| format!("dropped a deletion: {why}")),
                Ok(Envelope {
                    body: Some(Body::ImeSetSelection(selection)),
                }) => ImeEvent::from_wire_selection(&selection)
                    .map(InputEvent::Ime)
                    .map_err(|why| format!("dropped a selection: {why}")),
                Ok(Envelope {
                    body: Some(Body::ImeSetComposingRegion(region)),
                }) => ImeEvent::from_wire_composing_region(&region)
                    .map(InputEvent::Ime)
                    .map_err(|why| format!("dropped a composing region: {why}")),
                Ok(Envelope {
                    body: Some(Body::CapturedPointer(pointer)),
                }) => CaptureInput::from_wire_pointer(&pointer)
                    .map(InputEvent::Capture)
                    .map_err(|why| format!("dropped a captured mouse: {why}")),
                Ok(Envelope {
                    body: Some(Body::PointerCapture(capture)),
                }) => CaptureInput::from_wire_capture(&capture)
                    .map(InputEvent::Capture)
                    .map_err(|why| format!("dropped a pointer capture: {why}")),
                Ok(_) => {
                    eprintln!(
                        "local API: a client of {} sent something other than input on a \
                         connection that streams input; closing its connection",
                        peer.user
                    );
                    connection.close();
                    break;
                }
                Err(error) => {
                    eprintln!(
                        "local API: a client of {} sent an unreadable frame ({error}); \
                         closing its connection",
                        peer.user
                    );
                    connection.close();
                    break;
                }
            };
            match &event {
                Ok(InputEvent::Pointer(event)) => pointers.saw(event),
                Ok(InputEvent::Capture(event)) => pointers.saw_capture(event),
                _ => {}
            }
            let outcome = event.and_then(|event| match event {
                InputEvent::Pointer(event) => android
                    .pointer(&event)
                    .map_err(|why| format!("pointer input did not reach Android: {why}")),
                InputEvent::Key(event) => android
                    .key(&event)
                    .map_err(|why| format!("key input did not reach Android: {why}")),
                InputEvent::Ime(event) => android
                    .ime(&event)
                    .map_err(|why| format!("text input did not reach Android: {why}")),
                InputEvent::Capture(event) => android
                    .captured(&event)
                    .map_err(|why| format!("pointer capture input did not reach Android: {why}")),
            });
            match outcome {
                Ok(()) => failing = false,
                Err(why) => {
                    if !failing {
                        eprintln!("local API: {}: {why}", peer.user);
                    }
                    failing = true;
                }
            }
        }
        // The window that streamed this input is gone or lost its connection: a finger, a
        // mapped key's touch, a mouse press or a hover it left would otherwise stay in Android
        // and keep every later press of the same kind from starting.
        let ended = pointers.ended();
        if !ended.is_empty() {
            eprintln!(
                "local API: a client of {} stopped streaming input with {} pointer(s) down or \
                 hovering; Android drops them",
                peer.user,
                ended.len()
            );
        }
        for event in ended {
            if let Err(why) = android.pointer(&event) {
                eprintln!(
                    "local API: {}: could not tell Android to drop a pointer: {why}",
                    peer.user
                );
            }
        }
        // A window that held the pointer for an app's pointer capture can no longer let it go:
        // Android ends the capture, so the app is told and gives the mouse back.
        for release in pointers.ended_captures() {
            if let Err(why) = android.captured(&release) {
                eprintln!(
                    "local API: {}: could not tell Android to end a pointer capture: {why}",
                    peer.user
                );
            }
        }
    }

    /// Answers a WatchGamepads request, then passes the changes to the client's controllers to
    /// its Android, and the rumble its Android plays to the client, until the client goes
    /// away. The controllers it connected are disconnected then. What the client sends that is
    /// not a controller change closes the connection; a frame that cannot be read is dropped.
    fn watch_gamepads(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_gamepad_rumble() {
                Some(rumble) => Ok((android, rumble)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android takes no game controllers".into(),
                )),
            },
        };
        let (android, rumble) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        // The window manager hears the user's choices first, before it gives Android any
        // controller the user keeps away from it.
        let (hub_id, commands) = self.gamepad_hub.join(&peer.user);
        // The Games page hears that a window manager reads the controllers now.
        self.tell_gamepads(&peer.user);
        let choices = games::hub_frame(crate::gamepads::HubCommand::Choices(
            self.controllers_not_in_android(&peer.user),
        ));
        // The pads this window manager connected, which the rumble thread reads.
        let connected: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        if send(&mut *connection, choices).is_ok() {
            let bell = Bell::new();
            commands.ring(&bell);
            rumble.ring(&bell);
            carry_stream(
                connection,
                peer,
                "carries the controllers",
                bell,
                |out| {
                    // A hub that goes away ends nothing: the controllers' own stream goes on.
                    while let Ok(command) = commands.try_recv() {
                        if !out.send(games::hub_frame(command)) {
                            return false;
                        }
                    }
                    while let Ok(effect) = rumble.try_recv() {
                        let ours = connected
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .contains(&effect.pad_id);
                        if !ours {
                            continue;
                        }
                        let frame = Body::GamepadRumble(types::GamepadRumble {
                            pad_id: effect.pad_id,
                            strong: u32::from(effect.strong),
                            weak: u32::from(effect.weak),
                            duration_ms: effect.duration_ms,
                            key: String::new(),
                        });
                        if !out.send(frame) {
                            return false;
                        }
                    }
                    true
                },
                |frame, _| self.gamepad_frame(&frame, peer, &*android, &connected),
            );
        }
        self.gamepad_hub.leave(&peer.user, hub_id);
        self.tell_gamepads(&peer.user);
        // The controllers go with the window manager that read them.
        let connected = connected.into_inner().unwrap_or_else(|e| e.into_inner());
        for pad_id in connected {
            android.gamepad(GamepadEvent::Disconnected { pad_id });
        }
    }

    /// Takes one frame the window manager sent on the connection that carries the
    /// controllers. False when it closes the connection.
    fn gamepad_frame(
        &self,
        frame: &[u8],
        peer: &Peer,
        android: &dyn UserAndroid,
        connected: &Mutex<Vec<u32>>,
    ) -> bool {
        match decode(frame) {
            Ok(Envelope {
                body:
                    Some(Body::GamepadEvent(types::GamepadEvent {
                        event: Some(types::gamepad_event::Event::Inventory(inventory)),
                    })),
            }) => {
                let list = inventory
                    .controllers
                    .iter()
                    .take(crate::gamepads::MAX_PADS * 2)
                    .map(crate::gamepads::GamepadReport::from_wire)
                    .collect();
                self.gamepad_hub.report(&peer.user, list);
                self.tell_gamepads(&peer.user);
            }
            Ok(Envelope {
                body: Some(Body::GamepadEvent(event)),
            }) => {
                let Some(event) = gamepad_from_wire(event) else {
                    return true;
                };
                {
                    let mut connected = connected.lock().unwrap_or_else(|e| e.into_inner());
                    match &event {
                        GamepadEvent::Connected(info) if !connected.contains(&info.pad_id) => {
                            connected.push(info.pad_id)
                        }
                        GamepadEvent::Disconnected { pad_id } => {
                            connected.retain(|known| known != pad_id)
                        }
                        _ => {}
                    }
                }
                android.gamepad(event);
            }
            Ok(_) => {
                eprintln!(
                    "local API: a client of {} sent something other than a controller change on \
                     a connection that carries the controllers; closing its connection",
                    peer.user
                );
                return false;
            }
            Err(error) => {
                eprintln!(
                    "local API: a client of {} sent an unreadable frame on a connection that \
                     carries the controllers ({error}); dropping it",
                    peer.user
                );
            }
        }
        true
    }

    /// Answers a WatchClipboard request, then passes the text and the images the client copies
    /// to its Android, and those its Android copies to the client, until the client goes away.
    /// What the client sends that is neither closes the connection; a frame that cannot be read
    /// is dropped.
    fn watch_clipboard(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_clips() {
                Some(watch) => Ok((android, ClipWatch::Clips(watch))),
                None => match android.watch_clipboard() {
                    Some(watch) => Ok((android, ClipWatch::Text(watch))),
                    None => Err(error(
                        ErrorCode::Unavailable,
                        "this Android does not share its clipboard".into(),
                    )),
                },
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.ring(&bell);
        carry_stream(
            connection,
            peer,
            "carries the clipboard",
            bell,
            |out| loop {
                match watch.try_recv() {
                    Ok(clip) => {
                        let frame = match clip {
                            Clip::Text(text) => Body::ClipboardText(types::ClipboardText { text }),
                            Clip::Image(png) => {
                                Body::ClipboardImage(types::ClipboardImage { png: png.to_vec() })
                            }
                        };
                        if !out.send(frame) {
                            return false;
                        }
                    }
                    Err(TryRecvError::Empty) => return true,
                    Err(TryRecvError::Disconnected) => return false,
                }
            },
            |frame, _| {
                match decode(&frame) {
                    Ok(Envelope {
                        body: Some(Body::ClipboardText(clip)),
                    }) => android.host_clipboard(clip.text),
                    Ok(Envelope {
                        body: Some(Body::ClipboardImage(image)),
                    }) => android.host_clipboard_image(image.png),
                    Ok(_) => {
                        eprintln!(
                            "local API: a client of {} sent something other than a clip on a \
                             connection that carries the clipboard; closing its connection",
                            peer.user
                        );
                        return false;
                    }
                    Err(error) => {
                        eprintln!(
                            "local API: a client of {} sent an unreadable frame on a connection \
                             that carries the clipboard ({error}); dropping it",
                            peer.user
                        );
                    }
                }
                true
            },
        );
    }
}

/// What an Android copies, as text only or as text and images.
enum ClipWatch {
    Text(Receiver<String>),
    Clips(Receiver<Clip>),
}

impl ClipWatch {
    fn try_recv(&self) -> Result<Clip, TryRecvError> {
        match self {
            ClipWatch::Text(watch) => watch.try_recv().map(Clip::Text),
            ClipWatch::Clips(watch) => watch.try_recv(),
        }
    }

    fn ring(&self, bell: &Bell) {
        match self {
            ClipWatch::Text(watch) => watch.ring(bell),
            ClipWatch::Clips(watch) => watch.ring(bell),
        }
    }
}

impl HostApiService {
    /// Answers a WatchLocation request, then tells the client each time its Android starts or
    /// stops wanting the location, and passes the positions and statuses the client sends to
    /// its Android, until the client goes away. A position that is not on Earth is dropped,
    /// and so is a frame that cannot be read; anything else the client sends closes the
    /// connection.
    fn watch_location(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_location() {
                Some(watch) => Ok((android, watch)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android takes no location from the host".into(),
                )),
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.ring(&bell);
        carry_stream(
            connection,
            peer,
            "carries the location",
            bell,
            |out| {
                pass_on(&watch, |wanted| {
                    out.send(Body::LocationWanted(wanted.to_host_api()))
                })
            },
            |frame, _| {
                match decode(&frame) {
                    Ok(Envelope {
                        body: Some(Body::LocationFix(fix)),
                    }) => match Fix::from_host_api(&fix) {
                        Ok(fix) => android.host_location(LocationEvent::Fix(fix)),
                        Err(why) => eprintln!(
                            "local API: dropped a location from a client of {}: {why}",
                            peer.user
                        ),
                    },
                    Ok(Envelope {
                        body: Some(Body::LocationStatus(status)),
                    }) => match LocationEvent::from_host_api_status(&status) {
                        Ok(event) => android.host_location(event),
                        Err(why) => eprintln!(
                            "local API: dropped a location status from a client of {}: {why}",
                            peer.user
                        ),
                    },
                    Ok(_) => {
                        eprintln!(
                            "local API: a client of {} sent something other than a location on \
                             a connection that carries the location; closing its connection",
                            peer.user
                        );
                        return false;
                    }
                    Err(error) => {
                        eprintln!(
                            "local API: a client of {} sent an unreadable frame on a connection \
                             that carries the location ({error}); dropping it",
                            peer.user
                        );
                    }
                }
                true
            },
        );
    }

    /// Answers a ServeLanguageServices request, then passes the speech and spelling requests
    /// of the client's Android to it and its answers to the Android, until the client goes
    /// away. What it had not answered then fails in the Android. A frame that cannot be read is
    /// dropped; one that is no answer closes the connection.
    fn serve_language(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let served = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.serve_language() {
                Some(served) => Ok((android, served)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android takes no speech or spelling from the host".into(),
                )),
            },
        };
        let (android, served) = match served {
            Ok(served) => served,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_ok() {
            carry_language(connection, peer, &*android, &served);
        }
        android.language_server_gone(served.id);
    }

    /// Answers a ServeBluetooth request, then passes the Bluetooth messages of the client's
    /// Android to it and its messages to the Android, until the client goes away. What it had
    /// not answered then fails in the Android, and what it had open is lost there. A frame that
    /// cannot be read is dropped; one the host never sends closes the connection.
    fn serve_bluetooth(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let served = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.serve_bluetooth() {
                Some(served) => Ok((android, served)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android takes no Bluetooth from the host".into(),
                )),
            },
        };
        let (android, served) = match served {
            Ok(served) => served,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_ok() {
            carry_bluetooth(connection, peer, &*android, &served);
        }
        android.bluetooth_server_gone(served.id);
    }

    /// Answers a WatchNotifications request, then passes the notifications of the client's
    /// Android to it until the client goes away. The client sends nothing more: anything it
    /// sends closes the connection, except a frame that cannot be read, which is dropped.
    fn watch_notifications(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_notifications() {
                Some(watch) => Ok((android, watch)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android does not show its notifications on the host".into(),
                )),
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        // The news about updates this user's desktop has not shown yet comes with the
        // notifications: raised while it was not watching, or later, when the update service
        // rings the bell.
        let bell = Bell::new();
        watch.ring(&bell);
        android.ring_on_update_alerts(&bell);
        carry_stream(
            connection,
            peer,
            "watches notifications",
            bell,
            |out| {
                for alert in android.untold_update_alerts(&peer.user) {
                    let posted = NotificationEvent::Posted(alert.notification());
                    if !out.send(notification_to_wire(posted)) {
                        return false;
                    }
                    android.update_alert_told(&peer.user, &alert);
                }
                pass_on(&watch, |event| out.send(notification_to_wire(event)))
            },
            |frame, _| nothing_expected(&frame, peer, "watches notifications"),
        );
    }

    /// Answers a WatchStatus request, then tells the client the state of its Android, why it
    /// last stopped and its VM, at once and again each time one of them changes, and that
    /// settings were saved each time they are. Nothing is sent, and nothing wakes, while none
    /// of that changes: the session rings the stream's bell where it changes state, and a
    /// save rings it too. The client sends nothing more: anything it sends closes the
    /// connection, except a frame that cannot be read, which is dropped.
    fn watch_status(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(error(ErrorCode::Unavailable, why)),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        // Followed before the first read, so a change made while it is read rings again.
        android.ring_on_status_change(&bell);
        let saves = Arc::clone(&self.settings_saves);
        saves.bells.add(bell.clone());
        let mut told: Option<StatusNow> = None;
        let mut saves_told = saves.count();
        // Where adb auto-connect stands is part of the settings the caller reads.
        let mut adb_told = self.adb_auto_connect_now(&peer.user);
        let mut versions_told = self.versions_now(peer);
        carry_stream(
            connection,
            peer,
            "watches the status",
            bell,
            |out| {
                let now = StatusNow::of(&*android);
                if told.as_ref() != Some(&now) {
                    if !out.send(Body::StatusChange(now.to_wire())) {
                        return false;
                    }
                    told = Some(now);
                }
                let saved = saves.count();
                let adb = self.adb_auto_connect_now(&peer.user);
                if saved != saves_told || adb != adb_told {
                    if !out.send(Body::SettingsChanged(types::SettingsChanged {})) {
                        return false;
                    }
                    saves_told = saved;
                    adb_told = adb;
                }
                let versions = self.versions_now(peer);
                if versions != versions_told {
                    if !out.send(Body::AndroidVersionsChanged(
                        types::AndroidVersionsChanged {},
                    )) {
                        return false;
                    }
                    versions_told = versions;
                }
                true
            },
            |frame, _| nothing_expected(&frame, peer, "watches the status"),
        );
    }

    /// Answers a WatchMemory request, then sends a MemoryChanged each time what GetMemory
    /// answers may have changed, as the Android rings for it
    /// ([`UserAndroid::ring_on_memory_change`]): one for the rings that came while the last
    /// was sent. Nothing is sent, and nothing wakes, while none of it changes. The client sends
    /// nothing more: anything it sends closes the connection, except a frame that cannot be
    /// read, which is dropped.
    fn watch_memory(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(error(ErrorCode::Unavailable, why)),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        android.ring_on_memory_change(&bell);
        // The first turn is the watch's start, which the client read already.
        let mut started = false;
        carry_stream(
            connection,
            peer,
            "watches the memory",
            bell,
            |out| {
                if !std::mem::replace(&mut started, true) {
                    return true;
                }
                out.send(Body::MemoryChanged(types::MemoryChanged {}))
            },
            |frame, _| nothing_expected(&frame, peer, "watches the memory"),
        );
    }

    /// What GetAndroidVersions would answer `peer` now, for the watch of the status to tell
    /// when it changes; `None` where this service keeps no images or cannot read them.
    fn versions_now(&self, peer: &Peer) -> Option<types::AndroidVersions> {
        match self.android_versions(peer, None) {
            response::Body::AndroidVersions(versions) => Some(versions),
            _ => None,
        }
    }

    /// Answers a WatchPrintJobs request, then passes the print jobs of the client's Android to
    /// it until the client goes away: each job an app starts as its offer, each document its
    /// layouts make (in pieces, or as its place in the memory Android shares for print
    /// documents), each layout the app could not make, and each job withdrawn. The client sends
    /// nothing more: anything it sends closes the connection, except a frame that cannot be read,
    /// which is dropped. A job whose offer or document cannot be sent fails in Android, so the app
    /// does not wait for an answer that never comes. Once the watch ends, every document it gave
    /// in the shared memory is released: a client that went away reads none of them any more.
    fn watch_print_jobs(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_print_jobs() {
                Some(watch) => Ok((android, watch)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android does not print on the host".into(),
                )),
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.ring(&bell);
        let shared: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());
        carry_stream(
            connection,
            peer,
            "watches print jobs",
            bell,
            |out| {
                pass_on(&watch, |event| {
                    let job_id = event.job_id();
                    if let PrintEvent::Document(document) = &event {
                        if document.pdf.is_shared() {
                            shared
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push((document.job_id, document.layout_id));
                        }
                    }
                    let sent = match event {
                        PrintEvent::Job(request) => {
                            out.send(Body::PrintJobOffer(types::PrintJobOffer {
                                job_id: request.job_id,
                                package_name: request.package_name,
                                app_label: request.app_label,
                                document_name: request.document_name,
                            }))
                        }
                        PrintEvent::Document(document) => send_print_document(out, &document),
                        PrintEvent::LayoutFailed {
                            job_id,
                            layout_id,
                            why,
                        } => out.send(Body::PrintJobLayoutFailed(types::PrintJobLayoutFailed {
                            job_id,
                            layout_id,
                            message: why,
                        })),
                        PrintEvent::Withdrawn { job_id } => {
                            return out
                                .send(Body::PrintJobWithdrawn(types::PrintJobWithdrawn { job_id }))
                        }
                    };
                    if !sent {
                        let _ = android.print_result(
                            job_id,
                            &PrintOutcome::Failed(
                                "the desktop session that was to print it went away".into(),
                            ),
                        );
                    }
                    sent
                })
            },
            |frame, _| nothing_expected(&frame, peer, "watches print jobs"),
        );
        for (job_id, layout_id) in shared.into_inner().unwrap_or_else(|e| e.into_inner()) {
            android.release_print_document(job_id, layout_id);
        }
    }

    /// Answers a WatchGeocoding request, then passes the address lookups of the client's
    /// Android to it until the client goes away. The client sends nothing more: anything it
    /// sends closes the connection, except a frame that cannot be read, which is dropped. A
    /// lookup that cannot be sent is answered as refused, so the app does not wait for an
    /// answer that never comes.
    fn watch_geocoding(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_geocoding() {
                Some(watch) => Ok((android, watch)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android does not look addresses up on the host".into(),
                )),
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.ring(&bell);
        carry_stream(
            connection,
            peer,
            "watches address lookups",
            bell,
            |out| {
                pass_on(&watch, |query| {
                    let query_id = query.query_id;
                    if out.send(Body::GeocodeQuery(query.to_host_api())) {
                        return true;
                    }
                    let outcome: GeocodeOutcome = Err(geocode::GeocodeError::new(
                        geocode::GeocodeErrorKind::Refused,
                        "the desktop session that was to look it up went away",
                    ));
                    let _ = android.geocode_result(query_id, &outcome);
                    false
                })
            },
            |frame, _| nothing_expected(&frame, peer, "watches address lookups"),
        );
    }

    /// Answers a WatchShares request, then passes what the apps of the client's Android share
    /// to it until the client goes away. The client sends nothing more on it. A share that
    /// cannot be sent fails in Android, and Android gives back its access to the files.
    fn watch_shares(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_shares() {
                Some(watch) => Ok((android, watch)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android does not share with the host".into(),
                )),
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.ring(&bell);
        carry_stream(
            connection,
            peer,
            "watches shares",
            bell,
            |out| {
                pass_on(&watch, |request| {
                    let share_id = request.share_id;
                    if out.send(Body::ShareOffer(request.to_host_api())) {
                        return true;
                    }
                    let outcome = ShareOutcome::Failed(
                        "the desktop session that was to share it went away".into(),
                    );
                    let _ = android.end_drag(share_id, false);
                    let _ = android.share_result(share_id, &outcome);
                    false
                })
            },
            |frame, _| nothing_expected(&frame, peer, "watches shares"),
        );
    }

    /// Passes what a lookup found to the caller's Android.
    fn report_geocode(&self, peer: &Peer, report: types::ReportGeocode) -> response::Body {
        let query_id = report.query_id;
        let outcome = match geocode::outcome_from_host_api(report) {
            Ok(outcome) => outcome,
            Err(why) => return error(ErrorCode::UnknownRequest, why),
        };
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.geocode_result(query_id, &outcome) {
            Ok(()) => response::Body::Done(types::Done {}),
            // The app that asked has gone with its Android; nothing waits for the answer.
            Err(TaskRequestError::NotRunning(_)) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Passes what became of a share to the caller's Android.
    fn report_share(&self, peer: &Peer, report: types::ReportShare) -> response::Body {
        let outcome = match ShareOutcome::from_host_api(&report) {
            Ok(outcome) => outcome,
            Err(why) => return error(ErrorCode::UnknownRequest, why),
        };
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.share_result(report.share_id, &outcome) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(_)) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Passes a print dialog's layout to the app of the caller's Android that prints the job.
    fn lay_out_print_job(&self, peer: &Peer, layout: types::LayOutPrintJob) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let (job_id, layout_id) = (layout.job_id, layout.layout_id);
        match android.lay_out_print_job(job_id, layout_id, &layout_from_wire(layout)) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Releases a document the client read in the memory the caller's Android shares for print
    /// documents. Answered with Done, also for a document it no longer holds.
    fn release_print_job_document(
        &self,
        peer: &Peer,
        release: types::ReleasePrintJobDocument,
    ) -> response::Body {
        match self.androids.android(&peer.user) {
            Ok(android) => {
                android.release_print_document(release.job_id, release.layout_id);
                response::Body::Done(types::Done {})
            }
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Passes what became of a print job to the caller's Android.
    fn report_print_job(&self, peer: &Peer, report: types::ReportPrintJob) -> response::Body {
        let outcome = match types::PrintOutcome::try_from(report.outcome) {
            Ok(types::PrintOutcome::Printed) => PrintOutcome::Printed,
            Ok(types::PrintOutcome::Canceled) => PrintOutcome::Canceled,
            Ok(types::PrintOutcome::Failed) => PrintOutcome::Failed(report.message),
            _ => {
                return error(
                    ErrorCode::UnknownRequest,
                    "a print job is printed, canceled or failed".into(),
                )
            }
        };
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.print_result(report.job_id, &outcome) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// The placements the service keeps for `user`. A broken store is logged and read as
    /// empty, so widgets still show, at default places.
    fn placements_of(&self, user: &str) -> std::collections::BTreeMap<i32, Placement> {
        // A stack that lost widgets while nothing watched (Android forgot them) is made whole
        // again: one left alone is a plain widget, and a stack always shows one. That is read
        // and kept in one step, so it never undoes a change another request kept meanwhile.
        self.placements
            .update(user, &mut made_whole)
            .unwrap_or_else(|why| {
                eprintln!("widgets: {why}; placing the widgets of {user} afresh");
                Default::default()
            })
    }

    /// The widget with its placement: the one kept for it, brought up to date with what the
    /// widget allows and needs now ([`widgets::refreshed_placement`]), else a new one. Either
    /// is kept.
    fn placed(
        &self,
        user: &str,
        widget_id: i32,
        provider: WidgetProvider,
        kept: &mut std::collections::BTreeMap<i32, Placement>,
    ) -> Widget {
        let placement = match kept.get(&widget_id) {
            Some(placement) => {
                let refreshed = widgets::refreshed_placement(&provider, *placement);
                if refreshed == *placement {
                    refreshed
                } else {
                    eprintln!(
                        "widgets: widget {widget_id} ({}) goes from {}x{} dp to {}x{} dp, as \
                         it allows and needs now",
                        provider.provider,
                        placement.width_dp,
                        placement.height_dp,
                        refreshed.width_dp,
                        refreshed.height_dp
                    );
                    // Brought up to date from what is kept at that moment, so a stack change
                    // kept since `kept` was read is not undone.
                    let now = self.placements.update(user, &mut |all| {
                        let mut changes = made_whole(all);
                        if let Some(placement) = widget_stacks::normalized(all).get(&widget_id) {
                            let refreshed = widgets::refreshed_placement(&provider, *placement);
                            if refreshed != *placement {
                                changes.insert(widget_id, Some(refreshed));
                            }
                        }
                        changes
                    });
                    let refreshed = match now {
                        Ok(now) => now.get(&widget_id).copied().unwrap_or(refreshed),
                        Err(why) => {
                            eprintln!("widgets: the size of widget {widget_id} is not kept: {why}");
                            refreshed
                        }
                    };
                    kept.insert(widget_id, refreshed);
                    refreshed
                }
            }
            None => {
                let others: Vec<Placement> = kept.values().copied().collect();
                let first = widgets::default_placement(&provider, &others);
                // Another request may have placed it meanwhile (a widget added to a stack);
                // that placement stands.
                let placement = self
                    .placements
                    .set_new(user, widget_id, first)
                    .unwrap_or_else(|why| {
                        eprintln!("widgets: the place of widget {widget_id} is not kept: {why}");
                        first
                    });
                kept.insert(widget_id, placement);
                placement
            }
        };
        Widget {
            widget_id,
            provider,
            placement,
        }
    }

    /// The widgets of the caller's Android with their placements.
    fn list_widgets(&self, peer: &Peer) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let mut kept = self.placements_of(&peer.user);
        let remembered = kept.len() as u32;
        let widgets = android
            .widgets()
            .into_iter()
            .map(|(id, provider)| widget_to_wire(self.placed(&peer.user, id, provider, &mut kept)))
            .collect();
        response::Body::Widgets(types::Widgets {
            widgets,
            remembered,
        })
    }

    /// Answers a WatchWidgets request with the widgets there are now, then passes every change
    /// to them until the client goes away. The client sends nothing more.
    fn watch_widgets(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => android.watch_widgets().ok_or_else(|| {
                error(
                    ErrorCode::Unavailable,
                    "this Android does not host widgets".into(),
                )
            }),
        };
        let watch = match watched {
            Ok(watch) => watch,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let mut kept = self.placements_of(&peer.user);
        let remembered = kept.len() as u32;
        let mut current = Vec::new();
        let mut frames = Vec::new();
        for event in watch.current {
            match event {
                WidgetEvent::Placed(widget) => current.push(widget_to_wire(self.placed(
                    &peer.user,
                    widget.widget_id,
                    widget.provider,
                    &mut kept,
                ))),
                WidgetEvent::Frame(frame) => frames.push(frame),
                WidgetEvent::Removed { .. } | WidgetEvent::Listed(_) => {}
            }
        }
        let answer = Response {
            id,
            body: Some(response::Body::Widgets(types::Widgets {
                widgets: current,
                remembered,
            })),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        for frame in frames {
            if send(&mut *connection, frame_to_wire(frame)).is_err() {
                return;
            }
        }
        let bell = Bell::new();
        watch.events.ring(&bell);
        let events = watch.events;
        carry_stream(
            connection,
            peer,
            "watches widgets",
            bell,
            |out| loop {
                let event = match events.try_recv() {
                    Ok(event) => event,
                    Err(TryRecvError::Empty) => return true,
                    Err(TryRecvError::Disconnected) => return false,
                };
                let body = match event {
                    WidgetEvent::Placed(widget) => {
                        let mut kept = self.placements_of(&peer.user);
                        Body::WidgetEvent(types::WidgetEvent {
                            body: Some(types::widget_event::Body::Placed(widget_to_wire(
                                self.placed(
                                    &peer.user,
                                    widget.widget_id,
                                    widget.provider,
                                    &mut kept,
                                ),
                            ))),
                        })
                    }
                    WidgetEvent::Frame(frame) => frame_to_wire(frame),
                    WidgetEvent::Removed { widget_id } => {
                        match self.androids.android(&peer.user) {
                            Ok(android) => {
                                self.forget_widget(&peer.user, android.as_ref(), widget_id)
                            }
                            Err(_) => {
                                if let Err(why) = self.placements.remove(&peer.user, widget_id) {
                                    eprintln!(
                                        "widgets: the place of removed widget {widget_id} stays \
                                         kept: {why}"
                                    );
                                }
                            }
                        }
                        Body::WidgetEvent(types::WidgetEvent {
                            body: Some(types::widget_event::Body::Removed(types::WidgetRemoved {
                                widget_id,
                            })),
                        })
                    }
                    WidgetEvent::Listed(ids) => {
                        // The places of the widgets Android no longer has are forgotten, and the
                        // stacks they leave made whole, in one step.
                        let kept = self.placements.update(&peer.user, &mut |all| {
                            let mut left = all.clone();
                            left.retain(|widget_id, _| ids.contains(widget_id));
                            let mut keep = made_whole(&left);
                            for widget_id in all.keys().filter(|id| !ids.contains(id)) {
                                keep.insert(*widget_id, None);
                            }
                            keep
                        });
                        if let Err(why) = kept {
                            eprintln!(
                                "widgets: the places of widgets Android no longer has stay \
                                 kept: {why}"
                            );
                        }
                        continue;
                    }
                };
                if !out.send(body) {
                    return false;
                }
            },
            |frame, _| nothing_expected(&frame, peer, "watches widgets"),
        );
    }

    fn open_app_settings(
        &self,
        peer: &Peer,
        package: &str,
        page: AppSettingsPage,
    ) -> response::Body {
        if !package.is_empty() && !apk::valid_package_name(package) {
            return not_a_package(package);
        }
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.open_app_settings_page(Some(package).filter(|p| !p.is_empty()), page) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn uninstall_app(&self, peer: &Peer, package: &str) -> response::Body {
        if !apk::valid_package_name(package) {
            return not_a_package(package);
        }
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.uninstall_app(package) {
            Ok(outcome) => response::Body::UninstallResult(outcome.to_wire()),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn set_run_as_arm(&self, peer: &Peer, set: types::SetRunAsArm) -> response::Body {
        if !apk::valid_package_name(&set.package_name) {
            return not_a_package(&set.package_name);
        }
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.set_run_as_arm(&set.package_name, set.on, set.erase_data) {
            Ok(outcome) => response::Body::RunAsArmResult(outcome.to_wire()),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// The packages that share `package`'s Android user ID in `user`'s Android, `package`
    /// first, as the guest last listed its installed apps. Just `package` for an app with a
    /// user ID of its own, or when the list is not known.
    fn shared_user_group(&self, user: &str, package: &str) -> Vec<String> {
        let installed = self
            .androids
            .android(user)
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
    fn set_app_root(&self, peer: &Peer, set: types::SetAppRoot) -> response::Body {
        use crate::root_elevation::Level;
        if !apk::valid_package_name(&set.package_name) {
            return not_a_package(&set.package_name);
        }
        let Some((store, _facts)) = &self.settings else {
            return Self::no_settings();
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
        if !store.machine().root_elevation {
            return app_root(
                types::AppRootStatus::FeatureOff,
                "off",
                "root elevation is off for this computer; turn it on first",
            );
        }
        let group = self.shared_user_group(&peer.user, &set.package_name);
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
            let approved = self
                .androids
                .android(&peer.user)
                .and_then(|android| android.approve_keep_root(&set.package_name));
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
                if let Ok(android) = self.androids.android(&peer.user) {
                    crate::root_elevation::apply(android.as_ref(), store.as_ref(), &peer.user);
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
    fn set_root_approval(&self, peer: &Peer, set: types::SetRootApproval) -> response::Body {
        use crate::root_approval::ApprovalMode;
        let Some((store, _facts)) = &self.settings else {
            return Self::no_settings();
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
        if let Some(why) = crate::org_policy::root_approval_refusal(&self.org_policy_now(), mode) {
            return error(ErrorCode::NotAllowed, why);
        }
        let current = store.root_approval(&account).unwrap_or_default();
        let approved_by = match mode {
            ApprovalMode::Owner if current != ApprovalMode::Owner => {
                if peer.administrator {
                    Some(format!("{}, an administrator, by asking", peer.user))
                } else {
                    let approved = self
                        .androids
                        .android(&peer.user)
                        .and_then(|android| android.approve_owner_mode());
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
            self.settings_saves.saved();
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
    fn set_install_policy(&self, peer: &Peer, set: types::SetInstallPolicy) -> response::Body {
        use crate::install_policy::{parse_allowlist, InstallPolicy, Mode};
        let Some((store, _facts)) = &self.settings else {
            return Self::no_settings();
        };
        let wanted = match (Mode::parse(&set.mode), parse_allowlist(&set.allowlist)) {
            (Ok(mode), Ok(allowlist)) => InstallPolicy { mode, allowlist },
            (Err(why), _) | (_, Err(why)) => return error(ErrorCode::InvalidSetting, why),
        };
        if let Some(why) =
            crate::org_policy::install_policy_refusal(&self.org_policy_now(), &wanted)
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
            let approved = self
                .androids
                .android(&peer.user)
                .and_then(|android| android.approve_install_policy(&what));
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
        self.settings_saves.saved();
        let mut users = self.androids.existing();
        if !users.iter().any(|(user, _)| *user == peer.user) {
            if let Ok(android) = self.androids.android(&peer.user) {
                users.push((peer.user.clone(), android));
            }
        }
        for (_, android) in &users {
            crate::install_policy::apply(android.as_ref(), store.as_ref());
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
    fn adb_shell_root_now(&self, user: &str, settings: &Settings) -> String {
        let Some((store, _facts)) = &self.settings else {
            return String::new();
        };
        if !settings.developer_mode {
            return String::new();
        }
        if !store.machine().root_elevation {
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
    fn fill_app_root(&self, user: &str, installed: &mut types::InstalledApps) {
        let Some((store, _facts)) = &self.settings else {
            return;
        };
        if !store.machine().root_elevation {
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

    fn drag_out(&self, peer: &Peer, out: types::DragOut) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        if !(out.x.is_finite() && out.y.is_finite()) {
            return error(
                ErrorCode::UnknownRequest,
                "a drag leaves a window at a place on it".to_string(),
            );
        }
        match android.drag_out(DragOut {
            task_id: out.task_id,
            x: out.x,
            y: out.y,
            tool: out.tool,
            pointer_id: out.pointer_id,
        }) {
            Ok(offer) => response::Body::DragOffer(match offer {
                Some(offer) => types::DragOffer {
                    drag_id: offer.drag_id,
                    items: offer.items.iter().map(DragItem::to_wire).collect(),
                },
                None => types::DragOffer::default(),
            }),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn read_drag(&self, peer: &Peer, read: types::ReadDrag) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.read_drag(DragRead {
            drag_id: read.drag_id,
            item: read.item,
            offset: read.offset,
            length: read.length.clamp(1, drag::READ_BYTES),
        }) {
            Ok(chunk) => response::Body::DragData(types::DragData {
                data: chunk.data,
                end: chunk.end,
            }),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn end_drag(&self, peer: &Peer, end: types::EndDrag) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.end_drag(end.drag_id, end.dropped) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn package_state(&self, peer: &Peer, package: &str) -> response::Body {
        if !apk::valid_package_name(package) {
            return error(
                ErrorCode::UnknownRequest,
                format!(
                    "{:?} is not a package name, such as com.example.notes",
                    package.chars().take(80).collect::<String>()
                ),
            );
        }
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.package_state(package) {
            Ok(installed) => {
                response::Body::PackageState(InstalledPackage::to_wire(installed.as_ref()))
            }
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn widget_providers(&self, peer: &Peer, list: types::ListWidgetProviders) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let gallery = if list.lazy_previews {
            android.widget_gallery(true)
        } else {
            android.widget_providers().map(|providers| WidgetGallery {
                providers,
                app_icons: Vec::new(),
            })
        };
        match gallery {
            Ok(gallery) => response::Body::WidgetProviders(types::WidgetProviders {
                providers: gallery.providers.iter().map(provider_to_wire).collect(),
                app_icons: gallery.app_icons.iter().map(app_icon_to_wire).collect(),
            }),
            Err(WidgetError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(WidgetError::Refused(why)) => error(ErrorCode::WidgetRefused, why),
        }
    }

    fn widget_previews(&self, peer: &Peer, get: types::GetWidgetPreviews) -> response::Body {
        if get.providers.len() > widgets::MAX_PREVIEWS_ASKED {
            return error(
                ErrorCode::UnknownRequest,
                format!(
                    "{} previews were asked for at once; ask for at most {}",
                    get.providers.len(),
                    widgets::MAX_PREVIEWS_ASKED
                ),
            );
        }
        if let Some(bad) = get
            .providers
            .iter()
            .find(|provider| !widgets::valid_provider_name(provider))
        {
            return error(
                ErrorCode::UnknownRequest,
                format!(
                    "{:?} is not a widget's name; list the widgets to see them",
                    bad.chars().take(80).collect::<String>()
                ),
            );
        }
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.widget_previews(&get.providers) {
            Ok(previews) => response::Body::WidgetPreviews(types::WidgetPreviews {
                previews: widgets::previews_in_asked_order(
                    &widgets::previews_to_ask(&get.providers),
                    previews,
                )
                .iter()
                .map(preview_to_wire)
                .collect(),
            }),
            Err(WidgetError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(WidgetError::Refused(why)) => error(ErrorCode::WidgetRefused, why),
        }
    }

    fn add_widget(&self, peer: &Peer, add: types::AddWidget) -> response::Body {
        if !widgets::valid_provider_name(&add.provider) {
            return error(
                ErrorCode::UnknownRequest,
                format!(
                    "{:?} is not a widget's name; list the widgets to see them",
                    add.provider.chars().take(80).collect::<String>()
                ),
            );
        }
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let widget_id = match android.add_widget(&add.provider) {
            Ok(widget_id) => widget_id,
            Err(WidgetError::NotRunning(why)) => return error(ErrorCode::NotRunning, why),
            Err(WidgetError::Refused(why)) => return error(ErrorCode::WidgetRefused, why),
        };
        let provider = android
            .widgets()
            .into_iter()
            .find(|(id, _)| *id == widget_id)
            .map(|(_, provider)| provider)
            .unwrap_or_else(|| WidgetProvider {
                provider: add.provider.clone(),
                ..WidgetProvider::default()
            });
        let mut kept = self.placements_of(&peer.user);
        eprintln!(
            "widgets: {} placed widget {widget_id} ({})",
            peer.user, add.provider
        );
        let placed = self.placed(&peer.user, widget_id, provider.clone(), &mut kept);
        if add.stack_with <= 0 {
            return response::Body::Widget(widget_to_wire(placed));
        }
        // Added for a widget stack: it joins, or, when it cannot take the stack's size, goes
        // again, as the user did not ask for it on its own.
        let mut providers: std::collections::BTreeMap<i32, WidgetProvider> =
            android.widgets().into_iter().collect();
        providers.entry(widget_id).or_insert(provider);
        let joined = self.change_stack(
            &peer.user,
            android.as_ref(),
            &providers,
            widget_id,
            widget_stacks::StackChange::Join {
                onto: add.stack_with,
            },
        );
        match joined {
            Ok(changes) => {
                eprintln!(
                    "widgets: widget {widget_id} joins the stack of widget {}",
                    add.stack_with
                );
                let placed = Widget {
                    placement: changes.get(&widget_id).copied().unwrap_or(placed.placement),
                    ..placed
                };
                response::Body::Widget(widget_to_wire(placed))
            }
            Err(why) => {
                eprintln!("widgets: {why}; removing widget {widget_id} again");
                if let Err(gone) = self.placements.remove(&peer.user, widget_id) {
                    eprintln!("widgets: the place of widget {widget_id} stays kept: {gone}");
                }
                if let Err(stays) = android.remove_widget(widget_id) {
                    eprintln!("widgets: widget {widget_id} stays placed: {stays:?}");
                }
                error(ErrorCode::WidgetRefused, why.to_string())
            }
        }
    }

    fn remove_widget(&self, peer: &Peer, widget_id: i32) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let known = android.widgets().iter().any(|(id, _)| *id == widget_id);
        let kept = self.placements_of(&peer.user).contains_key(&widget_id);
        if !known && !kept {
            return error(
                ErrorCode::UnknownRequest,
                format!("there is no widget {widget_id}"),
            );
        }
        self.forget_widget(&peer.user, android.as_ref(), widget_id);
        if !known {
            return response::Body::Done(types::Done {});
        }
        match android.remove_widget(widget_id) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn reconfigure_widget(&self, peer: &Peer, widget_id: i32) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let Some(provider) = android
            .widgets()
            .into_iter()
            .find(|(id, _)| *id == widget_id)
            .map(|(_, provider)| provider)
        else {
            return error(
                ErrorCode::UnknownRequest,
                format!("there is no widget {widget_id}"),
            );
        };
        if !provider.reconfigurable {
            return error(
                ErrorCode::WidgetRefused,
                format!(
                    "the widget {widget_id} ({}) cannot be set up again; its app offers no settings for it",
                    provider.provider
                ),
            );
        }
        eprintln!(
            "widgets: {} opens the settings of widget {widget_id} ({})",
            peer.user, provider.provider
        );
        if let Err(why) = android.reconfigure_widget(widget_id) {
            return match why {
                WidgetError::NotRunning(why) => error(ErrorCode::NotRunning, why),
                WidgetError::Refused(why) => error(ErrorCode::WidgetRefused, why),
            };
        }
        let provider = android
            .widgets()
            .into_iter()
            .find(|(id, _)| *id == widget_id)
            .map(|(_, provider)| provider)
            .unwrap_or(provider);
        let mut kept = self.placements_of(&peer.user);
        response::Body::Widget(widget_to_wire(
            self.placed(&peer.user, widget_id, provider, &mut kept),
        ))
    }

    fn place_widget(&self, peer: &Peer, place: types::PlaceWidget) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let providers: std::collections::BTreeMap<i32, WidgetProvider> =
            android.widgets().into_iter().collect();
        let Some(provider) = providers.get(&place.widget_id) else {
            return error(
                ErrorCode::UnknownRequest,
                format!("there is no widget {}", place.widget_id),
            );
        };
        let asked = place.placement.unwrap_or_default();
        let (width_dp, height_dp) = widgets::clamp_size(provider, asked.width_dp, asked.height_dp);
        // Decided from the placements kept at that moment and kept in the same step, so no
        // other request reads the stack half moved or keeps a placement in between.
        let mut decided = (None, std::collections::BTreeMap::new(), Vec::new());
        let kept = self.placements.update(&peer.user, &mut |stored| {
            let all = widget_stacks::normalized(stored);
            let kept = all.get(&place.widget_id).copied();
            let stacked = kept.and_then(|kept| kept.stack);
            let placement = widgets::reported_placement(
                kept,
                Placement {
                    x: asked.x,
                    y: asked.y,
                    width_dp,
                    height_dp,
                    resized: false,
                    stack: stacked,
                },
            );
            let (changes, members) = match stacked {
                // The widget a stack shows takes its stack with it; a hidden one keeps the
                // stack's place and size, whatever its window says.
                Some(slot) => (
                    widget_stacks::follow(&all, &providers, place.widget_id, placement),
                    widget_stacks::members(&all, slot.id),
                ),
                None => (
                    std::collections::BTreeMap::from([(place.widget_id, placement)]),
                    Vec::new(),
                ),
            };
            let keep = made_whole_with(stored, &changes);
            decided = (stacked, changes, members);
            keep
        });
        if let Err(why) = kept {
            eprintln!(
                "widgets: the place of widget {} is not kept: {why}",
                place.widget_id
            );
        }
        let (stacked, changes, members) = decided;
        let mut drawn_at_this_size = vec![place.widget_id];
        if let Some(slot) = stacked {
            // The window that reported hears of its own placement only when the stack kept it
            // to another size.
            let announce: Vec<i32> = changes
                .iter()
                .filter(|(widget_id, changed)| {
                    **widget_id != place.widget_id
                        || (changed.width_dp, changed.height_dp) != (width_dp, height_dp)
                })
                .map(|(widget_id, _)| *widget_id)
                .collect();
            if !announce.is_empty() {
                android.announce_widgets(&announce);
            }
            if !slot.shown {
                return response::Body::Done(types::Done {});
            }
            // Every widget of the stack is drawn at its size, the hidden ones too, so the one
            // the stack shows next is ready at once.
            drawn_at_this_size = members;
        }
        if place.width == 0 || place.height == 0 {
            return response::Body::Done(types::Done {});
        }
        let size = WidgetSize::of_pixels(place.width, place.height, place.density_dpi);
        for widget_id in drawn_at_this_size {
            match android.resize_widget(widget_id, size) {
                Ok(()) => {}
                Err(TaskRequestError::NotRunning(why)) => return error(ErrorCode::NotRunning, why),
                Err(TaskRequestError::Failed(why)) => return error(ErrorCode::Unavailable, why),
            }
        }
        response::Body::Done(types::Done {})
    }

    /// Makes `change` to the stack of `widget_id` among `user`'s widgets, whose descriptions
    /// `providers` holds, keeps the placements it changes and tells every watch of them. It
    /// returns those placements, or why the change cannot be made.
    ///
    /// The change is decided from the placements kept at that moment and all of it is kept in
    /// the same step. Kept a widget at a time, a request that read the placements in between
    /// (a watch of the widgets placing one anew does) saw a widget alone in a new stack, made
    /// it a plain widget again as a stack of one, and so took the stack apart.
    fn change_stack(
        &self,
        user: &str,
        android: &dyn UserAndroid,
        providers: &std::collections::BTreeMap<i32, WidgetProvider>,
        widget_id: i32,
        change: widget_stacks::StackChange,
    ) -> Result<std::collections::BTreeMap<i32, Placement>, widget_stacks::StackRefusal> {
        let mut decided = Ok(std::collections::BTreeMap::new());
        let kept = self.placements.update(user, &mut |all| {
            decided = widget_stacks::arrange(all, providers, widget_id, change);
            match &decided {
                Ok(changes) => made_whole_with(all, changes),
                Err(_) => made_whole(all),
            }
        });
        if let Err(why) = kept {
            eprintln!("widgets: the stack change of widget {widget_id} is not kept: {why}");
        }
        let changes = decided?;
        let ids: Vec<i32> = changes.keys().copied().collect();
        if !ids.is_empty() {
            android.announce_widgets(&ids);
        }
        Ok(changes)
    }

    /// Makes a change to a widget stack: its widgets' placements change, are kept, and every
    /// watch of the widgets hears them.
    fn arrange_widget_stack(
        &self,
        peer: &Peer,
        arrange: types::ArrangeWidgetStack,
    ) -> response::Body {
        use widget_stacks::StackChange;
        let change = match types::WidgetStackChange::try_from(arrange.change) {
            Ok(types::WidgetStackChange::Join) => StackChange::Join {
                onto: arrange.other,
            },
            Ok(types::WidgetStackChange::Show) => StackChange::Show,
            Ok(types::WidgetStackChange::Move) => StackChange::Move {
                to: u32::try_from(arrange.other).unwrap_or(0),
            },
            Ok(types::WidgetStackChange::TakeOut) => StackChange::TakeOut,
            Ok(types::WidgetStackChange::Break) => StackChange::Break,
            Ok(types::WidgetStackChange::Unspecified) | Err(_) => {
                return error(
                    ErrorCode::UnknownRequest,
                    format!("{} is not a change to a widget stack", arrange.change),
                )
            }
        };
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let providers: std::collections::BTreeMap<i32, WidgetProvider> =
            android.widgets().into_iter().collect();
        match self.change_stack(
            &peer.user,
            android.as_ref(),
            &providers,
            arrange.widget_id,
            change,
        ) {
            Ok(_) => {
                eprintln!(
                    "widgets: {} changes the stack of widget {}: {change:?}",
                    peer.user, arrange.widget_id
                );
                response::Body::Done(types::Done {})
            }
            Err(why) => error(ErrorCode::WidgetRefused, why.to_string()),
        }
    }

    /// Forgets the place of the removed widget `widget_id` and takes it out of its stack, in
    /// one step: the stack shows another, or is a plain widget once one is left. Every watch
    /// hears the widgets that moved.
    fn forget_widget(&self, user: &str, android: &dyn UserAndroid, widget_id: i32) {
        let mut moved = std::collections::BTreeMap::new();
        let kept = self.placements.update(user, &mut |all| {
            moved = widget_stacks::after_removal(all, widget_id);
            let mut keep = made_whole_with(all, &moved);
            keep.insert(widget_id, None);
            keep
        });
        if let Err(why) = kept {
            eprintln!("widgets: the place of removed widget {widget_id} stays kept: {why}");
        }
        let ids: Vec<i32> = moved.into_keys().collect();
        if !ids.is_empty() {
            android.announce_widgets(&ids);
        }
    }

    fn widget_pointer(&self, peer: &Peer, pointer: types::WidgetPointer) -> response::Body {
        if !pointer.x.is_finite()
            || !pointer.y.is_finite()
            || pointer.x.abs() > widgets::MAX_SIDE as f32 * 2.0
            || pointer.y.abs() > widgets::MAX_SIDE as f32 * 2.0
        {
            return error(
                ErrorCode::UnknownRequest,
                "a widget's pointer position is outside its window".into(),
            );
        }
        let action = match types::PointerAction::try_from(pointer.action) {
            Ok(types::PointerAction::Down) => control::PointerAction::Down,
            Ok(types::PointerAction::Move) => control::PointerAction::Move,
            Ok(types::PointerAction::Up) => control::PointerAction::Up,
            Ok(types::PointerAction::Cancel) => control::PointerAction::Cancel,
            _ => {
                return error(
                    ErrorCode::UnknownRequest,
                    "a widget takes presses, moves, releases and cancels".into(),
                )
            }
        };
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        if !android
            .widgets()
            .iter()
            .any(|(id, _)| *id == pointer.widget_id)
        {
            return error(
                ErrorCode::UnknownRequest,
                format!("there is no widget {}", pointer.widget_id),
            );
        }
        match android.widget_pointer(control::WidgetPointer {
            widget_id: pointer.widget_id,
            action: action as i32,
            pointer_id: pointer.pointer_id.min(31),
            x: pointer.x,
            y: pointer.y,
        }) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Passes what the user did with a notification to the caller's Android.
    fn act_on_notification(&self, peer: &Peer, act: types::ActOnNotification) -> response::Body {
        if !notifications::valid_key(&act.key) {
            return error(
                ErrorCode::UnknownRequest,
                format!(
                    "a notification key is 1 to {} bytes, not {}",
                    notifications::MAX_KEY_BYTES,
                    act.key.len()
                ),
            );
        }
        let action = match types::NotificationAction::try_from(act.action) {
            Ok(types::NotificationAction::Open) => NotificationAction::Open { key: act.key },
            Ok(types::NotificationAction::Dismiss) => NotificationAction::Dismiss { key: act.key },
            Ok(types::NotificationAction::Button) => {
                if act.reply_text.chars().count() > notifications::MAX_REPLY_CHARS {
                    return error(
                        ErrorCode::UnknownRequest,
                        format!(
                            "a reply to a notification is at most {} characters",
                            notifications::MAX_REPLY_CHARS
                        ),
                    );
                }
                if act.button as usize >= notifications::MAX_BUTTONS {
                    return error(
                        ErrorCode::UnknownRequest,
                        format!(
                            "a notification has at most {} buttons, so there is no button {}",
                            notifications::MAX_BUTTONS,
                            act.button
                        ),
                    );
                }
                NotificationAction::Button {
                    key: act.key,
                    button: act.button,
                    title: act
                        .button_title
                        .chars()
                        .take(notifications::MAX_LINE_CHARS)
                        .collect(),
                    reply: act.reply_text,
                }
            }
            _ => {
                return error(
                    ErrorCode::UnknownRequest,
                    "the action on a notification is to open it, to dismiss it or to choose one \
                     of its buttons"
                        .into(),
                )
            }
        };
        // An update alert is the host's alone: its desktop opens the update settings on a
        // click, and Android has nothing to open or dismiss. So is a notice that Android was
        // restarted to recover its graphics.
        if update_alerts::is_update_key(action.key())
            || crate::compositor::frame_stall::is_recovery_key(action.key())
        {
            return response::Body::Done(types::Done {});
        }
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.notification_action(action) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// The apps that run in the background in the caller's Android and its media sessions.
    /// An Android that is not running has none.
    fn list_background(&self, peer: &Peer) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let (apps, media) = android.background_apps();
        response::Body::BackgroundApps(background_to_wire(apps, media))
    }

    /// Answers a WatchBackgroundApps request with the apps there are now, then passes every
    /// change until the client goes away. The client sends nothing more: anything it sends
    /// closes the connection, except a frame that cannot be read, which is dropped.
    fn watch_background(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => android.watch_background().ok_or_else(|| {
                error(
                    ErrorCode::Unavailable,
                    "this Android does not report the apps that run in the background".into(),
                )
            }),
        };
        let watch = match watched {
            Ok(watch) => watch,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::BackgroundApps(background_to_wire(
                watch.apps,
                watch.media,
            ))),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.events.ring(&bell);
        let events = watch.events;
        carry_stream(
            connection,
            peer,
            "watches the apps that run in the background",
            bell,
            |out| pass_on(&events, |event| out.send(background_event_to_wire(event))),
            |frame, _| {
                nothing_expected(&frame, peer, "watches the apps that run in the background")
            },
        );
    }

    /// Answers a WatchAppAudio request with the outputs of the caller's Android's sound now,
    /// then passes every new list until the client goes away. The client sends nothing more:
    /// anything it sends closes the connection, except a frame that cannot be read, which is
    /// dropped.
    fn watch_app_audio(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.androids.android(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => android.watch_app_audio().ok_or_else(|| {
                error(
                    ErrorCode::Unavailable,
                    "this Android says nothing of its apps' sound".into(),
                )
            }),
        };
        let watch = match watched {
            Ok(watch) => watch,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::AppAudio(app_audio::streams_to_host_api(
                &watch.streams,
            ))),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.events.ring(&bell);
        let events = watch.events;
        carry_stream(
            connection,
            peer,
            "watches its apps' sound",
            bell,
            |out| {
                pass_on(&events, |streams| {
                    out.send(Body::AppAudio(app_audio::streams_to_host_api(&streams)))
                })
            },
            |frame, _| nothing_expected(&frame, peer, "watches its apps' sound"),
        );
    }

    /// Gives the caller's Android the volume the user set for one of its apps on the host.
    fn set_app_volume(&self, peer: &Peer, set: types::SetAppVolume) -> response::Body {
        let change = match VolumeChange::from_host_api(set) {
            Ok(change) => change,
            Err(why) => return error(ErrorCode::UnknownRequest, why),
        };
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.set_app_volume(&change) {
            Ok(()) => response::Body::Done(types::Done {}),
            // The app went with its Android; there is nothing to set.
            Err(TaskRequestError::NotRunning(_)) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Passes what the user did with an app that runs in the background to the caller's
    /// Android.
    fn act_on_background(&self, peer: &Peer, act: types::ActOnBackgroundApp) -> response::Body {
        if !background::valid_package(&act.package_name) {
            return error(
                ErrorCode::UnknownRequest,
                "the package name is not an Android package name".into(),
            );
        }
        let command = match types::BackgroundAppCommand::try_from(act.command) {
            Ok(types::BackgroundAppCommand::Open) => BackgroundCommand::Open,
            Ok(types::BackgroundAppCommand::Action) => match u32::try_from(act.action) {
                Ok(index) if (index as usize) < background::MAX_ACTIONS => {
                    BackgroundCommand::Action(index)
                }
                _ => {
                    return error(
                        ErrorCode::UnknownRequest,
                        format!(
                            "a notification has at most {} actions; there is no action {}",
                            background::MAX_ACTIONS,
                            act.action
                        ),
                    )
                }
            },
            Ok(types::BackgroundAppCommand::Stop) => BackgroundCommand::Stop,
            _ => {
                return error(
                    ErrorCode::UnknownRequest,
                    "an app that runs in the background can be opened, sent one of its \
                     notification's actions, or stopped"
                        .into(),
                )
            }
        };
        self.background_request(peer, BackgroundRequest::App(act.package_name, command))
    }

    /// Runs a media key's command on a media session of the caller's Android.
    fn control_media(&self, peer: &Peer, control: types::ControlMedia) -> response::Body {
        if !background::valid_package(&control.package_name) {
            return error(
                ErrorCode::UnknownRequest,
                "the package name is not an Android package name".into(),
            );
        }
        let command = match types::MediaCommand::try_from(control.command) {
            Ok(types::MediaCommand::Play) => MediaCommand::Play,
            Ok(types::MediaCommand::Pause) => MediaCommand::Pause,
            Ok(types::MediaCommand::Next) => MediaCommand::Next,
            Ok(types::MediaCommand::Previous) => MediaCommand::Previous,
            Ok(types::MediaCommand::Stop) => MediaCommand::Stop,
            _ => {
                return error(
                    ErrorCode::UnknownRequest,
                    "a media command is play, pause, next, previous or stop".into(),
                )
            }
        };
        self.background_request(
            peer,
            BackgroundRequest::Media(control.package_name, command),
        )
    }

    fn background_request(&self, peer: &Peer, request: BackgroundRequest) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.background_action(request) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Answers an InstallApk request: refuses an APK that is too large or not named as one,
    /// else streams the ApkChunk frames that follow to the caller's Android and answers again
    /// with how the install ended. The connection ends with the install.
    fn install_apk(
        &self,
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
        let android = match (checked, self.androids.android(&peer.user)) {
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
            android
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
            android.install_apk_for(&install.name, install.size, abi, &mut content)
        } else {
            android.install_parts(&install.name, &parts, abi, &mut content)
        };
        let body = match installed {
            Ok(outcome) => response::Body::InstallResult(outcome.to_wire()),
            Err(InstallError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(InstallError::Refused(why)) => error(ErrorCode::InstallRefused, why),
        };
        answer(&mut *connection, body);
        connection.close();
    }

    fn answer(&self, peer: &Peer, client: &str, request: Request) -> Response {
        let body = match request.body {
            None => error(
                ErrorCode::UnknownRequest,
                "the request is empty or of a kind this service does not know; \
                 update the service"
                    .into(),
            ),
            Some(request::Body::UpdateProgram(_)) => self.update_program(peer),
            Some(request::Body::GetSettings(_)) => self.get_settings(peer),
            Some(request::Body::ListAppWindowSettings(_)) => self.app_window_settings(peer, None),
            Some(request::Body::SetAppWindowSettings(set)) => {
                self.app_window_settings(peer, Some(set.app.unwrap_or_default()))
            }
            Some(request::Body::SetSystemSettings(set)) => {
                match self.androids.android(&peer.user) {
                    Err(why) => error(ErrorCode::Unavailable, why),
                    Ok(android) => {
                        let settings = SystemSettings::from_wire(&set.settings.unwrap_or_default());
                        android.set_system_settings(settings);
                        response::Body::Done(types::Done {})
                    }
                }
            }
            Some(request::Body::ResetData(_)) => self.reset_data(peer),
            Some(request::Body::BackupNow(_)) => self.backup_now(peer),
            Some(request::Body::GetBackup(_)) => self.get_backup(peer),
            Some(request::Body::RestoreBackup(_)) => self.restore_backup(peer),
            Some(request::Body::GetBackupRecoveryKey(_)) => self.backup_recovery_key(peer),
            Some(request::Body::SetBackupRecoveryKey(set)) => {
                self.set_backup_recovery_key(peer, &set.key)
            }
            Some(request::Body::SetBackup(set)) => self.set_backup(peer, &set),
            Some(request::Body::GetKeyProtection(_)) => self.key_protection(peer),
            Some(request::Body::ReportPasskeyCeremony(report)) => {
                self.report_passkey_ceremony(peer, report)
            }
            Some(request::Body::WatchPasskeys(_)) => error(
                ErrorCode::UnknownRequest,
                "passkey ceremonies are watched on a connection of their own".into(),
            ),
            Some(request::Body::GetAndroidVersions(_)) => self.android_versions(peer, None),
            Some(request::Body::UseAndroidVersion(chosen)) => {
                self.android_versions(peer, Some(chosen))
            }
            Some(request::Body::RestartForUpdate(_)) => self.restart_for_update(peer),
            Some(request::Body::SetSettings(set)) => self.set_settings(peer, set),
            Some(request::Body::GetDeviceIdentity(_)) => self.device_identity(peer, None),
            Some(request::Body::SetDeviceIdentity(set)) => {
                self.device_identity(peer, Some(set.identity.unwrap_or_default()))
            }
            Some(request::Body::GetMemory(get)) => match self.androids.android(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => {
                    let memory = if get.last_report {
                        self.last_memory_of(&peer.user, &*android)
                    } else {
                        self.memory_of(&peer.user, &*android)
                    };
                    response::Body::Memory(snapshot_to_wire(&memory))
                }
            },
            Some(request::Body::GetAndroidFiles(_)) => match self.androids.android(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => match android.android_files() {
                    Ok(url) => {
                        response::Body::AndroidFiles(types::AndroidFilesLocation { location: url })
                    }
                    Err(why) => {
                        eprintln!("files: Android's files for {}: {why}", peer.user);
                        error(ErrorCode::Unavailable, why)
                    }
                },
            },
            Some(request::Body::GetVmId(_)) => match self.androids.android(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => response::Body::VmId(types::VmId {
                    vm_id: android.vm_id().unwrap_or_default(),
                }),
            },
            Some(request::Body::ListTasks(_)) => match self.androids.android(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => response::Body::Tasks(tasks_to_wire(
                    android
                        .watch_tasks()
                        .map(|watch| watch.current)
                        .unwrap_or_default(),
                )),
            },
            Some(request::Body::ListApps(list)) => match self.androids.android(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => match list.refresh.then(|| android.refresh_apps()) {
                    Some(Err(TaskRequestError::NotRunning(why))) => {
                        error(ErrorCode::NotRunning, why)
                    }
                    Some(Err(TaskRequestError::Failed(why))) => error(ErrorCode::Unavailable, why),
                    Some(Ok(())) | None => {
                        let mut installed = installed_to_wire(
                            android
                                .watch_tasks()
                                .and_then(|watch| installed_of(watch.current)),
                        );
                        self.fill_app_root(&peer.user, &mut installed);
                        response::Body::InstalledApps(installed)
                    }
                },
            },
            Some(request::Body::OpenAppSettings(open)) => {
                let page = match open.page() {
                    types::AppSettingsPage::Details => AppSettingsPage::Details,
                    types::AppSettingsPage::AspectRatio => AppSettingsPage::AspectRatio,
                    types::AppSettingsPage::OpenByDefault => AppSettingsPage::OpenByDefault,
                };
                self.open_app_settings(peer, &open.package_name, page)
            }
            Some(request::Body::UninstallApp(uninstall)) => {
                self.uninstall_app(peer, &uninstall.package_name)
            }
            Some(request::Body::SetRunAsArm(set)) => self.set_run_as_arm(peer, set),
            Some(request::Body::SetAppRoot(set)) => self.set_app_root(peer, set),
            Some(request::Body::SetRootApproval(set)) => self.set_root_approval(peer, set),
            Some(request::Body::SetInstallPolicy(set)) => self.set_install_policy(peer, set),
            Some(request::Body::CloseTask(close)) => self.request(
                peer,
                TaskRequest::Close {
                    task_id: close.task_id,
                },
            ),
            Some(request::Body::LaunchApp(launch)) if launch.new_window => self.request(
                peer,
                TaskRequest::NewWindow {
                    package_name: launch.package_name,
                },
            ),
            Some(request::Body::LaunchApp(launch)) => self.request(
                peer,
                TaskRequest::Launch {
                    package_name: launch.package_name,
                },
            ),
            Some(request::Body::StopApp(stop)) => self.request(
                peer,
                TaskRequest::StopApp {
                    package_name: stop.package_name,
                },
            ),
            Some(request::Body::LaunchShortcut(launch)) => self.request(
                peer,
                TaskRequest::LaunchShortcut {
                    package_name: launch.package_name,
                    shortcut_id: launch.shortcut_id,
                },
            ),
            Some(request::Body::AnswerPinShortcut(answer)) => self.request(
                peer,
                TaskRequest::AnswerPinShortcut {
                    request_id: answer.request_id,
                    accepted: answer.accepted,
                },
            ),
            Some(request::Body::ResizeTask(resize)) => {
                let started = Instant::now();
                let answer = self.request(
                    peer,
                    TaskRequest::Resize {
                        task_id: resize.task_id,
                        width: resize.width,
                        height: resize.height,
                        live: resize.live,
                    },
                );
                self.trace_resize(&resize, started);
                answer
            }
            Some(request::Body::SetTaskDensity(density)) => self.request(
                peer,
                TaskRequest::SetDensity {
                    task_id: density.task_id,
                    density_dpi: density.density_dpi,
                    forced: density.forced,
                },
            ),
            Some(request::Body::SetOverlayDensity(density)) => self.request(
                peer,
                TaskRequest::SetOverlayDensity {
                    overlay_id: density.overlay_id,
                    density_dpi: density.density_dpi,
                },
            ),
            // The message stays in the protocol so that its field number is never reused, but
            // the guest no longer takes a monitor for the tasks it starts: a task starts at
            // Android's own density and size, and its window gives it its monitor's density
            // once it opens.
            Some(request::Body::LaunchPlacement(_)) => error(
                ErrorCode::UnknownRequest,
                "tasks start at Android's own density; this host takes no launch placement".into(),
            ),
            Some(request::Body::SetCaptionCompat(compat)) => self.request(
                peer,
                TaskRequest::CaptionCompat {
                    below_title_bar: compat.below_title_bar,
                    keep_focus: compat.keep_focus,
                    title_bar_contract: compat.title_bar_contract,
                    desktop_caption: compat.desktop_caption,
                },
            ),
            Some(request::Body::SetCaptionGeometry(geometry)) => self.request(
                peer,
                TaskRequest::CaptionGeometry {
                    bands: geometry
                        .caption
                        .into_iter()
                        .map(|band| crate::tasks::DensityCaption {
                            density_dpi: band.density_dpi,
                            height: band.height,
                            start_width: band.start_width,
                            end_width: band.end_width,
                            app_drawn_height: band.app_drawn_height,
                        })
                        .collect(),
                },
            ),
            Some(request::Body::SetTaskCaption(caption)) => self.request(
                peer,
                TaskRequest::SetCaption {
                    task_id: caption.task_id,
                    height: caption.height,
                    start_width: caption.start_width,
                    end_width: caption.end_width,
                    app_drawn_height: caption.app_drawn_height,
                },
            ),
            Some(request::Body::SetTaskFullScreen(full)) => self.request(
                peer,
                TaskRequest::SetFullScreen {
                    task_id: full.task_id,
                    in_window: full.in_window,
                },
            ),
            Some(request::Body::SetTaskReturnSize(size)) => self.request(
                peer,
                TaskRequest::SetReturnSize {
                    task_id: size.task_id,
                    width: size.width,
                    height: size.height,
                },
            ),
            Some(request::Body::SetTaskTurnSize(size)) => self.request(
                peer,
                TaskRequest::SetTurnSize {
                    task_id: size.task_id,
                    width: size.width,
                    height: size.height,
                },
            ),
            Some(request::Body::RequestTaskFrame(frame)) => self.request(
                peer,
                TaskRequest::RequestFrame {
                    task_id: frame.task_id,
                },
            ),
            Some(request::Body::SetWindowsShown(shown)) => {
                self.request(peer, TaskRequest::WindowsShown { shown: shown.shown })
            }
            Some(request::Body::SetTasksShown(shown)) => self.request(
                peer,
                TaskRequest::TasksShown {
                    task_ids: shown.task_ids,
                },
            ),
            Some(request::Body::ReportTouchGestures(report)) => {
                self.report_touch_gestures(peer, report)
            }
            Some(request::Body::ReportGraphics(report)) => self.report_graphics(peer, report),
            Some(request::Body::GrowGraphicsMemory(grow)) => {
                self.grow_graphics_memory(peer, grow.offset, grow.length)
            }
            Some(request::Body::ShrinkGraphicsMemory(shrink)) => {
                if let Some(memory) = self.graphics_memory_of(peer) {
                    memory.shrink(shrink.offset);
                }
                response::Body::Done(types::Done {})
            }
            Some(request::Body::ListGraphicsMemory(_)) => self.list_graphics_memory(peer),
            Some(request::Body::GrowGraphicsTable(grow)) => {
                self.grow_graphics_table(peer, grow.unit)
            }
            Some(request::Body::ShrinkGraphicsTable(shrink)) => {
                if let Some(memory) = self.graphics_memory_of(peer) {
                    memory.shrink_table(shrink.unit);
                }
                response::Body::Done(types::Done {})
            }
            Some(request::Body::ReportDevicePort(report)) => {
                match self.androids.android(&peer.user) {
                    Err(why) => error(ErrorCode::Unavailable, why),
                    Ok(android) => {
                        android.device_port_listening(report.port);
                        response::Body::Done(types::Done {})
                    }
                }
            }
            Some(request::Body::ListGamepads(_)) => self.gamepads(peer, None),
            Some(request::Body::SetGamepadAndroid(set)) => self.gamepads(peer, Some(set)),
            Some(request::Body::TestGamepadRumble(test)) => self.test_gamepad_rumble(peer, test),
            Some(request::Body::ListKeyMaps(_)) => self.key_maps(peer, None),
            Some(request::Body::SetKeyMap(set)) => {
                self.key_maps(peer, Some(set.map.unwrap_or_default()))
            }
            Some(request::Body::PressKeys(_)) => error(
                ErrorCode::UnknownRequest,
                "a key press is served on a connection of its own".into(),
            ),
            Some(request::Body::AnswerWindowKeys(answer)) => self.answer_window_keys(peer, answer),
            // An Android with nothing to draw on would boot to empty windows and say nothing
            // of why; the caller learns what to install instead.
            Some(request::Body::StartSession(_))
                if self.graphics_of(&peer.user).refuses_start().is_some() =>
            {
                let why = self
                    .graphics_of(&peer.user)
                    .refuses_start()
                    .unwrap_or_default();
                eprintln!(
                    "local API: not starting the Android of {}: {why}",
                    peer.user
                );
                error(ErrorCode::Unavailable, why)
            }
            Some(request::Body::ActOnNotification(act)) => self.act_on_notification(peer, act),
            Some(request::Body::ReportPrintJob(report)) => self.report_print_job(peer, report),
            Some(request::Body::LayOutPrintJob(layout)) => self.lay_out_print_job(peer, layout),
            Some(request::Body::ReleasePrintJobDocument(release)) => {
                self.release_print_job_document(peer, release)
            }
            Some(request::Body::ReportGeocode(report)) => self.report_geocode(peer, report),
            Some(request::Body::ReportShare(report)) => self.report_share(peer, report),
            Some(request::Body::SetAppVolume(set)) => self.set_app_volume(peer, set),
            Some(request::Body::ListBackgroundApps(_)) => self.list_background(peer),
            Some(request::Body::ActOnBackgroundApp(act)) => self.act_on_background(peer, act),
            Some(request::Body::ControlMedia(control)) => self.control_media(peer, control),
            Some(request::Body::ListWidgetProviders(list)) => self.widget_providers(peer, list),
            Some(request::Body::GetWidgetPreviews(get)) => self.widget_previews(peer, get),
            Some(request::Body::GetArmTranslation(_)) => self.get_arm_translation(peer),
            Some(request::Body::RemoveArmTranslation(_)) => self.remove_arm_translation(peer),
            Some(request::Body::GetGapps(_)) => self.get_gapps(peer),
            Some(request::Body::RemoveGapps(_)) => self.remove_gapps(peer),
            Some(request::Body::GetWidevine(_)) => self.get_widevine(peer),
            Some(request::Body::RemoveWidevine(_)) => self.remove_widevine(peer),
            Some(request::Body::GetPackage(get)) => self.package_state(peer, &get.package_name),
            Some(request::Body::DragOut(out)) => self.drag_out(peer, out),
            Some(request::Body::ReadDrag(read)) => self.read_drag(peer, read),
            Some(request::Body::EndDrag(end)) => self.end_drag(peer, end),
            Some(request::Body::AddWidget(add)) => self.add_widget(peer, add),
            Some(request::Body::RemoveWidget(remove)) => self.remove_widget(peer, remove.widget_id),
            Some(request::Body::ReconfigureWidget(reconfigure)) => {
                self.reconfigure_widget(peer, reconfigure.widget_id)
            }
            Some(request::Body::ListWidgets(_)) => self.list_widgets(peer),
            Some(request::Body::PlaceWidget(place)) => self.place_widget(peer, place),
            Some(request::Body::ArrangeWidgetStack(arrange)) => {
                self.arrange_widget_stack(peer, arrange)
            }
            Some(request::Body::WidgetPointer(pointer)) => self.widget_pointer(peer, pointer),
            Some(request::Body::FreezeSession(_)) => match self.androids.android(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => match android.freeze() {
                    Ok(()) => status(android.as_ref()),
                    Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
                    Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
                },
            },
            Some(request::Body::WatchLog(_)) | Some(request::Body::CollectDiagnostics(_)) => error(
                ErrorCode::UnknownRequest,
                "the log and the diagnostics are read on a connection of their own".into(),
            ),
            Some(body) => match self.androids.android(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => {
                    match body {
                        request::Body::GetStatus(_) => {}
                        request::Body::StartSession(_) => android.start_because(&format!(
                            "{client} of {} through the local API",
                            peer.user
                        )),
                        request::Body::StopSession(_) => android.stop(),
                        request::Body::UpdateProgram(_)
                        | request::Body::GetVmId(_)
                        | request::Body::GetAndroidFiles(_)
                        | request::Body::ListTasks(_)
                        | request::Body::ListApps(_)
                        | request::Body::OpenAppSettings(_)
                        | request::Body::UninstallApp(_)
                        | request::Body::WatchTasks(_)
                        | request::Body::CloseTask(_)
                        | request::Body::LaunchApp(_)
                        | request::Body::ResizeTask(_)
                        | request::Body::SetTaskDensity(_)
                        | request::Body::SetOverlayDensity(_)
                        | request::Body::LaunchPlacement(_)
                        | request::Body::SetCaptionCompat(_)
                        | request::Body::SetCaptionGeometry(_)
                        | request::Body::SetTaskCaption(_)
                        | request::Body::SetTaskFullScreen(_)
                        | request::Body::SetTaskReturnSize(_)
                        | request::Body::SetTaskTurnSize(_)
                        | request::Body::SetWindowsShown(_)
                        | request::Body::SetTasksShown(_)
                        | request::Body::FreezeSession(_)
                        | request::Body::GetSettings(_)
                        | request::Body::SetSettings(_)
                        | request::Body::GetDeviceIdentity(_)
                        | request::Body::SetDeviceIdentity(_)
                        | request::Body::GetMemory(_)
                        | request::Body::StreamInput(_)
                        | request::Body::WatchClipboard(_)
                        | request::Body::InstallApk(_)
                        | request::Body::InstallArmTranslation(_)
                        | request::Body::GetArmTranslation(_)
                        | request::Body::RemoveArmTranslation(_)
                        | request::Body::InstallGapps(_)
                        | request::Body::GetGapps(_)
                        | request::Body::RemoveGapps(_)
                        | request::Body::InstallWidevine(_)
                        | request::Body::GetWidevine(_)
                        | request::Body::RemoveWidevine(_)
                        | request::Body::WatchLinks(_)
                        | request::Body::OpenFile(_)
                        | request::Body::WatchNotifications(_)
                        | request::Body::WatchStatus(_)
                        | request::Body::WatchMemory(_)
                        | request::Body::ActOnNotification(_)
                        | request::Body::WatchPrintJobs(_)
                        | request::Body::ReportPrintJob(_)
                        | request::Body::LayOutPrintJob(_)
                        | request::Body::ReleasePrintJobDocument(_)
                        | request::Body::ListBackgroundApps(_)
                        | request::Body::WatchBackgroundApps(_)
                        | request::Body::ActOnBackgroundApp(_)
                        | request::Body::ControlMedia(_)
                        | request::Body::ListWidgetProviders(_)
                        | request::Body::GetWidgetPreviews(_)
                        | request::Body::GetPackage(_)
                        | request::Body::DragOut(_)
                        | request::Body::ReadDrag(_)
                        | request::Body::EndDrag(_)
                        | request::Body::AddWidget(_)
                        | request::Body::RemoveWidget(_)
                        | request::Body::ReconfigureWidget(_)
                        | request::Body::ListWidgets(_)
                        | request::Body::WatchWidgets(_)
                        | request::Body::PlaceWidget(_)
                        | request::Body::ArrangeWidgetStack(_)
                        | request::Body::WidgetPointer(_)
                        | request::Body::WatchAccessibility(_)
                        | request::Body::WatchLog(_)
                        | request::Body::CollectDiagnostics(_)
                        | request::Body::StopApp(_)
                        | request::Body::LaunchShortcut(_)
                        | request::Body::AnswerPinShortcut(_)
                        | request::Body::WatchLocation(_)
                        | request::Body::ServeLanguageServices(_)
                        | request::Body::ServeBluetooth(_)
                        | request::Body::SetSystemSettings(_)
                        | request::Body::WatchGamepads(_)
                        | request::Body::ListAppWindowSettings(_)
                        | request::Body::SetAppWindowSettings(_)
                        | request::Body::ResetData(_)
                        | request::Body::GetAndroidVersions(_)
                        | request::Body::UseAndroidVersion(_)
                        | request::Body::RestartForUpdate(_)
                        | request::Body::SetRunAsArm(_)
                        | request::Body::SetAppRoot(_)
                        | request::Body::SetRootApproval(_)
                        | request::Body::SetInstallPolicy(_)
                        | request::Body::BackupNow(_)
                        | request::Body::GetBackup(_)
                        | request::Body::RestoreBackup(_)
                        | request::Body::GetBackupRecoveryKey(_)
                        | request::Body::SetBackupRecoveryKey(_)
                        | request::Body::SetBackup(_)
                        | request::Body::GetKeyProtection(_)
                        | request::Body::WatchPasskeys(_)
                        | request::Body::ReportPasskeyCeremony(_)
                        | request::Body::ReportTouchGestures(_)
                        | request::Body::ReportDevicePort(_)
                        | request::Body::ReportGraphics(_)
                        | request::Body::GrowGraphicsMemory(_)
                        | request::Body::ShrinkGraphicsMemory(_)
                        | request::Body::ListGraphicsMemory(_)
                        | request::Body::GrowGraphicsTable(_)
                        | request::Body::ShrinkGraphicsTable(_)
                        | request::Body::WatchGeocoding(_)
                        | request::Body::ReportGeocode(_)
                        | request::Body::WatchShares(_)
                        | request::Body::ReportShare(_)
                        | request::Body::WatchAppAudio(_)
                        | request::Body::SetAppVolume(_)
                        | request::Body::ListGamepads(_)
                        | request::Body::SetGamepadAndroid(_)
                        | request::Body::TestGamepadRumble(_)
                        | request::Body::ListKeyMaps(_)
                        | request::Body::SetKeyMap(_)
                        | request::Body::WatchKeyMaps(_)
                        | request::Body::WatchGamepadList(_)
                        | request::Body::PressKeys(_)
                        | request::Body::AnswerWindowKeys(_)
                        | request::Body::RequestTaskFrame(_) => unreachable!("answered above"),
                    }
                    status(android.as_ref())
                }
            },
        };
        Response {
            id: request.id,
            body: Some(body),
        }
    }
}

impl HostApiService {
    /// Logs that the resize went to Android: each size when detail is on, and otherwise the
    /// end of a drag, at most a few times a second.
    fn trace_resize(&self, resize: &types::ResizeTask, started: Instant) {
        let now = Instant::now();
        let size = (resize.width, resize.height);
        let mut detail = format!(
            "live={} took={}",
            resize.live,
            resize_trace::millis(now.saturating_duration_since(started))
        );
        let wall = resize_trace::wall_now();
        let mut trace = self.resize_trace.lock().unwrap_or_else(|e| e.into_inner());
        if resize.live {
            trace.live_sent(resize.task_id, size, now);
        } else if let Some(since) = trace.since_live(resize.task_id, size, now) {
            detail.push_str(&format!(" since_live={}", resize_trace::millis(since)));
        }
        let line = if trace.detailed() {
            trace.stage(
                resize.task_id,
                "service.forwarded",
                size,
                &detail,
                now,
                wall,
            )
        } else if !resize.live {
            trace.summary(
                resize.task_id,
                "service.forwarded",
                size,
                &detail,
                now,
                wall,
            )
        } else {
            None
        };
        if let Some(line) = line {
            eprintln!("local API: {line}");
        }
    }

    fn request(&self, peer: &Peer, request: TaskRequest) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.request(request) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// What the memory of `user`'s Android is now: the guest's report, after asking it for a
    /// new one and waiting at most the service's memory wait for it, and the host's processes
    /// as the platform measures them. The wait ends as soon as the report comes: it sleeps on
    /// [`UserAndroid::ring_on_memory_change`], not on a timer.
    pub fn memory_of(&self, user: &str, android: &dyn UserAndroid) -> MemorySnapshot {
        let before = android.guest_memory().map(|report| report.age);
        let bell = Bell::new();
        android.ring_on_memory_change(&bell);
        if android.request_guest_memory().is_ok() {
            let deadline = Instant::now() + self.memory_wait;
            let mut seen = 0;
            loop {
                let now = android.guest_memory().map(|report| report.age);
                // A report younger than the one before arrived since the request.
                if now.is_some_and(|age| before.is_none_or(|age_before| age < age_before)) {
                    break;
                }
                if Instant::now() >= deadline || !bell.wait_until(&mut seen, Some(deadline)) {
                    break;
                }
            }
        }
        // Let go by the Android at its next ring.
        bell.close();
        self.last_memory_of(user, android)
    }

    /// What the memory of `user`'s Android is now, with the guest's last report as it is: what
    /// a client that follows the watch of the memory reads.
    pub fn last_memory_of(&self, user: &str, android: &dyn UserAndroid) -> MemorySnapshot {
        let vm_id = android.vm_id();
        MemorySnapshot {
            guest: android.guest_memory(),
            host: self
                .host_memory
                .as_ref()
                .map(|host| host.processes(user, vm_id.as_deref()))
                .unwrap_or_default(),
        }
    }

    fn update_program(&self, peer: &Peer) -> response::Body {
        let Some(program) = &self.program else {
            return error(
                ErrorCode::UpdateFailed,
                "this service does not update DSA; install the new version by hand".into(),
            );
        };
        eprintln!("local API: {} asked to update DSA now", peer.user);
        match program.update_now() {
            Ok(update) => response::Body::ProgramUpdate(types::ProgramUpdate {
                installing: update.installing.unwrap_or_default(),
                detail: update.detail,
            }),
            Err(why) => error(ErrorCode::UpdateFailed, why),
        }
    }
}

impl HostApiService {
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
        peer: &Peer,
        store: &dyn SettingsStore,
        guest: Option<GuestArmTranslation>,
    ) -> Result<ArmTranslationStatus, String> {
        let package = store.arm_translation(&peer.user)?;
        let enabled = store.get(&peer.user)?.arm_translation;
        let default = self
            .default_arm_translation
            .as_ref()
            .and_then(|source| source(&peer.user));
        let translator = arm_translation::choose(package.as_ref(), default.as_ref(), enabled);
        let guest = guest
            .or_else(|| {
                self.androids
                    .android(&peer.user)
                    .ok()
                    .and_then(|android| android.arm_translation())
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

    fn get_arm_translation(&self, peer: &Peer) -> response::Body {
        let Some((store, _)) = &self.settings else {
            return Self::no_settings();
        };
        match self.arm_translation_status(peer, &**store, None) {
            Ok(status) => response::Body::ArmTranslation(status.to_wire()),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Removes the caller's ARM translation package: from their add-on disk and their settings,
    /// so no later boot uses it, and from their Android's disk when a DSA from before the
    /// add-on disk left it there and Android runs.
    fn remove_arm_translation(&self, peer: &Peer) -> response::Body {
        let Some((store, _)) = &self.settings else {
            return Self::no_settings();
        };
        let _change = self.addon_change.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(disk) = self.addon_disk(&peer.user) {
            if let Err(why) = disk.remove(Addon::ArmTranslation) {
                return error(ErrorCode::Unavailable, why);
            }
        }
        if let Err(why) = store.set_arm_translation(&peer.user, None) {
            return error(ErrorCode::Unavailable, why);
        }
        eprintln!("arm translation: {} removed their package", peer.user);
        let guest = self.remove_left_image(&peer.user, Addon::ArmTranslation);
        let guest = guest.and_then(|()| {
            self.androids
                .android(&peer.user)
                .ok()
                .and_then(|android| android.arm_translation())
        });
        match self.arm_translation_status(peer, &**store, guest) {
            Ok(status) => response::Body::ArmTranslation(status.to_wire()),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Has `user`'s running Android delete the image of `addon` that a DSA from before the
    /// add-on disk left on its disk, if it has one. `None` when Android is not running or did
    /// not answer; the image then goes at a later boot that reaches the desktop.
    fn remove_left_image(&self, user: &str, addon: Addon) -> Option<()> {
        let android = self.androids.android(user).ok()?;
        if !matches!(
            android.state(),
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) {
            return None;
        }
        let removed = match addon {
            Addon::Gapps => android.remove_gapps().map(|_| ()),
            Addon::ArmTranslation => android.remove_arm_translation().map(|_| ()),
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
        peer: &Peer,
        store: &dyn SettingsStore,
    ) -> Result<WidevineStatus, String> {
        let package = store.widevine(&peer.user)?;
        let disk = self.addon_disk(&peer.user).ok();
        let on_disk = disk
            .as_ref()
            .is_some_and(|disk| disk.holds(Addon::Widevine));
        let running = self
            .androids
            .android(&peer.user)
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

    fn widevine_answer(&self, peer: &Peer, store: &dyn SettingsStore) -> response::Body {
        match self.widevine_status(peer, store) {
            Ok(status) => response::Body::Widevine(widevine_to_wire(&status)),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    fn get_widevine(&self, peer: &Peer) -> response::Body {
        let Some((store, _)) = &self.settings else {
            return Self::no_settings();
        };
        self.widevine_answer(peer, &**store)
    }

    /// Removes the caller's Widevine module: from their add-on disk and their settings, so
    /// Android's next start goes without it and removes the device certificates it kept.
    fn remove_widevine(&self, peer: &Peer) -> response::Body {
        let Some((store, _)) = &self.settings else {
            return Self::no_settings();
        };
        let _change = self.addon_change.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(disk) = self.addon_disk(&peer.user) {
            if let Err(why) = disk.remove(Addon::Widevine) {
                return error(ErrorCode::Unavailable, why);
            }
        }
        if let Err(why) = store.set_widevine(&peer.user, None) {
            return error(ErrorCode::Unavailable, why);
        }
        eprintln!("widevine: {} removed Widevine", peer.user);
        self.widevine_answer(peer, &**store)
    }

    /// Answers an InstallWidevine request: refuses a module whose description does not fit the
    /// caller's Android, else takes the APEX the client sends after Done, checks it is
    /// Widevine's as described, and puts it, unchanged, on the caller's add-on disk. Once it is
    /// there the module is recorded with the caller's settings, and the service answers again
    /// with where Widevine stands. The connection ends with the install. Android need not run:
    /// the module is used from its next start.
    fn install_widevine(
        &self,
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
        let Some((store, _)) = &self.settings else {
            return refuse(connection, Self::no_settings());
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
        let _change = self.addon_change.lock().unwrap_or_else(|e| e.into_inner());
        let digest = <sha2::Sha256 as sha2::Digest>::digest(&image);
        let installed = disk.install(
            Addon::Widevine,
            image.len() as u64,
            Some(digest.as_slice()),
            &mut &image[..],
        );
        let body = match installed {
            Ok(()) => match store.set_widevine(&peer.user, Some(&package)) {
                Ok(()) => self.widevine_answer(peer, &**store),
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
        let Some((store, _)) = &self.settings else {
            return refuse(connection, Self::no_settings());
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
        let _change = self.addon_change.lock().unwrap_or_else(|e| e.into_inner());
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
                    let _ = self.remove_left_image(&peer.user, Addon::ArmTranslation);
                    match self.arm_translation_status(peer, &**store, None) {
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
        peer: &Peer,
        store: &dyn SettingsStore,
        guest: Option<GuestGapps>,
    ) -> Result<GappsStatus, String> {
        let package = store.gapps(&peer.user)?;
        let on_disk = self.on_addon_disk(&peer.user, Addon::Gapps);
        let guest = guest
            .or_else(|| {
                self.androids
                    .android(&peer.user)
                    .ok()
                    .and_then(|android| android.gapps())
            })
            .map(|guest| GuestGapps {
                installed: on_disk,
                ..guest
            });
        // Whether the image cannot be made again now: this service cannot download, or tried
        // and could not (it tries again later).
        let not_made = self.gapps.is_none()
            || self
                .gapps_rebuild_failed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&peer.user);
        // An image replaced while this VM runs applies only once it starts again, even when
        // this boot has Google's apps laid over already.
        let replaced = guest.is_some()
            && self.gapps_replaced_in_this_boot(&peer.user)
            && package.as_ref().is_some_and(|package| !package.outdated());
        Ok(GappsStatus {
            restart_needed: gapps::restart_needed(package.as_ref(), guest.as_ref()) || replaced,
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
            guest,
        })
    }

    /// The VM `user`'s Android runs in now, if it runs and says.
    fn running_vm(&self, user: &str) -> Option<String> {
        self.androids
            .android(user)
            .ok()
            .and_then(|android| android.vm_id())
            .filter(|id| !id.is_empty())
    }

    /// Takes note that `user`'s Google apps image was just replaced, while the VM their Android
    /// runs in now (if any) goes on with the one it started with.
    fn note_gapps_replaced(&self, user: &str) {
        let mut replaced = self
            .gapps_replaced
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match self.running_vm(user) {
            Some(vm) => {
                replaced.insert(user.to_string(), vm);
            }
            None => {
                replaced.remove(user);
            }
        }
    }

    /// Whether `user`'s Google apps image was replaced while the VM their Android runs in now
    /// was running.
    fn gapps_replaced_in_this_boot(&self, user: &str) -> bool {
        let replaced = self
            .gapps_replaced
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        replaced
            .get(user)
            .is_some_and(|vm| self.running_vm(user).as_deref() == Some(vm.as_str()))
    }

    /// Does what `user`'s Android, which has just reached its desktop, needs done for its
    /// add-ons: [`gapps_upkeep`](Self::gapps_upkeep) and
    /// [`arm_translation_upkeep`](Self::arm_translation_upkeep). `false` when it is to be tried
    /// again.
    fn addon_upkeep(self: &Arc<Self>, user: &str) -> bool {
        let gapps = self.gapps_upkeep(user);
        let translation = self.arm_translation_upkeep(user);
        gapps && translation
    }

    /// Does what `user`'s Android, which has just reached its desktop, needs done for the Google
    /// apps ([`gapps::upkeep`]): moves an image a DSA from before the add-on disk left on the
    /// Android disk onto the add-on disk, removes an image of no more use from the Android disk,
    /// and starts making an image that is of an older format, lost, or holds Google Play services
    /// that do not work again, from the newest builds downloaded again, on a thread of its own
    /// ([`start_gapps_rebuild`](Self::start_gapps_rebuild)). `false` when it is to be tried
    /// again: another change is being made, or the guest has not said yet where its Google apps
    /// stand.
    fn gapps_upkeep(self: &Arc<Self>, user: &str) -> bool {
        let Some((store, _)) = &self.settings else {
            return true;
        };
        let _change = match self.addon_change.try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(held)) => held.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };
        let Ok(android) = self.androids.android(user) else {
            return true;
        };
        if android.state() != SessionState::Active {
            return false;
        }
        let Some(guest) = android.gapps() else {
            return false;
        };
        let installed = match store.gapps(user) {
            Ok(installed) => installed,
            Err(why) => {
                eprintln!("gapps: {user}'s Google apps are not known ({why})");
                return true;
            }
        };
        let disk = self.addon_disk(user);
        let on_disk = disk.as_ref().is_ok_and(|disk| disk.holds(Addon::Gapps));
        // Nothing is kept once an image is made: making it again downloads the newest builds
        // for the Android the guest runs.
        let target = gapps::Target::for_guest(guest.sdk, &guest.abi);
        let can_rebuild = self.gapps.is_some() && target.is_ok();
        let remove_left = || {
            if guest.left_on_data {
                remove_gapps_left_on_data(user, &*android);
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
                self.start_gapps_rebuild(user, package.clone(), *target);
            }
        };
        match gapps::upkeep(installed.as_ref(), &guest, on_disk, can_rebuild) {
            gapps::Upkeep::Nothing => {}
            gapps::Upkeep::RemoveImage => remove_left(),
            gapps::Upkeep::MoveImage => match &disk {
                Ok(disk) => {
                    if self.move_left_image(user, Addon::Gapps, disk, &*android) {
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

    /// Does what `user`'s Android, which has just reached its desktop, needs done for their
    /// ARM translation package ([`arm_translation::upkeep`]): moves an image a DSA from before
    /// the add-on disk left on the Android disk onto the add-on disk, removes an image of no
    /// more use from the Android disk, and forgets a package whose image is gone, so Android
    /// uses the default translator again. `false` when it is to be tried again.
    fn arm_translation_upkeep(&self, user: &str) -> bool {
        let Some((store, _)) = &self.settings else {
            return true;
        };
        let Ok(disk) = self.addon_disk(user) else {
            return true;
        };
        let _change = match self.addon_change.try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(held)) => held.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };
        let Ok(android) = self.androids.android(user) else {
            return true;
        };
        if android.state() != SessionState::Active {
            return false;
        }
        let Some(guest) = android.arm_translation() else {
            return false;
        };
        let installed = match store.arm_translation(user) {
            Ok(installed) => installed,
            Err(why) => {
                eprintln!("arm translation: {user}'s package is not known ({why})");
                return true;
            }
        };
        let remove_left = || match android.remove_arm_translation() {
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
                if self.move_left_image(user, Addon::ArmTranslation, &disk, &*android) {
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
        android: &dyn UserAndroid,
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

    /// Starts making `user`'s Google apps image again for their installed `package` on a thread
    /// of its own ([`rebuild_gapps_apart`]), from the newest builds for `target` downloaded
    /// again. That takes minutes, so it never runs on the thread that looks after every user's
    /// add-ons, and it holds no lock while it downloads: other users' upkeep, installs and
    /// removals go on meanwhile. How it ends is noted for the status and later boots
    /// ([`gapps_rebuild_failed`](Self::gapps_rebuild_failed)).
    fn start_gapps_rebuild(
        self: &Arc<Self>,
        user: &str,
        package: GappsPackage,
        target: gapps::Target,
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
        let service = Arc::downgrade(self);
        let who = user.to_string();
        let spawned = thread::Builder::new()
            .name("dsa-gapps-rebuild".into())
            .spawn(move || {
                let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    rebuild_gapps_apart(&service, &who, &package, target)
                }))
                .unwrap_or_else(|_| {
                    eprintln!("gapps: making {who}'s Google apps image again failed unexpectedly");
                    GappsRebuildEnd::Refused
                });
                if let Some(service) = service.upgrade() {
                    let mut failed = service
                        .gapps_rebuild_failed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    match end {
                        GappsRebuildEnd::Made | GappsRebuildEnd::Left => {
                            failed.remove(&who);
                        }
                        GappsRebuildEnd::Refused => {
                            failed.insert(who.clone(), GappsRebuildFailed::Refused);
                        }
                    }
                    drop(failed);
                    service
                        .gapps_rebuilding
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&who);
                    service.gapps_rebuild_told.ring();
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
                self.note_gapps_replaced(user);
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

    fn get_gapps(&self, peer: &Peer) -> response::Body {
        let Some((store, _)) = &self.settings else {
            return Self::no_settings();
        };
        match self.gapps_status(peer, &**store, None) {
            Ok(status) => response::Body::Gapps(status.to_wire()),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Removes the caller's Google apps: from their settings and their add-on disk, so no later
    /// boot lays them over the system, then, when a DSA from before the add-on disk left the
    /// image on their Android's disk, from there too while Android runs and answers. An Android
    /// that is stopped, still starting, or cannot finish starting (as one whose Google apps stop
    /// it at every boot) loses that copy at its next boot that reaches the desktop
    /// ([`gapps::Upkeep::RemoveImage`]).
    fn remove_gapps(&self, peer: &Peer) -> response::Body {
        let Some((store, _)) = &self.settings else {
            return Self::no_settings();
        };
        let _change = self.addon_change.lock().unwrap_or_else(|e| e.into_inner());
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
        eprintln!("gapps: {} removed Google Play", peer.user);
        if let Ok(android) = self.androids.android(&peer.user) {
            let state = android.state();
            if !matches!(
                state,
                SessionState::Active
                    | SessionState::Dozing
                    | SessionState::Frozen
                    | SessionState::Stopped
            ) {
                eprintln!(
                    "gapps: {}'s Android is {state}; its next start goes without Google's apps",
                    peer.user
                );
            }
        }
        let guest = self
            .remove_left_image(&peer.user, Addon::Gapps)
            .and_then(|()| {
                self.androids
                    .android(&peer.user)
                    .ok()
                    .and_then(|android| android.gapps())
            });
        match self.gapps_status(peer, &**store, guest) {
            Ok(status) => response::Body::Gapps(status.to_wire()),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Answers an InstallGapps request: finds the build for the Android the caller runs,
    /// downloads and checks it, makes its image and puts that on the caller's add-on disk,
    /// answering with GappsProgress on the way. Once the disk has the image the build is
    /// recorded with the caller's settings, and the last answer says where Google Play stands.
    /// A build that is refused leaves the settings as they were. The connection ends with the
    /// install.
    fn install_gapps(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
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
        let Some((store, _)) = &self.settings else {
            return refuse(connection, Self::no_settings());
        };
        // The organization's policy is checked first, as every host orders it
        // (`alt_stores::google_play_install_blocked`); microG is checked once Android runs.
        if !store.locks().google_play_allowed() {
            let why = alt_stores::Block::OrganizationGooglePlay.reason();
            return refuse(connection, error(ErrorCode::NotAllowed, why));
        }
        let Some(source) = &self.gapps else {
            let why = "this service cannot download Google Play; update DSA".to_string();
            return refuse(connection, error(ErrorCode::Unavailable, why));
        };
        let disk = match self.addon_disk(&peer.user) {
            Ok(disk) => disk,
            Err(why) => return refuse(connection, error(ErrorCode::Unavailable, why)),
        };
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return refuse(connection, error(ErrorCode::Unavailable, why)),
        };
        let state = android.state();
        if !matches!(
            state,
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) {
            let why = format!("Android is {state}; start it and install Google Play again");
            return refuse(connection, error(ErrorCode::NotRunning, why));
        }
        // microG takes Google Play's package names, so Google Play is not installed beside it.
        // The agent sees each package's own signature, which tells microG from Google's apps.
        let play = match play_packages(&*android) {
            Ok(play) => play,
            Err(TaskRequestError::NotRunning(why)) => {
                return refuse(connection, error(ErrorCode::NotRunning, why))
            }
            Err(TaskRequestError::Failed(why)) => {
                return refuse(connection, error(ErrorCode::Unavailable, why))
            }
        };
        if let Some(block) = alt_stores::google_play_install_blocked(true, &play) {
            let why = block.reason();
            eprintln!("gapps: refused Google Play for {}: {why}", peer.user);
            return refuse(connection, error(ErrorCode::InstallRefused, why));
        }
        let Some(guest) = android.gapps() else {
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
            "gapps: {} is installing Google Play for {} Android at API level {}",
            peer.user, target.arch, target.sdk
        );
        let _change = self.addon_change.lock().unwrap_or_else(|e| e.into_inner());
        let prepared = source.prepare(&peer.user, &target, &mut |progress| {
            answer(
                &mut *connection,
                response::Body::GappsProgress(gapps_progress_to_wire(progress)),
            )
        });
        let prepared = match prepared {
            Ok(prepared) => prepared,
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
                    self.note_gapps_replaced(&peer.user);
                    self.gapps_rebuild_failed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&peer.user);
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
                        "gapps: {} installed LiteGapps {} {} for Android {}{services} ({files} \
                         files, {allowlisted} privileged permissions allowlisted beside \
                         LiteGapps' own lists); what was downloaded is deleted",
                        peer.user, package.variant, package.version, package.android_version
                    );
                    // A copy an older DSA left on the Android disk is of no more use.
                    if guest.left_on_data {
                        let _ = self.remove_left_image(&peer.user, Addon::Gapps);
                    }
                    match self.gapps_status(peer, &**store, None) {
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

    /// The caller's device identity, after replacing it with `wanted` when there is one.
    fn device_identity(
        &self,
        peer: &Peer,
        wanted: Option<types::DeviceIdentity>,
    ) -> response::Body {
        let Some((store, build)) = &self.identities else {
            return Self::no_settings();
        };
        let chosen = match wanted {
            Some(wanted) => {
                match store.set(&peer.user, &crate::device_identity::from_wire(wanted)) {
                    Ok(chosen) => chosen,
                    Err(why) => return error(ErrorCode::InvalidSetting, why),
                }
            }
            None => match store.get(&peer.user) {
                Ok(chosen) => chosen,
                Err(why) => return error(ErrorCode::Unavailable, why),
            },
        };
        let computer = match &self.computer {
            Some(read) => read().identity(),
            None => crate::computer_identity::ComputerIdentity::dsa(),
        };
        let report = IdentityReport::new(&chosen, build(&peer.user).as_ref(), &computer);
        response::Body::DeviceIdentity(crate::device_identity::report_to_wire(&report))
    }

    /// Answers with the caller's window settings for every app, after replacing one app's
    /// when `set` carries them.
    fn app_window_settings(
        &self,
        peer: &Peer,
        set: Option<types::AppWindowSettings>,
    ) -> response::Body {
        let Some((store, _)) = &self.settings else {
            return Self::no_settings();
        };
        let mut apps = match store.app_windows(&peer.user) {
            Ok(apps) => apps,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        if let Some(set) = set {
            let checked = AppWindowSettings::from_wire(&set)
                .checked()
                .and_then(|app| app_windows::replace(&apps, app));
            let replaced = match checked {
                Ok(replaced) => replaced,
                Err(why) => return error(ErrorCode::InvalidSetting, why),
            };
            if let Err(why) = store.set_app_windows(&peer.user, &replaced) {
                return error(ErrorCode::Unavailable, why);
            }
            self.settings_saves.saved();
            eprintln!(
                "local API: {} changed the window settings of {}",
                peer.user, set.package_name
            );
            apps = replaced;
        }
        // Every app without its own choice follows the user's, so a window manager reads both
        // in one answer.
        let defaults = store
            .get(&peer.user)
            .map(|settings| settings.app_full_screen)
            .unwrap_or_default();
        response::Body::AppWindowSettings(types::AppWindowSettingsList {
            apps: apps.iter().map(AppWindowSettings::to_wire).collect(),
            defaults: Some(defaults.to_wire()),
        })
    }

    fn no_settings() -> response::Body {
        error(
            ErrorCode::Unavailable,
            "this service keeps no settings; update the service".into(),
        )
    }

    /// Reports the Android version, after choosing `chosen` when there is one.
    fn android_versions(
        &self,
        peer: &Peer,
        chosen: Option<types::UseAndroidVersion>,
    ) -> response::Body {
        use crate::update::versions::{Channel, ChooseError};
        let Some(versions) = &self.versions else {
            return error(
                ErrorCode::Unavailable,
                "this service does not keep Android images it can update, so the Android \
                 version cannot be chosen here"
                    .into(),
            );
        };
        let report = match chosen {
            None => versions
                .report()
                .map_err(|why| error(ErrorCode::Unavailable, why)),
            Some(_) if versions.needs_administrator() && !peer.administrator => Err(error(
                ErrorCode::NotAllowed,
                "only an administrator can choose the Android version; every user of this \
                 computer runs the same one. Run the command as an administrator."
                    .into(),
            )),
            Some(chosen) => versions
                .choose(Channel::from_wire(chosen.major), chosen.erase_data)
                .map_err(|why| match why {
                    ChooseError::Unsupported(why) => error(ErrorCode::InvalidSetting, why),
                    ChooseError::DataWouldBeLost(why) => error(ErrorCode::DataWouldBeLost, why),
                    ChooseError::Store(why) => error(ErrorCode::Unavailable, why),
                })
                .inspect(|report| {
                    // A choice of the version is a setting every watch hears of.
                    self.settings_saves.saved();
                    eprintln!(
                        "local API: {} chose Android {} (now {}, moving to {})",
                        peer.user,
                        match report.channel {
                            Channel::Latest => "latest".to_string(),
                            Channel::Major(major) => major.to_string(),
                        },
                        if report.has_image() {
                            format!("Android {}", report.android_major)
                        } else {
                            "no image".to_string()
                        },
                        report.target_major
                    )
                }),
        };
        match report {
            Ok(mut report) => {
                report.restart_pending = self
                    .androids
                    .android(&peer.user)
                    .ok()
                    .and_then(|android| android.restart_pending());
                response::Body::AndroidVersions(versions_to_wire(&report))
            }
            Err(body) => body,
        }
    }

    /// Restarts the caller's Android into the Android image that waits for it.
    fn restart_for_update(&self, peer: &Peer) -> response::Body {
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.restart_for_update() {
            Ok(Some(version)) => {
                eprintln!(
                    "local API: {} asked to restart Android into {version} now",
                    peer.user
                );
                response::Body::UpdateRestart(types::UpdateRestart {
                    detail: format!(
                        "Android restarts now into Android {version}. Its app windows close; \
                         open the apps again once it has started"
                    ),
                    version,
                })
            }
            Ok(None) => response::Body::UpdateRestart(types::UpdateRestart {
                version: String::new(),
                detail: "no downloaded Android image waits: Android is not running, or it \
                         already runs the newest image"
                    .into(),
            }),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Erases the caller's Android data: stops their Android and has the platform put a fresh
    /// data disk in place of theirs.
    fn reset_data(&self, peer: &Peer) -> response::Body {
        let Some(reset) = &self.data_reset else {
            return error(
                ErrorCode::Unavailable,
                "this service cannot reset Android's data; update the service".into(),
            );
        };
        let android = match self.androids.android(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match crate::data_reset::reset_user_data(
            android.as_ref(),
            reset.as_ref(),
            &peer.user,
            self.data_reset_wait,
        ) {
            Ok(()) => {
                // The widgets placed on the desktop were in the old data, so where their
                // windows were is forgotten too.
                let _ = self.placements.update(&peer.user, &mut |all| {
                    all.keys().map(|widget_id| (*widget_id, None)).collect()
                });
                eprintln!(
                    "local API: {} reset their Android data; the next start boots a new disk",
                    peer.user
                );
                response::Body::Done(types::Done {})
            }
            Err(why) => {
                eprintln!(
                    "local API: resetting the Android data of {}: {why}",
                    peer.user
                );
                error(ErrorCode::Unavailable, why)
            }
        }
    }

    fn get_settings(&self, peer: &Peer) -> response::Body {
        let Some((store, facts)) = &self.settings else {
            return Self::no_settings();
        };
        match store.get(&peer.user) {
            Ok(settings) => {
                let mut wire = settings_to_wire(&settings, &self.facts_now(facts));
                wire.network = self.network_now(&peer.user, &settings);
                wire.adb_auto_connect_state = self.adb_auto_connect_now(&peer.user);
                wire.adb_shell_root = self.adb_shell_root_now(&peer.user, &settings);
                wire.root_approval = store
                    .root_approval(&peer.user)
                    .unwrap_or_default()
                    .code()
                    .to_string();
                wire.root_approver_unrecorded = self.approver_unrecorded_now();
                self.install_policy_now(store.as_ref(), &mut wire);
                self.touch_gestures_now(&peer.user, &mut wire);
                self.graphics_now(&peer.user, &mut wire);
                wire.imported_certificates = self.host_certificates_now(&peer.user);
                response::Body::Settings(wire)
            }
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// What the caller's window manager last said its graphics renderer runs on, into `wire`.
    fn graphics_now(&self, user: &str, wire: &mut types::Settings) {
        let state = self.graphics_of(user);
        wire.graphics_state = state.as_str().to_string();
        wire.graphics_detail = state.detail().to_string();
    }

    /// What the window manager of `user` last said its graphics renderer runs on.
    fn graphics_of(&self, user: &str) -> GraphicsState {
        self.graphics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(user)
            .cloned()
            .unwrap_or_default()
    }

    /// The graphics memory window of the caller's running Android, when it has one.
    fn graphics_memory_of(
        &self,
        peer: &Peer,
    ) -> Option<Arc<dyn crate::graphics_memory::GraphicsMemoryHost>> {
        self.androids
            .android(&peer.user)
            .ok()
            .and_then(|android| android.graphics_memory())
    }

    /// Backs a piece of the caller's graphics memory window for its renderer, which hands it
    /// to a guest process as a grant; or says why not, and the renderer copies instead.
    fn grow_graphics_memory(&self, peer: &Peer, offset: u64, length: u64) -> response::Body {
        let grown = match self.graphics_memory_of(peer) {
            Some(memory) => memory.grow(offset, length),
            None => Err(crate::graphics_memory::PieceRefusal::NoWindow),
        };
        self.graphics_growth(peer, grown)
    }

    /// Backs the next unit of the caller's grants table for its renderer, which found every
    /// entry in use; or says why not, and the renderer copies instead.
    fn grow_graphics_table(&self, peer: &Peer, unit: u64) -> response::Body {
        let grown = match self.graphics_memory_of(peer) {
            Some(memory) => memory.grow_table(unit),
            None => Err(crate::graphics_memory::PieceRefusal::NoWindow),
        };
        self.graphics_growth(peer, grown)
    }

    /// The answer to a request to back graphics memory.
    fn graphics_growth(
        &self,
        peer: &Peer,
        grown: Result<crate::graphics_memory::Piece, crate::graphics_memory::PieceRefusal>,
    ) -> response::Body {
        use crate::graphics_memory::PieceRefusal;
        use types::GraphicsMemoryRefusal as Refusal;
        // Without a window, the detail says what refused it this boot, when something did.
        let unavailable = match &grown {
            Err(PieceRefusal::NoWindow) => self.graphics_memory_unavailable_of(peer),
            _ => None,
        };
        let growth = match grown {
            Ok(piece) => types::GraphicsMemoryGrowth {
                piece: Some(graphics_piece_to_wire(&piece)),
                refused: Refusal::Unspecified as i32,
                detail: String::new(),
            },
            Err(why) => types::GraphicsMemoryGrowth {
                piece: None,
                refused: match why {
                    PieceRefusal::Outside | PieceRefusal::Overlaps => Refusal::Outside,
                    PieceRefusal::CapReached => Refusal::CapReached,
                    PieceRefusal::CommitRefused(_) => Refusal::CommitRefused,
                    PieceRefusal::NoWindow => Refusal::NoWindow,
                    PieceRefusal::Failed(_) => Refusal::Failed,
                } as i32,
                detail: match unavailable {
                    Some(reason) => format!("{}: {reason}", why.text()),
                    None => why.text(),
                },
            },
        };
        response::Body::GraphicsMemoryGrowth(growth)
    }

    /// The caller's graphics memory window and the pieces backed in it now. Without a window,
    /// the cap the settings set still goes to the renderer when the memory goes through fixed
    /// regions: it hands them out without asking the service, so the cap is its to keep to.
    fn list_graphics_memory(&self, peer: &Peer) -> response::Body {
        let Some(memory) = self.graphics_memory_of(peer) else {
            let fixed = self
                .androids
                .android(&peer.user)
                .ok()
                .and_then(|android| android.fixed_graphics_memory());
            return response::Body::GraphicsMemoryPieces(types::GraphicsMemoryPieces {
                cap: fixed.and_then(|window| window.cap_bytes).unwrap_or(0),
                unavailable: self
                    .graphics_memory_unavailable_of(peer)
                    .unwrap_or_default(),
                ..types::GraphicsMemoryPieces::default()
            });
        };
        let window = memory.window();
        response::Body::GraphicsMemoryPieces(types::GraphicsMemoryPieces {
            window: window.window_bytes,
            cap: window.cap_bytes.unwrap_or(0),
            pieces: memory.pieces().iter().map(graphics_piece_to_wire).collect(),
            unavailable: String::new(),
            table_units: memory
                .table_pieces()
                .iter()
                .map(graphics_piece_to_wire)
                .collect(),
        })
    }

    /// Why the caller's running Android has no graphics memory window, when something refused
    /// it this boot.
    fn graphics_memory_unavailable_of(&self, peer: &Peer) -> Option<String> {
        self.androids
            .android(&peer.user)
            .ok()
            .and_then(|android| android.graphics_memory_unavailable())
    }

    /// Keeps what the caller's window manager says its graphics renderer runs on: for the
    /// settings it reports next, and to keep an Android with nothing to draw on from starting.
    fn report_graphics(&self, peer: &Peer, report: types::ReportGraphics) -> response::Body {
        let state = GraphicsState::from_wire(&report.state, &report.detail);
        let mut reports = self.graphics.lock().unwrap_or_else(|e| e.into_inner());
        if reports.get(&peer.user) != Some(&state) {
            eprintln!(
                "local API: the graphics renderer of {} runs on {}: {}",
                peer.user,
                match &state {
                    GraphicsState::Unknown => "something it does not say",
                    GraphicsState::Native(_) => "a native Vulkan driver",
                    GraphicsState::Layered(_) => "Dozen (Vulkan on Direct3D 12)",
                    GraphicsState::LayeredOnCpu(_) =>
                        "Dozen on the software Direct3D 12 device (the CPU draws)",
                    GraphicsState::Unavailable(_) => "nothing: it found no Vulkan it can use",
                },
                state.detail()
            );
        }
        reports.insert(peer.user.clone(), state);
        response::Body::Done(types::Done {})
    }

    /// The root certificates added to the computer that the caller's Android is given, as its
    /// session last read them; none when it has no Android.
    fn host_certificates_now(&self, user: &str) -> Vec<types::ImportedCertificate> {
        self.androids
            .android(user)
            .map(|android| android.host_certificates())
            .unwrap_or_default()
            .into_iter()
            .map(|certificate| types::ImportedCertificate {
                subject: certificate.subject,
                issuer: certificate.issuer,
                source: certificate.source,
                location: certificate.location,
                sha256: certificate.sha256,
                not_after: certificate.not_after,
            })
            .collect()
    }

    /// What the caller's window manager last said about the host's touch gestures, into
    /// `wire`.
    fn touch_gestures_now(&self, user: &str, wire: &mut types::Settings) {
        let reports = self
            .touch_gestures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let state = reports.get(user).cloned().unwrap_or_default();
        wire.touch_gestures_state = state.as_str().to_string();
        wire.touch_gestures_problem = state.problem().to_string();
    }

    /// Keeps what the caller's window manager says about the host's touch gestures, for the
    /// settings it reports next.
    fn report_touch_gestures(
        &self,
        peer: &Peer,
        report: types::ReportTouchGestures,
    ) -> response::Body {
        let state = TouchGesturesState::from_wire(&report.state, &report.problem);
        let mut reports = self
            .touch_gestures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if reports.get(&peer.user) != Some(&state) {
            match &state {
                TouchGesturesState::Failed(problem) => eprintln!(
                    "local API: the window manager of {} cannot turn the host's touch gestures \
                     off: {problem}",
                    peer.user
                ),
                other => eprintln!(
                    "local API: the window manager of {} says the host's touch gestures are {}",
                    peer.user,
                    if other.as_str().is_empty() {
                        "unknown"
                    } else {
                        other.as_str()
                    }
                ),
            }
        }
        reports.insert(peer.user.clone(), state);
        response::Body::Done(types::Done {})
    }

    /// Where adb auto-connect stands for the caller's Android, or off when it has none.
    fn adb_auto_connect_now(&self, user: &str) -> String {
        self.androids
            .android(user)
            .map_or(AutoConnectState::Off, |android| {
                android.adb_auto_connect_state()
            })
            .as_str()
            .to_string()
    }

    /// The caller's network as the platform reports it, or "off" when it cannot say (no
    /// Android is running, so there is no network yet), with who answers its DNS queries.
    fn network_now(&self, user: &str, settings: &Settings) -> Option<types::NetworkStatus> {
        let source = self.network.as_ref()?;
        let mut status = source(user, settings).unwrap_or_else(NetworkStatus::off);
        if status.mode != NetworkStatus::OFF && status.dns_resolver.is_empty() {
            let answered = self
                .androids
                .android(user)
                .ok()
                .and_then(|android| android.dns_answered_by_host());
            status.dns_resolver = match answered {
                Some(true) => NetworkStatus::DNS_HOST.into(),
                Some(false) => NetworkStatus::DNS_NETWORK.into(),
                None => String::new(),
            };
        }
        Some(status.to_wire())
    }

    fn set_settings(&self, peer: &Peer, set: types::SetSettings) -> response::Body {
        let Some((store, facts)) = &self.settings else {
            return Self::no_settings();
        };
        let Some(wanted) = set.settings else {
            return error(
                ErrorCode::InvalidSetting,
                "the request carries no settings".into(),
            );
        };
        let wanted = Settings {
            render_gpu: wanted.render_gpu,
            freeze: wanted.freeze,
            clipboard: wanted.clipboard,
            stop_without_asking: wanted.stop_without_asking,
            links_in_android: wanted.links_in_android,
            memory_limit_mb: wanted.memory_limit_mb,
            program_updates: wanted.program_updates,
            prerelease_updates: wanted.prerelease_updates,
            image_updates: wanted.image_updates,
            input_trace: wanted.input_trace,
            resize_trace: wanted.resize_trace,
            root_elevation: wanted.root_elevation,
            developer_mode: wanted.developer_mode,
            adb_auto_connect: wanted.adb_auto_connect,
            arm_translation: wanted.arm_translation,
            file_sharing: wanted.file_sharing,
            shared_folders: wanted.shared_folders,
            advanced_networking: wanted.advanced_networking,
            touch_gestures_off: wanted.touch_gestures_off,
            image_auto_restart: wanted.image_auto_restart,
            host_certificates: wanted.host_certificates,
            app_full_screen: app_full_screen_from_wire(
                wanted.app_fullscreen,
                wanted.app_immersive,
                wanted.app_top_edge_reveal,
            ),
            // A client older than the setting sends none, which keeps what the user chose.
            vulkan_driver: if wanted.vulkan_driver.trim().is_empty() {
                store
                    .get(&peer.user)
                    .map(|current| current.vulkan_driver)
                    .unwrap_or_else(|_| crate::settings::VULKAN_DRIVERS[0].to_string())
            } else {
                wanted.vulkan_driver
            },
            adb_port: match u16::try_from(wanted.adb_port) {
                Ok(port) => port,
                Err(_) => {
                    return error(
                        ErrorCode::InvalidSetting,
                        format!(
                            "the adb port {} is not a TCP port; use one from 1 to 65535",
                            wanted.adb_port
                        ),
                    )
                }
            },
        };
        // What the organization's policy decides is not the caller's to change, whoever asks.
        if let Some(why) = crate::org_policy::settings_refusal(&self.org_policy_now(), &wanted) {
            return error(ErrorCode::NotAllowed, why);
        }
        // The update and trace settings apply to every user of the machine, so only an
        // administrator may change them; the caller's own settings are theirs to change.
        let machine = store.machine();
        let changed: Vec<&str> = [
            (
                "program updates",
                wanted.program_updates != machine.program_updates,
            ),
            (
                "pre-release updates",
                wanted.prerelease_updates != machine.prerelease_updates,
            ),
            (
                "image updates",
                wanted.image_updates != machine.image_updates,
            ),
            ("input trace", wanted.input_trace != machine.input_trace),
            ("resize trace", wanted.resize_trace != machine.resize_trace),
            (
                "root elevation",
                wanted.root_elevation != machine.root_elevation,
            ),
        ]
        .into_iter()
        .filter_map(|(name, changed)| changed.then_some(name))
        .collect();
        if !changed.is_empty() && !peer.administrator {
            return error(
                ErrorCode::NotAllowed,
                format!(
                    "only an administrator can change this setting ({}); it applies to every \
                     user of this computer. Run the command as an administrator.",
                    changed.join(", ")
                ),
            );
        }
        match store.set(&peer.user, &wanted) {
            Ok(settings) => {
                // Saved, whatever follows: the window managers read them again.
                self.settings_saves.saved();
                // The caller's Android follows the freeze, clipboard, link and developer mode
                // settings at once.
                if let Ok(android) = self.androids.android(&peer.user) {
                    android.freeze_when_idle(settings.freeze);
                    android.share_clipboard(settings.clipboard);
                    android.links_in_android(settings.links_in_android);
                    android.share_folders(settings.file_sharing, settings.shared_folders.clone());
                    android.adb_auto_connect(settings.adb_auto_connect);
                    android.image_auto_restart(settings.image_auto_restart);
                    android.trust_host_certificates(settings.host_certificates);
                    crate::root_elevation::apply(android.as_ref(), store.as_ref(), &peer.user);
                    if let Err(why) =
                        android.developer_mode(settings.developer_mode, settings.adb_port)
                    {
                        // Kept as chosen, so it applies when the port is free again (the
                        // next start of the service), but the caller learns why adb cannot
                        // connect now.
                        eprintln!("local API: developer mode for {}: {why}", peer.user);
                        return error(ErrorCode::InvalidSetting, why);
                    }
                }
                if settings.resize_trace != machine.resize_trace {
                    *self.resize_trace.lock().unwrap_or_else(|e| e.into_inner()) =
                        ResizeTrace::new(settings.resize_trace, Instant::now());
                }
                eprintln!(
                    "local API: {} changed the settings: render GPU {}, Vulkan driver {}, \
                     freeze {}, clipboard \
                     {}, links in Android {}, program updates {} ({} channel), image updates \
                     {}, input trace {}, resize trace {}, developer mode {} (adb port {}, \
                     auto-connect {}), file sharing {} ({}), advanced networking {}, touch \
                     gestures off in task windows {}, image auto-restart {}, host certificates {}, \
                     app full screen on the {} (bars hidden alone: on the {}), full screen \
                     title bar at the top edge {}",
                    peer.user,
                    settings.render_gpu,
                    settings.vulkan_driver,
                    on_off(settings.freeze),
                    on_off(settings.clipboard),
                    on_off(settings.links_in_android),
                    on_off(settings.program_updates),
                    crate::update::program::ReleaseChannel::from_prereleases(
                        settings.prerelease_updates
                    ),
                    on_off(settings.image_updates),
                    on_off(settings.input_trace),
                    on_off(settings.resize_trace),
                    on_off(settings.developer_mode),
                    settings.adb_port,
                    on_off(settings.adb_auto_connect),
                    on_off(settings.file_sharing),
                    settings.shared_folders.join(", "),
                    on_off(settings.advanced_networking),
                    on_off(settings.touch_gestures_off),
                    on_off(settings.image_auto_restart),
                    on_off(settings.host_certificates),
                    settings.app_full_screen.fullscreen.name(),
                    settings.app_full_screen.immersive.name(),
                    on_off(settings.app_full_screen.top_edge_reveal)
                );
                if settings.root_elevation != machine.root_elevation {
                    // The switch is the computer's, so every user's Android follows it. The
                    // feature is set up at boot (the kernel hook and the guest relay), so
                    // turning it on applies from the next start of Android; turning it off
                    // hides su from every app of a running Android at once.
                    let mut users = self.androids.existing();
                    if !users.iter().any(|(user, _)| *user == peer.user) {
                        if let Ok(android) = self.androids.android(&peer.user) {
                            users.push((peer.user.clone(), android));
                        }
                    }
                    for (user, android) in &users {
                        crate::root_elevation::apply(android.as_ref(), store.as_ref(), user);
                    }
                    eprintln!(
                        "local API: {} turned root elevation {} ({})",
                        peer.user,
                        on_off(settings.root_elevation),
                        if settings.root_elevation {
                            "it applies from the next start of Android"
                        } else {
                            "su is hidden from every app of a running Android now"
                        }
                    );
                }
                let mut wire = settings_to_wire(&settings, &self.facts_now(facts));
                wire.network = self.network_now(&peer.user, &settings);
                wire.adb_auto_connect_state = self.adb_auto_connect_now(&peer.user);
                wire.adb_shell_root = self.adb_shell_root_now(&peer.user, &settings);
                wire.root_approval = store
                    .root_approval(&peer.user)
                    .unwrap_or_default()
                    .code()
                    .to_string();
                wire.root_approver_unrecorded = self.approver_unrecorded_now();
                self.install_policy_now(store.as_ref(), &mut wire);
                self.touch_gestures_now(&peer.user, &mut wire);
                self.graphics_now(&peer.user, &mut wire);
                wire.imported_certificates = self.host_certificates_now(&peer.user);
                response::Body::Settings(wire)
            }
            Err(why) => error(ErrorCode::InvalidSetting, why),
        }
    }
}

/// The full screen choices for every app a local API message carries; a part left to the
/// default is DSA's default for it.
fn app_full_screen_from_wire(
    fullscreen: i32,
    immersive: i32,
    top_edge_reveal: bool,
) -> FullScreenDefaults {
    FullScreenDefaults {
        fullscreen: FullScreenPlace::from_wire(fullscreen),
        immersive: FullScreenPlace::from_wire(immersive),
        top_edge_reveal,
    }
    .resolved()
}

/// Now as an ISO 8601 UTC stamp, as the root approval log writes times.
fn now_stamp() -> String {
    resize_trace::utc_stamp(
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap_or_default(),
    )
}

/// Has `android` (the Android of `user`) follow what the organization's policy and the
/// settings in `store` decide now: the install policy, root elevation, and developer mode with
/// adb. Called for every running Android when the organization's policy changes.
fn apply_managed(android: &dyn UserAndroid, store: &dyn SettingsStore, user: &str) {
    crate::install_policy::apply(android, store);
    crate::root_elevation::apply(android, store, user);
    match store.get(user) {
        Ok(settings) => {
            if let Err(why) = android.developer_mode(settings.developer_mode, settings.adb_port) {
                eprintln!("organization policy: developer mode for {user}: {why}");
            }
        }
        Err(why) => eprintln!("organization policy: the settings of {user}: {why}"),
    }
}

fn on_off(value: bool) -> &'static str {
    if value {
        "on"
    } else {
        "off"
    }
}

fn identity_report(body: response::Body) -> Result<IdentityReport, ClientError> {
    match body {
        response::Body::DeviceIdentity(report) => {
            Ok(crate::device_identity::report_from_wire(report))
        }
        _ => Err(ClientError::Malformed(
            "expected the device identity".into(),
        )),
    }
}

fn settings_to_wire(settings: &Settings, facts: &ServiceFacts) -> types::Settings {
    types::Settings {
        render_gpu: settings.render_gpu.clone(),
        freeze: settings.freeze,
        links_in_android: settings.links_in_android,
        memory_limit_mb: settings.memory_limit_mb,
        program_updates: settings.program_updates,
        prerelease_updates: settings.prerelease_updates,
        image_updates: settings.image_updates,
        clipboard: settings.clipboard,
        stop_without_asking: settings.stop_without_asking,
        input_trace: settings.input_trace,
        resize_trace: settings.resize_trace,
        root_elevation: settings.root_elevation,
        developer_mode: settings.developer_mode,
        adb_port: settings.adb_port.into(),
        adb_auto_connect: settings.adb_auto_connect,
        adb_auto_connect_state: String::new(),
        arm_translation: settings.arm_translation,
        file_sharing: settings.file_sharing,
        shared_folders: settings.shared_folders.clone(),
        advanced_networking: settings.advanced_networking,
        touch_gestures_off: settings.touch_gestures_off,
        image_auto_restart: settings.image_auto_restart,
        host_certificates: settings.host_certificates,
        app_fullscreen: settings.app_full_screen.resolved().fullscreen.to_wire(),
        app_immersive: settings.app_full_screen.resolved().immersive.to_wire(),
        app_top_edge_reveal: settings.app_full_screen.top_edge_reveal,
        imported_certificates: Vec::new(),
        touch_gestures_state: String::new(),
        touch_gestures_problem: String::new(),
        vulkan_driver: settings.vulkan_driver.clone(),
        graphics_state: String::new(),
        graphics_detail: String::new(),
        adb_shell_root: String::new(),
        root_approval: String::new(),
        root_approver_unrecorded: false,
        install_policy: String::new(),
        install_allowlist: Vec::new(),
        managed: Vec::new(),
        alternative_stores_allowed: true,
        google_play_allowed: true,
        network: None,
        program_updates_available: facts.program_updates_available,
        update_channel_available: facts.update_channel_available,
        image_updates_available: facts.image_updates_available,
        version: facts.version.clone(),
        log_dir: facts.log_dir.clone().unwrap_or_default(),
        android_version: facts.android_version.clone().unwrap_or_default(),
    }
}

fn settings_from_wire(settings: types::Settings) -> SettingsReport {
    SettingsReport {
        settings: Settings {
            render_gpu: settings.render_gpu,
            links_in_android: settings.links_in_android,
            memory_limit_mb: settings.memory_limit_mb,
            freeze: settings.freeze,
            clipboard: settings.clipboard,
            stop_without_asking: settings.stop_without_asking,
            program_updates: settings.program_updates,
            prerelease_updates: settings.prerelease_updates,
            image_updates: settings.image_updates,
            input_trace: settings.input_trace,
            resize_trace: settings.resize_trace,
            root_elevation: settings.root_elevation,
            developer_mode: settings.developer_mode,
            adb_port: crate::settings::normalise_adb_port(
                u16::try_from(settings.adb_port).unwrap_or(0),
            ),
            adb_auto_connect: settings.adb_auto_connect,
            arm_translation: settings.arm_translation,
            file_sharing: settings.file_sharing,
            shared_folders: settings.shared_folders,
            advanced_networking: settings.advanced_networking,
            touch_gestures_off: settings.touch_gestures_off,
            image_auto_restart: settings.image_auto_restart,
            host_certificates: settings.host_certificates,
            app_full_screen: app_full_screen_from_wire(
                settings.app_fullscreen,
                settings.app_immersive,
                settings.app_top_edge_reveal,
            ),
            // An older service sends none: its renderer chooses as `auto` does.
            vulkan_driver: crate::settings::normalise_vulkan_driver(&settings.vulkan_driver)
                .unwrap_or_else(|_| crate::settings::VULKAN_DRIVERS[0].to_string()),
        },
        facts: ServiceFacts {
            version: settings.version,
            log_dir: Some(settings.log_dir).filter(|dir| !dir.is_empty()),
            program_updates_available: settings.program_updates_available,
            update_channel_available: settings.update_channel_available,
            image_updates_available: settings.image_updates_available,
            android_version: Some(settings.android_version).filter(|v| !v.is_empty()),
        },
        network: settings.network.map(NetworkStatus::from_wire),
        adb_auto_connect_state: AutoConnectState::parse(&settings.adb_auto_connect_state),
        touch_gestures: TouchGesturesState::from_wire(
            &settings.touch_gestures_state,
            &settings.touch_gestures_problem,
        ),
        graphics: GraphicsState::from_wire(&settings.graphics_state, &settings.graphics_detail),
        adb_shell_root: settings.adb_shell_root,
        root_approval: settings.root_approval,
        root_approver_unrecorded: settings.root_approver_unrecorded,
        install: install_policy_from_wire(
            &settings.install_policy,
            &settings.install_allowlist,
            settings.managed.clone(),
            settings.alternative_stores_allowed,
            settings.google_play_allowed,
        ),
        imported_certificates: settings
            .imported_certificates
            .into_iter()
            .map(
                |certificate| crate::host_certificates::ImportedCertificate {
                    subject: certificate.subject,
                    issuer: certificate.issuer,
                    source: certificate.source,
                    location: certificate.location,
                    sha256: certificate.sha256,
                    not_after: certificate.not_after,
                },
            )
            .collect(),
    }
}

/// The install policy a Settings message carries. An empty mode is a service older than the
/// install policy, which installs everything and locks nothing; a value that does not read is
/// shown as it is closest to (an unknown mode as the most restricted, entries that do not read
/// left out), since the service decides installs, not the client.
fn install_policy_from_wire(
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

fn versions_to_wire(report: &crate::update::versions::VersionReport) -> types::AndroidVersions {
    types::AndroidVersions {
        version: report.version.clone(),
        android_major: report.android_major,
        build: report.build,
        build_id: report.build_id.clone().unwrap_or_default(),
        security_patch: report.security_patch.clone().unwrap_or_default(),
        chosen_major: report.channel.to_wire(),
        supported_majors: report.supported_majors.clone(),
        target_major: report.target_major,
        on_trial: report.on_trial,
        notice: report.notice.clone().unwrap_or_default(),
        restart_pending: report.restart_pending.clone().unwrap_or_default(),
    }
}

fn versions_from_wire(wire: types::AndroidVersions) -> crate::update::versions::VersionReport {
    let text = |s: String| Some(s).filter(|s| !s.is_empty());
    crate::update::versions::VersionReport {
        version: wire.version,
        android_major: wire.android_major,
        build: wire.build,
        build_id: text(wire.build_id),
        security_patch: text(wire.security_patch),
        channel: crate::update::versions::Channel::from_wire(wire.chosen_major),
        supported_majors: wire.supported_majors,
        target_major: wire.target_major,
        on_trial: wire.on_trial,
        notice: text(wire.notice),
        restart_pending: text(wire.restart_pending),
    }
}

fn error(code: ErrorCode, detail: String) -> response::Body {
    response::Body::Error(types::Error {
        code: code as i32,
        detail,
    })
}

fn not_a_package(package: &str) -> response::Body {
    error(
        ErrorCode::UnknownRequest,
        format!(
            "{:?} is not a package name, such as com.example.notes",
            package.chars().take(80).collect::<String>()
        ),
    )
}

fn status(android: &dyn UserAndroid) -> response::Body {
    response::Body::Status(types::Status {
        state: to_wire(android.state()) as i32,
        last_reason: android.last_reason().unwrap_or_default(),
        update_notice: android.update_notice().unwrap_or_default(),
        problem: android.problem().unwrap_or_default(),
        program_update: android.program_update().map(|progress| progress.to_wire()),
    })
}

/// The caller's Android as the service reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub state: SessionState,
    pub last_reason: Option<String>,
    /// News about the Android image, such as an update waiting for the next start.
    pub update_notice: Option<String>,
    /// What keeps it from being ready, and what to do, while something does.
    pub problem: Option<String>,
    /// Where an update of DSA itself stands, when one is under way or has just ended.
    pub program_update: Option<ProgramProgress>,
}

/// The caller's Android as a watch of the status reports it ([`HostApiClient::watch_status`]):
/// what [`Status`] says, and the runtime ID of its VM while one runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusNow {
    pub state: SessionState,
    pub last_reason: Option<String>,
    pub vm_id: Option<String>,
    /// News about the Android image, as [`Status::update_notice`].
    pub update_notice: Option<String>,
    /// What keeps it from being ready, as [`Status::problem`].
    pub problem: Option<String>,
    /// Where an update of DSA stands, as [`Status::program_update`].
    pub program_update: Option<ProgramProgress>,
}

impl StatusNow {
    fn of(android: &dyn UserAndroid) -> StatusNow {
        StatusNow {
            state: android.state(),
            last_reason: android.last_reason(),
            vm_id: android.vm_id(),
            update_notice: android.update_notice(),
            problem: android.problem(),
            program_update: android.program_update(),
        }
    }

    /// The status as [`HostApiClient::status`] gives it.
    pub fn status(&self) -> Status {
        Status {
            state: self.state,
            last_reason: self.last_reason.clone(),
            update_notice: self.update_notice.clone(),
            problem: self.problem.clone(),
            program_update: self.program_update.clone(),
        }
    }

    fn to_wire(&self) -> types::StatusChange {
        types::StatusChange {
            state: to_wire(self.state) as i32,
            last_reason: self.last_reason.clone().unwrap_or_default(),
            vm_id: self.vm_id.clone().unwrap_or_default(),
            update_notice: self.update_notice.clone().unwrap_or_default(),
            problem: self.problem.clone().unwrap_or_default(),
            program_update: self.program_update.as_ref().map(ProgramProgress::to_wire),
        }
    }

    fn from_wire(change: types::StatusChange) -> Result<StatusNow, ClientError> {
        Ok(StatusNow {
            state: from_wire(change.state).ok_or_else(|| {
                ClientError::Malformed(format!("unknown session state {}", change.state))
            })?,
            last_reason: Some(change.last_reason).filter(|reason| !reason.is_empty()),
            vm_id: Some(change.vm_id).filter(|id| !id.is_empty()),
            update_notice: Some(change.update_notice).filter(|notice| !notice.is_empty()),
            problem: Some(change.problem).filter(|problem| !problem.is_empty()),
            program_update: change
                .program_update
                .as_ref()
                .and_then(ProgramProgress::from_wire),
        })
    }
}

/// What a watch of the status says ([`StatusStream::next`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusNews {
    /// The caller's Android as it is now: the first one when the watch begins, then one for
    /// each change.
    Status(StatusNow),
    /// Settings the caller follows were saved, or where adb auto-connect stands changed; it
    /// reads the ones it uses again.
    SettingsChanged,
    /// What [`HostApiClient::android_versions`] answers changed; it asks again.
    AndroidVersionsChanged,
}

/// The tasks of the caller's Android as the service reported them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskList {
    /// In task ID order.
    pub tasks: Vec<Task>,
    /// The display of each task whose frames have been placed, as `(task_id, display_id)`,
    /// in task ID order.
    pub frames: Vec<(i32, u32)>,
    /// The name and icon of each app that has a task, in package order.
    pub apps: Vec<AppInfo>,
    /// The apps installed in the Android that a launcher lists, in package order; `None`
    /// until it has said which.
    pub installed: Option<Vec<AppInfo>>,
}

impl TaskList {
    /// The events that bring an empty list of tasks to this one: the installed apps when
    /// they are known, then every app, then every task, then every task's display.
    pub fn events(&self) -> Vec<TaskEvent> {
        let installed = self.installed.clone().map(TaskEvent::Installed);
        let apps = installed
            .into_iter()
            .chain(self.apps.iter().cloned().map(TaskEvent::App));
        let tasks = self.tasks.iter().cloned().map(TaskEvent::Updated);
        let frames = self
            .frames
            .iter()
            .map(|(task_id, display_id)| TaskEvent::Frames {
                task_id: *task_id,
                display_id: *display_id,
            });
        apps.chain(tasks).chain(frames).collect()
    }
}

/// Why a local API call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// Connecting or the handshake failed; the detail says why.
    Connect(HandshakeError),
    /// The connection broke or timed out.
    Transport(TransportError),
    /// The service answered with an error.
    Service { code: ErrorCode, detail: String },
    /// The service's answer did not make sense.
    Malformed(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Connect(error) => write!(f, "{error}"),
            ClientError::Transport(error) => write!(f, "the DSA service: {error}"),
            ClientError::Service { detail, .. } => write!(f, "the DSA service: {detail}"),
            ClientError::Malformed(why) => write!(f, "the DSA service answered oddly: {why}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl ClientError {
    /// Whether the service refused to move to an older Android major because that erases
    /// user data the request did not agree to lose.
    pub fn data_would_be_lost(&self) -> bool {
        matches!(
            self,
            ClientError::Service {
                code: ErrorCode::DataWouldBeLost,
                ..
            }
        )
    }
}

/// How long Android may take to start before opening an app gives up.
pub const APP_START_ANDROID: Duration = Duration::from_secs(360);

/// Makes sure the caller's Android runs before one of its apps opens. An app opened from its
/// shortcut or bundle is the user asking for Android, so a stopped Android (never started,
/// stopped by a crash, or left stopped by a restart of the service) is started and waited
/// for. `api` reaches the service, `build` names the caller, and `waiting` is called once when
/// it has to wait, so the caller can show that something is happening. Every host's window
/// program calls this before it asks for the app, so the app's window opens once Android is
/// ready. It waits on a watch of the status, which tells each change; nothing asks on a timer.
pub fn ensure_android_for_app(
    api: &mut dyn Connector,
    build: &str,
    timeout: Duration,
    mut waiting: impl FnMut(),
) -> Result<(), String> {
    let mut client = HostApiClient::connect(&mut *api, build, Duration::from_secs(5))
        .map_err(|e| format!("Android cannot be started: {e}"))?;
    let mut told = false;
    let watch = || HostApiClient::connect(api, build, Duration::from_secs(5))?.watch_status();
    client
        .ensure_running(timeout, watch, |_| {
            if !told {
                told = true;
                waiting();
            }
        })
        .map_err(|e| format!("Android did not start: {e}"))
}

/// Tells the service that the caller has just started listening on its Android's device port
/// `port` (sound, video decoding, sensors, cameras), so a guest HAL that found no host there
/// connects now. Every host's window manager or device lender calls this right after it binds
/// a device port, for each VM it binds one for. `api` reaches the service and `build` names
/// the caller. An error says why the service could not be told; the port serves all the same.
pub fn report_device_port(api: &mut dyn Connector, build: &str, port: u32) -> Result<(), String> {
    HostApiClient::connect(api, build, Duration::from_secs(5))
        .and_then(|mut client| client.report_device_port(port))
        .map_err(|e| format!("the service was not told of device port {port}: {e}"))
}

/// A piece of the caller's graphics memory window, as the service answers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsPiece {
    pub offset: u64,
    pub length: u64,
    pub section_name: String,
}

impl GraphicsPiece {
    fn from_wire(piece: &types::GraphicsMemoryPiece) -> GraphicsPiece {
        GraphicsPiece {
            offset: piece.offset,
            length: piece.length,
            section_name: piece.section_name.clone(),
        }
    }
}

fn graphics_piece_to_wire(piece: &crate::graphics_memory::Piece) -> types::GraphicsMemoryPiece {
    types::GraphicsMemoryPiece {
        offset: piece.offset,
        length: piece.length,
        section_name: piece.name.clone(),
    }
}

/// The caller's graphics memory window, as the service answers ListGraphicsMemory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphicsMemoryList {
    /// The window's size in bytes; 0 while Android runs without one.
    pub window: u64,
    /// The cap the user's settings set, in bytes; 0 for none but the host's memory. Also there
    /// while Android runs without the window when its graphics memory goes through fixed
    /// regions instead, whose cap the renderer keeps to itself.
    pub cap: u64,
    /// Every piece backed now.
    pub pieces: Vec<GraphicsPiece>,
    /// The units of the grants table backed now past the first, in order: each piece's offset
    /// is its unit.
    pub table_units: Vec<GraphicsPiece>,
    /// Why Android runs without the window, when something refused it this boot: Android
    /// started without it, and host-visible memory goes through shared memory of a fixed size,
    /// or, without that too, is copied through the graphics stream.
    pub unavailable: Option<String>,
}

/// A GraphicsMemoryGrowth as the client reads it.
fn growth_from_wire(growth: types::GraphicsMemoryGrowth) -> Result<GraphicsPiece, GraphicsRefusal> {
    match growth.piece {
        Some(piece) if growth.refused == 0 => Ok(GraphicsPiece::from_wire(&piece)),
        _ => Err(GraphicsRefusal {
            commit_refused: growth.refused == types::GraphicsMemoryRefusal::CommitRefused as i32,
            cap_reached: growth.refused == types::GraphicsMemoryRefusal::CapReached as i32,
            detail: growth.detail,
        }),
    }
}

/// Why the service did not back a piece of graphics memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsRefusal {
    /// The host would not commit the memory.
    pub commit_refused: bool,
    /// The cap the user's settings set is reached.
    pub cap_reached: bool,
    pub detail: String,
}

/// The client end of the local API.
pub struct HostApiClient {
    connection: Box<dyn Connection>,
    next_id: u64,
    timeout: Duration,
}

impl HostApiClient {
    /// Connects through `connector` and completes the handshake, waiting at most `timeout`
    /// for each step.
    pub fn connect(
        connector: &mut dyn Connector,
        build: &str,
        timeout: Duration,
    ) -> Result<HostApiClient, ClientError> {
        let mut connection = connector
            .connect(timeout)
            .map_err(|error| ClientError::Connect(HandshakeError::Transport(error)))?;
        client_connect(&mut *connection, &local_hello(Role::Client, build), timeout)
            .map_err(ClientError::Connect)?;
        Ok(HostApiClient {
            connection,
            next_id: 1,
            timeout,
        })
    }

    pub fn status(&mut self) -> Result<Status, ClientError> {
        self.call(request::Body::GetStatus(types::GetStatus {}))
    }

    /// Asks for the caller's Android to start. Returns the state right after the request.
    pub fn start(&mut self) -> Result<Status, ClientError> {
        self.call(request::Body::StartSession(types::StartSession {}))
    }

    /// Asks for the caller's Android to stop. Returns the state right after the request.
    pub fn stop(&mut self) -> Result<Status, ClientError> {
        self.call(request::Body::StopSession(types::StopSession {}))
    }

    /// Erases the caller's Android data (installed apps, accounts and app data) and puts a
    /// fresh data disk in its place. Android is stopped first; the system image and the
    /// settings stay. Waits as long as stopping Android and making the disk take.
    pub fn reset_data(&mut self) -> Result<(), ClientError> {
        match self.exchange(
            request::Body::ResetData(types::ResetData {}),
            crate::data_reset::RESET_ANSWER_WAIT,
        )? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the answer that the data was reset".into(),
            )),
        }
    }

    /// Freezes the caller's Android until a task window is shown again. Returns the state
    /// right after the request.
    pub fn freeze(&mut self) -> Result<Status, ClientError> {
        self.call(request::Body::FreezeSession(types::FreezeSession {}))
    }

    /// Says whether any task window of the caller's Android is shown.
    pub fn set_windows_shown(&mut self, shown: bool) -> Result<(), ClientError> {
        self.done(request::Body::SetWindowsShown(types::SetWindowsShown {
            shown,
        }))
    }

    /// Says which tasks of the caller's Android have their window shown: open and not
    /// minimized.
    pub fn set_tasks_shown(&mut self, task_ids: &[i32]) -> Result<(), ClientError> {
        self.done(request::Body::SetTasksShown(types::SetTasksShown {
            task_ids: task_ids.to_vec(),
        }))
    }

    /// Tells the service whether the caller's window manager can turn the host's touch
    /// gestures off, which the settings then report.
    pub fn report_touch_gestures(&mut self, state: &TouchGesturesState) -> Result<(), ClientError> {
        self.done(request::Body::ReportTouchGestures(
            types::ReportTouchGestures {
                state: state.as_str().to_string(),
                problem: state.problem().to_string(),
            },
        ))
    }

    /// Tells the service that the caller has just started listening on its Android's device
    /// port `port`, so the guest's HAL for it, if it found no host there, connects now.
    pub fn report_device_port(&mut self, port: u32) -> Result<(), ClientError> {
        self.done(request::Body::ReportDevicePort(types::ReportDevicePort {
            port,
        }))
    }

    /// Asks the service to back `length` bytes at `offset` of the caller's graphics memory
    /// window. The piece, or why it was refused.
    pub fn grow_graphics_memory(
        &mut self,
        offset: u64,
        length: u64,
    ) -> Result<Result<GraphicsPiece, GraphicsRefusal>, ClientError> {
        let timeout = self.timeout;
        match self.exchange(
            request::Body::GrowGraphicsMemory(types::GrowGraphicsMemory { offset, length }),
            timeout,
        )? {
            response::Body::GraphicsMemoryGrowth(growth) => Ok(growth_from_wire(growth)),
            _ => Err(ClientError::Malformed(
                "expected graphics memory pieces".into(),
            )),
        }
    }

    /// Asks the service to back the unit `unit` of the caller's grants table. The unit (its
    /// offset is the unit), or why it was refused.
    pub fn grow_graphics_table(
        &mut self,
        unit: u64,
    ) -> Result<Result<GraphicsPiece, GraphicsRefusal>, ClientError> {
        let timeout = self.timeout;
        match self.exchange(
            request::Body::GrowGraphicsTable(types::GrowGraphicsTable { unit }),
            timeout,
        )? {
            response::Body::GraphicsMemoryGrowth(growth) => Ok(growth_from_wire(growth)),
            _ => Err(ClientError::Malformed(
                "expected a unit of the graphics grants table".into(),
            )),
        }
    }

    /// Tells the service no entry of the unit `unit` of the grants table is in use, and it
    /// drops it.
    pub fn shrink_graphics_table(&mut self, unit: u64) -> Result<(), ClientError> {
        self.done(request::Body::ShrinkGraphicsTable(
            types::ShrinkGraphicsTable { unit },
        ))
    }

    /// Tells the service the guest let go of the piece at `offset`, which it then drops.
    pub fn shrink_graphics_memory(&mut self, offset: u64) -> Result<(), ClientError> {
        self.done(request::Body::ShrinkGraphicsMemory(
            types::ShrinkGraphicsMemory { offset },
        ))
    }

    /// The caller's graphics memory window: its size, its cap (0 for none), every piece backed
    /// now, and why there is none when something refused it this boot. The cap is there also
    /// when the memory goes through fixed regions instead of the window.
    pub fn list_graphics_memory(&mut self) -> Result<GraphicsMemoryList, ClientError> {
        let timeout = self.timeout;
        match self.exchange(
            request::Body::ListGraphicsMemory(types::ListGraphicsMemory {}),
            timeout,
        )? {
            response::Body::GraphicsMemoryPieces(list) => Ok(GraphicsMemoryList {
                window: list.window,
                cap: list.cap,
                pieces: list.pieces.iter().map(GraphicsPiece::from_wire).collect(),
                unavailable: Some(list.unavailable).filter(|why| !why.is_empty()),
                table_units: list
                    .table_units
                    .iter()
                    .map(GraphicsPiece::from_wire)
                    .collect(),
            }),
            _ => Err(ClientError::Malformed(
                "expected graphics memory pieces".into(),
            )),
        }
    }

    /// Tells the service what the caller's graphics renderer runs on, which the settings then
    /// report; while it is unavailable the service does not start the caller's Android.
    pub fn report_graphics(&mut self, state: &GraphicsState) -> Result<(), ClientError> {
        self.done(request::Body::ReportGraphics(types::ReportGraphics {
            state: state.as_str().to_string(),
            detail: state.detail().to_string(),
        }))
    }

    /// Asks the service to install the newest version of DSA now. Downloading it can take
    /// a while, so the answer is awaited for at most `timeout`.
    pub fn update_program(&mut self, timeout: Duration) -> Result<ProgramUpdate, ClientError> {
        match self.exchange(
            request::Body::UpdateProgram(types::UpdateProgram {}),
            timeout,
        )? {
            response::Body::ProgramUpdate(update) => Ok(ProgramUpdate {
                installing: Some(update.installing).filter(|version| !version.is_empty()),
                detail: update.detail,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer to an update request".into(),
            )),
        }
    }

    /// Asks for the runtime ID of the caller's Android VM, if running.
    pub fn vm_id(&mut self) -> Result<Option<String>, ClientError> {
        match self.exchange(request::Body::GetVmId(types::GetVmId {}), self.timeout)? {
            response::Body::VmId(vm_id) => Ok(Some(vm_id.vm_id).filter(|id| !id.is_empty())),
            _ => Err(ClientError::Malformed("expected a vm_id response".into())),
        }
    }

    /// How much memory the caller's Android takes, in the guest and on the host. The service
    /// asks Android for a fresh report first, so this takes a moment.
    pub fn memory(&mut self) -> Result<MemorySnapshot, ClientError> {
        let timeout = self.timeout + MEMORY_WAIT;
        self.get_memory(false, timeout)
    }

    /// How much memory the caller's Android takes, with the guest's last report as it is: what
    /// a client that follows [`HostApiClient::watch_memory`] reads at each change.
    pub fn last_memory(&mut self) -> Result<MemorySnapshot, ClientError> {
        let timeout = self.timeout;
        self.get_memory(true, timeout)
    }

    fn get_memory(
        &mut self,
        last_report: bool,
        timeout: Duration,
    ) -> Result<MemorySnapshot, ClientError> {
        match self.exchange(
            request::Body::GetMemory(types::GetMemory { last_report }),
            timeout,
        )? {
            response::Body::Memory(memory) => Ok(snapshot_from_wire(memory)),
            _ => Err(ClientError::Malformed(
                "expected the memory of the caller's Android".into(),
            )),
        }
    }

    /// Watches for changes to what [`HostApiClient::last_memory`] answers: the guest's reports,
    /// the VM's memory growing or given back, the state, the app windows. Each
    /// [`MemoryStream::next`] waits for the next one. The connection carries nothing else from
    /// here on, so the client is used up.
    pub fn watch_memory(mut self) -> Result<MemoryStream, ClientError> {
        match self.exchange(
            request::Body::WatchMemory(types::WatchMemory {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(MemoryStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that the memory is watched".into(),
            )),
        }
    }

    /// The app tasks of the caller's Android.
    pub fn tasks(&mut self) -> Result<TaskList, ClientError> {
        match self.exchange(request::Body::ListTasks(types::ListTasks {}), self.timeout)? {
            response::Body::Tasks(tasks) => Ok(tasks_from_wire(tasks)),
            _ => Err(ClientError::Malformed("expected the list of tasks".into())),
        }
    }

    /// The settings of the caller's DSA, with what the service says about itself.
    /// Which Android version runs and which can be chosen.
    pub fn android_versions(
        &mut self,
    ) -> Result<crate::update::versions::VersionReport, ClientError> {
        let body = request::Body::GetAndroidVersions(types::GetAndroidVersions {});
        match self.exchange(body, self.timeout)? {
            response::Body::AndroidVersions(report) => Ok(versions_from_wire(report)),
            _ => Err(ClientError::Malformed(
                "expected the Android versions".into(),
            )),
        }
    }

    /// Chooses the Android version this computer follows. `erase_data` agrees to erasing
    /// every user's Android data when it is older than the running one.
    pub fn use_android_version(
        &mut self,
        channel: crate::update::versions::Channel,
        erase_data: bool,
    ) -> Result<crate::update::versions::VersionReport, ClientError> {
        let body = request::Body::UseAndroidVersion(types::UseAndroidVersion {
            major: channel.to_wire(),
            erase_data,
        });
        match self.exchange(body, self.timeout)? {
            response::Body::AndroidVersions(report) => Ok(versions_from_wire(report)),
            _ => Err(ClientError::Malformed(
                "expected the Android versions".into(),
            )),
        }
    }

    /// Restarts the caller's Android now into the Android image that waits for it. Returns the
    /// image it restarts into (`None` when none waits) and what happens next, in words.
    pub fn restart_for_update(&mut self) -> Result<(Option<String>, String), ClientError> {
        let body = request::Body::RestartForUpdate(types::RestartForUpdate {});
        match self.exchange(body, self.timeout)? {
            response::Body::UpdateRestart(restart) => Ok((
                Some(restart.version).filter(|version| !version.is_empty()),
                restart.detail,
            )),
            _ => Err(ClientError::Malformed(
                "expected the answer to a restart into the new Android image".into(),
            )),
        }
    }

    pub fn settings(&mut self) -> Result<SettingsReport, ClientError> {
        match self.exchange(
            request::Body::GetSettings(types::GetSettings {}),
            self.timeout,
        )? {
            response::Body::Settings(settings) => Ok(settings_from_wire(settings)),
            _ => Err(ClientError::Malformed("expected the settings".into())),
        }
    }

    /// The device identity the caller chose, and every value as Android reports it from its
    /// next start.
    pub fn device_identity(&mut self) -> Result<(DeviceIdentity, DeviceIdentity), ClientError> {
        let report = self.device_identity_report()?;
        Ok((report.chosen, report.effective))
    }

    /// The caller's device identity in full: what they chose, what Android reports, the
    /// defaults and where each came from.
    pub fn device_identity_report(&mut self) -> Result<IdentityReport, ClientError> {
        let body = request::Body::GetDeviceIdentity(types::GetDeviceIdentity {});
        identity_report(self.exchange(body, self.timeout)?)
    }

    /// Replaces the caller's device identity with `identity`, and returns it as
    /// [`device_identity`](Self::device_identity) does.
    pub fn set_device_identity(
        &mut self,
        identity: &DeviceIdentity,
    ) -> Result<(DeviceIdentity, DeviceIdentity), ClientError> {
        let report = self.set_device_identity_report(identity)?;
        Ok((report.chosen, report.effective))
    }

    /// Replaces the caller's device identity with `identity`, and returns it as
    /// [`device_identity_report`](Self::device_identity_report) does.
    pub fn set_device_identity_report(
        &mut self,
        identity: &DeviceIdentity,
    ) -> Result<IdentityReport, ClientError> {
        let body = request::Body::SetDeviceIdentity(types::SetDeviceIdentity {
            identity: Some(crate::device_identity::to_wire(identity)),
        });
        identity_report(self.exchange(body, self.timeout)?)
    }

    /// Replaces the settings of the caller's DSA, and returns them as the service now keeps
    /// them.
    pub fn set_settings(&mut self, settings: &Settings) -> Result<SettingsReport, ClientError> {
        let body = request::Body::SetSettings(types::SetSettings {
            settings: Some(settings_to_wire(settings, &ServiceFacts::default())),
        });
        match self.exchange(body, self.timeout)? {
            response::Body::Settings(settings) => Ok(settings_from_wire(settings)),
            _ => Err(ClientError::Malformed("expected the settings".into())),
        }
    }

    /// The address (a WebDAV URL on the loopback address) the host's file manager opens the
    /// caller's Android shared storage at. The service starts the caller's Android when it is
    /// stopped.
    pub fn android_files(&mut self) -> Result<String, ClientError> {
        let body = request::Body::GetAndroidFiles(types::GetAndroidFiles {});
        match self.exchange(body, self.timeout)? {
            response::Body::AndroidFiles(files) => Ok(files.location),
            _ => Err(ClientError::Malformed(
                "expected where Android's files are".into(),
            )),
        }
    }

    /// Where ARM translation stands for the caller.
    pub fn arm_translation(&mut self) -> Result<ArmTranslationStatus, ClientError> {
        let body = request::Body::GetArmTranslation(types::GetArmTranslation {});
        match self.exchange(body, self.timeout)? {
            response::Body::ArmTranslation(status) => Ok(ArmTranslationStatus::from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where ARM translation stands".into(),
            )),
        }
    }

    /// Removes the caller's ARM translation package; Android goes without it from its next
    /// start.
    pub fn remove_arm_translation(&mut self) -> Result<ArmTranslationStatus, ClientError> {
        let body = request::Body::RemoveArmTranslation(types::RemoveArmTranslation {});
        match self.exchange(body, INSTALL_ANSWER_WAIT)? {
            response::Body::ArmTranslation(status) => Ok(ArmTranslationStatus::from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where ARM translation stands".into(),
            )),
        }
    }

    /// Installs the ARM translation package `package` for the caller: its system image,
    /// `size` bytes read from `content` whose SHA-256 is `sha256`, goes on the caller's add-on
    /// disk, from which Android uses it from its next start. The connection ends with the install, so
    /// the client is used up.
    pub fn install_arm_translation(
        mut self,
        package: &Package,
        size: u64,
        sha256: &[u8],
        content: &mut dyn Read,
    ) -> Result<ArmTranslationStatus, ClientError> {
        let id = self.next_id;
        let body = request::Body::InstallArmTranslation(types::InstallArmTranslation {
            package: Some(package_to_wire(package)),
            size,
            sha256: sha256.to_vec(),
        });
        match self.exchange(body, self.timeout)? {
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
                self.connection.close();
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
            if send(&mut *self.connection, chunk).is_err() {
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

    /// Where Google Play stands for the caller.
    pub fn gapps(&mut self) -> Result<GappsStatus, ClientError> {
        let body = request::Body::GetGapps(types::GetGapps {});
        match self.exchange(body, GAPPS_ANSWER_WAIT)? {
            response::Body::Gapps(status) => Ok(GappsStatus::from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where Google Play stands".into(),
            )),
        }
    }

    /// Where Widevine stands for the caller.
    pub fn widevine(&mut self) -> Result<WidevineStatus, ClientError> {
        let body = request::Body::GetWidevine(types::GetWidevine {});
        match self.exchange(body, self.timeout)? {
            response::Body::Widevine(status) => Ok(widevine_from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where Widevine stands".into(),
            )),
        }
    }

    /// Removes the caller's Widevine module; Android goes without it from its next start.
    pub fn remove_widevine(&mut self) -> Result<WidevineStatus, ClientError> {
        let body = request::Body::RemoveWidevine(types::RemoveWidevine {});
        match self.exchange(body, INSTALL_ANSWER_WAIT)? {
            response::Body::Widevine(status) => Ok(widevine_from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where Widevine stands".into(),
            )),
        }
    }

    /// Installs the Widevine module `package` for the caller: its APEX, `package.size` bytes
    /// read from `content`, goes on the caller's add-on disk, from which Android uses it from
    /// its next start. The connection ends with the install, so the client is used up.
    pub fn install_widevine(
        mut self,
        package: &WidevinePackage,
        content: &mut dyn Read,
    ) -> Result<WidevineStatus, ClientError> {
        let id = self.next_id;
        let body = request::Body::InstallWidevine(types::InstallWidevine {
            package: Some(widevine_package_to_wire(package)),
        });
        match self.exchange(body, self.timeout)? {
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
                self.connection.close();
                return Err(ClientError::Service {
                    code: ErrorCode::InstallRefused,
                    detail: format!("the module could not be read: {error}"),
                });
            }
            let chunk = Body::ApkChunk(types::ApkChunk {
                data: piece[..length].to_vec(),
            });
            if send(&mut *self.connection, chunk).is_err() {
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

    /// Removes the caller's Google apps; Android goes without them from its next start.
    pub fn remove_gapps(&mut self) -> Result<GappsStatus, ClientError> {
        let body = request::Body::RemoveGapps(types::RemoveGapps {});
        match self.exchange(body, INSTALL_ANSWER_WAIT)? {
            response::Body::Gapps(status) => Ok(GappsStatus::from_wire(status)),
            _ => Err(ClientError::Malformed(
                "expected where Google Play stands".into(),
            )),
        }
    }

    /// Installs Google Play for the caller: the service downloads the build for the caller's
    /// Android and puts its image on the caller's add-on disk, which Android uses from its next
    /// start. `progress`
    /// hears what the service is doing on the way. The connection ends with the install, so
    /// the client is used up.
    pub fn install_gapps(
        mut self,
        progress: &mut dyn FnMut(gapps::Progress),
    ) -> Result<GappsStatus, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        send(
            &mut *self.connection,
            Body::Request(Request {
                id,
                body: Some(request::Body::InstallGapps(types::InstallGapps {})),
            }),
        )
        .map_err(ClientError::Transport)?;
        loop {
            match self.answer(id, INSTALL_ANSWER_WAIT)? {
                response::Body::GappsProgress(news) => {
                    if let Some(news) = gapps_progress_from_wire(&news) {
                        progress(news);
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

    /// The apps installed in the caller's Android that a launcher lists, in package order;
    /// `None` until it has said which since the service started.
    pub fn installed_apps(&mut self) -> Result<Option<Vec<AppInfo>>, ClientError> {
        self.list_apps(false)
    }

    /// The apps installed in the caller's Android, as [`HostApiClient::installed_apps`], after
    /// Android has read them again, so their sizes are current. Needs the Android to be running.
    pub fn refreshed_apps(&mut self) -> Result<Option<Vec<AppInfo>>, ClientError> {
        self.list_apps(true)
    }

    fn list_apps(&mut self, refresh: bool) -> Result<Option<Vec<AppInfo>>, ClientError> {
        let timeout = if refresh {
            self.timeout
                .max(apps::REFRESH_WAIT + Duration::from_secs(5))
        } else {
            self.timeout
        };
        match self.exchange(
            request::Body::ListApps(types::ListApps { refresh }),
            timeout,
        )? {
            response::Body::InstalledApps(installed) => Ok(installed_from_wire(installed)),
            _ => Err(ClientError::Malformed(
                "expected the list of installed apps".into(),
            )),
        }
    }

    /// Opens Android's own settings of `package` in a window of its own, or Android's list of
    /// every app when it is `None`.
    pub fn open_app_settings(&mut self, package: Option<&str>) -> Result<(), ClientError> {
        self.open_app_settings_page(package, AppSettingsPage::Details)
    }

    /// Opens one of Android's settings pages of `package` (`page`) in a window of its own:
    /// its info, its aspect ratio or whether it opens the links it supports.
    pub fn open_app_settings_page(
        &mut self,
        package: Option<&str>,
        page: AppSettingsPage,
    ) -> Result<(), ClientError> {
        let page = match page {
            AppSettingsPage::Details => types::AppSettingsPage::Details,
            AppSettingsPage::AspectRatio => types::AppSettingsPage::AspectRatio,
            AppSettingsPage::OpenByDefault => types::AppSettingsPage::OpenByDefault,
        };
        self.done(request::Body::OpenAppSettings(types::OpenAppSettings {
            package_name: package.unwrap_or_default().to_string(),
            page: page as i32,
        }))
    }

    /// Uninstalls the user app `package` from the caller's Android and says how it went.
    pub fn uninstall_app(&mut self, package: &str) -> Result<UninstallOutcome, ClientError> {
        match self.exchange(
            request::Body::UninstallApp(types::UninstallApp {
                package_name: package.to_string(),
            }),
            self.timeout
                .max(apps::UNINSTALL_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::UninstallResult(result) => Ok(UninstallOutcome::from_wire(result)),
            _ => Err(ClientError::Malformed(
                "expected how the uninstall went".into(),
            )),
        }
    }

    /// Installs the app `package` of the caller's Android again with its native code for
    /// arm64-v8a (`on`) or x86_64, keeping its data unless `erase_data`, and says how it went.
    pub fn set_run_as_arm(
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
            self.timeout
                .max(native_abi::REINSTALL_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::RunAsArmResult(result) => Ok(RunAsArmOutcome::from_wire(result)),
            _ => Err(ClientError::Malformed(
                "expected how installing the app again went".into(),
            )),
        }
    }

    /// Sets how far one app may elevate to root: "off", "ask" or "remember".
    /// Returns the level as it stands now and a message. Moving an app to "remember" needs
    /// the caller to be an administrator, as turning the whole feature on does. A caller who is
    /// not one waits for an administrator to answer the host's prompt, which may stay open for
    /// minutes while a screen reader reads it out, so the answer is awaited at least as long
    /// as su would wait for it.
    pub fn set_app_root(
        &mut self,
        package: &str,
        level: &str,
    ) -> Result<types::AppRootResult, ClientError> {
        match self.exchange(
            request::Body::SetAppRoot(types::SetAppRoot {
                package_name: package.to_string(),
                level: level.to_string(),
            }),
            self.timeout.max(crate::root_elevation::ANSWER_TIMEOUT),
        )? {
            response::Body::AppRootResult(result) => Ok(result),
            _ => Err(ClientError::Malformed(
                "expected how setting the app's root level went".into(),
            )),
        }
    }

    /// Sets the computer's install policy: `mode` and the whole `allowlist`. Loosening it waits
    /// for one administrator approval when the caller is not an administrator, so the answer is
    /// awaited as long as su would wait. The error says why it was refused.
    pub fn set_install_policy(
        &mut self,
        policy: &crate::install_policy::InstallPolicy,
    ) -> Result<(), ClientError> {
        match self.exchange(
            request::Body::SetInstallPolicy(types::SetInstallPolicy {
                mode: policy.mode.code().to_string(),
                allowlist: policy.allowlist_text(),
            }),
            self.timeout.max(crate::root_elevation::ANSWER_TIMEOUT),
        )? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the install policy to be set".into(),
            )),
        }
    }

    /// Sets how `account`'s root requests are approved: "admin" or "owner"; the caller's own
    /// when `account` is empty. Switching to "owner" waits for one administrator approval when
    /// the caller is not an administrator, so the answer is awaited as long as su would wait.
    pub fn set_root_approval(&mut self, mode: &str, account: &str) -> Result<(), ClientError> {
        match self.exchange(
            request::Body::SetRootApproval(types::SetRootApproval {
                mode: mode.to_string(),
                account: account.to_string(),
            }),
            self.timeout.max(crate::root_elevation::ANSWER_TIMEOUT),
        )? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the root approval mode to be set".into(),
            )),
        }
    }

    /// Makes sure the caller's Android is ready: starts it when it is stopped, and waits at
    /// most `timeout` for it to have finished booting with its agent connected. `waiting` is
    /// called once whenever the state it waits through changes, so the caller can show
    /// progress. A start that fails, or an Android that has stalled, is an error carrying the
    /// reason the service gives.
    ///
    /// It waits on a watch of the status ([`HostApiClient::watch_status`]) that `watch` opens
    /// on a connection of its own the first time it has to wait, which tells each change as it
    /// happens; the time limit bounds that one wait, and nothing asks on a timer.
    pub fn ensure_running(
        &mut self,
        timeout: Duration,
        watch: impl FnOnce() -> Result<StatusStream, ClientError>,
        mut waiting: impl FnMut(SessionState),
    ) -> Result<(), ClientError> {
        let deadline = Instant::now() + timeout;
        let mut status = self.status()?;
        let mut started = false;
        let mut last = None;
        let mut watch = Some(watch);
        let mut stream: Option<StatusStream> = None;
        loop {
            match status.state {
                SessionState::Active | SessionState::Dozing | SessionState::Frozen => return Ok(()),
                SessionState::Stalled => {
                    return Err(ClientError::Service {
                        code: ErrorCode::Unavailable,
                        detail: status.problem.unwrap_or_else(|| {
                            "Android runs but has taken too long to be ready".into()
                        }),
                    })
                }
                SessionState::Stopped if started => {
                    return Err(ClientError::Service {
                        code: ErrorCode::Unavailable,
                        detail: status
                            .last_reason
                            .unwrap_or_else(|| "Android stopped while it was starting".into()),
                    })
                }
                SessionState::Stopped => {
                    started = true;
                    status = self.start()?;
                    continue;
                }
                SessionState::Starting | SessionState::Stopping => {}
            }
            if last != Some(status.state) {
                last = Some(status.state);
                waiting(status.state);
            }
            // A start asked for while it was stopping goes in once it has stopped.
            status = next_status(&mut stream, &mut watch, deadline)?;
        }
    }

    /// Asks the caller's Android to end a task, as when the user closes its window.
    pub fn close_task(&mut self, task_id: i32) -> Result<(), ClientError> {
        self.done(request::Body::CloseTask(types::CloseTask { task_id }))
    }

    /// Asks the caller's Android to end every process of an app and give its memory back,
    /// even one a widget or a foreground service keeps running: the user's Stop.
    pub fn stop_app(&mut self, package_name: &str) -> Result<(), ClientError> {
        self.done(request::Body::StopApp(types::StopApp {
            package_name: package_name.to_string(),
        }))
    }

    /// Asks the caller's Android to start an app in a new task of its own.
    pub fn launch_app(&mut self, package_name: &str) -> Result<(), ClientError> {
        self.done(request::Body::LaunchApp(types::LaunchApp {
            package_name: package_name.into(),
            new_window: false,
        }))
    }

    /// Asks the caller's Android to start another task of an app that supports several
    /// windows, even when it has one, in a window of its own.
    pub fn new_window(&mut self, package_name: &str) -> Result<(), ClientError> {
        self.done(request::Body::LaunchApp(types::LaunchApp {
            package_name: package_name.into(),
            new_window: true,
        }))
    }

    /// Asks the caller's Android to give a task the client size of its window, in Android
    /// display pixels, as when the user resizes the window. `live` is true while the user is
    /// still dragging the window's edge: the task takes the size without being reconfigured,
    /// and the resize with `live` false at the end of the drag reconfigures it once.
    pub fn resize_task(
        &mut self,
        task_id: i32,
        width: u32,
        height: u32,
        live: bool,
    ) -> Result<(), ClientError> {
        self.done(request::Body::ResizeTask(types::ResizeTask {
            task_id,
            width,
            height,
            live,
        }))
    }

    /// Asks the caller's Android to draw a task at `density_dpi`, as when its window moves
    /// to a monitor of another scale. With `forced`, the task's app is set to System (forced)
    /// scaling: Android gives the task the density without relaunching its activity, or gives
    /// it none.
    pub fn set_task_density(
        &mut self,
        task_id: i32,
        density_dpi: u32,
        forced: bool,
    ) -> Result<(), ClientError> {
        self.done(request::Body::SetTaskDensity(types::SetTaskDensity {
            task_id,
            density_dpi,
            // Never set: Android redraws or recreates the task at a new density on its own.
            recreate: false,
            forced,
        }))
    }

    /// Asks the caller's Android to draw an app overlay window alone at `density_dpi`, the
    /// density of the monitor its window is on, or at its app's own density again with 0.
    pub fn set_overlay_density(
        &mut self,
        overlay_id: i32,
        density_dpi: u32,
    ) -> Result<(), ClientError> {
        self.done(request::Body::SetOverlayDensity(types::SetOverlayDensity {
            overlay_id,
            density_dpi,
        }))
    }

    /// Tells the caller's Android which apps start below the title bar, which keep their focus
    /// while another app's window has it, which draw in the title bar with the contract forced,
    /// and which draw there themselves once given the desktop caption insets.
    pub fn set_caption_compat(
        &mut self,
        below_title_bar: &[String],
        keep_focus: &[String],
        title_bar_contract: &[String],
        desktop_caption: &[String],
    ) -> Result<(), ClientError> {
        self.done(request::Body::SetCaptionCompat(types::SetCaptionCompat {
            below_title_bar: below_title_bar.to_vec(),
            keep_focus: keep_focus.to_vec(),
            title_bar_contract: title_bar_contract.to_vec(),
            desktop_caption: desktop_caption.to_vec(),
        }))
    }

    /// Tells the caller's Android the title bar band the task windows draw at each density a
    /// task can draw at on the host's monitors.
    pub fn set_caption_geometry(
        &mut self,
        bands: &[crate::tasks::DensityCaption],
    ) -> Result<(), ClientError> {
        self.done(request::Body::SetCaptionGeometry(
            types::SetCaptionGeometry {
                caption: bands
                    .iter()
                    .map(|band| types::DensityCaption {
                        density_dpi: band.density_dpi,
                        height: band.height,
                        start_width: band.start_width,
                        end_width: band.end_width,
                        app_drawn_height: band.app_drawn_height,
                    })
                    .collect(),
            },
        ))
    }

    /// Asks the caller's Android to give a task a top inset of `height` pixels, which its
    /// window's title bar covers, or of `app_drawn_height` pixels while the task's app draws
    /// its own title bar.
    pub fn set_task_caption(
        &mut self,
        task_id: i32,
        height: u32,
        start_width: u32,
        end_width: u32,
        app_drawn_height: u32,
    ) -> Result<(), ClientError> {
        self.done(request::Body::SetTaskCaption(types::SetTaskCaption {
            task_id,
            height,
            start_width,
            end_width,
            app_drawn_height,
        }))
    }

    /// Asks the caller's Android to keep a task that leaves freeform for fullscreen inside its
    /// window (`in_window`), or to let it fill the screen.
    pub fn set_task_full_screen(
        &mut self,
        task_id: i32,
        in_window: bool,
    ) -> Result<(), ClientError> {
        self.done(request::Body::SetTaskFullScreen(types::SetTaskFullScreen {
            task_id,
            in_window,
        }))
    }

    /// Asks the caller's Android to give the task `width` by `height` when the activity on top
    /// of it now finishes, before the activity below resumes; 0 by 0 takes the size away.
    pub fn set_task_return_size(
        &mut self,
        task_id: i32,
        width: u32,
        height: u32,
    ) -> Result<(), ClientError> {
        self.done(request::Body::SetTaskReturnSize(types::SetTaskReturnSize {
            task_id,
            width,
            height,
        }))
    }

    /// Asks the caller's Android to give the task `width` by `height` when an activity that
    /// declares a fixed orientation the task's size does not have starts on it, before that
    /// activity is first laid out; 0 by 0 takes the size away.
    pub fn set_task_turn_size(
        &mut self,
        task_id: i32,
        width: u32,
        height: u32,
    ) -> Result<(), ClientError> {
        self.done(request::Body::SetTaskTurnSize(types::SetTaskTurnSize {
            task_id,
            width,
            height,
        }))
    }

    /// Asks the caller's Android for the current frame of a task whose window has none yet:
    /// it is sent even when nothing in it changed.
    pub fn request_task_frame(&mut self, task_id: i32) -> Result<(), ClientError> {
        self.done(request::Body::RequestTaskFrame(types::RequestTaskFrame {
            task_id,
        }))
    }

    /// Carries out `request` against the caller's Android.
    pub fn request(&mut self, request: &TaskRequest) -> Result<(), ClientError> {
        match request {
            TaskRequest::Close { task_id } => self.close_task(*task_id),
            TaskRequest::Launch { package_name } => self.launch_app(package_name),
            TaskRequest::NewWindow { package_name } => self.new_window(package_name),
            TaskRequest::OpenAppSettings { package_name, page } => {
                self.open_app_settings_page(Some(package_name), *page)
            }
            TaskRequest::Resize {
                task_id,
                width,
                height,
                live,
            } => self.resize_task(*task_id, *width, *height, *live),
            TaskRequest::SetDensity {
                task_id,
                density_dpi,
                forced,
            } => self.set_task_density(*task_id, *density_dpi, *forced),
            TaskRequest::SetOverlayDensity {
                overlay_id,
                density_dpi,
            } => self.set_overlay_density(*overlay_id, *density_dpi),
            TaskRequest::SetCaption {
                task_id,
                height,
                start_width,
                end_width,
                app_drawn_height,
            } => self.set_task_caption(
                *task_id,
                *height,
                *start_width,
                *end_width,
                *app_drawn_height,
            ),
            TaskRequest::SetFullScreen { task_id, in_window } => {
                self.set_task_full_screen(*task_id, *in_window)
            }
            TaskRequest::SetReturnSize {
                task_id,
                width,
                height,
            } => self.set_task_return_size(*task_id, *width, *height),
            TaskRequest::SetTurnSize {
                task_id,
                width,
                height,
            } => self.set_task_turn_size(*task_id, *width, *height),
            TaskRequest::RequestFrame { task_id } => self.request_task_frame(*task_id),
            TaskRequest::AnswerKeys { press_id, outcome } => {
                self.answer_window_keys(*press_id, *outcome)
            }
            TaskRequest::CaptionCompat {
                below_title_bar,
                keep_focus,
                title_bar_contract,
                desktop_caption,
            } => self.set_caption_compat(
                below_title_bar,
                keep_focus,
                title_bar_contract,
                desktop_caption,
            ),
            TaskRequest::CaptionGeometry { bands } => self.set_caption_geometry(bands),
            TaskRequest::WindowsShown { shown } => self.set_windows_shown(*shown),
            TaskRequest::TasksShown { task_ids } => self.set_tasks_shown(task_ids),
            TaskRequest::StopApp { package_name } => self.stop_app(package_name),
            TaskRequest::LaunchShortcut {
                package_name,
                shortcut_id,
            } => self.launch_shortcut(package_name, shortcut_id),
            TaskRequest::AnswerPinShortcut {
                request_id,
                accepted,
            } => self.answer_pin_shortcut(*request_id, *accepted),
        }
    }

    /// Asks the caller's Android to start one of an app's shortcuts in a task of its own, as
    /// its jump list task or desktop shortcut does.
    pub fn launch_shortcut(
        &mut self,
        package_name: &str,
        shortcut_id: &str,
    ) -> Result<(), ClientError> {
        self.done(request::Body::LaunchShortcut(types::LaunchShortcut {
            package_name: package_name.into(),
            shortcut_id: shortcut_id.into(),
        }))
    }

    /// Gives the caller's Android the user's answer to an app's request to put a shortcut on
    /// the desktop.
    pub fn answer_pin_shortcut(
        &mut self,
        request_id: u32,
        accepted: bool,
    ) -> Result<(), ClientError> {
        self.done(request::Body::AnswerPinShortcut(types::AnswerPinShortcut {
            request_id,
            accepted,
        }))
    }

    /// Watches the app tasks of the caller's Android. The connection carries nothing else
    /// from here on, so the client is used up.
    pub fn watch_tasks(self) -> Result<TaskStream, ClientError> {
        self.watch_tasks_as(false)
    }

    /// Watches the tasks as the caller's window manager, which shows them as windows: the
    /// stream carries the keys of `dsa key` too, and the window manager answers each press
    /// ([`TaskRequest::AnswerKeys`]). The connection carries nothing else from here on.
    pub fn watch_tasks_as_window_manager(self) -> Result<TaskStream, ClientError> {
        self.watch_tasks_as(true)
    }

    fn watch_tasks_as(mut self, window_manager: bool) -> Result<TaskStream, ClientError> {
        match self.exchange(
            request::Body::WatchTasks(types::WatchTasks { window_manager }),
            self.timeout,
        )? {
            response::Body::Tasks(tasks) => Ok(TaskStream {
                connection: self.connection,
                current: tasks_from_wire(tasks),
            }),
            _ => Err(ClientError::Malformed("expected the list of tasks".into())),
        }
    }

    /// Reads the guest log of the caller's Android: the records the service holds that pass
    /// `filter`, then each new one; with `dump`, what Android's log holds now, then the end.
    /// The connection carries nothing else from here on, so the client is used up.
    pub fn watch_log(
        mut self,
        filter: &LogFilter,
        dump: bool,
    ) -> Result<crate::guest_log_api::LogReader, ClientError> {
        match self.exchange(
            request::Body::WatchLog(filter.to_host_api(dump)),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(crate::guest_log_api::LogReader::new(self.connection)),
            _ => Err(ClientError::Malformed(
                "expected the answer that the log is sent".into(),
            )),
        }
    }

    /// Gathers the diagnostics of the caller's Android and of DSA on this computer into one
    /// zip archive. The connection carries nothing else from here on, so the client is used up.
    pub fn collect_diagnostics(
        mut self,
    ) -> Result<crate::guest_log_api::DiagnosticsReader, ClientError> {
        match self.exchange(
            request::Body::CollectDiagnostics(types::CollectDiagnostics {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(crate::guest_log_api::DiagnosticsReader::new(
                self.connection,
            )),
            _ => Err(ClientError::Malformed(
                "expected the answer that the diagnostics are gathered".into(),
            )),
        }
    }

    /// Streams input to the caller's Android. The connection carries nothing else from here
    /// on, so the client is used up.
    pub fn stream_input(mut self) -> Result<InputStream, ClientError> {
        match self.exchange(
            request::Body::StreamInput(types::StreamInput {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(InputStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that input may be sent".into(),
            )),
        }
    }

    /// Carries the clipboard between the host and the caller's Android. The connection carries
    /// nothing else from here on, so the client is used up.
    pub fn watch_clipboard(mut self) -> Result<ClipboardStream, ClientError> {
        match self.exchange(
            request::Body::WatchClipboard(types::WatchClipboard {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(ClipboardStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that the clipboard is carried".into(),
            )),
        }
    }

    /// Carries the location between the host and the caller's Android: the client hears when
    /// the Android wants it and sends what the host's location service reports. The
    /// connection carries nothing else from here on, so the client is used up.
    pub fn watch_location(mut self) -> Result<LocationStream, ClientError> {
        match self.exchange(
            request::Body::WatchLocation(types::WatchLocation {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(LocationStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that the location is carried".into(),
            )),
        }
    }

    /// Serves the speech and spelling of the caller's Android: the client hears each request
    /// of its text-to-speech engine, speech recognition service and spell checker, and sends
    /// the answers. The connection carries nothing else from here on, so the client is used up.
    pub fn serve_language_services(mut self) -> Result<LanguageServiceStream, ClientError> {
        match self.exchange(
            request::Body::ServeLanguageServices(types::ServeLanguageServices {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(LanguageServiceStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that speech and spelling are served".into(),
            )),
        }
    }

    /// Serves the Bluetooth of the caller's Android: the client hears each of its Bluetooth
    /// messages, and sends the host's. The connection carries nothing else from here on, so the
    /// client is used up.
    pub fn serve_bluetooth(mut self) -> Result<BluetoothServiceStream, ClientError> {
        match self.exchange(
            request::Body::ServeBluetooth(types::ServeBluetooth {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(BluetoothServiceStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that Bluetooth is served".into(),
            )),
        }
    }

    /// Gives the caller's Android the system settings of the caller's host session.
    pub fn set_system_settings(&mut self, settings: &SystemSettings) -> Result<(), ClientError> {
        self.done(request::Body::SetSystemSettings(types::SetSystemSettings {
            settings: Some(settings.to_wire()),
        }))
    }

    /// Carries the caller's game controllers to its Android, and their rumble back. The
    /// connection carries nothing else from here on, so the client is used up.
    pub fn watch_gamepads(mut self) -> Result<GamepadStream, ClientError> {
        match self.exchange(
            request::Body::WatchGamepads(types::WatchGamepads {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(GamepadStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that the controllers are carried".into(),
            )),
        }
    }

    /// The caller's window settings for every app that has any.
    pub fn app_window_settings(&mut self) -> Result<Vec<AppWindowSettings>, ClientError> {
        Ok(self.app_windows()?.apps)
    }

    /// The caller's window settings for every app that has any, with the full screen choices
    /// every app without its own follows: what a window manager reads.
    pub fn app_windows(&mut self) -> Result<AppWindows, ClientError> {
        let body = request::Body::ListAppWindowSettings(types::ListAppWindowSettings {});
        match self.exchange(body, self.timeout)? {
            response::Body::AppWindowSettings(list) => Ok(AppWindows {
                apps: list.apps.iter().map(AppWindowSettings::from_wire).collect(),
                defaults: FullScreenDefaults::from_wire(list.defaults.as_ref()),
            }),
            _ => Err(ClientError::Malformed(
                "expected the window settings of apps".into(),
            )),
        }
    }

    /// Replaces the caller's window settings for one app, and returns every app's as they are
    /// now.
    pub fn set_app_window_settings(
        &mut self,
        app: &AppWindowSettings,
    ) -> Result<Vec<AppWindowSettings>, ClientError> {
        let body = request::Body::SetAppWindowSettings(types::SetAppWindowSettings {
            app: Some(app.to_wire()),
        });
        app_windows_report(self.exchange(body, self.timeout)?)
    }

    /// Installs the APK called `name`, of `size` bytes read from `content`, in the caller's
    /// Android, and returns how the install ended: a refusal by Android is an outcome, not an
    /// error. An error means the APK did not get there. The connection ends with the install,
    /// so the client is used up.
    pub fn install_apk(
        self,
        name: &str,
        size: u64,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, ClientError> {
        self.install_apk_with_libraries(name, size, &NativeLibraries::new(), content)
    }

    /// Installs an APK as [`install_apk`](Self::install_apk) does, saying which native
    /// libraries it holds ([`crate::apk::ApkFile::native_libraries`]), from which the service
    /// chooses the ABI it is installed for.
    pub fn install_apk_with_libraries(
        self,
        name: &str,
        size: u64,
        libraries: &NativeLibraries,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, ClientError> {
        self.install(name, size, libraries, &[], content)
    }

    /// Installs an app made of several files in the caller's Android: `parts` names them, and
    /// their bytes are read from `content` one after another, in that order. `name` is the
    /// bundle they come from, and `libraries` the native libraries of its APKs among the
    /// parts, together. Otherwise as [`install_apk`](Self::install_apk).
    pub fn install_parts(
        self,
        name: &str,
        parts: &[InstallPart],
        libraries: &NativeLibraries,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, ClientError> {
        let size = parts.iter().map(|part| part.size).sum();
        self.install(name, size, libraries, parts, content)
    }

    fn install(
        mut self,
        name: &str,
        size: u64,
        libraries: &NativeLibraries,
        parts: &[InstallPart],
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, ClientError> {
        let id = self.next_id;
        match self.exchange(
            request::Body::InstallApk(types::InstallApk {
                name: name.to_string(),
                size,
                native_libraries: libraries.to_wire(),
                parts: parts.iter().map(InstallPart::to_wire).collect(),
            }),
            self.timeout,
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
            if send(
                &mut *self.connection,
                Body::ApkChunk(types::ApkChunk {
                    data: piece[..length].to_vec(),
                }),
            )
            .is_err()
            {
                break;
            }
            left -= length as u64;
        }
        if let Some(error) = failed {
            self.connection.close();
            return Err(ClientError::Service {
                code: ErrorCode::InstallRefused,
                detail: format!("the APK could not be read: {error}"),
            });
        }
        match self.answer(id, INSTALL_ANSWER_WAIT)? {
            response::Body::InstallResult(result) => Ok(InstallOutcome::from_wire(result)),
            _ => Err(ClientError::Malformed(
                "expected how the install ended".into(),
            )),
        }
    }

    /// Receives the web links the caller's Android opens, for the host's browser. The
    /// connection carries nothing else from here on, so the client is used up.
    pub fn watch_links(mut self) -> Result<LinkStream, ClientError> {
        match self.exchange(
            request::Body::WatchLinks(types::WatchLinks {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(LinkStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that links are sent".into(),
            )),
        }
    }

    /// Watches the accessibility tree of the caller's task `task_id`: its tree and the answers
    /// to actions arrive on the stream, which also sends the actions. The caller's Android
    /// reads the tree until the stream is dropped. The connection carries nothing else from
    /// here on, so the client is used up.
    pub fn watch_accessibility(self, task_id: i32) -> Result<AccessibilityStream, ClientError> {
        self.watch_tree(types::WatchAccessibility {
            task_id,
            widget_id: 0,
        })
    }

    /// Watches the accessibility tree of the caller's desktop widget `widget_id`: the nodes
    /// of the widget's own views, with bounds in pixels of its image. Otherwise the same as
    /// [`HostApiClient::watch_accessibility`]: the caller's Android reads the widget's nodes
    /// until the stream is dropped, and the client is used up.
    pub fn watch_widget_accessibility(
        self,
        widget_id: i32,
    ) -> Result<AccessibilityStream, ClientError> {
        self.watch_tree(types::WatchAccessibility {
            task_id: 0,
            widget_id,
        })
    }

    fn watch_tree(
        mut self,
        watch: types::WatchAccessibility,
    ) -> Result<AccessibilityStream, ClientError> {
        match self.exchange(request::Body::WatchAccessibility(watch), self.timeout)? {
            response::Body::Done(_) => Ok(AccessibilityStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that the tree is watched".into(),
            )),
        }
    }

    /// Sends `file` to the caller's Android, which asks the user which app opens or takes it.
    /// Returns once Android has asked. The connection ends with the transfer, so the client
    /// is used up.
    pub fn open_file(mut self, file: &FileTransfer) -> Result<(), ClientError> {
        let action = match file.action {
            FileAction::View => types::FileAction::View,
            FileAction::Send => types::FileAction::Send,
        };
        let id = self.next_id;
        self.exchange(
            request::Body::OpenFile(types::OpenFile {
                name: file.name.clone(),
                size: file.content.len() as u64,
                action: action as i32,
                package: file.package.clone(),
            }),
            self.timeout,
        )
        .and_then(|body| match body {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the answer that the file is taken".into(),
            )),
        })?;
        for piece in file.content.chunks(files::LOCAL_CHUNK_BYTES) {
            send(
                &mut *self.connection,
                Body::FileChunk(types::FileChunk {
                    data: piece.to_vec(),
                }),
            )
            .map_err(ClientError::Transport)?;
        }
        match self.answer(id, FILE_ANSWER_WAIT)? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the answer that Android has the file".into(),
            )),
        }
    }

    /// Watches the state of the caller's Android, why it last stopped and its VM, and the
    /// saves of settings. The first [`StatusStream::next`] gives the state as it is; each later
    /// one waits for a change. The connection carries nothing else from here on, so the client
    /// is used up.
    pub fn watch_status(mut self) -> Result<StatusStream, ClientError> {
        match self.exchange(
            request::Body::WatchStatus(types::WatchStatus {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(StatusStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that the status is watched".into(),
            )),
        }
    }

    /// Watches the notifications of the caller's Android. The connection carries nothing
    /// else from here on, so the client is used up.
    pub fn watch_notifications(mut self) -> Result<NotificationStream, ClientError> {
        match self.exchange(
            request::Body::WatchNotifications(types::WatchNotifications {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(NotificationStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that notifications are watched".into(),
            )),
        }
    }

    /// Passes what the user did with a notification on the host to the caller's Android.
    pub fn act_on_notification(&mut self, action: &NotificationAction) -> Result<(), ClientError> {
        let act = match action {
            NotificationAction::Open { key } => types::ActOnNotification {
                key: key.clone(),
                action: types::NotificationAction::Open as i32,
                ..Default::default()
            },
            NotificationAction::Dismiss { key } => types::ActOnNotification {
                key: key.clone(),
                action: types::NotificationAction::Dismiss as i32,
                ..Default::default()
            },
            NotificationAction::Button {
                key,
                button,
                title,
                reply,
            } => types::ActOnNotification {
                key: key.clone(),
                action: types::NotificationAction::Button as i32,
                button: *button,
                button_title: title.clone(),
                reply_text: reply.clone(),
            },
        };
        self.done(request::Body::ActOnNotification(act))
    }

    /// Watches the print jobs of the caller's Android. The connection carries nothing else
    /// from here on, so the client is used up.
    pub fn watch_print_jobs(mut self) -> Result<PrintStream, ClientError> {
        match self.exchange(
            request::Body::WatchPrintJobs(types::WatchPrintJobs {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(PrintStream {
                connection: self.connection,
                arriving: None,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that print jobs are watched".into(),
            )),
        }
    }

    /// The apps that run in the background in the caller's Android, and its media sessions.
    pub fn background_apps(
        &mut self,
    ) -> Result<(Vec<BackgroundApp>, Vec<MediaSession>), ClientError> {
        match self.exchange(
            request::Body::ListBackgroundApps(types::ListBackgroundApps {}),
            self.timeout,
        )? {
            response::Body::BackgroundApps(list) => Ok(background_from_wire(list)),
            _ => Err(ClientError::Malformed(
                "expected the apps that run in the background".into(),
            )),
        }
    }

    /// Asks the app that prints one of the caller's Android's print jobs for its document laid
    /// out as `layout`. The document comes on the connection that watches print jobs, with
    /// `layout_id`.
    pub fn lay_out_print_job(
        &mut self,
        job_id: u32,
        layout_id: u32,
        layout: &PrintLayout,
    ) -> Result<(), ClientError> {
        self.done(request::Body::LayOutPrintJob(layout_to_wire(
            job_id, layout_id, layout,
        )))
    }

    /// Tells the caller's Android that the client reads a document it was given in the memory
    /// Android shares for print documents no more ([`PrintPdf::InRegion`]).
    pub fn release_print_job_document(
        &mut self,
        job_id: u32,
        layout_id: u32,
    ) -> Result<(), ClientError> {
        self.done(request::Body::ReleasePrintJobDocument(
            types::ReleasePrintJobDocument { job_id, layout_id },
        ))
    }

    /// Tells the caller's Android what became of one of its print jobs.
    pub fn report_print_job(
        &mut self,
        job_id: u32,
        outcome: &PrintOutcome,
    ) -> Result<(), ClientError> {
        let (outcome, message) = match outcome {
            PrintOutcome::Printed => (types::PrintOutcome::Printed, String::new()),
            PrintOutcome::Canceled => (types::PrintOutcome::Canceled, String::new()),
            PrintOutcome::Failed(why) => (types::PrintOutcome::Failed, why.clone()),
        };
        self.done(request::Body::ReportPrintJob(types::ReportPrintJob {
            job_id,
            outcome: outcome as i32,
            message,
        }))
    }

    /// Watches the address lookups of the caller's Android. The connection carries nothing
    /// else from here on, so the client is used up.
    pub fn watch_geocoding(mut self) -> Result<GeocodeStream, ClientError> {
        match self.exchange(
            request::Body::WatchGeocoding(types::WatchGeocoding {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(GeocodeStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that lookups are watched".into(),
            )),
        }
    }

    /// Tells the caller's Android what one of its lookups found.
    pub fn report_geocode(
        &mut self,
        query_id: u32,
        outcome: &GeocodeOutcome,
    ) -> Result<(), ClientError> {
        self.done(request::Body::ReportGeocode(geocode::report_to_host_api(
            query_id, outcome,
        )))
    }

    /// Watches what the apps of the caller's Android share with the host. The connection
    /// carries nothing else from here on, so the client is used up.
    pub fn watch_shares(mut self) -> Result<ShareStream, ClientError> {
        match self.exchange(
            request::Body::WatchShares(types::WatchShares {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(ShareStream {
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that shares are watched".into(),
            )),
        }
    }

    /// Tells the caller's Android what became of one of its shares.
    pub fn report_share(
        &mut self,
        share_id: u32,
        outcome: &ShareOutcome,
    ) -> Result<(), ClientError> {
        self.done(request::Body::ReportShare(outcome.to_host_api(share_id)))
    }

    /// Watches which app each output of the caller's Android's sound plays and its volume. The
    /// connection carries nothing else from here on, so the client is used up.
    pub fn watch_app_audio(mut self) -> Result<AppAudioStream, ClientError> {
        match self.exchange(
            request::Body::WatchAppAudio(types::WatchAppAudio {}),
            self.timeout,
        )? {
            response::Body::AppAudio(list) => Ok(AppAudioStream {
                streams: app_audio::streams_from_host_api(list),
                connection: self.connection,
            }),
            _ => Err(ClientError::Malformed(
                "expected the outputs of Android's sound".into(),
            )),
        }
    }

    /// Gives the caller's Android the volume the user set for one of its apps on the host.
    pub fn set_app_volume(&mut self, change: &VolumeChange) -> Result<(), ClientError> {
        self.done(request::Body::SetAppVolume(change.to_host_api()))
    }

    /// Watches the apps that run in the background in the caller's Android. The connection
    /// carries nothing else from here on, so the client is used up.
    pub fn watch_background(mut self) -> Result<BackgroundStream, ClientError> {
        match self.exchange(
            request::Body::WatchBackgroundApps(types::WatchBackgroundApps {}),
            self.timeout,
        )? {
            response::Body::BackgroundApps(list) => {
                let (apps, media) = background_from_wire(list);
                Ok(BackgroundStream {
                    apps,
                    media,
                    connection: self.connection,
                })
            }
            _ => Err(ClientError::Malformed(
                "expected the apps that run in the background".into(),
            )),
        }
    }

    /// Passes what the user did with an app that runs in the background to the caller's
    /// Android.
    pub fn act_on_background(
        &mut self,
        package: &str,
        command: BackgroundCommand,
    ) -> Result<(), ClientError> {
        let (kind, action) = match command {
            BackgroundCommand::Open => (types::BackgroundAppCommand::Open, 0),
            BackgroundCommand::Action(index) => (
                types::BackgroundAppCommand::Action,
                i32::try_from(index).unwrap_or(i32::MAX),
            ),
            BackgroundCommand::Stop => (types::BackgroundAppCommand::Stop, 0),
        };
        self.done(request::Body::ActOnBackgroundApp(
            types::ActOnBackgroundApp {
                package_name: package.to_string(),
                command: kind as i32,
                action,
            },
        ))
    }

    /// Runs a media key's command on the package's media session.
    pub fn control_media(
        &mut self,
        package: &str,
        command: MediaCommand,
    ) -> Result<(), ClientError> {
        let command = match command {
            MediaCommand::Play => types::MediaCommand::Play,
            MediaCommand::Pause => types::MediaCommand::Pause,
            MediaCommand::Next => types::MediaCommand::Next,
            MediaCommand::Previous => types::MediaCommand::Previous,
            MediaCommand::Stop => types::MediaCommand::Stop,
        };
        self.done(request::Body::ControlMedia(types::ControlMedia {
            package_name: package.to_string(),
            command: command as i32,
        }))
    }

    /// What the caller's Android has installed of `package`, if anything. Android must be
    /// running.
    pub fn package_state(
        &mut self,
        package: &str,
    ) -> Result<Option<InstalledPackage>, ClientError> {
        match self.exchange(
            request::Body::GetPackage(types::GetPackage {
                package_name: package.to_string(),
            }),
            self.timeout
                .max(PACKAGE_QUERY_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::PackageState(state) => Ok(InstalledPackage::from_wire(state)),
            _ => Err(ClientError::Malformed(
                "expected what Android has of the package".into(),
            )),
        }
    }

    /// The pointer left a task's window with a button held (`out`): what an app in the
    /// caller's Android drags out of it, or `None` when nothing is being dragged.
    pub fn drag_out(&mut self, out: DragOut) -> Result<Option<DragOffer>, ClientError> {
        match self.exchange(
            request::Body::DragOut(types::DragOut {
                task_id: out.task_id,
                x: out.x,
                y: out.y,
                tool: out.tool,
                pointer_id: out.pointer_id,
            }),
            self.timeout.max(DRAG_OUT_WAIT + Duration::from_secs(2)),
        )? {
            response::Body::DragOffer(offer) if offer.items.is_empty() => Ok(None),
            response::Body::DragOffer(offer) => Ok(Some(DragOffer {
                drag_id: offer.drag_id,
                items: offer
                    .items
                    .into_iter()
                    .enumerate()
                    .map(|(index, item)| DragItem::from_wire(item, index))
                    .collect(),
            })),
            _ => Err(ClientError::Malformed(
                "expected what is dragged out of the window".into(),
            )),
        }
    }

    /// Part of a file of a drag [`drag_out`](Self::drag_out) handed over.
    pub fn read_drag(&mut self, read: DragRead) -> Result<DragChunk, ClientError> {
        match self.exchange(
            request::Body::ReadDrag(types::ReadDrag {
                drag_id: read.drag_id,
                item: read.item,
                offset: read.offset,
                length: read.length,
            }),
            self.timeout.max(DRAG_READ_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::DragData(data) => Ok(DragChunk {
                data: data.data,
                end: data.end,
            }),
            _ => Err(ClientError::Malformed(
                "expected part of the dragged file".into(),
            )),
        }
    }

    /// Ends a drag [`drag_out`](Self::drag_out) handed over, dropped or cancelled, so Android
    /// gives back its access to what was dragged.
    pub fn end_drag(&mut self, drag_id: u32, dropped: bool) -> Result<(), ClientError> {
        match self.exchange(
            request::Body::EndDrag(types::EndDrag { drag_id, dropped }),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed("expected Done".into())),
        }
    }

    /// The widgets the apps in the caller's Android offer, in label order.
    pub fn widget_providers(&mut self) -> Result<Vec<WidgetProvider>, ClientError> {
        self.list_widget_providers(false)
            .map(|gallery| gallery.providers)
    }

    /// The widgets the apps in the caller's Android offer, in label order, without their
    /// previews, and the icon of each app that offers one: what a gallery grouped by app
    /// shows before the user opens an app. The previews of the widgets it shows come from
    /// [`widget_previews`](Self::widget_previews).
    pub fn widget_gallery(&mut self) -> Result<WidgetGallery, ClientError> {
        self.list_widget_providers(true)
    }

    fn list_widget_providers(&mut self, lazy_previews: bool) -> Result<WidgetGallery, ClientError> {
        match self.exchange(
            request::Body::ListWidgetProviders(types::ListWidgetProviders { lazy_previews }),
            self.timeout.max(WIDGET_LIST_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::WidgetProviders(list) => Ok(WidgetGallery {
                providers: list.providers.into_iter().map(provider_from_wire).collect(),
                app_icons: list.app_icons.into_iter().map(app_icon_from_wire).collect(),
            }),
            _ => Err(ClientError::Malformed(
                "expected the widgets on offer".into(),
            )),
        }
    }

    /// The previews of the widgets `providers` names (at most
    /// [`widgets::MAX_PREVIEWS_ASKED`]), each the best its app gives, in the order asked.
    pub fn widget_previews(
        &mut self,
        providers: &[String],
    ) -> Result<Vec<WidgetPreview>, ClientError> {
        match self.exchange(
            request::Body::GetWidgetPreviews(types::GetWidgetPreviews {
                providers: providers.to_vec(),
            }),
            self.timeout
                .max(WIDGET_PREVIEW_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::WidgetPreviews(list) => {
                Ok(list.previews.into_iter().map(preview_from_wire).collect())
            }
            _ => Err(ClientError::Malformed(
                "expected the widgets' previews".into(),
            )),
        }
    }

    /// Places a new widget of `provider` and returns it, waiting at most `timeout`, which
    /// includes the user setting the widget up when its app asks them to.
    pub fn add_widget(&mut self, provider: &str, timeout: Duration) -> Result<Widget, ClientError> {
        self.add_widget_to_stack(provider, 0, timeout)
    }

    /// Places a new widget of `provider` as [`add_widget`](Self::add_widget) does, in the
    /// widget stack of `stack_with` when it is above 0: the widget takes the stack's size and is
    /// the one it shows. A widget that cannot take that size is removed again, and the error
    /// says so.
    pub fn add_widget_to_stack(
        &mut self,
        provider: &str,
        stack_with: i32,
        timeout: Duration,
    ) -> Result<Widget, ClientError> {
        match self.exchange(
            request::Body::AddWidget(types::AddWidget {
                provider: provider.to_string(),
                stack_with,
            }),
            timeout,
        )? {
            response::Body::Widget(widget) => Ok(widget_from_wire(widget)),
            _ => Err(ClientError::Malformed("expected the placed widget".into())),
        }
    }

    /// Removes a widget.
    pub fn remove_widget(&mut self, widget_id: i32) -> Result<(), ClientError> {
        self.done(request::Body::RemoveWidget(types::RemoveWidget {
            widget_id,
        }))
    }

    /// Opens the setup of a placed widget again, as its app's window, and returns the widget
    /// once the user finishes it, waiting at most `timeout`. A setup the user leaves, or a
    /// widget that cannot be set up again, is an error with the reason.
    pub fn reconfigure_widget(
        &mut self,
        widget_id: i32,
        timeout: Duration,
    ) -> Result<Widget, ClientError> {
        match self.exchange(
            request::Body::ReconfigureWidget(types::ReconfigureWidget { widget_id }),
            timeout,
        )? {
            response::Body::Widget(widget) => Ok(widget_from_wire(widget)),
            _ => Err(ClientError::Malformed(
                "expected the widget set up again".into(),
            )),
        }
    }

    /// The widgets placed on the caller's desktop, and how many places the service keeps.
    pub fn widgets(&mut self) -> Result<(Vec<Widget>, u32), ClientError> {
        match self.exchange(
            request::Body::ListWidgets(types::ListWidgets {}),
            self.timeout,
        )? {
            response::Body::Widgets(list) => Ok((
                list.widgets.into_iter().map(widget_from_wire).collect(),
                list.remembered,
            )),
            _ => Err(ClientError::Malformed("expected the placed widgets".into())),
        }
    }

    /// Remembers where a widget's window is and tells Android its size: `width` by `height`
    /// pixels on a monitor of `density_dpi`. A size of 0 only moves it.
    pub fn place_widget(
        &mut self,
        widget_id: i32,
        placement: Placement,
        width: u32,
        height: u32,
        density_dpi: u32,
    ) -> Result<(), ClientError> {
        self.done(request::Body::PlaceWidget(types::PlaceWidget {
            widget_id,
            placement: Some(placement_to_wire(placement)),
            width,
            height,
            density_dpi,
        }))
    }

    /// Makes `change` to the widget stack of `widget_id`. Every watch of the widgets hears the
    /// widgets whose placement changed placed anew.
    pub fn arrange_widget_stack(
        &mut self,
        widget_id: i32,
        change: widget_stacks::StackChange,
    ) -> Result<(), ClientError> {
        use widget_stacks::StackChange;
        let (change, other) = match change {
            StackChange::Join { onto } => (types::WidgetStackChange::Join, onto),
            StackChange::Show => (types::WidgetStackChange::Show, 0),
            StackChange::Move { to } => (
                types::WidgetStackChange::Move,
                i32::try_from(to).unwrap_or(i32::MAX),
            ),
            StackChange::TakeOut => (types::WidgetStackChange::TakeOut, 0),
            StackChange::Break => (types::WidgetStackChange::Break, 0),
        };
        self.done(request::Body::ArrangeWidgetStack(
            types::ArrangeWidgetStack {
                widget_id,
                change: change as i32,
                other,
            },
        ))
    }

    /// Passes pointer input in a widget's window to the caller's Android. `action` is one of
    /// press, move, release and cancel.
    pub fn widget_pointer(
        &mut self,
        widget_id: i32,
        action: types::PointerAction,
        pointer_id: u32,
        x: f32,
        y: f32,
    ) -> Result<(), ClientError> {
        self.done(request::Body::WidgetPointer(types::WidgetPointer {
            widget_id,
            action: action as i32,
            pointer_id,
            x,
            y,
        }))
    }

    /// Watches the widgets of the caller's Android. The connection carries nothing else from
    /// here on, so the client is used up.
    pub fn watch_widgets(mut self) -> Result<WidgetStream, ClientError> {
        match self.exchange(
            request::Body::WatchWidgets(types::WatchWidgets {}),
            self.timeout,
        )? {
            response::Body::Widgets(list) => Ok(WidgetStream {
                connection: self.connection,
                current: list.widgets.into_iter().map(widget_from_wire).collect(),
                remembered: list.remembered,
            }),
            _ => Err(ClientError::Malformed(
                "expected the widgets there are now".into(),
            )),
        }
    }

    fn done(&mut self, body: request::Body) -> Result<(), ClientError> {
        match self.exchange(body, self.timeout)? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the answer that the request was carried out".into(),
            )),
        }
    }

    fn call(&mut self, body: request::Body) -> Result<Status, ClientError> {
        match self.exchange(body, self.timeout)? {
            response::Body::Status(status) => Ok(Status {
                state: from_wire(status.state).ok_or_else(|| {
                    ClientError::Malformed(format!("unknown session state {}", status.state))
                })?,
                last_reason: Some(status.last_reason).filter(|reason| !reason.is_empty()),
                update_notice: Some(status.update_notice).filter(|notice| !notice.is_empty()),
                problem: Some(status.problem).filter(|problem| !problem.is_empty()),
                program_update: status
                    .program_update
                    .as_ref()
                    .and_then(ProgramProgress::from_wire),
            }),
            _ => Err(ClientError::Malformed("expected a status".into())),
        }
    }

    /// Sends `body` and returns the answer's body; an error answer is an error.
    fn exchange(
        &mut self,
        body: request::Body,
        timeout: Duration,
    ) -> Result<response::Body, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        send(
            &mut *self.connection,
            Body::Request(Request {
                id,
                body: Some(body),
            }),
        )
        .map_err(ClientError::Transport)?;
        self.answer(id, timeout)
    }

    /// Waits at most `timeout` for the answer to request `id` and returns its body; an error
    /// answer is an error.
    fn answer(&mut self, id: u64, timeout: Duration) -> Result<response::Body, ClientError> {
        let frame = self
            .connection
            .recv(Some(timeout))
            .map_err(ClientError::Transport)?;
        let response = match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::Response(response)),
            }) => response,
            Ok(_) => return Err(ClientError::Malformed("expected a response".into())),
            Err(error) => return Err(ClientError::Malformed(error.to_string())),
        };
        if response.id != id {
            return Err(ClientError::Malformed(format!(
                "the answer is for request {}, expected {id}",
                response.id
            )));
        }
        match response.body {
            Some(response::Body::Error(error)) => Err(ClientError::Service {
                code: ErrorCode::try_from(error.code).unwrap_or(ErrorCode::Unspecified),
                detail: error.detail,
            }),
            Some(body) => Ok(body),
            None => Err(ClientError::Malformed("an empty response".into())),
        }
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

/// The tasks of the caller's Android and every change to them, from
/// [`HostApiClient::watch_tasks`].
pub struct TaskStream {
    connection: Box<dyn Connection>,
    current: TaskList,
}

impl TaskStream {
    /// The tasks there were when the watch began.
    pub fn current(&self) -> &TaskList {
        &self.current
    }

    /// The next change, waiting at most `timeout`. `Ok(None)` means none came in time; an
    /// error means the watch has ended, and a new connection is needed for another.
    /// With [`UNTIL_CLOSED`] it waits until a change comes, the watch ends or its closer is
    /// used.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<TaskEvent>, ClientError> {
        let deadline = wait_limit(timeout).and_then(|limit| Instant::now().checked_add(limit));
        loop {
            let remaining =
                deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            let frame = match self.connection.recv(remaining) {
                Ok(frame) => frame,
                Err(TransportError::Timeout) => return Ok(None),
                Err(error) => return Err(ClientError::Transport(error)),
            };
            match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::TaskEvent(event)),
                }) => match event_from_wire(event) {
                    Some(event) => return Ok(Some(event)),
                    // A kind of change this client does not know: a newer service told it
                    // something it can do nothing with.
                    None => continue,
                },
                Ok(_) => return Err(ClientError::Malformed("expected a task event".into())),
                Err(error) => return Err(ClientError::Malformed(error.to_string())),
            }
        }
    }
}

/// A connection that carries the clipboard between the host and the caller's Android, from
/// [`HostApiClient::watch_clipboard`].
pub struct ClipboardStream {
    connection: Box<dyn Connection>,
}

impl ClipboardStream {
    /// Says that the host's clipboard got `text`. Nothing is awaited. An error means the
    /// connection has ended, and a new one is needed.
    pub fn send(&mut self, text: &str) -> Result<(), ClientError> {
        send(
            &mut *self.connection,
            Body::ClipboardText(types::ClipboardText {
                text: text.to_string(),
            }),
        )
        .map_err(ClientError::Transport)
    }

    /// Says that the host's clipboard got an image, as PNG. Nothing is awaited. A PNG that may
    /// not cross (longer than [`MAX_IMAGE_BYTES`](crate::clipboard::MAX_IMAGE_BYTES), or not a
    /// PNG) is refused here and nothing is sent. An error of the transport means the connection
    /// has ended, and a new one is needed.
    pub fn send_image(&mut self, png: &[u8]) -> Result<(), ClientError> {
        crate::clipboard::check_image(png).map_err(ClientError::Malformed)?;
        send(
            &mut *self.connection,
            Body::ClipboardImage(types::ClipboardImage { png: png.to_vec() }),
        )
        .map_err(ClientError::Transport)
    }

    /// The next text the caller's Android copied, waiting at most `timeout`; images it copied
    /// meanwhile are passed over. `Ok(None)` means none came in time; an error means the
    /// connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<String>, ClientError> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next_clip(left)? {
                Some(Clip::Text(text)) => return Ok(Some(text)),
                Some(Clip::Image(_)) if !left.is_zero() => continue,
                _ => return Ok(None),
            }
        }
    }

    /// The next text or image the caller's Android copied, waiting at most `timeout`.
    /// `Ok(None)` means none came in time; an error means the connection has ended.
    pub fn next_clip(&mut self, timeout: Duration) -> Result<Option<Clip>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::ClipboardText(clip)),
            }) => Ok(Some(Clip::Text(clip.text))),
            Ok(Envelope {
                body: Some(Body::ClipboardImage(image)),
            }) => Ok(Some(Clip::Image(image.png.into()))),
            Ok(_) => Err(ClientError::Malformed("expected a clip".into())),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// A connection that carries the caller's game controllers to its Android, from
/// [`HostApiClient::watch_gamepads`].
pub struct GamepadStream {
    connection: Box<dyn Connection>,
}

impl GamepadStream {
    /// Passes a change to a controller on. Nothing is awaited. An error means the connection
    /// has ended, and a new one is needed.
    pub fn send(&mut self, event: &GamepadEvent) -> Result<(), ClientError> {
        send(
            &mut *self.connection,
            Body::GamepadEvent(gamepad_to_wire(event)),
        )
        .map_err(ClientError::Transport)
    }

    /// The next rumble effect an app in the caller's Android played, waiting at most
    /// `timeout`. `Ok(None)` means none came in time; an error means the connection has ended.
    /// What else the service sends (the user's choices, the Games page's test) is passed over;
    /// [`GamepadStream::receive`] gives everything.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<GamepadRumble>, ClientError> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.receive(left)? {
                None => return Ok(None),
                Some(crate::gamepads::FromService::Rumble(rumble)) => return Ok(Some(rumble)),
                Some(_) if left.is_zero() => return Ok(None),
                Some(_) => {}
            }
        }
    }
}

/// The app window settings an answer carries.
fn app_windows_report(body: response::Body) -> Result<Vec<AppWindowSettings>, ClientError> {
    match body {
        response::Body::AppWindowSettings(list) => {
            Ok(list.apps.iter().map(AppWindowSettings::from_wire).collect())
        }
        _ => Err(ClientError::Malformed(
            "expected the window settings of the apps".into(),
        )),
    }
}

/// A connection that serves the speech and spelling of the caller's Android, from
/// [`HostApiClient::serve_language_services`].
pub struct LanguageServiceStream {
    connection: Box<dyn Connection>,
}

impl LanguageServiceStream {
    /// The Android's next request, waiting at most `timeout`. `Ok(None)` means none came in
    /// time; an error means the connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<control::Envelope>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::LanguageServiceFrame(frame)),
            }) => dsa_protocol::decode(&frame.control)
                .map(Some)
                .map_err(|error| ClientError::Malformed(error.to_string())),
            Ok(_) => Err(ClientError::Malformed(
                "expected a speech or spelling request".into(),
            )),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }

    /// Sends an answer to the Android. Nothing is awaited. An error means the connection has
    /// ended, and a new one is needed.
    pub fn send(&mut self, answer: &control::Envelope) -> Result<(), ClientError> {
        let frame = Body::LanguageServiceFrame(types::LanguageServiceFrame {
            control: dsa_protocol::encode(answer),
        });
        send(&mut *self.connection, frame).map_err(ClientError::Transport)
    }
}

/// A connection that serves the Bluetooth of the caller's Android, from
/// [`HostApiClient::serve_bluetooth`].
pub struct BluetoothServiceStream {
    connection: Box<dyn Connection>,
}

impl BluetoothServiceStream {
    /// The Android's next Bluetooth message, waiting at most `timeout`. `Ok(None)` means none
    /// came in time; an error means the connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<control::Envelope>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::BluetoothServiceFrame(frame)),
            }) => dsa_protocol::decode(&frame.control)
                .map(Some)
                .map_err(|error| ClientError::Malformed(error.to_string())),
            Ok(_) => Err(ClientError::Malformed(
                "expected a Bluetooth message".into(),
            )),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }

    /// Sends a message to the Android. Nothing is awaited. An error means the connection has
    /// ended, and a new one is needed.
    pub fn send(&mut self, message: &control::Envelope) -> Result<(), ClientError> {
        let frame = Body::BluetoothServiceFrame(types::BluetoothServiceFrame {
            control: dsa_protocol::encode(message),
        });
        send(&mut *self.connection, frame).map_err(ClientError::Transport)
    }
}

/// A connection that carries the location between the host and the caller's Android, from
/// [`HostApiClient::watch_location`].
pub struct LocationStream {
    connection: Box<dyn Connection>,
}

impl LocationStream {
    /// The Android's next word on whether it wants the location, waiting at most `timeout`.
    /// `Ok(None)` means none came in time; an error means the connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Wanted>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::LocationWanted(wanted)),
            }) => Ok(Some(Wanted::from_host_api(&wanted))),
            Ok(_) => Err(ClientError::Malformed(
                "expected whether the location is wanted".into(),
            )),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }

    /// Sends what the host's location service reported. Nothing is awaited. An error means
    /// the connection has ended, and a new one is needed.
    pub fn send(&mut self, event: &LocationEvent) -> Result<(), ClientError> {
        send(&mut *self.connection, event.to_host_api()).map_err(ClientError::Transport)
    }
}

/// The address lookups of the caller's Android, from [`HostApiClient::watch_geocoding`].
pub struct GeocodeStream {
    connection: Box<dyn Connection>,
}

impl GeocodeStream {
    /// The next lookup, checked, waiting at most `timeout`. `Ok(None)` means none came in
    /// time; an error means the connection has ended or the service sent something else.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<GeocodeQuery>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::GeocodeQuery(query)),
            }) => GeocodeQuery::from_host_api(&query)
                .map(Some)
                .map_err(ClientError::Malformed),
            Ok(_) => Err(ClientError::Malformed("expected an address lookup".into())),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// What the apps of the caller's Android share, from [`HostApiClient::watch_shares`].
pub struct ShareStream {
    connection: Box<dyn Connection>,
}

impl ShareStream {
    /// The next share, checked, waiting at most `timeout`. `Ok(None)` means none came in
    /// time; an error means the connection has ended or the service sent something else.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<ShareRequest>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::ShareOffer(offer)),
            }) => ShareRequest::from_host_api(offer)
                .map(Some)
                .map_err(ClientError::Malformed),
            Ok(_) => Err(ClientError::Malformed("expected a share".into())),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// A task's accessibility tree, from [`HostApiClient::watch_accessibility`].
pub struct AccessibilityStream {
    connection: Box<dyn Connection>,
}

impl AccessibilityStream {
    /// The next tree, change or action result, waiting at most `timeout`. `Ok(None)` means
    /// nothing came in time; an error means the connection has ended. A tree that breaks the
    /// rules (too many nodes, say) is an error too, and the stream should be dropped.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<GuestAccessibility>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::AccessibilityTree(tree)),
            }) => TreeUpdate::from_host_api(tree)
                .map(|tree| Some(GuestAccessibility::Tree(tree)))
                .map_err(ClientError::Malformed),
            Ok(Envelope {
                body: Some(Body::AccessibilityActionResult(result)),
            }) => Ok(Some(GuestAccessibility::ActionResult(
                ActionResult::from_host_api(result),
            ))),
            Ok(Envelope {
                body: Some(Body::AccessibilityAnnouncement(announcement)),
            }) => Ok(Some(GuestAccessibility::Announcement(
                Announcement::from_host_api(announcement),
            ))),
            Ok(_) => Err(ClientError::Malformed(
                "expected an accessibility tree".into(),
            )),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }

    /// Asks for an action on a node; its result arrives through [`AccessibilityStream::next`].
    pub fn perform(&mut self, action: &ActionRequest) -> Result<(), ClientError> {
        send(
            &mut *self.connection,
            Body::AccessibilityAction(action.to_host_api()),
        )
        .map_err(ClientError::Transport)
    }

    /// Says whether a screen reader (or another client that follows the focus) listens for
    /// the window's events: while one does, Android sends the task's focus at once.
    pub fn set_listening(&mut self, listening: bool) -> Result<(), ClientError> {
        send(
            &mut *self.connection,
            Body::AccessibilityListening(types::AccessibilityListening { listening }),
        )
        .map_err(ClientError::Transport)
    }

    /// Follows this watch until `turn` says otherwise, `stop` comes, or `bell` is closed.
    ///
    /// A thread of the watch's own waits for what Android sends with no time limit, and rings
    /// `bell` with each. This thread sleeps on `bell` and nothing else: what the window has
    /// for Android (an action a client asked for, a screen reader that came or went, the task
    /// the window shows changing) rings it too. Each time it wakes it calls `turn` once with
    /// `None`, to send what the window has through the [`AccessibilitySender`], then once with
    /// each thing that came (an `Err` when the connection ended). `deadline` bounds a wait
    /// that has a time limit of its own, such as a read of the tree for one client; `None`
    /// waits with no limit. Nothing wakes it on a timer.
    ///
    /// Returns the first [`TreeTurn`] other than [`TreeTurn::Wait`], or [`TreeTurn::End`] on the stop or
    /// the bell closing. An error says the connection cannot be shared between the two
    /// threads.
    pub fn follow(
        mut self,
        stop: &Stop,
        bell: &Bell,
        mut deadline: impl FnMut() -> Option<Instant>,
        mut turn: impl FnMut(
            &mut AccessibilitySender,
            Option<Result<GuestAccessibility, ClientError>>,
        ) -> TreeTurn,
    ) -> Result<TreeTurn, ClientError> {
        let closer = self.connection.closer().map_err(ClientError::Transport)?;
        let mut sender = AccessibilitySender(StreamSender(
            self.connection.try_clone_sender().ok_or_else(|| {
                ClientError::Transport(TransportError::Unsupported(
                    "this connection cannot send while another thread receives".into(),
                ))
            })?,
        ));
        let (events, came) = crate::queue::channel::<Result<GuestAccessibility, ClientError>>();
        came.ring(bell);
        let _closing = stop.close_on_stop(closer.clone());
        let _ringing = stop.close_on_stop(bell.closer());
        thread::scope(|scope| {
            let reading = thread::Builder::new()
                .name("dsa-accessibility-in".into())
                .spawn_scoped(scope, move || loop {
                    match self.next(UNTIL_CLOSED) {
                        Ok(None) => {}
                        Ok(Some(event)) => {
                            if events.send(Ok(event)).is_err() {
                                return;
                            }
                        }
                        Err(why) => {
                            let _ = events.send(Err(why));
                            return;
                        }
                    }
                });
            if let Err(why) = reading {
                return Err(ClientError::Malformed(format!(
                    "the watch's reader did not start: {why}"
                )));
            }
            let mut seen = 0;
            let ended = 'watching: loop {
                let next = turn(&mut sender, None);
                if next != TreeTurn::Wait {
                    break next;
                }
                for item in came.try_iter() {
                    let next = turn(&mut sender, Some(item));
                    if next != TreeTurn::Wait {
                        break 'watching next;
                    }
                }
                if stop.is_stopped() || !bell.wait_until(&mut seen, deadline()) {
                    break TreeTurn::End;
                }
            };
            // The reader ends with the connection.
            closer.close();
            Ok(ended)
        })
    }
}

/// What a watch of a tree does after one of [`AccessibilityStream::follow`]'s turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeTurn {
    /// Goes on: waits for what comes next.
    Wait,
    /// Ends this connection; the caller watches the tree again on a new one.
    Again,
    /// Ends the watch.
    End,
}

/// Sends on a watch of a tree from the thread that waits on its bell, while the watch's own
/// thread waits for what Android sends ([`AccessibilityStream::follow`]).
pub struct AccessibilitySender(StreamSender);

impl AccessibilitySender {
    /// Asks for an action on a node, as [`AccessibilityStream::perform`] does.
    pub fn perform(&mut self, action: &ActionRequest) -> Result<(), ClientError> {
        self.0.send(Body::AccessibilityAction(action.to_host_api()))
    }

    /// Says whether a screen reader listens, as [`AccessibilityStream::set_listening`] does.
    pub fn set_listening(&mut self, listening: bool) -> Result<(), ClientError> {
        self.0.send(Body::AccessibilityListening(
            types::AccessibilityListening { listening },
        ))
    }
}

/// The web links the caller's Android opens, from [`HostApiClient::watch_links`].
pub struct LinkStream {
    connection: Box<dyn Connection>,
}

impl LinkStream {
    /// The next link, waiting at most `timeout`. `Ok(None)` means none came in time; an error
    /// means the connection has ended, and a new one is needed. The link is as the service
    /// sent it: the caller checks it again before opening it.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<String>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::OpenLink(link)),
            }) => Ok(Some(link.url)),
            Ok(_) => Err(ClientError::Malformed("expected a link".into())),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// A connection that watches the apps that run in the background in the caller's Android,
/// from [`HostApiClient::watch_background`], with the apps and sessions there were when it
/// started.
pub struct BackgroundStream {
    pub apps: Vec<BackgroundApp>,
    pub media: Vec<MediaSession>,
    connection: Box<dyn Connection>,
}

impl BackgroundStream {
    /// The next change, waiting at most `timeout`. `Ok(None)` means none came in time; an
    /// error means the connection has ended, and a new watch is needed.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<BackgroundEvent>, ClientError> {
        use types::background_app_event::Body as Event;
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::BackgroundAppEvent(types::BackgroundAppEvent { body })),
            }) => match body {
                Some(Event::App(app)) => {
                    Ok(Some(BackgroundEvent::App(background_app_from_wire(app))))
                }
                Some(Event::AppRemoved(removed)) => Ok(Some(BackgroundEvent::AppRemoved {
                    package_name: removed.package_name,
                })),
                Some(Event::Media(session)) => {
                    Ok(Some(BackgroundEvent::Media(media_from_wire(session))))
                }
                Some(Event::MediaRemoved(removed)) => Ok(Some(BackgroundEvent::MediaRemoved {
                    package_name: removed.package_name,
                })),
                None => Err(ClientError::Malformed(
                    "an empty change to the apps that run in the background".into(),
                )),
            },
            Ok(_) => Err(ClientError::Malformed(
                "expected a change to the apps that run in the background".into(),
            )),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// A connection that watches the notifications of the caller's Android, from
/// [`HostApiClient::watch_notifications`].
pub struct NotificationStream {
    connection: Box<dyn Connection>,
}

impl NotificationStream {
    /// The next change to the notifications, waiting at most `timeout`. `Ok(None)` means none
    /// came in time; an error means the connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<NotificationEvent>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::Notification(n)),
            }) => Ok(Some(NotificationEvent::Posted(Notification {
                key: n.key,
                package_name: n.package_name,
                app_label: n.app_label,
                title: n.title,
                text: n.text,
                icon_png: n.icon_png,
                importance: n.importance,
                high_priority: n.high_priority,
                clearable: n.clearable,
                when_millis: n.when_millis,
                buttons: n
                    .buttons
                    .into_iter()
                    .map(|b| NotificationButton {
                        title: b.title,
                        reply: b.reply,
                        reply_label: b.reply_label,
                        reply_choices: b.reply_choices,
                        reply_choices_only: b.reply_choices_only,
                        semantic_action: b.semantic_action,
                    })
                    .collect(),
            }))),
            Ok(Envelope {
                body: Some(Body::NotificationRemoved(removed)),
            }) => Ok(Some(NotificationEvent::Removed { key: removed.key })),
            Ok(_) => Err(ClientError::Malformed("expected a notification".into())),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// The state of the caller's Android and every change to it, and the saves of settings, from
/// [`HostApiClient::watch_status`].
pub struct StatusStream {
    connection: Box<dyn Connection>,
}

impl StatusStream {
    /// What the service says next, waiting at most `timeout` ([`UNTIL_CLOSED`]: with no
    /// limit). `Ok(None)` means nothing came in time; an error means the connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<StatusNews>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::StatusChange(change)),
            }) => StatusNow::from_wire(change).map(|now| Some(StatusNews::Status(now))),
            Ok(Envelope {
                body: Some(Body::SettingsChanged(_)),
            }) => Ok(Some(StatusNews::SettingsChanged)),
            Ok(Envelope {
                body: Some(Body::AndroidVersionsChanged(_)),
            }) => Ok(Some(StatusNews::AndroidVersionsChanged)),
            Ok(_) => Err(ClientError::Malformed("expected a status".into())),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }

    /// The next status the watch tells (the one it was at when the watch began, then one for
    /// each change), passing over its other news, or a timeout at `deadline`. A command that
    /// waits for its Android to start or stop waits here, with its time limit as `deadline`.
    pub fn next_status(&mut self, deadline: Instant) -> Result<Status, ClientError> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ClientError::Transport(TransportError::Timeout));
            }
            match self.next(left)? {
                Some(StatusNews::Status(now)) => return Ok(now.status()),
                Some(_) => {}
                None => return Err(ClientError::Transport(TransportError::Timeout)),
            }
        }
    }
}

/// The next status from `stream`, which `open` opens the first time it is needed.
fn next_status(
    stream: &mut Option<StatusStream>,
    open: &mut Option<impl FnOnce() -> Result<StatusStream, ClientError>>,
    deadline: Instant,
) -> Result<Status, ClientError> {
    if stream.is_none() {
        let open = open
            .take()
            .ok_or_else(|| ClientError::Malformed("the watch of the status ended".into()))?;
        *stream = Some(open()?);
    }
    match stream.as_mut() {
        Some(stream) => stream.next_status(deadline),
        None => Err(ClientError::Malformed(
            "the watch of the status ended".into(),
        )),
    }
}

/// Word of changes to the memory of the caller's Android, from
/// [`HostApiClient::watch_memory`].
pub struct MemoryStream {
    connection: Box<dyn Connection>,
}

impl MemoryStream {
    /// Waits at most `timeout` ([`UNTIL_CLOSED`]: with no limit) for word that the memory
    /// changed. `Ok(true)` when it came, `Ok(false)` when nothing came in time; an error means
    /// the connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<bool, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(false),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::MemoryChanged(_)),
            }) => Ok(true),
            Ok(_) => Err(ClientError::Malformed(
                "expected word that the memory changed".into(),
            )),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// The widgets of the caller's Android and every change to them, from
/// [`HostApiClient::watch_widgets`].
pub struct WidgetStream {
    connection: Box<dyn Connection>,
    current: Vec<Widget>,
    remembered: u32,
}

impl WidgetStream {
    /// The widgets there were when the watch began, with their placements.
    pub fn current(&self) -> &[Widget] {
        &self.current
    }

    /// How many widgets the service remembered a place for when the watch began.
    pub fn remembered(&self) -> u32 {
        self.remembered
    }

    /// The next change, waiting at most `timeout`. `Ok(None)` means none came in time; an
    /// error means the watch has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<WidgetEvent>, ClientError> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        let event = match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::WidgetEvent(event)),
            }) => event,
            Ok(_) => return Err(ClientError::Malformed("expected a widget event".into())),
            Err(error) => return Err(ClientError::Malformed(error.to_string())),
        };
        match event.body {
            Some(types::widget_event::Body::Placed(widget)) => {
                Ok(Some(WidgetEvent::Placed(widget_from_wire(widget))))
            }
            Some(types::widget_event::Body::Frame(frame)) => {
                Ok(Some(WidgetEvent::Frame(WidgetFrame {
                    widget_id: frame.widget_id,
                    width: frame.width,
                    height: frame.height,
                    png: frame.png,
                })))
            }
            Some(types::widget_event::Body::Removed(removed)) => Ok(Some(WidgetEvent::Removed {
                widget_id: removed.widget_id,
            })),
            None => Err(ClientError::Malformed("an empty widget event".into())),
        }
    }
}

fn provider_to_wire(provider: &WidgetProvider) -> types::WidgetProvider {
    types::WidgetProvider {
        provider: provider.provider.clone(),
        package_name: provider.package_name.clone(),
        label: provider.label.clone(),
        preview_png: provider.preview_png.clone(),
        min_width_dp: provider.min_width_dp,
        min_height_dp: provider.min_height_dp,
        default_width_dp: provider.default_width_dp,
        default_height_dp: provider.default_height_dp,
        max_width_dp: provider.max_width_dp,
        max_height_dp: provider.max_height_dp,
        resize_mode: provider.resize_mode,
        needs_configuration: provider.needs_configuration,
        app_label: provider.app_label.clone(),
        reconfigurable: provider.reconfigurable,
    }
}

fn provider_from_wire(provider: types::WidgetProvider) -> WidgetProvider {
    WidgetProvider {
        provider: provider.provider,
        package_name: provider.package_name,
        label: provider.label,
        preview_png: provider.preview_png,
        min_width_dp: provider.min_width_dp,
        min_height_dp: provider.min_height_dp,
        default_width_dp: provider.default_width_dp,
        default_height_dp: provider.default_height_dp,
        max_width_dp: provider.max_width_dp,
        max_height_dp: provider.max_height_dp,
        resize_mode: provider.resize_mode,
        needs_configuration: provider.needs_configuration,
        app_label: provider.app_label,
        reconfigurable: provider.reconfigurable,
    }
}

fn app_icon_to_wire(icon: &AppIcon) -> types::WidgetAppIcon {
    types::WidgetAppIcon {
        package_name: icon.package_name.clone(),
        icon_png: icon.png.clone(),
    }
}

fn app_icon_from_wire(icon: types::WidgetAppIcon) -> AppIcon {
    AppIcon {
        package_name: icon.package_name,
        png: icon.icon_png,
    }
}

fn preview_to_wire(preview: &WidgetPreview) -> types::WidgetPreview {
    types::WidgetPreview {
        provider: preview.provider.clone(),
        preview_png: preview.png.clone(),
        source: preview.source.to_wire(),
    }
}

fn preview_from_wire(preview: types::WidgetPreview) -> WidgetPreview {
    WidgetPreview {
        provider: preview.provider,
        png: preview.preview_png,
        source: PreviewSource::from_wire(preview.source),
    }
}

fn placement_to_wire(placement: Placement) -> types::WidgetPlacement {
    let slot = placement.stack.unwrap_or_default();
    types::WidgetPlacement {
        x: placement.x,
        y: placement.y,
        width_dp: placement.width_dp,
        height_dp: placement.height_dp,
        stack: slot.id,
        stack_order: slot.order,
        stack_shown: slot.shown,
    }
}

/// The stack a placement from the wire names: none for stack 0.
fn stack_from_wire(placement: &types::WidgetPlacement) -> Option<widget_stacks::StackSlot> {
    (placement.stack > 0).then_some(widget_stacks::StackSlot {
        id: placement.stack,
        order: placement.stack_order,
        shown: placement.stack_shown,
    })
}

/// The changes that make the placements `all` consistent ([`widget_stacks::normalized`]).
fn made_whole(all: &std::collections::BTreeMap<i32, Placement>) -> widgets::PlacementChanges {
    widget_stacks::normalized(all)
        .into_iter()
        .filter(|(widget_id, placement)| all.get(widget_id) != Some(placement))
        .map(|(widget_id, placement)| (widget_id, Some(placement)))
        .collect()
}

/// [`made_whole`] with `changes` made after it: the changes a request keeps in one step with
/// the placements it decided them from.
fn made_whole_with(
    all: &std::collections::BTreeMap<i32, Placement>,
    changes: &std::collections::BTreeMap<i32, Placement>,
) -> widgets::PlacementChanges {
    let mut keep = made_whole(all);
    keep.extend(changes.iter().map(|(widget_id, p)| (*widget_id, Some(*p))));
    keep
}

fn widget_to_wire(widget: Widget) -> types::Widget {
    types::Widget {
        widget_id: widget.widget_id,
        provider: Some(provider_to_wire(&widget.provider)),
        placement: Some(placement_to_wire(widget.placement)),
    }
}

fn widget_from_wire(widget: types::Widget) -> Widget {
    let placement = widget.placement.unwrap_or_default();
    Widget {
        widget_id: widget.widget_id,
        provider: widget.provider.map(provider_from_wire).unwrap_or_default(),
        placement: Placement {
            x: placement.x,
            y: placement.y,
            width_dp: placement.width_dp,
            height_dp: placement.height_dp,
            resized: false,
            stack: stack_from_wire(&placement),
        },
    }
}

fn frame_to_wire(frame: WidgetFrame) -> Body {
    Body::WidgetEvent(types::WidgetEvent {
        body: Some(types::widget_event::Body::Frame(types::WidgetFrame {
            widget_id: frame.widget_id,
            width: frame.width,
            height: frame.height,
            png: frame.png,
        })),
    })
}

/// A print layout on the wire, for the job `job_id`.
fn layout_to_wire(job_id: u32, layout_id: u32, layout: &PrintLayout) -> types::LayOutPrintJob {
    types::LayOutPrintJob {
        job_id,
        layout_id,
        media_width_mils: layout.media_width_mils,
        media_height_mils: layout.media_height_mils,
        landscape: layout.landscape,
        color: layout.color,
        duplex: match layout.duplex {
            Duplex::None => types::PrintDuplex::None,
            Duplex::LongEdge => types::PrintDuplex::LongEdge,
            Duplex::ShortEdge => types::PrintDuplex::ShortEdge,
        } as i32,
        dpi: layout.dpi,
        preview: layout.preview,
        pages: ranges_to_wire(&layout.pages),
    }
}

/// A print layout from the wire.
fn layout_from_wire(layout: types::LayOutPrintJob) -> PrintLayout {
    PrintLayout {
        media_width_mils: layout.media_width_mils,
        media_height_mils: layout.media_height_mils,
        landscape: layout.landscape,
        color: layout.color,
        duplex: Duplex::from_wire(layout.duplex),
        dpi: layout.dpi,
        preview: layout.preview,
        pages: ranges_from_wire(&layout.pages),
    }
}

fn ranges_to_wire(ranges: &[PageRange]) -> Vec<types::PrintPageRange> {
    ranges
        .iter()
        .take(print::MAX_RANGES)
        .map(|range| types::PrintPageRange {
            first: range.first,
            last: range.last,
        })
        .collect()
}

fn ranges_from_wire(ranges: &[types::PrintPageRange]) -> Vec<PageRange> {
    ranges
        .iter()
        .take(print::MAX_RANGES)
        .map(|range| PageRange::new(range.first, range.last))
        .collect()
}

/// Sends a document on a connection that watches print jobs: its header, then its pieces, or
/// only its header when it lies in the memory Android shares for print documents, where the
/// client reads it.
fn send_print_document(out: &Outbox, document: &PrintDocument) -> bool {
    let (in_region, region_id, region_offset) = match &document.pdf {
        PrintPdf::InRegion {
            region_id, offset, ..
        } => (true, *region_id, *offset),
        _ => (false, 0, 0),
    };
    let header = types::PrintJobDocument {
        job_id: document.job_id,
        layout_id: document.layout_id,
        size: document.pdf.size(),
        page_count: document.page_count,
        written: ranges_to_wire(&document.written),
        in_region,
        region_id,
        region_offset,
    };
    if !out.send(Body::PrintJobDocument(header)) {
        return false;
    }
    if in_region {
        return true;
    }
    let mut offset = 0usize;
    for piece in document.pdf.chunks(print::PIECE_BYTES) {
        let data = Body::PrintJobData(types::PrintJobData {
            job_id: document.job_id,
            offset: offset as u64,
            data: piece.to_vec(),
            layout_id: document.layout_id,
        });
        if !out.send(data) {
            return false;
        }
        offset += piece.len();
    }
    true
}

/// A document whose pieces are still arriving on a [`PrintStream`].
struct ArrivingDocument {
    header: types::PrintJobDocument,
    pdf: Vec<u8>,
}

/// A connection that watches the print jobs of the caller's Android, from
/// [`HostApiClient::watch_print_jobs`].
pub struct PrintStream {
    connection: Box<dyn Connection>,
    arriving: Option<ArrivingDocument>,
}

impl PrintStream {
    /// The next print job, whole document, failed layout or withdrawal, waiting at most
    /// `timeout` for each frame ([`UNTIL_CLOSED`] for no limit). `Ok(None)` means nothing whole
    /// came in time; an error means the connection has ended or the service sent something
    /// that is not about a print job.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<PrintEvent>, ClientError> {
        loop {
            let frame = match self.connection.recv(wait_limit(timeout)) {
                Ok(frame) => frame,
                Err(TransportError::Timeout) => return Ok(None),
                Err(error) => return Err(ClientError::Transport(error)),
            };
            let body = match decode(&frame) {
                Ok(Envelope { body: Some(body) }) => body,
                Ok(_) => return Err(ClientError::Malformed("expected a print job".into())),
                Err(error) => return Err(ClientError::Malformed(error.to_string())),
            };
            match body {
                Body::PrintJobOffer(offer) => {
                    return Ok(Some(PrintEvent::Job(PrintRequest {
                        job_id: offer.job_id,
                        package_name: offer.package_name,
                        app_label: offer.app_label,
                        document_name: offer.document_name,
                    })));
                }
                Body::PrintJobDocument(header) => {
                    if header.size == 0 || header.size > print::MAX_PRINT_BYTES {
                        return Err(ClientError::Malformed(format!(
                            "a print document of {} bytes",
                            header.size
                        )));
                    }
                    if header.in_region {
                        // No pieces follow: the client reads it in its own view of the memory.
                        self.arriving = None;
                        return Ok(Some(PrintEvent::Document(PrintDocument {
                            job_id: header.job_id,
                            layout_id: header.layout_id,
                            page_count: header.page_count,
                            written: ranges_from_wire(&header.written),
                            pdf: PrintPdf::InRegion {
                                region_id: header.region_id,
                                offset: header.region_offset,
                                size: header.size,
                            },
                        })));
                    }
                    self.arriving = Some(ArrivingDocument {
                        header,
                        pdf: Vec::new(),
                    });
                }
                Body::PrintJobData(piece) => {
                    let Some(arriving) = self.arriving.as_mut() else {
                        return Err(ClientError::Malformed(
                            "a piece of a print document that was not announced".into(),
                        ));
                    };
                    let received = arriving.pdf.len() as u64;
                    let end = received + piece.data.len() as u64;
                    let in_place = piece.job_id == arriving.header.job_id
                        && piece.layout_id == arriving.header.layout_id
                        && piece.offset == received
                        && end <= arriving.header.size;
                    if !in_place {
                        return Err(ClientError::Malformed(
                            "a piece of a print document out of place".into(),
                        ));
                    }
                    if arriving.pdf.is_empty() {
                        arriving.pdf.reserve_exact(arriving.header.size as usize);
                    }
                    arriving.pdf.extend_from_slice(&piece.data);
                    if (arriving.pdf.len() as u64) < arriving.header.size {
                        continue;
                    }
                    let Some(ArrivingDocument { header, pdf }) = self.arriving.take() else {
                        continue;
                    };
                    return Ok(Some(PrintEvent::Document(PrintDocument {
                        job_id: header.job_id,
                        layout_id: header.layout_id,
                        page_count: header.page_count,
                        written: ranges_from_wire(&header.written),
                        pdf: PrintPdf::Bytes(Arc::new(pdf)),
                    })));
                }
                Body::PrintJobLayoutFailed(failed) => {
                    return Ok(Some(PrintEvent::LayoutFailed {
                        job_id: failed.job_id,
                        layout_id: failed.layout_id,
                        why: failed.message,
                    }));
                }
                Body::PrintJobWithdrawn(withdrawn) => {
                    return Ok(Some(PrintEvent::Withdrawn {
                        job_id: withdrawn.job_id,
                    }));
                }
                _ => return Err(ClientError::Malformed("expected a print job".into())),
            }
        }
    }
}

fn background_app_to_wire(app: BackgroundApp) -> types::BackgroundApp {
    types::BackgroundApp {
        package_name: app.package_name,
        app_label: app.app_label,
        icon_png: app.icon_png,
        title: app.title,
        text: app.text,
        actions: app.actions,
    }
}

fn media_to_wire(session: MediaSession) -> types::MediaSession {
    let playback = match session.playback {
        Playback::Stopped => types::MediaPlayback::Stopped,
        Playback::Playing => types::MediaPlayback::Playing,
        Playback::Paused => types::MediaPlayback::Paused,
    };
    types::MediaSession {
        package_name: session.package_name,
        app_label: session.app_label,
        title: session.title,
        artist: session.artist,
        album: session.album,
        art_png: session.art_png,
        playback: playback as i32,
        can_play: session.can_play,
        can_pause: session.can_pause,
        can_next: session.can_next,
        can_previous: session.can_previous,
    }
}

fn background_to_wire(apps: Vec<BackgroundApp>, media: Vec<MediaSession>) -> types::BackgroundApps {
    types::BackgroundApps {
        apps: apps.into_iter().map(background_app_to_wire).collect(),
        media: media.into_iter().map(media_to_wire).collect(),
    }
}

fn background_event_to_wire(event: BackgroundEvent) -> Body {
    use types::background_app_event::Body as Event;
    let body = match event {
        BackgroundEvent::App(app) => Event::App(background_app_to_wire(app)),
        BackgroundEvent::AppRemoved { package_name } => {
            Event::AppRemoved(types::BackgroundAppRemoved { package_name })
        }
        BackgroundEvent::Media(session) => Event::Media(media_to_wire(session)),
        BackgroundEvent::MediaRemoved { package_name } => {
            Event::MediaRemoved(types::MediaSessionRemoved { package_name })
        }
    };
    Body::BackgroundAppEvent(types::BackgroundAppEvent { body: Some(body) })
}

fn background_app_from_wire(app: types::BackgroundApp) -> BackgroundApp {
    BackgroundApp {
        package_name: app.package_name,
        app_label: app.app_label,
        icon_png: app.icon_png,
        title: app.title,
        text: app.text,
        actions: app.actions,
    }
}

fn media_from_wire(session: types::MediaSession) -> MediaSession {
    let playback = match types::MediaPlayback::try_from(session.playback) {
        Ok(types::MediaPlayback::Playing) => Playback::Playing,
        Ok(types::MediaPlayback::Paused) => Playback::Paused,
        _ => Playback::Stopped,
    };
    MediaSession {
        package_name: session.package_name,
        app_label: session.app_label,
        title: session.title,
        artist: session.artist,
        album: session.album,
        art_png: session.art_png,
        playback,
        can_play: session.can_play,
        can_pause: session.can_pause,
        can_next: session.can_next,
        can_previous: session.can_previous,
    }
}

fn background_from_wire(list: types::BackgroundApps) -> (Vec<BackgroundApp>, Vec<MediaSession>) {
    (
        list.apps
            .into_iter()
            .map(background_app_from_wire)
            .collect(),
        list.media.into_iter().map(media_from_wire).collect(),
    )
}

fn notification_to_wire(event: NotificationEvent) -> Body {
    match event {
        NotificationEvent::Posted(n) => Body::Notification(types::Notification {
            key: n.key,
            package_name: n.package_name,
            app_label: n.app_label,
            title: n.title,
            text: n.text,
            icon_png: n.icon_png,
            importance: n.importance,
            high_priority: n.high_priority,
            clearable: n.clearable,
            when_millis: n.when_millis,
            buttons: n
                .buttons
                .into_iter()
                .map(|b| types::NotificationButton {
                    title: b.title,
                    reply: b.reply,
                    reply_label: b.reply_label,
                    reply_choices: b.reply_choices,
                    reply_choices_only: b.reply_choices_only,
                    semantic_action: b.semantic_action,
                })
                .collect(),
        }),
        NotificationEvent::Removed { key } => {
            Body::NotificationRemoved(types::NotificationRemoved { key })
        }
    }
}

/// A connection that carries input to the caller's Android, from
/// [`HostApiClient::stream_input`].
pub struct InputStream {
    connection: Box<dyn Connection>,
}

impl InputStream {
    /// Sends one pointer event. It returns once the event is on its way; nothing is
    /// awaited. An error means the connection has ended, and a new one is needed.
    pub fn send(&mut self, event: &PointerEvent) -> Result<(), ClientError> {
        send(&mut *self.connection, Body::PointerEvent(event.to_wire()))
            .map_err(ClientError::Transport)
    }

    /// Sends one key event, the same way as [`InputStream::send`].
    pub fn send_key(&mut self, event: &KeyEvent) -> Result<(), ClientError> {
        send(&mut *self.connection, Body::KeyEvent(event.to_wire())).map_err(ClientError::Transport)
    }

    /// Sends text composed or committed in a task's window, the same way as
    /// [`InputStream::send`].
    pub fn send_ime(&mut self, event: &ImeEvent) -> Result<(), ClientError> {
        send(&mut *self.connection, event.to_wire()).map_err(ClientError::Transport)
    }

    /// Sends one event of any kind.
    pub fn send_input(&mut self, event: &InputEvent) -> Result<(), ClientError> {
        match event {
            InputEvent::Pointer(event) => self.send(event),
            InputEvent::Key(event) => self.send_key(event),
            InputEvent::Ime(event) => self.send_ime(event),
            InputEvent::Capture(event) => {
                send(&mut *self.connection, event.to_wire()).map_err(ClientError::Transport)
            }
        }
    }
}

#[cfg(test)]
mod task_event_tests {
    use super::*;

    #[test]
    fn fr7_an_app_that_was_opened_reaches_the_window_manager_as_it_was_said() {
        let launched = TaskEvent::Launched {
            package_name: "com.example.clock".into(),
        };
        assert_eq!(
            event_from_wire(event_to_wire(launched.clone())),
            Some(launched)
        );
    }
}
