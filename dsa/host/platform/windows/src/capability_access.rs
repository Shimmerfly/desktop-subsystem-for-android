//! The user's privacy switches for a device (Settings, Privacy and security: Camera,
//! Location, Microphone), followed through Windows' own notification of a change to them.
//!
//! Windows keeps each switch as the `Value` of a key under the capability access manager's
//! consent store, for the user (`HKEY_CURRENT_USER`, with the switch for desktop apps in its
//! `NonPackaged` subkey) and for the machine (`HKEY_LOCAL_MACHINE`). Those are the values the
//! device paths read, so a write under either key is exactly the change they need to hear of.
//! A [`ConsentWatch`] asks Windows to signal an event at each such write
//! (`RegNotifyChangeKeyValue`) and waits for it in the thread pool, so a device path learns of
//! a switch the moment it is flipped and never asks again on a timer, and no thread of its own
//! waits.

/// The consent store key of `capability` (`webcam`, `location`, `microphone`), under the
/// user's or the machine's root.
pub fn consent_key(capability: &str) -> String {
    format!(
        r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\{capability}"
    )
}

#[cfg(windows)]
pub use system::ConsentWatch;
#[cfg(windows)]
pub(crate) use system::{follow_with, Followed};

#[cfg(windows)]
mod system {
    use std::ffi::c_void;
    use std::sync::Arc;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegNotifyChangeKeyValue, RegOpenKeyExW, RegQueryInfoKeyW, HKEY,
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET,
        REG_NOTIFY_THREAD_AGNOSTIC,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, RegisterWaitForSingleObject, UnregisterWaitEx, INFINITE, WT_EXECUTEDEFAULT,
    };

    use super::consent_key;

    /// What the thread pool's callback for one key reaches.
    struct Armed {
        key: HKEY,
        event: HANDLE,
        /// Whether a change in the key's subkeys counts too.
        subtree: bool,
        /// The changes that count (`REG_NOTIFY_CHANGE_*`).
        filter: u32,
        changed: Arc<dyn Fn() + Send + Sync>,
    }

    impl Armed {
        /// Asks Windows to signal the event at the next change of the kinds the watch counts,
        /// in the key (and its subkeys, when the watch takes them). A notification fires once,
        /// so this is done again after each. Thread agnostic, so the thread that asked may end
        /// before it fires.
        fn arm(&self) -> bool {
            // SAFETY: the key and the event this watch owns, asynchronously.
            unsafe {
                RegNotifyChangeKeyValue(
                    self.key,
                    i32::from(self.subtree),
                    self.filter | REG_NOTIFY_THREAD_AGNOSTIC,
                    self.event,
                    1,
                ) == 0
            }
        }
    }

    unsafe extern "system" fn written(context: *mut c_void, _timed_out: bool) {
        // SAFETY: the context is the `Armed` the watch boxed, which lives until the wait is
        // unregistered and every callback has returned.
        let armed = unsafe { &*(context as *const Armed) };
        armed.arm();
        (armed.changed)();
    }

    /// One key followed: its handles and the thread pool's wait on its event.
    pub(crate) struct Followed {
        wait: HANDLE,
        armed: *mut Armed,
    }

    // SAFETY: the wait may be unregistered, and the key asked about, from any thread; the
    // callback it holds is Send + Sync.
    unsafe impl Send for Followed {}

    impl Followed {
        /// Whether the followed key has been deleted since it was opened: Windows then answers
        /// every use of its handle with `ERROR_KEY_DELETED`, and a key made again under the same
        /// name is another key, which this watch does not hear.
        pub(crate) fn key_deleted(&self) -> bool {
            const ERROR_KEY_DELETED: u32 = 1018;
            // SAFETY: boxed in `follow_with` and freed only in Drop, so it is alive here.
            let key = unsafe { &*self.armed }.key;
            // SAFETY: an open key; nothing is asked for but whether it still answers.
            let status = unsafe {
                RegQueryInfoKeyW(
                    key,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            status == ERROR_KEY_DELETED
        }
    }

    impl Drop for Followed {
        fn drop(&mut self) {
            // SAFETY: the wait this registered; INVALID_HANDLE_VALUE returns only after a
            // callback in progress has finished, so the context and its handles are free.
            unsafe { UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE) };
            // SAFETY: boxed in `follow_with`, and no callback can use it any more.
            let armed = unsafe { Box::from_raw(self.armed) };
            // SAFETY: the key and the event `follow` opened.
            unsafe {
                RegCloseKey(armed.key);
                CloseHandle(armed.event);
            }
        }
    }

    /// Opens `path` under `root` and has the thread pool call `changed` after each write
    /// under it. `None` when the key is not there or cannot be followed.
    pub(crate) fn follow(
        root: HKEY,
        path: &str,
        changed: &Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Followed> {
        follow_with(root, path, true, REG_NOTIFY_CHANGE_LAST_SET, 0, changed)
    }

    /// Opens `path` under `root`, with `access` beside `KEY_NOTIFY`, and has the thread pool
    /// call `changed` after each change of the kinds `filter` names (`REG_NOTIFY_CHANGE_*`),
    /// in the key and, when `subtree` is set, its subkeys. `None` when the key is not there or
    /// cannot be followed.
    pub(crate) fn follow_with(
        root: HKEY,
        path: &str,
        subtree: bool,
        filter: u32,
        access: u32,
        changed: &Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Followed> {
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: a null-terminated path and a key handle to fill.
        let status =
            unsafe { RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_NOTIFY | access, &mut key) };
        if status != 0 || key.is_null() {
            return None;
        }
        // SAFETY: an unnamed auto-reset event, not signalled.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            // SAFETY: the key opened above.
            unsafe { RegCloseKey(key) };
            return None;
        }
        let armed = Box::into_raw(Box::new(Armed {
            key,
            event,
            subtree,
            filter,
            changed: Arc::clone(changed),
        }));
        // SAFETY: just boxed; nothing else reaches it yet.
        let first = unsafe { &*armed }.arm();
        let mut wait: HANDLE = std::ptr::null_mut();
        // SAFETY: a valid event, a callback with the right signature and a context that
        // outlives the wait (freed in Drop, after the wait is unregistered).
        let registered = first
            && unsafe {
                RegisterWaitForSingleObject(
                    &mut wait,
                    event,
                    Some(written),
                    armed as *const c_void,
                    INFINITE,
                    WT_EXECUTEDEFAULT,
                )
            } != 0;
        if !registered {
            // SAFETY: nothing else holds the context when the registration failed.
            let armed = unsafe { Box::from_raw(armed) };
            // SAFETY: the handles opened above.
            unsafe {
                RegCloseKey(armed.key);
                CloseHandle(armed.event);
            }
            return None;
        }
        Some(Followed { wait, armed })
    }

    /// A watch of one capability's privacy switches, the user's and the machine's. Dropping
    /// it stops the watch, after any call to the callback under way has returned, and drops
    /// the callback.
    pub struct ConsentWatch {
        _followed: Vec<Followed>,
    }

    // SAFETY: the waits may be unregistered from any thread, and the callback is Send + Sync.
    unsafe impl Send for ConsentWatch {}

    impl ConsentWatch {
        /// Calls `changed` from Windows' thread pool each time the user's or the machine's
        /// switch for `capability` (`webcam`, `location`, `microphone`) may have changed. An
        /// error when neither key can be followed.
        pub fn start(
            capability: &str,
            changed: impl Fn() + Send + Sync + 'static,
        ) -> Result<ConsentWatch, String> {
            let changed: Arc<dyn Fn() + Send + Sync> = Arc::new(changed);
            let path = consent_key(capability);
            let followed: Vec<Followed> = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
                .into_iter()
                .filter_map(|root| follow(root, &path, &changed))
                .collect();
            if followed.is_empty() {
                return Err(format!(
                    "Windows' {capability} privacy switches cannot be followed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(ConsentWatch {
                _followed: followed,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr26_the_switches_followed_are_the_ones_windows_keeps() {
        assert_eq!(
            consent_key("webcam"),
            r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam"
        );
    }
}
