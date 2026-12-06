//! Who may call the service's process over COM: the VM worker processes, which reach the
//! graphics memory device's host that way. On a service whose COM security nobody set, the first
//! COM use fixed the machine's defaults, HDV could no longer set its own, and every boot's device
//! host was refused with E_ACCESSDENIED.
#![cfg(windows)]

use dsa_host_windows::com_security::{
    admit_vm_workers, device_host_sddl, VIRTUAL_MACHINES_SID, VM_WORKER_CAPABILITY_SID,
};
use windows_sys::Win32::Foundation::RPC_E_TOO_LATE;
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoInitializeSecurity, CoUninitialize, COINIT_MULTITHREADED,
    RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IDENTIFY,
};
use windows_sys::Win32::System::Hypervisor::HdvDeviceHostFlagInitializeComSecurity;

#[test]
fn pr7_the_service_admits_every_vm_worker_and_itself() {
    let system = device_host_sddl("S-1-5-18");
    assert_eq!(
        system,
        format!(
            "O:S-1-5-18G:S-1-5-18D:(A;;0x3;;;S-1-5-18)(A;;0x3;;;{VIRTUAL_MACHINES_SID})\
             (A;;0x3;;;{VM_WORKER_CAPABILITY_SID})"
        )
    );
    let admin = device_host_sddl("S-1-5-21-1-2-3-1001");
    assert!(admin.starts_with("O:S-1-5-21-1-2-3-1001G:S-1-5-21-1-2-3-1001D:"));
    for sid in [
        "S-1-5-21-1-2-3-1001",
        "SY",
        VIRTUAL_MACHINES_SID,
        VM_WORKER_CAPABILITY_SID,
    ] {
        assert!(
            admin.contains(&format!("(A;;0x3;;;{sid})")),
            "{sid} in {admin}"
        );
    }
}

#[test]
fn pr7_the_device_host_asks_hdv_for_com_security() {
    assert_eq!(
        dsa_host_windows::graphics_device::DEVICE_HOST_FLAGS,
        HdvDeviceHostFlagInitializeComSecurity
    );
}

/// The only test in this process that uses COM, so the setting is the process's first.
#[test]
fn pr7_the_process_security_admitting_vm_workers_is_set_before_any_other() {
    admit_vm_workers().expect("the process's COM security is set");
    // Anything that sets it afterwards, HDV included, finds it set: the VM workers stay
    // admitted.
    // SAFETY: this thread's COM, balanced below; a security call with documented defaults.
    let again = unsafe {
        CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32);
        let again = CoInitializeSecurity(
            std::ptr::null_mut(),
            -1,
            std::ptr::null(),
            std::ptr::null(),
            RPC_C_AUTHN_LEVEL_DEFAULT,
            RPC_C_IMP_LEVEL_IDENTIFY,
            std::ptr::null(),
            0,
            std::ptr::null(),
        );
        CoUninitialize();
        again
    };
    assert_eq!(again, RPC_E_TOO_LATE);
}
