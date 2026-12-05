//! The local API's streams wait with no timer: an idle stream does not wake, what Android
//! sends goes out as it comes, a client that goes away ends its stream at once, and so does a
//! service that stops.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::host_api::HostApiClient;
use dsa_host_core::host_api_conformance::{FakeAndroids, RunningService};
use dsa_host_core::notifications::{Notification, NotificationEvent};
use dsa_host_core::tasks::{Task, TaskEvent};
use dsa_transport::local::{self, MemoryLocalConnector, Peer};
use dsa_transport::{Connection, Connector, TransportError};

const WAIT: Duration = Duration::from_secs(10);

/// How long each check leaves a stream alone. The loops this replaces woke every 5 to 100 ms,
/// so a timer would show many times within it.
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
    let service = RunningService::start(Box::new(listener), androids.clone());
    (service, androids, connector)
}

#[test]
fn nfr3_an_idle_stream_does_not_wake_and_what_comes_goes_out_at_once() {
    let (_service, androids, connector) = service();
    let client = HostApiClient::connect(&mut As(connector, "alice"), "test", WAIT).unwrap();
    let mut stream = client.watch_notifications().unwrap();
    let android = androids
        .of("alice")
        .expect("the watch made alice's Android");
    // The stream looks for untold update news once as it starts, and again only when
    // something rings it.
    thread::sleep(Duration::from_millis(100));
    let looks = *android.update_alert_looks.lock().unwrap();
    thread::sleep(QUIET);
    let idle_looks = *android.update_alert_looks.lock().unwrap() - looks;
    assert_eq!(
        idle_looks, 0,
        "an idle notification stream woke {idle_looks} times in {QUIET:?}"
    );

    let posted = Instant::now();
    android.notify(NotificationEvent::Posted(Notification {
        key: "k".into(),
        title: "news".into(),
        ..Notification::default()
    }));
    let event = stream
        .next(WAIT)
        .unwrap()
        .expect("the notification arrives");
    assert!(matches!(event, NotificationEvent::Posted(_)));
    assert!(
        posted.elapsed() < Duration::from_millis(500),
        "the notification took {:?}",
        posted.elapsed()
    );
}

#[test]
fn pr5_a_client_that_goes_away_ends_its_stream_at_once() {
    let (_service, androids, connector) = service();
    let client = HostApiClient::connect(&mut As(connector, "bob"), "test", WAIT).unwrap();
    let stream = client.watch_tasks().unwrap();
    let android = androids.of("bob").expect("the watch made bob's Android");
    android.publish(TaskEvent::Updated(Task {
        task_id: 4,
        ..Task::default()
    }));
    thread::sleep(Duration::from_millis(100));
    assert_eq!(android.task_watchers(), 1);

    let gone = Instant::now();
    drop(stream);
    while android.task_watchers() != 0 {
        assert!(
            gone.elapsed() < WAIT,
            "the stream outlived its client by {:?}",
            gone.elapsed()
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        gone.elapsed() < Duration::from_millis(100),
        "the stream ended {:?} after its client went away",
        gone.elapsed()
    );
}

#[test]
fn pr5_a_stopped_service_ends_its_streams_at_once() {
    let (service, _androids, connector) = service();
    let client = HostApiClient::connect(&mut As(connector, "carol"), "test", WAIT).unwrap();
    let mut stream = client.watch_tasks().unwrap();
    assert!(matches!(stream.next(Duration::from_millis(100)), Ok(None)));

    let stopped = Instant::now();
    drop(service);
    let ended = stream.next(WAIT);
    assert!(
        ended.is_err(),
        "the stream went on after the service stopped"
    );
    assert!(
        stopped.elapsed() < Duration::from_secs(1),
        "the stream ended {:?} after the stop",
        stopped.elapsed()
    );
}
