//! Unix socket listener and connector for the local API.

use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use dsa_transport::local::{LocalListener, Peer};
use dsa_transport::stream::{
    accept_when_ready, shut_down_both_ways, FramedConnection, StreamSocket,
};
use dsa_transport::{Closer, Connection, Connector, TransportError};

use crate::wake::ListenWake;

struct Socket(UnixStream);

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl StreamSocket for Socket {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }
    fn shutdown(&mut self) {
        shut_down_both_ways(|how| self.0.shutdown(how));
    }
    fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Socket)
    }
}

/// The user ID of the process on the other end of `stream`, as the kernel reports it.
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let fd = stream.as_raw_fd();
    #[cfg(target_os = "linux")]
    {
        // SAFETY: zero is a valid ucred; getsockopt fills it in.
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: SO_PEERCRED writes one ucred into a buffer of the size given.
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred.uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: getpeereid writes the two IDs.
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }
}

/// The user ID of this process.
pub fn current_uid() -> u32 {
    // SAFETY: no preconditions.
    unsafe { libc::getuid() }
}

/// Listens on a socket file. Dropping it removes the file.
pub struct UnixLocalListener {
    listener: UnixListener,
    path: PathBuf,
    wake: ListenWake,
}

impl UnixLocalListener {
    /// Listens at `path` and sets the file's permissions to `mode` (0o600 for one user,
    /// 0o666 when the server checks each peer itself). A socket file left by a previous run
    /// is replaced; any other file there is an error, so a mistyped path cannot delete it.
    ///
    /// The name appears at `path` only once the socket listens. The kernel makes a socket's
    /// file at `bind` and accepts connections only after `listen`, and a client that waits for
    /// the name ([`crate::socket_starts::SocketStarts`]) is woken inside `bind`: it ran before
    /// `listen` and was refused ("Connection refused"), and then waited for a name that was
    /// already there, so it never reached the service again. The socket is therefore bound
    /// under a name of its own in the same folder, listens, gets its permissions, and is then
    /// renamed to `path`, which replaces a file left there in one step.
    pub fn bind(path: &Path, mode: u32) -> Result<UnixLocalListener, TransportError> {
        use std::os::unix::fs::FileTypeExt;
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => {}
            Ok(_) => {
                return Err(TransportError::Io {
                    kind: io::ErrorKind::AlreadyExists,
                    message: format!("{} exists and is not a socket", path.display()),
                })
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let staged = staged_path(path);
        if fs::symlink_metadata(&staged).is_ok_and(|meta| meta.file_type().is_socket()) {
            fs::remove_file(&staged)?;
        }
        let listener = UnixListener::bind(&staged)?;
        let published = fs::set_permissions(&staged, fs::Permissions::from_mode(mode))
            .and_then(|()| fs::rename(&staged, path));
        if let Err(error) = published {
            let _ = fs::remove_file(&staged);
            return Err(error.into());
        }
        listener.set_nonblocking(true)?;
        Ok(UnixLocalListener {
            listener,
            path: path.to_path_buf(),
            wake: ListenWake::new()?,
        })
    }
}

/// The name a socket for `path` is bound under before it listens: in the same folder, so the
/// rename to `path` is one step, and short, since a socket's path has at most about 100 bytes.
/// The process ID and a count keep two listeners from taking the same one.
fn staged_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        ".{:x}.{:x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    path.with_file_name(name)
}

impl Drop for UnixLocalListener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl LocalListener for UnixLocalListener {
    fn accept(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<(Box<dyn Connection>, Peer), TransportError> {
        let fd = self.listener.as_raw_fd();
        // Who the client is is read as part of taking it: a client that left before the
        // kernel said (a system may answer ENOTCONN then) is dropped like one that left
        // before the accept, and the listener goes on waiting. So is one the kernel could not
        // describe for any other reason: that concerns the client alone, which is already
        // taken off the queue, so the accept's caller never hears of it as the listener's.
        let (stream, uid) = accept_when_ready(
            timeout,
            || {
                let (stream, _) = self.listener.accept()?;
                let described = stream
                    .set_nonblocking(false)
                    .and_then(|()| peer_uid(&stream));
                match described {
                    Ok(uid) => Ok((stream, uid)),
                    Err(error) if error.kind() == io::ErrorKind::NotConnected => Err(error),
                    Err(error) => {
                        eprintln!(
                            "a local client was turned away: who it is could not be read ({error})"
                        );
                        Err(io::Error::from(io::ErrorKind::ConnectionAborted))
                    }
                }
            },
            |timeout| self.wake.wait(fd, timeout),
        )?;
        let peer = Peer {
            user: format!("uid:{uid}"),
            administrator: uid == 0,
        };
        Ok((Box::new(FramedConnection::new(Socket(stream))), peer))
    }

    fn closer(&self) -> Closer {
        self.wake.closer()
    }
}

/// Connects to a [`UnixLocalListener`].
pub struct UnixLocalConnector {
    pub path: PathBuf,
}

impl Connector for UnixLocalConnector {
    fn connect(&mut self, _timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        // A local connect either succeeds or fails at once; there is nothing to wait for.
        let stream = UnixStream::connect(&self.path)?;
        Ok(Box::new(FramedConnection::new(Socket(stream))))
    }
}
