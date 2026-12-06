//! The event a waiting transport thread sleeps on beside its I/O, so that another thread can
//! end the wait at once.
//!
//! Winsock does not wake a thread blocked on a socket when another thread shuts the socket
//! down, and a pipe read waits on its own event. So each Windows listener and connection
//! keeps a manual-reset event that its [`Closer`] sets, and every wait is a
//! `WaitForMultipleObjects` on that event and the I/O's own. Once set it stays set, so every
//! later wait ends at once too.

use std::ffi::c_void;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use dsa_transport::Closer;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    RegisterWaitForSingleObject, SetEvent, UnregisterWaitEx, WaitForMultipleObjects,
    WaitForSingleObject, INFINITE, WT_EXECUTEONLYONCE,
};

use crate::pipe::{new_event, OwnedHandle};

/// A manual-reset event that, once set, ends every wait made with it.
pub(crate) struct StopEvent(OwnedHandle);

impl StopEvent {
    pub(crate) fn new() -> io::Result<Arc<StopEvent>> {
        Ok(Arc::new(StopEvent(new_event()?)))
    }

    pub(crate) fn set(&self) {
        // SAFETY: a valid event handle this value owns.
        unsafe { SetEvent(self.0 .0) };
    }

    pub(crate) fn is_set(&self) -> bool {
        // SAFETY: a valid event handle; a zero wait only reads its state.
        unsafe { WaitForSingleObject(self.0 .0, 0) == WAIT_OBJECT_0 }
    }

    /// The event's handle, for a wait of the caller's own; it stays open while this value
    /// lives.
    pub(crate) fn handle(&self) -> HANDLE {
        self.0 .0
    }

    /// A closer that sets this event.
    pub(crate) fn closer(self: &Arc<StopEvent>) -> Closer {
        let event = Arc::clone(self);
        Closer::new(move || event.set())
    }

    /// Waits until `other` is signalled, this event is set or `timeout` passes (never, when
    /// `None`). This event wins when both are, so an ended wait never takes more I/O.
    pub(crate) fn wait_with(&self, other: HANDLE, timeout: Option<Duration>) -> io::Result<Woken> {
        let handles = [self.0 .0, other];
        // SAFETY: two valid handles that outlive the wait.
        let waited =
            unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_millis(timeout)) };
        match waited {
            WAIT_OBJECT_0 => Ok(Woken::Stopped),
            w if w == WAIT_OBJECT_0 + 1 => Ok(Woken::Signalled),
            WAIT_TIMEOUT => Ok(Woken::TimedOut),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

/// What ended a [`StopEvent::wait_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Woken {
    Stopped,
    Signalled,
    TimedOut,
}

/// A wait's time in whole milliseconds, rounded up so a short wait never becomes a zero one
/// that returns before its time; `INFINITE` when there is no limit.
pub(crate) fn wait_millis(timeout: Option<Duration>) -> u32 {
    match timeout {
        None => u32::MAX,
        Some(timeout) => {
            let millis = timeout.as_nanos().div_ceil(1_000_000);
            millis.min(u32::MAX as u128 - 1) as u32
        }
    }
}

/// Uses a [`Closer`] once a kernel object is signalled (a process ending, say), through a
/// wait the system thread pool keeps, so no thread of this process waits or looks for it.
/// Dropping it cancels the wait; the object must stay open until then.
pub(crate) struct CloseOnSignal {
    wait: HANDLE,
    /// The closer the callback uses, owned here and freed once the wait is gone.
    context: *mut Closer,
}

// SAFETY: the wait handle may be unregistered from any thread, and the closer is Send + Sync.
unsafe impl Send for CloseOnSignal {}

unsafe extern "system" fn close_on_signal(context: *mut c_void, _timed_out: bool) {
    // SAFETY: the context is the closer `CloseOnSignal::new` boxed, which lives until the
    // wait is unregistered and every callback has returned.
    let closer = unsafe { &*(context as *const Closer) };
    closer.close();
}

impl CloseOnSignal {
    pub(crate) fn new(object: HANDLE, closer: Closer) -> io::Result<CloseOnSignal> {
        let context = Box::into_raw(Box::new(closer));
        let mut wait: HANDLE = std::ptr::null_mut();
        // SAFETY: a valid object handle, a callback with the right signature and a context
        // that outlives the wait (freed in Drop, after the wait is unregistered).
        let registered = unsafe {
            RegisterWaitForSingleObject(
                &mut wait,
                object,
                Some(close_on_signal),
                context as *const c_void,
                INFINITE,
                WT_EXECUTEONLYONCE,
            )
        };
        if registered == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: nothing else holds the context when the registration failed.
            drop(unsafe { Box::from_raw(context) });
            return Err(error);
        }
        Ok(CloseOnSignal { wait, context })
    }
}

impl Drop for CloseOnSignal {
    fn drop(&mut self) {
        // SAFETY: the wait this value registered; INVALID_HANDLE_VALUE makes the call return
        // only after a callback in progress has finished, so the context is free to go.
        unsafe { UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE) };
        // SAFETY: boxed in `new`, and no callback can use it any more.
        drop(unsafe { Box::from_raw(self.context) });
    }
}
