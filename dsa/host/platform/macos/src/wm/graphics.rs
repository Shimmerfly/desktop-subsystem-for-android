//! The guest's graphics streams.
//!
//! Only the process that owns the VM can accept the guest's vsock connections, so the agent
//! (`dsa-hostd`) relays each connection to the graphics ports to a Unix socket of the window
//! manager's, `<user folder>/vsock/<port>.sock`. The window manager serves each one on a
//! thread of its own through the renderer: the command stream on port 5566, the process pipe
//! on 5567. A stream that breaks ends its own thread and nothing else; a VM that restarts
//! simply connects again.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use dsa_host_core::compositor::GraphicsStreamKind;

use super::log;
use crate::compositor::renderer::Renderer;

/// Listens on `socket` for the guest's streams of `kind`, and serves each through
/// `renderer`, until `stop` is set. Without a renderer the streams are refused, and the
/// windows open without frames. The accept waits as long as it takes for the guest to connect,
/// so nothing wakes between streams; `stop` is seen when the next stream comes, and the
/// renderer process that serves them ends with its window manager.
pub fn serve(
    socket: PathBuf,
    kind: GraphicsStreamKind,
    renderer: Option<Arc<Renderer>>,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    let listener = bind(&socket)?;
    thread::Builder::new()
        .name(format!("dsa-wm-graphics-{}", kind.port()))
        .spawn(move || {
            let mut refused_logged = false;
            let taken = take_streams(
                &listener,
                &stop,
                || {},
                |stream| {
                    let Some(renderer) = renderer.clone() else {
                        if !refused_logged {
                            log("graphics: no renderer is loaded; Android's frames are refused");
                            refused_logged = true;
                        }
                        return;
                    };
                    let _ = thread::Builder::new()
                        .name(format!("dsa-wm-stream-{}", kind.port()))
                        .spawn(move || serve_one(stream, kind, &renderer));
                },
            );
            if let Err(error) = taken {
                log(&format!(
                    "graphics streams are no longer taken on {}: {error}",
                    socket.display()
                ));
            }
            let _ = std::fs::remove_file(&socket);
        })
        .map_err(|e| format!("the graphics streams cannot be served: {e}"))?;
    Ok(())
}

/// Hands each stream the guest connects on `listener` to `serve`, until `stop` is set. The
/// accept blocks until a guest connects, so nothing wakes between streams. `accepting` is
/// called each time the stop was looked at and the accept is about to wait for the next
/// stream. An error when the socket itself fails.
fn take_streams(
    listener: &UnixListener,
    stop: &AtomicBool,
    mut accepting: impl FnMut(),
    mut serve: impl FnMut(UnixStream),
) -> std::io::Result<()> {
    while !stop.load(Ordering::Relaxed) {
        accepting();
        match listener.accept() {
            Ok((stream, _)) => serve(stream),
            Err(error) if is_one_guests_failure(error.kind()) => {}
            // The socket itself failed (no descriptors left, for one): trying it again at once
            // would spin and later would only be a timer, so the streams are left unserved and
            // the windows open without frames.
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Whether an accept failed for one guest's connection alone (it gave up before it was taken,
/// or a signal came), so the next one is waited for at once. Anything else is the socket
/// failing; `WouldBlock` among them, since the socket blocks and is never looked at on a timer.
fn is_one_guests_failure(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::Interrupted
    )
}

fn bind(socket: &Path) -> Result<UnixListener, String> {
    if let Some(folder) = socket.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|e| format!("creating {}: {e}", folder.display()))?;
    }
    // A socket left by an earlier run is replaced; the agent dials whoever listens now.
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)
        .map_err(|e| format!("listening on {}: {e}", socket.display()))?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("protecting {}: {e}", socket.display()))?;
    Ok(listener)
}

fn serve_one(mut stream: UnixStream, kind: GraphicsStreamKind, renderer: &Renderer) {
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    // A panic in a stream's thread must not reach the renderer's other streams.
    let served = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match kind {
        GraphicsStreamKind::Command => renderer.serve_stream(&mut stream),
        GraphicsStreamKind::ProcessPipe => renderer.serve_process(&mut stream),
    }));
    match served {
        Ok(Ok(())) => {}
        Ok(Err(why)) => log(&format!("graphics: {why}")),
        Err(_) => log("graphics: a stream's thread failed; the other streams go on"),
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;

    fn socket(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("dsa-gfx-{name}-{}.sock", std::process::id()))
    }

    #[test]
    fn nfr3_the_graphics_socket_blocks_in_its_accept_instead_of_looking_on_a_timer() {
        let path = socket("blocks");
        let listener = bind(&path).unwrap();
        // SAFETY: the listener's own descriptor, read for its flags only.
        let flags = unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFL) };
        let _ = std::fs::remove_file(&path);
        assert!(flags >= 0);
        assert_eq!(flags & libc::O_NONBLOCK, 0, "the accept would not wait");
    }

    #[test]
    fn fr26_each_graphics_stream_is_served_as_it_connects_until_the_stop() {
        let path = socket("streams");
        let listener = bind(&path).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (served, streams) = std::sync::mpsc::channel();
        let (accepting, accepts) = std::sync::mpsc::channel();
        let taker = {
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                take_streams(
                    &listener,
                    &stop,
                    || {
                        let _ = accepting.send(());
                    },
                    |mut stream| {
                        let mut byte = [0u8; 1];
                        let _ = stream.read_exact(&mut byte);
                        let _ = served.send(byte[0]);
                    },
                )
            })
        };
        let wait = std::time::Duration::from_secs(5);
        for byte in [1u8, 2] {
            UnixStream::connect(&path)
                .unwrap()
                .write_all(&[byte])
                .unwrap();
            assert_eq!(streams.recv_timeout(wait), Ok(byte));
        }
        // The stop is seen when the accept returns: the next stream is served and the taking
        // ends. It is given once the taker has looked at the stop and gone into its accept
        // after the two streams; given sooner, the taker sees it before that accept, ends, and
        // the socket goes with it.
        for _ in 0..3 {
            assert_eq!(accepts.recv_timeout(wait), Ok(()));
        }
        stop.store(true, Ordering::Relaxed);
        UnixStream::connect(&path).unwrap().write_all(&[3]).unwrap();
        assert_eq!(streams.recv_timeout(wait), Ok(3));
        assert!(taker.join().unwrap().is_ok());
        // The taking ended at the stop, with no other accept.
        assert!(accepts.try_recv().is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn nfr3_a_failed_graphics_socket_is_left_not_tried_again_on_a_timer() {
        use std::io::ErrorKind;
        assert!(is_one_guests_failure(ErrorKind::ConnectionAborted));
        assert!(is_one_guests_failure(ErrorKind::Interrupted));
        // A blocking socket never answers WouldBlock; one that does is not retried.
        assert!(!is_one_guests_failure(ErrorKind::WouldBlock));
        assert!(!is_one_guests_failure(ErrorKind::Other));
    }
}
