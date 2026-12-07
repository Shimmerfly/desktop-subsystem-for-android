//! An accept loop whose listener fails for itself, not for one client: it sleeps until one of
//! the connections it serves ends and gives back what it held, then asks the listener again;
//! with none open, it ends with the failure. It never pauses a fixed time and tries again,
//! which the local API once did (200 ms after every such failure, for as long as it lasted).

use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use dsa_host_core::accept_wait::{Held, Release};
use dsa_host_core::host_api::HostApiService;
use dsa_host_core::host_api_conformance::FakeAndroids;
use dsa_transport::local::{LocalListener, Peer};
use dsa_transport::{memory, Closer, Connection, Connector, Listener, Stop, TransportError};

/// How long a test waits for what comes at once before it calls the loop stuck.
const WAIT: Duration = Duration::from_secs(10);

type Accepted = Result<(Box<dyn Connection>, Peer), TransportError>;

fn out_of_handles() -> TransportError {
    TransportError::Io {
        kind: std::io::ErrorKind::Other,
        message: "the process has no handle left for a new connection".into(),
    }
}

fn peer() -> Peer {
    Peer {
        user: "test".into(),
        administrator: false,
    }
}

/// Both ends of one connection: the one the service serves, and the client's.
fn connection() -> (Box<dyn Connection>, Box<dyn Connection>) {
    let (mut listener, mut connector) = memory::pair();
    let client = connector.connect(Duration::ZERO).unwrap();
    let served = listener.accept(Some(Duration::ZERO)).unwrap();
    (served, client)
}

/// A listener that answers each accept with the next of its answers, says on `asked` how many
/// times it has been asked, and reports itself closed once the answers run out. It never
/// waits, so a loop that asks it again shows at once.
struct Scripted {
    answers: VecDeque<Accepted>,
    asked: mpsc::Sender<usize>,
    count: usize,
}

impl Scripted {
    fn new(answers: Vec<Accepted>) -> (Scripted, mpsc::Receiver<usize>) {
        let (asked, calls) = mpsc::channel();
        (
            Scripted {
                answers: answers.into(),
                asked,
                count: 0,
            },
            calls,
        )
    }
}

impl LocalListener for Scripted {
    fn accept(&mut self, _timeout: Option<Duration>) -> Accepted {
        self.count += 1;
        let _ = self.asked.send(self.count);
        self.answers
            .pop_front()
            .unwrap_or(Err(TransportError::Closed))
    }

    fn closer(&self) -> Closer {
        Closer::new(|| {})
    }
}

/// Serves `listener` on a thread of its own; the receiver gets what `serve` returned.
fn serve(listener: Scripted, stop: Stop) -> mpsc::Receiver<Result<(), TransportError>> {
    let service = Arc::new(HostApiService::new(
        Arc::new(FakeAndroids::default()),
        "dsa-host test",
    ));
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(service.serve(Box::new(listener), stop));
    });
    finished
}

#[test]
fn nfr5_a_listener_that_fails_with_no_connection_open_ends_the_local_api_with_its_failure() {
    let (listener, asked) = Scripted::new(vec![Err(out_of_handles())]);
    let served = serve(listener, Stop::new());
    assert_eq!(served.recv_timeout(WAIT), Ok(Err(out_of_handles())));
    // Nothing it serves could give back what the listener lacks: it was asked once. A loop
    // that paused and tried again would have asked it a second time.
    assert_eq!(asked.try_iter().collect::<Vec<_>>(), [1]);
}

#[test]
fn nfr5_a_listener_that_fails_while_a_connection_is_open_is_asked_again_when_that_connection_ends()
{
    let (served_end, client) = connection();
    let (listener, asked) = Scripted::new(vec![Ok((served_end, peer())), Err(out_of_handles())]);
    let served = serve(listener, Stop::new());
    assert_eq!(asked.recv_timeout(WAIT), Ok(1));
    assert_eq!(asked.recv_timeout(WAIT), Ok(2));
    // The connection ends, and what it held is given back: the listener is asked again.
    drop(client);
    assert_eq!(asked.recv_timeout(WAIT), Ok(3));
    // Its third answer is that it has ended, which ends the loop without a failure.
    assert_eq!(served.recv_timeout(WAIT), Ok(Ok(())));
}

#[test]
fn nfr5_the_stop_ends_the_wait_for_a_connection_to_end() {
    let (served_end, _client) = connection();
    let (listener, asked) = Scripted::new(vec![Ok((served_end, peer())), Err(out_of_handles())]);
    let stop = Stop::new();
    let served = serve(listener, stop.clone());
    assert_eq!(asked.recv_timeout(WAIT), Ok(1));
    assert_eq!(asked.recv_timeout(WAIT), Ok(2));
    stop.stop();
    assert_eq!(served.recv_timeout(WAIT), Ok(Ok(())));
    assert_eq!(
        asked.try_iter().count(),
        0,
        "the listener was asked after the stop"
    );
}

#[test]
fn nfr5_a_loop_that_holds_no_connection_has_nothing_to_wait_for() {
    let held = Held::new();
    assert_eq!(held.wait_for_release(held.mark()), Release::NothingHeld);
}

#[test]
fn nfr5_a_connection_that_ended_since_the_mark_is_a_reason_to_try_again_at_once() {
    let held = Held::new();
    let mark = held.mark();
    // It ends while the accept fails, before the loop waits.
    drop(held.hold());
    assert_eq!(held.count(), 0);
    assert_eq!(held.wait_for_release(mark), Release::Released);
    // From a newer mark, the same end is old news.
    assert_eq!(held.wait_for_release(held.mark()), Release::NothingHeld);
}

#[test]
fn nfr5_the_wait_ends_when_a_held_connection_ends_or_the_closer_is_used() {
    let held = Held::new();
    let first = held.hold();
    let second = held.hold();
    assert_eq!(held.count(), 2);
    let mark = held.mark();
    let waiting = Arc::clone(&held);
    let (done, woke) = mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(waiting.wait_for_release(mark));
    });
    drop(first);
    assert_eq!(woke.recv_timeout(WAIT), Ok(Release::Released));

    let mark = held.mark();
    let waiting = Arc::clone(&held);
    let (done, woke) = mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(waiting.wait_for_release(mark));
    });
    held.closer().close();
    assert_eq!(woke.recv_timeout(WAIT), Ok(Release::Ended));
    // Every later wait ends at once too.
    assert_eq!(held.wait_for_release(held.mark()), Release::Ended);
    drop(second);
}
