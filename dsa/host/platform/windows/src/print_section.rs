//! The memory the Android VM shares with the window manager for the PDFs apps print
//! (`dsa_host_core::print_region`).
//!
//! The service makes a named section backed by the page file before it creates the VM, writes
//! the region's header into it, and names it in the VM's HCS document as a shared memory region
//! the guest may write (`VirtualMachine.Devices.SharedMemory`). Once the VM runs, HCS says where
//! (`SharedMemoryRegion` properties), and the service tells the guest's control daemon, whose
//! kernel then maps it for the agent. The service keeps a view of its own, through which the
//! session lends each print layout a slot and commits the slot's pages before the agent may
//! write them. The window manager, in the user's session, opens the same section by its name when
//! a document lies there, and reads the document where the agent wrote it.
//!
//! The section admits SYSTEM, the VM worker processes and the user the VM belongs to
//! (`crate::picture_region::section_sddl`); its name carries that user's SID. It only reserves
//! its size (`SEC_RESERVE`), as the other sections do: the service commits the header when it
//! makes the section, and each slot before it lends it, so the guest never reaches a page that is
//! only reserved. A committed page stays committed until the section closes with the VM: the
//! commit is the high-water mark of the slots lent. A slot's pages are given back
//! (`DiscardVirtualMemory`) as soon as it is free, in the service's view and in the window
//! manager's.
//!
//! What this module decides (the name, the document's entry, the size) is tested on every
//! platform; making and mapping the section is Windows only.

use serde_json::{json, Value};

use crate::picture_region::hcs_section_name;

/// The section's name for the VM of the user `user_sid`, in the global namespace: the service
/// runs in session 0 and the window manager in the user's session.
pub fn section_name(user_sid: &str) -> String {
    format!(r"Global\DSA-PrintDocuments-{user_sid}")
}

/// The region a VM's document names: the section and its size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintRegion {
    pub section_name: String,
    pub length: u64,
}

/// The region of `mb` MiB for the VM of `user_sid`, or `None` when the user's settings turned it
/// off (0) or the VM has no user to name it after. `None` for `mb` gives the default size.
pub fn print_region(user_sid: Option<&str>, mb: Option<u64>) -> Option<PrintRegion> {
    let length = match mb {
        Some(0) => return None,
        Some(mb) => mb.checked_mul(1024 * 1024)?,
        None => dsa_host_core::print_region::DEFAULT_REGION_BYTES,
    };
    if length < dsa_host_core::print_region::MIN_REGION_BYTES {
        return None;
    }
    // Whole 2 MiB, the granularity HCS maps memory in.
    let length = length.div_ceil(2 << 20) * (2 << 20);
    Some(PrintRegion {
        section_name: section_name(user_sid?),
        length,
    })
}

impl PrintRegion {
    /// The document's entry for the section: the whole of it, which the guest may write (the
    /// agent writes each document there).
    pub fn to_hcs_region(&self) -> Value {
        json!({
            "SectionName": hcs_section_name(&self.section_name),
            "StartOffset": 0,
            "Length": self.length,
            "AllowGuestWrite": true,
            "HiddenFromGuest": false,
        })
    }
}

#[cfg(windows)]
pub use system::PrintSection;

#[cfg(windows)]
mod system {
    use std::io;
    use std::sync::Arc;

    use dsa_host_core::video_slots::SharedRegion;

    use crate::picture_region::{PictureSection, SectionView};

    /// The section the service makes for a VM, and the service's own view of it, held for as
    /// long as the VM runs.
    pub struct PrintSection {
        _section: PictureSection,
        view: Arc<SectionView>,
    }

    impl PrintSection {
        /// Makes the section `name` of `length` bytes, which `sddl` admits and which only
        /// reserves its size, commits the header's pages, writes the print documents' header
        /// with a new id, and maps the service's view of it. A section of that name still open
        /// (a window manager kept its view of the boot before) has its committed pages zeroed and
        /// given back first, so nothing of the last boot's documents reaches this one.
        pub fn create(name: &str, sddl: &str, length: u64) -> io::Result<PrintSection> {
            let section = PictureSection::create_with(
                name,
                sddl,
                length,
                dsa_host_core::print_region::write_header,
            )?;
            let view = SectionView::open(name)?;
            Ok(PrintSection {
                _section: section,
                view,
            })
        }

        /// The service's view, as the session lends slots of it.
        pub fn region(&self) -> Arc<dyn SharedRegion> {
            self.view.clone()
        }
    }
}
