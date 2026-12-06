//! The COM security of the service's process: who may call into it.
//!
//! The service hosts the Android VM's graphics memory device (`crate::graphics_device`). The VM's
//! worker process (`vmwp.exe`, running as the VM's own virtual account `NT VIRTUAL
//! MACHINE\<VM id>`) reaches that device over COM: it calls back into the process that called
//! `HdvInitializeDeviceHost`. COM checks every such call against the process's security, which a
//! process sets once, with `CoInitializeSecurity`, before COM marshals anything. A process that
//! never sets it gets the machine's defaults the first time COM marshals an interface, and those
//! admit no VM worker: the device host is then refused with `E_ACCESSDENIED` (0x80070005).
//!
//! `vmdevicehost.dll` sets the process's security itself when it starts a device host
//! (`HdvInitializeDeviceHost` asks for it, as `HdvInitializeDeviceHostEx` does with
//! `HdvDeviceHostFlagInitializeComSecurity`), but only if nothing set it before: when
//! `CoInitializeSecurity` returns `RPC_E_TOO_LATE` the DLL goes on without it. The service uses
//! COM long before its first VM starts (WinRT for the battery, WMI, shell links), so by then the
//! defaults are fixed and the worker is refused. So the service sets the same security itself, as
//! the first thing it does, before any thread uses COM ([`admit_vm_workers`]).
//!
//! The security is the one `vmdevicehost.dll` sets: calls are accepted from the process's own
//! user, every VM worker process (`S-1-5-83-0`, NT VIRTUAL MACHINE\Virtual Machines) and the
//! capability the DLL names for them; at packet integrity, with identify-level impersonation,
//! secure references and no activate-as-activator. Nothing else calls into the service over COM.

/// The capability `vmdevicehost.dll` admits beside the VM worker processes' group: the SID it
/// converts from a string when it sets the device host's COM security.
pub const VM_WORKER_CAPABILITY_SID: &str =
    "S-1-15-3-1024-2268835264-3721307629-241982045-173645152-1490879176-104643441-2915960892-1612460704";

/// NT VIRTUAL MACHINE\Virtual Machines: every VM worker process holds it.
pub const VIRTUAL_MACHINES_SID: &str = "S-1-5-83-0";

/// `COM_RIGHTS_EXECUTE | COM_RIGHTS_EXECUTE_LOCAL`: calls from this computer.
const COM_RIGHTS_LOCAL_CALLS: u32 = 0x3;

/// The security descriptor (SDDL) the service's process admits COM calls with, for a process
/// that runs as `process_user` (an `S-1-...` SID): owned by that user, and letting that user,
/// SYSTEM, every VM worker process and the capability `vmdevicehost.dll` names call in from this
/// computer.
pub fn device_host_sddl(process_user: &str) -> String {
    let mut sddl = format!("O:{process_user}G:{process_user}D:");
    let mut admitted = vec![
        process_user,
        "SY",
        VIRTUAL_MACHINES_SID,
        VM_WORKER_CAPABILITY_SID,
    ];
    // SYSTEM once, when the process runs as SYSTEM.
    if process_user == "S-1-5-18" {
        admitted.remove(1);
    }
    for sid in admitted {
        sddl.push_str(&format!("(A;;{COM_RIGHTS_LOCAL_CALLS:#x};;;{sid})"));
    }
    sddl
}

#[cfg(windows)]
pub use system::admit_vm_workers;

#[cfg(windows)]
mod system {
    use windows_sys::core::HRESULT;
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL, RPC_E_TOO_LATE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{MakeAbsoluteSD, ACL, PSECURITY_DESCRIPTOR};
    use windows_sys::Win32::System::Com::{
        CoIncrementMTAUsage, CoInitializeEx, CoInitializeSecurity, CoUninitialize,
        COINIT_MULTITHREADED, CO_MTA_USAGE_COOKIE, EOAC_DISABLE_AAA, EOAC_SECURE_REFS,
        RPC_C_AUTHN_LEVEL_PKT_INTEGRITY, RPC_C_IMP_LEVEL_IDENTIFY,
    };

    /// Sets this process's COM security so the VM worker processes may call the device hosts
    /// it starts (see the module's notes). Called once, first thing, before any thread of the
    /// process uses COM. Keeps the process's multithreaded apartment for as long as the process
    /// runs, so the setting holds after the calling thread leaves COM. An error says why it
    /// could not; the VM then starts without the graphics memory device if the worker is
    /// refused, and the log says so.
    pub fn admit_vm_workers() -> Result<(), String> {
        let user = crate::account::current_user_sid()?;
        let sddl = super::device_host_sddl(&user);
        let descriptor = AbsoluteDescriptor::from_sddl(&sddl)?;
        // SAFETY: this thread enters the multithreaded apartment; balanced below.
        let entered = unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) };
        if entered < 0 {
            return Err(format!(
                "COM could not be started on this thread ({:#010x})",
                entered as u32
            ));
        }
        // The process's apartment stays while the process runs: the security is the
        // process's for as long as COM is, and the service uses COM until it ends.
        let mut cookie: CO_MTA_USAGE_COOKIE = std::ptr::null_mut();
        // SAFETY: an out pointer; the cookie is never released.
        unsafe { CoIncrementMTAUsage(&mut cookie) };
        // SAFETY: an absolute security descriptor that lives across the call; the rest are the
        // documented defaults (no authentication list, no reserved values).
        let set: HRESULT = unsafe {
            CoInitializeSecurity(
                descriptor.as_ptr(),
                -1,
                std::ptr::null(),
                std::ptr::null(),
                RPC_C_AUTHN_LEVEL_PKT_INTEGRITY,
                RPC_C_IMP_LEVEL_IDENTIFY,
                std::ptr::null(),
                (EOAC_SECURE_REFS | EOAC_DISABLE_AAA) as u32,
                std::ptr::null(),
            )
        };
        // SAFETY: balances the CoInitializeEx above; the apartment stays through the cookie.
        unsafe { CoUninitialize() };
        match set {
            0 => Ok(()),
            RPC_E_TOO_LATE => Err(
                "something in this process used COM before its security was set, so the \
                 machine's defaults hold and the VM worker may not call the device host"
                    .into(),
            ),
            code => Err(format!(
                "COM would not take the process's security ({:#010x})",
                code as u32
            )),
        }
    }

    /// An absolute security descriptor, as `CoInitializeSecurity` takes it, and the buffers its
    /// parts live in.
    struct AbsoluteDescriptor {
        descriptor: Vec<u64>,
        _dacl: Vec<u64>,
        _sacl: Vec<u64>,
        _owner: Vec<u64>,
        _group: Vec<u64>,
    }

    impl AbsoluteDescriptor {
        fn from_sddl(sddl: &str) -> Result<AbsoluteDescriptor, String> {
            let sddl_w: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
            let mut relative: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            // SAFETY: a NUL-terminated SDDL string; the descriptor is freed below.
            if unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl_w.as_ptr(),
                    SDDL_REVISION_1,
                    &mut relative,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(format!(
                    "the COM security {sddl} could not be read: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let made = Self::absolute(relative);
            // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW; the
            // absolute copy holds its own parts.
            unsafe { LocalFree(relative as HLOCAL) };
            made
        }

        fn absolute(relative: PSECURITY_DESCRIPTOR) -> Result<AbsoluteDescriptor, String> {
            let (mut size, mut dacl, mut sacl, mut owner, mut group) = (0u32, 0u32, 0, 0, 0);
            // SAFETY: a size query of a valid self-relative descriptor.
            unsafe {
                MakeAbsoluteSD(
                    relative,
                    std::ptr::null_mut(),
                    &mut size,
                    std::ptr::null_mut(),
                    &mut dacl,
                    std::ptr::null_mut(),
                    &mut sacl,
                    std::ptr::null_mut(),
                    &mut owner,
                    std::ptr::null_mut(),
                    &mut group,
                )
            };
            let buffer = |bytes: u32| vec![0u64; (bytes as usize).div_ceil(8).max(1)];
            let mut made = AbsoluteDescriptor {
                descriptor: buffer(size),
                _dacl: buffer(dacl),
                _sacl: buffer(sacl),
                _owner: buffer(owner),
                _group: buffer(group),
            };
            // SAFETY: buffers of the sizes asked for, aligned for the structures they hold.
            let ok = unsafe {
                MakeAbsoluteSD(
                    relative,
                    made.descriptor.as_mut_ptr().cast(),
                    &mut size,
                    made._dacl.as_mut_ptr().cast::<ACL>(),
                    &mut dacl,
                    made._sacl.as_mut_ptr().cast::<ACL>(),
                    &mut sacl,
                    made._owner.as_mut_ptr().cast(),
                    &mut owner,
                    made._group.as_mut_ptr().cast(),
                    &mut group,
                )
            };
            if ok == 0 {
                return Err(format!(
                    "the COM security could not be made absolute: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(made)
        }

        fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
            self.descriptor.as_ptr() as PSECURITY_DESCRIPTOR
        }
    }
}
