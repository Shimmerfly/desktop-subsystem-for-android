//! GameInput's word that a game controller sent new input, so the controllers are read only
//! then ([`dsa_host_core::gamepads::hear`]).
//!
//! GameInput calls back on a thread of its own with each new reading of a controller. The
//! callback compares the reading's buttons, sticks, triggers and switches with the device's
//! last reading and tells the reader only when one of them changed, so a controller that sends
//! the same report over and over, or is left alone, wakes nothing.
//!
//! The interface is the one Windows ships in `GameInput.dll` (`GameInput.h` of the Windows SDK,
//! version 0), reached through its own interface ID: a newer GameInput that answers another
//! version is not used, and the controllers are then read as a host without GameInput reads
//! them.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;

use dsa_host_core::gamepads::PadEar;
use windows_sys::core::GUID;

/// `IGameInput` of version 0, as `GameInput.h` declares it.
const IID_IGAME_INPUT: GUID = GUID::from_u128(0x11be2a7e_4254_445a_9c09_ffc40f006918);

/// `GameInputKindController | GameInputKindGamepad`: every controller GameInput reads, with
/// its raw buttons, axes and switches, and the Xbox layout of those that have it.
const CONTROLLERS: u32 = 0x0000_000e | 0x0004_0000;

/// How long removing the callback waits for a call under way to return, in microseconds.
const UNREGISTER_WAIT_US: u64 = 5_000_000;

/// The most axes, buttons and switches of a reading compared; a controller has fewer.
const AXES: usize = 32;
const BUTTONS: usize = 128;
const SWITCHES: usize = 16;

type ReadingCallback = unsafe extern "system" fn(u64, *mut c_void, *mut c_void, bool);

#[repr(C)]
struct IUnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

/// The start of `IGameInput`'s table, in the order `GameInput.h` declares its methods, up to
/// the last one used.
#[repr(C)]
struct IGameInputVtbl {
    unknown: IUnknownVtbl,
    get_current_timestamp: usize,
    get_current_reading: usize,
    get_next_reading: usize,
    get_previous_reading: usize,
    get_temporal_reading: usize,
    register_reading_callback: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        u32,
        f32,
        *mut c_void,
        ReadingCallback,
        *mut u64,
    ) -> i32,
    register_device_callback: usize,
    register_system_button_callback: usize,
    register_keyboard_layout_callback: usize,
    stop_callback: usize,
    unregister_callback: unsafe extern "system" fn(*mut c_void, u64, u64) -> bool,
}

/// The start of `IGameInputReading`'s table, in `GameInput.h`'s order, up to the last one
/// used.
#[repr(C)]
struct IGameInputReadingVtbl {
    unknown: IUnknownVtbl,
    get_input_kind: usize,
    get_sequence_number: usize,
    get_timestamp: usize,
    get_device: unsafe extern "system" fn(*mut c_void, *mut *mut c_void),
    get_raw_report: usize,
    get_controller_axis_count: unsafe extern "system" fn(*mut c_void) -> u32,
    get_controller_axis_state: unsafe extern "system" fn(*mut c_void, u32, *mut f32) -> u32,
    get_controller_button_count: unsafe extern "system" fn(*mut c_void) -> u32,
    get_controller_button_state: unsafe extern "system" fn(*mut c_void, u32, *mut bool) -> u32,
    get_controller_switch_count: unsafe extern "system" fn(*mut c_void) -> u32,
    get_controller_switch_state: unsafe extern "system" fn(*mut c_void, u32, *mut i32) -> u32,
    get_key_count: usize,
    get_key_state: usize,
    get_mouse_state: usize,
    get_touch_count: usize,
    get_touch_state: usize,
    get_motion_state: usize,
    get_arcade_stick_state: usize,
    get_flight_stick_state: usize,
    get_gamepad_state: unsafe extern "system" fn(*mut c_void, *mut GamepadState) -> bool,
}

/// `GameInputGamepadState`.
#[repr(C)]
#[derive(Default, Clone, Copy, PartialEq)]
struct GamepadState {
    buttons: u32,
    left_trigger: f32,
    right_trigger: f32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
}

/// What a reading says of a controller's input, compared with its last reading.
#[derive(Clone, Copy, PartialEq)]
struct Input {
    gamepad: Option<GamepadState>,
    axes: [f32; AXES],
    buttons: [bool; BUTTONS],
    switches: [i32; SWITCHES],
}

impl Input {
    /// What `reading` says.
    ///
    /// # Safety
    /// `reading` is a live `IGameInputReading`.
    unsafe fn of(reading: *mut c_void) -> Input {
        // SAFETY: the caller's live reading, whose table starts as `IGameInputReadingVtbl`.
        let table = unsafe { &**(reading as *mut *const IGameInputReadingVtbl) };
        let mut input = Input {
            gamepad: None,
            axes: [0.0; AXES],
            buttons: [false; BUTTONS],
            switches: [0; SWITCHES],
        };
        let mut gamepad = GamepadState::default();
        // SAFETY: the reading and a valid structure it fills in; each count is capped at the
        // array it fills.
        unsafe {
            if (table.get_gamepad_state)(reading, &mut gamepad) {
                input.gamepad = Some(gamepad);
            }
            let axes = (table.get_controller_axis_count)(reading).min(AXES as u32);
            (table.get_controller_axis_state)(reading, axes, input.axes.as_mut_ptr());
            let buttons = (table.get_controller_button_count)(reading).min(BUTTONS as u32);
            (table.get_controller_button_state)(reading, buttons, input.buttons.as_mut_ptr());
            let switches = (table.get_controller_switch_count)(reading).min(SWITCHES as u32);
            (table.get_controller_switch_state)(reading, switches, input.switches.as_mut_ptr());
        }
        input
    }
}

/// What the callback holds: where it tells of new input, and each device's last input.
struct Listener {
    ear: PadEar,
    last: Mutex<HashMap<usize, Input>>,
}

unsafe extern "system" fn reading_arrived(
    _token: u64,
    context: *mut c_void,
    reading: *mut c_void,
    _overrun: bool,
) {
    // A panic must not unwind into GameInput.
    let _ = std::panic::catch_unwind(|| {
        if context.is_null() || reading.is_null() {
            return;
        }
        // SAFETY: the listener this callback was registered with, which outlives the
        // registration ([`Readings`]'s drop removes the callback first).
        let listener = unsafe { &*(context as *const Listener) };
        // SAFETY: GameInput hands a live reading for the length of the call.
        let table = unsafe { &**(reading as *mut *const IGameInputReadingVtbl) };
        let mut device: *mut c_void = std::ptr::null_mut();
        // SAFETY: the reading and a valid place for the device it gives, with a reference.
        unsafe { (table.get_device)(reading, &mut device) };
        let key = device as usize;
        if !device.is_null() {
            // SAFETY: the reference the call above added; only the address is kept, as a key.
            unsafe {
                let device_table = &**(device as *mut *const IUnknownVtbl);
                (device_table.release)(device);
            }
        }
        // SAFETY: the live reading.
        let input = unsafe { Input::of(reading) };
        let changed = {
            let mut last = listener.last.lock().unwrap_or_else(|e| e.into_inner());
            last.insert(key, input) != Some(input)
        };
        if changed {
            listener.ear.input();
        }
    });
}

/// GameInput's callback for new readings, removed when this is dropped.
pub struct Readings {
    game_input: *mut c_void,
    token: u64,
    listener: *mut Listener,
}

// SAFETY: GameInput's objects are free-threaded, and the listener is only read through the
// callback and freed once it is removed.
unsafe impl Send for Readings {}

impl Readings {
    /// Tells `ear` each time a controller's input changes, from GameInput's own thread. An
    /// error says why GameInput cannot: it is missing, it is another version, or it does not
    /// call back with readings.
    pub fn start(ear: PadEar) -> Result<Readings, String> {
        let game_input = create()?;
        let listener = Box::into_raw(Box::new(Listener {
            ear,
            last: Mutex::new(HashMap::new()),
        }));
        let mut token = 0u64;
        // SAFETY: a live `IGameInput`, whose table starts as `IGameInputVtbl`; no device (every
        // controller), the controllers' kinds, no analog threshold (every change), the listener
        // as the context and a place for the token.
        let result = unsafe {
            let table = &**(game_input as *mut *const IGameInputVtbl);
            (table.register_reading_callback)(
                game_input,
                std::ptr::null_mut(),
                CONTROLLERS,
                0.0,
                listener.cast(),
                reading_arrived,
                &mut token,
            )
        };
        if result < 0 || token == 0 {
            // SAFETY: nothing was registered: the listener and the reference are ours alone.
            unsafe {
                drop(Box::from_raw(listener));
                release(game_input);
            }
            return Err(format!(
                "GameInput does not call back with readings (0x{:08x})",
                result as u32
            ));
        }
        Ok(Readings {
            game_input,
            token,
            listener,
        })
    }
}

impl Drop for Readings {
    fn drop(&mut self) {
        // SAFETY: the live `IGameInput` the callback was registered on; removing it waits for
        // a call under way, after which nothing reads the listener, which is then freed.
        unsafe {
            let table = &**(self.game_input as *mut *const IGameInputVtbl);
            let removed =
                (table.unregister_callback)(self.game_input, self.token, UNREGISTER_WAIT_US);
            if removed {
                drop(Box::from_raw(self.listener));
            }
            // A callback that could not be removed in time keeps its listener: freeing it
            // under a call would be worse than keeping a few bytes.
            release(self.game_input);
        }
    }
}

/// Makes Windows' GameInput of version 0, from `GameInput.dll` in the system folder.
fn create() -> Result<*mut c_void, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    type Create = unsafe extern "system" fn(*mut *mut c_void) -> i32;
    let name: Vec<u16> = "GameInput.dll\0".encode_utf16().collect();
    // SAFETY: a NUL-terminated name, looked for in the system folder only.
    let module = unsafe {
        LoadLibraryExW(
            name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err("Windows has no GameInput.dll".into());
    }
    // SAFETY: the loaded module and a NUL-terminated export name.
    let Some(entry) = (unsafe { GetProcAddress(module, c"GameInputCreate".as_ptr().cast()) })
    else {
        return Err("GameInput.dll has no GameInputCreate".into());
    };
    // SAFETY: `GameInputCreate` takes one place for the interface it makes.
    let create: Create = unsafe { std::mem::transmute::<_, Create>(entry) };
    let mut made: *mut c_void = std::ptr::null_mut();
    // SAFETY: a valid place for the interface.
    let result = unsafe { create(&mut made) };
    if result < 0 || made.is_null() {
        return Err(format!(
            "GameInput could not be made (0x{:08x})",
            result as u32
        ));
    }
    // The version this file knows, asked for by its own ID.
    let mut game_input: *mut c_void = std::ptr::null_mut();
    // SAFETY: a live interface, whose table starts as IUnknown's, and a place for the answer.
    let asked = unsafe {
        let table = &**(made as *mut *const IUnknownVtbl);
        let asked = (table.query_interface)(made, &IID_IGAME_INPUT, &mut game_input);
        release(made);
        asked
    };
    if asked < 0 || game_input.is_null() {
        return Err(format!(
            "GameInput is of another version than this program reads (0x{:08x})",
            asked as u32
        ));
    }
    Ok(game_input)
}

/// Lets go of one reference to a COM object.
///
/// # Safety
/// `object` is a live COM object the caller holds a reference to.
unsafe fn release(object: *mut c_void) {
    // SAFETY: as the caller says.
    unsafe {
        let table = &**(object as *mut *const IUnknownVtbl);
        (table.release)(object);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr44_the_tables_match_game_input_h() {
        let word = std::mem::size_of::<usize>();
        // IUnknown's three, then GetCurrentTimestamp to GetTemporalReading.
        assert_eq!(
            std::mem::offset_of!(IGameInputVtbl, register_reading_callback),
            8 * word
        );
        assert_eq!(
            std::mem::offset_of!(IGameInputVtbl, unregister_callback),
            13 * word
        );
        assert_eq!(
            std::mem::offset_of!(IGameInputReadingVtbl, get_device),
            6 * word
        );
        assert_eq!(
            std::mem::offset_of!(IGameInputReadingVtbl, get_controller_axis_count),
            8 * word
        );
        assert_eq!(
            std::mem::offset_of!(IGameInputReadingVtbl, get_controller_switch_state),
            13 * word
        );
        assert_eq!(
            std::mem::offset_of!(IGameInputReadingVtbl, get_gamepad_state),
            22 * word
        );
        assert_eq!(std::mem::size_of::<GamepadState>(), 28);
    }
}
