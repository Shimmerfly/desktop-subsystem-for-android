//! Updates as the service runs them: the check, and the trial boot through a real session.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::host_api::UserAndroid;
use dsa_host_core::session::{GuestLauncher, Session, SessionConfig, SessionState};
use dsa_host_core::start_failure::{host_problem_reason, FailureSide};
use dsa_host_core::ui_language::UiLanguage;
use dsa_host_core::update::manifest::{self, FileEntry, ImageEntry, Manifest, FORMAT};
use dsa_host_core::update::policy::InstalledImage;
use dsa_host_core::update::program::ReleaseChannel;
use dsa_host_core::update::service::{
    check, check_reporting, next_image_check, CheckNow, Download, StoreVersions, UpdateNotices,
    UpdatingAndroid,
};
use dsa_host_core::update::store::{Fetch, ImageStore};
use dsa_host_core::update::versions::{AndroidVersions, Channel};
use dsa_host_core::update::UpdateError;
use dsa_protocol::auth::BootSecret;
use dsa_protocol::control::Role;
use dsa_protocol::handshake::{guest_connect, local_hello};
use dsa_transport::memory;
use dsa_transport::Connector;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

const WAIT: Duration = Duration::from_secs(10);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn key() -> SigningKey {
    SigningKey::from_bytes(&[3; 32])
}

fn trusted() -> Vec<ed25519_dalek::VerifyingKey> {
    vec![manifest::parse_key(&hex(key().verifying_key().as_bytes())).unwrap()]
}

struct MemoryFetch(HashMap<String, Vec<u8>>);

impl Fetch for MemoryFetch {
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
        let bytes = self.0.get(url).ok_or_else(|| format!("{url}: HTTP 404"))?;
        out.write_all(bytes).map_err(|e| e.to_string())?;
        Ok(bytes.len() as u64)
    }
}

/// A server with a signed list offering `images` (version, major, build).
fn server(supported: &[u32], images: &[(&str, u32, u64)], signer: &SigningKey) -> MemoryFetch {
    let mut files = HashMap::new();
    let entries = images
        .iter()
        .map(|(version, major, build)| {
            let contents = format!("image {version}").into_bytes();
            let url = format!("mem://images/{version}/system.vhdx");
            let entry = ImageEntry {
                version: version.to_string(),
                android_major: *major,
                build: *build,
                files: vec![FileEntry {
                    name: "system.vhdx".into(),
                    url: url.clone(),
                    size: contents.len() as u64,
                    sha256: hex(&Sha256::digest(&contents)),
                }],
            };
            files.insert(url, contents);
            entry
        })
        .collect();
    let list = serde_json::to_vec(&Manifest {
        format: FORMAT,
        supported_majors: supported.to_vec(),
        images: entries,
    })
    .unwrap();
    files.insert(
        "mem://list.json.sig".into(),
        hex(&signer.sign(&list).to_bytes()).into_bytes(),
    );
    files.insert("mem://list.json".into(), list);
    MemoryFetch(files)
}

fn first() -> InstalledImage {
    InstalledImage {
        version: "16.0.1".into(),
        android_major: 16,
        build: 1,
    }
}

fn fresh_store() -> Arc<ImageStore> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "update-service-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("images/16.0.1")).unwrap();
    let store = ImageStore::open(&root, &first()).unwrap();
    // The installed image has started under this host before, so a trial can go back to it.
    store
        .record_schema("16.0.1", dsa_protocol::SCHEMA_HASH_HEX)
        .unwrap();
    Arc::new(store)
}

/// A store as an installer without a bundled image leaves it: the first image is only a
/// name, `none`, with no folder, so the first check downloads a real one.
fn store_without_an_image() -> Arc<ImageStore> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "update-service-none-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    let none = InstalledImage {
        version: "none".into(),
        android_major: 0,
        build: 0,
    };
    Arc::new(ImageStore::open(&root, &none).unwrap())
}

#[test]
fn fr14_a_check_downloads_the_newer_image_and_tells_the_user() {
    let store = fresh_store();
    let fetch = server(&[16], &[("16.0.2", 16, 2)], &key());
    let notice = check(&store, &fetch, "mem://list.json", &trusted()).unwrap();
    assert_eq!(
        notice.as_deref(),
        Some("Android 16.0.2 is downloaded and will be used the next time Android starts")
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(state.on_trial);
    // Nothing more happens until the new image has had its first boot.
    assert_eq!(
        check(&store, &fetch, "mem://list.json", &trusted()).unwrap(),
        None
    );
}

#[test]
fn fr14_a_list_signed_by_someone_else_changes_nothing() {
    let store = fresh_store();
    let fetch = server(
        &[16],
        &[("16.0.2", 16, 2)],
        &SigningKey::from_bytes(&[4; 32]),
    );
    let error = check(&store, &fetch, "mem://list.json", &trusted()).unwrap_err();
    assert!(matches!(error, UpdateError::BadSignature(_)), "{error}");
    assert_eq!(store.state().unwrap().current, first());
}

#[test]
fn fr14_the_user_is_told_when_their_version_lost_support() {
    let store = fresh_store();
    let fetch = server(&[17, 18], &[], &key());
    let notice = check(&store, &fetch, "mem://list.json", &trusted())
        .unwrap()
        .unwrap();
    assert!(notice.contains("no longer supported"), "{notice}");
}

/// Rung after a fake launcher starts a guest, at each change of the sessions' state
/// ([`watched`]), and after each update notice and the end of each trial and rollback
/// ([`watched_notices`], [`watched_rollback`]). Shared by the tests of this file, which only
/// makes a wait look once more than it needs to.
fn changed() -> &'static dsa_host_core::queue::Bell {
    static CHANGED: std::sync::OnceLock<dsa_host_core::queue::Bell> = std::sync::OnceLock::new();
    CHANGED.get_or_init(dsa_host_core::queue::Bell::new)
}

/// `session`, which rings [`changed`] at each change of its state.
fn watched(session: Session) -> Session {
    session.ring_on_change(changed());
    session
}

/// Update notices that ring [`changed`] when one is set, when an alert is raised and when a
/// trial is over.
fn watched_notices() -> Arc<UpdateNotices> {
    let notices = Arc::new(UpdateNotices::default());
    notices.ring_on_change(changed());
    notices.alerts().ring_on(changed());
    notices
}

/// An image restart that rings [`changed`] when its question or news changes.
fn watched_restart() -> Arc<dsa_host_core::update::restart::ImageRestart> {
    let restart = Arc::new(dsa_host_core::update::restart::ImageRestart::default());
    restart.ring_on(changed());
    restart
}

/// A rollback that rings [`changed`] as it begins and ends.
fn watched_rollback() -> Arc<dsa_host_core::update::service::Rollback> {
    let rollback = Arc::new(dsa_host_core::update::service::Rollback::default());
    rollback.ring_on(changed());
    rollback
}

/// Waits until `done`, looking again each time [`changed`] rings; fails with `what` after
/// `limit`.
fn wait_on_changes(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    // A ring counted after the look makes the wait return at once, so nothing is missed.
    let mut seen = 0;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        changed().wait_until(&mut seen, Some(deadline));
    }
}

/// Starts whatever image the store calls current; images in `broken` do not start.
struct StoreLauncher {
    store: Arc<ImageStore>,
    broken: Vec<String>,
    /// What its console shows: the agent was refused because of the disk's signing keys.
    other_keys: bool,
    /// Its failed starts are the host's: the guest never ran.
    host_refuses: bool,
    /// The running boot's secret, which the agent answers the host's challenge with.
    secret: Arc<Mutex<Option<BootSecret>>>,
    /// The images it started, in order.
    boots: Arc<Mutex<Vec<String>>>,
}

impl GuestLauncher for StoreLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        *self.secret.lock().unwrap() = Some(secret.clone());
        if let Ok(state) = self.store.state() {
            self.boots.lock().unwrap().push(state.current.version);
        }
        changed().ring();
        let current = self.store.state().map_err(|e| e.to_string())?.current;
        if !self.store.image_dir(&current.version).is_dir() {
            return Err(format!(
                "booted {}, which has no image files",
                current.version
            ));
        }
        if self.broken.contains(&current.version) {
            return Err(format!("{} does not boot", current.version));
        }
        Ok(())
    }
    fn stop(&mut self, _: Duration) -> Result<(), String> {
        Ok(())
    }
    fn agent_refused_for_keys(&mut self) -> bool {
        self.other_keys
    }
    fn failure_side(&mut self) -> FailureSide {
        if self.host_refuses {
            FailureSide::Host
        } else {
            FailureSide::Guest
        }
    }
}

/// A session over the store, with an agent that connects whenever the guest is up.
fn updating_android(
    store: &Arc<ImageStore>,
    broken: &[&str],
) -> (UpdatingAndroid, Arc<AtomicBool>) {
    updating_android_on(store, broken, false)
}

/// [`updating_android`] on a host that refuses to run the broken images when `host_refuses`.
fn updating_android_on(
    store: &Arc<ImageStore>,
    broken: &[&str],
    host_refuses: bool,
) -> (UpdatingAndroid, Arc<AtomicBool>) {
    let (listener, connector) = memory::pair();
    let secret = Arc::new(Mutex::new(None));
    let session = Arc::new(watched(Session::new(
        StoreLauncher {
            store: Arc::clone(store),
            broken: broken.iter().map(|b| b.to_string()).collect(),
            other_keys: false,
            host_refuses,
            secret: Arc::clone(&secret),
            boots: Default::default(),
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    )));
    let done = agent_for(&session, connector, secret);
    (
        UpdatingAndroid {
            session,
            store: Arc::clone(store),
            notices: watched_notices(),
            boot_timeout: Duration::from_secs(5),
            trial_running: Arc::new(AtomicBool::new(false)),
            rollback: watched_rollback(),
            image_restart: watched_restart(),
            check_now: Default::default(),
        },
        done,
    )
}

/// An agent that connects through `connector` with the boot's secret (set in `secret` by the
/// launcher) whenever `session`'s guest is up, until the flag it returns is set.
fn agent_for(
    session: &Arc<Session>,
    connector: impl Connector + 'static,
    secret: Arc<Mutex<Option<BootSecret>>>,
) -> Arc<AtomicBool> {
    let done = Arc::new(AtomicBool::new(false));
    let finished = Arc::clone(&done);
    let watched = Arc::clone(session);
    thread::spawn(move || {
        let mut connector = connector;
        // Looked at again each time the session's state changes or the launcher starts a boot.
        let mut seen = 0;
        while !finished.load(Ordering::Relaxed) {
            let boot_secret = secret.lock().unwrap().clone();
            if let (SessionState::Starting, Some(boot_secret)) = (watched.state(), boot_secret) {
                // A real agent takes a while; long enough for a test to act during the boot.
                thread::sleep(Duration::from_millis(300));
                if let Ok(mut agent) = connector.connect(WAIT) {
                    let _ = guest_connect(
                        &mut *agent,
                        &local_hello(Role::Guest, "agent"),
                        &boot_secret,
                        WAIT,
                    );
                    let _ = agent.send(&dsa_protocol::encode(&dsa_protocol::control::Envelope {
                        body: Some(dsa_protocol::control::envelope::Body::GuestBoot(
                            dsa_protocol::control::GuestBoot {
                                boot_completed: true,
                                agent_connected: true,
                            },
                        )),
                    }));
                    // Held until this boot ends, and no longer: the next boot needs a new one.
                    watched.wait_for(SessionState::Active, Duration::from_secs(1));
                    while watched.state() == SessionState::Active
                        && !finished.load(Ordering::Relaxed)
                    {
                        changed().wait(&mut seen);
                    }
                    // The next boot may have begun meanwhile: looked at at once.
                    continue;
                }
            }
            changed().wait(&mut seen);
        }
    });
    done
}

fn wait_for_notice(android: &UpdatingAndroid) -> String {
    let mut notice = None;
    wait_on_changes("no notice", Duration::from_secs(30), || {
        notice = android.update_notice();
        notice.is_some()
    });
    notice.expect("no notice")
}

#[test]
fn fr14_a_new_image_that_boots_is_kept_and_the_user_told() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, done) = updating_android(&store, &[]);
    android.start();
    assert_eq!(wait_for_notice(&android), "Android was updated to 16.0.2");
    assert_eq!(android.state(), SessionState::Active);
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(!state.on_trial);
    done.store(true, Ordering::Relaxed);
}

#[test]
fn fr14_a_new_image_that_does_not_boot_is_undone_and_the_session_started_again() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, done) = updating_android(&store, &["16.0.2"]);
    android.start();
    let notice = wait_for_notice(&android);
    assert!(
        notice.starts_with("Android 16.0.2 did not start")
            && notice.contains("Android 16.0.1 is in use again")
            && notice.contains("Android 16.0.2 is not tried again"),
        "{notice}"
    );
    assert!(
        android.session.wait_for(SessionState::Active, WAIT),
        "the session is running again"
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert_eq!(state.failed, ["16.0.2"]);
    done.store(true, Ordering::Relaxed);
}

#[test]
fn fr14_a_host_side_start_failure_does_not_blame_the_image() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, done) = updating_android_on(&store, &["16.0.2"], true);
    android.start();
    let notice = wait_for_notice(&android);
    assert!(notice.contains("16.0.2 is kept on trial"), "{notice}");
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2", "not rolled back");
    assert!(state.on_trial, "still on trial");
    assert!(state.failed.is_empty(), "not marked as failed");
    assert_eq!(android.session.state(), SessionState::Stopped);
    let reason = UserAndroid::last_reason(&android).unwrap();
    assert_eq!(
        host_problem_reason(&reason),
        Some("16.0.2 does not boot"),
        "the status says it is a host problem, with its reason: {reason}"
    );
    done.store(true, Ordering::Relaxed);
}

/// A guest whose VM ends while Android boots, as the platform reports it: `host_ended_it` when
/// the host ended it (Hyper-V's VM worker died, crosvm was killed, the Virtualization framework
/// stopped it with an error), the guest's own end otherwise.
struct VmEndsDuringBoot {
    store: Arc<ImageStore>,
    host_ended_it: bool,
    /// The images it started, in order.
    boots: Arc<Mutex<Vec<String>>>,
}

impl GuestLauncher for VmEndsDuringBoot {
    fn start(&mut self, _: &BootSecret) -> Result<(), String> {
        let current = self.store.state().map_err(|e| e.to_string())?.current;
        self.boots.lock().unwrap().push(current.version);
        Ok(())
    }
    fn stop(&mut self, _: Duration) -> Result<(), String> {
        Ok(())
    }
    fn exited(&mut self) -> Option<String> {
        Some(if self.host_ended_it {
            "Hyper-V's VM worker process ended unexpectedly, and the Android VM with it".into()
        } else {
            "the Android VM exited by itself".into()
        })
    }
    fn failure_side(&mut self) -> FailureSide {
        FailureSide::from_ended_vm(self.host_ended_it, Some(true))
    }
}

/// A user's Android over `store` whose every boot ends as [`VmEndsDuringBoot`] says.
fn android_whose_vm_ends(
    store: &Arc<ImageStore>,
    host_ended_it: bool,
) -> (UpdatingAndroid, Arc<Mutex<Vec<String>>>) {
    let boots = Arc::new(Mutex::new(Vec::new()));
    let (listener, _connector) = memory::pair();
    let session = Arc::new(watched(Session::new(
        VmEndsDuringBoot {
            store: Arc::clone(store),
            host_ended_it,
            boots: Arc::clone(&boots),
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    )));
    (
        UpdatingAndroid {
            session,
            store: Arc::clone(store),
            notices: watched_notices(),
            boot_timeout: Duration::from_secs(5),
            trial_running: Arc::new(AtomicBool::new(false)),
            rollback: watched_rollback(),
            image_restart: watched_restart(),
            check_now: Default::default(),
        },
        boots,
    )
}

#[test]
fn fr14_nfr5_a_trial_the_vm_worker_ended_stays_open_and_the_next_start_tries_the_same_image() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, boots) = android_whose_vm_ends(&store, true);
    android.start();
    let notice = wait_for_notice(&android);
    assert!(notice.contains("16.0.2 is kept on trial"), "{notice}");
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2", "not rolled back");
    assert!(state.on_trial, "still on trial");
    assert!(state.failed.is_empty(), "not marked as failed");
    let reason = UserAndroid::last_reason(&android).unwrap();
    assert!(
        host_problem_reason(&reason).is_some_and(|why| why.contains("VM worker")),
        "the status says it is a host problem, with its reason: {reason}"
    );

    // The next start tries the same image again, on trial.
    wait_on_changes("the trial did not end", WAIT, || {
        !android.trial_running.load(Ordering::SeqCst)
    });
    android.start();
    wait_on_changes("no second start", WAIT, || boots.lock().unwrap().len() >= 2);
    assert_eq!(*boots.lock().unwrap(), ["16.0.2", "16.0.2"]);
}

#[test]
fn fr14_a_trial_whose_guest_ended_by_itself_still_goes_back() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, _) = android_whose_vm_ends(&store, false);
    android.start();
    let notice = wait_for_notice(&android);
    assert!(
        notice.starts_with("Android 16.0.2 did not start")
            && notice.contains("Android 16.0.1 is in use again"),
        "{notice}"
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert_eq!(state.failed, ["16.0.2"]);
}

#[test]
fn fr14_a_stop_asked_for_during_the_rollback_does_not_cancel_it() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, done) = updating_android(&store, &["16.0.2"]);
    android.start();
    wait_on_changes("no rollback began", WAIT, || android.rollback.running());
    // What `dsa start --wait` reads meanwhile: Android is still starting, and why.
    assert_eq!(android.state(), SessionState::Starting);
    let problem = android.problem().unwrap_or_default();
    assert!(
        problem.contains("going back to the previous one"),
        "{problem}"
    );
    // `dsa stop`, or a restart from the tray, in the middle of the rollback.
    android.stop();

    let notice = wait_for_notice(&android);
    assert!(
        notice.contains("Android 16.0.1 is in use again") && !notice.contains("failed too"),
        "{notice}"
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert!(!state.on_trial);
    assert_eq!(state.failed, ["16.0.2"]);
    // The stop is made once the previous image has booted.
    assert!(
        android.session.wait_for(SessionState::Stopped, WAIT),
        "the stop asked for is made after the rollback"
    );
    // And the next start boots the previous image plainly.
    android.start();
    assert!(android.session.wait_for(SessionState::Active, WAIT));
    done.store(true, Ordering::Relaxed);
}

#[test]
fn fr14_a_new_image_whose_agent_never_connects_is_given_up_within_bounded_time() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (listener, mut connector) = memory::pair();
    let secret = Arc::new(Mutex::new(None));
    let session = Arc::new(watched(Session::new(
        StoreLauncher {
            store: Arc::clone(&store),
            broken: Vec::new(),
            other_keys: false,
            host_refuses: false,
            secret: Arc::clone(&secret),
            boots: Default::default(),
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            agent_timeout: Duration::from_millis(100),
            ..SessionConfig::default()
        },
    )));
    let android = UpdatingAndroid {
        session,
        store: Arc::clone(&store),
        notices: watched_notices(),
        // Far longer than the test waits: the agent's own deadline is what ends the trial.
        boot_timeout: Duration::from_secs(600),
        trial_running: Arc::new(AtomicBool::new(false)),
        rollback: watched_rollback(),
        image_restart: watched_restart(),
        check_now: Default::default(),
    };
    let began = Instant::now();
    android.start();

    // Each boot's daemon reports Android booted; only the previous image's agent connects.
    let mut last = None;
    for agent_connected in [false, true] {
        let mut started = None;
        wait_on_changes("the guest was not started", WAIT, || {
            started = secret
                .lock()
                .unwrap()
                .clone()
                .filter(|current| last.as_ref() != Some(current));
            started.is_some()
        });
        let boot_secret = started.expect("the guest was not started");
        last = Some(boot_secret.clone());
        let mut daemon = connector.connect(WAIT).unwrap();
        guest_connect(
            &mut *daemon,
            &local_hello(Role::Guest, "daemon"),
            &boot_secret,
            WAIT,
        )
        .unwrap();
        daemon
            .send(&dsa_protocol::encode(&dsa_protocol::control::Envelope {
                body: Some(dsa_protocol::control::envelope::Body::GuestBoot(
                    dsa_protocol::control::GuestBoot {
                        boot_completed: true,
                        agent_connected,
                    },
                )),
            }))
            .unwrap();
        if agent_connected {
            let notice = wait_for_notice(&android);
            assert!(
                notice.starts_with("Android 16.0.2 did not start")
                    && notice.contains("agent has not reached the control channel")
                    && notice.contains("Android 16.0.1 is in use again"),
                "{notice}"
            );
            assert!(android.session.wait_for(SessionState::Active, WAIT));
        }
        // Held until the boot ends, as a connection is.
        std::mem::forget(daemon);
    }
    assert!(
        began.elapsed() < Duration::from_secs(60),
        "the trial took {:?}",
        began.elapsed()
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert_eq!(state.failed, ["16.0.2"]);
}

#[test]
fn fr14_a_new_image_on_a_disk_from_other_keys_is_neither_blamed_nor_kept() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (listener, mut connector) = memory::pair();
    let secret = Arc::new(Mutex::new(None));
    let session = Arc::new(watched(Session::new(
        StoreLauncher {
            store: Arc::clone(&store),
            broken: Vec::new(),
            other_keys: true,
            host_refuses: false,
            secret: Arc::clone(&secret),
            boots: Default::default(),
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            agent_timeout: Duration::from_millis(100),
            ..SessionConfig::default()
        },
    )));
    let android = UpdatingAndroid {
        session,
        store: Arc::clone(&store),
        notices: watched_notices(),
        boot_timeout: WAIT,
        trial_running: Arc::new(AtomicBool::new(false)),
        rollback: watched_rollback(),
        image_restart: watched_restart(),
        check_now: Default::default(),
    };
    android.start();

    let mut started = None;
    wait_on_changes("the guest was never started", WAIT, || {
        started = secret.lock().unwrap().clone();
        started.is_some()
    });
    let boot_secret = started.expect("the guest was never started");
    let mut daemon = connector.connect(WAIT).unwrap();
    guest_connect(
        &mut *daemon,
        &local_hello(Role::Guest, "daemon"),
        &boot_secret,
        WAIT,
    )
    .unwrap();
    daemon
        .send(&dsa_protocol::encode(&dsa_protocol::control::Envelope {
            body: Some(dsa_protocol::control::envelope::Body::GuestBoot(
                dsa_protocol::control::GuestBoot {
                    boot_completed: true,
                    agent_connected: false,
                },
            )),
        }))
        .unwrap();

    let notice = wait_for_notice(&android);
    assert!(notice.contains("16.0.2 is kept on trial"), "{notice}");
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2", "not rolled back");
    assert!(state.on_trial, "not kept either");
    assert!(state.failed.is_empty(), "not marked as failed");
    assert_eq!(
        android.session.state(),
        SessionState::Stalled,
        "the user's Android keeps running, with the problem to read"
    );
}

/// A user's Android over `store` whose guest's daemon the test plays, followed as the
/// service follows it. The daemon's console says the agent was refused for the disk's signing
/// keys, so a trial that does not get ready is undecided rather than undone.
fn undecided_android(
    store: &Arc<ImageStore>,
) -> (
    Arc<UpdatingAndroid>,
    memory::MemoryConnector,
    Arc<Mutex<Option<BootSecret>>>,
) {
    let (listener, connector) = memory::pair();
    let secret = Arc::new(Mutex::new(None));
    let session = Arc::new(watched(Session::new(
        StoreLauncher {
            store: Arc::clone(store),
            broken: Vec::new(),
            other_keys: true,
            host_refuses: false,
            secret: Arc::clone(&secret),
            boots: Default::default(),
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            agent_timeout: Duration::from_millis(100),
            ..SessionConfig::default()
        },
    )));
    let android = Arc::new(UpdatingAndroid {
        session,
        store: Arc::clone(store),
        notices: watched_notices(),
        boot_timeout: WAIT,
        trial_running: Arc::new(AtomicBool::new(false)),
        rollback: watched_rollback(),
        image_restart: watched_restart(),
        check_now: Default::default(),
    });
    dsa_host_core::update::service::follow_waiting_image(&android, Duration::from_millis(50));
    (android, connector, secret)
}

/// Plays the daemon of the boot after `last`: it connects with that boot's secret and says
/// Android finished booting, and whether the agent connected. Returns the connection, which
/// is held as long as the boot lasts, and the boot's secret.
fn daemon_of_next_boot(
    connector: &mut memory::MemoryConnector,
    secret: &Mutex<Option<BootSecret>>,
    last: Option<&BootSecret>,
    agent_connected: bool,
) -> (Box<dyn dsa_transport::Connection>, BootSecret) {
    let mut started = None;
    wait_on_changes("the guest was not started", WAIT, || {
        started = secret
            .lock()
            .unwrap()
            .clone()
            .filter(|current| last != Some(current));
        started.is_some()
    });
    let boot_secret = started.expect("the guest was not started");
    let mut daemon = connector.connect(WAIT).unwrap();
    guest_connect(
        &mut *daemon,
        &local_hello(Role::Guest, "daemon"),
        &boot_secret,
        WAIT,
    )
    .unwrap();
    say_booted(&mut *daemon, agent_connected);
    (daemon, boot_secret)
}

fn say_booted(daemon: &mut dyn dsa_transport::Connection, agent_connected: bool) {
    daemon
        .send(&dsa_protocol::encode(&dsa_protocol::control::Envelope {
            body: Some(dsa_protocol::control::envelope::Body::GuestBoot(
                dsa_protocol::control::GuestBoot {
                    boot_completed: true,
                    agent_connected,
                },
            )),
        }))
        .unwrap();
}

#[test]
fn fr14_a_refusal_of_the_image_from_before_an_update_reads_as_a_step_of_the_update() {
    let store = fresh_store();
    let (android, mut connector, secret) = undecided_android(&store);
    android.start();

    // The image from before the update boots against the updated host, which refuses its
    // daemon for another protocol definition.
    let mut started = None;
    wait_on_changes("the guest was never started", WAIT, || {
        started = secret.lock().unwrap().clone();
        started.is_some()
    });
    let boot_secret = started.expect("the guest was never started");
    let mut daemon = connector.connect(WAIT).unwrap();
    let mut hello = local_hello(Role::Guest, "dsa-channeld old");
    hello.schema_hash = vec![0x5a; 32];
    let _ = guest_connect(&mut *daemon, &hello, &boot_secret, WAIT);
    assert!(android.session.wait_for(SessionState::Stopped, WAIT));

    // With no newer image yet, it is a mismatch to act on, said in plain words.
    let reason = android.last_reason().expect("a reason");
    assert!(
        reason.starts_with("Android's image was made for another release of DSA"),
        "{reason}"
    );
    assert!(reason.contains("dsa update"), "{reason}");

    // The updated image arrives: the refusal was a step of the update.
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let reason = android.last_reason().expect("a reason");
    let first = reason.lines().next().unwrap_or_default();
    assert!(
        first.starts_with("during the update, Android 16.0.1"),
        "{reason}"
    );
    assert!(first.contains("is resolved"), "{reason}");
    assert!(first.contains("starts from 16.0.2 next"), "{reason}");
    assert!(!first.contains("control.proto"), "{reason}");
}

fn alert_keys(android: &UpdatingAndroid) -> Vec<String> {
    android
        .untold_update_alerts("alice")
        .iter()
        .map(|alert| alert.key())
        .collect()
}

#[test]
fn fr14_an_undecided_trial_image_is_kept_once_android_finishes_starting_from_it() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, mut connector, secret) = undecided_android(&store);
    android.start();
    let (mut daemon, _) = daemon_of_next_boot(&mut connector, &secret, None, false);
    let notice = wait_for_notice(&android);
    assert!(notice.contains("16.0.2 is kept on trial"), "{notice}");
    assert!(store.state().unwrap().on_trial, "undecided so far");

    // The guest the trial left running gets ready later: its agent connects. No trial runs
    // any more, and the boot still keeps the image.
    say_booted(&mut *daemon, true);
    assert!(android.session.wait_for(SessionState::Active, WAIT));
    wait_until("the image is kept", || !store.state().unwrap().on_trial);
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert_eq!(state.previous.map(|p| p.version).as_deref(), Some("16.0.1"));
    assert!(state.failed.is_empty());
    wait_until("the user is told", || {
        android.update_notice().as_deref() == Some("Android was updated to 16.0.2")
    });
    assert_eq!(alert_keys(&android), ["dsa:update:android:applied:16.0.2"]);
    drop(daemon);
}

#[test]
fn fr14_a_trial_image_booted_without_a_trial_is_kept_once_android_finishes_starting() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, mut connector, secret) = undecided_android(&store);
    android.start();
    let (daemon, first_boot) = daemon_of_next_boot(&mut connector, &secret, None, false);
    let notice = wait_for_notice(&android);
    assert!(notice.contains("16.0.2 is kept on trial"), "{notice}");

    // The guest stops, and the session is started again without the updating Android, as
    // a host tool or a request for Android's files starts it: no trial runs for this boot.
    android.session.stop();
    assert!(android.session.wait_for(SessionState::Stopped, WAIT));
    drop(daemon);
    android.session.start();
    let (daemon, _) = daemon_of_next_boot(&mut connector, &secret, Some(&first_boot), true);
    assert!(android.session.wait_for(SessionState::Active, WAIT));
    wait_until("the image is kept", || !store.state().unwrap().on_trial);
    assert_eq!(store.state().unwrap().current.version, "16.0.2");
    wait_until("the user is told", || {
        android.update_notice().as_deref() == Some("Android was updated to 16.0.2")
    });
    assert_eq!(alert_keys(&android), ["dsa:update:android:applied:16.0.2"]);
    drop(daemon);
}

#[test]
fn fr14_a_finished_boot_of_an_image_not_on_trial_changes_nothing() {
    // Android runs the kept image, and a new one is downloaded meanwhile: a boot that
    // completes is of the old image, and says nothing about the new one.
    let store = fresh_store();
    let (android, boots, done) = dozing_android(&store);
    android.image_auto_restart(false);
    android.start();
    assert!(android.session.wait_for(SessionState::Dozing, WAIT));
    let before = store.state().unwrap();
    assert!(!before.on_trial);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        store.state().unwrap(),
        before,
        "a kept image stays as it is"
    );
    assert_eq!(android.update_notice(), None);
    assert!(alert_keys(&android).is_empty());

    download_new_image(&store, &android);
    // The user is told the new image is ready; then nothing keeps it while it has not booted.
    wait_until("the new image to be told ready", || {
        alert_keys(&android) == ["dsa:update:android:ready:16.0.2"]
    });
    thread::sleep(Duration::from_millis(500));
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(
        state.on_trial,
        "the new image has not booted, so it is not kept"
    );
    assert!(
        store.has_image("16.0.1"),
        "the previous image is not removed"
    );
    assert_eq!(*boots.lock().unwrap(), ["16.0.1"]);
    assert_eq!(alert_keys(&android), ["dsa:update:android:ready:16.0.2"]);
    done.store(true, Ordering::Relaxed);
}

#[test]
fn fr14_a_trial_image_that_does_not_boot_is_still_undone_while_boots_are_followed() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, done) = updating_android(&store, &["16.0.2"]);
    let android = Arc::new(android);
    dsa_host_core::update::service::follow_waiting_image(&android, Duration::from_millis(10));
    android.start();
    let notice = wait_for_notice(&android);
    assert!(
        notice.starts_with("Android 16.0.2 did not start")
            && notice.contains("Android 16.0.1 is in use again"),
        "{notice}"
    );
    assert!(android.session.wait_for(SessionState::Active, WAIT));
    thread::sleep(Duration::from_millis(200));
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert!(!state.on_trial);
    assert_eq!(state.failed, ["16.0.2"]);
    assert_eq!(
        android.update_notice(),
        Some(notice),
        "the previous image booting is not taken for the new one"
    );
    done.store(true, Ordering::Relaxed);
}

#[test]
fn fr14_a_check_says_which_image_it_downloads_before_it_starts() {
    let store = store_without_an_image();
    let fetch = server(&[16], &[("16.0.2", 16, 2)], &key());
    let mut announced = Vec::new();
    check_reporting(
        &store,
        &fetch,
        "mem://list.json",
        &trusted(),
        &mut |download: &Download| {
            if download.done == 0 {
                assert!(
                    !store.image_dir(&download.image.version).exists(),
                    "announced after the download"
                );
                announced.push(download.image.version.clone());
            }
        },
    )
    .unwrap();
    assert_eq!(announced, ["16.0.2"]);
    // Up to date: nothing to announce.
    store.confirm().unwrap();
    check_reporting(
        &store,
        &fetch,
        "mem://list.json",
        &trusted(),
        &mut |download: &Download| {
            panic!(
                "announced {} with nothing to download",
                download.image.version
            )
        },
    )
    .unwrap();
}

#[test]
fn fr14_a_download_reports_its_progress_up_to_the_whole_size() {
    let store = store_without_an_image();
    let fetch = server(&[16], &[("16.0.2", 16, 2)], &key());
    let mut seen = Vec::new();
    check_reporting(
        &store,
        &fetch,
        "mem://list.json",
        &trusted(),
        &mut |download: &Download| seen.push((download.done, download.total)),
    )
    .unwrap();
    let total = "image 16.0.2".len() as u64;
    assert_eq!(
        seen.first(),
        Some(&(0, total)),
        "starts at nothing: {seen:?}"
    );
    assert_eq!(
        seen.last(),
        Some(&(total, total)),
        "ends at the whole size: {seen:?}"
    );
    assert!(
        seen.windows(2).all(|pair| pair[0].0 <= pair[1].0),
        "never goes backwards: {seen:?}"
    );
}

#[test]
fn fr14_a_download_notice_says_how_far_it_has_got() {
    let image = ImageEntry {
        version: "17.0.0-1".into(),
        android_major: 17,
        build: 1,
        files: Vec::new(),
    };
    let notice = |done, total| {
        Download {
            image: &image,
            done,
            total,
        }
        .notice()
    };
    assert_eq!(
        notice(0, 1_800_000_000),
        "downloading Android 17.0.0-1: 0% (0 of 1.8 GB)"
    );
    assert_eq!(
        notice(450_000_000, 1_800_000_000),
        "downloading Android 17.0.0-1: 25% (0.45 of 1.8 GB)"
    );
    assert_eq!(
        notice(1_800_000_000, 1_800_000_000),
        "downloading Android 17.0.0-1: 100% (1.8 of 1.8 GB)"
    );
}

#[test]
fn fr14_starting_before_any_image_is_downloaded_says_so_and_boots_nothing() {
    let store = store_without_an_image();
    let (android, done) = updating_android(&store, &[]);
    android.start();
    assert_eq!(android.state(), SessionState::Stopped);
    let reason = android.last_reason().unwrap_or_default();
    assert!(
        reason.contains("no Android image is installed yet"),
        "{reason}"
    );
    done.store(true, Ordering::Relaxed);
}

#[test]
fn fr14_the_first_image_downloaded_after_installation_boots() {
    let store = store_without_an_image();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, done) = updating_android(&store, &[]);
    android.start();
    assert_eq!(wait_for_notice(&android), "Android 16.0.2 is installed");
    assert!(android.session.wait_for(SessionState::Active, WAIT));
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(!state.on_trial);
    done.store(true, Ordering::Relaxed);
}

#[test]
fn fr14_a_first_image_that_does_not_boot_is_given_up_without_booting_the_placeholder() {
    let store = store_without_an_image();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let (android, done) = updating_android(&store, &["16.0.2"]);
    android.start();
    let notice = wait_for_notice(&android);
    assert!(
        notice.starts_with("Android 16.0.2 did not start") && notice.contains("another image"),
        "{notice}"
    );
    assert_eq!(android.state(), SessionState::Stopped);
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "none");
    assert_eq!(state.failed, ["16.0.2"]);
    // The next check moves on to an image that has not failed.
    let next = check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2), ("16.0.1", 16, 1)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    assert!(next.unwrap_or_default().contains("16.0.1"));
    done.store(true, Ordering::Relaxed);
}

/// Starts a guest whose next start the host refuses, and whose agent never connects
/// otherwise.
struct HostThenSilentGuest {
    refuse_next: Arc<AtomicBool>,
    refused: bool,
}

impl GuestLauncher for HostThenSilentGuest {
    fn start(&mut self, _: &BootSecret) -> Result<(), String> {
        self.refused = self.refuse_next.swap(false, Ordering::SeqCst);
        if self.refused {
            return Err("the hypervisor refused to create the VM".into());
        }
        Ok(())
    }
    fn stop(&mut self, _: Duration) -> Result<(), String> {
        Ok(())
    }
    fn failure_side(&mut self) -> FailureSide {
        if self.refused {
            FailureSide::Host
        } else {
            FailureSide::Guest
        }
    }
}

#[test]
fn fr14_a_host_failure_of_an_earlier_start_does_not_excuse_the_next_trial() {
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let refuse_next = Arc::new(AtomicBool::new(true));
    let (listener, _connector) = memory::pair();
    let session = Arc::new(watched(Session::new(
        HostThenSilentGuest {
            refuse_next: Arc::clone(&refuse_next),
            refused: false,
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: Duration::from_secs(60),
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    )));
    let android = UpdatingAndroid {
        session,
        store: Arc::clone(&store),
        notices: watched_notices(),
        boot_timeout: Duration::from_secs(2),
        trial_running: Arc::new(AtomicBool::new(false)),
        rollback: watched_rollback(),
        image_restart: watched_restart(),
        check_now: Default::default(),
    };
    let wait_for = |what: &str| {
        let mut notice = String::new();
        wait_on_changes(&format!("no {what:?}"), Duration::from_secs(30), || {
            notice = android.update_notice().unwrap_or_default();
            notice.contains(what) && !android.trial_running.load(Ordering::SeqCst)
        });
        notice
    };

    // The host refuses the first start: the image is not to blame.
    android.start();
    wait_for("16.0.2 is kept on trial");
    assert!(store.state().unwrap().failed.is_empty());
    assert!(android.session.wait_for(SessionState::Stopped, WAIT));

    // The next start runs the guest, which never finishes booting: that is the image's, even
    // though the reason the session last stopped for is still the host's refusal.
    android.start();
    let notice = wait_for("16.0.2 did not start");
    assert!(
        notice.contains("Android 16.0.1 is in use again"),
        "{notice}"
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert_eq!(state.failed, ["16.0.2"]);
}

/// A launcher whose every start finds that the image brings no initrd, before any VM is made.
/// It says the host failed, as the Windows launcher does for every start that made no VM: the
/// session must still count the missing file against the image.
struct ImageWithoutInitrd {
    starts: Arc<AtomicU32>,
}

impl GuestLauncher for ImageWithoutInitrd {
    fn start(&mut self, _: &BootSecret) -> Result<(), String> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Err(dsa_host_core::start_failure::no_initrd())
    }
    fn stop(&mut self, _: Duration) -> Result<(), String> {
        Ok(())
    }
    fn failure_side(&mut self) -> FailureSide {
        FailureSide::Host
    }
}

#[test]
fn fr14_a_new_image_without_its_initrd_is_undone_although_no_vm_was_made() {
    // A new image that does not bring its initrd never boots on any computer. Leaving it on
    // trial as a host problem would leave the user with no Android and nothing to fix.
    let store = fresh_store();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let starts = Arc::new(AtomicU32::new(0));
    let (listener, _connector) = memory::pair();
    // Watched, so the wait for the trial's end wakes on this test's own session, notices,
    // rollback and restart, not on another test happening to ring the shared bell.
    let session = Arc::new(watched(Session::new(
        ImageWithoutInitrd {
            starts: Arc::clone(&starts),
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    )));
    let android = UpdatingAndroid {
        session,
        store: Arc::clone(&store),
        notices: watched_notices(),
        boot_timeout: Duration::from_secs(5),
        trial_running: Arc::new(AtomicBool::new(false)),
        rollback: watched_rollback(),
        image_restart: watched_restart(),
        check_now: Default::default(),
    };
    let notice = trial_over(&android);
    assert!(notice.contains("16.0.2 did not start"), "{notice}");
    assert!(notice.contains("16.0.1"), "{notice}");
    assert!(!notice.contains("kept on trial"), "{notice}");
    // The new image, then the one gone back to.
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert_eq!(state.failed, ["16.0.2"]);
    assert!(!state.on_trial);
    // The status does not call it a problem with this computer.
    let reason = android.last_reason().unwrap();
    assert_eq!(host_problem_reason(&reason), None, "{reason}");
}

/// A launcher that checks each start's image with verified boot and a key, as a release build
/// does before it makes a VM: the image's folder holds the kernel, the initrd and the system
/// disk. It says the host failed, as the Windows launcher does for every start that made no VM.
/// Without `copy`, no image here is signed, so no start gets past the check. With it, the
/// start of its version attaches the host's copy of the system disk, as the direct-mapped mode
/// does, and goes on once the check passes: the guest is up and its agent can connect. When the
/// check says the copy is to be left out, the start goes on with the image's own disk, as the
/// platforms do, and says so in the status while it runs.
struct KeyedVerifiedBoot {
    store: Arc<ImageStore>,
    verifier: dsa_host_core::verified_boot::Verifier,
    starts: Arc<AtomicU32>,
    copy: Option<HostCopy>,
    /// The running boot's secret, which the agent answers the host's challenge with.
    secret: Arc<Mutex<Option<BootSecret>>>,
    /// The host's problem with the copy this start left out.
    left_out: Option<String>,
}

/// The host's direct-mapped copy of the system disk of the image `version`, in a folder of the
/// host's apart from the image's, which a start makes again from `made` when it asks to, unless
/// the host's disk is `full`.
struct HostCopy {
    version: String,
    path: PathBuf,
    disk: dsa_host_core::direct_mapped_disk::SystemDisk,
    made: Vec<u8>,
    full: bool,
    remakes: Arc<AtomicU32>,
}

impl GuestLauncher for KeyedVerifiedBoot {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        use dsa_host_core::verified_boot::{BootImage, CheckedBoot, MappedCopy};
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.left_out = None;
        let version = self
            .store
            .state()
            .map_err(|e| e.to_string())?
            .current
            .version;
        let dir = self.store.image_dir(&version);
        let (kernel, initrd, system) = (
            dir.join("bzImage"),
            dir.join("initrd.img"),
            dir.join("system.vhdx"),
        );
        let copy = self.copy.as_ref().filter(|copy| copy.version == version);
        let image = BootImage {
            image_dir: &dir,
            kernel: &kernel,
            initrd: Some(&initrd),
            system_disk: &system,
            mapped_copy: copy.map(|copy| MappedCopy {
                path: &copy.path,
                disk: &copy.disk,
            }),
        };
        let Some(copy) = copy else {
            self.verifier.verify(&image)?;
            return Err("verified boot passed an image no key signed".into());
        };
        let remake = || -> Result<(), String> {
            copy.remakes.fetch_add(1, Ordering::SeqCst);
            if copy.full {
                return Err("there is not enough space on the disk".into());
            }
            std::fs::write(&copy.path, &copy.made).map_err(|e| e.to_string())
        };
        match self.verifier.verify_remaking(&image, &remake)? {
            CheckedBoot::AsGiven(_) => {}
            CheckedBoot::OwnDisk { copy_problem, .. } => self.left_out = Some(copy_problem),
        }
        *self.secret.lock().unwrap() = Some(secret.clone());
        changed().ring();
        Ok(())
    }
    fn stop(&mut self, _: Duration) -> Result<(), String> {
        Ok(())
    }
    fn failure_side(&mut self) -> FailureSide {
        FailureSide::Host
    }
    fn left_out(&self) -> Option<String> {
        self.left_out.clone()
    }
}

/// A user's Android over `store`, whose every start is checked by [`KeyedVerifiedBoot`], after
/// a check that found 16.0.2: its folder holds a `system.vhdx` that is not a disk.
fn keyed_trial(store: &Arc<ImageStore>) -> (UpdatingAndroid, Arc<AtomicU32>) {
    use dsa_host_core::verified_boot::{TrustedKey, Verifier};
    check(
        store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    // Any 2048-bit key does: the check fails before a signature is looked at.
    let key = TrustedKey::from_modulus(&[0xff; 256]).unwrap();
    let starts = Arc::new(AtomicU32::new(0));
    let (listener, _connector) = memory::pair();
    let session = Arc::new(watched(Session::new(
        KeyedVerifiedBoot {
            store: Arc::clone(store),
            verifier: Verifier::new(Ok(key), None),
            starts: Arc::clone(&starts),
            copy: None,
            secret: Default::default(),
            left_out: None,
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    )));
    let android = UpdatingAndroid {
        session,
        store: Arc::clone(store),
        notices: watched_notices(),
        boot_timeout: Duration::from_secs(5),
        trial_running: Arc::new(AtomicBool::new(false)),
        rollback: watched_rollback(),
        image_restart: watched_restart(),
        check_now: Default::default(),
    };
    (android, starts)
}

/// Asserts that the trial of 16.0.2 ended with the image given up and 16.0.1 back, and that
/// the status does not call it a problem with this computer.
fn assert_rolled_back(android: &UpdatingAndroid, store: &ImageStore, notice: &str) {
    assert!(notice.contains("16.0.2 did not start"), "{notice}");
    assert!(notice.contains("16.0.1"), "{notice}");
    assert!(!notice.contains("kept on trial"), "{notice}");
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.1");
    assert_eq!(state.failed, ["16.0.2"]);
    assert!(!state.on_trial);
    let reason = android.last_reason().unwrap();
    assert_eq!(host_problem_reason(&reason), None, "{reason}");
}

#[test]
fn fr14_a_new_image_whose_system_disk_is_not_a_disk_is_undone_by_verified_boot() {
    // A release build checks the image first. Its system disk is not a disk ("a read past the
    // end of the disk" when its partitions are read): no host boots it, so the image is given
    // up, not kept on trial as a problem with this computer.
    let store = fresh_store();
    let (android, starts) = keyed_trial(&store);
    let notice = trial_over(&android);
    assert_rolled_back(&android, &store, &notice);
    // The new image, then the one gone back to.
    assert_eq!(starts.load(Ordering::SeqCst), 2);
}

#[test]
fn fr14_a_new_image_without_its_system_disk_is_undone_by_verified_boot() {
    let store = fresh_store();
    let (android, starts) = keyed_trial(&store);
    std::fs::remove_file(store.image_dir("16.0.2").join("system.vhdx")).unwrap();
    let notice = trial_over(&android);
    assert_rolled_back(&android, &store, &notice);
    assert_eq!(starts.load(Ordering::SeqCst), 2);
}

#[test]
fn fr14_a_new_image_whose_system_disk_the_host_cannot_open_stays_on_trial() {
    // Another program holds the disk without sharing (Windows), or the host lost its read
    // permission (elsewhere): the host can fix that, and the same image boots then.
    let store = fresh_store();
    let (android, starts) = keyed_trial(&store);
    let held = HeldFromHost::new(&store.image_dir("16.0.2").join("system.vhdx"));
    let notice = trial_over(&android);
    drop(held);
    assert!(notice.contains("16.0.2 is kept on trial"), "{notice}");
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(state.failed.is_empty());
    assert!(state.on_trial);
    let reason = android.last_reason().unwrap();
    assert!(host_problem_reason(&reason).is_some(), "{reason}");
}

/// A user's Android over `store` after a check that found 16.0.2, whose folder then holds the
/// signed test image `image` with `own_disk` as its system disk. Its start attaches the host's
/// copy of that disk, holding `copy_holds`, from a folder of the host's, and makes it again from
/// `image`'s disk when asked. Every start is checked by [`KeyedVerifiedBoot`] with the test
/// images' key, and an agent connects whenever the guest is up. Returns the Android, how often
/// the copy was made again, where the copy is, and the flag that ends the agent.
fn keyed_trial_with_copy(
    store: &Arc<ImageStore>,
    image: &dsa_host_core::verified_boot::test_image::Fixture,
    own_disk: &[u8],
    copy_holds: &[u8],
) -> (UpdatingAndroid, Arc<AtomicU32>, PathBuf, Arc<AtomicBool>) {
    keyed_trial_with_copy_on(store, image, own_disk, copy_holds, false)
}

/// [`keyed_trial_with_copy`] on a host whose disk is `full`, so the copy cannot be made again.
fn keyed_trial_with_copy_on(
    store: &Arc<ImageStore>,
    image: &dsa_host_core::verified_boot::test_image::Fixture,
    own_disk: &[u8],
    copy_holds: &[u8],
    full: bool,
) -> (UpdatingAndroid, Arc<AtomicU32>, PathBuf, Arc<AtomicBool>) {
    use dsa_host_core::verified_boot::{test_image, Verifier};
    check(
        store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let dir = store.image_dir("16.0.2");
    image.write_into(&dir, "system.vhdx");
    std::fs::write(dir.join("system.vhdx"), own_disk).unwrap();
    let host = dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("direct-mapped");
    std::fs::create_dir_all(&host).unwrap();
    let path = host.join("16.0.2.img");
    std::fs::write(&path, copy_holds).unwrap();
    let remakes = Arc::new(AtomicU32::new(0));
    let secret = Arc::new(Mutex::new(None));
    let (listener, connector) = memory::pair();
    let session = Arc::new(watched(Session::new(
        KeyedVerifiedBoot {
            store: Arc::clone(store),
            verifier: Verifier::new(Ok(test_image::key_a().trusted()), None),
            starts: Default::default(),
            copy: Some(HostCopy {
                version: "16.0.2".into(),
                path: path.clone(),
                disk: test_image::mapped_description(&image.disk),
                made: image.disk.clone(),
                full,
                remakes: Arc::clone(&remakes),
            }),
            secret: Arc::clone(&secret),
            left_out: None,
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    )));
    let done = agent_for(&session, connector, secret);
    let android = UpdatingAndroid {
        session,
        store: Arc::clone(store),
        notices: watched_notices(),
        boot_timeout: Duration::from_secs(5),
        trial_running: Arc::new(AtomicBool::new(false)),
        rollback: watched_rollback(),
        image_restart: watched_restart(),
        check_now: Default::default(),
    };
    (android, remakes, path, done)
}

#[test]
fn fr14_a_cut_short_host_copy_of_a_sound_new_image_is_made_again_and_android_starts() {
    // The host's direct-mapped copy of 16.0.2's system disk was cut short (a crash or a full
    // disk while it was made). The copy is the host's file and the image's own disk is sound,
    // so the copy is made again in the same start and Android starts: the new image is kept,
    // not given up for a file of the host's.
    let store = fresh_store();
    let image = dsa_host_core::verified_boot::test_image::fixture_for("16.0.2");
    let half = &image.disk[..image.disk.len() / 2];
    let (android, remakes, copy, done) = keyed_trial_with_copy(&store, &image, &image.disk, half);
    android.start();
    assert_eq!(wait_for_notice(&android), "Android was updated to 16.0.2");
    assert_eq!(android.state(), SessionState::Active);
    assert_eq!(remakes.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(&copy).unwrap(), image.disk);
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(state.failed.is_empty(), "{:?}", state.failed);
    assert!(!state.on_trial);
    done.store(true, Ordering::Relaxed);
}

#[test]
fn fr14_a_cut_short_host_copy_that_cannot_be_made_again_starts_android_from_the_images_own_disk() {
    // The host's copy of 16.0.2's system disk was cut short, and the host's disk is full, so it
    // cannot be made again. The image's own disk passes: the same start goes on from it, without
    // the copy, and the user has nothing to do. The new image is kept, not given up for a file
    // of the host's, and the status says what the host could not do while Android runs.
    let store = fresh_store();
    let image = dsa_host_core::verified_boot::test_image::fixture_for("16.0.2");
    let half = &image.disk[..image.disk.len() / 2];
    let (android, remakes, copy, done) =
        keyed_trial_with_copy_on(&store, &image, &image.disk, half, true);
    android.start();
    assert_eq!(wait_for_notice(&android), "Android was updated to 16.0.2");
    assert_eq!(android.state(), SessionState::Active);
    assert_eq!(
        remakes.load(Ordering::SeqCst),
        1,
        "made again once, not retried"
    );
    // Nothing was written over the copy.
    assert_eq!(std::fs::read(&copy).unwrap(), half);
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(state.failed.is_empty(), "{:?}", state.failed);
    assert!(!state.on_trial);
    let left_out = android
        .session
        .left_out()
        .expect("the status says the copy was left out");
    for part in ["direct-mapped", "not enough space", "the image's own disk"] {
        assert!(left_out.contains(part), "{left_out}");
    }
    // It is not the account of a start that did not happen.
    assert!(
        !dsa_host_core::verified_boot::is_not_checked(&left_out),
        "{left_out}"
    );
    done.store(true, Ordering::Relaxed);
}

#[test]
fn fr14_a_host_copy_of_a_new_image_whose_own_disk_is_broken_still_undoes_the_image() {
    // The copy is cut short, and so is the image's own system disk: the image is to blame, as
    // without the copy, and nothing is made from it.
    let store = fresh_store();
    let image = dsa_host_core::verified_boot::test_image::fixture_for("16.0.2");
    let half = &image.disk[..image.disk.len() / 2];
    let (android, remakes, _copy, done) = keyed_trial_with_copy(&store, &image, half, half);
    let notice = trial_over(&android);
    assert_rolled_back(&android, &store, &notice);
    assert_eq!(remakes.load(Ordering::SeqCst), 0);
    done.store(true, Ordering::Relaxed);
}

/// Keeps the host from opening a file while it lives, for a cause the host can fix: on Windows
/// another program holds it open without sharing, elsewhere it has lost its read permission.
struct HeldFromHost {
    #[cfg(unix)]
    path: PathBuf,
    #[cfg(windows)]
    _held: std::fs::File,
}

impl HeldFromHost {
    fn new(path: &std::path::Path) -> HeldFromHost {
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(path)
                .unwrap()
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        assert!(
            std::fs::File::open(path).is_err(),
            "the test cannot keep {} from the host (a test run as root reads every file)",
            path.display()
        );
        HeldFromHost {
            #[cfg(unix)]
            path: path.to_path_buf(),
            #[cfg(windows)]
            _held: held,
        }
    }
}

impl Drop for HeldFromHost {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o644));
        }
    }
}

/// What the Windows host's start says when its hypervisor service refuses the VM on all three
/// attempts (with the memory shared for graphics, without it, and without the memory for
/// decoded video pictures) because no hypervisor runs, as the logs of #1065 show it.
const REFUSED_WITHOUT_HYPERVISOR: &str = "HcsCreateComputeSystem failed (HRESULT 0x80370102): \
    {\"Error\":-2143878910,\"ErrorMessage\":\"The virtual machine could not be started because \
    a required feature is not installed.\",\"ErrorEvents\":[{\"Message\":\"Cannot create system \
    'dsa-android' since Hyper-V is not installed on the host.\",\"EventId\":11008}]} (on all 3 \
    attempts, with and without shared memory)";

/// A computer whose virtualization is off: every start is refused before the guest runs.
struct VirtualizationOff {
    /// What the launcher says about the side of its failure. A launcher that cannot tell
    /// says the guest's; the refusal still says it was the host's.
    side: FailureSide,
    /// The starts asked of it.
    starts: Arc<AtomicU32>,
    /// What it reads of the computer's virtualization after a refused start.
    reading: dsa_host_core::host_virtualization::HostVirtualization,
}

impl GuestLauncher for VirtualizationOff {
    fn start(&mut self, _: &BootSecret) -> Result<(), String> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Err(REFUSED_WITHOUT_HYPERVISOR.into())
    }
    fn stop(&mut self, _: Duration) -> Result<(), String> {
        Ok(())
    }
    fn failure_side(&mut self) -> FailureSide {
        self.side
    }
    fn host_virtualization(&mut self) -> dsa_host_core::host_virtualization::HostVirtualization {
        self.reading
    }
}

/// A user's Android over `store` on a computer whose virtualization is off, and which cannot
/// read why.
fn android_without_virtualization(
    store: &Arc<ImageStore>,
    side: FailureSide,
) -> (UpdatingAndroid, Arc<AtomicU32>) {
    android_without_virtualization_reading(
        store,
        side,
        dsa_host_core::host_virtualization::HostVirtualization::unknown(),
    )
}

/// A user's Android over `store` on a computer whose virtualization is off, which reads
/// `reading` of it after each refused start.
fn android_without_virtualization_reading(
    store: &Arc<ImageStore>,
    side: FailureSide,
    reading: dsa_host_core::host_virtualization::HostVirtualization,
) -> (UpdatingAndroid, Arc<AtomicU32>) {
    let starts = Arc::new(AtomicU32::new(0));
    let (listener, _connector) = memory::pair();
    let session = Arc::new(watched(Session::new(
        VirtualizationOff {
            side,
            starts: Arc::clone(&starts),
            reading,
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    )));
    (
        UpdatingAndroid {
            session,
            store: Arc::clone(store),
            notices: watched_notices(),
            boot_timeout: Duration::from_secs(5),
            trial_running: Arc::new(AtomicBool::new(false)),
            rollback: watched_rollback(),
            image_restart: watched_restart(),
            check_now: Default::default(),
        },
        starts,
    )
}

/// Starts `android` and waits until its trial is over; returns the trial's notice.
fn trial_over(android: &UpdatingAndroid) -> String {
    android.start();
    let mut notice = String::new();
    wait_on_changes("the trial did not end", Duration::from_secs(30), || {
        notice = android.update_notice().unwrap_or_default();
        !notice.is_empty() && !android.trial_running.load(Ordering::SeqCst)
    });
    notice
}

#[test]
fn fr14_a_computer_with_virtualization_off_keeps_the_new_image_on_trial() {
    use dsa_host_core::start_failure::{localized_host_problem, virtualization_off};
    // #1065 on 1.0.0: an installation without a bundled image downloads Android 17, and its
    // first start is refused by the host three times over (0x80370102). 1.0.0 put the image on
    // the failed list and went back to `none`. Both launchers are covered: one that says the
    // host refused (as the Windows launcher does when no VM was made) and one that cannot tell.
    for side in [FailureSide::Host, FailureSide::Guest] {
        let store = store_without_an_image();
        check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
        assert_eq!(store.state().unwrap().current.version, "17.0.0-1");
        let (android, starts) = android_without_virtualization(&store, side);

        let notice = trial_over(&android);
        assert!(
            notice.contains("17.0.0-1 is kept on trial"),
            "{side:?}: {notice}"
        );
        // The user tries again: the same.
        trial_over(&android);
        assert_eq!(starts.load(Ordering::SeqCst), 2, "{side:?}");

        let state = store.state().unwrap();
        assert_eq!(
            state.current.version, "17.0.0-1",
            "{side:?}: the store did not go back"
        );
        assert!(state.on_trial, "{side:?}: still on trial");
        assert!(state.failed.is_empty(), "{side:?}: not on the failed list");
        assert!(state.failed_reasons.is_empty(), "{side:?}");
        assert!(store.has_image("17.0.0-1"), "{side:?}: its files are kept");
        // The next check leaves it there instead of moving on to Android 16.
        check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
        assert_eq!(
            store.state().unwrap().current.version,
            "17.0.0-1",
            "{side:?}"
        );

        // The status says virtualization is off, and how to turn it on.
        assert_eq!(android.state(), SessionState::Stopped);
        let reason = android.last_reason().unwrap();
        assert!(virtualization_off(&reason), "{side:?}: {reason}");
        let shown = localized_host_problem(UiLanguage::English, &reason).unwrap();
        for words in [
            "virtualization is off",
            "Virtual Machine Platform",
            "hypervisorlaunchtype",
        ] {
            assert!(shown.contains(words), "{side:?}: {words:?} in {shown}");
        }
    }
}

#[test]
fn fr14_a_refused_start_carries_what_the_host_read_and_names_only_its_causes() {
    use dsa_host_core::host_virtualization::{
        HostVirtualization, HypervisorLaunch, Reading, VirtualizationCause,
    };
    use dsa_host_core::start_failure::{
        localized_host_problem, virtualization_cause_text, virtualization_off,
    };
    // #1065: the firmware's virtualization and Virtual Machine Platform were on; only the boot
    // configuration kept the hypervisor from starting.
    let reading = HostVirtualization {
        firmware_virtualization: Reading::Known(true),
        vm_platform_feature: Reading::Known(true),
        hypervisor_launch: Reading::Known(HypervisorLaunch::Off),
        hypervisor_running: false,
    };
    let store = store_without_an_image();
    check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
    let (android, _) = android_without_virtualization_reading(&store, FailureSide::Guest, reading);
    trial_over(&android);

    let reason = android.last_reason().unwrap();
    assert!(virtualization_off(&reason), "{reason}");
    assert_eq!(HostVirtualization::from_reason(&reason), Some(reading));
    // The image is still not blamed for it.
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "17.0.0-1");
    assert!(state.failed.is_empty(), "{:?}", state.failed);
    for lang in UiLanguage::ALL {
        let shown = localized_host_problem(lang, &reason).unwrap();
        assert!(
            shown.contains(virtualization_cause_text(
                lang,
                VirtualizationCause::HypervisorLaunchOff
            )),
            "{lang:?}: {shown}"
        );
        for other in [
            VirtualizationCause::FirmwareOff,
            VirtualizationCause::PlatformFeatureOff,
        ] {
            assert!(
                !shown.contains(virtualization_cause_text(lang, other)),
                "{lang:?}: {other:?} in {shown}"
            );
        }
        assert!(!shown.contains("UEFI/BIOS"), "{lang:?}: {shown}");
    }
}

#[test]
fn fr14_virtualization_off_found_at_the_services_start_is_said_before_any_image_is_there() {
    use dsa_host_core::start_failure::{virtualization_off, HYPERVISOR_NOT_RUNNING};
    let store = store_without_an_image();
    let (android, starts) = android_without_virtualization(&store, FailureSide::Host);
    // Before the service has found anything, the status says no image is there yet.
    let reason = android.last_reason().unwrap_or_default();
    assert!(
        reason.contains("no Android image is installed yet"),
        "{reason}"
    );
    // The service found at its start that no hypervisor runs.
    android.session.report_host_unready(HYPERVISOR_NOT_RUNNING);
    for _ in 0..2 {
        let reason = android.last_reason().unwrap_or_default();
        assert!(virtualization_off(&reason), "{reason}");
        assert!(!reason.contains("no Android image"), "{reason}");
        assert_eq!(android.state(), SessionState::Stopped);
        // A start while no image is there boots nothing and says the same.
        android.start();
    }
    assert_eq!(starts.load(Ordering::SeqCst), 0);
}

#[test]
fn fr14_images_that_failed_only_because_of_the_host_are_tried_again_once_it_can_run_vms() {
    use dsa_host_core::start_failure::host_problem;
    use dsa_host_core::update::service::retry_host_failures;
    // A failed list left by a build that blamed the image for the host's refusal (17), beside
    // an image that did fail on its own (16).
    let store = store_without_an_image();
    check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
    store
        .roll_back_because(&format!(
            "the guest did not start: {REFUSED_WITHOUT_HYPERVISOR}"
        ))
        .unwrap();
    check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
    store
        .roll_back_because("16.0.0-1 did not finish booting within 300 seconds")
        .unwrap();
    assert_eq!(store.state().unwrap().failed, ["17.0.0-1", "16.0.0-1"]);

    // While the computer still cannot run a VM, nothing changes.
    assert_eq!(retry_host_failures(&store, false), None);
    assert_eq!(store.state().unwrap().failed, ["17.0.0-1", "16.0.0-1"]);

    // Once it can, the host's failures are tried again, and the image's own failure is not.
    let line = retry_host_failures(&store, true).unwrap();
    assert!(
        line.contains("17.0.0-1") && !line.contains("16.0.0-1"),
        "{line}"
    );
    let state = store.state().unwrap();
    assert_eq!(state.failed, ["16.0.0-1"]);
    assert!(!state.failed_reasons.contains_key("17.0.0-1"));
    let news = check(&store, &both_majors(), "mem://list.json", &trusted())
        .unwrap()
        .unwrap();
    assert!(news.contains("17.0.0-1 is downloaded"), "{news}");
    // Nothing more to try again.
    assert_eq!(retry_host_failures(&store, true), None);

    // A failure the session reported as the host's is the host's too.
    let store = store_without_an_image();
    check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
    store
        .roll_back_because(&host_problem(
            "the network service refused the VM's adapter",
        ))
        .unwrap();
    assert!(retry_host_failures(&store, true).is_some());
    assert!(store.state().unwrap().failed.is_empty());
}

#[test]
fn fr1_after_the_fix_and_a_restart_the_image_is_tried_again_without_a_reinstall() {
    use dsa_host_core::host_virtualization::{
        with_reading, HostVirtualization, HypervisorLaunch, Reading,
    };
    use dsa_host_core::start_failure::host_problem;
    use dsa_host_core::update::service::retry_host_failures;
    // #1065: only the boot configuration kept the hypervisor off. A build that blamed the image
    // for it left the image failed, with the reason as this build tags it.
    let reading = HostVirtualization {
        firmware_virtualization: Reading::Known(true),
        vm_platform_feature: Reading::Known(true),
        hypervisor_launch: Reading::Known(HypervisorLaunch::Off),
        hypervisor_running: false,
    };
    let store = store_without_an_image();
    check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
    store
        .roll_back_because(&host_problem(&with_reading(
            REFUSED_WITHOUT_HYPERVISOR,
            &reading,
        )))
        .unwrap();
    assert_eq!(store.state().unwrap().failed, ["17.0.0-1"]);

    // [Fix and restart] changed the boot configuration, and the user chose to restart later:
    // the service's start still finds no hypervisor, and nothing changes.
    assert_eq!(retry_host_failures(&store, false), None);
    assert_eq!(store.state().unwrap().failed, ["17.0.0-1"]);

    // After the restart the service's start finds the hypervisor running and tries the image
    // again by itself: it is downloaded, with nothing reinstalled.
    let line = retry_host_failures(&store, true).unwrap();
    assert!(line.contains("17.0.0-1"), "{line}");
    assert!(store.state().unwrap().failed.is_empty());
    let news = check(&store, &both_majors(), "mem://list.json", &trusted())
        .unwrap()
        .unwrap();
    assert!(news.contains("17.0.0-1 is downloaded"), "{news}");
}

/// What an installation without a bundled image finds: Android 17 and Android 16 offered.
fn both_majors() -> MemoryFetch {
    server(
        &[16, 17],
        &[("17.0.0-1", 17, 1), ("16.0.0-1", 16, 1)],
        &key(),
    )
}

/// Boots the image on trial in `store` on a guest where the images in `broken` do not start,
/// and waits until the trial is over.
fn run_trial(store: &Arc<ImageStore>, broken: &[&str]) -> String {
    let (android, done) = updating_android(store, broken);
    android.start();
    let notice = wait_for_notice(&android);
    wait_on_changes("the trial did not end", WAIT, || {
        !android.trial_running.load(Ordering::SeqCst)
    });
    done.store(true, Ordering::Relaxed);
    notice
}

#[test]
fn fr14_when_every_image_failed_here_the_check_says_which_why_and_how_to_try_again() {
    // #1065: the first image (17) failed its first boot, then the next one (16) did too.
    let store = store_without_an_image();
    let broken = ["17.0.0-1", "16.0.0-1"];
    check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
    assert_eq!(store.state().unwrap().current.version, "17.0.0-1");
    run_trial(&store, &broken);
    check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
    assert_eq!(store.state().unwrap().current.version, "16.0.0-1");
    run_trial(&store, &broken);
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "none");
    assert_eq!(state.failed, ["17.0.0-1", "16.0.0-1"]);

    let notice = check(&store, &both_majors(), "mem://list.json", &trusted())
        .unwrap()
        .unwrap();
    assert!(
        notice.starts_with("No Android image is installed"),
        "{notice}"
    );
    for said in [
        // Which versions failed here, and why each did.
        "Android 17.0.0-1 did not start",
        "17.0.0-1 does not boot",
        "Android 16.0.0-1 did not start",
        "16.0.0-1 does not boot",
        // How to try again, and how to report it.
        "settings app",
        "dsa android use 17",
        "dsa logs collect -o",
    ] {
        assert!(notice.contains(said), "{said:?} is missing: {notice}");
    }
    assert!(
        !notice.contains("Android 0") && !notice.contains("(none)"),
        "{notice}"
    );

    // The periodic check does not download them again on its own, and says the same.
    let again = check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
    assert_eq!(again.as_deref(), Some(notice.as_str()));
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "none");
    assert_eq!(state.failed, ["17.0.0-1", "16.0.0-1"]);
}

#[test]
fn fr14_with_no_image_and_none_offered_nothing_says_android_0() {
    let store = store_without_an_image();
    let notice = check(
        &store,
        &server(&[16, 17], &[], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap()
    .unwrap();
    assert!(
        notice.starts_with("No Android image is installed"),
        "{notice}"
    );
    assert!(
        !notice.contains("Android 0") && !notice.contains("(none)"),
        "{notice}"
    );
}

/// A store where both images of [`both_majors`] failed their first boot, as in #1065.
fn store_where_every_image_failed() -> Arc<ImageStore> {
    let store = store_without_an_image();
    for version in ["17.0.0-1", "16.0.0-1"] {
        check(&store, &both_majors(), "mem://list.json", &trusted()).unwrap();
        assert_eq!(store.state().unwrap().current.version, version);
        store
            .roll_back_because(&format!("{version} does not boot"))
            .unwrap();
    }
    store
}

fn versions_of(store: &Arc<ImageStore>, check_now: &Arc<CheckNow>) -> StoreVersions {
    StoreVersions {
        store: Arc::clone(store),
        notices: watched_notices(),
        check_now: Arc::clone(check_now),
        shared_by_users: true,
    }
}

#[test]
fn fr14_choosing_a_version_tries_its_failed_images_again() {
    let store = store_where_every_image_failed();
    let check_now = Arc::new(CheckNow::default());
    // "Version to use: Android 16" in the settings app, or `dsa android use 16`.
    let report = versions_of(&store, &check_now)
        .choose(Channel::Major(16), false)
        .unwrap();
    let state = store.state().unwrap();
    assert_eq!(
        state.failed,
        ["17.0.0-1"],
        "only the images of the chosen version are tried again"
    );
    assert!(!state.failed_reasons.contains_key("16.0.0-1"));
    let notice = report.notice.unwrap_or_default();
    assert!(notice.contains("Android 16"), "{notice}");
    assert!(check_now.take(), "the service checks at once");

    let news = check(&store, &both_majors(), "mem://list.json", &trusted())
        .unwrap()
        .unwrap();
    assert!(news.contains("16.0.0-1 is downloaded"), "{news}");
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.0-1");
    assert!(state.on_trial, "it boots on trial again, with the rollback");
}

#[test]
fn fr14_check_now_on_the_newest_version_tries_its_failed_images_again() {
    let store = store_where_every_image_failed();
    let check_now = Arc::new(CheckNow::default());
    // The settings app's Check now chooses the version already followed: the newest.
    versions_of(&store, &check_now)
        .choose(Channel::Latest, false)
        .unwrap();
    assert_eq!(store.state().unwrap().failed, ["16.0.0-1"]);
    let news = check(&store, &both_majors(), "mem://list.json", &trusted())
        .unwrap()
        .unwrap();
    assert!(news.contains("17.0.0-1 is downloaded"), "{news}");
}

#[test]
fn fr14_with_no_image_installed_no_android_version_is_reported() {
    let store = store_without_an_image();
    assert_eq!(store.installed_version(), None, "`none` is not a version");
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    assert_eq!(store.installed_version().as_deref(), Some("16.0.2"));
}

#[test]
fn fr14_losing_the_only_image_brings_the_next_check_forward() {
    let now = Instant::now();
    let retry = Duration::from_secs(300);
    let tomorrow = now + Duration::from_secs(24 * 3600);
    // The check was scheduled a day out while an image was in place; the image then failed
    // its first boot and none is left, so the check comes now.
    assert_eq!(next_image_check(tomorrow, now, false, retry), now);
    // With an image, the schedule stands.
    assert_eq!(next_image_check(tomorrow, now, true, retry), tomorrow);
    // A check already due within the retry stands too.
    let soon = now + Duration::from_secs(60);
    assert_eq!(next_image_check(soon, now, false, retry), soon);
}

/// Connects as `user`, as if the operating system had reported that user.
struct DesktopOf(dsa_transport::local::MemoryLocalConnector, &'static str);

impl Connector for DesktopOf {
    fn connect(
        &mut self,
        _: Duration,
    ) -> Result<Box<dyn dsa_transport::Connection>, dsa_transport::TransportError> {
        self.0.connect_as(dsa_transport::local::Peer {
            user: self.1.into(),
            administrator: false,
        })
    }
}

/// The local API of a service whose users all have `android`.
fn desktops(
    android: &Arc<UpdatingAndroid>,
) -> (
    dsa_host_core::host_api_conformance::RunningService,
    dsa_transport::local::MemoryLocalConnector,
) {
    let (listener, connector) = dsa_transport::local::pair();
    let android = Arc::clone(android);
    let androids = Arc::new(dsa_host_core::host_api::PerUser::new(move |_: &str| {
        Ok(Arc::clone(&android) as Arc<dyn UserAndroid>)
    }));
    let service =
        dsa_host_core::host_api_conformance::RunningService::start(Box::new(listener), androids);
    (service, connector)
}

/// What `user`'s desktop is given to show when it watches their notifications now, as a
/// window manager does: each notification posted until the watch has been quiet a while.
fn shown_on_desktop(
    connector: &dsa_transport::local::MemoryLocalConnector,
    user: &'static str,
) -> Vec<dsa_host_core::notifications::Notification> {
    use dsa_host_core::notifications::NotificationEvent;
    let mut watch = dsa_host_core::host_api::HostApiClient::connect(
        &mut DesktopOf(connector.clone(), user),
        "desktop",
        WAIT,
    )
    .unwrap()
    .watch_notifications()
    .unwrap();
    let mut shown = Vec::new();
    while let Some(event) = watch.next(Duration::from_millis(500)).unwrap() {
        if let NotificationEvent::Posted(notification) = event {
            shown.push(notification);
        }
    }
    shown
}

fn keys(shown: &[dsa_host_core::notifications::Notification]) -> Vec<&str> {
    shown.iter().map(|n| n.key.as_str()).collect()
}

#[test]
fn fr14_the_desktop_is_told_once_before_and_once_after_an_image_update() {
    use dsa_host_core::native_abi::in_user_language;
    use dsa_host_core::update::service::check_alerting;
    let store = fresh_store();
    let (android, done) = updating_android(&store, &[]);
    let android = Arc::new(android);
    let (_service, desktop) = desktops(&android);
    let fetch = server(&[16], &[("16.0.2", 16, 2)], &key());
    let check = || {
        check_alerting(
            &store,
            &fetch,
            "mem://list.json",
            &trusted(),
            ReleaseChannel::Stable,
            &android.notices,
            &mut |_: &Download| {},
        )
        .unwrap()
    };
    assert!(check().is_some());
    let shown = shown_on_desktop(&desktop, "alice");
    assert_eq!(keys(&shown), ["dsa:update:android:ready:16.0.2"]);
    let english = in_user_language(shown[0].clone(), UiLanguage::English);
    assert_eq!(english.title, "Android update ready");
    assert!(
        english.text.contains("used the next time Android starts"),
        "{}",
        english.text
    );
    assert_eq!(
        in_user_language(shown[0].clone(), UiLanguage::Korean).title,
        "Android 업데이트가 준비되었습니다"
    );
    // Checked again and watched again: the same version is not shown twice.
    assert_eq!(check(), None);
    assert!(shown_on_desktop(&desktop, "alice").is_empty());

    android.start();
    assert_eq!(wait_for_notice(&android), "Android was updated to 16.0.2");
    let shown = shown_on_desktop(&desktop, "alice");
    assert_eq!(keys(&shown), ["dsa:update:android:applied:16.0.2"]);
    assert_eq!(
        in_user_language(shown[0].clone(), UiLanguage::English).text,
        "Android 16.0.2 started and is now in use."
    );
    assert!(shown_on_desktop(&desktop, "alice").is_empty());
    done.store(true, Ordering::Relaxed);
}

#[test]
fn fr14_a_desktop_that_was_away_is_told_only_how_the_update_ended() {
    use dsa_host_core::native_abi::in_user_language;
    use dsa_host_core::update::service::check_alerting;
    let store = fresh_store();
    let (android, done) = updating_android(&store, &["16.0.2"]);
    let android = Arc::new(android);
    check_alerting(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
        ReleaseChannel::Stable,
        &android.notices,
        &mut |_: &Download| {},
    )
    .unwrap();
    android.start();
    let notice = wait_for_notice(&android);
    assert!(
        notice.starts_with("Android 16.0.2 did not start"),
        "{notice}"
    );
    // Nobody watched meanwhile. The news that it was ready is old by now; only the failure
    // is shown, with why.
    let (_service, desktop) = desktops(&android);
    let shown = shown_on_desktop(&desktop, "alice");
    assert_eq!(keys(&shown), ["dsa:update:android:failed:16.0.2"]);
    let english = in_user_language(shown[0].clone(), UiLanguage::English);
    assert_eq!(english.title, "Android update failed");
    assert!(
        english.text.starts_with("Android 16.0.2 was not applied.")
            && english.text.contains("Android 16.0.1 is in use again"),
        "{}",
        english.text
    );
    assert_eq!(
        in_user_language(shown[0].clone(), UiLanguage::Korean).title,
        "Android 업데이트에 실패했습니다"
    );
    assert!(shown_on_desktop(&desktop, "alice").is_empty());
    assert!(
        android.session.wait_for(SessionState::Active, WAIT),
        "the previous image runs again"
    );
    done.store(true, Ordering::Relaxed);
}

/// A user's Android over the store whose guest dozes as a real one does: the session turns the
/// screen off once no window has been shown for a moment, and the agent then says the device
/// is idle. Its follower restarts it into each image downloaded while it runs, as the service's
/// does. Also returns the images its guest booted, in order.
fn dozing_android(
    store: &Arc<ImageStore>,
) -> (
    Arc<UpdatingAndroid>,
    Arc<Mutex<Vec<String>>>,
    Arc<AtomicBool>,
) {
    use dsa_protocol::control::{envelope::Body, DeviceIdle, Envelope, GuestBoot};
    let (listener, connector) = memory::pair();
    let secret = Arc::new(Mutex::new(None));
    let boots = Arc::new(Mutex::new(Vec::new()));
    let session = Arc::new(watched(Session::new(
        StoreLauncher {
            store: Arc::clone(store),
            broken: Vec::new(),
            other_keys: false,
            host_refuses: false,
            secret: Arc::clone(&secret),
            boots: Arc::clone(&boots),
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            doze_delay: Duration::from_millis(200),
            ..SessionConfig::default()
        },
    )));
    let done = Arc::new(AtomicBool::new(false));
    let finished = Arc::clone(&done);
    let watched = Arc::clone(&session);
    thread::spawn(move || {
        let mut connector = connector;
        let up = |state| {
            matches!(
                state,
                SessionState::Active | SessionState::Dozing | SessionState::Frozen
            )
        };
        // Looked at again each time the session's state changes or the launcher starts a boot.
        let mut seen = 0;
        while !finished.load(Ordering::Relaxed) {
            let boot_secret = secret.lock().unwrap().clone();
            if let (SessionState::Starting, Some(boot_secret)) = (watched.state(), boot_secret) {
                // A real agent takes a moment to come up.
                thread::sleep(Duration::from_millis(100));
                if let Ok(mut agent) = connector.connect(WAIT) {
                    let _ = guest_connect(
                        &mut *agent,
                        &local_hello(Role::Guest, "agent"),
                        &boot_secret,
                        WAIT,
                    );
                    let _ = agent.send(&dsa_protocol::encode(&Envelope {
                        body: Some(Body::GuestBoot(GuestBoot {
                            boot_completed: true,
                            agent_connected: true,
                        })),
                    }));
                    watched.wait_for(SessionState::Active, Duration::from_secs(1));
                    // Idle whenever its screen is off, as the session tells it, until this
                    // boot ends and its channel with it.
                    while up(watched.state()) && !finished.load(Ordering::Relaxed) {
                        let Ok(frame) = agent.recv(None) else {
                            break;
                        };
                        let screen_off = matches!(
                            dsa_protocol::decode(&frame)
                                .ok()
                                .and_then(|envelope| envelope.body),
                            Some(Body::ScreenState(dsa_protocol::control::ScreenState {
                                on: false
                            }))
                        );
                        if !screen_off {
                            continue;
                        }
                        let idle = Envelope {
                            body: Some(Body::DeviceIdle(DeviceIdle { idle: true })),
                        };
                        if agent.send(&dsa_protocol::encode(&idle)).is_err() {
                            break;
                        }
                    }
                    // The next boot may have begun meanwhile: looked at at once.
                    continue;
                }
            }
            changed().wait(&mut seen);
        }
    });
    let android = Arc::new(UpdatingAndroid {
        session,
        store: Arc::clone(store),
        notices: watched_notices(),
        boot_timeout: Duration::from_secs(5),
        trial_running: Arc::new(AtomicBool::new(false)),
        rollback: watched_rollback(),
        image_restart: watched_restart(),
        check_now: Default::default(),
    });
    dsa_host_core::update::service::follow_waiting_image(&android, Duration::from_millis(50));
    (android, boots, done)
}

fn wait_until(what: &str, done: impl FnMut() -> bool) {
    wait_on_changes(what, Duration::from_secs(30), done);
}

/// The service's check finds 16.0.2 and downloads it.
fn download_new_image(store: &ImageStore, android: &UpdatingAndroid) {
    dsa_host_core::update::service::check_alerting(
        store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
        ReleaseChannel::Stable,
        &android.notices,
        &mut |_: &Download| {},
    )
    .unwrap();
}

/// The new image passed its trial, and the guest booted the old image and then the new one.
fn wait_applied(store: &ImageStore, boots: &Mutex<Vec<String>>) {
    wait_until("the new image is applied", || {
        let state = store.state().unwrap();
        state.current.version == "16.0.2" && !state.on_trial && boots.lock().unwrap().len() == 2
    });
    assert_eq!(*boots.lock().unwrap(), ["16.0.1", "16.0.2"]);
}

/// Shows a task window and waits until Android is awake for it.
fn open_a_window(android: &UpdatingAndroid) {
    android.session.windows_shown(true).unwrap();
    wait_until("Android is awake for the window", || {
        android.session.state() == SessionState::Active
    });
}

#[test]
fn fr14_a_downloaded_image_is_applied_without_the_user_restarting() {
    use dsa_host_core::native_abi::in_user_language;
    use dsa_host_core::update::alerts::{buttons_of, LATER, RESTART_NOW};

    // No app window is open, so Android dozes: it restarts into the new image at once, and
    // the desktop is told once that is over, not asked.
    {
        let store = fresh_store();
        let (android, boots, done) = dozing_android(&store);
        let (_service, desktop) = desktops(&android);
        android.start();
        assert!(android.session.wait_for(SessionState::Dozing, WAIT));
        download_new_image(&store, &android);
        wait_applied(&store, &boots);
        let shown = shown_on_desktop(&desktop, "alice");
        assert_eq!(keys(&shown), ["dsa:update:android:applied:16.0.2"]);
        assert_eq!(android.restart_pending(), None);
        done.store(true, Ordering::Relaxed);
    }

    // App windows are open: the desktop asks, with [Restart now] and [Later], and nothing
    // restarts. [Restart now] restarts it into the new image.
    {
        let store = fresh_store();
        let (android, boots, done) = dozing_android(&store);
        let (_service, desktop) = desktops(&android);
        android.start();
        assert!(android.session.wait_for(SessionState::Active, WAIT));
        open_a_window(&android);
        download_new_image(&store, &android);
        wait_until("the user is asked", || {
            android.image_restart.asked().is_some()
        });
        let shown = shown_on_desktop(&desktop, "alice");
        assert_eq!(
            keys(&shown),
            ["dsa:update:android:restart:16.0.2"],
            "asked, without the news that it waits for the next start"
        );
        let asked = in_user_language(shown[0].clone(), UiLanguage::English);
        assert_eq!(asked.title, "Restart Android to update");
        let actions: Vec<&str> = buttons_of(&asked.key, UiLanguage::English)
            .iter()
            .map(|button| button.action)
            .collect();
        assert_eq!(actions, [RESTART_NOW, LATER]);
        thread::sleep(Duration::from_secs(1));
        assert_eq!(boots.lock().unwrap().len(), 1, "nothing restarts meanwhile");
        assert!(store.state().unwrap().on_trial, "not applied yet");
        assert_eq!(android.session.state(), SessionState::Active);
        assert_eq!(android.restart_pending().as_deref(), Some("16.0.2"));
        assert!(
            android
                .update_notice()
                .is_some_and(|notice| notice.contains("restart Android")),
            "dsa status says how to apply it"
        );

        let mut client = dsa_host_core::host_api::HostApiClient::connect(
            &mut DesktopOf(desktop.clone(), "alice"),
            "desktop",
            WAIT,
        )
        .unwrap();
        let (version, detail) = client.restart_for_update().unwrap();
        assert_eq!(version.as_deref(), Some("16.0.2"), "{detail}");
        wait_applied(&store, &boots);
        let shown = shown_on_desktop(&desktop, "alice");
        assert_eq!(keys(&shown), ["dsa:update:android:applied:16.0.2"]);
        let (version, _) = client.restart_for_update().unwrap();
        assert_eq!(version, None, "nothing waits any more");
        done.store(true, Ordering::Relaxed);
    }

    // [Later], or no answer: the image is applied once every window is closed and Android
    // dozes.
    {
        let store = fresh_store();
        let (android, boots, done) = dozing_android(&store);
        let (_service, desktop) = desktops(&android);
        android.start();
        assert!(android.session.wait_for(SessionState::Active, WAIT));
        open_a_window(&android);
        download_new_image(&store, &android);
        wait_until("the user is asked", || {
            android.image_restart.asked().is_some()
        });
        assert_eq!(
            keys(&shown_on_desktop(&desktop, "alice")),
            ["dsa:update:android:restart:16.0.2"]
        );
        thread::sleep(Duration::from_millis(500));
        assert_eq!(boots.lock().unwrap().len(), 1);
        android.session.windows_shown(false).unwrap();
        wait_applied(&store, &boots);
        assert_eq!(
            keys(&shown_on_desktop(&desktop, "alice")),
            ["dsa:update:android:applied:16.0.2"]
        );
        done.store(true, Ordering::Relaxed);
    }

    // The setting off: the image waits for the next start, even while Android dozes, and the
    // desktop says so.
    {
        let store = fresh_store();
        let (android, boots, done) = dozing_android(&store);
        let (_service, desktop) = desktops(&android);
        android.image_auto_restart(false);
        android.start();
        assert!(android.session.wait_for(SessionState::Dozing, WAIT));
        download_new_image(&store, &android);
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(boots.lock().unwrap().len(), 1, "not restarted");
        assert!(store.state().unwrap().on_trial, "not applied yet");
        let shown = shown_on_desktop(&desktop, "alice");
        assert_eq!(keys(&shown), ["dsa:update:android:ready:16.0.2"]);
        assert!(
            in_user_language(shown[0].clone(), UiLanguage::English)
                .text
                .contains("used the next time Android starts"),
            "{:?}",
            shown[0]
        );
        // The settings app still offers [Restart now].
        assert_eq!(android.restart_pending().as_deref(), Some("16.0.2"));
        android.stop();
        assert!(android.session.wait_for(SessionState::Stopped, WAIT));
        android.start();
        wait_applied(&store, &boots);
        done.store(true, Ordering::Relaxed);
    }
}

#[test]
fn fr14_a_pinned_install_takes_updates_within_its_major_only() {
    let store = fresh_store();
    assert_eq!(store.apply_preset(16).unwrap(), None);
    let fetch = server(&[16, 17], &[("16.0.2", 16, 2), ("17.0.1", 17, 1)], &key());
    check(&store, &fetch, "mem://list.json", &trusted()).unwrap();
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert_eq!(state.pinned_major(), Some(16));
    assert_eq!(store.report(None).unwrap().target_major, 16);
}

#[test]
fn fr14_a_pinned_major_that_loses_support_stays() {
    let store = fresh_store();
    store.apply_preset(16).unwrap();
    let fetch = server(&[17, 18], &[("17.0.1", 17, 1)], &key());
    let notice = check(&store, &fetch, "mem://list.json", &trusted())
        .unwrap()
        .unwrap();
    assert!(notice.contains("fixed to it"), "{notice}");
    let state = store.state().unwrap();
    assert_eq!(state.current, first());
    assert_eq!(state.pinned_major(), Some(16));
    assert!(!store.switch_pending());
}

#[test]
fn fr14_the_installer_pin_is_applied_once() {
    use dsa_host_core::update::versions::Channel;
    let store = fresh_store();
    store.apply_preset(16).unwrap();
    store.choose(Channel::Latest, false).unwrap();
    // The same preset installer run again (a repair, or an update to the same preset) leaves
    // the user's later choice as it is.
    assert_eq!(store.apply_preset(16).unwrap(), None);
    let state = store.state().unwrap();
    assert_eq!(state.channel, Channel::Latest);
    assert_eq!(state.pinned_major(), None);
}

#[test]
fn fr14_a_pin_below_the_running_major_erases_nothing() {
    use dsa_host_core::update::versions::Channel;
    let store = fresh_store();
    store.choose(Channel::Major(17), false).unwrap();
    let fetch = server(&[16, 17], &[("17.0.1", 17, 1)], &key());
    check(&store, &fetch, "mem://list.json", &trusted()).unwrap();
    store.confirm().unwrap();
    let notice = store.apply_preset(16).unwrap().unwrap();
    assert!(notice.contains("Android 17 is kept"), "{notice}");
    let state = store.state().unwrap();
    assert_eq!(state.current.android_major, 17);
    assert_eq!(state.channel, Channel::Major(17));
    assert!(!state.older_allowed);
}

#[test]
fn fr14_a_default_install_writes_no_pin() {
    let store = fresh_store();
    let state = store.state().unwrap();
    assert_eq!(state.preset_major, None);
    assert_eq!(state.pinned_major(), None);
}

/// Waits until the user's news satisfies `wanted`, and returns it.
fn wait_for_notice_that(android: &UpdatingAndroid, wanted: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    // A ring counted after the look makes the wait return at once, so nothing is missed.
    let mut seen = 0;
    loop {
        let notice = android.update_notice().unwrap_or_default();
        if wanted(&notice) {
            return notice;
        }
        assert!(Instant::now() < deadline, "the last news was: {notice}");
        changed().wait_until(&mut seen, Some(deadline));
    }
}

#[test]
fn fr14_a_newer_downloaded_image_replaces_a_stalled_trial_image_and_android_restarts_into_it() {
    // 16.0.1 started here, but never under this DSA's protocol definition, so a trial cannot
    // go back to it.
    let store = fresh_store();
    let root = store
        .image_dir("x")
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap()
        .to_path_buf();
    std::fs::remove_file(root.join(dsa_host_core::update::store::SCHEMAS_FILE)).unwrap();
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();

    let (listener, mut connector) = memory::pair();
    let secret = Arc::new(Mutex::new(None));
    let session = Arc::new(watched(Session::new(
        StoreLauncher {
            store: Arc::clone(&store),
            broken: Vec::new(),
            other_keys: false,
            host_refuses: false,
            secret: Arc::clone(&secret),
            boots: Default::default(),
        },
        Box::new(listener),
        ControlHandshake::new("test host", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            agent_timeout: Duration::from_millis(100),
            ..SessionConfig::default()
        },
    )));
    let check_now = Arc::new(CheckNow::default());
    let android = Arc::new(UpdatingAndroid {
        session,
        store: Arc::clone(&store),
        notices: watched_notices(),
        boot_timeout: WAIT,
        trial_running: Arc::new(AtomicBool::new(false)),
        rollback: watched_rollback(),
        image_restart: watched_restart(),
        check_now: Arc::clone(&check_now),
    });
    dsa_host_core::update::service::follow_waiting_image(&android, Duration::from_millis(50));
    android.start();

    // Android finishes booting from 16.0.2, but its agent never connects: the session stalls
    // for the image's sake.
    let (_first, first_secret) = daemon_of_next_boot(&mut connector, &secret, None, false);
    let notice = wait_for_notice_that(&android, |notice| notice.contains("did not start"));
    assert!(
        notice.contains("16.0.2")
            && notice.contains("recorded as failed")
            && notice.contains("16.0.1")
            && notice.contains("newer Android image replaces it")
            && notice.contains("dsa android install-image")
            && notice.contains("Installing DSA again"),
        "{notice}"
    );
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.2");
    assert!(state.failed_trial().is_some(), "recorded as failed");
    assert!(check_now.take(), "a newer image is looked for at once");
    assert_eq!(android.session.state(), SessionState::Stalled);

    // The check finds 16.0.3, which takes 16.0.2's place.
    check(
        &store,
        &server(&[16], &[("16.0.2", 16, 2), ("16.0.3", 16, 3)], &key()),
        "mem://list.json",
        &trusted(),
    )
    .unwrap();
    let state = store.state().unwrap();
    assert_eq!(state.current.version, "16.0.3");
    assert!(state.on_trial);
    assert_eq!(state.previous, Some(first()));
    assert_eq!(state.failed, ["16.0.2"]);

    // The stalled Android restarts into it by itself, and it is kept once it has started.
    let (_second, _) = daemon_of_next_boot(&mut connector, &secret, Some(&first_secret), true);
    let notice = wait_for_notice_that(&android, |notice| notice.contains("updated to 16.0.3"));
    assert_eq!(notice, "Android was updated to 16.0.3");
    let state = store.state().unwrap();
    assert!(!state.on_trial);
    assert_eq!(state.previous, Some(first()));
}
