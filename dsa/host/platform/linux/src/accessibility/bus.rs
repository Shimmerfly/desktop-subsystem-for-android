//! The accessibility bus: the compositor's objects as AT-SPI's D-Bus interfaces.
//!
//! The session bus's `org.a11y.Bus` says whether accessibility is on (`IsEnabled`) and whether
//! a screen reader runs (`ScreenReaderEnabled`). While either is on, the provider connects to
//! the accessibility bus that `org.a11y.Bus` names, embeds its application in the registry's
//! desktop and answers every call on its objects. It follows the status through
//! `PropertiesChanged` signals, so nothing polls while accessibility is off, and it follows
//! which clients registered for events through the registry's signals, which keeps a watched
//! tree for as long as a client listens.
//!
//! The objects are answered by hand from each incoming message rather than registered one by
//! one: a window's nodes come and go many times a second, and their paths name their tree's
//! epoch, so registering each would cost more than answering it. A call on an object that is
//! gone gets D-Bus's unknown object error; nothing a client sends can end the compositor.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use dsa_host_core::accessibility::NodeAction;
use dsa_host_core::follower::ServiceStarts;
use serde::Serialize;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::{Header, Type as MessageType};
use zbus::zvariant::{DynamicType, ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::Message;

use super::atspi::{coord, layer, role, role_name, state};
use super::objects::{interface, Access, Event, Object, WindowEvent, APPLICATION_PATH, NULL_PATH};
use super::text::{self, Unit};
use super::watch::{EventSink, Shared};

const A11Y_BUS: &str = "org.a11y.Bus";
const A11Y_BUS_PATH: &str = "/org/a11y/bus";
const STATUS: &str = "org.a11y.Status";
const REGISTRY: &str = "org.a11y.atspi.Registry";
const REGISTRY_PATH: &str = "/org/a11y/atspi/registry";
const SOCKET: &str = "org.a11y.atspi.Socket";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const INTROSPECTABLE: &str = "org.freedesktop.DBus.Introspectable";
const PEER: &str = "org.freedesktop.DBus.Peer";
const EVENT_OBJECT: &str = "org.a11y.atspi.Event.Object";
const EVENT_WINDOW: &str = "org.a11y.atspi.Event.Window";

/// An AT-SPI object reference: a bus name and an object path.
type Reference = (String, OwnedObjectPath);

/// Whether accessibility is on, which the bus thread waits for, and how many times the
/// session's word on it came, so the bus thread can wait for the next word.
#[derive(Default)]
struct Enabled {
    /// On or off, and how many times it was set.
    state: Mutex<(bool, u64)>,
    changed: Condvar,
}

impl Enabled {
    fn set(&self, on: bool) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 = on;
        state.1 = state.1.wrapping_add(1);
        drop(state);
        self.changed.notify_all();
    }

    /// Waits until accessibility is on and was set since `seen`, and returns how many times
    /// it was set by then. `None` waits only for it to be on.
    fn wait(&self, seen: Option<u64>) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !state.0 || seen == Some(state.1) {
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.1
    }

    fn get(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).0
    }
}

/// Starts the provider: one thread follows the session's accessibility status, one serves the
/// accessibility bus while it is on.
pub fn start(shared: Arc<Shared>) {
    let enabled = Arc::new(Enabled::default());
    let spawned = {
        let shared = Arc::clone(&shared);
        let enabled = Arc::clone(&enabled);
        thread::Builder::new()
            .name("dsa-compositor-a11y-status".into())
            .spawn(move || follow_status(&shared, &enabled))
    };
    if let Err(why) = spawned {
        shared.log(&format!("accessibility: cannot follow its status: {why}"));
        return;
    }
    let spawned = {
        let shared = Arc::clone(&shared);
        thread::Builder::new()
            .name("dsa-compositor-a11y-bus".into())
            .spawn(move || serve_while_enabled(&shared, &enabled))
    };
    if let Err(why) = spawned {
        shared.log(&format!("accessibility: cannot serve its bus: {why}"));
    }
}

/// Reads one of `org.a11y.Status`'s flags; off when the session has no accessibility bus.
fn read_flag(session: &Connection, name: &str) -> bool {
    session
        .call_method(
            Some(A11Y_BUS),
            A11Y_BUS_PATH,
            Some(PROPERTIES),
            "Get",
            &(STATUS, name),
        )
        .ok()
        .and_then(|reply| reply.body().deserialize::<OwnedValue>().ok())
        .and_then(|value| bool::try_from(value).ok())
        .unwrap_or(false)
}

/// Follows the session's accessibility status for as long as the process runs. While the
/// session bus can be reached, the status is read again at each `PropertiesChanged` of
/// `org.a11y.Status` and each time `org.a11y.Bus` gets a new owner (`NameOwnerChanged`, when
/// the desktop's bus launcher starts again). When the session bus cannot be reached, or its
/// connection ends, the next try comes once its socket is made again. Nothing waits on a
/// timer.
fn follow_status(shared: &Shared, enabled: &Enabled) {
    let mut starts = crate::compositor::session::session_bus_starts();
    let never = dsa_transport::Stop::new();
    let mut warned = false;
    loop {
        if let Some(starts) = starts.as_mut() {
            starts.arm();
        }
        match follow_session(shared, enabled) {
            Ok(()) => warned = false,
            Err(why) => {
                if !warned {
                    shared.log(&format!("accessibility: {why}"));
                    warned = true;
                }
            }
        }
        // The session bus went away, or cannot be followed: nothing is known of the status.
        if enabled.get() {
            enabled.set(false);
            shared.end_watches();
        }
        match starts.as_mut() {
            Some(starts) => starts.wait(&never),
            None => {
                shared.log(
                    "accessibility: the session bus's socket cannot be watched, so its return \
                     is not followed",
                );
                return;
            }
        }
    }
}

/// Follows the status on the session bus until its connection ends. An error says the bus
/// cannot be reached, or its signals cannot be followed.
fn follow_session(shared: &Shared, enabled: &Enabled) -> Result<(), String> {
    let session = Connection::session().map_err(|why| {
        format!("cannot reach the session bus ({why}); screen readers cannot read the windows")
    })?;
    let status = zbus::MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(A11Y_BUS)
        .and_then(|rule| rule.path(A11Y_BUS_PATH))
        .and_then(|rule| rule.interface(PROPERTIES))
        .and_then(|rule| rule.member("PropertiesChanged"))
        .map_err(|e| e.to_string())?
        .build();
    let owner = zbus::MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender("org.freedesktop.DBus")
        .and_then(|rule| rule.interface("org.freedesktop.DBus"))
        .and_then(|rule| rule.member("NameOwnerChanged"))
        .and_then(|rule| rule.arg(0, A11Y_BUS))
        .map_err(|e| e.to_string())?
        .build();
    let follow =
        |why: zbus::Error| format!("cannot follow the session's accessibility status: {why}");
    let changes = MessageIterator::for_match_rule(status, &session, None).map_err(follow)?;
    let owners = MessageIterator::for_match_rule(owner, &session, None).map_err(follow)?;
    let apply = || {
        let on = read_flag(&session, "IsEnabled");
        let screen_reader = read_flag(&session, "ScreenReaderEnabled");
        shared.set_screen_reader(screen_reader);
        let now = on || screen_reader;
        if now != enabled.get() {
            shared.log(if now {
                "accessibility is on: the windows join the accessibility bus"
            } else {
                "accessibility is off: no window's tree is read from Android"
            });
        }
        if !now {
            shared.end_watches();
        }
        enabled.set(now);
    };
    // Read after subscribing, so a change in between is not missed.
    apply();
    thread::scope(|scope| {
        let following = thread::Builder::new()
            .name("dsa-compositor-a11y-owner".into())
            .spawn_scoped(scope, || {
                for _ in owners.flatten() {
                    apply();
                }
            });
        if let Err(why) = following {
            shared.log(&format!(
                "accessibility: a new owner of the session's accessibility bus is not followed: {why}"
            ));
        }
        for _ in changes.flatten() {
            apply();
        }
        // The other stream ends with the connection.
        let _ = session.clone().close();
    });
    Ok(())
}

/// Serves the accessibility bus while accessibility is on. A connection that ended is tried
/// again at once, since the bus may be back already; one that could not be made is tried
/// again at the session's next word on the status (a new owner of `org.a11y.Bus`, or a change
/// of its flags). Nothing waits on a timer.
fn serve_while_enabled(shared: &Arc<Shared>, enabled: &Enabled) {
    let mut warned = false;
    let mut seen = None;
    loop {
        let now = enabled.wait(seen);
        seen = Some(now);
        match connect_accessibility_bus() {
            Ok(bus) => {
                warned = false;
                if let Err(why) = serve_on(bus, Arc::clone(shared)) {
                    shared.log(&format!("accessibility: {why}"));
                }
                shared.log("accessibility: the accessibility bus went away");
                // Tried again at once.
                seen = None;
            }
            Err(why) => {
                if !warned {
                    shared.log(&format!("accessibility: {why}"));
                    warned = true;
                }
            }
        }
        shared.set_sink(None);
        shared.set_listeners(false);
        shared.end_watches();
    }
}

/// The accessibility bus the session's `org.a11y.Bus` names.
fn connect_accessibility_bus() -> Result<Connection, String> {
    let session =
        Connection::session().map_err(|e| format!("cannot reach the session bus: {e}"))?;
    let address: String = session
        .call_method(
            Some(A11Y_BUS),
            A11Y_BUS_PATH,
            Some(A11Y_BUS),
            "GetAddress",
            &(),
        )
        .map_err(|e| format!("the session has no accessibility bus: {e}"))?
        .body()
        .deserialize()
        .map_err(|e| format!("the accessibility bus's address could not be read: {e}"))?;
    zbus::blocking::connection::Builder::address(address.as_str())
        .and_then(|builder| builder.build())
        .map_err(|e| format!("cannot reach the accessibility bus at {address}: {e}"))
}

/// Serves the provider's objects on `connection` until it ends: embeds the application in
/// the registry's desktop, then answers every call. The registry may call back before it
/// answers the embedding, so the calls are answered from the start.
pub fn serve_on(connection: Connection, shared: Arc<Shared>) -> Result<(), String> {
    let name = connection
        .unique_name()
        .map(|name| name.to_string())
        .ok_or("the accessibility bus gave no name")?;
    let messages = MessageIterator::from(&connection);
    let bus = Arc::new(Bus {
        connection,
        name,
        desktop: Mutex::new(None),
        application_id: Mutex::new(0),
        listeners: Mutex::new(HashMap::new()),
    });
    {
        let bus = Arc::clone(&bus);
        let shared = Arc::clone(&shared);
        thread::Builder::new()
            .name("dsa-compositor-a11y-embed".into())
            .spawn(move || match bus.register() {
                Ok(listening) => {
                    shared.set_listeners(listening);
                    shared.set_sink(Some(Arc::new(BusSink(Arc::clone(&bus)))));
                    shared.log("accessibility: the windows are on the accessibility bus");
                }
                Err(why) => shared.log(&format!("accessibility: {why}")),
            })
            .map_err(|e| format!("cannot join the accessibility bus: {e}"))?;
    }
    for message in messages {
        let Ok(message) = message else {
            continue;
        };
        bus.handle(&shared, &message);
    }
    Ok(())
}

/// Why a call was not answered with its result.
enum Fault {
    UnknownObject,
    UnknownMethod,
    InvalidArgs(String),
    Failed(String),
}

type Answer = Result<(), Fault>;

/// The provider on the accessibility bus.
struct Bus {
    connection: Connection,
    /// The provider's unique name, which every object reference carries.
    name: String,
    /// The registry's desktop, the application's parent.
    desktop: Mutex<Option<Reference>>,
    application_id: Mutex<i32>,
    /// The events each client registered for, by its bus name.
    listeners: Mutex<HashMap<String, Vec<String>>>,
}

fn owned_path(path: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(path.to_string())
        .unwrap_or_else(|_| ObjectPath::from_static_str_unchecked(NULL_PATH).into())
}

/// One argument of a call.
fn args<T>(message: &Message) -> Result<T, Fault>
where
    T: serde::de::DeserializeOwned + zbus::zvariant::Type,
{
    message
        .body()
        .deserialize::<T>()
        .map_err(|e| Fault::InvalidArgs(e.to_string()))
}

impl Bus {
    fn reference(&self, object: Object) -> Reference {
        (self.name.clone(), owned_path(&object.path()))
    }

    fn null(&self) -> Reference {
        (self.name.clone(), owned_path(NULL_PATH))
    }

    fn maybe(&self, object: Option<Object>) -> Reference {
        object.map_or_else(|| self.null(), |object| self.reference(object))
    }

    /// Embeds the application in the registry's desktop. Whether a client already listens
    /// for events.
    fn register(&self) -> Result<bool, String> {
        let reply = self
            .connection
            .call_method(
                Some(REGISTRY),
                APPLICATION_PATH,
                Some(SOCKET),
                "Embed",
                &((
                    self.name.as_str(),
                    ObjectPath::from_static_str_unchecked(APPLICATION_PATH),
                ),),
            )
            .map_err(|e| format!("the registry did not take the windows: {e}"))?;
        let desktop: Reference = reply
            .body()
            .deserialize()
            .map_err(|e| format!("the registry answered oddly: {e}"))?;
        *self.desktop.lock().unwrap_or_else(|e| e.into_inner()) = Some(desktop);
        // Which clients listen, and from now on when that changes.
        let _ = self.connection.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "AddMatch",
            &(format!("type='signal',interface='{REGISTRY}'"),),
        );
        let registered: Vec<(String, String)> = self
            .connection
            .call_method(
                Some(REGISTRY),
                REGISTRY_PATH,
                Some(REGISTRY),
                "GetRegisteredEvents",
                &(),
            )
            .ok()
            .and_then(|reply| reply.body().deserialize().ok())
            .unwrap_or_default();
        let mut listeners = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
        for (bus, event) in registered {
            if bus != self.name {
                listeners.entry(bus).or_default().push(event);
            }
        }
        Ok(!listeners.is_empty())
    }

    fn handle(&self, shared: &Arc<Shared>, message: &Message) {
        let header = message.header();
        match header.message_type() {
            MessageType::MethodCall => {}
            MessageType::Signal => {
                self.registry_signal(shared, &header, message);
                return;
            }
            _ => return,
        }
        let path = header.path().map(|path| path.as_str().to_string());
        let member = header
            .member()
            .map(|member| member.as_str().to_string())
            .unwrap_or_default();
        let iface = header
            .interface()
            .map(|iface| iface.as_str().to_string())
            .unwrap_or_default();
        let answer = match path.as_deref().and_then(Object::from_path) {
            Some(object) => self.call(shared, &header, message, object, &iface, &member),
            None => Err(Fault::UnknownObject),
        };
        if let Err(fault) = answer {
            let (name, why) = match fault {
                Fault::UnknownObject => (
                    "org.freedesktop.DBus.Error.UnknownObject",
                    "no such object; it may have gone".to_string(),
                ),
                Fault::UnknownMethod => (
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    format!("{iface}.{member} is not offered here"),
                ),
                Fault::InvalidArgs(why) => ("org.freedesktop.DBus.Error.InvalidArgs", why),
                Fault::Failed(why) => ("org.freedesktop.DBus.Error.Failed", why),
            };
            let _ = self.connection.reply_error(&header, name, &(why,));
        }
    }

    fn registry_signal(&self, shared: &Shared, header: &Header<'_>, message: &Message) {
        if header.interface().map(|i| i.as_str()) != Some(REGISTRY) {
            return;
        }
        let member = header.member().map(|m| m.as_str().to_string());
        let Ok((bus, event)) = message.body().deserialize::<(String, String)>() else {
            return;
        };
        if bus == self.name {
            return;
        }
        let mut listeners = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
        match member.as_deref() {
            Some("EventListenerRegistered") => listeners.entry(bus).or_default().push(event),
            Some("EventListenerDeregistered") => {
                if let Some(events) = listeners.get_mut(&bus) {
                    if let Some(at) = events.iter().position(|known| *known == event) {
                        events.remove(at);
                    }
                    if events.is_empty() {
                        listeners.remove(&bus);
                    }
                }
            }
            _ => return,
        }
        shared.set_listeners(!listeners.is_empty());
    }

    fn ok<B>(&self, header: &Header<'_>, body: &B) -> Answer
    where
        B: Serialize + DynamicType,
    {
        let _ = self.connection.reply(header, body);
        Ok(())
    }

    fn call(
        &self,
        shared: &Arc<Shared>,
        header: &Header<'_>,
        message: &Message,
        object: Object,
        iface: &str,
        member: &str,
    ) -> Answer {
        // A read into a window asks the guest for its tree.
        let property = if iface == PROPERTIES && member == "Get" {
            args::<(String, String)>(message).ok().map(|(_, name)| name)
        } else {
            None
        };
        if let Some(task_id) = Access::wants_tree(object, member, property.as_deref()) {
            shared.asked(task_id);
        }
        match iface {
            PROPERTIES => return self.properties(shared, header, message, object, member),
            INTROSPECTABLE if member == "Introspect" => {
                let interfaces = shared.lock().interfaces(object);
                return self.ok(header, &(introspection(&interfaces),));
            }
            PEER if member == "Ping" => return self.ok(header, &()),
            _ => {}
        }
        if !shared.lock().exists(object) {
            return Err(Fault::UnknownObject);
        }
        let offered = shared.lock().interfaces(object);
        // A call that names no interface goes to the first that has the method.
        let order: Vec<&str> = if iface.is_empty() {
            offered
        } else if offered.contains(&iface) {
            vec![iface]
        } else {
            return Err(Fault::UnknownMethod);
        };
        for iface in order {
            let answer = match iface {
                interface::ACCESSIBLE => self.accessible(shared, header, message, object, member),
                interface::APPLICATION => self.application(shared, header, member),
                interface::COMPONENT => self.component(shared, header, message, object, member),
                interface::ACTION => self.action(shared, header, message, object, member),
                interface::TEXT => self.text(shared, header, message, object, member),
                interface::EDITABLE_TEXT => {
                    self.editable_text(shared, header, message, object, member)
                }
                interface::TABLE => self.table(shared, header, message, object, member),
                interface::TABLE_CELL => self.table_cell(shared, header, object, member),
                _ => Err(Fault::UnknownMethod),
            };
            match answer {
                Err(Fault::UnknownMethod) => continue,
                answer => return answer,
            }
        }
        Err(Fault::UnknownMethod)
    }

    fn accessible(
        &self,
        shared: &Shared,
        header: &Header<'_>,
        message: &Message,
        object: Object,
        member: &str,
    ) -> Answer {
        match member {
            "GetChildAtIndex" => {
                let index: i32 = args(message)?;
                let child = usize::try_from(index)
                    .ok()
                    .and_then(|at| shared.lock().children(object).get(at).copied());
                self.ok(header, &(self.maybe(child),))
            }
            "GetChildren" => {
                let children: Vec<Reference> = shared
                    .lock()
                    .children(object)
                    .into_iter()
                    .map(|child| self.reference(child))
                    .collect();
                self.ok(header, &(children,))
            }
            "GetIndexInParent" => {
                let index = shared.lock().index_in_parent(object);
                self.ok(header, &(index,))
            }
            "GetRelationSet" => {
                let relations: Vec<(u32, Vec<Reference>)> = Vec::new();
                self.ok(header, &(relations,))
            }
            "GetRole" => {
                let role = shared.lock().role(object);
                self.ok(header, &(role,))
            }
            "GetRoleName" | "GetLocalizedRoleName" => {
                let role = shared.lock().role(object);
                self.ok(header, &(role_name(role),))
            }
            "GetState" => {
                let states = shared.lock().states(object).words().to_vec();
                self.ok(header, &(states,))
            }
            "GetAttributes" => {
                let attributes: HashMap<String, String> =
                    shared.lock().attributes(object).into_iter().collect();
                self.ok(header, &(attributes,))
            }
            "GetApplication" => self.ok(header, &(self.reference(Object::Application),)),
            "GetInterfaces" => {
                let interfaces = shared.lock().interfaces(object);
                self.ok(header, &(interfaces,))
            }
            _ => Err(Fault::UnknownMethod),
        }
    }

    fn application(&self, shared: &Shared, header: &Header<'_>, member: &str) -> Answer {
        match member {
            "GetLocale" => self.ok(header, &(locale(shared),)),
            _ => Err(Fault::UnknownMethod),
        }
    }

    fn component(
        &self,
        shared: &Shared,
        header: &Header<'_>,
        message: &Message,
        object: Object,
        member: &str,
    ) -> Answer {
        match member {
            "Contains" => {
                let (x, y, coord_type): (i32, i32, u32) = args(message)?;
                let inside = shared.lock().contains(object, x, y, coord_type);
                self.ok(header, &(inside,))
            }
            "GetAccessibleAtPoint" => {
                let (x, y, coord_type): (i32, i32, u32) = args(message)?;
                let found = shared.lock().at_point(object, x, y, coord_type);
                self.ok(header, &(self.maybe(found),))
            }
            "GetExtents" => {
                let coord_type: u32 = args(message)?;
                let rect = shared
                    .lock()
                    .extents(object, coord_type)
                    .unwrap_or((0, 0, 0, 0));
                self.ok(header, &(rect,))
            }
            "GetPosition" => {
                let coord_type: u32 = args(message)?;
                let (x, y, _, _) = shared
                    .lock()
                    .extents(object, coord_type)
                    .unwrap_or((0, 0, 0, 0));
                self.ok(header, &(x, y))
            }
            "GetSize" => {
                let (_, _, width, height) = shared
                    .lock()
                    .extents(object, coord::WINDOW)
                    .unwrap_or((0, 0, 0, 0));
                self.ok(header, &(width, height))
            }
            "GetLayer" => {
                let layer = match object {
                    Object::Window(_) => layer::WINDOW,
                    _ => layer::WIDGET,
                };
                self.ok(header, &(layer,))
            }
            "GetMDIZOrder" => self.ok(header, &(0i16,)),
            "GetAlpha" => self.ok(header, &(1.0f64,)),
            "GrabFocus" => {
                let action = shared.lock().focus_action(object);
                let done = action
                    .is_some_and(|action| shared.request(object, action, String::new()).is_ok());
                self.ok(header, &(done,))
            }
            "SetExtents" | "SetPosition" | "SetSize" | "ScrollTo" | "ScrollToPoint" => {
                self.ok(header, &(false,))
            }
            _ => Err(Fault::UnknownMethod),
        }
    }

    fn action(
        &self,
        shared: &Shared,
        header: &Header<'_>,
        message: &Message,
        object: Object,
        member: &str,
    ) -> Answer {
        let actions = shared.lock().actions(object);
        let nth = |message: &Message| -> Result<Option<super::objects::Action>, Fault> {
            let index: i32 = args(message)?;
            Ok(usize::try_from(index)
                .ok()
                .and_then(|at| actions.get(at).copied()))
        };
        match member {
            "GetName" => {
                let name = nth(message)?.map_or("", |action| action.name);
                self.ok(header, &(name,))
            }
            "GetLocalizedName" | "GetDescription" => {
                let name = nth(message)?.map_or("", |action| action.localized);
                self.ok(header, &(name,))
            }
            "GetKeyBinding" => self.ok(header, &("",)),
            "GetActions" => {
                let all: Vec<(&str, &str, &str)> = actions
                    .iter()
                    .map(|action| (action.localized, action.localized, ""))
                    .collect();
                self.ok(header, &(all,))
            }
            "DoAction" => {
                let index: i32 = args(message)?;
                match shared.perform(object, index) {
                    Ok(()) => self.ok(header, &(true,)),
                    Err(why) => {
                        shared.log(&format!("accessibility: an action was not done: {why}"));
                        self.ok(header, &(false,))
                    }
                }
            }
            _ => Err(Fault::UnknownMethod),
        }
    }

    fn text(
        &self,
        shared: &Shared,
        header: &Header<'_>,
        message: &Message,
        object: Object,
        member: &str,
    ) -> Answer {
        let content = shared.lock().text(object).unwrap_or_default();
        let rect = shared
            .lock()
            .extents(object, coord::WINDOW)
            .unwrap_or((0, 0, 0, 0));
        match member {
            "GetText" => {
                let (start, end): (i32, i32) = args(message)?;
                self.ok(header, &(text::slice(&content, start, end),))
            }
            "GetCharacterAtOffset" => {
                let offset: i32 = args(message)?;
                self.ok(header, &(text::character_at(&content, offset),))
            }
            "GetStringAtOffset" => {
                let (offset, granularity): (i32, u32) = args(message)?;
                let unit = Unit::from_granularity(granularity);
                self.ok(header, &text::unit_at(&content, offset, unit))
            }
            "GetTextAtOffset" | "GetTextBeforeOffset" | "GetTextAfterOffset" => {
                let (offset, boundary): (i32, u32) = args(message)?;
                let unit = Unit::from_boundary(boundary);
                let piece = match member {
                    "GetTextBeforeOffset" => text::unit_before(&content, offset, unit),
                    "GetTextAfterOffset" => text::unit_after(&content, offset, unit),
                    _ => text::unit_at(&content, offset, unit),
                };
                self.ok(header, &piece)
            }
            // Android has one selection, and a cursor is a selection of nothing.
            "GetNSelections" => {
                let some = shared
                    .lock()
                    .selection(object)
                    .is_some_and(|(start, end)| start != end);
                self.ok(header, &(i32::from(some),))
            }
            "GetSelection" => {
                let _: i32 = args(message)?;
                let (start, end) = shared.lock().selection(object).unwrap_or((0, 0));
                self.ok(header, &(start.min(end), start.max(end)))
            }
            "SetSelection" | "AddSelection" => {
                let (start, end) = if member == "AddSelection" {
                    args::<(i32, i32)>(message)?
                } else {
                    let (_, start, end): (i32, i32, i32) = args(message)?;
                    (start, end)
                };
                let done = shared.lock().select_text(object, start, end).is_ok();
                self.ok(header, &(done,))
            }
            "SetCaretOffset" => {
                let offset: i32 = args(message)?;
                let done = shared.lock().select_text(object, offset, offset).is_ok();
                self.ok(header, &(done,))
            }
            "RemoveSelection" => {
                let _: i32 = args(message)?;
                let (_, end) = shared.lock().selection(object).unwrap_or((0, 0));
                let done = shared.lock().select_text(object, end, end).is_ok();
                self.ok(header, &(done,))
            }
            "GetCharacterExtents" | "GetRangeExtents" => self.ok(header, &rect),
            "GetOffsetAtPoint" => self.ok(header, &(-1i32,)),
            "GetAttributeRun" | "GetAttributes" => {
                let attributes: HashMap<String, String> = HashMap::new();
                self.ok(header, &(attributes, 0i32, text::length(&content)))
            }
            "GetDefaultAttributes" | "GetDefaultAttributeSet" => {
                let attributes: HashMap<String, String> = HashMap::new();
                self.ok(header, &(attributes,))
            }
            _ => Err(Fault::UnknownMethod),
        }
    }

    /// A list or a grid, as AT-SPI's Table: its size and its items on the screen.
    fn table(
        &self,
        shared: &Shared,
        header: &Header<'_>,
        message: &Message,
        object: Object,
        member: &str,
    ) -> Answer {
        let (rows, columns) = shared.lock().table(object).unwrap_or((0, 1));
        match member {
            "GetAccessibleAt" => {
                let (row, column): (i32, i32) = args(message)?;
                let cell = shared.lock().table_cell_at(object, row, column);
                self.ok(header, &(self.maybe(cell),))
            }
            "GetIndexAt" => {
                let (row, column): (i32, i32) = args(message)?;
                self.ok(header, &(row * columns + column,))
            }
            "GetRowAtIndex" => {
                let index: i32 = args(message)?;
                self.ok(header, &(index / columns.max(1),))
            }
            "GetColumnAtIndex" => {
                let index: i32 = args(message)?;
                self.ok(header, &(index % columns.max(1),))
            }
            "GetRowExtentAt" | "GetColumnExtentAt" => {
                let (row, column): (i32, i32) = args(message)?;
                let span = {
                    let access = shared.lock();
                    access
                        .table_cell_at(object, row, column)
                        .and_then(|cell| access.table_cell(cell))
                }
                .map_or(1, |(_, _, row_span, column_span, _)| {
                    if member == "GetRowExtentAt" {
                        row_span
                    } else {
                        column_span
                    }
                });
                self.ok(header, &(span,))
            }
            "GetRowDescription" | "GetColumnDescription" => self.ok(header, &("",)),
            "GetRowHeader" | "GetColumnHeader" => self.ok(header, &(self.null(),)),
            "GetSelectedRows" | "GetSelectedColumns" => {
                let none: Vec<i32> = Vec::new();
                self.ok(header, &(none,))
            }
            "IsRowSelected" | "IsColumnSelected" | "IsSelected" => self.ok(header, &(false,)),
            "AddRowSelection"
            | "AddColumnSelection"
            | "RemoveRowSelection"
            | "RemoveColumnSelection" => self.ok(header, &(false,)),
            "GetRowColumnExtentsAtIndex" => {
                let index: i32 = args(message)?;
                let (row, column) = (index / columns.max(1), index % columns.max(1));
                self.ok(header, &(row < rows, row, column, 1i32, 1i32, false))
            }
            _ => Err(Fault::UnknownMethod),
        }
    }

    /// An item of a list or a grid, as AT-SPI's TableCell: where it is.
    fn table_cell(
        &self,
        shared: &Shared,
        header: &Header<'_>,
        object: Object,
        member: &str,
    ) -> Answer {
        let (row, column, row_span, column_span, _) = shared
            .lock()
            .table_cell(object)
            .unwrap_or((0, 0, 1, 1, None));
        match member {
            "GetRowColumnSpan" => self.ok(header, &(row, column, row_span, column_span)),
            "GetRowHeaderCells" | "GetColumnHeaderCells" => {
                let none: Vec<Reference> = Vec::new();
                self.ok(header, &(none,))
            }
            _ => Err(Fault::UnknownMethod),
        }
    }

    fn editable_text(
        &self,
        shared: &Shared,
        header: &Header<'_>,
        message: &Message,
        object: Object,
        member: &str,
    ) -> Answer {
        let set = |new: String| shared.request(object, NodeAction::SetText, new).is_ok();
        // A password's text is not known, only its length, so it can only be replaced whole.
        let current = || {
            let access = shared.lock();
            let password = access.role(object) == role::PASSWORD_TEXT;
            (!password).then(|| access.text(object).unwrap_or_default())
        };
        match member {
            "SetTextContents" => {
                let new: String = args(message)?;
                self.ok(header, &(set(new),))
            }
            "InsertText" => {
                let (position, inserted, length): (i32, String, i32) = args(message)?;
                let inserted = text::slice(&inserted, 0, length);
                let done =
                    current().is_some_and(|now| set(text::insert(&now, position, &inserted)));
                self.ok(header, &(done,))
            }
            "DeleteText" => {
                let (start, end): (i32, i32) = args(message)?;
                let done = current().is_some_and(|now| set(text::delete(&now, start, end)));
                self.ok(header, &(done,))
            }
            "CopyText" => self.ok(header, &()),
            "CutText" | "PasteText" => self.ok(header, &(false,)),
            _ => Err(Fault::UnknownMethod),
        }
    }

    fn properties(
        &self,
        shared: &Shared,
        header: &Header<'_>,
        message: &Message,
        object: Object,
        member: &str,
    ) -> Answer {
        match member {
            "Get" => {
                let (iface, name): (String, String) = args(message)?;
                match self.property(shared, object, &iface, &name) {
                    Some(value) => self.ok(header, &(value,)),
                    None => Err(Fault::InvalidArgs(format!("no property {iface}.{name}"))),
                }
            }
            "GetAll" => {
                let iface: String = args(message)?;
                let names: &[&str] = match iface.as_str() {
                    interface::ACCESSIBLE => &[
                        "Name",
                        "Description",
                        "Parent",
                        "ChildCount",
                        "Locale",
                        "AccessibleId",
                        "HelpText",
                    ],
                    interface::APPLICATION => &["ToolkitName", "Version", "AtspiVersion", "Id"],
                    interface::ACTION => &["NActions"],
                    interface::VALUE => &[
                        "MinimumValue",
                        "MaximumValue",
                        "MinimumIncrement",
                        "CurrentValue",
                        "Text",
                    ],
                    interface::TEXT => &["CharacterCount", "CaretOffset"],
                    interface::TABLE => &[
                        "NRows",
                        "NColumns",
                        "NSelectedRows",
                        "NSelectedColumns",
                        "Caption",
                        "Summary",
                    ],
                    interface::TABLE_CELL => &["ColumnSpan", "RowSpan", "Position", "Table"],
                    _ => &[],
                };
                let all: HashMap<&str, Value<'static>> = names
                    .iter()
                    .filter_map(|name| Some((*name, self.property(shared, object, &iface, name)?)))
                    .collect();
                self.ok(header, &(all,))
            }
            "Set" => {
                let (iface, name, value): (String, String, OwnedValue) = args(message)?;
                match (iface.as_str(), name.as_str()) {
                    (interface::APPLICATION, "Id") => {
                        if let Ok(id) = i32::try_from(value) {
                            *self
                                .application_id
                                .lock()
                                .unwrap_or_else(|e| e.into_inner()) = id;
                        }
                        self.ok(header, &())
                    }
                    (interface::VALUE, "CurrentValue") => {
                        let value =
                            f64::try_from(value).map_err(|e| Fault::InvalidArgs(e.to_string()))?;
                        shared
                            .lock()
                            .set_value(object, value)
                            .map_err(Fault::Failed)?;
                        self.ok(header, &())
                    }
                    _ => Err(Fault::InvalidArgs(format!("{iface}.{name} cannot be set"))),
                }
            }
            _ => Err(Fault::UnknownMethod),
        }
    }

    /// The value of one property of the object.
    fn property(
        &self,
        shared: &Shared,
        object: Object,
        iface: &str,
        name: &str,
    ) -> Option<Value<'static>> {
        let access = shared.lock();
        let value = match (iface, name) {
            (interface::ACCESSIBLE, "Name") => Value::from(access.name(object)),
            (interface::ACCESSIBLE, "Description") => Value::from(access.description(object)),
            (interface::ACCESSIBLE, "HelpText") => Value::from(access.help_text(object)),
            (interface::ACCESSIBLE, "AccessibleId") => Value::from(access.accessible_id(object)),
            (interface::ACCESSIBLE, "Locale") => Value::from(locale_of(&access)),
            (interface::ACCESSIBLE, "ChildCount") => {
                Value::from(access.children(object).len() as i32)
            }
            (interface::ACCESSIBLE, "Parent") => {
                let parent = match access.parent(object) {
                    Some(parent) => self.reference(parent),
                    None if object == Object::Application => self
                        .desktop
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                        .unwrap_or_else(|| self.null()),
                    None => self.null(),
                };
                Value::from(parent)
            }
            (interface::APPLICATION, "ToolkitName") => Value::from("DSA".to_string()),
            (interface::APPLICATION, "Version") => Value::from(crate::VERSION.to_string()),
            (interface::APPLICATION, "AtspiVersion") => Value::from("2.1".to_string()),
            (interface::APPLICATION, "Id") => Value::from(
                *self
                    .application_id
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()),
            ),
            (interface::ACTION, "NActions") => Value::from(access.actions(object).len() as i32),
            (interface::VALUE, "MinimumValue") => Value::from(f64::from(access.range(object)?.min)),
            (interface::VALUE, "MaximumValue") => Value::from(f64::from(access.range(object)?.max)),
            (interface::VALUE, "CurrentValue") => {
                Value::from(f64::from(access.range(object)?.current))
            }
            (interface::VALUE, "MinimumIncrement") => Value::from(0.0f64),
            (interface::VALUE, "Text") => Value::from(access.description(object)),
            (interface::TEXT, "CharacterCount") => {
                Value::from(text::length(&access.text(object).unwrap_or_default()))
            }
            (interface::TEXT, "CaretOffset") => match access.selection(object) {
                // The caret is where the selection ends.
                Some((_, end)) => Value::from(end),
                // Without a selection from Android, a focused field has it at its end.
                None => {
                    let focused = access.states(object).contains(state::FOCUSED);
                    let length = text::length(&access.text(object).unwrap_or_default());
                    Value::from(if focused { length } else { 0 })
                }
            },
            (interface::TABLE, "NRows") => Value::from(access.table(object)?.0),
            (interface::TABLE, "NColumns") => Value::from(access.table(object)?.1),
            (interface::TABLE, "NSelectedRows") | (interface::TABLE, "NSelectedColumns") => {
                Value::from(0i32)
            }
            (interface::TABLE, "Caption") | (interface::TABLE, "Summary") => {
                Value::from(self.null())
            }
            (interface::TABLE_CELL, "RowSpan") => Value::from(access.table_cell(object)?.2),
            (interface::TABLE_CELL, "ColumnSpan") => Value::from(access.table_cell(object)?.3),
            (interface::TABLE_CELL, "Position") => {
                let (row, column, ..) = access.table_cell(object)?;
                Value::from((row, column))
            }
            (interface::TABLE_CELL, "Table") => {
                let table = access.table_cell(object)?.4;
                Value::from(self.maybe(table))
            }
            _ => return None,
        };
        Some(value)
    }

    /// Sends one event as AT-SPI's signal.
    fn signal(&self, event: &Event) {
        let empty = || -> HashMap<&str, Value<'static>> { HashMap::new() };
        let (object, iface, member, minor, one, two, data): (
            Object,
            &str,
            &str,
            String,
            i32,
            i32,
            Value<'static>,
        ) = match event {
            // AT-SPI's politeness: 1 polite, 2 assertive.
            Event::Announcement {
                object,
                text,
                assertive,
            } => (
                *object,
                EVENT_OBJECT,
                "Announcement",
                String::new(),
                if *assertive { 2 } else { 1 },
                0,
                Value::from(text.clone()),
            ),
            Event::ChildAdded {
                parent,
                index,
                child,
            } => (
                *parent,
                EVENT_OBJECT,
                "ChildrenChanged",
                "add".into(),
                *index,
                0,
                Value::from(self.reference(*child)),
            ),
            Event::ChildRemoved {
                parent,
                index,
                child,
            } => (
                *parent,
                EVENT_OBJECT,
                "ChildrenChanged",
                "remove".into(),
                *index,
                0,
                Value::from(self.reference(*child)),
            ),
            Event::State { object, state, on } => (
                *object,
                EVENT_OBJECT,
                "StateChanged",
                (*state).into(),
                i32::from(*on),
                0,
                Value::from(0i32),
            ),
            Event::Name { object, name } => (
                *object,
                EVENT_OBJECT,
                "PropertyChange",
                "accessible-name".into(),
                0,
                0,
                Value::from(name.clone()),
            ),
            Event::Description {
                object,
                description,
            } => (
                *object,
                EVENT_OBJECT,
                "PropertyChange",
                "accessible-description".into(),
                0,
                0,
                Value::from(description.clone()),
            ),
            Event::Value { object, value } => (
                *object,
                EVENT_OBJECT,
                "PropertyChange",
                "accessible-value".into(),
                0,
                0,
                Value::from(*value),
            ),
            Event::Bounds { object, rect } => (
                *object,
                EVENT_OBJECT,
                "BoundsChanged",
                String::new(),
                0,
                0,
                Value::from(*rect),
            ),
            Event::TextRemoved {
                object,
                start,
                text,
            } => (
                *object,
                EVENT_OBJECT,
                "TextChanged",
                "delete".into(),
                *start,
                text::length(text),
                Value::from(text.clone()),
            ),
            Event::TextInserted {
                object,
                start,
                text,
            } => (
                *object,
                EVENT_OBJECT,
                "TextChanged",
                "insert".into(),
                *start,
                text::length(text),
                Value::from(text.clone()),
            ),
            Event::Window {
                task_id,
                kind,
                title,
            } => (
                Object::Window(*task_id),
                EVENT_WINDOW,
                match kind {
                    WindowEvent::Create => "Create",
                    WindowEvent::Destroy => "Destroy",
                    WindowEvent::Activate => "Activate",
                    WindowEvent::Deactivate => "Deactivate",
                },
                String::new(),
                0,
                0,
                Value::from(title.clone()),
            ),
        };
        let path = object.path();
        let _ = self.connection.emit_signal(
            None::<&str>,
            path.as_str(),
            iface,
            member,
            &(minor, one, two, data, empty()),
        );
    }
}

/// Sends the provider's events on the accessibility bus.
struct BusSink(Arc<Bus>);

impl EventSink for BusSink {
    fn emit(&self, events: &[Event]) {
        for event in events {
            self.0.signal(event);
        }
    }
}

fn locale_of(access: &Access) -> String {
    crate::interface_language::posix_locale(access.language()).to_string()
}

fn locale(shared: &Shared) -> String {
    locale_of(&shared.lock())
}

/// What `Introspect` says of an object: the interfaces it implements.
fn introspection(interfaces: &[&str]) -> String {
    let mut xml = String::from(
        "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \
         \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n<node>\n",
    );
    for iface in interfaces
        .iter()
        .chain([PROPERTIES, INTROSPECTABLE, PEER].iter())
    {
        xml.push_str(&format!("  <interface name=\"{iface}\"/>\n"));
    }
    xml.push_str("</node>\n");
    xml
}

#[cfg(test)]
mod tests {
    use super::Enabled;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn nfr3_the_bus_thread_waits_for_the_sessions_next_word_and_no_timer() {
        let enabled = Arc::new(Enabled::default());
        enabled.set(true);
        // On: the first wait returns at once.
        let seen = enabled.wait(None);
        // A wait for the next word sleeps until it comes, however long that is.
        let waiting = {
            let enabled = Arc::clone(&enabled);
            std::thread::spawn(move || enabled.wait(Some(seen)))
        };
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished(), "the bus thread woke with no word");
        // Off and on again (the launcher came back): it wakes once it is on.
        enabled.set(false);
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !waiting.is_finished(),
            "the bus thread woke while it was off"
        );
        enabled.set(true);
        assert_eq!(waiting.join().unwrap(), seen + 2);
    }
}
