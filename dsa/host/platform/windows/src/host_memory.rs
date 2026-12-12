//! The host's memory for each user's Android: the VM's memory process and the user's window
//! processes, as Task Manager counts them.
//!
//! - The VM: Hyper-V gives each VM a `vmmem` process that holds the guest's memory. Its
//!   account is `NT VIRTUAL MACHINE\<VM ID>`, which tells one user's VM from another's.
//! - The window manager (`dsa-wm.exe`), the graphics renderer it starts (`dsa-gfx.exe`, which
//!   holds the guest's GPU resources) and the app window hosts (`dsa-app-window.exe`, and each
//!   app's own copy under `%LOCALAPPDATA%\DSA\apps\`) run in the user's session, under the
//!   user's own account, and so does the settings app (`DsaSettings.exe`) while it is open.
//! - The service (`dsa-hostd.exe`) runs once for the machine, as SYSTEM, and is listed for
//!   every user.
//! - The VM's working set also holds the pages of the graphics and video sections it shares
//!   with the renderer and the window manager. Those count the same pages, so the VM's share
//!   of them is told apart: the sections' committed pages, read from the user's named
//!   sections, bound it, and the rest of the VM's shared pages are the disk files it maps.
//!
//! The service runs as SYSTEM, which may open every one of them for a memory query. The
//! rules that pick the processes are plain functions, tested on every platform; reading the
//! processes is Windows only.

use dsa_host_core::memory::{HostProcessMemory, HostRole};

/// The window manager's program file.
pub const WINDOW_MANAGER_EXE: &str = "dsa-wm.exe";
/// The graphics renderer's program file, which the window manager starts.
pub const RENDERER_EXE: &str = "dsa-gfx.exe";
/// The app window host as installed; each app runs a copy of it named after the app.
pub const APP_WINDOW_EXE: &str = "dsa-app-window.exe";
/// The settings app's program file.
pub const SETTINGS_EXE: &str = "DsaSettings.exe";
/// The service's program file.
pub const SERVICE_EXE: &str = "dsa-hostd.exe";
/// The account domain of every Hyper-V VM's processes.
pub const VM_DOMAIN: &str = "NT VIRTUAL MACHINE";

/// One process as the system lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    /// Its program file's full path, or its file name when the path cannot be read.
    pub image: String,
    /// Its account: a SID (`S-1-...`) for a user, `<domain>\<name>` for a VM.
    pub account: String,
    pub working_set_kb: u64,
    pub private_kb: u64,
    /// Of `working_set_kb`, the pages other processes may share: the working set less the
    /// private working set (what Task Manager's "Memory" column shows). A VM's memory process
    /// keeps the guest's memory as private pages and maps no file but the disks it maps
    /// directly (virtual persistent memory), so for it these are those disks' file pages.
    pub shared_working_set_kb: u64,
    /// The private working set (Task Manager's "Memory" column), `None` where Windows does
    /// not count it (before Windows 10 1809).
    pub private_working_set_kb: Option<u64>,
}

fn file_name(image: &str) -> &str {
    image.rsplit(['\\', '/']).next().unwrap_or(image)
}

/// Whether `name` is a VM's memory process: `vmmem` with any suffix (`vmmemDSA`, `vmmemWSL`)
/// and with or without `.exe`. Whose VM it is stays the VM ID check's job.
pub(crate) fn is_vmmem(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("vmmem")
}

/// What `process` does for the Android of the user `user_sid`, whose VM has the ID `vm_id`
/// while it runs. `None` for any other process, and for another user's or another VM's.
pub fn role_of(process: &ProcessInfo, user_sid: &str, vm_id: Option<&str>) -> Option<HostRole> {
    let name = file_name(&process.image);
    if is_vmmem(name) {
        let vm_id = vm_id?.trim_matches(['{', '}']);
        let (domain, account) = process.account.split_once('\\')?;
        let matches = domain.eq_ignore_ascii_case(VM_DOMAIN)
            && account.trim_matches(['{', '}']).eq_ignore_ascii_case(vm_id);
        return matches.then_some(HostRole::Vm);
    }
    // One service for the machine, whoever asks.
    if name.eq_ignore_ascii_case(SERVICE_EXE) {
        return Some(HostRole::Service);
    }
    if !process.account.eq_ignore_ascii_case(user_sid) {
        return None;
    }
    if name.eq_ignore_ascii_case(WINDOW_MANAGER_EXE) {
        return Some(HostRole::WindowManager);
    }
    if name.eq_ignore_ascii_case(RENDERER_EXE) {
        return Some(HostRole::Renderer);
    }
    if name.eq_ignore_ascii_case(SETTINGS_EXE) {
        return Some(HostRole::Settings);
    }
    let in_apps_folder = process
        .image
        .to_ascii_lowercase()
        .replace('/', "\\")
        .contains("\\dsa\\apps\\");
    let app_window = name.eq_ignore_ascii_case(APP_WINDOW_EXE) || in_apps_folder;
    app_window.then_some(HostRole::AppWindow)
}

/// The processes of the user's Android among `processes`: the VM first, then the window
/// manager, the graphics renderer, the app windows, the settings app and the service.
/// `section_committed_kb` is what the user's graphics and video sections have committed
/// ([`section_kb`]).
pub fn select(
    processes: &[ProcessInfo],
    user_sid: &str,
    vm_id: Option<&str>,
    section_committed_kb: u64,
) -> Vec<HostProcessMemory> {
    let mut found: Vec<HostProcessMemory> = processes
        .iter()
        .filter_map(|p| {
            let role = role_of(p, user_sid, vm_id)?;
            let sections = section_kb(role, p, section_committed_kb);
            Some(HostProcessMemory {
                role,
                pid: p.pid,
                working_set_kb: p.working_set_kb,
                private_kb: p.private_kb,
                mapped_kb: mapped_kb(role, p).saturating_sub(sections),
                private_working_set_kb: p.private_working_set_kb.map(|kb| kb.min(p.working_set_kb)),
                section_kb: sections,
            })
        })
        .collect();
    found.sort_by_key(|p| (p.role.rank(), p.pid));
    found
}

/// The pages of the disk files a process of `role` maps directly, in KiB: the shared part of
/// a VM's working set ([`ProcessInfo::shared_working_set_kb`]), and 0 for the window
/// processes, whose shared pages are program files and memory shared with other processes,
/// part of what they cost.
pub fn mapped_kb(role: HostRole, process: &ProcessInfo) -> u64 {
    match role {
        HostRole::Vm => process.shared_working_set_kb.min(process.working_set_kb),
        _ => 0,
    }
}

/// The VM's pages of the graphics and video sections, in KiB: its shared working set, up to
/// what the sections have committed. A section's page is resident only once committed, so
/// the commit bounds what the VM can hold of them; whatever shared pages remain are the disk
/// files it maps. 0 for every other process: the renderer's and the window manager's views
/// of the sections are part of what they cost.
pub fn section_kb(role: HostRole, process: &ProcessInfo, section_committed_kb: u64) -> u64 {
    match role {
        HostRole::Vm => mapped_kb(role, process).min(section_committed_kb),
        _ => 0,
    }
}

/// What the sections the VM of `user_sid` shares with the renderer and the window manager have
/// committed, in KiB: the graphics memory's ([`graphics_sections_committed_kb`]), the video
/// pictures', and the pieces and further table units of the graphics memory device, which have
/// names of their own and are counted as the service backs them
/// (`crate::graphics_device::backed_bytes`).
#[cfg(windows)]
pub fn sections_committed_kb(user_sid: &str) -> u64 {
    graphics_sections_committed_kb(&crate::graphics_region::GraphicsSectionNames::for_user(
        user_sid,
    )) + system::section_committed_kb(&crate::picture_region::section_name(user_sid))
        + crate::graphics_device::backed_bytes(user_sid) / 1024
}

/// What the graphics memory's sections of `names` have committed, in KiB: the device's first
/// unit of its grants table and release slots, and without the device the fixed grants region
/// and the fixed data region its header names (`crate::graphics_region::fixed_data_section`),
/// whose grants' pages the renderer commits as apps allocate and which keep their commit until
/// the VM stops.
#[cfg(windows)]
pub fn graphics_sections_committed_kb(names: &crate::graphics_region::GraphicsSectionNames) -> u64 {
    let fixed_data = crate::graphics_region::fixed_data_section(names);
    [
        Some(&names.device_grants),
        Some(&names.fixed_grants),
        fixed_data.as_ref(),
    ]
    .into_iter()
    .flatten()
    .map(|name| system::section_committed_kb(name))
    .sum()
}

/// The IDs of the processes of the VM `vm_id` (its `vmmem` process), from the system's
/// process list.
#[cfg(windows)]
pub fn vm_processes(vm_id: &str) -> std::io::Result<Vec<u32>> {
    Ok(vm_memory(vm_id)?.iter().map(|p| p.pid).collect())
}

/// The working set of the process `pid` and its shared part ([`mapped_kb`] for a VM's memory
/// process), in KiB; `None` when it cannot be read.
#[cfg(windows)]
pub fn shared_working_set(pid: u32) -> Option<(u64, u64)> {
    system::shared_working_set(pid)
}

/// The private working set of the process `pid` (what Task Manager's Memory column shows), in
/// KiB; `None` when it cannot be read, or where Windows does not count it.
#[cfg(windows)]
pub fn private_working_set_kb(pid: u32) -> Option<u64> {
    system::private_working_set(pid)
}

/// The processes of the VM `vm_id` (its `vmmem` process), measured.
#[cfg(windows)]
pub fn vm_memory(vm_id: &str) -> std::io::Result<Vec<ProcessInfo>> {
    Ok(system::processes()?
        .into_iter()
        .filter(|p| role_of(p, "", Some(vm_id)) == Some(HostRole::Vm))
        .collect())
}

/// Measures the processes of each user's Android from the system's process list.
#[cfg(windows)]
pub struct WindowsHostMemory;

#[cfg(windows)]
impl dsa_host_core::memory::HostMemory for WindowsHostMemory {
    fn processes(&self, user: &str, vm_id: Option<&str>) -> Vec<HostProcessMemory> {
        match system::processes() {
            Ok(list) => select(&list, user, vm_id, sections_committed_kb(user)),
            Err(error) => {
                eprintln!("memory: cannot list the host's processes: {error}");
                Vec::new()
            }
        }
    }
}

#[cfg(windows)]
mod system {
    use std::io;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, LookupAccountSidW, TokenUser, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    use super::{file_name, ProcessInfo};
    use crate::pipe::{token_user_sid, OwnedHandle};

    /// The access a memory query needs. A protected process (a VM's) may grant only the
    /// first part, which is tried next.
    const ACCESS: u32 = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ;

    fn wide_to_string(wide: &[u16]) -> String {
        let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        String::from_utf16_lossy(&wide[..len])
    }

    /// Whether a process of this file name may be one this module reports: a VM's memory
    /// process, or a program (an app's window host has the app's name). Anything else is
    /// passed over without being opened.
    fn interesting(name: &str) -> bool {
        crate::host_memory::is_vmmem(name) || name.to_ascii_lowercase().ends_with(".exe")
    }

    /// The account of a process's token: `<domain>\<name>` for a VM, whose name is its ID,
    /// and the SID for anyone else.
    fn account(token: &OwnedHandle) -> io::Result<String> {
        let sid_text = token_user_sid(token)?;
        // NT VIRTUAL MACHINE's SIDs (S-1-5-83-...) are looked up for the VM's ID.
        if !sid_text.starts_with("S-1-5-83-") {
            return Ok(sid_text);
        }
        let mut needed = 0u32;
        // SAFETY: a size query.
        unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8).max(1)];
        // SAFETY: the buffer holds at least `needed` bytes, aligned for TOKEN_USER.
        if unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the buffer holds a TOKEN_USER.
        let sid = unsafe { (*(buffer.as_ptr() as *const TOKEN_USER)).User.Sid };
        let mut name = [0u16; 256];
        let mut domain = [0u16; 256];
        let (mut name_len, mut domain_len, mut kind) = (256u32, 256u32, 0);
        // SAFETY: valid buffers of the sizes given.
        if unsafe {
            LookupAccountSidW(
                std::ptr::null(),
                sid,
                name.as_mut_ptr(),
                &mut name_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut kind,
            )
        } == 0
        {
            return Ok(sid_text);
        }
        Ok(format!(
            "{}\\{}",
            wide_to_string(&domain),
            wide_to_string(&name)
        ))
    }

    fn measure(pid: u32, exe: &str) -> Option<ProcessInfo> {
        // SAFETY: opening a process by ID for queries only; closed by OwnedHandle.
        let mut handle: HANDLE = unsafe { OpenProcess(ACCESS, 0, pid) };
        if handle.is_null() {
            // SAFETY: as above.
            handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        }
        if handle.is_null() {
            return None;
        }
        let process = OwnedHandle(handle);
        let mut path = [0u16; 1024];
        let mut path_len = path.len() as u32;
        // SAFETY: a valid buffer of the size given.
        let named = unsafe {
            QueryFullProcessImageNameW(
                process.0,
                PROCESS_NAME_WIN32,
                path.as_mut_ptr(),
                &mut path_len,
            )
        };
        let image = if named != 0 {
            String::from_utf16_lossy(&path[..path_len as usize])
        } else {
            exe.to_string()
        };
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the process's token, opened for query only.
        let opened = unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) } != 0;
        let account = if opened {
            account(&OwnedHandle(token)).unwrap_or_default()
        } else {
            String::new()
        };
        let (working_set, private, private_working_set) = counters(&process)?;
        Some(ProcessInfo {
            pid,
            image,
            account,
            working_set_kb: working_set / 1024,
            private_kb: private / 1024,
            shared_working_set_kb: private_working_set
                .map_or(0, |own| working_set.saturating_sub(own) / 1024),
            private_working_set_kb: private_working_set.map(|own| own / 1024),
        })
    }

    /// The working set, the private commit and, where Windows counts it (Windows 10 1809
    /// and later), the private working set of the process, in bytes.
    fn counters(process: &OwnedHandle) -> Option<(u64, u64, Option<u64>)> {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        let counters_ptr = std::ptr::addr_of_mut!(counters).cast::<PROCESS_MEMORY_COUNTERS>();
        // SAFETY: the counters' size is passed with them.
        if unsafe { K32GetProcessMemoryInfo(process.0, counters_ptr, counters.cb) } != 0 {
            return Some((
                counters.WorkingSetSize as u64,
                counters.PrivateUsage as u64,
                Some(counters.PrivateWorkingSetSize as u64),
            ));
        }
        // SAFETY: plain counters, zero until filled.
        let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
        counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let counters_ptr = std::ptr::addr_of_mut!(counters).cast::<PROCESS_MEMORY_COUNTERS>();
        // SAFETY: the counters' size is passed with them.
        if unsafe { K32GetProcessMemoryInfo(process.0, counters_ptr, counters.cb) } == 0 {
            return None;
        }
        Some((
            counters.WorkingSetSize as u64,
            counters.PrivateUsage as u64,
            None,
        ))
    }

    /// The working set and its shared part of the process `pid`, in KiB.
    pub fn shared_working_set(pid: u32) -> Option<(u64, u64)> {
        // SAFETY: opening a process by ID for queries only; closed by OwnedHandle.
        let mut handle: HANDLE = unsafe { OpenProcess(ACCESS, 0, pid) };
        if handle.is_null() {
            // SAFETY: as above.
            handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        }
        if handle.is_null() {
            return None;
        }
        let process = OwnedHandle(handle);
        let (working_set, _, own) = counters(&process)?;
        Some((working_set / 1024, working_set.saturating_sub(own?) / 1024))
    }

    /// The private working set of the process `pid`, in KiB.
    pub fn private_working_set(pid: u32) -> Option<u64> {
        // SAFETY: opening a process by ID for queries only; closed by OwnedHandle.
        let handle: HANDLE = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let process = OwnedHandle(handle);
        let (_, _, own) = counters(&process)?;
        Some(own? / 1024)
    }

    /// What the section `name` has committed, in KiB; 0 when it does not exist (the VM is
    /// not running, or the feature is off) or cannot be opened. A read-only view of the
    /// section is mapped for the query and unmapped at once; it commits nothing. A section
    /// made with `SEC_RESERVE` shows its committed pages as committed in every view.
    pub fn section_committed_kb(name: &str) -> u64 {
        use windows_sys::Win32::System::Memory::{
            MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery, FILE_MAP_READ,
            MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MEM_COMMIT,
        };
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: a NUL-terminated name; the handle is closed by OwnedHandle.
        let section = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr()) };
        if section.is_null() {
            return 0;
        }
        let section = OwnedHandle(section);
        // SAFETY: a read-only view of the whole section, unmapped below.
        let view = unsafe { MapViewOfFile(section.0, FILE_MAP_READ, 0, 0, 0) };
        if view.Value.is_null() {
            return 0;
        }
        let base = view.Value as usize;
        let mut at = base;
        let mut committed = 0u64;
        loop {
            // SAFETY: plain data filled by the query.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: a query of this process's own address space.
            let got = unsafe {
                VirtualQuery(
                    at as *const _,
                    &mut info,
                    std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if got == 0 || info.AllocationBase as usize != base || info.RegionSize == 0 {
                break;
            }
            if info.State == MEM_COMMIT {
                committed += info.RegionSize as u64;
            }
            at = info.BaseAddress as usize + info.RegionSize;
        }
        // SAFETY: the view mapped above, unmapped once.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value }) };
        committed / 1024
    }

    /// Every process that may be one of a user's Android, measured.
    pub fn processes() -> io::Result<Vec<ProcessInfo>> {
        // SAFETY: a process snapshot, closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut found = Vec::new();
        // SAFETY: plain data, zero until filled; its size is set as the API needs.
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: a valid snapshot and entry.
        let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while more {
            let exe = wide_to_string(&entry.szExeFile);
            if interesting(file_name(&exe)) {
                if let Some(info) = measure(entry.th32ProcessID, &exe) {
                    found.push(info);
                }
            }
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        // SAFETY: the snapshot handle, closed once.
        unsafe { CloseHandle(snapshot) };
        Ok(found)
    }
}
