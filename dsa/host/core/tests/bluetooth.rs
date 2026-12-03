//! The host's Bluetooth for the guest's apps: what the guest's Bluetooth HAL asks of the radio
//! is done by a fake host Bluetooth (paired devices, low energy advertisements, a GATT
//! database, an RFCOMM peer), and what the guest is told comes back as control messages. The
//! session's relay is tested the same way, with clients that come and go.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dsa_host_core::bluetooth::relay::{Relay, NOBODY};
use dsa_host_core::bluetooth::server::{BluetoothBridge, Log, Make};
use dsa_host_core::bluetooth::{
    assign_channels, gatt_table, AdapterState, Address, AddressType, ClassicDevice, EventSink,
    Failure, GattCharacteristic, GattLink, GattService, GattTarget, HandleTarget, HostBluetooth,
    HostDevice, HostEvent, LinkEvent, LinkSink, Outcome, Radio, RfcommService, RfcommStream,
    StreamEvent, StreamSink, Subscription, Transport, Uuid, CCCD,
};
use dsa_protocol::control::{self, envelope::Body};

const WAIT: Duration = Duration::from_secs(10);

const HEADPHONES: Address = 0x00_1a_7d_da_71_13;
const SENSOR: Address = 0xc4_7c_8d_6a_33_01;
const BATTERY_SERVICE: u16 = 0x180f;
const BATTERY_LEVEL: u16 = 0x2a19;
const SERIAL_PORT: u16 = 0x1101;

/// What the fake host Bluetooth was asked, and what it holds.
#[derive(Default)]
struct World {
    radio: Option<Radio>,
    alive: usize,
    made: usize,
    le_scans: usize,
    le_scanning: bool,
    connected: usize,
    writes: Vec<(GattTarget, Vec<u8>, bool)>,
    subscriptions: Vec<(usize, usize, Subscription)>,
    rfcomm_written: Vec<u8>,
    paired: Vec<Address>,
    link_sink: Option<LinkSink>,
    stream_sink: Option<StreamSink>,
    scan_sink: Option<EventSink>,
    watch_sink: Option<EventSink>,
}

#[derive(Clone, Default)]
struct Fake {
    world: Arc<Mutex<World>>,
}

impl Fake {
    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    fn make(&self) -> Make {
        let fake = self.clone();
        Arc::new(move || {
            let mut world = fake.world();
            world.made += 1;
            world.alive += 1;
            drop(world);
            Ok(Arc::new(Host { fake: fake.clone() }) as Arc<dyn HostBluetooth>)
        })
    }
}

struct Host {
    fake: Fake,
}

impl Drop for Host {
    fn drop(&mut self) {
        let mut world = self.fake.world();
        world.alive -= 1;
        world.le_scanning = false;
    }
}

fn battery_services() -> Vec<GattService> {
    vec![GattService {
        uuid: Uuid::from_short(BATTERY_SERVICE),
        primary: true,
        characteristics: vec![GattCharacteristic {
            uuid: Uuid::from_short(BATTERY_LEVEL),
            properties: 0x02 | 0x10,
            // The host's list may name the configuration descriptor; the table puts its own.
            descriptors: vec![CCCD, Uuid::from_short(0x2904)],
        }],
    }]
}

impl HostBluetooth for Host {
    fn adapter(&self) -> AdapterState {
        let world = self.fake.world();
        let radio = world.radio.unwrap_or(Radio::On);
        if radio != Radio::On {
            return AdapterState::unusable(radio, "turned off in the fake");
        }
        AdapterState {
            radio,
            address: 0x00_11_22_33_44_55,
            name: "DESK".into(),
            paired: vec![HostDevice {
                address: HEADPHONES,
                address_type: AddressType::Public,
                name: "Headphones".into(),
                class_of_device: 0x24_04_18,
                paired: true,
                connected: true,
                classic: true,
                le: false,
            }],
            detail: String::new(),
        }
    }
    fn watch(&self, events: EventSink) -> Result<(), String> {
        self.fake.world().watch_sink = Some(events);
        Ok(())
    }
    fn start_le_scan(&self, events: EventSink) -> Result<(), String> {
        let mut world = self.fake.world();
        world.le_scans += 1;
        world.le_scanning = true;
        world.scan_sink = Some(events);
        Ok(())
    }
    fn stop_le_scan(&self) {
        self.fake.world().le_scanning = false;
    }
    fn start_classic_scan(&self, _events: EventSink) -> Result<(), String> {
        Ok(())
    }
    fn stop_classic_scan(&self) {}
    fn connect_le(
        &self,
        address: Address,
        _address_type: AddressType,
        events: LinkSink,
    ) -> Result<Box<dyn GattLink>, Failure> {
        if address != SENSOR {
            return Err(Failure::new(Outcome::Unreachable, "no such device"));
        }
        let mut world = self.fake.world();
        world.connected += 1;
        world.link_sink = Some(events);
        Ok(Box::new(Gatt {
            fake: self.fake.clone(),
        }))
    }
    fn classic_device(&self, address: Address) -> Result<ClassicDevice, Failure> {
        if address != HEADPHONES {
            return Err(Failure::new(Outcome::NotFound, "no such device"));
        }
        Ok(ClassicDevice {
            name: "Headphones".into(),
            services: vec![RfcommService {
                uuid: Uuid::from_short(SERIAL_PORT),
                name: "Serial".into(),
                channel: 3,
            }],
        })
    }
    fn open_rfcomm(
        &self,
        _address: Address,
        service: &RfcommService,
        events: StreamSink,
    ) -> Result<Box<dyn RfcommStream>, Failure> {
        assert_eq!(service.uuid, Uuid::from_short(SERIAL_PORT));
        self.fake.world().stream_sink = Some(events);
        Ok(Box::new(Rfcomm {
            fake: self.fake.clone(),
        }))
    }
    fn pair(
        &self,
        address: Address,
        _address_type: AddressType,
        _transport: Transport,
    ) -> Result<(), Failure> {
        self.fake.world().paired.push(address);
        Ok(())
    }
    fn name(&self, address: Address) -> Result<String, Failure> {
        if address == HEADPHONES {
            Ok("Headphones".into())
        } else {
            Err(Failure::new(Outcome::NotFound, "unknown"))
        }
    }
}

struct Gatt {
    fake: Fake,
}

impl GattLink for Gatt {
    fn services(&self) -> Vec<GattService> {
        battery_services()
    }
    fn read(&self, target: GattTarget) -> Result<Vec<u8>, Failure> {
        match target {
            GattTarget::Characteristic {
                service: 0,
                characteristic: 0,
            } => Ok(vec![87]),
            _ => Err(Failure::att(0x02, "not readable")),
        }
    }
    fn write(&self, target: GattTarget, value: &[u8], with_response: bool) -> Result<(), Failure> {
        self.fake
            .world()
            .writes
            .push((target, value.to_vec(), with_response));
        Ok(())
    }
    fn subscribe(
        &self,
        service: usize,
        characteristic: usize,
        subscription: Subscription,
    ) -> Result<(), Failure> {
        self.fake
            .world()
            .subscriptions
            .push((service, characteristic, subscription));
        Ok(())
    }
}

struct Rfcomm {
    fake: Fake,
}

impl RfcommStream for Rfcomm {
    fn write(&self, data: &[u8]) -> Result<(), String> {
        self.fake.world().rfcomm_written.extend_from_slice(data);
        Ok(())
    }
}

fn quiet() -> Log {
    Arc::new(|_| {})
}

/// Runs `bridge` until `found` picks a message out of what it says, or fails after a while.
fn until<T>(
    bridge: &mut BluetoothBridge,
    seen: &mut VecDeque<Body>,
    found: impl Fn(&Body) -> Option<T>,
) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        while let Some(body) = seen.pop_front() {
            if let Some(it) = found(&body) {
                return it;
            }
        }
        assert!(Instant::now() < deadline, "the bridge never said it");
        seen.extend(bridge.wait(Duration::from_millis(20)));
    }
}

fn using(radio: bool, hal: bool) -> Body {
    Body::BluetoothUse(control::BluetoothUse { radio, hal })
}

fn adapter_of(body: &Body) -> Option<control::HostBluetoothAdapter> {
    match body {
        Body::HostBluetoothAdapter(adapter) => Some(adapter.clone()),
        _ => None,
    }
}

/// A bridge whose guest runs the stack, and the first adapter state it was told.
fn running(fake: &Fake) -> (BluetoothBridge, VecDeque<Body>) {
    let mut bridge = BluetoothBridge::new(fake.make(), quiet());
    let mut seen: VecDeque<Body> = bridge.from_guest(using(true, true)).into();
    let adapter = until(&mut bridge, &mut seen, adapter_of);
    assert_eq!(adapter.radio, control::BluetoothRadio::On as i32);
    (bridge, seen)
}

fn connect(
    bridge: &mut BluetoothBridge,
    seen: &mut VecDeque<Body>,
    address: Address,
    transport: control::BluetoothTransport,
) -> control::BluetoothConnected {
    seen.extend(
        bridge.from_guest(Body::BluetoothConnect(control::BluetoothConnect {
            request_id: 7,
            address,
            address_type: control::BluetoothAddressType::Public as i32,
            transport: transport as i32,
        })),
    );
    until(bridge, seen, |body| match body {
        Body::BluetoothConnected(c) if c.request_id == 7 => Some(c.clone()),
        _ => None,
    })
}

#[test]
fn fr26_bluetooth_gatt_table_numbers_the_database_the_same_way_each_time() {
    let table = gatt_table(&battery_services());
    let handles: Vec<(u32, i32)> = table
        .attributes
        .iter()
        .map(|a| (a.handle, a.kind))
        .collect();
    assert_eq!(
        handles,
        vec![
            (1, control::BluetoothGattKind::PrimaryService as i32),
            (2, control::BluetoothGattKind::Characteristic as i32),
            (4, control::BluetoothGattKind::Descriptor as i32),
            (5, control::BluetoothGattKind::Descriptor as i32),
        ]
    );
    // The service ends at its last descriptor; the value sits after its declaration.
    assert_eq!(table.attributes[0].end_handle, 5);
    assert_eq!(table.attributes[1].value_handle, 3);
    // One client configuration descriptor, the table's, right after the value.
    assert_eq!(table.attributes[2].uuid, CCCD.0.to_vec());
    assert_eq!(
        table.target(4),
        Some(HandleTarget::Configuration {
            service: 0,
            characteristic: 0
        })
    );
    assert_eq!(
        table.target(5),
        Some(HandleTarget::Value(GattTarget::Descriptor {
            service: 0,
            characteristic: 0,
            descriptor: 1
        }))
    );
    assert_eq!(table, gatt_table(&battery_services()));
}

#[test]
fn fr26_bluetooth_rfcomm_services_get_free_channels() {
    let service = |channel| RfcommService {
        uuid: Uuid::from_short(SERIAL_PORT),
        name: String::new(),
        channel,
    };
    let channels: Vec<u8> = assign_channels(&[service(3), service(3), service(0), service(31)])
        .iter()
        .map(|s| s.channel)
        .collect();
    assert_eq!(channels, vec![3, 1, 2, 4]);
}

#[test]
fn fr26_bluetooth_the_hosts_audio_profiles_get_no_channel() {
    let service = |short, channel| RfcommService {
        uuid: Uuid::from_short(short),
        name: String::new(),
        channel,
    };
    // A pair of headphones: hands-free and headset on the device's channels, and a serial port.
    let assigned = assign_channels(&[
        service(0x111E, 1),
        service(0x1108, 2),
        service(SERIAL_PORT, 0),
    ]);
    let channels: Vec<(u16, u8)> = assigned
        .iter()
        .map(|s| (s.uuid.short().unwrap(), s.channel))
        .collect();
    assert_eq!(channels, vec![(0x111E, 0), (0x1108, 0), (SERIAL_PORT, 1)]);
}

#[test]
fn fr26_bluetooth_uuids_read_and_print_as_hosts_do() {
    let uuid = Uuid::parse("{0000180F-0000-1000-8000-00805F9B34FB}").unwrap();
    assert_eq!(uuid, Uuid::from_short(BATTERY_SERVICE));
    assert_eq!(uuid.short(), Some(BATTERY_SERVICE));
    assert_eq!(uuid.text(), "0000180f-0000-1000-8000-00805f9b34fb");
    assert_eq!(Uuid::from_bytes(&[0x18, 0x0f]), Some(uuid));
}

#[test]
fn fr26_bluetooth_runs_on_the_host_only_while_the_guest_uses_it() {
    let fake = Fake::default();
    let mut bridge = BluetoothBridge::new(fake.make(), quiet());
    assert!(!bridge.running());
    assert_eq!(fake.world().made, 0);

    // An app that uses Bluetooth opens: the host watches its adapter and tells the guest.
    let mut seen: VecDeque<Body> = bridge.from_guest(using(true, false)).into();
    let adapter = until(&mut bridge, &mut seen, adapter_of);
    assert_eq!(adapter.radio, control::BluetoothRadio::On as i32);
    assert_eq!(adapter.paired.len(), 1);
    assert_eq!(adapter.paired[0].address, HEADPHONES);
    assert!(adapter.paired[0].connected);
    assert_eq!(fake.world().alive, 1);

    // The stack starts and scans; then it stops, and its scan stops with it.
    bridge.from_guest(using(true, true));
    bridge.from_guest(Body::BluetoothScan(control::BluetoothScan {
        le: true,
        classic: false,
    }));
    let deadline = Instant::now() + WAIT;
    while !fake.world().le_scanning {
        assert!(Instant::now() < deadline);
        bridge.wait(Duration::from_millis(10));
    }
    bridge.from_guest(using(true, false));
    let deadline = Instant::now() + WAIT;
    while fake.world().le_scanning {
        assert!(Instant::now() < deadline);
        bridge.wait(Duration::from_millis(10));
    }

    // The last app closes: nothing of the host's Bluetooth is left.
    bridge.from_guest(using(false, false));
    assert!(!bridge.running());
    let deadline = Instant::now() + WAIT;
    while fake.world().alive != 0 {
        assert!(Instant::now() < deadline, "the host's Bluetooth was kept");
        bridge.wait(Duration::from_millis(10));
    }
    assert_eq!(fake.world().made, 1);
}

#[test]
fn fr26_bluetooth_off_on_the_host_shows_as_off_and_requests_fail() {
    let fake = Fake::default();
    fake.world().radio = Some(Radio::Off);
    let mut bridge = BluetoothBridge::new(fake.make(), quiet());
    let mut seen: VecDeque<Body> = bridge.from_guest(using(true, true)).into();
    let adapter = until(&mut bridge, &mut seen, adapter_of);
    assert_eq!(adapter.radio, control::BluetoothRadio::Off as i32);
    assert!(adapter.paired.is_empty());
    let connected = connect(
        &mut bridge,
        &mut seen,
        SENSOR,
        control::BluetoothTransport::Le,
    );
    assert_eq!(
        connected.outcome,
        control::BluetoothOutcome::RadioOff as i32
    );
    assert_eq!(fake.world().connected, 0);
}

#[test]
fn fr26_bluetooth_absent_or_denied_on_the_host_is_a_state_not_a_crash() {
    let make: Make = Arc::new(|| Err(AdapterState::unusable(Radio::Denied, "privacy settings")));
    let mut bridge = BluetoothBridge::new(make, quiet());
    let mut seen: VecDeque<Body> = bridge.from_guest(using(true, true)).into();
    let adapter = until(&mut bridge, &mut seen, adapter_of);
    assert_eq!(adapter.radio, control::BluetoothRadio::Denied as i32);
    let connected = connect(
        &mut bridge,
        &mut seen,
        SENSOR,
        control::BluetoothTransport::Le,
    );
    assert_ne!(connected.outcome, control::BluetoothOutcome::Ok as i32);
}

#[test]
fn fr26_bluetooth_advertisements_reach_the_guest_while_it_scans() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    bridge.from_guest(Body::BluetoothScan(control::BluetoothScan {
        le: true,
        classic: false,
    }));
    let deadline = Instant::now() + WAIT;
    while fake.world().scan_sink.is_none() {
        assert!(Instant::now() < deadline);
        bridge.wait(Duration::from_millis(10));
    }
    let sink = fake.world().scan_sink.clone().unwrap();
    let data = vec![0x02, 0x01, 0x06, 0x03, 0x03, 0x0f, 0x18];
    sink(HostEvent::Advertisement {
        address: SENSOR,
        address_type: AddressType::Random,
        rssi: -60,
        data: data.clone(),
        scan_response: false,
        connectable: true,
    });
    let advertisement = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothAdvertisement(a) => Some(a.clone()),
        _ => None,
    });
    assert_eq!(advertisement.address, SENSOR);
    assert_eq!(
        advertisement.address_type,
        control::BluetoothAddressType::Random as i32
    );
    assert_eq!(advertisement.data, data);
    assert_eq!(advertisement.rssi, -60);
    // Too long for a legacy advertisement: dropped.
    sink(HostEvent::Advertisement {
        address: SENSOR,
        address_type: AddressType::Random,
        rssi: -60,
        data: vec![0; 32],
        scan_response: false,
        connectable: true,
    });
    bridge.from_guest(Body::BluetoothScan(control::BluetoothScan::default()));
    seen.extend(bridge.wait(Duration::from_millis(50)));
    assert!(!seen
        .iter()
        .any(|b| matches!(b, Body::BluetoothAdvertisement(_))));
}

#[test]
fn fr26_bluetooth_a_late_report_from_an_earlier_stacks_scan_is_dropped() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    let scan_le = Body::BluetoothScan(control::BluetoothScan {
        le: true,
        classic: false,
    });
    let wait_for_scan = |bridge: &mut BluetoothBridge| {
        let deadline = Instant::now() + WAIT;
        while fake.world().scan_sink.is_none() {
            assert!(Instant::now() < deadline);
            bridge.wait(Duration::from_millis(10));
        }
        fake.world().scan_sink.take().unwrap()
    };
    bridge.from_guest(scan_le.clone());
    let earlier = wait_for_scan(&mut bridge);
    // The stack stops and a new one starts and scans; the radio stays in use throughout.
    seen.extend(bridge.from_guest(using(true, false)));
    seen.extend(bridge.from_guest(using(true, true)));
    bridge.from_guest(scan_le);
    let later = wait_for_scan(&mut bridge);
    let advertisement = |rssi| HostEvent::Advertisement {
        address: SENSOR,
        address_type: AddressType::Random,
        rssi,
        data: vec![0x02, 0x01, 0x06],
        scan_response: false,
        connectable: true,
    };
    earlier(advertisement(-70));
    later(advertisement(-50));
    let first = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothAdvertisement(a) => Some(a.clone()),
        _ => None,
    });
    assert_eq!(
        first.rssi, -50,
        "the earlier scan's report reached the guest"
    );
    seen.extend(bridge.wait(Duration::from_millis(50)));
    assert!(!seen
        .iter()
        .any(|b| matches!(b, Body::BluetoothAdvertisement(_))));
}

#[test]
fn fr26_bluetooth_gatt_reads_writes_and_notifications_pass_through() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    let connected = connect(
        &mut bridge,
        &mut seen,
        SENSOR,
        control::BluetoothTransport::Le,
    );
    assert_eq!(connected.outcome, control::BluetoothOutcome::Ok as i32);
    assert_eq!(
        connected.attributes,
        gatt_table(&battery_services()).attributes
    );
    let link = connected.link;

    let result = |bridge: &mut BluetoothBridge, seen: &mut VecDeque<Body>, id: u32| {
        until(bridge, seen, |body| match body {
            Body::BluetoothGattResult(r) if r.request_id == id => Some(r.clone()),
            _ => None,
        })
    };

    // The battery level, read from the device.
    seen.extend(
        bridge.from_guest(Body::BluetoothGattRead(control::BluetoothGattRead {
            request_id: 1,
            link,
            handle: 3,
        })),
    );
    let read = result(&mut bridge, &mut seen, 1);
    assert_eq!(read.outcome, control::BluetoothOutcome::Ok as i32);
    assert_eq!(read.value, vec![87]);

    // A descriptor the device refuses: the device's ATT error comes back.
    seen.extend(
        bridge.from_guest(Body::BluetoothGattRead(control::BluetoothGattRead {
            request_id: 2,
            link,
            handle: 5,
        })),
    );
    let refused = result(&mut bridge, &mut seen, 2);
    assert_eq!(refused.outcome, control::BluetoothOutcome::Refused as i32);
    assert_eq!(refused.att_error, 0x02);

    // A write reaches the device as it was.
    seen.extend(
        bridge.from_guest(Body::BluetoothGattWrite(control::BluetoothGattWrite {
            request_id: 3,
            link,
            handle: 3,
            value: vec![1, 2, 3],
            with_response: true,
        })),
    );
    assert_eq!(
        result(&mut bridge, &mut seen, 3).outcome,
        control::BluetoothOutcome::Ok as i32
    );
    assert_eq!(
        fake.world().writes,
        vec![(
            GattTarget::Characteristic {
                service: 0,
                characteristic: 0
            },
            vec![1, 2, 3],
            true
        )]
    );

    // Notifications: off until the guest turns them on through the configuration descriptor.
    let sink = fake.world().link_sink.clone().unwrap();
    let notify = |level: u8| {
        sink(LinkEvent::Value {
            target: GattTarget::Characteristic {
                service: 0,
                characteristic: 0,
            },
            value: vec![level],
            indication: false,
        })
    };
    notify(50);
    seen.extend(bridge.wait(Duration::from_millis(50)));
    assert!(!seen
        .iter()
        .any(|b| matches!(b, Body::BluetoothGattValue(_))));
    // Indications the characteristic does not have are refused.
    seen.extend(
        bridge.from_guest(Body::BluetoothGattWrite(control::BluetoothGattWrite {
            request_id: 4,
            link,
            handle: 4,
            value: vec![2, 0],
            with_response: true,
        })),
    );
    assert_eq!(result(&mut bridge, &mut seen, 4).att_error, 0xfd);
    seen.extend(
        bridge.from_guest(Body::BluetoothGattWrite(control::BluetoothGattWrite {
            request_id: 5,
            link,
            handle: 4,
            value: vec![1, 0],
            with_response: true,
        })),
    );
    assert_eq!(
        result(&mut bridge, &mut seen, 5).outcome,
        control::BluetoothOutcome::Ok as i32
    );
    assert_eq!(
        fake.world().subscriptions,
        vec![(0, 0, Subscription::Notify)]
    );
    seen.extend(
        bridge.from_guest(Body::BluetoothGattRead(control::BluetoothGattRead {
            request_id: 6,
            link,
            handle: 4,
        })),
    );
    assert_eq!(result(&mut bridge, &mut seen, 6).value, vec![1, 0]);
    notify(51);
    let value = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothGattValue(v) => Some(v.clone()),
        _ => None,
    });
    assert_eq!((value.link, value.handle, value.value), (link, 3, vec![51]));

    // The device goes away.
    sink(LinkEvent::Lost("out of range".into()));
    let lost = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothLinkLost(l) => Some(l.clone()),
        _ => None,
    });
    assert_eq!(lost.link, link);
    assert_eq!(bridge.open(), (0, 0));
}

#[test]
fn fr26_bluetooth_rfcomm_bytes_pass_through_in_order() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    let connected = connect(
        &mut bridge,
        &mut seen,
        HEADPHONES,
        control::BluetoothTransport::Classic,
    );
    assert_eq!(connected.outcome, control::BluetoothOutcome::Ok as i32);
    assert_eq!(connected.name, "Headphones");
    assert_eq!(connected.services.len(), 1);
    assert_eq!(connected.services[0].channel, 3);
    assert_eq!(
        connected.services[0].uuid,
        Uuid::from_short(SERIAL_PORT).0.to_vec()
    );

    // No service on another channel.
    seen.extend(
        bridge.from_guest(Body::BluetoothRfcommOpen(control::BluetoothRfcommOpen {
            request_id: 8,
            link: connected.link,
            channel: 4,
        })),
    );
    let missing = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothRfcommOpened(o) if o.request_id == 8 => Some(o.clone()),
        _ => None,
    });
    assert_eq!(missing.outcome, control::BluetoothOutcome::NotFound as i32);

    seen.extend(
        bridge.from_guest(Body::BluetoothRfcommOpen(control::BluetoothRfcommOpen {
            request_id: 9,
            link: connected.link,
            channel: 3,
        })),
    );
    let opened = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothRfcommOpened(o) if o.request_id == 9 => Some(o.clone()),
        _ => None,
    });
    assert_eq!(opened.outcome, control::BluetoothOutcome::Ok as i32);
    for piece in [b"AT+".to_vec(), b"VERSION?\r".to_vec()] {
        bridge.from_guest(Body::BluetoothRfcommData(control::BluetoothRfcommData {
            stream: opened.stream,
            data: piece,
        }));
    }
    let deadline = Instant::now() + WAIT;
    while fake.world().rfcomm_written != b"AT+VERSION?\r" {
        assert!(
            Instant::now() < deadline,
            "the bytes did not arrive in order"
        );
        bridge.wait(Duration::from_millis(10));
    }
    // What the device sends comes back in pieces the control channel takes.
    let sink = fake.world().stream_sink.clone().unwrap();
    let long: Vec<u8> = (0..10_000u32).map(|i| i as u8).collect();
    sink(StreamEvent::Data(long.clone()));
    let mut got = Vec::new();
    while got.len() < long.len() {
        let piece = until(&mut bridge, &mut seen, |body| match body {
            Body::BluetoothRfcommData(d) => Some(d.clone()),
            _ => None,
        });
        assert_eq!(piece.stream, opened.stream);
        assert!(piece.data.len() <= 4096);
        got.extend(piece.data);
    }
    assert_eq!(got, long);
    sink(StreamEvent::Closed);
    let closed = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothRfcommClose(c) => Some(c.stream),
        _ => None,
    });
    assert_eq!(closed, opened.stream);
}

#[test]
fn fr26_bluetooth_pairing_tells_the_new_pairing_before_the_answer() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    seen.extend(
        bridge.from_guest(Body::BluetoothPair(control::BluetoothPair {
            request_id: 11,
            address: HEADPHONES,
            address_type: control::BluetoothAddressType::Public as i32,
            transport: control::BluetoothTransport::Classic as i32,
        })),
    );
    let order = until(&mut bridge, &mut seen, |body| match body {
        Body::HostBluetoothAdapter(_) => Some("adapter"),
        Body::BluetoothPaired(p) if p.request_id == 11 => {
            assert_eq!(p.outcome, control::BluetoothOutcome::Ok as i32);
            Some("paired")
        }
        _ => None,
    });
    assert_eq!(order, "adapter");
    until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothPaired(p) if p.request_id == 11 => Some(()),
        _ => None,
    });
    assert_eq!(fake.world().paired, vec![HEADPHONES]);
}

#[test]
fn fr26_bluetooth_stack_stop_lets_go_of_its_connections() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    connect(
        &mut bridge,
        &mut seen,
        SENSOR,
        control::BluetoothTransport::Le,
    );
    assert_eq!(bridge.open().0, 1);
    bridge.from_guest(using(true, false));
    assert_eq!(bridge.open(), (0, 0));
    // A request after the stack stopped fails; nothing is done on the host.
    let connected = connect(
        &mut bridge,
        &mut seen,
        SENSOR,
        control::BluetoothTransport::Le,
    );
    assert_ne!(connected.outcome, control::BluetoothOutcome::Ok as i32);
    assert_eq!(fake.world().connected, 1);
}

#[test]
fn nfr5_bluetooth_bad_requests_fail_alone() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    // A link the host never opened, a handle outside the table, a value too long.
    seen.extend(
        bridge.from_guest(Body::BluetoothGattRead(control::BluetoothGattRead {
            request_id: 1,
            link: 999,
            handle: 3,
        })),
    );
    let connected = connect(
        &mut bridge,
        &mut seen,
        SENSOR,
        control::BluetoothTransport::Le,
    );
    seen.extend(
        bridge.from_guest(Body::BluetoothGattRead(control::BluetoothGattRead {
            request_id: 2,
            link: connected.link,
            handle: 0xffff,
        })),
    );
    seen.extend(
        bridge.from_guest(Body::BluetoothGattWrite(control::BluetoothGattWrite {
            request_id: 3,
            link: connected.link,
            handle: 3,
            value: vec![0; 600],
            with_response: true,
        })),
    );
    seen.extend(
        bridge.from_guest(Body::BluetoothConnect(control::BluetoothConnect {
            request_id: 4,
            address: SENSOR,
            address_type: 0,
            transport: 0,
        })),
    );
    for id in 1..=3 {
        let result = until(&mut bridge, &mut seen, |body| match body {
            Body::BluetoothGattResult(r) if r.request_id == id => Some(r.clone()),
            _ => None,
        });
        assert_ne!(result.outcome, control::BluetoothOutcome::Ok as i32);
    }
    let no_transport = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothConnected(c) if c.request_id == 4 => Some(c.clone()),
        _ => None,
    });
    assert_eq!(
        no_transport.outcome,
        control::BluetoothOutcome::Failed as i32
    );
    assert!(bridge.running());
}

#[test]
fn fr26_bluetooth_relay_fails_requests_nobody_serves_and_says_there_is_no_radio() {
    let mut relay = Relay::new();
    let told = relay.from_guest(using(true, false));
    assert_eq!(told.len(), 1);
    let adapter = adapter_of(&told[0]).unwrap();
    assert_eq!(adapter.radio, control::BluetoothRadio::Absent as i32);
    assert_eq!(adapter.detail, NOBODY);
    let told = relay.from_guest(Body::BluetoothConnect(control::BluetoothConnect {
        request_id: 3,
        ..Default::default()
    }));
    match &told[..] {
        [Body::BluetoothConnected(c)] => {
            assert_eq!(c.request_id, 3);
            assert_eq!(c.outcome, control::BluetoothOutcome::RadioOff as i32);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn fr26_bluetooth_relay_starts_a_late_client_with_what_the_guest_uses() {
    let mut relay = Relay::new();
    relay.from_guest(using(true, true));
    let served = relay.serve();
    let first = served.requests.try_recv().unwrap();
    assert_eq!(first.body, Some(using(true, true)));
}

#[test]
fn fr26_bluetooth_relay_passes_answers_only_from_the_client_that_has_the_request() {
    let mut relay = Relay::new();
    let first = relay.serve();
    let second = relay.serve();
    relay.from_guest(using(true, true));
    relay.from_guest(Body::BluetoothConnect(control::BluetoothConnect {
        request_id: 5,
        ..Default::default()
    }));
    assert!(second.requests.try_recv().is_err());
    let answer = Body::BluetoothConnected(control::BluetoothConnected {
        request_id: 5,
        outcome: control::BluetoothOutcome::Ok as i32,
        link: 1,
        ..Default::default()
    });
    // The second client does not serve the guest; what it says is dropped.
    assert_eq!(relay.answer(second.id, answer.clone()), Ok(None));
    assert_eq!(
        relay.answer(first.id, answer.clone()),
        Ok(Some(answer.clone()))
    );
    // Answered once only.
    assert_eq!(relay.answer(first.id, answer), Ok(None));
    // A message only the guest sends is no answer.
    assert!(relay.answer(first.id, using(true, true)).is_err());
}

#[test]
fn nfr5_bluetooth_relay_tells_the_guest_what_a_client_that_goes_away_had() {
    let mut relay = Relay::new();
    let first = relay.serve();
    let second = relay.serve();
    relay.from_guest(using(true, true));
    relay.from_guest(Body::BluetoothConnect(control::BluetoothConnect {
        request_id: 1,
        ..Default::default()
    }));
    relay
        .answer(
            first.id,
            Body::BluetoothConnected(control::BluetoothConnected {
                request_id: 1,
                outcome: control::BluetoothOutcome::Ok as i32,
                link: 42,
                ..Default::default()
            }),
        )
        .unwrap();
    relay.from_guest(Body::BluetoothGattRead(control::BluetoothGattRead {
        request_id: 2,
        link: 42,
        handle: 3,
    }));
    let told = relay.server_gone(first.id);
    assert!(told.iter().any(|b| matches!(b, Body::BluetoothGattResult(r)
        if r.request_id == 2 && r.outcome == control::BluetoothOutcome::Failed as i32)));
    assert!(told
        .iter()
        .any(|b| matches!(b, Body::BluetoothLinkLost(l) if l.link == 42)));
    // The next client takes over from what the guest uses.
    let handed: Vec<_> = second.requests.try_iter().collect();
    assert_eq!(
        handed.last().and_then(|e| e.body.clone()),
        Some(using(true, true))
    );
}

#[test]
fn fr26_bluetooth_relay_tells_the_client_when_the_guest_goes_away() {
    let mut relay = Relay::new();
    let client = relay.serve();
    relay.from_guest(using(true, true));
    relay.guest_gone();
    let handed: Vec<_> = client.requests.try_iter().collect();
    assert_eq!(
        handed.last().and_then(|e| e.body.clone()),
        Some(using(false, false))
    );
    assert_eq!(relay.using(), control::BluetoothUse::default());
}

#[test]
fn fr26_bluetooth_many_requests_do_not_grow_the_host_without_bound() {
    let fake = Fake::default();
    let (mut bridge, _) = running(&fake);
    let calls = Arc::new(AtomicUsize::new(0));
    for id in 0..200 {
        let told = bridge.from_guest(Body::BluetoothNameRequest(control::BluetoothNameRequest {
            request_id: id,
            address: HEADPHONES,
        }));
        calls.fetch_add(told.len(), Ordering::SeqCst);
    }
    // Every request is answered, at once when too many run, or later by the host.
    let mut answered = calls.load(Ordering::SeqCst);
    let deadline = Instant::now() + WAIT;
    while answered < 200 {
        assert!(Instant::now() < deadline, "{answered} of 200 were answered");
        answered += bridge
            .wait(Duration::from_millis(10))
            .iter()
            .filter(|b| matches!(b, Body::BluetoothName(_)))
            .count();
    }
}

#[test]
fn fr26_bluetooth_rfcomm_channel_is_read_from_the_service_record() {
    use dsa_host_core::bluetooth::sdp_rfcomm_channel;
    // ((L2CAP), (RFCOMM, 5)): a serial port's protocol descriptor list.
    let list = [
        0x35, 0x0c, 0x35, 0x03, 0x19, 0x01, 0x00, 0x35, 0x05, 0x19, 0x00, 0x03, 0x08, 0x05,
    ];
    assert_eq!(sdp_rfcomm_channel(&list), Some(5));
    // The same with a 128-bit RFCOMM UUID.
    let mut long = vec![0x35, 0x1a, 0x35, 0x03, 0x19, 0x01, 0x00, 0x35, 0x13, 0x1c];
    long.extend_from_slice(&Uuid::from_short(0x0003).0);
    long.extend_from_slice(&[0x08, 0x0c]);
    assert_eq!(sdp_rfcomm_channel(&long), Some(12));
    // L2CAP only, a channel out of range, and a list cut short.
    assert_eq!(
        sdp_rfcomm_channel(&[0x35, 0x05, 0x35, 0x03, 0x19, 0x01, 0x00]),
        None
    );
    assert_eq!(
        sdp_rfcomm_channel(&[0x35, 0x07, 0x35, 0x05, 0x19, 0x00, 0x03, 0x08, 0x40]),
        None
    );
    assert_eq!(sdp_rfcomm_channel(&list[..9]), None);
}
