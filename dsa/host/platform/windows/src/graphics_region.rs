//! The graphics memory the Android VM shares with the renderer (`dsa_host_core::graphics_memory`):
//! Vulkan host-visible memory and gralloc buffers' staging copies, which then cross no socket.
//!
//! The VM gets it as a PCI device the service emulates (`crate::graphics_device`), with three
//! bars: the grants table, which the guest may only read, the release slots, which it writes,
//! and the data window. The table and the slots grow and shrink by units of 8192 entries, each
//! unit one section that holds its part of the table and then its part of the slots. The
//! service makes the first unit's section, which holds the table's header, when it makes the
//! VM, and names the device in the VM's document (`Devices.FlexibleIov`). The renderer asks for
//! the next unit (`GrowGraphicsTable`) when every entry is in use and lets the last go
//! (`ShrinkGraphicsTable`) once none of its entries is, as it does with the data window's
//! pieces. The data window
//! is a range of guest physical addresses that nothing backs at first. Each time the renderer
//! grants a guest process memory, it asks the service (the local API's `GrowGraphicsMemory`)
//! for a piece of the window: the service makes a page-file backed section of exactly that
//! size, committed whole, and maps it into the window while the VM runs
//! (`HdvCreateSectionBackedMmioRange`). The renderer opens the same section by name, maps it at
//! the same offset of its own reservation of the window, and imports it into Vulkan. When the
//! guest has let go of the grant, the renderer unmaps it and asks the service to drop it
//! (`ShrinkGraphicsMemory`): the service unmaps it from the window
//! (`HdvDestroySectionBackedMmioRange`) and closes it, and with the last handle and view gone
//! Windows gives back both its pages and its commit, while the VM keeps running.
//!
//! That is the reason for a section per piece: Windows never decommits a page of a page-file
//! backed section while the section is open (`VirtualFree` with `MEM_DECOMMIT` refuses a view
//! of one), so a single section, as the VM's shared memory regions are, would keep the commit
//! of everything it ever held until the VM stopped. A shared memory region of the VM's document
//! cannot be added while the VM runs either, so the window is a device bar, where HCS maps and
//! unmaps sections at run time.
//!
//! When the device cannot start (a Windows build without the device virtualization API, or one
//! that refuses the service as its host), the memory goes the way it went before the device:
//! two shared memory regions of a fixed size in the VM's document
//! ([`GraphicsRegion::in_fixed_regions`]), the grants table and the data region, whose first
//! bytes are the release slots. Both only reserve their size. The service tells the guest where
//! they are on the control channel, and the renderer, which finds the slots named in the table's
//! header, commits each grant's pages in its view before it writes the grant's key and zeroes and
//! gives them back once the guest lets go; the commit stays until the VM stops, as it did then.
//! Only when those regions cannot be made either is host-visible memory copied through the
//! graphics stream.
//!
//! The fixed regions have names of their own, apart from the device's first unit, and the data
//! region's name ends in its size, which the table's header gives: a section a renderer still
//! holds from a boot of the other layout, or of another size, never blocks the regions this boot
//! needs. The renderer notices a new boot by the id in the header of the table it holds, so the
//! service clears the header of the other layout's table when it makes a boot's
//! ([`GraphicsSections::create`], [`FixedGraphicsSections::create`]): the renderer then opens
//! again and finds the layout this boot has.
//!
//! The sections admit SYSTEM, the VM worker processes (S-1-5-83-0) and the user the VM belongs
//! to, whose renderer maps them; their names carry that user's SID and the boot's id, so each
//! user's VM has its own, and no piece of a boot before is ever taken for one of this boot.
//!
//! What this module decides (the names, the document's entries) is tested on every platform;
//! making and mapping the sections is Windows only.

use crate::picture_region::hcs_section_name;
use dsa_host_core::graphics_memory::{self, DataWindow, FixedRegions};
use serde_json::{json, Value};

/// The name of the section of the grants table's first unit (the header, then the first
/// entries, then their release slots) for the VM of the user `user_sid`, in the global
/// namespace: the service runs in session 0 and the renderer in the user's session.
pub fn grants_section_name(user_sid: &str) -> String {
    GraphicsSectionNames::for_user(user_sid).device_grants
}

/// The name of the section that backs the unit `unit` of the grants table past the first, for
/// the boot `id` of the VM of the user `user_sid`.
pub fn table_unit_section_name(user_sid: &str, id: u64, unit: u64) -> String {
    format!(r"Global\DSA-GraphicsTable-{user_sid}-{id:016x}-{unit:x}")
}

/// The name of the section that backs the piece at `offset` of the window, for the boot `id` of
/// the VM of the user `user_sid`.
pub fn piece_section_name(user_sid: &str, id: u64, offset: u64) -> String {
    format!(r"Global\DSA-GraphicsPiece-{user_sid}-{id:016x}-{offset:x}")
}

/// The class of the emulated device, which the VM's document names (`EmulatorId`) and the
/// device host registers.
pub const EMULATOR_ID: &str = "8e3b5c1d-4a72-4f0e-9d16-2b7c5e0a9f41";

/// The device's instance, the key of its `Devices.FlexibleIov` entry.
pub const INSTANCE_ID: &str = "d5a64447-6d2c-4b8e-a1f3-7e0b9c2d5f18";

/// The grants section's name, when the graphics memory goes through fixed shared memory regions
/// ([`GraphicsRegion::in_fixed_regions`]), for the VM of the user `user_sid`: never the device's
/// first unit's ([`grants_section_name`]), so neither layout's section blocks the other's.
pub fn fixed_grants_section_name(user_sid: &str) -> String {
    GraphicsSectionNames::for_user(user_sid).fixed_grants
}

/// The data section's name, when the graphics memory goes through fixed shared memory regions
/// ([`GraphicsRegion::in_fixed_regions`]) of `data_bytes`, for the VM of the user `user_sid`.
pub fn data_section_name(user_sid: &str, data_bytes: u64) -> String {
    GraphicsSectionNames::for_user(user_sid).data(data_bytes)
}

/// The names of the sections whose names stay the same across a user's boots: the device's
/// first unit of the grants table, the fixed grants region, and the start of the fixed data
/// region's name, which ends in its size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsSectionNames {
    pub device_grants: String,
    pub fixed_grants: String,
    pub data_prefix: String,
}

impl GraphicsSectionNames {
    /// The names for the VM of the user `user_sid`, in the global namespace: the service runs
    /// in session 0 and the renderer in the user's session.
    pub fn for_user(user_sid: &str) -> GraphicsSectionNames {
        GraphicsSectionNames::under(r"Global\DSA-Graphics", user_sid)
    }

    /// The names that start with `prefix` for the user `user_sid`.
    pub fn under(prefix: &str, user_sid: &str) -> GraphicsSectionNames {
        GraphicsSectionNames {
            device_grants: format!("{prefix}Grants-{user_sid}"),
            fixed_grants: format!("{prefix}FixedGrants-{user_sid}"),
            data_prefix: format!("{prefix}Memory-{user_sid}"),
        }
    }

    /// The fixed data region's name for a region of `data_bytes`.
    pub fn data(&self, data_bytes: u64) -> String {
        format!("{}-{data_bytes:x}", self.data_prefix)
    }
}

/// What a VM's graphics memory is: its window, and the names of its sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsRegion {
    pub names: GraphicsSectionNames,
    pub window: DataWindow,
    /// The user the VM belongs to, whose renderer opens the sections.
    pub user_sid: String,
    /// The sizes of the two shared memory regions it goes through instead of the device, when
    /// the device cannot start ([`GraphicsRegion::in_fixed_regions`]); `None` for the device.
    pub fixed: Option<FixedRegions>,
}

/// The graphics memory of the VM of `user_sid`, for a setting of `mb` MiB (`None`: no cap but
/// the host's memory, `host_memory_bytes`), or `None` when the setting turns it off (0) or the
/// VM has no user to name it after.
pub fn graphics_region(
    user_sid: Option<&str>,
    mb: Option<u64>,
    host_memory_bytes: u64,
) -> Option<GraphicsRegion> {
    let window = graphics_memory::data_window(mb, host_memory_bytes)?;
    let user = user_sid?;
    Some(GraphicsRegion {
        names: GraphicsSectionNames::for_user(user),
        window,
        user_sid: user.to_string(),
        fixed: None,
    })
}

impl GraphicsRegion {
    /// The same graphics memory through two shared memory regions of a fixed size instead of
    /// the device, for a VM whose host cannot host the device: the grants table, which the guest
    /// only reads, and the data region, which starts with the release slots
    /// (`dsa_host_core::graphics_memory::fixed_regions`). Both only reserve their size; each
    /// grant's pages are committed before the guest sees it, and given back when it lets go.
    pub fn in_fixed_regions(mut self) -> GraphicsRegion {
        self.fixed = Some(graphics_memory::fixed_regions(&self.window));
        self
    }

    /// Whether it goes through the device (`Devices.FlexibleIov`), not fixed regions.
    pub fn is_device(&self) -> bool {
        self.fixed.is_none()
    }

    /// The grants section's name: the device's first unit, or the fixed grants region.
    pub fn grants_section(&self) -> &str {
        if self.is_device() {
            &self.names.device_grants
        } else {
            &self.names.fixed_grants
        }
    }

    /// The data section's name, for fixed regions (its size is part of it).
    pub fn data_section(&self) -> String {
        self.names
            .data(self.fixed.map_or(0, |fixed| fixed.data_bytes))
    }

    /// The entries of the document's `Devices.SharedMemory.Regions` for fixed regions: the data
    /// region, which the guest writes, and the grants table, which it must not. Each section goes
    /// by its kernel object path, as HCS takes it. None for the device.
    pub fn to_hcs_regions(&self) -> Vec<Value> {
        let Some(fixed) = &self.fixed else {
            return Vec::new();
        };
        vec![
            json!({
                "SectionName": hcs_section_name(&self.data_section()),
                "StartOffset": 0,
                "Length": fixed.data_bytes,
                "AllowGuestWrite": true,
                "HiddenFromGuest": false,
            }),
            json!({
                "SectionName": hcs_section_name(self.grants_section()),
                "StartOffset": 0,
                "Length": fixed.grants_bytes,
                "AllowGuestWrite": false,
                "HiddenFromGuest": false,
            }),
        ]
    }

    /// The document's `Devices.FlexibleIov`: the emulated device, hosted by the service
    /// (`External`: in a process of its own, which calls `HdvInitializeDeviceHost` before the VM
    /// starts).
    pub fn to_flexible_iov(&self) -> Value {
        json!({
            INSTANCE_ID: {
                "EmulatorId": EMULATOR_ID,
                "HostingModel": "External",
            }
        })
    }

    /// The room the device's bars need in the VM's high MMIO window, in MiB; none for fixed
    /// regions, which HCS places after the VM's memory.
    pub fn high_mmio_gap_mb(&self) -> u64 {
        if self.is_device() {
            graphics_memory::high_mmio_gap_mb(&self.window)
        } else {
            0
        }
    }
}

/// The document's `Devices.SharedMemory` for the regions a VM has: the video pictures', the
/// graphics memory's when it goes through fixed regions, and the print documents'. `None` when
/// it has none.
pub fn shared_memory_device(
    pictures: Option<&crate::picture_region::PictureRegion>,
    graphics: Option<&GraphicsRegion>,
    print: Option<&crate::print_section::PrintRegion>,
) -> Option<Value> {
    let mut regions = Vec::new();
    if let Some(print) = print {
        regions.push(print.to_hcs_region());
    }
    if let Some(pictures) = pictures {
        if let Some(entries) = pictures.to_hcs()["Regions"].as_array() {
            regions.extend(entries.iter().cloned());
        }
    }
    if let Some(graphics) = graphics {
        regions.extend(graphics.to_hcs_regions());
    }
    (!regions.is_empty()).then(|| json!({ "Regions": regions }))
}

#[cfg(windows)]
pub use system::{
    create_section, fixed_data_section, FixedGraphicsSections, GraphicsSections,
    RendererGraphicsMemory, Section, SectionMemory,
};

#[cfg(windows)]
mod system {
    use std::collections::BTreeMap;
    use std::io;
    use std::sync::{Arc, Mutex};

    use dsa_host_core::graphics_memory::{
        table_slots, table_units_max, write_grants_header, DataWindow, FIXED_SLOT_BYTES,
        FIXED_TABLE_UNITS, GRANTS_ACK_BYTES_AT, GRANTS_DATA_LENGTH_AT, GRANTS_MAGIC,
        GRANT_ENTRY_BYTES, TABLE_UNIT_BYTES, UNIT_SLOT_BYTES, UNIT_TABLE_BYTES,
    };
    use dsa_host_core::video_slots::{new_region_id, SharedRegion};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, HANDLE, HLOCAL,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, MapViewOfFile3, OpenFileMappingW, UnmapViewOfFile,
        UnmapViewOfFile2, VirtualAlloc2, VirtualFree, FILE_MAP_READ, FILE_MAP_WRITE,
        MEMORY_MAPPED_VIEW_ADDRESS, MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER,
        MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, PAGE_READWRITE, SEC_COMMIT,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    use super::{GraphicsRegion, GraphicsSectionNames};
    use crate::picture_region::{scrub_open_section, PictureSection, SectionView};

    /// `VirtualFree`'s flag that joins adjacent placeholders into one (`winnt.h`), which
    /// windows-sys does not name.
    const MEM_COALESCE_PLACEHOLDERS: u32 = 0x0000_0001;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// A section handle, closed when dropped.
    pub struct Section(HANDLE);

    // SAFETY: a section handle may be used and closed from any thread.
    unsafe impl Send for Section {}
    // SAFETY: as above; nothing changes it after it is made.
    unsafe impl Sync for Section {}

    impl Section {
        pub fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for Section {
        fn drop(&mut self) {
            // SAFETY: closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Makes the page-file backed section `name` of `length` bytes that `sddl` admits,
    /// committed whole (`SEC_COMMIT`): the system's commit limit is charged for all of it now,
    /// and refuses it when it is reached (the error is then `ERROR_COMMITMENT_LIMIT` or
    /// `ERROR_NOT_ENOUGH_MEMORY`), and its pages read as zeros until written. A section of that
    /// name that is still open (a renderer kept a view of it) is refused rather than taken: its
    /// pages are not this boot's.
    pub fn create_section(name: &str, sddl: &str, length: u64) -> io::Result<Section> {
        let (section, existed) = create_or_open_section(name, sddl, length)?;
        if existed {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("a section named {name} is still open from before"),
            ));
        }
        Ok(section)
    }

    /// [`create_section`], taking a section of that name that is still open as it is, and
    /// saying so.
    fn create_or_open_section(name: &str, sddl: &str, length: u64) -> io::Result<(Section, bool)> {
        let sddl_w = wide(sddl);
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: a NUL-terminated SDDL string; the descriptor is freed below.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let name_w = wide(name);
        // SAFETY: valid attributes and a NUL-terminated name; a page file backed section.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                &attributes,
                PAGE_READWRITE | SEC_COMMIT,
                (length >> 32) as u32,
                length as u32,
                name_w.as_ptr(),
            )
        };
        let error = io::Error::last_os_error();
        // SAFETY: read straight after the call it describes.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(descriptor as HLOCAL) };
        if handle.is_null() {
            return Err(error);
        }
        Ok((Section(handle), existed))
    }

    /// This process's view of a whole section, unmapped when dropped.
    pub struct SectionMemory {
        base: *mut u8,
        len: usize,
    }

    // SAFETY: plain memory, whose bytes the table's and slots' protocol orders.
    unsafe impl Send for SectionMemory {}
    // SAFETY: as above.
    unsafe impl Sync for SectionMemory {}

    impl SectionMemory {
        fn map(section: &Section, length: u64) -> io::Result<SectionMemory> {
            // SAFETY: a live section handle at least `length` bytes long.
            let address = unsafe {
                MapViewOfFile(
                    section.0,
                    FILE_MAP_READ | FILE_MAP_WRITE,
                    0,
                    0,
                    length as usize,
                )
            };
            if address.Value.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(SectionMemory {
                base: address.Value.cast(),
                len: length as usize,
            })
        }

        pub fn as_ptr(&self) -> *mut u8 {
            self.base
        }

        pub fn len(&self) -> usize {
            self.len
        }

        pub fn is_empty(&self) -> bool {
            self.len == 0
        }
    }

    impl Drop for SectionMemory {
        fn drop(&mut self) {
            // SAFETY: unmapped once; nothing refers to it after.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.base.cast(),
                })
            };
        }
    }

    /// The section of the grants table's first unit the service makes for a VM, held for as
    /// long as the VM runs, with the service's own view of it: the device serves the guest's
    /// reads of the first unit's parts of its bars from it until HCS backs the bars with the
    /// section itself.
    pub struct GraphicsSections {
        pub first_unit: Section,
        pub view: SectionMemory,
        pub id: u64,
    }

    impl GraphicsSections {
        /// Makes the first unit's section of `region`, which `sddl` admits, committed whole
        /// (576 KiB, for as long as the VM runs), and writes the table's header with a new id.
        /// Fails, and the boot goes without graphics memory, when the system will not commit
        /// it.
        pub fn create(region: &GraphicsRegion, sddl: &str) -> io::Result<GraphicsSections> {
            // The renderer keeps the views of the boots before for as long as it runs, so the
            // first unit of the last boot's table is still open when Android starts again. It
            // is taken as it is, as the shared memory regions are: cleared whole, then given the
            // new boot's header, so no entry or slot of that boot reaches this one, and the
            // renderer finds the new id and takes the table over.
            let stale_data = fixed_data_section(&region.names);
            let (first_unit, existed) =
                create_or_open_section(&region.names.device_grants, sddl, TABLE_UNIT_BYTES)?;
            let view = SectionMemory::map(&first_unit, TABLE_UNIT_BYTES)?;
            if existed {
                // SAFETY: the whole view, committed (a section of this name is committed at
                // least this far in either layout); the VM it was made for is gone.
                unsafe { std::ptr::write_bytes(view.as_ptr(), 0, view.len()) };
            }
            let id = new_region_id();
            // SAFETY: the table's part of the view, committed; nothing else maps it yet.
            let table =
                unsafe { std::slice::from_raw_parts_mut(view.as_ptr(), UNIT_TABLE_BYTES as usize) };
            if !write_grants_header(table, id, region.window.window_bytes, 0) {
                return Err(io::Error::other(
                    "the graphics grants section has no room for its header",
                ));
            }
            // A renderer that still holds fixed regions of a boot before watches their table's
            // header: cleared, it opens again and finds this boot's table.
            retire(&region.names.fixed_grants);
            if let Some(data) = stale_data {
                retire(&data);
            }
            Ok(GraphicsSections {
                first_unit,
                view,
                id,
            })
        }

        /// The service's view of the first unit's part of the table.
        pub fn grants_view(&self) -> *mut u8 {
            self.view.as_ptr()
        }

        /// The service's view of the first unit's part of the release slots.
        pub fn slots_view(&self) -> *mut u8 {
            // SAFETY: inside the view, which is a whole unit.
            unsafe { self.view.as_ptr().add(UNIT_TABLE_BYTES as usize) }
        }
    }

    /// The two sections the service makes for a VM whose graphics memory goes through fixed
    /// shared memory regions ([`super::GraphicsRegion::in_fixed_regions`]), held for as long as
    /// the VM runs.
    pub struct FixedGraphicsSections {
        _grants: PictureSection,
        _data: PictureSection,
        pub id: u64,
        /// The data window the regions were made for, whose cap the renderer keeps to in them.
        pub window: DataWindow,
    }

    impl FixedGraphicsSections {
        /// Makes both sections of `region`, which `sddl` admits and which only reserve their
        /// size, commits what the guest and the renderer read from the start (the table's units
        /// and the release slots at the start of the data region), and writes the table's header
        /// with a new id, naming the slots' bytes. A section a renderer still holds from a boot
        /// before is taken as it is: its committed pages are zeroed and given back first, so no
        /// grant or byte of that boot reaches this one. The names are the fixed regions' own and
        /// the data region's carries its size, so neither the device's first unit nor a data
        /// region of another size that a renderer still holds is in the way; those are cleared
        /// and their pages given back, and the renderer that holds them opens this boot's.
        /// Fails, and the boot goes without them, only when the system will not commit those
        /// pages.
        pub fn create(region: &GraphicsRegion, sddl: &str) -> io::Result<FixedGraphicsSections> {
            let fixed = region
                .fixed
                .ok_or_else(|| io::Error::other("the graphics memory is not in fixed regions"))?;
            // Read before the grants section is taken for this boot, which clears its header.
            let stale_data = fixed_data_section(&region.names);
            let data_name = region.data_section();
            let data = PictureSection::create_committing(
                &data_name,
                sddl,
                fixed.data_bytes,
                FIXED_SLOT_BYTES as usize,
                &mut |_, _| true,
            )?;
            let grants = PictureSection::create_committing(
                &region.names.fixed_grants,
                sddl,
                fixed.grants_bytes,
                fixed.table_bytes as usize,
                &mut |table, id| write_grants_header(table, id, fixed.data_bytes, FIXED_SLOT_BYTES),
            )?;
            retire(&region.names.device_grants);
            if let Some(stale) = stale_data.filter(|stale| *stale != data_name) {
                retire(&stale);
            }
            Ok(FixedGraphicsSections {
                id: grants.id,
                _grants: grants,
                _data: data,
                window: region.window,
            })
        }
    }

    /// The name of the fixed data region the header of the fixed grants section of `names`
    /// names now, when such a section is open (the service's, or a renderer's of a boot before)
    /// and its header is one of fixed regions.
    pub fn fixed_data_section(names: &GraphicsSectionNames) -> Option<String> {
        let grants = SectionView::open(&names.fixed_grants).ok()?;
        let ack = header_field(grants.as_ptr(), grants.len(), GRANTS_ACK_BYTES_AT)?;
        let data_len = header_field(grants.as_ptr(), grants.len(), GRANTS_DATA_LENGTH_AT)?;
        (ack != 0 && data_len != 0).then(|| names.data(data_len))
    }

    /// Clears the section `name` of a boot before, when a renderer still holds it, and gives its
    /// pages back: with its header gone the renderer stops taking it for the running boot's. Its
    /// commit goes when the renderer lets go of its view. A section that cannot be cleared is
    /// logged; the renderer then keeps the old one until it starts again.
    fn retire(name: &str) {
        if let Err(why) = scrub_open_section(name) {
            eprintln!(
                "graphics memory: {name}, left from a boot before, could not be cleared ({why}); \
                 a renderer that holds it does not find this boot's graphics memory until it \
                 starts again"
            );
        }
    }

    /// The renderer's side of the graphics memory, as the service gives it: through the device,
    /// or through fixed regions.
    pub struct RendererGraphicsMemory {
        layout: Layout,
    }

    enum Layout {
        Device(DeviceViews),
        Fixed(FixedViews),
    }

    /// Its reservations of the grants table, of the release slots and of the whole data window,
    /// where each unit's and each piece's section is mapped at its own offset, so that an offset
    /// in a bar is the same offset from its reservation's start.
    struct DeviceViews {
        table: Mutex<Window>,
        slots: Mutex<Window>,
        window: Mutex<Window>,
    }

    /// Its views of the two fixed regions, mapped whole: the grants table and the data region,
    /// whose first bytes are the release slots. Each grant's pages are committed before the
    /// allocator writes its key, and zeroed and given back once the guest has let go of it; the
    /// grants committed now, by offset, are their lengths.
    struct FixedViews {
        grants: Arc<SectionView>,
        data: Arc<SectionView>,
        window_len: u64,
        slots_len: u64,
        committed: Mutex<BTreeMap<u64, u64>>,
    }

    /// The reservation of the window: placeholders where no piece is mapped, and the pieces.
    struct Window {
        base: *mut u8,
        len: u64,
        /// Free placeholders, by offset: their lengths.
        free: BTreeMap<u64, u64>,
        /// Mapped pieces, by offset: their lengths and sections.
        mapped: BTreeMap<u64, (u64, Section)>,
    }

    // SAFETY: the reservation is plain address space; the mutex orders every change to it.
    unsafe impl Send for Window {}

    impl Drop for Window {
        fn drop(&mut self) {
            let pieces: Vec<u64> = self.mapped.keys().copied().collect();
            for offset in pieces {
                self.unmap(offset);
            }
            // Every placeholder is released; the reservation goes with the last of them.
            for &offset in self.free.keys() {
                // SAFETY: a placeholder of this reservation.
                unsafe {
                    VirtualFree(self.base.add(offset as usize).cast(), 0, MEM_RELEASE);
                }
            }
        }
    }

    impl Window {
        fn reserve(len: u64) -> io::Result<Window> {
            // SAFETY: a new reservation of `len` bytes as one placeholder.
            let base = unsafe {
                VirtualAlloc2(
                    GetCurrentProcess(),
                    std::ptr::null(),
                    len as usize,
                    MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                    PAGE_NOACCESS,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if base.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut free = BTreeMap::new();
            free.insert(0, len);
            Ok(Window {
                base: base.cast(),
                len,
                free,
                mapped: BTreeMap::new(),
            })
        }

        /// Splits the free placeholder that holds `[offset, offset + length)` so that range is
        /// one placeholder of its own.
        fn carve(&mut self, offset: u64, length: u64) -> io::Result<()> {
            let (&start, &size) = self
                .free
                .range(..=offset)
                .next_back()
                .filter(|&(&start, &size)| start + size >= offset + length)
                .ok_or_else(|| io::Error::other("the window has no free room there"))?;
            let end = start + size;
            if start == offset && size == length {
                self.free.remove(&start);
                return Ok(());
            }
            // SAFETY: a range inside one placeholder of this reservation; splitting it keeps
            // the address space reserved.
            let split = unsafe {
                VirtualFree(
                    self.base.add(offset as usize).cast(),
                    length as usize,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                )
            };
            if split == 0 {
                return Err(io::Error::last_os_error());
            }
            self.free.remove(&start);
            if offset > start {
                self.free.insert(start, offset - start);
            }
            if offset + length < end {
                self.free.insert(offset + length, end - offset - length);
            }
            Ok(())
        }

        /// Gives the placeholder at `offset` back to the free ones, joined with its free
        /// neighbours.
        fn release(&mut self, offset: u64, length: u64) {
            let mut start = offset;
            let mut end = offset + length;
            if let Some((&before, &size)) = self.free.range(..offset).next_back() {
                if before + size == offset {
                    start = before;
                }
            }
            if let Some(&size) = self.free.get(&end) {
                end += size;
            }
            if start != offset || end != offset + length {
                // SAFETY: adjacent placeholders of this reservation, joined into one.
                let joined = unsafe {
                    VirtualFree(
                        self.base.add(start as usize).cast(),
                        (end - start) as usize,
                        MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS,
                    )
                };
                if joined == 0 {
                    // Left as separate placeholders; a later piece is carved within one.
                    self.free.insert(offset, length);
                    return;
                }
                self.free.remove(&start);
                self.free.remove(&(offset + length));
            }
            self.free.insert(start, end - start);
        }

        /// Maps `length` bytes at `section_offset` of the section `name` at `offset` of the
        /// reservation; its start.
        fn map(
            &mut self,
            name: &str,
            offset: u64,
            length: u64,
            section_offset: u64,
        ) -> io::Result<*mut u8> {
            if offset.checked_add(length).is_none_or(|end| end > self.len) {
                return Err(io::Error::other("the piece lies outside the window"));
            }
            let name_w = wide(name);
            // SAFETY: a NUL-terminated name.
            let handle =
                unsafe { OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, 0, name_w.as_ptr()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let section = Section(handle);
            self.carve(offset, length)?;
            // SAFETY: a placeholder carved to exactly the piece; the view replaces it.
            let view = unsafe {
                MapViewOfFile3(
                    section.0,
                    GetCurrentProcess(),
                    self.base.add(offset as usize).cast(),
                    section_offset,
                    length as usize,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if view.Value.is_null() {
                let error = io::Error::last_os_error();
                self.release(offset, length);
                return Err(error);
            }
            self.mapped.insert(offset, (length, section));
            // SAFETY: inside the reservation.
            Ok(unsafe { self.base.add(offset as usize) })
        }

        fn unmap(&mut self, offset: u64) {
            let Some((length, section)) = self.mapped.remove(&offset) else {
                return;
            };
            // SAFETY: a view this window mapped; the placeholder is kept for later pieces.
            unsafe {
                UnmapViewOfFile2(
                    GetCurrentProcess(),
                    MEMORY_MAPPED_VIEW_ADDRESS {
                        Value: self.base.add(offset as usize).cast(),
                    },
                    MEM_PRESERVE_PLACEHOLDER,
                )
            };
            // The handle goes too: with the service's closed as well, Windows takes back the
            // section's pages and its commit.
            drop(section);
            self.release(offset, length);
        }
    }

    impl RendererGraphicsMemory {
        /// Opens what the service made for the VM of `user_sid`. Through the device: the first
        /// unit of the table, and address space for the table, the slots and the window as large
        /// as the table's header says they may grow; nothing past the first unit, and nothing of
        /// the window, is mapped until it is backed. Through fixed regions: both regions, mapped
        /// whole, of which only the table's units and the slots are committed.
        pub fn open(user_sid: &str) -> io::Result<RendererGraphicsMemory> {
            Self::open_named(&GraphicsSectionNames::for_user(user_sid))
        }

        /// [`RendererGraphicsMemory::open`] for the sections `names`. The device's first unit is
        /// taken when its header names a boot of the device; otherwise the fixed grants region,
        /// whose header names release slots in the data region, and the data region its length
        /// names. The service clears the header of the layout a boot does not use, so a section
        /// of a boot before that this renderer still holds is never taken for this boot's.
        pub fn open_named(names: &GraphicsSectionNames) -> io::Result<RendererGraphicsMemory> {
            let device = SectionView::open(&names.device_grants)
                .ok()
                .and_then(|header| {
                    let len = header_field(header.as_ptr(), header.len(), GRANTS_DATA_LENGTH_AT)
                        .filter(|&len| len > 0)?;
                    let slots = header_field(header.as_ptr(), header.len(), GRANTS_ACK_BYTES_AT);
                    (slots == Some(0)).then_some(len)
                });
            if let Some(window_len) = device {
                return Self::open_device(&names.device_grants, window_len);
            }
            let header = SectionView::open(&names.fixed_grants).map_err(|why| {
                io::Error::new(
                    why.kind(),
                    format!(
                        "neither {} nor {} names a boot ({why})",
                        names.device_grants, names.fixed_grants
                    ),
                )
            })?;
            let window_len = header_field(header.as_ptr(), header.len(), GRANTS_DATA_LENGTH_AT)
                .filter(|&len| len > 0)
                .ok_or_else(|| io::Error::other("the grants table has no header"))?;
            let slots_len = header_field(header.as_ptr(), header.len(), GRANTS_ACK_BYTES_AT)
                .filter(|&len| len > 0)
                .ok_or_else(|| io::Error::other("the fixed grants table names no release slots"))?;
            let data = SectionView::open(&names.data(window_len))?;
            if (data.len() as u64) < window_len || slots_len >= window_len {
                return Err(io::Error::other(
                    "the graphics memory's data region is smaller than its table says",
                ));
            }
            Ok(RendererGraphicsMemory {
                layout: Layout::Fixed(FixedViews {
                    grants: header,
                    data,
                    window_len,
                    slots_len,
                    committed: Mutex::new(BTreeMap::new()),
                }),
            })
        }

        fn open_device(first: &str, window_len: u64) -> io::Result<RendererGraphicsMemory> {
            let units = table_units_max(&DataWindow {
                window_bytes: window_len,
                cap_bytes: None,
            });
            let mut table = Window::reserve(units * UNIT_TABLE_BYTES)?;
            let mut slots = Window::reserve(units * UNIT_SLOT_BYTES)?;
            table.map(first, 0, UNIT_TABLE_BYTES, 0)?;
            slots.map(first, 0, UNIT_SLOT_BYTES, UNIT_TABLE_BYTES)?;
            let window = Window::reserve(window_len)?;
            Ok(RendererGraphicsMemory {
                layout: Layout::Device(DeviceViews {
                    table: Mutex::new(table),
                    slots: Mutex::new(slots),
                    window: Mutex::new(window),
                }),
            })
        }

        /// Whether the memory goes through fixed regions: every unit of the table is there from
        /// the start, and a grant's pages are committed here rather than backed by the service.
        pub fn is_fixed(&self) -> bool {
            matches!(self.layout, Layout::Fixed(_))
        }

        /// The id in the grants table's header, which changes with each boot; `None` when the
        /// table has no header.
        pub fn region_id(&self) -> Option<u64> {
            let (base, len) = self.table();
            header_field(base, len as usize, 8)
        }

        /// The table's reservation in this process and its length.
        pub fn table(&self) -> (*mut u8, u64) {
            match &self.layout {
                Layout::Device(views) => {
                    let table = views.table.lock().unwrap_or_else(|e| e.into_inner());
                    (table.base, table.len)
                }
                Layout::Fixed(views) => (views.grants.as_ptr(), views.grants.len() as u64),
            }
        }

        /// The release slots' reservation in this process and its length: for fixed regions,
        /// the start of the data region.
        pub fn slots(&self) -> (*mut u8, u64) {
            match &self.layout {
                Layout::Device(views) => {
                    let slots = views.slots.lock().unwrap_or_else(|e| e.into_inner());
                    (slots.base, slots.len)
                }
                Layout::Fixed(views) => (views.data.as_ptr(), views.slots_len),
            }
        }

        /// The window's start in this process and its length.
        pub fn window(&self) -> (*mut u8, u64) {
            match &self.layout {
                Layout::Device(views) => {
                    let window = views.window.lock().unwrap_or_else(|e| e.into_inner());
                    (window.base, window.len)
                }
                Layout::Fixed(views) => (views.data.as_ptr(), views.window_len),
            }
        }

        /// The units of the table there now: for fixed regions, every unit.
        pub fn fixed_table_units(&self) -> Option<u64> {
            self.is_fixed().then_some(FIXED_TABLE_UNITS)
        }

        /// Maps the section `name` that backs the piece at `offset` of the window; its start.
        pub fn map_piece(&self, name: &str, offset: u64, length: u64) -> io::Result<*mut u8> {
            match &self.layout {
                Layout::Device(views) => views
                    .window
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .map(name, offset, length, 0),
                Layout::Fixed(_) => Err(io::Error::other(
                    "fixed regions have no pieces of their own to map",
                )),
            }
        }

        /// Unmaps the piece at `offset` and closes its section; for fixed regions, zeroes the
        /// grant's pages and gives them back ([`RendererGraphicsMemory::commit_piece`]).
        pub fn unmap_piece(&self, offset: u64) {
            match &self.layout {
                Layout::Device(views) => views
                    .window
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .unmap(offset),
                Layout::Fixed(views) => views.release(offset),
            }
        }

        /// Commits the pages of the grant of `length` bytes at `offset` of a fixed data region,
        /// before the allocator writes its key, so the guest maps only committed pages. Pages
        /// committed by an earlier grant cost nothing more. Fails when the system will not
        /// commit them (its commit limit is reached), or for the device's window.
        pub fn commit_piece(&self, offset: u64, length: u64) -> Result<(), String> {
            let Layout::Fixed(views) = &self.layout else {
                return Err("the device's window is backed by the service".into());
            };
            match offset.checked_add(length) {
                Some(end) if offset >= views.slots_len && end <= views.window_len => {}
                _ => return Err("the grant lies outside the data region".into()),
            }
            views.data.commit(offset as usize, length as usize)?;
            views
                .committed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(offset, length);
            Ok(())
        }

        /// The grants the table of fixed regions names now, as `(offset, length)`: what a
        /// renderer before this one granted, whose pages are committed. The allocator keeps the
        /// ones the guest holds and lets the others go. Empty for the device.
        pub fn fixed_pieces(&self) -> Vec<(u64, u64)> {
            let Layout::Fixed(views) = &self.layout else {
                return Vec::new();
            };
            let table = views.grants.as_ptr();
            let entries = table_slots(FIXED_TABLE_UNITS)
                .min((views.grants.len() as u64 / GRANT_ENTRY_BYTES).saturating_sub(1));
            let mut committed = views.committed.lock().unwrap_or_else(|e| e.into_inner());
            let mut pieces = Vec::new();
            for slot in 0..entries {
                let at = (slot + 1) * GRANT_ENTRY_BYTES;
                // SAFETY: inside the committed table's view; the guest only reads it and no
                // renderer writes it while this one has not attached yet.
                let (offset, length) = unsafe {
                    (
                        std::ptr::read_volatile(table.add(at as usize + 8).cast::<u64>()),
                        std::ptr::read_volatile(table.add(at as usize + 16).cast::<u64>()),
                    )
                };
                let fits = offset
                    .checked_add(length)
                    .is_some_and(|end| end <= views.window_len);
                if length == 0 || offset < views.slots_len || !fits {
                    continue;
                }
                committed.insert(offset, length);
                pieces.push((offset, length));
            }
            pieces
        }

        /// Maps the section `name` that backs the unit `unit` of the table: its part of the
        /// table where the table's reservation has the unit, and its part of the slots where
        /// the slots' reservation has it. Fixed regions hold every unit already.
        pub fn map_table_unit(&self, name: &str, unit: u64) -> io::Result<()> {
            let Layout::Device(views) = &self.layout else {
                return if unit < FIXED_TABLE_UNITS {
                    Ok(())
                } else {
                    Err(io::Error::other("fixed regions hold no more units"))
                };
            };
            let mut table = views.table.lock().unwrap_or_else(|e| e.into_inner());
            let mut slots = views.slots.lock().unwrap_or_else(|e| e.into_inner());
            table.map(name, unit * UNIT_TABLE_BYTES, UNIT_TABLE_BYTES, 0)?;
            if let Err(error) = slots.map(
                name,
                unit * UNIT_SLOT_BYTES,
                UNIT_SLOT_BYTES,
                UNIT_TABLE_BYTES,
            ) {
                table.unmap(unit * UNIT_TABLE_BYTES);
                return Err(error);
            }
            Ok(())
        }

        /// Unmaps the unit `unit` of the table and closes its section; fixed regions keep it.
        pub fn unmap_table_unit(&self, unit: u64) {
            let Layout::Device(views) = &self.layout else {
                return;
            };
            views
                .table
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unmap(unit * UNIT_TABLE_BYTES);
            views
                .slots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unmap(unit * UNIT_SLOT_BYTES);
        }
    }

    impl FixedViews {
        /// Zeroes the pages of the grant at `offset` and gives them back to Windows, once the
        /// guest has let go of it: the next grant there reads zeros, and the memory goes back
        /// while the section keeps its commit until the VM stops.
        fn release(&self, offset: u64) {
            let Some(length) = self
                .committed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&offset)
            else {
                return;
            };
            // SAFETY: a committed grant of this view, which neither the guest (it let go) nor
            // the renderer (it dropped the grant) uses now.
            unsafe {
                std::ptr::write_bytes(self.data.as_ptr().add(offset as usize), 0, length as usize)
            };
            self.data.discard(offset as usize, length as usize);
        }
    }

    /// The header field at `at` of the grants table mapped at `grants` for `len` bytes, when
    /// the table has the header.
    fn header_field(grants: *const u8, len: usize, at: usize) -> Option<u64> {
        if grants.is_null() || len < 64 {
            return None;
        }
        // SAFETY: the mapping is at least 64 bytes long; the service wrote the header before
        // the VM started.
        let header = unsafe { std::slice::from_raw_parts(grants, 64) };
        (header[..8] == GRANTS_MAGIC)
            .then(|| u64::from_le_bytes(header[at..at + 8].try_into().unwrap_or_default()))
    }
}
