//! What the AT-SPI provider shares between its threads, and the watch of each window's tree.
//!
//! A window asks the guest for its task's tree only once a client reads into it
//! ([`Shared::asked`]): a thread then watches the tree through the service's local API
//! ([`HostApiClient::watch_accessibility`]), applies what comes to the window's objects and
//! raises their events. Once no client has asked for the grace period and none listens for
//! events ([`Shared::listening`]), the thread ends, its connection closes and the guest stops
//! reading the task. A window nobody reads never dials the service, so the guest reads
//! nothing for it.
//!
//! A tree that breaks the rules is dropped and logged, and the watch starts over; nothing a
//! tree holds can end the compositor.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::accessibility::{
    AccessibilityTarget, ActionRequest, GuestAccessibility, NodeAction, PresenceChange, TreeError,
    TreeUpdate,
};
use dsa_host_core::follower::{NoStarts, Reconnect, ServiceStarts};
use dsa_host_core::host_api::{HostApiClient, TreeTurn};
use dsa_host_core::queue::Bell;
use dsa_transport::{Connector, Stop};

use super::objects::{Access, Event, Object, TitleCommand, WindowFacts};

/// Dials the service's local API, once for each watch.
pub type ApiConnect = Arc<dyn Fn() -> Box<dyn Connector> + Send + Sync>;

/// Where a title bar button's action goes: the compositor's main thread.
pub type Commands = Arc<dyn Fn(TitleCommand) + Send + Sync>;

/// Where the provider writes what it reports.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// Where events go: the accessibility bus, while the provider is on it.
pub trait EventSink: Send + Sync {
    fn emit(&self, events: &[Event]);
}

/// The build a watch names itself by.
const BUILD: &str = "dsa-compositor accessibility";

/// The key a desktop widget's window has among the windows: its widget ID, negated, so it
/// never meets a task's ID (never negative) and a widget's window and a task's window of the
/// same number keep their own trees.
pub fn widget_window_key(widget_id: i32) -> i32 {
    -widget_id.abs()
}

/// Whose tree the window of `key` shows: a widget's for a key of [`widget_window_key`], else
/// its task's.
pub fn target_of(key: i32) -> AccessibilityTarget {
    if key < 0 {
        AccessibilityTarget::Widget(-key)
    } else {
        AccessibilityTarget::Task(key)
    }
}

/// How long a watch waits for the service.
const CONNECT: Duration = Duration::from_secs(5);

/// What the provider's threads share.
pub struct Shared {
    access: Mutex<Access>,
    connect: Option<ApiConnect>,
    commands: Commands,
    log: Log,
    sink: Mutex<Option<Arc<dyn EventSink>>>,
    /// Whether a screen reader runs, as the session's accessibility status says.
    screen_reader: AtomicBool,
    /// Whether a client on the accessibility bus has registered for events.
    listeners: AtomicBool,
    next_watch: AtomicU64,
    /// What ends each running watch's wait for the service, by watch: the window closing, or
    /// no client being able to read any longer.
    watch_stops: Mutex<HashMap<u64, Stop>>,
    /// What each running watch sleeps on while it is connected, by watch: rung when a client
    /// asks for an action, and when a screen reader or a client that listens comes or goes.
    watch_bells: Mutex<HashMap<u64, Bell>>,
    /// Makes what tells a watch that the service listens again; until the compositor says, nothing
    /// does, and a watch that cannot reach the service waits for its window to go.
    starts: Mutex<StartsFactory>,
    /// Rung when the provider comes onto the accessibility bus or leaves it, for whoever asked
    /// ([`Shared::ring_on_connection_change`]); nobody does in a real run.
    connection_changed: dsa_host_core::queue::Bells,
}

/// Makes what tells a watch that the service has begun listening
/// ([`dsa_host_core::follower::ServiceStarts`]).
pub type StartsFactory = Arc<dyn Fn() -> Box<dyn ServiceStarts> + Send + Sync>;

impl Shared {
    /// The provider's state for `access`. Without `connect` no tree is ever watched; title
    /// bar actions go to `commands`.
    pub fn new(
        access: Access,
        connect: Option<ApiConnect>,
        commands: Commands,
        log: Log,
    ) -> Arc<Shared> {
        Arc::new(Shared {
            access: Mutex::new(access),
            connect,
            commands,
            log,
            sink: Mutex::new(None),
            screen_reader: AtomicBool::new(false),
            listeners: AtomicBool::new(false),
            next_watch: AtomicU64::new(0),
            watch_stops: Mutex::new(HashMap::new()),
            watch_bells: Mutex::new(HashMap::new()),
            starts: Mutex::new(Arc::new(|| Box::new(NoStarts) as Box<dyn ServiceStarts>)),
            connection_changed: Default::default(),
        })
    }

    /// The windows' objects, behind the one lock every thread takes briefly.
    pub fn lock(&self) -> MutexGuard<'_, Access> {
        self.access.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn log(&self, line: &str) {
        (self.log)(line);
    }

    /// Sends `events` to the clients, while the provider is on the accessibility bus.
    pub fn emit(&self, events: &[Event]) {
        if events.is_empty() {
            return;
        }
        let sink = self.sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sink) = sink {
            sink.emit(events);
        }
    }

    /// The provider came onto the accessibility bus (`Some`) or left it (`None`).
    pub fn set_sink(&self, sink: Option<Arc<dyn EventSink>>) {
        *self.sink.lock().unwrap_or_else(|e| e.into_inner()) = sink;
        self.connection_changed.ring();
    }

    /// Rings `bell` each time the provider comes onto the accessibility bus or leaves it, so
    /// what waits for [`Shared::connected`] sleeps until then.
    pub fn ring_on_connection_change(&self, bell: &Bell) {
        self.connection_changed.add(bell.clone());
    }

    /// Whether the provider is on the accessibility bus, where clients can read the windows.
    pub fn connected(&self) -> bool {
        self.sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub fn set_screen_reader(&self, on: bool) {
        let was = self.listening();
        if self.screen_reader.swap(on, Ordering::Relaxed) != on {
            self.listening_changed(was);
        }
    }

    pub fn set_listeners(&self, on: bool) {
        let was = self.listening();
        if self.listeners.swap(on, Ordering::Relaxed) != on {
            self.listening_changed(was);
        }
    }

    /// A screen reader, or a client that listens for events, came or went: each watch hears
    /// of it. When the last one went, each window's grace starts now, as it would have while
    /// a watch looked at its clients all along.
    fn listening_changed(&self, was: bool) {
        if was && !self.listening() {
            let now = Instant::now();
            let mut access = self.lock();
            for task_id in access.task_ids() {
                if let Some(window) = access.window_mut(task_id) {
                    window.presence.poll(now, true);
                }
            }
        }
        self.ring_watches();
    }

    /// Wakes every running watch, for what changed.
    fn ring_watches(&self) {
        for bell in self.bells().values() {
            bell.ring();
        }
    }

    /// When the watch `id` of `task_id`'s window should next look whether its clients have
    /// gone: the end of the grace, or never while one listens.
    fn presence_due(&self, task_id: i32, id: u64) -> Option<Instant> {
        let listening = self.listening();
        let access = self.lock();
        let window = access.window(task_id)?;
        if window.watch != Some(id) {
            return Some(Instant::now());
        }
        window.presence.due(listening)
    }

    fn bells(&self) -> MutexGuard<'_, HashMap<u64, Bell>> {
        self.watch_bells.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a client listens for events: then every watched window keeps its tree, since
    /// the client hears its changes without asking again.
    pub fn listening(&self) -> bool {
        self.screen_reader.load(Ordering::Relaxed) || self.listeners.load(Ordering::Relaxed)
    }

    /// Whether the desktop's screen reader is on: then Android sends each watched task's
    /// focus at once, and its other changes sooner.
    pub fn screen_reader(&self) -> bool {
        self.screen_reader.load(Ordering::Relaxed)
    }

    /// The window of `task_id` opened, or what it shows changed.
    pub fn sync(&self, task_id: i32, facts: WindowFacts) {
        let events = self.lock().sync(task_id, facts);
        self.emit(&events);
    }

    /// The window of `task_id` closed; its watch ends with it.
    pub fn close(&self, task_id: i32) {
        let watch = self.lock().window(task_id).and_then(|window| window.watch);
        if let Some(id) = watch {
            self.end_wait(id);
        }
        let events = self.lock().close(task_id);
        self.emit(&events);
    }

    /// A client read into the window of `task_id`: the guest is asked for its tree if no
    /// watch runs yet.
    pub fn asked(self: &Arc<Self>, task_id: i32) {
        let Some(connect) = self.connect.clone() else {
            return;
        };
        let (id, actions) = {
            let mut access = self.lock();
            let Some(window) = access.window_mut(task_id) else {
                return;
            };
            window.presence.asked(Instant::now());
            if window.watch.is_some() {
                return;
            }
            let id = self.next_watch.fetch_add(1, Ordering::Relaxed) + 1;
            let (sender, actions) = mpsc::channel();
            window.watch = Some(id);
            access.attach_actions(task_id, sender);
            (id, actions)
        };
        self.log(&format!(
            "task {task_id}: an accessibility client reads the window; watching its \
             accessibility tree"
        ));
        let stop = Stop::new();
        self.stops().insert(id, stop.clone());
        let shared = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("dsa-compositor-accessibility".into())
            .spawn(move || {
                watch(&shared, task_id, id, connect, actions, &stop);
                shared.stops().remove(&id);
            });
        if let Err(why) = spawned {
            self.log(&format!("could not watch the accessibility tree: {why}"));
            self.stops().remove(&id);
            let mut access = self.lock();
            if let Some(window) = access.window_mut(task_id) {
                window.watch = None;
                window.actions = None;
                window.presence.end();
            }
        }
    }

    /// Ends every window's watch: no client can be reading any longer.
    pub fn end_watches(&self) {
        let mut access = self.lock();
        for task_id in access.task_ids() {
            if let Some(window) = access.window_mut(task_id) {
                window.presence.end();
            }
        }
        drop(access);
        for stop in self.stops().values() {
            stop.stop();
        }
    }

    /// Carries out action `index` of `object`: a node's goes to Android, a button's to the
    /// compositor. An error says why it could not be.
    pub fn perform(&self, object: Object, index: i32) -> Result<(), String> {
        let command = self.lock().perform(object, index)?;
        match command {
            Some(command) => (self.commands)(command),
            // A node's action waits for its watch: wake it.
            None => self.ring_watches(),
        }
        Ok(())
    }

    /// Asks Android to do `action` on the node `object`.
    pub fn request(&self, object: Object, action: NodeAction, text: String) -> Result<(), String> {
        self.lock().request(object, action, text)?;
        self.ring_watches();
        Ok(())
    }

    /// Whether watch `id` should end, cleaning up after it when it should: the window has
    /// closed, another watch took its place, or no client wants the tree any longer.
    fn should_stop(&self, task_id: i32, id: u64) -> bool {
        let listening = self.listening();
        let events = {
            let mut access = self.lock();
            let Some(window) = access.window_mut(task_id) else {
                return true;
            };
            if window.watch != Some(id) {
                return true;
            }
            let stop = window.presence.poll(Instant::now(), listening)
                == Some(PresenceChange::Stop)
                || !window.presence.active();
            if !stop {
                return false;
            }
            window.watch = None;
            window.actions = None;
            access.clear(task_id)
        };
        self.log(&format!(
            "task {task_id}: no accessibility client reads the window; stopped watching its \
             accessibility tree"
        ));
        self.emit(&events);
        true
    }

    /// Takes an update for watch `id`.
    fn apply(&self, task_id: i32, id: u64, update: TreeUpdate) -> Result<(), TreeError> {
        let events = {
            let mut access = self.lock();
            if access.window(task_id).and_then(|window| window.watch) != Some(id) {
                return Ok(());
            }
            access.apply(task_id, update)?
        };
        self.emit(&events);
        Ok(())
    }

    /// Forgets the tree of watch `id`, which a new watch reads again whole.
    fn reset(&self, task_id: i32, id: u64) {
        let events = {
            let mut access = self.lock();
            if access.window(task_id).and_then(|window| window.watch) != Some(id) {
                return;
            }
            access.clear(task_id)
        };
        self.emit(&events);
    }

    /// Has each watch wait for the service with what `starts` makes: on Linux, the local API's
    /// socket appearing.
    pub fn wait_for_service_with(&self, starts: StartsFactory) {
        *self.starts.lock().unwrap_or_else(|e| e.into_inner()) = starts;
    }

    fn stops(&self) -> MutexGuard<'_, HashMap<u64, Stop>> {
        self.watch_stops.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends the wait of watch `id` for the service, and every later one.
    fn end_wait(&self, id: u64) {
        if let Some(stop) = self.stops().get(&id) {
            stop.stop();
        }
    }
}

/// Watch `id` of the task's tree: watches it through the service until it should end, and
/// starts over when the connection ends or a tree cannot be taken. While connected it sleeps
/// until Android sends something, a client asks for an action, a screen reader or a listening
/// client comes or goes, the window closes, or the grace for its clients ends; nothing else
/// wakes it.
fn watch(
    shared: &Shared,
    task_id: i32,
    id: u64,
    connect: ApiConnect,
    actions: Receiver<ActionRequest>,
    stop: &Stop,
) {
    let mut failures = 0u32;
    let mut starts = (shared
        .starts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone())();
    let mut reach = Reconnect::new(&mut *starts);
    while reach.next(stop) {
        if shared.should_stop(task_id, id) {
            return;
        }
        let mut connector = connect();
        let target = target_of(task_id);
        let stream =
            HostApiClient::connect(&mut *connector, BUILD, CONNECT).and_then(
                |client| match target {
                    AccessibilityTarget::Task(task_id) => client.watch_accessibility(task_id),
                    AccessibilityTarget::Widget(widget_id) => {
                        client.watch_widget_accessibility(widget_id)
                    }
                },
            );
        let stream = match stream {
            Ok(stream) => stream,
            Err(why) => {
                failures += 1;
                if failures == 1 {
                    shared.log(&format!(
                        "{target}: could not watch the accessibility tree: {why}"
                    ));
                }
                continue;
            }
        };
        failures = 0;
        reach.ended();
        let bell = Bell::new();
        shared.bells().insert(id, bell.clone());
        // A new watch starts as not listening; the service hears when a screen reader is on.
        let mut told = false;
        let turned = stream.follow(
            stop,
            &bell,
            || shared.presence_due(task_id, id),
            |sender, event| {
                let Some(event) = event else {
                    if shared.should_stop(task_id, id) {
                        return TreeTurn::End;
                    }
                    let fast = shared.screen_reader();
                    if fast != told {
                        if sender.set_listening(fast).is_err() {
                            return TreeTurn::Again;
                        }
                        told = fast;
                    }
                    loop {
                        match actions.try_recv() {
                            Ok(action) => {
                                if sender.perform(&action).is_err() {
                                    return TreeTurn::Again;
                                }
                            }
                            Err(TryRecvError::Empty) => return TreeTurn::Wait,
                            // The window took another watch, or closed.
                            Err(TryRecvError::Disconnected) => return TreeTurn::End,
                        }
                    }
                };
                match event {
                    Ok(GuestAccessibility::Tree(update)) => {
                        match shared.apply(task_id, id, update) {
                            Ok(()) => TreeTurn::Wait,
                            // A change that missed its tree: watch again, for a full tree.
                            Err(TreeError::Epoch { .. }) => TreeTurn::Again,
                            Err(TreeError::Malformed(why)) => {
                                shared.log(&format!(
                                    "task {task_id}: dropped an accessibility tree: {why}"
                                ));
                                shared.reset(task_id, id);
                                TreeTurn::Again
                            }
                        }
                    }
                    Ok(GuestAccessibility::Announcement(announcement)) => {
                        shared.emit(&[Event::Announcement {
                            object: Object::Window(task_id),
                            text: announcement.text,
                            assertive: announcement.assertive,
                        }]);
                        TreeTurn::Wait
                    }
                    Ok(GuestAccessibility::ActionResult(result)) => {
                        if let Err(why) = result.outcome {
                            shared.log(&format!(
                                "task {task_id}: an accessibility action was not done: {why}"
                            ));
                        }
                        TreeTurn::Wait
                    }
                    Err(why) => {
                        shared.log(&format!(
                            "task {task_id}: the accessibility watch ended: {why}"
                        ));
                        shared.reset(task_id, id);
                        TreeTurn::Again
                    }
                }
            },
        );
        shared.bells().remove(&id);
        match turned {
            Ok(TreeTurn::Again) | Ok(TreeTurn::Wait) => {}
            Ok(TreeTurn::End) => return,
            Err(why) => {
                shared.log(&format!(
                    "{target}: could not follow the accessibility tree: {why}"
                ));
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A desktop widget's window is one of the provider's windows under a key of its own,
    /// whose watch names the widget, never a task of the same number.
    #[test]
    fn fr18_widget_tree_watch_names_the_widget() {
        let key = widget_window_key(12);
        assert!(key < 0);
        assert_eq!(target_of(key), AccessibilityTarget::Widget(12));
        assert_eq!(target_of(12), AccessibilityTarget::Task(12));
        assert_eq!(target_of(0), AccessibilityTarget::Task(0));
        // Its objects' paths name it and come back to it.
        let window = super::super::objects::Object::Window(key);
        assert_eq!(
            super::super::objects::Object::from_path(&window.path()),
            Some(window)
        );
    }
}
