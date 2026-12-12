//! The checked-in protocol vectors, against the generated Rust codec.
//!
//! `dsa/protocol/vectors/control.vectors` holds, for each named case, the bytes of one
//! Envelope. The Java and C++ tests build the same cases and must produce the same bytes.
//! Set `DSA_WRITE_VECTORS=1` to rewrite the file from the cases below (then rerun every
//! language's tests).

use std::collections::BTreeMap;
use std::path::PathBuf;

use dsa_protocol::control::DisplaySize;
use dsa_protocol::control::{
    envelope::Body, AccessibilityAction, AccessibilityActionResult, AccessibilityAnnouncement,
    AccessibilityListening, AccessibilityNode, AccessibilityTree, AccessibilityWatch,
    AgentConnected, ApkChunk, AppInfo, AuthChallenge, AuthProof, CancelInstall, ClipboardImage,
    ClipboardSharing, ClipboardText, ClockAnswer, ClockProbe, CloseTask, DeviceIdle, Envelope,
    FileAction, FileChunk, FileProgress, GuestBoot, GuestMemory, GuestNotification, Hello,
    HelloAccepted, HelloRejected, ImeCommit, ImeComposition, ImeCursor, ImeEditor, ImeInputKind,
    ImeSetComposingRegion, ImeSetSelection, InstallApk, InstallPart, InstallProgress,
    InstallResult, InstallStatus, KeyAction, KeyEvent, LaunchApp, LinkHandling, NodeAction,
    NodeRange, NotificationClicked, NotificationDismissed, NotificationRemoved, OpenFile, OpenLink,
    PackageState, PointerAction, PointerEvent, PointerTool, PowerHint, PowerHintKind, PowerState,
    ProcessMemory, QueryPackage, Rect, RejectReason, RequestGuestMemory, RequestTaskFrame,
    ResizeTask, Role, ScreenState, SetOverlayDensity, SetTaskDensity, TaskFrames, TaskRemoved,
    TaskUpdated,
};
use dsa_protocol::control::{
    AddWidget, ListWidgetProviders, ReconfigureWidget, RemoveWidget, ResizeWidget, WidgetAdded,
    WidgetFrame, WidgetList, WidgetPointer, WidgetProvider, WidgetProviders, WidgetReconfigured,
    WidgetUpdated,
};
use dsa_protocol::control::{
    BluetoothAddressType, BluetoothAdvertise, BluetoothCentralAnswer, BluetoothCentralGone,
    BluetoothCentralRequest, BluetoothCentralRequestKind, BluetoothConnect, BluetoothConnectCancel,
    BluetoothGattAttribute, BluetoothGattKind, BluetoothLinkParameters, BluetoothLinkSecurity,
    BluetoothOutcome, BluetoothRadio, BluetoothServe, BluetoothServerNotified,
    BluetoothServerNotify, BluetoothTransport, HostBluetoothAdapter,
};
use dsa_protocol::control::{BluetoothGattValue, BluetoothRfcommData, BluetoothUse};
use dsa_protocol::control::{
    CameraDevice, CameraFacing, CameraFrame, CameraList, CameraMode, CameraOpen, CameraStill,
};
use dsa_protocol::control::{CapturedPointer, PointerCapture};
use dsa_protocol::control::{
    CollectDiagnostics, DiagnosticsDone, DiagnosticsFile, LocationAccess, LocationFix,
    LocationRequest, LocationStatus, LogBuffer, LogDump, LogRecord, LogRecords, LogStream,
    VideoCapabilities, VideoCodec, VideoCodecSupport, VideoDecoderOpen, VideoFlush, VideoFrame,
    VideoPacket,
};
use dsa_protocol::control::{
    DevicePortListening, GuestDiskRoom, GuestDiskSpace, GuestDiskSpaceQuery,
};
use dsa_protocol::control::{GuestSharedMemory, PowerOff, VideoSlotReturned};
use dsa_protocol::control::{NotificationButton, NotificationButtonClicked};
use dsa_protocol::control::{
    PrintDocument, PrintDuplex, PrintJob, PrintJobCancel, PrintJobChunk, PrintJobResult,
    PrintLayout, PrintLayoutFailed, PrintOutcome, PrintPageRange,
};
use dsa_protocol::control::{
    RecognitionEvent, RecognitionEventKind, SpeakText, SpeechAudio, SpellingMistake,
    SpellingResult, SpellingText,
};
use dsa_protocol::control::{
    SensorActivate, SensorDescription, SensorKind, SensorList, SensorReading, SensorReadings,
};
use dsa_protocol::control::{UninstallApp, UninstallResult, UninstallStatus};
use dsa_protocol::{decode, encode};

/// The key of the notification in the notification cases.
const CHAT_KEY: &str = "0|com.example.chat|1|null|10100";

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../vectors/control.vectors")
}

fn guest_hello() -> Hello {
    Hello {
        protocol_version: 1,
        schema_hash: (0u8..32).collect(),
        role: Role::Guest as i32,
        build: "dsa-guestd 0.1.0".into(),
    }
}

fn host_hello() -> Hello {
    Hello {
        protocol_version: 1,
        schema_hash: (0xa0u8..0xc0).collect(),
        role: Role::Host as i32,
        build: "dsa-host 0.1.0".into(),
    }
}

/// Every case, by name. The other languages' tests mirror this list exactly.
/// The clock widget of the widget cases.
fn clock_provider() -> WidgetProvider {
    WidgetProvider {
        provider: "com.example.clock/.ClockWidget".into(),
        package_name: "com.example.clock".into(),
        label: "Clock".into(),
        preview_png: vec![0x89, b'P', b'N', b'G'],
        min_width_dp: 110,
        min_height_dp: 40,
        default_width_dp: 180,
        default_height_dp: 110,
        max_width_dp: 0,
        max_height_dp: 0,
        resize_mode: 3,
        needs_configuration: false,
        app_label: String::new(),
        reconfigurable: false,
    }
}

fn cases() -> BTreeMap<&'static str, Envelope> {
    let wrap = |body| Envelope { body: Some(body) };
    BTreeMap::from([
        ("envelope_empty", Envelope { body: None }),
        ("hello_default", wrap(Body::Hello(Hello::default()))),
        ("hello_guest", wrap(Body::Hello(guest_hello()))),
        (
            "hello_max_version",
            wrap(Body::Hello(Hello {
                protocol_version: u32::MAX,
                role: Role::Guest as i32,
                ..Hello::default()
            })),
        ),
        (
            "hello_accepted",
            wrap(Body::HelloAccepted(HelloAccepted {
                host: Some(host_hello()),
            })),
        ),
        (
            "hello_rejected",
            wrap(Body::HelloRejected(HelloRejected {
                reason: RejectReason::SchemaHashMismatch as i32,
                detail: "스키마가 다릅니다 (schema differs)".into(),
                host: Some(host_hello()),
            })),
        ),
        (
            "auth_challenge",
            wrap(Body::AuthChallenge(AuthChallenge {
                nonce: (0x40u8..0x60).collect(),
            })),
        ),
        (
            "auth_proof",
            wrap(Body::AuthProof(AuthProof {
                mac: (0x60u8..0x80).collect(),
            })),
        ),
        (
            "task_updated",
            wrap(Body::TaskUpdated(TaskUpdated {
                task_id: 42,
                bounds: Some(Rect {
                    left: 100,
                    top: 80,
                    right: 1180,
                    bottom: 800,
                }),
                package_name: "com.example.notes".into(),
                label: "메모 (Notes)".into(),
                focused: true,
                ..TaskUpdated::default()
            })),
        ),
        (
            "task_updated_density",
            wrap(Body::TaskUpdated(TaskUpdated {
                task_id: 42,
                bounds: Some(Rect {
                    left: 0,
                    top: 0,
                    right: 1096,
                    bottom: 1948,
                }),
                package_name: "com.example.notes".into(),
                density_dpi: 320,
                max_width: 3840,
                max_height: 2160,
                ..TaskUpdated::default()
            })),
        ),
        (
            "task_updated_forced_density",
            wrap(Body::TaskUpdated(TaskUpdated {
                task_id: 42,
                forced_density_available: true,
                ..TaskUpdated::default()
            })),
        ),
        (
            "resize_task",
            wrap(Body::ResizeTask(ResizeTask {
                task_id: 42,
                width: 1280,
                height: 720,
                live: false,
            })),
        ),
        (
            "set_task_density",
            wrap(Body::SetTaskDensity(SetTaskDensity {
                task_id: 42,
                density_dpi: 240,
                recreate: false,
                forced: false,
            })),
        ),
        (
            "set_task_density_forced",
            wrap(Body::SetTaskDensity(SetTaskDensity {
                task_id: 42,
                density_dpi: 240,
                recreate: false,
                forced: true,
            })),
        ),
        (
            "set_overlay_density",
            wrap(Body::SetOverlayDensity(SetOverlayDensity {
                overlay_id: 0x4000_0001,
                density_dpi: 262,
            })),
        ),
        (
            "set_overlay_density_back",
            wrap(Body::SetOverlayDensity(SetOverlayDensity {
                overlay_id: 0x4000_0001,
                density_dpi: 0,
            })),
        ),
        (
            "task_updated_overlay_density",
            wrap(Body::TaskUpdated(TaskUpdated {
                task_id: 0x4000_0001,
                overlay: Some(dsa_protocol::control::OverlayWindow {
                    window_type: 2038,
                    density_dpi: 262,
                    ..dsa_protocol::control::OverlayWindow::default()
                }),
                ..TaskUpdated::default()
            })),
        ),
        (
            "task_updated_negative_origin",
            wrap(Body::TaskUpdated(TaskUpdated {
                task_id: 7,
                bounds: Some(Rect {
                    left: -40,
                    top: -10,
                    right: 600,
                    bottom: 400,
                }),
                ..TaskUpdated::default()
            })),
        ),
        (
            "task_updated_overlay",
            wrap(Body::TaskUpdated(TaskUpdated {
                task_id: 0x4000_0001,
                bounds: Some(Rect {
                    left: 158,
                    top: 82,
                    right: 666,
                    bottom: 220,
                }),
                package_name: "skplanet.musicmate".into(),
                label: "FLO".into(),
                density_dpi: 262,
                max_width: 3840,
                max_height: 3840,
                overlay: Some(dsa_protocol::control::OverlayWindow {
                    window_type: 2038,
                    focusable: false,
                    touchable: true,
                    density_dpi: 0,
                }),
                ..TaskUpdated::default()
            })),
        ),
        (
            "task_removed",
            wrap(Body::TaskRemoved(TaskRemoved { task_id: 42 })),
        ),
        (
            "video_capabilities",
            wrap(Body::VideoCapabilities(VideoCapabilities {
                codecs: vec![VideoCodecSupport {
                    codec: VideoCodec::H264 as i32,
                    max_width: 4096,
                    max_height: 2304,
                }],
            })),
        ),
        (
            "video_decoder_open",
            wrap(Body::VideoDecoderOpen(VideoDecoderOpen {
                codec: VideoCodec::H264 as i32,
                width: 1280,
                height: 720,
                picture_region_id: 0,
            })),
        ),
        (
            "video_decoder_open_shared",
            wrap(Body::VideoDecoderOpen(VideoDecoderOpen {
                codec: VideoCodec::H264 as i32,
                width: 1280,
                height: 720,
                picture_region_id: 42,
            })),
        ),
        (
            "video_slot_returned",
            wrap(Body::VideoSlotReturned(VideoSlotReturned { slot: 5 })),
        ),
        (
            "guest_shared_memory",
            wrap(Body::GuestSharedMemory(GuestSharedMemory {
                name: "video_pictures".into(),
                guest_physical_address: 0x1_0800_0000,
                length: 64 * 1024 * 1024,
            })),
        ),
        (
            "guest_shared_memory_graphics",
            wrap(Body::GuestSharedMemory(GuestSharedMemory {
                name: "graphics_memory".into(),
                guest_physical_address: 0x1_1020_0000,
                length: 256 * 1024 * 1024,
            })),
        ),
        ("video_flush", wrap(Body::VideoFlush(VideoFlush {}))),
        (
            "camera_list",
            wrap(Body::CameraList(CameraList {
                cameras: vec![CameraDevice {
                    id: "front".into(),
                    name: "Integrated Camera".into(),
                    facing: CameraFacing::Front as i32,
                    sensor_orientation: 90,
                    modes: vec![CameraMode {
                        width: 1280,
                        height: 720,
                        max_fps: 30,
                        min_fps: 15,
                    }],
                }],
            })),
        ),
        (
            "camera_open",
            wrap(Body::CameraOpen(CameraOpen {
                id: "front".into(),
                width: 1280,
                height: 720,
                fps: 30,
            })),
        ),
        (
            "camera_frame",
            wrap(Body::CameraFrame(CameraFrame {
                sequence: 7,
                timestamp_ns: 33_333_333,
                width: 2,
                height: 2,
                stride: 2,
                nv12: vec![0x10, 0x10, 0x10, 0x10, 0x80, 0x80],
            })),
        ),
        (
            "camera_still",
            wrap(Body::CameraStill(CameraStill {
                request_id: 4,
                width: 1920,
                height: 1080,
                quality: 95,
            })),
        ),
        (
            "video_frame",
            wrap(Body::VideoFrame(VideoFrame {
                frame_index: 3,
                timestamp_us: 100_000,
                width: 2,
                height: 2,
                stride: 2,
                nv12: vec![0x10, 0x10, 0x10, 0x10, 0x80, 0x80],
                end_of_stream: false,
                slot: 0,
                slot_offset: 0,
            })),
        ),
        (
            "video_frame_in_slot",
            wrap(Body::VideoFrame(VideoFrame {
                frame_index: 3,
                timestamp_us: 100_000,
                width: 2,
                height: 2,
                stride: 2,
                nv12: Vec::new(),
                end_of_stream: false,
                slot: 1,
                slot_offset: 65_536,
            })),
        ),
        (
            "video_packet",
            wrap(Body::VideoPacket(VideoPacket {
                frame_index: 3,
                timestamp_us: 100_000,
                data: vec![0, 0, 0, 1, 0x65],
                codec_config: false,
                end_of_stream: false,
            })),
        ),
        (
            "task_frames",
            wrap(Body::TaskFrames(TaskFrames {
                task_id: 42,
                display_id: 3,
            })),
        ),
        (
            "close_task",
            wrap(Body::CloseTask(CloseTask { task_id: 42 })),
        ),
        (
            "request_task_frame",
            wrap(Body::RequestTaskFrame(RequestTaskFrame { task_id: 42 })),
        ),
        (
            "display_size",
            wrap(Body::DisplaySize(DisplaySize {
                width: 4096,
                height: 4096,
            })),
        ),
        (
            "launch_app",
            wrap(Body::LaunchApp(LaunchApp {
                package_name: "com.example.notes".into(),
                ..Default::default()
            })),
        ),
        (
            "app_info",
            wrap(Body::AppInfo(AppInfo {
                package_name: "com.example.notes".into(),
                label: "Notes".into(),
                icon_png: vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
                ..Default::default()
            })),
        ),
        (
            "pointer_event_mouse_secondary_down",
            wrap(Body::PointerEvent(PointerEvent {
                task_id: 42,
                action: PointerAction::Down as i32,
                tool: PointerTool::Mouse as i32,
                pointer_id: 0,
                x: 120.5,
                y: 64.25,
                buttons: 2,
                pressure: 1.0,
                ..PointerEvent::default()
            })),
        ),
        (
            "pointer_event_touch_move",
            wrap(Body::PointerEvent(PointerEvent {
                task_id: 7,
                action: PointerAction::Move as i32,
                tool: PointerTool::Touch as i32,
                pointer_id: 3,
                x: 10.0,
                y: 1023.75,
                pressure: 0.5,
                ..PointerEvent::default()
            })),
        ),
        (
            "pointer_event_scroll",
            wrap(Body::PointerEvent(PointerEvent {
                task_id: 42,
                action: PointerAction::Scroll as i32,
                tool: PointerTool::Mouse as i32,
                x: 300.0,
                y: 200.0,
                scroll_x: 0.5,
                scroll_y: -1.0,
                ..PointerEvent::default()
            })),
        ),
        (
            "pointer_capture",
            wrap(Body::PointerCapture(PointerCapture {
                task_id: 42,
                captured: true,
            })),
        ),
        (
            "pointer_capture_released",
            wrap(Body::PointerCapture(PointerCapture {
                task_id: 42,
                captured: false,
            })),
        ),
        (
            "captured_pointer",
            wrap(Body::CapturedPointer(CapturedPointer {
                task_id: 42,
                dx: 1.5,
                dy: -2.0,
                buttons: 1,
                scroll_x: 0.0,
                scroll_y: 0.5,
            })),
        ),
        (
            "pointer_event_pen_hover",
            wrap(Body::PointerEvent(PointerEvent {
                task_id: 42,
                action: PointerAction::HoverMove as i32,
                tool: PointerTool::Pen as i32,
                pointer_id: 1,
                x: 0.0,
                y: 599.0,
                buttons: 32,
                ..PointerEvent::default()
            })),
        ),
        (
            "pointer_event_pen_tilt",
            wrap(Body::PointerEvent(PointerEvent {
                task_id: 42,
                action: PointerAction::Down as i32,
                tool: PointerTool::Pen as i32,
                pointer_id: 1,
                x: 100.0,
                y: 200.0,
                pressure: 0.5,
                tilt_x: 30.0,
                tilt_y: -45.0,
                ..PointerEvent::default()
            })),
        ),
        (
            "key_event_ctrl_a_down",
            wrap(Body::KeyEvent(KeyEvent {
                task_id: 42,
                action: KeyAction::Down as i32,
                key_code: 29,
                meta_state: 0x3000,
                event_time_ms: 123_456,
                ..KeyEvent::default()
            })),
        ),
        (
            "key_event_backspace_repeat",
            wrap(Body::KeyEvent(KeyEvent {
                task_id: 42,
                action: KeyAction::Down as i32,
                key_code: 67,
                repeat_count: 3,
                event_time_ms: 500,
                ..KeyEvent::default()
            })),
        ),
        (
            "key_event_canceled_up",
            wrap(Body::KeyEvent(KeyEvent {
                task_id: 7,
                action: KeyAction::Up as i32,
                key_code: 66,
                meta_state: 0x10_0000,
                event_time_ms: 4_294_967_000,
                canceled: true,
                ..KeyEvent::default()
            })),
        ),
        (
            "ime_composition_korean",
            wrap(Body::ImeComposition(ImeComposition {
                task_id: 42,
                text: "\u{d55c}".into(),
                cursor: 1,
            })),
        ),
        (
            "ime_composition_removed",
            wrap(Body::ImeComposition(ImeComposition {
                task_id: 7,
                ..ImeComposition::default()
            })),
        ),
        (
            "ime_commit_korean",
            wrap(Body::ImeCommit(ImeCommit {
                task_id: 42,
                text: "\u{d55c}\u{ae00}".into(),
            })),
        ),
        (
            "ime_cursor",
            wrap(Body::ImeCursor(ImeCursor {
                task_id: 42,
                cursor: Some(Rect {
                    left: 100,
                    top: 200,
                    right: 102,
                    bottom: 240,
                }),
            })),
        ),
        (
            "ime_editor_email",
            wrap(Body::ImeEditor(ImeEditor {
                task_id: 42,
                kind: ImeInputKind::Email as i32,
                text: "\u{d55c}a".into(),
                text_start: 10,
                selection_start: 12,
                selection_end: 12,
                composition_start: 10,
                composition_end: 11,
            })),
        ),
        (
            "ime_editor_none",
            wrap(Body::ImeEditor(ImeEditor {
                task_id: 7,
                kind: ImeInputKind::None as i32,
                ..ImeEditor::default()
            })),
        ),
        (
            "ime_set_selection",
            wrap(Body::ImeSetSelection(ImeSetSelection {
                task_id: 42,
                start: 3,
                end: 7,
            })),
        ),
        (
            "ime_set_composing_region",
            wrap(Body::ImeSetComposingRegion(ImeSetComposingRegion {
                task_id: 42,
                start: 0,
                end: 1,
            })),
        ),
        (
            "screen_state_off",
            wrap(Body::ScreenState(ScreenState { on: false })),
        ),
        (
            "screen_state_on",
            wrap(Body::ScreenState(ScreenState { on: true })),
        ),
        (
            "power_state_on_battery",
            wrap(Body::PowerState(PowerState {
                ac_online: false,
                battery_present: true,
                battery_percent: 57,
                charging: false,
                power_saver: true,
            })),
        ),
        (
            "power_hint_launch_mode",
            wrap(Body::PowerHint(PowerHint {
                kind: PowerHintKind::Mode as i32,
                id: 5,
                enabled: true,
                duration_ms: 0,
            })),
        ),
        (
            "power_hint_interaction_boost",
            wrap(Body::PowerHint(PowerHint {
                kind: PowerHintKind::Boost as i32,
                id: 0,
                enabled: false,
                duration_ms: 80,
            })),
        ),
        (
            "bluetooth_use_hal",
            wrap(Body::BluetoothUse(BluetoothUse {
                radio: false,
                hal: true,
                busy: false,
            })),
        ),
        (
            "bluetooth_gatt_value",
            wrap(Body::BluetoothGattValue(BluetoothGattValue {
                link: 1,
                handle: 3,
                value: vec![0x57],
                indication: false,
            })),
        ),
        (
            "bluetooth_use_busy",
            wrap(Body::BluetoothUse(BluetoothUse {
                radio: true,
                hal: true,
                busy: true,
            })),
        ),
        (
            "host_bluetooth_adapter_peripheral",
            wrap(Body::HostBluetoothAdapter(HostBluetoothAdapter {
                radio: BluetoothRadio::On as i32,
                address: 0x0011_2233_4455,
                peripheral: true,
                ..Default::default()
            })),
        ),
        (
            "bluetooth_connect_wait",
            wrap(Body::BluetoothConnect(BluetoothConnect {
                request_id: 4,
                address: 0xC47C_8D6A_3301,
                address_type: BluetoothAddressType::Random as i32,
                transport: BluetoothTransport::Le as i32,
                wait: true,
            })),
        ),
        (
            "bluetooth_connect_cancel",
            wrap(Body::BluetoothConnectCancel(BluetoothConnectCancel {
                request_id: 4,
            })),
        ),
        (
            "bluetooth_advertise",
            wrap(Body::BluetoothAdvertise(BluetoothAdvertise {
                on: true,
                connectable: true,
                scannable: true,
                data: vec![2, 0x01, 0x06, 3, 0x03, 0x0D, 0x18],
                scan_response: b"\x05\x09Belt".to_vec(),
                set: 1,
            })),
        ),
        (
            "bluetooth_serve",
            wrap(Body::BluetoothServe(BluetoothServe {
                attributes: vec![
                    BluetoothGattAttribute {
                        handle: 40,
                        kind: BluetoothGattKind::PrimaryService as i32,
                        uuid: bluetooth_uuid(0x180D),
                        end_handle: 45,
                        ..Default::default()
                    },
                    BluetoothGattAttribute {
                        handle: 41,
                        kind: BluetoothGattKind::Characteristic as i32,
                        uuid: bluetooth_uuid(0x2A37),
                        properties: 0x10,
                        value_handle: 42,
                        ..Default::default()
                    },
                    BluetoothGattAttribute {
                        handle: 43,
                        kind: BluetoothGattKind::Descriptor as i32,
                        uuid: bluetooth_uuid(0x2902),
                        ..Default::default()
                    },
                ],
            })),
        ),
        (
            "bluetooth_central_request",
            wrap(Body::BluetoothCentralRequest(BluetoothCentralRequest {
                request_id: 5,
                central: 0x5A10_2233_4455,
                central_type: BluetoothAddressType::Public as i32,
                kind: BluetoothCentralRequestKind::Write as i32,
                handle: 42,
                value: vec![0x01, 0x02],
                mtu: 185,
                ..Default::default()
            })),
        ),
        (
            "bluetooth_central_request_subscribe",
            wrap(Body::BluetoothCentralRequest(BluetoothCentralRequest {
                request_id: 6,
                central: 0x5A10_2233_4455,
                central_type: BluetoothAddressType::Public as i32,
                kind: BluetoothCentralRequestKind::Subscribe as i32,
                handle: 42,
                subscription: 2,
                mtu: 185,
                ..Default::default()
            })),
        ),
        (
            "bluetooth_central_request_secured",
            wrap(Body::BluetoothCentralRequest(BluetoothCentralRequest {
                request_id: 7,
                central: 0x5A10_2233_4455,
                central_type: BluetoothAddressType::Public as i32,
                kind: BluetoothCentralRequestKind::Read as i32,
                handle: 47,
                mtu: 185,
                security: BluetoothLinkSecurity::Authenticated as i32,
                ..Default::default()
            })),
        ),
        (
            "bluetooth_serve_permissions",
            wrap(Body::BluetoothServe(BluetoothServe {
                attributes: vec![BluetoothGattAttribute {
                    handle: 46,
                    kind: BluetoothGattKind::Characteristic as i32,
                    uuid: bluetooth_uuid(0x2A29),
                    properties: 0x02,
                    value_handle: 47,
                    permissions: 0x02,
                    ..Default::default()
                }],
            })),
        ),
        (
            "bluetooth_central_answer",
            wrap(Body::BluetoothCentralAnswer(BluetoothCentralAnswer {
                request_id: 5,
                att_error: 0x0E,
                value: vec![0x00, 0x48],
            })),
        ),
        (
            "bluetooth_central_gone",
            wrap(Body::BluetoothCentralGone(BluetoothCentralGone {
                central: 0x5A10_2233_4455,
            })),
        ),
        (
            "bluetooth_server_notify",
            wrap(Body::BluetoothServerNotify(BluetoothServerNotify {
                request_id: 7,
                central: 0x5A10_2233_4455,
                handle: 42,
                value: vec![0x00, 0x4B],
                indication: true,
            })),
        ),
        (
            "bluetooth_server_notified",
            wrap(Body::BluetoothServerNotified(BluetoothServerNotified {
                request_id: 7,
                outcome: BluetoothOutcome::Ok as i32,
            })),
        ),
        (
            "bluetooth_link_parameters",
            wrap(Body::BluetoothLinkParameters(BluetoothLinkParameters {
                link: 9,
                interval_max: 12,
                latency: 0,
                timeout: 500,
            })),
        ),
        (
            "bluetooth_rfcomm_data",
            wrap(Body::BluetoothRfcommData(BluetoothRfcommData {
                stream: 2,
                data: b"AT".to_vec(),
            })),
        ),
        (
            "location_request_active",
            wrap(Body::LocationRequest(LocationRequest {
                active: true,
                interval_ms: 1000,
            })),
        ),
        (
            "location_status_denied",
            wrap(Body::LocationStatus(LocationStatus {
                access: LocationAccess::Denied as i32,
                detail: String::new(),
            })),
        ),
        (
            "location_fix",
            wrap(Body::LocationFix(LocationFix {
                latitude_degrees: 37.5,
                longitude_degrees: 127.0,
                horizontal_accuracy_meters: 10.0,
                has_altitude: true,
                altitude_meters: 50.0,
                vertical_accuracy_meters: 3.0,
                has_speed: true,
                speed_meters_per_second: 2.5,
                has_bearing: true,
                bearing_degrees: 90.0,
                unix_time_ms: 1_700_000_000_000,
            })),
        ),
        (
            "device_idle",
            wrap(Body::DeviceIdle(DeviceIdle { idle: true })),
        ),
        (
            "device_port_listening",
            wrap(Body::DevicePortListening(DevicePortListening {
                port: 5572,
            })),
        ),
        (
            "power_off",
            wrap(Body::PowerOff(PowerOff { at_once: false })),
        ),
        (
            "power_off_at_once",
            wrap(Body::PowerOff(PowerOff { at_once: true })),
        ),
        (
            "clipboard_text",
            wrap(Body::ClipboardText(ClipboardText {
                text: "hello \u{c548}\u{b155}".into(),
            })),
        ),
        (
            "clipboard_image",
            wrap(Body::ClipboardImage(ClipboardImage {
                clip_id: 7,
                size: 4,
                offset: 0,
                data: vec![0x89, 0x50, 0x4e, 0x47],
            })),
        ),
        (
            "clipboard_sharing_off",
            wrap(Body::ClipboardSharing(ClipboardSharing { on: false })),
        ),
        (
            "notification",
            wrap(Body::Notification(GuestNotification {
                key: CHAT_KEY.into(),
                package_name: "com.example.chat".into(),
                app_label: "Chat".into(),
                title: "Ann".into(),
                text: "\u{c548}\u{b155}".into(),
                icon_png: vec![0x89, b'P', b'N', b'G'],
                importance: 4,
                high_priority: true,
                clearable: true,
                when_millis: 1_700_000_000_000,
                buttons: vec![],
            })),
        ),
        (
            "notification_buttons",
            wrap(Body::Notification(GuestNotification {
                key: CHAT_KEY.into(),
                title: "Ann".into(),
                buttons: vec![
                    NotificationButton {
                        title: "Reply".into(),
                        reply: true,
                        reply_label: "Reply to Ann".into(),
                        reply_choices: vec!["Yes".into()],
                        reply_choices_only: false,
                        semantic_action: 1,
                    },
                    NotificationButton {
                        title: "Delete".into(),
                        semantic_action: 4,
                        ..NotificationButton::default()
                    },
                ],
                ..GuestNotification::default()
            })),
        ),
        (
            "notification_button_clicked",
            wrap(Body::NotificationButtonClicked(NotificationButtonClicked {
                key: CHAT_KEY.into(),
                button: 1,
                title: "Reply".into(),
                reply_text: "\u{c548}\u{b155}".into(),
            })),
        ),
        (
            "notification_removed",
            wrap(Body::NotificationRemoved(NotificationRemoved {
                key: CHAT_KEY.into(),
            })),
        ),
        (
            "notification_clicked",
            wrap(Body::NotificationClicked(NotificationClicked {
                key: CHAT_KEY.into(),
            })),
        ),
        (
            "notification_dismissed",
            wrap(Body::NotificationDismissed(NotificationDismissed {
                key: CHAT_KEY.into(),
            })),
        ),
        (
            "install_apk",
            wrap(Body::InstallApk(InstallApk {
                transfer_id: 3,
                name: "notes.apk".into(),
                size: 1000,
                abi: String::new(),
                parts: vec![],
            })),
        ),
        (
            "install_apk_split",
            wrap(Body::InstallApk(InstallApk {
                transfer_id: 4,
                name: "notes.xapk".into(),
                size: 13,
                abi: String::new(),
                parts: vec![
                    InstallPart {
                        name: "base.apk".into(),
                        size: 10,
                        obb: false,
                    },
                    InstallPart {
                        name: "main.1.com.example.notes.obb".into(),
                        size: 3,
                        obb: true,
                    },
                ],
            })),
        ),
        (
            "apk_chunk",
            wrap(Body::ApkChunk(ApkChunk {
                transfer_id: 3,
                offset: 131_072,
                data: vec![1, 2, 3],
            })),
        ),
        (
            "cancel_install",
            wrap(Body::CancelInstall(CancelInstall { transfer_id: 3 })),
        ),
        (
            "install_progress",
            wrap(Body::InstallProgress(InstallProgress {
                transfer_id: 3,
                received: 131_072,
            })),
        ),
        (
            "query_package",
            wrap(Body::QueryPackage(QueryPackage {
                request_id: 7,
                package_name: "com.example.notes".into(),
            })),
        ),
        (
            "uninstall_app",
            wrap(Body::UninstallApp(UninstallApp {
                request_id: 7,
                package_name: "com.example.notes".into(),
            })),
        ),
        (
            "uninstall_result",
            wrap(Body::UninstallResult(UninstallResult {
                request_id: 7,
                package_name: "com.example.notes".into(),
                status: UninstallStatus::SystemApp as i32,
                message: "system".into(),
            })),
        ),
        (
            "package_state_installed",
            wrap(Body::PackageState(PackageState {
                request_id: 7,
                installed: true,
                version_code: 42,
                version_name: "1.2".into(),
                signer_sha256: vec![(0u8..32).collect()],
            })),
        ),
        (
            "install_result_success",
            wrap(Body::InstallResult(InstallResult {
                transfer_id: 3,
                status: InstallStatus::Success as i32,
                package_name: "com.example.notes".into(),
                message: String::new(),
            })),
        ),
        (
            "install_result_conflicting_signature",
            wrap(Body::InstallResult(InstallResult {
                transfer_id: 3,
                status: InstallStatus::ConflictingSignature as i32,
                package_name: "com.example.notes".into(),
                message: "INSTALL_FAILED_UPDATE_INCOMPATIBLE".into(),
            })),
        ),
        (
            "agent_connected",
            wrap(Body::AgentConnected(AgentConnected {})),
        ),
        (
            "guest_boot",
            wrap(Body::GuestBoot(GuestBoot {
                boot_completed: true,
                agent_connected: true,
            })),
        ),
        (
            "guest_disk_space_query",
            wrap(Body::GuestDiskSpaceQuery(GuestDiskSpaceQuery {})),
        ),
        (
            "guest_disk_space",
            wrap(Body::GuestDiskSpace(GuestDiskSpace {
                total_bytes: 1 << 40,
                free_bytes: 500 << 30,
                unwritten_bytes: 64 << 20,
                error: String::new(),
                used_bytes: 12 << 30,
            })),
        ),
        (
            "guest_disk_space_error",
            wrap(Body::GuestDiskSpace(GuestDiskSpace {
                error: "/data could not be read: Permission denied".into(),
                ..GuestDiskSpace::default()
            })),
        ),
        (
            "guest_disk_room",
            wrap(Body::GuestDiskRoom(GuestDiskRoom {
                volume_bytes: 1 << 40,
                room_bytes: 300 << 30,
                grow_below_bytes: 4 << 30,
                grow_step_bytes: 64 << 30,
            })),
        ),
        (
            "clock_probe",
            wrap(Body::ClockProbe(ClockProbe {
                host_sent_ns: 1_234_567_890_123,
            })),
        ),
        (
            "clock_answer",
            wrap(Body::ClockAnswer(ClockAnswer {
                host_sent_ns: 1_234_567_890_123,
                guest_mono_ns: 987_654_321_098,
            })),
        ),
        (
            "hello_rejected_authentication",
            wrap(Body::HelloRejected(HelloRejected {
                reason: RejectReason::AuthenticationFailed as i32,
                detail: "no proof".into(),
                host: None,
            })),
        ),
        (
            "request_guest_memory",
            wrap(Body::RequestGuestMemory(RequestGuestMemory {})),
        ),
        (
            "guest_memory",
            wrap(Body::GuestMemory(GuestMemory {
                mem_total_kb: 4015356,
                cached_kb: 1503112,
                zram_used_kb: 30720,
                total_pss_kb: 330000,
                top_processes: vec![ProcessMemory {
                    pid: 500,
                    name: "system".into(),
                    pss_kb: 180000,
                    swap_pss_kb: 1000,
                    google_play: false,
                    dax_pss_kb: 0,
                }],
                ..GuestMemory::default()
            })),
        ),
        (
            "open_link",
            wrap(Body::OpenLink(OpenLink {
                url: "https://example.com/".into(),
            })),
        ),
        (
            "link_handling",
            wrap(Body::LinkHandling(LinkHandling { in_guest: true })),
        ),
        (
            "drag_offer",
            wrap(Body::DragOffer(dsa_protocol::control::DragOffer {
                request_id: 7,
                drag_id: 2,
                items: vec![
                    dsa_protocol::control::DragItem {
                        name: "a.txt".into(),
                        size: 5,
                        size_known: true,
                        mime_type: "text/plain".into(),
                        ..Default::default()
                    },
                    dsa_protocol::control::DragItem {
                        is_text: true,
                        text: "hi".into(),
                        ..Default::default()
                    },
                ],
                error: String::new(),
            })),
        ),
        (
            "drag_read",
            wrap(Body::DragRead(dsa_protocol::control::DragRead {
                request_id: 7,
                drag_id: 2,
                item: 1,
                offset: 65536,
                length: 65536,
            })),
        ),
        (
            "open_file",
            wrap(Body::OpenFile(OpenFile {
                transfer_id: 3,
                name: "photo.jpg".into(),
                size: 1000,
                action: FileAction::Send as i32,
                package: String::new(),
            })),
        ),
        (
            "file_chunk",
            wrap(Body::FileChunk(FileChunk {
                transfer_id: 3,
                offset: 131072,
                data: vec![1, 2, 3],
            })),
        ),
        (
            "file_progress",
            wrap(Body::FileProgress(FileProgress {
                transfer_id: 3,
                received: 1000,
                error: "storage is full".into(),
            })),
        ),
        (
            "list_widget_providers",
            wrap(Body::ListWidgetProviders(ListWidgetProviders {
                request_id: 7,
                lazy_previews: false,
            })),
        ),
        (
            "widget_providers",
            wrap(Body::WidgetProviders(WidgetProviders {
                request_id: 7,
                providers: vec![clock_provider()],
                complete: true,
                app_icons: Vec::new(),
            })),
        ),
        (
            "add_widget",
            wrap(Body::AddWidget(AddWidget {
                request_id: 8,
                provider: "com.example.clock/.ClockWidget".into(),
            })),
        ),
        (
            "widget_added",
            wrap(Body::WidgetAdded(WidgetAdded {
                request_id: 8,
                widget_id: 12,
                error: String::new(),
            })),
        ),
        (
            "widget_added_refused",
            wrap(Body::WidgetAdded(WidgetAdded {
                request_id: 9,
                widget_id: 0,
                error: "the user canceled the widget's setup".into(),
            })),
        ),
        (
            "widget_updated",
            wrap(Body::WidgetUpdated(WidgetUpdated {
                widget_id: 12,
                provider: Some(clock_provider()),
            })),
        ),
        (
            "widget_list",
            wrap(Body::WidgetList(WidgetList {
                widget_ids: vec![12, 15],
            })),
        ),
        (
            "remove_widget",
            wrap(Body::RemoveWidget(RemoveWidget { widget_id: 12 })),
        ),
        (
            "resize_widget",
            wrap(Body::ResizeWidget(ResizeWidget {
                widget_id: 12,
                width: 360,
                height: 220,
                density_dpi: 240,
                width_dp: 240,
                height_dp: 146,
            })),
        ),
        (
            "widget_frame",
            wrap(Body::WidgetFrame(WidgetFrame {
                widget_id: 12,
                width: 2,
                height: 1,
                png: vec![0x89, b'P', b'N', b'G'],
            })),
        ),
        (
            "widget_pointer",
            wrap(Body::WidgetPointer(WidgetPointer {
                widget_id: 12,
                action: PointerAction::Down as i32,
                pointer_id: 0,
                x: 10.5,
                y: 20.25,
            })),
        ),
        (
            "widget_reconfigure",
            wrap(Body::ReconfigureWidget(ReconfigureWidget {
                request_id: 7,
                widget_id: 12,
            })),
        ),
        (
            "widget_reconfigured",
            wrap(Body::WidgetReconfigured(WidgetReconfigured {
                request_id: 7,
                widget_id: 12,
                finished: true,
                error: String::new(),
            })),
        ),
        (
            "accessibility_watch_on",
            wrap(Body::AccessibilityWatch(AccessibilityWatch {
                task_id: 42,
                on: true,
                widget_id: 0,
            })),
        ),
        (
            "accessibility_watch_off",
            wrap(Body::AccessibilityWatch(AccessibilityWatch {
                task_id: 42,
                on: false,
                widget_id: 0,
            })),
        ),
        (
            "accessibility_tree_full",
            wrap(Body::AccessibilityTree(AccessibilityTree {
                task_id: 42,
                epoch: 1,
                full: true,
                root_ids: vec![1],
                nodes: vec![
                    AccessibilityNode {
                        id: 1,
                        child_ids: vec![2, 3],
                        class_name: "android.widget.FrameLayout".into(),
                        bounds: Some(Rect {
                            left: 0,
                            top: 0,
                            right: 400,
                            bottom: 600,
                        }),
                        enabled: true,
                        ..AccessibilityNode::default()
                    },
                    AccessibilityNode {
                        id: 2,
                        class_name: "android.widget.TextView".into(),
                        text: "Network & internet".into(),
                        bounds: Some(Rect {
                            left: 0,
                            top: 0,
                            right: 400,
                            bottom: 80,
                        }),
                        enabled: true,
                        clickable: true,
                        actions: vec![
                            NodeAction::Click as i32,
                            NodeAction::AccessibilityFocus as i32,
                        ],
                        ..AccessibilityNode::default()
                    },
                    AccessibilityNode {
                        id: 3,
                        class_name: "android.widget.SeekBar".into(),
                        content_description: "Volume".into(),
                        bounds: Some(Rect {
                            left: 16,
                            top: 100,
                            right: 384,
                            bottom: 140,
                        }),
                        enabled: true,
                        focusable: true,
                        range: Some(NodeRange {
                            min: 0.0,
                            max: 100.0,
                            current: 50.0,
                        }),
                        actions: vec![
                            NodeAction::ScrollForward as i32,
                            NodeAction::ScrollBackward as i32,
                        ],
                        state_description: "50 percent".into(),
                        ..AccessibilityNode::default()
                    },
                ],
                removed_ids: vec![],
                focused_id: 3,
                accessibility_focused_id: 0,
                widget_id: 0,
            })),
        ),
        (
            "accessibility_tree_delta",
            wrap(Body::AccessibilityTree(AccessibilityTree {
                task_id: 42,
                epoch: 1,
                full: false,
                root_ids: vec![1],
                nodes: vec![AccessibilityNode {
                    id: 2,
                    child_ids: vec![],
                    class_name: "android.widget.EditText".into(),
                    text: "Wi-Fi".into(),
                    content_description: String::new(),
                    hint: "Name".into(),
                    view_id: "com.android.settings:id/title".into(),
                    bounds: Some(Rect {
                        left: 0,
                        top: 0,
                        right: 400,
                        bottom: 80,
                    }),
                    checkable: true,
                    checked: true,
                    selected: true,
                    enabled: true,
                    focusable: true,
                    focused: true,
                    scrollable: true,
                    clickable: true,
                    long_clickable: true,
                    editable: true,
                    password: true,
                    heading: true,
                    range: None,
                    actions: vec![
                        NodeAction::Click as i32,
                        NodeAction::LongClick as i32,
                        NodeAction::SetText as i32,
                        NodeAction::Focus as i32,
                        NodeAction::Select as i32,
                    ],
                    state_description: String::new(),
                    ..AccessibilityNode::default()
                }],
                removed_ids: vec![3],
                focused_id: 0,
                accessibility_focused_id: 0,
                widget_id: 0,
            })),
        ),
        (
            "accessibility_tree_text",
            wrap(Body::AccessibilityTree(AccessibilityTree {
                task_id: 42,
                epoch: 1,
                root_ids: vec![1],
                nodes: vec![AccessibilityNode {
                    id: 2,
                    class_name: "android.widget.EditText".into(),
                    text: "hi".into(),
                    editable: true,
                    accessibility_focused: true,
                    text_selection_start: 1,
                    text_selection_end: 2,
                    has_text_selection: true,
                    ..AccessibilityNode::default()
                }],
                focused_id: 2,
                accessibility_focused_id: 2,
                ..AccessibilityTree::default()
            })),
        ),
        (
            "accessibility_announcement",
            wrap(Body::AccessibilityAnnouncement(AccessibilityAnnouncement {
                task_id: 42,
                text: "Saved".into(),
                assertive: false,
                toast: true,
            })),
        ),
        (
            "accessibility_listening",
            wrap(Body::AccessibilityListening(AccessibilityListening {
                task_id: 42,
                listening: true,
            })),
        ),
        (
            "accessibility_set_selection",
            wrap(Body::AccessibilityAction(AccessibilityAction {
                task_id: 42,
                epoch: 1,
                node_id: 2,
                action: NodeAction::SetSelection as i32,
                request_id: 8,
                selection_start: 3,
                selection_end: 5,
                ..AccessibilityAction::default()
            })),
        ),
        (
            "accessibility_action",
            wrap(Body::AccessibilityAction(AccessibilityAction {
                task_id: 42,
                epoch: 1,
                node_id: 2,
                action: NodeAction::SetText as i32,
                text: "hello".into(),
                request_id: 7,
                ..AccessibilityAction::default()
            })),
        ),
        (
            "accessibility_action_result",
            wrap(Body::AccessibilityActionResult(AccessibilityActionResult {
                task_id: 42,
                request_id: 7,
                done: false,
                error: "the node is gone".into(),
                widget_id: 0,
            })),
        ),
        (
            "log_stream_on",
            wrap(Body::LogStream(LogStream {
                on: true,
                buffers: 50,
                min_priority: 4,
                tail: 500,
            })),
        ),
        (
            "log_stream_off",
            wrap(Body::LogStream(LogStream::default())),
        ),
        (
            "log_dump",
            wrap(Body::LogDump(LogDump {
                request_id: 7,
                buffers: 50,
                min_priority: 2,
            })),
        ),
        (
            "log_records",
            wrap(Body::LogRecords(LogRecords {
                request_id: 0,
                records: vec![
                    LogRecord {
                        buffer: LogBuffer::Main as i32,
                        priority: 4,
                        time_ns: 1_700_000_000_123_456_789,
                        pid: 1234,
                        tid: 1240,
                        uid: 1000,
                        tag: "ActivityManager".into(),
                        message: "Start proc 1234".into(),
                        dropped: 0,
                    },
                    LogRecord {
                        dropped: 12,
                        ..LogRecord::default()
                    },
                ],
                end: false,
                error: String::new(),
            })),
        ),
        (
            "log_records_dump_end",
            wrap(Body::LogRecords(LogRecords {
                request_id: 7,
                records: Vec::new(),
                end: true,
                error: String::new(),
            })),
        ),
        (
            "collect_diagnostics",
            wrap(Body::CollectDiagnostics(CollectDiagnostics {
                request_id: 3,
            })),
        ),
        (
            "diagnostics_file",
            wrap(Body::DiagnosticsFile(DiagnosticsFile {
                request_id: 3,
                name: "android/pstore/console-ramoops-0".into(),
                data: b"boot".to_vec(),
                last: true,
            })),
        ),
        (
            "diagnostics_done",
            wrap(Body::DiagnosticsDone(DiagnosticsDone {
                request_id: 3,
                error: "the agent did not answer".into(),
            })),
        ),
        (
            "print_document",
            wrap(Body::PrintDocument(PrintDocument {
                job_id: 5,
                layout_id: 2,
                size: 1000,
                page_count: 3,
                written: vec![PrintPageRange { first: 3, last: 3 }],
                in_slot: false,
            })),
        ),
        (
            "print_document_in_slot",
            wrap(Body::PrintDocument(PrintDocument {
                job_id: 5,
                layout_id: 2,
                size: 1000,
                page_count: 3,
                written: Vec::new(),
                in_slot: true,
            })),
        ),
        (
            "print_job",
            wrap(Body::PrintJob(PrintJob {
                job_id: 5,
                package_name: "com.example.docs".into(),
                app_label: "Docs".into(),
                document_name: "Report".into(),
            })),
        ),
        (
            "print_job_chunk",
            wrap(Body::PrintJobChunk(PrintJobChunk {
                job_id: 5,
                offset: 262_144,
                data: vec![1, 2, 3],
                layout_id: 2,
            })),
        ),
        (
            "print_job_cancel",
            wrap(Body::PrintJobCancel(PrintJobCancel { job_id: 5 })),
        ),
        (
            "print_job_result",
            wrap(Body::PrintJobResult(PrintJobResult {
                job_id: 5,
                outcome: PrintOutcome::Failed as i32,
                message: "out of paper".into(),
            })),
        ),
        (
            "print_layout",
            wrap(Body::PrintLayout(PrintLayout {
                job_id: 5,
                layout_id: 2,
                media_width_mils: 8268,
                media_height_mils: 11693,
                landscape: true,
                color: true,
                duplex: PrintDuplex::LongEdge as i32,
                dpi: 300,
                preview: true,
                pages: vec![
                    PrintPageRange { first: 0, last: 1 },
                    PrintPageRange { first: 3, last: 3 },
                ],
                region_id: 0,
                slot_offset: 0,
                slot_length: 0,
            })),
        ),
        (
            "print_layout_failed",
            wrap(Body::PrintLayoutFailed(PrintLayoutFailed {
                job_id: 5,
                layout_id: 2,
                message: "the app failed".into(),
            })),
        ),
        (
            "print_layout_slot",
            wrap(Body::PrintLayout(PrintLayout {
                job_id: 5,
                layout_id: 2,
                media_width_mils: 8268,
                media_height_mils: 11693,
                landscape: false,
                color: true,
                duplex: PrintDuplex::None as i32,
                dpi: 300,
                preview: false,
                pages: Vec::new(),
                region_id: 0x1122_3344_5566_7788,
                slot_offset: 65_536,
                slot_length: 4_194_304,
            })),
        ),
        (
            "sensor_list",
            wrap(Body::SensorList(SensorList {
                sensors: vec![SensorDescription {
                    kind: SensorKind::Gyroscope as i32,
                    name: "Gyro".into(),
                    vendor: String::new(),
                    max_range: 2.0,
                    resolution: 0.0,
                    min_interval_us: 16000,
                }],
            })),
        ),
        (
            "sensor_activate",
            wrap(Body::SensorActivate(SensorActivate {
                kind: SensorKind::Accelerometer as i32,
                enabled: true,
                interval_us: 20000,
            })),
        ),
        (
            "sensor_readings",
            wrap(Body::SensorReadings(SensorReadings {
                readings: vec![SensorReading {
                    kind: SensorKind::Light as i32,
                    timestamp_us: 1000,
                    values: vec![2.5],
                }],
            })),
        ),
        (
            "sensor_list_more_kinds",
            wrap(Body::SensorList(SensorList {
                sensors: vec![
                    SensorDescription {
                        kind: SensorKind::MagneticField as i32,
                        name: "Magnetometer".into(),
                        vendor: String::new(),
                        max_range: 4912.0,
                        resolution: 0.15,
                        min_interval_us: 20000,
                    },
                    SensorDescription {
                        kind: SensorKind::Pressure as i32,
                        name: "Barometer".into(),
                        vendor: String::new(),
                        max_range: 1100.0,
                        resolution: 0.0,
                        min_interval_us: 100000,
                    },
                    SensorDescription {
                        kind: SensorKind::Proximity as i32,
                        name: "Proximity".into(),
                        vendor: String::new(),
                        max_range: 5.0,
                        resolution: 0.0,
                        min_interval_us: 0,
                    },
                    SensorDescription {
                        kind: SensorKind::HingeAngle as i32,
                        name: "Hinge".into(),
                        vendor: String::new(),
                        max_range: 360.0,
                        resolution: 1.0,
                        min_interval_us: 0,
                    },
                ],
            })),
        ),
        (
            "sensor_activate_hinge_angle",
            wrap(Body::SensorActivate(SensorActivate {
                kind: SensorKind::HingeAngle as i32,
                enabled: true,
                interval_us: 100000,
            })),
        ),
        (
            "sensor_readings_more_kinds",
            wrap(Body::SensorReadings(SensorReadings {
                readings: vec![
                    SensorReading {
                        kind: SensorKind::MagneticField as i32,
                        timestamp_us: 1000,
                        values: vec![12.5, -20.0, -40.25, 2.0],
                    },
                    SensorReading {
                        kind: SensorKind::Pressure as i32,
                        timestamp_us: 1000,
                        values: vec![1013.25],
                    },
                    SensorReading {
                        kind: SensorKind::Proximity as i32,
                        timestamp_us: 2000,
                        values: vec![0.0],
                    },
                    SensorReading {
                        kind: SensorKind::HingeAngle as i32,
                        timestamp_us: 3000,
                        values: vec![135.0],
                    },
                ],
            })),
        ),
        (
            "speak_text",
            wrap(Body::SpeakText(SpeakText {
                request_id: 3,
                text: "hello".into(),
                voice_id: "aria".into(),
                language_tag: "en-US".into(),
                rate: 1.5,
                pitch: 0.8,
            })),
        ),
        (
            "speech_audio",
            wrap(Body::SpeechAudio(SpeechAudio {
                request_id: 3,
                sample_rate_hz: 24000,
                channel_count: 1,
                pcm: vec![1, 0, 2, 0],
            })),
        ),
        (
            "recognition_event",
            wrap(Body::RecognitionEvent(RecognitionEvent {
                request_id: 9,
                kind: RecognitionEventKind::Final as i32,
                texts: vec!["hello world".into()],
                confidences: vec![0.9],
                error: 0,
                message: String::new(),
            })),
        ),
        (
            "spelling_result",
            wrap(Body::SpellingResult(SpellingResult {
                request_id: 5,
                texts: vec![SpellingText {
                    mistakes: vec![SpellingMistake {
                        start: 6,
                        length: 3,
                        suggestions: vec!["the".into()],
                        recommended: true,
                    }],
                }],
                supported: true,
            })),
        ),
    ])
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A UUID on the Bluetooth base, as the messages carry one: 16 octets in printed order.
fn bluetooth_uuid(short: u16) -> Vec<u8> {
    let [high, low] = short.to_be_bytes();
    vec![
        0, 0, high, low, 0, 0, 0x10, 0, 0x80, 0, 0, 0x80, 0x5F, 0x9B, 0x34, 0xFB,
    ]
}

fn from_hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}

fn read_vectors() -> BTreeMap<String, Vec<u8>> {
    // Tests run in parallel; in write mode the file is rewritten once, before any read.
    static WRITE: std::sync::Once = std::sync::Once::new();
    if std::env::var_os("DSA_WRITE_VECTORS").is_some() {
        WRITE.call_once(write_vectors);
    }
    let text = std::fs::read_to_string(vectors_path()).expect("reading control.vectors");
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut parts = line.split_whitespace();
            let name = parts.next().unwrap().to_string();
            let hex = parts.next().unwrap_or("-");
            (
                name,
                if hex == "-" {
                    Vec::new()
                } else {
                    from_hex(hex)
                },
            )
        })
        .collect()
}

fn write_vectors() {
    let mut text = String::from(
        "# Control protocol vectors. Each line: a case name, then the bytes of one Envelope in\n\
         # hex (\"-\" for none). Every language's generated codec must encode each case to\n\
         # exactly these bytes and decode them back to the same message.\n",
    );
    for (name, envelope) in cases() {
        let bytes = encode(&envelope);
        let hex = if bytes.is_empty() {
            "-".to_string()
        } else {
            to_hex(&bytes)
        };
        text.push_str(&format!("{name} {hex}\n"));
    }
    std::fs::write(vectors_path(), text).expect("writing control.vectors");
}

#[test]
fn pr2_the_rust_codec_encodes_every_vector_byte_for_byte() {
    let vectors = read_vectors();
    let cases = cases();
    assert_eq!(
        vectors.keys().map(String::as_str).collect::<Vec<_>>(),
        cases.keys().copied().collect::<Vec<_>>(),
        "the vector file and the cases list different names"
    );
    for (name, envelope) in &cases {
        assert_eq!(
            to_hex(&encode(envelope)),
            to_hex(&vectors[*name]),
            "encoding {name}"
        );
    }
}

#[test]
fn pr2_the_rust_codec_decodes_every_vector_to_the_same_message() {
    let vectors = read_vectors();
    for (name, envelope) in cases() {
        assert_eq!(
            decode(&vectors[name]).expect(name),
            envelope,
            "decoding {name}"
        );
    }
}

#[test]
fn pr2_malformed_frames_are_errors_not_panics() {
    for frame in [
        vec![0xff],
        vec![0x0a, 0x05, 0x01],
        vec![0x0a; 64],
        vec![0x80; 11],
    ] {
        assert!(decode(&frame).is_err(), "{frame:?} should not decode");
    }
}
