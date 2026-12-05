//! The memory the Android VM shares with the host for the PDFs apps print
//! (`dsa_host_core::print_region`), on macOS 27 and later.
//!
//! macOS 27 gives Virtualization.framework custom virtio devices with shared memory regions
//! (`VZCustomVirtioDeviceConfiguration`, `VZVirtioSharedMemoryRegionConfiguration`): the VM
//! sees a region of the device, and the process that runs the VM maps its own memory into it
//! (`VZVirtioSharedMemoryRegion.mapMemory`). The service makes the region's memory a POSIX shared
//! memory object (`dsa_host_unix::shared_region`), maps it, and hands that mapping to the device
//! as its region 1 once the framework has made the device. The guest's kernel finds the region
//! through the device (DSA's `dsa_shared_regions` driver binds its device ID) and lets the agent
//! map it; the device lender maps the same object to read the documents. The guest learns where
//! the region is from its own PCI bus, so the control channel says nothing of it here.
//!
//! The device has no queues: it exists only to carry the region. Its ID is the one the guest
//! driver binds, the last one modern virtio over PCI carries, which the virtio specification has
//! not assigned.
//!
//! macOS 26 and earlier have no such device, and nothing else lets the VM and the host see the
//! same pages: printed documents then go through the control channel in pieces.
//!
//! The SDK this crate builds with predates macOS 27, so the classes are looked up when the
//! service runs and their methods called by name.

/// The virtio device ID the guest's `dsa_shared_regions` driver binds.
pub const DEVICE_ID: u16 = 63;

/// The device's region that carries print documents.
pub const REGION_ID: u8 = 1;

/// PCI class "memory controller", subclass "other": what the device is to the guest's bus.
pub const PCI_CLASS: u8 = 0x05;
pub const PCI_SUBCLASS: u8 = 0x80;

/// The service's mapping of the region, as the framework is to map it into the VM: where it is
/// in this process and how long it is. The service keeps the mapping while the VM runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrintMemory {
    pub address: usize,
    pub length: u64,
}

#[cfg(target_os = "macos")]
pub use system::{supported, RegionDelegate};

#[cfg(target_os = "macos")]
mod system {
    use std::sync::{Arc, Mutex};

    use block2::RcBlock;
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, NSObject, NSObjectProtocol};
    use objc2::{define_class, msg_send, AllocAnyThread, ClassType, DefinedClass};
    use objc2_foundation::{NSArray, NSError};

    use super::{PrintMemory, DEVICE_ID, PCI_CLASS, PCI_SUBCLASS, REGION_ID};

    /// Whether this macOS has custom virtio devices with shared memory regions.
    pub fn supported() -> bool {
        [
            c"VZCustomVirtioDeviceConfiguration",
            c"VZVirtioSharedMemoryRegionConfiguration",
            c"VZCustomVirtioDeviceDelegateProvider",
        ]
        .iter()
        .all(|name| AnyClass::get(name).is_some())
    }

    /// What the device's delegate holds: the memory to map, the device once it is made, and how
    /// the mapping went.
    pub struct RegionIvars {
        memory: PrintMemory,
        device: Mutex<Option<Retained<AnyObject>>>,
        mapped: Arc<Mutex<Option<Result<(), String>>>>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and the class has no Drop.
        #[unsafe(super(NSObject))]
        #[name = "DSAPrintRegionDelegate"]
        #[ivars = RegionIvars]
        pub struct RegionDelegate;

        unsafe impl NSObjectProtocol for RegionDelegate {}

        impl RegionDelegate {
            /// The framework made the device, as the VM was made: its region gets the memory.
            #[unsafe(method(customVirtioConfiguration:didCreateDevice:))]
            fn did_create_device(&self, _configuration: &AnyObject, device: &AnyObject) {
                self.map_into(device);
            }
        }
    );

    /// Host memory as `mapMemory:` takes it.
    type Memory = *mut std::ffi::c_void;

    impl RegionDelegate {
        /// A delegate that maps `memory` into the device's region once the framework makes it.
        pub fn new(memory: PrintMemory) -> Retained<Self> {
            add_protocol();
            let this = Self::alloc().set_ivars(RegionIvars {
                memory,
                device: Mutex::new(None),
                mapped: Arc::default(),
            });
            // SAFETY: NSObject's init on a freshly allocated object.
            unsafe { msg_send![super(this), init] }
        }

        /// Whether the memory is mapped into the VM: `None` while the framework has not said.
        pub fn mapped(&self) -> Option<Result<(), String>> {
            self.ivars()
                .mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        fn record(mapped: &Mutex<Option<Result<(), String>>>, result: Result<(), String>) {
            match &result {
                Ok(()) => eprintln!("print: documents go through memory shared with the VM"),
                Err(why) => eprintln!(
                    "print: documents go through the control channel: the memory for them was \
                     not mapped into the VM ({why})"
                ),
            }
            *mapped.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        }

        fn map_into(&self, device: &AnyObject) {
            let ivars = self.ivars();
            let memory = ivars.memory;
            // SAFETY: `sharedMemoryRegions` is an NSArray of the device's regions, each with its
            // uint8_t `regionID`.
            let region = unsafe {
                let regions: Retained<NSArray<AnyObject>> = msg_send![device, sharedMemoryRegions];
                let count: usize = msg_send![&*regions, count];
                (0..count).find_map(|index| {
                    let region: Retained<AnyObject> = msg_send![&*regions, objectAtIndex: index];
                    let id: u8 = msg_send![&*region, regionID];
                    (id == REGION_ID).then_some(region)
                })
            };
            let Some(region) = region else {
                Self::record(&ivars.mapped, Err("the device has no region for it".into()));
                return;
            };
            let mapped = Arc::clone(&ivars.mapped);
            let done = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: the framework's error, or nil on success.
                let result = match unsafe { error.as_ref() } {
                    None => Ok(()),
                    Some(error) => {
                        // SAFETY: an NSError's description, an NSString.
                        let text: Retained<objc2_foundation::NSString> =
                            unsafe { msg_send![error, localizedDescription] };
                        Err(text.to_string())
                    }
                };
                RegionDelegate::record(&mapped, result);
            });
            // SAFETY: the service's mapping of `length` bytes at `address`, which it keeps while
            // the VM runs; the block outlives the call (the framework copies it).
            unsafe {
                let _: () = msg_send![
                    &*region,
                    mapMemory: memory.address as Memory,
                    atOffset: 0u64,
                    size: memory.length,
                    completionHandler: &*done
                ];
            }
            // SAFETY: the framework's live device object; kept while the delegate lives.
            let device = unsafe { Retained::retain(device as *const AnyObject as *mut AnyObject) };
            *ivars.device.lock().unwrap_or_else(|e| e.into_inner()) = device;
        }

        /// The configuration of the device that carries the region, `length` bytes, with this
        /// delegate on `queue` (the VM's).
        ///
        /// # Safety
        ///
        /// `queue` is a live dispatch queue; called on macOS 27 or later ([`supported`]).
        pub unsafe fn device_configuration(
            &self,
            queue: *const AnyObject,
        ) -> Option<Retained<AnyObject>> {
            let configuration_class = AnyClass::get(c"VZCustomVirtioDeviceConfiguration")?;
            let region_class = AnyClass::get(c"VZVirtioSharedMemoryRegionConfiguration")?;
            let provider_class = AnyClass::get(c"VZCustomVirtioDeviceDelegateProvider")?;
            let length = self.ivars().memory.length;
            let device: Retained<AnyObject> = msg_send![configuration_class, new];
            let _: () = msg_send![&*device, setDeviceID: DEVICE_ID];
            let _: () = msg_send![&*device, setPCIClassID: PCI_CLASS];
            let _: () = msg_send![&*device, setPCISubclassID: PCI_SUBCLASS];
            let _: () = msg_send![&*device, setVirtioQueueCount: 0u16];
            let region: Allocated<AnyObject> = msg_send![region_class, alloc];
            let region: Retained<AnyObject> =
                msg_send![region, initWithRegionID: REGION_ID, size: length];
            let regions = NSArray::from_retained_slice(&[region]);
            let _: () = msg_send![&*device, setSharedMemoryRegions: &*regions];
            let provider: Allocated<AnyObject> = msg_send![provider_class, alloc];
            let provider: Retained<AnyObject> =
                msg_send![provider, initWithDeviceQueue: queue, delegate: self];
            let _: () = msg_send![&*device, setProvider: &*provider];
            Some(device)
        }
    }

    /// Declares that the delegate's class conforms to the framework's delegate protocol, which
    /// the SDK this builds with does not know, so the framework finds it so.
    fn add_protocol() {
        extern "C" {
            fn class_addProtocol(class: *const AnyClass, protocol: *const AnyProtocol) -> bool;
        }
        if let Some(protocol) = AnyProtocol::get(c"VZCustomVirtioDeviceConfigurationDelegate") {
            // SAFETY: the class and protocol are registered; adding one twice changes nothing.
            unsafe { class_addProtocol(RegionDelegate::class(), protocol) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr26_the_device_and_region_are_the_ones_the_guest_driver_binds() {
        let patch = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../kernel/patches/dsa-shared-memory.patch"),
        )
        .expect("the guest kernel's patch");
        assert!(patch.contains(&format!("#define VIRTIO_ID_DSA_SHARED_REGIONS {DEVICE_ID}")));
        assert!(patch.contains(&format!("#define DSA_REGION_PRINT_DOCUMENTS {REGION_ID}")));
        // Modern virtio over PCI carries device IDs up to 0x107f - 0x1040.
        const { assert!(DEVICE_ID <= 0x3f) };
    }
}
