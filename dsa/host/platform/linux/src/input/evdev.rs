//! The game controllers under `/dev/input`, heard through the kernel's evdev interface.
//!
//! The compositor's own loop watches `/dev/input` with inotify ([`Gamepads::fd`],
//! [`Gamepads::hotplug`]): a device node that appears, or whose permissions udev has just set,
//! is looked at once, and one that is a game controller goes to the reader. The reader is a
//! thread that runs only while a controller is attached: it waits in epoll on the controllers'
//! device files and on the kernel's power supply uevents, reads each controller's events as they
//! come, and after each report (`SYN_REPORT`) tells [`dsa_host_core::gamepads::follow_events`]
//! every controller's state. A controller that goes away fails its read and leaves; the reader
//! ends with the last one. Nothing is read on a timer. A controller with a rumble motor plays
//! the guest's effects through the kernel's force feedback.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dsa_host_core::gamepads::{
    GamepadDetails, GamepadInfo, GamepadState, PadSignals, MAX_NAME, MAX_PADS,
};

use super::gamepad::{
    battery_of, codes, details, ends_report, is_event_node, is_gamepad, is_power_supply_uevent,
    state, AxisRange, RawPad,
};

const EV_KEY: u32 = 0x01;
const EV_ABS: u32 = 0x03;
const EV_FF: u32 = 0x15;
const FF_RUMBLE: u16 = 0x50;
const KEY_MAX: usize = 0x2ff;
const ABS_MAX: usize = 0x3f;

/// The folder of the device nodes.
const INPUT: &str = "/dev/input";

/// The reader's epoll tokens beside the controllers' pad IDs.
const WAKE_TOKEN: u64 = u64::MAX;
const UEVENT_TOKEN: u64 = u64::MAX - 1;

const fn ioc(dir: u64, nr: u64, size: u64) -> u64 {
    (dir << 30) | (size << 16) | ((b'E' as u64) << 8) | nr
}
const READ: u64 = 2;
const WRITE: u64 = 1;

fn eviocgbit(event: u32, len: usize) -> u64 {
    ioc(READ, 0x20 + u64::from(event), len as u64)
}
fn eviocgkey(len: usize) -> u64 {
    ioc(READ, 0x18, len as u64)
}
fn eviocgname(len: usize) -> u64 {
    ioc(READ, 0x06, len as u64)
}
fn eviocgphys(len: usize) -> u64 {
    ioc(READ, 0x07, len as u64)
}
fn eviocguniq(len: usize) -> u64 {
    ioc(READ, 0x08, len as u64)
}
fn eviocgabs(axis: u16) -> u64 {
    ioc(
        READ,
        0x40 + u64::from(axis),
        std::mem::size_of::<AbsInfo>() as u64,
    )
}
const EVIOCGID: u64 = ioc(READ, 0x02, 8);
const EVIOCSFF: u64 = ioc(WRITE, 0x80, std::mem::size_of::<FfEffect>() as u64);

// The kernel fills every field; only some are read.
#[allow(dead_code)]
#[repr(C)]
#[derive(Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// `struct ff_effect` on a 64-bit kernel: the union starts at 16 and is 32 bytes long.
#[allow(dead_code)]
#[repr(C)]
struct FfEffect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger: [u16; 2],
    replay: [u16; 2],
    padding: u16,
    union: [u64; 4],
}

#[allow(dead_code)]
#[repr(C)]
struct InputEvent {
    time: [i64; 2],
    kind: u16,
    code: u16,
    value: i32,
}

/// # Safety
/// `arg` must point at memory the request may read or write, as large as it says.
unsafe fn ioctl(file: &File, request: u64, arg: *mut libc::c_void) -> bool {
    libc::ioctl(file.as_raw_fd(), request as _, arg) >= 0
}

fn bit(bits: &[u8], index: usize) -> bool {
    bits.get(index / 8)
        .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
}

fn bits(file: &File, request: u64, len: usize) -> Vec<u8> {
    let mut bits = vec![0u8; len];
    // SAFETY: the buffer is `len` bytes, as the request says.
    if unsafe { ioctl(file, request, bits.as_mut_ptr().cast()) } {
        bits
    } else {
        vec![0u8; len]
    }
}

/// A string the kernel gives through `request` (a name, a place, a unique identifier).
fn text(file: &File, request: fn(usize) -> u64) -> String {
    let mut buffer = vec![0u8; 256];
    // SAFETY: the buffer is 256 bytes, as the request says.
    if !unsafe { ioctl(file, request(buffer.len()), buffer.as_mut_ptr().cast()) } {
        return String::new();
    }
    let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

/// The `capacity` file of the battery of the device behind `event` (`event3`), when the
/// kernel's driver reports one: under the HID device that holds the input device.
fn battery_file(event: &str) -> Option<PathBuf> {
    let device = std::fs::canonicalize(format!("/sys/class/input/{event}/device")).ok()?;
    for holder in device.ancestors().skip(1).take(3) {
        let Ok(supplies) = std::fs::read_dir(holder.join("power_supply")) else {
            continue;
        };
        for supply in supplies.flatten() {
            let capacity = supply.path().join("capacity");
            if capacity.exists() {
                return Some(capacity);
            }
        }
    }
    None
}

struct Pad {
    path: PathBuf,
    file: File,
    info: GamepadInfo,
    details: GamepadDetails,
    battery: Option<PathBuf>,
    axes: Vec<(u16, AxisRange)>,
    state: GamepadState,
    /// The force feedback effect uploaded for rumble, once one has been.
    effect: Option<i16>,
}

fn open(path: &Path) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .or_else(|_| {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(path)
        })
        .ok()
}

fn probe(path: &Path, pad_id: u32) -> Option<Pad> {
    let file = open(path)?;
    let keys = bits(&file, eviocgbit(EV_KEY, KEY_MAX / 8 + 1), KEY_MAX / 8 + 1);
    let abs = bits(&file, eviocgbit(EV_ABS, ABS_MAX / 8 + 1), ABS_MAX / 8 + 1);
    if !is_gamepad(
        bit(&keys, usize::from(codes::BTN_SOUTH)),
        bit(&abs, usize::from(codes::ABS_X)),
    ) {
        return None;
    }
    let ff = bits(&file, eviocgbit(EV_FF, 16), 16);
    let mut name = text(&file, eviocgname);
    while name.len() > MAX_NAME {
        name.pop();
    }
    let mut id = [0u16; 4];
    // SAFETY: `struct input_id` is four u16, eight bytes.
    unsafe { ioctl(&file, EVIOCGID, id.as_mut_ptr().cast()) };
    let mut axes = Vec::new();
    for axis in 0..=ABS_MAX as u16 {
        if !bit(&abs, usize::from(axis)) {
            continue;
        }
        let mut info = AbsInfo::default();
        // SAFETY: `info` is a `struct input_absinfo`.
        if unsafe { ioctl(&file, eviocgabs(axis), (&mut info as *mut AbsInfo).cast()) } {
            axes.push((
                axis,
                AxisRange {
                    minimum: info.minimum,
                    maximum: info.maximum,
                },
            ));
        }
    }
    let event = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let battery = battery_file(event);
    let percent = battery
        .as_ref()
        .and_then(|file| std::fs::read_to_string(file).ok())
        .and_then(|capacity| battery_of(&capacity));
    let mut pad = Pad {
        path: path.to_path_buf(),
        details: details(
            &text(&file, eviocguniq),
            &text(&file, eviocgphys),
            (id[0], id[1], id[2]),
            percent,
        ),
        file,
        info: GamepadInfo {
            pad_id,
            name,
            vendor_id: id[1],
            product_id: id[2],
            rumble: bit(&ff, usize::from(FF_RUMBLE)),
        },
        battery,
        axes,
        state: GamepadState {
            pad_id,
            ..GamepadState::default()
        },
        effect: None,
    };
    pad.state = pad.read_state()?;
    Some(pad)
}

impl Pad {
    /// Everything the controller holds now, read whole.
    fn read_state(&self) -> Option<GamepadState> {
        let keys = {
            let mut bits = vec![0u8; KEY_MAX / 8 + 1];
            // SAFETY: the buffer is as long as the request says.
            if !unsafe { ioctl(&self.file, eviocgkey(bits.len()), bits.as_mut_ptr().cast()) } {
                return None;
            }
            bits
        };
        let mut raw = RawPad::default();
        for code in 0x100..=KEY_MAX as u16 {
            if bit(&keys, usize::from(code)) {
                raw.held.push(code);
            }
        }
        for (axis, range) in &self.axes {
            let mut info = AbsInfo::default();
            // SAFETY: `info` is a `struct input_absinfo`.
            if unsafe {
                ioctl(
                    &self.file,
                    eviocgabs(*axis),
                    (&mut info as *mut AbsInfo).cast(),
                )
            } {
                raw.axes.push((*axis, info.value, *range));
            }
        }
        Some(state(self.info.pad_id, &raw))
    }

    /// Reads every event waiting. `Some(true)` when a report ended, so the state is read anew;
    /// `None` when the device is gone.
    fn drain(&mut self) -> Option<bool> {
        let size = std::mem::size_of::<InputEvent>();
        let mut buffer = vec![0u8; size * 64];
        let mut ended = false;
        loop {
            // SAFETY: reads at most the buffer's length into it.
            let read = unsafe {
                libc::read(
                    self.file.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            if read > 0 {
                ended |= ends_report(&buffer[..read as usize], size);
                continue;
            }
            if read == 0 {
                return None;
            }
            let error = std::io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EAGAIN) => break,
                Some(libc::EINTR) => continue,
                _ => return None,
            }
        }
        if ended {
            self.state = self.read_state()?;
        }
        Some(ended)
    }

    fn rumble(&mut self, strong: u16, weak: u16) {
        if !self.info.rumble {
            return;
        }
        let mut effect = FfEffect {
            kind: FF_RUMBLE,
            id: self.effect.unwrap_or(-1),
            direction: 0,
            trigger: [0; 2],
            replay: [0, 0],
            padding: 0,
            union: [u64::from(strong) | (u64::from(weak) << 16), 0, 0, 0],
        };
        // SAFETY: `effect` is a `struct ff_effect`; the kernel writes the effect's id back.
        if !unsafe { ioctl(&self.file, EVIOCSFF, (&mut effect as *mut FfEffect).cast()) } {
            return;
        }
        self.effect = Some(effect.id);
        let play = InputEvent {
            time: [0; 2],
            kind: EV_FF as u16,
            code: effect.id as u16,
            value: i32::from(strong != 0 || weak != 0),
        };
        // SAFETY: writes one whole `struct input_event`.
        unsafe {
            libc::write(
                self.file.as_raw_fd(),
                (&play as *const InputEvent).cast(),
                std::mem::size_of::<InputEvent>(),
            );
        }
    }

    fn read_battery(&mut self) -> bool {
        let percent = self
            .battery
            .as_ref()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .and_then(|capacity| battery_of(&capacity));
        let changed = percent != self.details.battery_percent;
        self.details.battery_percent = percent;
        changed
    }
}

struct Pads {
    list: BTreeMap<u32, Pad>,
    /// Whether the reader runs.
    reader: bool,
}

struct Shared {
    pads: Mutex<Pads>,
    signals: PadSignals,
    /// Wakes the reader to take a controller that came (an eventfd).
    wake: OwnedFd,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Pads> {
        self.pads.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tell(&self, pads: &Pads) {
        self.signals.pads(
            pads.list
                .values()
                .map(|pad| (pad.info.clone(), pad.state, pad.details.clone()))
                .collect(),
        );
    }

    fn wake(&self) {
        let one: u64 = 1;
        // SAFETY: writes eight bytes to an eventfd.
        unsafe {
            libc::write(
                self.wake.as_raw_fd(),
                (&one as *const u64).cast(),
                std::mem::size_of::<u64>(),
            );
        }
    }
}

/// The user's controllers: the inotify watch on `/dev/input` that the compositor's loop waits
/// on, and the reader while a controller is attached.
pub struct Gamepads {
    inotify: OwnedFd,
    shared: Arc<Shared>,
}

/// Runs the motors of the user's controllers, from any thread.
#[derive(Clone)]
pub struct Motors {
    shared: Arc<Shared>,
}

impl Motors {
    pub fn rumble(&self, pad_id: u32, strong: u16, weak: u16) {
        if let Some(pad) = self.shared.lock().list.get_mut(&pad_id) {
            pad.rumble(strong, weak);
        }
    }
}

impl Gamepads {
    /// Watches `/dev/input` and takes the controllers attached now, telling `signals` of them.
    pub fn start(signals: PadSignals) -> Result<Gamepads, String> {
        // SAFETY: plain system calls; each descriptor is owned at once.
        let (inotify, wake) = unsafe {
            let inotify = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            if inotify < 0 {
                return Err(format!(
                    "cannot watch {INPUT}: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let inotify = OwnedFd::from_raw_fd(inotify);
            let wake = libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC);
            if wake < 0 {
                return Err(format!(
                    "cannot make the reader's wake: {}",
                    std::io::Error::last_os_error()
                ));
            }
            (inotify, OwnedFd::from_raw_fd(wake))
        };
        let folder = std::ffi::CString::new(INPUT).expect("no NUL in the path");
        // SAFETY: a NUL-terminated path and a live inotify descriptor.
        let watched = unsafe {
            libc::inotify_add_watch(
                inotify.as_raw_fd(),
                folder.as_ptr(),
                libc::IN_CREATE | libc::IN_ATTRIB | libc::IN_MOVED_TO,
            )
        };
        if watched < 0 {
            return Err(format!(
                "cannot watch {INPUT}: {}",
                std::io::Error::last_os_error()
            ));
        }
        let gamepads = Gamepads {
            inotify,
            shared: Arc::new(Shared {
                pads: Mutex::new(Pads {
                    list: BTreeMap::new(),
                    reader: false,
                }),
                signals,
                wake,
            }),
        };
        let names: Vec<String> = std::fs::read_dir(INPUT)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        gamepads.look_at(&names);
        Ok(gamepads)
    }

    /// The descriptor the compositor's loop waits on; when it is readable, call
    /// [`Gamepads::hotplug`].
    pub fn fd(&self) -> RawFd {
        self.inotify.as_raw_fd()
    }

    /// Runs the controllers' motors.
    pub fn motors(&self) -> Motors {
        Motors {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Takes what inotify says came to `/dev/input`.
    pub fn hotplug(&self) {
        let mut names = Vec::new();
        let mut buffer = vec![0u8; 4096];
        loop {
            // SAFETY: reads at most the buffer's length into it.
            let read = unsafe {
                libc::read(
                    self.inotify.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            if read <= 0 {
                break;
            }
            let mut at = 0usize;
            let header = std::mem::size_of::<libc::inotify_event>();
            while at + header <= read as usize {
                // SAFETY: a whole `struct inotify_event` header is in the buffer at `at`.
                let event: libc::inotify_event =
                    unsafe { std::ptr::read_unaligned(buffer[at..].as_ptr().cast()) };
                let name_at = at + header;
                let name_end = (name_at + event.len as usize).min(read as usize);
                let name = &buffer[name_at..name_end];
                let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
                if let Ok(name) = std::str::from_utf8(&name[..end]) {
                    names.push(name.to_string());
                }
                at = name_end;
            }
        }
        self.look_at(&names);
    }

    /// Looks at the device nodes `names` of `/dev/input` and takes the controllers among them
    /// not taken yet.
    fn look_at(&self, names: &[String]) {
        let mut pads = self.shared.lock();
        let mut came = false;
        for name in names {
            if !is_event_node(name) || pads.list.len() >= MAX_PADS {
                continue;
            }
            let path = Path::new(INPUT).join(name);
            if pads.list.values().any(|pad| pad.path == path) {
                continue;
            }
            let pad_id = (0..MAX_PADS as u32)
                .find(|id| !pads.list.contains_key(id))
                .unwrap_or(0);
            if let Some(pad) = probe(&path, pad_id) {
                pads.list.insert(pad_id, pad);
                came = true;
            }
        }
        if !came {
            return;
        }
        self.shared.tell(&pads);
        if pads.reader {
            self.shared.wake();
            return;
        }
        pads.reader = true;
        let shared = Arc::clone(&self.shared);
        let started = std::thread::Builder::new()
            .name("dsa-gamepads-evdev".into())
            .spawn(move || read(shared));
        if let Err(why) = started {
            eprintln!("gamepads: cannot read the controllers: {why}");
            pads.reader = false;
        }
    }
}

/// A socket that hears the kernel's uevents, for the controllers' batteries; `None` when it
/// cannot be had (the batteries are then read when a controller comes).
fn uevents() -> Option<OwnedFd> {
    // SAFETY: plain system calls on a socket this function owns.
    unsafe {
        let socket = libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            libc::NETLINK_KOBJECT_UEVENT,
        );
        if socket < 0 {
            return None;
        }
        let socket = OwnedFd::from_raw_fd(socket);
        let mut address: libc::sockaddr_nl = std::mem::zeroed();
        address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        // The kernel's own group.
        address.nl_groups = 1;
        let bound = libc::bind(
            socket.as_raw_fd(),
            (&address as *const libc::sockaddr_nl).cast(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        );
        (bound == 0).then_some(socket)
    }
}

fn watch(epoll: &OwnedFd, fd: RawFd, token: u64) -> bool {
    let mut event = libc::epoll_event {
        events: libc::EPOLLIN as u32,
        u64: token,
    };
    // SAFETY: a live epoll descriptor and a live descriptor to watch.
    unsafe { libc::epoll_ctl(epoll.as_raw_fd(), libc::EPOLL_CTL_ADD, fd, &mut event) == 0 }
}

/// The reader: waits on the controllers and the batteries' uevents until the last controller
/// is gone.
fn read(shared: Arc<Shared>) {
    // SAFETY: a new epoll descriptor, owned at once.
    let epoll = unsafe {
        let fd = libc::epoll_create1(libc::EPOLL_CLOEXEC);
        if fd < 0 {
            eprintln!(
                "gamepads: cannot wait on the controllers: {}",
                std::io::Error::last_os_error()
            );
            shared.lock().reader = false;
            return;
        }
        OwnedFd::from_raw_fd(fd)
    };
    watch(&epoll, shared.wake.as_raw_fd(), WAKE_TOKEN);
    let uevents = uevents();
    if let Some(socket) = &uevents {
        watch(&epoll, socket.as_raw_fd(), UEVENT_TOKEN);
    }
    let mut watched: Vec<u32> = Vec::new();
    let mut ready = vec![libc::epoll_event { events: 0, u64: 0 }; 16];
    loop {
        {
            let mut pads = shared.lock();
            if pads.list.is_empty() {
                pads.reader = false;
                return;
            }
            for (pad_id, pad) in &pads.list {
                if !watched.contains(pad_id)
                    && watch(&epoll, pad.file.as_raw_fd(), u64::from(*pad_id))
                {
                    watched.push(*pad_id);
                }
            }
        }
        // SAFETY: the buffer holds `ready.len()` events.
        let count = unsafe {
            libc::epoll_wait(
                epoll.as_raw_fd(),
                ready.as_mut_ptr(),
                ready.len() as i32,
                -1,
            )
        };
        if count < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            eprintln!(
                "gamepads: waiting on the controllers failed: {}",
                std::io::Error::last_os_error()
            );
            shared.lock().reader = false;
            return;
        }
        let mut pads = shared.lock();
        let mut changed = false;
        for event in &ready[..count as usize] {
            match event.u64 {
                WAKE_TOKEN => {
                    let mut count = 0u64;
                    // SAFETY: reads eight bytes from an eventfd.
                    unsafe {
                        libc::read(
                            shared.wake.as_raw_fd(),
                            (&mut count as *mut u64).cast(),
                            std::mem::size_of::<u64>(),
                        );
                    }
                }
                UEVENT_TOKEN => {
                    let Some(socket) = &uevents else { continue };
                    let mut message = vec![0u8; 8192];
                    let mut power = false;
                    loop {
                        // SAFETY: reads at most the buffer's length into it.
                        let got = unsafe {
                            libc::recv(
                                socket.as_raw_fd(),
                                message.as_mut_ptr().cast(),
                                message.len(),
                                0,
                            )
                        };
                        if got <= 0 {
                            break;
                        }
                        power |= is_power_supply_uevent(&message[..got as usize]);
                    }
                    if power {
                        for pad in pads.list.values_mut() {
                            changed |= pad.read_battery();
                        }
                    }
                }
                token => {
                    let pad_id = token as u32;
                    let gone = match pads.list.get_mut(&pad_id) {
                        Some(pad) => match pad.drain() {
                            Some(ended) => {
                                changed |= ended;
                                false
                            }
                            None => true,
                        },
                        None => false,
                    };
                    if gone {
                        if let Some(pad) = pads.list.remove(&pad_id) {
                            // SAFETY: the descriptor is still open while it leaves the set.
                            unsafe {
                                libc::epoll_ctl(
                                    epoll.as_raw_fd(),
                                    libc::EPOLL_CTL_DEL,
                                    pad.file.as_raw_fd(),
                                    std::ptr::null_mut(),
                                );
                            }
                        }
                        watched.retain(|known| *known != pad_id);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            shared.tell(&pads);
        }
    }
}
