//! Where the memory the host shares for the PDFs apps print is, handed to the kernel.

use dsa_guest_channeld::shared_memory::{
    print_property_value, property_value, GraphicsRegions, PRINT_DOCUMENTS, PRINT_PROPERTY,
};
use dsa_protocol::control::GuestSharedMemory;

fn region(name: &str, address: u64, length: u64) -> GuestSharedMemory {
    GuestSharedMemory {
        name: name.into(),
        guest_physical_address: address,
        length,
    }
}

#[test]
fn fr26_the_kernel_is_told_where_the_print_documents_memory_is() {
    let documents = region(PRINT_DOCUMENTS, 0x40_0000_0000, 64 << 20);
    assert_eq!(
        print_property_value(&documents).as_deref(),
        Some("0x4000000000,67108864")
    );
    assert_eq!(PRINT_PROPERTY, "vendor.dsa.print_documents");
    // It is neither the pictures' region nor the graphics memory.
    assert_eq!(property_value(&documents), None);
    assert!(!GraphicsRegions::is_graphics(&documents));
}

#[test]
fn fr26_an_empty_or_other_region_names_no_print_documents_memory() {
    assert_eq!(
        print_property_value(&region(PRINT_DOCUMENTS, 0, 64 << 20)),
        None
    );
    assert_eq!(
        print_property_value(&region(PRINT_DOCUMENTS, 0x40_0000_0000, 0)),
        None
    );
    assert_eq!(
        print_property_value(&region("video_pictures", 0x1_0000_0000, 64 << 20)),
        None
    );
}
