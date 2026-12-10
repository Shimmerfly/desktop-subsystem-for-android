//! Opening an app from its Start menu shortcut, a pinned taskbar button or Windows search.
//!
//! The app's window program then starts with no window manager behind it, and maybe no
//! Android either. Before it becomes the app's window host it makes sure both run: it starts the
//! window manager when its pipe is not there, because Android cannot finish booting without the
//! renderer in it, then asks the service to start the user's Android and waits until it is
//! ready. While it waits it shows a window under the app's name
//! and icon with the boot animation in it, so the taskbar shows the app at once. Then it connects to the window manager
//! as the app's window host, which asks Android for the app; if the app has a window host
//! already, that one gets the app and this program ends, so an app never has two.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dsa_host_core::compositor::boot_splash::{ready_android, SplashPurpose};
use dsa_host_core::follower::{reach_until, ServiceStarts};
use dsa_transport::Connector;

use super::starting_splash::SplashControl;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_SEM_TIMEOUT};
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

/// How long Android may take to start before opening the app gives up.
pub const START_ANDROID: Duration = dsa_host_core::host_api::APP_START_ANDROID;

/// How long the window manager may take to open its pipe once started.
pub const START_WINDOW_MANAGER: Duration = Duration::from_secs(20);

/// The build the window program names itself by on the local API.
const BUILD: &str = "dsa-app-window";

/// The name of the value in `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run` the installer
/// starts the window manager with at sign-in, which says where it is.
pub const RUN_VALUE: &str = "DsaWindowManager";

/// The window manager's file name, beside the installed window host.
pub const WINDOW_MANAGER_NAME: &str = "dsa-wm.exe";

/// Makes sure the caller's Android runs: asks the service at `api` to start it when it is
/// stopped and waits until it runs. `waiting` is called once when it has to wait, to show
/// that something is happening.
pub fn ensure_android(api: &mut dyn Connector, waiting: impl FnMut()) -> Result<(), String> {
    // The service sizes Android's display from this when it starts it. It can still start
    // without: the last record, or the image's size, serves.
    if let Err(why) = crate::monitors::record_current() {
        eprintln!("{BUILD}: {why}");
    }
    ready_android(SplashPurpose::Launch, api, BUILD, START_ANDROID, waiting)
}

/// Plays the boot animation in the waiting window until the user closes it, for the settings
/// app's About page (`dsa-app-window.exe --boot-animation`). Android is not started and the
/// service at `api` is never asked anything; the window runs on the calling thread, so the
/// program ends when it closes.
pub fn preview_boot_animation(
    api: &mut dyn Connector,
    logger: Option<Arc<crate::compositor::log::CompositorLogger>>,
) -> Result<(), String> {
    let mut logger = Some(logger);
    ready_android(SplashPurpose::Preview, api, BUILD, START_ANDROID, || {
        if let Some(logger) = logger.take() {
            super::starting_splash::run_preview(logger);
        }
    })
}

/// Makes sure the window manager runs: when `running` says it does not, `start` starts it,
/// and this waits at most `timeout` for `running` to say it does. `running` is asked again
/// only when `listening` says the window manager's pipe has begun listening (its listener
/// sets an event once the pipe is made, [`crate::pipe::PipeStarts`]), so the wait wakes once
/// for that and never on a timer; `timeout` is its only deadline.
pub fn ensure_window_manager(
    listening: &mut dyn ServiceStarts,
    mut running: impl FnMut() -> bool,
    start: impl FnOnce() -> Result<(), String>,
    timeout: Duration,
) -> Result<(), String> {
    // Armed before the first look, so a window manager that begins listening after it is
    // not missed by the wait.
    listening.arm();
    if running() {
        return Ok(());
    }
    start()?;
    let deadline = Instant::now() + timeout;
    reach_until(listening, deadline, || running().then_some(())).ok_or_else(|| {
        format!(
            "the DSA Window Manager did not start within {} s",
            timeout.as_secs()
        )
    })
}

/// Makes sure what an app needs runs, in the order that works: Android cannot finish booting
/// until the window manager serves its renderer.
pub fn prepare_app(
    window_manager: impl FnOnce() -> Result<(), String>,
    android: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    window_manager()?;
    android()
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Whether the pipe `name` (without `\\.\pipe\`) is open for connections, without connecting.
pub fn pipe_exists(name: &str) -> bool {
    let path = wide(&format!(r"\\.\pipe\{name}"));
    // SAFETY: a NUL-terminated name. It returns at once when there is no such pipe.
    let free = unsafe { WaitNamedPipeW(path.as_ptr(), 1) } != 0;
    // A pipe whose every instance is busy is there all the same.
    free || unsafe { GetLastError() } == ERROR_SEM_TIMEOUT
}

/// Where the window manager is: the program the installer starts at sign-in, else the one
/// beside `beside` (the installed window host).
pub fn window_manager_path(beside: Option<&Path>) -> Option<PathBuf> {
    run_value()
        .map(|command| PathBuf::from(command.trim().trim_matches('"')))
        .filter(|path| path.is_file())
        .or_else(|| {
            beside
                .and_then(Path::parent)
                .map(|dir| dir.join(WINDOW_MANAGER_NAME))
                .filter(|path| path.is_file())
        })
}

/// The command the installer starts the window manager with at sign-in.
fn run_value() -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let key = wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run");
    let value = wide(RUN_VALUE);
    let mut buffer = vec![0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: NUL-terminated names and a buffer of the size given.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

/// Runs `program` with `arguments` and lets it go: a window the user asked for, so Windows
/// shows the busy pointer until it is ready.
pub fn run_program(program: &Path, arguments: &str) -> Result<(), String> {
    // SAFETY: a plain structure, zero is its documented initial state.
    let mut startup: windows_sys::Win32::System::Threading::STARTUPINFOW =
        unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of_val(&startup) as u32;
    run_with(program, arguments, &startup)
}

/// Runs `program` with `arguments` in the background and lets it go: a program the user did
/// not start, such as the window manager, which shows no window and so would leave the busy
/// pointer spinning while it starts.
pub fn run_in_background(program: &Path, arguments: &str) -> Result<(), String> {
    run_with(
        program,
        arguments,
        &crate::background_process::startup_info(),
    )
}

fn run_with(
    program: &Path,
    arguments: &str,
    startup: &windows_sys::Win32::System::Threading::STARTUPINFOW,
) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{CreateProcessW, PROCESS_INFORMATION};
    let application = wide(&program.to_string_lossy());
    let mut command_line = wide(&format!("\"{}\" {arguments}", program.display()));
    // SAFETY: a plain structure, zero is its documented initial state.
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: NUL-terminated strings; the command line buffer is writable, as the call needs.
    let created = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
            std::ptr::null(),
            std::ptr::null(),
            startup,
            &mut process,
        )
    };
    if created == 0 {
        return Err(format!(
            "could not run {}: {}",
            program.display(),
            io::Error::last_os_error()
        ));
    }
    // SAFETY: handles CreateProcessW returned, closed once.
    unsafe {
        CloseHandle(process.hProcess);
        CloseHandle(process.hThread);
    }
    Ok(())
}

/// Tells the user why the app could not be opened, in a message box titled `title`.
pub fn tell_user(title: &str, text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let title = wide(title);
    let text = wide(text);
    // SAFETY: NUL-terminated strings that outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// Tells the user that something they asked for went well, in a message box titled `title`.
pub fn tell_user_done(title: &str, text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
    let title = wide(title);
    let text = wide(text);
    // SAFETY: NUL-terminated strings that outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        )
    };
}

/// What the waiting window says of itself to a screen reader, in the user's display language.
pub fn starting_text() -> &'static str {
    super::messages::starting(crate::ui_language::user_language())
}

/// The window shown while Android starts for something the user opened, so the taskbar shows
/// at once that it is coming: the boot animation under the robot head and "Starting Android",
/// on a taskbar button of its own ([`super::starting_splash`]). It fades out when it is closed.
pub struct StartingWindow {
    control: Arc<SplashControl>,
    thread: Option<JoinHandle<()>>,
}

impl StartingWindow {
    /// Shows the window on a thread of its own. What it showed, and how long
    /// its frames took, goes to `logger`.
    pub fn show(logger: Option<Arc<crate::compositor::log::CompositorLogger>>) -> StartingWindow {
        let control = Arc::new(SplashControl::default());
        let shared = Arc::clone(&control);
        let thread = thread::Builder::new()
            .name("dsa-app-window-starting".into())
            .spawn(move || super::starting_splash::run(SplashPurpose::Launch, shared, logger))
            .ok();
        StartingWindow { control, thread }
    }

    /// Closes the window and waits for its thread.
    pub fn close(mut self) {
        self.end();
    }

    /// Lets the window go on by itself, closed through the control this returns. Nothing waits
    /// for its thread, which ends when the window has closed or with the program.
    pub fn detach(mut self) -> Arc<SplashControl> {
        self.thread.take();
        Arc::clone(&self.control)
    }

    fn end(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Closed as soon as it is open, if it is not yet; the thread ends once it has gone.
        self.control.close();
        let _ = thread.join();
    }
}

impl Drop for StartingWindow {
    fn drop(&mut self) {
        self.end();
    }
}
