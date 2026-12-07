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
//! the system refused for a VM fails again the same way for as long as the VM keeps its ID, so
//! after a failure [`Listener::watch_accept_again`] rings the accept loop when the ID changes.
//! The loop ([`dsa_host_core::accept_wait::accept_until_stopped`]) also wakes when one of its
//! own connections ends, for a failure that came from handles or memory running out, which
//! another VM does not end.
//!
//! The binding itself is a function, so this logic is tested on every platform with the
//! in-memory transport; on Windows the function binds an `HvSocketListener`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dsa_transport::{AcceptAgain, AcceptWatch, Closer, Connection, Listener, TransportError};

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
    /// What the accept loop gave [`Listener::watch_accept_again`] after a failure, so the
    /// closer wakes its wait too.
    watching: Mutex<Option<Closer>>,
}

pub struct VmBoundListener {
    slot: VmIdSlot,
    bind: BindFn,
    bound: Option<Bound>,
    ending: Arc<Ending>,
    /// The VM the last accept failed for: its bind failed, or the listener bound for it did.
    /// Counted against the VM the accept bound for, not the one the slot held when it began, so
    /// an accept that first waited for a VM is not tried again for the VM it then failed for.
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
            let watching = ending
                .watching
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(again) = watching {
                again.close();
            }
        })
    }

    /// Uses `again` once the VM the failure was for is replaced or goes away (at once, when it
    /// already has), or the closer is used: binding for that VM again would fail the same way.
    /// Another VM is a new address to listen on, and none unbinds; the next accept binds afresh.
    /// Nothing waits here, so the loop also hears its own connections end.
    fn watch_accept_again(&mut self, again: Closer) -> AcceptAgain {
        let Some(failed) = self.failed.take() else {
            // Nothing failed for a VM, so nothing stands in the way of the next accept.
            again.close();
            return AcceptAgain::Watching(AcceptWatch::done());
        };
        *self
            .ending
            .watching
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(again.clone());
        if self.closed() {
            again.close();
        }
        let registration = self.slot.close_on_change(failed, again);
        let (slot, ending) = (self.slot.clone(), Arc::clone(&self.ending));
        AcceptAgain::Watching(AcceptWatch::new(move || {
            if let Some(key) = registration {
                slot.forget(key);
            }
            *ending.watching.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }))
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

    /// What the accept loop did, in order.
    #[derive(Debug, PartialEq)]
    enum Step {
        Failed,
        /// The accept returned [`TransportError::Closed`]: the listener's closer was used.
        Closed,
        Accepted,
        Ended,
    }

    /// The connections the loop took, each with the hold that counts it, kept until the test
    /// lets them go.
    type Kept = Arc<Mutex<Vec<(Box<dyn Connection>, dsa_host_core::accept_wait::Hold)>>>;

    /// Runs the accept loop every port of the VM runs (the renderer's and the compositor's
    /// graphics ports among them) on a thread of its own, with a stop nobody sets: the
    /// listener's closer ends it.
    fn serve(mut listener: VmBoundListener) -> (mpsc::Receiver<Step>, Kept) {
        let (tx, rx) = mpsc::channel();
        let kept: Kept = Arc::default();
        let keep = Arc::clone(&kept);
        thread::spawn(move || {
            let (failed, accepted) = (tx.clone(), tx.clone());
            let _ = dsa_host_core::accept_wait::accept_until_stopped(
                &mut listener,
                &dsa_transport::Stop::new(),
                |error| {
                    let _ = failed.send(if *error == TransportError::Closed {
                        Step::Closed
                    } else {
                        Step::Failed
                    });
                },
                |connection, hold| {
                    keep.lock().unwrap().push((connection, hold));
                    let _ = accepted.send(Step::Accepted);
                },
            );
            let _ = tx.send(Step::Ended);
        });
        (rx, kept)
    }

    /// The connector of the first listener `binds` made, once it is made.
    fn first_made(binds: &Binds) -> (Guid, memory::MemoryConnector) {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(made) = binds.made.lock().unwrap().first() {
                break made.clone();
            }
            assert!(Instant::now() < deadline, "the VM was never bound");
            thread::yield_now();
        }
    }

    #[test]
    fn nfr3_a_listener_that_cannot_bind_for_a_vm_sleeps_until_the_vm_changes() {
        let slot = VmIdSlot::with(Some(id(1)));
        let binds = Binds::default();
        let listener = VmBoundListener::new(slot.clone(), binds.bind());
        let closer = listener.closer();
        let (steps, _kept) = serve(listener);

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
        let (vm, mut connector) = first_made(&binds);
        assert_eq!(vm, id(2));
        let _connection = connector.connect(WAIT).expect("connect");
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Accepted));
        assert_eq!(binds.failed.load(Ordering::SeqCst), 1);
        assert_eq!(binds.made.lock().unwrap().len(), 1);
        closer.close();
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Closed));
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Ended));
    }

    /// The compositor's graphics listeners start before the window manager has heard which VM
    /// runs, so their first accept waits for the VM and only then fails for it. That failure is
    /// counted against the VM the bind was for. Counted against the VM the slot held when the
    /// accept began (none), it was tried again at once: each listener bound twice for the same
    /// VM at every start.
    #[test]
    fn nfr3_a_listener_that_waited_for_the_vm_and_cannot_bind_for_it_does_not_bind_again() {
        let slot = VmIdSlot::default();
        let binds = Binds::default();
        let listener = VmBoundListener::new(slot.clone(), binds.bind());
        let closer = listener.closer();
        let (steps, _kept) = serve(listener);

        assert!(
            steps.recv_timeout(QUIET).is_err(),
            "nothing to bind for yet"
        );
        slot.set(Some(id(1)));
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Failed));
        assert!(steps.recv_timeout(QUIET).is_err());
        assert_eq!(
            binds.failed.load(Ordering::SeqCst),
            1,
            "the listener bound again for the VM it had just failed for"
        );
        closer.close();
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Closed));
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Ended));
    }

    #[test]
    fn nfr3_a_listener_waiting_after_a_failure_ends_on_its_closer() {
        let slot = VmIdSlot::with(Some(id(1)));
        let binds = Binds::default();
        let listener = VmBoundListener::new(slot, binds.bind());
        let closer = listener.closer();
        let (steps, _kept) = serve(listener);

        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Failed));
        assert!(steps.recv_timeout(QUIET).is_err());
        closer.close();
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Closed));
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Ended));
        assert_eq!(binds.failed.load(Ordering::SeqCst), 1);
    }

    /// A bound listener whose accepts take their answers from the test, each told to the test
    /// as it begins. Its closer answers [`TransportError::Closed`].
    struct Answered {
        accepts: mpsc::Sender<()>,
        answers: mpsc::Receiver<Result<Box<dyn Connection>, TransportError>>,
        end: mpsc::Sender<Result<Box<dyn Connection>, TransportError>>,
    }

    impl Listener for Answered {
        fn accept(&mut self, _: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
            let _ = self.accepts.send(());
            self.answers.recv().unwrap_or(Err(TransportError::Closed))
        }
        fn closer(&self) -> Closer {
            let end = Mutex::new(self.end.clone());
            Closer::new(move || {
                let _ = end.lock().unwrap().send(Err(TransportError::Closed));
            })
        }
    }

    /// A Hyper-V listener's accept also fails when the process runs out of handles or memory.
    /// Another VM does not end that, and the VM may run on for hours; one of the port's own
    /// connections ending gives back what a new one needs. So the port sleeps until the VM
    /// changes or one of its connections ends, whichever comes first.
    #[test]
    fn nfr3_a_listener_that_fails_for_want_of_handles_tries_again_when_one_of_its_connections_ends()
    {
        let slot = VmIdSlot::with(Some(id(5)));
        let (answer, answers) = mpsc::channel();
        let (accepting, accepts) = mpsc::channel();
        let binds = Arc::new(AtomicUsize::new(0));
        let bound = Arc::new(Mutex::new(Some(Answered {
            accepts: accepting,
            answers,
            end: answer.clone(),
        })));
        let counted = Arc::clone(&binds);
        let listener = VmBoundListener::new(
            slot,
            Box::new(move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                let listener = bound.lock().unwrap().take().expect("bound once");
                Ok(Box::new(listener) as Box<dyn Listener>)
            }),
        );
        let closer = listener.closer();
        let (steps, kept) = serve(listener);

        assert_eq!(accepts.recv_timeout(WAIT), Ok(()));
        let (_client, served) = memory::connection_pair();
        answer.send(Ok(Box::new(served))).unwrap();
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Accepted));
        // The loop goes straight on to the next accept, which fails for want of handles.
        assert_eq!(accepts.recv_timeout(WAIT), Ok(()));
        answer
            .send(Err(TransportError::Io {
                kind: std::io::ErrorKind::OutOfMemory,
                message: "no handle is left for a new connection".into(),
            }))
            .unwrap();
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Failed));
        assert!(
            steps.recv_timeout(QUIET).is_err(),
            "the listener tried again while the VM stayed and every connection was open"
        );
        assert!(
            accepts.try_recv().is_err(),
            "the listener accepted again while the VM stayed and every connection was open"
        );

        // The connection ends and gives its handles back: the same listener, for the same VM,
        // accepts again and takes the next connection. The loop then goes on to the accept
        // after it, which waits for the closer below.
        kept.lock().unwrap().clear();
        assert_eq!(accepts.recv_timeout(WAIT), Ok(()));
        let (_second, served) = memory::connection_pair();
        answer.send(Ok(Box::new(served))).unwrap();
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Accepted));
        assert_eq!(binds.load(Ordering::SeqCst), 1, "the VM was bound again");

        closer.close();
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Closed));
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Ended));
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
        let (steps, _kept) = serve(listener);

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
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Closed));
        assert_eq!(steps.recv_timeout(WAIT), Ok(Step::Ended));
    }
}
