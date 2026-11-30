//! What keeps this computer's hypervisor from running, as the host read it, and the words that
//! name only those causes.
//!
//! A computer runs no hypervisor for one of three reasons: the processor's virtualization is
//! off in the firmware, the operating system's feature that brings the hypervisor is off, or
//! the boot configuration keeps the hypervisor from starting. Telling the user all three when
//! only one is true sends them looking for the other two. In #1065 the user had the firmware
//! and the feature on already, turned on an unrelated feature, and only the boot configuration
//! (`hypervisorlaunchtype Off`) was the cause.
//!
//! So the host reads each of them when a start fails because no hypervisor runs
//! ([`crate::session::GuestLauncher::host_virtualization`]), and the reading travels with the
//! start failure's reason as a tag ([`with_reading`]), which every surface that shows the
//! reason already receives. Each surface then names only the causes the reading found
//! ([`crate::start_failure::virtualization_text`]). When nothing could be read, or nothing
//! read explains it, the surfaces name all three, as before.
//!
//! Nothing here names an operating system API: each platform reads the values its own way
//! and hands them over as a [`HostVirtualization`].

use std::fmt;

/// One value the host tried to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading<T> {
    /// The host read it.
    Known(T),
    /// The host could not read it, or it cannot be read in this state (the platform logs why).
    Unknown,
}

impl<T: Copy> Reading<T> {
    /// The value, when it was read.
    pub fn known(self) -> Option<T> {
        match self {
            Reading::Known(value) => Some(value),
            Reading::Unknown => None,
        }
    }
}

/// What the boot configuration says about starting the hypervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HypervisorLaunch {
    /// The hypervisor is kept from starting.
    Off,
    /// The hypervisor starts when the computer starts.
    Auto,
    /// Any other value, or none set.
    Other,
}

/// The host's virtualization, as read when a start failed because no hypervisor runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostVirtualization {
    /// Whether the processor's virtualization is on in the computer's firmware.
    pub firmware_virtualization: Reading<bool>,
    /// Whether the operating system's feature that brings the hypervisor is on.
    pub vm_platform_feature: Reading<bool>,
    /// What the boot configuration of the running system says about starting the hypervisor.
    pub hypervisor_launch: Reading<HypervisorLaunch>,
    /// Whether a hypervisor runs now.
    pub hypervisor_running: bool,
}

impl HostVirtualization {
    /// Nothing read: what a host that cannot read any of it reports.
    pub fn unknown() -> HostVirtualization {
        HostVirtualization {
            firmware_virtualization: Reading::Unknown,
            vm_platform_feature: Reading::Unknown,
            hypervisor_launch: Reading::Unknown,
            hypervisor_running: false,
        }
    }

    /// The causes the reading shows to be true, in the order the user fixes them: the
    /// firmware first, since the others do nothing until it is on. Empty when nothing read
    /// is a cause, as when nothing could be read.
    pub fn causes(&self) -> Vec<VirtualizationCause> {
        let mut causes = Vec::new();
        if self.firmware_virtualization == Reading::Known(false) {
            causes.push(VirtualizationCause::FirmwareOff);
        }
        if self.vm_platform_feature == Reading::Known(false) {
            causes.push(VirtualizationCause::PlatformFeatureOff);
        }
        if self.hypervisor_launch == Reading::Known(HypervisorLaunch::Off) {
            causes.push(VirtualizationCause::HypervisorLaunchOff);
        }
        causes
    }

    /// The causes to tell the user: the ones found, or all three when none was.
    pub fn causes_to_name(&self) -> Vec<VirtualizationCause> {
        let found = self.causes();
        if found.is_empty() {
            VirtualizationCause::ALL.to_vec()
        } else {
            found
        }
    }

    /// The reading as the tag a reason carries, such as
    /// `[virtualization: firmware=on, platform_feature=on, hypervisor_launch=off,
    /// hypervisor_running=no]`.
    pub fn tag(&self) -> String {
        let on_off = |reading: Reading<bool>| match reading {
            Reading::Known(true) => "on",
            Reading::Known(false) => "off",
            Reading::Unknown => UNKNOWN,
        };
        let launch = match self.hypervisor_launch {
            Reading::Known(HypervisorLaunch::Off) => "off",
            Reading::Known(HypervisorLaunch::Auto) => "auto",
            Reading::Known(HypervisorLaunch::Other) => "other",
            Reading::Unknown => UNKNOWN,
        };
        format!(
            "{TAG_START}{FIRMWARE}={}, {FEATURE}={}, {LAUNCH}={launch}, {RUNNING}={}]",
            on_off(self.firmware_virtualization),
            on_off(self.vm_platform_feature),
            if self.hypervisor_running { "yes" } else { "no" },
        )
    }

    /// The reading a reason carries ([`with_reading`]), from its first line; `None` when it
    /// carries none. A value this build does not know reads as unknown.
    pub fn from_reason(reason: &str) -> Option<HostVirtualization> {
        let first = reason.lines().next().unwrap_or_default();
        let start = first.rfind(TAG_START)? + TAG_START.len();
        let body = &first[start..];
        let body = &body[..body.find(']')?];
        let mut reading = HostVirtualization::unknown();
        for pair in body.split(',') {
            let Some((key, value)) = pair.trim().split_once('=') else {
                continue;
            };
            let on_off = || match value {
                "on" => Reading::Known(true),
                "off" => Reading::Known(false),
                _ => Reading::Unknown,
            };
            match key {
                FIRMWARE => reading.firmware_virtualization = on_off(),
                FEATURE => reading.vm_platform_feature = on_off(),
                LAUNCH => {
                    reading.hypervisor_launch = match value {
                        "off" => Reading::Known(HypervisorLaunch::Off),
                        "auto" => Reading::Known(HypervisorLaunch::Auto),
                        "other" => Reading::Known(HypervisorLaunch::Other),
                        _ => Reading::Unknown,
                    }
                }
                RUNNING => reading.hypervisor_running = value == "yes",
                _ => {}
            }
        }
        Some(reading)
    }
}

impl fmt::Display for HostVirtualization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.tag())
    }
}

/// What the tag starts with.
const TAG_START: &str = "[virtualization: ";
/// The tag's keys.
const FIRMWARE: &str = "firmware";
const FEATURE: &str = "platform_feature";
const LAUNCH: &str = "hypervisor_launch";
const RUNNING: &str = "hypervisor_running";
/// The tag's word for a value that was not read.
const UNKNOWN: &str = "unknown";

/// `why` with `reading`'s tag at the end of its first line, where every surface that reads a
/// reason's first line finds it. The lines after it stay as they are.
pub fn with_reading(why: &str, reading: &HostVirtualization) -> String {
    let (first, rest) = match why.split_once('\n') {
        Some((first, rest)) => (first, Some(rest)),
        None => (why, None),
    };
    let mut tagged = format!("{} {}", first.trim_end(), reading.tag());
    if let Some(rest) = rest {
        tagged.push('\n');
        tagged.push_str(rest);
    }
    tagged
}

/// One thing that keeps the hypervisor from running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VirtualizationCause {
    /// The processor's virtualization (Intel VT-x or AMD-V) is off in the firmware.
    FirmwareOff,
    /// The feature that brings the hypervisor (Virtual Machine Platform) is off.
    PlatformFeatureOff,
    /// The boot configuration keeps the hypervisor from starting (`hypervisorlaunchtype Off`).
    HypervisorLaunchOff,
}

impl VirtualizationCause {
    /// Every cause, in the order the user fixes them.
    pub const ALL: [VirtualizationCause; 3] = [
        VirtualizationCause::FirmwareOff,
        VirtualizationCause::PlatformFeatureOff,
        VirtualizationCause::HypervisorLaunchOff,
    ];

    /// The cause's name in `dsa status --json` (`virtualization_causes`), which the settings
    /// apps turn into their own sentences.
    pub fn as_str(self) -> &'static str {
        match self {
            VirtualizationCause::FirmwareOff => "firmware_virtualization_off",
            VirtualizationCause::PlatformFeatureOff => "vm_platform_feature_off",
            VirtualizationCause::HypervisorLaunchOff => "hypervisor_launch_off",
        }
    }

    /// The cause [`VirtualizationCause::as_str`] names; `None` for a name this build does not
    /// know.
    pub fn from_name(name: &str) -> Option<VirtualizationCause> {
        VirtualizationCause::ALL
            .into_iter()
            .find(|cause| cause.as_str() == name)
    }
}

/// The causes a surface names for a status's last reason: `None` when the reason is not that
/// virtualization is off; otherwise the causes its reading found, or all three when it carries
/// no reading or the reading found none.
pub fn causes_in_reason(reason: &str) -> Option<Vec<VirtualizationCause>> {
    if !crate::start_failure::virtualization_off(reason) {
        return None;
    }
    Some(
        HostVirtualization::from_reason(reason)
            .map(|reading| reading.causes_to_name())
            .unwrap_or_else(|| VirtualizationCause::ALL.to_vec()),
    )
}
