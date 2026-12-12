//! The organization's policy for DSA as macOS keeps it: the managed preferences of DSA's domain
//! ([`DOMAIN`]), which a configuration profile installed by the organization's device
//! management sets.
//!
//! What each value means is core's ([`dsa_host_core::org_policy`]); this reads the values
//! (only those the profile forces, never ones a user wrote with `defaults`) and hears of a
//! change through the system's own notification that the installed profiles changed
//! ([`PROFILES_CHANGED`], delivered on a dispatch queue), so a new profile takes effect without
//! a restart and nothing reads it on a timer.

/// The preferences domain a configuration profile sets DSA's policy in: the app's bundle ID.
pub const DOMAIN: &str = crate::launchd::APP_BUNDLE_ID;

/// The Darwin notification posted when a configuration profile is installed, changed or
/// removed, which is when managed preferences change.
pub const PROFILES_CHANGED: &str = "com.apple.ManagedConfiguration.profileListChanged";

#[cfg(target_os = "macos")]
pub use mac::ManagedPreferences;

/// The reading itself, through Core Foundation and libSystem, which only macOS has; the other
/// hosts build this crate for its tests and never read a profile.
#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void, CString};

    use dsa_host_core::org_policy::{names, PolicySource, PolicyValue};

    use super::{DOMAIN, PROFILES_CHANGED};
    use crate::objc::dispatch_get_global_queue;

    type CFTypeRef = *const c_void;

    /// `kCFStringEncodingUTF8`.
    const UTF8: u32 = 0x0800_0100;
    /// `kCFNumberSInt64Type`.
    const SINT64: isize = 4;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(
            alloc: CFTypeRef,
            text: *const c_char,
            encoding: u32,
        ) -> CFTypeRef;
        fn CFStringGetLength(text: CFTypeRef) -> isize;
        fn CFStringGetCString(
            text: CFTypeRef,
            buffer: *mut c_char,
            size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(value: CFTypeRef);
        fn CFGetTypeID(value: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFBooleanGetValue(value: CFTypeRef) -> u8;
        fn CFNumberGetValue(number: CFTypeRef, kind: isize, value: *mut c_void) -> u8;
        fn CFArrayGetCount(array: CFTypeRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
        fn CFPreferencesCopyAppValue(key: CFTypeRef, app: CFTypeRef) -> CFTypeRef;
        fn CFPreferencesAppValueIsForced(key: CFTypeRef, app: CFTypeRef) -> u8;
        fn CFPreferencesAppSynchronize(app: CFTypeRef) -> u8;
    }

    // libSystem's notify(3).
    extern "C" {
        fn notify_register_dispatch(
            name: *const c_char,
            token: *mut i32,
            queue: *mut c_void,
            handler: &block2::Block<dyn Fn(i32)>,
        ) -> u32;
    }

    /// A Core Foundation string made from `text`, released when dropped.
    struct CfString(CFTypeRef);

    impl CfString {
        fn new(text: &str) -> Option<CfString> {
            let text = CString::new(text).ok()?;
            // SAFETY: a NUL-terminated UTF-8 string; the result is owned and released in Drop.
            let made = unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8) };
            (!made.is_null()).then_some(CfString(made))
        }
    }

    impl Drop for CfString {
        fn drop(&mut self) {
            // SAFETY: a string this created.
            unsafe { CFRelease(self.0) };
        }
    }

    /// `value`, a Core Foundation string, as Rust text.
    fn text_of(value: CFTypeRef) -> Option<String> {
        // SAFETY: `value` is a CFString (checked by the caller).
        let length = unsafe { CFStringGetLength(value) };
        let size = length * 4 + 1;
        let mut buffer = vec![0 as c_char; size as usize];
        // SAFETY: a buffer of `size` bytes for the string's UTF-8 and its NUL.
        if unsafe { CFStringGetCString(value, buffer.as_mut_ptr(), size, UTF8) } == 0 {
            return None;
        }
        // SAFETY: CFStringGetCString wrote a NUL-terminated string into the buffer.
        let text = unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) };
        Some(text.to_string_lossy().into_owned())
    }

    /// A managed value as the policy reads it: a string, a number, a Boolean, or an array of
    /// strings. Anything else is left out.
    fn value_of(value: CFTypeRef) -> Option<PolicyValue> {
        // SAFETY: `value` is a live Core Foundation object; each branch matches its type.
        unsafe {
            let kind = CFGetTypeID(value);
            if kind == CFStringGetTypeID() {
                text_of(value).map(PolicyValue::Text)
            } else if kind == CFBooleanGetTypeID() {
                Some(PolicyValue::Flag(CFBooleanGetValue(value) != 0))
            } else if kind == CFNumberGetTypeID() {
                let mut number: i64 = 0;
                (CFNumberGetValue(value, SINT64, (&mut number as *mut i64).cast()) != 0
                    && number >= 0)
                    .then_some(PolicyValue::Number(number as u64))
            } else if kind == CFArrayGetTypeID() {
                let items = (0..CFArrayGetCount(value))
                    .map(|at| CFArrayGetValueAtIndex(value, at))
                    .filter(|item| CFGetTypeID(*item) == CFStringGetTypeID())
                    .filter_map(text_of)
                    .collect();
                Some(PolicyValue::List(items))
            } else {
                None
            }
        }
    }

    /// DSA's managed preferences.
    pub struct ManagedPreferences;

    impl PolicySource for ManagedPreferences {
        fn read(&self) -> Result<Vec<(String, PolicyValue)>, String> {
            let domain = CfString::new(DOMAIN).ok_or("the preferences domain is not a string")?;
            // SAFETY: a valid domain string. Drops what was cached, so a new profile is read.
            unsafe { CFPreferencesAppSynchronize(domain.0) };
            let mut found = Vec::new();
            for name in names::ALL {
                let Some(key) = CfString::new(name) else {
                    continue;
                };
                // SAFETY: valid key and domain strings. Only a value a profile forces counts: a
                // user's own `defaults write` must not pass for the organization's policy.
                if unsafe { CFPreferencesAppValueIsForced(key.0, domain.0) } == 0 {
                    continue;
                }
                // SAFETY: valid key and domain strings; the copy is released below.
                let value = unsafe { CFPreferencesCopyAppValue(key.0, domain.0) };
                if value.is_null() {
                    continue;
                }
                let read = value_of(value);
                // SAFETY: the copy made above.
                unsafe { CFRelease(value) };
                if let Some(read) = read {
                    found.push((name.to_string(), read));
                }
            }
            Ok(found)
        }

        fn follow(&self, changed: Box<dyn Fn() + Send + Sync>) -> Result<(), String> {
            let name = CString::new(PROFILES_CHANGED).map_err(|e| e.to_string())?;
            let handler = block2::RcBlock::new(move |_token: i32| changed());
            let mut token = 0;
            // SAFETY: a NUL-terminated name, a global queue, and a block notify copies and
            // keeps for as long as the registration lasts, which is the service's life.
            let status = unsafe {
                notify_register_dispatch(
                    name.as_ptr(),
                    &mut token,
                    dispatch_get_global_queue(0, 0),
                    &handler,
                )
            };
            if status != 0 {
                return Err(format!(
                    "the notification {PROFILES_CHANGED} cannot be followed (notify status \
                     {status})"
                ));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr45_the_policy_domain_is_the_apps_bundle_id() {
        assert_eq!(DOMAIN, "org.thisisthepy.dsa");
        assert_eq!(
            PROFILES_CHANGED,
            "com.apple.ManagedConfiguration.profileListChanged"
        );
    }
}
