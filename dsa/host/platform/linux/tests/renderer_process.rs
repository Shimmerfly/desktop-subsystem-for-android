//! The graphics renderer runs in a process of its own (`dsa-gfx`), and the compositor
//! outlives it.
//!
//! The renderer here is this test program itself, started again as `dsa-gfx` with its end of
//! the socket pair at descriptor 3, so the test runs the same renderer code the installed
//! `dsa-gfx` does. The test plays the compositor (the renderer client, its supervisor and the
//! frames the windows draw from) and the guest (a process pipe and a command stream on the
//! Unix sockets a virtual machine monitor proxies vsock to), kills the renderer, and checks
//! that the compositor goes on, the window keeps its last frame, the renderer comes back, the
//! guest registers its process again and makes its gralloc buffer's ColorBuffer again under
//! the same handle and size, and its next frame reaches the window.
//!
//! The frame tests need gfxstream linked into this test program (the `gfxstream` feature, with
//! `DSA_GFX_BACKEND_DIR` naming the renderer's static library), and are skipped without it.
//! The restart test runs everywhere, with no renderer started.

#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use dsa_gfx_sys::EntryPoints;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::queue::Bell;
use dsa_host_core::renderer::{
    spawn_supervisor, DeviceWatch, RendererHandler, RendererLink, ADDRESS_VARIABLE,
};
use dsa_host_linux::compositor::frames::{LatestFrames, Shown};
use dsa_host_linux::compositor::gfxstream::{
    serve_port, FrameSink, GpuImages, Listen, Renderer, COMMAND_PORT, PROCESS_PIPE_PORT,
};
use dsa_host_linux::compositor::wayland::Wake;
use dsa_host_linux::renderer::client::RendererClient;
use dsa_host_unix::renderer_launch::{CurrentFds, UnixLauncher};
use dsa_protocol::renderer::types::envelope::Body;

const WAIT: Duration = Duration::from_secs(60);
const DISPLAY: u32 = 7;

/// What tells the renderer this program is started as whether to start gfxstream.
const WITH_RENDERER: &str = "DSA_TEST_WITH_RENDERER";

/// When this program is started as the renderer (by the tests below), it is the renderer;
/// otherwise this does nothing.
#[test]
fn nfr5_renderer_child_process() {
    if std::env::var_os(ADDRESS_VARIABLE).is_some() {
        let with_renderer = std::env::var_os(WITH_RENDERER).is_some_and(|value| value == "1");
        dsa_host_linux::renderer::process::run(&[], linked().filter(|_| with_renderer));
    }
}

/// gfxstream, linked into this test program.
#[cfg(feature = "gfxstream")]
fn linked() -> Option<&'static EntryPoints> {
    Some(dsa_gfx_sys::linked!())
}

/// gfxstream is not linked into this test program.
#[cfg(not(feature = "gfxstream"))]
fn linked() -> Option<&'static EntryPoints> {
    None
}

/// gfxstream, or `None` with the reason the test is skipped.
fn linked_or_skip() -> Option<&'static EntryPoints> {
    let linked = linked();
    if linked.is_none() {
        eprintln!(
            "skipping: gfxstream is not linked into this test (build it with the gfxstream \
             feature and DSA_GFX_BACKEND_DIR)"
        );
    }
    linked
}

/// The compositor's main loop as the test stands in for it: each wake, for a frame the
/// renderer delivered, rings the test's bell.
struct Wakes(Bell);

impl Wake for Wakes {
    fn wake(&self) {
        self.0.ring();
    }
}

/// Waits up to `limit` for `done`, looking again each time `bell` rings.
fn wait_on(bell: &Bell, limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    let mut seen = 0;
    while !done() {
        // The bell's wait returns at the deadline too, so the deadline is looked at here.
        if Instant::now() >= deadline {
            return false;
        }
        bell.wait_until(&mut seen, Some(deadline));
    }
    true
}

/// The compositor under test.
struct Compositor {
    client: Arc<RendererClient>,
    frames: Arc<Mutex<LatestFrames>>,
    images: GpuImages,
    log: Arc<Mutex<Vec<String>>>,
    /// Rung at each renderer start and each frame delivered.
    changed: Bell,
    stop: Arc<AtomicBool>,
    supervisor: Option<thread::JoinHandle<()>>,
    sockets: PathBuf,
}

impl Compositor {
    fn start(name: &str, with_renderer: bool) -> Compositor {
        let sockets = std::env::temp_dir().join(format!("dsa-gfx-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sockets);
        std::fs::create_dir_all(&sockets).unwrap();
        let frames = Arc::new(Mutex::new(LatestFrames::new()));
        let images: GpuImages = Arc::default();
        let changed = Bell::new();
        let sink = FrameSink {
            frames: Arc::clone(&frames),
            waker: Arc::new(Wakes(changed.clone())),
            images: Some(Arc::clone(&images)),
        };
        let log = Arc::new(Mutex::new(Vec::new()));
        let lines = Arc::clone(&log);
        let fds: CurrentFds = Arc::default();
        let client = RendererClient::new(
            sink,
            Arc::clone(&fds),
            String::new(),
            Box::new(move |line: &str| lines.lock().unwrap().push(line.to_string())),
        );
        client.ring_on_start(&changed);
        let mut launcher = UnixLauncher::new(std::env::current_exe().unwrap(), fds);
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
        launcher.env.push((
            "DSA_GRAPHICS_SOCKET_DIR".into(),
            sockets.display().to_string(),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let supervisor = spawn_supervisor(
            Box::new(launcher),
            Arc::clone(&client) as Arc<dyn RendererHandler>,
            "dsa-compositor test".into(),
            Arc::clone(&stop),
        )
        .unwrap();
        Compositor {
            client,
            frames,
            images,
            log,
            changed,
            stop,
            supervisor: Some(supervisor),
            sockets,
        }
    }

    fn renderer(&self) -> u32 {
        self.client.renderer_process_id().expect("a renderer runs")
    }

    fn log(&self) -> String {
        self.log.lock().unwrap().join("\n")
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
        let _ = std::fs::remove_dir_all(&self.sockets);
    }
}

fn kill(pid: u32) {
    // SAFETY: ends a process this test started.
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
}

#[test]
fn nfr5_the_compositor_starts_a_killed_renderer_again_and_says_why() {
    let compositor = Compositor::start("restart", false);
    assert!(wait_on(&compositor.changed, WAIT, || compositor
        .client
        .starts()
        == 1));
    let first = compositor.renderer();
    assert_ne!(
        first,
        std::process::id(),
        "the renderer is a process of its own"
    );
    let memory = compositor
        .client
        .memory()
        .expect("the renderer says what it holds");
    assert_eq!(memory.process_id, first);

    kill(first);
    assert!(
        wait_on(&compositor.changed, WAIT, || compositor.client.starts()
            == 2),
        "the renderer comes back: {}",
        compositor.log()
    );
    assert_ne!(compositor.renderer(), first);
    let log = compositor.log();
    assert!(
        log.contains(&format!(
            "the graphics renderer (dsa-gfx, pid {first}) ended: it was killed (SIGKILL)"
        )),
        "{log}"
    );
    assert!(log.contains("is running again"), "{log}");
}

/// One guest process on the renderer's Unix sockets: its process pipe and a command stream,
/// as in the Windows test.
struct Guest {
    _pipe: UnixStream,
    stream: UnixStream,
}

impl Guest {
    const RC_GET_RENDERER_VERSION: u32 = 10000;
    const RC_CREATE_COLOR_BUFFER: u32 = 10012;
    const RC_OPEN_COLOR_BUFFER_2: u32 = 10025;
    const RC_SET_PUID: u32 = 10033;
    const RC_SET_DISPLAY_COLOR_BUFFER: u32 = 10040;
    const RC_SET_DISPLAY_POSE: u32 = 10044;
    const RC_CREATE_COLOR_BUFFER_WITH_HANDLE: u32 = 10048;
    const RC_CREATE_DISPLAY_BY_ID: u32 = 10062;
    const GL_RGBA: u32 = 0x1908;
    const BUFFER: u32 = 0x8000_0007;

    fn open(socket: &Path) -> UnixStream {
        use dsa_host_core::follower::ServiceStarts;
        let deadline = Instant::now() + WAIT;
        let mut made = dsa_host_unix::socket_starts::SocketStarts::new(socket.to_path_buf());
        let stop = dsa_transport::Stop::new();
        loop {
            // Armed before the try, so a socket made during it is not missed.
            made.arm();
            match UnixStream::connect(socket) {
                Ok(stream) => return stream,
                Err(error) => {
                    assert!(
                        Instant::now() < deadline,
                        "the renderer takes no stream on {}: {error}",
                        socket.display()
                    );
                    // The renderer removes the socket a killed one left and binds and listens
                    // in one call, so a socket that takes no stream is made anew when the
                    // renderer starts, and the kernel says when.
                    made.wait_until(&stop, deadline);
                }
            }
        }
    }

    fn connect(sockets: &Path) -> Guest {
        let mut pipe = Guest::open(&sockets.join("gfx-5567.sock"));
        pipe.write_all(&100i32.to_le_bytes()).unwrap();
        let mut puid = [0u8; 8];
        pipe.read_exact(&mut puid).expect("the process gets its ID");
        let mut stream = Guest::open(&sockets.join("gfx-5566.sock"));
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
        self.stream
            .read_exact(&mut reply)
            .expect("the renderer answers");
        u32::from_le_bytes(reply)
    }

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

/// The window of `DISPLAY`: what it would draw next, taken as the compositor's main loop
/// takes it.
fn take_frame(compositor: &Compositor, last: &mut Option<Shown>) -> bool {
    let mut frames = compositor.frames.lock().unwrap().take();
    match frames.remove(&DISPLAY) {
        Some(frame) => {
            *last = Some(frame);
            true
        }
        None => false,
    }
}

#[test]
fn nfr5_killing_the_renderer_keeps_the_window_and_its_frame_and_frames_resume() {
    if linked_or_skip().is_none() {
        return;
    }
    let compositor = Compositor::start("frames", true);
    assert!(wait_on(&compositor.changed, WAIT, || compositor
        .client
        .starts()
        == 1));

    let mut last = None;
    let mut guest = Guest::connect(&compositor.sockets);
    guest.post_frame();
    assert!(
        wait_on(&compositor.changed, WAIT, || take_frame(
            &compositor,
            &mut last
        )),
        "the guest's frame reaches the window: {}",
        compositor.log()
    );
    let images = compositor.images.lock().unwrap().len();
    let first_image_fd = compositor
        .images
        .lock()
        .unwrap()
        .first()
        .map(|(_, fd)| fd.as_raw_fd());

    let first = compositor.renderer();
    kill(first);
    assert!(
        wait_on(&compositor.changed, WAIT, || compositor.client.starts()
            == 2),
        "the renderer comes back: {}",
        compositor.log()
    );
    // The window keeps its last frame: the frame it holds, and the dmabufs its buffers were
    // made from, outlive the renderer that made them.
    assert!(last.is_some());
    if let Some(fd) = first_image_fd {
        // SAFETY: a descriptor the compositor's images hold.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::fstat(fd, &mut stat) }, 0, "the dmabuf stays");
    }
    drop(guest);

    // The guest registers its process again, makes its ColorBuffer again under the same
    // handle and size, and its next frame reaches the window.
    let mut guest = Guest::connect(&compositor.sockets);
    guest.post_frame();
    assert!(
        wait_on(&compositor.changed, WAIT, || take_frame(
            &compositor,
            &mut last
        )),
        "frames resume after the restart: {}",
        compositor.log()
    );
    if images > 0 {
        // On the GPU path the new renderer exports its own images for the display.
        assert!(compositor.images.lock().unwrap().len() > images);
    }
    let log = compositor.log();
    assert!(log.contains(&format!("pid {first}) ended")), "{log}");
}

/// How long a renderer in this process has to stop its streams and threads.
const SHUTDOWN: Duration = Duration::from_secs(10);

/// A renderer in this test process, shut down when it goes, also when the test fails: a
/// backend thread still running when the process ends uses what the libraries' teardown
/// frees, and the whole test program dies with SIGSEGV after its tests pass.
struct Here(Arc<Renderer>);

impl std::ops::Deref for Here {
    type Target = Renderer;
    fn deref(&self) -> &Renderer {
        &self.0
    }
}

impl Drop for Here {
    fn drop(&mut self) {
        if let Err(why) = self.0.shutdown(SHUTDOWN) {
            eprintln!("the renderer in this test did not stop: {why}");
        }
    }
}

/// The renderer in this process, on Unix sockets in `sockets`, its frames into `frames` and
/// `images` as the compositor takes them.
fn renderer_here(
    entry: &'static EntryPoints,
    sockets: &Path,
    frames: &Arc<Mutex<LatestFrames>>,
    images: &GpuImages,
    delivered: &Bell,
) -> Here {
    let sink = Arc::new(FrameSink {
        frames: Arc::clone(frames),
        waker: Arc::new(Wakes(delivered.clone())),
        images: Some(Arc::clone(images)),
    });
    let renderer = Arc::new(Renderer::start(entry, None, sink).expect("the renderer starts"));
    let listen = Listen::UnixDir(sockets.to_path_buf());
    let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|line: &str| eprintln!("{line}"));
    for port in [COMMAND_PORT, PROCESS_PIPE_PORT] {
        serve_port(
            Arc::clone(&renderer),
            listen.clone(),
            port,
            Arc::clone(&log),
        );
    }
    Here(renderer)
}

#[test]
fn nfr5_a_lost_device_reaches_the_compositor_at_once_guest_calls_fail_fast_and_frames_resume() {
    let Some(entry) = linked_or_skip() else {
        return;
    };
    let sockets = std::env::temp_dir().join(format!("dsa-gfx-lost-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&sockets);
    std::fs::create_dir_all(&sockets).unwrap();
    let frames = Arc::new(Mutex::new(LatestFrames::new()));
    let images: GpuImages = Arc::default();
    let delivered = Bell::new();
    let renderer = renderer_here(entry, &sockets, &frames, &images, &delivered);
    let taken = |last: &mut Option<Shown>| {
        let mut latest = frames.lock().unwrap().take();
        match latest.remove(&DISPLAY) {
            Some(frame) => {
                *last = Some(frame);
                true
            }
            None => false,
        }
    };
    let mut last = None;
    let mut guest = Guest::connect(&sockets);
    guest.post_frame();
    assert!(
        wait_on(&delivered, WAIT, || taken(&mut last)),
        "the first frame shows"
    );

    // What the renderer process does every 50 ms: nothing to tell before the loss.
    let mut watch = DeviceWatch::new();
    let counts = || (renderer.device_losses(), renderer.device_generation());
    let (losses, generation) = counts();
    assert_eq!(watch.look(losses, generation), None);
    let before = generation;

    // The renderer says each time it finds its device lost and once it has made it again,
    // after the new device is usable: the word that sees the new generation marks it usable.
    let device = Bell::new();
    let usable = Arc::new(AtomicBool::new(false));
    {
        let device = device.clone();
        let usable = Arc::clone(&usable);
        let weak = Arc::downgrade(&renderer.0);
        renderer.on_device_state(Box::new(move || {
            if weak
                .upgrade()
                .is_some_and(|renderer| renderer.device_generation() > before)
            {
                usable.store(true, Ordering::SeqCst);
            }
            device.ring();
        }));
    }

    // What a GPU reset does to every device on the GPU: their queue and fence calls fail.
    assert!(
        renderer.simulate_device_loss(),
        "the renderer can lose its devices"
    );
    // A call that needs the renderer's device is answered at once, not after the device is
    // made again (which waits for the GPU to come back from its reset).
    let asked = Instant::now();
    let made = guest.call(Guest::RC_CREATE_COLOR_BUFFER, &[64, 64, Guest::GL_RGBA]);
    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "a call during the remake is answered at once ({:?})",
        asked.elapsed()
    );
    // The compositor is told: the loss, then the new device. A frame posted meanwhile has the
    // renderer's own copy find the loss too. The counts are read at each word of the
    // renderer, as the renderer process reads them.
    let mut told = Vec::new();
    guest.call(
        Guest::RC_SET_DISPLAY_COLOR_BUFFER,
        &[DISPLAY, Guest::BUFFER],
    );
    let remade = wait_on(&device, WAIT, || {
        let (losses, generation) = counts();
        if let Some(state) = watch.look(losses, generation) {
            told.push(state);
        }
        usable.load(Ordering::SeqCst)
    });
    assert!(remade, "the renderer makes its device again");
    let (losses, generation) = counts();
    if let Some(state) = watch.look(losses, generation) {
        told.push(state);
    }
    assert!(!told.is_empty(), "the compositor hears of the loss");
    assert!(told.iter().all(|state| state.losses >= 1));
    let client = RendererClient::new(
        FrameSink {
            frames: Arc::new(Mutex::new(LatestFrames::new())),
            waker: Arc::new(Wakes(Bell::new())),
            images: None,
        },
        CurrentFds::default(),
        String::new(),
        Box::new(|_: &str| {}),
    );
    let seen = client.device_changes();
    for state in told {
        RendererHandler::message(
            &*client,
            Body::DeviceState(state),
            &RendererLink::detached(),
        );
    }
    assert_ne!(client.device_changes(), seen, "the change is a GPU reset");

    // A buffer asked for during the remake is made now if it was not then (the same stream
    // answers: the failed call did not end it), and the guest's next frame reaches the window
    // on the new device, which the renderer said is usable.
    if made == 0 {
        assert!(
            guest.call(Guest::RC_CREATE_COLOR_BUFFER, &[64, 64, Guest::GL_RGBA]) != 0,
            "a ColorBuffer is made on the new device"
        );
    }
    guest.post_frame();
    let resumed = wait_on(&delivered, WAIT, || taken(&mut last));
    assert!(resumed, "frames resume after the GPU reset");

    // The renderer stops before the process ends, with the guest still connected: its streams
    // end, and the backend is torn down, which joins its render threads, its presentation
    // thread and the thread that made the device again.
    assert_eq!(
        renderer.streams(),
        2,
        "the guest's pipe and stream are served"
    );
    renderer
        .shutdown(SHUTDOWN)
        .expect("the renderer stops its streams and threads");
    assert_eq!(
        renderer.streams(),
        0,
        "no stream is served after the shutdown"
    );
    assert!(renderer.is_torn_down(), "the backend is torn down");
    guest
        .stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut rest = Vec::new();
    let ended = guest.stream.read_to_end(&mut rest);
    assert!(
        !matches!(&ended, Err(error) if matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        )),
        "the guest's stream ends with the renderer: {ended:?}"
    );
    let _ = std::fs::remove_dir_all(&sockets);
}
