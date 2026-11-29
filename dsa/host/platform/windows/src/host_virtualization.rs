//! Reading what keeps this computer's hypervisor from running, when Android cannot start
//! because none runs: the processor's virtualization in the firmware, the Windows feature that
//! brings the hypervisor, and the boot configuration's `hypervisorlaunchtype`.
//!
//! The service only reads. The one write here, setting the running boot entry's
//! `hypervisorlaunchtype` to Auto ([`set_hypervisor_launch_auto`]), is for
//! `dsa virtualization fix`, which runs as an administrator once the user approved the change
//! ([`crate::virtualization_fix`]); the service never calls it.
//!
//! The BCD WMI provider asks whoever reads the boot configuration to hold the backup privilege
//! enabled, and whoever writes it the restore privilege as well, as Microsoft's own samples do
//! (`(Backup,Restore)` in their WMI monikers). Both are held by SYSTEM and by an elevated
//! administrator but are off until turned on, so each BCD call turns them on ([`READ_PRIVILEGES`],
//! [`WRITE_PRIVILEGES`]) on its own thread's token only: the thread impersonates the process,
//! the privileges are enabled on that copy, the WMI calls carry it (dynamic cloaking), and the
//! thread goes back to the process's token after. The process's own token never changes. A
//! privilege that cannot be turned on is logged, and the call is tried anyway.
//!
//! Each value is read the way that holds on every Windows DSA runs on:
//!
//! - The firmware's switch: `IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED)`. A running
//!   hypervisor hides the processor's virtualization from Windows, which then reads false
//!   whatever the firmware says, so it is read only while CPUID says no hypervisor runs.
//! - The feature: WMI's `Win32_OptionalFeature`, Windows' own view of its optional features,
//!   the same state DISM and "Turn Windows features on or off" show. The DISM API reads the
//!   same state, but holds a servicing session that can wait behind Windows Update and may be
//!   opened only once per process; `dism.exe` would be a process for one value. Virtual Machine
//!   Platform is what DSA asks for; Hyper-V's hypervisor brings the same hypervisor, so either
//!   one on means the feature is not the cause.
//! - The boot configuration: the BCD WMI provider (`BcdStore` in `root\WMI`), asked for the
//!   boot entry the running system started from (`{current}`). The BCD registry hive
//!   (`HKLM\BCD00000000`) holds the same entries, but its layout is not documented and it
//!   does not say which entry this boot used: a computer with a second entry that turns the
//!   hypervisor off (a common way to switch between Hyper-V and other hypervisors) would be
//!   read from the wrong one. The provider resolves `{current}` itself.
//!
//! WMI can take seconds, so each WMI reading runs on a thread of its own with its own COM
//! apartment and is given up after [`WMI_TIMEOUT`]; a value not read in time is unknown.

use dsa_host_core::host_virtualization::{HostVirtualization, HypervisorLaunch, Reading};

/// The optional features that bring the hypervisor, by their names in Windows.
pub const HYPERVISOR_FEATURES: [&str; 2] =
    ["VirtualMachinePlatform", "Microsoft-Hyper-V-Hypervisor"];

/// `Win32_OptionalFeature.InstallState`: the feature is on.
pub const FEATURE_ENABLED: u32 = 1;
/// `Win32_OptionalFeature.InstallState`: the feature is off.
pub const FEATURE_DISABLED: u32 = 2;
/// `Win32_OptionalFeature.InstallState`: the feature's files are not on the computer.
pub const FEATURE_ABSENT: u32 = 3;

/// The BCD element of a boot entry that says whether the hypervisor starts
/// (`BcdOSLoaderInteger_HypervisorLaunchType`): 0 is `Off`, 1 is `Auto`.
pub const HYPERVISOR_LAUNCH_TYPE_ELEMENT: u32 = 0x2500_00f0;

/// The BCD object that stands for the boot entry the running system started from
/// (`{current}`).
pub const CURRENT_BOOT_ENTRY: &str = "{fa926493-6f1c-4193-a414-58f0b2456d1e}";

/// How long a WMI reading may take before it is given up.
pub const WMI_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// The value of [`HYPERVISOR_LAUNCH_TYPE_ELEMENT`] that lets the hypervisor start with Windows
/// (`Auto`).
pub const HYPERVISOR_LAUNCH_AUTO: u64 = 1;

/// The privileges a BCD reading turns on, on its own thread's token.
pub const READ_PRIVILEGES: [&str; 1] = ["SeBackupPrivilege"];

/// The privileges a BCD write turns on, on its own thread's token.
pub const WRITE_PRIVILEGES: [&str; 2] = ["SeBackupPrivilege", "SeRestorePrivilege"];

/// What Windows answered for each value, before it is read as a [`HostVirtualization`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawReadings {
    /// Whether CPUID says a hypervisor runs; `None` where that cannot be read.
    pub hypervisor_present: Option<bool>,
    /// Whether the firmware turned the processor's virtualization on; `None` when not read,
    /// as while a hypervisor runs.
    pub firmware_enabled: Option<bool>,
    /// Each of [`HYPERVISOR_FEATURES`] Windows knows, with its install state; or why they could
    /// not be read.
    pub features: Result<Vec<(String, u32)>, String>,
    /// The running boot entry's `hypervisorlaunchtype`: its value, `None` when the entry does
    /// not set it; or why it could not be read.
    pub launch_type: Result<Option<u64>, String>,
}

/// The host's virtualization as `raw` shows it.
pub fn interpret(raw: &RawReadings) -> HostVirtualization {
    let firmware_virtualization = match (raw.hypervisor_present, raw.firmware_enabled) {
        // Only meaningful while no hypervisor runs (see the module's comment).
        (Some(false), Some(enabled)) => Reading::Known(enabled),
        _ => Reading::Unknown,
    };
    let vm_platform_feature = match &raw.features {
        Err(_) => Reading::Unknown,
        Ok(found) => {
            if found.iter().any(|(_, state)| *state == FEATURE_ENABLED) {
                Reading::Known(true)
            } else if found.iter().any(|(name, state)| {
                name.eq_ignore_ascii_case(HYPERVISOR_FEATURES[0])
                    && matches!(*state, FEATURE_DISABLED | FEATURE_ABSENT)
            }) {
                Reading::Known(false)
            } else {
                Reading::Unknown
            }
        }
    };
    let hypervisor_launch = match raw.launch_type {
        Ok(Some(0)) => Reading::Known(HypervisorLaunch::Off),
        Ok(Some(1)) => Reading::Known(HypervisorLaunch::Auto),
        Ok(_) => Reading::Known(HypervisorLaunch::Other),
        Err(_) => Reading::Unknown,
    };
    HostVirtualization {
        firmware_virtualization,
        vm_platform_feature,
        hypervisor_launch,
        hypervisor_running: raw.hypervisor_present == Some(true),
    }
}

/// The one log line that says what was read, how, and which causes the user is told.
pub fn log_line(raw: &RawReadings, reading: &HostVirtualization) -> String {
    let running = match raw.hypervisor_present {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown (CPUID is read only on x86-64)",
    };
    let firmware = match (raw.hypervisor_present, raw.firmware_enabled) {
        (Some(false), Some(true)) => "on".to_string(),
        (Some(false), Some(false)) => "off".to_string(),
        (Some(true), _) => "not read (it reads off while a hypervisor runs)".to_string(),
        _ => "not read".to_string(),
    };
    let state_name = |state: u32| match state {
        FEATURE_ENABLED => "enabled".to_string(),
        FEATURE_DISABLED => "disabled".to_string(),
        FEATURE_ABSENT => "absent".to_string(),
        4 => "unknown".to_string(),
        other => format!("state {other}"),
    };
    let features = match &raw.features {
        Ok(found) if found.is_empty() => "none of them known to Windows".to_string(),
        Ok(found) => found
            .iter()
            .map(|(name, state)| format!("{name} {}", state_name(*state)))
            .collect::<Vec<_>>()
            .join(", "),
        Err(why) => format!("not read: {why}"),
    };
    let launch = match &raw.launch_type {
        Ok(Some(0)) => "off (0)".to_string(),
        Ok(Some(1)) => "auto (1)".to_string(),
        Ok(Some(other)) => format!("other ({other})"),
        Ok(None) => "not set".to_string(),
        Err(why) => format!("not read: {why}"),
    };
    let found = reading.causes();
    let causes = if found.is_empty() {
        "no cause found, so the user is told all three".to_string()
    } else {
        format!(
            "the user is told only: {}",
            found
                .iter()
                .map(|cause| cause.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "virtualization: hypervisor running (CPUID): {running}; firmware virtualization \
         (PF_VIRT_FIRMWARE_ENABLED): {firmware}; hypervisor features (Win32_OptionalFeature): \
         {features}; hypervisor launch type of the running boot entry (BCD {{current}}): \
         {launch}; {causes}; {}",
        reading.tag()
    )
}

/// Reads the host's virtualization now, and logs the one line that says what was read. It
/// takes at most about [`WMI_TIMEOUT`].
#[cfg(windows)]
pub fn read() -> HostVirtualization {
    let raw = read_raw();
    let reading = interpret(&raw);
    eprintln!("{}", log_line(&raw, &reading));
    reading
}

/// The reading the service took at its start, once it has finished.
#[cfg(windows)]
static AT_START: std::sync::OnceLock<HostVirtualization> = std::sync::OnceLock::new();

/// Reads the host's virtualization on a thread of its own, for [`reading_at_start`]: the
/// service does not wait for WMI while it starts.
#[cfg(windows)]
pub fn read_in_background() {
    if let Err(why) = std::thread::Builder::new()
        .name("dsa-virtualization".into())
        .spawn(|| {
            let _ = AT_START.set(read());
        })
    {
        eprintln!("virtualization: cannot read what keeps the hypervisor off: {why}");
    }
}

/// The reading [`read_in_background`] took, once it has finished.
#[cfg(windows)]
pub fn reading_at_start() -> Option<HostVirtualization> {
    AT_START.get().copied()
}

/// What Windows answers now for each value.
#[cfg(windows)]
pub fn read_raw() -> RawReadings {
    use windows_sys::Win32::System::Threading::{
        IsProcessorFeaturePresent, PF_VIRT_FIRMWARE_ENABLED,
    };
    let hypervisor_present = crate::service::hypervisor_present();
    // Not while a hypervisor runs: it then reads false whatever the firmware says.
    let firmware_enabled = (hypervisor_present == Some(false)).then(|| {
        // SAFETY: takes a constant and reads nothing of ours.
        unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) != 0 }
    });
    let deadline = std::time::Instant::now() + WMI_TIMEOUT;
    let features = on_own_thread("dsa-vm-features", wmi::hypervisor_features);
    let launch_type = on_own_thread("dsa-boot-config", wmi::hypervisor_launch_type);
    RawReadings {
        hypervisor_present,
        firmware_enabled,
        features: features(deadline),
        launch_type: launch_type(deadline),
    }
}

/// Sets the running boot entry's `hypervisorlaunchtype` to Auto through the BCD WMI provider
/// (`BcdObject.SetIntegerElement` on `{current}`), as an administrator. Returns the notes for
/// the log (a privilege that could not be turned on), or why it failed. It takes at most about
/// [`WMI_TIMEOUT`].
#[cfg(windows)]
pub fn set_hypervisor_launch_auto() -> Result<Vec<String>, String> {
    let answer = on_own_thread("dsa-boot-config-write", wmi::set_hypervisor_launch_auto);
    answer(std::time::Instant::now() + WMI_TIMEOUT)
}

/// Runs `read` on a thread named `name`, in a COM apartment of its own. Returns what waits for
/// its answer until a deadline; a thread that has not answered by then is left to finish on its
/// own, and its value is not known.
#[cfg(windows)]
fn on_own_thread<T: Send + 'static>(
    name: &str,
    read: fn() -> Result<T, String>,
) -> impl FnOnce(std::time::Instant) -> Result<T, String> {
    let (send, answer) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = send.send(wmi::in_apartment(read));
        });
    move |deadline: std::time::Instant| {
        if let Err(why) = spawned {
            return Err(format!("no thread to ask WMI on: {why}"));
        }
        answer
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .unwrap_or_else(|_| {
                Err(format!(
                    "WMI did not answer within {} s",
                    WMI_TIMEOUT.as_secs()
                ))
            })
    }
}

/// The WMI calls. Every COM object lives and dies on the thread that made its apartment.
#[cfg(windows)]
mod wmi {
    use super::privileges::OnThisThread;
    use super::{
        CURRENT_BOOT_ENTRY, HYPERVISOR_FEATURES, HYPERVISOR_LAUNCH_AUTO,
        HYPERVISOR_LAUNCH_TYPE_ELEMENT, READ_PRIVILEGES, WRITE_PRIVILEGES,
    };
    use std::mem::ManuallyDrop;
    use windows::core::{Interface, BSTR, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED, EOAC_DYNAMIC_CLOAKING, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
        RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::Variant::{
        VariantClear, VARIANT, VT_BOOL, VT_BSTR, VT_I4, VT_I8, VT_UI4, VT_UI8, VT_UNKNOWN,
    };
    use windows::Win32::System::Wmi::{
        IWbemClassObject, IWbemContext, IWbemLocator, IWbemServices, WbemLocator,
        WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_FLAG_RETURN_WBEM_COMPLETE,
        WBEM_GENERIC_FLAG_TYPE,
    };

    /// NTLM, Windows' own authentication for a call on this computer (`RPC_C_AUTHN_WINNT`).
    const AUTHN_WINNT: u32 = 10;
    /// No authorization service (`RPC_C_AUTHZ_NONE`).
    const AUTHZ_NONE: u32 = 0;
    /// How long WMI may take for each row of a query, in milliseconds.
    const ROW_TIMEOUT_MS: i32 = 15_000;

    /// Runs `read` with COM started on this thread for it, and stopped after.
    pub(super) fn in_apartment<T>(read: fn() -> Result<T, String>) -> Result<T, String> {
        // SAFETY: COM for this thread only; it is stopped below once `read` has dropped every
        // object it made.
        let started = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if started.is_err() {
            return Err(format!("COM did not start on this thread: {started}"));
        }
        let read = read();
        // SAFETY: matches the start above, after every object of this thread is gone.
        unsafe { CoUninitialize() };
        read
    }

    /// A VARIANT this module owns, cleared when it goes.
    struct Value(VARIANT);

    impl Drop for Value {
        fn drop(&mut self) {
            // SAFETY: a VARIANT WMI filled or this module made, cleared once.
            unsafe {
                let _ = VariantClear(&mut self.0);
            }
        }
    }

    impl Value {
        fn text(text: &str) -> Value {
            let mut value = VARIANT::default();
            // SAFETY: writing the tag and the matching member of a fresh VARIANT.
            unsafe {
                let inner = &mut *value.Anonymous.Anonymous;
                inner.vt = VT_BSTR;
                inner.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(text));
            }
            Value(value)
        }

        fn int(number: i32) -> Value {
            let mut value = VARIANT::default();
            // SAFETY: as above.
            unsafe {
                let inner = &mut *value.Anonymous.Anonymous;
                inner.vt = VT_I4;
                inner.Anonymous.lVal = number;
            }
            Value(value)
        }

        fn as_text(&self) -> Option<String> {
            // SAFETY: the member read is the one the tag names.
            unsafe {
                let inner = &self.0.Anonymous.Anonymous;
                (inner.vt == VT_BSTR).then(|| inner.Anonymous.bstrVal.to_string())
            }
        }

        /// An unsigned number, as WMI hands one: 32 bits as VT_I4, 64 bits as text.
        fn as_number(&self) -> Option<u64> {
            // SAFETY: as above.
            unsafe {
                let inner = &self.0.Anonymous.Anonymous;
                match inner.vt {
                    VT_I4 => u64::try_from(inner.Anonymous.lVal).ok(),
                    VT_UI4 => Some(u64::from(inner.Anonymous.ulVal)),
                    VT_I8 => u64::try_from(inner.Anonymous.llVal).ok(),
                    VT_UI8 => Some(inner.Anonymous.ullVal),
                    VT_BSTR => inner.Anonymous.bstrVal.to_string().trim().parse().ok(),
                    _ => None,
                }
            }
        }

        fn as_bool(&self) -> Option<bool> {
            // SAFETY: as above.
            unsafe {
                let inner = &self.0.Anonymous.Anonymous;
                (inner.vt == VT_BOOL).then(|| inner.Anonymous.boolVal.0 != 0)
            }
        }

        fn as_object(&self) -> Option<IWbemClassObject> {
            // SAFETY: as above; the object is cloned out, and this VARIANT keeps its own.
            unsafe {
                let inner = &self.0.Anonymous.Anonymous;
                if inner.vt != VT_UNKNOWN {
                    return None;
                }
                let unknown: &Option<windows::core::IUnknown> = &inner.Anonymous.punkVal;
                unknown
                    .as_ref()
                    .and_then(|unknown| unknown.cast::<IWbemClassObject>().ok())
            }
        }
    }

    /// `text` as a NUL-terminated wide string.
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// The property `name` of `object`.
    fn property(object: &IWbemClassObject, name: &str) -> Result<Value, String> {
        let name_wide = wide(name);
        let mut value = Value(VARIANT::default());
        // SAFETY: the name is NUL-terminated and outlives the call; the VARIANT is ours.
        unsafe { object.Get(PCWSTR(name_wide.as_ptr()), 0, &mut value.0, None, None) }
            .map_err(|e| format!("reading {name}: {e}"))?;
        Ok(value)
    }

    /// The WMI namespace `namespace` of this computer, called with impersonation, which WMI asks
    /// for: as this process, or with `cloaking` as the calling thread's token at each call,
    /// which carries the privileges [`OnThisThread`] turned on.
    fn connect(namespace: &str, cloaking: bool) -> Result<IWbemServices, String> {
        // SAFETY: plain COM calls on this thread's apartment.
        unsafe {
            let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WMI is not available: {e}"))?;
            let services = locator
                .ConnectServer(
                    &BSTR::from(namespace),
                    &BSTR::new(),
                    &BSTR::new(),
                    &BSTR::new(),
                    0,
                    &BSTR::new(),
                    None::<&IWbemContext>,
                )
                .map_err(|e| format!("connecting to WMI's {namespace}: {e}"))?;
            CoSetProxyBlanket(
                &services,
                AUTHN_WINNT,
                AUTHZ_NONE,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                if cloaking {
                    EOAC_DYNAMIC_CLOAKING
                } else {
                    EOAC_NONE
                },
            )
            .map_err(|e| format!("setting WMI's {namespace} security: {e}"))?;
            Ok(services)
        }
    }

    /// Each of the features that bring the hypervisor that Windows knows, with its install
    /// state.
    pub(super) fn hypervisor_features() -> Result<Vec<(String, u32)>, String> {
        let services = connect(r"root\cimv2", false)?;
        let names = HYPERVISOR_FEATURES
            .iter()
            .map(|name| format!("Name = '{name}'"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let query = format!("SELECT Name, InstallState FROM Win32_OptionalFeature WHERE {names}");
        // SAFETY: plain COM calls on this thread's apartment.
        let rows = unsafe {
            services.ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(query.as_str()),
                WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0),
                None::<&IWbemContext>,
            )
        }
        .map_err(|e| format!("asking for the optional features: {e}"))?;
        let mut found = Vec::new();
        loop {
            let mut row = [None];
            let mut returned = 0u32;
            // SAFETY: one slot, and the count of those filled.
            unsafe { rows.Next(ROW_TIMEOUT_MS, &mut row, &mut returned) }
                .ok()
                .map_err(|e| format!("reading the optional features: {e}"))?;
            let Some(row) = row[0].take().filter(|_| returned > 0) else {
                break;
            };
            let name = property(&row, "Name")?
                .as_text()
                .ok_or("an optional feature without a name")?;
            let state = property(&row, "InstallState")?
                .as_number()
                .and_then(|state| u32::try_from(state).ok())
                .ok_or_else(|| format!("{name} has no install state"))?;
            found.push((name, state));
        }
        Ok(found)
    }

    /// The running boot entry's `hypervisorlaunchtype`: `None` when the entry does not set it.
    pub(super) fn hypervisor_launch_type() -> Result<Option<u64>, String> {
        // Dropped last, after every COM object of the reading.
        let privileges = OnThisThread::enable(&READ_PRIVILEGES);
        for problem in privileges.problems() {
            eprintln!("virtualization: reading the boot configuration without {problem}");
        }
        let services = connect(r"root\WMI", true)?;
        let entry_path = current_entry(&services)?;
        let element = call(
            &services,
            "BcdObject",
            &entry_path,
            "GetElement",
            &[("Type", Value::int(HYPERVISOR_LAUNCH_TYPE_ELEMENT as i32))],
        )?;
        // The provider answers false for an element the entry does not have.
        if property(&element, "ReturnValue")?.as_bool() != Some(true) {
            return Ok(None);
        }
        let element = object(&element, "Element")?;
        property(&element, "Integer")?
            .as_number()
            .map(Some)
            .ok_or_else(|| "hypervisorlaunchtype is not a number".to_string())
    }

    /// Sets the running boot entry's `hypervisorlaunchtype` to Auto. Returns the notes for the
    /// log, or why it failed.
    pub(super) fn set_hypervisor_launch_auto() -> Result<Vec<String>, String> {
        // Dropped last, after every COM object of the change.
        let privileges = OnThisThread::enable(&WRITE_PRIVILEGES);
        let notes: Vec<String> = privileges
            .problems()
            .iter()
            .map(|problem| format!("changing the boot configuration without {problem}"))
            .collect();
        let services = connect(r"root\WMI", true)?;
        let entry_path = current_entry(&services)?;
        // WMI takes a 64-bit integer as its decimal text.
        let set = call(
            &services,
            "BcdObject",
            &entry_path,
            "SetIntegerElement",
            &[
                ("Type", Value::int(HYPERVISOR_LAUNCH_TYPE_ELEMENT as i32)),
                ("Integer", Value::text(&HYPERVISOR_LAUNCH_AUTO.to_string())),
            ],
        )
        .map_err(|why| with_notes(why, &notes))?;
        succeeded(&set, "setting hypervisorlaunchtype to Auto")
            .map_err(|why| with_notes(why, &notes))?;
        Ok(notes)
    }

    /// `why`, with the notes that may explain it.
    fn with_notes(why: String, notes: &[String]) -> String {
        if notes.is_empty() {
            why
        } else {
            format!("{why} ({})", notes.join("; "))
        }
    }

    /// The WMI path of the boot entry the running system started from, in the system store.
    fn current_entry(services: &IWbemServices) -> Result<String, String> {
        // The system store, which the running Windows started from.
        let opened = call(
            services,
            "BcdStore",
            "BcdStore",
            "OpenStore",
            &[("File", Value::text(""))],
        )?;
        succeeded(&opened, "opening the boot configuration")?;
        let store = object(&opened, "Store")?;
        let store_path = text(&store, "__RELPATH")?;
        let opened = call(
            services,
            "BcdStore",
            &store_path,
            "OpenObject",
            &[("Id", Value::text(CURRENT_BOOT_ENTRY))],
        )?;
        succeeded(&opened, "opening the boot entry this system started from")?;
        let entry = object(&opened, "Object")?;
        text(&entry, "__RELPATH")
    }

    /// Calls `method` of the WMI class `class` on the object at `path`, with `arguments`.
    /// Returns its output parameters.
    fn call(
        services: &IWbemServices,
        class: &str,
        path: &str,
        method: &str,
        arguments: &[(&str, Value)],
    ) -> Result<IWbemClassObject, String> {
        let failed = |e: windows::core::Error| format!("{class}.{method}: {e}");
        let method_wide = wide(method);
        // SAFETY: plain COM calls on this thread's apartment; every string outlives its call.
        unsafe {
            let mut definition: Option<IWbemClassObject> = None;
            services
                .GetObject(
                    &BSTR::from(class),
                    WBEM_FLAG_RETURN_WBEM_COMPLETE,
                    None::<&IWbemContext>,
                    Some(&mut definition as *mut _),
                    None,
                )
                .map_err(failed)?;
            let definition = definition.ok_or_else(|| format!("WMI has no {class}"))?;
            let mut signature: Option<IWbemClassObject> = None;
            definition
                .GetMethod(
                    PCWSTR(method_wide.as_ptr()),
                    0,
                    &mut signature,
                    std::ptr::null_mut(),
                )
                .map_err(failed)?;
            let input = match signature {
                Some(signature) => {
                    let input = signature.SpawnInstance(0).map_err(failed)?;
                    for (name, value) in arguments {
                        let name_wide = wide(name);
                        input
                            .Put(PCWSTR(name_wide.as_ptr()), 0, &value.0, 0)
                            .map_err(failed)?;
                    }
                    Some(input)
                }
                None => None,
            };
            let mut output: Option<IWbemClassObject> = None;
            services
                .ExecMethod(
                    &BSTR::from(path),
                    &BSTR::from(method),
                    WBEM_FLAG_RETURN_WBEM_COMPLETE,
                    None::<&IWbemContext>,
                    input.as_ref(),
                    Some(&mut output as *mut _),
                    None,
                )
                .map_err(failed)?;
            output.ok_or_else(|| format!("{class}.{method} gave no answer"))
        }
    }

    /// Whether the method whose output is `output` says it succeeded.
    fn succeeded(output: &IWbemClassObject, what: &str) -> Result<(), String> {
        match property(output, "ReturnValue")?.as_bool() {
            Some(true) => Ok(()),
            _ => Err(format!("{what} was refused")),
        }
    }

    /// The object in the property `name` of `object`.
    fn object(object: &IWbemClassObject, name: &str) -> Result<IWbemClassObject, String> {
        property(object, name)?
            .as_object()
            .ok_or_else(|| format!("{name} is not an object"))
    }

    /// The text in the property `name` of `object`.
    fn text(object: &IWbemClassObject, name: &str) -> Result<String, String> {
        property(object, name)?
            .as_text()
            .ok_or_else(|| format!("{name} is not text"))
    }
}

/// Privileges turned on for one thread's calls only.
#[cfg(windows)]
mod privileges {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID,
    };
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, ImpersonateSelf, LookupPrivilegeValueW, RevertToSelf,
        SecurityImpersonation, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

    /// The calling thread impersonating its own process, with privileges turned on in that
    /// thread's token only. The thread goes back to the process's token when it is dropped, so
    /// it must be dropped on the thread that made it.
    pub(super) struct OnThisThread {
        impersonating: bool,
        problems: Vec<String>,
    }

    impl OnThisThread {
        /// Turns on each of `names` (such as `SeBackupPrivilege`) for the calling thread. What
        /// could not be turned on is in [`OnThisThread::problems`]; the caller goes on anyway.
        pub(super) fn enable(names: &[&str]) -> OnThisThread {
            let mut problems = Vec::new();
            // SAFETY: gives this thread a copy of the process's token; drop takes it away.
            if unsafe { ImpersonateSelf(SecurityImpersonation) } == 0 {
                problems.push(format!(
                    "{} (this thread could not take a token of its own: {})",
                    names.join(" and "),
                    std::io::Error::last_os_error()
                ));
                return OnThisThread {
                    impersonating: false,
                    problems,
                };
            }
            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: the thread's own token, opened as the process; closed below.
            if unsafe {
                OpenThreadToken(
                    GetCurrentThread(),
                    TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                    1,
                    &mut token,
                )
            } == 0
            {
                problems.push(format!(
                    "{} (the thread's token did not open: {})",
                    names.join(" and "),
                    std::io::Error::last_os_error()
                ));
            } else {
                for name in names {
                    if let Err(why) = enable_one(token, name) {
                        problems.push(why);
                    }
                }
                // SAFETY: opened above, closed once.
                unsafe { CloseHandle(token) };
            }
            OnThisThread {
                impersonating: true,
                problems,
            }
        }

        /// The privileges that could not be turned on, each with why.
        pub(super) fn problems(&self) -> &[String] {
            &self.problems
        }
    }

    impl Drop for OnThisThread {
        fn drop(&mut self) {
            if self.impersonating {
                // SAFETY: ends the impersonation this thread started in `enable`.
                unsafe { RevertToSelf() };
            }
        }
    }

    /// Turns on the privilege `name` in `token`.
    fn enable_one(token: HANDLE, name: &str) -> Result<(), String> {
        let name_w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut luid = LUID {
            LowPart: 0,
            HighPart: 0,
        };
        // SAFETY: a NUL-terminated name and a LUID to write.
        if unsafe { LookupPrivilegeValueW(std::ptr::null(), name_w.as_ptr(), &mut luid) } == 0 {
            return Err(format!("{name} ({})", std::io::Error::last_os_error()));
        }
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: an open token and one privilege; the error is read right after.
        let adjusted = unsafe {
            AdjustTokenPrivileges(
                token,
                0,
                &privileges,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        let error = unsafe { GetLastError() };
        if adjusted == 0 {
            return Err(format!(
                "{name} ({})",
                std::io::Error::from_raw_os_error(error as i32)
            ));
        }
        if error == ERROR_NOT_ALL_ASSIGNED {
            return Err(format!("{name} (this account does not hold it)"));
        }
        Ok(())
    }
}
