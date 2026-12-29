//! Who answers names and finds the way through a proxy for a guest process on Linux: another run
//! of the process's own program, for as long as there are questions.
//!
//! The program is the host process of a guest process as this package builds it, or the one that
//! `DSX_TEST_PROCESS_HOST` names, such as the static one that a subsystem ships.
#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use dsx_names::wire::{self, Name, Rcode, Rdata, TYPE_A};
use dsx_process::answers::{Answers, Question};
use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How long anything here may take before the test says that it does not happen.
const AT_MOST: Duration = Duration::from_secs(20);

/// The apps of these tests.
const APPS: [&str; 8] = [
    "names-one",
    "names-two",
    "proxy-one",
    "ends-one",
    "dies-one",
    "flood-one",
    "flood-two",
    "time-one",
];

/// The program of an app called `name`: a copy, so that the host tells it from the others.
///
/// The first test that asks makes every copy, and the others wait for that. The tests run at once,
/// and the host starts no program that anybody has open to write: a process that one test starts
/// has, until it runs its program, every file that another test is writing just then.
fn program_of(name: &str) -> PathBuf {
    static MADE: OnceLock<HashMap<&str, PathBuf>> = OnceLock::new();
    MADE.get_or_init(|| APPS.map(|app| (app, copy_for(app))).into())[name].clone()
}

fn copy_for(name: &str) -> PathBuf {
    let program = std::env::var_os("DSX_TEST_PROCESS_HOST").map_or_else(
        || env!("CARGO_BIN_EXE_dsx-process-host").into(),
        PathBuf::from,
    );
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("answers-linux");
    std::fs::create_dir_all(&folder).unwrap();
    let copy = folder.join(name);
    // One of an earlier run may run still, and then cannot be written over.
    let _ = std::fs::remove_file(&copy);
    std::fs::copy(program, &copy).unwrap();
    copy.canonicalize().unwrap()
}

/// The processes that run `program` now.
fn runs_of(program: &Path) -> Vec<libc::pid_t> {
    let processes = std::fs::read_dir("/proc").unwrap().flatten();
    processes
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|pid| std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|it| it == program))
        .collect()
}

/// Has `answers` answer a question whole. Its program certainly runs then, and does until the pipe
/// this returns is dropped.
///
/// The start of a program alone does not say so: the host lets who starts one go on a moment before
/// it shows the new process as a run of that program.
fn answering(answers: &Answers) -> File {
    let mut pipe = ask(answers, Question::NamesInStream).unwrap();
    localhost(&mut pipe);
    pipe
}

/// Whether `happens` within [`AT_MOST`].
fn soon(mut happens: impl FnMut() -> bool) -> bool {
    let begun = Instant::now();
    while !happens() {
        if begun.elapsed() > AT_MOST {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Has `answers` answer `question`, over a pipe that is read from for [`AT_MOST`].
fn ask(answers: &Answers, question: Question) -> std::io::Result<File> {
    let pipe = File::from(answers.ask(question)?);
    wait_at_most(&pipe);
    Ok(pipe)
}

/// Has whoever waits on `socket`, to read from it or for a connection, wait for [`AT_MOST`].
fn wait_at_most(socket: &impl AsRawFd) {
    let wait = libc::timeval {
        tv_sec: AT_MOST.as_secs() as libc::time_t,
        tv_usec: 0,
    };
    // SAFETY: a value of the size given, for a socket of this test's.
    let set = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            std::ptr::from_ref(&wait).cast(),
            size_of_val(&wait) as libc::socklen_t,
        )
    };
    assert_eq!(set, 0);
}

/// Asks for the address of `localhost` over `pipe`, which every host knows.
fn localhost(pipe: &mut File) {
    let name = Name::from_dotted("localhost").unwrap();
    let query = wire::encode(&wire::query(7, &name, TYPE_A));
    let length = u16::try_from(query.len()).unwrap().to_be_bytes();
    pipe.write_all(&[&length, &query[..]].concat()).unwrap();
    let mut length = [0; 2];
    pipe.read_exact(&mut length).unwrap();
    let mut answer = vec![0; u16::from_be_bytes(length).into()];
    pipe.read_exact(&mut answer).unwrap();
    let answer = wire::parse(&answer).unwrap();
    assert_eq!((answer.id, answer.rcode), (7, Rcode::NoError));
    let here = Rdata::Raw(vec![127, 0, 0, 1]);
    assert!(answer.answers.iter().any(|one| one.data == here));
}

#[test]
fn fr28_a_name_is_asked_by_the_program_of_the_app_that_asks() {
    let programs = ["names-one", "names-two"].map(program_of);
    let [one, two] = programs.each_ref().map(|it| Answers::new(it.clone()));
    assert!(programs.iter().all(|it| runs_of(it).is_empty()));

    let mut stream = ask(&one, Question::NamesInStream).unwrap();
    localhost(&mut stream);
    // The pipe is open, so who answered still runs: the app's own program and no other.
    assert_eq!(runs_of(&programs[0]).len(), 1);
    assert_eq!(runs_of(&programs[1]).len(), 0);

    let mut datagram = ask(&two, Question::NamesInDatagrams).unwrap();
    localhost(&mut datagram);
    assert_eq!(runs_of(&programs[0]).len(), 1);
    assert_eq!(runs_of(&programs[1]).len(), 1);
    // More questions of one app at once take one run of its program.
    localhost(&mut ask(&two, Question::NamesInDatagrams).unwrap());
    assert_eq!(runs_of(&programs[1]).len(), 1);
}

#[test]
fn fr28_the_way_through_a_proxy_is_made_by_the_program_of_the_app_that_asks() {
    let there = TcpListener::bind("127.0.0.1:0").unwrap();
    wait_at_most(&there);
    // No program outside keeps the settings, and the environment names this test as the proxy.
    // The destination is another computer: one on this computer itself is refused, as that is
    // the guest to the guest's programs.
    std::env::set_var("DSX_PROXY_SETTINGS", "/nowhere");
    for name in ["http_proxy", "https_proxy", "all_proxy", "no_proxy"] {
        std::env::remove_var(name);
        std::env::remove_var(name.to_uppercase());
    }
    let proxy = format!("http://{}", there.local_addr().unwrap());
    std::env::set_var("https_proxy", proxy);
    let program = program_of("proxy-one");
    let answers = Answers::new(program.clone());

    let mut pipe = ask(&answers, Question::Proxy).unwrap();
    let to = "192.0.2.1:443";
    let head = format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n\r\n");
    let length = u32::try_from(head.len()).unwrap().to_le_bytes();
    pipe.write_all(&[&length, head.as_bytes()].concat())
        .unwrap();
    let (mut other, from) = there.accept().expect("the proxy was not connected to");
    wait_at_most(&other);
    let mut asked = Vec::new();
    while !asked.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        other
            .read_exact(&mut byte)
            .expect("the proxy was not asked for the destination");
        asked.extend(byte);
    }
    let asked = String::from_utf8(asked).unwrap();
    assert!(asked.starts_with(&format!("CONNECT {to} ")), "{asked}");
    other.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
    let mut numbers = [0; 12];
    pipe.read_exact(&mut numbers).unwrap();
    let handle = u64::from_le_bytes(numbers[..8].try_into().unwrap());
    let mut told = vec![0; u32::from_le_bytes(numbers[8..].try_into().unwrap()) as usize];
    pipe.read_exact(&mut told).unwrap();
    let told = String::from_utf8(told).unwrap();
    assert!(told.starts_with("HTTP/1.1 200"), "{told}");

    // The socket is one of the app's program, which made it.
    let [run] = runs_of(&program)[..] else {
        panic!("one run of the app's program finds the way");
    };
    assert_eq!(handle >> 32, run as u64);
    let made = answers.fetch(handle as usize).unwrap();
    // SAFETY: fetched just now, and this test's own.
    let mut made = unsafe { TcpStream::from_raw_fd(made as i32) };
    assert_eq!(made.local_addr().unwrap(), from);
    // It is this process's own once who made it is gone.
    drop(pipe);
    assert!(soon(|| runs_of(&program).is_empty()));
    assert!(answers.fetch(handle as usize).is_err());
    made.write_all(b"on").unwrap();
    let mut came = [0; 2];
    other
        .read_exact(&mut came)
        .expect("what was said over the app's socket did not come");
    assert_eq!(&came, b"on");
}

#[test]
fn fr28_who_answers_names_ends_with_the_last_question() {
    let program = program_of("ends-one");
    let answers = Answers::new(program.clone());
    assert!(runs_of(&program).is_empty(), "nobody asked yet");
    let mut first = ask(&answers, Question::NamesInStream).unwrap();
    let mut last = ask(&answers, Question::NamesInDatagrams).unwrap();
    localhost(&mut first);
    drop(first);
    localhost(&mut last);
    assert_eq!(runs_of(&program).len(), 1);
    drop(last);
    assert!(soon(|| runs_of(&program).is_empty()));
    // One after the other, wherever the one before is on its way out.
    for _ in 0..200 {
        localhost(&mut ask(&answers, Question::NamesInDatagrams).unwrap());
    }
    assert!(soon(|| runs_of(&program).is_empty()));
    // And with its guest process, whatever it is in the middle of.
    let answered = answering(&answers);
    let asking = ask(&answers, Question::NamesInStream).unwrap();
    assert_eq!(runs_of(&program).len(), 1);
    drop(answers);
    assert!(runs_of(&program).is_empty());
    drop((answered, asking));
}

#[test]
fn fr28_who_asks_hears_at_once_that_who_answers_died() {
    let program = program_of("dies-one");
    for question in [
        Question::NamesInStream,
        Question::NamesInDatagrams,
        Question::Proxy,
    ] {
        // Its end waits for the end of every run, so the next question finds none on its way out.
        let answers = Answers::new(program.clone());
        let _answered = answering(&answers);
        // It holds the question, whose bytes did not all come yet.
        let mut asking = ask(&answers, question).unwrap();
        asking.write_all(&[0]).unwrap();
        let runs = runs_of(&program);
        let [run] = runs[..] else {
            panic!("one run of the app's program answers, not {runs:?}");
        };
        // SAFETY: plain values; it is a child of this process, which did not wait for it.
        assert_eq!(unsafe { libc::kill(run, libc::SIGKILL) }, 0);
        let killed = Instant::now();
        match asking.read(&mut [0; 2]) {
            Ok(0) => {}
            Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
            other => panic!("the pipe did not end: {other:?}"),
        }
        assert!(killed.elapsed() < Duration::from_secs(1));
        // The next question has another run answer it.
        localhost(&mut ask(&answers, Question::NamesInStream).unwrap());
    }
}

#[test]
fn fr28_a_flood_of_questions_is_refused_and_costs_the_app_that_asks_alone() {
    let programs = ["flood-one", "flood-two"].map(program_of);
    let [flooded, other] = programs.each_ref().map(|it| Answers::new(it.clone()));
    let _answered = answering(&flooded);
    // Each waits for a question's bytes, which never come.
    let mut waiting = Vec::new();
    let refused = loop {
        match ask(&flooded, Question::NamesInDatagrams) {
            Ok(pipe) => waiting.push(pipe),
            Err(error) => break error,
        }
        assert!(waiting.len() < 900, "nothing bounds the questions");
    };
    assert_eq!(refused.kind(), ErrorKind::WouldBlock, "{refused}");
    println!("{} questions of one app waited at once", waiting.len());
    // One run of its program has them all, on a bounded number of threads.
    let [run] = runs_of(&programs[0])[..] else {
        panic!("one run of the app's program has the questions");
    };
    let threads = std::fs::read_dir(format!("/proc/{run}/task")).unwrap();
    assert!(threads.count() <= 64 + 1);
    // Another app is answered meanwhile.
    localhost(&mut ask(&other, Question::NamesInDatagrams).unwrap());
    // And this one again, once it asks less.
    drop(waiting);
    assert!(soon(|| match ask(&flooded, Question::NamesInDatagrams) {
        Ok(mut pipe) => {
            localhost(&mut pipe);
            true
        }
        Err(_) => false,
    }));
}

/// The first question starts a program and the next ones do not. What that costs is printed, for
/// the record: a bound here would say how busy the computer is.
#[test]
fn fr28_what_the_first_question_takes_longer_is_measured() {
    let program = program_of("time-one");
    let answers = Answers::new(program.clone());
    let time = |question: &dyn Fn()| {
        let begun = Instant::now();
        question();
        begun.elapsed()
    };
    let once = || localhost(&mut ask(&answers, Question::NamesInDatagrams).unwrap());
    let mut first = Vec::new();
    let mut next = Vec::new();
    for _ in 0..30 {
        assert!(soon(|| runs_of(&program).is_empty()));
        first.push(time(&once));
        // This one stays open, so the program runs on for those after it.
        let _held = ask(&answers, Question::NamesInStream).unwrap();
        once();
        next.push(time(&once));
    }
    first.sort();
    next.sort();
    let (first, next) = (first[first.len() / 2], next[next.len() / 2]);
    println!(
        "a name asked first: {first:?} from the start of the program to the answer; asked while \
         it runs: {next:?}; the first takes {:?} longer (medians of 30)",
        first.saturating_sub(next)
    );
}
