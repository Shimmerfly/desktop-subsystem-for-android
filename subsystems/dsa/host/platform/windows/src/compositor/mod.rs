//! The DSA Window Manager (`dsa-wm`): the user-session compositor for Windows.
//!
//! Runs in the user session. The graphics renderer runs in a process of its own
//! (`dsa-gfx.exe`, see `crate::renderer`), which the window manager starts and starts again
//! when it ends: the window manager takes the guest's graphics streams on the guest kernel's
//! pipes and hands each to it. A compositor can also serve the streams itself through a
//! [`GraphicsRenderer`], as the tests do.
//!
//! It owns no window. Each guest app task is shown in a native window of the app's own window
//! host, a small program named and drawn as the app (see `crate::app_window`). The window
//! manager watches the guest's tasks through the service's local API ([`tasks`]), starts
//! each app's window host and tells it which windows to open ([`hosts`]), and has the
//! renderer copy each task's frames, on the GPU, into a texture the window host shows
//! ([`frames`], [`present`]). When the user closes a window, the guest is asked to end its
//! task. The mouse, touch and pen input in a window goes from the window host to the service
//! itself, without passing through the window manager. While no task window is open, it gives
//! back the memory it is not using ([`trim`]). It also carries the text clipboard between
//! the user and their Android ([`clipboard`]), since the service cannot reach the user's
//! clipboard, and opens the web links apps in Android open in the user's default browser
//! ([`links`]). It shows the notifications of the user's Android as toasts, and passes the
//! user's dismissals back ([`notifications`]). It shows the widgets the user placed on the
//! desktop, each in a borderless window of its own on the desktop ([`widgets`]). It prints the documents apps in Android print on the user's
//! printers, through the Windows print dialog ([`print`]). It answers the address lookups of
//! the apps in Android ([`geocode`]), and shows what they share with the PC in Windows' share
//! window ([`share`]). It answers the text-to-speech engine, speech
//! recognition service and spell checker of the user's Android with Windows' own
//! ([`language`]). It lends the computer's Bluetooth to the apps in the user's Android while
//! they use it ([`bluetooth`]).

pub mod adapter;
pub mod background;
pub mod bluetooth;
pub mod clipboard;
pub mod committed;
pub mod memory_kinds;
pub use dsx_window::compositor::device_recovery;
// The Windows calls behind the render GPU choice, in the shared device layer.
pub use dsx_hal::gamepads::host::game_input;
pub use dsx_hal::render_gpu::host as display_gpu;
pub use dsx_window::compositor::frame_section;
pub use dsx_window::compositor::frames;
pub use dsx_window::compositor::{fluent, fluent_dialog, fluent_menu};
pub mod gamepads;
pub mod geocode;
pub use dsx_window::compositor::gpu;
pub mod gpu_counters;
pub mod graphics_notice;
pub mod hosts;
mod kernel_graphics;
pub mod language;
mod lent_graphics;
pub mod links;
pub mod location;
pub mod log;
pub mod notifications;
pub use dsx_window::compositor::occlusion;
pub mod passkeys;
pub mod pin_shortcuts;
pub mod present;
pub mod print;
pub use dsx_hal::gamepads::host::raw_input;
pub mod share;
pub mod shutdown;
pub use dsx_window::compositor::surfaces;
pub use dsx_window::single_instance;
pub mod system_settings;
pub mod tasks;
pub mod touch_gestures;
pub mod trim;
pub mod widget_automation;
pub use dsx_window::compositor::{widget_card, widget_menu};
pub mod widgets;
pub mod window_marks;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::accept_wait::accept_until_stopped;
use dsa_host_core::android_presence::SharedPresence;
use dsa_host_core::compositor::frame_stall::{
    restart_in_background, SharedConnector, Stall, StallNotice,
};
use dsa_host_core::compositor::resize_queue::DrawnFrames;
use dsa_host_core::compositor::{
    GraphicsRenderer, GraphicsStreamKind, StreamTracker, GRAPHICS_COMMAND_PORT,
    GRAPHICS_PROCESS_PIPE_PORT,
};
use dsa_host_core::host_api::{HostApiClient, StatusNews};
use dsa_host_core::memory::{IdleTrim, IDLE_TRIM_DELAY};
use dsa_host_core::session::SessionState;
use dsa_transport::local::PeerIgnoringListener;
use dsa_transport::{Connector, Listener, Stop};

use self::adapter::DisplayPresenter;
use self::hosts::{HostLauncher, ManagerEvent};
use self::log::{note, CompositorLogger};
use dsx_window::compositor::manager_start::{
    start_manager, ManagerFrames, ManagerStart, StartedManager,
};
/// The named mutex in the session namespace that keeps one DSA window manager per session.
pub const DEFAULT_MUTEX_NAME: &str = r"Local\DSA_Compositor_SingleInstance";
use crate::app_programs::window::{ProgramLauncher, ServicePrograms};
use crate::guest_address::{self, GuestAddress};
use crate::guest_listener::{BindFn, GuestBoundListener, GuestSlot};
use crate::pipe::{current_user_only_sddl, NamedPipeConnector, NamedPipeListener};
use crate::start_menu::StartMenuSetup;
use dsa_host_core::device_names as device;
use dsa_host_core::tasks::{AppInfo, TaskEvent, TaskRequest};

/// How long the window manager waits for the service's answer when it reads the settings it
/// follows.
const SETTINGS_ANSWER: Duration = Duration::from_secs(5);

/// Configuration for the user-session compositor.
#[derive(Debug, Clone)]
pub struct CompositorConfig {
    /// Local API named pipe name.
    pub pipe_name: String,
    /// The command stream's number the renderer's start names (5566).
    pub command_port: u32,
    /// The process pipe's number the renderer's start names (5567).
    pub process_pipe_port: u32,
    /// Named mutex for single-instance per session enforcement.
    pub mutex_name: String,
    /// Optional log folder (defaults to `%LOCALAPPDATA%\DSA\logs`).
    pub log_dir: Option<PathBuf>,
}

impl Default for CompositorConfig {
    fn default() -> Self {
        CompositorConfig {
            pipe_name: crate::host_config::DEFAULT_PIPE_NAME.into(),
            command_port: GRAPHICS_COMMAND_PORT,
            process_pipe_port: GRAPHICS_PROCESS_PIPE_PORT,
            mutex_name: DEFAULT_MUTEX_NAME.into(),
            log_dir: None,
        }
    }
}

/// The Windows user-session compositor.
pub struct Compositor {
    renderer: Arc<dyn GraphicsRenderer>,
    tracker: Arc<StreamTracker>,
    vm_id_slot: GuestSlot,
    local_api_connector: Box<dyn Fn() -> Box<dyn Connector> + Send>,
    bind_command: Option<BindFn>,
    bind_process_pipe: Option<BindFn>,
    /// Set when a widget's window was removed, so the idle trim gives back the memory that freed.
    trim_let_go: Arc<AtomicBool>,
    /// Rings the idle trim where what it follows changes: a task, the windows shown or the
    /// windows that exist.
    trim_wake: Arc<dsa_host_core::queue::Bells>,
    logger: Option<Arc<CompositorLogger>>,
    /// What copies each display's frames into the task windows, when there is one.
    presenter: Option<Arc<dyn DisplayPresenter>>,
    /// Whether Android runs, fed from the service's status by the monitor thread: the
    /// renderer and the task windows' Direct3D devices are kept only while it does.
    presence: Option<Arc<SharedPresence>>,
    /// Opens where the app window hosts connect.
    host_listener: Option<HostListenerFn>,
    /// Starts each app's window host.
    launcher: Option<Box<dyn HostLauncher<AppInfo>>>,
    windows: Arc<Mutex<Vec<i32>>>,
    /// Rung after `windows` and the frames' routes are set ([`Compositor::ring_when_listed`]).
    windows_listed: Arc<dsa_host_core::queue::Bells>,
    /// Rung after the window manager noted a GPU reset ([`Compositor::ring_when_gpu_reset_seen`]).
    gpu_resets_seen: Arc<dsa_host_core::queue::Bells>,
    /// Told of each size a task window reported ([`Compositor::with_window_sized`]).
    window_sized: Option<hosts::WindowSized>,
    /// Where the apps' Start menu shortcuts go, when they are kept.
    start_menu: Option<StartMenuSetup>,
    /// What opens the web links the user's Android opens, when they are followed.
    link_opener: Option<Box<dyn links::LinkOpener>>,
    /// Whether the user's clipboard is shared with their Android.
    share_clipboard: bool,
    /// Whether the notifications of the user's Android are shown as toasts.
    show_notifications: bool,
    /// Whether the widgets of the user's Android are shown on the desktop.
    show_widgets: bool,
    /// Whether the documents the user's Android prints are printed here.
    print_jobs: bool,
    /// Whether the passkeys the apps in the user's Android make and use go to Windows Hello.
    passkeys: bool,
    /// Whether the user's Android gets the computer's location from Windows.
    give_location: bool,
    /// Whether the user's Android speaks, recognises speech and checks spelling with Windows.
    serve_language: bool,
    /// Whether the apps in the user's Android use the computer's Bluetooth.
    serve_bluetooth: bool,
    /// Whether the address lookups of the user's Android are answered here, and what its apps
    /// share with the PC is shown in Windows' share window.
    host_services: bool,
    /// Whether the apps that run in the background in the user's Android are shown in the
    /// notification area, with their media sessions in Windows' media controls.
    show_background: bool,
    /// Turns Windows' touch gestures off while a task window is in front, when the user's
    /// setting says so. None leaves them alone.
    touch_gestures: Option<touch_gestures::TouchGestureSetup>,
    /// What joins the media sessions the tray follows to the media buttons in the taskbar
    /// previews of the task windows.
    media_windows: MediaWindows,
    /// DSA's own news the window manager raises, which the notifications' thread shows.
    dsa_news: notifications::DsaNews,
}

/// The way between the media sessions the tray follows and the media buttons in the task
/// windows' taskbar previews: each session goes to the manager, which tells the app's window
/// host, and each press of a button comes back to the tray's connection to the service, which
/// sends it to the app's session as it sends a media key's.
struct MediaWindows {
    /// The manager's events, once the task windows have started.
    events: Arc<Mutex<Option<mpsc::Sender<ManagerEvent>>>>,
    /// Where the manager sends a press.
    pressed_tx: dsa_host_core::queue::Sender<MediaPress>,
    /// Where the tray's thread reads the presses; taken when it starts.
    pressed_rx: Mutex<Option<dsa_host_core::queue::Receiver<MediaPress>>>,
}

/// A media button pressed in a task window's taskbar preview: the app's package and what the
/// button asks of its media session.
type MediaPress = (String, dsa_host_core::background::MediaCommand);

impl MediaWindows {
    fn new() -> MediaWindows {
        let (pressed_tx, pressed_rx) = dsa_host_core::queue::channel();
        MediaWindows {
            events: Arc::new(Mutex::new(None)),
            pressed_tx,
            pressed_rx: Mutex::new(Some(pressed_rx)),
        }
    }
}

/// The installed apps an event from the watch of the tasks carries, if it carries them.
pub fn installed_in(event: &ManagerEvent) -> Option<Vec<AppInfo>> {
    match event {
        ManagerEvent::Sync(current) => current.iter().find_map(|event| match event {
            TaskEvent::Installed(apps) => Some(apps.clone()),
            _ => None,
        }),
        ManagerEvent::Task(event) => match &**event {
            TaskEvent::Installed(apps) => Some(apps.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// The request to pin a shortcut an event from the watch of the tasks carries, if it carries
/// one. Only a live event does: a request is never part of the tasks a watch starts from.
pub fn pin_request_in(event: &ManagerEvent) -> Option<dsa_host_core::tasks::PinShortcutRequest> {
    match event {
        ManagerEvent::Task(event) => match &**event {
            TaskEvent::PinShortcut(request) => Some(request.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Opens the listener the app window hosts connect to.
pub type HostListenerFn = Box<dyn FnOnce() -> Result<Box<dyn Listener>, String> + Send>;

/// The session this process runs in.
pub fn current_session() -> u32 {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    let mut session = 0u32;
    // SAFETY: our own process ID and a local to write to.
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    session
}

/// The pipe the window hosts of this session dial, which only this user may open.
fn session_host_listener() -> HostListenerFn {
    Box::new(|| {
        let sddl = current_user_only_sddl().map_err(|e| format!("reading this user: {e}"))?;
        let listener = NamedPipeListener::bind(&hosts::pipe_name(current_session()), &sddl)
            .map_err(|e| format!("could not open the app windows' pipe: {e}"))?;
        Ok(Box::new(PeerIgnoringListener(listener)) as Box<dyn Listener>)
    })
}

impl Compositor {
    /// Creates a compositor that listens for the guest's graphics streams on its kernel's pipes.
    pub fn new(config: CompositorConfig, renderer: Arc<dyn GraphicsRenderer>) -> Compositor {
        let pipe_name = config.pipe_name.clone();

        let local_api_connector: Box<dyn Fn() -> Box<dyn Connector> + Send> = Box::new(move || {
            Box::new(NamedPipeConnector {
                name: pipe_name.clone(),
            })
        });

        let bind_command: BindFn = Box::new(move |guest| {
            guest_address::listen(guest, device::GRAPHICS, guest_address::Form::Bytes)
        });

        let bind_process_pipe: BindFn = Box::new(move |guest| {
            guest_address::listen(guest, device::GRAPHICS_PROCESS, guest_address::Form::Bytes)
        });

        let programs = Arc::new(ServicePrograms::new(local_api_connector()));

        Compositor {
            renderer,
            tracker: Arc::new(StreamTracker::new()),
            vm_id_slot: GuestSlot::default(),
            trim_let_go: Arc::new(AtomicBool::new(false)),
            trim_wake: Arc::new(dsa_host_core::queue::Bells::default()),
            local_api_connector,
            bind_command: Some(bind_command),
            bind_process_pipe: Some(bind_process_pipe),
            logger: None,
            presenter: None,
            presence: None,
            host_listener: Some(session_host_listener()),
            launcher: None,
            windows: Arc::new(Mutex::new(Vec::new())),
            windows_listed: Arc::new(dsa_host_core::queue::Bells::default()),
            gpu_resets_seen: Arc::new(dsa_host_core::queue::Bells::default()),
            window_sized: None,
            start_menu: crate::start_menu::StartMenuSetup::default_for_user(programs),
            link_opener: Some(Box::new(links::ShellOpener)),
            share_clipboard: true,
            show_notifications: true,
            show_widgets: true,
            print_jobs: true,
            passkeys: true,
            give_location: true,
            serve_language: true,
            serve_bluetooth: true,
            host_services: true,
            show_background: true,
            touch_gestures: touch_gestures::for_this_user(),
            media_windows: MediaWindows::new(),
            dsa_news: notifications::DsaNews::default(),
        }
    }

    /// Creates a compositor using custom connector and listener binding functions for testing.
    /// The configuration names only the pipe and ports, which those functions stand in for.
    pub fn with_custom_transport(
        config: CompositorConfig,
        renderer: Arc<dyn GraphicsRenderer>,
        local_api_connector: Box<dyn Fn() -> Box<dyn Connector> + Send>,
        bind_command: BindFn,
        bind_process_pipe: BindFn,
    ) -> Compositor {
        let _ = config;
        Compositor {
            renderer,
            tracker: Arc::new(StreamTracker::new()),
            vm_id_slot: GuestSlot::default(),
            trim_let_go: Arc::new(AtomicBool::new(false)),
            trim_wake: Arc::new(dsa_host_core::queue::Bells::default()),
            local_api_connector,
            bind_command: Some(bind_command),
            bind_process_pipe: Some(bind_process_pipe),
            logger: None,
            presenter: None,
            presence: None,
            host_listener: None,
            launcher: None,
            windows: Arc::new(Mutex::new(Vec::new())),
            windows_listed: Arc::new(dsa_host_core::queue::Bells::default()),
            gpu_resets_seen: Arc::new(dsa_host_core::queue::Bells::default()),
            window_sized: None,
            start_menu: None,
            link_opener: None,
            share_clipboard: false,
            show_notifications: false,
            show_widgets: false,
            print_jobs: false,
            passkeys: false,
            give_location: false,
            serve_language: false,
            serve_bluetooth: false,
            host_services: false,
            show_background: false,
            touch_gestures: None,
            media_windows: MediaWindows::new(),
            dsa_news: notifications::DsaNews::default(),
        }
    }

    /// Leaves the guest's graphics streams to the renderer process (`dsa-gfx.exe`): the
    /// renderer's client takes them and hands them over, so the compositor itself never listens
    /// for them. The compositor still follows the guest ([`Compositor::vm_id_slot`]), which the
    /// renderer is told of.
    pub fn without_graphics_streams(mut self) -> Compositor {
        self.bind_command = None;
        self.bind_process_pipe = None;
        self
    }

    /// Shows `news` as DSA's own toasts, so another part of the window manager (the
    /// renderer's client, with what the renderer runs on) raises them on the same thread.
    pub fn with_dsa_news(mut self, news: notifications::DsaNews) -> Compositor {
        self.dsa_news = news;
        self
    }

    /// Keeps a Start menu shortcut for each app installed in the user's Android, as `setup`
    /// says where. [`Compositor::new`] keeps the user's own Start menu.
    pub fn with_start_menu(mut self, setup: StartMenuSetup) -> Compositor {
        self.start_menu = Some(setup);
        self
    }

    /// Opens the web links the user's Android opens with `opener`. [`Compositor::new`] opens
    /// them in the user's default browser.
    pub fn with_link_opener(mut self, opener: Box<dyn links::LinkOpener>) -> Compositor {
        self.link_opener = Some(opener);
        self
    }

    /// Starts opening the web links the user's Android opens, on a thread of its own that
    /// ends with `stop`.
    fn start_links(&mut self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        let mut opener = self.link_opener.take()?;
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        thread::Builder::new()
            .name("dsa-wm-links".into())
            .spawn(move || links::follow(connector, &mut *opener, stop, logger))
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the links' thread: {e}"),
                )
            })
            .ok()
    }

    /// Takes the app window hosts' connections from `listener`, and starts each app's window
    /// host through `launcher`. Without them, the window hosts connect on this session's pipe
    /// and each app's window program is made and run from the installed window host.
    pub fn with_window_hosts(
        mut self,
        listener: HostListenerFn,
        launcher: Box<dyn HostLauncher<AppInfo>>,
    ) -> Compositor {
        self.host_listener = Some(listener);
        self.launcher = Some(launcher);
        self
    }

    /// Turns Windows' touch gestures off through `setup` while a task window is in front, when
    /// the user's setting says so. [`Compositor::new`] does it for the user this process runs
    /// as; [`Compositor::with_custom_transport`] leaves them alone.
    pub fn with_touch_gestures(mut self, setup: touch_gestures::TouchGestureSetup) -> Compositor {
        self.touch_gestures = Some(setup);
        self
    }

    /// Shows each task's frames in its window through `presenter`. Without one, the task
    /// windows open and close with their tasks but stay empty.
    pub fn with_display_presenter(mut self, presenter: Arc<dyn DisplayPresenter>) -> Compositor {
        self.presenter = Some(presenter);
        self
    }

    /// The tasks that have a window, in task ID order, kept up to date while the window
    /// manager runs.
    pub fn task_windows(&self) -> Arc<Mutex<Vec<i32>>> {
        Arc::clone(&self.windows)
    }

    /// Rings `bell` each time the window manager has listed the tasks that have a window
    /// ([`Compositor::task_windows`]) and sent each display's frames to its window, for tests
    /// that wait for a display to reach a window or to reach none.
    pub fn ring_when_listed(&self, bell: &dsa_host_core::queue::Bell) {
        self.windows_listed.add(bell.clone());
    }

    /// Rings `bell` each time the window manager has noted a GPU reset (its own Direct3D
    /// device or the renderer's Vulkan device made again), for tests that act once it has.
    pub fn ring_when_gpu_reset_seen(&self, bell: &dsa_host_core::queue::Bell) {
        self.gpu_resets_seen.add(bell.clone());
    }

    /// Calls `sized` on the window manager's thread each time it has taken a task window's
    /// report of its client size, with the requests that size asks of the guest, before they
    /// go to it: for tests that need the requests a window makes as it opens to have arrived.
    pub fn with_window_sized(mut self, sized: hosts::WindowSized) -> Compositor {
        self.window_sized = Some(sized);
        self
    }

    /// Feeds `presence` with the session state the service reports, and lets go of the task
    /// windows' Direct3D devices while it says Android is stopped. The window manager's
    /// renderer supervisor follows the same `presence`.
    pub fn with_android_presence(mut self, presence: Arc<SharedPresence>) -> Compositor {
        self.presence = Some(presence);
        self
    }

    /// Sets an optional file logger.
    pub fn with_logger(mut self, logger: Arc<CompositorLogger>) -> Compositor {
        self.logger = Some(logger);
        self
    }

    /// The stream tracker recording active and total connections.
    pub fn stream_tracker(&self) -> Arc<StreamTracker> {
        Arc::clone(&self.tracker)
    }

    /// The shared slot holding the current kernel's address.
    pub fn vm_id_slot(&self) -> GuestSlot {
        self.vm_id_slot.clone()
    }

    /// Runs the compositor until `stop` is set.
    pub fn run(mut self, stop: Stop) {
        // Before any of the threads below uses COM: they come and go.
        crate::com_apartment::keep_for_process();
        if let Some(logger) = &self.logger {
            logger.log("dsa-wm starting");
        }

        // The guest's graphics streams, when this process serves them itself. The window
        // manager leaves them to its renderer process (`without_graphics_streams`).
        let cmd_listener = self
            .bind_command
            .take()
            .map(|bind| GuestBoundListener::new(self.vm_id_slot.clone(), bind));
        let proc_listener = self
            .bind_process_pipe
            .take()
            .map(|bind| GuestBoundListener::new(self.vm_id_slot.clone(), bind));

        // 0. The app window hosts, the watch of the guest's tasks, and the requests to end
        // them.
        let task_windows = self.start_task_windows(&stop);
        let links_thread = self.start_links(&stop);
        let clipboard_thread = self.start_clipboard(&stop);
        let location_thread = self.start_location(&stop);
        let language_thread = self.start_language(&stop);
        let bluetooth_thread = self.start_bluetooth(&stop);
        let notifications_thread = self.start_notifications(&stop);
        let widgets_thread = self.start_widgets(&stop);
        let background_thread = self.start_background(&stop);
        let print_thread = self.start_print(&stop);
        let passkeys_thread = self.start_passkeys(&stop);
        let geocode_thread = self.start_geocoding(&stop);
        let share_thread = self.start_shares(&stop);
        let system_settings_thread = self.start_system_settings(&stop);
        let gamepads_thread = self.start_gamepads(&stop);

        // 1. The thread that follows the service's watch of the status: whether Android runs,
        // the kernel the graphics ports bind to, and the settings the window manager follows (the
        // input trace, the app window settings), which it reads as each watch begins and again
        // each time the service says settings were saved. It sleeps while none of that
        // changes. The monitors are not read here: the system settings' hidden window records
        // them when Windows announces a display change.
        let monitor_stop = stop.clone();
        let monitor_slot = self.vm_id_slot.clone();
        let monitor_connector = (self.local_api_connector)();
        let monitor_logger = self.logger.clone();
        let monitor_presence = self.presence.clone();
        let app_window_events = task_windows.app_window_events.clone();

        let monitor_thread = thread::Builder::new()
            .name("dsa-wm-monitor".into())
            .spawn(move || {
                let connector = std::cell::RefCell::new(monitor_connector);
                let log = |line: &str| {
                    if let Some(logger) = &monitor_logger {
                        logger.log(line);
                    }
                };
                let observe = |state: Option<SessionState>| {
                    if let Some(presence) = &monitor_presence {
                        presence.observe(state);
                    }
                };
                // Whether the next status is the first of a watch, and whether the service
                // being away was said already.
                let fresh = std::cell::Cell::new(true);
                let said = std::cell::Cell::new(false);
                let mut last_apps: Option<dsa_host_core::app_windows::AppWindows> = None;
                let mut read_settings = || {
                    let connected = HostApiClient::connect(
                        &mut **connector.borrow_mut(),
                        "dsa-wm",
                        SETTINGS_ANSWER,
                    );
                    let mut client = match connected {
                        Ok(client) => client,
                        Err(why) => {
                            log(&format!(
                                "cannot read the settings the window manager follows: {why}"
                            ));
                            return;
                        }
                    };
                    // The input trace follows its setting while the window manager runs, so
                    // turning it off lets go of the copy of each window's last frame it keeps
                    // without a restart.
                    match client.settings(&dsa_host_core::android_api::SETTINGS_WIRE) {
                        Ok(report) => crate::compositor::log::follow_input_trace_setting(
                            report.settings.input_trace,
                        ),
                        Err(why) => log(&format!("cannot read the input trace setting: {why}")),
                    }
                    // A change made in the settings app applies to the next window that opens.
                    if let Some(events) = &app_window_events {
                        match client.app_windows() {
                            Ok(apps) => {
                                if last_apps.as_ref() != Some(&apps) {
                                    last_apps = Some(apps.clone());
                                    let _ = events.send(ManagerEvent::AppWindows(apps));
                                }
                            }
                            Err(why) => {
                                log(&format!("cannot read the window settings of apps: {why}"))
                            }
                        }
                    }
                };
                dsa_host_core::follower::follow_status(
                    &monitor_stop,
                    &mut crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME),
                    || {
                        HostApiClient::connect(
                            &mut **connector.borrow_mut(),
                            "dsa-wm",
                            Duration::from_secs(1),
                        )
                        .map_err(|why| why.to_string())
                    },
                    |news| match news {
                        StatusNews::Status(now) => {
                            said.set(false);
                            observe(Some(now.state));
                            let new_id = if guest_may_draw(now.state) {
                                now.vm_id
                                    .as_deref()
                                    .and_then(|id| id.parse::<GuestAddress>().ok())
                            } else {
                                None
                            };
                            let mut changed = false;
                            let new_id = monitor_slot.update(|slot| {
                                let new_id =
                                    dsa_host_core::renderer::vm_after_asking(slot, Some(new_id));
                                changed = slot != new_id;
                                new_id
                            });
                            if changed {
                                log(&format!(
                                    "Android's state changed: {:?}, kernel: {:?}",
                                    now.state, new_id
                                ));
                            }
                            if fresh.replace(false) {
                                read_settings();
                            }
                        }
                        StatusNews::SettingsChanged => read_settings(),
                        StatusNews::VersionsChanged => {}
                    },
                    |why| {
                        fresh.set(true);
                        // No answer is no word about the kernel: it stays as it was.
                        monitor_slot
                            .update(|slot| dsa_host_core::renderer::vm_after_asking(slot, None));
                        observe(None);
                        if !said.replace(true) {
                            log(&format!(
                                "the state of Android cannot be followed for now: {why}"
                            ));
                        }
                    },
                );
            })
            .expect("spawning compositor monitor thread");

        // 2. Command stream listener thread.
        let cmd_stop = stop.clone();
        let cmd_renderer = Arc::clone(&self.renderer);
        let cmd_tracker = Arc::clone(&self.tracker);
        let cmd_logger = self.logger.clone();

        let cmd_thread = thread::Builder::new()
            .name("dsa-wm-cmd".into())
            .spawn(move || {
                let Some(mut cmd_listener) = cmd_listener else {
                    return;
                };
                // After a failure the port sleeps until the kernel changes, one of its streams
                // ends, or the stop, whichever comes first; never on a timer.
                let ended = accept_until_stopped(
                    &mut cmd_listener,
                    &cmd_stop,
                    |e| {
                        if let Some(log) = &cmd_logger {
                            log.log(&format!("command stream accept error: {e}"));
                        }
                    },
                    |conn, hold| {
                        let renderer = Arc::clone(&cmd_renderer);
                        let tracker = Arc::clone(&cmd_tracker);
                        let logger = cmd_logger.clone();

                        let _ =
                            thread::Builder::new()
                                .name("dsa-stream-cmd".into())
                                .spawn(move || {
                                    tracker.stream_started(GraphicsStreamKind::Command);
                                    if let Err(e) =
                                        renderer.serve_stream(GraphicsStreamKind::Command, conn)
                                    {
                                        if let Some(log) = logger {
                                            log.log(&format!("error serving command stream: {e}"));
                                        }
                                    }
                                    tracker.stream_ended(GraphicsStreamKind::Command);
                                    drop(hold);
                                });
                    },
                );
                if let (Err(e), Some(log)) = (ended, &cmd_logger) {
                    log.log(&format!(
                        "the command stream takes no more connections: {e}"
                    ));
                }
            })
            .expect("spawning compositor command thread");

        // 3. Process pipe listener thread.
        let proc_stop = stop.clone();
        let proc_renderer = Arc::clone(&self.renderer);
        let proc_tracker = Arc::clone(&self.tracker);
        let proc_logger = self.logger.clone();

        let proc_thread = thread::Builder::new()
            .name("dsa-wm-pipe".into())
            .spawn(move || {
                let Some(mut proc_listener) = proc_listener else {
                    return;
                };
                // As for the command stream.
                let ended = accept_until_stopped(
                    &mut proc_listener,
                    &proc_stop,
                    |e| {
                        if let Some(log) = &proc_logger {
                            log.log(&format!("process pipe accept error: {e}"));
                        }
                    },
                    |conn, hold| {
                        let renderer = Arc::clone(&proc_renderer);
                        let tracker = Arc::clone(&proc_tracker);
                        let logger = proc_logger.clone();

                        let _ = thread::Builder::new().name("dsa-stream-pipe".into()).spawn(
                            move || {
                                tracker.stream_started(GraphicsStreamKind::ProcessPipe);
                                if let Err(e) =
                                    renderer.serve_stream(GraphicsStreamKind::ProcessPipe, conn)
                                {
                                    if let Some(log) = logger {
                                        log.log(&format!("error serving process pipe: {e}"));
                                    }
                                }
                                tracker.stream_ended(GraphicsStreamKind::ProcessPipe);
                                drop(hold);
                            },
                        );
                    },
                );
                if let (Err(e), Some(log)) = (ended, &proc_logger) {
                    log.log(&format!("the process pipe takes no more connections: {e}"));
                }
            })
            .expect("spawning compositor process pipe thread");

        // Sleeps until the stop comes.
        stop.wait();

        task_windows.stop(self.presenter.as_deref());
        let _ = monitor_thread.join();
        let _ = cmd_thread.join();
        let _ = proc_thread.join();
        if let Some(thread) = links_thread {
            let _ = thread.join();
        }
        if let Some(thread) = clipboard_thread {
            let _ = thread.join();
        }
        if let Some(thread) = location_thread {
            let _ = thread.join();
        }
        if let Some(thread) = language_thread {
            let _ = thread.join();
        }
        if let Some(thread) = bluetooth_thread {
            let _ = thread.join();
        }
        if let Some(thread) = notifications_thread {
            let _ = thread.join();
        }
        if let Some(thread) = widgets_thread {
            let _ = thread.join();
        }
        if let Some(thread) = background_thread {
            let _ = thread.join();
        }
        if let Some(thread) = print_thread {
            let _ = thread.join();
        }
        if let Some(thread) = passkeys_thread {
            let _ = thread.join();
        }
        if let Some(thread) = geocode_thread {
            let _ = thread.join();
        }
        if let Some(thread) = share_thread {
            let _ = thread.join();
        }
        if let Some(thread) = system_settings_thread {
            let _ = thread.join();
        }
        if let Some(thread) = gamepads_thread {
            let _ = thread.join();
        }

        if let Some(logger) = &self.logger {
            logger.log("dsa-wm stopped cleanly");
        }
    }

    /// Starts carrying the text clipboard between the user and their Android, on a thread of
    /// its own that ends with `stop`. A clipboard that cannot be followed is logged; the rest
    /// of the window manager goes on.
    fn start_clipboard(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        if !self.share_clipboard {
            return None;
        }
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        thread::Builder::new()
            .name("dsa-wm-clipboard".into())
            .spawn(move || {
                let opened = clipboard::ClipboardWindow::open(
                    clipboard::WINDOW_CLASS,
                    clipboard::WINDOW_THREAD,
                );
                let (window, changes) = match opened {
                    Ok(opened) => opened,
                    Err(why) => {
                        note(
                            logger.as_deref(),
                            &format!("the clipboard is not shared with Android: {why}"),
                        );
                        return;
                    }
                };
                let mut host = window.clipboard();
                clipboard::sync(connector, &mut host, changes, stop, logger);
                drop(window);
            })
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the clipboard's thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts giving the user's Android the user's time zone, languages, regional format, theme
    /// and accent color, on a thread of its own that ends with `stop`.
    fn start_system_settings(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        thread::Builder::new()
            .name("dsa-wm-system-settings".into())
            .spawn(move || system_settings::follow(connector, stop, logger))
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the system settings' thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts carrying the user's game controllers to their Android, on a thread of its own
    /// that ends with `stop`.
    fn start_gamepads(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        thread::Builder::new()
            .name("dsa-wm-gamepads".into())
            .spawn(move || gamepads::follow(connector, stop, logger))
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the game controllers' thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts giving the user's Android the computer's location, on a thread of its own that
    /// ends with `stop`. Windows' location service runs only while Android wants a location.
    fn start_location(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        if !self.give_location {
            return None;
        }
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        thread::Builder::new()
            .name("dsa-wm-location".into())
            .spawn(move || location::follow(connector, stop, logger))
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the location's thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts answering the speech and spelling requests of the user's Android with Windows'
    /// voices, speech recognition and spell checker, on a thread of its own that ends with
    /// `stop`. Each of the three runs on a thread of its own besides.
    fn start_language(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        if !self.serve_language {
            return None;
        }
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        thread::Builder::new()
            .name("dsa-wm-language".into())
            .spawn(move || language::serve(connector, stop, logger))
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the speech and spelling thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts lending the computer's Bluetooth to the user's Android, on a thread of its own
    /// that ends with `stop`. Windows' Bluetooth is used only while Android uses Bluetooth.
    fn start_bluetooth(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        if !self.serve_bluetooth {
            return None;
        }
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        thread::Builder::new()
            .name("dsa-wm-bluetooth".into())
            .spawn(move || bluetooth::serve(connector, stop, logger))
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the Bluetooth thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts showing the widgets of the user's Android on the desktop, on a thread of its own
    /// that ends with `stop`. Windows that cannot open are logged; the rest of the window
    /// manager goes on.
    fn start_widgets(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        if !self.show_widgets {
            return None;
        }
        let connector = (self.local_api_connector)();
        // The widgets' accessibility trees are watched over connections of their own, only
        // while a UI Automation client reads a widget's window.
        let trees: widget_automation::Trees =
            Arc::new(widget_automation::ServiceTrees::new((self
                .local_api_connector)(
            )));
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        let let_go = Arc::clone(&self.trim_let_go);
        let trim_wake = Arc::clone(&self.trim_wake);
        // The trim gives back what a removed widget's window and images freed a few seconds
        // later.
        let removed: widgets::Removed = Box::new(move || {
            let_go.store(true, Ordering::SeqCst);
            trim_wake.ring();
        });
        thread::Builder::new()
            .name("dsa-wm-widgets".into())
            .spawn(move || {
                let opened = widgets::WindowsWidgetWindows::open(
                    widgets::DSA_WIDGET_LOOKS,
                    logger.clone(),
                    Some(trees),
                    Some(removed),
                );
                let mut windows = match opened {
                    Ok(windows) => windows,
                    Err(why) => {
                        note(
                            logger.as_deref(),
                            &format!("widgets are not shown on the desktop: {why}"),
                        );
                        return;
                    }
                };
                widgets::sync(connector, &mut windows, stop, logger);
            })
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the widgets' thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts showing the apps that run in the background in the user's Android in the
    /// notification area, on a thread of its own that ends with `stop`. A tray that cannot
    /// open is logged; the rest of the window manager goes on.
    fn start_background(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        if !self.show_background {
            return None;
        }
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        let events = Arc::clone(&self.media_windows.events);
        let pressed = self
            .media_windows
            .pressed_rx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        thread::Builder::new()
            .name("dsa-wm-background".into())
            .spawn(move || {
                let mut tray =
                    match background::WindowsTray::open(background::DSA_TRAY_LOOKS, logger.clone())
                    {
                        Ok(tray) => tray,
                        Err(why) => {
                            note(
                                logger.as_deref(),
                                &format!(
                                    "the apps that run in the background are not shown: {why}"
                                ),
                            );
                            return;
                        }
                    };
                let Some(pressed) = pressed else {
                    background::sync(
                        Box::new(background::ServiceBackground::new(connector)),
                        &mut crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME),
                        &mut tray,
                        background::DSA_TRAY_LOOKS.names,
                        stop,
                        logger,
                    );
                    return;
                };
                // Each media session also reaches its app's windows, for the media buttons in
                // their taskbar previews, and those buttons' presses come back here.
                let mut linked = background::WithWindowMedia {
                    tray: &mut tray,
                    windows: Box::new(move |package: &str, media| {
                        let events = events.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(events) = events.as_ref() {
                            let _ = events.send(ManagerEvent::Media {
                                package: package.to_string(),
                                media,
                            });
                        }
                    }),
                    pressed,
                };
                background::sync(
                    Box::new(background::ServiceBackground::new(connector)),
                    &mut crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME),
                    &mut linked,
                    background::DSA_TRAY_LOOKS.names,
                    stop,
                    logger,
                );
            })
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the background apps' thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts answering the address lookups of the user's Android, on a thread of its own that
    /// ends with `stop`.
    fn start_geocoding(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        if !self.host_services {
            return None;
        }
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        thread::Builder::new()
            .name("dsa-wm-geocode".into())
            .spawn(move || geocode::serve(connector, stop, logger))
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the address lookups' thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts showing what the apps in the user's Android share with the PC, on a thread of
    /// its own that ends with `stop`. Each share window runs on a thread of its own besides.
    fn start_shares(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        if !self.host_services {
            return None;
        }
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        thread::Builder::new()
            .name("dsa-wm-share".into())
            .spawn(move || share::serve(connector, stop, logger))
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the shares' thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts printing the documents the user's Android prints, on a thread of its own that
    /// ends with `stop`. Each job's dialog runs on a thread of its own besides.
    fn start_print(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        if !self.print_jobs {
            return None;
        }
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        let vm = self.vm_id_slot.clone();
        thread::Builder::new()
            .name("dsa-wm-print-jobs".into())
            .spawn(move || {
                let printer = Arc::new(print::WindowsPrinter::new(dsa_host_core::IDENTITY.guest));
                print::serve(connector, printer, vm, stop, logger);
            })
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the print jobs' thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts performing the passkey ceremonies of the user's Android with Windows Hello, on
    /// a thread of its own that ends with `stop`. Each ceremony runs on a thread of its own
    /// besides.
    fn start_passkeys(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        if !self.passkeys {
            return None;
        }
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        thread::Builder::new()
            .name("dsa-wm-passkeys".into())
            .spawn(move || {
                let hello = Arc::new(passkeys::WindowsHello);
                passkeys::serve(connector, hello, stop, logger);
            })
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the passkeys' thread: {e}"),
                )
            })
            .ok()
    }

    /// Starts showing the notifications of the user's Android as toasts, on a thread of its
    /// own that ends with `stop`. The protocol a click on a toast launches is registered for
    /// this program first; a problem with either is logged, and the rest of the window manager
    /// goes on.
    fn start_notifications(&self, stop: &Stop) -> Option<thread::JoinHandle<()>> {
        for why in crate::user_registry::remove_old_names_for_current_user() {
            note(
                self.logger.as_deref(),
                &format!("a registry key an earlier version wrote stays: {why}"),
            );
        }
        // "Android" in Explorer's navigation pane, kept pointing at Android's files.
        // A portable installation registers nothing in Explorer.
        let portable = crate::paths::app_shortcuts_folder().is_some();
        if let Err(why) = (!portable)
            .then(crate::android_files::register_in_navigation_pane)
            .unwrap_or(Ok(String::new()))
        {
            note(
                self.logger.as_deref(),
                &format!("Android is not in Explorer's navigation pane: {why}"),
            );
        }
        if !self.show_notifications {
            return None;
        }
        match std::env::current_exe() {
            Ok(program) => {
                if let Err(why) = notifications::register_protocol(&program) {
                    note(
                        self.logger.as_deref(),
                        &format!("clicking a notification cannot open it: {why}"),
                    );
                }
            }
            Err(why) => note(
                self.logger.as_deref(),
                &format!("clicking a notification cannot open it: {why}"),
            ),
        }
        let connector = (self.local_api_connector)();
        let stop = stop.clone();
        let logger = self.logger.clone();
        let failed = self.logger.clone();
        let news = self.dsa_news.clone();
        thread::Builder::new()
            .name("dsa-wm-notifications".into())
            .spawn(move || {
                // WinRT, which shows the toasts, needs COM on this thread.
                let _com = crate::start_menu::ComApartment::enter();
                let mut toasts = notifications::WindowsToasts::new();
                notifications::sync(
                    connector,
                    &mut crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME),
                    &mut toasts,
                    notifications::default_icon_dir(),
                    news,
                    stop,
                    logger,
                );
            })
            .map_err(|e| {
                note(
                    failed.as_deref(),
                    &format!("could not start the notifications' thread: {e}"),
                )
            })
            .ok()
    }

    /// What the manager does when the guest's compositor did not recover from a GPU reset:
    /// tells the user, as DSA's own news, and restarts Android through the service on a
    /// thread of its own, opening the apps that had windows again.
    fn recovery(&self) -> hosts::Recovery {
        let connector = Arc::new(Mutex::new((self.local_api_connector)()));
        let news = self.dsa_news.clone();
        let logger = self.logger.clone();
        Box::new(move |stall: &Stall, packages: Vec<String>| {
            news.push(stall.notice().notification(notifications::user_language()));
            if !stall.restart {
                return;
            }
            let said = logger.clone();
            let log: Arc<dyn Fn(&str) + Send + Sync> =
                Arc::new(move |line: &str| note(said.as_deref(), line));
            if let Err(why) = restart_in_background(
                Box::new(SharedConnector(Arc::clone(&connector))),
                "dsa-wm restart after a GPU reset".into(),
                packages,
                Arc::clone(&log),
            ) {
                log(&format!("could not start restarting Android: {why}"));
            }
        })
    }

    /// Starts the task windows: the manager, the listener for the app window hosts, the watch
    /// of the guest's tasks and the requests to the guest. A part that cannot start is
    /// logged; the rest of the window manager goes on.
    fn start_task_windows(&mut self, stop: &Stop) -> TaskWindowThreads {
        let logger = self.logger.clone();
        let log = |message: &str| note(logger.as_deref(), message);
        // First of all, a value an earlier run left off is put back, even when no task window
        // can open now.
        let gestures = self.touch_gestures.take().map(|setup| {
            let (gestures, notes) = touch_gestures::TouchGestures::start(setup);
            for line in &notes {
                log(line);
            }
            gestures
        });
        let launcher: Box<dyn HostLauncher<AppInfo>> = match self.launcher.take() {
            Some(launcher) => launcher,
            None => match crate::app_programs::window::installed_window_host() {
                Some(window_host) => Box::new(ProgramLauncher {
                    programs: Arc::new(ServicePrograms::new((self.local_api_connector)())),
                    window_host,
                    logger: self.logger.clone(),
                }),
                None => {
                    log("cannot tell where the app window program is; task windows cannot open");
                    return TaskWindowThreads::default();
                }
            },
        };
        let listener = match self.host_listener.take().map(|open| open()) {
            Some(Ok(listener)) => listener,
            Some(Err(why)) => {
                log(&format!("task windows cannot open: {why}"));
                return TaskWindowThreads::default();
            }
            None => {
                log("task windows cannot open: nowhere for the app windows to connect");
                return TaskWindowThreads::default();
            }
        };

        let manager_stop = Stop::new();
        let (fronts_tx, fronts_rx) = mpsc::channel();
        let gestures_thread = gestures.and_then(|gestures| {
            let connector = (self.local_api_connector)();
            let stop = manager_stop.shared_flag();
            let logger = self.logger.clone();
            thread::Builder::new()
                .name("dsa-wm-touch-gestures".into())
                .spawn(move || {
                    let service = Box::new(touch_gestures::ServiceGestures::new(connector));
                    touch_gestures::follow(service, fronts_rx, gestures, stop, logger)
                })
                .map_err(|e| log(&format!("could not start the touch gestures' thread: {e}")))
                .ok()
        });
        let fronts = gestures_thread.as_ref().map(|_| fronts_tx);
        let drawn = DrawnFrames::new();
        let idle = Arc::new(Mutex::new(IdleTrim::new(IDLE_TRIM_DELAY, Instant::now())));
        let started = start_manager(ManagerStart {
            frames: self.presenter.as_ref().map(|presenter| ManagerFrames {
                present: {
                    let presenter = Arc::clone(presenter);
                    Arc::new(move |sink| presenter.present_displays(sink))
                },
                luid: {
                    let presenter = Arc::clone(presenter);
                    Arc::new(move || presenter.adapter_luid())
                },
                forget: {
                    let presenter = Arc::clone(presenter);
                    Box::new(move |display| presenter.forget_display(display))
                },
                generation: {
                    let presenter = Arc::clone(presenter);
                    Box::new(move || presenter.device_generation())
                },
                on_device_change: {
                    let presenter = Arc::clone(presenter);
                    Box::new(move |changed| presenter.on_device_change(changed))
                },
            }),
            lazy_devices: self.presence.is_some(),
            quiet: dsa_host_core::memory::QUIET_TRIM_DELAY,
            launcher,
            listener,
            stop: manager_stop.clone(),
            logger: self.logger.clone(),
            listing: Arc::clone(&self.windows),
            listed: Arc::clone(&self.windows_listed),
            gpu_resets_seen: Arc::clone(&self.gpu_resets_seen),
            sized: self.window_sized.clone(),
            shown: {
                let idle = Arc::clone(&idle);
                Box::new(move |shown| {
                    idle.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .windows_shown(shown, Instant::now());
                })
            },
            looks: hosts::DSA_HOSTS_LOOKS,
            names: &crate::window_names::DSA_WINDOW_NAMES,
            // Beside the apps' window programs, in the user's own DSA folder.
            places: crate::paths::UserRoot::current().map(|root| {
                Arc::new(crate::app_window::places_in(root.apps()))
                    as Arc<dyn dsx_window::records::AppPlaces>
            }),
            open_app_page: hosts::open_app_page,
            trim_wake: Arc::clone(&self.trim_wake),
            fronts,
            media_pressed: Some(self.media_windows.pressed_tx.clone()),
            recover: Some(self.recovery()),
            drawn: drawn.clone(),
        });
        let StartedManager {
            events: events_tx,
            requests: requests_rx,
            gpu: trim_gpu,
            device: trim_device,
            router: quiet_router,
            threads: manager_threads,
        } = started;
        let trim_renderer = self.presenter.clone();
        // The media sessions the tray follows reach the windows through the manager.
        *self
            .media_windows
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(events_tx.clone());

        // The Start menu follows the installed apps on a thread of its own, since making the
        // apps' programs and shortcuts takes a while and the windows must not wait on it.
        let mut start_menu = None;
        let mut installed_tx = None;
        // An app's request to pin a shortcut on the desktop is asked about on a thread of its
        // own, which waits on the user; it ends when the watch of tasks does.
        let mut pin_tx = None;
        if self.start_menu.is_some() {
            let (tx, rx) = mpsc::channel();
            let pin_connector = (self.local_api_connector)();
            let pin_logger = self.logger.clone();
            if thread::Builder::new()
                .name("dsa-wm-pin-shortcuts".into())
                .spawn(move || pin_shortcuts::serve(rx, pin_connector, pin_logger))
                .map_err(|e| log(&format!("could not start the pin requests' thread: {e}")))
                .is_ok()
            {
                pin_tx = Some(tx);
            }
        }
        if let Some(setup) = self.start_menu.take() {
            let (tx, rx) = mpsc::channel();
            let menu_logger = self.logger.clone();
            start_menu = thread::Builder::new()
                .name("dsa-wm-start-menu".into())
                .spawn(move || crate::start_menu::keep(rx, setup, menu_logger))
                .map_err(|e| log(&format!("could not start the Start menu's thread: {e}")))
                .ok();
            installed_tx = Some(tx);
        }
        let trim_idle = Arc::clone(&idle);
        let trim_wakes = trim::Wakes {
            wake: Arc::clone(&self.trim_wake),
            quiet_for: {
                let router = Arc::clone(&quiet_router);
                Box::new(move || router.quiet_for())
            },
            ring_when_still: {
                let router = Arc::clone(&quiet_router);
                Box::new(move |bell| {
                    router.ring_when_still(bell);
                    router.rings_when_still()
                })
            },
            wake_on_next_frame: Box::new(move |bell| quiet_router.wake_on_next_frame(bell)),
            let_go: Arc::clone(&self.trim_let_go),
        };
        let trim_stop = manager_stop.clone();
        let trim_logger = self.logger.clone();
        let trim_presence = self.presence.clone();
        let trimmer = thread::Builder::new()
            .name("dsa-wm-trim".into())
            .spawn(move || {
                trim::run(
                    trim_idle,
                    trim::Holdings {
                        gpu: trim_gpu,
                        renderer: trim_renderer,
                        presence: trim_presence,
                        device: trim_device,
                    },
                    trim_wakes,
                    trim_stop,
                    trim_logger,
                )
            })
            .map_err(|e| log(&format!("could not start the idle memory trim: {e}")))
            .ok();

        // What keeps the graphics renderer while Android rests is said in the log, and the
        // processes it waits for go to the guest, which clears away those it only caches.
        if let Some(presence) = &self.presence {
            let kept_events = events_tx.clone();
            let kept_logger = self.logger.clone();
            let said = std::cell::Cell::new(false);
            presence.tell_kept(move |kept| {
                // That nothing keeps it is news only after something did.
                let keeps = !kept.by.is_empty();
                if let (Some(logger), true) = (&kept_logger, said.replace(keeps) || keeps) {
                    logger.log(&kept.describe());
                }
                let _ = kept_events.send(ManagerEvent::Ask(TaskRequest::GraphicsWaits {
                    process_ids: kept.waits.clone(),
                }));
            });
        }

        let watch_events = events_tx.clone();
        let watch_connector = (self.local_api_connector)();
        let watch_stop = stop.clone();
        let watch_logger = self.logger.clone();
        let task_trim_wake = Arc::clone(&self.trim_wake);
        let task_presence = self.presence.clone();
        let watcher = thread::Builder::new()
            .name("dsa-wm-tasks".into())
            .spawn(move || {
                tasks::watch(
                    watch_connector,
                    |event| {
                        if let (Some(tx), Some(apps)) = (&installed_tx, installed_in(&event)) {
                            let _ = tx.send(apps);
                        }
                        if let (Some(tx), Some(request)) = (&pin_tx, pin_request_in(&event)) {
                            let _ = tx.send((request, Instant::now()));
                        }
                        note_tasks(&idle, &event);
                        if let Some(presence) = &task_presence {
                            match &event {
                                ManagerEvent::Sync(events) => presence.sync_tasks(events),
                                ManagerEvent::Task(event) => presence.task_event(event),
                                _ => {}
                            }
                        }
                        task_trim_wake.ring();
                        watch_events.send(event).is_ok()
                    },
                    watch_stop,
                    watch_logger,
                )
            })
            .map_err(|e| log(&format!("could not start the watch of tasks: {e}")))
            .ok();

        // The window settings of apps come from the thread that follows the service's watch
        // of the status, as each watch begins and whenever settings are saved.
        let app_window_events = Some(events_tx.clone());

        let request_events = events_tx;
        let request_connector = (self.local_api_connector)();
        let request_logger = self.logger.clone();
        let requester = thread::Builder::new()
            .name("dsa-wm-requests".into())
            .spawn(move || {
                tasks::serve_requests(
                    request_connector,
                    requests_rx,
                    |event| request_events.send(event).is_ok(),
                    drawn,
                    request_logger,
                )
            })
            .map_err(|e| log(&format!("could not start the task requests: {e}")))
            .ok();

        TaskWindowThreads {
            stop: Some(manager_stop),
            threads: manager_threads
                .into_iter()
                .chain(
                    [watcher, requester, trimmer, start_menu, gestures_thread]
                        .into_iter()
                        .flatten(),
                )
                .collect(),
            app_window_events,
        }
    }
}

/// Tells the idle memory trim which task windows are open.
fn note_tasks(idle: &Mutex<IdleTrim>, event: &ManagerEvent) {
    let mut idle = idle.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    match event {
        ManagerEvent::Sync(events) => idle.sync(events, now),
        ManagerEvent::Task(event) => idle.task_event(Some(event.as_ref()), now),
        ManagerEvent::Lost => idle.task_event(None, now),
        _ => {}
    }
}

/// The threads behind the task windows.
#[derive(Default)]
struct TaskWindowThreads {
    /// Stops the manager and the listener for the app window hosts.
    stop: Option<Stop>,
    threads: Vec<thread::JoinHandle<()>>,
    /// Where the window settings of apps go to the manager, while there is one.
    app_window_events: Option<mpsc::Sender<ManagerEvent>>,
}

impl TaskWindowThreads {
    /// Stops the frames first, then the manager, which closes every app window host, then
    /// the other threads. The watch ends on the window manager's stop flag; the request
    /// thread ends with the manager.
    fn stop(self, presenter: Option<&dyn DisplayPresenter>) {
        if let Some(presenter) = presenter {
            let _ = presenter.present_displays(None);
        }
        if let Some(stop) = &self.stop {
            stop.stop();
        }
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

/// Whether the guest may draw in `state`, so the renderer's listeners stay bound: it renders
/// (surfaceflinger, the boot animation) while it boots, before the agent connects, and while it
/// shuts down. The service names the kernel until it has ended.
fn guest_may_draw(state: SessionState) -> bool {
    state != SessionState::Stopped
}

#[cfg(test)]
mod stop_tests {
    use super::*;

    #[test]
    fn fr2_the_renderer_serves_android_until_it_has_shut_down() {
        assert!(guest_may_draw(SessionState::Starting));
        assert!(guest_may_draw(SessionState::Active));
        assert!(guest_may_draw(SessionState::Stopping));
        assert!(!guest_may_draw(SessionState::Stopped));
    }
}
