//! The title bar band a task window shows on each screen, measured on the window manager's main
//! thread, which runs AppKit, and handed to its manager thread
//! ([`super::manager::ManagerEvent::Screens`]), which tells the guest the band at each density
//! so a task's first window has its icon and caption buttons where they will be. Measured when
//! the window manager starts and when AppKit says the screens changed
//! (`NSApplicationDidChangeScreenParametersNotification`: a screen came or went, or its scale
//! changed), never on a timer.

use std::sync::mpsc::Sender;
use std::sync::Mutex;

use block2::RcBlock;
use dsa_host_core::compositor::caption::CaptionBand;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;

use super::manager::ManagerEvent;
use crate::objc::{class, ns_string};

/// The manager's events once it listens, and the bands (each screen's density with its band)
/// measured before it did.
type Slot = (
    Option<Sender<ManagerEvent>>,
    Option<Vec<(u32, CaptionBand)>>,
);

/// Where the bands go: the manager's events once it listens, and the bands measured before it
/// did, which it is given when it starts listening.
static SLOT: Mutex<Slot> = Mutex::new((None, None));

/// The manager thread listens: the bands measured so far go to it now, and those measured
/// later at once.
pub fn listen(events: Sender<ManagerEvent>) {
    if let Ok(mut slot) = SLOT.lock() {
        if let Some(bands) = slot.1.take() {
            let _ = events.send(ManagerEvent::Screens(bands));
        }
        slot.0 = Some(events);
    }
}

/// Measures the bands and hands them to the manager.
fn measured() {
    let bands = crate::compositor::window::screen_bands();
    if bands.is_empty() {
        return;
    }
    if let Ok(mut slot) = SLOT.lock() {
        match &slot.0 {
            Some(events) => {
                let _ = events.send(ManagerEvent::Screens(bands));
            }
            None => slot.1 = Some(bands),
        }
    }
}

/// Measures the bands now and whenever the screens change, for as long as the window manager
/// runs. Call on the main thread.
pub fn watch() {
    measured();
    unsafe {
        let Ok(centers) = class(c"NSNotificationCenter") else {
            return;
        };
        let center: *mut AnyObject = msg_send![centers, defaultCenter];
        let Ok(queues) = class(c"NSOperationQueue") else {
            return;
        };
        let main_queue: *mut AnyObject = msg_send![queues, mainQueue];
        if center.is_null() || main_queue.is_null() {
            return;
        }
        let changed = RcBlock::new(|_note: *mut AnyObject| measured());
        let none: *mut AnyObject = std::ptr::null_mut();
        let observer: Option<Retained<AnyObject>> = msg_send![
            center,
            addObserverForName: &*ns_string("NSApplicationDidChangeScreenParametersNotification"),
            object: none,
            queue: main_queue,
            usingBlock: &*changed
        ];
        // The window manager watches until it quits, which ends the process.
        std::mem::forget(observer);
    }
}
