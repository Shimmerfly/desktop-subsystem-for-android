//! Windows' raw input from game controllers and joysticks: the word that a controller sent a
//! report, that one arrived or left, and that a controller's report changed its battery
//! strength.
//!
//! The window manager registers a message-only window of its own for the Generic Desktop
//! page's joysticks and game pads (`RegisterRawInputDevices` with `RIDEV_INPUTSINK`, so the
//! reports come whichever program is in front, and `RIDEV_DEVNOTIFY`, so arrivals and
//! removals come as `WM_INPUT_DEVICE_CHANGE`). Each `WM_INPUT` carries a controller's HID
//! report, which is read through the device's preparsed data: its buttons and values, and the
//! Generic Device Controls page's Battery Strength where the controller reports one. Only a
//! report that changes them says anything ([`PadEar::input`], [`PadEar::battery`]), so a
//! controller that sends the same report over and over (one with motion sensors, many over
//! Bluetooth) wakes nothing.
//!
//! An Xbox controller on the XInput driver has a HID collection too, whose device path holds
//! `IG_`. Microsoft documents what it shows outside XInput: its two triggers as a single axis,
//! no vibration and no headset ("XInput and DirectInput features"). A trigger pulled while the
//! other is held by as much can leave that axis where it was, so a report of such a
//! collection is taken as input whatever it holds, and XInput, which reads both triggers,
//! says what changed.
//!
//! Raw input is the word for input where Windows has no GameInput. Where it has, GameInput's
//! reading callback says when the input changes, and raw input says only when a battery
//! strength changes: the reports of a controller that has none are let go unread.

use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;

use dsa_host_core::gamepads::PadEar;
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HidP_GetButtonCaps, HidP_GetCaps, HidP_GetUsageValue, HidP_GetUsages, HidP_GetValueCaps,
    HidP_Input, HidP_MaxUsageListLength, HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_STATUS_SUCCESS,
    HIDP_VALUE_CAPS,
};
use windows_sys::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, RegisterRawInputDevices, HRAWINPUT, RAWINPUT,
    RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_DEVNOTIFY, RIDEV_INPUTSINK, RIDI_DEVICENAME,
    RIDI_PREPARSEDDATA, RID_INPUT, RIM_TYPEHID,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    RegisterClassExW, GIDC_REMOVAL, HWND_MESSAGE, MSG, WM_CLOSE, WM_INPUT, WM_INPUT_DEVICE_CHANGE,
    WNDCLASSEXW,
};

/// The HID usage page of joysticks and game pads, and their usages.
const GENERIC_DESKTOP: u16 = 0x01;
const JOYSTICK: u16 = 0x04;
const GAME_PAD: u16 = 0x05;

/// Where a HID device reports its battery: the Generic Device Controls page's Battery
/// Strength.
const GENERIC_DEVICE_CONTROLS: u16 = 0x06;
const BATTERY_STRENGTH: u16 = 0x20;

/// What one report of a controller changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Changed {
    pub input: bool,
    pub battery: bool,
}

/// Where each of a report's fields is kept, so a field another report carries (a device with
/// more than one report) keeps its last value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Buttons(usize),
    Value(usize),
    Battery(usize),
}

/// The fields a controller reported last, and whether they change with the next report:
/// `read` holds each field the report carries with its value (a button field as its pressed
/// usages), and a field it does not carry is left as it was.
#[derive(Debug, Default)]
pub struct LastReport {
    buttons: Vec<Option<Vec<u16>>>,
    values: Vec<Option<u32>>,
    batteries: Vec<Option<u32>>,
}

impl LastReport {
    /// Takes the fields of one report and says what it changed.
    pub fn take(&mut self, read: Vec<(Field, Vec<u16>, u32)>) -> Changed {
        fn keep<T: PartialEq>(slots: &mut Vec<Option<T>>, index: usize, now: T) -> bool {
            if slots.len() <= index {
                slots.resize_with(index + 1, || None);
            }
            let changed = slots[index].as_ref() != Some(&now);
            slots[index] = Some(now);
            changed
        }
        let mut changed = Changed::default();
        for (field, usages, value) in read {
            match field {
                Field::Buttons(index) => changed.input |= keep(&mut self.buttons, index, usages),
                Field::Value(index) => changed.input |= keep(&mut self.values, index, value),
                Field::Battery(index) => changed.battery |= keep(&mut self.batteries, index, value),
            }
        }
        changed
    }
}

/// Whether a HID device path names the HID collection of a controller on the XInput driver.
pub fn is_xinput_collection(path: &str) -> bool {
    path.to_ascii_uppercase().contains("IG_")
}

/// A controller raw input reports: its preparsed data and what it reported last.
struct Device {
    /// The preparsed data, kept in a buffer aligned for it.
    preparsed: Vec<u64>,
    buttons: Vec<HIDP_BUTTON_CAPS>,
    values: Vec<HIDP_VALUE_CAPS>,
    usage_room: u32,
    xinput: bool,
    /// Whether its reports carry a battery strength.
    battery: bool,
    last: LastReport,
}

impl Device {
    /// The device behind a raw input handle, or `None` when Windows does not describe it.
    fn open(handle: HANDLE) -> Option<Device> {
        let mut size = 0u32;
        // SAFETY: asks only for the size of the preparsed data.
        unsafe { GetRawInputDeviceInfoW(handle, RIDI_PREPARSEDDATA, null_mut(), &mut size) };
        if size == 0 {
            return None;
        }
        let mut preparsed = vec![0u64; (size as usize).div_ceil(8)];
        // SAFETY: the buffer holds `size` bytes.
        let got = unsafe {
            GetRawInputDeviceInfoW(
                handle,
                RIDI_PREPARSEDDATA,
                preparsed.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if got == u32::MAX || got == 0 {
            return None;
        }
        let data = preparsed.as_ptr() as isize;
        // SAFETY: a plain structure HidP_GetCaps fills in from the preparsed data.
        let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
        // SAFETY: the preparsed data Windows gave for this device.
        if unsafe { HidP_GetCaps(data, &mut caps) } != HIDP_STATUS_SUCCESS {
            return None;
        }
        let mut button_count = caps.NumberInputButtonCaps;
        // SAFETY: plain structures HidP fills in.
        let mut buttons = vec![unsafe { std::mem::zeroed() }; usize::from(button_count)];
        if button_count > 0 {
            // SAFETY: room for `button_count` capabilities.
            unsafe {
                HidP_GetButtonCaps(HidP_Input, buttons.as_mut_ptr(), &mut button_count, data)
            };
            buttons.truncate(usize::from(button_count));
        }
        let mut value_count = caps.NumberInputValueCaps;
        // SAFETY: plain structures HidP fills in.
        let mut values = vec![unsafe { std::mem::zeroed() }; usize::from(value_count)];
        if value_count > 0 {
            // SAFETY: room for `value_count` capabilities.
            unsafe { HidP_GetValueCaps(HidP_Input, values.as_mut_ptr(), &mut value_count, data) };
            values.truncate(usize::from(value_count));
        }
        // SAFETY: the preparsed data Windows gave for this device; page 0 means every page.
        let usage_room = unsafe { HidP_MaxUsageListLength(HidP_Input, 0, data) };
        let battery = values.iter().any(|cap| {
            // SAFETY: the union is the range form exactly when IsRange says so.
            let (first, last) = unsafe {
                if cap.IsRange {
                    (cap.Anonymous.Range.UsageMin, cap.Anonymous.Range.UsageMax)
                } else {
                    (cap.Anonymous.NotRange.Usage, cap.Anonymous.NotRange.Usage)
                }
            };
            cap.UsagePage == GENERIC_DEVICE_CONTROLS && (first..=last).contains(&BATTERY_STRENGTH)
        });
        Some(Device {
            preparsed,
            buttons,
            values,
            usage_room,
            xinput: device_path(handle).is_some_and(|path| is_xinput_collection(&path)),
            battery,
            last: LastReport::default(),
        })
    }

    /// What one report of this device changed.
    fn heard(&mut self, report: &mut [u8]) -> Changed {
        let data = self.preparsed.as_ptr() as isize;
        let length = report.len() as u32;
        let mut read = Vec::new();
        for (index, cap) in self.buttons.iter().enumerate() {
            let mut usages = vec![0u16; self.usage_room.max(1) as usize];
            let mut count = usages.len() as u32;
            // SAFETY: room for `count` usages, and a report of `length` bytes.
            let status = unsafe {
                HidP_GetUsages(
                    HidP_Input,
                    cap.UsagePage,
                    cap.LinkCollection,
                    usages.as_mut_ptr(),
                    &mut count,
                    data,
                    report.as_mut_ptr(),
                    length,
                )
            };
            if status == HIDP_STATUS_SUCCESS {
                usages.truncate(count as usize);
                usages.sort_unstable();
                read.push((Field::Buttons(index), usages, 0));
            }
        }
        let mut slot = 0;
        for cap in &self.values {
            // SAFETY: the union is the range form exactly when IsRange says so.
            let (first, last) = unsafe {
                if cap.IsRange {
                    (cap.Anonymous.Range.UsageMin, cap.Anonymous.Range.UsageMax)
                } else {
                    (cap.Anonymous.NotRange.Usage, cap.Anonymous.NotRange.Usage)
                }
            };
            for usage in first..=last {
                let mut value = 0u32;
                // SAFETY: a report of `length` bytes and the device's preparsed data.
                let status = unsafe {
                    HidP_GetUsageValue(
                        HidP_Input,
                        cap.UsagePage,
                        cap.LinkCollection,
                        usage,
                        &mut value,
                        data,
                        report.as_ptr(),
                        length,
                    )
                };
                if status == HIDP_STATUS_SUCCESS {
                    let field =
                        if cap.UsagePage == GENERIC_DEVICE_CONTROLS && usage == BATTERY_STRENGTH {
                            Field::Battery(slot)
                        } else {
                            Field::Value(slot)
                        };
                    read.push((field, Vec::new(), value));
                }
                slot += 1;
            }
        }
        let mut changed = self.last.take(read);
        if self.xinput {
            changed.input = true;
        }
        changed
    }
}

/// The HID device path of a raw input handle.
fn device_path(handle: HANDLE) -> Option<String> {
    let mut chars = 0u32;
    // SAFETY: asks only for the length of the name, in characters.
    unsafe { GetRawInputDeviceInfoW(handle, RIDI_DEVICENAME, null_mut(), &mut chars) };
    if chars == 0 {
        return None;
    }
    let mut name = vec![0u16; chars as usize];
    // SAFETY: the buffer holds `chars` characters.
    let got = unsafe {
        GetRawInputDeviceInfoW(
            handle,
            RIDI_DEVICENAME,
            name.as_mut_ptr().cast(),
            &mut chars,
        )
    };
    if got == u32::MAX {
        return None;
    }
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..end]))
}

/// What the window's thread keeps between messages.
struct Listener {
    ear: PadEar,
    /// Whether raw input is the word for input (there is no GameInput).
    input: bool,
    devices: HashMap<isize, Option<Device>>,
    /// A buffer for `GetRawInputData`, aligned for a `RAWINPUT`.
    buffer: Vec<u64>,
}

impl Listener {
    fn input(&mut self, lparam: LPARAM) {
        let header = std::mem::size_of::<RAWINPUTHEADER>() as u32;
        let mut size = 0u32;
        // SAFETY: asks only for the size of the input.
        unsafe {
            GetRawInputData(
                lparam as HRAWINPUT,
                RID_INPUT,
                null_mut(),
                &mut size,
                header,
            )
        };
        if (size as usize) < std::mem::size_of::<RAWINPUTHEADER>() {
            return;
        }
        let words = (size as usize).div_ceil(8);
        if self.buffer.len() < words {
            self.buffer.resize(words, 0);
        }
        // SAFETY: the buffer holds at least `size` bytes.
        let got = unsafe {
            GetRawInputData(
                lparam as HRAWINPUT,
                RID_INPUT,
                self.buffer.as_mut_ptr().cast(),
                &mut size,
                header,
            )
        };
        if got == u32::MAX || got < header {
            return;
        }
        let raw = self.buffer.as_mut_ptr() as *mut RAWINPUT;
        // SAFETY: Windows wrote a RAWINPUT of `got` bytes at the start of the buffer.
        let (kind, handle) = unsafe { ((*raw).header.dwType, (*raw).header.hDevice) };
        if kind != RIM_TYPEHID {
            return;
        }
        // SAFETY: a HID input, whose reports follow the RAWHID's two counts.
        let (each, count, reports) = unsafe {
            let hid = std::ptr::addr_of_mut!((*raw).data.hid);
            (
                (*hid).dwSizeHid as usize,
                (*hid).dwCount as usize,
                std::ptr::addr_of_mut!((*hid).bRawData) as *mut u8,
            )
        };
        let start = reports as usize - raw as usize;
        if each == 0 || start + each * count > got as usize {
            return;
        }
        let device = self
            .devices
            .entry(handle as isize)
            .or_insert_with(|| Device::open(handle));
        let Some(device) = device else {
            return;
        };
        // Where GameInput tells of the input, only a battery strength is looked for.
        if !self.input && !device.battery {
            return;
        }
        let mut changed = Changed::default();
        for index in 0..count {
            // SAFETY: report `index` lies inside the bytes Windows wrote, checked above.
            let report = unsafe { std::slice::from_raw_parts_mut(reports.add(index * each), each) };
            let now = device.heard(report);
            changed.input |= now.input;
            changed.battery |= now.battery;
        }
        if changed.input && self.input {
            self.ear.input();
        }
        if changed.battery {
            self.ear.battery();
        }
    }

    fn device_change(&mut self, wparam: WPARAM, lparam: LPARAM) {
        if wparam as u32 == GIDC_REMOVAL {
            self.devices.remove(&lparam);
        }
        self.ear.arrived();
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the default handling, which also frees a WM_INPUT's data.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Raw input from the user's controllers, told to an ear for as long as this lives.
pub struct RawInput {
    hwnd: Arc<AtomicIsize>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl RawInput {
    /// Starts listening on a thread of its own. `input` says whether a changed report is told
    /// as input (where there is no GameInput); arrivals, removals and battery strengths are
    /// told either way.
    pub fn start(ear: PadEar, input: bool) -> Result<RawInput, String> {
        let hwnd = Arc::new(AtomicIsize::new(0));
        let (ready, started) = std::sync::mpsc::channel();
        let thread = {
            let hwnd = Arc::clone(&hwnd);
            std::thread::Builder::new()
                .name("dsa-wm-raw-input".into())
                .spawn(move || run(ear, input, hwnd, ready))
                .map_err(|why| format!("no thread for raw input: {why}"))?
        };
        match started.recv() {
            Ok(Ok(())) => Ok(RawInput {
                hwnd,
                thread: Some(thread),
            }),
            Ok(Err(why)) => {
                let _ = thread.join();
                Err(why)
            }
            Err(_) => {
                let _ = thread.join();
                Err("the raw input thread ended at once".into())
            }
        }
    }
}

impl Drop for RawInput {
    fn drop(&mut self) {
        let hwnd = self.hwnd.load(Ordering::SeqCst);
        if hwnd != 0 {
            // SAFETY: posting to a window that may already be gone only fails.
            unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Opens the message-only window, registers it for the controllers, says whether that worked,
/// and runs its messages until it is closed.
fn run(
    ear: PadEar,
    input: bool,
    slot: Arc<AtomicIsize>,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) {
    let class_name = wide(&format!("DsaWmRawInput_{}", std::process::id()));
    // SAFETY: the module handle of this process.
    let instance = unsafe { GetModuleHandleW(null()) };
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: null_mut(),
        hCursor: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: null_mut(),
    };
    // SAFETY: registers the class of the message-only window; the names outlive it.
    unsafe { RegisterClassExW(&class) };
    // SAFETY: a message-only window, which is never shown and receives no broadcasts.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            instance,
            null(),
        )
    };
    if hwnd.is_null() {
        let _ = ready.send(Err(format!(
            "could not open the raw input window: {}",
            std::io::Error::last_os_error()
        )));
        return;
    }
    let devices = [JOYSTICK, GAME_PAD].map(|usage| RAWINPUTDEVICE {
        usUsagePage: GENERIC_DESKTOP,
        usUsage: usage,
        dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
        hwndTarget: hwnd,
    });
    // SAFETY: two registrations for this thread's window.
    let registered = unsafe {
        RegisterRawInputDevices(
            devices.as_ptr(),
            devices.len() as u32,
            std::mem::size_of::<RAWINPUTDEVICE>() as u32,
        )
    };
    if registered == 0 {
        let why = std::io::Error::last_os_error();
        // SAFETY: the window is this thread's.
        unsafe { DestroyWindow(hwnd) };
        let _ = ready.send(Err(format!(
            "Windows does not give the controllers' raw input: {why}"
        )));
        return;
    }
    slot.store(hwnd as isize, Ordering::SeqCst);
    let _ = ready.send(Ok(()));
    let mut listener = Listener {
        ear,
        input,
        devices: HashMap::new(),
        buffer: Vec::new(),
    };
    // SAFETY: an all-zero MSG is valid to receive into.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: the message loop of this thread's window.
        let result = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if result <= 0 {
            break;
        }
        match msg.message {
            WM_INPUT => listener.input(msg.lParam),
            WM_INPUT_DEVICE_CHANGE => listener.device_change(msg.wParam, msg.lParam),
            WM_CLOSE => {
                // Registrations end with the window they name.
                // SAFETY: the window is this thread's.
                unsafe { DestroyWindow(hwnd) };
                break;
            }
            _ => {}
        }
        // SAFETY: dispatches the message just received; WM_INPUT's data is freed by the
        // default handling.
        unsafe { DispatchMessageW(&msg) };
    }
    slot.store(0, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr44_nfr3_a_report_that_says_the_same_again_wakes_nothing() {
        let mut last = LastReport::default();
        let report = |buttons: Vec<u16>, x: u32, battery: u32| {
            vec![
                (Field::Buttons(0), buttons, 0),
                (Field::Value(0), Vec::new(), x),
                (Field::Battery(1), Vec::new(), battery),
            ]
        };
        let first = last.take(report(vec![], 128, 200));
        assert!(first.input && first.battery);
        assert_eq!(last.take(report(vec![], 128, 200)), Changed::default());
        assert_eq!(
            last.take(report(vec![1], 128, 200)),
            Changed {
                input: true,
                battery: false
            }
        );
        assert_eq!(
            last.take(report(vec![1], 128, 190)),
            Changed {
                input: false,
                battery: true
            }
        );
    }

    #[test]
    fn fr44_a_report_that_carries_other_fields_leaves_the_rest_as_they_were() {
        let mut last = LastReport::default();
        last.take(vec![
            (Field::Value(0), Vec::new(), 10),
            (Field::Value(1), Vec::new(), 20),
        ]);
        // A second report of the device carries only the second value, unchanged.
        assert_eq!(
            last.take(vec![(Field::Value(1), Vec::new(), 20)]),
            Changed::default()
        );
        assert!(last.take(vec![(Field::Value(0), Vec::new(), 11)]).input);
    }

    #[test]
    fn fr44_an_xbox_controllers_hid_collection_is_known_by_its_path() {
        assert!(is_xinput_collection(
            r"\\?\HID#VID_045E&PID_028E&IG_00#8&2b7b0d4&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
        assert!(!is_xinput_collection(
            r"\\?\HID#VID_054C&PID_0CE6#7&1#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
    }
}
