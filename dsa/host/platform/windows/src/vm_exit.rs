//! Why the Android VM ended, as HCS says it: the document its `SystemExited` event carries
//! (a `SystemExitStatus`: `Status`, `ExitType` and `Attribution` records).
//!
//! The names come from `computecore.dll` itself: `ExitType` is `GracefulExit`, `ForcedExit` or
//! `UnexpectedExit`; a `WorkerExit` record has `ExitCode`, `Type` (`Stopped`, `StoppedOnReset`,
//! `UnexpectedStop`, ...), `Detail` (`PowerOff`, `Reset`, `GuestCrash`, `ProcessUnexpectedExit`,
//! ...) and `Initiator`; a `VirtualDeviceFailure` record has `Name`, `DeviceId` and
//! `InstanceId`; a `GuestCrash` record says the guest crashed.
//!
//! Reading it is apart from HCS, so what the service does with each kind of end is tested
//! without a VM.

use serde_json::Value;

/// How a VM ended, as far as HCS said.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VmExit {
    /// `ExitType`.
    pub exit_type: Option<String>,
    /// `Status`, an HRESULT, when it is not 0.
    pub status: Option<u32>,
    /// The `WorkerExit` record: how the VM's worker process ended.
    pub worker: Option<WorkerExit>,
    /// Each `VirtualDeviceFailure` record, as its fields' values.
    pub failed_devices: Vec<String>,
    /// Whether a `GuestCrash` record says the guest crashed.
    pub guest_crash: bool,
}

/// How the VM's worker process ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkerExit {
    pub exit_code: Option<u32>,
    /// `Type`.
    pub kind: Option<String>,
    pub detail: Option<String>,
    pub initiator: Option<String>,
}

fn text(value: &Value, key: &str) -> Option<String> {
    match value.get(key)? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn code(value: &Value, key: &str) -> Option<u32> {
    let value = value.get(key)?;
    value
        .as_u64()
        .map(|code| code as u32)
        .or_else(|| value.as_i64().map(|code| code as u32))
}

impl VmExit {
    /// Reads HCS's exit document; anything it does not hold is left out. An empty or unreadable
    /// document gives an exit HCS said nothing about.
    pub fn parse(document: &str) -> VmExit {
        let Ok(value) = serde_json::from_str::<Value>(document) else {
            return VmExit::default();
        };
        let mut exit = VmExit {
            exit_type: text(&value, "ExitType"),
            status: code(&value, "Status").filter(|status| *status != 0),
            ..VmExit::default()
        };
        let records = match value.get("Attribution") {
            Some(Value::Array(records)) => records.clone(),
            Some(record @ Value::Object(_)) => vec![record.clone()],
            _ => Vec::new(),
        };
        for record in &records {
            if let Some(worker) = record.get("WorkerExit") {
                exit.worker = Some(WorkerExit {
                    exit_code: code(worker, "ExitCode"),
                    kind: text(worker, "Type"),
                    detail: text(worker, "Detail"),
                    initiator: text(worker, "Initiator"),
                });
            }
            if let Some(device) = record.get("VirtualDeviceFailure") {
                let fields: Vec<String> = ["Name", "DeviceId", "InstanceId"]
                    .iter()
                    .filter_map(|key| text(device, key))
                    .collect();
                exit.failed_devices.push(fields.join(" "));
            }
            if record.get("GuestCrash").is_some() {
                exit.guest_crash = true;
            }
        }
        exit
    }

    /// Whether the VM's worker process ended by itself (it crashed or was killed), rather than
    /// stopping because the guest powered off, reset or crashed, or because the host asked. An
    /// unexpected end HCS attributes to nothing counts too: neither the guest nor the host ended
    /// it, so only the worker can have.
    pub fn worker_died(&self) -> bool {
        match &self.worker {
            Some(worker) => {
                worker.detail.as_deref() == Some("ProcessUnexpectedExit")
                    || worker.kind.as_deref() == Some("UnexpectedStop")
            }
            None => {
                !self.guest_crash
                    && self.failed_devices.is_empty()
                    && self.exit_type.as_deref() == Some("UnexpectedExit")
            }
        }
    }

    /// Whether the host ended the VM rather than the guest: its worker process died
    /// ([`worker_died`](Self::worker_died)), or a virtual device the host gives the VM failed
    /// while the guest did not crash. Either way nothing says the image the guest booted is at
    /// fault: the same image starts once the host works.
    pub fn host_failed(&self) -> bool {
        self.worker_died() || (!self.failed_devices.is_empty() && !self.guest_crash)
    }

    /// Whether a `VirtualDeviceFailure` record names the device whose instance is `instance`
    /// (a GUID, with or without braces).
    pub fn names_device(&self, instance: &str) -> bool {
        let instance = instance
            .trim_matches(|c| c == '{' || c == '}')
            .to_ascii_lowercase();
        self.failed_devices
            .iter()
            .any(|fields| fields.to_ascii_lowercase().contains(&instance))
    }

    /// Whether the VM ended without anyone asking: by itself, as HCS says.
    pub fn unexpected(&self) -> bool {
        self.exit_type.as_deref() == Some("UnexpectedExit") || self.worker_died()
    }

    /// What HCS said, for the log: its exit type, the worker's end, the devices that failed and
    /// its status; "HCS said nothing more" when it said none of them.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(exit_type) = &self.exit_type {
            parts.push(format!("HCS calls it {exit_type}"));
        }
        if let Some(worker) = &self.worker {
            let mut said = Vec::new();
            if let Some(code) = worker.exit_code {
                said.push(format!("exit code {code:#010x}"));
            }
            said.extend(worker.kind.iter().cloned());
            said.extend(worker.detail.iter().cloned());
            if let Some(initiator) = &worker.initiator {
                said.push(format!("started by {initiator}"));
            }
            if !said.is_empty() {
                parts.push(format!("the worker: {}", said.join(", ")));
            }
        }
        for device in &self.failed_devices {
            parts.push(format!("a virtual device failed: {device}"));
        }
        if self.guest_crash {
            parts.push("the guest crashed".into());
        }
        if let Some(status) = self.status {
            parts.push(format!("status {status:#010x}"));
        }
        if parts.is_empty() {
            "HCS said nothing more".into()
        } else {
            parts.join("; ")
        }
    }
}
