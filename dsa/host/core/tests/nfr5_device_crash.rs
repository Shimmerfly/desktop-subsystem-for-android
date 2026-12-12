//! A device that ended the process running the VM is left out of the starts after, until a new
//! build of DSA is installed, and the status says so while it is.
//!
//! On development build 80 the graphics memory device ended Hyper-V's VM worker as the guest
//! turned it on; a start with it would most likely end the same way, so Android would not run.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dsa_host_core::device_crash::DeviceCrash;
use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::host_api::{HostApiClient, PerUser, UserAndroid};
use dsa_host_core::host_api_conformance::RunningService;
use dsa_host_core::session::{GuestLauncher, Session, SessionConfig};

const WAIT: Duration = Duration::from_secs(10);
const BUILD: &str = "1.1.1-dev.80";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dsa-device-crash-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn crash() -> DeviceCrash {
    DeviceCrash {
        build: BUILD.into(),
        device: "the graphics memory device".into(),
        why: "HCS calls it UnexpectedExit; the worker: exit code 0xc0000409, UnexpectedStop, \
              ProcessUnexpectedExit"
            .into(),
    }
}

#[test]
fn nfr5_a_device_that_ended_the_vm_process_is_left_out_until_a_new_build() {
    let dir = scratch("build");
    let path = dir.join("graphics-device-crash.json");
    // Nothing recorded: the device is tried.
    assert_eq!(DeviceCrash::holding(&path, BUILD), None);

    // Recorded under this build: every start of this build leaves it out.
    crash().write(&path).unwrap();
    assert_eq!(DeviceCrash::holding(&path, BUILD), Some(crash()));
    assert_eq!(DeviceCrash::holding(&path, BUILD), Some(crash()));
    let notice = crash().notice();
    for part in [
        "the graphics memory device is left out of every start",
        "until a new build of DSA is installed",
        BUILD,
        "0xc0000409",
    ] {
        assert!(notice.contains(part), "{notice}");
    }

    // A new build may carry the fix: it tries the device again, and the record goes.
    assert_eq!(DeviceCrash::holding(&path, "1.1.1-dev.81"), None);
    assert!(!path.exists());
    assert_eq!(DeviceCrash::holding(&path, BUILD), None);

    // A record that cannot be read leaves nothing out.
    std::fs::write(&path, "not a record").unwrap();
    assert_eq!(DeviceCrash::holding(&path, BUILD), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A VM that starts, leaving out what the record says.
struct Launcher {
    left_out: Option<String>,
}

impl GuestLauncher for Launcher {
    fn start(&mut self, _: &dsa_protocol::auth::BootSecret) -> Result<(), String> {
        Ok(())
    }
    fn stop(&mut self, _: Duration) -> Result<(), String> {
        Ok(())
    }
    fn vm_id(&self) -> Option<String> {
        Some("a3c1e2f0-0000-4000-8000-000000000002".into())
    }
    fn left_out(&self) -> Option<String> {
        self.left_out.clone()
    }
}

/// What `dsa status` reads as the problem while a VM started by `launcher` runs.
fn status_problem(launcher: Launcher) -> Option<String> {
    let (control, _guest) = dsa_transport::memory::pair();
    let session = Arc::new(Session::new(
        launcher,
        Box::new(control),
        ControlHandshake::new("dsa-host test", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    ));
    let android = session.clone();
    let (listener, mut connector) = dsa_transport::local::pair();
    let _service = RunningService::start(
        Box::new(listener),
        Arc::new(PerUser::new(move |_: &str| {
            Ok(android.clone() as Arc<dyn UserAndroid>)
        })),
    );
    // The session rings at each change of its state, the VM's ID among them.
    let changed = dsa_host_core::queue::Bell::new();
    session.ring_on_change(&changed);
    session.start();
    let deadline = Instant::now() + WAIT;
    let mut seen = 0;
    while session.vm_id().is_none() {
        assert!(Instant::now() < deadline, "the VM never ran");
        changed.wait_until(&mut seen, Some(deadline));
    }
    changed.close();
    let mut client = HostApiClient::connect(&mut connector, "test", WAIT).unwrap();
    let problem = client.status().unwrap().problem;
    session.stop();
    problem
}

#[test]
fn nfr5_the_status_says_the_device_is_left_out_while_it_is() {
    let notice = crash().notice();
    assert_eq!(
        status_problem(Launcher {
            left_out: Some(notice.clone())
        }),
        Some(notice)
    );
    // A start that leaves nothing out says nothing.
    assert_eq!(status_problem(Launcher { left_out: None }), None);
}
