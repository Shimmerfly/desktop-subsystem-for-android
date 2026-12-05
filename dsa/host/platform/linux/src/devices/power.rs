//! The computer's power, as the user's Android sees it: AC or battery, the charge, the power
//! saver, the host's sleep, and the host's memory running short.
//!
//! The power comes from UPower's display device, the battery the desktop shows, and the power
//! saver from power-profiles-daemon; where neither runs, from `/sys/class/power_supply`. The
//! sleep comes from logind: DSA holds a delay inhibitor, so before the computer sleeps each
//! Android is told and puts its data on disk, and the sleep waits for it (as long as logind's
//! `InhibitDelayMaxSec` allows). The memory comes from `/proc/meminfo`.
//!
//! The power is read again only when it changes: UPower's and power-profiles-daemon's
//! `PropertiesChanged`, or without them the kernel's uevents for the power supplies.
//!
//! The memory is read again only on the kernel's word, never on a timer. The kernel has no
//! event for the share of memory available crossing a line the caller chooses, so the share
//! (short below 10 percent available, no longer short from 20 percent) is read when the kernel
//! says memory got tight or came back:
//!
//! - its pressure stall trigger ([`PSI_TRIGGER`], `Documentation/accounting/psi.rst`), which
//!   wakes the follower when tasks wait for memory for 70 ms within a second, the line
//!   Android's low memory killer starts at. Memory gets tight that way: the kernel reclaims
//!   and tasks stall. So the host turns short when tasks stall and less than 10 percent is
//!   available, which is later than the 10 percent line alone when the line is crossed
//!   without any stall, and never earlier;
//! - while the host is short, each process that exits (the kernel's process connector),
//!   since that is when memory comes back. So it turns no longer short at the first process
//!   exit after 20 percent is available again, rather than up to 10 seconds after.
//!
//! A kernel without pressure stall information (built without `CONFIG_PSI`, or booted with
//! `psi=0`) has no `/proc/pressure/memory`, or refuses the trigger, so there is no event to
//! wait on at all. There, and only there, the memory is read every [`POLL_WITHOUT_PSI`] as it
//! was before the trigger, so the guest still hears when the host runs short. The choice is
//! made once, when the follower starts ([`MemoryWatch::choose`]).
//!
//! cgroup v2's `memory.events` is not used: the root cgroup has none, and the others raise
//! events only against limits a user set (`Documentation/admin-guide/cgroup-v2.rst`), which
//! say nothing of the computer's memory as a whole.
//!
//! These run in the service, which owns the sessions the [`PowerHub`] hands them to.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use dsa_host_core::power::{MemoryPressure, PowerHub, PowerState, SleepEvent};
use zbus::blocking::Connection;

use super::dbus::proxy;

/// The kernel's memory pressure trigger: wake when some task waits for memory for 70 ms (in
/// microseconds) within a window of a second, as Android's low memory killer does.
pub const PSI_TRIGGER: &str = "some 70000 1000000";

/// Where the kernel takes the trigger and raises it.
pub const PSI_MEMORY: &str = "/proc/pressure/memory";

/// How often the memory is read on a kernel without pressure stall information, which has no
/// event to wait on. Never used where the trigger is taken.
pub const POLL_WITHOUT_PSI: Duration = Duration::from_secs(10);

/// The kernel's process connector: its netlink group and the events of interest.
const CN_IDX_PROC: u32 = 1;
const CN_VAL_PROC: u32 = 1;
const PROC_CN_MCAST_LISTEN: u32 = 1;
const PROC_CN_MCAST_IGNORE: u32 = 2;
const PROC_EVENT_EXIT: u32 = 0x8000_0000;
/// The netlink header, then the connector's: where a process event starts.
const PROC_EVENT_AT: usize = 16 + 20;

/// Where the kernel shows the power supplies.
const POWER_SUPPLY: &str = "/sys/class/power_supply";

/// How long the guests get to put their data on disk before the computer sleeps: the same
/// limit on every host, well inside logind's default `InhibitDelayMaxSec`.
pub use dsa_host_core::power::SLEEP_WAIT;

const UPOWER: &str = "org.freedesktop.UPower";

/// UPower's device states.
const STATE_CHARGING: u32 = 1;
const STATE_FULLY_CHARGED: u32 = 4;
const STATE_PENDING_CHARGE: u32 = 5;

/// The power as UPower reports it.
pub fn from_upower(
    on_battery: bool,
    present: bool,
    percentage: f64,
    state: u32,
    power_saver: bool,
) -> PowerState {
    if !present {
        return PowerState {
            power_saver,
            ..PowerState::MAINS_ONLY
        };
    }
    let full = state == STATE_FULLY_CHARGED;
    PowerState {
        ac_online: !on_battery,
        battery_present: true,
        battery_percent: if full {
            100
        } else {
            percentage.round().clamp(0.0, 100.0) as u8
        },
        charging: !full
            && (state == STATE_CHARGING
                || (!on_battery && state == STATE_PENDING_CHARGE && percentage < 100.0)),
        power_saver,
    }
}

/// Whether power-profiles-daemon's active profile is its battery saver.
pub fn is_power_saver_profile(profile: &str) -> bool {
    profile == "power-saver"
}

/// Whether the power saver profile is on, from power-profiles-daemon under either of its bus
/// names. False where it does not run.
fn power_saver(system: &Connection) -> bool {
    active_profile(system).is_some_and(|profile| is_power_saver_profile(&profile))
}

fn active_profile(system: &Connection) -> Option<String> {
    for (service, path, interface) in [
        (
            "org.freedesktop.UPower.PowerProfiles",
            "/org/freedesktop/UPower/PowerProfiles",
            "org.freedesktop.UPower.PowerProfiles",
        ),
        (
            "net.hadess.PowerProfiles",
            "/net/hadess/PowerProfiles",
            "net.hadess.PowerProfiles",
        ),
    ] {
        let profile = proxy(system, service, path.into(), interface)
            .ok()
            .and_then(|p| p.get_property::<String>("ActiveProfile").ok());
        if profile.is_some() {
            return profile;
        }
    }
    None
}

fn read_upower(system: &Connection) -> Option<PowerState> {
    let root = proxy(system, UPOWER, "/org/freedesktop/UPower".into(), UPOWER).ok()?;
    let on_battery: bool = root.get_property("OnBattery").ok()?;
    let display = proxy(
        system,
        UPOWER,
        "/org/freedesktop/UPower/devices/DisplayDevice".into(),
        "org.freedesktop.UPower.Device",
    )
    .ok()?;
    let present: bool = display.get_property("IsPresent").unwrap_or(false);
    let percentage: f64 = display.get_property("Percentage").unwrap_or(100.0);
    let state: u32 = display.get_property("State").unwrap_or(0);
    Some(from_upower(
        on_battery,
        present,
        percentage,
        state,
        power_saver(system),
    ))
}

/// The power from the kernel's power supplies under `root` (`/sys/class/power_supply`).
pub fn read_power_supply(root: &Path) -> PowerState {
    let text = |dir: &Path, name: &str| {
        fs::read_to_string(dir.join(name))
            .map(|t| t.trim().to_string())
            .unwrap_or_default()
    };
    let mut ac_online = None;
    let mut battery: Option<(u8, String)> = None;
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let dir = entry.path();
        match text(&dir, "type").as_str() {
            "Mains" | "USB" => {
                if text(&dir, "online") == "1" {
                    ac_online = Some(true);
                } else if ac_online.is_none() {
                    ac_online = Some(false);
                }
            }
            "Battery" if text(&dir, "scope") != "Device" && battery.is_none() => {
                let percent = text(&dir, "capacity").parse::<u8>().unwrap_or(100);
                battery = Some((percent.min(100), text(&dir, "status")));
            }
            _ => {}
        }
    }
    match battery {
        None => PowerState::MAINS_ONLY,
        Some((percent, status)) => {
            let discharging = status == "Discharging";
            PowerState {
                ac_online: ac_online.unwrap_or(!discharging),
                battery_present: true,
                battery_percent: percent,
                charging: status == "Charging",
                power_saver: false,
            }
        }
    }
}

/// The memory the computer has and the memory available, in KiB, from `/proc/meminfo`'s
/// text.
pub fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse().ok())
    };
    Some((field("MemTotal:")?, field("MemAvailable:")?))
}

/// The computer's power now: UPower's, else the kernel's power supplies.
fn read_power(system: Option<&Connection>) -> PowerState {
    system
        .and_then(read_upower)
        .unwrap_or_else(|| read_power_supply(Path::new(POWER_SUPPLY)))
}

/// Whether a `PropertiesChanged` came from UPower or power-profiles-daemon.
pub fn is_power_object(path: &str) -> bool {
    ["/org/freedesktop/UPower", "/net/hadess/PowerProfiles"]
        .iter()
        .any(|root| path == *root || path.starts_with(&format!("{root}/")))
}

/// Reads the power again at each `PropertiesChanged` under the object path `namespace` on
/// `system` (UPower's, which holds power-profiles-daemon's too, or the daemon's older one),
/// for as long as the bus stays. The bus passes on only those signals. Returns once it cannot
/// follow them.
fn follow_bus(system: &Connection, namespace: &str, hub: &PowerHub) -> Result<(), String> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.DBus.Properties")
        .and_then(|rule| rule.member("PropertiesChanged"))
        .and_then(|rule| rule.path_namespace(namespace.to_string()))
        .map_err(|e| e.to_string())?
        .build();
    let changes = zbus::blocking::MessageIterator::for_match_rule(rule, system, None)
        .map_err(|e| format!("the power's changes cannot be followed: {e}"))?;
    // Read after subscribing, so a change in between is not missed.
    hub.update(read_power(Some(system)));
    for message in changes.flatten() {
        let header = message.header();
        if header
            .path()
            .is_some_and(|path| is_power_object(path.as_str()))
        {
            hub.update(read_power(Some(system)));
        }
    }
    Ok(())
}

/// Reads the power supplies again at each uevent of the kernel's `power_supply` subsystem,
/// for as long as the process runs. Returns once the kernel's uevents cannot be read.
fn follow_uevents(hub: &PowerHub) -> Result<(), String> {
    // SAFETY: a netlink socket for the kernel's uevents; the result is checked.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            libc::NETLINK_KOBJECT_UEVENT,
        )
    };
    if fd < 0 {
        return Err(format!(
            "no uevent socket: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: a fresh descriptor nothing else owns.
    let fd = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    let raw = std::os::fd::AsRawFd::as_raw_fd(&fd);
    // SAFETY: a zeroed address of the right type, filled below.
    let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    // The kernel's own group of uevents.
    address.nl_groups = 1;
    // SAFETY: the socket and an address of its family, with its size.
    let bound = unsafe {
        libc::bind(
            raw,
            &address as *const libc::sockaddr_nl as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if bound < 0 {
        return Err(format!(
            "the uevents cannot be read: {}",
            std::io::Error::last_os_error()
        ));
    }
    hub.update(read_power(None));
    let mut buffer = vec![0u8; 8192];
    loop {
        // SAFETY: the buffer and its length describe the same memory.
        let read = unsafe { libc::recv(raw, buffer.as_mut_ptr().cast(), buffer.len(), 0) };
        if read < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if read <= 0 {
            return Err(format!(
                "the uevents ended: {}",
                std::io::Error::last_os_error()
            ));
        }
        if is_power_supply_uevent(&buffer[..read as usize]) {
            hub.update(read_power(None));
        }
    }
}

/// Whether a kernel uevent (NUL-separated `KEY=value` lines) is of a power supply.
pub fn is_power_supply_uevent(message: &[u8]) -> bool {
    message
        .split(|&b| b == 0)
        .any(|field| field == b"SUBSYSTEM=power_supply")
}

/// Follows the computer's power from its change events, on a thread of its own, and its memory
/// from the kernel's pressure and process events on this one, handing both to `hub`, which
/// passes on only what changed. The thread waits for those events for as long as the service
/// runs; `stop` ends it at the next one.
pub fn follow(hub: Arc<PowerHub>, stop: Arc<AtomicBool>) {
    let system = Connection::system()
        .ok()
        .filter(|system| read_upower(system).is_some());
    // UPower's objects, and power-profiles-daemon's under its older name where only that one
    // runs; without UPower, the kernel's power supplies.
    let mut watches: Vec<Option<&'static str>> = Vec::new();
    match &system {
        Some(bus) => {
            watches.push(Some("/org/freedesktop/UPower"));
            let older = proxy(
                bus,
                "net.hadess.PowerProfiles",
                "/net/hadess/PowerProfiles".into(),
                "net.hadess.PowerProfiles",
            )
            .ok()
            .and_then(|p| p.get_property::<String>("ActiveProfile").ok());
            if older.is_some() {
                watches.push(Some("/net/hadess/PowerProfiles"));
            }
        }
        None => watches.push(None),
    }
    for namespace in watches {
        let (hub, system) = (Arc::clone(&hub), system.clone());
        let spawned = thread::Builder::new()
            .name("dsa-power-changes".into())
            .spawn(move || {
                let followed = match (&system, namespace) {
                    (Some(system), Some(namespace)) => follow_bus(system, namespace, &hub),
                    _ => follow_uevents(&hub),
                };
                if let Err(why) = followed {
                    eprintln!(
                        "power: Android will not hear when the computer's power changes: {why}"
                    );
                }
            });
        if let Err(why) = spawned {
            eprintln!("power: the power's changes are not followed: {why}");
        }
    }
    let followed = match MemoryWatch::choose(Path::new(PSI_MEMORY)) {
        MemoryWatch::Trigger(trigger) => follow_memory(trigger, &hub, &stop),
        MemoryWatch::Poll { why } => {
            eprintln!(
                "power: the kernel has no memory pressure trigger ({why}); the memory is read \
                 every {} s instead",
                POLL_WITHOUT_PSI.as_secs()
            );
            poll_memory(&hub, &stop, POLL_WITHOUT_PSI, read_meminfo);
            Ok(())
        }
    };
    if let Err(why) = followed {
        eprintln!("power: Android will not hear when the computer runs short of memory: {why}");
    }
}

/// How the memory is followed, chosen once when the follower starts.
#[derive(Debug)]
pub enum MemoryWatch {
    /// The kernel took the pressure trigger: the memory is read on its events alone.
    Trigger(fs::File),
    /// The kernel has no pressure stall information or refused the trigger (`why`), so there is
    /// no event to wait on and the memory is read every [`POLL_WITHOUT_PSI`].
    Poll { why: String },
}

impl MemoryWatch {
    /// Sets [`PSI_TRIGGER`] on `psi` (`/proc/pressure/memory`). Where that file does not exist
    /// or the kernel refuses the trigger, the memory is read on a timer instead.
    pub fn choose(psi: &Path) -> MemoryWatch {
        use std::io::Write;
        let mut trigger = match fs::OpenOptions::new().read(true).write(true).open(psi) {
            Ok(trigger) => trigger,
            Err(e) => {
                return MemoryWatch::Poll {
                    why: format!("{} cannot be opened: {e}", psi.display()),
                }
            }
        };
        // The kernel reads the trigger up to its NUL (psi.rst's example writes it with the NUL).
        match trigger.write_all(format!("{PSI_TRIGGER}\0").as_bytes()) {
            Ok(()) => MemoryWatch::Trigger(trigger),
            Err(e) => MemoryWatch::Poll {
                why: format!("the kernel took no memory pressure trigger: {e}"),
            },
        }
    }
}

/// The computer's memory and the memory available, in KiB, from `/proc/meminfo`.
fn read_meminfo() -> Option<(u64, u64)> {
    fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|t| parse_meminfo(&t))
}

/// Reads the memory from `read` into `hub` now and every `every` until `stop` is set. Only for
/// a kernel with no pressure trigger, where nothing else says when the memory changed.
pub fn poll_memory(
    hub: &PowerHub,
    stop: &AtomicBool,
    every: Duration,
    mut read: impl FnMut() -> Option<(u64, u64)>,
) {
    let mut pressure = MemoryPressure::new();
    while !stop.load(Ordering::Relaxed) {
        if let Some((total_kb, available_kb)) = read() {
            pressure.observe(hub, total_kb, available_kb);
        }
        thread::sleep(every);
    }
}

/// Reads the computer's memory into `pressure` and `hub`.
fn read_memory(pressure: &mut MemoryPressure, hub: &PowerHub) {
    if let Some((total_kb, available_kb)) = read_meminfo() {
        pressure.observe(hub, total_kb, available_kb);
    }
}

/// Reads the memory now, and again each time the kernel says through `trigger` (the pressure
/// trigger [`MemoryWatch::choose`] set) that it got tight or, while the host is short, may have
/// come back. Returns only when the trigger fails.
fn follow_memory(trigger: fs::File, hub: &PowerHub, stop: &AtomicBool) -> Result<(), String> {
    use std::os::fd::AsRawFd;

    let mut pressure = MemoryPressure::new();
    read_memory(&mut pressure, hub);
    let mut exits: Option<ProcessExits> = None;
    let mut buffer = vec![0u8; 4096];
    while !stop.load(Ordering::Relaxed) {
        // Process exits matter only while the host is short: that is when memory coming back
        // ends it. Otherwise the kernel is not asked for them at all.
        if pressure.low() && exits.is_none() {
            exits = ProcessExits::open()
                .map_err(|why| eprintln!("power: {why}; short memory ends at the next stall"))
                .ok();
        } else if !pressure.low() {
            exits = None;
        }
        let mut fds = vec![libc::pollfd {
            fd: trigger.as_raw_fd(),
            events: libc::POLLPRI,
            revents: 0,
        }];
        if let Some(exits) = &exits {
            fds.push(libc::pollfd {
                fd: exits.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        // SAFETY: the descriptors live through the call, and the count is the slice's length.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("waiting for the memory's events failed: {error}"));
        }
        if fds[0].revents & libc::POLLERR != 0 {
            return Err("the kernel ended the memory pressure trigger".into());
        }
        let mut exited = false;
        if let (Some(exits), Some(fd)) = (&exits, fds.get(1)) {
            if fd.revents & libc::POLLIN != 0 {
                exited = exits.drain(&mut buffer);
            }
        }
        if fds[0].revents & libc::POLLPRI != 0 || exited {
            read_memory(&mut pressure, hub);
        }
    }
    Ok(())
}

/// The kernel's process connector, subscribed to while the host is short of memory, so each
/// process that exits wakes the follower. Dropping it unsubscribes.
struct ProcessExits {
    fd: std::os::fd::OwnedFd,
}

impl ProcessExits {
    fn open() -> Result<ProcessExits, String> {
        use std::os::fd::{AsRawFd, FromRawFd};
        // SAFETY: a netlink socket for the process connector; the result is checked.
        let raw = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                libc::NETLINK_CONNECTOR,
            )
        };
        if raw < 0 {
            return Err(format!(
                "no process connector socket: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: a fresh descriptor nothing else owns.
        let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(raw) };
        // SAFETY: a zeroed address of the right type, filled below.
        let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        address.nl_groups = CN_IDX_PROC;
        // SAFETY: the socket and an address of its family, with its size.
        let bound = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                &address as *const libc::sockaddr_nl as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if bound < 0 {
            return Err(format!(
                "the process connector cannot be joined: {}",
                std::io::Error::last_os_error()
            ));
        }
        let exits = ProcessExits { fd };
        exits.send(PROC_CN_MCAST_LISTEN)?;
        Ok(exits)
    }

    fn send(&self, op: u32) -> Result<(), String> {
        use std::os::fd::AsRawFd;
        let message = proc_connector_message(std::process::id(), op);
        // SAFETY: the buffer and its length describe the same memory.
        let sent = unsafe {
            libc::send(
                self.fd.as_raw_fd(),
                message.as_ptr().cast(),
                message.len(),
                0,
            )
        };
        if sent < 0 {
            return Err(format!(
                "the process connector refused: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    /// Reads every event waiting. True when a process exited among them.
    fn drain(&self, buffer: &mut [u8]) -> bool {
        use std::os::fd::AsRawFd;
        let mut exited = false;
        loop {
            // SAFETY: the buffer and its length describe the same memory.
            let read = unsafe {
                libc::recv(
                    self.fd.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    0,
                )
            };
            if read <= 0 {
                return exited;
            }
            exited |= is_process_exit(&buffer[..read as usize]);
        }
    }
}

impl Drop for ProcessExits {
    fn drop(&mut self) {
        // The kernel counts its listeners and stops making events when none is left.
        let _ = self.send(PROC_CN_MCAST_IGNORE);
    }
}

/// The message that asks the process connector for events (`op` listen) or stops them
/// (`op` ignore), from process `pid`: a netlink header, the connector's header, the op.
pub fn proc_connector_message(pid: u32, op: u32) -> Vec<u8> {
    let mut message = Vec::with_capacity(PROC_EVENT_AT + 4);
    let total = (PROC_EVENT_AT + 4) as u32;
    message.extend_from_slice(&total.to_ne_bytes());
    message.extend_from_slice(&(libc::NLMSG_DONE as u16).to_ne_bytes());
    message.extend_from_slice(&0u16.to_ne_bytes());
    message.extend_from_slice(&0u32.to_ne_bytes());
    message.extend_from_slice(&pid.to_ne_bytes());
    message.extend_from_slice(&CN_IDX_PROC.to_ne_bytes());
    message.extend_from_slice(&CN_VAL_PROC.to_ne_bytes());
    message.extend_from_slice(&0u32.to_ne_bytes());
    message.extend_from_slice(&0u32.to_ne_bytes());
    message.extend_from_slice(&4u16.to_ne_bytes());
    message.extend_from_slice(&0u16.to_ne_bytes());
    message.extend_from_slice(&op.to_ne_bytes());
    message
}

/// Whether a process connector message says a process exited.
pub fn is_process_exit(message: &[u8]) -> bool {
    message
        .get(PROC_EVENT_AT..PROC_EVENT_AT + 4)
        .and_then(|what| what.try_into().ok())
        .map(u32::from_ne_bytes)
        == Some(PROC_EVENT_EXIT)
}

/// Hands logind's sleep and wake to `hub` for as long as the process runs, on a thread of its
/// own. Fails when logind cannot be reached.
pub fn watch_sleep(hub: Arc<PowerHub>) -> Result<thread::JoinHandle<()>, String> {
    let system = Connection::system().map_err(|e| format!("the system bus: {e}"))?;
    let manager = proxy(
        &system,
        "org.freedesktop.login1",
        "/org/freedesktop/login1".into(),
        "org.freedesktop.login1.Manager",
    )?;
    let signals = manager
        .receive_signal("PrepareForSleep")
        .map_err(|e| format!("watching for sleep: {e}"))?;
    let inhibit = move || -> Option<zbus::zvariant::OwnedFd> {
        manager
            .call(
                "Inhibit",
                &(
                    "sleep",
                    "Desktop Subsystem for Android",
                    "Android saves its data before the computer sleeps",
                    "delay",
                ),
            )
            .map_err(|e| eprintln!("power: no sleep delay is held: {e}"))
            .ok()
    };
    thread::Builder::new()
        .name("dsa-sleep".into())
        .spawn(move || {
            let mut held = inhibit();
            for message in signals {
                let Ok(going) = message.body().deserialize::<bool>() else {
                    continue;
                };
                if going {
                    hub.on_sleep_event(SleepEvent::Sleeping);
                    // Releasing the delay lets the sleep go on.
                    held = None;
                } else {
                    hub.on_sleep_event(SleepEvent::Woke);
                    if held.is_none() {
                        held = inhibit();
                    }
                }
            }
            drop(held);
        })
        .map_err(|e| format!("cannot start the sleep watch: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr10_upowers_battery_reaches_the_guest() {
        let state = from_upower(true, true, 42.4, 2, true);
        assert_eq!(
            state,
            PowerState {
                ac_online: false,
                battery_present: true,
                battery_percent: 42,
                charging: false,
                power_saver: true,
            }
        );
        let charging = from_upower(false, true, 80.0, STATE_CHARGING, false);
        assert!(charging.ac_online && charging.charging);
        let full = from_upower(false, true, 99.6, STATE_FULLY_CHARGED, false);
        assert_eq!(full.battery_percent, 100);
        assert!(!full.charging);
    }

    #[test]
    fn fr10_battery_saver_caps_the_guest_refresh_rate_with_the_power_saver_profile() {
        use dsa_host_core::guest_refresh::refresh_rate;
        assert!(is_power_saver_profile("power-saver"));
        assert!(!is_power_saver_profile("balanced"));
        assert!(!is_power_saver_profile("performance"));
        let saver = from_upower(false, false, 0.0, 0, is_power_saver_profile("power-saver"));
        assert_eq!(refresh_rate(120, saver.power_saver), 60);
        let balanced = from_upower(false, false, 0.0, 0, is_power_saver_profile("balanced"));
        assert_eq!(refresh_rate(120, balanced.power_saver), 120);
    }

    #[test]
    fn fr10_the_power_is_read_again_on_its_own_change_events() {
        assert!(is_power_object("/org/freedesktop/UPower"));
        assert!(is_power_object(
            "/org/freedesktop/UPower/devices/DisplayDevice"
        ));
        assert!(is_power_object("/org/freedesktop/UPower/PowerProfiles"));
        assert!(is_power_object("/net/hadess/PowerProfiles"));
        assert!(!is_power_object("/org/freedesktop/UPowerX"));
        assert!(!is_power_object("/org/freedesktop/NetworkManager"));
        let battery = b"change@/devices/LNXSYSTM:00/PNP0C0A:00/power_supply/BAT0\0ACTION=change\0SUBSYSTEM=power_supply\0";
        assert!(is_power_supply_uevent(battery));
        let disk = b"change@/devices/virtual/block/loop0\0ACTION=change\0SUBSYSTEM=block\0";
        assert!(!is_power_supply_uevent(disk));
    }

    #[test]
    fn fr10_linuxs_sleep_waits_for_the_guests_at_most_two_seconds() {
        assert!(SLEEP_WAIT <= Duration::from_secs(2), "{SLEEP_WAIT:?}");
        // The wait logind's PrepareForSleep starts is the shared one: with no Android running
        // it does not hold the sleep at all.
        let hub = PowerHub::new();
        let started = std::time::Instant::now();
        assert!(hub.on_sleep_event(SleepEvent::Sleeping));
        assert!(hub.on_sleep_event(SleepEvent::Woke));
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn fr10_a_computer_without_a_battery_is_on_mains() {
        assert_eq!(
            from_upower(false, false, 0.0, 0, false),
            PowerState::MAINS_ONLY
        );
    }

    #[test]
    fn fr10_the_kernels_power_supplies_are_read_without_upower() {
        let root = std::env::temp_dir().join(format!("dsa-psu-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (dir, files) in [
            ("AC", vec![("type", "Mains"), ("online", "0")]),
            (
                "BAT0",
                vec![
                    ("type", "Battery"),
                    ("capacity", "57"),
                    ("status", "Discharging"),
                ],
            ),
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
            for (name, value) in files {
                fs::write(root.join(dir).join(name), value).unwrap();
            }
        }
        let state = read_power_supply(&root);
        assert!(!state.ac_online && state.battery_present && !state.charging);
        assert_eq!(state.battery_percent, 57);
        let _ = fs::remove_dir_all(root);
        assert_eq!(
            read_power_supply(Path::new("/nonexistent")),
            PowerState::MAINS_ONLY
        );
    }

    #[test]
    fn nfr3_the_memory_wakes_on_the_kernels_pressure_trigger_not_a_timer() {
        // A stall of 70 ms within a second, as psi.rst's trigger format has it.
        assert_eq!(PSI_TRIGGER, "some 70000 1000000");
        let fields: Vec<&str> = PSI_TRIGGER.split(' ').collect();
        assert_eq!(fields[0], "some");
        let (stall, window): (u64, u64) = (fields[1].parse().unwrap(), fields[2].parse().unwrap());
        assert!(stall < window);
        // The kernel takes windows from 500 ms to 10 s.
        assert!((500_000..=10_000_000).contains(&window));
    }

    #[test]
    fn nfr3_a_kernel_with_the_pressure_file_is_followed_by_its_trigger_not_a_timer() {
        // A file that takes the trigger stands for /proc/pressure/memory on a kernel with
        // pressure stall information.
        let psi = std::env::temp_dir().join(format!("dsa-psi-{}", std::process::id()));
        fs::write(&psi, b"").unwrap();
        let watch = MemoryWatch::choose(&psi);
        let written = fs::read(&psi).unwrap();
        let _ = fs::remove_file(&psi);
        assert!(matches!(watch, MemoryWatch::Trigger(_)), "{watch:?}");
        assert_eq!(written, format!("{PSI_TRIGGER}\0").into_bytes());
    }

    #[test]
    fn nfr3_a_kernel_without_the_pressure_file_reads_the_memory_on_a_timer() {
        let watch = MemoryWatch::choose(Path::new("/nonexistent/pressure/memory"));
        assert!(matches!(watch, MemoryWatch::Poll { .. }), "{watch:?}");
        assert_eq!(POLL_WITHOUT_PSI, Duration::from_secs(10));
    }

    #[test]
    fn nfr3_a_kernel_that_refuses_the_trigger_reads_the_memory_on_a_timer() {
        // /dev/full opens for writing and refuses every write, as a kernel booted with psi=0
        // refuses the trigger.
        let watch = MemoryWatch::choose(Path::new("/dev/full"));
        match watch {
            MemoryWatch::Poll { why } => assert!(why.contains("trigger"), "{why}"),
            other => panic!("the refused trigger was taken: {other:?}"),
        }
    }

    #[test]
    fn nfr3_without_the_trigger_the_memory_is_read_until_stopped_and_short_memory_is_told() {
        let hub = PowerHub::new();
        let stop = AtomicBool::new(false);
        let mut reads = 0;
        // 16 GiB with 1 GiB available: below the 10 percent line.
        poll_memory(&hub, &stop, Duration::from_millis(1), || {
            reads += 1;
            if reads == 3 {
                stop.store(true, Ordering::Relaxed);
            }
            Some((16 * 1024 * 1024, 1024 * 1024))
        });
        assert_eq!(reads, 3);
        assert!(hub.memory_low());
    }

    #[test]
    fn nfr3_the_process_connector_is_asked_for_exits_and_told_to_stop() {
        let listen = proc_connector_message(42, PROC_CN_MCAST_LISTEN);
        assert_eq!(listen.len(), 40);
        assert_eq!(u32::from_ne_bytes(listen[0..4].try_into().unwrap()), 40);
        assert_eq!(u32::from_ne_bytes(listen[12..16].try_into().unwrap()), 42);
        assert_eq!(
            u32::from_ne_bytes(listen[16..20].try_into().unwrap()),
            CN_IDX_PROC
        );
        assert_eq!(u16::from_ne_bytes(listen[32..34].try_into().unwrap()), 4);
        assert_eq!(u32::from_ne_bytes(listen[36..40].try_into().unwrap()), 1);
        let ignore = proc_connector_message(42, PROC_CN_MCAST_IGNORE);
        assert_eq!(u32::from_ne_bytes(ignore[36..40].try_into().unwrap()), 2);
    }

    #[test]
    fn nfr3_only_a_process_exit_reads_the_memory_again() {
        let event = |what: u32| {
            let mut message = vec![0u8; PROC_EVENT_AT];
            message.extend_from_slice(&what.to_ne_bytes());
            message.extend_from_slice(&[0u8; 32]);
            message
        };
        assert!(is_process_exit(&event(PROC_EVENT_EXIT)));
        // A fork (1) or an exec (2) gives nothing back.
        assert!(!is_process_exit(&event(1)));
        assert!(!is_process_exit(&event(2)));
        assert!(!is_process_exit(&[0u8; 8]));
    }

    #[test]
    fn nfr2_meminfo_gives_the_total_and_the_available_memory() {
        let text = "MemTotal:       16314280 kB\nMemFree:  1 kB\nMemAvailable:    8123456 kB\n";
        assert_eq!(parse_meminfo(text), Some((16_314_280, 8_123_456)));
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), None);
    }
}
