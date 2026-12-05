//! Game controllers through the GameController framework: Xbox, PlayStation, Switch and
//! MFi controllers, read as the extended gamepad profile, with their motors run through
//! Core Haptics.

use dsa_host_core::gamepads::{buttons, GamepadDetails, GamepadLink, GamepadState};

/// A stick axis from GameController (-1 to 1, up positive) as the guest's (-32768 to 32767,
/// down positive when `vertical`).
pub fn stick(value: f32, vertical: bool) -> i16 {
    let value = if value.is_finite() {
        value.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let value = if vertical { -value } else { value };
    if value >= 0.0 {
        (value * 32767.0).round() as i16
    } else {
        (value * 32768.0).round() as i16
    }
}

/// A trigger from GameController (0 to 1) as the guest's (0 to 255).
pub fn trigger(value: f32) -> u8 {
    let value = if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    };
    (value * 255.0).round() as u8
}

/// What an extended gamepad says at one moment, as GameController reads it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ExtendedGamepad {
    pub a: bool,
    pub b: bool,
    pub x: bool,
    pub y: bool,
    pub left_shoulder: bool,
    pub right_shoulder: bool,
    /// The options (view, share, minus) button.
    pub options: bool,
    /// The menu (start, plus) button.
    pub menu: bool,
    pub home: bool,
    pub left_thumb: bool,
    pub right_thumb: bool,
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub left_stick: (f32, f32),
    pub right_stick: (f32, f32),
    pub left_trigger: f32,
    pub right_trigger: f32,
}

/// The guest's state for controller `pad_id` reading `pad`.
pub fn state(pad_id: u32, pad: &ExtendedGamepad) -> GamepadState {
    let mut bits = 0;
    for (held, bit) in [
        (pad.a, buttons::A),
        (pad.b, buttons::B),
        (pad.x, buttons::X),
        (pad.y, buttons::Y),
        (pad.left_shoulder, buttons::LEFT_SHOULDER),
        (pad.right_shoulder, buttons::RIGHT_SHOULDER),
        (pad.options, buttons::BACK),
        (pad.menu, buttons::START),
        (pad.home, buttons::GUIDE),
        (pad.left_thumb, buttons::LEFT_THUMB),
        (pad.right_thumb, buttons::RIGHT_THUMB),
        (pad.up, buttons::DPAD_UP),
        (pad.down, buttons::DPAD_DOWN),
        (pad.left, buttons::DPAD_LEFT),
        (pad.right, buttons::DPAD_RIGHT),
    ] {
        if held {
            bits |= bit;
        }
    }
    GamepadState {
        pad_id,
        buttons: bits,
        left_x: stick(pad.left_stick.0, false),
        left_y: stick(pad.left_stick.1, true),
        right_x: stick(pad.right_stick.0, false),
        right_y: stick(pad.right_stick.1, true),
        left_trigger: trigger(pad.left_trigger),
        right_trigger: trigger(pad.right_trigger),
    }
}

/// A motor strength from the guest (0 to 65535) as Core Haptics' intensity (0 to 1).
pub fn intensity(strong: u16, weak: u16) -> f32 {
    f32::from(strong.max(weak)) / 65535.0
}

/// The key that names a controller for the user's choice on the Games page. GameController
/// gives no serial number, so a controller is named by its kind and maker and by how many of
/// the same are connected before it: the same controller connected again alone keeps its
/// choice.
pub fn key_of(category: &str, vendor: &str, ordinal: usize) -> String {
    let clean = |text: &str| -> String {
        text.chars()
            .map(|c| if c.is_control() || c == ':' { '-' } else { c })
            .collect()
    };
    format!(
        "gamecontroller:{}:{}:{ordinal}",
        clean(category.trim()),
        clean(vendor.trim())
    )
}

/// A battery's charge in percent from GameController's level (0 to 1), when there is one.
pub fn battery_percent(level: f32) -> Option<u8> {
    (level.is_finite() && level >= 0.0).then(|| (level.min(1.0) * 100.0).round() as u8)
}

/// What the Games page shows of a controller GameController reads: the framework does not say
/// how it is linked.
pub fn details(key: String, battery_percent: Option<u8>) -> GamepadDetails {
    GamepadDetails {
        key,
        interface_name: "GameController".into(),
        link: GamepadLink::Unknown,
        battery_percent,
    }
}

#[cfg(target_os = "macos")]
pub use source::{start, Motors};

#[cfg(target_os = "macos")]
mod source {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use block2::RcBlock;
    use dsa_host_core::gamepads::{
        GamepadDetails, GamepadInfo, GamepadState, PadSignals, MAX_PADS,
    };
    use objc2::msg_send;
    use objc2::rc::{autoreleasepool, Allocated, Retained};
    use objc2::runtime::AnyObject;

    use super::{details, intensity, key_of, state, ExtendedGamepad};
    use crate::objc::{class, ns_string, on_main, string_of};

    #[link(name = "GameController", kind = "framework")]
    extern "C" {}
    #[link(name = "CoreHaptics", kind = "framework")]
    extern "C" {}

    /// How long one rumble runs unless the guest changes it first; the guest's own rumbles
    /// are shorter and always end with a zero.
    const RUMBLE_SECONDS: f64 = 30.0;

    unsafe fn pressed(element: *mut AnyObject) -> bool {
        !element.is_null() && msg_send![element, isPressed]
    }

    unsafe fn value(element: *mut AnyObject) -> f32 {
        if element.is_null() {
            0.0
        } else {
            msg_send![element, value]
        }
    }

    unsafe fn axes(stick: *mut AnyObject) -> (f32, f32) {
        if stick.is_null() {
            return (0.0, 0.0);
        }
        (
            value(msg_send![stick, xAxis]),
            value(msg_send![stick, yAxis]),
        )
    }

    unsafe fn read_pad(pad: *mut AnyObject) -> ExtendedGamepad {
        let dpad: *mut AnyObject = msg_send![pad, dpad];
        let button = |name: objc2::runtime::Sel| -> bool {
            let responds: bool = msg_send![pad, respondsToSelector: name];
            responds && pressed(msg_send![pad, performSelector: name])
        };
        ExtendedGamepad {
            a: pressed(msg_send![pad, buttonA]),
            b: pressed(msg_send![pad, buttonB]),
            x: pressed(msg_send![pad, buttonX]),
            y: pressed(msg_send![pad, buttonY]),
            left_shoulder: pressed(msg_send![pad, leftShoulder]),
            right_shoulder: pressed(msg_send![pad, rightShoulder]),
            options: button(objc2::sel!(buttonOptions)),
            menu: pressed(msg_send![pad, buttonMenu]),
            home: button(objc2::sel!(buttonHome)),
            left_thumb: button(objc2::sel!(leftThumbstickButton)),
            right_thumb: button(objc2::sel!(rightThumbstickButton)),
            up: !dpad.is_null() && pressed(msg_send![dpad, up]),
            down: !dpad.is_null() && pressed(msg_send![dpad, down]),
            left: !dpad.is_null() && pressed(msg_send![dpad, left]),
            right: !dpad.is_null() && pressed(msg_send![dpad, right]),
            left_stick: axes(msg_send![pad, leftThumbstick]),
            right_stick: axes(msg_send![pad, rightThumbstick]),
            left_trigger: value(msg_send![pad, leftTrigger]),
            right_trigger: value(msg_send![pad, rightTrigger]),
        }
    }

    /// The battery of `controller` in percent, when it has one GameController can read.
    unsafe fn battery(controller: *mut AnyObject) -> Option<u8> {
        let responds: bool = msg_send![controller, respondsToSelector: objc2::sel!(battery)];
        if !responds {
            return None;
        }
        let battery: *mut AnyObject = msg_send![controller, battery];
        if battery.is_null() {
            return None;
        }
        let level: f32 = msg_send![battery, batteryLevel];
        super::battery_percent(level)
    }

    unsafe fn category(controller: *mut AnyObject) -> String {
        let responds: bool =
            msg_send![controller, respondsToSelector: objc2::sel!(productCategory)];
        if responds {
            string_of(msg_send![controller, productCategory])
        } else {
            String::new()
        }
    }

    struct Motor {
        engine: Retained<AnyObject>,
        player: Option<Retained<AnyObject>>,
    }

    struct Pad {
        controller: Retained<AnyObject>,
        info: GamepadInfo,
        key: String,
        motor: Option<Motor>,
    }

    /// The controllers connected to the Mac, by the guest's number for each, and the
    /// observers that hear them come and go. Touched on the main thread only.
    #[derive(Default)]
    struct Registry {
        pads: HashMap<u32, Pad>,
        next_id: u32,
        observers: Vec<Retained<AnyObject>>,
        signals: Option<PadSignals>,
    }

    // The registry is touched on the main thread only; the mutex hands it there.
    unsafe impl Send for Registry {}

    static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

    fn with_registry<T>(f: impl FnOnce(&mut Registry) -> T) -> Option<T> {
        let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        registry.as_mut().map(f)
    }

    /// Tells the carrier every controller's state now. Runs on the main thread.
    fn tell(registry: &mut Registry) {
        let Some(signals) = registry.signals.clone() else {
            return;
        };
        let mut pads: Vec<&Pad> = registry.pads.values().collect();
        pads.sort_by_key(|pad| pad.info.pad_id);
        let now: Vec<(GamepadInfo, GamepadState, GamepadDetails)> = pads
            .into_iter()
            .filter_map(|pad| unsafe {
                let gamepad: *mut AnyObject = msg_send![&*pad.controller, extendedGamepad];
                if gamepad.is_null() {
                    return None;
                }
                Some((
                    pad.info.clone(),
                    state(pad.info.pad_id, &read_pad(gamepad)),
                    details(
                        pad.key.clone(),
                        battery(Retained::as_ptr(&pad.controller) as *mut _),
                    ),
                ))
            })
            .collect();
        signals.pads(now);
    }

    /// Takes `controller` in and hears its values change. Runs on the main thread.
    unsafe fn connected(registry: &mut Registry, controller: *mut AnyObject) {
        if registry
            .pads
            .values()
            .any(|pad| Retained::as_ptr(&pad.controller) as *mut AnyObject == controller)
            || registry.pads.len() >= MAX_PADS
        {
            return;
        }
        let gamepad: *mut AnyObject = msg_send![controller, extendedGamepad];
        let Some(retained) = Retained::retain(controller) else {
            return;
        };
        if gamepad.is_null() {
            return;
        }
        registry.next_id = registry.next_id.wrapping_add(1);
        let pad_id = registry.next_id;
        let vendor = string_of(msg_send![controller, vendorName]);
        let kind = category(controller);
        let ordinal = registry
            .pads
            .values()
            .filter(|pad| pad.info.name == vendor)
            .count();
        let haptics: *mut AnyObject = msg_send![controller, haptics];
        registry.pads.insert(
            pad_id,
            Pad {
                controller: retained,
                info: GamepadInfo {
                    pad_id,
                    name: vendor.clone(),
                    // GameController does not name the USB vendor and product.
                    vendor_id: 0,
                    product_id: 0,
                    rumble: !haptics.is_null(),
                },
                key: key_of(&kind, &vendor, ordinal),
                motor: None,
            },
        );
        // Each change of a button, stick or trigger comes here, on the main queue.
        let changed = RcBlock::new(|_gamepad: *mut AnyObject, _element: *mut AnyObject| {
            with_registry(tell);
        });
        let _: () = msg_send![gamepad, setValueChangedHandler: &*changed];
        tell(registry);
    }

    /// Lets `controller` go. Runs on the main thread.
    unsafe fn disconnected(registry: &mut Registry, controller: *mut AnyObject) {
        let gone: Vec<u32> = registry
            .pads
            .iter()
            .filter(|(_, pad)| Retained::as_ptr(&pad.controller) as *mut AnyObject == controller)
            .map(|(pad_id, _)| *pad_id)
            .collect();
        for pad_id in &gone {
            registry.pads.remove(pad_id);
        }
        if !gone.is_empty() {
            tell(registry);
        }
    }

    /// The controller a connection or disconnection notification is about.
    unsafe fn controller_of(note: *mut AnyObject) -> *mut AnyObject {
        if note.is_null() {
            std::ptr::null_mut()
        } else {
            msg_send![note, object]
        }
    }

    /// Hears the controllers the Mac has now and those that come and go, telling `signals`
    /// of every change. Nothing is read on a timer: GameController calls back on the main
    /// queue.
    pub fn start(signals: PadSignals) {
        on_main(move || {
            autoreleasepool(|_| unsafe {
                let Ok(class_object) = class(c"GCController") else {
                    eprintln!("gamepads: this macOS has no GameController framework");
                    return;
                };
                // Controllers are heard even while no DSA window is in front, as a game in a
                // window behind another still reads its controller.
                let responds: bool = msg_send![
                    class_object,
                    respondsToSelector: objc2::sel!(setShouldMonitorBackgroundEvents:)
                ];
                if responds {
                    let _: () = msg_send![class_object, setShouldMonitorBackgroundEvents: true];
                }
                *REGISTRY.lock().unwrap_or_else(|e| e.into_inner()) = Some(Registry {
                    signals: Some(signals),
                    ..Registry::default()
                });
                let Ok(center_class) = class(c"NSNotificationCenter") else {
                    return;
                };
                let Ok(queue_class) = class(c"NSOperationQueue") else {
                    return;
                };
                let center: *mut AnyObject = msg_send![center_class, defaultCenter];
                let main_queue: *mut AnyObject = msg_send![queue_class, mainQueue];
                let came = RcBlock::new(|note: *mut AnyObject| {
                    let controller = controller_of(note);
                    with_registry(|registry| connected(registry, controller));
                });
                let went = RcBlock::new(|note: *mut AnyObject| {
                    let controller = controller_of(note);
                    with_registry(|registry| disconnected(registry, controller));
                });
                let none: *mut AnyObject = std::ptr::null_mut();
                let mut observers = Vec::new();
                for (name, block) in [
                    ("GCControllerDidConnectNotification", &came),
                    ("GCControllerDidDisconnectNotification", &went),
                ] {
                    let observer: Option<Retained<AnyObject>> = msg_send![
                        center,
                        addObserverForName: &*ns_string(name),
                        object: none,
                        queue: main_queue,
                        usingBlock: &**block
                    ];
                    observers.extend(observer);
                }
                with_registry(|registry| registry.observers = observers);
                let list: *mut AnyObject = msg_send![class_object, controllers];
                let count: usize = if list.is_null() {
                    0
                } else {
                    msg_send![list, count]
                };
                for index in 0..count {
                    let controller: *mut AnyObject = msg_send![list, objectAtIndex: index];
                    with_registry(|registry| connected(registry, controller));
                }
                // Nothing attached yet still tells the carrier there is none.
                with_registry(tell);
            })
        });
    }

    /// Runs the motors of the Mac's controllers, from any thread.
    #[derive(Clone, Copy, Default)]
    pub struct Motors;

    impl Motors {
        /// Runs the motors of controller `pad_id` at these strengths until told otherwise.
        pub fn rumble(&self, pad_id: u32, strong: u16, weak: u16) {
            on_main(move || {
                autoreleasepool(|_| unsafe {
                    with_registry(|registry| {
                        if let Some(pad) = registry.pads.get_mut(&pad_id) {
                            play(pad, intensity(strong, weak));
                        }
                    });
                })
            });
        }
    }

    unsafe fn motor(pad: &mut Pad) -> Option<&mut Motor> {
        if pad.motor.is_none() {
            let haptics: *mut AnyObject = msg_send![&*pad.controller, haptics];
            if haptics.is_null() {
                return None;
            }
            let locality = ns_string("Default");
            let engine: Option<Retained<AnyObject>> =
                msg_send![haptics, createEngineWithLocality: &*locality];
            let engine = engine?;
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let started: bool = msg_send![&*engine, startAndReturnError: &mut error];
            if !started {
                return None;
            }
            pad.motor = Some(Motor {
                engine,
                player: None,
            });
        }
        pad.motor.as_mut()
    }

    unsafe fn play(pad: &mut Pad, level: f32) {
        let Some(motor) = motor(pad) else {
            return;
        };
        if let Some(player) = motor.player.take() {
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let _: bool = msg_send![&*player, stopAtTime: 0.0f64, error: &mut error];
        }
        if level <= 0.0 {
            return;
        }
        let (Ok(param_class), Ok(event_class), Ok(pattern_class), Ok(array_class)) = (
            class(c"CHHapticEventParameter"),
            class(c"CHHapticEvent"),
            class(c"CHHapticPattern"),
            class(c"NSArray"),
        ) else {
            return;
        };
        let param: Option<Retained<AnyObject>> = msg_send![
            { let a: Allocated<AnyObject> = msg_send![param_class, alloc]; a },
            initWithParameterID: &*ns_string("HapticIntensity"),
            value: level
        ];
        let Some(param) = param else { return };
        let params: *mut AnyObject = msg_send![array_class, arrayWithObject: &*param];
        let event: Option<Retained<AnyObject>> = msg_send![
            { let a: Allocated<AnyObject> = msg_send![event_class, alloc]; a },
            initWithEventType: &*ns_string("HapticContinuous"),
            parameters: params,
            relativeTime: 0.0f64,
            duration: RUMBLE_SECONDS
        ];
        let Some(event) = event else { return };
        let events: *mut AnyObject = msg_send![array_class, arrayWithObject: &*event];
        let empty: *mut AnyObject = msg_send![array_class, array];
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let pattern: Option<Retained<AnyObject>> = msg_send![
            { let a: Allocated<AnyObject> = msg_send![pattern_class, alloc]; a },
            initWithEvents: events,
            parameters: empty,
            error: &mut error
        ];
        let Some(pattern) = pattern else { return };
        let player: Option<Retained<AnyObject>> = msg_send![
            &*motor.engine,
            createPlayerWithPattern: &*pattern,
            error: &mut error
        ];
        let Some(player) = player else { return };
        let started: bool = msg_send![&*player, startAtTime: 0.0f64, error: &mut error];
        if started {
            motor.player = Some(player);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr30_sticks_reach_the_guest_with_down_positive() {
        assert_eq!(stick(1.0, false), 32767);
        assert_eq!(stick(-1.0, false), -32768);
        assert_eq!(stick(1.0, true), -32768);
        assert_eq!(stick(-1.0, true), 32767);
        assert_eq!(stick(0.0, true), 0);
        assert_eq!(stick(f32::NAN, false), 0);
        assert_eq!(stick(3.0, false), 32767);
    }

    #[test]
    fn fr30_triggers_reach_the_guest_from_0_to_255() {
        assert_eq!(trigger(0.0), 0);
        assert_eq!(trigger(1.0), 255);
        assert_eq!(trigger(0.5), 128);
        assert_eq!(trigger(-1.0), 0);
    }

    #[test]
    fn fr30_every_button_of_an_extended_gamepad_has_its_bit() {
        let all = ExtendedGamepad {
            a: true,
            b: true,
            x: true,
            y: true,
            left_shoulder: true,
            right_shoulder: true,
            options: true,
            menu: true,
            home: true,
            left_thumb: true,
            right_thumb: true,
            up: true,
            down: true,
            left: true,
            right: true,
            ..ExtendedGamepad::default()
        };
        assert_eq!(state(3, &all).buttons, buttons::ALL);
        let menu = ExtendedGamepad {
            menu: true,
            ..ExtendedGamepad::default()
        };
        assert_eq!(state(3, &menu).buttons, buttons::START);
        assert_eq!(state(3, &menu).pad_id, 3);
    }

    #[test]
    fn fr30_the_stronger_motor_sets_the_rumble() {
        assert_eq!(intensity(0, 0), 0.0);
        assert_eq!(intensity(65535, 0), 1.0);
        assert!((intensity(0, 32768) - 0.5).abs() < 0.001);
    }

    #[test]
    fn fr44_the_games_page_learns_each_mac_controllers_key_and_battery() {
        assert_eq!(
            key_of("DualSense", "DualSense Wireless Controller", 0),
            "gamecontroller:DualSense:DualSense Wireless Controller:0"
        );
        // A second controller of the same kind is told apart, and no ':' of a name splits it.
        assert_eq!(key_of("Xbox", "Pad:1", 1), "gamecontroller:Xbox:Pad-1:1");
        assert_eq!(battery_percent(0.42), Some(42));
        assert_eq!(battery_percent(1.5), Some(100));
        assert_eq!(battery_percent(-1.0), None);
        assert_eq!(battery_percent(f32::NAN), None);
        let found = details(key_of("", "Pad", 0), Some(10));
        assert_eq!(found.interface_name, "GameController");
        assert_eq!(found.link, GamepadLink::Unknown);
    }
}
