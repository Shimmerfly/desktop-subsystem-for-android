//! dsa-hostd installed as a real Windows service, reached through its named pipe.
//!
//! It registers a service on the machine, so it runs only when `DSA_SERVICE_TESTS=1` (CI
//! sets it on the Windows runner) and needs administrator rights. The VM's kernel does not
//! exist, so starting the caller's Android fails; the test checks that the service creates
//! the caller's data disk, reports why the VM did not start, keeps serving, and stops
//! cleanly.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use dsa_host_core::follower::ServiceStarts;
use dsa_host_core::host_api::HostApiClient;
use dsa_host_core::queue::Bell;
use dsa_host_core::session::SessionState;
use dsa_host_windows::pipe::{current_user_sid, NamedPipeConnector};
use dsa_host_windows::scm::ServiceStartWatch;
use dsa_transport::Stop;

fn sc(args: &[&str]) -> String {
    let output = Command::new("sc.exe")
        .args(args)
        .output()
        .expect("running sc.exe");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Registers the service `name` and returns its guard, which deletes it. Success is read
/// from the exit code: sc.exe words its result in the system's language.
fn create_service(name: &str, bin_path: &str) -> Installed {
    let output = Command::new("sc.exe")
        .args(["create", name, "binPath=", bin_path, "start=", "demand"])
        .output()
        .expect("running sc.exe");
    assert!(
        output.status.success(),
        "sc create: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Installed(name.to_string())
}

/// Connects to the service's named pipe once it is there, within `timeout`. Windows gives no
/// word when a named pipe is created, and a connection to one that is not there yet fails at
/// once, so after a refusal the next try waits on `starts`: the SCM's word that the service
/// runs, which it says only once its pipe listens ([`ServiceStartWatch`]), or, for a service
/// body run in this process, the body's own word ([`BodyListens`]).
fn connect_when_there(
    connector: &mut NamedPipeConnector,
    starts: &mut dyn ServiceStarts,
    what: &str,
    timeout: Duration,
    answer: Duration,
) -> HostApiClient {
    let deadline = Instant::now() + timeout;
    let stop = Stop::new();
    loop {
        // Armed before the try, so a start during it is not missed.
        starts.arm();
        if let Ok(client) = HostApiClient::connect(connector, "service test", answer) {
            return client;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        starts.wait_until(&stop, deadline);
    }
}

/// What tells this test that a service body run in this process listens: the body's own word
/// ([`dsa_host_windows::scm::ring_when_listening`]), since no SCM started it to say so. Made
/// before the body starts, so its word is not missed.
struct BodyListens {
    bell: Bell,
    seen: u64,
}

impl BodyListens {
    fn new() -> BodyListens {
        let bell = Bell::new();
        dsa_host_windows::scm::ring_when_listening(&bell);
        BodyListens { bell, seen: 0 }
    }
}

impl ServiceStarts for BodyListens {
    fn arm(&mut self) {
        // Counts what rang so far, so only a later word ends the next wait.
        self.bell.wait_until(&mut self.seen, Some(Instant::now()));
    }

    fn wait(&mut self, _stop: &Stop) {
        self.bell.wait(&mut self.seen);
    }

    fn wait_until(&mut self, _stop: &Stop, deadline: Instant) -> bool {
        self.bell.wait_until(&mut self.seen, Some(deadline));
        Instant::now() < deadline
    }
}

/// Waits up to `limit` for the service `name` to be stopped, on the Service Control Manager's
/// word (`NotifyServiceStatusChangeW`, whose callback runs in this thread's alertable wait),
/// and says whether it was.
fn wait_stopped(name: &str, limit: Duration) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, NotifyServiceStatusChangeW, OpenSCManagerW, OpenServiceW,
        SC_MANAGER_CONNECT, SERVICE_NOTIFY_2W, SERVICE_NOTIFY_STATUS_CHANGE,
        SERVICE_NOTIFY_STOPPED, SERVICE_QUERY_STATUS,
    };
    use windows_sys::Win32::System::Threading::SleepEx;

    #[allow(unused_unsafe)]
    unsafe extern "system" fn told(notify: *const std::ffi::c_void) {
        // SAFETY: the Service Control Manager passes the buffer given below, whose context is
        // the flag that outlives the wait.
        unsafe {
            let notify = &*(notify as *const SERVICE_NOTIFY_2W);
            (*(notify.pContext as *const AtomicBool)).store(true, Ordering::SeqCst);
        }
    }

    let stopped = AtomicBool::new(false);
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: handles of this function's own, closed below; `notify` and `stopped` outlive
    // the notification, which closing the service's handle ends, and any callback still
    // queued runs in the last alertable wait, before they go.
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return false;
        }
        let service = OpenServiceW(manager, wide.as_ptr(), SERVICE_QUERY_STATUS);
        if service.is_null() {
            CloseServiceHandle(manager);
            return false;
        }
        let mut notify: SERVICE_NOTIFY_2W = std::mem::zeroed();
        notify.dwVersion = SERVICE_NOTIFY_STATUS_CHANGE;
        notify.pfnNotifyCallback = Some(told);
        notify.pContext = (&stopped as *const AtomicBool).cast_mut().cast();
        // A service that is stopped already is told at once.
        if NotifyServiceStatusChangeW(service, SERVICE_NOTIFY_STOPPED, &notify) == 0 {
            let deadline = Instant::now() + limit;
            while !stopped.load(Ordering::SeqCst) {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                SleepEx(left.as_millis().min(u128::from(u32::MAX - 1)) as u32, 1);
            }
        }
        CloseServiceHandle(service);
        CloseServiceHandle(manager);
        SleepEx(0, 1);
    }
    stopped.load(Ordering::SeqCst)
}

/// The registered service, stopped and deleted on drop even when the test fails.
struct Installed(String);

impl Drop for Installed {
    fn drop(&mut self) {
        sc(&["stop", &self.0]);
        wait_stopped(&self.0, Duration::from_secs(60));
        sc(&["delete", &self.0]);
    }
}

fn write_config(dir: &Path, pipe: &str) -> PathBuf {
    let missing = dir.join("missing");
    let config = serde_json::json!({
        "kernel": missing.join("bzImage"),
        // Android's kernel runs as a program of this host; the image it would boot is missing,
        // so each start fails at the image and says why.
        "kernel_process": { "program": missing.join("dsa-kernel.exe") },
        "system_image": missing.join("system.vhdx"),
        "data_dir": dir.join("users"),
        "data_disk_size_gb": 8,
        "pipe_name": pipe,
        // The test runs as a non-interactive account, which the default would not admit.
        "pipe_sddl": "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;AU)",
        "log_file": dir.join("dsa-hostd.log"),
        "connect_timeout_secs": 5,
        "keep_window_manager": false,
        "stop_timeout_secs": 5,
    });
    let path = dir.join("dsa-hostd.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    path
}

/// The installed service runs on the kernel process, and its configuration names the kernel
/// process just as one run by hand does. It must still move the users' data folders and disks
/// and make the machine's folder for a start's files: only the account tells the two apart.
#[test]
fn fr15_the_installed_service_on_the_kernel_process_prepares_the_users_folders() {
    use dsa_host_windows::service::runs_beside_installation;
    assert!(
        !runs_beside_installation(Some("S-1-5-18")),
        "the service running as SYSTEM was taken for a host run by hand"
    );
    assert!(runs_beside_installation(Some(
        "S-1-5-21-1004336348-1177238915-682003330-1001"
    )));
    assert!(runs_beside_installation(None));
}

#[test]
fn pr5_the_installed_service_serves_each_caller_their_own_android() {
    if std::env::var_os("DSA_SERVICE_TESTS").is_none() {
        eprintln!("skipped: set DSA_SERVICE_TESTS=1 to install and run the service");
        return;
    }
    let id = std::process::id();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("service-{id}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pipe = format!("dsa-test-service-{id}");
    let config = write_config(&dir, &pipe);
    let name = format!("dsa-test-{id}");
    let bin_path = format!(
        "\"{}\" service \"{}\"",
        env!("CARGO_BIN_EXE_dsa-hostd"),
        config.display()
    );

    let _service = create_service(&name, &bin_path);
    let started = sc(&["start", &name]);
    assert!(
        started.contains("RUNNING") || started.contains("START_PENDING"),
        "sc start: {started}"
    );

    let mut connector = NamedPipeConnector { name: pipe };
    let mut starts = ServiceStartWatch::new(&name);
    let mut client = connect_when_there(
        &mut connector,
        &mut starts,
        "the service's pipe",
        Duration::from_secs(20),
        Duration::from_secs(5),
    );

    let status = client.status().expect("status");
    assert_eq!(status.state, SessionState::Stopped);

    // Watched before the start, so the service's word of the failure is not missed.
    let mut statuses = connect_when_there(
        &mut connector,
        &mut starts,
        "the service's pipe",
        Duration::from_secs(20),
        Duration::from_secs(5),
    )
    .watch_status()
    .expect("watch the status");
    client.start().expect("start is accepted");
    let deadline = Instant::now() + Duration::from_secs(60);
    let reason = loop {
        let status = statuses
            .next_status(deadline)
            .expect("the failed start to be reported");
        if status.state == SessionState::Stopped {
            if let Some(reason) = status.last_reason {
                break reason;
            }
        }
    };
    eprintln!("the service reported: {reason}");
    // The caller's Android was made and tried to boot its image: the configuration names the
    // kernel process, so the start went past it to the image, which is missing here.
    assert!(
        !reason.contains("kernel_process"),
        "the caller's Android was not made: {reason}"
    );

    // The service keeps serving after the failure.
    assert_eq!(client.status().unwrap().state, SessionState::Stopped);

    let stopped = sc(&["stop", &name]);
    assert!(
        stopped.contains("STOP_PENDING") || stopped.contains("STOPPED"),
        "sc stop: {stopped}"
    );
    assert!(
        wait_stopped(&name, Duration::from_secs(60)),
        "timed out waiting for the service to stop"
    );
    let log = std::fs::read_to_string(dir.join("dsa-hostd.log")).unwrap();
    assert!(log.contains("serving the local API"), "log: {log}");
    // A line for each step of the stop, the last one too: a stop that hangs shows where.
    let steps: Vec<_> = [
        "stopping every user's Android",
        "every user's Android has stopped",
        "the service let go of all it held",
    ]
    .iter()
    .map(|step| log.lines().position(|line| line.contains(step)))
    .collect();
    assert!(
        steps.iter().all(Option::is_some) && steps.is_sorted(),
        "{steps:?} in the log: {log}"
    );
}

#[test]
fn fr14_a_new_image_that_does_not_boot_is_undone_by_the_service() {
    use dsa_host_core::host_config::updates_config;
    use dsa_host_core::update::manifest::{FileEntry, ImageEntry, Manifest, FORMAT};
    use dsa_host_core::update::policy::InstalledImage;
    use dsa_host_core::update::service::open_updates;
    use dsa_host_core::update::store::FileFetch;
    use dsa_host_windows::host_config::{HostConfig, InstalledPackage};
    use dsa_host_windows::service::{create_user_android, Updates};
    use sha2::{Digest, Sha256};
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    if std::env::var_os("DSA_SERVICE_TESTS").is_none() {
        eprintln!("skipped: set DSA_SERVICE_TESTS=1 to start Android's kernel");
        return;
    }
    let id = std::process::id();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("service-update-{id}"));
    let _ = std::fs::remove_dir_all(&dir);
    let images = dir.join("images");
    // Neither image is a real Android image, so neither boots.
    std::fs::create_dir_all(images.join("images").join("16.0.1")).unwrap();
    let first = InstalledImage {
        version: "16.0.1".into(),
        android_major: 16,
        build: 1,
    };
    let mut config = HostConfig::parse(
        &serde_json::json!({
            "kernel": dir.join("missing").join("bzImage"),
            "kernel_process": { "program": dir.join("missing").join("dsa-kernel.exe") },
            "images_dir": images,
            "first_image": first,
            "data_dir": dir.join("users"),
            "data_disk_size_gb": 8,
            "connect_timeout_secs": 5,
            "keep_window_manager": false,
            "stop_timeout_secs": 5,
        })
        .to_string(),
    )
    .unwrap();
    // A fresh installation: the installer brought 16.0.1 with this DSA and records it in its
    // package file, and the store is opened as the service opens it. Android has not started
    // from 16.0.1 yet when the first update arrives.
    config.apply_package(&InstalledPackage {
        first_image: first.clone(),
        test_package: false,
        update: None,
        kernel_process: None,
    });
    let store = open_updates(updates_config(&config), "service test")
        .unwrap()
        .expect("the configuration names an image store")
        .store;
    let offered_file = dir.join("offered.vhdx");
    std::fs::write(&offered_file, b"not an image").unwrap();
    let offered = ImageEntry {
        version: "16.0.2".into(),
        android_major: 16,
        build: 2,
        files: vec![FileEntry {
            name: "system.vhdx".into(),
            url: offered_file.to_string_lossy().into_owned(),
            size: 12,
            sha256: Sha256::digest(b"not an image")
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        }],
    };
    let manifest = Manifest {
        format: FORMAT,
        supported_majors: vec![16],
        images: vec![offered.clone()],
    };
    store.stage(&offered, &manifest, &FileFetch).unwrap();

    // The notice of the trial's end is waited for on the notices' own bell.
    let notices: Arc<dsa_host_core::update::service::UpdateNotices> = Default::default();
    let told = dsa_host_core::queue::Bell::new();
    notices.ring_on_change(&told);
    let updates = Updates {
        store: Arc::clone(&store),
        notices,
        boot_timeout: Duration::from_secs(10),
        trial_running: Arc::new(AtomicBool::new(false)),
        check_now: Default::default(),
        turns: Default::default(),
    };
    let sid = current_user_sid().unwrap();
    // The copies of the system disk the kernel boots from, made as the service makes them.
    let disks = dsa_host_windows::hosted_disks::start(
        &dir.join("kernel-disks"),
        dsa_host_core::direct_mapped_disk::worker::current_image(Some(Arc::clone(&store)), None),
        Arc::new(|line: &str| eprintln!("service test: {line}")),
    );
    let android = create_user_android(
        &config,
        "service test",
        &sid,
        Some(&updates),
        None,
        Some(&disks),
        None,
    )
    .unwrap();
    android.start();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut seen = 0;
    let notice = loop {
        if let Some(notice) = android.update_notice() {
            break notice;
        }
        // The bell's wait returns at the deadline too, so the deadline is looked at here.
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the trial to end"
        );
        told.wait_until(&mut seen, Some(deadline));
    };
    eprintln!("the service told the user: {notice}");
    let hypervisor = dsx_process::hypervisor::usable();
    assert!(notice.contains("16.0.2"), "{notice}");
    assert!(notice.contains("16.0.1") || hypervisor.is_err(), "{notice}");
    let state = store.state().unwrap();
    if hypervisor.is_err() {
        // Nothing of the image has run, so it is not to blame: it stays, and is tried again once
        // the computer can run Android.
        assert!(notice.contains("is not to blame"), "{notice}");
        assert_eq!(state.current.version, "16.0.2");
        assert!(state.failed.is_empty() && state.on_trial);
        return;
    }
    assert_eq!(
        state.current.version, "16.0.1",
        "the service went back to the first image"
    );
    assert_eq!(state.failed, ["16.0.2"]);
    assert!(!state.on_trial);
}

#[test]
fn fr15_the_installed_service_runs_a_signed_setup_and_reports_when_it_fails() {
    use dsa_host_core::notifications::NotificationEvent;
    use dsa_host_core::update::alerts::{AlertKind, Subject, UpdateAlert};
    use dsa_host_core::update::program::{ProgramManifest, SetupFile, FORMAT};
    use ed25519_dalek::{Signer, SigningKey};
    use sha2::{Digest, Sha256};

    if std::env::var_os("DSA_SERVICE_TESTS").is_none() {
        eprintln!("skipped: set DSA_SERVICE_TESTS=1 to install and run the service");
        return;
    }
    let hex = |bytes: &[u8]| -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() };
    let id = std::process::id();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("service-program {id}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("images").join("images").join("16.0.1")).unwrap();

    // The stand-in setup is dsa-hostd itself: it refuses setup's options and ends with exit
    // code 1 without replacing anything, which is how a failed setup looks to the service.
    let mirror = dir.join("mirror");
    std::fs::create_dir_all(&mirror).unwrap();
    let setup = mirror.join("setup-9.9.9.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_dsa-hostd"), &setup).unwrap();
    let contents = std::fs::read(&setup).unwrap();
    let key = SigningKey::from_bytes(&[7; 32]);
    let list = serde_json::to_vec(&ProgramManifest {
        format: FORMAT,
        version: "9.9.9".into(),
        setup: SetupFile {
            url: setup.to_string_lossy().into_owned(),
            size: contents.len() as u64,
            sha256: hex(&Sha256::digest(&contents)),
        },
    })
    .unwrap();
    let list_path = mirror.join("program.json");
    std::fs::write(&list_path, &list).unwrap();
    std::fs::write(
        mirror.join("program.json.sig"),
        hex(&key.sign(&list).to_bytes()),
    )
    .unwrap();

    let pipe = format!("dsa-test-program-{id}");
    let config = serde_json::json!({
        "kernel": dir.join("missing").join("bzImage"),
        "kernel_process": { "program": dir.join("missing").join("dsa-kernel.exe") },
        "images_dir": dir.join("images"),
        "first_image": {"version": "16.0.1", "android_major": 16, "build": 1},
        "data_dir": dir.join("users"),
        "pipe_name": pipe,
        "pipe_sddl": "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;AU)",
        "log_file": dir.join("logs").join("dsa-hostd.log"),
        "stop_timeout_secs": 5,
        "update": {
            "list_url": mirror.join("hosted-images.json"),
            "program_list_url": list_path,
            "program_dir": dir.join("updates"),
            "trusted_keys": [hex(key.verifying_key().as_bytes())],
        },
    });
    let config_path = dir.join("dsa-hostd.json");
    std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    let name = format!("dsa-test-program-{id}");
    let bin_path = format!(
        "\"{}\" service \"{}\"",
        env!("CARGO_BIN_EXE_dsa-hostd"),
        config_path.display()
    );
    let _service = create_service(&name, &bin_path);
    sc(&["start", &name]);

    let mut connector = NamedPipeConnector { name: pipe };
    let mut starts = ServiceStartWatch::new(&name);
    let mut client = connect_when_there(
        &mut connector,
        &mut starts,
        "the service's pipe",
        Duration::from_secs(20),
        Duration::from_secs(5),
    );
    // The failure comes to the user's desktop as an alert, raised after its notice is set.
    // Nothing else watches this user's notifications: their Android never starts here, so
    // no window manager is started for them.
    let mut alerts = connect_when_there(
        &mut connector,
        &mut starts,
        "the service's pipe",
        Duration::from_secs(20),
        Duration::from_secs(5),
    )
    .watch_notifications()
    .expect("watch the notifications");

    let update = client
        .update_program(Duration::from_secs(120))
        .expect("dsa update");
    assert_eq!(
        update.installing.as_deref(),
        Some("9.9.9"),
        "{}",
        update.detail
    );
    let downloaded = dir.join("updates").join("9.9.9").join("setup-9.9.9.exe");
    assert!(
        downloaded.exists(),
        "{} was downloaded",
        downloaded.display()
    );
    let status = client.status().unwrap();
    assert!(
        status
            .last_reason
            .as_deref()
            .is_some_and(|why| why.contains("being installed")),
        "{status:?}"
    );

    // The service waits a minute after setup ends before it counts the update as failed.
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for the failure alert");
        if let Some(NotificationEvent::Posted(posted)) =
            alerts.next(left).expect("the watch of the notifications")
        {
            if matches!(
                UpdateAlert::parse_key(&posted.key),
                Some((Subject::Program, AlertKind::Failed, "9.9.9"))
            ) {
                break;
            }
        }
    }
    let notice = client.status().unwrap().update_notice.unwrap_or_default();
    eprintln!("the service told the user: {notice}");
    assert!(notice.contains("updating DSA to 9.9.9 failed"), "{notice}");
    assert!(notice.contains("exit code 1"), "{notice}");
    assert!(
        notice.contains(&format!(
            "DSA {} is still installed",
            dsa_host_windows::VERSION
        )),
        "{notice}"
    );
    let log = dir.join("logs").join("setup-9.9.9.log");
    assert!(notice.contains(&log.display().to_string()), "{notice}");
    // Android may start again.
    let status = client.status().unwrap();
    assert!(!status
        .last_reason
        .unwrap_or_default()
        .contains("being installed"));
}

#[test]
fn nfr5_service_keeps_running_when_update_store_has_bad_file() {
    use dsa_host_windows::host_config::HostConfig;

    let id = std::process::id();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("bad-store-{id}"));
    let _ = std::fs::remove_dir_all(&dir);
    let images = dir.join("images");
    std::fs::create_dir_all(&images).unwrap();
    // A corrupted state file that cannot be parsed as JSON.
    std::fs::write(images.join("state.json"), b"{ invalid json").unwrap();

    let pipe = format!("dsa-test-bad-store-{id}");
    let config = HostConfig::parse(
        &serde_json::json!({
            "kernel": dir.join("missing").join("bzImage"),
            "images_dir": images,
            "first_image": {"version": "16.0.1", "android_major": 16, "build": 1},
            "data_dir": dir.join("users"),
            "pipe_name": pipe,
            "pipe_sddl": "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;AU)",
            "log_file": dir.join("dsa-hostd.log"),
            "connect_timeout_secs": 5,
            "keep_window_manager": false,
            "stop_timeout_secs": 5,
        })
        .to_string(),
    )
    .unwrap();

    let stop = dsa_transport::Stop::new();
    let stop_serve = stop.clone();
    let mut listens = BodyListens::new();
    let server =
        std::thread::spawn(move || dsa_host_windows::service::serve(config, "test", stop_serve));

    let mut connector = NamedPipeConnector { name: pipe };
    let mut client = connect_when_there(
        &mut connector,
        &mut listens,
        "the pipe to appear",
        Duration::from_secs(10),
        Duration::from_secs(1),
    );
    use dsa_host_core::host_api::ClientError;
    match client.status() {
        Ok(status) => assert_eq!(status.state, SessionState::Stopped),
        Err(ClientError::Service { .. }) => {}
        Err(other) => panic!("expected status or service error, got {other:?}"),
    }

    stop.stop();
    let res = server.join().unwrap();
    assert!(res.is_ok());
}
