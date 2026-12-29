//! The session: the guest container's life from start to stop, as the host sees it.
//!
//! A [`Session`] owns a worker thread. The thread starts the guest through a
//! [`GuestLauncher`], waits for the agent to connect on the control channel, checks the
//! connection with a [`Handshake`], and reports every state change. Requests return at
//! once; callers watch the state with [`Session::state`], [`Session::wait_for`] or
//! [`Session::events`].
//!
//! While the guest is up, the session keeps the latest state of the guest's app tasks from
//! the task messages the guest sends, and hands every change to [`Session::watch_tasks`]
//! subscribers. When the guest goes away, every task it had is removed.
//!
//! It also keeps the guest's last memory report ([`Session::guest_memory`]), which the agent
//! sends when the guest's memory changed and when the host asks
//! ([`Session::request_guest_memory`]).
//!
//! The states are those of the lifecycle: `Stopped`, `Starting`, `Active`, `Dozing`,
//! `Frozen` and `Stopping`, and `Stalled` for a guest that runs but has taken too long to be
//! ready.
//!
//! A connection on the control channel says only that the guest's kernel and init run: its
//! daemon connects long before Android has finished starting. So the session stays `Starting`
//! until the daemon reports that the guest has finished booting and that the agent is connected
//! ([`control::GuestBoot`]). A guest that does not get there in time is `Stalled`, with a
//! [`BootProblem`] saying why; the guest keeps running, because the cause may go away, and the
//! session moves on by itself when it does. What the guest cannot run without at all
//! ([`GuestLauncher::prerequisite`]) is waited for before the guest starts, so a guest never
//! crash-loops for want of it; lost for good while the guest runs, it stops the guest.
//!
//! While the guest is up the session follows the lifecycle:
//!
//! - Once no task window has been shown ([`TaskRequest::WindowsShown`]) for
//!   [`SessionConfig::doze_delay`], the session tells the guest its screen is off. The agent
//!   puts the device into Doze and says so, and the session becomes `Dozing`.
//! - As soon as a window is shown, the session tells the guest its screen is on and becomes
//!   `Active` at once, without waiting for the guest.
//! - Freezing stops the guest's processes through the launcher. It happens only when asked
//!   for ([`Session::freeze`]) or, when [`SessionConfig::freeze_after`] is set, after the
//!   session has been `Dozing` that long; by default it never happens. A shown window thaws
//!   the guest and wakes it.
//! - The host's power ([`Session::set_power`]) goes to the guest whenever it changes and
//!   each time the agent connects.
//! - The guest display's refresh rate follows the user's fastest monitor
//!   ([`Session::set_monitor_refresh`]) and the host's battery saver, which caps it at 60 Hz
//!   ([`crate::guest_refresh`]). It goes to the guest whenever it changes and each time the
//!   agent connects, once the monitors are known.
//! - Whether the host is short of memory ([`Session::host_memory_low`]) goes to the guest
//!   whenever it changes, and when the agent connects while the host is short. The guest
//!   then ends its cached app processes and drops its caches, so the host gets memory back.
//! - Once Android has booted, the session has the launcher watch the host volume that holds
//!   the guest's data ([`GuestLauncher::watch_disk_volume`]). The guest's kernel asks the host
//!   for its size and free space each time a program asks for `/data`'s; when the volume changed
//!   by enough to matter (see [`crate::host_volume`]), the agent has Android look at them at
//!   once, or when the guest thaws. Nothing looks at the volume on a timer.
//! - Each time the guest's screen goes off because no window is shown, also once it has started
//!   with none, the session has the launcher let go of what is not used, such as the files' pages
//!   that the guest's processes only read ([`GuestLauncher::let_go_of_unused`]). It does so again
//!   once the guest dozes: turning the screen off and going into Doze has Android read files
//!   again, and a guest whose kernel keeps what was used since it was last asked lets go of what
//!   only the boot or the last app used the second time it is asked. And it does so each time the
//!   guest is done with work that it woke for while it dozes with no window shown: when an alarm's
//!   or a push's last wake lock goes, and when a maintenance window ends. The processes that did
//!   the work read their files again, and nothing else would take those back before the next
//!   window is closed.
//! - When the host is about to sleep ([`Session::host_sleeping`]), the guest's screen goes off
//!   and its daemon puts its pending data on disk and says so. When the host wakes
//!   ([`Session::host_woke`]), the guest's clock is set to the host's, and its screen comes back
//!   on if it was on, so the session returns to the state it had. Time asleep does not count
//!   towards the freeze and boot timers. When the host's clock is set while it is awake
//!   ([`Session::host_clock_set`]), the guest's clock is set to it the same way, and nothing
//!   else changes.
//! - The guest's power HAL hints at the performance it needs; each hint goes to every
//!   [`Session::watch_power_hints`] watcher, and [`GuestPower::Stopped`] when the guest stops,
//!   which ends every mode and boost it asked for.
//!
//! The web links apps in the guest open go to every [`Session::watch_links`] watcher, which
//! opens them in the host's browser, unless the user lets them open in the guest
//! ([`Session::links_in_android`]). Only http and https links pass, and only a few in a row.
//! Files from the host go to the guest with [`Session::open_file`], in chunks paced by the
//! agent's progress reports.
//!
//! While the guest traces input ([`Session::set_clock_trace`]), the session also pairs the
//! host's clock with the guest's once a second (see [`crate::clock_trace`]).
//!
//! The session also keeps the host's and the guest's text clipboards in step while sharing is
//! on ([`Session::share_clipboard`], on by default). Text the host copies
//! ([`Session::host_clipboard`]) goes to the guest while it is `Active` or `Dozing`, and the
//! host's latest text goes to it again each time it gets there, as when Android starts. Text
//! the guest copies goes to every [`Session::watch_clipboard`] watcher. Text that came from one
//! side is never sent back to it, and text longer than
//! [`MAX_CLIPBOARD_BYTES`](crate::clipboard::MAX_CLIPBOARD_BYTES) does not cross. Images go
//! the same way as PNG ([`Session::host_clipboard_image`], [`Session::watch_clips`]), in
//! pieces on the control channel so other messages pass between them; a PNG longer than
//! [`MAX_IMAGE_BYTES`](crate::clipboard::MAX_IMAGE_BYTES) does not cross.
//!
//! The guest's notifications go to every [`Session::watch_notifications`] watcher, checked
//! and limited in rate ([`crate::notifications`]); when the guest stops, each one shown is
//! removed. What the user does with one ([`Session::notification_action`]) goes back to the
//! guest: a click first wakes a guest in Doze, as a shown window does, so the app opens on a
//! screen that is on, and a dismissal waits for a frozen guest to be thawed.
//! APKs from the host go to the guest with [`Session::install_apk`], and apps made of several
//! APKs and expansion files with [`Session::install_parts`], streamed in chunks paced by the
//! agent's progress reports, one install at a time; a second waits for the first.
//!
//! The widgets the agent hosts go to every [`Session::watch_widgets`] watcher, with what each
//! one shows ([`crate::widgets`]). They are kept while the guest is stopped, so their windows
//! stay, and the list the agent sends on each connection says which are still there. The
//! gallery ([`Session::widget_providers`]) and placing a widget ([`Session::add_widget`]) ask
//! the agent and wait for its answer. A widget's frames come while the guest is in Doze too:
//! the agent draws them at a low rate without waking the guest. A press in a widget's window
//! wakes a guest in Doze, as a click on a notification does, since it may open an app.
//!
//! The guest's log flows only while someone reads it ([`Session::watch_log`]): the first
//! reader asks the guest's channel daemon to read logd, and the last one leaving tells it to
//! stop. The records arrive on a port of their own ([`Session::serve_log_port`]), so they
//! never queue behind or ahead of the control channel's messages, and they are kept only in
//! a small ring in memory ([`crate::guest_log`]). A one-off dump ([`Session::dump_log`]) and
//! the guest's diagnostics ([`Session::collect_diagnostics`]) come the same way.
//!
//! A print job an app in the guest starts goes to one [`Session::watch_print_jobs`] watcher,
//! which opens the host's print dialog for it. The dialog asks for the app's document as the
//! user's choices change ([`Session::lay_out_print_job`]); each document comes from the agent
//! in pieces, is put together and checked ([`crate::print`]), and goes to the same watcher.
//! Its outcome ([`Session::print_result`]) goes back to the guest. A job canceled in the
//! guest, or one the guest's agent no longer has because it went away, is withdrawn from the
//! watcher.
//!
//! The requests of the agent's text-to-speech engine, speech recognition service and spell
//! checker go to the first [`Session::serve_language`] client, which answers them with the
//! host's own services ([`crate::language`]); a request nobody serves fails at once.
//!
//! The guest's Bluetooth messages (what its processes use, and the requests of its Bluetooth
//! HAL) go the same way to the first [`Session::serve_bluetooth`] client, which does them with
//! the host's Bluetooth ([`crate::bluetooth`]); a request nobody serves fails at once, and a
//! guest that wants the radio while nobody serves it is told there is none.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dsa_protocol::auth::BootSecret;
use dsa_protocol::control::{self, envelope::Body};
use dsa_transport::{Closer, Connection, FrameSender, Listener, Stop, TransportError};
use dsx_process::orders::Quiet;

use crate::accessibility::{
    AccessibilityTarget, AccessibilityWatch, ActionRequest, ActionResult, GuestAccessibility,
    TreeUpdate,
};
use crate::adb_bridge::{AdbBridge, BridgeStream, GuestAdb};
use crate::adb_discovery::{AdbAdvertise, AdbServerLink, AutoConnectState, AutoConnectWatcher};
use crate::addon_disk::Addon;
use crate::apk::{self, InstallOutcome, InstallPart, InstalledPackage};
use crate::app_audio::{self, AppAudioHub, AppAudioWatch, AppStream, VolumeChange};
use crate::apps::UninstallOutcome;
use crate::arm_translation::GuestArmTranslation;
use crate::background::{
    self, BackgroundApp, BackgroundCommand, BackgroundEvent, BackgroundHub, BackgroundWatch,
    MediaCommand, MediaSession,
};
use crate::bluetooth;
use crate::clipboard;
use crate::clock_trace::ClockTrace;
use crate::drag::{self, DragChunk, DragItem, DragOffer, DragOut, DragRead};
use crate::file_share::Sharing;
use crate::files::{self, FileAction, FileTransfer};
use crate::gamepads::{GamepadEvent, GamepadRumble, GamepadTable};
use crate::gapps::GuestGapps;
use crate::geocode::{self, GeocodeError, GeocodeErrorKind, GeocodeOutcome, GeocodeQuery};
use crate::guest_log::{
    serve_log_connection, DiagnosticsEvent, LogDumpEvent, LogEntry, LogFilter, LogHub,
    LogPortMessage, LogTap, LogWatch, STREAM_TAIL,
};
use crate::held_folders::HeldFolders;
use crate::ime::{ImeCursor, ImeEditor, ImeEvent};
use crate::input::{CaptureInput, HeldInput, PointerAction, PointerEvent};
use crate::keys::{KeyEvent, WindowKeys};
use crate::language;
use crate::links::{self, LinkGate};
use crate::location::{LocationEvent, LocationHub, Wanted};
use crate::memory::{GuestMemory, GuestMemoryReport};
use crate::native_abi::{self, NativeLibraries, RunAsArmOutcome, RunAsArmStatus};
use crate::notifications::{self, Notification, NotificationAction, NotificationEvent, RateLimit};
use crate::power::PowerState;
use crate::power_hints::PowerHint;
use crate::print::{self, PrintEvent, PrintLayout, PrintOutcome, PrintRequest};
use crate::root_approval::RootApproval;
use crate::root_elevation::{AppLevel, Level};
use crate::screenshot::CaptureAsk;
use crate::share::{ShareOutcome, ShareRequest};
use crate::system_settings::SystemSettings;
use crate::tasks::{
    AppInfo, AppSettingsPage, AppShortcut, Bounds, FullScreenRequest, OverlayWindow,
    PinShortcutRequest, StatusBarAppearance, Task, TaskEvent, TaskOrientation, TaskRequest,
    TaskTable, TaskWatch,
};
use crate::widgets::{
    self, AppIcon, Placement, Widget, WidgetEvent, WidgetFrame, WidgetGallery, WidgetPreview,
    WidgetProvider, WidgetSize,
};
use dsx_hal::connection::Connection as HostConnection;

mod app_programs;
mod host_services;
mod network_now;
mod power_off;
pub use host_services::{KeyMintKeyState, RestoreOutcome};

use dsx_process::session::{Act, BootCheck, Lifecycle, Overdue, Timing};
/// The session's states and the rules that move it from one to the next are the shared
/// core's; this session interprets the guest's messages for them and carries out what they
/// say.
pub use dsx_process::session::{GuestStall, SessionState};

/// Why a session is not running, or why stopping it went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// Someone asked for the session to stop.
    Requested,
    /// The launcher could not start the guest.
    GuestFailedToStart(String),
    /// The host did not run the guest: it refused to create or start it, or the guest's
    /// process ended before the guest printed anything, or it printed nothing until its agent
    /// was given up on ([`GuestLauncher::failure_side`]). The image is not to blame. `diagnostics` is what the launcher could tell about the boot.
    HostFailed {
        why: String,
        diagnostics: Option<String>,
    },
    /// The agent did not connect within the configured time. `diagnostics` is what the
    /// launcher could tell about the guest's boot, such as the end of its console output.
    AgentDidNotConnect {
        waited: Duration,
        diagnostics: Option<String>,
    },
    /// The guest ended by itself, during boot or later. `why` is the launcher's account of it
    /// and `diagnostics` what it could tell about the boot.
    GuestExited {
        why: String,
        diagnostics: Option<String>,
    },
    /// The agent connected but the handshake refused it.
    HandshakeRejected(String),
    /// The agent connected, but it belongs to another DSA release: it speaks another version
    /// of the control protocol, or one built from another definition. `why` is the
    /// handshake's account of it. Its image does not fit this host, which is what happens to
    /// the boot that still runs the image from before an update.
    GuestFromOtherRelease(String),
    /// The host could not listen for the agent.
    ListenerFailed(String),
    /// The control channel was lost while the session was active.
    ChannelLost(String),
    /// The guest's kernel crashed while it ran: it panicked, or was reset without
    /// being asked. `why` is a short account of the crash from the guest's console, such as
    /// `kernel panic in binder_transaction`, and `diagnostics` the console around it and
    /// what else the launcher could tell. Its English account starts with
    /// [`crate::guest_crash::CRASH_PREFIX`].
    GuestCrashed {
        why: String,
        diagnostics: Option<String>,
    },
    /// Stopping the guest failed and some of its processes may still run. The session stays
    /// in `Stopping`; asking to stop again retries.
    StopFailed(String),
    /// What the guest cannot run without was lost while it ran and did not come back. The
    /// guest was stopped so that it does not crash-loop; a new start waits for it.
    PrerequisiteLost(String),
}

/// The account of a boot whose agent did not connect within `waited` while its guest never
/// ran.
fn never_ran(waited: Duration) -> String {
    format!(
        "the agent did not connect to the control channel within {:.1} s, and the guest printed \
         nothing in that time, so its kernel never started",
        waited.as_secs_f64()
    )
}

impl fmt::Display for StopReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StopReason::Requested => write!(f, "stopped on request"),
            StopReason::GuestFailedToStart(why) => write!(f, "the guest did not start: {why}"),
            StopReason::HostFailed { why, diagnostics } => {
                f.write_str(&crate::start_failure::host_problem(why))?;
                write_diagnostics(f, diagnostics)
            }
            StopReason::AgentDidNotConnect {
                waited,
                diagnostics,
            } => {
                write!(
                    f,
                    "the agent did not connect to the control channel within {:.1} s",
                    waited.as_secs_f64()
                )?;
                write_diagnostics(f, diagnostics)
            }
            StopReason::GuestExited { why, diagnostics } => {
                write!(f, "{why}")?;
                write_diagnostics(f, diagnostics)
            }
            StopReason::HandshakeRejected(why) => {
                write!(f, "the agent's connection was refused: {why}")
            }
            StopReason::GuestFromOtherRelease(why) => write!(
                f,
                "Android's image was made for another release of DSA, so DSA could not talk to it; get the image that matches with `dsa update`
details: {why}"
            ),
            StopReason::ListenerFailed(why) => {
                write!(f, "could not listen for the agent: {why}")
            }
            StopReason::ChannelLost(why) => write!(f, "the control channel was lost: {why}"),
            StopReason::GuestCrashed { why, diagnostics } => {
                f.write_str(&crate::guest_crash::crashed(why))?;
                write_diagnostics(f, diagnostics)
            }
            StopReason::StopFailed(why) => write!(f, "the guest did not stop: {why}"),
            StopReason::PrerequisiteLost(why) => {
                write!(
                    f,
                    "Android was stopped so that it does not keep failing: {why}"
                )
            }
        }
    }
}

/// What keeps a guest from being ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootProblem {
    /// What the guest cannot run without is missing ([`GuestLauncher::prerequisite`]). Not the
    /// guest's fault, so an image on trial is not blamed for it.
    Prerequisite(String),
    /// The guest has not finished booting. `detail` is what the launcher can tell about it.
    BootUnfinished {
        waited: Duration,
        detail: Option<String>,
    },
    /// The guest has finished booting, but its agent is not connected.
    AgentUnreachable {
        waited: Duration,
        detail: Option<String>,
    },
    /// The same, and what the guest printed shows the disk was made under other signing keys
    /// ([`GuestLauncher::agent_refused_for_keys`]). The disk is the cause, whichever image runs.
    DiskFromOtherKeys {
        waited: Duration,
        detail: Option<String>,
    },
}

impl BootProblem {
    fn same_kind(&self, other: &BootProblem) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    /// How long the guest has waited, for a problem that counts it.
    fn waited(&self) -> Option<Duration> {
        match self {
            BootProblem::Prerequisite(_) => None,
            BootProblem::BootUnfinished { waited, .. }
            | BootProblem::AgentUnreachable { waited, .. }
            | BootProblem::DiskFromOtherKeys { waited, .. } => Some(*waited),
        }
    }

    /// The same problem, waited for `now`.
    fn waited_now(mut self, now: Duration) -> BootProblem {
        match &mut self {
            BootProblem::Prerequisite(_) => {}
            BootProblem::BootUnfinished { waited, .. }
            | BootProblem::AgentUnreachable { waited, .. }
            | BootProblem::DiskFromOtherKeys { waited, .. } => *waited = now,
        }
        self
    }
}

impl fmt::Display for BootProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BootProblem::Prerequisite(why) => f.write_str(why),
            BootProblem::BootUnfinished { waited, detail } => {
                write!(
                    f,
                    "Android has not finished booting after {} s, and keeps trying",
                    waited.as_secs()
                )?;
                write_diagnostics(f, detail)
            }
            BootProblem::AgentUnreachable { waited, detail }
            | BootProblem::DiskFromOtherKeys { waited, detail } => {
                write!(
                    f,
                    "Android finished booting, but its agent has not reached the control channel \
                     for {} s, so there are no app windows, no memory reports and no Doze",
                    waited.as_secs()
                )?;
                write_diagnostics(f, detail)
            }
        }
    }
}

/// Puts a launcher's diagnostics on the lines after a reason, so they can be copied whole.
fn write_diagnostics(f: &mut fmt::Formatter<'_>, diagnostics: &Option<String>) -> fmt::Result {
    match diagnostics.as_deref().map(str::trim) {
        Some(text) if !text.is_empty() => write!(f, "\n{text}"),
        _ => Ok(()),
    }
}

/// A state change, as delivered to [`Session::events`] subscribers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEvent {
    pub state: SessionState,
    /// Set when the change has a cause worth reporting: always on entering `Stopped`, and on
    /// a failed stop.
    pub reason: Option<StopReason>,
}

/// Tells the session that the guest it runs has ended, from any thread
/// ([`GuestLauncher::notify_exit`]). Clones tell the same session; telling it again does no
/// harm.
#[derive(Clone)]
pub struct GuestExit(Arc<dyn Fn() + Send + Sync>);

impl GuestExit {
    /// A notice that runs `tell`. For a launcher's own tests; the session makes the real one.
    pub fn new(tell: impl Fn() + Send + Sync + 'static) -> GuestExit {
        GuestExit(Arc::new(tell))
    }

    /// Says the guest has ended. It never blocks.
    pub fn ended(&self) {
        (self.0)()
    }
}

impl fmt::Debug for GuestExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GuestExit")
    }
}

/// Tells the session that what the launcher's [`GuestLauncher::prerequisite`] answers may have
/// changed, from any thread ([`GuestLauncher::notify_prerequisite`]). Clones tell the same
/// session; telling it again does no harm.
#[derive(Clone)]
pub struct PrerequisiteChange(Arc<dyn Fn() + Send + Sync>);

impl PrerequisiteChange {
    /// A notice that runs `tell`. For a launcher's own tests; the session makes the real one.
    pub fn new(tell: impl Fn() + Send + Sync + 'static) -> PrerequisiteChange {
        PrerequisiteChange(Arc::new(tell))
    }

    /// Says something the guest needs may have changed. It never blocks.
    pub fn changed(&self) {
        (self.0)()
    }
}

impl fmt::Debug for PrerequisiteChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrerequisiteChange")
    }
}

/// Starts and stops the guest container. Implemented per platform.
///
/// No method that a host has to answer has a body here: a launcher that lacks something would
/// quietly go without it, and the feature behind it would be gone with nothing to say so. A
/// launcher whose guest truly has none of it says that itself, with the reason. The guests of the
/// tests, which stand for one part of a real one, are `test_guest::TestGuest`.
pub trait GuestLauncher: Send + 'static {
    /// Starts the container. Returns once it has been started; the agent connects later.
    ///
    /// `secret` is new for this start. The launcher hands it to the guest where only the
    /// guest's control daemon can read it, never where an app could, and keeps no copy.
    fn start(&mut self, secret: &BootSecret) -> Result<(), String>;

    /// Ends the container, by force when it still runs, and lets go of what it used. Returns
    /// `Ok` only once every process in it has ended, and an error if that did not happen within
    /// `timeout`. The session first leaves a guest that can power itself off to do so
    /// ([`GuestLauncher::can_power_off`]).
    fn stop(&mut self, timeout: Duration) -> Result<(), String>;

    /// Whether a guest runs now that can power itself off when the host asks it, which is what
    /// puts everything it wrote on its disk. The session then asks, and calls
    /// [`GuestLauncher::stop`] once the guest has ended or has had its time. A launcher that says
    /// so also says when the guest ends ([`GuestLauncher::notify_exit`],
    /// [`GuestLauncher::exited`]).
    fn can_power_off(&self) -> bool;

    /// Asks the running guest to power itself off, with whatever its launcher has for that, and
    /// does not wait until it has. It is for a guest whose control daemon does not answer, or
    /// did not get Android to shut down in its time: one way to have the guest's file systems
    /// written and unmounted, with no word to its apps. It may take up to `within` to ask.
    fn ask_power_off(&mut self, within: Duration) -> Result<(), String>;

    /// Has the guest's kernel write what it holds to its disks, make them read-only and power off,
    /// with nothing of the guest's programs, and does not wait until it has. It is for a guest
    /// that did not power itself off after [`GuestLauncher::ask_power_off`], just before it is
    /// ended by force: what no program synced would be lost then.
    fn ask_kernel_to_end(&mut self) -> Result<(), String>;

    /// The time on a clock that stands still while the computer sleeps, as the guest does
    /// ([`crate::awake`]).
    fn awake_time(&self) -> Duration {
        crate::awake::now()
    }

    /// Whether the guest has ended by itself since it was started, as a sentence saying so.
    /// The session asks when [`GuestLauncher::notify_exit`]'s notice comes, so a guest that
    /// dies during boot ends the start at once instead of after the whole connect timeout,
    /// and a guest that dies later is reported stopped even when its control channel stays
    /// open. A launcher that cannot give that notice is asked while the session waits for
    /// the agent and about once a second while the guest runs. It must not block.
    fn exited(&mut self) -> Option<String>;

    /// Arranges for `exit` to be told when the guest that was just started ends, from
    /// whatever thread the platform reports it on, at once when it has already ended. The
    /// session asks [`GuestLauncher::exited`] when it is told, so a notice for a guest the
    /// session stopped itself, or a second one, does no harm. The session calls it after
    /// each start that succeeded.
    ///
    /// Returns false when the launcher cannot tell, and the session then asks
    /// [`GuestLauncher::exited`] every so often instead.
    fn notify_exit(&mut self, exit: GuestExit) -> bool;

    /// Whether the guest that ended is to be started again at once by itself: something of the host's
    /// ended one of its programs in the middle of the kernel's work, so nothing could go on. `was_up` says
    /// whether it had come up; one that had not is not started over and over. The session asks when
    /// [`GuestLauncher::exited`] said that the guest ended, before it stops it.
    fn starts_again(&mut self, was_up: bool) -> bool;

    /// What the launcher can tell about the last boot, for a start that failed: for example
    /// the last lines the guest printed and where the rest is kept. The session asks after
    /// the guest has been stopped and puts the answer in the reason it reports.
    fn diagnostics(&mut self) -> Option<String>;

    /// Which side the start that just failed failed on: the host, when it never ran the
    /// guest, or the guest. The session asks right after a start failed, the guest ended
    /// during boot, or its agent did not connect in time, before it stops the guest. Only a
    /// guest-side failure counts against the image. A launcher that cannot tell says the guest.
    fn failure_side(&mut self) -> crate::start_failure::FailureSide;

    /// What keeps the computer's hypervisor from running, as far as the launcher can read it.
    /// The session asks after a start failed because virtualization is off
    /// ([`crate::start_failure::virtualization_off`]), and puts the answer in the reason it
    /// reports, so every surface names only the causes found. It may take a few seconds, but
    /// must bound its own waiting. A launcher that cannot read any of it answers
    /// [`crate::host_virtualization::HostVirtualization::unknown`], and the surfaces name all
    /// three causes.
    fn host_virtualization(&mut self) -> crate::host_virtualization::HostVirtualization;

    /// The guest's console around a kernel crash in the boot that just ended, when the
    /// launcher saw one ([`crate::guest_crash::ConsoleWatch`]). The session asks after the
    /// guest has been stopped, when the guest ended or its control channel was lost while it
    /// ran, and reads the crash from it; without it, from [`GuestLauncher::diagnostics`].
    fn crash_console(&mut self) -> Option<String>;

    /// The runtime ID of the guest, if it runs and its host's programs reach it by one. `None` does not say that no guest runs.
    fn vm_id(&self) -> Option<String>;

    /// Whether each PDF an app prints goes through a link of its own (`crate::print_link`): the
    /// guest's agent makes the document's memory on the `print` link, the window manager takes
    /// it. Otherwise it comes in pieces. True for a launcher whose guest's kernel is a program
    /// of the host and lends a link's memory to the window manager.
    fn prints_through_links(&self) -> bool;

    /// The window the running guest has its graphics memory in, which its kernel lends the
    /// renderer piece by piece: the renderer is told the cap the settings set from this. None
    /// when the settings turn the memory off, and for a launcher that tells the renderer no cap.
    fn graphics_window(&self) -> Option<crate::graphics_memory::DataWindow>;

    /// What the guest cannot run without and is missing now, as a sentence saying so and what
    /// to do; `None` when nothing is. The launcher tries to provide it each time it is asked.
    /// The session asks before it starts the guest, and then when the launcher says it may have
    /// changed ([`notify_prerequisite`](Self::notify_prerequisite)) and at the time it names
    /// ([`prerequisite_again`](Self::prerequisite_again)). It must not take long.
    fn prerequisite(&mut self) -> Option<String>;

    /// The one time at which to ask for [`prerequisite`](Self::prerequisite) again though nobody
    /// says that it changed, as something that was started has not come up by then. `None` when
    /// there is none. After that time and another question it is a later one, or none.
    fn prerequisite_again(&self) -> Option<Instant>;

    /// Uses `change` from now on, whenever what [`prerequisite`](Self::prerequisite) answers may
    /// have changed. The user's window manager coming and going the session hears of itself
    /// ([`Session::window_manager_watching`]).
    fn notify_prerequisite(&mut self, change: PrerequisiteChange);

    /// What the launcher can tell about a running guest that is late, such as what its console
    /// shows and what to do. It must not take long.
    fn explain_stall(&mut self, stall: GuestStall) -> Option<String>;

    /// Whether what the guest printed shows its agent was refused the control channel because
    /// its data disk was made under other signing keys. It must not take long.
    fn agent_refused_for_keys(&mut self) -> bool;

    /// Stops every process of the running guest where it is, keeping its memory, until
    /// [`thaw`](Self::thaw). The session asks only when freezing was chosen. A launcher that
    /// cannot freeze its guest says so, and the guest stays as it was.
    fn freeze(&mut self) -> Result<(), String>;

    /// Lets a frozen guest's processes run again.
    fn thaw(&mut self) -> Result<(), String>;

    /// Calls `changed` each time the host's system says the volume that holds the running guest's
    /// data changed by enough to matter ([`crate::host_volume::volume_moved`]), until the guest
    /// stops; the session calls this once Android has booted. The watch waits for the system's
    /// word and wakes for nothing else. On a host whose system says nothing of it, Android finds
    /// a change at its own look, once a minute.
    fn watch_disk_volume(&mut self, changed: crate::host_volume::VolumeChanged);

    /// The guest's screen went off as no window is shown: what it started with, or its last
    /// window, is over. Or it dozes since then, and is done with that or with what it woke for.
    /// A launcher whose guest's processes hold pages of files that they only read, as the host
    /// counts them, has them let go of those now, and what runs the guest gives back what it keeps
    /// for what ended.
    /// It returns before they did.
    /// The session calls it once for each time the screen goes off so, once as the guest comes into
    /// Doze after that, and once for each wake and each maintenance window that ends while it dozes.
    /// `quiet` says which: only a guest that dozes rests, and what its processes have of their own may be
    /// put away. As its screen goes off it is about to work for that.
    fn let_go_of_unused(&mut self, quiet: Quiet);

    /// The user opened the app `package`, and the running guest was just told so. A launcher that
    /// makes a process of the host for each of the guest's begins the app's now, if none of it runs:
    /// Android needs a while until it asks for one. It returns before that is done.
    fn app_opens(&mut self, package: &str);
}

/// Checks a new control channel connection before the session trusts it.
///
/// The protocol implements this: it exchanges the protocol version and schema hash,
/// refuses a peer built from a different definition, and has the peer prove it knows the
/// secret the launcher gave this boot. It must bound its own waiting.
pub trait Handshake: Send + 'static {
    fn accept(
        &mut self,
        connection: &mut dyn Connection,
        secret: &BootSecret,
    ) -> Result<(), Refusal>;
}

/// Why a handshake refused a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The guest's daemon cannot work with this host, for example because it was built
    /// from a different protocol definition. Waiting longer cannot help, so the start fails.
    Incompatible(String),
    /// The guest's daemon belongs to another DSA release: another protocol version, or a
    /// protocol built from another definition. Its image does not fit this host, so the
    /// start fails, as for [`Refusal::Incompatible`].
    OtherRelease(String),
    /// The connection is not the guest's daemon: it did not prove it knows this boot's
    /// secret, or it broke off. Any app in the guest can open such a connection, so it is
    /// closed and the session goes on waiting for the daemon.
    NotTheGuest(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Incompatible(why) | Refusal::OtherRelease(why) | Refusal::NotTheGuest(why) => {
                f.write_str(why)
            }
        }
    }
}

/// Timing for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionConfig {
    /// How long to wait for the guest's daemon to connect after the guest starts.
    pub connect_timeout: Duration,
    /// How long the guest may take to finish booting before the session is `Stalled`.
    pub ready_timeout: Duration,
    /// How long a booted guest may be without its agent before the session is `Stalled`.
    pub agent_timeout: Duration,
    /// How long a prerequisite may be missing, while it may still be on its way, before the
    /// session is `Stalled`.
    pub prerequisite_grace: Duration,
    /// How long a running guest may be without a prerequisite before it is stopped.
    pub prerequisite_stop_after: Duration,
    /// How long a stop may take Android to power itself off. Two thirds of it are for Android's
    /// own shutdown, the rest for init alone; one that still runs is then ended by force.
    pub stop_timeout: Duration,
    /// How long no task window may be shown before the guest's screen goes off and the
    /// guest goes into Doze.
    pub doze_delay: Duration,
    /// How long the guest stays in Doze before it is frozen. `None`, the default, never
    /// freezes it on its own: a frozen guest gets no notifications, alarms or widget
    /// updates.
    pub freeze_after: Option<Duration>,
    /// How long the same notice about one app is held back after it was shown, so an app that
    /// fails at every start is reported once for the burst.
    pub notice_burst: Duration,
}

/// The default of [`SessionConfig::doze_delay`].
pub const DEFAULT_DOZE_DELAY: Duration = Duration::from_secs(30);

/// How long the guest stays in Doze before it is frozen, once the user has chosen freezing
/// and nothing else says how long.
pub const DEFAULT_FREEZE_AFTER: Duration = Duration::from_secs(30 * 60);

/// The default of [`SessionConfig::stop_timeout`]. Android mostly powers off within seconds. The
/// most its own shutdown may take is some 27 s (10 for the apps' shutdown broadcast, 10 for the
/// activities, 6 for the services and /data), and init's alone 6, so only one that hangs gets
/// here.
pub const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(45);

/// The default of [`SessionConfig::ready_timeout`]. A first boot on a new disk compiles the
/// apps' code, which takes minutes, so it is long; going past it only reports the delay.
pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(300);

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig {
            connect_timeout: Duration::from_secs(120),
            ready_timeout: DEFAULT_READY_TIMEOUT,
            agent_timeout: Duration::from_secs(60),
            prerequisite_grace: Duration::from_secs(30),
            prerequisite_stop_after: Duration::from_secs(120),
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            doze_delay: DEFAULT_DOZE_DELAY,
            freeze_after: None,
            notice_burst: Duration::from_secs(20),
        }
    }
}

impl SessionConfig {
    /// The waits of the lifecycle, as this configuration sets them now.
    fn timing(&self) -> Timing {
        Timing {
            ready_timeout: self.ready_timeout,
            agent_timeout: self.agent_timeout,
            prerequisite_grace: self.prerequisite_grace,
            prerequisite_stop_after: self.prerequisite_stop_after,
            doze_delay: self.doze_delay,
            freeze_after: self.freeze_after,
        }
    }
}

/// Why a request to the session could not be carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// The request needs an active session.
    NotActive(SessionState),
    /// Sending on the control channel failed.
    Transport(TransportError),
    /// The session's worker has ended.
    Gone,
    /// The guest could not be frozen; the detail says why.
    FreezeFailed(String),
    /// An APK was not taken, or did not reach the guest whole; the detail says why.
    InstallRefused(String),
    /// A file was not sent, or the guest did not take it; the detail says why.
    FileRefused(String),
    /// A widget was not placed, or the agent did not answer about widgets; the detail says
    /// why.
    WidgetRefused(String),
    /// The agent did not answer a question in time; the detail says which.
    NoAnswer(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::NotActive(state) => write!(f, "the session is {state}, not Active"),
            SessionError::Transport(error) => write!(f, "control channel: {error}"),
            SessionError::Gone => write!(f, "the session has shut down"),
            SessionError::FreezeFailed(why) => write!(f, "the guest was not frozen: {why}"),
            SessionError::InstallRefused(why) => f.write_str(why),
            SessionError::FileRefused(why) => f.write_str(why),
            SessionError::WidgetRefused(why) => f.write_str(why),
            SessionError::NoAnswer(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for SessionError {}

/// What the host's system says that the guest follows.
enum SystemInput {
    Settings(SystemSettings),
    Gamepad(GamepadEvent),
}

/// What the guest display's refresh rate follows.
#[derive(Debug, Clone, Copy)]
enum RefreshInput {
    /// The refresh rate of the user's fastest monitor, in hertz.
    MonitorHz(u32),
    /// Whether the host's battery saver is on.
    BatterySaver(bool),
    /// Whether any task window is being resized live changed.
    LiveResize,
}

enum Command {
    /// Starts the guest; the text says who asked, for the log.
    Start(String),
    Stop,
    Send(Vec<u8>, Sender<Result<(), SessionError>>),
    /// Something that opens an app: the guest's screen comes on first, so the app opens on a
    /// screen that is on, as for a notification's click. The text is the app's package.
    Open(Vec<u8>, String, Sender<Result<(), SessionError>>),
    Shutdown,
    /// Whether any task window is shown.
    WindowsShown(bool),
    /// The host's power changed.
    Power(PowerState),
    /// What the host is on the internet by changed; `None` while it has no connection.
    Connection(Option<HostConnection>),
    /// The user's fastest monitor or the host's battery saver changed.
    Refresh(RefreshInput),
    /// Whether the host is short of memory changed.
    HostMemoryLow(bool),
    /// The OS said the host volume that holds the guest's disk changed.
    HostVolumeChanged,
    /// The host started listening on one of the guest's device ports.
    DevicePortListening(u32),
    /// Which tasks have their window shown changed.
    TasksShown(Vec<i32>),
    /// Which of the guest's processes the graphics renderer waits for changed.
    GraphicsWaits(Vec<u32>),
    /// Which apps start below the title bar, or keep their focus, changed.
    CaptionCompat(control::CaptionCompat),
    /// The title bar band at each density the host's monitors have changed.
    CaptionGeometry(control::CaptionGeometry),
    /// The host's system settings or one of its game controllers changed.
    System(SystemInput),
    /// Freeze the guest after this long in Doze, or never.
    FreezeAfter(Option<Duration>),
    /// Freeze the guest now.
    Freeze(Sender<Result<(), SessionError>>),
    /// A shell of the guest was sent something on its own connection, which wakes a frozen guest
    /// as a frame on the control channel does.
    Wake,
    /// Whether web links open in the guest rather than on the host.
    LinksInAndroid(bool),
    /// The host's clipboard got new text or a new image.
    HostClipboard(clipboard::Clip),
    /// Whether the clipboards are shared.
    ShareClipboard(bool),
    /// The user did something with a notification on the host.
    Notification(NotificationAction, Sender<Result<(), SessionError>>),
    /// The user acted on an app that runs in the background, or pressed a media key.
    Background(BackgroundRequest, Sender<Result<(), SessionError>>),
    /// The user pressed in a widget's window: a guest in Doze wakes, as the press may open
    /// an app.
    WidgetPressed(Sender<()>),
    /// A program is about to use a task while its window need not be shown: a guest whose screen
    /// went off wakes, and the sender is told whether it had to.
    TaskUsed(Sender<bool>),
    /// The host is about to sleep; the sender is told once the guest's data is on disk.
    HostSleep(Sender<()>),
    /// The host woke, with its wall clock then.
    HostWoke(SystemTime),
    /// The host's clock was set while it was awake, with its wall clock then.
    HostClockSet(SystemTime),
    /// The guest's control daemon connected; the handshake is still to come.
    GuestConnected(Box<dyn Connection>),
    /// The control channel's listener failed; it accepts again at the next start.
    ListenerFailed(String),
    /// A frame from the guest on the control channel of the given boot.
    Frame(u64, Vec<u8>),
    /// The control channel of the given boot was lost, and why.
    ChannelLost(u64, String),
    /// The launcher says the guest may have ended ([`GuestLauncher::notify_exit`]).
    GuestExited,
    /// What the launcher's prerequisite answers may have changed.
    PrerequisiteChanged,
    /// A window manager of the user began or stopped watching the tasks.
    WindowManager,
    /// Something a deadline of the session depends on changed on another thread, so the
    /// session works out when it next has to wake.
    Recheck,
}

/// Keeps the list of installed Android apps, so the next start of the host can show it before
/// the guest lists its apps again: the shared core's.
pub type InstalledKeeper = dsx_window::tasks::InstalledKeeper<AppInfo>;

/// Reads the installed Android apps the host kept from before, when they are wanted: the
/// shared core's.
pub type KeptApps = dsx_window::tasks::KeptApps<AppInfo>;

/// Says the device name a guest is given: the computer's name, as its last boot found it.
pub type DeviceNameSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The boot that runs, from its launcher's word that it started until the guest is ended.
#[derive(Debug, Clone)]
struct RunningBoot {
    /// Which one it is: no two boots of this process have the same.
    number: u64,
    /// The guest's runtime ID, where it has one ([`GuestLauncher::vm_id`]).
    vm_id: Option<String>,
}

struct Shared {
    status: Mutex<(SessionState, Option<StopReason>)>,
    boot: Mutex<Option<RunningBoot>>,
    /// The window the running guest has its graphics memory in, set while it runs with one.
    graphics_window: Mutex<Option<crate::graphics_memory::DataWindow>>,
    changed: Condvar,
    subscribers: Mutex<Vec<Sender<SessionEvent>>>,
    /// Rung at every change of state ([`Session::ring_on_change`]).
    state_bells: crate::queue::Bells,
    /// The host's network as the guest is on it ([`Session::network`]).
    network_now: Mutex<network_now::NetworkNow>,
    /// The way to the kernel's process that opens the guest's ports at the host's localhost.
    /// Taken before `network_now` where both are.
    ports_link: Mutex<network_now::PortsLink>,
    /// Rung at each change the memory report shows besides the state: a new report of the
    /// guest's memory, a task opening or ending
    /// ([`Session::ring_on_memory_change`]).
    memory_bells: crate::queue::Bells,
    tasks: Mutex<TaskHub>,
    /// Who keeps the installed apps for the next start of the host, told each time the list
    /// changes ([`Session::keep_installed`]).
    installed_keeper: Mutex<Option<InstalledKeeper>>,
    /// Who makes the programs of the apps ([`Session::set_app_programs`]).
    app_programs: Mutex<Option<Arc<dyn crate::app_programs::AppPrograms>>>,
    /// A second handle that sends on the active connection, when the transport has one.
    /// Every frame to the guest goes through it while it is set, so a caller's frame goes out
    /// at once instead of waiting for the worker to stop waiting on the channel, and frames
    /// from different threads never interleave.
    sender: Mutex<Option<Box<dyn FrameSender>>>,
    /// Closes the active connection, for a stop that a send of another thread holds up.
    channel_closer: Mutex<Option<Closer>>,
    /// The stops asked for that the session's thread has not taken up yet.
    stops_asked: Mutex<Vec<power_off::StopAsked>>,
    /// What the platform does when the session changes how much of the host's memory it uses:
    /// asks for a reading of it ([`crate::power::PowerHub::attach`]).
    memory_moments: Mutex<Option<crate::power::MemoryMomentHook>>,
    /// The guest's last memory report, and when it arrived. Cleared when the guest stops.
    guest_memory: Mutex<Option<(GuestMemory, Instant)>>,
    /// What keeps the guest from being ready, while something does, and since when the time it
    /// counts runs: the time is worked out when it is read, so the session need not wake to
    /// keep it current.
    problem: Mutex<Option<(BootProblem, Instant)>>,
    /// Whether the launcher has failed the start and its reason is still being found out
    /// ([`Session::start_failed`]).
    start_failed: AtomicBool,
    /// How many times the session's thread woke while the guest ran ([`Session::turns`]).
    turns: AtomicUsize,
    /// What is down in the guest's tasks now, which keeps its screen on.
    held_input: Mutex<HeldInput>,
    /// Who opens the web links the guest sends.
    link_watchers: Mutex<Vec<crate::queue::Sender<String>>>,
    /// The file transfers under way, by ID, each with who waits for the agent's progress.
    transfers: Mutex<HashMap<u32, Sender<control::FileProgress>>>,
    /// The ID of the last file transfer.
    last_transfer: AtomicU32,
    /// How to pair the host's clock with the guest's, when the platform traces input.
    clock_trace: Mutex<Option<ClockTrace>>,
    /// The task windows being resized live, which hold the guest's refresh rate down until
    /// they end. The caller that sends a resize marks it, and the worker reads it for the rate.
    live_resizes: Mutex<crate::guest_refresh::LiveResizes>,
    /// The shells the guest was asked for, until each one's connection comes.
    shells: crate::terminal::Shells,
    /// Who hears of the text the guest copies.
    clipboard_watchers: Mutex<Vec<crate::queue::Sender<String>>>,
    /// Who hears of the text and the images the guest copies.
    clip_watchers: Mutex<Vec<crate::queue::Sender<clipboard::Clip>>>,
    /// Who plays the rumble effects the guest's apps play on the host's controllers.
    rumble_watchers: Mutex<Vec<crate::queue::Sender<GamepadRumble>>>,
    /// Who hears of the guest's notifications.
    notification_watchers: Mutex<Vec<crate::queue::Sender<NotificationEvent>>>,
    /// Who prints the documents the guest prints.
    print_watchers: Mutex<Vec<crate::queue::Sender<PrintEvent>>>,
    /// Which watcher has each open print job, so its documents reach only that one.
    print_owners: Mutex<HashMap<u32, crate::queue::Sender<PrintEvent>>>,
    /// The guest's open print jobs, and the documents arriving for them.
    prints: Mutex<print::Assembler>,
    /// Who answers the address lookups of the guest's apps.
    geocode_watchers: Mutex<Vec<crate::queue::Sender<GeocodeQuery>>>,
    /// Rung as a watch of the address lookups or of the shares begins
    /// ([`Session::ring_when_requests_watched`]).
    requests_watched: crate::queue::Bells,
    /// Who shows what the guest's apps share with the host.
    share_watchers: Mutex<Vec<crate::queue::Sender<ShareRequest>>>,
    /// The shares a watcher has and has not answered yet, by their ID.
    open_shares: Mutex<HashSet<u32>>,
    /// The apps that run in the background, their media sessions, and who watches them.
    background: Mutex<BackgroundHub>,
    /// Which app each output of the guest's sound plays and its volume, and who watches it.
    app_audio: Mutex<AppAudioHub>,
    /// The install under way, by its transfer ID, with who waits for the agent's word on it.
    installs: Mutex<HashMap<u32, Sender<InstallEvent>>>,
    /// The transfer ID of the last install.
    last_install: AtomicU32,
    /// Held for the length of an install, so a second one waits for the first.
    install_turn: Mutex<()>,
    /// Who waits for the control daemon's word on ARM translation, while one exchange is under
    /// way.
    arm_translation: Mutex<Option<Sender<control::ArmTranslationState>>>,
    /// Held for the length of an exchange about ARM translation, so they go one at a time.
    arm_translation_turn: Mutex<()>,
    /// Who waits for the control daemon's word on the Google apps, while one exchange is under
    /// way.
    gapps: Mutex<Option<Sender<control::GappsState>>>,
    /// Held for the length of an exchange about the Google apps, so they go one at a time.
    gapps_turn: Mutex<()>,
    /// Who waits for the control daemon's part of an add-on image an older DSA left on the
    /// user's disk, while one read is under way.
    addon_image: Mutex<Option<Sender<control::AddonImagePart>>>,
    /// Held for the length of one read of an add-on image, so they go one at a time.
    addon_image_turn: Mutex<()>,
    /// Who waits for the agent's word on the Google Services Framework Android ID.
    device_id: Mutex<Option<Sender<String>>>,
    /// The widgets the agent hosts and who is watching them.
    widgets: Mutex<WidgetHub>,
    /// The requests about widgets waiting for the agent's answer, by request ID.
    widget_requests: Mutex<HashMap<u32, Sender<WidgetAnswer>>>,
    /// The ID of the last request about widgets.
    last_widget_request: AtomicU32,
    /// The questions about installed packages waiting for the agent's answer, by request ID.
    package_queries: Mutex<HashMap<u32, Sender<Option<InstalledPackage>>>>,
    /// The ID of the last question about an installed package.
    last_package_query: AtomicU32,
    /// The drags out of a window waiting for the agent's offer, by request ID.
    drag_offers: Mutex<HashMap<u32, Sender<control::DragOffer>>>,
    /// The reads of dragged files waiting for the agent's data, by request ID.
    drag_reads: Mutex<HashMap<u32, Sender<control::DragData>>>,
    /// The ID of the last request about a drag.
    last_drag_request: AtomicU32,
    /// The uninstalls waiting for the agent's answer, by request ID.
    uninstalls: Mutex<HashMap<u32, Sender<UninstallOutcome>>>,
    /// The ID of the last uninstall.
    last_uninstall: AtomicU32,
    /// The installs of an app again with another ABI waiting for the agent's answer, by
    /// request ID.
    reinstalls: Mutex<HashMap<u32, Sender<control::ReinstallResult>>>,
    /// The ID of the last install of an app again, whoever asked for it.
    last_reinstall: AtomicU32,
    /// Who waits for the agent's next list of installed apps.
    app_refreshes: Mutex<Vec<Sender<()>>>,
    /// Who watches each task's accessibility tree.
    accessibility: Mutex<AccessibilityHub>,
    /// Who hears of the guest's power hints.
    power_hint_watchers: Mutex<Vec<Sender<GuestPower>>>,
    /// Whether the guest wants the host's location, and who hears of it.
    location: Mutex<LocationHub>,
    /// Who serves the guest's speech and spelling, and which of its requests each one has.
    language: Mutex<language::relay::Relay>,
    /// Who serves the guest's Bluetooth, what the guest uses of it, and what it has open.
    bluetooth: Mutex<bluetooth::relay::Relay>,
    /// Whether the user's developer mode is on, which each agent that connects is told.
    developer_mode: AtomicBool,
    /// Whether an agent may have been told that it is on. An agent that connects is then told
    /// where it stands even when it is off, so a turn it did not hear of leaves nothing on.
    developer_mode_told: AtomicBool,
    /// Who waits for the control daemon's word that the user's adb key is in place.
    adb_key: Mutex<Option<Sender<control::AdbKeyInPlace>>>,
    /// Held while a key is given, so they go one at a time.
    adb_key_turn: Mutex<()>,
    /// Who reads the guest's log, its recent records, and the dumps and diagnostics under way.
    logs: Mutex<LogHub>,
    /// The running boot's secret, which a connection on the log port must prove it knows.
    boot_secret: Mutex<Option<BootSecret>>,
    /// Set when the session ends, so the log port's threads end with it.
    log_port_stop: Stop,
    /// Rung after the session took the guest's word that its agent came or went
    /// ([`Session::ring_when_agent_changed`]).
    agent_changed: crate::queue::Bells,
    /// Which of the user's host folders their Android shows, which each agent that connects
    /// is told.
    file_sharing: Mutex<Sharing>,
    /// The folder in the guest's shared storage the shared folders go under, once the kernel
    /// has them ([`Session::share_through_the_kernel`]).
    shares_at: Mutex<Option<String>>,
    /// Offers the kernel the user's folders that are shared
    /// ([`Session::share_through_the_kernel`]).
    kernel_shares: Mutex<Option<FollowSharing>>,
    /// The user's folders that are shared, where a program of theirs holds them
    /// ([`Session::share_held_folders`]).
    held_folders: Mutex<Option<Arc<HeldFolders>>>,
    /// What the user is told by their window manager, as this runs in no session of theirs.
    notices: Arc<dsx_window::notice_board::Board>,
    /// What the guest was last told of the shared folders. Held while it is told, so what is older
    /// never comes last.
    telling_folders: Mutex<Option<Body>>,
    /// The token in the address of the guest's shared storage on the host, while the host
    /// serves it.
    /// Says the device name the guest's agent is given each time it connects.
    device_name: Mutex<Option<DeviceNameSource>>,
    /// Follows the starts until Android has opened the user's data ([`crate::first_boot`]).
    first_boot: Mutex<Option<Arc<crate::first_boot::FirstBoot>>>,
    /// Reads the monitors connected now, each time a task's window opens, so the guest's
    /// display grows when they need more of it.
    display_monitors: Mutex<Option<crate::guest_display::MonitorSource>>,
    /// The user's root elevation settings, and whether the running boot started with the
    /// feature on.
    root_config: Mutex<RootElevationNow>,
    /// The computer's install policy and what the organization's policy locks, by which the
    /// host answers the guest's verifier about each install.
    install_policy: Mutex<(
        crate::install_policy::InstallPolicy,
        crate::install_policy::Locks,
    )>,
    /// Who decides the su calls of the guest's apps, once the platform says, with a way to
    /// send each decision from the thread that waits for the administrator.
    root_approval: Mutex<Option<(Arc<RootApproval>, Sender<Command>)>>,
    /// The user's first display language as the host last said it (a BCP 47 tag; empty while
    /// it has not), which the administrator prompt names who asks for root in.
    prompt_language: Mutex<String>,
    /// The backups, passkeys and KeyMint root key the platform serves the guest.
    host_services: Mutex<host_services::HostServices>,
    /// The computer's modem, on a host that lends it.
    cellular: Mutex<Option<Arc<crate::cellular::AndroidCellular>>>,
    /// The offer to restart Android for a SIM.
    cellular_offer: Mutex<CellularOffer>,
}

/// Where the offer to restart Android for a SIM that came after its start stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellularOffer {
    None,
    /// No program of the user's was there to show it.
    Waiting,
    Shown,
}

/// The root elevation settings as the guest is told them.
#[derive(Debug, Clone, Default)]
struct RootElevationNow {
    /// The computer's switch, as it stands now.
    on: bool,
    /// The apps with a level the user set, off included: apps that share an Android user ID
    /// are one group, and one of them set to off hides su from the whole group, which only
    /// the guest can tell apart by uid.
    apps: Vec<AppLevel>,
    /// The switch as it stood when the running boot started; `None` while no boot runs. The
    /// kernel's su guard and the relay are set up at boot, so a boot that started with the
    /// feature off keeps it off until the next start, and is told nothing.
    boot_on: Option<bool>,
    /// Whether the switch was turned off while the running boot runs. Off applies at once,
    /// and the boot stays off until the next start even when the switch is turned on again.
    off_since_boot: bool,
    /// What the running boot was last told, so an unchanged config is not sent again.
    sent: Option<control::RootElevationConfig>,
}

impl RootElevationNow {
    /// What the running boot's daemon is told now: `None` when the boot started with the
    /// feature off, or no boot runs. Turning the switch off applies at once (su is hidden from
    /// every app); turning it on applies from the next start.
    fn config(&self) -> Option<control::RootElevationConfig> {
        if self.boot_on != Some(true) {
            return None;
        }
        Some(control::RootElevationConfig {
            enabled: self.on && !self.off_since_boot,
            apps: self
                .apps
                .iter()
                .map(|app| control::RootApp {
                    package: app.package.clone(),
                    // The guest knows each package's uid; the host does not.
                    uid: 0,
                    level: match app.level {
                        Level::Off => control::RootLevel::Off,
                        Level::Ask => control::RootLevel::Ask,
                        Level::Remember => control::RootLevel::Remember,
                    }
                    .into(),
                })
                .collect(),
        })
    }
}

/// Opens a stream to the running guest's adbd: the platform's part of developer mode's bridge. It
/// is given the guest's runtime ID, on a host whose guests have one
/// ([`GuestLauncher::vm_id`]), and is only called while a guest runs.
pub type AdbConnect =
    Arc<dyn Fn(Option<&str>) -> std::io::Result<Box<dyn BridgeStream>> + Send + Sync>;

/// Reads the user's adb public key, in the user's own folder. `None` while there is none.
pub type AdbKeySource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// How long the guest may take to put the user's adb key in place: init writes one small file.
const ADB_KEY_WAIT: Duration = Duration::from_secs(5);

/// What the guest's power HAL asks of the host's processors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestPower {
    /// One hint, as the guest sent it.
    Hint(PowerHint),
    /// The guest boots, or is ready now. Nobody has it start but who waits for it.
    Boots(bool),
    /// The guest stopped: none of its modes or boosts is on any longer.
    Stopped,
    /// Whether any task window is shown on the host, as the host said it.
    WindowsShown(bool),
    /// The host passed the user's input (a press, a release, a scroll or a key) to the guest.
    /// The host hears of it before Android does, so its boost starts here.
    HostInput,
}

/// What the user asks of an app that runs in the background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundRequest {
    App(String, BackgroundCommand),
    Media(String, MediaCommand),
}

/// What the agent answers about widgets.
enum WidgetAnswer {
    /// Part of the gallery: its widgets, the icons of their apps, and whether it is the last.
    Providers(Vec<WidgetProvider>, Vec<AppIcon>, bool),
    /// Part of the previews asked for, and whether it is the last.
    Previews(Vec<WidgetPreview>, bool),
    Added(Result<i32, String>),
    /// How a widget's setup, opened again, ended: Ok when the user finished it.
    Reconfigured(Result<(), String>),
}

/// The widgets the agent hosts, each with what it last showed, and who is watching them,
/// under one lock, so a new watcher's starting point and the changes it receives afterwards
/// never overlap or leave a gap.
#[derive(Default)]
struct WidgetHub {
    widgets: std::collections::BTreeMap<i32, (WidgetProvider, Option<WidgetFrame>)>,
    watchers: Vec<crate::queue::Sender<WidgetEvent>>,
}

impl WidgetHub {
    fn publish(&mut self, event: WidgetEvent) {
        self.watchers
            .retain(|watcher| watcher.send(event.clone()).is_ok());
    }

    fn snapshot(&self) -> Vec<WidgetEvent> {
        let mut events = Vec::new();
        for (widget_id, (provider, frame)) in &self.widgets {
            events.push(WidgetEvent::Placed(Widget {
                widget_id: *widget_id,
                provider: provider.clone(),
                placement: Placement::default(),
            }));
            if let Some(frame) = frame {
                events.push(WidgetEvent::Frame(frame.clone()));
            }
        }
        events
    }
}

/// The widgets the agent hosts now, and every change to them from then on: the shared core's.
pub use crate::widgets::WidgetWatch;

/// What the agent says about an install under way.
enum InstallEvent {
    Progress(u64),
    Done(InstallOutcome),
}

/// The watchers of each task's and each desktop widget's accessibility tree. The guest reads
/// a tree while it has at least one.
#[derive(Default)]
struct AccessibilityHub {
    next_watch: u64,
    watchers: HashMap<AccessibilityTarget, Vec<(u64, crate::queue::Sender<GuestAccessibility>)>>,
    /// The trees whose first update since their newest watch began the service's log has
    /// named, so a watch that never gets one shows by the missing line.
    announced: HashSet<AccessibilityTarget>,
    /// The watches of each task whose client says a screen reader listens. The guest sends
    /// a task's focus at once while it has at least one.
    listening: HashMap<i32, HashSet<u64>>,
}

impl AccessibilityHub {
    /// Whether a screen reader listens for task `task_id`'s events through any watch.
    fn is_listening(&self, task_id: i32) -> bool {
        self.listening
            .get(&task_id)
            .is_some_and(|watches| !watches.is_empty())
    }

    /// Notes whether watch `id` of the task listens; true when that changes the task's.
    fn set_listening(&mut self, task_id: i32, id: u64, listening: bool) -> bool {
        let before = self.is_listening(task_id);
        let watches = self.listening.entry(task_id).or_default();
        if listening {
            watches.insert(id);
        } else {
            watches.remove(&id);
        }
        if watches.is_empty() {
            self.listening.remove(&task_id);
        }
        before != self.is_listening(task_id)
    }
}

/// The guest's tasks and who is watching them, under one lock, so a new watcher's starting
/// point and the changes it receives afterwards never overlap or leave a gap.
#[derive(Default)]
struct TaskHub {
    table: TaskTable,
    watchers: Vec<crate::queue::Sender<TaskEvent>>,
}

/// What offers the kernel the user's folders that are shared, and no others
/// ([`Session::share_through_the_kernel`]).
pub type FollowSharing = Arc<dyn Fn(&Sharing) + Send + Sync>;

impl Shared {
    /// What the guest is told of the shared folders, once the host serves them.
    fn file_sharing_body(&self) -> Option<Body> {
        let location = self
            .shares_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        let sharing = self
            .file_sharing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut folders = sharing.names();
        if let Some(held) = self.held_folders() {
            let shared = held.shared();
            folders.retain(|name| shared.contains(name));
        }
        Some(Body::FileSharing(control::FileSharing {
            on: sharing.on,
            // No port of the host's serves the folders: they are the kernel's own.
            port: 0,
            location,
            folders,
        }))
    }

    fn held_folders(&self) -> Option<Arc<HeldFolders>> {
        let held = self.held_folders.lock();
        held.unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The root elevation config the running boot's daemon has yet to be told: `None` when
    /// it has been told this one already, or is told nothing (see [`RootElevationNow`]).
    /// `again` forgets what was sent, for a daemon or an agent that connected anew.
    fn root_elevation_body(&self, again: bool) -> Option<Body> {
        let mut now = self.root_config.lock().unwrap_or_else(|e| e.into_inner());
        if again {
            now.sent = None;
        }
        let config = now.config()?;
        if now.sent.as_ref() == Some(&config) {
            return None;
        }
        now.sent = Some(config.clone());
        Some(Body::RootElevationConfig(config))
    }

    /// Notes whether a boot runs, and with the switch as it stands as that boot's.
    fn root_elevation_boot(&self, running: bool) {
        let mut now = self.root_config.lock().unwrap_or_else(|e| e.into_inner());
        now.boot_on = running.then_some(now.on);
        now.off_since_boot = false;
        now.sent = None;
    }

    fn set(&self, state: SessionState, reason: Option<StopReason>) {
        if state == SessionState::Stopped {
            if let Some(first) = self.first_boot() {
                first.stopped(reason.as_ref());
            }
        }
        // Holding the subscriber list across the update means a subscriber sees exactly the
        // changes made after it subscribed, never one from just before.
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        let previous;
        {
            let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
            previous = status.0;
            status.0 = state;
            if reason.is_some() {
                status.1 = reason.clone();
            }
            if state == SessionState::Stopped {
                *self.boot.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        self.changed.notify_all();
        let event = SessionEvent { state, reason };
        subscribers.retain(|subscriber| subscriber.send(event.clone()).is_ok());
        drop(subscribers);
        self.state_bells.ring();
        // Doze and the guest's start and stop change how much memory the guest holds.
        if let Some(moment) = crate::power::memory_moment_of_change(previous, state) {
            self.memory_moment(moment);
        }
    }

    /// Says that the session changed how much of the host's memory it uses, so the platform
    /// reads the host's memory.
    fn memory_moment(&self, moment: crate::power::MemoryMoment) {
        let hook = self
            .memory_moments
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(moment);
        }
    }

    /// Records that a guest runs from now on, with its runtime ID where it has one, and rings the
    /// bells that follow the state: a window manager binds its ports to a guest and hears of a new
    /// one at once.
    fn boot_runs(&self, vm_id: Option<String>) {
        static BOOTS: AtomicU64 = AtomicU64::new(0);
        let number = BOOTS.fetch_add(1, Ordering::Relaxed) + 1;
        *self.boot.lock().unwrap_or_else(|e| e.into_inner()) = Some(RunningBoot { number, vm_id });
        self.state_bells.ring();
    }

    /// The runtime ID of the running guest, asked for again now that it connected.
    fn boot_has_id(&self, vm_id: Option<String>) {
        match &mut *self.boot.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(boot) if boot.vm_id != vm_id => boot.vm_id = vm_id,
            _ => return,
        }
        self.state_bells.ring();
    }

    /// Records that no guest runs any more.
    fn boot_ended(&self) {
        // The window goes with the guest.
        *self
            .graphics_window
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let ended = self.boot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if ended.is_some() {
            self.state_bells.ring();
        }
    }

    fn running_boot(&self) -> Option<RunningBoot> {
        self.boot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Forgets why an earlier boot stopped, once a newer one is up and well. Shown beside a
    /// healthy Android, the old cause reads as a current fault: a refusal from the boot before
    /// an update went on reading "was built from a different protocol definition" after the
    /// updated guest had connected.
    fn forget_last_reason(&self) {
        let forgot = self
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .take()
            .is_some();
        if forgot {
            self.state_bells.ring();
        }
    }

    fn set_problem(&self, problem: Option<BootProblem>) {
        let now = Instant::now();
        *self.problem.lock().unwrap_or_else(|e| e.into_inner()) = problem.map(|problem| {
            let since = problem
                .waited()
                .and_then(|waited| now.checked_sub(waited))
                .unwrap_or(now);
            (problem, since)
        });
        // The problem is part of what a watch of the state is told.
        self.state_bells.ring();
    }

    fn problem(&self) -> Option<BootProblem> {
        let kept = self
            .problem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        kept.map(|(problem, since)| match problem.waited() {
            Some(_) => problem.waited_now(since.elapsed()),
            None => problem,
        })
    }

    /// Keeps the guest's latest memory report. A report that follows one from the same boot
    /// says how fast memory went back to the host in between ([`GuestMemory::following`]).
    fn set_guest_memory(&self, memory: Option<(GuestMemory, Instant)>) {
        let mut kept = self.guest_memory.lock().unwrap_or_else(|e| e.into_inner());
        *kept = match (memory, kept.take()) {
            (Some((memory, at)), Some((before, then))) => Some((
                memory.following(&before, at.saturating_duration_since(then)),
                at,
            )),
            (memory, _) => memory,
        };
        drop(kept);
        self.memory_bells.ring();
    }

    /// What is down in the guest's tasks.
    fn held_input(&self) -> std::sync::MutexGuard<'_, HeldInput> {
        self.held_input.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a task message and hands it to the watchers, unless it changes nothing.
    /// Whether the guest has reported the task `task_id` and not ended it.
    fn has_task(&self, task_id: i32) -> bool {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .table
            .has_task(task_id)
    }

    fn publish_task(&self, event: TaskEvent) {
        self.publish_task_told(event);
    }

    /// As [`Self::publish_task`]; whether the event was news, and so passed on.
    fn publish_task_told(&self, event: TaskEvent) -> bool {
        let mut hub = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        // A task that opens or ends opens or closes its window, whose process the memory
        // report counts.
        let opens_or_ends = match &event {
            TaskEvent::Updated(task) => !hub.table.has_task(task.task_id),
            TaskEvent::Removed { task_id } => hub.table.has_task(*task_id),
            _ => false,
        };
        if !hub.table.apply(&event) {
            return false;
        }
        if opens_or_ends {
            self.memory_bells.ring();
        }
        // A task that outlived the agent which reported it gets its display back.
        let restored = match &event {
            TaskEvent::Updated(task) => hub.table.restore_frames(task.task_id),
            _ => None,
        };
        let installed = match &event {
            TaskEvent::Installed(_) => hub.table.installed(),
            _ => None,
        };
        let events: Vec<TaskEvent> = std::iter::once(event).chain(restored).collect();
        hub.watchers
            .retain(|watcher| events.iter().all(|e| watcher.send(e.clone()).is_ok()));
        drop(hub);
        // Kept outside the lock: keeping the list writes it out.
        if let Some(apps) = installed {
            self.keep_installed_list(&apps);
        }
        true
    }

    /// Hands `apps`, the installed apps now, to whoever keeps them.
    fn keep_installed_list(&self, apps: &[AppInfo]) {
        let keeper = self
            .installed_keeper
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(keeper) = keeper {
            keeper(apps);
        }
    }

    /// The user's first display language as the host last said it; empty while it has not.
    fn prompt_language(&self) -> String {
        self.prompt_language
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The installed app `package`, as the guest last listed it.
    fn installed_app(&self, package: &str) -> Option<AppInfo> {
        let hub = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        hub.table
            .installed()?
            .into_iter()
            .find(|app| app.package_name == package)
    }

    /// The ID of the next install of an app again.
    fn next_reinstall(&self) -> u32 {
        self.last_reinstall
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    /// Records the name and icon of an installed app, for the list that names it next.
    fn describe_installed(&self, app: AppInfo) {
        let mut hub = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        hub.table.describe_installed(&app);
    }

    /// Makes `packages` the installed apps and hands the list to the watchers, unless it
    /// changes nothing.
    fn publish_installed(&self, packages: &[String]) {
        let event = {
            let mut hub = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            hub.table.installed_event(packages)
        };
        self.publish_task(event);
    }

    /// Records the launcher shortcuts of `package`, and hands the list of installed apps that
    /// carries them to the watchers when they changed it.
    fn publish_shortcuts(&self, package: &str, shortcuts: Vec<AppShortcut>) {
        let event = {
            let mut hub = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            hub.table.shortcuts_event(package, shortcuts)
        };
        if let Some(event) = event {
            self.publish_task(event);
        }
    }

    /// Tells whoever waits for a fresh list of installed apps that it arrived.
    fn apps_refreshed(&self) {
        let waiting: Vec<Sender<()>> = self
            .app_refreshes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for waiter in waiting {
            let _ = waiter.send(());
        }
    }

    /// Asks the agent for a fresh list of installed apps, from any thread, and waits for it, at
    /// most `timeout`. False when it did not come in time.
    fn fresh_app_list(&self, commands: &Sender<Command>, timeout: Duration) -> bool {
        let (tx, arrived) = mpsc::channel();
        self.app_refreshes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        send_quietly(self, commands, Body::RefreshApps(control::RefreshApps {}));
        arrived.recv_timeout(timeout).is_ok()
    }

    fn set_sender(&self, sender: Option<Box<dyn FrameSender>>) {
        *self.sender.lock().unwrap_or_else(|e| e.into_inner()) = sender;
    }

    fn set_channel_closer(&self, closer: Option<Closer>) {
        *self
            .channel_closer
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = closer;
    }

    /// Sends `frame` through the connection's second handle. `None` when there is none, or
    /// the guest cannot take frames now (it is not running, or it is frozen), so the worker
    /// must decide. A guest in Doze takes them: Android wakes for what it is sent.
    fn send_direct(&self, frame: &[u8]) -> Option<Result<(), SessionError>> {
        let mut sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        let sender = sender.as_mut()?;
        let state = self.status.lock().unwrap_or_else(|e| e.into_inner()).0;
        if !matches!(state, SessionState::Active | SessionState::Dozing) {
            return None;
        }
        Some(sender.send(frame).map_err(SessionError::Transport))
    }

    /// Sends `frame` to whoever connected in the guest, also while Android still boots: its
    /// agent connects before that ends, and what it asks for must be answered then. `None`
    /// when no daemon is connected, or the guest is frozen.
    fn send_to_connected(&self, frame: &[u8]) -> Option<Result<(), SessionError>> {
        let mut sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        let sender = sender.as_mut()?;
        let state = self.status.lock().unwrap_or_else(|e| e.into_inner()).0;
        connected_guest_hears(state).then(|| sender.send(frame).map_err(SessionError::Transport))
    }

    /// Sends the running guest's daemon what the log's readers need of it now, with the newest
    /// `tail` records first. `None` when no daemon is connected, or the guest is frozen. What is
    /// needed is read while nothing else can be sent, so the last word the daemon gets is what
    /// holds however many readers come and go at once.
    fn send_log_stream(&self, tail: u32) -> Option<Result<(), SessionError>> {
        let mut sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        let sender = sender.as_mut()?;
        let state = self.status.lock().unwrap_or_else(|e| e.into_inner()).0;
        if !connected_guest_hears(state) {
            return None;
        }
        let mut stream = self.logs.lock().unwrap_or_else(|e| e.into_inner()).stream();
        if stream.on {
            stream.tail = tail;
        }
        let frame = dsa_protocol::encode(&control::Envelope {
            body: Some(Body::LogStream(stream)),
        });
        Some(sender.send(&frame).map_err(SessionError::Transport))
    }

    /// Hands the agent's word on an install to whoever sends that APK. Word on an install
    /// that is not under way is dropped and logged.
    /// Hands the control daemon's word on ARM translation to whoever waits for it.
    fn arm_translation_event(&self, state: control::ArmTranslationState) {
        let asked = self.tell_first_boot(Addon::ArmTranslation, state.active);
        let waiting = self
            .arm_translation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match waiting.as_ref() {
            Some(waiting) => {
                let _ = waiting.send(state);
            }
            None if asked => {}
            None => {
                eprintln!("arm translation: the guest's word came after the wait for it");
                // Whoever asked and heard nothing in time asks again now that it answers.
                self.state_bells.ring();
            }
        }
    }

    /// Hands the control daemon's word on the Google apps to whoever waits for it.
    fn gapps_event(&self, state: control::GappsState) {
        let asked = self.tell_first_boot(Addon::Gapps, state.active);
        let waiting = self.gapps.lock().unwrap_or_else(|e| e.into_inner());
        match waiting.as_ref() {
            Some(waiting) => {
                let _ = waiting.send(state);
            }
            None if asked => {}
            None => {
                eprintln!("gapps: the guest's word came after the wait for it");
                self.state_bells.ring();
            }
        }
    }

    /// Tells whoever follows the first starts whether this boot runs with `addon`, `active`, and
    /// returns whether anybody does.
    fn tell_first_boot(&self, addon: Addon, active: bool) -> bool {
        let Some(first) = self.first_boot().filter(|first| first.asks()) else {
            return false;
        };
        if !active {
            first.runs_without(addon);
        }
        true
    }

    /// Hands the control daemon's part of an add-on image to whoever reads it.
    fn addon_image_event(&self, part: control::AddonImagePart) {
        let waiting = self.addon_image.lock().unwrap_or_else(|e| e.into_inner());
        match waiting.as_ref() {
            Some(waiting) => {
                let _ = waiting.send(part);
            }
            None => eprintln!("add-ons: dropped a part of an image, which nobody reads"),
        }
    }

    fn first_boot(&self) -> Option<Arc<crate::first_boot::FirstBoot>> {
        self.first_boot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Hands the agent's Google Services Framework Android ID to whoever asked for it.
    fn device_id_event(&self, id: String) {
        if let Some(waiting) = self
            .device_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = waiting.send(id);
        }
    }

    fn install_event(&self, transfer_id: u32, event: InstallEvent) {
        let installs = self.installs.lock().unwrap_or_else(|e| e.into_inner());
        match installs.get(&transfer_id) {
            Some(waiting) => {
                let _ = waiting.send(event);
            }
            None => eprintln!(
                "install: dropped the agent's word on install {transfer_id}, which is not under way"
            ),
        }
    }

    /// Hands a web link the guest opened to every link watcher still listening. False when
    /// nobody was listening.
    fn publish_link(&self, url: &str) -> bool {
        let mut watchers = self.link_watchers.lock().unwrap_or_else(|e| e.into_inner());
        watchers.retain(|watcher| watcher.send(url.to_string()).is_ok());
        !watchers.is_empty()
    }

    /// Hands the agent's progress on a transfer to whoever sends that file.
    fn file_progress(&self, progress: control::FileProgress) {
        let transfers = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
        match transfers.get(&progress.transfer_id) {
            Some(waiting) => {
                let _ = waiting.send(progress);
            }
            None => eprintln!(
                "files: dropped the agent's progress on transfer {}, which is not under way",
                progress.transfer_id
            ),
        }
    }

    /// Hands what the guest sent about a task's or a widget's accessibility to its watchers.
    fn publish_accessibility(&self, target: AccessibilityTarget, message: GuestAccessibility) {
        let mut hub = self.accessibility.lock().unwrap_or_else(|e| e.into_inner());
        if let GuestAccessibility::Tree(tree) = &message {
            if hub.watchers.contains_key(&target) && hub.announced.insert(target) {
                eprintln!(
                    "accessibility: Android sent {target}'s tree ({} nodes)",
                    tree.nodes.len()
                );
            }
        }
        match hub.watchers.get_mut(&target) {
            Some(watchers) => watchers.retain(|(_, w)| w.send(message.clone()).is_ok()),
            None => eprintln!(
                "accessibility: dropped the guest's tree of {target}, which nobody watches"
            ),
        }
    }

    /// The tasks and widgets whose accessibility tree is watched, each with whether a screen
    /// reader listens for its events (never for a widget: listening is said per task).
    fn watched_trees(&self) -> Vec<(AccessibilityTarget, bool)> {
        let hub = self.accessibility.lock().unwrap_or_else(|e| e.into_inner());
        let mut targets: Vec<(AccessibilityTarget, bool)> = hub
            .watchers
            .keys()
            .map(|target| {
                let listening = match target {
                    AccessibilityTarget::Task(task_id) => hub.is_listening(*task_id),
                    AccessibilityTarget::Widget(_) => false,
                };
                (*target, listening)
            })
            .collect();
        targets.sort();
        targets
    }

    /// Hands text the guest copied to every clipboard watcher still listening.
    fn publish_rumble(&self, rumble: GamepadRumble) {
        self.rumble_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|watcher| watcher.send(rumble).is_ok());
    }

    /// Hands what the guest copied to every clipboard watcher still listening: text to the
    /// watchers of text and of clips, an image to the watchers of clips.
    fn publish_clipboard(&self, clip: &clipboard::Clip) {
        if let clipboard::Clip::Text(text) = clip {
            self.clipboard_watchers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|watcher| watcher.send(text.clone()).is_ok());
        }
        self.clip_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|watcher| watcher.send(clip.clone()).is_ok());
    }

    /// Hands the agent's answer about widgets to whoever asked. An answer nobody waits for
    /// is dropped and logged.
    fn widget_answer(&self, request_id: u32, answer: WidgetAnswer) {
        let requests = self
            .widget_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match requests.get(&request_id) {
            Some(waiting) => {
                let _ = waiting.send(answer);
            }
            None => eprintln!(
                "widgets: dropped the agent's answer to request {request_id}, which nobody waits for"
            ),
        }
    }

    /// Hands a change to the guest's notifications to every watcher still listening.
    fn publish_power(&self, event: GuestPower) {
        self.power_hint_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|watcher| watcher.send(event).is_ok());
    }

    /// Hands a print job an app started to the first watcher still listening, and only to it,
    /// so one dialog shows for it; its documents later go to the same watcher. False when
    /// nobody listens.
    fn hand_print_job(&self, request: PrintRequest) -> bool {
        let job_id = request.job_id;
        let mut owner = None;
        self.print_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|watcher| {
                if owner.is_some() {
                    return true;
                }
                let sent = watcher.send(PrintEvent::Job(request.clone())).is_ok();
                if sent {
                    owner = Some(watcher.clone());
                }
                sent
            });
        match owner {
            Some(owner) => {
                self.print_owners
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(job_id, owner);
                true
            }
            None => false,
        }
    }

    /// Passes a document, or a layout the app could not make, to the watcher that has the
    /// job. False when that watcher is gone.
    fn tell_print_owner(&self, event: PrintEvent) -> bool {
        let job_id = event.job_id();
        let mut owners = self.print_owners.lock().unwrap_or_else(|e| e.into_inner());
        let sent = owners
            .get(&job_id)
            .is_some_and(|owner| owner.send(event).is_ok());
        if !sent {
            owners.remove(&job_id);
        }
        sent
    }

    /// The watcher answered the job: its documents are no longer wanted.
    fn forget_print_owner(&self, job_id: u32) {
        self.print_owners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&job_id);
    }

    /// Hands a lookup to the first watcher still listening, and only to it. False when nobody
    /// listens.
    fn hand_geocode_query(&self, query: GeocodeQuery) -> bool {
        hand_to_first(&self.geocode_watchers, query)
    }

    /// Hands a share to the first watcher still listening, and only to it, so one share UI
    /// shows for it. False when nobody listens.
    fn hand_share(&self, request: ShareRequest) -> bool {
        let share_id = request.share_id;
        let handed = hand_to_first(&self.share_watchers, request);
        if handed {
            self.open_shares
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(share_id);
        }
        handed
    }

    /// Tells the watcher that has a print job that the job is gone, which closes its dialog.
    fn withdraw_print_job(&self, job_id: u32) {
        let owner = self
            .print_owners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&job_id);
        if let Some(owner) = owner {
            let _ = owner.send(PrintEvent::Withdrawn { job_id });
        }
    }

    fn language(&self) -> std::sync::MutexGuard<'_, language::relay::Relay> {
        self.language.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bluetooth(&self) -> std::sync::MutexGuard<'_, bluetooth::relay::Relay> {
        self.bluetooth.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cellular(&self) -> Option<Arc<crate::cellular::AndroidCellular>> {
        self.cellular
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Offers the user a restart for a SIM. Who begins to watch the notifications later is told
    /// then, so a user whose desktop was not there yet hears it too, and once.
    fn offer_cellular_restart(&self) {
        let mut watchers = self
            .notification_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let event = NotificationEvent::Posted(Box::new(crate::cellular::notice()));
        watchers.retain(|watcher| watcher.send(event.clone()).is_ok());
        *self.cellular_offer() = if watchers.is_empty() {
            CellularOffer::Waiting
        } else {
            CellularOffer::Shown
        };
    }

    fn cellular_offer(&self) -> std::sync::MutexGuard<'_, CellularOffer> {
        self.cellular_offer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Android stopped: what waits for it at the modem waits for the next one, and an offer to
    /// restart it has nothing to say any more.
    fn cellular_gone(&self) {
        let Some(cellular) = self.cellular() else {
            return;
        };
        cellular.guest_ended();
        let offer = std::mem::replace(&mut *self.cellular_offer(), CellularOffer::None);
        if offer == CellularOffer::Shown {
            self.publish_notification(NotificationEvent::Removed {
                key: crate::cellular::NOTICE_KEY.into(),
            });
        }
    }

    /// What the guest wants of the host's location now; every watcher hears a change.
    fn set_location(&self, wanted: Wanted) {
        self.location
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set(wanted);
    }

    fn publish_notification(&self, event: NotificationEvent) {
        self.notification_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|watcher| watcher.send(event.clone()).is_ok());
    }

    /// Removes every task, as when the guest has gone away.
    fn clear_tasks(&self) {
        let mut hub = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let removed = hub.table.clear();
        hub.watchers.retain(|watcher| {
            removed
                .iter()
                .all(|event| watcher.send(event.clone()).is_ok())
        });
    }

    /// Removes every task the agent reported, as when the agent has gone away while the
    /// guest and its hwcomposer stay. Each task's display is kept for the next agent's report.
    fn clear_reported_tasks(&self) {
        let mut hub = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let removed = hub.table.clear_reported();
        hub.watchers.retain(|watcher| {
            removed
                .iter()
                .all(|event| watcher.send(event.clone()).is_ok())
        });
    }
}

/// A guest session. Dropping it stops the guest if it is running.
pub struct Session {
    commands: Sender<Command>,
    shared: Arc<Shared>,
    incoming: Arc<Mutex<Option<Sender<Vec<u8>>>>>,
    worker: Option<JoinHandle<()>>,
    /// How long a guest the user lets be frozen stays in Doze first.
    freeze_delay: Duration,
    /// How the platform reaches the guest's adbd, when it can.
    adb_connect: Mutex<Option<AdbConnect>>,
    adb_key_source: Mutex<Option<AdbKeySource>>,
    /// Developer mode's loopback port and the bridge on it, while developer mode is on.
    adb_bridge: Mutex<Option<(u16, AdbBridge)>>,
    /// Where the host's programs open the guest's whole file tree, when the host shows it.
    android_files_location: Mutex<Option<String>>,
    /// The user's auto-connect setting: whether developer mode's port is attached to the
    /// user's adb server by itself. On unless the user turned it off.
    adb_auto_connect: AtomicBool,
    /// What attaches developer mode's port to the user's adb server, once the platform says
    /// how to reach that server.
    adb_watcher: Mutex<Option<AutoConnectWatcher>>,
    /// How the platform advertises developer mode's port over mDNS, when it can.
    adb_advertise: Mutex<Option<AdbAdvertise>>,
    /// The advertisement of developer mode's port and the port it names, while it lasts.
    adb_advert: Mutex<Option<(u16, Box<dyn Send>)>>,
    /// The buttons of the captured mouse as last passed to the guest, so a press or a release
    /// of one counts as the user acting, as a pointer's down and up do, and its motion does not.
    captured_buttons: AtomicU32,
}

impl Session {
    /// Creates a stopped session. Nothing starts until [`Session::start`].
    pub fn new(
        launcher: impl GuestLauncher,
        listener: Box<dyn Listener>,
        handshake: impl Handshake,
        config: SessionConfig,
    ) -> Session {
        let shared = Arc::new(Shared {
            status: Mutex::new((SessionState::Stopped, None)),
            boot: Mutex::new(None),
            graphics_window: Mutex::new(None),
            changed: Condvar::new(),
            subscribers: Mutex::new(Vec::new()),
            state_bells: crate::queue::Bells::default(),
            network_now: Mutex::default(),
            ports_link: Mutex::default(),
            memory_bells: crate::queue::Bells::default(),
            tasks: Mutex::new(TaskHub::default()),
            installed_keeper: Mutex::new(None),
            app_programs: Mutex::new(None),
            sender: Mutex::new(None),
            channel_closer: Mutex::new(None),
            stops_asked: Mutex::new(Vec::new()),
            memory_moments: Mutex::new(None),
            guest_memory: Mutex::new(None),
            problem: Mutex::new(None),
            start_failed: AtomicBool::new(false),
            turns: AtomicUsize::new(0),
            held_input: Mutex::new(HeldInput::default()),
            link_watchers: Mutex::new(Vec::new()),
            transfers: Mutex::new(HashMap::new()),
            last_transfer: AtomicU32::new(0),
            clock_trace: Mutex::new(None),
            live_resizes: Mutex::new(Default::default()),
            shells: Default::default(),
            clipboard_watchers: Mutex::new(Vec::new()),
            clip_watchers: Mutex::new(Vec::new()),
            rumble_watchers: Mutex::new(Vec::new()),
            notification_watchers: Mutex::new(Vec::new()),
            print_watchers: Mutex::new(Vec::new()),
            print_owners: Mutex::new(HashMap::new()),
            prints: Mutex::new(print::Assembler::new()),
            geocode_watchers: Mutex::new(Vec::new()),
            requests_watched: crate::queue::Bells::default(),
            share_watchers: Mutex::new(Vec::new()),
            open_shares: Mutex::new(HashSet::new()),
            background: Mutex::new(BackgroundHub::default()),
            app_audio: Mutex::new(AppAudioHub::default()),
            installs: Mutex::new(HashMap::new()),
            last_install: AtomicU32::new(0),
            install_turn: Mutex::new(()),
            arm_translation: Mutex::new(None),
            arm_translation_turn: Mutex::new(()),
            gapps: Mutex::new(None),
            gapps_turn: Mutex::new(()),
            addon_image: Mutex::new(None),
            addon_image_turn: Mutex::new(()),
            device_id: Mutex::new(None),
            widgets: Mutex::new(WidgetHub::default()),
            widget_requests: Mutex::new(HashMap::new()),
            last_widget_request: AtomicU32::new(0),
            package_queries: Mutex::new(HashMap::new()),
            last_package_query: AtomicU32::new(0),
            drag_offers: Mutex::new(HashMap::new()),
            drag_reads: Mutex::new(HashMap::new()),
            last_drag_request: AtomicU32::new(0),
            uninstalls: Mutex::new(HashMap::new()),
            last_uninstall: AtomicU32::new(0),
            reinstalls: Mutex::new(HashMap::new()),
            last_reinstall: AtomicU32::new(0),
            app_refreshes: Mutex::new(Vec::new()),
            accessibility: Mutex::new(AccessibilityHub::default()),
            power_hint_watchers: Mutex::new(Vec::new()),
            location: Mutex::new(LocationHub::default()),
            language: Mutex::new(language::relay::Relay::new()),
            bluetooth: Mutex::new(bluetooth::relay::Relay::new()),
            developer_mode: AtomicBool::new(false),
            developer_mode_told: AtomicBool::new(false),
            adb_key: Mutex::new(None),
            adb_key_turn: Mutex::new(()),
            logs: Mutex::new(LogHub::default()),
            boot_secret: Mutex::new(None),
            log_port_stop: Stop::new(),
            agent_changed: crate::queue::Bells::default(),
            file_sharing: Mutex::new(Sharing::default()),
            shares_at: Mutex::new(None),
            kernel_shares: Mutex::new(None),
            held_folders: Mutex::new(None),
            notices: Arc::default(),
            telling_folders: Mutex::new(None),
            device_name: Mutex::new(None),
            first_boot: Mutex::new(None),
            display_monitors: Mutex::new(None),
            root_config: Mutex::new(RootElevationNow::default()),
            install_policy: Mutex::new(Default::default()),
            root_approval: Mutex::new(None),
            prompt_language: Mutex::new(String::new()),
            host_services: Mutex::new(host_services::HostServices::default()),
            cellular: Mutex::new(None),
            cellular_offer: Mutex::new(CellularOffer::None),
        });
        let freeze_delay = config.freeze_after.unwrap_or(DEFAULT_FREEZE_AFTER);
        let (commands, command_rx) = mpsc::channel();
        let incoming = Arc::new(Mutex::new(None));
        // The guest's daemon is accepted on a thread of its own, which waits with no time
        // limit, so the session's thread waits for it, its requests and its deadlines in one
        // place.
        let listener_closer = listener.closer();
        let (accept_retry, retry) = mpsc::channel();
        let accepted = commands.clone();
        thread::Builder::new()
            .name("dsa-session-accept".into())
            .spawn(move || accept_guests(listener, accepted, retry))
            .expect("spawning the session's accept thread");
        let worker = Worker {
            own_commands: commands.clone(),
            launcher: Box::new(launcher),
            listener_closer,
            accept_retry,
            accept_failed: false,
            handshake: Box::new(handshake),
            config,
            shared: Arc::clone(&shared),
            commands: command_rx,
            deferred: VecDeque::new(),
            stop_waited: Duration::ZERO,
            incoming: Arc::clone(&incoming),
            channel: None,
            channel_generation: 0,
            exit_notified: false,
            exit_told: false,
            ticked_at: Instant::now(),
            secret: None,
            shutting_down: false,
            lifecycle: Lifecycle::new(Instant::now()),
            power: None,
            power_pending: false,
            connection: None,
            connection_pending: false,
            monitor_hz: None,
            battery_saver: false,
            refresh_sent: None,
            refresh_pending: false,
            display_asked: None,
            host_memory_low: false,
            host_memory_pending: false,
            device_ports: BTreeSet::new(),
            device_ports_pending: BTreeSet::new(),
            file_server_pending: false,
            tasks_shown: None,
            tasks_shown_pending: false,
            graphics_waits: Vec::new(),
            graphics_waits_pending: false,
            caption_compat: None,
            caption_compat_pending: false,
            caption_geometry: None,
            caption_geometry_pending: false,
            system_settings: None,
            gamepads: GamepadTable::new(),
            system_pending: false,
            prerequisite_told: false,
            next_exit_check: Instant::now(),
            next_diagnosis: Instant::now(),
            retry_boot: false,
            start_again: false,
            stop_asked: false,
            silent_retried: false,
            boots: false,
            links_in_android: false,
            link_gate: LinkGate::default(),
            next_clock_probe: Instant::now(),
            clipboard_sharing: true,
            host_clipboard: None,
            clipboard_last: None,
            clipboard_image_in: clipboard::ImageAssembler::default(),
            clipboard_image_out: 0,
            notifications: HashMap::new(),
            notification_limit: RateLimit::new(Instant::now()),
            notice_posted: HashMap::new(),
            dismissals: Vec::new(),
            offered_reinstalls: HashMap::new(),
            sleep_waiters: Vec::new(),
            clock_pending: None,
            disk_pending: false,
        };
        let worker = thread::Builder::new()
            .name("dsa-session".into())
            .spawn(move || worker.run())
            .expect("spawning the session thread");
        Session {
            commands,
            shared,
            incoming,
            worker: Some(worker),
            freeze_delay,
            adb_connect: Mutex::new(None),
            adb_key_source: Mutex::new(None),
            adb_bridge: Mutex::new(None),
            android_files_location: Mutex::new(None),
            adb_auto_connect: AtomicBool::new(true),
            adb_watcher: Mutex::new(None),
            adb_advertise: Mutex::new(None),
            adb_advert: Mutex::new(None),
            captured_buttons: AtomicU32::new(0),
        }
    }

    /// Lets developer mode reach the guest's adbd through `connect`, which opens a stream to it.
    pub fn set_adb_connect(&self, connect: AdbConnect) {
        *self.adb_connect.lock().unwrap_or_else(|e| e.into_inner()) = Some(connect);
    }

    /// Has the guest accept the user's adb key as `source` reads it, at each connection to
    /// developer mode's port and before that connection reaches adbd. Called before
    /// [`Session::developer_mode`].
    pub fn set_adb_key(&self, source: AdbKeySource) {
        *self
            .adb_key_source
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    /// Turns developer mode on or off, as the user's setting says. On, the guest starts adbd
    /// and the host listens on `127.0.0.1:port` (port 0 takes any free port) and bridges each
    /// connection to it; off, the port closes and the guest stops adbd. It fails, and changes
    /// nothing, when the port cannot be opened or the platform cannot reach the guest's adbd.
    pub fn developer_mode(&self, on: bool, port: u16) -> Result<(), String> {
        let mut bridge = self.adb_bridge.lock().unwrap_or_else(|e| e.into_inner());
        if on {
            let connect = self
                .adb_connect
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .ok_or_else(|| {
                    "this host cannot reach adb in Android, so developer mode stays off".to_string()
                })?;
            if bridge.as_ref().map(|(open, _)| *open) != Some(port) {
                // A new port: the old one closes first, so the same port can be chosen again.
                *bridge = None;
                let (shared, commands) = (Arc::clone(&self.shared), self.commands.clone());
                let key = self
                    .adb_key_source
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let guest: GuestAdb = Arc::new(move || {
                    // Refused at once while no guest runs, rather than after `connect` waited for
                    // one. Whether one runs the session knows, also of a guest without an ID.
                    let boot = shared.running_boot().ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::NotConnected,
                            "Android is not running",
                        )
                    })?;
                    // adb has its key by the time it connects. One adbd does not know yet would
                    // leave adb with a connection it keeps as unauthorized, so the key goes
                    // first, and without it the connection goes no further.
                    if let Some(key) = key.as_ref().and_then(|key| key()) {
                        give_adb_key(&shared, &commands, key).map_err(|why| {
                            std::io::Error::other(format!(
                                "Android did not take the user's adb key: {why}"
                            ))
                        })?;
                    }
                    connect(boot.vm_id.as_deref())
                });
                let opened = AdbBridge::start(port, guest).map_err(|error| {
                    format!(
                        "cannot listen for adb on 127.0.0.1:{port} ({error}); another program \
                         may use it, so choose another port (dsa settings set adb-port <port>)"
                    )
                })?;
                eprintln!(
                    "developer mode: on; adb connects to {} (adb connect {})",
                    opened.address(),
                    opened.address()
                );
                *bridge = Some((port, opened));
            }
        } else if bridge.take().is_some() {
            eprintln!("developer mode: off; the adb port is closed");
        }
        let open = bridge.as_ref().map(|(_, bridge)| bridge.address().port());
        drop(bridge);
        self.follow_adb_port(open);
        self.shared
            .developer_mode_told
            .fetch_or(on, Ordering::SeqCst);
        if self.shared.developer_mode.swap(on, Ordering::SeqCst) != on {
            send_quietly(
                &self.shared,
                &self.commands,
                Body::DeveloperMode(control::DeveloperMode { on }),
            );
        }
        Ok(())
    }

    /// Lets developer mode attach its port to the user's adb server, reached through `link`,
    /// so adb lists the guest without `adb connect`. It watches from now on, while developer
    /// mode and the auto-connect setting are both on.
    pub fn set_adb_server(&self, link: AdbServerLink) {
        let shared = Arc::clone(&self.shared);
        // Android answers adb once it has booted with its agent connected; frozen, starting or
        // stopping, it does not.
        let guest_ready: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            matches!(
                shared.status.lock().unwrap_or_else(|e| e.into_inner()).0,
                SessionState::Active | SessionState::Dozing
            )
        });
        match AutoConnectWatcher::start(
            link,
            guest_ready,
            crate::adb_discovery::SERVER_LOOK_INTERVAL,
        ) {
            Ok(watcher) => {
                // Android's state decides whether it can answer adb: the watcher looks again
                // when it changes.
                self.shared.state_bells.add(watcher.bell());
                // Where auto-connect stands is told on the watches of the state too.
                let told = Arc::downgrade(&self.shared);
                watcher.on_change(Box::new(move || {
                    if let Some(shared) = told.upgrade() {
                        shared.state_bells.ring();
                    }
                }));
                watcher.set_auto_connect(self.adb_auto_connect.load(Ordering::SeqCst));
                watcher.set_developer_mode(self.adb_address().map(|address| address.port()));
                *self.adb_watcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(watcher);
            }
            Err(error) => {
                eprintln!("adb auto-connect: cannot watch the adb server ({error}); adb connect still works")
            }
        }
    }

    /// Lets the watch of the user's adb server hear one start through `starts` while none runs,
    /// instead of looking for one on a clock. Called after [`Session::set_adb_server`].
    pub fn set_adb_server_starts(&self, starts: crate::adb_discovery::AdbServerStarts) {
        if let Some(watcher) = self
            .adb_watcher
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            watcher.hear_server_starts(starts);
        }
    }

    /// Lets developer mode advertise its port over mDNS through `advertise`, while it is on.
    pub fn set_adb_advertise(&self, advertise: AdbAdvertise) {
        *self.adb_advertise.lock().unwrap_or_else(|e| e.into_inner()) = Some(advertise);
        self.follow_adb_port(self.adb_address().map(|address| address.port()));
    }

    /// Turns the user's auto-connect setting on or off. Off, the host sends the adb server
    /// nothing more, and a device already attached stays as it is.
    pub fn adb_auto_connect(&self, on: bool) {
        self.adb_auto_connect.store(on, Ordering::SeqCst);
        if let Some(watcher) = self
            .adb_watcher
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            watcher.set_auto_connect(on);
        }
    }

    /// Where auto-connect stands: off, waiting for an adb server or for Android, attached, or
    /// detached by the user.
    pub fn adb_auto_connect_state(&self) -> AutoConnectState {
        self.adb_watcher
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(AutoConnectState::Off, AutoConnectWatcher::state)
    }

    /// Points auto-connect and the mDNS advertisement at developer mode's port, or ends both
    /// when it is closed.
    fn follow_adb_port(&self, open: Option<u16>) {
        if let Some(watcher) = self
            .adb_watcher
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            watcher.set_developer_mode(open);
        }
        let mut advert = self.adb_advert.lock().unwrap_or_else(|e| e.into_inner());
        if advert.as_ref().map(|(port, _)| *port) == open {
            return;
        }
        // The old advertisement ends before a new one names another port.
        *advert = None;
        let Some(port) = open else {
            return;
        };
        let advertise = self
            .adb_advertise
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(handle) = advertise.and_then(|advertise| advertise(port)) {
            eprintln!(
                "developer mode: advertised {} over mDNS as {} on 127.0.0.1 only",
                crate::adb_discovery::mdns_instance_name(port),
                crate::adb_discovery::MDNS_SERVICE_TYPE
            );
            *advert = Some((port, handle));
        }
    }

    /// Shares the user's host folders named in `folders` with the guest while `on`, as the
    /// user's file sharing setting says. The guest mounts them, or takes them away, as soon as
    /// it is told; the file server refuses a folder from the moment it is no longer shared.
    pub fn share_folders(&self, on: bool, folders: Vec<String>) {
        let wanted = Sharing { on, folders };
        // Whoever holds the folders hears of each save: that is when a refused one is tried again.
        if let Some(held) = self.shared.held_folders() {
            held.want(wanted.names());
        }
        let changed = {
            let mut sharing = self
                .shared
                .file_sharing
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let changed = *sharing != wanted;
            *sharing = wanted;
            changed
        };
        if changed {
            let follow = self
                .shared
                .kernel_shares
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            // The kernel is let into a folder before the guest mounts it, and out of it after.
            if let Some(follow) = follow {
                follow(&self.sharing());
            }
            self.tell_shared_folders();
        }
    }

    /// Tells the guest which folders it is to show now, unless it was told just that: each word
    /// has it look at its mounts, and at the media in every folder, again.
    fn tell_shared_folders(&self) {
        let telling = self.shared.telling_folders.lock();
        let mut told = telling.unwrap_or_else(|e| e.into_inner());
        let body = self.shared.file_sharing_body();
        if *told == body {
            return;
        }
        *told = body.clone();
        if let Some(body) = body {
            send_quietly(&self.shared, &self.commands, body);
        }
    }

    /// Shares the user's folders as [`Session::share_through_the_kernel`] does, where the host
    /// gives a folder only to a program in the user's own session: that program offers the kernel
    /// the folders itself, and the guest is shown those it says it has
    /// ([`Session::held_folders`]). `is_kernel` says whether a process is the kernel's.
    pub fn share_held_folders(
        &self,
        location: String,
        is_kernel: impl Fn(u32) -> bool + Send + Sync + 'static,
    ) {
        let held = Arc::new(HeldFolders::new(is_kernel));
        held.want(self.sharing().names());
        let now = &self.shared;
        *now.held_folders.lock().unwrap_or_else(|e| e.into_inner()) = Some(held);
        *now.shares_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(location);
    }

    /// Where what the user is told about their Android is kept, for their window manager to show.
    pub fn notices(&self) -> Arc<dsx_window::notice_board::Board> {
        Arc::clone(&self.shared.notices)
    }

    /// The user's folders that a program of theirs holds, on a host where one does.
    pub fn held_folders(&self) -> Option<Arc<HeldFolders>> {
        self.shared.held_folders()
    }

    /// What became of the folders that are held changed: the guest is shown those it can have, and
    /// whoever follows the settings reads them again.
    pub fn held_folders_changed(&self) {
        self.tell_shared_folders();
        self.shared.state_bells.ring();
    }

    /// Shares the user's folders through the guest's kernel: the kernel uses each folder with
    /// the host's own file calls, as the user, and the guest mounts it with the kernel's file
    /// system for the host's folders ([`crate::hosted_boot::shared_folder`]). `follow`
    /// offers the kernel the folders shared now and no others, now
    /// and after each change of the setting, before the guest is told; `location` is the folder
    /// in the guest's shared storage they go under.
    pub fn share_through_the_kernel(&self, location: String, follow: FollowSharing) {
        *self
            .shared
            .shares_at
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(location);
        *self
            .shared
            .kernel_shares
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&follow));
        follow(&self.sharing());
    }

    /// Sets the user's root elevation settings: the computer's switch and the apps with a
    /// level the user set, off included. The running Android is told at once, so a changed level applies
    /// without a restart; so does turning the switch off. Turning it on applies from the next
    /// start of Android, as the kernel's su guard and the relay are set up at boot. Each boot
    /// is told again once its agent connects.
    pub fn set_root_elevation_config(&self, on: bool, apps: Vec<AppLevel>) {
        {
            let mut now = self
                .shared
                .root_config
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            now.on = on;
            if !on && now.boot_on.is_some() {
                now.off_since_boot = true;
            }
            now.apps = apps;
            now.apps.sort_by(|a, b| a.package.cmp(&b.package));
            now.apps.dedup_by(|a, b| a.package == b.package);
        }
        if let Some(body) = self.shared.root_elevation_body(false) {
            send_quietly(&self.shared, &self.commands, body);
        }
    }

    /// Has the host answer the guest's verifier by `policy` and `locks` from now on, and tells
    /// the agent whether installs are restricted, which it keeps for an install asked about
    /// while the host cannot be reached.
    pub fn set_install_policy(
        &self,
        policy: crate::install_policy::InstallPolicy,
        locks: crate::install_policy::Locks,
    ) {
        let restricted = crate::install_policy::refuses_any(&policy, locks);
        let changed = {
            let mut now = self
                .shared
                .install_policy
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let changed = crate::install_policy::refuses_any(&now.0, now.1) != restricted;
            *now = (policy, locks);
            changed
        };
        if changed {
            send_quietly(
                &self.shared,
                &self.commands,
                Body::InstallPolicyState(control::InstallPolicyState { restricted }),
            );
        }
    }

    /// Asks the computer's administrator once, through the same prompt as su calls, to loosen
    /// the computer's app install policy as `what` says. `Ok` names who approved; `Err` says
    /// why not, including when this host has no prompt to ask through.
    pub fn approve_install_policy(&self, what: &str) -> Result<String, String> {
        let approval = self
            .shared
            .root_approval
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(approval, _)| Arc::clone(approval));
        let Some(approval) = approval else {
            return Err("this computer cannot ask its administrator for approval".into());
        };
        approval.approve_owner_mode(crate::root_approval::ApprovalRequest::install_policy(
            what,
            &self.shared.prompt_language(),
        ))
    }

    /// The folders shared now, as the user's setting says.
    pub fn sharing(&self) -> Sharing {
        self.shared
            .file_sharing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Has the host's programs open the guest's whole file tree at `location`, a path every
    /// program of the user opens (`\\dsx\Android` on Windows).
    pub fn set_android_files_location(&self, location: &str) {
        *self
            .android_files_location
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(location.to_string());
    }

    /// Where the host's programs open the guest's whole file tree. Asking for it is the user
    /// asking for their guest's files, so a stopped guest is started: the path answers once it
    /// has booted.
    pub fn android_files(&self) -> Result<String, String> {
        let location = self
            .android_files_location
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "this host cannot show Android's files".to_string())?;
        if self.state() == SessionState::Stopped {
            self.start_because("a request for the address of Android's files");
        }
        Ok(location)
    }

    /// The address adb connects to while developer mode is on.
    pub fn adb_address(&self) -> Option<std::net::SocketAddr> {
        self.adb_bridge
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, bridge)| bridge.address())
    }

    /// Pairs the host's clock with the guest's while the guest runs and `trace` says the
    /// input trace is on: a probe goes to the guest once a second, and each answer becomes a
    /// `clock` line. `None` stops it.
    pub fn set_clock_trace(&self, trace: Option<ClockTrace>) {
        *self
            .shared
            .clock_trace
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = trace;
        // The probes are deadlines of the session's, which it works out again.
        let _ = self.commands.send(Command::Recheck);
    }

    /// Freezes the guest after `after` in Doze from now on, or never with `None`, as when the
    /// user turns freezing on or off.
    pub fn freeze_after(&self, after: Option<Duration>) {
        let _ = self.commands.send(Command::FreezeAfter(after));
    }

    /// Lets the guest be frozen once it has been in Doze for the configured time
    /// ([`SessionConfig::freeze_after`], or [`DEFAULT_FREEZE_AFTER`]), or never.
    pub fn freeze_when_idle(&self, on: bool) {
        self.freeze_after(on.then_some(self.freeze_delay));
    }

    /// Asks the session to start. Ignored unless the session is `Stopped`.
    pub fn start(&self) {
        self.start_because("a start request");
    }

    /// As [`Session::start`], and `reason` (who asked, and why) goes to the log when the
    /// start goes in, so that a start nobody remembers asking for can be traced.
    pub fn start_because(&self, reason: &str) {
        let _ = self.commands.send(Command::Start(reason.to_string()));
    }

    /// Asks the session to stop. From `Stopping` after a failed stop, it retries.
    pub fn stop(&self) {
        self.shared.stop_asked();
        let _ = self.commands.send(Command::Stop);
    }

    /// The current state.
    pub fn state(&self) -> SessionState {
        self.shared
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
    }

    /// The cause of the last stop or failed stop, if there has been one.
    pub fn last_reason(&self) -> Option<StopReason> {
        self.shared
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .clone()
    }

    /// What keeps the guest from being ready, while something does.
    pub fn problem(&self) -> Option<BootProblem> {
        self.shared.problem()
    }

    /// Whether the launcher has failed the start being made, and the session is still finding
    /// out why: reading what keeps the hypervisor off can take the host many seconds. No guest
    /// boots in that time, and the event of the stop, with the reason, always follows. It is
    /// sent before this says `false` again.
    pub fn start_failed(&self) -> bool {
        self.shared.start_failed.load(Ordering::SeqCst)
    }

    /// How many times the session's thread has woken while the guest ran: once for each
    /// request, each message from the guest and each deadline of the lifecycle, never on a
    /// timer of its own. For tests that show a session sleeps while nothing happens.
    pub fn turns(&self) -> usize {
        self.shared.turns.load(Ordering::SeqCst)
    }

    /// Reports that the host cannot run the guest, found before any start: `why` becomes the
    /// last reason of a session that has not stopped for any other reason yet, as a host-side
    /// failure ([`StopReason::HostFailed`]). A start replaces it with how that start ended.
    pub fn report_host_unready(&self, why: &str) {
        let mut status = self.shared.status.lock().unwrap_or_else(|e| e.into_inner());
        if status.0 == SessionState::Stopped && status.1.is_none() {
            status.1 = Some(StopReason::HostFailed {
                why: why.to_string(),
                diagnostics: None,
            });
            drop(status);
            // The reason is part of what a watch of the state is told.
            self.shared.state_bells.ring();
        }
    }

    /// The runtime ID of the guest, if it runs and has one ([`GuestLauncher::vm_id`]).
    pub fn vm_id(&self) -> Option<String> {
        self.shared.running_boot()?.vm_id
    }

    /// The boot that runs, if one does: a number that no other boot of this process has.
    pub fn running_boot(&self) -> Option<u64> {
        self.shared.running_boot().map(|boot| boot.number)
    }

    /// Waits until the session is in `state`, for at most `timeout`. Returns whether it got
    /// there.
    pub fn wait_for(&self, state: SessionState, timeout: Duration) -> bool {
        let status = self.shared.status.lock().unwrap_or_else(|e| e.into_inner());
        let (status, _) = self
            .shared
            .changed
            .wait_timeout_while(status, timeout, |status| status.0 != state)
            .unwrap_or_else(|e| e.into_inner());
        status.0 == state
    }

    /// Rings `bell` each time the session has taken the guest's word that its agent came or
    /// went (and sent what a new agent is told), for tests that act once it has. A closed bell
    /// is let go.
    pub fn ring_when_agent_changed(&self, bell: &crate::queue::Bell) {
        self.shared.agent_changed.add(bell.clone());
    }

    /// Rings `bell` at every change of state from now on, for a thread that waits for this
    /// and other things at once. A closed bell is let go.
    pub fn ring_on_change(&self, bell: &crate::queue::Bell) {
        self.shared.state_bells.add(bell.clone());
    }

    /// Rings `bell` at every change the memory report shows from now on: each change of
    /// state (Doze among them), each report of the guest's memory, and each task that opens or
    /// ends. A closed bell is let go.
    pub fn ring_on_memory_change(&self, bell: &crate::queue::Bell) {
        self.shared.state_bells.add(bell.clone());
        self.shared.memory_bells.add(bell.clone());
    }

    /// Subscribes to state changes from now on.
    pub fn events(&self) -> Receiver<SessionEvent> {
        let (tx, rx) = mpsc::channel();
        self.shared
            .subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        rx
    }

    /// Returns the stream of frames the agent sends while the session is active.
    ///
    /// There is one reader at a time: a new call replaces the previous stream. Frames that
    /// arrive while nobody holds a stream are discarded, so the reader subscribes before
    /// starting the session.
    pub fn incoming(&self) -> Receiver<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        *self.incoming.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        rx
    }

    /// Asks the window manager for the frame the window of a task shows, for a picture
    /// of the app, or for what else `ask` says, through the watches of the tasks. False when the guest has no such task.
    pub fn capture_frame(&self, task_id: i32, capture_id: u64, ask: CaptureAsk) -> bool {
        self.shared.publish_task_told(TaskEvent::CaptureFrame {
            task_id,
            capture_id,
            ask,
        })
    }

    /// A program is about to read task `task_id`, take its picture or give it input. While every
    /// window is minimized or closed the guest's screen goes off after the doze delay, and its
    /// apps then draw nothing and take no input: such a guest wakes, as for a launch, and the
    /// doze delay counts from here. After a wake this waits until Android shows the task again,
    /// which its accessibility tree says: a tree has the task's windows only while they are
    /// visible and take input. It waits for [`TASK_READY_WAIT`] at most; the use then finds what
    /// there is. A guest whose screen is on is ready as it is, and nothing is read.
    pub fn ready_task(&self, task_id: i32) {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.commands.send(Command::TaskUsed(reply_tx)).is_err() {
            return;
        }
        if !reply_rx.recv().unwrap_or(false) {
            return;
        }
        let watch = self.watch_accessibility(task_id);
        let deadline = Instant::now() + TASK_READY_WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match watch.updates.recv_timeout(left) {
                Ok(GuestAccessibility::Tree(tree)) if !tree.roots.is_empty() => return,
                Ok(_) => {}
                Err(_) => {
                    eprintln!(
                        "lifecycle: Android did not show task {task_id} after it woke for it"
                    );
                    return;
                }
            }
        }
    }

    /// The guest's last memory report and how old it is. `None` until the agent has sent one
    /// since the guest started.
    pub fn guest_memory(&self) -> Option<GuestMemoryReport> {
        self.shared
            .guest_memory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(memory, at)| GuestMemoryReport {
                memory: memory.clone(),
                age: at.elapsed(),
            })
    }

    /// Asks the agent for a memory report now; it arrives in [`guest_memory`](Self::guest_memory).
    /// Needs an active session.
    pub fn request_guest_memory(&self) -> Result<(), SessionError> {
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::RequestGuestMemory(control::RequestGuestMemory {})),
        }))
    }

    /// Installs the APK called `name`, of `size` bytes read from `content`, in the guest.
    /// Returns how the install ended, as the agent said, or an error when the APK did not get
    /// there: the guest is not running, `content` ended early or failed, or the agent stopped
    /// answering. Needs a running guest; a frozen one is thawed by the first frame.
    ///
    /// The APK goes in chunks of [`apk::CHUNK_BYTES`], never more than
    /// [`apk::CHUNKS_IN_FLIGHT`] ahead of what the agent says it has written. One install runs
    /// at a time: a second call waits until the first has ended.
    pub fn install_apk(
        &self,
        name: &str,
        size: u64,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, SessionError> {
        self.install_apk_for(name, size, None, content)
    }

    /// Installs an APK as [`install_apk`](Self::install_apk) does, with its native code for
    /// `abi` (`x86_64` or `arm64-v8a`), which the agent gives the package installer as its ABI
    /// override. `None` leaves the choice to the package manager.
    pub fn install_apk_for(
        &self,
        name: &str,
        size: u64,
        abi: Option<&str>,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, SessionError> {
        apk::check_name(name)
            .and_then(|()| apk::check_size(size))
            .map_err(SessionError::InstallRefused)?;
        self.install(name, size, abi, &[], content)
    }

    /// Installs an app made of several files in the guest: the APKs of `parts` go into one
    /// install session, with their native code for `abi` as in
    /// [`install_apk_for`](Self::install_apk_for), and the agent copies the expansion files
    /// among them into the app's folder under `Android/obb/` once the app is installed. Their
    /// bytes are read from `content` one after another, in the order of `parts`; `name` is the
    /// bundle they come from, for the log. Otherwise as [`install_apk`](Self::install_apk).
    pub fn install_parts(
        &self,
        name: &str,
        parts: &[InstallPart],
        abi: Option<&str>,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, SessionError> {
        let size = apk::check_parts(name, parts).map_err(SessionError::InstallRefused)?;
        self.install(name, size, abi, parts, content)
    }

    fn install(
        &self,
        name: &str,
        size: u64,
        abi: Option<&str>,
        parts: &[InstallPart],
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, SessionError> {
        let _turn = self
            .shared
            .install_turn
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let state = self.state();
        if !matches!(
            state,
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) {
            return Err(SessionError::NotActive(state));
        }
        let transfer_id = self
            .shared
            .last_install
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (tx, events) = mpsc::channel();
        self.shared
            .installs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(transfer_id, tx);
        eprintln!(
            "install: sending {name} ({size} bytes, {} files) as install {transfer_id}{}",
            parts.len().max(1),
            abi.map(|abi| format!(", for {abi}")).unwrap_or_default()
        );
        let announce = control::InstallApk {
            transfer_id,
            name: name.to_string(),
            size,
            abi: abi.unwrap_or_default().to_string(),
            parts: parts.iter().map(InstallPart::to_control).collect(),
        };
        let result = self.send_apk(announce, content, &events);
        self.shared
            .installs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&transfer_id);
        match &result {
            Ok(outcome) => eprintln!("install: {name}: {} ({})", outcome, outcome.status),
            Err(why) => eprintln!("install: {name} did not reach Android: {why}"),
        }
        result
    }

    /// Announces the install `install` and sends its content, paced by the agent's progress.
    fn send_apk(
        &self,
        install: control::InstallApk,
        content: &mut dyn Read,
        events: &Receiver<InstallEvent>,
    ) -> Result<InstallOutcome, SessionError> {
        let transfer_id = install.transfer_id;
        let size = install.size;
        let name = install.name.clone();
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::InstallApk(install)),
        }))?;
        let window = apk::CHUNK_BYTES as u64 * apk::CHUNKS_IN_FLIGHT;
        let mut sent = 0u64;
        let mut written = 0u64;
        let mut waited = Duration::ZERO;
        loop {
            while sent < size && sent < written + window {
                let length = (size - sent).min(apk::CHUNK_BYTES as u64) as usize;
                let mut data = vec![0u8; length];
                if let Err(error) = content.read_exact(&mut data) {
                    self.cancel_install(transfer_id, events);
                    return Err(SessionError::InstallRefused(format!(
                        "the APK did not arrive whole: {error}"
                    )));
                }
                if let Err(error) = self.send(dsa_protocol::encode(&control::Envelope {
                    body: Some(Body::ApkChunk(control::ApkChunk {
                        transfer_id,
                        offset: sent,
                        data,
                    })),
                })) {
                    self.cancel_install(transfer_id, events);
                    return Err(error);
                }
                sent += length as u64;
            }
            match events.recv_timeout(INSTALL_POLL) {
                Ok(InstallEvent::Done(outcome)) => return Ok(outcome),
                Ok(InstallEvent::Progress(received)) => {
                    if received > size {
                        self.cancel_install(transfer_id, events);
                        return Err(SessionError::InstallRefused(format!(
                            "Android says it has {received} bytes of {name}, which has {size}"
                        )));
                    }
                    written = written.max(received);
                    waited = Duration::ZERO;
                }
                Err(RecvTimeoutError::Timeout) => {
                    let state = self.state();
                    if !matches!(
                        state,
                        SessionState::Active | SessionState::Dozing | SessionState::Frozen
                    ) {
                        return Err(SessionError::NotActive(state));
                    }
                    waited += INSTALL_POLL;
                    // Once the whole APK is there the guest verifies and installs it, which
                    // takes far longer than writing a chunk.
                    let limit = if written >= size {
                        INSTALL_TIMEOUT
                    } else {
                        CHUNK_TIMEOUT
                    };
                    if waited >= limit {
                        self.cancel_install(transfer_id, events);
                        return Err(SessionError::InstallRefused(format!(
                            "Android has not answered about {name} for {} s; it may be busy, \
                             try again",
                            limit.as_secs()
                        )));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Err(SessionError::Gone),
            }
        }
    }

    /// Asks the guest's control daemon to remove the ARM translation package's image an older
    /// DSA left on the user's disk.
    pub fn remove_arm_translation(&self) -> Result<GuestArmTranslation, SessionError> {
        let state = self.arm_translation_exchange(Body::ArmTranslationRemove(
            control::ArmTranslationRemove {},
        ))?;
        if state.error.is_empty() {
            Ok(guest_arm_translation(state))
        } else {
            Err(SessionError::InstallRefused(state.error))
        }
    }

    /// Asks the guest's control daemon where ARM translation stands. Needs a guest that is
    /// active or dozing: a frozen one is not thawed for it.
    pub fn arm_translation(&self) -> Result<GuestArmTranslation, SessionError> {
        let state = self.state();
        if !matches!(state, SessionState::Active | SessionState::Dozing) {
            return Err(SessionError::NotActive(state));
        }
        self.arm_translation_exchange(Body::ArmTranslationQuery(control::ArmTranslationQuery {}))
            .map(guest_arm_translation)
    }

    /// Sends `body` to the control daemon and waits for its ArmTranslationState.
    fn arm_translation_exchange(
        &self,
        body: Body,
    ) -> Result<control::ArmTranslationState, SessionError> {
        let _turn = self
            .shared
            .arm_translation_turn
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (tx, events) = mpsc::channel();
        *self
            .shared
            .arm_translation
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let sent = self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(body),
        }));
        let answer = sent.and_then(|()| {
            events.recv_timeout(ARM_TRANSLATION_WAIT).map_err(|_| {
                SessionError::NoAnswer("Android did not say where ARM translation stands".into())
            })
        });
        *self
            .shared
            .arm_translation
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        answer
    }

    /// Asks the guest's control daemon to remove the Google apps' image an older DSA left on
    /// the user's disk.
    pub fn remove_gapps(&self) -> Result<GuestGapps, SessionError> {
        let state = self.gapps_exchange(Body::GappsRemove(control::GappsRemove {}))?;
        if state.error.is_empty() {
            Ok(guest_gapps(state))
        } else {
            Err(SessionError::InstallRefused(state.error))
        }
    }

    /// Asks the guest where the Google apps stand, with the Google Services Framework Android
    /// ID when they run. Needs a guest that is active or dozing: a frozen one is not thawed
    /// for it.
    pub fn gapps(&self) -> Result<GuestGapps, SessionError> {
        let state = self.state();
        if !matches!(state, SessionState::Active | SessionState::Dozing) {
            return Err(SessionError::NotActive(state));
        }
        let mut guest = self
            .gapps_exchange(Body::GappsQuery(control::GappsQuery {}))
            .map(guest_gapps)?;
        if guest.active {
            guest.device_id = self.google_device_id();
        }
        Ok(guest)
    }

    /// The Google Services Framework Android ID the agent reads, or empty when it does not
    /// answer in time or there is none yet.
    fn google_device_id(&self) -> String {
        let (tx, answers) = mpsc::channel();
        *self
            .shared
            .device_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let sent = self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::GoogleDeviceIdQuery(control::GoogleDeviceIdQuery {})),
        }));
        let id = match sent {
            Ok(()) => answers.recv_timeout(DEVICE_ID_WAIT).unwrap_or_default(),
            Err(_) => String::new(),
        };
        *self
            .shared
            .device_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        id
    }

    /// Reads up to `length` bytes from `offset` of the add-on image `image` that an older DSA
    /// left on the user's disk, which the host moves onto the add-on disk. Says why when the
    /// guest cannot read it. Needs a guest that is active or dozing.
    pub fn read_addon_image(
        &self,
        image: control::AddonImage,
        offset: u64,
        length: u32,
    ) -> Result<control::AddonImagePart, SessionError> {
        let state = self.state();
        if !matches!(state, SessionState::Active | SessionState::Dozing) {
            return Err(SessionError::NotActive(state));
        }
        let _turn = self
            .shared
            .addon_image_turn
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (tx, parts) = mpsc::channel();
        *self
            .shared
            .addon_image
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let sent = self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::AddonImageRead(control::AddonImageRead {
                image: image as i32,
                offset,
                length,
            })),
        }));
        let answer = sent.and_then(|()| loop {
            match parts.recv_timeout(CHUNK_TIMEOUT) {
                // An answer to an earlier read that gave up waiting is not this one's.
                Ok(part) if part.image() != image || part.offset != offset => continue,
                Ok(part) if !part.error.is_empty() => {
                    break Err(SessionError::InstallRefused(part.error))
                }
                Ok(part) => break Ok(part),
                Err(_) => {
                    break Err(SessionError::NoAnswer(
                        "Android did not send the part of the add-on image it was asked for".into(),
                    ))
                }
            }
        });
        *self
            .shared
            .addon_image
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        answer
    }

    /// Sends `body` to the control daemon and waits for its GappsState.
    fn gapps_exchange(&self, body: Body) -> Result<control::GappsState, SessionError> {
        let _turn = self
            .shared
            .gapps_turn
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (tx, events) = mpsc::channel();
        *self.shared.gapps.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let sent = self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(body),
        }));
        let answer = sent.and_then(|()| {
            events.recv_timeout(GAPPS_WAIT).map_err(|_| {
                SessionError::NoAnswer("Android did not say where the Google apps stand".into())
            })
        });
        *self.shared.gapps.lock().unwrap_or_else(|e| e.into_inner()) = None;
        answer
    }

    /// Tells the agent an install will not be finished, and waits a moment for it to say it
    /// has dropped it, so the next install does not start beside it.
    fn cancel_install(&self, transfer_id: u32, events: &Receiver<InstallEvent>) {
        let cancel = dsa_protocol::encode(&control::Envelope {
            body: Some(Body::CancelInstall(control::CancelInstall { transfer_id })),
        });
        if self.send(cancel).is_err() {
            return;
        }
        let deadline = Instant::now() + CANCEL_WAIT;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match events.recv_timeout(left) {
                Ok(InstallEvent::Done(_)) | Err(_) => return,
                Ok(InstallEvent::Progress(_)) => {}
            }
        }
    }

    /// Sends a frame to the agent. Needs an active session.
    pub fn send(&self, frame: Vec<u8>) -> Result<(), SessionError> {
        send_frame(&self.shared, &self.commands, frame)
    }

    /// A window manager of the user began or stopped watching the tasks.
    /// The launcher may keep one running, so what the guest needs is looked at again then,
    /// rather than on the clock.
    pub fn window_manager_watching(&self, _watching: bool) {
        let _ = self.commands.send(Command::WindowManager);
    }

    /// The guest's tasks now, and every change to them from now on. The watch lasts across
    /// restarts of the guest: when it stops, its tasks are removed, and the next boot's
    /// tasks arrive as they appear.
    pub fn watch_tasks(&self) -> TaskWatch {
        let (tx, events) = crate::queue::channel();
        let mut hub = self.shared.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let current = hub.table.snapshot();
        hub.watchers.push(tx);
        TaskWatch { current, events }
    }

    /// The packages and names of the installed apps, without their icons.
    pub fn app_names(&self) -> Vec<crate::memory::breakdown::AppName> {
        let hub = self.shared.tasks.lock().unwrap_or_else(|e| e.into_inner());
        (hub.table.installed_apps().unwrap_or_default().iter())
            .map(|app| crate::memory::breakdown::AppName {
                package: app.package_name.clone(),
                label: app.label.clone(),
            })
            .collect()
    }

    /// Shows the installed apps the host kept from before (read through `kept`) until the
    /// guest lists its own, and has `keeper` keep every list from now on. The guest's own list
    /// always wins; when the guest has listed its apps already, `keeper` is given that list at
    /// once and `kept` is not read. Only the first call counts: a session has one keeper.
    pub fn keep_installed(&self, kept: KeptApps, keeper: InstalledKeeper) {
        {
            let mut slot = self
                .shared
                .installed_keeper
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if slot.is_some() {
                return;
            }
            *slot = Some(keeper);
        }
        let known = self
            .shared
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .table
            .installed()
            .is_some();
        // Read with no lock held; a list the guest gives meanwhile still wins.
        let kept = if known { Vec::new() } else { kept() };
        let listed = {
            let mut hub = self.shared.tasks.lock().unwrap_or_else(|e| e.into_inner());
            match hub.table.remember_installed(&kept) {
                Some(event) => {
                    hub.watchers
                        .retain(|watcher| watcher.send(event.clone()).is_ok());
                    None
                }
                None => hub.table.installed(),
            }
        };
        if let Some(apps) = listed {
            self.shared.keep_installed_list(&apps);
        }
    }

    /// The guest's tasks as the agent last described them, in task ID order.
    pub fn tasks(&self) -> Vec<Task> {
        self.shared
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .table
            .tasks()
    }

    /// Says whether any task window is shown. The session keeps the latest word in every
    /// state, so a guest that starts with no window shown goes into Doze after the delay.
    pub fn windows_shown(&self, shown: bool) -> Result<(), SessionError> {
        self.shared.publish_power(GuestPower::WindowsShown(shown));
        self.commands
            .send(Command::WindowsShown(shown))
            .map_err(|_| SessionError::Gone)
    }

    /// Says which tasks have their window shown: open and not minimized. The session keeps the
    /// latest word in every state; the guest is told now if it is up, and each time it connects,
    /// so it keeps less memory for a minimized task's app.
    pub fn tasks_shown(&self, task_ids: Vec<i32>) -> Result<(), SessionError> {
        self.commands
            .send(Command::TasksShown(task_ids))
            .map_err(|_| SessionError::Gone)
    }

    /// Says which of the guest's processes the graphics renderer waits for before it ends while
    /// the guest rests: the guest ends those it keeps only as a cache. The session keeps the
    /// latest word while the guest runs, for a control daemon that connects again; a new boot
    /// has none of these processes.
    pub fn graphics_waits(&self, process_ids: Vec<u32>) -> Result<(), SessionError> {
        self.commands
            .send(Command::GraphicsWaits(process_ids))
            .map_err(|_| SessionError::Gone)
    }

    /// Says which apps start below the title bar, which keep their focus while another app's
    /// window has it (`keep_focus`), which draw in the title bar with the contract forced
    /// (`title_bar_contract`), and which draw there themselves once their tasks get the desktop
    /// caption insets (`desktop_caption`), as the user chose for each over DSA's built-in
    /// list. The session keeps the latest word in
    /// every state; the guest is told now if it is up, and each time it connects, so a task
    /// that starts has its insets settled before its first screen.
    pub fn caption_compat(
        &self,
        below_title_bar: Vec<String>,
        keep_focus: Vec<String>,
        title_bar_contract: Vec<String>,
        desktop_caption: Vec<String>,
    ) -> Result<(), SessionError> {
        self.commands
            .send(Command::CaptionCompat(control::CaptionCompat {
                below_title_bar,
                keep_focus,
                title_bar_contract,
                desktop_caption,
            }))
            .map_err(|_| SessionError::Gone)
    }

    /// The title bar band the host's task windows draw at each density its monitors have. The
    /// session keeps the latest word in every state; the guest is told now if it is up, and
    /// each time it connects, so a task that starts is given its band before its window opens.
    pub fn caption_geometry(
        &self,
        bands: Vec<crate::tasks::DensityCaption>,
    ) -> Result<(), SessionError> {
        self.commands
            .send(Command::CaptionGeometry(control::CaptionGeometry {
                caption: bands
                    .into_iter()
                    .map(|band| control::DensityCaption {
                        density_dpi: band.density_dpi,
                        height: band.height,
                        start_width: band.start_width,
                        end_width: band.end_width,
                        app_drawn_height: band.app_drawn_height,
                    })
                    .collect(),
            }))
            .map_err(|_| SessionError::Gone)
    }

    /// Records the host's power, which the guest is told now if it is up, and each time its
    /// agent connects.
    pub fn set_power(&self, state: PowerState) {
        let _ = self.commands.send(Command::Power(state));
    }

    /// Records what the host is on the internet by (`None`: nothing), which Android shows its
    /// apps as the device's own connection. The guest is told now if it is up, and each time its
    /// agent connects. Only for a guest whose programs' connections are the host's own.
    pub fn set_connection(&self, connection: Option<HostConnection>) {
        let _ = self.commands.send(Command::Connection(connection));
    }

    /// Records the refresh rate of the user's fastest monitor, in hertz. With the host's
    /// battery saver it sets the guest display's refresh rate
    /// ([`crate::guest_refresh::refresh_rate`]), which the guest is told now if it is up, on
    /// each change, and each time its agent connects.
    pub fn set_monitor_refresh(&self, hz: u32) {
        let _ = self
            .commands
            .send(Command::Refresh(RefreshInput::MonitorHz(hz)));
    }

    /// Records whether the host's battery saver is on, for a host that reads it apart from the
    /// rest of its power. A host that calls [`Session::set_power`] needs no more: the
    /// `power_saver` in its state counts the same.
    pub fn set_battery_saver(&self, on: bool) {
        let _ = self
            .commands
            .send(Command::Refresh(RefreshInput::BatterySaver(on)));
    }

    /// Records whether the host is short of memory. The guest is told now if it is up, and
    /// when its agent connects while the host is short, so it gives back what it can spare.
    pub fn host_memory_low(&self, low: bool) {
        let _ = self.commands.send(Command::HostMemoryLow(low));
    }

    /// What to do each time this session changes how much of the host's memory it uses (an
    /// app's window opens or closes, the guest grows or gives memory back, reports its memory,
    /// enters or leaves Doze, it starts or stops): the power hub asks the platform for a
    /// reading of the host's memory then.
    pub(crate) fn on_memory_moment(&self, hook: crate::power::MemoryMomentHook) {
        *self
            .shared
            .memory_moments
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Records that the host has just started listening on the guest's device port `port`.
    /// The guest's control daemon is told now if it is connected, and each time it connects, so
    /// a HAL that could not reach the port tries again then rather than on a timer.
    pub fn device_port_listening(&self, port: u32) {
        let _ = self.commands.send(Command::DevicePortListening(port));
    }

    /// The window the running guest has its graphics memory in, whose cap the renderer keeps to.
    /// None while the guest has none and while it is not running.
    pub fn graphics_window(&self) -> Option<crate::graphics_memory::DataWindow> {
        *self
            .shared
            .graphics_window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Records the host's system settings (time zone, languages, regional format, theme and
    /// accent color). The guest's agent is told now if it is there, and each time it connects.
    pub fn set_system_settings(&self, settings: SystemSettings) {
        let settings = settings.checked();
        if let Some(language) = settings.locales.first() {
            *self
                .shared
                .prompt_language
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = language.clone();
        }
        let input = SystemInput::Settings(settings);
        let _ = self.commands.send(Command::System(input));
    }

    /// Has `approval` decide the su calls of the guest's apps: the host's administrator prompt
    /// and the host log. Without it, every su call is refused at once. Its policy starts again
    /// at each start of Android, which clears every app's grace.
    pub fn set_root_approval(&self, approval: Arc<RootApproval>) {
        *self
            .shared
            .root_approval
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((approval, self.commands.clone()));
    }

    /// Asks the computer's administrator, through the same prompt as su calls, to let
    /// `package` keep root without asking each time. The prompt shows the app's name and icon
    /// as the guest last listed them. `Err` says why not, including when this host has no
    /// prompt to ask through.
    pub fn approve_keep_root(&self, package: &str) -> Result<(), String> {
        let approval = self
            .shared
            .root_approval
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(approval, _)| Arc::clone(approval));
        let Some(approval) = approval else {
            return Err("this computer cannot ask its administrator for root approval".into());
        };
        let app = self
            .shared
            .installed_app(package)
            .unwrap_or_else(|| AppInfo {
                package_name: package.to_string(),
                ..Default::default()
            });
        let request = crate::root_approval::ApprovalRequest::keep_root(app)
            .with_language(&self.shared.prompt_language());
        approval.approve_keep_root_request(request)
    }

    /// Asks the computer's administrator once, through the same prompt as su calls, to let this
    /// user's root requests ask only the account's owner from now on. `Ok` names who approved;
    /// `Err` says why not, including when this host has no prompt to ask through.
    pub fn approve_owner_mode(&self) -> Result<String, String> {
        let approval = self
            .shared
            .root_approval
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(approval, _)| Arc::clone(approval));
        let Some(approval) = approval else {
            return Err("this computer cannot ask its administrator for root approval".into());
        };
        approval.approve_owner_mode(crate::root_approval::ApprovalRequest::owner_mode(
            &self.shared.prompt_language(),
        ))
    }

    /// Keeps, in `first_boot`, how the starts go until Android has opened the user's data: each
    /// start is counted before it is made, and once Android has booted its agent is asked to
    /// read its apps' files. Set before the first start.
    pub fn follow_first_boot(&self, first_boot: impl Into<Arc<crate::first_boot::FirstBoot>>) {
        *self
            .shared
            .first_boot
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(first_boot.into());
    }

    /// Gives the guest's agent the device name `source` says each time it connects, which the
    /// agent makes the guest's.
    pub fn set_device_name_source(&self, source: DeviceNameSource) {
        *self
            .shared
            .device_name
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    /// Reads the monitors connected with `source` each time a task's window opens. When they
    /// need a larger guest display than the guest has ([`crate::guest_display::grown_for_window`]),
    /// the guest is told to grow it, without restarting Android. Without a source the display
    /// keeps the size it started with.
    pub fn set_monitor_source(&self, source: crate::guest_display::MonitorSource) {
        *self
            .shared
            .display_monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    /// Passes a change to the host's game controllers on. The session keeps the controllers
    /// connected, so a guest that boots later, or whose control daemon restarts, gets them too.
    pub fn gamepad(&self, event: GamepadEvent) {
        let _ = self
            .commands
            .send(Command::System(SystemInput::Gamepad(event)));
    }

    /// The rumble effects the guest's apps play on the host's controllers, from now on. The
    /// watch lasts across restarts of the guest.
    pub fn watch_gamepad_rumble(&self) -> crate::queue::Receiver<GamepadRumble> {
        let (tx, rx) = crate::queue::channel();
        self.shared
            .rumble_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        rx
    }

    /// Says that the host is about to sleep (sleep, hibernate or modern standby). A running
    /// guest's screen goes off, so it goes into Doze, and its control daemon writes its pending
    /// file data to disk. The receiver gets a message once the guest says that is done, or at
    /// once when no guest is running to say it; it is closed instead if the guest goes away or
    /// the host wakes first. The caller decides how long to wait.
    pub fn host_sleeping(&self) -> Receiver<()> {
        let (reply, done) = mpsc::channel();
        if let Err(mpsc::SendError(Command::HostSleep(reply))) =
            self.commands.send(Command::HostSleep(reply))
        {
            let _ = reply.send(());
        }
        done
    }

    /// Says that the host woke, its wall clock reading `wall_clock`. The guest's clock is set to
    /// it, now or once the guest can hear (thawed, or its agent connected again), and the
    /// guest's screen comes back on if it was on before the host slept. Time the host slept
    /// does not count towards the freeze and boot timers.
    pub fn host_woke(&self, wall_clock: SystemTime) {
        let _ = self.commands.send(Command::HostWoke(wall_clock));
    }

    /// Says that the host's clock was set while the host was awake (by the user or by the
    /// host's time service), its wall clock reading `wall_clock`. The guest's clock is set to
    /// it, now or once the guest can hear (thawed, or its agent connected again); a later
    /// setting before then replaces this one. Nothing else changes: the guest's state, its
    /// screen and its timers stay as they are. A stopped guest takes the host's clock when it
    /// next boots.
    pub fn host_clock_set(&self, wall_clock: SystemTime) {
        let _ = self.commands.send(Command::HostClockSet(wall_clock));
    }

    /// Says that the host's clipboard got `text`. It goes to the guest while sharing is on and
    /// the guest is `Active` or `Dozing`; otherwise the latest text waits for the guest to get
    /// there. Taken in every state.
    pub fn host_clipboard(&self, text: String) {
        let _ = self
            .commands
            .send(Command::HostClipboard(clipboard::Clip::Text(text)));
    }

    /// Says that the host's clipboard got an image, as PNG. It goes to the guest in the same
    /// way as text, in pieces; a PNG longer than
    /// [`MAX_IMAGE_BYTES`](crate::clipboard::MAX_IMAGE_BYTES) is dropped and logged.
    pub fn host_clipboard_image(&self, png: Vec<u8>) {
        let _ = self
            .commands
            .send(Command::HostClipboard(clipboard::Clip::Image(png.into())));
    }

    /// The text and the images the guest copies from now on, while sharing is on. The watch
    /// lasts across restarts of the guest.
    pub fn watch_clips(&self) -> crate::queue::Receiver<clipboard::Clip> {
        let (tx, rx) = crate::queue::channel();
        self.shared
            .clip_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        rx
    }

    /// Shares the clipboards (`on`, the default) or stops sharing them, as the user's setting
    /// says. While they are not shared, nothing crosses in either direction.
    pub fn share_clipboard(&self, on: bool) {
        let _ = self.commands.send(Command::ShareClipboard(on));
    }

    /// Opens a shell in the guest for the host's terminal, and gives the connection that carries
    /// it, which the guest opens on the port [`Session::serve_shells`] serves. Needs a running
    /// guest; a frozen one is thawed by the frame that asks for the shell.
    pub fn open_shell(
        &self,
        spec: &crate::terminal::ShellSpec,
    ) -> Result<crate::terminal::ShellLink, String> {
        let shells = &self.shared.shells;
        let (id, opened) = shells.expect();
        if let Err(error) = self.send(crate::terminal::open_frame(id, spec)) {
            shells.forget(id);
            return Err(error.to_string());
        }
        // The guest answers for each, and its stop answers for the rest.
        opened
            .recv()
            .map_err(|_| "Android stopped before the shell opened".to_owned())?
    }

    /// Serves the port of the shells' connections on `listener` for the life of the session.
    /// Each connection that proves it knows the running boot's secret is for the shell its first
    /// message names, and is handed to whoever asked for that one ([`Session::open_shell`]).
    pub fn serve_shells(&self, mut listener: Box<dyn Listener>, build: &str) {
        let (shared, commands) = (Arc::clone(&self.shared), self.commands.clone());
        let hello = dsa_protocol::handshake::local_hello(control::Role::Host, build);
        let spawned = thread::Builder::new()
            .name("dsa-shells".into())
            .spawn(move || {
                let ended = crate::accept_wait::accept_until_stopped(
                    &mut *listener,
                    &shared.log_port_stop.clone(),
                    |error| eprintln!("terminal: a shell cannot connect: {error}"),
                    |connection, hold| {
                        let (shared, commands) = (Arc::clone(&shared), commands.clone());
                        let hello = hello.clone();
                        let spawned = thread::Builder::new()
                            .name("dsa-shell-connects".into())
                            .spawn(move || {
                                if let Err(why) =
                                    take_shell(connection, hold, &shared, commands, &hello)
                                {
                                    eprintln!("terminal: refused a shell's connection: {why}");
                                }
                            });
                        if let Err(error) = spawned {
                            eprintln!("terminal: a shell's connection cannot be served: {error}");
                        }
                    },
                );
                if let Err(error) = ended {
                    eprintln!("terminal: shells can connect no more: {error}");
                }
            });
        if let Err(error) = spawned {
            eprintln!("terminal: the shells' port cannot be served: {error}");
        }
    }

    /// The text the guest copies from now on, while sharing is on. The watch lasts across
    /// restarts of the guest.
    pub fn watch_clipboard(&self) -> crate::queue::Receiver<String> {
        let (tx, rx) = crate::queue::channel();
        self.shared
            .clipboard_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        rx
    }

    /// The guest's power hints from now on, and each time the guest stops. The watch lasts
    /// across restarts of the guest.
    pub fn watch_power_hints(&self) -> Receiver<GuestPower> {
        let (tx, rx) = mpsc::channel();
        self.shared
            .power_hint_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        rx
    }

    /// The print jobs the guest's apps start from now on, each to one watcher only, which opens
    /// its print dialog; then the documents its layouts make, and the job's withdrawal. The
    /// watch lasts across restarts of the guest.
    pub fn watch_print_jobs(&self) -> crate::queue::Receiver<PrintEvent> {
        let (tx, rx) = crate::queue::channel();
        self.shared
            .print_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        rx
    }

    /// Asks the app that prints the job `job_id` for its document laid out as `layout`; the
    /// document comes to the watcher that has the job. A job the guest no longer has (it was
    /// withdrawn) is left alone.
    pub fn lay_out_print_job(
        &self,
        job_id: u32,
        layout_id: u32,
        layout: &PrintLayout,
    ) -> Result<(), SessionError> {
        let message = self
            .shared
            .prints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lay_out(job_id, layout_id, layout);
        let Some(message) = message else {
            eprintln!("print: a layout of job {job_id} came after Android let go of it");
            return Ok(());
        };
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::PrintLayout(message)),
        }))
    }

    /// Tells the guest what became of a print job a watcher was given, so it ends the job with
    /// the app the same way. A job the guest no longer has (it was withdrawn) is left alone.
    pub fn print_result(&self, job_id: u32, outcome: &PrintOutcome) -> Result<(), SessionError> {
        self.shared.forget_print_owner(job_id);
        let guest_id = self
            .shared
            .prints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .answered(job_id);
        let Some(guest_id) = guest_id else {
            eprintln!("print: the outcome of job {job_id} came after Android let go of it");
            return Ok(());
        };
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::PrintJobResult(outcome.to_control(guest_id))),
        }))
    }

    /// Serves the guest's speech and spelling from now on: its requests come to the returned
    /// watch while no client that came before still serves them. The watch lasts across
    /// restarts of the guest. Each answer goes back through [`Session::language_answer`], and
    /// [`Session::language_server_gone`] says when the client has gone.
    pub fn serve_language(&self) -> language::relay::Served {
        self.shared.language().serve()
    }

    /// Passes an answer of client `server`'s to the guest, if it answers a request the client
    /// has. Anything that is no answer is an error, and reaches nobody.
    pub fn language_answer(&self, server: u64, envelope: control::Envelope) -> Result<(), String> {
        let Some(body) = envelope.body else {
            return Err("an empty message".into());
        };
        if let Some(answer) = self.shared.language().answer(server, body)? {
            send_quietly(&self.shared, &self.commands, answer);
        }
        Ok(())
    }

    /// Client `server` no longer serves the guest's speech and spelling: what it had not
    /// answered fails in the guest.
    pub fn language_server_gone(&self, server: u64) {
        let failures = self.shared.language().server_gone(server);
        for failure in failures {
            send_quietly(&self.shared, &self.commands, failure);
        }
    }

    /// Serves the guest's Bluetooth from now on: its Bluetooth messages come to the returned
    /// watch while no client that came before still serves them, starting with what the guest
    /// uses now. The watch lasts across restarts of the guest. Each of the client's messages
    /// goes back through [`Session::bluetooth_answer`], and [`Session::bluetooth_server_gone`]
    /// says when the client has gone.
    pub fn serve_bluetooth(&self) -> bluetooth::relay::Served {
        self.shared.bluetooth().serve()
    }

    /// Passes a message of client `server`'s to the guest, if it is one the host sends and the
    /// client serves the guest now. Anything the host never sends is an error, and reaches
    /// nobody.
    pub fn bluetooth_answer(&self, server: u64, envelope: control::Envelope) -> Result<(), String> {
        let Some(body) = envelope.body else {
            return Err("an empty message".into());
        };
        if let Some(answer) = self.shared.bluetooth().answer(server, body)? {
            send_quietly(&self.shared, &self.commands, answer);
        }
        Ok(())
    }

    /// Client `server` no longer serves the guest's Bluetooth: what it had not answered fails
    /// in the guest, and what it had open is lost there.
    pub fn bluetooth_server_gone(&self, server: u64) {
        let told = self.shared.bluetooth().server_gone(server);
        for body in told {
            send_quietly(&self.shared, &self.commands, body);
        }
    }

    /// The address lookups of the guest's apps from now on, each to one watcher only, which
    /// answers it with [`Session::geocode_result`]. The watch lasts across restarts of the
    /// guest.
    pub fn watch_geocoding(&self) -> crate::queue::Receiver<GeocodeQuery> {
        let (tx, rx) = crate::queue::channel();
        self.shared
            .geocode_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        self.shared.requests_watched.ring();
        rx
    }

    /// Rings `bell` each time a watch of the address lookups or of the shares begins
    /// ([`Session::watch_geocoding`], [`Session::watch_shares`]), for tests that ask once a
    /// watcher has it.
    pub fn ring_when_requests_watched(&self, bell: &crate::queue::Bell) {
        self.shared.requests_watched.add(bell.clone());
    }

    /// Gives the guest what lookup `query_id` found. An answer for a guest that has stopped is
    /// dropped: its app no longer waits.
    pub fn geocode_result(
        &self,
        query_id: u32,
        outcome: &GeocodeOutcome,
    ) -> Result<(), SessionError> {
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::GeocodeResult(geocode::result_to_control(
                query_id, outcome,
            ))),
        }))
    }

    /// What the guest's apps share with the host from now on, each share to one watcher only,
    /// which reads its files, shows the host's share UI and answers with
    /// [`Session::share_result`]. The watch lasts across restarts of the guest.
    pub fn watch_shares(&self) -> crate::queue::Receiver<ShareRequest> {
        let (tx, rx) = crate::queue::channel();
        self.shared
            .share_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        self.shared.requests_watched.ring();
        rx
    }

    /// Tells the guest what became of share `share_id`. A share no watcher was given is left
    /// alone.
    pub fn share_result(&self, share_id: u32, outcome: &ShareOutcome) -> Result<(), SessionError> {
        let open = self
            .shared
            .open_shares
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&share_id);
        if !open {
            eprintln!("share: the outcome of share {share_id} came for no share Android has open");
            return Ok(());
        }
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::ShareResult(outcome.to_control(share_id))),
        }))
    }

    /// Whether the guest wants the host's location, from what it wants now on. The watch
    /// lasts across restarts of the guest, which wants no location while it is stopped.
    pub fn watch_location(&self) -> crate::queue::Receiver<Wanted> {
        self.shared
            .location
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watch()
    }

    /// Gives the guest what the host's location service reported, while the guest wants a
    /// location. What comes after it stopped wanting one is dropped.
    pub fn host_location(&self, event: LocationEvent) {
        let wanted = self
            .shared
            .location
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .wanted();
        if wanted.active {
            send_quietly(&self.shared, &self.commands, event.to_control());
        }
    }

    /// The guest's notifications from now on: each one posted or changed, and each one gone.
    /// The watch lasts across restarts of the guest.
    pub fn watch_notifications(&self) -> crate::queue::Receiver<NotificationEvent> {
        let (tx, rx) = crate::queue::channel();
        let mut watchers = self
            .shared
            .notification_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut offer = self.shared.cellular_offer();
        if *offer == CellularOffer::Waiting {
            let notice = Box::new(crate::cellular::notice());
            let _ = tx.send(NotificationEvent::Posted(notice));
            *offer = CellularOffer::Shown;
        }
        drop(offer);
        watchers.push(tx);
        drop(watchers);
        rx
    }

    /// Lends the guest the computer's modem, which said what the boots of this session carry
    /// ([`crate::cellular::AndroidCellular::bootconfig`]).
    pub fn serve_cellular(&self, cellular: Arc<crate::cellular::AndroidCellular>) {
        use crate::cellular::ForSession;
        // Not the session itself: it keeps the modem.
        let shared = Arc::downgrade(&self.shared);
        let commands = Mutex::new(self.commands.clone());
        cellular.attach(Some(Arc::new(move |what| {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            match what {
                ForSession::ToGuest(told) => {
                    let commands = commands.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    send_quietly(&shared, &commands, told.to_control());
                }
                ForSession::OfferRestart => shared.offer_cellular_restart(),
            }
        })));
        *self
            .shared
            .cellular
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cellular);
    }

    /// Whether the user's Android uses the SIM in the computer, as their setting says.
    pub fn set_cellular(&self, on: bool) {
        if let Some(cellular) = self.shared.cellular() {
            cellular.set_on(on);
        }
    }

    /// Passes what the user did with a notification to the guest. Opening one, or choosing
    /// one of its buttons, wakes a guest in Doze or frozen first. Needs a running guest that has the notification; one the
    /// guest has not shown is ignored.
    pub fn notification_action(&self, action: NotificationAction) -> Result<(), SessionError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.commands
            .send(Command::Notification(action, reply_tx))
            .map_err(|_| SessionError::Gone)?;
        reply_rx.recv().map_err(|_| SessionError::Gone)?
    }

    /// The apps that run in the background and the active media sessions now, and every
    /// change to them from now on. The watch lasts across restarts of the guest.
    pub fn watch_background(&self) -> BackgroundWatch {
        self.shared
            .background
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watch()
    }

    /// The apps that run in the background and the active media sessions now.
    pub fn background_apps(&self) -> (Vec<BackgroundApp>, Vec<MediaSession>) {
        let hub = self
            .shared
            .background
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (hub.apps(), hub.media())
    }

    /// Passes what the user did with an app that runs in the background to the guest.
    /// Opening it wakes a guest in Doze or frozen first; any other command thaws a frozen one
    /// without turning its screen on. Needs a running guest.
    pub fn background_action(&self, request: BackgroundRequest) -> Result<(), SessionError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.commands
            .send(Command::Background(request, reply_tx))
            .map_err(|_| SessionError::Gone)?;
        reply_rx.recv().map_err(|_| SessionError::Gone)?
    }

    /// Which app each output of the guest's sound plays and its volume now, and every list
    /// after it. The watch lasts across restarts of the guest; a guest that stops has none.
    pub fn watch_app_audio(&self) -> AppAudioWatch {
        self.shared
            .app_audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watch()
    }

    /// Which app each output of the guest's sound plays and its volume now.
    pub fn app_audio(&self) -> Vec<AppStream> {
        self.shared
            .app_audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .streams()
    }

    /// Gives the guest the volume the user set for an app on the host. A change for a guest
    /// that is not running is dropped: its apps are gone with it.
    pub fn set_app_volume(&self, change: &VolumeChange) {
        send_quietly(
            &self.shared,
            &self.commands,
            Body::SetAppVolume(change.to_control()),
        );
    }

    /// Freezes the guest now, as when the user chooses it. It stays frozen until a task
    /// window is shown or it is stopped. Needs a running guest.
    pub fn freeze(&self) -> Result<(), SessionError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.commands
            .send(Command::Freeze(reply_tx))
            .map_err(|_| SessionError::Gone)?;
        reply_rx.recv().map_err(|_| SessionError::Gone)?
    }

    /// Sends web links the guest opens to the host (`false`, the default) or lets them open
    /// in apps in the guest (`true`), as the user's setting says. A connected agent is told
    /// at once, and each agent that connects is told when links open in the guest.
    pub fn links_in_android(&self, on: bool) {
        let _ = self.commands.send(Command::LinksInAndroid(on));
    }

    /// The web links the guest opens from now on, while they go to the host. Each is an http
    /// or https link ([`links::web_url`]). The watch lasts across restarts of the guest.
    pub fn watch_links(&self) -> crate::queue::Receiver<String> {
        let (tx, rx) = crate::queue::channel();
        self.shared
            .link_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        rx
    }

    /// Watches a task's accessibility tree, for a host accessibility client. The first watch
    /// of a task asks the guest to read the task's tree, and dropping the last tells it to
    /// stop, so the guest reads nothing nobody watches. A new watch of a task already watched
    /// asks the guest for a full tree again, which every watcher receives. The watch lasts
    /// across restarts of the guest: each agent that connects is asked again.
    pub fn watch_accessibility(&self, task_id: i32) -> AccessibilityWatch {
        self.watch_tree(AccessibilityTarget::Task(task_id))
    }

    /// Watches the accessibility tree of the desktop widget `widget_id`'s window: the nodes
    /// of the widget's own views (its text, buttons and lists), in pixels of its image. The
    /// same rule as for a task holds: the guest reads the widget's nodes only while a watch of
    /// it lasts.
    pub fn watch_widget_accessibility(&self, widget_id: i32) -> AccessibilityWatch {
        self.watch_tree(AccessibilityTarget::Widget(widget_id))
    }

    /// Watches `target`'s tree, as [`Session::watch_accessibility`] says.
    fn watch_tree(&self, target: AccessibilityTarget) -> AccessibilityWatch {
        let (tx, updates) = crate::queue::channel();
        let id = {
            let mut hub = self
                .shared
                .accessibility
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            hub.next_watch += 1;
            let id = hub.next_watch;
            hub.watchers.entry(target).or_default().push((id, tx));
            hub.announced.remove(&target);
            id
        };
        eprintln!("accessibility: a host client watches {target}; asking Android for its tree");
        send_quietly(
            &self.shared,
            &self.commands,
            Body::AccessibilityWatch(target.to_control_watch(true)),
        );
        // Whether a screen reader listens is said per task: a widget's tree is read whole each
        // time, so there is nothing faster to ask for.
        let listen_task = match target {
            AccessibilityTarget::Task(task_id) => Some(task_id),
            AccessibilityTarget::Widget(_) => None,
        };
        // A new watch of a task a screen reader listens for: the agent forgets that with
        // the `on` it was just sent, so it hears it again.
        let listening = listen_task.filter(|task_id| {
            let hub = self
                .shared
                .accessibility
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            hub.is_listening(*task_id)
        });
        if let Some(task_id) = listening {
            send_quietly(
                &self.shared,
                &self.commands,
                Body::AccessibilityListening(control::AccessibilityListening {
                    task_id,
                    listening: true,
                }),
            );
        }
        let shared = Arc::clone(&self.shared);
        let commands = self.commands.clone();
        let listen_shared = Arc::clone(&self.shared);
        let listen_commands = self.commands.clone();
        AccessibilityWatch::new(updates, move || {
            let (last, quiet) = {
                let mut hub = shared
                    .accessibility
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let watchers = hub.watchers.entry(target).or_default();
                watchers.retain(|(watch, _)| *watch != id);
                let last = watchers.is_empty();
                if last {
                    hub.watchers.remove(&target);
                }
                let quiet = listen_task.filter(|task_id| hub.set_listening(*task_id, id, false));
                (last, quiet)
            };
            if last {
                eprintln!(
                    "accessibility: no host client watches {target}; Android stops reading it"
                );
                send_quietly(
                    &shared,
                    &commands,
                    Body::AccessibilityWatch(target.to_control_watch(false)),
                );
            } else if let Some(task_id) = quiet {
                eprintln!(
                    "accessibility: no screen reader listens for task {task_id} any more; \
                     Android keeps its usual waits"
                );
                send_quietly(
                    &shared,
                    &commands,
                    Body::AccessibilityListening(control::AccessibilityListening {
                        task_id,
                        listening: false,
                    }),
                );
            }
        })
        .with_listening(move |listening| {
            let Some(task_id) = listen_task else {
                return;
            };
            let changed = {
                let mut hub = listen_shared
                    .accessibility
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                hub.set_listening(task_id, id, listening)
            };
            if changed {
                eprintln!(
                    "accessibility: a screen reader {} for task {task_id}; Android {}",
                    if listening {
                        "listens"
                    } else {
                        "no longer listens"
                    },
                    if listening {
                        "sends its focus at once"
                    } else {
                        "keeps its usual waits"
                    }
                );
                send_quietly(
                    &listen_shared,
                    &listen_commands,
                    Body::AccessibilityListening(control::AccessibilityListening {
                        task_id,
                        listening,
                    }),
                );
            }
        })
    }

    /// Asks the guest to do `action` on a node of a task. The answer arrives on the task's
    /// watches. Needs a running guest; one that rests wakes for the task first
    /// ([`Session::ready_task`]), as its app does nothing then.
    pub fn accessibility_action(
        &self,
        task_id: i32,
        action: &ActionRequest,
    ) -> Result<(), SessionError> {
        self.ready_task(task_id);
        self.tree_action(AccessibilityTarget::Task(task_id), action)
    }

    /// Asks the guest to do `action` on a node of the desktop widget `widget_id`, as an Invoke
    /// on one of its buttons presses that button in the widget. The answer arrives on the
    /// widget's watches. Needs a running guest.
    pub fn widget_accessibility_action(
        &self,
        widget_id: i32,
        action: &ActionRequest,
    ) -> Result<(), SessionError> {
        self.tree_action(AccessibilityTarget::Widget(widget_id), action)
    }

    fn tree_action(
        &self,
        target: AccessibilityTarget,
        action: &ActionRequest,
    ) -> Result<(), SessionError> {
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::AccessibilityAction(action.to_control_for(target))),
        }))
    }

    /// Sends `file` to the guest's agent, which asks the user which app opens it (or takes
    /// it, to share). Returns once the agent has the whole file and has asked; an error says
    /// why it did not get there. Needs a running guest.
    ///
    /// The file goes in chunks of [`files::CHUNK_BYTES`], never more than
    /// [`files::CHUNKS_IN_FLIGHT`] ahead of what the agent says it has stored.
    pub fn open_file(&self, file: &FileTransfer) -> Result<(), SessionError> {
        file.check().map_err(SessionError::FileRefused)?;
        let transfer_id = self
            .shared
            .last_transfer
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (tx, progress) = mpsc::channel();
        self.shared
            .transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(transfer_id, tx);
        let result = self.send_file(transfer_id, file, &progress);
        self.shared
            .transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&transfer_id);
        result
    }

    fn send_file(
        &self,
        transfer_id: u32,
        file: &FileTransfer,
        progress: &Receiver<control::FileProgress>,
    ) -> Result<(), SessionError> {
        let size = file.content.len() as u64;
        let action = match file.action {
            FileAction::View => control::FileAction::View,
            FileAction::Send => control::FileAction::Send,
        };
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::OpenFile(control::OpenFile {
                transfer_id,
                name: file.name.clone(),
                size,
                action: action as i32,
                package: file.package.clone(),
            })),
        }))?;
        let window = files::CHUNK_BYTES as u64 * files::CHUNKS_IN_FLIGHT;
        let mut sent = 0u64;
        let mut stored = 0u64;
        let mut waited = Duration::ZERO;
        loop {
            while sent < size && sent < stored + window {
                let end = (sent + files::CHUNK_BYTES as u64).min(size);
                self.send(dsa_protocol::encode(&control::Envelope {
                    body: Some(Body::FileChunk(control::FileChunk {
                        transfer_id,
                        offset: sent,
                        data: file.content[sent as usize..end as usize].to_vec(),
                    })),
                }))?;
                sent = end;
            }
            match progress.recv_timeout(PROGRESS_POLL) {
                Ok(report) => {
                    waited = Duration::ZERO;
                    if !report.error.is_empty() {
                        return Err(SessionError::FileRefused(format!(
                            "Android did not take {}: {}",
                            file.name, report.error
                        )));
                    }
                    if report.received > size {
                        return Err(SessionError::FileRefused(format!(
                            "Android says it has {} bytes of {}, which has {size}",
                            report.received, file.name
                        )));
                    }
                    stored = stored.max(report.received);
                    if stored == size && sent == size {
                        return Ok(());
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    let state = self.state();
                    if !matches!(
                        state,
                        SessionState::Active | SessionState::Dozing | SessionState::Frozen
                    ) {
                        return Err(SessionError::NotActive(state));
                    }
                    waited += PROGRESS_POLL;
                    if waited >= PROGRESS_TIMEOUT {
                        return Err(SessionError::FileRefused(format!(
                            "Android has not taken {} after {} s; it may be busy, try again",
                            file.name,
                            PROGRESS_TIMEOUT.as_secs()
                        )));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Err(SessionError::Gone),
            }
        }
    }

    /// Asks the guest to close, resize or rescale a task, or to launch an app. Needs an
    /// active session, except for the words on shown windows and tasks and on the apps that
    /// start below the title bar, which are always taken.
    pub fn request(&self, request: TaskRequest) -> Result<(), SessionError> {
        // The window manager hears that an app was asked to open: Android brings a task the
        // app has forward rather than starting one, and a window of it that never showed
        // (its window program could not start) opens then.
        let launched = match &request {
            TaskRequest::Launch { package_name }
            | TaskRequest::LaunchShortcut { package_name, .. } => Some(package_name.clone()),
            _ => None,
        };
        let body = match request {
            TaskRequest::WindowsShown { shown } => return self.windows_shown(shown),
            TaskRequest::TasksShown { task_ids } => return self.tasks_shown(task_ids),
            TaskRequest::GraphicsWaits { process_ids } => return self.graphics_waits(process_ids),
            TaskRequest::Close { task_id } => Body::CloseTask(control::CloseTask { task_id }),
            TaskRequest::CaptionCompat {
                below_title_bar,
                keep_focus,
                title_bar_contract,
                desktop_caption,
            } => {
                return self.caption_compat(
                    below_title_bar,
                    keep_focus,
                    title_bar_contract,
                    desktop_caption,
                )
            }
            TaskRequest::CaptionGeometry { bands } => return self.caption_geometry(bands),
            TaskRequest::Launch { package_name } => Body::LaunchApp(control::LaunchApp {
                package_name,
                new_window: false,
            }),
            TaskRequest::NewWindow { package_name } => Body::LaunchApp(control::LaunchApp {
                package_name,
                new_window: true,
            }),
            TaskRequest::OpenAppSettings { package_name, page } => {
                return self.open_app_settings_page(Some(&package_name), page)
            }
            TaskRequest::StopApp { package_name } => {
                Body::StopApp(control::StopApp { package_name })
            }
            TaskRequest::LaunchShortcut {
                package_name,
                shortcut_id,
            } => Body::LaunchShortcut(control::LaunchShortcut {
                package_name,
                shortcut_id,
            }),
            TaskRequest::AnswerPinShortcut {
                request_id,
                accepted,
            } => Body::PinShortcutAnswer(control::PinShortcutAnswer {
                request_id,
                accepted,
            }),
            TaskRequest::Resize {
                task_id,
                width,
                height,
                live,
            } => {
                return self.resize(control::ResizeTask {
                    task_id,
                    width,
                    height,
                    live,
                })
            }
            TaskRequest::SetDensity {
                task_id,
                density_dpi,
                forced,
            } => Body::SetTaskDensity(control::SetTaskDensity {
                task_id,
                density_dpi,
                // The task takes the density as Android gives it; the agent is never asked to
                // recreate its activity on top of that.
                recreate: false,
                forced,
            }),
            TaskRequest::SetOverlayDensity {
                overlay_id,
                density_dpi,
            } => Body::SetOverlayDensity(control::SetOverlayDensity {
                overlay_id,
                density_dpi,
            }),
            TaskRequest::SetCaption {
                task_id,
                height,
                start_width,
                end_width,
                app_drawn_height,
            } => Body::SetTaskCaption(control::SetTaskCaption {
                task_id,
                height,
                start_width,
                end_width,
                app_drawn_height,
            }),
            TaskRequest::SetFullScreen { task_id, in_window } => {
                Body::SetTaskFullScreen(control::SetTaskFullScreen { task_id, in_window })
            }
            TaskRequest::SetReturnSize {
                task_id,
                width,
                height,
            } => Body::SetTaskReturnSize(control::SetTaskReturnSize {
                task_id,
                width,
                height,
            }),
            TaskRequest::SetTurnSize {
                task_id,
                width,
                height,
            } => Body::SetTaskTurnSize(control::SetTaskTurnSize {
                task_id,
                width,
                height,
            }),
            TaskRequest::RequestFrame { task_id } => {
                Body::RequestTaskFrame(control::RequestTaskFrame { task_id })
            }
            // Where the host's screen is in its refresh, for the hwcomposer's vsync. It goes at
            // once: how long ago the screen refreshed is true only now.
            TaskRequest::DisplayVsync {
                since_vblank,
                period,
            } => Body::DisplayVsync(control::DisplayVsync {
                since_vblank_ns: i64::try_from(since_vblank.as_nanos()).unwrap_or(i64::MAX),
                period_ns: period.map_or(0, |p| i64::try_from(p.as_nanos()).unwrap_or(0)),
            }),
            // The service takes the answer to a key press; Android has no part in it.
            TaskRequest::AnswerKeys { .. } | TaskRequest::AnswerCapture(_) => return Ok(()),
            // Android follows no window's place, so no window of its says one.
            TaskRequest::WindowPlaced { .. } | TaskRequest::ActiveWindow { .. } => return Ok(()),
        };
        let frame = dsa_protocol::encode(&control::Envelope { body: Some(body) });
        if let Some(package) = &launched {
            let (reply_tx, reply_rx) = mpsc::channel();
            self.commands
                .send(Command::Open(frame, package.clone(), reply_tx))
                .map_err(|_| SessionError::Gone)?;
            reply_rx.recv().map_err(|_| SessionError::Gone)??;
        } else {
            self.send(frame)?;
        }
        if let Some(package_name) = launched {
            self.shared
                .publish_task(TaskEvent::Launched { package_name });
        }
        Ok(())
    }

    /// Sends a step of a task window's resize, and holds the guest's refresh rate down while
    /// any window is resized live ([`crate::guest_refresh::LiveResizes`]).
    ///
    /// A step that starts or ends the live resizes goes through the worker, right behind the
    /// word that changes the rate, so the first live step reaches a guest already at the lower
    /// rate. The caller waits for the worker to send it, so the steps after it, which go out
    /// at once as every other step does, never overtake it.
    fn resize(&self, resize: control::ResizeTask) -> Result<(), SessionError> {
        let changed = self
            .shared
            .live_resizes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .step(resize.task_id, resize.live, Instant::now());
        let frame = dsa_protocol::encode(&control::Envelope {
            body: Some(Body::ResizeTask(resize)),
        });
        if !changed {
            return self.send(frame);
        }
        let _ = self
            .commands
            .send(Command::Refresh(RefreshInput::LiveResize));
        let (reply_tx, reply_rx) = mpsc::channel();
        self.commands
            .send(Command::Send(frame, reply_tx))
            .map_err(|_| SessionError::Gone)?;
        reply_rx.recv().map_err(|_| SessionError::Gone)?
    }

    /// The widgets the agent hosts now, and every change to them from now on. The watch lasts
    /// across restarts of the guest.
    pub fn watch_widgets(&self) -> WidgetWatch {
        let (tx, events) = crate::queue::channel();
        let mut hub = self
            .shared
            .widgets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = hub.snapshot();
        hub.watchers.push(tx);
        WidgetWatch { current, events }
    }

    /// Tells every watch of the widgets that the widgets `ids` the agent hosts are placed anew,
    /// as when the agent describes them again, so each reads their placements again. One the
    /// agent does not host is left out.
    pub fn announce_widgets(&self, ids: &[i32]) {
        let mut hub = self
            .shared
            .widgets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let placed: Vec<Widget> = ids
            .iter()
            .filter_map(|id| {
                hub.widgets.get(id).map(|(provider, _)| Widget {
                    widget_id: *id,
                    provider: provider.clone(),
                    placement: Placement::default(),
                })
            })
            .collect();
        for widget in placed {
            hub.publish(WidgetEvent::Placed(widget));
        }
    }

    /// The widgets the agent hosts now, in ID order.
    pub fn widgets(&self) -> Vec<(i32, WidgetProvider)> {
        self.shared
            .widgets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .widgets
            .iter()
            .map(|(id, (provider, _))| (*id, provider.clone()))
            .collect()
    }

    /// Registers a request about widgets and returns its ID and where its answer arrives.
    fn widget_request(&self) -> (u32, Receiver<WidgetAnswer>) {
        let request_id = self
            .shared
            .last_widget_request
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (tx, rx) = mpsc::channel();
        self.shared
            .widget_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id, tx);
        (request_id, rx)
    }

    fn forget_widget_request(&self, request_id: u32) {
        self.shared
            .widget_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&request_id);
    }

    /// What the guest has installed of `package`, if anything: its version and its signing
    /// certificates, asking the agent and waiting up to `timeout` for its answer. Needs an
    /// active session.
    pub fn package_state(
        &self,
        package: &str,
        timeout: Duration,
    ) -> Result<Option<InstalledPackage>, SessionError> {
        let request_id = self
            .shared
            .last_package_query
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (tx, answer) = mpsc::channel();
        self.shared
            .package_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id, tx);
        let result = self
            .send(dsa_protocol::encode(&control::Envelope {
                body: Some(Body::QueryPackage(control::QueryPackage {
                    request_id,
                    package_name: package.to_string(),
                })),
            }))
            .and_then(|()| {
                answer.recv_timeout(timeout).map_err(|_| {
                    SessionError::NoAnswer(format!(
                        "Android did not say within {} seconds whether {package} is installed",
                        timeout.as_secs()
                    ))
                })
            });
        self.shared
            .package_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&request_id);
        result
    }

    /// Asks the agent whether an app is dragging something out of the window the pointer
    /// left (`out`), and waits up to `timeout` for its answer. When one is, the agent ends the
    /// drag in the guest and offers what it carries; `None` when nothing is being dragged.
    /// Needs an active session.
    pub fn drag_out(
        &self,
        out: DragOut,
        timeout: Duration,
    ) -> Result<Option<DragOffer>, SessionError> {
        let request_id = self.next_drag_request();
        let (tx, answer) = mpsc::channel();
        self.shared
            .drag_offers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id, tx);
        let result = self
            .send(dsa_protocol::encode(&control::Envelope {
                body: Some(Body::DragOut(control::DragOut {
                    request_id,
                    task_id: out.task_id,
                    x: out.x,
                    y: out.y,
                    tool: out.tool,
                    pointer_id: out.pointer_id,
                })),
            }))
            .and_then(|()| {
                answer.recv_timeout(timeout).map_err(|_| {
                    SessionError::NoAnswer(format!(
                        "Android did not say within {} seconds what is being dragged",
                        timeout.as_secs()
                    ))
                })
            });
        // Once the request is gone, an offer that comes late ends its own drag.
        self.shared
            .drag_offers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&request_id);
        let offer = result?;
        if !offer.error.trim().is_empty() {
            if offer.drag_id != 0 {
                let _ = self.end_drag(offer.drag_id, false);
            }
            return Err(SessionError::FileRefused(
                offer.error.chars().take(512).collect(),
            ));
        }
        if offer.items.is_empty() {
            if offer.drag_id != 0 {
                let _ = self.end_drag(offer.drag_id, false);
            }
            return Ok(None);
        }
        Ok(Some(DragOffer {
            drag_id: offer.drag_id,
            items: offer
                .items
                .iter()
                .enumerate()
                .map(|(index, item)| DragItem::from_control(item, index))
                .collect(),
        }))
    }

    /// Reads part of a file of a drag the agent offered, waiting up to `timeout`. Needs an
    /// active session.
    pub fn read_drag(&self, read: DragRead, timeout: Duration) -> Result<DragChunk, SessionError> {
        let length = read.length.clamp(1, drag::READ_BYTES);
        let request_id = self.next_drag_request();
        let (tx, answer) = mpsc::channel();
        self.shared
            .drag_reads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id, tx);
        let result = self
            .send(dsa_protocol::encode(&control::Envelope {
                body: Some(Body::DragRead(control::DragRead {
                    request_id,
                    drag_id: read.drag_id,
                    item: read.item,
                    offset: read.offset,
                    length,
                })),
            }))
            .and_then(|()| {
                answer.recv_timeout(timeout).map_err(|_| {
                    SessionError::NoAnswer(format!(
                        "Android did not send the dragged file within {} seconds",
                        timeout.as_secs()
                    ))
                })
            });
        self.shared
            .drag_reads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&request_id);
        let data = result?;
        if !data.error.trim().is_empty() {
            return Err(SessionError::FileRefused(
                data.error.chars().take(512).collect(),
            ));
        }
        if data.data.len() > length as usize {
            return Err(SessionError::FileRefused(
                "Android sent more of the dragged file than was asked for".into(),
            ));
        }
        Ok(DragChunk {
            data: data.data,
            end: data.end,
        })
    }

    /// Tells the agent drag `drag_id` is over on the host, dropped or not, so it closes what
    /// it read and gives back its access to the drag's content.
    pub fn end_drag(&self, drag_id: u32, dropped: bool) -> Result<(), SessionError> {
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::DragEnd(control::DragEnd { drag_id, dropped })),
        }))
    }

    fn next_drag_request(&self) -> u32 {
        self.shared
            .last_drag_request
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    /// Asks the agent to read the installed apps again, sizes included, and waits up to
    /// `timeout` for the fresh list, which then replaces the one the watchers have. Needs an
    /// active session.
    pub fn refresh_apps(&self, timeout: Duration) -> Result<(), SessionError> {
        let (tx, answer) = mpsc::channel();
        self.shared
            .app_refreshes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::RefreshApps(control::RefreshApps {})),
        }))?;
        answer.recv_timeout(timeout).map_err(|_| {
            SessionError::NoAnswer(format!(
                "Android did not list its apps within {} seconds",
                timeout.as_secs()
            ))
        })
    }

    /// Opens Android's own settings of `package` (its permissions, storage and
    /// notifications) as a task in its own window, or the list of every app when it is
    /// `None`. Needs an active session.
    pub fn open_app_settings(&self, package: Option<&str>) -> Result<(), SessionError> {
        self.open_app_settings_page(package, AppSettingsPage::Details)
    }

    /// Opens one of Android's settings pages of `package` (`page`), or the list of every app
    /// when it is `None`. Needs an active session.
    pub fn open_app_settings_page(
        &self,
        package: Option<&str>,
        page: AppSettingsPage,
    ) -> Result<(), SessionError> {
        let page = match page {
            AppSettingsPage::Details => control::AppSettingsPage::Details,
            AppSettingsPage::AspectRatio => control::AppSettingsPage::AspectRatio,
            AppSettingsPage::OpenByDefault => control::AppSettingsPage::OpenByDefault,
            AppSettingsPage::Notifications => control::AppSettingsPage::Notifications,
        };
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::OpenAppSettings(control::OpenAppSettings {
                package_name: package.unwrap_or_default().to_string(),
                page: page as i32,
            })),
        }))
    }

    /// Uninstalls the user app `package`, waiting up to `timeout` for Android to say how it
    /// went. Needs an active session.
    pub fn uninstall_app(
        &self,
        package: &str,
        timeout: Duration,
    ) -> Result<UninstallOutcome, SessionError> {
        let request_id = self
            .shared
            .last_uninstall
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (tx, answer) = mpsc::channel();
        self.shared
            .uninstalls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id, tx);
        let result = self
            .send(dsa_protocol::encode(&control::Envelope {
                body: Some(Body::UninstallApp(control::UninstallApp {
                    request_id,
                    package_name: package.to_string(),
                })),
            }))
            .and_then(|()| {
                answer.recv_timeout(timeout).map_err(|_| {
                    SessionError::NoAnswer(format!(
                        "Android did not say within {} seconds whether {package} was uninstalled",
                        timeout.as_secs()
                    ))
                })
            });
        self.shared
            .uninstalls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&request_id);
        result
    }

    /// Installs the app `package` again from its APKs in the guest, with its native code for
    /// arm64-v8a (`on`, run through the translator) or for x86_64, and says how it went. The
    /// app keeps its data; when Android cannot keep it, the answer says so and nothing changes,
    /// unless `erase_data` is set. Turning it on needs ARM translation in the running guest.
    /// Waits up to `timeout` for the agent, which copies and checks every APK of the app.
    pub fn set_run_as_arm(
        &self,
        package: &str,
        on: bool,
        erase_data: bool,
        timeout: Duration,
    ) -> Result<RunAsArmOutcome, SessionError> {
        if on {
            let guest = self.arm_translation()?;
            if !native_abi::translates_arm64(&guest.abilist) {
                return Ok(RunAsArmOutcome {
                    package_name: package.to_string(),
                    status: RunAsArmStatus::TranslationOff,
                    message: format!("the guest's ABI list is {:?}", guest.abilist),
                    on: false,
                });
            }
        }
        let abi = if on {
            native_abi::ARM64
        } else {
            native_abi::X86_64
        };
        let request_id = self.shared.next_reinstall();
        let (tx, answer) = mpsc::channel();
        self.shared
            .reinstalls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id, tx);
        eprintln!("apps: installing {package} again for {abi} (erase data: {erase_data})");
        let result = self
            .send(dsa_protocol::encode(&control::Envelope {
                body: Some(Body::ReinstallApp(control::ReinstallApp {
                    request_id,
                    package_name: package.to_string(),
                    abi: abi.to_string(),
                    erase_data,
                })),
            }))
            .and_then(|()| {
                answer.recv_timeout(timeout).map_err(|_| {
                    SessionError::NoAnswer(format!(
                        "Android did not say within {} seconds whether {package} was installed \
                         again",
                        timeout.as_secs()
                    ))
                })
            })
            .map(|result| RunAsArmOutcome::from_control(&result));
        self.shared
            .reinstalls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&request_id);
        if let Ok(outcome) = &result {
            eprintln!("apps: {package}: {outcome}");
        }
        result
    }

    /// The widgets the apps in the guest offer, in label order, asking the agent and waiting
    /// up to `timeout` for its whole answer. Needs an active session.
    pub fn widget_providers(&self, timeout: Duration) -> Result<Vec<WidgetProvider>, SessionError> {
        self.widget_gallery(false, timeout)
            .map(|gallery| gallery.providers)
    }

    /// The widgets the apps in the guest offer, in label order, as [`widget_providers`]
    /// gives them, and with `lazy_previews` without their previews and with each app's icon
    /// once instead, for a gallery that groups them by app and asks for the previews of the
    /// widgets it shows ([`widget_previews`]). Needs an active session.
    ///
    /// [`widget_providers`]: Self::widget_providers
    /// [`widget_previews`]: Self::widget_previews
    pub fn widget_gallery(
        &self,
        lazy_previews: bool,
        timeout: Duration,
    ) -> Result<WidgetGallery, SessionError> {
        let (request_id, answers) = self.widget_request();
        let result = (|| {
            self.send(dsa_protocol::encode(&control::Envelope {
                body: Some(Body::ListWidgetProviders(control::ListWidgetProviders {
                    request_id,
                    lazy_previews,
                })),
            }))?;
            let deadline = Instant::now() + timeout;
            let mut providers: Vec<WidgetProvider> = Vec::new();
            let mut app_icons: Vec<AppIcon> = Vec::new();
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match answers.recv_timeout(left) {
                    Ok(WidgetAnswer::Providers(part, icons, complete)) => {
                        for provider in part {
                            if providers.len() >= widgets::MAX_PROVIDERS {
                                break;
                            }
                            if !providers.iter().any(|p| p.provider == provider.provider) {
                                providers.push(provider);
                            }
                        }
                        for icon in icons {
                            if app_icons.len() >= widgets::MAX_PROVIDERS {
                                break;
                            }
                            if !app_icons
                                .iter()
                                .any(|known| known.package_name == icon.package_name)
                            {
                                app_icons.push(icon);
                            }
                        }
                        if complete {
                            break;
                        }
                    }
                    Ok(WidgetAnswer::Added(_))
                    | Ok(WidgetAnswer::Previews(..))
                    | Ok(WidgetAnswer::Reconfigured(_)) => {}
                    Err(_) => {
                        return Err(SessionError::WidgetRefused(format!(
                            "Android did not list its widgets within {} seconds",
                            timeout.as_secs()
                        )))
                    }
                }
            }
            providers.sort_by(|a, b| {
                a.label
                    .to_lowercase()
                    .cmp(&b.label.to_lowercase())
                    .then_with(|| a.provider.cmp(&b.provider))
            });
            Ok(WidgetGallery {
                providers,
                app_icons,
            })
        })();
        self.forget_widget_request(request_id);
        result
    }

    /// The previews of the widgets `providers` names, as their apps give them best (the
    /// layout an app gives for a preview, drawn by the agent; else its preview image; else its
    /// icon), in the order asked and each once, asking the agent and waiting up to `timeout`
    /// for its whole answer. Only [`widgets::MAX_PREVIEWS_ASKED`] are asked for; a widget not
    /// on offer has no entry. Needs an active session.
    pub fn widget_previews(
        &self,
        providers: &[String],
        timeout: Duration,
    ) -> Result<Vec<WidgetPreview>, SessionError> {
        let asked = widgets::previews_to_ask(providers);
        if asked.is_empty() {
            return Ok(Vec::new());
        }
        let (request_id, answers) = self.widget_request();
        let result = (|| {
            self.send(dsa_protocol::encode(&control::Envelope {
                body: Some(Body::GetWidgetPreviews(control::GetWidgetPreviews {
                    request_id,
                    providers: asked.clone(),
                })),
            }))?;
            let deadline = Instant::now() + timeout;
            let mut drawn: Vec<WidgetPreview> = Vec::new();
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match answers.recv_timeout(left) {
                    Ok(WidgetAnswer::Previews(part, complete)) => {
                        let room = widgets::MAX_PREVIEWS_ASKED.saturating_sub(drawn.len());
                        drawn.extend(part.into_iter().take(room));
                        if complete {
                            break;
                        }
                    }
                    Ok(WidgetAnswer::Providers(..))
                    | Ok(WidgetAnswer::Added(_))
                    | Ok(WidgetAnswer::Reconfigured(_)) => {}
                    Err(_) => {
                        return Err(SessionError::WidgetRefused(format!(
                            "Android did not draw the widgets' previews within {} seconds",
                            timeout.as_secs()
                        )))
                    }
                }
            }
            Ok(widgets::previews_in_asked_order(&asked, drawn))
        })();
        self.forget_widget_request(request_id);
        result
    }

    /// Places a new widget of `provider`, waiting up to `timeout` for the agent, and for the
    /// user when the widget's app asks them to set it up first. Needs an active session.
    pub fn add_widget(&self, provider: &str, timeout: Duration) -> Result<i32, SessionError> {
        if !widgets::valid_provider_name(provider) {
            return Err(SessionError::WidgetRefused(format!(
                "{provider:?} is not a widget's name; `dsa widgets list` shows them"
            )));
        }
        if self.widgets().len() >= widgets::MAX_WIDGETS {
            return Err(SessionError::WidgetRefused(format!(
                "{} widgets are placed already; remove one first",
                widgets::MAX_WIDGETS
            )));
        }
        let (request_id, answers) = self.widget_request();
        let result = (|| {
            self.send(dsa_protocol::encode(&control::Envelope {
                body: Some(Body::AddWidget(control::AddWidget {
                    request_id,
                    provider: provider.to_string(),
                })),
            }))?;
            let deadline = Instant::now() + timeout;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match answers.recv_timeout(left) {
                    Ok(WidgetAnswer::Added(Ok(widget_id))) => return Ok(widget_id),
                    Ok(WidgetAnswer::Added(Err(why))) => {
                        return Err(SessionError::WidgetRefused(why))
                    }
                    Ok(WidgetAnswer::Providers(..))
                    | Ok(WidgetAnswer::Previews(..))
                    | Ok(WidgetAnswer::Reconfigured(_)) => {}
                    Err(_) => {
                        return Err(SessionError::WidgetRefused(format!(
                            "Android did not place the widget within {} seconds",
                            timeout.as_secs()
                        )))
                    }
                }
            }
        })();
        self.forget_widget_request(request_id);
        result
    }

    /// Opens the setup of a placed widget again, as its app's window, and waits up to
    /// `timeout` for the user to finish it (Ok) or leave it (WidgetRefused with the reason).
    /// Only a widget whose app says it can be set up again is asked for; the widget stays
    /// placed either way, and once the user finishes, the agent describes and draws it anew.
    /// A press wakes a guest in Doze first, as the setup is a window the user works in.
    /// Needs an active session.
    pub fn reconfigure_widget(
        &self,
        widget_id: i32,
        timeout: Duration,
    ) -> Result<(), SessionError> {
        let provider = self
            .widgets()
            .into_iter()
            .find(|(id, _)| *id == widget_id)
            .map(|(_, provider)| provider);
        match provider {
            None => {
                return Err(SessionError::WidgetRefused(format!(
                    "there is no widget {widget_id}"
                )))
            }
            Some(provider) if !provider.reconfigurable => {
                return Err(SessionError::WidgetRefused(format!(
                    "the widget {} cannot be set up again; its app offers no settings for it",
                    if provider.label.is_empty() {
                        provider.provider
                    } else {
                        provider.label
                    }
                )))
            }
            Some(_) => {}
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.commands.send(Command::WidgetPressed(reply_tx)).is_ok() {
            let _ = reply_rx.recv();
        }
        let (request_id, answers) = self.widget_request();
        let result = (|| {
            self.send(dsa_protocol::encode(&control::Envelope {
                body: Some(Body::ReconfigureWidget(control::ReconfigureWidget {
                    request_id,
                    widget_id,
                })),
            }))?;
            let deadline = Instant::now() + timeout;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match answers.recv_timeout(left) {
                    Ok(WidgetAnswer::Reconfigured(Ok(()))) => return Ok(()),
                    Ok(WidgetAnswer::Reconfigured(Err(why))) => {
                        return Err(SessionError::WidgetRefused(why))
                    }
                    Ok(WidgetAnswer::Providers(..))
                    | Ok(WidgetAnswer::Previews(..))
                    | Ok(WidgetAnswer::Added(_)) => {}
                    Err(_) => {
                        return Err(SessionError::WidgetRefused(format!(
                            "the widget's settings did not close within {} seconds",
                            timeout.as_secs()
                        )))
                    }
                }
            }
        })();
        self.forget_widget_request(request_id);
        result
    }

    /// Removes a widget: the agent deletes it, and the watchers hear it is gone once it says
    /// so. A widget the guest does not have is removed from the host's list at once. Needs an
    /// active session to reach the guest.
    pub fn remove_widget(&self, widget_id: i32) -> Result<(), SessionError> {
        let result = self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::RemoveWidget(control::RemoveWidget { widget_id })),
        }));
        // The window goes at once; the agent's list confirms it.
        let mut hub = self
            .shared
            .widgets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if hub.widgets.remove(&widget_id).is_some() {
            hub.publish(WidgetEvent::Removed { widget_id });
        }
        result
    }

    /// Tells the agent the size of a widget's window. Needs an active session.
    pub fn resize_widget(&self, widget_id: i32, size: WidgetSize) -> Result<(), SessionError> {
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::ResizeWidget(size.to_control(widget_id))),
        }))
    }

    /// Passes pointer input in a widget's window to the agent. A press wakes a guest in Doze
    /// first. Needs an active session.
    pub fn widget_pointer(&self, pointer: control::WidgetPointer) -> Result<(), SessionError> {
        if pointer.action == control::PointerAction::Down as i32 {
            let (reply_tx, reply_rx) = mpsc::channel();
            if self.commands.send(Command::WidgetPressed(reply_tx)).is_ok() {
                let _ = reply_rx.recv();
            }
        }
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::WidgetPointer(pointer)),
        }))
    }

    /// Passes pointer input in a task's window to the guest. Needs an active session.
    pub fn pointer(&self, event: &PointerEvent) -> Result<(), SessionError> {
        if matches!(
            event.action,
            PointerAction::Down | PointerAction::Up | PointerAction::Scroll
        ) {
            self.shared.publish_power(GuestPower::HostInput);
        }
        if matches!(
            event.action,
            PointerAction::Down | PointerAction::Up | PointerAction::Cancel
        ) {
            self.shared.held_input().saw(event, Instant::now());
        }
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::PointerEvent(event.to_control())),
        }))
    }

    /// Passes a key pressed or released in a task's window to the guest. Needs an active
    /// session.
    pub fn key(&self, event: &KeyEvent) -> Result<(), SessionError> {
        self.shared.publish_power(GuestPower::HostInput);
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::KeyEvent(event.to_control())),
        }))
    }

    /// Hands keys `dsa key` presses (or releases) to the window of their task, through the
    /// watches of the tasks: the window manager passes them to the window, which runs them
    /// through its app's key map and sends the guest what comes of them. False when the guest
    /// has no such task, and the keys went nowhere.
    pub fn window_keys(&self, keys: &WindowKeys) -> bool {
        let told = self
            .shared
            .publish_task_told(TaskEvent::WindowKeys(keys.clone()));
        self.shared
            .held_input()
            .pressed(keys.press_id, keys.down && told, Instant::now());
        told
    }

    /// Passes text composed or committed in a task's window to the guest. Needs an active
    /// session.
    pub fn ime(&self, event: &ImeEvent) -> Result<(), SessionError> {
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(event.to_control()),
        }))
    }

    /// Passes the mouse of a task that holds pointer capture, or the end of the capture, to the
    /// guest. Needs an active session.
    pub fn captured(&self, event: &CaptureInput) -> Result<(), SessionError> {
        if let CaptureInput::Pointer(pointer) = event {
            let before = self
                .captured_buttons
                .swap(pointer.buttons, Ordering::Relaxed);
            if before != pointer.buttons || pointer.scroll_x != 0.0 || pointer.scroll_y != 0.0 {
                self.shared.publish_power(GuestPower::HostInput);
            }
        }
        self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(event.to_control()),
        }))
    }
}

impl Session {
    /// Reads the guest's log: the records the host holds that pass `filter`, then each new one
    /// that does. The first reader asks the guest to read its log, and dropping the last tells
    /// it to stop, so a guest whose log nobody reads pays nothing for it. The watch lasts
    /// across restarts of the guest: each boot is asked again.
    pub fn watch_log(&self, filter: LogFilter) -> LogWatch {
        let (id, history, entries, first) = {
            let mut hub = self.shared.logs.lock().unwrap_or_else(|e| e.into_inner());
            let first = hub.reader_count() == 0;
            let (id, history, entries) = hub.subscribe(filter);
            (id, history, entries, first)
        };
        if first {
            eprintln!("guest log: a reader is attached; asking Android for its log");
        }
        ask_for_log(&self.shared, &self.commands);
        let shared = Arc::clone(&self.shared);
        let commands = self.commands.clone();
        LogWatch::new(history, entries, move || {
            end_log_reader(&shared, &commands, id)
        })
    }

    /// Has `each` called with every new record of the guest's log that passes `filter`, as it
    /// arrives and on the thread it arrives on, until the tap is dropped. Like a watch
    /// ([`Session::watch_log`]) it asks the guest to read its log, and lasts across restarts of
    /// the guest.
    pub fn tap_log(
        &self,
        filter: LogFilter,
        each: impl FnMut(&LogEntry) + Send + 'static,
    ) -> LogTap {
        let id = {
            let mut hub = self.shared.logs.lock().unwrap_or_else(|e| e.into_inner());
            hub.tap(filter, each)
        };
        ask_for_log(&self.shared, &self.commands);
        let shared = Arc::downgrade(&self.shared);
        let commands = self.commands.clone();
        LogTap::new(move || {
            if let Some(shared) = shared.upgrade() {
                end_log_reader(&shared, &commands, id);
            }
        })
    }

    /// Why no log can come from a guest that was stopped for speaking another protocol than
    /// this host: the handshake's account, which names both builds and both schema hashes.
    pub fn log_problem(&self) -> Option<String> {
        if self.state() != SessionState::Stopped {
            return None;
        }
        match self.last_reason() {
            Some(
                reason @ (StopReason::GuestFromOtherRelease(_) | StopReason::HandshakeRejected(_)),
            ) => Some(reason.to_string()),
            _ => None,
        }
    }

    /// The guest's records the host holds now, oldest first.
    pub fn recent_log(&self) -> Vec<LogEntry> {
        let hub = self.shared.logs.lock().unwrap_or_else(|e| e.into_inner());
        hub.ring().iter().cloned().collect()
    }

    /// Asks the guest for everything its log holds now that passes `filter`. The records
    /// arrive on the receiver, then its end. Needs a running guest.
    pub fn dump_log(&self, filter: LogFilter) -> Result<Receiver<LogDumpEvent>, SessionError> {
        let least = filter.least_priority();
        let buffers = filter.buffers;
        let (request_id, events) = self
            .shared
            .logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .begin_dump(filter);
        let sent = self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::LogDump(control::LogDump {
                request_id,
                buffers,
                min_priority: u32::from(least.min(crate::guest_log::FATAL)),
            })),
        }));
        if let Err(error) = sent {
            self.shared
                .logs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .end_dump(request_id);
            return Err(error);
        }
        Ok(events)
    }

    /// Asks the guest for its diagnostics. Its files arrive on the receiver, then the end.
    /// Needs a running guest.
    pub fn collect_diagnostics(&self) -> Result<Receiver<DiagnosticsEvent>, SessionError> {
        let (request_id, events) = self
            .shared
            .logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .begin_diagnostics();
        let sent = self.send(dsa_protocol::encode(&control::Envelope {
            body: Some(Body::CollectDiagnostics(control::CollectDiagnostics {
                request_id,
            })),
        }));
        if let Err(error) = sent {
            self.shared
                .logs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .end_diagnostics(request_id);
            return Err(error);
        }
        Ok(events)
    }

    /// Serves the guest's log port on `listener` for the life of the session: each connection
    /// that proves it knows the running boot's secret may send log records and diagnostics. A
    /// connection that sends anything else, or a record that breaks the rules, is closed; the
    /// control channel and the session go on.
    pub fn serve_log_port(&self, listener: Box<dyn Listener>, build: &str) {
        let shared = Arc::clone(&self.shared);
        let commands = self.commands.clone();
        let hello = dsa_protocol::handshake::local_hello(control::Role::Host, build);
        let spawned = thread::Builder::new()
            .name("dsa-guest-log".into())
            .spawn(move || accept_log_connections(listener, shared, commands, hello));
        if let Err(error) = spawned {
            eprintln!("guest log: the log port cannot be served: {error}");
        }
    }
}

impl Session {
    /// Takes the kernel's process's connection on `listener`, over which it says what the
    /// guest's memory is, and keeps it once it passed the handshake: whoever counts the memory
    /// of `user`'s Android asks over it then ([`crate::memory::KERNELS`]), and it is told which
    /// ports of the apps to open ([`Session::set_localhost_ports`]). The kernel connects
    /// again when it starts again.
    pub fn serve_kernel_memory(&self, mut listener: Box<dyn Listener>, build: &str, user: &str) {
        let shared = Arc::clone(&self.shared);
        let stop = shared.log_port_stop.clone();
        let user = user.to_owned();
        let build = build.to_owned();
        let spawned = thread::Builder::new()
            .name("dsa-kernel-memory".into())
            .spawn(move || {
                let ended = crate::accept_wait::accept_until_stopped(
                    &mut *listener,
                    &stop,
                    |error| eprintln!("kernel memory: the kernel cannot connect: {error}"),
                    |mut connection, hold| match dsa_protocol::kernel_memory::accept(
                        &mut *connection,
                        &build,
                    ) {
                        Ok(()) => {
                            shared.ports_link_is(&*connection);
                            let connection = Box::new(HeldConnection {
                                connection,
                                _hold: hold,
                            });
                            crate::memory::KERNELS.set(&user, connection);
                        }
                        Err(why) => {
                            eprintln!("kernel memory: the kernel's connection was refused: {why}")
                        }
                    },
                );
                if let Err(error) = ended {
                    eprintln!("kernel memory: the kernel can connect no more: {error}");
                }
            });
        if let Err(error) = spawned {
            eprintln!("kernel memory: the kernel's channel cannot be served: {error}");
        }
    }

    /// [`Session::serve_app_audio_player_with_icons`] on a host whose mixer shows no icon of
    /// the service's naming.
    pub fn serve_app_audio_player(&self, listener: Box<dyn Listener>, build: &str) {
        self.serve_app_audio_player_with_icons(listener, build, Arc::new(|_: &str, _: &str| None));
    }

    /// Serves the process that plays the guest's sound as each app, where that is not this
    /// one: a kernel that is a program of this host plays it in its own process, which has no
    /// local API. Over each connection `listener` takes, it hears which app each output plays
    /// and how loud, as the guest says it, with the icon `icon` names for the app's package and
    /// label, and gives the guest the volumes the user sets in the host's mixer
    /// ([`app_audio::serve_player`]). Accepts until the session ends.
    pub fn serve_app_audio_player_with_icons(
        &self,
        mut listener: Box<dyn Listener>,
        build: &str,
        icon: Arc<app_audio::AppIcon>,
    ) {
        let (shared, commands) = (Arc::clone(&self.shared), self.commands.clone());
        let build = build.to_owned();
        let spawned = thread::Builder::new()
            .name("dsa-app-audio-player".into())
            .spawn(move || {
                let stop = shared.log_port_stop.clone();
                let ended = crate::accept_wait::accept_until_stopped(
                    &mut *listener,
                    &stop,
                    |error| eprintln!("app audio: the sound's player cannot connect: {error}"),
                    |connection, hold| {
                        let (shared, commands, build, icon) = (
                            Arc::clone(&shared),
                            commands.clone(),
                            build.clone(),
                            Arc::clone(&icon),
                        );
                        let spawned = thread::Builder::new()
                            .name("dsa-app-audio-player-connection".into())
                            .spawn(move || {
                                let _hold = hold;
                                let watch = shared
                                    .app_audio
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .watch();
                                let set = |change: &VolumeChange| {
                                    send_quietly(
                                        &shared,
                                        &commands,
                                        Body::SetAppVolume(change.to_control()),
                                    )
                                };
                                app_audio::serve_player(
                                    connection,
                                    &build,
                                    watch,
                                    background::valid_package,
                                    &*icon,
                                    &set,
                                    &|line: &str| eprintln!("{line}"),
                                );
                            });
                        if let Err(error) = spawned {
                            eprintln!("app audio: no thread for the sound's player: {error}");
                        }
                    },
                );
                if let Err(error) = ended {
                    eprintln!("app audio: the sound's player can connect no more: {error}");
                }
            });
        if let Err(error) = spawned {
            eprintln!("app audio: the sound's player cannot be served: {error}");
        }
    }
}

/// A connection kept to ask, with the hold its accept loop waits on while it is open.
struct HeldConnection {
    connection: Box<dyn Connection>,
    _hold: crate::accept_wait::Hold,
}

impl Connection for HeldConnection {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        self.connection.send(frame)
    }

    fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
        self.connection.recv(timeout)
    }

    fn close(&mut self) {
        self.connection.close()
    }

    fn closer(&self) -> Result<Closer, TransportError> {
        self.connection.closer()
    }
}

/// How long a program that uses a task of a guest that rested waits for Android to show the task
/// again. An app that hangs shows nothing, and holds its caller no longer than this.
const TASK_READY_WAIT: Duration = Duration::from_secs(5);

/// How long a connection on the log port may take to pass the handshake.
const LOG_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Accepts on the log port until the session's port stop. A listener that fails sleeps until it
/// can accept again ([`crate::accept_wait::accept_until_stopped`]): for the guest, until
/// the guest changes; otherwise until one of its connections ends.
fn accept_log_connections(
    mut listener: Box<dyn Listener>,
    shared: Arc<Shared>,
    commands: Sender<Command>,
    hello: control::Hello,
) {
    // A failure is said once, until a connection comes again.
    let reported = std::cell::Cell::new(false);
    let stop = shared.log_port_stop.clone();
    let ended = crate::accept_wait::accept_until_stopped(
        &mut *listener,
        &stop,
        |error| {
            if !reported.replace(true) {
                eprintln!("guest log: accepting on the log port failed: {error}");
            }
        },
        |connection, hold| {
            reported.set(false);
            serve_log_port_connection(connection, hold, &shared, &commands, &hello);
        },
    );
    if let Err(error) = ended {
        eprintln!(
            "guest log: the log port takes no more connections: none is open whose end could \
             give back what it lacks ({error})"
        );
    }
}

/// Serves one connection of the log port on a thread of its own, counted by `hold` until it
/// ends.
fn serve_log_port_connection(
    mut connection: Box<dyn Connection>,
    hold: crate::accept_wait::Hold,
    shared: &Arc<Shared>,
    commands: &Sender<Command>,
    hello: &control::Hello,
) {
    let secret = shared
        .boot_secret
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(secret) = secret else {
        connection.close();
        return;
    };
    let (shared, commands, hello) = (Arc::clone(shared), commands.clone(), hello.clone());
    let spawned = thread::Builder::new()
        .name("dsa-guest-log-connection".into())
        .spawn(move || {
            // Dropped after the connection, which gives back what it held first.
            let _hold = hold;
            let mut connection = connection;
            let served = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Err(error) = dsa_protocol::handshake::host_accept(
                    connection.as_mut(),
                    &hello,
                    &secret,
                    LOG_HANDSHAKE_TIMEOUT,
                ) {
                    connection.close();
                    eprintln!("guest log: refused a connection on the log port: {error}");
                    return;
                }
                let _stopping = match connection.closer() {
                    Ok(closer) => shared.log_port_stop.close_on_stop(closer),
                    Err(why) => {
                        connection.close();
                        eprintln!("guest log: closed a log connection nothing could end: {why}");
                        return;
                    }
                };
                let ended = serve_log_connection(connection.as_mut(), &mut |message| {
                    deliver_log(&shared, &commands, message)
                });
                if let Err(why) = ended {
                    eprintln!(
                        "guest log: closed the log connection, which sent {why}; the control \
                             channel goes on"
                    );
                }
            }));
            if served.is_err() {
                eprintln!("guest log: a log connection failed; the control channel goes on");
            }
        });
    if let Err(error) = spawned {
        eprintln!("guest log: a log connection cannot be served: {error}");
    }
}

/// Takes the guest's connection for one shell: past the handshake, its first message says which.
fn take_shell(
    mut connection: Box<dyn Connection>,
    hold: crate::accept_wait::Hold,
    shared: &Arc<Shared>,
    commands: Sender<Command>,
    hello: &control::Hello,
) -> Result<(), String> {
    let secret = shared
        .boot_secret
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or("no Android runs")?;
    dsa_protocol::handshake::host_accept(
        connection.as_mut(),
        hello,
        &secret,
        LOG_HANDSHAKE_TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    let first = connection
        .recv(Some(LOG_HANDSHAKE_TIMEOUT))
        .map_err(|error| error.to_string())?;
    let first = dsa_protocol::decode(&first).map_err(|error| error.to_string())?;
    let Some(Body::ShellOpen(open)) = first.body else {
        return Err("it does not say which shell it is for".into());
    };
    let closer = connection.closer().map_err(|error| error.to_string())?;
    let stopping = shared.log_port_stop.close_on_stop(closer);
    let of = Arc::clone(shared);
    let link = crate::terminal::ShellLink::new(open.shell_id, connection)
        .keeping((stopping, hold))
        .telling(move || {
            let state = of.status.lock().unwrap_or_else(|e| e.into_inner()).0;
            if state == SessionState::Frozen {
                let _ = commands.send(Command::Wake);
            }
        });
    shared.shells.opened(open.shell_id, Ok(link));
    Ok(())
}

/// Takes the reader `id` off the guest's log, and tells the guest what it still has to send.
fn end_log_reader(shared: &Shared, commands: &Sender<Command>, id: u64) {
    let read = {
        let mut hub = shared.logs.lock().unwrap_or_else(|e| e.into_inner());
        hub.unsubscribe(id);
        hub.stream().on
    };
    if !read {
        eprintln!("guest log: no reader is attached; Android stops sending its log");
    }
    ask_for_log(shared, commands);
}

/// Tells the guest what its log's readers need of it now. Its daemon reads the log from the
/// moment it connects, which is long before Android has booted, so it is told then too. One that
/// connects later is told as it does.
fn ask_for_log(shared: &Shared, commands: &Sender<Command>) {
    match shared.send_log_stream(0) {
        Some(Ok(())) => {}
        Some(Err(error)) => {
            eprintln!("control channel: a message to the guest did not go out: {error}")
        }
        None => {
            let stream = shared
                .logs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stream();
            send_quietly(shared, commands, Body::LogStream(stream));
        }
    }
}

/// Hands one message from the log port to whoever waits for it.
fn deliver_log(shared: &Shared, commands: &Sender<Command>, message: LogPortMessage) {
    match message {
        LogPortMessage::Records {
            request_id: 0,
            entries,
            error,
            ..
        } => {
            if !error.is_empty() {
                eprintln!("guest log: Android cannot send its log: {error}");
            }
            let changed = {
                let mut hub = shared.logs.lock().unwrap_or_else(|e| e.into_inner());
                hub.publish(entries)
            };
            if changed {
                ask_for_log(shared, commands);
            }
        }
        LogPortMessage::Records {
            request_id,
            entries,
            end,
            error,
        } => {
            let mut hub = shared.logs.lock().unwrap_or_else(|e| e.into_inner());
            if !hub.dump_records(request_id, entries, end, &error) {
                eprintln!(
                    "guest log: dropped records of dump {request_id}, which nobody waits for"
                );
            }
        }
        LogPortMessage::Diagnostics { request_id, event } => {
            let mut hub = shared.logs.lock().unwrap_or_else(|e| e.into_inner());
            if !hub.diagnostics_event(request_id, event) {
                eprintln!(
                    "guest log: dropped diagnostics of request {request_id}, which nobody waits for"
                );
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The adb server lets go of developer mode's port before it closes.
        drop(
            self.adb_watcher
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        );
        drop(
            self.adb_advert
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        );
        self.shared.log_port_stop.stop();
        self.shared.stop_following_host();
        self.shared.stop_asked();
        let _ = self.commands.send(Command::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        // The session is gone: whoever waits for its next change of state, holding it only
        // weakly, wakes to find that out.
        self.shared.state_bells.ring();
    }
}

/// Sends one frame to the guest, by the session's own thread when it cannot go at once.
fn send_frame(
    shared: &Shared,
    commands: &Sender<Command>,
    frame: Vec<u8>,
) -> Result<(), SessionError> {
    if let Some(result) = shared.send_direct(&frame) {
        return result;
    }
    let (reply_tx, reply_rx) = mpsc::channel();
    commands
        .send(Command::Send(frame, reply_tx))
        .map_err(|_| SessionError::Gone)?;
    reply_rx.recv().map_err(|_| SessionError::Gone)?
}

/// Has the guest's adbd accept `key`, and returns once it does.
fn give_adb_key(shared: &Shared, commands: &Sender<Command>, key: String) -> Result<(), String> {
    let _turn = shared
        .adb_key_turn
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (tx, answers) = mpsc::channel();
    let waiting = |who| *shared.adb_key.lock().unwrap_or_else(|e| e.into_inner()) = who;
    waiting(Some(tx));
    let sent = send_frame(
        shared,
        commands,
        dsa_protocol::encode(&control::Envelope {
            body: Some(Body::AdbKey(control::AdbKey {
                public_key: key.clone(),
            })),
        }),
    );
    let deadline = Instant::now() + ADB_KEY_WAIT;
    let answer = sent.map_err(|why| why.to_string()).and_then(|()| loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match answers.recv_timeout(left) {
            // The word on a key nobody waits for any more came late.
            Ok(answer) if answer.public_key != key => {}
            Ok(answer) if answer.error.is_empty() => return Ok(()),
            Ok(answer) => return Err(answer.error),
            Err(_) => return Err("it did not say that the key is in place".into()),
        }
    });
    waiting(None);
    answer
}

/// Whether what is connected in the guest reads its channel in `state`: from the handshake on,
/// so also while Android boots, until the guest is frozen or stops.
fn connected_guest_hears(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Starting
            | SessionState::Stalled
            | SessionState::Active
            | SessionState::Dozing
    )
}

/// Sends `body` to the guest without waiting for it to go out, from any thread: through the
/// connection's second handle when the guest can take it, else through the worker. Every
/// answer to what the guest asked goes this way, so it goes out while Android boots as well:
/// the agent asks its first questions before the boot ends, and nobody would ask them again.
/// A frame for a guest that is not running is dropped; what it said is sent again when the
/// agent connects.
fn send_quietly(shared: &Shared, commands: &Sender<Command>, body: Body) {
    let frame = dsa_protocol::encode(&control::Envelope { body: Some(body) });
    match shared.send_to_connected(&frame) {
        Some(Ok(())) => {}
        Some(Err(error)) => {
            eprintln!("control channel: a message to the guest did not go out: {error}")
        }
        None => {
            // Nobody waits for the answer.
            let (reply, _) = mpsc::channel();
            let _ = commands.send(Command::Send(frame, reply));
        }
    }
}

/// The apps `packages`, which asked the prompt something, as the guest lists them, each `None`
/// that the list leaves out. `asks` builds the prompt's question from the first app.
///
/// An app can ask before the agent's list names it. While the user's storage is locked, the
/// package manager shows the agent only the apps that run that early, so the list it sends as it
/// connects leaves the others out. It reads the list again when it hears the storage is
/// unlocked, and an app that starts once the storage is unlocked can ask before that list
/// reaches the host. So when the list leaves out an app that asks (not adb shell or Android's
/// services, which the prompt names in words), the agent is asked for a fresh list, read while
/// the app runs, and the prompt waits for it, at most
/// [`APP_LIST_WAIT`](crate::root_approval::APP_LIST_WAIT). An app no launcher lists is still
/// named by its package.
fn asking_apps(
    shared: &Shared,
    commands: &Sender<Command>,
    packages: &[&str],
    asks: impl Fn(Option<&AppInfo>) -> crate::root_approval::ApprovalRequest,
) -> Vec<Option<AppInfo>> {
    use crate::root_requester::Requester;
    let listed = || -> Vec<Option<AppInfo>> {
        packages
            .iter()
            .map(|package| shared.installed_app(package))
            .collect()
    };
    let apps = listed();
    if apps.iter().all(Option::is_some) {
        return apps;
    }
    let question = asks(apps.first().and_then(Option::as_ref));
    let by_an_app = matches!(question.requester(), Requester::App | Requester::SharedApps);
    if by_an_app && shared.fresh_app_list(commands, crate::root_approval::APP_LIST_WAIT) {
        listed()
    } else {
        apps
    }
}

/// What the administrator prompt is asked for the su call `request`, with the calling apps'
/// names and icons as the guest lists them ([`asking_apps`]).
///
/// The guest names every app of a shared user ID group, since the uid alone is all the kernel
/// knows of the caller; the prompt shows each of them with its name and icon.
fn su_approval_request(
    shared: &Shared,
    commands: &Sender<Command>,
    request: &control::SuRequest,
) -> crate::root_approval::ApprovalRequest {
    let packages = crate::root_approval::package_group(&request.package);
    let apps = asking_apps(shared, commands, &packages, |app| {
        crate::root_approval::ApprovalRequest::from_su(request, app)
    });
    let mut approval_request = crate::root_approval::ApprovalRequest::from_su(
        request,
        apps.first().and_then(Option::as_ref),
    );
    if packages.len() > 1 {
        let shared_apps = packages
            .iter()
            .zip(apps)
            .map(|(package, app)| {
                app.unwrap_or_else(|| AppInfo {
                    package_name: package.to_string(),
                    ..Default::default()
                })
            })
            .collect();
        approval_request = approval_request.with_shared_apps(shared_apps);
    }
    approval_request.with_language(&shared.prompt_language())
}

/// Hands `item` to the first of `watchers` still listening, and only to it, dropping those
/// that have gone. False when nobody listens.
fn hand_to_first<T: Clone>(watchers: &Mutex<Vec<crate::queue::Sender<T>>>, item: T) -> bool {
    let mut delivered = false;
    watchers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|watcher| {
            if delivered {
                return true;
            }
            let sent = watcher.send(item.clone()).is_ok();
            delivered = sent;
            sent
        });
    delivered
}

/// How often a launcher that cannot tell when the guest ends is asked, in the moment after
/// the control channel was lost, whether the guest ended or was reset.
const POLL: Duration = Duration::from_millis(20);

/// How long a question about ARM translation waits for the guest's control daemon.
const ARM_TRANSLATION_WAIT: Duration = Duration::from_secs(5);

/// How long a question about the Google apps waits for the guest.
const GAPPS_WAIT: Duration = Duration::from_secs(5);

/// How long the agent has to say the Google Services Framework Android ID, which it reads
/// at once.
const DEVICE_ID_WAIT: Duration = Duration::from_secs(2);

/// One of an app's launcher shortcuts, as the agent describes it.
fn shortcut_from_control(shortcut: control::AppShortcut) -> AppShortcut {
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

/// What the guest's control daemon says of the Google apps, as the host keeps it.
fn guest_gapps(state: control::GappsState) -> GuestGapps {
    GuestGapps {
        installed: false,
        left_on_data: state.installed,
        active: state.active,
        sdk: state.sdk,
        abi: state.abi,
        abilist: state.abilist,
        device_id: String::new(),
    }
}

/// What the guest's control daemon says of ARM translation, as the host keeps it.
fn guest_arm_translation(state: control::ArmTranslationState) -> GuestArmTranslation {
    GuestArmTranslation {
        installed: false,
        left_on_data: state.installed,
        active: state.active,
        abilist: state.abilist,
    }
}

/// How often an install looks at the session while it waits for the agent.
const INSTALL_POLL: Duration = Duration::from_millis(500);

/// How long an install waits for the agent to write a chunk. Writing 128 KiB takes
/// milliseconds; this long means the agent is stuck or gone.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an install waits for the guest to install a whole APK: verifying and compiling a
/// large app takes minutes on a slow disk.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How long a cancelled install waits for the agent to say it dropped it.
const CANCEL_WAIT: Duration = Duration::from_secs(5);

/// How often a file transfer looks at the session while it waits for the agent.
const PROGRESS_POLL: Duration = Duration::from_millis(500);

/// How long a file transfer waits for the agent to store a chunk. Storing 128 KiB takes
/// milliseconds; this long means the agent is stuck or gone.
const PROGRESS_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a running session asks the launcher whether the guest has ended by itself, when
/// the launcher does not tell the session of it. The control channel alone is not enough: the
/// host's end of a connection can stay open after the guest is gone.
const EXIT_POLL: Duration = Duration::from_secs(1);

/// How long a session whose control channel was lost while it ran waits for the launcher to
/// see that the guest ended or was reset, so that a crash is reported as one. A kernel panic
/// resets the guest within a moment of closing the channel.
const GONE_WAIT: Duration = Duration::from_secs(2);

/// How often a reported problem's detail is read again, as the counts in it grow.
const DIAGNOSIS_POLL: Duration = Duration::from_secs(10);

/// How often a launcher that cannot tell when the guest ends ([`GuestLauncher::notify_exit`])
/// is asked while the session waits for the agent, so a guest that dies during boot ends the
/// start at once.
const BOOT_EXIT_POLL: Duration = Duration::from_millis(100);

/// The control channel of the running boot, as the session's thread holds it while another
/// thread receives on it.
struct Channel {
    /// Ends the receiving thread's wait.
    closer: Closer,
    /// Lets the receiving thread read the next frame once the session took the last one, so
    /// a guest that sends faster than the session acts waits, as it did on the socket, rather
    /// than filling the host's memory. Dropping it ends the receiving thread too.
    took: Sender<()>,
}

impl Drop for Worker {
    /// The session is gone: its accept thread and its channel's thread end with it.
    fn drop(&mut self) {
        self.listener_closer.close();
        self.close_channel();
    }
}

/// What became of a connection on the control channel during a start.
enum Taken {
    /// It is this boot's daemon, and the session serves it.
    Connected,
    /// It was not this boot's daemon; the session waits on.
    Refused,
    /// The start ended with it.
    Ended,
}

/// Accepts the guest's control daemon on `listener` with no time limit and hands each
/// connection to the session, until the listener is closed or the session is gone. After a
/// failure it waits for the next start before it accepts again, as a start used to try once.
fn accept_guests(mut listener: Box<dyn Listener>, commands: Sender<Command>, retry: Receiver<()>) {
    loop {
        let command = match listener.accept(None) {
            Ok(connection) => Command::GuestConnected(connection),
            Err(TransportError::Timeout) => continue,
            Err(TransportError::Closed) => return,
            Err(error) => Command::ListenerFailed(error.to_string()),
        };
        let failed = matches!(command, Command::ListenerFailed(_));
        if commands.send(command).is_err() {
            return;
        }
        if failed && retry.recv().is_err() {
            return;
        }
    }
}

/// Receives the frames of the control channel of boot `generation` with no time limit and
/// hands each to the session, one at a time, until the channel is lost or the session ends it.
fn read_channel(
    mut connection: Box<dyn Connection>,
    generation: u64,
    commands: Sender<Command>,
    took: Receiver<()>,
) {
    loop {
        match connection.recv(None) {
            Ok(frame) => {
                if commands.send(Command::Frame(generation, frame)).is_err() {
                    return;
                }
                if took.recv().is_err() {
                    return;
                }
            }
            Err(TransportError::Timeout) => {}
            Err(error) => {
                let _ = commands.send(Command::ChannelLost(generation, error.to_string()));
                return;
            }
        }
    }
}

struct Worker {
    /// Where work the session hands to other threads posts its outcome.
    own_commands: Sender<Command>,
    launcher: Box<dyn GuestLauncher>,
    /// Ends the thread that accepts the control channel ([`accept_guests`]).
    listener_closer: Closer,
    /// Lets that thread accept again after its listener failed.
    accept_retry: Sender<()>,
    /// Whether the listener failed since the last start.
    accept_failed: bool,
    handshake: Box<dyn Handshake>,
    config: SessionConfig,
    shared: Arc<Shared>,
    commands: Receiver<Command>,
    /// Commands taken while the session waited for one thing in particular, handled next.
    deferred: VecDeque<Command>,
    /// How long the stop taken up last waited for this thread to take it up.
    stop_waited: Duration,
    #[allow(dead_code)]
    incoming: Arc<Mutex<Option<Sender<Vec<u8>>>>>,
    /// The control channel of the running boot, whose frames a thread of its own receives
    /// ([`read_channel`]).
    channel: Option<Channel>,
    /// Counts the control channels, so what a lost one's thread says last is not taken for
    /// the next one's.
    channel_generation: u64,
    /// Whether the launcher tells the session when the guest ends
    /// ([`GuestLauncher::notify_exit`]); otherwise the session asks every [`EXIT_POLL`].
    exit_notified: bool,
    /// Set when the launcher said the guest may have ended and the session has yet to ask.
    exit_told: bool,
    /// When the deadlines were last looked at: one that falls before it was acted on then.
    ticked_at: Instant,
    /// The running boot's secret, made anew at each start.
    secret: Option<BootSecret>,
    shutting_down: bool,
    /// Where the session is in its life, and what the rules that move it look at: the shown
    /// windows, the guest's screen and deep idle, its boot, its agent, its prerequisite, its
    /// freeze and the host's sleep.
    lifecycle: Lifecycle,
    /// The host's power, as last recorded.
    power: Option<PowerState>,
    /// Set when the power changed while the guest was frozen, so it is told after the thaw.
    power_pending: bool,
    /// What the host is on the internet by, as last recorded: `Some(None)` is a host without a
    /// connection, `None` a guest that has a network of its own.
    connection: Option<Option<HostConnection>>,
    /// Set when it changed while the guest was frozen, so it is told after the thaw.
    connection_pending: bool,
    /// The user's fastest monitor's refresh rate, in hertz, once the platform knows it.
    monitor_hz: Option<u32>,
    /// Whether the host's battery saver is on, from its power or from the platform directly.
    battery_saver: bool,
    /// The display refresh rate the guest was last told.
    refresh_sent: Option<u32>,
    /// Set when the rate changed while the guest was frozen, so it is told after the thaw.
    refresh_pending: bool,
    /// The display size the guest was last asked to grow to, for the log.
    display_asked: Option<(u32, u32)>,
    /// Whether the host is short of memory, as last recorded.
    host_memory_low: bool,
    /// Set when that changed while the guest was frozen, so it is told after the thaw.
    host_memory_pending: bool,
    /// The device ports the host has started listening on, which each control daemon that
    /// connects is told of.
    device_ports: BTreeSet<u32>,
    /// The device ports that started listening while the guest was frozen, told after the thaw.
    device_ports_pending: BTreeSet<u32>,
    /// The host's file view waits for the server of the guest's files, and the guest could not be
    /// told yet.
    file_server_pending: bool,
    /// The tasks whose window is shown, as last recorded, once the window manager has said.
    tasks_shown: Option<Vec<i32>>,
    /// Set when they changed while the guest was frozen, so it is told after the thaw.
    tasks_shown_pending: bool,
    /// The guest's processes the graphics renderer waits for, as last recorded.
    graphics_waits: Vec<u32>,
    /// Set when they changed while the guest was frozen, so it is told after the thaw.
    graphics_waits_pending: bool,
    /// The apps that start below the title bar and those that keep their focus, as last
    /// recorded, once the window manager has said.
    caption_compat: Option<control::CaptionCompat>,
    /// Set when they changed while the guest was frozen, so it is told after the thaw.
    caption_compat_pending: bool,
    /// The title bar band at each density the host's monitors have, as last recorded, once
    /// the window manager has said.
    caption_geometry: Option<control::CaptionGeometry>,
    /// Set when it changed while the guest was frozen, so it is told after the thaw.
    caption_geometry_pending: bool,
    /// The host's system settings, as last recorded.
    system_settings: Option<SystemSettings>,
    /// The host's game controllers that are connected, and the latest state of each.
    gamepads: GamepadTable,
    /// Set when the system settings or a controller changed while the guest was frozen, so
    /// it is given them all after the thaw.
    system_pending: bool,
    /// Set when the launcher or a window manager said so, until the launcher is asked.
    prerequisite_told: bool,
    /// When the session next asks the launcher whether the guest has ended by itself.
    next_exit_check: Instant,
    next_diagnosis: Instant,
    /// Set while a failed start is being stopped to boot the same image once more, without
    /// publishing the stop.
    retry_boot: bool,
    /// Set while a guest that is to start again at once is being stopped
    /// ([`GuestLauncher::starts_again`]).
    start_again: bool,
    /// Whether the last stop was asked for, and is not the end of a guest that failed.
    stop_asked: bool,
    /// Whether the start the user asked for has already had its one retry of a boot whose guest
    /// never ran.
    silent_retried: bool,
    /// The host was told that the guest boots, and not yet that it is ready.
    boots: bool,
    /// Whether web links open in the guest, as the user last said.
    links_in_android: bool,
    /// Keeps a flood of links from reaching the host.
    link_gate: LinkGate,
    /// When the next clock probe goes to the guest, while the input trace is on.
    next_clock_probe: Instant,
    /// Whether the clipboards are shared, as the user last said.
    clipboard_sharing: bool,
    /// The host's latest clipboard text or image while sharing is on, for a guest that gets
    /// ready later.
    host_clipboard: Option<clipboard::Clip>,
    /// The last clip that crossed, either way, since the agent connected. A clip equal to it is
    /// not sent, so what one side was given never comes back to it. An image is held once,
    /// shared with `host_clipboard`.
    clipboard_last: Option<clipboard::Clip>,
    /// The pieces of the image the guest is sending.
    clipboard_image_in: clipboard::ImageAssembler,
    /// The id of the last image sent to the guest.
    clipboard_image_out: u32,
    /// The guest's notifications the watchers were given, by key.
    notifications: HashMap<String, Notification>,
    /// When each of the host's own notices was last shown, by key.
    notice_posted: HashMap<String, Instant>,
    /// How many notifications reach the watchers.
    notification_limit: RateLimit,
    /// Dismissals for a frozen guest, sent once it is thawed.
    dismissals: Vec<String>,
    /// The installs of an app again as ARM that the user asked for from a notification, by
    /// request ID, with the app's package: their outcome is a notification too.
    offered_reinstalls: HashMap<u32, String>,
    /// Who waits for the guest to say its data is on disk before the host sleeps.
    sleep_waiters: Vec<Sender<()>>,
    /// The host's wall clock when it woke or its clock was set, and when that was, while the
    /// guest has yet to be told: it was frozen or its agent was not connected.
    clock_pending: Option<(SystemTime, Instant)>,
    /// The host volume changed while the guest was frozen: Android looks when it thaws.
    disk_pending: bool,
}

impl Worker {
    fn state(&self) -> SessionState {
        self.lifecycle.state()
    }

    /// Carries out what follows from what the lifecycle was told, in order: publishes each
    /// change of state, tells the guest of its screen, and tells the watchers of deep idle.
    fn apply_acts(&mut self) {
        self.apply_acts_with(None);
    }

    /// [`Worker::apply_acts`], publishing a change of state with `reason`.
    fn apply_acts_with(&mut self, mut reason: Option<StopReason>) {
        for act in self.lifecycle.take_acts() {
            match act {
                Act::State(state) => {
                    // Before who waits for the state goes on.
                    if state == SessionState::Active && std::mem::take(&mut self.boots) {
                        self.shared.publish_power(GuestPower::Boots(false));
                    }
                    self.shared.set(state, reason.take())
                }
                Act::Screen(on) => {
                    self.send_body(Body::ScreenState(control::ScreenState { on }));
                    // While the host sleeps, a window that is shown goes on where it was.
                    if !on && !self.lifecycle.shown() && !self.lifecycle.host_asleep() {
                        self.launcher.let_go_of_unused(Quiet::Soon);
                    }
                }
            }
        }
    }

    fn run(mut self) {
        loop {
            match self.state() {
                SessionState::Stopped => {
                    if self.shutting_down {
                        return;
                    }
                    match self.next_command(None) {
                        Ok(Command::Start(reason)) => {
                            self.silent_retried = false;
                            self.start(&reason)
                        }
                        Ok(Command::Stop) => {}
                        Ok(Command::Shutdown) | Err(_) => return,
                        Ok(command) => self.handle_not_running(command),
                    }
                }
                SessionState::Stopping => {
                    // Only reached after a failed stop: the guest may still be running.
                    if self.shutting_down {
                        return;
                    }
                    match self.next_command(None) {
                        Ok(Command::Stop) => self.stop(StopReason::Requested),
                        Ok(Command::Start(_)) => {}
                        // It ended after all: what the failed stop left to do is done now, and
                        // whoever waits for the start or the stop hears how it came out.
                        Ok(Command::GuestExited) => {
                            if let Some(why) = self.launcher.exited() {
                                match self.stop_asked {
                                    true => self.stop(StopReason::Requested),
                                    false => self.stop_guest_gone(Some(why), None),
                                }
                            }
                        }
                        Ok(Command::Shutdown) | Err(_) => return,
                        Ok(command) => self.handle_not_running(command),
                    }
                }
                // start() returns in these only once the guest's daemon has connected.
                SessionState::Starting
                | SessionState::Stalled
                | SessionState::Active
                | SessionState::Dozing
                | SessionState::Frozen => self.serve(),
            }
        }
    }

    /// The next command, from those set aside first, waiting until `deadline` (with no
    /// limit when `None`).
    fn next_command(&mut self, deadline: Option<Instant>) -> Result<Command, RecvTimeoutError> {
        if let Some(command) = self.deferred.pop_front() {
            return Ok(command);
        }
        let command = match deadline {
            None => self
                .commands
                .recv()
                .map_err(|_| RecvTimeoutError::Disconnected),
            Some(deadline) => self
                .commands
                .recv_timeout(deadline.saturating_duration_since(Instant::now())),
        };
        if matches!(command, Ok(Command::Stop | Command::Shutdown)) {
            self.stop_waited = self.shared.stop_taken_up();
        }
        command
    }

    /// Handles a request that only a running guest answers, or that is kept for the next one,
    /// while none runs or the running one stops. Starting, stopping and ending the session are
    /// the caller's.
    fn handle_not_running(&mut self, command: Command) {
        match command {
            Command::Send(_, reply)
            | Command::Open(_, _, reply)
            | Command::Freeze(reply)
            | Command::Notification(_, reply)
            | Command::Background(_, reply) => {
                let _ = reply.send(Err(SessionError::NotActive(self.state())));
            }
            Command::WindowsShown(shown) => self.set_shown(shown),
            Command::Power(state) => self.set_power(state),
            Command::Connection(connection) => self.set_connection(connection),
            Command::Refresh(input) => self.refresh_input(input),
            Command::HostMemoryLow(low) => self.set_host_memory_low(low),
            // Of a guest that stopped since.
            Command::HostVolumeChanged => {}
            Command::DevicePortListening(port) => self.device_port_listening(port),
            Command::TasksShown(task_ids) => self.set_tasks_shown(task_ids),
            Command::GraphicsWaits(process_ids) => self.set_graphics_waits(process_ids),
            Command::CaptionCompat(packages) => self.set_caption_compat(packages),
            Command::CaptionGeometry(geometry) => self.set_caption_geometry(geometry),
            Command::System(input) => self.system_input(input),
            Command::FreezeAfter(after) => self.config.freeze_after = after,
            Command::LinksInAndroid(on) => self.set_links_in_android(on),
            Command::HostClipboard(text) => self.host_clipboard(text),
            Command::ShareClipboard(on) => self.share_clipboard(on),
            Command::WidgetPressed(reply) | Command::HostSleep(reply) => {
                let _ = reply.send(());
            }
            Command::TaskUsed(reply) => {
                let _ = reply.send(false);
            }
            // A stopped guest's clock is set when it next boots.
            Command::HostWoke(_) => self.lifecycle.forget_sleep(),
            Command::HostClockSet(_) => {}
            command => self.not_running(command),
        }
    }

    /// Handles what only a running guest gives, while none runs or the start has not reached
    /// it: a connection now is not this boot's daemon, a lost channel or a frame is from a
    /// guest already stopped, and a guest that ended is already stopped.
    fn not_running(&mut self, command: Command) {
        match command {
            Command::GuestConnected(mut connection) => {
                connection.close();
                eprintln!("control channel: refused a connection: no boot of Android waits for it");
            }
            Command::ListenerFailed(why) => {
                eprintln!("control channel: the listener failed ({why}); it tries again at the next start");
                self.accept_failed = true;
            }
            // A start that goes on looks at it once its guest is there, and the next one as it begins.
            Command::PrerequisiteChanged => self.prerequisite_told = true,
            Command::WindowManager => self.window_manager_changed(),
            _ => {}
        }
    }

    /// A window manager of the user began or stopped watching the tasks. The
    /// launcher may keep one running, so the guest's prerequisite is looked at again.
    fn window_manager_changed(&mut self) {
        self.prerequisite_told = true;
    }

    /// The notice the launcher gives when what the guest needs may have changed
    /// ([`GuestLauncher::notify_prerequisite`]).
    fn prerequisite_notice(&self) -> PrerequisiteChange {
        let commands = Mutex::new(self.own_commands.clone());
        PrerequisiteChange::new(move || {
            let _ = commands
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .send(Command::PrerequisiteChanged);
        })
    }

    /// The notice the launcher gives when the guest ends ([`GuestLauncher::notify_exit`]).
    fn exit_notice(&self) -> GuestExit {
        let commands = Mutex::new(self.own_commands.clone());
        GuestExit::new(move || {
            let _ = commands
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .send(Command::GuestExited);
        })
    }

    /// Sends a frame of the running guest's control channel from the session's thread.
    fn send_on_channel(&mut self, frame: &[u8]) -> Option<Result<(), TransportError>> {
        let mut sender = self.shared.sender.lock().unwrap_or_else(|e| e.into_inner());
        sender.as_mut().map(|sender| sender.send(frame))
    }

    /// Ends the running guest's control channel and the thread that receives on it.
    fn close_channel(&mut self) {
        // Closed first: a thread that waits for the guest to take what it sends has the sender
        // until then.
        if let Some(channel) = self.channel.take() {
            channel.closer.close();
        }
        self.shared.set_channel_closer(None);
        self.shared.set_sender(None);
    }

    /// Handles a request that arrives while the guest is up. Returns false once the session
    /// has left the running states.
    fn handle_running(&mut self, command: Command) -> bool {
        match command {
            Command::Start(_) => true,
            Command::Stop => {
                self.stop(StopReason::Requested);
                false
            }
            Command::Shutdown => {
                self.shutting_down = true;
                self.stop(StopReason::Requested);
                false
            }
            Command::Open(frame, package, reply) => {
                // The app opens on a screen that is on: the guest leaves Doze (or thaws) before
                // the launch, which it reads after the screen's word on the same channel. The
                // screen stays on for the doze delay while the app's window comes.
                if matches!(
                    self.state(),
                    SessionState::Active | SessionState::Dozing | SessionState::Frozen
                ) {
                    self.lifecycle.touched(Instant::now());
                    self.wake();
                }
                let state = self.state();
                let result = match state {
                    SessionState::Active | SessionState::Dozing => {
                        match self.send_on_channel(&frame) {
                            Some(sent) => sent.map_err(SessionError::Transport),
                            None => Err(SessionError::NotActive(state)),
                        }
                    }
                    _ => Err(SessionError::NotActive(state)),
                };
                if result.is_ok() {
                    self.launcher.app_opens(&package);
                }
                let _ = reply.send(result);
                self.running()
            }
            Command::Send(frame, reply) => {
                // Something for a frozen guest, such as input in a window it still shows,
                // thaws it first.
                if self.state() == SessionState::Frozen {
                    self.wake();
                }
                let state = self.state();
                let result = match self.shared.send_direct(&frame) {
                    Some(result) => result,
                    None => match state {
                        SessionState::Active | SessionState::Dozing => {
                            match self.send_on_channel(&frame) {
                                Some(sent) => sent.map_err(SessionError::Transport),
                                None => Err(SessionError::NotActive(state)),
                            }
                        }
                        _ => Err(SessionError::NotActive(state)),
                    },
                };
                let _ = reply.send(result);
                self.running()
            }
            Command::WindowsShown(shown) => {
                self.set_shown(shown);
                self.running()
            }
            Command::FreezeAfter(after) => {
                self.config.freeze_after = after;
                true
            }
            Command::Power(state) => {
                self.set_power(state);
                true
            }
            Command::Connection(connection) => {
                self.set_connection(connection);
                true
            }
            Command::Refresh(input) => {
                self.refresh_input(input);
                true
            }
            Command::HostMemoryLow(low) => {
                self.set_host_memory_low(low);
                true
            }
            Command::HostVolumeChanged => {
                self.host_volume_changed();
                true
            }
            Command::DevicePortListening(port) => {
                self.device_port_listening(port);
                true
            }
            Command::TasksShown(task_ids) => {
                self.set_tasks_shown(task_ids);
                true
            }
            Command::GraphicsWaits(process_ids) => {
                self.set_graphics_waits(process_ids);
                true
            }
            Command::CaptionCompat(packages) => {
                self.set_caption_compat(packages);
                true
            }
            Command::CaptionGeometry(geometry) => {
                self.set_caption_geometry(geometry);
                true
            }
            Command::System(input) => {
                self.system_input(input);
                true
            }
            Command::LinksInAndroid(on) => {
                self.set_links_in_android(on);
                true
            }
            Command::Wake => {
                if self.state() == SessionState::Frozen {
                    self.wake();
                }
                self.running()
            }
            Command::Freeze(reply) => {
                let _ = reply.send(self.freeze_now());
                true
            }
            Command::HostClipboard(text) => {
                self.host_clipboard(text);
                true
            }
            Command::ShareClipboard(on) => {
                self.share_clipboard(on);
                true
            }
            Command::Notification(action, reply) => {
                let _ = reply.send(self.act_on_notification(action));
                self.running()
            }
            Command::Background(request, reply) => {
                let _ = reply.send(self.act_on_background(request));
                self.running()
            }
            Command::WidgetPressed(reply) => {
                if matches!(self.state(), SessionState::Dozing | SessionState::Frozen) {
                    // The press may open an app, which opens on a screen that is on; the
                    // screen's word reaches the agent before the press does.
                    self.lifecycle.touched(Instant::now());
                    self.wake();
                }
                let _ = reply.send(());
                self.running()
            }
            Command::TaskUsed(reply) => {
                let up = matches!(
                    self.state(),
                    SessionState::Active | SessionState::Dozing | SessionState::Frozen
                );
                // With a window shown the screen is on and stays on.
                let used = up && !self.lifecycle.shown();
                let rested =
                    used && (self.state() != SessionState::Active || !self.lifecycle.screen_on());
                if used {
                    self.lifecycle.touched(Instant::now());
                }
                if rested {
                    self.wake();
                }
                let _ = reply.send(rested && self.running());
                self.running()
            }
            Command::HostSleep(reply) => {
                self.host_sleeping(reply);
                true
            }
            Command::HostWoke(wall_clock) => {
                self.host_woke(wall_clock);
                self.running()
            }
            Command::HostClockSet(wall_clock) => {
                self.host_clock_set(wall_clock);
                true
            }
            Command::Frame(generation, frame) => {
                if generation != self.channel_generation {
                    return true;
                }
                match dsa_protocol::decode(&frame) {
                    Ok(envelope) => self.received(envelope.body),
                    Err(error) => {
                        eprintln!("control channel: dropping malformed frame: {error}");
                    }
                }
                if let Some(channel) = &self.channel {
                    let _ = channel.took.send(());
                }
                self.running()
            }
            Command::ChannelLost(generation, error) => {
                if generation != self.channel_generation || self.channel.is_none() {
                    return true;
                }
                self.channel_lost(error);
                false
            }
            Command::PrerequisiteChanged => {
                // Asked at the next look at the boot, which a frozen guest waits for.
                self.prerequisite_told = true;
                true
            }
            Command::WindowManager => {
                self.window_manager_changed();
                true
            }
            Command::GuestExited => {
                // Asked at the next look at the boot, which a frozen guest waits for.
                self.exit_told = true;
                true
            }
            Command::GuestConnected(mut connection) => {
                connection.close();
                eprintln!(
                    "control channel: refused a connection: the guest's daemon is already \
                     connected"
                );
                true
            }
            Command::ListenerFailed(why) => {
                self.not_running(Command::ListenerFailed(why));
                true
            }
            Command::Recheck => true,
        }
    }

    /// The host is about to sleep. A guest that can hear turns its screen off and is asked to
    /// put its data on disk; `reply` is told when it has. A frozen guest runs nothing that could
    /// write, so `reply` is told at once.
    fn host_sleeping(&mut self, reply: Sender<()>) {
        let hears = self.lifecycle.host_sleeping(Instant::now());
        self.apply_acts();
        if !hears {
            let _ = reply.send(());
            return;
        }
        eprintln!("lifecycle: the host is going to sleep; asking the guest to write its data");
        self.send_body(Body::HostSleep(control::HostSleep {
            asleep: true,
            host_unix_time_ms: 0,
        }));
        self.sleep_waiters.push(reply);
    }

    /// The guest's daemon says its data is on disk.
    fn guest_sleep_ready(&mut self) {
        for waiter in self.sleep_waiters.drain(..) {
            let _ = waiter.send(());
        }
    }

    /// The host woke. Time asleep does not count against the guest, its clock is set, and its
    /// screen comes back on if it was on before.
    fn host_woke(&mut self, wall_clock: SystemTime) {
        // Whoever still waits for the guest is let go.
        self.sleep_waiters.clear();
        let now = Instant::now();
        self.clock_pending = Some((wall_clock, now));
        let Some(slept) = self.lifecycle.host_woke(now) else {
            self.send_clock();
            return;
        };
        eprintln!(
            "lifecycle: the host woke after {:.1} s; setting the guest's clock",
            slept.slept.as_secs_f64()
        );
        self.send_clock();
        if slept.wake {
            self.wake();
        }
    }

    /// The host's clock was set while it was awake. The guest's clock is set to it through the
    /// same path as on waking, but nothing of a wake happens: the lifecycle, the screen and the
    /// state stay as they are. A clock still waiting for the guest to hear is replaced, as the
    /// latest one is the host's.
    fn host_clock_set(&mut self, wall_clock: SystemTime) {
        self.clock_pending = Some((wall_clock, Instant::now()));
        self.send_clock();
    }

    /// Sends the host's wall clock as last told (on waking, or when it was set), moved on by the
    /// time since, to a guest whose agent can set it. A frozen guest or one without its agent
    /// is told later.
    fn send_clock(&mut self) {
        let Some((wall_clock, at)) = self.clock_pending else {
            return;
        };
        let can_hear = self.lifecycle.agent_connected()
            && matches!(
                self.state(),
                SessionState::Starting
                    | SessionState::Stalled
                    | SessionState::Active
                    | SessionState::Dozing
            );
        if !can_hear {
            return;
        }
        self.clock_pending = None;
        let now = wall_clock + at.elapsed();
        let host_unix_time_ms = now
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_millis() as u64)
            .unwrap_or(0);
        self.send_body(Body::HostSleep(control::HostSleep {
            asleep: false,
            host_unix_time_ms,
        }));
    }

    fn prints(&self) -> std::sync::MutexGuard<'_, print::Assembler> {
        let prints = &self.shared.prints;
        prints.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Acts on what the print assembler made of a message from the guest.
    fn print_step(&mut self, step: print::Step) {
        match step {
            print::Step::Wait => {}
            print::Step::Open(request) => {
                let job_id = request.job_id;
                eprintln!("print: an app started printing; opening the host's print dialog");
                if !self.shared.hand_print_job(request) {
                    self.fail_print_job(
                        job_id,
                        "no desktop session is open to show the print dialog in",
                    );
                }
            }
            print::Step::Document(document) => {
                let job_id = document.job_id;
                let bytes = document.pdf.size();
                let place = if matches!(document.pdf, print::PrintPdf::InRegion { .. }) {
                    "in the memory it shares with the host"
                } else {
                    "in pieces"
                };
                eprintln!(
                    "print: the app wrote a document of {bytes} bytes for the dialog, {place}"
                );
                if !self.shared.tell_print_owner(PrintEvent::Document(document)) {
                    self.fail_print_job(job_id, "the desktop session that printed it went away");
                }
            }
            print::Step::LayoutFailed {
                job_id,
                layout_id,
                why,
            } => {
                eprintln!("print: the app could not lay out job {job_id}: {why}");
                let event = PrintEvent::LayoutFailed {
                    job_id,
                    layout_id,
                    why,
                };
                if !self.shared.tell_print_owner(event) {
                    self.fail_print_job(job_id, "the desktop session that printed it went away");
                }
            }
            print::Step::Fail {
                guest_id,
                job_id,
                why,
            } => {
                eprintln!("print: print job {guest_id} from the guest fails: {why}");
                if let Some(job_id) = job_id {
                    self.shared.withdraw_print_job(job_id);
                }
                let outcome = PrintOutcome::Failed(why);
                self.send_body(Body::PrintJobResult(outcome.to_control(guest_id)));
            }
            print::Step::Withdraw { job_id } => self.shared.withdraw_print_job(job_id),
        }
    }

    /// Ends the open print job `job_id` as failed, for `why`, in the guest and on the host.
    fn fail_print_job(&mut self, job_id: u32, why: &str) {
        self.shared.withdraw_print_job(job_id);
        let guest_id = self.prints().answered(job_id);
        if let Some(guest_id) = guest_id {
            let outcome = PrintOutcome::Failed(why.into());
            self.send_body(Body::PrintJobResult(outcome.to_control(guest_id)));
        }
    }

    /// Hands an app's address lookup to a watcher in the user's session, or answers it at
    /// once when it cannot be looked up.
    fn geocode_request(&mut self, request: control::GeocodeRequest) {
        let request_id = request.request_id;
        let refused = match GeocodeQuery::from_control(&request) {
            Err(error) => Some(error),
            Ok(query) => (!self.shared.hand_geocode_query(query)).then(|| {
                GeocodeError::new(
                    GeocodeErrorKind::Refused,
                    "no desktop session is open to look the address up in",
                )
            }),
        };
        if let Some(error) = refused {
            let outcome: GeocodeOutcome = Err(error);
            self.send_body(Body::GeocodeResult(geocode::result_to_control(
                request_id, &outcome,
            )));
        }
    }

    /// Hands what an app shared to a watcher in the user's session. A share that cannot be
    /// shown fails at once, and the guest gives back its access to the files.
    fn share_to_host(&mut self, share: control::ShareToHost) {
        let share_id = share.share_id;
        let failed = match ShareRequest::from_control(&share) {
            Err(why) => Some(why),
            Ok(request) => {
                eprintln!(
                    "share: an app shares {} item(s) with the host",
                    request.items.len()
                );
                (!self.shared.hand_share(request))
                    .then(|| "no desktop session is open to show the share window in".to_string())
            }
        };
        if let Some(why) = failed {
            eprintln!("share: refused share {share_id} from the guest: {why}");
            self.send_body(Body::ShareResult(
                ShareOutcome::Failed(why).to_control(share_id),
            ));
            if share_id != 0 {
                self.send_body(Body::DragEnd(control::DragEnd {
                    drag_id: share_id,
                    dropped: false,
                }));
            }
        }
    }

    /// Ends every print job of the agent that was connected: the ones on their way are
    /// dropped, and the ones a watcher has are withdrawn.
    fn end_print_jobs(&mut self) {
        let gone = self.prints().clear();
        for job_id in gone {
            self.shared.withdraw_print_job(job_id);
        }
    }

    /// Shows one of the host's own notifications, replacing the one with its key.
    ///
    /// A notice about the same app within `SessionConfig::notice_burst` of the last one is the
    /// same news told again (an app that fails at each start), and is not shown twice. A notice the watchers
    /// still hold from before is withdrawn first: Windows updates the toast of a tag it has
    /// without popping it up, so a notice the user left in the notification centre would
    /// otherwise never be seen again.
    fn post_notice(&mut self, notification: Notification) {
        let now = Instant::now();
        if let Some(last) = self.notice_posted.get(&notification.key) {
            if now.duration_since(*last) < self.config.notice_burst {
                eprintln!(
                    "notices: {} was told a moment ago; not shown again",
                    notification.key
                );
                return;
            }
        }
        self.notice_posted.insert(notification.key.clone(), now);
        if self.notifications.contains_key(&notification.key) {
            let key = notification.key.clone();
            self.remove_notice(&key);
        }
        eprintln!("notices: showing {}", notification.key);
        self.deliver_notification(notification);
    }

    /// Removes one of the host's own notifications, if it is shown.
    fn remove_notice(&mut self, key: &str) {
        if self.notifications.remove(key).is_some() {
            self.shared
                .publish_notification(NotificationEvent::Removed {
                    key: key.to_string(),
                });
        }
    }

    /// The agent says an app ended because it could not load a native library. When the app's
    /// APKs on the device hold its ARM code, it does not run as ARM yet, and the guest
    /// translates ARM code, the user is offered to install it again as ARM.
    fn native_library_crash(&mut self, crash: control::NativeLibraryCrash) {
        let package = crash.package_name;
        if !apk::valid_package_name(&package) {
            eprintln!("apps: dropped a crash record that names no package");
            return;
        }
        let detail: String = crash.detail.chars().take(512).collect();
        eprintln!("apps: {package} ended because a native library did not load: {detail}");
        let Some(app) = self.shared.installed_app(&package) else {
            eprintln!("apps: {package} is not among the installed apps; nothing is offered");
            return;
        };
        let switch = native_abi::run_as_arm(
            app.system_app,
            &app.primary_abi,
            &app.native_libraries,
            crash.arm64_supported,
        );
        if switch.available() && !switch.on {
            self.post_notice(native_abi::Notice::Offer.notification(&app));
            return;
        }
        if switch.on {
            eprintln!("apps: {package} runs as ARM already; nothing is offered");
        } else if let Some(why) = switch.unavailable {
            eprintln!(
                "apps: {package} cannot run as ARM ({}); nothing is offered",
                why.code()
            );
        }
        // A build made to run as 32-bit code, which the 64-bit-only guest does not run: the
        // user is told to install its 64-bit build.
        if native_abi::needs_64_bit_build(&app.native_libraries, switch, &detail) {
            eprintln!("apps: {package} holds 32-bit code, which Android here does not run");
            self.post_notice(native_abi::Notice::Needs64Bit.notification(&app));
        }
    }

    /// What the user did with one of the host's notifications about running an app as ARM.
    /// A click on the offer installs the app again as ARM, keeping its data; a click on the
    /// news that it worked opens the app. Any other click, and any dismissal, removes it.
    fn act_on_notice(
        &mut self,
        notice: native_abi::Notice,
        package: String,
        action: &NotificationAction,
    ) -> Result<(), SessionError> {
        let key = action.key().to_string();
        self.remove_notice(&key);
        if !matches!(action, NotificationAction::Open { .. }) {
            return Ok(());
        }
        match notice {
            native_abi::Notice::Offer => {
                self.wake();
                if !self.running() {
                    return Err(SessionError::NotActive(self.state()));
                }
                let request_id = self.shared.next_reinstall();
                self.offered_reinstalls.insert(request_id, package.clone());
                eprintln!("apps: installing {package} again as ARM, as the user asked");
                self.send_body(Body::ReinstallApp(control::ReinstallApp {
                    request_id,
                    package_name: package,
                    abi: native_abi::ARM64.to_string(),
                    erase_data: false,
                }));
            }
            native_abi::Notice::Done => {
                self.lifecycle.touched(Instant::now());
                self.wake();
                if !self.running() {
                    return Err(SessionError::NotActive(self.state()));
                }
                self.send_body(Body::LaunchApp(control::LaunchApp {
                    package_name: package.clone(),
                    new_window: false,
                }));
                self.launcher.app_opens(&package);
            }
            native_abi::Notice::NeedsErase
            | native_abi::Notice::Failed
            | native_abi::Notice::Needs64Bit => {}
        }
        Ok(())
    }

    /// The agent says how installing an app again went: to whoever waits for it, or, when the
    /// user asked for it from a notification, as a notification.
    fn guest_reinstall_result(&mut self, result: control::ReinstallResult) {
        let waiting = self
            .shared
            .reinstalls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&result.request_id);
        if let Some(waiting) = waiting {
            let _ = waiting.send(result);
            return;
        }
        let Some(package) = self.offered_reinstalls.remove(&result.request_id) else {
            eprintln!(
                "apps: dropped the agent's answer to reinstall request {}, which nobody waits for",
                result.request_id
            );
            return;
        };
        let outcome = RunAsArmOutcome::from_control(&result);
        eprintln!("apps: {package}: {outcome}");
        let app = self
            .shared
            .installed_app(&package)
            .unwrap_or_else(|| AppInfo {
                package_name: package.clone(),
                label: package.clone(),
                ..Default::default()
            });
        self.post_notice(native_abi::Notice::of_outcome(&outcome).notification(&app));
    }

    /// Decides an app's su call on a thread of its own, since the host's administrator may
    /// take up to a minute to answer (five while a screen reader runs), and sends the decision
    /// back to the guest's su relay. A
    /// host that cannot ask an administrator refuses at once, so su does not wait for nothing.
    /// Answers the guest's verifier about one install by the computer's install policy. A
    /// refused install is written to the log with the app, its signers, who installed it and
    /// the mode, and the user's desktop shows a notification with the app's name.
    fn install_check(&mut self, check: control::InstallCheck) {
        use crate::install_policy::{decide, log_line, InstallRequest, InstallerFacts, Verdict};
        let (policy, locks) = self
            .shared
            .install_policy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let label = if check.label.trim().is_empty() {
            self.shared
                .installed_app(&check.package_name)
                .map(|app| app.label)
                .unwrap_or_default()
        } else {
            check.label.clone()
        };
        let request = InstallRequest {
            package: check.package_name.clone(),
            label,
            signers: check.signers.clone(),
            installer: InstallerFacts {
                package: check.installer_package.clone(),
                system: check.installer_system,
                signers: check.installer_signers.clone(),
            },
        };
        let verdict = decide(&policy, locks, &request);
        eprintln!("{}", log_line(&policy, &request, &verdict));
        let reason = match &verdict {
            Verdict::Allowed => String::new(),
            Verdict::Refused(why) => why.clone(),
        };
        self.send_body(Body::InstallVerdict(control::InstallVerdict {
            request_id: check.request_id,
            allowed: verdict.allowed(),
            reason,
        }));
        if !verdict.allowed() {
            let language =
                crate::ui_language::UiLanguage::from_tag_or_english(&self.shared.prompt_language());
            let words = crate::install_policy::ui_text::words(language);
            self.shared
                .publish_notification(NotificationEvent::posted(Notification {
                    key: format!(
                        "dsa:install-policy:{}:{}",
                        check.package_name, check.request_id
                    ),
                    package_name: check.package_name.clone(),
                    app_label: "Desktop Subsystem for Android".to_string(),
                    title: words.blocked.to_string(),
                    text: request.name().to_string(),
                    importance: 3,
                    clearable: true,
                    when_millis: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|since| since.as_millis() as i64)
                        .unwrap_or_default(),
                    ..Default::default()
                }));
        }
    }

    fn su_request(&mut self, request: control::SuRequest) {
        let approval = self
            .shared
            .root_approval
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some((approval, commands)) = approval else {
            eprintln!(
                "root: refused {}'s su call (request {}): this host cannot ask its \
                 administrator",
                request.package, request.request_id
            );
            self.send_body(Body::SuDecision(control::SuDecision {
                request_id: request.request_id,
                approved: false,
                reason: "this computer cannot ask its administrator for root approval".to_string(),
            }));
            return;
        };
        let shared = Arc::clone(&self.shared);
        let request_id = request.request_id;
        let spawned = thread::Builder::new()
            .name("dsa-su-approval".into())
            .spawn(move || {
                let approval_request = su_approval_request(&shared, &commands, &request);
                let decision = approval.answer(&approval_request);
                send_quietly(&shared, &commands, Body::SuDecision(decision));
            });
        if let Err(error) = spawned {
            eprintln!("root: refused su request {request_id}: no thread to ask on: {error}");
            self.send_body(Body::SuDecision(control::SuDecision {
                request_id,
                approved: false,
                reason: "the computer could not ask its administrator".to_string(),
            }));
        }
    }

    /// An app asked Android to confirm the user is there: the host's owner check answers it, on
    /// a thread of its own, through the same prompt and proof as root requests. A host with no
    /// such prompt refuses it at once.
    fn user_auth_request(&mut self, request: control::UserAuthRequest) {
        let approval = self
            .shared
            .root_approval
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some((approval, commands)) = approval else {
            eprintln!(
                "user check: refused {}'s request {}: this host cannot check its user",
                request.package, request.request_id
            );
            let app = self.shared.installed_app(&request.package);
            let asked =
                crate::host_lock::user_auth_request(&request, app, &self.shared.prompt_language());
            self.send_body(Body::UserAuthResult(crate::host_lock::confirm_user(
                None, asked,
            )));
            return;
        };
        let shared = Arc::clone(&self.shared);
        let request_id = request.request_id;
        let kind = request.kind();
        let spawned = thread::Builder::new()
            .name("dsa-user-check".into())
            .spawn(move || {
                let language = shared.prompt_language();
                let app = asking_apps(&shared, &commands, &[request.package.as_str()], |app| {
                    crate::host_lock::user_auth_request(&request, app.cloned(), &language)
                })
                .pop()
                .flatten();
                let asked = crate::host_lock::user_auth_request(&request, app, &language);
                let result = crate::host_lock::confirm_user(Some(&approval), asked);
                for body in crate::host_lock::user_auth_answers(kind, result) {
                    send_quietly(&shared, &commands, body);
                }
            });
        if let Err(error) = spawned {
            eprintln!("user check: refused request {request_id}: no thread to ask on: {error}");
            self.send_body(Body::UserAuthResult(control::UserAuthResult {
                request_id,
                approved: false,
                reason: "the computer could not check that its user is at it".to_string(),
            }));
        }
    }

    /// Takes a notification the guest posted or changed, and hands it to the watchers when its
    /// turn comes. One the same as what the watchers have is not handed again.
    fn guest_notification(&mut self, message: control::GuestNotification) {
        let notification = match notifications::checked(message) {
            Ok(notification) => notification,
            Err(why) => {
                eprintln!("notifications: dropped one from the guest: {why}");
                return;
            }
        };
        if self.notifications.get(&notification.key) == Some(&notification) {
            self.notification_limit.remove(&notification.key);
            return;
        }
        if let Some(due) = self.notification_limit.offer(notification, Instant::now()) {
            self.deliver_notification(due);
        }
    }

    fn deliver_notification(&mut self, notification: Notification) {
        self.notifications
            .insert(notification.key.clone(), notification.clone());
        self.shared
            .publish_notification(NotificationEvent::posted(notification));
    }

    /// Hands on the notifications whose turn has come.
    fn tick_notifications(&mut self) {
        for due in self.notification_limit.due(Instant::now()) {
            self.deliver_notification(due);
        }
    }

    /// The guest says a notification is gone.
    fn guest_notification_removed(&mut self, key: String) {
        self.notification_limit.remove(&key);
        if self.notifications.remove(&key).is_some() {
            self.shared
                .publish_notification(NotificationEvent::Removed { key });
        }
    }

    /// Removes every notification the watchers have, as when the guest stops.
    fn clear_notifications(&mut self) {
        self.notification_limit.clear();
        self.notice_posted.clear();
        self.dismissals.clear();
        self.offered_reinstalls.clear();
        let keys: Vec<String> = self.notifications.drain().map(|(key, _)| key).collect();
        for key in keys {
            self.shared
                .publish_notification(NotificationEvent::Removed { key });
        }
    }

    /// Hands part of the agent's widget gallery to whoever asked for it. Entries that do not
    /// pass the checks are dropped and logged.
    fn guest_widget_providers(&mut self, list: control::WidgetProviders) {
        let mut providers = Vec::new();
        for provider in list.providers.into_iter().take(widgets::MAX_PROVIDERS) {
            match widgets::checked_provider(provider) {
                Ok(provider) => providers.push(provider),
                Err(why) => eprintln!("widgets: dropped one from the gallery: {why}"),
            }
        }
        let mut icons = Vec::new();
        for icon in list.app_icons.into_iter().take(widgets::MAX_PROVIDERS) {
            match widgets::checked_app_icon(icon) {
                Ok(icon) => icons.push(icon),
                Err(why) => eprintln!("widgets: dropped an app's icon from the gallery: {why}"),
            }
        }
        self.shared.widget_answer(
            list.request_id,
            WidgetAnswer::Providers(providers, icons, list.complete),
        );
    }

    /// Hands part of the previews the agent drew to whoever asked for them. Entries that do
    /// not pass the checks are dropped and logged.
    fn guest_widget_previews(&mut self, list: control::WidgetPreviews) {
        let mut previews = Vec::new();
        for preview in list.previews.into_iter().take(widgets::MAX_PREVIEWS_ASKED) {
            match widgets::checked_preview(preview) {
                Ok(preview) => previews.push(preview),
                Err(why) => eprintln!("widgets: dropped a preview: {why}"),
            }
        }
        self.shared.widget_answer(
            list.request_id,
            WidgetAnswer::Previews(previews, list.complete),
        );
    }

    /// The agent describes a placed widget.
    fn guest_widget(&mut self, updated: control::WidgetUpdated) {
        if updated.widget_id <= 0 {
            eprintln!("widgets: dropped a widget without an ID");
            return;
        }
        let provider = match updated
            .provider
            .ok_or_else(|| "it names no provider".to_string())
            .and_then(widgets::checked_provider)
        {
            Ok(provider) => provider,
            Err(why) => {
                eprintln!("widgets: dropped widget {}: {why}", updated.widget_id);
                return;
            }
        };
        let mut hub = self
            .shared
            .widgets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let known = hub.widgets.get(&updated.widget_id).map(|(p, _)| p.clone());
        if known.is_none() && hub.widgets.len() >= widgets::MAX_WIDGETS {
            eprintln!(
                "widgets: dropped widget {}: {} are placed already",
                updated.widget_id,
                widgets::MAX_WIDGETS
            );
            return;
        }
        let frame = hub
            .widgets
            .remove(&updated.widget_id)
            .and_then(|(_, frame)| frame);
        hub.widgets
            .insert(updated.widget_id, (provider.clone(), frame));
        // Described again on each connection, so the window manager sizes it again.
        hub.publish(WidgetEvent::Placed(Widget {
            widget_id: updated.widget_id,
            provider,
            placement: Placement::default(),
        }));
    }

    /// The agent says which widgets are placed; any other is gone.
    fn guest_widget_list(&mut self, ids: Vec<i32>) {
        let mut hub = self
            .shared
            .widgets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let gone: Vec<i32> = hub
            .widgets
            .keys()
            .copied()
            .filter(|id| !ids.contains(id))
            .collect();
        for widget_id in gone {
            hub.widgets.remove(&widget_id);
            hub.publish(WidgetEvent::Removed { widget_id });
        }
        let mut listed = ids;
        listed.sort_unstable();
        listed.dedup();
        hub.publish(WidgetEvent::Listed(listed));
    }

    /// What a widget shows now. A frame of a widget the host does not know is dropped.
    fn guest_widget_frame(&mut self, frame: control::WidgetFrame) {
        let frame = match widgets::checked_frame(frame) {
            Ok(frame) => frame,
            Err(why) => {
                eprintln!("widgets: dropped a frame: {why}");
                return;
            }
        };
        let mut hub = self
            .shared
            .widgets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match hub.widgets.get_mut(&frame.widget_id) {
            Some((_, last)) => *last = Some(frame.clone()),
            None => {
                eprintln!(
                    "widgets: dropped a frame of widget {}, which is not placed",
                    frame.widget_id
                );
                return;
            }
        }
        hub.publish(WidgetEvent::Frame(frame));
    }

    /// Passes what the user did with a notification to the guest.
    fn act_on_notification(&mut self, action: NotificationAction) -> Result<(), SessionError> {
        let state = self.state();
        if !matches!(
            state,
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) || !self.lifecycle.agent_connected()
        {
            return Err(SessionError::NotActive(state));
        }
        if let Some((notice, package)) = native_abi::Notice::parse(action.key()) {
            let package = package.to_string();
            return self.act_on_notice(notice, package, &action);
        }
        let Some((clearable, buttons)) = self
            .notifications
            .get(action.key())
            .map(|shown| (shown.clearable, shown.buttons.len()))
        else {
            eprintln!("notifications: the host acted on one the guest does not have; ignored");
            return Ok(());
        };
        match action {
            NotificationAction::Open { key } => {
                // The app opens on a screen that is on: the guest leaves Doze before the
                // click, which it reads after the screen's word on the same channel. The
                // screen stays on for the doze delay while the app's window comes.
                self.lifecycle.touched(Instant::now());
                self.wake();
                if !self.running() {
                    return Err(SessionError::NotActive(self.state()));
                }
                self.send_body(Body::NotificationClicked(control::NotificationClicked {
                    key,
                }));
            }
            NotificationAction::Button {
                key,
                button,
                title,
                reply,
            } => {
                if button as usize >= buttons {
                    eprintln!(
                        "notifications: the host chose button {button} of one with {buttons} \
                         buttons; ignored"
                    );
                    return Ok(());
                }
                // The action runs in an app that may open a window or send the reply over the
                // network, which Doze holds back: the guest leaves Doze first, as for a click,
                // and reads the button after the screen's word on the same channel.
                self.lifecycle.touched(Instant::now());
                self.wake();
                if !self.running() {
                    return Err(SessionError::NotActive(self.state()));
                }
                self.send_body(Body::NotificationButtonClicked(
                    control::NotificationButtonClicked {
                        key,
                        button,
                        title,
                        reply_text: notifications::cut_reply(reply),
                    },
                ));
            }
            NotificationAction::Dismiss { key } => {
                if !clearable {
                    eprintln!(
                        "notifications: the host dismissed one its app keeps; it stays in the guest"
                    );
                    return Ok(());
                }
                if state == SessionState::Frozen {
                    // Not worth waking the guest for; it hears of it when it is thawed.
                    self.dismissals.push(key);
                } else {
                    self.send_body(Body::NotificationDismissed(
                        control::NotificationDismissed { key },
                    ));
                }
            }
        }
        Ok(())
    }

    fn publish_background(&mut self, event: BackgroundEvent) {
        self.shared
            .background
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .apply(event);
    }

    /// Passes what the user did with an app that runs in the background to the guest.
    ///
    /// Opening it is a click: the guest wakes, as for a notification. Any other command
    /// leaves the screen as it is, since playback and a stop need no screen; a frozen guest
    /// is thawed for it, because a frozen guest reads nothing. A package the guest does not
    /// run in the background is ignored, except for a stop, which the guest carries out for
    /// any app.
    fn act_on_background(&mut self, request: BackgroundRequest) -> Result<(), SessionError> {
        let state = self.state();
        if !matches!(
            state,
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) || !self.lifecycle.agent_connected()
        {
            return Err(SessionError::NotActive(state));
        }
        let body = match request {
            BackgroundRequest::App(package_name, command) => {
                let known = self
                    .shared
                    .background
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .has_app(&package_name);
                let (command, action) = match command {
                    BackgroundCommand::Open => (control::BackgroundAppCommand::Open, 0),
                    BackgroundCommand::Action(index) => (
                        control::BackgroundAppCommand::Action,
                        i32::try_from(index).unwrap_or(i32::MAX),
                    ),
                    BackgroundCommand::Stop => (control::BackgroundAppCommand::Stop, 0),
                };
                if !known && command != control::BackgroundAppCommand::Stop {
                    eprintln!(
                        "background apps: the host acted on an app that does not run in the background; ignored"
                    );
                    return Ok(());
                }
                if command == control::BackgroundAppCommand::Open {
                    // The app opens on a screen that is on, as for a notification's click.
                    self.lifecycle.touched(Instant::now());
                    self.wake();
                } else {
                    self.thaw_for_work();
                }
                Body::BackgroundAppAction(control::BackgroundAppAction {
                    package_name,
                    command: command as i32,
                    action,
                })
            }
            BackgroundRequest::Media(package_name, command) => {
                let known = self
                    .shared
                    .background
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .has_media(&package_name);
                if !known {
                    eprintln!(
                        "background apps: a media key for a package with no media session; ignored"
                    );
                    return Ok(());
                }
                self.thaw_for_work();
                Body::MediaControl(control::MediaControl {
                    package_name,
                    command: command.to_control() as i32,
                })
            }
        };
        if !self.running() {
            return Err(SessionError::NotActive(self.state()));
        }
        self.send_body(body);
        Ok(())
    }

    /// Thaws a frozen guest so it reads what comes next, without turning its screen on: the
    /// guest stays in Doze, and is frozen again by the usual rules.
    fn thaw_for_work(&mut self) {
        if self.state() != SessionState::Frozen {
            return;
        }
        if !self.resume_frozen() {
            return;
        }
        self.lifecycle.back_to_doze(Instant::now());
        self.apply_acts();
        self.send_clock();
        self.send_dismissals();
    }

    /// Sends the dismissals that waited for the guest to be thawed.
    fn send_dismissals(&mut self) {
        for key in std::mem::take(&mut self.dismissals) {
            self.send_body(Body::NotificationDismissed(
                control::NotificationDismissed { key },
            ));
        }
    }

    /// Takes new text or a new image from the host's clipboard. It is sent at once if the
    /// guest can take it, and kept for when it can.
    fn host_clipboard(&mut self, clip: clipboard::Clip) {
        if !self.clipboard_sharing {
            return;
        }
        if let Err(why) = clip.check("host") {
            eprintln!("{why}");
            return;
        }
        self.host_clipboard = Some(clip);
        self.offer_host_clipboard();
    }

    /// Sends the host's latest clipboard text or image to a guest that is ready for it and does
    /// not have it yet. An image goes in pieces, which other threads' messages pass between.
    fn offer_host_clipboard(&mut self) {
        if !self.clipboard_sharing
            || !self.lifecycle.agent_connected()
            || !matches!(self.state(), SessionState::Active | SessionState::Dozing)
        {
            return;
        }
        let Some(clip) = &self.host_clipboard else {
            return;
        };
        if self.clipboard_last.as_ref() == Some(clip) {
            return;
        }
        let clip = clip.clone();
        self.clipboard_last = Some(clip.clone());
        match clip {
            clipboard::Clip::Text(text) => {
                self.send_body(Body::ClipboardText(control::ClipboardText { text }))
            }
            clipboard::Clip::Image(png) => {
                self.clipboard_image_out = self.clipboard_image_out.wrapping_add(1);
                for piece in clipboard::image_pieces(self.clipboard_image_out, &png) {
                    self.send_body(Body::ClipboardImage(piece));
                }
            }
        }
    }

    /// Takes a piece of an image the guest copied, and the whole image once it is there.
    fn guest_clipboard_image(&mut self, piece: control::ClipboardImage) {
        if !self.clipboard_sharing {
            return;
        }
        match self.clipboard_image_in.take(piece) {
            Ok(Some(png)) => self.guest_clipboard(clipboard::Clip::Image(png.into())),
            Ok(None) => {}
            Err(why) => eprintln!("clipboard: dropped an image copied in Android: {why}"),
        }
    }

    /// Takes text or an image the guest copied, and hands it to the watchers unless it is what
    /// the guest was just given.
    fn guest_clipboard(&mut self, clip: clipboard::Clip) {
        if !self.clipboard_sharing {
            eprintln!("clipboard: dropped a clip copied in Android; sharing is off");
            return;
        }
        if let Err(why) = clip.check("guest") {
            eprintln!("{why}");
            return;
        }
        if self.clipboard_last.as_ref() == Some(&clip) {
            return;
        }
        self.clipboard_last = Some(clip.clone());
        // The host's clipboard is about to hold it, so it is not offered back.
        self.host_clipboard = Some(clip.clone());
        self.shared.publish_clipboard(&clip);
    }

    /// Turns clipboard sharing on or off, and tells a connected agent.
    fn share_clipboard(&mut self, on: bool) {
        if on == self.clipboard_sharing {
            return;
        }
        self.clipboard_sharing = on;
        // Nothing copied while sharing was off crosses later; the next copy does.
        self.host_clipboard = None;
        self.clipboard_last = None;
        self.clipboard_image_in.reset();
        eprintln!("clipboard: sharing is {}", if on { "on" } else { "off" });
        if self.running() && self.lifecycle.agent_connected() {
            self.send_body(Body::ClipboardSharing(control::ClipboardSharing { on }));
        }
    }

    /// Takes the user's word on where web links open, and tells a connected agent.
    fn set_links_in_android(&mut self, on: bool) {
        if on == self.links_in_android {
            return;
        }
        self.links_in_android = on;
        eprintln!(
            "links: web links open {}",
            if on { "in Android" } else { "on the host" }
        );
        if self.running() && self.lifecycle.agent_connected() {
            self.send_body(Body::LinkHandling(control::LinkHandling { in_guest: on }));
        }
    }

    /// Takes a web link an app in the guest opened, and hands it to the link watchers if it is
    /// one the host may open.
    fn guest_link(&mut self, url: String) {
        if self.links_in_android {
            eprintln!("links: dropped a link from Android; links open in Android");
            return;
        }
        let url = match links::web_url(&url) {
            Ok(url) => url.to_string(),
            Err(why) => {
                eprintln!("links: dropped a link from Android: {why}");
                return;
            }
        };
        if !self.link_gate.allow(Instant::now()) {
            eprintln!(
                "links: dropped a link from Android: more than {} in {} s",
                links::LINKS_PER_WINDOW,
                links::LINK_WINDOW.as_secs()
            );
            return;
        }
        if !self.shared.publish_link(&url) {
            eprintln!(
                "links: dropped a link from Android: no window manager is running to open it"
            );
        }
    }

    fn running(&self) -> bool {
        self.lifecycle.running()
    }

    /// Sends a message of the lifecycle to the guest, in any running state. A frame that does
    /// not go out is logged; a lost channel is noticed by the next read.
    fn send_body(&mut self, body: Body) {
        let frame = dsa_protocol::encode(&control::Envelope { body: Some(body) });
        let Some(result) = self.send_on_channel(&frame) else {
            return;
        };
        if let Err(error) = result {
            eprintln!("control channel: a message to the guest did not go out: {error}");
        }
    }

    /// Takes the word on shown windows. A window shown again wakes a running guest.
    fn set_shown(&mut self, shown: bool) {
        if self.lifecycle.windows_shown(shown, Instant::now()) {
            self.wake();
        }
    }

    /// Thaws a frozen guest, turns its screen on, and makes the session `Active`. The session
    /// does not wait for the guest to leave Doze: the screen coming on is what ends it.
    fn wake(&mut self) {
        if self.state() == SessionState::Frozen && !self.resume_frozen() {
            return;
        }
        self.lifecycle.wake();
        self.apply_acts();
        // A guest frozen while the host slept has its clock set now.
        self.send_clock();
        self.send_dismissals();
    }

    /// Resumes a frozen guest and sends it what waited for it. False when it could not be
    /// resumed, and the session stopped.
    fn resume_frozen(&mut self) -> bool {
        if let Err(why) = self.launcher.thaw() {
            self.stop(StopReason::GuestExited {
                why: format!("the frozen guest could not be resumed: {why}"),
                diagnostics: None,
            });
            return false;
        }
        self.lifecycle.thawed(Instant::now());
        if std::mem::take(&mut self.power_pending) {
            if let Some(power) = self.power {
                self.send_body(Body::PowerState(power.to_control()));
            }
        }
        if std::mem::take(&mut self.connection_pending) {
            self.tell_connection();
        }
        if std::mem::take(&mut self.refresh_pending) {
            self.update_refresh();
        }
        if std::mem::take(&mut self.host_memory_pending) {
            let low = self.host_memory_low;
            self.send_body(Body::HostMemory(control::HostMemory { low }));
        }
        if std::mem::take(&mut self.disk_pending) {
            self.look_at_storage();
        }
        for port in std::mem::take(&mut self.device_ports_pending) {
            self.send_body(Body::DevicePortListening(control::DevicePortListening {
                port,
            }));
        }
        self.ask_for_file_server();
        if std::mem::take(&mut self.tasks_shown_pending) {
            if let Some(task_ids) = self.tasks_shown.clone() {
                self.send_body(Body::TasksShown(control::TasksShown { task_ids }));
            }
        }
        if std::mem::take(&mut self.graphics_waits_pending) {
            self.send_graphics_waits();
        }
        if std::mem::take(&mut self.caption_compat_pending) {
            self.send_caption_compat();
        }
        if std::mem::take(&mut self.caption_geometry_pending) {
            self.send_caption_geometry();
        }
        if std::mem::take(&mut self.system_pending) {
            self.replay_system_settings();
            self.replay_gamepads();
        }
        // A change to the host's root certificates while the guest was frozen was not heard.
        let body = self.shared.host_certificates_body();
        self.send_body(body);
        true
    }

    /// Records what the host is on the internet by and tells a guest that can hear it.
    fn set_connection(&mut self, connection: Option<HostConnection>) {
        if self.connection.as_ref() == Some(&connection) {
            return;
        }
        self.shared.connection_is(connection.as_ref());
        // What only the host's side shows is no news to the guest.
        let told = (self.connection.as_ref())
            .map(|before| dsx_hal::connection::to_control(before.as_ref()));
        let same = told == Some(dsx_hal::connection::to_control(connection.as_ref()));
        self.connection = Some(connection);
        if same {
            return;
        }
        match self.state() {
            SessionState::Starting
            | SessionState::Stalled
            | SessionState::Active
            | SessionState::Dozing => self.tell_connection(),
            SessionState::Frozen => self.connection_pending = true,
            _ => {}
        }
    }

    fn tell_connection(&mut self) {
        if let Some(connection) = &self.connection {
            let body = dsx_hal::connection::to_control(connection.as_ref());
            self.send_body(Body::HostConnection(body));
        }
    }

    /// Records the host's power and tells a guest that can hear it.
    fn set_power(&mut self, state: PowerState) {
        if self.power == Some(state) {
            return;
        }
        self.power = Some(state);
        match self.state() {
            // A guest still starting may have its agent already; if not, the agent is told
            // when it connects.
            SessionState::Starting
            | SessionState::Stalled
            | SessionState::Active
            | SessionState::Dozing => self.send_body(Body::PowerState(state.to_control())),
            SessionState::Frozen => self.power_pending = true,
            _ => {}
        }
        self.refresh_input(RefreshInput::BatterySaver(state.power_saver));
    }

    /// Records a change to the user's fastest monitor or the host's battery saver, and tells a
    /// guest that can hear it the display refresh rate that follows.
    fn refresh_input(&mut self, input: RefreshInput) {
        match input {
            RefreshInput::MonitorHz(hz) => self.monitor_hz = Some(hz),
            RefreshInput::BatterySaver(on) => self.battery_saver = on,
            RefreshInput::LiveResize => {}
        }
        self.update_refresh();
    }

    fn resizing_live(&self) -> bool {
        self.shared
            .live_resizes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .any()
    }

    /// Ends the live resizes that have heard nothing for a while, and tells the guest the rate
    /// that follows.
    fn tick_refresh(&mut self) {
        let expired = self
            .shared
            .live_resizes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expire(Instant::now());
        if expired {
            eprintln!("lifecycle: a live resize ended without its last step");
            self.update_refresh();
        }
    }

    /// A task's window opens while the guest's task area is `display` (the largest a task can
    /// be, as the agent reported it with the task; 0 by 0 when unknown). The monitors connected now are read, and when they
    /// need a larger display ([`crate::guest_display::grown_for_window`]) the guest is told to
    /// grow it at once. Its hwcomposer only ever grows the display, and the agent reports every
    /// task again at the new size, which is the windows' new limit.
    fn window_opens(&mut self, display: (u32, u32)) {
        let source = self
            .shared
            .display_monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(monitors) = source.and_then(|read| read()) else {
            return;
        };
        let current = (display.0 > 0 && display.1 > 0).then_some(display);
        let Some((width, height)) = crate::guest_display::grown_for_window(current, &monitors)
        else {
            return;
        };
        if self.display_asked != Some((width, height)) {
            eprintln!(
                "display: a window opens and the {} monitor(s) connected need a {width}x{height} \
                 display; the guest's is {}: it grows without a restart",
                monitors.len(),
                current.map_or("of unknown size".to_string(), |(w, h)| format!("{w}x{h}")),
            );
        }
        self.display_asked = Some((width, height));
        // The display holds the task area and the strip the guest's mouse pointer parks in.
        let (width, height) = crate::guest_display::display_for_area((width, height));
        self.send_body(Body::DisplaySize(control::DisplaySize { width, height }));
    }

    /// Tells the guest its display refresh rate, if it changed since it was last told and the
    /// monitors are known. Until they are, the guest keeps the rate it booted with.
    /// It is the agent that holds the display at the rate, so before one is there nothing is sent:
    /// it is told when it connects.
    fn update_refresh(&mut self) {
        let Some(monitor_hz) = self.monitor_hz else {
            return;
        };
        let resizing = self.resizing_live();
        let hz = crate::guest_refresh::refresh_rate_while(monitor_hz, self.battery_saver, resizing);
        if self.refresh_sent == Some(hz) {
            return;
        }
        match self.state() {
            SessionState::Starting
            | SessionState::Stalled
            | SessionState::Active
            | SessionState::Dozing
                if self.lifecycle.agent_connected() =>
            {
                eprintln!(
                    "lifecycle: the guest's display refreshes at {hz} Hz (fastest monitor \
                     {monitor_hz} Hz, battery saver {}, live resize {})",
                    if self.battery_saver { "on" } else { "off" },
                    if resizing { "on" } else { "off" }
                );
                self.refresh_sent = Some(hz);
                self.send_body(Body::DisplayRefresh(control::DisplayRefresh { hz }));
            }
            SessionState::Frozen => self.refresh_pending = true,
            _ => {}
        }
    }

    /// Records a change to the host's system settings or controllers, and tells a guest that
    /// can hear it.
    fn system_input(&mut self, input: SystemInput) {
        let body = match input {
            SystemInput::Settings(settings) => {
                if self.system_settings.as_ref() == Some(&settings) {
                    return;
                }
                let body = Body::SystemSettings(settings.to_control());
                self.system_settings = Some(settings);
                body
            }
            SystemInput::Gamepad(event) => {
                if !self.gamepads.apply(&event) {
                    return;
                }
                event.to_control()
            }
        };
        match self.state() {
            SessionState::Starting
            | SessionState::Stalled
            | SessionState::Active
            | SessionState::Dozing => self.send_body(body),
            SessionState::Frozen => self.system_pending = true,
            _ => {}
        }
    }

    /// Gives a guest that has just come every connected controller and its state.
    fn replay_gamepads(&mut self) {
        for event in self.gamepads.replay() {
            self.send_body(event.to_control());
        }
    }

    /// Gives an agent that has just come the host's system settings.
    fn replay_system_settings(&mut self) {
        if let Some(settings) = &self.system_settings {
            let body = Body::SystemSettings(settings.to_control());
            self.send_body(body);
        }
    }

    /// Records a device port the host started listening on, and tells the guest's control
    /// daemon when it is connected. A frozen guest is told after the thaw.
    fn device_port_listening(&mut self, port: u32) {
        if port == dsx_files::guest_view::SERVER_PORT {
            // Said once for each time the server is waited for, so it is not recorded.
            self.file_server_pending = true;
            self.ask_for_file_server();
            return;
        }
        self.device_ports.insert(port);
        if self.state() == SessionState::Frozen {
            self.device_ports_pending.insert(port);
            return;
        }
        eprintln!("devices: the host listens on device port {port}; telling the guest");
        self.send_body(Body::DevicePortListening(control::DevicePortListening {
            port,
        }));
    }

    /// Has the guest start the server of its files if the host's file view waits for it. A frozen
    /// guest is asked after the thaw, and one whose daemon is not connected when it is.
    fn ask_for_file_server(&mut self) {
        if !self.file_server_pending || self.state() == SessionState::Frozen {
            return;
        }
        let body = Body::DevicePortListening(control::DevicePortListening {
            port: dsx_files::guest_view::SERVER_PORT,
        });
        let frame = dsa_protocol::encode(&control::Envelope { body: Some(body) });
        if let Some(Ok(())) = self.send_on_channel(&frame) {
            self.file_server_pending = false;
        }
    }

    /// Records whether the host is short of memory and tells a guest that can hear it.
    fn set_host_memory_low(&mut self, low: bool) {
        if self.host_memory_low == low {
            return;
        }
        self.host_memory_low = low;
        // Only a guest whose agent is connected hears it; an agent that connects later is
        // told when it does. Without one there is nobody to ask, and nothing to log.
        match self.state() {
            SessionState::Starting
            | SessionState::Stalled
            | SessionState::Active
            | SessionState::Dozing
                if self.lifecycle.agent_connected() =>
            {
                if low {
                    eprintln!(
                        "lifecycle: the host is short of memory; asking the guest to give some back"
                    );
                }
                self.send_body(Body::HostMemory(control::HostMemory { low }));
            }
            SessionState::Frozen => self.host_memory_pending = true,
            _ => {}
        }
    }

    /// Records which apps start below the title bar, and tells a guest that is up.
    fn set_caption_compat(&mut self, compat: control::CaptionCompat) {
        if self.caption_compat.as_ref() == Some(&compat) {
            return;
        }
        self.caption_compat = Some(compat);
        match self.state() {
            SessionState::Starting
            | SessionState::Stalled
            | SessionState::Active
            | SessionState::Dozing => self.send_caption_compat(),
            SessionState::Frozen => self.caption_compat_pending = true,
            _ => {}
        }
    }

    /// Tells the guest which apps start below the title bar and which keep their focus, once
    /// the window manager has said.
    fn send_caption_compat(&mut self) {
        if let Some(compat) = self.caption_compat.clone() {
            self.send_body(Body::CaptionCompat(compat));
        }
    }

    /// Records the title bar band at each density, and tells a guest that is up.
    fn set_caption_geometry(&mut self, geometry: control::CaptionGeometry) {
        if self.caption_geometry.as_ref() == Some(&geometry) {
            return;
        }
        self.caption_geometry = Some(geometry);
        match self.state() {
            SessionState::Starting
            | SessionState::Stalled
            | SessionState::Active
            | SessionState::Dozing => self.send_caption_geometry(),
            SessionState::Frozen => self.caption_geometry_pending = true,
            _ => {}
        }
    }

    /// Tells the guest the title bar band at each density, once the window manager has said.
    fn send_caption_geometry(&mut self) {
        if let Some(geometry) = self.caption_geometry.clone() {
            self.send_body(Body::CaptionGeometry(geometry));
        }
    }

    /// Records which tasks have their window shown, and tells a guest that is up.
    fn set_tasks_shown(&mut self, task_ids: Vec<i32>) {
        if self.tasks_shown.as_ref() == Some(&task_ids) {
            return;
        }
        self.tasks_shown = Some(task_ids.clone());
        match self.state() {
            SessionState::Starting
            | SessionState::Stalled
            | SessionState::Active
            | SessionState::Dozing => {
                self.send_body(Body::TasksShown(control::TasksShown { task_ids }));
            }
            SessionState::Frozen => self.tasks_shown_pending = true,
            _ => {}
        }
    }

    /// Records which of the guest's processes the graphics renderer waits for, and tells a
    /// guest that is up. A stopped guest has no process to wait for.
    fn set_graphics_waits(&mut self, process_ids: Vec<u32>) {
        if self.graphics_waits == process_ids {
            return;
        }
        match self.state() {
            SessionState::Starting
            | SessionState::Stalled
            | SessionState::Active
            | SessionState::Dozing => {
                self.graphics_waits = process_ids;
                self.send_graphics_waits();
            }
            SessionState::Frozen => {
                self.graphics_waits = process_ids;
                self.graphics_waits_pending = true;
            }
            _ => self.graphics_waits.clear(),
        }
    }

    /// Tells the guest which of its processes the graphics renderer waits for.
    fn send_graphics_waits(&mut self) {
        self.send_body(Body::GraphicsWaits(control::GraphicsWaits {
            process_ids: self.graphics_waits.clone(),
        }));
    }

    /// Freezes the running guest, turning its screen off first so it wakes as a device whose
    /// screen comes on.
    fn freeze_now(&mut self) -> Result<(), SessionError> {
        let freeze = self.lifecycle.freezing().map_err(SessionError::NotActive)?;
        // The screen's word reaches the guest before it is frozen.
        self.apply_acts();
        if !freeze {
            return Ok(());
        }
        self.launcher.freeze().map_err(SessionError::FreezeFailed)?;
        self.lifecycle.frozen(Instant::now());
        self.apply_acts();
        Ok(())
    }

    /// Moves the lifecycle on with time: the screen goes off once no window has been shown
    /// for the doze delay, and a guest in Doze is frozen after `freeze_after`, when set.
    fn tick_lifecycle(&mut self) {
        // Nothing moves on while the host sleeps; its timers start again when it wakes.
        let timing = self.config.timing();
        let now = Instant::now();
        // A finger or a key a program holds in a task whose window is not shown keeps the screen
        // on: the app would lose it otherwise.
        let held = self.shared.held_input().last_held(now);
        if let Some(at) = held {
            self.lifecycle.touched(at);
        }
        let freeze = self.lifecycle.tick(now, &timing);
        self.apply_acts();
        if freeze {
            if let Err(why) = self.freeze_now() {
                // Tried once per stay in Doze, not again at every turn of the loop.
                self.lifecycle.freeze_failed();
                eprintln!("lifecycle: {why}");
            }
        }
    }

    /// The agent says whether the guest is in Doze. The session becomes `Dozing` once the
    /// guest is in Doze with its screen off. The guest leaves deep idle for short maintenance
    /// windows while it dozes; the session stays `Dozing` through them, and leaves it only
    /// when the screen comes on.
    fn guest_idle(&mut self, idle: bool) {
        // It comes into deep idle after its screen went off, or from a maintenance window.
        let settled = idle && !self.lifecycle.deep_idle();
        // The state first, so a watcher that hears of deep idle finds the session dozing.
        self.lifecycle.guest_idle(idle, Instant::now());
        self.apply_acts();
        if settled {
            self.done_in_doze();
        }
    }

    /// The guest dozes now and is done with what it did before: with its screen going off, or with
    /// what it woke for. What the processes read for it goes as it did when the screen went off, now with
    /// what they have of their own, unless a window is shown meanwhile or was when the host went to
    /// sleep: its app goes on where it was.
    fn done_in_doze(&mut self) {
        if self.state() == SessionState::Dozing && !self.lifecycle.shown() {
            self.launcher.let_go_of_unused(Quiet::Rests);
            // This process has as little to do from here on.
            match dsx_process::service_rest::rest() {
                Ok(0) => {}
                Ok(bytes) => eprintln!(
                    "memory: {} KiB of the service's own were put away",
                    bytes >> 10
                ),
                Err(why) => eprintln!("memory: the service keeps what it has: {why}"),
            }
        }
    }

    /// The guest says how far it has got. An agent that comes takes the screen to be on and
    /// knows nothing of the power, so it is told both.
    fn guest_boot(&mut self, boot: control::GuestBoot) {
        let now = Instant::now();
        if boot.boot_completed && self.lifecycle.boot_finished(now) {
            eprintln!(
                "lifecycle: Android finished booting after {:.1} s",
                now.duration_since(self.lifecycle.started_at())
                    .as_secs_f64()
            );
            self.watch_disk_volume();
        }
        if boot.boot_completed
            && boot.agent_connected
            && self.shared.first_boot().is_some_and(|first| first.asks())
        {
            // The control daemon answers these itself, before the agent's word on the data.
            self.send_body(Body::GappsQuery(control::GappsQuery {}));
            self.send_body(Body::ArmTranslationQuery(control::ArmTranslationQuery {}));
            self.send_body(Body::CheckData(control::CheckData {}));
        }
        // A new agent takes the screen to be on, so what the last one said of Doze is over.
        if !self.lifecycle.agent(boot.agent_connected, now) {
            return;
        }
        // The jobs of the agent that was there end with it.
        self.end_print_jobs();
        self.apply_acts();
        if boot.agent_connected {
            eprintln!("lifecycle: the agent is connected");
            if let Some(power) = self.power {
                self.send_body(Body::PowerState(power.to_control()));
            }
            self.tell_connection();
            // A new agent holds the display at the rate it is told, from the start. A resize
            // under way went to the agent before it, and the next live step starts it again.
            self.refresh_sent = None;
            self.shared
                .live_resizes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            self.update_refresh();
            if self.host_memory_low {
                self.send_body(Body::HostMemory(control::HostMemory { low: true }));
            }
            // The host's system settings become the guest's, and its controllers are there.
            self.replay_system_settings();
            self.replay_gamepads();
            // The computer's name becomes the guest's device name.
            let source = self
                .shared
                .device_name
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(name) = source.and_then(|source| source()) {
                self.send_body(Body::DeviceName(control::DeviceName { name }));
            }
            if !self.lifecycle.screen_on() {
                self.send_body(Body::ScreenState(control::ScreenState { on: false }));
            }
            // An agent that was gone when the host woke has the guest's clock set now.
            self.send_clock();
            // A new agent takes links to go to the host.
            if self.links_in_android {
                self.send_body(Body::LinkHandling(control::LinkHandling { in_guest: true }));
            }
            // A guest boots with adbd stopped.
            if self.shared.developer_mode_told.load(Ordering::SeqCst) {
                let on = self.shared.developer_mode.load(Ordering::SeqCst);
                self.send_body(Body::DeveloperMode(control::DeveloperMode { on }));
            }
            // A guest boots with no host folder mounted.
            {
                let shared = Arc::clone(&self.shared);
                let telling = shared.telling_folders.lock();
                let mut told = telling.unwrap_or_else(|e| e.into_inner());
                *told = shared.file_sharing_body();
                if let Some(body @ Body::FileSharing(control::FileSharing { on: true, .. })) =
                    told.clone()
                {
                    self.send_body(body);
                }
            }
            // A new agent reads no task's or widget's accessibility tree until it is asked,
            // and keeps its usual waits until it hears a screen reader listens.
            for (target, listening) in self.shared.watched_trees() {
                self.send_body(Body::AccessibilityWatch(target.to_control_watch(true)));
                if let (AccessibilityTarget::Task(task_id), true) = (target, listening) {
                    self.send_body(Body::AccessibilityListening(
                        control::AccessibilityListening { task_id, listening },
                    ));
                }
            }
            // A new agent takes the clipboards to be shared, and has none of the host's clips.
            self.clipboard_image_in.reset();
            self.clipboard_last = None;
            if !self.clipboard_sharing {
                self.send_body(Body::ClipboardSharing(control::ClipboardSharing {
                    on: false,
                }));
            }
            // With the agent there, the package manager knows every app's uid, so the daemon
            // can set up the kernel's su guard for the user's root elevation settings.
            if let Some(body) = self.shared.root_elevation_body(true) {
                self.send_body(body);
            }
            // The new agent learns whether installs are restricted, so it refuses an install
            // asked about while the host cannot be reached, and has Android verify every one.
            let restricted = {
                let now = self
                    .shared
                    .install_policy
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                crate::install_policy::refuses_any(&now.0, now.1)
            };
            self.send_body(Body::InstallPolicyState(control::InstallPolicyState {
                restricted,
            }));
            // A new agent keeps Android's backup manager from backing up to the host until it
            // hears that the user turned backup on.
            let body = self.shared.backup_setting_body();
            self.send_body(body);
            // The root certificates added on the host again: a change the daemon could not
            // hear while Android was starting reaches it now, and the new agent has the apps
            // that started before it forget the anchors they looked up.
            let body = self.shared.host_certificates_body();
            self.send_body(body);
        } else {
            // The tasks are what the agent reported, and the agent goes when Android's framework
            // restarts, which ends every app's task with it. Their windows close rather than
            // keep a last frame nothing answers, and a task number the new framework hands out
            // again is a new task. Tasks that outlived an agent alone are reported again by the
            // next one, and their windows open again. The hwcomposer, which stays, keeps
            // posting such a task to the display it announced once, so that pairing is kept
            // for it.
            self.shared.clear_reported_tasks();
            eprintln!("lifecycle: the agent is gone; the tasks it reported have ended");
        }
        self.shared.agent_changed.ring();
    }

    /// Asks the launcher for what the guest cannot run without, when it said that may have
    /// changed or when the time it named has come.
    fn check_prerequisite(&mut self, now: Instant) {
        let told = std::mem::take(&mut self.prerequisite_told);
        let due = (self.launcher.prerequisite_again()).is_some_and(|again| again <= now);
        if !told && !due {
            return;
        }
        let missing = self.launcher.prerequisite();
        self.lifecycle.prerequisite(missing, now);
    }

    /// What keeps the running guest from being ready, which has lasted too long, as the
    /// problem the session reports: with what the launcher can tell about a guest that is late.
    fn problem_for(&mut self, overdue: Overdue, now: Instant) -> BootProblem {
        let (stall, waited) = match overdue {
            Overdue::Prerequisite(why) => return BootProblem::Prerequisite(why),
            Overdue::Late { stall, waited } => (stall, waited),
        };
        // The launcher reads its console for this, so only every so often.
        let known = if now < self.next_diagnosis {
            match (stall, self.shared.problem()) {
                (GuestStall::BootUnfinished, Some(BootProblem::BootUnfinished { detail, .. })) => {
                    Some((detail, false))
                }
                (
                    GuestStall::AgentUnreachable,
                    Some(BootProblem::AgentUnreachable { detail, .. }),
                ) => Some((detail, false)),
                (
                    GuestStall::AgentUnreachable,
                    Some(BootProblem::DiskFromOtherKeys { detail, .. }),
                ) => Some((detail, true)),
                _ => None,
            }
        } else {
            None
        };
        let (detail, other_keys) = known.unwrap_or_else(|| {
            self.next_diagnosis = now + DIAGNOSIS_POLL;
            let other_keys =
                stall == GuestStall::AgentUnreachable && self.launcher.agent_refused_for_keys();
            (self.launcher.explain_stall(stall), other_keys)
        });
        match stall {
            GuestStall::BootUnfinished => BootProblem::BootUnfinished { waited, detail },
            GuestStall::AgentUnreachable if other_keys => {
                BootProblem::DiskFromOtherKeys { waited, detail }
            }
            GuestStall::AgentUnreachable => BootProblem::AgentUnreachable { waited, detail },
        }
    }

    /// Records `problem` as what keeps the guest from being ready, logging a new kind of it.
    fn report_problem(&mut self, problem: BootProblem) {
        let new = self
            .shared
            .problem()
            .is_none_or(|old| !old.same_kind(&problem));
        if new {
            eprintln!("lifecycle: {problem}");
        }
        self.shared.set_problem(Some(problem));
    }

    /// Moves the session on with what the guest last said. Returns false once the session has
    /// left the running states.
    fn tick_boot(&mut self) -> bool {
        if self.state() == SessionState::Frozen {
            return true;
        }
        let now = Instant::now();
        let ask_exit = if self.exit_notified {
            std::mem::take(&mut self.exit_told)
        } else if now >= self.next_exit_check {
            self.next_exit_check = now + EXIT_POLL;
            true
        } else {
            false
        };
        if ask_exit {
            if let Some(why) = self.launcher.exited() {
                eprintln!("lifecycle: {why}; Android is stopped and starts again when asked");
                self.stop_guest_gone(Some(why), None);
                return false;
            }
        }
        self.check_prerequisite(now);
        let timing = self.config.timing();
        match self.lifecycle.check_boot(now, &timing) {
            BootCheck::Lost(why) => {
                self.stop(StopReason::PrerequisiteLost(why));
                return false;
            }
            BootCheck::Overdue(overdue) => {
                let problem = self.problem_for(overdue, now);
                self.report_problem(problem);
            }
            BootCheck::Ready => {
                self.shared.set_problem(None);
                self.shared.forget_last_reason();
            }
            BootCheck::Recovered => self.shared.set_problem(None),
            BootCheck::Unchanged => {}
        }
        self.apply_acts();
        true
    }

    /// Waits until the guest can run. Returns false once the start was abandoned.
    fn wait_for_prerequisite(&mut self) -> bool {
        let began = Instant::now();
        let notice = self.prerequisite_notice();
        self.launcher.notify_prerequisite(notice);
        loop {
            let Some(why) = self.launcher.prerequisite() else {
                self.shared.set_problem(None);
                self.lifecycle.prerequisite_ready();
                self.apply_acts();
                return true;
            };
            self.report_problem(BootProblem::Prerequisite(why));
            let timing = self.config.timing();
            self.lifecycle
                .prerequisite_awaited(began.elapsed(), &timing);
            self.apply_acts();
            // Until something is said, but for the end of the grace and the time the launcher named, each once.
            let grace = (self.state() == SessionState::Starting)
                .then(|| began.checked_add(timing.prerequisite_grace))
                .flatten();
            let again = self.launcher.prerequisite_again();
            let deadline = grace.into_iter().chain(again).min();
            match self.next_command(deadline) {
                Ok(command) => {
                    if !self.handle_starting(command) {
                        return false;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.shutting_down = true;
                    self.stop(StopReason::Requested);
                    return false;
                }
            }
        }
    }

    fn start(&mut self, reason: &str) {
        eprintln!("session: starting Android, asked by: {reason}");
        let asked = Instant::now();
        self.lifecycle.starting();
        self.apply_acts();
        // The processes of the guest before are gone.
        self.graphics_waits.clear();
        self.disk_pending = false;
        if !self.wait_for_prerequisite() {
            return;
        }
        // Every way of starting (an app, the tray, dsa start) comes through here.
        if let Some(why) = host_services::keymint_start_block(&self.shared) {
            eprintln!("session: {why}");
            self.lifecycle.stopped();
            self.apply_acts_with(Some(StopReason::HostFailed {
                why,
                diagnostics: None,
            }));
            return;
        }
        let secret = match BootSecret::generate() {
            Ok(secret) => secret,
            Err(why) => {
                // The host's own random source failed: nothing of the image ran.
                self.lifecycle.stopped();
                self.apply_acts_with(Some(StopReason::HostFailed {
                    why,
                    diagnostics: None,
                }));
                return;
            }
        };
        // The boot takes the root elevation switch as it stands now.
        self.shared.root_elevation_boot(true);
        let first_boot = self.shared.first_boot();
        if let Some(first) = &first_boot {
            first.begin();
        }
        let started = self.launcher.start(&secret);
        *self
            .shared
            .boot_secret
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(secret.clone());
        self.secret = Some(secret);
        if let Err(why) = started {
            self.shared.start_failed.store(true, Ordering::SeqCst);
            // A computer whose virtualization is off ran nothing of the image, whatever the
            // launcher could tell about the boot. What keeps its hypervisor from running is
            // read now and goes with the reason, so the user is told only what to fix.
            let (side, why) = if crate::start_failure::virtualization_off(&why) {
                let reading = self.launcher.host_virtualization();
                (
                    crate::start_failure::FailureSide::Host,
                    crate::host_virtualization::with_reading(&why, &reading),
                )
            } else if crate::start_failure::is_not_checked(&why) {
                // The host could not read the image's files to check them: nothing of the
                // image ran, and the same image starts once the host can read them.
                (crate::start_failure::FailureSide::Host, why)
            } else if crate::start_failure::is_not_verified(&why) {
                // The host refused the image before running it: the image is to blame, so an
                // update on trial is rolled back, as for one that fails to boot.
                (crate::start_failure::FailureSide::Guest, why)
            } else if crate::start_failure::is_image_problem(&why) {
                // The image does not bring a file its boot needs: no guest was made, but no host
                // boots it, so an update on trial is rolled back.
                (crate::start_failure::FailureSide::Guest, why)
            } else {
                (self.launcher.failure_side(), why)
            };
            // The launcher may have got part of the way; make sure nothing is left behind. A
            // guest it did start is stopped as any other.
            if self.launcher.can_power_off() {
                self.lifecycle.stopping();
                self.apply_acts();
                self.exit_notified = self.launcher.notify_exit(self.exit_notice());
                let limit = self.channel_send_limit();
                self.power_off(true, limit);
            }
            let _ = self.launcher.stop(self.config.stop_timeout);
            let reason = match side {
                crate::start_failure::FailureSide::Host => StopReason::HostFailed {
                    why,
                    diagnostics: None,
                },
                crate::start_failure::FailureSide::Guest => StopReason::GuestFailedToStart(why),
            };
            self.lifecycle.stopped();
            self.apply_acts_with(Some(reason));
            self.shared.start_failed.store(false, Ordering::SeqCst);
            return;
        }
        // The guest renders while it boots, before the agent connects, and the compositor
        // binds its sockets to this ID, so it is known from the moment the guest runs. The
        // graphics memory's window is known from then on too, for the renderer's first grant.
        *self
            .shared
            .graphics_window
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = self.launcher.graphics_window();
        self.shared.boot_runs(self.launcher.vm_id());
        // Its power HAL comes late in the boot, and says nothing of the boot itself.
        self.boots = true;
        self.shared.publish_power(GuestPower::Boots(true));
        let started = Instant::now();
        self.lifecycle.launched(started);
        eprintln!(
            "session: Android's kernel was started {} ms after that",
            (started - asked).as_millis()
        );
        // A new boot of Android: the root policy is read again and no app keeps a grace.
        if let Some((approval, _)) = &*self
            .shared
            .root_approval
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            approval.restart();
        }
        // So does a change of what the guest needs.
        self.prerequisite_told = false;
        // The guest's end comes as a notice when the launcher can give one; otherwise the
        // launcher is asked every so often.
        self.exit_told = false;
        self.exit_notified = self.launcher.notify_exit(self.exit_notice());
        // A listener that failed since the last start accepts again for this one.
        if std::mem::take(&mut self.accept_failed) {
            let _ = self.accept_retry.send(());
        }
        let deadline = started + self.config.connect_timeout;
        let mut ask_exit = true;
        loop {
            if ask_exit {
                ask_exit = false;
                if let Some(why) = self.launcher.exited() {
                    self.stop_exited_during_boot(why);
                    return;
                }
            }
            let now = Instant::now();
            if now >= deadline {
                let waited = now - started;
                // A guest that printed nothing in all that time never ran: its kernel was not
                // started (on ARM64 Windows, a firmware that found no kernel to load), which
                // says nothing about the image.
                match self.launcher.failure_side() {
                    crate::start_failure::FailureSide::Host => {
                        let why = never_ran(waited);
                        // The first such boot is tried once more at once, with the same image
                        // and no download: the guest's end is the event that starts the retry, and
                        // nobody sees a stop between the two. The second is reported.
                        self.retry_boot = !std::mem::replace(&mut self.silent_retried, true);
                        if self.retry_boot {
                            eprintln!("session: {why}; booting the same image once more");
                        }
                        self.stop_failed_start(|diagnostics| StopReason::HostFailed {
                            why,
                            diagnostics,
                        })
                    }
                    crate::start_failure::FailureSide::Guest => {
                        self.stop_failed_start(|diagnostics| StopReason::AgentDidNotConnect {
                            waited,
                            diagnostics,
                        })
                    }
                }
                return;
            }
            let wake = if self.exit_notified {
                deadline
            } else {
                deadline.min(now + BOOT_EXIT_POLL)
            };
            let command = match self.next_command(Some(wake)) {
                Ok(command) => command,
                Err(RecvTimeoutError::Timeout) => {
                    ask_exit = !self.exit_notified;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.shutting_down = true;
                    self.stop(StopReason::Requested);
                    return;
                }
            };
            match command {
                Command::GuestConnected(connection) => match self.take_connection(connection) {
                    Taken::Connected | Taken::Ended => return,
                    Taken::Refused => {}
                },
                Command::ListenerFailed(why) => {
                    self.accept_failed = true;
                    self.stop(StopReason::ListenerFailed(why));
                    return;
                }
                Command::GuestExited => ask_exit = true,
                command => {
                    if !self.handle_starting(command) {
                        return;
                    }
                }
            }
        }
    }

    /// Checks a connection on the control channel with the handshake, and makes it the
    /// running boot's channel when it is the guest's daemon.
    fn take_connection(&mut self, mut connection: Box<dyn Connection>) -> Taken {
        let Some(secret) = self.secret.as_ref() else {
            unreachable!("start() sets the secret before it listens");
        };
        match self.handshake.accept(connection.as_mut(), secret) {
            Ok(()) => {}
            Err(Refusal::NotTheGuest(why)) => {
                connection.close();
                eprintln!("control channel: refused a connection: {why}");
                return Taken::Refused;
            }
            Err(Refusal::Incompatible(why)) => {
                connection.close();
                self.stop(StopReason::HandshakeRejected(why));
                return Taken::Ended;
            }
            Err(Refusal::OtherRelease(why)) => {
                connection.close();
                self.stop(StopReason::GuestFromOtherRelease(why));
                return Taken::Ended;
            }
        }
        // The session's thread sends on a second handle while a thread of the channel's own
        // receives, so that thread waits with no time limit. Every transport gives both.
        let split = connection
            .try_clone_sender()
            .ok_or_else(|| {
                "this transport cannot send while another thread receives on it".to_string()
            })
            .and_then(|sender| {
                connection
                    .closer()
                    .map(|closer| (sender, closer))
                    .map_err(|error| error.to_string())
            });
        let (sender, closer) = match split {
            Ok(split) => split,
            Err(why) => {
                connection.close();
                self.stop(StopReason::ChannelLost(why));
                return Taken::Ended;
            }
        };
        self.channel_generation = self.channel_generation.wrapping_add(1);
        let (took, next) = mpsc::channel();
        let commands = self.own_commands.clone();
        let generation = self.channel_generation;
        let spawned = thread::Builder::new()
            .name("dsa-control-channel".into())
            .spawn(move || read_channel(connection, generation, commands, next));
        if let Err(error) = spawned {
            self.stop(StopReason::ChannelLost(format!(
                "the thread that receives on the control channel could not start: {error}"
            )));
            return Taken::Ended;
        }
        self.shared.set_sender(Some(sender));
        self.shared.set_channel_closer(Some(closer.clone()));
        self.channel = Some(Channel { closer, took });
        self.shared.boot_has_id(self.launcher.vm_id());
        // A new boot's daemon reads no log until it is asked; with readers waiting, it starts
        // with the newest records the boot has logged.
        let read = self
            .shared
            .logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stream()
            .on;
        if read {
            if let Some(Err(error)) = self.shared.send_log_stream(STREAM_TAIL) {
                eprintln!("control channel: a message to the guest did not go out: {error}");
            }
        }
        // The agent takes the screen to be on when it connects. The session stays Starting
        // until the guest says it is ready.
        self.lifecycle.daemon_connected(Instant::now());
        self.power_pending = false;
        self.host_memory_pending = false;
        // The control daemon takes every task to be shown until it is told.
        self.tasks_shown_pending = false;
        if let Some(task_ids) = self.tasks_shown.clone() {
            self.send_body(Body::TasksShown(control::TasksShown { task_ids }));
        }
        // The agent takes nothing to be waited for until it is told.
        self.graphics_waits_pending = false;
        if !self.graphics_waits.is_empty() {
            self.send_graphics_waits();
        }
        // The agent starts every task under the unified title bar until it is told which apps
        // start below it.
        self.caption_compat_pending = false;
        self.send_caption_compat();
        // Nor does it know the title bar's band at any density until it is told.
        self.caption_geometry_pending = false;
        self.send_caption_geometry();
        // A new boot's control daemon has no controller yet.
        self.system_pending = false;
        self.replay_gamepads();
        // A boot trusts none of the root certificates added on the host until its daemon is
        // told them, before any app reaches the network.
        let body = self.shared.host_certificates_body();
        self.send_body(body);
        // A HAL that found no host on a device port before the daemon connected tries again
        // when the daemon hears the host listens there.
        self.device_ports_pending.clear();
        for port in self.device_ports.clone() {
            self.send_body(Body::DevicePortListening(control::DevicePortListening {
                port,
            }));
        }
        self.ask_for_file_server();
        let links = self.launcher.prints_through_links();
        self.prints().set_links(links);
        Taken::Connected
    }

    /// Handles a request while starting. Returns false once the start was abandoned.
    fn handle_starting(&mut self, command: Command) -> bool {
        match command {
            Command::Start(_) => true,
            Command::Send(_, reply)
            | Command::Open(_, _, reply)
            | Command::Freeze(reply)
            | Command::Notification(_, reply)
            | Command::Background(_, reply) => {
                let _ = reply.send(Err(SessionError::NotActive(SessionState::Starting)));
                true
            }
            Command::WindowsShown(shown) => {
                self.set_shown(shown);
                true
            }
            Command::FreezeAfter(after) => {
                self.config.freeze_after = after;
                true
            }
            Command::Power(state) => {
                self.set_power(state);
                true
            }
            Command::Connection(connection) => {
                self.set_connection(connection);
                true
            }
            Command::Refresh(input) => {
                self.refresh_input(input);
                true
            }
            Command::HostMemoryLow(low) => {
                self.set_host_memory_low(low);
                true
            }
            Command::HostVolumeChanged => {
                self.host_volume_changed();
                true
            }
            Command::DevicePortListening(port) => {
                self.device_port_listening(port);
                true
            }
            Command::TasksShown(task_ids) => {
                self.set_tasks_shown(task_ids);
                true
            }
            Command::GraphicsWaits(process_ids) => {
                self.set_graphics_waits(process_ids);
                true
            }
            Command::CaptionCompat(packages) => {
                self.set_caption_compat(packages);
                true
            }
            Command::CaptionGeometry(geometry) => {
                self.set_caption_geometry(geometry);
                true
            }
            Command::System(input) => {
                self.system_input(input);
                true
            }
            Command::LinksInAndroid(on) => {
                self.set_links_in_android(on);
                true
            }
            Command::HostClipboard(text) => {
                self.host_clipboard(text);
                true
            }
            Command::ShareClipboard(on) => {
                self.share_clipboard(on);
                true
            }
            // No daemon is connected yet, so nothing in the guest waits to be written.
            Command::WidgetPressed(reply) | Command::HostSleep(reply) => {
                let _ = reply.send(());
                true
            }
            Command::TaskUsed(reply) => {
                let _ = reply.send(false);
                true
            }
            // A guest still connecting is told the clock once its agent is there.
            Command::HostWoke(wall_clock) => {
                self.lifecycle.forget_sleep();
                self.clock_pending = Some((wall_clock, Instant::now()));
                true
            }
            Command::HostClockSet(wall_clock) => {
                self.clock_pending = Some((wall_clock, Instant::now()));
                true
            }
            Command::Stop => {
                self.stop(StopReason::Requested);
                false
            }
            Command::Shutdown => {
                self.shutting_down = true;
                self.stop(StopReason::Requested);
                false
            }
            // The boot's own connection, its end and a failed listener are handled by the
            // wait in start(); a frame or a lost channel is from a boot already stopped.
            command => {
                self.not_running(command);
                true
            }
        }
    }

    /// Runs while the guest is up: acts on the agent's frames, on requests and on the
    /// lifecycle's deadlines. The thread sleeps in one place until one of them comes, and
    /// wakes for nothing else.
    fn serve(&mut self) {
        loop {
            self.ticked_at = Instant::now();
            if !self.tick_boot() {
                return;
            }
            self.tick_lifecycle();
            self.tick_refresh();
            self.tick_clock();
            self.offer_host_clipboard();
            self.tick_notifications();
            let deadline = self.next_deadline();
            let command = self.next_command(deadline);
            self.shared.turns.fetch_add(1, Ordering::SeqCst);
            match command {
                Ok(command) => {
                    if !self.handle_running(command) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.shutting_down = true;
                    self.stop(StopReason::Requested);
                    return;
                }
            }
        }
    }

    /// The control channel of the running boot was lost.
    fn channel_lost(&mut self, error: String) {
        // A guest that dies while it boots has its console to show for it.
        if matches!(self.state(), SessionState::Starting | SessionState::Stalled) {
            self.stop_exited_during_boot(format!(
                "the control channel was lost during boot: {error}"
            ));
            return;
        }
        // A guest that crashed takes its channel with it; the launcher may need a moment to
        // see that the guest ended or was reset.
        let deadline = Instant::now() + GONE_WAIT;
        let mut exited = self.launcher.exited();
        if self.exit_notified {
            // Its notice says when; what else comes meanwhile is handled after the stop.
            while exited.is_none() {
                match self
                    .commands
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    Ok(Command::GuestExited) => exited = self.launcher.exited(),
                    Ok(other) => self.deferred.push_back(other),
                    Err(_) => break,
                }
            }
        } else {
            // A launcher that gives no notice is asked until it says or the time is up.
            while exited.is_none() && Instant::now() < deadline {
                thread::sleep(POLL);
                exited = self.launcher.exited();
            }
        }
        self.stop_guest_gone(exited, Some(error));
    }

    /// The earliest moment one of the lifecycle's deadlines falls, if any does: what the
    /// `tick_*` functions act on once it has come. One that came before the last look was
    /// acted on then and stays behind until something changes, so it is left out.
    fn next_deadline(&self) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut at = |when: Option<Instant>| {
            if let Some(when) = when {
                next = Some(next.map_or(when, |next| next.min(when)));
            }
        };
        let fresh = |when: Option<Instant>| when.filter(|when| *when > self.ticked_at);
        let state = self.state();
        // tick_boot, which a frozen guest skips.
        if state != SessionState::Frozen {
            if !self.exit_notified {
                at(Some(self.next_exit_check));
            }
            // A notice is acted on at the look that follows each command.
            at(self.launcher.prerequisite_again());
            // A stall's detail is read again as the counts in it grow.
            if state == SessionState::Stalled {
                at(fresh(Some(self.next_diagnosis)));
            }
        }
        // The lifecycle's own: the boot's waits, which a frozen guest skips, and the screen's and
        // the freeze's, which wait while the host sleeps.
        at(self
            .lifecycle
            .next_deadline(self.ticked_at, &self.config.timing()));
        // tick_refresh.
        at(self
            .shared
            .live_resizes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .next_expiry());
        // tick_clock.
        let tracing = self
            .shared
            .clock_trace
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(ClockTrace::is_on);
        if tracing && state != SessionState::Frozen {
            at(Some(self.next_clock_probe));
        }
        // tick_notifications.
        at(self.notification_limit.next_due());
        next
    }

    /// The host volume that holds the guest's data changed: Android looks at its storage now, or
    /// when it thaws. Before it has booted it looks by itself.
    fn host_volume_changed(&mut self) {
        if !self.lifecycle.booted() {
            return;
        }
        if self.state() == SessionState::Frozen {
            self.disk_pending = true;
            return;
        }
        self.look_at_storage();
    }

    /// Has Android look at its storage's size and free space, which are the host volume's.
    fn look_at_storage(&mut self) {
        self.send_body(Body::GuestDiskSpaceQuery(control::GuestDiskSpaceQuery {}));
    }

    /// Android has booted: the launcher watches the host volume from now until the guest stops.
    fn watch_disk_volume(&mut self) {
        let commands = Mutex::new(self.own_commands.clone());
        self.launcher
            .watch_disk_volume(std::sync::Arc::new(move || {
                let _ = commands
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .send(Command::HostVolumeChanged);
            }));
    }

    /// Sends the guest's daemon a clock probe when one is due and the input trace is on. A
    /// frozen guest cannot answer, so it is not asked.
    fn tick_clock(&mut self) {
        let trace = self
            .shared
            .clock_trace
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(trace) = trace else {
            return;
        };
        let now = Instant::now();
        if !trace.is_on() || now < self.next_clock_probe || self.state() == SessionState::Frozen {
            return;
        }
        self.next_clock_probe = now + trace.interval;
        let host_sent_ns = trace.clock.now().as_nanos() as u64;
        self.send_body(Body::ClockProbe(control::ClockProbe { host_sent_ns }));
    }

    /// The guest's daemon answered a clock probe: logs the pairing.
    fn clock_answered(&mut self, answer: control::ClockAnswer) {
        let trace = self
            .shared
            .clock_trace
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(trace) = trace {
            trace.answered(
                Duration::from_nanos(answer.host_sent_ns),
                Duration::from_nanos(answer.guest_mono_ns),
            );
        }
    }

    /// Acts on one message from the guest. A message the host does not expect is dropped
    /// and logged; it never ends the session.
    fn received(&mut self, body: Option<Body>) {
        match body {
            Some(Body::Hello(_))
            | Some(Body::HelloAccepted(_))
            | Some(Body::HelloRejected(_))
            | Some(Body::AuthChallenge(_))
            | Some(Body::AuthProof(_)) => {
                eprintln!(
                    "control channel: dropping unexpected handshake message on active session"
                );
            }
            Some(Body::TaskUpdated(update)) => {
                // A task the host has not heard of gets a window now; an overlay has no window
                // the user sizes.
                if update.overlay.is_none() && !self.shared.has_task(update.task_id) {
                    self.window_opens((update.max_width, update.max_height));
                    self.shared
                        .memory_moment(crate::power::MemoryMoment::WindowOpened);
                }
                let bounds = update.bounds.unwrap_or_default();
                let orientation = match update.orientation() {
                    control::TaskOrientation::Portrait => TaskOrientation::Portrait,
                    control::TaskOrientation::Landscape => TaskOrientation::Landscape,
                    control::TaskOrientation::Unspecified => TaskOrientation::Unspecified,
                };
                let fullscreen_request = match update.fullscreen_request() {
                    control::FullScreenRequest::Explicit => FullScreenRequest::Explicit,
                    control::FullScreenRequest::BarsHidden => FullScreenRequest::BarsHidden,
                    control::FullScreenRequest::None => FullScreenRequest::None,
                };
                let status_bar = match update.status_bar_appearance() {
                    control::StatusBarAppearance::Light => StatusBarAppearance::Light,
                    control::StatusBarAppearance::Dark => StatusBarAppearance::Dark,
                    control::StatusBarAppearance::Unspecified => StatusBarAppearance::Unspecified,
                };
                self.shared.publish_task(TaskEvent::Updated(Task {
                    task_id: update.task_id,
                    bounds: Bounds {
                        left: bounds.left,
                        top: bounds.top,
                        right: bounds.right,
                        bottom: bounds.bottom,
                    },
                    package_name: update.package_name,
                    label: update.label,
                    focused: update.focused,
                    density_dpi: update.density_dpi,
                    max_width: update.max_width,
                    max_height: update.max_height,
                    min_width: update.min_width,
                    min_height: update.min_height,
                    status_bar,
                    status_bar_color: update.status_bar_color,
                    primary_color: update.primary_color,
                    orientation,
                    fullscreen_request,
                    picture_in_picture: update.picture_in_picture,
                    transparent_caption: update.transparent_caption,
                    caption_interactive: update
                        .caption_interactive
                        .iter()
                        .map(|rect| Bounds {
                            left: rect.left,
                            top: rect.top,
                            right: rect.right,
                            bottom: rect.bottom,
                        })
                        .collect(),
                    can_go_back: update.can_go_back,
                    handles_density_change: update.handles_density_change,
                    forced_density_available: update.forced_density_available,
                    overlay: update.overlay.map(|overlay| OverlayWindow {
                        window_type: overlay.window_type,
                        focusable: overlay.focusable,
                        touchable: overlay.touchable,
                        density_dpi: overlay.density_dpi,
                        owner_task_id: overlay.owner_task_id,
                        system_dialog: overlay.system_dialog,
                    }),
                    below_title_bar: update.below_title_bar,
                    title_bar_contract_forced: update.title_bar_contract_forced,
                    non_resizeable: update.non_resizeable,
                    uid: update.uid,
                }));
            }
            Some(Body::TaskRemoved(removed)) => {
                self.shared.publish_task(TaskEvent::Removed {
                    task_id: removed.task_id,
                });
                self.shared
                    .memory_moment(crate::power::MemoryMoment::WindowClosed);
            }
            Some(Body::TaskFrames(frames)) => {
                self.shared.publish_task(TaskEvent::Frames {
                    task_id: frames.task_id,
                    display_id: frames.display_id,
                });
            }
            Some(Body::AppInfo(app)) => {
                let app = AppInfo {
                    package_name: app.package_name,
                    label: app.label,
                    icon_png: app.icon_png,
                    caption_icon_png: app.caption_icon_png,
                    multiple_windows: app.multiple_windows,
                    ..Default::default()
                };
                // Before whoever opens the window hears of it, and asks for the app's program.
                if let Some(programs) = self.shared.app_programs() {
                    programs.window_described(&app);
                }
                self.shared.publish_task(TaskEvent::App(app));
            }
            Some(Body::InstalledApp(app)) => {
                self.shared.app_runs_as(&app);
                let app = AppInfo {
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
                    native_libraries: NativeLibraries::from_control(&app.native_libraries),
                    primary_abi: native_abi::checked_abi(&app.primary_abi),
                    shared_user_id: app.shared_user_id,
                    game: app.game,
                    ..Default::default()
                };
                if let Some(programs) = self.shared.app_programs() {
                    programs.listed(&app);
                }
                self.shared.describe_installed(app);
            }
            Some(Body::UnlistedAppIcon(icon)) => {
                if let Some(programs) = self.shared.app_programs() {
                    programs.unlisted_icon(&icon.package_name, icon.icon_png);
                }
            }
            Some(Body::InstalledApps(apps)) => {
                self.shared.programs_are_of(&apps);
                self.shared.publish_installed(&apps.package_names);
                self.shared.apps_with_ports_are(&apps);
                self.shared.apps_refreshed();
            }
            Some(Body::AppShortcuts(shortcuts)) => {
                let list = shortcuts
                    .shortcuts
                    .into_iter()
                    .map(shortcut_from_control)
                    .collect();
                self.shared.publish_shortcuts(&shortcuts.package_name, list);
            }
            Some(Body::PinShortcutRequest(request)) => {
                let Some(shortcut) = request.shortcut else {
                    eprintln!(
                        "apps: {} asked to pin a shortcut but gave none; it is ignored",
                        request.package_name
                    );
                    return;
                };
                self.shared
                    .publish_task(TaskEvent::PinShortcut(PinShortcutRequest {
                        request_id: request.request_id,
                        package_name: request.package_name,
                        app_label: request.app_label,
                        shortcut: shortcut_from_control(shortcut),
                    }));
            }
            Some(Body::ReinstallResult(result)) => self.guest_reinstall_result(result),
            Some(Body::NativeLibraryCrash(crash)) => self.native_library_crash(crash),
            Some(Body::UninstallResult(result)) => {
                let outcome = UninstallOutcome::from_control(&result);
                let waiting = self
                    .shared
                    .uninstalls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&result.request_id);
                match waiting {
                    Some(waiting) => {
                        let _ = waiting.send(outcome);
                    }
                    None => eprintln!(
                        "apps: dropped the agent's answer to uninstall request {}, which nobody \
                         waits for",
                        result.request_id
                    ),
                }
            }
            Some(Body::ImeCursor(cursor)) => {
                let rect = cursor.cursor.unwrap_or_default();
                self.shared.publish_task(TaskEvent::ImeCursor {
                    task_id: cursor.task_id,
                    cursor: ImeCursor {
                        left: rect.left,
                        top: rect.top,
                        right: rect.right,
                        bottom: rect.bottom,
                    },
                });
            }
            Some(Body::ImeEditor(editor)) => match ImeEditor::from_control(&editor) {
                Ok((task_id, editor)) => self
                    .shared
                    .publish_task(TaskEvent::ImeEditor { task_id, editor }),
                Err(why) => eprintln!(
                    "text input: dropped the agent's description of the editor in task {}: \
                     {why}",
                    editor.task_id
                ),
            },
            Some(Body::PointerCapture(capture)) => {
                self.shared.publish_task(TaskEvent::PointerCapture {
                    task_id: capture.task_id,
                    captured: capture.captured,
                })
            }
            Some(Body::GuestMemory(memory)) => {
                let memory = GuestMemory::from_control(memory);
                self.shared.set_guest_memory(Some((memory, Instant::now())));
                self.shared
                    .memory_moment(crate::power::MemoryMoment::GuestMemoryReport);
            }
            Some(Body::DeviceIdle(idle)) => self.guest_idle(idle.idle),
            Some(Body::DozeWakeEnded(_)) => self.done_in_doze(),
            Some(Body::GuestSleepReady(_)) => self.guest_sleep_ready(),
            Some(Body::OpenLink(link)) => self.guest_link(link.url),
            Some(Body::FileProgress(progress)) => self.shared.file_progress(progress),
            Some(Body::ClipboardText(clip)) => {
                self.guest_clipboard(clipboard::Clip::Text(clip.text))
            }
            Some(Body::ClipboardImage(piece)) => self.guest_clipboard_image(piece),
            Some(Body::GamepadRumble(rumble)) => self
                .shared
                .publish_rumble(GamepadRumble::from_control(&rumble)),
            Some(Body::Notification(notification)) => self.guest_notification(notification),
            Some(Body::NotificationRemoved(removed)) => {
                self.guest_notification_removed(removed.key)
            }
            Some(Body::BackgroundApp(app)) => match background::checked_app(app) {
                Ok(app) => self.publish_background(BackgroundEvent::App(app)),
                Err(why) => eprintln!("background apps: dropped one from the guest: {why}"),
            },
            Some(Body::BackgroundAppGone(gone)) => {
                self.publish_background(BackgroundEvent::AppRemoved {
                    package_name: gone.package_name,
                })
            }
            Some(Body::MediaSession(session)) => match background::checked_media(session) {
                Ok(session) => self.publish_background(BackgroundEvent::Media(session)),
                Err(why) => eprintln!("background apps: dropped a media session: {why}"),
            },
            Some(Body::MediaSessionGone(gone)) => {
                self.publish_background(BackgroundEvent::MediaRemoved {
                    package_name: gone.package_name,
                })
            }
            Some(Body::AppAudio(list)) => self
                .shared
                .app_audio
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .apply(app_audio::checked_streams(
                    list,
                    crate::background::valid_package,
                )),
            Some(Body::InstallProgress(progress)) => self.shared.install_event(
                progress.transfer_id,
                InstallEvent::Progress(progress.received),
            ),
            Some(Body::ArmTranslationState(state)) => self.shared.arm_translation_event(state),
            Some(Body::AdbKeyInPlace(answer)) => {
                let waiting = self
                    .shared
                    .adb_key
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(waiting) = waiting.as_ref() {
                    let _ = waiting.send(answer);
                }
            }
            Some(Body::GappsState(state)) => self.shared.gapps_event(state),
            Some(Body::AddonImagePart(part)) => self.shared.addon_image_event(part),
            Some(Body::GoogleDeviceId(id)) => self.shared.device_id_event(id.id),
            Some(Body::DataChecked(data)) => {
                if let Some(first) = self.shared.first_boot() {
                    first.checked(data.file_system, data.apps, &data.problem);
                }
            }
            Some(Body::InstallResult(result)) => self.shared.install_event(
                result.transfer_id,
                InstallEvent::Done(InstallOutcome::from_control(&result)),
            ),
            Some(Body::WidgetProviders(list)) => self.guest_widget_providers(list),
            Some(Body::WidgetPreviews(list)) => self.guest_widget_previews(list),
            Some(Body::WidgetAdded(added)) => self.shared.widget_answer(
                added.request_id,
                WidgetAnswer::Added(if added.widget_id > 0 {
                    Ok(added.widget_id)
                } else if added.error.trim().is_empty() {
                    Err("Android did not place the widget".into())
                } else {
                    Err(added.error.chars().take(512).collect())
                }),
            ),
            Some(Body::WidgetReconfigured(answer)) => self.shared.widget_answer(
                answer.request_id,
                WidgetAnswer::Reconfigured(if answer.finished {
                    Ok(())
                } else if answer.error.trim().is_empty() {
                    Err("the widget's settings were closed without a change".into())
                } else {
                    Err(answer.error.chars().take(512).collect())
                }),
            ),
            Some(Body::WidgetUpdated(updated)) => self.guest_widget(updated),
            Some(Body::WidgetList(list)) => self.guest_widget_list(list.widget_ids),
            Some(Body::PackageState(state)) => {
                let installed = InstalledPackage::from_control(&state);
                let queries = self
                    .shared
                    .package_queries
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match queries.get(&state.request_id) {
                    Some(waiting) => {
                        let _ = waiting.send(installed);
                    }
                    None => eprintln!(
                        "packages: dropped the agent's answer to question {}, which nobody \
                         waits for",
                        state.request_id
                    ),
                }
            }
            Some(Body::DragOffer(offer)) => {
                let waiting = self
                    .shared
                    .drag_offers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&offer.request_id);
                let late = match waiting {
                    Some(waiting) => waiting.send(offer).err().map(|e| e.0),
                    None => Some(offer),
                };
                // Nobody waits for this offer any more, so the drag is over on the host: the
                // guest gives its access back now rather than holding it.
                if let Some(late) = late {
                    if late.drag_id != 0 {
                        eprintln!(
                            "drag: Android offered drag {} after the host stopped asking; ending it",
                            late.drag_id
                        );
                        self.send_body(Body::DragEnd(control::DragEnd {
                            drag_id: late.drag_id,
                            dropped: false,
                        }));
                    }
                }
            }
            Some(Body::DragData(data)) => {
                let waiting = self
                    .shared
                    .drag_reads
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&data.request_id);
                if let Some(waiting) = waiting {
                    let _ = waiting.send(data);
                }
            }
            Some(Body::WidgetFrame(frame)) => self.guest_widget_frame(frame),
            Some(Body::GuestBoot(boot)) => self.guest_boot(boot),
            Some(Body::ClockAnswer(answer)) => self.clock_answered(answer),
            Some(Body::AgentConnected(_)) => {
                eprintln!("control channel: dropping a message that stops at the guest's daemon");
            }
            Some(Body::AccessibilityTree(tree)) => {
                let target = AccessibilityTarget::of(tree.task_id, tree.widget_id);
                match TreeUpdate::from_control(tree) {
                    Ok(update) => self
                        .shared
                        .publish_accessibility(target, GuestAccessibility::Tree(update)),
                    Err(why) => {
                        eprintln!("accessibility: dropped the guest's tree of {target}: {why}")
                    }
                }
            }
            Some(Body::AccessibilityActionResult(result)) => {
                let target = AccessibilityTarget::of(result.task_id, result.widget_id);
                self.shared.publish_accessibility(
                    target,
                    GuestAccessibility::ActionResult(ActionResult::from_control(
                        result,
                        crate::IDENTITY.guest,
                    )),
                );
            }
            Some(Body::AccessibilityAnnouncement(announcement)) => {
                // An announcement comes from an app, so it is always about a task.
                let target = AccessibilityTarget::Task(announcement.task_id);
                self.shared.publish_accessibility(
                    target,
                    GuestAccessibility::Announcement(
                        crate::accessibility::Announcement::from_control(announcement),
                    ),
                );
            }
            Some(Body::PrintJob(job)) => {
                let step = self.prints().start(job);
                self.print_step(step);
            }
            Some(Body::PrintDocument(document)) => {
                let step = self.prints().document(document);
                self.print_step(step);
            }
            Some(Body::PrintJobChunk(chunk)) => {
                let step = self.prints().chunk(chunk);
                self.print_step(step);
            }
            Some(Body::PrintLayoutFailed(failed)) => {
                let step = self.prints().layout_failed(failed);
                self.print_step(step);
            }
            Some(Body::PrintJobCancel(cancel)) => {
                let step = self.prints().cancel(cancel.job_id);
                self.print_step(step);
            }
            Some(Body::GeocodeRequest(request)) => self.geocode_request(request),
            Some(Body::ShareToHost(share)) => self.share_to_host(share),
            Some(Body::PowerHint(hint)) => match PowerHint::from_control(&hint) {
                Ok(hint) => self.shared.publish_power(GuestPower::Hint(hint)),
                Err(why) => eprintln!("power: dropped a hint from the guest: {why}"),
            },
            Some(Body::LocationRequest(request)) => {
                self.shared.set_location(Wanted::from_control(&request))
            }
            Some(Body::SuRequest(request)) => self.su_request(request),
            // One that has no connection is refused here; the others say their end on theirs.
            Some(Body::ShellExited(refused)) => self
                .shared
                .shells
                .opened(refused.shell_id, Err(refused.error)),
            Some(Body::ShellOutput(_)) | Some(Body::ShellInputTaken(_)) => {
                eprintln!(
                    "control channel: dropping a shell's word, which has a connection of its own"
                );
            }
            Some(Body::UserAuthRequest(request)) => self.user_auth_request(request),
            Some(Body::InstallCheck(check)) => self.install_check(check),
            Some(
                body @ (Body::BackupUpload(_)
                | Body::BackupCommit(_)
                | Body::BackupDiscard(_)
                | Body::BackupClear(_)
                | Body::BackupQuery(_)
                | Body::BackupFetch(_)
                | Body::BackupRunResult(_)
                | Body::PasskeyRequest(_)
                | Body::HostLockRequest(_)),
            ) => {
                let (shared, commands) = (Arc::clone(&self.shared), self.own_commands.clone());
                let reply = move |body| send_quietly(&shared, &commands, body);
                if !self.shared.host_services_message(body, reply) {
                    eprintln!("control channel: dropping a message no host service takes");
                }
            }
            Some(Body::KeymintRootKeyRequest(_)) => {
                eprintln!(
                    "control channel: dropping a request for the KeyMint root key, which belongs \
                     on the KeyMint port"
                );
            }
            Some(Body::DnsQuery(_) | Body::DnsAnswer(_)) => {
                eprintln!("control channel: dropping a DNS message, which no guest of this host sends");
            }
            Some(
                body @ (Body::ListSpeechVoices(_)
                | Body::SpeakText(_)
                | Body::StopSpeaking(_)
                | Body::StartRecognition(_)
                | Body::StopRecognition(_)
                | Body::CancelRecognition(_)
                | Body::CheckSpelling(_)),
            ) => {
                let replies = self.shared.language().from_guest(body);
                for reply in replies {
                    self.send_body(reply);
                }
            }
            Some(Body::SpeechVoices(_))
            | Some(Body::SpeechAudio(_))
            | Some(Body::SpeechDone(_))
            | Some(Body::RecognitionEvent(_))
            | Some(Body::SpellingResult(_)) => {
                eprintln!(
                    "control channel: dropping a speech or spelling answer only the host sends"
                );
            }
            Some(Body::ScreenState(_))
            | Some(Body::TasksShown(_))
            | Some(Body::GraphicsWaits(_))
            | Some(Body::PowerState(_))
            | Some(Body::HostConnection(_))
            | Some(Body::DisplayRefresh(_))
            | Some(Body::DisplaySize(_))
            | Some(Body::DisplayVsync(_))
            | Some(Body::HostMemory(_))
            | Some(Body::DevicePortListening(_))
            | Some(Body::PowerOff(_))
            | Some(Body::GuestDiskSpaceQuery(_))
            // What a guest told a host that gave it memory of a fixed size: Android's memory is
            // that of its processes, which the host's system gives and takes itself.
            | Some(Body::GuestMemoryPressure(_))
            // What a guest answers whose kernel does not ask the host itself.
            | Some(Body::GuestDiskSpace(_))
            | Some(Body::GuestDiskRoom(_))
            | Some(Body::HostSleep(_))
            | Some(Body::CloseTask(_))
            | Some(Body::LaunchApp(_))
            | Some(Body::ResizeTask(_))
            | Some(Body::RequestTaskFrame(_))
            | Some(Body::SetTaskDensity(_))
            | Some(Body::SetOverlayDensity(_))
            | Some(Body::LaunchPlacement(_))
            | Some(Body::CaptionCompat(_))
            | Some(Body::CaptionGeometry(_))
            | Some(Body::SetTaskCaption(_))
            | Some(Body::SetTaskFullScreen(_))
            | Some(Body::SetTaskReturnSize(_))
            | Some(Body::SetTaskTurnSize(_))
            | Some(Body::PointerEvent(_))
            | Some(Body::KeyEvent(_))
            | Some(Body::ImeComposition(_))
            | Some(Body::ImeCommit(_))
            | Some(Body::ImeDeleteSurrounding(_))
            | Some(Body::ImeSetSelection(_))
            | Some(Body::ImeSetComposingRegion(_))
            | Some(Body::CapturedPointer(_))
            | Some(Body::LinkHandling(_))
            | Some(Body::OpenFile(_))
            | Some(Body::FileChunk(_))
            | Some(Body::ClipboardSharing(_))
            | Some(Body::DeveloperMode(_))
            | Some(Body::AdbKey(_))
            | Some(Body::FileSharing(_))
            | Some(Body::DragOut(_))
            | Some(Body::DragRead(_))
            | Some(Body::DragEnd(_))
            | Some(Body::ArmTranslationRemove(_))
            | Some(Body::ArmTranslationQuery(_))
            | Some(Body::GappsRemove(_))
            | Some(Body::AddonImageRead(_))
            | Some(Body::GappsQuery(_))
            | Some(Body::GoogleDeviceIdQuery(_))
            | Some(Body::CheckData(_))
            | Some(Body::NotificationClicked(_))
            | Some(Body::NotificationDismissed(_))
            | Some(Body::NotificationButtonClicked(_))
            | Some(Body::BackgroundAppAction(_))
            | Some(Body::MediaControl(_))
            | Some(Body::InstallApk(_))
            | Some(Body::ApkChunk(_))
            | Some(Body::CancelInstall(_))
            | Some(Body::PrintJobResult(_))
            | Some(Body::PrintLayout(_))
            | Some(Body::GeocodeResult(_))
            | Some(Body::ShareResult(_))
            | Some(Body::QueryPackage(_))
            | Some(Body::UninstallApp(_))
            | Some(Body::ReinstallApp(_))
            | Some(Body::RefreshApps(_))
            | Some(Body::OpenAppSettings(_))
            | Some(Body::RequestGuestMemory(_))
            | Some(Body::StopApp(_))
            | Some(Body::LaunchShortcut(_))
            | Some(Body::PinShortcutAnswer(_))
            | Some(Body::ListWidgetProviders(_))
            | Some(Body::GetWidgetPreviews(_))
            | Some(Body::AddWidget(_))
            | Some(Body::RemoveWidget(_))
            | Some(Body::ReconfigureWidget(_))
            | Some(Body::ResizeWidget(_))
            | Some(Body::WidgetPointer(_))
            | Some(Body::AccessibilityWatch(_))
            | Some(Body::AccessibilityListening(_))
            | Some(Body::AccessibilityAction(_))
            | Some(Body::LogStream(_))
            | Some(Body::LogDump(_))
            | Some(Body::CollectDiagnostics(_))
            | Some(Body::ClockProbe(_))
            | Some(Body::RootElevationConfig(_))
            | Some(Body::SuDecision(_))
            | Some(Body::InstallVerdict(_))
            | Some(Body::InstallPolicyState(_))
            | Some(Body::AudioOutputOpen(_))
            | Some(Body::AudioOutputReady(_))
            | Some(Body::AudioPcm(_))
            | Some(Body::AudioOutputControl(_))
            | Some(Body::AudioInputOpen(_))
            | Some(Body::AudioInputOpened(_))
            | Some(Body::AudioLayoutWatch(_))
            | Some(Body::AudioOutputLayout(_))
            | Some(Body::VideoCapabilities(_))
            | Some(Body::VideoDecoderOpen(_))
            | Some(Body::VideoDecoderOpened(_))
            | Some(Body::VideoPacket(_))
            | Some(Body::VideoFrame(_))
            | Some(Body::VideoFlush(_))
            | Some(Body::VideoFlushed(_))
            | Some(Body::VideoError(_))
            | Some(Body::VideoSlotReturned(_))
            | Some(Body::GuestSharedMemory(_))
            | Some(Body::LocationStatus(_))
            | Some(Body::LocationFix(_))
            | Some(Body::SystemSettings(_))
            | Some(Body::DeviceName(_))
            | Some(Body::GamepadConnected(_))
            | Some(Body::GamepadDisconnected(_))
            | Some(Body::GamepadState(_))
            | Some(Body::BackupAnswer(_))
            | Some(Body::BackupContents(_))
            | Some(Body::BackupFetchData(_))
            | Some(Body::BackupRun(_))
            | Some(Body::BackupRestore(_))
            | Some(Body::PasskeyResponse(_))
            | Some(Body::HostLock(_))
            | Some(Body::UserAuthResult(_))
            | Some(Body::FingerprintTouch(_))
            | Some(Body::KeymintRootKey(_))
            | Some(Body::BackupSetting(_))
            | Some(Body::HostCertificates(_))
            | Some(Body::SetAppVolume(_)) => {
                eprintln!("control channel: dropping a request only the host sends");
            }
            Some(
                body @ (Body::BluetoothUse(_)
                | Body::BluetoothScan(_)
                | Body::BluetoothConnect(_)
                | Body::BluetoothDisconnect(_)
                | Body::BluetoothGattRead(_)
                | Body::BluetoothGattWrite(_)
                | Body::BluetoothRfcommOpen(_)
                | Body::BluetoothRfcommData(_)
                | Body::BluetoothRfcommClose(_)
                | Body::BluetoothPair(_)
                | Body::BluetoothNameRequest(_)
                | Body::BluetoothConnectCancel(_)
                | Body::BluetoothAdvertise(_)
                | Body::BluetoothServe(_)
                | Body::BluetoothCentralAnswer(_)
                | Body::BluetoothServerNotify(_)
                | Body::BluetoothLinkParameters(_)),
            ) => {
                let replies = self.shared.bluetooth().from_guest(body);
                for reply in replies {
                    self.send_body(reply);
                }
            }
            Some(Body::HostBluetoothAdapter(_))
            | Some(Body::BluetoothAdvertisement(_))
            | Some(Body::BluetoothFound(_))
            | Some(Body::BluetoothConnected(_))
            | Some(Body::BluetoothLinkLost(_))
            | Some(Body::BluetoothGattResult(_))
            | Some(Body::BluetoothGattValue(_))
            | Some(Body::BluetoothRfcommOpened(_))
            | Some(Body::BluetoothPaired(_))
            | Some(Body::BluetoothName(_))
            | Some(Body::BluetoothCentralRequest(_))
            | Some(Body::BluetoothCentralGone(_))
            | Some(Body::BluetoothServerNotified(_)) => {
                eprintln!("control channel: dropping a Bluetooth message only the host sends");
            }
            Some(
                body @ (Body::CellularListening(_)
                | Body::CellularAcknowledge(_)
                | Body::CellularRoom(_)
                | Body::CellularSend(_)),
            ) => {
                // A guest whose host lends no modem was started without a radio HAL.
                if let Some(cellular) = self.shared.cellular() {
                    cellular.heard(&body);
                }
            }
            Some(Body::HostCellular(_))
            | Some(Body::CellularReceived(_))
            | Some(Body::CellularSent(_)) => {
                eprintln!("control channel: dropping a modem's message only the host sends");
            }
            Some(Body::ShellOpen(_))
            | Some(Body::ShellInput(_))
            | Some(Body::ShellResize(_))
            | Some(Body::ShellClose(_)) => {
                eprintln!("control channel: dropping a shell message only the host sends");
            }
            Some(Body::SensorList(_))
            | Some(Body::SensorActivate(_))
            | Some(Body::SensorReadings(_)) => {
                eprintln!(
                    "control channel: dropping a sensor message, which belongs on the sensor port"
                );
            }
            Some(Body::CameraList(_))
            | Some(Body::CameraOpen(_))
            | Some(Body::CameraOpened(_))
            | Some(Body::CameraFrame(_))
            | Some(Body::CameraStop(_))
            | Some(Body::CameraStill(_))
            | Some(Body::CameraStillTaken(_))
            | Some(Body::CameraError(_)) => {
                eprintln!(
                    "control channel: dropping a camera message, which belongs on the camera port"
                );
            }
            Some(Body::LogRecords(_))
            | Some(Body::DiagnosticsFile(_))
            | Some(Body::DiagnosticsDone(_)) => {
                eprintln!("control channel: dropping a log message, which belongs on the log port");
            }
            None => {
                eprintln!("control channel: dropping message with unknown body");
            }
        }
    }

    fn stop(&mut self, reason: StopReason) {
        self.stop_asked = reason == StopReason::Requested;
        self.stop_with(|_| reason);
    }

    /// Stops a guest whose start failed, and reports `reason` with the launcher's
    /// diagnostics. They are asked for once the guest is gone, so they cover all of its
    /// output.
    /// Stops a guest that ended during boot, as a host-side failure when the launcher says the
    /// guest never ran.
    fn stop_exited_during_boot(&mut self, why: String) {
        match self.launcher.failure_side() {
            crate::start_failure::FailureSide::Host => {
                self.stop_failed_start(|diagnostics| StopReason::HostFailed { why, diagnostics })
            }
            crate::start_failure::FailureSide::Guest => {
                self.stop_failed_start(|diagnostics| StopReason::GuestExited { why, diagnostics })
            }
        }
    }

    /// Stops a guest that ended by itself (`exited`, the launcher's account of it) or whose
    /// control channel was lost (`lost`) while it ran. When its console shows a kernel crash
    /// it is reported as one, with the console around it; otherwise as the guest ending, with
    /// the launcher's diagnostics, or as the lost channel.
    ///
    /// A guest that ended before it finished booting, after its agent had connected, is still
    /// a failed start: the launcher says which side it failed on, as for a guest that ended
    /// before its agent connected. The process that runs the guest can die under a guest at any
    /// point of its boot, and that says nothing about the image it was booting.
    fn stop_guest_gone(&mut self, exited: Option<String>, lost: Option<String>) {
        self.stop_asked = false;
        let was_up = matches!(self.state(), SessionState::Active | SessionState::Frozen);
        self.start_again = exited.is_some() && self.launcher.starts_again(was_up);
        if exited.is_some()
            && matches!(self.state(), SessionState::Starting | SessionState::Stalled)
            && self.launcher.failure_side() == crate::start_failure::FailureSide::Host
        {
            let why = exited.unwrap_or_default();
            self.stop_failed_start(|diagnostics| StopReason::HostFailed { why, diagnostics });
            return;
        }
        self.stop_with(move |launcher| {
            let diagnostics = launcher.diagnostics();
            let console = launcher.crash_console();
            let crash = console
                .as_deref()
                .or(diagnostics.as_deref())
                .and_then(crate::guest_crash::summary)
                // A launcher that kept the console of a crash saw the guest reset even when the
                // console does not say why.
                .or_else(|| {
                    console
                        .as_ref()
                        .map(|_| "Android restarted by itself".to_string())
                });
            if let Some(why) = crash {
                eprintln!("lifecycle: Android crashed ({why}); it starts again when asked");
                let diagnostics = match (console, diagnostics) {
                    (Some(console), Some(rest)) => Some(format!(
                        "the guest's console at the crash:\n{console}\n{rest}"
                    )),
                    (Some(console), None) => {
                        Some(format!("the guest's console at the crash:\n{console}"))
                    }
                    (None, rest) => rest,
                };
                return StopReason::GuestCrashed { why, diagnostics };
            }
            match (exited, lost) {
                (Some(why), _) => StopReason::GuestExited { why, diagnostics },
                (None, lost) => StopReason::ChannelLost(lost.unwrap_or_default()),
            }
        });
    }

    fn stop_failed_start(&mut self, reason: impl FnOnce(Option<String>) -> StopReason) {
        self.stop_asked = false;
        self.stop_with(|launcher| reason(launcher.diagnostics()));
    }

    fn stop_with(&mut self, reason: impl FnOnce(&mut dyn GuestLauncher) -> StopReason) {
        // A frozen guest cannot shut down in an orderly way; it is let run first.
        let mut runs = true;
        if self.state() == SessionState::Frozen {
            if let Err(why) = self.launcher.thaw() {
                eprintln!("lifecycle: the frozen guest was not resumed before stopping: {why}");
                runs = false;
            }
        }
        // From here on nothing of the guest's may hold the stop up, so a send that it does not
        // take is ended before long.
        let limit = self.channel_send_limit();
        self.shared.set_problem(None);
        self.lifecycle.stopping();
        self.apply_acts();
        // The guest's tasks end with it, so their windows close even when it died.
        self.shared.clear_tasks();
        // So do its print jobs.
        self.end_print_jobs();
        // And the shells it was asked for; those that were open hear it from their connections.
        self.shared.shells.guest_stopped();
        // And its shares: an outcome that comes later is for no share the next guest has.
        self.shared
            .open_shares
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        // So do its notifications.
        self.clear_notifications();
        // And its background apps and media sessions.
        self.shared
            .background
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        // And its outputs of sound.
        self.shared
            .app_audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        // And the modes and boosts its power HAL asked for.
        self.shared.publish_power(GuestPower::Stopped);
        // And its wish for the host's location, so the host's location service stops.
        self.shared.set_location(Wanted::NONE);
        // And its backups, restores and passkey ceremonies under way.
        self.shared.host_services_gone();
        // And what it asked of the host's speech and spelling.
        self.shared.language().guest_gone();
        // And its Bluetooth, so the host lets go of what it ran for it.
        self.shared.bluetooth().guest_gone();
        // And the messages of the computer's modem, which wait for the next one.
        self.shared.cellular_gone();
        self.shared.set_guest_memory(None);
        // A dump or diagnostics under way gets no more from this guest.
        self.shared
            .logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .guest_gone("Android stopped");
        *self
            .shared
            .boot_secret
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.shared.root_elevation_boot(false);
        // The guest stays known to the programs that draw and play for it until it has ended: an
        // Android whose screen went away while it shuts down would start again instead.
        self.power_off(runs, limit);
        self.shared.boot_ended();
        match self.launcher.stop(self.config.stop_timeout) {
            Ok(()) => {
                let reason = reason(self.launcher.as_mut());
                let again = std::mem::take(&mut self.start_again);
                if std::mem::take(&mut self.retry_boot) {
                    self.start("a boot whose guest never ran, tried once more");
                } else if again {
                    self.start(
                        "a program of Android's that was ended in the middle of the kernel's work",
                    );
                } else {
                    self.lifecycle.stopped();
                    self.apply_acts_with(Some(reason));
                }
            }
            Err(why) => {
                self.retry_boot = false;
                self.start_again = false;
                self.lifecycle.stopping();
                self.apply_acts_with(Some(StopReason::StopFailed(why)));
            }
        }
    }
}
