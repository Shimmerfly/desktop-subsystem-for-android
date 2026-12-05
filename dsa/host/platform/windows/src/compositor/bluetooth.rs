//! The computer's Bluetooth for the user's Android, through Windows' own Bluetooth API.
//!
//! The service runs as the machine and has none of the user's paired devices, pairing prompt
//! or privacy settings, so the window manager, which runs in the user's session, does what the
//! Android's Bluetooth HAL asks ([`dsa_host_core::bluetooth::server::serve`]) with:
//!
//! - the radio and the adapter: `Windows.Devices.Radios` and `BluetoothAdapter`; a radio the
//!   user turned off, a computer without one, and radios denied to desktop apps in the privacy
//!   settings each show in Android as an adapter that is off;
//! - the paired devices: `BluetoothDevice` and `BluetoothLEDevice` selectors of paired devices,
//!   with their connection state;
//! - low energy scans: `BluetoothLEAdvertisementWatcher`, in active mode so scan responses come
//!   too; device discovery: a `DeviceWatcher` of unpaired BR/EDR devices;
//! - GATT: `BluetoothLEDevice` with a `GattSession` that keeps the connection, its services,
//!   characteristics and descriptors read uncached, values read and written, and notifications
//!   and indications through the characteristic's own configuration;
//! - RFCOMM: the device's `RfcommDeviceService`s, each opened as a `StreamSocket`;
//! - pairing: `DeviceInformationPairing.PairAsync`, which shows Windows' own pairing prompt.
//!
//! Nothing of it runs while the Android does not use Bluetooth: the core makes this object when
//! use starts and drops it when use ends, which stops every watcher, scan and connection.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use dsa_host_core::bluetooth::server::{self, Log, Make};
use dsa_host_core::bluetooth::{
    sdp_rfcomm_channel, AdapterState, Address, AddressType, ClassicDevice, EventSink, Failure,
    GattCharacteristic, GattLink, GattService, GattTarget, HostBluetooth, HostDevice, HostEvent,
    LinkEvent, LinkSink, Outcome, Radio, RfcommService, RfcommStream, StreamEvent, StreamSink,
    Subscription, Transport, Uuid,
};
use dsa_transport::Connector;
use windows::core::{IInspectable, GUID};
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementType,
    BluetoothLEAdvertisementWatcher, BluetoothLEScanningMode,
};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic as WinCharacteristic, GattCharacteristicProperties,
    GattClientCharacteristicConfigurationDescriptorValue, GattCommunicationStatus, GattDescriptor,
    GattDeviceService, GattSession, GattValueChangedEventArgs, GattWriteOption,
};
use windows::Devices::Bluetooth::Rfcomm::RfcommDeviceService;
use windows::Devices::Bluetooth::{
    BluetoothAdapter, BluetoothAddressType, BluetoothCacheMode, BluetoothConnectionStatus,
    BluetoothDevice, BluetoothError, BluetoothLEDevice,
};
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationUpdate, DevicePairingResultStatus, DeviceWatcher,
};
use windows::Devices::Radios::{Radio as WinRadio, RadioAccessStatus, RadioKind, RadioState};
use windows::Foundation::TypedEventHandler;
use windows::Networking::Sockets::{SocketProtectionLevel, StreamSocket};
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer, InputStreamOptions};

use crate::compositor::log::{note, CompositorLogger};

/// What the window manager calls itself to the service.
const BUILD: &str = "dsa-wm bluetooth";

/// What Android is told of a found device's signal when Windows does not say.
const UNKNOWN_RSSI: i32 = -70;

/// The most bytes read from an RFCOMM connection at once.
const RFCOMM_READ: u32 = 4096;

/// Serves the Bluetooth of the user's Android until `stop`.
pub fn serve(
    mut connector: Box<dyn Connector>,
    stop: dsa_transport::Stop,
    logger: Option<Arc<CompositorLogger>>,
) {
    // This thread stays in the multithreaded apartment while it serves, so the apartment, and
    // the Bluetooth objects made in it, outlast the short calls made on other threads.
    let _com = Apartment::enter();
    let log: Log = Arc::new(move |line: &str| note(logger.as_deref(), line));
    let make: Make =
        Arc::new(|| WindowsBluetooth::open().map(|host| Arc::new(host) as Arc<dyn HostBluetooth>));
    server::serve(
        &mut *connector,
        &mut crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME),
        BUILD,
        make,
        &stop,
        log,
    );
}

/// COM for the calling thread, in the multithreaded apartment, while it lives.
struct Apartment {
    initialised: bool,
}

impl Apartment {
    fn enter() -> Apartment {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        // SAFETY: initialises COM for this thread; balanced in drop when it succeeded.
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Apartment {
            initialised: result.is_ok(),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.initialised {
            // SAFETY: balances the successful CoInitializeEx of this thread.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

fn failed(what: &str, error: windows::core::Error) -> Failure {
    Failure::new(Outcome::Failed, format!("{what}: {error}"))
}

fn uuid_of(guid: GUID) -> Uuid {
    Uuid(guid.to_u128().to_be_bytes())
}

fn guid_of(uuid: Uuid) -> GUID {
    GUID::from_u128(u128::from_be_bytes(uuid.0))
}

fn bytes_of(buffer: &IBuffer) -> windows::core::Result<Vec<u8>> {
    let length = buffer.Length()? as usize;
    let reader = DataReader::FromBuffer(buffer)?;
    let mut bytes = vec![0u8; length];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

fn buffer_of(bytes: &[u8]) -> windows::core::Result<IBuffer> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(bytes)?;
    writer.DetachBuffer()
}

fn address_type_of(kind: BluetoothAddressType) -> AddressType {
    if kind == BluetoothAddressType::Random {
        AddressType::Random
    } else {
        AddressType::Public
    }
}

fn win_address_type(kind: AddressType) -> BluetoothAddressType {
    match kind {
        AddressType::Public => BluetoothAddressType::Public,
        AddressType::Random => BluetoothAddressType::Random,
    }
}

/// What Windows answered a GATT request with, as a failure.
fn gatt_failure(
    status: GattCommunicationStatus,
    protocol_error: Option<u8>,
    what: &str,
) -> Failure {
    if status == GattCommunicationStatus::Unreachable {
        Failure::new(
            Outcome::Unreachable,
            format!("{what}: the device did not answer"),
        )
    } else if status == GattCommunicationStatus::ProtocolError {
        Failure::att(
            protocol_error.unwrap_or(0x0e),
            format!("{what}: the device refused it"),
        )
    } else if status == GattCommunicationStatus::AccessDenied {
        // Insufficient authorization: Android tells the app the device refused it, and does
        // not start a pairing of its own.
        Failure::att(0x08, format!("{what}: Windows denied it"))
    } else {
        Failure::new(Outcome::Failed, format!("{what}: Windows failed it"))
    }
}

/// The handlers that tell the core of changes to the adapter and the paired devices.
#[derive(Default)]
struct Watch {
    radio: Option<(WinRadio, i64)>,
    watchers: Vec<(DeviceWatcher, i64, i64, i64)>,
    /// The paired devices whose connection state is followed, with their handler.
    classic: Vec<(BluetoothDevice, i64)>,
    le: Vec<(BluetoothLEDevice, i64)>,
}

impl Watch {
    fn stop(&mut self) {
        if let Some((radio, token)) = self.radio.take() {
            let _ = radio.RemoveStateChanged(token);
        }
        for (watcher, added, removed, updated) in self.watchers.drain(..) {
            let _ = watcher.RemoveAdded(added);
            let _ = watcher.RemoveRemoved(removed);
            let _ = watcher.RemoveUpdated(updated);
            let _ = watcher.Stop();
        }
        self.forget_devices();
    }

    fn forget_devices(&mut self) {
        for (device, token) in self.classic.drain(..) {
            let _ = device.RemoveConnectionStatusChanged(token);
            let _ = device.Close();
        }
        for (device, token) in self.le.drain(..) {
            let _ = device.RemoveConnectionStatusChanged(token);
            let _ = device.Close();
        }
    }
}

struct LeScan {
    watcher: BluetoothLEAdvertisementWatcher,
    token: i64,
}

struct ClassicScan {
    watcher: DeviceWatcher,
    token: i64,
}

/// The computer's Bluetooth while the Android uses it.
pub struct WindowsBluetooth {
    adapter: BluetoothAdapter,
    radio: Option<WinRadio>,
    denied: bool,
    events: Mutex<Option<EventSink>>,
    watch: Mutex<Watch>,
    le_scan: Mutex<Option<LeScan>>,
    classic_scan: Mutex<Option<ClassicScan>>,
}

impl WindowsBluetooth {
    /// The default adapter, or the state Android is told when there is none to use.
    fn open() -> Result<WindowsBluetooth, AdapterState> {
        let adapter = BluetoothAdapter::GetDefaultAsync()
            .and_then(|op| op.join())
            .map_err(|e| {
                AdapterState::unusable(
                    Radio::Absent,
                    format!("Windows has no Bluetooth adapter: {e}"),
                )
            })?;
        // Desktop apps reach the radios unless the user or the system denied it in the privacy
        // settings; Android then sees an adapter that is off.
        let access = WinRadio::RequestAccessAsync()
            .and_then(|op| op.join())
            .unwrap_or(RadioAccessStatus::Unspecified);
        let denied = access == RadioAccessStatus::DeniedByUser
            || access == RadioAccessStatus::DeniedBySystem;
        let radio = adapter.GetRadioAsync().and_then(|op| op.join()).ok();
        Ok(WindowsBluetooth {
            adapter,
            radio,
            denied,
            events: Mutex::new(None),
            watch: Mutex::new(Watch::default()),
            le_scan: Mutex::new(None),
            classic_scan: Mutex::new(None),
        })
    }

    fn changed_handler(&self) -> Option<EventSink> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The devices paired with Windows now; their connection changes are followed from here.
    fn paired(&self) -> Vec<HostDevice> {
        let mut devices = Vec::new();
        let mut watch = self.watch.lock().unwrap_or_else(|e| e.into_inner());
        watch.forget_devices();
        let sink = self.changed_handler();
        if let Ok(selector) = BluetoothDevice::GetDeviceSelectorFromPairingState(true) {
            let found =
                DeviceInformation::FindAllAsyncAqsFilter(&selector).and_then(|op| op.join());
            for info in found.into_iter().flatten() {
                let Ok(id) = info.Id() else { continue };
                let Ok(device) = BluetoothDevice::FromIdAsync(&id).and_then(|op| op.join()) else {
                    continue;
                };
                let (Ok(address), Ok(name)) = (device.BluetoothAddress(), device.Name()) else {
                    continue;
                };
                let class = device
                    .ClassOfDevice()
                    .and_then(|c| c.RawValue())
                    .unwrap_or(0);
                let connected =
                    device.ConnectionStatus().ok() == Some(BluetoothConnectionStatus::Connected);
                devices.push(HostDevice {
                    address,
                    address_type: AddressType::Public,
                    name: name.to_string(),
                    class_of_device: class,
                    paired: true,
                    connected,
                    classic: true,
                    le: false,
                });
                if let Some(sink) = sink.clone() {
                    let handler =
                        TypedEventHandler::<BluetoothDevice, IInspectable>::new(move |_, _| {
                            sink(HostEvent::AdapterChanged);
                            Ok(())
                        });
                    if let Ok(token) = device.ConnectionStatusChanged(&handler) {
                        watch.classic.push((device, token));
                    }
                }
            }
        }
        if let Ok(selector) = BluetoothLEDevice::GetDeviceSelectorFromPairingState(true) {
            let found =
                DeviceInformation::FindAllAsyncAqsFilter(&selector).and_then(|op| op.join());
            for info in found.into_iter().flatten() {
                let Ok(id) = info.Id() else { continue };
                let Ok(device) = BluetoothLEDevice::FromIdAsync(&id).and_then(|op| op.join())
                else {
                    continue;
                };
                let (Ok(address), Ok(name)) = (device.BluetoothAddress(), device.Name()) else {
                    continue;
                };
                let address_type = device
                    .BluetoothAddressType()
                    .map(address_type_of)
                    .unwrap_or(AddressType::Public);
                let connected =
                    device.ConnectionStatus().ok() == Some(BluetoothConnectionStatus::Connected);
                if let Some(same) = devices.iter_mut().find(|d| d.address == address) {
                    // A dual-mode device paired over both transports is one device.
                    same.le = true;
                    same.connected |= connected;
                    continue;
                }
                devices.push(HostDevice {
                    address,
                    address_type,
                    name: name.to_string(),
                    class_of_device: 0,
                    paired: true,
                    connected,
                    classic: false,
                    le: true,
                });
                if let Some(sink) = sink.clone() {
                    let handler =
                        TypedEventHandler::<BluetoothLEDevice, IInspectable>::new(move |_, _| {
                            sink(HostEvent::AdapterChanged);
                            Ok(())
                        });
                    if let Ok(token) = device.ConnectionStatusChanged(&handler) {
                        watch.le.push((device, token));
                    }
                }
            }
        }
        devices
    }

    fn classic(&self, address: Address) -> Result<BluetoothDevice, Failure> {
        BluetoothDevice::FromBluetoothAddressAsync(address)
            .and_then(|op| op.join())
            .map_err(|e| Failure::new(Outcome::NotFound, format!("Windows does not know it: {e}")))
    }

    fn rfcomm_services(
        &self,
        device: &BluetoothDevice,
    ) -> Result<Vec<RfcommDeviceService>, Failure> {
        let result = device
            .GetRfcommServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)
            .and_then(|op| op.join())
            .map_err(|e| failed("listing its services", e))?;
        if result.Error().ok() != Some(BluetoothError::Success) {
            // Out of reach now: what Windows found before still names the services.
            let cached = device
                .GetRfcommServicesWithCacheModeAsync(BluetoothCacheMode::Cached)
                .and_then(|op| op.join())
                .map_err(|e| failed("listing its services", e))?;
            return Ok(cached
                .Services()
                .map(|s| s.into_iter().collect())
                .unwrap_or_default());
        }
        Ok(result
            .Services()
            .map(|s| s.into_iter().collect())
            .unwrap_or_default())
    }
}

impl Drop for WindowsBluetooth {
    fn drop(&mut self) {
        self.stop_le_scan();
        self.stop_classic_scan();
        self.watch.lock().unwrap_or_else(|e| e.into_inner()).stop();
        let _ = self.events.lock().map(|mut e| e.take());
    }
}

impl HostBluetooth for WindowsBluetooth {
    fn adapter(&self) -> AdapterState {
        let _com = Apartment::enter();
        if self.denied {
            return AdapterState::unusable(
                Radio::Denied,
                "radios are turned off for desktop apps in Windows' privacy settings",
            );
        }
        let state = self.radio.as_ref().and_then(|r| r.State().ok());
        if state != Some(RadioState::On) {
            return AdapterState::unusable(Radio::Off, "Bluetooth is turned off in Windows");
        }
        let name = self
            .adapter
            .DeviceId()
            .and_then(|id| DeviceInformation::CreateFromIdAsync(&id))
            .and_then(|op| op.join())
            .and_then(|info| info.Name())
            .map(|n| n.to_string())
            .unwrap_or_default();
        AdapterState {
            radio: Radio::On,
            address: self.adapter.BluetoothAddress().unwrap_or(0),
            name,
            paired: self.paired(),
            detail: String::new(),
        }
    }

    fn watch(&self, events: EventSink) -> Result<(), String> {
        let _com = Apartment::enter();
        *self.events.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&events));
        let mut watch = self.watch.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(radio) = &self.radio {
            if radio.Kind().ok() == Some(RadioKind::Bluetooth) {
                let sink = Arc::clone(&events);
                let handler = TypedEventHandler::<WinRadio, IInspectable>::new(move |_, _| {
                    sink(HostEvent::AdapterChanged);
                    Ok(())
                });
                let token = radio
                    .StateChanged(&handler)
                    .map_err(|e| format!("following the radio: {e}"))?;
                watch.radio = Some((radio.clone(), token));
            }
        }
        // A device paired or unpaired in Windows' settings. What the watchers find as they
        // first enumerate is not a change: the devices come with the first adapter state.
        for selector in [
            BluetoothDevice::GetDeviceSelectorFromPairingState(true),
            BluetoothLEDevice::GetDeviceSelectorFromPairingState(true),
        ] {
            let Ok(selector) = selector else { continue };
            let Ok(watcher) = DeviceInformation::CreateWatcherAqsFilter(&selector) else {
                continue;
            };
            let started = Arc::new(AtomicBool::new(false));
            let enumerated = Arc::clone(&started);
            let completed = TypedEventHandler::<DeviceWatcher, IInspectable>::new(move |_, _| {
                enumerated.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            });
            let _ = watcher.EnumerationCompleted(&completed);
            let (on_added, on_removed, on_updated) = (
                Arc::clone(&events),
                Arc::clone(&events),
                Arc::clone(&events),
            );
            let (added_seen, removed_seen) = (Arc::clone(&started), Arc::clone(&started));
            let added = watcher
                .Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(
                    move |_, _| {
                        if added_seen.load(std::sync::atomic::Ordering::SeqCst) {
                            on_added(HostEvent::AdapterChanged);
                        }
                        Ok(())
                    },
                ))
                .map_err(|e| format!("following the paired devices: {e}"))?;
            let removed = watcher
                .Removed(
                    &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(
                        move |_, _| {
                            if removed_seen.load(std::sync::atomic::Ordering::SeqCst) {
                                on_removed(HostEvent::AdapterChanged);
                            }
                            Ok(())
                        },
                    ),
                )
                .map_err(|e| format!("following the paired devices: {e}"))?;
            let updated = watcher
                .Updated(
                    &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(
                        move |_, _| {
                            if started.load(std::sync::atomic::Ordering::SeqCst) {
                                on_updated(HostEvent::AdapterChanged);
                            }
                            Ok(())
                        },
                    ),
                )
                .map_err(|e| format!("following the paired devices: {e}"))?;
            watcher
                .Start()
                .map_err(|e| format!("following the paired devices: {e}"))?;
            watch.watchers.push((watcher, added, removed, updated));
        }
        Ok(())
    }

    fn start_le_scan(&self, events: EventSink) -> Result<(), String> {
        let _com = Apartment::enter();
        self.stop_le_scan();
        let watcher =
            BluetoothLEAdvertisementWatcher::new().map_err(|e| format!("making the scan: {e}"))?;
        watcher
            .SetScanningMode(BluetoothLEScanningMode::Active)
            .map_err(|e| format!("asking for scan responses: {e}"))?;
        let handler = TypedEventHandler::<
            BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementReceivedEventArgs,
        >::new(move |_, args| {
            let Some(args) = args.as_ref() else {
                return Ok(());
            };
            let kind = args.AdvertisementType()?;
            let mut data = Vec::new();
            for section in args.Advertisement()?.DataSections()? {
                let bytes = bytes_of(&section.Data()?)?;
                let Ok(length) = u8::try_from(bytes.len() + 1) else {
                    continue;
                };
                data.push(length);
                data.push(section.DataType()?);
                data.extend_from_slice(&bytes);
            }
            let address_type = args
                .BluetoothAddressType()
                .map(address_type_of)
                .unwrap_or(AddressType::Public);
            events(HostEvent::Advertisement {
                address: args.BluetoothAddress()?,
                address_type,
                rssi: i32::from(args.RawSignalStrengthInDBm()?),
                data,
                scan_response: kind == BluetoothLEAdvertisementType::ScanResponse,
                connectable: kind == BluetoothLEAdvertisementType::ConnectableUndirected
                    || kind == BluetoothLEAdvertisementType::ConnectableDirected,
            });
            Ok(())
        });
        let token = watcher
            .Received(&handler)
            .map_err(|e| format!("listening to the scan: {e}"))?;
        watcher
            .Start()
            .map_err(|e| format!("starting the scan: {e}"))?;
        *self.le_scan.lock().unwrap_or_else(|e| e.into_inner()) = Some(LeScan { watcher, token });
        Ok(())
    }

    fn stop_le_scan(&self) {
        let scan = self
            .le_scan
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(scan) = scan {
            let _ = scan.watcher.RemoveReceived(scan.token);
            let _ = scan.watcher.Stop();
        }
    }

    fn start_classic_scan(&self, events: EventSink) -> Result<(), String> {
        let _com = Apartment::enter();
        self.stop_classic_scan();
        let selector = BluetoothDevice::GetDeviceSelectorFromPairingState(false)
            .map_err(|e| format!("making the discovery: {e}"))?;
        let watcher = DeviceInformation::CreateWatcherAqsFilter(&selector)
            .map_err(|e| format!("making the discovery: {e}"))?;
        let handler = TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(move |_, info| {
            let Some(info) = info.as_ref() else {
                return Ok(());
            };
            let _com = Apartment::enter();
            let device = BluetoothDevice::FromIdAsync(&info.Id()?)?.join()?;
            events(HostEvent::Found {
                device: HostDevice {
                    address: device.BluetoothAddress()?,
                    address_type: AddressType::Public,
                    name: device.Name()?.to_string(),
                    class_of_device: device.ClassOfDevice()?.RawValue()?,
                    paired: false,
                    connected: false,
                    classic: true,
                    le: false,
                },
                rssi: UNKNOWN_RSSI,
            });
            Ok(())
        });
        let token = watcher
            .Added(&handler)
            .map_err(|e| format!("listening to the discovery: {e}"))?;
        watcher
            .Start()
            .map_err(|e| format!("starting the discovery: {e}"))?;
        *self.classic_scan.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(ClassicScan { watcher, token });
        Ok(())
    }

    fn stop_classic_scan(&self) {
        let scan = self
            .classic_scan
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(scan) = scan {
            let _ = scan.watcher.RemoveAdded(scan.token);
            let _ = scan.watcher.Stop();
        }
    }

    fn connect_le(
        &self,
        address: Address,
        address_type: AddressType,
        events: LinkSink,
    ) -> Result<Box<dyn GattLink>, Failure> {
        let _com = Apartment::enter();
        let device = BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(
            address,
            win_address_type(address_type),
        )
        .and_then(|op| op.join())
        .map_err(|e| Failure::new(Outcome::NotFound, format!("Windows does not reach it: {e}")))?;
        // The session keeps the connection while Android has it, as a phone's would.
        let session = device
            .BluetoothDeviceId()
            .and_then(|id| GattSession::FromDeviceIdAsync(&id))
            .and_then(|op| op.join())
            .map_err(|e| failed("opening its GATT session", e))?;
        let _ = session.SetMaintainConnection(true);
        let result = device
            .GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)
            .and_then(|op| op.join())
            .map_err(|e| failed("reading its services", e))?;
        let status = result
            .Status()
            .unwrap_or(GattCommunicationStatus::Unreachable);
        if status != GattCommunicationStatus::Success {
            let protocol = result.ProtocolError().and_then(|p| p.Value()).ok();
            return Err(gatt_failure(status, protocol, "reading its services"));
        }
        let mut services = Vec::new();
        let mut objects = Vec::new();
        for service in result
            .Services()
            .map_err(|e| failed("reading its services", e))?
        {
            let uuid = service
                .Uuid()
                .map(uuid_of)
                .map_err(|e| failed("a service", e))?;
            let characteristics = service
                .GetCharacteristicsWithCacheModeAsync(BluetoothCacheMode::Uncached)
                .and_then(|op| op.join())
                .and_then(|r| r.Characteristics())
                .map(|list| list.into_iter().collect::<Vec<_>>())
                .unwrap_or_default();
            let mut listed = Vec::new();
            let mut held = Vec::new();
            for characteristic in characteristics {
                let descriptors: Vec<GattDescriptor> = characteristic
                    .GetDescriptorsWithCacheModeAsync(BluetoothCacheMode::Uncached)
                    .and_then(|op| op.join())
                    .and_then(|r| r.Descriptors())
                    .map(|list| list.into_iter().collect())
                    .unwrap_or_default();
                let properties = characteristic
                    .CharacteristicProperties()
                    .map(|p| p.0)
                    .unwrap_or(GattCharacteristicProperties::None.0);
                listed.push(GattCharacteristic {
                    uuid: characteristic.Uuid().map(uuid_of).unwrap_or(Uuid([0; 16])),
                    properties: (properties & 0xff) as u8,
                    descriptors: descriptors
                        .iter()
                        .map(|d| d.Uuid().map(uuid_of).unwrap_or(Uuid([0; 16])))
                        .collect(),
                });
                held.push(Held {
                    characteristic,
                    descriptors,
                    token: Mutex::new(None),
                    indicate: AtomicBool::new(false),
                });
            }
            services.push(GattService {
                uuid,
                primary: true,
                characteristics: listed,
            });
            objects.push((service, held));
        }
        let lost = Arc::clone(&events);
        let connection =
            TypedEventHandler::<BluetoothLEDevice, IInspectable>::new(move |device, _| {
                if let Some(device) = device.as_ref() {
                    if device.ConnectionStatus()? == BluetoothConnectionStatus::Disconnected {
                        lost(LinkEvent::Lost("the device disconnected".into()));
                    }
                }
                Ok(())
            });
        let connection_token = device.ConnectionStatusChanged(&connection).ok();
        Ok(Box::new(WindowsGatt {
            device,
            session,
            services,
            objects,
            connection_token,
            events,
        }))
    }

    fn classic_device(&self, address: Address) -> Result<ClassicDevice, Failure> {
        let _com = Apartment::enter();
        let device = self.classic(address)?;
        let name = device.Name().map(|n| n.to_string()).unwrap_or_default();
        let services = self
            .rfcomm_services(&device)?
            .into_iter()
            .filter_map(|service| {
                let uuid = service.ServiceId().and_then(|id| id.Uuid()).ok()?;
                let channel = service
                    .GetSdpRawAttributesWithCacheModeAsync(BluetoothCacheMode::Cached)
                    .and_then(|op| op.join())
                    .and_then(|attributes| attributes.Lookup(0x0004u32))
                    .and_then(|buffer| bytes_of(&buffer))
                    .ok()
                    .and_then(|list| sdp_rfcomm_channel(&list))
                    .unwrap_or(0);
                let _ = service.Close();
                Some(RfcommService {
                    uuid: uuid_of(uuid),
                    name: String::new(),
                    channel,
                })
            })
            .collect();
        let _ = device.Close();
        Ok(ClassicDevice { name, services })
    }

    fn open_rfcomm(
        &self,
        address: Address,
        service: &RfcommService,
        events: StreamSink,
    ) -> Result<Box<dyn RfcommStream>, Failure> {
        let _com = Apartment::enter();
        let device = self.classic(address)?;
        let wanted = guid_of(service.uuid);
        let found = self
            .rfcomm_services(&device)?
            .into_iter()
            .find(|s| s.ServiceId().and_then(|id| id.Uuid()).ok() == Some(wanted))
            .ok_or_else(|| {
                Failure::new(Outcome::NotFound, "the device no longer has the service")
            })?;
        let socket = StreamSocket::new().map_err(|e| failed("making the socket", e))?;
        let host = found
            .ConnectionHostName()
            .map_err(|e| failed("reading the service's address", e))?;
        let name = found
            .ConnectionServiceName()
            .map_err(|e| failed("reading the service's name", e))?;
        socket
            .ConnectWithProtectionLevelAsync(
                &host,
                &name,
                SocketProtectionLevel::BluetoothEncryptionAllowNullAuthentication,
            )
            .and_then(|op| op.join())
            .map_err(|e| {
                Failure::new(
                    Outcome::Unreachable,
                    format!("the device did not take the connection: {e}"),
                )
            })?;
        let input = socket
            .InputStream()
            .map_err(|e| failed("reading the socket", e))?;
        let reader =
            DataReader::CreateDataReader(&input).map_err(|e| failed("reading the socket", e))?;
        let _ = reader.SetInputStreamOptions(InputStreamOptions::Partial);
        let output = socket
            .OutputStream()
            .map_err(|e| failed("writing the socket", e))?;
        let writer =
            DataWriter::CreateDataWriter(&output).map_err(|e| failed("writing the socket", e))?;
        let open = Arc::new(AtomicBool::new(true));
        let reading = Arc::clone(&open);
        let spawned = std::thread::Builder::new()
            .name("dsa-wm-bluetooth-rfcomm".into())
            .spawn(move || {
                let _com = Apartment::enter();
                loop {
                    let got = reader.LoadAsync(RFCOMM_READ).and_then(|op| op.join());
                    let count = match got {
                        Ok(count) if count > 0 => count as usize,
                        _ => break,
                    };
                    let mut data = vec![0u8; count];
                    if reader.ReadBytes(&mut data).is_err() {
                        break;
                    }
                    events(StreamEvent::Data(data));
                }
                if reading.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    events(StreamEvent::Closed);
                }
            });
        if let Err(error) = spawned {
            let _ = socket.Close();
            return Err(Failure::new(
                Outcome::Failed,
                format!("could not start the reader: {error}"),
            ));
        }
        let _ = found.Close();
        let _ = device.Close();
        Ok(Box::new(WindowsRfcomm {
            socket,
            writer: Mutex::new(writer),
            open,
        }))
    }

    fn pair(
        &self,
        address: Address,
        address_type: AddressType,
        transport: Transport,
    ) -> Result<(), Failure> {
        let _com = Apartment::enter();
        let info = match transport {
            Transport::Classic => self
                .classic(address)?
                .DeviceInformation()
                .map_err(|e| failed("finding the device", e))?,
            Transport::Le => BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(
                address,
                win_address_type(address_type),
            )
            .and_then(|op| op.join())
            .and_then(|device| device.DeviceInformation())
            .map_err(|e| {
                Failure::new(Outcome::NotFound, format!("Windows does not know it: {e}"))
            })?,
        };
        let pairing = info
            .Pairing()
            .map_err(|e| failed("finding the pairing", e))?;
        if pairing.IsPaired().unwrap_or(false) {
            return Ok(());
        }
        // Windows shows its own pairing prompt to the user.
        let result = pairing
            .PairAsync()
            .and_then(|op| op.join())
            .map_err(|e| failed("pairing", e))?;
        let status = result.Status().map_err(|e| failed("pairing", e))?;
        if status == DevicePairingResultStatus::Paired
            || status == DevicePairingResultStatus::AlreadyPaired
        {
            return Ok(());
        }
        let outcome = if status == DevicePairingResultStatus::NoSupportedProfiles
            || status == DevicePairingResultStatus::NotReadyToPair
            || status == DevicePairingResultStatus::Failed
        {
            Outcome::Failed
        } else if status == DevicePairingResultStatus::ConnectionRejected
            || status == DevicePairingResultStatus::TooManyConnections
            || status == DevicePairingResultStatus::HardwareFailure
            || status == DevicePairingResultStatus::AuthenticationTimeout
        {
            Outcome::Unreachable
        } else {
            Outcome::Refused
        };
        Err(Failure::new(
            outcome,
            format!("Windows did not pair it ({})", status.0),
        ))
    }

    fn name(&self, address: Address) -> Result<String, Failure> {
        let _com = Apartment::enter();
        let device = self.classic(address)?;
        let name = device.Name().map_err(|e| failed("reading its name", e))?;
        let _ = device.Close();
        Ok(name.to_string())
    }
}

/// A characteristic and its descriptors, as Windows found them.
struct Held {
    characteristic: WinCharacteristic,
    descriptors: Vec<GattDescriptor>,
    /// The value handler while notifications or indications are on.
    token: Mutex<Option<i64>>,
    indicate: AtomicBool,
}

/// A low energy device's connection and GATT database.
struct WindowsGatt {
    device: BluetoothLEDevice,
    session: GattSession,
    services: Vec<GattService>,
    objects: Vec<(GattDeviceService, Vec<Held>)>,
    connection_token: Option<i64>,
    events: LinkSink,
}

impl WindowsGatt {
    fn held(&self, service: usize, characteristic: usize) -> Result<&Held, Failure> {
        self.objects
            .get(service)
            .and_then(|(_, list)| list.get(characteristic))
            .ok_or_else(|| Failure::new(Outcome::NotFound, "no such characteristic"))
    }
}

impl GattLink for WindowsGatt {
    fn services(&self) -> Vec<GattService> {
        self.services.clone()
    }

    fn read(&self, target: GattTarget) -> Result<Vec<u8>, Failure> {
        let _com = Apartment::enter();
        let result = match target {
            GattTarget::Characteristic {
                service,
                characteristic,
            } => self
                .held(service, characteristic)?
                .characteristic
                .ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached),
            GattTarget::Descriptor {
                service,
                characteristic,
                descriptor,
            } => self
                .held(service, characteristic)?
                .descriptors
                .get(descriptor)
                .ok_or_else(|| Failure::new(Outcome::NotFound, "no such descriptor"))?
                .ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached),
        }
        .and_then(|op| op.join())
        .map_err(|e| failed("reading", e))?;
        let status = result.Status().map_err(|e| failed("reading", e))?;
        if status != GattCommunicationStatus::Success {
            let protocol = result.ProtocolError().and_then(|p| p.Value()).ok();
            return Err(gatt_failure(status, protocol, "reading"));
        }
        let value = result.Value().map_err(|e| failed("reading", e))?;
        bytes_of(&value).map_err(|e| failed("reading", e))
    }

    fn write(&self, target: GattTarget, value: &[u8], with_response: bool) -> Result<(), Failure> {
        let _com = Apartment::enter();
        let buffer = buffer_of(value).map_err(|e| failed("writing", e))?;
        let result = match target {
            GattTarget::Characteristic {
                service,
                characteristic,
            } => {
                let option = if with_response {
                    GattWriteOption::WriteWithResponse
                } else {
                    GattWriteOption::WriteWithoutResponse
                };
                self.held(service, characteristic)?
                    .characteristic
                    .WriteValueWithResultAndOptionAsync(&buffer, option)
            }
            GattTarget::Descriptor {
                service,
                characteristic,
                descriptor,
            } => self
                .held(service, characteristic)?
                .descriptors
                .get(descriptor)
                .ok_or_else(|| Failure::new(Outcome::NotFound, "no such descriptor"))?
                .WriteValueWithResultAsync(&buffer),
        }
        .and_then(|op| op.join())
        .map_err(|e| failed("writing", e))?;
        let status = result.Status().map_err(|e| failed("writing", e))?;
        if status != GattCommunicationStatus::Success {
            let protocol = result.ProtocolError().and_then(|p| p.Value()).ok();
            return Err(gatt_failure(status, protocol, "writing"));
        }
        Ok(())
    }

    fn subscribe(
        &self,
        service: usize,
        characteristic: usize,
        subscription: Subscription,
    ) -> Result<(), Failure> {
        let _com = Apartment::enter();
        let held = self.held(service, characteristic)?;
        let value = match subscription {
            Subscription::Off => GattClientCharacteristicConfigurationDescriptorValue::None,
            Subscription::Notify => GattClientCharacteristicConfigurationDescriptorValue::Notify,
            Subscription::Indicate => {
                GattClientCharacteristicConfigurationDescriptorValue::Indicate
            }
        };
        held.indicate.store(
            subscription == Subscription::Indicate,
            std::sync::atomic::Ordering::SeqCst,
        );
        let mut token = held.token.lock().unwrap_or_else(|e| e.into_inner());
        if subscription != Subscription::Off && token.is_none() {
            let events = Arc::clone(&self.events);
            let target = GattTarget::Characteristic {
                service,
                characteristic,
            };
            let indicate = subscription == Subscription::Indicate;
            let handler = TypedEventHandler::<WinCharacteristic, GattValueChangedEventArgs>::new(
                move |_, args| {
                    if let Some(args) = args.as_ref() {
                        let value = bytes_of(&args.CharacteristicValue()?)?;
                        events(LinkEvent::Value {
                            target,
                            value,
                            indication: indicate,
                        });
                    }
                    Ok(())
                },
            );
            *token = Some(
                held.characteristic
                    .ValueChanged(&handler)
                    .map_err(|e| failed("listening to its values", e))?,
            );
        }
        let result = held
            .characteristic
            .WriteClientCharacteristicConfigurationDescriptorWithResultAsync(value)
            .and_then(|op| op.join())
            .map_err(|e| failed("turning its values on", e))?;
        let status = result
            .Status()
            .map_err(|e| failed("turning its values on", e))?;
        if subscription == Subscription::Off || status != GattCommunicationStatus::Success {
            if let Some(token) = token.take() {
                let _ = held.characteristic.RemoveValueChanged(token);
            }
        }
        if status != GattCommunicationStatus::Success {
            let protocol = result.ProtocolError().and_then(|p| p.Value()).ok();
            return Err(gatt_failure(status, protocol, "turning its values on"));
        }
        Ok(())
    }
}

impl Drop for WindowsGatt {
    fn drop(&mut self) {
        let _com = Apartment::enter();
        for (service, held) in self.objects.drain(..) {
            for characteristic in held {
                if let Some(token) = characteristic
                    .token
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    let _ = characteristic.characteristic.RemoveValueChanged(token);
                    let _ = characteristic
                        .characteristic
                        .WriteClientCharacteristicConfigurationDescriptorAsync(
                            GattClientCharacteristicConfigurationDescriptorValue::None,
                        );
                }
            }
            let _ = service.Close();
        }
        if let Some(token) = self.connection_token.take() {
            let _ = self.device.RemoveConnectionStatusChanged(token);
        }
        let _ = self.session.SetMaintainConnection(false);
        let _ = self.session.Close();
        let _ = self.device.Close();
    }
}

/// An RFCOMM connection's socket.
struct WindowsRfcomm {
    socket: StreamSocket,
    writer: Mutex<DataWriter>,
    open: Arc<AtomicBool>,
}

impl RfcommStream for WindowsRfcomm {
    fn write(&self, data: &[u8]) -> Result<(), String> {
        let _com = Apartment::enter();
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer
            .WriteBytes(data)
            .map_err(|e| format!("writing: {e}"))?;
        writer
            .StoreAsync()
            .and_then(|op| op.join())
            .map_err(|e| format!("writing: {e}"))?;
        Ok(())
    }
}

impl Drop for WindowsRfcomm {
    fn drop(&mut self) {
        // The reader's wait ends with the socket; the core already knows it is closed.
        self.open.store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = self.socket.Close();
    }
}
