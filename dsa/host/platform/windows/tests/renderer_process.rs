//! The graphics renderer runs in a process of its own, and the window manager outlives it.
//!
//! The renderer here is this test program itself, started again as `dsa-gfx` (the window
//! manager's pipe goes in its environment), so the test runs the same renderer code the
//! installed `dsa-gfx.exe` does. The test plays the window manager (the renderer client and
//! its supervisor, a window that holds a shared texture) and the guest (a command stream over
//! a Hyper-V loopback socket that posts a frame to a display), kills the renderer, and checks
//! that the window manager goes on, the window keeps its texture and last frame, the renderer
//! comes back, the guest registers its process again and makes its gralloc buffer's
//! ColorBuffer again under the same handle and size, and its next frame reaches the window.
//!
//! The frame tests need gfxstream linked into this test program (the `gfxstream` feature, with
//! `DSA_GFX_BACKEND_DIR` naming the renderer's static library), and are skipped without it.
//! The restart test runs everywhere, with no renderer started.

#![cfg(windows)]

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::adb_bridge::BridgeStream;
use dsa_host_core::renderer::{spawn_supervisor, RendererHandler, ADDRESS_VARIABLE};
use dsa_host_windows::compositor::adapter::{DisplayPresenter, DisplaySink};
use dsa_host_windows::compositor::log::CompositorLogger;
use dsa_host_windows::compositor::present::{Gpu, SharedTexture};
use dsa_host_windows::guid::Guid;
use dsa_host_windows::hvsocket::connect_stream;
use dsa_host_windows::render_gpu::GpuRequest;
use dsa_host_windows::renderer::client::{ProgramLauncher, RendererClient, RendererProcess};
use dsa_host_windows::vm_listener::VmIdSlot;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

const WAIT: Duration = Duration::from_secs(60);
/// The display the test's guest posts its frames to.
const DISPLAY: u32 = 7;

/// What tells the renderer this program is started as whether to start gfxstream.
const WITH_RENDERER: &str = "DSA_TEST_WITH_RENDERER";

/// When this program is started as the renderer (by the tests below), it is the renderer;
/// otherwise this does nothing.
#[test]
fn nfr5_renderer_child_process() {
    if std::env::var_os(ADDRESS_VARIABLE).is_some() {
        let with_renderer = std::env::var_os(WITH_RENDERER).is_some_and(|value| value == "1");
        dsa_host_windows::renderer::process::run(&[], linked().filter(|_| with_renderer));
    }
}

/// gfxstream, linked into this test program.
#[cfg(feature = "gfxstream")]
fn linked() -> Option<&'static dsa_gfx_sys::EntryPoints> {
    Some(dsa_gfx_sys::linked!())
}

/// gfxstream is not linked into this test program.
#[cfg(not(feature = "gfxstream"))]
fn linked() -> Option<&'static dsa_gfx_sys::EntryPoints> {
    None
}

/// Reads exactly `buf.len()` bytes from `stream`, giving up after `WAIT`.
///
/// A renderer that takes a stream and never answers would otherwise block the read, and the
/// test with it, until the job's own limit. After `WAIT` the connection is shut down from a
/// second handle, so the read returns and the test fails naming `what`.
fn read_within(stream: &mut Box<dyn BridgeStream>, buf: &mut [u8], what: &str) {
    let other = stream
        .try_clone_stream()
        .expect("a second handle on the stream");
    let (done, finished) = mpsc::channel::<()>();
    let timer = thread::spawn(move || {
        if finished.recv_timeout(WAIT) == Err(mpsc::RecvTimeoutError::Timeout) {
            other.shutdown_stream();
            true
        } else {
            false
        }
    });
    let read = stream.read_exact(buf);
    let _ = done.send(());
    if timer.join().unwrap() {
        panic!(
            "{what}: no answer within {} s\nwindow manager log (with the renderer's notes):\n{}",
            WAIT.as_secs(),
            window_manager_log()
        );
    }
    read.unwrap_or_else(|error| panic!("{what}: {error}"));
}

/// Ends this test program, naming the step it was on and printing the window manager's log,
/// when the test is not done in `limit`. A step that blocks with no limit of its own (a
/// Direct3D call, a join on a thread that does not end) then costs minutes, not the job.
fn watchdog(limit: Duration, stage: Arc<Mutex<&'static str>>, log: PathBuf) -> mpsc::Sender<()> {
    let (done, finished) = mpsc::channel::<()>();
    thread::spawn(move || {
        if finished.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
            let log = std::fs::read_to_string(&log).unwrap_or_default();
            eprintln!(
                "the test is not done after {} s; it was waiting for {}\nwindow manager log:\n{log}",
                limit.as_secs(),
                stage.lock().unwrap()
            );
            std::process::exit(101);
        }
    });
    done
}

/// Rung after the test's window is asked for a texture or shown a frame. Shared by the tests
/// of this file, which only makes a wait look once more than it needs to.
fn changed() -> &'static dsa_host_core::queue::Bell {
    static CHANGED: OnceLock<dsa_host_core::queue::Bell> = OnceLock::new();
    CHANGED.get_or_init(dsa_host_core::queue::Bell::new)
}

/// Waits until `done`, looking again each time [`changed`] rings, for at most `limit`.
fn wait_until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    // A ring counted after the look makes the wait return at once, so nothing is missed.
    let mut seen = 0;
    while !done() {
        if Instant::now() >= deadline {
            eprintln!("timed out waiting for {what}");
            return false;
        }
        changed().wait_until(&mut seen, Some(deadline));
    }
    true
}

/// The vsock ports test `slot`'s renderer takes the guest's streams on, apart from every
/// other test's and from a real VM's.
fn ports(slot: u32) -> (u32, u32) {
    let base = 0x4000_0000 | ((std::process::id() & 0xffff) << 8) | (slot << 1);
    (base, base + 1)
}

/// Starts this program as the renderer, with gfxstream started when `with_renderer` is set.
fn launcher(process: RendererProcess, with_renderer: bool) -> ProgramLauncher {
    let mut launcher = ProgramLauncher::new(std::env::current_exe().unwrap(), process);
    launcher.args = Some(vec![
        "nfr5_renderer_child_process".into(),
        "--exact".into(),
        "--nocapture".into(),
        "--test-threads=1".into(),
    ]);
    launcher.env.push((
        WITH_RENDERER.into(),
        if with_renderer { "1" } else { "0" }.into(),
    ));
    launcher
}

fn kill(pid: u32) {
    // SAFETY: opens a process of this test's own, ends it as Task Manager's End task does,
    // and closes the handle.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, pid);
        assert!(
            !process.is_null(),
            "the renderer's process {pid} can be opened"
        );
        assert_ne!(TerminateProcess(process, 1), 0, "the renderer is ended");
        CloseHandle(process);
    }
}

fn log_file(name: &str) -> (PathBuf, Arc<CompositorLogger>) {
    let path = std::env::temp_dir()
        .join(format!("dsa-renderer-{name}-{}", std::process::id()))
        .join("dsa-wm.log");
    let _ = std::fs::remove_file(&path);
    let _ = LOG.set(path.clone());
    let logger = Arc::new(CompositorLogger::open(&path).unwrap());
    (path, logger)
}

/// The log of the window manager this test program plays, once a test has opened it.
static LOG: OnceLock<PathBuf> = OnceLock::new();

/// What the window manager wrote so far, including what the renderer sent it. Printed when a
/// step gets no answer, so the reason is in the test's output.
fn window_manager_log() -> String {
    LOG.get()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_else(|| "(none)".into())
}

/// The window manager under test: the renderer client, its supervisor and the VM slot.
struct WindowManager {
    client: Arc<RendererClient>,
    stop: Arc<AtomicBool>,
    supervisor: Option<thread::JoinHandle<()>>,
}

impl WindowManager {
    fn start(slot: u32, with_renderer: bool, logger: Arc<CompositorLogger>) -> WindowManager {
        let process: RendererProcess = Arc::default();
        let client = RendererClient::new(
            GpuRequest::Ranking,
            ports(slot),
            Arc::clone(&process),
            Some(logger),
        );
        let stop = Arc::new(AtomicBool::new(false));
        let supervisor = spawn_supervisor(
            Box::new(launcher(process, with_renderer)),
            Arc::clone(&client) as Arc<dyn RendererHandler>,
            "dsa-wm test".into(),
            Arc::clone(&stop),
        )
        .unwrap();
        // The guest is this computer, over Hyper-V loopback.
        let vm = VmIdSlot::with(Some(Guid::LOOPBACK));
        client.follow_vm(vm);
        WindowManager {
            client,
            stop,
            supervisor: Some(supervisor),
        }
    }

    fn renderer(&self) -> u32 {
        self.client
            .renderer_process_id()
            .expect("a renderer is running")
    }
}

impl Drop for WindowManager {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
    }
}

#[test]
fn nfr5_the_window_manager_starts_a_killed_renderer_again_and_says_why() {
    let (path, logger) = log_file("restart");
    let wm = WindowManager::start(0, false, logger);
    assert!(wm.client.wait_started(WAIT), "the renderer starts");
    let first = wm.renderer();
    assert_ne!(
        first,
        std::process::id(),
        "the renderer is a process of its own"
    );
    // Its memory shows under its own process.
    let memory = wm.client.memory().expect("the renderer says what it holds");
    assert_eq!(memory.process_id, first);
    assert!(memory.held.working_set_kb.is_some());

    kill(first);
    assert!(
        wm.client.wait_for_starts(2, WAIT),
        "the renderer comes back"
    );
    let second = wm.renderer();
    assert_ne!(second, first);
    let log = std::fs::read_to_string(&path).unwrap();
    assert!(
        log.contains(&format!(
            "the graphics renderer (dsa-gfx, pid {first}) ended: it was ended from outside"
        )),
        "{log}"
    );
    assert!(
        log.contains("the windows stay and keep their last frame"),
        "{log}"
    );
    assert!(log.contains("is running again"), "{log}");
}

/// A task window: it holds one shared texture for the display, as an app window's frame
/// router does, and counts what it is asked for and shown.
struct Window {
    gpu: Arc<Gpu>,
    texture: Mutex<Option<SharedTexture>>,
    made: AtomicUsize,
    asked: AtomicUsize,
    shown: AtomicUsize,
}

impl Window {
    fn handle(&self) -> Option<isize> {
        self.texture
            .lock()
            .unwrap()
            .as_ref()
            .map(SharedTexture::handle)
    }
}

impl DisplaySink for Window {
    fn target(&self, display_id: u32, width: u32, height: u32) -> Option<isize> {
        if display_id != DISPLAY {
            return None;
        }
        self.asked.fetch_add(1, Ordering::SeqCst);
        changed().ring();
        let mut texture = self.texture.lock().unwrap();
        if texture.as_ref().map(SharedTexture::size) != Some((width, height)) {
            *texture = Some(self.gpu.shared_texture(width, height).ok()?);
            self.made.fetch_add(1, Ordering::SeqCst);
        }
        texture.as_ref().map(SharedTexture::handle)
    }

    fn frame(&self, display_id: u32, _content: (u32, u32)) {
        if display_id == DISPLAY {
            self.shown.fetch_add(1, Ordering::SeqCst);
            changed().ring();
        }
    }
}

/// One guest process over Hyper-V loopback, as the guest's graphics driver is after it has
/// registered with a renderer: its process pipe (kept open, as the process lives) and a command
/// stream that carries its unique ID, speaking renderControl.
///
/// The process draws into a gralloc buffer, whose ColorBuffer every guest process reaches by
/// one handle derived from the buffer (the top bit set, apart from the handles the renderer
/// hands out). After a renderer restart the guest registers the process again, with a new
/// process pipe and ID, and makes the ColorBuffer again under the same handle and size before
/// it uses it: this is what [`Guest::post_frame`] does each time.
struct Guest {
    _pipe: Box<dyn BridgeStream>,
    stream: Box<dyn BridgeStream>,
}

impl Guest {
    const RC_GET_RENDERER_VERSION: u32 = 10000;
    const RC_OPEN_COLOR_BUFFER_2: u32 = 10025;
    const RC_SET_PUID: u32 = 10033;
    const RC_SET_DISPLAY_COLOR_BUFFER: u32 = 10040;
    const RC_SET_DISPLAY_POSE: u32 = 10044;
    const RC_CREATE_COLOR_BUFFER_WITH_HANDLE: u32 = 10048;
    const RC_CREATE_DISPLAY_BY_ID: u32 = 10062;
    const GL_RGBA: u32 = 0x1908;
    /// The gralloc buffer's ColorBuffer handle: buffer 7, with the shared handles' top bit.
    const BUFFER: u32 = 0x8000_0007;

    /// Opens a stream to `port`, trying again every 250 ms while the renderer is not
    /// listening, as the guest's driver does while the renderer restarts.
    fn open(port: u32) -> Box<dyn BridgeStream> {
        let deadline = Instant::now() + WAIT;
        loop {
            match connect_stream(
                Guid::LOOPBACK,
                Guid::vsock_service(port),
                Duration::from_secs(2),
            ) {
                Ok(stream) => return stream,
                Err(error) => {
                    assert!(
                        Instant::now() < deadline,
                        "the renderer takes no stream on port {port}: {error}"
                    );
                    thread::sleep(Duration::from_millis(250));
                }
            }
        }
    }

    /// Registers a guest process with the renderer on `ports` (the command stream's, the
    /// process pipe's) and opens its command stream.
    fn connect(ports: (u32, u32)) -> Guest {
        let mut pipe = Guest::open(ports.1);
        pipe.write_all(&100i32.to_le_bytes()).unwrap();
        let mut puid = [0u8; 8];
        read_within(
            &mut pipe,
            &mut puid,
            "the renderer gives the process its ID",
        );
        assert_ne!(u64::from_le_bytes(puid), 0);
        let mut stream = Guest::open(ports.0);
        // Every stream starts with the guest's client flags.
        stream.write_all(&0u32.to_le_bytes()).unwrap();
        let mut guest = Guest {
            _pipe: pipe,
            stream,
        };
        let id = u64::from_le_bytes(puid);
        guest.send(Self::RC_SET_PUID, &[id as u32, (id >> 32) as u32]);
        guest
    }

    fn send(&mut self, opcode: u32, args: &[u32]) {
        let mut packet = Vec::with_capacity(8 + 4 * args.len());
        packet.extend_from_slice(&opcode.to_le_bytes());
        packet.extend_from_slice(&((8 + 4 * args.len()) as u32).to_le_bytes());
        for arg in args {
            packet.extend_from_slice(&arg.to_le_bytes());
        }
        self.stream
            .write_all(&packet)
            .expect("the renderer takes the call");
    }

    fn call(&mut self, opcode: u32, args: &[u32]) -> u32 {
        self.send(opcode, args);
        let mut reply = [0u8; 4];
        read_within(
            &mut self.stream,
            &mut reply,
            &format!("the renderer answers call {opcode}"),
        );
        u32::from_le_bytes(reply)
    }

    /// Posts one finished frame to `DISPLAY` from the gralloc buffer, as the hwcomposer does
    /// for a task: the ColorBuffer is opened by its handle, made under that handle first when
    /// the renderer does not have it (a new renderer does not).
    fn post_frame(&mut self) {
        assert!(self.call(Self::RC_GET_RENDERER_VERSION, &[]) > 0);
        if self.call(Self::RC_OPEN_COLOR_BUFFER_2, &[Self::BUFFER]) != 0 {
            self.send(
                Self::RC_CREATE_COLOR_BUFFER_WITH_HANDLE,
                &[64, 64, Self::GL_RGBA, Self::BUFFER],
            );
            assert_eq!(
                self.call(Self::RC_OPEN_COLOR_BUFFER_2, &[Self::BUFFER]),
                0,
                "the renderer makes the ColorBuffer again under the guest's handle"
            );
        }
        self.call(Self::RC_CREATE_DISPLAY_BY_ID, &[DISPLAY]);
        self.call(Self::RC_SET_DISPLAY_POSE, &[DISPLAY, 0, 0, 64, 64]);
        self.call(Self::RC_SET_DISPLAY_COLOR_BUFFER, &[DISPLAY, Self::BUFFER]);
    }
}

/// Whether gfxstream is linked into this test program; says why the test is skipped when not.
fn renderer_linked() -> bool {
    let linked = linked().is_some();
    if !linked {
        eprintln!(
            "skipping: gfxstream is not linked into this test (build it with the gfxstream \
             feature and DSA_GFX_BACKEND_DIR)"
        );
    }
    linked
}

#[test]
fn nfr5_killing_the_renderer_keeps_the_window_and_its_frame_and_frames_resume() {
    if !renderer_linked() {
        return;
    }
    let (path, logger) = log_file("frames");
    let stage = Arc::new(Mutex::new("the renderer to start"));
    let at = |what: &'static str| *stage.lock().unwrap() = what;
    let _watchdog = watchdog(Duration::from_secs(300), Arc::clone(&stage), path.clone());
    let wm = WindowManager::start(1, true, logger);
    assert!(wm.client.wait_started(WAIT), "the renderer starts");
    at("a Direct3D device on the renderer's GPU");
    // The window's texture is made on the GPU the renderer runs on.
    let gpu = Gpu::new(wm.client.adapter_luid()).expect("a Direct3D device");
    let window = Arc::new(Window {
        gpu,
        texture: Mutex::new(None),
        made: AtomicUsize::new(0),
        asked: AtomicUsize::new(0),
        shown: AtomicUsize::new(0),
    });
    wm.client
        .present_displays(Some(Arc::clone(&window) as Arc<dyn DisplaySink>))
        .unwrap();

    // The guest draws a frame: the renderer asks the window manager for the window's
    // texture, and, where the GPU can open it, copies the frame into it.
    at("the first frame");
    let mut guest = Guest::connect(ports(1));
    guest.post_frame();
    assert!(
        wait_until("the frame's request", WAIT, || window
            .asked
            .load(Ordering::SeqCst)
            >= 1),
        "the renderer asks where the frame goes"
    );
    let on_gpu = wait_until("the frame", Duration::from_secs(10), || {
        window.shown.load(Ordering::SeqCst) >= 1
    });
    if !on_gpu {
        eprintln!(
            "this Vulkan driver cannot open the window's Direct3D texture; frames are checked \
             up to the renderer's request"
        );
    }
    let texture = window.handle().expect("the window has its texture");
    let shown = window.shown.load(Ordering::SeqCst);

    // The renderer dies. The window manager, which is this process, goes on; the window
    // keeps its texture with the last frame in it.
    at("the renderer to be killed and start again");
    let first = wm.renderer();
    kill(first);
    assert!(
        wm.client.wait_for_starts(2, WAIT),
        "the renderer comes back"
    );
    assert_eq!(
        window.handle(),
        Some(texture),
        "the window keeps its texture"
    );
    assert_eq!(window.made.load(Ordering::SeqCst), 1);
    assert_eq!(window.shown.load(Ordering::SeqCst), shown);
    drop(guest);

    // The guest's streams dropped with the old renderer. It registers the process again
    // (a new process pipe and ID), makes its gralloc buffer's ColorBuffer again under the same
    // handle and size, and its next frame reaches the same window.
    at("the frame after the restart");
    let asked = window.asked.load(Ordering::SeqCst);
    let mut guest = Guest::connect(ports(1));
    guest.post_frame();
    assert!(
        wait_until("the next frame's request", WAIT, || {
            window.asked.load(Ordering::SeqCst) > asked
        }),
        "frames resume after the restart"
    );
    if on_gpu {
        assert!(
            wait_until("the next frame", WAIT, || {
                window.shown.load(Ordering::SeqCst) > shown
            }),
            "the window draws again"
        );
    }
    // The same texture went over to the new renderer; the window made no other.
    assert_eq!(window.made.load(Ordering::SeqCst), 1);
    drop(guest);

    at("the window manager to stop");
    drop(wm);
    let log = std::fs::read_to_string(&path).unwrap();
    assert!(log.contains(&format!("pid {first}) ended")), "{log}");
}

/// One thread of a process: its ID, its name (empty when it has none) and the CPU cycles it
/// has run so far.
struct ThreadUse {
    id: u32,
    name: String,
    cycles: u64,
}

#[link(name = "kernel32")]
extern "system" {
    fn QueryThreadCycleTime(
        thread: windows_sys::Win32::Foundation::HANDLE,
        cycles: *mut u64,
    ) -> i32;
}

/// The threads of process `pid` now, as Windows lists them.
fn threads_of(pid: u32) -> Vec<ThreadUse> {
    use windows_sys::Win32::Foundation::{LocalFree, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{
        GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    let mut threads = Vec::new();
    // SAFETY: a snapshot of every thread, walked with an entry of the size it says, and
    // closed once; each thread handle is closed after its two reads, and the name Windows
    // allocates is freed with LocalFree, as GetThreadDescription asks.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        assert!(
            snapshot != INVALID_HANDLE_VALUE,
            "a snapshot of the threads"
        );
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, entry.th32ThreadID);
                if !handle.is_null() {
                    let mut cycles = 0u64;
                    QueryThreadCycleTime(handle, &mut cycles);
                    let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
                    let mut name = String::new();
                    if GetThreadDescription(handle, &mut text) >= 0 && !text.is_null() {
                        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
                        name = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
                        LocalFree(text.cast());
                    }
                    CloseHandle(handle);
                    threads.push(ThreadUse {
                        id: entry.th32ThreadID,
                        name,
                        cycles,
                    });
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    threads
}

/// The renderer's own threads: those it names (`dsa-gfx-*`), apart from the GPU driver's.
fn renderer_threads(pid: u32) -> Vec<ThreadUse> {
    threads_of(pid)
        .into_iter()
        .filter(|thread| thread.name.starts_with("dsa-gfx"))
        .collect()
}

#[test]
fn nfr3_the_renderer_keeps_a_fixed_set_of_threads_and_sleeps_while_the_guest_is_quiet() {
    if !renderer_linked() {
        return;
    }
    let (path, logger) = log_file("idle");
    let stage = Arc::new(Mutex::new("the renderer to start"));
    let at = |what: &'static str| *stage.lock().unwrap() = what;
    let _watchdog = watchdog(Duration::from_secs(300), Arc::clone(&stage), path.clone());
    let wm = WindowManager::start(2, true, logger);
    assert!(wm.client.wait_started(WAIT), "the renderer starts");
    let gpu = Gpu::new(wm.client.adapter_luid()).expect("a Direct3D device");
    let window = Arc::new(Window {
        gpu,
        texture: Mutex::new(None),
        made: AtomicUsize::new(0),
        asked: AtomicUsize::new(0),
        shown: AtomicUsize::new(0),
    });
    wm.client
        .present_displays(Some(Arc::clone(&window) as Arc<dyn DisplaySink>))
        .unwrap();
    let pid = wm.renderer();

    at("the first frame");
    let mut guest = Guest::connect(ports(2));
    guest.post_frame();
    assert!(
        wait_until("the frame's request", WAIT, || window
            .asked
            .load(Ordering::SeqCst)
            >= 1),
        "the renderer asks where the frame goes"
    );

    // Every thread the renderer runs for this guest exists once its first frame went: more
    // frames start none, and none comes and goes between them.
    at("forty more frames");
    let before: Vec<u32> = threads_of(pid).iter().map(|thread| thread.id).collect();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..40 {
        guest.post_frame();
        seen.extend(threads_of(pid).iter().map(|thread| thread.id));
    }
    let started: Vec<u32> = seen
        .iter()
        .copied()
        .filter(|id| !before.contains(id))
        .collect();
    assert!(
        started.is_empty(),
        "the renderer started threads {started:?} while it drew frames; it had {before:?}"
    );

    // The guest goes quiet, as a dozing Android with unchanged widgets is. Once the trim has
    // given back what the frames left (the staging buffer goes after five seconds unused), no
    // thread of the renderer's runs: each waits for an event.
    at("the renderer to go quiet");
    thread::sleep(Duration::from_secs(8));
    let first = renderer_threads(pid);
    assert!(
        first.iter().any(|thread| thread.name == "dsa-gfx-trim"),
        "the renderer names its threads: {:?}",
        first.iter().map(|thread| &thread.name).collect::<Vec<_>>()
    );
    thread::sleep(Duration::from_secs(3));
    let last = renderer_threads(pid);
    let ran: Vec<(String, u64)> = last
        .iter()
        .filter_map(|thread| {
            let before = first.iter().find(|other| other.id == thread.id)?;
            let cycles = thread.cycles.saturating_sub(before.cycles);
            (cycles > 0).then(|| (thread.name.clone(), cycles))
        })
        .collect();
    let total: u64 = ran.iter().map(|(_, cycles)| cycles).sum();
    // A thread that looked every 10 ms ran some 300 times in these three seconds, far above
    // this; a few stray cycles of a thread woken once are below it.
    assert!(
        total < 500_000,
        "the renderer's threads ran {total} cycles in three quiet seconds: {ran:?}"
    );
    drop(guest);

    at("the window manager to stop");
    drop(wm);
}
