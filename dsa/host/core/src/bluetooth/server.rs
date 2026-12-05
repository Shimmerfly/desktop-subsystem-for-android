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
//! - The peripheral role: the database the stack serves is published, and each of its
//!   advertising sets advertised, by calls made one after another on a thread of their own, so
//!   the database is up before an advertisement that offers it. A remote central's request
//!   waits for the stack's answer; when the stack stops, every request still waiting is
//!   answered with an error, so no central waits on a stack that is gone.
//! - A connection the stack waits for waits on the host's reconnection event until the stack
//!   cancels it; a connection the stack cancelled that the host made anyway is let go.
//! - [`serve`] waits for the guest's next message and for what the host reports on one
//!   channel, so it wakes only when one of them says something.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use dsa_protocol::control::{self, envelope::Body};
use dsa_transport::Connector;

use super::{
    address_text, assign_channels, cut, gatt_table, served_database, AdapterState, Address,
    AddressType, Advertisement, Advertiser, CentralAsk, CentralRequest, EventSink, Failure,
    GattLink, GattServer, GattTable, GattTarget, HandleTarget, HostBluetooth, HostEvent, LinkEvent,
    LinkPreference, LinkSink, Outcome, Radio, Respond, RfcommService, RfcommStream, ServerEvent,
    ServerSink, StreamEvent, StreamSink, Subscription, Transport, Wait, ATT_INSUFFICIENT_RESOURCES,
    ATT_UNLIKELY_ERROR, MAX_ADVERTISING_DATA, MAX_ADVERTISING_SETS, MAX_CENTRAL_REQUESTS,
    MAX_DETAIL, MAX_LINKS, MAX_NAME, MAX_RFCOMM_PIECE, MAX_STREAMS, MAX_VALUE, MAX_WAITS,
};
use crate::host_api::HostApiClient;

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
    /// The database was published (or taken down, for `None`): its number and the result.
    Served(u64, u64, Option<Result<Box<dyn GattServer>, String>>),
    /// An advertising set started: the set, its number and the result.
    Advertising(u64, u32, u64, Result<Box<dyn Advertiser>, String>),
    Server(u64, ServerEvent),
    /// One of the guest's messages, from [`serve`]'s reader.
    Guest(Box<Body>),
    /// The guest's connection ended, and why.
    GuestGone(String),
    /// [`Waker::wake`]: the loop looks at its stop flag.
    Wake,
}

/// What a connect asked for, until it is answered.
struct PendingLink {
    request_id: u32,
    address: Address,
    /// It waited for the device to come in reach.
    waited: bool,
}

/// One of the guest's advertising sets as it wants it, with the number of its last start.
struct WantedSet {
    number: u64,
    advertisement: Advertisement,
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
    tx: Sender<Inner>,
    rx: Receiver<Inner>,
    links: BTreeMap<u32, Link>,
    connecting: usize,
    streams: BTreeMap<u32, Stream>,
    opening: usize,
    next_id: u32,
    scan_le: bool,
    scan_classic: bool,
    calls: Arc<AtomicUsize>,
    log: Log,
    /// The connects the host is making now, by the guest's request number; those the guest
    /// cancelled meanwhile; and the waits of those that wait for their device.
    connects: HashSet<u32>,
    cancelled: HashSet<u32>,
    waits: HashMap<u32, Wait>,
    /// The thread that publishes the database and starts and stops advertising sets, in order.
    peripheral: Option<Sender<Job>>,
    /// The published database and the thread that notifies its centrals, in order.
    server: Option<Arc<dyn GattServer>>,
    notifier: Option<Sender<Job>>,
    /// Goes up with each database the guest serves; an older one that comes back is dropped.
    serve_number: u64,
    /// The guest's advertising sets as it wants them, and those the host advertises.
    wanted_sets: BTreeMap<u32, WantedSet>,
    advertisers: BTreeMap<u32, Box<dyn Advertiser>>,
    next_number: u64,
    /// Remote centrals' requests waiting for the guest's answer.
    central_requests: HashMap<u32, Respond>,
    /// Why the guest's connection ended, once it has, and whether [`Waker::wake`] was called.
    guest_gone: Option<String>,
    woken: bool,
}

impl BluetoothBridge {
    pub fn new(make: Make, log: Log) -> BluetoothBridge {
        let (tx, rx) = mpsc::channel();
        BluetoothBridge {
            connects: HashSet::new(),
            cancelled: HashSet::new(),
            waits: HashMap::new(),
            peripheral: None,
            server: None,
            notifier: None,
            serve_number: 0,
            wanted_sets: BTreeMap::new(),
            advertisers: BTreeMap::new(),
            next_number: 0,
            central_requests: HashMap::new(),
            guest_gone: None,
            woken: false,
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

    /// Whether the guest's database is published, and how many advertising sets run.
    pub fn peripheral_state(&self) -> (bool, usize) {
        (self.server.is_some(), self.advertisers.len())
    }

    /// Hands what [`serve`]'s reader and [`Waker`] say to this bridge's own channel.
    fn inbox(&self) -> Sender<Inner> {
        self.tx.clone()
    }

    /// Runs `job` on the peripheral thread, which starts with the first.
    fn on_peripheral_thread(&mut self, job: Job) {
        let jobs = self
            .peripheral
            .get_or_insert_with(|| worker("dsa-bluetooth-peripheral".into()));
        if let Err(mpsc::SendError(job)) = jobs.send(job) {
            // The thread could not start: the work is done here instead.
            self.peripheral = None;
            job();
        }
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
        for wait in std::mem::take(&mut self.waits).into_values() {
            wait.cancel();
        }
        self.connects.clear();
        self.cancelled.clear();
        self.let_go_of_peripheral();
        self.generation += 1;
        told
    }

    /// Takes down the published database and every advertising set, and answers every
    /// central's request still waiting with an error.
    fn let_go_of_peripheral(&mut self) {
        for (_, respond) in std::mem::take(&mut self.central_requests) {
            respond(Err(ATT_UNLIKELY_ERROR));
        }
        self.wanted_sets.clear();
        self.serve_number += 1;
        let advertisers = std::mem::take(&mut self.advertisers);
        let server = self.server.take();
        self.notifier = None;
        if !advertisers.is_empty() || server.is_some() {
            self.on_peripheral_thread(Box::new(move || {
                drop(advertisers);
                drop(server);
            }));
        }
        // The thread ends once what it was given is done.
        self.peripheral = None;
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
            Body::BluetoothConnectCancel(cancel) => {
                if let Some(wait) = self.waits.get(&cancel.request_id) {
                    wait.cancel();
                } else if self.connects.contains(&cancel.request_id) {
                    self.cancelled.insert(cancel.request_id);
                }
                Vec::new()
            }
            Body::BluetoothServe(serve) => self.serve_database(serve),
            Body::BluetoothAdvertise(advertise) => self.advertise(advertise),
            Body::BluetoothCentralAnswer(answer) => {
                if let Some(respond) = self.central_requests.remove(&answer.request_id) {
                    let mut value = answer.value;
                    value.truncate(MAX_VALUE);
                    respond(if answer.att_error == 0 {
                        Ok(value)
                    } else {
                        Err((answer.att_error & 0xff) as u8)
                    });
                }
                Vec::new()
            }
            Body::BluetoothServerNotify(notify) => self.notify(notify),
            Body::BluetoothLinkParameters(parameters) => {
                // In order with the connection's GATT requests, on its thread.
                if let Some(found) = self.links.get(&parameters.link) {
                    if let LinkKind::Le { gatt, .. } = &found.kind {
                        let gatt = Arc::clone(gatt);
                        let preference = LinkPreference::of_interval(parameters.interval_max);
                        let log = Arc::clone(&self.log);
                        let _ = found.jobs.send(Box::new(move || {
                            if let Err(failure) = gatt.prefer(preference) {
                                log(&format!(
                                    "bluetooth: the connection's parameters stay: {}",
                                    failure.detail
                                ));
                            }
                        }));
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Publishes the database the stack serves, in place of the one before, and starts again
    /// the advertising sets that run, which offer it. An empty one takes it down.
    fn serve_database(&mut self, serve: control::BluetoothServe) -> Vec<Body> {
        if self.refused().is_some() {
            return Vec::new();
        }
        let services = match served_database(&serve.attributes) {
            Ok(services) => services,
            Err(why) => {
                (self.log)(&format!(
                    "bluetooth: the database Android serves is not one ({why}); it is not published"
                ));
                return Vec::new();
            }
        };
        let Some(host) = self.host.clone() else {
            return Vec::new();
        };
        self.serve_number += 1;
        let number = self.serve_number;
        let old = self.server.take();
        self.notifier = None;
        // The centrals' requests of the database that goes are answered: it is gone.
        for (_, respond) in std::mem::take(&mut self.central_requests) {
            respond(Err(ATT_UNLIKELY_ERROR));
        }
        let (tx, generation) = (self.tx.clone(), self.generation);
        let sink: ServerSink = {
            let tx = Mutex::new(tx.clone());
            Arc::new(move |event| {
                let tx = tx.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let _ = tx.send(Inner::Server(generation, event));
            })
        };
        self.on_peripheral_thread(Box::new(move || {
            drop(old);
            let result = (!services.is_empty()).then(|| host.serve(&services, sink));
            let _ = tx.send(Inner::Served(generation, number, result));
        }));
        // The sets that run offer the database: they start again once it is up.
        let sets: Vec<u32> = self.wanted_sets.keys().copied().collect();
        for set in sets {
            self.start_set(set);
        }
        Vec::new()
    }

    /// Starts or stops one of the stack's advertising sets.
    fn advertise(&mut self, advertise: control::BluetoothAdvertise) -> Vec<Body> {
        let set = advertise.set;
        if set >= MAX_ADVERTISING_SETS {
            return Vec::new();
        }
        let valid = advertise.data.len() <= MAX_ADVERTISING_DATA
            && advertise.scan_response.len() <= MAX_ADVERTISING_DATA;
        if !advertise.on || self.refused().is_some() || !valid {
            self.wanted_sets.remove(&set);
            if let Some(old) = self.advertisers.remove(&set) {
                self.on_peripheral_thread(Box::new(move || drop(old)));
            }
            return Vec::new();
        }
        self.next_number += 1;
        self.wanted_sets.insert(
            set,
            WantedSet {
                number: self.next_number,
                advertisement: Advertisement {
                    connectable: advertise.connectable,
                    scannable: advertise.scannable,
                    data: advertise.data,
                    scan_response: advertise.scan_response,
                },
            },
        );
        self.start_set(set);
        Vec::new()
    }

    /// (Re)starts set `set` as the guest last asked for it.
    fn start_set(&mut self, set: u32) {
        let Some(host) = self.host.clone() else {
            return;
        };
        self.next_number += 1;
        let number = self.next_number;
        let Some(wanted) = self.wanted_sets.get_mut(&set) else {
            return;
        };
        wanted.number = number;
        let advertisement = wanted.advertisement.clone();
        let old = self.advertisers.remove(&set);
        let (tx, generation) = (self.tx.clone(), self.generation);
        self.on_peripheral_thread(Box::new(move || {
            drop(old);
            let result = host.advertise(set, &advertisement);
            let _ = tx.send(Inner::Advertising(generation, set, number, result));
        }));
    }

    /// Notifies or indicates a value to a central, in order with the others, and tells the
    /// guest once the host sent it.
    fn notify(&mut self, notify: control::BluetoothServerNotify) -> Vec<Body> {
        let request_id = notify.request_id;
        let answer = move |outcome: Outcome| {
            Body::BluetoothServerNotified(control::BluetoothServerNotified {
                request_id,
                outcome: outcome.to_control() as i32,
            })
        };
        if let Some((outcome, _)) = self.refused() {
            return vec![answer(outcome)];
        }
        let Some(server) = self.server.clone() else {
            return vec![answer(Outcome::NotFound)];
        };
        if notify.value.len() > MAX_VALUE || notify.handle == 0 || notify.handle > 0xffff {
            return vec![answer(Outcome::Failed)];
        }
        let notifier = self
            .notifier
            .get_or_insert_with(|| worker("dsa-bluetooth-notify".into()))
            .clone();
        let (tx, generation, log) = (self.tx.clone(), self.generation, Arc::clone(&self.log));
        let job: Job = Box::new(move || {
            let central = notify.central & 0xffff_ffff_ffff;
            let result = server.notify(
                central,
                notify.handle as u16,
                &notify.value,
                notify.indication,
            );
            let outcome = match result {
                Ok(()) => Outcome::Ok,
                Err(failure) => {
                    log(&format!(
                        "bluetooth: {} was not notified: {}",
                        address_text(central),
                        failure.detail
                    ));
                    failure.outcome
                }
            };
            let _ = tx.send(Inner::Out(generation, Box::new(answer(outcome))));
        });
        if notifier.send(job).is_err() {
            self.notifier = None;
            return vec![answer(Outcome::Failed)];
        }
        Vec::new()
    }

    /// A remote central's request: the guest is asked, and answers it later.
    fn central_request(&mut self, request: CentralRequest) -> Option<Body> {
        if self.server.is_none() || self.refused().is_some() {
            (request.respond)(Err(ATT_UNLIKELY_ERROR));
            return None;
        }
        let CentralRequest {
            central,
            central_type,
            handle,
            ask,
            mtu,
            respond,
        } = request;
        let mut message = control::BluetoothCentralRequest {
            central: central & 0xffff_ffff_ffff,
            central_type: central_type.to_control() as i32,
            handle: u32::from(handle),
            mtu: u32::from(mtu.max(23)),
            ..Default::default()
        };
        let mut answered_now = false;
        match ask {
            CentralAsk::Read { offset } => {
                message.kind = control::BluetoothCentralRequestKind::Read as i32;
                message.offset = u32::from(offset);
            }
            CentralAsk::Write {
                mut value,
                offset,
                with_response,
            } => {
                value.truncate(MAX_VALUE);
                message.value = value;
                message.offset = u32::from(offset);
                message.kind = if with_response {
                    control::BluetoothCentralRequestKind::Write as i32
                } else {
                    answered_now = true;
                    control::BluetoothCentralRequestKind::WriteWithoutResponse as i32
                };
            }
            CentralAsk::Subscribe(subscription) => {
                message.kind = control::BluetoothCentralRequestKind::Subscribe as i32;
                message.subscription = match subscription {
                    Subscription::Off => 0,
                    Subscription::Notify => 1,
                    Subscription::Indicate => 2,
                };
            }
        }
        if answered_now {
            // Nobody waits for the answer to a write without response.
            respond(Ok(Vec::new()));
        } else if self.central_requests.len() >= MAX_CENTRAL_REQUESTS {
            respond(Err(ATT_INSUFFICIENT_RESOURCES));
            return None;
        } else {
            message.request_id = self.id();
            self.central_requests.insert(message.request_id, respond);
        }
        Some(Body::BluetoothCentralRequest(message))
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
        let waits = connect.wait && transport == Transport::Le;
        if waits && self.waits.len() >= MAX_WAITS {
            return fail(Outcome::Failed, "too many connections are waited for");
        }
        if !waits && self.links.len() + self.connecting >= MAX_LINKS {
            return fail(Outcome::Failed, "too many Bluetooth connections are open");
        }
        let wait = waits.then(Wait::new);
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
            waited: waits,
        };
        let waiting = wait.clone();
        let call = move || {
            let result = match transport {
                Transport::Le => {
                    host.connect_le(address, address_type, waiting, sink)
                        .map(|gatt| {
                            let gatt: Arc<dyn GattLink> = Arc::from(gatt);
                            let table = gatt_table(&gatt.services());
                            LinkKind::Le {
                                gatt,
                                table,
                                name: String::new(),
                            }
                        })
                }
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
        self.connects.insert(request_id);
        match wait {
            Some(wait) => {
                self.waits.insert(request_id, wait);
            }
            None => self.connecting += 1,
        }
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

    /// Waits for whatever comes next: one of the guest's messages, what the host's Bluetooth
    /// reports, or a wake. Returns what the guest is to be told.
    fn wait_for_anything(&mut self) -> Vec<Body> {
        let mut out = Vec::new();
        if let Ok(inner) = self.rx.recv() {
            self.took(inner, &mut out);
        }
        out.extend(self.take());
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
                if off
                    && (!self.links.is_empty()
                        || !self.waits.is_empty()
                        || self.server.is_some()
                        || !self.wanted_sets.is_empty())
                {
                    out.extend(self.let_go_of_stack(true));
                }
                out.push(Body::HostBluetoothAdapter(state.to_control()));
                out.extend(then);
            }
            Inner::Connected(generation, link, pending, result) => {
                if generation != current {
                    return;
                }
                if !pending.waited {
                    self.connecting = self.connecting.saturating_sub(1);
                }
                self.connects.remove(&pending.request_id);
                let wait = self.waits.remove(&pending.request_id);
                let cancelled = self.cancelled.remove(&pending.request_id)
                    || wait.is_some_and(|w| w.cancelled());
                if cancelled {
                    // The stack no longer waits: a connection made anyway is let go.
                    out.push(Body::BluetoothConnected(control::BluetoothConnected {
                        request_id: pending.request_id,
                        outcome: control::BluetoothOutcome::Failed as i32,
                        detail: "Android no longer waited for the connection".into(),
                        ..Default::default()
                    }));
                    return;
                }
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
            Inner::Served(generation, number, result) => {
                let current_one = generation == current && number == self.serve_number;
                match result {
                    Some(Ok(server)) if current_one => {
                        self.server = Some(Arc::from(server));
                        (self.log)("bluetooth: the database Android serves is published");
                    }
                    Some(Ok(server)) => {
                        // A database the guest replaced meanwhile.
                        self.on_peripheral_thread(Box::new(move || drop(server)));
                    }
                    Some(Err(why)) if current_one => {
                        (self.log)(&format!(
                            "bluetooth: the database Android serves could not be published: {why}"
                        ));
                    }
                    _ => {}
                }
            }
            Inner::Advertising(generation, set, number, result) => {
                let wanted = generation == current
                    && self
                        .wanted_sets
                        .get(&set)
                        .is_some_and(|w| w.number == number);
                match result {
                    Ok(advertiser) if wanted => {
                        self.advertisers.insert(set, advertiser);
                    }
                    Ok(advertiser) => {
                        self.on_peripheral_thread(Box::new(move || drop(advertiser)));
                    }
                    Err(why) => {
                        if wanted {
                            (self.log)(&format!(
                                "bluetooth: advertising set {set} did not start: {why}"
                            ));
                        }
                    }
                }
            }
            Inner::Server(generation, event) => match event {
                ServerEvent::Request(request) => {
                    if generation != current {
                        (request.respond)(Err(ATT_UNLIKELY_ERROR));
                        return;
                    }
                    out.extend(self.central_request(request));
                }
                ServerEvent::Gone(central) => {
                    if generation == current && self.server.is_some() {
                        out.push(Body::BluetoothCentralGone(control::BluetoothCentralGone {
                            central: central & 0xffff_ffff_ffff,
                        }));
                    }
                }
            },
            Inner::Guest(body) => out.extend(self.from_guest(*body)),
            Inner::GuestGone(why) => self.guest_gone = Some(why),
            Inner::Wake => self.woken = true,
        }
    }
}

impl Drop for BluetoothBridge {
    fn drop(&mut self) {
        self.let_go_of_stack(false);
        self.host = None;
    }
}

/// A thread that runs the jobs it is given, in order, until the sender is dropped.
fn worker(name: String) -> Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    let _ = thread::Builder::new().name(name).spawn(move || {
        while let Ok(job) = rx.recv() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        }
    });
    tx
}

/// A connection's thread: it runs the jobs it is given, in order, until the sender is dropped.
fn link_worker(link: u32) -> Sender<Job> {
    worker(format!("dsa-bluetooth-link-{link}"))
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
/// How long the server waits before it connects again, when the service was not there.
const RETRY: Duration = Duration::from_secs(2);

/// Wakes [`serve`] at once, wherever it waits, so it sees its stop flag: the window manager
/// calls it when it stops.
#[derive(Clone, Default)]
pub struct Waker {
    state: Arc<(Mutex<WakerState>, Condvar)>,
}

#[derive(Default)]
struct WakerState {
    woken: bool,
    inbox: Option<Sender<Inner>>,
}

impl Waker {
    pub fn new() -> Waker {
        Waker::default()
    }

    /// Wakes the loop; it stays awake from now on.
    pub fn wake(&self) {
        let (state, changed) = &*self.state;
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        state.woken = true;
        if let Some(inbox) = &state.inbox {
            let _ = inbox.send(Inner::Wake);
        }
        changed.notify_all();
    }

    fn woken(&self) -> bool {
        self.state.0.lock().unwrap_or_else(|e| e.into_inner()).woken
    }

    /// Where a wake goes while a bridge runs.
    fn deliver_to(&self, inbox: Option<Sender<Inner>>) {
        let mut state = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.woken {
            if let Some(inbox) = &inbox {
                let _ = inbox.send(Inner::Wake);
            }
        }
        state.inbox = inbox;
    }

    /// Sleeps `time`, or less once woken.
    fn sleep(&self, time: Duration) {
        let (state, changed) = &*self.state;
        let state = state.lock().unwrap_or_else(|e| e.into_inner());
        let _ = changed
            .wait_timeout_while(state, time, |state| !state.woken)
            .unwrap_or_else(|e| e.into_inner());
    }
}

/// Serves the Bluetooth of the caller's Android through the local API until `stop` is set
/// and `waker` woken, with the host's Bluetooth `make` makes while the Android uses it. A lost
/// connection lets go of the host's Bluetooth and is made again.
///
/// The guest's messages are read on a thread of their own and handed to the bridge's channel,
/// where what the host reports arrives too, so the loop sleeps until one of them says
/// something.
pub fn serve(
    connector: &mut dyn Connector,
    build: &str,
    make: Make,
    stop: &AtomicBool,
    waker: &Waker,
    log: Log,
) {
    let mut warned = false;
    while !stop.load(Ordering::Relaxed) && !waker.woken() {
        let stream = HostApiClient::connect(connector, build, CONNECT_TIMEOUT)
            .and_then(|client| client.serve_bluetooth());
        let mut stream = match stream {
            Ok(stream) => stream,
            Err(why) => {
                if !warned {
                    log(&format!("bluetooth: cannot serve Android yet: {why}"));
                    warned = true;
                }
                waker.sleep(RETRY);
                continue;
            }
        };
        warned = false;
        let Some(mut sender) = stream.sender() else {
            log("bluetooth: the service connection cannot be shared between two threads");
            waker.sleep(RETRY);
            continue;
        };
        let mut bridge = BluetoothBridge::new(Arc::clone(&make), Arc::clone(&log));
        let inbox = bridge.inbox();
        waker.deliver_to(Some(bridge.inbox()));
        let reader = thread::Builder::new()
            .name("dsa-bluetooth-guest".into())
            .spawn(move || loop {
                match stream.wait_next() {
                    Ok(envelope) => {
                        if let Some(body) = envelope.body {
                            if inbox.send(Inner::Guest(Box::new(body))).is_err() {
                                return;
                            }
                        }
                    }
                    Err(why) => {
                        let _ = inbox.send(Inner::GuestGone(why.to_string()));
                        return;
                    }
                }
            });
        if let Err(why) = reader {
            log(&format!(
                "bluetooth: could not start reading the service: {why}"
            ));
            waker.deliver_to(None);
            waker.sleep(RETRY);
            continue;
        }
        'connected: loop {
            let out = bridge.wait_for_anything();
            for body in out {
                let envelope = control::Envelope { body: Some(body) };
                if let Err(why) = sender.send(&envelope) {
                    log(&format!("bluetooth: the service connection ended: {why}"));
                    break 'connected;
                }
            }
            if let Some(why) = &bridge.guest_gone {
                log(&format!("bluetooth: the service connection ended: {why}"));
                break 'connected;
            }
            if bridge.woken {
                break 'connected;
            }
        }
        waker.deliver_to(None);
        drop(bridge);
        // The reader ends once the connection does.
        drop(sender);
        if !stop.load(Ordering::Relaxed) {
            waker.sleep(RETRY);
        }
    }
}
