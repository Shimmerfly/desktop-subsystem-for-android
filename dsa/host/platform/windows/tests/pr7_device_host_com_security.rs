//! Who may reach the service's process: the VM worker processes, which open it and call the
//! graphics memory device's host over COM. On a service whose COM security nobody set, the first
//! COM use fixed the machine's defaults, HDV could no longer set its own, and every boot's device
//! host was refused with E_ACCESSDENIED. A service at system integrity, above the worker's, is
//! refused the same way unless its process and its COM security carry a low label.
#![cfg(windows)]

use dsa_host_windows::com_security::{
    admit_vm_workers, device_host_sddl, vm_account_sid, worker_access, COM_LABEL_SDDL,
    PROCESS_LABEL_SDDL, VIRTUAL_MACHINES_SID, VM_WORKER_CAPABILITY_SID,
};
use dsa_host_windows::guid::Guid;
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
             (A;;0x3;;;{VM_WORKER_CAPABILITY_SID}){COM_LABEL_SDDL}"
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

#[test]
fn pr7_a_worker_below_the_service_integrity_may_call_and_open_it() {
    // COM: callers from low integrity up; the process: openers from low integrity up. Who may
    // is still the access lists' business.
    assert_eq!(COM_LABEL_SDDL, "S:(ML;;NX;;;LW)");
    assert_eq!(PROCESS_LABEL_SDDL, "S:(ML;;NWNR;;;LW)");
    assert!(device_host_sddl("S-1-5-18").ends_with(COM_LABEL_SDDL));
}

#[test]
fn pr7_the_worker_account_is_the_vm_id_as_four_values() {
    // As vmdevicehost.dll builds it: S-1-5-83-1 and the 16 bytes of the VM's ID read as four
    // little-endian 32-bit values.
    let vm: Guid = "12345678-9abc-def0-0102-030405060708".parse().unwrap();
    assert_eq!(
        vm_account_sid(&vm),
        "S-1-5-83-1-305419896-3740310204-67305985-134678021"
    );
}

/// The only test in this process that uses COM, so the setting is the process's first.
#[test]
fn pr7_the_process_security_admitting_vm_workers_is_set_before_any_other() {
    let set = admit_vm_workers().expect("the process's COM security and label are set");
    assert!(set.contains("admits the VM worker processes"), "{set}");
    // The process is labelled low now; a VM that does not run has no worker and is not in the
    // process's access list.
    let vm: Guid = "00000000-0000-0000-0000-0000000000d5".parse().unwrap();
    let facts = worker_access(&vm);
    assert!(facts.contains("its process is labelled low"), "{facts}");
    assert!(facts.contains("does not name"), "{facts}");
    // A computer running other VMs has workers this test may not read; none is this VM's.
    assert!(
        facts.contains("no process runs as") || facts.contains("could not be read"),
        "{facts}"
    );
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
