//! The host's Bluetooth for the guest's apps: what the guest's Bluetooth HAL asks of the radio
//! is done by a fake host Bluetooth (paired devices, low energy advertisements, a GATT
//! database, an RFCOMM peer), and what the guest is told comes back as control messages. The
//! session's relay is tested the same way, with clients that come and go.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dsa_host_core::bluetooth::relay::{Relay, NOBODY};
use dsa_host_core::bluetooth::server::{BluetoothBridge, Log, Make};
use dsa_host_core::bluetooth::LinkPreference;
use dsa_host_core::bluetooth::{
    ad_sections, advertised_services, assign_channels, gatt_table, served_database, AdapterState,
    Address, AddressType, Advertisement, Advertiser, CentralAsk, CentralRequest, ClassicDevice,
    EventSink, Failure, GattCharacteristic, GattLink, GattServer, GattService, GattTarget,
    HandleTarget, HostBluetooth, HostDevice, HostEvent, LinkEvent, LinkSink, Outcome, Radio,
    RfcommService, RfcommStream, ServedService, ServerEvent, ServerSink, StreamEvent, StreamSink,
    Subscription, Transport, Uuid, Wait, CCCD,
};
use dsa_host_core::bluetooth::{
    central_link_security, read_protection, write_protection, LinkSecurity,
};
use dsa_protocol::control::{self, envelope::Body};

const WAIT: Duration = Duration::from_secs(10);

const HEADPHONES: Address = 0x00_1a_7d_da_71_13;
const SENSOR: Address = 0xc4_7c_8d_6a_33_01;
const WATCH: Address = 0xd2_44_19_7a_0c_5e;
const PHONE: Address = 0x5a_10_22_33_44_55;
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
    waits: Vec<Wait>,
    served: Vec<ServedService>,
    servers: usize,
    server_sink: Option<ServerSink>,
    advertised: BTreeMap<u32, Advertisement>,
    notified: Vec<(Address, u16, Vec<u8>, bool)>,
    preferences: Vec<LinkPreference>,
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
            peripheral: true,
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
        wait: Option<Wait>,
        events: LinkSink,
    ) -> Result<Box<dyn GattLink>, Failure> {
        if address == WATCH {
            // Out of reach until the test brings it, which the host hears as its reconnection.
            let Some(wait) = wait else {
                return Err(Failure::new(Outcome::Unreachable, "out of reach"));
            };
            self.fake.world().waits.push(wait.clone());
            if !wait.wait() {
                return Err(Failure::new(Outcome::Failed, "the wait was cancelled"));
            }
            self.fake.world().link_sink = Some(events);
            return Ok(Box::new(Gatt {
                fake: self.fake.clone(),
            }));
        }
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
    fn serve(
        &self,
        services: &[ServedService],
        events: ServerSink,
    ) -> Result<Box<dyn GattServer>, String> {
        let mut world = self.fake.world();
        world.served = services.to_vec();
        world.server_sink = Some(events);
        world.servers += 1;
        Ok(Box::new(Server {
            fake: self.fake.clone(),
        }))
    }
    fn advertise(
        &self,
        set: u32,
        advertisement: &Advertisement,
    ) -> Result<Box<dyn Advertiser>, String> {
        let mut world = self.fake.world();
        // The database is up before an advertisement that offers it.
        if advertisement.connectable {
            assert!(
                world.servers > 0,
                "advertised before the database was published"
            );
        }
        world.advertised.insert(set, advertisement.clone());
        Ok(Box::new(Advertising {
            fake: self.fake.clone(),
            set,
        }))
    }
}

struct Server {
    fake: Fake,
}

impl GattServer for Server {
    fn notify(
        &self,
        central: Address,
        value_handle: u16,
        value: &[u8],
        indication: bool,
    ) -> Result<(), Failure> {
        self.fake
            .world()
            .notified
            .push((central, value_handle, value.to_vec(), indication));
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let mut world = self.fake.world();
        world.servers -= 1;
        world.served.clear();
    }
}

struct Advertising {
    fake: Fake,
    set: u32,
}

impl Advertiser for Advertising {}

impl Drop for Advertising {
    fn drop(&mut self) {
        self.fake.world().advertised.remove(&self.set);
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
    fn prefer(&self, preference: LinkPreference) -> Result<(), Failure> {
        self.fake.world().preferences.push(preference);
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
    Body::BluetoothUse(control::BluetoothUse {
        radio,
        hal,
        busy: false,
    })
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
            wait: false,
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
    fn gatt_result(id: u32) -> impl Fn(&Body) -> Option<control::BluetoothGattResult> {
        move |body| match body {
            Body::BluetoothGattResult(r) if r.request_id == id => Some(r.clone()),
            _ => None,
        }
    }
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
    // Its answer is taken before the connection is made: waiting for the connection passes
    // over, and lets go of, every other message the bridge says.
    let result = until(&mut bridge, &mut seen, gatt_result(1));
    assert_ne!(result.outcome, control::BluetoothOutcome::Ok as i32);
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
            wait: false,
        })),
    );
    for id in 2..=3 {
        let result = until(&mut bridge, &mut seen, gatt_result(id));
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

/// Runs `bridge` until the fake host's world is as `ready` wants, or fails after a while.
fn until_world(
    bridge: &mut BluetoothBridge,
    seen: &mut VecDeque<Body>,
    fake: &Fake,
    ready: impl Fn(&World) -> bool,
) {
    let deadline = Instant::now() + WAIT;
    while !ready(&fake.world()) {
        assert!(Instant::now() < deadline, "the host never got there");
        seen.extend(bridge.wait(Duration::from_millis(20)));
    }
}

fn attribute(
    handle: u32,
    kind: control::BluetoothGattKind,
    uuid: u16,
    properties: u32,
    end_handle: u32,
    value_handle: u32,
) -> control::BluetoothGattAttribute {
    control::BluetoothGattAttribute {
        handle,
        kind: kind as i32,
        uuid: Uuid::from_short(uuid).0.to_vec(),
        properties,
        end_handle,
        value_handle,
        permissions: 0,
    }
}

/// A heart rate service as Android's stack numbers it, after its own GAP service: the
/// measurement notifies (value 42, configuration 43), the control point is written (45).
fn heart_rate_database() -> Vec<control::BluetoothGattAttribute> {
    use control::BluetoothGattKind as Kind;
    vec![
        attribute(1, Kind::PrimaryService, 0x1800, 0, 3, 0),
        attribute(2, Kind::Characteristic, 0x2a00, 0x02, 0, 3),
        attribute(40, Kind::PrimaryService, 0x180d, 0, 45, 0),
        attribute(41, Kind::Characteristic, 0x2a37, 0x10, 0, 42),
        attribute(43, Kind::Descriptor, 0x2902, 0, 0, 0),
        attribute(44, Kind::Characteristic, 0x2a39, 0x08, 0, 45),
    ]
}

/// Asks the bridge as a remote central would, and returns the request the guest is given and
/// where the answer comes back.
fn central_asks(
    bridge: &mut BluetoothBridge,
    seen: &mut VecDeque<Body>,
    fake: &Fake,
    handle: u16,
    ask: CentralAsk,
) -> (
    control::BluetoothCentralRequest,
    std::sync::mpsc::Receiver<Result<Vec<u8>, u8>>,
) {
    let sink = fake
        .world()
        .server_sink
        .clone()
        .expect("the database is served");
    let (tx, rx) = std::sync::mpsc::channel();
    sink(ServerEvent::Request(CentralRequest {
        central: PHONE,
        central_type: AddressType::Public,
        handle,
        ask,
        mtu: 185,
        security: LinkSecurity::None,
        respond: Box::new(move |answer| {
            let _ = tx.send(answer);
        }),
    }));
    let request = until(bridge, seen, |body| match body {
        Body::BluetoothCentralRequest(request) => Some(request.clone()),
        _ => None,
    });
    (request, rx)
}

#[test]
fn fr26_bluetooth_a_gatt_server_is_published_without_advertising() {
    // An app opens a GATT server and adds a service, and advertises nothing: a central that is
    // connected already (a watch the phone connected to) still finds it, as on a phone.
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    seen.extend(
        bridge.from_guest(Body::BluetoothServe(control::BluetoothServe {
            attributes: heart_rate_database(),
        })),
    );
    until_world(&mut bridge, &mut seen, &fake, |world| {
        world.served.len() == 1
    });
    assert!(fake.world().advertised.is_empty());
    let (read, _answer) = central_asks(
        &mut bridge,
        &mut seen,
        &fake,
        42,
        CentralAsk::Read { offset: 0 },
    );
    assert_eq!((read.central, read.handle), (PHONE, 42));
    // The app closes its server: the database goes.
    seen.extend(
        bridge.from_guest(Body::BluetoothServe(control::BluetoothServe {
            attributes: Vec::new(),
        })),
    );
    until_world(&mut bridge, &mut seen, &fake, |world| {
        world.served.is_empty()
    });
}

#[test]
fn fr26_an_app_can_advertise_and_serve_gatt() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    seen.extend(
        bridge.from_guest(Body::BluetoothServe(control::BluetoothServe {
            attributes: heart_rate_database(),
        })),
    );
    // Flags, then the heart rate service's UUID.
    let data = vec![2, 0x01, 0x06, 3, 0x03, 0x0d, 0x18];
    seen.extend(
        bridge.from_guest(Body::BluetoothAdvertise(control::BluetoothAdvertise {
            on: true,
            connectable: true,
            scannable: true,
            data: data.clone(),
            scan_response: vec![5, 0x09, b'B', b'e', b'l', b't'],
            set: 1,
        })),
    );
    until_world(&mut bridge, &mut seen, &fake, |world| {
        world.advertised.contains_key(&1)
    });
    while bridge.peripheral_state() != (true, 1) {
        seen.extend(bridge.wait(Duration::from_millis(20)));
    }
    {
        let world = fake.world();
        // The same service the app added, with the stack's handles; the GAP service is the
        // host's own.
        assert_eq!(world.served.len(), 1);
        let service = &world.served[0];
        assert_eq!(service.uuid, Uuid::from_short(0x180d));
        assert_eq!(
            service
                .characteristics
                .iter()
                .map(|c| (c.value_handle, c.configuration))
                .collect::<Vec<_>>(),
            vec![(42, Some(43)), (45, None)]
        );
        let advertised = &world.advertised[&1];
        assert!(advertised.connectable);
        assert_eq!(advertised.data, data);
        assert_eq!(
            advertised_services(&advertised.sections()),
            vec![Uuid::from_short(0x180d)]
        );
    }

    // A central reads the measurement: the app's callback answers it.
    let (read, answer) = central_asks(
        &mut bridge,
        &mut seen,
        &fake,
        42,
        CentralAsk::Read { offset: 0 },
    );
    assert_eq!(read.kind, control::BluetoothCentralRequestKind::Read as i32);
    assert_eq!((read.central, read.handle, read.mtu), (PHONE, 42, 185));
    seen.extend(bridge.from_guest(Body::BluetoothCentralAnswer(
        control::BluetoothCentralAnswer {
            request_id: read.request_id,
            att_error: 0,
            value: vec![0x00, 72],
        },
    )));
    assert_eq!(answer.recv_timeout(WAIT).unwrap(), Ok(vec![0x00, 72]));

    // It writes the control point, and the app refuses with its own error.
    let (write, answer) = central_asks(
        &mut bridge,
        &mut seen,
        &fake,
        45,
        CentralAsk::Write {
            value: vec![1],
            offset: 0,
            with_response: true,
        },
    );
    assert_eq!(
        write.kind,
        control::BluetoothCentralRequestKind::Write as i32
    );
    assert_eq!(write.value, vec![1]);
    seen.extend(bridge.from_guest(Body::BluetoothCentralAnswer(
        control::BluetoothCentralAnswer {
            request_id: write.request_id,
            att_error: 0x80,
            value: Vec::new(),
        },
    )));
    assert_eq!(answer.recv_timeout(WAIT).unwrap(), Err(0x80));

    // A write without response is answered by nobody, and still reaches the app.
    let (command, answer) = central_asks(
        &mut bridge,
        &mut seen,
        &fake,
        45,
        CentralAsk::Write {
            value: vec![2],
            offset: 0,
            with_response: false,
        },
    );
    assert_eq!(
        command.kind,
        control::BluetoothCentralRequestKind::WriteWithoutResponse as i32
    );
    assert_eq!(answer.recv_timeout(WAIT).unwrap(), Ok(Vec::new()));

    // It subscribes, and the app notifies it.
    let (subscribe, _answer) = central_asks(
        &mut bridge,
        &mut seen,
        &fake,
        42,
        CentralAsk::Subscribe(Subscription::Notify),
    );
    assert_eq!(
        subscribe.kind,
        control::BluetoothCentralRequestKind::Subscribe as i32
    );
    assert_eq!(subscribe.subscription, 1);
    seen.extend(bridge.from_guest(Body::BluetoothServerNotify(
        control::BluetoothServerNotify {
            request_id: 9,
            central: PHONE,
            handle: 42,
            value: vec![0x00, 75],
            indication: false,
        },
    )));
    let notified = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothServerNotified(n) if n.request_id == 9 => Some(n.outcome),
        _ => None,
    });
    assert_eq!(notified, control::BluetoothOutcome::Ok as i32);
    assert_eq!(
        fake.world().notified,
        vec![(PHONE, 42, vec![0x00, 75], false)]
    );

    // The central leaves: the guest hears it.
    let sink = fake.world().server_sink.clone().unwrap();
    sink(ServerEvent::Gone(PHONE));
    until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothCentralGone(g) if g.central == PHONE => Some(()),
        _ => None,
    });

    // A request still waiting when the stack stops is answered, and nothing stays published.
    let (_read, answer) = central_asks(
        &mut bridge,
        &mut seen,
        &fake,
        42,
        CentralAsk::Read { offset: 0 },
    );
    seen.extend(bridge.from_guest(using(true, false)));
    assert!(answer.recv_timeout(WAIT).unwrap().is_err());
    until_world(&mut bridge, &mut seen, &fake, |world| {
        world.advertised.is_empty() && world.servers == 0
    });
}

#[test]
fn fr26_bluetooth_an_advertising_set_stops_alone() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    for set in [0, 1] {
        seen.extend(
            bridge.from_guest(Body::BluetoothAdvertise(control::BluetoothAdvertise {
                on: true,
                connectable: false,
                data: vec![4, 0xff, 0xe0, 0x00, set as u8],
                set,
                ..Default::default()
            })),
        );
    }
    until_world(&mut bridge, &mut seen, &fake, |world| {
        world.advertised.len() == 2
    });
    while bridge.peripheral_state().1 != 2 {
        seen.extend(bridge.wait(Duration::from_millis(20)));
    }
    seen.extend(
        bridge.from_guest(Body::BluetoothAdvertise(control::BluetoothAdvertise {
            on: false,
            set: 0,
            ..Default::default()
        })),
    );
    until_world(&mut bridge, &mut seen, &fake, |world| {
        world.advertised.keys().copied().collect::<Vec<_>>() == vec![1]
    });
    // Advertising data longer than a legacy advertisement carries is refused.
    seen.extend(
        bridge.from_guest(Body::BluetoothAdvertise(control::BluetoothAdvertise {
            on: true,
            data: vec![0; 40],
            set: 2,
            ..Default::default()
        })),
    );
    seen.extend(bridge.wait(Duration::from_millis(100)));
    assert!(!fake.world().advertised.contains_key(&2));
}

#[test]
fn fr26_bluetooth_a_connection_the_stack_waits_for_comes_when_the_device_does() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    let wait_for = |bridge: &mut BluetoothBridge, request_id: u32| {
        bridge.from_guest(Body::BluetoothConnect(control::BluetoothConnect {
            request_id,
            address: WATCH,
            address_type: control::BluetoothAddressType::Random as i32,
            transport: control::BluetoothTransport::Le as i32,
            wait: true,
        }))
    };
    seen.extend(wait_for(&mut bridge, 11));
    until_world(&mut bridge, &mut seen, &fake, |world| {
        world.waits.len() == 1
    });
    // Out of reach: nothing is answered, and nothing is tried again meanwhile.
    seen.extend(bridge.wait(Duration::from_millis(200)));
    assert!(!seen
        .iter()
        .any(|body| matches!(body, Body::BluetoothConnected(_))));
    assert_eq!(fake.world().waits.len(), 1);
    // The watch comes in reach: the connection is made.
    let wait = fake.world().waits[0].clone();
    wait.arrive();
    let connected = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothConnected(c) if c.request_id == 11 => Some(c.clone()),
        _ => None,
    });
    assert_eq!(connected.outcome, control::BluetoothOutcome::Ok as i32);

    // The stack stops waiting for another one: the request fails, and the wait ends.
    seen.extend(wait_for(&mut bridge, 12));
    until_world(&mut bridge, &mut seen, &fake, |world| {
        world.waits.len() == 2
    });
    seen.extend(bridge.from_guest(Body::BluetoothConnectCancel(
        control::BluetoothConnectCancel { request_id: 12 },
    )));
    let cancelled = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothConnected(c) if c.request_id == 12 => Some(c.outcome),
        _ => None,
    });
    assert_eq!(cancelled, control::BluetoothOutcome::Failed as i32);
    assert!(fake.world().waits[1].cancelled());
}

#[test]
fn fr26_bluetooth_the_served_database_is_checked_and_keeps_its_handles() {
    use control::BluetoothGattKind as Kind;
    let services = served_database(&heart_rate_database()).unwrap();
    assert_eq!(services.len(), 1);
    assert_eq!((services[0].handle, services[0].end_handle), (40, 45));
    // Out of order, or a characteristic outside any service: refused whole.
    let mut backwards = heart_rate_database();
    backwards.swap(3, 5);
    assert!(served_database(&backwards).is_err());
    let lost = vec![attribute(5, Kind::Characteristic, 0x2a37, 0x10, 0, 6)];
    assert!(served_database(&lost).is_err());
    let outside = vec![
        attribute(10, Kind::PrimaryService, 0x180d, 0, 11, 0),
        attribute(12, Kind::Characteristic, 0x2a37, 0x10, 0, 13),
    ];
    assert!(served_database(&outside).is_err());
    assert_eq!(served_database(&[]).unwrap(), Vec::<ServedService>::new());
}

#[test]
fn fr26_bluetooth_advertising_data_reads_as_scanners_read_it() {
    let wide = Uuid::parse("6e400001-b5a3-f393-e0a9-e50e24dcca9e").unwrap();
    let mut data = vec![2, 0x01, 0x06, 5, 0x03, 0x0f, 0x18, 0x0d, 0x18, 17, 0x07];
    data.extend(wide.0.iter().rev());
    // Manufacturer data that is whole: the type and a company identifier of two bytes.
    data.extend([3, 0xff, 0x4c, 0x00]);
    let sections = ad_sections(&data);
    assert_eq!(sections.len(), 4);
    assert_eq!(sections[0], (0x01, vec![0x06]));
    assert_eq!(sections[3], (0xff, vec![0x4c, 0x00]));
    assert_eq!(
        advertised_services(&sections),
        vec![Uuid::from_short(0x180f), Uuid::from_short(0x180d), wide]
    );
    // A structure that runs past the end is not read.
    assert_eq!(ad_sections(&[2, 0x01, 0x06, 9, 0xff, 1]).len(), 1);
}

#[test]
fn fr26_bluetooth_relay_gives_a_new_client_the_database_and_the_advertisements() {
    let mut relay = Relay::new();
    let first = relay.serve();
    relay.from_guest(using(true, true));
    relay.from_guest(Body::BluetoothServe(control::BluetoothServe {
        attributes: heart_rate_database(),
    }));
    relay.from_guest(Body::BluetoothAdvertise(control::BluetoothAdvertise {
        on: true,
        connectable: true,
        set: 3,
        ..Default::default()
    }));
    relay
        .answer(
            first.id,
            Body::BluetoothCentralRequest(control::BluetoothCentralRequest {
                request_id: 1,
                central: PHONE,
                handle: 42,
                ..Default::default()
            }),
        )
        .unwrap()
        .expect("the guest is asked");
    let second = relay.serve();
    let told = relay.server_gone(first.id);
    // The guest hears the central is gone with the client that had it.
    assert!(told
        .iter()
        .any(|body| matches!(body, Body::BluetoothCentralGone(g) if g.central == PHONE)));
    // The next client publishes the database before it advertises it.
    let kinds: Vec<&str> = second
        .requests
        .try_iter()
        .map(|envelope| match envelope.body {
            Some(Body::BluetoothUse(_)) => "use",
            Some(Body::BluetoothServe(_)) => "serve",
            Some(Body::BluetoothAdvertise(_)) => "advertise",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, vec!["use", "serve", "advertise"]);
    // A notify the client never answered fails when it goes.
    relay.from_guest(Body::BluetoothServerNotify(
        control::BluetoothServerNotify {
            request_id: 4,
            ..Default::default()
        },
    ));
    let told = relay.server_gone(second.id);
    assert!(told.iter().any(|body| matches!(
        body,
        Body::BluetoothServerNotified(n)
            if n.request_id == 4 && n.outcome == control::BluetoothOutcome::Failed as i32
    )));
}

#[test]
fn fr26_bluetooth_an_apps_connection_priority_reaches_the_host() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    let connected = connect(
        &mut bridge,
        &mut seen,
        SENSOR,
        control::BluetoothTransport::Le,
    );
    // High priority (7.5 to 15 ms), then low power (100 to 125 ms), as Android asks for them.
    for interval_max in [12, 100] {
        seen.extend(bridge.from_guest(Body::BluetoothLinkParameters(
            control::BluetoothLinkParameters {
                link: connected.link,
                interval_max,
                latency: 0,
                timeout: 500,
            },
        )));
    }
    until_world(&mut bridge, &mut seen, &fake, |world| {
        world.preferences.len() == 2
    });
    assert_eq!(
        fake.world().preferences,
        vec![LinkPreference::Throughput, LinkPreference::Power]
    );
    assert_eq!(LinkPreference::of_interval(40), LinkPreference::Balanced);
}

#[test]
fn fr26_a_served_attribute_asks_a_central_for_the_protection_the_stack_asks() {
    use control::BluetoothGattKind as Kind;
    // Android's permissions: read, read encrypted, read encrypted with protection from a man
    // in the middle; write, write encrypted (and with that protection); signed writes.
    assert_eq!(read_protection(0x0001), LinkSecurity::None);
    assert_eq!(read_protection(0x0002), LinkSecurity::Encrypted);
    assert_eq!(read_protection(0x0004), LinkSecurity::Authenticated);
    assert_eq!(read_protection(0x0006), LinkSecurity::Authenticated);
    assert_eq!(read_protection(0x0020), LinkSecurity::None);
    assert_eq!(write_protection(0x0010), LinkSecurity::None);
    assert_eq!(write_protection(0x0020), LinkSecurity::Encrypted);
    assert_eq!(write_protection(0x0040), LinkSecurity::Authenticated);
    assert_eq!(write_protection(0x0080), LinkSecurity::Encrypted);
    assert_eq!(write_protection(0x0100), LinkSecurity::Authenticated);
    assert_eq!(write_protection(0x0002), LinkSecurity::None);

    // The database the stack serves keeps each value's and descriptor's permissions.
    let mut measurement = attribute(41, Kind::Characteristic, 0x2a37, 0x10, 0, 42);
    measurement.permissions = 0x0022;
    let mut description = attribute(46, Kind::Descriptor, 0x2901, 0, 0, 0);
    description.permissions = 0x0004;
    let database = vec![
        attribute(40, Kind::PrimaryService, 0x180d, 0, 47, 0),
        measurement,
        attribute(43, Kind::Descriptor, 0x2902, 0, 0, 0),
        attribute(44, Kind::Characteristic, 0x2a39, 0x08, 0, 45),
        description,
    ];
    let services = served_database(&database).unwrap();
    let measurement = &services[0].characteristics[0];
    assert_eq!(measurement.permissions, 0x0022);
    assert_eq!(
        read_protection(measurement.permissions),
        LinkSecurity::Encrypted
    );
    assert_eq!(
        write_protection(measurement.permissions),
        LinkSecurity::Encrypted
    );
    let described = &services[0].characteristics[1].descriptors[0];
    assert_eq!((described.handle, described.permissions), (46, 0x0004));

    // What a central's connection has once the host let a request through: nothing known
    // when the attribute asked for nothing, and otherwise the protection the attribute asked
    // for, or the stronger one of the key the host keeps for that central.
    assert_eq!(
        central_link_security(LinkSecurity::None, Some(LinkSecurity::Authenticated)),
        LinkSecurity::None
    );
    assert_eq!(
        central_link_security(LinkSecurity::Encrypted, None),
        LinkSecurity::Encrypted
    );
    assert_eq!(
        central_link_security(LinkSecurity::Encrypted, Some(LinkSecurity::Authenticated)),
        LinkSecurity::Authenticated
    );
    assert_eq!(
        central_link_security(LinkSecurity::Authenticated, Some(LinkSecurity::Encrypted)),
        LinkSecurity::Authenticated
    );
}

#[test]
fn fr26_a_remote_centrals_link_protection_reaches_the_stack() {
    let fake = Fake::default();
    let (mut bridge, mut seen) = running(&fake);
    seen.extend(
        bridge.from_guest(Body::BluetoothServe(control::BluetoothServe {
            attributes: heart_rate_database(),
        })),
    );
    until_world(&mut bridge, &mut seen, &fake, |world| {
        world.served.len() == 1
    });
    // A central paired with protection from a man in the middle reads over its encrypted
    // connection: the guest hears how the connection is protected, with the request.
    let sink = fake
        .world()
        .server_sink
        .clone()
        .expect("the database is served");
    sink(ServerEvent::Request(CentralRequest {
        central: PHONE,
        central_type: AddressType::Public,
        handle: 42,
        ask: CentralAsk::Read { offset: 0 },
        mtu: 185,
        security: LinkSecurity::Authenticated,
        respond: Box::new(|_| {}),
    }));
    let request = until(&mut bridge, &mut seen, |body| match body {
        Body::BluetoothCentralRequest(request) => Some(request.clone()),
        _ => None,
    });
    assert_eq!(
        request.security,
        control::BluetoothLinkSecurity::Authenticated as i32
    );
    // One whose connection is not known to be encrypted says so.
    let (plain, _answer) = central_asks(
        &mut bridge,
        &mut seen,
        &fake,
        42,
        CentralAsk::Read { offset: 0 },
    );
    assert_eq!(plain.security, control::BluetoothLinkSecurity::None as i32);
}
