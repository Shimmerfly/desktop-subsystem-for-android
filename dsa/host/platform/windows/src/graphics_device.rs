//! The PCI device through which the Android VM sees its graphics memory
//! (`crate::graphics_region`), emulated in the service with Hyper-V's device virtualization
//! API (HDV, `vmdevicehost.dll`).
//!
//! The VM's document names the device (`Devices.FlexibleIov`, hosted `External`); between
//! creating the VM and starting it the service registers as its host
//! (`HdvInitializeDeviceHost`) and creates it (`HdvCreateDeviceInstance`). The guest finds it
//! on the Hyper-V virtual PCI bus and places its three bars; its kernel driver then knows the
//! grants table, the release slots and the data window without being told on the control
//! channel.
//!
//! A section backs a range of the bars (`HdvCreateSectionBackedMmioRange`) only while the guest
//! has the device's memory space on, which is when its bars decode
//! (`dsa_host_core::graphics_memory::GraphicsPieces::set_decoding`). Hyper-V's virtual PCI bus
//! (`vmvpci.dll`) needs that: when the guest turns the memory space on, it lays every range
//! the device host made over each bar before it marks the bars as decoding, and a range it
//! cannot place there ends the VM's worker process (a fail-fast at `virtualdevice.cpp` line
//! 830). So the first unit of the table and the slots is put in bars 0 and 2 at the renderer's
//! first request after the guest turned the memory space on, never before, and every range
//! leaves the bars at once when the guest turns it off.
//!
//! Until the first unit is there, a guest access traps into the device ([`read_intercepted`],
//! [`write_intercepted`]) and is served from the service's own view of the same section, so
//! nothing the guest does early is lost. Each further unit is a section of its own, put in both
//! bars when the renderer finds every entry in use and taken out when none of its entries is;
//! a part of those bars no unit backs reads as zeros and writes nowhere, and the guest reads no
//! entry past the count in the table's header. The data window starts empty: each piece the
//! renderer asks for is a section of its own, put in the window and taken out when the guest
//! has let go of it, which gives its pages and its commit back to the host. An access to a
//! part of the window no piece backs reads as zeros and writes nowhere; the guest kernel maps
//! only granted pieces, so it makes none.
//!
//! The guest's memory space reaches the device in two ways: Hyper-V hands each configuration
//! write on once it has acted on it ([`on_write_config`]), and an access through a bar shows
//! the bars decode ([`read_intercepted`]). Ranges are made only on the renderer's requests,
//! never from inside those callbacks; only taking them out is, since the guest may turn the
//! memory space on again right after.
//!
//! Nothing here runs on a timer: the device acts on the guest's configuration accesses, and the
//! pieces change only on the renderer's requests.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use dsa_host_core::graphics_memory::{
    BarRange, ConfigSpace, DataWindow, GraphicsPieces, PieceMapper, PieceRefusal, BAR_DATA,
    BAR_GRANTS, BAR_SLOTS, PCI_CLASS, PCI_DEVICE_ID, PCI_SUBCLASS, PCI_SUBSYSTEM_ID,
    PCI_SUBSYSTEM_VENDOR_ID, PCI_VENDOR_ID, TABLE_UNIT_BYTES, UNIT_SLOT_BYTES, UNIT_TABLE_BYTES,
};
use windows_sys::core::{GUID, HRESULT};
use windows_sys::Win32::Foundation::{FreeLibrary, HANDLE, HMODULE};
use windows_sys::Win32::System::HostComputeSystem::HCS_SYSTEM;
use windows_sys::Win32::System::Hypervisor::{
    HdvDeviceHostFlagInitializeComSecurity, HdvDeviceTypePCI, HdvMmioMappingFlagNone,
    HdvMmioMappingFlagWriteable, HdvPciDeviceInterfaceVersion1, HDV_DEVICE_HOST_FLAGS,
    HDV_DEVICE_TYPE, HDV_MMIO_MAPPING_FLAGS, HDV_PCI_BAR_SELECTOR, HDV_PCI_DEVICE_INTERFACE,
    HDV_PCI_PNP_ID,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

use crate::graphics_region::{
    create_section, piece_section_name, table_unit_section_name, GraphicsSections, Section,
};

const S_OK: HRESULT = 0;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as HRESULT;
const E_ACCESSDENIED: HRESULT = 0x8007_0005_u32 as HRESULT;
const PAGE: u64 = 4096;
/// `ERROR_COMMITMENT_LIMIT` and `ERROR_NOT_ENOUGH_MEMORY`: the system would not commit.
const COMMIT_ERRORS: [i32; 2] = [1455, 8];

type InitializeDeviceHost = unsafe extern "system" fn(HCS_SYSTEM, *mut *mut c_void) -> HRESULT;
type InitializeDeviceHostEx =
    unsafe extern "system" fn(HCS_SYSTEM, HDV_DEVICE_HOST_FLAGS, *mut *mut c_void) -> HRESULT;

/// What the service asks of HDV as it starts a device host: that HDV set the process's COM
/// security so the VM worker may call in. `HdvInitializeDeviceHost` asks for the same; the service
/// sets that security itself before anything uses COM (`crate::com_security`), since HDV cannot
/// once COM has been used.
pub const DEVICE_HOST_FLAGS: HDV_DEVICE_HOST_FLAGS = HdvDeviceHostFlagInitializeComSecurity;
type TeardownDeviceHost = unsafe extern "system" fn(*const c_void) -> HRESULT;
type CreateDeviceInstance = unsafe extern "system" fn(
    *const c_void,
    HDV_DEVICE_TYPE,
    *const GUID,
    *const GUID,
    *const c_void,
    *const c_void,
    *mut *mut c_void,
) -> HRESULT;
type CreateSectionBackedMmioRange = unsafe extern "system" fn(
    *const c_void,
    HDV_PCI_BAR_SELECTOR,
    u64,
    u64,
    HDV_MMIO_MAPPING_FLAGS,
    HANDLE,
    u64,
) -> HRESULT;
type DestroySectionBackedMmioRange =
    unsafe extern "system" fn(*const c_void, HDV_PCI_BAR_SELECTOR, u64) -> HRESULT;

/// The `vmdevicehost.dll` functions this module uses. Loaded at run time, as `computecore.dll`
/// is (`crate::hcs`): on a machine without the virtual machine platform the service still
/// starts and says what is missing.
struct Api {
    _module: Module,
    initialize_device_host: InitializeDeviceHost,
    /// `HdvInitializeDeviceHostEx`, on the Windows builds that export it.
    initialize_device_host_ex: Option<InitializeDeviceHostEx>,
    teardown_device_host: TeardownDeviceHost,
    create_device_instance: CreateDeviceInstance,
    create_section_backed_mmio_range: CreateSectionBackedMmioRange,
    destroy_section_backed_mmio_range: DestroySectionBackedMmioRange,
}

struct Module {
    _handle: HMODULE,
}

// SAFETY: a loaded module handle, freed only if loading the functions failed.
unsafe impl Send for Module {}
// SAFETY: as above.
unsafe impl Sync for Module {}

/// Whether this Windows build has the device virtualization API the graphics memory device is
/// hosted through, and why not. Asked before the VM is described, so a build without it starts
/// Android without the device rather than having the VM refused first.
pub fn available() -> Result<(), String> {
    api().map(|_| ())
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load).as_ref().map_err(Clone::clone)
}

fn load() -> Result<Api, String> {
    let name: Vec<u16> = "vmdevicehost.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name, searched for in System32 only.
    let module = unsafe {
        LoadLibraryExW(
            name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(format!(
            "vmdevicehost.dll could not be loaded: {}",
            std::io::Error::last_os_error()
        ));
    }
    macro_rules! function {
        ($name:literal, $type:ty) => {
            // SAFETY: a loaded module and a NUL-terminated name; the signature is the one the
            // HDV API documents.
            match unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr()) } {
                Some(f) => unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $type>(f)
                },
                None => {
                    // SAFETY: loaded above and not used again.
                    unsafe { FreeLibrary(module) };
                    return Err(format!("vmdevicehost.dll has no {}", $name));
                }
            }
        };
    }
    // SAFETY: a loaded module and a NUL-terminated name; the signature is the one
    // `hypervdevicevirtualization.h` declares. Builds before it have only the function above.
    let initialize_device_host_ex = unsafe {
        GetProcAddress(module, c"HdvInitializeDeviceHostEx".as_ptr().cast())
    }
    .map(|f| {
        // SAFETY: as above.
        unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, InitializeDeviceHostEx>(f)
        }
    });
    Ok(Api {
        initialize_device_host: function!("HdvInitializeDeviceHost", InitializeDeviceHost),
        initialize_device_host_ex,
        teardown_device_host: function!("HdvTeardownDeviceHost", TeardownDeviceHost),
        create_device_instance: function!("HdvCreateDeviceInstance", CreateDeviceInstance),
        create_section_backed_mmio_range: function!(
            "HdvCreateSectionBackedMmioRange",
            CreateSectionBackedMmioRange
        ),
        destroy_section_backed_mmio_range: function!(
            "HdvDestroySectionBackedMmioRange",
            DestroySectionBackedMmioRange
        ),
        _module: Module { _handle: module },
    })
}

fn guid(text: &str) -> GUID {
    let parsed: crate::guid::Guid = text.parse().unwrap_or(crate::guid::Guid::WILDCARD);
    GUID {
        data1: parsed.data1,
        data2: parsed.data2,
        data3: parsed.data3,
        data4: parsed.data4,
    }
}

/// What the device's callbacks work on: its configuration space, and the service's views of
/// the first unit's parts of the table and the slots, which serve the guest's accesses to them
/// until HCS backs the bars with the section.
struct DeviceContext {
    config: Mutex<ConfigSpace>,
    grants: *mut u8,
    slots: *mut u8,
    /// The device's ranges, set once it is made and before the VM starts, so every callback
    /// finds them.
    pieces: OnceLock<Arc<Mutex<GraphicsPieces<HdvPieces>>>>,
    /// Whether the guest has the memory space on, as the device last saw it: what the bar
    /// callbacks check before they take the pieces' lock.
    decoding: AtomicBool,
    /// Set until the first unit is in the bars: each configuration write the guest makes until
    /// then goes to the log, so a boot that fails shows how far the guest got.
    trace: Arc<AtomicBool>,
    /// Who the log lines are about.
    user_sid: String,
}

impl DeviceContext {
    /// The guest's memory space is now `on`, as `how` showed: the pieces follow, and the log
    /// says so.
    fn memory_space(&self, on: bool, how: &str) {
        eprintln!(
            "graphics memory ({}): the guest turned the device's memory space {} ({how})",
            self.user_sid,
            if on { "on" } else { "off" }
        );
        let Some(pieces) = self.pieces.get() else {
            return;
        };
        let stuck = pieces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_decoding(on);
        if !stuck.is_empty() {
            eprintln!(
                "graphics memory ({}): HCS kept {} range(s) in the device's bars after the guest \
                 turned its memory space off ({stuck:?}); nothing is put over them, and their \
                 memory stays until the VM stops",
                self.user_sid,
                stuck.len()
            );
        }
    }

    /// The guest reached bar `bar`: its bars decode, whether or not the device saw the command
    /// register say so.
    fn reached(&self, bar: HDV_PCI_BAR_SELECTOR) {
        if !self.decoding.swap(true, Ordering::AcqRel) {
            self.memory_space(true, &format!("it reached bar {bar}"));
        }
    }
}

// SAFETY: the views outlive the context (the device is torn down first), and the guest's
// accesses to them are ordered by the table's and slots' own protocol, as when it maps them.
unsafe impl Send for DeviceContext {}
// SAFETY: as above; the configuration space is behind a mutex.
unsafe impl Sync for DeviceContext {}

/// # Safety
/// `context` is the `DeviceContext` the device was created with.
unsafe fn context<'a>(context: *const c_void) -> &'a DeviceContext {
    // SAFETY: as the caller promises.
    unsafe { &*(context as *const DeviceContext) }
}

unsafe extern "system" fn on_initialize(_: *const c_void) -> HRESULT {
    S_OK
}

unsafe extern "system" fn on_teardown(_: *const c_void) {}

unsafe extern "system" fn on_set_configuration(
    _: *const c_void,
    _: u32,
    _: *const windows_sys::core::PCWSTR,
) -> HRESULT {
    S_OK
}

unsafe extern "system" fn on_get_details(
    device: *const c_void,
    pnp: *mut HDV_PCI_PNP_ID,
    count: u32,
    probed: *mut u32,
) -> HRESULT {
    if pnp.is_null() || probed.is_null() || count < 6 {
        return E_INVALIDARG;
    }
    // SAFETY: the context the device was made with.
    let bars = unsafe { context(device) }
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .probed_bars();
    // SAFETY: pointers HDV hands over for these values, `probed` with room for `count`.
    unsafe {
        *pnp = HDV_PCI_PNP_ID {
            VendorID: PCI_VENDOR_ID,
            DeviceID: PCI_DEVICE_ID,
            RevisionID: 1,
            ProgIf: 0,
            SubClass: PCI_SUBCLASS,
            BaseClass: PCI_CLASS,
            SubVendorID: PCI_SUBSYSTEM_VENDOR_ID,
            SubSystemID: PCI_SUBSYSTEM_ID,
        };
        std::ptr::copy_nonoverlapping(bars.as_ptr(), probed, 6);
    }
    S_OK
}

unsafe extern "system" fn on_start(_: *const c_void) -> HRESULT {
    S_OK
}

unsafe extern "system" fn on_stop(_: *const c_void) {}

unsafe extern "system" fn on_read_config(
    device: *const c_void,
    offset: u32,
    value: *mut u32,
) -> HRESULT {
    if value.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the context the device was made with; `value` is HDV's.
    unsafe {
        *value = context(device)
            .config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .read(offset & !3);
    }
    S_OK
}

/// A configuration write of the guest's, which Hyper-V hands on once it has acted on it: by
/// then a write that turned the memory space on has made the bars decode, and one that turned
/// it off has stopped them. Off takes every range out of the bars here, before the guest's
/// write completes, so none is there if the guest turns the memory space on again.
unsafe extern "system" fn on_write_config(
    device: *const c_void,
    offset: u32,
    value: u32,
) -> HRESULT {
    // SAFETY: the context the device was made with.
    let device = unsafe { context(device) };
    if device.trace.load(Ordering::Acquire) {
        eprintln!(
            "graphics memory ({}): the guest wrote {value:#010x} at offset {offset:#x} of the \
             device's configuration space",
            device.user_sid
        );
    }
    let on = {
        let mut config = device.config.lock().unwrap_or_else(|e| e.into_inner());
        config.write(offset, value);
        config.memory_enabled()
    };
    if device.decoding.swap(on, Ordering::AcqRel) != on {
        device.memory_space(on, "its command register says so");
    }
    S_OK
}

/// The service's view of the first unit's part of bar `bar` and its length, for the bars it
/// holds views of.
fn view_of(device: &DeviceContext, bar: HDV_PCI_BAR_SELECTOR) -> Option<(*mut u8, u64)> {
    match bar as usize {
        BAR_GRANTS => Some((device.grants, UNIT_TABLE_BYTES)),
        BAR_SLOTS => Some((device.slots, UNIT_SLOT_BYTES)),
        _ => None,
    }
}

/// A guest read of a part of a bar HCS does not back (yet): the first unit of the table and
/// the slots from the service's view, and zeros where no unit or piece is.
unsafe extern "system" fn read_intercepted(
    device: *const c_void,
    bar: HDV_PCI_BAR_SELECTOR,
    offset: u64,
    length: u64,
    value: *mut u8,
) -> HRESULT {
    if value.is_null() || length > 8 {
        return E_INVALIDARG;
    }
    // SAFETY: the context the device was made with.
    let device = unsafe { context(device) };
    device.reached(bar);
    // SAFETY: HDV's buffer of `length` bytes.
    let out = unsafe { std::slice::from_raw_parts_mut(value, length as usize) };
    out.fill(0);
    if let Some((view, size)) = view_of(device, bar) {
        if offset.checked_add(length).is_some_and(|end| end <= size) {
            // SAFETY: inside the service's view of that section.
            unsafe { std::ptr::copy_nonoverlapping(view.add(offset as usize), value, out.len()) };
        }
    }
    S_OK
}

/// A guest write to a part of a bar HCS does not back (yet): the first unit's release slots go
/// to the service's view of its section; the table is the guest's to read only, and a write
/// where no unit or piece is goes nowhere.
unsafe extern "system" fn write_intercepted(
    device: *const c_void,
    bar: HDV_PCI_BAR_SELECTOR,
    offset: u64,
    length: u64,
    value: *const u8,
) -> HRESULT {
    if value.is_null() || length > 8 {
        return E_INVALIDARG;
    }
    // SAFETY: the context the device was made with.
    unsafe { context(device) }.reached(bar);
    if bar as usize == BAR_SLOTS
        && offset
            .checked_add(length)
            .is_some_and(|end| end <= UNIT_SLOT_BYTES)
    {
        // SAFETY: the context the device was made with; inside its view of the slots.
        unsafe {
            std::ptr::copy_nonoverlapping(
                value,
                context(device).slots.add(offset as usize),
                length as usize,
            )
        };
    }
    S_OK
}

static INTERFACE: HDV_PCI_DEVICE_INTERFACE = HDV_PCI_DEVICE_INTERFACE {
    Version: HdvPciDeviceInterfaceVersion1,
    Initialize: Some(on_initialize),
    Teardown: Some(on_teardown),
    SetConfiguration: Some(on_set_configuration),
    GetDetails: Some(on_get_details),
    Start: Some(on_start),
    Stop: Some(on_stop),
    ReadConfigSpace: Some(on_read_config),
    WriteConfigSpace: Some(on_write_config),
    ReadInterceptedMemory: Some(read_intercepted),
    WriteInterceptedMemory: Some(write_intercepted),
};

/// An HDV handle, which the API takes from any thread.
#[derive(Clone, Copy)]
struct HdvHandle(*mut c_void);

// SAFETY: HDV handles are used from any thread; the API orders calls on them.
unsafe impl Send for HdvHandle {}
// SAFETY: as above.
unsafe impl Sync for HdvHandle {}

/// The bytes of graphics memory each user's VM has backed now, by user SID: what the memory
/// report counts as the pieces' commit.
fn backed_registry() -> &'static Mutex<HashMap<String, Arc<AtomicU64>>> {
    static BACKED: OnceLock<Mutex<HashMap<String, Arc<AtomicU64>>>> = OnceLock::new();
    BACKED.get_or_init(Default::default)
}

/// The graphics memory the VM of `user_sid` has backed now, in bytes: every piece's section is
/// committed whole, so this is their commit too.
pub fn backed_bytes(user_sid: &str) -> u64 {
    backed_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(user_sid)
        .map_or(0, |bytes| bytes.load(Ordering::Relaxed))
}

/// A section handle `GraphicsDevice` holds for as long as the device lives.
#[derive(Clone, Copy)]
struct SectionHandle(HANDLE);

// SAFETY: a kernel handle, used from any thread; its owner outlives every use (the device is
// closed first).
unsafe impl Send for SectionHandle {}

/// What makes, places and drops the device's ranges: a section for each piece of the data window
/// and each unit of the table past the first, put into the device's bars while the guest has
/// its memory space on.
pub struct HdvPieces {
    api: &'static Api,
    device: HdvHandle,
    user_sid: String,
    sddl: String,
    id: u64,
    sections: HashMap<u64, Section>,
    /// The units of the table past the first, by unit.
    table: HashMap<u64, Section>,
    /// The first unit's section, which [`GraphicsDevice`] holds.
    first_unit: SectionHandle,
    backed: Arc<AtomicU64>,
    /// Cleared once the first unit is in the bars, which ends the trace of configuration
    /// writes (see `DeviceContext::trace`).
    trace: Arc<AtomicBool>,
    /// Set once the device is torn down: a request that comes after is refused.
    closed: bool,
    /// Set once the VM has exited: its ranges went with it, so none is taken out.
    vm_gone: bool,
}

impl HdvPieces {
    /// Makes a section of `length` bytes named `name`, saying why when it cannot.
    fn section(&self, name: &str, length: u64) -> Result<Section, PieceRefusal> {
        create_section(name, &self.sddl, length).map_err(|error| match error.raw_os_error() {
            Some(code) if COMMIT_ERRORS.contains(&code) => {
                PieceRefusal::CommitRefused(error.to_string())
            }
            _ => PieceRefusal::Failed(format!("the section could not be made ({error})")),
        })
    }

    /// Backs `pages` pages of bar `bar` from page `at` with `section` from its page `from`.
    fn back(
        &self,
        bar: usize,
        at: u64,
        pages: u64,
        flags: HDV_MMIO_MAPPING_FLAGS,
        section: HANDLE,
        from: u64,
    ) -> Result<(), String> {
        // SAFETY: a live device and section; the range lies in the bar (the core checked it
        // against the window and the most units the table may grow to), and nothing is placed
        // there now (the core never places a range twice or over another).
        let hresult = unsafe {
            (self.api.create_section_backed_mmio_range)(
                self.device.0,
                bar as HDV_PCI_BAR_SELECTOR,
                at,
                pages,
                flags,
                section,
                from,
            )
        };
        if hresult < 0 {
            return Err(format!(
                "HCS did not back bar {bar} at page {at:#x} ({:#010x})",
                hresult as u32
            ));
        }
        Ok(())
    }

    /// Takes the range at page `at` out of bar `bar`. False when HCS would not.
    fn take_back(&self, bar: usize, at: u64) -> bool {
        // SAFETY: a range `back` placed in the device's bar.
        let hresult = unsafe {
            (self.api.destroy_section_backed_mmio_range)(
                self.device.0,
                bar as HDV_PCI_BAR_SELECTOR,
                at,
            )
        };
        if hresult < 0 {
            eprintln!(
                "graphics memory ({}): HCS did not take the range at page {at:#x} out of bar {bar} \
                 ({:#010x}); its memory stays until the VM stops",
                self.user_sid, hresult as u32
            );
            return false;
        }
        true
    }

    /// Places a unit's two parts: its table part at `table_at` of the table's bar (read only to
    /// the guest), its slots part at `slots_at` of the slots' bar.
    fn back_unit(&self, section: HANDLE, table_at: u64, slots_at: u64) -> Result<(), String> {
        self.back(
            BAR_GRANTS,
            table_at / PAGE,
            UNIT_TABLE_BYTES / PAGE,
            HdvMmioMappingFlagNone,
            section,
            0,
        )?;
        if let Err(why) = self.back(
            BAR_SLOTS,
            slots_at / PAGE,
            UNIT_SLOT_BYTES / PAGE,
            HdvMmioMappingFlagWriteable,
            section,
            UNIT_TABLE_BYTES / PAGE,
        ) {
            self.take_back(BAR_GRANTS, table_at / PAGE);
            return Err(why);
        }
        Ok(())
    }

    /// Takes a unit's two parts out of the bars. False when either stays.
    fn take_back_unit(&self, table_at: u64, slots_at: u64) -> bool {
        let table = self.take_back(BAR_GRANTS, table_at / PAGE);
        let slots = self.take_back(BAR_SLOTS, slots_at / PAGE);
        table && slots
    }
}

impl PieceMapper for HdvPieces {
    fn map(&mut self, offset: u64, length: u64) -> Result<String, PieceRefusal> {
        if self.closed {
            return Err(PieceRefusal::NoWindow);
        }
        let name = piece_section_name(&self.user_sid, self.id, offset);
        let section = self.section(&name, length)?;
        self.sections.insert(offset, section);
        self.backed.fetch_add(length, Ordering::Relaxed);
        Ok(name)
    }

    fn unmap(&mut self, offset: u64, length: u64) {
        // The VM no longer shows it; with the renderer's view gone too, the section's pages and
        // commit go back as its last handle closes here.
        if self.sections.remove(&offset).is_some() {
            self.backed.fetch_sub(length, Ordering::Relaxed);
        }
    }

    fn map_table(&mut self, unit: u64) -> Result<String, PieceRefusal> {
        if self.closed {
            return Err(PieceRefusal::NoWindow);
        }
        let name = table_unit_section_name(&self.user_sid, self.id, unit);
        let section = self.section(&name, TABLE_UNIT_BYTES)?;
        self.table.insert(unit, section);
        self.backed.fetch_add(TABLE_UNIT_BYTES, Ordering::Relaxed);
        Ok(name)
    }

    fn unmap_table(&mut self, unit: u64) {
        // With the renderer's views gone too, the section's pages and commit go back here.
        if self.table.remove(&unit).is_some() {
            self.backed.fetch_sub(TABLE_UNIT_BYTES, Ordering::Relaxed);
        }
    }

    fn place(&mut self, range: BarRange) -> Result<(), String> {
        if self.closed || self.vm_gone {
            return Err("the device is gone".into());
        }
        match range {
            BarRange::FirstUnit => {
                self.back_unit(self.first_unit.0, 0, 0)?;
                self.trace.store(false, Ordering::Release);
                eprintln!(
                    "graphics memory ({}): the first unit of the grants table and the release \
                     slots is in the device's bars 0 and 2; the guest reads and writes it as \
                     memory",
                    self.user_sid
                );
                Ok(())
            }
            BarRange::TableUnit(unit) => {
                let section = self
                    .table
                    .get(&unit)
                    .ok_or_else(|| format!("unit {unit} of the table has no memory"))?
                    .raw();
                self.back_unit(section, unit * UNIT_TABLE_BYTES, unit * UNIT_SLOT_BYTES)
            }
            BarRange::Piece { offset, length } => {
                let section = self
                    .sections
                    .get(&offset)
                    .ok_or_else(|| format!("the piece at {offset:#x} has no memory"))?
                    .raw();
                self.back(
                    BAR_DATA,
                    offset / PAGE,
                    length / PAGE,
                    HdvMmioMappingFlagWriteable,
                    section,
                    0,
                )
            }
        }
    }

    fn unplace(&mut self, range: BarRange) -> bool {
        if self.vm_gone {
            return true;
        }
        match range {
            BarRange::FirstUnit => self.take_back_unit(0, 0),
            BarRange::TableUnit(unit) => {
                self.take_back_unit(unit * UNIT_TABLE_BYTES, unit * UNIT_SLOT_BYTES)
            }
            BarRange::Piece { offset, .. } => self.take_back(BAR_DATA, offset / PAGE),
        }
    }
}

/// The device of one running VM, and the pieces of its data window. Dropping it drops every
/// piece and tears the device down.
pub struct GraphicsDevice {
    api: &'static Api,
    host: HdvHandle,
    sections: GraphicsSections,
    pieces: Arc<Mutex<GraphicsPieces<HdvPieces>>>,
    user_sid: String,
    _context: Box<DeviceContext>,
}

impl GraphicsDevice {
    /// Registers the service as the host of the VM `system`'s emulated devices and creates the
    /// graphics memory device, whose table and slots are `sections`. Between creating the VM
    /// and starting it; fails when the Windows build has no HDV or refuses it, and the boot then
    /// goes without graphics memory. Nothing is in the device's bars until the guest turns its
    /// memory space on and the renderer asks for memory.
    pub fn create(
        system: &crate::hcs::ComputeSystem,
        sections: GraphicsSections,
        window: DataWindow,
        user_sid: &str,
        sddl: &str,
    ) -> Result<GraphicsDevice, String> {
        let api = api()?;
        let mut host: *mut c_void = std::ptr::null_mut();
        // SAFETY: a created, not yet started compute system and an out pointer.
        let hresult = unsafe {
            match api.initialize_device_host_ex {
                Some(initialize) => initialize(system.raw_handle(), DEVICE_HOST_FLAGS, &mut host),
                None => (api.initialize_device_host)(system.raw_handle(), &mut host),
            }
        };
        if hresult < 0 || host.is_null() {
            // What decides access, read now that it was refused: which of HDV's steps was
            // reached, and the integrity of both sides (see `crate::com_security`).
            let why = if hresult == E_ACCESSDENIED {
                match system.runtime_id(std::time::Duration::from_secs(30)) {
                    Ok(vm) => format!(": {}", crate::com_security::worker_access(&vm)),
                    Err(e) => format!(": the VM's ID could not be read to say why ({e})"),
                }
            } else {
                String::new()
            };
            return Err(format!(
                "HCS would not let the service host the VM's devices ({:#010x}){why}",
                hresult as u32,
            ));
        }
        let trace = Arc::new(AtomicBool::new(true));
        let context = Box::new(DeviceContext {
            config: Mutex::new(ConfigSpace::new(&window)),
            grants: sections.grants_view(),
            slots: sections.slots_view(),
            pieces: OnceLock::new(),
            decoding: AtomicBool::new(false),
            trace: trace.clone(),
            user_sid: user_sid.to_string(),
        });
        let class = guid(crate::graphics_region::EMULATOR_ID);
        let instance = guid(crate::graphics_region::INSTANCE_ID);
        let mut device: *mut c_void = std::ptr::null_mut();
        // SAFETY: a live device host; the interface is static and the context lives until the
        // host is torn down (drop).
        let hresult = unsafe {
            (api.create_device_instance)(
                host,
                HdvDeviceTypePCI,
                &class,
                &instance,
                (&INTERFACE as *const HDV_PCI_DEVICE_INTERFACE).cast(),
                (&*context as *const DeviceContext).cast(),
                &mut device,
            )
        };
        if hresult < 0 || device.is_null() {
            // SAFETY: the host made above.
            unsafe { (api.teardown_device_host)(host) };
            return Err(format!(
                "HDV would not create the graphics memory device ({:#010x})",
                hresult as u32
            ));
        }
        let backed = Arc::new(AtomicU64::new(0));
        backed_registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(user_sid.to_string(), backed.clone());
        // The guest has not seen the device yet, so its memory space is off.
        let pieces = Arc::new(Mutex::new(GraphicsPieces::with_decoding(
            window,
            HdvPieces {
                api,
                device: HdvHandle(device),
                user_sid: user_sid.to_string(),
                sddl: sddl.to_string(),
                id: sections.id,
                sections: HashMap::new(),
                table: HashMap::new(),
                first_unit: SectionHandle(sections.first_unit.raw()),
                backed,
                trace,
                closed: false,
                vm_gone: false,
            },
            false,
        )));
        // Before the VM starts, so the first callback that needs them finds them.
        let _ = context.pieces.set(pieces.clone());
        Ok(GraphicsDevice {
            api,
            host: HdvHandle(host),
            sections,
            pieces,
            user_sid: user_sid.to_string(),
            _context: context,
        })
    }

    /// The VM has exited: its ranges went with it, so tearing the device down asks its worker,
    /// which is gone or going, to take none of them out.
    pub fn vm_ended(&mut self) {
        self.pieces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mapper_mut()
            .vm_gone = true;
    }

    /// The window's pieces, as the local API reaches them.
    pub fn host(&self) -> Arc<dyn dsa_host_core::graphics_memory::GraphicsMemoryHost> {
        self.pieces.clone()
    }

    /// The table's id, which changes with each boot.
    pub fn id(&self) -> u64 {
        self.sections.id
    }
}

impl Drop for GraphicsDevice {
    fn drop(&mut self) {
        {
            let mut pieces = self.pieces.lock().unwrap_or_else(|e| e.into_inner());
            // Every range leaves the bars, the first unit's too, before its section can go.
            pieces.clear();
            pieces.mapper_mut().closed = true;
        }
        // SAFETY: the host made in create; no callback runs after it returns, so the context
        // and the views may go after it.
        unsafe { (self.api.teardown_device_host)(self.host.0) };
        backed_registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.user_sid);
    }
}
