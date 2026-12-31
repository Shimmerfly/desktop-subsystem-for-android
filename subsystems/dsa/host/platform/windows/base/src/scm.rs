//! Running under the Windows Service Control Manager.
//!
//! [`run_as_service`] hands the process to the SCM, reports the service as starting until
//! `body` says its local API listens ([`report_listening`]) and running from then, turns a
//! stop or shutdown request into the stop flag `body` watches, and reports the service
//! stopped, with an exit code, once `body` returns. The SCM also tells the service each time
//! the computer's clock is set, which goes to the hook given to [`on_clock_set`].
//!
//! A client of the local API starts the service, or waits for it to begin listening, with what
//! the core has for that ([`WindowsServiceStarter`], [`ServiceStartWatch`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dsa_transport::Stop;
use dsx_process::service_start::{
    empty_status, open_service, query_state, wait_for_state, OwnedScHandle,
};
pub use dsx_process::service_start::{ServiceStartWatch, WindowsServiceStarter};

use windows_sys::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_INSUFFICIENT_BUFFER, ERROR_SERVICE_CANNOT_ACCEPT_CTRL,
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE, NO_ERROR,
};
use windows_sys::Win32::Storage::FileSystem::DELETE;
use windows_sys::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceConfigW, RegisterServiceCtrlHandlerExW,
    SetServiceStatus, StartServiceCtrlDispatcherW, QUERY_SERVICE_CONFIGW, SC_MANAGER_CONNECT,
    SC_MANAGER_CREATE_SERVICE, SERVICE_ACCEPT_PRESHUTDOWN, SERVICE_ACCEPT_SESSIONCHANGE,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ACCEPT_TIMECHANGE, SERVICE_AUTO_START,
    SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_PRESHUTDOWN_INFO, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_PRESHUTDOWN, SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN,
    SERVICE_CONTROL_STOP, SERVICE_CONTROL_TIMECHANGE, SERVICE_DISABLED, SERVICE_ERROR_NORMAL,
    SERVICE_NOTIFY_STOPPED, SERVICE_NO_CHANGE, SERVICE_PRESHUTDOWN_INFO, SERVICE_QUERY_CONFIG,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_HANDLE, SERVICE_STOP, SERVICE_STOPPED, SERVICE_STOP_PENDING,
    SERVICE_TABLE_ENTRYW, SERVICE_TIMECHANGE_INFO, SERVICE_WIN32_OWN_PROCESS,
};

/// Somebody signed in, which windows-sys has in a module this crate needs for nothing else (`WTS_SESSION_LOGON`).
const WTS_SESSION_LOGON: u32 = 5;

/// The name DSA's service is installed under.
pub const SERVICE_NAME: &str = "DsaHost";

/// The service's work: runs until the flag is set.
pub type ServiceBody = Box<dyn FnOnce(Stop) -> Result<(), String> + Send>;

/// The exit code reported when the body fails. A service-specific code, so the SCM shows
/// it as the service's own failure.
const ERROR_SERVICE_SPECIFIC_ERROR: u32 = 1066;

/// How often a stopping service tells the SCM it is still stopping.
const STOP_PENDING_EVERY: Duration = Duration::from_secs(5);

/// The exit code a service reports as it stops. A stop someone asked for (setup stopping the
/// service to replace it, the Services console, shutdown) ends with success even when
/// stopping found something wrong, which the log keeps: an error code would read as the
/// service failing, and a service configured to restart on failure would come back while
/// setup is replacing its files. Only a service that ended on its own with an error says so.
pub fn stopped_exit_code(stop_requested: bool, failed: bool) -> u32 {
    u32::from(failed && !stop_requested)
}

struct State {
    body: Mutex<Option<ServiceBody>>,
    stop: Stop,
    handle: Mutex<SERVICE_STATUS_HANDLE>,
    result: Mutex<Option<Result<(), String>>>,
    /// Set by a stop or shutdown request from the SCM.
    stop_requested: AtomicBool,
    /// Set once the service has reported itself stopped.
    stopped: AtomicBool,
    /// The checkpoint of the next stop-pending report.
    checkpoint: AtomicU32,
    /// Held around a report that must not pass the stopped one.
    reporting: Mutex<()>,
}

// SAFETY: the status handle is an opaque value the SCM lets any thread use.
unsafe impl Send for State {}
unsafe impl Sync for State {}

static STATE: OnceLock<State> = OnceLock::new();

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// What the SCM may ask of the service in `state`. Windows shutting down is heard as the
/// preshutdown, which Windows waits for as long as the service said it may take
/// ([`allow_shutdown_time`]): the shutdown after it leaves a service some five seconds, too few
/// for Android to shut down in. A service takes that too, should Windows send it alone. A
/// running service also hears each setting of the computer's clock ([`on_clock_set`]).
fn accepted_controls(state: u32) -> u32 {
    if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP
            | SERVICE_ACCEPT_PRESHUTDOWN
            | SERVICE_ACCEPT_SHUTDOWN
            | SERVICE_ACCEPT_TIMECHANGE
            | SERVICE_ACCEPT_SESSIONCHANGE
    } else {
        0
    }
}

/// What a setting of the computer's clock calls: the clock's reading just before and just
/// after it was set.
type ClockSetHook = Box<dyn Fn(SystemTime, SystemTime) + Send + Sync>;

static CLOCK_SET: Mutex<Option<ClockSetHook>> = Mutex::new(None);

/// Calls `hook` each time the computer's clock is set while the service runs (by a person, a
/// program, or Windows' time service), with the clock's reading just before and just after.
/// Windows says so itself, through the SCM; nothing watches the clock. A process the SCM did
/// not start never calls it.
pub fn on_clock_set(hook: impl Fn(SystemTime, SystemTime) + Send + Sync + 'static) {
    *CLOCK_SET.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(hook));
}

type SignInHook = Arc<dyn Fn() + Send + Sync>;

/// Who is told that somebody signed in, by the number each has.
static SIGN_INS: Mutex<BTreeMap<u64, SignInHook>> = Mutex::new(BTreeMap::new());

/// Has a hook of [`on_sign_in`] called for as long as this is there.
pub struct SignIns(u64);

impl Drop for SignIns {
    fn drop(&mut self) {
        let hook = (SIGN_INS.lock().unwrap_or_else(|e| e.into_inner())).remove(&self.0);
        drop(hook);
    }
}

/// Calls `hook` each time somebody signs in to this computer while the service runs, whoever it is. Windows says so
/// itself, through the SCM. A process the SCM did not start never calls it.
pub fn on_sign_in(hook: impl Fn() + Send + Sync + 'static) -> SignIns {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut hooks = SIGN_INS.lock().unwrap_or_else(|e| e.into_inner());
    hooks.insert(number, Arc::new(hook));
    SignIns(number)
}

fn signed_in() {
    let hooks = SIGN_INS.lock().unwrap_or_else(|e| e.into_inner());
    // Without the lock: a hook may lead to one that is dropped.
    let hooks: Vec<SignInHook> = hooks.values().map(Arc::clone).collect();
    for hook in hooks {
        hook();
    }
}

static BEFORE_STOPPED: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

/// Calls `last` once the service's work is over, however it ended, before the SCM hears that
/// the service stopped: whoever waits for that finds what `last` did. A process the SCM did not
/// start never calls it.
pub fn before_stopped(last: impl FnOnce() + Send + 'static) {
    *BEFORE_STOPPED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(last));
}

/// 100-nanosecond intervals from 1601-01-01, where a `FILETIME` counts from, to 1970-01-01.
const FILE_TIME_TO_UNIX: i64 = 116_444_736_000_000_000;

/// The time a `FILETIME` count (100-nanosecond intervals since 1601-01-01, UTC) stands for.
pub fn system_time_from_file_time(ticks: i64) -> SystemTime {
    let since_unix = i128::from(ticks) - i128::from(FILE_TIME_TO_UNIX);
    let nanos = since_unix.unsigned_abs().saturating_mul(100);
    let span = Duration::new(
        (nanos / 1_000_000_000).min(u128::from(u64::MAX)) as u64,
        (nanos % 1_000_000_000) as u32,
    );
    if since_unix >= 0 {
        UNIX_EPOCH.checked_add(span).unwrap_or(UNIX_EPOCH)
    } else {
        UNIX_EPOCH.checked_sub(span).unwrap_or(UNIX_EPOCH)
    }
}

/// Hands the SCM's word that the clock was set, a `SERVICE_TIMECHANGE_INFO`, to the hook.
fn clock_set(info: &SERVICE_TIMECHANGE_INFO) {
    let before = system_time_from_file_time(info.liOldTime);
    let after = system_time_from_file_time(info.liNewTime);
    let hook = CLOCK_SET.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hook) = hook.as_ref() {
        hook(before, after);
    }
}

/// Whether the SCM's `control` stops the service.
fn stops(control: u32) -> bool {
    matches!(
        control,
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_PRESHUTDOWN | SERVICE_CONTROL_SHUTDOWN
    )
}

/// Has Windows wait up to `time` for this service when it shuts down or restarts. Does nothing
/// in a process the SCM did not start.
pub fn allow_shutdown_time(time: Duration) {
    if STATE.get().is_none() {
        return;
    }
    let info = SERVICE_PRESHUTDOWN_INFO {
        dwPreshutdownTimeout: time.as_millis().min(u128::from(u32::MAX)) as u32,
    };
    let set = open_service(SERVICE_NAME, SERVICE_CHANGE_CONFIG).and_then(|service| {
        // SAFETY: a valid service handle opened with the right to change it, and the structure
        // this information level takes.
        let done = unsafe {
            ChangeServiceConfig2W(
                service.0,
                SERVICE_CONFIG_PRESHUTDOWN_INFO,
                (&raw const info).cast(),
            )
        };
        if done == 0 {
            Err(std::io::Error::last_os_error().to_string())
        } else {
            Ok(())
        }
    });
    if let Err(why) = set {
        eprintln!(
            "Windows may not wait for Android to shut down when the computer does: the service's \
             preshutdown time was not set ({why})"
        );
    }
}

fn report(state: u32, exit_code: u32, wait_hint_ms: u32) {
    report_with_checkpoint(state, exit_code, wait_hint_ms, 0);
}

fn report_with_checkpoint(state: u32, exit_code: u32, wait_hint_ms: u32, checkpoint: u32) {
    let Some(shared) = STATE.get() else { return };
    let handle = *shared.handle.lock().unwrap_or_else(|e| e.into_inner());
    if handle.is_null() {
        return;
    }
    let accepted = accepted_controls(state);
    let (win32, specific) = if exit_code == 0 {
        (NO_ERROR, 0)
    } else {
        (ERROR_SERVICE_SPECIFIC_ERROR, exit_code)
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWin32ExitCode: win32,
        dwServiceSpecificExitCode: specific,
        dwCheckPoint: checkpoint,
        dwWaitHint: wait_hint_ms,
    };
    // SAFETY: a handle from RegisterServiceCtrlHandlerExW and a valid status.
    unsafe { SetServiceStatus(handle, &status) };
}

/// Tells the SCM the service is still stopping, with a new checkpoint each time, until it
/// has stopped: stopping every user's Android can take longer than one wait hint, and a service that
/// stays silent past it looks hung to the SCM and to setup waiting for it.
fn keep_reporting_stop_pending() {
    let spawned = std::thread::Builder::new()
        .name("dsa-stop-pending".into())
        .spawn(|| {
            let Some(shared) = STATE.get() else { return };
            loop {
                {
                    // Never after the stopped report: the SCM takes the last word it hears.
                    let _order = shared.reporting.lock().unwrap_or_else(|e| e.into_inner());
                    if shared.stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    let checkpoint = shared.checkpoint.fetch_add(1, Ordering::Relaxed) + 1;
                    report_with_checkpoint(
                        SERVICE_STOP_PENDING,
                        0,
                        (STOP_PENDING_EVERY * 4).as_millis() as u32,
                        checkpoint,
                    );
                }
                std::thread::sleep(STOP_PENDING_EVERY);
            }
        });
    if let Err(why) = spawned {
        eprintln!("the service cannot report that it is stopping: {why}");
    }
}

unsafe extern "system" fn control_handler(
    control: u32,
    event_type: u32,
    event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_TIMECHANGE => {
            if !event_data.is_null() {
                // SAFETY: for this control the SCM passes a SERVICE_TIMECHANGE_INFO, valid
                // for the call.
                let info: SERVICE_TIMECHANGE_INFO =
                    unsafe { std::ptr::read_unaligned(event_data.cast()) };
                // A panic must not cross into Windows.
                let _ = std::panic::catch_unwind(|| clock_set(&info));
            }
            NO_ERROR
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            if event_type == WTS_SESSION_LOGON {
                // A panic must not cross into Windows.
                let _ = std::panic::catch_unwind(signed_in);
            }
            NO_ERROR
        }
        control if stops(control) => {
            let first = STATE.get().is_some_and(|shared| {
                shared.stop.stop();
                !shared.stop_requested.swap(true, Ordering::Relaxed)
            });
            // Stopping every user's Android may take a while; say so, so the SCM waits.
            report(SERVICE_STOP_PENDING, 0, 60_000);
            if first {
                keep_reporting_stop_pending();
            }
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut windows_sys::core::PWSTR) {
    let Some(shared) = STATE.get() else { return };
    // The name is ignored for a service that runs alone in its process.
    let name = wide("");
    // SAFETY: a NUL-terminated name and a handler with the right signature.
    let handle = unsafe {
        RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control_handler), std::ptr::null())
    };
    if handle.is_null() {
        *shared.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Err(format!(
            "registering with the Service Control Manager failed: {}",
            std::io::Error::last_os_error()
        )));
        return;
    }
    *shared.handle.lock().unwrap_or_else(|e| e.into_inner()) = handle;
    // Running is reported by the body once its local API listens ([`report_listening`]), so
    // a client that waits for the service to run finds the pipe there.
    report(SERVICE_START_PENDING, 0, 10_000);
    let body = shared.body.lock().unwrap_or_else(|e| e.into_inner()).take();
    let result = match body {
        Some(body) => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            body(shared.stop.clone())
        })) {
            Ok(res) => res,
            Err(payload) => {
                let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "unknown panic".to_string()
                };
                Err(format!("the service panicked: {msg}"))
            }
        },
        None => Err("the service was started twice".into()),
    };
    if let Err(why) = &result {
        eprintln!("the service stopped with an error: {why}");
    }
    // A service that stopped itself (to restart into new files) set the flag, not the SCM;
    // it ends with success all the same, so the flag counts as a stop that was asked for.
    let asked = shared.stop_requested.load(Ordering::Relaxed) || shared.stop.is_stopped();
    let last = (BEFORE_STOPPED.lock().unwrap_or_else(|e| e.into_inner())).take();
    // The last line of the log, which ends with `last`.
    eprintln!("the service let go of all it held; it ends its log and tells Windows it stopped");
    if let Some(last) = last {
        last();
    }
    {
        let _order = shared.reporting.lock().unwrap_or_else(|e| e.into_inner());
        shared.stopped.store(true, Ordering::Relaxed);
        report(
            SERVICE_STOPPED,
            stopped_exit_code(asked, result.is_err()),
            0,
        );
    }
    *shared.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
}

/// Rung each time a body says its local API listens ([`report_listening`]), in a process the
/// SCM started or not, for whoever asked ([`ring_when_listening`]); nobody does in a real run.
static LISTENING: OnceLock<dsa_host_core::queue::Bells> = OnceLock::new();

/// Rings `bell` each time a service body in this process says its local API listens, also
/// where the SCM did not start it and so cannot tell: a client run beside it waits on the
/// bell for the pipe to be there.
pub fn ring_when_listening(bell: &dsa_host_core::queue::Bell) {
    LISTENING.get_or_init(Default::default).add(bell.clone());
}

/// The checkpoint of the start the service reports while work before its local API (moving the
/// users' folders) goes on, and whether it already reported running.
static START_CHECKPOINT: AtomicU32 = AtomicU32::new(0);
static REPORTED_RUNNING: AtomicBool = AtomicBool::new(false);

/// Tells the SCM the start goes on, with the next checkpoint: called each time the work before
/// the local API makes progress (a file or a part of one moved), so a long move never looks
/// hung, however long it takes. Does nothing outside the service or once it runs.
pub fn report_start_progress() {
    let Some(shared) = STATE.get() else { return };
    let _order = shared.reporting.lock().unwrap_or_else(|e| e.into_inner());
    if REPORTED_RUNNING.load(Ordering::Relaxed)
        || shared.stopped.load(Ordering::Relaxed)
        || shared.stop.is_stopped()
    {
        return;
    }
    let checkpoint = START_CHECKPOINT.fetch_add(1, Ordering::Relaxed) + 1;
    report_with_checkpoint(SERVICE_START_PENDING, 0, 30_000, checkpoint);
}

/// Tells the SCM the service runs: called by the body once its local API listens, so that
/// running means a client can connect ([`ServiceStartWatch`]). Does nothing in a process the
/// SCM did not start, or once the service has reported itself stopped.
pub fn report_listening() {
    if let Some(listening) = LISTENING.get() {
        listening.ring();
    }
    let Some(shared) = STATE.get() else { return };
    let _order = shared.reporting.lock().unwrap_or_else(|e| e.into_inner());
    if shared.stopped.load(Ordering::Relaxed) || shared.stop.is_stopped() {
        return;
    }
    REPORTED_RUNNING.store(true, Ordering::Relaxed);
    report(SERVICE_RUNNING, 0, 0);
}

/// Hands the process to the SCM and runs `body` as the service. Returns once the service
/// has stopped, with `body`'s result. Fails at once when the process was not started by
/// the SCM.
pub fn run_as_service(body: ServiceBody) -> Result<(), String> {
    let state = State {
        body: Mutex::new(Some(body)),
        stop: Stop::new(),
        handle: Mutex::new(std::ptr::null_mut()),
        result: Mutex::new(None),
        stop_requested: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
        checkpoint: AtomicU32::new(0),
        reporting: Mutex::new(()),
    };
    if STATE.set(state).is_err() {
        return Err("run_as_service was called twice".into());
    }
    let mut name = wide("");
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: a table ending in a null entry; it returns once the service has stopped.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(format!(
            "not started by the Service Control Manager ({}); \
             run `dsa-hostd serve <config>` to serve in the foreground",
            std::io::Error::last_os_error()
        ));
    }
    STATE
        .get()
        .and_then(|shared| {
            shared
                .result
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
        })
        .unwrap_or_else(|| Err("the service ended without reporting a result".into()))
}

/// Whether the service starts with Windows or cannot be started at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartType {
    Automatic,
    Disabled,
}

/// Sets how the service `name` starts. Setup holds the service with
/// [`StartType::Disabled`] from just before it stops it until its new files are in place:
/// the `dsa` command (which the settings app runs every few seconds) starts a stopped
/// service on its own, and would otherwise bring the old one back while setup replaces it.
pub fn set_start_type(name: &str, start: StartType) -> Result<(), String> {
    let service = open_service(name, SERVICE_CHANGE_CONFIG)?;
    let start = match start {
        StartType::Automatic => SERVICE_AUTO_START,
        StartType::Disabled => SERVICE_DISABLED,
    };
    // SAFETY: a valid service handle; every other setting stays as it is.
    let changed = unsafe {
        ChangeServiceConfigW(
            service.0,
            SERVICE_NO_CHANGE,
            start,
            SERVICE_NO_CHANGE,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if changed == 0 {
        return Err(format!(
            "changing how service {name:?} starts failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Whether the service `name` is running (or starting, or stopping) now.
pub fn is_running(name: &str) -> Result<bool, String> {
    let service = open_service(name, SERVICE_QUERY_STATUS)?;
    Ok(query_state(&service, name)? != SERVICE_STOPPED)
}

/// Waits up to `timeout` for the service `name` to be stopped, on the SCM's notification of
/// its state; the time limit bounds that one wait.
pub fn wait_until_stopped(name: &str, timeout: Duration) -> Result<(), String> {
    let service = open_service(name, SERVICE_QUERY_STATUS)?;
    if query_state(&service, name)? == SERVICE_STOPPED {
        return Ok(());
    }
    let deadline = Instant::now() + timeout;
    if wait_for_state(name, SERVICE_NOTIFY_STOPPED, &Stop::new(), Some(deadline)) {
        return Ok(());
    }
    Err(format!(
        "service {name:?} did not stop within {} seconds",
        timeout.as_secs()
    ))
}

/// Asks the service `name` to stop, if it runs, and waits up to `timeout` for it. Returns
/// whether it was running.
pub fn stop_and_wait(name: &str, timeout: Duration) -> Result<bool, String> {
    let service = open_service(name, SERVICE_STOP | SERVICE_QUERY_STATUS)?;
    if query_state(&service, name)? == SERVICE_STOPPED {
        return Ok(false);
    }
    let mut status = empty_status();
    // SAFETY: a valid service handle opened with the right to stop it.
    if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } == 0 {
        let err = std::io::Error::last_os_error();
        // Already stopping, or stopped meanwhile: the wait below sees it through.
        let stopping = [ERROR_SERVICE_NOT_ACTIVE, ERROR_SERVICE_CANNOT_ACCEPT_CTRL]
            .iter()
            .any(|code| err.raw_os_error() == Some(*code as i32));
        if !stopping {
            return Err(format!("stopping service {name:?} failed: {err}"));
        }
    }
    drop(service);
    wait_until_stopped(name, timeout)?;
    Ok(true)
}

/// Reads the configured binary command line of service `name`. Returns `Ok(None)` when no
/// service with that name is registered.
pub fn query_binary_path(name: &str) -> Result<Option<String>, String> {
    // SAFETY: local active SCM database opened for connect only.
    let scm = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        return Err(format!(
            "opening the Service Control Manager failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let scm = OwnedScHandle(scm);
    let name_w = wide(name);
    // SAFETY: valid SCM handle and NUL-terminated service name.
    let service = unsafe { OpenServiceW(scm.0, name_w.as_ptr(), SERVICE_QUERY_CONFIG) };
    if service.is_null() {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) {
            return Ok(None);
        }
        return Err(format!("opening service {name:?} failed: {err}"));
    }
    let service = OwnedScHandle(service);
    let mut needed = 0u32;
    // SAFETY: probes required buffer size.
    unsafe { QueryServiceConfigW(service.0, std::ptr::null_mut(), 0, &mut needed) };
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || needed == 0 {
        return Err(format!(
            "querying service {name:?} configuration failed: {err}"
        ));
    }
    let mut buffer = vec![0u8; needed as usize];
    let config_ptr = buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
    // SAFETY: allocated at least `needed` bytes and aligned via QueryServiceConfigW copy.
    if unsafe { QueryServiceConfigW(service.0, config_ptr, needed, &mut needed) } == 0 {
        return Err(format!(
            "reading service {name:?} configuration failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `lpBinaryPathName` points inside `buffer` (or null) while `buffer` stays alive.
    let binary_ptr = unsafe { std::ptr::read_unaligned(config_ptr).lpBinaryPathName };
    if binary_ptr.is_null() {
        return Ok(None);
    }
    let mut len = 0usize;
    // SAFETY: NUL-terminated UTF-16 string inside `buffer`.
    unsafe {
        while *binary_ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(binary_ptr, len);
        Ok(Some(String::from_utf16_lossy(slice)))
    }
}

/// Registers `name` as an automatic `LocalSystem` Win32 service running `binary_path`, or
/// stops and updates the existing service's binary path and start type if already present.
pub fn register_or_update_service(
    name: &str,
    display_name: &str,
    binary_path: &str,
    start: StartType,
) -> Result<(), String> {
    // SAFETY: connect and create rights on the local active SCM database.
    let scm = unsafe {
        OpenSCManagerW(
            std::ptr::null(),
            std::ptr::null(),
            SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE,
        )
    };
    if scm.is_null() {
        return Err(format!(
            "opening the Service Control Manager failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let scm = OwnedScHandle(scm);
    let name_w = wide(name);
    let display_w = wide(display_name);
    let binary_w = wide(binary_path);
    let start_type = match start {
        StartType::Automatic => SERVICE_AUTO_START,
        StartType::Disabled => SERVICE_DISABLED,
    };
    // SAFETY: valid SCM handle and NUL-terminated strings.
    let existing = unsafe {
        OpenServiceW(
            scm.0,
            name_w.as_ptr(),
            SERVICE_CHANGE_CONFIG | SERVICE_QUERY_STATUS | SERVICE_STOP,
        )
    };
    if existing.is_null() {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) {
            return Err(format!("opening service {name:?} failed: {err}"));
        }
        // SAFETY: creating a new LocalSystem service in the local active SCM database.
        let created = unsafe {
            CreateServiceW(
                scm.0,
                name_w.as_ptr(),
                display_w.as_ptr(),
                SERVICE_QUERY_STATUS | SERVICE_START | SERVICE_CHANGE_CONFIG,
                SERVICE_WIN32_OWN_PROCESS,
                start_type,
                SERVICE_ERROR_NORMAL,
                binary_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if created.is_null() {
            return Err(format!(
                "creating service {name:?} failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let _service = OwnedScHandle(created);
        return Ok(());
    }
    let service = OwnedScHandle(existing);
    if query_state(&service, name)? != SERVICE_STOPPED {
        drop(service);
        let _ = stop_and_wait(name, Duration::from_secs(300));
        let reopened = OwnedScHandle(open_service(name, SERVICE_CHANGE_CONFIG)?.0);
        // SAFETY: updating the existing service's binary path and start type.
        if unsafe {
            ChangeServiceConfigW(
                reopened.0,
                SERVICE_NO_CHANGE,
                start_type,
                SERVICE_NO_CHANGE,
                binary_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                display_w.as_ptr(),
            )
        } == 0
        {
            return Err(format!(
                "updating service {name:?} failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        return Ok(());
    }
    // SAFETY: updating the stopped service's binary path and start type.
    if unsafe {
        ChangeServiceConfigW(
            service.0,
            SERVICE_NO_CHANGE,
            start_type,
            SERVICE_NO_CHANGE,
            binary_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            display_w.as_ptr(),
        )
    } == 0
    {
        return Err(format!(
            "updating service {name:?} failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Stops `name` if running and deletes its Windows service registration. Returns `Ok(true)` if
/// deleted, or `Ok(false)` when no service with that name exists.
pub fn unregister_service(name: &str, timeout: Duration) -> Result<bool, String> {
    // SAFETY: local active SCM database opened for connect only.
    let scm = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        return Err(format!(
            "opening the Service Control Manager failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let scm = OwnedScHandle(scm);
    let name_w = wide(name);
    // SAFETY: valid SCM handle and NUL-terminated service name.
    let existing = unsafe {
        OpenServiceW(
            scm.0,
            name_w.as_ptr(),
            SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE,
        )
    };
    if existing.is_null() {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) {
            return Ok(false);
        }
        return Err(format!("opening service {name:?} failed: {err}"));
    }
    let service = OwnedScHandle(existing);
    if query_state(&service, name)? != SERVICE_STOPPED {
        drop(service);
        stop_and_wait(name, timeout)?;
        let reopened = OwnedScHandle(open_service(name, DELETE)?.0);
        // SAFETY: handle opened with DELETE right.
        if unsafe { DeleteService(reopened.0) } == 0 {
            return Err(format!(
                "deleting service {name:?} failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        return Ok(true);
    }
    // SAFETY: handle opened with DELETE right.
    if unsafe { DeleteService(service.0) } == 0 {
        return Err(format!(
            "deleting service {name:?} failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr15_a_requested_stop_ends_with_success_so_the_scm_does_not_restart_it() {
        // Setup stopping the service, even when stopping an Android went wrong.
        assert_eq!(stopped_exit_code(true, true), 0);
        assert_eq!(stopped_exit_code(true, false), 0);
        // A service that ended on its own with an error says so.
        assert_eq!(stopped_exit_code(false, true), 1);
        assert_eq!(stopped_exit_code(false, false), 0);
    }

    #[test]
    fn fr2_windows_waits_for_android_to_shut_down_before_it_does() {
        let running = accepted_controls(SERVICE_RUNNING);
        assert_ne!(running & SERVICE_ACCEPT_PRESHUTDOWN, 0);
        assert_ne!(running & SERVICE_ACCEPT_STOP, 0);
        assert_eq!(accepted_controls(SERVICE_STOP_PENDING), 0);
        for control in [
            SERVICE_CONTROL_STOP,
            SERVICE_CONTROL_PRESHUTDOWN,
            SERVICE_CONTROL_SHUTDOWN,
        ] {
            assert!(stops(control));
        }
        assert!(!stops(SERVICE_CONTROL_INTERROGATE));
    }

    #[test]
    fn fr3_the_service_hears_when_somebody_signs_in_for_as_long_as_it_waits_for_that() {
        assert_ne!(
            accepted_controls(SERVICE_RUNNING) & SERVICE_ACCEPT_SESSIONCHANGE,
            0
        );
        assert!(!stops(SERVICE_CONTROL_SESSIONCHANGE));
        let heard = Arc::new(AtomicU32::new(0));
        let its = Arc::clone(&heard);
        let waits = on_sign_in(move || {
            its.fetch_add(1, Ordering::Relaxed);
        });
        signed_in();
        assert_eq!(heard.load(Ordering::Relaxed), 1);
        drop(waits);
        signed_in();
        assert_eq!(heard.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn fr54_the_service_hears_when_the_computers_clock_is_set() {
        assert_ne!(
            accepted_controls(SERVICE_RUNNING) & SERVICE_ACCEPT_TIMECHANGE,
            0
        );
        assert!(!stops(SERVICE_CONTROL_TIMECHANGE));
        // The SCM's times count 100 ns from 1601.
        assert_eq!(system_time_from_file_time(FILE_TIME_TO_UNIX), UNIX_EPOCH);
        assert_eq!(
            system_time_from_file_time(FILE_TIME_TO_UNIX + 17_660_000_000_000_005),
            UNIX_EPOCH + Duration::new(1_766_000_000, 500)
        );
        assert_eq!(
            system_time_from_file_time(FILE_TIME_TO_UNIX - 10_000_000),
            UNIX_EPOCH - Duration::from_secs(1)
        );
    }

    #[test]
    fn fr54_a_setting_of_the_clock_reaches_the_hook_with_the_times_before_and_after() {
        let heard = std::sync::Arc::new(Mutex::new(Vec::new()));
        {
            let heard = std::sync::Arc::clone(&heard);
            on_clock_set(move |before, after| heard.lock().unwrap().push((before, after)));
        }
        let info = SERVICE_TIMECHANGE_INFO {
            liOldTime: FILE_TIME_TO_UNIX,
            liNewTime: FILE_TIME_TO_UNIX + 36_000_000_000,
        };
        // SAFETY: the control handler reads the info it is given and nothing else.
        let answer = unsafe {
            control_handler(
                SERVICE_CONTROL_TIMECHANGE,
                0,
                (&raw const info).cast_mut().cast(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(answer, NO_ERROR);
        assert_eq!(
            *heard.lock().unwrap(),
            [(UNIX_EPOCH, UNIX_EPOCH + Duration::from_secs(3600))]
        );
        *CLOCK_SET.lock().unwrap() = None;
    }
}
