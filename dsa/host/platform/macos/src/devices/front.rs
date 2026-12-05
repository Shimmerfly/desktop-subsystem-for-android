//! Whether a game controller's buttons and sticks reach Android: while one of Android's
//! windows is in front, and after, while the last Android app in front keeps its focus (the
//! Games page's "keep game focus").
//!
//! Each Android app's windows belong to that app's own window host, a small app of its own
//! whose bundle identifier starts with [`BUNDLE_PREFIX`] (the window host's helper bundle in
//! DSA.app, [`HELPER_BUNDLE`], hosts a window before an app has its own). The Mac tells
//! every program when another app comes to the front (`NSWorkspace`'s
//! `didActivateApplicationNotification`); nothing asks on a timer.

use dsa_host_core::gamepads::controllers_reach_android;

use crate::shell::app_stubs::{bundle_identifier, BUNDLE_PREFIX};

/// DSA.app's own bundle identifier. Its program is the settings app, which shows no Android
/// window.
pub const DSA_BUNDLE: &str = "org.thisisthepy.dsa";

/// The bundle identifier of the window host's helper bundle in DSA.app.
pub const HELPER_BUNDLE: &str = "org.thisisthepy.dsa.window-host";

/// Whether the app with bundle identifier `bundle` shows Android's windows.
pub fn is_android_window_host(bundle: &str) -> bool {
    bundle == HELPER_BUNDLE || bundle.starts_with(BUNDLE_PREFIX)
}

/// Whether the controllers reach Android once the app `front` (a bundle identifier) is in
/// front, when `last` was the last Android app in front and `keeps_focus` lists the packages
/// that keep their focus.
pub fn reach(front: &str, last: Option<&str>, keeps_focus: &[String]) -> bool {
    let in_front = is_android_window_host(front);
    let kept = last.is_some_and(|bundle| {
        keeps_focus
            .iter()
            .any(|package| bundle_identifier(package) == bundle)
    });
    controllers_reach_android(in_front, kept)
}

#[cfg(target_os = "macos")]
pub use watch::{follow, KeepsFocus};

#[cfg(target_os = "macos")]
mod watch {
    use std::sync::{Arc, Mutex};

    use block2::RcBlock;
    use dsa_host_core::gamepads::PadSignals;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;

    use super::{is_android_window_host, reach};
    use crate::objc::{class, ns_string, on_main, string_of};

    /// The packages that keep their focus, asked of the service when an Android app leaves
    /// the front.
    pub type KeepsFocus = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

    struct Front {
        /// The last Android window host in front.
        last: Option<String>,
        reach: bool,
        /// The observer, kept for as long as the program runs.
        observer: Option<Retained<AnyObject>>,
    }

    // Touched on the main thread only.
    unsafe impl Send for Front {}

    unsafe fn front_bundle(app: *mut AnyObject) -> String {
        if app.is_null() {
            String::new()
        } else {
            string_of(msg_send![app, bundleIdentifier])
        }
    }

    /// Follows the app in front and tells `signals` whether the controllers reach Android
    /// each time that changes.
    pub fn follow(signals: PadSignals, keeps_focus: KeepsFocus) {
        let front = Arc::new(Mutex::new(Front {
            last: None,
            reach: false,
            observer: None,
        }));
        on_main(move || unsafe {
            let Ok(workspace_class) = class(c"NSWorkspace") else {
                return;
            };
            let workspace: *mut AnyObject = msg_send![workspace_class, sharedWorkspace];
            if workspace.is_null() {
                return;
            }
            let decide = {
                let (front, signals) = (Arc::clone(&front), signals.clone());
                move |bundle: String| {
                    let mut state = front.lock().unwrap_or_else(|e| e.into_inner());
                    if is_android_window_host(&bundle) {
                        state.last = Some(bundle.clone());
                        if !state.reach {
                            state.reach = true;
                            signals.active(true);
                        }
                        return;
                    }
                    let Some(last) = state.last.clone() else {
                        if state.reach {
                            state.reach = false;
                            signals.active(false);
                        }
                        return;
                    };
                    drop(state);
                    // Asking the service waits on a socket, so it is not done on the main
                    // thread; the thread ends with the answer. It takes a handle on the signals
                    // of its own, and this one answers when the thread cannot start.
                    let (front, keeps_focus, asking) = (
                        Arc::clone(&front),
                        Arc::clone(&keeps_focus),
                        signals.clone(),
                    );
                    let asked = std::thread::Builder::new()
                        .name("dsa-front-focus".into())
                        .spawn(move || {
                            let reaches = reach(&bundle, Some(&last), &keeps_focus());
                            let mut state = front.lock().unwrap_or_else(|e| e.into_inner());
                            if state.reach != reaches {
                                state.reach = reaches;
                                asking.active(reaches);
                            }
                        });
                    if asked.is_err() {
                        signals.active(false);
                    }
                }
            };
            let current: *mut AnyObject = msg_send![workspace, frontmostApplication];
            decide(front_bundle(current));
            let center: *mut AnyObject = msg_send![workspace, notificationCenter];
            let Ok(queue_class) = class(c"NSOperationQueue") else {
                return;
            };
            let main_queue: *mut AnyObject = msg_send![queue_class, mainQueue];
            let activated = RcBlock::new(move |note: *mut AnyObject| {
                if note.is_null() {
                    return;
                }
                let info: *mut AnyObject = msg_send![note, userInfo];
                if info.is_null() {
                    return;
                }
                let app: *mut AnyObject =
                    msg_send![info, objectForKey: &*ns_string("NSWorkspaceApplicationKey")];
                decide(front_bundle(app));
            });
            let none: *mut AnyObject = std::ptr::null_mut();
            let observer: Option<Retained<AnyObject>> = msg_send![
                center,
                addObserverForName: &*ns_string("NSWorkspaceDidActivateApplicationNotification"),
                object: none,
                queue: main_queue,
                usingBlock: &*activated
            ];
            front.lock().unwrap_or_else(|e| e.into_inner()).observer = observer;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr30_a_controller_reaches_android_only_while_its_window_is_in_front() {
        assert!(is_android_window_host(HELPER_BUNDLE));
        assert!(!is_android_window_host(DSA_BUNDLE));
        assert!(is_android_window_host(
            &crate::shell::app_stubs::bundle_identifier("com.example.game")
        ));
        assert!(!is_android_window_host("com.apple.Safari"));
        assert!(!is_android_window_host("org.thisisthepy.dsa.devices"));
        assert!(!is_android_window_host(""));
    }

    #[test]
    fn fr44_controllers_reach_a_game_that_keeps_focus_after_another_mac_app_comes_in_front() {
        let game = bundle_identifier("com.example.game");
        let keeps = vec!["com.example.game".to_string()];
        assert!(reach(&game, None, &[]));
        assert!(reach("com.apple.Safari", Some(&game), &keeps));
        assert!(!reach("com.apple.Safari", Some(&game), &[]));
        assert!(!reach("com.apple.Safari", None, &keeps));
    }
}
