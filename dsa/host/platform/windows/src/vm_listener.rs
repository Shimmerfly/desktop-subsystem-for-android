//! A listener for the Android VM's control channel that follows the VM's ID.
//!
//! Hyper-V sockets are addressed by the VM's runtime ID, which HCS assigns each time the VM
//! is created, so the host cannot bind its listener before the VM exists, and must bind
//! again after a restart. [`VmBoundListener`] waits until the launcher publishes the ID in
//! a [`VmIdSlot`], binds then, and rebinds when the ID changes.
//!
//! Nothing here looks at the slot on a timer. Publishing an ID wakes a listener that waits
//! for one, and changing or withdrawing it ends the accept on the old VM's listener through
//! that listener's closer, so the waiting thread sleeps until something changes. A bind that
//! failed for a VM, or a listener bound for it that failed, fails again the same way for as long
//! as the VM keeps its ID, so [`Listener::wait_to_accept_again`] sleeps until the ID changes.
//!
//! The binding itself is a function, so this logic is tested on every platform with the
//! in-memory transport; on Windows the function binds an `HvSocketListener`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dsa_transport::{AcceptAgain, Closer, Connection, Listener, TransportError};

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

/// Serves `listener` for as long as it takes connections: hands each to `serve`, tells `failed`
/// of each failure, and after a failure sleeps until the listener can accept again
/// ([`Listener::wait_to_accept_again`]), which for a [`VmBoundListener`] is when the VM changes.
/// Returns once the listener is closed, or knows of nothing that could end its failure (which a
/// [`VmBoundListener`] always does). Nothing tries again on a timer.
pub fn accept_each(
    listener: &mut dyn Listener,
    mut failed: impl FnMut(&TransportError),
    mut serve: impl FnMut(Box<dyn Connection>),
) {
    loop {
        match listener.accept(None) {
            Ok(connection) => serve(connection),
            Err(error) => {
                failed(&error);
                if error == TransportError::Closed
                    || listener.wait_to_accept_again() != AcceptAgain::Ready
                {
                    return;
                }
            }
        }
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
    /// The VM the last accept failed for: its bind failed, or the listener bound for it did.
    /// Either fails again the same way for as long as the VM keeps its ID.
    failed: Option<Guid>,
}

impl VmBoundListener {
    pub fn new(slot: VmIdSlot, bind: BindFn) -> VmBoundListener {
        VmBoundListener {
            slot,
            bind,
            bound: None,
            ending: Arc::default(),
            failed: None,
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
        let result = self.accept_for_the_vm(timeout);
        if let Err((id, error)) = &result {
            if !matches!(error, TransportError::Closed | TransportError::Timeout) {
                self.failed = *id;
            }
        }
        result.map_err(|(_, error)| error)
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

    /// Sleeps until the VM the failure was for is replaced or goes away: binding for it again,
    /// or accepting again on what was bound for it, would fail the same way. Another VM is a
    /// new address to listen on, and none unbinds. Ends once the closer is used.
    fn wait_to_accept_again(&mut self) -> AcceptAgain {
        let Some(failed) = self.failed.take() else {
            return if self.closed() {
                AcceptAgain::Closed
            } else {
                AcceptAgain::Ready
            };
        };
        {
            let mut state = self.slot.lock();
            loop {
                if self.closed() {
                    return AcceptAgain::Closed;
                }
                if state.id != Some(failed) {
                    break;
                }
                state = self
                    .slot
                    .inner
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
        // What was bound for the old VM is no use any more; the next accept binds afresh.
        self.unbind();
        AcceptAgain::Ready
    }
}

impl VmBoundListener {
    /// One accept, with the VM it was for when it failed.
    fn accept_for_the_vm(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Box<dyn Connection>, (Option<Guid>, TransportError)> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        loop {
            if self.closed() {
                return Err((None, TransportError::Closed));
            }
            if self.slot.get().is_none() {
                // No VM, so nobody can connect; a listener for an old VM is no use either.
                self.unbind();
            }
            let id = self.wait_for_id(deadline).map_err(|error| (None, error))?;
            if self.bound.as_ref().map(|bound| bound.id) != Some(id) {
                self.unbind();
                let listener = (self.bind)(id).map_err(|error| (Some(id), error))?;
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
                other => return other.map_err(|error| (Some(id), error)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! A listener that cannot listen for the VM sleeps until the VM changes: binding for the same
    //! VM again fails the same way. Nothing tries again on a timer.

    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use std::thread;

    use dsa_transport::memory;
    use dsa_transport::Connector;

    use super::*;

    const WAIT: Duration = Duration::from_secs(10);

    /// Long enough for a listener that tried again on a timer (the renderer's 500 ms, the
    /// compositor's 50 ms) to have tried again.
    const QUIET: Duration = Duration::from_millis(700);

    fn id(n: u32) -> Guid {
        Guid::new(n, 0, 0, [0; 8])
    }

    fn failure() -> TransportError {
        TransportError::Io {
            kind: std::io::ErrorKind::PermissionDenied,
            message: "the socket cannot be bound for this VM".into(),
        }
    }

    /// Binds that fail for `id(1)` and work for any other VM, each counted, with the
    /// connector of the last that worked.
    #[derive(Clone, Default)]
    struct Binds {
        failed: Arc<AtomicUsize>,
        made: Arc<Mutex<Vec<(Guid, memory::MemoryConnector)>>>,
    }

    impl Binds {
        fn bind(&self) -> BindFn {
            let binds = self.clone();
            Box::new(move |vm| {
                if vm == id(1) {
                    binds.failed.fetch_add(1, Ordering::SeqCst);
                    return Err(failure());
                }
                let (listener, connector) = memory::pair();
                binds.made.lock().unwrap().push((vm, connector));
                Ok(Box::new(listener))
            })
        }
    }

    /// What [`accept_each`] did, in order.
    #[derive(Debug, PartialEq)]
    enum Step {
        Failed,
        Accepted,
        Ended,
    }

    /// Runs [`accept_each`], as the renderer does, on a thread of its own.
    fn serve(mut listener: VmBoundListener) -> mpsc::Receiver<Step> {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (failed, accepted) = (tx.clone(), tx.clone());
            accept_each(
                &mut listener,
                |_| {
                    let _ = failed.send(Step::Failed);
                },
                |_| {
                    let _ = accepted.send(Step::Accepted);
                },
            );
            let _ = tx.send(Step::Ended);
        });
        rx
    }

    #[test]
    fn nfr3_a_listener_that_cannot_bind_for_a_vm_sleeps_until_the_vm_changes() {
        let slot = VmIdSlot::with(Some(id(1)));
        let binds = Binds::default();
        let listener = VmBoundListener::new(slot.clone(), binds.bind());
        let closer = listener.closer();
        let steps = serve(listener);

        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Failed));
        assert!(
            steps.recv_timeout(QUIET).is_err(),
            "the listener tried again while the VM stayed"
        );
        assert_eq!(
            binds.failed.load(Ordering::SeqCst),
            1,
            "the listener bound again for a VM it had already failed for"
        );

        // Another VM is a new address to listen on: it is tried at once, and once.
        slot.set(Some(id(2)));
        let mut connector = {
            let deadline = Instant::now() + WAIT;
            loop {
                if let Some((vm, connector)) = binds.made.lock().unwrap().first() {
                    assert_eq!(*vm, id(2));
                    break connector.clone();
                }
                assert!(Instant::now() < deadline, "the new VM was never bound");
                thread::yield_now();
            }
        };
        let _connection = connector.connect(WAIT).expect("connect");
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Accepted));
        assert_eq!(binds.failed.load(Ordering::SeqCst), 1);
        assert_eq!(binds.made.lock().unwrap().len(), 1);
        closer.close();
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Failed));
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Ended));
    }

    #[test]
    fn nfr3_a_listener_waiting_after_a_failure_ends_on_its_closer() {
        let slot = VmIdSlot::with(Some(id(1)));
        let binds = Binds::default();
        let listener = VmBoundListener::new(slot, binds.bind());
        let closer = listener.closer();
        let steps = serve(listener);

        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Failed));
        assert!(steps.recv_timeout(QUIET).is_err());
        closer.close();
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Ended));
        assert_eq!(binds.failed.load(Ordering::SeqCst), 1);
    }

    /// A listener bound for the VM whose accepts fail, each counted.
    struct Broken(Arc<AtomicUsize>);

    impl Listener for Broken {
        fn accept(&mut self, _: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(failure())
        }
        fn closer(&self) -> Closer {
            Closer::new(|| {})
        }
    }

    #[test]
    fn nfr3_a_listener_bound_for_a_vm_that_fails_is_not_tried_again_until_the_vm_changes() {
        let slot = VmIdSlot::with(Some(id(3)));
        let (accepts, binds) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (counted, bound) = (Arc::clone(&accepts), Arc::clone(&binds));
        let listener = VmBoundListener::new(
            slot.clone(),
            Box::new(move |_| {
                bound.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(Broken(Arc::clone(&counted))))
            }),
        );
        let closer = listener.closer();
        let steps = serve(listener);

        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Failed));
        assert!(steps.recv_timeout(QUIET).is_err());
        assert_eq!(accepts.load(Ordering::SeqCst), 1);

        // The next VM gets a listener of its own, bound once.
        slot.set(Some(id(4)));
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Failed));
        assert!(steps.recv_timeout(QUIET).is_err());
        assert_eq!(binds.load(Ordering::SeqCst), 2);
        assert_eq!(accepts.load(Ordering::SeqCst), 2);

        // No VM: nothing to wait for but the next one, or the closer.
        slot.set(None);
        assert!(steps.recv_timeout(QUIET).is_err());
        assert_eq!(binds.load(Ordering::SeqCst), 2);
        closer.close();
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Failed));
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Ended));
    }
}
