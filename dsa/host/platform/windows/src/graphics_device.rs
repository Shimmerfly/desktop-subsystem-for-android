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
//! Once the VM runs, the service backs the first unit of the table's and the slots' bars with
//! its section (`HdvCreateSectionBackedMmioRange`), so the guest reads and writes it as memory.
//! Until then a guest access traps into the device ([`read_intercepted`],
//! [`write_intercepted`]) and is served from the service's own view of the same section, so
//! nothing the guest does early is lost. Each further unit is a section of its own, mapped
//! into both bars when the renderer finds every entry in use and unmapped when none of its
//! entries is; a part of those bars no unit backs reads as zeros and writes nowhere, and the
//! guest reads no entry past the count in the table's header. The data window starts empty: each piece the renderer asks for is a section
//! of its own, mapped into the window while the VM runs and unmapped when the guest has let go
//! of it, which gives its pages and its commit back to the host. An access to a part of the
//! window no piece backs reads as zeros and writes nowhere; the guest kernel maps only granted
//! pieces, so it makes none.
//!
//! Nothing here runs on a timer: the device acts on the guest's configuration accesses, and the
//! pieces change only on the renderer's requests.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use dsa_host_core::graphics_memory::{
    ConfigSpace, DataWindow, GraphicsPieces, PieceMapper, PieceRefusal, BAR_DATA, BAR_GRANTS,
    BAR_SLOTS, PCI_CLASS, PCI_DEVICE_ID, PCI_SUBCLASS, PCI_SUBSYSTEM_ID, PCI_SUBSYSTEM_VENDOR_ID,
    PCI_VENDOR_ID, TABLE_UNIT_BYTES, UNIT_SLOT_BYTES, UNIT_TABLE_BYTES,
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

unsafe extern "system" fn on_write_config(
    device: *const c_void,
    offset: u32,
    value: u32,
) -> HRESULT {
    // SAFETY: the context the device was made with.
    unsafe { context(device) }
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .write(offset & !3, value);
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
    // SAFETY: HDV's buffer of `length` bytes.
    let out = unsafe { std::slice::from_raw_parts_mut(value, length as usize) };
    out.fill(0);
    // SAFETY: the context the device was made with.
    if let Some((view, size)) = view_of(unsafe { context(device) }, bar) {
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

/// What backs and drops the pieces of the data window: a section each, mapped into the
/// device's data bar.
pub struct HdvPieces {
    api: &'static Api,
    device: HdvHandle,
    user_sid: String,
    sddl: String,
    id: u64,
    sections: HashMap<u64, Section>,
    /// The units of the table past the first, by unit.
    table: HashMap<u64, Section>,
    backed: Arc<AtomicU64>,
    /// Set once the device is torn down: a request that comes after is refused.
    closed: bool,
}

impl PieceMapper for HdvPieces {
    fn map(&mut self, offset: u64, length: u64) -> Result<String, PieceRefusal> {
        if self.closed {
            return Err(PieceRefusal::NoWindow);
        }
        let name = piece_section_name(&self.user_sid, self.id, offset);
        let section = create_section(&name, &self.sddl, length).map_err(|error| {
            match error.raw_os_error() {
                Some(code) if COMMIT_ERRORS.contains(&code) => {
                    PieceRefusal::CommitRefused(error.to_string())
                }
                _ => PieceRefusal::Failed(format!("the section could not be made ({error})")),
            }
        })?;
        // SAFETY: a live device and section; the range lies in the data bar (the caller checked
        // it against the window).
        let hresult = unsafe {
            (self.api.create_section_backed_mmio_range)(
                self.device.0,
                BAR_DATA as HDV_PCI_BAR_SELECTOR,
                offset / PAGE,
                length / PAGE,
                HdvMmioMappingFlagWriteable,
                section.raw(),
                0,
            )
        };
        if hresult < 0 {
            return Err(PieceRefusal::Failed(format!(
                "HCS did not map it into the VM ({:#010x})",
                hresult as u32
            )));
        }
        self.sections.insert(offset, section);
        self.backed.fetch_add(length, Ordering::Relaxed);
        Ok(name)
    }

    fn unmap(&mut self, offset: u64, length: u64) {
        // SAFETY: a range this mapper mapped into the device's data bar.
        let hresult = unsafe {
            (self.api.destroy_section_backed_mmio_range)(
                self.device.0,
                BAR_DATA as HDV_PCI_BAR_SELECTOR,
                offset / PAGE,
            )
        };
        if hresult < 0 {
            eprintln!(
                "graphics memory: HCS did not unmap the piece at {offset:#x} from the VM \
                 ({:#010x}); its memory stays until the VM stops",
                hresult as u32
            );
            return;
        }
        // The VM no longer maps it; with the renderer's view gone too, the section's pages and
        // commit go back as its last handle closes here.
        self.sections.remove(&offset);
        self.backed.fetch_sub(length, Ordering::Relaxed);
    }

    fn map_table(&mut self, unit: u64) -> Result<String, PieceRefusal> {
        if self.closed {
            return Err(PieceRefusal::NoWindow);
        }
        let name = table_unit_section_name(&self.user_sid, self.id, unit);
        let section = create_section(&name, &self.sddl, TABLE_UNIT_BYTES).map_err(|error| {
            match error.raw_os_error() {
                Some(code) if COMMIT_ERRORS.contains(&code) => {
                    PieceRefusal::CommitRefused(error.to_string())
                }
                _ => PieceRefusal::Failed(format!("the section could not be made ({error})")),
            }
        })?;
        // SAFETY: a live device and section; the unit lies inside both bars (the caller checked
        // it against the most units the table may grow to). The table's part is read only to
        // the guest.
        let table = unsafe {
            (self.api.create_section_backed_mmio_range)(
                self.device.0,
                BAR_GRANTS as HDV_PCI_BAR_SELECTOR,
                unit * UNIT_TABLE_BYTES / PAGE,
                UNIT_TABLE_BYTES / PAGE,
                HdvMmioMappingFlagNone,
                section.raw(),
                0,
            )
        };
        if table < 0 {
            return Err(PieceRefusal::Failed(format!(
                "HCS did not map the table's unit into the VM ({:#010x})",
                table as u32
            )));
        }
        // SAFETY: as above, the slots' part of the same section into the slots' bar.
        let slots = unsafe {
            (self.api.create_section_backed_mmio_range)(
                self.device.0,
                BAR_SLOTS as HDV_PCI_BAR_SELECTOR,
                unit * UNIT_SLOT_BYTES / PAGE,
                UNIT_SLOT_BYTES / PAGE,
                HdvMmioMappingFlagWriteable,
                section.raw(),
                UNIT_TABLE_BYTES / PAGE,
            )
        };
        if slots < 0 {
            // SAFETY: the range mapped just above.
            unsafe {
                (self.api.destroy_section_backed_mmio_range)(
                    self.device.0,
                    BAR_GRANTS as HDV_PCI_BAR_SELECTOR,
                    unit * UNIT_TABLE_BYTES / PAGE,
                )
            };
            return Err(PieceRefusal::Failed(format!(
                "HCS did not map the slots' unit into the VM ({:#010x})",
                slots as u32
            )));
        }
        self.table.insert(unit, section);
        self.backed.fetch_add(TABLE_UNIT_BYTES, Ordering::Relaxed);
        Ok(name)
    }

    fn unmap_table(&mut self, unit: u64) {
        let mut unmapped = true;
        for (bar, at) in [
            (BAR_GRANTS, unit * UNIT_TABLE_BYTES),
            (BAR_SLOTS, unit * UNIT_SLOT_BYTES),
        ] {
            // SAFETY: ranges map_table mapped into the device's bars.
            let hresult = unsafe {
                (self.api.destroy_section_backed_mmio_range)(
                    self.device.0,
                    bar as HDV_PCI_BAR_SELECTOR,
                    at / PAGE,
                )
            };
            if hresult < 0 {
                unmapped = false;
                eprintln!(
                    "graphics memory: HCS did not unmap unit {unit} of the table from bar {bar} \
                     ({:#010x}); its memory stays until the VM stops",
                    hresult as u32
                );
            }
        }
        if !unmapped {
            return;
        }
        // With the renderer's views gone too, the section's pages and commit go back here.
        self.table.remove(&unit);
        self.backed.fetch_sub(TABLE_UNIT_BYTES, Ordering::Relaxed);
    }
}

/// The device of one running VM, and the pieces of its data window. Dropping it drops every
/// piece and tears the device down.
pub struct GraphicsDevice {
    api: &'static Api,
    host: HdvHandle,
    device: HdvHandle,
    sections: GraphicsSections,
    pieces: Arc<Mutex<GraphicsPieces<HdvPieces>>>,
    fixed_mapped: bool,
    user_sid: String,
    _context: Box<DeviceContext>,
}

impl GraphicsDevice {
    /// Registers the service as the host of the VM `system`'s emulated devices and creates the
    /// graphics memory device, whose table and slots are `sections`. Between creating the VM
    /// and starting it; fails when the Windows build has no HDV or refuses it, and the boot then
    /// goes without graphics memory.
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
        let context = Box::new(DeviceContext {
            config: Mutex::new(ConfigSpace::new(&window)),
            grants: sections.grants_view(),
            slots: sections.slots_view(),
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
        let pieces = GraphicsPieces::new(
            window,
            HdvPieces {
                api,
                device: HdvHandle(device),
                user_sid: user_sid.to_string(),
                sddl: sddl.to_string(),
                id: sections.id,
                sections: HashMap::new(),
                table: HashMap::new(),
                backed,
                closed: false,
            },
        );
        Ok(GraphicsDevice {
            api,
            host: HdvHandle(host),
            device: HdvHandle(device),
            sections,
            pieces: Arc::new(Mutex::new(pieces)),
            fixed_mapped: false,
            user_sid: user_sid.to_string(),
            _context: context,
        })
    }

    /// Once the VM runs: backs the first unit of the table's bar (read only to the guest) and
    /// of the slots' bar with its section, so the guest's accesses no longer trap into the
    /// device. A failure leaves them served through the device's callbacks, which is slower and
    /// works the same.
    pub fn map_fixed_bars(&mut self) {
        let ranges = [
            (BAR_GRANTS, UNIT_TABLE_BYTES, HdvMmioMappingFlagNone, 0),
            (
                BAR_SLOTS,
                UNIT_SLOT_BYTES,
                HdvMmioMappingFlagWriteable,
                UNIT_TABLE_BYTES,
            ),
        ];
        let mut mapped = true;
        for (bar, length, flags, section_offset) in ranges {
            // SAFETY: a live device and section, the unit's part into the start of its bar.
            let hresult = unsafe {
                (self.api.create_section_backed_mmio_range)(
                    self.device.0,
                    bar as HDV_PCI_BAR_SELECTOR,
                    0,
                    length / PAGE,
                    flags,
                    self.sections.first_unit.raw(),
                    section_offset / PAGE,
                )
            };
            if hresult < 0 {
                mapped = false;
                eprintln!(
                    "graphics memory: HCS did not back bar {bar} of the device with its section \
                     ({:#010x}); the guest reaches it through the device instead",
                    hresult as u32
                );
            }
        }
        self.fixed_mapped = mapped;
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
            pieces.clear();
            pieces.mapper_mut().closed = true;
        }
        if self.fixed_mapped {
            for bar in [BAR_GRANTS, BAR_SLOTS] {
                // SAFETY: ranges mapped by map_fixed_bars.
                unsafe {
                    (self.api.destroy_section_backed_mmio_range)(
                        self.device.0,
                        bar as HDV_PCI_BAR_SELECTOR,
                        0,
                    )
                };
            }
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
