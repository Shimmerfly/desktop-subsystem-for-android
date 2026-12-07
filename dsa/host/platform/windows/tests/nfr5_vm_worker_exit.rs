//! A VM worker process that ends under Android never leaves DSA unable to start: the service
//! tells its end apart from Android's own, and clears what is left of the VM before the next
//! one is made.
//!
//! On development build 80, vmwp.exe ended with a fail-fast in vmvpci.dll as the guest turned the
//! graphics memory device on. HCS then listed no VM by DSA's name, but Hyper-V kept the
//! partition with its VM ID, and every later start, each fallback included, was refused with
//! HRESULT 0x80070016 ("the partition could not be made").

use std::collections::{HashMap, HashSet};
use std::fmt;

use dsa_host_windows::compute_id::{
    create_clearing_leftovers, ComputeId, ComputeSystems, PARTITION_STILL_THERE,
};
use dsa_host_windows::graphics_region::INSTANCE_ID;
use dsa_host_windows::vm_exit::VmExit;

const VM: &str = "dsa-android-S-1-5-21-1-2-3-1002";

/// What a fail-fast in the worker looks like: the process ended with
/// STATUS_STACK_BUFFER_OVERRUN, which HCS reports as an unexpected exit of the process.
const WORKER_CRASHED: &str = r#"{"Status":-2147023895,"ExitType":"UnexpectedExit",
    "Attribution":[{"WorkerExit":{"ExitCode":3221226505,"Type":"UnexpectedStop",
    "Detail":"ProcessUnexpectedExit","Initiator":"None"}}]}"#;

#[test]
fn nfr5_a_worker_that_ended_is_told_apart_from_an_android_that_stopped() {
    let crashed = VmExit::parse(WORKER_CRASHED);
    assert!(crashed.worker_died());
    assert!(crashed.unexpected());
    let said = crashed.describe();
    for part in [
        "UnexpectedExit",
        "exit code 0xc0000409",
        "UnexpectedStop",
        "ProcessUnexpectedExit",
    ] {
        assert!(said.contains(part), "{said}");
    }

    // Android powered off, the service stopped it, or the guest crashed: the worker did not die.
    for document in [
        r#"{"ExitType":"GracefulExit","Attribution":[{"WorkerExit":{"Type":"Stopped","Detail":"PowerOff","Initiator":"Guest"}}]}"#,
        r#"{"ExitType":"ForcedExit"}"#,
        r#"{"ExitType":"UnexpectedExit","Attribution":[{"GuestCrash":{"CrashParameters":[1,2,3,4,5]}},{"WorkerExit":{"Type":"Stopped","Detail":"GuestCrash"}}]}"#,
        r#"{"ExitType":"UnexpectedExit","Attribution":[{"WorkerExit":{"Type":"StoppedOnReset","Detail":"Reset","Initiator":"Guest"}}]}"#,
    ] {
        let exit = VmExit::parse(document);
        assert!(!exit.worker_died(), "{document}");
    }

    // An end nobody asked for and HCS laid on nothing: only the worker can have ended it.
    assert!(VmExit::parse(r#"{"ExitType":"UnexpectedExit"}"#).worker_died());

    // HCS said nothing: nothing is taken for a crash.
    for document in ["", "not json", "{}"] {
        let exit = VmExit::parse(document);
        assert!(!exit.worker_died(), "{document:?}");
        assert_eq!(exit.describe(), "HCS said nothing more");
    }
}

#[test]
fn nfr5_a_failure_hcs_lays_on_the_graphics_memory_device_names_it() {
    let exit = VmExit::parse(&format!(
        r#"{{"ExitType":"UnexpectedExit","Attribution":[{{"VirtualDeviceFailure":
        {{"Name":"Bus {{{}}} Slot 0","InstanceId":"{{{}}}"}}}}]}}"#,
        INSTANCE_ID.to_uppercase(),
        INSTANCE_ID.to_uppercase()
    ));
    assert!(exit.names_device(INSTANCE_ID));
    assert!(exit.names_device(&format!("{{{INSTANCE_ID}}}")));
    assert!(!exit.names_device("00000000-0000-0000-0000-000000000000"));
    assert!(exit.describe().contains("a virtual device failed"));
    assert!(!VmExit::parse(WORKER_CRASHED).names_device(INSTANCE_ID));
}

#[test]
fn fr14_nfr5_a_vm_the_host_ended_is_the_hosts_failure_not_the_images() {
    // The worker died, or a device the host gives the VM failed: the image is not to blame.
    let device_failed = format!(
        r#"{{"ExitType":"UnexpectedExit","Attribution":[{{"VirtualDeviceFailure":
        {{"Name":"Bus {{{INSTANCE_ID}}} Slot 0","InstanceId":"{{{INSTANCE_ID}}}"}}}}]}}"#
    );
    for document in [WORKER_CRASHED, device_failed.as_str()] {
        assert!(VmExit::parse(document).host_failed(), "{document}");
    }
    // The guest powered off, reset or crashed, or the service stopped it: the host did not
    // fail, so a boot that ended this way is the guest's.
    for document in [
        r#"{"ExitType":"GracefulExit","Attribution":[{"WorkerExit":{"Type":"Stopped","Detail":"PowerOff","Initiator":"Guest"}}]}"#,
        r#"{"ExitType":"ForcedExit"}"#,
        r#"{"ExitType":"UnexpectedExit","Attribution":[{"GuestCrash":{"CrashParameters":[1,2,3,4,5]}},{"WorkerExit":{"Type":"Stopped","Detail":"GuestCrash"}}]}"#,
        r#"{"ExitType":"UnexpectedExit","Attribution":[{"WorkerExit":{"Type":"StoppedOnReset","Detail":"Reset","Initiator":"Guest"}}]}"#,
        "",
    ] {
        assert!(!VmExit::parse(document).host_failed(), "{document:?}");
    }
}

/// HCS as the service meets it: the compute systems it lists by name, and the VM IDs Hyper-V
/// still has a partition for.
#[derive(Default)]
struct FakeHcs {
    /// Compute systems by name.
    systems: HashSet<String>,
    /// Names whose VM ID names a partition Hyper-V kept: making a VM by one is refused.
    kept_partitions: HashSet<String>,
    /// Any other refusal of a name, by name.
    refusals: HashMap<String, i32>,
    calls: Vec<String>,
}

#[derive(Debug)]
struct FakeError(i32);

impl fmt::Display for FakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "HcsCreateComputeSystem failed (HRESULT {:#010x})",
            self.0 as u32
        )
    }
}

impl ComputeSystems for FakeHcs {
    type System = String;
    type Error = FakeError;

    fn hresult(error: &FakeError) -> Option<i32> {
        Some(error.0)
    }

    fn open(&mut self, id: &str) -> Result<Option<String>, FakeError> {
        self.calls.push(format!("open {id}"));
        Ok(self.systems.contains(id).then(|| id.to_string()))
    }

    fn terminate(&mut self, system: String) -> Result<(), FakeError> {
        self.calls.push(format!("terminate {system}"));
        self.systems.remove(&system);
        Ok(())
    }

    fn create(&mut self, id: &str, _document: &str) -> Result<String, FakeError> {
        self.calls.push(format!("create {id}"));
        if self.kept_partitions.contains(id) {
            return Err(FakeError(PARTITION_STILL_THERE));
        }
        if let Some(hresult) = self.refusals.get(id) {
            return Err(FakeError(*hresult));
        }
        if !self.systems.insert(id.to_string()) {
            return Err(FakeError(0xC037_010F_u32 as i32));
        }
        Ok(id.to_string())
    }
}

#[test]
fn nfr5_a_vm_left_from_before_is_ended_before_the_new_one_is_made() {
    let mut hcs = FakeHcs::default();
    hcs.systems.insert(VM.to_string());
    let mut id = ComputeId::new(VM);
    let mut log = Vec::new();
    let made = create_clearing_leftovers(&mut hcs, &mut id, "{}", &mut |line| {
        log.push(line.to_string())
    })
    .expect("made once the one before is ended");
    assert_eq!(made, VM);
    assert_eq!(
        hcs.calls,
        vec![
            format!("open {VM}"),
            format!("terminate {VM}"),
            format!("create {VM}")
        ]
    );
    assert_eq!(id.current(), VM);
    assert!(log[0].contains("left from before"), "{log:?}");
}

#[test]
fn nfr5_a_partition_hyper_v_kept_gets_the_vm_a_fresh_name_instead_of_failing_every_start() {
    // The worker ended; HCS lists nothing by DSA's name, but Hyper-V kept the partition.
    let mut hcs = FakeHcs::default();
    hcs.kept_partitions.insert(VM.to_string());
    let mut id = ComputeId::new(VM);
    let mut log = Vec::new();
    let made = create_clearing_leftovers(&mut hcs, &mut id, "{}", &mut |line| {
        log.push(line.to_string())
    })
    .expect("made under a fresh name");
    let fresh = format!("{VM}-r2");
    assert_eq!(made, fresh);
    assert_eq!(id.current(), fresh);
    assert_eq!(id.base(), VM);
    assert_eq!(
        hcs.calls,
        vec![
            format!("open {VM}"),
            format!("create {VM}"),
            format!("create {fresh}")
        ]
    );
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("0x80070016"), "{log:?}");
    assert!(log[0].contains(&fresh), "{log:?}");

    // The next start (after this VM stopped) goes under the fresh name at once: no start is
    // refused for the kept partition again.
    hcs.systems.clear();
    hcs.calls.clear();
    let made = create_clearing_leftovers(&mut hcs, &mut id, "{}", &mut |_| {}).unwrap();
    assert_eq!(made, fresh);
    assert_eq!(
        hcs.calls,
        vec![format!("open {fresh}"), format!("create {fresh}")]
    );

    // Should Hyper-V keep that one too, the name after it is taken.
    hcs.systems.clear();
    hcs.kept_partitions.insert(fresh.clone());
    let made = create_clearing_leftovers(&mut hcs, &mut id, "{}", &mut |_| {}).unwrap();
    assert_eq!(made, format!("{VM}-r3"));
}

#[test]
fn nfr5_any_other_refusal_keeps_the_name_and_is_reported_as_it_was() {
    const NO_HYPER_V: i32 = 0x8037_0102_u32 as i32;
    let mut hcs = FakeHcs::default();
    hcs.refusals.insert(VM.to_string(), NO_HYPER_V);
    let mut id = ComputeId::new(VM);
    let refused =
        create_clearing_leftovers(&mut hcs, &mut id, "{}", &mut |_| {}).expect_err("refused");
    assert_eq!(refused.0, NO_HYPER_V);
    assert_eq!(id.current(), VM);
    assert_eq!(
        hcs.calls,
        vec![format!("open {VM}"), format!("create {VM}")]
    );
}
