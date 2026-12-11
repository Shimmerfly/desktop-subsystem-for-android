//! The task windows, as native windows on this machine: one per guest task, each in its app's
//! own window host, opened and closed with its task, and a window close that ends its task.
//!
//! The service runs on the in-memory local API with a fake Android whose tasks the tests
//! change, as the guest's task messages would. The window hosts run in this process, on
//! threads, and reach the window manager over the in-memory transport; everything between
//! them is what the real programs say over their pipe, down to the frames' textures, whose
//! handles the window manager places in the window host's process (here, this one).
#![cfg(windows)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::compositor::window_sizing::{density_for_dpi, min_client_size, rescale};
use dsa_host_core::compositor::FakeRenderer;
use dsa_host_core::host_api::{HostApiService, ServiceFacts, UserAndroid, UserAndroids};
use dsa_host_core::host_api_conformance::{FakeAndroid, FakeAndroids, RunningService};
use dsa_host_core::ime::{ImeCursor, ImeEditor, ImeEvent, InputKind};
use dsa_host_core::input::{buttons, PointerAction, PointerEvent, PointerTool};
use dsa_host_core::keys::{keycode, meta, KeyAction, KeyEvent};
use dsa_host_core::queue::Bell;
use dsa_host_core::settings::MemorySettings;
use dsa_host_core::tasks::{AppInfo, Bounds, Task, TaskEvent, TaskRequest};
use dsa_host_windows::app_window::window::OpenWindow;
use dsa_host_windows::app_window::{self, HostSetup};
use dsa_host_windows::compositor::adapter::{DisplayPresenter, DisplaySink};
use dsa_host_windows::compositor::hosts::HostLauncher;
use dsa_host_windows::compositor::tasks::{serve_input, INPUT_RETRY};
use dsa_host_windows::compositor::touch_gestures::TouchGestureSetup;
use dsa_host_windows::compositor::{Compositor, CompositorConfig};
use dsa_transport::local::{self, MemoryLocalConnector, Peer};
use dsa_transport::memory::{self, MemoryConnector};
use dsa_transport::{Connection, Connector, Listener, Stop, TransportError};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_A, VK_BACK, VK_CONTROL, VK_MENU, VK_OEM_1, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetClientRect, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsWindow, IsWindowVisible, IsZoomed, PostMessageW, SendMessageW, SetWindowPos,
    SetWindowsHookExW, ShowWindow, UnhookWindowsHookEx, CWPRETSTRUCT, HCBT_SYSCOMMAND, HHOOK, MSG,
    PM_REMOVE, SC_SIZE, SWP_NOMOVE, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
    WH_CALLWNDPROCRET, WH_CBT, WH_GETMESSAGE, WMSZ_BOTTOMRIGHT, WM_CHAR, WM_CLOSE,
    WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE,
    WM_NCPOINTERDOWN, WM_NCPOINTERUP, WM_POINTERDOWN, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETICON,
    WM_SETTEXT, WM_SIZE, WM_SIZING, WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const WAIT: Duration = Duration::from_secs(10);
const USER: &str = "test-user";

/// Connects to the in-memory local API as [`USER`].
struct AsUser(MemoryLocalConnector);

impl Connector for AsUser {
    fn connect(&mut self, _: Duration) -> Result<Box<dyn Connection>, TransportError> {
        self.0.connect_as(Peer {
            user: USER.into(),
            administrator: false,
        })
    }
}

/// A presenter that keeps the sink the window manager gives it, so a test can post frames.
#[derive(Default)]
struct CapturingPresenter {
    sink: Mutex<Option<Arc<dyn DisplaySink>>>,
}

impl DisplayPresenter for CapturingPresenter {
    fn present_displays(&self, sink: Option<Arc<dyn DisplaySink>>) -> Result<(), String> {
        *self.sink.lock().unwrap() = sink;
        Ok(())
    }
    fn adapter_luid(&self) -> Option<[u8; 8]> {
        None
    }
}

/// The window hosts this test started, by package: each one's open windows.
type Hosts = Arc<Mutex<BTreeMap<String, Arc<Mutex<Vec<OpenWindow>>>>>>;

/// Each window host this test was asked to start: its package and its app's details.
type Started = Arc<Mutex<Vec<(String, Option<AppInfo>)>>>;

/// Each time a window host said its app's first window had opened: its package and the
/// thread it said so on.
type FirstWindows = Arc<Mutex<Vec<(String, u32)>>>;

/// Each client size a task window reported that the window manager took, in order: the task,
/// the size, and the requests that size asked of the guest.
type Sizes = Arc<Mutex<Vec<(i32, (u32, u32), Vec<TaskRequest>)>>>;

/// Starts each app's window host on a thread of this process.
struct InProcessHosts {
    connector: MemoryConnector,
    /// The local API, which the windows' pointer input goes to.
    api: MemoryLocalConnector,
    hosts: Hosts,
    started: Started,
    first_windows: FirstWindows,
    /// Rung by each window host after it lists its windows, and by its windows' messages.
    bell: Bell,
    /// Rung by each window host after it lists its windows, and by nothing else.
    listed: Bell,
}

impl HostLauncher for InProcessHosts {
    fn start(&mut self, package: &str, app: Option<&AppInfo>) -> Result<(), String> {
        self.started
            .lock()
            .unwrap()
            .push((package.to_string(), app.cloned()));
        let listing: Arc<Mutex<Vec<OpenWindow>>> = Arc::default();
        self.hosts
            .lock()
            .unwrap()
            .insert(package.to_string(), Arc::clone(&listing));
        let first_windows = Arc::clone(&self.first_windows);
        let first_package = package.to_string();
        let (bell, listed) = (self.bell.clone(), self.listed.clone());
        let setup = HostSetup {
            package: package.to_string(),
            launch: false,
            shortcut: None,
            connector: Box::new(self.connector.clone()),
            input: Box::new(AsUser(self.api.clone())),
            process_id: std::process::id(),
            logger: None,
            listing,
            // On the windows' thread, after each listing: the first one hooks the thread's
            // window messages, before any test waits on a window's size.
            listed: Some(Box::new(move || {
                hook_window_messages(&bell);
                bell.ring();
                listed.ring();
            })),
            first_window: Some(Box::new(move || {
                use windows_sys::Win32::System::Threading::GetCurrentThreadId;
                first_windows
                    .lock()
                    .unwrap()
                    .push((first_package, unsafe { GetCurrentThreadId() }));
            })),
            accessibility: None,
        };
        thread::spawn(move || {
            if let Err(why) = app_window::run(setup) {
                eprintln!("window host: {why}");
            }
        });
        Ok(())
    }
}

struct Running {
    android: Arc<FakeAndroid>,
    hosts: Hosts,
    started: Started,
    first_windows: FirstWindows,
    /// Rung after anything a test waits for: the fake Android took a request or input, the
    /// window manager listed its windows and routed the frames, a window host listed its
    /// windows, or a task window took a new size, title or icon, or went.
    bell: Bell,
    /// Rung after a window host listed its windows, and by nothing a test does itself.
    listed: Bell,
    /// The sizes the window manager took from the task windows ([`Running::bell`] rings).
    sizes: Sizes,
    /// Rung after the window manager noted a GPU reset, and by nothing else.
    gpu_reset_seen: Bell,
    stop: Stop,
    thread: Option<thread::JoinHandle<()>>,
    service: Option<RunningService>,
    /// A way into the local API kept until the service has stopped, so the service's
    /// listener never sees its last client go while it still serves (it would say so).
    _api: MemoryLocalConnector,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.close_windows();
    }
}

impl Running {
    /// Closes every window of this test's window hosts and waits until they are gone. A window
    /// host keeps its windows when its window manager goes, and dials the next one for a minute
    /// and a half: an app's window program ends with its windows when it is told to, but these
    /// hosts are threads of the test's process, and their windows stayed over the next test's.
    /// Such a window, topmost and at the same place, took the next test's touches and sent them
    /// to a service that was gone.
    fn close_windows(&self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        let listings: Vec<Arc<Mutex<Vec<OpenWindow>>>> = self
            .hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        let open = || -> Vec<isize> {
            listings
                .iter()
                .flat_map(|listing| listing.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .map(|window| window.hwnd)
                .collect()
        };
        let threads: BTreeSet<u32> = open().into_iter().map(window_thread).collect();
        for thread in threads {
            // SAFETY: ends the message loop of a window host's thread, which then closes its
            // windows and lists that none is left; a thread that is gone takes no message.
            unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
        }
        let deadline = Instant::now() + WAIT;
        let mut seen = 0;
        while !open().is_empty() {
            if Instant::now() >= deadline {
                // A test that fails already says why; it must not panic again here.
                assert!(
                    thread::panicking(),
                    "timed out waiting for the test's own task windows to close"
                );
                return;
            }
            self.listed.wait_until(&mut seen, Some(deadline));
        }
    }

    /// Every open window of every window host, in task ID order.
    fn windows(&self) -> Vec<OpenWindow> {
        let mut all: Vec<OpenWindow> = self
            .hosts
            .lock()
            .unwrap()
            .values()
            .flat_map(|listing| listing.lock().unwrap().clone())
            .collect();
        all.sort_by_key(|window| window.task_id);
        all
    }

    /// Waits until `check` finds what it looks for, looking again each time [`Running::bell`]
    /// rings. `check` must not change what rings the bell, or it wakes its own wait.
    fn wait_for<T>(&self, what: &str, check: impl FnMut() -> Option<T>) -> T {
        wait_on(&self.bell, what, check)
    }

    /// Waits until every request the task window `hwnd` of `task_id` made as it opened has
    /// reached the guest: the window manager has taken the client size the window opened at,
    /// and the guest has each request that size asked for. A request the window makes after
    /// this is one a test caused.
    fn wait_for_opening(&self, task_id: i32, hwnd: isize) {
        let (width, height) = client_size(hwnd);
        let opened = (width as u32, height as u32);
        let asked = self.wait_for(
            "the window manager to take the size the window opened at",
            || {
                self.sizes
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(id, size, _)| *id == task_id && *size == opened)
                    .map(|(_, _, asked)| asked.clone())
            },
        );
        self.wait_for(
            "the requests the window made opening to reach the guest",
            || {
                let requests = self.android.requests.lock().unwrap();
                asked
                    .iter()
                    .all(|request| requests.contains(request))
                    .then_some(())
            },
        );
    }

    /// Waits until the window manager has noted a GPU reset since the test began.
    fn wait_for_gpu_reset_seen(&self) {
        let mut seen = 0;
        self.gpu_reset_seen
            .wait_until(&mut seen, Some(Instant::now() + WAIT));
        assert_ne!(
            seen, 0,
            "timed out waiting for the window manager to note the GPU reset"
        );
    }
}

/// Waits until `check` finds what it looks for, looking again each time `bell` rings, for at
/// most [`WAIT`], which is only a limit for a test that fails.
fn wait_on<T>(bell: &Bell, what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    // A ring counted after the check ran makes the wait return at once, so nothing between the
    // check and the wait is missed. The first wait only counts the rings so far.
    let mut seen = 0;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        bell.wait_until(&mut seen, Some(deadline));
    }
}

thread_local! {
    /// The hook on a window host's thread that rings the test's bell after its windows' own
    /// messages ([`hook_window_messages`]).
    static WINDOW_MESSAGES: RefCell<Option<WindowMessages>> = const { RefCell::new(None) };
}

/// A hook on this thread's window messages, with the bell it rings; unhooked when dropped.
struct WindowMessages {
    bell: Bell,
    hook: HHOOK,
    pointers: HHOOK,
}

/// The window each touch or pen contact went down on, of the window hosts' windows, in order:
/// what Windows gave the windows, whatever came of it after.
static CONTACTS_DOWN: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// What Windows gave the window hosts' windows of presses on their title bars, in order: the
/// window, the message and its `wparam`. A finger comes as pointer messages, which Windows then
/// turns into the mouse's.
static TITLE_BAR_PRESSES: Mutex<Vec<(isize, u32, WPARAM)>> = Mutex::new(Vec::new());

impl Drop for WindowMessages {
    fn drop(&mut self) {
        // SAFETY: the hooks were set on this thread and are removed once.
        unsafe {
            UnhookWindowsHookEx(self.hook);
            UnhookWindowsHookEx(self.pointers);
        }
    }
}

/// Rings `bell` after each message that changes a window of the thread this is called on, as
/// the tests look at it: its size (`WM_SIZE`, which maximizing, restoring and minimizing send
/// too), its title (`WM_SETTEXT`), its icon (`WM_SETICON`) and its end (`WM_NCDESTROY`). The
/// messages a test's own look sends, such as `WM_GETTEXT` and `WM_GETICON`, ring nothing, so a
/// look never wakes its own wait. Called on a window host's thread; the first call hooks it.
fn hook_window_messages(bell: &Bell) {
    WINDOW_MESSAGES.with(|hooked| {
        let mut hooked = hooked.borrow_mut();
        if hooked.is_some() {
            return;
        }
        // SAFETY: a hook on this thread's own messages, removed when the thread ends.
        let hook = unsafe {
            SetWindowsHookExW(
                WH_CALLWNDPROCRET,
                Some(ring_after_message),
                std::ptr::null_mut(),
                GetCurrentThreadId(),
            )
        };
        // SAFETY: as above, for the messages the thread takes from its queue.
        let pointers = unsafe {
            SetWindowsHookExW(
                WH_GETMESSAGE,
                Some(note_contact_down),
                std::ptr::null_mut(),
                GetCurrentThreadId(),
            )
        };
        assert!(
            !hook.is_null() && !pointers.is_null(),
            "no message hook on the window host's thread"
        );
        *hooked = Some(WindowMessages {
            bell: bell.clone(),
            hook,
            pointers,
        });
    });
}

/// Called as the hooked thread takes a message from its queue (`WH_GETMESSAGE`).
unsafe extern "system" fn note_contact_down(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // HC_ACTION, for a message that is removed from the queue rather than looked at.
    if code == 0 && wparam == PM_REMOVE as WPARAM {
        let message = &*(lparam as *const MSG);
        if message.message == WM_POINTERDOWN {
            CONTACTS_DOWN
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(message.hwnd as isize);
        }
        if matches!(
            message.message,
            WM_NCPOINTERDOWN
                | WM_NCPOINTERUP
                | WM_NCLBUTTONDOWN
                | WM_NCLBUTTONUP
                | WM_NCMOUSELEAVE
                | WM_SYSCOMMAND
        ) {
            TITLE_BAR_PRESSES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((message.hwnd as isize, message.message, message.wParam));
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

/// Called after a window procedure of the hooked thread returned (`WH_CALLWNDPROCRET`).
unsafe extern "system" fn ring_after_message(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // HC_ACTION: `lparam` is the message that was handled.
    if code == 0 {
        let message = (*(lparam as *const CWPRETSTRUCT)).message;
        if matches!(message, WM_SIZE | WM_SETTEXT | WM_SETICON | WM_NCDESTROY) {
            let _ = WINDOW_MESSAGES.try_with(|hooked| {
                if let Ok(hooked) = hooked.try_borrow() {
                    if let Some(hooked) = hooked.as_ref() {
                        hooked.bell.ring();
                    }
                }
            });
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

fn start(presenter: Option<Arc<CapturingPresenter>>) -> Running {
    start_with(
        presenter.map(|presenter| presenter as Arc<dyn DisplayPresenter>),
        None,
    )
}

/// Has a crash that would end this process without a word (an access violation) leave its module,
/// its address and a minidump in the target folder's `service-logs`, which the Installer test
/// keeps.
fn keep_crashes() {
    use dsa_host_windows::compositor::log::{log_crashes_to, CompositorLogger};
    static KEPT: std::sync::Once = std::sync::Once::new();
    KEPT.call_once(|| {
        let folder =
            std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).with_file_name("service-logs");
        match CompositorLogger::open(folder.join("task-windows-test.log")) {
            Ok(logger) => log_crashes_to(Some(Arc::new(logger))),
            Err(why) => eprintln!("a crash of this test leaves no dump: {why}"),
        }
    });
}

/// [`start`], with Windows' touch gestures turned off through `touch_gestures` while a task
/// window is in front.
fn start_with(
    presenter: Option<Arc<dyn DisplayPresenter>>,
    touch_gestures: Option<TouchGestureSetup>,
) -> Running {
    keep_crashes();
    let (api_listener, api_connector) = local::pair();
    let androids = Arc::new(FakeAndroids::default());
    let bell = Bell::new();
    let listed = Bell::new();
    androids.ring_when_made(&bell);
    // The touch gestures follow the user's setting, which the service keeps.
    let service = if touch_gestures.is_some() {
        let service = HostApiService::new(androids.clone(), "test service")
            .with_settings(Arc::new(MemorySettings::default()), ServiceFacts::default());
        RunningService::start_service(Box::new(api_listener), service)
    } else {
        RunningService::start(Box::new(api_listener), androids.clone())
    };
    let config = CompositorConfig {
        ..Default::default()
    };
    let unbound = || -> Result<Box<dyn Listener>, TransportError> {
        Err(TransportError::Unsupported("no VM in this test".into()))
    };
    let (host_listener, host_connector) = memory::pair();
    let hosts: Hosts = Arc::default();
    let started = Arc::default();
    let first_windows: FirstWindows = Arc::default();
    let launcher = InProcessHosts {
        connector: host_connector,
        api: api_connector.clone(),
        hosts: Arc::clone(&hosts),
        started: Arc::clone(&started),
        first_windows: Arc::clone(&first_windows),
        bell: bell.clone(),
        listed: listed.clone(),
    };
    let kept_api = api_connector.clone();
    let mut compositor = Compositor::with_custom_transport(
        config,
        Arc::new(FakeRenderer::new()),
        Box::new(move || Box::new(AsUser(api_connector.clone())) as Box<dyn Connector>),
        Box::new(move |_| unbound()),
        Box::new(move |_| unbound()),
    )
    .with_window_hosts(
        Box::new(move || Ok(Box::new(host_listener) as Box<dyn Listener>)),
        Box::new(launcher),
    );
    if let Some(presenter) = presenter {
        compositor = compositor.with_display_presenter(presenter);
    }
    if let Some(setup) = touch_gestures {
        compositor = compositor.with_touch_gestures(setup);
    }
    compositor.ring_when_listed(&bell);
    let sizes: Sizes = Arc::default();
    let sized = (Arc::clone(&sizes), bell.clone());
    compositor = compositor.with_window_sized(Arc::new(move |task_id, size, asked| {
        let (sizes, bell) = &sized;
        sizes.lock().unwrap().push((task_id, size, asked.to_vec()));
        bell.ring();
    }));
    let gpu_reset_seen = Bell::new();
    compositor.ring_when_gpu_reset_seen(&gpu_reset_seen);
    let stop = Stop::new();
    let flag = stop.clone();
    let thread = thread::spawn(move || compositor.run(flag));
    let android = wait_on(&bell, "the window manager to watch the tasks", || {
        androids.of(USER)
    });
    // Whatever it took before this is there for the first look of every wait.
    android.ring_when_told(&bell);
    Running {
        android,
        hosts,
        started,
        first_windows,
        bell,
        listed,
        sizes,
        gpu_reset_seen,
        stop,
        thread: Some(thread),
        service: Some(service),
        _api: kept_api,
    }
}

fn task(task_id: i32, label: &str, width: i32, height: i32) -> Task {
    Task {
        task_id,
        bounds: Bounds {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        package_name: format!("com.example.app{task_id}"),
        label: label.into(),
        ..Task::default()
    }
}

fn windows_of(running: &Running, count: usize) -> Vec<OpenWindow> {
    running.wait_for(&format!("{count} task windows"), || {
        let open = running.windows();
        (open.len() == count).then_some(open)
    })
}

fn title(hwnd: isize) -> String {
    let mut buffer = [0u16; 256];
    let length = unsafe { GetWindowTextW(hwnd as HWND, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

fn client_size(hwnd: isize) -> (i32, i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe { GetClientRect(hwnd as HWND, &mut rect) };
    (rect.right - rect.left, rect.bottom - rect.top)
}

fn window_thread(hwnd: isize) -> u32 {
    unsafe { GetWindowThreadProcessId(hwnd as HWND, std::ptr::null_mut()) }
}

#[test]
fn fr3_a_tests_task_windows_are_gone_when_it_ends() {
    let running = start(None);
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Clock", 400, 300)));
    running
        .android
        .publish(TaskEvent::Updated(task(2, "Maps", 500, 350)));
    let open = windows_of(&running, 2);
    drop(running);
    for window in open {
        assert_eq!(
            unsafe { IsWindow(window.hwnd as HWND) },
            0,
            "task {}'s window is still open",
            window.task_id
        );
    }
}

#[test]
fn fr3_two_apps_open_two_native_windows_each_in_its_own_window_host() {
    let running = start(None);
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Clock", 400, 300)));
    running
        .android
        .publish(TaskEvent::Updated(task(2, "Maps", 500, 350)));

    let open = windows_of(&running, 2);
    assert_eq!(open[0].task_id, 1);
    assert_eq!(open[1].task_id, 2);
    assert_ne!(open[0].hwnd, open[1].hwnd);
    // Each app's window belongs to its own window host.
    let hosts = running.hosts.lock().unwrap().clone();
    assert_eq!(
        hosts.keys().cloned().collect::<Vec<_>>(),
        vec![
            "com.example.app1".to_string(),
            "com.example.app2".to_string()
        ]
    );
    assert_ne!(window_thread(open[0].hwnd), window_thread(open[1].hwnd));
    for (window, (label, size)) in open
        .iter()
        .zip([("Clock", (400u32, 300u32)), ("Maps", (500, 350))])
    {
        assert_eq!(title(window.hwnd), label);
        assert_ne!(unsafe { IsWindowVisible(window.hwnd as HWND) }, 0);
        // The task's size, or the smallest a window may have on this monitor when the task
        // is smaller: at 200 % that is 440 pixels a side.
        let size = min_client_size(dpi_of_new_windows(), None, Some(size));
        assert_eq!(client_size(window.hwnd), (size.0 as i32, size.1 as i32));
    }

    // A new label retitles the window in place.
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Alarm", 400, 300)));
    running.wait_for("the window to be retitled", || {
        (title(open[0].hwnd) == "Alarm").then_some(())
    });
}

#[test]
fn fr3_an_apps_window_host_is_made_with_the_apps_name_and_icon() {
    let running = start(None);
    let clock = AppInfo {
        package_name: "com.example.app1".into(),
        label: "Clock".into(),
        icon_png: vec![0x89, b'P', b'N', b'G'],
        ..Default::default()
    };
    running.android.publish(TaskEvent::App(clock.clone()));
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Alarm", 400, 300)));
    windows_of(&running, 1);
    assert_eq!(
        *running.started.lock().unwrap(),
        vec![("com.example.app1".to_string(), Some(clock))]
    );
}

/// The 256-pixel PNG of the DSA icon, standing in for an app's launcher icon.
fn logo_png() -> Vec<u8> {
    let icon = include_bytes!("../installer/setup-ui/assets/logo.ico");
    dsa_exe_resources::parse_ico(icon)
        .unwrap()
        .into_iter()
        .find(|image| image.width == 0)
        .unwrap()
        .data
}

/// The icon the window shows as its `kind` (ICON_SMALL or ICON_BIG) icon, as the taskbar and
/// Alt+Tab ask for it; 0 when it was given none.
fn window_icon(hwnd: isize, kind: u32) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_GETICON;
    unsafe { SendMessageW(hwnd as HWND, WM_GETICON, kind as usize, 0) }
}

/// The width of the icon `icon`, in pixels.
fn icon_width(icon: isize) -> i32 {
    use windows_sys::Win32::Graphics::Gdi::{DeleteObject, GetObjectW, BITMAP};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};
    unsafe {
        let mut info: ICONINFO = std::mem::zeroed();
        assert_ne!(GetIconInfo(icon as _, &mut info), 0);
        let mut bitmap: BITMAP = std::mem::zeroed();
        GetObjectW(
            info.hbmColor,
            std::mem::size_of::<BITMAP>() as i32,
            (&mut bitmap as *mut BITMAP).cast(),
        );
        DeleteObject(info.hbmColor);
        DeleteObject(info.hbmMask);
        bitmap.bmWidth
    }
}

#[test]
fn fr7_an_open_window_takes_its_apps_new_icon_at_once() {
    use dsa_host_windows::app_window::live_icon::icon_sides;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ICON_BIG, ICON_SMALL};
    let running = start(None);
    // The guest could not draw the app's icon when its window host was started.
    let mut clock = AppInfo {
        package_name: "com.example.app1".into(),
        label: "Clock".into(),
        ..Default::default()
    };
    running.android.publish(TaskEvent::App(clock.clone()));
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Clock", 400, 300)));
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd;
    assert_eq!(window_icon(hwnd, ICON_BIG), 0, "only its program's icon");
    // It can now: the open window shows it at once, at the sizes of its monitor's scale.
    clock.icon_png = logo_png();
    running.android.publish(TaskEvent::App(clock));
    let big = running.wait_for("the window to show the app's new icon", || {
        let icon = window_icon(hwnd, ICON_BIG);
        (icon != 0).then_some(icon)
    });
    let small = window_icon(hwnd, ICON_SMALL);
    assert_ne!(small, 0);
    let (small_side, big_side) = icon_sides(unsafe { GetDpiForWindow(hwnd as HWND) }.max(96));
    assert_eq!(icon_width(big), big_side as i32);
    assert_eq!(icon_width(small), small_side as i32);
    // The same window host's next window takes it as it opens.
    let mut second = task(2, "Clock 2", 400, 300);
    second.package_name = "com.example.app1".into();
    running.android.publish(TaskEvent::Updated(second));
    let open = windows_of(&running, 2);
    assert_ne!(window_icon(open[1].hwnd, ICON_BIG), 0);
}

#[test]
fn fr3_two_tasks_of_one_app_share_its_window_host() {
    let running = start(None);
    let mut second = task(2, "Inbox 2", 400, 300);
    second.package_name = "com.example.app1".into();
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Inbox", 400, 300)));
    running.android.publish(TaskEvent::Updated(second));
    let open = windows_of(&running, 2);
    assert_eq!(running.started.lock().unwrap().len(), 1);
    assert_eq!(window_thread(open[0].hwnd), window_thread(open[1].hwnd));
}

#[test]
fn fr7_the_waiting_window_is_told_once_on_the_windows_thread_when_the_first_window_opens() {
    // The window shown while Android starts closes on this call, made as the app's first
    // window opens; nothing looks at the open windows in between.
    let running = start(None);
    assert!(running.first_windows.lock().unwrap().is_empty());
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Inbox", 400, 300)));
    let open = windows_of(&running, 1);
    assert_eq!(
        *running.first_windows.lock().unwrap(),
        vec![("com.example.app1".to_string(), window_thread(open[0].hwnd))]
    );
    // The app's next window does not call it again.
    let mut second = task(2, "Inbox 2", 400, 300);
    second.package_name = "com.example.app1".into();
    running.android.publish(TaskEvent::Updated(second));
    windows_of(&running, 2);
    assert_eq!(running.first_windows.lock().unwrap().len(), 1);
}

#[test]
fn fr3_a_task_that_ends_in_the_guest_closes_its_window() {
    let running = start(None);
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Clock", 400, 300)));
    running
        .android
        .publish(TaskEvent::Updated(task(2, "Maps", 400, 300)));
    let open = windows_of(&running, 2);

    running.android.publish(TaskEvent::Removed { task_id: 1 });
    let left = windows_of(&running, 1);
    assert_eq!(left[0].task_id, 2);
    running.wait_for("the window to be destroyed", || {
        (unsafe { IsWindow(open[0].hwnd as HWND) } == 0).then_some(())
    });
}

#[test]
fn fr3_closing_a_task_window_asks_the_guest_to_end_the_task() {
    let running = start(None);
    running.android.start();
    running
        .android
        .publish(TaskEvent::Updated(task(7, "Clock", 400, 300)));
    let open = windows_of(&running, 1);

    unsafe { PostMessageW(open[0].hwnd as HWND, WM_CLOSE, 0, 0) };
    running.wait_for("the close to reach the guest", || {
        // The window also asked for its monitor's density when it opened.
        let requests = running.android.requests.lock().unwrap().clone();
        let closes: Vec<_> = requests
            .into_iter()
            .filter(|request| matches!(request, TaskRequest::Close { .. }))
            .collect();
        (closes == vec![TaskRequest::Close { task_id: 7 }]).then_some(())
    });
    windows_of(&running, 0);
    // The guest ends the task; nothing opens again.
    running.android.publish(TaskEvent::Removed { task_id: 7 });
    thread::sleep(Duration::from_millis(200));
    assert!(running.windows().is_empty());
}

#[test]
fn fr3_a_close_the_guest_cannot_take_opens_the_window_again() {
    // The fake Android is not running, so it refuses the request to end the task.
    let running = start(None);
    running
        .android
        .publish(TaskEvent::Updated(task(7, "Clock", 400, 300)));
    let open = windows_of(&running, 1);
    unsafe { PostMessageW(open[0].hwnd as HWND, WM_CLOSE, 0, 0) };
    let reopened = running.wait_for("the window to open again", || {
        let now = running.windows();
        (now.len() == 1 && now[0].hwnd != open[0].hwnd).then_some(now)
    });
    assert_eq!(title(reopened[0].hwnd), "Clock");
}

#[test]
fn fr3_only_a_tasks_own_display_reaches_its_window_and_the_whole_screen_never_does() {
    let presenter = Arc::new(CapturingPresenter::default());
    let running = start(Some(Arc::clone(&presenter)));
    let Some(sink) = presenter.sink.lock().unwrap().clone() else {
        // The window manager could not create its Direct3D device here, so it showed no
        // frames and registered no sink. The window tests above still ran.
        eprintln!("skipping: no Direct3D 11 device on this machine");
        return;
    };
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Clock", 400, 300)));
    running.android.publish(TaskEvent::Frames {
        task_id: 1,
        display_id: 3,
    });
    // A task that has frames but that the agent has not described has no window.
    running.android.publish(TaskEvent::Frames {
        task_id: 9,
        display_id: 4,
    });
    running.android.publish(TaskEvent::Frames {
        task_id: 1,
        display_id: 0,
    });
    running.android.publish(TaskEvent::Frames {
        task_id: 1,
        display_id: 3,
    });
    let open = windows_of(&running, 1);

    // The window manager makes the texture, places its handle in the window host's process,
    // and the window host opens it there.
    let handle = running.wait_for("display 3 to reach task 1's window", || {
        sink.target(3, 400, 300)
    });
    assert_ne!(handle, 0);
    // The window host copies the frame into its window's swapchain, presents it and says
    // so; the frame call returns only then.
    let started = Instant::now();
    sink.frame(3, (400, 300));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "the window host did not answer the frame: {:?}",
        started.elapsed()
    );
    assert_eq!(sink.target(0, 1920, 1080), None, "the whole screen");
    assert_eq!(sink.target(4, 400, 300), None, "a task without a window");
    assert_eq!(sink.target(5, 400, 300), None, "a display no task claimed");

    // A guest buffer of another size gets a texture of that size; resizing the window
    // meanwhile keeps the window at the size of the frame it shows.
    let resized = sink
        .target(3, 640, 480)
        .expect("a texture for the new size");
    assert_ne!(resized, handle);
    sink.frame(3, (640, 480));
    unsafe {
        SetWindowPos(
            open[0].hwnd as HWND,
            std::ptr::null_mut(),
            0,
            0,
            900,
            700,
            SWP_NOMOVE | SWP_NOZORDER,
        )
    };

    // The task ends: its display reaches nothing.
    running.android.publish(TaskEvent::Removed { task_id: 1 });
    windows_of(&running, 0);
    running.wait_for("display 3 to reach nothing", || {
        sink.target(3, 640, 480).is_none().then_some(())
    });
}

#[test]
fn fr4_frames_of_a_resizing_task_reuse_one_texture_and_each_is_shown() {
    let presenter = Arc::new(CapturingPresenter::default());
    let running = start(Some(Arc::clone(&presenter)));
    let Some(sink) = presenter.sink.lock().unwrap().clone() else {
        eprintln!("skipping: no Direct3D 11 device on this machine");
        return;
    };
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Clock", 400, 300)));
    running.android.publish(TaskEvent::Frames {
        task_id: 1,
        display_id: 3,
    });
    let open = windows_of(&running, 1);

    // The guest keeps the task's buffers at its display's size and draws each frame into
    // their top-left region, so every frame of the resize comes in the same texture.
    let handle = running.wait_for("display 3 to reach task 1's window", || {
        sink.target(3, 1280, 720)
    });
    for step in 0..12u32 {
        let size = (400 + 10 * step, 300 + 8 * step);
        resize_to(open[0].hwnd, size.0 as i32 + 16, size.1 as i32 + 39);
        assert_eq!(
            sink.target(3, 1280, 720),
            Some(handle),
            "a frame of {}x{} made a new texture",
            size.0,
            size.1
        );
        let started = Instant::now();
        sink.frame(3, size);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "the window host did not answer the {}x{} frame: {:?}",
            size.0,
            size.1,
            started.elapsed()
        );
    }
    // A frame that says no size fills the texture, as one from an older guest does.
    sink.frame(3, (0, 0));

    running.android.publish(TaskEvent::Removed { task_id: 1 });
    windows_of(&running, 0);
}

/// Drags the window's edge one step to `outer`, in a drag [`start_edge_drag`] began, and
/// returns the client size the step proposes, once the guest has been asked for it. The step
/// itself does not wait for the guest: the window keeps the size of the frame it shows, so the
/// step returns at once with the old size.
fn drag_step(running: &Running, hwnd: isize, outer: (i32, i32)) -> (u32, u32) {
    let before = client_size(hwnd);
    let (window, _) = window_and_work_area(hwnd);
    let client = (
        outer.0 - (window.right - window.left - before.0),
        outer.1 - (window.bottom - window.top - before.1),
    );
    let size = (client.0 as u32, client.1 as u32);
    let started = Instant::now();
    drag_edge_to(hwnd, outer.0, outer.1);
    let took = started.elapsed();
    assert!(
        took < Duration::from_millis(400),
        "the drag step waited {took:?} for the guest"
    );
    assert_eq!(
        client_size(hwnd),
        before,
        "the window took the size {size:?} before a frame of that size was shown"
    );
    running.wait_for(&format!("the guest to be asked for {size:?}"), || {
        running
            .android
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| {
                matches!(request, TaskRequest::Resize { task_id: 1, width, height, .. }
                    if (*width, *height) == size)
            })
            .then_some(())
    });
    size
}

#[test]
fn fr4_a_dragged_window_keeps_a_new_size_back_until_the_frame_of_that_size_is_shown() {
    let presenter = Arc::new(CapturingPresenter::default());
    let running = start(Some(Arc::clone(&presenter)));
    let Some(sink) = presenter.sink.lock().unwrap().clone() else {
        eprintln!("skipping: no Direct3D 11 device on this machine");
        return;
    };
    // Running, so the guest records the sizes it is asked for; at the monitor's density, so
    // they are the window's client sizes.
    running.android.start();
    running
        .android
        .publish(TaskEvent::Updated(task_at_monitor_density(1, 400, 300)));
    running.android.publish(TaskEvent::Frames {
        task_id: 1,
        display_id: 3,
    });
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd;
    running.wait_for("display 3 to reach task 1's window", || {
        sink.target(3, 1280, 720)
    });
    // The window has a frame of its size on the screen before the drag.
    let (width, height) = client_size(hwnd);
    sink.frame(3, (width as u32, height as u32));
    // The user takes hold of the window's corner.
    start_edge_drag(hwnd);

    // Every size stays within the guest's 1280x720 buffers, the most a frame can be.
    // The guest is asked for the size while the window keeps its old one; the window takes
    // the size together with the frame of that size.
    let size = drag_step(&running, hwnd, (760, 640));
    sink.frame(3, size);
    running.wait_for("the window to take the size of its frame", || {
        (client_size(hwnd) == (size.0 as i32, size.1 as i32)).then_some(())
    });

    // A guest that never answers leaves the window at the size of the frame it shows.
    let shown = size;
    let late = drag_step(&running, hwnd, (720, 600));
    drag_step(&running, hwnd, (700, 580));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        client_size(hwnd),
        (shown.0 as i32, shown.1 as i32),
        "the window changed size without a frame of that size"
    );

    // A late frame of an earlier step is still a frame of a size the window can take.
    sink.frame(3, late);
    running.wait_for("the window to take the size of the late frame", || {
        (client_size(hwnd) == (late.0 as i32, late.1 as i32)).then_some(())
    });

    unsafe { SendMessageW(hwnd as HWND, WM_EXITSIZEMOVE, 0, 0) };
    running.android.publish(TaskEvent::Removed { task_id: 1 });
    windows_of(&running, 0);
}

#[test]
fn fr4_a_window_cannot_be_dragged_smaller_than_android_gives_a_task() {
    let running = start(None);
    running
        .android
        .publish(TaskEvent::Updated(task_at_monitor_density(1, 400, 300)));
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd;

    resize_to(hwnd, 10, 10);

    let expected = min_client_size(dpi_of_new_windows(), Some((1920, 1080)), None);
    assert_eq!(
        client_size(hwnd),
        (expected.0 as i32, expected.1 as i32),
        "the window went below the smallest size"
    );
}

#[test]
fn fr4_a_window_cannot_be_dragged_below_the_minimum_its_app_declares() {
    let running = start(None);
    let mut declared = task_at_monitor_density(1, 800, 600);
    declared.min_width = 700;
    declared.min_height = 500;
    running.android.publish(TaskEvent::Updated(declared));
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd;

    // The window stops at the minimum during the drag; nothing has to correct it afterwards.
    // The look drags the window itself, which rings the window's own bell, so it waits on the
    // window host's listing alone: the window hears its task's minimum from the window
    // manager, and the window host lists its windows after each word from there.
    unsafe { SendMessageW(hwnd as HWND, WM_ENTERSIZEMOVE, 0, 0) };
    wait_on(
        &running.listed,
        "the window to hear its task's minimum",
        || {
            resize_to(hwnd, 10, 10);
            (client_size(hwnd).0 >= 700).then_some(())
        },
    );
    let expected = min_client_size(dpi_of_new_windows(), Some((1920, 1080)), Some((700, 500)));
    assert_eq!(client_size(hwnd), (expected.0 as i32, expected.1 as i32));
    unsafe { SendMessageW(hwnd as HWND, WM_EXITSIZEMOVE, 0, 0) };
}

fn resize_to(hwnd: isize, width: i32, height: i32) {
    unsafe {
        SetWindowPos(
            hwnd as HWND,
            std::ptr::null_mut(),
            0,
            0,
            width,
            height,
            SWP_NOMOVE | SWP_NOZORDER,
        )
    };
}

/// Refuses the size command (`SC_SIZE`) before `DefWindowProc` carries it out: a CBT hook may
/// refuse a system command. The window procedure has seen the command by then.
unsafe extern "system" fn refuse_size_command(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code == HCBT_SYSCOMMAND as i32 && (wparam & 0xfff0) as u32 == SC_SIZE {
        return 1;
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

/// Starts the user's drag of `hwnd`'s bottom right corner, told to the window as Windows tells
/// it: the size command (`SC_SIZE`, which a press on an edge sends), then the start of the size
/// loop. A window takes the sizes of an edge drag only from a loop that command started; in a
/// title bar move, Windows proposes sizes of its own (a snap), which the window takes as they
/// are. Windows' own size loop, which would follow the real pointer until a click, is refused
/// by a CBT hook on the window's thread for the length of the command.
fn start_edge_drag(hwnd: isize) {
    unsafe {
        let hook = SetWindowsHookExW(
            WH_CBT,
            Some(refuse_size_command),
            std::ptr::null_mut(),
            window_thread(hwnd),
        );
        assert!(!hook.is_null(), "no CBT hook on the window's thread");
        SendMessageW(
            hwnd as HWND,
            WM_SYSCOMMAND,
            (SC_SIZE | WMSZ_BOTTOMRIGHT) as WPARAM,
            0,
        );
        UnhookWindowsHookEx(hook);
        SendMessageW(hwnd as HWND, WM_ENTERSIZEMOVE, 0, 0);
    }
}

/// One step of the drag [`start_edge_drag`] began, to an outer size of `width` by `height`, as
/// the size loop sends it: the rectangle the pointer asks for (`WM_SIZING`), then the size
/// Windows proposes for it.
fn drag_edge_to(hwnd: isize, width: i32, height: i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe { GetWindowRect(hwnd as HWND, &mut rect) };
    rect.right = rect.left + width;
    rect.bottom = rect.top + height;
    unsafe {
        SendMessageW(
            hwnd as HWND,
            WM_SIZING,
            WMSZ_BOTTOMRIGHT as WPARAM,
            &mut rect as *mut RECT as LPARAM,
        )
    };
    resize_to(hwnd, width, height);
}

fn last_resize(running: &Running, task_id: i32) -> Option<(u32, u32)> {
    running
        .android
        .requests
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|request| match request {
            TaskRequest::Resize {
                task_id: id,
                width,
                height,
                ..
            } if *id == task_id => Some((*width, *height)),
            _ => None,
        })
}

fn resizes(running: &Running) -> usize {
    running
        .android
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| matches!(request, TaskRequest::Resize { .. }))
        .count()
}

/// A task that draws at the density of the window's monitor, so the window opens at its size.
fn task_at_monitor_density(task_id: i32, width: i32, height: i32) -> Task {
    let mut task = task(task_id, "Notes", width, height);
    task.density_dpi = density_for_dpi(dpi_of_new_windows());
    task.max_width = 1920;
    task.max_height = 1080;
    task
}

/// The DPI a new top-level window gets on this machine. The window hosts are per-monitor
/// aware, so the DPI is read as such a thread sees it: a test thread that is not aware is
/// told 96 whatever the monitor's scale.
fn dpi_of_new_windows() -> u32 {
    use windows_sys::Win32::UI::HiDpi::{
        GetDpiForSystem, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    unsafe {
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let dpi = GetDpiForSystem();
        SetThreadDpiAwarenessContext(previous);
        dpi.max(96)
    }
}

#[test]
fn fr4_resizing_a_task_window_asks_the_guest_for_its_new_client_size() {
    let running = start(None);
    running.android.start();
    running
        .android
        .publish(TaskEvent::Updated(task_at_monitor_density(1, 400, 300)));
    let open = windows_of(&running, 1);

    // The host's part of the wait: from the window's new size to the request reaching the
    // service. The guest's part (relayout, redraw, compose) needs the real machine.
    let mut waits = Vec::new();
    for step in 0..20 {
        let asked = Instant::now();
        resize_to(open[0].hwnd, 600 + step * 7, 500 + step * 3);
        let resized = asked.elapsed();
        let (width, height) = client_size(open[0].hwnd);
        let size = (width as u32, height as u32);
        running.wait_for("the new size to reach the guest", || {
            (last_resize(&running, 1) == Some(size)).then_some(())
        });
        waits.push((resized, asked.elapsed()));
    }
    waits.sort_by_key(|(_, total)| *total);
    let (resized, total) = waits[waits.len() / 2];
    eprintln!(
        "host side of a resize (median of 20): the window took the size in {} us, and the request reached the service {} us after the resize began (longest {} us)",
        resized.as_micros(),
        total.as_micros(),
        waits[waits.len() - 1].1.as_micros()
    );
}

#[test]
fn fr4_a_live_resize_ends_with_the_guest_asked_for_the_last_size() {
    let running = start(None);
    running.android.start();
    running
        .android
        .publish(TaskEvent::Updated(task_at_monitor_density(1, 400, 300)));
    let open = windows_of(&running, 1);

    // Only the requests the drag makes count, not the ones the window made opening.
    running.wait_for_opening(1, open[0].hwnd);
    let before = resizes(&running);
    let started = Instant::now();
    for step in 0..60 {
        resize_to(open[0].hwnd, 500 + step * 5, 420 + step * 3);
    }
    let (width, height) = client_size(open[0].hwnd);
    let size = (width as u32, height as u32);
    running.wait_for("the last size to reach the guest", || {
        (last_resize(&running, 1) == Some(size)).then_some(())
    });
    let sent = resizes(&running) - before;
    assert!(sent <= 60, "{sent} requests for 60 sizes");
    eprintln!(
        "a 60-step live resize sent {sent} size requests; the last arrived {} ms after the first step",
        started.elapsed().as_millis()
    );
}

/// The task's size requests since the first `skip` requests, with whether each was live.
fn resizes_since(running: &Running, skip: usize, task_id: i32) -> Vec<((u32, u32), bool)> {
    running
        .android
        .requests
        .lock()
        .unwrap()
        .iter()
        .skip(skip)
        .filter_map(|request| match request {
            TaskRequest::Resize {
                task_id: id,
                width,
                height,
                live,
            } if *id == task_id => Some(((*width, *height), *live)),
            _ => None,
        })
        .collect()
}

#[test]
fn fr4_a_dragged_window_resizes_its_task_live_and_reconfigures_it_when_let_go() {
    let running = start(None);
    running.android.start();
    running
        .android
        .publish(TaskEvent::Updated(task_at_monitor_density(1, 400, 300)));
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd as HWND;

    // Only the requests the drag makes count, not the ones the window made opening.
    running.wait_for_opening(1, open[0].hwnd);
    let before = running.android.requests.lock().unwrap().len();
    // Windows' sizing loop starts as the user takes hold of the window's edge, and each step
    // of the drag says which edge moves (WM_SIZING): that is when the drag begins.
    start_edge_drag(open[0].hwnd);
    drag_edge_to(open[0].hwnd, 520, 430);
    running.wait_for("a live size to reach the guest", || {
        resizes_since(&running, before, 1)
            .iter()
            .any(|(_, live)| *live)
            .then_some(())
    });
    for step in 1..10 {
        drag_edge_to(open[0].hwnd, 520 + step * 9, 430 + step * 4);
    }
    let (width, height) = client_size(open[0].hwnd);
    let size = (width as u32, height as u32);
    // The user lets go.
    unsafe { SendMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0) };
    let asked = running.wait_for("the drag's end to reach the guest", || {
        let asked = resizes_since(&running, before, 1);
        (asked.last() == Some(&(size, false))).then_some(asked)
    });
    let (last, steps) = asked.split_last().unwrap();
    assert_eq!(*last, (size, false));
    assert!(
        steps.iter().all(|(_, live)| *live),
        "a size asked while the window was dragged was not live: {asked:?}"
    );

    // A drag that only moves the window asks nothing at its end. A resize outside a drag is
    // live too, and reconfigures the task once the task has the size.
    unsafe { SendMessageW(hwnd, WM_ENTERSIZEMOVE, 0, 0) };
    unsafe { SendMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0) };
    let after_move = running.android.requests.lock().unwrap().len();
    resize_to(open[0].hwnd, 700, 500);
    let (width, height) = client_size(open[0].hwnd);
    let size = (width as u32, height as u32);
    running.wait_for("the resize to reach the guest", || {
        (resizes_since(&running, after_move, 1) == vec![(size, true)]).then_some(())
    });
    let taken = task_at_monitor_density(1, width, height);
    running.android.publish(TaskEvent::Updated(taken));
    let reconfigured = vec![(size, true), (size, false)];
    running.wait_for("the task to be reconfigured", || {
        (resizes_since(&running, after_move, 1) == reconfigured).then_some(())
    });
}

/// The window's outer rectangle and its monitor's work area.
fn window_and_work_area(hwnd: isize) -> (RECT, RECT) {
    let mut window = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe { GetWindowRect(hwnd as HWND, &mut window) };
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(hwnd as HWND, MONITOR_DEFAULTTONEAREST),
            &mut info,
        )
    };
    (window, info.rcWork)
}

/// Checks that `hwnd` is maximised with its client area exactly on its monitor's work area:
/// not the whole monitor, under the taskbar, and not its restored size. `when` says which step
/// of the test it is.
fn assert_fills_its_work_area(hwnd: isize, when: &str) {
    assert_ne!(
        unsafe { IsZoomed(hwnd as HWND) },
        0,
        "the window is no longer maximised {when}"
    );
    let (window, work) = window_and_work_area(hwnd);
    let mut origin = POINT { x: 0, y: 0 };
    unsafe { ClientToScreen(hwnd as HWND, &mut origin) };
    let (width, height) = client_size(hwnd);
    let client = (origin.x, origin.y, origin.x + width, origin.y + height);
    assert_eq!(
        client,
        (work.left, work.top, work.right, work.bottom),
        "{when}, the maximised window at {}x{}..{}x{} has its client area at {client:?}, not on the work area",
        window.left,
        window.top,
        window.right,
        window.bottom,
    );
}

#[test]
fn fr4_a_maximised_task_window_shows_its_task_1_to_1_without_a_new_texture_or_a_stray_size() {
    let presenter = Arc::new(CapturingPresenter::default());
    let running = start(Some(Arc::clone(&presenter)));
    running.android.start();
    // The guest draws at most 640x480: less than any monitor's work area, as 1920x1080 is
    // on a 4K monitor at 200%.
    let max = (640u32, 480u32);
    let mut clock = task_at_monitor_density(1, 400, 300);
    clock.max_width = max.0;
    clock.max_height = max.1;
    running.android.publish(TaskEvent::Updated(clock.clone()));
    running.android.publish(TaskEvent::Frames {
        task_id: 1,
        display_id: 3,
    });
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd;
    let sink = presenter.sink.lock().unwrap().clone();
    let texture = sink.as_ref().map(|sink| {
        let handle = running.wait_for("display 3 to reach task 1's window", || {
            sink.target(3, 1280, 720)
        });
        // A frame of the window's size, which may be larger than the task's on a monitor
        // whose smallest window is larger.
        let (width, height) = client_size(hwnd);
        sink.frame(3, (width as u32, height as u32));
        handle
    });

    // Only the requests the maximise makes count, not the ones the window made opening.
    running.wait_for_opening(1, hwnd);
    let before = running.android.requests.lock().unwrap().len();
    let normal = client_size(hwnd);
    unsafe { ShowWindow(hwnd as HWND, SW_MAXIMIZE) };
    assert_ne!(unsafe { IsZoomed(hwnd as HWND) }, 0);
    // The task is given the size live, so its app lays itself out again instead of being
    // recreated at a size it has not drawn at.
    running.wait_for("the maximised size to reach the guest", || {
        (resizes_since(&running, before, 1) == vec![(max, true)]).then_some(())
    });
    // A maximised window holds the size the desktop gives it, its own monitor's work area,
    // at once: the guest's frame, smaller than that, is shown in its middle 1:1, in the same
    // texture, and the window does not shrink to it.
    assert_fills_its_work_area(hwnd, "maximised");
    if let (Some(sink), Some(texture)) = (&sink, texture) {
        assert_eq!(sink.target(3, 1280, 720), Some(texture), "a new texture");
        sink.frame(3, max);
        thread::sleep(Duration::from_millis(300));
        assert_fills_its_work_area(hwnd, "after a frame of the guest's largest size");
    }

    // Once the task has the size, it is reconfigured once, at that size.
    let mut maximised = clock.clone();
    maximised.bounds.right = maximised.bounds.left + max.0 as i32;
    maximised.bounds.bottom = maximised.bounds.top + max.1 as i32;
    running.android.publish(TaskEvent::Updated(maximised));
    let reconfigured = vec![(max, true), (max, false)];
    running.wait_for("the task to be reconfigured", || {
        (resizes_since(&running, before, 1) == reconfigured).then_some(())
    });
    if let (Some(sink), Some(texture)) = (&sink, texture) {
        assert_eq!(sink.target(3, 1280, 720), Some(texture), "a new texture");
        sink.frame(3, max);
    }
    // The window stays maximised on its work area, and the guest is asked for nothing larger
    // than it draws, nor of size zero.
    thread::sleep(Duration::from_millis(300));
    assert_fills_its_work_area(hwnd, "after the task was reconfigured");
    let asked = resizes_since(&running, 0, 1);
    let within = |((width, height), _): &((u32, u32), bool)| {
        (1..=max.0).contains(width) && (1..=max.1).contains(height)
    };
    assert!(
        asked.iter().all(within),
        "a size outside 1x1..{}x{} was asked for: {asked:?}",
        max.0,
        max.1
    );

    // Restoring it gives the task its old size back the same way.
    let restored_from = running.android.requests.lock().unwrap().len();
    unsafe { ShowWindow(hwnd as HWND, SW_RESTORE) };
    assert_eq!(unsafe { IsZoomed(hwnd as HWND) }, 0);
    let restored = (normal.0 as u32, normal.1 as u32);
    assert_ne!(restored, max);
    running.wait_for("the restored size to reach the guest", || {
        (resizes_since(&running, restored_from, 1) == vec![(restored, true)]).then_some(())
    });
    if let Some(sink) = &sink {
        sink.frame(3, restored);
    }
    running.wait_for("the window to take its restored size", || {
        (client_size(hwnd) == normal).then_some(())
    });

    running.android.publish(TaskEvent::Removed { task_id: 1 });
    windows_of(&running, 0);
}

#[test]
fn fr4_a_window_maximised_with_a_guest_larger_than_its_monitor_fills_the_work_area_and_restores() {
    let presenter = Arc::new(CapturingPresenter::default());
    let running = start(Some(Arc::clone(&presenter)));
    running.android.start();
    // The guest draws more than any monitor shows, as a 2880x2880 guest display does on a
    // 2048x1152 monitor.
    let mut notes = task_at_monitor_density(1, 400, 300);
    notes.max_width = 8000;
    notes.max_height = 8000;
    running.android.publish(TaskEvent::Updated(notes.clone()));
    running.android.publish(TaskEvent::Frames {
        task_id: 1,
        display_id: 3,
    });
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd;
    let (_, work) = window_and_work_area(hwnd);
    let filled = (
        (work.right - work.left) as u32,
        (work.bottom - work.top) as u32,
    );
    let sink = presenter.sink.lock().unwrap().clone();
    if let Some(sink) = &sink {
        running.wait_for("display 3 to reach task 1's window", || {
            sink.target(3, filled.0.max(1280), filled.1.max(720))
        });
        let (width, height) = client_size(hwnd);
        sink.frame(3, (width as u32, height as u32));
    }

    // Only the requests the maximise makes count, not the ones the window made opening.
    running.wait_for_opening(1, hwnd);
    let before = running.android.requests.lock().unwrap().len();
    let normal = client_size(hwnd);
    unsafe { ShowWindow(hwnd as HWND, SW_MAXIMIZE) };
    assert_ne!(unsafe { IsZoomed(hwnd as HWND) }, 0);
    // The guest is asked for the work area of the window's own monitor, never more.
    running.wait_for("the maximised size to reach the guest", || {
        (resizes_since(&running, before, 1) == vec![(filled, true)]).then_some(())
    });
    if let Some(sink) = &sink {
        sink.frame(3, filled);
        running.wait_for("the window to take the size of its frame", || {
            (client_size(hwnd) == (filled.0 as i32, filled.1 as i32)).then_some(())
        });
    }
    // Its client area is the work area, on the screen, and stays there once the frame of that
    // size is shown and the guest has had time to answer.
    assert_fills_its_work_area(hwnd, "maximised");
    thread::sleep(Duration::from_millis(1500));
    assert_fills_its_work_area(hwnd, "1.5 s after the frame of its size");
    let asked = resizes_since(&running, before, 1);
    assert!(
        asked
            .iter()
            .all(|((width, height), _)| *width <= filled.0 && *height <= filled.1),
        "a size larger than the work area {}x{} was asked for: {asked:?}",
        filled.0,
        filled.1
    );

    // Restoring it gives the window and the task their old size back.
    let mut maximised = notes.clone();
    maximised.bounds.right = maximised.bounds.left + filled.0 as i32;
    maximised.bounds.bottom = maximised.bounds.top + filled.1 as i32;
    running.android.publish(TaskEvent::Updated(maximised));
    let restored_from = running.android.requests.lock().unwrap().len();
    unsafe { ShowWindow(hwnd as HWND, SW_RESTORE) };
    assert_eq!(unsafe { IsZoomed(hwnd as HWND) }, 0);
    let restored = (normal.0 as u32, normal.1 as u32);
    running.wait_for("the restored size to reach the guest", || {
        resizes_since(&running, restored_from, 1)
            .contains(&(restored, true))
            .then_some(())
    });
    if let Some(sink) = &sink {
        sink.frame(3, restored);
        running.wait_for("the window to take its restored size", || {
            (client_size(hwnd) == normal).then_some(())
        });
    }

    running.android.publish(TaskEvent::Removed { task_id: 1 });
    windows_of(&running, 0);
}

#[test]
fn fr4_a_task_window_cannot_grow_past_what_the_guest_can_draw() {
    let presenter = Arc::new(CapturingPresenter::default());
    let running = start(Some(Arc::clone(&presenter)));
    let Some(sink) = presenter.sink.lock().unwrap().clone() else {
        eprintln!("skipping: no Direct3D 11 device on this machine");
        return;
    };
    running.android.start();
    // The guest draws this task no larger than 500x420, at the monitor's density.
    let mut small = task_at_monitor_density(1, 400, 300);
    small.max_width = 500;
    small.max_height = 420;
    running.android.publish(TaskEvent::Updated(small));
    running.android.publish(TaskEvent::Frames {
        task_id: 1,
        display_id: 3,
    });
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd;
    running.wait_for("display 3 to reach task 1's window", || {
        sink.target(3, 1280, 720)
    });
    let (width, height) = client_size(hwnd);
    sink.frame(3, (width as u32, height as u32));

    // The user drags the window's corner far past what the guest draws. The window does not
    // grow with the pointer, and the guest is asked for no more than it can draw.
    start_edge_drag(hwnd);
    drag_edge_to(hwnd, 1400, 1000);
    let (width, height) = client_size(hwnd);
    assert!(
        width <= 500 && height <= 420,
        "the client area grew to {width}x{height}"
    );
    running.wait_for("the guest to be asked for the most it can draw", || {
        (last_resize(&running, 1) == Some((500, 420))).then_some(())
    });

    // The window stops at the largest frame the guest draws, and stays there when let go.
    sink.frame(3, (500, 420));
    running.wait_for("the window to take the size of the largest frame", || {
        (client_size(hwnd) == (500, 420)).then_some(())
    });
    unsafe { SendMessageW(hwnd as HWND, WM_EXITSIZEMOVE, 0, 0) };
    let (width, height) = client_size(hwnd);
    assert!(
        width <= 500 && height <= 420,
        "the client area grew to {width}x{height} when the drag ended"
    );

    running.android.publish(TaskEvent::Removed { task_id: 1 });
    windows_of(&running, 0);
}

#[test]
fn fr4_a_task_window_opens_at_its_monitors_scale() {
    let running = start(None);
    running.android.start();
    let mut notes = task(1, "Notes", 400, 300);
    notes.density_dpi = 130;
    notes.max_width = 1920;
    notes.max_height = 1080;
    running.android.publish(TaskEvent::Updated(notes));
    let open = windows_of(&running, 1);
    let dpi = unsafe { GetDpiForWindow(open[0].hwnd as HWND) }.max(96);
    let wanted = density_for_dpi(dpi);

    let (width, height) = rescale((400, 300), 130, wanted);
    assert_eq!(client_size(open[0].hwnd), (width as i32, height as i32));
    if wanted != 130 {
        running.wait_for("the density to reach the guest", || {
            let requests = running.android.requests.lock().unwrap().clone();
            (requests.first()
                == Some(&TaskRequest::SetDensity {
                    task_id: 1,
                    density_dpi: wanted,
                    forced: false,
                }))
            .then_some(())
        });
        running.wait_for("the size that goes with it", || {
            (last_resize(&running, 1) == Some((width, height))).then_some(())
        });
    }
}

#[test]
fn nfr5_a_service_that_goes_away_closes_every_task_window() {
    let mut running = start(None);
    running
        .android
        .publish(TaskEvent::Updated(task(1, "Clock", 400, 300)));
    windows_of(&running, 1);

    // The service stops: no new connection is accepted, and the watch ends.
    drop(running.service.take());
    running.android.end_watches();
    windows_of(&running, 0);
}

/// A renderer whose Vulkan device the test loses and makes again, as a GPU reset does, and
/// says so, as the renderer's DeviceState does.
#[derive(Default)]
struct ResettingPresenter {
    generation: AtomicU64,
    told: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
}

impl ResettingPresenter {
    /// The renderer lost its device, and says so.
    fn lose_device(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        for changed in self.told.lock().unwrap().iter() {
            changed();
        }
    }
}

impl DisplayPresenter for ResettingPresenter {
    fn present_displays(&self, _: Option<Arc<dyn DisplaySink>>) -> Result<(), String> {
        Ok(())
    }
    fn adapter_luid(&self) -> Option<[u8; 8]> {
        None
    }
    fn device_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
    fn on_device_change(&self, changed: Arc<dyn Fn() + Send + Sync>) {
        self.told.lock().unwrap().push(changed);
    }
}

/// The requests the fake Android was given from the `skip`th on.
fn requests_since(running: &Running, skip: usize) -> Vec<TaskRequest> {
    running.android.requests.lock().unwrap()[skip..].to_vec()
}

#[test]
fn nfr5_every_input_of_a_window_taken_over_after_a_gpu_reset_reaches_the_new_task() {
    let presenter = Arc::new(ResettingPresenter::default());
    let running = start_with(
        Some(Arc::clone(&presenter) as Arc<dyn DisplayPresenter>),
        None,
    );
    running.android.start();
    let app = "com.example.app9";
    running
        .android
        .publish(TaskEvent::Updated(task_at_monitor_density(9, 400, 300)));
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd;

    // A GPU reset, which the renderer tells and the window manager looks at; then the app's
    // task ends because of it, and the window stays for the app's next task.
    presenter.lose_device();
    running.wait_for_gpu_reset_seen();
    running.android.publish(TaskEvent::Removed { task_id: 9 });
    running.wait_for("the app to be started again", || {
        running
            .android
            .requests
            .lock()
            .unwrap()
            .contains(&TaskRequest::Launch {
                package_name: app.into(),
            })
            .then_some(())
    });
    assert_eq!(windows_of(&running, 1)[0].hwnd, hwnd);

    // The app's new task takes the window over. Its title follows the window host's word on
    // which task the window shows, on the same connection, so once the title is there every
    // input after it goes to the new task.
    let mut again = task_at_monitor_density(14, 400, 300);
    again.package_name = app.into();
    again.label = "Notes again".into();
    again.can_go_back = true;
    running.android.publish(TaskEvent::Updated(again));
    running.wait_for("the window to show the new task's title", || {
        (title(hwnd) == "Notes again").then_some(())
    });
    let open = running.windows();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].hwnd, hwnd);
    let window = hwnd as HWND;

    // The mouse and the wheel.
    let (width, height) = client_size(hwnd);
    let (x, y) = (width / 2, height / 2);
    let mut point = POINT { x, y };
    unsafe { ClientToScreen(window, &mut point) };
    unsafe {
        PostMessageW(window, WM_LBUTTONDOWN, MK_LBUTTON as usize, lparam(x, y));
        PostMessageW(window, WM_LBUTTONUP, 0, lparam(x, y));
        PostMessageW(
            window,
            WM_MOUSEWHEEL,
            ((-120i16) as u16 as usize) << 16,
            lparam(point.x, point.y),
        );
    }
    let given: Vec<(i32, PointerAction)> = pointers(&running, 3)
        .iter()
        .map(|event| (event.task_id, event.action))
        .collect();
    assert_eq!(
        given,
        vec![
            (14, PointerAction::Down),
            (14, PointerAction::Up),
            (14, PointerAction::Scroll)
        ]
    );

    // A key, and a letter typed as text.
    send_key(window, WM_KEYDOWN, VK_RETURN, 0x1c, false);
    send_key(window, WM_KEYUP, VK_RETURN, 0x1c, false);
    unsafe {
        PostMessageW(
            window,
            WM_KEYDOWN,
            VK_A as usize,
            key_lparam(0x1e, false, true),
        );
        PostMessageW(
            window,
            WM_KEYUP,
            VK_A as usize,
            key_lparam(0x1e, false, false),
        );
    }
    assert_eq!(
        text(&running, 1),
        vec![ImeEvent::Commit {
            task_id: 14,
            text: "a".into()
        }]
    );

    // The title bar's back arrow, which the new task shows since it can go back.
    use dsa_host_windows::app_window::caption::HT_BACK;
    unsafe {
        PostMessageW(window, WM_NCLBUTTONDOWN, HT_BACK as usize, 0);
        PostMessageW(window, WM_NCLBUTTONUP, HT_BACK as usize, 0);
    }
    let sent: Vec<(i32, KeyAction, u32)> = keys(&running, 4)
        .iter()
        .map(|event| (event.task_id, event.action, event.key_code))
        .collect();
    assert_eq!(
        sent,
        vec![
            (14, KeyAction::Down, keycode::ENTER),
            (14, KeyAction::Up, keycode::ENTER),
            (14, KeyAction::Down, keycode::BACK),
            (14, KeyAction::Up, keycode::BACK),
        ]
    );

    // A resize, a maximise and a close are asked of the new task.
    resize_to(hwnd, 640, 520);
    let (width, height) = client_size(hwnd);
    running.wait_for("the new size to reach the new task", || {
        (last_resize(&running, 14) == Some((width as u32, height as u32))).then_some(())
    });
    let before = running.android.requests.lock().unwrap().len();
    unsafe { ShowWindow(window, SW_MAXIMIZE) };
    running.wait_for("the maximised size to reach Android", || {
        requests_since(&running, before)
            .iter()
            .any(|request| matches!(request, TaskRequest::Resize { .. }))
            .then_some(())
    });
    unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
    running.wait_for("the close to reach Android", || {
        requests_since(&running, before)
            .contains(&TaskRequest::Close { task_id: 14 })
            .then_some(())
    });
    // Nothing went to the task that ended.
    let all = running.android.requests.lock().unwrap().clone();
    let launch = all
        .iter()
        .position(|request| {
            *request
                == TaskRequest::Launch {
                    package_name: app.into(),
                }
        })
        .unwrap();
    for request in &all[launch..] {
        let named = match request {
            TaskRequest::Resize { task_id, .. } | TaskRequest::Close { task_id } => Some(*task_id),
            _ => None,
        };
        assert_ne!(named, Some(9), "{request:?} went to the task that ended");
    }
    // A hover can come from the machine's own cursor resting over the window before the
    // reset; everything the test did went to the new task.
    let pointed: Vec<PointerEvent> = running
        .android
        .pointers
        .lock()
        .unwrap()
        .iter()
        .filter(|event| {
            !matches!(
                event.action,
                PointerAction::HoverMove | PointerAction::HoverExit
            )
        })
        .copied()
        .collect();
    assert!(
        pointed.iter().all(|event| event.task_id == 14),
        "{pointed:?}"
    );
    let typed = running.android.text.lock().unwrap().clone();
    assert!(typed.iter().all(|event| event.task_id() == 14), "{typed:?}");
}

#[test]
fn fr3_a_window_host_names_its_app_by_its_file_or_its_argument() {
    use std::path::Path;
    let none: Vec<String> = Vec::new();
    assert_eq!(
        app_window::package_of(
            Path::new(r"C:\Users\u\AppData\Local\DSA\apps\com.android.settings.exe"),
            &none
        ),
        Some("com.android.settings".to_string())
    );
    // Each app's program is in a folder named after its package, and named after the app.
    assert_eq!(
        app_window::package_of(
            Path::new(r"C:\Users\u\AppData\Local\DSA\apps\com.android.deskclock\Clock.exe"),
            &none
        ),
        Some("com.android.deskclock".to_string())
    );
    assert_eq!(
        app_window::package_of(
            Path::new(r"C:\Users\u\AppData\Local\DSA\apps\com.example.notes\My.Notes.exe"),
            &none
        ),
        Some("com.example.notes".to_string())
    );
    assert_eq!(
        app_window::package_of(Path::new(r"C:\Program Files\DSA\dsa-app-window.exe"), &none),
        None
    );
    let named = vec!["--package".to_string(), "org.example.notes".to_string()];
    assert_eq!(
        app_window::package_of(Path::new("dsa-app-window.exe"), &named),
        Some("org.example.notes".to_string())
    );
    let bad = vec!["--package".to_string(), r"..\evil".to_string()];
    assert_eq!(app_window::package_of(Path::new("x.y.exe"), &bad), None);
}

/// The button flags a button message carries in its `wparam` (`MK_LBUTTON`, `MK_RBUTTON`).
const MK_LBUTTON: u32 = 0x0001;
const MK_RBUTTON: u32 = 0x0002;

fn lparam(x: i32, y: i32) -> isize {
    ((y as i16 as u16 as usize) << 16 | x as i16 as u16 as usize) as isize
}

/// Waits until the fake Android has been given `count` pointer events other than hover
/// events, and returns those. The tests post only button and wheel messages; a hover can
/// still arrive when the machine's real cursor happens to rest over the test window.
fn pointers(running: &Running, count: usize) -> Vec<PointerEvent> {
    running.wait_for(&format!("{count} pointer events in Android"), || {
        let given: Vec<PointerEvent> = running
            .android
            .pointers
            .lock()
            .unwrap()
            .iter()
            .filter(|event| {
                !matches!(
                    event.action,
                    PointerAction::HoverMove | PointerAction::HoverExit
                )
            })
            .copied()
            .collect();
        (given.len() >= count).then_some(given)
    })
}

#[test]
fn fr5_a_right_click_in_a_task_window_reaches_its_task_as_a_secondary_click() {
    let running = start(None);
    running.android.start();
    running
        .android
        .publish(TaskEvent::Updated(task(7, "Clock", 400, 300)));
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd as HWND;
    let (width, height) = client_size(open[0].hwnd);
    let (x, y) = (width / 2, height / 4);
    unsafe {
        PostMessageW(hwnd, WM_RBUTTONDOWN, MK_RBUTTON as usize, lparam(x, y));
        PostMessageW(hwnd, WM_RBUTTONUP, 0, lparam(x, y));
    }
    let given = pointers(&running, 2);
    let summary: Vec<(i32, PointerAction, PointerTool, u32)> = given
        .iter()
        .map(|event| (event.task_id, event.action, event.tool, event.buttons))
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                7,
                PointerAction::Down,
                PointerTool::Mouse,
                buttons::SECONDARY
            ),
            (7, PointerAction::Up, PointerTool::Mouse, 0),
        ]
    );
    // The window shows the task 1:1, so the point is the same pixel of the task, kept
    // inside it while the window is larger (the smallest window can exceed a small task).
    let expected_x = x.min(399) as f32;
    let expected_y = y.min(299) as f32;
    assert!((given[0].x - expected_x).abs() <= 2.0, "{:?}", given[0]);
    assert!((given[0].y - expected_y).abs() <= 2.0, "{:?}", given[0]);
}

#[test]
fn fr5_the_four_corners_of_a_task_window_land_on_the_corners_of_its_task() {
    let running = start(None);
    running.android.start();
    running
        .android
        .publish(TaskEvent::Updated(task(7, "Clock", 400, 300)));
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd as HWND;
    let (width, height) = client_size(open[0].hwnd);
    let corners = [
        ((0, 0), (0.0, 0.0)),
        ((width - 1, 0), (399.0, 0.0)),
        ((0, height - 1), (0.0, 299.0)),
        ((width - 1, height - 1), (399.0, 299.0)),
    ];
    for ((x, y), _) in corners {
        unsafe {
            PostMessageW(hwnd, WM_LBUTTONDOWN, MK_LBUTTON as usize, lparam(x, y));
            PostMessageW(hwnd, WM_LBUTTONUP, 0, lparam(x, y));
        }
    }
    let given = pointers(&running, 8);
    for (index, (client, guest)) in corners.iter().enumerate() {
        let down = given[index * 2];
        assert_eq!(down.action, PointerAction::Down);
        assert!(
            (down.x - guest.0).abs() <= 2.0 && (down.y - guest.1).abs() <= 2.0,
            "client point {client:?} of a {width}x{height} window landed at ({}, {}), \
             expected {guest:?}",
            down.x,
            down.y
        );
    }
}

#[test]
fn fr5_the_wheel_in_a_task_window_scrolls_its_task() {
    let running = start(None);
    running.android.start();
    running
        .android
        .publish(TaskEvent::Updated(task(7, "Clock", 400, 300)));
    let open = windows_of(&running, 1);
    let hwnd = open[0].hwnd as HWND;
    let mut point = POINT { x: 10, y: 20 };
    unsafe { ClientToScreen(hwnd, &mut point) };
    let down_one_notch = ((-120i16) as u16 as usize) << 16;
    unsafe {
        PostMessageW(
            hwnd,
            WM_MOUSEWHEEL,
            down_one_notch,
            lparam(point.x, point.y),
        )
    };
    let scroll = pointers(&running, 1)[0];
    assert_eq!(scroll.action, PointerAction::Scroll);
    assert_eq!((scroll.scroll_x, scroll.scroll_y), (0.0, -1.0));
    // The window shows the task 1:1: the wheel scrolls at the same pixel of the task.
    assert!((scroll.x - 10.0).abs() <= 2.0, "{scroll:?}");
    assert!((scroll.y - 20.0).abs() <= 2.0, "{scroll:?}");
}

/// Reaches the in-memory local API only once `up` is set, as a service that is starting, and
/// tells `tried` when each attempt to reach it was made.
struct Starting {
    up: Arc<AtomicBool>,
    inner: AsUser,
    tried: std::sync::mpsc::Sender<Instant>,
}

impl Connector for Starting {
    fn connect(&mut self, timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        let _ = self.tried.send(Instant::now());
        if !self.up.load(Ordering::SeqCst) {
            return Err(TransportError::Closed);
        }
        self.inner.connect(timeout)
    }
}

#[test]
fn fr5_input_while_the_service_is_away_is_dropped_and_input_after_it_returns_arrives() {
    let (api_listener, api_connector) = local::pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(Box::new(api_listener), androids.clone());
    let up = Arc::new(AtomicBool::new(false));
    let (events, received) = std::sync::mpsc::channel();
    let (tried, tries) = std::sync::mpsc::channel();
    let connector = Starting {
        up: Arc::clone(&up),
        inner: AsUser(api_connector),
        tried,
    };
    let thread = thread::spawn(move || serve_input(Box::new(connector), received, None));
    let event =
        |x: f32| PointerEvent::new(7, PointerAction::HoverMove, PointerTool::Mouse, (x, 1.0));
    events.send(event(1.0).into()).unwrap();
    // The input thread tries the service for it, and the service is away.
    let refused = tries
        .recv_timeout(WAIT)
        .expect("the input thread never tried the service");
    up.store(true, Ordering::SeqCst);
    androids.android(USER).unwrap().start();
    let android = androids.of(USER).unwrap();
    let told = Bell::new();
    android.ring_when_told(&told);
    // The thread tries the service again only for input that comes once its wait after the
    // refusal is over; input from then on arrives. Nothing tells when that wait ends (the
    // thread looks at the time when input comes), so the input is sent once it has.
    thread::sleep((refused + INPUT_RETRY).saturating_duration_since(Instant::now()));
    events.send(event(2.0).into()).unwrap();
    let delivered = wait_on(&told, "input to arrive once the service is back", || {
        let given = android.pointers.lock().unwrap().clone();
        (!given.is_empty()).then_some(given)
    });
    assert!(
        delivered.iter().all(|given| given.x == 2.0),
        "{delivered:?}"
    );
    drop(events);
    thread.join().unwrap();
}

/// The `lparam` of a key message: a repeat count of one, the scan code, the extended-key
/// flag, and for a release the previous-state and transition bits.
fn key_lparam(scan: u32, extended: bool, down: bool) -> isize {
    let mut bits = 1usize | ((scan as usize) << 16);
    if extended {
        bits |= 1 << 24;
    }
    if !down {
        bits |= (1 << 30) | (1 << 31);
    }
    bits as isize
}

/// Sends a key message to the window and returns once the window has handled it.
fn send_key(hwnd: HWND, message: u32, vk: u16, scan: u32, extended: bool) {
    let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
    unsafe { SendMessageW(hwnd, message, vk as usize, key_lparam(scan, extended, down)) };
}

/// Waits until the fake Android has been given `count` key events, and returns them with
/// the lock bits cleared, since those follow the locks of the machine the test runs on.
fn keys(running: &Running, count: usize) -> Vec<KeyEvent> {
    running.wait_for(&format!("{count} key events in Android"), || {
        let given: Vec<KeyEvent> = running
            .android
            .keys
            .lock()
            .unwrap()
            .iter()
            .map(|event| KeyEvent {
                meta_state: event.meta_state & !meta::LOCKS,
                ..*event
            })
            .collect();
        (given.len() >= count).then_some(given)
    })
}

fn one_task_window(running: &Running) -> HWND {
    running.android.start();
    running
        .android
        .publish(TaskEvent::Updated(task(7, "Notes", 400, 300)));
    windows_of(running, 1)[0].hwnd as HWND
}

#[test]
fn fr16_keys_in_a_task_window_reach_its_task_with_their_codes_and_modifiers() {
    let running = start(None);
    let hwnd = one_task_window(&running);
    // Ctrl+A, then a held Backspace that repeats, then the keypad's Enter.
    send_key(hwnd, WM_KEYDOWN, VK_CONTROL, 0x1d, false);
    send_key(hwnd, WM_KEYDOWN, VK_A, 0x1e, false);
    send_key(hwnd, WM_KEYUP, VK_A, 0x1e, false);
    send_key(hwnd, WM_KEYUP, VK_CONTROL, 0x1d, false);
    send_key(hwnd, WM_KEYDOWN, VK_BACK, 0x0e, false);
    send_key(hwnd, WM_KEYDOWN, VK_BACK, 0x0e, false);
    send_key(hwnd, WM_KEYUP, VK_BACK, 0x0e, false);
    send_key(hwnd, WM_KEYDOWN, VK_RETURN, 0x1c, true);
    send_key(hwnd, WM_KEYUP, VK_RETURN, 0x1c, true);
    let ctrl = meta::CTRL_ON | meta::CTRL_LEFT_ON;
    let summary: Vec<(i32, KeyAction, u32, u32, u32)> = keys(&running, 9)
        .iter()
        .map(|event| {
            (
                event.task_id,
                event.action,
                event.key_code,
                event.repeat_count,
                event.meta_state,
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (7, KeyAction::Down, keycode::CTRL_LEFT, 0, ctrl),
            (7, KeyAction::Down, keycode::A, 0, ctrl),
            (7, KeyAction::Up, keycode::A, 0, ctrl),
            (7, KeyAction::Up, keycode::CTRL_LEFT, 0, 0),
            (7, KeyAction::Down, keycode::DEL, 0, 0),
            (7, KeyAction::Down, keycode::DEL, 1, 0),
            (7, KeyAction::Up, keycode::DEL, 0, 0),
            (7, KeyAction::Down, keycode::NUMPAD_ENTER, 0, 0),
            (7, KeyAction::Up, keycode::NUMPAD_ENTER, 0, 0),
        ]
    );
}

#[test]
fn fr16_right_modifiers_and_alt_keys_reach_the_task() {
    let running = start(None);
    let hwnd = one_task_window(&running);
    send_key(hwnd, WM_KEYDOWN, VK_SHIFT, 0x36, false);
    send_key(hwnd, WM_KEYDOWN, VK_OEM_1, 0x27, false);
    send_key(hwnd, WM_KEYUP, VK_OEM_1, 0x27, false);
    send_key(hwnd, WM_KEYUP, VK_SHIFT, 0x36, false);
    // Alt comes as system key messages.
    send_key(hwnd, WM_SYSKEYDOWN, VK_MENU, 0x38, false);
    send_key(hwnd, WM_SYSKEYDOWN, VK_TAB, 0x0f, false);
    send_key(hwnd, WM_SYSKEYUP, VK_TAB, 0x0f, false);
    send_key(hwnd, WM_KEYUP, VK_MENU, 0x38, false);
    let shift = meta::SHIFT_ON | meta::SHIFT_RIGHT_ON;
    let alt = meta::ALT_ON | meta::ALT_LEFT_ON;
    let summary: Vec<(KeyAction, u32, u32)> = keys(&running, 8)
        .iter()
        .map(|event| (event.action, event.key_code, event.meta_state))
        .collect();
    assert_eq!(
        summary,
        vec![
            (KeyAction::Down, keycode::SHIFT_RIGHT, shift),
            (KeyAction::Down, keycode::SEMICOLON, shift),
            (KeyAction::Up, keycode::SEMICOLON, shift),
            (KeyAction::Up, keycode::SHIFT_RIGHT, 0),
            (KeyAction::Down, keycode::ALT_LEFT, alt),
            (KeyAction::Down, keycode::TAB, alt),
            (KeyAction::Up, keycode::TAB, alt),
            (KeyAction::Up, keycode::ALT_LEFT, 0),
        ]
    );
}

#[test]
fn fr16_losing_the_focus_releases_every_key_still_held() {
    let running = start(None);
    let hwnd = one_task_window(&running);
    send_key(hwnd, WM_KEYDOWN, VK_SHIFT, 0x2a, false);
    send_key(hwnd, WM_KEYDOWN, VK_RIGHT, 0x4d, true);
    unsafe { SendMessageW(hwnd, WM_KILLFOCUS, 0, 0) };
    let given = keys(&running, 4);
    let released: Vec<(KeyAction, u32, bool)> = given[2..]
        .iter()
        .map(|event| (event.action, event.key_code, event.canceled))
        .collect();
    assert_eq!(
        released,
        vec![
            (KeyAction::Up, keycode::DPAD_RIGHT, true),
            (KeyAction::Up, keycode::SHIFT_LEFT, true),
        ]
    );
    // The real releases, which arrive wherever the focus went, are not sent again.
    send_key(hwnd, WM_KEYUP, VK_RIGHT, 0x4d, true);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(running.android.keys.lock().unwrap().len(), 4);
}

/// Waits until the fake Android has been given `count` pieces of text input, and returns
/// them.
fn text(running: &Running, count: usize) -> Vec<ImeEvent> {
    running.wait_for(&format!("{count} pieces of text in Android"), || {
        let given = running.android.text.lock().unwrap().clone();
        (given.len() >= count).then_some(given)
    })
}

fn commit(text: &str) -> ImeEvent {
    ImeEvent::Commit {
        task_id: 7,
        text: text.into(),
    }
}

#[test]
fn fr6_a_key_that_types_a_letter_reaches_the_task_as_text_and_never_as_a_key() {
    let running = start(None);
    let hwnd = one_task_window(&running);
    // Through the window's own message loop, which turns the key into its character as it
    // does for a real key; then Enter, which types no text and goes as a key.
    unsafe {
        PostMessageW(
            hwnd,
            WM_KEYDOWN,
            VK_A as usize,
            key_lparam(0x1e, false, true),
        );
        PostMessageW(
            hwnd,
            WM_KEYUP,
            VK_A as usize,
            key_lparam(0x1e, false, false),
        );
        PostMessageW(
            hwnd,
            WM_KEYDOWN,
            VK_RETURN as usize,
            key_lparam(0x1c, false, true),
        );
        PostMessageW(
            hwnd,
            WM_KEYUP,
            VK_RETURN as usize,
            key_lparam(0x1c, false, false),
        );
    }
    let codes: Vec<(KeyAction, u32)> = keys(&running, 2)
        .iter()
        .map(|event| (event.action, event.key_code))
        .collect();
    assert_eq!(
        codes,
        vec![
            (KeyAction::Down, keycode::ENTER),
            (KeyAction::Up, keycode::ENTER)
        ]
    );
    // The letter, once, as the layout typed it; Enter's carriage return is not text.
    assert_eq!(text(&running, 1), vec![commit("a")]);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(running.android.text.lock().unwrap().len(), 1);
    assert_eq!(running.android.keys.lock().unwrap().len(), 2);
}

#[test]
fn fr6_characters_of_any_layout_reach_the_task_as_text() {
    let running = start(None);
    let hwnd = one_task_window(&running);
    unsafe {
        // A German layout's sharp s, then U+1F600 in its two halves, then a carriage return,
        // whose key went as a key event.
        for unit in [0xdf_usize, 0xd83d, 0xde00, 0x0d, 0x6b] {
            SendMessageW(hwnd, WM_CHAR, unit, 1);
        }
    }
    assert_eq!(
        text(&running, 3),
        vec![commit("\u{df}"), commit("\u{1f600}"), commit("k")]
    );
    assert!(running.android.keys.lock().unwrap().is_empty());
}

#[test]
fn fr6_the_window_reads_the_editor_the_guest_describes_and_types_into_it() {
    let running = start(None);
    let hwnd = one_task_window(&running);
    let editor = ImeEditor {
        kind: InputKind::Email,
        text: "me@".into(),
        text_start: 0,
        selection: (3, 3),
        composition: None,
    };
    running.android.publish(TaskEvent::ImeEditor {
        task_id: 7,
        editor: editor.clone(),
    });
    running.wait_for("the window to read the editor", || {
        (running.windows().first()?.ime_editor.as_ref() == Some(&editor)).then_some(())
    });
    // A character typed without an input method goes at the cursor, once.
    unsafe {
        SendMessageW(hwnd, WM_CHAR, usize::from(b'z'), 1);
    }
    assert_eq!(text(&running, 1), vec![commit("z")]);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(running.android.text.lock().unwrap().len(), 1);
}

#[test]
fn fr6_a_character_typed_where_no_editor_takes_text_still_reaches_the_task() {
    let running = start(None);
    let hwnd = one_task_window(&running);
    running.android.publish(TaskEvent::ImeEditor {
        task_id: 7,
        editor: ImeEditor::none(),
    });
    running.wait_for("the window to read that no editor takes text", || {
        let window = running.windows().first()?.clone();
        (window.ime_editor?.kind == InputKind::None).then_some(())
    });
    // A game reads it as the keys that type it, which the agent finds for the text.
    unsafe {
        SendMessageW(hwnd, WM_CHAR, usize::from(b'w'), 1);
    }
    assert_eq!(text(&running, 1), vec![commit("w")]);
}

#[test]
fn fr6_the_window_places_the_input_method_at_the_cursor_the_guest_reports() {
    let running = start(None);
    one_task_window(&running);
    let cursor = ImeCursor {
        left: 120,
        top: 64,
        right: 122,
        bottom: 96,
    };
    running
        .android
        .publish(TaskEvent::ImeCursor { task_id: 7, cursor });
    running.wait_for("the window to place the input method at the cursor", || {
        (running.windows().first()?.ime_cursor == Some(cursor)).then_some(())
    });
}

/// Each word the guest was given on whether any task window is shown, in order.
fn shown_words(running: &Running) -> Vec<bool> {
    running.android.shown.lock().unwrap().clone()
}

fn wait_for_shown(running: &Running, shown: bool) {
    running.wait_for(
        &format!("the guest to hear whether a window is shown ({shown})"),
        || (shown_words(running).last() == Some(&shown)).then_some(()),
    );
}

#[test]
fn fr10_minimizing_and_closing_every_task_window_tells_the_guest_none_is_shown() {
    let running = start(None);
    running.android.start();
    // No window yet.
    wait_for_shown(&running, false);
    running
        .android
        .publish(TaskEvent::Updated(task(7, "Clock", 400, 300)));
    running
        .android
        .publish(TaskEvent::Updated(task(8, "Maps", 400, 300)));
    let open = windows_of(&running, 2);
    wait_for_shown(&running, true);

    // One window minimized leaves the other shown.
    unsafe { ShowWindow(open[0].hwnd as HWND, SW_MINIMIZE) };
    thread::sleep(Duration::from_millis(300));
    assert_eq!(shown_words(&running).last(), Some(&true));
    unsafe { ShowWindow(open[1].hwnd as HWND, SW_MINIMIZE) };
    wait_for_shown(&running, false);

    // Restoring a window shows it again, which wakes the guest.
    unsafe { ShowWindow(open[1].hwnd as HWND, SW_RESTORE) };
    wait_for_shown(&running, true);

    // Closing the shown window leaves only a minimized one.
    unsafe { PostMessageW(open[1].hwnd as HWND, WM_CLOSE, 0, 0) };
    wait_for_shown(&running, false);
    unsafe { ShowWindow(open[0].hwnd as HWND, SW_RESTORE) };
    wait_for_shown(&running, true);
    unsafe { PostMessageW(open[0].hwnd as HWND, WM_CLOSE, 0, 0) };
    wait_for_shown(&running, false);
}

/// Fingers and a pen put into the machine's real input with Windows' synthetic pointer
/// devices, so they reach a task window the way a touchscreen's and a pen's do: through the
/// window's hit test and its pointer messages, not as messages posted to it.
///
/// They move the machine's real input, so they are ignored unless asked for, and the
/// Installer test workflow asks for them on its Windows runners, where nobody is using the
/// desktop.
mod real_input {
    use super::*;
    use dsa_host_windows::compositor::touch_gestures::{GestureSetting, SystemGestures};
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        keybd_event, KEYEVENTF_KEYUP, VK_ESCAPE,
    };
    use windows_sys::Win32::UI::Input::Pointer::{
        POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_UP,
        POINTER_FLAG_UPDATE, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetClassNameW, IsIconic, WindowFromPoint, GA_ROOT, HTMINBUTTON, HWND_TOPMOST,
        PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_MASK_PRESSURE, PEN_MASK_TILT_X,
        PEN_MASK_TILT_Y, POINTER_INPUT_TYPE, PT_PEN, PT_TOUCH, SWP_NOSIZE, TOUCH_MASK_CONTACTAREA,
        TOUCH_MASK_PRESSURE, WM_NCHITTEST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, SetForegroundWindow, SystemParametersInfoW,
    };

    /// One contact of a synthetic pointer device's frame (`POINTER_TYPE_INFO`).
    #[repr(C)]
    #[derive(Clone, Copy)]
    union Contact {
        touch: POINTER_TOUCH_INFO,
        pen: POINTER_PEN_INFO,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PointerTypeInfo {
        kind: POINTER_INPUT_TYPE,
        contact: Contact,
    }

    /// `POINTER_FEEDBACK_NONE`: Windows draws no touch or pen feedback for the contacts.
    const NO_FEEDBACK: i32 = 3;

    // user32's synthetic pointer devices, declared as user32 exports them, so the tests need
    // no more of windows-sys than the pointer structures.
    #[link(name = "user32")]
    extern "system" {
        fn CreateSyntheticPointerDevice(
            kind: POINTER_INPUT_TYPE,
            max_count: u32,
            mode: i32,
        ) -> *mut c_void;
        fn InjectSyntheticPointerInput(
            device: *mut c_void,
            info: *const PointerTypeInfo,
            count: u32,
        ) -> i32;
        fn DestroySyntheticPointerDevice(device: *mut c_void);
    }

    /// A synthetic touchscreen or pen, gone when dropped.
    struct Device(*mut c_void);

    impl Device {
        fn new(kind: POINTER_INPUT_TYPE, contacts: u32) -> Device {
            // SAFETY: plain values; the device is destroyed when dropped.
            let device = unsafe { CreateSyntheticPointerDevice(kind, contacts, NO_FEEDBACK) };
            assert!(
                !device.is_null(),
                "Windows would not make a synthetic pointer device of type {kind} on this \
                 machine: {}",
                std::io::Error::last_os_error()
            );
            Device(device)
        }

        /// Puts one frame of contacts into the machine's input, and gives Windows a moment
        /// to deliver it, as a digitizer's next frame would come.
        fn inject(&self, frame: &[PointerTypeInfo]) {
            // SAFETY: the frame outlives the call and holds `frame.len()` contacts.
            let injected =
                unsafe { InjectSyntheticPointerInput(self.0, frame.as_ptr(), frame.len() as u32) };
            assert_ne!(
                injected,
                0,
                "Windows refused synthetic pointer input: {}",
                std::io::Error::last_os_error()
            );
            thread::sleep(Duration::from_millis(16));
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: made by CreateSyntheticPointerDevice and destroyed once.
            unsafe { DestroySyntheticPointerDevice(self.0) };
        }
    }

    const DOWN: u32 = POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
    const MOVING: u32 = POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
    const HOVERING: u32 = POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE;
    /// A finger that lifts is gone; a pen that lifts stays in range, hovering.
    const LIFTED: u32 = POINTER_FLAG_UP;
    const PEN_LIFTED: u32 = POINTER_FLAG_UP | POINTER_FLAG_INRANGE;
    /// A pen that leaves the digitizer's range: an update that is neither in range nor in
    /// contact.
    const OUT_OF_RANGE: u32 = POINTER_FLAG_UPDATE;

    fn finger(id: u32, flags: u32, at: POINT) -> PointerTypeInfo {
        // SAFETY: plain data, for which all zero is a valid value.
        let mut touch: POINTER_TOUCH_INFO = unsafe { std::mem::zeroed() };
        touch.pointerInfo.pointerType = PT_TOUCH;
        touch.pointerInfo.pointerId = id;
        touch.pointerInfo.pointerFlags = flags;
        touch.pointerInfo.ptPixelLocation = at;
        touch.touchMask = TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE;
        touch.rcContact = RECT {
            left: at.x - 2,
            top: at.y - 2,
            right: at.x + 2,
            bottom: at.y + 2,
        };
        touch.pressure = if flags & POINTER_FLAG_INCONTACT != 0 {
            512
        } else {
            0
        };
        PointerTypeInfo {
            kind: PT_TOUCH,
            contact: Contact { touch },
        }
    }

    fn pen(flags: u32, pen_flags: u32, pressure: u32, at: POINT) -> PointerTypeInfo {
        // SAFETY: plain data, for which all zero is a valid value.
        let mut pen: POINTER_PEN_INFO = unsafe { std::mem::zeroed() };
        pen.pointerInfo.pointerType = PT_PEN;
        pen.pointerInfo.pointerFlags = flags;
        pen.pointerInfo.ptPixelLocation = at;
        pen.penFlags = pen_flags;
        pen.penMask = PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y;
        pen.pressure = pressure;
        pen.tiltX = 30;
        pen.tiltY = -20;
        PointerTypeInfo {
            kind: PT_PEN,
            contact: Contact { pen },
        }
    }

    /// The desktop's events that say what the real input tests wait for may have changed: a
    /// new foreground window, a window shown, hidden, cloaked, uncloaked, moved, reordered,
    /// minimized or gone (`SetWinEventHook`, as the window manager hears covers), and a
    /// changed system setting (`WM_SETTINGCHANGE`, which Windows broadcasts when the touch
    /// gestures are written with `SPIF_SENDCHANGE`). They are heard on a thread of their own,
    /// whose message loop the hooks and its hidden window need, and set an event the test
    /// waits on.
    struct DesktopEvents {
        /// Set (auto-reset) on each of those events.
        changed: windows_sys::Win32::Foundation::HANDLE,
        thread_id: u32,
        thread: Option<thread::JoinHandle<()>>,
    }

    /// The events [`DesktopEvents`] hears, as `SetWinEventHook` ranges.
    const DESKTOP_EVENTS: [(u32, u32); 6] = {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE,
            EVENT_OBJECT_REORDER, EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_DESKTOPSWITCH,
            EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
        };
        [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_DESKTOPSWITCH),
            // Destroyed, shown, hidden and reordered are four numbers in a row.
            (EVENT_OBJECT_DESTROY, EVENT_OBJECT_REORDER),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        ]
    };

    thread_local! {
        /// The event the hook thread's callbacks set.
        static DESKTOP_CHANGED: std::cell::Cell<windows_sys::Win32::Foundation::HANDLE> =
            const { std::cell::Cell::new(std::ptr::null_mut()) };
    }

    unsafe extern "system" fn desktop_event(
        _hook: windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK,
        _event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        _thread: u32,
        _time: u32,
    ) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CHILDID_SELF, OBJID_WINDOW};
        // A window's own events, not those of its caret, cursor or controls' parts.
        if id_object != OBJID_WINDOW || id_child != CHILDID_SELF as i32 || hwnd.is_null() {
            return;
        }
        windows_sys::Win32::System::Threading::SetEvent(DESKTOP_CHANGED.with(|c| c.get()));
    }

    unsafe extern "system" fn settings_window(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        use windows_sys::Win32::UI::WindowsAndMessaging::{DefWindowProcW, WM_SETTINGCHANGE};
        if message == WM_SETTINGCHANGE {
            windows_sys::Win32::System::Threading::SetEvent(DESKTOP_CHANGED.with(|c| c.get()));
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }

    impl DesktopEvents {
        /// Starts hearing the events; returns once they are heard, so nothing after this call
        /// is missed.
        fn start() -> DesktopEvents {
            use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentThreadId};
            use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, PeekMessageW,
                RegisterClassW, TranslateMessage, MSG, PM_NOREMOVE, WINEVENT_OUTOFCONTEXT,
                WNDCLASSW, WS_POPUP,
            };
            // SAFETY: an unnamed auto-reset event, closed when this is dropped.
            let changed = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
            assert!(!changed.is_null(), "{}", std::io::Error::last_os_error());
            let event = changed as usize;
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let thread = thread::spawn(move || {
                let changed = event as windows_sys::Win32::Foundation::HANDLE;
                DESKTOP_CHANGED.with(|c| c.set(changed));
                let class: Vec<u16> = "DsaTestDesktopEvents\0".encode_utf16().collect();
                // SAFETY: hooks and a hidden top-level window of this thread (only a top-level
                // window hears a broadcast), undone before the thread ends. Its class is
                // registered once per process; a second registration fails harmlessly.
                unsafe {
                    let mut message: MSG = std::mem::zeroed();
                    // Makes this thread's message queue, so the quit can be posted at once.
                    PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                    let mut window_class: WNDCLASSW = std::mem::zeroed();
                    window_class.lpfnWndProc = Some(settings_window);
                    window_class.lpszClassName = class.as_ptr();
                    RegisterClassW(&window_class);
                    let window = CreateWindowExW(
                        0,
                        class.as_ptr(),
                        class.as_ptr(),
                        WS_POPUP,
                        0,
                        0,
                        0,
                        0,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null(),
                    );
                    let hooks: Vec<_> = DESKTOP_EVENTS
                        .iter()
                        .map(|(first, last)| {
                            SetWinEventHook(
                                *first,
                                *last,
                                std::ptr::null_mut(),
                                Some(desktop_event),
                                0,
                                0,
                                WINEVENT_OUTOFCONTEXT,
                            )
                        })
                        .collect();
                    let heard = !window.is_null() && hooks.iter().all(|hook| !hook.is_null());
                    let _ = ready_tx.send((GetCurrentThreadId(), heard));
                    if heard {
                        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                            TranslateMessage(&message);
                            DispatchMessageW(&message);
                        }
                    }
                    for hook in hooks.into_iter().filter(|hook| !hook.is_null()) {
                        UnhookWinEvent(hook);
                    }
                    if !window.is_null() {
                        DestroyWindow(window);
                    }
                }
            });
            let (thread_id, heard) = ready_rx
                .recv()
                .expect("the desktop events' thread ended before it said it was ready");
            let events = DesktopEvents {
                changed,
                thread_id,
                thread: Some(thread),
            };
            assert!(
                heard,
                "the desktop's events cannot be heard on this machine: {}",
                std::io::Error::last_os_error()
            );
            events
        }

        /// Waits until the desktop's next event or `until`, whichever comes first, handling
        /// this thread's own window messages meanwhile (a window the test made answers the
        /// setting's broadcast too). True when an event came.
        fn wait(&self, until: Instant) -> bool {
            use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                MsgWaitForMultipleObjects, QS_ALLINPUT,
            };
            loop {
                let left = until.saturating_duration_since(Instant::now());
                let millis = left.as_millis().min(u128::from(u32::MAX - 1)) as u32;
                // SAFETY: waits on an event this owns, or on this thread's messages.
                let woke =
                    unsafe { MsgWaitForMultipleObjects(1, &self.changed, 0, millis, QS_ALLINPUT) };
                pump_messages();
                if woke == WAIT_OBJECT_0 {
                    return true;
                }
                // A message of this thread's own was handled; the desktop has not spoken yet.
                if woke != WAIT_OBJECT_0 + 1 || Instant::now() >= until {
                    return false;
                }
            }
        }
    }

    impl Drop for DesktopEvents {
        fn drop(&mut self) {
            use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
            // SAFETY: ends the thread's message loop, then closes the event it no longer sets.
            unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            unsafe { CloseHandle(self.changed) };
        }
    }

    /// How long a try to bring a window to the front ([`bring_to_front`]) is given before the
    /// next, stronger one (which in the end ends a shell program). The window is looked at
    /// again on each of the desktop's events meanwhile; this only says when a try that has not
    /// worked yet counts as failed, which no event can say.
    const TRY_ANSWER: Duration = Duration::from_millis(500);

    /// A task window on top of every other window, at the top left of its monitor's work
    /// area so the whole window is on the screen, and where its client area begins on the
    /// screen, once the window is the one under `points` (client points). A point counts as
    /// on the window when the window under it, or the top-level window that holds it, is the
    /// task window.
    ///
    /// A topmost window still sits below the shell's own windows, such as the Start menu,
    /// which the ARM64 runner opens by itself. While one covers the contacts it is closed as
    /// a user would close it, with Escape, and the task window is brought to the front; one
    /// that stays is ended. The task window is made the foreground window too, as it is when
    /// a user works in it.
    fn window_on_top(running: &Running, points: &[(i32, i32)]) -> (HWND, POINT) {
        let open = windows_of(running, 1);
        let hwnd = open[0].hwnd as HWND;
        let (_, work) = window_and_work_area(open[0].hwnd);
        // Heard from before the move, so no change after it is missed.
        let desktop = DesktopEvents::start();
        unsafe { SetWindowPos(hwnd, HWND_TOPMOST, work.left, work.top, 0, 0, SWP_NOSIZE) };
        let under = |origin: POINT, point: (i32, i32)| -> HWND {
            unsafe { WindowFromPoint(on_screen(origin, point)) }
        };
        let deadline = Instant::now() + WAIT;
        let mut tries = 0u32;
        let mut next_try = Instant::now();
        loop {
            let mut origin = POINT { x: 0, y: 0 };
            unsafe { ClientToScreen(hwnd, &mut origin) };
            let covers: Vec<HWND> = points
                .iter()
                .map(|&point| under(origin, point))
                .filter(|&found| found != hwnd && unsafe { GetAncestor(found, GA_ROOT) } != hwnd)
                .collect();
            let in_front = unsafe { GetForegroundWindow() } == hwnd;
            if covers.is_empty() && (in_front || tries >= 3) {
                return (hwnd, origin);
            }
            if Instant::now() >= next_try {
                tries += 1;
                next_try = Instant::now() + TRY_ANSWER;
                bring_to_front(hwnd, covers.first().copied(), tries);
            }
            if Instant::now() >= deadline {
                let (window, work) = window_and_work_area(open[0].hwnd);
                let misses: Vec<String> = points
                    .iter()
                    .map(|&point| {
                        let at = on_screen(origin, point);
                        format!(
                            "{point:?} at ({}, {}) on the screen: {}",
                            at.x,
                            at.y,
                            describe_window(under(origin, point))
                        )
                    })
                    .collect();
                panic!(
                    "timed out waiting for the task window to be the window under the \
                     contacts: the task window {} is at ({}, {}) to ({}, {}), its client area \
                     begins at ({}, {}), the work area is ({}, {}) to ({}, {}); under the \
                     contacts: {misses:?}",
                    describe_window(hwnd),
                    window.left,
                    window.top,
                    window.right,
                    window.bottom,
                    origin.x,
                    origin.y,
                    work.left,
                    work.top,
                    work.right,
                    work.bottom,
                );
            }
            // Looked at again when the desktop changes, or when the next try is due.
            desktop.wait(next_try.min(deadline));
        }
    }

    /// As [`window_on_top`], and then the foreground window as well, without exception.
    /// [`window_on_top`] settles for a task window that is under the contacts but not in
    /// front after a few tries, which input tests can live with. A test of what happens while
    /// a task window is in front cannot: on the runners the shell's search pane can hold the
    /// foreground without covering the contacts. A shell window that keeps the foreground is
    /// closed with Escape and then ended, as in [`bring_to_front`].
    fn window_in_front(running: &Running, points: &[(i32, i32)]) -> (HWND, POINT) {
        let desktop = DesktopEvents::start();
        let (hwnd, origin) = window_on_top(running, points);
        let deadline = Instant::now() + WAIT;
        let mut tries = 0u32;
        let mut next_try = Instant::now();
        loop {
            let foreground = unsafe { GetForegroundWindow() };
            let root = if foreground.is_null() {
                foreground
            } else {
                unsafe { GetAncestor(foreground, GA_ROOT) }
            };
            if foreground == hwnd || root == hwnd {
                return (hwnd, origin);
            }
            assert!(
                Instant::now() < deadline,
                "timed out bringing the task window {} to the front; the foreground window is {}",
                describe_window(hwnd),
                describe_window(foreground)
            );
            if Instant::now() >= next_try {
                tries += 1;
                next_try = Instant::now() + TRY_ANSWER;
                // window_on_top has tried three times already, so a shell window that holds
                // the foreground now is ended unless Escape closes it.
                let holder = (!root.is_null()).then_some(root);
                bring_to_front(hwnd, holder, tries + 2);
            }
            // Looked at again when the foreground or another window changes, or when the
            // next try is due.
            desktop.wait(next_try.min(deadline));
        }
    }

    /// The shell's programs whose windows open over every other window: the Start menu,
    /// search, the notification and quick settings panes, and WWAHost, in which Windows
    /// shows its full-screen first-run pages ("Let's finish setting up your device"). On
    /// the ARM64 runner such a page covers the whole screen from sign-in, and Escape does
    /// not close it.
    const SHELL_POPUPS: &[&str] = &[
        "StartMenuExperienceHost.exe",
        "SearchHost.exe",
        "SearchApp.exe",
        "ShellExperienceHost.exe",
        "WWAHost.exe",
    ];

    /// Brings `hwnd` to the front as a user would: Escape closes a Start menu or a search
    /// pane that holds the keyboard, and an Alt tap lets this process move the foreground.
    /// From the third try on, a shell window that still covers the contacts or holds the
    /// foreground (`cover`) is ended; Windows starts its program again when it is next needed.
    fn bring_to_front(hwnd: HWND, cover: Option<HWND>, tries: u32) {
        // SAFETY: plain calls on window handles. The keys go to the foreground window, which
        // is not the task window then, so the task gets neither key.
        unsafe {
            if GetForegroundWindow() != hwnd {
                keybd_event(VK_ESCAPE as u8, 0, 0, 0);
                keybd_event(VK_ESCAPE as u8, 0, KEYEVENTF_KEYUP, 0);
                keybd_event(VK_MENU as u8, 0, 0, 0);
                keybd_event(VK_MENU as u8, 0, KEYEVENTF_KEYUP, 0);
                SetForegroundWindow(hwnd);
            }
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE);
        }
        let Some(cover) = cover else {
            return;
        };
        if tries < 3 {
            return;
        }
        let (process_id, program) = program_of(cover);
        if SHELL_POPUPS
            .iter()
            .any(|name| program.eq_ignore_ascii_case(name))
        {
            eprintln!(
                "{} keeps the window from the front; ending {program} ({process_id})",
                describe_window(cover)
            );
            // SAFETY: opens the shell process by its ID, ends it, and closes the handle.
            unsafe {
                let process = OpenProcess(PROCESS_TERMINATE, 0, process_id);
                if !process.is_null() {
                    TerminateProcess(process, 1);
                    CloseHandle(process);
                }
            }
        }
    }

    /// The ID and the program file name of the process that owns `hwnd`.
    fn program_of(hwnd: HWND) -> (u32, String) {
        let mut process_id = 0u32;
        // SAFETY: writes the owner's ID into a local.
        unsafe { GetWindowThreadProcessId(hwnd, &mut process_id) };
        let mut name = [0u16; 1024];
        let mut length = name.len() as u32;
        // SAFETY: opens the process for its name only, reads it into `name` and closes it.
        let read = unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id);
            if process.is_null() {
                false
            } else {
                let read = QueryFullProcessImageNameW(process, 0, name.as_mut_ptr(), &mut length);
                CloseHandle(process);
                read != 0
            }
        };
        let path = if read {
            String::from_utf16_lossy(&name[..length as usize])
        } else {
            String::new()
        };
        let program = path.rsplit('\\').next().unwrap_or_default().to_string();
        (process_id, program)
    }

    /// A window's handle, class, title and program, for a failure's message.
    fn describe_window(hwnd: HWND) -> String {
        if hwnd.is_null() {
            return "no window".to_string();
        }
        let mut class = [0u16; 128];
        let length = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        let class = String::from_utf16_lossy(&class[..length.max(0) as usize]);
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        let (process_id, program) = program_of(root);
        let caption = title(root as isize);
        format!("{hwnd:?} of class {class:?} titled {caption:?} of {program} ({process_id})")
    }

    fn on_screen(origin: POINT, (x, y): (i32, i32)) -> POINT {
        POINT {
            x: origin.x + x,
            y: origin.y + y,
        }
    }

    /// The pointer events the fake Android was given by `tool`, once `done` holds for them.
    fn given(
        running: &Running,
        tool: PointerTool,
        what: &str,
        done: impl Fn(&[PointerEvent]) -> bool,
    ) -> Vec<PointerEvent> {
        given_after(running, 0, tool, what, done)
    }

    /// As [`given`], from the `skip`th event the fake Android was given on.
    fn given_after(
        running: &Running,
        skip: usize,
        tool: PointerTool,
        what: &str,
        done: impl Fn(&[PointerEvent]) -> bool,
    ) -> Vec<PointerEvent> {
        let deadline = Instant::now() + WAIT;
        let mut seen = 0;
        loop {
            let all: Vec<PointerEvent> = running.android.pointers.lock().unwrap().clone();
            let events: Vec<PointerEvent> = all
                .iter()
                .skip(skip)
                .filter(|event| event.tool == tool)
                .copied()
                .collect();
            if done(&events) {
                return events;
            }
            // What did arrive says which part of the input went missing.
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; the task was given: {all:?}"
            );
            running.bell.wait_until(&mut seen, Some(deadline));
        }
    }

    /// Taps one finger at `at` (a screen point) on the task window `hwnd` until the task gets
    /// the tap, and returns how many events the task had been given by then.
    ///
    /// Windows can ignore touch while and just after a pen is in range ("Ignore touch input
    /// when I'm using my pen"), and the pen test runs just before this one. A tap that comes
    /// through says touch reaches the window at all, so what goes missing after it is down
    /// to the number of fingers. When none comes through, the windows' own messages say where
    /// the taps went: to this window (its input was lost on the way to Android), to another
    /// task window, or to neither (Windows holds touch back, or another window takes it).
    fn one_finger_reaches(running: &Running, hwnd: HWND, at: POINT) -> usize {
        let contacts = || CONTACTS_DOWN.lock().unwrap_or_else(|e| e.into_inner());
        contacts().clear();
        let deadline = Instant::now() + WAIT;
        let mut taps = 0u32;
        loop {
            let start = running.android.pointers.lock().unwrap().len();
            {
                let finger_device = Device::new(PT_TOUCH, 1);
                finger_device.inject(&[finger(0, DOWN, at)]);
                finger_device.inject(&[finger(0, LIFTED, at)]);
            }
            taps += 1;
            // A tap Windows holds back never comes: after this long the finger taps again.
            let tap_deadline = (Instant::now() + Duration::from_secs(2)).min(deadline);
            let mut seen = 0;
            while Instant::now() < tap_deadline {
                let all: Vec<PointerEvent> = running.android.pointers.lock().unwrap().clone();
                if all[start..].iter().any(|event| {
                    event.tool == PointerTool::Touch && event.action == PointerAction::Up
                }) {
                    eprintln!("one finger reached the task after {taps} taps");
                    return all.len();
                }
                running.bell.wait_until(&mut seen, Some(tap_deadline));
            }
            let all: Vec<PointerEvent> = running.android.pointers.lock().unwrap().clone();
            if Instant::now() < deadline {
                continue;
            }
            let landed = contacts().clone();
            let here = landed
                .iter()
                .filter(|window| **window == hwnd as isize)
                .count();
            let elsewhere: BTreeSet<isize> = landed
                .iter()
                .copied()
                .filter(|window| *window != hwnd as isize)
                .collect();
            let why = if here > 0 {
                format!(
                    "Windows gave {here} of them to the task window, so its input is lost \
                     between the window and Android"
                )
            } else if !elsewhere.is_empty() {
                let windows: Vec<String> = elsewhere
                    .iter()
                    .map(|window| describe_window(*window as HWND))
                    .collect();
                format!("Windows gave them to other task windows: {windows:?}")
            } else {
                "Windows gave none of them to a task window, so it holds touch back as a whole \
                 or another program's window takes it"
                    .to_string()
            };
            panic!(
                "not one of {taps} taps of one finger reached the task: {why}; the task window \
                 is {}, the window under the finger now is {}; the task was given: {all:?}",
                describe_window(hwnd),
                // SAFETY: a plain call that looks a window up by a point.
                describe_window(unsafe { WindowFromPoint(at) }),
            );
        }
    }

    /// What Windows 11's three- and four-finger touch gestures read, for a failure's
    /// message. While they are on, Windows keeps three or more fingers from every app and
    /// holds even one finger back until it lifts; the Installer test workflow turns them off.
    /// winuser.h does not name the action: it is the one Settings changes them with, which
    /// the workflow's script checks against the user's TouchGestureSetting.
    fn touch_gestures() -> String {
        const GET_TOUCH_GESTURES: u32 = 0x2030;
        let mut value = 0u32;
        // SAFETY: a get action that writes one 32-bit value into a local.
        let read = unsafe {
            SystemParametersInfoW(
                GET_TOUCH_GESTURES,
                0,
                (&mut value as *mut u32).cast::<c_void>(),
                0,
            )
        };
        if read == 0 {
            format!(
                "Windows does not say whether its three- and four-finger touch gestures are on \
                 ({})",
                std::io::Error::last_os_error()
            )
        } else if value == 0 {
            "Windows' three- and four-finger touch gestures are off".to_string()
        } else {
            format!(
                "Windows' three- and four-finger touch gestures are on ({value}), so Windows \
                 keeps three or more fingers from every app"
            )
        }
    }

    fn count(events: &[PointerEvent], action: PointerAction) -> usize {
        events.iter().filter(|event| event.action == action).count()
    }

    #[test]
    #[ignore = "moves the machine's real touch input; the Installer test workflow runs it"]
    fn fr5_real_fingers_on_a_task_window_reach_its_task_as_ten_touch_pointers_and_a_pinch() {
        let running = start(None);
        running.android.start();
        running
            .android
            .publish(TaskEvent::Updated(task(7, "Paint", 800, 600)));
        let open = windows_of(&running, 1);
        let (width, height) = client_size(open[0].hwnd);
        // Ten fingers in a row across the lower half, below the title bar, which spread
        // apart as a pinch does.
        let row = height * 3 / 4;
        let at = |index: i32, spread: i32| {
            let middle = width / 2;
            (middle + (index * 2 - 9) * (width / 40 + spread), row)
        };
        let wide: Vec<(i32, i32)> = (0..10).map(|index| at(index, 6)).collect();
        let (hwnd, origin) = window_on_top(&running, &wide);
        // Which window has the keyboard says, if fingers go missing, whether the task window
        // was the one in use when they landed.
        let gestures = touch_gestures();
        eprintln!(
            "ten fingers on {}; the foreground window is {}; {gestures}",
            describe_window(hwnd),
            describe_window(unsafe { GetForegroundWindow() })
        );
        let before = one_finger_reaches(&running, hwnd, on_screen(origin, at(0, 0)));

        let fingers = Device::new(PT_TOUCH, 10);
        let frame = |flags: u32, spread: i32| -> Vec<PointerTypeInfo> {
            (0..10)
                .map(|index| finger(index as u32, flags, on_screen(origin, at(index, spread))))
                .collect()
        };
        fingers.inject(&frame(DOWN, 0));
        for spread in 1..=6 {
            fingers.inject(&frame(MOVING, spread));
        }
        fingers.inject(&frame(LIFTED, 6));

        let events = given_after(
            &running,
            before,
            PointerTool::Touch,
            &format!("ten fingers to lift ({gestures})"),
            |events| count(events, PointerAction::Up) + count(events, PointerAction::Cancel) >= 10,
        );
        assert_eq!(count(&events, PointerAction::Cancel), 0, "{events:?}");
        let downs: Vec<&PointerEvent> = events
            .iter()
            .filter(|event| event.action == PointerAction::Down)
            .collect();
        assert_eq!(downs.len(), 10, "{events:?}");
        let mut ids: Vec<u32> = downs.iter().map(|event| event.pointer_id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(
            ids.len(),
            10,
            "each finger keeps its own pointer: {events:?}"
        );
        assert!(count(&events, PointerAction::Move) >= 10, "{events:?}");
        assert!(events.iter().all(|event| event.task_id == 7));
        // Each finger lands on the task pixel under it.
        for down in &downs {
            let nearest = (0..10)
                .map(|index| at(index, 0))
                .map(|(x, y)| (down.x - x as f32).abs() + (down.y - y as f32).abs())
                .fold(f32::MAX, f32::min);
            assert!(
                nearest <= 2.0,
                "a finger landed away from every contact: {down:?}"
            );
        }
        // A finger is touch from start to end: Windows made no mouse input from it.
        let mouse = running
            .android
            .pointers
            .lock()
            .unwrap()
            .iter()
            .filter(|event| {
                event.tool == PointerTool::Mouse
                    && matches!(event.action, PointerAction::Down | PointerAction::Up)
            })
            .count();
        assert_eq!(mouse, 0, "a finger reached the task as a mouse");
    }

    #[test]
    #[ignore = "moves the machine's real pen input; the Installer test workflow runs it"]
    fn fr5_a_real_pen_on_a_task_window_reaches_its_task_with_its_pressure_barrel_and_eraser() {
        let running = start(None);
        running.android.start();
        running
            .android
            .publish(TaskEvent::Updated(task(7, "Paint", 800, 600)));
        let open = windows_of(&running, 1);
        let (width, height) = client_size(open[0].hwnd);
        let point = (width / 2, height * 3 / 4);
        let (_, origin) = window_on_top(&running, &[point]);
        let at = on_screen(origin, point);

        // As a real pen's digitizer reports it: the pen comes into range and hovers for a few
        // frames before it touches, and its other end is the eraser, which the digitizer
        // reports as inverted while it hovers and as the eraser while it touches. Turning
        // the pen over takes it out of range in between.
        let stylus = Device::new(PT_PEN, 1);
        for step in (1..=3).rev() {
            stylus.inject(&[pen(
                HOVERING,
                PEN_FLAG_BARREL,
                0,
                on_screen(origin, (point.0 - 4 * step, point.1)),
            )]);
        }
        stylus.inject(&[pen(HOVERING, PEN_FLAG_BARREL, 0, at)]);
        stylus.inject(&[pen(DOWN, PEN_FLAG_BARREL, 512, at)]);
        stylus.inject(&[pen(
            MOVING,
            PEN_FLAG_BARREL,
            768,
            on_screen(origin, (point.0 + 20, point.1)),
        )]);
        stylus.inject(&[pen(
            PEN_LIFTED,
            PEN_FLAG_BARREL,
            0,
            on_screen(origin, (point.0 + 20, point.1)),
        )]);
        stylus.inject(&[pen(
            OUT_OF_RANGE,
            0,
            0,
            on_screen(origin, (point.0 + 20, point.1)),
        )]);
        for step in (1..=3).rev() {
            stylus.inject(&[pen(
                HOVERING,
                PEN_FLAG_INVERTED,
                0,
                on_screen(origin, (point.0 - 4 * step, point.1)),
            )]);
        }
        stylus.inject(&[pen(HOVERING, PEN_FLAG_INVERTED, 0, at)]);
        stylus.inject(&[pen(DOWN, PEN_FLAG_INVERTED | PEN_FLAG_ERASER, 512, at)]);
        stylus.inject(&[pen(PEN_LIFTED, PEN_FLAG_INVERTED, 0, at)]);
        stylus.inject(&[pen(OUT_OF_RANGE, 0, 0, at)]);

        let tip = given(&running, PointerTool::Pen, "the pen to lift", |events| {
            count(events, PointerAction::Up) >= 1
        });
        let down = tip
            .iter()
            .find(|event| event.action == PointerAction::Down)
            .copied()
            .unwrap_or_else(|| panic!("the pen never pressed: {tip:?}"));
        assert!((down.pressure - 0.5).abs() <= 0.05, "{down:?}");
        assert_ne!(down.buttons & buttons::STYLUS_PRIMARY, 0, "{down:?}");
        assert_eq!((down.tilt_x, down.tilt_y), (30.0, -20.0), "{down:?}");
        assert!((down.x - point.0 as f32).abs() <= 2.0, "{down:?}");
        assert!((down.y - point.1 as f32).abs() <= 2.0, "{down:?}");
        assert!(count(&tip, PointerAction::HoverMove) >= 1, "{tip:?}");
        let eraser = given(
            &running,
            PointerTool::Eraser,
            "the eraser to lift",
            |events| count(events, PointerAction::Up) >= 1,
        );
        assert_eq!(count(&eraser, PointerAction::Down), 1, "{eraser:?}");
        // The pen goes out of range at the end, and the task hears it go. While Windows
        // holds a pen in range it can ignore touch ("Ignore touch input when I'm using my
        // pen"), so a pen left in range would keep every finger after it from every window.
        let deadline = Instant::now() + WAIT;
        let mut seen = 0;
        loop {
            let all: Vec<PointerEvent> = running.android.pointers.lock().unwrap().clone();
            let pen_like =
                |event: &PointerEvent| matches!(event.tool, PointerTool::Pen | PointerTool::Eraser);
            let left = all
                .iter()
                .rposition(|event| {
                    event.tool == PointerTool::Eraser && event.action == PointerAction::Up
                })
                .is_some_and(|up| {
                    all[up + 1..]
                        .iter()
                        .any(|event| pen_like(event) && event.action == PointerAction::HoverExit)
                });
            if left {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the pen to leave range; the task was given: {all:?}"
            );
            running.bell.wait_until(&mut seen, Some(deadline));
        }
    }

    #[test]
    #[ignore = "moves the machine's real touch input; the Installer test workflow runs it"]
    fn fr5_a_real_finger_on_the_minimize_button_minimizes_the_task_window() {
        let running = start(None);
        running.android.start();
        running
            .android
            .publish(TaskEvent::Updated(task(7, "Paint", 800, 600)));
        let open = windows_of(&running, 1);
        let hwnd = open[0].hwnd as HWND;
        let (width, _) = client_size(open[0].hwnd);
        let mut origin = POINT { x: 0, y: 0 };
        unsafe { ClientToScreen(hwnd, &mut origin) };
        // The middle of the minimize button, wherever the title bar puts it: a finger is wider
        // than a pixel, so one at the button's edge is partly beside it.
        let on_button: Vec<(i32, i32)> = (0..width)
            .step_by(2)
            .flat_map(|x| (0..64).step_by(2).map(move |y| (x, y)))
            .filter(|&(x, y)| {
                let at = on_screen(origin, (x, y));
                let code = unsafe { SendMessageW(hwnd, WM_NCHITTEST, 0, lparam(at.x, at.y)) };
                code == HTMINBUTTON as isize
            })
            .collect();
        let middle = |along: fn(&(i32, i32)) -> i32| -> i32 {
            let first = on_button.iter().map(along).min();
            let last = on_button.iter().map(along).max();
            first
                .zip(last)
                .map(|(first, last)| (first + last) / 2)
                .expect("the title bar has a minimize button")
        };
        let button = (middle(|at| at.0), middle(|at| at.1));

        // Windows can keep a tap from every window, as `one_finger_reaches` says, and nothing
        // tells of one it kept. Such a tap is made again. One that reached the window is not:
        // it must minimize it.
        let presses = || -> Vec<(u32, WPARAM)> {
            TITLE_BAR_PRESSES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|(window, ..)| *window == hwnd as isize)
                .map(|&(_, message, wparam)| (message, wparam))
                .collect()
        };
        let in_content = || {
            CONTACTS_DOWN
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&(hwnd as isize))
        };
        let reached = || {
            in_content()
                || presses()
                    .iter()
                    .any(|(message, _)| matches!(*message, WM_NCPOINTERDOWN | WM_NCLBUTTONDOWN))
        };
        TITLE_BAR_PRESSES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        CONTACTS_DOWN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let minimized = || unsafe { IsIconic(hwnd) } != 0;
        let deadline = Instant::now() + WAIT;
        let mut taps = 0u32;
        'taps: loop {
            let (_, origin) = window_on_top(&running, &[button]);
            let at = on_screen(origin, button);
            let fingers = Device::new(PT_TOUCH, 1);
            fingers.inject(&[finger(0, DOWN, at)]);
            fingers.inject(&[finger(0, LIFTED, at)]);
            taps += 1;
            let tap_deadline = (Instant::now() + Duration::from_secs(2)).min(deadline);
            let mut seen = 0;
            loop {
                if minimized() {
                    break 'taps;
                }
                let until = if reached() { deadline } else { tap_deadline };
                if Instant::now() >= until {
                    break;
                }
                running.bell.wait_until(&mut seen, Some(until));
            }
            assert!(
                !reached(),
                "tap {taps} reached the task window {} and did not minimize it; in its content: \
                 {}; the title bar messages (message, wparam) it took: {:x?}",
                describe_window(hwnd),
                in_content(),
                presses()
            );
            assert!(
                Instant::now() < deadline,
                "not one of {taps} taps on the minimize button reached the task window {}; the \
                 window under the finger is {}, the foreground window is {}; {}",
                describe_window(hwnd),
                // SAFETY: plain calls that look windows up.
                describe_window(unsafe { WindowFromPoint(at) }),
                describe_window(unsafe { GetForegroundWindow() }),
                touch_gestures()
            );
        }
        eprintln!("the window was minimized after {taps} taps");
        assert!(
            running
                .android
                .pointers
                .lock()
                .unwrap()
                .iter()
                .all(|event| event.action != PointerAction::Down),
            "a tap on the title bar reached the task"
        );
    }

    /// Windows' touch gesture setting, put back to what it was when dropped.
    struct GesturesAsFound(u32);

    impl Drop for GesturesAsFound {
        fn drop(&mut self) {
            if let Err(why) = SystemGestures::default().write(self.0) {
                eprintln!(
                    "the touch gestures could not be put back to {}: {why}",
                    self.0
                );
            }
        }
    }

    /// Waits until the touch gesture setting reads as `wanted` says, reading it again each
    /// time Windows says a system setting changed: the window manager writes it with
    /// `SPIF_SENDCHANGE`, which broadcasts `WM_SETTINGCHANGE`.
    fn wait_for_gestures(what: &str, wanted: impl Fn(u32) -> bool) -> u32 {
        // Heard from before the first read, so no change after it is missed.
        let desktop = DesktopEvents::start();
        let deadline = Instant::now() + WAIT;
        loop {
            // This thread's own window gets its messages.
            pump_messages();
            let now = SystemGestures::default()
                .read()
                .expect("reading the touch gestures (SystemParametersInfo 0x2030)");
            if wanted(now) {
                return now;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: SystemParametersInfo 0x2030 reads {now}; the \
                 foreground window is {}",
                describe_window(unsafe { GetForegroundWindow() })
            );
            desktop.wait(deadline);
        }
    }

    fn pump_messages() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
        };
        // SAFETY: reads and dispatches this thread's own messages.
        unsafe {
            let mut message: MSG = std::mem::zeroed();
            while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    /// Waits until `file` is gone, looking again each time Windows says a file in its folder
    /// was made, renamed or deleted (`FindFirstChangeNotificationW`), for at most `limit`.
    fn wait_for_file_gone(file: &std::path::Path, limit: Duration) {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
            FILE_NOTIFY_CHANGE_FILE_NAME,
        };
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let folder: Vec<u16> = file
            .parent()
            .expect("the file is in a folder")
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        // SAFETY: a change notification on the folder, closed below; the name outlives the
        // call.
        let changes = unsafe {
            FindFirstChangeNotificationW(folder.as_ptr(), 0, FILE_NOTIFY_CHANGE_FILE_NAME)
        };
        assert!(
            changes != INVALID_HANDLE_VALUE,
            "the changes in {} cannot be followed: {}",
            file.display(),
            std::io::Error::last_os_error()
        );
        let deadline = Instant::now() + limit;
        // The notification is in place before the first look, so no change after it is missed.
        let gone = loop {
            if !file.exists() {
                break true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break false;
            }
            // SAFETY: waits on the notification this function owns, and arms it again.
            unsafe {
                WaitForSingleObject(
                    changes,
                    left.as_millis().min(u128::from(u32::MAX - 1)) as u32,
                );
                FindNextChangeNotification(changes);
            }
        };
        // SAFETY: closes the notification once.
        unsafe { FindCloseChangeNotification(changes) };
        assert!(
            gone,
            "nothing is kept once the value is back, yet {} still exists",
            file.display()
        );
    }

    /// A plain window of this test, the other program a user switches to.
    fn other_window() -> HWND {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let title: Vec<u16> = "Another program\0".encode_utf16().collect();
        // SAFETY: a window of a system class, owned by this thread, with null-terminated
        // names that outlive the call.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                40,
                40,
                400,
                300,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "{}", std::io::Error::last_os_error());
        hwnd
    }

    #[test]
    #[ignore = "changes the machine's real touch gestures; the Installer test workflow runs it"]
    fn fr5_real_touch_gestures_are_off_only_while_a_task_window_is_in_front() {
        use dsa_host_core::host_api::HostApiClient;
        use dsa_host_core::settings::Settings;
        use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let found = SystemGestures::default()
            .read()
            .expect("reading the touch gestures (SystemParametersInfo 0x2030)");
        let _put_back = GesturesAsFound(found);
        // On, as Windows 11 has them unless the user turned them off.
        SystemGestures::default()
            .write(1)
            .expect("turning the touch gestures on (SystemParametersInfo 0x2031)");
        let original = 1;
        eprintln!("touch gestures: Windows read {found}; turned on ({original}) for the test");

        let record = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "touch-gestures-original-{}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&record);
        let running = start_with(None, Some(TouchGestureSetup::system(record.clone())));
        // The setting, turned on through the local API as the settings app does.
        let mut client =
            HostApiClient::connect(&mut AsUser(running._api.clone()), "test settings", WAIT)
                .expect("connecting to the service");
        let on = client
            .set_settings(&Settings {
                touch_gestures_off: true,
                ..Settings::default()
            })
            .expect("turning the setting on");
        assert!(on.settings.touch_gestures_off);

        running.android.start();
        running
            .android
            .publish(TaskEvent::Updated(task(7, "Paint", 800, 600)));
        let open = windows_of(&running, 1);
        let (width, height) = client_size(open[0].hwnd);
        // The task window really is the foreground window before anything is asserted: on
        // the runners the shell's search pane can keep the foreground.
        let (task_window, _) = window_in_front(&running, &[(width / 2, height * 3 / 4)]);
        wait_for_gestures(
            "the gestures to go off with the task window in front",
            |now| now == 0,
        );
        assert_eq!(
            std::fs::read_to_string(&record).ok().as_deref(),
            Some("1"),
            "the user's value is kept while they are off"
        );
        eprintln!(
            "touch gestures: off with {} in front",
            describe_window(task_window)
        );

        let desktop = DesktopEvents::start();
        let other = other_window();
        let deadline = Instant::now() + WAIT;
        let mut next_try = Instant::now();
        let mut tries = 0u32;
        while unsafe { GetForegroundWindow() } != other {
            assert!(
                Instant::now() < deadline,
                "timed out bringing another window to the front; the foreground window is {}",
                describe_window(unsafe { GetForegroundWindow() })
            );
            if Instant::now() >= next_try {
                next_try = Instant::now() + TRY_ANSWER;
                let foreground = unsafe { GetForegroundWindow() };
                if foreground.is_null() || foreground == task_window {
                    // An Alt tap lets this process move the foreground.
                    unsafe {
                        keybd_event(VK_MENU as u8, 0, 0, 0);
                        keybd_event(VK_MENU as u8, 0, KEYEVENTF_KEYUP, 0);
                        SetForegroundWindow(other);
                    }
                } else {
                    // The shell's search pane or Start menu took it, as it does on the ARM64
                    // runner, and keeps it from any window. A task window that keeps the
                    // foreground is left alone above, so that still fails.
                    tries += 1;
                    bring_to_front(other, Some(foreground), tries);
                }
            }
            // Looked at again when the foreground changes, or when the next try is due.
            desktop.wait(next_try.min(deadline));
        }
        drop(desktop);
        let back = wait_for_gestures(
            "the user's value to be back with another window in front",
            |now| now == original,
        );
        eprintln!("touch gestures: back to {back} with another window in front");
        // The window manager puts the value back first and removes the record after it, so
        // a crash in between leaves a record that the next start puts back again. The
        // record may still be there for a moment after the value reads back: it is looked at
        // again each time Windows says a file in its folder was made, renamed or deleted.
        wait_for_file_gone(&record, WAIT);

        // In front again, then the window manager stops: the value is back.
        unsafe { DestroyWindow(other) };
        window_in_front(&running, &[(width / 2, height * 3 / 4)]);
        wait_for_gestures("the gestures to go off again", |now| now == 0);
        drop(client);
        drop(running);
        wait_for_gestures(
            "the user's value to be back once the window manager stopped",
            |now| now == original,
        );
    }
}
