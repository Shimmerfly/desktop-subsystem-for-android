//! The host's Bluetooth, lent to the apps in the guest.
//!
//! The guest's Bluetooth HAL is a virtual controller: it answers Android's Bluetooth stack
//! itself, and turns what the stack asks of the radio into control messages (scan, connect,
//! read and write a GATT attribute, open an RFCOMM connection, pair, look up a name). They
//! reach the session over the control channel, and the session hands them to the first
//! client in the user's session that serves Bluetooth ([`relay`]). That client does them with
//! the host's Bluetooth through a [`HostBluetooth`] the platform supplies ([`server`]). The
//! host's adapter is never handed to the guest, so the host and its other Bluetooth devices
//! keep it.
//!
//! The rules that do not depend on the host live here, once, for every platform:
//!
//! - Nothing of the host's Bluetooth runs while the guest does not use it. The guest says so
//!   with `BluetoothUse`: the agent while an app uses Bluetooth, with a window open or without
//!   one (the host then watches its adapter and its paired devices), the HAL while Android's
//!   stack runs (the host
//!   then serves its requests). The [`HostBluetooth`] is made when use starts and dropped when
//!   it ends, which stops every scan, connection and watch it had.
//! - A radio that is off, absent or denied is a state the guest is told, never an error: the
//!   agent then keeps Android's adapter off, and a request that comes anyway fails with
//!   `BLUETOOTH_OUTCOME_RADIO_OFF`.
//! - A device's GATT database is numbered here ([`gatt_table`]), the same way each time, so
//!   the handles Android caches for a bonded device stay right. The client configuration
//!   descriptor of a characteristic that notifies or indicates is always there, and writing it
//!   subscribes on the host, whose Bluetooth keeps the real descriptor itself.
//! - Every message from the guest is checked, and a bad one fails that request only; nothing
//!   the guest sends takes the host down.
//! - Apps play the low energy peripheral role too. The stack's GATT server database comes as
//!   the stack numbered it, and is checked and grouped here ([`served_database`]); the host
//!   publishes it and advertises each of the stack's advertising sets ([`Advertisement`]),
//!   and every request a remote central makes of it goes back to the stack, which answers it
//!   ([`CentralRequest`]).
//! - A connection the stack waits for (a device it reconnects to by itself) waits on the
//!   host's own reconnection event ([`Wait`]), never on retries, until the stack cancels it.
//!
//! Nothing here names a host operating system API.

pub mod relay;
pub mod server;

use std::sync::{Arc, Condvar, Mutex};

use dsa_protocol::control;

/// The most connections the guest has open at once. Android's stack keeps a handful.
pub const MAX_LINKS: usize = 16;
/// The most RFCOMM connections open at once.
pub const MAX_STREAMS: usize = 16;
/// The most requests waiting for the host at once, over every kind.
pub const MAX_PENDING: usize = 256;
/// The longest attribute value ATT carries (512 octets).
pub const MAX_VALUE: usize = 512;
/// The longest advertising data a legacy advertisement carries.
pub const MAX_ADVERTISING_DATA: usize = 31;
/// The most bytes of RFCOMM data in one message. Longer reads are split.
pub const MAX_RFCOMM_PIECE: usize = 4096;
/// The most attributes of one GATT database the guest is given. ATT handles are 16 bits,
/// and no real device comes near this.
pub const MAX_ATTRIBUTES: usize = 4096;
/// The most paired devices, RFCOMM services or found devices in one message.
pub const MAX_DEVICES: usize = 256;
/// The longest device name, in bytes: the length of an HCI name.
pub const MAX_NAME: usize = 248;
/// The longest detail text.
pub const MAX_DETAIL: usize = 512;
/// The most advertising sets the guest runs at once, as a phone's controller offers.
pub const MAX_ADVERTISING_SETS: u32 = 16;
/// The most connections the guest waits for at once (devices the stack reconnects to by
/// itself). Each waits on the host's reconnection event.
pub const MAX_WAITS: usize = 8;
/// The most remote centrals' requests waiting for the guest's answer at once.
pub const MAX_CENTRAL_REQUESTS: usize = 64;

/// The GAP service (0x1800) and the GATT service (0x1801): the host serves its own, so the
/// guest's are never published.
pub const GAP_SERVICE: Uuid = Uuid::from_short(0x1800);
pub const GATT_SERVICE: Uuid = Uuid::from_short(0x1801);

/// The ATT error a request gets when the guest could not answer it ("unlikely error").
pub const ATT_UNLIKELY_ERROR: u8 = 0x0e;
/// The ATT error a request gets when too many wait ("insufficient resources").
pub const ATT_INSUFFICIENT_RESOURCES: u8 = 0x11;

/// The client characteristic configuration descriptor (0x2902).
pub const CCCD: Uuid = Uuid::from_short(0x2902);
/// A characteristic that notifies.
pub const PROPERTY_NOTIFY: u8 = 0x10;
/// A characteristic that indicates.
pub const PROPERTY_INDICATE: u8 = 0x20;

/// A 48-bit Bluetooth address, the first printed octet most significant.
pub type Address = u64;

/// A 128-bit UUID, in the order it is printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Uuid(pub [u8; 16]);

impl Uuid {
    /// The Bluetooth base UUID with a 16-bit value: 0000xxxx-0000-1000-8000-00805f9b34fb.
    pub const fn from_short(short: u16) -> Uuid {
        let [high, low] = short.to_be_bytes();
        Uuid([
            0x00, 0x00, high, low, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0x80, 0x5f, 0x9b,
            0x34, 0xfb,
        ])
    }

    /// The 16-bit value of a UUID on the Bluetooth base, if it is one.
    pub fn short(&self) -> Option<u16> {
        let base = Uuid::from_short(0).0;
        let same = self.0[..2] == base[..2] && self.0[4..] == base[4..];
        same.then(|| u16::from_be_bytes([self.0[2], self.0[3]]))
    }

    /// The UUID a message carries: 16 octets, or 2 for a short one.
    pub fn from_bytes(bytes: &[u8]) -> Option<Uuid> {
        match bytes.len() {
            16 => {
                let mut uuid = [0u8; 16];
                uuid.copy_from_slice(bytes);
                Some(Uuid(uuid))
            }
            2 => Some(Uuid::from_short(u16::from_be_bytes([bytes[0], bytes[1]]))),
            _ => None,
        }
    }

    /// The UUID as `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, as hosts print it.
    pub fn text(&self) -> String {
        let hex: String = self.0.iter().map(|b| format!("{b:02x}")).collect();
        format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        )
    }

    /// Reads a UUID printed as above; braces and case do not matter.
    pub fn parse(text: &str) -> Option<Uuid> {
        let hex: String = text
            .chars()
            .filter(|c| !matches!(c, '-' | '{' | '}'))
            .collect();
        if hex.len() != 32 {
            return None;
        }
        let mut uuid = [0u8; 16];
        for (i, byte) in uuid.iter_mut().enumerate() {
            *byte = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
        }
        Some(Uuid(uuid))
    }
}

/// How a device's address was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddressType {
    Public,
    Random,
}

impl AddressType {
    pub fn to_control(self) -> control::BluetoothAddressType {
        match self {
            AddressType::Public => control::BluetoothAddressType::Public,
            AddressType::Random => control::BluetoothAddressType::Random,
        }
    }

    /// The type a message names; a message that names none means a public address.
    pub fn from_control(value: i32) -> AddressType {
        match control::BluetoothAddressType::try_from(value) {
            Ok(control::BluetoothAddressType::Random) => AddressType::Random,
            _ => AddressType::Public,
        }
    }
}

/// BR/EDR or low energy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transport {
    Classic,
    Le,
}

impl Transport {
    pub fn from_control(value: i32) -> Option<Transport> {
        match control::BluetoothTransport::try_from(value) {
            Ok(control::BluetoothTransport::Classic) => Some(Transport::Classic),
            Ok(control::BluetoothTransport::Le) => Some(Transport::Le),
            _ => None,
        }
    }
}

/// The host's radio as the guest's apps are to see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Radio {
    On,
    /// The user turned Bluetooth off on the host.
    Off,
    /// The host has no Bluetooth adapter.
    Absent,
    /// The host's privacy settings keep DSA from Bluetooth.
    Denied,
}

impl Radio {
    pub fn to_control(self) -> control::BluetoothRadio {
        match self {
            Radio::On => control::BluetoothRadio::On,
            Radio::Off => control::BluetoothRadio::Off,
            Radio::Absent => control::BluetoothRadio::Absent,
            Radio::Denied => control::BluetoothRadio::Denied,
        }
    }

    /// In words, for the logs.
    pub fn describe(self) -> &'static str {
        match self {
            Radio::On => "on",
            Radio::Off => "turned off",
            Radio::Absent => "not there",
            Radio::Denied => "turned off for DSA in the privacy settings",
        }
    }
}

/// How a request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Outcome {
    Ok,
    NotFound,
    Unreachable,
    Refused,
    Failed,
    RadioOff,
}

impl Outcome {
    pub fn to_control(self) -> control::BluetoothOutcome {
        match self {
            Outcome::Ok => control::BluetoothOutcome::Ok,
            Outcome::NotFound => control::BluetoothOutcome::NotFound,
            Outcome::Unreachable => control::BluetoothOutcome::Unreachable,
            Outcome::Refused => control::BluetoothOutcome::Refused,
            Outcome::Failed => control::BluetoothOutcome::Failed,
            Outcome::RadioOff => control::BluetoothOutcome::RadioOff,
        }
    }
}

/// Why the host's Bluetooth could not do something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub outcome: Outcome,
    /// The ATT error the device answered a GATT request with, or 0.
    pub att_error: u8,
    /// In words, for the logs.
    pub detail: String,
}

impl Failure {
    pub fn new(outcome: Outcome, detail: impl Into<String>) -> Failure {
        Failure {
            outcome,
            att_error: 0,
            detail: detail.into(),
        }
    }

    /// A GATT request the device refused with ATT error `code`.
    pub fn att(code: u8, detail: impl Into<String>) -> Failure {
        Failure {
            outcome: Outcome::Refused,
            att_error: code,
            detail: detail.into(),
        }
    }
}

/// A device the host knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDevice {
    pub address: Address,
    pub address_type: AddressType,
    pub name: String,
    /// The Class of Device; 0 for a low energy device.
    pub class_of_device: u32,
    pub paired: bool,
    pub connected: bool,
    pub classic: bool,
    pub le: bool,
}

impl HostDevice {
    pub fn to_control(&self) -> control::HostBluetoothDevice {
        control::HostBluetoothDevice {
            address: self.address & 0xffff_ffff_ffff,
            address_type: self.address_type.to_control() as i32,
            name: cut(&self.name, MAX_NAME),
            class_of_device: self.class_of_device & 0xff_ffff,
            paired: self.paired,
            connected: self.connected,
            classic: self.classic,
            le: self.le,
        }
    }
}

/// The host's adapter and the devices paired with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterState {
    pub radio: Radio,
    pub address: Address,
    pub name: String,
    pub paired: Vec<HostDevice>,
    /// Why the radio is not on, in words for the logs.
    pub detail: String,
    /// The adapter can play the low energy peripheral role: advertise and serve GATT.
    pub peripheral: bool,
}

impl AdapterState {
    /// A radio the guest cannot use, and why.
    pub fn unusable(radio: Radio, detail: impl Into<String>) -> AdapterState {
        AdapterState {
            radio,
            address: 0,
            name: String::new(),
            paired: Vec::new(),
            detail: detail.into(),
            peripheral: false,
        }
    }

    pub fn to_control(&self) -> control::HostBluetoothAdapter {
        let on = self.radio == Radio::On;
        let mut paired: Vec<_> = if on {
            self.paired
                .iter()
                .take(MAX_DEVICES)
                .map(HostDevice::to_control)
                .collect()
        } else {
            Vec::new()
        };
        paired.sort_by_key(|device| device.address);
        paired.dedup_by_key(|device| device.address);
        control::HostBluetoothAdapter {
            radio: self.radio.to_control() as i32,
            address: if on {
                self.address & 0xffff_ffff_ffff
            } else {
                0
            },
            name: if on {
                cut(&self.name, MAX_NAME)
            } else {
                String::new()
            },
            paired,
            detail: cut(&self.detail, MAX_DETAIL),
            peripheral: on && self.peripheral,
        }
    }
}

/// An RFCOMM service of a BR/EDR device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RfcommService {
    pub uuid: Uuid,
    pub name: String,
    /// Its server channel when the host knows it (from the device's service record), or 0.
    pub channel: u8,
}

/// A BR/EDR device and its RFCOMM services, as the host looked them up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassicDevice {
    pub name: String,
    pub services: Vec<RfcommService>,
}

/// One GATT service of a device, as the host's Bluetooth lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GattService {
    pub uuid: Uuid,
    pub primary: bool,
    pub characteristics: Vec<GattCharacteristic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GattCharacteristic {
    pub uuid: Uuid,
    pub properties: u8,
    /// Its descriptors, in the order the host lists them. A client configuration descriptor
    /// among them is left out of the table: [`gatt_table`] puts its own in.
    pub descriptors: Vec<Uuid>,
}

/// An attribute whose value lives on the device, by its place in the host's lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GattTarget {
    Characteristic {
        service: usize,
        characteristic: usize,
    },
    Descriptor {
        service: usize,
        characteristic: usize,
        descriptor: usize,
    },
}

/// What a client configuration descriptor turns on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Subscription {
    Off,
    Notify,
    Indicate,
}

/// What an attribute handle of the guest's table is on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleTarget {
    /// A declaration (a service's or a characteristic's), which the guest answers itself.
    Declaration,
    /// A value on the device.
    Value(GattTarget),
    /// A characteristic's client configuration, kept by the host.
    Configuration {
        service: usize,
        characteristic: usize,
    },
}

/// The guest's numbering of a device's GATT database.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GattTable {
    pub attributes: Vec<control::BluetoothGattAttribute>,
    /// What each handle is, by handle.
    pub targets: std::collections::BTreeMap<u16, HandleTarget>,
}

impl GattTable {
    pub fn target(&self, handle: u32) -> Option<HandleTarget> {
        u16::try_from(handle)
            .ok()
            .and_then(|handle| self.targets.get(&handle).copied())
    }
}

/// Numbers a device's GATT database from handle 1: each service's declaration, then each of
/// its characteristics (declaration, value, then descriptors), with a client configuration
/// descriptor right after the value of each characteristic that notifies or indicates. The
/// same services give the same handles every time, so what Android caches for a bonded
/// device stays right. A database too large for [`MAX_ATTRIBUTES`] is cut at the last service
/// that fits whole.
pub fn gatt_table(services: &[GattService]) -> GattTable {
    let mut table = GattTable::default();
    let mut next: u32 = 1;
    for (s, service) in services.iter().enumerate() {
        let mut attributes = Vec::new();
        let mut targets = Vec::new();
        let start = next;
        let mut handle = next;
        let kind = if service.primary {
            control::BluetoothGattKind::PrimaryService
        } else {
            control::BluetoothGattKind::SecondaryService
        };
        let service_index = attributes.len();
        attributes.push(control::BluetoothGattAttribute {
            handle,
            kind: kind as i32,
            uuid: service.uuid.0.to_vec(),
            ..Default::default()
        });
        targets.push((handle, HandleTarget::Declaration));
        for (c, characteristic) in service.characteristics.iter().enumerate() {
            let declaration = handle + 1;
            let value = handle + 2;
            attributes.push(control::BluetoothGattAttribute {
                handle: declaration,
                kind: control::BluetoothGattKind::Characteristic as i32,
                uuid: characteristic.uuid.0.to_vec(),
                properties: u32::from(characteristic.properties),
                value_handle: value,
                ..Default::default()
            });
            targets.push((declaration, HandleTarget::Declaration));
            targets.push((
                value,
                HandleTarget::Value(GattTarget::Characteristic {
                    service: s,
                    characteristic: c,
                }),
            ));
            handle = value;
            if characteristic.properties & (PROPERTY_NOTIFY | PROPERTY_INDICATE) != 0 {
                handle += 1;
                attributes.push(control::BluetoothGattAttribute {
                    handle,
                    kind: control::BluetoothGattKind::Descriptor as i32,
                    uuid: CCCD.0.to_vec(),
                    ..Default::default()
                });
                targets.push((
                    handle,
                    HandleTarget::Configuration {
                        service: s,
                        characteristic: c,
                    },
                ));
            }
            for (d, descriptor) in characteristic.descriptors.iter().enumerate() {
                if *descriptor == CCCD {
                    continue;
                }
                handle += 1;
                attributes.push(control::BluetoothGattAttribute {
                    handle,
                    kind: control::BluetoothGattKind::Descriptor as i32,
                    uuid: descriptor.0.to_vec(),
                    ..Default::default()
                });
                targets.push((
                    handle,
                    HandleTarget::Value(GattTarget::Descriptor {
                        service: s,
                        characteristic: c,
                        descriptor: d,
                    }),
                ));
            }
        }
        attributes[service_index].end_handle = handle;
        let fits = handle <= 0xffff
            && table.attributes.len() + attributes.len() <= MAX_ATTRIBUTES
            && start <= 0xffff;
        if !fits {
            break;
        }
        table.attributes.extend(attributes);
        for (handle, target) in targets {
            table.targets.insert(handle as u16, target);
        }
        next = handle + 1;
    }
    table
}

/// The profiles the host's own audio stack holds a device by: headset and hands-free (both
/// sides), and A2DP and AVRCP (both sides). Their services are shown to the guest, so Android
/// knows the device for what it is, but without a channel, so Android's own profiles never
/// open them and take the device's audio from the host.
pub const HOST_AUDIO_PROFILES: [u16; 10] = [
    0x1108, 0x1112, 0x111E, 0x111F, 0x110A, 0x110B, 0x110C, 0x110D, 0x110E, 0x110F,
];

/// Whether a service is one of the host's audio profiles.
pub fn is_host_audio_profile(uuid: &Uuid) -> bool {
    uuid.short()
        .is_some_and(|short| HOST_AUDIO_PROFILES.contains(&short))
}

/// Gives every RFCOMM service a server channel: the one the host knows, when it is free and
/// valid, and otherwise the lowest free one. A service of the host's audio profiles keeps
/// channel 0, which the guest never opens. Services past the 30 channels RFCOMM has are left
/// out.
pub fn assign_channels(services: &[RfcommService]) -> Vec<RfcommService> {
    let mut used = [false; 31];
    let mut out: Vec<Option<RfcommService>> = Vec::new();
    for service in services.iter().take(MAX_DEVICES) {
        let channel = service.channel;
        if is_host_audio_profile(&service.uuid) {
            out.push(Some(RfcommService {
                channel: 0,
                ..service.clone()
            }));
        } else if (1..=30).contains(&channel) && !used[channel as usize] {
            used[channel as usize] = true;
            out.push(Some(service.clone()));
        } else {
            out.push(None);
        }
    }
    for (i, service) in services.iter().take(MAX_DEVICES).enumerate() {
        if out[i].is_some() {
            continue;
        }
        if let Some(free) = (1..=30u8).find(|c| !used[*c as usize]) {
            used[free as usize] = true;
            out[i] = Some(RfcommService {
                channel: free,
                ..service.clone()
            });
        }
    }
    out.into_iter().flatten().collect()
}

/// The RFCOMM server channel a service record names in its protocol descriptor list
/// (attribute 0x0004, as the record's raw data elements), if it names one: the unsigned
/// integer after the RFCOMM UUID (0x0003) in one of the list's protocols.
pub fn sdp_rfcomm_channel(list: &[u8]) -> Option<u8> {
    let (element, _) = sdp_element(list)?;
    rfcomm_in(&element, 0)
}

/// One SDP data element: its type and its value, or its children for a sequence. Only
/// unsigned integers, UUIDs and sequences matter for finding an RFCOMM channel, so every other
/// type is kept as `Other` without its value.
enum SdpElement {
    Uint(u64),
    Uuid(Uuid),
    Sequence(Vec<SdpElement>),
    Other,
}

/// Reads one data element from the front of `data`; the element and the bytes after it.
fn sdp_element(data: &[u8]) -> Option<(SdpElement, &[u8])> {
    let (&header, rest) = data.split_first()?;
    let kind = header >> 3;
    let (len, rest) = match header & 0x07 {
        size @ 0..=4 if kind != 0 => (1usize << size, rest),
        0 => (0, rest),
        5 => (usize::from(*rest.first()?), &rest[1..]),
        6 => (
            usize::from(u16::from_be_bytes([*rest.first()?, *rest.get(1)?])),
            rest.get(2..)?,
        ),
        7 => {
            let bytes: [u8; 4] = rest.get(..4)?.try_into().ok()?;
            (
                usize::try_from(u32::from_be_bytes(bytes)).ok()?,
                rest.get(4..)?,
            )
        }
        _ => return None,
    };
    let value = rest.get(..len)?;
    let after = &rest[len..];
    let element = match kind {
        1 if len <= 8 => SdpElement::Uint(value.iter().fold(0u64, |v, b| (v << 8) | u64::from(*b))),
        3 => match len {
            2 => SdpElement::Uuid(Uuid::from_short(u16::from_be_bytes([value[0], value[1]]))),
            4 if value[..2] == [0, 0] => {
                SdpElement::Uuid(Uuid::from_short(u16::from_be_bytes([value[2], value[3]])))
            }
            16 => SdpElement::Uuid(Uuid::from_bytes(value)?),
            _ => SdpElement::Other,
        },
        6 | 7 => {
            let mut children = Vec::new();
            let mut inner = value;
            while !inner.is_empty() {
                let (child, next) = sdp_element(inner)?;
                children.push(child);
                inner = next;
            }
            SdpElement::Sequence(children)
        }
        _ => SdpElement::Other,
    };
    Some((element, after))
}

fn rfcomm_in(element: &SdpElement, depth: usize) -> Option<u8> {
    let SdpElement::Sequence(children) = element else {
        return None;
    };
    if let [SdpElement::Uuid(uuid), SdpElement::Uint(channel), ..] = children.as_slice() {
        if *uuid == Uuid::from_short(0x0003) {
            return u8::try_from(*channel).ok().filter(|c| (1..=30).contains(c));
        }
    }
    if depth > 4 {
        return None;
    }
    children
        .iter()
        .find_map(|child| rfcomm_in(child, depth + 1))
}

/// The AD structures of advertising data (length, type, data, and so on), as each one's type
/// and data. A structure that runs past the end, and anything after a zero length, is left
/// out, as a scanner reads it.
pub fn ad_sections(data: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut sections = Vec::new();
    let mut rest = data;
    while let Some((&length, after)) = rest.split_first() {
        let length = usize::from(length);
        if length == 0 || after.len() < length {
            break;
        }
        sections.push((after[0], after[1..length].to_vec()));
        rest = &after[length..];
    }
    sections
}

/// The service UUIDs advertising data lists, complete or not, in 16, 32 or 128 bits.
pub fn advertised_services(sections: &[(u8, Vec<u8>)]) -> Vec<Uuid> {
    let mut uuids = Vec::new();
    for (kind, data) in sections {
        match kind {
            0x02 | 0x03 => {
                for pair in data.chunks_exact(2) {
                    uuids.push(Uuid::from_short(u16::from_le_bytes([pair[0], pair[1]])));
                }
            }
            0x04 | 0x05 => {
                for quad in data.chunks_exact(4) {
                    let mut uuid = Uuid::from_short(0);
                    uuid.0[..4].copy_from_slice(&[quad[3], quad[2], quad[1], quad[0]]);
                    uuids.push(uuid);
                }
            }
            0x06 | 0x07 => {
                for wide in data.chunks_exact(16) {
                    let mut uuid = [0u8; 16];
                    for (i, byte) in wide.iter().rev().enumerate() {
                        uuid[i] = *byte;
                    }
                    uuids.push(Uuid(uuid));
                }
            }
            _ => {}
        }
    }
    uuids
}

/// What one of the guest's advertising sets advertises: the data and the scan response as
/// the stack set them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Advertisement {
    pub connectable: bool,
    pub scannable: bool,
    pub data: Vec<u8>,
    pub scan_response: Vec<u8>,
}

impl Advertisement {
    /// The AD structures of the data and then of the scan response.
    pub fn sections(&self) -> Vec<(u8, Vec<u8>)> {
        let mut sections = ad_sections(&self.data);
        sections.extend(ad_sections(&self.scan_response));
        sections
    }
}

/// How a connection is protected: not known to be encrypted, encrypted with a key from a
/// pairing without protection from a man in the middle, or with a key from a pairing with it.
/// Each protects at least as much as the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum LinkSecurity {
    #[default]
    None,
    Encrypted,
    Authenticated,
}

impl LinkSecurity {
    pub fn to_control(self) -> control::BluetoothLinkSecurity {
        match self {
            LinkSecurity::None => control::BluetoothLinkSecurity::None,
            LinkSecurity::Encrypted => control::BluetoothLinkSecurity::Encrypted,
            LinkSecurity::Authenticated => control::BluetoothLinkSecurity::Authenticated,
        }
    }
}

/// The permissions Android's stack gives a served attribute, as BluetoothGattCharacteristic
/// and BluetoothGattDescriptor number them.
const PERMISSION_READ_ENCRYPTED: u16 = 0x0002;
const PERMISSION_READ_ENCRYPTED_MITM: u16 = 0x0004;
const PERMISSION_WRITE_ENCRYPTED: u16 = 0x0020;
const PERMISSION_WRITE_ENCRYPTED_MITM: u16 = 0x0040;
const PERMISSION_WRITE_SIGNED: u16 = 0x0080;
const PERMISSION_WRITE_SIGNED_MITM: u16 = 0x0100;

/// The protection Android's stack asks of a central's connection before it lets the central
/// read an attribute with `permissions`. The host's GATT server asks the central for the same,
/// so a request it passes on comes over a connection the stack would grant.
pub fn read_protection(permissions: u16) -> LinkSecurity {
    if permissions & PERMISSION_READ_ENCRYPTED_MITM != 0 {
        LinkSecurity::Authenticated
    } else if permissions & PERMISSION_READ_ENCRYPTED != 0 {
        LinkSecurity::Encrypted
    } else {
        LinkSecurity::None
    }
}

/// The protection the stack asks of a central's connection before it lets the central write
/// an attribute with `permissions`. A signed write is one the stack takes over a connection
/// encrypted with a key it keeps for the central, which is what the host can ask for: the
/// host passes every write on as a plain write.
pub fn write_protection(permissions: u16) -> LinkSecurity {
    if permissions & (PERMISSION_WRITE_ENCRYPTED_MITM | PERMISSION_WRITE_SIGNED_MITM) != 0 {
        LinkSecurity::Authenticated
    } else if permissions & (PERMISSION_WRITE_ENCRYPTED | PERMISSION_WRITE_SIGNED) != 0 {
        LinkSecurity::Encrypted
    } else {
        LinkSecurity::None
    }
}

/// What a central's connection has when the host's GATT server let one of its requests
/// through only over a connection with `required` protection, and the host keeps a key of
/// `bond` for that central (None when it keeps none). A connection that had to be encrypted
/// is encrypted with the only key the host keeps for the central, so it has that key's
/// protection; one that did not have to be is not known to be encrypted, and is reported so.
pub fn central_link_security(required: LinkSecurity, bond: Option<LinkSecurity>) -> LinkSecurity {
    if required == LinkSecurity::None {
        return LinkSecurity::None;
    }
    required.max(bond.unwrap_or(LinkSecurity::None))
}

/// A descriptor the guest serves, with the stack's handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedDescriptor {
    pub uuid: Uuid,
    pub handle: u16,
    /// The stack's permissions of it ([`read_protection`], [`write_protection`]).
    pub permissions: u16,
}

/// A characteristic the guest serves, with the stack's handles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedCharacteristic {
    pub uuid: Uuid,
    pub properties: u8,
    pub value_handle: u16,
    /// The stack's permissions of its value ([`read_protection`], [`write_protection`]).
    pub permissions: u16,
    /// Its client configuration descriptor's handle, when it has one. The host keeps the
    /// configuration itself and tells the guest of each central's subscription.
    pub configuration: Option<u16>,
    /// Its other descriptors.
    pub descriptors: Vec<ServedDescriptor>,
}

/// A service the guest serves, with the stack's handles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedService {
    pub uuid: Uuid,
    pub primary: bool,
    pub handle: u16,
    pub end_handle: u16,
    pub characteristics: Vec<ServedCharacteristic>,
}

/// The stack's GATT server database from the attributes the guest sent, in handle order:
/// each service with its characteristics and their descriptors. The GAP and GATT services are
/// left out, as the host has its own. A database that is not one (handles out of order or out
/// of their service, a characteristic outside any service, a descriptor outside any
/// characteristic) is refused whole, so the host never publishes half of one.
pub fn served_database(
    attributes: &[control::BluetoothGattAttribute],
) -> Result<Vec<ServedService>, String> {
    use control::BluetoothGattKind as Kind;
    if attributes.len() > MAX_ATTRIBUTES {
        return Err(format!("{} attributes", attributes.len()));
    }
    let mut services: Vec<ServedService> = Vec::new();
    let mut last = 0u32;
    for attribute in attributes {
        let handle = attribute.handle;
        if handle == 0 || handle > 0xffff || handle <= last {
            return Err(format!("handle {handle} is out of order"));
        }
        last = handle;
        let handle = handle as u16;
        let uuid = Uuid::from_bytes(&attribute.uuid)
            .ok_or_else(|| format!("handle {handle} has no UUID"))?;
        match Kind::try_from(attribute.kind) {
            Ok(Kind::PrimaryService) | Ok(Kind::SecondaryService) => {
                let end = attribute.end_handle;
                if end < u32::from(handle) || end > 0xffff {
                    return Err(format!("service {handle} ends before it starts"));
                }
                if let Some(before) = services.last() {
                    if before.end_handle >= handle {
                        return Err(format!("service {handle} is inside another"));
                    }
                }
                services.push(ServedService {
                    uuid,
                    primary: attribute.kind == Kind::PrimaryService as i32,
                    handle,
                    end_handle: end as u16,
                    characteristics: Vec::new(),
                });
            }
            Ok(Kind::Characteristic) => {
                let service = services
                    .last_mut()
                    .filter(|s| handle <= s.end_handle)
                    .ok_or_else(|| format!("characteristic {handle} is in no service"))?;
                let value = attribute.value_handle;
                if value <= u32::from(handle) || value > u32::from(service.end_handle) {
                    return Err(format!(
                        "characteristic {handle} has no value in its service"
                    ));
                }
                if let Some(before) = service.characteristics.last() {
                    if u32::from(before.value_handle) >= u32::from(handle) {
                        return Err(format!("characteristic {handle} overlaps another"));
                    }
                }
                last = value;
                service.characteristics.push(ServedCharacteristic {
                    uuid,
                    properties: (attribute.properties & 0xff) as u8,
                    value_handle: value as u16,
                    permissions: (attribute.permissions & 0xffff) as u16,
                    configuration: None,
                    descriptors: Vec::new(),
                });
            }
            Ok(Kind::Descriptor) => {
                let service = services
                    .last_mut()
                    .filter(|s| handle <= s.end_handle)
                    .ok_or_else(|| format!("descriptor {handle} is in no service"))?;
                let characteristic = service
                    .characteristics
                    .last_mut()
                    .ok_or_else(|| format!("descriptor {handle} has no characteristic"))?;
                if uuid == CCCD {
                    characteristic.configuration = Some(handle);
                } else {
                    characteristic.descriptors.push(ServedDescriptor {
                        uuid,
                        handle,
                        permissions: (attribute.permissions & 0xffff) as u16,
                    });
                }
            }
            _ => return Err(format!("handle {handle} is of no kind")),
        }
    }
    services.retain(|s| s.uuid != GAP_SERVICE && s.uuid != GATT_SERVICE);
    Ok(services)
}

/// What a remote central asks of an attribute the guest serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CentralAsk {
    Read {
        offset: u16,
    },
    /// A write; a long one comes in pieces, each at its offset.
    Write {
        value: Vec<u8>,
        offset: u16,
        with_response: bool,
    },
    /// The central turned a characteristic's notifications or indications on or off.
    Subscribe(Subscription),
}

/// Answers a central's request: the value read (empty for a write), or the ATT error the stack
/// answered with. Called once; a write without response is answered by nobody.
pub type Respond = Box<dyn FnOnce(Result<Vec<u8>, u8>) + Send>;

/// A remote central's request of the database the guest serves.
pub struct CentralRequest {
    pub central: Address,
    pub central_type: AddressType,
    /// The stack's handle: a characteristic's value, or a descriptor. For a subscription, the
    /// characteristic's value.
    pub handle: u16,
    pub ask: CentralAsk,
    /// The central's ATT MTU, as the host agreed it.
    pub mtu: u16,
    /// How the central's connection to the host is protected, as far as the host knows
    /// ([`central_link_security`]). The guest gives the stack's link the same protection.
    pub security: LinkSecurity,
    pub respond: Respond,
}

/// What the host's GATT server reports by itself.
pub enum ServerEvent {
    Request(CentralRequest),
    /// A central disconnected from the host.
    Gone(Address),
}

/// Where the host's GATT server hands what it reports. It may be called on any thread.
pub type ServerSink = Arc<dyn Fn(ServerEvent) + Send + Sync>;

/// The guest's GATT database, published on the host. Dropping it takes it down.
pub trait GattServer: Send + Sync {
    /// Notifies (or indicates) a characteristic's value to one central. Returns once the host
    /// sent it; an indication, once the central confirmed it.
    fn notify(
        &self,
        central: Address,
        value_handle: u16,
        value: &[u8],
        indication: bool,
    ) -> Result<(), Failure>;
}

/// One of the guest's advertising sets, advertised by the host. Dropping it stops it.
pub trait Advertiser: Send + Sync {}

/// The state of a wait for a device to come in reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitState {
    Waiting,
    Arrived,
    Cancelled,
}

/// A connection the stack waits for: the platform's reconnection event ends it with
/// [`Wait::arrive`], the stack's cancel with [`Wait::cancel`]. Nothing wakes while it waits.
#[derive(Clone)]
pub struct Wait {
    state: Arc<(Mutex<WaitState>, Condvar)>,
}

impl Default for Wait {
    fn default() -> Wait {
        Wait::new()
    }
}

impl Wait {
    pub fn new() -> Wait {
        Wait {
            state: Arc::new((Mutex::new(WaitState::Waiting), Condvar::new())),
        }
    }

    fn set(&self, to: WaitState) {
        let (state, changed) = &*self.state;
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        if *state == WaitState::Waiting {
            *state = to;
            changed.notify_all();
        }
    }

    /// The device came in reach.
    pub fn arrive(&self) {
        self.set(WaitState::Arrived);
    }

    /// The stack no longer waits.
    pub fn cancel(&self) {
        self.set(WaitState::Cancelled);
    }

    pub fn cancelled(&self) -> bool {
        *self.state.0.lock().unwrap_or_else(|e| e.into_inner()) == WaitState::Cancelled
    }

    /// Blocks until the device arrives (true) or the wait is cancelled (false).
    pub fn wait(&self) -> bool {
        let (state, changed) = &*self.state;
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        while *state == WaitState::Waiting {
            state = changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        *state == WaitState::Arrived
    }
}

/// What the host's Bluetooth reports by itself, as it happens.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    /// The adapter or the paired devices changed: the radio was turned on or off, a device was
    /// paired, unpaired, connected or disconnected.
    AdapterChanged,
    /// A low energy advertisement, while a low energy scan runs.
    Advertisement {
        address: Address,
        address_type: AddressType,
        rssi: i32,
        data: Vec<u8>,
        scan_response: bool,
        connectable: bool,
    },
    /// A BR/EDR device, while a BR/EDR scan runs.
    Found { device: HostDevice, rssi: i32 },
}

/// Where the host's Bluetooth hands what it reports. It may be called on any thread.
pub type EventSink = Arc<dyn Fn(HostEvent) + Send + Sync>;

/// What a connection reports by itself.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkEvent {
    /// A characteristic's value, notified or indicated.
    Value {
        target: GattTarget,
        value: Vec<u8>,
        indication: bool,
    },
    /// The device went away.
    Lost(String),
}

/// Where a connection hands what it reports. It may be called on any thread.
pub type LinkSink = Arc<dyn Fn(LinkEvent) + Send + Sync>;

/// What an RFCOMM connection reports by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    Data(Vec<u8>),
    Closed,
}

/// Where an RFCOMM connection hands what it reads. It may be called on any thread.
pub type StreamSink = Arc<dyn Fn(StreamEvent) + Send + Sync>;

/// A low energy connection and its GATT database on the host. Dropping it lets the device go.
pub trait GattLink: Send + Sync {
    /// The device's services, as the host found them when it connected.
    fn services(&self) -> Vec<GattService>;
    /// Reads a value from the device.
    fn read(&self, target: GattTarget) -> Result<Vec<u8>, Failure>;
    /// Writes a value to the device, with or without the device's answer.
    fn write(&self, target: GattTarget, value: &[u8], with_response: bool) -> Result<(), Failure>;
    /// Turns a characteristic's notifications or indications on or off on the device.
    fn subscribe(
        &self,
        service: usize,
        characteristic: usize,
        subscription: Subscription,
    ) -> Result<(), Failure>;
    /// Asks the host's Bluetooth for connection parameters near what the stack asked for. A
    /// host whose Bluetooth takes no such wish keeps its own, as this default does.
    fn prefer(&self, preference: LinkPreference) -> Result<(), Failure> {
        let _ = preference;
        Ok(())
    }
}

/// What an LE connection's parameters favour, as an app's `requestConnectionPriority` picks
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkPreference {
    /// Short intervals: high throughput, low latency.
    Throughput,
    Balanced,
    /// Long intervals: low power.
    Power,
}

impl LinkPreference {
    /// The preference the stack's parameters stand for: Android asks for at most 15 ms
    /// (12 steps of 1.25 ms) for high priority, and at least 100 ms (80 steps) for low power.
    pub fn of_interval(interval_max: u32) -> LinkPreference {
        match interval_max {
            0..=12 => LinkPreference::Throughput,
            80.. => LinkPreference::Power,
            _ => LinkPreference::Balanced,
        }
    }
}

/// An RFCOMM connection on the host. Dropping it closes it; nothing reaches its sink after.
pub trait RfcommStream: Send + Sync {
    /// Writes bytes, in order, waiting until the host has taken them.
    fn write(&self, data: &[u8]) -> Result<(), String>;
}

/// The host's Bluetooth, as the platform drives it. Each call may block; the server makes
/// them on threads of its own. It is made when the guest starts to use Bluetooth and dropped
/// when it stops, which must stop everything it runs.
pub trait HostBluetooth: Send + Sync {
    /// The adapter and the paired devices now.
    fn adapter(&self) -> AdapterState;
    /// Reports [`HostEvent::AdapterChanged`] to `events` from now on, until dropped.
    fn watch(&self, events: EventSink) -> Result<(), String>;
    /// Starts reporting the low energy advertisements the host hears.
    fn start_le_scan(&self, events: EventSink) -> Result<(), String>;
    fn stop_le_scan(&self);
    /// Starts reporting the BR/EDR devices the host finds.
    fn start_classic_scan(&self, events: EventSink) -> Result<(), String>;
    fn stop_classic_scan(&self);
    /// Connects to a low energy device and reads its GATT database. With `wait`, a device out
    /// of reach is waited for, from the host's own reconnection event, until it arrives or the
    /// wait is cancelled (then the call fails); without it, it fails at once.
    fn connect_le(
        &self,
        address: Address,
        address_type: AddressType,
        wait: Option<Wait>,
        events: LinkSink,
    ) -> Result<Box<dyn GattLink>, Failure>;
    /// Looks up a BR/EDR device and its RFCOMM services.
    fn classic_device(&self, address: Address) -> Result<ClassicDevice, Failure>;
    /// Opens an RFCOMM connection to a service of a BR/EDR device.
    fn open_rfcomm(
        &self,
        address: Address,
        service: &RfcommService,
        events: StreamSink,
    ) -> Result<Box<dyn RfcommStream>, Failure>;
    /// Pairs with a device, through the host's own prompt; at once when it is paired already.
    fn pair(
        &self,
        address: Address,
        address_type: AddressType,
        transport: Transport,
    ) -> Result<(), Failure>;
    /// The name of a BR/EDR device.
    fn name(&self, address: Address) -> Result<String, Failure>;
    /// Publishes the guest's GATT database, replacing what was published before. Remote
    /// centrals' requests of it go to `events`.
    fn serve(
        &self,
        services: &[ServedService],
        events: ServerSink,
    ) -> Result<Box<dyn GattServer>, String>;
    /// Advertises one of the guest's advertising sets, with the database last published when
    /// it is connectable.
    fn advertise(
        &self,
        set: u32,
        advertisement: &Advertisement,
    ) -> Result<Box<dyn Advertiser>, String>;
}

/// `text` cut to at most `max` bytes, on a character boundary.
pub fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// An address as it is printed, for the logs.
pub fn address_text(address: Address) -> String {
    let bytes = address.to_be_bytes();
    bytes[2..]
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Whether a message is one of the guest's Bluetooth messages, which the session hands to the
/// client that serves Bluetooth.
pub fn is_guest_message(body: &control::envelope::Body) -> bool {
    use control::envelope::Body;
    matches!(
        body,
        Body::BluetoothUse(_)
            | Body::BluetoothScan(_)
            | Body::BluetoothConnect(_)
            | Body::BluetoothConnectCancel(_)
            | Body::BluetoothDisconnect(_)
            | Body::BluetoothGattRead(_)
            | Body::BluetoothGattWrite(_)
            | Body::BluetoothRfcommOpen(_)
            | Body::BluetoothRfcommData(_)
            | Body::BluetoothRfcommClose(_)
            | Body::BluetoothPair(_)
            | Body::BluetoothNameRequest(_)
            | Body::BluetoothAdvertise(_)
            | Body::BluetoothServe(_)
            | Body::BluetoothCentralAnswer(_)
            | Body::BluetoothServerNotify(_)
            | Body::BluetoothLinkParameters(_)
    )
}

/// Whether a message is one the host's Bluetooth sends the guest.
pub fn is_host_message(body: &control::envelope::Body) -> bool {
    use control::envelope::Body;
    matches!(
        body,
        Body::HostBluetoothAdapter(_)
            | Body::BluetoothAdvertisement(_)
            | Body::BluetoothFound(_)
            | Body::BluetoothConnected(_)
            | Body::BluetoothLinkLost(_)
            | Body::BluetoothGattResult(_)
            | Body::BluetoothGattValue(_)
            | Body::BluetoothRfcommOpened(_)
            | Body::BluetoothRfcommData(_)
            | Body::BluetoothRfcommClose(_)
            | Body::BluetoothPaired(_)
            | Body::BluetoothName(_)
            | Body::BluetoothCentralRequest(_)
            | Body::BluetoothCentralGone(_)
            | Body::BluetoothServerNotified(_)
    )
}
