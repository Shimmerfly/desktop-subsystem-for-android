//! The session's side of Bluetooth: the guest's Bluetooth messages go to the first client in
//! the user's session that serves Bluetooth, and that client's messages go back to the guest.
//!
//! The relay remembers what the guest last said it uses, so a client that starts serving
//! later starts at once; which client has each request the guest waits on, so an answer from a
//! client that does not have it (late, or made up) is dropped; and which connections and
//! RFCOMM connections the guest has, so that when the client goes away the guest hears they
//! are lost. A request nobody serves fails at once, and a guest that wants the radio while
//! nobody serves it is told there is none, so the agent keeps Android's adapter off. Nothing a
//! client sends reaches the guest unless it is a message the host sends, of the right size.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::mpsc::{self, Receiver, Sender};

use dsa_protocol::control::{self, envelope::Body};

use super::{
    cut, is_host_message, AdapterState, Outcome, Radio, MAX_ADVERTISING_DATA, MAX_ATTRIBUTES,
    MAX_DETAIL, MAX_DEVICES, MAX_LINKS, MAX_NAME, MAX_PENDING, MAX_RFCOMM_PIECE, MAX_STREAMS,
    MAX_VALUE,
};

/// What the guest is told when no session of the user's is open to serve it.
pub const NOBODY: &str = "no desktop session of the user's is open to serve Bluetooth";
/// What the guest is told when the client that had a request went away.
pub const GONE: &str = "the desktop session that served Bluetooth went away";

/// The kinds of request the guest waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Kind {
    Connect,
    Gatt,
    Rfcomm,
    Pair,
    Name,
    Notify,
}

/// A client's watch of the guest's Bluetooth messages, from [`Relay::serve`].
pub struct Served {
    /// Names the client in [`Relay::answer`] and [`Relay::server_gone`].
    pub id: u64,
    /// The guest's messages for this client, each a whole control message.
    pub requests: Receiver<control::Envelope>,
}

/// Which client serves the guest's Bluetooth, what the guest uses, and what it has open.
#[derive(Default)]
pub struct Relay {
    servers: Vec<(u64, Sender<control::Envelope>)>,
    next_id: u64,
    /// What the guest last said it uses.
    using: control::BluetoothUse,
    pending: HashMap<(Kind, u32), u64>,
    /// The guest's connections and RFCOMM connections, as the serving client opened them.
    links: BTreeSet<u32>,
    streams: BTreeSet<u32>,
    /// The database the guest serves and the advertising sets it runs, as it last said, so a
    /// client that takes over serves and advertises them at once.
    served: Option<control::BluetoothServe>,
    advertising: BTreeMap<u32, control::BluetoothAdvertise>,
    /// The remote centrals the serving client said made requests and are still connected.
    centrals: BTreeSet<u64>,
}

/// The kind and number of a request that waits for an answer, if `body` is one.
fn waits(body: &Body) -> Option<(Kind, u32)> {
    match body {
        Body::BluetoothConnect(m) => Some((Kind::Connect, m.request_id)),
        Body::BluetoothGattRead(m) => Some((Kind::Gatt, m.request_id)),
        Body::BluetoothGattWrite(m) => Some((Kind::Gatt, m.request_id)),
        Body::BluetoothRfcommOpen(m) => Some((Kind::Rfcomm, m.request_id)),
        Body::BluetoothPair(m) => Some((Kind::Pair, m.request_id)),
        Body::BluetoothNameRequest(m) => Some((Kind::Name, m.request_id)),
        Body::BluetoothServerNotify(m) => Some((Kind::Notify, m.request_id)),
        _ => None,
    }
}

/// The answer that tells the guest its request `kind` `id` failed with `outcome`, for `why`.
pub fn failure(kind_of: &Body, outcome: Outcome, why: &str) -> Option<Body> {
    let (kind, id) = waits(kind_of)?;
    Some(failure_of(kind, id, outcome, why))
}

fn failure_of(kind: Kind, id: u32, outcome: Outcome, why: &str) -> Body {
    let outcome = outcome.to_control() as i32;
    let detail = cut(why, MAX_DETAIL);
    match kind {
        Kind::Connect => Body::BluetoothConnected(control::BluetoothConnected {
            request_id: id,
            outcome,
            detail,
            ..Default::default()
        }),
        Kind::Gatt => Body::BluetoothGattResult(control::BluetoothGattResult {
            request_id: id,
            outcome,
            ..Default::default()
        }),
        Kind::Rfcomm => Body::BluetoothRfcommOpened(control::BluetoothRfcommOpened {
            request_id: id,
            outcome,
            detail,
            ..Default::default()
        }),
        Kind::Pair => Body::BluetoothPaired(control::BluetoothPaired {
            request_id: id,
            outcome,
            detail,
        }),
        Kind::Name => Body::BluetoothName(control::BluetoothName {
            request_id: id,
            outcome,
            ..Default::default()
        }),
        Kind::Notify => Body::BluetoothServerNotified(control::BluetoothServerNotified {
            request_id: id,
            outcome,
        }),
    }
}

/// What the guest is told of a radio it cannot use because nobody serves it.
fn no_radio() -> Body {
    Body::HostBluetoothAdapter(AdapterState::unusable(Radio::Absent, NOBODY).to_control())
}

impl Relay {
    pub fn new() -> Relay {
        Relay::default()
    }

    /// What the guest last said it uses.
    pub fn using(&self) -> control::BluetoothUse {
        self.using
    }

    /// A new client's watch of the guest's Bluetooth. Messages go to the first client still
    /// watching, so this one gets them once those before it have gone. A client that is
    /// first is told at once what the guest uses now.
    pub fn serve(&mut self) -> Served {
        let (tx, rx) = mpsc::channel();
        self.next_id += 1;
        let first = self.servers.is_empty();
        if first && (self.using.radio || self.using.hal) {
            for body in self.what_the_guest_runs() {
                let _ = tx.send(control::Envelope { body: Some(body) });
            }
        }
        self.servers.push((self.next_id, tx));
        Served {
            id: self.next_id,
            requests: rx,
        }
    }

    /// Whether any client serves the guest now.
    pub fn served(&self) -> bool {
        !self.servers.is_empty()
    }

    /// What a client that starts serving is told first: what the guest uses, then the
    /// database it serves and the sets it advertises, in that order, so the host publishes the
    /// database before it advertises it.
    fn what_the_guest_runs(&self) -> Vec<Body> {
        let mut bodies = vec![Body::BluetoothUse(self.using)];
        if self.using.hal {
            if let Some(served) = &self.served {
                bodies.push(Body::BluetoothServe(served.clone()));
            }
            for advertise in self.advertising.values() {
                bodies.push(Body::BluetoothAdvertise(advertise.clone()));
            }
        }
        bodies
    }

    /// Hands `envelope` to the first client still there; its id, or `None` when none is. What
    /// the guest is to be told of a client found gone on the way goes to `told`.
    fn hand_first(&mut self, envelope: control::Envelope, told: &mut Vec<Body>) -> Option<u64> {
        while let Some((id, tx)) = self.servers.first() {
            let id = *id;
            if tx.send(envelope.clone()).is_ok() {
                return Some(id);
            }
            self.servers.remove(0);
            // The next one starts from what the guest uses now.
            told.extend(self.handover());
        }
        None
    }

    /// The first client went away: the guest loses what that client had open, and the next
    /// client, if any, is told what the guest uses. Returns what the guest is to be told.
    fn handover(&mut self) -> Vec<Body> {
        let mut lost = Vec::new();
        for link in std::mem::take(&mut self.links) {
            lost.push(Body::BluetoothLinkLost(control::BluetoothLinkLost {
                link,
                detail: GONE.into(),
            }));
        }
        for stream in std::mem::take(&mut self.streams) {
            lost.push(Body::BluetoothRfcommClose(control::BluetoothRfcommClose {
                stream,
            }));
        }
        for central in std::mem::take(&mut self.centrals) {
            lost.push(Body::BluetoothCentralGone(control::BluetoothCentralGone {
                central,
            }));
        }
        if self.using.radio || self.using.hal {
            let runs = self.what_the_guest_runs();
            let told = self.servers.first().is_some_and(|(_, tx)| {
                runs.into_iter()
                    .all(|body| tx.send(control::Envelope { body: Some(body) }).is_ok())
            });
            if !told && self.using.radio {
                lost.push(no_radio());
            }
        }
        lost
    }

    /// Takes a Bluetooth message of the guest's. Returns what the guest is to be told at once:
    /// the failure of a request nobody can serve, or that there is no radio.
    pub fn from_guest(&mut self, body: Body) -> Vec<Body> {
        let mut told = Vec::new();
        match &body {
            Body::BluetoothUse(using) => {
                self.using = *using;
                if !using.hal {
                    // The stack stopped: what it had open is gone with it.
                    self.links.clear();
                    self.streams.clear();
                    self.centrals.clear();
                    self.served = None;
                    self.advertising.clear();
                    self.pending.retain(|(kind, _), _| *kind == Kind::Pair);
                }
            }
            Body::BluetoothServe(serve) => {
                self.served = (!serve.attributes.is_empty()).then(|| serve.clone());
            }
            Body::BluetoothAdvertise(advertise) => {
                if advertise.on {
                    if self.advertising.len() < super::MAX_ADVERTISING_SETS as usize
                        || self.advertising.contains_key(&advertise.set)
                    {
                        self.advertising.insert(advertise.set, advertise.clone());
                    }
                } else {
                    self.advertising.remove(&advertise.set);
                }
            }
            // The guest closed it; the client hears it below.
            Body::BluetoothDisconnect(m) => {
                self.links.remove(&m.link);
            }
            Body::BluetoothRfcommClose(m) => {
                self.streams.remove(&m.stream);
            }
            _ => {}
        }
        let key = waits(&body);
        if let Some(key) = key {
            if self.pending.len() >= MAX_PENDING && !self.pending.contains_key(&key) {
                told.push(failure_of(
                    key.0,
                    key.1,
                    Outcome::Failed,
                    "too many Bluetooth requests are waiting",
                ));
                return told;
            }
        }
        let wants_radio = matches!(&body, Body::BluetoothUse(using) if using.radio);
        match self.hand_first(control::Envelope { body: Some(body) }, &mut told) {
            Some(server) => {
                if let Some(key) = key {
                    // A number used again replaces the request it named.
                    self.pending.insert(key, server);
                }
            }
            None => {
                if let Some((kind, id)) = key {
                    told.push(failure_of(kind, id, Outcome::RadioOff, NOBODY));
                }
                if wants_radio {
                    told.push(no_radio());
                }
            }
        }
        told
    }

    /// Takes a message from client `server`. Returns what to pass to the guest: `Ok(None)`
    /// when it is dropped (the request is over, the client does not have it, or the client
    /// does not serve the guest now), and an error when the client sent something the host
    /// never sends.
    pub fn answer(&mut self, server: u64, body: Body) -> Result<Option<Body>, String> {
        if !is_host_message(&body) {
            return Err(format!(
                "{} is not a message the host's Bluetooth sends",
                body_name(&body)
            ));
        }
        if self.servers.first().map(|(id, _)| *id) != Some(server) {
            return Ok(None);
        }
        let holds =
            |relay: &Relay, kind: Kind, id: u32| relay.pending.get(&(kind, id)) == Some(&server);
        let answer = match body {
            Body::HostBluetoothAdapter(mut adapter) => {
                adapter.paired.truncate(MAX_DEVICES);
                for device in &mut adapter.paired {
                    device.name = cut(&device.name, MAX_NAME);
                }
                adapter.name = cut(&adapter.name, MAX_NAME);
                adapter.detail = cut(&adapter.detail, MAX_DETAIL);
                Body::HostBluetoothAdapter(adapter)
            }
            Body::BluetoothAdvertisement(advertisement) => {
                if advertisement.data.len() > MAX_ADVERTISING_DATA || !self.using.hal {
                    return Ok(None);
                }
                Body::BluetoothAdvertisement(advertisement)
            }
            Body::BluetoothFound(mut found) => {
                if !self.using.hal {
                    return Ok(None);
                }
                if let Some(device) = &mut found.device {
                    device.name = cut(&device.name, MAX_NAME);
                }
                Body::BluetoothFound(found)
            }
            Body::BluetoothConnected(mut connected) => {
                if !holds(self, Kind::Connect, connected.request_id) {
                    return Ok(None);
                }
                self.pending.remove(&(Kind::Connect, connected.request_id));
                let ok = connected.outcome == control::BluetoothOutcome::Ok as i32;
                if ok && self.links.len() >= MAX_LINKS && !self.links.contains(&connected.link) {
                    connected = control::BluetoothConnected {
                        request_id: connected.request_id,
                        outcome: control::BluetoothOutcome::Failed as i32,
                        detail: "too many Bluetooth connections are open".into(),
                        ..Default::default()
                    };
                } else if ok {
                    self.links.insert(connected.link);
                }
                connected.name = cut(&connected.name, MAX_NAME);
                connected.detail = cut(&connected.detail, MAX_DETAIL);
                connected.services.truncate(MAX_DEVICES);
                for service in &mut connected.services {
                    service.name = cut(&service.name, MAX_NAME);
                }
                connected.attributes.truncate(MAX_ATTRIBUTES);
                Body::BluetoothConnected(connected)
            }
            Body::BluetoothLinkLost(mut lost) => {
                if !self.links.remove(&lost.link) {
                    return Ok(None);
                }
                lost.detail = cut(&lost.detail, MAX_DETAIL);
                Body::BluetoothLinkLost(lost)
            }
            Body::BluetoothGattResult(result) => {
                if !holds(self, Kind::Gatt, result.request_id) {
                    return Ok(None);
                }
                self.pending.remove(&(Kind::Gatt, result.request_id));
                if result.value.len() > MAX_VALUE {
                    return Err(format!("a GATT value of {} bytes", result.value.len()));
                }
                Body::BluetoothGattResult(result)
            }
            Body::BluetoothGattValue(value) => {
                if !self.links.contains(&value.link) {
                    return Ok(None);
                }
                if value.value.len() > MAX_VALUE {
                    return Err(format!("a GATT value of {} bytes", value.value.len()));
                }
                Body::BluetoothGattValue(value)
            }
            Body::BluetoothRfcommOpened(mut opened) => {
                if !holds(self, Kind::Rfcomm, opened.request_id) {
                    return Ok(None);
                }
                self.pending.remove(&(Kind::Rfcomm, opened.request_id));
                let ok = opened.outcome == control::BluetoothOutcome::Ok as i32;
                if ok && self.streams.len() >= MAX_STREAMS && !self.streams.contains(&opened.stream)
                {
                    opened = control::BluetoothRfcommOpened {
                        request_id: opened.request_id,
                        outcome: control::BluetoothOutcome::Failed as i32,
                        detail: "too many RFCOMM connections are open".into(),
                        ..Default::default()
                    };
                } else if ok {
                    self.streams.insert(opened.stream);
                }
                opened.detail = cut(&opened.detail, MAX_DETAIL);
                Body::BluetoothRfcommOpened(opened)
            }
            Body::BluetoothRfcommData(data) => {
                if !self.streams.contains(&data.stream) {
                    return Ok(None);
                }
                if data.data.len() > MAX_RFCOMM_PIECE {
                    return Err(format!("{} bytes of RFCOMM data at once", data.data.len()));
                }
                Body::BluetoothRfcommData(data)
            }
            Body::BluetoothRfcommClose(close) => {
                if !self.streams.remove(&close.stream) {
                    return Ok(None);
                }
                Body::BluetoothRfcommClose(close)
            }
            Body::BluetoothPaired(mut paired) => {
                if !holds(self, Kind::Pair, paired.request_id) {
                    return Ok(None);
                }
                self.pending.remove(&(Kind::Pair, paired.request_id));
                paired.detail = cut(&paired.detail, MAX_DETAIL);
                Body::BluetoothPaired(paired)
            }
            Body::BluetoothName(mut name) => {
                if !holds(self, Kind::Name, name.request_id) {
                    return Ok(None);
                }
                self.pending.remove(&(Kind::Name, name.request_id));
                name.name = cut(&name.name, MAX_NAME);
                Body::BluetoothName(name)
            }
            Body::BluetoothCentralRequest(request) => {
                if !self.using.hal {
                    return Ok(None);
                }
                if request.value.len() > MAX_VALUE {
                    return Err(format!(
                        "a central's value of {} bytes",
                        request.value.len()
                    ));
                }
                let central = request.central & 0xffff_ffff_ffff;
                if !self.centrals.contains(&central) && self.centrals.len() >= MAX_LINKS {
                    return Ok(None);
                }
                self.centrals.insert(central);
                Body::BluetoothCentralRequest(control::BluetoothCentralRequest {
                    central,
                    ..request
                })
            }
            Body::BluetoothCentralGone(gone) => {
                if !self.centrals.remove(&(gone.central & 0xffff_ffff_ffff)) {
                    return Ok(None);
                }
                Body::BluetoothCentralGone(gone)
            }
            Body::BluetoothServerNotified(notified) => {
                if !holds(self, Kind::Notify, notified.request_id) {
                    return Ok(None);
                }
                self.pending.remove(&(Kind::Notify, notified.request_id));
                Body::BluetoothServerNotified(notified)
            }
            other => {
                return Err(format!(
                    "{} is not a message the host's Bluetooth sends",
                    body_name(&other)
                ))
            }
        };
        Ok(Some(answer))
    }

    /// Client `server` went away. Returns what the guest is to be told: the failure of each
    /// request it had not answered, and, when it was the one serving, that the connections it
    /// had are lost (and that there is no radio, when no other client takes over).
    pub fn server_gone(&mut self, server: u64) -> Vec<Body> {
        let was_first = self.servers.first().map(|(id, _)| *id) == Some(server);
        self.servers.retain(|(id, _)| *id != server);
        let mut lost: Vec<(Kind, u32)> = self
            .pending
            .iter()
            .filter(|(_, holder)| **holder == server)
            .map(|(key, _)| *key)
            .collect();
        lost.sort();
        let mut told = Vec::new();
        for (kind, id) in lost {
            self.pending.remove(&(kind, id));
            told.push(failure_of(kind, id, Outcome::Failed, GONE));
        }
        if was_first {
            told.extend(self.handover());
        }
        told
    }

    /// The guest's connection ended: the client stops what it did for it, and nothing it asked
    /// is answered any more.
    pub fn guest_gone(&mut self) {
        self.pending.clear();
        self.links.clear();
        self.streams.clear();
        self.centrals.clear();
        self.served = None;
        self.advertising.clear();
        if self.using.radio || self.using.hal {
            self.using = control::BluetoothUse::default();
            if let Some((_, tx)) = self.servers.first() {
                let _ = tx.send(control::Envelope {
                    body: Some(Body::BluetoothUse(self.using)),
                });
            }
        }
    }
}

/// A message's name, for the logs.
fn body_name(body: &Body) -> String {
    let text = format!("{body:?}");
    text.split('(').next().unwrap_or("a message").to_string()
}
