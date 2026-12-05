//! The user's session's side of Bluetooth: the guest's Bluetooth messages, as the service
//! hands them over the local API, done with the host's Bluetooth.
//!
//! [`BluetoothBridge`] holds the rules, apart from any transport, so they are tested with a
//! fake [`HostBluetooth`]; [`serve`] is its loop over the local API.
//!
//! - The host's Bluetooth is made when the guest starts to use it (`BluetoothUse`) and dropped
//!   when it stops, which stops every scan, connection and watch. While only the agent uses it
//!   (an app that uses Bluetooth is open, the stack does not run yet), the host watches its
//!   adapter and tells the guest of each change, and nothing else runs.
//! - When the stack stops, its scans, connections and RFCOMM connections end with it.
//! - The calls into the host's Bluetooth block, so each runs on a thread of its own. Those
//!   for one connection run one after another on that connection's thread, so the device sees
//!   the guest's GATT writes in the order the guest made them.
//! - Whatever the host reports after the guest stopped using what it reports on is dropped.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use dsa_protocol::control::{self, envelope::Body};
use dsa_transport::{Connector, Stop};

use super::{
    address_text, assign_channels, cut, gatt_table, AdapterState, Address, AddressType, EventSink,
    Failure, GattLink, GattTable, GattTarget, HandleTarget, HostBluetooth, HostEvent, LinkEvent,
    LinkSink, Outcome, Radio, RfcommService, RfcommStream, StreamEvent, StreamSink, Subscription,
    Transport, MAX_ADVERTISING_DATA, MAX_DETAIL, MAX_LINKS, MAX_NAME, MAX_RFCOMM_PIECE,
    MAX_STREAMS, MAX_VALUE,
};
use crate::follower::{Reconnect, ServiceStarts};
use crate::host_api::{HostApiClient, UNTIL_CLOSED};
use crate::queue::Bell;

/// Makes the host's Bluetooth when the guest starts to use it. An error is the state the guest
/// is told instead: no adapter, or Bluetooth denied to DSA.
pub type Make = Arc<dyn Fn() -> Result<Arc<dyn HostBluetooth>, AdapterState> + Send + Sync>;

/// Where the server writes what it has to say: one line each.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// The most calls into the host's Bluetooth running at once, other than those of the
/// connections. A guest that asks for more has the extra ones fail.
pub const MAX_CALLS: usize = 32;

/// The ATT error for a read or write the attribute does not allow.
const ATT_READ_NOT_PERMITTED: u32 = 0x02;
const ATT_WRITE_NOT_PERMITTED: u32 = 0x03;
/// The ATT error for a value of the wrong length.
const ATT_INVALID_LENGTH: u32 = 0x0d;
/// The ATT error for a client configuration the characteristic does not allow.
const ATT_CCCD_IMPROPERLY_CONFIGURED: u32 = 0xfd;

/// What comes back from the threads that call the host's Bluetooth, and what it reports.
enum Inner {
    Host(u64, HostEvent),
    Adapter(u64, AdapterState, Vec<Body>),
    Connected(u64, u32, PendingLink, Box<Result<LinkKind, Failure>>),
    Out(u64, Box<Body>),
    Subscribed(
        u64,
        u32,
        (usize, usize),
        Subscription,
        u32,
        Result<(), Failure>,
    ),
    Link(u64, u32, LinkEvent),
    Stream(u64, u32, StreamEvent),
    Opened(u64, u32, u32, u32, Result<Box<dyn RfcommStream>, Failure>),
}

/// What a connect asked for, until it is answered.
struct PendingLink {
    request_id: u32,
    address: Address,
}

/// What a connection is on the host.
enum LinkKind {
    Le {
        gatt: Arc<dyn GattLink>,
        table: GattTable,
        name: String,
    },
    Classic {
        services: Vec<RfcommService>,
        name: String,
    },
}

/// A job for a connection's thread.
type Job = Box<dyn FnOnce() + Send>;

/// A GATT request's way to the host: the connection's GATT link, what the handle is on it, and
/// the connection's queue of calls.
struct GattRoute {
    gatt: Arc<dyn GattLink>,
    target: HandleTarget,
    jobs: Sender<Job>,
}

struct Link {
    address: Address,
    kind: LinkKind,
    /// The value handle of each characteristic, by its place in the host's lists.
    value_handles: HashMap<(usize, usize), u32>,
    /// What each characteristic's client configuration turns on.
    subscriptions: HashMap<(usize, usize), Subscription>,
    jobs: Sender<Job>,
}

struct Stream {
    link: u32,
    /// The stream's writer thread takes these, in order; dropping it closes the stream.
    writes: Sender<Vec<u8>>,
}

/// The rules between the guest's Bluetooth messages and the host's Bluetooth.
pub struct BluetoothBridge {
    make: Make,
    host: Option<Arc<dyn HostBluetooth>>,
    /// Goes up each time what runs for the guest is let go, so what comes back for it after
    /// is dropped.
    generation: u64,
    using: control::BluetoothUse,
    radio: Radio,
    tx: crate::queue::Sender<Inner>,
    rx: crate::queue::Receiver<Inner>,
    links: BTreeMap<u32, Link>,
    connecting: usize,
    streams: BTreeMap<u32, Stream>,
    opening: usize,
    next_id: u32,
    scan_le: bool,
    scan_classic: bool,
    calls: Arc<AtomicUsize>,
    log: Log,
}

impl BluetoothBridge {
    pub fn new(make: Make, log: Log) -> BluetoothBridge {
        let (tx, rx) = crate::queue::channel();
        BluetoothBridge {
            make,
            host: None,
            generation: 0,
            using: control::BluetoothUse::default(),
            radio: Radio::Absent,
            tx,
            rx,
            links: BTreeMap::new(),
            connecting: 0,
            streams: BTreeMap::new(),
            opening: 0,
            next_id: 0,
            scan_le: false,
            scan_classic: false,
            calls: Arc::new(AtomicUsize::new(0)),
            log,
        }
    }

    /// Whether the host's Bluetooth is made now.
    pub fn running(&self) -> bool {
        self.host.is_some()
    }

    /// How many connections and RFCOMM connections are open.
    pub fn open(&self) -> (usize, usize) {
        (self.links.len(), self.streams.len())
    }

    fn id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    /// Runs `call` on a thread of its own; false when too many run already.
    fn call(&self, name: &str, call: impl FnOnce() + Send + 'static) -> bool {
        if self.calls.fetch_add(1, Ordering::SeqCst) >= MAX_CALLS {
            self.calls.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        let calls = Arc::clone(&self.calls);
        let spawned = thread::Builder::new().name(name.into()).spawn(move || {
            // A platform call that panics fails its request, not the program.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call));
            calls.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            self.calls.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        true
    }

    fn events(&self) -> EventSink {
        let (tx, generation) = (self.tx.clone(), self.generation);
        let tx = std::sync::Mutex::new(tx);
        Arc::new(move |event| {
            let tx = tx.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let _ = tx.send(Inner::Host(generation, event));
        })
    }

    /// Reads the adapter on a thread, and sends `then` after it.
    fn read_adapter(&self, then: Vec<Body>) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let (tx, generation) = (self.tx.clone(), self.generation);
        let read = move || {
            let state = host.adapter();
            let _ = tx.send(Inner::Adapter(generation, state, then));
        };
        if !self.call("dsa-bluetooth-adapter", read) {
            (self.log)("bluetooth: the adapter could not be read; too many calls are running");
        }
    }

    /// Lets go of everything the stack had: its scans, connections and RFCOMM connections.
    /// Returns what the guest is told of it.
    fn let_go_of_stack(&mut self, tell: bool) -> Vec<Body> {
        let mut told = Vec::new();
        if let Some(host) = &self.host {
            let host = Arc::clone(host);
            let (le, classic) = (self.scan_le, self.scan_classic);
            if le || classic {
                self.call("dsa-bluetooth-scan", move || {
                    if le {
                        host.stop_le_scan();
                    }
                    if classic {
                        host.stop_classic_scan();
                    }
                });
            }
        }
        self.scan_le = false;
        self.scan_classic = false;
        for stream in std::mem::take(&mut self.streams).into_keys() {
            if tell {
                told.push(Body::BluetoothRfcommClose(control::BluetoothRfcommClose {
                    stream,
                }));
            }
        }
        for link in std::mem::take(&mut self.links).into_keys() {
            if tell {
                told.push(Body::BluetoothLinkLost(control::BluetoothLinkLost {
                    link,
                    detail: "the host's Bluetooth went off".into(),
                }));
            }
        }
        self.connecting = 0;
        self.opening = 0;
        self.generation += 1;
        told
    }

    /// Takes one of the guest's Bluetooth messages. Returns what the guest is told at once.
    pub fn from_guest(&mut self, body: Body) -> Vec<Body> {
        match body {
            Body::BluetoothUse(using) => self.set_use(using),
            Body::BluetoothScan(scan) => self.scan(scan.le, scan.classic),
            Body::BluetoothConnect(connect) => self.connect(connect),
            // The stack let the connection go; its RFCOMM connections end with it.
            Body::BluetoothDisconnect(disconnect) => self.drop_link(disconnect.link),
            Body::BluetoothGattRead(read) => self.gatt_read(read),
            Body::BluetoothGattWrite(write) => self.gatt_write(write),
            Body::BluetoothRfcommOpen(open) => self.rfcomm_open(open),
            Body::BluetoothRfcommData(data) => {
                if let Some(stream) = self.streams.get(&data.stream) {
                    if stream.writes.send(data.data).is_err() {
                        self.streams.remove(&data.stream);
                        return vec![Body::BluetoothRfcommClose(control::BluetoothRfcommClose {
                            stream: data.stream,
                        })];
                    }
                }
                Vec::new()
            }
            Body::BluetoothRfcommClose(close) => {
                self.streams.remove(&close.stream);
                Vec::new()
            }
            Body::BluetoothPair(pair) => self.pair(pair),
            Body::BluetoothNameRequest(request) => self.name(request),
            _ => Vec::new(),
        }
    }

    fn set_use(&mut self, using: control::BluetoothUse) -> Vec<Body> {
        let was = self.using.radio || self.using.hal;
        let now = using.radio || using.hal;
        let stack_stopped = self.using.hal && !using.hal;
        let stack_started = !self.using.hal && using.hal;
        self.using = using;
        if stack_stopped {
            self.let_go_of_stack(false);
        }
        if !now {
            if self.host.take().is_some() {
                self.generation += 1;
                (self.log)("bluetooth: Android uses no Bluetooth; the host's is let go");
            }
            return Vec::new();
        }
        if self.host.is_none() {
            match (self.make)() {
                Ok(host) => {
                    if let Err(why) = host.watch(self.events()) {
                        (self.log)(&format!(
                            "bluetooth: the adapter's changes cannot be followed: {why}"
                        ));
                    }
                    self.host = Some(host);
                    (self.log)("bluetooth: Android uses Bluetooth; the host's runs");
                }
                Err(state) => {
                    self.radio = state.radio;
                    (self.log)(&format!(
                        "bluetooth: the host's Bluetooth is {}: {}",
                        state.radio.describe(),
                        state.detail
                    ));
                    return vec![Body::HostBluetoothAdapter(state.to_control())];
                }
            }
        }
        if !was || stack_started {
            self.read_adapter(Vec::new());
        }
        Vec::new()
    }

    /// Why a request of the stack's cannot be done now, if it cannot.
    fn refused(&self) -> Option<(Outcome, &'static str)> {
        if self.host.is_none() || !self.using.hal {
            return Some((Outcome::Failed, "Android's Bluetooth stack is not running"));
        }
        if self.radio != Radio::On {
            return Some((Outcome::RadioOff, "the host's Bluetooth is not on"));
        }
        None
    }

    fn scan(&mut self, le: bool, classic: bool) -> Vec<Body> {
        let (le, classic) = if self.refused().is_some() {
            (false, false)
        } else {
            (le, classic)
        };
        let Some(host) = self.host.clone() else {
            return Vec::new();
        };
        let (start_le, stop_le) = (le && !self.scan_le, !le && self.scan_le);
        let (start_classic, stop_classic) =
            (classic && !self.scan_classic, !classic && self.scan_classic);
        if !(start_le || stop_le || start_classic || stop_classic) {
            return Vec::new();
        }
        self.scan_le = le;
        self.scan_classic = classic;
        let events = self.events();
        let log = Arc::clone(&self.log);
        let started = self.call("dsa-bluetooth-scan", move || {
            if stop_le {
                host.stop_le_scan();
            }
            if stop_classic {
                host.stop_classic_scan();
            }
            if start_le {
                if let Err(why) = host.start_le_scan(Arc::clone(&events)) {
                    log(&format!(
                        "bluetooth: the low energy scan did not start: {why}"
                    ));
                }
            }
            if start_classic {
                if let Err(why) = host.start_classic_scan(events) {
                    log(&format!(
                        "bluetooth: the device discovery did not start: {why}"
                    ));
                }
            }
        });
        if !started {
            (self.log)("bluetooth: the scan did not change; too many calls are running");
        }
        Vec::new()
    }

    fn connect(&mut self, connect: control::BluetoothConnect) -> Vec<Body> {
        let request_id = connect.request_id;
        let fail = |outcome: Outcome, why: &str| {
            vec![Body::BluetoothConnected(control::BluetoothConnected {
                request_id,
                outcome: outcome.to_control() as i32,
                detail: why.into(),
                ..Default::default()
            })]
        };
        if let Some((outcome, why)) = self.refused() {
            return fail(outcome, why);
        }
        let Some(transport) = Transport::from_control(connect.transport) else {
            return fail(Outcome::Failed, "the connection names no transport");
        };
        if self.links.len() + self.connecting >= MAX_LINKS {
            return fail(Outcome::Failed, "too many Bluetooth connections are open");
        }
        let Some(host) = self.host.clone() else {
            return fail(Outcome::Failed, "Android's Bluetooth stack is not running");
        };
        let address = connect.address & 0xffff_ffff_ffff;
        let address_type = AddressType::from_control(connect.address_type);
        let link = self.id();
        let (tx, generation) = (self.tx.clone(), self.generation);
        let sink: LinkSink = {
            let tx = std::sync::Mutex::new(tx.clone());
            Arc::new(move |event| {
                let tx = tx.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let _ = tx.send(Inner::Link(generation, link, event));
            })
        };
        let pending = PendingLink {
            request_id,
            address,
        };
        let call = move || {
            let result = match transport {
                Transport::Le => host.connect_le(address, address_type, sink).map(|gatt| {
                    let gatt: Arc<dyn GattLink> = Arc::from(gatt);
                    let table = gatt_table(&gatt.services());
                    LinkKind::Le {
                        gatt,
                        table,
                        name: String::new(),
                    }
                }),
                Transport::Classic => {
                    host.classic_device(address)
                        .map(|device| LinkKind::Classic {
                            services: assign_channels(&device.services),
                            name: device.name,
                        })
                }
            };
            let _ = tx.send(Inner::Connected(
                generation,
                link,
                pending,
                Box::new(result),
            ));
        };
        if !self.call("dsa-bluetooth-connect", call) {
            return fail(Outcome::Failed, "too many Bluetooth calls are running");
        }
        self.connecting += 1;
        Vec::new()
    }

    fn drop_link(&mut self, link: u32) -> Vec<Body> {
        let mut told = Vec::new();
        if self.links.remove(&link).is_none() {
            return told;
        }
        let streams: Vec<u32> = self
            .streams
            .iter()
            .filter(|(_, s)| s.link == link)
            .map(|(id, _)| *id)
            .collect();
        for stream in streams {
            self.streams.remove(&stream);
            told.push(Body::BluetoothRfcommClose(control::BluetoothRfcommClose {
                stream,
            }));
        }
        told
    }

    fn gatt_answer(request_id: u32, result: Result<Vec<u8>, Failure>) -> Body {
        match result {
            Ok(mut value) => {
                value.truncate(MAX_VALUE);
                Body::BluetoothGattResult(control::BluetoothGattResult {
                    request_id,
                    outcome: control::BluetoothOutcome::Ok as i32,
                    att_error: 0,
                    value,
                })
            }
            Err(failure) => Body::BluetoothGattResult(control::BluetoothGattResult {
                request_id,
                outcome: failure.outcome.to_control() as i32,
                att_error: u32::from(failure.att_error),
                value: Vec::new(),
            }),
        }
    }

    fn gatt_error(request_id: u32, outcome: Outcome, att_error: u32) -> Vec<Body> {
        vec![Body::BluetoothGattResult(control::BluetoothGattResult {
            request_id,
            outcome: outcome.to_control() as i32,
            att_error,
            value: Vec::new(),
        })]
    }

    /// The connection's GATT link and what a handle on it is, or why not.
    fn gatt_route(&self, link: u32, handle: u32) -> Result<GattRoute, Outcome> {
        let Some(found) = self.links.get(&link) else {
            return Err(Outcome::NotFound);
        };
        let LinkKind::Le { gatt, table, .. } = &found.kind else {
            return Err(Outcome::NotFound);
        };
        let target = table.target(handle).ok_or(Outcome::NotFound)?;
        Ok(GattRoute {
            gatt: Arc::clone(gatt),
            target,
            jobs: found.jobs.clone(),
        })
    }

    fn gatt_read(&mut self, read: control::BluetoothGattRead) -> Vec<Body> {
        let request_id = read.request_id;
        if let Some((outcome, _)) = self.refused() {
            return Self::gatt_error(request_id, outcome, 0);
        }
        let GattRoute { gatt, target, jobs } = match self.gatt_route(read.link, read.handle) {
            Ok(found) => found,
            Err(outcome) => return Self::gatt_error(request_id, outcome, 0),
        };
        match target {
            HandleTarget::Declaration => {
                Self::gatt_error(request_id, Outcome::Refused, ATT_READ_NOT_PERMITTED)
            }
            HandleTarget::Configuration {
                service,
                characteristic,
            } => {
                let subscription = self
                    .links
                    .get(&read.link)
                    .and_then(|l| l.subscriptions.get(&(service, characteristic)).copied())
                    .unwrap_or(Subscription::Off);
                let bits: u8 = match subscription {
                    Subscription::Off => 0,
                    Subscription::Notify => 1,
                    Subscription::Indicate => 2,
                };
                vec![Self::gatt_answer(request_id, Ok(vec![bits, 0]))]
            }
            HandleTarget::Value(target) => {
                let (tx, generation) = (self.tx.clone(), self.generation);
                let job: Job = Box::new(move || {
                    let answer = Self::gatt_answer(request_id, gatt.read(target));
                    let _ = tx.send(Inner::Out(generation, Box::new(answer)));
                });
                if jobs.send(job).is_err() {
                    return Self::gatt_error(request_id, Outcome::Unreachable, 0);
                }
                Vec::new()
            }
        }
    }

    fn gatt_write(&mut self, write: control::BluetoothGattWrite) -> Vec<Body> {
        let request_id = write.request_id;
        if let Some((outcome, _)) = self.refused() {
            return Self::gatt_error(request_id, outcome, 0);
        }
        if write.value.len() > MAX_VALUE {
            return Self::gatt_error(request_id, Outcome::Refused, ATT_INVALID_LENGTH);
        }
        let GattRoute { gatt, target, jobs } = match self.gatt_route(write.link, write.handle) {
            Ok(found) => found,
            Err(outcome) => return Self::gatt_error(request_id, outcome, 0),
        };
        let (tx, generation) = (self.tx.clone(), self.generation);
        match target {
            HandleTarget::Declaration => {
                Self::gatt_error(request_id, Outcome::Refused, ATT_WRITE_NOT_PERMITTED)
            }
            HandleTarget::Configuration {
                service,
                characteristic,
            } => {
                if write.value.len() != 2 {
                    return Self::gatt_error(request_id, Outcome::Refused, ATT_INVALID_LENGTH);
                }
                let properties = self
                    .links
                    .get(&write.link)
                    .and_then(|l| match &l.kind {
                        LinkKind::Le { gatt, .. } => gatt
                            .services()
                            .get(service)
                            .and_then(|s| s.characteristics.get(characteristic))
                            .map(|c| c.properties),
                        LinkKind::Classic { .. } => None,
                    })
                    .unwrap_or(0);
                let bits = u16::from_le_bytes([write.value[0], write.value[1]]);
                let subscription = if bits & 0x0002 != 0 {
                    Subscription::Indicate
                } else if bits & 0x0001 != 0 {
                    Subscription::Notify
                } else {
                    Subscription::Off
                };
                let allowed = match subscription {
                    Subscription::Off => true,
                    Subscription::Notify => properties & super::PROPERTY_NOTIFY != 0,
                    Subscription::Indicate => properties & super::PROPERTY_INDICATE != 0,
                };
                if !allowed {
                    return Self::gatt_error(
                        request_id,
                        Outcome::Refused,
                        ATT_CCCD_IMPROPERLY_CONFIGURED,
                    );
                }
                let link = write.link;
                let job: Job = Box::new(move || {
                    let result = gatt.subscribe(service, characteristic, subscription);
                    let _ = tx.send(Inner::Subscribed(
                        generation,
                        link,
                        (service, characteristic),
                        subscription,
                        request_id,
                        result,
                    ));
                });
                if jobs.send(job).is_err() {
                    return Self::gatt_error(request_id, Outcome::Unreachable, 0);
                }
                Vec::new()
            }
            HandleTarget::Value(target) => {
                let value = write.value;
                let with_response = write.with_response;
                let job: Job = Box::new(move || {
                    let result = gatt
                        .write(target, &value, with_response)
                        .map(|()| Vec::new());
                    let answer = Self::gatt_answer(request_id, result);
                    let _ = tx.send(Inner::Out(generation, Box::new(answer)));
                });
                if jobs.send(job).is_err() {
                    return Self::gatt_error(request_id, Outcome::Unreachable, 0);
                }
                Vec::new()
            }
        }
    }

    fn rfcomm_open(&mut self, open: control::BluetoothRfcommOpen) -> Vec<Body> {
        let request_id = open.request_id;
        let fail = |outcome: Outcome, why: &str| {
            vec![Body::BluetoothRfcommOpened(
                control::BluetoothRfcommOpened {
                    request_id,
                    outcome: outcome.to_control() as i32,
                    detail: why.into(),
                    ..Default::default()
                },
            )]
        };
        if let Some((outcome, why)) = self.refused() {
            return fail(outcome, why);
        }
        let Some(link) = self.links.get(&open.link) else {
            return fail(Outcome::NotFound, "the connection is not open");
        };
        let LinkKind::Classic { services, .. } = &link.kind else {
            return fail(Outcome::NotFound, "the connection is not a BR/EDR one");
        };
        // Channel 0 is no channel: the host's audio profiles have it, and stay with the host.
        let Some(service) = services
            .iter()
            .find(|s| s.channel != 0 && u32::from(s.channel) == open.channel)
            .cloned()
        else {
            return fail(
                Outcome::NotFound,
                "the device has no service on that channel",
            );
        };
        if self.streams.len() + self.opening >= MAX_STREAMS {
            return fail(Outcome::Failed, "too many RFCOMM connections are open");
        }
        let Some(host) = self.host.clone() else {
            return fail(Outcome::Failed, "Android's Bluetooth stack is not running");
        };
        let address = link.address;
        let stream = self.id();
        let (tx, generation, link_id) = (self.tx.clone(), self.generation, open.link);
        let sink: StreamSink = {
            let tx = std::sync::Mutex::new(tx.clone());
            Arc::new(move |event| {
                let tx = tx.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let _ = tx.send(Inner::Stream(generation, stream, event));
            })
        };
        let call = move || {
            let result = host.open_rfcomm(address, &service, sink);
            let _ = tx.send(Inner::Opened(
                generation, link_id, stream, request_id, result,
            ));
        };
        if !self.call("dsa-bluetooth-rfcomm", call) {
            return fail(Outcome::Failed, "too many Bluetooth calls are running");
        }
        self.opening += 1;
        Vec::new()
    }

    fn pair(&mut self, pair: control::BluetoothPair) -> Vec<Body> {
        let request_id = pair.request_id;
        let fail = |outcome: Outcome, why: &str| {
            vec![Body::BluetoothPaired(control::BluetoothPaired {
                request_id,
                outcome: outcome.to_control() as i32,
                detail: why.into(),
            })]
        };
        if let Some((outcome, why)) = self.refused() {
            return fail(outcome, why);
        }
        let Some(host) = self.host.clone() else {
            return fail(Outcome::Failed, "Android's Bluetooth stack is not running");
        };
        let transport = Transport::from_control(pair.transport).unwrap_or(Transport::Classic);
        let address = pair.address & 0xffff_ffff_ffff;
        let address_type = AddressType::from_control(pair.address_type);
        let (tx, generation, log) = (self.tx.clone(), self.generation, Arc::clone(&self.log));
        let call = move || match host.pair(address, address_type, transport) {
            Ok(()) => {
                // The guest hears of the new pairing before the answer, so the agent knows the
                // device is paired with the host when Android asks it to confirm.
                let state = host.adapter();
                let answer = Body::BluetoothPaired(control::BluetoothPaired {
                    request_id,
                    outcome: control::BluetoothOutcome::Ok as i32,
                    detail: String::new(),
                });
                let _ = tx.send(Inner::Adapter(generation, state, vec![answer]));
            }
            Err(failure) => {
                log(&format!(
                    "bluetooth: {} was not paired: {}",
                    address_text(address),
                    failure.detail
                ));
                let answer = Body::BluetoothPaired(control::BluetoothPaired {
                    request_id,
                    outcome: failure.outcome.to_control() as i32,
                    detail: cut(&failure.detail, MAX_DETAIL),
                });
                let _ = tx.send(Inner::Out(generation, Box::new(answer)));
            }
        };
        if !self.call("dsa-bluetooth-pair", call) {
            return fail(Outcome::Failed, "too many Bluetooth calls are running");
        }
        Vec::new()
    }

    fn name(&mut self, request: control::BluetoothNameRequest) -> Vec<Body> {
        let request_id = request.request_id;
        let answer = move |result: Result<String, Failure>| match result {
            Ok(name) => Body::BluetoothName(control::BluetoothName {
                request_id,
                outcome: control::BluetoothOutcome::Ok as i32,
                name: cut(&name, MAX_NAME),
            }),
            Err(failure) => Body::BluetoothName(control::BluetoothName {
                request_id,
                outcome: failure.outcome.to_control() as i32,
                name: String::new(),
            }),
        };
        if let Some((outcome, why)) = self.refused() {
            return vec![answer(Err(Failure::new(outcome, why)))];
        }
        let Some(host) = self.host.clone() else {
            return Vec::new();
        };
        let address = request.address & 0xffff_ffff_ffff;
        let (tx, generation) = (self.tx.clone(), self.generation);
        let call = move || {
            let _ = tx.send(Inner::Out(generation, Box::new(answer(host.name(address)))));
        };
        if !self.call("dsa-bluetooth-name", call) {
            return vec![answer(Err(Failure::new(Outcome::Failed, "busy")))];
        }
        Vec::new()
    }

    /// What came back from the host's Bluetooth since the last call, as messages for the guest.
    pub fn take(&mut self) -> Vec<Body> {
        let mut out = Vec::new();
        while let Ok(inner) = self.rx.try_recv() {
            self.took(inner, &mut out);
        }
        out
    }

    /// Waits up to `timeout` for what comes back from the host's Bluetooth.
    pub fn wait(&mut self, timeout: Duration) -> Vec<Body> {
        let mut out = Vec::new();
        if let Ok(inner) = self.rx.recv_timeout(timeout) {
            self.took(inner, &mut out);
        }
        out.extend(self.take());
        out
    }

    fn took(&mut self, inner: Inner, out: &mut Vec<Body>) {
        let current = self.generation;
        match inner {
            // The adapter's watch lasts as long as the host's Bluetooth, across stacks, so its
            // changes count whatever generation they carry. A scan belongs to one stack: its
            // reports are dropped once the scan stops, and so are those that come late from a
            // scan an earlier stack started, after a new stack began scanning.
            Inner::Host(generation, event) => {
                if self.host.is_none() {
                    return;
                }
                let stale = generation != current;
                match event {
                    HostEvent::AdapterChanged => self.read_adapter(Vec::new()),
                    HostEvent::Advertisement {
                        address,
                        address_type,
                        rssi,
                        data,
                        scan_response,
                        connectable,
                    } => {
                        if stale || !self.scan_le || data.len() > MAX_ADVERTISING_DATA {
                            return;
                        }
                        out.push(Body::BluetoothAdvertisement(
                            control::BluetoothAdvertisement {
                                address: address & 0xffff_ffff_ffff,
                                address_type: address_type.to_control() as i32,
                                rssi: rssi.clamp(-127, 20),
                                data,
                                scan_response,
                                connectable,
                            },
                        ));
                    }
                    HostEvent::Found { device, rssi } => {
                        if stale || !self.scan_classic {
                            return;
                        }
                        out.push(Body::BluetoothFound(control::BluetoothFound {
                            device: Some(device.to_control()),
                            rssi: rssi.clamp(-127, 20),
                        }));
                    }
                }
            }
            Inner::Adapter(generation, state, then) => {
                if self.host.is_none() || generation != current {
                    return;
                }
                if state.radio != self.radio {
                    (self.log)(&format!(
                        "bluetooth: the host's Bluetooth is {}",
                        state.radio.describe()
                    ));
                }
                let off = state.radio != Radio::On;
                self.radio = state.radio;
                if off && !self.links.is_empty() {
                    out.extend(self.let_go_of_stack(true));
                }
                out.push(Body::HostBluetoothAdapter(state.to_control()));
                out.extend(then);
            }
            Inner::Connected(generation, link, pending, result) => {
                if generation != current {
                    return;
                }
                self.connecting = self.connecting.saturating_sub(1);
                match *result {
                    Ok(kind) => {
                        let (services, attributes, name) = match &kind {
                            LinkKind::Le { table, name, .. } => {
                                (Vec::new(), table.attributes.clone(), name.clone())
                            }
                            LinkKind::Classic { services, name } => (
                                services
                                    .iter()
                                    .map(|s| control::BluetoothRfcommService {
                                        uuid: s.uuid.0.to_vec(),
                                        name: cut(&s.name, MAX_NAME),
                                        channel: u32::from(s.channel),
                                    })
                                    .collect(),
                                Vec::new(),
                                name.clone(),
                            ),
                        };
                        let mut value_handles = HashMap::new();
                        if let LinkKind::Le { table, .. } = &kind {
                            for (handle, target) in &table.targets {
                                if let HandleTarget::Value(GattTarget::Characteristic {
                                    service,
                                    characteristic,
                                }) = target
                                {
                                    value_handles
                                        .insert((*service, *characteristic), u32::from(*handle));
                                }
                            }
                        }
                        let jobs = link_worker(link);
                        self.links.insert(
                            link,
                            Link {
                                address: pending.address,
                                kind,
                                value_handles,
                                subscriptions: HashMap::new(),
                                jobs,
                            },
                        );
                        out.push(Body::BluetoothConnected(control::BluetoothConnected {
                            request_id: pending.request_id,
                            outcome: control::BluetoothOutcome::Ok as i32,
                            link,
                            name: cut(&name, MAX_NAME),
                            services,
                            attributes,
                            detail: String::new(),
                        }));
                    }
                    Err(failure) => {
                        (self.log)(&format!(
                            "bluetooth: {} did not connect: {}",
                            address_text(pending.address),
                            failure.detail
                        ));
                        out.push(Body::BluetoothConnected(control::BluetoothConnected {
                            request_id: pending.request_id,
                            outcome: failure.outcome.to_control() as i32,
                            detail: cut(&failure.detail, MAX_DETAIL),
                            ..Default::default()
                        }));
                    }
                }
            }
            Inner::Out(generation, body) => {
                if generation == current {
                    out.push(*body);
                }
            }
            Inner::Subscribed(generation, link, key, subscription, request_id, result) => {
                if generation != current {
                    return;
                }
                if result.is_ok() {
                    if let Some(link) = self.links.get_mut(&link) {
                        link.subscriptions.insert(key, subscription);
                    }
                }
                out.push(Self::gatt_answer(request_id, result.map(|()| Vec::new())));
            }
            Inner::Link(generation, link, event) => {
                if generation != current {
                    return;
                }
                match event {
                    LinkEvent::Value {
                        target,
                        mut value,
                        indication,
                    } => {
                        let Some(found) = self.links.get(&link) else {
                            return;
                        };
                        let GattTarget::Characteristic {
                            service,
                            characteristic,
                        } = target
                        else {
                            return;
                        };
                        let subscribed = found
                            .subscriptions
                            .get(&(service, characteristic))
                            .is_some_and(|s| *s != Subscription::Off);
                        let Some(handle) = found.value_handles.get(&(service, characteristic))
                        else {
                            return;
                        };
                        if !subscribed {
                            return;
                        }
                        value.truncate(MAX_VALUE);
                        out.push(Body::BluetoothGattValue(control::BluetoothGattValue {
                            link,
                            handle: *handle,
                            value,
                            indication,
                        }));
                    }
                    LinkEvent::Lost(why) => {
                        if self.links.contains_key(&link) {
                            out.extend(self.drop_link(link));
                            out.push(Body::BluetoothLinkLost(control::BluetoothLinkLost {
                                link,
                                detail: cut(&why, MAX_DETAIL),
                            }));
                        }
                    }
                }
            }
            Inner::Stream(generation, stream, event) => {
                if generation != current || !self.streams.contains_key(&stream) {
                    return;
                }
                match event {
                    StreamEvent::Data(data) => {
                        for piece in data.chunks(MAX_RFCOMM_PIECE) {
                            out.push(Body::BluetoothRfcommData(control::BluetoothRfcommData {
                                stream,
                                data: piece.to_vec(),
                            }));
                        }
                    }
                    StreamEvent::Closed => {
                        self.streams.remove(&stream);
                        out.push(Body::BluetoothRfcommClose(control::BluetoothRfcommClose {
                            stream,
                        }));
                    }
                }
            }
            Inner::Opened(generation, link, stream, request_id, result) => {
                if generation != current {
                    return;
                }
                self.opening = self.opening.saturating_sub(1);
                match result {
                    Ok(opened) if self.links.contains_key(&link) => {
                        let writes = stream_writer(stream, opened);
                        self.streams.insert(stream, Stream { link, writes });
                        out.push(Body::BluetoothRfcommOpened(
                            control::BluetoothRfcommOpened {
                                request_id,
                                outcome: control::BluetoothOutcome::Ok as i32,
                                stream,
                                detail: String::new(),
                            },
                        ));
                    }
                    Ok(_) => out.push(Body::BluetoothRfcommOpened(
                        control::BluetoothRfcommOpened {
                            request_id,
                            outcome: control::BluetoothOutcome::Unreachable as i32,
                            detail: "the connection closed while the service opened".into(),
                            ..Default::default()
                        },
                    )),
                    Err(failure) => out.push(Body::BluetoothRfcommOpened(
                        control::BluetoothRfcommOpened {
                            request_id,
                            outcome: failure.outcome.to_control() as i32,
                            detail: cut(&failure.detail, MAX_DETAIL),
                            ..Default::default()
                        },
                    )),
                }
            }
        }
    }
}

impl Drop for BluetoothBridge {
    fn drop(&mut self) {
        self.let_go_of_stack(false);
        self.host = None;
    }
}

/// A connection's thread: it runs the jobs it is given, in order, until the sender is dropped.
fn link_worker(link: u32) -> Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    let _ = thread::Builder::new()
        .name(format!("dsa-bluetooth-link-{link}"))
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            }
        });
    tx
}

/// An RFCOMM connection's writer: it writes what it is given, in order, and closes the
/// connection when the sender is dropped or a write fails.
fn stream_writer(stream: u32, opened: Box<dyn RfcommStream>) -> Sender<Vec<u8>> {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let _ = thread::Builder::new()
        .name(format!("dsa-bluetooth-rfcomm-{stream}"))
        .spawn(move || {
            while let Ok(data) = rx.recv() {
                if opened.write(&data).is_err() {
                    break;
                }
            }
            drop(opened);
        });
    tx
}

/// How long the server waits for the service each time it connects.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

impl BluetoothBridge {
    /// Rings `bell` each time something comes back from the host's Bluetooth, for a thread
    /// that waits for it and for the guest at once.
    pub fn ring_on_results(&self, bell: &Bell) {
        self.rx.ring(bell);
    }
}

/// Serves the Bluetooth of the caller's Android through the local API until `stop` is set,
/// with the host's Bluetooth `make` makes while the Android uses it. A lost connection lets
/// go of the host's Bluetooth and is made again as [`Reconnect`] says, so a service that is
/// away wakes nothing until `starts` says it listens.
///
/// A thread of the connection's own waits for the guest's messages with no time limit; this
/// thread, which holds the host's Bluetooth, sleeps until a message or a result rings it.
pub fn serve(
    connector: &mut dyn Connector,
    starts: &mut dyn ServiceStarts,
    build: &str,
    make: Make,
    stop: &Stop,
    log: Log,
) {
    let mut warned = false;
    let mut reach = Reconnect::new(starts);
    while reach.next(stop) {
        let stream = HostApiClient::connect(connector, build, CONNECT_TIMEOUT)
            .and_then(|client| client.serve_bluetooth())
            .and_then(|stream| {
                let closer = stream.closer()?;
                let sender = stream.sender()?;
                Ok((stream, closer, sender))
            });
        let (mut stream, closer, mut sender) = match stream {
            Ok(stream) => stream,
            Err(why) => {
                if !warned {
                    log(&format!("bluetooth: cannot serve Android yet: {why}"));
                    warned = true;
                }
                continue;
            }
        };
        warned = false;
        let mut bridge = BluetoothBridge::new(Arc::clone(&make), Arc::clone(&log));
        let bell = Bell::new();
        bridge.ring_on_results(&bell);
        let (messages, received) = crate::queue::channel::<Result<control::Envelope, String>>();
        received.ring(&bell);
        let _closing = stop.close_on_stop(closer.clone());
        let _ringing = stop.close_on_stop(bell.closer());
        thread::scope(|scope| {
            let reading = thread::Builder::new()
                .name("dsa-bluetooth-in".into())
                .spawn_scoped(scope, move || loop {
                    match stream.next(UNTIL_CLOSED) {
                        Ok(None) => {}
                        Ok(Some(envelope)) => {
                            if messages.send(Ok(envelope)).is_err() {
                                return;
                            }
                        }
                        Err(why) => {
                            let _ = messages.send(Err(why.to_string()));
                            return;
                        }
                    }
                });
            if let Err(why) = reading {
                log(&format!(
                    "bluetooth: could not start the server's reader: {why}"
                ));
                return;
            }
            let mut seen = 0;
            'connected: loop {
                let mut out = Vec::new();
                for message in received.try_iter() {
                    match message {
                        Ok(envelope) => {
                            if let Some(body) = envelope.body {
                                out.extend(bridge.from_guest(body));
                            }
                        }
                        Err(why) => {
                            if !stop.is_stopped() {
                                log(&format!("bluetooth: the service connection ended: {why}"));
                            }
                            break 'connected;
                        }
                    }
                }
                out.extend(bridge.take());
                for body in out {
                    let envelope = control::Envelope { body: Some(body) };
                    if let Err(why) = sender.send_bluetooth(&envelope) {
                        log(&format!("bluetooth: the service connection ended: {why}"));
                        break 'connected;
                    }
                }
                if !bell.wait(&mut seen) {
                    break;
                }
            }
            // The reader ends with the connection.
            closer.close();
        });
        drop(bridge);
        reach.ended();
    }
}
