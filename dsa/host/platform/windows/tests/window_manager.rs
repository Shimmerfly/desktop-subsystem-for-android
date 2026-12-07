//! Acceptance tests for the user-session compositor.
#![cfg(windows)]

use dsa_host_core::ime::ImeEvent;
use dsa_host_core::input::PointerEvent;
use dsa_host_core::keys::KeyEvent;
use dsa_host_core::tasks::TaskRequestError;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::compositor::{FakeRenderer, GraphicsRenderer, GraphicsStreamKind};
use dsa_host_core::host_api::{HostApiService, PerUser, UserAndroid};
use dsa_host_core::queue::Bell;
use dsa_host_core::session::SessionState;
use dsa_host_windows::compositor::adapter::{DisplayPresenter, DisplaySink, GfxstreamAdapter};
use dsa_host_windows::compositor::log::CompositorLogger;
use dsa_host_windows::compositor::single_instance::SingleInstanceMutex;
use dsa_host_windows::compositor::{Compositor, CompositorConfig};
use dsa_host_windows::guid::Guid;
use dsa_host_windows::hvsocket::{HvSocketConnector, HvSocketListener};
use dsa_transport::local::{self, MemoryLocalConnector, Peer};
use dsa_transport::memory;
use dsa_transport::{Connection, Connector, Listener};

const WAIT: Duration = Duration::from_secs(5);

static NEXT_TEST_ID: AtomicU32 = AtomicU32::new(1);

fn unique_id() -> u32 {
    NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed)
}

/// Waits until `check` holds, looking again each time `bell` rings, for at most [`WAIT`].
/// Whether it held is for the test's own assertion to say.
fn wait_on(bell: &Bell, check: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    // A ring counted after the look makes the wait return at once, so nothing is missed.
    let mut seen = 0;
    while !check() && Instant::now() < deadline {
        bell.wait_until(&mut seen, Some(deadline));
    }
}

struct MockAndroid {
    state: std::sync::Mutex<SessionState>,
    vm_id: std::sync::Mutex<Option<String>>,
    /// Rung at each change, as a session rings the watches of its status.
    changed: dsa_host_core::queue::Bells,
}

impl MockAndroid {
    fn new(state: SessionState, vm_id: Option<String>) -> MockAndroid {
        MockAndroid {
            state: std::sync::Mutex::new(state),
            vm_id: std::sync::Mutex::new(vm_id),
            changed: dsa_host_core::queue::Bells::default(),
        }
    }

    fn set(&self, state: SessionState, vm_id: Option<String>) {
        *self.state.lock().unwrap() = state;
        *self.vm_id.lock().unwrap() = vm_id;
        self.changed.ring();
    }
}

impl UserAndroid for MockAndroid {
    fn state(&self) -> SessionState {
        *self.state.lock().unwrap()
    }
    fn last_reason(&self) -> Option<String> {
        None
    }
    fn start(&self) {
        *self.state.lock().unwrap() = SessionState::Active;
        self.changed.ring();
    }
    fn stop(&self) {
        *self.state.lock().unwrap() = SessionState::Stopped;
        *self.vm_id.lock().unwrap() = None;
        self.changed.ring();
    }
    fn vm_id(&self) -> Option<String> {
        self.vm_id.lock().unwrap().clone()
    }
    fn ring_on_status_change(&self, bell: &dsa_host_core::queue::Bell) {
        self.changed.add(bell.clone());
    }
    fn pointer(&self, _: &PointerEvent) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed("no input here".into()))
    }
    fn key(&self, _: &KeyEvent) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed("no input here".into()))
    }
    fn ime(&self, _: &ImeEvent) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed("no input here".into()))
    }
    fn captured(
        &self,
        _: &dsa_host_core::input::CaptureInput,
    ) -> Result<(), dsa_host_core::tasks::TaskRequestError> {
        Ok(())
    }
    fn share_clipboard(&self, _: bool) {}
    fn host_clipboard(&self, _: String) {}
    fn watch_clipboard(&self) -> Option<dsa_host_core::queue::Receiver<String>> {
        None
    }
}

#[test]
fn fr3_compositor_refuses_second_instance() {
    let mutex_name = format!(
        r"Local\Test_DSA_Compositor_{}_{}",
        std::process::id(),
        unique_id()
    );

    let first = SingleInstanceMutex::acquire(&mutex_name);
    assert!(first.is_ok(), "first instance acquisition should succeed");

    let second = SingleInstanceMutex::acquire(&mutex_name);
    assert!(
        second.is_err(),
        "second instance acquisition must be refused"
    );
    let err_msg = second.unwrap_err();
    assert!(
        err_msg.contains("another instance is already running"),
        "{err_msg}"
    );

    // Dropping first releases the mutex.
    drop(first);

    let third = SingleInstanceMutex::acquire(&mutex_name);
    assert!(
        third.is_ok(),
        "acquisition after drop of first instance must succeed"
    );
}

#[test]
fn fr3_compositor_accepts_graphics_stream_and_hands_to_renderer() {
    accepts_graphics_streams_while(SessionState::Active);
}

/// The guest renders its first frames (surfaceflinger, the boot animation) while it boots,
/// before the agent connects and the session becomes active.
#[test]
fn fr3_compositor_accepts_guest_graphics_while_the_vm_starts() {
    accepts_graphics_streams_while(SessionState::Starting);
}

fn accepts_graphics_streams_while(state: SessionState) {
    let vm_guid = Guid::new(0x12345678, 0xabcd, 0xef01, [1, 2, 3, 4, 5, 6, 7, 8]);
    let android = Arc::new(MockAndroid::new(state, Some(vm_guid.to_string())));

    // Local API service on in-memory transport.
    let (api_listener, api_connector) = local::pair();
    let android_for_service = Arc::clone(&android);
    let per_user = Arc::new(PerUser::new(move |_user: &str| {
        Ok(Arc::clone(&android_for_service) as Arc<dyn UserAndroid>)
    }));
    let service = Arc::new(HostApiService::new(per_user, "test"));
    let stop_service = dsa_transport::Stop::new();
    let s_flag = stop_service.clone();
    thread::spawn(move || service.serve(Box::new(api_listener), s_flag));

    // In-memory pairs for command stream and process pipe.
    let (cmd_listener, mut cmd_connector) = memory::pair();
    let (pipe_listener, mut pipe_connector) = memory::pair();

    let cmd_listener_holder = Arc::new(std::sync::Mutex::new(Some(cmd_listener)));
    let pipe_listener_holder = Arc::new(std::sync::Mutex::new(Some(pipe_listener)));

    let c_holder = Arc::clone(&cmd_listener_holder);
    let p_holder = Arc::clone(&pipe_listener_holder);

    let renderer = Arc::new(FakeRenderer::new());
    // Rung as the renderer serves each stream.
    let served = Bell::new();
    renderer.ring_when_served(&served);
    let config = CompositorConfig {
        ..Default::default()
    };

    let connector_factory: Box<dyn Fn() -> Box<dyn Connector> + Send> = Box::new(move || {
        let conn = api_connector.clone();
        struct AsPeer(MemoryLocalConnector);
        impl Connector for AsPeer {
            fn connect(
                &mut self,
                _timeout: Duration,
            ) -> Result<Box<dyn Connection>, dsa_transport::TransportError> {
                self.0.connect_as(Peer {
                    user: "test-user".into(),
                    administrator: false,
                })
            }
        }
        Box::new(AsPeer(conn))
    });

    let bind_command = Box::new(move |_guid| {
        let l = c_holder.lock().unwrap().take().expect("command listener");
        Ok(Box::new(l) as Box<dyn Listener>)
    });
    let bind_pipe = Box::new(move |_guid| {
        let l = p_holder.lock().unwrap().take().expect("pipe listener");
        Ok(Box::new(l) as Box<dyn Listener>)
    });

    let compositor = Compositor::with_custom_transport(
        config,
        Arc::clone(&renderer) as Arc<dyn GraphicsRenderer>,
        connector_factory,
        bind_command,
        bind_pipe,
    );

    let stop_compositor = dsa_transport::Stop::new();
    let comp_flag = stop_compositor.clone();
    let comp_thread = thread::spawn(move || compositor.run(comp_flag));

    // Connect to command stream.
    let mut cmd_client = cmd_connector.connect(WAIT).expect("connect command stream");
    cmd_client
        .send(b"test-command-payload")
        .expect("send on command stream");
    cmd_client.close();

    // Connect to process pipe.
    let mut pipe_client = pipe_connector.connect(WAIT).expect("connect process pipe");
    pipe_client
        .send(b"test-pipe-payload")
        .expect("send on process pipe");
    pipe_client.close();

    // The renderer says as it has served each stream, once it is counted and recorded.
    wait_on(&served, || renderer.recorded_streams().len() >= 2);

    assert_eq!(renderer.command_stream_count(), 1);
    assert_eq!(renderer.process_pipe_stream_count(), 1);
    let streams = renderer.recorded_streams();
    assert_eq!(streams.len(), 2);
    assert!(streams.contains(&GraphicsStreamKind::Command));
    assert!(streams.contains(&GraphicsStreamKind::ProcessPipe));

    stop_compositor.stop();
    stop_service.stop();
    let _ = comp_thread.join();
}

#[test]
fn fr3_compositor_reconnects_when_vm_restarts() {
    let vm1_guid = Guid::new(0x11111111, 0xaaaa, 0xbbbb, [1; 8]);
    let vm2_guid = Guid::new(0x22222222, 0xcccc, 0xdddd, [2; 8]);

    let android = Arc::new(MockAndroid::new(SessionState::Stopped, None));

    // Local API service.
    let (api_listener, api_connector) = local::pair();
    let android_for_service = Arc::clone(&android);
    let per_user = Arc::new(PerUser::new(move |_user: &str| {
        Ok(Arc::clone(&android_for_service) as Arc<dyn UserAndroid>)
    }));
    let service = Arc::new(HostApiService::new(per_user, "test"));
    let stop_service = dsa_transport::Stop::new();
    let s_flag = stop_service.clone();
    thread::spawn(move || service.serve(Box::new(api_listener), s_flag));

    // Listeners for VM1 and VM2.
    let (cmd1_listener, mut cmd1_connector) = memory::pair();
    let (pipe1_listener, _pipe1_connector) = memory::pair();

    let (cmd2_listener, mut cmd2_connector) = memory::pair();
    let (pipe2_listener, _pipe2_connector) = memory::pair();

    let cmd_listeners = Arc::new(std::sync::Mutex::new(vec![
        (vm1_guid, Box::new(cmd1_listener) as Box<dyn Listener>),
        (vm2_guid, Box::new(cmd2_listener) as Box<dyn Listener>),
    ]));
    let pipe_listeners = Arc::new(std::sync::Mutex::new(vec![
        (vm1_guid, Box::new(pipe1_listener) as Box<dyn Listener>),
        (vm2_guid, Box::new(pipe2_listener) as Box<dyn Listener>),
    ]));

    let c_list = Arc::clone(&cmd_listeners);
    let p_list = Arc::clone(&pipe_listeners);

    let renderer = Arc::new(FakeRenderer::new());
    let config = CompositorConfig {
        ..Default::default()
    };

    let connector_factory: Box<dyn Fn() -> Box<dyn Connector> + Send> = Box::new(move || {
        let conn = api_connector.clone();
        struct AsPeer(MemoryLocalConnector);
        impl Connector for AsPeer {
            fn connect(
                &mut self,
                _: Duration,
            ) -> Result<Box<dyn Connection>, dsa_transport::TransportError> {
                self.0.connect_as(Peer {
                    user: "test-user".into(),
                    administrator: false,
                })
            }
        }
        Box::new(AsPeer(conn))
    });

    let bind_command = Box::new(move |guid| {
        let mut list = c_list.lock().unwrap();
        if let Some(pos) = list.iter().position(|(g, _)| *g == guid) {
            Ok(list.remove(pos).1)
        } else {
            Err(dsa_transport::TransportError::Unsupported(
                "no listener for VM".into(),
            ))
        }
    });

    let bind_pipe = Box::new(move |guid| {
        let mut list = p_list.lock().unwrap();
        if let Some(pos) = list.iter().position(|(g, _)| *g == guid) {
            Ok(list.remove(pos).1)
        } else {
            Err(dsa_transport::TransportError::Unsupported(
                "no listener for VM".into(),
            ))
        }
    });

    let compositor = Compositor::with_custom_transport(
        config,
        Arc::clone(&renderer) as Arc<dyn GraphicsRenderer>,
        connector_factory,
        bind_command,
        bind_pipe,
    );
    // Rung as the window manager follows the VM's ID, and as the renderer serves a stream.
    let changed = Bell::new();
    let followed = compositor.vm_id_slot();
    {
        let changed = changed.clone();
        followed.watch(move || changed.ring());
    }
    renderer.ring_when_served(&changed);

    let stop_compositor = dsa_transport::Stop::new();
    let comp_flag = stop_compositor.clone();
    let comp_thread = thread::spawn(move || compositor.run(comp_flag));

    // Initially stopped: verify no streams yet.
    thread::sleep(Duration::from_millis(50));
    assert_eq!(renderer.command_stream_count(), 0);

    // Boot VM1: the window manager follows its ID.
    android.set(SessionState::Active, Some(vm1_guid.to_string()));
    wait_on(&changed, || followed.get() == Some(vm1_guid));

    let mut client1 = cmd1_connector
        .connect(WAIT)
        .expect("connect to VM1 command stream");
    client1.send(b"stream-vm-1").expect("send to VM1");
    client1.close();
    wait_on(&changed, || renderer.command_stream_count() >= 1);
    assert_eq!(renderer.command_stream_count(), 1);

    // Stop VM1 (VM restart event): the window manager lets its ID go.
    android.set(SessionState::Stopped, None);
    wait_on(&changed, || followed.get().is_none());

    // Boot VM2 with new ID.
    android.set(SessionState::Active, Some(vm2_guid.to_string()));
    wait_on(&changed, || followed.get() == Some(vm2_guid));

    let mut client2 = cmd2_connector
        .connect(WAIT)
        .expect("connect to VM2 command stream");
    client2.send(b"stream-vm-2").expect("send to VM2");
    client2.close();
    wait_on(&changed, || renderer.command_stream_count() >= 2);
    assert_eq!(renderer.command_stream_count(), 2);

    stop_compositor.stop();
    stop_service.stop();
    let _ = comp_thread.join();
}

#[test]
fn pr1_compositor_accepts_stream_over_hvsocket_loopback() {
    let service_id = Guid::new(std::process::id(), unique_id() as u16, 0x5566, *b"dsa-comp");

    let listener = HvSocketListener::bind(Guid::LOOPBACK, service_id)
        .expect("bind loopback hvsocket listener");
    let mut connector = HvSocketConnector {
        vm_id: Guid::LOOPBACK,
        service_id,
    };

    let renderer = Arc::new(FakeRenderer::new());
    let r_clone = Arc::clone(&renderer);

    let server_thread = thread::spawn(move || {
        let mut listener = listener;
        let conn = listener
            .accept(Some(WAIT))
            .expect("accept loopback hvsocket");
        r_clone
            .serve_stream(GraphicsStreamKind::Command, conn)
            .expect("serve stream");
    });

    let mut client = connector.connect(WAIT).expect("connect loopback hvsocket");
    client
        .send(b"hvsocket-loopback-data")
        .expect("send loopback data");
    client.close();

    server_thread.join().expect("join server thread");
    assert_eq!(renderer.command_stream_count(), 1);
}

/// The compositor learns the VM's ID from the service's local API; on a different pipe it
/// never learns it and never binds its listeners.
#[test]
fn fr3_compositor_asks_the_service_on_its_local_api_pipe() {
    let service = dsa_host_windows::host_config::HostConfig::parse(
        r#"{"kernel": "k", "system_image": "s", "data_disk": "d"}"#,
    )
    .unwrap();
    assert_eq!(CompositorConfig::default().pipe_name, service.pipe_name);
}

#[test]
fn fr3_compositor_logs_to_user_local_appdata_folder() {
    let temp_dir = std::env::temp_dir().join(format!(
        "dsa_test_log_{}_{}",
        std::process::id(),
        unique_id()
    ));
    let log_file = temp_dir.join("dsa-wm.log");

    let logger = CompositorLogger::open(&log_file).expect("open logger");
    logger.log("test log message 1");
    logger.log("test log message 2");

    assert!(log_file.is_file(), "log file should be created");
    let content = std::fs::read_to_string(&log_file).expect("read log file");
    assert!(content.contains("test log message 1"), "{content}");
    assert!(content.contains("test log message 2"), "{content}");

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn pr3_compositor_serves_a_gfxstream_client() {
    let Some(adapter) = test_renderer() else {
        return;
    };

    // 1. Command stream: initialize renderControl and create color buffer.
    let (mut cmd_server, mut cmd_client) = memory::pair();
    let cmd_adapter = Arc::clone(&adapter);
    let cmd_server_thread = thread::spawn(move || {
        let conn = cmd_server
            .accept(Some(WAIT))
            .expect("accept command stream");
        cmd_adapter
            .serve_stream(GraphicsStreamKind::Command, conn)
            .expect("serve command stream");
    });

    let mut client_conn = cmd_client.connect(WAIT).expect("connect command stream");

    // Send zero clientFlags (4 bytes).
    client_conn
        .send(&0u32.to_le_bytes())
        .expect("send client flags");

    // Send rcGetRendererVersion (opcode 10000, size 8).
    let mut get_version_cmd = Vec::new();
    get_version_cmd.extend_from_slice(&10000u32.to_le_bytes());
    get_version_cmd.extend_from_slice(&8u32.to_le_bytes());
    client_conn
        .send(&get_version_cmd)
        .expect("send rcGetRendererVersion");

    let version_resp = client_conn
        .recv(Some(WAIT))
        .expect("receive rcGetRendererVersion response");
    assert_eq!(
        version_resp.len(),
        4,
        "renderer version response must be 4 bytes"
    );
    let version = i32::from_le_bytes(version_resp.try_into().unwrap());
    assert!(
        version > 0,
        "renderer version should be positive, got {version}"
    );

    // Send rcCreateColorBuffer (opcode 10012, size 20, 256x256, format GL_RGBA = 0x1908).
    let mut create_cb_cmd = Vec::new();
    create_cb_cmd.extend_from_slice(&10012u32.to_le_bytes());
    create_cb_cmd.extend_from_slice(&20u32.to_le_bytes());
    create_cb_cmd.extend_from_slice(&256u32.to_le_bytes());
    create_cb_cmd.extend_from_slice(&256u32.to_le_bytes());
    create_cb_cmd.extend_from_slice(&0x1908u32.to_le_bytes());
    client_conn
        .send(&create_cb_cmd)
        .expect("send rcCreateColorBuffer");

    let create_resp = client_conn
        .recv(Some(WAIT))
        .expect("receive rcCreateColorBuffer response");
    assert_eq!(
        create_resp.len(),
        4,
        "color buffer handle response must be 4 bytes"
    );
    let handle = u32::from_le_bytes(create_resp.try_into().unwrap());
    assert!(
        handle > 0,
        "color buffer handle should be positive, got {handle}"
    );

    client_conn.close();
    cmd_server_thread.join().expect("cmd server thread exit");

    // 2. Process pipe: puid handshake.
    let (mut pipe_server, mut pipe_client) = memory::pair();
    let pipe_adapter = Arc::clone(&adapter);
    let pipe_server_thread = thread::spawn(move || {
        let conn = pipe_server.accept(Some(WAIT)).expect("accept process pipe");
        pipe_adapter
            .serve_stream(GraphicsStreamKind::ProcessPipe, conn)
            .expect("serve process pipe");
    });

    let mut pipe_conn = pipe_client.connect(WAIT).expect("connect process pipe");
    pipe_conn
        .send(&100i32.to_le_bytes())
        .expect("send confirm code 100");

    let puid_resp = pipe_conn.recv(Some(WAIT)).expect("receive puid response");
    assert_eq!(puid_resp.len(), 8, "puid response must be 8 bytes");
    let puid = u64::from_le_bytes(puid_resp.try_into().unwrap());
    assert!(puid > 0, "puid should be positive, got {puid}");

    pipe_conn.close();
    pipe_server_thread.join().expect("pipe server thread exit");

    // 3. Display presentation: the backend takes the compositor's sink, and lets it go.
    struct NoWindows;
    impl DisplaySink for NoWindows {
        fn target(&self, _: u32, _: u32, _: u32) -> Option<isize> {
            None
        }
        fn frame(&self, _: u32, _: (u32, u32)) {}
    }
    adapter
        .present_displays(Some(Arc::new(NoWindows)))
        .expect("the backend presents displays");
    eprintln!(
        "the renderer's GPU LUID: {:?}",
        DisplayPresenter::adapter_luid(&*adapter)
    );
    adapter
        .present_displays(None)
        .expect("the backend stops presenting displays");
}

/// A guest command stream speaking gfxstream's wire format directly, so a test can send the
/// host exactly the message it wants, including ones a correct guest driver never sends.
struct GfxstreamWire {
    connection: Box<dyn Connection>,
    received: Vec<u8>,
    vulkan_seqno: u32,
}

impl GfxstreamWire {
    const RC_GET_RENDERER_VERSION: u32 = 10000;
    const RC_SET_PUID: u32 = 10033;
    const RC_CREATE_COLOR_BUFFER: u32 = 10012;

    const VK_CREATE_INSTANCE: u32 = 20000;
    const VK_ENUMERATE_PHYSICAL_DEVICES: u32 = 20002;
    const VK_CREATE_DEVICE: u32 = 20011;
    const VK_BIND_BUFFER_MEMORY: u32 = 20028;
    const VK_BIND_IMAGE_MEMORY: u32 = 20029;
    const VK_GET_BUFFER_MEMORY_REQUIREMENTS: u32 = 20030;
    const VK_GET_IMAGE_MEMORY_REQUIREMENTS: u32 = 20031;
    const VK_CREATE_IMAGE_VIEW: u32 = 20057;
    const VK_GET_IMAGE_MEMORY_REQUIREMENTS_2: u32 = 20144;
    const VK_DEVICE_WAIT_IDLE: u32 = 20020;

    fn new(mut connection: Box<dyn Connection>) -> GfxstreamWire {
        // Every stream starts with the guest's client flags.
        connection
            .send(&0u32.to_le_bytes())
            .expect("send client flags");
        GfxstreamWire {
            connection,
            received: Vec::new(),
            vulkan_seqno: 0,
        }
    }

    fn render_control(&mut self, opcode: u32, args: &[u8]) {
        let mut packet = Vec::with_capacity(8 + args.len());
        packet.extend_from_slice(&opcode.to_le_bytes());
        packet.extend_from_slice(&((8 + args.len()) as u32).to_le_bytes());
        packet.extend_from_slice(args);
        self.connection.send(&packet).expect("send renderControl");
    }

    /// Sends one Vulkan command. The host runs with queue-submit-with-commands, so every
    /// Vulkan packet carries the guest process's next sequence number.
    fn vulkan(&mut self, opcode: u32, body: &[u8]) {
        self.vulkan_seqno += 1;
        let mut packet = Vec::with_capacity(12 + body.len());
        packet.extend_from_slice(&opcode.to_le_bytes());
        packet.extend_from_slice(&((12 + body.len()) as u32).to_le_bytes());
        packet.extend_from_slice(&self.vulkan_seqno.to_le_bytes());
        packet.extend_from_slice(body);
        self.connection.send(&packet).expect("send Vulkan command");
    }

    fn read(&mut self, len: usize) -> Vec<u8> {
        while self.received.len() < len {
            let frame = self
                .connection
                .recv(Some(WAIT))
                .expect("the host renderer answers");
            assert!(!frame.is_empty(), "the host renderer closed the stream");
            self.received.extend_from_slice(&frame);
        }
        self.received.drain(..len).collect()
    }

    fn read_u32(&mut self) -> u32 {
        u32::from_le_bytes(self.read(4).try_into().unwrap())
    }

    fn read_u64(&mut self) -> u64 {
        u64::from_le_bytes(self.read(8).try_into().unwrap())
    }

    fn read_be_u64(&mut self) -> u64 {
        u64::from_be_bytes(self.read(8).try_into().unwrap())
    }

    /// Whether the host ended this stream: the guest sees its connection close.
    fn closed(&mut self) -> bool {
        let deadline = std::time::Instant::now() + WAIT;
        while std::time::Instant::now() < deadline {
            match self.connection.recv(Some(Duration::from_millis(100))) {
                Ok(frame) if frame.is_empty() => return true,
                Ok(_) => continue,
                Err(dsa_transport::TransportError::Timeout) => continue,
                Err(_) => return true,
            }
        }
        false
    }

    fn renderer_version(&mut self) -> i32 {
        self.render_control(Self::RC_GET_RENDERER_VERSION, &[]);
        self.read_u32() as i32
    }
}

/// Builds a Vulkan command body in gfxstream's marshalling: plain fields little endian,
/// pointer presence and `pNext` sizes big endian.
#[derive(Default)]
struct VkBody(Vec<u8>);

impl VkBody {
    fn u32(mut self, value: u32) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }
    fn u64(mut self, value: u64) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }
    fn f32(mut self, value: f32) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }
    /// Whether a pointer is present: zero for NULL.
    fn ptr(mut self, present: bool) -> Self {
        self.0.extend_from_slice(&u64::from(present).to_be_bytes());
        self
    }
    /// The start of a structure with no `pNext` chain.
    fn s_type(mut self, s_type: u32) -> Self {
        self.0.extend_from_slice(&s_type.to_le_bytes());
        self.0.extend_from_slice(&0u32.to_be_bytes());
        self
    }
    /// An empty list of layer or extension names: the count, then the array's length.
    fn no_strings(mut self) -> Self {
        self.0.extend_from_slice(&0u32.to_le_bytes());
        self.0.extend_from_slice(&0u32.to_be_bytes());
        self
    }
    fn done(self) -> Vec<u8> {
        self.0
    }
}

const VK_SUCCESS: u32 = 0;
const VK_INCOMPLETE: u32 = 5;
const VK_ERROR_DEVICE_LOST: u32 = -4i32 as u32;
const GL_RGBA: u32 = 0x1908;
const VK_STRUCTURE_TYPE_APPLICATION_INFO: u32 = 0;
const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: u32 = 1;
const VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO: u32 = 2;
const VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO: u32 = 3;
const VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO: u32 = 15;
const VK_STRUCTURE_TYPE_IMAGE_MEMORY_REQUIREMENTS_INFO_2: u32 = 1000146001;
const VK_STRUCTURE_TYPE_MEMORY_REQUIREMENTS_2: u32 = 1000146003;

/// Creates a Vulkan instance and device on the host, as the guest driver does, and returns
/// the device's handle.
fn create_vulkan_device(wire: &mut GfxstreamWire) -> u64 {
    let create_instance = VkBody::default()
        .s_type(VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO)
        .u32(0) // flags
        .ptr(true) // pApplicationInfo
        .s_type(VK_STRUCTURE_TYPE_APPLICATION_INFO)
        .ptr(false) // pApplicationName
        .u32(0)
        .ptr(false) // pEngineName
        .u32(0)
        .u32((1 << 22) | (1 << 12)) // Vulkan 1.1
        .no_strings() // layers
        .no_strings() // extensions
        .ptr(false) // pAllocator
        .u64(0) // pInstance
        .done();
    wire.vulkan(GfxstreamWire::VK_CREATE_INSTANCE, &create_instance);
    let instance = wire.read_u64();
    assert_eq!(wire.read_u32(), VK_SUCCESS, "vkCreateInstance");

    let enumerate = VkBody::default()
        .u64(instance)
        .ptr(true)
        .u32(4)
        .ptr(true)
        .u64(0)
        .u64(0)
        .u64(0)
        .u64(0)
        .done();
    wire.vulkan(GfxstreamWire::VK_ENUMERATE_PHYSICAL_DEVICES, &enumerate);
    wire.read_be_u64();
    let count = wire.read_u32();
    assert!(count >= 1, "the host offers a physical device");
    wire.read_be_u64();
    let physical_device = wire.read_u64();
    for _ in 1..count {
        wire.read_u64();
    }
    let result = wire.read_u32();
    assert!(
        result == VK_SUCCESS || result == VK_INCOMPLETE,
        "vkEnumeratePhysicalDevices: {result}"
    );

    let create_device = VkBody::default()
        .u64(physical_device)
        .s_type(VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO)
        .u32(0) // flags
        .u32(1) // queueCreateInfoCount
        .s_type(VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO)
        .u32(0) // flags
        .u32(0) // queueFamilyIndex
        .u32(1) // queueCount
        .f32(1.0)
        .no_strings() // layers
        .no_strings() // extensions
        .ptr(false) // pEnabledFeatures
        .ptr(false) // pAllocator
        .u64(0) // pDevice
        .done();
    wire.vulkan(GfxstreamWire::VK_CREATE_DEVICE, &create_device);
    let device = wire.read_u64();
    assert_eq!(wire.read_u32(), VK_SUCCESS, "vkCreateDevice");
    assert_ne!(device, 0, "vkCreateDevice returns a device");
    device
}

/// Reads a VkMemoryRequirements: size, alignment and memoryTypeBits.
fn read_memory_requirements(wire: &mut GfxstreamWire) -> (u64, u64, u32) {
    (wire.read_u64(), wire.read_u64(), wire.read_u32())
}

#[test]
fn nfr5_unknown_vulkan_image_is_rejected_without_reaching_the_driver() {
    let Some(adapter) = test_renderer() else {
        return;
    };

    // The guest process the commands belong to, as its process pipe announces it. The pipe
    // stays open for the whole test: closing it ends the process on the host.
    let (mut pipe_server, mut pipe_client) = memory::pair();
    let pipe_adapter = Arc::clone(&adapter);
    let pipe_thread = thread::spawn(move || {
        let conn = pipe_server.accept(Some(WAIT)).expect("accept process pipe");
        pipe_adapter
            .serve_stream(GraphicsStreamKind::ProcessPipe, conn)
            .expect("serve process pipe");
    });
    let mut pipe = pipe_client.connect(WAIT).expect("connect process pipe");
    pipe.send(&100i32.to_le_bytes()).expect("send confirm code");
    let puid = u64::from_le_bytes(
        pipe.recv(Some(WAIT))
            .expect("receive puid")
            .try_into()
            .expect("an 8-byte puid"),
    );

    let (mut cmd_server, mut cmd_client) = memory::pair();
    let cmd_adapter = Arc::clone(&adapter);
    let cmd_thread = thread::spawn(move || {
        let conn = cmd_server
            .accept(Some(WAIT))
            .expect("accept command stream");
        cmd_adapter
            .serve_stream(GraphicsStreamKind::Command, conn)
            .expect("serve command stream");
    });
    let mut wire = GfxstreamWire::new(cmd_client.connect(WAIT).expect("connect command stream"));
    wire.render_control(GfxstreamWire::RC_SET_PUID, &puid.to_le_bytes());
    assert!(wire.renderer_version() > 0, "renderControl answers");

    let device = create_vulkan_device(&mut wire);

    // A guest that lost track of its handles names an image the host never made: NULL, as
    // on the machine where this crashed the renderer inside the GPU driver, and a stale one.
    for image in [0u64, 0x0006_0000_dead_beef] {
        let info = VkBody::default()
            .u64(device)
            .s_type(VK_STRUCTURE_TYPE_IMAGE_MEMORY_REQUIREMENTS_INFO_2)
            .u64(image)
            .s_type(VK_STRUCTURE_TYPE_MEMORY_REQUIREMENTS_2)
            .u64(0)
            .u64(0)
            .u32(0)
            .done();
        wire.vulkan(GfxstreamWire::VK_GET_IMAGE_MEMORY_REQUIREMENTS_2, &info);
        assert_eq!(wire.read_u32(), VK_STRUCTURE_TYPE_MEMORY_REQUIREMENTS_2);
        wire.read(4); // no pNext
        let (size, _, memory_type_bits) = read_memory_requirements(&mut wire);
        assert_eq!(
            (size, memory_type_bits),
            (0, 0),
            "an unknown image {image:#x} has no memory requirements"
        );

        let v1 = VkBody::default()
            .u64(device)
            .u64(image)
            .u64(0)
            .u64(0)
            .u32(0)
            .done();
        wire.vulkan(GfxstreamWire::VK_GET_IMAGE_MEMORY_REQUIREMENTS, &v1);
        let (size, _, memory_type_bits) = read_memory_requirements(&mut wire);
        assert_eq!(
            (size, memory_type_bits),
            (0, 0),
            "vkGetImageMemoryRequirements of image {image:#x}"
        );

        let bind = VkBody::default()
            .u64(device)
            .u64(image)
            .u64(0) // memory
            .u64(0) // memoryOffset
            .done();
        wire.vulkan(GfxstreamWire::VK_BIND_IMAGE_MEMORY, &bind);
        assert_ne!(
            wire.read_u32(),
            VK_SUCCESS,
            "binding memory to image {image:#x}"
        );

        let view = VkBody::default()
            .u64(device)
            .s_type(VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO)
            .u32(0) // flags
            .u64(image)
            .u32(1) // VK_IMAGE_VIEW_TYPE_2D
            .u32(37) // VK_FORMAT_R8G8B8A8_UNORM
            .u32(0)
            .u32(0)
            .u32(0)
            .u32(0)
            .u32(1) // VK_IMAGE_ASPECT_COLOR_BIT
            .u32(0)
            .u32(1)
            .u32(0)
            .u32(1)
            .ptr(false) // pAllocator
            .u64(0) // pView
            .done();
        wire.vulkan(GfxstreamWire::VK_CREATE_IMAGE_VIEW, &view);
        wire.read_u64();
        assert_ne!(wire.read_u32(), VK_SUCCESS, "a view of image {image:#x}");
    }

    // The same for a buffer.
    for buffer in [0u64, 0x0006_0000_dead_beef] {
        let reqs = VkBody::default()
            .u64(device)
            .u64(buffer)
            .u64(0)
            .u64(0)
            .u32(0)
            .done();
        wire.vulkan(GfxstreamWire::VK_GET_BUFFER_MEMORY_REQUIREMENTS, &reqs);
        let (size, _, memory_type_bits) = read_memory_requirements(&mut wire);
        assert_eq!(
            (size, memory_type_bits),
            (0, 0),
            "an unknown buffer {buffer:#x} has no memory requirements"
        );

        let bind = VkBody::default()
            .u64(device)
            .u64(buffer)
            .u64(0) // memory
            .u64(0) // memoryOffset
            .done();
        wire.vulkan(GfxstreamWire::VK_BIND_BUFFER_MEMORY, &bind);
        assert_ne!(
            wire.read_u32(),
            VK_SUCCESS,
            "binding memory to buffer {buffer:#x}"
        );
    }

    // The renderer is still there and still serving this guest.
    assert!(
        wire.renderer_version() > 0,
        "the renderer keeps serving the guest"
    );

    drop(wire);
    cmd_thread.join().expect("command stream ends");
    pipe.close();
    pipe_thread.join().expect("process pipe ends");
}

/// The renderer for the renderer tests, started, or `None` (the test is skipped) when
/// gfxstream is not linked into this test program (the `gfxstream` feature, with
/// `DSA_GFX_BACKEND_DIR` naming the renderer's static library).
#[cfg(feature = "gfxstream")]
fn test_renderer() -> Option<Arc<GfxstreamAdapter>> {
    let adapter = Arc::new(GfxstreamAdapter::new(dsa_gfx_sys::linked!()));
    assert!(
        adapter.is_available(),
        "the host renderer starts: {:?}",
        adapter.notes()
    );
    Some(adapter)
}

#[cfg(not(feature = "gfxstream"))]
fn test_renderer() -> Option<Arc<GfxstreamAdapter>> {
    eprintln!("skipping: gfxstream is not linked into this test (the gfxstream feature)");
    None
}

/// One guest process on `adapter`: its process pipe, which stays open (closing it ends the
/// process on the host), and its puid.
struct GuestProcess {
    pipe: Box<dyn Connection>,
    thread: thread::JoinHandle<()>,
    puid: u64,
}

impl GuestProcess {
    fn start(adapter: &Arc<GfxstreamAdapter>) -> GuestProcess {
        let (mut pipe_server, mut pipe_client) = memory::pair();
        let pipe_adapter = Arc::clone(adapter);
        let thread = thread::spawn(move || {
            let conn = pipe_server.accept(Some(WAIT)).expect("accept process pipe");
            pipe_adapter
                .serve_stream(GraphicsStreamKind::ProcessPipe, conn)
                .expect("serve process pipe");
        });
        let mut pipe = pipe_client.connect(WAIT).expect("connect process pipe");
        pipe.send(&100i32.to_le_bytes()).expect("send confirm code");
        let puid = u64::from_le_bytes(
            pipe.recv(Some(WAIT))
                .expect("receive puid")
                .try_into()
                .expect("an 8-byte puid"),
        );
        GuestProcess { pipe, thread, puid }
    }

    /// A command stream of this process, and the thread that serves it.
    fn stream(&self, adapter: &Arc<GfxstreamAdapter>) -> (GfxstreamWire, thread::JoinHandle<()>) {
        let (mut cmd_server, mut cmd_client) = memory::pair();
        let cmd_adapter = Arc::clone(adapter);
        let thread = thread::spawn(move || {
            let conn = cmd_server
                .accept(Some(WAIT))
                .expect("accept command stream");
            cmd_adapter
                .serve_stream(GraphicsStreamKind::Command, conn)
                .expect("serve command stream");
        });
        let mut wire =
            GfxstreamWire::new(cmd_client.connect(WAIT).expect("connect command stream"));
        wire.render_control(GfxstreamWire::RC_SET_PUID, &self.puid.to_le_bytes());
        (wire, thread)
    }

    fn end(mut self) {
        self.pipe.close();
        self.thread.join().expect("process pipe ends");
    }
}

fn device_wait_idle(wire: &mut GfxstreamWire, device: u64) -> u32 {
    wire.vulkan(
        GfxstreamWire::VK_DEVICE_WAIT_IDLE,
        &VkBody::default().u64(device).done(),
    );
    wire.read_u32()
}

#[test]
fn nfr5_a_guest_command_the_renderer_cannot_carry_out_ends_only_its_stream() {
    let Some(adapter) = test_renderer() else {
        return;
    };

    // A guest that sends a layer name of 4 GiB: the decoder cannot allocate it, and it used
    // to end the whole process with every window in it.
    let bad = GuestProcess::start(&adapter);
    let (mut wire, bad_thread) = bad.stream(&adapter);
    assert!(wire.renderer_version() > 0, "renderControl answers");
    let mut create_instance = VkBody::default()
        .s_type(VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO)
        .u32(0) // flags
        .ptr(false) // pApplicationInfo
        .u32(1) // enabledLayerCount
        .done();
    create_instance.extend_from_slice(&1u32.to_be_bytes()); // one layer name
    create_instance.extend_from_slice(&u32::MAX.to_be_bytes()); // of u32::MAX bytes
    wire.vulkan(GfxstreamWire::VK_CREATE_INSTANCE, &create_instance);
    assert!(
        wire.closed(),
        "the renderer ends the stream of the guest that sent it"
    );
    bad_thread.join().expect("the bad guest's stream ends");
    bad.end();

    // Another guest is served as before: the renderer, and the process, are still there.
    let good = GuestProcess::start(&adapter);
    let (mut wire, good_thread) = good.stream(&adapter);
    assert!(
        wire.renderer_version() > 0,
        "the renderer serves other guests"
    );
    let device = create_vulkan_device(&mut wire);
    assert_eq!(device_wait_idle(&mut wire, device), VK_SUCCESS);
    drop(wire);
    good_thread.join().expect("command stream ends");
    good.end();
}

#[test]
fn nfr5_a_lost_device_is_reported_to_the_guest_and_made_again() {
    let Some(adapter) = test_renderer() else {
        return;
    };
    let process = GuestProcess::start(&adapter);
    let (mut wire, cmd_thread) = process.stream(&adapter);
    assert!(wire.renderer_version() > 0, "renderControl answers");
    let lost = create_vulkan_device(&mut wire);
    assert_eq!(device_wait_idle(&mut wire, lost), VK_SUCCESS);
    let before = adapter.device_generation();

    // What a GPU reset does to every device on the GPU: their queue and fence calls fail.
    let remade = Bell::new();
    {
        let remade = remade.clone();
        // The renderer tells of its device's state as it changes.
        adapter.on_device_state(Box::new(move || remade.ring()));
    }
    assert!(
        adapter.simulate_device_loss(),
        "the renderer can lose its devices"
    );

    // The guest's call on its lost device gets the loss, where it used to end the process.
    assert_eq!(
        device_wait_idle(&mut wire, lost),
        VK_ERROR_DEVICE_LOST,
        "the guest learns its device is lost"
    );
    assert!(
        wire.renderer_version() > 0,
        "the renderer keeps serving the guest"
    );

    // The renderer's own device is made again on a thread of its own. The call that finds
    // the loss does not wait for it: it fails at once, so no guest's input goes unanswered
    // while the GPU comes back from its reset (13.4 s on the owner's Intel Arc).
    let args = [64u32, 64, GL_RGBA]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect::<Vec<u8>>();
    let asked = Instant::now();
    wire.render_control(GfxstreamWire::RC_CREATE_COLOR_BUFFER, &args);
    let first = wire.read_u32();
    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "a call during the remake is answered at once, not after it ({:?})",
        asked.elapsed()
    );
    // The renderer says when it has made its device again.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut seen = 0;
    while adapter.device_generation() == before && Instant::now() < deadline {
        remade.wait_until(&mut seen, Some(deadline));
    }
    assert_eq!(
        adapter.device_generation(),
        before + 1,
        "the renderer made its device again"
    );
    // A buffer asked for once it is back is made on the new device.
    if first == 0 {
        wire.render_control(GfxstreamWire::RC_CREATE_COLOR_BUFFER, &args);
        assert_ne!(
            wire.read_u32(),
            0,
            "a color buffer is made on the new device"
        );
    }

    // The guest makes a new device of its own, as it does after a loss, and it works.
    let made_again = create_vulkan_device(&mut wire);
    assert_ne!(made_again, lost, "the guest has a new device");
    assert_eq!(device_wait_idle(&mut wire, made_again), VK_SUCCESS);

    drop(wire);
    cmd_thread.join().expect("command stream ends");
    process.end();
}

const VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO: u32 = 5;
const VK_ALLOCATE_MEMORY: u32 = 20021;
const VK_FREE_MEMORY: u32 = 20022;

/// Allocates `size` bytes of the guest's memory type `type_index` on its `device`: the
/// memory's handle and the result.
fn allocate_memory(
    wire: &mut GfxstreamWire,
    device: u64,
    size: u64,
    type_index: u32,
) -> (u64, u32) {
    let body = VkBody::default()
        .u64(device)
        .s_type(VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO)
        .u64(size)
        .u32(type_index)
        .ptr(false) // pAllocator
        .u64(0) // pMemory
        .done();
    wire.vulkan(VK_ALLOCATE_MEMORY, &body);
    let memory = wire.read_u64();
    (memory, wire.read_u32())
}

/// Frees `memory` of the guest's `device`. Nothing is answered; a later call that is answered
/// shows it was carried out.
fn free_memory(wire: &mut GfxstreamWire, device: u64, memory: u64) {
    let body = VkBody::default()
        .u64(device)
        .u64(memory)
        .ptr(false) // pAllocator
        .done();
    wire.vulkan(VK_FREE_MEMORY, &body);
}

/// Everything the renderer counts, of every kind: KiB and allocations.
fn counted(adapter: &GfxstreamAdapter) -> (u64, u32) {
    let memory = adapter
        .counted_memory()
        .expect("the renderer counts its allocations while it runs");
    (
        memory.device_local_kb + memory.host_visible_kb + memory.imported_kb,
        memory.device_local_count + memory.host_visible_count + memory.imported_count,
    )
}

#[test]
fn nfr1_the_renderer_counts_every_device_after_a_lost_device() {
    let Some(adapter) = test_renderer() else {
        return;
    };
    let process = GuestProcess::start(&adapter);
    let (mut wire, cmd_thread) = process.stream(&adapter);
    assert!(wire.renderer_version() > 0, "renderControl answers");

    // What a guest allocates on its own device is counted, and stops being counted when it
    // is freed. The count used to see only the renderer's own device.
    let device = create_vulkan_device(&mut wire);
    let (before_kb, before_count) = counted(&adapter);
    let (memory, result) = allocate_memory(&mut wire, device, 1 << 20, 0);
    assert_eq!(result, VK_SUCCESS, "vkAllocateMemory");
    assert_ne!(memory, 0, "vkAllocateMemory returns the memory");
    let (allocated_kb, allocated_count) = counted(&adapter);
    assert!(
        allocated_count > before_count && allocated_kb >= before_kb + 1024,
        "a guest's 1 MiB allocation is counted ({before_kb} KiB in {before_count} before, \
         {allocated_kb} KiB in {allocated_count} after)"
    );
    free_memory(&mut wire, device, memory);
    assert_eq!(device_wait_idle(&mut wire, device), VK_SUCCESS);
    let (freed_kb, freed_count) = counted(&adapter);
    assert!(
        freed_count < allocated_count && freed_kb + 1024 <= allocated_kb,
        "a freed allocation is no longer counted ({allocated_kb} KiB in {allocated_count} \
         before the free, {freed_kb} KiB in {freed_count} after)"
    );

    // A color buffer on the renderer's own device.
    let args = [64u32, 64, GL_RGBA]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect::<Vec<u8>>();
    wire.render_control(GfxstreamWire::RC_CREATE_COLOR_BUFFER, &args);
    assert_ne!(wire.read_u32(), 0, "a color buffer is made");

    // A GPU reset: the renderer makes its device again, and the color buffer on it. On the
    // owner's PC the count read 0 ever after, while the renderer's private memory grew.
    let before = adapter.device_generation();
    let remade = Bell::new();
    {
        let remade = remade.clone();
        // The renderer tells of its device's state as it changes.
        adapter.on_device_state(Box::new(move || remade.ring()));
    }
    assert!(
        adapter.simulate_device_loss(),
        "the renderer can lose its devices"
    );
    // The call that finds the loss starts the remake.
    wire.render_control(GfxstreamWire::RC_CREATE_COLOR_BUFFER, &args);
    wire.read_u32();
    // The renderer says when it has made its device again.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut seen = 0;
    while adapter.device_generation() == before && Instant::now() < deadline {
        remade.wait_until(&mut seen, Some(deadline));
    }
    assert_eq!(
        adapter.device_generation(),
        before + 1,
        "the renderer made its device again"
    );
    let (kb, count) = counted(&adapter);
    assert!(
        count >= 1 && kb >= 16,
        "the color buffers made again on the new device are counted ({kb} KiB in {count})"
    );

    drop(wire);
    cmd_thread.join().expect("command stream ends");
    process.end();
}

const RC_CLOSE_COLOR_BUFFER: u32 = 10014;
const RC_OPEN_COLOR_BUFFER_2: u32 = 10025;

#[test]
fn nfr2_a_destroyed_color_buffer_is_freed_without_another_call() {
    let Some(adapter) = test_renderer() else {
        return;
    };
    let process = GuestProcess::start(&adapter);
    let (mut wire, cmd_thread) = process.stream(&adapter);
    assert!(wire.renderer_version() > 0, "renderControl answers");

    // A 512x512 buffer (1 MiB), opened by this process as gralloc opens a window's buffers.
    let (before_kb, _) = counted(&adapter);
    let args = [512u32, 512, GL_RGBA]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect::<Vec<u8>>();
    wire.render_control(GfxstreamWire::RC_CREATE_COLOR_BUFFER, &args);
    let buffer = wire.read_u32();
    assert_ne!(buffer, 0, "a color buffer is made");
    wire.render_control(RC_OPEN_COLOR_BUFFER_2, &buffer.to_le_bytes());
    assert_eq!(wire.read_u32(), 0, "the color buffer opens");
    let (made_kb, _) = counted(&adapter);
    assert!(
        made_kb >= before_kb + 1024,
        "the color buffer is counted ({before_kb} KiB before, {made_kb} KiB after)"
    );

    // The window closes: its last buffer is closed, and nothing else is made or destroyed
    // after it. Its memory goes once the GPU is done with it, without another call; it used
    // to stay until the next color buffer was made or destroyed.
    wire.render_control(RC_CLOSE_COLOR_BUFFER, &buffer.to_le_bytes());
    assert!(wire.renderer_version() > 0, "the close is carried out");
    let closed = Instant::now();
    let mut now_kb = made_kb;
    while closed.elapsed() < Duration::from_secs(10) {
        now_kb = counted(&adapter).0;
        if now_kb + 1024 <= made_kb {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        now_kb + 1024 <= made_kb,
        "the closed color buffer's memory is freed ({made_kb} KiB before the close, {now_kb} \
         KiB {:?} after)",
        closed.elapsed()
    );

    drop(wire);
    cmd_thread.join().expect("command stream ends");
    process.end();
}

const RC_READ_COLOR_BUFFER: u32 = 10023;
const GL_UNSIGNED_BYTE: u32 = 0x1401;

#[test]
fn nfr1_the_staging_buffer_is_made_for_a_copy_and_freed_when_idle() {
    let Some(adapter) = test_renderer() else {
        return;
    };
    let process = GuestProcess::start(&adapter);
    let (mut wire, cmd_thread) = process.stream(&adapter);
    assert!(wire.renderer_version() > 0, "renderControl answers");

    let args = [512u32, 512, GL_RGBA]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect::<Vec<u8>>();
    wire.render_control(GfxstreamWire::RC_CREATE_COLOR_BUFFER, &args);
    let buffer = wire.read_u32();
    assert_ne!(buffer, 0, "a color buffer is made");
    let (made_kb, _) = counted(&adapter);

    // A guest CPU reads the buffer back (1 MiB): the copy goes through a staging buffer,
    // which is made for it. One of 128 MiB used to be held from the start.
    let size = 512 * 512 * 4;
    let read = [buffer, 0, 0, 512, 512, GL_RGBA, GL_UNSIGNED_BYTE, size]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect::<Vec<u8>>();
    wire.render_control(RC_READ_COLOR_BUFFER, &read);
    assert_eq!(
        wire.read(size as usize).len(),
        size as usize,
        "the pixels come back"
    );
    let (read_kb, _) = counted(&adapter);
    assert!(
        read_kb >= made_kb + 1024 && read_kb <= made_kb + 8 * 1024,
        "a staging buffer as large as the copy is made for it ({made_kb} KiB before the read, \
         {read_kb} KiB after)"
    );

    // No copy uses it for a while: it goes, and the color buffer stays.
    let idle = Instant::now();
    let mut now_kb = read_kb;
    while idle.elapsed() < Duration::from_secs(20) {
        now_kb = counted(&adapter).0;
        if now_kb + 1024 <= read_kb {
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    assert!(
        now_kb + 1024 <= read_kb && now_kb >= made_kb,
        "the idle staging buffer is freed ({read_kb} KiB after the read, {now_kb} KiB {:?} \
         later)",
        idle.elapsed()
    );

    drop(wire);
    cmd_thread.join().expect("command stream ends");
    process.end();
}
