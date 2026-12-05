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
//! - pairing: `DeviceInformationCustomPairing`, which confirms consent and numeric comparison
//!   in one dialog of the window manager's own; a device that needs a PIN typed in falls back
//!   to `DeviceInformationPairing.PairAsync`, which shows Windows' own prompt;
//! - a connection the stack waits for: the `GattSession` keeps asking Windows to connect, and
//!   the device's `ConnectionStatusChanged` says when it came in reach;
//! - the peripheral role: the database the stack serves as one `GattServiceProvider` for each
//!   service, every central's read, write and subscription passed to the stack and answered
//!   from it, notifications with `NotifyValueForSubscribedClientAsync`, and each advertising
//!   set as the providers' own advertising (connectable, with the services the set lists) and
//!   a `BluetoothLEAdvertisementPublisher` for the rest of its data. Each characteristic and
//!   descriptor asks a central for the protection the stack gives it (its read and write
//!   `GattProtectionLevel`), and each request tells the stack how the central's connection is
//!   protected, from that level and the central's `DeviceInformationPairing.ProtectionLevel`.
//!
//! Nothing of it runs while the Android does not use Bluetooth: the core makes this object when
//! use starts and drops it when use ends, which stops every watcher, scan and connection.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use dsa_host_core::bluetooth::server::{self, Log, Make};
use dsa_host_core::bluetooth::{
    advertised_services, central_link_security, read_protection, sdp_rfcomm_channel,
    write_protection, AdapterState, Address, AddressType, Advertisement, Advertiser, CentralAsk,
    CentralRequest, ClassicDevice, EventSink, Failure, GattCharacteristic, GattLink, GattServer,
    GattService, GattTarget, HostBluetooth, HostDevice, HostEvent, LinkEvent, LinkPreference,
    LinkSecurity, LinkSink, Outcome, Radio, RfcommService, RfcommStream, ServedService,
    ServerEvent, ServerSink, StreamEvent, StreamSink, Subscription, Transport, Uuid, Wait,
    ATT_UNLIKELY_ERROR, PROPERTY_INDICATE, PROPERTY_NOTIFY,
};
use dsa_host_core::ui_text::bluetooth_pairing::pairing_question_text;
use dsa_host_core::ui_text::fill;
use dsa_transport::Connector;
use windows::core::{IInspectable, GUID};
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisement, BluetoothLEAdvertisementDataSection,
    BluetoothLEAdvertisementPublisher, BluetoothLEAdvertisementReceivedEventArgs,
    BluetoothLEAdvertisementType, BluetoothLEAdvertisementWatcher, BluetoothLEScanningMode,
};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic as WinCharacteristic, GattCharacteristicProperties,
    GattClientCharacteristicConfigurationDescriptorValue, GattCommunicationStatus, GattDescriptor,
    GattDeviceService, GattLocalCharacteristic, GattLocalCharacteristicParameters,
    GattLocalDescriptor, GattLocalDescriptorParameters, GattProtectionLevel,
    GattReadRequestedEventArgs, GattServiceProvider, GattServiceProviderAdvertisingParameters,
    GattSession, GattSessionStatus, GattSessionStatusChangedEventArgs, GattSubscribedClient,
    GattValueChangedEventArgs, GattWriteOption, GattWriteRequestedEventArgs,
};
use windows::Devices::Bluetooth::Rfcomm::RfcommDeviceService;
use windows::Devices::Bluetooth::{
    BluetoothAdapter, BluetoothAddressType, BluetoothCacheMode, BluetoothConnectionStatus,
    BluetoothDevice, BluetoothError, BluetoothLEDevice, BluetoothLEPreferredConnectionParameters,
    BluetoothLEPreferredConnectionParametersRequest,
};
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationCustomPairing, DeviceInformationPairing,
    DeviceInformationUpdate, DevicePairingKinds, DevicePairingProtectionLevel,
    DevicePairingRequestedEventArgs, DevicePairingResultStatus, DeviceWatcher,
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
    /// The database the guest serves, as Windows publishes it, while it does.
    published: Arc<Mutex<Option<Arc<Published>>>>,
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
            published: Arc::new(Mutex::new(None)),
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
        let _ = self.published.lock().map(|mut p| p.take());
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
            peripheral: self.adapter.IsPeripheralRoleSupported().unwrap_or(false),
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
        wait: Option<Wait>,
        events: LinkSink,
    ) -> Result<Box<dyn GattLink>, Failure> {
        let _com = Apartment::enter();
        let device = BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(
            address,
            win_address_type(address_type),
        )
        .and_then(|op| op.join())
        .map_err(|e| Failure::new(Outcome::NotFound, format!("Windows does not reach it: {e}")))?;
        // The session keeps the connection while Android has it, as a phone's would; while
        // the device is out of reach it keeps Windows connecting to it.
        let session = device
            .BluetoothDeviceId()
            .and_then(|id| GattSession::FromDeviceIdAsync(&id))
            .and_then(|op| op.join())
            .map_err(|e| failed("opening its GATT session", e))?;
        let _ = session.SetMaintainConnection(true);
        if let Some(wait) = wait {
            if let Err(failure) = wait_for_connection(&device, &wait) {
                let _ = session.SetMaintainConnection(false);
                let _ = session.Close();
                let _ = device.Close();
                return Err(failure);
            }
        }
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
            preference: Mutex::new(None),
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
        let name = info.Name().map(|n| n.to_string()).unwrap_or_default();
        let status = pair_in_one_dialog(&pairing, &name)?;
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

    fn serve(
        &self,
        services: &[ServedService],
        events: ServerSink,
    ) -> Result<Box<dyn GattServer>, String> {
        let _com = Apartment::enter();
        // The one before goes first: a service is published once.
        *self.published.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let published = Arc::new(Published::publish(services, events)?);
        *self.published.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&published));
        Ok(Box::new(WindowsServer {
            published,
            slot: Arc::clone(&self.published),
        }))
    }

    fn advertise(
        &self,
        set: u32,
        advertisement: &Advertisement,
    ) -> Result<Box<dyn Advertiser>, String> {
        let _com = Apartment::enter();
        let sections = advertisement.sections();
        let listed = advertised_services(&sections);
        let published = self
            .published
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // A connectable set makes the database's services connectable, as a phone's
        // connectable advertisement lets a central connect and find every service, and offers
        // the services it lists: Windows advertises those itself.
        let mut offered = Vec::new();
        let mut offering = None;
        if advertisement.connectable {
            if let Some(published) = &published {
                offered = published
                    .services
                    .iter()
                    .map(|s| s.uuid)
                    .filter(|uuid| listed.contains(uuid))
                    .collect();
                published
                    .offer(set, offered.clone())
                    .map_err(|e| format!("offering the database: {e}"))?;
                offering = Some(Arc::clone(published));
            }
        }
        let rest: Vec<(u8, Vec<u8>)> = sections
            .into_iter()
            .filter(|(kind, _)| !reserved_by_windows(*kind))
            .filter(|(kind, _)| offered.is_empty() || !lists_services(*kind))
            .collect();
        let mut advertiser = WindowsAdvertiser {
            publisher: None,
            set,
            offering,
        };
        if !rest.is_empty() {
            advertiser.publisher =
                Some(publisher_of(&rest).map_err(|e| format!("advertising its data: {e}"))?);
        }
        if advertiser.publisher.is_none() && advertiser.offering.is_none() {
            return Err(
                "the set carries nothing Windows can advertise: Windows sets the flags, the \
                 name and the transmit power itself"
                    .into(),
            );
        }
        Ok(Box::new(advertiser))
    }
}

/// Waits until Windows has connected to `device`, from its `ConnectionStatusChanged`, or until
/// `wait` is cancelled.
fn wait_for_connection(device: &BluetoothLEDevice, wait: &Wait) -> Result<(), Failure> {
    let arrived = wait.clone();
    let handler = TypedEventHandler::<BluetoothLEDevice, IInspectable>::new(move |device, _| {
        if let Some(device) = device.as_ref() {
            if device.ConnectionStatus()? == BluetoothConnectionStatus::Connected {
                arrived.arrive();
            }
        }
        Ok(())
    });
    let token = device
        .ConnectionStatusChanged(&handler)
        .map_err(|e| failed("following its connection", e))?;
    // Connected before the handler was in place: no change will come.
    if device.ConnectionStatus().ok() == Some(BluetoothConnectionStatus::Connected) {
        wait.arrive();
    }
    let came = wait.wait();
    let _ = device.RemoveConnectionStatusChanged(token);
    if came {
        Ok(())
    } else {
        Err(Failure::new(
            Outcome::Failed,
            "Android no longer waited for it",
        ))
    }
}

/// Pairs through `DeviceInformationCustomPairing`, which asks the user once in the window
/// manager's own dialog for consent or to compare a code. A device that needs a PIN typed in
/// or shown is paired with Windows' own prompt instead, as `PairAsync` shows it.
fn pair_in_one_dialog(
    pairing: &DeviceInformationPairing,
    name: &str,
) -> Result<DevicePairingResultStatus, Failure> {
    let custom: DeviceInformationCustomPairing =
        pairing.Custom().map_err(|e| failed("pairing", e))?;
    let device = name.to_string();
    let handler = TypedEventHandler::<
        DeviceInformationCustomPairing,
        DevicePairingRequestedEventArgs,
    >::new(move |_, args| {
        let Some(args) = args.as_ref() else {
            return Ok(());
        };
        let deferral = args.GetDeferral()?;
        let kind = args.PairingKind()?;
        let code = if kind == DevicePairingKinds::ConfirmPinMatch {
            Some(args.Pin()?.to_string())
        } else {
            None
        };
        if ask_to_pair(&device, code.as_deref()) {
            args.Accept()?;
        }
        deferral.Complete()?;
        Ok(())
    });
    let token = custom
        .PairingRequested(&handler)
        .map_err(|e| failed("pairing", e))?;
    let kinds = DevicePairingKinds(
        DevicePairingKinds::ConfirmOnly.0 | DevicePairingKinds::ConfirmPinMatch.0,
    );
    let result = custom
        .PairWithProtectionLevelAsync(kinds, DevicePairingProtectionLevel::Default)
        .and_then(|op| op.join());
    let _ = custom.RemovePairingRequested(token);
    let status = result
        .and_then(|r| r.Status())
        .map_err(|e| failed("pairing", e))?;
    if status != DevicePairingResultStatus::RequiredHandlerNotRegistered {
        return Ok(status);
    }
    // The device needs a PIN typed in or shown: Windows asks for it itself.
    pairing
        .PairAsync()
        .and_then(|op| op.join())
        .and_then(|r| r.Status())
        .map_err(|e| failed("pairing", e))
}

/// Asks the user whether to pair with `device`, comparing `code` when the device shows one.
fn ask_to_pair(device: &str, code: Option<&str>) -> bool {
    use crate::compositor::fluent_dialog::{self, Answer, DialogText};
    let words = pairing_question_text(crate::ui_language::user_language());
    let body = match code {
        Some(code) => fill(words.compare, &[("code", code)]),
        None => words.consent.to_string(),
    };
    let text = DialogText {
        title: fill(words.heading, &[("device", device)]),
        body,
        check: None,
        primary: words.pair.to_string(),
        secondary: words.cancel.to_string(),
        keys: [None, None, None],
    };
    matches!(
        fluent_dialog::show(fluent_dialog::Request {
            text: &text,
            timeout: Some(PAIRING_ANSWER_WITHIN),
        }),
        Answer::Confirmed { .. }
    )
}

/// How long the pairing question waits for the user: a device stops waiting for a pairing
/// after about half a minute.
const PAIRING_ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_secs(30);

/// The id Windows names a central's session by.
fn session_id(session: &GattSession) -> Option<String> {
    session
        .DeviceId()
        .and_then(|id| id.Id())
        .map(|id| id.to_string())
        .ok()
}

/// A remote central connected to the database, as Windows names it.
struct Central {
    address: Address,
    address_type: AddressType,
    session: GattSession,
    token: i64,
}

/// The centrals connected to the database, by their session's id, and where their requests
/// go.
struct Centrals {
    connected: Mutex<HashMap<String, Central>>,
    events: ServerSink,
}

impl Centrals {
    /// The central of `session`, and its ATT MTU. A session seen for the first time is
    /// followed until it closes, when the guest hears the central is gone.
    fn of(self: &Arc<Self>, session: &GattSession) -> Option<(Address, AddressType, u16)> {
        let mtu = session.MaxPduSize().unwrap_or(23);
        let id = session_id(session)?;
        if let Some(known) = self
            .connected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
        {
            return Some((known.address, known.address_type, mtu));
        }
        let device = BluetoothLEDevice::FromIdAsync(&windows::core::HSTRING::from(id.as_str()))
            .and_then(|op| op.join())
            .ok()?;
        let address = device.BluetoothAddress().ok()?;
        let address_type = device
            .BluetoothAddressType()
            .map(address_type_of)
            .unwrap_or(AddressType::Public);
        let _ = device.Close();
        let centrals = Arc::downgrade(self);
        let closed_id = id.clone();
        let handler = TypedEventHandler::<GattSession, GattSessionStatusChangedEventArgs>::new(
            move |_, args| {
                let closed = args
                    .as_ref()
                    .is_some_and(|a| a.Status().ok() == Some(GattSessionStatus::Closed));
                if closed {
                    if let Some(centrals) = centrals.upgrade() {
                        let gone = centrals
                            .connected
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&closed_id);
                        if let Some(gone) = gone {
                            let _ = gone.session.RemoveSessionStatusChanged(gone.token);
                            (centrals.events)(ServerEvent::Gone(gone.address));
                        }
                    }
                }
                Ok(())
            },
        );
        let token = session.SessionStatusChanged(&handler).ok()?;
        self.connected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id,
                Central {
                    address,
                    address_type,
                    session: session.clone(),
                    token,
                },
            );
        Some((address, address_type, mtu))
    }

    /// The session id of the central at `address`, while it is connected.
    fn id_of(&self, address: Address) -> Option<String> {
        self.connected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(_, c)| c.address == address)
            .map(|(id, _)| id.clone())
    }

    fn address_of(&self, id: &str) -> Option<(Address, AddressType)> {
        self.connected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|c| (c.address, c.address_type))
    }
}

impl Drop for Centrals {
    fn drop(&mut self) {
        for (_, central) in self
            .connected
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
        {
            let _ = central.session.RemoveSessionStatusChanged(central.token);
        }
    }
}

/// Hands a read of the attribute at the stack's `handle` to the guest, and answers it from
/// what the guest answers. `permissions` are the stack's of the attribute.
fn read_requested(
    centrals: &Arc<Centrals>,
    handle: u16,
    permissions: u16,
    args: &GattReadRequestedEventArgs,
) -> windows::core::Result<()> {
    let deferral = args.GetDeferral()?;
    let request = args.GetRequestAsync()?.join()?;
    let session = args.Session()?;
    let Some((central, central_type, mtu)) = centrals.of(&session) else {
        request.RespondWithProtocolError(ATT_UNLIKELY_ERROR)?;
        return deferral.Complete();
    };
    let offset = u16::try_from(request.Offset()?).unwrap_or(u16::MAX);
    (centrals.events)(ServerEvent::Request(CentralRequest {
        central,
        central_type,
        handle,
        ask: CentralAsk::Read { offset },
        mtu,
        security: link_security(&session, read_protection(permissions)),
        respond: Box::new(move |answer| {
            let _ = match answer {
                Ok(value) => buffer_of(&value).and_then(|b| request.RespondWithValue(&b)),
                Err(code) => request.RespondWithProtocolError(code),
            };
            let _ = deferral.Complete();
        }),
    }));
    Ok(())
}

/// Hands a write of the attribute at the stack's `handle` to the guest, and answers it from
/// what the guest answers (a write without response is answered by nobody). `permissions`
/// are the stack's of the attribute.
fn write_requested(
    centrals: &Arc<Centrals>,
    handle: u16,
    permissions: u16,
    args: &GattWriteRequestedEventArgs,
) -> windows::core::Result<()> {
    let deferral = args.GetDeferral()?;
    let request = args.GetRequestAsync()?.join()?;
    let session = args.Session()?;
    let with_response = request.Option()? == GattWriteOption::WriteWithResponse;
    let Some((central, central_type, mtu)) = centrals.of(&session) else {
        if with_response {
            request.RespondWithProtocolError(ATT_UNLIKELY_ERROR)?;
        }
        return deferral.Complete();
    };
    let value = bytes_of(&request.Value()?)?;
    let offset = u16::try_from(request.Offset()?).unwrap_or(u16::MAX);
    (centrals.events)(ServerEvent::Request(CentralRequest {
        central,
        central_type,
        handle,
        ask: CentralAsk::Write {
            value,
            offset,
            with_response,
        },
        mtu,
        security: link_security(&session, write_protection(permissions)),
        respond: Box::new(move |answer| {
            if with_response {
                let _ = match answer {
                    Ok(_) => request.Respond(),
                    Err(code) => request.RespondWithProtocolError(code),
                };
            }
            let _ = deferral.Complete();
        }),
    }));
    Ok(())
}

/// The level at which Windows asks a central for `security` before it raises a read or write
/// request: a central that does not meet it is refused by Windows, and pairs (or encrypts with
/// the key it has) before it asks again.
fn protection_level(security: LinkSecurity) -> GattProtectionLevel {
    match security {
        LinkSecurity::None => GattProtectionLevel::Plain,
        LinkSecurity::Encrypted => GattProtectionLevel::EncryptionRequired,
        LinkSecurity::Authenticated => GattProtectionLevel::EncryptionAndAuthenticationRequired,
    }
}

/// How the connection of `session`'s central is protected, for a request Windows let through
/// only with `required` protection. Windows says nothing of a link's encryption itself; what
/// is known is the level it asked for, and the key it keeps for the central, whose
/// `DeviceInformationPairing.ProtectionLevel` says whether its pairing protected from a man in
/// the middle. The key is looked up only for a request that had to be encrypted.
fn link_security(session: &GattSession, required: LinkSecurity) -> LinkSecurity {
    if required == LinkSecurity::None {
        return LinkSecurity::None;
    }
    central_link_security(required, session_bond(session))
}

/// The protection of the key Windows keeps for `session`'s central, or None when it is not
/// paired.
fn session_bond(session: &GattSession) -> Option<LinkSecurity> {
    let id = session_id(session)?;
    let device = BluetoothLEDevice::FromIdAsync(&windows::core::HSTRING::from(id.as_str()))
        .and_then(|op| op.join())
        .ok()?;
    let pairing = device.DeviceInformation().and_then(|d| d.Pairing());
    let _ = device.Close();
    let pairing = pairing.ok()?;
    if !pairing.IsPaired().unwrap_or(false) {
        return None;
    }
    let authenticated = pairing.ProtectionLevel().ok()
        == Some(DevicePairingProtectionLevel::EncryptionAndAuthentication);
    Some(if authenticated {
        LinkSecurity::Authenticated
    } else {
        LinkSecurity::Encrypted
    })
}

/// A characteristic of the published database.
struct Provided {
    value_handle: u16,
    local: GattLocalCharacteristic,
    tokens: Vec<i64>,
    descriptors: Vec<(GattLocalDescriptor, i64, i64)>,
}

/// A service of the published database, as one provider.
struct ProvidedService {
    uuid: Uuid,
    provider: GattServiceProvider,
    characteristics: Vec<Provided>,
    /// How Windows publishes it now (connectable, discoverable), or None before it does.
    published_as: Mutex<Option<(bool, bool)>>,
}

impl ProvidedService {
    /// Publishes the service. `StartAdvertising` is what puts a provider's service in the
    /// database a central discovers; `IsConnectable` has Windows send a connectable
    /// advertisement, and `IsDiscoverable` puts the service's UUID (and the name) in it
    /// (learn.microsoft.com, "Bluetooth GATT Server"). With neither, the service is published
    /// for centrals connected already and Windows advertises nothing for it, as on a phone
    /// whose app serves GATT without advertising. Nothing is done when it is published so
    /// already.
    fn publish_as(&self, connectable: bool, discoverable: bool) -> windows::core::Result<()> {
        let mut now = self.published_as.lock().unwrap_or_else(|e| e.into_inner());
        if *now == Some((connectable, discoverable)) {
            return Ok(());
        }
        if now.is_some() {
            let _ = self.provider.StopAdvertising();
        }
        let parameters = GattServiceProviderAdvertisingParameters::new()?;
        parameters.SetIsConnectable(connectable)?;
        parameters.SetIsDiscoverable(discoverable && connectable)?;
        self.provider.StartAdvertisingWithParameters(&parameters)?;
        *now = Some((connectable, discoverable));
        Ok(())
    }
}

/// The database the guest serves, published.
struct Published {
    services: Vec<ProvidedService>,
    centrals: Arc<Centrals>,
    /// The connectable advertising sets that run now, by set, with the services each lists.
    offers: Mutex<HashMap<u32, Vec<Uuid>>>,
}

impl Published {
    /// Connectable set `set` runs and lists `listed`: every service becomes connectable, and
    /// the listed ones discoverable.
    fn offer(&self, set: u32, listed: Vec<Uuid>) -> windows::core::Result<()> {
        let mut offers = self.offers.lock().unwrap_or_else(|e| e.into_inner());
        offers.insert(set, listed);
        self.apply(&offers)
    }

    /// Connectable set `set` stopped: the services go back to being published only, unless
    /// another connectable set runs.
    fn withdraw(&self, set: u32) {
        let mut offers = self.offers.lock().unwrap_or_else(|e| e.into_inner());
        offers.remove(&set);
        let _ = self.apply(&offers);
    }

    fn apply(&self, offers: &HashMap<u32, Vec<Uuid>>) -> windows::core::Result<()> {
        let connectable = !offers.is_empty();
        for service in &self.services {
            let discoverable = offers.values().any(|listed| listed.contains(&service.uuid));
            service.publish_as(connectable, discoverable)?;
        }
        Ok(())
    }
}

impl Published {
    /// Publishes `services`. Secondary services are not published: Windows has no way to.
    fn publish(services: &[ServedService], events: ServerSink) -> Result<Published, String> {
        let centrals = Arc::new(Centrals {
            connected: Mutex::new(HashMap::new()),
            events,
        });
        let mut published = Published {
            services: Vec::new(),
            centrals: Arc::clone(&centrals),
            offers: Mutex::new(HashMap::new()),
        };
        for service in services.iter().filter(|s| s.primary) {
            let result = GattServiceProvider::CreateAsync(guid_of(service.uuid))
                .and_then(|op| op.join())
                .map_err(|e| format!("making the service {}: {e}", service.uuid.text()))?;
            if result.Error().ok() != Some(BluetoothError::Success) {
                return Err(format!(
                    "Windows refused the service {}",
                    service.uuid.text()
                ));
            }
            let provider = result
                .ServiceProvider()
                .map_err(|e| format!("making the service: {e}"))?;
            let local = provider
                .Service()
                .map_err(|e| format!("making the service: {e}"))?;
            let mut characteristics = Vec::new();
            for characteristic in &service.characteristics {
                // Broadcast, signed writes and extended properties are the stack's own; Windows
                // declares the rest.
                let properties = u32::from(characteristic.properties) & 0x3e;
                let parameters = GattLocalCharacteristicParameters::new()
                    .map_err(|e| format!("a characteristic: {e}"))?;
                parameters
                    .SetCharacteristicProperties(GattCharacteristicProperties(properties))
                    .and_then(|()| {
                        parameters.SetReadProtectionLevel(protection_level(read_protection(
                            characteristic.permissions,
                        )))
                    })
                    .and_then(|()| {
                        parameters.SetWriteProtectionLevel(protection_level(write_protection(
                            characteristic.permissions,
                        )))
                    })
                    .map_err(|e| format!("a characteristic: {e}"))?;
                let made = local
                    .CreateCharacteristicAsync(guid_of(characteristic.uuid), &parameters)
                    .and_then(|op| op.join())
                    .and_then(|r| r.Characteristic())
                    .map_err(|e| {
                        format!("the characteristic {}: {e}", characteristic.uuid.text())
                    })?;
                let value_handle = characteristic.value_handle;
                let permissions = characteristic.permissions;
                let mut tokens = Vec::new();
                let on_read = Arc::clone(&centrals);
                tokens.push(
                    made.ReadRequested(&TypedEventHandler::<
                        GattLocalCharacteristic,
                        GattReadRequestedEventArgs,
                    >::new(move |_, args| {
                        match args.as_ref() {
                            Some(args) => read_requested(&on_read, value_handle, permissions, args),
                            None => Ok(()),
                        }
                    }))
                    .map_err(|e| format!("a characteristic's reads: {e}"))?,
                );
                let on_write = Arc::clone(&centrals);
                tokens.push(
                    made.WriteRequested(&TypedEventHandler::<
                        GattLocalCharacteristic,
                        GattWriteRequestedEventArgs,
                    >::new(move |_, args| {
                        match args.as_ref() {
                            Some(args) => {
                                write_requested(&on_write, value_handle, permissions, args)
                            }
                            None => Ok(()),
                        }
                    }))
                    .map_err(|e| format!("a characteristic's writes: {e}"))?,
                );
                let indicates = characteristic.properties & PROPERTY_INDICATE != 0
                    && characteristic.properties & PROPERTY_NOTIFY == 0;
                let subscribed = Arc::new(Mutex::new(HashSet::new()));
                if characteristic.properties & (PROPERTY_NOTIFY | PROPERTY_INDICATE) != 0 {
                    let on_change = Arc::clone(&centrals);
                    let seen = Arc::clone(&subscribed);
                    tokens.push(
                        made.SubscribedClientsChanged(&TypedEventHandler::<
                            GattLocalCharacteristic,
                            IInspectable,
                        >::new(
                            move |local, _| {
                                if let Some(local) = local.as_ref() {
                                    subscriptions_changed(
                                        &on_change,
                                        value_handle,
                                        indicates,
                                        local,
                                        &seen,
                                    )?;
                                }
                                Ok(())
                            },
                        ))
                        .map_err(|e| format!("a characteristic's subscriptions: {e}"))?,
                    );
                }
                let mut descriptors = Vec::new();
                for descriptor in &characteristic.descriptors {
                    let parameters = GattLocalDescriptorParameters::new()
                        .map_err(|e| format!("a descriptor: {e}"))?;
                    let _ = parameters.SetReadProtectionLevel(protection_level(read_protection(
                        descriptor.permissions,
                    )));
                    let _ = parameters.SetWriteProtectionLevel(protection_level(write_protection(
                        descriptor.permissions,
                    )));
                    let Ok(made) = made
                        .CreateDescriptorAsync(guid_of(descriptor.uuid), &parameters)
                        .and_then(|op| op.join())
                        .and_then(|r| r.Descriptor())
                    else {
                        // A descriptor Windows keeps itself (the user description, the
                        // presentation format): Windows answers it.
                        continue;
                    };
                    let handle = descriptor.handle;
                    let permissions = descriptor.permissions;
                    let on_read = Arc::clone(&centrals);
                    let read = made
                        .ReadRequested(&TypedEventHandler::<
                            GattLocalDescriptor,
                            GattReadRequestedEventArgs,
                        >::new(move |_, args| {
                            match args.as_ref() {
                                Some(args) => read_requested(&on_read, handle, permissions, args),
                                None => Ok(()),
                            }
                        }))
                        .map_err(|e| format!("a descriptor's reads: {e}"))?;
                    let on_write = Arc::clone(&centrals);
                    let write = made
                        .WriteRequested(&TypedEventHandler::<
                            GattLocalDescriptor,
                            GattWriteRequestedEventArgs,
                        >::new(move |_, args| match args
                            .as_ref()
                        {
                            Some(args) => write_requested(&on_write, handle, permissions, args),
                            None => Ok(()),
                        }))
                        .map_err(|e| format!("a descriptor's writes: {e}"))?;
                    descriptors.push((made, read, write));
                }
                characteristics.push(Provided {
                    value_handle,
                    local: made,
                    tokens,
                    descriptors,
                });
            }
            let provided = ProvidedService {
                uuid: service.uuid,
                provider,
                characteristics,
                published_as: Mutex::new(None),
            };
            // Published as the app added it, whether or not it advertises.
            provided
                .publish_as(false, false)
                .map_err(|e| format!("publishing the service {}: {e}", service.uuid.text()))?;
            published.services.push(provided);
        }
        Ok(published)
    }
}

impl Drop for Published {
    fn drop(&mut self) {
        for service in self.services.drain(..) {
            let _ = service.provider.StopAdvertising();
            for characteristic in service.characteristics {
                let mut tokens = characteristic.tokens.into_iter();
                if let Some(token) = tokens.next() {
                    let _ = characteristic.local.RemoveReadRequested(token);
                }
                if let Some(token) = tokens.next() {
                    let _ = characteristic.local.RemoveWriteRequested(token);
                }
                if let Some(token) = tokens.next() {
                    let _ = characteristic.local.RemoveSubscribedClientsChanged(token);
                }
                for (descriptor, read, write) in characteristic.descriptors {
                    let _ = descriptor.RemoveReadRequested(read);
                    let _ = descriptor.RemoveWriteRequested(write);
                }
            }
        }
    }
}

/// Tells the guest which centrals subscribed to, or left, a characteristic since last time.
/// Windows keeps the client configuration itself and says only who is subscribed.
fn subscriptions_changed(
    centrals: &Arc<Centrals>,
    value_handle: u16,
    indicates: bool,
    local: &GattLocalCharacteristic,
    seen: &Mutex<HashSet<String>>,
) -> windows::core::Result<()> {
    let mut now = HashMap::new();
    for client in local.SubscribedClients()? {
        if let Ok(session) = client.Session() {
            if let Some(id) = session_id(&session) {
                now.insert(id, session);
            }
        }
    }
    let mut before = seen.lock().unwrap_or_else(|e| e.into_inner());
    let on = if indicates {
        Subscription::Indicate
    } else {
        Subscription::Notify
    };
    let mut told = Vec::new();
    for (id, session) in &now {
        if !before.contains(id) {
            if let Some((central, central_type, mtu)) = centrals.of(session) {
                told.push((central, central_type, mtu, on));
            }
        }
    }
    for id in before.iter().filter(|id| !now.contains_key(*id)) {
        if let Some((central, central_type)) = centrals.address_of(id) {
            told.push((central, central_type, 23, Subscription::Off));
        }
    }
    *before = now.into_keys().collect();
    drop(before);
    for (central, central_type, mtu, subscription) in told {
        (centrals.events)(ServerEvent::Request(CentralRequest {
            central,
            central_type,
            handle: value_handle,
            ask: CentralAsk::Subscribe(subscription),
            mtu,
            // Windows answers the client configuration itself and says nothing of what it
            // asked of the central for it, so nothing is known of its connection.
            security: LinkSecurity::None,
            // Windows already answered the central.
            respond: Box::new(|_| {}),
        }));
    }
    Ok(())
}

/// The guest's database while Windows publishes it. Dropping it takes it down.
struct WindowsServer {
    published: Arc<Published>,
    slot: Arc<Mutex<Option<Arc<Published>>>>,
}

impl GattServer for WindowsServer {
    fn notify(
        &self,
        central: Address,
        value_handle: u16,
        value: &[u8],
        _indication: bool,
    ) -> Result<(), Failure> {
        let _com = Apartment::enter();
        let characteristic = self
            .published
            .services
            .iter()
            .flat_map(|s| &s.characteristics)
            .find(|c| c.value_handle == value_handle)
            .ok_or_else(|| Failure::new(Outcome::NotFound, "no such characteristic"))?;
        let id = self
            .published
            .centrals
            .id_of(central)
            .ok_or_else(|| Failure::new(Outcome::NotFound, "the central is not connected"))?;
        let client: GattSubscribedClient = characteristic
            .local
            .SubscribedClients()
            .map_err(|e| failed("finding the subscription", e))?
            .into_iter()
            .find(|c| {
                c.Session().ok().as_ref().and_then(session_id).as_deref() == Some(id.as_str())
            })
            .ok_or_else(|| Failure::new(Outcome::NotFound, "the central is not subscribed"))?;
        // Windows notifies or indicates as the central asked, and waits for an indication's
        // confirmation.
        let buffer = buffer_of(value).map_err(|e| failed("notifying", e))?;
        let result = characteristic
            .local
            .NotifyValueForSubscribedClientAsync(&buffer, &client)
            .and_then(|op| op.join())
            .map_err(|e| failed("notifying", e))?;
        let status = result.Status().map_err(|e| failed("notifying", e))?;
        if status != GattCommunicationStatus::Success {
            let protocol = result.ProtocolError().and_then(|p| p.Value()).ok();
            return Err(gatt_failure(status, protocol, "notifying"));
        }
        Ok(())
    }
}

impl Drop for WindowsServer {
    fn drop(&mut self) {
        let _com = Apartment::enter();
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .as_ref()
            .is_some_and(|now| Arc::ptr_eq(now, &self.published))
        {
            *slot = None;
        }
    }
}

/// The AD types Windows sets itself in what it advertises: the flags, the local name and the
/// transmit power.
fn reserved_by_windows(kind: u8) -> bool {
    matches!(kind, 0x01 | 0x08 | 0x09 | 0x0a)
}

/// The AD types that list service UUIDs.
fn lists_services(kind: u8) -> bool {
    (0x02..=0x07).contains(&kind)
}

/// One of the guest's advertising sets while Windows advertises it.
struct WindowsAdvertiser {
    publisher: Option<BluetoothLEAdvertisementPublisher>,
    /// The set, as the stack numbers it.
    set: u32,
    /// The database a connectable set offers, as it was when the set started.
    offering: Option<Arc<Published>>,
}

impl Advertiser for WindowsAdvertiser {}

impl Drop for WindowsAdvertiser {
    fn drop(&mut self) {
        let _com = Apartment::enter();
        if let Some(publisher) = self.publisher.take() {
            let _ = publisher.Stop();
        }
        if let Some(published) = self.offering.take() {
            published.withdraw(self.set);
        }
    }
}

/// Starts a publisher of `sections`, extended when they do not fit a legacy advertisement.
fn publisher_of(
    sections: &[(u8, Vec<u8>)],
) -> windows::core::Result<BluetoothLEAdvertisementPublisher> {
    let advertisement = BluetoothLEAdvertisement::new()?;
    let list = advertisement.DataSections()?;
    let mut length = 3; // the flags Windows adds
    for (kind, data) in sections {
        let section = BluetoothLEAdvertisementDataSection::Create(*kind, &buffer_of(data)?)?;
        list.Append(&section)?;
        length += 2 + data.len();
    }
    let publisher = BluetoothLEAdvertisementPublisher::Create(&advertisement)?;
    if length > 31 {
        publisher.SetUseExtendedAdvertisement(true)?;
    }
    publisher.Start()?;
    Ok(publisher)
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
    /// The connection parameters the stack last wished for, which last while their request
    /// is held.
    preference: Mutex<Option<BluetoothLEPreferredConnectionParametersRequest>>,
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

    /// `RequestPreferredConnectionParameters`, which Windows 11 has; on an older Windows the
    /// connection keeps the parameters Windows picked.
    fn prefer(&self, preference: LinkPreference) -> Result<(), Failure> {
        let _com = Apartment::enter();
        let parameters = match preference {
            LinkPreference::Throughput => {
                BluetoothLEPreferredConnectionParameters::ThroughputOptimized()
            }
            LinkPreference::Balanced => BluetoothLEPreferredConnectionParameters::Balanced(),
            LinkPreference::Power => BluetoothLEPreferredConnectionParameters::PowerOptimized(),
        }
        .map_err(|e| failed("choosing the connection's parameters", e))?;
        let request = self
            .device
            .RequestPreferredConnectionParameters(&parameters)
            .map_err(|e| failed("asking for the connection's parameters", e))?;
        let before = self
            .preference
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(request);
        if let Some(before) = before {
            let _ = before.Close();
        }
        Ok(())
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
        if let Some(request) = self
            .preference
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = request.Close();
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
