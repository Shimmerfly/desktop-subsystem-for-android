//! The local API over a real Unix socket.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use dsa_host_unix::socket::{current_uid, UnixLocalConnector, UnixLocalListener};
use dsa_transport::local::{LocalListener, PeerIgnoringListener};
use dsa_transport::{Connector, Listener};

/// A fresh socket path under the build's temporary directory.
///
/// A socket path is limited to about 100 bytes, which a deep checkout (such as a CI
/// runner's) exceeds, so the path is given relative to the test's working directory.
fn socket_path() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("l");
    std::fs::create_dir_all(&dir).unwrap();
    let name = format!(
        "{}-{}.sock",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    relative_to_cwd(&dir).join(name)
}

fn relative_to_cwd(target: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    let target = target.canonicalize().unwrap();
    let common = cwd
        .components()
        .zip(target.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut relative: PathBuf = cwd.components().skip(common).map(|_| "..").collect();
    relative.extend(target.components().skip(common));
    relative
}

fn unix_pair() -> (Box<dyn Listener>, Box<dyn Connector>) {
    let path = socket_path();
    let listener = UnixLocalListener::bind(&path, 0o600).expect("binding the socket");
    (
        Box::new(PeerIgnoringListener(listener)),
        Box::new(UnixLocalConnector { path }),
    )
}

dsa_transport::transport_conformance!(unix_pair());

fn unix_local_pair() -> dsa_host_core::host_api_conformance::LocalPair {
    let path = socket_path();
    let listener = UnixLocalListener::bind(&path, 0o600).expect("binding the socket");
    (
        Box::new(listener),
        Box::new(UnixLocalConnector { path }),
        format!("uid:{}", current_uid()),
    )
}

/// The local API itself over a real socket.
mod host_api {
    use super::*;
    dsa_host_core::host_api_conformance!(unix_local_pair());
}

#[test]
fn pr5_the_server_learns_the_clients_user_from_the_kernel() {
    let path = socket_path();
    let mut listener = UnixLocalListener::bind(&path, 0o600).unwrap();
    let _client = UnixLocalConnector { path }
        .connect(Duration::from_secs(1))
        .unwrap();
    let (_, peer) = listener.accept(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(peer.user, format!("uid:{}", current_uid()));
}

/// A client that gives up (a `dsa` whose answer did not come in time) and goes before the
/// service accepts it must not end the service's listening: the next client is accepted,
/// and the kernel still says who it is. The one that left is dropped, or handed over as a
/// connection that has already ended where the kernel cannot tell before a read.
#[test]
fn nfr5_a_client_that_left_before_it_was_accepted_leaves_the_socket_listening() {
    let path = socket_path();
    let mut listener = UnixLocalListener::bind(&path, 0o600).unwrap();
    let left = UnixLocalConnector { path: path.clone() }
        .connect(Duration::from_secs(5))
        .unwrap();
    drop(left);
    let mut next = UnixLocalConnector { path }
        .connect(Duration::from_secs(5))
        .expect("the socket is still there for the next client");
    next.send(b"next").unwrap();
    let mut arrived = None;
    for _ in 0..2 {
        let (mut accepted, peer) = listener
            .accept(Some(Duration::from_secs(5)))
            .expect("the listener goes on after a client that left");
        assert_eq!(peer.user, format!("uid:{}", current_uid()));
        match accepted.recv(Some(Duration::from_secs(5))) {
            Ok(frame) => {
                arrived = Some(frame);
                break;
            }
            Err(dsa_transport::TransportError::Closed) => {}
            Err(error) => panic!("expected the next client's frame, got {error}"),
        }
    }
    assert_eq!(arrived.as_deref(), Some(&b"next"[..]));
}

#[test]
fn pr5_the_socket_file_gets_the_permissions_asked_for() {
    let path = socket_path();
    let _listener = UnixLocalListener::bind(&path, 0o600).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn pr5_a_stale_socket_is_replaced_but_another_file_is_never_deleted() {
    let path = socket_path();
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap()); // leaves the file behind
    UnixLocalListener::bind(&path, 0o600).expect("a stale socket file is replaced");

    let regular = socket_path();
    std::fs::write(&regular, b"keep me").unwrap();
    assert!(UnixLocalListener::bind(&regular, 0o600).is_err());
    assert_eq!(std::fs::read(&regular).unwrap(), b"keep me");
}

#[test]
fn pr5_the_socket_file_is_removed_when_the_listener_goes() {
    let path = socket_path();
    drop(UnixLocalListener::bind(&path, 0o600).unwrap());
    assert!(!path.exists());
}

/// A connection whose read reported the end the client sent lets its socket go when it is
/// closed, so the client sees the end too, before the connection is dropped. The window
/// manager closes an app window program's connection this way and keeps it until the program
/// exits, which the program does only on that end. One `shutdown` for both directions after
/// the client's end left the write direction open on macOS.
#[test]
fn fr3_a_unix_connection_closed_after_its_end_was_read_ends_it_for_the_client() {
    use std::io::Read;
    let path = socket_path();
    let mut listener = UnixLocalListener::bind(&path, 0o600).unwrap();
    let mut client = std::os::unix::net::UnixStream::connect(&path).expect("connect");
    let (mut server, _) = listener.accept(Some(Duration::from_secs(5))).unwrap();
    // The timeout goes on before either end is shut: macOS refuses socket options
    // (`EINVAL`) on a socket shut in both directions, which `client` is once the end arrives.
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    client
        .shutdown(std::net::Shutdown::Write)
        .expect("half close");
    assert_eq!(
        server.recv(Some(Duration::from_secs(10))),
        Err(dsa_transport::TransportError::Closed)
    );
    server.close();
    let mut byte = [0u8; 1];
    assert_eq!(
        client.read(&mut byte).expect("the end, not a timeout"),
        0,
        "the closed connection still held its socket"
    );
    drop(server);
}

#[test]
fn fr4_a_unix_connection_hands_out_a_second_sender_for_another_thread() {
    // The window manager sends from one thread and reads on another, so each connection
    // must give a sender of its own; without one an app's window host could not attach.
    let (mut listener, mut connector) = unix_pair();
    let mut client = connector.connect(Duration::from_secs(1)).unwrap();
    let mut server = listener.accept(Some(Duration::from_secs(1))).unwrap();
    let mut sender = server
        .try_clone_sender()
        .expect("a Unix connection gives a second sender");
    sender.send(b"from the second handle").unwrap();
    assert_eq!(
        client.recv(Some(Duration::from_secs(1))).unwrap(),
        b"from the second handle"
    );
    drop(sender);
    // The reader still works after the sender is dropped.
    client.send(b"back").unwrap();
    assert_eq!(server.recv(Some(Duration::from_secs(1))).unwrap(), b"back");
}
