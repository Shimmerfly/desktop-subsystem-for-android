//! The host's terminal for Android: what `dsa shell` adds to the shared core's terminal
//! ([`dsx_process::terminal`], re-exported here): how a shell reaches the user's Android (never
//! through adb), one profile for each Android version, and where Android sees the host's shared
//! folders.
//!
//! The shell itself runs in the guest as the shell user; the guest makes its terminal and turns
//! the window size into `TIOCSWINSZ`. The session asks the guest's control daemon for it over
//! the control channel, and the guest opens a connection for that shell alone, past the same
//! handshake ([`SHELL`](crate::device_names::SHELL)). [`pass`] then carries what the terminal and the shell say to each
//! other. Nothing gathers in between: a terminal that takes no more holds up its own shell, and
//! a shell that reads nothing its own terminal, and neither the control channel, on which
//! Android's windows and input depend. The terminal's program sends only as much input as the
//! guest said that the shell took ([`dsa_protocol::SHELL_INPUT_WINDOW`]), and the guest always
//! reads, so [`pass`] always reads too, and hears at once that the program is gone.

use std::any::Any;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, MutexGuard, PoisonError};

use dsa_protocol::control::{self, envelope::Body};
use dsa_protocol::host_api::types::{self, envelope};
use dsa_transport::{Connection, FrameSender, TransportError};

pub use dsx_process::terminal::*;

/// The product name every profile starts with.
pub const PRODUCT: &str = "DSA";

/// What `dsa shell` takes to open the shell of one Android version.
pub const ANDROID_OPTION: &str = "--android";

/// Where Android sees the host's shared folders: the `Host` folder of its shared storage, by
/// the names a shell meets it under.
pub const SHARED_ROOTS: [&str; 3] = [
    "/sdcard/Host",
    "/storage/emulated/0/Host",
    "/data/media/0/Host",
];

fn encode(body: Body) -> Vec<u8> {
    dsa_protocol::encode(&control::Envelope { body: Some(body) })
}

/// The control frame that opens shell `id` as `spec` says.
pub fn open_frame(id: u64, spec: &ShellSpec) -> Vec<u8> {
    let (rows, cols) = spec.size();
    encode(Body::ShellOpen(control::ShellOpen {
        shell_id: id,
        command: spec.command.clone(),
        rows: rows.into(),
        cols: cols.into(),
        pty: spec.pty,
    }))
}

/// The way to a shell that was asked for, or why there is none.
type Opened = Result<ShellLink, String>;

/// The shells the host asked the guest for, until each one's connection comes.
#[derive(Default)]
pub struct Shells(Mutex<Awaited>);

#[derive(Default)]
struct Awaited {
    /// The number of the last shell.
    last: u64,
    waits: HashMap<u64, Sender<Opened>>,
}

impl Shells {
    fn lock(&self) -> MutexGuard<'_, Awaited> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The number of a new shell, and where its connection arrives. The guest is asked for it
    /// after this. The wait ends without one when the guest stops.
    pub fn expect(&self) -> (u64, Receiver<Opened>) {
        let (waits, opened) = channel();
        let mut now = self.lock();
        now.last += 1;
        let id = now.last;
        now.waits.insert(id, waits);
        (id, opened)
    }

    /// The guest answered for shell `id`. A connection nobody waits for is closed.
    pub fn opened(&self, id: u64, how: Opened) {
        let waits = self.lock().waits.remove(&id);
        if let Some(waits) = waits {
            let _ = waits.send(how);
        }
    }

    /// Nobody waits for shell `id` any more.
    pub fn forget(&self, id: u64) {
        self.lock().waits.remove(&id);
    }

    /// The guest stopped: none that it was asked for comes. One that is open hears of it by the
    /// end of its connection.
    pub fn guest_stopped(&self) {
        self.lock().waits.clear();
    }
}

/// The connection of one shell in the guest, whose messages are the control channel's. Its end
/// hangs the shell up.
pub struct ShellLink {
    id: u64,
    connection: Box<dyn Connection>,
    /// Told after each message for the guest, which may be frozen.
    sent: Box<dyn Fn() + Send + Sync>,
    /// What is kept for as long as the connection is open.
    _with: Box<dyn Any + Send>,
}

impl ShellLink {
    pub fn new(id: u64, connection: Box<dyn Connection>) -> ShellLink {
        ShellLink {
            id,
            connection,
            sent: Box::new(|| {}),
            _with: Box::new(()),
        }
    }

    /// Keeps `with` until the connection is closed.
    pub fn keeping(mut self, with: impl Any + Send) -> ShellLink {
        self._with = Box::new(with);
        self
    }

    /// Calls `sent` after each message for the guest.
    pub fn telling(mut self, sent: impl Fn() + Send + Sync + 'static) -> ShellLink {
        self.sent = Box::new(sent);
        self
    }
}

/// What the terminal's program says, as shell `id` hears it. `None` for anything that is not a
/// shell's.
fn to_guest(id: u64, body: Option<envelope::Body>) -> Option<Body> {
    Some(match body? {
        envelope::Body::ShellInput(input) => Body::ShellInput(control::ShellInput {
            shell_id: id,
            data: input.data,
        }),
        envelope::Body::ShellResize(size) => Body::ShellResize(control::ShellResize {
            shell_id: id,
            rows: size.rows,
            cols: size.cols,
        }),
        envelope::Body::ShellInputEnd(_) => Body::ShellClose(control::ShellClose {
            shell_id: id,
            hang_up: false,
        }),
        _ => return None,
    })
}

/// What a shell says, as the terminal's program hears it.
fn to_client(body: Option<Body>) -> Option<envelope::Body> {
    Some(match body? {
        Body::ShellOutput(output) => envelope::Body::ShellOutput(types::ShellOutput {
            data: output.data,
            stderr: output.stderr,
        }),
        Body::ShellInputTaken(taken) => {
            envelope::Body::ShellInputTaken(types::ShellInputTaken { count: taken.count })
        }
        Body::ShellExited(exited) => envelope::Body::ShellExited(types::ShellExited {
            exit_code: exited.exit_code,
            error: exited.error,
        }),
        _ => return None,
    })
}

fn send_client(client: &mut dyn FrameSender, body: envelope::Body) -> Result<(), TransportError> {
    let envelope = types::Envelope { body: Some(body) };
    client.send(&dsa_protocol::host_api::encode(&envelope))
}

/// Carries a shell between the terminal's program and the guest until the shell has ended and
/// the program has left, or one of them is lost. `client` was told that the shell is open.
pub fn pass(client: Box<dyn Connection>, shell: ShellLink) -> Result<(), TransportError> {
    let ShellLink {
        id,
        connection: mut shell,
        sent,
        _with,
    } = shell;
    let unshared = || TransportError::Unsupported("sending while receiving".into());
    let mut to_program = client.try_clone_sender().ok_or_else(unshared)?;
    let mut to_shell = shell.try_clone_sender().ok_or_else(unshared)?;
    let (program_leaves, shell_ends) = (client.closer()?, shell.closer()?);
    let input_ends = shell_ends.clone();
    let mut client = client;
    let input = std::thread::Builder::new()
        .name("dsa-shell-in".into())
        .spawn(move || {
            let mut hears = true;
            loop {
                let frame = match client.recv(None) {
                    Ok(frame) => frame,
                    Err(TransportError::Timeout) => continue,
                    Err(_) => break,
                };
                // One that cannot be read is dropped, as on the control channel.
                let Ok(said) = dsa_protocol::host_api::decode(&frame) else {
                    eprintln!("local API: dropping an unreadable frame for a shell");
                    continue;
                };
                let Some(body) = to_guest(id, said.body) else {
                    eprintln!(
                        "local API: a client sent something other than shell input on a \
                         connection that carries a shell; closing its connection"
                    );
                    break;
                };
                // A shell that has ended takes nothing, and the program still reads its end: it
                // is the one who leaves.
                if hears {
                    hears = to_shell.send(&encode(body)).is_ok();
                    sent();
                }
            }
            // The terminal is gone, which hangs the shell up.
            input_ends.close();
        })
        .map_err(TransportError::from)?;
    let end = loop {
        let frame = match shell.recv(None) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => continue,
            Err(_) => break None,
        };
        let said = dsa_protocol::decode(&frame).ok().and_then(|e| e.body);
        match to_client(said) {
            Some(envelope::Body::ShellExited(end)) => break Some(end),
            Some(body) => {
                if send_client(&mut *to_program, body).is_err() {
                    break None;
                }
            }
            None => eprintln!("a shell of Android said something that is no shell's; dropping it"),
        }
    };
    shell_ends.close();
    let end = end.unwrap_or_else(|| types::ShellExited {
        exit_code: NOT_STARTED,
        error: "Android stopped, or the program that ran the shell did".into(),
    });
    if send_client(&mut *to_program, envelope::Body::ShellExited(end)).is_err() {
        program_leaves.close();
    }
    // The program leaves once it has read the shell's end.
    let _ = input.join();
    Ok(())
}

/// The profile of the installed Android, named after its version and running `dsa_exe shell`,
/// with the picture file `icon`. With no version known (`None`), it is named "Android".
///
/// The command names no version: there is one Android here, and the command stays right while the
/// image changes.
pub fn android_profile(
    dsa_exe: &str,
    icon: &str,
    starting_folder: &str,
    major: Option<u32>,
) -> TerminalProfile {
    let system = match major {
        Some(major) => format!("Android {major}"),
        None => "Android".to_string(),
    };
    profile(
        PRODUCT,
        &system,
        vec![dsa_exe.to_string(), "shell".into()],
        icon,
        starting_folder,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr46_the_profile_names_the_installed_android_and_then_the_product() {
        let of = |major| {
            android_profile(
                r"C:\Program Files\DSA\dsa.exe",
                r"C:\Program Files\DSA\dsa.ico",
                "%USERPROFILE%",
                major,
            )
        };
        assert_eq!(of(Some(17)).name, "Android 17 (DSA)");
        assert_eq!(of(Some(16)).name, "Android 16 (DSA)");
        assert_eq!(of(Some(17)).icon, r"C:\Program Files\DSA\dsa.ico");
        // Nothing in the command goes stale when the image changes.
        assert_eq!(of(Some(16)).command, of(Some(17)).command);
    }

    #[test]
    fn fr46_without_a_known_version_the_profile_opens_the_users_android() {
        let profile = android_profile("dsa", "", "~", None);
        assert_eq!(profile.name, "Android (DSA)");
        assert_eq!(profile.command, ["dsa", "shell"]);
    }

    use dsa_transport::memory::connection_pair;
    use dsa_transport::Closer;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn fr46_the_guest_answers_for_the_shell_it_was_asked_for() {
        let shells = Shells::default();
        let (first, opened) = shells.expect();
        let (second, refused) = shells.expect();
        assert_ne!(first, second);
        // One that nobody asked for is let go.
        shells.opened(
            second + 1,
            Ok(ShellLink::new(0, Box::new(connection_pair().0))),
        );
        shells.opened(second, Err("no room".into()));
        shells.opened(
            first,
            Ok(ShellLink::new(first, Box::new(connection_pair().0))),
        );
        assert_eq!(opened.recv().unwrap().map(|link| link.id), Ok(first));
        assert_eq!(refused.recv().unwrap().map(drop), Err("no room".into()));
        // A guest that stops answers for none.
        let (_, never) = shells.expect();
        shells.guest_stopped();
        assert!(never.recv().is_err());
    }

    /// A terminal's program and a guest with a shell between them, and how often the guest's
    /// side was said to have been sent something.
    #[allow(clippy::type_complexity)]
    fn passing() -> (
        impl Connection,
        impl Connection,
        Arc<AtomicUsize>,
        std::thread::JoinHandle<Result<(), TransportError>>,
    ) {
        let ((program, client), (shell, guest)) = (connection_pair(), connection_pair());
        let sent = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&sent);
        let link = ShellLink::new(3, Box::new(shell)).telling(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let passing = std::thread::spawn(move || pass(Box::new(client), link));
        (program, guest, sent, passing)
    }

    fn say(program: &mut dyn Connection, body: envelope::Body) {
        let envelope = types::Envelope { body: Some(body) };
        program
            .send(&dsa_protocol::host_api::encode(&envelope))
            .unwrap();
    }

    fn heard(program: &mut dyn Connection) -> envelope::Body {
        let frame = program.recv(None).unwrap();
        dsa_protocol::host_api::decode(&frame)
            .unwrap()
            .body
            .unwrap()
    }

    fn ending(exit_code: i32) -> Vec<u8> {
        encode(Body::ShellExited(control::ShellExited {
            shell_id: 3,
            exit_code,
            error: String::new(),
        }))
    }

    #[test]
    fn fr46_keys_sizes_and_the_end_of_input_reach_the_shell_and_its_words_come_back() {
        let (mut program, mut guest, sent, passing) = passing();
        let data = vec![3, 0, 0xff];
        say(
            &mut program,
            envelope::Body::ShellInput(types::ShellInput { data: data.clone() }),
        );
        say(
            &mut program,
            envelope::Body::ShellResize(types::ShellResize {
                rows: 50,
                cols: 132,
            }),
        );
        say(
            &mut program,
            envelope::Body::ShellInputEnd(types::ShellInputEnd {}),
        );
        let mut next = || {
            let frame = guest.recv(None).unwrap();
            dsa_protocol::decode(&frame).unwrap().body.unwrap()
        };
        assert_eq!(
            next(),
            Body::ShellInput(control::ShellInput { shell_id: 3, data })
        );
        assert_eq!(
            next(),
            Body::ShellResize(control::ShellResize {
                shell_id: 3,
                rows: 50,
                cols: 132
            })
        );
        assert_eq!(
            next(),
            Body::ShellClose(control::ShellClose {
                shell_id: 3,
                hang_up: false
            })
        );
        guest
            .send(&encode(Body::ShellOutput(control::ShellOutput {
                shell_id: 3,
                data: b"err".to_vec(),
                stderr: true,
            })))
            .unwrap();
        guest
            .send(&encode(Body::ShellInputTaken(control::ShellInputTaken {
                shell_id: 3,
                count: 40_000,
            })))
            .unwrap();
        guest.send(&ending(1)).unwrap();
        assert_eq!(
            heard(&mut program),
            envelope::Body::ShellOutput(types::ShellOutput {
                data: b"err".to_vec(),
                stderr: true
            })
        );
        assert_eq!(
            heard(&mut program),
            envelope::Body::ShellInputTaken(types::ShellInputTaken { count: 40_000 })
        );
        // The program hears the end although it still sends to a shell that is gone.
        say(
            &mut program,
            envelope::Body::ShellInput(types::ShellInput { data: vec![4] }),
        );
        assert_eq!(
            heard(&mut program),
            envelope::Body::ShellExited(types::ShellExited {
                exit_code: 1,
                error: String::new()
            })
        );
        drop(program);
        passing.join().unwrap().unwrap();
        // A frozen guest is thawed on hearing of each.
        assert!(sent.load(Ordering::SeqCst) >= 3);
    }

    #[test]
    fn fr46_a_terminal_that_closes_hangs_its_shell_up() {
        let (program, mut guest, _, passing) = passing();
        drop(program);
        assert_eq!(guest.recv(None), Err(TransportError::Closed));
        passing.join().unwrap().unwrap();
        // So does one that sends something else than a shell's words.
        let (mut program, mut guest, _, passing) = self::passing();
        say(
            &mut program,
            envelope::Body::ShellOutput(types::ShellOutput::default()),
        );
        assert_eq!(guest.recv(None), Err(TransportError::Closed));
        drop(program);
        passing.join().unwrap().unwrap();
    }

    /// A terminal's program that takes one message each time it is let.
    struct Slow {
        connection: Box<dyn Connection>,
        /// Told when a message is on its way to the program.
        sends: Sender<()>,
        lets: Arc<Mutex<Receiver<()>>>,
    }

    struct SlowSender {
        sender: Box<dyn FrameSender>,
        sends: Sender<()>,
        lets: Arc<Mutex<Receiver<()>>>,
    }

    impl FrameSender for SlowSender {
        fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
            let _ = self.sends.send(());
            let let_through = self.lets.lock().unwrap().recv();
            let_through.map_err(|_| TransportError::Closed)?;
            self.sender.send(frame)
        }
    }

    impl Connection for Slow {
        fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
            self.connection.send(frame)
        }
        fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
            self.connection.recv(timeout)
        }
        fn close(&mut self) {
            self.connection.close();
        }
        fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
            Some(Box::new(SlowSender {
                sender: self.connection.try_clone_sender()?,
                sends: self.sends.clone(),
                lets: Arc::clone(&self.lets),
            }))
        }
        fn closer(&self) -> Result<Closer, TransportError> {
            self.connection.closer()
        }
    }

    /// A shell's connection that counts what was read of it.
    struct Counted(Box<dyn Connection>, Arc<AtomicUsize>);

    impl Connection for Counted {
        fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
            self.0.send(frame)
        }
        fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
            let frame = self.0.recv(timeout)?;
            self.1.fetch_add(1, Ordering::SeqCst);
            Ok(frame)
        }
        fn close(&mut self) {
            self.0.close();
        }
        fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
            self.0.try_clone_sender()
        }
        fn closer(&self) -> Result<Closer, TransportError> {
            self.0.closer()
        }
    }

    #[test]
    fn fr46_a_program_that_reads_no_output_has_none_gathered_for_it_and_is_still_heard() {
        let ((mut program, client), (shell, mut guest)) = (connection_pair(), connection_pair());
        let ((sends, sending), (lets, let_through)) = (channel(), channel());
        let client = Slow {
            connection: Box::new(client),
            sends,
            lets: Arc::new(Mutex::new(let_through)),
        };
        let read = Arc::new(AtomicUsize::new(0));
        let shell = Counted(Box::new(shell), Arc::clone(&read));
        let link = ShellLink::new(3, Box::new(shell));
        let passing = std::thread::spawn(move || pass(Box::new(client), link));
        for _ in 0..5 {
            guest
                .send(&encode(Body::ShellOutput(control::ShellOutput {
                    shell_id: 3,
                    data: vec![b'y'; 8192],
                    stderr: false,
                })))
                .unwrap();
        }
        for taken in 1..=3 {
            sending.recv().unwrap();
            // Nothing is read of the shell beyond what is on its way to the program.
            assert_eq!(read.load(Ordering::SeqCst), taken);
            if taken < 3 {
                lets.send(()).unwrap();
            }
        }
        // What the program says still gets there, and so does its leaving.
        say(
            &mut program,
            envelope::Body::ShellInput(types::ShellInput { data: vec![3] }),
        );
        let frame = guest.recv(None).unwrap();
        assert!(matches!(
            dsa_protocol::decode(&frame).unwrap().body,
            Some(Body::ShellInput(_))
        ));
        drop(program);
        drop(lets);
        assert_eq!(guest.recv(None), Err(TransportError::Closed));
        passing.join().unwrap().unwrap();
    }

    #[test]
    fn fr46_a_lost_guest_ends_the_shell_with_a_reason() {
        let (mut program, guest, _, passing) = passing();
        drop(guest);
        let envelope::Body::ShellExited(end) = heard(&mut program) else {
            panic!("something other than the shell's end");
        };
        assert_eq!(end.exit_code, NOT_STARTED);
        assert!(end.error.contains("Android stopped"), "{}", end.error);
        drop(program);
        passing.join().unwrap().unwrap();
    }
}
