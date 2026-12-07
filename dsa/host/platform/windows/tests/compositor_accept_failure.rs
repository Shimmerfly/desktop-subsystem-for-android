//! What the compositor's graphics stream listeners do when they cannot listen for the VM: they
//! say so and sleep until the VM changes, because binding again for the same VM fails the same
//! way. Nothing tries again on a timer.
#![cfg(windows)]

use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use dsa_host_core::compositor::{FakeRenderer, GraphicsRenderer};
use dsa_host_core::host_api::{HostApiService, PerUser, UserAndroid};
use dsa_host_core::ime::ImeEvent;
use dsa_host_core::input::PointerEvent;
use dsa_host_core::keys::KeyEvent;
use dsa_host_core::session::SessionState;
use dsa_host_core::tasks::TaskRequestError;
use dsa_host_windows::compositor::{Compositor, CompositorConfig};
use dsa_host_windows::guid::Guid;
use dsa_host_windows::vm_listener::BindFn;
use dsa_transport::local::{self, MemoryLocalConnector, Peer};
use dsa_transport::{Connection, Connector, TransportError};

const WAIT: Duration = Duration::from_secs(5);

/// Long enough for a listener that tried again on a timer to have tried several times.
const QUIET: Duration = Duration::from_millis(500);

struct FakeAndroid {
    state: std::sync::Mutex<SessionState>,
    vm_id: std::sync::Mutex<Option<String>>,
    /// Rung at each change, as a session rings the watches of its status.
    changed: dsa_host_core::queue::Bells,
}

impl FakeAndroid {
    fn new(state: SessionState, vm_id: Option<String>) -> FakeAndroid {
        FakeAndroid {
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

impl UserAndroid for FakeAndroid {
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

/// A bind that always fails, as binding a Hyper-V socket for a VM that cannot be listened for
/// does, and says each time it was asked, for which stream and which VM.
fn failing_bind(stream: &'static str, asked: mpsc::Sender<(&'static str, Guid)>) -> BindFn {
    Box::new(move |vm| {
        let _ = asked.send((stream, vm));
        Err(TransportError::Io {
            kind: std::io::ErrorKind::AddrNotAvailable,
            message: "the VM cannot be listened for".into(),
        })
    })
}

/// The binds asked for within `within`, sorted.
fn binds_within(asked: &mpsc::Receiver<(&'static str, Guid)>, within: Duration) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok((stream, vm)) = asked.recv_timeout(within) {
        seen.push(format!("{stream} {vm}"));
    }
    seen.sort();
    seen
}

#[test]
fn nfr3_a_graphics_listener_that_cannot_bind_sleeps_until_the_vm_changes() {
    let vm1 = Guid::new(0x31313131, 0xaaaa, 0xbbbb, [1; 8]);
    let vm2 = Guid::new(0x32323232, 0xcccc, 0xdddd, [2; 8]);
    let android = Arc::new(FakeAndroid::new(
        SessionState::Active,
        Some(vm1.to_string()),
    ));

    let (api_listener, api_connector) = local::pair();
    let android_for_service = Arc::clone(&android);
    let per_user = Arc::new(PerUser::new(move |_user: &str| {
        Ok(Arc::clone(&android_for_service) as Arc<dyn UserAndroid>)
    }));
    let service = Arc::new(HostApiService::new(per_user, "test"));
    let stop_service = dsa_transport::Stop::new();
    let service_stop = stop_service.clone();
    thread::spawn(move || service.serve(Box::new(api_listener), service_stop));

    let connector_factory: Box<dyn Fn() -> Box<dyn Connector> + Send> = Box::new(move || {
        struct AsPeer(MemoryLocalConnector);
        impl Connector for AsPeer {
            fn connect(&mut self, _: Duration) -> Result<Box<dyn Connection>, TransportError> {
                self.0.connect_as(Peer {
                    user: "test-user".into(),
                    administrator: false,
                })
            }
        }
        Box::new(AsPeer(api_connector.clone()))
    });

    let (asked, binds) = mpsc::channel();
    let compositor = Compositor::with_custom_transport(
        CompositorConfig::default(),
        Arc::new(FakeRenderer::new()) as Arc<dyn GraphicsRenderer>,
        connector_factory,
        failing_bind("command", asked.clone()),
        failing_bind("process pipe", asked),
    );
    let stop_compositor = dsa_transport::Stop::new();
    let compositor_stop = stop_compositor.clone();
    let (ended, compositor_ended) = mpsc::channel();
    thread::spawn(move || {
        compositor.run(compositor_stop);
        let _ = ended.send(());
    });

    // Each listener tries the VM once and, refused, waits.
    let first = [
        binds.recv_timeout(WAIT).expect("a listener tries the VM"),
        binds
            .recv_timeout(WAIT)
            .expect("the other listener tries the VM"),
    ];
    let mut first: Vec<String> = first
        .iter()
        .map(|(stream, vm)| format!("{stream} {vm}"))
        .collect();
    first.sort();
    assert_eq!(
        first,
        [format!("command {vm1}"), format!("process pipe {vm1}")]
    );
    assert_eq!(
        binds_within(&binds, QUIET),
        Vec::<String>::new(),
        "nothing changed, so neither listener tries the same VM again"
    );

    // Another VM is a new address to listen on: each listener tries it at once, once.
    android.set(SessionState::Active, Some(vm2.to_string()));
    let mut second: Vec<String> = (0..2)
        .map(|_| {
            let (stream, vm) = binds.recv_timeout(WAIT).expect("the new VM is tried");
            format!("{stream} {vm}")
        })
        .collect();
    second.sort();
    assert_eq!(
        second,
        [format!("command {vm2}"), format!("process pipe {vm2}")]
    );
    assert_eq!(binds_within(&binds, QUIET), Vec::<String>::new());

    // The stop still ends the listeners that sleep for a change.
    stop_compositor.stop();
    compositor_ended
        .recv_timeout(WAIT)
        .expect("the compositor ends on its stop");
    stop_service.stop();
}
