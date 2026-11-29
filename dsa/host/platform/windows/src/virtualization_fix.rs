//! `dsa virtualization fix` on Windows: turns on what keeps the hypervisor off, for the causes
//! the user approved in DSA Settings ([Fix and restart]) or in setup, and only those it reads as
//! off now ([`dsa_host_core::virtualization_fix::decide`]).
//!
//! It runs as an administrator: DSA Settings starts it through the administrator prompt
//! (`runas`), and setup runs it as the system after the user agreed. The service never runs it:
//! the boot configuration is the whole computer's, so an ordinary user's click must not change
//! it through a service that runs as the system.
//!
//! The changes:
//!
//! - Virtual Machine Platform: `DismEnableFeature` on the running Windows, with the features it
//!   needs (`EnableAll`), the way `Enable-WindowsOptionalFeature` does it. The DISM API never
//!   restarts the computer itself; it only says a restart is needed.
//! - `hypervisorlaunchtype`: the BCD WMI provider sets element `0x250000f0` of the boot entry
//!   the running system started from (`{current}`) to 1 (Auto), the same provider and entry the
//!   service reads ([`crate::host_virtualization`]). `bcdedit /set {current} hypervisorlaunchtype
//!   auto` would do the same, but through a process whose answer is localized text, and its
//!   `{current}` would be resolved apart from the reading this change is decided on.
//!
//! Neither takes effect before the computer restarts, and nothing here restarts it. Every line it
//! says goes to `virtualization-fix.log` in the machine's DSA logs folder too, since a run through
//! the administrator prompt has no window, and setup's has no console.

use dsa_host_core::host_virtualization::VirtualizationCause;

use crate::host_virtualization::{
    CURRENT_BOOT_ENTRY, HYPERVISOR_FEATURES, HYPERVISOR_LAUNCH_AUTO, HYPERVISOR_LAUNCH_TYPE_ELEMENT,
};

/// The name of the log file in the machine's DSA logs folder.
pub const LOG_FILE: &str = "virtualization-fix.log";

/// One change the helper makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixStep {
    /// `DismEnableFeature` of the feature `name` on the running Windows, with the features it
    /// needs when `enable_all`.
    EnableFeature {
        name: &'static str,
        enable_all: bool,
    },
    /// `BcdObject.SetIntegerElement(element, value)` on the boot entry `object`.
    SetBootInteger {
        object: &'static str,
        element: u32,
        value: u64,
    },
}

impl FixStep {
    /// The step for `cause`; `None` for the firmware's virtualization, which software cannot
    /// change.
    pub fn for_cause(cause: VirtualizationCause) -> Option<FixStep> {
        match cause {
            VirtualizationCause::FirmwareOff => None,
            VirtualizationCause::PlatformFeatureOff => Some(FixStep::EnableFeature {
                // Virtual Machine Platform, which DSA asks for, not Hyper-V's own hypervisor.
                name: HYPERVISOR_FEATURES[0],
                enable_all: true,
            }),
            VirtualizationCause::HypervisorLaunchOff => Some(FixStep::SetBootInteger {
                object: CURRENT_BOOT_ENTRY,
                element: HYPERVISOR_LAUNCH_TYPE_ELEMENT,
                value: HYPERVISOR_LAUNCH_AUTO,
            }),
        }
    }

    /// The step as the log says it.
    pub fn describe(&self) -> String {
        match self {
            FixStep::EnableFeature { name, enable_all } => format!(
                "DismEnableFeature {name} on the running Windows{}, without a restart",
                if *enable_all {
                    ", with the features it needs"
                } else {
                    ""
                }
            ),
            FixStep::SetBootInteger {
                object,
                element,
                value,
            } => format!(
                "BcdObject.SetIntegerElement(0x{element:08x}, {value}) on the boot entry {object} \
                 (hypervisorlaunchtype Auto for the running Windows)"
            ),
        }
    }
}

/// The log file in the machine's DSA folder `root`.
pub fn log_file(root: &crate::paths::MachineRoot) -> std::path::PathBuf {
    root.logs().join(LOG_FILE)
}

/// Runs the helper for the causes `asked` (each one software can change): reads the computer
/// again, changes only what both was asked for and reads as off now, and says how it went.
/// Returns the outcome, whose exit code the settings app reads, and the lines it said, which
/// also go to [`LOG_FILE`].
#[cfg(windows)]
pub fn run(
    asked: &[VirtualizationCause],
    from_setup: bool,
) -> (dsa_host_core::virtualization_fix::FixOutcome, Vec<String>) {
    use dsa_host_core::virtualization_fix::{
        decide, log_line, outcome, ChangeResult, Decision, FixOutcome,
    };
    let mut lines = vec![format!(
        "virtualization fix: asked by {} for {}",
        if from_setup {
            "setup"
        } else {
            "DSA Settings or dsa"
        },
        asked
            .iter()
            .map(|cause| cause.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )];
    let finish = |lines: Vec<String>, outcome: FixOutcome| {
        write_log(&lines);
        for line in &lines {
            eprintln!("{line}");
        }
        (outcome, lines)
    };
    if !runs_as_administrator() {
        let result = FixOutcome::NotAdministrator;
        lines.push(format!(
            "virtualization fix: not run as an administrator, so nothing was read or changed; {}",
            log_line(&[], result)
        ));
        return finish(lines, result);
    }
    let raw = crate::host_virtualization::read_raw();
    let now = crate::host_virtualization::interpret(&raw);
    lines.push(crate::host_virtualization::log_line(&raw, &now));
    let mut results = Vec::new();
    for (cause, decision) in decide(asked, &now) {
        let result = match decision {
            Decision::AlreadyOn => ChangeResult::AlreadyOn,
            Decision::NotRead => ChangeResult::NotRead,
            Decision::Change => match FixStep::for_cause(cause) {
                None => ChangeResult::NotRead,
                Some(step) => {
                    lines.push(format!("virtualization fix: {}", step.describe()));
                    match apply(step) {
                        Ok(notes) => {
                            lines.extend(
                                notes
                                    .into_iter()
                                    .map(|note| format!("virtualization fix: {note}")),
                            );
                            ChangeResult::Changed
                        }
                        Err(why) => ChangeResult::Failed(why),
                    }
                }
            },
        };
        results.push((cause, result));
    }
    let result = outcome(&results);
    lines.push(log_line(&results, result));
    finish(lines, result)
}

/// Makes the change `step`. Returns notes for the log, or why it failed.
#[cfg(windows)]
fn apply(step: FixStep) -> Result<Vec<String>, String> {
    match step {
        FixStep::EnableFeature { name, enable_all } => {
            dism::enable_feature(name, enable_all).map(|restart| {
                vec![if restart {
                    format!("{name} is on once the computer restarts")
                } else {
                    format!("{name} is on")
                }]
            })
        }
        FixStep::SetBootInteger { value, .. } if value == HYPERVISOR_LAUNCH_AUTO => {
            crate::host_virtualization::set_hypervisor_launch_auto()
        }
        FixStep::SetBootInteger { value, .. } => Err(format!(
            "hypervisorlaunchtype is only ever set to Auto, not {value}"
        )),
    }
}

/// Appends `lines` to [`LOG_FILE`], with the time. A log that cannot be written loses them; the
/// change has been made or not either way.
#[cfg(windows)]
fn write_log(lines: &[String]) {
    use std::io::Write;
    let path = log_file(&crate::paths::MachineRoot::installed());
    if let Some(folder) = path.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0);
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(mut file) => {
            for line in lines {
                let _ = writeln!(file, "[{seconds}] {line}");
            }
        }
        Err(why) => eprintln!("virtualization fix: {} not written: {why}", path.display()),
    }
}

/// Whether this process runs as an administrator: its token has BUILTIN\Administrators enabled,
/// which a token that UAC filtered has for deny only. SYSTEM, as setup runs the helper, has it.
#[cfg(windows)]
fn runs_as_administrator() -> bool {
    use windows_sys::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, WinBuiltinAdministratorsSid,
    };
    let mut sid = [0u8; 68];
    let mut size = sid.len() as u32;
    // SAFETY: the buffer holds `size` bytes, enough for any SID.
    if unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            std::ptr::null_mut(),
            sid.as_mut_ptr().cast(),
            &mut size,
        )
    } == 0
    {
        return false;
    }
    let mut member = 0;
    // SAFETY: no token means this thread's (or process's) own; a valid SID.
    let checked =
        unsafe { CheckTokenMembership(std::ptr::null_mut(), sid.as_mut_ptr().cast(), &mut member) };
    checked != 0 && member != 0
}

/// The DISM API, loaded from System32 when it is used.
#[cfg(windows)]
mod dism {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };

    /// The image path that names the running Windows (`DISM_ONLINE_IMAGE`).
    const ONLINE_IMAGE: &str = "DISM_{53BFAE52-B167-4E2F-A258-0A37B57FF845}";
    /// `DismLogErrorsWarnings`: DISM's own log (`%WINDIR%\Logs\DISM\dism.log`) gets errors and
    /// warnings.
    const LOG_ERRORS_WARNINGS: i32 = 1;
    /// `DismPackageNone`: the feature is not looked up in a named package.
    const PACKAGE_NONE: i32 = 0;
    /// What DISM answers when the change needs a restart (`ERROR_SUCCESS_REBOOT_REQUIRED`).
    const REBOOT_REQUIRED: i32 = 3010;

    type Initialize = unsafe extern "system" fn(i32, *const u16, *const u16) -> i32;
    type OpenSession =
        unsafe extern "system" fn(*const u16, *const u16, *const u16, *mut u32) -> i32;
    type EnableFeature = unsafe extern "system" fn(
        u32,
        *const u16,
        *const u16,
        i32,
        i32,
        *const *const u16,
        u32,
        i32,
        *mut c_void,
        *const c_void,
        *const c_void,
    ) -> i32;
    type CloseSession = unsafe extern "system" fn(u32) -> i32;
    type Shutdown = unsafe extern "system" fn() -> i32;
    /// What GetProcAddress gives, before it is turned into the export's own type.
    type Farproc = unsafe extern "system" fn() -> isize;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Turns on the optional feature `name` of the running Windows, with the features it needs
    /// when `enable_all`. Returns whether a restart is needed for it to take effect.
    pub(super) fn enable_feature(name: &str, enable_all: bool) -> Result<bool, String> {
        let library = wide("dismapi.dll");
        // SAFETY: a NUL-terminated name, looked up in System32 only.
        let module = unsafe {
            LoadLibraryExW(
                library.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(format!(
                "the DISM API is not available (dismapi.dll: {})",
                std::io::Error::last_os_error()
            ));
        }
        let find = |symbol: &[u8]| -> Result<Farproc, String> {
            // SAFETY: a loaded module and a NUL-terminated symbol name.
            unsafe { GetProcAddress(module, symbol.as_ptr()) }.ok_or_else(|| {
                format!(
                    "dismapi.dll has no {}",
                    String::from_utf8_lossy(&symbol[..symbol.len() - 1])
                )
            })
        };
        let result = (|| {
            // SAFETY: each pointer is the export of that name, whose signature is the one
            // dismapi.h declares and the type it is turned into.
            let (initialize, open, enable, close, shutdown) = unsafe {
                (
                    std::mem::transmute::<Farproc, Initialize>(find(b"DismInitialize\0")?),
                    std::mem::transmute::<Farproc, OpenSession>(find(b"DismOpenSession\0")?),
                    std::mem::transmute::<Farproc, EnableFeature>(find(b"DismEnableFeature\0")?),
                    std::mem::transmute::<Farproc, CloseSession>(find(b"DismCloseSession\0")?),
                    std::mem::transmute::<Farproc, Shutdown>(find(b"DismShutdown\0")?),
                )
            };
            // SAFETY: no log path or scratch folder, so DISM uses its own.
            let started =
                unsafe { initialize(LOG_ERRORS_WARNINGS, std::ptr::null(), std::ptr::null()) };
            if started < 0 {
                return Err(format!("DismInitialize failed (0x{:08x})", started as u32));
            }
            let image = wide(ONLINE_IMAGE);
            let mut session = 0u32;
            // SAFETY: the online image's NUL-terminated name and a session to write.
            let opened = unsafe {
                open(
                    image.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    &mut session,
                )
            };
            let answer = if opened < 0 {
                Err(format!(
                    "DismOpenSession on the running Windows failed (0x{:08x})",
                    opened as u32
                ))
            } else {
                let feature = wide(name);
                // SAFETY: an open session, a NUL-terminated feature name, no sources, no cancel
                // event and no progress callback.
                let enabled = unsafe {
                    enable(
                        session,
                        feature.as_ptr(),
                        std::ptr::null(),
                        PACKAGE_NONE,
                        0,
                        std::ptr::null(),
                        0,
                        i32::from(enable_all),
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        std::ptr::null(),
                    )
                };
                // SAFETY: the session opened above, closed once.
                unsafe { close(session) };
                if enabled < 0 {
                    Err(format!(
                        "DismEnableFeature {name} failed (0x{:08x}); DISM's own log, \
                         %WINDIR%\\Logs\\DISM\\dism.log, says more",
                        enabled as u32
                    ))
                } else {
                    Ok(enabled == REBOOT_REQUIRED)
                }
            };
            // SAFETY: matches the DismInitialize above, after the session is closed.
            unsafe { shutdown() };
            answer
        })();
        // SAFETY: loaded above, freed once, after every call into it.
        unsafe { FreeLibrary(module) };
        result
    }
}
