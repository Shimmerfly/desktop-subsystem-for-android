//! The window manager's side of the app window hosts.
//!
//! The window manager owns no window. One thread, the manager, keeps the guest's tasks
//! (`TaskWindows`) and the window hosts (`WindowHosts`) and carries out what they decide:
//! it starts each app's window program, sends each window host its windows, and asks the
//! guest to end a task whose window the user closed. A listener thread takes the window
//! hosts' connections, and a thread per connection reads what each says.
//!
//! Frames go from the renderer to the window hosts on the GPU: each task with a window has a
//! [`RemoteWindow`], the frame target the renderer copies into. It makes a shared texture on
//! the renderer's GPU, and for each frame tells the window host and waits until the frame has
//! been copied out. The window host makes no Direct3D device: it asks this process to copy the
//! frame into the window's swapchain, which this process owns and shows in the window through
//! a DirectComposition surface handle placed in the window host's process (`surfaces`). No
//! frame passes through the CPU. The texture has the size of the guest's buffers, the largest a
//! frame of the task can be, so resizing the window does not remake it: each frame fills its
//! top-left region and says how large that region is.
//!
//! A task's [`RemoteWindow`] is there from the moment the task has a window, before its window
//! host has connected. The frames drawn meanwhile land in its texture, and the newest is shown
//! as soon as the window host connects: an app's splash screen is drawn once, right after
//! launch, and would otherwise be lost, leaving the window empty until the app draws.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::background::MediaCommand;
use dsa_host_core::compositor::blank_windows::BlankWatch;
use dsa_host_core::compositor::early_frames::EarlyFrames;
use dsa_host_core::compositor::frame_buffers::texture_fits;
use dsa_host_core::compositor::frame_stall::{FrameStall, Stall};
use dsa_host_core::compositor::gpu_reset::{GpuResetWindows, Report};
use dsa_host_core::compositor::idle_device::IdleDevice;
use dsa_host_core::compositor::manager_looks::{earliest, ManagerLooks};
use dsa_host_core::compositor::program_exit::{describe_exit, ended_by_crash, CrashRestarts};
use dsa_host_core::compositor::resize_queue::DrawnFrames;
use dsa_host_core::compositor::shown_windows::{CoverWatch, ShownWindows};
use dsa_host_core::compositor::task_windows::{TaskWindows, WindowChange};
use dsa_host_core::compositor::window_hosts::{
    accept_window_host, answer_attached, report_from_wire, to_wire, FromHost, HostAction, HostId,
    MediaButtons, MenuWork, ToHost, WindowHosts,
};
use dsa_host_core::compositor::window_monitor::{
    opening_monitor, remember_closed_size, remembered_closed_size, remembered_monitor,
};
use dsa_host_core::memory::IdleTrim;
use dsa_host_core::queue::Bell;
use dsa_host_core::tasks::{AppInfo, TaskEvent, TaskRequest};
use dsa_protocol::window_host::types::{envelope::Body, Frame, SurfaceAnswer, SurfaceCall};
use dsa_protocol::window_host::{decode, encode_body};
use dsa_transport::{Closer, Connection, FrameSender, Listener, Stop, TransportError};
use windows_sys::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcess, WaitForSingleObject, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

use super::frames::{FrameRouter, FrameTarget};
use super::log::{
    input_trace, input_trace_on, note, trace_detailed, trace_forget, trace_stage, trace_summary,
    CompositorLogger,
};
use super::present::{Gpu, SharedTexture};
use super::surfaces::{Surfaces, WindowSurfaces};
use dsa_host_core::resize_trace::millis;

/// The build the window manager names itself by to the window hosts.
const BUILD: &str = "dsa-wm";

/// How long a window host may take over its handshake.
const HANDSHAKE: Duration = Duration::from_secs(5);

// How long the renderer waits for a window host to copy a frame out of its texture, and the
// least time between two looks of the manager at its windows' timers: the same on every host.
use dsa_host_core::compositor::window_sizing::PRESENT_WAIT;

/// The least time between two looks at which task windows are covered by other windows: a
/// window dragged over them moves many times a second, and one look a second follows it.
const COVERS_CHECK: Duration = Duration::from_secs(1);

/// The name of the pipe the window hosts of session `session` dial.
pub fn pipe_name(session: u32) -> String {
    format!("dsa-wm-{session}")
}

/// Opens DSA's settings (the settings app installed beside this window manager) on the Apps
/// page at `package`, as the system menu's App info does. The settings app runs on its own;
/// nothing waits for it.
pub(crate) fn open_app_page(package: &str) -> Result<(), String> {
    let program =
        crate::start_menu::default_uninstaller().ok_or("the settings app's place is not known")?;
    dsa_host_core::links::open_app_page_with(&program, package)
}

/// Opens DSA's settings on the Widgets page as the picker of a widget that joins the stack of
/// widget `stack_with`, as a widget's Create widget stack does. The settings app runs on its
/// own; nothing waits for it.
pub(crate) fn open_widget_picker(stack_with: i32) -> Result<(), String> {
    let program =
        crate::start_menu::default_uninstaller().ok_or("the settings app's place is not known")?;
    dsa_host_core::links::open_widget_picker_with(&program, stack_with)
}

/// What the other threads tell the manager.
pub enum ManagerEvent {
    /// A new watch began; these are the guest's tasks now.
    Sync(Vec<TaskEvent>),
    /// A change to the guest's tasks. Boxed, as an app's event carries its icons.
    Task(Box<TaskEvent>),
    /// The service cannot be reached, so the guest's tasks are unknown.
    Lost,
    /// The request to end a task whose window the user closed did not reach the guest.
    CloseFailed(i32),
    /// A window host connected and said which app it shows.
    Attached {
        link: Arc<HostLink>,
        package: String,
        launch: bool,
        /// With `launch`, the shortcut of the app to start rather than the app; empty for none.
        shortcut: String,
    },
    /// A window host reported what the user did to a window.
    Report { host: HostId, report: FromHost },
    /// A window host's connection ended. `exit` is its program's exit code when the program
    /// ended with it.
    Gone { host: HostId, exit: Option<u32> },
    /// The user's window settings for each app, as the service has them now.
    AppWindows(dsa_host_core::app_windows::AppWindows),
    /// The app's media session changed, or ended (`None`): the media buttons in the taskbar
    /// preview of its windows follow it.
    Media {
        package: String,
        media: Option<MediaButtons>,
    },
    /// Something the manager's looks read changed outside its other events: a GPU device was
    /// lost or made, or a watched window's frames turned one colour or stopped being so.
    Look,
    /// A window on the desktop moved, changed or went, so which task windows are covered may
    /// have changed.
    CoversChanged,
    /// A monitor came or went, or a monitor's scale changed, so the title bar band a task
    /// draws under at each density may have changed.
    MonitorsChanged,
    /// The process of `package`'s window program has ended, after its connection did.
    ProgramExited { package: String },
}

/// Tells the manager something changed that its looks read, as one [`ManagerEvent`] while the
/// manager has not taken the last one: what rings it may ring many times a second.
#[derive(Clone)]
pub struct ManagerWake {
    events: Sender<ManagerEvent>,
    pending: Arc<AtomicBool>,
    event: fn() -> ManagerEvent,
}

impl ManagerWake {
    /// A wake that sends [`ManagerEvent::Look`].
    pub fn look(events: &Sender<ManagerEvent>) -> ManagerWake {
        ManagerWake::new(events, || ManagerEvent::Look)
    }

    /// A wake that sends [`ManagerEvent::CoversChanged`].
    pub fn covers(events: &Sender<ManagerEvent>) -> ManagerWake {
        ManagerWake::new(events, || ManagerEvent::CoversChanged)
    }

    /// A wake that sends [`ManagerEvent::MonitorsChanged`].
    pub fn monitors(events: &Sender<ManagerEvent>) -> ManagerWake {
        ManagerWake::new(events, || ManagerEvent::MonitorsChanged)
    }

    fn new(events: &Sender<ManagerEvent>, event: fn() -> ManagerEvent) -> ManagerWake {
        ManagerWake {
            events: events.clone(),
            pending: Arc::default(),
            event,
        }
    }

    /// Wakes the manager, unless it has a wake of this kind not yet taken.
    pub fn ring(&self) {
        if !self.pending.swap(true, Ordering::SeqCst) {
            let _ = self.events.send((self.event)());
        }
    }

    /// The manager took the wake: the next ring sends another.
    fn taken(&self) {
        self.pending.store(false, Ordering::SeqCst);
    }

    /// The ring as a callback, for those that tell through one.
    pub fn callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let wake = self.clone();
        Arc::new(move || wake.ring())
    }
}

/// The wake of the running manager for a change of the monitors. Windows announces one to the
/// system settings' hidden windows (`WM_DISPLAYCHANGE`, and `WM_DPICHANGED` to the hidden window
/// on the monitor whose scale changed), which ring it ([`monitors_changed`]).
static MONITORS_WAKE: Mutex<Option<ManagerWake>> = Mutex::new(None);

/// Tells the window manager that the monitors may have changed: one came or went, or one's
/// scale changed. Called on the thread of the hidden window that heard Windows say so.
pub fn monitors_changed() {
    if let Ok(wake) = MONITORS_WAKE.lock() {
        if let Some(wake) = wake.as_ref() {
            wake.ring();
        }
    }
}

/// How many task windows are the active window now: the game controllers reach Android only
/// while one is, as they reach any program only while it is in front.
static FOCUSED_WINDOWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether a task window is the active window.
pub fn any_window_focused() -> bool {
    FOCUSED_WINDOWS.load(Ordering::Relaxed) > 0
}

/// Whether no task window is the active window, but the last one that was still shows an app
/// that keeps its focus.
static KEPT_FOCUS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the game controllers reach Android now: a task window is the active window, or the
/// last one was and its app keeps its focus.
pub fn controllers_reach_android() -> bool {
    dsa_host_core::gamepads::controllers_reach_android(
        any_window_focused(),
        KEPT_FOCUS.load(Ordering::Relaxed),
    )
}

/// Who is told when whether the game controllers reach Android changes, and what it was told
/// last.
static CONTROLLERS_REACH: std::sync::Mutex<Option<(ReachListener, bool)>> =
    std::sync::Mutex::new(None);

/// What is told whether the game controllers reach Android.
pub type ReachListener = Box<dyn Fn(bool) + Send>;

/// Tells `listener` whether the game controllers reach Android now, and again each time that
/// changes, as the task windows' focus changes; `None` stops telling.
pub fn follow_controllers_reach(listener: Option<ReachListener>) {
    let mut told = CONTROLLERS_REACH.lock().unwrap_or_else(|e| e.into_inner());
    *told = listener.map(|listener| {
        let reach = controllers_reach_android();
        listener(reach);
        (listener, reach)
    });
}

/// Tells the listener of [`follow_controllers_reach`] when whether the controllers reach
/// Android has changed.
fn controllers_reach_changed() {
    let reach = controllers_reach_android();
    let mut told = CONTROLLERS_REACH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((listener, last)) = told.as_mut() {
        if *last != reach {
            *last = reach;
            listener(reach);
        }
    }
}

/// Which icon a window program that was started shows before it is told anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramIcon {
    /// The app's icon it was started with: its program holds it.
    AsGiven,
    /// The one its program was made with before: the program runs already, or its file is
    /// held, so it could not be made again with the app's icon.
    Older,
}

/// Starts each app's window program.
pub trait HostLauncher: Send {
    /// Starts the window host of `package`, named and drawn as `app` when it is known. The
    /// window host then connects by itself.
    fn start(&mut self, package: &str, app: Option<&AppInfo>) -> Result<(), String>;

    /// [`start`](Self::start), and which icon the program it ran shows. A launcher whose
    /// programs always hold the app's icon has nothing to add.
    fn start_showing(
        &mut self,
        package: &str,
        app: Option<&AppInfo>,
    ) -> Result<ProgramIcon, String> {
        self.start(package, app).map(|()| ProgramIcon::AsGiven)
    }

    /// The window host of `package` ended, and `app` is the app's name and icon as the guest
    /// last gave them. A program that could not take them while it ran takes them now.
    fn ended(&mut self, _package: &str, _app: Option<&AppInfo>) {}

    /// The process of `package`'s last window program has ended, after its connection: what
    /// [`ended`](Self::ended) could not do while the process held its file is done now.
    fn exited(&mut self, _package: &str) {}
}

/// The window manager's end of one window host's connection.
pub struct HostLink {
    id: HostId,
    sender: Mutex<Option<Box<dyn FrameSender>>>,
    /// Ends the connection's reading thread's wait, at once.
    closer: Closer,
    /// The window host's process, which textures' handles are placed in.
    process: Option<ProcessHandle>,
    /// The last frame each task's window host has copied out, by task.
    presented: Mutex<HashMap<i32, u64>>,
    progress: Condvar,
    closed: AtomicBool,
    next_texture: AtomicU64,
    /// Each task's frame texture now and its ID, which the window host's calls copy from.
    textures: Mutex<HashMap<i32, (Arc<SharedTexture>, u64)>>,
    /// Each task window's swapchains, which the window host's calls draw into.
    surfaces: Mutex<Surfaces>,
}

struct ProcessHandle(HANDLE);

// SAFETY: a kernel handle, usable from any thread.
unsafe impl Send for ProcessHandle {}
unsafe impl Sync for ProcessHandle {}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: an owned handle, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

impl HostLink {
    fn new(id: HostId, sender: Box<dyn FrameSender>, closer: Closer, process_id: u32) -> HostLink {
        // SAFETY: opened only to place handles in it, closed by ProcessHandle.
        let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, process_id) };
        HostLink {
            id,
            sender: Mutex::new(Some(sender)),
            closer,
            process: (!process.is_null()).then_some(ProcessHandle(process)),
            presented: Mutex::new(HashMap::new()),
            progress: Condvar::new(),
            closed: AtomicBool::new(false),
            next_texture: AtomicU64::new(1),
            textures: Mutex::new(HashMap::new()),
            surfaces: Mutex::new(HashMap::new()),
        }
    }

    pub fn id(&self) -> HostId {
        self.id
    }

    /// Sends `body` to the window host. False when the connection is gone.
    fn send(&self, body: Body) -> bool {
        let frame = encode_body(body);
        let mut sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        match sender.as_mut() {
            Some(sender) => sender.send(&frame).is_ok(),
            None => false,
        }
    }

    /// Ends the connection; the window host then exits.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.sender.lock().unwrap_or_else(|e| e.into_inner()).take();
        // The reading thread wakes now and lets the connection go.
        self.closer.close();
        self.progress.notify_all();
        // The windows' swapchains and textures go with the connection.
        self.surfaces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.textures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Task `task_id`'s frames are in `texture`, named `id`, from now on.
    fn set_texture(&self, task_id: i32, texture: &HostTexture) {
        self.textures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task_id, (Arc::clone(&texture.shared), texture.id));
    }

    /// Task `task_id`'s window is gone: its swapchains and texture go.
    fn forget(&self, task_id: i32) {
        self.surfaces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&task_id);
        self.textures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&task_id);
    }

    /// Carries out a window host's call on its window's swapchains, on `gpu`, and returns the
    /// answers. Without a GPU every call is answered with why.
    fn serve_call(
        &self,
        call: &SurfaceCall,
        gpu: Option<&Arc<Gpu>>,
        logger: &Option<Arc<CompositorLogger>>,
    ) -> Vec<SurfaceAnswer> {
        let Some(gpu) = gpu else {
            return vec![SurfaceAnswer {
                task_id: call.task_id,
                call_id: call.call_id,
                error: "the window manager has no GPU to show frames with".into(),
                ..Default::default()
            }];
        };
        let texture = self
            .textures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&call.task_id)
            .cloned();
        let mut surfaces = self.surfaces.lock().unwrap_or_else(|e| e.into_inner());
        let window = match surfaces.entry(call.task_id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                match WindowSurfaces::new(call.task_id, Arc::clone(gpu), logger.clone()) {
                    Ok(window) => entry.insert(window),
                    Err(why) => {
                        return vec![SurfaceAnswer {
                            task_id: call.task_id,
                            call_id: call.call_id,
                            error: format!("the window manager has no GPU device now: {why}"),
                            ..Default::default()
                        }]
                    }
                }
            }
        };
        let answers = window.call(call, texture, &|handle| self.place(handle));
        if call.op == dsa_host_core::compositor::surface_calls::SURFACE_OP_RELEASE_ALL {
            surfaces.remove(&call.task_id);
        }
        answers
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Places a copy of `handle` in the window host's process and returns its value there.
    fn place(&self, handle: isize) -> Option<u64> {
        let process = self.process.as_ref()?;
        let mut placed: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates a handle of this process into a process opened for that.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle as HANDLE,
                process.0,
                &mut placed,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        (ok != 0).then_some(placed as usize as u64)
    }

    fn presented(&self, task_id: i32, sequence: u64) {
        self.presented
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task_id, sequence);
        self.progress.notify_all();
    }

    /// Waits until the window host has copied out frame `sequence` of `task_id`.
    fn wait_presented(&self, task_id: i32, sequence: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut presented = self.presented.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if presented
                .get(&task_id)
                .is_some_and(|done| *done >= sequence)
            {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || self.is_closed() {
                return false;
            }
            presented = self
                .progress
                .wait_timeout(presented, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// A texture a window host shows a task's frames from.
pub struct HostTexture {
    shared: Arc<SharedTexture>,
    id: u64,
}

struct RemoteState {
    /// The window host's connection; `None` until it connects.
    link: Option<Arc<HostLink>>,
    texture: Option<Arc<HostTexture>>,
    /// What has reached the window host of the texture and the frames in it.
    early: EarlyFrames,
    sequence: u64,
    closed: bool,
}

/// A task window in a window host, as the renderer's frame target.
///
/// It exists from the moment the task has a window, before the window's host has connected,
/// so the frames the task draws meanwhile (its splash screen) are copied into its texture
/// rather than dropped, and the newest is shown as soon as the window is there.
pub struct RemoteWindow {
    task_id: i32,
    /// The guest task that draws into the window: its own, or the one that took it over
    /// after a GPU reset.
    drawing: std::sync::atomic::AtomicI32,
    /// Told of each frame the app draws, so a size of a drag held back for it may go.
    drawn: DrawnFrames,
    gpu: Arc<Gpu>,
    state: Mutex<RemoteState>,
    logger: Option<Arc<CompositorLogger>>,
}

impl RemoteWindow {
    /// The frame target of a task whose window host is connected on `link`.
    pub fn new(
        task_id: i32,
        link: Arc<HostLink>,
        gpu: Arc<Gpu>,
        drawn: DrawnFrames,
        logger: Option<Arc<CompositorLogger>>,
    ) -> Arc<RemoteWindow> {
        Self::make(
            task_id,
            Some(link),
            EarlyFrames::linked(),
            gpu,
            drawn,
            logger,
        )
    }

    /// The frame target of a task whose window host has not connected yet.
    pub fn waiting(
        task_id: i32,
        gpu: Arc<Gpu>,
        drawn: DrawnFrames,
        logger: Option<Arc<CompositorLogger>>,
    ) -> Arc<RemoteWindow> {
        Self::make(task_id, None, EarlyFrames::waiting(), gpu, drawn, logger)
    }

    fn make(
        task_id: i32,
        link: Option<Arc<HostLink>>,
        early: EarlyFrames,
        gpu: Arc<Gpu>,
        drawn: DrawnFrames,
        logger: Option<Arc<CompositorLogger>>,
    ) -> Arc<RemoteWindow> {
        Arc::new(RemoteWindow {
            task_id,
            drawing: std::sync::atomic::AtomicI32::new(task_id),
            drawn,
            gpu,
            state: Mutex::new(RemoteState {
                link,
                texture: None,
                early,
                sequence: 0,
                closed: false,
            }),
            logger,
        })
    }

    /// Whether the window host has not connected yet.
    fn is_waiting(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.link.is_none() && !state.closed
    }

    /// Whether the window host on `host` shows this window.
    fn is_on(&self, host: HostId) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.link.as_ref().is_some_and(|link| link.id() == host)
    }

    /// The window host connected on `link` and was sent the window. It is told of the texture
    /// the task's frames are in and shown the newest frame the task drew before it connected.
    /// The window is sent first, so the frame has a window to go to.
    pub fn attach(&self, link: Arc<HostLink>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.early.is_linked() {
            return;
        }
        let texture = state.texture.clone();
        let handover = state.early.link(texture.is_some());
        state.link = Some(Arc::clone(&link));
        let Some(texture) = texture else {
            return;
        };
        // The window host's calls copy from it whether or not it was told of it yet.
        link.set_texture(self.task_id, &texture);
        if handover.texture && !announce(&link, self.task_id, &texture) {
            // The window host cannot open it: the next frame makes a texture it can.
            state.texture = None;
            note(
                self.logger.as_deref(),
                &format!(
                    "could not hand task {}'s first frames to its window: {}",
                    self.task_id,
                    std::io::Error::last_os_error()
                ),
            );
            return;
        }
        if let Some(size) = handover.frame {
            let (width, height) = frame_size(&texture, size);
            state.sequence += 1;
            let sequence = state.sequence;
            drop(state);
            // Not waited for: the renderer waits for the window host only before it writes
            // the texture again, and its next frame does.
            let sent = link.send(Body::Frame(Frame {
                task_id: self.task_id,
                texture_id: texture.id,
                sequence,
                width,
                height,
            }));
            trace_stage(
                self.logger.as_deref(),
                self.task_id,
                "wm.early_frame",
                (width, height),
                &format!("texture={} sequence={sequence} sent={sent}", texture.id),
            );
        }
    }

    /// Task `task_id` draws into the window from now on.
    fn drawn_by(&self, task_id: i32) {
        self.drawing.store(task_id, Ordering::Relaxed);
    }

    /// The window is gone: nothing more is sent for it.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.texture = None;
        if let Some(link) = &state.link {
            link.forget(self.task_id);
        }
        trace_forget(self.task_id);
    }
}

/// Makes `texture` the one the window host's calls for task `task_id` copy frames from. The
/// texture stays in this process: the window host has no device to open it on. Returns
/// whether that went.
fn announce(link: &HostLink, task_id: i32, texture: &HostTexture) -> bool {
    if link.is_closed() {
        return false;
    }
    link.set_texture(task_id, texture);
    true
}

/// The size a frame says it fills, the whole texture when it says none, so the window host,
/// which does not know the texture's size, always knows the frame's.
fn frame_size(texture: &HostTexture, (width, height): (u32, u32)) -> (u32, u32) {
    if width == 0 || height == 0 {
        texture.shared.size()
    } else {
        (width, height)
    }
}

/// The textures of task windows whose window host has not connected yet are numbered from
/// here, apart from those a connected window host numbers from 1.
static EARLY_TEXTURE: AtomicU64 = AtomicU64::new(1 << 48);

impl FrameTarget for RemoteWindow {
    type Texture = HostTexture;

    fn texture(&self, width: u32, height: u32) -> Option<Arc<HostTexture>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.link.as_ref().is_some_and(|link| link.is_closed()) {
            return None;
        }
        // A GPU reset removes the device the textures are made on, and every texture with it:
        // the device is made again here, before the renderer copies into a lost texture, and
        // the window gets a new texture on the new device.
        // Until one can be made the frame is dropped; the window manager's tick says why.
        if self.gpu.recover().is_err() {
            return None;
        }
        let generation = self.gpu.generation();
        if let Some(texture) = &state.texture {
            if texture.shared.generation() == generation
                && texture_fits(texture.shared.size(), (width, height))
            {
                return Some(Arc::clone(texture));
            }
        }
        state.texture = None;
        // The renderer has the first frame for this window, or the guest's buffers changed
        // size, which they do only when its display does.
        let started = Instant::now();
        let shared = match self.gpu.shared_texture(width, height) {
            Ok(shared) => shared,
            Err(why) => {
                note(self.logger.as_deref(), &why);
                return None;
            }
        };
        let created = Instant::now();
        let link = state.link.clone();
        let id = match &link {
            Some(link) => link.next_texture.fetch_add(1, Ordering::Relaxed),
            None => EARLY_TEXTURE.fetch_add(1, Ordering::Relaxed),
        };
        let texture = Arc::new(HostTexture {
            shared: Arc::new(shared),
            id,
        });
        let now = state.early.texture_made();
        let announced = match (&link, now) {
            (Some(link), true) => {
                let announced = announce(link, self.task_id, &texture);
                if !announced {
                    note(
                        self.logger.as_deref(),
                        &format!(
                            "could not hand task {}'s frames to its window: {}",
                            self.task_id,
                            std::io::Error::last_os_error()
                        ),
                    );
                }
                announced
            }
            // Kept for the window host, which is told of it when it connects.
            _ => true,
        };
        let done = Instant::now();
        trace_stage(
            self.logger.as_deref(),
            self.task_id,
            "wm.texture",
            (width, height),
            &format!(
                "texture={id} create={} announce={} linked={} announced={announced}",
                millis(created.saturating_duration_since(started)),
                millis(done.saturating_duration_since(created)),
                link.is_some()
            ),
        );
        trace_summary(
            self.logger.as_deref(),
            self.task_id,
            "wm.summary",
            (width, height),
            &format!(
                "texture={id} create={} announce={}",
                millis(created.saturating_duration_since(started)),
                millis(done.saturating_duration_since(created))
            ),
        );
        if !announced {
            return None;
        }
        state.texture = Some(Arc::clone(&texture));
        Some(texture)
    }

    fn handle(texture: &HostTexture) -> isize {
        texture.shared.handle()
    }

    fn present(&self, texture: &HostTexture, size: (u32, u32)) {
        let (width, height) = frame_size(texture, size);
        let (link, sequence) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return;
            }
            if !state.early.frame((width, height)) {
                // No window host yet: the frame stays in the texture until one connects, and
                // is shown then, so the window need not ask the guest for one.
                self.drawn
                    .frame_arrived(self.drawing.load(Ordering::Relaxed));
                return;
            }
            let Some(link) = state.link.clone() else {
                return;
            };
            state.sequence += 1;
            (link, state.sequence)
        };
        // The app has drawn this size: the next size of a drag may go to it.
        self.drawn
            .frame_drawn(self.drawing.load(Ordering::Relaxed), (width, height));
        let started = Instant::now();
        let sent = link.send(Body::Frame(Frame {
            task_id: self.task_id,
            texture_id: texture.id,
            sequence,
            width,
            height,
        }));
        // The renderer writes the texture again once this returns, so the window host must
        // have copied the frame out by then.
        let shown = sent && link.wait_presented(self.task_id, sequence, PRESENT_WAIT);
        if input_trace_on() {
            input_trace(
                "wm.frame",
                self.task_id,
                &format!(
                    "sequence={sequence} round_trip={}",
                    millis(started.elapsed())
                ),
            );
        }
        if trace_detailed() {
            trace_stage(
                self.logger.as_deref(),
                self.task_id,
                "wm.frame",
                (width, height),
                &format!(
                    "texture={} sequence={sequence} shown={shown} round_trip={}",
                    texture.id,
                    millis(started.elapsed())
                ),
            );
        }
        if sent && !shown {
            note(
                self.logger.as_deref(),
                &format!(
                    "task {}'s window took longer than {} ms to show a frame",
                    self.task_id,
                    PRESENT_WAIT.as_millis()
                ),
            );
        }
    }
}

/// Takes the window hosts' connections until `stop` is set, and reads each one on a thread
/// of its own. `adapter_luid` says the GPU the frames are on, which each window host is told
/// as it attaches: the renderer names it once it has started, so it is read for each one.
///
/// `again` rings when a window host's connection ends and when the manager starts a window
/// program. A failed take is tried again at once: it was about one client, which went, and the
/// next take sleeps until another comes. Only a second failure in a row, with no connection
/// between, may be the listener itself failing (no pipe instance can be made, which fails at
/// once and would only fail again): the next try then waits for `again`, when a connection
/// that ended has freed what it held, or a new window program is about to dial.
pub fn accept_hosts(
    mut listener: Box<dyn Listener>,
    events: Sender<ManagerEvent>,
    adapter_luid: impl Fn() -> Option<[u8; 8]>,
    gpu: Option<Arc<Gpu>>,
    stop: Stop,
    again: Bell,
    logger: Option<Arc<CompositorLogger>>,
) {
    let mut next = 1u64;
    let _closing = stop.close_on_stop(listener.closer());
    let _waking = stop.close_on_stop(again.closer());
    let mut rung = 0u64;
    let mut failed = false;
    while !stop.is_stopped() {
        let connection = match listener.accept(None) {
            Ok(connection) => connection,
            Err(error) => {
                if stop.is_stopped() {
                    break;
                }
                note(
                    logger.as_deref(),
                    &format!("could not take an app window's connection: {error}"),
                );
                if failed && !again.wait(&mut rung) {
                    break;
                }
                failed = true;
                continue;
            }
        };
        failed = false;
        let id = HostId(next);
        next += 1;
        let events = events.clone();
        let stop = stop.clone();
        let logger = logger.clone();
        let gpu = gpu.clone();
        let adapter_luid = adapter_luid();
        let ended = again.clone();
        let _ = thread::Builder::new()
            .name("dsa-wm-host".into())
            .spawn(move || {
                serve_host(connection, id, events, adapter_luid, gpu, stop, logger);
                ended.ring();
            });
    }
}

/// How long the window manager waits, once a window program's connection broke, for the
/// program to end, so its exit code says whether it crashed.
const EXIT_WAIT: Duration = Duration::from_secs(3);

/// `STILL_ACTIVE`: what `GetExitCodeProcess` answers while the process runs.
const STILL_ACTIVE: u32 = 259;

/// An app window program's process, held from the moment it attached, so its exit code can be
/// read once its connection ends, though its process ID may name another process by then.
struct ProgramProcess(HANDLE);

impl ProgramProcess {
    fn open(process_id: u32) -> Option<ProgramProcess> {
        // SAFETY: a plain call; the handle it returns is closed once, in drop.
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                process_id,
            )
        };
        (!handle.is_null()).then_some(ProgramProcess(handle))
    }

    /// The program's exit code, waiting `wait` at most for it to end (with no limit for
    /// [`Duration::MAX`]); `None` while it runs.
    fn exit_code(&self, wait: Duration) -> Option<u32> {
        let mut code = STILL_ACTIVE;
        let deadline = crate::stop_event::deadline_after(Some(wait));
        crate::stop_event::wait_until_deadline(deadline, |millis| {
            // SAFETY: the handle this holds.
            unsafe { WaitForSingleObject(self.0, millis) }
        });
        // SAFETY: the handle this holds; `code` is a local.
        let read = unsafe { GetExitCodeProcess(self.0, &mut code) };
        (read != 0 && code != STILL_ACTIVE).then_some(code)
    }
}

impl Drop for ProgramProcess {
    fn drop(&mut self) {
        // SAFETY: the handle OpenProcess gave, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

fn serve_host(
    mut connection: Box<dyn Connection>,
    id: HostId,
    events: Sender<ManagerEvent>,
    adapter_luid: Option<[u8; 8]>,
    gpu: Option<Arc<Gpu>>,
    stop: Stop,
    logger: Option<Arc<CompositorLogger>>,
) {
    let attach = match accept_window_host(&mut *connection, BUILD, HANDSHAKE) {
        Ok(attach) => attach,
        Err(why) => {
            note(
                logger.as_deref(),
                &format!("refused an app window's connection: {why}"),
            );
            return;
        }
    };
    if let Err(why) = answer_attached(&mut *connection, adapter_luid) {
        note(logger.as_deref(), &why);
        return;
    }
    let Some(sender) = connection.try_clone_sender() else {
        note(
            logger.as_deref(),
            "an app window's connection cannot be shared",
        );
        return;
    };
    // What ends the wait below when the manager closes the link or the window manager stops,
    // so the wait has no time limit.
    let closer = match connection.closer() {
        Ok(closer) => closer,
        Err(why) => {
            note(
                logger.as_deref(),
                &format!("an app window's connection cannot be ended from here: {why}"),
            );
            return;
        }
    };
    let _closing = stop.close_on_stop(closer.clone());
    let link = Arc::new(HostLink::new(id, sender, closer, attach.process_id));
    let package = attach.package_name.clone();
    // Held from now, so the exit code read when the connection ends is this program's.
    let process = ProgramProcess::open(attach.process_id);
    let mut exit = None;
    let attached = ManagerEvent::Attached {
        link: Arc::clone(&link),
        package: attach.package_name,
        launch: attach.launch,
        shortcut: attach.shortcut_id,
    };
    if events.send(attached).is_err() {
        return;
    }
    while !stop.is_stopped() && !link.is_closed() {
        let frame = match connection.recv(None) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => continue,
            Err(_) if link.is_closed() || stop.is_stopped() => break,
            Err(error) => {
                // Its windows close with it and Android ends their tasks, or, when it crashed,
                // it starts again with its windows; the log says which it was.
                exit = process
                    .as_ref()
                    .and_then(|process| process.exit_code(EXIT_WAIT));
                let how = exit.map_or_else(
                    || "it still runs, or its exit code cannot be read".to_string(),
                    describe_exit,
                );
                note(
                    logger.as_deref(),
                    &format!(
                        "{package}'s window program (process {}) is gone: {error} ({how})",
                        attach.process_id
                    ),
                );
                break;
            }
        };
        let Ok(envelope) = decode(&frame) else {
            note(
                logger.as_deref(),
                "dropped a malformed message from an app window",
            );
            continue;
        };
        let Some(body) = envelope.body else {
            continue;
        };
        if let Body::FramePresented(presented) = &body {
            link.presented(presented.task_id, presented.sequence);
        } else if let Body::SurfaceCall(call) = &body {
            // Carried out on this thread, which reads nothing else meanwhile: the window host
            // waits for the answer, and the renderer waits for that window host.
            for answer in link.serve_call(call, gpu.as_ref(), &logger) {
                if !link.send(Body::SurfaceAnswer(answer)) {
                    break;
                }
            }
        } else if let Some(report) = report_from_wire(&body) {
            if events
                .send(ManagerEvent::Report { host: id, report })
                .is_err()
            {
                break;
            }
        }
    }
    link.close();
    connection.close();
    if events.send(ManagerEvent::Gone { host: id, exit }).is_err() {
        return;
    }
    // The program's file stays held until its process ends, which may be a little after its
    // connection: this thread waits for that end, with no time limit, and tells the manager.
    if exit.is_none() {
        if let Some(process) = &process {
            process.exit_code(Duration::MAX);
        }
    }
    let _ = events.send(ManagerEvent::ProgramExited { package });
}

/// What is done when the guest's compositor did not recover from a GPU reset, with the apps
/// that had windows.
pub type Recovery = Box<dyn Fn(&Stall, Vec<String>) + Send>;

/// Called on the manager's thread when a task window reported its client size: the task, the
/// size, and the requests that size asks of the guest, before they go to the request thread.
pub type WindowSized = Arc<dyn Fn(i32, (u32, u32), &[TaskRequest]) + Send + Sync>;

/// What the manager thread is given.
pub struct ManagerSetup {
    pub events: Receiver<ManagerEvent>,
    /// Where the requests to the guest go.
    pub requests: Sender<TaskRequest>,
    pub router: Arc<FrameRouter<RemoteWindow>>,
    /// The GPU the frames are on, or `None` when frames cannot be shown (the windows still
    /// open and close with their tasks).
    pub gpu: Option<Arc<Gpu>>,
    pub launcher: Box<dyn HostLauncher>,
    pub logger: Option<Arc<CompositorLogger>>,
    /// Where the manager lists the tasks that have a window, in task ID order.
    pub listing: Arc<Mutex<Vec<i32>>>,
    /// Rung after each listing, once the frames' routes are set too, for tests that wait on it.
    pub listed: Arc<dsa_host_core::queue::Bells>,
    /// Rung after the manager noted a GPU reset, for tests that act once it has.
    pub gpu_resets_seen: Arc<dsa_host_core::queue::Bells>,
    /// Told of each client size a task window reported, with the requests it asks of the
    /// guest, for tests. None in real runs.
    pub sized: Option<WindowSized>,
    /// Set when the window manager stops; it wakes the manager.
    pub stop: Stop,
    /// Wakes the manager when something its looks read changed: a GPU device, the renderer's
    /// device, a watched window's frames, the stop.
    pub look: ManagerWake,
    /// Wakes the manager when a window on the desktop moved, changed or went.
    pub covers: ManagerWake,
    /// Wakes the manager when a monitor came or went or changed its scale
    /// ([`monitors_changed`]).
    pub monitors: ManagerWake,
    /// Rung when the manager starts a window program, so a listener that could not take a
    /// connection tries again then ([`accept_hosts`]).
    pub accept_again: Bell,
    /// Told whether any window is shown, for the trim of idle memory.
    pub idle: Arc<Mutex<IdleTrim>>,
    /// Told how many task windows and window programs exist, which says when the task
    /// windows' Direct3D device goes and when it is made ahead of a window. None when there is
    /// no device.
    pub device: Option<Arc<Mutex<IdleDevice>>>,
    /// Rung after `idle` or `device` is told something, so the trim looks again then rather
    /// than on a timer.
    pub trim_wake: Arc<dsa_host_core::queue::Bells>,
    /// Told, on each change, whether a task window is the active window, for Windows' touch
    /// gestures. None when nothing follows that.
    pub fronts: Option<Sender<bool>>,
    /// How many times the renderer has made its Vulkan device again after a GPU reset. None
    /// when the renderer cannot say.
    pub renderer_generation: Option<Box<dyn Fn() -> u64 + Send>>,
    /// Where a media button clicked in a window's taskbar preview goes: to the media
    /// controls' connection to the service, which sends it to the app's media session, as a
    /// media key's press goes. None when the media sessions are not followed.
    pub media_pressed: Option<dsa_host_core::queue::Sender<(String, MediaCommand)>>,
    /// Told when the guest's compositor did not recover from a GPU reset, with the apps that
    /// had windows: it tells the user, and restarts Android when the stall says to. None when
    /// nothing is done about it.
    pub recover: Option<Recovery>,
    /// The frames the apps drew, shared with the thread that sends the requests to the guest.
    pub drawn: DrawnFrames,
}

struct Manager {
    windows: TaskWindows,
    /// The windows kept through a GPU reset, and which task each shows.
    resets: GpuResetWindows,
    /// How often each app's window program started again after a crash lately.
    crashes: CrashRestarts,
    /// Whether the guest draws again after a GPU reset.
    stall: FrameStall,
    /// The windows that outlived a window manager restart and show nothing.
    blank: BlankWatch,
    /// The generations of the window manager's Direct3D device and of the renderer's Vulkan
    /// device last seen: a change is a GPU reset.
    gpu_generation: u64,
    renderer_generation: u64,
    hosts: WindowHosts,
    links: HashMap<HostId, Arc<HostLink>>,
    /// The package each window host that connected said it shows, until its connection ends.
    host_packages: HashMap<HostId, String>,
    remotes: HashMap<i32, Arc<RemoteWindow>>,
    shown: ShownWindows,
    /// The task windows covered by other windows or on another virtual desktop, and since when.
    covers: CoverWatch,
    /// When the task windows were last looked at for that.
    covers_checked: Instant,
    /// Whether a window on the desktop changed since that look.
    covers_changed: bool,
    /// Set when the desktop's window events could not be heard: covers are not followed.
    covers_unheard: bool,
    /// Hears the desktop's window events while a task window exists.
    cover_events: Option<super::occlusion::CoverEvents>,
    /// When the manager last looked at its windows' timers, and whether an event came since.
    looks: ManagerLooks,
    /// The task windows that are the active window.
    focused: std::collections::BTreeSet<i32>,
    /// The task window that was the active window last, while it is known.
    last_focused: Option<i32>,
    /// Whether a task window was the active window, as `fronts` was last told.
    front: bool,
    setup: ManagerSetup,
}

/// Runs the manager until the window manager stops, or every sender of its events is gone.
/// Every window host is disconnected when it ends.
pub fn manage(setup: ManagerSetup) {
    let gpu_generation = setup.gpu.as_ref().map_or(0, |gpu| gpu.resets());
    let renderer_generation = setup.renderer_generation.as_ref().map_or(0, |seen| seen());
    let mut manager = Manager {
        windows: TaskWindows::new(),
        resets: GpuResetWindows::new(),
        crashes: CrashRestarts::new(),
        stall: FrameStall::new(),
        blank: BlankWatch::new(Instant::now()),
        gpu_generation,
        renderer_generation,
        hosts: WindowHosts::new(),
        links: HashMap::new(),
        host_packages: HashMap::new(),
        remotes: HashMap::new(),
        shown: ShownWindows::new(),
        covers: CoverWatch::default(),
        covers_checked: Instant::now(),
        covers_changed: false,
        covers_unheard: false,
        cover_events: None,
        looks: ManagerLooks::new(Instant::now()),
        focused: std::collections::BTreeSet::new(),
        last_focused: None,
        front: false,
        setup,
    };
    // A window that opens with no frame asks the guest for its task's frame until one arrives.
    manager.windows.watch_frames(manager.setup.drawn.clone());
    // The title bar band at each monitor's density, now and whenever Windows says the monitors
    // changed: a change before the wake was in place was heard by no one.
    if let Ok(mut wake) = MONITORS_WAKE.lock() {
        *wake = Some(manager.setup.monitors.clone());
    }
    manager.caption_geometry();
    // What changes outside the manager's events wakes it: its own GPU device lost or made, the
    // renderer's, and the stop.
    if let Some(gpu) = &manager.setup.gpu {
        gpu.on_change(manager.setup.look.callback());
    }
    let stop_wake = manager.setup.look.clone();
    let _stop_wakes = manager
        .setup
        .stop
        .close_on_stop(Closer::new(move || stop_wake.ring()));
    // The manager sleeps until an event comes or one of its windows' timers is due; with
    // neither it sleeps for good.
    while !manager.setup.stop.is_stopped() {
        let next = manager.looks.next(manager.next_due());
        let received = match next {
            Some(at) => manager
                .setup
                .events
                .recv_timeout(at.saturating_duration_since(Instant::now())),
            None => manager
                .setup
                .events
                .recv()
                .map_err(|_| RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(event) => {
                manager.handle(event);
                // A window that closed or an app's setting that changed may change whether the
                // last active window keeps its focus.
                manager.focus_changed();
                manager.looks.arm();
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let now = Instant::now();
        if manager.looks.is_due(now, manager.next_due()) {
            manager.looks.looked(now);
            manager.tick();
        }
        manager.publish();
        manager.note_windows();
        manager.follow_cover_events();
    }
    manager.cover_events = None;
    let actions = manager.hosts.reset();
    manager.carry_out(actions);
    for link in manager.links.values() {
        link.close();
    }
    manager.setup.router.set_routes([]);
    manager.publish();
}

impl Manager {
    fn log(&self, message: &str) {
        note(self.setup.logger.as_deref(), message);
    }

    /// Tells the device's idle rule how many windows exist (the tasks with a window and the
    /// window programs connected, which may show a splash before their task has one), and has
    /// the device made ahead of the first frame of a window that appears while it is gone: on
    /// a thread of its own, so the manager goes on meanwhile, while the window program makes
    /// its window. Its first call for a surface, or the renderer's first frame, waits for that
    /// device rather than making another.
    fn note_windows(&self) {
        let Some(device) = &self.setup.device else {
            return;
        };
        let windows = self.remotes.len() + self.links.len();
        let (appeared, changed) = {
            let mut device = device.lock().unwrap_or_else(|e| e.into_inner());
            let before = device.in_use();
            let appeared = device.windows_open(windows, Instant::now());
            (appeared, device.in_use() != before)
        };
        // The last window went, or the first came: the device's release moves.
        if changed {
            self.setup.trim_wake.ring();
        }
        if !appeared {
            return;
        }
        let Some(gpu) = self.setup.gpu.clone() else {
            return;
        };
        if gpu.is_made() {
            return;
        }
        let logger = self.setup.logger.clone();
        let spawned = thread::Builder::new()
            .name("dsa-wm-device".into())
            .spawn(move || {
                if let Err(why) = gpu.prepare() {
                    note(
                        logger.as_deref(),
                        &format!(
                            "could not make the task windows' Direct3D device ahead of a \
                             window: {why}; the window's first frame tries again"
                        ),
                    );
                }
            });
        if let Err(why) = spawned {
            self.log(&format!(
                "could not start making the task windows' Direct3D device ahead of a window: \
                 {why}; the window's first frame makes it"
            ));
        }
    }

    /// Tells the task rules the DPI of the monitor each new task's window opens on, before
    /// they decide its window: the same monitor its window host puts it on.
    /// Reads the monitors and notes the title bar band a task window shows on each, which the
    /// guest is told by density so a task's first window has its icon and caption buttons
    /// where they will be. Read when the manager starts and when Windows says the monitors
    /// changed, never on a timer.
    fn caption_geometry(&mut self) {
        let bands: Vec<_> = crate::window_monitors::desktop_monitors()
            .into_iter()
            .map(|monitor| {
                (
                    monitor.dpi,
                    crate::app_window::window::caption_band_at(monitor.dpi),
                )
            })
            .collect();
        self.windows.set_caption_geometry(bands);
    }

    fn note_opening_monitors(&mut self, events: &[TaskEvent]) {
        let mut monitors = None;
        let apps = crate::paths::UserRoot::current().map(|root| root.apps());
        for event in events {
            let TaskEvent::Updated(task) = event else {
                continue;
            };
            if task.is_overlay() || self.windows.package_of(task.task_id).is_some() {
                continue;
            }
            let monitors = monitors.get_or_insert_with(crate::window_monitors::desktop_monitors);
            // The monitor the app's last window closed on, while it is connected.
            let last = apps
                .as_deref()
                .and_then(|dir| remembered_monitor(dir, &task.package_name));
            let dpi = opening_monitor(last.as_deref(), monitors).map(|monitor| monitor.dpi);
            self.windows.set_opening_dpi(&task.package_name, dpi);
            // And the size it closed at there, which it opens at again.
            let closed = apps
                .as_deref()
                .and_then(|dir| remembered_closed_size(dir, &task.package_name));
            self.windows.set_closed_size(&task.package_name, closed);
        }
    }

    /// Remembers the size each window that closed closed at, beside the monitor its window
    /// host remembers, so that its app's next window opens at it.
    fn remember_closed_sizes(&mut self) {
        let closed = self.windows.take_closed_sizes();
        if closed.is_empty() {
            return;
        }
        let Some(apps) = crate::paths::UserRoot::current().map(|root| root.apps()) else {
            return;
        };
        for (package, size) in closed {
            if let Err(why) = remember_closed_size(&apps, &package, size) {
                self.log(&format!("the size {package}'s window closed at: {why}"));
            }
        }
    }

    fn handle(&mut self, event: ManagerEvent) {
        let now = Instant::now();
        match event {
            ManagerEvent::Sync(current) => {
                // A new watch may follow a restart of the service, which forgot the word on
                // shown windows.
                self.shown.retell();
                for event in &current {
                    if let TaskEvent::App(app) = event {
                        let actions = self.hosts.app(app, now);
                        self.carry_out(actions);
                    }
                }
                self.note_opening_monitors(&current);
                let changes = self.windows.sync(&current);
                self.guest_change(changes, now);
            }
            ManagerEvent::Task(event) => {
                if let TaskEvent::App(app) = &*event {
                    let actions = self.hosts.app(app, now);
                    self.carry_out(actions);
                }
                // An app opened again opens its windows that never showed.
                if let TaskEvent::Launched { package_name } = &*event {
                    let actions = self.hosts.launched(package_name);
                    self.carry_out(actions);
                }
                self.note_opening_monitors(std::slice::from_ref(&*event));
                let changes = self.windows.apply(&event);
                for note in self.windows.take_notes() {
                    self.log(&note);
                }
                self.guest_change(changes, now);
                // A task that took a size its window gave it live outside a drag (a
                // maximise, a snap) is reconfigured for it now, at a size it has.
                let requests = self.windows.reconfigures(now);
                self.request(requests);
            }
            ManagerEvent::Lost => {
                let changes = self.windows.reset();
                self.change(changes, now);
                // A window kept for its app's next task waits for nothing now.
                let kept = self.resets.close_all();
                self.send_to_hosts(kept, now);
            }
            ManagerEvent::CloseFailed(task_id) => {
                self.log(&format!(
                    "the request to end task {task_id} did not reach Android; its window \
                     opens again"
                ));
                let changes = self.windows.close_failed(task_id);
                self.change(changes, now);
            }
            ManagerEvent::Attached {
                link,
                package,
                launch,
                shortcut,
            } => {
                let id = link.id();
                self.links.insert(id, link);
                self.host_packages.insert(id, package.clone());
                let actions = self.hosts.attached_for(
                    id,
                    &package,
                    launch,
                    Some(shortcut.as_str()).filter(|id| !id.is_empty()),
                    now,
                );
                self.carry_out(actions);
            }
            ManagerEvent::Report { host, report } => {
                if let Some(report) = self.hosts.from_host(host, report) {
                    self.reported(report, now);
                }
            }
            ManagerEvent::AppWindows(apps) => {
                let mut changes = self.windows.set_app_windows(&apps.apps);
                changes.extend(self.windows.set_full_screen_defaults(apps.defaults));
                self.change(changes, now);
            }
            ManagerEvent::Media { package, media } => {
                let actions = self.hosts.media(&package, media);
                self.carry_out(actions);
            }
            // The look this brings reads what changed.
            ManagerEvent::Look => self.setup.look.taken(),
            ManagerEvent::CoversChanged => {
                self.setup.covers.taken();
                self.covers_changed = true;
            }
            ManagerEvent::MonitorsChanged => {
                self.setup.monitors.taken();
                self.caption_geometry();
                let requests = self.windows.reconfigures(now);
                self.request(requests);
            }
            ManagerEvent::ProgramExited { package } => {
                // Only once no window program of the app runs: a new one holds the file now.
                if !self.host_packages.values().any(|p| *p == package) {
                    self.setup.launcher.exited(&package);
                }
            }
            ManagerEvent::Gone { host, exit } => {
                self.links.remove(&host);
                let package = self.hosts.package_of(host).map(str::to_string);
                let tasks = self.hosts.detached(host);
                let crashed = exit.is_some_and(ended_by_crash) && !tasks.is_empty();
                // A program that crashed did not mean its windows to close: it starts again
                // and opens them for the same tasks, which go on in Android. A GPU reset is
                // one way a window program can crash, and the app must not end with it.
                let restart = crashed
                    && package
                        .as_deref()
                        .is_some_and(|package| self.crashes.may_restart(package, now));
                if restart {
                    self.log(&format!(
                        "{}'s window program crashed with task windows {tasks:?} open; it \
                         starts again with them, and their tasks go on",
                        package.as_deref().unwrap_or_default()
                    ));
                    self.program_ended(host);
                    for window in tasks {
                        self.drop_remote(window);
                        // A window kept through a GPU reset has no task to show yet; the app's
                        // next task opens a window of its own.
                        let Some(task_id) = self.resets.window_gone(window) else {
                            continue;
                        };
                        // The new window becomes the active window when the user picks it.
                        if self.focused.remove(&task_id) {
                            self.focus_changed();
                        }
                        let changes = self.windows.reopen(task_id);
                        self.change(changes, now);
                    }
                    return;
                }
                if crashed {
                    self.log(
                        "the window program crashed too often of late to start it again; its \
                         windows close",
                    );
                }
                if !tasks.is_empty() {
                    self.log(&format!(
                        "a window program ended with task windows {tasks:?} open; they close, \
                         and Android ends their tasks"
                    ));
                }
                for window in tasks {
                    self.drop_remote(window);
                    // A window kept through a GPU reset has no task to end.
                    let Some(task_id) = self.resets.window_gone(window) else {
                        continue;
                    };
                    // A window that went with its program is no longer the active window,
                    // though it never said so.
                    if self.focused.remove(&task_id) {
                        self.focus_changed();
                    }
                    // Ending an app's window program closes its windows, as ending any
                    // program does: Android ends their tasks.
                    self.user_closed(task_id, now);
                }
                self.program_ended(host);
            }
        }
    }

    /// The window program on `host` no longer runs. One that ran under a name or icon the
    /// guest has since changed (or never gave) is made again now.
    fn program_ended(&mut self, host: HostId) {
        if let Some(package) = self.host_packages.remove(&host) {
            if !self.host_packages.values().any(|p| *p == package) {
                let app = self.hosts.app_info(&package).cloned();
                self.setup.launcher.ended(&package, app.as_ref());
            }
        }
    }

    fn reported(&mut self, report: FromHost, now: Instant) {
        // The window hosts name windows; the task rules, tasks.
        let report = match self.resets.report(report) {
            Report::Task(report) => report,
            Report::CloseKept(close) => {
                self.log("a window kept through a GPU reset was closed before its app came back");
                self.send_to_hosts(vec![close], now);
                return;
            }
            Report::Dropped => return,
        };
        match report {
            FromHost::Closed { task_id } => self.user_closed(task_id, now),
            // The task takes its window's client size, and draws at its monitor's density.
            // The requests go to the request thread, which sends only the latest size of a
            // task when several are waiting.
            FromHost::Resized {
                task_id,
                width,
                height,
            } => {
                trace_stage(
                    self.setup.logger.as_deref(),
                    task_id,
                    "wm.window_resized",
                    (width, height),
                    "",
                );
                let requests = self.windows.window_resized(task_id, (width, height), now);
                if let Some(sized) = &self.setup.sized {
                    sized(task_id, (width, height), &requests);
                }
                self.request(requests);
            }
            FromHost::Dpi { task_id, dpi } => {
                let (changes, requests) = self.windows.window_dpi(task_id, dpi);
                self.request(requests);
                self.change(changes, now);
            }
            // The sizes asked for while the user drags are live; the end of a drag that
            // resized the task asks once more, not live, which reconfigures the task.
            FromHost::Dragging { task_id, dragging } => {
                let requests = self.windows.window_dragging(task_id, dragging, now);
                self.request(requests);
            }
            FromHost::Caption { task_id, band } => {
                let requests = self.windows.window_caption(task_id, band);
                self.request(requests);
            }
            FromHost::Focus { task_id, focused } => {
                if focused {
                    self.focused.insert(task_id);
                    self.last_focused = Some(task_id);
                } else {
                    self.focused.remove(&task_id);
                }
                self.focus_changed();
            }
            FromHost::Shown { task_id, shown } => self.shown.reported(task_id, shown),
            // A window that keeps the size the desktop gave it asks for it once more when its
            // task did not take it in time, rather than fall back to the task's size.
            FromHost::Held { task_id, held } => {
                self.log(&format!(
                    "task {task_id}: its window {}",
                    if held {
                        "keeps the size the desktop gave it"
                    } else {
                        "takes its frames' size again"
                    }
                ));
                self.windows.window_held(task_id, held);
            }
            // How large the window may turn on its monitor, for the size Android is told in
            // advance for an activity of the other orientation.
            FromHost::Room {
                task_id,
                width,
                height,
            } => self.windows.window_room(task_id, (width, height)),
            FromHost::MenuChosen { task_id, action } => {
                let window = self.resets.window_of(task_id);
                match self.hosts.menu_chosen(window, action) {
                    Some(MenuWork::Request(request)) => self.request(vec![request]),
                    Some(MenuWork::AppPage { package }) => {
                        if let Err(why) = open_app_page(&package) {
                            self.log(&format!("could not open the settings of {package}: {why}"));
                        }
                    }
                    None => {}
                }
            }
            // How a window took the keys of `dsa key`: the service answers the press.
            FromHost::KeysAnswered {
                press_id, outcome, ..
            } => self.request(vec![TaskRequest::AnswerKeys { press_id, outcome }]),
            FromHost::MediaButton { task_id, button } => {
                let window = self.resets.window_of(task_id);
                let Some(pressed) = self.hosts.media_pressed(window, button) else {
                    return;
                };
                let sent = self
                    .setup
                    .media_pressed
                    .as_ref()
                    .is_some_and(|media| media.send(pressed).is_ok());
                if !sent {
                    self.log(
                        "the media controls have ended; a media button does not reach Android",
                    );
                }
            }
        }
    }

    /// Publishes which task windows are the active window, and tells `fronts` when whether
    /// any is changes.
    fn focus_changed(&mut self) {
        FOCUSED_WINDOWS.store(self.focused.len(), Ordering::Relaxed);
        let kept = self.focused.is_empty()
            && self
                .last_focused
                .is_some_and(|task_id| self.windows.keeps_focus(task_id));
        KEPT_FOCUS.store(kept, Ordering::Relaxed);
        controllers_reach_changed();
        let front = !self.focused.is_empty();
        if front != self.front {
            self.front = front;
            if let Some(fronts) = &self.setup.fronts {
                // A touch gestures thread that ended has put the user's value back already.
                let _ = fronts.send(front);
            }
        }
    }

    fn request(&self, requests: Vec<TaskRequest>) {
        for request in requests {
            if self.setup.requests.send(request).is_err() {
                self.log("the request thread has ended; a window's change does not reach Android");
                return;
            }
        }
    }

    fn user_closed(&mut self, task_id: i32, now: Instant) {
        match self.windows.user_closed(task_id) {
            Some(request) => {
                if self.setup.requests.send(request).is_err() {
                    self.log("the request thread has ended; a closed window's task stays");
                }
            }
            None => return,
        }
        self.change(vec![WindowChange::Close { task_id }], now);
    }

    /// The task rules' changes the guest did not cause by ending a task: to the window hosts,
    /// with the IDs of the windows the tasks show.
    fn change(&mut self, changes: Vec<WindowChange>, now: Instant) {
        self.closing(&changes);
        let changes = self.resets.changes(changes);
        self.send_to_hosts(changes, now);
    }

    /// The task rules' changes after the guest's tasks changed. A task that ended soon after a
    /// GPU reset keeps its window and its app is started again; the app's new task takes the
    /// window over.
    fn guest_change(&mut self, changes: Vec<WindowChange>, now: Instant) {
        self.closing(&changes);
        let outcome = self.resets.guest_changes(changes, now);
        for window in &outcome.kept {
            self.log(&format!(
                "task window {window}'s task ended right after a GPU reset; the window stays \
                 open and its app is started again"
            ));
        }
        for package in outcome.relaunch {
            self.request(vec![TaskRequest::Launch {
                package_name: package,
            }]);
        }
        for (task_id, size) in outcome.adopted {
            self.log(&format!(
                "task {task_id} took over task window {} after the GPU reset",
                self.resets.window_of(task_id)
            ));
            // The new task takes the size of the window it shows.
            if let Some(size) = size {
                let requests = self.windows.window_resized(task_id, size, now);
                self.request(requests);
            }
        }
        self.send_to_hosts(outcome.changes, now);
    }

    /// A window that closes is no longer the active window, though it may never say so.
    fn closing(&mut self, changes: &[WindowChange]) {
        self.remember_closed_sizes();
        let mut changed = false;
        for change in changes {
            if let WindowChange::Close { task_id } = change {
                changed |= self.focused.remove(task_id);
            }
        }
        if changed {
            self.focus_changed();
        }
    }

    /// Changes by window ID, to the window hosts.
    fn send_to_hosts(&mut self, changes: Vec<WindowChange>, now: Instant) {
        for change in changes {
            let actions = self.hosts.change(&change, now);
            self.carry_out(actions);
        }
    }

    /// Notes a GPU reset: the window manager's Direct3D device or the renderer's Vulkan device
    /// was made again since the last look. The window manager's device is asked here too, so
    /// a reset is seen while no frame comes.
    fn follow_gpu_resets(&mut self, now: Instant) {
        let mut reset = false;
        if let Some(gpu) = self.setup.gpu.clone() {
            match gpu.recover() {
                Ok(Some((reason, generation))) => self.log(&format!(
                    "the GPU was reset (0x{:08x}); made a new Direct3D device for the task \
                     windows' textures (number {generation})",
                    reason as u32
                )),
                Ok(None) => {}
                Err(why) => self.log(&format!(
                    "the GPU was reset, and a new Direct3D device cannot be made yet: {why}"
                )),
            }
            // Devices let go of while Android was stopped and made again are not a reset.
            let generation = gpu.resets();
            if generation != self.gpu_generation {
                self.gpu_generation = generation;
                reset = true;
            }
        }
        if let Some(seen) = &self.setup.renderer_generation {
            // It changes the moment the renderer finds its device lost, in its own process or
            // in this one, so the reset is followed long before this process's own Direct3D
            // device fails, and before Android ends a task that lost its rendering.
            let generation = seen();
            if generation != self.renderer_generation {
                self.renderer_generation = generation;
                reset = true;
            }
        }
        if reset {
            self.resets.gpu_reset(now);
            self.stall.gpu_reset(now, self.setup.router.frames_shown());
            self.setup.gpu_resets_seen.ring();
        }
    }

    /// After a GPU reset, looks whether the guest draws again: when no task window has had a
    /// frame for long, its compositor did not recover, and the user is told and Android
    /// restarted, with the apps that had windows opened again.
    fn follow_frame_stall(&mut self, now: Instant) {
        let shown = self.shown.shown_among(&self.windows.windows());
        let frames = self.setup.router.frames_shown();
        let Some(stall) = self.stall.tick(now, &shown, frames) else {
            return;
        };
        self.log(&stall.reason());
        let mut packages = self.windows.window_packages();
        for package in self.resets.kept_packages() {
            if !packages.contains(&package) {
                packages.push(package);
            }
        }
        if let Some(recover) = &self.setup.recover {
            recover(&stall, packages);
        }
    }

    /// Closes the windows that outlived a window manager restart and still show one colour:
    /// the graphics stream of their app ended with the old renderer, and the window would stay
    /// black for good while its task runs. Opening the app again gives it a new stream.
    fn follow_blank_windows(&mut self, now: Instant) {
        self.blank.inherit(&self.windows.windows(), now);
        for (task_id, blank) in super::surfaces::blank_frames() {
            self.blank.frame(task_id, blank, now);
        }
        for task_id in self.blank.due(now) {
            self.log(&format!(
                "task {task_id}'s window has shown one colour since the window manager started: \
                 its app lost its graphics stream with the old renderer and did not draw again, \
                 so the window closes"
            ));
            self.user_closed(task_id, now);
        }
        super::surfaces::watch_blank_frames(&self.blank.watched(now), self.setup.look.callback());
    }

    /// When the next of the manager's timers comes due if no event comes first: its windows',
    /// the windows kept through a GPU reset, the watch of frames after a reset and of windows
    /// that stayed one colour, the window hosts on their way, a covered window coming to count
    /// as hidden, and the next look at covers after a window on the desktop changed. `None`
    /// while all of them wait for an event.
    fn next_due(&self) -> Option<Instant> {
        let mut due = None;
        earliest(&mut due, self.windows.next_due());
        earliest(&mut due, self.resets.next_due());
        earliest(&mut due, self.stall.next_due());
        earliest(&mut due, self.blank.next_due());
        earliest(&mut due, self.hosts.next_due());
        earliest(&mut due, self.covers.next_due());
        if self.covers_changed {
            earliest(&mut due, Some(self.covers_checked + COVERS_CHECK));
        }
        due
    }

    /// Hears the desktop's window events while a task window exists, and not otherwise: which
    /// task windows are covered matters only while there are some.
    fn follow_cover_events(&mut self) {
        let wanted = !self.windows.windows().is_empty();
        if wanted == self.cover_events.is_some() || (wanted && self.covers_unheard) {
            return;
        }
        if !wanted {
            self.cover_events = None;
            return;
        }
        match super::occlusion::CoverEvents::start(self.setup.covers.callback()) {
            Ok(events) => {
                self.cover_events = Some(events);
                // The windows as they are now are looked at once.
                self.covers_changed = true;
            }
            Err(why) => {
                self.covers_unheard = true;
                self.log(&format!(
                    "which task windows other windows cover is not followed: {why}"
                ));
            }
        }
    }

    fn tick(&mut self) {
        self.follow_gpu_resets(Instant::now());
        self.follow_frame_stall(Instant::now());
        self.follow_blank_windows(Instant::now());
        // A window kept through a GPU reset whose app did not come back closes.
        let late = self.resets.tick(Instant::now());
        if !late.is_empty() {
            self.log(&format!(
                "{} task window(s) kept through a GPU reset close: their app did not come back",
                late.len()
            ));
        }
        self.send_to_hosts(late, Instant::now());
        // A window whose task did not take the size it asked for takes the task's size.
        let changes = self.windows.tick(Instant::now());
        self.change(changes, Instant::now());
        // A task that never took the size it was given live is reconfigured at the size it
        // stayed at, which its window has gone back to.
        let requests = self.windows.reconfigures(Instant::now());
        self.request(requests);
        let (failed, actions) = self.hosts.tick(Instant::now());
        for (package, tasks) in failed {
            self.log(&format!(
                "{package}'s window program did not start in time; {} window(s) stay closed",
                tasks.len()
            ));
        }
        self.carry_out(actions);
        self.follow_covers(Instant::now());
    }

    /// After a window on the desktop changed (at most once a second), looks at which task
    /// windows the user cannot see although they are open and not minimized (covered by other
    /// windows, or on another virtual desktop), and tells the guest when which tasks the user
    /// can see changed: it trims and keeps less memory for the apps of the others. A covered
    /// window still counts as shown for the guest's sleep. When only time has passed, the
    /// windows covered at the last look still are, and a window covered long enough comes to
    /// count without the desktop being read again.
    fn follow_covers(&mut self, now: Instant) {
        let hidden = if self.covers_changed {
            if now.duration_since(self.covers_checked) < COVERS_CHECK {
                return;
            }
            self.covers_checked = now;
            self.covers_changed = false;
            // The window marks name windows; the guest is told of tasks.
            super::occlusion::hidden_task_windows()
                .into_iter()
                .filter_map(|window| self.resets.task_of(window))
                .collect()
        } else {
            self.covers.last_covered()
        };
        let covered = self.covers.seen(&hidden, now);
        self.shown.covered(covered.clone());
        let windows = self.windows.windows();
        if let Some(request) = self.shown.update_tasks(&windows) {
            // Once for each change of which windows the user can see, so the log shows the
            // guest is told before it trims the apps of the others.
            if let TaskRequest::TasksShown { task_ids } = &request {
                self.log(&format!(
                    "the user can see task windows {task_ids:?} of {windows:?}; covered or on another \
                     desktop: {covered:?}"
                ));
            }
            self.request(vec![request]);
        }
    }

    fn drop_remote(&mut self, task_id: i32) {
        self.blank.forget(task_id);
        if let Some(remote) = self.remotes.remove(&task_id) {
            remote.close();
        }
    }

    fn carry_out(&mut self, actions: Vec<HostAction>) {
        for action in actions {
            match action {
                HostAction::Start { package, app } => {
                    match self.setup.launcher.start_showing(&package, app.as_deref()) {
                        Err(why) => {
                            self.log(&format!(
                                "could not start {package}'s window program: {why}"
                            ));
                            self.hosts.start_failed(&package);
                        }
                        Ok(shows) => {
                            // Its windows are sent the app's icon when it connects, since its
                            // program could not take it.
                            if shows == ProgramIcon::Older {
                                self.hosts.started_with_older_icon(&package);
                            }
                            // It is about to dial: a listener that could not take a
                            // connection tries again.
                            self.setup.accept_again.ring();
                        }
                    }
                }
                HostAction::Send { host, message } => {
                    let Some(link) = self.links.get(&host).cloned() else {
                        continue;
                    };
                    // A window whose task drew before its window host connected: its frames
                    // are handed over once the window host has the window.
                    let mut waiting = None;
                    match &message {
                        ToHost::Show { task_id, .. } => match self.remotes.get(task_id) {
                            Some(remote) if remote.is_waiting() => {
                                waiting = Some(Arc::clone(remote));
                            }
                            _ => {
                                if let Some(gpu) = &self.setup.gpu {
                                    let remote = RemoteWindow::new(
                                        *task_id,
                                        Arc::clone(&link),
                                        Arc::clone(gpu),
                                        self.setup.drawn.clone(),
                                        self.setup.logger.clone(),
                                    );
                                    if let Some(old) = self.remotes.insert(*task_id, remote) {
                                        old.close();
                                    }
                                }
                            }
                        },
                        ToHost::Close { task_id } => {
                            self.focused.remove(task_id);
                            self.focus_changed();
                            self.drop_remote(*task_id)
                        }
                        ToHost::Retitle { .. }
                        | ToHost::AppMenu { .. }
                        | ToHost::AppIcon { .. }
                        | ToHost::AppMedia { .. }
                        | ToHost::Resize { .. }
                        | ToHost::Turn { .. }
                        | ToHost::TaskSize { .. }
                        | ToHost::ImeCursor { .. }
                        | ToHost::ImeEditor { .. }
                        | ToHost::PointerCapture { .. }
                        | ToHost::Keys { .. }
                        | ToHost::CaptionTone { .. }
                        | ToHost::CaptionMode { .. }
                        | ToHost::CaptionBack { .. }
                        | ToHost::ShownTask { .. }
                        | ToHost::Overlay { .. }
                        | ToHost::Mode { .. } => {}
                    }
                    link.send(to_wire(&message));
                    if let Some(remote) = waiting {
                        remote.attach(link);
                    }
                }
                HostAction::Launch { package, shortcut } => {
                    let request = match shortcut {
                        Some(shortcut_id) => TaskRequest::LaunchShortcut {
                            package_name: package,
                            shortcut_id,
                        },
                        None => TaskRequest::Launch {
                            package_name: package,
                        },
                    };
                    if self.setup.requests.send(request).is_err() {
                        self.log("the request thread has ended; an app cannot be started");
                    }
                }
                HostAction::Disconnect { host, why } => {
                    if let Some(link) = self.links.remove(&host) {
                        self.log(&format!("closing an app window program: {why}"));
                        link.close();
                    }
                    self.remotes.retain(|_, remote| {
                        let keep = !remote.is_on(host);
                        if !keep {
                            remote.close();
                        }
                        keep
                    });
                }
                HostAction::Reopen { window } => {
                    // A window kept through a GPU reset waits for its app's next task instead.
                    let Some(task_id) = self.resets.task_of(window) else {
                        continue;
                    };
                    self.log(&format!(
                        "task {task_id}'s window never showed, as its window program could not \
                         start; its app was opened again, so the window opens now"
                    ));
                    let changes = self.windows.reopen(task_id);
                    self.change(changes, Instant::now());
                }
            }
        }
    }

    /// Tells the frame router which display goes to which window, lists the windows, and
    /// tells the guest when whether any window is shown changed, so it can sleep or wake.
    fn publish(&mut self) {
        // A press of `dsa key` that no window can take is answered so.
        let mut answers = self.windows.take_key_answers();
        answers.extend(self.hosts.take_key_answers());
        self.request(answers);
        let windows = self.windows.windows();
        if let Some(request) = self.shown.update_tasks(&windows) {
            self.request(vec![request]);
        }
        if let Some(request) = self.shown.update(&windows) {
            if let TaskRequest::WindowsShown { shown } = request {
                self.setup
                    .idle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .windows_shown(shown, Instant::now());
                self.setup.trim_wake.ring();
            }
            self.request(vec![request]);
        }
        // Each display's frames go to the window its task shows: a task that took a window
        // over after a GPU reset draws into that window.
        let drawing = self.windows.routes();
        let routed: Vec<(u32, i32)> = drawing
            .iter()
            .map(|(display_id, task_id)| (*display_id, self.resets.window_of(*task_id)))
            .collect();
        // Every task with a window takes its frames from now on, whether or not its window
        // host has connected: the first ones are often its splash screen, drawn once.
        if let Some(gpu) = &self.setup.gpu {
            let logger = self.setup.logger.clone();
            let drawn = self.setup.drawn.clone();
            for (_, task_id) in &routed {
                self.remotes.entry(*task_id).or_insert_with(|| {
                    RemoteWindow::waiting(*task_id, Arc::clone(gpu), drawn.clone(), logger.clone())
                });
            }
        }
        // A task whose window went before its window host connected lets its texture go.
        self.remotes.retain(|task_id, remote| {
            let keep = !remote.is_waiting() || routed.iter().any(|(_, routed)| routed == task_id);
            if !keep {
                remote.close();
            }
            keep
        });
        let routes: Vec<(u32, Arc<RemoteWindow>)> = routed
            .into_iter()
            .zip(drawing)
            .filter_map(|((display_id, window), (_, task_id))| {
                let remote = self.remotes.get(&window)?;
                remote.drawn_by(task_id);
                Some((display_id, Arc::clone(remote)))
            })
            .collect();
        self.setup.router.set_routes(routes);
        *self.setup.listing.lock().unwrap_or_else(|e| e.into_inner()) = windows;
        self.setup.listed.ring();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use dsa_host_core::queue::Bell;
    use dsa_transport::{Closer, Connection, Listener, Stop, TransportError};

    use super::{accept_hosts, ManagerEvent, ManagerWake};

    /// How long a test lets a thread that should stay asleep go on, to see it does.
    const STAYS_ASLEEP: Duration = Duration::from_millis(300);

    /// Waits until `count` reaches `want`, for at most ten seconds.
    fn reaches(count: &AtomicUsize, want: usize) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) < want {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// A listener that cannot make the next pipe instance: every take fails at once.
    struct Failing(Arc<AtomicUsize>);

    impl Listener for Failing {
        fn accept(&mut self, _: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(TransportError::Io {
                kind: std::io::ErrorKind::OutOfMemory,
                message: "no pipe instance can be made".into(),
            })
        }
        fn closer(&self) -> Closer {
            Closer::new(|| {})
        }
    }

    #[test]
    fn nfr3_rings_before_the_manager_takes_its_wake_send_one_event() {
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = ManagerWake::look(&tx);
        wake.ring();
        wake.ring();
        (wake.callback())();
        assert!(matches!(rx.try_recv(), Ok(ManagerEvent::Look)));
        assert!(
            rx.try_recv().is_err(),
            "one event for every ring before it is taken"
        );
        wake.taken();
        wake.ring();
        assert!(matches!(rx.try_recv(), Ok(ManagerEvent::Look)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn nfr3_a_listener_that_keeps_failing_waits_for_a_connection_to_end_not_for_a_time() {
        let tries = Arc::new(AtomicUsize::new(0));
        let listener = Failing(Arc::clone(&tries));
        let (tx, _rx) = std::sync::mpsc::channel();
        let stop = Stop::new();
        let again = Bell::new();
        let thread = {
            let stop = stop.clone();
            let again = again.clone();
            std::thread::spawn(move || {
                accept_hosts(Box::new(listener), tx, || None, None, stop, again, None)
            })
        };
        // A failure is tried again at once: it may have been one client's.
        assert!(reaches(&tries, 2));
        // A second one in a row is the listener's: it sleeps until something can change it.
        std::thread::sleep(STAYS_ASLEEP);
        assert_eq!(tries.load(Ordering::SeqCst), 2);
        // A connection that ended, or a window program about to dial: one more try each.
        again.ring();
        assert!(reaches(&tries, 3));
        std::thread::sleep(STAYS_ASLEEP);
        assert_eq!(tries.load(Ordering::SeqCst), 3);
        // The stop ends it.
        stop.stop();
        thread.join().unwrap();
        assert_eq!(tries.load(Ordering::SeqCst), 3);
    }
    #[test]
    fn nfr8_the_windows_manager_keeps_the_shared_timing() {
        use dsa_host_core::compositor::window_sizing::vectors::TIMING;
        // The manager paces its looks with ManagerLooks, at the shared tick.
        assert_eq!(
            dsa_host_core::compositor::window_sizing::MANAGER_TICK,
            TIMING.tick
        );
        assert_eq!(super::PRESENT_WAIT, TIMING.present_wait);
    }

    #[test]
    fn fr22_app_info_opens_the_apps_page_at_the_app() {
        assert_eq!(
            dsa_host_core::links::app_page_arguments("com.example.clock"),
            ["--page", "apps", "--app", "com.example.clock"].map(String::from)
        );
    }
}
