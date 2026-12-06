//! The watch of the status tells a client the state of its Android and its VM when it begins
//! and at each change, without the client asking, and sends nothing, and wakes for nothing,
//! while nothing changes. A save of settings is told on the same watch. The followers that
//! used to ask every so often (the window managers, the crash watch) take it from there.

use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::app_windows::AppWindowSettings;
use dsa_host_core::host_api::{
    HostApiClient, HostApiService, ServiceFacts, StatusNews, StatusNow, UserAndroid,
};
use dsa_host_core::host_api_conformance::{FakeAndroids, RunningService};
use dsa_host_core::session::SessionState;
use dsa_transport::local::{self, MemoryLocalConnector, Peer};
use dsa_transport::{Connection, Connector, Stop, TransportError};

const WAIT: Duration = Duration::from_secs(10);

/// How long each check leaves the watch alone. The loops it replaces asked every 100 ms to
/// 2 s, so a timer of the stream's own would show within it.
const QUIET: Duration = Duration::from_millis(600);

struct As(MemoryLocalConnector, &'static str);

impl Connector for As {
    fn connect(&mut self, _: Duration) -> Result<Box<dyn Connection>, TransportError> {
        self.0.connect_as(Peer {
            user: self.1.into(),
            administrator: false,
        })
    }
}

fn service() -> (RunningService, Arc<FakeAndroids>, MemoryLocalConnector) {
    let (listener, connector) = local::pair();
    let androids = Arc::new(FakeAndroids::default());
    let service = HostApiService::new(androids.clone(), "test service").with_settings(
        Arc::new(dsa_host_core::settings::MemorySettings::default()),
        ServiceFacts::default(),
    );
    (
        RunningService::start_service(Box::new(listener), service),
        androids,
        connector,
    )
}

fn status(news: Option<StatusNews>) -> StatusNow {
    match news {
        Some(StatusNews::Status(now)) => now,
        other => panic!("expected the status, got {other:?}"),
    }
}

#[test]
fn nfr3_a_watch_tells_the_state_at_once_and_each_change_and_nothing_in_between() {
    let (_service, androids, connector) = service();
    let client = HostApiClient::connect(&mut As(connector, "alice"), "test", WAIT).unwrap();
    let mut stream = client.watch_status().unwrap();

    // The state as it is, without asking.
    let first = status(stream.next(WAIT).unwrap());
    assert_eq!(
        first,
        StatusNow {
            state: SessionState::Stopped,
            last_reason: Some("stopped on request".into()),
            vm_id: None,
            update_notice: None,
            problem: None,
            program_update: None,
        }
    );
    let android = androids
        .of("alice")
        .expect("the watch made alice's Android");

    // Nothing while nothing changes: no frame, and the stream does not even look.
    let looks = *android.state_looks.lock().unwrap();
    assert!(
        matches!(stream.next(QUIET), Ok(None)),
        "the watch said something while nothing changed"
    );
    let idle_looks = *android.state_looks.lock().unwrap() - looks;
    assert_eq!(
        idle_looks, 0,
        "an idle watch read the state {idle_looks} times in {QUIET:?}"
    );

    // A start: the new state and its VM come at once.
    let started = Instant::now();
    android.start();
    let running = status(stream.next(WAIT).unwrap());
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "the start was told after {:?}",
        started.elapsed()
    );
    assert_eq!(running.state, SessionState::Active);
    assert_eq!(running.vm_id.as_deref(), Some("fake-vm-id-1234"));
    assert_eq!(running.last_reason, None);
    assert!(
        matches!(stream.next(QUIET), Ok(None)),
        "one change, one frame"
    );

    // Each later change, in order.
    for state in [
        SessionState::Dozing,
        SessionState::Active,
        SessionState::Stopped,
    ] {
        android.set_state(state);
        let now = status(stream.next(WAIT).unwrap());
        assert_eq!(now.state, state);
        assert_eq!(now.vm_id.is_some(), state == SessionState::Active);
    }
    // Setting the state it has is no change.
    android.set_state(SessionState::Stopped);
    assert!(
        matches!(stream.next(QUIET), Ok(None)),
        "no change, no frame"
    );
}

#[test]
fn nfr3_a_save_of_settings_is_told_on_the_watch() {
    let (_service, _androids, connector) = service();
    let client = HostApiClient::connect(&mut As(connector.clone(), "bob"), "test", WAIT).unwrap();
    let mut stream = client.watch_status().unwrap();
    status(stream.next(WAIT).unwrap());
    assert!(matches!(stream.next(QUIET), Ok(None)));

    let mut settings = HostApiClient::connect(&mut As(connector, "bob"), "test", WAIT).unwrap();
    settings
        .set_app_window_settings(&AppWindowSettings {
            package_name: "com.example.app".into(),
            fixed_size: true,
            ..AppWindowSettings::default()
        })
        .unwrap();
    assert_eq!(
        stream.next(WAIT).unwrap(),
        Some(StatusNews::SettingsChanged)
    );
    assert!(
        matches!(stream.next(QUIET), Ok(None)),
        "one save, one frame"
    );
}

#[test]
fn fr45_a_change_of_the_organization_policy_is_told_on_the_watch() {
    use dsa_host_core::org_policy::{
        names, ManagedSettings, OrgPolicy, OrganizationPolicy, PolicyValue,
    };
    use dsa_host_core::settings::{MemorySettings, SettingsStore};

    let (listener, connector) = local::pair();
    let policy = OrganizationPolicy::fixed(OrgPolicy::default());
    let store: Arc<dyn SettingsStore> = Arc::new(ManagedSettings::new(
        Arc::new(MemorySettings::default()),
        Arc::clone(&policy),
    ));
    let service = HostApiService::new(Arc::new(FakeAndroids::default()), "test service")
        .with_settings(store, ServiceFacts::default())
        .with_organization_policy(Arc::clone(&policy));
    let _service = RunningService::start_service(Box::new(listener), service);
    let client = HostApiClient::connect(&mut As(connector, "dave"), "test", WAIT).unwrap();
    let mut stream = client.watch_status().unwrap();
    status(stream.next(WAIT).unwrap());
    assert!(matches!(stream.next(QUIET), Ok(None)));

    // The organization sets an install policy: the settings apps hear of it at once, as of a
    // save, and show it locked without starting again or asking on a timer.
    policy.set(OrgPolicy::from_values(&[(
        names::INSTALL_POLICY.to_string(),
        PolicyValue::Text("no-sideload".into()),
    )]));
    assert_eq!(
        stream.next(WAIT).unwrap(),
        Some(StatusNews::SettingsChanged)
    );
    assert!(
        matches!(stream.next(QUIET), Ok(None)),
        "one change, one frame"
    );

    // The same policy again is no change.
    policy.set(OrgPolicy::from_values(&[(
        names::INSTALL_POLICY.to_string(),
        PolicyValue::Text("no-sideload".into()),
    )]));
    assert!(
        matches!(stream.next(QUIET), Ok(None)),
        "no change, no frame"
    );
}

#[test]
fn nfr3_a_saved_key_map_is_told_on_the_watch_so_no_window_reads_it_on_a_timer() {
    use dsa_host_core::key_map::{ControlKind, KeyControl, KeyMap};
    let (_service, _androids, connector) = service();
    let client = HostApiClient::connect(&mut As(connector.clone(), "gina"), "test", WAIT).unwrap();
    let mut stream = client.watch_status().unwrap();
    status(stream.next(WAIT).unwrap());
    assert!(matches!(stream.next(QUIET), Ok(None)));

    let mut games = HostApiClient::connect(&mut As(connector, "gina"), "test", WAIT).unwrap();
    games
        .set_key_map(&KeyMap {
            package_name: "com.example.game".into(),
            on: true,
            controls: vec![KeyControl {
                keys: vec![dsa_host_core::keys::keycode::SPACE],
                ..KeyControl::new(ControlKind::Tap, 0.75, 0.5)
            }],
        })
        .unwrap();
    assert_eq!(
        stream.next(WAIT).unwrap(),
        Some(StatusNews::SettingsChanged)
    );
    assert!(
        matches!(stream.next(QUIET), Ok(None)),
        "one save, one frame"
    );
}

#[test]
fn nfr3_a_follower_hears_the_state_without_asking_and_ends_at_once_on_stop() {
    let (_service, androids, connector) = service();
    let stop = Stop::new();
    let (heard, news) = mpsc::channel();
    let follower = {
        let stop = stop.clone();
        let connector = connector.clone();
        thread::spawn(move || {
            let mut connector = As(connector, "carol");
            dsa_host_core::follower::follow_status(
                &stop,
                &mut dsa_host_core::follower::NoStarts,
                || HostApiClient::connect(&mut connector, "test", WAIT).map_err(|e| e.to_string()),
                |said| {
                    let _ = heard.send(said);
                },
                |why| panic!("the follower lost the service: {why}"),
            )
        })
    };
    let first = status(news.recv_timeout(WAIT).ok());
    assert_eq!(first.state, SessionState::Stopped);
    let android = androids
        .of("carol")
        .expect("the watch made carol's Android");
    android.start();
    assert_eq!(
        status(news.recv_timeout(WAIT).ok()).state,
        SessionState::Active
    );
    assert!(
        news.recv_timeout(QUIET).is_err(),
        "the follower heard something while nothing changed"
    );

    let stopped = Instant::now();
    stop.stop();
    follower.join().unwrap();
    assert!(
        stopped.elapsed() < Duration::from_millis(500),
        "the follower ended {:?} after the stop",
        stopped.elapsed()
    );
}

#[test]
fn fr4_the_presence_follows_the_watch_and_reads_settings_when_it_begins_and_at_a_save() {
    use dsa_host_core::android_presence::{follow_in_background, SharedPresence};
    let (_service, androids, connector) = service();
    let stop = Stop::new();
    let presence = SharedPresence::with_linger(Duration::from_secs(60));
    let (read, reads) = mpsc::channel();
    let mut connect = As(connector.clone(), "dave");
    let follower = follow_in_background(
        move || HostApiClient::connect(&mut connect, "test", WAIT).map_err(|e| e.to_string()),
        Box::new(dsa_host_core::follower::NoStarts),
        Arc::clone(&presence),
        stop.clone(),
        move || {
            let _ = read.send(());
        },
    )
    .unwrap();
    reads
        .recv_timeout(WAIT)
        .expect("the settings are read as the watch begins");
    assert!(!presence.renderer_wanted());
    let android = androids.of("dave").expect("the watch made dave's Android");
    android.start();
    assert!(presence.wait_wanted(WAIT), "the start reached the presence");
    assert!(
        reads.recv_timeout(QUIET).is_err(),
        "a change of state is not a reason to read the settings"
    );

    let mut settings = HostApiClient::connect(&mut As(connector, "dave"), "test", WAIT).unwrap();
    settings
        .set_app_window_settings(&AppWindowSettings {
            package_name: "com.example.app".into(),
            fixed_size: true,
            ..AppWindowSettings::default()
        })
        .unwrap();
    reads
        .recv_timeout(WAIT)
        .expect("the settings are read again after a save");

    stop.stop();
    follower.join().unwrap();
}

/// Starts a test sets off by hand: each `wait` returns when the test sends, or once the test
/// lets go of its end.
struct StartsByHand {
    started: mpsc::Receiver<()>,
    arms: Arc<std::sync::atomic::AtomicUsize>,
}

impl dsa_host_core::follower::ServiceStarts for StartsByHand {
    fn arm(&mut self) {
        self.arms.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn wait(&mut self, _stop: &Stop) {
        let _ = self.started.recv();
    }
}

#[test]
fn nfr3_a_follower_that_cannot_reach_the_service_tries_again_only_when_it_starts() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_service, _androids, connector) = service();
    let stop = Stop::new();
    let (start, started) = mpsc::channel();
    let arms = Arc::new(AtomicUsize::new(0));
    let tries = Arc::new(AtomicUsize::new(0));
    let (heard, news) = mpsc::channel();
    let follower = {
        let (stop, arms, tries) = (stop.clone(), Arc::clone(&arms), Arc::clone(&tries));
        thread::spawn(move || {
            let mut connector = As(connector, "erin");
            let mut starts = StartsByHand { started, arms };
            dsa_host_core::follower::follow_status(
                &stop,
                &mut starts,
                || {
                    // The service is away for the first try.
                    if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                        return Err("the service is not listening".into());
                    }
                    HostApiClient::connect(&mut connector, "test", WAIT).map_err(|e| e.to_string())
                },
                |said| {
                    let _ = heard.send(said);
                },
                |_| {},
            )
        })
    };
    assert!(
        news.recv_timeout(QUIET).is_err(),
        "the follower heard a status from a service it could not reach"
    );
    assert_eq!(
        tries.load(Ordering::SeqCst),
        1,
        "tried again without a start"
    );
    assert_eq!(arms.load(Ordering::SeqCst), 1, "armed once, before the try");

    start.send(()).unwrap();
    assert_eq!(
        status(news.recv_timeout(WAIT).ok()).state,
        SessionState::Stopped
    );
    assert_eq!(tries.load(Ordering::SeqCst), 2, "one try for the start");
    assert_eq!(
        arms.load(Ordering::SeqCst),
        2,
        "armed before the second try"
    );

    stop.stop();
    drop(start);
    follower.join().unwrap();
}

#[test]
fn nfr3_the_service_hears_of_every_users_android_changing_and_of_one_made() {
    use dsa_host_core::host_api::{PerUser, UserAndroids};
    use dsa_host_core::host_api_conformance::FakeAndroid;
    use dsa_host_core::queue::Bell;
    let made: Arc<std::sync::Mutex<Vec<Arc<FakeAndroid>>>> = Arc::default();
    let androids = {
        let made = Arc::clone(&made);
        PerUser::new(move |_: &str| {
            let android = Arc::new(FakeAndroid::new());
            made.lock().unwrap().push(Arc::clone(&android));
            Ok(android as Arc<dyn UserAndroid>)
        })
    };
    let first = androids.android("frank").unwrap();
    let bell = Bell::new();
    androids.ring_on_change(&bell);
    let mut seen = 0;
    let mut rang = || {
        let before = seen;
        bell.wait_until(&mut seen, Some(Instant::now()));
        seen != before
    };
    assert!(!rang(), "nothing changed yet");
    // A change of an Android made before the bell was given.
    first.start();
    assert!(rang(), "a start of an existing Android rang");
    // An Android made after: its making rings, and so does its change.
    androids.android("grace").unwrap();
    assert!(rang(), "a new Android rang");
    let second = Arc::clone(&made.lock().unwrap()[1]);
    second.set_state(SessionState::Active);
    assert!(rang(), "a change of the new Android rang");
    assert!(!rang(), "and nothing more");
}
