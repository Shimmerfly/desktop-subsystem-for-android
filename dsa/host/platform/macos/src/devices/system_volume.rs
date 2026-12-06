//! The Mac's one volume as the volume of the guest's apps.
//!
//! macOS has no volume of its own for each program, so the guest's sound has the volume of
//! the Mac's default output device and nothing else: the guest sends every output at full
//! scale. When an app in Android sets its volume, or a volume key is pressed there, the Mac's
//! volume takes it ([`OneVolume::guest_changed`]); only such a change does, so starting
//! Android or opening an app never moves the Mac's volume. When the user changes the Mac's
//! volume or mute, every app in Android takes it as its own volume
//! ([`OneVolume::seen`]), which is what apps there read.
//!
//! The device's volume is read when Core Audio reports a change of it, or of which device is
//! the default ([`follow`], through property listeners): a change DSA made itself is known,
//! and goes no further. Nothing reads it on a timer.

use std::sync::{Arc, Mutex};

use dsa_host_core::app_audio::{same_volume, AppStream, AppVolumes};
use dsa_host_core::queue::Bell;
use dsa_transport::Stop;

/// The Mac's volume and mute, as DSA last saw or set them.
#[derive(Debug, Default)]
pub struct OneVolume {
    last: Option<(f32, bool)>,
}

fn same(a: (f32, bool), b: (f32, bool)) -> bool {
    same_volume(a.0, b.0) && a.1 == b.1
}

impl OneVolume {
    /// Android changed the volume of the apps in `changed`: the volume and mute the Mac takes,
    /// the last of them, unless it has them already.
    pub fn guest_changed(&mut self, changed: &[AppStream]) -> Option<(f32, bool)> {
        let app = changed.last()?;
        let wanted = (app.volume, app.muted);
        if self.last.is_some_and(|last| same(last, wanted)) {
            return None;
        }
        self.last = Some(wanted);
        Some(wanted)
    }

    /// The Mac's volume and mute read now. True when the user changed them since DSA last saw
    /// or set them; the first reading is where things stand, not a change.
    pub fn seen(&mut self, now: (f32, bool)) -> bool {
        match self.last {
            Some(last) if same(last, now) => false,
            Some(_) => {
                self.last = Some(now);
                true
            }
            None => {
                self.last = Some(now);
                false
            }
        }
    }
}

/// Follows the Mac's volume until `stop`, and gives every app in Android the user's change of
/// it. `one` is shared with what sets the Mac's volume when Android changes it. The thread
/// sleeps until Core Audio reports a change of the default output device, its volume or its
/// mute, or the stop.
pub fn follow(volumes: &AppVolumes, one: &Arc<Mutex<OneVolume>>, stop: &Stop) {
    let bell = Bell::new();
    let _ringing = stop.close_on_stop(bell.closer());
    let ring = {
        let bell = bell.clone();
        Arc::new(move || bell.ring())
    };
    let mut watch = device::Watch::start(ring);
    let mut seen = 0;
    loop {
        watch.follow_default();
        if let Some(now) = device::read() {
            let changed = one.lock().unwrap_or_else(|e| e.into_inner()).seen(now);
            if changed {
                for app in volumes.streams() {
                    volumes.host_changed(&app.stream, now.0, now.1);
                }
            }
        }
        if !bell.wait(&mut seen) {
            return;
        }
    }
}

/// Gives the Mac's default output device the volume and mute Android gave an app.
pub fn set(volume: f32, muted: bool) {
    device::write(volume, muted);
}

#[cfg(target_os = "macos")]
mod device {
    use std::ffi::c_void;

    #[repr(C)]
    struct PropertyAddress {
        selector: u32,
        scope: u32,
        element: u32,
    }

    /// `AudioObjectPropertyListenerProc`.
    type ListenerProc = extern "C" fn(u32, u32, *const PropertyAddress, *mut c_void) -> i32;

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectHasProperty(object: u32, address: *const PropertyAddress) -> u8;
        fn AudioObjectAddPropertyListener(
            object: u32,
            address: *const PropertyAddress,
            listener: ListenerProc,
            client: *mut c_void,
        ) -> i32;
        fn AudioObjectRemovePropertyListener(
            object: u32,
            address: *const PropertyAddress,
            listener: ListenerProc,
            client: *mut c_void,
        ) -> i32;
        fn AudioObjectGetPropertyData(
            object: u32,
            address: *const PropertyAddress,
            qualifier_size: u32,
            qualifier: *const c_void,
            data_size: *mut u32,
            data: *mut c_void,
        ) -> i32;
        fn AudioObjectSetPropertyData(
            object: u32,
            address: *const PropertyAddress,
            qualifier_size: u32,
            qualifier: *const c_void,
            data_size: u32,
            data: *const c_void,
        ) -> i32;
    }

    const fn code(name: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*name)
    }

    /// `kAudioObjectSystemObject`.
    const SYSTEM: u32 = 1;
    /// `kAudioHardwarePropertyDefaultOutputDevice`.
    const DEFAULT_OUTPUT: u32 = code(b"dOut");
    /// `kAudioObjectPropertyScopeGlobal`, `kAudioDevicePropertyScopeOutput`.
    const GLOBAL: u32 = code(b"glob");
    const OUTPUT: u32 = code(b"outp");
    /// `kAudioDevicePropertyVolumeScalar`, `kAudioDevicePropertyMute`.
    const VOLUME: u32 = code(b"volm");
    const MUTE: u32 = code(b"mute");
    /// `kAudioObjectPropertyElementMain`, and the first two channels for a device that has no
    /// volume of its own over them.
    const MAIN: u32 = 0;
    const CHANNELS: [u32; 2] = [1, 2];

    fn address(selector: u32, scope: u32, element: u32) -> PropertyAddress {
        PropertyAddress {
            selector,
            scope,
            element,
        }
    }

    fn has(object: u32, address: &PropertyAddress) -> bool {
        // SAFETY: a property address that outlives the call.
        unsafe { AudioObjectHasProperty(object, address) != 0 }
    }

    fn get<T: Copy + Default>(object: u32, address: &PropertyAddress) -> Option<T> {
        let mut value = T::default();
        let mut size = std::mem::size_of::<T>() as u32;
        // SAFETY: a value of the property's size for Core Audio to fill.
        let status = unsafe {
            AudioObjectGetPropertyData(
                object,
                address,
                0,
                std::ptr::null(),
                &mut size,
                &mut value as *mut T as *mut c_void,
            )
        };
        (status == 0).then_some(value)
    }

    fn put<T: Copy>(object: u32, address: &PropertyAddress, value: T) -> bool {
        // SAFETY: a value of the property's size for Core Audio to read.
        unsafe {
            AudioObjectSetPropertyData(
                object,
                address,
                0,
                std::ptr::null(),
                std::mem::size_of::<T>() as u32,
                &value as *const T as *const c_void,
            ) == 0
        }
    }

    fn default_output() -> Option<u32> {
        get::<u32>(SYSTEM, &address(DEFAULT_OUTPUT, GLOBAL, MAIN)).filter(|&device| device != 0)
    }

    /// What a listener calls: the follower's bell.
    type Ring = std::sync::Arc<dyn Fn() + Send + Sync>;

    extern "C" fn heard(_: u32, _: u32, _: *const PropertyAddress, client: *mut c_void) -> i32 {
        // SAFETY: the ring a `Watch` boxed, which lives until its listeners are removed.
        let ring = unsafe { &*(client as *const Ring) };
        ring();
        0
    }

    /// Core Audio's listeners for the default output device, and for that device's volume and
    /// mute. Dropping it removes them.
    pub(super) struct Watch {
        ring: Box<Ring>,
        /// The device whose volume and mute are listened to, and the addresses registered.
        device: Option<u32>,
        registered: Vec<(u32, PropertyAddress)>,
    }

    impl Watch {
        /// Listens for a change of the default output device, and rings `ring` at each.
        pub(super) fn start(ring: Ring) -> Watch {
            let mut watch = Watch {
                ring: Box::new(ring),
                device: None,
                registered: Vec::new(),
            };
            watch.add(SYSTEM, address(DEFAULT_OUTPUT, GLOBAL, MAIN));
            watch
        }

        fn client(&self) -> *mut c_void {
            &*self.ring as *const Ring as *mut c_void
        }

        fn add(&mut self, object: u32, address: PropertyAddress) {
            // SAFETY: an address that outlives the call, and a client that outlives the
            // listener (removed before the ring is dropped).
            let status =
                unsafe { AudioObjectAddPropertyListener(object, &address, heard, self.client()) };
            if status == 0 {
                self.registered.push((object, address));
            }
        }

        /// Listens to the volume and mute of the default output device now, and no longer
        /// to those of the one before.
        pub(super) fn follow_default(&mut self) {
            let now = default_output();
            if now == self.device {
                return;
            }
            let client = self.client();
            self.registered.retain(|(object, address)| {
                if *object == SYSTEM {
                    return true;
                }
                // SAFETY: a listener this watch added with the same client.
                unsafe { AudioObjectRemovePropertyListener(*object, address, heard, client) };
                false
            });
            self.device = now;
            let Some(device) = now else {
                return;
            };
            let main = address(VOLUME, OUTPUT, MAIN);
            if has(device, &main) {
                self.add(device, main);
            } else {
                for channel in CHANNELS {
                    let each = address(VOLUME, OUTPUT, channel);
                    if has(device, &each) {
                        self.add(device, each);
                    }
                }
            }
            let mute = address(MUTE, OUTPUT, MAIN);
            if has(device, &mute) {
                self.add(device, mute);
            }
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            let client = self.client();
            for (object, address) in &self.registered {
                // SAFETY: a listener this watch added with the same client.
                unsafe { AudioObjectRemovePropertyListener(*object, address, heard, client) };
            }
        }
    }

    /// The default output device's volume (0 to 1) and mute.
    pub(super) fn read() -> Option<(f32, bool)> {
        let device = default_output()?;
        let main = address(VOLUME, OUTPUT, MAIN);
        let volume = if has(device, &main) {
            get::<f32>(device, &main)?
        } else {
            let levels: Vec<f32> = CHANNELS
                .iter()
                .filter_map(|&channel| get::<f32>(device, &address(VOLUME, OUTPUT, channel)))
                .collect();
            if levels.is_empty() {
                return None;
            }
            levels.iter().sum::<f32>() / levels.len() as f32
        };
        let mute = address(MUTE, OUTPUT, MAIN);
        let muted = has(device, &mute) && get::<u32>(device, &mute).unwrap_or(0) != 0;
        Some((volume, muted))
    }

    /// Sets the default output device's volume and mute.
    pub(super) fn write(volume: f32, muted: bool) {
        let Some(device) = default_output() else {
            return;
        };
        let volume = volume.clamp(0.0, 1.0);
        let main = address(VOLUME, OUTPUT, MAIN);
        if has(device, &main) {
            put(device, &main, volume);
        } else {
            for channel in CHANNELS {
                let each = address(VOLUME, OUTPUT, channel);
                if has(device, &each) {
                    put(device, &each, volume);
                }
            }
        }
        let mute = address(MUTE, OUTPUT, MAIN);
        if has(device, &mute) {
            put(device, &mute, u32::from(muted));
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod device {
    /// No Core Audio: nothing to listen to.
    pub(super) struct Watch;

    impl Watch {
        pub(super) fn start(_: std::sync::Arc<dyn Fn() + Send + Sync>) -> Watch {
            Watch
        }

        pub(super) fn follow_default(&mut self) {}
    }

    pub(super) fn read() -> Option<(f32, bool)> {
        None
    }

    pub(super) fn write(_: f32, _: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(volume: f32, muted: bool) -> AppStream {
        AppStream {
            stream: "app 0".into(),
            package_name: "com.example.music".into(),
            app_label: "Music".into(),
            volume,
            muted,
        }
    }

    #[test]
    fn fr26_the_macs_volume_moves_only_when_android_changes_an_apps_volume() {
        let mut one = OneVolume::default();
        // Nothing Android did yet: the first reading is where the Mac stands.
        assert!(!one.seen((0.3, false)));
        assert_eq!(one.guest_changed(&[]), None);
        // An app set its volume: the Mac takes it, once.
        assert_eq!(one.guest_changed(&[app(0.6, false)]), Some((0.6, false)));
        assert_eq!(one.guest_changed(&[app(0.6, false)]), None);
        // DSA's own change, read back, is no change of the user's.
        assert!(!one.seen((0.6, false)));
        // The user turned the Mac down: every app in Android takes it.
        assert!(one.seen((0.2, false)));
        assert!(!one.seen((0.2, false)));
        assert!(one.seen((0.2, true)));
    }
}
