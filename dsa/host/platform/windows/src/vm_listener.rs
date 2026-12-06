//! A listener for the Android VM's control channel that follows the VM's ID.
//!
//! Hyper-V sockets are addressed by the VM's runtime ID, which HCS assigns each time the VM
//! is created, so the host cannot bind its listener before the VM exists, and must bind
//! again after a restart. [`VmBoundListener`] waits until the launcher publishes the ID in
//! a [`VmIdSlot`], binds then, and rebinds when the ID changes.
//!
//! Nothing here looks at the slot on a timer. Publishing an ID wakes a listener that waits
//! for one, and changing or withdrawing it ends the accept on the old VM's listener through
//! that listener's closer, so the waiting thread sleeps until something changes.
//!
//! The binding itself is a function, so this logic is tested on every platform with the
//! in-memory transport; on Windows the function binds an `HvSocketListener`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dsa_transport::{Closer, Connection, Listener, TransportError};

use crate::guid::Guid;

/// Where the launcher publishes the running VM's ID, and clears it when the VM stops. Clones
/// share it. Whoever waits for it is woken when it changes.
#[derive(Clone, Default)]
pub struct VmIdSlot {
    inner: Arc<SlotInner>,
}

#[derive(Default)]
struct SlotInner {
    state: Mutex<SlotState>,
    changed: Condvar,
}

#[derive(Default)]
struct SlotState {
    id: Option<Guid>,
    next: u64,
    /// Used when the ID changes: the closers of listeners bound to the ID before.
    on_change: Vec<(u64, Closer)>,
    /// Called after every change of the ID, for as long as the slot lives.
    watchers: Vec<Watcher>,
}

/// What [`VmIdSlot::watch`] calls after a change.
type Watcher = Arc<dyn Fn() + Send + Sync>;

impl VmIdSlot {
    /// A slot that already holds `id`.
    pub fn with(id: Option<Guid>) -> VmIdSlot {
        let slot = VmIdSlot::default();
        slot.set(id);
        slot
    }

    fn lock(&self) -> MutexGuard<'_, SlotState> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The ID published now.
    pub fn get(&self) -> Option<Guid> {
        self.lock().id
    }

    /// Publishes `id` (or withdraws it with `None`) and wakes whoever waits on the slot. A
    /// listener bound to the ID before is ended, so its accept returns at once.
    pub fn set(&self, id: Option<Guid>) {
        self.update(|_| id);
    }

    /// Replaces the ID with what `update` makes of it, as one step.
    pub fn update(&self, update: impl FnOnce(Option<Guid>) -> Option<Guid>) -> Option<Guid> {
        let (id, ended, watchers) = {
            let mut state = self.lock();
            let id = update(state.id);
            if state.id == id {
                return id;
            }
            state.id = id;
            (
                id,
                std::mem::take(&mut state.on_change),
                state.watchers.clone(),
            )
        };
        self.inner.changed.notify_all();
        for (_, closer) in ended {
            closer.close();
        }
        for watcher in watchers {
            watcher();
        }
        id
    }

    /// Calls `watch` after every change of the ID, on the thread that made it and outside the
    /// slot's lock, so `watch` may read the slot. Nothing calls it while the ID stays: whoever
    /// follows the VM sleeps until it changes.
    pub fn watch(&self, watch: impl Fn() + Send + Sync + 'static) {
        self.lock().watchers.push(Arc::new(watch));
    }

    /// Uses `closer` when the ID changes from `id` (at once, when it already has).
    fn close_on_change(&self, id: Guid, closer: Closer) -> Option<u64> {
        let mut state = self.lock();
        if state.id != Some(id) {
            drop(state);
            closer.close();
            return None;
        }
        let key = state.next;
        state.next += 1;
        state.on_change.push((key, closer));
        Some(key)
    }

    fn forget(&self, key: u64) {
        self.lock()
            .on_change
            .retain(|(registered, _)| *registered != key);
    }

    /// Wakes every thread waiting on the slot, so it can look at its own state.
    fn wake(&self) {
        let _state = self.lock();
        self.inner.changed.notify_all();
    }
}

/// Makes the listener for one VM ID.
pub type BindFn = Box<dyn FnMut(Guid) -> Result<Box<dyn Listener>, TransportError> + Send>;

/// The listener bound now, its VM, and its registration with the slot.
struct Bound {
    id: Guid,
    listener: Box<dyn Listener>,
    registration: Option<u64>,
}

/// What the closer of a [`VmBoundListener`] reaches from another thread.
#[derive(Default)]
struct Ending {
    closed: AtomicBool,
    /// The closer of the listener bound now, if any.
    bound: Mutex<Option<Closer>>,
}

pub struct VmBoundListener {
    slot: VmIdSlot,
    bind: BindFn,
    bound: Option<Bound>,
    ending: Arc<Ending>,
}

impl VmBoundListener {
    pub fn new(slot: VmIdSlot, bind: BindFn) -> VmBoundListener {
        VmBoundListener {
            slot,
            bind,
            bound: None,
            ending: Arc::default(),
        }
    }

    fn closed(&self) -> bool {
        self.ending.closed.load(Ordering::SeqCst)
    }

    /// Lets go of the listener bound now: no VM, or another one.
    fn unbind(&mut self) {
        if let Some(bound) = self.bound.take() {
            if let Some(key) = bound.registration {
                self.slot.forget(key);
            }
        }
        *self.ending.bound.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Waits until the slot holds an ID, the closer is used or `deadline` passes.
    fn wait_for_id(&self, deadline: Option<Instant>) -> Result<Guid, TransportError> {
        let mut state = self.slot.lock();
        loop {
            if self.closed() {
                return Err(TransportError::Closed);
            }
            if let Some(id) = state.id {
                return Ok(id);
            }
            state = match deadline {
                None => self
                    .slot
                    .inner
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner()),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(TransportError::Timeout);
                    }
                    self.slot
                        .inner
                        .changed
                        .wait_timeout(state, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
            };
        }
    }
}

impl Drop for VmBoundListener {
    fn drop(&mut self) {
        self.unbind();
    }
}

impl Listener for VmBoundListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        loop {
            if self.closed() {
                return Err(TransportError::Closed);
            }
            if self.slot.get().is_none() {
                // No VM, so nobody can connect; a listener for an old VM is no use either.
                self.unbind();
            }
            let id = self.wait_for_id(deadline)?;
            if self.bound.as_ref().map(|bound| bound.id) != Some(id) {
                self.unbind();
                let listener = (self.bind)(id)?;
                let closer = listener.closer();
                *self.ending.bound.lock().unwrap_or_else(|e| e.into_inner()) = Some(closer.clone());
                // A closer used before this point found no listener; end this one now.
                if self.closed() {
                    closer.close();
                }
                let registration = self.slot.close_on_change(id, closer);
                self.bound = Some(Bound {
                    id,
                    listener,
                    registration,
                });
            }
            let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            let bound = self.bound.as_mut().expect("bound above");
            match bound.listener.accept(left) {
                Err(TransportError::Closed) if !self.closed() && self.slot.get() != Some(id) => {
                    // The VM changed or went away while this waited: its listener was ended
                    // so this can follow.
                    self.unbind();
                }
                other => return other,
            }
        }
    }

    fn closer(&self) -> Closer {
        let (ending, slot) = (Arc::clone(&self.ending), self.slot.clone());
        Closer::new(move || {
            ending.closed.store(true, Ordering::SeqCst);
            slot.wake();
            if let Some(bound) = ending
                .bound
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                bound.close();
            }
        })
    }
}
