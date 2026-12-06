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
//!
//! # Integrity
//!
//! The DLL is written for a host that runs as an administrator's elevated program, at high
//! integrity. The service runs as SYSTEM, at system integrity, which is above the VM worker's.
//! Two checks then refuse the worker however the access lists read:
//!
//! - registering the device host, the worker opens the host's process for
//!   `PROCESS_DUP_HANDLE | PROCESS_VM_WRITE | PROCESS_VM_OPERATION` (`vmwp.exe`, before
//!   `VidSetPeerProcess`). The DLL first adds the VM's account to the process's access list with
//!   those rights, but a process is labelled with its token's integrity and no process may open
//!   one labelled above it for writing;
//! - COM checks a caller's integrity against the label of the security it was given, and a
//!   security with no label stands for the server's own integrity, so a call from below is
//!   refused too.
//!
//! So the service lowers both labels to low ([`PROCESS_LABEL_SDDL`] and the `S:` part of
//! [`device_host_sddl`]). That lifts only the integrity check: who may open the process or call
//! in is still what the access lists name (SYSTEM, the service's own user, the VM workers and
//! their capability), and no one else's integrity matters to them.

use crate::guid::Guid;

/// The capability `vmdevicehost.dll` admits beside the VM worker processes' group: the SID it
/// converts from a string when it sets the device host's COM security.
pub const VM_WORKER_CAPABILITY_SID: &str =
    "S-1-15-3-1024-2268835264-3721307629-241982045-173645152-1490879176-104643441-2915960892-1612460704";

/// NT VIRTUAL MACHINE\Virtual Machines: every VM worker process holds it.
pub const VIRTUAL_MACHINES_SID: &str = "S-1-5-83-0";

/// `COM_RIGHTS_EXECUTE | COM_RIGHTS_EXECUTE_LOCAL`: calls from this computer.
const COM_RIGHTS_LOCAL_CALLS: u32 = 0x3;

/// The label of the service's COM security: callers at low integrity and above may call
/// (no-execute-up from below low), as far as the access list admits them.
pub const COM_LABEL_SDDL: &str = "S:(ML;;NX;;;LW)";

/// The label the service gives its own process: a process at low integrity and above may open
/// it, as far as the process's access list admits it (no-write-up and no-read-up from below
/// low).
pub const PROCESS_LABEL_SDDL: &str = "S:(ML;;NWNR;;;LW)";

/// The access a VM's worker process asks for when it opens the process that hosts the VM's
/// devices: `PROCESS_DUP_HANDLE | PROCESS_VM_WRITE | PROCESS_VM_OPERATION`.
pub const WORKER_OPENS_HOST_WITH: u32 = 0x68;

/// The security descriptor (SDDL) the service's process admits COM calls with, for a process
/// that runs as `process_user` (an `S-1-...` SID): owned by that user, letting that user,
/// SYSTEM, every VM worker process and the capability `vmdevicehost.dll` names call in from this
/// computer, at whatever integrity they run ([`COM_LABEL_SDDL`]).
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
    sddl.push_str(COM_LABEL_SDDL);
    sddl
}

/// The account a VM's worker process runs as, `NT VIRTUAL MACHINE\<VM id>`: `S-1-5-83-1`
/// followed by the VM's ID read as four little-endian 32-bit values, as `vmdevicehost.dll`
/// builds it when it adds the worker to the host process's access list.
pub fn vm_account_sid(vm: &Guid) -> String {
    let d4 = vm.data4;
    format!(
        "S-1-5-83-1-{}-{}-{}-{}",
        vm.data1,
        u32::from(vm.data2) | (u32::from(vm.data3) << 16),
        u32::from_le_bytes([d4[0], d4[1], d4[2], d4[3]]),
        u32::from_le_bytes([d4[4], d4[5], d4[6], d4[7]]),
    )
}

/// The name of an integrity level, from its RID.
pub fn integrity_name(rid: u32) -> String {
    match rid {
        0x0000 => "untrusted".into(),
        0x1000 => "low".into(),
        0x2000 => "medium".into(),
        0x2100 => "medium plus".into(),
        0x3000 => "high".into(),
        0x4000 => "system".into(),
        0x5000 => "protected process".into(),
        other => format!("{other:#x}"),
    }
}

#[cfg(windows)]
pub use system::{admit_vm_workers, worker_access};

#[cfg(windows)]
mod system {
    use windows_sys::core::{BOOL, HRESULT};
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, RPC_E_TOO_LATE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetAce, GetSecurityDescriptorSacl, GetSidSubAuthority, GetSidSubAuthorityCount,
        GetTokenInformation, MakeAbsoluteSD, TokenIntegrityLevel, TokenIsAppContainer, TokenUser,
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SYSTEM_MANDATORY_LABEL_ACE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows_sys::Win32::System::Com::{
        CoIncrementMTAUsage, CoInitializeEx, CoInitializeSecurity, CoUninitialize,
        COINIT_MULTITHREADED, CO_MTA_USAGE_COOKIE, EOAC_DISABLE_AAA, EOAC_SECURE_REFS,
        RPC_C_AUTHN_LEVEL_PKT_INTEGRITY, RPC_C_IMP_LEVEL_IDENTIFY,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use crate::guid::Guid;

    /// `ACCESS_ALLOWED_ACE_TYPE` and `SYSTEM_MANDATORY_LABEL_ACE_TYPE`.
    const ACCESS_ALLOWED: u8 = 0;
    const MANDATORY_LABEL: u8 = 0x11;

    /// Lets the VM worker processes reach the device hosts this process starts (see the module's
    /// notes): labels the process low ([`super::PROCESS_LABEL_SDDL`]) and sets its COM security
    /// ([`super::device_host_sddl`]). Called once, first thing, before any thread of the process
    /// uses COM. Keeps the process's multithreaded apartment for as long as the process runs, so
    /// the setting holds after the calling thread leaves COM. Says what it set, or why it could
    /// not; the VM then starts without the graphics memory device if the worker is refused, and
    /// the log says so.
    pub fn admit_vm_workers() -> Result<String, String> {
        let user = crate::account::current_user_sid()?;
        let labelled = label_this_process();
        let secured = set_com_security(&user);
        match (labelled, secured) {
            (Ok(()), Ok(())) => Ok(format!(
                "this process (as {user}, at {} integrity) admits the VM worker processes: COM \
                 calls from them are accepted at low integrity and above, and they may open it \
                 at low integrity and above as far as its access list lets them",
                own_integrity().map_or_else(|| "unknown".into(), super::integrity_name)
            )),
            (Err(label), Ok(())) => Err(format!(
                "COM accepts the VM worker processes, but this process could not be labelled \
                 low ({label}), so a worker below its integrity may not open it"
            )),
            (Ok(()), Err(com)) => Err(com),
            (Err(label), Err(com)) => Err(format!(
                "{com}; and this process could not be labelled low ({label})"
            )),
        }
    }

    /// Gives this process's object the low label: who may open it is then what its access list
    /// says, whatever their integrity.
    fn label_this_process() -> Result<(), String> {
        let descriptor = RelativeDescriptor::from_sddl(super::PROCESS_LABEL_SDDL)?;
        let (mut present, mut defaulted): (BOOL, BOOL) = (0, 0);
        let mut sacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: a descriptor read from SDDL, alive across the calls; out pointers.
        let ok = unsafe {
            GetSecurityDescriptorSacl(descriptor.0, &mut present, &mut sacl, &mut defaulted)
        };
        if ok == 0 || present == 0 || sacl.is_null() {
            return Err(format!(
                "{} names no label: {}",
                super::PROCESS_LABEL_SDDL,
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: this process's pseudo handle, which holds every right to the process, and a
        // label list that lives across the call.
        let error = unsafe {
            SetSecurityInfo(
                GetCurrentProcess(),
                SE_KERNEL_OBJECT,
                LABEL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                sacl,
            )
        };
        if error != 0 {
            return Err(std::io::Error::from_raw_os_error(error as i32).to_string());
        }
        Ok(())
    }

    fn set_com_security(user: &str) -> Result<(), String> {
        let sddl = super::device_host_sddl(user);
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

    /// What decides whether the worker of the VM `vm` may reach this process: the integrity
    /// this process runs at and is labelled with, whether its access list names the VM's account
    /// (`vmdevicehost.dll` adds it before it asks the worker to take the device host, so it
    /// shows how far the DLL got), and the integrity the worker runs at. Read once, when a
    /// device host was refused, for the log.
    pub fn worker_access(vm: &Guid) -> String {
        let account = super::vm_account_sid(vm);
        let own = own_integrity().map_or_else(|| "unknown".into(), super::integrity_name);
        let (label, admitted) = process_security(&account);
        let label = label.map_or_else(
            || "with no label".into(),
            |rid| format!("labelled {}", super::integrity_name(rid)),
        );
        let admitted = match admitted {
            Some(mask) if mask & super::WORKER_OPENS_HOST_WITH == super::WORKER_OPENS_HOST_WITH => {
                format!(
                    "its access list lets {account} open it with {mask:#x}, so HDV got as far as \
                     asking the worker to take the device host"
                )
            }
            Some(mask) => format!(
                "its access list gives {account} only {mask:#x}, less than the {:#x} the worker \
                 asks for",
                super::WORKER_OPENS_HOST_WITH
            ),
            None => format!(
                "its access list does not name {account}, so HDV stopped before it let the \
                 worker in"
            ),
        };
        let worker = match find_worker(&account) {
            Some(Ok(worker)) => format!(
                "the VM's worker process (pid {}) runs at {} integrity{}",
                worker.pid,
                worker
                    .level
                    .map_or_else(|| "unknown".into(), super::integrity_name),
                if worker.app_container {
                    ", in an AppContainer"
                } else {
                    ""
                }
            ),
            Some(Err(why)) => format!("the VM's worker process could not be read ({why})"),
            None => format!("no process runs as {account}"),
        };
        format!(
            "this service runs at {own} integrity and its process is {label}; {admitted}; {worker}"
        )
    }

    /// The integrity level of this process's token.
    fn own_integrity() -> Option<u32> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: this process's own token, opened for query and closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let level = token_integrity(token);
        // SAFETY: opened above, closed once.
        unsafe { CloseHandle(token) };
        level
    }

    /// The integrity level of `token`.
    fn token_integrity(token: HANDLE) -> Option<u32> {
        // A TOKEN_MANDATORY_LABEL and the SID it points at: a SID is at most 68 bytes.
        let mut buffer = [0u64; 16];
        let mut needed = 0u32;
        // SAFETY: a buffer of the size given, aligned for the label's pointer.
        let read = unsafe {
            GetTokenInformation(
                token,
                TokenIntegrityLevel,
                buffer.as_mut_ptr().cast(),
                std::mem::size_of_val(&buffer) as u32,
                &mut needed,
            )
        };
        if read == 0 {
            return None;
        }
        // SAFETY: Windows wrote a TOKEN_MANDATORY_LABEL whose SID lies in the buffer.
        Some(unsafe {
            last_rid(
                (*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL))
                    .Label
                    .Sid,
            )
        })
    }

    /// The last sub-authority of `sid`: an integrity level's RID.
    ///
    /// # Safety
    /// `sid` is a valid SID.
    unsafe fn last_rid(sid: PSID) -> u32 {
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            0
        } else {
            *GetSidSubAuthority(sid, u32::from(count) - 1)
        }
    }

    /// `sid` as a string (`S-1-...`).
    ///
    /// # Safety
    /// `sid` is a valid SID.
    unsafe fn sid_string(sid: PSID) -> Option<String> {
        let mut text: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 || text.is_null() {
            return None;
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let string = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text as HLOCAL);
        Some(string)
    }

    /// The integrity this process's object is labelled with, and the access its access list
    /// allows `account`.
    fn process_security(account: &str) -> (Option<u32>, Option<u32>) {
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sacl: *mut ACL = std::ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: this process's pseudo handle; the lists point into `descriptor`, freed below.
        let error = unsafe {
            GetSecurityInfo(
                GetCurrentProcess(),
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                &mut sacl,
                &mut descriptor,
            )
        };
        if error != 0 {
            return (None, None);
        }
        let mut label = None;
        let mut allowed: Option<u32> = None;
        // SAFETY: lists Windows returned in `descriptor`; each ACE is read as its type says.
        unsafe {
            for (kind, _, sid) in aces(sacl) {
                if kind == MANDATORY_LABEL {
                    label = Some(last_rid(sid));
                }
            }
            for (kind, mask, sid) in aces(dacl) {
                if kind == ACCESS_ALLOWED && sid_string(sid).as_deref() == Some(account) {
                    allowed = Some(allowed.unwrap_or(0) | mask);
                }
            }
            LocalFree(descriptor as HLOCAL);
        }
        (label, allowed)
    }

    /// The ACEs of `list` that carry a mask and a SID (allowed and label ACEs share that
    /// layout): their type, mask and SID.
    ///
    /// # Safety
    /// `list` is null or a valid ACL that outlives the result.
    unsafe fn aces(list: *mut ACL) -> Vec<(u8, u32, PSID)> {
        let mut found = Vec::new();
        if list.is_null() {
            return found;
        }
        for index in 0..u32::from((*list).AceCount) {
            let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
            if GetAce(list, index, &mut ace) == 0 || ace.is_null() {
                continue;
            }
            let header = &*(ace as *const ACE_HEADER);
            if header.AceType != ACCESS_ALLOWED && header.AceType != MANDATORY_LABEL {
                continue;
            }
            // Both layouts: a header, a mask, then the SID.
            const _: () = assert!(
                std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart)
                    == std::mem::offset_of!(SYSTEM_MANDATORY_LABEL_ACE, SidStart)
            );
            let allowed = &*(ace as *const ACCESS_ALLOWED_ACE);
            found.push((
                header.AceType,
                allowed.Mask,
                std::ptr::addr_of!(allowed.SidStart) as PSID,
            ));
        }
        found
    }

    /// A VM's worker process as its token shows it.
    struct Worker {
        pid: u32,
        /// Its integrity level's RID, when it could be read.
        level: Option<u32>,
        app_container: bool,
    }

    /// The worker process that runs as `account`. `None` when no process runs as it; an error
    /// when a worker's token could not be read and none matched.
    fn find_worker(account: &str) -> Option<Result<Worker, String>> {
        // SAFETY: a snapshot of the processes, closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot.is_null() || snapshot as isize == -1 {
            return Some(Err(std::io::Error::last_os_error().to_string()));
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut unreadable = None;
        let mut found = None;
        // SAFETY: the snapshot above and an entry of the size it says.
        let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while more && found.is_none() {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case("vmwp.exe") {
                match read_worker(entry.th32ProcessID) {
                    Ok((user, level, app_container)) if user == account => {
                        found = Some(Worker {
                            pid: entry.th32ProcessID,
                            level,
                            app_container,
                        });
                    }
                    Ok(_) => {}
                    Err(why) => unreadable = Some(format!("pid {}: {why}", entry.th32ProcessID)),
                }
            }
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        // SAFETY: the snapshot, closed once.
        unsafe { CloseHandle(snapshot) };
        match (found, unreadable) {
            (Some(worker), _) => Some(Ok(worker)),
            (None, Some(why)) => Some(Err(why)),
            (None, None) => None,
        }
    }

    /// The account, integrity and AppContainer flag of process `pid`'s token.
    fn read_worker(pid: u32) -> Result<(String, Option<u32>, bool), String> {
        // SAFETY: a query of another process, closed below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the process opened above; its token is opened for query only.
        let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
        // SAFETY: opened above, closed once.
        unsafe { CloseHandle(process) };
        if opened == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut buffer = [0u64; 16];
        let mut needed = 0u32;
        // SAFETY: a buffer of the size given, aligned for the structure's pointer.
        let user = unsafe {
            (GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                std::mem::size_of_val(&buffer) as u32,
                &mut needed,
            ) != 0)
                .then(|| sid_string((*(buffer.as_ptr() as *const TOKEN_USER)).User.Sid))
                .flatten()
        };
        let level = token_integrity(token);
        let mut app_container = 0u32;
        // SAFETY: a u32 out value of the size given.
        let read = unsafe {
            GetTokenInformation(
                token,
                TokenIsAppContainer,
                (&mut app_container as *mut u32).cast(),
                4,
                &mut needed,
            )
        };
        // SAFETY: opened above, closed once.
        unsafe { CloseHandle(token) };
        let user = user.ok_or_else(|| std::io::Error::last_os_error().to_string())?;
        Ok((user, level, read != 0 && app_container != 0))
    }

    /// A self-relative security descriptor read from SDDL, freed when dropped.
    struct RelativeDescriptor(PSECURITY_DESCRIPTOR);

    impl RelativeDescriptor {
        fn from_sddl(sddl: &str) -> Result<RelativeDescriptor, String> {
            let sddl_w: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
            let mut relative: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            // SAFETY: a NUL-terminated SDDL string; the descriptor is freed on drop.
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
                    "{sddl} could not be read: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(RelativeDescriptor(relative))
        }
    }

    impl Drop for RelativeDescriptor {
        fn drop(&mut self) {
            // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe { LocalFree(self.0 as HLOCAL) };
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
