//! Finishing the capture of the Android VM's console: the thread serving the pipe sleeps on
//! the pipe and on the capture's stop together, so it ends as soon as it is told to, whether
//! the VM never opened the pipe or opened it and writes nothing.
#![cfg(windows)]

use std::fs::OpenOptions;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use dsa_host_windows::console_log::ConsoleLog;
use dsa_host_windows::console_pipe::{ConsoleCapture, CONSOLE_PIPE_SDDL};
use dsa_host_windows::pipe::current_user_sid;

/// Rounds per case. The middle time decides, so one round the test machine was slow in does
/// not.
const ROUNDS: usize = 9;

/// A thread that wakes for its stop ends in well under this. One that looked for the stop
/// only on a timer took up to the timer's period to see it, half of it in the middle.
const AT_ONCE: Duration = Duration::from_millis(50);

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("console-pipe-stop")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn pipe_name(test: &str, round: usize) -> String {
    format!(
        r"\\.\pipe\dsa-console-stop-{test}-{round}-{}",
        std::process::id()
    )
}

/// The console pipe's own rules plus the user running the test, who is not always an
/// administrator.
fn test_sddl() -> String {
    format!(
        "{CONSOLE_PIPE_SDDL}(A;;GRGW;;;{})",
        current_user_sid().unwrap()
    )
}

fn middle(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

#[test]
fn nfr3_a_console_the_vm_never_opens_ends_as_soon_as_it_is_finished() {
    let dir = scratch("never-opened");
    let mut times = Vec::new();
    for round in 0..ROUNDS {
        let mut capture = ConsoleCapture::start_with_sddl(
            &pipe_name("never-opened", round),
            &test_sddl(),
            ConsoleLog::begin_boot(&dir.join(format!("android-{round}.log")), "==== boot\n"),
        )
        .map_err(|failed| failed.0)
        .expect("the pipe is served");
        let asked = Instant::now();
        assert!(capture.finish(Duration::ZERO), "the thread ends");
        times.push(asked.elapsed());
        assert!(capture.ended());
    }
    let took = middle(times.clone());
    assert!(
        took < AT_ONCE,
        "finishing a capture whose pipe nobody opened took {took:?} in the middle ({times:?})"
    );
}

#[test]
fn nfr3_a_console_the_vm_opened_but_writes_nothing_to_ends_as_soon_as_it_is_finished() {
    let dir = scratch("quiet");
    let mut times = Vec::new();
    for round in 0..ROUNDS {
        let pipe = pipe_name("quiet", round);
        let mut capture = ConsoleCapture::start_with_sddl(
            &pipe,
            &test_sddl(),
            ConsoleLog::begin_boot(&dir.join(format!("android-{round}.log")), "==== boot\n"),
        )
        .map_err(|failed| failed.0)
        .expect("the pipe is served");
        // The VM's end stays open and silent, as a guest that has stopped printing.
        let vm = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe)
            .expect("the VM's side opens the pipe");
        let asked = Instant::now();
        assert!(capture.finish(Duration::ZERO), "the thread ends");
        times.push(asked.elapsed());
        assert!(capture.ended());
        drop(vm);
    }
    let took = middle(times.clone());
    assert!(
        took < AT_ONCE,
        "finishing a capture whose pipe is open and quiet took {took:?} in the middle \
         ({times:?})"
    );
}
