//! The shared framing, over a real loopback socket.
//!
//! The production transports (hvsocket, vsock) open their sockets differently but frame
//! through the same `FramedConnection`, so the conformance suite runs here against a TCP
//! loopback socket, which every CI machine has. TCP is a test vehicle only; nothing in
//! the product listens on TCP.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_transport::stream::{
    accept_when_ready, shut_down_both_ways, FramedConnection, RawStreamConnection, Readiness,
    StreamSocket,
};
use dsa_transport::{Closer, Connection, Connector, Listener, TransportError, MAX_FRAME_LEN};

struct Tcp(TcpStream);

impl Read for Tcp {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Tcp {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl StreamSocket for Tcp {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }
    fn shutdown(&mut self) {
        shut_down_both_ways(|how| self.0.shutdown(how));
    }
    fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Tcp)
    }
}

/// The standard library has no readiness wait for a TCP listener, so the fixture accepts
/// on a thread of its own, blocked in `accept`, and hands each connection over a channel
/// that the closer can also end. The thread is the test vehicle's, not the product's.
struct TcpLoopbackListener {
    accepted: Receiver<Option<TcpStream>>,
    wake: Arc<Mutex<Sender<Option<TcpStream>>>>,
    closed: Arc<AtomicBool>,
}

impl Listener for TcpLoopbackListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(TransportError::Closed);
        }
        let next = match timeout {
            None => self.accepted.recv().map_err(|_| TransportError::Closed)?,
            Some(timeout) => match self.accepted.recv_timeout(timeout) {
                Ok(next) => next,
                Err(RecvTimeoutError::Timeout) => return Err(TransportError::Timeout),
                Err(RecvTimeoutError::Disconnected) => return Err(TransportError::Closed),
            },
        };
        match next {
            Some(stream) if !self.closed.load(Ordering::SeqCst) => {
                Ok(Box::new(FramedConnection::new(Tcp(stream))))
            }
            _ => Err(TransportError::Closed),
        }
    }

    fn closer(&self) -> Closer {
        let (wake, closed) = (Arc::clone(&self.wake), Arc::clone(&self.closed));
        Closer::new(move || {
            closed.store(true, Ordering::SeqCst);
            let _ = wake.lock().unwrap().send(None);
        })
    }
}

struct TcpLoopbackConnector(std::net::SocketAddr);

impl Connector for TcpLoopbackConnector {
    fn connect(&mut self, timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        let stream = TcpStream::connect_timeout(&self.0, timeout)?;
        Ok(Box::new(FramedConnection::new(Tcp(stream))))
    }
}

fn tcp_pair() -> (Box<dyn Listener>, Box<dyn Connector>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let (send, accepted) = mpsc::channel();
    let wake = Arc::new(Mutex::new(send.clone()));
    std::thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            if send.send(Some(stream)).is_err() {
                return;
            }
        }
    });
    (
        Box::new(TcpLoopbackListener {
            accepted,
            wake,
            closed: Arc::default(),
        }),
        Box::new(TcpLoopbackConnector(address)),
    )
}

// Winsock does not wake a read blocked on a TCP socket when another thread shuts it down,
// so this vehicle leaves out the check of a connection's closer; the product's transports
// each run it.
dsa_transport::transport_conformance!(framing_only: tcp_pair());

/// The shared accept sleeps in the platform's wait between tries and tries again only when
/// that wait says a connection may be there: an idle listener makes no calls in between.
#[test]
fn nfr3_an_idle_listener_waits_without_waking() {
    let tries = std::cell::Cell::new(0);
    let waits = std::cell::RefCell::new(Vec::new());
    let script = std::cell::RefCell::new(vec![Readiness::Ready, Readiness::Closed]);
    let result: Result<(), TransportError> = accept_when_ready(
        None,
        || {
            tries.set(tries.get() + 1);
            Err(io::ErrorKind::WouldBlock.into())
        },
        |timeout| {
            waits.borrow_mut().push(timeout);
            if timeout == Some(Duration::ZERO) {
                // The first look, before any try: nothing waits yet.
                return Ok(Readiness::TimedOut);
            }
            Ok(script.borrow_mut().remove(0))
        },
    );
    assert_eq!(result, Err(TransportError::Closed));
    // One look, then one wait with no limit per try: never a timed wait or a spin.
    assert_eq!(tries.get(), 2);
    assert_eq!(*waits.borrow(), [Some(Duration::ZERO), None, None]);
}

#[test]
fn pr1_a_closed_listener_is_reported_before_a_waiting_connection_is_taken() {
    let result: Result<(), TransportError> =
        accept_when_ready(None, || Ok(()), |_| Ok(Readiness::Closed));
    assert_eq!(result, Err(TransportError::Closed));
}

/// A client that left before it was taken (the accept, or what the listener reads about the
/// client once it has it, reports the connection gone) is dropped: the shared accept sleeps
/// in the wait again and takes the next client, rather than reporting the listener closed.
#[test]
fn nfr5_a_client_that_left_before_it_was_accepted_does_not_end_the_accept() {
    let tries = std::cell::RefCell::new(vec![
        Err(io::Error::from(io::ErrorKind::ConnectionAborted)),
        Err(io::Error::from(io::ErrorKind::NotConnected)),
        Ok(7),
    ]);
    let waits = std::cell::RefCell::new(Vec::new());
    let result = accept_when_ready(
        None,
        || tries.borrow_mut().remove(0),
        |timeout| {
            waits.borrow_mut().push(timeout);
            Ok(if timeout == Some(Duration::ZERO) {
                Readiness::TimedOut
            } else {
                Readiness::Ready
            })
        },
    );
    assert_eq!(result, Ok(7));
    // Each client that left is followed by a wait, never by a spin of tries.
    assert_eq!(*waits.borrow(), [Some(Duration::ZERO), None, None]);
}

/// Only the listener's closer ends an accept with `Closed`: a failed wait on the listening
/// socket is reported as the failure it is, even when its kind would read as a closed
/// connection.
#[test]
fn nfr5_a_failed_wait_is_not_read_as_a_closed_listener() {
    let result: Result<(), TransportError> = accept_when_ready(
        None,
        || Err(io::ErrorKind::WouldBlock.into()),
        |timeout| {
            if timeout == Some(Duration::ZERO) {
                return Ok(Readiness::TimedOut);
            }
            Err(io::ErrorKind::NotConnected.into())
        },
    );
    assert!(
        matches!(
            result,
            Err(TransportError::Io {
                kind: io::ErrorKind::NotConnected,
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn pr1_a_timed_accept_reports_the_timeout_its_wait_found() {
    let result: Result<(), TransportError> = accept_when_ready(
        Some(Duration::from_secs(5)),
        || Err(io::ErrorKind::WouldBlock.into()),
        |_| Ok(Readiness::TimedOut),
    );
    assert_eq!(result, Err(TransportError::Timeout));
}

/// A raw socket on the far side, so a test can put arbitrary bytes on the wire.
fn framed_and_raw() -> (Box<dyn Connection>, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let raw = TcpStream::connect(listener.local_addr().unwrap()).expect("connect");
    let (accepted, _) = listener.accept().expect("accept");
    (Box::new(FramedConnection::new(Tcp(accepted))), raw)
}

#[test]
fn pr1_a_frame_split_across_timeouts_is_reassembled() {
    let (mut framed, mut raw) = framed_and_raw();
    let mut wire = 5u32.to_le_bytes().to_vec();
    wire.extend_from_slice(b"hello");
    for byte in &wire[..6] {
        raw.write_all(&[*byte]).unwrap();
        assert_eq!(
            framed.recv(Some(Duration::from_millis(20))),
            Err(TransportError::Timeout)
        );
    }
    raw.write_all(&wire[6..]).unwrap();
    assert_eq!(
        framed.recv(Some(Duration::from_secs(10))).unwrap(),
        b"hello"
    );
}

#[test]
fn pr1_an_oversized_length_from_the_peer_is_an_error_not_an_allocation() {
    let (mut framed, mut raw) = framed_and_raw();
    raw.write_all(&u32::MAX.to_le_bytes()).unwrap();
    assert_eq!(
        framed.recv(Some(Duration::from_secs(10))),
        Err(TransportError::FrameTooLarge {
            len: u32::MAX as usize,
            max: MAX_FRAME_LEN
        })
    );
    // The stream position is now unknown, so the connection is finished.
    assert_eq!(
        framed.recv(Some(Duration::from_secs(1))),
        Err(TransportError::Closed)
    );
}

#[test]
fn pr1_end_of_stream_inside_a_frame_is_reported_as_closed() {
    let (mut framed, mut raw) = framed_and_raw();
    raw.write_all(&10u32.to_le_bytes()).unwrap();
    raw.write_all(b"abc").unwrap();
    drop(raw);
    assert_eq!(
        framed.recv(Some(Duration::from_secs(10))),
        Err(TransportError::Closed)
    );
}

/// A connection whose read has reported the end of the stream still lets its socket go when
/// it is closed, so its peer sees the end at once rather than when the connection is dropped.
/// The window manager closes an app window program's connection this way after the closer
/// ended its read, and keeps it until the program exits, which it does only on that end.
#[test]
fn fr3_a_framed_connection_closed_after_its_end_was_read_ends_it_for_the_peer() {
    let (mut framed, mut raw) = framed_and_raw();
    // The timeout goes on before either end is shut: macOS refuses socket options
    // (`EINVAL`) on a socket shut in both directions, which `raw` is once the end arrives.
    raw.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    raw.shutdown(Shutdown::Write).expect("half close");
    assert_eq!(
        framed.recv(Some(Duration::from_secs(10))),
        Err(TransportError::Closed)
    );
    framed.close();
    let mut byte = [0u8; 1];
    assert_eq!(
        raw.read(&mut byte).expect("the end, not a timeout"),
        0,
        "the closed connection still held its socket"
    );
    drop(framed);
}

/// The same for a raw stream, which the renderer's guest connections use.
#[test]
fn pr1_a_raw_stream_closed_after_its_end_was_read_ends_it_for_the_peer() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let mut raw = TcpStream::connect(listener.local_addr().unwrap()).expect("connect");
    let (accepted, _) = listener.accept().expect("accept");
    let mut stream = RawStreamConnection::new(Tcp(accepted));
    // Before the shutdowns, as above.
    raw.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    raw.shutdown(Shutdown::Write).expect("half close");
    assert_eq!(
        stream.recv(Some(Duration::from_secs(10))),
        Err(TransportError::Closed)
    );
    stream.close();
    let mut byte = [0u8; 1];
    assert_eq!(
        raw.read(&mut byte).expect("the end, not a timeout"),
        0,
        "the closed stream still held its socket"
    );
    drop(stream);
}

/// A socket whose peer has gone and that refuses read timeouts, as macOS does once both
/// directions are shut down. It still holds one frame that arrived before.
struct ShutDownSocket {
    buffered: io::Cursor<Vec<u8>>,
}

impl Read for ShutDownSocket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.buffered.read(buf)
    }
}

impl Write for ShutDownSocket {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl StreamSocket for ShutDownSocket {
    fn set_read_timeout(&mut self, _: Option<Duration>) -> io::Result<()> {
        // What EINVAL maps to on macOS.
        Err(io::ErrorKind::InvalidInput.into())
    }
    fn shutdown(&mut self) {}
}

#[test]
fn pr1_a_socket_that_refuses_timeouts_after_the_peer_left_still_reports_closed() {
    let mut wire = 3u32.to_le_bytes().to_vec();
    wire.extend_from_slice(b"end");
    let mut connection = FramedConnection::new(ShutDownSocket {
        buffered: io::Cursor::new(wire),
    });
    assert_eq!(
        connection.recv(Some(Duration::from_secs(1))).unwrap(),
        b"end"
    );
    assert_eq!(
        connection.recv(Some(Duration::from_secs(1))),
        Err(TransportError::Closed)
    );
}

/// The host renderer replies to the guest while it waits for the guest's next bytes. With
/// one handle for both, every reply waited for the read to time out, and a Vulkan start
/// that makes thousands of round trips took minutes.
#[test]
fn pr3_a_raw_stream_sends_while_another_thread_waits_to_receive() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let mut guest = TcpStream::connect(listener.local_addr().unwrap()).expect("connect");
    let (accepted, _) = listener.accept().expect("accept");
    let mut host = RawStreamConnection::new(Tcp(accepted));
    let mut sender = host
        .try_clone_sender()
        .expect("a raw stream can share its socket");

    let reader = std::thread::spawn(move || host.recv(Some(Duration::from_secs(5))));
    std::thread::sleep(Duration::from_millis(100));

    let started = std::time::Instant::now();
    sender.send(b"reply").expect("send while the reader waits");
    let mut reply = [0u8; 5];
    guest
        .read_exact(&mut reply)
        .expect("the guest gets the reply");
    assert_eq!(&reply, b"reply");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );

    guest.write_all(b"next").expect("guest writes");
    assert_eq!(reader.join().unwrap().expect("the reader gets it"), b"next");
}

/// A TCP socket that counts how often its read timeout is set.
struct CountedTcp {
    inner: Tcp,
    timeouts: Arc<std::sync::atomic::AtomicUsize>,
}

impl Read for CountedTcp {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for CountedTcp {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl StreamSocket for CountedTcp {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.timeouts.fetch_add(1, Ordering::SeqCst);
        self.inner.set_read_timeout(timeout)
    }
    fn shutdown(&mut self) {
        self.inner.shutdown();
    }
    fn try_clone(&self) -> io::Result<Self> {
        Ok(CountedTcp {
            inner: self.inner.try_clone()?,
            timeouts: self.timeouts.clone(),
        })
    }
}

/// The host renderer reads a guest's command stream straight into its own buffer: each read
/// is one system call, with no buffer allocated and copied on the way, and the read timeout,
/// which never changes, is set once.
#[test]
fn pr3_a_raw_stream_reads_into_the_callers_buffer_with_one_call_a_read() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let mut guest = TcpStream::connect(listener.local_addr().unwrap()).expect("connect");
    let (accepted, _) = listener.accept().expect("accept");
    let timeouts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut host = RawStreamConnection::new(CountedTcp {
        inner: Tcp(accepted),
        timeouts: timeouts.clone(),
    });

    let mut buffer = [0u8; 16];
    for message in [&b"first"[..], b"second", b"third"] {
        guest.write_all(message).expect("guest writes");
        let mut got = Vec::new();
        while got.len() < message.len() {
            let read = host
                .recv_into(&mut buffer)
                .expect("a raw stream reads into a buffer")
                .expect("the guest's bytes");
            got.extend_from_slice(&buffer[..read]);
        }
        assert_eq!(got, message);
    }
    assert_eq!(timeouts.load(Ordering::SeqCst), 1);

    // An empty buffer reads nothing and waits for nothing.
    assert_eq!(host.recv_into(&mut []), Some(Ok(0)));

    // The end of the stream is an error, as with recv, and stays one.
    drop(guest);
    assert_eq!(
        host.recv_into(&mut buffer),
        Some(Err(TransportError::Closed))
    );
    assert_eq!(
        host.recv_into(&mut buffer),
        Some(Err(TransportError::Closed))
    );
}

/// A framed connection keeps its frames whole: it has no raw read, and the caller receives
/// frames.
#[test]
fn pr3_a_framed_connection_has_no_raw_read() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let _guest = TcpStream::connect(listener.local_addr().unwrap()).expect("connect");
    let (accepted, _) = listener.accept().expect("accept");
    let mut host = FramedConnection::new(Tcp(accepted));
    assert!(host.recv_into(&mut [0u8; 4]).is_none());
}

/// The window manager hands each app window a frame from the renderer's thread while
/// another thread waits for what the window says back.
#[test]
fn pr1_a_framed_connection_sends_from_a_clone_while_another_thread_receives() {
    let (mut listener, mut connector) = tcp_pair();
    let mut near = connector.connect(Duration::from_secs(5)).expect("connect");
    let mut far = listener
        .accept(Some(Duration::from_secs(5)))
        .expect("accept");
    let mut sender = near
        .try_clone_sender()
        .expect("a framed connection can share its socket");
    let reader = std::thread::spawn(move || near.recv(Some(Duration::from_secs(5))));
    std::thread::sleep(Duration::from_millis(50));
    let big = vec![7u8; 200_000];
    sender.send(b"first").expect("send while the reader waits");
    sender.send(&big).expect("a large frame");
    assert_eq!(far.recv(Some(Duration::from_secs(5))).unwrap(), b"first");
    assert_eq!(far.recv(Some(Duration::from_secs(5))).unwrap(), big);
    far.send(b"answer").unwrap();
    assert_eq!(
        reader.join().unwrap().expect("the reader gets it"),
        b"answer"
    );
}

/// Pointer input goes to the guest while the host waits on the control channel for the
/// guest's next message. With one handle for both, every pointer event waited for that
/// read to time out.
#[test]
fn fr5_a_framed_connection_sends_while_another_thread_waits_to_receive() {
    let (mut host, raw) = framed_and_raw();
    let mut guest: Box<dyn Connection> = Box::new(FramedConnection::new(Tcp(raw)));
    let mut sender = host
        .try_clone_sender()
        .expect("a framed connection can share its socket");

    let reader = std::thread::spawn(move || host.recv(Some(Duration::from_secs(5))));
    std::thread::sleep(Duration::from_millis(100));

    let started = std::time::Instant::now();
    sender
        .send(b"pointer")
        .expect("send while the reader waits");
    sender.send(b"").expect("an empty frame is a frame");
    assert_eq!(
        guest.recv(Some(Duration::from_secs(1))).unwrap(),
        b"pointer"
    );
    assert_eq!(guest.recv(Some(Duration::from_secs(1))).unwrap(), b"");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );

    guest.send(b"next").expect("guest writes");
    assert_eq!(reader.join().unwrap().expect("the reader gets it"), b"next");
}

#[test]
fn fr5_a_framed_sender_refuses_a_frame_over_the_limit() {
    let (host, _raw) = framed_and_raw();
    let mut sender = host.try_clone_sender().expect("a sender");
    assert!(matches!(
        sender.send(&vec![0u8; MAX_FRAME_LEN + 1]),
        Err(TransportError::FrameTooLarge { .. })
    ));
}
