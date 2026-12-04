//! The computer's power as Windows reports it, for the guests' battery state.
//!
//! [`from_system_status`] reads the fields of Windows' `SYSTEM_POWER_STATUS`. [`watch_power`]
//! reads them when Windows says the power changed (the power source, the battery's charge,
//! battery or energy saver, the battery's charging state) and hands each change to the
//! service's [`PowerHub`], which tells every running Android. [`follow`] keeps that watch and
//! also reads the computer's physical memory ([`read_memory`]) and tells the hub when the
//! computer runs short of it, so every Android gives back what it can spare.

use dsa_host_core::power::PowerState;

/// `SYSTEM_POWER_STATUS.ACLineStatus`: on AC power.
const AC_ONLINE: u8 = 1;
/// A field Windows does not know.
const UNKNOWN: u8 = 255;
/// `SYSTEM_POWER_STATUS.BatteryFlag` bits.
const BATTERY_CHARGING: u8 = 8;
const NO_BATTERY: u8 = 128;
/// `SYSTEM_POWER_STATUS.SystemStatusFlag`: battery saver is on.
const SAVER_ON: u8 = 1;

/// The power state for the fields of a `SYSTEM_POWER_STATUS`. A computer without a battery,
/// or one whose battery Windows cannot read, is a full battery on AC power.
pub fn from_system_status(
    ac_line_status: u8,
    battery_flag: u8,
    battery_life_percent: u8,
    system_status_flag: u8,
) -> PowerState {
    let power_saver = system_status_flag & SAVER_ON != 0;
    if battery_flag == UNKNOWN || battery_flag & NO_BATTERY != 0 {
        return PowerState {
            power_saver,
            ..PowerState::MAINS_ONLY
        };
    }
    let charging = battery_flag & BATTERY_CHARGING != 0;
    PowerState {
        // A charging battery means AC power even when Windows cannot say so directly.
        ac_online: ac_line_status == AC_ONLINE || (ac_line_status == UNKNOWN && charging),
        battery_present: true,
        // 255 when Windows does not know the charge.
        battery_percent: battery_life_percent.min(100),
        charging,
        power_saver,
    }
}

/// The computer's power now, or `None` when Windows cannot say.
#[cfg(windows)]
pub fn read() -> Option<PowerState> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // SAFETY: a plain structure Windows fills in.
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: a valid pointer to that structure.
    if unsafe { GetSystemPowerStatus(&mut status) } == 0 {
        return None;
    }
    Some(from_system_status(
        status.ACLineStatus,
        status.BatteryFlag,
        status.BatteryLifePercent,
        status.SystemStatusFlag,
    ))
}

/// What this computer says about itself, as Windows reports it.
pub struct ComputerFacts;

impl dsa_host_core::host_facts::HostFacts for ComputerFacts {
    fn physical_memory_kb(&self) -> Option<u64> {
        #[cfg(windows)]
        {
            read_memory().map(|(total_kb, _)| total_kb)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    fn installed_memory_kb(&self) -> Option<u64> {
        #[cfg(windows)]
        {
            read_installed_memory_kb()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

/// The computer's physical memory, total and available, in KiB, or `None` when Windows
/// cannot say.
#[cfg(windows)]
pub fn read_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a plain structure Windows fills in.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a valid pointer to that structure, its length set as Windows requires.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    Some((status.ullTotalPhys / 1024, status.ullAvailPhys / 1024))
}

/// The memory the computer is installed with, in KiB, as its firmware reports the modules
/// (`GetPhysicallyInstalledSystemMemory`): 32 GiB on a "32 GB" PC, where [`read_memory`] says
/// less, as the firmware and the graphics hardware keep some. `None` when Windows cannot say
/// (some virtual machines).
#[cfg(windows)]
pub fn read_installed_memory_kb() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory;
    let mut kb: u64 = 0;
    // SAFETY: a valid pointer to the 64-bit figure Windows fills in.
    let read = unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) };
    (read != 0 && kb > 0).then_some(kb)
}

/// How often [`follow`] reads the computer's memory. Windows has no notification for the
/// available share of memory crossing a line of the caller's choosing: its memory resource
/// notifications (`CreateMemoryResourceNotification`) take no threshold and signal at lines
/// Windows sets itself, while the guests are told at [`dsa_host_core::power::LOW_PERCENT`] and
/// [`dsa_host_core::power::CLEAR_PERCENT`]. A guest that hears of a change some seconds late
/// behaves the same.
pub const POLL: std::time::Duration = std::time::Duration::from_secs(10);

/// `GUID_ACDC_POWER_SOURCE`: a `SYSTEM_POWER_CONDITION` (0 AC, 1 battery, 2 a short-term
/// source such as a UPS).
pub const GUID_ACDC_POWER_SOURCE: u128 = 0x5d3e9a59_e9d5_4b00_a6bd_ff34ff516548;
/// `GUID_BATTERY_PERCENTAGE_REMAINING`: the charge, from 0 to 100.
pub const GUID_BATTERY_PERCENTAGE_REMAINING: u128 = 0xa7ad8041_b45a_4cae_87a3_eecbb468a9e1;
/// `GUID_POWER_SAVING_STATUS`: battery saver off (0) or on (1). Windows 11 24H2 keeps it for
/// older programs and reports energy saver through [`GUID_ENERGY_SAVER_STATUS`].
pub const GUID_POWER_SAVING_STATUS: u128 = 0xe00958c0_c213_4ace_ac77_fecced2eeea5;
/// `GUID_ENERGY_SAVER_STATUS` (Windows 11 24H2 and later): an `ENERGY_SAVER_STATUS`, off (0),
/// standard (1) or high savings (2). Its value is the one the Windows SDK's `winnt.h` (from
/// 10.0.26100) defines; `windows-sys` does not have it yet.
pub const GUID_ENERGY_SAVER_STATUS: u128 = 0x550e8400_e29b_41d4_a716_446655440000;

/// `ENERGY_SAVER_OFF`.
const ENERGY_SAVER_OFF: u32 = 0;
/// `PBT_POWERSETTINGCHANGE`: the type of a power setting notification.
pub const PBT_POWERSETTINGCHANGE: u32 = 0x8013;

/// What one power setting notification says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerSetting {
    /// The power source: AC (true) or not.
    AcPower(bool),
    /// The battery's charge, from 0 to 100.
    BatteryPercent(u8),
    /// Battery saver, as Windows before 11 24H2 reports it.
    BatterySaver(bool),
    /// Energy saver's level, as Windows 11 24H2 and later report it; 0 is off.
    EnergySaver(u32),
}

/// Reads a `POWERBROADCAST_SETTING` (the setting's GUID, the data's length, the data), as
/// Windows hands it to a power setting notification. `None` for a setting this does not follow
/// or data too short for it.
pub fn decode_setting(broadcast: &[u8]) -> Option<PowerSetting> {
    let guid = broadcast.get(..16)?;
    let length = u32::from_le_bytes(broadcast.get(16..20)?.try_into().ok()?) as usize;
    let data = broadcast.get(20..20usize.checked_add(length)?)?;
    let value = u32::from_le_bytes(data.get(..4)?.try_into().ok()?);
    // A GUID in memory: Data1, Data2 and Data3 little-endian, Data4 as it is.
    let data1 = u32::from_le_bytes(guid[0..4].try_into().ok()?);
    let data2 = u16::from_le_bytes(guid[4..6].try_into().ok()?);
    let data3 = u16::from_le_bytes(guid[6..8].try_into().ok()?);
    let data4 = u64::from_be_bytes(guid[8..16].try_into().ok()?);
    let guid = (u128::from(data1) << 96)
        | (u128::from(data2) << 80)
        | (u128::from(data3) << 64)
        | u128::from(data4);
    match guid {
        GUID_ACDC_POWER_SOURCE => Some(PowerSetting::AcPower(value == 0)),
        GUID_BATTERY_PERCENTAGE_REMAINING => {
            Some(PowerSetting::BatteryPercent(value.min(100) as u8))
        }
        GUID_POWER_SAVING_STATUS => Some(PowerSetting::BatterySaver(value != 0)),
        GUID_ENERGY_SAVER_STATUS => Some(PowerSetting::EnergySaver(value)),
        _ => None,
    }
}

/// What the power setting notifications have said so far, laid over what
/// `GetSystemPowerStatus` reads. Its battery saver flag does not follow Windows 11 24H2's
/// energy saver, so the saver comes from the notifications: energy saver once Windows has
/// reported it, battery saver before that, and the read flag until either has come.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PowerSettings {
    battery_saver: Option<bool>,
    energy_saver: Option<u32>,
}

impl PowerSettings {
    /// Takes in one notification. The power source and the charge are read again with the
    /// rest, so only the saver is kept.
    pub fn take(&mut self, setting: PowerSetting) {
        match setting {
            PowerSetting::AcPower(_) | PowerSetting::BatteryPercent(_) => {}
            PowerSetting::BatterySaver(on) => self.battery_saver = Some(on),
            PowerSetting::EnergySaver(level) => self.energy_saver = Some(level),
        }
    }

    /// Whether the host saves energy: any energy saver level but off, or battery saver.
    pub fn power_saver(&self, read: bool) -> bool {
        match (self.energy_saver, self.battery_saver) {
            (Some(level), _) => level != ENERGY_SAVER_OFF,
            (None, Some(on)) => on,
            (None, None) => read,
        }
    }

    /// The power state: `read` (from `GetSystemPowerStatus`, which alone says whether a
    /// battery is there and charging) with the saver the notifications said.
    pub fn apply(&self, read: PowerState) -> PowerState {
        PowerState {
            power_saver: self.power_saver(read.power_saver),
            ..read
        }
    }
}

/// The power watch's shared state: the hub, and what the notifications said, under a lock
/// that also keeps two notifications from handing the hub their reads out of order.
#[cfg(windows)]
struct PowerFollower {
    hub: std::sync::Arc<dsa_host_core::power::PowerHub>,
    settings: std::sync::Mutex<PowerSettings>,
}

#[cfg(windows)]
impl PowerFollower {
    /// Reads the power now, with `setting` taken in first, and hands it to the hub.
    fn changed(&self, setting: Option<PowerSetting>) {
        let mut settings = self.settings.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(setting) = setting {
            settings.take(setting);
        }
        if let Some(state) = read() {
            self.hub.update(settings.apply(state));
        }
    }
}

#[cfg(windows)]
unsafe extern "system" fn power_setting_callback(
    context: *const std::ffi::c_void,
    kind: u32,
    setting: *const std::ffi::c_void,
) -> u32 {
    if kind != PBT_POWERSETTINGCHANGE || setting.is_null() {
        return 0;
    }
    // SAFETY: for a power setting notification the setting is a POWERBROADCAST_SETTING: a
    // 16-byte GUID, a 32-bit length, and that many bytes of data.
    let broadcast = unsafe {
        let length = std::ptr::read_unaligned(setting.cast::<u8>().add(16).cast::<u32>());
        std::slice::from_raw_parts(setting.cast::<u8>(), 20 + length as usize)
    };
    // SAFETY: the context is the follower the watch keeps alive until it ends the
    // registrations.
    let follower = unsafe { &*(context as *const PowerFollower) };
    let decoded = decode_setting(broadcast);
    // A panic must not cross into Windows.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| follower.changed(decoded)));
    0
}

#[cfg(windows)]
#[link(name = "powrprof")]
extern "system" {
    fn PowerSettingRegisterNotification(
        setting: *const windows_sys::core::GUID,
        flags: u32,
        recipient: *const std::ffi::c_void,
        handle: *mut *mut std::ffi::c_void,
    ) -> u32;
    fn PowerSettingUnregisterNotification(handle: *mut std::ffi::c_void) -> u32;
}

/// Windows' notifications of the computer's power, handed to a hub for as long as this lives.
/// Nothing reads the power between them.
#[cfg(windows)]
pub struct PowerWatch {
    handles: Vec<*mut std::ffi::c_void>,
    /// The battery whose charging state is followed, and the handler's token.
    battery: Option<(windows::Devices::Power::Battery, i64)>,
    /// The callbacks' context; freed only after every registration ends.
    follower: *mut PowerFollower,
    /// The parameters Windows was handed, kept for as long as the registrations.
    _params: Box<DeviceNotifySubscribeParameters>,
}

// SAFETY: the handles and the follower are used only to end the registrations, from whichever
// thread drops the watch; the hub behind the follower is shared across threads already, and
// the battery is an agile WinRT object.
#[cfg(windows)]
unsafe impl Send for PowerWatch {}

/// Starts handing the computer's power to `hub` whenever Windows says it changed, until the
/// watch is dropped. Windows calls each registration back at once with the setting's value
/// now, so the hub hears the power as it is when this returns.
///
/// The power source, the charge and the saver come from power setting notifications. Whether
/// the battery charges comes from the battery's own report (`Battery.ReportUpdated`), which
/// Windows raises at once when the battery starts or stops charging, also at a full charge with
/// the power source and the charge unchanged.
#[cfg(windows)]
pub fn watch_power(
    hub: std::sync::Arc<dsa_host_core::power::PowerHub>,
) -> Result<PowerWatch, String> {
    let follower = Box::into_raw(Box::new(PowerFollower {
        hub,
        settings: std::sync::Mutex::new(PowerSettings::default()),
    }));
    let params = Box::new(DeviceNotifySubscribeParameters {
        callback: power_setting_callback,
        context: follower.cast(),
    });
    let mut watch = PowerWatch {
        handles: Vec::new(),
        battery: None,
        follower,
        _params: params,
    };
    let required = [
        (GUID_ACDC_POWER_SOURCE, "the power source"),
        (GUID_BATTERY_PERCENTAGE_REMAINING, "the battery's charge"),
        (GUID_POWER_SAVING_STATUS, "battery saver"),
    ];
    for (guid, what) in required {
        match register_setting(guid, &watch._params) {
            Ok(handle) => watch.handles.push(handle),
            // Dropping the watch ends what was registered and frees the follower.
            Err(code) => {
                return Err(format!(
                    "registering for notifications of {what}: {}",
                    std::io::Error::from_raw_os_error(code as i32)
                ))
            }
        }
    }
    // Windows before 11 24H2 does not know energy saver's setting, and has battery saver,
    // registered above, in its place.
    if let Ok(handle) = register_setting(GUID_ENERGY_SAVER_STATUS, &watch._params) {
        watch.handles.push(handle);
    }
    watch.battery = match follow_charging(follower) {
        Ok(battery) => Some(battery),
        Err(why) => {
            eprintln!("power: Android will hear the battery's charging state only with its charge or power source: {why}");
            None
        }
    };
    Ok(watch)
}

#[cfg(windows)]
fn register_setting(
    guid: u128,
    params: &DeviceNotifySubscribeParameters,
) -> Result<*mut std::ffi::c_void, u32> {
    let guid = windows_sys::core::GUID::from_u128(guid);
    let mut handle: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: the parameters and their context outlive the registration, which the watch ends.
    let code = unsafe {
        PowerSettingRegisterNotification(
            &guid,
            DEVICE_NOTIFY_CALLBACK,
            (params as *const DeviceNotifySubscribeParameters).cast(),
            &mut handle,
        )
    };
    if code == 0 {
        Ok(handle)
    } else {
        Err(code)
    }
}

/// Hands the follower every change of the computer's batteries' report (charging, idle,
/// discharging, gone).
#[cfg(windows)]
fn follow_charging(
    follower: *mut PowerFollower,
) -> windows::core::Result<(windows::Devices::Power::Battery, i64)> {
    use windows::core::IInspectable;
    use windows::Devices::Power::Battery;
    use windows::Foundation::TypedEventHandler;
    let battery = Battery::AggregateBattery()?;
    // The follower's address, carried as a number so the handler can be sent to WinRT's
    // threads; the watch removes the handler before it frees the follower.
    let follower = follower as usize;
    let token = battery.ReportUpdated(&TypedEventHandler::<Battery, IInspectable>::new(
        move |_, _| {
            // SAFETY: the follower lives until the watch has removed this handler.
            let follower = unsafe { &*(follower as *const PowerFollower) };
            let _ =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| follower.changed(None)));
            Ok(())
        },
    ))?;
    Ok((battery, token))
}

#[cfg(windows)]
impl Drop for PowerWatch {
    fn drop(&mut self) {
        if let Some((battery, token)) = self.battery.take() {
            let _ = battery.RemoveReportUpdated(token);
        }
        // SAFETY: the registrations made in watch_power; once they end no callback runs, so
        // the follower can be freed.
        unsafe {
            for handle in self.handles.drain(..) {
                PowerSettingUnregisterNotification(handle);
            }
            drop(Box::from_raw(self.follower));
        }
    }
}

/// Follows the computer's power through [`watch_power`] and reads its memory every [`POLL`]
/// until `stop` is set, handing both to `hub`, which passes on only what changed.
#[cfg(windows)]
pub fn follow(
    hub: std::sync::Arc<dsa_host_core::power::PowerHub>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    let _power = match watch_power(std::sync::Arc::clone(&hub)) {
        Ok(watch) => Some(watch),
        Err(why) => {
            eprintln!("power: Android will not hear when the computer's power changes: {why}");
            None
        }
    };
    let mut pressure = dsa_host_core::power::MemoryPressure::new();
    while !stop.load(Ordering::Relaxed) {
        if let Some((total_kb, available_kb)) = read_memory() {
            pressure.observe(&hub, total_kb, available_kb);
        }
        std::thread::sleep(POLL);
    }
}

/// What a suspend or resume notification from Windows says: the hosts' shared sleep events.
pub use dsa_host_core::power::{SleepEvent, SLEEP_WAIT};

/// `PBT_APMSUSPEND`.
const PBT_APMSUSPEND: u32 = 0x4;
/// `PBT_APMRESUMESUSPEND`: woke, and a person is there.
const PBT_APMRESUMESUSPEND: u32 = 0x7;
/// `PBT_APMRESUMEAUTOMATIC`: woke, whatever woke it. Always sent on waking.
const PBT_APMRESUMEAUTOMATIC: u32 = 0x12;

/// The event a power broadcast type of a suspend and resume notification stands for, or
/// `None` for one that says neither.
pub fn sleep_event(broadcast_type: u32) -> Option<SleepEvent> {
    match broadcast_type {
        PBT_APMSUSPEND => Some(SleepEvent::Sleeping),
        PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => Some(SleepEvent::Woke),
        _ => None,
    }
}

/// Hands `event` to `hub`: before the computer sleeps every Android writes its data, waited
/// for at most [`SLEEP_WAIT`]; when it wakes every Android has its clock set.
pub fn on_sleep_event(hub: &dsa_host_core::power::PowerHub, event: SleepEvent) {
    hub.on_sleep_event(event);
}

/// `DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS`.
#[cfg(windows)]
#[repr(C)]
struct DeviceNotifySubscribeParameters {
    callback:
        unsafe extern "system" fn(*const std::ffi::c_void, u32, *const std::ffi::c_void) -> u32,
    context: *mut std::ffi::c_void,
}

#[cfg(windows)]
#[link(name = "powrprof")]
extern "system" {
    fn PowerRegisterSuspendResumeNotification(
        flags: u32,
        recipient: *const std::ffi::c_void,
        handle: *mut *mut std::ffi::c_void,
    ) -> u32;
    fn PowerUnregisterSuspendResumeNotification(handle: *mut std::ffi::c_void) -> u32;
}

/// `DEVICE_NOTIFY_CALLBACK`.
#[cfg(windows)]
const DEVICE_NOTIFY_CALLBACK: u32 = 2;

/// Windows' suspend and resume notifications, handed to a hub for as long as this lives.
/// They come for sleep, hibernation and, on a computer with modern standby, when it goes
/// from the screen being off into its sleep.
#[cfg(windows)]
pub struct SleepWatch {
    handle: *mut std::ffi::c_void,
    /// The callback's context; freed only after the registration ends.
    context: *mut std::sync::Arc<dsa_host_core::power::PowerHub>,
    /// The parameters Windows was handed, kept for as long as the registration.
    _params: Box<DeviceNotifySubscribeParameters>,
}

// SAFETY: the handle and context are used only to end the registration, from whichever thread
// drops the watch; the hub behind the context is shared across threads already.
#[cfg(windows)]
unsafe impl Send for SleepWatch {}

#[cfg(windows)]
unsafe extern "system" fn sleep_callback(
    context: *const std::ffi::c_void,
    broadcast_type: u32,
    _setting: *const std::ffi::c_void,
) -> u32 {
    if let Some(event) = sleep_event(broadcast_type) {
        // SAFETY: the context is the hub the watch keeps alive until it ends the registration.
        let hub = unsafe { &*(context as *const std::sync::Arc<dsa_host_core::power::PowerHub>) };
        // A panic must not cross into Windows.
        let _ =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_sleep_event(hub, event)));
    }
    0
}

/// Starts handing Windows' suspend and resume notifications to `hub`, until the watch is
/// dropped.
#[cfg(windows)]
pub fn watch_sleep(
    hub: std::sync::Arc<dsa_host_core::power::PowerHub>,
) -> Result<SleepWatch, String> {
    let context = Box::into_raw(Box::new(hub));
    let params = Box::new(DeviceNotifySubscribeParameters {
        callback: sleep_callback,
        context: context.cast(),
    });
    let mut handle: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: the parameters and the context outlive the registration, which the watch ends.
    let code = unsafe {
        PowerRegisterSuspendResumeNotification(
            DEVICE_NOTIFY_CALLBACK,
            (&*params as *const DeviceNotifySubscribeParameters).cast(),
            &mut handle,
        )
    };
    if code != 0 {
        // SAFETY: made above and never handed out.
        drop(unsafe { Box::from_raw(context) });
        return Err(format!(
            "registering for suspend and resume notifications: {}",
            std::io::Error::from_raw_os_error(code as i32)
        ));
    }
    Ok(SleepWatch {
        handle,
        context,
        _params: params,
    })
}

#[cfg(windows)]
impl Drop for SleepWatch {
    fn drop(&mut self) {
        // SAFETY: the registration made in watch_sleep; once it ends no callback runs, so the
        // context can be freed.
        unsafe {
            PowerUnregisterSuspendResumeNotification(self.handle);
            drop(Box::from_raw(self.context));
        }
    }
}
