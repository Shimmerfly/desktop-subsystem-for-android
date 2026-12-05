//! The window manager's side of the shared clipboard on macOS.
//!
//! The service runs as root and cannot reach the user's pasteboard, so the window manager,
//! which runs as the user, carries it to the loop every host runs
//! ([`dsa_host_core::clipboard::sync`]), which passes it to the service and puts what the
//! user's Android copies on the pasteboard. The service decides whether anything crosses, from
//! the user's clipboard setting.
//!
//! macOS posts no notice when the pasteboard changes (`NSPasteboard` has only its
//! `changeCount`). What a copy on the Mac is followed by, before it can be pasted in Android,
//! is the user bringing an Android window forward, and every app's activation is announced:
//! `NSWorkspaceDidActivateApplicationNotification` on the shared workspace's notification
//! center. So the change count is read when an app becomes active, the window manager's main
//! thread (which runs AppKit) hears it, and a clip copied on the Mac reaches Android by the
//! time one of its windows is in front. Nothing reads the pasteboard on a timer. Each Android
//! starts with what the pasteboard held when the clipboard's connection was made.

use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;

use block2::RcBlock;
use dsa_host_unix::socket::UnixLocalConnector;
use dsa_host_unix::socket_starts::SocketStarts;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;

use super::log;
use crate::objc::class;
use crate::shell::clipboard::Pasteboard;

/// The build the window manager names itself by on the local API for the clipboard.
const BUILD: &str = concat!("dsa-wm clipboard ", env!("CARGO_PKG_VERSION"));

#[link(name = "AppKit", kind = "framework")]
extern "C" {
    static NSWorkspaceDidActivateApplicationNotification: *const AnyObject;
}

/// The observer of app activations, removed when the clipboard stops.
struct Activations {
    center: Retained<AnyObject>,
    token: Retained<AnyObject>,
}

// SAFETY: a notification center may be used, and an observer removed, from any thread.
unsafe impl Send for Activations {}

impl Drop for Activations {
    fn drop(&mut self) {
        // SAFETY: the token this center gave.
        unsafe {
            let _: () = msg_send![&*self.center, removeObserver: &*self.token];
        }
    }
}

/// Calls `activated` on the posting thread (the main thread) each time an app becomes active.
fn on_activation(activated: impl Fn() + 'static) -> Result<Activations, String> {
    // SAFETY: AppKit's shared workspace and its center; the block is copied by the center and
    // kept until the observer is removed.
    unsafe {
        let workspace: *mut AnyObject = msg_send![class(c"NSWorkspace")?, sharedWorkspace];
        if workspace.is_null() {
            return Err("there is no shared workspace".into());
        }
        let center: Option<Retained<AnyObject>> = msg_send![workspace, notificationCenter];
        let center = center.ok_or("the workspace has no notification center")?;
        let block = RcBlock::new(move |_note: *mut AnyObject| activated());
        let token: Option<Retained<AnyObject>> = msg_send![
            &*center,
            addObserverForName: NSWorkspaceDidActivateApplicationNotification,
            object: std::ptr::null::<AnyObject>(),
            queue: std::ptr::null::<AnyObject>(),
            usingBlock: &*block
        ];
        let token = token.ok_or("the workspace did not take the observer")?;
        Ok(Activations { center, token })
    }
}

/// Carries the clipboard between the user's pasteboard and their Android until `stop`, from
/// threads of its own. A pasteboard that cannot be reached is logged; the rest of the window
/// manager goes on.
pub fn share(host_api: PathBuf, stop_signal: dsa_transport::Stop) {
    let (watched, mut board) = match (Pasteboard::general(), Pasteboard::general()) {
        (Ok(watched), Ok(board)) => (watched, board),
        (Err(why), _) | (_, Err(why)) => {
            log(&format!("the clipboard is not shared with Android: {why}"));
            return;
        }
    };
    let (changes, receiver) = dsa_host_core::queue::channel();
    let watched = Mutex::new(watched);
    let activations = on_activation(move || {
        let clip = watched
            .lock()
            .ok()
            .and_then(|mut watched| watched.changed());
        if let Some(clip) = clip {
            let _ = changes.send(clip);
        }
    })
    .map_err(|why| {
        log(&format!(
            "copies on the Mac reach Android only when its clipboard connects: {why}"
        ))
    })
    .ok();
    let started = thread::Builder::new()
        .name("dsa-wm-clipboard".into())
        .spawn(move || {
            let _activations = activations;
            dsa_host_core::clipboard::sync(
                Box::new(UnixLocalConnector {
                    path: host_api.clone(),
                }),
                BUILD,
                &mut board,
                receiver,
                &stop_signal,
                &mut SocketStarts::new(host_api),
                &|line| log(line),
            );
        });
    if let Err(why) = started {
        log(&format!("could not start the clipboard's thread: {why}"));
    }
}
